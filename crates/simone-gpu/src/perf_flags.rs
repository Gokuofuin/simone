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

/// A build of a transient table's list (`State::stand`) decodes each entry's
/// record from the 32 bytes the build's loop read already, and passes it to
/// `bytes_word` and `list_entry`, in place of reading the record again there
/// with the seqlock (`staged_record`, `view`).
#[inline]
pub(crate) fn opt_stand_one_read() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "SIMONE_OPT_STAND_ONE_READ", "table list builds read each record once")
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
    use super::{flag_on, flag_set, flag_yes, lazy_on};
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
