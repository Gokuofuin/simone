//! Host pipelines are made by workers, from the start on: every pipeline
//! the list of an earlier run names ([`listed`], `super::created`) and
//! every one the title creates is queued at once, and the title is kept at
//! its menu until the queue is empty ([`holding_input`]), with the count
//! across the top of the picture ([`progress`]). Translating a shader and
//! the host driver's compile take from milliseconds to seconds each, and
//! the title draws with any of its 84,000 pipelines with no word before:
//! made at the first draw, each held the title's thread for its making
//! (one run: 1,050 first uses in 19 minutes of driving, 809 made by
//! title threads).
//!
//! A draw or dispatch whose pipeline is still not made (a first run has no
//! list, and the title creates its second batch 23 s before its world)
//! asks for it ahead of the queue and waits ([`ready`]).
//!
//! A graphics pipeline made before any draw asked for it is released as
//! soon as it is made ([`Pending::make`]): what its making leaves is its
//! cached blob on disk (`super::blobs`), compiled if the host had none or
//! refused the one it had, and the first draw with it makes it again from
//! that blob, in milliseconds, on the thread that asks ([`claim`]). Kept
//! alive, each of the 95,000 held its own cache of the driver's code and
//! its SPIR-V in the host's memory for the whole run (11.7 GB resident in
//! one run, the size of the blobs on disk), for the few thousand a
//! session draws with.
//!
//! A compute pipeline is kept from its making on, as the title holds its
//! own: it creates each of its few thousand before its world. They are the
//! slowest to make again from a blob, a thread that dispatches with one not
//! made makes it itself, and a dispatch dropped meanwhile loses what later
//! passes and frames read ([`Pending::lasting`]).
//!
//! With `SIMONE_PIPELINE_HOLD=drawn` ([`hold_drawn`]) the title is held only
//! for the pipelines draws and dispatches of earlier runs asked for (the
//! drawn list, `SIMONE_KEEP_DRAWN`, and the dispatched list), queued ahead of
//! the rest ([`Queue`]'s first lane). The rest is made after the hold, beside
//! the title, by fewer workers at a lower priority ([`role`]).
//!
//! An entry whose blob the index of an earlier run finds on disk
//! (`super::index`) is passed over in the hold without a read of its shaders
//! ([`pass_by_index`]), and worked out as without the index after it, one at a
//! time beside the title ([`Queue::pop_later`]): its translations are in memory
//! then for its first draw, and its line in the index is checked. The work on
//! the list begins when the device is made ([`device_made`]), the hold with the
//! title's first creation.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    made: OnceLock<Option<HostPipeline>>,
    /// What identifies it across runs (shader containers and state).
    key: String,
    /// The frame a draw or dispatch first asked for it in ([`first_ask`]).
    asked: AtomicU64,
    /// It was made with nothing asking for it and released
    /// ([`Pending::make`]): the title's creation of it queues it no more
    /// ([`queue`]), the first draw or dispatch with it does.
    warmed: AtomicBool,
    /// Draws and dispatches dropped while it was being made: how many, the
    /// first and the last frame ([`note_dropped`]).
    #[cfg(feature = "diagnostics")]
    dropped: Mutex<Option<(u64, u64, u64)>>,
    /// The quad mask variant of this one's pipeline ([`Pending::quad_of`]),
    /// made with its graphics state.
    base: Option<Arc<Pending>>,
    /// Queued in the first lane and not finished ([`FIRST_WAITING`]).
    first: AtomicBool,
    /// The worker making it at the lowest priority, its index + 1 (the
    /// rest after a `drawn` hold); 0 otherwise ([`raise_maker`]).
    maker: AtomicUsize,
    /// Whether what a draw or dispatch with it writes is lost for good when
    /// it is dropped ([`Pending::lasting`]), worked out at the first ask.
    lasting: OnceLock<bool>,
    /// The wait budget dropped a draw with it ([`note_budget_drop`]).
    budget_dropped: AtomicBool,
    /// The list of earlier runs names it ([`list_work`]).
    listed: AtomicBool,
    /// The title created it in this run ([`created`]).
    created: AtomicBool,
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let key = key_of(shaders.iter().map(|s| (s.stage, s.hash.as_str())), graphics.as_deref());
        Pending {
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            made: OnceLock::new(),
            key,
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            base: None,
            first: AtomicBool::new(false),
            maker: AtomicUsize::new(0),
            lasting: OnceLock::new(),
            budget_dropped: AtomicBool::new(false),
            listed: AtomicBool::new(false),
            created: AtomicBool::new(false),
        }
    }

    /// What the quad mask variant of `base`'s host pipeline is made from
    /// (`super::quad_pipeline`): the same shaders and graphics state, and a key
    /// of its own.
    pub(crate) fn quad_of(base: &Arc<Pending>) -> Pending {
        Pending {
            shaders: base.shaders.clone(),
            graphics: None,
            queue_state: AtomicU8::new(NOT_QUEUED),
            made: OnceLock::new(),
            key: quad_key(&base.key),
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            base: Some(base.clone()),
            first: AtomicBool::new(false),
            maker: AtomicUsize::new(0),
            lasting: OnceLock::new(),
            budget_dropped: AtomicBool::new(false),
            listed: AtomicBool::new(false),
            created: AtomicBool::new(false),
        }
    }

    /// What identifies it across runs ([`key_of`]).
    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    /// Makes the host pipeline, and keeps it if it is a compute pipeline,
    /// if a draw has asked for it or if it cannot be made (which is kept
    /// as the answer); a graphics pipeline nothing has asked for is
    /// released, its blob on disk, and stands as not queued again. That
    /// choice is made under the queue's lock, where a first ask queues it
    /// ([`start`]): an ask before the choice is seen by it, and one after
    /// finds the pipeline not queued. What it came to is returned, for the
    /// hold's line ([`say_hold`]).
    fn make(&self) -> Part {
        if self.made.get().is_some() {
            return Part::NotMade;
        }
        if let Some(why) = left_out(&self.shaders) {
            tracing::info!(pipeline = %self.key, reason = why, "pipeline: left out");
            let _ = self.made.set(None);
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
            return Part::NotMade;
        }
        // What the blobs' code notes from here is of this pipeline.
        super::blobs::forget_name();
        super::blobs::take_took();
        let host = || match &self.base {
            None => HostPipeline::new(&self.shaders, self.graphics.as_deref(), false),
            Some(base) => {
                let made = HostPipeline::new(&self.shaders, base.graphics.as_deref(), true);
                if let Some(p) = &made {
                    tracing::debug!(shaders = ?self.shaders, pixel_stage_added = p.quad_stage, "quad mask variant: made");
                    #[cfg(feature = "diagnostics")]
                    crate::draw::quad_variant_made(p.quad_stage);
                }
                made
            }
        };
        // A graphics pipeline nothing has asked for is made only for its
        // blob (released below), so not at all when its blob is there
        // already (`super::blobs::unless_on_disk`): at a start after the
        // first, the listed ones were all read and created from their blobs
        // and released again, 102,687 in 43 to 47 s of the menu's hold
        // (two runs: 17 GB of blobs read). A draw asking for it
        // since makes it now; one asking later finds it released.
        // One a draw of an earlier run asked for is made and kept, as if
        // asked for already ([`drawn_before`]).
        let drawn = !self.computes() && drawn_before(&self.key);
        let warming = !self.computes() && !drawn && self.asked.load(Ordering::Relaxed) == u64::MAX;
        let (mut made, passed) = super::blobs::unless_on_disk(warming, host);
        if passed {
            self.note_name(true);
            let released = {
                let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                let asked = self.asked.load(Ordering::Relaxed) != u64::MAX;
                if !asked {
                    self.warmed.store(true, Ordering::Relaxed);
                    self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
                }
                !asked
            };
            if released {
                let (lock, done) = &DONE;
                let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
                done.notify_all();
                return Part::Hash;
            }
            made = host();
        } else {
            self.note_name(made.is_some());
        }
        let part = match (&made, super::blobs::take_took().no_blob) {
            (None, _) => Part::NotMade,
            (Some(_), false) => Part::Loaded,
            (Some(_), true) => Part::Made,
        };
        let compute = made.is_some() && self.computes();
        if drawn && made.is_some() {
            KEPT_DRAWN.fetch_add(1, Ordering::Relaxed);
        }
        let keep = made.is_none() || compute || drawn || {
            let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            let asked = self.asked.load(Ordering::Relaxed) != u64::MAX;
            if !asked {
                self.warmed.store(true, Ordering::Relaxed);
                self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
            }
            asked
        };
        if keep {
            let kept = if compute { &KEPT_COMPUTE } else { &KEPT_FOR_DRAWS };
            kept.fetch_add(u64::from(made.is_some()), Ordering::Relaxed);
            let _ = self.made.set(made);
        } else {
            RELEASED.fetch_add(1, Ordering::Relaxed);
            drop(made);
        }
        {
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
        }
        #[cfg(feature = "diagnostics")]
        if let Some((count, first, last)) = self.dropped.lock().unwrap_or_else(|e| e.into_inner()).take() {
            tracing::debug!(
                count,
                first,
                last,
                shaders = %self.named(),
                "pipeline: made after draws or dispatches with it were dropped while it was being made"
            );
        }
        part
    }

    /// Takes down for the index (`super::index`) the name its blob has, as [`Pending::make`]
    /// just worked it out on this thread; `has`: it has one on disk or on its way there. (A
    /// compute pipeline is made at every start and has no line.)
    fn note_name(&self, has: bool) {
        if self.computes() {
            return;
        }
        let name = super::blobs::last_name().filter(|_| has);
        if super::index::note(&self.key, name.as_deref()) {
            index_was_wrong(self, name.as_deref());
        }
    }

    /// Whether it is a compute pipeline.
    fn computes(&self) -> bool {
        matches!(self.shaders.as_slice(), [only] if only.stage == "compute")
    }

    /// Its host pipeline, if it is a graphics pipeline that has one.
    fn graphics_made(&self) -> Option<&HostPipeline> {
        if self.computes() {
            return None;
        }
        self.made.get()?.as_ref()
    }

    /// Whether a `drawn` hold makes it before the title gets its input
    /// ([`hold_drawn`]): a graphics pipeline draws of earlier runs asked
    /// for, a compute pipeline dispatches of earlier runs asked for, and
    /// every compute pipeline while no dispatch is listed (a list of the
    /// builds before this). A dispatch with a compute pipeline not made
    /// waits for it whatever it costs (what it writes is read by later
    /// passes and frames, [`Pending::lasting`]); with the list those are
    /// the few the earlier runs did not dispatch.
    fn first_lane(&self) -> bool {
        if self.computes() {
            let dispatched = dispatched_list();
            dispatched.is_empty() || dispatched.contains(&self.key)
        } else {
            drawn_before(&self.key)
        }
    }

    /// Whether what a draw or dispatch with it would have written can be
    /// lost for good when it is dropped ([`wait_lasting`]): a dispatch's
    /// results are read by later passes and frames, and the title draws its
    /// characters' decorations (tattoos and the like) into their skin
    /// textures once, when the character or the decoration changes
    /// ([`draws_once`]). The quad mask variant ([`Pending::quad_of`]) has
    /// its pipeline's shaders, and so its answer.
    ///
    /// Worked out at the first ask (a draw or dispatch with it not made
    /// yet) and kept: the title's names are read from the containers.
    fn lasting(&self) -> bool {
        *self.lasting.get_or_init(|| {
            self.computes()
                || self
                    .shaders
                    .iter()
                    .any(|s| draws_once(s.stage, &s.hash, &s.container))
        })
    }

    /// Its shaders with the title's names for them, from their containers.
    fn named(&self) -> String {
        let named: Vec<String> = self
            .shaders
            .iter()
            .map(|s| format!("{} {} {}", s.stage, s.hash, entry_name(&s.container).unwrap_or("?")))
            .collect();
        named.join(", ")
    }
}

/// What identifies a title pipeline across runs: its shaders, by stage and
/// container hash, and all its graphics state holds.
pub(crate) fn key_of<'a>(shaders: impl Iterator<Item = (&'a str, &'a str)>, graphics: Option<&GraphicsState>) -> String {
    let mut key = blake3::Hasher::new();
    for (stage, hash) in shaders {
        key.update(stage.as_bytes());
        key.update(hash.as_bytes());
    }
    key.update(graphics.map(|g| g.describe()).unwrap_or_default().as_bytes());
    key.finalize().to_hex()[..32].to_owned()
}

/// What the title's names of the pixel programs of its decoration passes
/// begin with: `PS_BakeDecorations_<bits>_<hash>_Wrapped` draws a
/// character's decorations (tattoos and the like) into a corner of its
/// 2048x2048 skin targets, `PS_DecorationBlend_<bits>_<hash>_Wrapped` blends
/// them in. The title has hundreds of permutations of them, and draws each
/// once when a character or a decoration changes, never again in a later
/// frame.
const DECORATION_PASSES: [&str; 2] = ["PS_BakeDecorations", "PS_DecorationBlend"];

/// Whether the title's `name` of a pixel program is one of its decoration
/// passes ([`DECORATION_PASSES`]).
fn decoration_pass(name: &str) -> bool {
    DECORATION_PASSES.iter().any(|pass| name.starts_with(pass))
}

/// Whether the title draws with the shader of `stage`, `hash` and
/// `container` once and not again in a later frame, so that a draw dropped
/// is lost for good ([`Pending::lasting`]): a pixel program of its decoration
/// passes, known by the title's name for it ([`entry_name`]), or one of the
/// listed programs with no name to tell them by
/// (`crate::draw::ONCE_PIXEL_SHADERS`).
pub(super) fn draws_once(stage: &str, hash: &str, container: &[u8]) -> bool {
    crate::draw::ONCE_PIXEL_SHADERS.contains(&hash)
        || (stage == "pixel" && entry_name(container).is_some_and(decoration_pass))
}

/// The title's name of a shader (`PS_<name>_<hash>_Wrapped`), as its
/// container holds it.
pub(super) fn entry_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let end = container.windows(END.len()).position(|w| w == END)? + END.len();
    let start = container[..end]
        .iter()
        .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .map_or(0, |i| i + 1);
    std::str::from_utf8(&container[start..end]).ok()
}

/// A draw or dispatch with `p` was dropped while it was being made
/// (diagnostics): its first such drop is said at once, with the shaders'
/// names; how many there were, and in which frames, when it is made. (The
/// frame lines' counts of drops by reason cover one second in five.)
#[cfg(feature = "diagnostics")]
pub(crate) fn note_dropped(p: &Pending) {
    let frame = crate::frame::current();
    let mut dropped = p.dropped.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((count, _, last)) = dropped.as_mut() {
        *count += 1;
        *last = frame;
        return;
    }
    *dropped = Some((1, frame, frame));
    drop(dropped);
    tracing::debug!(
        frame,
        lasting = p.lasting(),
        shaders = %p.named(),
        "pipeline: a draw or dispatch dropped while it is being made (the first with this pipeline)"
    );
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// Graphics pipelines kept for the draws that asked for them, compute
/// pipelines (all kept), and the graphics pipelines released as soon as
/// made because nothing had asked ([`Pending::make`]).
static KEPT_FOR_DRAWS: AtomicU64 = AtomicU64::new(0);
static KEPT_COMPUTE: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);
/// Of [`KEPT_FOR_DRAWS`]: kept from their making on because a draw of an
/// earlier run asked for them ([`drawn_before`]).
static KEPT_DRAWN: AtomicU64 = AtomicU64::new(0);

/// The title's host pipelines kept, which live to the end of the run: graphics
/// ([`KEPT_FOR_DRAWS`]), of them the ones kept by the list of earlier runs' draws
/// ([`KEPT_DRAWN`]), and compute ([`KEPT_COMPUTE`]). For `crate::drivermem`'s minute line.
pub(super) fn kept() -> [u64; 3] {
    [&KEPT_FOR_DRAWS, &KEPT_DRAWN, &KEPT_COMPUTE].map(|kept| kept.load(Ordering::Relaxed))
}

/// `SIMONE_KEEP_DRAWN` (default on; `0` or `off` turns it off): the graphics
/// pipelines draws ask for are listed on disk (`super::created::note_drawn`),
/// and at the next start each listed one is kept once made instead of being
/// released for its blob. Released, the first draw with it makes it again
/// from the blob on the title's thread, 1.6 to 2 ms each, some 1,450 of
/// them at a world's entry and at scene cuts (simone issue #51). Kept, each
/// holds its driver code in memory for the run. Not part of the shader
/// cache's key: the translation does not change.
fn keep_drawn() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("SIMONE_KEEP_DRAWN").map_or(true, |v| v != "0" && !v.eq_ignore_ascii_case("off"));
        tracing::info!(on, "pipelines: the ones draws asked for in earlier runs kept once made (SIMONE_KEEP_DRAWN)");
        on
    })
}

/// Whether a draw of an earlier run asked for the graphics pipeline with
/// `key` (the list `super::created::drawn` reads once, at the first ask).
fn drawn_before(key: &str) -> bool {
    drawn_list().contains(key)
}

/// The keys of the graphics pipelines draws of earlier runs asked for
/// (empty with `SIMONE_KEEP_DRAWN` off), read once.
fn drawn_list() -> &'static HashSet<String> {
    static DRAWN: OnceLock<HashSet<String>> = OnceLock::new();
    DRAWN.get_or_init(|| {
        if !keep_drawn() {
            return HashSet::new();
        }
        let (drawn, session) = super::created::drawn();
        tracing::info!(
            count = drawn.len(),
            session,
            "pipelines: those draws of earlier runs asked for are kept once made"
        );
        drawn
    })
}

/// The keys of the compute pipelines dispatches of earlier runs asked for
/// (empty with `SIMONE_KEEP_DRAWN` off), read once.
fn dispatched_list() -> &'static HashSet<String> {
    static DISPATCHED: OnceLock<HashSet<String>> = OnceLock::new();
    DISPATCHED.get_or_init(|| if keep_drawn() { super::created::dispatched() } else { HashSet::new() })
}

/// `SIMONE_PIPELINE_HOLD` (`all`, the default, or `drawn`): what the title is
/// held at its menu for ([`holding_input`]) and its render phases wait for
/// ([`wait_until_all_made`]).
///
/// - `all`: every queued pipeline, the whole listed set (102,515 in one
///   run): 27 to 74 s with every cache warm (graphics pipelines with a
///   blob on disk are passed over, [`Pending::make`]). With the driver's
///   own cache empty (a new driver, another exe name) the driver compiles
///   every compute pipeline and every graphics pipeline a draw asked for
///   before; after a change to the translation (no blob on disk) every
///   pipeline is made anew, 20 to 30 minutes.
/// - `drawn`: the pipelines of the first lane ([`Pending::first_lane`]):
///   the graphics pipelines of the drawn list (about 2,200, at most 6,000)
///   and the compute pipelines dispatches of earlier runs asked for (of
///   2,682; all of them while none is listed), and what the title asks for
///   meanwhile. The rest is made after the hold, beside the title,
///   by fewer workers at a lower priority ([`role`],
///   `SIMONE_PIPELINE_BACKGROUND_THREADS`). A draw with one of them not made
///   yet asks for it ahead of the rest and waits for it as with `all`
///   ([`ready`]); with `SIMONE_PIPELINE_WAIT_MS` it is dropped for a frame
///   instead, never a draw or dispatch whose loss would last
///   ([`Pending::lasting`]).
///
/// `drawn` stands as `all` when the drawn list has fewer than
/// [`DRAWN_HOLD_MIN`] entries (a first run, `SIMONE_KEEP_DRAWN=0`): the world
/// would start with most of what it draws not made.
fn hold_drawn() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !parse_hold_drawn(std::env::var("SIMONE_PIPELINE_HOLD").ok().as_deref()) {
            tracing::info!("pipelines: the title is held until every queued pipeline is made (SIMONE_PIPELINE_HOLD=all)");
            return false;
        }
        let drawn = drawn_list().len();
        if drawn < DRAWN_HOLD_MIN {
            tracing::warn!(
                drawn,
                needed = DRAWN_HOLD_MIN,
                keep_drawn = keep_drawn(),
                "pipelines: SIMONE_PIPELINE_HOLD=drawn, but the drawn list is too short; the title is held until every \
                 queued pipeline is made"
            );
            return false;
        }
        let dispatched = dispatched_list().len();
        tracing::info!(
            drawn,
            dispatched,
            every_compute_pipeline = dispatched == 0,
            background_workers = background_workers(),
            "pipelines: the title is held for the pipelines draws and dispatches of earlier runs asked for, the \
             rest is made after it in the background (SIMONE_PIPELINE_HOLD=drawn)"
        );
        true
    })
}

/// Entries the drawn list needs for a `drawn` hold ([`hold_drawn`]).
const DRAWN_HOLD_MIN: usize = 200;

fn parse_hold_drawn(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("drawn"))
}

/// `SIMONE_PIPELINE_BACKGROUND_THREADS` (1 to 32, default 2): the workers
/// that make the rest after a `drawn` hold ([`role`]). Beside them one
/// worker makes only what the title waits for.
fn background_workers() -> usize {
    static COUNT: OnceLock<usize> = OnceLock::new();
    *COUNT.get_or_init(|| parse_background_workers(std::env::var("SIMONE_PIPELINE_BACKGROUND_THREADS").ok().as_deref()))
}

fn parse_background_workers(value: Option<&str>) -> usize {
    value.and_then(|v| v.trim().parse::<usize>().ok()).map_or(BACKGROUND_WORKERS, |n| n.clamp(1, 32))
}

const BACKGROUND_WORKERS: usize = 2;

/// Each worker's own thread handle (`OpenThread`, as a number; 0: none),
/// by its index, never closed: a handle closed and its number taken again
/// would raise another thread ([`raise_maker`]).
static WORKER_THREADS: [AtomicUsize; 32] = [const { AtomicUsize::new(0) }; 32];

/// A title thread raised the worker ([`raise_maker`]): it sets its own
/// priority again before its next pipeline.
static WORKER_RAISED: [AtomicBool; 32] = [const { AtomicBool::new(false) }; 32];

/// Workers raised for a title thread that waited ([`raise_maker`]).
static RAISED: AtomicU64 = AtomicU64::new(0);

/// A draw or dispatch asks for `p`, not made yet: a worker that makes it at
/// the lowest priority (one of the rest after a `drawn` hold, taken before
/// anything asked) is raised to normal, the title thread's own, so the
/// wait is not left to the time the title's threads leave over. What is
/// asked for is never taken at the lowest priority ([`workers`]); this is
/// for what was taken before the ask. The worker may have gone on to its
/// next pipeline meanwhile, which then has the raise; it sets its own
/// priority again before the one after ([`WORKER_RAISED`]).
fn raise_maker(p: &Pending) {
    let maker = p.maker.load(Ordering::Relaxed);
    let Some(i) = maker.checked_sub(1) else { return };
    let Some(handle) = WORKER_THREADS.get(i).map(|h| h.load(Ordering::Relaxed)).filter(|&h| h != 0) else {
        return;
    };
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Threading::{SetThreadPriority, THREAD_PRIORITY_NORMAL};
    // SAFETY: a worker's thread handle, open for the process's life; a
    // thread that has ended is not changed by it.
    let _ = unsafe { SetThreadPriority(HANDLE(handle as *mut _), THREAD_PRIORITY_NORMAL) };
    // Marked after the raise: a worker that looked at its mark just before
    // keeps the raise for one pipeline more, never for good.
    if let Some(raised) = WORKER_RAISED.get(i) {
        raised.store(true, Ordering::Relaxed);
    }
    if RAISED.fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::debug!(
            worker = i,
            "pipelines: a draw or dispatch asked for one a background worker was making, the worker raised \
             (the first)"
        );
    }
}

/// What a pipeline worker makes ([`role`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    /// Anything queued.
    Any,
    /// What the title asks for, and the first lane: not the rest.
    Foreground,
    /// Nothing: the worker ends.
    Leave,
}

/// What worker `index` of `workers` makes: anything while the title is
/// held, and with an `all` hold. After a `drawn` hold (`after_drawn`) worker
/// 0 makes only what the title asks for and the first lane, so a draw that
/// waits finds a worker free; the next `background` make the rest too (at a
/// lower priority, `workers`); the others end. A single worker makes
/// anything.
fn role(index: usize, workers: usize, background: usize, after_drawn: bool) -> Role {
    if !after_drawn || workers < 2 {
        return Role::Any;
    }
    match index {
        0 => Role::Foreground,
        i if i <= background => Role::Any,
        _ => Role::Leave,
    }
}

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads.
const WAIT_BUDGET: Duration = Duration::from_millis(500);

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    let frame = crate::frame::current();
    if p.asked.load(Ordering::Relaxed) == u64::MAX
        && p.asked.compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed).is_ok()
    {
        if let Some(base) = &p.base {
            // The next start makes the variant with its pipeline ([`listed`]).
            super::created::note_quad(&base.key);
        }
        // The next start keeps it once made ([`drawn_before`]); a `drawn`
        // hold makes it first ([`Pending::first_lane`]).
        if keep_drawn() {
            if p.computes() {
                super::created::note_dispatched(&p.key);
            } else {
                super::created::note_drawn(&p.key);
            }
        }
        // For the minute's count of the pipelines in use, and for what may be let go
        // (`super::release`): once for each pipeline, at its first ask.
        if p.computes() {
            COMPUTE_ASKED.fetch_add(1, Ordering::Relaxed);
        } else {
            ASKED_GRAPHICS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(p.clone());
        }
    }
    if p.made.get().is_none() {
        start(p, REQUESTED);
        raise_maker(p);
        if !p.lasting()
            && let Some(budget) = pipeline_wait_budget()
        {
            wait_budgeted(p, frame, budget);
            if p.made.get().is_none() {
                note_budget_drop(p, frame, budget);
            }
        } else if waits_for_all() {
            wait_for(p, frame);
        } else {
            wait(p, frame);
            if p.made.get().is_none() && p.lasting() && p.asked.load(Ordering::Relaxed) == frame {
                wait_lasting(p, frame);
            }
        }
    }
    let host = p.made.get()?.as_ref()?;
    // A host object that can be let go (`SIMONE_PIPELINE_RELEASE`, a graphics pipeline): the
    // ask is noted, and an object that was let go is made again before the draw binds it
    // (`super::release`).
    if host.pso.may_go() && !asked_now(p, host, frame) {
        return None;
    }
    Some(host)
}

/// The graphics pipelines a draw asked for in this run, in the order of their first asks
/// ([`ready`]); never shortened. `super::release` counts over them once a minute and lets go
/// of the host objects of the ones no draw asked for in a long time.
static ASKED_GRAPHICS: Mutex<Vec<Arc<Pending>>> = Mutex::new(Vec::new());

/// The graphics pipelines draws asked for after the first `known` of them. The lock is held
/// for the copy of the new ones alone (a few a minute once the world runs), not for the count.
pub(super) fn asked_since(known: usize) -> Vec<Arc<Pending>> {
    let asked = ASKED_GRAPHICS.lock().unwrap_or_else(|e| e.into_inner());
    asked.get(known..).map_or_else(Vec::new, <[_]>::to_vec)
}

/// The compute pipelines dispatches asked for in this run, counted at their first ask
/// ([`ready`]). They take the driver's space as the graphics ones do and are never let go.
static COMPUTE_ASKED: AtomicU64 = AtomicU64::new(0);

/// [`COMPUTE_ASKED`], for `super::release`'s minute line.
pub(super) fn compute_asked() -> u64 {
    COMPUTE_ASKED.load(Ordering::Relaxed)
}

/// Notes an ask for `host`, the host pipeline of `p`, in this second of the world, and makes
/// its host object again from its blob if it was let go (`super::release`): on this thread,
/// as a graphics pipeline released after its warm-up is made at its first draw ([`claim`]).
/// Whether the pipeline can be bound: not if the host did not make it again
/// (the draw is left out, and an ask of the next second tries again).
fn asked_now(p: &Pending, host: &HostPipeline, frame: u64) -> bool {
    use super::release::{self, Back};
    if host.pso.asked(release::world_now()) == release::HERE {
        return true;
    }
    let _zone = simone_tracy::zone!("pipeline: host object made again");
    let _noted = crate::stall::doing(crate::stall::Doing::PipelineMake, frame);
    let started = Instant::now();
    let again = || {
        let again = match &p.base {
            None => HostPipeline::new(&p.shaders, p.graphics.as_deref(), false),
            Some(base) => HostPipeline::new(&p.shaders, base.graphics.as_deref(), true),
        }?;
        // Only the host's object of the new one is taken; the rest of it is what `host` has,
        // and the draws go by `host`. So the new one has to be the same kind of pipeline:
        // one the host made without the rectangles' geometry stage this time (it refused
        // the stage) would be drawn with as if it had it.
        let kind = |p: &HostPipeline| (p.mesh, p.rects, p.quad_stage);
        if kind(&again) != kind(host) {
            return None;
        }
        again.pso.into_object()
    };
    let (now, try_s) = (release::world_now(), release::seconds());
    // What the blobs' code measures from here is this creation's.
    super::blobs::take_took();
    let back = host.pso.come_back(now, try_s, again);
    release::came_back(back, started.elapsed(), super::blobs::take_took(), &p.key);
    matches!(back, Back::WasThere | Back::Made)
}

/// The minute's count over `asked`, the graphics pipelines draws asked for
/// ([`asked_since`]), in world second `now`; and, with `releasing` (the switch of
/// `super::release` is on), the ones whose host object may be let go at all, for its rule to
/// choose from (`super::release::choose`), by a look without their locks. Never one whose
/// draw would be lost for good if it were not there in time ([`Pending::lasting`]). On the
/// thread of `super::release`; no lock is held.
pub(super) fn in_use(
    asked: &[Arc<Pending>],
    now: u32,
    releasing: bool,
) -> (
    super::release::InUse,
    Vec<super::release::Candidate<Arc<Pending>>>,
) {
    let mut in_use = super::release::InUse::default();
    let mut could = Vec::new();
    for p in asked {
        let Some(host) = p.graphics_made() else {
            continue;
        };
        let seen = host.pso.look();
        in_use.note(now, &seen);
        if releasing
            && seen.here
            && host.pso.may_go()
            && let Some(asked) = seen.asked
            && !p.lasting()
        {
            could.push(super::release::Candidate {
                asked,
                back: seen.back,
                of: p.clone(),
            });
        }
    }
    (in_use, could)
}

/// Lets the host object of `p` go if `still` says so of what its slot says now (the world
/// seconds of its last ask and of its coming back, `super::release::still`); whether it
/// went. Never a compute pipeline's, and never one whose draw would be lost for good if it
/// were not there in time ([`Pending::lasting`]).
pub(super) fn let_go(p: &Pending, still: impl FnOnce(Option<u32>, Option<u32>) -> bool) -> bool {
    let Some(host) = p.graphics_made() else {
        return false;
    };
    if p.lasting() {
        return false;
    }
    // Dropped here, outside the slot's lock: the slot's reference. A list that set the
    // pipeline has its own until it is cleared.
    host.pso.let_go(still).is_some()
}

/// Pipelines the wait budget dropped a draw of ([`note_budget_drop`]).
static BUDGET_DROPPED: AtomicU64 = AtomicU64::new(0);

/// The wait budget (`SIMONE_PIPELINE_WAIT_MS`) ended with `p` not made: the
/// draw with it is dropped. Said in the log at the first drop of each
/// pipeline, with the title's names of its shaders, for the first 32
/// pipelines and then at each power of two ([`budget_drop_said`]): which
/// draws a run lost, in a release build too. A later drop with the same
/// pipeline costs one load.
fn note_budget_drop(p: &Pending, frame: u64, budget: Duration) {
    if p.budget_dropped.load(Ordering::Relaxed) || p.budget_dropped.swap(true, Ordering::Relaxed) {
        return;
    }
    let nth = BUDGET_DROPPED.fetch_add(1, Ordering::Relaxed) + 1;
    if budget_drop_said(nth) {
        tracing::info!(
            nth,
            frame,
            budget_ms = budget.as_millis() as u64,
            pipeline = %p.key,
            quad_mask_variant = p.base.is_some(),
            shaders = %p.named(),
            "pipeline: a draw dropped, its pipeline was not made within the wait budget (SIMONE_PIPELINE_WAIT_MS; \
             the first drop with this pipeline, said for the first 32 pipelines and then at each power of two)"
        );
    }
}

/// Whether the first drop of the `nth` pipeline the wait budget dropped a
/// draw of is said in the log ([`note_budget_drop`]).
fn budget_drop_said(nth: u64) -> bool {
    nth <= 32 || nth.is_power_of_two()
}

fn parse_wait_budget(raw: Option<&str>) -> Option<Duration> {
    let ms = raw?.trim().parse::<u64>().ok()?;
    (ms > 0).then(|| Duration::from_millis(ms))
}

/// Opt-in per-frame wait budget (`SIMONE_PIPELINE_WAIT_MS=<ms>`) for
/// non-lasting graphics pipelines. Unset or 0 keeps the default wait path.
fn pipeline_wait_budget() -> Option<Duration> {
    static BUDGET: OnceLock<Option<Duration>> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let budget = parse_wait_budget(std::env::var("SIMONE_PIPELINE_WAIT_MS").ok().as_deref());
        if let Some(d) = budget {
            tracing::info!(
                budget_ms = d.as_millis() as u64,
                "pipelines: graphics pipelines use opt-in per-frame wait budget (SIMONE_PIPELINE_WAIT_MS)"
            );
        }
        budget
    })
}

/// Whether a draw or dispatch whose pipeline is being made waits for it,
/// however long that takes: nothing is dropped for a pipeline that is
/// being made. On where the title's watchdog can be fed
/// ([`feed_watchdog_at`]: this build of the title); otherwise the frame's
/// budget ([`wait`]) and the waits past it ([`wait_lasting`]).
///
/// Two cold runs dropped the first frames of work the title
/// sets up once and then carries from frame to frame (hair strands, the
/// sky's and the lights' caches), and stayed wrong minutes after every
/// pipeline was made (hair broken, the scene darker); a warm run,
/// same build, dropped almost nothing and was right. A warm run's late
/// pipeline is rare (18 first drops in all of it) and costs one load or
/// compile (a tenth of a second mostly; graphics ones are made on the
/// waiting thread), so it is waited for too.
fn waits_for_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = HEARTBEAT.load(Ordering::Relaxed) != 0;
        tracing::info!(
            on,
            "pipelines: draws and dispatches wait for every pipeline being made, however long (where the title's \
             watchdog is fed)"
        );
        on
    })
}

/// The title's watchdog heartbeat (0: not known for this build).
static HEARTBEAT: AtomicUsize = AtomicUsize::new(0);

/// The title's watchdog heartbeat is at `at` (`simone_loader::watchdog_heartbeat`).
pub(crate) fn feed_watchdog_at(at: usize) {
    HEARTBEAT.store(at, Ordering::Relaxed);
    feeder();
}

/// Whether the watchdog is fed for the whole run and not only while a title
/// thread waits for a pipeline: with GPU-based validation on
/// (`SIMONE_D3D12_GBV` with the debug layer; `crate::host`). Validation
/// patches every shader, a pipeline's first use then takes a third of a
/// second to a second with no title thread in [`wait_for`], and the
/// world's first frame outlasts the watchdog's 30 seconds (one run
/// was ended by the watchdog). A frame's time under validation
/// says nothing the watchdog should judge.
fn feeds_always() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("SIMONE_D3D12_DEBUG").is_some()
            && std::env::var_os("SIMONE_D3D12_GBV").is_some()
    })
}

/// Title threads waiting in [`wait_for`] now.
static IN_WAIT: AtomicU64 = AtomicU64::new(0);

/// A stretch of time in which title threads waited for pipelines
/// ([`wait_for`]), from the first wait to the last one's end with less
/// than a second between waits.
struct Episode {
    began: Instant,
    frame: u64,
    /// Library loads and compiles so far when it began, and those made by
    /// title threads ([`MADE_HERE`]).
    made: u64,
    here: u64,
    waits: u64,
    longest: Duration,
    /// When the last wait ended (`None` while one is under way).
    ended: Option<Instant>,
    /// When it was last said while under way ([`tell_episode`]).
    told: Option<Instant>,
}

static EPISODE: Mutex<Option<Episode>> = Mutex::new(None);

/// Library loads and compiles so far.
fn made_so_far() -> u64 {
    super::blobs::MADE.load(Ordering::Relaxed) + super::blobs::LOADED.load(Ordering::Relaxed)
}

/// Episodes under a second, and their milliseconds (said in the
/// "host pipelines: all made" line).
static SHORT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` until it is made: on this thread if no worker has taken
/// it, else until the worker is done. The watchdog is fed meanwhile
/// ([`feeder`]).
///
/// A compute pipeline is made here too, not put at the front of the queue
/// for a worker: in one cold run a thread that waited hid the title's next
/// dispatch, so one pipeline was made at a time (240 compute
/// pipelines, one or two in flight, 7 of the 8 workers idle). With every
/// pipeline queued at creation ([`created`]) the workers are all busy, and
/// a pipeline put at the front waited for one of them to come free; made
/// here, the title's next need is a compiler of its own beside the
/// workers. (The budgeted waits leave compute to the workers: a compile
/// can take many seconds, and those waits can end.)
fn wait_for(p: &Arc<Pending>, frame: u64) {
    let _zone = simone_tracy::zone!("pipeline: wait until made");
    feeder();
    if IN_WAIT.fetch_add(1, Ordering::Relaxed) == 0 {
        let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
        match episode.as_mut() {
            Some(e) => e.ended = None,
            None => {
                *episode = Some(Episode {
                    began: Instant::now(),
                    frame,
                    made: made_so_far(),
                    here: MADE_HERE.load(Ordering::Relaxed),
                    waits: 0,
                    longest: Duration::ZERO,
                    ended: None,
                    told: None,
                })
            }
        }
    }
    let started = Instant::now();
    let here = claim(p);
    if here {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineMake, frame);
        make_here(p);
    } else {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineWait, frame);
        let (lock, done) = &DONE;
        let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut said = Duration::from_secs(60);
        while p.made.get().is_none() {
            held = done.wait_timeout(held, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0;
            if started.elapsed() >= said {
                said *= 2;
                tracing::warn!(
                    s = started.elapsed().as_secs(),
                    being_made = waiting(),
                    shaders = ?p.shaders,
                    "pipeline: a draw or dispatch is still waiting for it"
                );
            }
        }
    }
    let waited = started.elapsed();
    if long_in_play(waited, holding_input()) {
        // Said for the first 16 and then at each power of two: which pipeline
        // a frame of the world stood for, and whether this thread made it.
        static SAID: AtomicU64 = AtomicU64::new(0);
        let nth = SAID.fetch_add(1, Ordering::Relaxed) + 1;
        if nth <= 16 || nth.is_power_of_two() {
            tracing::info!(
                ms = waited.as_millis() as u64,
                made_by_this_thread = here,
                compute = p.computes(),
                lasting = p.lasting(),
                shaders = ?p.shaders,
                nth,
                "pipeline: a draw or dispatch waited for its pipeline in play"
            );
        }
    }
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = episode.as_mut() {
        e.waits += 1;
        e.longest = e.longest.max(waited);
        if IN_WAIT.fetch_sub(1, Ordering::Relaxed) == 1 {
            e.ended = Some(Instant::now());
        }
    } else {
        IN_WAIT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A wait for a pipeline long enough to be seen as a hitch.
const LONG_WAIT: Duration = Duration::from_millis(250);

/// Whether a wait of `waited` is said in the log ([`wait_for`]): a long one
/// once the title has its input (while it is held at its menu every draw
/// waits for the pipelines being made, and the count across the top says so).
fn long_in_play(waited: Duration, holding: bool) -> bool {
    !holding && waited >= LONG_WAIT
}

/// Ends the episode if no wait is under way and the last ended a second
/// ago or more: said in a line if it took a second or more.
fn end_episode() {
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_ref() else { return };
    let Some(ended) = e.ended else { return };
    if IN_WAIT.load(Ordering::Relaxed) != 0 || ended.elapsed() < Duration::from_secs(1) {
        return;
    }
    let took = ended.duration_since(e.began);
    if took >= Duration::from_secs(1) {
        tracing::debug!(
            frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
            first_frame = e.frame,
            s = format_args!("{:.1}", took.as_secs_f64()),
            pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
            waits = e.waits,
            longest_s = format_args!("{:.1}", e.longest.as_secs_f64()),
            still_being_made = waiting(),
            "pipelines: title threads waited for pipelines being made"
        );
    } else {
        SHORT[0].fetch_add(1, Ordering::Relaxed);
        SHORT[1].fetch_add(took.as_millis() as u64, Ordering::Relaxed);
    }
    *episode = None;
}

/// Says an episode under way every 30 s (its end is said by
/// [`end_episode`]; in one run it never ended, and no single wait reached
/// the minute that [`wait_for`] warns at): how long so far, the pipelines
/// made meanwhile (by anyone: loaded or compiled), and who is making what.
fn tell_episode() {
    const EVERY: Duration = Duration::from_secs(30);
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_mut() else { return };
    if e.told.unwrap_or(e.began).elapsed() < EVERY {
        return;
    }
    e.told = Some(Instant::now());
    let workers = WORKERS.load(Ordering::Relaxed);
    let busy = BUSY.load(Ordering::Relaxed);
    tracing::debug!(
        s = e.began.elapsed().as_secs(),
        first_frame = e.frame,
        frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
        pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
        made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
        waits_ended = e.waits,
        title_threads_waiting = IN_WAIT.load(Ordering::Relaxed),
        title_threads_making = HERE_NOW.load(Ordering::Relaxed),
        workers_making = busy,
        workers_idle = workers.saturating_sub(busy),
        being_made = waiting(),
        "pipelines: title threads are waiting for pipelines being made (every 30 s while it lasts)"
    );
}

/// Starts, once, the thread that feeds the title's watchdog twice a second
/// while pipelines are queued or being made ([`WAITING`]) or a title thread
/// waits for one, or all the time ([`feeds_always`]) (its heartbeat changes,
/// as when the title advances: the watchdog ends the title after 30 seconds
/// without a change), and ends the wait episodes ([`end_episode`]).
///
/// While the queue is not empty, and not only while a title thread waits
/// in here: at its start the title maps its memory pool for some hundred
/// frames' worth of time without ending a frame, in no call of ours, and
/// that stretch grows with what the workers compile beside it (2.3 s with
/// every pipeline loaded from its blob in one run; with the blobs refused
/// and compiled anew, 88 s in another, and three more were ended by
/// the watchdog 30 s into it with no wait of ours under way).
fn feeder() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("simone-watchdog-feed".into()).spawn(|| {
            let mut fed = false;
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let at = HEARTBEAT.load(Ordering::Relaxed);
                if at != 0
                    && (queue_feeds()
                        || IN_WAIT.load(Ordering::Relaxed) != 0
                        || AT_PHASES.load(Ordering::Relaxed)
                        || feeds_always())
                {
                    // SAFETY: the heartbeat of this build of the title
                    // (`simone_loader::watchdog_heartbeat`), an aligned
                    // 8-byte value in its mapped data; the title only
                    // stores times there and compares them.
                    unsafe { (*(at as *const AtomicU64)).fetch_add(1, Ordering::Relaxed) };
                    FEEDS.fetch_add(1, Ordering::Relaxed);
                    if !fed {
                        fed = true;
                        if feeds_always() {
                            tracing::info!("title's watchdog: fed for the whole run (GPU-based validation is on)");
                        } else {
                            tracing::info!("title's watchdog: fed while pipelines are being made");
                        }
                    }
                }
                end_episode();
                tell_episode();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "title's watchdog: no thread to feed it");
        }
    });
}

/// Times the watchdog was fed ([`feeder`]).
static FEEDS: AtomicU64 = AtomicU64::new(0);

/// Whether the queue feeds the watchdog ([`feeder`]): while anything is
/// queued or being made; after a `drawn` hold ([`hold_drawn`]) while the
/// first lane has any, not for the rest: that is made beside a world that
/// advances, for minutes in which a title that stalls would not be ended
/// by its watchdog (a title thread that waits for one of the rest feeds it,
/// [`IN_WAIT`]). Not before the title's first creation: what is queued from
/// the device's making on ([`device_made`]) holds nothing of the title's up.
fn queue_feeds() -> bool {
    if HELD_FROM.get().is_none() {
        return false;
    }
    if DRAWN_RELEASED.load(Ordering::Relaxed) {
        FIRST_WAITING.load(Ordering::Relaxed) != 0
    } else {
        WAITING.load(Ordering::Relaxed) != 0
    }
}

/// The waits past the frame's budget ([`wait_lasting`]) go only to work
/// the title asks for once (as first made they did not):
///
/// - Only in the frame a pipeline is first asked for. A program the title
///   runs every frame asks again in the next one and loses one frame's
///   output; one it runs once has no next frame. At world entry in one cold run
///   753 pipelines' lasting work and 562 others
///   were dropped in one frame; "made after drops" showed most of them
///   running every frame (CS_ComputeImposterTransform: 16,294 dispatches
///   dropped over 54 frames), and 15 of the 17 waits were lost, at
///   4 s a frame, until the 60 s the run had were gone.
/// - The pipeline waited for goes to the front of the queue: it waited
///   behind the 1,145 asked for before it, which a 4 s wait cannot outlast.
/// - In place of 60 s per run: waits bank a quarter of the time that
///   passes, up to this, so later once-work (a character baked as it
///   streams in) still finds some, and frames are held for no more than a
///   quarter of any long stretch.
const LASTING_BANK: Duration = Duration::from_secs(8);

/// Puts `p`, asked for and not taken by a worker yet, at the front of the queue.
fn bump(p: &Arc<Pending>) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.queue_state.load(Ordering::Relaxed) == REQUESTED {
        // The entry further back is passed over once a worker has taken it.
        queue.requested.push_front(p.clone());
    }
}

/// A draw or dispatch keeps what it would write when its pipeline is still
/// being made:
///
/// - A graphics pipeline no worker has taken yet is made by the title's
///   thread that waits for it, within the frame's wait ([`wait`]), not
///   behind the queued ones. In one run the workers were
///   at the compute programs a change had made new (1,757 queued), and the
///   decoration bake's first draw (`PS_BakeDecorations`) waited
///   its 500 ms for one of them to come free and was dropped: its pipeline
///   was made 0.8 s after its first bind, the driver's part in 11 ms.
///   Graphics pipelines took a driver at most 2.1 s in those runs
///   (90% under 0.45 s); compute pipelines up to 14 s (90% under 2.6 s),
///   and are left to the workers.
/// - A draw or dispatch whose loss lasts ([`Pending::lasting`]) waits on
///   past the frame's wait ([`wait_lasting`]).
///
/// Takes `p` from the queue for the calling thread to make, if it is queued
/// and no worker has taken it ([`Queue::pop`] passes it over then); whether
/// it did.
fn claim(p: &Pending) -> bool {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let state = p.queue_state.load(Ordering::Relaxed);
    if state != QUEUED && state != REQUESTED {
        return false;
    }
    p.queue_state.store(MAKING, Ordering::Relaxed);
    true
}

/// Makes `p` on this thread ([`claim`]ed): counted as a worker counts it,
/// and the last one made says the queue ran out as a worker would (in one run
/// title threads made the last ones of world entry, and the "all
/// made" line after it never came).
fn make_here(p: &Pending) {
    HERE_NOW.fetch_add(1, Ordering::Relaxed);
    let began = Instant::now();
    p.make().add(began.elapsed());
    HERE_NOW.fetch_sub(1, Ordering::Relaxed);
    MADE_HERE.fetch_add(1, Ordering::Relaxed);
    finished(p);
}

/// Pipelines made by the title's threads that waited for them ([`claim`]).
static MADE_HERE: AtomicU64 = AtomicU64::new(0);
/// Title threads making a pipeline now ([`make_here`]), workers making one
/// now, and workers started ([`workers`]).
static HERE_NOW: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);
static WORKERS: AtomicU64 = AtomicU64::new(0);

/// Pipelines being made now, by workers and by title threads.
pub(crate) fn making_now() -> u64 {
    BUSY.load(Ordering::Relaxed) + HERE_NOW.load(Ordering::Relaxed)
}

/// What all of a frame's waits past its budget may take ([`wait_lasting`]).
const LASTING_FRAME: Duration = Duration::from_secs(4);

/// Waits on for `p` after the frame's budget ([`wait`]) when what its draw
/// or dispatch writes would be lost for good: up to [`LASTING_FRAME`] for
/// all of a frame's such waits together, and what is banked
/// ([`LASTING_BANK`]), so no frame is held anywhere near the title's watchdog (about 30 s
/// without its main thread advancing, `simone-loader` `hooks`). A compute
/// pipeline is waited for, not made here: one can take a driver many
/// seconds, and a wait can end.
fn wait_lasting(p: &Arc<Pending>, frame: u64) {
    let _zone = simone_tracy::zone!("pipeline: wait past the frame's budget");
    /// The frame `frame_spent` is of; what was taken of it; what is
    /// banked ([`LASTING_BANK`]) and when that was last counted.
    struct Spent {
        frame: u64,
        frame_spent: Duration,
        bank: Option<(Duration, Instant)>,
    }
    static SPENT: Mutex<Spent> = Mutex::new(Spent {
        frame: u64::MAX,
        frame_spent: Duration::ZERO,
        bank: None,
    });
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame != frame {
            (spent.frame, spent.frame_spent) = (frame, Duration::ZERO);
        }
        let now = Instant::now();
        let (banked, at) = spent.bank.unwrap_or((LASTING_BANK, now));
        let room = (banked + now.duration_since(at) / 4).min(LASTING_BANK);
        spent.bank = Some((room, now));
        let left = LASTING_FRAME.saturating_sub(spent.frame_spent).min(room);
        spent.frame_spent += left;
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = banked.saturating_sub(left);
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    if !p.computes() && claim(p) {
        make_here(p);
    } else {
        bump(p);
        until_made(p, left);
    }
    let waited = started.elapsed().min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame == frame {
            spent.frame_spent = spent.frame_spent.saturating_sub(left - waited);
        }
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = (*banked + (left - waited)).min(LASTING_BANK);
        }
    }
    let kept = p.made.get().is_some();
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::debug!(
            frame,
            ms = waited.as_millis() as u64,
            kept,
            "pipeline: a draw or dispatch whose loss would last waited for it past the frame's budget (the first)"
        );
    });
    KEPT[usize::from(!kept)].fetch_add(1, Ordering::Relaxed);
    KEPT_MS.fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
}

/// Waits past the frames' budgets ([`wait_lasting`]) that ended with the
/// pipeline made, and those that did not; and their milliseconds.
static KEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static KEPT_MS: AtomicU64 = AtomicU64::new(0);

/// Waits until `p` is made or `left` has passed.
fn until_made(p: &Pending, left: Duration) {
    let started = Instant::now();
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// The key of the quad mask variant of the pipeline with `key`.
pub(super) fn quad_key(key: &str) -> String {
    blake3::hash(format!("{key} quad mask").as_bytes()).to_hex()[..32].to_owned()
}

/// Title pipelines by key: the title's creation of one the list named
/// gets the one queued or made already, and so does a second creation of
/// the same.
static SHARED: Mutex<Option<HashMap<String, Arc<Pending>>>> = Mutex::new(None);

/// The one pipeline with `p`'s key.
pub(crate) fn shared(p: Pending) -> Arc<Pending> {
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    shared.get_or_insert_with(HashMap::new).entry(p.key.clone()).or_insert_with(|| Arc::new(p)).clone()
}

/// Hands `p` to the workers unless it is queued or made, or one of its
/// shaders is skipped (`SIMONE_SKIP_PIPELINES`).
fn queue(p: &Arc<Pending>) {
    // One made and released already has its blob: its first draw makes it.
    if p.warmed.load(Ordering::Relaxed) {
        return;
    }
    if super::skipped_shader(&p.shaders).is_none() && !p.shaders.is_empty() {
        start(p, QUEUED);
    }
}

/// At the title's creation of a pipeline: the one with its key, queued for
/// the workers. The first creation starts the listed ones ([`list_work`], if
/// the device's making did not: [`device_made`]) and the hold.
pub(crate) fn created(p: Pending) -> Arc<Pending> {
    static HELD: std::sync::Once = std::sync::Once::new();
    HELD.call_once(|| {
        // (The hold before its beginning: `progress` takes one begun and not held as over.)
        HOLD.store(list_work(), Ordering::Release);
        let _ = HELD_FROM.set(Instant::now());
    });
    CREATED[usize::from(p.computes())].fetch_add(1, Ordering::Relaxed);
    LAST_CREATED_MS.store(held_ms(), Ordering::Relaxed);
    let p = shared(p);
    p.created.store(true, Ordering::Relaxed);
    queue(&p);
    p
}

/// `SIMONE_PIPELINE_EARLY` (default on; `0` or `off`): the work on the listed
/// pipelines begins when the host device is made and not with the title's
/// first creation, 2.7 s later in the runs measured, while the upscalers and
/// the frame generation start.
fn early() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_early(std::env::var("SIMONE_PIPELINE_EARLY").ok().as_deref()))
}

fn parse_early(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off"))
}

/// The host device is made: the work on the listed pipelines begins
/// ([`early`]), if pipelines are kept on disk (not in a tool or a test).
///
/// Nothing a pipeline is made from changes after this: the device's making
/// ends with the settings a translation reads (wave widths, barycentrics, the
/// card), the static samplers' places (`super::samplers::prime`) and the
/// blobs' folder. What starts beside it on the title's side (the upscalers,
/// the frame generation) uses the same free-threaded device. Called while the
/// host is still being handed out: a thread started here that asks for the
/// host waits until it is, so this must not ask for it itself.
pub(super) fn device_made() {
    if super::blobs::dir().is_some() && early() {
        list_work();
    }
}

/// Queues every pipeline the list of earlier runs names
/// (`super::created`), on a thread of its own, and starts the progress
/// ([`progress`]). The title creates its first pipelines in its first
/// seconds, before its menu; from then the workers have the whole set, the
/// second batch included, which the title itself creates only when its
/// world loads.
///
/// With each listed pipeline the quad mask variant ([`Pending::quad_of`])
/// if it draws to a target set a variant was drawn with. The title sets a
/// quad sample mask for the fading draws of its G-buffer draw lists, LOD
/// cross-fades and entity alpha, and one title pipeline serves its masked
/// and unmasked draws:
/// which pipelines fade is said only at the draw, but a creation
/// says what it draws to. In one run 382 of the 451 pipelines with a
/// variant drew to the two six-target sets, which 6,924 of the listed
/// creations do.
fn listed() -> bool {
    // What the hold is for, settled before anything is queued: a creation
    // queues in the first lane or behind it by it ([`start`]).
    hold_drawn();
    let _ = WORK_FROM.set(Instant::now());
    // Read beside the list, before the first worker asks.
    let _ = std::thread::Builder::new().name("simone-pipeline-index".into()).spawn(|| {
        super::index::index();
    });
    let spawned = std::thread::Builder::new().name("simone-pipelines-listed".into()).spawn(|| {
        let began = Instant::now();
        let list = super::created::list();
        let bytes = super::created::container_bytes();
        let mut stored = super::created::ListedShaders::new(&bytes);
        let with_variant = super::created::quads();
        let target_sets: HashSet<String> = list
            .iter()
            .filter(|listed| with_variant.contains(&listed.key()))
            .filter_map(|listed| Some(listed.graphics()?.target_set()))
            .collect();
        let [mut queued, mut variants, mut without_shader] = [0u64; 3];
        for listed in &list {
            let shaders: Option<Vec<Arc<Shader>>> = listed
                .shaders
                .iter()
                .map(|(stage, hash)| stored.resolve(stage, hash))
                .collect();
            let Some(shaders) = shaders else {
                without_shader += 1;
                continue;
            };
            let graphics = listed.graphics();
            let variant = graphics.as_ref().is_some_and(|g| target_sets.contains(&g.target_set()));
            let p = shared(Pending::new(shaders, graphics));
            p.listed.store(true, Ordering::Relaxed);
            queue(&p);
            queued += 1;
            if variant {
                queue(&shared(Pending::quad_of(&p)));
                variants += 1;
            }
        }
        LIST_MS.store(began.elapsed().as_millis() as u64, Ordering::Relaxed);
        LISTED_COUNT.store(queued, Ordering::Relaxed);
        tracing::info!(
            listed = list.len(),
            queued,
            quad_mask_variants = variants,
            their_target_sets = target_sets.len(),
            without_a_stored_shader = without_shader,
            ms = began.elapsed().as_millis() as u64,
            "pipelines: those of the title's creations in earlier runs are queued"
        );
        LISTED_QUEUED.store(true, Ordering::Relaxed);
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread to queue the listed ones");
        LISTED_QUEUED.store(true, Ordering::Relaxed);
    }
    progress()
}

/// Starts the work on the listed pipelines ([`listed`]) once. Whether their progress is
/// followed, without which the title is not held ([`progress`]).
fn list_work() -> bool {
    static PROGRESS: OnceLock<bool> = OnceLock::new();
    *PROGRESS.get_or_init(listed)
}

/// When the work on the listed pipelines began ([`list_work`]).
static WORK_FROM: OnceLock<Instant> = OnceLock::new();

/// How long the list took to read and queue, and the pipelines queued from it.
static LIST_MS: AtomicU64 = AtomicU64::new(0);
static LISTED_COUNT: AtomicU64 = AtomicU64::new(0);

/// The title's last creation of a pipeline, in milliseconds of [`held_ms`].
static LAST_CREATED_MS: AtomicU64 = AtomicU64::new(0);

/// What came of a pipeline the workers took ([`Pending::make`]), for [`say_hold`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Part {
    /// Passed over by the index, its shaders not read ([`pass_by_index`]).
    Index,
    /// Passed over by its name, for which its translations were read.
    Hash,
    /// Created from its blob.
    Loaded,
    /// Compiled.
    Made,
    /// Left out, refused, or there already.
    NotMade,
}

/// How many came to each [`Part`], and the workers' time for them in ns.
static PARTS: [[AtomicU64; 2]; 5] = [const { [const { AtomicU64::new(0) }; 2] }; 5];

impl Part {
    fn add(self, took: Duration) {
        let [n, ns] = &PARTS[self as usize];
        n.fetch_add(1, Ordering::Relaxed);
        ns.fetch_add(u64::try_from(took.as_nanos()).unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    /// How many so far, and their seconds.
    fn so_far(self) -> (u64, f64) {
        let [n, ns] = &PARTS[self as usize];
        (n.load(Ordering::Relaxed), ns.load(Ordering::Relaxed) as f64 / 1e9)
    }
}

/// The line of the hold's parts, once it is over: how many pipelines each way of the workers took
/// and their seconds together (all the workers', so more than the hold's own), what was before the
/// title's first creation, and the empty queue at the end.
fn say_hold(held_ms: u64, empty: Duration, unlisted: Option<u64>) {
    let [index, hash, loaded, made, not_made] =
        [Part::Index, Part::Hash, Part::Loaded, Part::Made, Part::NotMade].map(Part::so_far);
    let before = WORK_FROM.get().zip(HELD_FROM.get()).map_or(0, |(work, held)| {
        held.saturating_duration_since(*work).as_millis() as u64
    });
    let s = |part: (u64, f64)| format!("{:.1}", part.1);
    tracing::info!(
        held_ms,
        begun_before_ms = before,
        list_ms = LIST_MS.load(Ordering::Relaxed),
        index_ms = super::index::READ_MS.load(Ordering::Relaxed),
        empty_ms = empty.as_millis() as u64,
        // (`None`: not counted, the queue stood empty for the whole of `HOLD_EMPTY`.)
        unlisted = ?unlisted,
        by_index = index.0,
        by_hash = hash.0,
        loaded = loaded.0,
        made = made.0,
        not_made = not_made.0,
        by_index_s = %s(index),
        by_hash_s = %s(hash),
        loaded_s = %s(loaded),
        made_s = %s(made),
        "pipelines: the hold in parts (the seconds are the workers' together)"
    );
}

/// Whether `p` is passed over because the index of an earlier run finds its blob on disk
/// (`super::index`): it stands as released then, as one passed over by its name does
/// ([`Pending::make`]), and in the queue's last lane to be worked out after the hold. Only what
/// would be made for its blob alone: nothing a draw asked for, in this run or an earlier one, and
/// no compute pipeline.
fn pass_by_index(p: &Arc<Pending>) -> bool {
    if p.computes()
        || p.made.get().is_some()
        || p.asked.load(Ordering::Relaxed) != u64::MAX
        || drawn_before(&p.key)
        || !super::index::index().is_some_and(|index| index.passes(&p.key))
    {
        return false;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    // As in `Pending::make`: an ask before this is seen here, one after it finds the pipeline not
    // queued. So is a wrong line ([`index_was_wrong`]).
    super::index::trusted() && queue.pass(p)
}

/// The name of `p` worked out differs from its line in the index: the index is not gone by any
/// more in this run, and what it passed over is worked out as without it: at once while the title
/// is held, else in its turn after the hold ([`later_due`]).
fn index_was_wrong(p: &Pending, name: Option<&str>) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if !super::index::distrust() {
        return;
    }
    let again = if HOLD.load(Ordering::Relaxed) || HELD_FROM.get().is_none() { queue.requeue_later() } else { 0 };
    PEAK.fetch_max(WAITING.fetch_add(again, Ordering::Relaxed) + again, Ordering::Relaxed);
    AVAILABLE.notify_all();
    drop(queue);
    tracing::warn!(
        pipeline = %p.key,
        name = name.unwrap_or("none"),
        queued_again = again,
        "pipeline index: a line names another blob than the pipeline has, the index is not used any more in this run \
         and is written anew"
    );
}

/// Whether what the index passed over is worked out now, beside the title: once the title has its
/// input, unless `SIMONE_PIPELINE_INDEX=lean` leaves it to the first draws (and no line of the
/// index was wrong).
fn later_due() -> bool {
    HELD_FROM.get().is_some()
        && !HOLD.load(Ordering::Relaxed)
        && (super::index::mode() == super::index::Mode::On || !super::index::trusted())
}

/// The one worker that does it: the last of those that take the rest ([`role`]).
fn later_worker(workers: usize, background: usize, after_drawn: bool) -> usize {
    let last = workers.saturating_sub(1);
    if after_drawn { background.min(last) } else { last }
}

/// What was worked out after the hold: how many, and of them made (the index was right about the
/// name, but the blob was gone since).
static LATER: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The last lane is empty: said once, if there was anything in it.
fn later_over() {
    static SAID: std::sync::Once = std::sync::Once::new();
    let worked_out = LATER[0].load(Ordering::Relaxed);
    if worked_out == 0 {
        return;
    }
    SAID.call_once(|| {
        tracing::info!(
            worked_out,
            made = LATER[1].load(Ordering::Relaxed),
            s_since_the_hold_began = held_ms() / 1000,
            index_right = super::index::trusted(),
            "pipelines: what the index passed over is worked out, beside the title since it got its input"
        );
    });
}

/// Whether [`listed`] has queued all it had.
static LISTED_QUEUED: AtomicBool = AtomicBool::new(false);

/// Whether the title is kept at its menu ([`holding_input`]).
static HOLD: AtomicBool = AtomicBool::new(false);

/// When the hold began (the title's first creation of a pipeline).
static HELD_FROM: OnceLock<Instant> = OnceLock::new();

/// Milliseconds since the hold began.
fn held_ms() -> u64 {
    HELD_FROM.get().map_or(0, |at| at.elapsed().as_millis() as u64)
}

/// A `drawn` hold is over ([`hold_drawn`]): the workers take their roles
/// after it ([`role`]).
static DRAWN_RELEASED: AtomicBool = AtomicBool::new(false);

/// Whether the title gets no input yet: from its first creation of a
/// pipeline until the workers' queue has been empty for [`HOLD_EMPTY`]
/// with the listed pipelines queued, or for less where the list has all the
/// title creates ([`hold_over`]). The title's menu shows and its world
/// does not start; the menu's own first batch is created within 4 s of
/// the first creation (58,003 graphics pipelines), far
/// faster than the workers make it, so a queue that long empty has no
/// more coming before a button is pressed. Held once: the pipelines the title creates
/// later (the second batch of a first run, with no list; tens in play)
/// are made beside the title. With a `drawn` hold ([`hold_drawn`]) the
/// first lane's queue is the one that has to stand empty.
pub fn holding_input() -> bool {
    HOLD.load(Ordering::Relaxed)
}

const HOLD_EMPTY: Duration = Duration::from_secs(3);

/// With a complete list ([`hold_over`]): the title's first batch is created within 4 s of its
/// first creation, one after the other.
const FIRST_BATCH: Duration = Duration::from_secs(4);
const FIRST_BATCH_QUIET: Duration = Duration::from_secs(1);

/// `SIMONE_PIPELINE_HOLD_EMPTY_MS` (0 to 3000, default 250): how long the queue has to stand empty
/// at the end of the hold when the list has every pipeline the title created ([`hold_over`]).
/// 3000: as without a list ([`HOLD_EMPTY`]).
fn short_empty() -> Duration {
    static SHORT_EMPTY: OnceLock<Duration> = OnceLock::new();
    *SHORT_EMPTY.get_or_init(|| parse_short_empty(std::env::var("SIMONE_PIPELINE_HOLD_EMPTY_MS").ok().as_deref()))
}

fn parse_short_empty(value: Option<&str>) -> Duration {
    let ms = value.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(250);
    Duration::from_millis(ms).min(HOLD_EMPTY)
}

/// How the hold stands ([`hold_over`]).
struct HoldLook {
    /// The list of earlier runs is queued.
    listed: bool,
    /// Since the queue is empty.
    empty: Duration,
    /// Since the title's first and since its last creation.
    began: Duration,
    quiet: Duration,
}

/// Whether the hold ends. The empty queue is waited on for the title's creations still to come,
/// which it makes as fast as it can: with nothing new for [`HOLD_EMPTY`] there are none. Where
/// every pipeline of the title's first batch was in the list, and so made already, there is
/// nothing to wait for: the queue has to be empty for `short` then. `complete` says whether it
/// was (asked last, it looks at every pipeline); the batch counts as created once
/// [`FIRST_BATCH`] has passed since its first and [`FIRST_BATCH_QUIET`] since its last.
fn hold_over(look: &HoldLook, short: Duration, complete: impl FnOnce() -> bool) -> bool {
    // (A queue empty from before the title's first creation says nothing of it.)
    let empty = look.empty.min(look.began);
    look.listed
        && (empty >= HOLD_EMPTY
            || (empty >= short
                && short < HOLD_EMPTY
                && look.began >= FIRST_BATCH
                && look.quiet >= FIRST_BATCH_QUIET
                && complete()))
}

/// The pipelines the title created that the list does not name; `None` without a list (a first
/// run).
fn unlisted() -> Option<u64> {
    if LISTED_COUNT.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    let unlisted = shared
        .iter()
        .flat_map(HashMap::values)
        .filter(|p| p.created.load(Ordering::Relaxed) && !p.listed.load(Ordering::Relaxed))
        .count();
    Some(unlisted as u64)
}

/// Whether the title stands in [`wait_until_all_made`] (its watchdog is
/// fed meanwhile, [`feeder`]).
static AT_PHASES: AtomicBool = AtomicBool::new(false);

/// Returns when no pipeline is queued or being made: called on the
/// title's thread where the title itself waits for all its pipeline jobs,
/// at the end of the routine that builds its render phases
/// (`frame_render_phases_create`).
/// That routine's constructors create the
/// title's second batch, some 23,500 pipelines, after the start is
/// pressed, and then wait with no limit for the console's compiles; here
/// a creation returns at once, so that wait is over at once and the world
/// started 23 s later with the batch still being made. In a run whose
/// list named the batch ([`listed`]) the queue is empty by then, and this
/// returns at once; in a first run the title stands on its loading screen
/// until the batch is made, the count at the top ([`progress`]).
///
/// With a `drawn` hold ([`hold_drawn`]) only the first lane is waited for
/// ([`FIRST_WAITING`]); the rest goes on being made beside the world.
pub fn wait_until_all_made() {
    let began = Instant::now();
    let drawn = hold_drawn();
    let counted = if drawn { &FIRST_WAITING } else { &WAITING };
    let waiting = counted.load(Ordering::Relaxed);
    feeder();
    AT_PHASES.store(true, Ordering::Relaxed);
    while counted.load(Ordering::Relaxed) > 0 {
        std::thread::sleep(Duration::from_millis(50));
    }
    AT_PHASES.store(false, Ordering::Relaxed);
    if drawn {
        tracing::info!(
            queued_at_its_start = waiting,
            ms = began.elapsed().as_millis() as u64,
            still_made_in_the_background = WAITING.load(Ordering::Relaxed),
            "pipelines: the title's render phases are built, it was held until those drawn and dispatched before \
             were made (SIMONE_PIPELINE_HOLD=drawn)"
        );
        return;
    }
    tracing::info!(
        queued_at_its_start = waiting,
        ms = began.elapsed().as_millis() as u64,
        "pipelines: the title's render phases are built, it was held until every queued pipeline was made"
    );
}

/// Pipelines made of those ever queued (by workers and by title threads).
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// Of [`WAITING`]: those queued in the first lane ([`Queue::push`]) and not
/// made yet; and of [`FINISHED`], those of the first lane.
static FIRST_WAITING: AtomicU64 = AtomicU64::new(0);
static FIRST_FINISHED: AtomicU64 = AtomicU64::new(0);

/// `p` left the queue made.
fn finished(p: &Pending) {
    FINISHED.fetch_add(1, Ordering::Relaxed);
    if p.first.swap(false, Ordering::Relaxed) {
        FIRST_FINISHED.fetch_add(1, Ordering::Relaxed);
        FIRST_WAITING.fetch_sub(1, Ordering::Relaxed);
    }
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        say_drained();
    }
}

/// Starts the thread that shows the queue's progress across the top of
/// the picture while pipelines are being made, a bar and "made / of" for
/// the batch since the queue was last empty (while the title is held, and
/// later for a batch of [`SHOWN_FROM`] or more), and that ends the hold.
///
/// With a `drawn` hold ([`hold_drawn`]) the count and the hold are those of
/// the first lane ([`FIRST_WAITING`]); what is made after it in the
/// background is not shown, and said in a line when it is all made.
///
/// Whether the thread runs: without it the title is not held at all.
fn progress() -> bool {
    /// A batch smaller than this after the hold is not shown: a handful
    /// made in play would flash the bar.
    const SHOWN_FROM: u64 = 10;
    let drawn = hold_drawn();
    let (counted, done) = if drawn { (&FIRST_WAITING, &FIRST_FINISHED) } else { (&WAITING, &FINISHED) };
    let spawned = std::thread::Builder::new().name("simone-pipelines-progress".into()).spawn(move || {
        // What was finished when the batch began, and since when the queue is empty.
        let mut batch_from = done.load(Ordering::Relaxed);
        let mut empty_since: Option<Instant> = None;
        let mut shown: Option<(u64, u64)> = None;
        // After a `drawn` hold: when it ended, and all that was finished then.
        let mut background: Option<(Instant, u64)> = None;
        // The title's pipelines the list lacks: counted again only while there were none.
        let mut lacking: Option<u64> = None;
        loop {
            std::thread::sleep(Duration::from_millis(250));
            if let Some((since, from)) = background
                && WAITING.load(Ordering::Relaxed) == 0
            {
                background = None;
                tracing::info!(
                    made = FINISHED.load(Ordering::Relaxed).saturating_sub(from),
                    s = since.elapsed().as_secs(),
                    workers_raised_for_waits = RAISED.load(Ordering::Relaxed),
                    "pipelines: the rest is made, in the background since the title got its input \
                     (SIMONE_PIPELINE_HOLD=drawn)"
                );
            }
            let waiting = counted.load(Ordering::Relaxed);
            let made = done.load(Ordering::Relaxed).saturating_sub(batch_from);
            let of = made + waiting;
            let hold = HOLD.load(Ordering::Relaxed);
            if waiting == 0 {
                let since = *empty_since.get_or_insert_with(Instant::now);
                let held = Duration::from_millis(held_ms());
                let look = HoldLook {
                    listed: LISTED_QUEUED.load(Ordering::Relaxed),
                    empty: since.elapsed(),
                    began: held,
                    quiet: held.saturating_sub(Duration::from_millis(LAST_CREATED_MS.load(Ordering::Relaxed))),
                };
                let complete = || {
                    if lacking.is_none_or(|n| n == 0) {
                        lacking = unlisted();
                    }
                    lacking == Some(0)
                };
                if hold && hold_over(&look, short_empty(), complete) {
                    {
                        // Under the queue's lock, then every worker
                        // looks at its role again ([`next`]).
                        let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                        HOLD.store(false, Ordering::Relaxed);
                        DRAWN_RELEASED.store(drawn, Ordering::Relaxed);
                        AVAILABLE.notify_all();
                    }
                    let held_ms = held.as_millis() as u64;
                    if drawn {
                        background = Some((Instant::now(), FINISHED.load(Ordering::Relaxed)));
                        tracing::info!(
                            made,
                            held_ms,
                            made_in_the_background = WAITING.load(Ordering::Relaxed),
                            background_workers = background_workers(),
                            "pipelines: those drawn and dispatched before are made, the title gets its input \
                             (SIMONE_PIPELINE_HOLD=drawn)"
                        );
                    } else {
                        tracing::info!(
                            made,
                            held_ms,
                            "pipelines: every queued one is made, the title gets its input"
                        );
                    }
                    say_hold(held_ms, look.empty.min(look.began), lacking);
                    super::index::save(1);
                }
                // (Before the title's first creation the count goes on.)
                if !HOLD.load(Ordering::Relaxed) && HELD_FROM.get().is_some() {
                    batch_from = done.load(Ordering::Relaxed);
                    if shown.take().is_some() {
                        crate::overlay::hide_top();
                    }
                    continue;
                }
            } else {
                empty_since = None;
            }
            if HELD_FROM.get().is_some() && (hold || of >= SHOWN_FROM) && shown != Some((made, of)) {
                shown = Some((made, of));
                crate::overlay::show_at_top(progress_panel(made, of));
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread for their progress, the title is not held at its menu");
        return false;
    }
    true
}

/// The progress panel: the count, a bar under it, and what to do meanwhile.
fn progress_panel(made: u64, of: u64) -> crate::overlay::Panel {
    use crate::overlay::{Band, Panel, Row, Span, Tone};
    const COLUMNS: u16 = 50;
    // Mostly taken from the cache (a start after the first, or an update that kept the shaders): said so, so a
    // load is not taken for a compile (from MrEikka/jaxe v2026.12.06.14).
    let (loaded, made_blobs) = (
        super::blobs::LOADED.load(std::sync::atomic::Ordering::Relaxed),
        super::blobs::MADE.load(std::sync::atomic::Ordering::Relaxed),
    );
    let from_cache = loaded > 0 && loaded * 2 >= made_blobs.max(1);
    let title = if from_cache { "Loading pipelines from the cache" } else { simone_core::i18n::text("overlay.compiling_pipelines") };
    let hint: &str = if from_cache {
        "From the cache: quick, nothing is compiled."
    } else {
        "Compiled once; after an update 15+ minutes."
    };
    let count = format!("{made} / {of}");
    let count_w = simone_core::i18n::display_width(&count) as u16;
    let filled = if of == 0 { u16::MAX } else { (made * u64::from(u16::MAX) / of) as u16 };
    Panel {
        columns: COLUMNS,
        rows: vec![
            Row {
                band: Band::Plain,
                spans: vec![
                    Span { column: 0, text: title.into(), tone: Tone::Text },
                    Span { column: COLUMNS.saturating_sub(count_w), text: count, tone: Tone::Value },
                ],
            },
            Row { band: Band::Meter { parts: vec![(filled, [120, 170, 255])], mark: None, thick: 4 }, spans: Vec::new() },
            Row { band: Band::Plain, spans: vec![Span { column: 0, text: hint.into(), tone: Tone::Dim }] },
        ],
    }
}

/// Title pipelines created (with shaders): graphics and mesh, compute.
static CREATED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` while frame `frame` has budget left ([`WAIT_BUDGET`]).
///
/// The frame's budget is one for all threads together: a thread that
/// waits takes what is left of it and gives back what it did not use.
/// Counted only when a wait had ended, the budget was one per thread: each
/// of the title's five recording threads began its first wait of a frame
/// with nothing counted yet and waited the whole half second, 2.5 s of
/// waiting in every frame in which pipelines were being made (several runs:
/// "2504 ms waiting for pipelines" in each such frame).
fn run_with_frame_budget(
    spent_lock: &Mutex<(u64, Duration)>,
    budget: Duration,
    frame: u64,
    f: impl FnOnce(Duration),
) {
    let left = {
        let mut spent = spent_lock.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = budget.saturating_sub(spent.1);
        spent.1 += left;
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    f(left);
    let waited = started.elapsed().min(left);
    {
        let mut spent = spent_lock.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            spent.1 = spent.1.saturating_sub(left - waited);
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
}

fn wait(p: &Pending, frame: u64) {
    let _zone = simone_tracy::zone!("pipeline: wait in the frame's budget");
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now).
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(&SPENT, WAIT_BUDGET, frame, |left| {
        // (A graphics pipeline takes a driver well under the budget mostly;
        // one made here can take longer, and the frame's budget is spent then.)
        if !p.computes() && claim(p) {
            make_here(p);
        } else {
            until_made(p, left);
        }
    });
}

/// Waits up to `budget` per title frame (shared across all threads) for a
/// worker to finish `p`, never calling `make_here()` on the title thread.
fn wait_budgeted(p: &Pending, frame: u64, budget: Duration) {
    let _zone = simone_tracy::zone!("pipeline: budgeted worker wait");
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(&SPENT, budget, frame, |left| {
        until_made(p, left);
    });
}

/// Where a pipeline stands with the makers.
const NOT_QUEUED: u8 = 0;
/// Listed, or created by the title, and asked for by nothing yet.
const QUEUED: u8 = 1;
/// A draw or dispatch asks for it now ([`ready`]): ahead of the queued.
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

/// The workers' queue: what a draw or dispatch asks for, then the first
/// lane (a `drawn` hold's, [`hold_drawn`]; empty with an `all` hold), then
/// the rest in the order queued. Behind them, not queued and counted by
/// nothing, what the index passed over ([`pass_by_index`]).
struct Queue {
    first: VecDeque<Arc<Pending>>,
    queued: VecDeque<Arc<Pending>>,
    requested: VecDeque<Arc<Pending>>,
    later: VecDeque<Arc<Pending>>,
}

/// The first entry of `lane` that still stands at `state`, taken off it.
fn take_at(lane: &mut VecDeque<Arc<Pending>>, state: u8) -> Option<Arc<Pending>> {
    std::iter::from_fn(|| lane.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == state)
}

impl Queue {
    const fn new() -> Self {
        Self {
            first: VecDeque::new(),
            queued: VecDeque::new(),
            requested: VecDeque::new(),
            later: VecDeque::new(),
        }
    }

    /// Passes over `p`, taken by a worker, unless a draw has asked for it: it stands as released,
    /// its blob on disk, and in the last lane. Whether it did.
    fn pass(&mut self, p: &Arc<Pending>) -> bool {
        if p.asked.load(Ordering::Relaxed) != u64::MAX {
            return false;
        }
        p.warmed.store(true, Ordering::Relaxed);
        p.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        self.later.push_back(p.clone());
        true
    }

    /// The next of the last lane that no draw asked for since; it is made as one of the rest is
    /// ([`Pending::make`]).
    fn pop_later(&mut self) -> Option<Arc<Pending>> {
        let p = take_at(&mut self.later, NOT_QUEUED)?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }

    /// Queues what is in the last lane among the rest, as if never passed over. How many.
    fn requeue_later(&mut self) -> u64 {
        let mut again = 0;
        while let Some(p) = take_at(&mut self.later, NOT_QUEUED) {
            p.warmed.store(false, Ordering::Relaxed);
            p.queue_state.store(QUEUED, Ordering::Relaxed);
            self.queued.push_back(p);
            again += 1;
        }
        again
    }

    /// Queues a pipeline (in the first lane if `first`, and counted in it
    /// then: [`Pending::first`]), or puts a queued one among those asked
    /// for. Returns whether it is new to the queue, or `None` if nothing
    /// changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8, first: bool) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if first {
            p.first.store(true, Ordering::Relaxed);
            self.first.push_back(p.clone());
        } else {
            self.queued.push_back(p.clone());
        }
        Some(prev == NOT_QUEUED)
    }

    /// The next to make, and whether it is of the rest (not asked for, not
    /// of the first lane); of the rest only if `rest`.
    fn pop(&mut self, rest: bool) -> Option<(Arc<Pending>, bool)> {
        // A requested entry can have been claimed by a title thread ([`claim`]);
        // a queued one can have been asked for since, and claimed.
        let (p, of_rest) = match take_at(&mut self.requested, REQUESTED).or_else(|| take_at(&mut self.first, QUEUED)) {
            Some(p) => (p, false),
            None if rest => (take_at(&mut self.queued, QUEUED)?, true),
            None => return None,
        };
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some((p, of_rest))
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Queues `p`, or puts it ahead of the queued for a draw that asks. Queue
/// changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    // An ask looks under the lock ([`Queue::push`]): a worker may be about
    // to release the pipeline it is making ([`Pending::make`]).
    if priority != REQUESTED && p.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            let began = Instant::now();
            p.make().add(began.elapsed());
        }
        return;
    }
    let first = priority == QUEUED && hold_drawn() && p.first_lane();
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority, first) {
        if new {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
            if p.first.load(Ordering::Relaxed) {
                FIRST_WAITING.fetch_add(1, Ordering::Relaxed);
            }
        }
        // After a `drawn` hold not every worker makes everything ([`role`]):
        // one woken that may not take this would leave it waiting.
        if DRAWN_RELEASED.load(Ordering::Relaxed) {
            AVAILABLE.notify_all();
        } else {
            AVAILABLE.notify_one();
        }
    }
}

/// What a worker is given ([`next`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lane {
    /// Asked for, or of the first lane.
    Ahead,
    /// Of the rest.
    Rest,
    /// Of what the index passed over: not counted among the queued.
    Later,
}

/// The next pipeline worker `index` of `workers` makes ([`role`]), and
/// where it is from; `None` when the worker is to end.
fn next(index: usize, workers: usize) -> Option<(Arc<Pending>, Lane)> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let after_drawn = DRAWN_RELEASED.load(Ordering::Relaxed);
        let role = role(index, workers, background_workers(), after_drawn);
        if role == Role::Leave {
            return None;
        }
        if let Some((p, of_rest)) = queue.pop(role == Role::Any) {
            return Some((p, if of_rest { Lane::Rest } else { Lane::Ahead }));
        }
        if index == later_worker(workers, background_workers(), after_drawn)
            && later_due()
        {
            if let Some(p) = queue.pop_later() {
                return Some((p, Lane::Later));
            }
            later_over();
        }
        queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// How many workers make pipelines: three quarters of the logical
/// processors, 2 to 24. A worker is busy for the whole of a compile (the
/// driver's compiler runs on the calling thread), and the whole set is
/// made while the title stands at its menu ([`holding_input`]), where it
/// has little to do itself. On a 32-thread PC (16 cores) the
/// driver's compiles run side by side, at a cost each: the 176 compute
/// pipelines over 0.2 s that one run made one or two at a time took 344 s
/// there, 427 s with eight in flight (1.24 times as long each)
/// and 710 s with 24 (an offline warm of that time on an empty cache, our
/// translation on the same threads, 2.06 times): 8 / 1.24 = 6.5 and
/// 24 / 2.06 = 11.7 compiles' worth at once. Offline, 32 threads made the
/// 83,579 listed pipelines anew in 253 s.
fn worker_count() -> usize {
    // The processors of the process's affinity mask (`SIMONE_CPU_RESERVE` narrows it).
    let logical = simone_core::cpu::usable_processors();
    let env_val = std::env::var("SIMONE_PRELOAD_THREADS")
        .or_else(|_| std::env::var("SIMONE_PRELOAD_CPU"))
        .ok();
    let workers = match env_val.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("low") => (logical / 4).max(1),
        Some("medium" | "med") => (logical / 2).max(2),
        Some("high") => (logical * 3 / 4).clamp(2, 24),
        Some("max" | "full") => logical.clamp(2, 32),
        Some(n) => n.parse::<usize>().ok().map(|v| v.clamp(1, 32)).unwrap_or((logical * 3 / 4).clamp(2, 24)),
        None => (logical * 3 / 4).clamp(2, 24),
    };
    // On AMD the default is at most 8: the driver's compiler (amdxc64) crashes under parallel
    // load; SIMONE_PRELOAD_THREADS still wins.
    let workers = if env_val.is_none() && simone_shader::emit::host_is_amd_now() { workers.min(8) } else { workers };
    tracing::info!(workers, "host pipeline workers: started");
    workers
}

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let workers = worker_count();
        for i in 0..workers {
            let spawned = std::thread::Builder::new()
                .name(format!("simone-pipelines-{i}"))
                .spawn(move || {
                    use windows::Win32::System::Threading::{
                        GetCurrentThread, GetCurrentThreadId, OpenThread, SetThreadPriority,
                        THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_LOWEST, THREAD_SET_LIMITED_INFORMATION,
                    };
                    crate::threadgroups::enter(crate::threadgroups::Group::Compile);
                    // Below the title's own threads (loading, recording).
                    // SAFETY: a plain call on our own thread.
                    unsafe {
                        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                    }
                    // A handle a title thread that waits can raise this one
                    // by ([`raise_maker`]); kept open for the process's life.
                    if let Some(slot) = WORKER_THREADS.get(i) {
                        // SAFETY: this thread's own id.
                        let own = unsafe { OpenThread(THREAD_SET_LIMITED_INFORMATION, false, GetCurrentThreadId()) };
                        if let Ok(h) = own {
                            slot.store(h.0 as usize, Ordering::Relaxed);
                        }
                    }
                    // Lower still for the rest after a `drawn` hold, beside
                    // the title's world ([`hold_drawn`]); `None` once a title
                    // thread raised it ([`WORKER_RAISED`]).
                    let mut lowest = Some(false);
                    loop {
                        let asked = Instant::now();
                        let Some((p, from)) = next(i, workers) else {
                            WORKERS.fetch_sub(1, Ordering::Relaxed);
                            tracing::debug!(worker = i, "host pipeline workers: one ends after the drawn hold");
                            return;
                        };
                        let low = match from {
                            Lane::Ahead => false,
                            Lane::Rest => DRAWN_RELEASED.load(Ordering::Relaxed),
                            Lane::Later => true,
                        };
                        if WORKER_RAISED.get(i).is_some_and(|r| r.swap(false, Ordering::Relaxed)) {
                            lowest = None;
                        }
                        if lowest != Some(low) {
                            lowest = Some(low);
                            let priority = if low { THREAD_PRIORITY_LOWEST } else { THREAD_PRIORITY_BELOW_NORMAL };
                            // SAFETY: as above.
                            unsafe {
                                let _ = SetThreadPriority(GetCurrentThread(), priority);
                            }
                        }
                        if low {
                            p.maker.store(i + 1, Ordering::Relaxed);
                        }
                        let began = Instant::now();
                        BUSY.fetch_add(1, Ordering::Relaxed);
                        let part = if from == Lane::Rest && pass_by_index(&p) { Part::Index } else { p.make() };
                        BUSY.fetch_sub(1, Ordering::Relaxed);
                        p.maker.store(0, Ordering::Relaxed);
                        let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
                        WORKER_NS[0].fetch_add(ns(began - asked), Ordering::Relaxed);
                        WORKER_NS[1].fetch_add(ns(began.elapsed()), Ordering::Relaxed);
                        if from == Lane::Later {
                            LATER[0].fetch_add(1, Ordering::Relaxed);
                            LATER[1].fetch_add(u64::from(part == Part::Made), Ordering::Relaxed);
                            continue;
                        }
                        part.add(began.elapsed());
                        finished(&p);
                    }
                });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "host pipeline workers: one not started");
            } else {
                WORKERS.fetch_add(1, Ordering::Relaxed);
                running = true;
            }
        }
        running
    })
}

/// The workers' time since the start, in ns: waiting for a pipeline to
/// make, and making them (of which the translations' and the host's are
/// `TRANSLATION_NS` and the blobs' counts). Read by [`say_drained`].
static WORKER_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: the "host pipelines: all made" line, after
/// a batch of 10 or more.
fn say_drained() {
    use super::blobs::{LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::debug!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed),
            kept_for_draws = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
            kept_drawn_before = KEPT_DRAWN.load(Ordering::Relaxed),
            kept_compute = KEPT_COMPUTE.load(Ordering::Relaxed),
            released_unasked = RELEASED.load(Ordering::Relaxed),
            not_made_blob_on_disk = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
            lasting_waits_kept = KEPT[0].load(Ordering::Relaxed),
            lasting_waits_lost = KEPT[1].load(Ordering::Relaxed),
            lasting_wait_ms = KEPT_MS.load(Ordering::Relaxed),
            created_graphics = CREATED[0].load(Ordering::Relaxed),
            created_compute = CREATED[1].load(Ordering::Relaxed),
            short_wait_episodes = SHORT[0].load(Ordering::Relaxed),
            short_wait_episode_ms = SHORT[1].load(Ordering::Relaxed),
            watchdog_feeds = FEEDS.load(Ordering::Relaxed),
            resident_gb = format_args!("{:.1}", crate::host::private_resident() as f64 / 1e9),
            workers_waiting_s = WORKER_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            workers_making_s = WORKER_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            translating_s = super::TRANSLATION_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            waiting_for_translations_s =
                super::TRANSLATION_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            "host pipelines: all made"
        );
    }
}

/// Breakable-glass alpha prepass pixel shader that crashes AMD's `amdxc64`
/// shader compiler on RX 9060 XT / 9070 XT (RDNA 3/4). Skipped automatically
/// on AMD GPUs unless `SIMONE_AMD_GLASS_PREPASS=1`.
const AMD_GLASS_PREPASS: &str = "cad3ecfdcdcf2a7d";

/// Shader hashes whose pipelines are skipped via `SIMONE_LEAVE_OUT=<hash>[,...]`.
fn leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        std::env::var("SIMONE_LEAVE_OUT")
            .unwrap_or_default()
            .split(',')
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .collect()
    })
}

fn amd_glass_left_out(shaders: &[Arc<Shader>]) -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    if *KEEP.get_or_init(|| std::env::var_os("SIMONE_AMD_GLASS_PREPASS").is_some_and(|v| v == "1")) {
        return false;
    }
    static IS_AMD: OnceLock<bool> = OnceLock::new();
    let is_amd = *IS_AMD.get_or_init(|| crate::host::host().is_some_and(|h| h.is_amd()));
    is_amd && shaders.iter().any(|s| s.hash.eq_ignore_ascii_case(AMD_GLASS_PREPASS))
}

/// Mesh program at whose `DispatchMesh` AMD's RX 9000 driver loses the device
/// (page fault, 0x887A0006): every GPU crash record with breadcrumbs from an
/// RX 9000 card that stopped at one of two programs stopped at this one or at
/// [`AMD_MESH_ASKED`] (upstream #65 on an RX 9060 XT, play logs 18 and 20 at the
/// gun shop; wizardslop #10, the zoom-in at the bachelor party). Left out by
/// default on an RX 9000 card ([`amd_leave_out`]).
const AMD_MESH_RX9000: &str = "06a8af4c912176a2";

/// The other mesh program such records stopped at (upstream #68 on an RX 9070 XT,
/// play log 17). Fewer reports: left out only when `SIMONE_AMD_LEAVE_OUT` names it.
const AMD_MESH_ASKED: &str = "4cc64e0e379e2541";

/// Whether an AMD card's PCI device id is an RX 9000 card (RDNA 4: Navi 48
/// 0x7550, Navi 44 0x7590), by the id and not by its driver.
fn amd_rx9000(device_id: u32) -> bool {
    device_id & 0xff00 == 0x7500
}

/// The programs `SIMONE_AMD_LEAVE_OUT` leaves out on an AMD card: unset or
/// `default`, [`AMD_MESH_RX9000`] on an RX 9000 card and none on others; `off`
/// (or `0`, `none`), none; else a list of `default`, `on` (or `1`: that
/// program on any AMD card, an RX 7000 too) and 16-digit hashes, as
/// `default,4cc64e0e379e2541`. A list without `default` replaces it.
fn amd_leave_out_list(value: Option<&str>, rx9000: bool) -> Vec<String> {
    let value = value.map(str::trim).filter(|v| !v.is_empty()).unwrap_or("default");
    if matches!(value.to_ascii_lowercase().as_str(), "off" | "0" | "none") {
        return Vec::new();
    }
    let mut list = Vec::new();
    for token in value.split(',').map(|t| t.trim().to_ascii_lowercase()) {
        let add = match token.as_str() {
            "default" if rx9000 => AMD_MESH_RX9000.to_owned(),
            "default" => continue,
            "on" | "1" => AMD_MESH_RX9000.to_owned(),
            h if h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()) => token,
            _ => continue,
        };
        if !list.contains(&add) {
            list.push(add);
        }
    }
    list
}

/// [`amd_leave_out_list`] for this host: none on a card that is not AMD's.
fn amd_leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let ids = crate::host::host().and_then(|h| h.adapter_ids());
        match ids {
            Some((0x1002, device)) => {
                amd_leave_out_list(std::env::var("SIMONE_AMD_LEAVE_OUT").ok().as_deref(), amd_rx9000(device))
            }
            _ => Vec::new(),
        }
    })
}

/// Why [`amd_leave_out`] leaves `hash` out, for the log.
fn amd_leave_out_why(hash: &str) -> &'static str {
    match hash {
        AMD_MESH_RX9000 => {
            "AMD RX 9000: the driver loses the device at this mesh program's dispatch (SIMONE_AMD_LEAVE_OUT=off draws it)"
        }
        AMD_MESH_ASKED => "AMD: named in SIMONE_AMD_LEAVE_OUT (mesh program of a second crash record)",
        _ => "AMD: named in SIMONE_AMD_LEAVE_OUT",
    }
}

/// Says once, at the first pipeline the host makes (at the start), which
/// programs' pipelines this run leaves out and why.
fn say_left_out() {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        let mut out: Vec<String> = Vec::new();
        for h in leave_out() {
            out.push(format!("{h} (named in SIMONE_LEAVE_OUT)"));
        }
        for h in amd_leave_out() {
            if !leave_out().contains(h) {
                out.push(format!("{h} ({})", amd_leave_out_why(h)));
            }
        }
        let glass_kept = std::env::var_os("SIMONE_AMD_GLASS_PREPASS").is_some_and(|v| v == "1");
        if crate::host::host().is_some_and(|h| h.is_amd()) && !glass_kept {
            out.push(format!(
                "{AMD_GLASS_PREPASS} (AMD amdxc64 breakable-glass prepass crash workaround, SIMONE_AMD_GLASS_PREPASS=1 keeps it)"
            ));
        }
        if out.is_empty() {
            tracing::info!("pipelines left out: none");
        } else {
            tracing::info!(
                count = out.len(),
                "pipelines left out (their draws and dispatches are skipped): {}",
                out.join("; ")
            );
        }
    });
}

fn left_out(shaders: &[Arc<Shader>]) -> Option<&'static str> {
    say_left_out();
    if !leave_out().is_empty() && shaders.iter().any(|s| leave_out().contains(&s.hash)) {
        return Some("named in SIMONE_LEAVE_OUT");
    }
    if let Some(s) = shaders.iter().find(|s| amd_leave_out().iter().any(|h| s.hash.eq_ignore_ascii_case(h))) {
        return Some(amd_leave_out_why(&s.hash.to_ascii_lowercase()));
    }
    if amd_glass_left_out(shaders) {
        return Some("AMD amdxc64 breakable-glass prepass crash workaround (SIMONE_AMD_GLASS_PREPASS=1 keeps it)");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_wait_budget_handles_opt_in_values() {
        assert_eq!(parse_wait_budget(None), None);
        assert_eq!(parse_wait_budget(Some("")), None);
        assert_eq!(parse_wait_budget(Some("0")), None);
        assert_eq!(parse_wait_budget(Some(" 0 ")), None);
        assert_eq!(parse_wait_budget(Some("-5")), None);
        assert_eq!(parse_wait_budget(Some("invalid")), None);
        assert_eq!(parse_wait_budget(Some("8")), Some(Duration::from_millis(8)));
        assert_eq!(parse_wait_budget(Some(" 12 ")), Some(Duration::from_millis(12)));
    }

    #[test]
    fn switches_of_the_hold_parse() {
        assert!(parse_early(None) && parse_early(Some("1")) && parse_early(Some("")));
        assert!(!parse_early(Some("0")) && !parse_early(Some(" OFF ")));
        let ms = |v| parse_short_empty(v).as_millis();
        assert_eq!([ms(None), ms(Some("x")), ms(Some(" 500 ")), ms(Some("0"))], [250, 250, 500, 0]);
        assert_eq!(ms(Some("9000")), HOLD_EMPTY.as_millis());
    }

    /// The hold's look after `ms`: listed, the queue empty, since the first creation, since the last.
    fn look(listed: bool, [empty, began, quiet]: [u64; 3]) -> HoldLook {
        let ms = Duration::from_millis;
        HoldLook { listed, empty: ms(empty), began: ms(began), quiet: ms(quiet) }
    }

    #[test]
    fn a_hold_without_a_complete_list_ends_as_before() {
        let short = Duration::from_millis(250);
        // A first run with no list, or a list that lacks one: the queue empty for 3 s, no less.
        for ms in [[250, 60_000, 60_000], [2_999, 60_000, 2_999]] {
            assert!(!hold_over(&look(true, ms), short, || false), "{ms:?}");
        }
        assert!(hold_over(&look(true, [3_000, 60_000, 0]), short, || false));
        // Not before the list is queued, whatever the queue.
        assert!(!hold_over(&look(false, [60_000, 60_000, 60_000]), short, || true));
        // Empty since before the title's first creation: counted from there.
        assert!(!hold_over(&look(true, [60_000, 2_999, 2_999]), short, || false));
        assert!(hold_over(&look(true, [60_000, 3_000, 3_000]), short, || false));
    }

    #[test]
    fn a_hold_with_a_complete_list_ends_soon_after_the_first_batch() {
        let short = Duration::from_millis(250);
        assert!(hold_over(&look(true, [250, 8_000, 5_000]), short, || true));
        assert!(!hold_over(&look(true, [249, 8_000, 5_000]), short, || true));
        // The first batch may still come: too soon after the first creation, or after the last.
        assert!(!hold_over(&look(true, [2_500, 3_999, 2_500]), short, || true));
        assert!(!hold_over(&look(true, [2_500, 8_000, 999]), short, || true));
        // The switch at 3000 is the hold as it was, and the list is not looked at.
        let never = || panic!("not asked");
        assert!(!hold_over(&look(true, [2_999, 8_000, 5_000]), HOLD_EMPTY, never));
    }

    #[test]
    fn what_the_index_passed_over_waits_in_the_last_lane() {
        let mut queue = Queue::new();
        let [a, b, c] = ["a", "b", "c"].map(|n| pending("vertex", n));
        for p in [&a, &b, &c] {
            queue.push(p, QUEUED, false);
        }
        for _ in 0..3 {
            let (p, of_rest) = queue.pop(true).unwrap();
            assert!(of_rest && queue.pass(&p));
            // As one made and released: the title's creation does not queue it.
            assert!(p.warmed.load(Ordering::Relaxed));
            assert_eq!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        }
        // Nothing of it is queued work.
        assert!(queue.pop(true).is_none());
        // A draw asks for the first: it is taken for the draw, not in its turn.
        a.asked.store(7, Ordering::Relaxed);
        assert_eq!(queue.push(&a, REQUESTED, false), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(true).unwrap().0, &a));
        assert!(Arc::ptr_eq(&queue.pop_later().unwrap(), &b));
        assert_eq!(b.queue_state.load(Ordering::Relaxed), MAKING);
        assert!(Arc::ptr_eq(&queue.pop_later().unwrap(), &c));
        assert!(queue.pop_later().is_none());
    }

    #[test]
    fn one_a_draw_asked_for_is_not_passed_over() {
        let mut queue = Queue::new();
        let p = pending("vertex", "a");
        queue.push(&p, QUEUED, false);
        let (p, _) = queue.pop(true).unwrap();
        p.asked.store(1, Ordering::Relaxed);
        assert!(!queue.pass(&p));
        assert_eq!(p.queue_state.load(Ordering::Relaxed), MAKING);
        assert!(!p.warmed.load(Ordering::Relaxed) && queue.later.is_empty());
    }

    #[test]
    fn after_a_wrong_line_all_it_passed_over_is_queued_again() {
        let mut queue = Queue::new();
        let ps = ["a", "b", "c"].map(|n| pending("vertex", n));
        for p in &ps {
            queue.push(p, QUEUED, false);
            let (p, _) = queue.pop(true).unwrap();
            assert!(queue.pass(&p));
        }
        // One of them is being made for a draw by now.
        ps[1].queue_state.store(MAKING, Ordering::Relaxed);
        assert_eq!(queue.requeue_later(), 2);
        assert!(queue.later.is_empty());
        for p in [&ps[0], &ps[2]] {
            assert!(!p.warmed.load(Ordering::Relaxed));
            assert!(Arc::ptr_eq(&queue.pop(true).unwrap().0, p));
        }
        assert!(queue.pop(true).is_none());
    }

    #[test]
    fn without_an_index_nothing_is_passed_over() {
        // (No cache folder in the tests, so no index: the path of a first run.)
        assert!(!pass_by_index(&pending("vertex", "no index")));
        assert!(!pass_by_index(&pending("compute", "no index")));
    }

    #[test]
    fn one_worker_works_out_what_the_index_passed_over() {
        assert_eq!(later_worker(7, 2, false), 6);
        assert_eq!(later_worker(1, 2, false), 0);
        // After a `drawn` hold: one that still makes the rest.
        for workers in 1..10 {
            for background in 1..10 {
                let one = later_worker(workers, background, true);
                assert!(one < workers);
                assert_eq!(role(one, workers, background, true), Role::Any);
            }
        }
    }

    #[test]
    fn rx9000_by_device_id() {
        assert!(amd_rx9000(0x7550)); // RX 9070 XT, 9070 (Navi 48)
        assert!(amd_rx9000(0x7590)); // RX 9060 XT (Navi 44)
        assert!(!amd_rx9000(0x744c)); // RX 7900 XTX (Navi 31)
        assert!(!amd_rx9000(0x747e)); // RX 7800 XT (Navi 32)
        assert!(!amd_rx9000(0x73df)); // RX 6700 XT (Navi 22)
        assert!(!amd_rx9000(0x73bf)); // RX 6800 XT (Navi 21)
    }

    #[test]
    fn amd_leave_out_defaults_and_switch() {
        let rx9000 = |v: Option<&str>| amd_leave_out_list(v, true);
        let other = |v: Option<&str>| amd_leave_out_list(v, false);
        // Unset or default: the RX 9000 program on an RX 9000 card, none elsewhere.
        assert_eq!(rx9000(None), vec![AMD_MESH_RX9000]);
        assert_eq!(rx9000(Some("")), vec![AMD_MESH_RX9000]);
        assert_eq!(rx9000(Some("default")), vec![AMD_MESH_RX9000]);
        assert!(other(None).is_empty());
        assert!(other(Some("default")).is_empty());
        // off draws it.
        assert!(rx9000(Some("off")).is_empty());
        assert!(rx9000(Some(" 0 ")).is_empty());
        assert!(rx9000(Some("None")).is_empty());
        // on: the program on any AMD card (an RX 7000 tester).
        assert_eq!(other(Some("on")), vec![AMD_MESH_RX9000]);
        assert_eq!(other(Some("1")), vec![AMD_MESH_RX9000]);
        // The second program only when named, added to the default or alone.
        assert_eq!(rx9000(Some("default,4cc64e0e379e2541")), vec![AMD_MESH_RX9000, AMD_MESH_ASKED]);
        assert_eq!(other(Some("default,4CC64E0E379E2541")), vec![AMD_MESH_ASKED]);
        assert_eq!(rx9000(Some("4cc64e0e379e2541")), vec![AMD_MESH_ASKED]);
        assert_eq!(other(Some("on,4cc64e0e379e2541")), vec![AMD_MESH_RX9000, AMD_MESH_ASKED]);
        // Duplicates once; words and short hashes not understood are passed over.
        assert_eq!(rx9000(Some("default,on,06a8af4c912176a2,xyz,1234")), vec![AMD_MESH_RX9000]);
    }

    #[test]
    fn a_wait_is_said_only_when_long_and_in_play() {
        assert!(long_in_play(LONG_WAIT, false));
        assert!(long_in_play(Duration::from_secs(5), false));
        assert!(!long_in_play(LONG_WAIT - Duration::from_millis(1), false));
        assert!(!long_in_play(Duration::from_secs(5), true));
    }

    fn pending(stage: &'static str, name: &str) -> Arc<Pending> {
        let shader = Arc::new(Shader {
            stage,
            hash: name.to_owned(),
            container: Vec::new(),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
        });
        Arc::new(Pending::new(vec![shader], None))
    }

    /// A pipeline of one shader of `stage` with `hash`, whose container
    /// holds the title's `name` for it between other bytes (or no name).
    fn pending_named(stage: &'static str, hash: &str, name: Option<&str>) -> Arc<Pending> {
        let mut container = b"DXBC\x00\x01\x02\x03not a name".to_vec();
        if let Some(name) = name {
            container.extend_from_slice(b"\x00\x00");
            container.extend_from_slice(name.as_bytes());
            container.extend_from_slice(b"\x00\x07 what follows");
        }
        let shader = Arc::new(Shader {
            stage,
            hash: hash.to_owned(),
            container,
            translated: OnceLock::new(),
            quad: OnceLock::new(),
        });
        Arc::new(Pending::new(vec![shader], None))
    }

    #[test]
    fn the_titles_name_of_a_shader_is_read_from_its_container() {
        let name = "PS_BakeDecorations_0101_583f45fe_Wrapped";
        assert_eq!(
            entry_name(&pending_named("pixel", "a", Some(name)).shaders[0].container),
            Some(name)
        );
        assert_eq!(
            entry_name(&pending_named("pixel", "a", None).shaders[0].container),
            None
        );
        assert_eq!(entry_name(b""), None);
        assert_eq!(entry_name(b"PS_Thing_Wrapped"), Some("PS_Thing_Wrapped"));
    }

    #[test]
    fn decoration_passes_are_lasting_by_the_titles_name() {
        // A hash the list does not have: the rule by hash alone (before)
        // held none of these, and the wait budget dropped their one draw.
        let hash = "0123456789abcdef";
        assert!(!crate::draw::ONCE_PIXEL_SHADERS.contains(&hash));
        for name in [
            "PS_BakeDecorations_0101_583f45fe_Wrapped",
            "PS_BakeDecorations_0000_b1e4d949_Wrapped",
            "PS_BakeDecorations_0656b4af_Wrapped",
            "PS_DecorationBlend_1100_ff00f5de_Wrapped",
            "PS_DecorationBlend_0010_ff00f5de_Wrapped",
        ] {
            let p = pending_named("pixel", hash, Some(name));
            assert!(p.lasting(), "{name}");
            // The answer is kept, and the quad mask variant has it too.
            assert_eq!(p.lasting.get(), Some(&true), "{name}");
            assert!(
                Pending::quad_of(&p).lasting(),
                "{name}: its quad mask variant"
            );
        }
        // Any other pixel program is dropped for a frame and drawn in the next.
        for name in [
            "PS_GBufferOpaque_0010_5a5a5a5a_Wrapped",
            "PS_Decoration_0010_5a5a5a5a_Wrapped",
            "PS_XBakeDecorations_0101_583f45fe_Wrapped",
            "XPS_DecorationBlend_1100_ff00f5de_Wrapped",
        ] {
            let p = pending_named("pixel", hash, Some(name));
            assert!(!p.lasting(), "{name}");
            assert!(
                !Pending::quad_of(&p).lasting(),
                "{name}: its quad mask variant"
            );
        }
        // A container without a name; and the name counts in a pixel stage only.
        assert!(!pending_named("pixel", hash, None).lasting());
        assert!(
            !pending_named(
                "vertex",
                hash,
                Some("MSNC_VS_BakeDecorations_0000_b1e4d949_Wrapped")
            )
            .lasting()
        );
        assert!(
            !pending_named(
                "vertex",
                hash,
                Some("PS_BakeDecorations_0000_b1e4d949_Wrapped")
            )
            .lasting()
        );
    }

    #[test]
    fn listed_programs_and_compute_pipelines_stay_lasting() {
        // The lighting lookup tables: by hash, their containers tell nothing.
        for hash in crate::draw::ONCE_PIXEL_SHADERS {
            assert!(pending_named("pixel", hash, None).lasting(), "{hash}");
            assert!(
                pending_named("pixel", hash, Some("PS_Anything_0000_00000000_Wrapped")).lasting(),
                "{hash}"
            );
        }
        assert!(
            pending_named(
                "compute",
                "0123456789abcdef",
                Some("CS_DecorationCopy_00000000_Wrapped")
            )
            .lasting()
        );
        assert!(pending_named("compute", "0123456789abcdef", None).lasting());
    }

    #[test]
    fn a_budget_drop_is_said_once_for_a_pipeline_and_for_few_pipelines() {
        assert!((1..=32).all(budget_drop_said));
        assert!(!budget_drop_said(33) && !budget_drop_said(63));
        assert!(budget_drop_said(64) && !budget_drop_said(65) && budget_drop_said(1 << 20));
        assert_eq!(
            (1..=100_000u64).filter(|&n| budget_drop_said(n)).count(),
            32 + 11
        );
        // (Only this test counts drops.)
        let [a, b] = [
            pending_named("pixel", "a", Some("PS_A_00000000_Wrapped")),
            pending_named("pixel", "b", None),
        ];
        let before = BUDGET_DROPPED.load(Ordering::Relaxed);
        for _ in 0..3 {
            note_budget_drop(&a, 7, Duration::from_millis(8));
        }
        assert_eq!(BUDGET_DROPPED.load(Ordering::Relaxed), before + 1);
        note_budget_drop(&b, 8, Duration::from_millis(8));
        note_budget_drop(&a, 8, Duration::from_millis(8));
        assert_eq!(BUDGET_DROPPED.load(Ordering::Relaxed), before + 2);
        assert_eq!(a.named(), "pixel a PS_A_00000000_Wrapped");
        assert_eq!(b.named(), "pixel b ?");
    }

    fn drained(queue: &mut Queue, rest: bool) -> Vec<(String, bool)> {
        std::iter::from_fn(|| queue.pop(rest)).map(|(p, of_rest)| (p.shaders[0].hash.clone(), of_rest)).collect()
    }

    fn named(list: &[(&str, bool)]) -> Vec<(String, bool)> {
        list.iter().map(|&(name, of_rest)| (name.to_owned(), of_rest)).collect()
    }

    #[test]
    fn hold_switch_parses() {
        assert!(!parse_hold_drawn(None));
        assert!(!parse_hold_drawn(Some("all")));
        assert!(!parse_hold_drawn(Some("")));
        assert!(!parse_hold_drawn(Some("1")));
        assert!(parse_hold_drawn(Some("drawn")));
        assert!(parse_hold_drawn(Some(" Drawn ")));
    }

    #[test]
    fn background_workers_parse_within_1_to_32() {
        assert_eq!(parse_background_workers(None), BACKGROUND_WORKERS);
        assert_eq!(parse_background_workers(Some("x")), BACKGROUND_WORKERS);
        assert_eq!(parse_background_workers(Some(" 4 ")), 4);
        assert_eq!(parse_background_workers(Some("0")), 1);
        assert_eq!(parse_background_workers(Some("99")), 32);
    }

    #[test]
    fn workers_take_their_roles_only_after_a_drawn_hold() {
        // During any hold, and with an `all` hold, every worker makes anything.
        for i in 0..12 {
            assert_eq!(role(i, 12, 2, false), Role::Any);
        }
        // After a `drawn` hold: one for what the title waits for, two for
        // the rest as well, the others end.
        assert_eq!(role(0, 12, 2, true), Role::Foreground);
        assert_eq!(role(1, 12, 2, true), Role::Any);
        assert_eq!(role(2, 12, 2, true), Role::Any);
        assert_eq!(role(3, 12, 2, true), Role::Leave);
        assert_eq!(role(11, 12, 2, true), Role::Leave);
        // A single worker makes anything; more asked than there are, all stay.
        assert_eq!(role(0, 1, 2, true), Role::Any);
        assert_eq!(role(1, 2, 5, true), Role::Any);
    }

    #[test]
    fn queue_makes_asked_then_first_lane_then_the_rest() {
        let mut queue = Queue::new();
        let [r1, f1, r2, f2] =
            [pending("vertex", "r1"), pending("compute", "f1"), pending("vertex", "r2"), pending("vertex", "f2")];
        assert_eq!(queue.push(&r1, QUEUED, false), Some(true));
        assert_eq!(queue.push(&f1, QUEUED, true), Some(true));
        assert_eq!(queue.push(&r2, QUEUED, false), Some(true));
        assert_eq!(queue.push(&f2, QUEUED, true), Some(true));
        assert!(f1.first.load(Ordering::Relaxed) && f2.first.load(Ordering::Relaxed));
        assert!(!r1.first.load(Ordering::Relaxed) && !r2.first.load(Ordering::Relaxed));
        // Queued again changes nothing; asked for, it goes ahead of all.
        assert_eq!(queue.push(&r1, QUEUED, false), None);
        assert_eq!(queue.push(&r2, REQUESTED, false), Some(false));
        // A worker for the foreground takes no part of the rest.
        assert_eq!(drained(&mut queue, false), named(&[("r2", false), ("f1", false), ("f2", false)]));
        assert_eq!(drained(&mut queue, true), named(&[("r1", true)]));
        assert_eq!(r1.queue_state.load(Ordering::Relaxed), MAKING);
    }

    #[test]
    fn queue_without_a_first_lane_keeps_the_order_queued() {
        let mut queue = Queue::new();
        let [a, b, c] = [pending("vertex", "a"), pending("compute", "b"), pending("vertex", "c")];
        for p in [&a, &b, &c] {
            assert_eq!(queue.push(p, QUEUED, false), Some(true));
        }
        assert_eq!(queue.push(&c, REQUESTED, false), Some(false));
        // A title thread claimed `a` meanwhile: passed over.
        a.queue_state.store(MAKING, Ordering::Relaxed);
        assert_eq!(drained(&mut queue, true), named(&[("c", false), ("b", true)]));
    }
}
