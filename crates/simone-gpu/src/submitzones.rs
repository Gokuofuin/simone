//! The submit path's zones in the profiler (builds that are its client,
//! `simone_tracy::ON`; nothing otherwise): the title's queue calls and
//! present, the frame event wait, the layer's places around a submission
//! ([`enter`]), the stages of a submission one after another inside it
//! ([`submission`], [`to`]), and the waits and host calls inside those
//! ([`within`], [`host`]).
//!
//! A place entered is a zone until its guard goes; a stage is a zone from
//! its [`to`] until the next one or the end of the place it is in. A place
//! entered inside a stage is a zone inside the stage's, its own stages end
//! with it, and the stage goes on after it: zones end in the order they
//! began.
//! A reader of the trace finds the frames by "the title's present".
//!
//! With `SIMONE_CARD_TIMES` the same places and stages are also timed on the
//! CPU, with no profiler: each stage's time (without the stages entered
//! inside it) and its count are summed per [`Place`], and [`report`] says
//! them once a report period, with the submissions' lists and steps and
//! the time the submission lock is held. Without the setting each call
//! here costs one load of a cached flag.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use simone_tracy::Zone;

/// A place or stage that has a zone.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    // `Host::submit`, stage by stage.
    /// Waiting for the submission lock.
    Lock,
    /// `plan_card_order`.
    Plan,
    /// `late_blocked` and the settle or wait it asks for.
    Blocked,
    /// The sweep, with the settle made for it.
    Sweep,
    /// `make_waiting`, `shadow::preparing`.
    Begin,
    /// The early send of the copy-queue work queued at the start
    /// (`small_and_heap_send`, the copy fence's signal).
    EarlyCopies,
    /// The one write-watch asking, its rechecks and the settles they ask for.
    AskOnce,
    /// `stale_under_flights` (inside the asking).
    Stale,
    /// `run_deferred` of each list (with its planned fills' wait).
    Steps,
    /// `prelude` of each list.
    Preludes,
    /// `Batch::flush`.
    Flush,
    /// `ask_once_end`, `take_snapshots`, the settle for card results.
    Snapshots,
    PiecesSend,
    TextureSend,
    SmallSend,
    CardBefore,
    /// `Touch::of` and the lists' waits behind the other queue's flights.
    Touch,
    /// The host's `ExecuteCommandLists` of the lists, its `Signal`, the
    /// card clock's signal.
    Execute,
    /// After the send: the ranges the flight declares, until the return.
    After,
    /// A submission that is waited for: from its execute to the return.
    Sync,
    // Outside `Host::submit`.
    /// The title's `ExecuteCommandLists`, outside what is below.
    Queue,
    /// `execute_late` around its submission: joining the line of flights.
    Join,
    /// `execute_late`: the wait for the line's lock.
    LineLock,
    /// `execute_late`: `in_air_changed`, under the line's lock.
    InAir,
    /// `execute_late` after the join: the settle or wait it asks for
    /// (fewer than 256 lists in the air; bottom-of-pipe writes).
    Most,
    /// `land`: landed flights' lists reset and kept.
    Land,
    /// `queue::release_held`, outside the submissions it makes.
    Release,
    /// The title's present, outside the above.
    Present,
    /// The title's queue `Signal`.
    Signal,
    /// The title's queue `Wait`.
    Wait,
    /// The frame event wait (`frame::wait`, sleeping to the tick).
    FrameWait,
}

/// A wait or host call inside a place ([`within`]).
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Waiting for flights to land, or for the card.
    Landings,
    /// Waiting for the submission lock outside a submission.
    Lock,
    /// A host call of the layer's own: list resets and closes,
    /// `ExecuteCommandLists`, `UpdateTileMappings`, signals.
    Host,
}

thread_local! {
    /// The zone of the stage this thread is in.
    static STAGE: RefCell<Option<Zone>> = const { RefCell::new(None) };
}

fn of(place: Place) -> Zone {
    use simone_tracy::location as at;
    if !simone_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match place {
        Place::Lock => at!("submit: the submission lock"),
        Place::Plan => at!("submit: plan_card_order"),
        Place::Blocked => at!("submit: late_blocked"),
        Place::Sweep => at!("submit: sweep"),
        Place::Begin => at!("submit: make_waiting"),
        Place::EarlyCopies => at!("submit: early copy send"),
        Place::AskOnce => at!("submit: the write-watch asking"),
        Place::Stale => at!("submit: stale_under_flights"),
        Place::Steps => at!("submit: steps (copies, refreshes, fills)"),
        Place::Preludes => at!("submit: preludes"),
        Place::Flush => at!("submit: flushes"),
        Place::Snapshots => at!("submit: snapshots"),
        Place::PiecesSend => at!("submit: pieces_send"),
        Place::TextureSend => at!("submit: texture_send"),
        Place::SmallSend => at!("submit: small_send"),
        Place::CardBefore => at!("submit: card_before"),
        Place::Touch => at!("submit: Touch::of"),
        Place::Execute => at!("submit: execute and signal"),
        Place::After => at!("submit: after the send"),
        Place::Sync => at!("submit: waited-for submission"),
        Place::Queue => at!("the title's ExecuteCommandLists"),
        Place::Join => at!("execute_late: join the line"),
        Place::LineLock => at!("execute_late: the line's lock"),
        Place::InAir => at!("execute_late: in_air_changed"),
        Place::Most => at!("execute_late: the wait under 256 lists"),
        Place::Land => at!("land: lists reset"),
        Place::Release => at!("release_held"),
        Place::Present => at!("the title's present"),
        Place::Signal => at!("the title's queue Signal"),
        Place::Wait => at!("the title's queue Wait"),
        Place::FrameWait => at!("frame event wait"),
    })
}

/// A place's zone and the stage it interrupts, until the guard goes.
#[must_use]
pub(crate) struct Opened {
    zone: Option<Zone>,
    outer: Option<Zone>,
    /// With `SIMONE_CARD_TIMES`: the place of the clock's stage this one
    /// interrupted (`Some(None)`: there was none).
    clock: Option<Option<usize>>,
}

/// In `place` until the guard goes.
pub(crate) fn enter(place: Place) -> Opened {
    let clock = clock::enter(place);
    if !simone_tracy::ON {
        return Opened { zone: None, outer: None, clock };
    }
    let zone = of(place);
    let outer = STAGE.with(|s| s.take());
    Opened { zone: Some(zone), outer, clock }
}

/// `Host::submit` until the guard goes: its first stage is the lock.
pub(crate) fn submission() -> Opened {
    let clock = clock::enter(Place::Lock);
    if !simone_tracy::ON {
        return Opened { zone: None, outer: None, clock };
    }
    let zone = simone_tracy::zone!("submission");
    let outer = STAGE.with(|s| s.replace(Some(of(Place::Lock))));
    Opened { zone: Some(zone), outer, clock }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if let Some(outer) = self.clock.take() {
            clock::leave(outer);
        }
        if !simone_tracy::ON {
            return;
        }
        // Its last stage, then itself, then the stage it interrupted
        // goes on: zones end in the order they began.
        drop(STAGE.with(|s| s.take()));
        drop(self.zone.take());
        let outer = self.outer.take();
        STAGE.with(|s| *s.borrow_mut() = outer);
    }
}

/// The next stage of a submission (or the next part of a place).
pub(crate) fn to(place: Place) {
    clock::to(place);
    if !simone_tracy::ON {
        return;
    }
    drop(STAGE.with(|s| s.take()));
    let next = of(place);
    STAGE.with(|s| *s.borrow_mut() = Some(next));
}

/// A wait or host call, a zone until it goes.
pub(crate) fn within(kind: Kind) -> Zone {
    use simone_tracy::location as at;
    if !simone_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match kind {
        Kind::Landings => at!("wait: landings or the card"),
        Kind::Lock => at!("wait: the submission lock"),
        Kind::Host => at!("host call"),
    })
}

/// `f`, a host call of the layer's own ([`Kind::Host`]).
pub(crate) fn host<R>(f: impl FnOnce() -> R) -> R {
    let _host = within(Kind::Host);
    f()
}

/// The places, in the order of the enum (and so of the submit path).
const ALL: [Place; PLACES] = [
    Place::Lock,
    Place::Plan,
    Place::Blocked,
    Place::Sweep,
    Place::Begin,
    Place::EarlyCopies,
    Place::AskOnce,
    Place::Stale,
    Place::Steps,
    Place::Preludes,
    Place::Flush,
    Place::Snapshots,
    Place::PiecesSend,
    Place::TextureSend,
    Place::SmallSend,
    Place::CardBefore,
    Place::Touch,
    Place::Execute,
    Place::After,
    Place::Sync,
    Place::Queue,
    Place::Join,
    Place::LineLock,
    Place::InAir,
    Place::Most,
    Place::Land,
    Place::Release,
    Place::Present,
    Place::Signal,
    Place::Wait,
    Place::FrameWait,
];

/// How many places there are (`FrameWait` is the last).
pub(crate) const PLACES: usize = Place::FrameWait as usize + 1;

/// A place in one word, for the frame trace's line (`crate::frametrace`),
/// in the order of the enum.
pub(crate) const SHORT: [&str; PLACES] = [
    "lock",
    "plan",
    "blocked",
    "sweep",
    "begin",
    "earlycopies",
    "askonce",
    "stale",
    "steps",
    "preludes",
    "flush",
    "snapshots",
    "pieces",
    "textures",
    "small",
    "cardbefore",
    "touch",
    "execute",
    "after",
    "sync",
    "queue",
    "join",
    "linelock",
    "inair",
    "most",
    "land",
    "release",
    "present",
    "signal",
    "wait",
    "framewait",
];

/// A place in plain words, for the `SIMONE_CARD_TIMES` line.
fn label(place: Place) -> &'static str {
    match place {
        Place::Lock => "waiting for the submission lock",
        Place::Plan => "plan_card_order",
        Place::Blocked => "late_blocked and the settle or wait it asks for",
        Place::Sweep => "sweep",
        Place::Begin => "make_waiting, slotfree send, queue orders, object_send, preparing",
        Place::EarlyCopies => "the early copy send (small_and_heap_send, sparse send, copy fence signal)",
        Place::AskOnce => "the one write-watch asking and its rechecks",
        Place::Stale => "stale_under_flights",
        Place::Steps => "the steps of each list (run_deferred)",
        Place::Preludes => "the prelude of each list",
        Place::Flush => "the flush of the refreshes",
        Place::Snapshots => "ask_once_end and take_snapshots",
        Place::PiecesSend => "pieces_send",
        Place::TextureSend => "texture_send",
        Place::SmallSend => "small_and_heap_send, sparse send",
        Place::CardBefore => "card_before and sends_signal",
        Place::Touch => "Touch::of and the waits behind the other queue",
        Place::Execute => "send_groups (the host's ExecuteCommandLists and Signal)",
        Place::After => "declared_writes, closed_ranges and the flight's ranges",
        Place::Sync => "a submission waited for, after its send",
        Place::Queue => "the title's ExecuteCommandLists outside the other stages",
        Place::Join => "execute_late: the join of the flight to the line",
        Place::LineLock => "execute_late: the wait for the line's lock",
        Place::InAir => "execute_late: in_air_changed",
        Place::Most => "execute_late: the wait under LATE_MOST lists in the air",
        Place::Land => "land (the lander's thread)",
        Place::Release => "release_held",
        Place::Present => "the title's present outside the other stages",
        Place::Signal => "the title's queue Signal",
        Place::Wait => "the title's queue Wait",
        Place::FrameWait => "the frame event wait",
    }
}

/// The CPU clock of the stages (`SIMONE_CARD_TIMES`, and the frame trace,
/// which takes each stage's time for its frame). Each thread is in one
/// stage at a time: the stage of the last [`to`] or [`enter`]. A place
/// entered inside a stage pauses it, so a stage's time is its own.
mod clock {
    use super::{AtomicU64, PLACES, Place, Relaxed};
    use std::cell::Cell;
    use std::time::Instant;

    /// Since the last report, per place: nanoseconds in its stages, and
    /// how many stages began.
    pub(super) static NANOS: [AtomicU64; PLACES] = [const { AtomicU64::new(0) }; PLACES];
    pub(super) static BEGUN: [AtomicU64; PLACES] = [const { AtomicU64::new(0) }; PLACES];

    thread_local! {
        /// The stage this thread is in (its place) and since when.
        static NOW: Cell<Option<(usize, Instant)>> = const { Cell::new(None) };
    }

    /// Whether the stages are timed.
    fn on() -> bool {
        crate::cardzones::times() || crate::frametrace::on()
    }

    /// The time of `stage` up to `now` goes to its place.
    fn charge(stage: Option<(usize, Instant)>, now: Instant) {
        if let Some((place, since)) = stage {
            let nanos = now.saturating_duration_since(since).as_nanos() as u64;
            NANOS[place].fetch_add(nanos, Relaxed);
            crate::frametrace::stage(place, nanos);
        }
    }

    /// A place begins inside the stage this thread is in, which waits:
    /// that stage's place (inside `Some`), or `None` with the clock off.
    pub(super) fn enter(place: Place) -> Option<Option<usize>> {
        if !on() {
            return None;
        }
        let now = Instant::now();
        let outer = NOW.take();
        charge(outer, now);
        BEGUN[place as usize].fetch_add(1, Relaxed);
        NOW.set(Some((place as usize, now)));
        Some(outer.map(|(place, _)| place))
    }

    /// The next stage of the place this thread is in.
    pub(super) fn to(place: Place) {
        if !on() {
            return;
        }
        let now = Instant::now();
        charge(NOW.take(), now);
        BEGUN[place as usize].fetch_add(1, Relaxed);
        NOW.set(Some((place as usize, now)));
    }

    /// The place ends, and the stage `outer` it interrupted goes on.
    pub(super) fn leave(outer: Option<usize>) {
        let now = Instant::now();
        charge(NOW.take(), now);
        NOW.set(outer.map(|place| (place, now)));
    }
}

/// The kinds of a list's steps, as `HostList::step_counts` counts them.
const STEP_KINDS: [&str; 7] = [
    "title copies",
    "fills",
    "refreshes",
    "exact refreshes",
    "steps that may write title memory",
    "host work",
    "shader-write declarations",
];

/// Since the last report: the lists run by submissions and their steps by
/// kind.
static LISTS: AtomicU64 = AtomicU64::new(0);
static STEPS: [AtomicU64; STEP_KINDS.len()] = [const { AtomicU64::new(0) }; STEP_KINDS.len()];

/// Since the last report: the sends to the copy queue that carried copies
/// (`small_and_heap_send`), the early ones (at the start of a submission,
/// `SIMONE_OPT_EARLY_COPIES`) and the late ones (after the lists' steps).
static COPY_SENDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Since the last report: how long the submission lock was held, and how
/// many times.
static HELD_NANOS: AtomicU64 = AtomicU64::new(0);
static HELD: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// When this thread took the submission lock.
    static LOCKED_AT: std::cell::Cell<Option<std::time::Instant>> =
        const { std::cell::Cell::new(None) };
}

/// A submission has run its list `steps` (by kind). With the sums on only.
pub(crate) fn listed(steps: [u64; STEP_KINDS.len()]) {
    LISTS.fetch_add(1, Relaxed);
    for (sum, n) in STEPS.iter().zip(steps) {
        sum.fetch_add(n, Relaxed);
    }
}

/// A send to the copy queue carried copies: `early` if it was the start's.
/// With the sums on only.
pub(crate) fn copies_sent(early: bool) {
    if crate::cardzones::times() {
        COPY_SENDS[usize::from(!early)].fetch_add(1, Relaxed);
    }
}

/// This thread has the submission lock now.
pub(crate) fn locked() {
    if crate::cardzones::times() {
        LOCKED_AT.set(Some(std::time::Instant::now()));
    }
}

/// This thread lets go of the submission lock.
pub(crate) fn unlocked() {
    if crate::cardzones::times()
        && let Some(at) = LOCKED_AT.take()
    {
        HELD_NANOS.fetch_add(at.elapsed().as_nanos() as u64, Relaxed);
        HELD.fetch_add(1, Relaxed);
    }
}

/// The line of the submit path's times since the last report (once a
/// report period, with the sums on): per frame, each stage's milliseconds
/// and count in the order of the path, the submissions' lists and steps,
/// and the submission lock. `frames` is the frames of the period.
pub(crate) fn report(frames: f64) {
    let submissions = clock::BEGUN[Place::Lock as usize].load(Relaxed);
    let stages: Vec<String> = ALL
        .iter()
        .filter_map(|&place| {
            let n = clock::BEGUN[place as usize].swap(0, Relaxed);
            let nanos = clock::NANOS[place as usize].swap(0, Relaxed);
            let (ms, n) = (nanos as f64 / 1e6 / frames, n as f64 / frames);
            (n > 0.0).then(|| format!("{} {ms:.3} ({n:.1})", label(place)))
        })
        .collect();
    let lists = LISTS.swap(0, Relaxed);
    let steps: Vec<u64> = STEPS.iter().map(|n| n.swap(0, Relaxed)).collect();
    let (held_nanos, held) = (HELD_NANOS.swap(0, Relaxed), HELD.swap(0, Relaxed));
    let [early, late] = [0, 1].map(|i| COPY_SENDS[i].swap(0, Relaxed) as f64 / frames);
    if stages.is_empty() {
        return;
    }
    let by_kind: Vec<String> = STEP_KINDS
        .iter()
        .zip(&steps)
        .map(|(kind, &n)| format!("{kind} {:.1}", n as f64 / frames))
        .collect();
    tracing::info!(
        "the submit path by stage (SIMONE_CARD_TIMES), per frame over {frames:.0} frames, as ms \
         (stages begun), each stage without the stages entered inside it, in the order of the \
         path: {}; \
         submissions {:.1}, lists {:.1} ({:.1} in a submission), steps {:.0} ({}); sends to the \
         copy queue with copies: early {early:.2}, late {late:.2}; the submission \
         lock held {:.3} ms in {:.1} holds",
        stages.join("; "),
        submissions as f64 / frames,
        lists as f64 / frames,
        lists as f64 / submissions.max(1) as f64,
        steps.iter().sum::<u64>() as f64 / frames,
        by_kind.join(", "),
        held_nanos as f64 / 1e6 / frames,
        held as f64 / frames,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_place_has_a_slot_in_order_and_a_label() {
        let mut labels = std::collections::HashSet::new();
        for (i, &place) in ALL.iter().enumerate() {
            assert_eq!(place as usize, i, "{} is out of order in ALL", label(place));
            assert!(labels.insert(label(place)), "two places are called {}", label(place));
        }
    }
}
