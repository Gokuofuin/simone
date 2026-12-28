//! Simpler models for objects far from the camera, with the near ones as
//! the title draws them (`SIMONE_FAR_LOD=<start m>:<factor>`).
//!
//! The title picks the level of a model with one function: it compares the
//! distance of the object with the four switch distances of the model, each
//! times the scale of the view (`lod_scale` is in that product, so a lower
//! `lod_scale` also makes the near objects simpler). The layer changes the
//! distance that goes in: up to the start it stays the same, after it the
//! part past the start counts `factor` times ([`Curve::distance`]). The
//! title's own rules (forced levels, the lowest level of a view, a level
//! that a model does not have) stay in force, and nothing is drawn or left
//! out for another reason: the draw distances are tested elsewhere.
//!
//! Tools beside it, all off by default: `SIMONE_FAR_LOD_TURNS` (the title's
//! distance and the changed one in turns), `SIMONE_FAR_LOD_COUNT` (what was
//! picked, once a minute) and `SIMONE_FAR_LOD_SHADOW` (one level simpler in
//! the shadow phases).
//!
//! The hooks: `apps/simone` `hooks.rs` `far_lod`. Their table:
//! `simone_game::hooks::FarLod`. With no switch set no hook goes in.

use std::cell::Cell;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The curve: `<start m>:<factor>`.
pub const FAR_LOD: &str = "SIMONE_FAR_LOD";
/// Seconds of a turn with the curve and of one without it.
pub const TURNS: &str = "SIMONE_FAR_LOD_TURNS";
/// `1`: count the picked levels.
pub const COUNT: &str = "SIMONE_FAR_LOD_COUNT";
/// `1`: one level simpler in the shadow phases.
pub const SHADOW: &str = "SIMONE_FAR_LOD_SHADOW";

/// What the layer does to the distance of an object.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Curve {
    /// Up to this distance (metres) nothing changes: 10 to 500.
    pub start: f32,
    /// What a metre past the start counts: 1 to 8.
    pub factor: f32,
}

impl Curve {
    /// The distance that the title compares. It has no step at the start
    /// and never falls, so an object that moves away never gets a finer
    /// level. A distance that is not a number stays as it is.
    #[inline]
    pub fn distance(self, d: f32) -> f32 {
        if d > self.start {
            self.start + (d - self.start) * self.factor
        } else {
            d
        }
    }
}

/// The curve that `text` asks for: `Ok(None)` for no text, `0` or `off`,
/// `Err` with the reason for a text that is not a curve.
pub fn curve(text: Option<&str>) -> Result<Option<Curve>, &'static str> {
    let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(None);
    };
    if matches!(text.to_ascii_lowercase().as_str(), "0" | "off") {
        return Ok(None);
    }
    let (start, factor) = text
        .split_once(':')
        .ok_or("not <start m>:<factor>, for example 40:2")?;
    let number = |t: &str| t.trim().parse::<f32>().ok();
    let start = number(start).ok_or("the start is not a number")?;
    let factor = number(factor).ok_or("the factor is not a number")?;
    // (Neither range holds a value that is not finite.)
    if !(10.0..=500.0).contains(&start) {
        return Err("the start is not from 10 to 500 m");
    }
    if !(1.0..=8.0).contains(&factor) {
        return Err("the factor is not from 1 to 8");
    }
    Ok(Some(Curve { start, factor }))
}

/// The length of a turn: `Ok(None)` for no text, `0` or `off`.
fn stretch(text: Option<&str>) -> Result<Option<Duration>, &'static str> {
    let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(None);
    };
    if matches!(text.to_ascii_lowercase().as_str(), "0" | "off") {
        return Ok(None);
    }
    match text.parse::<f64>() {
        Ok(seconds) if (1.0..=600.0).contains(&seconds) => {
            Ok(Some(Duration::from_secs_f64(seconds)))
        }
        _ => Err("not a number of seconds from 1 to 600"),
    }
}

/// What the four switches ask for.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Wanted {
    pub curve: Option<Curve>,
    /// Only with a curve.
    pub turns: Option<Duration>,
    pub count: bool,
    pub shadow: bool,
}

impl Wanted {
    /// From the texts of the switches. A bad text gives a warning, and that
    /// switch stays off.
    fn read(get: impl Fn(&str) -> Option<String>) -> Self {
        let warn = |var: &str, why: &str| {
            let text = get(var).unwrap_or_default();
            tracing::warn!("far lod: {var}={text}: {why}; the switch stays off");
        };
        let curve = curve(get(FAR_LOD).as_deref()).unwrap_or_else(|why| {
            warn(FAR_LOD, why);
            None
        });
        let mut turns = stretch(get(TURNS).as_deref()).unwrap_or_else(|why| {
            warn(TURNS, why);
            None
        });
        if turns.is_some() && curve.is_none() {
            warn(TURNS, "it needs SIMONE_FAR_LOD");
            turns = None;
        }
        let on = |var: &str| match get(var).as_deref().map(str::trim) {
            None | Some("" | "0" | "off") => false,
            Some("1" | "on") => true,
            Some(_) => {
                warn(var, "not 0 or 1");
                false
            }
        };
        Self {
            curve,
            turns,
            count: on(COUNT),
            shadow: on(SHADOW),
        }
    }

    /// Whether a hook must go in.
    pub fn any(&self) -> bool {
        self.curve.is_some() || self.count || self.shadow
    }
}

/// What the switches of this process ask for, read once.
pub fn wanted() -> Wanted {
    static WANTED: OnceLock<Wanted> = OnceLock::new();
    *WANTED.get_or_init(|| Wanted::read(|var| std::env::var(var).ok()))
}

/// The start of the curve that applies now, as bits: infinite while none
/// applies (no distance is past it). The turns change only this one, so the
/// hot path cannot see a start and a factor that do not belong together.
static START: AtomicU32 = AtomicU32::new(f32::INFINITY.to_bits());
/// The factor of the curve, as bits, set once before `START`.
static FACTOR: AtomicU32 = AtomicU32::new(1.0f32.to_bits());

fn apply(curve: Option<Curve>) {
    if let Some(c) = curve {
        FACTOR.store(c.factor.to_bits(), Relaxed);
    }
    START.store(curve.map_or(f32::INFINITY, |c| c.start).to_bits(), Relaxed);
}

/// The distance to give to the title's function for the title's `d`: the
/// hot path (two plain loads, no lock, no allocation).
#[inline]
pub fn distance(d: f32) -> f32 {
    let start = f32::from_bits(START.load(Relaxed));
    Curve {
        start,
        factor: f32::from_bits(FACTOR.load(Relaxed)),
    }
    .distance(d)
}

/// The number of the turn `elapsed` after the start, from 0.
fn turn(elapsed: Duration, stretch: Duration) -> u64 {
    (elapsed.as_nanos() / stretch.as_nanos().max(1)) as u64
}

/// Whether the curve applies in a turn: in the first, the third and so on.
fn applies(turn: u64) -> bool {
    turn.is_multiple_of(2)
}

/// Puts the curve in force and starts the thread of the turns and of the
/// count, if a switch asks for one. Call once, after the hooks are in.
pub fn begin(wanted: Wanted) {
    apply(wanted.curve);
    if wanted.turns.is_none() && !wanted.count {
        return;
    }
    let started = std::thread::Builder::new()
        .name("simone far lod".into())
        .spawn(move || watch(wanted));
    if let Err(e) = started {
        tracing::warn!("far lod: no thread for the turns and the count: {e}");
    }
}

const REPORT_EVERY: Duration = Duration::from_secs(60);

/// The thread of the turns and of the minute's lines. It sleeps until the
/// next of the two, counted from its start, so the turns do not drift.
fn watch(wanted: Wanted) {
    let begin = Instant::now();
    let mut now = Duration::ZERO;
    let mut shown = None;
    let mut applied = wanted.curve.is_some();
    // Time without the curve and with it since the last report.
    let mut spent = [Duration::ZERO; 2];
    let mut report = REPORT_EVERY;
    loop {
        let mut wake = wanted.count.then_some(report);
        if let (Some(curve), Some(stretch)) = (wanted.curve, wanted.turns) {
            let n = turn(now, stretch);
            if shown != Some(n) {
                shown = Some(n);
                applied = applies(n);
                apply(applied.then_some(curve));
                // A script pairs these lines with the `gpu pass` lines by
                // their time stamps: keep the keys.
                tracing::info!(
                    turn = n,
                    applied,
                    factor = if applied { curve.factor } else { 1.0 },
                    start_m = curve.start,
                    "far lod turn"
                );
            }
            let next = Duration::from_nanos(((n + 1) as u128 * stretch.as_nanos()) as u64);
            wake = Some(wake.map_or(next, |w| w.min(next)));
        }
        let Some(wake) = wake else { return };
        std::thread::sleep(wake.saturating_sub(begin.elapsed()));
        let woke = begin.elapsed();
        spent[applied as usize] += woke - now;
        now = woke;
        if wanted.count && now >= report {
            report = now + REPORT_EVERY;
            for state in [0, 1] {
                let seconds = std::mem::take(&mut spent[state]).as_secs_f64();
                for line in take(state).lines() {
                    tracing::info!(
                        "far lod count: applied={} seconds={seconds:.0} {line}",
                        state == 1
                    );
                }
            }
        }
    }
}

// ---- The count (`SIMONE_FAR_LOD_COUNT=1`). ----

/// The upper ends of the distance bands but the last, in metres.
const BANDS: [f32; 4] = [20.0, 40.0, 80.0, 160.0];
const BAND_NAMES: [&str; 5] = ["0-20", "20-40", "40-80", "80-160", "160+"];
const LEVELS: usize = 4;
/// Render phases with a place of their own (the title has about 90), and
/// one place for a phase that is not known.
const PHASES: usize = 129;
const NO_PHASE: usize = PHASES - 1;

/// The band of a distance (the title's own, before the curve).
fn band(d: f32) -> usize {
    BANDS.iter().filter(|&&end| d >= end).count()
}

fn slot(phase: u32) -> usize {
    (phase as usize).min(NO_PHASE)
}

/// Whether a render phase draws shadows: the title's own test, from its
/// function that ends a fade in these phases with the simpler level.
pub fn is_shadow(phase: u32) -> bool {
    matches!(phase, 21..=28 | 48 | 84 | 85)
}

/// The groups of the count's lines, from the names of the phases in
/// `simone_game::hooks::RenderPhases` (`names`). The ray tracing scene may
/// take its levels in a phase that is not known to do so: the line with
/// the single phases shows what `other` holds.
fn group(phase: usize) -> usize {
    match phase as u32 {
        p if is_shadow(p) => 1,
        46 | 47 => 2,
        35 | 62..=82 => 0,
        _ => 3,
    }
}
const GROUPS: [&str; 4] = ["main", "shadow", "ray tracing", "other"];

type Bands<T> = [T; BAND_NAMES.len()];

/// Picks by phase, band and level, for the time without the curve and the
/// time with it, and how many of them were simpler than the title's own.
static PICKS: [[Bands<[AtomicU32; LEVELS]>; PHASES]; 2] =
    [const { [const { [const { [const { AtomicU32::new(0) }; LEVELS] }; 5] }; PHASES] }; 2];
static SIMPLER: [[Bands<AtomicU32>; PHASES]; 2] =
    [const { [const { [const { AtomicU32::new(0) }; 5] }; PHASES] }; 2];
/// Picks that `SIMONE_FAR_LOD_SHADOW` moved to the next level.
static SHADOW_STEPS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

/// A pick as it was counted.
#[derive(Clone, Copy)]
struct Pick {
    state: usize,
    phase: usize,
    band: usize,
    level: usize,
    simpler: bool,
}

impl Pick {
    fn add(self, n: u32) {
        // (wrapping: `n` is 1 or -1)
        PICKS[self.state][self.phase][self.band][self.level].fetch_add(n, Relaxed);
        if self.simpler {
            SIMPLER[self.state][self.phase][self.band].fetch_add(n, Relaxed);
        }
    }
}

thread_local! {
    /// The render phase that this thread asked the title's phase table for
    /// last: the callers of the level function ask just before it.
    static PHASE: Cell<u32> = const { Cell::new(u32::MAX) };
    /// The last pick of this thread, until its phase is confirmed.
    static LAST: Cell<Option<Pick>> = const { Cell::new(None) };
}

/// This thread asked the title's phase table for `phase`.
pub fn asked_phase(phase: u32) {
    PHASE.set(phase);
}

/// The title's function gave `level` for an object at `d` (the title's own
/// distance), and would have given `title` without the curve.
pub fn picked(d: f32, level: u32, title: u32) {
    let pick = Pick {
        state: (START.load(Relaxed) != f32::INFINITY.to_bits()) as usize,
        phase: slot(PHASE.get()),
        band: band(d),
        level: (level as usize).min(LEVELS - 1),
        simpler: level > title,
    };
    pick.add(1);
    LAST.set(Some(pick));
}

/// The function that the callers call straight after the level function got
/// `phase` as an argument: the last pick was for this phase (one caller
/// does not ask the phase table, so its pick was counted for an old one).
pub fn confirmed_phase(phase: u32) {
    if let Some(pick) = LAST.take()
        && pick.phase != slot(phase)
    {
        pick.add(u32::MAX);
        Pick {
            phase: slot(phase),
            ..pick
        }
        .add(1);
    }
}

/// The counts of one state since the last call.
struct Counts {
    picks: Vec<Bands<[u32; LEVELS]>>,
    simpler: Vec<Bands<u32>>,
    shadow_steps: u32,
}

fn take(state: usize) -> Counts {
    // (A pick that `confirmed_phase` moves over this moment leaves -1.)
    let zero = |a: &AtomicU32| {
        Some(a.swap(0, Relaxed))
            .filter(|&n| n < u32::MAX / 2)
            .unwrap_or(0)
    };
    Counts {
        picks: PICKS[state]
            .iter()
            .map(|p| p.each_ref().map(|b| b.each_ref().map(zero)))
            .collect(),
        simpler: SIMPLER[state]
            .iter()
            .map(|p| p.each_ref().map(zero))
            .collect(),
        shadow_steps: zero(&SHADOW_STEPS[state]),
    }
}

impl Counts {
    /// A line for each group with a pick, and one with the single phases;
    /// none if nothing was picked.
    fn lines(&self) -> Vec<String> {
        let phases = || self.picks.iter().zip(&self.simpler).enumerate();
        let mut lines = Vec::new();
        for (g, name) in GROUPS.iter().enumerate() {
            let mut picks = [[0u64; LEVELS]; BAND_NAMES.len()];
            let mut simpler = [0u64; BAND_NAMES.len()];
            for (_, (of_picks, of_simpler)) in phases().filter(|&(p, _)| group(p) == g) {
                for (sum, n) in picks.iter_mut().flatten().zip(of_picks.iter().flatten()) {
                    *sum += u64::from(*n);
                }
                for (sum, n) in simpler.iter_mut().zip(of_simpler) {
                    *sum += u64::from(*n);
                }
            }
            let all: u64 = picks.iter().flatten().sum();
            if all == 0 {
                continue;
            }
            let mut line = format!(
                "group=\"{name}\" picks={all} simpler={}",
                simpler.iter().sum::<u64>()
            );
            if *name == "shadow" && self.shadow_steps > 0 {
                line += &format!(" shadow_steps={}", self.shadow_steps);
            }
            line += " levels 0/1/2/3 (simpler):";
            for ((band, [l0, l1, l2, l3]), simpler) in BAND_NAMES.iter().zip(picks).zip(simpler) {
                line += &format!(" {band} m {l0}/{l1}/{l2}/{l3} ({simpler});");
            }
            lines.push(line);
        }
        if !lines.is_empty() {
            let sum = |n: &u32| u64::from(*n);
            let mut line = "by phase, picks (simpler):".to_owned();
            for (p, (picks, simpler)) in phases() {
                let all: u64 = picks.iter().flatten().map(sum).sum();
                if all > 0 {
                    let simpler: u64 = simpler.iter().map(sum).sum();
                    let name = if p == NO_PHASE {
                        "?".to_owned()
                    } else {
                        p.to_string()
                    };
                    line += &format!(" {name}: {all} ({simpler})");
                }
            }
            lines.push(line);
        }
        lines
    }
}

/// The vehicle models that the count shows, by the address of their record.
const MODELS: usize = 20;
static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// The number of a vehicle model (from 1) that the title set up, if it is
/// one of the first [`MODELS`] and was not shown before.
pub fn new_model(record: usize) -> Option<usize> {
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() >= MODELS || seen.contains(&record) {
        return None;
    }
    seen.push(record);
    Some(seen.len())
}

// ---- One level simpler in the shadows (`SIMONE_FAR_LOD_SHADOW=1`). ----

/// Whether an object at `level` may go to the next one in `phase`. `flags`
/// has three bits for each group of phases, from `shift`: all set, or the
/// highest clear: the level comes from the distance; else it is forced.
/// `held` is the title's own mark against a step to the next level.
pub fn shadow_step(phase: u32, flags: u32, shift: u32, held: bool, level: u32) -> bool {
    let mode = flags.wrapping_shr(shift) & 7;
    let forced = mode != 7 && mode & 4 != 0;
    is_shadow(phase) && !held && !forced && level + 1 < LEVELS as u32
}

/// An object went to the next level.
pub fn shadow_stepped() {
    let state = START.load(Relaxed) != f32::INFINITY.to_bits();
    SHADOW_STEPS[state as usize].fetch_add(1, Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(vars: &[(&str, &str)]) -> Wanted {
        Wanted::read(|var| {
            vars.iter()
                .find(|(k, _)| *k == var)
                .map(|(_, v)| (*v).to_owned())
        })
    }

    #[test]
    fn the_curve_is_a_start_and_a_factor_in_their_ranges() {
        let c = |start, factor| Ok(Some(Curve { start, factor }));
        assert_eq!(curve(Some("40:2")), c(40.0, 2.0));
        assert_eq!(curve(Some(" 10 : 1 ")), c(10.0, 1.0));
        assert_eq!(curve(Some("500:8")), c(500.0, 8.0));
        assert_eq!(curve(Some("62.5:1.5")), c(62.5, 1.5));
        for off in [
            None,
            Some(""),
            Some("  "),
            Some("0"),
            Some("off"),
            Some("OFF"),
        ] {
            assert_eq!(curve(off), Ok(None), "{off:?}");
        }
        for bad in [
            "40", "40:", ":2", "40:2:3", "40,2", "x:2", "40:x", "9.9:2", "500.1:2", "40:0.9",
            "40:8.1", "-40:2", "40:-2", "NaN:2", "40:NaN", "inf:2", "40:inf", "on",
        ] {
            assert!(curve(Some(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_curve_changes_only_what_is_past_the_start() {
        let c = Curve {
            start: 40.0,
            factor: 2.0,
        };
        for d in [0.0, 1.0, 39.99, 40.0] {
            assert_eq!(c.distance(d).to_bits(), d.to_bits(), "{d}");
        }
        assert_eq!(c.distance(50.0), 60.0);
        assert_eq!(c.distance(100.0), 160.0);
        assert!(c.distance(f32::NAN).is_nan());
        assert_eq!(c.distance(-1.0), -1.0);
        assert_eq!(c.distance(f32::INFINITY), f32::INFINITY);
        // No step at the start, and never nearer than it was.
        assert!(c.distance(40.001) - 40.0 < 0.01);
        for c in [
            c,
            Curve {
                start: 10.0,
                factor: 8.0,
            },
            Curve {
                start: 33.3,
                factor: 1.7,
            },
        ] {
            let mut last = 0.0;
            for n in 0..20_000 {
                let d = n as f32 * 0.05;
                let now = c.distance(d);
                assert!(now >= last && now >= d, "{c:?} {d}: {now} after {last}");
                last = now;
            }
        }
    }

    #[test]
    fn a_bad_switch_stays_off_and_the_others_stay_on() {
        assert_eq!(read(&[]), Wanted::default());
        assert!(!read(&[]).any());
        let w = read(&[
            (FAR_LOD, "40:2"),
            (TURNS, "20"),
            (COUNT, "1"),
            (SHADOW, "1"),
        ]);
        assert_eq!(
            w.curve,
            Some(Curve {
                start: 40.0,
                factor: 2.0
            })
        );
        assert_eq!(w.turns, Some(Duration::from_secs(20)));
        assert!(w.count && w.shadow && w.any());
        // Turns of nothing are none.
        assert!(!read(&[(TURNS, "20")]).any());
        assert_eq!(
            read(&[(FAR_LOD, "4:2"), (TURNS, "20"), (COUNT, "1")]),
            Wanted {
                count: true,
                ..Default::default()
            }
        );
        for bad in ["0.5", "601", "x", "NaN", "-20"] {
            assert_eq!(
                read(&[(FAR_LOD, "40:2"), (TURNS, bad)]).turns,
                None,
                "{bad:?}"
            );
        }
        assert!(!read(&[(COUNT, "2"), (SHADOW, "yes")]).any());
        assert!(!read(&[(COUNT, "0"), (SHADOW, "off")]).any());
    }

    #[test]
    fn the_curve_and_the_titles_distance_take_turns() {
        let s = Duration::from_secs(20);
        let at = |ms| turn(Duration::from_millis(ms), s);
        assert_eq!([0, 19_999, 20_000, 39_999, 40_000].map(at), [0, 0, 1, 1, 2]);
        assert_eq!([0, 1, 2, 3].map(applies), [true, false, true, false]);
    }

    #[test]
    fn the_bands_hold_their_lower_ends() {
        let bands = [
            0.0, 19.9, 20.0, 39.9, 40.0, 79.9, 80.0, 159.9, 160.0, 9000.0,
        ]
        .map(band);
        assert_eq!(bands, [0, 0, 1, 1, 2, 2, 3, 3, 4, 4]);
        assert_eq!(band(f32::NAN), 0);
        assert_eq!(BANDS.len() + 1, BAND_NAMES.len());
    }

    #[test]
    fn the_phases_have_their_groups() {
        let groups = [35, 66, 82, 22, 48, 85, 46, 47, 18, NO_PHASE].map(|p| GROUPS[group(p)]);
        assert_eq!(
            groups,
            [
                "main",
                "main",
                "main",
                "shadow",
                "shadow",
                "shadow",
                "ray tracing",
                "ray tracing",
                "other",
                "other"
            ]
        );
        assert_eq!(slot(u32::MAX), NO_PHASE);
    }

    /// One test owns the statics of the curve and of the count: the steps
    /// run in order.
    #[test]
    fn the_picks_are_counted_by_state_phase_band_and_level() {
        take(0);
        take(1);
        apply(None);
        assert_eq!(distance(1000.0), 1000.0);
        asked_phase(66);
        picked(10.0, 0, 0);
        picked(50.0, 1, 1);
        apply(Some(Curve {
            start: 40.0,
            factor: 2.0,
        }));
        assert_eq!(distance(40.0), 40.0);
        assert_eq!(distance(1000.0), 1960.0);
        picked(50.0, 2, 1);
        confirmed_phase(66);
        // Counted for phase 66, was for phase 23.
        picked(200.0, 3, 2);
        confirmed_phase(23);
        // Nothing left to move.
        confirmed_phase(24);
        shadow_stepped();
        apply(None);

        let title = take(0).lines();
        assert_eq!(title.len(), 2, "{title:#?}");
        assert_eq!(
            title[0],
            "group=\"main\" picks=2 simpler=0 levels 0/1/2/3 (simpler): 0-20 m 1/0/0/0 (0); \
             20-40 m 0/0/0/0 (0); 40-80 m 0/1/0/0 (0); 80-160 m 0/0/0/0 (0); 160+ m 0/0/0/0 (0);"
        );
        let ours = take(1).lines();
        assert_eq!(ours.len(), 3, "{ours:#?}");
        assert!(ours[0].starts_with("group=\"main\" picks=1 simpler=1 "));
        assert!(ours[0].contains(" 40-80 m 0/0/1/0 (1);"));
        assert!(ours[1].starts_with("group=\"shadow\" picks=1 simpler=1 shadow_steps=1 "));
        assert!(ours[1].contains(" 160+ m 0/0/0/1 (1);"));
        assert_eq!(ours[2], "by phase, picks (simpler): 23: 1 (1) 66: 1 (1)");
        assert!(take(1).lines().is_empty());
    }

    #[test]
    fn only_a_free_shadow_object_goes_one_level_down() {
        // The three bits of the group: all set, no force.
        assert!(shadow_step(22, 0x7FFF, 3, false, 0));
        assert!(shadow_step(85, 0x7FFF, 3, false, 2));
        assert!(
            !shadow_step(22, 0x7FFF, 3, false, 3),
            "no level after the last"
        );
        assert!(!shadow_step(22, 0x7FFF, 3, true, 0), "held by the title");
        assert!(!shadow_step(66, 0x7FFF, 3, false, 0), "not a shadow phase");
        assert!(!shadow_step(22, 5 << 3, 3, false, 1), "a forced level");
        assert!(
            shadow_step(22, 1 << 3, 3, false, 1),
            "a lowest level, not a forced one"
        );
    }

    #[test]
    fn each_vehicle_model_is_shown_once_and_20_at_most() {
        assert_eq!(new_model(0x1000), Some(1));
        assert_eq!(new_model(0x1000), None);
        for n in 2..=MODELS {
            assert_eq!(new_model(0x1000 * n), Some(n));
        }
        assert_eq!(new_model(0x99_9000), None);
    }
}
