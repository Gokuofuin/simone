//! Reads and writes of title memory from a thread of ours that may find it
//! gone: the system copies the bytes, and a page that is not there (an
//! object the title freed at its end) is an answer, not a fault.

use std::ffi::c_void;

use windows_sys::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Fills `out` from the memory at `address`. `false` (and `out` as it
/// was, or partly filled) if any of it is not readable.
pub fn peek(address: usize, out: &mut [u8]) -> bool {
    let mut read = 0usize;
    // SAFETY: `out` is ours for its length; the system checks `address`.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const c_void,
            out.as_mut_ptr().cast(),
            out.len(),
            &mut read,
        )
    };
    ok != 0 && read == out.len()
}

/// Writes `bytes` to the memory at `address`. `false` if any of it is
/// not writable.
///
/// # Safety
/// If `address..address + bytes.len()` is mapped and writable, it is
/// memory whose owner takes these bytes at any time (a flag another thread
/// polls), not memory of Rust objects.
pub unsafe fn poke(address: usize, bytes: &[u8]) -> bool {
    let mut written = 0usize;
    // SAFETY: `bytes` is ours for its length; the system checks `address`, and the caller
    // answers for what is there.
    let ok = unsafe {
        WriteProcessMemory(
            GetCurrentProcess(),
            address as *const c_void,
            bytes.as_ptr().cast(),
            bytes.len(),
            &mut written,
        )
    };
    ok != 0 && written == bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peek_reads_mapped_memory_and_refuses_memory_that_is_not_there() {
        let here = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let mut out = [0u8; 8];
        assert!(peek(here.as_ptr() as usize, &mut out));
        assert_eq!(out, here);
        // The first 64 KiB of the address space are never mapped.
        assert!(!peek(0x1000, &mut out));
        assert_eq!(out, here, "a refused read leaves the buffer");
    }

    #[test]
    fn a_poke_writes_mapped_memory_and_refuses_memory_that_is_not_there() {
        let cell = std::cell::UnsafeCell::new([0u8; 4]);
        // SAFETY: the cell's own bytes, with no reference to them alive.
        assert!(unsafe { poke(cell.get() as usize, &[9, 8, 7, 6]) });
        assert_eq!(cell.into_inner(), [9, 8, 7, 6]);
        // SAFETY: nothing is mapped there, so nothing is written.
        assert!(!unsafe { poke(0x1000, &[1]) });
    }
}
