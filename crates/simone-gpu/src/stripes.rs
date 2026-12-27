//! Counters that many threads add to at once, each thread on a line of
//! memory of its own.
//!
//! A count of draws, dispatches or table entries is one `AtomicU64` that
//! every thread that replays the title's lists adds to, tens of thousands
//! of times a frame. Each add writes the counter's line of memory, so the
//! threads pass that line among themselves at every add. A [`Striped`]
//! counter is [`STRIPES`] counters, each on its own line: a thread adds to
//! the one it was given at its first add, and a read sums them. The sum is
//! the count: an add is in exactly one stripe.
//!
//! `SIMONE_STRIPED_COUNTS=0` gives the old path back: every thread adds to
//! the first stripe, the one shared counter.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

/// The stripes of a counter: more than the threads that add at a rate that
/// matters (the replay pool, the title's recording threads).
pub(crate) const STRIPES: usize = 32;

/// One stripe, alone on its line of memory.
#[repr(align(64))]
struct Stripe(AtomicU64);

/// A counter in [`STRIPES`] parts ([module](self)).
pub(crate) struct Striped {
    stripes: [Stripe; STRIPES],
}

thread_local! {
    /// The calling thread's stripe (`usize::MAX`: not given one yet).
    static MINE: Cell<usize> = const { Cell::new(usize::MAX) };
}

/// The stripe the next thread gets.
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// The stripe the `n`th thread to add gets: its own in turn when the
/// counters are `striped`, else the first, which all threads then share.
fn stripe_of(n: usize, striped: bool) -> usize {
    if striped { n % STRIPES } else { 0 }
}

/// The calling thread's stripe, given at its first add.
#[inline]
fn mine() -> usize {
    MINE.with(|mine| {
        let at = mine.get();
        if at != usize::MAX {
            return at;
        }
        let at = stripe_of(NEXT.fetch_add(1, Relaxed), crate::perf_flags::striped_counts());
        mine.set(at);
        at
    })
}

impl Striped {
    pub(crate) const fn new() -> Self {
        Self { stripes: [const { Stripe(AtomicU64::new(0)) }; STRIPES] }
    }

    /// Adds `n`, in the calling thread's stripe.
    #[inline]
    pub(crate) fn add(&self, n: u64) {
        // (A turn of the old path, `crate::cutab`: the one shared stripe.)
        let stripe = if crate::cutab::old(crate::cutab::Cut::StripedCounts) { 0 } else { mine() };
        self.add_at(stripe, n);
    }

    #[inline]
    fn add_at(&self, stripe: usize, n: u64) {
        self.stripes[stripe].0.fetch_add(n, Relaxed);
    }

    /// The count: what one counter that took every add would hold. Read
    /// while threads add, it is a count between the one at the read's start
    /// and the one at its end, and a later read is never less.
    pub(crate) fn load(&self) -> u64 {
        self.stripes.iter().fold(0u64, |sum, s| sum.wrapping_add(s.0.load(Relaxed)))
    }

    /// The count, and the counter at zero again (a swap of one counter): an
    /// add made while this runs is in this count or in the next.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    pub(crate) fn take(&self) -> u64 {
        self.stripes.iter().fold(0u64, |sum, s| sum.wrapping_add(s.0.swap(0, Relaxed)))
    }
}

#[cfg(test)]
mod tests {
    use super::{STRIPES, Striped, stripe_of};
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    #[test]
    fn every_thread_shares_the_first_stripe_on_the_old_path() {
        for n in [0, 1, 5, STRIPES, STRIPES + 3, 1000] {
            assert_eq!(stripe_of(n, false), 0);
            assert_eq!(stripe_of(n, true), n % STRIPES);
        }
        // The replay pool's threads and the title's: stripes of their own.
        let given: HashSet<usize> = (0..STRIPES).map(|n| stripe_of(n, true)).collect();
        assert_eq!(given.len(), STRIPES);
    }

    /// The same adds on the old path (one shared stripe) and on the new one
    /// (a stripe for each thread) against one plain counter.
    #[test]
    fn the_striped_count_is_the_count_of_one_counter() {
        const THREADS: usize = 8;
        const ADDS: u64 = 50_000;
        for striped in [false, true] {
            let counter = Striped::new();
            let plain = AtomicU64::new(0);
            std::thread::scope(|scope| {
                for t in 0..THREADS {
                    let (counter, plain) = (&counter, &plain);
                    scope.spawn(move || {
                        let stripe = stripe_of(t, striped);
                        for i in 0..ADDS {
                            let n = 1 + (i + t as u64) % 3;
                            counter.add_at(stripe, n);
                            plain.fetch_add(n, Relaxed);
                        }
                    });
                }
            });
            assert_eq!(counter.load(), plain.load(Relaxed), "striped: {striped}");
            assert_eq!(counter.load(), counter.load());
            assert_eq!(counter.take(), plain.load(Relaxed), "striped: {striped}");
            assert_eq!(counter.load(), 0);
            assert_eq!(counter.take(), 0);
        }
    }

    #[test]
    fn a_read_while_threads_add_never_goes_back() {
        let counter = Striped::new();
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            for t in 0..4 {
                let (counter, done) = (&counter, &done);
                scope.spawn(move || {
                    for _ in 0..200_000 {
                        counter.add_at(stripe_of(t, true), 1);
                    }
                    done.store(true, Relaxed);
                });
            }
            let mut last = 0;
            while !done.load(Relaxed) {
                let now = counter.load();
                assert!(now >= last);
                last = now;
            }
        });
        assert_eq!(counter.load(), 800_000);
    }

    #[test]
    fn the_calling_thread_adds_to_one_stripe() {
        let counter = Striped::new();
        counter.add(3);
        counter.add(4);
        assert_eq!(counter.load(), 7);
        assert_eq!(counter.stripes.iter().filter(|s| s.0.load(Relaxed) != 0).count(), 1);
    }

    /// The nanoseconds of one add, `threads` threads at once.
    fn adds_ns(striped: bool, threads: usize, adds: u64) -> f64 {
        let counter = Striped::new();
        let spent = AtomicU64::new(0);
        std::thread::scope(|scope| {
            for t in 0..threads {
                let (counter, spent) = (&counter, &spent);
                scope.spawn(move || {
                    let stripe = stripe_of(t, striped);
                    let began = std::time::Instant::now();
                    for _ in 0..adds {
                        counter.add_at(std::hint::black_box(stripe), 1);
                    }
                    spent.fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
                });
            }
        });
        assert_eq!(counter.load(), adds * threads as u64);
        spent.load(Relaxed) as f64 / (adds * threads as u64) as f64
    }

    /// A measurement, not a check: the cost of one add on six threads at
    /// once, on the old path (one shared counter) and on the new one. Run
    /// by hand:
    /// `cargo test --profile fast -p simone-gpu --lib -- --ignored --nocapture six_threads`.
    #[test]
    #[ignore = "a measurement: run by hand with --ignored --nocapture"]
    fn six_threads_add_to_one_counter() {
        const ADDS: u64 = 20_000_000;
        for threads in [1, 6] {
            let old = adds_ns(false, threads, ADDS);
            let new = adds_ns(true, threads, ADDS);
            println!(
                "stripes: {threads} thread(s), one add: {old:.1} ns on one shared counter \
                 (SIMONE_STRIPED_COUNTS=0), {new:.2} ns on a stripe for each thread"
            );
        }
    }
}
