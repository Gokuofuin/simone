//! Host buffers cut from heaps of ours, for the buffers a frame makes and
//! lets go.
//!
//! A committed buffer is an allocation of the graphics kernel's on
//! Microsoft's runtime (`crate::made`): made and freed every frame by the
//! hundred, they keep the card at paging work. A placed buffer is a piece of
//! a heap that stays: making one maps nothing, and letting it go gives its
//! piece back for the next. vkd3d-proton cuts its buffers so by itself.
//!
//! A piece is whole multiples of 64 KiB, the alignment D3D12 places a
//! buffer on; it is given back when the host destroys the buffer, by a
//! private-data object of the buffer's that the host releases then (as
//! `crate::host`'s `Gone`). The layer lets a buffer go only once the
//! submissions that name it have finished (`crate::host::retire`, a list's
//! reset), so a piece is never taken again while the card may use it.
//!
//! What a piece holds when it is taken again is what the buffer before it
//! held: a committed buffer starts zeroed, a placed one does not. So only
//! buffers whose taker writes every byte it reads later are cut here: upload
//! memory the CPU fills, read-back buffers a copy fills, ray tracing's
//! structures, scratch, decoded inputs, instance arrays and compacted sizes
//! (zeroed by their maker), and a list's indirect arguments. Host copies of
//! title memory, which are read where nothing was written, stay committed
//! (the fed graphics heap's is placed over a heap of its own, new and
//! zeroed: `Host::uav_buffer_in_heap`).
//!
//! A piece may also be taken with no buffer in it ([`Tiles`]): the memory
//! that tiles of a reserved buffer are mapped to, ray tracing's structure
//! memory and positions' pool (`crate::sparse`), whose takers write every
//! byte before it is read too.
//!
//! **Heaps go back.** A piece is taken from the fullest heap that has room
//! for it, so that pieces gather in few heaps and the others empty. A heap
//! with every piece free is released (at once, or after a time: "Empty
//! heaps kept for a time"), but for one spare of each kind kept
//! empty for the next buffers: made and let go every frame, they would
//! otherwise make and release a heap at the boundary, also while the card's
//! use is past the layer's target, where it stays on a small card. So
//! memory the reserved buffers give back is the card's again, but for one
//! heap. A heap's number stays its own while it lives (pieces name it); a released
//! one's number is taken by the next heap made. Releasing is safe once every
//! piece is free: a buffer's piece is given back when the host destroys the
//! buffer, and a [`Tiles`] only once no tile is mapped to it and no
//! submission may use it.
//!
//! **Empty heaps kept for a time.** The need for pieces swings by more than
//! one heap, and then a heap is released and one of its kind made again
//! soon after: a driver call each, of tens of milliseconds on a full card,
//! on the thread that needs the buffer. So an empty heap past the spare is
//! not released at once: a kind keeps up to [`Keep::heaps`] of them, each
//! for [`Keep::ms`] from when it emptied, and takes them again before it
//! makes a heap ([`goes`], [`sweep`]). The bound is the run's
//! (`SIMONE_HEAP_KEEP_MB`, `SIMONE_HEAP_KEEP_SECONDS`; 0 MB: the rule
//! before, none is kept). While the card's use is over the layer's target
//! the card's kind keeps none ([`keep_now`]): there an empty heap is memory
//! the textures miss, so the heaps go as before, those kept at the next
//! look, and the free space of the heaps is never more than the rule before
//! left (a run may ask for a bound there too, `SIMONE_HEAP_KEEP_FULL_MB`,
//! to try it). A kept heap has the low residency priority while it is empty
//! (`crate::residency`), so it is what the system moves out first. The time
//! ends at a look once a second ([`second`]). A kept heap is taken only
//! where the rule before made a heap (after the fuller heaps and the
//! spare), so keeping spreads the pieces over no more heaps.
//!
//! **The minute lines** ([`second`], in every build). The first: the heaps
//! held and empty, those made (with the time of the driver calls and the
//! longest), let go, and made within [`AGAIN_MS`] after one of the kind was
//! let go; and of the heaps kept past the spare, those taken again (a
//! making saved) and those let go unused. It says whether the keeping pays.
//! The second ([`fill_text`]): by kind the heaps, their bytes taken and
//! free and the heaps under a quarter full, and the same by what the pieces
//! are for ([`class_of`]). It says where the free space of the heaps lies:
//! no piece is ever moved, so one piece that stays holds its heap.
//!
//! **Pools by life** (`SIMONE_HEAP_LIFE`, on unless the run says `0`). No
//! piece is ever moved, so one piece that stays holds its heap, and a heap
//! of 128 MiB is held by any of some hundred pieces. The card's pieces have
//! four lives ([`Life`]): the buffers of a frame (ray tracing's scratch,
//! decoded inputs and instance arrays, gone when their list is reset), what
//! stays for the run (a list's indirect arguments, which grow at a peak of
//! work and never go; the empty top level), the chunks of streamed geometry,
//! and ray tracing's structure memory and positions (as the models they are
//! of). In one pool every heap came to hold pieces of each: two sessions of
//! hours on a card of 8 GB held the heaps of their peaks to the end (no heap
//! went back in four hours and more), with 400 and 570 MB of them free in
//! the mean. So with the split each life has heaps of its own ([`set_for`]),
//! and of a size of its own ([`Split`]): 64 MiB for the frame's buffers (two
//! of the largest piece), 32 MiB for the three others (the largest piece;
//! eight chunks of geometry). The size is what gains: a heap of eight chunks
//! empties where one of thirty-two does not, and a piece that stays holds a
//! quarter of what it held. The split is what makes the size affordable: the
//! frame's buffers keep heaps and a spare of their own, so the work of a
//! frame makes no heap, and what stays lies together. A split alone, with
//! heaps of 128 MiB, gains nothing sure (the tests' replay: as much held as
//! in one pool, or more): every pool has one heap that is being filled and
//! may have a spare. So only the frame's pool keeps a spare ([`spares`]) and
//! the sizes are small: under 64 + 3 x 32 MiB in heaps being filled and a
//! spare of 64 MiB, where one pool had under 128 MiB and a spare of
//! 128 MiB. The price is more heaps made: the first
//! minute line counts them by pool, with their time. The rules of "Heaps go
//! back" and "Empty heaps kept for a time" are each pool's, by the same code
//! ([`take`], [`put_back`], [`sweep`]); the card's pools share the bound of
//! the card's kind ([`keep_for`]). `SIMONE_HEAP_LIFE_MB` names other sizes.
//!
//! **A pool with no spare keeps one heap for the time.** The spare was what
//! kept a pool at a heap's boundary from making and releasing a heap again
//! and again while the card's use is past the target, where the bound of
//! kept heaps is none. The three pools with no spare had nothing there: a
//! chunk taken (a heap made, under the lock of `crate::sparse`), its last
//! user gone, its heap released at once, and the next chunk made a heap
//! again. So a set with no spare keeps at the least one empty heap (of a
//! small size as many as make [`LEAST_KEPT`]) for the time of kept heaps,
//! also on a card past its target ([`keep_least`]): at most 3 x 32 MiB more
//! of the card's, each heap for [`Keep::ms`] from when it emptied. A chunk
//! with no user stands mapped for 2 s (`crate::sparse` `IDLE_US`) before its
//! piece comes back, so the heap's time starts after that: a need that
//! comes again within the time makes no heap, and one that swings slower
//! makes at most one heap a swing, under three a minute for a pool. Not
//! where the run keeps none at all (`SIMONE_HEAP_KEEP_MB=0`), and not with
//! no split, where every pool has its spare.
//!
//! **A making refused is tried again.** Where the host makes no heap, the
//! set is refused: until [`RETRY_MS`] have passed a take that finds no room
//! gets none (the caller makes a committed buffer, or refuses the chunk),
//! as before. Then one take tries the making again, and only that one
//! ([`Refusal`]): a card with no memory gets one call a set in that time,
//! not one a take. Before, one refusal stood for the rest of the run, and a
//! reserved buffer's chunks, which have no committed form, were refused
//! from then on.
//!
//! **No heap is released inside a buffer's destructor.** A buffer's piece
//! comes back inside the host's destruction of the buffer ([`Piece`]). The
//! heaps that go then are not released there, where the heap may be the
//! very one the buffer lies in: they wait for the next look
//! ([`second`], [`let_go`]), a second at most while frames are shown, and
//! stay counted until then. A [`Tiles`] is dropped by its holder, so the
//! heaps that go with it are released at once.
//!
//! **The lock.** `POOLS` protects the table of heaps and their free pieces.
//! The driver call that makes a heap is made with no lock held; the heap is
//! installed under the lock afterwards, its number looked for again there
//! ([`take`]). A heap is released after the lock is let go ([`put_back`],
//! [`gone`]). The heaps that wait for the next look have a lock of their
//! own, never held with `POOLS`. A kept heap's residency priority is set
//! under the lock, so that the calls for one heap come in the order of its
//! states; it is set only when a heap becomes kept or stops being kept.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// A heap's size where the run splits nothing (every heap of the PC's kinds,
/// and the card's with `SIMONE_HEAP_LIFE=0`), which is also the unit of the
/// bound of kept heaps ([`keep_asked`]); and the largest buffer cut from a
/// heap (larger ones are committed, as before).
const HEAP: u64 = 128 << 20;
const MOST: u64 = 32 << 20;
/// What a buffer is placed on (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;

/// Where a buffer's memory is and how it is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    /// The card's memory; shaders may write it.
    Card = 0,
    /// Upload memory, mapped for writing.
    Upload = 1,
    /// Read-back memory.
    ReadBack = 2,
    /// System memory the CPU maps (write-back) and shaders read and write
    /// (`Host::shared_buffer`'s).
    Shared = 3,
}

impl Kind {
    /// Where its heaps lie, for `crate::hostmem`.
    fn place(self) -> crate::hostmem::Place {
        if self == Kind::Card { crate::hostmem::Place::Card } else { crate::hostmem::Place::Pc }
    }
}

/// How long a piece of the card's kind stays (module comment, "Pools by
/// life"). The PC's kinds have one pool each, whatever the life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Life {
    /// Made for a list and gone when the list is reset: a few frames.
    Frame,
    /// As long as what holds it, which is the run's: a list's indirect
    /// arguments, the empty top level.
    Stays,
    /// A chunk of streamed geometry (`crate::pieces`): while a piece of the
    /// title's lies on it.
    Geometry,
    /// Ray tracing's structure memory, prebuilt structures and positions:
    /// while the models they are of are loaded.
    Structures,
}

/// The life of a piece whose taker names none, by the pool it is counted in
/// (`crate::hostmem`): what binding takes stays (the lists' indirect
/// arguments), geometry is the chunks', ray tracing's is its structures'
/// (its buffers of a frame name their life: [`buffer_of`]), and the rest is
/// the frame's. A taker of the card's kind whose pieces live otherwise must
/// name the life, or its pieces hold heaps of a pool they do not belong in.
fn life_of(pool: crate::hostmem::Pool) -> Life {
    use crate::hostmem::Pool;
    match pool {
        Pool::Bind => Life::Stays,
        Pool::Geometry => Life::Geometry,
        Pool::RayTracing => Life::Structures,
        _ => Life::Frame,
    }
}

/// The pools of heaps, called sets here (`crate::hostmem` has pools of its
/// own). The first four are the kinds' ([`Kind`] as a number): the card's
/// holds every piece of the card's with no split, and the frame's buffers
/// with it. The last three are the card's other lives', used with the split
/// only.
const SETS: usize = 7;
const SET_STAYS: usize = 4;
const SET_GEOMETRY: usize = 5;
const SET_STRUCTURES: usize = 6;
/// How many sets the card's kind has with the split.
const CARD_SETS: u64 = 4;

/// The sets' names in the minute lines; with the split the first is
/// [`FRAME_NAME`].
const SET_NAMES: [&str; SETS] =
    ["card", "upload", "read-back", "shared", "card stays", "card geometry", "card ray tracing"];
const FRAME_NAME: &str = "card frame";

/// Set number `set`'s name in the minute lines, with the split (`split`) or
/// without.
fn set_name(set: usize, split: bool) -> &'static str {
    if split && set == Kind::Card as usize { FRAME_NAME } else { SET_NAMES[set] }
}

/// The sets a minute line names, in its order: the card's first.
fn sets_said(split: bool) -> &'static [usize] {
    if split {
        &[Kind::Card as usize, SET_STAYS, SET_GEOMETRY, SET_STRUCTURES, 1, 2, 3]
    } else {
        &[Kind::Card as usize, 1, 2, 3]
    }
}

/// The kind of set number `set`'s heaps.
fn kind_of(set: usize) -> Kind {
    match set {
        1 => Kind::Upload,
        2 => Kind::ReadBack,
        3 => Kind::Shared,
        _ => Kind::Card,
    }
}

/// Where heaps of set number `set` lie.
fn place_of(set: usize) -> crate::hostmem::Place {
    kind_of(set).place()
}

/// The run's split of the card's heaps by life (module comment, "Pools by
/// life"): whether it is on, and a heap's bytes by set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Split {
    on: bool,
    sizes: [u64; SETS],
}

/// The sizes where the run names none, in MiB: the frame's buffers, and the
/// three other lives. The least the run may name for the chunks of geometry
/// (one chunk of `crate::pieces`); the least for the others is the largest
/// piece ([`MOST`]), so that every piece placed without the split is placed
/// with it, and the most for all is [`HEAP`].
const FRAME_MB: u64 = 64;
const LIFE_MB: u64 = 32;
const GEOMETRY_MB_LEAST: u64 = 4;

impl Split {
    /// No split: the card's kind has one pool, as the PC's kinds have, and
    /// every heap is [`HEAP`] bytes.
    const OFF: Split = Split { on: false, sizes: [HEAP; SETS] };

    /// The split with heaps of these MiB for the frame's buffers, what
    /// stays, the chunks of geometry and ray tracing's structures.
    fn of_mb([frame, stays, geometry, structures]: [u64; 4]) -> Split {
        let mut sizes = [HEAP; SETS];
        sizes[Kind::Card as usize] = frame << 20;
        sizes[SET_STAYS] = stays << 20;
        sizes[SET_GEOMETRY] = geometry << 20;
        sizes[SET_STRUCTURES] = structures << 20;
        Split { on: true, sizes }
    }

    /// How many sets share the bound of kept heaps of set number `set`'s
    /// kind ([`keep_for`]).
    fn shares(&self, set: usize) -> u64 {
        if self.on && kind_of(set) == Kind::Card { CARD_SETS } else { 1 }
    }
}

/// `SIMONE_HEAP_LIFE_MB`'s four sizes in MiB (`frame,stays,geometry,ray
/// tracing`): each a power of two, from [`MOST`] to [`HEAP`], the chunks of
/// geometry's from [`GEOMETRY_MB_LEAST`]. `None` where the text is not such
/// a list.
fn sizes_asked(text: &str) -> Option<[u64; 4]> {
    let mut sizes = [0u64; 4];
    let mut parts = text.split(',');
    for (i, size) in sizes.iter_mut().enumerate() {
        let mb = parts.next()?.trim().parse::<u64>().ok()?;
        let least = if i == 2 { GEOMETRY_MB_LEAST } else { MOST >> 20 };
        if !mb.is_power_of_two() || mb < least || mb > HEAP >> 20 {
            return None;
        }
        *size = mb;
    }
    parts.next().is_none().then_some(sizes)
}

/// What the run asks for: `SIMONE_HEAP_LIFE` (`0`, `off`, `false`, `no`:
/// no split; else, and not set: the split) and `SIMONE_HEAP_LIFE_MB`
/// ([`sizes_asked`]; not set, or not such a list: the defaults).
fn split_asked(life: Option<&str>, mb: Option<&str>) -> Split {
    let no =
        |v: &str| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no");
    if life.is_some_and(no) {
        return Split::OFF;
    }
    Split::of_mb(mb.and_then(sizes_asked).unwrap_or([FRAME_MB, LIFE_MB, LIFE_MB, LIFE_MB]))
}

/// The run's split ([`split_asked`]), read once and said.
fn split() -> Split {
    static SPLIT: OnceLock<Split> = OnceLock::new();
    *SPLIT.get_or_init(|| {
        let mb = std::env::var("SIMONE_HEAP_LIFE_MB").ok();
        let split = split_asked(std::env::var("SIMONE_HEAP_LIFE").ok().as_deref(), mb.as_deref());
        if !split.on {
            tracing::info!(
                "placed buffers: the card's pieces of every life share heaps of {} MB \
                 (SIMONE_HEAP_LIFE=0)",
                HEAP >> 20
            );
            return split;
        }
        if let Some(text) = mb.as_deref().filter(|text| sizes_asked(text).is_none()) {
            tracing::warn!(
                asked = text,
                "placed buffers: SIMONE_HEAP_LIFE_MB is not four sizes in MiB (frame, stays, \
                 geometry, ray tracing; powers of two from 32 to 128, the geometry's from 4): \
                 the default sizes are used"
            );
        }
        tracing::info!(
            "placed buffers: the card's pieces have heaps by life: the frame's buffers of {} \
             MB (with a spare), what stays of {} MB, the chunks of geometry of {} MB, ray \
             tracing's structures of {} MB (SIMONE_HEAP_LIFE, SIMONE_HEAP_LIFE_MB)",
            split.sizes[Kind::Card as usize] >> 20,
            split.sizes[SET_STAYS] >> 20,
            split.sizes[SET_GEOMETRY] >> 20,
            split.sizes[SET_STRUCTURES] >> 20
        );
        split
    })
}

/// The set a piece of `len` bytes of `kind` and `life` is taken from: the
/// kind's own with no split and for the PC's kinds, else the life's. A piece
/// longer than a heap of its life's (the run may name heaps for the chunks
/// of geometry under the largest piece) lies with the frame's buffers, whose
/// heaps hold the largest piece.
fn set_for(kind: Kind, life: Life, len: u64, split: &Split) -> usize {
    if kind != Kind::Card || !split.on {
        return kind as usize;
    }
    let set = match life {
        Life::Frame => Kind::Card as usize,
        Life::Stays => SET_STAYS,
        Life::Geometry => SET_GEOMETRY,
        Life::Structures => SET_STRUCTURES,
    };
    if len > split.sizes[set] { Kind::Card as usize } else { set }
}

/// How many empty heaps set number `set` holds with no time: the spare of
/// "Heaps go back", for buffers made and let go every frame. With the split
/// that is the frame's set of the card's (and the PC's kinds, as before):
/// the chunks, the structures and what stays are not made and let go every
/// frame, so their sets keep none, and an empty heap of theirs goes after
/// its time ([`goes_past`], [`keep_least`]), or at once where the run keeps
/// no heap at all.
fn spares(set: usize, split: &Split) -> usize {
    usize::from(!split.on || set < SET_STAYS)
}

/// What a piece is for, for the minute's fill line: the pool it is counted
/// in (`crate::hostmem`), in four classes.
const CLASSES: usize = 4;
const CLASS_NAMES: [&str; CLASSES] = ["buffers", "geometry", "ray tracing", "others"];

/// The class of a piece of `pool`: the buffers a frame makes and lets go
/// (what binding takes, copies, upload and read-back memory), the chunks of
/// streamed geometry (`crate::pieces`), ray tracing's memory, and the rest.
fn class_of(pool: crate::hostmem::Pool) -> usize {
    use crate::hostmem::Pool;
    match pool {
        Pool::Bind | Pool::Copies | Pool::Upload | Pool::ReadBack => 0,
        Pool::Geometry => 1,
        Pool::RayTracing => 2,
        _ => 3,
    }
}

/// A heap's bytes in pieces taken, by class ([`class_of`]).
type Fill = [u64; CLASSES];

/// A heap's pieces: what is free of it and what is taken. No host object:
/// the placing is tried without one (the tests' replay).
struct Room {
    /// The heap's bytes.
    size: u64,
    /// Free pieces: offset to length, none touching another.
    free: BTreeMap<u64, u64>,
    /// Their bytes.
    free_bytes: u64,
    /// The bytes of its pieces taken, by class: for the minute's fill line.
    taken: Fill,
    /// When its last piece came back (`crate::host::now_ms`); `None` while
    /// a piece of it is taken.
    emptied: Option<u64>,
    /// It was kept empty past its set's spare ([`sweep`]): the rule before
    /// would have released it. Until a piece is taken from it again.
    kept: bool,
    /// Its residency priority is the low one (`crate::residency`): while it
    /// is kept empty and is not the spare.
    low: bool,
}

impl Room {
    /// A new heap's of `size` bytes, its first piece (`len` bytes of
    /// `class`, at 0) taken.
    fn with_first(size: u64, len: u64, class: usize) -> Room {
        let mut free = BTreeMap::new();
        if size > len {
            free.insert(len, size - len);
        }
        let mut taken = [0; CLASSES];
        taken[class] = len;
        Room { size, free, free_bytes: size - len, taken, emptied: None, kept: false, low: false }
    }

    fn empty(&self) -> bool {
        self.free_bytes == self.size
    }

    /// The first free piece by offset of at least `len` bytes: its offset
    /// and length (first fit).
    fn fit(&self, len: u64) -> Option<(u64, u64)> {
        self.free.iter().find(|&(_, &n)| n >= len).map(|(&at, &n)| (at, n))
    }

    /// Takes `len` bytes of `class` from the start of the free piece at
    /// `at`, `n` bytes long ([`Room::fit`]).
    fn cut(&mut self, at: u64, n: u64, len: u64, class: usize) {
        self.free.remove(&at);
        if n > len {
            self.free.insert(at + len, n - len);
        }
        self.free_bytes -= len;
        self.taken[class] += len;
        self.emptied = None;
    }

    /// The piece of `class` at `at`, `len` bytes, is free again: joined
    /// with the free pieces beside it. Whether that leaves the heap empty.
    fn join(&mut self, class: usize, mut at: u64, mut len: u64) -> bool {
        self.free_bytes += len;
        self.taken[class] = self.taken[class].saturating_sub(len);
        if let Some((&before, &n)) = self.free.range(..at).next_back()
            && before + n == at
        {
            self.free.remove(&before);
            at = before;
            len += n;
        }
        if let Some(&n) = self.free.get(&(at + len)) {
            self.free.remove(&(at + len));
            len += n;
        }
        self.free.insert(at, len);
        self.empty()
    }
}

/// Where a piece of `len` bytes is taken, of a set's heaps (`rooms`: number
/// and pieces): the fullest heap that has a free piece that long, and that
/// piece's offset and length (module comment, "Heaps go back"). Of the
/// empty ones the spare first, the one emptied last: the kept ones stay
/// empty for their time, and are low.
fn fullest<'a>(
    rooms: impl Iterator<Item = (usize, &'a Room)>,
    len: u64,
) -> Option<(usize, u64, u64)> {
    rooms
        .filter_map(|(i, room)| {
            let (at, n) = room.fit(len)?;
            Some((room.free_bytes, room.emptied, i, at, n))
        })
        .min_by_key(|&(free, emptied, ..)| (free, std::cmp::Reverse(emptied)))
        .map(|(_, _, i, at, n)| (i, at, n))
}

struct Heap {
    heap: ID3D12Heap,
    room: Room,
}
// SAFETY: D3D12 heaps are free-threaded. (A heap goes from thread to thread
// in the table of heaps and in the list of those released later.)
unsafe impl Send for Heap {}

/// How long after the host made no heap for a set the making is tried again,
/// in milliseconds (module comment, "A making refused is tried again").
const RETRY_MS: u64 = 10_000;

/// A set's makings the host refused, since the last heap it made for the
/// set (module comment, "A making refused is tried again"). No host object:
/// the rule is tried without one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Refusal {
    /// When the last making failed, or the last try after one began
    /// (`crate::host::now_ms`); `None`: the set is not refused.
    at: Option<u64>,
    /// The makings that failed.
    tries: u32,
}

impl Refusal {
    /// A set that is not refused.
    const NONE: Refusal = Refusal { at: None, tries: 0 };

    /// Whether a take that found no room may make a heap at `now`: always
    /// for a set that is not refused; for a refused one only once
    /// [`RETRY_MS`] have passed, and then this take alone, as the try is
    /// noted at `now` (under the lock: the takes that come while its making
    /// is under way wait out the time again).
    fn may_try(&mut self, now: u64) -> bool {
        match self.at {
            None => true,
            Some(at) if now.saturating_sub(at) < RETRY_MS => false,
            Some(_) => {
                self.at = Some(now);
                true
            }
        }
    }

    /// A making failed at `now`. Whether it is the first since the set made
    /// a heap (the one that is said).
    fn failed(&mut self, now: u64) -> bool {
        self.at = Some(now);
        self.tries += 1;
        self.tries == 1
    }

    /// A heap was made. For a refused set, the makings that failed before
    /// it (0: another take's making was under way when the first failed);
    /// the set is refused no more.
    fn made(&mut self) -> Option<u32> {
        self.at?;
        let tries = self.tries;
        *self = Refusal::NONE;
        Some(tries)
    }
}

struct Pool {
    /// By number; `None`: released, the number free for the next heap made.
    heaps: Vec<Option<Heap>>,
    /// The makings of this set's heaps the host refused ([`Refusal`]).
    refusal: Refusal,
    /// When a heap of this set was last let go (`crate::host::now_ms`).
    gone_at: Option<u64>,
}

/// The heaps, by set ([`SETS`]).
static POOLS: Mutex<[Pool; SETS]> =
    Mutex::new([const { Pool { heaps: Vec::new(), refusal: Refusal::NONE, gone_at: None } }; SETS]);

/// What waits to be released at the next look ([`let_go`]): the set and the
/// thing (a heap; the tests try the rule with no host object).
type Later<T> = Mutex<Vec<(usize, T)>>;

/// The heaps taken out of the table inside a buffer's destructor (module
/// comment, "No heap is released inside a buffer's destructor"), until the
/// next look releases them ([`second`]). Never held with `POOLS`.
static LATER: Later<Heap> = Mutex::new(Vec::new());

/// `items` of set number `set` go: released by `now` at once, or with
/// `inside` (the call is inside the host's destruction of a buffer) put in
/// `later` for the next look ([`take_later`]), where nothing of them is
/// dropped here.
fn let_go<T>(
    later: &Later<T>,
    set: usize,
    items: Vec<T>,
    inside: bool,
    now: impl FnOnce(usize, Vec<T>),
) {
    if items.is_empty() {
        return;
    }
    if inside {
        let mut later = later.lock().unwrap_or_else(|e| e.into_inner());
        later.extend(items.into_iter().map(|item| (set, item)));
    } else {
        now(set, items);
    }
}

/// What [`let_go`] put in `later`, taken out for the caller to release with
/// no lock held, in the order it came.
fn take_later<T>(later: &Later<T>) -> Vec<(usize, T)> {
    std::mem::take(&mut *later.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Buffers placed, buffers given back, pieces lost (a buffer that took no
/// private data), heaps released.
static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn pools() -> std::sync::MutexGuard<'static, [Pool; SETS]> {
    POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a kind may keep empty past its spare (module comment, "Empty heaps
/// kept for a time").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Keep {
    /// How many heaps. 0: none, an empty heap past the spare goes at once.
    heaps: usize,
    /// For how long from when a heap emptied, in milliseconds.
    ms: u64,
}

/// The run's bound ([`keep_asked`]): what a kind keeps, and how many heaps
/// the card's kind keeps while the card's use is over the layer's target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Asked {
    keep: Keep,
    full_heaps: usize,
}

/// The bound where the run names none: 256 MiB (two heaps) for 20 s, and
/// nothing on a card over its target. The most the run may name: 1024 MiB,
/// 300 s.
const KEEP_MB_DEFAULT: u64 = 256;
const KEEP_FULL_MB_DEFAULT: u64 = 0;
const KEEP_MB_MOST: u64 = 1024;
const KEEP_SECONDS_DEFAULT: u64 = 20;
const KEEP_SECONDS_MOST: u64 = 300;

/// A heap made this long after one of its kind was let go, at most, is
/// counted as made again (the minute line): the release saved no memory
/// for long and cost a making.
const AGAIN_MS: u64 = 60_000;

/// What the run asks for: `SIMONE_HEAP_KEEP_MB=<n>`, the most MiB of empty
/// heaps a kind keeps past its spare (0 to [`KEEP_MB_MOST`], whole heaps of
/// it: under one heap's size is none), `SIMONE_HEAP_KEEP_SECONDS=<n>`, for
/// how long (1 to [`KEEP_SECONDS_MOST`]), and `SIMONE_HEAP_KEEP_FULL_MB=<n>`,
/// the most MiB the card's kind keeps while the card's use is over the
/// layer's target (as the first, and never more than it). Not set, or not
/// such a number: the defaults.
fn keep_asked(mb: Option<&str>, seconds: Option<&str>, full_mb: Option<&str>) -> Asked {
    let number = |value: Option<&str>| value.and_then(|v| v.trim().parse::<u64>().ok());
    let heaps = |mb: u64| ((mb << 20) / HEAP) as usize;
    let mb = number(mb).filter(|&mb| mb <= KEEP_MB_MOST).unwrap_or(KEEP_MB_DEFAULT);
    let full_mb = number(full_mb).filter(|&mb| mb <= KEEP_MB_MOST).unwrap_or(KEEP_FULL_MB_DEFAULT);
    let seconds = number(seconds)
        .filter(|s| (1..=KEEP_SECONDS_MOST).contains(s))
        .unwrap_or(KEEP_SECONDS_DEFAULT);
    Asked {
        keep: Keep { heaps: heaps(mb), ms: seconds * 1000 },
        full_heaps: heaps(full_mb).min(heaps(mb)),
    }
}

/// What a kind keeps now, of what the run asks for (`asked`). The card's
/// kind (`card`) keeps `asked.full_heaps` while the card's use is over the
/// layer's target (`over`): none, unless the run asks. There every heap
/// held empty is memory the textures miss, so the heaps go as before, and
/// the free space of the heaps is what the rule before left.
fn keep_now(asked: Asked, card: bool, over: bool) -> Keep {
    if card && over { Keep { heaps: asked.full_heaps, ms: asked.keep.ms } } else { asked.keep }
}

/// What one set keeps, of what its kind keeps now (`keep`, in heaps of
/// [`HEAP`]: [`keep_now`]): the kind's bytes over the `shares` sets of the
/// kind, in whole heaps of the set's `size`. So the sets of the card's kind
/// keep together no more than the one pool kept, and a set whose heap is
/// larger than its share keeps none. One set of heaps of [`HEAP`]: `keep`.
fn keep_for(keep: Keep, size: u64, shares: u64) -> Keep {
    let bytes = keep.heaps as u64 * HEAP / shares.max(1);
    Keep { heaps: (bytes / size.max(STEP)) as usize, ms: keep.ms }
}

/// The bytes of empty heaps a set with no spare keeps at the least for the
/// time of kept heaps ([`keep_least`]): one heap of the sizes where the run
/// names none.
const LEAST_KEPT: u64 = LIFE_MB << 20;

/// What a set keeps now (`keep`: [`keep_for`]), and never less than a set
/// with no spare needs (module comment, "A pool with no spare keeps one
/// heap for the time"): with `spares` 0, one heap of the set's `size` at
/// the least, or of a smaller size as many as make [`LEAST_KEPT`], for
/// `keep.ms`, also where the bound is none because the card's use is past
/// the target. Unchanged for a set with a spare (every set with no split),
/// and where the run keeps no heap at all (`asked`, its bound, is none:
/// `SIMONE_HEAP_KEEP_MB=0`).
fn keep_least(keep: Keep, asked: Keep, size: u64, spares: usize) -> Keep {
    if spares > 0 || asked.heaps == 0 {
        return keep;
    }
    let least = ((LEAST_KEPT / size.max(STEP)) as usize).max(1);
    Keep { heaps: keep.heaps.max(least), ms: keep.ms }
}

/// The run's bound ([`keep_asked`]), read once and said.
fn keep() -> Asked {
    static KEEP: OnceLock<Asked> = OnceLock::new();
    *KEEP.get_or_init(|| {
        let asked = keep_asked(
            std::env::var("SIMONE_HEAP_KEEP_MB").ok().as_deref(),
            std::env::var("SIMONE_HEAP_KEEP_SECONDS").ok().as_deref(),
            std::env::var("SIMONE_HEAP_KEEP_FULL_MB").ok().as_deref(),
        );
        if asked.keep.heaps == 0 {
            tracing::info!(
                "placed buffers: an empty heap past its kind's spare is released at once \
                 (SIMONE_HEAP_KEEP_MB=0)"
            );
        } else {
            tracing::info!(
                "placed buffers: a kind keeps up to {} MB of empty heaps past its spare, each \
                 heap for {} s; the card's kind keeps {} MB while the card's use is over the \
                 target (SIMONE_HEAP_KEEP_MB, SIMONE_HEAP_KEEP_SECONDS, SIMONE_HEAP_KEEP_FULL_MB)",
                asked.keep.heaps as u64 * (HEAP >> 20),
                asked.keep.ms / 1000,
                asked.full_heaps as u64 * (HEAP >> 20)
            );
        }
        asked
    })
}

/// Whether the card's use was over the layer's target at the last look
/// ([`second`]): read where a heap empties, with no call into the system.
static OVER_TARGET: AtomicBool = AtomicBool::new(false);

/// A kind's empty heaps (number, when it emptied), the one emptied last
/// first; of two emptied at once, the lower number first.
fn newest_first(empty: &[(usize, u64)]) -> Vec<(usize, u64)> {
    let mut order = empty.to_vec();
    order.sort_by_key(|&(number, since)| (std::cmp::Reverse(since), number));
    order
}

/// The spare of a kind's empty heaps (`empty`: number, when it emptied):
/// the one emptied last. It has no time, as before.
fn spare(empty: &[(usize, u64)]) -> Option<usize> {
    newest_first(empty).first().map(|&(number, _)| number)
}

/// Which of a kind's empty heaps (`empty`: number, when it emptied, in any
/// order) are released at `now`: all but the spare ([`spare`]) and, of the
/// others, the `keep.heaps` emptied last, each while it emptied less than
/// `keep.ms` ago. So a kind holds one empty heap with no time, as before,
/// and at most `keep.heaps` more, none longer than `keep.ms`.
#[cfg(test)]
fn goes(empty: &[(usize, u64)], now: u64, keep: Keep) -> Vec<usize> {
    goes_past(empty, now, keep, 1)
}

/// The rule of [`goes`] for a set that holds `spares` empty heaps with no
/// time ([`spares`]). With 1 the heap emptied last is the spare, as before.
/// With 0 it has no place of its own: every empty heap is kept by the bound
/// and its time, or goes.
fn goes_past(empty: &[(usize, u64)], now: u64, keep: Keep, spares: usize) -> Vec<usize> {
    newest_first(empty)
        .iter()
        .skip(spares)
        .enumerate()
        .filter(|&(place, &(_, since))| place >= keep.heaps || now.saturating_sub(since) >= keep.ms)
        .map(|(_, &(number, _))| number)
        .collect()
}

/// With the lock held: `pool`'s empty heaps that go at `now` ([`goes_past`]),
/// taken out of the table for the caller to release with no lock held
/// ([`gone`]). Those that stay past the spare are marked kept and given the
/// low residency priority; the spare has its own again. `pool` is set number
/// `set`'s: the one rule for every set, by the set's heap size, its share of
/// its kind's bound ([`keep_for`]) and whether it has a spare ([`spares`]).
fn sweep(pool: &mut Pool, set: usize, now: u64) -> Vec<Heap> {
    let empty: Vec<(usize, u64)> = pool
        .heaps
        .iter()
        .enumerate()
        .filter_map(|(i, h)| Some((i, h.as_ref()?.room.emptied?)))
        .collect();
    if empty.is_empty() {
        return Vec::new();
    }
    let card = kind_of(set) == Kind::Card;
    let split = split();
    let asked = keep();
    let with_no_time = spares(set, &split);
    let keep = keep_least(
        keep_for(
            keep_now(asked, card, OVER_TARGET.load(Ordering::Relaxed)),
            split.sizes[set],
            split.shares(set),
        ),
        asked.keep,
        split.sizes[set],
        with_no_time,
    );
    let go = goes_past(&empty, now, keep, with_no_time);
    let spare_now = if with_no_time == 0 { None } else { spare(&empty) };
    let mut released = Vec::new();
    for &(number, _) in &empty {
        if go.contains(&number) {
            if let Some(h) = pool.heaps[number].take() {
                if h.room.kept {
                    MINUTE.add(M_KEPT_GONE, 1);
                }
                released.push(h);
            }
        } else if let Some(h) = pool.heaps[number].as_mut() {
            let past_spare = Some(number) != spare_now;
            h.room.kept |= past_spare;
            if card && h.room.low != past_spare && (h.room.low || crate::residency::on()) {
                h.room.low = past_spare;
                crate::residency::pieces_heap(&h.heap, place_of(set), past_spare);
            }
        }
    }
    if !released.is_empty() {
        pool.gone_at = Some(now);
    }
    released
}

/// Releases `heaps` of set number `set`, taken out of the table
/// ([`sweep`]): with no lock held, the host's release of a heap.
fn gone(set: usize, heaps: Vec<Heap>) {
    for h in heaps {
        crate::hostmem::heap_of_pieces_gone(place_of(set), h.room.size);
        COUNT[3].fetch_add(1, Ordering::Relaxed);
        MINUTE.add(M_GONE + set, 1);
        drop(h);
    }
}

// The minute's sums (`crate::minute`). By set (the first of [`SETS`] each):
// heaps made, heaps let go, heaps made within [`AGAIN_MS`] after one of the
// set was let go.
const M_MADE: usize = 0;
const M_GONE: usize = M_MADE + SETS;
const M_AGAIN: usize = M_GONE + SETS;
/// The time of the driver calls that made the heaps, and of the longest, in
/// nanoseconds.
const M_MADE_NS: usize = M_AGAIN + SETS;
const M_MADE_MOST_NS: usize = M_MADE_NS + 1;
/// Heaps kept past the spare: taken again (a making saved), and let go
/// unused when their time ended or the bound fell.
const M_KEPT_TAKEN: usize = M_MADE_MOST_NS + 1;
const M_KEPT_GONE: usize = M_KEPT_TAKEN + 1;
const M_SUMS: usize = M_KEPT_GONE + 1;

static MINUTE: crate::minute::Sums<M_SUMS> = crate::minute::Sums::new();
static MINUTE_GATE: crate::minute::Gate = crate::minute::Gate::new();

/// Once a second, in every build (`crate::hostmem::second`): notes whether
/// the card's use is over the target, releases the heaps that went inside a
/// buffer's destructor ([`let_go`]) and the kept heaps whose time ended (of
/// the card's kind once its use is over the target, all but what
/// [`keep_least`] holds), and once a minute says the heaps' two lines at
/// INFO.
pub(crate) fn second() {
    let over = crate::cardmem::figures().is_some_and(|f| f.used > f.target());
    OVER_TARGET.store(over, Ordering::Relaxed);
    // The heaps that went inside a buffer's destructor since the last look
    // ([`let_go`]): released here, with no lock held.
    for (set, heap) in take_later(&LATER) {
        gone(set, vec![heap]);
    }
    let now = crate::host::now_ms();
    for set in 0..SETS {
        let released = {
            let mut pools = pools();
            sweep(&mut pools[set], set, now)
        };
        gone(set, released);
    }
    if MINUTE_GATE.due(now).is_none() {
        return;
    }
    let split = split();
    // (Copied under the lock, counted and written with none held.)
    let fills: [Vec<Fill>; SETS] = {
        let pools = pools();
        std::array::from_fn(|set| pools[set].heaps.iter().flatten().map(|h| h.room.taken).collect())
    };
    let held: [[u64; 2]; SETS] = std::array::from_fn(|set| {
        let all = filled(&fills[set], split.sizes[set]).0;
        [all.heaps, all.empty]
    });
    let residency = crate::residency::text();
    tracing::info!("{}", minute_text(&held, &MINUTE.take(), keep(), over, &residency, &split));
    tracing::info!("{}", fill_text(&fills, &split));
}

/// The first minute line's text: by set the heaps held and, of them, empty
/// (`held`), the minute's sums (`sums`), the run's bound (`asked`), whether
/// the card's use is over the target (`over`), the residency priorities'
/// words (`residency`), and the run's split (`split`): with it the line
/// names the card's sets by life, and a heap's size for each set.
fn minute_text(
    held: &[[u64; 2]; SETS],
    sums: &[u64; M_SUMS],
    asked: Asked,
    over: bool,
    residency: &str,
    split: &Split,
) -> String {
    let said = sets_said(split.on);
    // A count's total and its parts by set.
    let by_set = |of: &dyn Fn(usize) -> u64| {
        let total: u64 = said.iter().map(|&set| of(set)).sum();
        let sets = said
            .iter()
            .map(|&set| format!("{} {}", set_name(set, split.on), of(set)))
            .collect::<Vec<_>>()
            .join(", ");
        format!("{total} ({sets})")
    };
    let ms = |ns: u64| ns as f64 / 1e6;
    let bound = if asked.keep.heaps == 0 {
        "none is kept (SIMONE_HEAP_KEEP_MB=0)".to_owned()
    } else {
        format!(
            "a kind keeps at most {} MB for {} s{}, the card's kind now {} MB{}",
            asked.keep.heaps as u64 * (HEAP >> 20),
            asked.keep.ms / 1000,
            if split.on {
                " (each of the card's four pools a quarter of it, a pool with no spare one heap \
                 at the least)"
            } else {
                ""
            },
            keep_now(asked, true, over).heaps as u64 * (HEAP >> 20),
            if over { " (the card is over its target)" } else { "" }
        )
    };
    let (heaps, of_one) = if split.on {
        let sizes = said
            .iter()
            .map(|&set| format!("{} {} MB", set_name(set, true), split.sizes[set] >> 20))
            .collect::<Vec<_>>()
            .join(", ");
        (format!("placed-buffer heaps by life (a heap: {sizes})"), "its pool")
    } else {
        (format!("placed-buffer heaps of {} MB", HEAP >> 20), "the kind")
    };
    format!(
        "{heaps}, last minute: held {}, of them empty {}; made {} in {:.1} \
         ms, the longest {:.1} ms; let go {}; made within {} s after one of {of_one} was let go \
         {}; kept empty past the spare: {} taken again (a making saved), {} let go unused; \
         {bound}; {residency}",
        by_set(&|set| held[set][0]),
        by_set(&|set| held[set][1]),
        by_set(&|set| sums[M_MADE + set]),
        ms(sums[M_MADE_NS]),
        ms(sums[M_MADE_MOST_NS]),
        by_set(&|set| sums[M_GONE + set]),
        AGAIN_MS / 1000,
        by_set(&|set| sums[M_AGAIN + set]),
        sums[M_KEPT_TAKEN],
        sums[M_KEPT_GONE],
    )
}

/// A count of heaps and their bytes, for the minute's fill line.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Filled {
    /// The heaps: all of a kind, or those that hold a piece of a class.
    heaps: u64,
    /// The bytes of the pieces taken: all, or the class's.
    taken: u64,
    /// The free bytes of those heaps.
    free: u64,
    /// Of the heaps, those under a quarter full (the empty ones too).
    sparse: u64,
    /// Of the heaps, those with no piece taken (none, for a class).
    empty: u64,
}

/// A set's fill, of its heaps' bytes taken by class (`heaps`, a heap
/// each, of `size` bytes): of all its heaps, and by class of the heaps that
/// hold a piece of the class. A heap with pieces of two classes is counted
/// in both, with all its free bytes: the classes' heaps and free bytes may
/// add up to more than the set's, their bytes taken add up to the set's.
fn filled(heaps: &[Fill], size: u64) -> (Filled, [Filled; CLASSES]) {
    let mut all = Filled::default();
    let mut classes = [Filled::default(); CLASSES];
    for fill in heaps {
        let taken: u64 = fill.iter().sum();
        let free = size.saturating_sub(taken);
        let sparse = u64::from(taken.saturating_mul(4) < size);
        all.heaps += 1;
        all.taken += taken;
        all.free += free;
        all.sparse += sparse;
        all.empty += u64::from(taken == 0);
        for (of_class, &bytes) in classes.iter_mut().zip(fill) {
            if bytes > 0 {
                of_class.heaps += 1;
                of_class.taken += bytes;
                of_class.free += free;
                of_class.sparse += sparse;
            }
        }
    }
    (all, classes)
}

/// The second minute line's text: by set the heaps, their MB taken and
/// free and the heaps under a quarter full, and in brackets the same by
/// class, of the heaps that hold a piece of the class ([`filled`]).
/// `fills`: by set, a heap each. With the run's split (`split`) the card's
/// sets are named by life, each with its heap's size: the line tells the
/// pools apart, and which of them holds heaps that are nearly empty.
fn fill_text(fills: &[Vec<Fill>; SETS], split: &Split) -> String {
    let mb = |bytes: u64| (bytes + (1 << 19)) >> 20;
    let kinds = sets_said(split.on)
        .iter()
        .map(|&set| {
            let name = set_name(set, split.on);
            let (all, classes) = filled(&fills[set], split.sizes[set]);
            if all.heaps == 0 {
                return format!("{name} no heap");
            }
            let of_size =
                if split.on { format!(" of {} MB", split.sizes[set] >> 20) } else { String::new() };
            let by_class = (0..CLASSES)
                .filter(|&c| classes[c].heaps > 0)
                .map(|c| {
                    format!(
                        "{} {} MB in {} heaps with {} MB free, {} under 25 % full",
                        CLASS_NAMES[c],
                        mb(classes[c].taken),
                        classes[c].heaps,
                        mb(classes[c].free),
                        classes[c].sparse
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            // (A kind whose heaps are all empty has no class to name.)
            let by_class =
                if by_class.is_empty() { String::new() } else { format!(" [{by_class}]") };
            format!(
                "{name} {} heaps{of_size}, {} MB taken, {} MB free, {} under 25 % full, of them \
                 {} empty{}",
                all.heaps,
                mb(all.taken),
                mb(all.free),
                all.sparse,
                all.empty,
                by_class
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let heaps = if split.on {
        "placed-buffer heaps by life".to_owned()
    } else {
        format!("placed-buffer heaps of {} MB", HEAP >> 20)
    };
    format!(
        "{heaps}, their fill (in brackets by class; a heap with pieces of two classes counts in \
         both): {kinds}"
    )
}

/// A piece of `len` bytes of a heap of set number `set`, whose heaps are
/// `size` bytes ([`set_for`], the run's [`Split`]), for what `class` names
/// ([`class_of`]): the heap, its number and the offset. Taken from the
/// fullest heap with a free piece that long (module
/// comment, "Heaps go back"), first fit within it; a heap is made when none
/// has room.
///
/// `POOLS` protects the table only: the heap is made with no lock held, so
/// that a creation (a driver call for the heap's bytes) never holds up the buffers the
/// host gives back ([`put_back`]) or another take that finds room. The made
/// heap is then installed under the lock, in a free number looked for again
/// (one may have been released meanwhile), with its first piece cut from it.
/// A heap is in `POOLS` only once installed, so nothing cuts from it or
/// releases it before. Two takes short of room at once make a heap each; one
/// that empties goes by the rule for empty heaps, as any other.
#[track_caller]
fn take(
    device: &ID3D12Device,
    set: usize,
    size: u64,
    class: usize,
    len: u64,
) -> Option<(ID3D12Heap, usize, u64)> {
    let kind = kind_of(set);
    {
        let mut pools = pools();
        let pool = &mut pools[set];
        let found = fullest(
            pool.heaps.iter().enumerate().filter_map(|(i, h)| Some((i, &h.as_ref()?.room))),
            len,
        );
        if let Some((i, at, n)) = found
            && let Some(h) = pool.heaps[i].as_mut()
        {
            h.room.cut(at, n, len, class);
            // A heap kept past the spare is taken again: the rule before
            // had released it and would make one here.
            if std::mem::take(&mut h.room.kept) {
                MINUTE.add(M_KEPT_TAKEN, 1);
            }
            if std::mem::take(&mut h.room.low) {
                crate::residency::pieces_heap(&h.heap, kind.place(), false);
            }
            return Some((h.heap.clone(), i, at));
        }
        // A set the host made no heap for: no making until its time has
        // passed, then this take's alone ([`Refusal::may_try`]).
        if !pool.refusal.may_try(crate::host::now_ms()) {
            return None;
        }
    }
    // (Read, and said, before the first heap is: with no lock held.)
    keep();
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: size,
        Properties: match kind {
            Kind::Card => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Kind::Upload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Kind::ReadBack => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            Kind::Shared => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    let began = std::time::Instant::now();
    // SAFETY: plain creation.
    let made = unsafe { device.CreateHeap(&desc, &mut heap) };
    let took = began.elapsed().as_nanos() as u64;
    let Some(heap) = made.as_ref().ok().and(heap) else {
        // (Noted under the lock, said with none held.)
        let first = pools()[set].refusal.failed(crate::host::now_ms());
        if first {
            let error = made.err();
            tracing::warn!(
                ?error,
                kind = kind as usize,
                set = SET_NAMES[set],
                size,
                "no heap for placed buffers could be made: until one can be, a buffer of this \
                 set that finds no room in its heaps is made committed, and a chunk of a \
                 reserved buffer is refused; the making is tried again every {} s (said at the \
                 first refusal, and when a heap is made again)",
                RETRY_MS / 1000
            );
        }
        return None;
    };
    crate::made::at("heap of placed buffers", size);
    crate::hostmem::heap_of_pieces(kind.place(), size);
    crate::host::name(&heap, || "a heap of placed buffers".into());
    // (Before it is in the table: no other call for this heap is under way.)
    crate::residency::pieces_heap(&heap, kind.place(), false);
    let made = Heap { heap: heap.clone(), room: Room::with_first(size, len, class) };
    MINUTE.add(M_MADE + set, 1);
    MINUTE.add(M_MADE_NS, took);
    MINUTE.most(M_MADE_MOST_NS, took);
    let now = crate::host::now_ms();
    let (number, refused_before) = {
        let mut pools = pools();
        let pool = &mut pools[set];
        if pool.gone_at.is_some_and(|at| now.saturating_sub(at) <= AGAIN_MS) {
            MINUTE.add(M_AGAIN + set, 1);
        }
        let number = match pool.heaps.iter().position(Option::is_none) {
            Some(i) => {
                pool.heaps[i] = Some(made);
                i
            }
            None => {
                pool.heaps.push(Some(made));
                pool.heaps.len() - 1
            }
        };
        (number, pool.refusal.made())
    };
    if let Some(tries) = refused_before {
        tracing::info!(
            kind = kind as usize,
            set = SET_NAMES[set],
            tries,
            "a heap for placed buffers could be made again: the set is refused no more"
        );
    }
    Some((heap, number, 0))
}

/// Gives a placed buffer's piece back ([`put_back`]), counted. `inside`:
/// the call is inside the host's destruction of the buffer.
fn give(set: usize, heap: usize, class: usize, at: u64, len: u64, inside: bool) {
    put_back(set, heap, class, at, len, inside);
    COUNT[1].fetch_add(1, Ordering::Relaxed);
}

/// A piece of `class` free again: joined with the free pieces beside it
/// ([`Room::join`]). Where it leaves its heap empty, the empty heaps of its
/// set (number `set`) that go now are released ([`sweep`]): all but the
/// spare and those kept for a time (module comment, "Heaps go back", "Empty
/// heaps kept for a time"). A heap is looked at for release here and at the
/// look once a second ([`second`]) only, and only while it has no piece
/// taken ([`Room::emptied`]): so no heap of any set goes while a buffer or a
/// [`Tiles`] lies in it. With `inside` (the call is inside the host's
/// destruction of a buffer, [`Piece`]) the heaps that go are not released
/// here but at the next look ([`let_go`]): one of them may be the heap the
/// buffer being destroyed lies in.
fn put_back(set: usize, heap: usize, class: usize, at: u64, len: u64, inside: bool) {
    let released = {
        let mut pools = pools();
        let pool = &mut pools[set];
        let Some(Some(h)) = pool.heaps.get_mut(heap) else { return };
        if h.room.join(class, at, len) {
            let now = crate::host::now_ms();
            h.room.emptied = Some(now);
            sweep(pool, set, now)
        } else {
            Vec::new()
        }
    };
    // Dropped outside the lock: the host's release of a heap.
    let_go(&LATER, set, released, inside, gone);
}

/// The piece a placed buffer lies in, given back when the host destroys the
/// buffer: private data of the buffer, a minimal COM object (its first
/// field the table of `IUnknown`'s three methods). Its bytes are counted in
/// `pool` (`crate::hostmem`) while it is taken.
#[repr(C)]
struct Piece {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: crate::hostmem::Pool,
    /// The set its heap is of ([`set_for`]), and the heap's number in it.
    set: usize,
    heap: usize,
    at: u64,
    len: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Piece::query, add_ref: Piece::add_ref, release: Piece::release };

/// The key of a [`Piece`] in a buffer's private data.
const KEY: GUID = GUID::from_u128(0x8f3a_2c51_6d0b_4e7a_9c14_5b2e_71d8_a6f3);

impl Piece {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Piece`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Piece::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        unsafe { &*this.cast::<Piece>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        let left = unsafe { &*this.cast::<Piece>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `buffer`.
            let piece = unsafe { Box::from_raw(this.cast::<Piece>()) };
            crate::hostmem::piece_back(piece.pool, place_of(piece.set), piece.len);
            // (Inside the buffer's destruction: no heap is released here.)
            give(piece.set, piece.heap, class_of(piece.pool), piece.at, piece.len, true);
        }
        left
    }
}

/// A buffer of `size` bytes of `kind` for `pool`, placed in a heap of ours,
/// starting in `state` with `flags`; `None` where it is too large for one
/// or no heap can be made (the caller makes a committed one, as before).
/// Its bytes are not zeroed. Its life is its pool's ([`life_of`]).
#[track_caller]
pub(crate) fn buffer(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    buffer_of(device, kind, pool, life_of(pool), size, state, flags)
}

/// As [`buffer`], for a buffer that stays as `life` says: of the card's
/// kind, it lies in a heap of the pool of that life (module comment, "Pools
/// by life").
#[track_caller]
pub(crate) fn buffer_of(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    life: Life,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    let len = size.max(1).next_multiple_of(STEP);
    if len > MOST {
        return None;
    }
    // (Read, and said, with no lock held.)
    let split = split();
    let set = set_for(kind, life, len, &split);
    let (heap, number, at) = take(device, set, split.sizes[set], class_of(pool), len)?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a heap of ours and a piece of it nothing else lies in.
    let placed = unsafe { device.CreatePlacedResource(&heap, at, &desc, state, None, &mut made) };
    let Some(buffer) = placed.as_ref().ok().and(made) else {
        give(set, number, class_of(pool), at, len, false);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = ?placed.err(),
                size,
                kind = kind as usize,
                "a buffer could not be placed in a heap of ours: committed instead (said once)"
            );
        });
        return None;
    };
    let piece = Box::into_raw(Box::new(Piece {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        pool,
        set,
        heap: number,
        at,
        len,
    }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(piece.cast()) };
    // SAFETY: a plain call on a live buffer; the host takes a reference of
    // its own, and releases it when it destroys the buffer.
    if unsafe { buffer.SetPrivateDataInterface(&KEY, &unknown) }.is_err() {
        // The piece is given back when `unknown` goes, right here: keep it
        // out of the heap instead, so that nothing else is placed in it
        // while this buffer lives.
        std::mem::forget(unknown);
        COUNT[2].fetch_add(1, Ordering::Relaxed);
    }
    // Counted while taken; a lost piece stays counted, as it stays taken.
    crate::hostmem::piece(pool, kind.place(), len);
    COUNT[0].fetch_add(1, Ordering::Relaxed);
    Some(buffer)
}

/// A piece of a heap of ours with no buffer placed in it: memory that tiles of a reserved
/// resource are mapped to (`crate::sparse`). Counted in its pool (`crate::hostmem`) while it is
/// held, and given back when it is dropped: its holder drops it only once no tile is mapped to
/// it and no submission that may use it is running, so a piece is never another buffer's while
/// the card may reach it through a mapping.
/// A piece that was one buffer's is another's only in a later submission: D3D12 needs no
/// aliasing barrier there ("the synchronization definition of ExecuteCommandLists is equivalent
/// to an aliasing barrier", `CreatePlacedResource`), and a buffer needs no initialization.
pub(crate) struct Tiles {
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    len: u64,
    /// The set its heap is of ([`set_for`]).
    set: usize,
    pool: crate::hostmem::Pool,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Tiles {}
// SAFETY: as above.
unsafe impl Sync for Tiles {}

impl Tiles {
    /// The heap it lies in.
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        &self.heap
    }

    /// Its offset in the heap, in bytes (on 64 KiB, a tile's size).
    pub(crate) fn at(&self) -> u64 {
        self.at
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        crate::hostmem::piece_back(self.pool, place_of(self.set), self.len);
        // (Dropped by its holder, in no buffer's destruction: the heaps that
        // go with it are released at once.)
        put_back(self.set, self.number, class_of(self.pool), self.at, self.len, false);
    }
}

/// A piece of `len` bytes (whole 64 KiB tiles, at most the largest piece a buffer is cut from)
/// of a heap of `kind` for `pool`, with no buffer in it; `None` where it is larger or no heap
/// has room and none can be made. Its life is its pool's ([`life_of`]): a chunk of streamed
/// geometry, or of ray tracing's structure memory or positions.
pub(crate) fn tiles(device: &ID3D12Device, kind: Kind, pool: crate::hostmem::Pool, len: u64) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) || len > MOST {
        return None;
    }
    // (Read, and said, with no lock held.)
    let split = split();
    let set = set_for(kind, life_of(pool), len, &split);
    let (heap, number, at) = take(device, set, split.sizes[set], class_of(pool), len)?;
    crate::hostmem::piece(pool, kind.place(), len);
    Some(Tiles { heap, number, at, len, set, pool })
}

/// For the line of `crate::made`: buffers placed and given back since the
/// start, pieces lost, heaps held, heaps released since the start.
pub(crate) fn counts() -> [u64; 5] {
    // (With those that wait for the next look to be released: [`LATER`].)
    let heaps = pools().iter().map(|p| p.heaps.iter().flatten().count() as u64).sum::<u64>()
        + LATER.lock().unwrap_or_else(|e| e.into_inner()).len() as u64;
    [
        COUNT[0].load(Ordering::Relaxed),
        COUNT[1].load(Ordering::Relaxed),
        COUNT[2].load(Ordering::Relaxed),
        heaps,
        COUNT[3].load(Ordering::Relaxed),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_FOR_20S: Keep = Keep { heaps: 2, ms: 20_000 };
    const NONE: Keep = Keep { heaps: 0, ms: 20_000 };

    fn sorted(mut numbers: Vec<usize>) -> Vec<usize> {
        numbers.sort_unstable();
        numbers
    }

    #[test]
    fn the_spare_stays_with_no_time() {
        assert_eq!(goes(&[], 5_000, TWO_FOR_20S), Vec::<usize>::new());
        assert_eq!(spare(&[]), None);
        // One empty heap is the spare: it stays, however long it is empty,
        // with the keeping on or off.
        assert_eq!(goes(&[(3, 100)], 100, TWO_FOR_20S), Vec::<usize>::new());
        assert_eq!(goes(&[(3, 100)], 10_000_000, TWO_FOR_20S), Vec::<usize>::new());
        assert_eq!(goes(&[(3, 100)], 10_000_000, NONE), Vec::<usize>::new());
        assert_eq!(spare(&[(3, 100)]), Some(3));
    }

    #[test]
    fn with_no_keeping_one_empty_heap_stays_as_before() {
        // The heap emptied last is the spare; every other goes at once.
        let empty = [(0, 1_000), (4, 3_000), (2, 2_000)];
        assert_eq!(spare(&empty), Some(4));
        assert_eq!(sorted(goes(&empty, 3_000, NONE)), vec![0, 2]);
    }

    #[test]
    fn empty_heaps_past_the_spare_are_kept_for_their_time() {
        let empty = [(0, 1_000), (1, 5_000), (2, 9_000)];
        assert_eq!(spare(&empty), Some(2));
        // Both are within the time: none goes.
        assert_eq!(goes(&empty, 9_000, TWO_FOR_20S), Vec::<usize>::new());
        assert_eq!(goes(&empty, 20_999, TWO_FOR_20S), Vec::<usize>::new());
        // Heap 0 emptied 20 s ago: it goes, heap 1 stays.
        assert_eq!(goes(&empty, 21_000, TWO_FOR_20S), vec![0]);
        assert_eq!(goes(&empty, 24_999, TWO_FOR_20S), vec![0]);
        // Then heap 1 too. The spare stays.
        assert_eq!(sorted(goes(&empty, 25_000, TWO_FOR_20S)), vec![0, 1]);
        assert_eq!(sorted(goes(&empty, 9_000_000, TWO_FOR_20S)), vec![0, 1]);
    }

    #[test]
    fn no_more_heaps_are_kept_than_the_bound() {
        // Four empty at one time, two may be kept: the one emptied first
        // goes at once, though its time is not over.
        let empty = [(7, 4_000), (5, 1_000), (6, 2_000), (9, 3_000)];
        assert_eq!(spare(&empty), Some(7));
        assert_eq!(goes(&empty, 4_000, TWO_FOR_20S), vec![5]);
        // With a bound of one heap, the two emptied first go.
        assert_eq!(sorted(goes(&empty, 4_000, Keep { heaps: 1, ms: 20_000 })), vec![5, 6]);
        // What stays is at most the spare and the bound.
        for heaps in 0..5 {
            let stay = empty.len() - goes(&empty, 4_000, Keep { heaps, ms: 20_000 }).len();
            assert_eq!(stay, (1 + heaps).min(empty.len()));
        }
    }

    #[test]
    fn heaps_emptied_at_one_time_have_one_spare() {
        let empty = [(2, 500), (1, 500), (3, 500)];
        // The lowest number is the spare, by both functions.
        assert_eq!(spare(&empty), Some(1));
        assert_eq!(sorted(goes(&empty, 500, NONE)), vec![2, 3]);
        assert_eq!(goes(&empty, 500, TWO_FOR_20S), Vec::<usize>::new());
    }

    #[test]
    fn a_clock_before_the_emptying_releases_nothing_early() {
        // (The time a heap emptied is read under the lock, `now` before it
        // by another thread: never negative.)
        assert_eq!(goes(&[(0, 9_000), (1, 9_500)], 8_000, TWO_FOR_20S), Vec::<usize>::new());
    }

    const ASKED: Asked = Asked { keep: TWO_FOR_20S, full_heaps: 0 };

    #[test]
    fn the_bound_is_the_runs_in_whole_heaps() {
        assert_eq!(keep_asked(None, None, None), ASKED);
        assert_eq!(keep_asked(Some(""), Some(""), Some("")), ASKED);
        assert_eq!(keep_asked(Some("many"), Some("-3"), Some("x")), ASKED);
        let heaps = |mb| keep_asked(Some(mb), None, None).keep.heaps;
        // 0 MiB: none is kept. Under one heap's size: none.
        assert_eq!(heaps("0"), 0);
        assert_eq!(heaps("100"), 0);
        assert_eq!(heaps("128"), 1);
        assert_eq!(heaps(" 300 "), 2);
        assert_eq!(heaps("1024"), 8);
        // Past the most: the default.
        assert_eq!(heaps("1025"), 2);
        let ms = |seconds| keep_asked(None, Some(seconds), None).keep.ms;
        assert_eq!(ms("5"), 5_000);
        assert_eq!(ms("300"), 300_000);
        assert_eq!(ms("0"), 20_000);
        assert_eq!(ms("301"), 20_000);
        // The default bound is 256 MiB, and nothing on a full card.
        assert_eq!(ASKED.keep.heaps as u64 * HEAP, 256 << 20);
        assert_eq!(KEEP_FULL_MB_DEFAULT, 0);
    }

    #[test]
    fn the_bound_on_a_full_card_is_the_runs_and_never_past_the_other() {
        let full =
            |mb: Option<&str>, full_mb: &str| keep_asked(mb, None, Some(full_mb)).full_heaps;
        assert_eq!(full(None, "0"), 0);
        assert_eq!(full(None, "127"), 0);
        assert_eq!(full(None, "128"), 1);
        assert_eq!(full(None, "256"), 2);
        // Never more than the kind keeps at other times.
        assert_eq!(full(None, "1024"), 2);
        assert_eq!(full(Some("128"), "512"), 1);
        assert_eq!(full(Some("0"), "512"), 0);
        // Not such a number: none.
        assert_eq!(full(None, "2000"), 0);
        assert_eq!(full(None, "some"), 0);
    }

    #[test]
    fn a_card_over_its_target_keeps_no_heap_unless_the_run_asks() {
        assert_eq!(keep_now(ASKED, true, false), TWO_FOR_20S);
        assert_eq!(keep_now(ASKED, true, true), Keep { heaps: 0, ms: 20_000 });
        // The PC's kinds do not go by the card's target.
        assert_eq!(keep_now(ASKED, false, true), TWO_FOR_20S);
        assert_eq!(keep_now(ASKED, false, false), TWO_FOR_20S);
        // The run asks for one heap on a full card.
        let one = Asked { keep: TWO_FOR_20S, full_heaps: 1 };
        assert_eq!(keep_now(one, true, true), Keep { heaps: 1, ms: 20_000 });
        assert_eq!(keep_now(one, true, false), TWO_FOR_20S);
        // So on a full card the kept heaps go at the next look, as the rule
        // before released them, and only the spare stays.
        let empty = [(0, 1_000), (1, 5_000), (2, 9_000)];
        assert_eq!(goes(&empty, 9_500, keep_now(ASKED, true, false)), Vec::<usize>::new());
        assert_eq!(sorted(goes(&empty, 9_500, keep_now(ASKED, true, true))), vec![0, 1]);
        assert_eq!(goes(&empty, 9_500, keep_now(ASKED, true, true)), goes(&empty, 9_500, NONE));
    }

    #[test]
    fn the_minute_line_names_every_count() {
        let mut sums = [0u64; M_SUMS];
        sums[M_MADE] = 3;
        sums[M_MADE + 1] = 1;
        sums[M_GONE] = 2;
        sums[M_GONE + 2] = 1;
        sums[M_AGAIN] = 2;
        sums[M_MADE_NS] = 95_200_000;
        sums[M_MADE_MOST_NS] = 41_000_000;
        sums[M_KEPT_TAKEN] = 4;
        sums[M_KEPT_GONE] = 1;
        let held = [[6, 2], [2, 1], [1, 0], [0, 0], [0, 0], [0, 0], [0, 0]];
        assert_eq!(
            minute_text(&held, &sums, ASKED, true, "residency priorities off", &Split::OFF),
            "placed-buffer heaps of 128 MB, last minute: held 9 (card 6, upload 2, read-back 1, \
             shared 0), of them empty 3 (card 2, upload 1, read-back 0, shared 0); made 4 (card \
             3, upload 1, read-back 0, shared 0) in 95.2 ms, the longest 41.0 ms; let go 3 (card \
             2, upload 0, read-back 1, shared 0); made within 60 s after one of the kind was let \
             go 2 (card 2, upload 0, read-back 0, shared 0); kept empty past the spare: 4 taken \
             again (a making saved), 1 let go unused; a kind keeps at most 256 MB for 20 s, the \
             card's kind now 0 MB (the card is over its target); residency priorities off"
        );
        let free = minute_text(&held, &sums, ASKED, false, "x", &Split::OFF);
        assert!(free.ends_with("for 20 s, the card's kind now 256 MB; x"));
        let none = Asked { keep: NONE, full_heaps: 0 };
        let quiet = minute_text(&[[0, 0]; SETS], &[0; M_SUMS], none, false, "x", &Split::OFF);
        assert!(quiet.contains(
            "made 0 (card 0, upload 0, read-back 0, shared 0) in 0.0 ms, the longest 0.0 ms"
        ));
        assert!(quiet.ends_with("none is kept (SIMONE_HEAP_KEEP_MB=0); x"));
    }

    #[test]
    fn the_minutes_sums_have_a_place_each() {
        // By set three counts, then four single ones.
        assert_eq!(M_SUMS, 3 * SETS + 4);
        assert_eq!(SET_NAMES[Kind::Card as usize], "card");
        assert_eq!(SET_NAMES[Kind::Upload as usize], "upload");
        assert_eq!(SET_NAMES[Kind::ReadBack as usize], "read-back");
        assert_eq!(SET_NAMES[Kind::Shared as usize], "shared");
        assert_eq!(place_of(Kind::Card as usize), crate::hostmem::Place::Card);
        assert_eq!(place_of(Kind::Shared as usize), crate::hostmem::Place::Pc);
    }

    #[test]
    fn a_piece_has_the_class_of_its_pool() {
        use crate::hostmem::Pool;
        for pool in [Pool::Bind, Pool::Copies, Pool::Upload, Pool::ReadBack] {
            assert_eq!(CLASS_NAMES[class_of(pool)], "buffers");
        }
        assert_eq!(CLASS_NAMES[class_of(Pool::Geometry)], "geometry");
        assert_eq!(CLASS_NAMES[class_of(Pool::RayTracing)], "ray tracing");
        for pool in [Pool::Textures, Pool::Streamed, Pool::FedHeap, Pool::Diagnostics] {
            assert_eq!(CLASS_NAMES[class_of(pool)], "others");
        }
    }

    const MB: u64 = 1 << 20;

    #[test]
    fn the_fill_counts_heaps_bytes_and_the_heaps_under_a_quarter() {
        assert_eq!(filled(&[], HEAP), (Filled::default(), [Filled::default(); CLASSES]));
        let heaps = [
            // Full of buffers.
            [128 * MB, 0, 0, 0],
            // A quarter full: not under a quarter.
            [0, 32 * MB, 0, 0],
            // Under a quarter, of two classes.
            [MB, 4 * MB, 0, 0],
            // One chunk of ray tracing's holds a heap.
            [0, 0, 64 << 10, 0],
            // Empty: the spare.
            [0, 0, 0, 0],
        ];
        let (all, classes) = filled(&heaps, HEAP);
        let taken = 128 * MB + 32 * MB + 5 * MB + (64 << 10);
        assert_eq!(
            all,
            Filled { heaps: 5, taken, free: 5 * HEAP - taken, sparse: 3, empty: 1 }
        );
        // Buffers: the full heap and the shared one, whose free bytes count.
        assert_eq!(
            classes[0],
            Filled { heaps: 2, taken: 129 * MB, free: 123 * MB, sparse: 1, empty: 0 }
        );
        // Geometry: the quarter-full heap and the shared one.
        assert_eq!(
            classes[1],
            Filled { heaps: 2, taken: 36 * MB, free: 96 * MB + 123 * MB, sparse: 1, empty: 0 }
        );
        assert_eq!(
            classes[2],
            Filled { heaps: 1, taken: 64 << 10, free: HEAP - (64 << 10), sparse: 1, empty: 0 }
        );
        assert_eq!(classes[3], Filled::default());
        // The classes' bytes taken add up to the kind's.
        assert_eq!(classes.iter().map(|c| c.taken).sum::<u64>(), all.taken);
    }

    #[test]
    fn the_fill_line_names_every_kind_and_the_classes_it_holds() {
        // (With no split the card's other sets hold no heap, and the line
        // does not name them.)
        let fills: [Vec<Fill>; SETS] = [
            vec![[100 * MB, 0, 0, 0], [MB, 4 * MB, 2 * MB, 0], [0, 0, 0, 0]],
            vec![[10 * MB, 0, 0, 0]],
            Vec::new(),
            vec![[0, 0, 0, 3 * MB]],
            Vec::new(),
            Vec::new(),
            Vec::new(),
        ];
        let mut spare_only: [Vec<Fill>; SETS] = std::array::from_fn(|_| Vec::new());
        spare_only[Kind::Card as usize] = vec![[0; CLASSES]];
        assert!(fill_text(&spare_only, &Split::OFF).contains(
            "card 1 heaps, 0 MB taken, 128 MB free, 1 under 25 % full, of them 1 empty; upload no \
             heap; read-back no heap; shared no heap"
        ));
        assert_eq!(
            fill_text(&fills, &Split::OFF),
            "placed-buffer heaps of 128 MB, their fill (in brackets by class; a heap with pieces \
             of two classes counts in both): card 3 heaps, 107 MB taken, 277 MB free, 2 under 25 \
             % full, of them 1 empty [buffers 101 MB in 2 heaps with 149 MB free, 1 under 25 % \
             full, geometry 4 MB in 1 heaps with 121 MB free, 1 under 25 % full, ray tracing 2 \
             MB in 1 heaps with 121 MB free, 1 under 25 % full]; upload 1 heaps, 10 MB taken, \
             118 MB free, 1 under 25 % full, of them 0 empty [buffers 10 MB in 1 heaps with 118 \
             MB free, 1 under 25 % full]; read-back no heap; shared 1 heaps, 3 MB taken, 125 MB \
             free, 1 under 25 % full, of them 0 empty [others 3 MB in 1 heaps with 125 MB free, \
             1 under 25 % full]"
        );
    }

    #[test]
    fn a_piece_has_the_life_of_its_pool_unless_its_taker_names_one() {
        use crate::hostmem::Pool;
        // A list's indirect arguments are the one taker of the card's kind
        // that binding has: they stay.
        assert_eq!(life_of(Pool::Bind), Life::Stays);
        assert_eq!(life_of(Pool::Geometry), Life::Geometry);
        assert_eq!(life_of(Pool::RayTracing), Life::Structures);
        for pool in [Pool::Copies, Pool::Upload, Pool::ReadBack, Pool::Diagnostics] {
            assert_eq!(life_of(pool), Life::Frame);
        }
    }

    const BY_LIFE: Split =
        Split { on: true, sizes: [64 * MB, HEAP, HEAP, HEAP, 32 * MB, 32 * MB, 32 * MB] };

    #[test]
    fn the_split_is_on_unless_the_run_says_no() {
        assert_eq!(split_asked(None, None), BY_LIFE);
        assert_eq!(split_asked(Some("1"), None), BY_LIFE);
        assert_eq!(split_asked(Some(""), Some("")), BY_LIFE);
        for no in ["0", " off ", "FALSE", "no"] {
            assert_eq!(split_asked(Some(no), None), Split::OFF);
            // Off: the sizes the run names are not used.
            assert_eq!(split_asked(Some(no), Some("64,32,16,32")), Split::OFF);
        }
        // With no split every heap is 128 MiB, as before.
        assert_eq!(Split::OFF.sizes, [HEAP; SETS]);
        // The PC's kinds keep their size with the split too.
        for set in [Kind::Upload, Kind::ReadBack, Kind::Shared] {
            assert_eq!(BY_LIFE.sizes[set as usize], HEAP);
        }
    }

    #[test]
    fn the_sizes_are_the_runs_where_they_are_four_such_numbers() {
        assert_eq!(sizes_asked("64,32,32,32"), Some([64, 32, 32, 32]));
        assert_eq!(sizes_asked(" 128 , 64 , 4 , 32 "), Some([128, 64, 4, 32]));
        // Under the largest piece, but for the chunks of geometry: not such a list.
        assert_eq!(sizes_asked("16,32,32,32"), None);
        assert_eq!(sizes_asked("64,16,32,32"), None);
        assert_eq!(sizes_asked("64,32,32,16"), None);
        assert_eq!(sizes_asked("64,32,2,32"), None);
        // Past 128, not a power of two, too few, too many, not numbers.
        assert_eq!(sizes_asked("256,32,32,32"), None);
        assert_eq!(sizes_asked("64,48,32,32"), None);
        assert_eq!(sizes_asked("64,32,32"), None);
        assert_eq!(sizes_asked("64,32,32,32,32"), None);
        assert_eq!(sizes_asked("large"), None);
        assert_eq!(sizes_asked(""), None);
        let asked = split_asked(None, Some("128,64,16,32"));
        assert!(asked.on);
        assert_eq!(asked.sizes[Kind::Card as usize], 128 * MB);
        assert_eq!(asked.sizes[SET_STAYS], 64 * MB);
        assert_eq!(asked.sizes[SET_GEOMETRY], 16 * MB);
        assert_eq!(asked.sizes[SET_STRUCTURES], 32 * MB);
        // Not such a list: the defaults.
        assert_eq!(split_asked(None, Some("64,32,2,32")), BY_LIFE);
    }

    #[test]
    fn a_piece_of_the_cards_lies_in_the_set_of_its_life() {
        let lives = [
            (Life::Frame, Kind::Card as usize),
            (Life::Stays, SET_STAYS),
            (Life::Geometry, SET_GEOMETRY),
            (Life::Structures, SET_STRUCTURES),
        ];
        for (life, set) in lives {
            assert_eq!(set_for(Kind::Card, life, 4 * MB, &BY_LIFE), set);
            assert_eq!(kind_of(set), Kind::Card);
            // With no split, the card's one set.
            assert_eq!(set_for(Kind::Card, life, 4 * MB, &Split::OFF), Kind::Card as usize);
            // The PC's kinds have one set each, whatever the life.
            for kind in [Kind::Upload, Kind::ReadBack, Kind::Shared] {
                assert_eq!(set_for(kind, life, 4 * MB, &BY_LIFE), kind as usize);
                assert_eq!(kind_of(kind as usize), kind);
            }
        }
        // Every piece that is placed (at most 32 MiB) has a heap that holds
        // it: with the default sizes in the set of its life.
        for (life, set) in lives {
            assert_eq!(set_for(Kind::Card, life, MOST, &BY_LIFE), set);
        }
        // Where the run names heaps of 16 MiB for the chunks, a longer piece
        // of that life lies with the frame's buffers.
        let small = split_asked(None, Some("64,32,16,32"));
        assert_eq!(set_for(Kind::Card, Life::Geometry, 16 * MB, &small), SET_GEOMETRY);
        assert_eq!(set_for(Kind::Card, Life::Geometry, 32 * MB, &small), Kind::Card as usize);
        assert!(small.sizes[Kind::Card as usize] >= MOST);
    }

    #[test]
    fn the_sets_have_a_name_each_and_the_lines_name_the_cards_first() {
        assert_eq!(sets_said(false), &[0, 1, 2, 3]);
        assert_eq!(sets_said(true), &[0, SET_STAYS, SET_GEOMETRY, SET_STRUCTURES, 1, 2, 3]);
        let names: Vec<&str> = sets_said(true).iter().map(|&set| set_name(set, true)).collect();
        assert_eq!(
            names,
            [
                "card frame",
                "card stays",
                "card geometry",
                "card ray tracing",
                "upload",
                "read-back",
                "shared"
            ]
        );
        assert_eq!(set_name(Kind::Card as usize, false), "card");
        assert_eq!(place_of(SET_GEOMETRY), crate::hostmem::Place::Card);
        assert_eq!(place_of(SET_STAYS), crate::hostmem::Place::Card);
        assert_eq!(place_of(SET_STRUCTURES), crate::hostmem::Place::Card);
    }

    #[test]
    fn only_the_frames_set_of_the_cards_keeps_a_spare_with_the_split() {
        // With no split every set keeps its spare, as before.
        for set in 0..SETS {
            assert_eq!(spares(set, &Split::OFF), 1);
        }
        assert_eq!(spares(Kind::Card as usize, &BY_LIFE), 1);
        for set in [Kind::Upload, Kind::ReadBack, Kind::Shared] {
            assert_eq!(spares(set as usize, &BY_LIFE), 1);
        }
        for set in [SET_STAYS, SET_GEOMETRY, SET_STRUCTURES] {
            assert_eq!(spares(set, &BY_LIFE), 0);
        }
        // With a spare: the rule before.
        let empty = [(0, 1_000), (1, 5_000), (2, 9_000)];
        assert_eq!(goes_past(&empty, 9_500, NONE, 1), goes(&empty, 9_500, NONE));
        assert_eq!(goes_past(&empty, 9_500, TWO_FOR_20S, 1), goes(&empty, 9_500, TWO_FOR_20S));
        // With none, and nothing kept (a card over its target): every empty
        // heap goes, the one emptied last too.
        assert_eq!(sorted(goes_past(&empty, 9_500, NONE, 0)), vec![0, 1, 2]);
        assert_eq!(goes_past(&[(3, 100)], 100, NONE, 0), vec![3]);
        // With none, and two kept for 20 s: the two emptied last stay for
        // their time, and no heap stays past it.
        assert_eq!(goes_past(&empty, 9_500, TWO_FOR_20S, 0), vec![0]);
        assert_eq!(sorted(goes_past(&empty, 25_000, TWO_FOR_20S, 0)), vec![0, 1]);
        assert_eq!(sorted(goes_past(&empty, 29_000, TWO_FOR_20S, 0)), vec![0, 1, 2]);
    }

    #[test]
    fn the_cards_sets_share_the_bound_of_the_cards_kind() {
        // One set of heaps of 128 MiB: the kind's bound, as before.
        assert_eq!(keep_for(TWO_FOR_20S, HEAP, 1), TWO_FOR_20S);
        assert_eq!(keep_for(NONE, HEAP, 1), NONE);
        for set in 0..SETS {
            assert_eq!(Split::OFF.shares(set), 1);
            let (size, shares) = (Split::OFF.sizes[set], Split::OFF.shares(set));
            assert_eq!(keep_for(TWO_FOR_20S, size, shares), TWO_FOR_20S);
        }
        // With the split each of the card's four sets has a quarter of 256
        // MiB: one heap of 64 MiB, two of 32 MiB.
        assert_eq!(BY_LIFE.shares(Kind::Card as usize), 4);
        assert_eq!(BY_LIFE.shares(Kind::Upload as usize), 1);
        let kept = |set: usize, keep: Keep| {
            let keep = keep_for(keep, BY_LIFE.sizes[set], BY_LIFE.shares(set));
            assert_eq!(keep.ms, 20_000);
            keep.heaps as u64 * BY_LIFE.sizes[set]
        };
        let cards = [Kind::Card as usize, SET_STAYS, SET_GEOMETRY, SET_STRUCTURES];
        assert_eq!(kept(Kind::Card as usize, TWO_FOR_20S), 64 * MB);
        assert_eq!(kept(SET_GEOMETRY, TWO_FOR_20S), 64 * MB);
        // Together never more than the one pool kept.
        for heaps in 0..9 {
            let keep = Keep { heaps, ms: 20_000 };
            let together: u64 = cards.iter().map(|&set| kept(set, keep)).sum();
            assert!(together <= heaps as u64 * HEAP);
        }
        // A card over its target keeps none in any set (the default).
        for set in cards {
            assert_eq!(kept(set, keep_now(ASKED, true, true)), 0);
        }
        // The PC's kinds keep what they kept.
        assert_eq!(kept(Kind::Upload as usize, TWO_FOR_20S), 256 * MB);
    }

    #[test]
    fn a_set_with_no_spare_keeps_one_heap_for_the_time_on_a_full_card_too() {
        // What a set keeps: its share of the bound ([`keep_for`]), and the
        // least of a set with no spare.
        let kept = |split: &Split, set: usize, now: Keep| {
            let (size, spares) = (split.sizes[set], spares(set, split));
            keep_least(keep_for(now, size, split.shares(set)), ASKED.keep, size, spares)
        };
        // A card over its target: the bound is none.
        let full = keep_now(ASKED, true, true);
        assert_eq!(full, NONE);
        let one_for_20s = Keep { heaps: 1, ms: 20_000 };
        for set in [SET_STAYS, SET_GEOMETRY, SET_STRUCTURES] {
            // One heap of 32 MiB for the time, where none was kept.
            assert_eq!(keep_for(full, BY_LIFE.sizes[set], BY_LIFE.shares(set)), NONE);
            assert_eq!(kept(&BY_LIFE, set, full), one_for_20s);
            // Under the target: the share, two heaps of 32 MiB, as before.
            assert_eq!(kept(&BY_LIFE, set, TWO_FOR_20S), TWO_FOR_20S);
        }
        // The frame's set has its spare, and the PC's kinds theirs: as
        // before.
        assert_eq!(kept(&BY_LIFE, Kind::Card as usize, full), NONE);
        assert_eq!(kept(&BY_LIFE, Kind::Card as usize, TWO_FOR_20S), one_for_20s);
        for set in [Kind::Upload, Kind::ReadBack, Kind::Shared] {
            assert_eq!(kept(&BY_LIFE, set as usize, TWO_FOR_20S), TWO_FOR_20S);
        }
        // With no split every set has its spare: as before.
        for set in 0..SETS {
            for now in [full, TWO_FOR_20S] {
                assert_eq!(kept(&Split::OFF, set, now), now);
            }
        }
        // So the most a full card holds more than before: 3 x 32 MiB.
        let cards = [Kind::Card as usize, SET_STAYS, SET_GEOMETRY, SET_STRUCTURES];
        let more: u64 = cards
            .iter()
            .map(|&set| kept(&BY_LIFE, set, full).heaps as u64 * BY_LIFE.sizes[set])
            .sum();
        assert_eq!(more, 96 * MB);
        // Heaps of another size (`SIMONE_HEAP_LIFE_MB`): of a smaller one as
        // many as make 32 MiB, of a larger one one heap.
        assert_eq!(LEAST_KEPT, 32 * MB);
        assert_eq!(keep_least(NONE, TWO_FOR_20S, 4 * MB, 0).heaps, 8);
        assert_eq!(keep_least(NONE, TWO_FOR_20S, 16 * MB, 0).heaps, 2);
        assert_eq!(keep_least(NONE, TWO_FOR_20S, 64 * MB, 0).heaps, 1);
        assert_eq!(keep_least(NONE, TWO_FOR_20S, HEAP, 0).heaps, 1);
        // Never less than the bound, and the bound's time.
        let five = Keep { heaps: 5, ms: 7_000 };
        assert_eq!(keep_least(five, TWO_FOR_20S, 32 * MB, 0), five);
        assert_eq!(keep_least(Keep { heaps: 0, ms: 7_000 }, TWO_FOR_20S, 32 * MB, 0).ms, 7_000);
        // Where the run keeps no heap at all (`SIMONE_HEAP_KEEP_MB=0`), and
        // for a set with a spare: nothing more.
        assert_eq!(keep_least(NONE, NONE, 32 * MB, 0), NONE);
        assert_eq!(keep_least(NONE, TWO_FOR_20S, 32 * MB, 1), NONE);
        // What it does to the heaps of a set with no spare on a full card.
        // Before, a heap that emptied went at once.
        let before = keep_for(full, 32 * MB, 4);
        assert_eq!(goes_past(&[(3, 1_000)], 1_000, before, 0), vec![3]);
        // Now it stays for 20 s from when it emptied, and then goes.
        let least = kept(&BY_LIFE, SET_GEOMETRY, full);
        assert_eq!(goes_past(&[(3, 1_000)], 1_000, least, 0), Vec::<usize>::new());
        assert_eq!(goes_past(&[(3, 1_000)], 20_999, least, 0), Vec::<usize>::new());
        assert_eq!(goes_past(&[(3, 1_000)], 21_000, least, 0), vec![3]);
        // Of two empty heaps only the one emptied last stays.
        assert_eq!(goes_past(&[(3, 1_000), (5, 2_000)], 2_000, least, 0), vec![3]);
        assert_eq!(sorted(goes_past(&[(3, 1_000), (5, 2_000)], 22_000, least, 0)), vec![3, 5]);
    }

    #[test]
    fn a_making_refused_is_tried_again_once_in_the_time() {
        // A set that is not refused may make a heap at any time, and a heap
        // made changes nothing there.
        let mut refusal = Refusal::NONE;
        assert!(refusal.may_try(0));
        assert!(refusal.may_try(5));
        assert_eq!(refusal.made(), None);
        assert_eq!(refusal, Refusal::NONE);
        // The host makes no heap at 1 000 ms: the first of the streak (the
        // one that is said). No take makes a heap for the time.
        assert!(refusal.failed(1_000));
        assert!(!refusal.may_try(1_000));
        assert!(!refusal.may_try(1_001));
        assert!(!refusal.may_try(1_000 + RETRY_MS - 1));
        // A clock before the refusal (read before the lock) tries nothing.
        assert!(!refusal.may_try(900));
        // After the time one take tries, and only that one: the takes that
        // come while its making is under way wait out the time again.
        assert!(refusal.may_try(1_000 + RETRY_MS));
        assert!(!refusal.may_try(1_000 + RETRY_MS));
        assert!(!refusal.may_try(1_000 + RETRY_MS + 1));
        assert!(!refusal.may_try(1_000 + 2 * RETRY_MS - 1));
        // That making fails too, 40 ms later: not said again, and the time
        // is from then.
        assert!(!refusal.failed(1_040 + RETRY_MS));
        assert!(!refusal.may_try(1_000 + 2 * RETRY_MS));
        assert!(!refusal.may_try(1_039 + 2 * RETRY_MS));
        assert!(refusal.may_try(1_040 + 2 * RETRY_MS));
        // So a set makes at most one call in the time: of takes at every
        // millisecond of a minute, with every making refused, six try.
        let mut storm = Refusal::NONE;
        let mut tries = 0;
        for now in 0..60_000u64 {
            if storm.may_try(now) {
                tries += 1;
                storm.failed(now);
            }
        }
        assert_eq!(RETRY_MS, 10_000);
        assert_eq!(tries, 6);
        assert_eq!(storm.tries, 6);
        // The heap is made: the set is refused no more, with the makings
        // that failed for the line, and the next refusal is a first again.
        assert_eq!(refusal.made(), Some(2));
        assert_eq!(refusal, Refusal::NONE);
        assert!(refusal.may_try(1_041 + 2 * RETRY_MS));
        assert!(refusal.failed(90_000));
        assert_eq!(refusal.made(), Some(1));
    }

    #[test]
    fn what_goes_inside_a_buffers_destructor_is_released_at_the_next_look() {
        use std::sync::atomic::AtomicUsize;
        /// Stands for a heap: counts where it is dropped (the host's
        /// release).
        struct Thing<'a>(&'a AtomicUsize);
        impl Drop for Thing<'_> {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        let dropped = AtomicUsize::new(0);
        let dropped_now = || dropped.load(Ordering::Relaxed);
        let later: Later<Thing<'_>> = Mutex::new(Vec::new());
        let things = |n: usize| (0..n).map(|_| Thing(&dropped)).collect::<Vec<_>>();
        // What the release at once is given: the set and how many.
        let mut at_once: Vec<(usize, usize)> = Vec::new();
        // Nothing goes: nothing is listed and nothing released.
        let_go(&later, 5, Vec::new(), true, |set, items| at_once.push((set, items.len())));
        let_go(&later, 5, Vec::new(), false, |set, items| at_once.push((set, items.len())));
        assert!(at_once.is_empty());
        assert!(later.lock().unwrap().is_empty());
        // Inside a buffer's destruction: none is dropped there, and the
        // release at once is not called.
        let_go(&later, 5, things(2), true, |set, items| at_once.push((set, items.len())));
        let_go(&later, 6, things(1), true, |set, items| at_once.push((set, items.len())));
        assert_eq!(dropped_now(), 0);
        assert!(at_once.is_empty());
        assert_eq!(later.lock().unwrap().len(), 3);
        // Outside one: released at once, and the list is not touched.
        let_go(&later, 0, things(2), false, |set, items| at_once.push((set, items.len())));
        assert_eq!(at_once, vec![(0, 2)]);
        assert_eq!(dropped_now(), 2);
        assert_eq!(later.lock().unwrap().len(), 3);
        // The next look takes them all, each with its set, in the order
        // they came, with the list's lock let go; they are released where
        // the look drops them.
        let taken = take_later(&later);
        assert!(later.try_lock().is_ok_and(|list| list.is_empty()));
        assert_eq!(taken.iter().map(|(set, _)| *set).collect::<Vec<_>>(), vec![5, 5, 6]);
        assert_eq!(dropped_now(), 2);
        drop(taken);
        assert_eq!(dropped_now(), 5);
        // A look with nothing listed takes nothing.
        assert!(take_later(&later).is_empty());
        assert_eq!(dropped_now(), 5);
    }

    #[test]
    fn a_rooms_pieces_join_when_they_come_back() {
        let mut room = Room::with_first(32 * MB, 4 * MB, 1);
        assert!(!room.empty());
        assert_eq!(room.fit(28 * MB), Some((4 * MB, 28 * MB)));
        assert_eq!(room.fit(28 * MB + 1), None);
        // Two more pieces, first fit: each at the start of the free piece.
        let (at, n) = room.fit(MB).unwrap();
        room.cut(at, n, MB, 2);
        let (at, n) = room.fit(8 * MB).unwrap();
        assert_eq!(at, 5 * MB);
        room.cut(at, n, 8 * MB, 1);
        assert_eq!(room.taken, [0, 12 * MB, MB, 0]);
        assert_eq!(room.free_bytes, 19 * MB);
        // The middle piece comes back: a hole of its length, first fit for
        // the next piece that short.
        assert!(!room.join(2, 4 * MB, MB));
        assert_eq!(room.fit(MB), Some((4 * MB, MB)));
        assert_eq!(room.fit(2 * MB), Some((13 * MB, 19 * MB)));
        // The first comes back: joined with the hole after it.
        assert!(!room.join(1, 0, 4 * MB));
        assert_eq!(room.fit(5 * MB), Some((0, 5 * MB)));
        // The last: the heap is empty, in one free piece.
        assert!(room.join(1, 5 * MB, 8 * MB));
        assert!(room.empty());
        assert_eq!(room.fit(32 * MB), Some((0, 32 * MB)));
        assert_eq!(room.free.len(), 1);
        assert_eq!(room.taken, [0; CLASSES]);
        // A piece of the heap's whole size leaves no free piece.
        let full = Room::with_first(4 * MB, 4 * MB, 1);
        assert_eq!(full.fit(STEP), None);
        assert_eq!(full.free_bytes, 0);
    }

    #[test]
    fn a_piece_is_taken_from_the_fullest_heap_that_has_room() {
        let rooms = [
            Room::with_first(32 * MB, 8 * MB, 1),
            Room::with_first(32 * MB, 30 * MB, 1),
            Room::with_first(32 * MB, 20 * MB, 1),
        ];
        let pick = |len: u64| fullest(rooms.iter().enumerate(), len);
        // The fullest with room: heap 1 for a small piece, heap 2 for one
        // that heap 1 has no room for, heap 0 for a still longer one.
        assert_eq!(pick(2 * MB), Some((1, 30 * MB, 2 * MB)));
        assert_eq!(pick(4 * MB), Some((2, 20 * MB, 12 * MB)));
        assert_eq!(pick(16 * MB), Some((0, 8 * MB, 24 * MB)));
        assert_eq!(pick(25 * MB), None);
        // An empty heap is taken last, and of two the one emptied last (the
        // spare).
        let mut early = Room::with_first(32 * MB, MB, 1);
        early.join(1, 0, MB);
        early.emptied = Some(1_000);
        let mut late = Room::with_first(32 * MB, MB, 1);
        late.join(1, 0, MB);
        late.emptied = Some(2_000);
        let empties = [early, late];
        assert_eq!(fullest(empties.iter().enumerate(), MB), Some((1, 0, 32 * MB)));
        let all = rooms.iter().chain(&empties).enumerate();
        assert_eq!(fullest(all, 25 * MB), Some((4, 0, 32 * MB)));
    }

    #[test]
    fn the_lines_tell_the_pools_by_life_apart() {
        let mut sums = [0u64; M_SUMS];
        sums[M_MADE + SET_GEOMETRY] = 4;
        sums[M_MADE + SET_STRUCTURES] = 2;
        sums[M_GONE + SET_GEOMETRY] = 3;
        sums[M_AGAIN + SET_GEOMETRY] = 1;
        sums[M_MADE_NS] = 21_500_000;
        sums[M_MADE_MOST_NS] = 6_100_000;
        // (By set number: the frame's, upload, read-back, shared, stays,
        // geometry, ray tracing.)
        let held = [[1, 1], [2, 1], [1, 0], [0, 0], [3, 0], [20, 0], [6, 1]];
        let line = minute_text(&held, &sums, ASKED, true, "x", &BY_LIFE);
        assert!(line.starts_with(
            "placed-buffer heaps by life (a heap: card frame 64 MB, card stays 32 MB, card \
             geometry 32 MB, card ray tracing 32 MB, upload 128 MB, read-back 128 MB, shared 128 \
             MB), last minute: held 33 (card frame 1, card stays 3, card geometry 20, card ray \
             tracing 6, upload 2, read-back 1, shared 0), of them empty 3 (card frame 1, card \
             stays 0, card geometry 0, card ray tracing 1, upload 1, read-back 0, shared 0); \
             made 6 (card frame 0, card stays 0, card geometry 4, card ray tracing 2, upload 0, \
             read-back 0, shared 0) in 21.5 ms, the longest 6.1 ms; let go 3 (card frame 0, card \
             stays 0, card geometry 3, card ray tracing 0, upload 0, read-back 0, shared 0); \
             made within 60 s after one of its pool was let go 1 (card frame 0, card stays 0, \
             card geometry 1, card ray tracing 0, upload 0, read-back 0, shared 0); kept empty \
             past the spare: 0 taken again (a making saved), 0 let go unused; "
        ));
        assert!(line.ends_with(
            "a kind keeps at most 256 MB for 20 s (each of the card's four pools a quarter of \
             it, a pool with no spare one heap at the least), the card's kind now 0 MB (the card \
             is over its target); x"
        ));
        let mut fills: [Vec<Fill>; SETS] = std::array::from_fn(|_| Vec::new());
        fills[Kind::Card as usize] = vec![[0, 0, 3 * MB, 0]];
        fills[Kind::Upload as usize] = vec![[10 * MB, 0, 0, 0]];
        fills[SET_STAYS] = vec![[30 * MB, 0, 0, 0]];
        fills[SET_GEOMETRY] = vec![[0, 32 * MB, 0, 0], [0, 4 * MB, 0, 0]];
        assert_eq!(
            fill_text(&fills, &BY_LIFE),
            "placed-buffer heaps by life, their fill (in brackets by class; a heap with pieces \
             of two classes counts in both): card frame 1 heaps of 64 MB, 3 MB taken, 61 MB \
             free, 1 under 25 % full, of them 0 empty [ray tracing 3 MB in 1 heaps with 61 MB \
             free, 1 under 25 % full]; card stays 1 heaps of 32 MB, 30 MB taken, 2 MB free, 0 \
             under 25 % full, of them 0 empty [buffers 30 MB in 1 heaps with 2 MB free, 0 under \
             25 % full]; card geometry 2 heaps of 32 MB, 36 MB taken, 28 MB free, 1 under 25 % \
             full, of them 0 empty [geometry 36 MB in 2 heaps with 28 MB free, 1 under 25 % \
             full]; card ray tracing no heap; upload 1 heaps of 128 MB, 10 MB taken, 118 MB \
             free, 1 under 25 % full, of them 0 empty [buffers 10 MB in 1 heaps with 118 MB \
             free, 1 under 25 % full]; read-back no heap; shared no heap"
        );
        // A heap's fill is counted by its set's size: 8 MiB is a quarter of
        // a heap of 32 MiB (not under a quarter), and under a quarter of one
        // of 128 MiB.
        assert_eq!(filled(&[[0, 8 * MB, 0, 0]], 32 * MB).0.sparse, 0);
        assert_eq!(filled(&[[0, 8 * MB, 0, 0]], HEAP).0.sparse, 1);
        assert_eq!(filled(&[[0, 8 * MB, 0, 0]], 32 * MB).0.free, 24 * MB);
    }

    /// The placing of [`take`] and [`put_back`] with no host: the same
    /// functions on the heaps' pieces ([`set_for`], [`fullest`], [`Room`],
    /// [`goes_past`], [`keep_for`], [`keep_least`], [`spares`]). A heap is
    /// "made" where none of the set has room, and "released" where the rule
    /// lets it go.
    struct Model {
        split: Split,
        /// What the card's kind keeps ([`keep_now`]).
        keep: Keep,
        /// The run's bound, where a set with no spare keeps its least
        /// ([`keep_least`]), as the layer does; `None`: the rule before it.
        least_of: Option<Keep>,
        heaps: [Vec<Option<Room>>; SETS],
        /// Heaps made, by set.
        made: [u64; SETS],
    }

    /// A piece taken of a [`Model`].
    #[derive(Clone, Copy)]
    struct Held {
        set: usize,
        heap: usize,
        at: u64,
        len: u64,
    }

    impl Model {
        fn new(split: Split, keep: Keep) -> Model {
            let heaps = std::array::from_fn(|_| Vec::new());
            Model { split, keep, least_of: None, heaps, made: [0; SETS] }
        }

        /// With the least a set with no spare keeps, of the run's bound
        /// `asked` ([`keep_least`]).
        fn with_least(mut self, asked: Keep) -> Model {
            self.least_of = Some(asked);
            self
        }

        /// Set number `set`'s empty heaps that go at `now` go ([`sweep`]).
        fn sweep(&mut self, set: usize, now: u64) {
            let (size, spares) = (self.split.sizes[set], spares(set, &self.split));
            let keep = keep_for(self.keep, size, self.split.shares(set));
            let keep = self.least_of.map_or(keep, |asked| keep_least(keep, asked, size, spares));
            let rooms = &mut self.heaps[set];
            let empty: Vec<(usize, u64)> = rooms
                .iter()
                .enumerate()
                .filter_map(|(i, r)| Some((i, r.as_ref()?.emptied?)))
                .collect();
            for number in goes_past(&empty, now, keep, spares) {
                rooms[number] = None;
            }
        }

        /// The look once a second ([`second`]), at `now`.
        fn look(&mut self, now: u64) {
            for set in 0..SETS {
                self.sweep(set, now);
            }
        }

        fn take(&mut self, life: Life, len: u64) -> Held {
            let set = set_for(Kind::Card, life, len, &self.split);
            let rooms = &mut self.heaps[set];
            let found =
                fullest(rooms.iter().enumerate().filter_map(|(i, r)| Some((i, r.as_ref()?))), len);
            let (heap, at) = match found {
                Some((i, at, n)) => {
                    rooms[i].as_mut().unwrap().cut(at, n, len, 0);
                    (i, at)
                }
                None => {
                    let room = Room::with_first(self.split.sizes[set], len, 0);
                    self.made[set] += 1;
                    match rooms.iter().position(Option::is_none) {
                        Some(i) => {
                            rooms[i] = Some(room);
                            (i, 0)
                        }
                        None => {
                            rooms.push(Some(room));
                            (rooms.len() - 1, 0)
                        }
                    }
                }
            };
            Held { set, heap, at, len }
        }

        fn give(&mut self, piece: Held, now: u64) {
            let rooms = &mut self.heaps[piece.set];
            let room = rooms[piece.heap].as_mut().unwrap();
            if !room.join(0, piece.at, piece.len) {
                return;
            }
            room.emptied = Some(now);
            self.sweep(piece.set, now);
        }

        /// The bytes of the heaps held.
        fn held(&self) -> u64 {
            self.heaps.iter().flatten().flatten().map(|room| room.size).sum()
        }
    }

    /// The replay's numbers: the same at every run.
    fn next(seed: &mut u64) -> u64 {
        *seed =
            seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        *seed >> 33
    }

    /// One of `pieces` goes: three times of four the one made last (what
    /// was loaded for the place the player leaves), else any of them. Its
    /// bytes; `None` where there is none.
    fn one_goes(m: &mut Model, pieces: &mut Vec<Held>, seed: &mut u64, now: u64) -> Option<u64> {
        if pieces.is_empty() {
            return None;
        }
        let piece = if !next(seed).is_multiple_of(4) {
            pieces.pop()?
        } else {
            let any = (next(seed) % pieces.len() as u64) as usize;
            pieces.remove(any)
        };
        m.give(piece, now);
        Some(piece.len)
    }

    /// A piece of ray tracing's that follows the models: a chunk of
    /// structure memory (64 KiB), a chunk of positions (1 MiB), a slab of
    /// prebuilt structures (4 MiB).
    fn structure_len(seed: &mut u64) -> u64 {
        match next(seed) % 100 {
            0..50 => 64 << 10,
            50..95 => MB,
            _ => 4 * MB,
        }
    }

    /// A session of four hours on a card over its target, as the minute
    /// lines of two long sessions show the need (not their pieces: no log
    /// has them): the frame's buffers each minute; what stays, made at the
    /// load, at each peak and a little now and then, and never given back;
    /// chunks of geometry (520 to 720 MiB, 830 MiB at two peaks of three
    /// minutes) and ray tracing's pieces (60 to 300 MiB, 400 MiB at the
    /// peaks), which walk with the need and turn over. The mean bytes of the
    /// heaps held after the load, and the heaps made by set. With `least`
    /// the sets with no spare keep their least ([`keep_least`]), as the
    /// layer does; without, the rule before it. The heaps are counted each
    /// minute after a look ([`second`]) past the time of kept heaps, where
    /// those the least kept for the time are gone.
    fn replay(split: Split, mut seed: u64, least: bool) -> (u64, [u64; SETS]) {
        const CHUNK: u64 = 4 * MB;
        let mut m = Model::new(split, keep_now(ASKED, true, true));
        if least {
            m = m.with_least(ASKED.keep);
        }
        let (mut geometry, mut structures): (Vec<Held>, Vec<Held>) = (Vec::new(), Vec::new());
        let mut structures_bytes = 0u64;
        let (mut geometry_mb, mut structures_mb) = (620u64, 180u64);
        let (mut sum, mut minutes) = (0u64, 0u64);
        for minute in 0..240u64 {
            let now = minute * 60_000;
            let peak = (40..43).contains(&minute) || (130..133).contains(&minute);
            // The frame's buffers: taken and given back, with a large one
            // each minute and a larger one each fifth.
            for k in 0..8 {
                let mut frame = vec![
                    m.take(Life::Frame, 6 * MB),
                    m.take(Life::Frame, 2 * MB),
                    m.take(Life::Frame, 64 << 10),
                ];
                if k == 0 {
                    frame.push(m.take(Life::Frame, 12 * MB));
                }
                if k == 1 && minute.is_multiple_of(5) {
                    frame.push(m.take(Life::Frame, 24 * MB));
                }
                for piece in frame {
                    m.give(piece, now);
                }
            }
            // What stays.
            let mut left = match minute {
                0..3 => 16 * MB,
                _ if peak => 4 * MB,
                _ if minute.is_multiple_of(4) => 64 << 10,
                _ => 0,
            };
            while left > 0 {
                let len = [64 << 10, 256 << 10, MB][(next(&mut seed) % 3) as usize].min(left);
                m.take(Life::Stays, len);
                left -= len;
            }
            geometry_mb = (geometry_mb + next(&mut seed) % 33 - 16).clamp(520, 720);
            structures_mb = (structures_mb + next(&mut seed) % 49 - 24).clamp(60, 300);
            // The chunks of geometry: three turn over, then to the need.
            let want = match minute {
                0..3 => (minute + 1) * 200,
                _ if peak => 830,
                _ => geometry_mb,
            };
            let want = (want * MB / CHUNK) as usize;
            for _ in 0..3 {
                if one_goes(&mut m, &mut geometry, &mut seed, now).is_some() {
                    geometry.push(m.take(Life::Geometry, CHUNK));
                }
            }
            while geometry.len() > want {
                if one_goes(&mut m, &mut geometry, &mut seed, now).is_none() {
                    break;
                }
            }
            while geometry.len() < want {
                geometry.push(m.take(Life::Geometry, CHUNK));
            }
            // Ray tracing's pieces: ten turn over, then to the need.
            let want = match minute {
                0..3 => (minute + 1) * 50,
                _ if peak => 400,
                _ => structures_mb,
            };
            let want = want * MB;
            for _ in 0..10 {
                if let Some(gone) = one_goes(&mut m, &mut structures, &mut seed, now) {
                    let len = structure_len(&mut seed);
                    structures.push(m.take(Life::Structures, len));
                    structures_bytes = structures_bytes - gone + len;
                }
            }
            while structures_bytes > want {
                let Some(gone) = one_goes(&mut m, &mut structures, &mut seed, now) else { break };
                structures_bytes -= gone;
            }
            while structures_bytes < want {
                let len = structure_len(&mut seed);
                structures.push(m.take(Life::Structures, len));
                structures_bytes += len;
            }
            // (Nothing goes at this look with the rule before the least:
            // there no heap is kept on a card over its target.)
            m.look(now + ASKED.keep.ms);
            if minute >= 10 {
                sum += m.held();
                minutes += 1;
            }
        }
        (sum / minutes, m.made)
    }

    #[test]
    fn a_replay_of_a_long_session_holds_less_in_the_pools_by_life() {
        // The replay's numbers by seed, as the notes on the split give them
        // (the rule before the least a set with no spare keeps): the MiB
        // held in the mean in one pool and by life, and the heaps made in
        // one pool and by life.
        const SAID: [[u64; 4]; 3] =
            [[1352, 1015, 11, 70], [1353, 1108, 11, 58], [1357, 1158, 11, 75]];
        for seed in 1..=3u64 {
            let (one, one_made) = replay(Split::OFF, seed, false);
            let (by_life, by_life_made) = replay(BY_LIFE, seed, false);
            // With no split every set has its spare: the least changes
            // nothing there.
            assert_eq!(replay(Split::OFF, seed, true), (one, one_made), "seed {seed}");
            assert_eq!(
                [one >> 20, by_life >> 20, one_made.iter().sum(), by_life_made.iter().sum()],
                SAID[seed as usize - 1],
                "seed {seed}"
            );
            // One pool of heaps of 128 MiB keeps the heaps of its peaks: a
            // piece that stays lies in each. The pools by life give heaps
            // back between the peaks: at least a heap of 128 MiB less in the
            // mean (199 to 337 MiB less with these three seeds).
            assert!(
                by_life + HEAP < one,
                "seed {seed}: {} MiB held by life, {} MiB in one pool",
                by_life >> 20,
                one >> 20
            );
            // The price is heaps made: more of them, and smaller. Not more
            // than eight times as many in the four hours (58 to 75 against
            // 11 with these three seeds).
            let (all_one, all_by_life): (u64, u64) =
                (one_made.iter().sum(), by_life_made.iter().sum());
            assert!(all_by_life > all_one);
            assert!(
                all_by_life <= 8 * all_one,
                "seed {seed}: {all_by_life} heaps made by life, {all_one} in one pool"
            );
            // The frame's buffers make one heap in the session: it stays as
            // their spare, and no work of a frame makes a heap after it.
            assert_eq!(by_life_made[Kind::Card as usize], 1);
            // With the least a set with no spare keeps (what the layer does
            // now): a heap that empties stays for its time, so a chunk that
            // goes and comes at a heap's boundary makes no heap. The frame's
            // buffers and what stays are placed as before (their sets are
            // not changed); the two others make no more heaps than before,
            // and the heaps held are still fewer than the one pool's.
            let (least, least_made) = replay(BY_LIFE, seed, true);
            let all_least: u64 = least_made.iter().sum();
            // (Read with `--nocapture`: the figures of the rule in use.)
            println!(
                "replay, seed {seed}: by life with the least kept {} MiB held in the mean, \
                 {all_least} heaps made (geometry {}, ray tracing {}); with none kept {} MiB, \
                 {all_by_life} heaps made (geometry {}, ray tracing {}); one pool {} MiB, \
                 {all_one} heaps made",
                least >> 20,
                least_made[SET_GEOMETRY],
                least_made[SET_STRUCTURES],
                by_life >> 20,
                by_life_made[SET_GEOMETRY],
                by_life_made[SET_STRUCTURES],
                one >> 20
            );
            assert_eq!(least_made[Kind::Card as usize], by_life_made[Kind::Card as usize]);
            assert_eq!(least_made[SET_STAYS], by_life_made[SET_STAYS]);
            assert!(
                all_least <= all_by_life,
                "seed {seed}: {all_least} heaps made with the least kept, {all_by_life} with none"
            );
            assert!(
                least < one,
                "seed {seed}: {} MiB held by life with the least kept, {} MiB in one pool",
                least >> 20,
                one >> 20
            );
        }
    }

    #[test]
    fn a_chunk_that_goes_and_comes_at_a_heaps_boundary_makes_no_heap() {
        const CHUNK: u64 = 4 * MB;
        // A card over its target: the bound of kept heaps is none.
        let full = keep_now(ASKED, true, true);
        assert_eq!(full, NONE);
        // The need of chunks of geometry stands at a heap's boundary: `fill`
        // chunks fill a heap, one more lies alone in the next. It goes and
        // comes ten times, a second apart, and then goes. The heaps made,
        // the bytes held before it went the last time, and the model.
        let swing = |mut m: Model, fill: usize| {
            let set = set_for(Kind::Card, Life::Geometry, CHUNK, &m.split);
            for _ in 0..fill {
                m.take(Life::Geometry, CHUNK);
            }
            let mut last = m.take(Life::Geometry, CHUNK);
            assert_eq!(m.made[set], 2);
            for second in 1..=10u64 {
                m.give(last, second * 1_000);
                last = m.take(Life::Geometry, CHUNK);
            }
            let held = m.held();
            m.give(last, 11_000);
            (m.made[set], held, m)
        };
        // The rule before: the heap went with its one chunk, and the next
        // chunk made a heap: one making for each time.
        let (made, held, m) = swing(Model::new(BY_LIFE, full), 8);
        assert_eq!((made, held), (12, 64 * MB));
        assert_eq!(m.held(), 32 * MB);
        // With the least: the heap stays for its time and is taken again.
        let (made, held, mut m) = swing(Model::new(BY_LIFE, full).with_least(ASKED.keep), 8);
        assert_eq!((made, held), (2, 64 * MB));
        // Its time is from when it emptied last: it is there for 20 s after
        // the last chunk went, and gone at the look after them.
        assert_eq!(m.held(), 64 * MB);
        m.look(11_000 + 19_999);
        assert_eq!(m.held(), 64 * MB);
        m.look(11_000 + 20_000);
        assert_eq!(m.held(), 32 * MB);
        // Where the run keeps no heap at all, the least is none: the rule
        // before.
        let (made, held, m) = swing(Model::new(BY_LIFE, full).with_least(NONE), 8);
        assert_eq!((made, held, m.held()), (12, 64 * MB, 32 * MB));
        // With no split the one pool has its spare, which has no time: the
        // heap stays either way, and the least changes nothing.
        for least in [false, true] {
            let m = Model::new(Split::OFF, full);
            let m = if least { m.with_least(ASKED.keep) } else { m };
            let (made, held, mut m) = swing(m, 32);
            assert_eq!((made, held, m.held()), (2, 2 * HEAP, 2 * HEAP));
            m.look(9_000_000);
            assert_eq!(m.held(), 2 * HEAP);
        }
    }

    #[test]
    fn the_split_costs_at_most_what_the_one_pool_cost_at_its_worst() {
        // The most a pool wastes while it is packed as well as it can be:
        // one heap that is being filled (under its size), and its spare.
        // One pool: under 128 MiB and a spare of 128 MiB.
        let one: u64 = HEAP + HEAP * spares(Kind::Card as usize, &Split::OFF) as u64;
        // By life: under 64 + 3 x 32 MiB in the heaps being filled, and the
        // frame's spare of 64 MiB.
        let cards = [Kind::Card as usize, SET_STAYS, SET_GEOMETRY, SET_STRUCTURES];
        let by_life: u64 =
            cards.iter().map(|&set| BY_LIFE.sizes[set] * (1 + spares(set, &BY_LIFE) as u64)).sum();
        assert_eq!(one, 256 * MB);
        assert_eq!(by_life, 224 * MB);
        assert!(by_life <= one);
        // But for the time of a kept heap: on a card over its target each
        // of the three pools with no spare may hold one empty heap for 20 s
        // from when it emptied ([`keep_least`]), 3 x 32 MiB, where the one
        // pool kept none past its spare. For that time the pools by life
        // may hold 64 MiB more than the one pool's worst.
        let least: u64 = cards
            .iter()
            .map(|&set| {
                let (size, spares) = (BY_LIFE.sizes[set], spares(set, &BY_LIFE));
                keep_least(NONE, ASKED.keep, size, spares).heaps as u64 * size
            })
            .sum();
        assert_eq!(least, 96 * MB);
        assert_eq!(by_life + least, one + 64 * MB);
        // A split with heaps of 128 MiB would cost more than twice the one
        // pool's: the reason the sizes are small.
        let large = Split::of_mb([128, 128, 128, 128]);
        let cost: u64 =
            cards.iter().map(|&set| large.sizes[set] * (1 + spares(set, &large) as u64)).sum();
        assert_eq!(cost, 640 * MB);
    }
}
