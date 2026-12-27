//! Streamed mip levels held on the card only, under handles.
//!
//! The title's mip streaming kept the address of a range of its memory in a
//! texture's memory field (+0x18) and in a job entry, read the levels' bytes
//! into that range and made its views at the address. Its functions that did
//! so are replaced whole (`apps/simone` `mips.rs`) and ask this module for a
//! handle where they asked the pager for a range: the levels' bytes pass
//! through a buffer of this module's for the time of their read, are detiled
//! into upload memory and copied into a host texture, and the title's views
//! of the texture are host views of the handle's texture.
//!
//! A mip handle is one range of the title's: a level set the title loads whole
//! into a range of its own ([`Kind::Whole`]: one handle per load), or a
//! texture's in-place memory from its first in-place residency to its
//! release ([`Kind::InPlace`]: the handle stays while the level set changes
//! under it, [`set_levels`]). A piece of a range is named by its offset from
//! the value the title's memory field held for the range; nothing is added
//! to a handle.
//!
//! Every function here may be called on any thread and takes no lock of the
//! title's; none calls into the title. The title's mip functions call them
//! on the stream tick's thread under `g_tex_mip_lock`, the view writers on
//! whatever thread makes or views a texture.
//!
//! **Handles.** Bit 62 ([`HANDLE`]), a generation of 16 bits and an index of
//! 24 bits (bits 24-39 and 0-23); the bits between are 0, as a view's
//! record carries the 40 below them where a placed view has its address
//! (`crate::descriptor` `MIP`). An index goes back to the end of a queue at
//! its handle's release and its generation moves on (never to 0), so a
//! handle used after its release names no record (counted), and generation
//! 0 names none ever: a value of another shape is recorded so.
//!
//! **Changes.** A handle's level set changes only through a change: the
//! hand-out's (the levels from `first`), or one [`set_levels`] opens. Each
//! has a host texture of its own (`crate::texevents::Hosted`, made by the
//! first that needs it) of the levels from its first on, and the new levels
//! (those the handle did not hold before it: all of a hand-out's). A read
//! of the change ([`read_into`]) gets a buffer of the read's size; when all
//! its bytes have landed, the levels of the change whose bytes lie whole in
//! it (by the class layout's offsets, slice after slice) are detiled into
//! upload memory and their uploads into the change's texture queued, on the
//! thread that landed the last bytes. A change is complete when it was
//! [`issued`] and all its buffers are detiled, and the changes of a handle
//! complete in the order they were opened (the first waits for none; a
//! later one for the one before): at completion the levels it keeps are
//! copied on the card from the texture the handle shows (the one before
//! it), its texture becomes the handle's (the registry's entry at the
//! handle, `crate::texevents::handle_shows`), and the slots showing the
//! handle are made again at the next drain, after its copies.
//!
//! A texture per change, where the console mapped pages into one range: a
//! host texture whose levels come and go in place would be a reserved
//! (tiled) one, which Direct3D 12 guarantees at this layer's floor only for
//! a single 2D texture (an array or cube with a full chain needs tier 4, a
//! volume tier 3; vkd3d-proton refuses the same). One path serves every
//! kind. The bytes are detiled on the CPU: detiling on the card would save
//! the CPU's second pass over them, not the buffer.
//!
//! **Completion.** A buffer's bytes land in pieces (a read is cut into
//! requests that finish on several workers in any order): each request
//! that names memory in a buffer says so when it ends ([`landed`], with the
//! bytes of its destination), and the buffer is complete when every byte of
//! it has landed. A byte two requests bring (requests that overlap, or one
//! said twice) counts once, and is said: the sizes said adding up to the
//! buffer's is no completion, as bytes no request has written yet would be
//! detiled. The storage queue writes a request's status entry after that
//! call, so a change is complete, and its copies queued, before the title's
//! poll can see its reads done.
//!
//! **Order.** The uploads, card copies and exchanges are one list in the
//! order they were queued (`Host::texture_send`, ahead of the submission's
//! lists): a change's uploads come before its completion, which comes after
//! the completion of the change before it, so a card copy follows its
//! source's uploads. Until the drain that sends a new texture's copies, a
//! making of a slot showing the handle finds the texture before it
//! (`crate::texevents::handle_shows`), whose copies are ahead of every list
//! sent since; a slot made again is held on its old texture until the
//! new one's copies run before every list that can read it
//! (`crate::texevents::hold`).
//!
//! **Locks.** One lock over the handles and their buffers, taken before the
//! registry's and the upload queue's, never under either. The detiling runs
//! with no lock; what it made is queued under the handles' lock, with the
//! completion that may follow.
//!
//! **Release.** The record goes, and the entry with it
//! (`crate::texevents::handle_released`): the slots showing its texture keep
//! it until their lists have finished (`crate::texevents::linger`), and the
//! texture is retired when no list, slot or queued copy holds it
//! (`crate::host::retire`). Buffers of a released handle are kept until
//! their bytes have landed, and dropped then.
//!
//! A buffer's memory is not dropped with the buffer: what holds it is the
//! buffer (until every byte has landed) and each storage request that names
//! memory in it, from the request's enqueue, where its destination is asked
//! ([`destination`], a [`Hold`]), to its end ([`landed`], or the request
//! dropped unrun). It is freed with the last of them, so a request still to
//! start or still writing never writes memory that is gone, whatever the
//! bytes said landed; and while a request holds it no other buffer is made
//! at its address, so a request's end names its own buffer.
//!
//! **Kept textures.** A mip handle's texture is named by its content
//! ([`Name`]): the hash of its mip file's path (the file record's +36), the
//! texinfo's index in that file, and the first title level it holds; what
//! names the bytes of a level set for the whole run.
//! Not the file's index or the texinfo's address (reused
//! after an unregister), not the texture's key alone (two files may hold
//! it). The name has no kind: a level's texels on the card are the same
//! whichever read brought them, whole or in place, shifted or not (the
//! host texture of a description and first level is one shape,
//! `crate::texevents::handle_shape`; the kind and `shifted` change only
//! where the read's bytes lie, which the detiling undoes). That is a
//! premise, checked by `SIMONE_KEPT_CHECK` ([`kept_check`]).
//!
//! The store ([`Store`], under the handles' lock) indexes every complete
//! such texture on the card by its name, with its users: the handles that
//! show it and the open changes that took it. A texture enters it when a
//! change that made it completes with every piece of its levels in it (its
//! own reads and the card copies of the levels it keeps, from a texture
//! that was whole too); one of a name whose texture a handle shows already
//! is shown, not indexed, and retired as before. A texture whose users are
//! gone is kept (the kept side): where it was retired before, at its
//! handle's release and when a completed change puts another texture in
//! its place. One the host never made is not kept; one the title's CPU
//! reads (`cpu_read`) is never named. Loaded handles have no name.
//!
//! Where a change is opened ([`hand_out`], [`set_levels`]) the store is
//! asked for the name at the change's first level. Found (shown, or kept:
//! the kept one goes back to the shown side), the change takes that
//! texture as a user: no buffer, no read, no detiling, no upload, no card
//! copy, and it is complete when it is [`issued`] (in its turn among the
//! handle's changes, as a drop in place is). The front end asks
//! ([`wants_reads`]) and makes no storage read for such a change; the
//! job's stamp, lists and the pool's count stay the title's. Not found, the
//! change is as before.
//!
//! The order that makes a found texture safe to show: a texture is in the
//! store only once the change that made it completed, and that change
//! queued every op that writes the texture (its uploads, the card copies
//! into it) before its own exchange, under the queue's lock; nothing writes
//! a texture after that. The found change's exchange is queued after them,
//! so the drain sends the texture's copies (if they are still queued: a
//! texture shown, or kept, before its first drain) ahead of the exchange
//! and of the slots it makes again; the texture's `sent` is its first
//! drain's, kept (`crate::texevents::Hosted::set_sent`), so a slot made
//! to show a texture drained long ago is not held, and one drained in the
//! same submission is held until that submission's lists are behind it, as
//! any new texture. A texture shown by two handles is two registry entries
//! of one `Hosted` (`crate::texevents::handle_shows`): the `Arc` is the
//! card resource and its drain state, shared; what is per entry (its
//! slots, their holds and lingers) is the registry's, by handle.
//!
//! **The limit.** The kept textures are a cache of the card's budget
//! (`crate::cardmem`): they may hold what the target leaves. While the
//! card's use is far under the target nothing is dropped, and the host
//! textures' heaps grow as they fill (`crate::texheap`). Near it they stop
//! growing, and the kept side is dropped least recently kept first until
//! the heaps' free space is the budget's reserve and what the use is past
//! the target less the reserve: `free >= use + reserve - target`, so that
//! what is in use and not free space fits under the target with the
//! reserve, which the next textures take. With the use past the target
//! from other pools that asks for more free space than the reserve, down
//! to nothing kept: a heap all of whose textures went is given back to the
//! system by the allocator. The measure is the heaps' free space and not
//! the system's figure alone, because a dropped texture's piece goes back
//! to its heap and the heap stays while a texture is in it: the memory in
//! use does not fall at once, and dropping while it is above a limit
//! emptied the store (in a driven run with a limit of 15 GB, 3.4 GB of kept
//! textures went in six seconds with the use unchanged, and nothing was
//! kept after). Looked
//! at once a frame, where a texture is kept or a submission is sent
//! ([`submission`]); the bytes dropped count as free until their textures
//! can have gone. Nothing a user holds is dropped. The title's pool count never holds a kept texture: the release
//! counts as before.
//!
//! **The limit, by heap** (the rule in use; `SIMONE_KEPT_BY_HEAP=0` has the
//! one above). That rule asked for free space past the reserve with the use
//! past the target, and the heaps did not go back for it: the kept textures
//! lay among shown ones, so every one of them was dropped and the use
//! stayed (a session of 2 h 48 min on a card of 8 GB ended 516 MB over the
//! target with 861 MB free in the heaps and nothing kept; a test that took
//! 1700 MB of the card away had 400 MB of kept textures go for 192 MB of
//! heaps). A kept texture is in the way of the card's memory only in a
//! heap that holds nothing else, so the two aims are apart
//! ([`asked_of_kept`]):
//! - With the use past the target, heaps go
//!   back to the system: those that hold only kept textures
//!   (`crate::texheap::heaps_of_kept`), the ones with the least kept bytes
//!   first, as many as bring the use a heap's size under the target
//!   ([`heaps_to_empty`]). Every kept texture of such a heap is dropped and
//!   the allocator gives the heap back when their pieces have gone; a heap
//!   chosen counts as on its way back for [`RETURN_FRAMES`], so the looks of
//!   the next frames do not choose more for the same bytes.
//! - The heaps' free space is held at `use + reserve - target` as above, but
//!   at the reserve at most: free space past it is in no texture's way, so
//!   nothing is dropped for it, and the kept textures in heaps that shown
//!   textures hold stay.
//!
//! **Moved textures.** Where the heaps asked back are more than those of
//! kept textures alone, shown textures are moved out of the heaps that hold
//! the least of them (`crate::texheap::heaps_to_clear`), into the free space
//! of the others, and the heaps then go back as above
//! (`SIMONE_HEAP_MOVE=0`: none is moved). A move is a change of the handle
//! that brings no level: a texture of the same shape is made (in a heap
//! there is, or the move is off: `Hosted::texture_in_heaps`), every
//! subresource is copied on the card from the texture shown, and the handle
//! is exchanged to it ([`exchange`]), by the ops and in the order of any
//! change's completion. So what holds for a completed change holds for a
//! move: the copy follows its source's uploads, the slots keep the old
//! texture until the copy runs before every list that reads them, and the
//! old texture goes when no list, slot or queued copy holds it. Moved are
//! textures of mip handles with no change open, shown by that one handle
//! (the store's texture of a name with one user, or one the store has not),
//! that have had a drain; not one the title's CPU reads. A thread of its
//! own does it ([`mover`]): the look for what to
//! move and the exchange are short passes under the handles' lock, the
//! texture is made with no lock held, and at most [`MOVE_COUNT`] textures
//! of [`MOVE_BYTES`] bytes are moved every [`MOVE_EVERY`]. The submitting
//! thread only finds their ops in its queue, as a change's.
//!
//! A loaded handle's texture is moved too (`SIMONE_HEAP_MOVE=mip`: not),
//! by the same exchange: its slots are the registry's as a mip handle's.
//! Beside them two things name its texture itself, and each has its
//! condition ([`loaded_movable`]):
//! - A resource object at the handle holds the texture for its own life
//!   (`crate::resource` `at_handle`), and the title's lists name it through
//!   the object. The texture of a handle that has an object, or ever had
//!   one (a list recorded before the object went may be sent after), is not
//!   moved; nor one whose field the front end has not said yet (the title
//!   is creating its resource, and an object may follow). An object asked
//!   for after a move is given the new texture, as one asked for after the
//!   hand-out is given the texture whose upload is queued: the ops are in
//!   the queue before it, and a drain takes them ahead of every list.
//! - A reader's image of a level ([`level_image`]) is copied out of the
//!   texture on the card at once, not behind the drain. Until the drain has
//!   sent the move's copy it reads the texture the handle showed before,
//!   which the record holds for it ([`sent`] lets it go); the new texture
//!   has the same subresources, so the plan of the read is the same. No
//!   second move is made meanwhile. A handle whose upload has not gone to
//!   the queue is not moved (its levels are read from the upload memory).
//!
//! The new texture is a loaded handle's own kind (it rests as a copy source
//! too), in the heaps' account as well. Not moved in any case: a placed
//! view's texture, a texture shown by two handles, one with a change open,
//! one the title's CPU reads, one no drain has sent, and a 1D or
//! multisample texture ([`views_held`]: a slot with such a view is not held
//! on the old texture, so a list sent before the move could read the new
//! one ahead of its copy).
//!
//! A texture that finds no place in a heap that stays is passed over, a few
//! in a step ([`MOVE_TRIES`]). A heap chosen counts as giving only when a
//! texture was moved out of it: one whose textures find no place is left
//! alone after a time, as one that holds what is not moved, and the mover
//! takes another ([`MOVE_STUCK_AFTER`]).
//!
//! The heaps the mover leaves and makes: `crate::texheap`, "Heaps that go
//! and come" (a heap is cleared only while its pool keeps a heap's size
//! free, a heap of kept textures is emptied only while the other heaps have
//! the free space it has, and a heap made past the target is held for a
//! time).
//!
//! **Loaded handles.** A third kind beside the two above: a loaded
//! texture's (one whose place constructor is `tex_init_loaded_q`, replaced
//! whole in the front end), from its place to its release. Its bytes come
//! with its resource's physical chunk, read into the arena before the place,
//! so the handle is handed out with them ([`hand_out_loaded`]): they are
//! detiled there, on the placing thread, by the full layout of the
//! description, its upload queued with the handle's exchange, and the handle
//! is complete at once and never changes its level set (the mip handles'
//! calls refuse it, counted). Its views are the handle's as for the other
//! kinds. Its texture rests in the shader-read and copy-source states
//! (`crate::texevents::Hosted::for_loaded`): a view and a copy out of it
//! both read it there with no move.
//!
//! The handle lives while the texture's memory field or a resource object
//! of the layer's names it: the field by the front end's word
//! ([`field_names`]: once `tex_create_d3d_resource` returned, and at the
//! replaced `tex_release`), an object from its making at the handle
//! ([`object_asked`], `crate::resource` `at_handle`: its texture is the
//! handle's, which a list moves for a use its resting state does not hold
//! and back before it closes, `HostList::own_use`) to its last Release
//! ([`object_gone`]). One that nothing names when the field is first said
//! is released there, counted.
//!
//! A CPU reader's image of a level ([`level_image`]) is made when it
//! asks, since which textures are read is known only then: from the
//! upload memory while the upload has not gone to the queue, else by a copy
//! on the card into a read-back buffer that the asking thread waits for. A
//! texture with an object is refused there (said): its state between lists
//! is the title's lists' to change.
//!
//! The arena pages that hold nothing but loaded textures' bytes are given
//! up at the end of the place ([`placed_pages`], `crate::streamed::placed`):
//! the ranges handed out on the placing thread are noted until then.
//!
//! **Premises.** What the design takes from the title and could be wrong is
//! counted and said once per kind in every build, with the counts in the
//! periodic line ([`line`]): a handle not known, or used after its release;
//! a view or object of another description than the handle's; bytes
//! landing past a buffer, at a handle, or twice in a buffer (requests that
//! overlap); a buffer never completed (a view naming levels whose
//! reads have not landed, a release with reads still to land, a read that
//! failed); a level's place in the layout disagreeing with a read's or a
//! loaded texture's bytes or size; a read with no change open; a handle of
//! one kind used as the other; an object at a loaded handle in a layout
//! that writes, or mapped; a texture view or object in a resource's chunk
//! of the streaming arena;
//! a CPU reader's texture with an object; a level not read back; pages the
//! system would not take back; of the kept textures: a mip texture with no
//! name; a name found with another description than the change's (the name
//! does not name one texture); a read made for a change answered from the
//! store; levels detiled again that differ from what filled the found
//! texture (`SIMONE_KEPT_CHECK`); no budget reported for the card.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::View;
use crate::texevents::{Hosted, Shape};

/// The bit every handle has set and no address has.
pub const HANDLE: u64 = 1 << 62;

/// Whether `value`, read where the title keeps a texture's memory, is a
/// handle (of this module's making or not: [`view`] and the others count one
/// they do not know).
pub const fn is_handle(value: u64) -> bool {
    value & HANDLE != 0
}

/// Bits of a handle's index, and of its generation above it.
const INDEX_BITS: u32 = 24;
const GENERATION_BITS: u32 = 16;
/// The bits of a handle a view's record carries (`crate::descriptor`).
pub(crate) const RECORD_BITS: u32 = INDEX_BITS + GENERATION_BITS;
const RECORD_MASK: u64 = (1 << RECORD_BITS) - 1;

fn handle_of(index: u32, generation: u16) -> u64 {
    HANDLE | u64::from(generation) << INDEX_BITS | u64::from(index)
}

/// The index and generation of `value`, if it has a handle's shape.
fn parts(value: u64) -> Option<(u32, u16)> {
    if !is_handle(value) || value & !(HANDLE | RECORD_MASK) != 0 {
        return None;
    }
    Some(((value & ((1 << INDEX_BITS) - 1)) as u32, (value >> INDEX_BITS) as u16))
}

/// The bits a view's record carries for `value` (a handle where a view's
/// address was): a value of another shape is recorded with generation 0,
/// which no handle has.
pub(crate) fn to_record(value: u64) -> u64 {
    match parts(value) {
        Some(_) => value & RECORD_MASK,
        None => value & ((1 << INDEX_BITS) - 1),
    }
}

/// The handle a view's record names by [`to_record`]'s bits.
pub(crate) fn from_record(bits: u64) -> u64 {
    HANDLE | bits & RECORD_MASK
}

/// What a handle stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A level set read whole into a range of its own (the title's fresh
    /// range): the levels from `first` on, laid out from offset 0.
    Whole,
    /// A texture's in-place memory: every level at its place in the full
    /// layout, per slice, of which the levels from `first` on are resident.
    InPlace,
}

/// A range the title asks for.
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub kind: Kind,
    /// The title's texinfo (its address: a name for the diagnostics).
    pub texinfo: usize,
    /// The class's key (the class table entry's first qword).
    pub class: u64,
    /// The console description of the class's full texture, as the title's
    /// `tex_desc_to_d3d_desc_thunk(class + 8, bind 8, allow_swizzle 1)`
    /// writes it and as the title's views of the texture carry it.
    pub desc: [u32; 14],
    /// The first title level (of `desc`'s levels) the range will hold when
    /// its reads have landed.
    pub first: u32,
    /// The bytes the title asked its allocator for.
    pub size: u64,
    /// The title's CPU reads this texture's finest level
    /// ([`cpu_image`]): a plain image of level 0 is kept when it is detiled.
    pub cpu_read: bool,
    /// A whole range whose bytes are the image of the description shifted
    /// to start at `first` (width and height halved `first` times, `first`
    /// levels fewer), not a prefix of the full description's image: the
    /// title's cube view of a whole range (`desc_rewrite_texture_srv_mip_range`
    /// 0x144ECC6C6), whose faces lie one such image apart.
    pub shifted: bool,
    /// What names its content but the first level ([`Name`]); none where
    /// the front end found no file record for the texinfo.
    pub content: Option<Content>,
}

/// A mip texture's content but its first level: the hash of its mip file's
/// path (the file record's +36) and the texinfo's index in that file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Content {
    pub path: u32,
    pub index: u32,
}

/// What names a mip handle's texture: its content and the first title level
/// it holds (module comment, "Kept textures").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Name {
    path: u32,
    index: u32,
    first: u32,
}

/// With [`kept_check`]: a hash of the detiled bytes of each (level, slice)
/// piece of a texture, with the kind and `shifted` of the handle whose read
/// brought it.
type Hashes = BTreeMap<(u32, u32), (u64, Kind, bool)>;

/// A change of a handle's level set ([`hand_out`], [`set_levels`]).
struct Change {
    /// Its number in the handle's changes.
    id: u64,
    /// The first title level the handle holds once it is complete.
    first: u32,
    /// The title levels it brings, `[from, to)`: those the handle did not
    /// hold before it (none for a drop).
    new: (u32, u32),
    /// The texture of its levels; none where the layout library does not
    /// know the description, or the host makes no such texture.
    shape: Option<Arc<Shape>>,
    hosted: Option<Arc<Hosted>>,
    /// Its buffers not yet landed and detiled.
    open: u32,
    issued: bool,
    /// The new levels' pieces detiled from its buffers, (level, slice).
    done: BTreeSet<(u32, u32)>,
    /// The name of its texture, if the handle's content has one.
    name: Option<Name>,
    /// Its texture was found in the store ([`Store::find`]): the change is
    /// one of its users and reads nothing (but with [`kept_check`]); with
    /// the texture's hashes.
    found: bool,
    found_hashes: Option<Arc<Hashes>>,
    /// With [`kept_check`]: the hashes of the pieces its reads brought.
    hashes: Hashes,
}

/// A handle's record.
struct Record {
    range: Range,
    /// `range.desc` as the views' descriptions are compared
    /// (`crate::resource::placed_desc_key`).
    key: [u32; 14],
    /// The texture the handle shows (the registry's entry at the handle):
    /// its first title level, shape and texture. None before the first
    /// change is complete.
    shown: Option<(u32, Arc<Shape>, Arc<Hosted>)>,
    /// The name under which the store has the texture shown, if it is the
    /// store's (the handle is one of its users); whether it holds every
    /// piece of its levels; with [`kept_check`], its pieces' hashes.
    shown_name: Option<Name>,
    shown_whole: bool,
    shown_hashes: Option<Arc<Hashes>>,
    /// The first level of the last change opened.
    target: u32,
    /// Changes not complete, oldest first.
    changes: VecDeque<Change>,
    next_change: u64,
    /// With `range.cpu_read`: level 0's slices detiled so far, and the
    /// image once they all are.
    cpu_slices: BTreeMap<u32, Vec<u8>>,
    cpu_image: Option<CpuImage>,
    /// A loaded handle's own ([`hand_out_loaded`]); none for a mip handle.
    /// A loaded handle's `range` is its texture as one load: the texture
    /// object for the texinfo, no class, kind [`Kind::Whole`] from level 0,
    /// its bytes' size; it has no changes, and shows its one texture from
    /// its hand-out on.
    loaded: Option<Box<Loading>>,
}

/// A transient buffer: the destination of one read of a handle.
struct Buffer {
    handle: u64,
    /// The change it was asked for; none: its bytes are dropped (a handle
    /// not known, or with no change open).
    change: Option<u64>,
    /// Its place in the range's image (from the value of the memory field).
    offset: u64,
    /// Its bytes: the map's reference, given up when every byte has landed
    /// (module comment, "Release").
    memory: Arc<Memory>,
    /// The pieces said landed ([`landed`]): disjoint ranges from its start,
    /// start to end, those that meet or touch joined; the bytes they cover;
    /// whether a request into it failed.
    landed: BTreeMap<usize, usize>,
    covered: usize,
    failed: bool,
    /// With [`kept_check`], a read of a change answered from the store:
    /// what its bytes are compared with.
    check: Option<Box<Check>>,
}

/// A transient buffer's bytes, freed with the last reference to them: the
/// map's, and one per storage request that names memory in them, from the
/// request's enqueue to its end ([`Hold`]).
struct Memory {
    at: *mut u8,
    len: usize,
}

// SAFETY: plain heap memory, written by the storage workers through their
// requests' destinations (each request its own bytes) and read by the
// detiling once every byte has landed.
unsafe impl Send for Memory {}
unsafe impl Sync for Memory {}

impl Memory {
    /// `len` zeroed bytes.
    fn zeroed(len: usize) -> Arc<Memory> {
        let at = Box::into_raw(vec![0u8; len].into_boxed_slice()).cast::<u8>();
        Arc::new(Memory { at, len })
    }

    /// The bytes, to read.
    ///
    /// # Safety
    /// Every byte has landed: no request writes them but one that brings
    /// bytes already landed again (said, [`OUTSIDE`]).
    unsafe fn bytes(&self) -> &[u8] {
        // SAFETY: `zeroed`'s allocation, live while `self` is; the caller's.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: the box `zeroed` made, freed only here.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.at, self.len)) });
    }
}

/// What a storage request whose destination lies in a transient buffer
/// holds, from its enqueue ([`destination`]) to its end ([`landed`], or the
/// request dropped unrun): the buffer's memory, and the bytes of it the
/// request writes, `[from, from + len)` from its start.
pub struct Hold {
    memory: Arc<Memory>,
    from: usize,
    len: usize,
}

/// A read made only for [`kept_check`]: the found texture and what filled
/// it, and what the read brings had the change not been found.
struct Check {
    name: Name,
    key: [u32; 14],
    kind: Kind,
    shifted: bool,
    first: u32,
    new: (u32, u32),
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    expected: Option<Arc<Hashes>>,
}

/// An index of handles: its next handle's generation and its record.
struct Slot {
    generation: u16,
    record: Option<Record>,
}

#[derive(Default)]
struct Mips {
    slots: Vec<Slot>,
    free: VecDeque<u32>,
    /// By the address of their bytes.
    buffers: BTreeMap<usize, Buffer>,
    store: Store,
}

static MIPS: Mutex<Option<Mips>> = Mutex::new(None);

fn with_mips<R>(f: impl FnOnce(&mut Mips) -> R) -> R {
    let mut g = MIPS.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(Mips::default))
}

/// Buffers registered and not landed: with none, a request's destination
/// is title memory, with no look at the map ([`destination`]).
static BUFFERS: AtomicU64 = AtomicU64::new(0);

/// What a drain puts on the queue for the handles (`Host::texture_send`),
/// in the order queued.
pub(crate) enum Op {
    /// Detiled levels into a change's texture: per subresource, the
    /// footprint of its bytes in `buffer`.
    Upload { into: Arc<Hosted>, buffer: ID3D12Resource, copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> },
    /// Levels a change keeps, from the texture the handle showed into the
    /// change's: (source subresource, destination subresource).
    Copy { from: Arc<Hosted>, into: Arc<Hosted>, subresources: Vec<(u32, u32)> },
    /// `hosted` is the handle's texture from now on: the copies before
    /// this go ahead of the submission whose drain has it, and the slots
    /// showing the handle are made again after them.
    Shows { handle: u64, hosted: Arc<Hosted> },
}
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Op {}

static OPS: Mutex<Vec<Op>> = Mutex::new(Vec::new());

fn queue(ops: impl IntoIterator<Item = Op>) {
    OPS.lock().unwrap_or_else(|e| e.into_inner()).extend(ops);
}

/// What waits for the submission about to start, in order.
pub(crate) fn take() -> Vec<Op> {
    let ops = std::mem::take(&mut *OPS.lock().unwrap_or_else(|e| e.into_inner()));
    if !ops.is_empty() {
        MINUTE.add(M_OPS, ops.len() as u64);
        MINUTE.most(M_OPS_MOST, ops.len() as u64);
        crate::frametrace::add(crate::frametrace::Count::MipsOps, ops.len() as u64);
    }
    ops
}

/// The record of `handle`, or the premise its use breaks: not of a
/// handle's shape or never handed out ([`UNKNOWN`]), released ([`STALE`]).
fn record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record_in(&mut m.slots, handle)
}

/// [`record`], in the handles' slots alone (beside the store).
fn record_in(slots: &mut [Slot], handle: u64) -> Result<&mut Record, usize> {
    let (index, generation) = parts(handle).ok_or(UNKNOWN)?;
    let slot = slots.get_mut(index as usize).ok_or(UNKNOWN)?;
    if generation == 0 {
        return Err(UNKNOWN);
    }
    if slot.generation != generation {
        return Err(STALE);
    }
    slot.record.as_mut().ok_or(STALE)
}

/// Opens a change of `r` to the levels from `first` on, bringing `new`:
/// with the store's texture of its name if it has one (no read), else a
/// texture of its own.
fn open_change(store: &mut Store, r: &mut Record, first: u32, new: (u32, u32)) {
    let shape = crate::texevents::handle_shape(&r.key, first);
    let name = r.range.content.filter(|_| !r.range.cpu_read).map(|c| Name { path: c.path, index: c.index, first });
    let found = match (&shape, name) {
        (Some(_), Some(name)) => store.find(name, &r.key, r.range.texinfo),
        _ => None,
    };
    let (hosted, found, found_hashes) = match found {
        Some((hosted, hashes)) => (Some(hosted), true, hashes),
        None => (shape.as_deref().and_then(Hosted::for_handle), false, None),
    };
    if shape.is_none() {
        premise(PLACE, || {
            format!(
                "the layout library knows no console layout of texinfo {:#x}'s description (class {:#x}): its levels \
                 are not uploaded",
                r.range.texinfo, r.range.class
            )
        });
    }
    let id = r.next_change;
    r.next_change += 1;
    r.target = first;
    r.changes.push_back(Change {
        id,
        first,
        new,
        shape,
        hosted,
        open: 0,
        issued: false,
        done: BTreeSet::new(),
        name,
        found,
        found_hashes,
        hashes: Hashes::new(),
    });
}

/// The levels of `r`'s description.
fn levels_of(r: &Record) -> u32 {
    crate::texevents::handle_shape(&r.key, 0).map_or(0, |s| s.layout().desc.mips)
}

/// A handle for `range`, with a host texture of its levels being filled: the
/// change is open until [`issued`]. Never 0.
pub fn hand_out(range: &Range) -> u64 {
    add(if range.kind == Kind::Whole { HANDED_WHOLE } else { HANDED_IN_PLACE }, 1);
    let key = crate::resource::placed_desc_key(&range.desc);
    if range.content.is_none() && !range.cpu_read {
        let texinfo = range.texinfo;
        premise(KEPT_UNNAMED, || format!("texinfo {texinfo:#x} handed out with no name: its textures are not kept"));
    }
    let mut record = Record {
        range: *range,
        key,
        shown: None,
        shown_name: None,
        shown_whole: false,
        shown_hashes: None,
        target: range.first,
        changes: VecDeque::new(),
        next_change: 0,
        cpu_slices: BTreeMap::new(),
        cpu_image: None,
        loaded: None,
    };
    let mips = levels_of(&record);
    with_mips(|m| {
        open_change(&mut m.store, &mut record, range.first, (range.first, mips.max(range.first)));
        insert(m, record)
    })
}

/// `record` under a handle of its own: [`HANDLE`] (no record's) when every
/// index is in use.
fn insert(m: &mut Mips, record: Record) -> u64 {
    let index = match m.free.pop_front() {
        Some(i) => i,
        None if m.slots.len() < 1 << INDEX_BITS => {
            m.slots.push(Slot { generation: 1, record: None });
            m.slots.len() as u32 - 1
        }
        None => {
            premise(UNKNOWN, || "every handle index is in use: a handle of no record is handed out".into());
            let_go(&mut m.store, &record);
            return HANDLE;
        }
    };
    let slot = &mut m.slots[index as usize];
    slot.record = Some(record);
    handle_of(index, slot.generation)
}

/// The record of a mip handle, or the premise its use breaks ([`record`]'s,
/// or [`OTHER_KIND`] for a loaded handle).
fn mip_record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record(m, handle).and_then(|r| if r.loaded.is_some() { Err(OTHER_KIND) } else { Ok(r) })
}

/// `handle`'s record goes and its index is free: a handle used from now on
/// names no record. Its registry entry leaves with it
/// (`crate::texevents::handle_released`, under the handles' lock: a change
/// that completes on a worker finds the record gone, and shows nothing at
/// the handle again).
fn free(m: &mut Mips, handle: u64) {
    let Some((index, _)) = parts(handle) else { return };
    let Some(slot) = m.slots.get_mut(index as usize) else { return };
    slot.record = None;
    slot.generation = slot.generation.wrapping_add(1).max(1);
    m.free.push_back(index);
    crate::texevents::handle_released(handle);
}

/// The in-place handle's level set becomes the levels from `first` on
/// (fewer than it holds: a growth, whose new levels' reads follow; more: a
/// drop, with no read). The change is open until [`issued`]; the handle
/// shows its levels as before until the change is complete. A change may be
/// opened while an earlier one of the handle still waits for its reads: they
/// complete in the order they were opened.
pub fn set_levels(handle: u64, first: u32) {
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            return premise(kind, || format!("set_levels({handle:#x}, {first})"));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        let before = r.target;
        add(if first < before { GROWN } else { SHRUNK }, 1);
        open_change(&mut m.store, r, first, (first, before.max(first)));
    });
}

/// Whether the front end makes the storage reads of the handle's open
/// change: not for one whose texture was found in the store (but with
/// [`kept_check`], which reads it to compare). A handle not known reads, as
/// before ([`read_into`] counts it).
pub fn wants_reads(handle: u64) -> bool {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => kept_check() || !r.changes.back().is_some_and(|c| !c.issued && c.found),
        Err(_) => true,
    })
}

/// The front end made no read of `len` bytes for a change answered from
/// the store (counted).
pub fn not_read(len: u64) {
    add(READS_SAVED, 1);
    add(READ_BYTES_SAVED, len);
    MINUTE.add(M_READS_SAVED, 1);
    MINUTE.add(M_READ_BYTES_SAVED, len);
}

/// The destination of one read of the handle's open change: real memory of
/// `len` bytes, for the bytes the title's memory held from `offset` (from
/// the value of the memory field) on. The title's read is issued with this
/// address; the bytes that land in it are this module's. Never null: for a
/// handle not known, or with no open change, the bytes are dropped when they
/// have landed (counted, said once).
pub fn read_into(handle: u64, offset: u64, len: u64) -> *mut u8 {
    if len == 0 {
        return std::ptr::NonNull::<u8>::dangling().as_ptr();
    }
    add(READS, 1);
    add(READ_BYTES, len);
    MINUTE.add(M_READS, 1);
    MINUTE.add(M_READ_BYTES, len);
    crate::frametrace::add(crate::frametrace::Count::LevelReads, 1);
    crate::frametrace::add(crate::frametrace::Count::LevelReadBytes, len);
    with_mips(|m| {
        let mut check = None;
        let change = match mip_record(m, handle) {
            Err(kind) => {
                premise(kind, || format!("read_into({handle:#x}, {offset:#x}, {len:#x})"));
                None
            }
            Ok(r) => {
                if offset.saturating_add(len) > r.range.size {
                    let size = r.range.size;
                    premise(PLACE, || {
                        format!("a read {offset:#x}+{len:#x} of handle {handle:#x} runs past its range of {size:#x} bytes")
                    });
                }
                let (key, kind, shifted) = (r.key, r.range.kind, r.range.shifted);
                match r.changes.back_mut().filter(|c| !c.issued) {
                    // A change answered from the store: read only for the
                    // check, which the change does not wait for.
                    Some(c) if c.found => {
                        if let (true, Some(name), Some(shape), Some(hosted)) =
                            (kept_check(), c.name, c.shape.clone(), c.hosted.clone())
                        {
                            check = Some(Box::new(Check {
                                name,
                                key,
                                kind,
                                shifted,
                                first: c.first,
                                new: c.new,
                                shape,
                                hosted,
                                expected: c.found_hashes.clone(),
                            }));
                        } else {
                            premise(KEPT_READ, || {
                                format!("read_into({handle:#x}, {offset:#x}, {len:#x}) of a change answered from the store")
                            });
                        }
                        None
                    }
                    Some(c) => {
                        c.open += 1;
                        Some(c.id)
                    }
                    None => {
                        premise(NO_CHANGE, || format!("read_into({handle:#x}, {offset:#x}, {len:#x}) with no change open"));
                        None
                    }
                }
            }
        };
        let memory = Memory::zeroed(len as usize);
        let at = memory.at;
        m.buffers.insert(
            at as usize,
            Buffer { handle, change, offset, memory, landed: BTreeMap::new(), covered: 0, failed: false, check },
        );
        BUFFERS.fetch_add(1, Relaxed);
        at
    })
}

/// Every read of the handle's open change has been asked for
/// ([`read_into`]): the change is complete when they have all landed, at
/// once if there is none.
pub fn issued(handle: u64) {
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            return premise(kind, || format!("issued({handle:#x})"));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        match r.changes.iter_mut().rev().find(|c| !c.issued) {
            Some(c) => c.issued = true,
            None => return premise(NO_CHANGE, || format!("issued({handle:#x}) with no change open")),
        }
        advance(&mut m.store, handle, r);
    });
}

/// Whether a read into the handle is still to land (the title's question
/// before it releases or drops: `tex_mip_release_ready_q`,
/// `tex_mip_drop_ready_q` are true when this is false).
pub fn reads_pending(handle: u64) -> bool {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => r.changes.iter().any(|c| c.open > 0),
        Err(kind) => {
            premise(kind, || format!("reads_pending({handle:#x})"));
            false
        }
    })
}

/// The handle is the title's no longer. Its texture is freed when no
/// submission in flight can read it and no slot shows it.
pub fn release(handle: u64) {
    with_mips(|m| {
        let pending = match mip_record(m, handle) {
            Ok(r) => r.changes.iter().any(|c| c.open > 0),
            Err(kind) => return premise(kind, || format!("release({handle:#x})")),
        };
        if pending {
            premise(UNLANDED, || format!("handle {handle:#x} released with reads still to land (dropped as they land)"));
        }
        add(RELEASED, 1);
        if let Ok(r) = record_in(&mut m.slots, handle) {
            let_go(&mut m.store, r);
        }
        free(m, handle);
    });
}

/// The store's textures `r` uses (its found changes', the one it shows) are
/// let go: those no other user holds are kept ([`Store::release`]).
fn let_go(store: &mut Store, r: &Record) {
    for c in r.changes.iter().filter(|c| c.found) {
        if let (Some(name), Some(hosted)) = (c.name, &c.hosted) {
            store.release(name, hosted);
        }
    }
    if let (Some(name), Some((_, _, hosted))) = (r.shown_name, &r.shown) {
        store.release(name, hosted);
    }
}

/// The title's view write for a texture whose memory field is a handle: the
/// arguments of the console's device method 0x230 as the title's view writer
/// built them (`resource` the texture's description, `desc` the view's, with
/// the handle where the address was: words 10 and 11), and the slot. The
/// slot is made at the next submission after the texture's copies; a handle
/// with no texture yet, or not known, gets a null slot.
///
/// # Safety
/// `resource` and `desc` are readable for the call; `slot` is a descriptor
/// slot the title owns, or 0.
pub unsafe extern "system" fn view(resource: *const [u32; 14], desc: *const [u32; 16], slot: u64) {
    if resource.is_null() || desc.is_null() {
        premise(UNKNOWN, || "a view of a handle with no description".into());
        return;
    }
    // SAFETY: the caller's descriptions.
    let (resource, desc) = unsafe { (resource.read_unaligned(), desc.read_unaligned()) };
    view_of(&resource, &desc, slot, false);
}

/// [`view`], also for device method 0x230 called with a handle
/// (`via_device`: a view writer the front end does not replace; counted).
pub(crate) fn view_of(resource: &[u32; 14], desc: &[u32; 16], slot: u64, via_device: bool) {
    let _zone = simone_tracy::zone_fine!("mips: a view of a handle");
    let handle = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    add(if via_device { VIEWS_DEVICE } else { VIEWS }, 1);
    let first = crate::resource::first_mip(desc);
    with_mips(|m| match record(m, handle) {
        Err(kind) => premise(kind, || format!("a view of {handle:#x} at slot {slot:#x}")),
        Ok(r) => {
            if crate::resource::placed_desc_key(resource) != r.key {
                let (texinfo, class) = (r.range.texinfo, r.range.class);
                premise(OTHER_DESC, || {
                    format!(
                        "a view of handle {handle:#x} (texinfo {texinfo:#x}, class {class:#x}) with description \
                         {resource:x?}, not the handle's {:x?}",
                        r.key
                    )
                });
            }
            // Levels below those shown that a change still on its way
            // brings: the title swapped them in before their reads landed.
            if let Some((shown, ..)) = r.shown
                && first < shown
                && r.changes.iter().any(|c| c.first <= first)
            {
                premise(UNLANDED, || {
                    format!("a view of handle {handle:#x} from level {first}, whose reads have not all landed (shown from {shown})")
                });
            }
        }
    });
    if slot != 0 {
        crate::descriptor::write_mip_view(slot, View::Placed(false, *resource, *desc));
    }
}


/// Where a storage request's destination `[at, at + len)` lies.
pub enum Destination {
    /// In title memory (none of this module's).
    Title,
    /// Inside a transient buffer ([`read_into`]): written there, in the
    /// memory the hold keeps until the request has ended ([`landed`]).
    Buffer(Hold),
    /// At a handle, or partly inside a buffer: no memory to write (counted,
    /// said once).
    Refused,
}

/// Where the storage queue writes a request's bytes, asked when the request
/// is enqueued and kept with it to its end (`simone_hle` dstorage
/// `enqueue_request`, `into_destination`, [`landed`]): from then on the
/// request names the memory, so a buffer's memory is held from then on.
pub fn destination(at: usize, len: usize) -> Destination {
    if is_handle(at as u64) {
        premise(OUTSIDE, || format!("a read names {at:#x}+{len:#x}: a handle, as its destination"));
        return Destination::Refused;
    }
    if BUFFERS.load(Relaxed) == 0 {
        return Destination::Title;
    }
    let end = at.saturating_add(len);
    let found = with_mips(|m| {
        let before = m.buffers.range(..=at).next_back().filter(|&(&a, b)| a + b.memory.len > at);
        let after = m.buffers.range(at..end).next().filter(|&(&a, _)| a > at);
        match (before, after) {
            (Some((&a, b)), None) if end <= a + b.memory.len => {
                Some(Destination::Buffer(Hold { memory: b.memory.clone(), from: at - a, len }))
            }
            (None, None) => Some(Destination::Title),
            _ => None,
        }
    });
    found.unwrap_or_else(|| {
        premise(OUTSIDE, || format!("a read into {at:#x}+{len:#x} runs past a mip handle's buffer"));
        Destination::Refused
    })
}

/// Adds `[from, to)` to `landed` (a buffer's pieces landed: disjoint ranges,
/// start to end), joined with those it meets or touches: the bytes it adds
/// to those covered, and whether it meets bytes already landed.
fn cover(landed: &mut BTreeMap<usize, usize>, from: usize, to: usize) -> (usize, bool) {
    let joined: Vec<(usize, usize)> =
        landed.range(..=to).rev().take_while(|&(_, &end)| end >= from).map(|(&s, &e)| (s, e)).collect();
    let (mut start, mut end, mut before, mut twice) = (from, to, 0, false);
    for (s, e) in joined {
        landed.remove(&s);
        twice |= s < to && e > from;
        before += e - s;
        start = start.min(s);
        end = end.max(e);
    }
    landed.insert(start, end);
    (end - start - before, twice)
}

/// A storage request into `into` ended, `ok` or failed (`simone_hle`
/// dstorage, on the worker, before the status entry after it is written).
/// If that lies in a transient buffer, the bytes it names are landed; the
/// buffer whose every byte has then landed is detiled here and its uploads
/// queued, and the changes this completes are completed here. The request's
/// hold on the buffer's memory goes at the end.
pub fn landed(into: Destination, ok: bool) {
    let Destination::Buffer(hold) = into else { return };
    if hold.len == 0 {
        return;
    }
    // The buffer, once all its bytes have landed, with what its change
    // needs for the detiling (or, a read for the check, the found texture).
    enum Work {
        Change { id: u64, shape: Arc<Shape>, hosted: Arc<Hosted>, new: (u32, u32), cpu: bool, image: Image, origin: (Kind, bool) },
        Check(Box<Check>, Image),
    }
    type Image = Option<(Option<simone_formats::texture::Layout>, u32)>;
    let complete = with_mips(|m| {
        // The hold keeps the memory, so no other buffer starts at its
        // address: the entry there, if any, is the hold's buffer. None: every
        // byte of it had landed before, all this request's among them.
        let start = hold.memory.at as usize;
        let (from, len) = (hold.from, hold.len);
        let Some(b) = m.buffers.get_mut(&start) else {
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of a buffer at {start:#x} landed after all its bytes had")
            });
            return None;
        };
        let size = b.memory.len;
        if from + len > size {
            // (Not by `destination`, which refuses it: its bytes are not
            // counted.)
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} runs past it")
            });
            return None;
        }
        let (added, twice) = cover(&mut b.landed, from, from + len);
        b.covered += added;
        b.failed |= !ok;
        if twice {
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!(
                    "a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} brings bytes \
                     that had landed (requests that overlap): counted once"
                )
            });
        }
        if b.covered < size {
            return None;
        }
        let mut b = m.buffers.remove(&start)?;
        BUFFERS.fetch_sub(1, Relaxed);
        let handle = b.handle;
        if b.failed {
            premise(UNLANDED, || format!("a read into handle {handle:#x}'s buffer failed: its levels are not uploaded"));
        }
        // A read for the check alone: compared whether the handle lives or
        // not, with no change to wait for it.
        if let Some(check) = b.check.take() {
            if b.failed {
                return None;
            }
            let image = (check.shifted && check.first > 0).then(|| (shifted_layout(&check.key, check.first), check.first));
            return Some((b, Work::Check(check, image)));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return None };
        let id = b.change?;
        let cpu = r.range.cpu_read;
        let origin = (r.range.kind, r.range.shifted);
        let c = r.changes.iter_mut().find(|c| c.id == id)?;
        if let (Some(shape), Some(hosted), false) = (c.shape.clone(), c.hosted.clone(), b.failed) {
            let image = (r.range.shifted && c.first > 0).then(|| (shifted_layout(&r.key, c.first), c.first));
            return Some((b, Work::Change { id, shape, hosted, new: c.new, cpu, image, origin }));
        }
        // (Nothing to detile: the change goes on without it.)
        c.open -= 1;
        advance(&mut m.store, handle, r);
        None
    });
    let Some((b, work)) = complete else { return };
    let handle = b.handle;
    let shifted_image = |image: Image| match image {
        Some((Some(layout), first)) => Some((layout, first)),
        Some((None, first)) => {
            premise(PLACE, || {
                format!(
                    "the layout library knows no console layout of handle {handle:#x}'s description shifted to level \
                     {first}: its read is detiled by the full one"
                )
            });
            None
        }
        None => None,
    };
    // SAFETY: every byte of it has landed.
    let bytes = unsafe { b.memory.bytes() };
    let (id, d, shape, new, origin) = match work {
        Work::Check(check, image) => {
            let image = shifted_image(image);
            let d = detile(&check.shape, &check.hosted, check.new, b.offset, bytes, false, image.as_ref(), DETILED_BYTES, true);
            // (Its upload is not queued: the found texture stays as it is.)
            compare(&check, handle, &d.hashes);
            return;
        }
        Work::Change { id, shape, hosted, new, cpu, image, origin } => {
            let image = shifted_image(image);
            let d = detile(&shape, &hosted, new, b.offset, bytes, cpu, image.as_ref(), DETILED_BYTES, kept_check());
            // The texture its upload goes into, here on the worker and
            // with no lock held, where the drain would make it on the
            // submitting thread ([`early`]).
            if d.upload.is_some() {
                make_early(&hosted);
            }
            (id, d, shape, new, origin)
        }
    };
    if d.misplaced {
        let (offset, size) = (b.offset, b.memory.len);
        premise(PLACE, || {
            format!(
                "a read {offset:#x}+{size:#x} of handle {handle:#x} does not hold whole the levels {}..{} it brings where \
                 the layout puts them (size {:#x}, slice size {:#x}, {} slices, {:?}, thick {}, {} samples): what it \
                 does not hold whole is not uploaded",
                new.0,
                new.1,
                shape.layout().size,
                shape.layout().slice_size,
                shape.layout().slices,
                shape.layout().desc.dimension,
                shape.layout().thick,
                shape.layout().desc.samples,
            )
        });
    }
    // The buffer goes here, its bytes in upload memory: the map's reference
    // to its memory with it, which the memory outlives while a request still
    // holds it.
    drop(b);
    with_mips(|m| {
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        // Queued under the handles' lock, before a completion it allows.
        if let Some(upload) = d.upload {
            queue([upload]);
        }
        for (slice, image) in d.cpu {
            r.cpu_slices.insert(slice, image);
        }
        if r.range.cpu_read && r.cpu_image.is_none() {
            r.cpu_image = cpu_image_of(r, &shape);
        }
        let Some(c) = r.changes.iter_mut().find(|c| c.id == id) else { return };
        c.done.extend(d.done);
        c.hashes.extend(d.hashes.into_iter().map(|(piece, hash)| (piece, (hash, origin.0, origin.1))));
        c.open -= 1;
        advance(&mut m.store, handle, r);
    });
}

/// `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`.
const PLACEMENT: u64 = 512;

/// What a buffer's detiling made.
struct Detiled {
    upload: Option<Op>,
    /// The upload memory's mapping, from the start of its buffer (the
    /// footprints' offsets are from there): null with no upload.
    base: *const u8,
    /// The pieces detiled, (level, slice).
    done: Vec<(u32, u32)>,
    /// A level the change brings lies partly in the buffer, or none whole.
    misplaced: bool,
    /// Level 0's slices as plain images, for [`cpu_image`].
    cpu: Vec<(u32, Vec<u8>)>,
    /// Asked for ([`kept_check`]): a hash of each piece detiled, (level,
    /// slice).
    hashes: Vec<((u32, u32), u64)>,
}

/// A hash of a piece detiled into upload memory at `data` (its footprint's
/// offset from there): the bytes of its rows, not the rows' padding.
///
/// # Safety
/// `data` holds the footprint.
unsafe fn piece_hash(data: *const u8, f: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT, rows: u32, row_bytes: u64) -> u64 {
    let mut h = blake3::Hasher::new();
    let (rows, pitch) = (rows as usize, f.Footprint.RowPitch as usize);
    for row in 0..f.Footprint.Depth as usize * rows {
        // SAFETY: the caller's.
        h.update(unsafe { std::slice::from_raw_parts(data.add(f.Offset as usize + row * pitch), row_bytes as usize) });
    }
    let bytes = h.finalize();
    u64::from_le_bytes(bytes.as_bytes()[..8].try_into().expect("eight bytes"))
}

/// The console layout of the description `key` shifted to start at level
/// `first`, as the title shifts it (`desc_rewrite_texture_srv_mip_range`
/// 0x144ECC6C6: the width and the height shifted right by `first`, `first`
/// levels fewer).
fn shifted_layout(key: &[u32; 14], first: u32) -> Option<simone_formats::texture::Layout> {
    let mut k = *key;
    let width = ((u64::from(k[5]) << 32) | u64::from(k[4])) >> (first & 0x3F);
    k[4] = width as u32;
    k[5] = (width >> 32) as u32;
    k[6] >>= first & 0x1F;
    let levels = ((k[7] >> 16) as u16).wrapping_sub(first as u16);
    k[7] = (k[7] & 0xFFFF) | (u32::from(levels) << 16);
    crate::resource::placed_layout(&k)
}

/// Where the layout puts level `level` of slice `slice` in the range's
/// image: `[start, end)`.
fn place(layout: &simone_formats::texture::Layout, level: u32, slice: u32) -> (u64, u64) {
    let m = &layout.mips[level as usize];
    let start = u64::from(slice) * layout.slice_size + m.offset;
    let extent = match m.tail {
        Some(_) => layout.alignment,
        None => u64::from(m.pitch) * u64::from(m.rows) * u64::from(layout.desc.element_bytes),
    };
    (start, start + extent)
}

/// The subresource of `hosted` (of `shape`) that holds title level `level`
/// of slice `slice`, if it holds it.
fn subresource(shape: &Shape, hosted: &Hosted, level: u32, slice: u32) -> Option<u32> {
    let (base, held) = shape.levels();
    if level < held.max(base) {
        return None;
    }
    let d = hosted.desc();
    let mips = u32::from(d.MipLevels).max(1);
    let slices = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    (level - base < mips && slice < slices).then_some(slice * mips + level - base)
}

/// The footprint of subresource `sub` of a texture of description `d`, its
/// rows, the bytes of a row with no padding, and its bytes.
fn footprint(d: &D3D12_RESOURCE_DESC, sub: u32) -> Option<(D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64, u64)> {
    let host = crate::host::host()?;
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let (mut rows, mut row_bytes, mut bytes) = (0u32, 0u64, 0u64);
    // SAFETY: outputs for one subresource.
    unsafe {
        host.device.GetCopyableFootprints(
            d,
            sub,
            1,
            0,
            Some(&mut footprint),
            Some(&mut rows),
            Some(&mut row_bytes),
            Some(&mut bytes),
        );
    }
    (bytes != u64::MAX && bytes > 0).then_some((footprint, rows, row_bytes, bytes))
}

/// `layout` with the levels `pieces` names of slice `slice` placed where they
/// lie in a buffer that holds the range's image from `offset`, `len` bytes:
/// one slice of the buffer's size, those levels at their offsets in it (the
/// others at 0, never detiled from it). Its detiling of a level reads the
/// level's bytes where the full layout's would read them in the image.
fn relocated(
    layout: &simone_formats::texture::Layout,
    slice: u32,
    offset: u64,
    len: u64,
    pieces: &[(u32, u32)],
    shift: u32,
) -> simone_formats::texture::Layout {
    let mut r = layout.clone();
    r.slices = 1;
    r.slice_size = len;
    r.size = len;
    for (level, m) in r.mips.iter_mut().enumerate() {
        m.offset = if pieces.contains(&(level as u32 + shift, slice)) { place(layout, level as u32, slice).0 - offset } else { 0 };
    }
    r
}

/// Detiles the levels of `new` whose bytes lie whole in a buffer holding the
/// range's image from `offset` (`bytes`) into upload memory, as uploads into
/// `hosted`, of `shape`. A buffer that holds the whole image is detiled by
/// the layout as it is, whatever its kind (a volume's one level set, read
/// whole). A buffer that holds a part of it is cut by the levels' places,
/// for which the layout's slices must be the title's: one after the other,
/// every level of a slice in it (not 3D, thick or several samples).
///
/// `image`: the layout the range's bytes are in and the title level its
/// level 0 is, where that is not the texture's own ([`Range::shifted`]).
/// The bytes detiled are counted in `count`. With `hashes`, each piece
/// detiled is hashed ([`Detiled::hashes`]).
#[allow(clippy::too_many_arguments)]
fn detile(
    shape: &Shape,
    hosted: &Arc<Hosted>,
    new: (u32, u32),
    offset: u64,
    bytes: &[u8],
    cpu: bool,
    image: Option<&(simone_formats::texture::Layout, u32)>,
    count: usize,
    hashes: bool,
) -> Detiled {
    let _zone = simone_tracy::zone!("mips: detile a read");
    let mut d = Detiled {
        upload: None,
        base: std::ptr::null(),
        done: Vec::new(),
        misplaced: false,
        cpu: Vec::new(),
        hashes: Vec::new(),
    };
    let (layout, shift) = match image {
        Some((layout, shift)) => (layout, *shift),
        None => (shape.layout(), 0),
    };
    let three_d = layout.desc.dimension == simone_formats::texture::Dimension::Tex3d;
    let len = bytes.len() as u64;
    let end = offset + len;
    let whole = offset == 0 && len >= layout.size;
    if !whole && (layout.thick || three_d || layout.desc.samples != 1) {
        d.misplaced = true;
        return d;
    }
    let slices = if three_d { 1 } else { layout.slices };
    let mut pieces = Vec::new();
    for level in new.0.max(shift)..new.1.min(layout.desc.mips + shift) {
        for slice in 0..slices {
            if whole {
                pieces.push((level, slice));
                continue;
            }
            let (a, b) = place(layout, level - shift, slice);
            if a >= offset && b <= end {
                pieces.push((level, slice));
            } else if a < end && b > offset {
                d.misplaced = true;
            }
        }
    }
    if pieces.is_empty() {
        d.misplaced = true;
        return d;
    }
    // Each piece's footprint in the upload memory, from its start.
    let mut parts = Vec::with_capacity(pieces.len());
    let mut total = 0u64;
    for &(level, slice) in &pieces {
        let Some(sub) = subresource(shape, hosted, level, slice) else {
            d.misplaced = true;
            continue;
        };
        let Some((mut f, rows, row_bytes, n)) = footprint(hosted.desc(), sub) else {
            d.misplaced = true;
            continue;
        };
        total = total.next_multiple_of(PLACEMENT);
        f.Offset = total;
        total += n;
        parts.push((level, slice, sub, f, rows, row_bytes));
    }
    if parts.is_empty() {
        return d;
    }
    let Some((buffer, at, data)) = crate::texevents::upload_memory(total) else {
        add(NO_UPLOAD, 1);
        return d;
    };
    let mut copies = Vec::with_capacity(parts.len());
    let slices: BTreeSet<u32> = parts.iter().map(|p| p.1).collect();
    for slice in slices {
        // (The title's slice in the layout as it is; the one slice of a
        // relocated one.)
        // Whole reads already use the full layout. Borrow it instead of
        // cloning its mip metadata once per array/cube slice.
        let relocated_layout;
        let (r, in_layout) = if whole {
            (layout, slice)
        } else {
            relocated_layout = relocated(layout, slice, offset, len, &pieces, shift);
            (&relocated_layout, 0)
        };
        let these: Vec<&(u32, u32, u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64)> =
            parts.iter().filter(|p| p.1 == slice).collect();
        let detile_parts: Vec<crate::texture::Part> = these
            .iter()
            .map(|&&(mip, _, _, footprint, rows, _)| crate::texture::Part { mip: mip - shift, slice: in_layout, footprint, rows })
            .collect();
        if !crate::texture::detile_into(r, bytes, data, &detile_parts) {
            add(NOT_DETILED, 1);
            continue;
        }
        for &&(level, slice, sub, f, rows, row_bytes) in &these {
            d.done.push((level, slice));
            if hashes {
                // SAFETY: the upload memory holds the footprint, written by
                // the detiling just now.
                d.hashes.push(((level, slice), unsafe { piece_hash(data, &f, rows, row_bytes) }));
            }
            let piece =
                u64::from(f.Footprint.RowPitch) * u64::from(rows) * u64::from(f.Footprint.Depth);
            add(count, piece);
            MINUTE.add(M_UPLOAD_BYTES, piece);
            crate::frametrace::add(crate::frametrace::Count::UploadBytes, piece);
            let mut f = f;
            f.Offset += at;
            copies.push((sub, f));
        }
        // The title's CPU reads level 0: a plain image of it, tight rows.
        if cpu && these.iter().any(|p| p.0 == 0) {
            let m = &layout.mips[0];
            let row_bytes = m.width as usize * layout.desc.element_bytes as usize;
            let mut image = vec![0u8; row_bytes * m.height as usize];
            let slice_bytes = image.len();
            if r.detile(bytes, 0, in_layout, &mut image, row_bytes, slice_bytes).is_ok() {
                d.cpu.push((slice, image));
            }
        }
    }
    if !copies.is_empty() {
        d.upload = Some(Op::Upload { into: hosted.clone(), buffer, copies });
        d.base = data.wrapping_sub(at as usize).cast_const();
    }
    d
}

/// The plain image of level 0 of `r` (of `shape`'s layout), once each of its
/// slices was detiled.
fn cpu_image_of(r: &mut Record, shape: &Shape) -> Option<CpuImage> {
    let layout = shape.layout();
    if (r.cpu_slices.len() as u32) < layout.slices {
        return None;
    }
    let m = layout.mips.first()?;
    let slices = std::mem::take(&mut r.cpu_slices);
    let bytes: Vec<u8> = slices.into_values().flatten().collect();
    Some(CpuImage {
        bytes: bytes.into(),
        width: layout.desc.width,
        height: layout.desc.height,
        depth: layout.slices,
        row_bytes: m.width * layout.desc.element_bytes,
        rows: m.height,
    })
}

/// Completes `r`'s changes that are complete, oldest first: each only once
/// the one before it is.
fn advance(store: &mut Store, handle: u64, r: &mut Record) {
    while r.changes.front().is_some_and(|c| c.issued && c.open == 0) {
        let Some(c) = r.changes.pop_front() else { break };
        complete(store, handle, r, c);
    }
}

/// The change `c` of `handle` is complete: the levels it keeps are copied on
/// the card from the texture the handle shows into its own, which the
/// handle shows from now on, and the drain makes the slots showing the
/// handle again after those copies. Its texture enters the store if it
/// holds every piece of its levels; the texture shown before is let go
/// ([`Store::release`]). A change found in the store shows its texture with
/// no copy (module comment, "Kept textures": the order).
fn complete(store: &mut Store, handle: u64, r: &mut Record, c: Change) {
    let (Some(shape), Some(hosted)) = (c.shape, c.hosted) else { return };
    if c.found {
        let Some(name) = c.name else { return };
        // The texture it shows already: the change's hold is let go.
        if r.shown.as_ref().is_some_and(|(_, _, h)| Arc::ptr_eq(h, &hosted)) {
            store.release(name, &hosted);
            return;
        }
        exchange(handle, r, c.first, shape.clone(), hosted.clone(), Vec::new());
        if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
            store.release(old_name, old);
        }
        r.shown = Some((c.first, shape, hosted));
        (r.shown_name, r.shown_whole, r.shown_hashes) = (Some(name), true, c.found_hashes);
        return;
    }
    let layout = shape.layout();
    let slices = if layout.desc.dimension == simone_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
    let missing = (c.new.0..c.new.1.min(layout.desc.mips))
        .flat_map(|level| (0..slices).map(move |slice| (level, slice)))
        .filter(|p| !c.done.contains(p))
        .count();
    if missing > 0 {
        premise(PLACE, || {
            format!(
                "handle {handle:#x}: {missing} of the (level, slice) pieces of levels {}..{} it brings were in no read \
                 whole: not uploaded",
                c.new.0, c.new.1
            )
        });
    }
    // The levels it holds already, with nothing brought: no change.
    if c.new.0 == c.new.1 && r.shown.as_ref().is_some_and(|(first, ..)| *first == c.first) {
        return;
    }
    // Whether it will hold every piece of its levels, and their hashes.
    let mut whole = missing == 0;
    let mut hashes = c.hashes;
    let mut ops = Vec::new();
    let kept: Vec<u32> = (c.first..layout.desc.mips).filter(|l| !(c.new.0..c.new.1).contains(l)).collect();
    if !kept.is_empty() {
        match &r.shown {
            Some((_, old_shape, old)) => {
                whole &= r.shown_whole;
                let mut subresources = Vec::new();
                let mut lacking = 0;
                let mut bytes = 0;
                for &level in &kept {
                    for slice in 0..slices {
                        match (subresource(old_shape, old, level, slice), subresource(&shape, &hosted, level, slice)) {
                            (Some(from), Some(to)) => {
                                subresources.push((from, to));
                                bytes += footprint(hosted.desc(), to).map_or(0, |f| f.3);
                                if let Some(&h) = r.shown_hashes.as_ref().and_then(|h| h.get(&(level, slice))) {
                                    hashes.insert((level, slice), h);
                                }
                            }
                            _ => lacking += 1,
                        }
                    }
                }
                if lacking > 0 {
                    whole = false;
                    premise(PLACE, || format!("handle {handle:#x}: {lacking} pieces of the levels it keeps are not in its texture"));
                }
                add(CARD_COPIES, subresources.len() as u64);
                add(CARD_BYTES, bytes);
                if !subresources.is_empty() {
                    ops.push(Op::Copy { from: old.clone(), into: hosted.clone(), subresources });
                }
            }
            None => {
                whole = false;
                premise(PLACE, || {
                    format!("handle {handle:#x} keeps levels {kept:?} it never held (its first change brought none): not uploaded")
                });
            }
        }
    }
    exchange(handle, r, c.first, shape.clone(), hosted.clone(), ops);
    let hashes = kept_check().then(|| Arc::new(hashes));
    let indexed = match c.name {
        Some(name) if whole => store.enter(name, r.key, &hosted, hashes.clone()).then_some(name),
        _ => None,
    };
    if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
        store.release(old_name, old);
    }
    r.shown = Some((c.first, shape, hosted));
    (r.shown_name, r.shown_whole, r.shown_hashes) = (indexed, whole, hashes);
}

/// `hosted` (of `shape`, from title level `first`) is `handle`'s texture
/// from now on, after `ops`: the registry's entry and the ops under the
/// queue's lock, so a drain takes both or neither (its making of the
/// handle's slots finds the new entry). A texture no drain has sent waits
/// behind the handle's entry until the drain that takes these ops has
/// sent them (`crate::texevents::handle_shows`, `handle_sent`): that drain
/// finds it waiting, as the registry has it before the ops are queued.
fn exchange(handle: u64, r: &Record, first: u32, shape: Arc<Shape>, hosted: Arc<Hosted>, mut ops: Vec<Op>) {
    ops.push(Op::Shows { handle, hosted: hosted.clone() });
    add(EXCHANGED, 1);
    let mut queued = OPS.lock().unwrap_or_else(|e| e.into_inner());
    crate::texevents::handle_shows(handle, r.key, first, shape, hosted);
    queued.extend(ops);
}

/// A plain image of a texture's level ([`cpu_image`]: level 0;
/// [`level_image`]: the level asked for): tight rows (of blocks for a
/// block-compressed format), slices in order.
#[derive(Clone, Debug)]
pub struct CpuImage {
    pub bytes: std::sync::Arc<[u8]>,
    /// The level's width and height in texels, and its depth (a volume's)
    /// or slices.
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// The bytes of one row (of blocks) in `bytes`, and the rows of a slice.
    pub row_bytes: u32,
    pub rows: u32,
}

/// The plain image of level 0 kept for a handle handed out with
/// [`Range::cpu_read`]; none while level 0 has not been detiled for it.
pub fn cpu_image(handle: u64) -> Option<CpuImage> {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => r.cpu_image.clone(),
        Err(kind) => {
            premise(kind, || format!("cpu_image({handle:#x})"));
            None
        }
    })
}

// ---------------------------------------------------------------------------
// Kept textures (module comment).

/// Frames after a drop when its bytes are taken to be free space of the
/// heaps by the allocator's own count: the slots that showed the texture keep it for up to
/// `crate::texevents`' two frames of linger, and its memory goes when the
/// submissions running at the drop have finished (`crate::host::retire`).
const GOING_FRAMES: u64 = 3;

/// Frames after a heap was chosen to be emptied when its bytes are taken to
/// be on their way back to the system (module comment, "The limit, by
/// heap"): its textures go as above, the allocator then destroys the heap,
/// and the system's count of the card's memory in use follows that.
const RETURN_FRAMES: u64 = 30;

/// A texture of the store.
struct Stored {
    hosted: Arc<Hosted>,
    /// The description it is of: a name found with another is not taken.
    key: [u32; 14],
    /// The handles that show it and the open changes that took it; none:
    /// kept, at `since` in [`Store::kept`], of `bytes`.
    users: u32,
    since: u64,
    bytes: u64,
    /// With [`kept_check`]: its pieces' hashes.
    hashes: Option<Arc<Hashes>>,
}

/// Every complete mip texture on the card by its name (module comment,
/// "Kept textures"). Under the handles' lock.
#[derive(Default)]
struct Store {
    by_name: HashMap<Name, Stored>,
    /// The kept side, least recently kept first: by when, the name.
    kept: BTreeMap<u64, Name>,
    tick: u64,
    kept_bytes: u64,
    /// Bytes dropped that the system may count still: submissions started
    /// and the frame at the drop, the bytes.
    going: VecDeque<(u64, u64, u64)>,
    /// The kept side by heap: the heap (`crate::texheap::Place::heap`) and
    /// when it was kept ([`Store::kept`]'s key), of the kept textures that
    /// lie in a heap of the heaps' account.
    kept_at: BTreeSet<(u64, u64)>,
    /// Heaps chosen to be emptied whose bytes the system may count still:
    /// the frame at the choice, a heap's bytes ([`RETURN_FRAMES`]).
    returning: VecDeque<(u64, u64)>,
    /// The frame of the last look at the card's memory ([`Store::trim`]).
    looked: u64,
}

/// Which shown textures are moved to empty a heap (module comment, "Moved
/// textures").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Moves {
    /// None (`SIMONE_HEAP_MOVE=0`).
    Off,
    /// Those of mip handles (`SIMONE_HEAP_MOVE=mip`).
    Mip,
    /// Those of mip handles and of loaded handles (not set, or any other
    /// value).
    All,
}

/// `SIMONE_HEAP_MOVE` as the run has it.
fn moves_asked(value: Option<&str>) -> Moves {
    match value.map(str::trim) {
        Some("0") => Moves::Off,
        Some("mip") => Moves::Mip,
        _ => Moves::All,
    }
}

/// [`moves_asked`] of this run, read once.
fn moves() -> Moves {
    static MOVES: std::sync::OnceLock<Moves> = std::sync::OnceLock::new();
    *MOVES.get_or_init(|| {
        let moves = moves_asked(std::env::var("SIMONE_HEAP_MOVE").ok().as_deref());
        match moves {
            Moves::Off => tracing::info!(
                "mip textures: no shown texture is moved to empty a heap (SIMONE_HEAP_MOVE=0)"
            ),
            Moves::Mip => tracing::info!(
                "mip textures: no loaded handle's texture is moved to empty a heap \
                 (SIMONE_HEAP_MOVE=mip)"
            ),
            Moves::All => {}
        }
        moves
    })
}

/// Whether shown textures are moved to empty heaps in this run: with the
/// rule by heap, and not `SIMONE_HEAP_MOVE=0`. The heaps' rules against
/// heaps that go and come hold with it (`crate::texheap`).
pub(crate) fn heap_moves() -> bool {
    kept_by_heap() && moves() != Moves::Off
}

/// What the mover moves in this run, for its minute line.
pub(crate) fn moves_said() -> &'static str {
    match (heap_moves(), moves()) {
        (false, _) => "off",
        (true, Moves::Mip) => "on for mip handles only",
        (true, _) => "on",
    }
}

/// The bytes of heaps the budget asks back of the mover now, for its minute
/// line.
pub(crate) fn heaps_wanted() -> u64 {
    MOVE_WANTED.load(Relaxed)
}

/// `SIMONE_KEPT_BY_HEAP=0`: the kept textures are dropped by the rule before
/// the one by heap (module comment, "The limit"). Read once.
fn kept_by_heap() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("SIMONE_KEPT_BY_HEAP").is_none_or(|v| v != "0");
        if !on {
            tracing::info!("kept mip levels: dropped least recently kept first, whatever their heaps (SIMONE_KEPT_BY_HEAP=0)");
        }
        on
    })
}

/// What a look at the card's memory asks of the kept textures (module
/// comment, "The limit, by heap"), with `used` bytes of the card in use
/// against `target`, the budget's `reserve` and heaps of `block` bytes: the
/// bytes of heaps to give back to the system, and the free space the heaps
/// are to have. Not `by_heap` (`SIMONE_KEPT_BY_HEAP=0`): no heap is asked
/// back, and the free space is not bounded by the reserve.
fn asked_of_kept(used: u64, target: u64, reserve: u64, block: u64, by_heap: bool) -> (u64, u64) {
    let free = (used + reserve).saturating_sub(target);
    if !by_heap {
        return (0, free);
    }
    // Past the target, down to a heap's size under it: a heap may be made
    // again only from there (`crate::cardmem::may_grow`), so heaps are not
    // given back and made in turn at the target.
    let back = if used > target {
        used + block - target
    } else {
        0
    };
    (back, free.min(reserve))
}

/// The heaps to empty for `back` bytes to go back to the system, with
/// `returning` bytes on their way already: the first of `heaps` (those a
/// drop of kept textures empties, the cheapest first: (heap, kept bytes)),
/// each for `block` bytes, as few as cover what is asked.
fn heaps_to_empty(heaps: &[(u64, u64)], block: u64, back: u64, returning: u64) -> &[(u64, u64)] {
    let short = back.saturating_sub(returning);
    let count = (short.div_ceil(block.max(1)) as usize).min(heaps.len());
    &heaps[..count]
}

impl Store {
    /// The texture of `name` for a change of a handle of description `key`
    /// (texinfo `texinfo`, for the premise), now one of its users, with its
    /// hashes; none: not on the card (counted).
    fn find(&mut self, name: Name, key: &[u32; 14], texinfo: usize) -> Option<(Arc<Hosted>, Option<Arc<Hashes>>)> {
        let Some(s) = self.by_name.get_mut(&name) else {
            add(NOT_FOUND, 1);
            MINUTE.add(M_NOT_FOUND, 1);
            return None;
        };
        if s.key != *key {
            let other = s.key;
            premise(KEPT_OTHER_DESC, || {
                format!("{name:?} (texinfo {texinfo:#x}) asked for with description {key:x?}; the store's is of {other:x?}")
            });
            add(NOT_FOUND, 1);
            MINUTE.add(M_NOT_FOUND, 1);
            return None;
        }
        if s.hosted.unmade() {
            add(NOT_FOUND, 1);
            MINUTE.add(M_NOT_FOUND, 1);
            return None;
        }
        let was_kept = (s.users == 0).then(|| (s.since, s.bytes, s.hosted.place()));
        s.users += 1;
        let found = (s.hosted.clone(), s.hashes.clone());
        if let Some((since, bytes, place)) = was_kept {
            self.unkeep(since, bytes, place);
            add(FROM_KEPT, 1);
            MINUTE.add(M_FROM_KEPT, 1);
        } else {
            add(FROM_SHOWN, 1);
            MINUTE.add(M_FROM_SHOWN, 1);
        }
        Some(found)
    }

    /// The texture kept at `since`, of `bytes` at `place`, leaves the kept
    /// side (shown again, replaced or dropped): the kept side's counts and
    /// the heaps' account.
    fn unkeep(&mut self, since: u64, bytes: u64, place: Option<crate::texheap::Place>) {
        self.kept.remove(&since);
        self.kept_bytes = self.kept_bytes.saturating_sub(bytes);
        if let Some(place) = place {
            self.kept_at.remove(&(place.heap, since));
            crate::texheap::unkept(place, bytes);
        }
    }

    /// `hosted`, a complete texture of `name` that a handle shows from now
    /// on, made by a change that was not found: the store's, with that
    /// handle its user, unless a texture of the name has users already (it
    /// was read again while another was on its way: shown, not indexed). A
    /// kept one of the name is dropped for it.
    fn enter(&mut self, name: Name, key: [u32; 14], hosted: &Arc<Hosted>, hashes: Option<Arc<Hashes>>) -> bool {
        if let Some(s) = self.by_name.get(&name) {
            if s.users > 0 {
                add(NOT_INDEXED, 1);
                return false;
            }
            let (since, bytes, place) = (s.since, s.bytes, s.hosted.place());
            self.unkeep(since, bytes, place);
            add(SUPERSEDED, 1);
        }
        self.by_name.insert(name, Stored { hosted: hosted.clone(), key, users: 1, since: 0, bytes: 0, hashes });
        true
    }

    /// One user of `name`'s texture `hosted` lets it go (a handle released,
    /// another texture shown in its place, a found change discarded). With
    /// none left it is kept, if the host made it; else it leaves the store.
    fn release(&mut self, name: Name, hosted: &Arc<Hosted>) {
        let Some(s) = self.by_name.get_mut(&name).filter(|s| Arc::ptr_eq(&s.hosted, hosted)) else { return };
        s.users = s.users.saturating_sub(1);
        if s.users > 0 {
            return;
        }
        let Some(bytes) = s.hosted.bytes() else {
            self.by_name.remove(&name);
            return;
        };
        self.tick += 1;
        (s.since, s.bytes) = (self.tick, bytes);
        self.kept.insert(self.tick, name);
        self.kept_bytes += bytes;
        if let Some(place) = s.hosted.place() {
            self.kept_at.insert((place.heap, self.tick));
            crate::texheap::kept(place, bytes);
        }
        add(KEPT_ENTERED, 1);
        self.trim();
    }

    /// Drops kept textures for the card's budget (module comment, "The
    /// limit, by heap"): those of heaps that hold nothing else, for the
    /// heaps to go back to the system, while the use is at the target; then
    /// the least recently kept first, until the host textures' heaps have
    /// the free space the budget asks for (the bytes dropped whose textures
    /// may not have gone yet count as free). With no budget reported,
    /// nothing is kept. Looked at once a frame, at the first call of it: a
    /// frame keeps tens of textures and sends tens of submissions. A look
    /// that asks for a heap back passes once over the heaps' account (tens
    /// of heaps); a look that asks for none costs what it did.
    fn trim(&mut self) {
        // (With nothing kept the look is still made where shown textures
        // may be moved: the heaps asked back are the mover's then.)
        let moves = heap_moves();
        if self.kept.is_empty() && !moves {
            return;
        }
        let frame = crate::frame::current();
        if self.looked == frame {
            return;
        }
        self.looked = frame;
        let Some(f) = crate::cardmem::figures() else {
            if !self.kept.is_empty() {
                premise(KEPT_NO_BUDGET, || {
                    "the system reports no budget for the card's memory: nothing is kept".into()
                });
                while self.drop_oldest(frame).is_some() {}
            }
            return;
        };
        let finished = crate::host::finished();
        self.going.retain(|&(started, at, _)| finished < started || frame < at + GOING_FRAMES);
        // `SIMONE_KEPT_MIPS_MB`: no more than that kept, whatever the heaps'
        // free space says (it counts every pool's holes, which a texture of
        // another size does not fit: #889).
        if let Some(cap) = kept_cap() {
            while self.kept_bytes > cap {
                if self.drop_oldest(frame).is_none() {
                    break;
                }
            }
        }
        let going: u64 = self.going.iter().map(|g| g.2).sum();
        let block = crate::texheap::block();
        let (back, asked) = asked_of_kept(f.used, f.target(), f.reserve(), block, kept_by_heap());
        self.returning.retain(|&(at, _)| frame < at + RETURN_FRAMES);
        let mut returning: u64 = self.returning.iter().map(|r| r.1).sum();
        if back > returning && !self.kept.is_empty() {
            // With the mover, a heap that is its pool's room or is held stays
            // (`crate::texheap`, "Heaps that go and come").
            let heaps = if moves {
                crate::texheap::heaps_to_drop(
                    &crate::texheap::heaps(),
                    block,
                    &crate::texheap::held(),
                )
            } else {
                crate::texheap::heaps_of_kept()
            };
            for &(heap, _) in heaps_to_empty(&heaps, block, back, returning) {
                let dropped = self.drop_heap(heap, frame);
                if dropped > 0 {
                    self.returning.push_back((frame, block));
                    returning += block;
                    MINUTE.add(M_HEAPS_EMPTIED, 1);
                    MINUTE.add(M_HEAP_DROPPED_BYTES, dropped);
                }
            }
        }
        if moves {
            move_wanted(back.saturating_sub(returning));
        }
        if asked == 0 || self.kept.is_empty() {
            return;
        }
        let Some([heaps, taken]) = crate::texheap::bytes() else { return };
        let mut free = heaps.saturating_sub(taken) + going;
        while free < asked {
            let Some(bytes) = self.drop_oldest(frame) else { break };
            free += bytes;
        }
    }

    /// Every kept texture of `heap` leaves the store (counted): their
    /// bytes. They are not free space on its way ([`Store::going`]): the
    /// heap goes with them.
    fn drop_heap(&mut self, heap: u64, frame: u64) -> u64 {
        let kept: Vec<u64> = self
            .kept_at
            .range((heap, 0)..=(heap, u64::MAX))
            .map(|&(_, since)| since)
            .collect();
        kept.into_iter()
            .filter_map(|since| self.drop_kept(since, frame, false))
            .sum()
    }

    /// The least recently kept texture leaves the store (counted): its
    /// bytes, none with nothing kept.
    fn drop_oldest(&mut self, frame: u64) -> Option<u64> {
        let since = *self.kept.first_key_value()?.0;
        self.drop_kept(since, frame, true)
    }

    /// The texture kept at `since` leaves the store (counted): its bytes,
    /// none if none was kept then. With `frees`, they are free space of the
    /// heaps on its way ([`Store::going`]).
    fn drop_kept(&mut self, since: u64, frame: u64, frees: bool) -> Option<u64> {
        let name = self.kept.remove(&since)?;
        let s = self.by_name.remove(&name)?;
        self.unkeep(since, s.bytes, s.hosted.place());
        if frees {
            self.going
                .push_back((crate::host::started(), frame, s.bytes));
        }
        add(DROPPED, 1);
        add(DROPPED_BYTES, s.bytes);
        MINUTE.add(M_DROPPED, 1);
        MINUTE.add(M_DROPPED_BYTES, s.bytes);
        crate::cardmem::add(crate::cardmem::KEPT_DROPPED, 1);
        crate::cardmem::add(crate::cardmem::KEPT_DROPPED_BYTES, s.bytes);
        Some(s.bytes)
    }
}

// ---------------------------------------------------------------------------
// Moved textures (module comment).

/// The most textures and bytes moved in one step of the mover, and the time
/// between two steps. A step with the most of both is 16 placements on the
/// mover's thread and 16 card copies of 8 MiB in all in the next drain.
const MOVE_COUNT: usize = 16;
const MOVE_BYTES: u64 = 8 << 20;
const MOVE_EVERY: std::time::Duration = std::time::Duration::from_millis(50);
/// The most heaps cleared at a time.
const MOVE_HEAPS: usize = 4;
/// Handles looked at in one step, under the handles' lock.
const MOVE_LOOKS: usize = 2048;
/// The most textures of one step that find no place in a heap that stays
/// (no hole there for one, or the allocator put it in a heap to clear):
/// each is a placement made and taken back on the mover's thread, so a step
/// ends at this many, and the heap such textures lie in is left alone in
/// time ([`MOVE_STUCK_AFTER`]).
const MOVE_TRIES: usize = 4;
/// How long the mover rests when a step found no heap to clear.
const MOVE_REST: std::time::Duration = std::time::Duration::from_secs(2);
/// How long a heap the mover cleared counts as on its way back to the
/// system: its textures go when the slots that showed them and the copies
/// out of them have let go, the allocator then destroys the heap, and the
/// system's count of the card's memory in use follows.
const MOVE_RETURN: std::time::Duration = std::time::Duration::from_secs(3);
/// A heap chosen out of which no texture was moved for this long past a
/// pass over every handle holds what is not moved (shown by two handles,
/// read by the title's CPU, never drained) or what finds no place in the
/// heaps that stay: it is left alone for [`MOVE_STUCK_FOR`]. (By the last
/// texture moved, not the last found: one found at every pass that never
/// finds a place would keep its heap chosen for good, and [`MOVE_HEAPS`]
/// such heaps would stop the mover.)
const MOVE_STUCK_AFTER: std::time::Duration = std::time::Duration::from_secs(2);
const MOVE_STUCK_FOR: std::time::Duration = std::time::Duration::from_secs(60);

/// The bytes of heaps the budget asks back and no drop of kept textures
/// gives ([`Store::trim`]): what the mover works for. 0: nothing.
static MOVE_WANTED: AtomicU64 = AtomicU64::new(0);

/// The mover's thread, started at the first want; none if it could not be.
static MOVER: std::sync::OnceLock<Option<std::thread::Thread>> = std::sync::OnceLock::new();

/// The look at the card's memory wants `bytes` of heaps back from the mover
/// (0: none): it is woken when the want begins.
fn move_wanted(bytes: u64) {
    if MOVE_WANTED.swap(bytes, Relaxed) != 0 || bytes == 0 {
        return;
    }
    let mover = MOVER.get_or_init(|| {
        match std::thread::Builder::new().name("simone-heap-mover".into()).spawn(mover) {
            Ok(joined) => Some(joined.thread().clone()),
            Err(e) => {
                tracing::error!(error = %e, "mip textures: no thread to move shown textures out of sparse heaps: none is moved");
                None
            }
        }
    });
    if let Some(mover) = mover {
        mover.unpark();
    }
}

/// The mover's thread: while heaps are wanted back, a step every
/// [`MOVE_EVERY`]; a rest after a step that found no heap to clear.
fn mover() {
    // Nothing waits for a move: it may keep to the service processors (`SIMONE_CPU_SPLIT`).
    crate::threadgroups::enter(crate::threadgroups::Group::Service);
    // Above the title's workers: it holds the handles' lock for its short
    // passes, and a holder that is not run stops every thread that asks for
    // a handle. It runs for well under a millisecond a step.
    // SAFETY: the calling thread's own priority.
    unsafe {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
        };
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
    let mut work = MoverWork::default();
    loop {
        let wanted = MOVE_WANTED.load(Relaxed);
        if wanted == 0 {
            work.targets.clear();
            std::thread::park_timeout(std::time::Duration::from_millis(500));
            continue;
        }
        let began = std::time::Instant::now();
        let went_on = move_step(wanted, &mut work);
        let ns = began.elapsed().as_nanos() as u64;
        moved(crate::texheap::V_STEPS, 1);
        moved(crate::texheap::V_STEP_NS, ns);
        crate::texheap::mover_step_most(ns);
        std::thread::sleep(if went_on { MOVE_EVERY } else { MOVE_REST });
    }
}

/// The mover counts `n` of sum `i` of its minute line (`crate::texheap`
/// `V_*`: the line is the heaps').
fn moved(i: usize, n: u64) {
    crate::texheap::mover_add(i, n);
}

/// What the mover goes by from step to step.
#[derive(Default)]
struct MoverWork {
    /// Where the next look at the handles starts, and how many handles'
    /// slots there were at the last.
    cursor: usize,
    handles: usize,
    /// The heaps it clears: the heap, and when a texture was last moved out
    /// of it (or it was chosen).
    targets: Vec<(u64, std::time::Instant)>,
    /// When each heap it cleared was found clear ([`MOVE_RETURN`]).
    cleared: VecDeque<std::time::Instant>,
    /// Heaps left alone, and since when ([`MOVE_STUCK_FOR`]).
    stuck: Vec<(u64, std::time::Instant)>,
}

/// What becomes of a heap the mover clears, by the account's `shown` bytes
/// of it (none: the heap has gone), the time since a texture was last moved
/// out of it, and the time a pass over every handle takes.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    /// Nothing shown is left in it: it is on its way back.
    Cleared,
    /// It holds what is not moved.
    Stuck,
    /// There may be more to move.
    Open,
}

fn target_now(shown: Option<u64>, idle: std::time::Duration, pass: std::time::Duration) -> Target {
    match shown {
        None | Some(0) => Target::Cleared,
        Some(_) if idle > MOVE_STUCK_AFTER + pass * 2 => Target::Stuck,
        Some(_) => Target::Open,
    }
}

/// A shown texture to move: its handle, what the handle shows (the first
/// title level, the shape, the texture), the heap it lies in, and whether
/// the handle is a loaded one (its texture rests in other states).
struct Moving {
    handle: u64,
    first: u32,
    shape: Arc<Shape>,
    old: Arc<Hosted>,
    heap: u64,
    loaded: bool,
}

/// One step of the mover for `wanted` bytes of heaps: the heaps to clear by
/// the account (those it clears already first: the order is by what they
/// show; a heap cleared counts for [`MOVE_RETURN`] against what is wanted,
/// so no more are cleared than asked), the next handles that show a texture
/// in one of them (from the cursor, a pass over a part of the handles under
/// their lock), a texture made for each in another heap (no lock, the
/// smallest first; one that finds no place there is passed over, up to
/// [`MOVE_TRIES`] in a step), and their exchange (under the lock, each
/// decided again; a heap's time starts again with each texture moved out of
/// it). False: no heap can be cleared now: the mover rests.
fn move_step(wanted: u64, work: &mut MoverWork) -> bool {
    let now = std::time::Instant::now();
    let block = crate::texheap::block();
    let mut account = crate::texheap::heaps();
    let pass = MOVE_EVERY * (work.handles / MOVE_LOOKS + 1) as u32;
    work.cleared
        .retain(|&at| now.duration_since(at) < MOVE_RETURN);
    work.stuck
        .retain(|&(_, at)| now.duration_since(at) < MOVE_STUCK_FOR);
    for (heap, gave) in std::mem::take(&mut work.targets) {
        let shown = account
            .iter()
            .find(|(h, _)| *h == heap)
            .map(|(_, b)| b.shown());
        match target_now(shown, now.duration_since(gave), pass) {
            Target::Cleared => {
                work.cleared.push_back(now);
                moved(crate::texheap::V_CLEARED, 1);
            }
            Target::Stuck => {
                work.stuck.push((heap, now));
                moved(crate::texheap::V_STUCK, 1);
            }
            Target::Open => work.targets.push((heap, gave)),
        }
    }
    account.retain(|(heap, _)| !work.stuck.iter().any(|(s, _)| s == heap));
    let count = (wanted.div_ceil(block.max(1)) as usize)
        .min(MOVE_HEAPS)
        .saturating_sub(work.cleared.len());
    // (Not a heap that is held: it was made for a texture that found no
    // room, and the next such textures are placed in it.)
    let targets = crate::texheap::heaps_to_clear(
        &account,
        block,
        count,
        &crate::texheap::held(),
        moves() == Moves::All,
    );
    work.targets.retain(|(heap, _)| targets.contains(heap));
    for &heap in &targets {
        if !work.targets.iter().any(|(h, _)| *h == heap) {
            work.targets.push((heap, now));
        }
    }
    if targets.is_empty() {
        // (With heaps on their way back there is nothing to do but wait.)
        if count > 0 {
            moved(crate::texheap::V_RESTS, 1);
        }
        return count == 0;
    }
    let (mut found, handles) =
        with_mips(|m| (movable(m, &mut work.cursor, &targets), m.slots.len()));
    work.handles = handles;
    // The smallest first: where one finds no place, a larger one seldom does,
    // so the tries of the step go to those most likely to move.
    found.sort_by_key(|moving| moving.old.bytes().unwrap_or(0));
    let mut tries = 0;
    let mut ready = Vec::with_capacity(found.len());
    for moving in found {
        // (A loaded handle's texture rests as a copy source too: the same
        // kind as the one it takes the place of, also for the account.)
        let new = if moving.loaded {
            Hosted::for_loaded(&moving.shape)
        } else {
            Hosted::for_handle(&moving.shape)
        };
        let Some(new) = new else {
            continue;
        };
        // In another heap than those to clear, or the move gains nothing.
        let placed = new.texture_in_heaps().is_some()
            && new.place().is_some_and(|p| !targets.contains(&p.heap));
        if placed {
            ready.push((moving, new));
            continue;
        }
        // No place for this one (what was made for it goes back here). The
        // next, of another size or pool, may find one: the step goes on,
        // for a few tries. The heap's time is not started again by a texture
        // that is found and not moved, so a heap of such textures is left
        // alone in time, and the mover takes another.
        moved(crate::texheap::V_NO_PLACE, 1);
        tries += 1;
        if tries >= MOVE_TRIES {
            break;
        }
    }
    if !ready.is_empty() {
        // (The textures let go here, a move given up among them, go after
        // the handles' lock.)
        let mut gone = Vec::new();
        let chosen = &mut work.targets;
        with_mips(|m| {
            for (moving, new) in ready {
                match relocate(m, &moving, &new) {
                    Some(bytes) => {
                        moved(crate::texheap::V_MOVED, 1);
                        moved(crate::texheap::V_MOVED_BYTES, bytes);
                        if moving.loaded {
                            moved(crate::texheap::V_MOVED_LOADED, 1);
                        }
                        if let Some(target) = chosen.iter_mut().find(|(h, _)| *h == moving.heap) {
                            target.1 = now;
                        }
                    }
                    None => moved(crate::texheap::V_LOST, 1),
                }
                gone.push((moving, new));
            }
        });
        drop(gone);
    }
    true
}

/// Whether `r` shows a texture that may be moved (module comment, "Moved
/// textures"), and that texture.
fn shown_movable<'a>(
    store: &Store,
    r: &'a Record,
) -> Option<(u32, &'a Arc<Shape>, &'a Arc<Hosted>)> {
    if r.range.cpu_read || !r.changes.is_empty() {
        return None;
    }
    if r.loaded.as_ref().is_some_and(|l| !loaded_movable(l, moves())) {
        return None;
    }
    let (first, shape, hosted) = r.shown.as_ref()?;
    if !hosted.ready() || !views_held(hosted.desc()) {
        return None;
    }
    // The store's texture of its name only with this handle its one user.
    if let Some(name) = r.shown_name
        && !store
            .by_name
            .get(&name)
            .is_some_and(|s| s.users == 1 && Arc::ptr_eq(&s.hosted, hosted))
    {
        return None;
    }
    Some((*first, shape, hosted))
}

/// Whether every slot that shows a texture of `d` (the host's description:
/// the title's dimension and samples) is held on the old texture when the
/// texture is exchanged for one of the same levels, until the copy into the
/// new one runs before every list that reads the slot
/// (`crate::texevents::hold`). It holds a slot whose view is the same but
/// for the texture's place, and takes the views of a 2D texture (2D, array,
/// cube, cube array) and of a volume for that; a 1D or multisample view is
/// made at once of the new texture, which a list sent before could read
/// ahead of the copy. Such a texture, a mip handle's or a loaded handle's,
/// is not moved.
fn views_held(d: &D3D12_RESOURCE_DESC) -> bool {
    (d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.SampleDesc.Count <= 1)
        || d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D
}

/// Whether the texture of the loaded handle with `l` may be moved, with
/// `moves` the run's word (module comment, "Moved textures": what else
/// names a loaded handle's texture, and why each condition).
fn loaded_movable(l: &Loading, moves: Moves) -> bool {
    moves == Moves::All
        && l.told
        && l.sent
        && l.unsent.is_none()
        && l.objects == 0
        && !l.had_object
        && l.moved_from.is_none()
}

/// The next handles from `cursor` (which moves on, and around) that show a
/// movable texture in one of the heaps `targets`: at most [`MOVE_COUNT`] of
/// [`MOVE_BYTES`] bytes, from at most [`MOVE_LOOKS`] handles.
fn movable(m: &mut Mips, cursor: &mut usize, targets: &[u64]) -> Vec<Moving> {
    let mut found = Vec::new();
    let mut bytes = 0u64;
    let len = m.slots.len();
    for _ in 0..MOVE_LOOKS.min(len) {
        let index = *cursor % len;
        *cursor = index + 1;
        let slot = &m.slots[index];
        let Some(r) = &slot.record else { continue };
        // (The heap first: few handles show a texture in one to clear.)
        let Some(heap) = r
            .shown
            .as_ref()
            .and_then(|(_, _, h)| h.place())
            .map(|p| p.heap)
        else {
            continue;
        };
        if !targets.contains(&heap) {
            continue;
        }
        let Some((first, shape, hosted)) = shown_movable(&m.store, r) else {
            continue;
        };
        bytes += hosted.bytes().unwrap_or(0);
        let handle = handle_of(index as u32, slot.generation);
        found.push(Moving {
            handle,
            first,
            shape: shape.clone(),
            old: hosted.clone(),
            heap,
            loaded: r.loaded.is_some(),
        });
        if found.len() >= MOVE_COUNT || bytes >= MOVE_BYTES {
            break;
        }
    }
    found
}

/// Whether two textures have the same subresources of the same sizes and
/// format: a copy of each from one to the other is whole.
fn same_levels(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    (
        a.Dimension,
        a.Width,
        a.Height,
        a.DepthOrArraySize,
        a.MipLevels,
    ) == (
        b.Dimension,
        b.Width,
        b.Height,
        b.DepthOrArraySize,
        b.MipLevels,
    ) && (a.Format, a.SampleDesc.Count) == (b.Format, b.SampleDesc.Count)
}

/// The handle of `moving` shows `new` from now on, a texture of the same
/// shape in another heap, after a copy of every subresource from the texture
/// it showed (module comment, "Moved textures"): if it still shows that
/// texture and may still be moved. The bytes moved; none: not moved (`new`
/// is dropped by the caller).
fn relocate(m: &mut Mips, moving: &Moving, new: &Arc<Hosted>) -> Option<u64> {
    let Mips { slots, store, .. } = m;
    let r = record_in(slots, moving.handle).ok()?;
    let (first, shape, old) = shown_movable(store, r)?;
    if first != moving.first || !Arc::ptr_eq(old, &moving.old) || !Arc::ptr_eq(shape, &moving.shape)
    {
        return None;
    }
    let (shape, old) = (shape.clone(), old.clone());
    let d = new.desc();
    // (Both are of the handle's shape; a copy between unlike textures is not sent.)
    // And of one kind: a loaded handle's texture rests as a copy source too.
    if !same_levels(old.desc(), d)
        || old.rest() != new.rest()
        || r.loaded.is_some() != moving.loaded
    {
        return None;
    }
    let slices = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(d.DepthOrArraySize).max(1)
    };
    let subresources: Vec<(u32, u32)> = (0..u32::from(d.MipLevels).max(1) * slices)
        .map(|s| (s, s))
        .collect();
    add(CARD_COPIES, subresources.len() as u64);
    exchange(
        moving.handle,
        r,
        first,
        shape.clone(),
        new.clone(),
        vec![Op::Copy {
            from: old.clone(),
            into: new.clone(),
            subresources,
        }],
    );
    // The store's texture of the name is the new one: a later change that
    // finds the name shows it, and the handle's release lets go of it.
    if let Some(s) = r.shown_name.and_then(|name| store.by_name.get_mut(&name)) {
        s.hosted = new.clone();
    }
    // A loaded handle's levels are read from the texture it showed until
    // the drain has sent the copy into the new one ([`level_image`], [`sent`]).
    if let Some(l) = r.loaded.as_mut() {
        l.moved_from = Some(old.clone());
    }
    r.shown = Some((first, shape, new.clone()));
    old.bytes()
}

/// `SIMONE_KEPT_MIPS_MB=<n>`: the most the store keeps, in MiB; not set (or
/// not a number), as much as the card's budget leaves ([`Store::trim`]).
fn kept_cap() -> Option<u64> {
    static CAP: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        let cap = parse_kept_cap(std::env::var("SIMONE_KEPT_MIPS_MB").ok().as_deref());
        if let Some(bytes) = cap {
            tracing::info!(mb = bytes >> 20, "kept mip levels: no more than this kept (SIMONE_KEPT_MIPS_MB)");
        }
        cap
    })
}

fn parse_kept_cap(value: Option<&str>) -> Option<u64> {
    let mb: u64 = value?.trim().parse().ok()?;
    Some(mb.min(1 << 20) << 20)
}

#[cfg(test)]
mod kept_cap_tests {
    use super::parse_kept_cap;

    #[test]
    fn the_cap_is_megabytes_and_unset_or_unreadable_is_no_cap() {
        assert_eq!(parse_kept_cap(None), None);
        assert_eq!(parse_kept_cap(Some("")), None);
        assert_eq!(parse_kept_cap(Some("lots")), None);
        assert_eq!(parse_kept_cap(Some("-1")), None);
        assert_eq!(parse_kept_cap(Some(" 512 ")), Some(512 << 20));
        assert_eq!(parse_kept_cap(Some("0")), Some(0));
        // Never overflows.
        assert_eq!(parse_kept_cap(Some("18446744073709551615")), Some(1 << 40));
    }
}

#[cfg(test)]
mod by_heap_tests {
    use super::{asked_of_kept, heaps_to_empty};

    const MIB: u64 = 1 << 20;
    const BLOCK: u64 = 64 * MIB;
    const TARGET: u64 = 6738 * MIB;
    const RESERVE: u64 = 449 * MIB;

    #[test]
    fn far_under_the_target_nothing_is_asked_by_either_rule() {
        let used = TARGET - RESERVE - MIB;
        assert_eq!(asked_of_kept(used, TARGET, RESERVE, BLOCK, true), (0, 0));
        assert_eq!(asked_of_kept(used, TARGET, RESERVE, BLOCK, false), (0, 0));
    }

    #[test]
    fn near_the_target_free_space_is_asked_as_before_and_no_heap() {
        let used = TARGET - 200 * MIB;
        assert_eq!(
            asked_of_kept(used, TARGET, RESERVE, BLOCK, true),
            (0, 249 * MIB)
        );
        assert_eq!(
            asked_of_kept(used, TARGET, RESERVE, BLOCK, false),
            (0, 249 * MIB)
        );
    }

    #[test]
    fn the_switch_says_no_moves_mip_handles_only_or_all() {
        use super::{Moves, moves_asked};
        assert_eq!(moves_asked(None), Moves::All);
        assert_eq!(moves_asked(Some("")), Moves::All);
        assert_eq!(moves_asked(Some("1")), Moves::All);
        assert_eq!(moves_asked(Some("0")), Moves::Off);
        assert_eq!(moves_asked(Some(" 0 ")), Moves::Off);
        assert_eq!(moves_asked(Some("mip")), Moves::Mip);
        // Not a value of the switch: the default, not off.
        assert_eq!(moves_asked(Some("off")), Moves::All);
    }

    #[test]
    fn a_loaded_handles_texture_is_moved_only_when_nothing_else_names_or_reads_it() {
        use super::{Loading, Moves, loaded_movable};
        // Told of its field, its upload sent, no object now or ever, no move under way.
        let at_rest = || Loading {
            field: true,
            told: true,
            objects: 0,
            had_object: false,
            unsent: None,
            sent: true,
            moved_from: None,
        };
        assert!(loaded_movable(&at_rest(), Moves::All));
        // The run moves mip handles' textures only, or none.
        assert!(!loaded_movable(&at_rest(), Moves::Mip));
        assert!(!loaded_movable(&at_rest(), Moves::Off));
        // The title is still creating its resource: an object may be asked for.
        let l = Loading {
            told: false,
            ..at_rest()
        };
        assert!(!loaded_movable(&l, Moves::All));
        // Its upload has not gone to the queue: its levels are read from the upload memory,
        // and its texture is not in its resting state.
        let l = Loading {
            sent: false,
            ..at_rest()
        };
        assert!(!loaded_movable(&l, Moves::All));
        // A resource object holds its texture.
        let l = Loading {
            objects: 1,
            had_object: true,
            ..at_rest()
        };
        assert!(!loaded_movable(&l, Moves::All));
        // The object is gone, but lists of the title's may still name the texture.
        let l = Loading {
            had_object: true,
            ..at_rest()
        };
        assert!(!loaded_movable(&l, Moves::All));
        // Whether the field names the handle makes no difference.
        let l = Loading {
            field: false,
            ..at_rest()
        };
        assert!(loaded_movable(&l, Moves::All));
    }

    #[test]
    fn a_texture_is_moved_only_if_every_view_of_it_is_held_at_the_exchange() {
        use super::views_held;
        use windows::Win32::Graphics::Direct3D12::*;
        let of = |dimension: D3D12_RESOURCE_DIMENSION, samples: u32| {
            let mut d = D3D12_RESOURCE_DESC {
                Dimension: dimension,
                ..Default::default()
            };
            d.SampleDesc.Count = samples;
            d
        };
        // A 2D texture (its views: 2D, array, cube, cube array) and a volume.
        assert!(views_held(&of(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 1)));
        assert!(views_held(&of(D3D12_RESOURCE_DIMENSION_TEXTURE3D, 1)));
        // A 1D view and a multisample view are made at once of the new texture: not moved.
        assert!(!views_held(&of(D3D12_RESOURCE_DIMENSION_TEXTURE1D, 1)));
        assert!(!views_held(&of(D3D12_RESOURCE_DIMENSION_TEXTURE2D, 4)));
        // No texture.
        assert!(!views_held(&of(D3D12_RESOURCE_DIMENSION_BUFFER, 1)));
        assert!(!views_held(&of(D3D12_RESOURCE_DIMENSION_UNKNOWN, 1)));
    }

    #[test]
    fn a_heap_the_mover_clears_is_cleared_open_or_left_alone() {
        use super::{MOVE_STUCK_AFTER, Target, target_now};
        use std::time::Duration;
        let pass = Duration::from_millis(500);
        // Gone from the account, or nothing shown left in it.
        assert_eq!(target_now(None, Duration::ZERO, pass), Target::Cleared);
        assert_eq!(
            target_now(Some(0), Duration::from_secs(90), pass),
            Target::Cleared
        );
        // Shown bytes left: open while a texture was moved out of it not long ago.
        assert_eq!(target_now(Some(MIB), Duration::ZERO, pass), Target::Open);
        assert_eq!(
            target_now(Some(MIB), MOVE_STUCK_AFTER + pass * 2, pass),
            Target::Open
        );
        assert_eq!(
            target_now(
                Some(MIB),
                MOVE_STUCK_AFTER + pass * 2 + Duration::from_millis(1),
                pass
            ),
            Target::Stuck
        );
        // A longer pass over the handles gives it longer.
        assert_eq!(
            target_now(Some(MIB), Duration::from_secs(4), Duration::from_secs(2)),
            Target::Open
        );
    }

    #[test]
    fn past_the_target_heaps_are_asked_back_down_to_a_heap_under_it() {
        // At the target and under it: none.
        assert_eq!(
            asked_of_kept(TARGET - BLOCK, TARGET, RESERVE, BLOCK, true).0,
            0
        );
        assert_eq!(
            asked_of_kept(TARGET, TARGET, RESERVE, BLOCK, true),
            (0, RESERVE)
        );
        assert_eq!(
            asked_of_kept(TARGET + MIB, TARGET, RESERVE, BLOCK, true),
            (BLOCK + MIB, RESERVE)
        );
    }

    #[test]
    fn past_the_target_the_free_space_asked_stays_at_the_reserve() {
        // The session's end: 516 MB over.
        let used = TARGET + 516 * MIB;
        assert_eq!(
            asked_of_kept(used, TARGET, RESERVE, BLOCK, true),
            (580 * MIB, RESERVE)
        );
        // The rule before asked for free space the heaps never gave back.
        assert_eq!(
            asked_of_kept(used, TARGET, RESERVE, BLOCK, false),
            (0, 965 * MIB)
        );
    }

    #[test]
    fn as_few_heaps_are_emptied_as_cover_what_is_not_on_its_way_back() {
        let heaps = [(1, 3 * MIB), (2, 5 * MIB), (3, 20 * MIB), (4, 60 * MIB)];
        assert!(heaps_to_empty(&heaps, BLOCK, 0, 0).is_empty());
        assert_eq!(heaps_to_empty(&heaps, BLOCK, MIB, 0), &heaps[..1]);
        assert_eq!(heaps_to_empty(&heaps, BLOCK, BLOCK, 0), &heaps[..1]);
        assert_eq!(heaps_to_empty(&heaps, BLOCK, BLOCK + 1, 0), &heaps[..2]);
        // 580 MB asked back: ten heaps, and there are four.
        assert_eq!(heaps_to_empty(&heaps, BLOCK, 580 * MIB, 0), &heaps[..]);
        // What is on its way back is not asked for again.
        assert!(heaps_to_empty(&heaps, BLOCK, 2 * BLOCK, 2 * BLOCK).is_empty());
        assert_eq!(
            heaps_to_empty(&heaps, BLOCK, 3 * BLOCK, 2 * BLOCK),
            &heaps[..1]
        );
        assert!(heaps_to_empty(&[], BLOCK, 580 * MIB, 0).is_empty());
    }
}

/// Without `SIMONE_MIP_TEXTURE_EARLY`: on.
const EARLY: bool = true;

/// `SIMONE_MIP_TEXTURE_EARLY=0|1` (read once): where a mip handle's host
/// texture is made if no slot needed it before its first upload. On: by the
/// thread that detiles the read which brings the upload (a storage worker
/// in [`landed`], the title's own thread for a texture it loads whole),
/// before the upload is queued. Off: by the drain that sends the upload
/// (`Host::mips_send`), on the submitting thread, as before. In a fast
/// drive the title asks for tens of level sets in one frame, and the drain
/// then made them all in one submission (measured in 18 s of a drive:
/// 5,809 textures in 341 ms, up to 15 ms in one frame; with this on, 78
/// textures in 4 ms): the frame waited for them. The texture is the same one
/// either way: whoever asks first makes it
/// (`crate::texevents::Hosted::texture`), and a slot could make it before
/// the drain already.
fn early() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let value = std::env::var("SIMONE_MIP_TEXTURE_EARLY").ok();
        let on = match parse_early(value.as_deref()) {
            Ok(asked) => asked.unwrap_or(EARLY),
            Err(value) => {
                tracing::warn!(value, "SIMONE_MIP_TEXTURE_EARLY: not 0 or 1; the default is used");
                EARLY
            }
        };
        tracing::info!(
            on,
            "mip levels: the host texture of a read is made where the read is detiled, not on the submitting thread \
             (SIMONE_MIP_TEXTURE_EARLY=0|1)"
        );
        on
    })
}

/// What `SIMONE_MIP_TEXTURE_EARLY` asks for: nothing (not set or empty), on
/// or off; `Err` with the value for anything else.
fn parse_early(value: Option<&str>) -> Result<Option<bool>, String> {
    match value.map(str::trim) {
        None | Some("") => Ok(None),
        Some("1" | "on") => Ok(Some(true)),
        Some("0" | "off") => Ok(Some(false)),
        Some(other) => Err(other.to_string()),
    }
}

/// Makes `hosted`'s texture now if nothing needed it yet ([`early`]).
/// Called with no lock of this module held.
fn make_early(hosted: &Hosted) {
    if early() {
        let _zone = simone_tracy::zone!("mips: a host texture ahead of the drain");
        let _ = hosted.texture(crate::texevents::Maker::Thread);
    }
}

#[cfg(test)]
mod early_tests {
    use super::parse_early;

    #[test]
    fn the_early_switch_names_on_or_off_or_nothing_or_is_refused() {
        assert_eq!(parse_early(None), Ok(None));
        assert_eq!(parse_early(Some("")), Ok(None));
        assert_eq!(parse_early(Some("  ")), Ok(None));
        assert_eq!(parse_early(Some("1")), Ok(Some(true)));
        assert_eq!(parse_early(Some(" on ")), Ok(Some(true)));
        assert_eq!(parse_early(Some("0")), Ok(Some(false)));
        assert_eq!(parse_early(Some("off")), Ok(Some(false)));
        assert_eq!(parse_early(Some("2")), Err("2".to_string()));
        assert_eq!(parse_early(Some("yes")), Err("yes".to_string()));
    }
}

/// The bytes of the kept textures (`crate::hostmem`'s line), under the
/// handles' lock.
pub(crate) fn kept_bytes() -> u64 {
    with_mips(|m| m.store.kept_bytes)
}

/// The bytes of the kept textures as they were at the last submission
/// ([`submission`]): for readers that take no lock (the minute lines).
static KEPT_NOW: AtomicU64 = AtomicU64::new(0);

/// [`KEPT_NOW`].
pub(crate) fn kept_now() -> u64 {
    KEPT_NOW.load(Relaxed)
}

/// The store's look at the card's memory once a submission
/// (`Host::mips_send`), and the pool budget's (`crate::pager::budget_step`,
/// which goes by what is kept and is called with the handles' lock let go).
pub(crate) fn submission() {
    let kept = with_mips(|m| {
        m.store.trim();
        m.store.kept_bytes
    });
    KEPT_NOW.store(kept, Relaxed);
    crate::pager::budget_step(kept);
}

/// Diagnostics builds with `SIMONE_KEPT_CHECK=1` (read once): a change
/// answered from the store is still read and detiled as before, and the
/// hash of each piece it detiles is compared with the hash of what filled
/// the found texture there ([`Stored::hashes`], made at its fill and
/// carried through the card copies of the levels a change keeps). The
/// found texture is the one shown all the same.
fn kept_check() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("SIMONE_KEPT_CHECK").is_some_and(|v| v == "1"))
    }
    #[cfg(not(feature = "diagnostics"))]
    false
}

/// How many differences [`compare`] says, each with its piece.
const DIFFERENCES_SAID: u64 = 8;
static DIFFERENCES: AtomicU64 = AtomicU64::new(0);

/// The pieces a read for the check detiled (`hashes`) against what filled
/// the found texture: counted compared and different, the first few said.
fn compare(check: &Check, handle: u64, hashes: &[((u32, u32), u64)]) {
    for &((level, slice), hash) in hashes {
        let Some(&(expected, kind, shifted)) = check.expected.as_ref().and_then(|e| e.get(&(level, slice))) else {
            add(CHECK_UNCOMPARED, 1);
            continue;
        };
        add(CHECK_COMPARED, 1);
        if expected == hash {
            continue;
        }
        add(CHECK_DIFFERENT, 1);
        let what = || {
            format!(
                "{:?}: level {level} slice {slice} read by handle {handle:#x} ({:?}, shifted {}) differs from what filled \
                 the found texture there (read by a handle {kind:?}, shifted {shifted})",
                check.name, check.kind, check.shifted
            )
        };
        if DIFFERENCES.fetch_add(1, Relaxed) < DIFFERENCES_SAID {
            tracing::debug!("kept mip textures: the check: {}", what());
        }
        premise(KEPT_DIFFERENT, what);
    }
}

// ---------------------------------------------------------------------------
// Loaded handles.

/// A loaded texture at its place (`tex_init_loaded_q`, replaced whole in
/// the front end): what [`hand_out_loaded`] takes.
#[derive(Clone, Copy, Debug)]
pub struct Loaded {
    /// The title's texture object (its address: a name for the
    /// diagnostics).
    pub texture: usize,
    /// The console description as it stands when the title creates the
    /// texture's resource (the level count cut to what its bytes hold).
    pub desc: [u32; 14],
    /// The texture's bytes in title memory, whole there (a resource's
    /// chunks are read before its place), and their size.
    pub memory: usize,
    pub size: u64,
}

/// A loaded handle's own part of its record.
struct Loading {
    /// The texture's memory field names the handle ([`field_names`]), and
    /// whether the front end has said so once (before that the handle lives
    /// whatever names it: the title is creating its resource).
    field: bool,
    told: bool,
    /// The layer's resource objects at the handle that live
    /// (`crate::resource` `at_handle`), and whether it ever had one: an
    /// object holds the handle's texture itself for its own life, and the
    /// title's lists name it through the object, so the texture of a handle
    /// that had one is never moved ([`loaded_movable`]).
    objects: u32,
    had_object: bool,
    /// Its upload while the drain has not sent it ([`sent`]): where
    /// [`level_image`] reads its levels; and whether the drain has sent its
    /// upload and exchange (its texture is in its resting state from then).
    unsent: Option<Unsent>,
    sent: bool,
    /// The texture it showed before a move to empty a heap ([`relocate`])
    /// whose copy the drain has not sent: what [`level_image`] reads until
    /// then (the texture it shows is filled by that copy), and no second
    /// move is made meanwhile.
    moved_from: Option<Arc<Hosted>>,
}

/// A loaded handle's upload memory, kept until its upload is on the queue.
struct Unsent {
    /// Keeps the memory mapped.
    _buffer: ID3D12Resource,
    /// The mapping's start: the footprints' offsets are from there.
    base: *const u8,
    copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
}
// SAFETY: the mapping of a live upload buffer the card only reads; it is
// read under the handles' lock.
unsafe impl Send for Unsent {}

thread_local! {
    /// The loaded textures handed out on this thread since its last place
    /// ended ([`placed_pages`]): handle, memory, bytes.
    static NOTES: std::cell::RefCell<Vec<(u64, usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A handle for loaded texture `l`, its texture complete at once: the bytes
/// at `l.memory` are detiled here, on the calling thread, into upload
/// memory by the full layout of `l.desc` (the levels and places the texture
/// events take for the description, `crate::texevents::handle_shape`), and
/// their upload is queued for the next submission's drain; the handle shows
/// that texture from now on, and its level set never changes. The texture
/// rests in the shader-read and copy-source states
/// (`crate::texevents::Hosted::for_loaded`). Its range is noted for this
/// thread's place ([`placed_pages`]). Never 0.
pub fn hand_out_loaded(l: &Loaded) -> u64 {
    let _zone = simone_tracy::zone!("mips: a loaded texture handed out");
    add(LOADED_HANDED, 1);
    let key = crate::resource::placed_desc_key(&l.desc);
    let shape = crate::texevents::handle_shape(&key, 0);
    let hosted = shape.as_deref().and_then(Hosted::for_loaded);
    let texture = l.texture;
    let range = Range {
        kind: Kind::Whole,
        texinfo: l.texture,
        class: 0,
        desc: l.desc,
        first: 0,
        size: l.size,
        cpu_read: false,
        shifted: false,
        content: None,
    };
    let mut record = Record {
        range,
        key,
        shown: None,
        shown_name: None,
        shown_whole: false,
        shown_hashes: None,
        target: 0,
        changes: VecDeque::new(),
        next_change: 0,
        cpu_slices: BTreeMap::new(),
        cpu_image: None,
        loaded: Some(Box::new(Loading {
            field: false,
            told: false,
            objects: 0,
            had_object: false,
            unsent: None,
            sent: false,
            moved_from: None,
        })),
    };
    let mut ops = Vec::new();
    match (&shape, &hosted) {
        (Some(shape), Some(hosted)) if l.memory != 0 && l.size != 0 => {
            // SAFETY: the texture's bytes, which the title's own constructor
            // gave the card as its memory: committed and readable, written
            // by the storage read before the place.
            let bytes = unsafe { std::slice::from_raw_parts(l.memory as *const u8, l.size as usize) };
            let mips = shape.layout().desc.mips;
            let d = detile(shape, hosted, (0, mips), 0, bytes, false, None, LOADED_BYTES, false);
            let layout = shape.layout();
            let slices = if layout.desc.dimension == simone_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
            let missing = (mips * slices) as usize - d.done.len().min((mips * slices) as usize);
            if d.misplaced || missing > 0 {
                premise(PLACE, || {
                    format!(
                        "loaded texture {texture:#x}: {missing} of its (level, slice) pieces are not in its {:#x} bytes \
                         where the layout puts them (size {:#x}): not uploaded",
                        l.size, layout.size
                    )
                });
            }
            // (On the title's thread that loads it, not at the drain:
            // [`early`].)
            if d.upload.is_some() {
                make_early(hosted);
            }
            if let Some(Op::Upload { buffer, copies, .. }) = &d.upload
                && let Some(loading) = record.loaded.as_mut()
            {
                loading.unsent = Some(Unsent { _buffer: buffer.clone(), base: d.base, copies: copies.clone() });
            }
            ops.extend(d.upload);
            ops.push(Op::Shows { handle: 0, hosted: hosted.clone() });
            record.shown = Some((0, shape.clone(), hosted.clone()));
        }
        _ => premise(PLACE, || {
            format!(
                "the layout library knows no console layout of loaded texture {texture:#x}'s description, or it has \
                 no bytes: it is not uploaded"
            )
        }),
    }
    let handle = with_mips(|m| {
        let handle = insert(m, record);
        if handle == HANDLE {
            return handle;
        }
        // The entry and the ops under the queue's lock, as at a change's
        // completion: a drain takes both or neither.
        if let (Some(shape), Some(hosted)) = (&shape, &hosted)
            && let Some(Op::Shows { handle: h, .. }) = ops.last_mut()
        {
            *h = handle;
            let mut queued = OPS.lock().unwrap_or_else(|e| e.into_inner());
            crate::texevents::handle_shows(handle, key, 0, shape.clone(), hosted.clone());
            queued.extend(ops);
        }
        handle
    });
    if handle != HANDLE {
        NOTES.with(|n| n.borrow_mut().push((handle, l.memory, l.size as usize)));
    }
    handle
}

/// Whether `handle` is a loaded handle that lives.
pub fn is_loaded(handle: u64) -> bool {
    with_mips(|m| record(m, handle).is_ok_and(|r| r.loaded.is_some()))
}

/// Whether the texture's memory field names loaded handle `handle`: true
/// when `tex_create_d3d_resource` has returned and kept it there, false
/// when it has not (it kept 0, or took a committed way) and from the
/// replaced `tex_release`. The handle is released when neither the field
/// nor an object of the layer's names it any more; one that nothing names
/// when the front end first says is counted. Idempotent; a handle of the
/// other kind, or one not known, is left alone.
pub fn field_names(handle: u64, names: bool) {
    with_mips(|m| {
        let Ok(r) = record(m, handle) else { return };
        let Some(l) = r.loaded.as_mut() else { return };
        let first = !l.told;
        l.told = true;
        l.field = names;
        if l.field || l.objects > 0 {
            return;
        }
        if first {
            add(UNNAMED, 1);
        }
        add(LOADED_RELEASED, 1);
        free(m, handle);
    });
}

/// The answer to an object asked for at a handle (`crate::resource`
/// `create_at_address`, device method 0x428).
pub(crate) enum AtHandle {
    /// A mip handle, or one not known: success with no object, as before.
    Mip,
    /// A loaded handle: an object whose texture is this one, in this
    /// resting state (a host resource state).
    Loaded(ID3D12Resource, u32),
    /// Refused (said).
    Refused,
}

/// An object of description `words` in initial layout `layout` (the title's
/// barrier layout) asked for at `handle`. At a loaded handle the object
/// names the handle from here until [`object_gone`] (also when its texture
/// cannot be made: then it is gone here).
pub(crate) fn object_asked(handle: u64, words: &[u32; 14], layout: u32) -> AtHandle {
    let hosted = with_mips(|m| {
        let r = match record(m, handle) {
            Ok(r) => r,
            Err(kind) => {
                add(OBJECTS_ASKED, 1);
                premise(kind, || format!("a resource object asked for at {handle:#x}"));
                return Err(AtHandle::Mip);
            }
        };
        if r.loaded.is_none() {
            add(OBJECTS_ASKED, 1);
            return Err(AtHandle::Mip);
        }
        let texinfo = r.range.texinfo;
        // The description's layout word (11) names how the memory at the
        // address is tiled. The title leaves it 0 where the place named
        // one, in the place's own tracked path (`tex_create_d3d_resource`,
        // its description made with no swizzle allowed, 0x14193E066) and in
        // the promotion of a placed texture
        // (`tex_ensure_d3d_resource_at_address` 0x1456F7FC0): the object is
        // of the same texels, which the handle's texture holds detiled, so
        // a 0 there is the handle's own.
        let mut asked = crate::resource::placed_desc_key(words);
        if asked[11] == 0 {
            asked[11] = r.key[11];
        }
        if asked != r.key {
            premise(OTHER_DESC, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x} (texture {texinfo:#x}) with description \
                     {words:x?}, not the handle's {:x?}: refused",
                    r.key
                )
            });
            return Err(AtHandle::Refused);
        }
        // The layouts that write: render target, unordered access, depth
        // write, copy and resolve destination, and the queue-specific
        // unordered access and copy destination ones.
        const WRITES: [u32; 9] = [2, 3, 4, 8, 10, 20, 23, 26, 29];
        if WRITES.contains(&layout) {
            premise(LAYOUT, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x} (texture {texinfo:#x}) in layout {layout}, \
                     which writes"
                )
            });
        }
        let Some((_, _, hosted)) = r.shown.clone() else {
            premise(PLACE, || format!("a resource object asked for at loaded handle {handle:#x}, which has no texture: refused"));
            return Err(AtHandle::Refused);
        };
        if let Some(l) = r.loaded.as_mut() {
            l.objects += 1;
            l.had_object = true;
        }
        Ok(hosted)
    });
    let hosted = match hosted {
        Ok(hosted) => hosted,
        Err(answer) => return answer,
    };
    // Made outside the handles' lock (the object names the handle already,
    // so it lives meanwhile).
    match hosted.texture(crate::texevents::Maker::Slot) {
        Some(texture) => {
            add(OBJECTS_MADE, 1);
            AtHandle::Loaded(texture.clone(), hosted.rest().0 as u32)
        }
        None => {
            premise(PLACE, || format!("a resource object asked for at loaded handle {handle:#x}, whose texture the host did not make: refused"));
            object_gone(handle);
            AtHandle::Refused
        }
    }
}

/// The layer's object at loaded handle `handle` is gone (the title's last
/// Release landed, or the object was refused): it names the handle no
/// more.
pub(crate) fn object_gone(handle: u64) {
    with_mips(|m| {
        let Ok(r) = record(m, handle) else { return };
        let Some(l) = r.loaded.as_mut() else { return };
        l.objects = l.objects.saturating_sub(1);
        if !l.told || l.field || l.objects > 0 {
            return;
        }
        add(LOADED_RELEASED, 1);
        free(m, handle);
    });
}

/// The title mapped the layer's object at loaded handle `handle`: it is
/// given the handle, which faults where it is used as an address.
pub(crate) fn object_mapped(handle: u64) {
    premise(MAPPED, || format!("the resource object at loaded handle {handle:#x} was mapped: given the handle"));
}

/// A texture view (`view`) or object of the title's, of description `desc`,
/// at `address` in the streaming arena. A resource's texture there is a
/// loaded texture, at its handle; the title's kind-3 external allocations
/// are in the arena too and hold textures of their own at their address
/// (the video planes, the composed sets, the render targets made in them),
/// which no place
/// covers. So the premise is broken by a texture in a resource's physical
/// chunk: one already placed (a streamed final range,
/// `crate::streamed::placed`), or one this thread's place is making, which
/// is known only at its end ([`placed_arena_textures`]): the texture is
/// noted for this thread until then.
pub(crate) fn arena_texture(address: u64, view: bool, desc: &[u32; 14]) {
    if crate::finals::in_class(crate::finals::Class::Streamed, address as usize) {
        in_chunk(address, view, desc);
        return;
    }
    ARENA_NOTES.with(|n| {
        let mut n = n.borrow_mut();
        if n.len() == ARENA_NOTED {
            n.pop_front();
        }
        n.push_back((address, view, *desc));
    });
}

/// At the end of a place on this thread (`crate::streamed::placed`, with
/// the place's physical chunks): the arena textures noted on this thread
/// since its last place that lie in one of them break the premise; the
/// notes go, whatever they were.
pub(crate) fn placed_arena_textures(chunks: &[(usize, usize)]) {
    let notes = ARENA_NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
    for (address, view, desc) in notes {
        let at = address as usize;
        if chunks.iter().any(|&(c, n)| at >= c && at - c < n) {
            in_chunk(address, view, &desc);
        }
    }
}

/// A texture of the title's in a resource's chunk ([`arena_texture`]).
/// Beside the premise's count, each kind and description is said the first
/// time it is seen, so a run names what the title makes there (the first
/// [`ARENA_SAID`] of them).
fn in_chunk(address: u64, view: bool, desc: &[u32; 14]) {
    let kind = if view { "view" } else { "object" };
    premise(ARENA, || format!("a texture {kind} at {address:#x}, in a resource's chunk, of description {desc:x?}"));
    let mut seen = ARENA_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < ARENA_SAID && seen.insert((view, *desc)) {
        tracing::debug!(
            "mip handles: a texture {kind} in a resource's chunk of a description not seen there before \
             (number {} of at most {ARENA_SAID} said): at {address:#x}, description {desc:x?}",
            seen.len()
        );
    }
}

/// How many distinct textures in a resource's chunk [`in_chunk`] says.
const ARENA_SAID: usize = 64;
static ARENA_SEEN: Mutex<BTreeSet<(bool, [u32; 14])>> = Mutex::new(BTreeSet::new());

/// The arena textures a thread notes at most until its next place ends:
/// the oldest go first (a thread that never places, a view writer, holds
/// no more).
const ARENA_NOTED: usize = 256;

thread_local! {
    /// The arena textures not in a placed chunk made on this thread since
    /// its last place ended ([`arena_texture`]): address, view, description.
    static ARENA_NOTES: std::cell::RefCell<VecDeque<(u64, bool, [u32; 14])>> =
        const { std::cell::RefCell::new(VecDeque::new()) };
}

/// The drain sent the uploads queued ahead of `handle`'s exchange
/// (`Host::mips_send`, after its list is on the graphics queue): a loaded
/// handle's levels are read on the card from here on ([`level_image`]),
/// and its upload memory goes.
pub(crate) fn sent(handle: u64) {
    let moved_from = with_mips(|m| {
        if let Ok(r) = record(m, handle)
            && let Some(l) = r.loaded.as_mut()
        {
            l.unsent = None;
            l.sent = true;
            // A move's copy is on the queue too: the texture shown is read
            // from here on, and the one before it goes after the lock.
            return l.moved_from.take();
        }
        None
    });
    drop(moved_from);
}

/// A reader's plain image of title level `level` of loaded handle
/// `handle`'s texture: tight rows (of blocks), slices in order. From its
/// upload memory while the drain has not sent its upload; else copied on
/// the card into a read-back buffer by a list of the layer's own on the
/// graphics queue, behind the upload, with a fence of its own, which this
/// thread waits for (`Host::read_now`). The texture is in its resting
/// state, which a copy reads, as no list moves a texture with no object.
/// None, with the premise said: not a live loaded handle, a texture with a
/// resource object (its state is the title's lists'), a level not held.
pub fn level_image(handle: u64, level: u32) -> Option<CpuImage> {
    let _zone = simone_tracy::zone!("mips: a loaded level's image");
    enum Got {
        Image(CpuImage),
        Card(Arc<Hosted>, Plan),
    }
    let got = with_mips(|m| {
        let r = match record(m, handle) {
            Ok(r) => r,
            Err(kind) => {
                premise(kind, || format!("level_image({handle:#x}, {level})"));
                return None;
            }
        };
        let texinfo = r.range.texinfo;
        let Some(l) = r.loaded.as_ref() else {
            premise(OTHER_KIND, || format!("level_image({handle:#x}, {level}) of a mip handle"));
            return None;
        };
        if l.objects > 0 {
            premise(READ_OBJECT, || {
                format!("level {level} of loaded texture {texinfo:#x} (handle {handle:#x}) asked for: it has a resource object")
            });
            return None;
        }
        let Some((_, shape, hosted)) = r.shown.clone() else {
            premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it has no texture"));
            return None;
        };
        let Some(plan) = plan(&shape, &hosted, level) else {
            premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it does not hold it"));
            return None;
        };
        match &l.unsent {
            Some(u) => {
                // Each piece where the detiling put it.
                let mut at = Vec::with_capacity(plan.parts.len());
                for &(sub, _) in &plan.parts {
                    let Some(&(_, f)) = u.copies.iter().find(|c| c.0 == sub) else {
                        premise(NOT_READ, || {
                            format!("level {level} of loaded handle {handle:#x} asked for: subresource {sub} was not detiled")
                        });
                        return None;
                    };
                    at.push((sub, f));
                }
                // SAFETY: the upload memory's mapping holds each footprint
                // (the buffer is kept under the lock held here).
                let bytes = unsafe { tight(u.base, &at, plan.rows, plan.row_bytes) };
                add(IMAGES_UPLOAD, 1);
                Some(Got::Image(plan.image(bytes)))
            }
            // (After a move whose copy the drain has not sent, the texture
            // it showed before: the one it shows is not filled yet.)
            None if l.sent => Some(Got::Card(l.moved_from.clone().unwrap_or(hosted), plan)),
            None => {
                premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it had no upload memory"));
                None
            }
        }
    })?;
    let (hosted, plan) = match got {
        Got::Image(image) => return Some(image),
        Got::Card(hosted, plan) => (hosted, plan),
    };
    let began = std::time::Instant::now();
    let read = crate::host::host()
        .zip(hosted.made())
        .and_then(|(host, texture)| host.read_now(texture, &plan.parts, plan.total));
    add(WAIT_US, began.elapsed().as_micros() as u64);
    let Some(bytes) = read else {
        premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} could not be read back from the card"));
        return None;
    };
    add(IMAGES_CARD, 1);
    // SAFETY: the read-back buffer's bytes hold each footprint.
    let bytes = unsafe { tight(bytes.as_ptr(), &plan.parts, plan.rows, plan.row_bytes) };
    Some(plan.image(bytes))
}

/// The first `len` bytes of loaded handle `handle`'s memory as the title
/// placed them (fewer where the texture is smaller), for title code that
/// reads a texture's memory itself, with no layout object (`apps/simone`
/// `mips.rs` `rows_from_memory`): the plain images ([`level_image`]) of the
/// levels that begin there, each put back by the layout the bytes came in
/// (`simone_formats::texture::Layout::tile`). What the layout leaves
/// between levels is zero. None, with the premise said: not a live loaded
/// handle, a level's image not to be had, a layout with no address for an
/// element.
pub fn memory_start(handle: u64, len: usize) -> Option<Vec<u8>> {
    let _zone = simone_tracy::zone!("mips: a loaded texture's memory rebuilt");
    let layout = with_mips(|m| match record(m, handle) {
        Ok(r) if r.loaded.is_some() => r.shown.as_ref().map(|(_, shape, _)| shape.layout().clone()),
        _ => None,
    });
    let Some(layout) = layout else {
        premise(NOT_READ, || format!("the memory of loaded handle {handle:#x} asked for: it has no texture"));
        return None;
    };
    let len = len.min(layout.size as usize);
    let three_d = layout.desc.dimension == simone_formats::texture::Dimension::Tex3d;
    let slices = if three_d { 1 } else { layout.slices };
    let mut tiled = vec![0u8; layout.size as usize];
    for level in 0..layout.desc.mips.min(layout.mips.len() as u32) {
        let mut image = None;
        for slice in 0..slices {
            if place(&layout, level, slice).0 >= len as u64 {
                continue;
            }
            if image.is_none() {
                image = Some(level_image(handle, level)?);
            }
            let i = image.as_ref()?;
            let slice_bytes = i.row_bytes as usize * i.rows as usize;
            let rows = if three_d { i.bytes.get(..) } else { i.bytes.get(slice as usize * slice_bytes..) };
            let put = rows.map(|rows| layout.tile(&mut tiled, level, slice, rows, i.row_bytes as usize, slice_bytes));
            if !matches!(put, Some(Ok(()))) {
                premise(NOT_READ, || {
                    format!("the memory of loaded handle {handle:#x} asked for: level {level} of slice {slice} is not put back by its layout ({put:?})")
                });
                return None;
            }
        }
    }
    tiled.truncate(len);
    Some(tiled)
}

/// A level's subresources, one per slice, and their footprints packed in a
/// read-back buffer of `total` bytes; the rows of each depth slice of a
/// subresource and the bytes of a row with no padding; the level's size.
struct Plan {
    parts: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    total: u64,
    rows: u32,
    row_bytes: u32,
    width: u32,
    height: u32,
    depth: u32,
}

impl Plan {
    fn image(&self, bytes: Vec<u8>) -> CpuImage {
        CpuImage {
            bytes: bytes.into(),
            width: self.width,
            height: self.height,
            depth: self.depth,
            row_bytes: self.row_bytes,
            rows: self.rows,
        }
    }
}

/// The [`Plan`] of title level `level` of `hosted` (of `shape`).
fn plan(shape: &Shape, hosted: &Hosted, level: u32) -> Option<Plan> {
    let host = crate::host::host()?;
    let d = hosted.desc();
    let three_d = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let slices = if three_d { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    let (base, _) = shape.levels();
    let mut parts = Vec::with_capacity(slices as usize);
    let (mut total, mut rows, mut row_bytes) = (0u64, 0u32, 0u64);
    for slice in 0..slices {
        let sub = subresource(shape, hosted, level, slice)?;
        let mut f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut bytes = 0u64;
        total = total.next_multiple_of(PLACEMENT);
        // SAFETY: outputs for one subresource.
        unsafe {
            host.device.GetCopyableFootprints(d, sub, 1, total, Some(&mut f), Some(&mut rows), Some(&mut row_bytes), Some(&mut bytes));
        }
        if bytes == u64::MAX || bytes == 0 {
            return None;
        }
        total += bytes;
        parts.push((sub, f));
    }
    let host_level = level.checked_sub(base)?;
    let depth = if three_d { (u32::from(d.DepthOrArraySize) >> host_level).max(1) } else { slices };
    Some(Plan {
        parts,
        total,
        rows,
        row_bytes: u32::try_from(row_bytes).ok()?,
        width: u32::try_from((d.Width >> host_level).max(1)).ok()?,
        height: (d.Height >> host_level).max(1),
        depth,
    })
}

/// The pieces `parts` (footprints from `base`) as one plain image: per
/// piece, per depth slice, `rows` rows of `row_bytes`.
///
/// # Safety
/// `base` holds every footprint.
unsafe fn tight(base: *const u8, parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)], rows: u32, row_bytes: u32) -> Vec<u8> {
    let (rows, row_bytes) = (rows as usize, row_bytes as usize);
    let mut out = Vec::with_capacity(parts.iter().map(|(_, f)| f.Footprint.Depth as usize * rows * row_bytes).sum());
    for (_, f) in parts {
        let pitch = f.Footprint.RowPitch as usize;
        for row in 0..f.Footprint.Depth as usize * rows {
            // SAFETY: the caller's.
            let from = unsafe { std::slice::from_raw_parts(base.add(f.Offset as usize + row * pitch), row_bytes) };
            out.extend_from_slice(from);
        }
    }
    out
}

/// At the end of a place on this thread (`crate::streamed::placed`, with
/// the place's chunks, title addresses and bytes): the 4 KiB pages of the
/// streaming arena that lie wholly inside the ranges of the loaded
/// textures handed out on this thread since its last place, ranges that
/// touch taken as one, sorted and apart. A range is taken only while its
/// handle lives and when it lies inside one of the chunks and the arena;
/// the thread's notes go here whatever they were.
pub(crate) fn placed_pages(chunks: &[(usize, usize)]) -> Vec<(usize, usize)> {
    const SMALL: usize = 4096;
    let notes = NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
    if notes.is_empty() {
        return Vec::new();
    }
    let live: Vec<bool> = with_mips(|m| notes.iter().map(|&(h, ..)| record(m, h).is_ok_and(|r| r.loaded.is_some())).collect());
    let mut ranges = Vec::with_capacity(notes.len());
    for (&(_, at, len), live) in notes.iter().zip(live) {
        if !crate::pager::in_arena(at, len.max(1)) {
            add(OUTSIDE_ARENA, 1);
            add(OUTSIDE_BYTES, len as u64);
            continue;
        }
        if !live || !chunks.iter().any(|&(c, n)| at >= c && at + len <= c + n) {
            add(NOTES_UNUSED, 1);
            continue;
        }
        ranges.push((at, at + len));
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges {
        match merged.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    let noted: usize = merged.iter().map(|&(a, b)| b - a).sum();
    let pages: Vec<(usize, usize)> = merged
        .into_iter()
        .filter_map(|(a, b)| {
            let (a, b) = (a.next_multiple_of(SMALL), b / SMALL * SMALL);
            (a < b).then_some((a, b))
        })
        .collect();
    let given: usize = pages.iter().map(|&(a, b)| b - a).sum();
    add(SHARED_BYTES, (noted - given) as u64);
    pages
}

/// Bytes of loaded textures' pages given up since the start ([`given_up`]),
/// in every build.
static GIVEN_UP: AtomicU64 = AtomicU64::new(0);

/// The pages [`placed_pages`] gave were given up to the system: `discarded`
/// bytes by `DiscardVirtualMemory`, `reset` by `MEM_RESET`, `refused` by
/// neither (said once).
pub(crate) fn given_up(discarded: u64, reset: u64, refused: u64) {
    GIVEN_UP.fetch_add(discarded + reset, Relaxed);
    add(DISCARDED_BYTES, discarded);
    add(RESET_BYTES, reset);
    if refused > 0 {
        premise(NOT_GIVEN, || format!("{refused:#x} bytes of loaded textures' pages the system would not take back"));
    }
}

/// [`GIVEN_UP`].
pub(crate) fn given_up_bytes() -> u64 {
    GIVEN_UP.load(Relaxed)
}

/// The premises ([`premise`]): a handle not known (not of a handle's
/// shape, or never handed out); used after its release; a view or object
/// of another description than the handle's; bytes landing past a
/// buffer, at a handle, or twice in a buffer (requests that overlap); a
/// buffer never completed; a level's place in the layout disagreeing with a read
/// or a loaded texture's bytes; a read or issue with no change open; a
/// handle of one kind used as the other; an object at a loaded handle in a
/// layout that writes; a loaded handle's object mapped; a texture view or
/// object in the streaming arena; a CPU reader's texture with an object; a
/// level not read back; pages the system would not take back; of the kept
/// textures (module comment): a mip texture with no name; a name found
/// with another description; a read of a change answered from the store; a
/// piece detiled again that differs from what filled the found texture; no
/// budget reported for the card.
const UNKNOWN: usize = 0;
const STALE: usize = 1;
const OTHER_DESC: usize = 2;
const OUTSIDE: usize = 3;
const UNLANDED: usize = 4;
const PLACE: usize = 5;
const NO_CHANGE: usize = 6;
const OTHER_KIND: usize = 7;
const LAYOUT: usize = 8;
const MAPPED: usize = 9;
const ARENA: usize = 10;
const READ_OBJECT: usize = 11;
const NOT_READ: usize = 12;
const NOT_GIVEN: usize = 13;
const KEPT_UNNAMED: usize = 14;
const KEPT_OTHER_DESC: usize = 15;
const KEPT_READ: usize = 16;
const KEPT_DIFFERENT: usize = 17;
const KEPT_NO_BUDGET: usize = 18;
const PREMISES: usize = 19;
const PREMISE_NAMES: [&str; PREMISES] = [
    "a handle not known",
    "a handle used after its release",
    "a view or an object of another description than the handle's",
    "bytes landing past a transient buffer, at a handle, or twice in a buffer",
    "a buffer never completed (a view of levels whose reads have not landed, a release with reads to land, a failed read)",
    "a level's place in the layout disagreeing with a read's or a loaded texture's bytes or size",
    "a read or an issue with no change open",
    "a handle of one kind used as the other (a mip handle's call with a loaded handle, or the reverse)",
    "a resource object at a loaded handle asked for in a layout that writes",
    "a loaded handle's resource object mapped",
    "a texture view or object in a resource's chunk of the streaming arena (must be none: loaded textures are at their handles)",
    "a CPU reader's loaded texture with a resource object (its state is the title's lists')",
    "a loaded texture's level not read back",
    "loaded textures' pages the system would not take back",
    "a mip texture with no name (no file record for its texinfo, or the texinfo before its file's table): never kept",
    "a name found in the store with another description than the change's (the name does not name one texture)",
    "a read made for a change answered from the store",
    "a piece of a found texture detiled again differs from what filled it (SIMONE_KEPT_CHECK; expected 0)",
    "no budget reported for the card's memory (nothing is kept)",
];
/// Since the start, in every build.
static WRONG: [AtomicU64; PREMISES] = [const { AtomicU64::new(0) }; PREMISES];

/// A premise of the design found wrong: counted, said once per kind (with
/// `what`), in every build.
fn premise(kind: usize, what: impl FnOnce() -> String) {
    if WRONG[kind].fetch_add(1, Relaxed) == 0 {
        tracing::warn!(
            "mip handles: a premise is wrong: {}: {} (said once; counted in the line \"mip handles: premises\")",
            PREMISE_NAMES[kind],
            what()
        );
    }
}

// Per-frame counts (diagnostics builds).
const HANDED_WHOLE: usize = 0;
const HANDED_IN_PLACE: usize = 1;
const GROWN: usize = 2;
const SHRUNK: usize = 3;
const RELEASED: usize = 4;
const READS: usize = 5;
const READ_BYTES: usize = 6;
const DETILED_BYTES: usize = 7;
const CARD_COPIES: usize = 8;
const CARD_BYTES: usize = 9;
const VIEWS: usize = 10;
const VIEWS_DEVICE: usize = 11;
const EXCHANGED: usize = 12;
const SLOTS_REMADE: usize = 13;
const OBJECTS_ASKED: usize = 14;
const NO_UPLOAD: usize = 15;
const NOT_DETILED: usize = 16;
const LOADED_HANDED: usize = 17;
const LOADED_RELEASED: usize = 18;
const LOADED_BYTES: usize = 19;
const UNNAMED: usize = 20;
const OBJECTS_MADE: usize = 21;
const IMAGES_UPLOAD: usize = 22;
const IMAGES_CARD: usize = 23;
const WAIT_US: usize = 24;
const DISCARDED_BYTES: usize = 25;
const RESET_BYTES: usize = 26;
const SHARED_BYTES: usize = 27;
const OUTSIDE_ARENA: usize = 28;
const OUTSIDE_BYTES: usize = 29;
const NOTES_UNUSED: usize = 30;
const FROM_SHOWN: usize = 31;
const FROM_KEPT: usize = 32;
const NOT_FOUND: usize = 33;
const READS_SAVED: usize = 34;
const READ_BYTES_SAVED: usize = 35;
const KEPT_ENTERED: usize = 36;
const DROPPED: usize = 37;
const DROPPED_BYTES: usize = 38;
const SUPERSEDED: usize = 39;
const NOT_INDEXED: usize = 40;
const CHECK_COMPARED: usize = 41;
const CHECK_DIFFERENT: usize = 42;
const CHECK_UNCOMPARED: usize = 43;
const COUNTS: usize = 44;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
fn add(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[i].fetch_add(n, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n, &FRAME);
}

/// The drain made `n` slots showing a handle again (`Host::texture_send`).
pub(crate) fn remade(n: u64) {
    add(SLOTS_REMADE, n);
}

// The minute line's sums, in every build ([`minute`]): storage reads into
// transient buffers and their bytes, reads not made for a change answered
// from the store; changes answered from a kept texture, from a shown one,
// not found; bytes detiled into upload memory; ops taken by submissions and
// the most one took; kept textures dropped for the card's budget; and the
// time on the submitting thread in `Host::mips_send` and
// `Host::texture_drain` (nanoseconds: the total, the longest call, the
// calls; the drains' uploads); heaps emptied of their kept textures for the
// budget, and those textures' bytes (they are among the dropped).
const M_READS: usize = 0;
const M_READ_BYTES: usize = 1;
const M_READS_SAVED: usize = 2;
const M_READ_BYTES_SAVED: usize = 3;
const M_FROM_KEPT: usize = 4;
const M_FROM_SHOWN: usize = 5;
const M_NOT_FOUND: usize = 6;
const M_UPLOAD_BYTES: usize = 7;
const M_OPS: usize = 8;
const M_OPS_MOST: usize = 9;
const M_DROPPED: usize = 10;
const M_DROPPED_BYTES: usize = 11;
const M_SEND_NS: usize = 12;
const M_SEND_MOST_NS: usize = 13;
const M_SENDS: usize = 14;
const M_DRAIN_NS: usize = 15;
const M_DRAIN_MOST_NS: usize = 16;
const M_DRAINS: usize = 17;
const M_DRAIN_UPLOADS: usize = 18;
const M_HEAPS_EMPTIED: usize = 19;
const M_HEAP_DROPPED_BYTES: usize = 20;
// (The mover's sums are with its own line, `crate::texheap` `V_*`.)
const M_COUNTS: usize = 21;

static MINUTE: crate::minute::Sums<M_COUNTS> = crate::minute::Sums::new();
static MINUTE_GATE: crate::minute::Gate = crate::minute::Gate::new();

/// `Host::mips_send` took `elapsed` on the submitting thread (every call,
/// also one with nothing queued).
pub(crate) fn send_took(elapsed: std::time::Duration) {
    let ns = elapsed.as_nanos() as u64;
    MINUTE.add(M_SEND_NS, ns);
    MINUTE.most(M_SEND_MOST_NS, ns);
    MINUTE.add(M_SENDS, 1);
    crate::frametrace::add(crate::frametrace::Count::MipsSendUs, ns / 1000);
}

/// `Host::texture_drain` took `elapsed` on the submitting thread, with
/// `uploads` uploads of the texture events in its list.
pub(crate) fn drain_took(elapsed: std::time::Duration, uploads: usize) {
    let ns = elapsed.as_nanos() as u64;
    MINUTE.add(M_DRAIN_NS, ns);
    MINUTE.most(M_DRAIN_MOST_NS, ns);
    MINUTE.add(M_DRAINS, 1);
    MINUTE.add(M_DRAIN_UPLOADS, uploads as u64);
    crate::frametrace::add(crate::frametrace::Count::DrainUs, ns / 1000);
    crate::frametrace::add(crate::frametrace::Count::DrainUploads, uploads as u64);
}

/// The minute line's text, from the sums `s` and the kept textures' bytes.
fn minute_text(s: &[u64; M_COUNTS], kept: u64) -> String {
    use crate::minute::mb;
    let ms = |ns: u64| ns as f64 / 1e6;
    format!(
        "mip textures, last minute: reads {} ({} MB), reads not made {} ({} MB); changes answered \
         from a kept texture {}, from a shown texture {}, not found {}; uploaded {} MB, {} queued \
         ops (most in one submission {}); kept now {} MB, dropped for the card's budget {} ({} \
         MB), of them {} MB to empty {} heaps; mips_send {} calls, total {:.1} ms, longest {:.2} \
         ms; texture_drain {} calls with {} uploads, total {:.1} ms, longest {:.2} ms",
        s[M_READS],
        mb(s[M_READ_BYTES]),
        s[M_READS_SAVED],
        mb(s[M_READ_BYTES_SAVED]),
        s[M_FROM_KEPT],
        s[M_FROM_SHOWN],
        s[M_NOT_FOUND],
        mb(s[M_UPLOAD_BYTES]),
        s[M_OPS],
        s[M_OPS_MOST],
        mb(kept),
        s[M_DROPPED],
        mb(s[M_DROPPED_BYTES]),
        mb(s[M_HEAP_DROPPED_BYTES]),
        s[M_HEAPS_EMPTIED],
        s[M_SENDS],
        ms(s[M_SEND_NS]),
        ms(s[M_SEND_MOST_NS]),
        s[M_DRAINS],
        s[M_DRAIN_UPLOADS],
        ms(s[M_DRAIN_NS]),
        ms(s[M_DRAIN_MOST_NS]),
    )
}

/// Every build's minute line, at INFO (a release build's log has no other
/// word of the streamed textures). No lock: the sums are atomics, the kept
/// bytes the copy of the last submission ([`kept_now`]).
fn minute() {
    if MINUTE_GATE.due(crate::host::now_ms()).is_none() {
        return;
    }
    tracing::info!("{}", minute_text(&MINUTE.take(), kept_now()));
}

#[cfg(test)]
mod minute_tests {
    use super::*;

    #[test]
    fn the_minute_line_says_counts_megabytes_and_milliseconds() {
        const MIB: u64 = 1 << 20;
        let mut s = [0u64; M_COUNTS];
        s[M_READS] = 640;
        s[M_READ_BYTES] = 96 * MIB;
        s[M_READS_SAVED] = 200;
        s[M_READ_BYTES_SAVED] = 30 * MIB;
        s[M_FROM_KEPT] = 150;
        s[M_FROM_SHOWN] = 50;
        s[M_NOT_FOUND] = 400;
        s[M_UPLOAD_BYTES] = 120 * MIB;
        s[M_OPS] = 900;
        s[M_OPS_MOST] = 37;
        s[M_DROPPED] = 12;
        s[M_DROPPED_BYTES] = 48 * MIB;
        s[M_SEND_NS] = 250_400_000;
        s[M_SEND_MOST_NS] = 7_250_000;
        s[M_SENDS] = 24_000;
        s[M_DRAIN_NS] = 31_000_000;
        s[M_DRAIN_MOST_NS] = 1_500_000;
        s[M_DRAINS] = 80;
        s[M_DRAIN_UPLOADS] = 95;
        s[M_HEAPS_EMPTIED] = 2;
        s[M_HEAP_DROPPED_BYTES] = 40 * MIB;
        assert_eq!(
            minute_text(&s, 1500 * MIB),
            "mip textures, last minute: reads 640 (96 MB), reads not made 200 (30 MB); changes \
             answered from a kept texture 150, from a shown texture 50, not found 400; uploaded \
             120 MB, 900 queued ops (most in one submission 37); kept now 1500 MB, dropped for the \
             card's budget 12 (48 MB), of them 40 MB to empty 2 heaps; mips_send 24000 calls, total \
             250.4 ms, longest 7.25 ms; texture_drain 80 calls with 95 uploads, total 31.0 ms, \
             longest 1.50 ms"
        );
    }
}

/// The periodic line, beside the allocator's (`crate::host`): in every build
/// the minute line ([`minute`]); in a diagnostics build the handles' counts
/// per frame; in every build the premises found wrong since the start, when
/// one of the counts moved since the line last said them.
pub(crate) fn line(frames: f64) {
    minute();
    #[cfg(feature = "diagnostics")]
    {
        let c: [f64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed) as f64 / frames);
        let mb = |i: usize| c[i] / 1e6;
        if c.iter().any(|&n| n > 0.0) {
            let (live, buffers) = with_mips(|m| (m.slots.iter().filter(|s| s.record.is_some()).count(), m.buffers.len()));
            tracing::debug!(
                "mip handles per frame: handed out {:.2} whole, {:.2} in place; level sets grown {:.2}, shrunk {:.2}; \
                 released {:.2}; reads into transient buffers {:.2}, {:.2} MB; detiled {:.2} MB (reads with no upload \
                 memory {:.2}, slices not detiled {:.2}); card copies {:.1} subresources, {:.2} MB; views of handles \
                 {:.1}, through device 0x230 {:.2}; textures exchanged {:.2}, slots made again {:.1}; resource \
                 objects asked for at a handle {:.2}; now {live} handles, {buffers} buffers waiting for bytes",
                c[HANDED_WHOLE],
                c[HANDED_IN_PLACE],
                c[GROWN],
                c[SHRUNK],
                c[RELEASED],
                c[READS],
                mb(READ_BYTES),
                mb(DETILED_BYTES),
                c[NO_UPLOAD],
                c[NOT_DETILED],
                c[CARD_COPIES],
                mb(CARD_BYTES),
                c[VIEWS],
                c[VIEWS_DEVICE],
                c[EXCHANGED],
                c[SLOTS_REMADE],
                c[OBJECTS_ASKED],
            );
            let images = c[IMAGES_CARD].max(f64::MIN_POSITIVE);
            tracing::debug!(
                "loaded handles per frame: handed out {:.2}, released {:.2} ({:.2} named by nothing when made); detiled at the place {:.2} MB; resource objects made at a handle {:.2}; level images from upload memory {:.2}, read back from the card {:.2} (waited {:.3} ms each); pages given up {:.3} MB (discarded {:.3}, reset {:.3}); texture bytes on shared pages {:.3} MB; textures outside the arena {:.2} ({:.3} MB); noted textures not taken (released, or outside the place's chunks) {:.2}",
                c[LOADED_HANDED],
                c[LOADED_RELEASED],
                c[UNNAMED],
                mb(LOADED_BYTES),
                c[OBJECTS_MADE],
                c[IMAGES_UPLOAD],
                c[IMAGES_CARD],
                c[WAIT_US] / 1e3 / images,
                mb(DISCARDED_BYTES) + mb(RESET_BYTES),
                mb(DISCARDED_BYTES),
                mb(RESET_BYTES),
                mb(SHARED_BYTES),
                c[OUTSIDE_ARENA],
                mb(OUTSIDE_BYTES),
                c[NOTES_UNUSED],
            );
        }
        let (kept, kept_bytes, stored) = with_mips(|m| (m.store.kept.len(), m.store.kept_bytes, m.store.by_name.len()));
        let found = [FROM_SHOWN, FROM_KEPT, NOT_FOUND, KEPT_ENTERED, DROPPED, CHECK_COMPARED, CHECK_UNCOMPARED];
        if kept > 0 || found.iter().any(|&i| c[i] > 0.0) {
            let card = crate::cardmem::figures().map_or("not reported".to_owned(), |f| {
                let heaps = crate::texheap::bytes().map_or(String::new(), |[heaps, taken]| {
                    format!(
                        "; the host textures' heaps: {} MB, {} MB of them free ({} MB asked free by the budget now)",
                        heaps >> 20,
                        heaps.saturating_sub(taken) >> 20,
                        (f.used + f.reserve()).saturating_sub(f.target()) >> 20
                    )
                });
                format!(
                    "{} MB in use against a target of {} MB (a budget of {} MB, the reserve {} MB){heaps}",
                    f.used >> 20,
                    f.target() >> 20,
                    f.budget >> 20,
                    f.reserve() >> 20
                )
            });
            tracing::debug!(
                "kept mip textures per frame: changes answered from a shown texture {:.2}, from a kept one {:.2}, not \
                 found {:.2}; reads not made {:.2}, {:.2} MB; textures kept {:.2}, dropped for the limit {:.2} ({:.2} \
                 MB), kept ones replaced by a new texture of their name {:.2}, new textures of a name shown elsewhere \
                 (not indexed) {:.2}; the check: pieces compared {:.1}, different {:.2} (expected 0), with nothing to \
                 compare {:.1}; now {kept} kept textures, {:.1} MB, {} shown; the card: {card}",
                c[FROM_SHOWN],
                c[FROM_KEPT],
                c[NOT_FOUND],
                c[READS_SAVED],
                mb(READ_BYTES_SAVED),
                c[KEPT_ENTERED],
                c[DROPPED],
                mb(DROPPED_BYTES),
                c[SUPERSEDED],
                c[NOT_INDEXED],
                c[CHECK_COMPARED],
                c[CHECK_DIFFERENT],
                c[CHECK_UNCOMPARED],
                kept_bytes as f64 / 1e6,
                stored - kept,
            );
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = frames;
    // Said when a count moved since the line last said them: the counts
    // only rise, so their sum tells.
    static SAID: AtomicU64 = AtomicU64::new(0);
    let wrong: [u64; PREMISES] = std::array::from_fn(|i| WRONG[i].load(Relaxed));
    let sum: u64 = wrong.iter().sum();
    if sum != SAID.swap(sum, Relaxed) {
        let all: Vec<String> =
            wrong.iter().zip(PREMISE_NAMES).filter(|(n, _)| **n > 0).map(|(n, name)| format!("{name} {n}")).collect();
        tracing::warn!("mip handles: premises found wrong since the start (each said once): {}", all.join("; "));
    }
}
