//! The processor time of the replay jobs for each draw, the time of the reads
//! of title memory in place, and counts of the buffers that the title writes.
//!
//! `SIMONE_REPLAY_COST=1` (a measurement tool, off by default): each replay
//! job (`crate::list::deferred`) is timed with the processor time of its
//! thread (`QueryThreadCycleTime`: the time the thread waits for a processor
//! is not in it), and the 5 s report gets one line with the sum, the draws
//! and dispatches made in the same time, and the microseconds for each.
//! Whole-frame time cannot show a change of the replay cost on a full PC;
//! this number can.
//!
//! Each read of title memory in place (`crate::safecopy`) is timed too (the
//! time stamp counter around the copy). A second line gives the copies, their
//! bytes and their time by size, and the copies of more than 64 KiB by who
//! made them ([`Who`]).
//!
//! A third line counts the closes of write locks on buffer objects and taken
//! buffers (`crate::wcheap`) and the uploads they make (`crate::shadow`): the
//! bytes of the buffers against the bytes the locks named, and the uploads of
//! a buffer that had an upload waiting. A fourth line holds each upload
//! against the last upload of the same buffer, by 4 KiB block ([`compare`]):
//! how many of the bytes that go up are the bytes that went up before.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// The tool, with when it started.
struct Tool {
    started: Instant,
    /// The time stamp counter at `started`.
    ticks: u64,
}

/// Whether `SIMONE_REPLAY_COST` with `value` asks for the cost lines.
fn parse_cost(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|v| {
        v == "1"
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
    })
}

fn tool() -> Option<&'static Tool> {
    static TOOL: OnceLock<Option<Tool>> = OnceLock::new();
    TOOL.get_or_init(|| {
        if !parse_cost(std::env::var("SIMONE_REPLAY_COST").ok().as_deref()) {
            return None;
        }
        tracing::info!(
            "SIMONE_REPLAY_COST: the processor time of the replay jobs for each draw, the reads of title memory in \
             place and the buffers that the title writes are in the report (a measurement tool)"
        );
        Some(Tool {
            started: Instant::now(),
            ticks: ticks(),
        })
    })
    .as_ref()
}

/// Whether the tool is on: a caller with more to do than a count asks first.
#[inline]
pub(crate) fn on() -> bool {
    tool().is_some()
}

#[inline]
pub(crate) fn ticks() -> u64 {
    // SAFETY: reads the time stamp counter.
    #[allow(unused_unsafe)]
    unsafe {
        core::arch::x86_64::_rdtsc()
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryThreadCycleTime(thread: *mut core::ffi::c_void, cycles: *mut u64) -> i32;
}

/// The processor time of the calling thread so far, in ticks.
pub(crate) fn thread_ticks() -> u64 {
    let mut cycles = 0u64;
    // SAFETY: the calling thread's pseudo handle and a valid out pointer.
    unsafe {
        QueryThreadCycleTime(
            windows_sys::Win32::System::Threading::GetCurrentThread(),
            &mut cycles,
        )
    };
    cycles
}

/// The processor time of the jobs since the last report, in ticks, and the
/// jobs.
static JOB_TICKS: AtomicU64 = AtomicU64::new(0);
static JOBS: AtomicU64 = AtomicU64::new(0);

/// A job that is being timed: the thread's ticks at its start.
pub(crate) struct Timed(u64);

/// A replay job starts on this thread. None with the tool off.
#[inline]
pub(crate) fn begin() -> Option<Timed> {
    tool()?;
    Some(Timed(thread_ticks()))
}

/// The job that [`begin`] timed is done.
#[inline]
pub(crate) fn end(timed: Option<Timed>) {
    let Some(timed) = timed else { return };
    JOB_TICKS.fetch_add(thread_ticks().saturating_sub(timed.0), Relaxed);
    JOBS.fetch_add(1, Relaxed);
}

/// The draws, the dispatches and the time at the last report.
static LAST_REPORT: Mutex<Option<(u64, u64, Instant)>> = Mutex::new(None);

/// The sizes the reads in place are counted by: up to each of these bytes,
/// and more.
const SIZES: [usize; 5] = [64, 256, 1024, 4096, 65536];
const SIZE_NAMES: [&str; 6] = [
    "to 64 B",
    "to 256 B",
    "to 1 KiB",
    "to 4 KiB",
    "to 64 KiB",
    "more",
];

/// Who makes a read of title memory in place (the reads of more than 64 KiB
/// are counted by it).
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Who {
    /// The upload of a buffer object or a taken buffer (`crate::shadow`).
    Written = 1,
    /// The feed of the title's graphics heap (`crate::heapfeed`).
    Feed = 2,
    /// This tool's own read ([`uploaded`]).
    Tool = 3,
}
/// No one said who reads.
const NO_ONE: u8 = 0;
const WHOS: usize = 4;
const WHO_NAMES: [&str; WHOS] = [
    "others",
    "uploads of written buffers",
    "the heap feed",
    "this tool",
];

thread_local! {
    /// Who makes the reads in place on this thread now.
    static WHO: std::cell::Cell<u8> = const { std::cell::Cell::new(NO_ONE) };
}

/// While it lives, the reads in place on this thread are `who`'s.
pub(crate) struct Reading(u8);

impl Drop for Reading {
    fn drop(&mut self) {
        WHO.set(self.0);
    }
}

/// The reads in place on this thread are `who`'s until what it returns is
/// dropped. None with the tool off.
#[inline]
pub(crate) fn reading(who: Who) -> Option<Reading> {
    tool()?;
    Some(Reading(WHO.replace(who as u8)))
}

/// The reads in place by size: copies, bytes, ticks.
static COPIES: [[AtomicU64; 3]; 6] = [const { [const { AtomicU64::new(0) }; 3] }; 6];
/// Those of more than 64 KiB by [`Who`]: copies, bytes, ticks.
static LARGE: [[AtomicU64; 3]; WHOS] = [const { [const { AtomicU64::new(0) }; 3] }; WHOS];
/// The reads in place that took too long to be the copy alone (the thread
/// lost its processor in it): left out of [`COPIES`].
static LONG: AtomicU64 = AtomicU64::new(0);

/// The place of a copy of `len` bytes in [`SIZES`].
fn size_class(len: usize) -> usize {
    SIZES
        .iter()
        .position(|&most| len <= most)
        .unwrap_or(SIZES.len())
}

/// The most ticks a copy of `len` bytes takes when its thread keeps the
/// processor: some 30 us and 2 ns for each byte at 3.5 GHz.
fn long_after(len: usize) -> u64 {
    100_000 + 8 * len as u64
}

/// A read in place that is being timed: the ticks at its start.
pub(crate) struct TimedCopy(u64);

/// A read of title memory in place starts. None with the tool off.
#[inline]
pub(crate) fn copy_begin() -> Option<TimedCopy> {
    tool()?;
    Some(TimedCopy(ticks()))
}

/// The read of `len` bytes that [`copy_begin`] timed is done.
#[inline]
pub(crate) fn copy_end(timed: Option<TimedCopy>, len: usize) {
    let Some(timed) = timed else { return };
    let took = ticks().saturating_sub(timed.0);
    if took > long_after(len) {
        LONG.fetch_add(1, Relaxed);
        return;
    }
    let class = size_class(len);
    let add = |c: &[AtomicU64; 3]| {
        c[0].fetch_add(1, Relaxed);
        c[1].fetch_add(len as u64, Relaxed);
        c[2].fetch_add(took, Relaxed);
    };
    add(&COPIES[class]);
    if class == SIZES.len() {
        add(&LARGE[usize::from(WHO.get()).min(WHOS - 1)]);
    }
}

/// The kind of buffer a write lock closed on.
#[derive(Clone, Copy)]
pub(crate) enum Written {
    Object = 0,
    Taken = 1,
}
const KIND_NAMES: [&str; 2] = ["buffer objects", "taken buffers"];

/// Of the closes of one kind: closes, the bytes of their buffers, the bytes
/// their locks named, the closes whose lock named the whole buffer.
const CLOSES: usize = 4;
/// Of the uploads: uploads, their bytes, those of a buffer that had an upload
/// waiting already (the bytes of the earlier one never show), their bytes,
/// the submissions that took uploads.
const UPLOADS: usize = 5;
/// The closes of buffer objects, those of taken buffers, the uploads.
static WRITTEN: [AtomicU64; 2 * CLOSES + UPLOADS] =
    [const { AtomicU64::new(0) }; 2 * CLOSES + UPLOADS];

/// A write lock that named `locked` bytes closed on a buffer of `whole`
/// bytes. Counted with the tool on.
#[inline]
pub(crate) fn close_counted(kind: Written, whole: usize, locked: usize) {
    if tool().is_none() {
        return;
    }
    let at = kind as usize * CLOSES;
    WRITTEN[at].fetch_add(1, Relaxed);
    WRITTEN[at + 1].fetch_add(whole as u64, Relaxed);
    WRITTEN[at + 2].fetch_add(locked.min(whole) as u64, Relaxed);
    WRITTEN[at + 3].fetch_add(u64::from(locked >= whole), Relaxed);
}

/// A submission took `uploads` waiting uploads. Counted with the tool on.
#[inline]
pub(crate) fn uploads_taken(uploads: usize) {
    if uploads > 0 && tool().is_some() {
        WRITTEN[2 * CLOSES + 4].fetch_add(1, Relaxed);
    }
}

/// The block of the compare with the last upload.
const BLOCK: usize = 4096;
/// The most buffers whose last upload is kept (their sums: 8 bytes for each
/// block). At the limit all are forgotten.
const KEPT_MOST: usize = 20_000;

/// The sums of the blocks of the last upload of each buffer, by its key: a
/// number that no other buffer has had ([`uploaded`]).
static KEPT: Mutex<Option<HashMap<u64, Vec<u64>>>> = Mutex::new(None);

/// Keeps the block sums `now` of an upload of `len` bytes as the last upload
/// of the buffer `key`, and gives what the upload has in common with the
/// last upload of that buffer before it ([`compare`]). None: `kept` has no
/// upload of the buffer. With `most` buffers kept, all are forgotten first.
fn held_against_last(
    kept: &mut HashMap<u64, Vec<u64>>,
    key: u64,
    now: Vec<u64>,
    len: usize,
    most: usize,
) -> Option<(u64, u64)> {
    let common = kept.get(&key).map(|last| compare(last, &now, len));
    if kept.len() >= most {
        kept.clear();
    }
    kept.insert(key, now);
    common
}

/// Of the uploads of one kind held against the last upload of the same
/// buffer: uploads, their bytes, those with the same bytes in every block,
/// their bytes, the bytes in blocks with the same bytes, the bytes behind
/// the last block that differs, the uploads with no last upload.
const COMPARED: usize = 7;
static AGAINST_LAST: [[AtomicU64; COMPARED]; 2] =
    [const { [const { AtomicU64::new(0) }; COMPARED] }; 2];

/// A sum of the bytes of one block (not for keeping: for this compare only).
fn sum(block: &[u8]) -> u64 {
    let mut h = 0x9e37_79b9_7f4a_7c15u64 ^ block.len() as u64;
    let mut words = block.chunks_exact(8);
    for w in &mut words {
        let w = u64::from_le_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]);
        h = (h.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    for &b in words.remainder() {
        h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    h
}

/// The sums of the [`BLOCK`]s of `bytes`.
fn sums(bytes: &[u8]) -> Vec<u64> {
    bytes.chunks(BLOCK).map(sum).collect()
}

/// What an upload of `len` bytes with the block sums `now` has in common with
/// the upload before it with the sums `last`: the bytes in blocks with the
/// same sum, and the bytes behind the last block that differs. Another
/// number of blocks: nothing in common.
fn compare(last: &[u64], now: &[u64], len: usize) -> (u64, u64) {
    if last.len() != now.len() {
        return (0, 0);
    }
    let bytes_of = |block: usize| (len - block * BLOCK).min(BLOCK) as u64;
    let mut same = 0;
    let mut differs_last = None;
    for (i, (a, b)) in last.iter().zip(now).enumerate() {
        if a == b {
            same += bytes_of(i);
        } else {
            differs_last = Some(i);
        }
    }
    let behind = match differs_last {
        None => len as u64,
        Some(i) => (len - (i * BLOCK + bytes_of(i) as usize)) as u64,
    };
    (same, behind)
}

/// An upload of a written buffer was queued: `bytes` are the bytes of the
/// buffer `key`, read again for this count, and `again` says that the buffer
/// had an upload waiting already. `key` is a number that no other buffer has
/// had, in the whole run. The address of the buffer's copy is no such
/// number: a copy let go and another made can share it, and the new buffer
/// would be held against the last upload of the dead one. Call with the
/// tool on only ([`on`]).
pub(crate) fn uploaded(kind: Written, key: u64, bytes: &[u8], again: bool) {
    let at = 2 * CLOSES;
    WRITTEN[at].fetch_add(1, Relaxed);
    WRITTEN[at + 1].fetch_add(bytes.len() as u64, Relaxed);
    if again {
        WRITTEN[at + 2].fetch_add(1, Relaxed);
        WRITTEN[at + 3].fetch_add(bytes.len() as u64, Relaxed);
    }
    let now = sums(bytes);
    let c = &AGAINST_LAST[kind as usize];
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let kept = kept.get_or_insert_with(HashMap::new);
    match held_against_last(kept, key, now, bytes.len(), KEPT_MOST) {
        Some((same, behind)) => {
            c[0].fetch_add(1, Relaxed);
            c[1].fetch_add(bytes.len() as u64, Relaxed);
            if same == bytes.len() as u64 {
                c[2].fetch_add(1, Relaxed);
                c[3].fetch_add(same, Relaxed);
            }
            c[4].fetch_add(same, Relaxed);
            c[5].fetch_add(behind, Relaxed);
        }
        None => {
            c[6].fetch_add(1, Relaxed);
        }
    }
}

/// Microseconds for each of `n` things in `ticks` ticks, at `rate` ticks a
/// nanosecond. 0 with nothing counted.
fn us_each(ticks: u64, n: u64, rate: f64) -> f64 {
    if n == 0 || rate <= 0.0 {
        return 0.0;
    }
    ticks as f64 / rate / 1e3 / n as f64
}

/// `ticks` in microseconds at `rate` ticks a nanosecond.
fn us(ticks: u64, rate: f64) -> f64 {
    if rate > 0.0 {
        ticks as f64 / rate / 1e3
    } else {
        0.0
    }
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / 1e6
}

/// The line of the reads in place, from the counts by size and of the large
/// ones by who (copies, bytes, ticks). None with no copy.
fn copies_part(
    counts: &[[u64; 3]; 6],
    large: &[[u64; 3]; WHOS],
    long: u64,
    rate: f64,
) -> Option<String> {
    let all = counts.iter().fold([0u64; 3], |sum, c| {
        [sum[0] + c[0], sum[1] + c[1], sum[2] + c[2]]
    });
    if all[0] == 0 && long == 0 {
        return None;
    }
    let one = |name: &str, c: &[u64; 3]| {
        format!(
            "{name}: {} copies, {} bytes, {:.0} us ({:.0} ns each)",
            c[0],
            c[1],
            us(c[2], rate),
            us(c[2], rate) * 1e3 / c[0] as f64
        )
    };
    let sizes: Vec<String> = counts
        .iter()
        .zip(SIZE_NAMES)
        .filter(|(c, _)| c[0] > 0)
        .map(|(c, name)| one(name, c))
        .collect();
    let whos: Vec<String> = large
        .iter()
        .zip(WHO_NAMES)
        .filter(|(c, _)| c[0] > 0)
        .map(|(c, name)| one(name, c))
        .collect();
    Some(format!(
        "{} copies, {} bytes, {:.0} us ({:.0} ns each); {}; {long} long copies left out; of those of more than 64 \
         KiB, by {}",
        all[0],
        all[1],
        us(all[2], rate),
        us(all[2], rate) * 1e3 / all[0].max(1) as f64,
        sizes.join("; "),
        if whos.is_empty() {
            "no one".to_owned()
        } else {
            whos.join("; ")
        }
    ))
}

/// The line of the written buffers. None with nothing counted.
fn written_part(c: &[u64; 2 * CLOSES + UPLOADS]) -> Option<String> {
    if c.iter().all(|&n| n == 0) {
        return None;
    }
    let closes = |name: &str, c: &[u64]| {
        format!(
            "{} closes of {name} ({:.1} MB in the buffers, {:.1} MB in the locks, {} locks of a whole buffer)",
            c[0],
            mb(c[1]),
            mb(c[2]),
            c[3]
        )
    };
    let u = &c[2 * CLOSES..];
    Some(format!(
        "{}; {}; {} uploads ({:.1} MB), of them {} ({:.1} MB) of a buffer that had an upload waiting; {} submissions \
         took uploads",
        closes(KIND_NAMES[0], &c[..CLOSES]),
        closes(KIND_NAMES[1], &c[CLOSES..2 * CLOSES]),
        u[0],
        mb(u[1]),
        u[2],
        mb(u[3]),
        u[4]
    ))
}

/// One kind's part of the line of the uploads against their last upload.
/// None with nothing counted.
fn against_last_part(name: &str, c: &[u64; COMPARED]) -> Option<String> {
    if c.iter().all(|&n| n == 0) {
        return None;
    }
    Some(format!(
        "{name}: {} uploads ({:.1} MB) of a buffer that went up before, {} ({:.1} MB) with the same bytes, {:.1} MB \
         in 4 KiB blocks with the same bytes, {:.1} MB behind the last block that differs, {} first uploads",
        c[0],
        mb(c[1]),
        c[2],
        mb(c[3]),
        mb(c[4]),
        mb(c[5]),
        c[6]
    ))
}

/// The cost lines of the report, with the tool on.
pub(crate) fn line() {
    let Some(tool) = tool() else { return };
    let now = Instant::now();
    let (drawn, dispatched) = (crate::draw::drawn(), crate::draw::dispatched());
    let last = LAST_REPORT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace((drawn, dispatched, now));
    let job_ticks = JOB_TICKS.swap(0, Relaxed);
    let jobs = JOBS.swap(0, Relaxed);
    // Ticks a nanosecond, over the whole run so far.
    let ns = tool.started.elapsed().as_nanos() as f64;
    let rate = if ns > 0.0 {
        ticks().wrapping_sub(tool.ticks) as f64 / ns
    } else {
        0.0
    };
    // (The first report only starts the count of the draws.)
    if let Some((drawn_before, dispatched_before, at)) = last {
        let (draws, dispatches) = (
            drawn.saturating_sub(drawn_before),
            dispatched.saturating_sub(dispatched_before),
        );
        tracing::info!(
            "replay cost (SIMONE_REPLAY_COST): {:.2} us for each draw or dispatch ({:.1} ms of processor time in \
             {jobs} jobs, {draws} draws, {dispatches} dispatches, {:.2} s)",
            us_each(job_ticks, draws + dispatches, rate),
            us(job_ticks, rate) / 1e3,
            now.duration_since(at).as_secs_f64()
        );
    }
    let counts = COPIES
        .each_ref()
        .map(|c| c.each_ref().map(|n| n.swap(0, Relaxed)));
    let large = LARGE
        .each_ref()
        .map(|c| c.each_ref().map(|n| n.swap(0, Relaxed)));
    if let Some(text) = copies_part(&counts, &large, LONG.swap(0, Relaxed), rate) {
        tracing::info!("replay cost, reads of title memory in place: {text}");
    }
    let written = WRITTEN.each_ref().map(|n| n.swap(0, Relaxed));
    if let Some(text) = written_part(&written) {
        tracing::info!("replay cost, buffers that the title wrote: {text}");
    }
    let against: Vec<String> = AGAINST_LAST
        .iter()
        .zip(KIND_NAMES)
        .filter_map(|(c, name)| against_last_part(name, &c.each_ref().map(|n| n.swap(0, Relaxed))))
        .collect();
    if !against.is_empty() {
        tracing::info!(
            "replay cost, uploads against the last upload of the same buffer: {}",
            against.join(" | ")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cost_line_is_asked_for_by_a_yes_only() {
        for yes in ["1", "on", "TRUE", " yes "] {
            assert!(parse_cost(Some(yes)), "{yes}");
        }
        for no in ["", "0", "off", "2"] {
            assert!(!parse_cost(Some(no)), "{no}");
        }
        assert!(!parse_cost(None));
    }

    #[test]
    fn the_cost_of_each_is_the_time_of_the_ticks_over_the_count() {
        // 3 ticks a nanosecond: 6,000,000 ticks are 2 ms, for 100 draws 20 us each.
        assert!((us_each(6_000_000, 100, 3.0) - 20.0).abs() < 1e-9);
        assert_eq!(us_each(6_000_000, 0, 3.0), 0.0);
        assert_eq!(us_each(6_000_000, 100, 0.0), 0.0);
        assert!((us(9_000, 3.0) - 3.0).abs() < 1e-9);
        assert_eq!(us(9_000, 0.0), 0.0);
    }

    #[test]
    fn a_copy_counts_in_the_class_of_its_size() {
        let classes = [0, 64, 65, 256, 257, 4096, 65536, 65537].map(size_class);
        assert_eq!(classes, [0, 0, 1, 1, 2, 3, 4, 5]);
        assert!(long_after(0) < long_after(4096));
    }

    #[test]
    fn the_line_of_the_copies_gives_the_sums_each_size_and_who_made_the_large_ones() {
        let mut counts = [[0u64; 3]; 6];
        counts[0] = [10, 400, 3_000];
        counts[5] = [5, 2_500_000, 6_000];
        let mut large = [[0u64; 3]; WHOS];
        large[Who::Written as usize] = [4, 2_000_000, 4_800];
        large[Who::Feed as usize] = [1, 500_000, 1_200];
        // 3 ticks a nanosecond: 9,000 ticks are 3 us.
        let text = copies_part(&counts, &large, 2, 3.0).unwrap();
        assert!(
            text.starts_with("15 copies, 2500400 bytes, 3 us (200 ns each); "),
            "{text}"
        );
        assert!(
            text.contains("to 64 B: 10 copies, 400 bytes, 1 us (100 ns each)"),
            "{text}"
        );
        assert!(!text.contains("to 256 B"), "{text}");
        assert!(text.contains("2 long copies left out"), "{text}");
        assert!(
            text.ends_with(
                "by uploads of written buffers: 4 copies, 2000000 bytes, 2 us (400 ns each); the heap feed: 1 \
                 copies, 500000 bytes, 0 us (400 ns each)"
            ),
            "{text}"
        );
        assert_eq!(copies_part(&[[0; 3]; 6], &large, 0, 3.0), None);
    }

    #[test]
    fn the_line_of_the_written_buffers_gives_the_closes_and_the_uploads() {
        let mut counts = [0u64; 2 * CLOSES + UPLOADS];
        counts[..CLOSES].copy_from_slice(&[10, 4_000_000, 500_000, 1]);
        counts[CLOSES..2 * CLOSES].copy_from_slice(&[3, 300_000, 300_000, 3]);
        counts[2 * CLOSES..].copy_from_slice(&[5, 2_000_000, 2, 800_000, 4]);
        let text = written_part(&counts).unwrap();
        assert!(
            text.starts_with(
                "10 closes of buffer objects (4.0 MB in the buffers, 0.5 MB in the locks, 1 locks of a whole buffer); \
                 3 closes of taken buffers (0.3 MB in the buffers, 0.3 MB in the locks, 3 locks of a whole buffer); "
            ),
            "{text}"
        );
        assert!(
            text.ends_with(
                "5 uploads (2.0 MB), of them 2 (0.8 MB) of a buffer that had an upload waiting; 4 submissions took \
                 uploads"
            ),
            "{text}"
        );
        assert_eq!(written_part(&[0; 2 * CLOSES + UPLOADS]), None);
    }

    #[test]
    fn the_sums_of_the_blocks_tell_bytes_that_differ() {
        let mut bytes: Vec<u8> = (0..3 * BLOCK + 100)
            .map(|i| (i * 7 + i / 251) as u8)
            .collect();
        let before = sums(&bytes);
        assert_eq!(before.len(), 4);
        assert_eq!(sums(&bytes), before);
        // One byte of the second block, then the last byte of all.
        bytes[BLOCK + 5] ^= 1;
        let one = sums(&bytes);
        assert_eq!(
            (0..4).filter(|&i| one[i] != before[i]).collect::<Vec<_>>(),
            [1]
        );
        *bytes.last_mut().unwrap() ^= 0x80;
        let two = sums(&bytes);
        assert_eq!(
            (0..4).filter(|&i| two[i] != before[i]).collect::<Vec<_>>(),
            [1, 3]
        );
        // The same bytes at another length are another block.
        assert_ne!(sum(&[0u8; 16]), sum(&[0u8; 17]));
        assert!(sums(&[]).is_empty());
    }

    #[test]
    fn an_upload_is_held_against_the_one_before_by_block() {
        let len = 3 * BLOCK + 100;
        let last = [1u64, 2, 3, 4];
        // The same bytes: all in common, all behind "the last block that differs".
        assert_eq!(compare(&last, &last, len), (len as u64, len as u64));
        // The second block differs: three blocks in common, two behind it.
        assert_eq!(
            compare(&last, &[1, 9, 3, 4], len),
            ((2 * BLOCK + 100) as u64, (BLOCK + 100) as u64)
        );
        // The last (short) block differs: nothing behind it.
        assert_eq!(compare(&last, &[1, 2, 3, 9], len), ((3 * BLOCK) as u64, 0));
        // The first differs only.
        assert_eq!(
            compare(&last, &[9, 2, 3, 4], len),
            ((2 * BLOCK + 100) as u64, (2 * BLOCK + 100) as u64)
        );
        // Another number of blocks: another buffer at the same place.
        assert_eq!(compare(&last, &[1, 2, 3], 3 * BLOCK), (0, 0));
    }

    #[test]
    fn an_upload_is_held_against_the_last_upload_of_its_own_buffer_only() {
        let bytes = vec![5u8; 2 * BLOCK];
        let all = (2 * BLOCK) as u64;
        let mut kept = HashMap::new();
        // The first upload of a buffer has no upload before it.
        assert_eq!(
            held_against_last(&mut kept, 1, sums(&bytes), bytes.len(), 10),
            None
        );
        // The next upload of the same buffer is held against it.
        assert_eq!(
            held_against_last(&mut kept, 1, sums(&bytes), bytes.len(), 10),
            Some((all, all))
        );
        // Another buffer with the same bytes is a first upload, also when it
        // stands where the first buffer stood: its key is its own number.
        assert_eq!(
            held_against_last(&mut kept, 2, sums(&bytes), bytes.len(), 10),
            None
        );
        // The last upload is the one kept: the second block changes, then stays.
        let mut changed = bytes.clone();
        changed[BLOCK] ^= 1;
        assert_eq!(
            held_against_last(&mut kept, 1, sums(&changed), changed.len(), 10),
            Some((BLOCK as u64, 0))
        );
        assert_eq!(
            held_against_last(&mut kept, 1, sums(&changed), changed.len(), 10),
            Some((all, all))
        );
        assert_eq!(kept.len(), 2);
        // At the limit all are forgotten: the memory of the sums has a bound.
        let mut kept = HashMap::new();
        for key in 0..3 {
            assert_eq!(held_against_last(&mut kept, key, vec![key], 1, 3), None);
        }
        assert_eq!(kept.len(), 3);
        assert_eq!(held_against_last(&mut kept, 3, vec![3], 1, 3), None);
        assert_eq!(kept.len(), 1);
        assert_eq!(held_against_last(&mut kept, 0, vec![0], 1, 3), None);
    }

    #[test]
    fn the_line_against_the_last_upload_gives_what_was_the_same() {
        let text = against_last_part(
            "buffer objects",
            &[8, 4_000_000, 2, 1_000_000, 2_500_000, 1_200_000, 3],
        )
        .unwrap();
        assert_eq!(
            text,
            "buffer objects: 8 uploads (4.0 MB) of a buffer that went up before, 2 (1.0 MB) with the same bytes, 2.5 \
             MB in 4 KiB blocks with the same bytes, 1.2 MB behind the last block that differs, 3 first uploads"
        );
        assert_eq!(against_last_part("taken buffers", &[0; COMPARED]), None);
    }

    #[test]
    fn who_reads_is_set_for_the_life_of_the_note_and_put_back() {
        // (With the tool off no note is made: the tests set the cell as a note does.)
        WHO.set(NO_ONE);
        {
            let _outer = Reading(WHO.replace(Who::Written as u8));
            assert_eq!(WHO.get(), Who::Written as u8);
            {
                let _inner = Reading(WHO.replace(Who::Tool as u8));
                assert_eq!(WHO.get(), Who::Tool as u8);
            }
            assert_eq!(WHO.get(), Who::Written as u8);
        }
        assert_eq!(WHO.get(), NO_ONE);
    }
}
