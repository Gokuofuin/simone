//! The title's recording phases, timed on the CPU (`SIMONE_CARD_TIMES`; nothing
//! otherwise: each place here costs one load of a cached flag).
//!
//! The title records a frame as render phases (lighting, scene, shadows and
//! so on), each a job on one of its threads. The front end's detour of the
//! function that runs a phase ([`phase`]) names the phase to the layer for as
//! long as it records. With the sums on, each run of a phase is timed, and
//! what the thread does meanwhile is counted against it: the
//! `ExecuteIndirect`, draw and dispatch calls ([`count`]) and the binds of
//! tables' lists (`State::stand`, [`stand_begin`], [`stand_end`]).
//!
//! The phase on the critical path of the frame is the one that records last:
//! at each `ExecuteCommandLists` of the title ([`execute`]) the phase that
//! ended last is noted, and at the end of the frame ([`frame`]) the note of
//! the frame's last call is counted for that phase. The report ([`report`])
//! says which phase that was most often, and how long its runs are.
//!
//! A phase run inside another one (the title does not do it, as far as is
//! known) counts its calls for itself and its time in both.

use std::cell::{Cell, RefCell};
use std::sync::Mutex;
use std::time::Instant;

/// The numbers a phase can have (the title's record holds one byte).
const PHASES: usize = 256;
/// The slot of what happens on a thread outside any phase.
const OUTSIDE: usize = PHASES;

/// A call of the title's that a phase makes many of.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Call {
    /// `ExecuteIndirect`.
    Indirect,
    /// A draw of any other kind (mesh dispatches included).
    Draw,
    /// A compute dispatch.
    Dispatch,
}

const CALLS: usize = 3;
const CALL_NAMES: [&str; CALLS] = ["ExecuteIndirect", "draws", "dispatches"];

/// What a phase's runs summed since the last report (or one run so far).
#[derive(Clone, Copy)]
struct Sum {
    name: Option<&'static str>,
    runs: u64,
    nanos: u64,
    longest: u64,
    calls: [u64; CALLS],
    /// Calls of `State::stand`, and of those the ones that built the list.
    stands: u64,
    stand_nanos: u64,
    builds: u64,
    build_nanos: u64,
}

impl Sum {
    const NEW: Sum = Sum {
        name: None,
        runs: 0,
        nanos: 0,
        longest: 0,
        calls: [0; CALLS],
        stands: 0,
        stand_nanos: 0,
        builds: 0,
        build_nanos: 0,
    };

    /// The calls and binds of a run, into the sum.
    fn add_work(&mut self, run: &Sum) {
        for (to, from) in self.calls.iter_mut().zip(run.calls) {
            *to += from;
        }
        self.stands += run.stands;
        self.stand_nanos += run.stand_nanos;
        self.builds += run.builds;
        self.build_nanos += run.build_nanos;
    }

    /// One call of `State::stand` of `nanos`, which built the list or not.
    fn add_stand(&mut self, nanos: u64, built: bool) {
        self.stands += 1;
        self.stand_nanos += nanos;
        if built {
            self.builds += 1;
            self.build_nanos += nanos;
        }
    }
}

/// The sums by phase, and what finds the critical phase of a frame.
struct Table {
    sums: [Sum; PHASES + 1],
    /// The phase that ended last, on any thread: its number and its run's
    /// nanoseconds.
    ended: Option<(usize, u64)>,
    /// `ended` at the title's last `ExecuteCommandLists` of the frame so far.
    at_execute: Option<(usize, u64)>,
    /// By phase: frames whose last `ExecuteCommandLists` came right after
    /// the phase, and the nanoseconds of those runs.
    critical: [(u64, u64); PHASES],
}

impl Table {
    const NEW: Table = Table {
        sums: [Sum::NEW; PHASES + 1],
        ended: None,
        at_execute: None,
        critical: [(0, 0); PHASES],
    };

    /// A run of phase `id` of `nanos` ended.
    fn ended(&mut self, id: usize, nanos: u64) {
        self.ended = Some((id, nanos));
    }

    /// The title called `ExecuteCommandLists`.
    fn execute(&mut self) {
        self.at_execute = self.ended;
    }

    /// The frame ended: its last call's note goes to the phase it names.
    fn frame(&mut self) {
        if let Some((id, nanos)) = self.at_execute.take() {
            let c = &mut self.critical[id];
            *c = (c.0 + 1, c.1 + nanos);
        }
    }
}

static TABLE: Mutex<Table> = Mutex::new(Table::NEW);

fn table() -> std::sync::MutexGuard<'static, Table> {
    TABLE.lock().unwrap_or_else(|e| e.into_inner())
}

thread_local! {
    /// What the phase this thread records now has counted so far.
    static OPEN: RefCell<Option<Sum>> = const { RefCell::new(None) };
    /// The number of the phase this thread records now ([`open_phase`]).
    static CURRENT: Cell<Option<u16>> = const { Cell::new(None) };
    /// While this thread replays calls the title made in a phase on another
    /// thread (`crate::list`'s `deferred`): the phase, and what the replay
    /// has counted for it so far ([`replay_phase`]).
    static REPLAY: RefCell<Option<(usize, Sum)>> = const { RefCell::new(None) };
    /// The last `State::stand` of this thread built a list ([`built`]).
    static BUILT: Cell<bool> = const { Cell::new(false) };
}

/// A run of a phase on this thread, until the guard goes: timed (with the
/// sums on) and named to the sampler (with `SIMONE_SAMPLE`).
pub struct Phase {
    _timed: Option<Timed>,
    _sampled: Option<crate::cpusample::Entered>,
}

/// A run of a phase being timed.
struct Timed {
    id: usize,
    name: &'static str,
    since: Instant,
    /// The phase this one interrupted on the thread.
    outer: Option<Sum>,
    /// Its number ([`open_phase`]).
    outer_phase: Option<u16>,
}

/// The title's phase `id`, called `name`, is run on this thread until the
/// guard goes. None unless the sums or the sampler are on.
pub fn phase(id: u32, name: &'static str) -> Option<Phase> {
    let sampled = crate::cpusample::enter(id, name);
    let timed = crate::cardzones::times().then(|| {
        let id = (id as usize).min(PHASES - 1);
        let outer = OPEN.with(|o| o.borrow_mut().replace(Sum::NEW));
        let outer_phase = CURRENT.replace(Some(id as u16));
        Timed {
            id,
            name,
            since: Instant::now(),
            outer,
            outer_phase,
        }
    });
    if timed.is_none() && sampled.is_none() {
        return None;
    }
    Some(Phase {
        _timed: timed,
        _sampled: sampled,
    })
}

impl Drop for Timed {
    fn drop(&mut self) {
        let nanos = self.since.elapsed().as_nanos() as u64;
        let run = OPEN.with(|o| std::mem::replace(&mut *o.borrow_mut(), self.outer.take()));
        CURRENT.set(self.outer_phase);
        let mut t = table();
        let sum = &mut t.sums[self.id];
        sum.name = Some(self.name);
        sum.runs += 1;
        sum.nanos += nanos;
        sum.longest = sum.longest.max(nanos);
        if let Some(run) = run {
            sum.add_work(&run);
        }
        t.ended(self.id, nanos);
    }
}

/// Adds `f` to the open phase of this thread, or to the slot of what is
/// outside any phase.
fn with_open(f: impl FnOnce(&mut Sum)) {
    let mut f = Some(f);
    // A replay of another thread's calls counts for the phase they were made in.
    REPLAY.with(|r| {
        if let Some((_, run)) = r.borrow_mut().as_mut() {
            f.take().expect("once")(run);
        }
    });
    let Some(f) = f else { return };
    let mut f = Some(f);
    OPEN.with(|o| {
        if let Some(open) = o.borrow_mut().as_mut() {
            f.take().expect("once")(open);
        }
    });
    if let Some(f) = f {
        f(&mut table().sums[OUTSIDE]);
    }
}

/// The number of the phase this thread records now, with the sums on: for
/// calls noted to be replayed on another thread ([`replay_phase`]).
#[inline]
pub(crate) fn open_phase() -> Option<u16> {
    if crate::cardzones::times() { CURRENT.get() } else { None }
}

/// From here on this thread replays calls the title made in phase `phase`
/// (`None`: outside any, or the end of the replay): the binds it makes count
/// for that phase, and what was counted for the one before goes into its sum.
pub(crate) fn replay_phase(phase: Option<u16>) {
    if !crate::cardzones::times() {
        return;
    }
    let before = REPLAY.with(|r| r.borrow_mut().take());
    if let Some((id, run)) = before {
        table().sums[id].add_work(&run);
    }
    if let Some(id) = phase {
        REPLAY.with(|r| *r.borrow_mut() = Some((usize::from(id).min(PHASES - 1), Sum::NEW)));
    }
}

/// The title made a call of kind `call` on this thread.
#[inline]
pub(crate) fn count(call: Call) {
    if crate::cardzones::times() {
        with_open(|s| s.calls[call as usize] += 1);
    }
}

/// Before `State::stand`: the clock, with the sums on.
#[inline]
pub(crate) fn stand_begin() -> Option<Instant> {
    crate::cardzones::times().then(|| {
        BUILT.set(false);
        Instant::now()
    })
}

/// In `State::stand`, where it builds the list (not finds it standing).
#[inline]
pub(crate) fn built() {
    if crate::cardzones::times() {
        BUILT.set(true);
    }
}

/// After the `State::stand` that [`stand_begin`] gave `since` for.
#[inline]
pub(crate) fn stand_end(since: Option<Instant>) {
    if let Some(since) = since {
        let nanos = since.elapsed().as_nanos() as u64;
        let built = BUILT.replace(false);
        with_open(|s| s.add_stand(nanos, built));
    }
}

/// The title called `ExecuteCommandLists`.
pub(crate) fn execute() {
    table().execute();
}

/// A frame ended (the present).
pub(crate) fn frame() {
    table().frame();
}

/// One phase's text in the report.
fn describe(id: usize, s: &Sum, frames: f64) -> String {
    let ms = |nanos: u64| nanos as f64 / 1e6 / frames;
    let calls: Vec<String> = CALL_NAMES
        .iter()
        .zip(s.calls)
        .filter(|(_, n)| *n > 0)
        .map(|(name, n)| format!("{name} {:.0}", n as f64 / frames))
        .collect();
    format!(
        "{}: {:.2} ms ({:.2} runs, longest {:.2} ms; {}; stand {:.2} ms in {:.0} calls, builds {:.2} ms in {:.0})",
        s.name.map_or_else(|| format!("phase {id}"), str::to_owned),
        ms(s.nanos),
        s.runs as f64 / frames,
        s.longest as f64 / 1e6,
        if calls.is_empty() {
            "no calls".to_owned()
        } else {
            calls.join(", ")
        },
        ms(s.stand_nanos),
        s.stands as f64 / frames,
        ms(s.build_nanos),
        s.builds as f64 / frames,
    )
}

/// With `SIMONE_CARD_TIMES`, behind the frame line: the title's recording
/// phases since the last report, over `frames` frames. The heaviest eight by
/// time a frame (each: its runs' summed time, runs a frame, the longest
/// run, the calls the thread made while recording it, the time in
/// `State::stand` and in those that built the list), then what happened
/// outside any phase, then the phases that ended last before the frame's last
/// `ExecuteCommandLists` (the most frequent is on the critical path).
pub(crate) fn report(frames: f64) {
    if !crate::cardzones::times() {
        return;
    }
    let (sums, critical) = {
        let mut t = table();
        (
            std::mem::replace(&mut t.sums, [Sum::NEW; PHASES + 1]),
            std::mem::replace(&mut t.critical, [(0, 0); PHASES]),
        )
    };
    let mut order: Vec<usize> = (0..PHASES).filter(|&i| sums[i].runs > 0).collect();
    if order.is_empty() {
        return;
    }
    order.sort_by_key(|&i| std::cmp::Reverse(sums[i].nanos));
    let heaviest: Vec<String> = order
        .iter()
        .take(8)
        .map(|&i| describe(i, &sums[i], frames))
        .collect();
    let outside = &sums[OUTSIDE];
    let mut last: Vec<usize> = (0..PHASES).filter(|&i| critical[i].0 > 0).collect();
    last.sort_by_key(|&i| std::cmp::Reverse(critical[i].0));
    let last: Vec<String> = last
        .iter()
        .take(3)
        .map(|&i| {
            let (n, nanos) = critical[i];
            let name = sums[i]
                .name
                .map_or_else(|| format!("phase {i}"), str::to_owned);
            format!(
                "{name} in {n} frames, mean run {:.2} ms",
                nanos as f64 / n as f64 / 1e6
            )
        })
        .collect();
    tracing::info!(
        "the title's recording phases (SIMONE_CARD_TIMES), per frame over {frames:.0} frames, the heaviest {} of {} as \
         name: ms a frame (runs a frame, longest run in ms; calls a frame; ms in State::stand and calls, ms in those \
         that built a list and their number): {}; outside any phase: {:.0} ExecuteIndirect, {:.0} draws, {:.0} \
         dispatches, stand {:.2} ms in {:.0} calls; the phase that ended last before the frame's last \
         ExecuteCommandLists (the critical one is the first), by frames: {}",
        heaviest.len(),
        order.len(),
        heaviest.join("; "),
        outside.calls[Call::Indirect as usize] as f64 / frames,
        outside.calls[Call::Draw as usize] as f64 / frames,
        outside.calls[Call::Dispatch as usize] as f64 / frames,
        outside.stand_nanos as f64 / 1e6 / frames,
        outside.stands as f64 / frames,
        if last.is_empty() {
            "none".to_owned()
        } else {
            last.join("; ")
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_phase_that_ended_last_before_the_last_execute_is_counted() {
        let mut t = Table::NEW;
        t.ended(1, 10);
        t.execute();
        t.ended(2, 20);
        t.ended(3, 30);
        t.execute();
        t.frame();
        assert_eq!(t.critical[3], (1, 30));
        assert_eq!(t.critical[1], (0, 0));
        assert_eq!(t.critical[2], (0, 0));
    }

    #[test]
    fn a_frame_with_no_execute_counts_nothing() {
        let mut t = Table::NEW;
        t.ended(5, 7);
        t.frame();
        assert!(t.critical.iter().all(|c| *c == (0, 0)));
        // The note of a frame is not counted again by the next frame.
        t.execute();
        t.frame();
        assert_eq!(t.critical[5], (1, 7));
        t.frame();
        assert_eq!(t.critical[5], (1, 7));
    }

    #[test]
    fn frames_add_up_by_phase() {
        let mut t = Table::NEW;
        for nanos in [10, 30] {
            t.ended(4, nanos);
            t.execute();
            t.frame();
        }
        assert_eq!(t.critical[4], (2, 40));
    }

    #[test]
    fn a_runs_work_goes_into_the_sum() {
        let mut total = Sum::NEW;
        let mut run = Sum::NEW;
        run.calls = [3, 2, 1];
        run.add_stand(15, false);
        run.add_stand(25, true);
        total.add_work(&run);
        total.add_work(&run);
        assert_eq!(total.calls, [6, 4, 2]);
        assert_eq!(
            (
                total.stands,
                total.stand_nanos,
                total.builds,
                total.build_nanos
            ),
            (4, 80, 2, 50)
        );
    }

    #[test]
    fn work_goes_to_the_open_phase_else_outside() {
        // (The sums are on only with SIMONE_CARD_TIMES, so this drives the
        // thread's open phase by hand.)
        OPEN.with(|o| *o.borrow_mut() = Some(Sum::NEW));
        with_open(|s| s.calls[Call::Indirect as usize] += 2);
        let open = OPEN.with(|o| o.borrow_mut().take()).unwrap();
        assert_eq!(open.calls, [2, 0, 0]);
        let before = table().sums[OUTSIDE].calls[Call::Dispatch as usize];
        with_open(|s| s.calls[Call::Dispatch as usize] += 1);
        assert_eq!(
            table().sums[OUTSIDE].calls[Call::Dispatch as usize],
            before + 1
        );
    }
}
