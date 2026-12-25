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

use std::sync::Mutex;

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

/// A frame of the title ended (`crate::frametrace`). With
/// `SIMONE_REPLAY_ALTERNATE`: whether the priority switches apply from now
/// on, and the pool threads take the priority of the new stretch when it
/// changes. None without the switch.
pub(crate) fn frame() -> Option<bool> {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let stretch = alternate()?;
    let applied = applies(
        START.get_or_init(std::time::Instant::now).elapsed(),
        stretch,
    );
    let mut boosted = BOOSTED.lock().unwrap_or_else(|e| e.into_inner());
    if boosted.applied != applied {
        boosted.applied = applied;
        boosted.refresh(None);
    }
    Some(applied)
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
}
