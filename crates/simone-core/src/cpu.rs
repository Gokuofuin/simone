//! How many processors this process may use.
//!
//! `std::thread::available_parallelism`, `GetSystemInfo` and
//! `GetActiveProcessorCount` all count the processors of the machine on
//! Windows, not those of the process's affinity mask (measured on Windows 10
//! with Rust 1.98.1: all three said 12 after the mask was set to 8
//! processors). A pool sized from them is too big once
//! `SIMONE_CPU_RESERVE` (or a launcher's `start /affinity`) has taken
//! processors away from the process. Every pool of ours takes its size from
//! [`usable_processors`] instead.

/// The processors of a process, by its affinity mask and the machine's
/// (`GetProcessAffinityMask`): the bits of `process` if it is a part of
/// `system`, else `machine` (no restriction, or processors in more than one
/// group, where the mask of one group says too little).
pub fn usable_from(process: u64, system: u64, machine: usize) -> usize {
    let process = process & system;
    if process == 0 || process == system {
        return machine.max(1);
    }
    process.count_ones() as usize
}

/// What a process with a restricted affinity mask is told about its
/// processors (`GetSystemInfo`, `GetActiveProcessorCount`): the mask and
/// the count of the processors it may use. `None` if the mask is not a
/// restriction (all the machine's processors of the group, or none that the
/// machine has).
pub fn restricted_view(process: u64, system: u64) -> Option<(u64, u32)> {
    let mask = process & system;
    (mask != 0 && mask != system).then(|| (mask, mask.count_ones()))
}

/// The processors of the title while the processor split is on
/// (`SIMONE_CPU_SPLIT`, [`set_title_view`]); 0: no split.
static TITLE_VIEW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The processor split is on (`SIMONE_CPU_SPLIT`): the process keeps the
/// machine's processors in its affinity mask, and `mask` names the ones the
/// title and the pools of ours are to count and to run on. From now on
/// [`affinity_masks`] answers with them, so that every count is what it is
/// with the hard mask of `SIMONE_CPU_RESERVE`.
pub fn set_title_view(mask: u64) {
    TITLE_VIEW.store(mask, std::sync::atomic::Ordering::Relaxed);
}

/// The title's processors with the processor split on ([`set_title_view`]),
/// else 0.
pub fn title_view() -> u64 {
    TITLE_VIEW.load(std::sync::atomic::Ordering::Relaxed)
}

/// The processors of the process's mask `process` that count with the
/// title's `view`: those of both, or `process` as it is with no view (0)
/// or with a view that names none of them.
pub fn viewed(process: u64, view: u64) -> u64 {
    match process & view {
        0 => process,
        both => both,
    }
}

/// The affinity mask of this process and of the machine's first group, if
/// the host tells. With the processor split on ([`set_title_view`]) the
/// first is the title's part of the process's mask.
pub fn affinity_masks() -> Option<(u64, u64)> {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> isize;
            fn GetProcessAffinityMask(process: isize, mask: *mut usize, system: *mut usize) -> i32;
        }
        let (mut process, mut system) = (0usize, 0usize);
        // SAFETY: plain calls with the pseudo handle of this process and valid out pointers.
        let told =
            unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) };
        (told != 0).then_some((viewed(process as u64, title_view()), system as u64))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// The processors this process may run on now: what the pools of ours are
/// sized from. Read at each call (the mask can change at the start of a run,
/// see `SIMONE_CPU_RESERVE`), so call it when a pool starts, not before.
pub fn usable_processors() -> usize {
    let machine = std::thread::available_parallelism().map_or(4, |n| n.get());
    match affinity_masks() {
        Some((process, system)) => usable_from(process, system, machine),
        None => machine,
    }
}

#[cfg(test)]
mod tests {
    use super::usable_from;

    #[test]
    fn no_restriction_counts_the_machine() {
        assert_eq!(usable_from(0xfff, 0xfff, 12), 12);
        // More than 64 processors: the first group's mask is all ones, the machine has more.
        assert_eq!(usable_from(u64::MAX, u64::MAX, 96), 96);
    }

    #[test]
    fn a_restricted_mask_counts_its_bits() {
        assert_eq!(usable_from(0xff, 0xfff, 12), 8);
        assert_eq!(usable_from(0x0f0, 0xfff, 12), 4);
        // Bits the machine does not have are not counted.
        assert_eq!(usable_from(0xff00, 0xfff, 12), 4);
    }

    #[test]
    fn restricted_view_only_for_a_restriction() {
        assert_eq!(super::restricted_view(0xfff, 0xfff), None);
        assert_eq!(super::restricted_view(0, 0xfff), None);
        assert_eq!(super::restricted_view(0xf000, 0xfff), None);
        assert_eq!(super::restricted_view(0xff, 0xfff), Some((0xff, 8)));
        assert_eq!(super::restricted_view(0x0fff_00ff, 0xfff), Some((0xff, 8)));
    }

    /// The processor split: the process keeps all twelve processors, and the
    /// counts are those of the ten that the title has.
    #[test]
    fn a_title_view_narrows_the_process_s_mask_for_the_counts() {
        use super::viewed;
        // No split: the mask as it is.
        assert_eq!(viewed(0xfff, 0), 0xfff);
        // The split of a six-core processor with one core left out.
        assert_eq!(viewed(0xfff, 0x3ff), 0x3ff);
        assert_eq!(usable_from(viewed(0xfff, 0x3ff), 0xfff, 12), 10);
        assert_eq!(
            super::restricted_view(viewed(0xfff, 0x3ff), 0xfff),
            Some((0x3ff, 10))
        );
        // A process that a launcher narrowed keeps only what it has.
        assert_eq!(viewed(0x0ff, 0x3ff), 0x0ff);
        // A view that names none of the process's processors is not used.
        assert_eq!(viewed(0x00f, 0x3f0), 0x00f);
    }

    #[test]
    fn an_empty_mask_is_not_trusted() {
        assert_eq!(usable_from(0, 0xfff, 12), 12);
        assert_eq!(usable_from(0xf000, 0xfff, 12), 12);
        assert_eq!(usable_from(0xff, 0xfff, 0), 8);
        assert_eq!(usable_from(0, 0, 0), 1);
    }
}
