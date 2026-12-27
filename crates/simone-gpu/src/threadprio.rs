//! The priority of the layer's threads that the frame waits for.
//!
//! The replay pool (`SIMONE_DEFER_RECORD`, `crate::list`) makes the calls
//! the title's render threads noted, and the title's `ExecuteCommandLists`
//! waits for it. Its threads started at the normal priority, under the
//! title's job threads (above normal, with the title's priority cap or
//! without it) and beside the DirectStorage workers. A sample of a drive on
//! a processor with six cores (all ten usable processors busy) had each
//! pool thread ready and not running for as long as it ran: the frame
//! waited for threads that waited for a processor.
//!
//! `SIMONE_REPLAY_PRIORITY=normal|above|highest`: the pool threads'
//! priority. `above` (the default) is the title's job threads' with the cap,
//! and that of the layer's audio decoder threads. `normal` is what the pool
//! had before. `highest` is above the layer's audio threads: a risk for the
//! sound, so it is not the default.
//!
//! `SIMONE_REPLAY_BOOST=above|highest`: the pool threads' priority only
//! while a thread of the title sleeps in `ExecuteCommandLists` for jobs
//! that pool threads run ([`frame_waits`]). The pool then takes a
//! processor from the title's job threads only in the stretch in which the
//! frame can do nothing but wait for the pool.
//!
//! `SIMONE_REPLAY_BOOST_SCOPE=pool|list`: whom the boost reaches. `pool`:
//! every pool thread. `list`: only the pool threads that make a job of the
//! list that the title's thread waits for ([`job`]), so that the other pool
//! threads (they make chunks of the next frame) do not take a processor
//! from the title's threads.
//!
//! `SIMONE_REPLAY_ALTERNATE=<seconds>` (a measurement tool, with
//! `SIMONE_FRAME_TRACE`): the two switches above apply for that many
//! seconds, then not for as many, and so on. The frame trace says in each
//! line which it was (`alt=1` or `alt=0`), so that one run compares the two
//! at the same place and the same load.
//!
//! `SIMONE_RECORD_PRIORITY=above` (off unless asked): the title's record
//! threads (`crate::threadgroups` knows them) run one step above the
//! priority the title gave them, and at above normal at most ([`step_up`]).
//! In a drive on a processor with six cores those threads were ready with no
//! processor for two thirds of the time they could run, at the normal
//! priority under the title's job threads and the replay pool. A step puts
//! them beside those, not above them, and under every audio thread.
//!
//! `SIMONE_JOB_PRIORITY=normal` (off unless asked): the title's job threads
//! run at the normal priority. A job thread is a thread for which the title
//! asks "highest" (`SIMONE_TITLE_PRIORITY_CAP` holds that at above normal),
//! that is no audio thread, records no list and submits none ([`job_level`],
//! [`job_priority`], [`no_job`]). They then stand beside the title's record
//! threads, which the frame waits for, and under the replay pool. A thread
//! for which the title asks above normal, normal or less keeps that.
//!
//! `SIMONE_RECORD_ALTERNATE=<seconds>` and `SIMONE_SPLIT_ALTERNATE=<seconds>`
//! (measurement tools, with `SIMONE_FRAME_TRACE`): as
//! `SIMONE_REPLAY_ALTERNATE`, for the record threads' step and for the seats
//! of the processor split (`crate::threadgroups`). One of the three
//! alternates in a run ([`turn_of`]), and `alt=` in the frame trace is its.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

/// A thread priority that can be asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    Normal,
    Above,
    Highest,
}

/// The replay pool's priority with the switch unset: that of the title's
/// job threads with the title's priority cap. The pool makes the calls that
/// those threads noted, and the frame waits for it as it waits for them.
const REPLAY_DEFAULT: Level = Level::Above;

/// What a priority switch asks for: nothing (unset or empty), a level, or
/// the text that is none.
fn asked(value: Option<&str>) -> Result<Option<Level>, String> {
    let Some(text) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    match text.to_ascii_lowercase().as_str() {
        "normal" | "0" | "off" => Ok(Some(Level::Normal)),
        "above" | "1" | "on" => Ok(Some(Level::Above)),
        "highest" | "2" => Ok(Some(Level::Highest)),
        _ => Err(text.to_owned()),
    }
}

/// The replay pool threads' priority (`SIMONE_REPLAY_PRIORITY`), read once.
fn replay() -> Level {
    static LEVEL: std::sync::OnceLock<Level> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| {
        let value = std::env::var("SIMONE_REPLAY_PRIORITY").ok();
        let level = match asked(value.as_deref()) {
            Ok(level) => level.unwrap_or(REPLAY_DEFAULT),
            Err(text) => {
                tracing::warn!(
                    value = text,
                    "SIMONE_REPLAY_PRIORITY: none of normal, above and highest; the default is used"
                );
                REPLAY_DEFAULT
            }
        };
        tracing::info!(
            ?level,
            "replay pool: thread priority (SIMONE_REPLAY_PRIORITY=normal|above|highest)"
        );
        level
    })
}

/// Whether the pool threads run above the normal priority
/// (`SIMONE_REPLAY_PRIORITY`).
pub(crate) fn above_normal() -> bool {
    replay() != Level::Normal
}

/// What `SIMONE_REPLAY_BOOST` gives the pool while a frame waits for it:
/// a level above the pool's own (`base`), else nothing.
fn boost_for(asked: Option<Level>, base: Level) -> Option<Level> {
    asked.filter(|&level| native(level) > native(base))
}

/// The pool threads' priority while a frame waits for them
/// (`SIMONE_REPLAY_BOOST`), read once; none: they keep their own.
fn boost() -> Option<Level> {
    static LEVEL: std::sync::OnceLock<Option<Level>> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| {
        let value = std::env::var("SIMONE_REPLAY_BOOST").ok();
        let asked = asked(value.as_deref()).unwrap_or_else(|text| {
            tracing::warn!(
                value = text,
                "SIMONE_REPLAY_BOOST: none of above and highest; the pool is not boosted"
            );
            None
        });
        let level = boost_for(asked, replay());
        if let Some(level) = level {
            tracing::info!(
                ?level,
                "replay pool: thread priority while ExecuteCommandLists waits for the pool \
                 (SIMONE_REPLAY_BOOST=above|highest)"
            );
        }
        level
    })
}

/// What `SIMONE_REPLAY_ALTERNATE` asks for: nothing (unset, empty, `0` or
/// `off`), a stretch of 0.5 to 600 seconds, or the text that is none.
fn asked_stretch(value: Option<&str>) -> Result<Option<std::time::Duration>, String> {
    let Some(text) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    if matches!(text.to_ascii_lowercase().as_str(), "0" | "off") {
        return Ok(None);
    }
    match text.parse::<f64>() {
        Ok(seconds) if (0.5..=600.0).contains(&seconds) => {
            Ok(Some(std::time::Duration::from_secs_f64(seconds)))
        }
        _ => Err(text.to_owned()),
    }
}

/// The length of a stretch with the priority switches and of one without
/// (`SIMONE_REPLAY_ALTERNATE`), read once; none: the switches always apply.
fn alternate() -> Option<std::time::Duration> {
    static STRETCH: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *STRETCH.get_or_init(|| {
        let value = std::env::var("SIMONE_REPLAY_ALTERNATE").ok();
        let stretch = asked_stretch(value.as_deref()).unwrap_or_else(|text| {
            tracing::warn!(
                value = text,
                "SIMONE_REPLAY_ALTERNATE: not a number of seconds from 0.5 to 600; no alternation"
            );
            None
        });
        if let Some(stretch) = stretch {
            tracing::info!(
                seconds = stretch.as_secs_f64(),
                "replay pool: SIMONE_REPLAY_PRIORITY and SIMONE_REPLAY_BOOST apply and do not apply \
                 in turns (SIMONE_REPLAY_ALTERNATE, a measurement tool; it needs \
                 SIMONE_FRAME_TRACE)"
            );
        }
        stretch
    })
}

/// Whether the priority switches apply `elapsed` after the start, with
/// stretches of `stretch`: in the first, the third and so on.
fn applies(elapsed: std::time::Duration, stretch: std::time::Duration) -> bool {
    (elapsed.as_nanos() / stretch.as_nanos().max(1)).is_multiple_of(2)
}

/// The pool's own priority in a stretch in which the priority switches
/// apply (`applied`), or in one in which the pool runs as it did before
/// there were such switches: at the normal priority.
fn pool_level(applied: bool) -> Level {
    if applied { replay() } else { Level::Normal }
}

/// The system's number for `level`.
fn native(level: Level) -> i32 {
    use windows_sys::Win32::System::Threading::{
        THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL,
    };
    match level {
        Level::Normal => THREAD_PRIORITY_NORMAL,
        Level::Above => THREAD_PRIORITY_ABOVE_NORMAL,
        Level::Highest => THREAD_PRIORITY_HIGHEST,
    }
}

/// Whom a boost reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// Every pool thread, while a thread of the title waits for any list.
    Pool,
    /// The pool threads that make a job of a list that a thread of the
    /// title waits for.
    List,
}

/// The boost's scope with the switch unset.
const SCOPE_DEFAULT: Scope = Scope::Pool;

/// What `SIMONE_REPLAY_BOOST_SCOPE` asks for: nothing (unset or empty), a
/// scope, or the text that is none.
fn asked_scope(value: Option<&str>) -> Result<Option<Scope>, String> {
    let Some(text) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    match text.to_ascii_lowercase().as_str() {
        "pool" => Ok(Some(Scope::Pool)),
        "list" => Ok(Some(Scope::List)),
        _ => Err(text.to_owned()),
    }
}

/// Whom the boost reaches (`SIMONE_REPLAY_BOOST_SCOPE`), read once.
fn scope() -> Scope {
    static SCOPE: std::sync::OnceLock<Scope> = std::sync::OnceLock::new();
    *SCOPE.get_or_init(|| {
        let value = std::env::var("SIMONE_REPLAY_BOOST_SCOPE").ok();
        let scope = match asked_scope(value.as_deref()) {
            Ok(scope) => scope.unwrap_or(SCOPE_DEFAULT),
            Err(text) => {
                tracing::warn!(
                    value = text,
                    "SIMONE_REPLAY_BOOST_SCOPE: none of pool and list; the default is used"
                );
                SCOPE_DEFAULT
            }
        };
        if boost().is_some() {
            tracing::info!(
                ?scope,
                "replay pool: the threads that the boost reaches (SIMONE_REPLAY_BOOST_SCOPE=pool|list)"
            );
        }
        scope
    })
}

/// The priority of a pool thread that makes a job of list `job` (0: none)
/// while threads of the title wait for the lists `waited`: `boost` if the
/// switches apply and the boost reaches the thread, else the pool's `own`.
fn level_for(
    boost: Option<Level>,
    own: Level,
    scope: Scope,
    applied: bool,
    waited: &[usize],
    job: usize,
) -> Level {
    let reached = match scope {
        Scope::Pool => !waited.is_empty(),
        Scope::List => job != 0 && waited.contains(&job),
    };
    match boost {
        Some(level) if applied && reached => level,
        _ => own,
    }
}

/// A pool thread: a handle of its own (never closed: the thread lives as
/// long as the process), the list of the job it makes now (0: none, and
/// known only with [`Scope::List`]), and the priority it has.
struct Slot {
    thread: usize,
    job: usize,
    level: Level,
}

/// The pool threads and the lists that threads of the title wait for now.
struct Boosted {
    slots: Vec<Slot>,
    waited: Vec<usize>,
    /// Whether the priority switches apply now (`SIMONE_REPLAY_ALTERNATE`;
    /// always without it).
    applied: bool,
}

static BOOSTED: Mutex<Boosted> = Mutex::new(Boosted {
    slots: Vec::new(),
    waited: Vec::new(),
    applied: true,
});

thread_local! {
    /// The place of this thread in [`Boosted::slots`], on a pool thread
    /// that is known there.
    static SLOT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

impl Boosted {
    /// Each pool thread (or only the one at `only`) gets the priority it is
    /// to have now ([`level_for`]), if it does not have it.
    fn refresh(&mut self, only: Option<usize>) {
        let (boost, own, scope) = (boost(), pool_level(self.applied), scope());
        let Boosted {
            slots,
            waited,
            applied,
        } = self;
        for (at, slot) in slots.iter_mut().enumerate() {
            if only.is_some_and(|only| only != at) {
                continue;
            }
            let level = level_for(boost, own, scope, *applied, &waited[..], slot.job);
            if slot.level != level {
                set(slot.thread, level);
                slot.level = level;
            }
        }
    }
}

/// What alternates in a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Turn {
    /// The replay pool's priority switches (`SIMONE_REPLAY_ALTERNATE`).
    Replay,
    /// The record threads' step (`SIMONE_RECORD_ALTERNATE`).
    Record,
    /// The seats of the processor split (`SIMONE_SPLIT_ALTERNATE`).
    Split,
}

/// The one alternation of a run and its stretch, of those asked for (each
/// with its stretch): the replay pool's, else the record threads', else the
/// split's. Two that alternate at once would say nothing about either.
fn turn_of(
    replay: Option<std::time::Duration>,
    record: Option<std::time::Duration>,
    split: Option<std::time::Duration>,
) -> Option<(Turn, std::time::Duration)> {
    replay
        .map(|stretch| (Turn::Replay, stretch))
        .or(record.map(|stretch| (Turn::Record, stretch)))
        .or(split.map(|stretch| (Turn::Split, stretch)))
}

/// The stretch the switch `name` asks for, if what it alternates is on
/// (`usable`; `needs` names that).
fn stretch_of(name: &str, usable: bool, needs: &str) -> Option<std::time::Duration> {
    let value = std::env::var(name).ok();
    let stretch = asked_stretch(value.as_deref()).unwrap_or_else(|text| {
        tracing::warn!(
            switch = name,
            value = text,
            "not a number of seconds from 0.5 to 600; no alternation"
        );
        None
    })?;
    if !usable {
        tracing::warn!(
            switch = name,
            needs,
            "what the switch alternates is not on; no alternation"
        );
        return None;
    }
    Some(stretch)
}

/// The alternation of this run ([`turn_of`]), read once, at the first
/// frame.
fn turn() -> Option<(Turn, std::time::Duration)> {
    static TURN: std::sync::OnceLock<Option<(Turn, std::time::Duration)>> =
        std::sync::OnceLock::new();
    *TURN.get_or_init(|| {
        let record = stretch_of(
            "SIMONE_RECORD_ALTERNATE",
            record_on(),
            "SIMONE_RECORD_PRIORITY=above",
        );
        let split = stretch_of(
            "SIMONE_SPLIT_ALTERNATE",
            crate::threadgroups::split_on(),
            "SIMONE_CPU_SPLIT with SIMONE_CPU_RESERVE",
        );
        let asked = [alternate().is_some(), record.is_some(), split.is_some()];
        let turn = turn_of(alternate(), record, split);
        if let Some((turn, stretch)) = turn {
            if turn != Turn::Replay {
                tracing::info!(
                    ?turn,
                    seconds = stretch.as_secs_f64(),
                    "thread switches: what the turn names applies and does not apply in turns \
                     (SIMONE_RECORD_ALTERNATE or SIMONE_SPLIT_ALTERNATE, a measurement tool; it \
                     needs SIMONE_FRAME_TRACE)"
                );
            }
            if asked.iter().filter(|&&asked| asked).count() > 1 {
                tracing::warn!(
                    ?turn,
                    "more than one of SIMONE_REPLAY_ALTERNATE, SIMONE_RECORD_ALTERNATE and \
                     SIMONE_SPLIT_ALTERNATE: one alternates in a run, the one the turn names; the \
                     others always apply"
                );
            }
        }
        turn
    })
}

/// The stretch of the run's alternation that is under way: 0 none (no
/// alternation, or no frame yet), 1 one without what alternates, 2 one with
/// it.
static ARM: AtomicU8 = AtomicU8::new(0);

/// With an alternation ([`turn_of`]): whether what alternates applies now.
/// None without one, and before the first frame.
pub(crate) fn arm() -> Option<bool> {
    match ARM.load(Relaxed) {
        0 => None,
        arm => Some(arm == 2),
    }
}

/// A frame of the title ended (`crate::frametrace`). With an alternation
/// (`SIMONE_REPLAY_ALTERNATE`, `SIMONE_RECORD_ALTERNATE`,
/// `SIMONE_SPLIT_ALTERNATE`): whether what alternates applies from now on,
/// and the threads it reaches take what the new stretch gives them when it
/// changes. None without such a switch.
pub(crate) fn frame() -> Option<bool> {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let (turn, stretch) = turn()?;
    let applied = applies(
        START.get_or_init(std::time::Instant::now).elapsed(),
        stretch,
    );
    let arm = 1 + u8::from(applied);
    if ARM.swap(arm, Relaxed) != arm {
        match turn {
            Turn::Replay => {
                let mut boosted = BOOSTED.lock().unwrap_or_else(|e| e.into_inner());
                if boosted.applied != applied {
                    boosted.applied = applied;
                    boosted.refresh(None);
                }
            }
            Turn::Record => records_apply(applied),
            Turn::Split => crate::threadgroups::seats_apply(applied),
        }
    }
    Some(applied)
}

/// What `SIMONE_RECORD_PRIORITY` asks for: whether the title's record
/// threads get a step (`above`, `1`, `on`), or the text that is no such
/// word. `highest` is refused: a record thread above the title's job
/// threads and beside the layer's audio threads is not a thing to try by a
/// slip of the hand.
fn record_asked(value: Option<&str>) -> Result<bool, String> {
    match asked(value)? {
        None | Some(Level::Normal) => Ok(false),
        Some(Level::Above) => Ok(true),
        Some(Level::Highest) => Err(value.unwrap_or_default().trim().to_owned()),
    }
}

/// Whether the title's record threads get a step (`SIMONE_RECORD_PRIORITY`),
/// read once.
pub(crate) fn record_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let value = std::env::var("SIMONE_RECORD_PRIORITY").ok();
        let on = record_asked(value.as_deref()).unwrap_or_else(|text| {
            tracing::warn!(
                value = text,
                "SIMONE_RECORD_PRIORITY: none of normal and above; the record threads keep their \
                 priority"
            );
            false
        });
        if on {
            tracing::info!(
                "record threads: each runs one step above the priority the title gave it, at \
                 above normal at most (SIMONE_RECORD_PRIORITY=above)"
            );
        }
        on
    })
}

/// One step above the thread priority `base` (the system's numbers), and
/// above normal at most: idle becomes lowest, lowest below normal, below
/// normal normal, normal above normal. What is above normal already, and
/// what is no level (the background mode's begin and end), stays.
fn step_up(base: i32) -> i32 {
    match base {
        -15 => -2,
        -2..=0 => base + 1,
        _ => base,
    }
}

/// What the host is given for a record thread whose priority by the title
/// is `base`: a step more while the step applies (`applied`), else `base`.
fn record_level(base: i32, applied: bool) -> i32 {
    if applied { step_up(base) } else { base }
}

/// A record thread of the title: a handle of ours, its id, and the
/// priority the title gave it.
struct RecordThread {
    thread: usize,
    id: u32,
    base: i32,
}

/// The record threads that are known, and whether the step applies now
/// (`SIMONE_RECORD_ALTERNATE`; always without it).
struct Records {
    threads: Vec<RecordThread>,
    applied: bool,
}

static RECORDS: Mutex<Records> = Mutex::new(Records {
    threads: Vec::new(),
    applied: true,
});

/// The thread that calls is a record thread of the title
/// (`crate::threadgroups::recording`, at its first noted call): with
/// `SIMONE_RECORD_PRIORITY` it takes its step, and it is known for the
/// title's later requests ([`title_priority`]) and for the alternation.
pub(crate) fn record_thread() {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Threading::{GetCurrentThreadId, GetThreadPriority};
    /// `THREAD_PRIORITY_ERROR_RETURN`.
    const NOT_TOLD: i32 = 0x7fff_ffff;
    if !record_on() {
        return;
    }
    let Some(own) = crate::threadgroups::own_handle() else {
        tracing::warn!("record threads: no handle of a record thread; it keeps its priority");
        return;
    };
    // SAFETY: a handle of this thread, and no arguments.
    let (told, id) = unsafe { (GetThreadPriority(own as HANDLE), GetCurrentThreadId()) };
    let base = if told == NOT_TOLD { 0 } else { told };
    let mut records = RECORDS.lock().unwrap_or_else(|e| e.into_inner());
    let level = record_level(base, records.applied);
    if level != base {
        set_native(own, level);
    }
    records.threads.push(RecordThread {
        thread: own,
        id,
        base,
    });
    tracing::info!(
        thread = id,
        base,
        level,
        known = records.threads.len(),
        "record threads: a record thread of the title is known; it runs at this level \
         (SIMONE_RECORD_PRIORITY)"
    );
}

/// The title asks the host for `priority` for its thread `id` (after the
/// title's priority cap): what the host is to be given. For a record thread
/// with `SIMONE_RECORD_PRIORITY`, `priority` is its priority by the title
/// from now on, and the host gets a step more while the step applies.
pub(crate) fn title_priority(id: u32, priority: i32) -> i32 {
    if !record_on() {
        return priority;
    }
    let mut records = RECORDS.lock().unwrap_or_else(|e| e.into_inner());
    let applied = records.applied;
    match records.threads.iter_mut().find(|thread| thread.id == id) {
        Some(thread) => {
            thread.base = priority;
            record_level(priority, applied)
        }
        None => priority,
    }
}

/// A new thread has the id `id`: a record thread that had it has ended.
pub(crate) fn record_gone(id: u32) {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    if !record_on() {
        return;
    }
    let mut records = RECORDS.lock().unwrap_or_else(|e| e.into_inner());
    records.threads.retain(|thread| {
        if thread.id == id {
            // SAFETY: a handle [`record_thread`] made, closed once.
            unsafe { CloseHandle(thread.thread as HANDLE) };
        }
        thread.id != id
    });
}

/// With `SIMONE_RECORD_ALTERNATE` ([`frame`]): the record threads' step
/// applies from now on, or it does not.
fn records_apply(applied: bool) {
    let mut records = RECORDS.lock().unwrap_or_else(|e| e.into_inner());
    if records.applied == applied {
        return;
    }
    records.applied = applied;
    for thread in &records.threads {
        set_native(thread.thread, record_level(thread.base, applied));
    }
}

/// What `SIMONE_JOB_PRIORITY` asks for: whether the title's job threads run
/// at the normal priority, or the text that is no level they can have
/// (`highest` is what `SIMONE_TITLE_PRIORITY_CAP=0` gives them).
fn jobs_asked(value: Option<&str>) -> Result<bool, String> {
    match asked(value)? {
        None | Some(Level::Above) => Ok(false),
        Some(Level::Normal) => Ok(true),
        Some(Level::Highest) => Err(value.unwrap_or_default().trim().to_owned()),
    }
}

/// Whether the title's job threads run at the normal priority
/// (`SIMONE_JOB_PRIORITY`), read once.
pub(crate) fn jobs_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let value = std::env::var("SIMONE_JOB_PRIORITY").ok();
        let on = jobs_asked(value.as_deref()).unwrap_or_else(|text| {
            tracing::warn!(
                value = text,
                "SIMONE_JOB_PRIORITY: none of normal and above; the job threads keep their priority"
            );
            false
        });
        if on {
            tracing::info!(
                "job threads: the threads for which the title asks the highest priority run at \
                 normal, but its audio, submit and record threads (SIMONE_JOB_PRIORITY=normal)"
            );
        }
        on
    })
}

/// What the host is given for a job thread that would have `held` without
/// the switch: normal while the switch applies (`applied`), never more than
/// `held`.
fn job_level(held: i32, applied: bool) -> i32 {
    if applied {
        held.min(native(Level::Normal))
    } else {
        held
    }
}

/// A job thread of the title: its id, and the priority it would have
/// without `SIMONE_JOB_PRIORITY`.
#[derive(Debug, PartialEq, Eq)]
struct JobThread {
    id: u32,
    held: i32,
}

/// The job threads that are known.
struct Jobs {
    threads: Vec<JobThread>,
}

impl Jobs {
    /// The title asks the highest priority for its thread `id`, which would
    /// get `held`: what it gets as a job thread, and whether it is new here.
    fn note(&mut self, id: u32, held: i32) -> (i32, bool) {
        let level = job_level(held, true);
        if let Some(thread) = self.threads.iter_mut().find(|thread| thread.id == id) {
            thread.held = held;
            return (level, false);
        }
        self.threads.push(JobThread { id, held });
        (level, true)
    }

    /// The thread `id` is no job thread (any more): what it had without the
    /// switch, if it was one.
    fn forget(&mut self, id: u32) -> Option<i32> {
        let at = self.threads.iter().position(|thread| thread.id == id)?;
        Some(self.threads.swap_remove(at).held)
    }
}

static JOBS: Mutex<Jobs> = Mutex::new(Jobs {
    threads: Vec::new(),
});

/// The title asks the highest priority for its thread `id`, which is no
/// audio, record or submit thread and would get `held`: what the host is to
/// be given with `SIMONE_JOB_PRIORITY`.
pub(crate) fn job_priority(id: u32, held: i32) -> i32 {
    // (An id the host would not say names no thread to know again.)
    if !jobs_on() || id == 0 {
        return held;
    }
    let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    let (level, new) = jobs.note(id, held);
    if new {
        tracing::info!(
            thread = id,
            held,
            level,
            known = jobs.threads.len(),
            "job threads: a job thread of the title is known; it runs at this level \
             (SIMONE_JOB_PRIORITY)"
        );
    }
    level
}

/// The thread `id` is no job thread (any more): a new thread has its id, it
/// is an audio thread, or the title asked another priority for it.
pub(crate) fn job_gone(id: u32) {
    if jobs_on() {
        JOBS.lock().unwrap_or_else(|e| e.into_inner()).forget(id);
    }
}

/// The calling thread of the title records or submits lists: a frame waits
/// for it, so it is no job thread, and it gets back what it had without
/// `SIMONE_JOB_PRIORITY`.
pub(crate) fn no_job() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId};
    if !jobs_on() {
        return;
    }
    // SAFETY: no arguments; this thread's own pseudo handle.
    let (id, own) = unsafe { (GetCurrentThreadId(), GetCurrentThread() as usize) };
    let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(held) = jobs.forget(id) {
        set_native(own, held);
        tracing::info!(
            thread = id,
            held,
            "job threads: a thread of the title records or submits lists, so it is no job \
             thread; it has its priority back (SIMONE_JOB_PRIORITY)"
        );
    }
}

/// The thread of `handle` runs at `priority` (the system's number) from now
/// on.
fn set_native(handle: usize, priority: i32) {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Threading::SetThreadPriority;
    // SAFETY: a handle of a thread of this process that is open.
    if unsafe { SetThreadPriority(handle as HANDLE, priority) } == 0 {
        tracing::warn!(
            error = %std::io::Error::last_os_error(),
            priority,
            "record and job threads: the thread priority could not be set"
        );
    }
}

/// The thread that calls is a replay pool thread: it takes the pool's
/// priority, and it is known for [`frame_waits`].
pub(crate) fn replay_thread() {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread};
    let level = replay();
    if level != Level::Normal {
        // SAFETY: this thread's own pseudo handle.
        set(unsafe { GetCurrentThread() } as usize, level);
    }
    if boost().is_none() && alternate().is_none() {
        return;
    }
    let mut own: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo handles of this process and this thread, and a
    // valid place for the new handle.
    let made = unsafe {
        let process = GetCurrentProcess();
        DuplicateHandle(
            process,
            GetCurrentThread(),
            process,
            &mut own,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if made == 0 || own.is_null() {
        tracing::warn!("replay pool: no handle of a pool thread; it is not boosted");
        return;
    }
    let mut boosted = BOOSTED.lock().unwrap_or_else(|e| e.into_inner());
    let at = boosted.slots.len();
    boosted.slots.push(Slot {
        thread: own as usize,
        job: 0,
        level,
    });
    SLOT.set(Some(at));
    // What the pool has now (a frame may wait, a stretch without the
    // switches may run): this thread too.
    boosted.refresh(Some(at));
}

/// A thread of the title waits for the jobs of list `list` that pool
/// threads run, until what this returns goes: the pool threads that the
/// boost reaches ([`Scope`]) have the boost priority for that time
/// (`SIMONE_REPLAY_BOOST`). Nothing without the switch.
pub(crate) fn frame_waits(list: usize) -> Waited {
    if boost().is_none() {
        return Waited(None);
    }
    let mut boosted = BOOSTED.lock().unwrap_or_else(|e| e.into_inner());
    boosted.waited.push(list);
    boosted.refresh(None);
    Waited(Some(list))
}

/// A wait for the pool ([`frame_waits`]).
#[must_use]
pub(crate) struct Waited(Option<usize>);

impl Drop for Waited {
    fn drop(&mut self) {
        let Some(list) = self.0 else {
            return;
        };
        let mut boosted = BOOSTED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = boosted.waited.iter().position(|&l| l == list) {
            boosted.waited.swap_remove(at);
        }
        boosted.refresh(None);
    }
}

/// The pool thread that calls makes a job of list `list`, until what this
/// returns goes. Only a boost with [`Scope::List`] needs to know it;
/// nothing otherwise, and nothing on a thread that is not a pool thread (a
/// waiter that makes a job itself).
pub(crate) fn job(list: usize) -> JobMark {
    if boost().is_none() || scope() != Scope::List {
        return JobMark(None);
    }
    let Some(at) = SLOT.get() else {
        return JobMark(None);
    };
    let mut boosted = BOOSTED.lock().unwrap_or_else(|e| e.into_inner());
    boosted.slots[at].job = list;
    boosted.refresh(Some(at));
    JobMark(Some(at))
}

/// A job that a pool thread makes ([`job`]).
#[must_use]
pub(crate) struct JobMark(Option<usize>);

impl Drop for JobMark {
    fn drop(&mut self) {
        let Some(at) = self.0 else {
            return;
        };
        let mut boosted = BOOSTED.lock().unwrap_or_else(|e| e.into_inner());
        boosted.slots[at].job = 0;
        boosted.refresh(Some(at));
    }
}

/// The thread of `handle` runs at `level` from now on.
fn set(handle: usize, level: Level) {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Threading::SetThreadPriority;
    // SAFETY: a handle of a thread of this process (its own pseudo handle,
    // or one [`replay_thread`] made, which is never closed).
    if unsafe { SetThreadPriority(handle as HANDLE, native(level)) } == 0 {
        tracing::warn!(
            error = %std::io::Error::last_os_error(),
            ?level,
            "replay pool: the thread priority could not be set"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scope_switch_names_a_scope_or_nothing_or_is_refused() {
        for none in [None, Some(""), Some("  ")] {
            assert_eq!(asked_scope(none), Ok(None), "{none:?}");
        }
        assert_eq!(asked_scope(Some("pool")), Ok(Some(Scope::Pool)));
        assert_eq!(asked_scope(Some(" List ")), Ok(Some(Scope::List)));
        assert_eq!(asked_scope(Some("all")), Err("all".to_owned()));
    }

    #[test]
    fn a_boost_reaches_the_pool_or_the_threads_of_the_awaited_list() {
        let (boost, own) = (Some(Level::Highest), Level::Normal);
        let level = |scope, applied, waited: &[usize], job| {
            level_for(boost, own, scope, applied, waited, job)
        };
        // Nobody waits: the pool's own priority.
        assert_eq!(level(Scope::Pool, true, &[], 7), Level::Normal);
        assert_eq!(level(Scope::List, true, &[], 7), Level::Normal);
        // A thread waits for list 7. The pool scope reaches every thread,
        // the list scope only the thread with a job of list 7.
        assert_eq!(level(Scope::Pool, true, &[7], 0), Level::Highest);
        assert_eq!(level(Scope::Pool, true, &[7], 9), Level::Highest);
        assert_eq!(level(Scope::List, true, &[7], 7), Level::Highest);
        assert_eq!(level(Scope::List, true, &[7], 9), Level::Normal);
        assert_eq!(level(Scope::List, true, &[7], 0), Level::Normal);
        assert_eq!(level(Scope::List, true, &[3, 9], 9), Level::Highest);
        // A stretch in which the switches do not apply: no boost.
        assert_eq!(level(Scope::Pool, false, &[7], 7), Level::Normal);
        assert_eq!(level(Scope::List, false, &[7], 7), Level::Normal);
        // No boost asked: the pool's own priority.
        assert_eq!(
            level_for(None, Level::Above, Scope::Pool, true, &[7], 7),
            Level::Above
        );
    }

    #[test]
    fn the_alternate_switch_names_a_stretch_or_nothing_or_is_refused() {
        use std::time::Duration;
        for none in [None, Some(""), Some("  "), Some("0"), Some("off")] {
            assert_eq!(asked_stretch(none), Ok(None), "{none:?}");
        }
        assert_eq!(asked_stretch(Some("3")), Ok(Some(Duration::from_secs(3))));
        assert_eq!(
            asked_stretch(Some(" 2.5 ")),
            Ok(Some(Duration::from_millis(2500)))
        );
        for bad in ["0.1", "601", "-3", "fast", "NaN"] {
            assert_eq!(asked_stretch(Some(bad)), Err(bad.to_owned()), "{bad}");
        }
    }

    #[test]
    fn the_switches_apply_in_the_first_stretch_and_then_in_each_second_one() {
        use std::time::Duration;
        let stretch = Duration::from_secs(3);
        let at = |ms| applies(Duration::from_millis(ms), stretch);
        assert!(at(0) && at(2_999));
        assert!(!at(3_000) && !at(5_999));
        assert!(at(6_000) && at(8_000));
        assert!(!at(9_500));
    }

    #[test]
    fn a_priority_switch_names_a_level_or_nothing_or_is_refused() {
        assert_eq!(asked(None), Ok(None));
        assert_eq!(asked(Some("  ")), Ok(None));
        for normal in ["normal", "Normal", "0", "off"] {
            assert_eq!(asked(Some(normal)), Ok(Some(Level::Normal)), "{normal}");
        }
        for above in ["above", " ABOVE ", "1", "on"] {
            assert_eq!(asked(Some(above)), Ok(Some(Level::Above)), "{above}");
        }
        for highest in ["highest", "2"] {
            assert_eq!(asked(Some(highest)), Ok(Some(Level::Highest)), "{highest}");
        }
        assert_eq!(asked(Some("realtime")), Err("realtime".to_owned()));
    }

    #[test]
    fn a_boost_is_a_level_above_the_pool_s_own_or_nothing() {
        assert_eq!(boost_for(None, Level::Normal), None);
        assert_eq!(boost_for(Some(Level::Normal), Level::Normal), None);
        assert_eq!(
            boost_for(Some(Level::Above), Level::Normal),
            Some(Level::Above)
        );
        assert_eq!(
            boost_for(Some(Level::Highest), Level::Normal),
            Some(Level::Highest)
        );
        assert_eq!(
            boost_for(Some(Level::Highest), Level::Above),
            Some(Level::Highest)
        );
        // Not above the pool's own priority: no boost.
        assert_eq!(boost_for(Some(Level::Above), Level::Above), None);
        assert_eq!(boost_for(Some(Level::Above), Level::Highest), None);
    }

    #[test]
    fn the_levels_rise_in_the_system_s_numbers() {
        assert!(native(Level::Normal) < native(Level::Above));
        assert!(native(Level::Above) < native(Level::Highest));
    }

    #[test]
    fn the_record_switch_is_off_or_a_step_and_never_highest() {
        for off in [None, Some(""), Some("normal"), Some("0"), Some(" off ")] {
            assert_eq!(record_asked(off), Ok(false), "{off:?}");
        }
        for on in ["above", " Above ", "1", "on"] {
            assert_eq!(record_asked(Some(on)), Ok(true), "{on}");
        }
        assert_eq!(record_asked(Some(" highest ")), Err("highest".to_owned()));
        assert_eq!(record_asked(Some("2")), Err("2".to_owned()));
        assert_eq!(record_asked(Some("realtime")), Err("realtime".to_owned()));
    }

    #[test]
    fn a_record_thread_s_step_is_one_level_and_ends_at_above_normal() {
        use windows_sys::Win32::System::Threading::{
            THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_HIGHEST,
            THREAD_PRIORITY_IDLE, THREAD_PRIORITY_LOWEST, THREAD_PRIORITY_NORMAL,
            THREAD_PRIORITY_TIME_CRITICAL,
        };
        assert_eq!(step_up(THREAD_PRIORITY_IDLE), THREAD_PRIORITY_LOWEST);
        assert_eq!(
            step_up(THREAD_PRIORITY_LOWEST),
            THREAD_PRIORITY_BELOW_NORMAL
        );
        assert_eq!(
            step_up(THREAD_PRIORITY_BELOW_NORMAL),
            THREAD_PRIORITY_NORMAL
        );
        // What a record thread has: normal. The step is the title's job
        // threads' level with the cap, and the replay pool's.
        assert_eq!(
            step_up(THREAD_PRIORITY_NORMAL),
            THREAD_PRIORITY_ABOVE_NORMAL
        );
        assert_eq!(step_up(THREAD_PRIORITY_NORMAL), native(Level::Above));
        // Above normal and more stay: never beside the audio threads.
        for stays in [
            THREAD_PRIORITY_ABOVE_NORMAL,
            THREAD_PRIORITY_HIGHEST,
            THREAD_PRIORITY_TIME_CRITICAL,
            0x10000,
            0x20000,
        ] {
            assert_eq!(step_up(stays), stays, "{stays}");
        }
        // A stretch without the step: what the title gave.
        assert_eq!(record_level(THREAD_PRIORITY_NORMAL, true), 1);
        assert_eq!(record_level(THREAD_PRIORITY_NORMAL, false), 0);
        assert_eq!(record_level(THREAD_PRIORITY_HIGHEST, true), 2);
    }

    #[test]
    fn the_job_switch_is_off_or_normal_and_never_highest() {
        for off in [None, Some(""), Some("above"), Some("1"), Some(" on ")] {
            assert_eq!(jobs_asked(off), Ok(false), "{off:?}");
        }
        for on in ["normal", " Normal ", "0", "off"] {
            assert_eq!(jobs_asked(Some(on)), Ok(true), "{on}");
        }
        assert_eq!(jobs_asked(Some(" highest ")), Err("highest".to_owned()));
        assert_eq!(jobs_asked(Some("idle")), Err("idle".to_owned()));
    }

    #[test]
    fn a_job_thread_runs_at_normal_and_never_above_what_it_had() {
        // Above normal (with the title's priority cap), and highest (without).
        assert_eq!(job_level(1, true), 0);
        assert_eq!(job_level(2, true), 0);
        // Never raised, and as before where the switch does not apply.
        assert_eq!(job_level(-1, true), -1);
        assert_eq!(job_level(1, false), 1);
        // The replay pool stays above it.
        assert!(job_level(2, true) < native(REPLAY_DEFAULT));
    }

    #[test]
    fn a_job_thread_is_known_once_and_gets_back_what_it_had() {
        let mut jobs = Jobs {
            threads: Vec::new(),
        };
        assert_eq!(jobs.note(7, 1), (0, true));
        assert_eq!(jobs.note(9, 1), (0, true));
        // A second request for a known thread: the later one counts.
        assert_eq!(jobs.note(7, 2), (0, false));
        assert_eq!(jobs.threads.len(), 2);
        // Thread 7 submits lists: no job thread any more, once.
        assert_eq!(jobs.forget(7), Some(2));
        assert_eq!(jobs.forget(7), None);
        assert_eq!(jobs.threads, [JobThread { id: 9, held: 1 }]);
    }

    #[test]
    fn one_alternation_runs_in_a_run() {
        use std::time::Duration;
        let (a, b, c) = (
            Some(Duration::from_secs(1)),
            Some(Duration::from_secs(2)),
            Some(Duration::from_secs(3)),
        );
        assert_eq!(turn_of(None, None, None), None);
        assert_eq!(
            turn_of(a, None, None),
            Some((Turn::Replay, Duration::from_secs(1)))
        );
        assert_eq!(
            turn_of(None, b, None),
            Some((Turn::Record, Duration::from_secs(2)))
        );
        assert_eq!(
            turn_of(None, None, c),
            Some((Turn::Split, Duration::from_secs(3)))
        );
        // More than one asked for: the replay pool's, else the record threads'.
        assert_eq!(
            turn_of(a, b, c),
            Some((Turn::Replay, Duration::from_secs(1)))
        );
        assert_eq!(
            turn_of(None, b, c),
            Some((Turn::Record, Duration::from_secs(2)))
        );
    }
}
