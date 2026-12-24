//! The world limit: while the title runs its world, the workers run only a
//! few requests at a time, and the processors stay with the frame and the
//! sound. On a pause menu, the map or a front-end screen and before the
//! world (a load) every worker runs, as without the limit. Nothing is read
//! less or smaller, only fewer at a time.
//!
//! `SIMONE_DSTORAGE_WORLD_JOBS=<count>`: the most requests the workers run
//! at a time in the world. `0`: no limit. Unset: a third of the usable
//! processors, at least 2, for a process with [`super::SMALL_PROCESSORS`] or
//! fewer, and no limit with more. A count of the workers started or more is
//! no limit. A build whose state cannot be read is never held.
//!
//! With [`super::catchup`]: the urgent order starts the small batches first,
//! so the limit holds back what was read ahead and not what the title waits
//! for; and in the world the helpers come only for a request that waited
//! [`LATE`], not for every burst (a burst is deeper than the few workers by
//! design), so that the limit holds in a burst and gives way to a backlog.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// A request not taken this long after its Submit brings the helpers in the
/// world too: five frames at 20 a second, where a texture is late on screen.
pub(super) const LATE: Duration = Duration::from_millis(250);
/// The title's state is read at most this often.
const PROBE_EVERY_MS: u64 = 100;
/// The most that can be asked for (as of the workers).
const MOST_JOBS: usize = 64;

/// What `SIMONE_DSTORAGE_WORLD_JOBS` asks for: nothing (unset or empty), a
/// count (0 and the off words: no limit), or the text that is neither.
fn asked(value: Option<&str>) -> Result<Option<usize>, String> {
    let Some(text) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    if ["off", "false", "no"]
        .iter()
        .any(|w| text.eq_ignore_ascii_case(w))
    {
        return Ok(Some(0));
    }
    text.parse::<usize>()
        .map(|n| Some(n.min(MOST_JOBS)))
        .map_err(|_| text.to_owned())
}

/// The most requests `workers` run at a time in the world, for `processors`
/// the process may run on; 0: no limit.
fn jobs_for(asked: Option<usize>, processors: usize, workers: usize) -> usize {
    let small = processors <= super::SMALL_PROCESSORS;
    let jobs = asked.unwrap_or(if small { (processors / 3).max(2) } else { 0 });
    if jobs >= workers { 0 } else { jobs }
}

/// [`jobs_for`], as the scheduler started.
static JOBS: AtomicUsize = AtomicUsize::new(0);

/// Reads the switch for the `workers` started, and says the limit: once, as
/// the scheduler starts.
pub(super) fn start(processors: usize, workers: usize) {
    let value = std::env::var("SIMONE_DSTORAGE_WORLD_JOBS").ok();
    let asked = asked(value.as_deref()).unwrap_or_else(|text| {
        tracing::warn!(
            value = text,
            "dstorage: SIMONE_DSTORAGE_WORLD_JOBS is a count from 0 to 64; the default is used"
        );
        None
    });
    let jobs = jobs_for(asked, processors, workers);
    JOBS.store(jobs, Relaxed);
    if jobs == 0 {
        tracing::info!(
            workers,
            processors,
            "dstorage: no world limit: every worker runs at all times (SIMONE_DSTORAGE_WORLD_JOBS=<count>)"
        );
    } else {
        tracing::info!(
            jobs,
            workers,
            processors,
            "dstorage: world limit: the workers run at most `jobs` requests at a time while the world runs, and all \
             of them in a pause or a load (SIMONE_DSTORAGE_WORLD_JOBS=<count>, 0: no limit)"
        );
    }
}

/// The limit; 0: none.
pub(super) fn jobs() -> usize {
    JOBS.load(Relaxed)
}

/// Whether the title's state is read again: never read (`probed` 0), or
/// [`PROBE_EVERY_MS`] ago or longer.
fn stale(probed: u64, now: u64) -> bool {
    probed == 0 || now.saturating_sub(probed) >= PROBE_EVERY_MS
}

/// Whether the title runs its world now (a player in it, no pause menu, map
/// or front-end screen), as read at most [`PROBE_EVERY_MS`] ago. Never for
/// a build whose state cannot be read.
fn in_world() -> bool {
    static START: OnceLock<Instant> = OnceLock::new();
    static PROBED: AtomicU64 = AtomicU64::new(0);
    static WORLD: AtomicBool = AtomicBool::new(false);
    let now = 1 + START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    if stale(PROBED.load(Relaxed), now) {
        PROBED.store(now, Relaxed);
        // The same probe as the adaptive stream budget of `simone_gpu::pager`.
        let world = crate::mousehook::world_runs();
        if WORLD.swap(world, Relaxed) != world && jobs() != 0 {
            tracing::debug!(world, "dstorage: world limit: the title's state changed");
        }
    }
    WORLD.load(Relaxed)
}

/// Whether the limit applies now: there is one, and the world runs.
pub(super) fn limited() -> bool {
    jobs() != 0 && in_world()
}

/// Whether a worker that would start a request waits: `busy` workers run
/// one, of `jobs` at most (0: no limit) while the `world` runs.
fn holds(busy: usize, jobs: usize, world: bool) -> bool {
    jobs != 0 && world && busy >= jobs
}

/// [`holds`], now.
pub(super) fn held(busy: usize) -> bool {
    let jobs = jobs();
    jobs != 0 && busy >= jobs && holds(busy, jobs, in_world())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limit_is_as_asked_or_a_third_of_a_small_processor_and_none_at_the_workers_count() {
        assert_eq!(asked(None), Ok(None));
        assert_eq!(asked(Some(" ")), Ok(None));
        assert_eq!(asked(Some("0")), Ok(Some(0)));
        assert_eq!(asked(Some("Off")), Ok(Some(0)));
        assert_eq!(asked(Some(" 3 ")), Ok(Some(3)));
        assert_eq!(asked(Some("999")), Ok(Some(64)));
        assert_eq!(asked(Some("few")), Err("few".to_owned()));
        // Ten usable processors and six workers: three.
        assert_eq!(jobs_for(None, 10, 6), 3);
        // Twelve and six: four. Four and four: two.
        assert_eq!(jobs_for(None, 12, 6), 4);
        assert_eq!(jobs_for(None, 4, 4), 2);
        // A large processor has none unless asked.
        assert_eq!(jobs_for(None, 16, 12), 0);
        assert_eq!(jobs_for(Some(5), 16, 12), 5);
        // Off, and what holds no worker back.
        assert_eq!(jobs_for(Some(0), 10, 6), 0);
        assert_eq!(jobs_for(Some(6), 10, 6), 0);
        assert_eq!(jobs_for(None, 6, 2), 0);
    }

    #[test]
    fn a_worker_is_held_only_in_the_world_with_the_limit_s_count_busy() {
        assert!(holds(3, 3, true));
        assert!(holds(5, 3, true));
        assert!(!holds(2, 3, true));
        assert!(!holds(3, 3, false));
        assert!(!holds(9, 0, true));
    }

    #[test]
    fn the_title_s_state_is_read_first_and_then_ten_times_a_second() {
        assert!(stale(0, 1));
        assert!(!stale(1, 100));
        assert!(stale(1, 101));
        assert!(!stale(500, 100));
    }

    #[test]
    fn a_build_whose_state_cannot_be_read_is_never_held() {
        // No title image in a test: the state is unknown.
        assert!(!in_world());
        assert!(!held(usize::MAX));
    }
}
