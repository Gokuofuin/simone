//! Environment-variable feature flags for GPU CPU-overhead optimizations.
//! Every optimization defaults to ON; set `<FLAG>=0` or `<FLAG>=off` to
//! disable it for A/B testing without rebuilding.

use std::sync::OnceLock;

/// Whether a flag whose value is `value` (`None`: not set) is on: on unless
/// the value is `0` or `off` (any case).
fn flag_on(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none_or(|v| v != "0" && !v.eq_ignore_ascii_case("off"))
}

#[inline]
pub(crate) fn env_bool(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = flag_on(std::env::var_os(var).as_deref());
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

#[inline]
pub(crate) fn fast_heap_tables() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "SIMONE_FAST_HEAP_TABLES", "fast heap table cache")
}

#[inline]
pub(crate) fn opt_copy_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "SIMONE_OPT_COPY_BATCH", "copy-upload batching & coalescing")
}

/// The copy-queue work that is queued when a submission begins goes to the
/// copy queue, and the copy fence is signalled behind it, at once
/// (`Host::submit`). Only what is queued later goes with the late send.
/// Needs `SIMONE_OPT_COPY_BATCH`.
#[inline]
pub(crate) fn opt_early_copies() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "SIMONE_OPT_EARLY_COPIES", "early copy-queue send at the start of a submission")
}

/// A noted list call (`crate::list`'s `deferred`) takes one lock for the
/// stream and for the state of its cuts. Off: it takes a second lock for the
/// state of the cuts, as before (for a measurement of old against new).
#[inline]
pub(crate) fn opt_note_lock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "SIMONE_OPT_NOTE_LOCK", "one lock for each noted list call")
}

/// Whether to install the title's native fence wait detour on supported builds.
pub fn opt_fence_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "SIMONE_OPT_FENCE_WAIT", "title fence wait")
}

/// Whether an opt-in flag whose value is `value` (`None`: not set) is on:
/// only for `1`, `on`, `true` or `yes` (any case). The reverse of
/// [`flag_on`]: such a flag is off by default.
fn flag_yes(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| {
        v == "1"
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
    })
}

/// `SIMONE_FEED_CVV=1` (off by default): the fed graphics heap
/// (`crate::heapfeed`) lies in NVAPI CPU-visible video memory
/// (`crate::nvapi`) and the title's announcements write their bytes straight
/// into it from the CPU, with no copy through the copy queue. Needs
/// `SIMONE_CVV=1` (or `nvapi_cvv = on`) and a card where that works; where it
/// does not the fed heap goes up through the copy queue as before. Read once.
#[inline]
pub(crate) fn feed_cvv() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = flag_yes(std::env::var_os("SIMONE_FEED_CVV").as_deref());
        tracing::info!(
            on,
            "perf: the fed graphics heap written directly into CPU-visible card memory (SIMONE_FEED_CVV)"
        );
        on
    })
}

#[inline]
pub(crate) fn opt_view_mirror() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "SIMONE_OPT_VIEW_MIRROR", "descriptor view mirror fast path")
}

#[inline]
pub(crate) fn opt_list_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "SIMONE_OPT_LIST_REUSE", "command-list reset/recycle fast path")
}

#[inline]
pub(crate) fn opt_release_held() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "SIMONE_OPT_RELEASE_HELD",
        "non-blocking release_held + bounded COM reaper",
    )
}

/// Whether an opt-in flag whose value is `value` (`None`: not set) is on:
/// off unless the value is set, and is not empty, `0` or `off` (any case).
fn flag_set(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("off"))
}

/// As [`env_bool`], for a flag that is off unless it is set.
#[inline]
fn env_opt_in(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = flag_set(std::env::var_os(var).as_deref());
        tracing::info!(on, "perf: {label} ({var}, off unless set)");
        on
    })
}

/// The heap buffer-view pass (`draw::State::heap_buffers`), parts 1 and 3 of
/// the cut of its cost: a slot that keeps the same host buffer does not
/// retire and take the reference again, the pass reuses the copy the making
/// found, and the slots of the fed heap's raw and structured views leave the
/// pass's own bookkeeping (`Picks`). Off by default.
#[inline]
pub(crate) fn heap_pass_fed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_opt_in(&ON, "SIMONE_HEAP_PASS_FED", "heap pass: fed slots and same-buffer slots made cheap")
}

/// The heap buffer-view pass gives its refreshes to the list as one step
/// that holds the cached list of spans, in place of one step for each span.
/// Off by default.
#[inline]
pub(crate) fn heap_pass_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_opt_in(&ON, "SIMONE_HEAP_PASS_BATCH", "heap pass: one refresh step for all spans")
}

/// The card buffers of the host copies the first heap pass after a load
/// makes are made ahead of it on a service thread (`crate::copystock`). Off
/// by default.
#[inline]
pub(crate) fn copy_stock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_opt_in(&ON, "SIMONE_COPY_STOCK", "card buffers of host copies made ahead while the world loads")
}

/// How many changes of host copies the log for the heap pass keeps
/// (`crate::descriptor::stage::changes_in`): more of them between two passes
/// and the pass looks at every slot. [`CHANGE_LOG_LEAST`] by default.
#[inline]
pub(crate) fn heap_change_log() -> usize {
    static KEPT: OnceLock<usize> = OnceLock::new();
    *KEPT.get_or_init(|| {
        let value = std::env::var("SIMONE_HEAP_CHANGE_LOG").ok();
        let kept = change_log_of(value.as_deref());
        tracing::info!(kept, "perf: changes of host copies kept for the heap pass (SIMONE_HEAP_CHANGE_LOG)");
        kept
    })
}

/// The least and the most changes [`heap_change_log`] gives.
pub(crate) const CHANGE_LOG_LEAST: usize = 4096;
const CHANGE_LOG_MOST: usize = 1 << 20;

/// [`heap_change_log`] for a switch whose value is `value`: the least where
/// it is not set or no number.
fn change_log_of(value: Option<&str>) -> usize {
    value
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(CHANGE_LOG_LEAST)
        .clamp(CHANGE_LOG_LEAST, CHANGE_LOG_MOST)
}

/// A build of a transient table's list (`State::stand`) decodes each entry's
/// record from the 32 bytes the build's loop read already, and passes it to
/// `bytes_word` and `list_entry`, in place of reading the record again there
/// with the seqlock (`staged_record`, `view`).
#[inline]
pub(crate) fn opt_stand_one_read() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "SIMONE_OPT_STAND_ONE_READ", "table list builds read each record once")
}

/// An ask of the bind path for the fed heap's one host copy
/// (`draw::Memo::find`) names the copy with no reference taken
/// (`crate::lent`): the copy is never let go, and its reference count is on
/// a line of memory that every replay thread reads. `SIMONE_FED_BORROW=0`
/// takes a reference at each ask, as before. (`crate::cutab` gives the old
/// path in turns.)
#[inline]
pub(crate) fn fed_borrow() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "SIMONE_FED_BORROW", "the fed heap's copy named with no reference taken")
        && !crate::cutab::old(crate::cutab::Cut::FedBorrow)
}

/// The counts of draws, dispatches and table entries that every replay
/// thread adds to are in a stripe for each thread (`crate::stripes`).
/// `SIMONE_STRIPED_COUNTS=0` keeps all threads on one shared counter, as
/// before. Read at each thread's first add.
#[inline]
pub(crate) fn striped_counts() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "SIMONE_STRIPED_COUNTS", "the draw path's counts in a stripe for each thread")
}

/// A title texture's host copy, once made, is found with no lock, and a use
/// that only names it takes no reference (`resource::hosted_ref`).
/// `SIMONE_HOSTED_ONCE=0` takes the resource's lock at each ask and a
/// reference for each use, as before. (`crate::cutab` gives the old path in
/// turns.)
#[inline]
pub(crate) fn hosted_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "SIMONE_HOSTED_ONCE", "a texture's host copy found with no lock")
        && !crate::cutab::old(crate::cutab::Cut::HostedOnce)
}

/// The state carried across the cuts of a list that is recorded and cut at
/// once (`list::deferred`, `SIMONE_DEFER_RECORD=stream`) keeps the room of
/// its vectors from one recording to the next, and the commands of a cut are
/// written straight into the stream that takes its place.
/// `SIMONE_CARRY_KEPT=0` makes a new one for each recording, as before.
#[inline]
pub(crate) fn carry_kept() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "SIMONE_CARRY_KEPT", "the record path's carried state keeps its room")
}

/// The hash of a placed view's shape takes two words at a time
/// (`descriptor::shapehash`), read one time for the run.
/// `SIMONE_SHAPE_PAIRS=0` takes them one by one, as before.
#[inline]
pub(crate) fn shape_pairs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "SIMONE_SHAPE_PAIRS", "a placed view's shape hashed two words at a time")
}

/// Whether `SIMONE_LAZY_ENTRIES` is on: `1` or `on` (any case). Unset, `0`,
/// `off` and any other value keep it off.
fn lazy_on(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("on"))
}

/// A build of a table's list (`State::stand`) does not take the entries
/// that the binding stage does not read. They stay `UNBUILT` and are taken
/// at their first read. Default off.
#[inline]
pub(crate) fn lazy_entries() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let value = std::env::var_os("SIMONE_LAZY_ENTRIES");
        let on = lazy_on(value.as_deref());
        if on {
            tracing::info!("perf: table list entries the stage does not read are built at their first read (SIMONE_LAZY_ENTRIES)");
        } else if let Some(v) = value.filter(|v| v != "0" && !v.eq_ignore_ascii_case("off")) {
            tracing::warn!(value = ?v, "SIMONE_LAZY_ENTRIES: not a known value (1, on, 0, off); it stays off");
        }
        on
    })
}

#[cfg(test)]
mod tests {
    use super::{CHANGE_LOG_LEAST, CHANGE_LOG_MOST, change_log_of, flag_on, flag_set, flag_yes, lazy_on};
    use std::ffi::OsStr;

    #[test]
    fn lazy_entries_are_on_only_for_one_or_on() {
        assert!(!lazy_on(None));
        for on in ["1", "on", "ON", "On"] {
            assert!(lazy_on(Some(OsStr::new(on))), "{on:?} must turn the switch on");
        }
        for off in ["0", "off", "", "2", "yes", "true"] {
            assert!(!lazy_on(Some(OsStr::new(off))), "{off:?} must keep the switch off");
        }
    }

    #[test]
    fn the_change_log_keeps_its_least_unless_a_larger_number_is_set() {
        for least in [None, Some(""), Some("on"), Some("-1"), Some("0"), Some("100"), Some("4096")] {
            assert_eq!(change_log_of(least), CHANGE_LOG_LEAST, "{least:?}");
        }
        assert_eq!(change_log_of(Some(" 65536 ")), 65_536);
        assert_eq!(change_log_of(Some("99999999")), CHANGE_LOG_MOST);
    }

    #[test]
    fn an_opt_in_flag_is_off_unless_it_is_set() {
        assert!(!flag_set(None));
        for off in ["", "0", "off", "OFF", "Off"] {
            assert!(!flag_set(Some(OsStr::new(off))), "{off:?} must leave the flag off");
        }
        for on in ["1", "on", "yes", "true", "00"] {
            assert!(flag_set(Some(OsStr::new(on))), "{on:?} must turn the flag on");
        }
    }

    #[test]
    fn a_yes_flag_is_off_unless_it_is_set_to_a_yes() {
        assert!(!flag_yes(None));
        for off in ["", "0", "off", "no", "2", "enable"] {
            assert!(!flag_yes(Some(OsStr::new(off))), "{off:?} must keep the flag off");
        }
        for on in ["1", "on", "ON", "true", "True", "yes"] {
            assert!(flag_yes(Some(OsStr::new(on))), "{on:?} must turn the flag on");
        }
    }

    #[test]
    fn a_flag_is_on_unless_it_is_zero_or_off() {
        assert!(flag_on(None));
        for on in ["1", "on", "yes", "", "true", "00"] {
            assert!(flag_on(Some(OsStr::new(on))), "{on:?} must keep the flag on");
        }
        for off in ["0", "off", "OFF", "Off"] {
            assert!(!flag_on(Some(OsStr::new(off))), "{off:?} must turn the flag off");
        }
    }
}
