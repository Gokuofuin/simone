//! A value made one time, under a lock, and read with no lock once made.
//!
//! A title texture's host copy (`crate::resource`) is made at its first use
//! and stays until the title releases the texture. Every use after the first
//! took the lock of the making to read it, on the replay threads at each
//! render target, barrier and view of the texture, and the threads that use
//! one texture passed the lock's line of memory among themselves. A value
//! that is made stays made and stays the same, so a reader that finds it
//! needs no lock: `SIMONE_HOSTED_ONCE` (`crate::perf_flags::hosted_once`).
//!
//! The lock is still what a reader takes when it finds no value: the maker
//! holds it until the value is set, and the reader then sees what the maker
//! left. A reader that finds the value takes no lock and waits for nothing
//! the maker does after [`Making::set`]. So the maker does all the work that
//! a reader of the value counts on before it sets the value: the upload that
//! fills a host copy, and the note that makes the waiting slots of its
//! texture at the next submission (`crate::descriptor::texture_made`). Who
//! takes such a note early finds no value, takes the lock and so waits.

use std::sync::{Mutex, MutexGuard, OnceLock};

/// A value made one time ([module](self)).
pub(crate) struct OnceMade<T> {
    value: OnceLock<T>,
    making: Mutex<()>,
}

/// The making of a [`OnceMade`] value that is not made: while it lives, no
/// other thread makes it.
pub(crate) struct Making<'a, T> {
    value: &'a OnceLock<T>,
    _lock: MutexGuard<'a, ()>,
}

impl<'a, T> Making<'a, T> {
    /// Sets the value and names it. (The value was not set when the making
    /// began, and only the holder of the lock sets it.) A reader can use the
    /// value from here on with no lock: call this last ([module](self)).
    pub(crate) fn set(&self, value: T) -> &'a T {
        self.value.get_or_init(|| value)
    }
}

impl<T> OnceMade<T> {
    pub(crate) const fn new() -> Self {
        OnceMade {
            value: OnceLock::new(),
            making: Mutex::new(()),
        }
    }

    /// The value, or the making of it. `Ok`: it is made. `Err`: it is not,
    /// and the caller holds the lock of the making. `no_lock`: a value that
    /// is made is named with no lock; else the lock is taken at each ask.
    pub(crate) fn find(&self, no_lock: bool) -> Result<&T, Making<'_, T>> {
        if no_lock && let Some(value) = self.value.get() {
            return Ok(value);
        }
        let lock = self.making.lock().unwrap_or_else(|e| e.into_inner());
        match self.value.get() {
            Some(value) => Ok(value),
            None => Err(Making {
                value: &self.value,
                _lock: lock,
            }),
        }
    }

    /// The value if it is made, after a thread that makes it now is done
    /// ([`OnceMade::find`]).
    pub(crate) fn now(&self, no_lock: bool) -> Option<&T> {
        self.find(no_lock).ok()
    }

    /// Sets the value of an owner that no other thread names yet.
    pub(crate) fn set_new(&self, value: T) {
        let _ = self.value.set(value);
    }

    /// Takes the value out, at the end of its owner.
    pub(crate) fn take(&mut self) -> Option<T> {
        self.value.take()
    }
}

#[cfg(test)]
mod tests {
    use super::OnceMade;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

    #[test]
    fn the_two_paths_give_the_same_answers() {
        let value: OnceMade<u64> = OnceMade::new();
        for no_lock in [false, true] {
            assert!(value.now(no_lock).is_none());
            // A maker that gives up leaves it unmade.
            drop(value.find(no_lock).expect_err("not made"));
            assert!(value.now(no_lock).is_none());
        }
        let made = value.find(false).expect_err("not made").set(7);
        for no_lock in [false, true] {
            let found = value.now(no_lock).expect("made");
            assert!(std::ptr::eq(found, made));
            assert_eq!(*found, 7);
            assert!(value.find(no_lock).is_ok());
        }
    }

    #[test]
    fn threads_that_ask_at_once_make_it_one_time() {
        for no_lock in [false, true] {
            let value: OnceMade<usize> = OnceMade::new();
            let makes = AtomicUsize::new(0);
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| {
                        for _ in 0..1_000 {
                            let found = match value.find(no_lock) {
                                Ok(found) => found,
                                Err(making) => making.set(makes.fetch_add(1, SeqCst) + 40),
                            };
                            assert_eq!(*found, 40);
                        }
                    });
                }
            });
            assert_eq!(makes.load(SeqCst), 1, "no_lock: {no_lock}");
        }
    }

    #[test]
    fn a_reader_that_finds_no_value_waits_for_the_maker() {
        for no_lock in [false, true] {
            let value: OnceMade<u64> = OnceMade::new();
            let answered = AtomicBool::new(false);
            std::thread::scope(|scope| {
                let making = value.find(no_lock).expect_err("not made");
                let reader = scope.spawn(|| {
                    let found = value.now(no_lock).copied();
                    answered.store(true, SeqCst);
                    found
                });
                std::thread::sleep(std::time::Duration::from_millis(20));
                // (The reader cannot answer while the making is held.)
                assert!(!answered.load(SeqCst));
                making.set(9);
                drop(making);
                assert_eq!(reader.join().expect("the reader"), Some(9));
            });
        }
    }

    #[test]
    fn a_new_owner_sets_and_the_end_takes() {
        let mut value: OnceMade<String> = OnceMade::new();
        value.set_new("a".to_owned());
        value.set_new("b".to_owned());
        assert_eq!(value.now(true).map(String::as_str), Some("a"));
        assert_eq!(value.take().as_deref(), Some("a"));
        assert!(value.take().is_none());
    }

    /// A measurement, not a check: the cost of one ask for a made value on
    /// six threads at once, with the lock and without. Run by hand:
    /// `cargo test --profile fast -p simone-gpu --lib -- --ignored --nocapture six_threads`.
    #[test]
    #[ignore = "a measurement: run by hand with --ignored --nocapture"]
    fn six_threads_ask_for_the_made_value() {
        const ASKS: u64 = 5_000_000;
        let value: OnceMade<u64> = OnceMade::new();
        value.set_new(1);
        for threads in [1u64, 6] {
            let each = |no_lock: bool| {
                let spent = std::sync::atomic::AtomicU64::new(0);
                std::thread::scope(|scope| {
                    for _ in 0..threads {
                        scope.spawn(|| {
                            let began = std::time::Instant::now();
                            let mut read = 0;
                            for _ in 0..ASKS {
                                read += *std::hint::black_box(&value).now(no_lock).expect("made");
                            }
                            assert_eq!(read, ASKS);
                            spent.fetch_add(began.elapsed().as_nanos() as u64, SeqCst);
                        });
                    }
                });
                spent.load(SeqCst) as f64 / (ASKS * threads) as f64
            };
            println!(
                "once made: {threads} thread(s), one ask: {:.1} ns with the lock (SIMONE_HOSTED_ONCE=0), {:.2} ns without",
                each(false),
                each(true)
            );
        }
    }
}
