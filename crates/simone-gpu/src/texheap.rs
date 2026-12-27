//! Host textures for the textures the title places, cut from heaps that
//! stay.
//!
//! A committed texture is an allocation of the graphics kernel's on
//! Microsoft's runtime, and the title places textures by the thousand a
//! second while it streams: a capture of a drive had 171,774 of them in
//! 150 s at 0.31 ms each on the title's render thread, 72% of the time of
//! its long frames. A texture placed in a heap that
//! is there already asks the kernel for nothing.
//!
//! The heaps and their pieces are D3D12 Memory Allocator's (`d3d12ma/`,
//! built by `build.rs`), behind the functions here: heaps of [`block`]
//! bytes in two pools of the layer's, by what they may hold
//! (`d3d12ma/shim.cpp` has why the pools are the layer's and their heaps of
//! one size), and a piece taken back when the host destroys the texture
//! placed in it (the piece is the texture's private data).
//!
//! Whether a heap may be made for a texture is the budget's word
//! (`crate::cardmem::may_grow`): while the card's use with one more heap is
//! at or under the target, it may; from there a texture takes free space of
//! the heaps there are, which `crate::mips` holds free by dropping kept
//! textures. A texture that finds no room there has a heap made all the
//! same, counted: it is one the title shows. A texture larger than a heap
//! has a heap of its own, counted.
//!
//! A texture that takes 128 KiB or less at the default 64 KiB is placed
//! on 4 KiB instead where the host allows it and it then takes less
//! (`d3d12ma/shim.cpp` `on_4k`): the title streams tens of thousands of
//! textures smaller than 64 KiB, and at the default each takes that. They
//! have heaps of their own, so that their coming and going leaves the
//! larger textures' heaps whole spaces.
//! Counted with the budget's line (`crate::cardmem`).
//!
//! **The heaps' account.** A heap goes back to the system only when it is
//! empty, so what the card gets back from a texture let go depends on what
//! else lies in its heap. The registry's textures are counted heap by heap
//! here ([`took`], [`gave`]; the kept ones of `crate::mips` among them,
//! [`kept`], [`unkept`]): a line once a minute says how full the heaps are
//! and what lies in the sparse ones, and a second what the mover did and
//! what each pool has free ([`minute_lines`]), and `crate::mips`
//! drops kept textures by heap from it ([`heaps_of_kept`]). The account is
//! the layer's own count beside the allocator's (which names no heap): a
//! texture leaves it when its last holder lets it go, a few frames before
//! its piece goes back to the allocator.
//!
//! A heap that holds little can be emptied by moving what it holds into the
//! free space of the others: which heaps, by the account, is
//! [`heaps_to_clear`]'s word; the move itself is `crate::mips`' (a texture
//! made for it is placed in a heap there is or not at all,
//! [`only_in_heaps`]).
//!
//! **Heaps that go and come.** With the card past its target and a pool
//! made full (a long run with the mover had its plain pool 96 % taken), each
//! texture that found no room had a heap made, and that heap went back as
//! soon as it held only kept textures: 85 heaps made in 5 minutes, the
//! longest call 37 ms on the thread that placed the texture. The allocator
//! frees an empty heap at once there (it keeps one only under the system's
//! budget) and has no word to keep one, so two rules of the layer's hold the
//! making of heaps to what the pool grows by (both with the mover on only:
//! `SIMONE_HEAP_MOVE=0` has neither):
//! - **Room.** A heap is cleared by the mover ([`heaps_to_clear`]) only
//!   while the other heaps of its pool keep a heap's size free after its
//!   textures have moved into them. A heap of kept textures is emptied by a
//!   drop ([`heaps_to_drop`]) only while the other heaps of its pool have at
//!   least the free space it has itself: that space is all the pool loses
//!   with it (its kept textures need no new place), so a heap nearly full of
//!   kept textures goes back also from a full pool, and a heap that is
//!   mostly room stays while it is the pool's room. The cost is at most one
//!   heap's size of free space in each pool that could have gone back.
//! - **Time.** A heap made past the target for a texture that found no room
//!   is held ([`hold_goes_on`]): neither cleared nor emptied by a drop, and
//!   kept on the card by a reference of the layer's own to one texture in
//!   it (the smallest placed there, changed for a later one in time so that
//!   no dead texture is held long), so the next textures that find no room
//!   are placed in it. The hold ends when no texture was placed in the heap
//!   (one the mover moves into it does not count, [`hold_renewed`])
//!   for [`HOLD_QUIET`] (it is not needed), or for [`HOLD_TIGHT`] while the
//!   other heaps of the pool have less than a heap's size free (letting it
//!   go would make the next texture make one). One heap is held in a pool,
//!   the last made; looked at once a second ([`second`]). The cost is one
//!   heap in each pool past its own time, for a minute at most after its
//!   last use.
//!
//! The layer lets a texture go only once the submissions that name
//! it have finished, so a piece is not taken again while the card may use
//! it. A piece holds what the texture before it held: the levels a
//! placement shows are uploaded before they are read
//! (`crate::texevents`).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::core::{HRESULT, Interface};

unsafe extern "C" {
    fn simone_d3d12ma_create(device: *mut c_void, adapter: *mut c_void, block: u64, heaps: *mut *mut c_void) -> HRESULT;
    fn simone_d3d12ma_texture(
        heaps: *mut c_void,
        device: *mut c_void,
        desc: *const D3D12_RESOURCE_DESC,
        state: i32,
        grow: i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
        how: *mut u32,
        saved: *mut u64,
    ) -> HRESULT;
    fn simone_d3d12ma_bytes(heaps: *mut c_void, all: *mut u64, taken: *mut u64);
    fn simone_d3d12ma_blocks(heaps: *mut c_void, count: *mut u64, bytes: *mut u64);
    fn simone_d3d12ma_where(texture: *mut c_void, heap: *mut u64, pool: *mut u32) -> i32;
    fn simone_d3d12ma_pool(
        heaps: *mut c_void,
        pool: u32,
        count: *mut u64,
        bytes: *mut u64,
        taken: *mut u64,
    );
}

/// The size of a heap of the pools' where the run names none: textures of
/// up to this are cut from such heaps (the allocator's own default size for
/// its heaps).
const BLOCK_DEFAULT: u64 = 64 << 20;

/// `SIMONE_TEXTURE_HEAP_MB=<n>`: the size of a heap of the pools', in MiB,
/// 8 to 256; not set (or not such a number), [`BLOCK_DEFAULT`]. A texture
/// larger than a heap has a heap of its own, so a small size makes more of
/// those.
fn block_asked(value: Option<&str>) -> u64 {
    match value.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(mb) if (8..=256).contains(&mb) => mb << 20,
        _ => BLOCK_DEFAULT,
    }
}

/// The size of a heap of the pools' ([`block_asked`]), read once.
pub(crate) fn block() -> u64 {
    static BLOCK: OnceLock<u64> = OnceLock::new();
    *BLOCK.get_or_init(|| block_asked(std::env::var("SIMONE_TEXTURE_HEAP_MB").ok().as_deref()))
}

thread_local! {
    /// This thread places textures only in the heaps there are
    /// ([`only_in_heaps`]).
    static ONLY_IN_HEAPS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f` with every texture this thread places in it ([`texture`]) placed
/// in a heap there is, or not made: no heap is made for one, and one that
/// finds no room is no error. For a texture that takes the place of another
/// to empty a heap (`crate::mips`).
pub(crate) fn only_in_heaps<R>(f: impl FnOnce() -> R) -> R {
    ONLY_IN_HEAPS.with(|only| only.set(true));
    let result = f();
    ONLY_IN_HEAPS.with(|only| only.set(false));
    result
}

/// The allocator and its pools (the shim's `Heaps`), kept for the run.
struct Allocator(*mut c_void);
// SAFETY: D3D12 Memory Allocator's allocator is made for use from any
// thread (its own locks).
unsafe impl Send for Allocator {}
// SAFETY: as above.
unsafe impl Sync for Allocator {}

static ALLOCATOR: OnceLock<Option<Allocator>> = OnceLock::new();

fn allocator(host: &crate::host::Host) -> Option<&'static Allocator> {
    ALLOCATOR
        .get_or_init(|| {
            // SAFETY: plain queries and object creation; the allocator
            // holds the device and the adapter it is given.
            let made = unsafe {
                (|| -> windows::core::Result<Allocator> {
                    let adapter: IDXGIAdapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
                        .EnumAdapterByLuid(host.device.GetAdapterLuid())?;
                    let mut allocator = std::ptr::null_mut();
                    simone_d3d12ma_create(host.device.as_raw(), adapter.as_raw(), block(), &mut allocator).ok()?;
                    Ok(Allocator(allocator))
                })()
            };
            match made {
                Ok(allocator) => {
                    tracing::info!(
                        "placed textures: host textures cut from D3D12 Memory Allocator's heaps of {} MB in the \
                         layer's pools, a heap made while the card's budget allows",
                        block() >> 20
                    );
                    Some(allocator)
                }
                Err(e) => {
                    tracing::error!(error = %e, "placed textures: no allocator for their host textures: none is made");
                    None
                }
            }
        })
        .as_ref()
}

/// A host texture of `desc` (the host's layout) in `state`, placed in a
/// piece of a heap of the allocator's (module comment: whether one may be
/// made for it). `None`, said once, if the allocator or the host refuses
/// it.
#[track_caller]
pub(crate) fn texture(
    host: &crate::host::Host,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let allocator = allocator(host)?;
    let mut texture = std::ptr::null_mut();
    let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
    let only = ONLY_IN_HEAPS.with(std::cell::Cell::get);
    // The shim's `grow`: 1 a heap may be made, 0 only where none has room, 2 never.
    let grow: i32 = if only {
        2
    } else {
        crate::cardmem::may_grow(block()).into()
    };
    let (heaps_before, began) = (
        self::bytes().map_or(0, |[heaps, _]| heaps),
        std::time::Instant::now(),
    );
    // SAFETY: the allocator and the device are live; `desc` is a whole
    // description the caller holds; the out pointers are ours.
    let made = unsafe {
        simone_d3d12ma_texture(
            allocator.0,
            host.device.as_raw(),
            desc,
            state.0,
            grow,
            &mut texture,
            &mut bytes,
            &mut how,
            &mut saved,
        )
    };
    // The call's time, apart for a call in which the heaps grew (a heap was
    // made in it, by this thread or beside it): what a heap costs the thread
    // that places a texture.
    let took = began.elapsed().as_nanos() as u64;
    if self::bytes().is_some_and(|[heaps, _]| heaps > heaps_before) {
        MINUTE.add(M_HEAPS_MADE, 1);
        MINUTE.add(M_HEAPS_MADE_NS, took);
        MINUTE.most(M_HEAP_MADE_MOST_NS, took);
    } else {
        MINUTE.add(M_PLACED, 1);
        MINUTE.add(M_PLACED_NS, took);
        MINUTE.most(M_PLACED_MOST_NS, took);
    }
    if only && (made.is_err() || texture.is_null()) {
        return None;
    }
    if made.is_err() || texture.is_null() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                error = %windows::core::Error::from(made),
                bytes,
                "placed textures: a host texture could not be placed in a heap: none is made (said once)"
            );
        });
        return None;
    }
    match how & 3 {
        1 => crate::cardmem::add(crate::cardmem::PAST_TARGET, 1),
        2 => crate::cardmem::add(crate::cardmem::OWN_HEAP, 1),
        _ => {}
    }
    crate::cardmem::add(crate::cardmem::PLACED, 1);
    if how & 4 != 0 {
        crate::cardmem::add(crate::cardmem::PLACED_SMALL, 1);
        crate::cardmem::add(crate::cardmem::PLACED_SMALL_SAVED, saved);
    }
    crate::made::at("texture placed in a heap", bytes);
    // SAFETY: a reference the call gave us.
    let texture = unsafe { ID3D12Resource::from_raw(texture) };
    // A heap made past the target for want of room is held (module comment,
    // "Heaps that go and come").
    if how & 3 == 1 && crate::mips::heap_moves() {
        hold_begin(&texture, bytes);
    }
    Some(texture)
}

/// The bytes of the heaps on the card and, of them, those in pieces taken
/// (the allocator's own counts); `None` before the first texture. A piece
/// given back is free space of its heap, for the next texture: the heap
/// itself goes back to the system only when it is empty, so letting
/// textures go lowers the second figure and, as a rule, not the card's
/// memory in use.
pub(crate) fn bytes() -> Option<[u64; 2]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut heaps, mut taken) = (0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe { simone_d3d12ma_bytes(allocator.0, &mut heaps, &mut taken) };
    Some([heaps, taken])
}

/// The pools' heaps, their count and bytes, and the bytes of all the
/// allocator's heaps (the rest are heaps of one texture); `None` before
/// the first texture. A pass over the heaps: for a line, not a frame.
pub(crate) fn blocks() -> Option<[u64; 3]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut count, mut pooled, mut all, mut taken) = (0u64, 0u64, 0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe {
        simone_d3d12ma_blocks(allocator.0, &mut count, &mut pooled);
        simone_d3d12ma_bytes(allocator.0, &mut all, &mut taken);
    }
    Some([count, pooled, all])
}

// ---------------------------------------------------------------------------
// The heaps' account (module comment).

/// The pools of the heaps, as `d3d12ma/shim.cpp` numbers them, by their
/// names in the line.
const POOLS: [&str; 3] = ["plain", "targets", "small"];

/// Where a texture's piece lies: its heap (the heap's address, which names
/// it while any piece of it is taken) and the heap's pool ([`POOLS`]; 3: a
/// heap of this one texture).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) heap: u64,
    pool: u32,
}

/// Where `texture` lies; `None` for one that is not [`texture`]'s.
fn place_of(texture: &ID3D12Resource) -> Option<Place> {
    let (mut heap, mut pool) = (0u64, 0u32);
    // SAFETY: a live resource; the out pointers are ours.
    (unsafe { simone_d3d12ma_where(texture.as_raw(), &mut heap, &mut pool) } != 0)
        .then_some(Place { heap, pool })
}

/// Whose a texture of the registry is, for the heaps' account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Of {
    /// A view the title placed in its memory (`crate::texevents`).
    Placed,
    /// A mip handle (`crate::mips`): shown by handles, or kept.
    Handle,
    /// A loaded handle (`crate::mips`).
    Loaded,
}

/// What the registry's textures take of one heap of a pool's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Block {
    /// The heap's pool ([`POOLS`]).
    pub(crate) pool: u32,
    /// The textures in it and their bytes.
    pub(crate) count: u32,
    pub(crate) taken: u64,
    /// Of the bytes, those of mip handles' textures ([`Of::Handle`]) and
    /// those of loaded handles' ([`Of::Loaded`]).
    pub(crate) handles: u64,
    pub(crate) loaded: u64,
    /// Of the mip handles' bytes, those of kept textures (nothing shows
    /// them).
    pub(crate) kept: u64,
}

impl Block {
    /// The bytes of textures that are not kept: what a drop of the kept
    /// ones leaves in the heap.
    pub(crate) fn shown(&self) -> u64 {
        self.taken.saturating_sub(self.kept)
    }
}

/// The heaps that hold a texture, by name. A leaf lock: nothing is called
/// under it.
static BLOCKS: Mutex<BTreeMap<u64, Block>> = Mutex::new(BTreeMap::new());

fn blocks_lock() -> std::sync::MutexGuard<'static, BTreeMap<u64, Block>> {
    BLOCKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The registry made `texture` of `bytes`, `of` a kind: counted in its
/// heap. Where it lies, for [`gave`], [`kept`] and [`unkept`]; `None`: in a
/// heap of its own, or not one of [`texture`]'s, which the account leaves
/// out.
pub(crate) fn took(texture: &ID3D12Resource, bytes: u64, of: Of) -> Option<Place> {
    let place = place_of(texture).filter(|p| (p.pool as usize) < POOLS.len())?;
    took_at(place, bytes, of);
    // (An atomic first: few textures are placed in a heap that is held.)
    let held = HELD[place.pool as usize].load(Relaxed);
    if hold_renewed(held, place.heap, ONLY_IN_HEAPS.with(std::cell::Cell::get)) {
        hold_placed(texture, place, bytes);
    }
    Some(place)
}

/// [`took`], of a texture at `place`.
fn took_at(place: Place, bytes: u64, of: Of) {
    let mut blocks = blocks_lock();
    let b = blocks.entry(place.heap).or_insert(Block {
        pool: place.pool,
        ..Block::default()
    });
    b.count += 1;
    b.taken += bytes;
    match of {
        Of::Placed => {}
        Of::Handle => b.handles += bytes,
        Of::Loaded => b.loaded += bytes,
    }
}

/// The texture [`took`] counted at `place` is let go by its last holder.
pub(crate) fn gave(place: Place, bytes: u64, of: Of) {
    let mut blocks = blocks_lock();
    let Some(b) = blocks.get_mut(&place.heap) else {
        return;
    };
    b.count = b.count.saturating_sub(1);
    b.taken = b.taken.saturating_sub(bytes);
    match of {
        Of::Placed => {}
        Of::Handle => b.handles = b.handles.saturating_sub(bytes),
        Of::Loaded => b.loaded = b.loaded.saturating_sub(bytes),
    }
    if b.count == 0 {
        blocks.remove(&place.heap);
    }
}

/// A texture of `bytes` at `place` is kept from now on (`crate::mips`).
pub(crate) fn kept(place: Place, bytes: u64) {
    if let Some(b) = blocks_lock().get_mut(&place.heap) {
        b.kept += bytes;
    }
}

/// A kept texture of `bytes` at `place` is kept no more: shown again, or
/// dropped.
pub(crate) fn unkept(place: Place, bytes: u64) {
    if let Some(b) = blocks_lock().get_mut(&place.heap) {
        b.kept = b.kept.saturating_sub(bytes);
    }
}

/// The heaps a drop of their kept textures empties, as (heap, kept bytes),
/// those with the least kept bytes first: the heaps that hold kept textures
/// and nothing else. A pass over the heaps (tens), under their lock.
pub(crate) fn heaps_of_kept() -> Vec<(u64, u64)> {
    only_kept(blocks_lock().iter().map(|(&heap, b)| (heap, *b)))
}

/// The account as it stands: every heap that holds a texture, by name.
pub(crate) fn heaps() -> Vec<(u64, Block)> {
    blocks_lock().iter().map(|(&heap, b)| (heap, *b)).collect()
}

/// The free space of each pool by the account `heaps` (heaps of `block`
/// bytes): what the heaps that hold a texture have not taken.
fn room_of(heaps: &[(u64, Block)], block: u64) -> [u64; POOLS.len()] {
    let mut room = [0u64; POOLS.len()];
    for (_, b) in heaps {
        if let Some(r) = room.get_mut(b.pool as usize) {
            *r += block.saturating_sub(b.taken);
        }
    }
    room
}

/// The heaps to empty by moving their shown textures into the free space of
/// the others, `count` at most, from the account `heaps` (heaps of `block`
/// bytes): heaps that hold handles' textures and nothing else (a placed
/// view's texture is not moved) and of them at least one that is shown (a
/// heap of kept textures alone is emptied by a drop: [`heaps_to_drop`]),
/// those with the least shown bytes first; none of `held` (module comment,
/// "Heaps that go and come"). Not `loaded` (the run moves no loaded
/// handle's texture): heaps that hold mip handles' textures and nothing
/// else. A heap is taken only while what is to move,
/// with its own, is at most half the free space of the other heaps of its
/// pool that are not taken (a texture moves inside its pool, and free space
/// is holes that not every texture fits), and while those heaps keep a
/// heap's size free once it has moved (the rule of the room).
pub(crate) fn heaps_to_clear(
    heaps: &[(u64, Block)],
    block: u64,
    count: usize,
    held: &[u64],
    loaded: bool,
) -> Vec<u64> {
    let mut room = room_of(heaps, block);
    let mut order: Vec<&(u64, Block)> = heaps
        .iter()
        .filter(|(heap, b)| {
            let movable = b.handles + if loaded { b.loaded } else { 0 };
            (b.pool as usize) < POOLS.len()
                && b.taken == movable
                && b.shown() > 0
                && !held.contains(heap)
        })
        .collect();
    order.sort_by_key(|(heap, b)| (b.shown(), *heap));
    let mut moving = [0u64; POOLS.len()];
    let mut taken = Vec::new();
    for (heap, b) in order {
        if taken.len() >= count {
            break;
        }
        let pool = b.pool as usize;
        let left = room[pool].saturating_sub(block.saturating_sub(b.taken));
        let moved = moving[pool] + b.shown();
        if moved.saturating_mul(2) <= left && moved.saturating_add(block) <= left {
            room[pool] = left;
            moving[pool] = moved;
            taken.push(*heap);
        }
    }
    taken
}

/// The heaps a drop of their kept textures is to empty, as (heap, kept
/// bytes), those with the least kept bytes first, from the account `heaps`
/// (heaps of `block` bytes): the heaps that hold kept textures and nothing
/// else ([`heaps_of_kept`]), none of `held`, and each only while the other
/// heaps of its pool that stay have at least the free space it has itself
/// (module comment, "Heaps that go and come"). What the pool loses with the
/// heap is its free space: the kept textures in it are dropped and need no
/// new place, so they are not room the others must have. A heap nearly full
/// of kept textures so goes back also where the pool is full (60 of 64 MiB
/// kept: the others need 4 MiB free), and one that is mostly free space
/// stays while the others have less than it: it is the pool's room, the
/// next texture that finds none would have a heap made, and the kept
/// textures in it stay.
pub(crate) fn heaps_to_drop(heaps: &[(u64, Block)], block: u64, held: &[u64]) -> Vec<(u64, u64)> {
    let mut room = room_of(heaps, block);
    let mut order: Vec<&(u64, Block)> = heaps
        .iter()
        .filter(|(heap, b)| {
            (b.pool as usize) < POOLS.len()
                && b.kept > 0
                && b.shown() == 0
                && !held.contains(heap)
        })
        .collect();
    order.sort_by_key(|(heap, b)| (b.kept, *heap));
    let mut taken = Vec::new();
    for (heap, b) in order {
        let pool = b.pool as usize;
        let own = block.saturating_sub(b.taken);
        let left = room[pool].saturating_sub(own);
        if left >= own {
            room[pool] = left;
            taken.push((*heap, b.kept));
        }
    }
    taken
}

// ---------------------------------------------------------------------------
// Held heaps (module comment, "Heaps that go and come").

/// A heap made past the target stays held while a texture was placed in it
/// within this.
const HOLD_QUIET: Duration = Duration::from_secs(20);
/// And within this while the other heaps of its pool have less than a
/// heap's size free.
const HOLD_TIGHT: Duration = Duration::from_secs(60);

/// A heap made past the target for a texture that found no room, held.
struct Hold {
    heap: u64,
    /// A texture in it, by a reference of our own: the heap stays on the
    /// card while this does, whatever becomes of the texture's holders.
    /// Nothing reads it through this reference.
    pin: ID3D12Resource,
    /// The pin's bytes, and since when it is the pin.
    bytes: u64,
    pinned: Instant,
    /// When a texture was last placed in the heap.
    placed: Instant,
}

/// The heap held in each pool. A leaf lock: nothing is called under it but a
/// reference taken.
static HOLDS: Mutex<[Option<Hold>; POOLS.len()]> = Mutex::new([const { None }; POOLS.len()]);

/// The names of the heaps [`HOLDS`] has (0: none), for a look with no lock.
static HELD: [AtomicU64; POOLS.len()] = [const { AtomicU64::new(0) }; POOLS.len()];

fn holds_lock() -> std::sync::MutexGuard<'static, [Option<Hold>; POOLS.len()]> {
    HOLDS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The heaps held now, by name (0 where a pool has none): not for the mover
/// to clear nor for a drop of kept textures to empty.
pub(crate) fn held() -> [u64; POOLS.len()] {
    std::array::from_fn(|pool| HELD[pool].load(Relaxed))
}

/// Whether a heap made past the target stays held, with `quiet` since a
/// texture was last placed in it and `others_free` bytes free in the other
/// heaps of its pool (heaps of `block` bytes). The allocator fills the
/// heaps with the least free space first, so a texture placed in the held
/// heap is one that found no room in the others: each is a sign that the
/// pool needs the heap.
fn hold_goes_on(quiet: Duration, others_free: u64, block: u64) -> bool {
    quiet < HOLD_QUIET || (others_free < block && quiet < HOLD_TIGHT)
}

/// Whether a texture placed in `heap` starts the time of its pool's hold
/// again, with `held` the heap held there (0: none): one placed in the held
/// heap, but not one the mover placed there (`by_mover`: made under
/// [`only_in_heaps`]). The mover's texture found room in the held heap as in
/// any other, which is no sign that the pool needs the heap, and the mover's
/// own work would keep the hold alive past [`HOLD_TIGHT`].
fn hold_renewed(held: u64, heap: u64, by_mover: bool) -> bool {
    held == heap && !by_mover
}

/// `texture` of `bytes` had a heap made for it past the target: that heap
/// is the one held in its pool from now on (one held before it is let go:
/// it had no room for this texture).
fn hold_begin(texture: &ID3D12Resource, bytes: u64) {
    let Some(place) = place_of(texture).filter(|p| (p.pool as usize) < POOLS.len()) else {
        return;
    };
    let pool = place.pool as usize;
    let now = Instant::now();
    let before = {
        let mut holds = holds_lock();
        // (Placed in the heap held after all: [`took`] notes it.)
        if holds[pool].as_ref().is_some_and(|h| h.heap == place.heap) {
            return;
        }
        HELD[pool].store(place.heap, Relaxed);
        holds[pool].replace(Hold {
            heap: place.heap,
            pin: texture.clone(),
            bytes,
            pinned: now,
            placed: now,
        })
    };
    MOVES.add(V_HELD, 1);
    if let Some(before) = before {
        MOVES.add(V_HOLDS_ENDED, 1);
        // (As any texture let go: a running submission may still read it.)
        crate::host::retire(before.pin);
    }
}

/// `texture` of `bytes` was placed at `place`, in a heap that is held: the
/// hold's time starts again, and the texture is the pin if it is smaller
/// than the one before, or if that one has been it for [`HOLD_QUIET`] (it
/// may have no other holder by now, and then its bytes are no texture's).
fn hold_placed(texture: &ID3D12Resource, place: Place, bytes: u64) {
    let now = Instant::now();
    let before = {
        let mut holds = holds_lock();
        let Some(h) = holds[place.pool as usize]
            .as_mut()
            .filter(|h| h.heap == place.heap)
        else {
            return;
        };
        h.placed = now;
        if bytes >= h.bytes && now.duration_since(h.pinned) < HOLD_QUIET {
            return;
        }
        (h.bytes, h.pinned) = (bytes, now);
        std::mem::replace(&mut h.pin, texture.clone())
    };
    crate::host::retire(before);
}

/// Once a second (`crate::cardmem::second`): a hold that is over ends
/// ([`hold_goes_on`]), and its heap is any heap again. Nothing to do, and no
/// lock taken, while no heap is held. With one held, a pass over its pool's
/// heaps in the allocator (a count) and a look at the account.
pub(crate) fn second() {
    if HELD.iter().all(|h| h.load(Relaxed) == 0) {
        return;
    }
    let Some(allocator) = ALLOCATOR.get().and_then(Option::as_ref) else {
        return;
    };
    let (now, block) = (Instant::now(), block());
    for (pool, name) in HELD.iter().enumerate() {
        let heap = name.load(Relaxed);
        if heap == 0 {
            continue;
        }
        let (mut count, mut bytes, mut taken) = (0u64, 0u64, 0u64);
        // SAFETY: the allocator is live for the run; the out pointers are ours.
        unsafe {
            simone_d3d12ma_pool(allocator.0, pool as u32, &mut count, &mut bytes, &mut taken)
        };
        // The pool's free space without the held heap's own (by the account:
        // a pin with no other holder is not in it, so this is a little under
        // the truth then, and the hold a little longer).
        let own = block.saturating_sub(blocks_lock().get(&heap).map_or(0, |b| b.taken));
        let others_free = bytes.saturating_sub(taken).saturating_sub(own);
        let ended = {
            let mut holds = holds_lock();
            let over = holds[pool].as_ref().is_some_and(|h| {
                h.heap == heap && !hold_goes_on(now.duration_since(h.placed), others_free, block)
            });
            if over {
                name.store(0, Relaxed);
                holds[pool].take()
            } else {
                None
            }
        };
        if let Some(hold) = ended {
            MOVES.add(V_HOLDS_ENDED, 1);
            crate::host::retire(hold.pin);
        }
    }
}

/// [`heaps_of_kept`] of `blocks`.
fn only_kept(blocks: impl Iterator<Item = (u64, Block)>) -> Vec<(u64, u64)> {
    let mut heaps: Vec<(u64, u64)> = blocks
        .filter(|(_, b)| b.kept > 0 && b.shown() == 0)
        .map(|(heap, b)| (heap, b.kept))
        .collect();
    heaps.sort_by_key(|&(heap, kept)| (kept, heap));
    heaps
}

// The minute's sums: textures placed with no heap made, their time and the
// longest; the same for the calls in which a heap was made.
const M_PLACED: usize = 0;
const M_PLACED_NS: usize = 1;
const M_PLACED_MOST_NS: usize = 2;
const M_HEAPS_MADE: usize = 3;
const M_HEAPS_MADE_NS: usize = 4;
const M_HEAP_MADE_MOST_NS: usize = 5;
const M_COUNTS: usize = 6;
static MINUTE: crate::minute::Sums<M_COUNTS> = crate::minute::Sums::new();

// The mover's minute, for the second line (`crate::mips` counts its part
// here, [`mover_add`]): shown textures moved to empty a heap, their bytes,
// and those of them that are loaded handles'; moves given up at the exchange
// (the handle had changed); the mover's steps, their time (nanoseconds: the
// total, the longest), and its rests (no heap to clear); heaps it found
// clear of shown textures, and heaps it left alone for holding what is not
// moved or finds no place; heaps made past the target that were held, and
// holds ended; textures that found no place in a heap that stays (passed
// over, and found again at the next pass over the handles).
pub(crate) const V_MOVED: usize = 0;
pub(crate) const V_MOVED_BYTES: usize = 1;
pub(crate) const V_MOVED_LOADED: usize = 2;
pub(crate) const V_LOST: usize = 3;
pub(crate) const V_STEPS: usize = 4;
pub(crate) const V_STEP_NS: usize = 5;
pub(crate) const V_STEP_MOST_NS: usize = 6;
pub(crate) const V_RESTS: usize = 7;
pub(crate) const V_CLEARED: usize = 8;
pub(crate) const V_STUCK: usize = 9;
const V_HELD: usize = 10;
const V_HOLDS_ENDED: usize = 11;
pub(crate) const V_NO_PLACE: usize = 12;
const V_COUNTS: usize = 13;
static MOVES: crate::minute::Sums<V_COUNTS> = crate::minute::Sums::new();

/// The mover counts `n` of sum `i` of its minute (`V_*`).
pub(crate) fn mover_add(i: usize, n: u64) {
    MOVES.add(i, n);
}

/// The mover's longest step so far in its minute.
pub(crate) fn mover_step_most(ns: u64) {
    MOVES.most(V_STEP_MOST_NS, ns);
}

/// The heaps' two minute lines, the heaps' and the mover's; `None` before
/// the first texture. For `crate::cardmem::second`'s minute: three passes
/// over the pools' heaps in the allocator (a count each) and one over the
/// account.
pub(crate) fn minute_lines() -> Option<[String; 2]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let pools: [[u64; 3]; 3] = std::array::from_fn(|pool| {
        let (mut count, mut bytes, mut taken) = (0u64, 0u64, 0u64);
        // SAFETY: the allocator is live for the run; the out pointers are ours.
        unsafe {
            simone_d3d12ma_pool(allocator.0, pool as u32, &mut count, &mut bytes, &mut taken)
        };
        [count, bytes, taken]
    });
    let blocks: Vec<Block> = blocks_lock().values().copied().collect();
    let sums = MINUTE.take();
    let now = MoverNow {
        said: crate::mips::moves_said(),
        wanted: crate::mips::heaps_wanted(),
        held: held().iter().filter(|&&heap| heap != 0).count(),
    };
    Some([
        minute_text(block(), &pools, &blocks, &sums),
        mover_text(&now, &pools, &sums, &MOVES.take()),
    ])
}

/// What the mover's line says of now: what the mover moves by the run's
/// switch (`crate::mips::moves_said`), the bytes of heaps the budget asks
/// back of it, and how many heaps are held.
struct MoverNow {
    said: &'static str,
    wanted: u64,
    held: usize,
}

/// The mover's line: what it moved in the minute and what that cost (`v`,
/// the `V_*` sums), the heaps made in it (`sums`, the heaps' own), and what
/// each pool has free now (`pools`: count, bytes and bytes taken, the
/// allocator's). Every pool is named, also one with no heap, so that the
/// line has one form.
fn mover_text(
    now: &MoverNow,
    pools: &[[u64; 3]; 3],
    sums: &[u64; M_COUNTS],
    v: &[u64; V_COUNTS],
) -> String {
    use crate::minute::mb;
    let ms = |ns: u64| ns as f64 / 1e6;
    let free = pools
        .iter()
        .enumerate()
        .map(|(pool, &[count, bytes, taken])| {
            format!(
                "{} {} MB in {count} heaps",
                POOLS[pool],
                mb(bytes.saturating_sub(taken))
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "heap mover ({}), last minute: moved {} textures ({} MB), of them {} of loaded handles, {} \
         not moved at the exchange, {} found no place; heaps cleared {}, left alone {}, made {} in \
         {:.1} ms (longest {:.2} ms); heaps made past the target and held {}, holds ended {}, held \
         now {}; {} steps, total {:.1} ms, longest step {:.2} ms, {} rests; heaps asked back now \
         {} MB; free: {free}",
        now.said,
        v[V_MOVED],
        mb(v[V_MOVED_BYTES]),
        v[V_MOVED_LOADED],
        v[V_LOST],
        v[V_NO_PLACE],
        v[V_CLEARED],
        v[V_STUCK],
        sums[M_HEAPS_MADE],
        ms(sums[M_HEAPS_MADE_NS]),
        ms(sums[M_HEAP_MADE_MOST_NS]),
        v[V_HELD],
        v[V_HOLDS_ENDED],
        now.held,
        v[V_STEPS],
        ms(v[V_STEP_NS]),
        ms(v[V_STEP_MOST_NS]),
        v[V_RESTS],
        mb(now.wanted),
    )
}

/// The line's text: for each pool with a heap its heaps (`pools`: count,
/// bytes and bytes taken, the allocator's) and how many of them are how full
/// (`blocks`, the account's: a heap the account has no texture in is
/// empty); what lies in the heaps under half full; the heaps a drop of kept
/// textures would empty; how little the heaps with the least shown bytes
/// hold (what a move of shown textures would have to move to empty them);
/// and the minute's placements (`sums`).
fn minute_text(
    block: u64,
    pools: &[[u64; 3]; 3],
    blocks: &[Block],
    sums: &[u64; M_COUNTS],
) -> String {
    use crate::minute::mb;
    let ms = |ns: u64| ns as f64 / 1e6;
    let mut by_pool = Vec::new();
    for (pool, &[count, bytes, taken]) in pools.iter().enumerate() {
        if count == 0 {
            continue;
        }
        let mut fill = [0u64; 4];
        let mut held = 0u64;
        for b in blocks.iter().filter(|b| b.pool as usize == pool) {
            fill[((b.taken.saturating_mul(4) / block.max(1)) as usize).min(3)] += 1;
            held += 1;
        }
        by_pool.push(format!(
            "{} {count} heaps of {} MB with {} MB taken ({} empty; under 25 % full {}, to 50 % {}, to 75 % {}, above {})",
            POOLS[pool],
            mb(bytes),
            mb(taken),
            count.saturating_sub(held),
            fill[0],
            fill[1],
            fill[2],
            fill[3],
        ));
    }
    let sparse = || blocks.iter().filter(|b| b.taken < block / 2);
    let sum = |of: fn(&Block) -> u64| sparse().map(of).sum::<u64>();
    let only: Vec<(u64, u64)> = only_kept(blocks.iter().map(|b| (0, *b)));
    let mut shown: Vec<u64> = blocks.iter().map(Block::shown).collect();
    shown.sort_unstable();
    let least = [4usize, 8, 16]
        .iter()
        .filter(|&&n| n <= shown.len())
        .map(|&n| format!("{n} hold {} MB", mb(shown[..n].iter().sum())))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "texture heaps, last minute: {}; in the {} heaps under half full: {} MB taken, of it kept textures {} MB, \
         shown by mip handles {} MB, loaded handles {} MB, placed views {} MB; {} heaps hold only kept textures ({} \
         MB); the heaps with the least shown bytes: {}; placed {} textures in {:.1} ms (longest {:.2} ms), and {} \
         more with a heap made in {:.1} ms (longest {:.2} ms)",
        if by_pool.is_empty() {
            "no heap".to_owned()
        } else {
            by_pool.join(", ")
        },
        sparse().count(),
        mb(sum(|b| b.taken)),
        mb(sum(|b| b.kept)),
        mb(sum(|b| b.handles.saturating_sub(b.kept))),
        mb(sum(|b| b.loaded)),
        mb(sum(|b| b.taken.saturating_sub(b.handles + b.loaded))),
        only.len(),
        mb(only.iter().map(|&(_, kept)| kept).sum()),
        if least.is_empty() {
            "under 4 heaps".to_owned()
        } else {
            least
        },
        sums[M_PLACED],
        ms(sums[M_PLACED_NS]),
        ms(sums[M_PLACED_MOST_NS]),
        sums[M_HEAPS_MADE],
        ms(sums[M_HEAPS_MADE_NS]),
        ms(sums[M_HEAP_MADE_MOST_NS]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    fn heap(pool: u32, taken: u64, handles: u64, kept: u64) -> Block {
        Block {
            pool,
            count: 1,
            taken: taken * MIB,
            handles: handles * MIB,
            loaded: 0,
            kept: kept * MIB,
        }
    }

    #[test]
    fn the_heap_size_is_megabytes_in_bounds_or_the_default() {
        assert_eq!(block_asked(None), 64 * MIB);
        assert_eq!(block_asked(Some("")), 64 * MIB);
        assert_eq!(block_asked(Some("small")), 64 * MIB);
        assert_eq!(block_asked(Some(" 16 ")), 16 * MIB);
        assert_eq!(block_asked(Some("8")), 8 * MIB);
        assert_eq!(block_asked(Some("256")), 256 * MIB);
        // Out of bounds: the default, not the nearest bound.
        assert_eq!(block_asked(Some("4")), 64 * MIB);
        assert_eq!(block_asked(Some("1024")), 64 * MIB);
        assert_eq!(block_asked(Some("0")), 64 * MIB);
    }

    #[test]
    fn only_heaps_with_kept_textures_and_nothing_else_are_emptied_by_a_drop_the_cheapest_first() {
        let blocks = [
            (10, heap(0, 40, 40, 40)),
            (11, heap(0, 40, 40, 39)),
            (12, heap(2, 3, 3, 3)),
            (13, heap(0, 0, 0, 0)),
            (14, heap(0, 20, 5, 0)),
            (15, heap(0, 3, 3, 3)),
        ];
        assert_eq!(
            only_kept(blocks.into_iter()),
            vec![(12, 3 * MIB), (15, 3 * MIB), (10, 40 * MIB)]
        );
    }

    #[test]
    fn heaps_of_handles_alone_are_cleared_the_least_shown_first_while_the_others_have_room() {
        const B: u64 = 64 * MIB;
        // Pool 0: 2 and 44 MB free in the two fullest heaps; pool 2 has no other heap.
        let heaps = [
            (1, heap(0, 62, 62, 0)),
            (2, heap(0, 20, 20, 0)),
            (3, heap(0, 10, 10, 4)),
            (4, heap(0, 4, 4, 0)),
            (5, heap(0, 2, 1, 0)),
            (
                6,
                Block {
                    loaded: MIB,
                    ..heap(0, 3, 1, 0)
                },
            ),
            (7, heap(0, 8, 8, 8)),
            (8, heap(2, 3, 3, 0)),
        ];
        // 5 holds a placed view's texture, 7 only kept ones: not these. 6 holds a placed
        // view's texture beside a mip handle's and a loaded handle's: not it either.
        // 8 has no other heap of its pool to move into.
        // 4 (4 MB shown) first, then 3 (6 MB shown), then 2 (20 MB): what moves is 30 MB, and
        // the others keep 2 + 62 + 61 + 56 MB free. 1 (62 MB) with them is more than half of
        // what 5, 6 and 7 have free.
        assert_eq!(heaps_to_clear(&heaps, B, 8, &[], true), vec![4, 3, 2]);
        assert_eq!(heaps_to_clear(&heaps, B, 1, &[], true), vec![4]);
        assert!(heaps_to_clear(&heaps, B, 0, &[], true).is_empty());
        assert!(heaps_to_clear(&[], B, 4, &[], true).is_empty());
        // A heap that is held is not cleared (a pool with none has the name 0). Its free
        // space stays room of its pool: with 4 there, 1 goes too (88 MB to move, and 5, 6, 7
        // and 4 have 239 MB).
        assert_eq!(heaps_to_clear(&heaps, B, 8, &[0, 4, 0], true), vec![3, 2, 1]);
        // Two heaps half full: neither has twice the other's bytes free.
        let tight = [(1, heap(0, 40, 40, 0)), (2, heap(0, 30, 30, 0))];
        assert!(heaps_to_clear(&tight, B, 4, &[], true).is_empty());
        // With a third that is nearly empty there is twice the room for the smaller (87 MB
        // for 30 MB), but the two that stay would keep 57 MB free, under a heap's size: the
        // pool would be full, and its next texture would make a heap.
        let no_spare = [
            (1, heap(0, 40, 40, 0)),
            (2, heap(0, 30, 30, 0)),
            (3, heap(0, 1, 1, 1)),
        ];
        assert!(heaps_to_clear(&no_spare, B, 4, &[], true).is_empty());
        // With a fourth such heap they keep 120 MB: the smaller goes (150 MB for 30 MB, and
        // 120 MB stay free), and then the larger does not (126 MB for 70 MB is under twice).
        let spare = [
            (1, heap(0, 40, 40, 0)),
            (2, heap(0, 30, 30, 0)),
            (3, heap(0, 1, 1, 1)),
            (4, heap(0, 1, 1, 1)),
        ];
        assert_eq!(heaps_to_clear(&spare, B, 4, &[], true), vec![2]);
    }

    #[test]
    fn a_heap_of_handles_and_loaded_handles_alone_is_cleared() {
        const B: u64 = 64 * MIB;
        let mixed = |taken: u64, handles: u64, of_loaded: u64| Block {
            loaded: of_loaded * MIB,
            ..heap(2, taken, handles, 0)
        };
        let heaps = [
            (1, mixed(6, 0, 6)),
            (2, mixed(9, 4, 5)),
            // A placed view's texture beside them: not moved, so not this heap.
            (3, mixed(3, 1, 1)),
            (4, mixed(10, 10, 0)),
        ];
        // 1 (6 MB) and 2 (9 MB) go into the 61 + 54 MB of 3 and 4, which keep 100 MB. 4 does
        // not go after them: 3 alone would keep 36 MB.
        assert_eq!(heaps_to_clear(&heaps, B, 8, &[], true), vec![1, 2]);
        // A run that moves no loaded handle's texture clears only the heap of mip handles'
        // textures alone.
        assert_eq!(heaps_to_clear(&heaps, B, 8, &[], false), vec![4]);
    }

    #[test]
    fn a_drop_empties_a_heap_of_kept_textures_only_while_the_others_have_the_room_it_has() {
        const B: u64 = 64 * MIB;
        // Pool 0: two heaps of kept textures alone beside a full heap and one with 30 MB
        // free. Pool 2: one heap of kept textures alone beside a full heap.
        let heaps = [
            (1, heap(0, 64, 64, 0)),
            (2, heap(0, 34, 34, 0)),
            (3, heap(0, 8, 8, 8)),
            (4, heap(0, 2, 2, 2)),
            (5, heap(2, 64, 64, 0)),
            (6, heap(2, 5, 5, 5)),
        ];
        // 4 (the least kept) goes: it has 62 MB free, and 1, 2 and 3 have 0 + 30 + 56 MB.
        // 3 does not: it has 56 MB free, and 1 and 2 have 30 MB, so 3 is the pool's room.
        // 6 does not: it has 59 MB free, and 5 has no room at all.
        assert_eq!(heaps_to_drop(&heaps, B, &[]), vec![(4, 2 * MIB)]);
        // Held, 4 stays, and its free space is room of its pool still: 3 goes, as 1, 2 and 4
        // have 30 + 62 MB free.
        assert_eq!(heaps_to_drop(&heaps, B, &[4, 0, 0]), vec![(3, 8 * MIB)]);
        // A heap nearly full of kept textures goes back also from a full pool: 3 has 4 MB
        // free, which is all the pool loses with it, and 2 has 10 MB.
        let full = [
            (1, heap(0, 64, 64, 0)),
            (2, heap(0, 54, 54, 0)),
            (3, heap(0, 60, 60, 60)),
        ];
        assert_eq!(heaps_to_drop(&full, B, &[]), vec![(3, 60 * MIB)]);
        // Not while the others have less free than it has: without 2, no heap has room.
        assert!(heaps_to_drop(&[full[0], full[2]], B, &[]).is_empty());
        // Beside it a heap that is nearly all free space stays: it is the pool's room (62 MB
        // free, and 1, 2 and 3 have 14 MB). 3 still goes (4 MB free, the others 72 MB).
        let both = [full[0], full[1], full[2], (4, heap(0, 2, 2, 2))];
        assert_eq!(heaps_to_drop(&both, B, &[]), vec![(3, 60 * MIB)]);
        // Where the heaps that stay have the room of each, every heap of kept textures alone
        // goes, the least kept first whatever its pool (4 has 62 MB free and the others 123;
        // 6 has 59 MB and 5 and 7 have 68; 3 has 56 MB and 1 and 2 have 67).
        let roomy = [
            (1, heap(0, 60, 60, 0)),
            (2, heap(0, 1, 1, 0)),
            (3, heap(0, 8, 8, 8)),
            (4, heap(0, 2, 2, 2)),
            (5, heap(2, 30, 30, 0)),
            (6, heap(2, 5, 5, 5)),
            (7, heap(2, 30, 30, 0)),
        ];
        assert_eq!(
            heaps_to_drop(&roomy, B, &[]),
            vec![(4, 2 * MIB), (6, 5 * MIB), (3, 8 * MIB)]
        );
        assert!(heaps_to_drop(&[], B, &[]).is_empty());
        // A heap with a shown texture is not one a drop empties.
        assert!(heaps_to_drop(&[(1, heap(0, 8, 8, 7)), (2, heap(0, 1, 1, 0))], B, &[]).is_empty());
    }

    #[test]
    fn a_hold_lasts_while_its_heap_is_used_and_longer_while_its_pool_is_tight() {
        const B: u64 = 64 * MIB;
        let s = Duration::from_secs;
        // A texture placed in it within the short time: held, whatever the pool has free.
        assert!(hold_goes_on(s(0), 10 * B, B));
        assert!(hold_goes_on(HOLD_QUIET - s(1), 10 * B, B));
        assert!(hold_goes_on(HOLD_QUIET - s(1), 0, B));
        // Quiet for the short time with a heap's size free in the others: it ends.
        assert!(!hold_goes_on(HOLD_QUIET, B, B));
        assert!(!hold_goes_on(HOLD_QUIET, 10 * B, B));
        // The others have less than a heap's size free: held for the long time.
        assert!(hold_goes_on(HOLD_QUIET, B - 1, B));
        assert!(hold_goes_on(HOLD_TIGHT - s(1), 0, B));
        assert!(!hold_goes_on(HOLD_TIGHT, 0, B));
        assert!(!hold_goes_on(HOLD_TIGHT + s(600), B - 1, B));
    }

    #[test]
    fn a_texture_the_mover_places_in_a_held_heap_does_not_start_the_holds_time_again() {
        // A texture that found no room elsewhere, placed in the heap held in its pool.
        assert!(hold_renewed(0xA000, 0xA000, false));
        // The same heap, but the mover moved the texture into it.
        assert!(!hold_renewed(0xA000, 0xA000, true));
        // Another heap than the one held, or no heap held (the name 0).
        assert!(!hold_renewed(0xA000, 0xB000, false));
        assert!(!hold_renewed(0, 0xB000, false));
        assert!(!hold_renewed(0, 0xB000, true));
    }

    #[test]
    fn the_account_counts_a_texture_in_its_heap_until_it_is_let_go() {
        // Heap names no other test uses (the account is the process's).
        let (a, b) = (
            Place {
                heap: 0xA11C_E000,
                pool: 0,
            },
            Place {
                heap: 0xB0B0_0000,
                pool: 2,
            },
        );
        let count = |place: Place| blocks_lock().get(&place.heap).copied();
        took_at(a, 5 * MIB, Of::Handle);
        took_at(a, 2 * MIB, Of::Placed);
        took_at(a, 3 * MIB, Of::Loaded);
        took_at(b, MIB, Of::Handle);
        kept(a, 5 * MIB);
        let all = Block {
            pool: 0,
            count: 3,
            taken: 10 * MIB,
            handles: 5 * MIB,
            loaded: 3 * MIB,
            kept: 5 * MIB,
        };
        assert_eq!(count(a), Some(all));
        gave(a, 3 * MIB, Of::Loaded);
        assert_eq!(count(a).map(|b| b.shown()), Some(2 * MIB));
        assert!(!heaps_of_kept().iter().any(|&(heap, _)| heap == a.heap));
        gave(a, 2 * MIB, Of::Placed);
        assert!(heaps_of_kept().contains(&(a.heap, 5 * MIB)));
        unkept(a, 5 * MIB);
        assert!(!heaps_of_kept().iter().any(|&(heap, _)| heap == a.heap));
        gave(a, 5 * MIB, Of::Handle);
        assert_eq!(count(a), None);
        // A heap the account does not have is left alone.
        gave(a, MIB, Of::Handle);
        kept(a, MIB);
        unkept(a, MIB);
        assert_eq!(count(a), None);
        gave(b, MIB, Of::Handle);
        assert_eq!(count(b), None);
    }

    #[test]
    fn the_minute_line_says_the_fill_the_sparse_heaps_and_the_placements() {
        let pools = [
            [6, 384 * MIB, 200 * MIB],
            [0, 0, 0],
            [2, 128 * MIB, 70 * MIB],
        ];
        let blocks = [
            heap(0, 60, 50, 10),
            heap(0, 40, 40, 0),
            heap(0, 20, 20, 20),
            Block {
                loaded: MIB,
                ..heap(0, 10, 4, 2)
            },
            heap(0, 70, 0, 0),
            heap(2, 64, 64, 0),
            heap(2, 6, 6, 6),
        ];
        let sums = [5000, 310_000_000, 2_500_000, 3, 4_200_000, 2_100_000];
        assert_eq!(
            minute_text(64 * MIB, &pools, &blocks, &sums),
            "texture heaps, last minute: plain 6 heaps of 384 MB with 200 MB taken (1 empty; under 25 % full 1, to 50 % \
             1, to 75 % 1, above 2), small 2 heaps of 128 MB with 70 MB taken (0 empty; under 25 % full 1, to 50 % 0, \
             to 75 % 0, above 1); in the 3 heaps under half full: 36 MB taken, of it kept textures 28 MB, shown by mip \
             handles 2 MB, loaded handles 1 MB, placed views 5 MB; 2 heaps hold only kept textures (26 MB); the heaps \
             with the least shown bytes: 4 hold 48 MB; placed 5000 textures in 310.0 ms (longest 2.50 ms), and 3 more \
             with a heap made in 4.2 ms (longest 2.10 ms)"
        );
        assert!(
            minute_text(64 * MIB, &[[0; 3]; 3], &[], &[0; M_COUNTS])
                .starts_with("texture heaps, last minute: no heap; ")
        );
    }

    #[test]
    fn the_movers_line_says_the_moves_the_heaps_the_longest_step_and_each_pools_free_space() {
        let pools = [
            [7, 448 * MIB, 380 * MIB],
            [0, 0, 0],
            [8, 512 * MIB, 302 * MIB],
        ];
        // The heaps' own sums: 3 heaps made in 4.2 ms, the longest 2.1 ms.
        let sums = [5000, 310_000_000, 2_500_000, 3, 4_200_000, 2_100_000];
        let mut v = [0u64; V_COUNTS];
        v[V_MOVED] = 310;
        v[V_MOVED_BYTES] = 75 * MIB;
        v[V_MOVED_LOADED] = 40;
        v[V_LOST] = 3;
        v[V_STEPS] = 44;
        v[V_STEP_NS] = 12_300_000;
        v[V_STEP_MOST_NS] = 910_000;
        v[V_RESTS] = 5;
        v[V_CLEARED] = 2;
        v[V_STUCK] = 1;
        v[V_HELD] = 2;
        v[V_HOLDS_ENDED] = 1;
        v[V_NO_PLACE] = 7;
        let now = MoverNow {
            said: "on",
            wanted: 376 * MIB,
            held: 1,
        };
        assert_eq!(
            mover_text(&now, &pools, &sums, &v),
            "heap mover (on), last minute: moved 310 textures (75 MB), of them 40 of loaded \
             handles, 3 not moved at the exchange, 7 found no place; heaps cleared 2, left alone \
             1, made 3 in 4.2 ms (longest 2.10 ms); heaps made past the target and held 2, holds \
             ended 1, held now 1; 44 steps, total 12.3 ms, longest step 0.91 ms, 5 rests; heaps \
             asked back now 376 MB; free: plain 68 MB in 7 heaps, targets 0 MB in 0 heaps, small \
             210 MB in 8 heaps"
        );
    }
}
