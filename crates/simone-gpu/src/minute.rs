//! Sums over a minute, for the INFO lines that every build writes
//! (`crate::pager`, `crate::cardmem`, `crate::mips`): a release build's log
//! stops at INFO, and the per-frame lines of those modules are DEBUG.
//!
//! The counts are relaxed atomics: whoever counts takes no lock and waits
//! for nobody, and a line that reads them while a count is under way is off
//! by that count, which the next line has. A line is due once every
//! [`EVERY_MS`] by the caller's clock ([`Gate`]); the caller is the report
//! that runs once a second on the presenting thread.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// How often a minute line is written, in milliseconds.
pub(crate) const EVERY_MS: u64 = 60_000;

/// `N` sums since the last [`Sums::take`].
pub(crate) struct Sums<const N: usize>([AtomicU64; N]);

impl<const N: usize> Sums<N> {
    pub(crate) const fn new() -> Self {
        Sums([const { AtomicU64::new(0) }; N])
    }

    /// Adds `n` to sum `i`.
    #[inline]
    pub(crate) fn add(&self, i: usize, n: u64) {
        self.0[i].fetch_add(n, Relaxed);
    }

    /// Keeps the larger of sum `i` and `n` (a sum that holds a most, not a
    /// total).
    #[inline]
    pub(crate) fn most(&self, i: usize, n: u64) {
        self.0[i].fetch_max(n, Relaxed);
    }

    /// The sums, which start again from 0.
    pub(crate) fn take(&self) -> [u64; N] {
        std::array::from_fn(|i| self.0[i].swap(0, Relaxed))
    }
}

/// When a minute line was last written.
pub(crate) struct Gate {
    /// The clock at the last line (at the first ask, before any line); 0:
    /// never asked.
    last: AtomicU64,
}

impl Gate {
    pub(crate) const fn new() -> Self {
        Gate {
            last: AtomicU64::new(0),
        }
    }

    /// Whether a line is due at `now_ms` (a clock that only rises): the
    /// milliseconds it covers. The first ask starts the first minute and
    /// writes nothing. Of two threads that ask at once, one gets the line.
    pub(crate) fn due(&self, now_ms: u64) -> Option<u64> {
        // (0 says "never asked", so the clock's own 0 is taken as 1.)
        let now = now_ms.max(1);
        let last = self.last.load(Relaxed);
        if last == 0 {
            let _ = self.last.compare_exchange(0, now, Relaxed, Relaxed);
            return None;
        }
        if now < last + EVERY_MS
            || self
                .last
                .compare_exchange(last, now, Relaxed, Relaxed)
                .is_err()
        {
            return None;
        }
        Some(now - last)
    }
}

/// `bytes` in whole MiB, for a line.
pub(crate) fn mb(bytes: u64) -> u64 {
    bytes >> 20
}

/// `n` over `ms` milliseconds as a rate a second.
pub(crate) fn a_second(n: u64, ms: u64) -> f64 {
    n as f64 * 1000.0 / ms.max(1) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_add_take_and_start_again() {
        let s: Sums<3> = Sums::new();
        s.add(0, 5);
        s.add(0, 7);
        s.add(2, 1);
        assert_eq!(s.take(), [12, 0, 1]);
        // Taken: every sum is 0 again.
        assert_eq!(s.take(), [0, 0, 0]);
        s.add(1, 9);
        assert_eq!(s.take(), [0, 9, 0]);
    }

    #[test]
    fn a_most_keeps_the_larger_and_starts_again() {
        let s: Sums<2> = Sums::new();
        s.most(1, 40);
        s.most(1, 15);
        s.most(1, 41);
        assert_eq!(s.take(), [0, 41]);
        s.most(1, 3);
        assert_eq!(s.take(), [0, 3]);
    }

    #[test]
    fn the_gate_opens_once_a_minute_and_says_what_it_covers() {
        let g = Gate::new();
        // The first ask starts the minute; nothing is written.
        assert_eq!(g.due(1_000), None);
        assert_eq!(g.due(30_000), None);
        assert_eq!(g.due(60_999), None);
        assert_eq!(g.due(61_000), Some(60_000));
        // The next minute counts from that line.
        assert_eq!(g.due(61_001), None);
        assert_eq!(g.due(120_999), None);
        // A late ask covers the longer time.
        assert_eq!(g.due(131_000), Some(70_000));
    }

    #[test]
    fn a_clock_that_starts_at_zero_still_starts_the_gate() {
        let g = Gate::new();
        assert_eq!(g.due(0), None);
        assert_eq!(g.due(59_999), None);
        assert_eq!(g.due(60_001), Some(60_000));
    }

    #[test]
    fn rates_and_megabytes() {
        assert_eq!(mb((5 << 20) + 17), 5);
        assert_eq!(a_second(120, 60_000), 2.0);
        // No time covered does not divide by zero.
        assert_eq!(a_second(3, 0), 3000.0);
    }
}
