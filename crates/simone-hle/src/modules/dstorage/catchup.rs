//! Catching up on late requests: who runs a storage request, and in which
//! order, while requests wait longer than they should. Nothing here reads
//! less, later or smaller.
//!
//! - `SIMONE_DSTORAGE_ORDER=urgent` (the default): among the queues of a
//!   class, the one whose next status entry needs the fewest bytes more goes
//!   first, and every [`OLDEST_EVERY`]th start takes the oldest request. The
//!   title gives every queue of its the same class, so the classes' weights
//!   order nothing: a few levels of a street's texture took turns with the
//!   thousands of requests of a batch read ahead. `fifo` is the order of
//!   before: the queues of a class take turns by the bytes they started.
//! - `SIMONE_DSTORAGE_HELPERS=<0..16>` ([`DEFAULT_HELPERS`] unset): that
//!   many more workers, which take a request only while more wait than the
//!   others can take soon or one is late ([`needs_help`]), and sleep
//!   otherwise. `0` starts none, as before. Under the world limit
//!   ([`super::world`]) they come only for a request that is late by the
//!   world's measure.
//!
//! A thread that gets no processor cannot call for help: the call is made by
//! whoever comes by, the title's thread at its Submit and at its polls of a
//! status entry ([`call_for_help`]), and the workers that do run.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// A request not taken by a worker this long after its Submit is late.
pub(super) const LATE: Duration = Duration::from_millis(8);
/// Requests waiting for each worker from which the helpers take some too.
const DEEP: usize = 4;
/// Helpers at most.
const MOST_HELPERS: usize = 16;
/// Helpers with `SIMONE_DSTORAGE_HELPERS` unset: half the four workers of a
/// small PC, the smallest count of workers. They sleep while the workers
/// keep up.
pub(super) const DEFAULT_HELPERS: usize = 2;
/// One start in this many takes the oldest request
/// (`SIMONE_DSTORAGE_ORDER=urgent`), so that no batch waits for good behind
/// smaller ones.
pub(super) const OLDEST_EVERY: u64 = 4;

/// What is asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Policy {
    pub(super) urgent: bool,
    pub(super) helpers: usize,
}

/// `SIMONE_DSTORAGE_HELPERS`' count: [`DEFAULT_HELPERS`] unset or empty,
/// none for an off word or what is not a number, else the number, at most
/// [`MOST_HELPERS`].
fn helpers_for(value: Option<&str>) -> usize {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return DEFAULT_HELPERS;
    };
    if ["off", "false", "no"]
        .iter()
        .any(|w| value.eq_ignore_ascii_case(w))
    {
        return 0;
    }
    match value.parse::<usize>() {
        Ok(n) => n.min(MOST_HELPERS),
        Err(_) => {
            tracing::warn!(%value, "dstorage: SIMONE_DSTORAGE_HELPERS must be between 0 and 16; no helpers");
            0
        }
    }
}

/// `SIMONE_DSTORAGE_ORDER`: whether the order is `urgent` (also unset and
/// empty) and not `fifo`; the text if it is neither.
fn urgent_for(value: Option<&str>) -> Result<bool, String> {
    let Some(text) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(true);
    };
    match text.to_ascii_lowercase().as_str() {
        "urgent" | "1" | "on" => Ok(true),
        "fifo" | "0" | "off" => Ok(false),
        _ => Err(text.to_owned()),
    }
}

/// The policy, read once and said.
pub(super) fn policy() -> Policy {
    static POLICY: OnceLock<Policy> = OnceLock::new();
    *POLICY.get_or_init(|| {
        let order = std::env::var("SIMONE_DSTORAGE_ORDER").ok();
        let urgent = urgent_for(order.as_deref()).unwrap_or_else(|text| {
            tracing::warn!(value = text, "dstorage: SIMONE_DSTORAGE_ORDER is urgent or fifo; urgent is used");
            true
        });
        let policy = Policy {
            urgent,
            helpers: helpers_for(std::env::var("SIMONE_DSTORAGE_HELPERS").ok().as_deref()),
        };
        tracing::info!(
            order = if policy.urgent { "urgent" } else { "fifo" },
            helpers = policy.helpers,
            "dstorage: order and helpers (SIMONE_DSTORAGE_ORDER=urgent|fifo, SIMONE_DSTORAGE_HELPERS=<0..16>)"
        );
        policy
    })
}

/// Whether the helpers take requests now: `waiting` for a worker, the oldest
/// of them for `age`, with `workers` that always take. Under the world limit
/// (`world`: [`super::world::limited`]) the count says nothing, as few
/// workers take by design: only a request [`super::world::LATE`] does.
pub(super) fn needs_help(
    waiting: usize,
    age: Option<Duration>,
    workers: usize,
    world: bool,
) -> bool {
    if world {
        return age.is_some_and(|age| age >= super::world::LATE);
    }
    waiting >= workers.max(1) * DEEP || age.is_some_and(|age| age >= LATE)
}

/// Since when the oldest waiting request was submitted, in [`clock`]'s
/// microseconds (0: none waits). Written under the scheduler's lock.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// `at` as microseconds of a clock of this module's own, never 0.
fn clock(at: Instant) -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    1 + at
        .saturating_duration_since(*START.get_or_init(Instant::now))
        .as_micros() as u64
}

/// The oldest waiting request's Submit, under the scheduler's lock.
pub(super) fn waits(oldest: Option<Instant>) {
    WAITING.store(oldest.map_or(0, clock), Ordering::Relaxed);
}

/// Whether a request that waited since `since` ([`clock`]; 0: none) is late
/// at `now`: it waited `after` or longer.
fn late(since: u64, now: u64, after: Duration) -> bool {
    since != 0 && now.saturating_sub(since) >= after.as_micros() as u64
}

/// Whether a waiting request is late and there are helpers to call for it
/// ([`waits`]): asked at the title's polls, where every worker may be busy.
/// No lock is taken.
pub(super) fn call_for_help() -> bool {
    if policy().helpers == 0 {
        return false;
    }
    let since = WAITING.load(Ordering::Relaxed);
    since != 0
        && late(
            since,
            clock(Instant::now()),
            if super::world::limited() {
                super::world::LATE
            } else {
                LATE
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn helpers_are_a_number_within_bounds_and_needed_when_requests_pile_up_or_wait() {
        assert_eq!(
            [
                None,
                Some(""),
                Some("no"),
                Some("Off"),
                Some("0"),
                Some(" 4 "),
                Some("99"),
                Some("x")
            ]
            .map(helpers_for),
            [DEFAULT_HELPERS, DEFAULT_HELPERS, 0, 0, 0, 4, 16, 0]
        );
        assert!(!needs_help(15, Some(MS(7)), 4, false));
        assert!(needs_help(16, Some(MS(0)), 4, false));
        assert!(needs_help(1, Some(MS(8)), 4, false));
        assert!(!needs_help(0, None, 4, false));
    }

    #[test]
    fn under_the_world_limit_only_a_request_a_quarter_second_late_brings_the_helpers() {
        assert!(!needs_help(5_000, Some(MS(249)), 6, true));
        assert!(needs_help(1, Some(MS(250)), 6, true));
        assert!(!needs_help(5_000, None, 6, true));
    }

    #[test]
    fn the_order_is_urgent_unless_fifo_is_asked() {
        assert_eq!(urgent_for(None), Ok(true));
        assert_eq!(urgent_for(Some(" ")), Ok(true));
        assert_eq!(urgent_for(Some("Urgent")), Ok(true));
        assert_eq!(urgent_for(Some(" FIFO ")), Ok(false));
        assert_eq!(urgent_for(Some("0")), Ok(false));
        assert_eq!(urgent_for(Some("lifo")), Err("lifo".to_owned()));
    }

    #[test]
    fn a_waiting_request_is_late_after_eight_ms() {
        assert!(!late(0, 1_000_000, LATE));
        assert!(!late(1, 8_000, LATE));
        assert!(late(1, 8_001, LATE));
        assert!(!late(1, 250_000, super::super::world::LATE));
        assert!(late(1, 250_001, super::super::world::LATE));
        // A clock that reads before the stamp (two threads) is not late.
        assert!(!late(500, 100, LATE));
    }
}
