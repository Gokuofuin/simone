//! A shared object named for the length of one use, with no change of its
//! reference count where it is never let go.
//!
//! Every thread that replays the title's lists asks for the fed heap's one
//! host copy (`crate::heapfeed`) at each constant view of a table, each root
//! view, each vertex and index buffer and each indirect execution: tens of
//! thousands of asks a frame. Each ask took a reference (`Arc::clone`) and
//! let it go a few instructions later. Both write the one line of memory
//! that holds the copy's reference count, and that line also holds the
//! first fields of the copy that every use reads. The threads so passed the
//! line among themselves at every ask. The copy is made once and never let
//! go (`crate::heapfeed::copy_holding` gives a `&'static`), so a use needs
//! no reference of its own: [`Lent::Fed`] names it as it stands.
//!
//! `SIMONE_FED_BORROW=0` gives the old path back: each ask takes a reference
//! ([`Lent::Held`]). The object named is the same one on both paths.

use std::sync::Arc;

/// A shared object for one use: the one that is never let go, named with
/// no reference taken, or a reference held.
pub(crate) enum Lent<T: 'static> {
    /// The object lives as long as the process: no reference count moves.
    Fed(&'static Arc<T>),
    /// A reference of the use's own.
    Held(Arc<T>),
}

impl<T: 'static> Lent<T> {
    /// What an ask for the object that is never let go answers with:
    /// `borrow` (`crate::perf_flags::fed_borrow`) names it as it stands,
    /// else a reference is taken as before.
    #[inline]
    pub(crate) fn of_fed(fed: &'static Arc<T>, borrow: bool) -> Self {
        if borrow {
            Lent::Fed(fed)
        } else {
            Lent::Held(fed.clone())
        }
    }
}

impl<T: 'static> std::ops::Deref for Lent<T> {
    type Target = Arc<T>;

    #[inline]
    fn deref(&self) -> &Arc<T> {
        match self {
            Lent::Fed(fed) => fed,
            Lent::Held(held) => held,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Lent;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    fn fed() -> &'static Arc<[u64; 6]> {
        Box::leak(Box::new(Arc::new([7, 0, 0, 0, 0, 0])))
    }

    #[test]
    fn the_borrowed_answer_names_the_same_object_as_the_held_one() {
        let fed = fed();
        let new = Lent::of_fed(fed, true);
        let old = Lent::of_fed(fed, false);
        assert!(Arc::ptr_eq(&new, &old));
        assert!(Arc::ptr_eq(&new, fed));
        assert_eq!(new[0], 7);
        assert_eq!(old[0], 7);
    }

    #[test]
    fn the_borrowed_answer_moves_no_reference_count() {
        let fed = fed();
        let new = Lent::of_fed(fed, true);
        assert_eq!(Arc::strong_count(fed), 1);
        drop(new);
        assert_eq!(Arc::strong_count(fed), 1);
        // The old path: a reference for the length of the use.
        let old = Lent::of_fed(fed, false);
        assert_eq!(Arc::strong_count(fed), 2);
        drop(old);
        assert_eq!(Arc::strong_count(fed), 1);
    }

    #[test]
    fn a_held_answer_keeps_its_object_alive() {
        let held = Lent::Held(Arc::new(5u64));
        let again: Arc<u64> = Arc::clone(&held);
        drop(held);
        assert_eq!(*again, 5);
    }

    /// The asks of `threads` threads at once, `asks` each: the object asked
    /// for, one of its fields read (as a use reads the copy), the answer let
    /// go. The nanoseconds of one ask, summed over the threads' own time.
    fn asks_ns(fed: &'static Arc<[u64; 6]>, borrow: bool, threads: usize, asks: u64) -> f64 {
        let sum = AtomicU64::new(0);
        let spent = AtomicU64::new(0);
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    let began = std::time::Instant::now();
                    let mut read = 0u64;
                    for _ in 0..asks {
                        let lent = Lent::of_fed(std::hint::black_box(fed), borrow);
                        read = read.wrapping_add(std::hint::black_box(&lent)[0]);
                    }
                    spent.fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
                    sum.fetch_add(read, Relaxed);
                });
            }
        });
        assert_eq!(sum.load(Relaxed), 7 * asks * threads as u64);
        spent.load(Relaxed) as f64 / (asks * threads as u64) as f64
    }

    /// A measurement, not a check: the cost of one ask for the shared
    /// object on six threads at once, on the old path (a reference taken and
    /// let go) and on the new one. Run by hand:
    /// `cargo test --profile fast -p simone-gpu --lib -- --ignored --nocapture six_threads`.
    #[test]
    #[ignore = "a measurement: run by hand with --ignored --nocapture"]
    fn six_threads_ask_for_the_shared_object() {
        let fed = fed();
        const ASKS: u64 = 20_000_000;
        for threads in [1, 6] {
            let old = asks_ns(fed, false, threads, ASKS);
            let new = asks_ns(fed, true, threads, ASKS);
            println!(
                "lent: {threads} thread(s), one ask for the shared object: {old:.1} ns with a \
                 reference taken (SIMONE_FED_BORROW=0), {new:.2} ns borrowed"
            );
        }
    }
}
