//! The locks of the global table bind hook (`crate::hooks::global_tables`):
//! one lock for each global block, so that a thread that binds a block for
//! the first time in a frame waits only for a thread that rewrites the same
//! block, and a nested bind (the setter of one block binds another block)
//! takes the lock of the block it binds.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

/// Blocks that have a lock of their own. A block with a higher index shares
/// the fallback lock with all other blocks beyond this number.
pub const BLOCK_LOCKS: usize = 128;

/// The slot of the fallback lock (also the slot of every block in the mode
/// with one lock).
const FALLBACK: usize = BLOCK_LOCKS;

/// How long a nested bind tries for a lock before it gives up and binds
/// without it.
pub const NESTED_WAIT: Duration = Duration::from_millis(20);

/// A first bind in this many is a chance to write the counts into the log.
const REPORT_EVERY: u64 = 256;

/// The least time between two lines with the counts.
const REPORT_MS: u64 = 10_000;

/// A lock alone in its cache line, so that threads that lock different
/// blocks do not fight over one line.
#[repr(align(64))]
struct Padded(Mutex<()>);

/// What the locks counted since the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// First binds (not nested) that took a lock.
    pub first: u64,
    /// Of these, the binds that found the lock held by another thread.
    pub waited: u64,
    /// Nested binds of a block that was not yet written (they are looked at
    /// for a lock).
    pub nested: u64,
    /// Of these, the binds that took a lock.
    pub nested_locked: u64,
    /// Of these, the binds that gave up after [`NESTED_WAIT`].
    pub gave_up: u64,
}

pub struct BlockLocks {
    locks: [Padded; BLOCK_LOCKS + 1],
    /// One lock for all blocks (`SIMONE_GLOBAL_TABLE_LOCK=one`).
    one: AtomicBool,
    nested_wait: Duration,
    /// Tells whether the counts are written into the log (asked about once
    /// in [`REPORT_EVERY`] first binds).
    report_on: fn() -> bool,
    counts: [AtomicU64; 5],
    /// Milliseconds after the first report check at which the last line was
    /// written (0: none yet).
    last_report: AtomicU64,
    start: std::sync::OnceLock<Instant>,
}

thread_local! {
    /// The slots whose lock this thread holds (bit `slot` of word
    /// `slot / 64`).
    static HELD: Cell<[u64; 3]> = const { Cell::new([0; 3]) };
}

fn held(slot: usize) -> bool {
    HELD.get()[slot / 64] >> (slot % 64) & 1 != 0
}

fn hold(slot: usize, on: bool) {
    let mut words = HELD.get();
    if on {
        words[slot / 64] |= 1 << (slot % 64);
    } else {
        words[slot / 64] &= !(1 << (slot % 64));
    }
    HELD.set(words);
}

fn holds_any() -> bool {
    HELD.get() != [0; 3]
}

/// Takes a slot's bit off the thread's set when dropped.
struct Holding(usize);

impl Drop for Holding {
    fn drop(&mut self) {
        hold(self.0, false);
    }
}

const FIRST: usize = 0;
const WAITED: usize = 1;
const NESTED: usize = 2;
const NESTED_LOCKED: usize = 3;
const GAVE_UP: usize = 4;

impl BlockLocks {
    pub const fn new(nested_wait: Duration, report_on: fn() -> bool) -> Self {
        Self {
            locks: [const { Padded(Mutex::new(())) }; BLOCK_LOCKS + 1],
            one: AtomicBool::new(false),
            nested_wait,
            report_on,
            counts: [const { AtomicU64::new(0) }; 5],
            last_report: AtomicU64::new(0),
            start: std::sync::OnceLock::new(),
        }
    }

    /// With `true`, every block uses the one fallback lock (the lock as it
    /// was before the locks of the blocks). Set before the hooks run.
    pub fn set_one(&self, one: bool) {
        self.one.store(one, Ordering::Relaxed);
    }

    pub fn is_one(&self) -> bool {
        self.one.load(Ordering::Relaxed)
    }

    pub fn counts(&self) -> Counts {
        let c = |i: usize| self.counts[i].load(Ordering::Relaxed);
        Counts {
            first: c(FIRST),
            waited: c(WAITED),
            nested: c(NESTED),
            nested_locked: c(NESTED_LOCKED),
            gave_up: c(GAVE_UP),
        }
    }

    fn slot(&self, index: usize) -> usize {
        if index < BLOCK_LOCKS && !self.is_one() {
            index
        } else {
            FALLBACK
        }
    }

    /// Runs `bind`, the original function for block `index`, which the
    /// caller found not written: with the lock of that block, unless this
    /// thread holds it already (then `bind` runs as it is). The bind checks
    /// the block's byte itself, so a thread that waited for the lock finds
    /// the byte set and only binds the address.
    ///
    /// A bind that is not nested waits for the lock. A nested bind (this
    /// thread holds the lock of another block) tries for [`NESTED_WAIT`]
    /// and then runs `bind` without the lock, so that two threads that nest
    /// two blocks in opposite orders do not wait for each other for ever.
    pub fn run(&self, index: usize, bind: impl FnOnce() -> u64) -> u64 {
        let slot = self.slot(index);
        let nested = holds_any();
        let guard = if nested {
            if held(slot) {
                return bind();
            }
            self.count(NESTED);
            match self.nested_lock(slot) {
                Some(guard) => {
                    self.count(NESTED_LOCKED);
                    guard
                }
                None => {
                    let gave_up = self.count(GAVE_UP);
                    if gave_up.is_power_of_two() {
                        tracing::warn!(
                            "global tables: a nested bind of block {index} did not get its lock in {} ms and bound \
                             without it ({gave_up} times so far)",
                            self.nested_wait.as_millis()
                        );
                    }
                    return bind();
                }
            }
        } else {
            let guard = match self.locks[slot].0.try_lock() {
                Ok(guard) => guard,
                Err(TryLockError::Poisoned(e)) => e.into_inner(),
                Err(TryLockError::WouldBlock) => {
                    let waited = self.count(WAITED);
                    if waited.is_power_of_two() {
                        tracing::debug!(
                            "global tables: a frame's first bind found the lock of block {index} held by another \
                             thread {waited} times so far, of {} first binds",
                            self.counts[FIRST].load(Ordering::Relaxed) + 1
                        );
                    }
                    self.locks[slot].0.lock().unwrap_or_else(|e| e.into_inner())
                }
            };
            let first = self.count(FIRST);
            if first.is_multiple_of(REPORT_EVERY) {
                self.report();
            }
            guard
        };
        hold(slot, true);
        let _holding = Holding(slot);
        let result = bind();
        drop(guard);
        result
    }

    /// The lock of `slot`, tried with a short wait; `None` after the wait.
    fn nested_lock(&self, slot: usize) -> Option<MutexGuard<'_, ()>> {
        let lock = &self.locks[slot].0;
        let mut until = None;
        loop {
            match lock.try_lock() {
                Ok(guard) => return Some(guard),
                Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
                Err(TryLockError::WouldBlock) => {}
            }
            // The clock is read after the first miss only.
            let until = *until.get_or_insert_with(|| Instant::now() + self.nested_wait);
            if Instant::now() >= until {
                return None;
            }
            std::thread::yield_now();
        }
    }

    fn count(&self, which: usize) -> u64 {
        self.counts[which].fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Writes the counts into the log, at most once in [`REPORT_MS`], if the
    /// run asks for timings.
    fn report(&self) {
        if !(self.report_on)() {
            return;
        }
        let now = self.start.get_or_init(Instant::now).elapsed().as_millis() as u64;
        let last = self.last_report.load(Ordering::Relaxed);
        if last != 0 && now < last + REPORT_MS {
            return;
        }
        // One thread wins the time and writes.
        if self
            .last_report
            .compare_exchange(last, now.max(1), Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let c = self.counts();
        tracing::info!(
            "global tables ({}): {} first binds took a lock, {} of them found it busy, {} nested binds looked for a \
             lock, {} took one, {} gave up after {} ms",
            if self.is_one() {
                "one lock"
            } else {
                "a lock for each block"
            },
            c.first,
            c.waited,
            c.nested,
            c.nested_locked,
            c.gave_up,
            self.nested_wait.as_millis()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Barrier, mpsc};

    fn locks(wait_ms: u64) -> Arc<BlockLocks> {
        Arc::new(BlockLocks::new(Duration::from_millis(wait_ms), || false))
    }

    /// Runs `f` on a thread and fails if it does not end in `limit`.
    fn ends_in<T: Send + 'static>(limit: Duration, f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(limit)
            .expect("the thread did not end: a lock wait did not end")
    }

    #[test]
    fn a_bind_returns_the_result_of_the_function() {
        let l = locks(20);
        assert_eq!(l.run(3, || 42), 42);
        assert_eq!(
            l.counts(),
            Counts {
                first: 1,
                ..Counts::default()
            }
        );
        assert!(!holds_any());
    }

    #[test]
    fn different_blocks_do_not_wait_for_each_other() {
        let l = locks(20);
        let (inside_tx, inside_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let a = {
            let l = l.clone();
            std::thread::spawn(move || {
                l.run(1, || {
                    inside_tx.send(()).unwrap();
                    go_rx.recv().unwrap();
                    0
                })
            })
        };
        inside_rx.recv().unwrap();
        // Block 1 is held by the other thread: block 2 binds at once.
        let l2 = l.clone();
        assert_eq!(ends_in(Duration::from_secs(5), move || l2.run(2, || 7)), 7);
        assert_eq!(l.counts().waited, 0);
        go_tx.send(()).unwrap();
        a.join().unwrap();
    }

    #[test]
    fn the_same_block_waits_and_the_second_thread_binds_after_the_first() {
        let l = locks(20);
        let (inside_tx, inside_rx) = mpsc::channel();
        let order = Arc::new(AtomicUsize::new(0));
        let a = {
            let (l, order) = (l.clone(), order.clone());
            std::thread::spawn(move || {
                l.run(5, || {
                    inside_tx.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(100));
                    order.store(1, Ordering::SeqCst);
                    0
                })
            })
        };
        inside_rx.recv().unwrap();
        let (l2, order2) = (l.clone(), order.clone());
        let seen = ends_in(Duration::from_secs(5), move || {
            l2.run(5, || order2.load(Ordering::SeqCst) as u64)
        });
        // The second bind ran after the first one ended.
        assert_eq!(seen, 1);
        assert_eq!(l.counts().waited, 1);
        assert_eq!(l.counts().first, 2);
        a.join().unwrap();
    }

    #[test]
    fn a_nested_bind_of_another_block_takes_its_lock() {
        let l = locks(20);
        let l2 = l.clone();
        let r = l.run(1, || l2.run(2, || 9));
        assert_eq!(r, 9);
        let c = l.counts();
        assert_eq!(
            (c.first, c.nested, c.nested_locked, c.gave_up),
            (1, 1, 1, 0)
        );
        assert!(!holds_any());
    }

    #[test]
    fn a_nested_bind_of_a_block_this_thread_holds_takes_no_lock() {
        let l = locks(20);
        let l2 = l.clone();
        // The same slot again would hang on a second lock of the same mutex.
        let r = ends_in(Duration::from_secs(5), move || {
            l2.run(1, || l2.run(1, || 5))
        });
        assert_eq!(r, 5);
        let c = l.counts();
        assert_eq!((c.nested, c.nested_locked, c.gave_up), (0, 0, 0));
    }

    #[test]
    fn a_nested_bind_waits_for_a_thread_that_rewrites_that_block() {
        let l = locks(2_000);
        let (inside_tx, inside_rx) = mpsc::channel();
        let order = Arc::new(AtomicUsize::new(0));
        let b = {
            let (l, order) = (l.clone(), order.clone());
            std::thread::spawn(move || {
                l.run(2, || {
                    inside_tx.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(100));
                    order.store(1, Ordering::SeqCst);
                    0
                })
            })
        };
        inside_rx.recv().unwrap();
        let (l2, order2) = (l.clone(), order.clone());
        let seen = ends_in(Duration::from_secs(10), move || {
            let l3 = l2.clone();
            l2.run(1, move || {
                l3.run(2, || order2.load(Ordering::SeqCst) as u64)
            })
        });
        assert_eq!(
            seen, 1,
            "the nested bind ran while another thread rewrote its block"
        );
        let c = l.counts();
        assert_eq!((c.nested, c.nested_locked, c.gave_up), (1, 1, 0));
        b.join().unwrap();
    }

    #[test]
    fn two_threads_that_nest_two_blocks_in_opposite_orders_end() {
        let l = locks(20);
        let barrier = Arc::new(Barrier::new(2));
        let spawn = |first: usize, second: usize| {
            let (l, barrier) = (l.clone(), barrier.clone());
            std::thread::spawn(move || {
                let inner = l.clone();
                l.run(first, move || {
                    // Both threads hold their first block before they nest.
                    barrier.wait();
                    inner.run(second, || 1)
                })
            })
        };
        let (a, b) = (spawn(10, 11), spawn(11, 10));
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send((a.join().unwrap(), b.join().unwrap()));
        });
        let (ra, rb) = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("a cyclic nest hung");
        assert_eq!((ra, rb), (1, 1));
        let c = l.counts();
        assert_eq!(c.nested, 2);
        assert!(c.gave_up >= 1, "no bind gave up: {c:?}");
        assert_eq!(c.nested_locked + c.gave_up, 2);
    }

    #[test]
    fn a_block_beyond_the_locks_uses_the_fallback_lock() {
        let l = locks(20);
        assert_eq!(l.slot(BLOCK_LOCKS + 5), FALLBACK);
        assert_eq!(l.slot(BLOCK_LOCKS - 1), BLOCK_LOCKS - 1);
        // Two blocks beyond the locks share one lock: the nested one is
        // held already.
        let l2 = l.clone();
        let r = ends_in(Duration::from_secs(5), move || {
            l2.run(500, || l2.run(900, || 3))
        });
        assert_eq!(r, 3);
        assert_eq!(l.counts().nested, 0);
    }

    #[test]
    fn with_one_lock_every_block_shares_it() {
        let l = locks(20);
        l.set_one(true);
        assert!(l.is_one());
        assert_eq!(l.slot(3), FALLBACK);
        // As the lock was before: a nested bind takes no lock.
        let l2 = l.clone();
        let r = ends_in(Duration::from_secs(5), move || {
            l2.run(1, || l2.run(2, || 4))
        });
        assert_eq!(r, 4);
        let c = l.counts();
        assert_eq!(
            (c.first, c.nested, c.nested_locked, c.gave_up),
            (1, 0, 0, 0)
        );
    }
}
