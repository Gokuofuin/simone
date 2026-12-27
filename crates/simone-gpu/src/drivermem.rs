//! What the runtime and the driver hold on the card for objects that no pool of
//! `crate::hostmem` names: the title's host pipelines, the command allocators
//! (`crate::allocators`) and the host lists (`crate::list`). The number "named by no pool" of
//! `crate::cardmem`'s minute line grew by 696 MB in a session of five hours on a card of 8 GB,
//! and nothing in a release build's log said which of them grew with it.
//!
//! **The minute line** ([`minute_text`], INFO, every build): how many of each are alive, how
//! many pipelines the minute made, how many allocators and lists are free, and the two figures
//! of the system they are to be held against (what no pool names, and the PC's memory shared
//! with the card in use). Counters that are there already; nothing is counted in a frame's path
//! but the two marks below.
//!
//! **The trim at a pause** (`SIMONE_PAUSE_TRIM`, [`Mode`]). A command allocator never gets
//! smaller and the pool never let one go, so the pool is the largest need of the run; the idle
//! host lists are bounded (`crate::list` `IDLE_MOST`) and were not made fewer either. Once the
//! title has been paused for [`PAUSE_SECONDS`] ([`due`]), a thread of its own ([`trim`]) lets
//! go of free allocators and idle lists, [`STEP`] at a time with [`STEP_EVERY`] between, and
//! only while the title stays paused. Two presented frames after the last one it says the
//! card's use before and after ([`trim_text`]): that line is the measurement of what the
//! allocators and lists own on the card.
//!
//! **What may go** ([`releasable`]). Both pools hand out the one given back last, so the ones
//! at the other end are the ones not taken for the longest time. Each pool keeps the fewest it
//! had free in every minute of the world ([`Low`]): that many were taken by nobody in that
//! minute. The fewest over the last [`WINDOW`] such minutes, less a spare ([`SPARE`]), is what
//! a trim lets go, from the cold end. So what stays is everything the world took at once in its
//! last [`WINDOW`] minutes and the spare on top: the first frames after the pause find the pool
//! they had before it, and make nothing again. (A floor of a fixed few, as a pause needs, would
//! have the world make hundreds again in its first frames: one run had 25 allocators alive in
//! the menu and 445 in the world. A host list made costs 0.2 ms, `crate::list` `IDLE`.) The
//! minutes of a pause do not count: a long pause would forget the world's need.
//!
//! **Why letting go is safe.** An allocator in the pool was reset there
//! (`crate::allocators` `free`), and D3D12 allows the reset on the terms it allows the release:
//! no list recorded from it is recording or may still run on the card. Every such list holds a
//! lease, and an allocator with a lease out is not in the pool. An idle host list is in its
//! pool only once its submission has run (`crate::list::recycle`), cleared and with its leases
//! given back (`crate::host::HostList::release`); `recycle` itself drops the ones past
//! `IDLE_MOST` at that same point.
//!
//! Pipelines are not let go here.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// The minutes of the world the marks of a pool cover ([`Low`]).
pub(crate) const WINDOW: usize = 5;

/// The fewest objects a pool had free, by minute of the world: what nobody took.
///
/// Written with the pool's lock held (the counts are atomics so that the pool's static needs no
/// second lock, and the minute line reads them with none).
pub(crate) struct Low {
    /// The fewest free since the running minute began.
    now: AtomicU32,
    /// The fewest free in each of the last [`WINDOW`] minutes that ended.
    ring: [AtomicU32; WINDOW],
    /// The minutes that ended.
    ended: AtomicU32,
}

impl Low {
    /// A pool that starts empty: the fewest free is none.
    pub(crate) const fn new() -> Low {
        Low {
            now: AtomicU32::new(0),
            ring: [const { AtomicU32::new(0) }; WINDOW],
            ended: AtomicU32::new(0),
        }
    }

    /// One was asked of the pool, which has `free` left (0 too when it had none to give).
    #[inline]
    pub(crate) fn taken(&self, free: usize) {
        let free = u32::try_from(free).unwrap_or(u32::MAX);
        if free < self.now.load(Relaxed) {
            self.now.store(free, Relaxed);
        }
    }

    /// A minute of the world ended with `free` in the pool: its mark is kept, and the next
    /// minute starts from `free`.
    pub(crate) fn minute(&self, free: usize) {
        let free = u32::try_from(free).unwrap_or(u32::MAX);
        let low = self.now.swap(free, Relaxed).min(free);
        let at = self.ended.fetch_add(1, Relaxed) as usize % WINDOW;
        self.ring[at].store(low, Relaxed);
    }

    /// How many of the pool nobody took in the last [`WINDOW`] minutes of the world and since;
    /// `None` until that many minutes have ended.
    pub(crate) fn unused(&self) -> Option<u32> {
        if (self.ended.load(Relaxed) as usize) < WINDOW {
            return None;
        }
        let ring = self.ring.iter().map(|low| low.load(Relaxed)).min();
        Some(ring.unwrap_or(0).min(self.now.load(Relaxed)))
    }

    /// `n` were let go from the cold end: every mark counted them.
    pub(crate) fn released(&self, n: u32) {
        for low in self.ring.iter().chain([&self.now]) {
            low.store(low.load(Relaxed).saturating_sub(n), Relaxed);
        }
    }
}

/// `SIMONE_PAUSE_TRIM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// `0` or `off`: nothing is let go.
    Off,
    /// Not set, or any other value: what the world did not take ([`releasable`]).
    Need,
    /// `all`: every free allocator and idle list, for a measurement of what they own on the
    /// card. The world makes them again after the pause, which can stop it for a moment.
    All,
}

/// The mode `value` of `SIMONE_PAUSE_TRIM` asks for.
pub(crate) fn mode_of(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some(v) if v == "0" || v.eq_ignore_ascii_case("off") => Mode::Off,
        Some(v) if v.eq_ignore_ascii_case("all") => Mode::All,
        _ => Mode::Need,
    }
}

/// The run's mode; said once.
fn mode() -> Mode {
    static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = mode_of(std::env::var("SIMONE_PAUSE_TRIM").ok().as_deref());
        tracing::info!(
            "card memory, pause trim (SIMONE_PAUSE_TRIM): {}",
            match mode {
                Mode::Off => "off",
                Mode::Need =>
                    "on: at a pause, the free command allocators and idle host lists that the \
                     world did not take in its last minutes are let go",
                Mode::All =>
                    "all: at a pause, every free command allocator and idle host list is let go \
                     (a measurement: the world makes them again after the pause)",
            }
        );
        mode
    })
}

/// The pools a trim takes from, in the order it takes: the allocators of direct and of copy
/// lists (`crate::allocators::DIRECT`, `COPY`: their places here), then the idle host lists.
pub(crate) const POOLS: usize = 3;
const LISTS: usize = 2;

/// What a trim leaves of the ones nobody took, by pool ([`POOLS`]): room for a need a little
/// above the window's. Two allocators for each of the eight threads that record a frame's
/// lists, a few of the copy queue's, and a third of the host lists a frame of the world makes
/// when it has none.
pub(crate) const SPARE: [u32; POOLS] = [16, 4, 32];

/// The seconds the title is paused for before a trim starts: a look at the map is over by then.
pub(crate) const PAUSE_SECONDS: u32 = 5;

/// The most objects a trim lets go in one step, and the time between two steps: a release is
/// the graphics kernel's work, and the pause's own frames go on beside it.
const STEP: u32 = 8;
const STEP_EVERY: Duration = Duration::from_millis(25);

/// How many of a pool with `free` in it a trim may let go now: none of the ones the world took
/// at once in its last [`WINDOW`] minutes (`unused` is the pool's [`Low::unused`]), and `spare`
/// of the others stay. Before the marks cover that time, none. With [`Mode::All`], all.
pub(crate) fn releasable(mode: Mode, free: u32, unused: Option<u32>, spare: u32) -> u32 {
    match mode {
        Mode::Off => 0,
        Mode::All => free,
        Mode::Need => unused.map_or(0, |unused| unused.min(free).saturating_sub(spare)),
    }
}

/// What [`due`] says of a second of a pause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Due {
    /// No trim, and none looked for: the switch is off, the pause is young, this pause had its
    /// look, or a trim is under way.
    Wait,
    /// The pause is old enough, and no pool has anything to let go: this pause had its look.
    Nothing,
    /// A trim starts: what it may let go, by pool.
    Trim([u32; POOLS]),
}

/// Whether a trim starts now, and what it may let go by pool: the title has been paused for
/// `paused_s` seconds (0: it is not paused), `looked` says that this pause had its look,
/// `running` that a trim is under way, and `pools` holds what each pool has free and how many
/// of those nobody took ([`Low::unused`]).
pub(crate) fn due(
    mode: Mode,
    paused_s: u32,
    looked: bool,
    running: bool,
    pools: &[(u32, Option<u32>); POOLS],
) -> Due {
    if mode == Mode::Off || paused_s < PAUSE_SECONDS || looked || running {
        return Due::Wait;
    }
    let may: [u32; POOLS] =
        std::array::from_fn(|i| releasable(mode, pools[i].0, pools[i].1, SPARE[i]));
    if may == [0; POOLS] {
        Due::Nothing
    } else {
        Due::Trim(may)
    }
}

/// Seconds of the world since its last minute ended ([`second`]).
static WORLD_SECONDS: AtomicU32 = AtomicU32::new(0);
/// Seconds the title has been paused for, 0 while it is not; whether this pause had its look;
/// whether a trim runs.
static PAUSED_SECONDS: AtomicU32 = AtomicU32::new(0);
static LOOKED: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);

static MINUTE_GATE: crate::minute::Gate = crate::minute::Gate::new();
/// The pipelines kept at the last minute line: graphics, compute.
static KEPT_BEFORE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// What each pool has free and how many of those nobody took, by pool ([`POOLS`]).
fn pools() -> [(u32, Option<u32>); POOLS] {
    let (_, free, unused) = crate::allocators::counts();
    let (idle, idle_unused) = crate::list::idle_counts();
    [
        (free[0], unused[0]),
        (free[1], unused[1]),
        (idle, idle_unused),
    ]
}

/// Once a second, in every build (`crate::hostmem::second`, on the thread that presents):
/// counts the world's minutes for the pools' marks and the pause's seconds, starts a trim when
/// one is due, and writes the minute line.
pub(crate) fn second() {
    let mode = mode();
    let paused = crate::pager::paused_now();
    if !paused && crate::pager::world_runs() {
        let world_s = WORLD_SECONDS.fetch_add(1, Relaxed) + 1;
        if world_s >= 60 {
            WORLD_SECONDS.store(0, Relaxed);
            crate::allocators::world_minute();
            crate::list::idle_world_minute();
        }
    }
    if paused {
        let paused_s = PAUSED_SECONDS.fetch_add(1, Relaxed) + 1;
        let pools = pools();
        match due(
            mode,
            paused_s,
            LOOKED.load(Relaxed),
            RUNNING.load(Relaxed),
            &pools,
        ) {
            Due::Wait => {}
            Due::Nothing => {
                LOOKED.store(true, Relaxed);
                tracing::debug!(
                    "card memory, pause trim: nothing to let go at this pause (by pool, the \
                     free ones and those of them not taken: {pools:?})"
                );
            }
            Due::Trim(may) => {
                LOOKED.store(true, Relaxed);
                start(mode, paused_s, may);
            }
        }
    } else {
        PAUSED_SECONDS.store(0, Relaxed);
        LOOKED.store(false, Relaxed);
    }
    if MINUTE_GATE.due(crate::host::now_ms()).is_some() {
        tracing::info!("{}", minute_text(&owners()));
    }
}

/// Starts the trim's thread: the thread that presents does none of the releases.
fn start(mode: Mode, paused_s: u32, may: [u32; POOLS]) {
    RUNNING.store(true, Relaxed);
    let spawned = std::thread::Builder::new()
        .name("simone-pause-trim".into())
        .spawn(move || {
            trim(mode, paused_s, may);
            RUNNING.store(false, Relaxed);
        });
    if let Err(e) = spawned {
        RUNNING.store(false, Relaxed);
        tracing::warn!(error = %e, "card memory, pause trim: no thread for it");
    }
}

/// The card's memory in use by the system's count, asked now, and what of it no pool names.
pub(crate) fn card() -> Option<[u64; 2]> {
    let [_, used, ..] = crate::host::host()?.video_memory()?;
    let named = crate::hostmem::now().total(crate::hostmem::Place::Card);
    Some([used, used.saturating_sub(named)])
}

/// How long the trim's line waits for the two frames after the last release (a title that
/// presents nothing gets its line all the same).
const FRAMES_WAIT: Duration = Duration::from_secs(2);

/// The trim, on its own thread: lets go of what each pool may give ([`releasable`], asked anew
/// at every step with the pool's lock held), [`STEP`] at a time, while the title stays paused;
/// then, two presented frames later, the line.
fn trim(mode: Mode, paused_s: u32, may: [u32; POOLS]) {
    let started = Instant::now();
    let before = card();
    let mut released = [0u32; POOLS];
    let mut steps = 0u32;
    let ended = loop {
        // (Asked of the title at most every 200 ms, `crate::pager::paused_now`.)
        if !crate::pager::paused_now() {
            break true;
        }
        let mut left = STEP;
        for pool in 0..POOLS {
            let most = |free: u32, unused: Option<u32>| {
                releasable(mode, free, unused, SPARE[pool]).min(left)
            };
            let n = if pool == LISTS {
                crate::list::release_idle(most)
            } else {
                crate::allocators::release_free(pool, most)
            };
            released[pool] += n;
            left -= n;
        }
        if left == STEP {
            break false;
        }
        steps += 1;
        std::thread::sleep(STEP_EVERY);
    };
    if released == [0; POOLS] {
        tracing::debug!(
            "card memory, pause trim: nothing let go ({may:?} by pool were free and not taken \
             when it started; the pause ended: {ended})"
        );
        return;
    }
    let took = started.elapsed();
    let from = crate::queue::presented();
    let waited = Instant::now();
    while crate::queue::presented() < from + 2 && waited.elapsed() < FRAMES_WAIT {
        std::thread::sleep(Duration::from_millis(5));
    }
    let done = Trim {
        mode,
        paused_s,
        released,
        steps,
        ms: took.as_millis() as u64,
        ended,
        frames: crate::queue::presented() - from,
        before,
        after: card(),
    };
    tracing::info!("{}", trim_text(&done));
}

/// A trim that let something go, for its line.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Trim {
    mode: Mode,
    /// The seconds the title had been paused for when it started.
    paused_s: u32,
    /// What it let go, by pool ([`POOLS`]).
    released: [u32; POOLS],
    steps: u32,
    ms: u64,
    /// The pause ended before it was through.
    ended: bool,
    /// The frames presented between the last release and the second look at the card.
    frames: u64,
    /// The card's use and what of it no pool names ([`card`]), before the first release and
    /// after those frames.
    before: Option<[u64; 2]>,
    after: Option<[u64; 2]>,
}

/// The trim's line.
pub(crate) fn trim_text(t: &Trim) -> String {
    use crate::minute::mb;
    let [direct, copy, lists] = t.released;
    let card = match (t.before, t.after) {
        (Some(before), Some(after)) => {
            let change = |i: usize| (after[i] as i64 - before[i] as i64) / (1 << 20);
            format!(
                "the card's use {} MB before and {} MB {} frames after the last release ({:+} \
                 MB); named by no pool {} MB before and {} MB after ({:+} MB)",
                mb(before[0]),
                mb(after[0]),
                t.frames,
                change(0),
                mb(before[1]),
                mb(after[1]),
                change(1),
            )
        }
        _ => "the system reports no figures of the card's use".to_owned(),
    };
    format!(
        "card memory, pause trim: {} command allocators ({direct} direct, {copy} copy) and \
         {lists} idle host lists let go in {} steps over {} ms, {} s into a pause{}{}; {card}",
        direct + copy,
        t.steps,
        t.ms,
        t.paused_s,
        if t.mode == Mode::All {
            " (SIMONE_PAUSE_TRIM=all: every free one)"
        } else {
            ""
        },
        if t.ended {
            ", stopped as the pause ended"
        } else {
            ""
        },
    )
}

/// The counts of the minute line.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Owners {
    /// The title's graphics pipelines alive, of them the ones kept from their making on by the
    /// list of earlier runs' draws, and the ones made since the last line.
    graphics: u64,
    drawn: u64,
    graphics_made: u64,
    /// Its compute pipelines alive, and the ones made since the last line.
    compute: u64,
    compute_made: u64,
    /// Command allocators alive, free, and of the free the ones nobody took ([`Low::unused`]).
    allocators: u64,
    allocators_free: u32,
    allocators_unused: Option<u32>,
    /// Host lists alive, idle, and of the idle the ones nobody took.
    lists: u64,
    lists_idle: u32,
    lists_unused: Option<u32>,
    /// The card's memory in use that no pool names, and the PC's memory shared with the card
    /// in use, by the system's count.
    unnamed: Option<u64>,
    shared: Option<u64>,
}

/// The counts now; the pipelines made are since the last call.
fn owners() -> Owners {
    let [graphics, drawn, compute] = crate::pipeline::kept_alive();
    let (allocators, free, unused) = crate::allocators::counts();
    let (lists_idle, lists_unused) = crate::list::idle_counts();
    let video = crate::host::host().and_then(|h| h.video_memory());
    Owners {
        graphics,
        drawn,
        graphics_made: graphics.saturating_sub(KEPT_BEFORE[0].swap(graphics, Relaxed)),
        compute,
        compute_made: compute.saturating_sub(KEPT_BEFORE[1].swap(compute, Relaxed)),
        allocators,
        allocators_free: free[0] + free[1],
        allocators_unused: unused[0].zip(unused[1]).map(|(direct, copy)| direct + copy),
        lists: crate::host::ALIVE[0].load(Relaxed),
        lists_idle,
        lists_unused,
        // The frame's figures, as the line of the pools has them.
        unnamed: crate::cardmem::figures().map(|f| {
            f.used
                .saturating_sub(crate::hostmem::now().total(crate::hostmem::Place::Card))
        }),
        shared: video.map(|[.., shared]| shared),
    }
}

/// The minute line's text.
pub(crate) fn minute_text(o: &Owners) -> String {
    use crate::minute::mb;
    let unused = |unused: Option<u32>| match unused {
        Some(n) => format!("{n} of them not taken in the last {WINDOW} min of the world"),
        None => format!("the world has not run for {WINDOW} min yet"),
    };
    let figure =
        |bytes: Option<u64>| bytes.map_or("not reported".to_owned(), |b| format!("{} MB", mb(b)));
    format!(
        "card memory, owners outside the pools, last minute: the title's pipelines alive {} \
         graphics ({} made in the minute, {} kept from the drawn list) and {} compute ({} made \
         in the minute); command allocators {} alive, {} free, {}; host lists {} alive, {} idle, \
         {}; named by no pool {}; the PC's shared memory in use {}",
        o.graphics,
        o.graphics_made,
        o.drawn,
        o.compute,
        o.compute_made,
        o.allocators,
        o.allocators_free,
        unused(o.allocators_unused),
        o.lists,
        o.lists_idle,
        unused(o.lists_unused),
        figure(o.unnamed),
        figure(o.shared),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    /// A pool whose marks cover the window: `minutes` holds the fewest free of each minute.
    fn low(minutes: &[usize]) -> Low {
        let low = Low::new();
        // (The pool filled before the world's first minute.)
        low.now.store(1000, Relaxed);
        for &fewest in minutes {
            low.taken(fewest);
            // The minute ends with more free than its fewest.
            low.minute(fewest + 100);
        }
        low
    }

    #[test]
    fn the_mark_is_the_fewest_free_and_is_known_after_the_window() {
        let l = Low::new();
        // A pool that starts empty had none free.
        assert_eq!(l.unused(), None);
        for minute in 0..WINDOW {
            assert_eq!(l.unused(), None, "minute {minute}");
            l.minute(40);
        }
        // The first minute began with an empty pool.
        assert_eq!(l.unused(), Some(0));
        // That minute leaves the window: the fewest was 40, then what the running minute took.
        l.minute(40);
        assert_eq!(l.unused(), Some(40));
        l.taken(12);
        l.taken(30);
        assert_eq!(l.unused(), Some(12));
        // The pool had none to give: every one was taken.
        l.taken(0);
        assert_eq!(l.unused(), Some(0));
    }

    #[test]
    fn a_minute_with_a_high_need_holds_the_mark_down_until_it_leaves_the_window() {
        let l = low(&[50, 50, 3, 50, 50]);
        assert_eq!(l.unused(), Some(3));
        // Two more minutes: the one with 3 is still in the window.
        l.minute(150);
        l.minute(150);
        assert_eq!(l.unused(), Some(3));
        // The third pushes it out.
        l.minute(150);
        assert_eq!(l.unused(), Some(50));
    }

    #[test]
    fn what_was_let_go_comes_off_every_mark() {
        let l = low(&[50, 60, 70, 80, 90]);
        assert_eq!(l.unused(), Some(50));
        l.released(34);
        assert_eq!(l.unused(), Some(16));
        // A second trim at once finds only the spare.
        assert_eq!(releasable(Mode::Need, 116, l.unused(), 16), 0);
        // Never under none.
        l.released(1000);
        assert_eq!(l.unused(), Some(0));
    }

    #[test]
    fn the_switch_is_on_unless_it_says_off_and_all_is_the_measurement() {
        assert_eq!(mode_of(None), Mode::Need);
        assert_eq!(mode_of(Some("1")), Mode::Need);
        assert_eq!(mode_of(Some("")), Mode::Need);
        assert_eq!(mode_of(Some("0")), Mode::Off);
        assert_eq!(mode_of(Some(" off ")), Mode::Off);
        assert_eq!(mode_of(Some("OFF")), Mode::Off);
        assert_eq!(mode_of(Some("all")), Mode::All);
        assert_eq!(mode_of(Some("All")), Mode::All);
    }

    #[test]
    fn only_what_the_world_did_not_take_goes_and_a_spare_stays() {
        // 139 free, 120 of them taken by nobody in the window: 16 of those stay.
        assert_eq!(releasable(Mode::Need, 139, Some(120), 16), 104);
        // What stays free covers the most the world took at once (19) and the spare.
        assert_eq!(139 - releasable(Mode::Need, 139, Some(120), 16), 19 + 16);
        // No more than the spare unused: nothing.
        assert_eq!(releasable(Mode::Need, 139, Some(16), 16), 0);
        assert_eq!(releasable(Mode::Need, 139, Some(9), 16), 0);
        // The world took every one at some moment: nothing.
        assert_eq!(releasable(Mode::Need, 139, Some(0), 16), 0);
        // The marks do not cover the window yet (a pause soon after the load): nothing.
        assert_eq!(releasable(Mode::Need, 139, None, 16), 0);
        // A mark above what is free now (the pool is in use by the pause) never passes it.
        assert_eq!(releasable(Mode::Need, 20, Some(120), 16), 4);
        assert_eq!(releasable(Mode::Need, 0, Some(120), 16), 0);
    }

    #[test]
    fn off_lets_nothing_go_and_all_lets_every_free_one_go() {
        assert_eq!(releasable(Mode::Off, 139, Some(120), 16), 0);
        assert_eq!(releasable(Mode::All, 139, Some(0), 16), 139);
        assert_eq!(releasable(Mode::All, 139, None, 16), 139);
        assert_eq!(releasable(Mode::All, 0, None, 16), 0);
    }

    #[test]
    fn a_trim_starts_after_seconds_of_pause_and_once_a_pause() {
        let pools = [(139, Some(120)), (6, Some(6)), (800, Some(300))];
        let may = Due::Trim([104, 2, 268]);
        // In play (0 s paused) and in the first seconds of a pause: none.
        assert_eq!(due(Mode::Need, 0, false, false, &pools), Due::Wait);
        assert_eq!(
            due(Mode::Need, PAUSE_SECONDS - 1, false, false, &pools),
            Due::Wait
        );
        assert_eq!(due(Mode::Need, PAUSE_SECONDS, false, false, &pools), may);
        assert_eq!(due(Mode::Need, 600, false, false, &pools), may);
        // This pause had its look, or a trim is under way.
        assert_eq!(due(Mode::Need, 600, true, false, &pools), Due::Wait);
        assert_eq!(due(Mode::Need, 600, false, true, &pools), Due::Wait);
        // Off.
        assert_eq!(due(Mode::Off, 600, false, false, &pools), Due::Wait);
        // The measurement is not in play either.
        assert_eq!(due(Mode::All, 0, false, false, &pools), Due::Wait);
    }

    #[test]
    fn a_trim_with_nothing_to_let_go_does_not_start() {
        // Soon after the load: no marks.
        let early = [(139, None), (6, None), (800, None)];
        assert_eq!(due(Mode::Need, 60, false, false, &early), Due::Nothing);
        // The measurement needs none.
        assert_eq!(
            due(Mode::All, 60, false, false, &early),
            Due::Trim([139, 6, 800])
        );
        // Only the spares are unused.
        let tight = [(139, Some(16)), (6, Some(4)), (800, Some(32))];
        assert_eq!(due(Mode::Need, 60, false, false, &tight), Due::Nothing);
        // One pool has something.
        let lists = [(139, Some(0)), (6, Some(0)), (800, Some(33))];
        assert_eq!(
            due(Mode::Need, 60, false, false, &lists),
            Due::Trim([0, 0, 1])
        );
        // Empty pools.
        assert_eq!(
            due(Mode::All, 60, false, false, &[(0, None); POOLS]),
            Due::Nothing
        );
    }

    #[test]
    fn the_trim_line_says_what_went_and_the_card_before_and_after() {
        let t = Trim {
            mode: Mode::Need,
            paused_s: 5,
            released: [104, 2, 268],
            steps: 47,
            ms: 1213,
            ended: false,
            frames: 2,
            before: Some([6930 * MIB, 1729 * MIB]),
            after: Some([6790 * MIB, 1590 * MIB]),
        };
        assert_eq!(
            trim_text(&t),
            "card memory, pause trim: 106 command allocators (104 direct, 2 copy) and 268 idle \
             host lists let go in 47 steps over 1213 ms, 5 s into a pause; the card's use 6930 \
             MB before and 6790 MB 2 frames after the last release (-140 MB); named by no pool \
             1729 MB before and 1590 MB after (-139 MB)"
        );
        let t = Trim {
            mode: Mode::All,
            ended: true,
            before: None,
            ..t
        };
        assert_eq!(
            trim_text(&t),
            "card memory, pause trim: 106 command allocators (104 direct, 2 copy) and 268 idle \
             host lists let go in 47 steps over 1213 ms, 5 s into a pause \
             (SIMONE_PAUSE_TRIM=all: every free one), stopped as the pause ended; the system \
             reports no figures of the card's use"
        );
    }

    #[test]
    fn the_minute_line_says_the_owners_and_the_two_figures() {
        let o = Owners {
            graphics: 5837,
            drawn: 1937,
            graphics_made: 12,
            compute: 2700,
            compute_made: 0,
            allocators: 445,
            allocators_free: 139,
            allocators_unused: Some(37),
            lists: 1650,
            lists_idle: 800,
            lists_unused: None,
            unnamed: Some(1858 * MIB),
            shared: Some(312 * MIB),
        };
        assert_eq!(
            minute_text(&o),
            "card memory, owners outside the pools, last minute: the title's pipelines alive \
             5837 graphics (12 made in the minute, 1937 kept from the drawn list) and 2700 \
             compute (0 made in the minute); command allocators 445 alive, 139 free, 37 of them \
             not taken in the last 5 min of the world; host lists 1650 alive, 800 idle, the \
             world has not run for 5 min yet; named by no pool 1858 MB; the PC's shared memory \
             in use 312 MB"
        );
        let o = Owners {
            unnamed: None,
            shared: None,
            ..o
        };
        assert!(minute_text(&o).ends_with(
            "named by no pool not reported; the PC's shared memory in use not reported"
        ));
    }
}
