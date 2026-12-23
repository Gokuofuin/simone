//! Profile data for PGO builds (profile-guided optimization).
//!
//! A build with `-C profile-generate` writes its `.profraw` file when the
//! process ends in the normal way (`atexit`). The title ends the process
//! with `TerminateProcess`, and a test script can stop it in the same way,
//! so nothing would be written. With the cargo feature `pgo-dump` this
//! module writes the profile by hand:
//!
//! - [`dump`] at every clean end of the process (the title's `end`), and
//! - every 60 seconds from a thread ([`start_periodic`]), each time with a
//!   reset of the counters, so that the writes add up to the right total
//!   (the runtime merges each write into the file).
//!
//! `SIMONE_PGO_DUMP=0` turns it off. `SIMONE_PGO_DUMP=<seconds>` sets the
//! period (default 60). Use the feature only together with
//! `-C profile-generate`: the symbols come from the profiler runtime and the
//! link fails without it. Without the feature every function here is empty.

#[cfg(feature = "pgo-dump")]
mod imp {
    use std::sync::Mutex;
    use std::time::Duration;

    unsafe extern "C" {
        fn __llvm_profile_write_file() -> i32;
        fn __llvm_profile_reset_counters();
    }

    static LOCK: Mutex<()> = Mutex::new(());

    fn period() -> Option<Duration> {
        match std::env::var("SIMONE_PGO_DUMP").ok().as_deref() {
            Some("0") => None,
            Some(s) => Some(Duration::from_secs(s.parse().unwrap_or(60).max(2))),
            None => Some(Duration::from_secs(60)),
        }
    }

    fn write(reset: bool) {
        let _held = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the profiler runtime's own entry points, no arguments.
        let rc = unsafe { __llvm_profile_write_file() };
        if rc != 0 {
            eprintln!("pgo: the profile write failed ({rc})");
        }
        if reset && rc == 0 {
            // SAFETY: as above. A count that another thread adds meanwhile may
            // be lost: the profile is statistical.
            unsafe { __llvm_profile_reset_counters() };
        }
    }

    pub fn dump() {
        if period().is_some() {
            write(false);
        }
    }

    pub fn start_periodic() {
        let Some(every) = period() else { return };
        eprintln!(
            "pgo: writing the profile every {} s and at the end",
            every.as_secs()
        );
        drop(std::thread::spawn(move || {
            loop {
                std::thread::sleep(every);
                write(true);
            }
        }));
    }
}

/// Writes the profile now (no reset). Call it before the process ends with
/// `TerminateProcess`.
#[cfg(feature = "pgo-dump")]
pub fn dump() {
    imp::dump();
}

/// Starts the thread that writes the profile every 60 seconds.
#[cfg(feature = "pgo-dump")]
pub fn start_periodic() {
    imp::start_periodic();
}

#[cfg(not(feature = "pgo-dump"))]
#[inline(always)]
pub fn dump() {}

#[cfg(not(feature = "pgo-dump"))]
#[inline(always)]
pub fn start_periodic() {}
