//! The title's graphics heap as one buffer in the card's memory, fed from
//! title memory at the moments the title states a range of it written.
//!
//! Title memory stays what the title reads and writes. The heap's title
//! buffer (the title's resource over its transient pool, frame heaps and
//! pools) gets one buffer in the card's memory, which shaders bind and
//! which is the layer's only copy of it (`crate::shadow`, the fed heap).
//! Its whole range goes up once when it is made ([`fill`]). After that the
//! title-side hooks call [`written`] with each range the title announces:
//! the bytes are taken from title memory into upload memory at once, on the
//! caller's thread, and a copy of them into the card buffer is queued.
//! Ahead of every host submission the copies queued so far go to the copy
//! queue (`crate::host`, `Host::copy_send`), and the submission's queue
//! waits for them (`Host::behind_copies`). Nothing comes back from the card
//! and nothing is compared: the card's own writes live in the card buffer
//! alone, and the ranges the card alone writes (the title's frame heaps 4
//! and 5, [`cards_own`]) are never a copy's destination.
//!
//! With `SIMONE_FEED_CVV=1` (off by default) and NVAPI CPU-visible card
//! memory (`SIMONE_CVV=1`), the card buffer lies in that memory, mapped
//! write-combined, and an announcement writes its bytes from title memory
//! straight into it, in the same section of the feed's lock: no upload
//! memory, no queued copy, no copy queue and no wait of the graphics queue
//! for it. The announcing thread ends with an `sfence` so that its bytes are
//! posted to the bus, and every submission does one before its lists are
//! sent ([`fence_direct`]). Nothing reads the mapping: the fed copy's
//! `data` stays null, and the check's model keeps its own bytes. See
//! [`Feed::queue`] for why this gives each submission the bytes the copy
//! queue gave it. Where such memory is not there the heap goes up as above.
//!
//! The feed knows nothing of the title's structures: the hooks turn the
//! title's calls into byte ranges.
//!
//! The feed's lock protects what the feed holds; upload memory is made with
//! no lock held, since every submission takes the lock, and the range it
//! was made for is worked out again under the lock before it is cut
//! (`Feed`).
//!
//! `SIMONE_HEAP_FEED=blocks` (default `lock`, [`blocks_gap`]): the fed heap
//! in blocks.
//! An announcing thread then reads no bytes, takes no lock of the feed's and
//! reads no clock: it notes the range (`at`, `len`, a number from [`SEQ`]) on
//! a list of its own ([`written_own`]). A send ([`take_for_send`]) takes the
//! feed's own copies and the notes numbered before it, joins the notes that
//! lie `SIMONE_HEAP_BLOCK_GAP` bytes apart or nearer into blocks, and reads
//! each block from title memory then ([`read_blocks`]), its copy after the
//! feed's. The bytes of a block are as new as the send, never older than
//! the announcement of a range in it. Not with `SIMONE_HEAP_CHECK=1`.
//!
//! Diagnostics builds, `SIMONE_HEAP_CHECK=1`: the feed keeps a model in
//! the PC's memory of every byte it queued, the first fill's included, and
//! at each flip ([`flipped`]) compares title memory with it over the heap's
//! range but the transient pool ([`transient_pool`]), whose pages of
//! contexts still recording differ rightly. A difference is a CPU write no
//! announcement carried; one in the card's own ranges is a CPU write where
//! the design has the CPU write nothing. And at each list's submission
//! ([`Reads`]) it compares title memory with the model over the ranges of
//! the heap the list's binds read, the transient pool's included: a
//! difference there is bytes a list is sent to read that had not gone up
//! as they are, announced after the list or written after their
//! announcement.
//!
//! Such a difference is one of three things, which the submission alone
//! cannot tell apart: bytes the title wrote for the list's frame and
//! announced only after the submission (the card is stale for the list);
//! bytes inside a wide view that no shader of the list reads; bytes the
//! title already wrote for a later frame, or a list submitted late (a part
//! a queue held behind a wait). So each differing range is said with the
//! list's host queue, whether it is a released part, how many frame-heap
//! flips lie between the recording of its binds and its submission, the
//! program whose bind asked and the runs of differing bytes in it (where in
//! a view they lie); and it is followed ([`Follow`]) to the announcements
//! that cover its runs afterwards: which announcement, before the list's
//! flight landed or by which flip, and whether it carried the bytes the
//! list was sent beside, or never within [`FOLLOW_FLIPS`] flips.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::{CopyClass, CopyRef};
use crate::shadow::Shadow;
use crate::staging::{Made, Piece, Staging, Want};

/// What the title's announcement was (for the counts only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A cache write-back of cached heap memory.
    WriteBack,
    /// The frame heaps' flip: what was allocated after the write-back job.
    Flip,
    /// A transient page released.
    TransientRelease,
    /// A kept transient page at a kick, up to its cursor.
    TransientKick,
    /// A transient page its context retired and still holds, at the enqueue
    /// of lists that read it.
    TransientRetired,
    /// The material constants pool.
    Material,
    /// The record pool.
    RecordPool,
    /// The instance lists a view's finish job fills (frame heap 5).
    InstanceLists,
    /// A write of the layer's own into title memory ([`layer_wrote`]).
    Layer,
}

#[cfg(feature = "diagnostics")]
impl Event {
    /// The announcement in words, for the check's lines.
    fn words(self) -> &'static str {
        match self {
            Event::WriteBack => "a cache write-back",
            Event::Flip => "the frame heaps' flip",
            Event::TransientRelease => "a transient release",
            Event::TransientKick => "a transient kick",
            Event::TransientRetired => "a retired transient page at an enqueue",
            Event::Material => "the material constants",
            Event::RecordPool => "the record pool",
            Event::InstanceLists => "a view's instance lists",
            Event::Layer => "a write of ours",
        }
    }
}

/// How many [`Event`]s there are.
const EVENTS: usize = 9;

/// Whether the title-side hooks are all in ([`hooked`]).
static HOOKED: AtomicBool = AtomicBool::new(false);

/// Whether the heap is not fed: said once, at the first ask for its title
/// buffer that finds it cannot be ([`feeding`], [`refused`]).
static NOT_FED: AtomicBool = AtomicBool::new(false);

/// The title-side hooks are all in: announcements will come. Without this
/// the heap is not fed.
pub fn hooked() {
    HOOKED.store(true, Ordering::Relaxed);
}

/// Whether the heap is fed here (or is to be, once its title buffer is
/// asked for): otherwise a hook has nothing to tell.
pub fn on() -> bool {
    HOOKED.load(Ordering::Relaxed) && !NOT_FED.load(Ordering::Acquire)
}

/// A title buffer `[start, start + len)` of the graphics heap is asked for
/// a copy (`crate::shadow`): whether the heap is fed. Says once why not.
pub(crate) fn feeding(start: u64, len: u64) -> bool {
    if NOT_FED.load(Ordering::Acquire) {
        return false;
    }
    if made() {
        return true;
    }
    if !HOOKED.load(Ordering::Relaxed) {
        refused(
            start,
            len,
            "the heap events' hooks, the title's statements that a range of the heap is written, are not all in \
             for this build (`apps/simone` `heap_events`)",
        );
        return false;
    }
    if !crate::titleviews::shown(start as usize, len as usize) {
        refused(start, len, "the runtime's views do not show all of its memory");
        return false;
    }
    true
}

/// The heap is not fed from now on, for `why`: each title buffer in it has
/// a host copy of its own, as other title memory (said once).
pub(crate) fn refused(start: u64, len: u64, why: &str) {
    if !NOT_FED.swap(true, Ordering::AcqRel) {
        tracing::warn!("the title's graphics heap {start:#x}+{len:#x} is not fed, its buffers have host copies of their own: {why}");
    }
}

/// Whether the card buffer is made ([`fill`]).
pub(crate) fn made() -> bool {
    RANGE[1].load(Ordering::Acquire) != 0
}

/// A title buffer `[start, start + len)` of the graphics heap that the fed
/// heap does not hold has a host copy of its own beside it (said once: the
/// heap has one title buffer over all of it, and that is what is fed).
pub(crate) fn beside(start: u64, len: u64) {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::warn!(
            "the title's graphics heap: a title buffer {start:#x}+{len:#x} outside the fed heap's range has a host copy of its own (said once)"
        )
    });
}

/// A named part of the heap's title memory, `[from, to)`, for the check's
/// report ([`regions`]).
#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub name: &'static str,
    pub from: usize,
    pub to: usize,
}

/// A copy queued: `len` bytes from `offset` of upload buffer `buffer` (cut
/// from arena `arena`, `crate::staging::Piece`), to offset `at` of the card
/// buffer.
pub(crate) struct Queued {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) offset: u64,
    pub(crate) arena: Option<usize>,
    pub(crate) at: u64,
    pub(crate) len: u64,
    /// Number of [`Staging`] arena cuts coalesced into this copy, so
    /// [`Staging::taken`] decrements `waiting` once per cut.
    pieces: u32,
}

/// The card buffer and what it is of.
struct Heap {
    /// Title memory `[start, end)`: the heap's title buffer.
    start: usize,
    end: usize,
    /// Its copy, the fed heap (`Shadow::fed`), which holds the card buffer.
    shadow: Arc<Shadow>,
}

/// What the feed holds, under one lock: an announcement takes its bytes and
/// queues its copy under it, so the copies are queued in the order the
/// bytes were taken, whatever threads announce.
///
/// The lock protects what the feed holds; the host's calls that make memory
/// (upload memory, `crate::staging`) are made with no lock held, since every
/// submission takes this lock ([`send`]). Where a range needs upload memory
/// not yet made, the announcement lets the lock go, has it made, takes the
/// lock again and goes on from that range ([`written`], [`fill`]).
struct Feed {
    heap: Option<Heap>,
    queued: Vec<Queued>,
    staging: Staging,
    /// The address of the card buffer's first byte, if the buffer lies in
    /// CPU-visible card memory and is mapped (`SIMONE_FEED_CVV`, "the direct
    /// write", see the notes at [`Feed::queue`]), else 0. Set once, in
    /// [`fill`], before the heap is registered. The memory is write-combined:
    /// the feed writes it and nothing reads it.
    direct: usize,
    /// The heap's named parts ([`regions`]), for the check's report.
    #[cfg(feature = "diagnostics")]
    regions: Vec<Region>,
    /// With the check ([`check_on`]): the heap's bytes as the feed queued
    /// them, from the heap's start.
    #[cfg(feature = "diagnostics")]
    model: Option<Vec<u8>>,
    /// With the check: the differing ranges of lists' reads being followed
    /// to the announcements that cover them.
    #[cfg(feature = "diagnostics")]
    follow: Follow,
}

impl Feed {
    const fn new() -> Self {
        Feed {
            heap: None,
            queued: Vec::new(),
            staging: Staging::new("upload memory of the fed graphics heap", uploads_made),
            direct: 0,
            #[cfg(feature = "diagnostics")]
            regions: Vec::new(),
            #[cfg(feature = "diagnostics")]
            model: None,
            #[cfg(feature = "diagnostics")]
            follow: Follow::new(),
        }
    }
}

static FEED: Mutex<Feed> = Mutex::new(Feed::new());

/// Whether the feed writes straight into card memory (set in [`fill`]): the
/// submissions' [`fence_direct`] asks it with no lock.
static DIRECT: AtomicBool = AtomicBool::new(false);

/// The ranges the card alone writes ([`cards_own`]): the set now, and the
/// set before the last change.
struct Own {
    /// `[from, to)`, sorted and apart.
    now: Vec<(usize, usize)>,
    /// The set that was there before `now`: with the frame heaps' flip it is
    /// the other pair of the title's frame heaps, whose card writes may still
    /// run when `now` is set ([`blocks_below`]).
    before: Vec<(usize, usize)>,
}

/// Read by every announcement, set at each frame flip. Taken after the
/// feed's lock where both are held, never before it.
static CARDS_OWN: RwLock<Own> = RwLock::new(Own { now: Vec::new(), before: Vec::new() });

fn cards_own_read() -> std::sync::RwLockReadGuard<'static, Own> {
    CARDS_OWN.read().unwrap_or_else(|e| e.into_inner())
}

/// The transient pool's title range `[from, to)` ([`transient_pool`]).
static TRANSIENT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The title's transient pool is `[range.0, range.1)` of title memory: the
/// check leaves it out ([`flipped`]).
pub fn transient_pool(range: (usize, usize)) {
    TRANSIENT[0].store(range.0 as u64, Ordering::Relaxed);
    TRANSIENT[1].store(range.1 as u64, Ordering::Relaxed);
}

/// `SIMONE_HEAP_CHECK=1` (diagnostics builds): the check of what went up
/// against title memory, at each flip and at each list's submission.
#[cfg(feature = "diagnostics")]
pub(crate) fn check_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SIMONE_HEAP_CHECK").is_some_and(|v| v == "1"))
}

fn feed() -> std::sync::MutexGuard<'static, Feed> {
    FEED.lock().unwrap_or_else(|e| e.into_inner())
}

/// The heap's title range `[start, end)` once its card buffer is made (0, 0
/// before): asked with no lock. Set once, under the feed's lock.
static RANGE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether copies are queued (asked at every submission).
static QUEUED: AtomicBool = AtomicBool::new(false);

/// Since the last frame line: per [`Event`], copies queued and their bytes;
/// then ranges refused (in the card's own memory) and their bytes; ranges
/// dropped before the card buffer was made and their bytes; reads of title
/// memory that faulted and went through the kernel; microseconds the
/// feed's lock was held by announcements (with `SIMONE_CARD_TIMES` only); then the direct writes into card
/// memory (`SIMONE_FEED_CVV`) and their bytes.
static COUNTS: [AtomicU64; COUNTED] = [const { AtomicU64::new(0) }; COUNTED];
const COUNTED: usize = 2 * EVENTS + 8;
const REFUSED: usize = 2 * EVENTS;
const DROPPED: usize = 2 * EVENTS + 2;
const FAULTED: usize = 2 * EVENTS + 4;
const HELD_US: usize = 2 * EVENTS + 5;
const DIRECT_WRITES: usize = 2 * EVENTS + 6;

fn count(at: usize, n: u64) {
    COUNTS[at].fetch_add(n, Ordering::Relaxed);
}

/// Upload buffers made for the feed since the start: arenas, buffers of
/// their own; and their bytes.
static MADE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// [`Staging`]'s note of an upload buffer made.
fn uploads_made(arena: bool, bytes: u64) {
    let i = usize::from(!arena);
    MADE[i].fetch_add(1, Ordering::Relaxed);
    MADE[2 + i].fetch_add(bytes, Ordering::Relaxed);
}

/// Copies `len` bytes of title memory at `src` into `dst` (upload memory
/// of ours). The source lies in the heap's range, which the runtime's views
/// showed whole when the card buffer was made and which stays reserved for
/// the run, so it is read where it is; a fault all the same goes to the
/// kernel's read, and a range the kernel cannot read either is zeros.
fn take(src: usize, dst: *mut u8, len: usize) {
    let _reading = crate::replaycost::reading(crate::replaycost::Who::Feed);
    if crate::safecopy::copy_known(src as *const u8, dst, len) {
        return;
    }
    count(FAULTED, 1);
    // SAFETY: `dst` is mapped upload memory of `len` bytes, cut for this
    // copy alone and written only by this thread (under the feed's lock, or
    // under the blocks' upload memory's, [`read_blocks`]).
    let into = unsafe { std::slice::from_raw_parts_mut(dst, len) };
    if !crate::host::read_title(src as *const u8, into) {
        into.fill(0);
    }
}

/// Whether a consecutive queued copy `(arena, offset, at, len)` from the same
/// staging arena buffer can be coalesced into the previous entry `(prev_arena,
/// prev_offset, prev_at, prev_len, prev_pieces)` without introducing any gap.
#[inline]
fn can_coalesce_span(
    prev_arena: Option<usize>,
    prev_offset: u64,
    prev_at: u64,
    prev_len: u64,
    prev_pieces: u32,
    arena: Option<usize>,
    offset: u64,
    at: u64,
    len: u64,
) -> Option<u64> {
    if arena.is_some()
        && prev_arena == arena
        && prev_offset.checked_add(prev_len) == Some(offset)
        && prev_at.checked_add(prev_len) == Some(at)
        && prev_pieces < u32::MAX
    {
        prev_len.checked_add(len)
    } else {
        None
    }
}

impl Feed {
    /// Appends a queued copy, coalescing with the previous entry when both
    /// come from the same staging arena and touch contiguously in both upload
    /// offset and card-buffer destination.
    fn push_queued(&mut self, buffer: ID3D12Resource, offset: u64, arena: Option<usize>, at: u64, len: u64) {
        if let Some(prev) = self.queued.last_mut()
            && prev.buffer == buffer
            && let Some(merged_len) =
                can_coalesce_span(prev.arena, prev.offset, prev.at, prev.len, prev.pieces, arena, offset, at, len)
        {
            prev.len = merged_len;
            prev.pieces += 1;
            return;
        }
        let was_empty = self.queued.is_empty();
        self.queued.push(Queued { buffer, offset, arena, at, len, pieces: 1 });
        if was_empty {
            QUEUED.store(true, Ordering::Release);
        }
    }

    /// Title bytes `[from, to)` of the heap into upload memory, and their
    /// copy queued, in this one section of the feed's lock. `made`: upload
    /// memory made for this range's [`Want`] with the lock let go, taken
    /// first; what of it is not used stays there for the caller to drop
    /// with the lock let go. `Err`: the range needs upload memory not yet
    /// made, and nothing was taken or queued.
    ///
    /// The direct write (`SIMONE_FEED_CVV`, [`Feed::direct`] not 0): the
    /// bytes go from title memory straight into the card buffer, which lies
    /// in CPU-visible card memory, in this one section of the lock. No upload
    /// memory is cut, no copy is queued and the copy queue and its fence are
    /// not used. It never fails for want of upload memory.
    ///
    /// Why this gives each later submission the same bytes as the copy
    /// queue did, and changes nothing a running list reads that the copy
    /// did not change:
    ///
    /// * The copy queue never waits for the graphics queue (its one `Wait` is
    ///   for the tile mappings, `Host::copies_behind_tiles`). A copy sent at
    ///   the start of submission N+1 lands while the lists of submission N
    ///   may still run, and nothing in the layer orders it after them. So the
    ///   bytes of an announcement already reach the card while earlier lists
    ///   run. The direct write does the same, from the announcement on and
    ///   not from the next send on: the window between the announcement and
    ///   that send (one submission interval) is the only difference.
    /// * What keeps a running list from reading bytes that were rewritten for
    ///   a later one is the title, as on the console, where the card reads
    ///   title memory when it runs: the title rewrites a transient page, a
    ///   frame heap slot or a pool entry only after its fence told it that the
    ///   lists that read them have run. The layer sets such a fence only when
    ///   the card has really run the work (`Host::late`: "What the title is
    ///   told is told when the card has really run the work, later than before
    ///   and never earlier"). An announcement is the title stating bytes it
    ///   wrote and is the last write before the lists that read them, so a
    ///   list that is already running never reads a range that a later
    ///   announcement covers, unless the title races the card on the console
    ///   too.
    /// * Every submission still takes every announcement made before it: the
    ///   bytes are in the card buffer (posted by the [`fence_direct`] of the
    ///   announcing thread and of the submission) before the submission's
    ///   lists are sent, since an announcement ends before the title's
    ///   `ExecuteCommandLists` that follows it. One made while a submission
    ///   is being prepared lands for it or the next one, as a queued copy
    ///   went with this send or the next.
    /// * The card's own ranges ([`cards_own`]) are refused before they get
    ///   here, as for a copy.
    fn queue(&mut self, start: usize, from: usize, to: usize, made: &mut Option<Made>) -> Result<(), Want> {
        if self.direct != 0 {
            let len = to - from;
            let dst = (self.direct + (from - start)) as *mut u8;
            // With the check: taken into the model, and from there into the
            // card memory (write-combined: not read back).
            #[cfg(feature = "diagnostics")]
            if let Some(model) = &mut self.model {
                let beside = &mut model[from - start..to - start];
                take(from, beside.as_mut_ptr(), len);
                // SAFETY: `dst` is mapped card memory of `len` bytes, apart
                // from the model.
                unsafe { std::ptr::copy_nonoverlapping(beside.as_ptr(), dst, len) };
                count(DIRECT_WRITES, 1);
                count(DIRECT_WRITES + 1, len as u64);
                return Ok(());
            }
            take(from, dst, len);
            count(DIRECT_WRITES, 1);
            count(DIRECT_WRITES + 1, len as u64);
            return Ok(());
        }
        let len = (to - from) as u64;
        let Piece { buffer, offset, data, arena } = self.staging.cut_from(len, made)?;
        // With the check: taken into the model, and from there into the
        // upload memory (write-combined: not read back).
        #[cfg(feature = "diagnostics")]
        if let Some(model) = &mut self.model {
            let beside = &mut model[from - start..to - start];
            take(from, beside.as_mut_ptr(), to - from);
            // SAFETY: `data` is mapped upload memory of `to - from` bytes,
            // apart from the model.
            unsafe { std::ptr::copy_nonoverlapping(beside.as_ptr(), data, to - from) };
            self.push_queued(buffer, offset, arena, (from - start) as u64, len);
            return Ok(());
        }
        take(from, data, to - from);
        self.push_queued(buffer, offset, arena, (from - start) as u64, len);
        Ok(())
    }
}

/// Announced ranges this far apart or nearer go up as one block by default
/// (`SIMONE_HEAP_BLOCK_GAP`), the bytes between included: a copy of the
/// copy queue costs more than 4 KiB of bytes.
const BLOCK_GAP: u64 = 4096;
/// The most `SIMONE_HEAP_BLOCK_GAP` can be.
const BLOCK_GAP_MOST: u64 = 1 << 20;

/// What `SIMONE_HEAP_FEED` and `SIMONE_HEAP_BLOCK_GAP` say.
#[derive(Debug, PartialEq, Eq)]
struct Switches {
    /// `Some(gap)`: announcements go in blocks.
    gap: Option<u64>,
    /// `SIMONE_HEAP_FEED` was neither `lock` nor `blocks`.
    bad_feed: bool,
    /// `SIMONE_HEAP_BLOCK_GAP` was not a number up to [`BLOCK_GAP_MOST`].
    bad_gap: bool,
}

/// The two switches' values (`None`: not set) read.
fn read_switches(feed: Option<&str>, gap: Option<&str>) -> Switches {
    let (blocks, bad_feed) = match feed.map(str::trim) {
        None | Some("") => (false, false),
        Some(v) if v.eq_ignore_ascii_case("lock") => (false, false),
        Some(v) if v.eq_ignore_ascii_case("blocks") => (true, false),
        Some(_) => (false, true),
    };
    let (gap, bad_gap) = match gap.map(str::trim) {
        None | Some("") => (BLOCK_GAP, false),
        Some(v) => match v.parse::<u64>() {
            Ok(n) if n <= BLOCK_GAP_MOST => (n, false),
            _ => (BLOCK_GAP, true),
        },
    };
    Switches { gap: blocks.then_some(gap), bad_feed, bad_gap }
}

/// `Some(gap)` when announcements go in blocks (`SIMONE_HEAP_FEED=blocks`,
/// the module's text), `None` when the feed's lock takes them
/// (`SIMONE_HEAP_FEED=lock`, the default). Always `None` with the direct
/// write into card memory (`SIMONE_FEED_CVV`, [`DIRECT`]): that write needs no
/// copy and no block, so it wins over `blocks` ([`effective_gap`]). Set in
/// [`fill`] before the first announcement is noted, so no note exists when it
/// turns `None`.
pub(crate) fn blocks_gap() -> Option<u64> {
    effective_gap(DIRECT.load(Ordering::Acquire), blocks_configured())
}

/// [`blocks_gap`] for the direct write `direct` and the configured `gap`.
fn effective_gap(direct: bool, configured: Option<u64>) -> Option<u64> {
    if direct { None } else { configured }
}

/// What `SIMONE_HEAP_FEED` and `SIMONE_HEAP_BLOCK_GAP` say, as [`blocks_gap`]
/// without the direct write. Read once. `None` with `SIMONE_HEAP_CHECK=1`,
/// whose model is the feed's own.
fn blocks_configured() -> Option<u64> {
    static MODE: OnceLock<Option<u64>> = OnceLock::new();
    *MODE.get_or_init(|| {
        let var = |name: &str| std::env::var_os(name).map(|v| v.to_string_lossy().into_owned());
        let (feed, gap) = (var("SIMONE_HEAP_FEED"), var("SIMONE_HEAP_BLOCK_GAP"));
        let switches = read_switches(feed.as_deref(), gap.as_deref());
        if switches.bad_feed {
            tracing::warn!(
                "SIMONE_HEAP_FEED={:?} is not `lock` or `blocks`: the fed heap's announcements take the feed's lock",
                feed.as_deref().unwrap_or_default()
            );
        }
        if switches.bad_gap {
            tracing::warn!(
                "SIMONE_HEAP_BLOCK_GAP={:?} is not a number of bytes up to {BLOCK_GAP_MOST}: {BLOCK_GAP} is used",
                gap.as_deref().unwrap_or_default()
            );
        }
        #[cfg(feature = "diagnostics")]
        if switches.gap.is_some() && check_on() {
            tracing::info!("SIMONE_HEAP_FEED=blocks is off with SIMONE_HEAP_CHECK=1: the check's model is the feed's own");
            return None;
        }
        // (What is in effect is logged when the heap is fed: [`log_feed_mode`].)
        switches.gap
    })
}

/// The number of every announced range ([`Announced`]): a send takes those
/// numbered below the count it reads under the feed's lock
/// ([`take_for_send`]). A thread numbers a range under the lock of its own
/// list, so a range numbered below that count is on its list by the time a
/// send has that lock.
static SEQ: AtomicU64 = AtomicU64::new(0);

/// A range of the card buffer `[at, at + len)` a thread announced, numbered
/// ([`SEQ`]): its bytes are read at the send ([`take_for_send`]). `at` is an
/// offset from the heap's start, which is set once and never changes.
struct Announced {
    at: u64,
    len: u64,
    seq: u64,
}

/// What a thread has announced since the last send, and the counts of it
/// (the first `2 * EVENTS + 2` of [`COUNTS`]): the thread adds to them under
/// the lock of its list, and the send adds them to [`COUNTS`].
struct Notes {
    list: Vec<Announced>,
    counts: [u64; 2 * EVENTS + 2],
}

/// A thread's [`Notes`], behind a lock only the thread and a send take.
type Local = Mutex<Notes>;

/// Each thread's [`Local`], from its first announcement on, for the sends.
/// The registry holds a reference too: a thread that ends leaves its notes
/// for the next send, which then lets the list go ([`drain_notes`]).
static LOCALS: Mutex<Vec<Arc<Local>>> = Mutex::new(Vec::new());

thread_local! {
    static MINE: Arc<Local> = {
        let local = Arc::new(Mutex::new(Notes { list: Vec::new(), counts: [0; 2 * EVENTS + 2] }));
        LOCALS.lock().unwrap_or_else(|e| e.into_inner()).push(local.clone());
        local
    };
}

/// Upload memory of the sends' blocks ([`read_blocks`]).
static BLOCKS: Mutex<Staging> = Mutex::new(Staging::new("upload memory of the fed graphics heap's blocks", uploads_made));

/// [`written`] with `SIMONE_HEAP_FEED=blocks`, on the announcing thread's own
/// list ([`Notes`]): what of `[address, end)` lies in the heap, outside the
/// card's own ranges ([`cards_own`]), is noted and numbered. No bytes are
/// read, and no lock of the feed's and no clock is taken. A range that lies
/// where the last note ends, or inside it, joins that note (it keeps its
/// number, and its bytes are read at the send as they are then).
fn written_own(mine: &Local, address: usize, end: usize, event: Event) {
    let (start, stop) = (RANGE[0].load(Ordering::Acquire) as usize, RANGE[1].load(Ordering::Acquire) as usize);
    note(mine, (start, stop), address, end, event, &cards_own_read().now);
}

/// [`written_own`] for the heap `[start, stop)` of title memory and the
/// card's own ranges `own`.
fn note(mine: &Local, (start, stop): (usize, usize), address: usize, end: usize, event: Event, own: &[(usize, usize)]) {
    let (from, to) = (address.max(start), end.min(stop));
    if from >= to {
        return;
    }
    let pieces = outside(from, to, own);
    let mut fresh = false;
    {
        let mut notes = mine.lock().unwrap_or_else(|e| e.into_inner());
        let mut kept = 0;
        for (a, b) in pieces {
            kept += b - a;
            let (at, len) = ((a - start) as u64, (b - a) as u64);
            match notes.list.last_mut() {
                Some(last) if at >= last.at && at <= last.at + last.len => {
                    last.len = last.len.max(at + len - last.at);
                }
                _ => {
                    // Numbered under the list's lock ([`SEQ`]).
                    let seq = SEQ.fetch_add(1, Ordering::SeqCst);
                    notes.list.push(Announced { at, len, seq });
                    fresh = true;
                }
            }
            notes.counts[2 * event as usize] += 1;
            notes.counts[2 * event as usize + 1] += len;
        }
        // The card's own bytes passed over.
        if kept < to - from {
            notes.counts[REFUSED] += 1;
            notes.counts[REFUSED + 1] += (to - from - kept) as u64;
        }
    }
    // A note that joined an older one needs no mark: that one is still on its
    // list, so the mark was set for it (a send that clears the mark takes
    // every note numbered before its count). The load keeps the threads from
    // all writing one cache line.
    if fresh && !QUEUED.load(Ordering::SeqCst) {
        QUEUED.store(true, Ordering::SeqCst);
    }
}

/// The notes of every thread numbered below `below` ([`SEQ`]), as ranges of
/// the card buffer `(at, end)`, and the threads' counts added to [`COUNTS`].
/// The lists of threads that ended and are empty are let go.
fn drain_notes(below: u64) -> Vec<(u64, u64)> {
    let mut ranges = Vec::new();
    let mut locals = LOCALS.lock().unwrap_or_else(|e| e.into_inner());
    locals.retain(|local| {
        let mut notes = local.lock().unwrap_or_else(|e| e.into_inner());
        let n = notes.list.partition_point(|r| r.seq < below);
        ranges.extend(notes.list.drain(..n).map(|r| (r.at, r.at + r.len)));
        for (sum, c) in COUNTS.iter().zip(notes.counts.iter_mut()) {
            if *c != 0 {
                sum.fetch_add(std::mem::take(c), Ordering::Relaxed);
            }
        }
        // Only the registry holds a list of a thread that ended.
        !(notes.list.is_empty() && Arc::strong_count(local) == 1)
    });
    ranges
}

/// Ranges `own` (card buffer offsets), sorted by start, as blocks: joined
/// where they meet or lie `gap` bytes apart or nearer, unless the bytes
/// between meet a span of `skip` (sorted by start). The bytes between ranges
/// go up with the block, so a gap never covers what the card may write
/// itself.
fn joined(own: &[(u64, u64)], skip: &[(u64, u64)], gap: u64) -> Vec<(u64, u64)> {
    // The furthest end of the spans up to each: a gap `[a, b)` meets a span
    // if one starting before `b` ends past `a`.
    let reach: Vec<u64> = skip
        .iter()
        .scan(0, |far, s| {
            *far = s.1.max(*far);
            Some(*far)
        })
        .collect();
    let meets = |a: u64, b: u64| {
        let n = skip.partition_point(|s| s.0 < b);
        n > 0 && reach[n - 1] > a
    };
    let mut blocks: Vec<(u64, u64)> = Vec::new();
    for &(a, b) in own {
        if let Some(last) = blocks.last_mut()
            && (a <= last.1 || a - last.1 <= gap && !meets(last.1, a))
        {
            last.1 = last.1.max(b);
            continue;
        }
        blocks.push((a, b));
    }
    blocks
}

/// The blocks the notes below `below` go up as, from title address `start`
/// of the heap: the notes sorted, and joined ([`joined`]) over the gaps that
/// meet no range the card alone writes now or wrote before the last change
/// of the set ([`Own::before`]).
fn blocks_below(below: u64, start: usize, gap: u64) -> Vec<(u64, u64)> {
    let mut notes = drain_notes(below);
    if notes.is_empty() {
        return notes;
    }
    notes.sort_unstable_by_key(|r| r.0);
    let mut skip: Vec<(u64, u64)> = {
        let own = cards_own_read();
        let offsets = |&(a, b): &(usize, usize)| (a.saturating_sub(start) as u64, b.saturating_sub(start) as u64);
        own.now.iter().chain(own.before.iter()).map(offsets).collect()
    };
    skip.sort_unstable_by_key(|s| s.0);
    joined(&notes, &skip, gap)
}

/// Each block `[a, b)` of the card buffer (title address `start` of the
/// heap) read from title memory into upload memory cut for send `number`,
/// and its copy put after `queued`: the bytes as they are now, at least as
/// new as any copy before it holds. The pieces are taken by `number` at the
/// cut, so `queued` must hold only copies whose pieces the caller took
/// already (they come from [`Feed::staging`], these from [`BLOCKS`]).
fn read_blocks(blocks: &[(u64, u64)], start: usize, number: u64, queued: &mut Vec<Queued>) {
    let mut made: Option<Made> = None;
    let mut next = 0;
    while next < blocks.len() {
        let want = {
            let mut staging = BLOCKS.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let Some(&(a, b)) = blocks.get(next) else { break None };
                match staging.cut_from(b - a, &mut made) {
                    Ok(Piece { buffer, offset, data, arena }) => {
                        staging.taken(arena, number);
                        take(start + a as usize, data, (b - a) as usize);
                        queued.push(Queued { buffer, offset, arena, at: a, len: b - a, pieces: 1 });
                        next += 1;
                    }
                    Err(want) => break Some(want),
                }
            }
        };
        // Made for a block that came out otherwise: dropped unlocked.
        drop(made.take());
        let Some(want) = want else { break };
        match want.make() {
            Some(m) => made = Some(m),
            None => {
                no_upload_memory();
                break;
            }
        }
    }
}

/// No upload memory could be made for a range of the heap: it did not go
/// up (said once).
fn no_upload_memory() {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::warn!("the fed graphics heap: no upload memory; a range did not go up (said once)"));
}

/// The fed heap `shadow` (`Shadow::fed`) is made: it is registered, and its
/// whole range goes up from title memory, under the feed's lock (an
/// announcement is then either before it, and inside it, or after it, and
/// queued). Its upload memory is made first with no lock held
/// ([`Feed`]); the lock is then taken again, and if another fill came first
/// what was made is dropped with the lock let go. False if no upload memory
/// could be had for it (the heap is then not fed), or if another fill came
/// first.
pub(crate) fn fill(shadow: &Arc<Shadow>) -> bool {
    let (start, len) = shadow.span();
    let (start, end) = (start as usize, (start + len) as usize);
    let mut made: Option<Made> = None;
    // Where the card buffer's first byte is mapped, if it lies in
    // CPU-visible card memory: the first fill and every announcement then
    // write it directly (`Feed::queue`).
    let mapped = shadow.fed_mapped().map_or(0, |m| m as usize);
    loop {
        let mut feed = feed();
        if feed.heap.is_some() {
            drop(feed);
            drop(made);
            return false;
        }
        feed.direct = mapped;
        #[cfg(feature = "diagnostics")]
        if check_on() {
            feed.model = Some(vec![0; end - start]);
        }
        if let Err(want) = feed.queue(start, start, end, &mut made) {
            #[cfg(feature = "diagnostics")]
            {
                feed.model = None;
            }
            drop(feed);
            drop(made.take());
            match want.make() {
                Some(m) => {
                    made = Some(m);
                    continue;
                }
                None => {
                    no_upload_memory();
                    return false;
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        if check_on() {
            tracing::debug!(
                "the fed graphics heap's check (SIMONE_HEAP_CHECK=1): title memory against what went up, at each flip and at \
                 each list's submission over the ranges its binds read"
            );
        }
        if mapped != 0 {
            // The first fill's bytes are posted before the heap is known.
            sfence();
            DIRECT.store(true, Ordering::Release);
        }
        feed.heap = Some(Heap { start, end, shadow: shadow.clone() });
        // (Before the range: a caller that finds the range finds the copy.)
        let _ = FED.set(shadow.clone());
        RANGE[0].store(start as u64, Ordering::Release);
        RANGE[1].store(end as u64, Ordering::Release);
        drop(feed);
        drop(made);
        let how = if mapped != 0 {
            "written by the CPU straight into CPU-visible card memory (SIMONE_FEED_CVV), no copy queue"
        } else {
            "through the copy queue"
        };
        tracing::info!(
            "the title's graphics heap {start:#x}+{len:#x}: one buffer in the card's memory, fed from title memory at the \
             title's announcements {how}; nothing compared, nothing fetched back, no guards"
        );
        log_feed_mode(mapped != 0);
        return true;
    }
}

/// Says once which way the fed heap's announcements go, when the heap is fed
/// and `direct` (the card buffer lies in mapped CPU-visible memory) is known.
/// `SIMONE_FEED_CVV` and `SIMONE_HEAP_FEED=blocks` can both be on: the direct
/// write wins ([`blocks_gap`]), and blocks apply only where it is not in use.
fn log_feed_mode(direct: bool) {
    let blocks = blocks_configured();
    let cvv = crate::perf_flags::feed_cvv();
    match (direct, blocks) {
        (true, Some(_)) => tracing::info!(
            "SIMONE_FEED_CVV is in effect and SIMONE_HEAP_FEED=blocks is not used: the announcements are written straight \
             into card memory, so there is no copy to join into blocks"
        ),
        (false, Some(gap)) => {
            if cvv {
                tracing::info!(
                    "SIMONE_FEED_CVV could not be used (the card buffer is not in mapped CPU-visible memory): \
                     SIMONE_HEAP_FEED=blocks is in effect"
                );
            }
            tracing::info!(
                "the fed graphics heap's announcements go in blocks (SIMONE_HEAP_FEED=blocks): ranges {gap} bytes apart or \
                 nearer are one copy, read from title memory at the send"
            );
        }
        _ => {}
    }
}

/// The fed heap, if it holds title memory `[start, start + len)`: another
/// title buffer inside the heap's shares its copy. Lock-free via [`FED`] and
/// [`RANGE`] (set once in [`fill`] before [`RANGE`] is published).
pub(crate) fn holding(start: u64, len: u64) -> Option<Arc<Shadow>> {
    holds(start, len).then(|| FED.get().cloned()).flatten()
}

/// Whether title memory `[at, at + len)` lies in the fed heap (two loads).
pub(crate) fn holds(at: u64, len: u64) -> bool {
    let end = RANGE[1].load(Ordering::Acquire);
    end != 0 && at >= RANGE[0].load(Ordering::Acquire) && at.saturating_add(len) <= end
}

/// The fed heap's copy once its card buffer is made, with no lock: it is
/// made once and never let go (the feed holds it for the run), so what
/// is made on its buffer or answers with it needs no count of its own.
static FED: OnceLock<Arc<Shadow>> = OnceLock::new();

/// [`FED`], if title memory `[at, at + len)` lies in the fed heap.
pub(crate) fn copy_holding(at: u64, len: u64) -> Option<&'static Arc<Shadow>> {
    if !holds(at, len) {
        return None;
    }
    FED.get()
}

/// The card buffer, with the title range it is of (start, bytes), once it
/// is made. Lock-free: `fill` initializes [`FED`] and `RANGE[0]` before
/// releasing `RANGE[1]`.
pub(crate) fn card_buffer() -> Option<(ID3D12Resource, u64, u64)> {
    let end = RANGE[1].load(Ordering::Acquire);
    if end == 0 {
        return None;
    }
    let start = RANGE[0].load(Ordering::Acquire);
    let fed = FED.get()?;
    Some((fed.buffer.clone(), start, end - start))
}

const OUTSIDE_INLINE: usize = 4;

/// Stack-first storage for the disjoint pieces returned by [`outside`].
/// `cards_own` holds only frame heaps 4 and 5 (typically 2–4 ranges), so
/// announcements never heap-allocate under `FEED`.
struct OutsidePieces {
    inline: [(usize, usize); OUTSIDE_INLINE],
    inline_len: usize,
    spilled: Vec<(usize, usize)>,
}

impl OutsidePieces {
    #[inline]
    fn new() -> Self {
        Self { inline: [(0, 0); OUTSIDE_INLINE], inline_len: 0, spilled: Vec::new() }
    }

    #[inline]
    fn push(&mut self, piece: (usize, usize)) {
        if self.inline_len < OUTSIDE_INLINE {
            self.inline[self.inline_len] = piece;
            self.inline_len += 1;
        } else {
            self.spilled.push(piece);
        }
    }

    #[cfg(any(feature = "diagnostics", test))]
    fn iter(&self) -> impl Iterator<Item = &(usize, usize)> {
        self.inline[..self.inline_len].iter().chain(self.spilled.iter())
    }
}

struct OutsideIntoIter {
    inline: [(usize, usize); OUTSIDE_INLINE],
    inline_idx: usize,
    inline_len: usize,
    spilled: std::vec::IntoIter<(usize, usize)>,
}

impl Iterator for OutsideIntoIter {
    type Item = (usize, usize);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.inline_idx < self.inline_len {
            let item = self.inline[self.inline_idx];
            self.inline_idx += 1;
            Some(item)
        } else {
            self.spilled.next()
        }
    }
}

impl IntoIterator for OutsidePieces {
    type Item = (usize, usize);
    type IntoIter = OutsideIntoIter;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        OutsideIntoIter {
            inline: self.inline,
            inline_idx: 0,
            inline_len: self.inline_len,
            spilled: self.spilled.into_iter(),
        }
    }
}

/// `[from, to)` without the ranges in `skip` (sorted and apart), in order.
fn outside(from: usize, to: usize, skip: &[(usize, usize)]) -> OutsidePieces {
    let mut out = OutsidePieces::new();
    if from >= to {
        return out;
    }
    if skip.is_empty() || to <= skip[0].0 || from >= skip[skip.len() - 1].1 {
        out.push((from, to));
        return out;
    }
    let mut at = from;
    for &(a, b) in skip {
        if b <= at {
            continue;
        }
        if a >= to {
            break;
        }
        if a > at {
            out.push((at, a));
        }
        at = at.max(b);
        if at >= to {
            break;
        }
    }
    if at < to {
        out.push((at, to));
    }
    out
}

/// These bytes of title memory, `[address, address + len)`, are final now
/// (`event`: what the title's announcement was). Cut to the heap's range:
/// their copy into the card buffer is queued, with the bytes as they are
/// now, ahead of the next host submission; what lies in the card's own
/// ranges ([`cards_own`]) is refused (counted). Before the card buffer is
/// made they are dropped (counted): its first fill carries them. Called
/// from any title thread.
///
/// Where a range needs upload memory not yet made, the feed's lock is let
/// go while it is made ([`Feed`]) and the announcement goes on from that
/// range with the lock taken again, the ranges worked out again with the
/// card's own ranges as they are then. Each range's bytes are taken and
/// its copy queued in one section of the lock, so a later copy of the same
/// bytes holds later bytes.
pub fn written(address: usize, len: usize, event: Event) {
    if len == 0 || !on() {
        return;
    }
    let end = address.saturating_add(len);
    // Outside the heap, once its range is known: no lock.
    let (start, stop) = (RANGE[0].load(Ordering::Acquire) as usize, RANGE[1].load(Ordering::Acquire) as usize);
    if stop != 0 && (address >= stop || end <= start) {
        return;
    }
    // With `SIMONE_HEAP_FEED=blocks`: noted on this thread's own list, once
    // the card buffer is made. (A thread whose locals are gone, at its end,
    // takes the feed's lock.)
    if stop != 0 && blocks_gap().is_some() && MINE.try_with(|mine| written_own(mine, address, end, event)).is_ok() {
        return;
    }
    // Where the bytes not yet queued begin, and upload memory made for the
    // range there.
    let mut at = address;
    let mut made: Option<Made> = None;
    // Whether this announcement is counted among those refused in part.
    let mut refused = false;
    // The clock is read only for the lock's time in the report
    // (`SIMONE_CARD_TIMES`): a read of it for every announcement is a top
    // caller of the performance counter.
    let timed = crate::cardzones::times();
    loop {
        let mut feed = feed();
        let held = timed.then(std::time::Instant::now);
        let Some(heap) = &feed.heap else {
            drop(feed);
            drop(made);
            count(DROPPED, 1);
            count(DROPPED + 1, len as u64);
            return;
        };
        let (start, from, to) = (heap.start, at.max(heap.start), end.min(heap.end));
        // The range that wants upload memory, and where it begins.
        let mut wanted: Option<(Want, usize)> = None;
        if from < to {
            let pieces = outside(from, to, &cards_own_read().now);
            let mut kept = 0;
            for (a, b) in pieces {
                match feed.queue(start, a, b, &mut made) {
                    Ok(()) => {
                        kept += b - a;
                        count(2 * event as usize, 1);
                        count(2 * event as usize + 1, (b - a) as u64);
                        // With the check: the differing runs this covers are stated.
                        #[cfg(feature = "diagnostics")]
                        if let Feed { follow, model: Some(model), .. } = &mut *feed {
                            follow.stated(a, b, event, model, start);
                        }
                    }
                    Err(want) => {
                        wanted = Some((want, a));
                        break;
                    }
                }
            }
            // The direct writes of this section (`Feed::queue`) are posted
            // before the lock goes and before this thread goes on: write-
            // combining buffers drain only on their own thread's `sfence`
            // (or by chance), and the title's next `ExecuteCommandLists` may
            // come from another thread.
            if kept > 0 && feed.direct != 0 {
                sfence();
            }
            // The card's own bytes passed over in this section.
            let passed = wanted.as_ref().map_or(to, |w| w.1) - from;
            if kept < passed {
                if !refused {
                    count(REFUSED, 1);
                    refused = true;
                }
                count(REFUSED + 1, (passed - kept) as u64);
            }
        }
        drop(feed);
        if let Some(held) = held {
            count(HELD_US, held.elapsed().as_micros() as u64);
        }
        // Made for a range that came out otherwise: dropped unlocked.
        drop(made.take());
        let Some((want, a)) = wanted else { return };
        match want.make() {
            Some(m) => made = Some(m),
            None => {
                no_upload_memory();
                return;
            }
        }
        at = a;
    }
}

/// The layer itself wrote title memory `[at, at + len)` on the CPU (a value
/// a title list writes when it has run, what a card wrote put back, a title
/// copy carried out in memory: `crate::watch::our_write`,
/// `crate::queue::Written`): what of it lies in the fed heap goes up to the
/// card buffer as an announcement does, since title memory is the truth of
/// every byte the CPU writes there.
pub(crate) fn layer_wrote(at: usize, len: usize) {
    let (start, end) = (RANGE[0].load(Ordering::Acquire) as usize, RANGE[1].load(Ordering::Acquire) as usize);
    if end != 0 && at < end && at.saturating_add(len) > start {
        written(at, len, Event::Layer);
    }
}

/// The set of title address ranges `[from, to)` the card alone writes (the
/// title's frame heaps 4 and 5) is now `ranges`: what an announcement holds
/// there is refused ([`written`]). The hooks tell it at each frame flip.
pub fn cards_own(ranges: &[(usize, usize)]) {
    let mut own: Vec<(usize, usize)> = ranges.iter().copied().filter(|&(a, b)| a < b).collect();
    own.sort_unstable();
    let mut joined: Vec<(usize, usize)> = Vec::with_capacity(own.len());
    for (a, b) in own {
        match joined.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => joined.push((a, b)),
        }
    }
    let mut own = CARDS_OWN.write().unwrap_or_else(|e| e.into_inner());
    own.set(joined);
}

impl Own {
    /// `joined` is the set now. The hooks tell the set at each flip: a call
    /// that changes nothing keeps the set before it.
    fn set(&mut self, joined: Vec<(usize, usize)>) {
        if self.now != joined {
            self.before = std::mem::replace(&mut self.now, joined);
        }
    }
}

/// The heap's named parts are now `named` (the title's frame heaps' buffers
/// and pools, as the hooks know them): the check reports the bytes that
/// differ by them. The hooks tell it at each frame flip.
pub fn regions(named: &[Region]) {
    #[cfg(feature = "diagnostics")]
    if check_on() {
        let mut feed = feed();
        if feed.regions.len() != named.len() || feed.regions.iter().zip(named).any(|(a, b)| (a.from, a.to) != (b.from, b.to)) {
            feed.regions = named.to_vec();
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = named;
}

/// The title's frame heaps flipped (after the flip's own [`written`]
/// calls): with the check, title memory is compared with what went up, the
/// flip is counted ([`FLIPS`]), and the differing ranges of lists' reads
/// that are followed far enough are settled ([`Follow::flipped`]).
pub fn flipped() {
    #[cfg(feature = "diagnostics")]
    crate::passrec::flip();
    #[cfg(feature = "diagnostics")]
    if check_on() && on() {
        check();
        let flips = FLIPS.fetch_add(1, Ordering::Relaxed) + 1;
        let lines = feed().follow.flipped(flips);
        for line in lines {
            tracing::debug!("{line}");
        }
    }
}

/// The check's counts since the last report: flips checked, bytes that
/// differed, the 4 KiB pages they lay in, and of the bytes those in the
/// card's own ranges.
#[cfg(feature = "diagnostics")]
static CHECKED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// At a flip, with the check: title memory over the heap's range but the
/// transient pool against the model, under the feed's lock (no announcement
/// changes either meanwhile). One line when something differs: the bytes,
/// the 4 KiB pages they lie in, those in the card's own ranges, and the
/// first sixteen differing bytes with what went up and what is there now.
#[cfg(feature = "diagnostics")]
fn check() {
    const CHUNK: usize = 1 << 20;
    let feed = feed();
    let (Some(heap), Some(model)) = (&feed.heap, &feed.model) else { return };
    let transient = (TRANSIENT[0].load(Ordering::Relaxed) as usize, TRANSIENT[1].load(Ordering::Relaxed) as usize);
    // Not before the transient pool is known: its pages would be compared.
    if transient.0 >= transient.1 {
        return;
    }
    let skip = [transient];
    // The bytes that differ, by named part; the last count is of those in
    // none.
    let mut by_part = vec![0u64; feed.regions.len() + 1];
    let cards_own = cards_own_read();
    let own = |at: usize| {
        let i = cards_own.now.partition_point(|&(_, b)| b <= at);
        cards_own.now.get(i).is_some_and(|&(a, _)| a <= at)
    };
    let mut now = vec![0u8; CHUNK];
    let (mut bytes, mut pages, mut in_own, mut unread) = (0u64, 0u64, 0u64, 0u64);
    let mut last_page = usize::MAX;
    // The first differing bytes: the address, what went up, what title
    // memory holds.
    let mut first: Vec<(usize, u8, u8)> = Vec::new();
    for (a, b) in outside(heap.start, heap.end, &skip) {
        let mut at = a;
        while at < b {
            let n = (b - at).min(CHUNK);
            let now = &mut now[..n];
            if !crate::safecopy::copy_known(at as *const u8, now.as_mut_ptr(), n) && !crate::host::read_title(at as *const u8, now) {
                unread += n as u64;
                at += n;
                continue;
            }
            let was = &model[at - heap.start..at - heap.start + n];
            if now != was {
                for (i, (&is, &went)) in now.iter().zip(was).enumerate().filter(|(_, (x, y))| x != y) {
                    let address = at + i;
                    bytes += 1;
                    if address >> 12 != last_page {
                        last_page = address >> 12;
                        pages += 1;
                    }
                    in_own += u64::from(own(address));
                    let part = feed.regions.iter().position(|r| (r.from..r.to).contains(&address));
                    by_part[part.unwrap_or(feed.regions.len())] += 1;
                    if first.len() < 16 {
                        first.push((address, went, is));
                    }
                }
            }
            at += n;
        }
    }
    let parts: Vec<String> = by_part
        .iter()
        .enumerate()
        .filter(|(_, n)| **n > 0)
        .map(|(i, n)| format!("{} {n}", feed.regions.get(i).map_or("elsewhere in the heap", |r| r.name)))
        .collect();
    drop(feed);
    for (c, v) in CHECKED.iter().zip([1, bytes, pages, in_own]) {
        c.fetch_add(v, Ordering::Relaxed);
    }
    if bytes > 0 || unread > 0 {
        let first: Vec<String> = first.iter().map(|(a, went, is)| format!("{a:#x} {went:02x}>{is:02x}")).collect();
        tracing::debug!(
            "the fed graphics heap at the flip: {bytes} bytes of title memory differ from what went up, in {pages} pages \
             of 4 KiB, {in_own} of them in the card's own ranges; by part: {}; the first (address, the byte that went \
             up > the byte there now) {}; {unread} bytes could not be read",
            parts.join(", "),
            first.join(", ")
        );
    }
}

/// The frame heaps' flips since the check began ([`flipped`]): the clock
/// the check measures lists and announcements by. The title records the
/// lists of frame k between the flip that begins k and the next one, and
/// states frame k's frame-heap bytes final at its write-back job (after
/// the first flip) and at the next flip's ranges.
#[cfg(feature = "diagnostics")]
static FLIPS: AtomicU64 = AtomicU64::new(0);

/// A program whose bind asked for a range: its stage and the first 8 bytes
/// of its hash, as other lines print programs.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Program {
    stage: &'static str,
    hash: u64,
}

#[cfg(feature = "diagnostics")]
fn program_words(program: Option<Program>) -> String {
    match program {
        Some(p) => format!("{} {:016x}", p.stage, p.hash),
        None => "no program (a bind outside a stage's roots and tables)".to_owned(),
    }
}

#[cfg(feature = "diagnostics")]
thread_local! {
    /// With the check: the program whose stage this thread binds
    /// ([`Binding`]).
    static PROGRAM: std::cell::Cell<Option<Program>> = const { std::cell::Cell::new(None) };
    /// With the check: the submission this thread prepares: its host
    /// queue ([`Submitting`], `usize::MAX` none), and whether its lists are
    /// a part a queue held behind a wait and released ([`Released`]).
    static SUBMITTING: std::cell::Cell<(usize, bool)> = const { std::cell::Cell::new((usize::MAX, false)) };
}

/// With the check, while a stage of a draw or dispatch is bound
/// (`crate::draw`, `State::bind`): the asks of the fed heap this thread
/// makes meanwhile are that stage's program's. Nothing without the check.
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Binding(Option<Option<Program>>);

#[cfg(feature = "diagnostics")]
impl Binding {
    /// The stage `stage` of the program whose hash is `hash` (as logged).
    pub(crate) fn stage(stage: &'static str, hash: &str) -> Binding {
        if !check_on() {
            return Binding(None);
        }
        let hash = hash.get(..16).and_then(|h| u64::from_str_radix(h, 16).ok()).unwrap_or(0);
        Binding(Some(PROGRAM.replace(Some(Program { stage, hash }))))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Binding {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            PROGRAM.set(before);
        }
    }
}

/// With the check, while `Host::submit` prepares a submission on this
/// thread: the host queue its lists go to (`crate::queues`).
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Submitting(Option<usize>);

#[cfg(feature = "diagnostics")]
impl Submitting {
    pub(crate) fn to(queue: usize) -> Submitting {
        if !check_on() {
            return Submitting(None);
        }
        let (before, held) = SUBMITTING.get();
        SUBMITTING.set((queue, held));
        Submitting(Some(before))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Submitting {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            SUBMITTING.set((before, SUBMITTING.get().1));
        }
    }
}

/// With the check, while a part a queue held behind a wait is submitted
/// (`crate::queue::release_held`): its lists are such a part.
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Released(Option<bool>);

#[cfg(feature = "diagnostics")]
impl Released {
    pub(crate) fn part() -> Released {
        if !check_on() {
            return Released(None);
        }
        let (queue, before) = SUBMITTING.get();
        SUBMITTING.set((queue, true));
        Released(Some(before))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Released {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            SUBMITTING.set((SUBMITTING.get().0, before));
        }
    }
}

/// Who asked for a range: the bind's kind (`crate::askwhy`), and the
/// program whose bind it was.
#[cfg(feature = "diagnostics")]
type Asker = (&'static str, Option<Program>);

/// With the check: the ranges of the fed heap a list's binds read (each
/// ask of the fed heap's copy, `Shadow::refresh`), each once, compared with
/// the model at the list's submission ([`Reads::check`]). Left out: asks
/// that declare no size, asks of what the card writes (unordered views, a
/// copy's destination), asks spanning a whole copy, and asks of more than
/// [`reads::WIDEST`] bytes (a view of a pool, a frame heap or the heap
/// itself that its stage reads a part of by an index: most of it is other
/// lists' memory, some still being written), each counted. A range asked
/// for twice in a list is its first asker's.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(crate) struct Reads {
    /// The first address, the bytes, and who asked.
    ranges: Vec<(u64, u64, Asker)>,
    seen: std::collections::HashSet<(u64, u64)>,
    /// [`FLIPS`] when the first range was noted: the frame the list's
    /// binds were recorded in.
    recorded: u64,
}

/// The reads' counts since the last report: ranges compared and their
/// bytes; ranges that differed, their differing bytes, and of the ranges
/// those in the transient pool; asks left out for no size, for their kind;
/// ranges cut for the card's own memory; ranges that could not be read;
/// asks left out for their width.
#[cfg(feature = "diagnostics")]
static READS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
#[cfg(feature = "diagnostics")]
mod reads {
    pub(super) const RANGES: usize = 0;
    pub(super) const BYTES: usize = 1;
    pub(super) const DIFFER: usize = 2;
    pub(super) const DIFFER_BYTES: usize = 3;
    pub(super) const DIFFER_TRANSIENT: usize = 4;
    pub(super) const NO_SIZE: usize = 5;
    pub(super) const KIND: usize = 6;
    pub(super) const OWN: usize = 7;
    pub(super) const UNREAD: usize = 8;
    pub(super) const WIDE: usize = 9;
    /// The bytes of the widest ask compared.
    pub(super) const WIDEST: u64 = 1 << 20;
    /// The differing ranges said in full between two reports, at most:
    /// this many for each part of the heap, none of them said before (the
    /// ranges of a run's start do not use up the world's).
    pub(super) const SAID_MOST: u32 = 8;
    /// And in a whole run, at most: each differing range is looked for
    /// among those said.
    pub(super) const SAID_IN_ALL: usize = 1024;
    /// The readers the report names, the most differing ranges first.
    pub(super) const READERS_SAID: usize = 16;
}

/// The list being submitted, for the check ([`Reads::check`]): its host
/// queue (`usize::MAX`: not known), whether it is a part a queue held and
/// released, its submission's number (`crate::host::started`), and
/// [`FLIPS`] when its binds were recorded.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Sent {
    queue: usize,
    held: bool,
    number: u64,
    recorded: u64,
}

/// A reader of a differing range in the tally: who asked, the heap's part,
/// the host queue, whether the list was a released part, and whether it was
/// submitted after a flip that followed the recording of its binds.
#[cfg(feature = "diagnostics")]
type ReaderKey = (Asker, &'static str, usize, bool, bool);

/// The differing ranges and their differing bytes since the last report, by
/// reader.
#[cfg(feature = "diagnostics")]
static READS_BY: Mutex<Vec<(ReaderKey, (u64, u64))>> = Mutex::new(Vec::new());

/// The differing ranges said in full so far (their first address and
/// bytes), and how many of each part of the heap since the last report
/// ([`reads::SAID_MOST`]).
#[cfg(feature = "diagnostics")]
type Said = (Vec<(usize, usize)>, Vec<(&'static str, u32)>);
#[cfg(feature = "diagnostics")]
static READS_SAID: Mutex<Said> = Mutex::new((Vec::new(), Vec::new()));

/// Whether the differing range `[a, b)` in `part` is to be said in full:
/// not said before, and its part's count not full.
#[cfg(feature = "diagnostics")]
fn say(a: usize, b: usize, part: &'static str) -> bool {
    let mut said = READS_SAID.lock().unwrap_or_else(|e| e.into_inner());
    let (ranges, parts) = &mut *said;
    if ranges.len() >= reads::SAID_IN_ALL || ranges.contains(&(a, b - a)) {
        return false;
    }
    let at = match parts.iter().position(|(p, _)| *p == part) {
        Some(at) => at,
        None => {
            parts.push((part, 0));
            parts.len() - 1
        }
    };
    if parts[at].1 >= reads::SAID_MOST {
        return false;
    }
    parts[at].1 += 1;
    ranges.push((a, b - a));
    true
}

#[cfg(feature = "diagnostics")]
impl Reads {
    /// A bind asks for `len` bytes at title address `address` of the fed
    /// heap (cut to the heap's end), by `ask`, for the program this thread
    /// binds ([`Binding`]).
    pub(crate) fn note(&mut self, address: u64, len: u64, ask: crate::askwhy::Ask) {
        use crate::askwhy::Who;
        if matches!(ask.who(), Who::RootUav | Who::TableUav | Who::CopyDest | Who::HeapViews | Who::RtWhole) {
            READS[reads::KIND].fetch_add(1, Ordering::Relaxed);
            return;
        }
        let Some(declared) = ask.declared() else {
            READS[reads::NO_SIZE].fetch_add(1, Ordering::Relaxed);
            return;
        };
        let len = len.min(declared);
        if len > reads::WIDEST {
            READS[reads::WIDE].fetch_add(1, Ordering::Relaxed);
            return;
        }
        if len != 0 && self.seen.insert((address, len)) {
            if self.ranges.is_empty() {
                self.recorded = FLIPS.load(Ordering::Relaxed);
            }
            self.ranges.push((address, len, (ask.who_words(), PROGRAM.get())));
        }
    }

    /// At the list's submission, before the copies queued are sent: each
    /// range's bytes in title memory against the model, the submission
    /// as this thread prepares it ([`Submitting`], [`Released`]).
    pub(crate) fn check(&mut self) {
        if !self.ranges.is_empty() {
            let (queue, held) = SUBMITTING.get();
            compare(&self.ranges, Sent { queue, held, number: crate::host::started(), recorded: self.recorded });
        }
        self.ranges.clear();
        self.seen.clear();
    }

    /// At the list's reset.
    pub(crate) fn reuse(&mut self) {
        use crate::host::Reuse;
        self.ranges.reuse();
        self.seen.reuse();
    }
}

/// Differing bytes less than this far apart are one run.
#[cfg(feature = "diagnostics")]
const RUN_GAP: usize = 16;
/// The runs of a differing range said and followed, at most: its first.
#[cfg(feature = "diagnostics")]
const RUNS: usize = 8;
/// The bytes of title memory kept from a run's start at the submission,
/// against which an announcement's are held ([`Stated::same`]).
#[cfg(feature = "diagnostics")]
const SAMPLE: usize = 16;
/// The flips after a submission over which its differing ranges are
/// followed: as many as a frame heap has buffers at most, so a range of a
/// frame heap is not followed into its buffer's next frame.
#[cfg(feature = "diagnostics")]
const FOLLOW_FLIPS: u64 = 3;
/// The differing ranges followed at once, at most; more are counted.
#[cfg(feature = "diagnostics")]
const FOLLOW_MOST: usize = 4096;

/// An announcement ([`written`]) that covered the first byte of a run of
/// differing bytes after the list's submission.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Stated {
    event: Event,
    /// Whether the list's flight had landed (`crate::host::finished`).
    landed: bool,
    /// Flips between the submission and the announcement.
    flips: u64,
    /// Whether the announcement carried, from the run's start, the bytes
    /// title memory held at the submission: the bytes the list was sent
    /// beside are the ones the title stated final then.
    same: bool,
}

/// A run of differing bytes of a followed range: title memory `[from, to)`,
/// the first [`SAMPLE`] bytes from `from` at the submission (`n` of them),
/// and the first announcement that covered `from`.
#[cfg(feature = "diagnostics")]
struct Run {
    from: usize,
    to: usize,
    now: [u8; SAMPLE],
    n: u8,
    stated: Option<Stated>,
}

/// A differing range of a list's reads, followed from the list's
/// submission until each of its runs is stated or [`FOLLOW_FLIPS`] flips
/// have passed.
#[cfg(feature = "diagnostics")]
struct Followed {
    /// Its number in the lines.
    id: u64,
    /// Whether the range was said in full: its outcome is said too.
    said: bool,
    /// Title memory `[at, at + len)`, in the heap's part `part`.
    at: usize,
    len: usize,
    part: &'static str,
    asker: Asker,
    sent: Sent,
    /// [`FLIPS`] at the submission.
    flip: u64,
    runs: Vec<Run>,
    /// The range's runs beyond those followed.
    more: u32,
}

#[cfg(feature = "diagnostics")]
impl Followed {
    /// The line said when a range said in full is settled.
    fn line(&self) -> String {
        let stated = self.runs.iter().filter(|r| r.stated.is_some()).count();
        let runs: Vec<String> = self
            .runs
            .iter()
            .map(|r| {
                let place = format!("+{:#x} ({} bytes)", r.from - self.at, r.to - r.from);
                match r.stated {
                    None => format!("{place}: not stated"),
                    Some(s) => format!(
                        "{place}: {} {} {} flips after the submission, {} bytes",
                        s.event.words(),
                        if s.landed { "after its flight landed," } else { "before its flight landed," },
                        s.flips,
                        if s.same { "the same" } else { "other" },
                    ),
                }
            })
            .collect();
        format!(
            "the fed graphics heap's range {} ({:#x} bytes at {:#x} in {}, read by a {} of {}, submission {}) followed to the \
             title's statements: {stated} of its first {} runs of differing bytes (of {}) stated by the flip {FOLLOW_FLIPS} \
             after the submission: {}",
            self.id,
            self.len,
            self.at,
            self.part,
            self.asker.0,
            program_words(self.asker.1),
            self.sent.number,
            self.runs.len(),
            self.runs.len() + self.more as usize,
            runs.join(", "),
        )
    }
}

/// The outcome of a settled range, by its first run: stated before the
/// list's flight landed (the same bytes, other bytes), after it landed and
/// before the next flip (same, other), by flip [`FOLLOW_FLIPS`] (same,
/// other), or not by then.
#[cfg(feature = "diagnostics")]
const OUTCOMES: usize = 7;

#[cfg(feature = "diagnostics")]
fn outcome(stated: Option<Stated>) -> usize {
    match stated {
        Some(s) if !s.landed => usize::from(!s.same),
        Some(s) if s.flips == 0 => 2 + usize::from(!s.same),
        Some(s) => 4 + usize::from(!s.same),
        None => 6,
    }
}

/// The ranges settled since the last report, by the heap's part, whether
/// the list was submitted after a flip that followed its recording, and
/// whether it was a released part ([`outcome`]); and the differing ranges
/// not followed ([`FOLLOW_MOST`]).
#[cfg(feature = "diagnostics")]
type OutcomeKey = (&'static str, bool, bool);
#[cfg(feature = "diagnostics")]
static SETTLED: Mutex<Vec<(OutcomeKey, [u64; OUTCOMES])>> = Mutex::new(Vec::new());
#[cfg(feature = "diagnostics")]
static UNFOLLOWED: AtomicU64 = AtomicU64::new(0);

/// The differing ranges being followed, under the feed's lock: a range is
/// added at its list's submission ([`compare`]), every announcement queued
/// marks the runs whose first byte it covers ([`Follow::stated`]), and at
/// each flip the ranges whose runs are all stated, or whose
/// [`FOLLOW_FLIPS`] flips have passed, are settled ([`Follow::flipped`]).
#[cfg(feature = "diagnostics")]
struct Follow {
    ranges: Vec<Followed>,
    /// Each followed run's first byte, its range's place in `ranges` and
    /// its place in that range's runs; sorted by the first byte when
    /// `sorted`.
    index: Vec<(usize, u32, u8)>,
    sorted: bool,
    next: u64,
}

#[cfg(feature = "diagnostics")]
impl Follow {
    const fn new() -> Follow {
        Follow { ranges: Vec::new(), index: Vec::new(), sorted: true, next: 0 }
    }

    /// A differing range `[at, at + now.len())` of a list's reads at its
    /// submission: `runs` its first runs of differing bytes (offsets from
    /// `at`), `more` the others, `now` title memory over it. Its number,
    /// unless [`FOLLOW_MOST`] are followed already.
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        at: usize,
        now: &[u8],
        part: &'static str,
        asker: Asker,
        sent: Sent,
        runs: &[(usize, usize)],
        more: u32,
        said: bool,
    ) -> Option<u64> {
        if self.ranges.len() >= FOLLOW_MOST {
            UNFOLLOWED.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let id = self.next;
        self.next += 1;
        let place = self.ranges.len() as u32;
        let index = &mut self.index;
        let runs = runs
            .iter()
            .enumerate()
            .map(|(k, &(from, to))| {
                let n = SAMPLE.min(now.len() - from);
                let mut sample = [0; SAMPLE];
                sample[..n].copy_from_slice(&now[from..from + n]);
                index.push((at + from, place, k as u8));
                Run { from: at + from, to: at + to, now: sample, n: n as u8, stated: None }
            })
            .collect();
        self.sorted = false;
        self.ranges.push(Followed {
            id,
            said,
            at,
            len: now.len(),
            part,
            asker,
            sent,
            flip: FLIPS.load(Ordering::Relaxed),
            runs,
            more,
        });
        Some(id)
    }

    /// An announcement `event` of `[from, to)` was queued, its bytes now in
    /// `model` (the heap's from `start`): each followed run whose first
    /// byte it covers and that nothing stated yet is stated by it.
    fn stated(&mut self, from: usize, to: usize, event: Event, model: &[u8], start: usize) {
        if self.index.is_empty() {
            return;
        }
        if !self.sorted {
            self.index.sort_unstable_by_key(|r| r.0);
            self.sorted = true;
        }
        let Follow { ranges, index, .. } = self;
        let (flips, finished) = (FLIPS.load(Ordering::Relaxed), crate::host::finished());
        let first = index.partition_point(|r| r.0 < from);
        for &(at, place, k) in index[first..].iter().take_while(|r| r.0 < to) {
            let range = &mut ranges[place as usize];
            let run = &mut range.runs[usize::from(k)];
            if run.stated.is_some() {
                continue;
            }
            let n = usize::from(run.n).min(to - at);
            run.stated = Some(Stated {
                event,
                landed: finished >= range.sent.number,
                flips: flips.saturating_sub(range.flip),
                same: model[at - start..at - start + n] == run.now[..n],
            });
        }
    }

    /// Flip `now` ([`FLIPS`]): the ranges whose runs are all stated, or
    /// whose [`FOLLOW_FLIPS`] flips have passed, are settled and counted;
    /// the lines of those said in full come back.
    fn flipped(&mut self, now: u64) -> Vec<String> {
        let mut lines = Vec::new();
        let before = self.ranges.len();
        let mut settled = SETTLED.lock().unwrap_or_else(|e| e.into_inner());
        self.ranges.retain(|r| {
            if now < r.flip + FOLLOW_FLIPS && r.runs.iter().any(|run| run.stated.is_none()) {
                return true;
            }
            let key = (r.part, r.flip > r.sent.recorded, r.sent.held);
            let at = match settled.iter().position(|(k, _)| *k == key) {
                Some(at) => at,
                None => {
                    settled.push((key, [0; OUTCOMES]));
                    settled.len() - 1
                }
            };
            settled[at].1[outcome(r.runs.first().and_then(|run| run.stated))] += 1;
            if r.said {
                lines.push(r.line());
            }
            false
        });
        if self.ranges.len() != before {
            self.index.clear();
            for (place, r) in self.ranges.iter().enumerate() {
                for (k, run) in r.runs.iter().enumerate() {
                    self.index.push((run.from, place as u32, k as u8));
                }
            }
            self.sorted = false;
        }
        lines
    }
}

/// The ranges a list being submitted reads in the fed heap (the first
/// address, the bytes, who asked), outside the card's own: title memory now
/// against the model, under the feed's lock (every announcement so far is
/// in the model, and its copy goes ahead of the submission). A range that
/// differs is counted by its reader ([`ReaderKey`]), followed ([`Follow`]),
/// and the first [`reads::SAID_MOST`] apart ones of each part since the
/// last report are said with
/// the list's submission, the runs of differing bytes, and sixteen bytes of
/// both from the first that differs.
#[cfg(feature = "diagnostics")]
fn compare(ranges: &[(u64, u64, Asker)], sent: Sent) {
    let add = |at: usize, n: u64| {
        READS[at].fetch_add(n, Ordering::Relaxed);
    };
    let mut feed = feed();
    let Feed { heap, model, follow, regions, .. } = &mut *feed;
    let cards_own = cards_own_read();
    let (Some(heap), Some(model)) = (heap.as_ref(), model.as_ref()) else { return };
    let transient = (TRANSIENT[0].load(Ordering::Relaxed) as usize, TRANSIENT[1].load(Ordering::Relaxed) as usize);
    let late = FLIPS.load(Ordering::Relaxed).saturating_sub(sent.recorded);
    let mut now: Vec<u8> = Vec::new();
    for &(address, len, asker) in ranges {
        let (from, to) = ((address as usize).max(heap.start), (address.saturating_add(len) as usize).min(heap.end));
        if from >= to {
            continue;
        }
        let pieces = outside(from, to, cards_own.now.as_slice());
        if pieces.iter().map(|&(a, b)| b - a).sum::<usize>() < to - from {
            add(reads::OWN, 1);
        }
        for (a, b) in pieces {
            now.resize(b - a, 0);
            if !crate::safecopy::copy_known(a as *const u8, now.as_mut_ptr(), b - a) && !crate::host::read_title(a as *const u8, &mut now) {
                add(reads::UNREAD, 1);
                continue;
            }
            add(reads::RANGES, 1);
            add(reads::BYTES, (b - a) as u64);
            let went = &model[a - heap.start..b - heap.start];
            if now.as_slice() == went {
                continue;
            }
            // The differing bytes, and their runs (offsets from `a`): the
            // first [`RUNS`] kept, the others counted.
            let mut runs: Vec<(usize, usize)> = Vec::new();
            let (mut differing, mut more, mut end, mut kept) = (0u64, 0u32, None::<usize>, false);
            for (i, _) in now.iter().zip(went).enumerate().filter(|(_, (x, y))| x != y) {
                differing += 1;
                if end.is_some_and(|e| i < e + RUN_GAP) {
                    if kept && let Some(run) = runs.last_mut() {
                        run.1 = i + 1;
                    }
                } else {
                    kept = runs.len() < RUNS;
                    if kept {
                        runs.push((i, i + 1));
                    } else {
                        more += 1;
                    }
                }
                end = Some(i + 1);
            }
            let first = runs.first().map_or(0, |r| r.0);
            let in_transient = (transient.0..transient.1).contains(&a);
            let part = if in_transient {
                "the transient pool"
            } else {
                regions.iter().find(|r| (r.from..r.to).contains(&a)).map_or("elsewhere in the heap", |r| r.name)
            };
            add(reads::DIFFER, 1);
            add(reads::DIFFER_BYTES, differing);
            add(reads::DIFFER_TRANSIENT, u64::from(in_transient));
            {
                let key = (asker, part, sent.queue, sent.held, late > 0);
                let mut by = READS_BY.lock().unwrap_or_else(|e| e.into_inner());
                match by.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, n)) => {
                        n.0 += 1;
                        n.1 += differing;
                    }
                    None => by.push((key, (1, differing))),
                }
            }
            let said = say(a, b, part);
            let id = follow.add(a, &now, part, asker, sent, &runs, more, said);
            if said {
                let hex = |bytes: &[u8]| bytes[first..bytes.len().min(first + 16)].iter().map(|b| format!("{b:02x}")).collect::<String>();
                let places: Vec<String> = runs.iter().map(|&(x, y)| format!("+{x:#x} ({} bytes)", y - x)).collect();
                tracing::warn!(
                    "the fed graphics heap at a list's submission (frame {}, submission {} to the {} queue{}, {late} flips after \
                     its binds were recorded): the {:#x} bytes at {a:#x} in {part} that a {} of {} reads differ from what \
                     went up in {differing} bytes, in {} runs (bytes under {RUN_GAP} apart are one run), the first {}; at \
                     +{first:#x}: went up {}, there now {}; the ask was {len:#x} bytes at {address:#x}; {}",
                    crate::frame::current(),
                    sent.number,
                    queue_words(sent.queue),
                    if sent.held { ", a part held behind a wait and released" } else { "" },
                    b - a,
                    asker.0,
                    program_words(asker.1),
                    runs.len() + more as usize,
                    places.join(", "),
                    hex(went),
                    hex(&now),
                    match id {
                        Some(id) => format!("followed as range {id}"),
                        None => format!("not followed ({FOLLOW_MOST} are)"),
                    },
                );
            }
        }
    }
}

/// A host queue's name for the check's lines.
#[cfg(feature = "diagnostics")]
fn queue_words(queue: usize) -> &'static str {
    if queue == usize::MAX { "unknown" } else { crate::queues::name(queue) }
}

/// The diagnostics report's lines of the check ([`CHECKED`], [`READS`],
/// [`SETTLED`]), per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if !check_on() {
        return;
    }
    let [flips, bytes, pages, own] = CHECKED.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    tracing::debug!(
        "the fed graphics heap's check per frame: {flips:.2} flips checked, {bytes:.0} bytes of title memory differing \
         from what went up, in {pages:.1} pages of 4 KiB, {own:.0} of the bytes in the card's own ranges"
    );
    let r = READS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    let mut by = std::mem::take(&mut *READS_BY.lock().unwrap_or_else(|e| e.into_inner()));
    by.sort_unstable_by_key(|&(_, (ranges, _))| std::cmp::Reverse(ranges));
    let (named, rest) = by.split_at(by.len().min(reads::READERS_SAID));
    let mut readers: Vec<String> = named
        .iter()
        .map(|&(((who, program), part, queue, held, late), (ranges, bytes))| {
            format!(
                "a {who} of {} in {part}, {} queue{}{}: {ranges} ({bytes} bytes)",
                program_words(program),
                queue_words(queue),
                if held { ", released parts" } else { "" },
                if late { ", submitted after a flip since their recording" } else { "" },
            )
        })
        .collect();
    if !rest.is_empty() {
        readers.push(format!(
            "{} other readers: {} ({} bytes)",
            rest.len(),
            rest.iter().map(|(_, (n, _))| n).sum::<u64>(),
            rest.iter().map(|(_, (_, b))| b).sum::<u64>()
        ));
    }
    tracing::debug!(
        "the fed graphics heap's reads at lists' submissions per frame: {:.1} ranges ({:.2} MB) of binds compared with \
         what went up, {:.2} differing ({:.1} bytes), {:.2} of them in the transient pool; not compared: {:.1} asks with \
         no size, {:.1} of what the card writes or of a whole copy, {:.1} wider than {} bytes, {:.2} ranges cut for the \
         card's own memory, {:.2} not readable; differing since the last line, by reader (ranges, not per frame): [{}]; \
         said in full since the start {} (at most {} apart ones of each part between two lines)",
        r[reads::RANGES],
        r[reads::BYTES] / 1e6,
        r[reads::DIFFER],
        r[reads::DIFFER_BYTES],
        r[reads::DIFFER_TRANSIENT],
        r[reads::NO_SIZE],
        r[reads::KIND],
        r[reads::WIDE],
        reads::WIDEST,
        r[reads::OWN],
        r[reads::UNREAD],
        readers.join(", "),
        READS_SAID.lock().unwrap_or_else(|e| e.into_inner()).0.len(),
        reads::SAID_MOST,
    );
    READS_SAID.lock().unwrap_or_else(|e| e.into_inner()).1.clear();
    let settled = std::mem::take(&mut *SETTLED.lock().unwrap_or_else(|e| e.into_inner()));
    let settled: Vec<String> = settled
        .iter()
        .map(|&((part, late, held), n)| {
            format!(
                "{part}, lists submitted {}{}: before their flights landed {}/{}, after and before the next flip {}/{}, by \
                 flip {FOLLOW_FLIPS} {}/{}, not stated {}",
                if late { "after a flip since their recording" } else { "in the frame they were recorded in" },
                if held { ", released parts" } else { "" },
                n[0],
                n[1],
                n[2],
                n[3],
                n[4],
                n[5],
                n[6],
            )
        })
        .collect();
    tracing::debug!(
        "the fed graphics heap's differing ranges settled since the last line (ranges, not per frame), by the first \
         announcement after the submission that covered the first byte of their first run of differing bytes, the \
         same/other bytes as title memory held there at the submission: [{}]; {} differing ranges not followed",
        settled.join("; "),
        UNFOLLOWED.swap(0, Ordering::Relaxed),
    );
}

/// For the frame line, when the heap is fed: per frame, the copies queued
/// and their megabytes by [`Event`], the ranges refused and dropped, and
/// the microseconds announcements held the feed's lock. (What the copy
/// queue was sent, and the submissions put behind it: `crate::host`
/// `copy_line`.)
pub(crate) fn line(frames: f64) {
    let c: [u64; COUNTED] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    if !made() {
        return;
    }
    let n = |v: u64| v as f64 / frames;
    let mb = |v: u64| v as f64 / 1e6 / frames;
    let e = |event: Event| (n(c[2 * event as usize]), mb(c[2 * event as usize + 1]));
    let [w, f, r, k, t, m, p, i, l] = [
        Event::WriteBack,
        Event::Flip,
        Event::TransientRelease,
        Event::TransientKick,
        Event::TransientRetired,
        Event::Material,
        Event::RecordPool,
        Event::InstanceLists,
        Event::Layer,
    ]
    .map(e);
    tracing::debug!(
        "the fed graphics heap per frame: copies queued (MB) at cache write-backs {:.1} ({:.2}), the frame heaps' flip \
         {:.1} ({:.2}), transient releases {:.1} ({:.2}), transient kicks {:.1} ({:.2}), retired transient pages still held at an \
         enqueue {:.1} ({:.2}), the material constants {:.1} \
         ({:.2}), the record pool {:.1} ({:.2}), views' instance lists {:.1} ({:.2}), writes of ours {:.1} ({:.2}); ranges refused in the card's own \
         memory {:.2} ({:.3} MB), dropped before \
         the card buffer was made {:.2} ({:.3} MB); the feed's lock held by announcements {:.0} microseconds (counted with SIMONE_CARD_TIMES only); reads of \
         title memory that faulted {:.2}; written directly into the card's memory by the CPU (SIMONE_FEED_CVV) {:.1} \
         ({:.2} MB)",
        w.0,
        w.1,
        f.0,
        f.1,
        r.0,
        r.1,
        k.0,
        k.1,
        t.0,
        t.1,
        m.0,
        m.1,
        p.0,
        p.1,
        i.0,
        i.1,
        l.0,
        l.1,
        n(c[REFUSED]),
        mb(c[REFUSED + 1]),
        n(c[DROPPED]),
        mb(c[DROPPED + 1]),
        n(c[HELD_US]),
        n(c[FAULTED]),
        n(c[DIRECT_WRITES]),
        mb(c[DIRECT_WRITES + 1]),
    );
    lie_line(frames, (n(c[DIRECT_WRITES]), mb(c[DIRECT_WRITES + 1])));
}

/// How the copies of the sends since the last line lie in the card buffer
/// ([`lie`]): sends, their copies; of the copies, sorted by where they go
/// in their send and each held against the furthest byte those before it
/// reach, those that begin before it, at it (and of these, those whose
/// upload piece also begins where that copy's ends), within [`LIE_NEAR`]
/// bytes behind it and those bytes, within [`LIE_CLOSE`] and those bytes,
/// and further.
static LIE: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
const LIE_NEAR: u64 = 64;
const LIE_CLOSE: u64 = 4096;

/// Counts how the copies of one send lie in the card buffer ([`LIE`]), for
/// what fewer and larger copies could be: copies that touch are one copy
/// if their upload pieces touch as well; copies with a gap between are one
/// only by a copy that writes the gap too.
fn lie(queued: &[Queued]) {
    let mut order: Vec<&Queued> = queued.iter().collect();
    order.sort_unstable_by_key(|q| q.at);
    let mut counts = [0u64; 10];
    (counts[0], counts[1]) = (1, order.len() as u64);
    // The copy before that reaches furthest.
    let mut reach: Option<&Queued> = None;
    for q in order {
        if let Some(r) = reach {
            let end = r.at + r.len;
            match q.at.checked_sub(end) {
                None => counts[2] += 1,
                Some(0) => {
                    counts[3] += 1;
                    counts[4] += u64::from(q.buffer == r.buffer && q.offset == r.offset + r.len);
                }
                Some(gap) if gap <= LIE_NEAR => (counts[5], counts[6]) = (counts[5] + 1, counts[6] + gap),
                Some(gap) if gap <= LIE_CLOSE => (counts[7], counts[8]) = (counts[7] + 1, counts[8] + gap),
                Some(_) => counts[9] += 1,
            }
            if q.at + q.len <= end {
                continue;
            }
        }
        reach = Some(q);
    }
    for (sum, n) in LIE.iter().zip(counts) {
        sum.fetch_add(n, Ordering::Relaxed);
    }
}

/// Behind [`line`], where sends were counted ([`lie`]).
///
/// `direct`: the announcements' direct writes into the card's memory
/// (`SIMONE_FEED_CVV`) per frame, and their megabytes. With the direct write
/// on, the sends and their copies fall to 0 (the proof that the path is
/// used), and this says what went up instead.
fn lie_line(frames: f64, direct: (f64, f64)) {
    let c = LIE.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    if c[0] == 0.0 && !(direct.0 > 0.0 && crate::cardzones::times()) {
        return;
    }
    tracing::info!(
        "the fed graphics heap's copies by where they lie (SIMONE_CARD_TIMES), per frame: {:.1} sends of {:.1} copies; sorted by where they go in their send, each against the furthest byte those before it reach: {:.1} begin          before it, {:.1} at it ({:.1} of them with their upload pieces touching too), {:.1} within {LIE_NEAR} bytes          behind it ({:.0} bytes between), {:.1} within {LIE_CLOSE} ({:.1} KB between), {:.1} further; the first of          each send and those further make {:.1} blocks; written directly into the card's memory by the CPU, with no copy (SIMONE_FEED_CVV): {:.1} writes ({:.2} MB)",
        c[0],
        c[1],
        c[2],
        c[3],
        c[4],
        c[5],
        c[6],
        c[7],
        c[8] / 1e3,
        c[9],
        c[0] + c[9],
        direct.0,
        direct.1,
    );
}

/// `sfence`: the write-combining buffers of this thread are drained, so the
/// bytes it stored to write-combined card memory are posted to the bus
/// before any store after it.
#[inline]
fn sfence() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: `sfence` has no precondition.
    unsafe {
        std::arch::x86_64::_mm_sfence();
    }
    #[cfg(not(target_arch = "x86_64"))]
    std::sync::atomic::fence(Ordering::SeqCst);
}

/// Ahead of the lists of a host submission (`Host::behind_copies`): with the
/// direct write, an `sfence`. The announcing threads each ended theirs with
/// one ([`written`]), so this holds the stores of the submitting thread
/// itself (a write of the layer's own, [`layer_wrote`]) and is a plain
/// `sfence`, cheap with nothing in the buffers. With the heap not written
/// directly it is one relaxed load.
#[inline]
pub(crate) fn fence_direct() {
    if DIRECT.load(Ordering::Relaxed) {
        sfence();
    }
}

/// Whether copies wait for a submission ([`send`]).
pub(crate) fn queued() -> bool {
    QUEUED.load(Ordering::Acquire)
}

/// Invokes `on_taken(arena)` once per original staging cut represented by
/// `queued` (accounting for coalesced [`Queued::pieces`]).
fn take_queued_pieces<T>(
    queued: &[T],
    mut arena_and_pieces: impl FnMut(&T) -> (Option<usize>, u32),
    mut on_taken: impl FnMut(Option<usize>),
) {
    for q in queued {
        let (arena, pieces) = arena_and_pieces(q);
        for _ in 0..pieces {
            on_taken(arena);
        }
    }
}

/// Drains queued fed-heap copies for submission `number` so `Host::submit`
/// can batch them with disjoint `small_send` copies in one `copy_send` call.
///
/// With `SIMONE_HEAP_FEED=blocks` ([`blocks_gap`]) the copies are the feed's
/// own (queued by [`fill`], and by [`written`] where a thread has no list of
/// its own), in the order queued, and then the blocks of the ranges the
/// threads noted before this send ([`SEQ`]), their bytes read now.
///
/// Order of the bytes on the card, the same as with the feed's lock alone (a
/// later write to the same range wins). The count `below` is read under the
/// feed's lock, so every feed copy of an earlier announcement is in this
/// send, and every note numbered at or above it was announced after the lock
/// was let go. A block is read after the feed's copies are queued, so it
/// holds title memory at least as new as any feed copy of this send. A feed
/// copy queued after this send's lock goes with a later send, behind these
/// blocks: its bytes were read after `below` was read, and a write that came
/// after they were read is announced after them, so it is noted or queued
/// behind that copy.
pub(crate) fn take_for_send(number: u64) -> Option<(Vec<Queued>, ID3D12Resource)> {
    let gap = blocks_gap();
    let (mut queued, buffer, start, below) = {
        let mut feed = feed();
        QUEUED.store(false, Ordering::SeqCst);
        // Every feed copy so far is queued: the count is read with the lock.
        let below = SEQ.load(Ordering::SeqCst);
        if feed.queued.is_empty() && gap.is_none() {
            return None;
        }
        let queued = std::mem::take(&mut feed.queued);
        take_queued_pieces(&queued, |q| (q.arena, q.pieces), |arena| feed.staging.taken(arena, number));
        let heap = feed.heap.as_ref()?;
        (queued, heap.shadow.buffer.clone(), heap.start, below)
    };
    // Notes numbered below `below` are on their lists now ([`SEQ`]); later
    // ones stay for a later send. The feed's lock is not needed for them.
    if let Some(gap) = gap {
        let blocks = blocks_below(below, start, gap);
        read_blocks(&blocks, start, number, &mut queued);
    }
    if queued.is_empty() {
        return None;
    }
    if crate::cardzones::times() {
        lie(&queued);
    }
    Some((queued, buffer))
}

/// Ahead of host submission `number`'s lists: every copy queued so far goes
/// to the copy queue (`Host::copy_send`), in the order queued, the staging
/// pieces taken by `number`. The submission's queue goes behind them where
/// its lists are sent (`Host::behind_copies`).
pub(crate) fn send(host: &crate::host::Host, number: u64) {
    // The same drain as the batched path's, the blocks included.
    let Some((queued, buffer)) = take_for_send(number) else { return };
    // Borrow both destination (`&buffer`) and source (`&q.buffer`) via `CopyRef`
    // so `copy_send_refs` performs zero per-copy COM AddRef/Release traffic.
    let copies: Vec<CopyRef<'_>> = queued
        .iter()
        .map(|q| CopyRef {
            class: CopyClass::Heap,
            to: &buffer,
            from: &q.buffer,
            offset: q.offset,
            at: q.at,
            len: q.len,
        })
        .collect();
    host.copy_send_refs(number, &copies);
    // A buffer of its own is kept until this submission has finished (its
    // queue ran behind the copy); an arena's piece by its arena.
    for q in queued {
        if q.arena.is_none() {
            crate::host::retire(q.buffer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests of the threads' lists take turns: they share [`LOCALS`] and [`SEQ`].
    static SERIAL: Mutex<()> = Mutex::new(());

    fn old_outside(from: usize, to: usize, skip: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut at = from;
        for &(a, b) in skip.iter().filter(|&&(a, b)| a < to && b > from) {
            if a > at {
                out.push((at, a));
            }
            at = at.max(b);
        }
        if at < to {
            out.push((at, to));
        }
        out
    }

    #[test]
    fn outside_stack_first_matches_reference_and_avoids_heap_alloc() {
        // Common no-overlap fast path: 0 heap allocation.
        let skip = [(0x1000, 0x2000), (0x5000, 0x6000)];
        let pieces = outside(0x2000, 0x5000, &skip);
        assert_eq!(pieces.spilled.capacity(), 0);
        assert_eq!(pieces.into_iter().collect::<Vec<_>>(), vec![(0x2000, 0x5000)]);

        // Empty range or fully skipped range.
        assert!(outside(0x1200, 0x1800, &skip).into_iter().collect::<Vec<_>>().is_empty());
        assert!(outside(0x3000, 0x3000, &skip).into_iter().collect::<Vec<_>>().is_empty());

        // Spill past OUTSIDE_INLINE (7 disjoint pieces).
        let many_skip: Vec<(usize, usize)> = (0..6).map(|i| (100 + i * 20, 110 + i * 20)).collect();
        let got: Vec<_> = outside(90, 230, &many_skip).into_iter().collect();
        let expected = old_outside(90, 230, &many_skip);
        assert_eq!(got, expected);
        assert_eq!(got.len(), 7);

        // Randomized equivalence over 500 cases.
        let mut seed = 0xCAFE_BABE_1357_2468u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..500 {
            let mut skip = Vec::new();
            let mut cur = (next() % 40) as usize;
            let n = (next() % 10) as usize;
            for _ in 0..n {
                let len = 1 + (next() % 20) as usize;
                skip.push((cur, cur + len));
                cur += len + 1 + (next() % 20) as usize;
            }
            let from = (next() % 250) as usize;
            let to = from + (next() % 200) as usize;
            let pieces = outside(from, to, &skip);
            let got: Vec<_> = pieces.iter().copied().collect();
            let got_into: Vec<_> = pieces.into_iter().collect();
            let expected = old_outside(from, to, &skip);
            assert_eq!(got, expected, "from={from} to={to} skip={skip:?}");
            assert_eq!(got_into, expected);
        }
    }

    #[test]
    fn coalesce_span_merges_only_contiguous_arena_copies_and_tracks_pieces() {
        // Touching arena cuts merge cleanly.
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 256, 1, Some(0), 256, 1280, 512), Some(768));
        // Non-16-aligned previous length -> next staging cut padded, offset does not touch -> no merge.
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 20, 1, Some(0), 32, 1044, 16), None);
        // Destination gap -> no merge (never overwrites gap bytes).
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 256, 1, Some(0), 256, 1280 + 64, 256), None);
        // Overlapping / out-of-order destination -> no merge.
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 256, 1, Some(0), 256, 1024, 256), None);
        // Different staging arena -> no merge.
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 256, 1, Some(1), 256, 1280, 256), None);
        // Standalone upload buffer (`arena: None`) -> never merged (each must retire separately).
        assert_eq!(can_coalesce_span(None, 0, 1024, 256, 1, None, 256, 1280, 256), None);
        // Piece count saturation guard.
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 256, u32::MAX, Some(0), 256, 1280, 256), None);

        // Simulate a stream of cuts and verify total `pieces` equals total cuts (preserving Staging::waiting).
        struct FakeQueued {
            arena: Option<usize>,
            offset: u64,
            at: u64,
            len: u64,
            pieces: u32,
        }
        let mut q: Vec<FakeQueued> = Vec::new();
        let mut staging_offset = 0u64;
        let mut total_cuts = 0u32;
        for i in 0..200u64 {
            let len: u64 = if i % 11 == 0 { 20 } else { 256 };
            let at = if i % 25 == 0 { i * 1024 } else { q.last().map_or(0, |p| p.at + p.len) };
            let offset = staging_offset;
            staging_offset += len.next_multiple_of(16);
            total_cuts += 1;
            if let Some(prev) = q.last_mut()
                && let Some(merged_len) =
                    can_coalesce_span(prev.arena, prev.offset, prev.at, prev.len, prev.pieces, Some(0), offset, at, len)
            {
                prev.len = merged_len;
                prev.pieces += 1;
            } else {
                q.push(FakeQueued { arena: Some(0), offset, at, len, pieces: 1 });
            }
        }
        assert!(q.len() < 40, "expected substantial coalescing, got {} entries from 200 cuts", q.len());
        assert_eq!(q.iter().map(|e| e.pieces).sum::<u32>(), total_cuts);
    }

    #[test]
    fn staging_taken_decremented_once_per_coalesced_cut() {
        // Mirrors `Staging::cut_current` (+1 waiting per cut) and `Staging::taken`
        // (-1 waiting per call) across 2 arenas plus standalone (`arena: None`) cuts,
        // exercising the exact `take_queued_pieces` drain helper used by `take_for_send` and `send`.
        struct Entry {
            arena: Option<usize>,
            offset: u64,
            at: u64,
            len: u64,
            pieces: u32,
        }

        let mut waiting = [0u32; 2];
        let mut cuts_per_arena = [0u32; 2];
        let mut standalone_cuts = 0u32;
        let mut arena_off = [0u64; 2];
        let mut queued: Vec<Entry> = Vec::new();

        let mut push_cut = |arena: Option<usize>, at: u64, len: u64| {
            let offset = match arena {
                Some(i) => {
                    waiting[i] += 1;
                    cuts_per_arena[i] += 1;
                    let off = arena_off[i];
                    arena_off[i] += len.max(1).next_multiple_of(16);
                    off
                }
                None => {
                    standalone_cuts += 1;
                    0
                }
            };
            if let Some(prev) = queued.last_mut()
                && let Some(merged_len) =
                    can_coalesce_span(prev.arena, prev.offset, prev.at, prev.len, prev.pieces, arena, offset, at, len)
            {
                prev.len = merged_len;
                prev.pieces += 1;
            } else {
                queued.push(Entry { arena, offset, at, len, pieces: 1 });
            }
        };

        // 5 contiguous cuts in arena 0 -> coalesced into 1 entry with pieces == 5.
        for i in 0..5u64 {
            push_cut(Some(0), 0x1000 + i * 256, 256);
        }
        // Standalone cut (`arena: None`) -> never merges.
        push_cut(None, 0x1500, 256);
        // 4 contiguous cuts in arena 1 -> coalesced into 1 entry with pieces == 4.
        for i in 0..4u64 {
            push_cut(Some(1), 0x4000 + i * 512, 512);
        }
        // Non-16-aligned tail merges into the preceding aligned run, while the cut
        // AFTER it (offset padded to 16 bytes) does NOT merge across the 12-byte pad.
        push_cut(Some(1), 0x4800, 20);
        push_cut(Some(1), 0x4814, 64);

        assert_eq!(queued.len(), 4);
        assert_eq!(queued[0].pieces, 5);
        assert_eq!(queued[1].pieces, 1);
        assert_eq!(queued[2].pieces, 5);
        assert_eq!(queued[3].pieces, 1);
        assert_eq!(waiting, [5, 6]);

        let mut taken_per_arena = [0u32; 2];
        let mut taken_none = 0u32;
        take_queued_pieces(
            &queued,
            |e| (e.arena, e.pieces),
            |arena| match arena {
                Some(i) => {
                    assert!(waiting[i] > 0, "Staging::taken underflow on arena {i}");
                    waiting[i] -= 1;
                    taken_per_arena[i] += 1;
                }
                None => taken_none += 1,
            },
        );
        assert_eq!(waiting, [0, 0]);
        assert_eq!(taken_per_arena, cuts_per_arena);
        assert_eq!(taken_none, standalone_cuts);
    }

    #[test]
    fn queued_mirror_concurrent_append_and_drain_never_hides_nonempty_queue() {
        use std::sync::atomic::AtomicUsize;

        // Mirrors the exact `FEED` + `QUEUED` protocol:
        // - Producers hold mutex, either coalesce into `last_mut()` or push and
        //   set `flag.store(true, Release)` only when transitioning empty -> non-empty.
        // - Drainers gate on `flag.load(Acquire)`, take mutex, store `flag.store(false, Release)`,
        //   and drain via `mem::take`.
        struct MockFeed {
            flag: AtomicBool,
            queue: Mutex<Vec<(u64, u64, u32)>>, // (at, len, pieces)
        }

        let feed = Arc::new(MockFeed { flag: AtomicBool::new(false), queue: Mutex::new(Vec::new()) });
        let stop = Arc::new(AtomicBool::new(false));
        let drained_pieces = Arc::new(AtomicUsize::new(0));

        const PRODUCERS: usize = 4;
        const ITEMS_PER_PRODUCER: usize = 4_000;

        let mut consumers = Vec::new();
        for _ in 0..2 {
            let f = Arc::clone(&feed);
            let stop = Arc::clone(&stop);
            let drained = Arc::clone(&drained_pieces);
            consumers.push(std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    if f.flag.load(Ordering::Acquire) {
                        let batch = {
                            let mut q = f.queue.lock().unwrap();
                            f.flag.store(false, Ordering::Release);
                            if q.is_empty() {
                                continue;
                            }
                            std::mem::take(&mut *q)
                        };
                        let pieces: usize = batch.iter().map(|&(_, _, p)| p as usize).sum();
                        drained.fetch_add(pieces, Ordering::Relaxed);
                    } else {
                        std::thread::yield_now();
                    }
                }
            }));
        }

        let mut producers = Vec::new();
        for tid in 0..PRODUCERS {
            let f = Arc::clone(&feed);
            producers.push(std::thread::spawn(move || {
                for i in 0..ITEMS_PER_PRODUCER {
                    let mut q = f.queue.lock().unwrap();
                    let at = ((tid * ITEMS_PER_PRODUCER + i) as u64) * 256;
                    // Exercise both the coalescing branch (no flag write) and the empty -> non-empty branch.
                    if let Some(prev) = q.last_mut()
                        && prev.0 + prev.1 == at
                    {
                        prev.1 += 256;
                        prev.2 += 1;
                    } else {
                        let was_empty = q.is_empty();
                        q.push((at, 256, 1));
                        if was_empty {
                            f.flag.store(true, Ordering::Release);
                        }
                    }
                }
            }));
        }

        for p in producers {
            p.join().unwrap();
        }
        stop.store(true, Ordering::Release);
        for c in consumers {
            c.join().unwrap();
        }

        // One final check using ONLY the `QUEUED` mirror: if anything remained in the queue,
        // `flag` MUST be true (never hidden behind `false`).
        if feed.flag.load(Ordering::Acquire) {
            let batch = {
                let mut q = feed.queue.lock().unwrap();
                feed.flag.store(false, Ordering::Release);
                std::mem::take(&mut *q)
            };
            let pieces: usize = batch.iter().map(|&(_, _, p)| p as usize).sum();
            drained_pieces.fetch_add(pieces, Ordering::Relaxed);
        }

        assert!(
            feed.queue.lock().unwrap().is_empty(),
            "non-empty queue was hidden behind QUEUED == false"
        );
        assert!(!feed.flag.load(Ordering::Acquire));
        assert_eq!(drained_pieces.load(Ordering::Relaxed), PRODUCERS * ITEMS_PER_PRODUCER);
    }

    #[test]
    fn ranges_join_into_blocks_but_over_what_they_skip() {
        let own = [(0, 10), (5, 20), (20, 30), (30 + 4096, 5000), (9200, 9300), (13000, 13010), (16900, 17000)];
        // Joined: overlapping, touching, 4096 apart. Apart: 4200 bytes, and a
        // gap over a skipped span (not one that ends where the gap begins).
        assert_eq!(
            joined(&own, &[(9100, 9300), (14000, 14010)], BLOCK_GAP),
            [(0, 5000), (9200, 13010), (16900, 17000)]
        );
        assert_eq!(joined(&own, &[], BLOCK_GAP), [(0, 5000), (9200, 17000)]);
        assert_eq!(joined(&own, &[(100, 200)], BLOCK_GAP), [(0, 30), (4126, 5000), (9200, 17000)]);
        // A gap of 0 joins only ranges that meet.
        assert_eq!(joined(&own, &[], 0), [(0, 30), (4126, 5000), (9200, 9300), (13000, 13010), (16900, 17000)]);
        // A larger gap joins more.
        assert_eq!(joined(&own, &[], 4200), [(0, 17000)]);
        assert_eq!(joined(&own, &[], 3800), [(0, 30), (4126, 5000), (9200, 13010), (16900, 17000)]);
        assert!(joined(&[], &[(0, 10)], BLOCK_GAP).is_empty());
    }

    #[test]
    fn blocks_cover_the_ranges_and_no_gap_meets_a_skip_span() {
        let mut seed = 0x1357_9BDF_2468_ACE0u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..3000 {
            let gap = [0, 1, 16, 100, BLOCK_GAP][(next() % 5) as usize];
            let mut own: Vec<(u64, u64)> = (0..next() % 30)
                .map(|_| {
                    let a = next() % 20_000;
                    (a, a + 1 + next() % 300)
                })
                .collect();
            own.sort_unstable_by_key(|r| r.0);
            let mut skip: Vec<(u64, u64)> = (0..next() % 8)
                .map(|_| {
                    let a = next() % 20_000;
                    (a, a + 1 + next() % 2000)
                })
                .collect();
            skip.sort_unstable_by_key(|r| r.0);
            let blocks = joined(&own, &skip, gap);
            // Sorted, apart, each range in one block.
            assert!(blocks.windows(2).all(|w| w[0].1 < w[1].0), "{blocks:?}");
            for &(a, b) in &own {
                assert!(blocks.iter().any(|&(x, y)| x <= a && b <= y), "{a}..{b} of {blocks:?}");
            }
            // The bytes a block holds that no range holds (its gaps) meet no
            // skip span, and no gap is wider than `gap`.
            for &(x, y) in &blocks {
                let inside: Vec<(u64, u64)> = own.iter().copied().filter(|&(a, b)| x <= a && b <= y).collect();
                let mut at = x;
                let mut gaps = Vec::new();
                for &(a, b) in &inside {
                    if a > at {
                        gaps.push((at, a));
                    }
                    at = at.max(b);
                }
                assert_eq!(at, y);
                for (a, b) in gaps {
                    assert!(b - a <= gap, "gap {a}..{b} over {gap}");
                    assert!(!skip.iter().any(|&(s, e)| s < b && a < e), "gap {a}..{b} meets a skip span of {skip:?}");
                }
            }
            // A range apart from the others by a skipped gap is not
            // over-joined: blocks never reach over a span that no range of
            // the block touches.
            for &(x, y) in &blocks {
                let touching = |s: u64, e: u64| own.iter().any(|&(a, b)| x <= a && b <= y && a < e && s < b);
                for &(s, e) in &skip {
                    if s >= x && e <= y && !touching(s, e) {
                        // The span lies wholly in a gap: that gap meets it.
                        panic!("block {x}..{y} holds the span {s}..{e} of {skip:?} in a gap");
                    }
                }
            }
        }
    }

    #[test]
    fn switches_read_as_documented() {
        let off = Switches { gap: None, bad_feed: false, bad_gap: false };
        assert_eq!(read_switches(None, None), off);
        assert_eq!(read_switches(Some(""), None), off);
        assert_eq!(read_switches(Some("lock"), Some("8")), off);
        assert_eq!(read_switches(Some("blocks"), None), Switches { gap: Some(4096), ..off });
        assert_eq!(read_switches(Some(" Blocks "), Some(" 8192 ")), Switches { gap: Some(8192), ..off });
        assert_eq!(read_switches(Some("blocks"), Some("0")), Switches { gap: Some(0), ..off });
        assert_eq!(read_switches(Some("blocks"), Some("1048576")).gap, Some(1 << 20));
        assert_eq!(read_switches(Some("blocks"), Some("1048577")), Switches { gap: Some(4096), bad_gap: true, ..off });
        assert_eq!(read_switches(Some("blocks"), Some("x")), Switches { gap: Some(4096), bad_gap: true, ..off });
        assert_eq!(read_switches(Some("blocks"), Some("-1")), Switches { gap: Some(4096), bad_gap: true, ..off });
        assert_eq!(read_switches(Some("on"), None), Switches { bad_feed: true, ..off });
    }

    #[test]
    fn cards_own_keeps_the_set_before_the_last_change() {
        let mut own = Own { now: Vec::new(), before: Vec::new() };
        own.set(vec![(10, 20)]);
        own.set(vec![(30, 40)]);
        assert_eq!((own.now.clone(), own.before.clone()), (vec![(30, 40)], vec![(10, 20)]));
        // The same set again changes nothing: the set before stays.
        own.set(vec![(30, 40)]);
        assert_eq!((own.now.clone(), own.before.clone()), (vec![(30, 40)], vec![(10, 20)]));
        own.set(vec![(10, 20)]);
        assert_eq!((own.now, own.before), (vec![(10, 20)], vec![(30, 40)]));
    }

    #[test]
    fn a_note_leaves_the_card_s_own_bytes_and_joins_the_last_note() {
        let mine: Local = Mutex::new(Notes { list: Vec::new(), counts: [0; 2 * EVENTS + 2] });
        let heap = (0x10_0000, 0x20_0000);
        let own = [(0x10_0100, 0x10_0200)];
        // Outside the heap: nothing. Cut to the heap's start.
        note(&mine, heap, 0x8_0000, 0x8_1000, Event::WriteBack, &own);
        assert!(mine.lock().unwrap().list.is_empty());
        note(&mine, heap, 0xF_FF00, 0x10_0040, Event::WriteBack, &own);
        // Touching the last note, inside it, overlapping its end: one note.
        note(&mine, heap, 0x10_0040, 0x10_0080, Event::Flip, &own);
        note(&mine, heap, 0x10_0000, 0x10_0020, Event::Flip, &own);
        note(&mine, heap, 0x10_0070, 0x10_00c0, Event::Flip, &own);
        {
            let notes = mine.lock().unwrap();
            assert_eq!(notes.list.len(), 1);
            assert_eq!((notes.list[0].at, notes.list[0].len), (0, 0xc0));
        }
        // A range over the card's own bytes is cut in two notes, and the
        // bytes passed over are counted as refused.
        note(&mine, heap, 0x10_0000 + 0x80, 0x10_0000 + 0x300, Event::Layer, &own);
        let notes = mine.lock().unwrap();
        let got: Vec<(u64, u64)> = notes.list.iter().map(|r| (r.at, r.len)).collect();
        assert_eq!(got, vec![(0, 0x100), (0x200, 0x100)]);
        assert_eq!(notes.counts[REFUSED], 1);
        assert_eq!(notes.counts[REFUSED + 1], 0x100);
        assert_eq!(notes.counts[2 * Event::Flip as usize], 3);
        assert_eq!(notes.counts[2 * Event::Layer as usize], 2);
        assert!(notes.list.windows(2).all(|w| w[0].seq < w[1].seq));
    }

    #[test]
    fn threads_notes_drain_below_a_snapshot_and_survive_the_thread() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        use std::sync::Barrier;

        const THREADS: usize = 6;
        const EACH: usize = 40;
        let heap = (0usize, usize::MAX / 2);
        // Thread `t`'s `i`-th range of a phase, apart from every other range
        // by 0x10000, so no two join in a list.
        let range = |t: usize, phase: usize, i: usize| {
            let at = ((phase * THREADS + t) * EACH + i) * 0x1_0000;
            (at as u64, at as u64 + 0x100)
        };
        let phase_done = Arc::new(Barrier::new(THREADS + 1));
        let go_on = Arc::new(Barrier::new(THREADS + 1));
        let handles: Vec<_> = (0..THREADS)
            .map(|t| {
                let (phase_done, go_on) = (phase_done.clone(), go_on.clone());
                std::thread::spawn(move || {
                    for phase in 0..2 {
                        for i in 0..EACH {
                            let (a, b) = range(t, phase, i);
                            MINE.with(|mine| note(mine, heap, a as usize, b as usize, Event::WriteBack, &[]));
                        }
                        phase_done.wait();
                        go_on.wait();
                    }
                    // The thread ends: its list is left to the registry.
                })
            })
            .collect();
        // Every thread has noted phase 0.
        phase_done.wait();
        let below = SEQ.load(Ordering::SeqCst);
        go_on.wait();
        // The threads note phase 1 now: numbered at or above `below`.
        phase_done.wait();
        let mut first = drain_notes(below);
        first.sort_unstable();
        let mut expected: Vec<(u64, u64)> =
            (0..THREADS).flat_map(|t| (0..EACH).map(move |i| range(t, 0, i))).collect();
        expected.sort_unstable();
        assert_eq!(first, expected, "exactly the notes before the snapshot");
        go_on.wait();
        for h in handles {
            h.join().unwrap();
        }
        // The threads have ended: their notes are still there, and the lists
        // are let go with the drain.
        let mut second = drain_notes(u64::MAX);
        second.sort_unstable();
        let mut expected: Vec<(u64, u64)> =
            (0..THREADS).flat_map(|t| (0..EACH).map(move |i| range(t, 1, i))).collect();
        expected.sort_unstable();
        assert_eq!(second, expected, "the notes after the snapshot, from threads that ended");
        assert!(LOCALS.lock().unwrap().is_empty(), "lists of ended threads are let go");
        assert!(drain_notes(u64::MAX).is_empty());
    }

    #[test]
    fn notes_drained_while_threads_note_are_each_taken_once() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        const THREADS: usize = 4;
        const EACH: usize = 3000;
        let heap = (0usize, usize::MAX / 2);
        let done = Arc::new(AtomicBool::new(false));
        let handles: Vec<_> = (0..THREADS)
            .map(|t| {
                std::thread::spawn(move || {
                    for i in 0..EACH {
                        let at = (t * EACH + i) * 0x1_0000;
                        MINE.with(|mine| note(mine, heap, at, at + 0x100, Event::WriteBack, &[]));
                    }
                })
            })
            .collect();
        let drainer = {
            let done = done.clone();
            std::thread::spawn(move || {
                let mut got = Vec::new();
                while !done.load(Ordering::Acquire) {
                    got.extend(drain_notes(SEQ.load(Ordering::SeqCst)));
                    std::thread::yield_now();
                }
                got
            })
        };
        for h in handles {
            h.join().unwrap();
        }
        done.store(true, Ordering::Release);
        let mut got = drainer.join().unwrap();
        got.extend(drain_notes(u64::MAX));
        got.sort_unstable();
        let expected: Vec<(u64, u64)> = (0..THREADS * EACH)
            .map(|n| {
                let at = n as u64 * 0x1_0000;
                (at, at + 0x100)
            })
            .collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn the_direct_write_wins_over_blocks() {
        assert_eq!(effective_gap(false, Some(4096)), Some(4096));
        assert_eq!(effective_gap(false, None), None);
        assert_eq!(effective_gap(true, Some(4096)), None);
        assert_eq!(effective_gap(true, None), None);
    }

    #[test]
    fn a_direct_write_goes_into_the_card_buffer_and_queues_no_copy() {
        // "Title memory" and "card memory" are two buffers of ours: the
        // direct write takes bytes from the first and stores them at the
        // same offset of the second, and touches nothing else.
        let source: Vec<u8> = (0..4096u32).map(|i| (i * 7 + 3) as u8).collect();
        let mut card = vec![0xEEu8; 4096];
        let start = source.as_ptr() as usize;
        let mut feed = Feed::new();
        feed.direct = card.as_mut_ptr() as usize;
        let mut made = None;
        assert!(feed.queue(start, start + 100, start + 600, &mut made).is_ok());
        assert!(feed.queue(start, start + 3000, start + 4096, &mut made).is_ok());
        assert!(feed.queued.is_empty(), "no copy is queued for a direct write");
        assert!(made.is_none(), "no upload memory is cut for a direct write");
        for (i, &byte) in card.iter().enumerate() {
            let written = (100..600).contains(&i) || i >= 3000;
            let expected = if written { source[i] } else { 0xEE };
            assert_eq!(byte, expected, "byte {i}");
        }
        // A later announcement of the same bytes holds the later bytes.
        let mut later = source.clone();
        later[200..300].fill(0x11);
        let start = later.as_ptr() as usize;
        assert!(feed.queue(start, start + 150, start + 350, &mut made).is_ok());
        assert_eq!(&card[150..200], &later[150..200]);
        assert!(card[200..300].iter().all(|&b| b == 0x11));
        assert_eq!(&card[300..350], &later[300..350]);
    }

    #[test]
    #[ignore = "manual release benchmark"]
    fn benchmark_heapfeed_outside_and_coalesce() {
        use std::hint::black_box;
        use std::time::Instant;

        // 1. outside() on 4 cards_own ranges x 2,000,000 announcements.
        const ANNOUNCE: usize = 2_000_000;
        let skip = [(0x10_0000, 0x20_0000), (0x40_0000, 0x50_0000), (0x80_0000, 0x90_0000), (0xC0_0000, 0xD0_0000)];
        let ranges = [(0x25_0000, 0x25_1000), (0x35_0000, 0x45_0000), (0x01_0000, 0x02_0000), (0xE0_0000, 0xE1_0000)];

        let t0 = Instant::now();
        let mut old_bytes = 0usize;
        for i in 0..ANNOUNCE {
            let (from, to) = ranges[i & 3];
            for (a, b) in old_outside(black_box(from), black_box(to), black_box(&skip)) {
                old_bytes += b - a;
            }
        }
        let old_outside_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let mut new_bytes = 0usize;
        for i in 0..ANNOUNCE {
            let (from, to) = ranges[i & 3];
            for (a, b) in outside(black_box(from), black_box(to), black_box(&skip)) {
                new_bytes += b - a;
            }
        }
        let new_outside_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_bytes, new_bytes);

        println!(
            "heapfeed outside() ({ANNOUNCE} announcements, 4 cards_own ranges): old={old_outside_ms:.2} ms -> new={new_outside_ms:.2} ms ({:.2}x)",
            old_outside_ms / new_outside_ms
        );
    }
}
