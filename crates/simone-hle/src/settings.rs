//! The layer's settings for the title (`simone_game::settings`): the
//! settings file beside the saves, the values it gives put into the
//! title's settings blocks at the title's own points, and the menu over
//! the game that changes them (F10, [`input`]).
//!
//! How a value reaches the title: at the entry of every
//! `frame_settings_mgr_apply` ([`applying`]), the block the title is about
//! to make current gets every value of ours, so the boot apply has them
//! before anything reads them. What this run puts in is fixed at the start
//! for an option that takes effect at the next start. An option that takes
//! effect while the title runs is changed the way the title's menu pages
//! change a setting: at the entry of the condition of the settings
//! manager's update ([`asking`]), which the title asks every frame, a copy
//! of the current block with the new value goes to the manager's set. The set keeps it as
//! pending, which the update then commits through the apply, or, for a
//! field of the title's restart list, as restart-pending with a frame
//! reset asked for, which the render thread commits at its next frame
//! boundary before it makes the renderer's resources again
//! (`simone_game::settings::When::Reset`).

mod file;
mod menu;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};

use simone_game::hooks::SettingsManager;
use simone_game::settings::{BLOCK_SIZE, Kind, SETTINGS, Setting, Target, When, size, size_of};

pub use menu::{
    BACK, CONFIRM, DOWN, FIRST_PERSON, LEFT, NEXT_PAGE, PREV_PAGE, RIGHT, TOGGLE, UP, input, is_open,
};

/// An option's value: one of its choices, or `None`, the title's own (the
/// layer's, for one of the layer's options).
type Pick = Option<usize>;

struct Opt {
    def: &'static Setting,
    /// The file's value.
    wanted: Pick,
    /// What this run puts into the title: the file's value at the start for
    /// an option that takes effect at the next start, the last one given to
    /// the title for one that takes effect at once.
    running: Pick,
    /// A change of an option that takes effect at once, waiting for the
    /// manager's next update.
    queued: Option<Pick>,
    /// The title's own value as its blocks carry it where ours is not in
    /// them (read at its first apply for every option).
    title: Option<f64>,
    /// The environment's value, when a variable fixes the option: its text
    /// and the number.
    env: Option<(String, f64)>,
    /// The variable that fixes the option: its own, or [`SET_VARIABLE`].
    fixed_by: Option<&'static str>,
}

impl Opt {
    /// The option of `def` with no value of the file yet, and the value of
    /// its own variable if the environment has one.
    fn of(def: &'static Setting) -> Opt {
        let env = env(def);
        let fixed_by = def.env.filter(|_| env.is_some());
        Opt {
            def,
            wanted: None,
            running: None,
            queued: None,
            title: None,
            env,
            fixed_by,
        }
    }

    /// The number this run writes, if any.
    fn written(&self) -> Option<f64> {
        self.env
            .as_ref()
            .map(|e| e.1)
            .or_else(|| self.running.map(|i| self.def.choices[i].value))
    }

    /// When a change takes effect in this run. One of the layer's own
    /// options does not go through the title's settings manager.
    fn when(&self, live: bool) -> When {
        match self.def.when {
            When::Now | When::Reset if !live && self.def.target.in_block() => {
                When::Start("no hook of the condition of the settings manager's update")
            }
            When::Reset if matches!(self.def.target, Target::Upscaler | Target::UpscalerScale) && !simone_gpu::dlss::live() => {
                When::Start("neither DLSS nor FSR is there, or no hook of the title's frame reset")
            }
            w => w,
        }
    }

    fn text(&self, pick: Pick) -> String {
        match pick {
            Some(i) => self.def.choices[i].text.to_owned(),
            None if let Some(ours) = self.def.target.layer_default() => format!("default ({ours})"),
            None if self.def.key == "taa" && simone_gpu::dlss::external_active() && !keep_game_taa() => {
                "default (0)".to_owned()
            }
            None => match self.title {
                Some(v) => format!("title ({})", self.number(v)),
                None => "title".to_owned(),
            },
        }
    }

    /// Display text for the F10 overlay menu (localised, unlike [`Self::text`]).
    fn display_text(&self, pick: Pick) -> String {
        match pick {
            Some(i) => display_choice(self.def.target, self.def.choices[i].text),
            None if let Some(ours) = self.def.target.layer_default() => {
                let default_word = simone_core::i18n::text("menu.value.default");
                let ours_label = match self.def.target {
                    Target::Upscaler | Target::FrameGenerator => {
                        simone_core::i18n::text("menu.default.dlss_or_fsr").to_owned()
                    }
                    _ => display_choice(self.def.target, ours),
                };
                format!("{default_word} ({ours_label})")
            }
            None if self.def.key == "taa" && simone_gpu::dlss::external_active() && !keep_game_taa() => {
                format!("{} (0)", simone_core::i18n::text("menu.value.default"))
            }
            None => {
                let title_word = simone_core::i18n::text("menu.value.title");
                match self.title {
                    Some(v) => format!("{title_word} ({})", self.number(v)),
                    None => title_word.to_owned(),
                }
            }
        }
    }

    /// A number as its choice's text if one has it.
    fn number(&self, v: f64) -> String {
        if let Some(c) = self.def.choices.iter().find(|c| (c.value - v).abs() < 1e-4) {
            return c.text.to_owned();
        }
        if let Target::OutputSize { .. } = self.def.target {
            let (w, h) = size_of(v);
            return format!("{w}x{h}");
        }
        let t = format!("{v:.3}");
        t.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

struct State {
    path: PathBuf,
    file: file::File,
    opts: Vec<Opt>,
    menu: menu::Menu,
    /// The title's settings manager as the hooks found it, and whether its
    /// update is hooked (changes at once).
    manager: Option<&'static SettingsManager>,
    live: bool,
    /// The title's first apply was seen.
    applied: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// A change waits for the manager's update: the one thing the update's
/// hook reads while none does.
static QUEUED: AtomicBool = AtomicBool::new(false);

/// Opt-in (`SIMONE_KEEP_GAME_TAA=1`) to keep the title's own TAA pass enabled
/// when DLSS, FSR, or DittoSR is active instead of bypassing it.
fn keep_game_taa() -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    *KEEP.get_or_init(|| {
        std::env::var("SIMONE_KEEP_GAME_TAA").is_ok_and(|v| {
            let trimmed = v.trim();
            trimmed == "1"
                || trimmed.eq_ignore_ascii_case("true")
                || trimmed.eq_ignore_ascii_case("on")
                || trimmed.eq_ignore_ascii_case("yes")
        })
    })
}

fn effective_block_value(
    key: &str,
    explicit: Option<f64>,
    external_upscaler_active: bool,
    keep_taa: bool,
) -> Option<f64> {
    if explicit.is_some() {
        return explicit;
    }
    if key == "taa" && external_upscaler_active && !keep_taa {
        return Some(0.0);
    }
    None
}

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The choice of `s` whose text is `value` (any case) or whose number it
/// is; `Some(None)` for `default`, `None` if it is neither.
fn parse(s: &Setting, value: &str) -> Option<Pick> {
    if value.eq_ignore_ascii_case("default") {
        return Some(None);
    }
    if let Some(i) = s
        .choices
        .iter()
        .position(|c| c.text.eq_ignore_ascii_case(value))
    {
        return Some(Some(i));
    }
    let n = value.parse::<f64>().ok()?;
    s.choices
        .iter()
        .position(|c| (c.value - n).abs() < 1e-4)
        .map(Some)
}

/// The number that the text of an environment variable gives a field of
/// the title's settings block, by the field's kind. A whole number from 1
/// to 1000 for an unsigned field (the frame-rate cap). For a float field,
/// a number from the lowest to the highest value that the option offers:
/// a scale needs no listed step. For a signed field, one of the option's
/// values, by its text or its number. For a byte, 0 or 1, off or on.
fn field_value(s: &Setting, kind: Kind, text: &str) -> Option<f64> {
    let text = text.trim();
    match kind {
        Kind::U32 => text.parse::<u32>().ok().filter(|r| (1..=1000).contains(r)).map(f64::from),
        Kind::F32 => {
            let (low, high) = s.choices.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |r, c| {
                (r.0.min(c.value), r.1.max(c.value))
            });
            text.parse::<f64>().ok().filter(|v| (low..=high).contains(v))
        }
        Kind::I32 | Kind::Bool => match parse(s, text) {
            Some(Some(i)) => Some(s.choices[i].value),
            _ => None,
        },
    }
}

/// The environment's value for `s`, if a variable fixes it.
fn env(s: &Setting) -> Option<(String, f64)> {
    let var = s.env?;
    let text = std::env::var(var).ok()?;
    let value = match s.target {
        Target::UpscalerScale => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| (0.33..=1.0).contains(v)),
        Target::Field { kind, .. } => field_value(s, kind, &text),
        // One of the option's own values, by its text, or its number; off
        // also leaves the title's upscaler unhooked
        // (`simone_gpu::dlss::wanted`).
        Target::Upscaler | Target::FrameGenerator => match text.trim() {
            "0" if s.target == Target::Upscaler => Some(0.0),
            "1" => Some(1.0),
            "2" => Some(2.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // A strength from 0 to 1, or off.
        Target::Sharpening => match text.trim() {
            t if t.eq_ignore_ascii_case("off") => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (0.0..=1.0).contains(v)),
        },
        Target::Borderless => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        Target::Exposure => match text.trim() {
            t if t.eq_ignore_ascii_case("off") => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (-2.0..=2.0).contains(v)),
        },
        // One of the option's own values, by its text.
        Target::Reflex => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| c.value),
        // Also the switch's old numbers, which the documented variable
        // takes: 0 off, 1 on.
        Target::AntiLag2 => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // The same, or the variable's numbers: 0 none, 1 or 2 one picture
        // to each frame, 3 two, 4 three.
        Target::FrameGeneration => match text.trim() {
            "0" => Some(0.0),
            "1" | "2" => Some(1.0),
            "3" => Some(2.0),
            "4" => Some(3.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // One of the title's sizes, by its text (`2560x1440`).
        Target::OutputSize { .. } => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| c.value),
        // The levels down, 0 to 2 (0 or 1 for a switch), or one of the
        // option's own values.
        Target::NvapiCvv => match text.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" => Some(0.0),
            "1" | "on" | "true" | "yes" => Some(1.0),
            _ => None,
        },
        Target::TextureDetail | Target::FirstPerson | Target::DarnerMouse => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            "2" if s.target == Target::TextureDetail => Some(2.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        Target::Language => {
            let trimmed = text.trim();
            if trimmed.eq_ignore_ascii_case("auto") || trimmed.eq_ignore_ascii_case("system") {
                Some(-1.0)
            } else {
                simone_core::i18n::language_tag(trimmed)
                    .and_then(|tag| s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(tag)))
                    .map(|c| c.value)
            }
        }
    };
    match value {
        Some(v) => Some((text.trim().to_owned(), v)),
        None => {
            tracing::warn!("settings: {var}={text} is not a value this option takes, not used");
            None
        }
    }
}

/// The variable that gives values of options of the settings file for one
/// run: `key=value` pairs with `;` between them, as
/// `SIMONE_SET=bvh_quality=low;rt_dynamic_shadows=off`. The file is not
/// changed. An option's own variable wins over it.
const SET_VARIABLE: &str = "SIMONE_SET";

/// The pairs of [`SET_VARIABLE`]'s text, in its order: each key in lower
/// case and its value, trimmed. `Err` has the first part that is not a
/// `key=value` pair with a key and a value.
fn set_pairs(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut pairs = Vec::new();
    for part in text.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        match part.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
            Some((key, value)) if !key.is_empty() && !value.is_empty() => {
                pairs.push((key.to_ascii_lowercase(), value.to_owned()));
            }
            _ => return Err(part.to_owned()),
        }
    }
    Ok(pairs)
}

/// The number that a value of [`SET_VARIABLE`] gives `s`: one of the
/// option's values, by its text or its number, as the settings file takes
/// it. A float field of the title's settings block also takes each number
/// from its lowest to its highest value. `None` for `default` and for a
/// text that is no value of the option.
fn set_value(s: &Setting, text: &str) -> Option<f64> {
    match parse(s, text.trim()) {
        Some(Some(i)) => Some(s.choices[i].value),
        Some(None) => None,
        None => match s.target {
            Target::Field {
                kind: Kind::F32, ..
            } => field_value(s, Kind::F32, text),
            _ => None,
        },
    }
}

/// Puts the values of [`SET_VARIABLE`] (`text`) into `opts` as values that
/// the environment fixes, and gives the warnings for the parts it did not
/// use.
fn apply_set(opts: &mut [Opt], text: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    let pairs = match set_pairs(text) {
        Ok(pairs) => pairs,
        Err(part) => {
            warnings.push(format!(
                "`{part}` is not a `key=value` pair, the variable is not used"
            ));
            return warnings;
        }
    };
    for (key, value) in pairs {
        let Some(o) = opts.iter_mut().find(|o| o.def.key == key) else {
            warnings.push(format!(
                "`{key}` is not a key of the settings file, not used"
            ));
            continue;
        };
        if let Some(var) = o.fixed_by.filter(|var| *var != SET_VARIABLE) {
            warnings.push(format!("{key} is fixed by {var}, `{key}={value}` not used"));
            continue;
        }
        match set_value(o.def, &value) {
            Some(v) => {
                o.env = Some((value, v));
                o.fixed_by = Some(SET_VARIABLE);
            }
            None => warnings.push(format!(
                "`{value}` is not a value of {key} ({}), not used",
                file::values(o.def)
            )),
        }
    }
    warnings
}

/// Gives the layer the value of one of its own options that takes effect
/// while the title runs (`None`: its default); nothing for the others.
fn ours(target: Target, value: Option<f64>) {
    use simone_gpu::reflex::{self, Mode};
    match target {
        Target::Reflex => reflex::set(match value {
            Some(0.0) => Mode::Off,
            Some(2.0) => Mode::Boost,
            _ => Mode::On,
        }),
        Target::AntiLag2 => simone_gpu::antilag::set(value == Some(1.0)),
        Target::FrameGeneration => {
            simone_gpu::dlssfg::ask(value.unwrap_or(0.0) as u32);
        }
        Target::Upscaler => simone_gpu::dlss::ask_upscaler(value.map(|v| v as u32)),
        Target::UpscalerScale => simone_gpu::dlss::ask_scale(value.unwrap_or(0.5)),
        Target::Sharpening => simone_gpu::sharpen::ask(value.unwrap_or(0.0)),
        Target::Exposure => simone_gpu::planes::ask_exposure(value.unwrap_or(0.0)),
        Target::Borderless => simone_gpu::ask_borderless(value.map(|v| v >= 0.5)),
        Target::FrameGenerator => simone_gpu::dlssfg::ask_generator(value.map(|v| v as u32)),
        Target::TextureDetail => simone_gpu::cardmem::ask_texture_drop(value.unwrap_or(0.0) as u32),
        Target::NvapiCvv => simone_gpu::nvapi::ask(value.is_some_and(|v| v >= 0.5)),
        Target::FirstPerson => crate::firstperson::set(value == Some(1.0)),
        Target::DarnerMouse => crate::modules::gameinput::mnk::set_enabled(value == Some(1.0)),
        Target::Language => {
            const LANG_TAGS: [&str; 7] = ["en", "de", "fr", "pl", "tr", "zh-CN", "zh-TW"];
            let tag = match value {
                Some(v) if v >= 0.0 => LANG_TAGS.get(v as usize).copied(),
                _ => None,
            };
            simone_core::i18n::set_language(tag);
        }
        Target::Field { .. } | Target::OutputSize { .. } => {}
    }
}

fn display_choice(target: Target, text: &str) -> String {
    if target == Target::Language {
        return simone_core::i18n::language_name(text).unwrap_or(text).to_owned();
    }
    let key = match text {
        "off" => Some("menu.choice.off"),
        "on" => Some("menu.choice.on"),
        "low" => Some("menu.choice.low"),
        "medium" => Some("menu.choice.medium"),
        "high" => Some("menu.choice.high"),
        "ultra" => Some("menu.choice.ultra"),
        "native" => Some("menu.choice.native"),
        "quality" => Some("menu.choice.quality"),
        "balanced" => Some("menu.choice.balanced"),
        "performance" => Some("menu.choice.performance"),
        "ultra performance" => Some("menu.choice.ultra_performance"),
        "boost" => Some("menu.choice.boost"),
        "full" => Some("menu.choice.full"),
        "1 level down" => Some("menu.choice.1_level_down"),
        "2 levels down" => Some("menu.choice.2_levels_down"),
        "auto" => Some("menu.choice.auto"),
        _ => None,
    };
    key.map_or_else(|| text.to_owned(), |k| simone_core::i18n::text(k).to_owned())
}

/// How one of the layer's own options stands, where it can say: a line
/// for the menu, empty with nothing to say.
fn ours_status(target: Target) -> String {
    match target {
        Target::Reflex => simone_gpu::reflex::status(),
        // The menu's line for Anti-Lag 2 comes with its status text.
        Target::AntiLag2 => String::new(),
        Target::FrameGeneration => simone_gpu::dlssfg::status(),
        Target::Upscaler | Target::UpscalerScale => simone_gpu::dlss::status(),
        Target::Sharpening => simone_gpu::sharpen::status(),
        Target::Exposure => simone_gpu::planes::exposure_status(),
        Target::Borderless => simone_gpu::borderless_status(),
        Target::FrameGenerator => simone_gpu::dlssfg::status(),
        Target::TextureDetail => simone_gpu::cardmem::texture_drop_status(),
        Target::NvapiCvv => simone_gpu::nvapi::status(),
        Target::Language | Target::FirstPerson | Target::DarnerMouse | Target::Field { .. } | Target::OutputSize { .. } => {
            String::new()
        }
    }
}

/// Writes the file's text, through a new file put in its place.
fn save(path: &Path, text: &str) -> std::io::Result<()> {
    let new = path.with_extension("ini.new");
    std::fs::write(&new, text)?;
    std::fs::rename(&new, path)
}

/// Reads the settings file at `path`, writing it with its defaults first
/// if there is none, and says in the log what it changes. Call before the
/// title runs.
/// Returns the explicitly requested output resolution `(width, height)` from
/// `SIMONE_RESOLUTION` or `settings.ini`, or `None` when left at default.
pub fn requested_resolution() -> Option<(u32, u32)> {
    let guard = state();
    let s = guard.as_ref()?;
    for o in &s.opts {
        if matches!(o.def.target, Target::OutputSize { .. }) {
            let val = o
                .env
                .as_ref()
                .map(|(_, v)| *v)
                .or_else(|| o.running.map(|i| o.def.choices[i].value));
            if let Some(v) = val {
                return Some(size_of(v));
            }
        }
    }
    None
}

pub fn load(path: PathBuf) {
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let text = file::default_text();
            match save(&path, &text) {
                Ok(()) => println!(
                    "settings       {} written with its defaults",
                    path.display()
                ),
                Err(e) => tracing::warn!(
                    "settings: {} not written ({e}), the defaults are used",
                    path.display()
                ),
            }
            text
        }
        Err(e) => {
            tracing::warn!(
                "settings: {} not read ({e}), the defaults are used",
                path.display()
            );
            String::new()
        }
    };
    let file = file::File::parse(&text);
    let mut opts: Vec<Opt> = SETTINGS.iter().map(Opt::of).collect();
    if let Ok(text) = std::env::var(SET_VARIABLE) {
        for warning in apply_set(&mut opts, &text) {
            tracing::warn!("settings: {SET_VARIABLE}: {warning}");
        }
    }
    for line in file.strays() {
        tracing::warn!(
            "settings: {} line {line}: not a `key = value` line, ignored",
            path.display()
        );
    }
    for e in file.entries() {
        let Some(o) = opts.iter_mut().find(|o| o.def.key == e.key) else {
            tracing::warn!(
                "settings: {} line {}: unknown key `{}`, ignored",
                path.display(),
                e.line,
                e.key
            );
            continue;
        };
        match parse(o.def, e.value) {
            Some(pick) => o.wanted = pick,
            None => tracing::warn!(
                "settings: {} line {}: `{}` is not a value of {} ({}), ignored",
                path.display(),
                e.line,
                e.value,
                e.key,
                file::values(o.def)
            ),
        }
    }
    for o in &mut opts {
        o.running = o.wanted;
        if o.def.target != Target::Language || o.written().is_some() {
            ours(o.def.target, o.written());
        }
    }
    let set: Vec<String> = opts
        .iter()
        .filter(|o| o.wanted.is_some())
        .map(|o| format!("{}={}", o.def.key, o.text(o.wanted)))
        .collect();
    let fixed: Vec<String> = opts
        .iter()
        .filter_map(|o| {
            o.env
                .as_ref()
                .map(|(t, _)| format!("{}={t} ({})", o.def.key, o.fixed_by.unwrap_or_default()))
        })
        .collect();
    println!(
        "settings       {}: {}{}",
        path.display(),
        if set.is_empty() {
            "every option at default (the title's own values)".to_owned()
        } else {
            format!(
                "{} of {} options set: {}",
                set.len(),
                opts.len(),
                set.join(", ")
            )
        },
        if fixed.is_empty() {
            String::new()
        } else {
            format!("; fixed by the environment: {}", fixed.join(", "))
        }
    );
    for o in opts.iter().filter(|o| matches!(o.def.target, Target::OutputSize { .. })) {
        let given = match (&o.env, o.running) {
            (Some((_, v)), _) => {
                format!("{} from {}", o.number(*v), o.fixed_by.unwrap_or_default())
            }
            (None, Some(i)) => format!("{} from {}", o.def.choices[i].text, path.display()),
            (None, None) => "the title's own, its saved setting".to_owned(),
        };
        println!("resolution     the title's output size this run: {given}");
    }
    *state() = Some(State {
        path,
        file,
        opts,
        menu: menu::Menu::default(),
        manager: None,
        live: false,
        applied: false,
    });
}

/// The title's settings manager is hooked: its apply always, its update's
/// condition if `live` (else every change waits for the next start).
pub fn hooked(manager: &'static SettingsManager, live: bool) {
    if let Some(s) = state().as_mut() {
        s.manager = Some(manager);
        s.live = live;
    }
    #[cfg(feature = "diagnostics")]
    if live {
        let _ = count::TABLE.set(manager);
        simone_gpu::on_report(count::report);
    }
}

/// Diagnostics: what the hooks of the manager's update and of its condition
/// saw since the last report, so a run's log says whether a change made in
/// the menu was given, held by a flag of the manager ([`asking`] gives
/// nothing while either is set), and committed by an update.
#[cfg(feature = "diagnostics")]
mod count {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use simone_game::hooks::SettingsManager;

    /// The manager's offsets, read at every entry without the state's lock.
    pub(super) static TABLE: OnceLock<&'static SettingsManager> = OnceLock::new();
    /// Updates entered, and times the update's condition was asked.
    static CALLS: AtomicU64 = AtomicU64::new(0);
    static ASKED: AtomicU64 = AtomicU64::new(0);
    /// Of them, with the pending flag set and with the restart flag set at
    /// entry, whether or not a change of ours waited.
    static PENDING: AtomicU64 = AtomicU64::new(0);
    static RESTART: AtomicU64 = AtomicU64::new(0);
    /// Of them, with a change of ours waiting, and of those held by a flag.
    static WAITING: AtomicU64 = AtomicU64::new(0);
    static HELD: AtomicU64 = AtomicU64::new(0);
    /// Sets of ours given, and of those the title took as no change.
    static GIVEN: AtomicU64 = AtomicU64::new(0);
    static UNCHANGED: AtomicU64 = AtomicU64::new(0);

    /// At the update's entry.
    ///
    /// # Safety
    /// As [`super::updating`].
    pub(super) unsafe fn entered(manager: usize) {
        CALLS.fetch_add(1, Relaxed);
        let Some(m) = TABLE.get() else { return };
        // SAFETY: the manager's flag bytes (the caller; offsets of the table).
        let (pending, restart) = unsafe {
            (
                ((manager + m.pending_flag_at) as *const u8).read() != 0,
                ((manager + m.restart_flag_at) as *const u8).read() != 0,
            )
        };
        PENDING.fetch_add(u64::from(pending), Relaxed);
        RESTART.fetch_add(u64::from(restart), Relaxed);
    }

    pub(super) fn asked() {
        ASKED.fetch_add(1, Relaxed);
    }

    pub(super) fn waiting() {
        WAITING.fetch_add(1, Relaxed);
    }

    pub(super) fn held() {
        HELD.fetch_add(1, Relaxed);
    }

    pub(super) fn given(changed: bool) {
        GIVEN.fetch_add(1, Relaxed);
        UNCHANGED.fetch_add(u64::from(!changed), Relaxed);
    }

    /// The report's line: when the update ran or a change of ours waits.
    pub(super) fn report() {
        let take = |c: &AtomicU64| c.swap(0, Relaxed);
        let (calls, asked) = (take(&CALLS), take(&ASKED));
        let (pending, restart) = (take(&PENDING), take(&RESTART));
        let (waiting, held) = (take(&WAITING), take(&HELD));
        let (given, unchanged) = (take(&GIVEN), take(&UNCHANGED));
        let queued = super::QUEUED.load(Relaxed);
        if calls == 0 && given == 0 && !queued {
            return;
        }
        tracing::debug!(
            "settings manager's update since the last report: {calls} calls, at entry the pending flag set in \
             {pending} and the restart flag in {restart}; its condition asked {asked} times, {waiting} with a \
             change of ours waiting, {held} of them held by a flag; {given} sets given ({unchanged} taken as no \
             change); a change of ours waiting now: {}",
            if queued { "yes" } else { "no" }
        );
    }
}

/// Reads a field of a settings block.
///
/// # Safety
/// `block` must be a settings block of [`BLOCK_SIZE`] bytes.
unsafe fn read(block: *const u8, at: usize, kind: Kind) -> f64 {
    // SAFETY: inside the block, by the caller and the table.
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => f64::from(p.read()),
            Kind::U32 => f64::from(p.cast::<u32>().read_unaligned()),
            Kind::I32 => f64::from(p.cast::<i32>().read_unaligned()),
            Kind::F32 => f64::from(p.cast::<f32>().read_unaligned()),
        }
    }
}

/// Writes a field of a settings block.
///
/// # Safety
/// As [`read`], and the block writable.
unsafe fn write(block: *mut u8, at: usize, kind: Kind, v: f64) {
    // SAFETY: inside the block, by the caller and the table.
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => p.write(u8::from(v != 0.0)),
            Kind::U32 => p.cast::<u32>().write_unaligned(v as u32),
            Kind::I32 => p.cast::<i32>().write_unaligned(v as i32),
            Kind::F32 => p.cast::<f32>().write_unaligned(v as f32),
        }
    }
}

/// The value an option has in a settings block; `None` for one of the
/// layer's own options.
///
/// # Safety
/// As [`read`].
unsafe fn get(block: *const u8, target: Target) -> Option<f64> {
    // SAFETY: the caller's block; the offsets lie inside it (the table).
    unsafe {
        match target {
            Target::Field { at, kind } => Some(read(block, at, kind)),
            Target::OutputSize { width_at, height_at } => Some(size(
                read(block, width_at, Kind::U32) as u32,
                read(block, height_at, Kind::U32) as u32,
            )),
            Target::UpscalerScale
            | Target::Reflex
            | Target::AntiLag2
            | Target::Upscaler
            | Target::Sharpening
            | Target::Exposure
            | Target::Borderless
            | Target::FrameGeneration
            | Target::FrameGenerator
            | Target::TextureDetail
            | Target::NvapiCvv
            | Target::FirstPerson
            | Target::DarnerMouse
            | Target::Language => None,
        }
    }
}

/// Puts an option's value into a settings block; nothing for one of the
/// layer's own options.
///
/// # Safety
/// As [`write`].
unsafe fn put(block: *mut u8, target: Target, v: f64) {
    // SAFETY: the caller's block; the offsets lie inside it (the table).
    unsafe {
        match target {
            Target::Field { at, kind } => write(block, at, kind, v),
            Target::OutputSize { width_at, height_at } => {
                let (w, h) = size_of(v);
                write(block, width_at, Kind::U32, f64::from(w));
                write(block, height_at, Kind::U32, f64::from(h));
                // When rendering 16:9 below 4K (e.g. 2560x1440 or 1920x1080 on Series X), enable
                // the title's legacy 4K UI layout flag (+0x638) and size (+0x63C/+0x640) so
                // HUD/menus scale properly and match the patched UI memory pool (Issues #7, #14).
                // For non-16:9 ultrawide outputs (e.g. 3440x1440), keep the single-plane UI so
                // the ultrawide UI-root scaling patches preserve native 21:9 HUD proportions.
                let is_non_16_9 = h > 0 && ((f64::from(w) / f64::from(h)) - (16.0 / 9.0)).abs() > 0.02;
                if (w, h) != (3840, 2160) && !is_non_16_9 {
                    write(block, 0x638, Kind::Bool, 1.0);
                    write(block, 0x63C, Kind::U32, 3840.0);
                    write(block, 0x640, Kind::U32, 2160.0);
                }
            }
            Target::UpscalerScale
            | Target::Reflex
            | Target::AntiLag2
            | Target::Upscaler
            | Target::Sharpening
            | Target::Exposure
            | Target::Borderless
            | Target::FrameGeneration
            | Target::FrameGenerator
            | Target::TextureDetail
            | Target::NvapiCvv
            | Target::FirstPerson
            | Target::DarnerMouse
            | Target::Language => {}
        }
    }
}

/// At the entry of `frame_settings_mgr_apply(manager, block, flag)`: our
/// values into `block`, which the title is about to make current; the
/// title's own values read from it first where ours are not in it.
///
/// # Safety
/// `block` must be the title's settings block, [`BLOCK_SIZE`] bytes,
/// writable, and not read by another thread meanwhile.
pub unsafe fn applying(block: *mut u8) {
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let first = !s.applied;
    s.applied = true;
    let external_upscaler = simone_gpu::dlss::external_active();
    let keep_taa = keep_game_taa();
    let mut ours = Vec::new();
    for o in &mut s.opts {
        // SAFETY: the caller's block.
        let Some(was) = (unsafe { get(block, o.def.target) }) else {
            continue;
        };
        match effective_block_value(o.def.key, o.written(), external_upscaler, keep_taa) {
            None => o.title = Some(was),
            Some(v) => {
                if first {
                    o.title = Some(was);
                }
                // SAFETY: as above, and writable (the caller).
                unsafe { put(block, o.def.target, v) };
                if first {
                    ours.push(format!(
                        "{} {} (the title's {})",
                        o.def.key,
                        o.number(v),
                        o.number(was)
                    ));
                }
                if o.def.env == Some("SIMONE_FRAME_RATE") && o.env.is_some() && was != v {
                    println!(
                        "frame rate     the title's settings held a cap of {was} frames a second: made {v} (SIMONE_FRAME_RATE)"
                    );
                }
            }
        }
    }
    // The start-up of the title's level-of-detail system writes 1 over
    // the distance scale that this apply gives it: `crate::detail` keeps
    // the layer's value for the hook that writes it again.
    if let Some(o) = s.opts.iter().find(|o| o.def.key == "lod_scale") {
        crate::detail::hold_lod_scale(o.written().map(|v| v as f32));
    }
    if first {
        println!(
            "settings       the title's first settings apply: {}",
            if ours.is_empty() {
                "nothing of ours in it".to_owned()
            } else {
                format!("ours put in: {}", ours.join(", "))
            }
        );
    }
}

/// At the entry of `frame_settings_mgr_update(manager)`, in a diagnostics
/// build: counted.
///
/// # Safety
/// `manager` must be the title's settings manager.
#[cfg(feature = "diagnostics")]
pub unsafe fn updating(manager: usize) {
    // SAFETY: the caller's.
    unsafe { count::entered(manager) };
}

/// At the entry of `frame_settings_mgr_needs_update(manager)`: a change
/// waiting to take effect in this run goes to the manager's set in a copy
/// of its current block, unless the manager holds a pending or a
/// restart-pending block of its own (then at a later frame).
///
/// The place is the title's: the manager's update is a node of a job
/// graph the title begins every frame, and this function is the node's
/// condition. With the settings file idle and nothing pending it answers
/// no and the update is not entered, which is every frame of the world;
/// the update itself is no place to hand a change over. The condition is
/// asked every frame, after the frame before's run of the graph was waited
/// for and before this one's update can be queued, so the set races with
/// no update, and its answer then has the pending flag the set raised:
/// the update commits the change in the same frame. A change of the
/// restart list needs no update (`simone_game::settings::When::Reset`).
///
/// # Safety
/// `manager` must be the title's settings manager, at the entry of its
/// update's condition.
pub unsafe fn asking(manager: usize) {
    #[cfg(feature = "diagnostics")]
    count::asked();
    if !QUEUED.load(Ordering::Acquire) {
        return;
    }
    #[cfg(feature = "diagnostics")]
    count::waiting();
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let Some(m) = s.manager else { return };
    // SAFETY: the manager's flag bytes (the caller; offsets of the table).
    let busy = unsafe {
        ((manager + m.pending_flag_at) as *const u8).read() != 0
            || ((manager + m.restart_flag_at) as *const u8).read() != 0
    };
    if busy {
        #[cfg(feature = "diagnostics")]
        count::held();
        return;
    }
    // Aligned as the title's own blocks; a copy the title only reads.
    let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    let block = copy.as_mut_ptr().cast::<u8>();
    // SAFETY: the manager's current block, BLOCK_SIZE bytes; written only
    // on this thread (by the apply).
    unsafe {
        std::ptr::copy_nonoverlapping((manager + m.current_at) as *const u8, block, BLOCK_SIZE)
    };
    let mut given = Vec::new();
    let external_upscaler = simone_gpu::dlss::external_active();
    let keep_taa = keep_game_taa();
    for o in &mut s.opts {
        let Some(pick) = o.queued.take() else {
            continue;
        };
        o.running = pick;
        if o.def.target.in_block()
            && let Some(v) = effective_block_value(
                o.def.key,
                pick.map(|i| o.def.choices[i].value),
                external_upscaler,
                keep_taa,
            )
            .or(o.title)
        {
            // SAFETY: our copy, BLOCK_SIZE bytes.
            unsafe { put(block, o.def.target, v) };
            given.push(format!("{}={}", o.def.key, o.number(v)));
        }
    }
    QUEUED.store(false, Ordering::Release);
    drop(guard);
    if given.is_empty() {
        return;
    }
    // SAFETY: the manager's vtable and its set slot (the table); the set
    // reads the copy (frame_settings_copy into its pending block) and does
    // not keep it.
    let changed = unsafe {
        let vtable = *(manager as *const usize);
        let set: extern "system" fn(usize, usize) -> u8 =
            std::mem::transmute(*((vtable + m.set_slot) as *const usize));
        set(manager, block as usize)
    };
    #[cfg(feature = "diagnostics")]
    count::given(changed & 1 != 0);
    println!(
        "settings       given at once to the title's settings manager ({}): {}{}",
        thread(),
        given.join(", "),
        if changed & 1 != 0 {
            ""
        } else {
            "; it took no change"
        }
    );
    drop(copy);
}

/// The calling thread, for the log.
fn thread() -> String {
    // SAFETY: a plain query.
    let id = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    format!("thread {id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taa_bypass_follows_external_upscaler_and_explicit_overrides() {
        // Default TAA is bypassed to 0 when an external upscaler (DLSS/FSR/DittoSR) is active.
        assert_eq!(effective_block_value("taa", None, true, false), Some(0.0));
        // Title's own upscaler leaves TAA untouched so the title's default (1) applies.
        assert_eq!(effective_block_value("taa", None, false, false), None);
        // Explicit user choice (menu or options.ini) always wins over automatic bypass.
        assert_eq!(effective_block_value("taa", Some(1.0), true, false), Some(1.0));
        assert_eq!(effective_block_value("taa", Some(2.0), true, false), Some(2.0));
        // SIMONE_KEEP_GAME_TAA=1 opt-out preserves the title's TAA pass even with external upscaling.
        assert_eq!(effective_block_value("taa", None, true, true), None);
        // Other settings are unaffected.
        assert_eq!(effective_block_value("sharpen", None, true, false), None);
    }

    #[test]
    fn a_float_field_takes_each_number_inside_the_values_of_its_option() {
        let s = SETTINGS.iter().find(|s| s.key == "lod_scale").expect("the distance scale option");
        assert_eq!(s.env, Some("SIMONE_LOD_SCALE"));
        assert_eq!(field_value(s, Kind::F32, "0.5"), Some(0.5));
        // A scale needs no listed step.
        assert_eq!(field_value(s, Kind::F32, " 0.6 "), Some(0.6));
        assert_eq!(field_value(s, Kind::F32, "0.25"), Some(0.25));
        assert_eq!(field_value(s, Kind::F32, "4"), Some(4.0));
        assert_eq!(field_value(s, Kind::F32, "0.2"), None);
        assert_eq!(field_value(s, Kind::F32, "4.5"), None);
        assert_eq!(field_value(s, Kind::F32, "0"), None);
        assert_eq!(field_value(s, Kind::F32, "-1"), None);
        assert_eq!(field_value(s, Kind::F32, "low"), None);
        assert_eq!(field_value(s, Kind::F32, "NaN"), None);
        assert_eq!(field_value(s, Kind::F32, ""), None);
    }

    #[test]
    fn the_frame_rate_variable_takes_whole_numbers_from_1_to_1000() {
        let s = SETTINGS.iter().find(|s| s.key == "frame_rate").expect("the frame-rate option");
        assert_eq!(field_value(s, Kind::U32, "60"), Some(60.0));
        // Also a rate that the option's menu does not list.
        assert_eq!(field_value(s, Kind::U32, " 144 "), Some(144.0));
        assert_eq!(field_value(s, Kind::U32, "1000"), Some(1000.0));
        assert_eq!(field_value(s, Kind::U32, "0"), None);
        assert_eq!(field_value(s, Kind::U32, "1001"), None);
        assert_eq!(field_value(s, Kind::U32, "59.5"), None);
        assert_eq!(field_value(s, Kind::U32, "fast"), None);
    }

    #[test]
    fn a_level_field_and_a_switch_field_take_the_values_of_their_options() {
        let level = SETTINGS.iter().find(|s| s.key == "particle_quality").expect("a level option");
        assert_eq!(field_value(level, Kind::I32, "low"), Some(0.0));
        assert_eq!(field_value(level, Kind::I32, "Ultra"), Some(3.0));
        assert_eq!(field_value(level, Kind::I32, "1"), Some(1.0));
        assert_eq!(field_value(level, Kind::I32, "4"), None);
        assert_eq!(field_value(level, Kind::I32, "default"), None);
        let switch = SETTINGS.iter().find(|s| s.key == "motion_blur").expect("a switch option");
        assert_eq!(field_value(switch, Kind::Bool, "off"), Some(0.0));
        assert_eq!(field_value(switch, Kind::Bool, "1"), Some(1.0));
        assert_eq!(field_value(switch, Kind::Bool, "2"), None);
    }

    #[test]
    fn the_set_variable_gives_pairs_of_key_and_value() {
        assert_eq!(
            set_pairs(" BVH_Quality = low ; rt_local_shadows=off;; lod_scale=0.6 "),
            Ok(vec![
                ("bvh_quality".to_owned(), "low".to_owned()),
                ("rt_local_shadows".to_owned(), "off".to_owned()),
                ("lod_scale".to_owned(), "0.6".to_owned()),
            ])
        );
        assert_eq!(set_pairs(""), Ok(Vec::new()));
        assert_eq!(
            set_pairs("upscaler_mode=ultra performance"),
            Ok(vec![(
                "upscaler_mode".to_owned(),
                "ultra performance".to_owned()
            )])
        );
        assert_eq!(set_pairs("bvh_quality"), Err("bvh_quality".to_owned()));
        assert_eq!(set_pairs("a=1;=2"), Err("=2".to_owned()));
        assert_eq!(set_pairs("a=1;b="), Err("b=".to_owned()));
    }

    #[test]
    fn a_value_of_the_set_variable_is_a_value_of_the_option() {
        let find = |key: &str| SETTINGS.iter().find(|s| s.key == key).expect("the option");
        assert_eq!(set_value(find("bvh_quality"), "low"), Some(0.0));
        assert_eq!(set_value(find("bvh_quality"), "3"), Some(3.0));
        assert_eq!(set_value(find("bvh_quality"), "4"), None);
        assert_eq!(set_value(find("rt_dynamic_shadows"), "off"), Some(0.0));
        assert_eq!(set_value(find("rt_dynamic_shadows"), "2"), None);
        // A float field takes a number between its listed values.
        assert_eq!(set_value(find("lod_scale"), "0.6"), Some(0.6));
        assert_eq!(set_value(find("lod_scale"), "9"), None);
        // One of the layer's own options takes its listed values only.
        assert_eq!(
            set_value(find("upscaler_mode"), "ultra performance"),
            Some(1.0 / 3.0)
        );
        assert_eq!(set_value(find("upscaler_mode"), "0.4"), None);
        assert_eq!(set_value(find("frame_generation"), "off"), Some(0.0));
        assert_eq!(set_value(find("frame_generation"), "default"), None);
    }

    #[test]
    fn the_set_variable_fixes_options_and_an_own_variable_wins() {
        let opt = |key: &str| Opt {
            def: SETTINGS.iter().find(|s| s.key == key).expect("the option"),
            wanted: None,
            running: None,
            queued: None,
            title: None,
            env: None,
            fixed_by: None,
        };
        let mut opts = vec![opt("bvh_quality"), opt("lod_scale"), opt("motion_blur")];
        // As if SIMONE_LOD_SCALE=0.5 fixed the scale.
        opts[1].env = Some(("0.5".to_owned(), 0.5));
        opts[1].fixed_by = opts[1].def.env;
        let warnings = apply_set(
            &mut opts,
            "bvh_quality=low;lod_scale=0.25;motion_blur=7;no_such_key=1",
        );
        assert_eq!(opts[0].written(), Some(0.0));
        assert_eq!(opts[0].fixed_by, Some(SET_VARIABLE));
        assert_eq!(
            opts[1].written(),
            Some(0.5),
            "the option's own variable wins"
        );
        assert_eq!(opts[2].written(), None);
        assert_eq!(opts[2].fixed_by, None);
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        // A text that is no list of pairs changes nothing.
        let mut opts = vec![opt("bvh_quality")];
        assert_eq!(apply_set(&mut opts, "bvh_quality").len(), 1);
        assert_eq!(opts[0].written(), None);
    }

    #[test]
    fn antilag2_takes_its_two_values_by_text_or_number() {
        let s = SETTINGS.iter().find(|s| s.key == "antilag2").expect("the anti-lag option");
        assert_eq!(parse(s, "off"), Some(Some(0)));
        assert_eq!(parse(s, "on"), Some(Some(1)));
        assert_eq!(parse(s, "0"), Some(Some(0)));
        assert_eq!(parse(s, "1"), Some(Some(1)));
        assert_eq!(parse(s, "boost"), None);
    }
}
