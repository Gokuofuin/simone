//! Keeps the title's memory in the working set (`SIMONE_KEEP_RESIDENT`).
//!
//! Windows empties the working set of a process that has no foreground
//! window for a while, or whose main window is minimised, and under memory
//! pressure. Seen twice: after the window lost the focus, the log line
//! `memory: process N MB private and resident` fell from about 10,300 MB to
//! about 2,100 MB, and the next frame took 36 to 53 s (the pages were read
//! back from the page file).
//!
//! simone does not minimise its window itself (its window code only changes
//! the Z-order at `WM_ACTIVATE`, `simone_gpu::host::alt_enter`, and the
//! swap chain is not in exclusive fullscreen), so nothing of ours is turned
//! off. The working set is held instead: [`keep_resident`] gives the
//! process a hard minimum working set (`SetProcessWorkingSetSizeEx` with
//! `QUOTA_LIMITS_HARDWS_MIN_ENABLE`). A page of a process below its hard
//! minimum is not taken out of the working set by the trimmer. The minimum
//! costs nothing until pages are resident: it is a floor, not a lock, and
//! not a commit. It is a third of the physical memory (at most half with an
//! explicit size) and is lowered by halves if Windows refuses it.
//!
//! The audio heap lock (`SIMONE_AUDIO_LOCK`, `audio.rs`) also changes the
//! working-set quota. It reads the flags that are set ([`HARDWS_MIN`]) and
//! writes them back, so the two do not undo each other (the plain
//! `SetProcessWorkingSetSize` clears them).

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// `QUOTA_LIMITS_HARDWS_MIN_ENABLE`: the minimum is a floor the trimmer keeps.
pub(crate) const HARDWS_MIN: u32 = 1;
/// `QUOTA_LIMITS_HARDWS_MAX_DISABLE`: the maximum is not a ceiling.
pub(crate) const HARDWS_MAX_DISABLE: u32 = 8;

/// What `SIMONE_KEEP_RESIDENT` asks for.
#[derive(Debug, PartialEq, Eq)]
enum Ask {
    /// Not kept (`0`, `off`, `false`, `no`).
    Off,
    /// A third of the physical memory (unset, empty, `1`, `on`, ...).
    Default,
    /// This many megabytes, at most half of the physical memory.
    Megabytes(u64),
}

/// The ask of a value of `SIMONE_KEEP_RESIDENT`, or the text if it is none.
fn parse(value: Option<&str>) -> Result<Ask, String> {
    let Some(text) = value.map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(Ask::Default);
    };
    match text.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Ok(Ask::Off),
        "1" | "on" | "true" | "yes" => Ok(Ask::Default),
        number => match number.parse::<u64>() {
            Ok(mb) if (256..=1 << 21).contains(&mb) => Ok(Ask::Megabytes(mb)),
            _ => Err(text.to_owned()),
        },
    }
}

/// The least the minimum may be and still be worth setting: 1 GiB.
const LEAST: u64 = 1 << 30;

/// The minimum working set to try first, in bytes, for a machine with
/// `physical` bytes of memory. `None` if the ask is off or the machine has
/// less than 4 GiB (a third of that is too little to matter).
fn target(ask: &Ask, physical: u64) -> Option<u64> {
    if physical < 4 << 30 {
        return None;
    }
    match ask {
        Ask::Off => None,
        Ask::Default => Some(physical / 3),
        Ask::Megabytes(mb) => Some((mb << 20).min(physical / 2)),
    }
}

/// The sizes to try, in order: the target, then halves of it while they are
/// at least [`LEAST`] (the target itself if it is already less).
fn steps(target: u64) -> Vec<u64> {
    let mut sizes = vec![target];
    let mut size = target / 2;
    while size >= LEAST {
        sizes.push(size);
        size /= 2;
    }
    sizes
}

/// The hard minimum set, in bytes (0: none).
static SET: AtomicUsize = AtomicUsize::new(0);

/// The physical memory of the machine, in bytes.
pub(crate) fn physical_memory() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetPerformanceInfo, PERFORMANCE_INFORMATION,
    };
    // SAFETY: plain data, filled in by the call.
    let mut info: PERFORMANCE_INFORMATION = unsafe { std::mem::zeroed() };
    info.cb = size_of::<PERFORMANCE_INFORMATION>() as u32;
    // SAFETY: a valid out pointer and its size.
    let told = unsafe { K32GetPerformanceInfo(&mut info, info.cb) } != 0;
    told.then(|| (info.PhysicalTotal as u64).saturating_mul(info.PageSize as u64))
}

/// Turns `SeIncreaseWorkingSetPrivilege` on in this process's token, which
/// a raise of the minimum needs; the privilege is held by every user by
/// default, but a token has it off until it is asked for.
fn enable_privilege() {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let name: Vec<u16> = "SeIncreaseWorkingSetPrivilege\0".encode_utf16().collect();
    // SAFETY: plain calls on this process's own token; the handle is closed below.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        ) == 0
        {
            return;
        }
        let mut privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: std::mem::zeroed(),
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        if LookupPrivilegeValueW(
            std::ptr::null(),
            name.as_ptr(),
            &mut privileges.Privileges[0].Luid,
        ) != 0
        {
            AdjustTokenPrivileges(
                token,
                0,
                &privileges,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            let _ = GetLastError();
        }
        CloseHandle(token);
    }
}

/// `SIMONE_KEEP_RESIDENT` (on unless `0`): gives the process a hard minimum
/// working set, so that Windows does not empty it when the window loses the
/// focus or is minimised (the module's text). Called once at the start of
/// the run. Never fails the start: a refusal is said in the log and the
/// working set stays as it was.
pub fn keep_resident() {
    use windows_sys::Win32::System::Memory::{
        GetProcessWorkingSetSizeEx, SetProcessWorkingSetSizeEx,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let value = std::env::var("SIMONE_KEEP_RESIDENT").ok();
    let ask = match parse(value.as_deref()) {
        Ok(ask) => ask,
        Err(text) => {
            tracing::warn!(
                value = text,
                "SIMONE_KEEP_RESIDENT: not 0, off, on or a size in megabytes (256 to 2097152); it is on"
            );
            Ask::Default
        }
    };
    if ask == Ask::Off {
        tracing::info!("memory: the working set is not held (SIMONE_KEEP_RESIDENT=0)");
        return;
    }
    let Some(physical) = physical_memory() else {
        tracing::warn!(
            "memory: the host would not say its physical memory; the working set is not held"
        );
        return;
    };
    let Some(first) = target(&ask, physical) else {
        tracing::info!(
            physical_mb = physical >> 20,
            "memory: too little physical memory to hold a working set"
        );
        return;
    };
    enable_privilege();
    // SAFETY: this process.
    let process = unsafe { GetCurrentProcess() };
    let (mut was_min, mut was_max, mut was_flags) = (0usize, 0usize, 0u32);
    // SAFETY: this process, and three outputs.
    unsafe { GetProcessWorkingSetSizeEx(process, &mut was_min, &mut was_max, &mut was_flags) };
    let mut last_error = None;
    for min in steps(first) {
        // The maximum is no ceiling (the flag), and at least the minimum: the machine's memory.
        let max = physical.max(min);
        // SAFETY: this process; sizes in bytes; the flags are the two above.
        let set = unsafe {
            SetProcessWorkingSetSizeEx(
                process,
                min as usize,
                max as usize,
                HARDWS_MIN | HARDWS_MAX_DISABLE,
            )
        };
        if set != 0 {
            SET.store(min as usize, Relaxed);
            tracing::info!(
                minimum_mb = min >> 20,
                maximum_mb = max >> 20,
                physical_mb = physical >> 20,
                was_minimum_kb = was_min >> 10,
                was_maximum_kb = was_max >> 10,
                "memory: hard minimum working set set (SIMONE_KEEP_RESIDENT): Windows does not take pages below it \
                 out of the working set when the window loses the focus or is minimised; 0 turns this off"
            );
            return;
        }
        last_error = Some(std::io::Error::last_os_error());
    }
    tracing::warn!(
        error = %last_error.map(|e| e.to_string()).unwrap_or_default(),
        tried_mb = first >> 20,
        "memory: Windows refused a hard minimum working set (SIMONE_KEEP_RESIDENT); the working set is as it was"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    #[test]
    fn the_switch_is_on_unless_it_says_off() {
        assert_eq!(parse(None), Ok(Ask::Default));
        assert_eq!(parse(Some("")), Ok(Ask::Default));
        assert_eq!(parse(Some(" On ")), Ok(Ask::Default));
        assert_eq!(parse(Some("1")), Ok(Ask::Default));
        for off in ["0", "off", "OFF", "false", "no"] {
            assert_eq!(parse(Some(off)), Ok(Ask::Off), "{off}");
        }
        assert_eq!(parse(Some("8192")), Ok(Ask::Megabytes(8192)));
        for bad in ["255", "yes please", "-1", "9999999999"] {
            assert_eq!(parse(Some(bad)), Err(bad.to_owned()), "{bad}");
        }
    }

    #[test]
    fn the_default_target_is_a_third_of_the_memory() {
        assert_eq!(target(&Ask::Default, 32 * GIB), Some(32 * GIB / 3));
        assert_eq!(target(&Ask::Default, 16 * GIB), Some(16 * GIB / 3));
        assert_eq!(target(&Ask::Off, 32 * GIB), None);
        // Too little memory to hold anything.
        assert_eq!(target(&Ask::Default, 3 * GIB), None);
    }

    #[test]
    fn a_size_is_held_to_half_of_the_memory() {
        assert_eq!(target(&Ask::Megabytes(8192), 32 * GIB), Some(8 * GIB));
        assert_eq!(target(&Ask::Megabytes(30_000), 32 * GIB), Some(16 * GIB));
    }

    #[test]
    fn the_steps_halve_down_to_one_gibibyte() {
        assert_eq!(steps(8 * GIB), vec![8 * GIB, 4 * GIB, 2 * GIB, GIB]);
        assert_eq!(steps(3 * GIB), vec![3 * GIB, GIB + GIB / 2]);
        assert_eq!(steps(GIB), vec![GIB]);
        assert_eq!(steps(GIB / 2), vec![GIB / 2]);
    }
}
