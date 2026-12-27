//! `SIMONE_DEFER_RECORD`: the title's list calls are noted first and made later.
//!
//! Without the switch (the default) every method of a title list reaches the
//! draw state and the host list as the title calls it, on the title's thread.
//! With `SIMONE_DEFER_RECORD=close` a list made after the start has the method
//! table of this module in the places listed in [`METHODS`] and
//! [`NEWER_METHODS`]. Such a method does not translate or record. It copies
//! what the call hands over into the list's [`Stream`] as a [`Cmd`]. The
//! stream is replayed, in order and on the same thread, when the title closes
//! the list ([`settle`], from `close`). Replay calls the same functions that
//! the immediate path calls, so the host command stream is the same.
//!
//! What a call hands over and the title may change or free before the close
//! is copied at the call:
//!
//! * arrays (barriers, barrier groups with their records, viewports,
//!   scissors, handles, root constants, vertex views, copy locations and
//!   boxes, clear rectangles): into the stream's word arena, by value;
//! * the view records at render target and depth handles (`set_targets`,
//!   clears): into the stream's records, read at the call, as the host list is
//!   given the views the handles named then;
//! * the hand-off of the title's table fills (`crate::tablefill::note`): the
//!   bind takes it at the call, and the replay puts it back for that bind;
//! * the size of a root view (`crate::rootsize::bound`): taken at the call;
//! * pipelines and descriptor heaps (raw object pointers that the state
//!   keeps): held with a reference until the replay is done;
//! * the counts and the probe of the draw entry points (`count_draw`,
//!   `skip_draws`) stay at the call.
//!
//! Methods that do not reach the state or the host list, or that give the
//! title a value at once, run at once: the query, release, parent and type
//! methods, the root signature, depth order and shading rate no-ops, the
//! driver hint, and `Close` and `Reset` themselves (which first replay what
//! is waiting). `AllocateUpload` makes its block and returns the address at
//! once. Only its note in the draw state waits, in order with the other
//! commands.
//!
//! Anything else that asks for a list's host list or state in the middle of a
//! recording (`host_list`, `with_state`, `with_recording`, and the submission
//! functions) replays what is waiting first ([`settle`]), so it sees what the
//! title has recorded so far, as without the switch.
//!
//! **`SIMONE_DEFER_RECORD=worker`.** The close does not replay. It hands the
//! list's stream to the replay pool ([`Pool`]: `SIMONE_DEFER_WORKERS` threads
//! named "simone-replay N", one first-in first-out queue) as a [`Job`] and
//! returns at once. A pool thread makes the calls on the list's host list and
//! then closes it. Everything that needs the list's host list or state waits
//! until the job is done ([`settle`], the title's `ExecuteCommandLists`
//! before it takes any lock, `Release`): the list's [`Recording`] counts the
//! jobs in flight, and a waiter that finds its list's job still queued makes
//! it itself ([`wait_flight`]) instead of sleeping. A pool thread that makes
//! calls has its own thread-locals, so what a replay reads from them is
//! carried in the stream: the hand-off of the table fills, the sizes of root
//! views, the recording scope and the render phase of the title
//! ([`Cmd::Scope`], [`Cmd::Phase`]). The unit of the pool's work is a range of
//! one stream: a later step can cut a stream into chunks, one job each, with
//! the list's count of jobs in flight counting the chunks.
//!
//! **`SIMONE_DEFER_RECORD=chunks`.** The close cuts the stream of a long list
//! into chunks of `SIMONE_DEFER_CHUNK` draw-type commands (default 200) and
//! gives each chunk to the pool as a job of its own, so that one list is
//! replayed on several threads at once. The module [`chunks`] says where the
//! stream may be cut. A chunk is replayed into a host list of its own, as
//! the part of a list after a wait for a memory value is. The first chunk
//! uses the list's own host list and draw state. Each later chunk starts from
//! a new draw state and a new host list, and begins with the commands that
//! make the state the title had at the cut: the last command of each kind
//! and root slot from the commands before the chunk ([`chunks::Carry`]). When
//! the last chunk is done, its thread joins the host lists of the chunks, in
//! order, into the parts of the list ([`assemble`]), and the list's flight
//! ends. The title's submission then sends the host lists in order, as it
//! sends the parts of a list cut at waits. A list that was replayed in part
//! before its close (a hook asked for its host list in the middle of the
//! recording) has a state that the commands do not show, and is not cut.
//!
//! **`SIMONE_DEFER_RECORD=stream`.** As `chunks`, but the cut is made while the
//! title records. Each call is also shown to a [`chunks::Carry`] (on the
//! title's thread), which keeps what the draw state would hold. When the
//! list's stream has `SIMONE_DEFER_CHUNK` draw-type commands and a cut is
//! allowed, the stream is given to the pool as a chunk at once, and the next
//! stream of the list starts with the commands that set that state again
//! ([`chunks::Carry::prefix`], with the heaps and the pipeline held by the
//! new stream). The close gives the last chunk and lets go of the group's
//! one extra unit; the chunks are joined when all are done. While chunks are
//! in flight the list is *open*: its calls are still noted
//! ([`Recording::open`]). A call that needs the list's host list in the middle
//! of the recording ([`settle`]) ends the streaming ([`flush_open`]): the
//! chunks are joined, the list goes on in a new host list and draw state as
//! after a cut at a wait, and the stream that waits (which starts with the
//! commands of its state) is made there.
//!
//! **`SIMONE_DEFER_HOOKS=1`** (with `chunks` or `stream`). A hook of the layer
//! that records host work into the title's list in the middle of its recording
//! (the DLSS and FSR dispatch, the ray-tracing builds and copies: `crate::dlss`,
//! `crate::fsr`, `crate::rt`) needs the list's host list, so it replays what is
//! waiting first ([`settle`]) and the list is then not cut. With the switch, such
//! a hook records its work at its call, on the title's thread, as before, but
//! into a host list of its own ([`in_part`]). Everything the hook reads (title
//! memory, the layer's maps, the shadow copies) is read at the call, as before.
//! Only the place of the commands changes: a [`Cmd::Hook`] in the stream stands
//! where the hook was called, and its replay ([`super::splice`]) closes the
//! host list so far, puts the hook's host list after it as a part of the title's
//! list, and goes on in a new host list that is given the draw state again, as a
//! cut at a wait for a memory value is. The part runs in the order the stream
//! has it, so the stream is cut as any other.
//!
//! The commands are `Copy` and `Send` and hold no pointer into the title's
//! memory that the call does not own. (A [`Cmd::Hook`] names a place in the
//! stream's hooks, which hold what the hook recorded.)

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{
    AtomicU32, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Instant;

use super::{Barrier, CopyLocation, List, Rect, This, state};
use crate::descriptor::RtvRecord;
use crate::draw::{IndexView, VertexView};

mod chunks;

/// A line of the report: at the info level with `SIMONE_CARD_TIMES`, which
/// prints the report's lines of the phases, else at the debug level.
macro_rules! say {
    ($($t:tt)*) => {
        if crate::cardzones::times() {
            tracing::info!($($t)*)
        } else {
            tracing::debug!($($t)*)
        }
    };
}

/// What `SIMONE_DEFER_RECORD` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    /// The title's calls reach the state and the host list at once.
    Off,
    /// They are noted and made when the title closes the list.
    Close,
    /// They are noted, and a pool thread makes them after the title closes
    /// the list.
    Worker,
    /// As `Worker`, with the calls of a long list cut into chunks that
    /// several pool threads make at once.
    Chunks,
    /// As `Chunks`, with the cuts made while the title records: a chunk goes
    /// to the pool as soon as it is full.
    Stream,
}

/// The mode a value of `SIMONE_DEFER_RECORD` names, and whether the value is
/// one that is known (unset, empty, `off` and `0` are known and are off).
fn parse_mode(value: Option<&str>) -> (Mode, bool) {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("off") | Some("0") => (Mode::Off, true),
        Some("close") => (Mode::Close, true),
        Some("worker") => (Mode::Worker, true),
        Some("chunks") => (Mode::Chunks, true),
        Some("stream") => (Mode::Stream, true),
        Some(_) => (Mode::Off, false),
    }
}

/// The draw-type commands of a chunk when `SIMONE_DEFER_CHUNK` does not say.
const CHUNK: usize = 200;
/// The most it may name.
const CHUNK_MOST: usize = 100_000;

/// The size of a chunk a value of `SIMONE_DEFER_CHUNK` names, and whether the
/// value is a known one (unset and empty are: the default).
fn parse_chunk(value: Option<&str>) -> (usize, bool) {
    match value.map(str::trim) {
        None | Some("") => (CHUNK, true),
        Some(v) => match v.parse::<usize>() {
            Ok(n) if (1..=CHUNK_MOST).contains(&n) => (n, true),
            _ => (CHUNK, false),
        },
    }
}

/// The draw-type commands of a chunk (`SIMONE_DEFER_CHUNK`). Read once.
fn chunk_size() -> usize {
    static SIZE: OnceLock<usize> = OnceLock::new();
    *SIZE.get_or_init(|| {
        let value = std::env::var("SIMONE_DEFER_CHUNK").ok();
        let (size, known) = parse_chunk(value.as_deref());
        if !known {
            tracing::warn!(
                value = value.as_deref().unwrap_or_default(),
                "SIMONE_DEFER_CHUNK: not a number from 1 to {CHUNK_MOST}; a chunk has {CHUNK} draw-type commands"
            );
        }
        size
    })
}

/// The threads of the pool when `SIMONE_DEFER_WORKERS` does not say.
const WORKERS: usize = 6;
/// The most threads it may name.
const WORKERS_MOST: usize = 32;

/// The pool size a value of `SIMONE_DEFER_WORKERS` names, and whether the value
/// is a known one (unset and empty are: the default).
fn parse_workers(value: Option<&str>) -> (usize, bool) {
    match value.map(str::trim) {
        None | Some("") => (WORKERS, true),
        Some(v) => match v.parse::<usize>() {
            Ok(n) if (1..=WORKERS_MOST).contains(&n) => (n, true),
            _ => (WORKERS, false),
        },
    }
}

/// What `SIMONE_DEFER_RECORD` asks for. Read once; after that one load of a
/// set cell.
#[inline]
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var("SIMONE_DEFER_RECORD").ok();
        let (mode, known) = parse_mode(value.as_deref());
        if !known {
            tracing::warn!(
                value = value.as_deref().unwrap_or_default(),
                "SIMONE_DEFER_RECORD: not a known value (off, close, worker, chunks, stream); the title's list calls are made at once"
            );
        }
        match mode {
            Mode::Off => {}
            Mode::Close => tracing::info!(
                "SIMONE_DEFER_RECORD=close: the title's list calls are noted and made when it closes the list (a measurement step, not for play)"
            ),
            Mode::Worker => tracing::info!(
                "SIMONE_DEFER_RECORD=worker: the title's list calls are noted, and a pool of threads makes them after it closes the list (a measurement step, not for play)"
            ),
            Mode::Stream => tracing::info!(
                chunk = chunk_size(),
                "SIMONE_DEFER_RECORD=stream: the title's list calls are noted, and a chunk of a long list goes to a pool of threads as soon as it is full, while the title still records (a measurement step, not for play)"
            ),
            Mode::Chunks => tracing::info!(
                chunk = chunk_size(),
                "SIMONE_DEFER_RECORD=chunks: the title's list calls are noted, and a pool of threads makes the chunks of a long list at once after it closes the list (a measurement step, not for play)"
            ),
        }
        mode
    })
}

/// Whether lists made now note the title's calls and make them later.
#[inline]
pub(super) fn on() -> bool {
    mode() != Mode::Off
}

/// Whether the pool makes the calls ([`Mode::Worker`], [`Mode::Chunks`],
/// [`Mode::Stream`]).
#[inline]
fn pooled() -> bool {
    matches!(mode(), Mode::Worker | Mode::Chunks | Mode::Stream)
}

/// Whether a replay pool is asked for and its threads run above the normal
/// priority (`SIMONE_REPLAY_PRIORITY`). The layer's XMA decoder thread then
/// runs above them (`SIMONE_XMA_PRIORITY`), or it waits for a processor
/// behind them.
pub fn pool_above_normal() -> bool {
    pooled() && crate::threadprio::above_normal()
}

/// Whether a list is cut while the title records ([`Mode::Stream`]).
#[inline]
fn streaming() -> bool {
    mode() == Mode::Stream
}

/// What a value of `SIMONE_DEFER_HOOKS` names, and whether the value is one
/// that is known (unset, empty, `off` and `0` are known and are off).
fn parse_hooks(value: Option<&str>) -> (bool, bool) {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("off") | Some("0") => (false, true),
        Some("1") | Some("on") => (true, true),
        Some(_) => (false, false),
    }
}

/// Whether a hook of the layer records its host work into a host list of its
/// own, so that the list it was called on is cut as any other
/// (`SIMONE_DEFER_HOOKS`, with `SIMONE_DEFER_RECORD=chunks` or `stream`). Read
/// once.
#[inline]
fn hooks() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let value = std::env::var("SIMONE_DEFER_HOOKS").ok();
        let (on, known) = parse_hooks(value.as_deref());
        if !known {
            tracing::warn!(
                value = value.as_deref().unwrap_or_default(),
                "SIMONE_DEFER_HOOKS: not a known value (off, 0, on, 1); the hooks settle their list"
            );
        }
        if on && !matches!(mode(), Mode::Chunks | Mode::Stream) {
            tracing::warn!(
                "SIMONE_DEFER_HOOKS: has no effect without SIMONE_DEFER_RECORD=chunks or stream; the hooks settle their list"
            );
            return false;
        }
        if on {
            tracing::info!(
                "SIMONE_DEFER_HOOKS=1: the DLSS and FSR dispatch and the ray-tracing builds and copies record into a host list of their own, and the list they are called on is still cut into chunks (a measurement step, not for play)"
            );
        }
        on
    })
}

/// A list's calls that wait for a replay.
#[derive(Default)]
pub(super) struct Recording {
    /// [`WAITING`]: commands are in the stream. Plus [`FLIGHT`] for each job
    /// of the list that is queued or running on the pool and not done. Read
    /// without a lock by every call that asks for the list's host list
    /// ([`settle`]): 0 is the common answer.
    state: AtomicU32,
    /// The stream and the state of its cuts ([`Noted`]).
    noted: Mutex<Noted>,
    /// Some calls were made before the close, in the middle of the
    /// recording ([`settle`] with calls waiting): the list's draw state is
    /// then not the one the list started from, and its stream does not show
    /// all of the state, so the list is not cut into chunks. Cleared by the
    /// title's reset ([`fresh`]).
    inline: std::sync::atomic::AtomicBool,
    /// Chunks of the list are in flight while the title still records it
    /// ([`Mode::Stream`]): the list takes calls although it has a flight.
    open: std::sync::atomic::AtomicBool,
    /// Taken for each noted call with `SIMONE_OPT_NOTE_LOCK=0`: the second
    /// lock of the old path, for a measurement. It guards nothing.
    second: Mutex<()>,
}

/// What a list has noted, and what the cuts made while it records need
/// ([`Flow`]). One lock for both, so that a noted call takes it once.
#[derive(Default)]
struct Noted {
    stream: Stream,
    flow: Flow,
}

impl Recording {
    fn noted(&self) -> std::sync::MutexGuard<'_, Noted> {
        self.noted.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The cuts of a list that is recorded and cut at once ([`Mode::Stream`]).
#[derive(Default)]
struct Flow {
    carry: Option<Box<chunks::Carry>>,
    /// Draw-type commands in the stream since its last cut, and in the whole
    /// recording.
    since: usize,
    all: usize,
    /// Commands at the start of the stream that set the state again.
    prefix_len: usize,
    /// The chunks given to the pool so far: their group, once there is one,
    /// and the pipeline the list's state had when the recording began.
    group: Option<Arc<Group>>,
    base: usize,
    chunks: usize,
}

impl Flow {
    /// The commands of `stream` from `before` on were noted: they are shown
    /// to the carry. When this call was a draw-type command, the chunk is
    /// full (`size` of them) and no query is open, the stream is cut: it is
    /// taken out and given back, and the stream that takes its place starts
    /// with the commands that set the state again.
    fn observe(&mut self, stream: &mut Stream, before: usize, size: usize) -> Option<Stream> {
        let carry = self
            .carry
            .get_or_insert_with(|| Box::new(chunks::Carry::new()));
        let mut drew = false;
        for i in before..stream.cmds.len() {
            let cmd = stream.cmds[i];
            carry.note(stream, cmd);
            if chunks::is_draw(&cmd) {
                self.since += 1;
                self.all += 1;
                drew = true;
            }
        }
        if !drew || self.since < size || carry.query_open() {
            return None;
        }
        let mut next = spare_stream();
        if crate::perf_flags::carry_kept() {
            // Straight into the stream's room, with no vector in between.
            let mut cmds = std::mem::take(&mut next.cmds);
            carry.prefix_into(&mut next, true, &mut cmds);
            next.cmds = cmds;
        } else {
            let prefix = carry.prefix(&mut next, true);
            next.cmds.extend(prefix);
        }
        // (The prefix names the scope and the phase.)
        (next.scope, next.phase) = (stream.scope, stream.phase);
        self.prefix_len = next.cmds.len();
        self.since = 0;
        self.chunks += 1;
        Some(std::mem::replace(stream, next))
    }

    /// The recording is over or its streaming ends: nothing is kept, but for
    /// the room of the carry (`SIMONE_CARRY_KEPT`).
    fn reset(&mut self) {
        let mut carry = self.carry.take().filter(|_| crate::perf_flags::carry_kept());
        if let Some(carry) = &mut carry {
            carry.clear();
        }
        *self = Flow {
            carry,
            ..Flow::default()
        };
    }
}

/// Commands wait in the stream.
const WAITING: u32 = 1;
/// One job of the list is with the pool.
const FLIGHT: u32 = 2;

thread_local! {
    /// The list this thread replays, by address (0: none): the calls the
    /// replayed code makes on it are made at once, in their place, and it
    /// does not wait for itself.
    static REPLAYING: Cell<usize> = const { Cell::new(0) };
}

/// This thread is making the calls noted on list `this`.
#[inline]
fn replaying_here(this: This) -> bool {
    REPLAYING.get() == this as usize
}

/// The sizes the stream's vectors keep after a replay. A list that recorded
/// more gives the rest back, so the lists of a whole frame do not each keep
/// the room of their largest recording.
const KEEP_CMDS: usize = 4096;
const KEEP_WORDS: usize = 32 * 1024;
const KEEP_RECORDS: usize = 512;

/// A word arena and the commands that name places in it.
#[derive(Default)]
pub(super) struct Stream {
    cmds: Vec<Cmd>,
    /// Arrays the commands name, by value, each starting at a word.
    words: Vec<u64>,
    /// View records read at the call: those of a set of targets (a record
    /// for each handle, then the depth view's), those of a clear.
    records: Vec<Option<RtvRecord>>,
    /// Objects (pipelines, heaps) the calls keep a reference to until the
    /// replay is done, by address.
    pins: Vec<usize>,
    /// What the hooks recorded on host lists of their own ([`in_part`]), each
    /// made once, by the replay of its [`Cmd::Hook`] (the slot is then empty).
    hooks: Vec<Mutex<Option<HookWork>>>,
    /// The scope and the phase of the title at the last call noted, with the
    /// card times on: a [`Cmd::Scope`] or [`Cmd::Phase`] stands in the
    /// stream where they changed. (None at the start: the replay's too.)
    scope: Option<&'static str>,
    phase: Option<u16>,
}

/// What a hook recorded on a host list of its own, made once at the place of
/// its [`Cmd::Hook`], on the list the replay makes (the title's list, or the
/// list of a chunk).
type HookWork = Box<dyn FnOnce(This) + Send>;

/// A host list of a hook, on its way to the replay (the thread that replays
/// is not the one that recorded it: D3D12 objects are free-threaded, and
/// nobody else holds the list in between).
struct Carried(crate::host::HostList);

// SAFETY: see above: one thread records the list, then one thread closes the
// stream over, as for [`ChunkOut`].
unsafe impl Send for Carried {}

impl Carried {
    /// (A method, so that a closure captures the whole of it.)
    fn into_inner(self) -> crate::host::HostList {
        self.0
    }
}

/// "No counter" in a command's words.
const NONE: u64 = u64::MAX;
/// A group of barrier groups whose kind the host does not read: its records
/// are not followed, only counted (a place that is not null).
const UNREAD_RECORDS: u64 = u64::MAX;
/// The most groups of a barrier call that its replay rebuilds on the stack.
const GROUPS_ON_STACK: usize = 8;

impl Stream {
    /// Copies `items` into the arena; the word it starts at. `T` is plain
    /// data of no more than 8 bytes of alignment.
    fn put<T: Copy>(&mut self, items: &[T]) -> u32 {
        const { assert!(align_of::<T>() <= 8) };
        let at = self.words.len();
        let bytes = size_of_val(items);
        if bytes > 0 {
            self.words.resize(at + bytes.div_ceil(8), 0);
            // SAFETY: the words just added hold at least `bytes` bytes, and
            // nothing else points into them.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    items.as_ptr().cast::<u8>(),
                    self.words.as_mut_ptr().add(at).cast::<u8>(),
                    bytes,
                );
            }
        }
        at as u32
    }

    fn put_one<T: Copy>(&mut self, item: T) -> u32 {
        self.put(std::slice::from_ref(&item))
    }

    /// A pointer to the words at `at`, to hand to a function that takes the
    /// title's pointer. Valid while the stream is not changed. For an array
    /// of zero items it points at the end of the arena, which is not null.
    fn ptr<T>(&self, at: u32) -> *const T {
        self.words.as_ptr().wrapping_add(at as usize).cast()
    }

    fn ptr_or_null<T>(&self, at: Option<u32>) -> *const T {
        at.map_or(std::ptr::null(), |at| self.ptr(at))
    }

    /// The `n` items [`Stream::put`] copied at `at`.
    fn get<T: Copy>(&self, at: u32, n: usize) -> &[T] {
        // SAFETY: the caller reads what it put there as the same type: the
        // arena is 8-byte aligned and holds the bytes of `n` items.
        unsafe { std::slice::from_raw_parts(self.ptr::<T>(at), n) }
    }

    /// Holds a reference to `object` until the stream is cleared.
    fn pin(&mut self, object: This) {
        if object.is_null() {
            return;
        }
        // SAFETY: the title passes one of our objects; its table is ours.
        unsafe { call_slot(object, ADD_REF) };
        self.pins.push(object as usize);
    }

    fn release_pins(&mut self) {
        for object in self.pins.drain(..) {
            // SAFETY: the reference taken by `pin`.
            unsafe { call_slot(object as This, RELEASE) };
        }
    }

    /// Notes where the title's scope and phase changed since the last call
    /// noted, for a replay on another thread, which has not got them.
    fn note_places(&mut self) {
        let scope = crate::cardzones::scope();
        if scope != self.scope {
            self.scope = scope;
            self.cmds.push(Cmd::Scope(scope));
        }
        let phase = crate::phasetimes::open_phase();
        if phase != self.phase {
            self.phase = phase;
            self.cmds.push(Cmd::Phase(phase));
        }
    }

    /// Ready for the next recording, with what was held let go.
    fn clear(&mut self) {
        self.release_pins();
        self.cmds.clear();
        self.words.clear();
        self.records.clear();
        self.hooks.clear();
        (self.scope, self.phase) = (None, None);
        self.cmds.shrink_to(KEEP_CMDS);
        self.words.shrink_to(KEEP_WORDS);
        self.records.shrink_to(KEEP_RECORDS);
    }
}

impl Drop for Stream {
    /// A list that is released with calls that never reached its close.
    fn drop(&mut self) {
        self.release_pins();
    }
}

/// The slots of every object's table: `AddRef` and `Release`.
const ADD_REF: usize = 1;
const RELEASE: usize = 2;

/// Calls slot `slot` of the table of `object`, which takes the object and
/// returns a count.
///
/// # Safety
/// `object` is one of our live objects.
unsafe fn call_slot(object: This, slot: usize) {
    // SAFETY: by the caller; every table has the IUnknown slots.
    unsafe {
        let method = (*object).table().add(slot).read();
        let method: extern "system" fn(This) -> u32 = std::mem::transmute(method);
        method(object);
    }
}

/// One call of the title, as noted. Plain data: a command names arrays by the
/// word they start at in the stream's arena, view records by their place in
/// the stream's records, and objects and buffers by address.
#[derive(Clone, Copy, Debug)]
pub(super) enum Cmd {
    Draw {
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    },
    DrawIndexed {
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    },
    /// A dispatch; `threads`: x, y and z count threads (`DispatchX`).
    Dispatch {
        x: u32,
        y: u32,
        z: u32,
        threads: bool,
    },
    DispatchMesh {
        x: u32,
    },
    /// An indirect execution that can run on the host. `at`: the signature,
    /// the arguments' address, the count's address (or [`NONE`]) and the
    /// signature's one argument, as words. `kind` is the host's.
    Indirect {
        kind: u32,
        stride: u32,
        max: u32,
        counted: bool,
        at: u32,
    },
    Topology(u32),
    Viewports {
        n: u32,
        at: u32,
    },
    Scissors {
        n: u32,
        at: u32,
    },
    BlendFactor {
        at: Option<u32>,
    },
    StencilRef(u32),
    DepthBounds {
        min: f32,
        max: f32,
    },
    QuadMask(u64),
    /// `n` heaps, by address, each held ([`Stream::pin`]).
    Heaps {
        n: u32,
        at: u32,
    },
    /// The title pipeline at the address, held.
    Pipeline(usize),
    /// A table bound; `layout`: what the title's fill of it said (0: no fill
    /// of the table was noted at the call).
    Table {
        compute: bool,
        slot: u32,
        handle: u64,
        layout: u64,
    },
    Constants {
        compute: bool,
        slot: u32,
        offset: u32,
        n: u32,
        at: u32,
    },
    /// A root view; `size`: what the engine's setter stored for it (0: none).
    View {
        compute: bool,
        slot: u32,
        address: u64,
        size: u64,
    },
    IndexBuffer {
        at: Option<u32>,
    },
    VertexBuffers {
        start: u32,
        n: u32,
        at: u32,
    },
    ClearVertexBuffers {
        start: u32,
        n: u32,
    },
    /// `n` handles at `at`; the records for them and the depth view's at
    /// `records`.
    Targets {
        n: u32,
        at: u32,
        depth: u64,
        records: u32,
    },
    UploadBlock {
        at: u64,
        len: u64,
    },
    Barrier {
        n: u32,
        at: u32,
    },
    /// Barrier groups with their records copied; none: the title's call the
    /// host reads as "all work before all work after".
    BarrierGroups {
        n: u32,
        at: Option<u32>,
    },
    CopyBuffer {
        dst: usize,
        dst_offset: u64,
        src: usize,
        src_offset: u64,
        len: u64,
    },
    CopyResource {
        dst: usize,
        src: usize,
    },
    /// Two copy locations (destination, source) at `at` and the box.
    CopyTexture {
        x: u32,
        y: u32,
        z: u32,
        at: u32,
        source_box: Option<u32>,
    },
    Resolve {
        dst: usize,
        dst_sub: u32,
        src: usize,
        src_sub: u32,
        format: u32,
    },
    ClearRtv {
        records: u32,
        color: u32,
        count: u32,
        rects: Option<u32>,
    },
    ClearDsv {
        records: u32,
        flags: u32,
        depth: f32,
        stencil: u8,
        count: u32,
        rects: Option<u32>,
    },
    CopyMemory {
        dst: u64,
        src: u64,
        len: u64,
        flags: u32,
    },
    BeginQuery {
        heap: usize,
        kind: u32,
        index: u32,
    },
    EndQuery {
        heap: usize,
        kind: u32,
        index: u32,
    },
    ResolveQueries {
        heap: usize,
        kind: u32,
        first: u32,
        count: u32,
        buffer: usize,
        offset: u64,
    },
    Write32 {
        address: u64,
        value: u32,
        /// A value wait had named the memory at the call.
        waited: bool,
    },
    Write64 {
        address: u64,
        value: u64,
        flags: u32,
        waited: bool,
    },
    Wait {
        address: u64,
        comparison: u32,
        reference: u64,
        wide: bool,
    },
    SyncCache {
        flags: u32,
        control: u32,
    },
    SyncWait {
        flags: u32,
        control: u32,
    },
    /// What the title recorded in from here on (`crate::cardzones`'s scope).
    Scope(Option<&'static str>),
    /// The title's render phase from here on (`crate::phasetimes`).
    Phase(Option<u16>),
    /// A hook of the layer was called here (`SIMONE_DEFER_HOOKS`): the work it
    /// recorded on a host list of its own is the stream's hook with this
    /// number, and runs here in the order of the list ([`in_part`]).
    Hook(u32),
}

// SAFETY: jobs of one close read a stream by shared reference and none
// writes it until the last has let go. It is plain data: the one pointer in it
// (`RtvRecord::resource`) is a title object's address that the stream itself
// never follows.
unsafe impl Sync for Stream {}

const _: () = assert!(size_of::<Cmd>() <= 48);
const _: () = {
    const fn send<T: Send>() {}
    const fn sync<T: Sync>() {}
    send::<Cmd>();
    send::<Stream>();
    sync::<Stream>();
    send::<Job>();
};

/// A list whose calls are noted now.
struct Cap<'a> {
    list: &'a List,
}

/// The list `this`, if its calls are noted now: it is one of ours with a host
/// list (without one, no call does anything), not closed and with the pool,
/// and not in the middle of its own replay on this thread.
fn capture<'a>(this: This) -> Option<Cap<'a>> {
    if this.is_null() {
        return None;
    }
    // SAFETY: the title passes one of our lists.
    let list = unsafe { &*this.cast::<List>() };
    // A list with chunks in flight takes calls too, while it is open (a pool
    // thread may be changing its host list: it is not looked at then).
    let takes = if list.rec.state.load(Relaxed) < FLIGHT {
        list.host.is_some()
    } else {
        list.rec.open.load(Acquire)
    };
    (takes && !replaying_here(this)).then_some(Cap { list })
}

impl Cap<'_> {
    /// Notes the command `make` returns, which may copy what it needs into
    /// the stream.
    fn push(self, make: impl FnOnce(&mut Stream) -> Cmd) {
        let rec = &self.list.rec;
        let mut noted = rec.noted();
        let before = noted.stream.cmds.len();
        if crate::cardzones::scoping() {
            noted.stream.note_places();
        }
        let cmd = make(&mut noted.stream);
        noted.stream.cmds.push(cmd);
        if streaming() && !rec.inline.load(Relaxed) {
            stream_note(self.list, &mut noted, before);
        }
        drop(noted);
        if rec.state.load(Relaxed) & WAITING == 0 {
            rec.state.fetch_or(WAITING, Release);
        }
    }
}

/// A hook of the layer, called in the middle of the recording of title list
/// `this`, records its host work with `record` on a new host list of its own,
/// now, on this thread, and the work is noted in the list's stream
/// ([`Cmd::Hook`]) at the place of the call. `None` (and `record` not called):
/// the hook is to settle the list and record into its host list, as without
/// `SIMONE_DEFER_HOOKS` (the switch is off, the list is not one whose calls
/// are noted now, or no host list could be made).
///
/// What `record` reads is read now, as it is without the switch: title memory,
/// the layer's own maps, the shadow copies (their refresh is asked of the new
/// host list and made when it is submitted). `record` must not need the title
/// list's host list or its draw state: the list goes on after the part in a
/// new host list, given its draw state again (`super::splice`).
pub(super) fn in_part<R>(
    this: This,
    record: impl FnOnce(&crate::host::HostList) -> R,
) -> Option<R> {
    if !hooks() {
        return None;
    }
    let cap = capture(this)?;
    let host = super::fresh_list()?;
    crate::cardzones::own(&host, crate::cardzones::START);
    let made = record(&host);
    host.note_effect();
    host.close();
    let carried = Carried(host);
    HOOKS.fetch_add(1, Relaxed);
    cap.push(|s| {
        s.hooks.push(Mutex::new(Some(Box::new(move |this| {
            super::splice(this, carried.into_inner());
        }))));
        Cmd::Hook(s.hooks.len() as u32 - 1)
    });
    Some(made)
}

/// The commands of `stream` from `before` on were noted on `list`, which is
/// cut as it is recorded ([`Mode::Stream`]): a full chunk goes to the pool.
fn stream_note(list: &List, noted: &mut Noted, before: usize) {
    let rec = &list.rec;
    let _second = (!crate::perf_flags::opt_note_lock())
        .then(|| rec.second.lock().unwrap_or_else(|e| e.into_inner()));
    let Noted { stream, flow } = noted;
    // The probe's arm of list cuts (`crate::order`, `SIMONE_SYNC_PROBE`):
    // the stream of its draw phase is cut after fewer draws.
    let probed = crate::order::probe_chunk(crate::cardzones::scope());
    let probed = probed.filter(|&cut| cut < chunk_size());
    let Some(sealed) = flow.observe(stream, before, probed.unwrap_or_else(chunk_size)) else {
        return;
    };
    if probed.is_some() {
        crate::order::probe_cut();
    }
    let Some(pool) = pool() else {
        // No pool: the chunk is made at the close, with the rest.
        return;
    };
    let this = std::ptr::from_ref(list) as This;
    let group = match &flow.group {
        Some(group) => group.clone(),
        None => {
            // The first chunk: the list's state is the one it started from.
            flow.base = list
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pipeline_address();
            let group = Group::new(1, 0);
            // Open before the flight: a call asks for the flight first.
            rec.open.store(true, Release);
            rec.state.fetch_add(FLIGHT, AcqRel);
            SPLIT.fetch_add(1, Relaxed);
            flow.group = Some(group.clone());
            group
        }
    };
    add_chunk(pool, this, &group, sealed, flow.base);
}

/// Gives `stream` to `pool` as the next chunk of `group`, of list `this`. The
/// first chunk is made on the list itself, the others on lists of their own.
/// The stream starts with the commands that set its state ([`Flow`]).
fn add_chunk(pool: &Pool, this: This, group: &Arc<Group>, stream: Stream, base: usize) {
    let index = {
        let mut outs = group.outs.lock().unwrap_or_else(|e| e.into_inner());
        outs.push(None);
        outs.len() - 1
    };
    group.remaining.fetch_add(1, AcqRel);
    JOBS.fetch_add(1, Relaxed);
    CHUNKS.fetch_add(1, Relaxed);
    let to = stream.cmds.len();
    pool.push(Job {
        list: this as usize,
        stream: Arc::new(stream),
        from: 0,
        to,
        last: false,
        chunk: Some(Box::new(ChunkJob {
            group: group.clone(),
            index,
            prefix: Vec::new(),
            base_pipeline: base,
        })),
    });
}

/// Makes the calls that list `this` has noted, if it has any, in order, and
/// waits for the jobs the pool has of it. Before every look at a list's host
/// list or draw state that is not a replay's own: the title's close, its
/// reset, a submission, a hook that records into the list.
#[inline]
pub(super) fn settle(this: This) {
    if this.is_null() {
        return;
    }
    // SAFETY: the title passes one of our lists.
    let list = unsafe { &*this.cast::<List>() };
    if list.rec.state.load(Acquire) != 0 {
        settle_noted(this, list);
    }
}

#[cold]
#[inline(never)]
fn settle_noted(this: This, list: &List) {
    // The replay itself asks for the list's host list: it has it.
    if replaying_here(this) {
        return;
    }
    // Chunks of the list are in flight and the title has not closed it: they
    // are joined, and the list goes on in a host list of its own.
    if list.rec.open.load(Acquire) {
        flush_open(this, list);
    }
    if list.rec.state.load(Acquire) >= FLIGHT {
        wait_flight(this, &list.rec);
    }
    if list.rec.state.load(Acquire) & WAITING != 0 {
        replay(this, list);
    }
}

/// Said for the first few lists that are made in part before their close
/// (so that they are not cut): who asks for the host list in the middle of
/// the recording. At the info level with `SIMONE_CARD_TIMES`, which prints the
/// report lines.
fn note_inline(rec: &Recording) {
    if rec.inline.swap(true, Relaxed) || !matches!(mode(), Mode::Chunks | Mode::Stream) {
        return;
    }
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Relaxed) < 3 {
        say!(
            backtrace = %std::backtrace::Backtrace::force_capture(),
            "SIMONE_DEFER_RECORD: calls of a list were made before its close, so it is not cut (the first 3 are said, with the caller)"
        );
    }
}

/// The streaming of list `this` ends ([`Mode::Stream`]): no chunk follows,
/// and the group lets go of its extra unit. The pipeline the list's state
/// started with, if chunks were given to the pool.
fn end_open(this: This, list: &List) -> Option<usize> {
    let rec = &list.rec;
    let (group, base) = {
        let mut noted = rec.noted();
        let flow = &mut noted.flow;
        let group = flow.group.take()?;
        let base = flow.base;
        flow.reset();
        note_inline(rec);
        rec.open.store(false, Release);
        (group, base)
    };
    group.arrive(this, list);
    Some(base)
}

/// Something needs the host list or the draw state of list `this`, which the
/// title has not closed and which has chunks in flight ([`Mode::Stream`]).
/// The chunks are joined. Their host lists, all closed, become the parts of
/// the list before a new host list, as for a cut at a wait ([`super::cut`]),
/// and a new draw state takes the place of the first chunk's. The stream that
/// waits starts with the commands that set the state, so that its replay
/// makes the state the title has. No chunk is cut after this.
#[cold]
#[inline(never)]
fn flush_open(this: This, list: &List) {
    let Some(base) = end_open(this, list) else {
        return;
    };
    wait_flight(this, &list.rec);
    // SAFETY: the flight is over: no pool thread has the list, and the
    // title's thread, which asks, is the one that records it.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    let Some(done) = list.host.take() else {
        return;
    };
    list.earlier.push(super::Part {
        waits: std::mem::take(&mut list.gate),
        host: done,
    });
    let Some(host) = super::fresh_list() else {
        tracing::error!(
            "SIMONE_DEFER_RECORD=stream: no host list to go on in after the chunks; the calls that follow are not made"
        );
        return;
    };
    crate::cardzones::own(&host, crate::cardzones::START);
    list.host = Some(host);
    let mut fresh = super::spare_state();
    fresh.set_pipeline(base as This);
    let old = std::mem::replace(
        &mut *list.state.lock().unwrap_or_else(|e| e.into_inner()),
        fresh,
    );
    list.chunk_states
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(old);
}

/// The title reset list `this`: its draw state is the one a list starts from,
/// and what is noted from here on shows all that the state changes.
pub(super) fn fresh(this: This) {
    if this.is_null() {
        return;
    }
    // SAFETY: the title passes one of our lists.
    let list = unsafe { &*this.cast::<List>() };
    list.rec.inline.store(false, Relaxed);
    list.rec.noted().flow.reset();
}

/// Waits until the jobs of list `this` are done, before its release.
#[inline]
pub(super) fn drain(this: This) {
    if this.is_null() {
        return;
    }
    // SAFETY: the title passes one of our lists.
    let list = unsafe { &*this.cast::<List>() };
    if replaying_here(this) {
        return;
    }
    if list.rec.open.load(Acquire) {
        end_open(this, list);
    }
    if list.rec.state.load(Acquire) >= FLIGHT {
        wait_flight(this, &list.rec);
    }
}

#[cold]
#[inline(never)]
fn replay(this: This, list: &List) {
    let _zone = simone_tracy::zone!("list: replay the noted calls");
    let rec = &list.rec;
    let mut stream = std::mem::take(&mut rec.noted().stream);
    rec.state.fetch_and(!WAITING, Release);
    note_inline(rec);
    let to = stream.cmds.len();
    replay_range(this, &stream, 0, to);
    stream.clear();
    rec.noted().stream = stream;
}

/// Makes commands `from..to` of `stream` on list `this`, in order, on this
/// thread, which is then the list's replay ([`REPLAYING`]). What the thread
/// holds of the title's calls is put away first and back after: the
/// hand-off of the table fills (the one the title makes next, not the one a
/// replayed bind needs) and the scope and phase.
fn replay_range(this: This, stream: &Stream, from: usize, to: usize) {
    replay_cmds(this, stream, &[], from, to);
}

/// [`replay_range`] with the commands `prefix` first: the state a chunk
/// starts from ([`chunks`]).
fn replay_cmds(this: This, stream: &Stream, prefix: &[Cmd], from: usize, to: usize) {
    let before = REPLAYING.replace(this as usize);
    let note = crate::tablefill::note();
    let scope = crate::cardzones::scope();
    crate::cardzones::set_scope(None);
    for &cmd in prefix {
        apply(this, stream, cmd);
    }
    let cmds = &stream.cmds[from..to];
    if crate::order::join() {
        // Barrier calls with no command between them go to the host as one
        // call where that is the same (`SIMONE_BARRIER_JOIN`).
        let mut at = 0;
        while at < cmds.len() {
            let run = barrier_run(&cmds[at..]);
            if run > 1 {
                apply_barrier_run(this, stream, &cmds[at..at + run]);
                at += run;
            } else {
                apply(this, stream, cmds[at]);
                at += 1;
            }
        }
    } else {
        for &cmd in cmds {
            apply(this, stream, cmd);
        }
    }
    crate::phasetimes::replay_phase(None);
    crate::cardzones::set_scope(scope);
    crate::tablefill::put_note(note);
    REPLAYING.set(before);
}

/// How many of `cmds` from the first on are barrier group calls with groups
/// (they follow each other with no other command between).
fn barrier_run(cmds: &[Cmd]) -> usize {
    let with_groups = |c: &&Cmd| matches!(c, Cmd::BarrierGroups { n, at: Some(_) } if *n > 0);
    cmds.iter().take_while(with_groups).count()
}

/// One group a barrier group call noted (`g`: kind and count, then where
/// its records are, [`put_groups`]), as the title built it: its records in
/// the arena.
fn noted_group(s: &Stream, g: &[u64]) -> [u64; 2] {
    let records = match g[1] {
        0 => 0,
        UNREAD_RECORDS => 8,
        place => s.words.as_ptr().wrapping_add(place as usize - 1) as u64,
    };
    [g[0], records]
}

/// The `n` groups a barrier group call noted at `at`, as the title built
/// them, their records in the arena.
fn noted_groups(s: &Stream, n: u32, at: u32) -> Vec<[u64; 2]> {
    let words = &s.words[at as usize..at as usize + 2 * n as usize];
    words.chunks_exact(2).map(|g| noted_group(s, g)).collect()
}

/// [`noted_groups`] for one call, given to `with`: on the stack for the few
/// groups a call has (up to [`GROUPS_ON_STACK`]; a vector was an allocation
/// for each call), else as a vector. The groups are the same either way.
fn with_noted_groups<R>(s: &Stream, n: u32, at: u32, with: impl FnOnce(&[[u64; 2]]) -> R) -> R {
    let mut few = [[0u64; 2]; GROUPS_ON_STACK];
    match few.get_mut(..n as usize) {
        Some(few) => {
            let words = &s.words[at as usize..at as usize + 2 * n as usize];
            for (to, g) in few.iter_mut().zip(words.chunks_exact(2)) {
                *to = noted_group(s, g);
            }
            with(few)
        }
        None => with(&noted_groups(s, n, at)),
    }
}

/// Makes the barrier group calls `run` ([`barrier_run`]) on list `this`
/// together (`super::barrier_groups_joined`).
fn apply_barrier_run(this: This, s: &Stream, run: &[Cmd]) {
    let calls: Vec<Vec<[u64; 2]>> = run
        .iter()
        .filter_map(|cmd| match *cmd {
            Cmd::BarrierGroups { n, at: Some(at) } => Some(noted_groups(s, n, at)),
            _ => None,
        })
        .collect();
    let calls: Vec<(u32, *const u8)> =
        calls.iter().map(|groups| (groups.len() as u32, groups.as_ptr().cast())).collect();
    super::barrier_groups_joined(this, &calls);
}

/// Makes every command of `stream` on list `this`, in order.
#[cfg(test)]
fn run(this: This, stream: &Stream) {
    replay_range(this, stream, 0, stream.cmds.len());
}

// What a pool thread takes of a list: the jobs, the flight count, and the
// wait for it.

/// A range of the commands of a stream, to make on a list. The stream is
/// shared by the jobs of one close: the last to drop it clears it.
struct Job {
    /// The list, by address: its jobs are done before it is released
    /// ([`drain`]).
    list: usize,
    stream: Arc<Stream>,
    from: usize,
    to: usize,
    /// The job that ends the list's recording: it closes the host list.
    last: bool,
    /// The job is one chunk of a list cut into chunks.
    chunk: Option<Box<ChunkJob>>,
}

/// What a chunk job needs beside its range: the group of the list's chunks,
/// its place in it, and the commands that make the state the chunk starts
/// from ([`chunks`]).
struct ChunkJob {
    group: Arc<Group>,
    index: usize,
    prefix: Vec<Cmd>,
    /// The pipeline the list's state had when the recording began.
    base_pipeline: usize,
}

/// The chunks of one list: how many are not done, and what each left (the
/// first chunk is replayed on the list itself and leaves nothing here).
struct Group {
    /// The chunks that are not done, and, while the title records the list
    /// ([`Mode::Stream`]), one more for the recording itself.
    remaining: std::sync::atomic::AtomicUsize,
    outs: Mutex<Vec<Option<ChunkOut>>>,
    /// When the first chunk began to be made.
    started: OnceLock<Instant>,
}

impl Group {
    /// A group with `remaining` units not done and room for `outs` outputs.
    fn new(remaining: usize, outs: usize) -> Arc<Group> {
        Arc::new(Group {
            remaining: std::sync::atomic::AtomicUsize::new(remaining),
            outs: Mutex::new((0..outs).map(|_| None).collect()),
            started: OnceLock::new(),
        })
    }

    /// A unit is done: a chunk, or the recording. The last one joins the
    /// chunks' host lists on list `this` and ends the list's flight.
    fn arrive(&self, this: This, list: &List) {
        if self.remaining.fetch_sub(1, AcqRel) != 1 {
            return;
        }
        let outs = std::mem::take(&mut *self.outs.lock().unwrap_or_else(|e| e.into_inner()));
        let joined =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| assemble(this, outs)));
        if joined.is_err() {
            tracing::error!("SIMONE_DEFER_RECORD=chunks: the join of the chunks panicked");
        }
        if let Some(started) = self.started.get() {
            MAX_LIST_NS.fetch_max(started.elapsed().as_nanos() as u64, Relaxed);
        }
        finish(&list.rec);
    }
}

/// What the replay of a chunk after the first made: its host lists (the
/// parts it was cut into at waits, the waits before the last, and the last),
/// its draw state, and the count of pipeline syncs it recorded.
struct ChunkOut {
    earlier: Vec<super::Part>,
    gate: Vec<super::ValueWait>,
    host: crate::host::HostList,
    state: crate::draw::State,
    syncs: u32,
}

// SAFETY: the host lists and the draw state are used by one thread at a time
// (the chunk's, then the thread that joins the chunks, with the list's flight
// held between): D3D12 objects are free-threaded, and a draw state is what
// `SPARE_STATES` passes between threads.
unsafe impl Send for ChunkOut {}

/// The pool's queue.
struct Pool {
    queue: Mutex<VecDeque<Job>>,
    ready: Condvar,
}

impl Pool {
    fn new() -> Self {
        Pool {
            queue: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
        }
    }

    fn push(&self, job: Job) {
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.push_back(job);
        MOST_QUEUED.fetch_max(queue.len() as u64, Relaxed);
        drop(queue);
        self.ready.notify_one();
    }

    /// The first job of list `list` that no thread has started, if there is
    /// one.
    fn take_for(&self, list: usize) -> Option<Job> {
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let at = queue.iter().position(|job| job.list == list)?;
        queue.remove(at)
    }

    /// The oldest job, waiting for one.
    fn next(&self) -> Job {
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(job) = queue.pop_front() {
                return job;
            }
            queue = self.ready.wait(queue).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// The pool, made at the first hand-over; none if no thread could be made.
fn pool() -> Option<&'static Pool> {
    static POOL: OnceLock<Option<&'static Pool>> = OnceLock::new();
    *POOL.get_or_init(|| {
        let value = std::env::var("SIMONE_DEFER_WORKERS").ok();
        let (workers, known) = parse_workers(value.as_deref());
        // The default is no more than the processors the process may use
        // (`SIMONE_CPU_RESERVE`); a number the owner names is kept.
        let workers = if value.as_deref().is_none_or(|v| v.trim().is_empty()) {
            workers.min(simone_core::cpu::usable_processors().max(1))
        } else {
            workers
        };
        if !known {
            tracing::warn!(
                value = value.as_deref().unwrap_or_default(),
                "SIMONE_DEFER_WORKERS: not a number from 1 to {WORKERS_MOST}; the pool has {WORKERS} threads"
            );
        }
        let pool: &'static Pool = Box::leak(Box::new(Pool::new()));
        let mut started = 0;
        for n in 1..=workers {
            let name = format!("simone-replay {n}");
            let made = std::thread::Builder::new()
                .name(name.clone())
                .stack_size(8 << 20)
                .spawn(move || {
                    simone_tracy::thread_name(&name);
                    crate::threadprio::replay_thread();
                    crate::threadgroups::enter(crate::threadgroups::Group::Replay);
                    // For `SIMONE_SAMPLE`: what the pool threads spend time on.
                    crate::cpusample::note_thread(crate::cpusample::KIND_REPLAY);
                    loop {
                        run_job(pool.next());
                    }
                });
            match made {
                Ok(_) => started += 1,
                Err(e) => tracing::warn!(error = %e, "SIMONE_DEFER_RECORD=worker: no replay thread {n}"),
            }
        }
        tracing::info!(workers = started, "SIMONE_DEFER_RECORD=worker: replay pool started");
        (started > 0).then_some(pool)
    })
}

/// Streams that have been replayed, cleared, with their room (so that a list
/// does not make its vectors again at every recording).
static SPARE: Mutex<Vec<Stream>> = Mutex::new(Vec::new());
const SPARE_MOST: usize = 64;

fn spare_stream() -> Stream {
    SPARE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop()
        .unwrap_or_default()
}

fn give_back(mut stream: Stream) {
    stream.clear();
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    if spare.len() < SPARE_MOST {
        spare.push(stream);
    }
}

/// Since the last report: jobs made, jobs a waiter made itself, waits that
/// slept and their nanoseconds, nanoseconds the jobs ran, the most jobs
/// queued.
static JOBS: AtomicU64 = AtomicU64::new(0);
static STOLEN: AtomicU64 = AtomicU64::new(0);
static WAITS: AtomicU64 = AtomicU64::new(0);
static WAIT_NS: AtomicU64 = AtomicU64::new(0);
static RUN_NS: AtomicU64 = AtomicU64::new(0);
static MOST_QUEUED: AtomicU64 = AtomicU64::new(0);
/// Lists cut into chunks, and the chunks made of them.
static SPLIT: AtomicU64 = AtomicU64::new(0);
static CHUNKS: AtomicU64 = AtomicU64::new(0);
/// Lists that were not cut because calls were made on them in part before
/// the close.
static INLINE: AtomicU64 = AtomicU64::new(0);
/// Hook calls (`SIMONE_DEFER_HOOKS`) that recorded into a host list of their
/// own and did not settle their list.
static HOOKS: AtomicU64 = AtomicU64::new(0);
/// Since the last report: the longest job and the longest list (the first job
/// of a list started to its joining; a list made as one job, that job), in
/// nanoseconds; the most draw-type commands of a list, with the chunks it
/// had (draws in the high word); the nanoseconds that the title's
/// `ExecuteCommandLists` waited for lists.
static MAX_JOB_NS: AtomicU64 = AtomicU64::new(0);
static MAX_LIST_NS: AtomicU64 = AtomicU64::new(0);
static MAX_LIST: AtomicU64 = AtomicU64::new(0);
static ECL_WAIT_NS: AtomicU64 = AtomicU64::new(0);

/// A list of `draws` draw-type commands was given to the pool as `chunks`
/// jobs.
fn note_list(draws: usize, chunks: usize) {
    MAX_LIST.fetch_max((draws as u64) << 32 | chunks as u64, Relaxed);
}

/// The title's `ExecuteCommandLists` waited `since` for the lists it names
/// (`super::settle_lists`).
pub(super) fn note_ecl_wait(since: Instant) {
    let nanos = since.elapsed().as_nanos() as u64;
    ECL_WAIT_NS.fetch_add(nanos, Relaxed);
    crate::frametrace::add(crate::frametrace::Count::ReplayWaitUs, nanos / 1000);
}

/// The title closes list `this` in worker mode: its noted calls go to the
/// pool, which makes them and closes the host list. `false`: the close is to
/// be made here (another mode, nothing noted, a job of the list still with
/// the pool, no pool).
pub(super) fn hand_over(this: This) -> bool {
    if this.is_null() || !pooled() {
        return false;
    }
    // SAFETY: the title passes one of our lists.
    let list = unsafe { &*this.cast::<List>() };
    let rec = &list.rec;
    if rec.open.load(Acquire) && !replaying_here(this) {
        return hand_over_stream(this, list);
    }
    // Exactly "noted, none in flight".
    if rec.state.load(Acquire) != WAITING || list.host.is_none() || replaying_here(this) {
        return false;
    }
    let Some(pool) = pool() else {
        return false;
    };
    let mut stream = {
        let mut noted = rec.noted();
        if streaming() {
            noted.flow.reset();
        }
        std::mem::replace(&mut noted.stream, spare_stream())
    };
    let to = stream.cmds.len();
    // A list that was made in part before its close has a state that its
    // stream does not show: not cut.
    if matches!(mode(), Mode::Chunks | Mode::Stream) && rec.inline.load(Relaxed) {
        INLINE.fetch_add(1, Relaxed);
    }
    if crate::cardzones::times() {
        let draws = stream.cmds.iter().filter(|c| chunks::is_draw(c)).count();
        note_list(draws, 1);
    }
    if mode() == Mode::Chunks
        && !rec.inline.load(Relaxed)
        && let Some(cuts) = chunks::plan(&mut stream, chunk_size())
    {
        let base = list
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pipeline_address();
        start_chunks(pool, this, stream, cuts, base);
        return true;
    }
    // One job in flight, nothing waiting.
    rec.state.store(FLIGHT, Release);
    JOBS.fetch_add(1, Relaxed);
    pool.push(Job {
        list: this as usize,
        stream: Arc::new(stream),
        from: 0,
        to,
        last: true,
        chunk: None,
    });
    true
}

/// The title closes list `this`, which has chunks in flight ([`Mode::Stream`]):
/// what it recorded since the last cut is the last chunk, and the group lets
/// go of its extra unit, so that the chunks are joined when all are done.
fn hand_over_stream(this: This, list: &List) -> bool {
    let rec = &list.rec;
    let Some(pool) = pool() else {
        return false;
    };
    let mut noted = rec.noted();
    let Noted { stream, flow } = &mut *noted;
    let tail = std::mem::replace(stream, spare_stream());
    let Some(group) = flow.group.take() else {
        // (Not reached: the list is open only with a group.)
        *stream = tail;
        return false;
    };
    let (base, prefix_len) = (flow.base, flow.prefix_len);
    let (draws, chunks) = (flow.all, flow.chunks + 1);
    flow.reset();
    drop(noted);
    // Nothing is waiting: the tail goes now, or it holds only the commands
    // that set the state again (and nothing was recorded since the last cut).
    rec.open.store(false, Release);
    rec.state.fetch_and(!WAITING, Release);
    if tail.cmds.len() > prefix_len {
        add_chunk(pool, this, &group, tail, base);
    } else {
        give_back(tail);
    }
    note_list(draws, chunks);
    group.arrive(this, list);
    true
}

/// Gives the chunks `cuts` of the list's `stream` to `pool`, in order. The
/// whole of them is one job in the list's flight: the thread that finishes
/// the last chunk joins them and ends the flight ([`ChunkJob::done`]).
fn start_chunks(pool: &Pool, this: This, stream: Stream, cuts: Vec<chunks::Chunk>, base: usize) {
    // SAFETY: the title passes one of our lists; it is not released while
    // its flight stands.
    let rec = &unsafe { &*this.cast::<List>() }.rec;
    let n = cuts.len();
    rec.state.store(FLIGHT, Release);
    JOBS.fetch_add(n as u64, Relaxed);
    SPLIT.fetch_add(1, Relaxed);
    CHUNKS.fetch_add(n as u64, Relaxed);
    let stream = Arc::new(stream);
    let draws = stream.cmds.iter().filter(|c| chunks::is_draw(c)).count();
    note_list(draws, n);
    let group = Group::new(n, n);
    for (index, cut) in cuts.into_iter().enumerate() {
        pool.push(Job {
            list: this as usize,
            stream: stream.clone(),
            from: cut.from,
            to: cut.to,
            last: false,
            chunk: Some(Box::new(ChunkJob {
                group: group.clone(),
                index,
                prefix: cut.prefix,
                base_pipeline: base,
            })),
        });
    }
}

impl ChunkJob {
    /// Makes the chunk. The first is made on the list itself, which then
    /// holds its host lists and state. A later one is made on a list of its
    /// own, and what it made is given back.
    fn run(
        &self,
        this: This,
        list: &List,
        stream: &Stream,
        from: usize,
        to: usize,
    ) -> Option<ChunkOut> {
        if self.index == 0 {
            replay_range(this, stream, from, to);
            if let Some(host) = list.host.as_ref() {
                host.close();
            }
            return None;
        }
        let Some(host) = super::fresh_list() else {
            tracing::error!(
                chunk = self.index,
                "SIMONE_DEFER_RECORD=chunks: no host list for a chunk; its calls were not made"
            );
            return None;
        };
        // As the part after a cut starts ([`crate::draw::State::replay`]).
        crate::cardzones::own(&host, crate::cardzones::START);
        let mut state = super::spare_state();
        state.set_pipeline(self.base_pipeline as This);
        let shadow = super::chunk_list(list.kind, host, state);
        let there = std::ptr::from_ref::<List>(&shadow) as This;
        replay_cmds(there, stream, &self.prefix, from, to);
        if let Some(host) = shadow.host.as_ref() {
            host.close();
        }
        let List {
            earlier,
            gate,
            host,
            state,
            syncs,
            ..
        } = *shadow;
        Some(ChunkOut {
            earlier,
            gate,
            host: host?,
            state: state.into_inner().unwrap_or_else(|e| e.into_inner()),
            syncs: syncs.into_inner(),
        })
    }

    /// The chunk is done and gave `out`. The last chunk to be done joins
    /// them all and ends the list's flight.
    fn done(self, this: This, list: &List, out: Option<ChunkOut>) {
        let ChunkJob { group, index, .. } = self;
        group.outs.lock().unwrap_or_else(|e| e.into_inner())[index] = out;
        group.arrive(this, list);
    }
}

/// What a list holds of its host lists, in the order they run.
struct Pieces<W, H> {
    /// Each part with the waits before it.
    earlier: Vec<(Vec<W>, H)>,
    /// The waits before `host`.
    gate: Vec<W>,
    host: H,
}

/// The host lists of the chunks of one list, in order, as the host lists of
/// one list cut at waits: the first chunk's, then the next chunk's, each with
/// the waits that stand before its first list.
fn join<W, H>(first: Pieces<W, H>, rest: impl IntoIterator<Item = Pieces<W, H>>) -> Pieces<W, H> {
    let Pieces {
        mut earlier,
        mut gate,
        mut host,
    } = first;
    for next in rest {
        earlier.push((gate, host));
        earlier.extend(next.earlier);
        gate = next.gate;
        host = next.host;
    }
    Pieces {
        earlier,
        gate,
        host,
    }
}

/// The chunks of list `this` are all made: the host lists of the chunks after
/// the first, in order, follow the host lists of the first on the list, and the
/// draw states of those chunks stay with the list, to be given back when the
/// list has run.
fn assemble(this: This, outs: Vec<Option<ChunkOut>>) {
    // SAFETY: the list is not touched by any other thread while its flight
    // stands, and the title does not call it until the flight is done.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    let Some(host) = list.host.take() else {
        return;
    };
    let first = Pieces {
        earlier: std::mem::take(&mut list.earlier)
            .into_iter()
            .map(|p| (p.waits, p.host))
            .collect(),
        gate: std::mem::take(&mut list.gate),
        host,
    };
    let mut lost = 0;
    let mut states = Vec::new();
    let mut syncs = 0;
    let mut rest = Vec::new();
    for out in outs.into_iter().skip(1) {
        match out {
            Some(out) => {
                syncs += out.syncs;
                states.push(out.state);
                rest.push(Pieces {
                    earlier: out.earlier.into_iter().map(|p| (p.waits, p.host)).collect(),
                    gate: out.gate,
                    host: out.host,
                });
            }
            None => lost += 1,
        }
    }
    if lost > 0 {
        tracing::error!(
            lost,
            "SIMONE_DEFER_RECORD=chunks: chunks of a list were not made; their calls are missing"
        );
    }
    let joined = join(first, rest);
    list.earlier = joined
        .earlier
        .into_iter()
        .map(|(waits, host)| super::Part { waits, host })
        .collect();
    list.gate = joined.gate;
    list.host = Some(joined.host);
    list.syncs.fetch_add(syncs, Relaxed);
    list.chunk_states
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .append(&mut states);
}

/// Makes the job on this thread, then counts it done.
fn run_job(job: Job) {
    let _zone = simone_tracy::zone!("list: replay a job");
    let Job {
        list: at,
        stream,
        from,
        to,
        last,
        chunk,
    } = job;
    let this = at as This;
    // SAFETY: the list is not released while a job of it is in flight
    // ([`drain`]).
    let list = unsafe { &*this.cast::<List>() };
    // (`SIMONE_REPLAY_BOOST_SCOPE=list`: which list this pool thread works for.)
    let _mark = crate::threadprio::job(at);
    let started = Instant::now();
    let ticks = crate::frametrace::thread_ticks();
    let timed = crate::replaycost::begin();
    // (`SIMONE_CUT_AB`: the paths of this turn, and the job timed with its
    // draw-type commands.)
    let turn = crate::cutab::begin(|| {
        stream.cmds[from..to].iter().filter(|c| chunks::is_draw(c)).count()
    });
    if let Some(chunk) = &chunk {
        chunk.group.started.get_or_init(Instant::now);
    }
    let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &chunk {
        None => {
            replay_range(this, &stream, from, to);
            if last && let Some(host) = list.host.as_ref() {
                host.close();
            }
            None
        }
        Some(chunk) => chunk.run(this, list, &stream, from, to),
    }));
    let out = match made {
        Ok(out) => out,
        Err(_) => {
            // (The thread's own view of what it replays is not put back.)
            REPLAYING.set(0);
            tracing::error!(
                "SIMONE_DEFER_RECORD=worker: a replay panicked; the calls after it were not made"
            );
            None
        }
    };
    crate::cutab::end(turn);
    crate::replaycost::end(timed);
    let took = started.elapsed().as_nanos() as u64;
    RUN_NS.fetch_add(took, Relaxed);
    MAX_JOB_NS.fetch_max(took, Relaxed);
    crate::frametrace::add(crate::frametrace::Count::ReplayJobs, 1);
    crate::frametrace::add(crate::frametrace::Count::ReplayRunUs, took / 1000);
    crate::frametrace::most(crate::frametrace::Count::ReplayMostUs, took / 1000);
    if crate::frametrace::on() {
        use crate::frametrace::{Count, add, longest, thread_ticks, ticks_us};
        // The job's processor time: less than `took` when the thread waited
        // for a processor (or for a lock) in the job.
        let cpu = ticks_us(thread_ticks().saturating_sub(ticks));
        add(Count::ReplayCpuUs, cpu);
        longest(Count::ReplayMostCpu, took / 1000, cpu);
        longest(Count::ReplayMostCmds, took / 1000, to.saturating_sub(from) as u64);
    }
    // The last job to let go of the stream clears it, before the count of
    // jobs in flight can reach 0.
    if let Some(stream) = Arc::into_inner(stream) {
        give_back(stream);
    }
    match chunk {
        None => {
            MAX_LIST_NS.fetch_max(took, Relaxed);
            finish(&list.rec)
        }
        Some(chunk) => chunk.done(this, list, out),
    }
}

/// Where the waiters sleep. One for all lists, so that the thread that
/// finishes a job never touches a list that its waiter may release the
/// moment the count reaches 0.
static DONE: Mutex<()> = Mutex::new(());
static FINISHED: Condvar = Condvar::new();

/// A job of the list is done.
fn finish(rec: &Recording) {
    let before = rec.state.fetch_sub(FLIGHT, AcqRel);
    // (`rec` may be gone from here.)
    if before >> 1 == 1 {
        drop(DONE.lock().unwrap_or_else(|e| e.into_inner()));
        FINISHED.notify_all();
    }
}

/// Waits until the list's jobs are done, without spinning. A job nobody has
/// started is made here instead.
fn wait_flight(this: This, rec: &Recording) {
    // (`SIMONE_REPLAY_BOOST`: from here, so that the jobs in flight on pool
    // threads are boosted while this thread makes the queued ones.)
    let _boost = (rec.state.load(Acquire) >= FLIGHT)
        .then(|| crate::threadprio::frame_waits(this as usize));
    if let Some(pool) = pool() {
        while let Some(job) = pool.take_for(this as usize) {
            STOLEN.fetch_add(1, Relaxed);
            let _timed = crate::frametrace::timed(crate::frametrace::Count::ReplayByWaiterUs);
            crate::frametrace::add(crate::frametrace::Count::ReplayByWaiter, 1);
            run_job(job);
        }
    }
    wait_flight_done(rec);
}

/// The sleep of [`wait_flight`].
fn wait_flight_done(rec: &Recording) {
    if rec.state.load(Acquire) < FLIGHT {
        return;
    }
    let _zone = simone_tracy::zone!("list: wait for the replay");
    let started = Instant::now();
    let mut guard = DONE.lock().unwrap_or_else(|e| e.into_inner());
    while rec.state.load(Acquire) >= FLIGHT {
        guard = FINISHED.wait(guard).unwrap_or_else(|e| e.into_inner());
    }
    drop(guard);
    WAITS.fetch_add(1, Relaxed);
    WAIT_NS.fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
}

/// With the switch on, in the report a frame's line: jobs, waits and the
/// time of both.
pub(super) fn report(frames: f64) {
    if !pooled() {
        return;
    }
    let [job_ns, list_ns, ecl_ns, biggest] =
        [&MAX_JOB_NS, &MAX_LIST_NS, &ECL_WAIT_NS, &MAX_LIST].map(|c| c.swap(0, Relaxed));
    if matches!(mode(), Mode::Chunks | Mode::Stream) {
        let [split, chunks, inline, hooked] =
            [&SPLIT, &CHUNKS, &INLINE, &HOOKS].map(|c| c.swap(0, Relaxed));
        say!(
            "replay chunks a frame (SIMONE_DEFER_RECORD={}): {:.1} lists cut, into {:.1} chunks; {:.1} lists not cut for calls \
             made before their close; {:.1} hook calls recorded on host lists of their own, which do not settle their list \
             (SIMONE_DEFER_HOOKS={}); the largest list had {} draw-type commands in {} chunks",
            if streaming() { "stream" } else { "chunks" },
            split as f64 / frames,
            chunks as f64 / frames,
            inline as f64 / frames,
            hooked as f64 / frames,
            if hooks() { "1" } else { "off" },
            biggest >> 32,
            biggest & 0xffff_ffff,
        );
    }
    let [jobs, stolen, waits, wait_ns, run_ns, most] =
        [&JOBS, &STOLEN, &WAITS, &WAIT_NS, &RUN_NS, &MOST_QUEUED].map(|c| c.swap(0, Relaxed));
    say!(
        "replay pool a frame: {:.1} jobs ({:.1} made by a waiter), {:.2} ms in jobs, the title threads slept {:.1} \
         times for {:.2} ms in all, ExecuteCommandLists waited {:.2} ms; most queued {most}; the longest job {:.2} ms, the \
         longest list {:.2} ms (its first job's start to its joining)",
        jobs as f64 / frames,
        stolen as f64 / frames,
        run_ns as f64 / 1e6 / frames,
        waits as f64 / frames,
        wait_ns as f64 / 1e6 / frames,
        ecl_ns as f64 / 1e6 / frames,
        job_ns as f64 / 1e6,
        list_ns as f64 / 1e6,
    );
}

/// `count` items at `items`, or none.
fn items<'a, T>(items: *const T, count: u32) -> &'a [T] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items, count as usize) }
}

/// One command, made as the call it stands for is made without the switch.
fn apply(this: This, s: &Stream, cmd: Cmd) {
    use super::with_state;
    match cmd {
        Cmd::Draw {
            vertices,
            instances,
            first,
            first_instance,
        } => state::draw_body(this, vertices, instances, first, first_instance),
        Cmd::DrawIndexed {
            indices,
            instances,
            first,
            base,
            first_instance,
        } => state::draw_indexed_body(this, indices, instances, first, base, first_instance),
        Cmd::Dispatch { x, y, z, threads } => state::dispatch_body(this, x, y, z, threads),
        Cmd::DispatchMesh { x } => state::dispatch_mesh_body(this, x),
        Cmd::Indirect {
            kind,
            stride,
            max,
            counted,
            at,
        } => {
            let at = at as usize;
            let [signature, address, counter, first, second] =
                [0, 1, 2, 3, 4].map(|i| s.words[at + i]);
            let counter = (counter != NONE).then_some(counter);
            if !super::execute_indirect_run(this, (kind, stride, max), address, counter) {
                let arg = [
                    first as u32,
                    (first >> 32) as u32,
                    second as u32,
                    (second >> 32) as u32,
                ];
                super::indirect_dropped(
                    signature as usize as This,
                    stride,
                    &[arg],
                    max,
                    Some(address),
                    counted,
                );
            }
        }
        Cmd::Topology(topology) => state::topology(this, topology),
        Cmd::Viewports { n, at } => state::viewports(this, n, s.ptr(at)),
        Cmd::Scissors { n, at } => state::scissors(this, n, s.ptr(at)),
        Cmd::BlendFactor { at } => state::blend_factor(this, s.ptr_or_null(at)),
        Cmd::StencilRef(reference) => state::stencil_ref(this, reference),
        Cmd::DepthBounds { min, max } => state::depth_bounds(this, min, max),
        Cmd::QuadMask(mask) => state::quad_mask(this, mask),
        Cmd::Heaps { n, at } => state::heaps(this, n, s.ptr(at)),
        Cmd::Pipeline(pipeline) => with_state(this, |_, st| st.set_pipeline(pipeline as This)),
        Cmd::Table {
            compute,
            slot,
            handle,
            layout,
        } => {
            // The note the bind took at its call, back for it (none: none).
            crate::tablefill::put_note(if layout != 0 {
                (handle, layout)
            } else {
                (0, 0)
            });
            if compute {
                state::compute_table(this, slot, handle);
            } else {
                state::graphics_table(this, slot, handle);
            }
        }
        Cmd::Constants {
            compute,
            slot,
            offset,
            n,
            at,
        } => {
            if compute {
                state::compute_constants(this, slot, n, s.ptr(at), offset);
            } else {
                state::graphics_constants(this, slot, n, s.ptr(at), offset);
            }
        }
        Cmd::View {
            compute,
            slot,
            address,
            size,
        } => with_state(this, |_, st| st.set_view(compute, slot, address, size)),
        Cmd::IndexBuffer { at } => state::index_buffer(this, s.ptr_or_null::<IndexView>(at)),
        Cmd::VertexBuffers { start, n, at } => {
            state::vertex_buffers(this, start, n, s.ptr::<VertexView>(at))
        }
        Cmd::ClearVertexBuffers { start, n } => {
            state::vertex_buffers(this, start, n, std::ptr::null())
        }
        Cmd::Targets {
            n,
            at,
            depth,
            records,
        } => {
            let n = n as usize;
            // SAFETY: the handles `targets` copied at `at`.
            let handles = unsafe { std::slice::from_raw_parts(s.ptr::<u64>(at), n) };
            let records = &s.records[records as usize..=records as usize + n];
            let mut next = 0;
            with_state(this, |list, st| {
                st.set_targets_read(
                    list,
                    handles,
                    depth,
                    |_| {
                        next += 1;
                        records[next - 1]
                    },
                    records[n],
                )
            });
        }
        Cmd::UploadBlock { at, len } => with_state(this, |_, st| st.upload_block(at, len)),
        Cmd::Barrier { n, at } => {
            super::barrier(this, n, s.ptr::<Barrier>(at));
        }
        Cmd::BarrierGroups { n, at: None } => super::barrier_groups(this, n, std::ptr::null()),
        Cmd::BarrierGroups { n, at: Some(at) } => {
            // The same groups as a vector of them holds, and so the same
            // host barriers after the drop of repeats (`crate::order`).
            with_noted_groups(s, n, at, |groups| {
                super::barrier_groups(this, n, groups.as_ptr().cast())
            });
        }
        Cmd::CopyBuffer {
            dst,
            dst_offset,
            src,
            src_offset,
            len,
        } => super::copy_buffer_region(this, dst as This, dst_offset, src as This, src_offset, len),
        Cmd::CopyResource { dst, src } => super::copy_resource(this, dst as This, src as This),
        Cmd::CopyTexture {
            x,
            y,
            z,
            at,
            source_box,
        } => {
            let locations = s.ptr::<CopyLocation>(at);
            super::copy_texture_region(
                this,
                locations,
                x,
                y,
                z,
                locations.wrapping_add(1),
                s.ptr_or_null::<[u32; 6]>(source_box),
            )
        }
        Cmd::Resolve {
            dst,
            dst_sub,
            src,
            src_sub,
            format,
        } => super::resolve(this, dst as This, dst_sub, src as This, src_sub, format),
        Cmd::ClearRtv {
            records,
            color,
            count,
            rects,
        } => {
            if let (Some(list), Some(record)) =
                (super::host_list(this), s.records[records as usize])
            {
                super::clear_rtv_with(
                    list,
                    record,
                    s.ptr(color),
                    count,
                    s.ptr_or_null::<Rect>(rects),
                );
            }
        }
        Cmd::ClearDsv {
            records,
            flags,
            depth,
            stencil,
            count,
            rects,
        } => {
            if let (Some(list), Some(record)) =
                (super::host_list(this), s.records[records as usize])
            {
                super::clear_dsv_with(
                    list,
                    record,
                    flags,
                    depth,
                    stencil,
                    count,
                    s.ptr_or_null::<Rect>(rects),
                );
            }
        }
        Cmd::CopyMemory {
            dst,
            src,
            len,
            flags,
        } => super::copy_memory(this, dst, src, len, flags),
        Cmd::BeginQuery { heap, kind, index } => {
            super::begin_query(this, heap as This, kind, index)
        }
        Cmd::EndQuery { heap, kind, index } => super::end_query(this, heap as This, kind, index),
        Cmd::ResolveQueries {
            heap,
            kind,
            first,
            count,
            buffer,
            offset,
        } => super::resolve_queries(
            this,
            heap as This,
            kind,
            first,
            count,
            buffer as This,
            offset,
        ),
        Cmd::Write32 {
            address,
            value,
            waited,
        } => super::write32_with(this, address, value, Some(waited)),
        Cmd::Write64 {
            address,
            value,
            flags,
            waited,
        } => super::write64_with(this, address, value, flags, Some(waited)),
        Cmd::Wait {
            address,
            comparison,
            reference,
            wide,
        } => super::wait_for(this, address, comparison, reference, wide),
        Cmd::SyncCache { flags, control } => super::sync_cache(this, flags, control, 0, 0),
        Cmd::SyncWait { flags, control } => super::sync_wait(this, flags, control, 0, 0),
        Cmd::Scope(scope) => crate::cardzones::set_scope(scope),
        Cmd::Phase(phase) => crate::phasetimes::replay_phase(phase),
        Cmd::Hook(at) => {
            let work = s.hooks[at as usize]
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(work) = work {
                work(this);
            }
        }
    }
}

// The methods of a list with the switch on, by their place in the table of
// `super::METHODS` and `super::MORE_METHODS` (older numbering, as there).

/// `ExecuteIndirect` (slot 59) is not here: the method of `super` notes its
/// run itself ([`indirect`]), after it has looked up what the call names.
pub(super) const METHODS: [(usize, *const ()); 48] = [
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (28, begin_query as *const ()),
    (29, end_query as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_srv as *const ()),
    (44, graphics_srv as *const ()),
    (45, compute_uav as *const ()),
    (46, graphics_uav as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync_cache as *const ()),
    (130, sync_wait as *const ()),
];

/// The methods only newer lists have, by their slot.
pub(super) const NEWER_METHODS: [(usize, *const ()); 3] = [
    (142, quad_mask as *const ()),
    (146, barrier_groups as *const ()),
    (148, allocate_upload as *const ()),
];

pub(super) extern "system" fn draw(
    this: This,
    vertices: u32,
    instances: u32,
    first: u32,
    first_instance: u32,
) {
    let Some(cap) = capture(this) else {
        return state::draw(this, vertices, instances, first, first_instance);
    };
    super::count_draw();
    if super::skip_draws() {
        return;
    }
    cap.push(|_| Cmd::Draw {
        vertices,
        instances,
        first,
        first_instance,
    });
}

pub(super) extern "system" fn draw_indexed(
    this: This,
    indices: u32,
    instances: u32,
    first: u32,
    base: i32,
    first_instance: u32,
) {
    let Some(cap) = capture(this) else {
        return state::draw_indexed(this, indices, instances, first, base, first_instance);
    };
    super::count_draw();
    if super::skip_draws() {
        return;
    }
    cap.push(|_| Cmd::DrawIndexed {
        indices,
        instances,
        first,
        base,
        first_instance,
    });
}

pub(super) extern "system" fn dispatch(this: This, x: u32, y: u32, z: u32) {
    let Some(cap) = capture(this) else {
        return state::dispatch(this, x, y, z);
    };
    super::count_dispatch();
    if super::skip_draws() {
        return;
    }
    cap.push(|_| Cmd::Dispatch {
        x,
        y,
        z,
        threads: false,
    });
}

pub(super) extern "system" fn dispatch_x(this: This, x: u32, y: u32, z: u32, flags: u32) {
    let Some(cap) = capture(this) else {
        return super::dispatch_x(this, x, y, z, flags);
    };
    #[cfg(feature = "diagnostics")]
    {
        *super::DISPATCH_X
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(flags)
            .or_default() += 1;
    }
    super::count_dispatch();
    if super::skip_draws() {
        return;
    }
    cap.push(|_| Cmd::Dispatch {
        x,
        y,
        z,
        threads: flags & super::USE_THREAD_DIMENSIONS != 0,
    });
}

pub(super) extern "system" fn dispatch_mesh(this: This, x: u32, y: u32, z: u32) {
    let Some(cap) = capture(this) else {
        return state::dispatch_mesh(this, x, y, z);
    };
    super::count_draw();
    if super::skip_draws() {
        return;
    }
    if y * z != 1 {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                x,
                y,
                z,
                "mesh dispatches: one with y or z groups; only x is run (said once)"
            )
        });
    }
    cap.push(|_| Cmd::DispatchMesh { x });
}

pub(super) extern "system" fn dispatch_mesh_x(
    this: This,
    x: u32,
    flags: u64,
    indirect: u64,
    payload: u64,
) {
    let Some(cap) = capture(this) else {
        return state::dispatch_mesh_x(this, x, flags, indirect, payload);
    };
    super::count_draw();
    if super::skip_draws() {
        return;
    }
    if indirect != 0 {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("mesh dispatches: an indirect one dropped (said once)"));
        return;
    }
    cap.push(|_| Cmd::DispatchMesh { x });
}

/// `ExecuteIndirect` after its lookups (`super::execute_indirect`): notes the
/// run if the list's calls are noted. False: the caller runs it at once.
pub(super) fn indirect(
    this: This,
    signature: This,
    arg: [u32; 4],
    (kind, stride, max): (u32, u32, u32),
    address: u64,
    counter: Option<u64>,
    counted: bool,
) -> bool {
    if !on() {
        return false;
    }
    let Some(cap) = capture(this) else {
        return false;
    };
    cap.push(|s| Cmd::Indirect {
        kind,
        stride,
        max,
        counted,
        at: s.put(&[
            signature as usize as u64,
            address,
            counter.unwrap_or(NONE),
            u64::from(arg[0]) | u64::from(arg[1]) << 32,
            u64::from(arg[2]) | u64::from(arg[3]) << 32,
        ]),
    });
    true
}

pub(super) extern "system" fn topology(this: This, topology: u32) {
    match capture(this) {
        Some(cap) => cap.push(|_| Cmd::Topology(topology)),
        None => state::topology(this, topology),
    }
}

pub(super) extern "system" fn viewports(
    this: This,
    count: u32,
    viewports: *const windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT,
) {
    let Some(cap) = capture(this) else {
        return state::viewports(this, count, viewports);
    };
    let given = items(viewports, count);
    cap.push(|s| Cmd::Viewports {
        n: given.len() as u32,
        at: s.put(given),
    });
}

pub(super) extern "system" fn scissors(
    this: This,
    count: u32,
    rects: *const windows::Win32::Foundation::RECT,
) {
    let Some(cap) = capture(this) else {
        return state::scissors(this, count, rects);
    };
    let given = items(rects, count);
    cap.push(|s| Cmd::Scissors {
        n: given.len() as u32,
        at: s.put(given),
    });
}

pub(super) extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let Some(cap) = capture(this) else {
        return state::blend_factor(this, factor);
    };
    // SAFETY: the title passes four floats or null.
    let given = unsafe { factor.as_ref() }.copied();
    cap.push(|s| Cmd::BlendFactor {
        at: given.map(|f| s.put_one(f)),
    });
}

pub(super) extern "system" fn stencil_ref(this: This, reference: u32) {
    match capture(this) {
        Some(cap) => cap.push(|_| Cmd::StencilRef(reference)),
        None => state::stencil_ref(this, reference),
    }
}

pub(super) extern "system" fn depth_bounds(this: This, min: f32, max: f32) {
    match capture(this) {
        Some(cap) => cap.push(|_| Cmd::DepthBounds { min, max }),
        None => state::depth_bounds(this, min, max),
    }
}

pub(super) extern "system" fn quad_mask(this: This, mask: u64) {
    match capture(this) {
        Some(cap) => cap.push(|_| Cmd::QuadMask(mask)),
        None => state::quad_mask(this, mask),
    }
}

pub(super) extern "system" fn heaps(this: This, count: u32, heaps: *const This) {
    let Some(cap) = capture(this) else {
        return state::heaps(this, count, heaps);
    };
    let given = items(heaps, count);
    cap.push(|s| {
        // The state keeps the heaps by address: held until the replay is done.
        given.iter().for_each(|&h| s.pin(h));
        Cmd::Heaps {
            n: given.len() as u32,
            at: s.put(given),
        }
    });
}

pub(super) extern "system" fn set_pipeline(this: This, pipeline: This) {
    let Some(cap) = capture(this) else {
        return super::set_pipeline(this, pipeline);
    };
    crate::pipeline::bound(pipeline);
    // The title may release the pipeline before the list is closed.
    cap.push(|s| {
        s.pin(pipeline);
        Cmd::Pipeline(pipeline as usize)
    });
}

fn table(this: This, compute: bool, slot: u32, handle: u64) {
    let Some(cap) = capture(this) else {
        return if compute {
            state::compute_table(this, slot, handle)
        } else {
            state::graphics_table(this, slot, handle)
        };
    };
    // The bind takes the thread's note of its table now ([`Cmd::Table`]).
    cap.push(|_| Cmd::Table {
        compute,
        slot,
        handle,
        layout: crate::tablefill::noted(handle).unwrap_or(0),
    });
}

pub(super) extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
    table(this, true, slot, handle);
}

pub(super) extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
    table(this, false, slot, handle);
}

fn constants(this: This, compute: bool, slot: u32, values: &[u32], offset: u32) {
    if let Some(cap) = capture(this) {
        cap.push(|s| Cmd::Constants {
            compute,
            slot,
            offset,
            n: values.len() as u32,
            at: s.put(values),
        });
    } else if compute {
        state::compute_constants(this, slot, values.len() as u32, values.as_ptr(), offset);
    } else {
        state::graphics_constants(this, slot, values.len() as u32, values.as_ptr(), offset);
    }
}

pub(super) extern "system" fn compute_constant(this: This, slot: u32, value: u32, offset: u32) {
    constants(this, true, slot, &[value], offset);
}

pub(super) extern "system" fn graphics_constant(this: This, slot: u32, value: u32, offset: u32) {
    constants(this, false, slot, &[value], offset);
}

pub(super) extern "system" fn compute_constants(
    this: This,
    slot: u32,
    count: u32,
    values: *const u32,
    offset: u32,
) {
    constants(this, true, slot, items(values, count), offset);
}

pub(super) extern "system" fn graphics_constants(
    this: This,
    slot: u32,
    count: u32,
    values: *const u32,
    offset: u32,
) {
    constants(this, false, slot, items(values, count), offset);
}

pub(super) extern "system" fn compute_view(this: This, slot: u32, address: u64) {
    let Some(cap) = capture(this) else {
        return state::compute_view(this, slot, address);
    };
    #[cfg(feature = "diagnostics")]
    crate::writers::view(true, slot, address, false);
    cap.push(|_| Cmd::View {
        compute: true,
        slot,
        address,
        size: 0,
    });
}

pub(super) extern "system" fn graphics_view(this: This, slot: u32, address: u64) {
    let Some(cap) = capture(this) else {
        return state::graphics_view(this, slot, address);
    };
    #[cfg(feature = "diagnostics")]
    crate::writers::view(false, slot, address, false);
    cap.push(|_| Cmd::View {
        compute: false,
        slot,
        address,
        size: 0,
    });
}

/// A root shader resource or unordered access view: the size the engine's
/// setter stored is taken now, on this thread ([`Cmd::View`]).
fn sized_view(this: This, compute: bool, uav: bool, slot: u32, address: u64) {
    let Some(cap) = capture(this) else {
        return match (compute, uav) {
            (true, false) => state::compute_srv(this, slot, address),
            (false, false) => state::graphics_srv(this, slot, address),
            (true, true) => state::compute_uav(this, slot, address),
            (false, true) => state::graphics_uav(this, slot, address),
        };
    };
    let size = state::root_size(compute, uav, slot, address);
    cap.push(|_| Cmd::View {
        compute,
        slot,
        address,
        size,
    });
}

pub(super) extern "system" fn compute_srv(this: This, slot: u32, address: u64) {
    sized_view(this, true, false, slot, address);
}

pub(super) extern "system" fn graphics_srv(this: This, slot: u32, address: u64) {
    sized_view(this, false, false, slot, address);
}

pub(super) extern "system" fn compute_uav(this: This, slot: u32, address: u64) {
    sized_view(this, true, true, slot, address);
}

pub(super) extern "system" fn graphics_uav(this: This, slot: u32, address: u64) {
    sized_view(this, false, true, slot, address);
}

pub(super) extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let Some(cap) = capture(this) else {
        return state::index_buffer(this, view);
    };
    // SAFETY: the title passes a view or null.
    let given = unsafe { view.as_ref() }.copied();
    cap.push(|s| Cmd::IndexBuffer {
        at: given.map(|v| s.put_one(v)),
    });
}

pub(super) extern "system" fn vertex_buffers(
    this: This,
    start: u32,
    count: u32,
    views: *const VertexView,
) {
    let Some(cap) = capture(this) else {
        return state::vertex_buffers(this, start, count, views);
    };
    if views.is_null() {
        cap.push(|_| Cmd::ClearVertexBuffers { start, n: count });
    } else {
        let given = items(views, count);
        cap.push(|s| Cmd::VertexBuffers {
            start,
            n: given.len() as u32,
            at: s.put(given),
        });
    }
}

pub(super) extern "system" fn targets(
    this: This,
    count: u32,
    handles: *const u64,
    one_range: i32,
    depth: *const u64,
) {
    let Some(cap) = capture(this) else {
        return state::targets(this, count, handles, one_range, depth);
    };
    // As `state::targets` reads them: a copy of the handles, on the stack up
    // to the eight targets a list sets at most.
    let mut fixed = [0u64; 8];
    let more: Vec<u64>;
    let handles: &[u64] = if one_range != 0 && !handles.is_null() {
        // SAFETY: the title passes the first handle.
        let first = unsafe { *handles };
        match fixed.get_mut(..count as usize) {
            Some(fixed) => {
                for (i, h) in fixed.iter_mut().enumerate() {
                    *h = first + 128 * i as u64;
                }
                fixed
            }
            None => {
                more = (0..u64::from(count)).map(|i| first + 128 * i).collect();
                &more
            }
        }
    } else {
        let given = items(handles, count);
        match fixed.get_mut(..given.len()) {
            Some(fixed) => {
                fixed.copy_from_slice(given);
                fixed
            }
            None => {
                more = given.to_vec();
                &more
            }
        }
    };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    cap.push(|s| {
        let at = s.put(handles);
        // The views the handles name now: the title may write the descriptors
        // before the list is closed.
        let records = s.records.len() as u32;
        for &h in handles {
            s.records.push(crate::descriptor::rtv_record(h));
        }
        s.records.push(crate::descriptor::dsv_record(depth));
        Cmd::Targets {
            n: handles.len() as u32,
            at,
            depth,
            records,
        }
    });
}

pub(super) extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    let Some(cap) = capture(this) else {
        return super::barrier(this, count, barriers);
    };
    if !barriers.is_null() && count > 0 {
        let given = items(barriers, count);
        cap.push(|s| Cmd::Barrier {
            n: count,
            at: s.put(given),
        });
    }
    0
}

/// What the title's barrier groups hold, as the call has it (`crate::barriers`).
#[repr(C)]
#[derive(Clone, Copy)]
struct RawGroup {
    kind: u32,
    count: u32,
    records: u64,
}

/// Copies the title's `count` barrier groups and their records into the
/// arena, as many as the host reads. The groups come first, two words each
/// (kind and count, then where the records are: 0 for none, [`UNREAD_RECORDS`]
/// for a kind the host does not read, else the word the records start at plus
/// one). `None`: the call is one the host does not read the groups of.
fn put_groups(s: &mut Stream, count: u32, groups: *const u8) -> Option<u32> {
    use crate::barriers::{
        BUFFER_RECORD_BYTES, GROUP_BUFFER, GROUP_TEXTURE, MOST_GROUPS, MOST_RECORDS,
        TEXTURE_RECORD_BYTES,
    };
    if groups.is_null() || count > MOST_GROUPS {
        return None;
    }
    // SAFETY: the title passes `count` groups.
    let given = unsafe { std::slice::from_raw_parts(groups.cast::<RawGroup>(), count as usize) };
    let at = s.words.len();
    s.words.resize(at + 2 * given.len(), 0);
    for (i, group) in given.iter().enumerate() {
        let place = if group.records == 0 || group.count == 0 || group.count > MOST_RECORDS {
            // The host reads these as one empty group, whatever the kind.
            0
        } else {
            let size = match group.kind {
                GROUP_BUFFER => BUFFER_RECORD_BYTES,
                GROUP_TEXTURE => TEXTURE_RECORD_BYTES,
                _ => 0,
            };
            if size == 0 {
                UNREAD_RECORDS
            } else {
                // SAFETY: the group holds `count` records of its kind.
                let records = unsafe {
                    std::slice::from_raw_parts(
                        group.records as usize as *const u8,
                        group.count as usize * size,
                    )
                };
                u64::from(s.put(records)) + 1
            }
        };
        s.words[at + 2 * i] = u64::from(group.kind) | u64::from(group.count) << 32;
        s.words[at + 2 * i + 1] = place;
    }
    Some(at as u32)
}

pub(super) extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    let Some(cap) = capture(this) else {
        return super::barrier_groups(this, count, groups);
    };
    // (A call of no groups does nothing.)
    if count == 0 {
        return;
    }
    cap.push(|s| Cmd::BarrierGroups {
        n: count,
        at: put_groups(s, count, groups),
    });
}

pub(super) extern "system" fn copy_buffer_region(
    this: This,
    dst: This,
    dst_offset: u64,
    src: This,
    src_offset: u64,
    len: u64,
) {
    match capture(this) {
        Some(cap) => cap.push(|_| Cmd::CopyBuffer {
            dst: dst as usize,
            dst_offset,
            src: src as usize,
            src_offset,
            len,
        }),
        None => super::copy_buffer_region(this, dst, dst_offset, src, src_offset, len),
    }
}

pub(super) extern "system" fn copy_resource(this: This, dst: This, src: This) {
    match capture(this) {
        Some(cap) => cap.push(|_| Cmd::CopyResource {
            dst: dst as usize,
            src: src as usize,
        }),
        None => super::copy_resource(this, dst, src),
    }
}

pub(super) extern "system" fn copy_resource_x(this: This, dst: This, src: This, flags: u32) {
    match capture(this) {
        Some(cap) => cap.push(|_| Cmd::CopyResource {
            dst: dst as usize,
            src: src as usize,
        }),
        None => super::copy_resource_x(this, dst, src, flags),
    }
}

pub(super) extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    let Some(cap) = capture(this) else {
        return super::copy_texture_region(this, dst, x, y, z, src, source_box);
    };
    // SAFETY: the title passes both locations (null is tolerated: the copy
    // is then none).
    let (Some(&dst), Some(&src)) = (unsafe { dst.as_ref() }, unsafe { src.as_ref() }) else {
        return;
    };
    // SAFETY: the title passes a box or null.
    let source_box = unsafe { source_box.as_ref() }.copied();
    cap.push(|s| Cmd::CopyTexture {
        x,
        y,
        z,
        at: s.put(&[dst, src]),
        source_box: source_box.map(|b| s.put_one(b)),
    });
}

#[allow(clippy::too_many_arguments)] // the method's own arguments
pub(super) extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

pub(super) extern "system" fn resolve(
    this: This,
    dst: This,
    dst_sub: u32,
    src: This,
    src_sub: u32,
    format: u32,
) {
    match capture(this) {
        Some(cap) => cap.push(|_| Cmd::Resolve {
            dst: dst as usize,
            dst_sub,
            src: src as usize,
            src_sub,
            format,
        }),
        None => super::resolve(this, dst, dst_sub, src, src_sub, format),
    }
}

/// The rectangles of a clear, if it has any.
fn rects_of<'a>(count: u32, rects: *const Rect) -> Option<&'a [Rect]> {
    (count > 0 && !rects.is_null()).then(|| items(rects, count))
}

pub(super) extern "system" fn clear_rtv(
    this: This,
    handle: u64,
    color: *const [f32; 4],
    count: u32,
    rects: *const Rect,
) {
    let Some(cap) = capture(this) else {
        return super::clear_rtv(this, handle, color, count, rects);
    };
    // The view at the handle now, as `clear_rtv` reads it (a handle without
    // one clears nothing, and so does a call without a colour).
    let Some(record) = crate::descriptor::rtv_record(handle) else {
        return;
    };
    // SAFETY: the title passes four floats (null is tolerated).
    let Some(&color) = (unsafe { color.as_ref() }) else {
        return;
    };
    let rects = rects_of(count, rects);
    cap.push(|s| {
        s.records.push(Some(record));
        Cmd::ClearRtv {
            records: s.records.len() as u32 - 1,
            color: s.put_one(color),
            count,
            rects: rects.map(|r| s.put(r)),
        }
    });
}

pub(super) extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    let Some(cap) = capture(this) else {
        return super::clear_dsv(this, handle, flags, depth, stencil, count, rects);
    };
    let Some(record) = crate::descriptor::dsv_record(handle) else {
        return;
    };
    let rects = rects_of(count, rects);
    cap.push(|s| {
        s.records.push(Some(record));
        Cmd::ClearDsv {
            records: s.records.len() as u32 - 1,
            flags,
            depth,
            stencil,
            count,
            rects: rects.map(|r| s.put(r)),
        }
    });
}

pub(super) extern "system" fn copy_memory(this: This, dst: u64, src: u64, len: u64, flags: u32) {
    match capture(this) {
        // (Without both addresses the call does nothing.)
        Some(_) if dst == 0 || src == 0 => {}
        Some(cap) => cap.push(|_| Cmd::CopyMemory {
            dst,
            src,
            len,
            flags,
        }),
        None => super::copy_memory(this, dst, src, len, flags),
    }
}

pub(super) extern "system" fn begin_query(this: This, heap: This, kind: u32, index: u32) {
    match capture(this) {
        Some(cap) => cap.push(|_| Cmd::BeginQuery {
            heap: heap as usize,
            kind,
            index,
        }),
        None => super::begin_query(this, heap, kind, index),
    }
}

pub(super) extern "system" fn end_query(this: This, heap: This, kind: u32, index: u32) {
    match capture(this) {
        Some(cap) => cap.push(|_| Cmd::EndQuery {
            heap: heap as usize,
            kind,
            index,
        }),
        None => super::end_query(this, heap, kind, index),
    }
}

pub(super) extern "system" fn resolve_queries(
    this: This,
    heap: This,
    kind: u32,
    first: u32,
    count: u32,
    buffer: This,
    offset: u64,
) {
    match capture(this) {
        Some(cap) => cap.push(|_| Cmd::ResolveQueries {
            heap: heap as usize,
            kind,
            first,
            count,
            buffer: buffer as usize,
            offset,
        }),
        None => super::resolve_queries(this, heap, kind, first, count, buffer, offset),
    }
}

pub(super) extern "system" fn write32(
    this: This,
    address: u64,
    value: u32,
    flush: u32,
    flags: u32,
) {
    match capture(this) {
        Some(cap) => {
            let waited = super::waited(address, 4);
            cap.push(|_| Cmd::Write32 {
                address,
                value,
                waited,
            })
        }
        None => super::write32(this, address, value, flush, flags),
    }
}

pub(super) extern "system" fn write64(
    this: This,
    address: u64,
    value: u64,
    flush: u32,
    flags: u32,
) {
    match capture(this) {
        Some(cap) => {
            let waited = super::waited(address, 8);
            cap.push(|_| Cmd::Write64 {
                address,
                value,
                flags,
                waited,
            })
        }
        None => super::write64(this, address, value, flush, flags),
    }
}

fn wait(this: This, address: u64, comparison: u32, reference: u64, wide: bool) {
    match capture(this) {
        Some(cap) => {
            // The wait only records a fact (the memory it reads): noted at
            // the call, as the immediate path does, so that a write of
            // another list sees it whenever it is replayed.
            super::waited_at(&super::ValueWait {
                address,
                comparison,
                reference,
                wide,
            });
            cap.push(|_| Cmd::Wait {
                address,
                comparison,
                reference,
                wide,
            })
        }
        None => super::wait_for(this, address, comparison, reference, wide),
    }
}

pub(super) extern "system" fn wait_value(
    this: This,
    address: u64,
    comparison: u32,
    reference: u64,
) {
    wait(this, address, comparison, reference, false);
}

pub(super) extern "system" fn wait_value64(
    this: This,
    address: u64,
    comparison: u32,
    reference: u64,
) {
    wait(this, address, comparison, reference, true);
}

pub(super) extern "system" fn sync_cache(
    this: This,
    flags: u32,
    control: u32,
    address: u64,
    size: u64,
) {
    match capture(this) {
        Some(cap) => cap.push(|_| Cmd::SyncCache { flags, control }),
        None => super::sync_cache(this, flags, control, address, size),
    }
}

pub(super) extern "system" fn sync_wait(
    this: This,
    flags: u32,
    control: u32,
    address: u64,
    size: u64,
) {
    match capture(this) {
        Some(cap) => cap.push(|_| Cmd::SyncWait { flags, control }),
        None => super::sync_wait(this, flags, control, address, size),
    }
}

/// `AllocateUpload`: the block is made and its address is the answer at
/// once (the title writes into it right away). The state's note of the block
/// waits for the close, in order with the calls around it.
pub(super) extern "system" fn allocate_upload(this: This, size: u32, alignment: u32) -> *mut u8 {
    let Some(cap) = capture(this) else {
        return super::allocate_upload(this, size, alignment);
    };
    let Some((at, size)) = super::upload_block_made(this, size, alignment) else {
        return std::ptr::null_mut();
    };
    cap.push(|_| Cmd::UploadBlock {
        at: at as u64,
        len: size,
    });
    at
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{self, Object, Table};

    #[test]
    fn the_switch_names_off_close_worker_and_chunks() {
        assert_eq!(parse_mode(None), (Mode::Off, true));
        assert_eq!(parse_mode(Some("")), (Mode::Off, true));
        assert_eq!(parse_mode(Some("off")), (Mode::Off, true));
        assert_eq!(parse_mode(Some(" 0 ")), (Mode::Off, true));
        assert_eq!(parse_mode(Some("close")), (Mode::Close, true));
        assert_eq!(parse_mode(Some(" Close ")), (Mode::Close, true));
        assert_eq!(parse_mode(Some("worker")), (Mode::Worker, true));
        assert_eq!(parse_mode(Some("Worker ")), (Mode::Worker, true));
        assert_eq!(parse_mode(Some("chunks")), (Mode::Chunks, true));
        assert_eq!(parse_mode(Some(" Chunks")), (Mode::Chunks, true));
        assert_eq!(parse_mode(Some("stream")), (Mode::Stream, true));
        assert_eq!(parse_mode(Some(" Stream ")), (Mode::Stream, true));
        assert_eq!(parse_mode(Some("many")), (Mode::Off, false));
    }

    #[test]
    fn the_chunk_size_is_a_number_from_one_to_the_most() {
        assert_eq!(parse_chunk(None), (CHUNK, true));
        assert_eq!(parse_chunk(Some("")), (CHUNK, true));
        assert_eq!(parse_chunk(Some(" 64 ")), (64, true));
        assert_eq!(parse_chunk(Some("1")), (1, true));
        assert_eq!(parse_chunk(Some("100000")), (100_000, true));
        assert_eq!(parse_chunk(Some("0")), (CHUNK, false));
        assert_eq!(parse_chunk(Some("100001")), (CHUNK, false));
        assert_eq!(parse_chunk(Some("big")), (CHUNK, false));
    }

    #[test]
    fn the_pool_size_is_a_number_from_one_to_the_most() {
        assert_eq!(parse_workers(None), (WORKERS, true));
        assert_eq!(parse_workers(Some("")), (WORKERS, true));
        assert_eq!(parse_workers(Some(" 4 ")), (4, true));
        assert_eq!(parse_workers(Some("1")), (1, true));
        assert_eq!(parse_workers(Some("32")), (32, true));
        assert_eq!(parse_workers(Some("0")), (WORKERS, false));
        assert_eq!(parse_workers(Some("33")), (WORKERS, false));
        assert_eq!(parse_workers(Some("many")), (WORKERS, false));
    }

    /// A list with no host list: its calls do nothing, and a replay of them
    /// is only counted. It stands where the title's list would, for the
    /// jobs.
    fn bare_list() -> Box<List> {
        Box::new(List {
            object: Object::new(&super::super::LIST_FUNCTIONS),
            kind: 0,
            put: [0; 5],
            reserved: [0; 64],
            graphics_root_headers: [0; 128],
            compute_root_headers: [0; 128],
            pipeline_shadow: [0; 8],
            newer: [0; 256],
            uploads: Default::default(),
            host: None,
            state: Default::default(),
            earlier: Vec::new(),
            gate: Vec::new(),
            chunk_states: Default::default(),
            taken: Default::default(),
            worked: Default::default(),
            syncs: Default::default(),
            rec: Default::default(),
        })
    }

    fn some_commands(n: u32) -> Stream {
        let mut s = Stream::default();
        for i in 0..n {
            s.cmds.push(Cmd::Topology(i));
        }
        s
    }

    fn job_of(list: &List, stream: Stream, last: bool) -> (Job, std::sync::Weak<Stream>) {
        let to = stream.cmds.len();
        let stream = Arc::new(stream);
        let weak = Arc::downgrade(&stream);
        let job = Job {
            list: std::ptr::from_ref(list) as usize,
            stream,
            from: 0,
            to,
            last,
            chunk: None,
        };
        (job, weak)
    }

    #[test]
    fn a_job_runs_on_a_pool_thread_and_wakes_the_waiter() {
        let list = bare_list();
        // As `hand_over` leaves the list: one job in flight.
        list.rec.state.store(FLIGHT, Release);
        let (job, weak) = job_of(&list, some_commands(5), true);
        let pool: &'static Pool = Box::leak(Box::new(Pool::new()));
        pool.push(job);
        let worker = std::thread::spawn(move || {
            let me = std::thread::current().id();
            run_job(pool.next());
            me
        });
        wait_flight_done(&list.rec);
        assert_eq!(list.rec.state.load(Acquire), 0);
        let me = worker.join().unwrap();
        assert_ne!(me, std::thread::current().id());
        // The last to hold the stream gave it back, cleared.
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn the_chunks_of_a_list_are_one_flight_that_ends_with_the_last_chunk() {
        let list = bare_list();
        let this = std::ptr::from_ref(&*list) as This;
        let pool = Pool::new();
        let cuts = (0..4)
            .map(|i| chunks::Chunk {
                from: i * 2,
                to: i * 2 + 2,
                prefix: if i == 0 {
                    Vec::new()
                } else {
                    vec![Cmd::Topology(9)]
                },
            })
            .collect();
        start_chunks(&pool, this, some_commands(8), cuts, 0);
        // One flight for the four chunks.
        assert_eq!(list.rec.state.load(Acquire), FLIGHT);
        let mut jobs: Vec<Job> = std::iter::from_fn(|| pool.take_for(this as usize)).collect();
        assert_eq!(jobs.len(), 4);
        let places: Vec<_> = jobs.iter().map(|j| (j.from, j.to)).collect();
        assert_eq!(places, [(0, 2), (2, 4), (4, 6), (6, 8)]);
        // Run them on other threads, the first chunk last: the flight stands
        // until the last one is done, whatever the order.
        let first = jobs.remove(0);
        let threads: Vec<_> = jobs
            .into_iter()
            .map(|job| std::thread::spawn(move || run_job(job)))
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(list.rec.state.load(Acquire), FLIGHT);
        run_job(first);
        assert_eq!(list.rec.state.load(Acquire), 0);
    }

    #[test]
    fn a_streamed_list_is_in_flight_until_the_chunks_and_the_recording_are_done() {
        let list = bare_list();
        let this = std::ptr::from_ref(&*list) as This;
        let pool = Pool::new();
        // As the first cut leaves the list: open, one flight, the group with
        // the recording's own unit.
        let group = Group::new(1, 0);
        list.rec.open.store(true, Release);
        list.rec.state.fetch_add(FLIGHT, AcqRel);
        add_chunk(&pool, this, &group, some_commands(2), 0);
        add_chunk(&pool, this, &group, some_commands(3), 0);
        while let Some(job) = pool.take_for(this as usize) {
            run_job(job);
        }
        // Both chunks are done, the title still records.
        assert_eq!(list.rec.state.load(Acquire), FLIGHT);
        group.arrive(this, &list);
        assert_eq!(list.rec.state.load(Acquire), 0);
        // The other way: the recording ends first, the chunks join.
        let group = Group::new(1, 0);
        list.rec.state.fetch_add(FLIGHT, AcqRel);
        add_chunk(&pool, this, &group, some_commands(1), 0);
        group.arrive(this, &list);
        assert_eq!(list.rec.state.load(Acquire), FLIGHT);
        run_job(pool.take_for(this as usize).unwrap());
        assert_eq!(list.rec.state.load(Acquire), 0);
    }

    #[test]
    fn a_list_that_is_asked_for_in_the_middle_of_its_recording_ends_its_streaming() {
        let list = bare_list();
        let this = std::ptr::from_ref(&*list) as This;
        let pool = Pool::new();
        let group = Group::new(1, 0);
        {
            let mut noted = list.rec.noted();
            let flow = &mut noted.flow;
            flow.group = Some(group.clone());
            flow.base = 0x77;
        }
        list.rec.open.store(true, Release);
        list.rec.state.fetch_add(FLIGHT, AcqRel);
        add_chunk(&pool, this, &group, some_commands(2), 0x77);
        run_job(pool.take_for(this as usize).unwrap());
        assert_eq!(list.rec.state.load(Acquire), FLIGHT);
        // No more chunks: the group's unit goes, the flight ends, no cut
        // follows, and the pipeline the list started with is told.
        assert_eq!(end_open(this, &list), Some(0x77));
        assert_eq!(list.rec.state.load(Acquire), 0);
        assert!(!list.rec.open.load(Acquire));
        assert!(list.rec.inline.load(Acquire));
        assert!(list.rec.noted().flow.group.is_none());
        assert_eq!(end_open(this, &list), None);
        // A new recording starts clean.
        fresh(this);
        assert!(!list.rec.inline.load(Acquire));
    }

    #[test]
    fn a_pinned_object_is_held_until_the_stream_is_cleared_and_by_a_new_stream() {
        let object = Object::new(&COUNTED);
        let this: This = &object;
        let mut first = Stream::default();
        let mut carry = chunks::Carry::new();
        carry.note(&first, Cmd::Pipeline(this as usize));
        // The prefix of another stream holds the pipeline of its own.
        let mut next = Stream::default();
        let prefix = carry.prefix(&mut next, true);
        assert!(matches!(prefix[..], [Cmd::Pipeline(p)] if p == this as usize));
        assert_eq!(next.pins.len(), 1);
        first.clear();
        assert_eq!(object::add_ref(this), 2);
        object::release(this);
        next.clear();
        assert_eq!(object::add_ref(this), 1);
        object::release(this);
    }

    #[test]
    fn a_waiter_makes_the_chunks_of_its_list_itself() {
        let list = bare_list();
        let this = std::ptr::from_ref(&*list) as This;
        // (`wait_flight` asks the real pool: here the jobs are with a pool
        // of this test, so they are taken as the waiter takes them.)
        let pool = Pool::new();
        let cuts = vec![
            chunks::Chunk {
                from: 0,
                to: 2,
                prefix: Vec::new(),
            },
            chunks::Chunk {
                from: 2,
                to: 4,
                prefix: vec![Cmd::Topology(1)],
            },
        ];
        start_chunks(&pool, this, some_commands(4), cuts, 0);
        while let Some(job) = pool.take_for(this as usize) {
            run_job(job);
        }
        wait_flight_done(&list.rec);
        assert_eq!(list.rec.state.load(Acquire), 0);
    }

    #[test]
    fn the_flight_of_a_list_counts_its_jobs_and_wakes_every_waiter() {
        let rec = Arc::new(Recording::default());
        rec.state.store(2 * FLIGHT, Release);
        let waiters: Vec<_> = (0..3)
            .map(|_| {
                let rec = rec.clone();
                std::thread::spawn(move || wait_flight_done(&rec))
            })
            .collect();
        std::thread::sleep(std::time::Duration::from_millis(50));
        finish(&rec);
        // One job is still with the pool: the waiters sleep on.
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(waiters.iter().all(|w| !w.is_finished()));
        assert_eq!(rec.state.load(Acquire), FLIGHT);
        finish(&rec);
        for w in waiters {
            w.join().unwrap();
        }
        assert_eq!(rec.state.load(Acquire), 0);
    }

    #[test]
    fn a_waiter_can_take_the_queued_job_of_its_list_and_no_other() {
        let (mine, other) = (bare_list(), bare_list());
        mine.rec.state.store(2 * FLIGHT, Release);
        other.rec.state.store(FLIGHT, Release);
        let pool = Pool::new();
        let (first, w1) = job_of(&mine, some_commands(1), false);
        let (second, w2) = job_of(&other, some_commands(1), true);
        let (third, w3) = job_of(&mine, some_commands(2), true);
        pool.push(first);
        pool.push(second);
        pool.push(third);
        let at = std::ptr::from_ref(&*mine) as usize;
        // The list's jobs in the order they were queued.
        let a = pool.take_for(at).unwrap();
        assert_eq!(a.to, 1);
        let b = pool.take_for(at).unwrap();
        assert_eq!(b.to, 2);
        assert!(pool.take_for(at).is_none());
        run_job(a);
        run_job(b);
        assert_eq!(mine.rec.state.load(Acquire), 0);
        assert!(w1.upgrade().is_none() && w3.upgrade().is_none());
        // The other list's job stays for the pool.
        assert_eq!(other.rec.state.load(Acquire), FLIGHT);
        assert!(w2.upgrade().is_some());
        run_job(pool.next());
        assert_eq!(other.rec.state.load(Acquire), 0);
    }

    #[test]
    fn a_list_does_not_wait_for_its_own_replay() {
        let list = bare_list();
        let this = std::ptr::from_ref(&*list) as This;
        list.rec.state.store(FLIGHT, Release);
        assert!(!replaying_here(this));
        REPLAYING.set(this as usize);
        // The replayed code asks for the host list: it is not made to wait.
        settle(this);
        drain(this);
        assert!(capture(this).is_none());
        REPLAYING.set(0);
        list.rec.state.store(0, Release);
    }

    #[test]
    fn the_scope_and_phase_of_the_title_are_noted_where_they_change() {
        let mut s = Stream::default();
        let before = crate::cardzones::scope();
        crate::cardzones::set_scope(Some("scene"));
        s.note_places();
        s.note_places();
        crate::cardzones::set_scope(Some("shadows"));
        s.note_places();
        crate::cardzones::set_scope(None);
        s.note_places();
        crate::cardzones::set_scope(before);
        let scopes: Vec<_> = s
            .cmds
            .iter()
            .map(|c| match c {
                Cmd::Scope(scope) => *scope,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(scopes, [Some("scene"), Some("shadows"), None]);
        s.clear();
        assert!(s.cmds.is_empty());
        // A cleared stream starts as a replay does: in no scope.
        s.note_places();
        assert_eq!(s.cmds.len(), usize::from(before.is_some()));
    }

    #[test]
    fn a_replay_leaves_the_threads_scope_as_it_found_it() {
        let before = crate::cardzones::scope();
        crate::cardzones::set_scope(Some("outer"));
        let mut s = Stream::default();
        s.cmds.push(Cmd::Scope(Some("inner")));
        s.cmds.push(Cmd::Phase(Some(3)));
        run(std::ptr::null(), &s);
        assert_eq!(crate::cardzones::scope(), Some("outer"));
        crate::cardzones::set_scope(before);
        assert_eq!(REPLAYING.get(), 0);
    }

    #[test]
    fn a_wait_is_noted_for_the_writes_that_come_after_it() {
        // The wrapper notes the wait at the call, and a write asks at its
        // call: not at the replay of the list that holds the wait.
        let address = 0x7ffe_0000_1230u64;
        assert!(!super::super::waited(address, 8));
        super::super::waited_at(&super::super::ValueWait {
            address,
            comparison: 3,
            reference: 1,
            wide: true,
        });
        assert!(super::super::waited(address, 8));
        assert!(super::super::waited(address + 4, 4));
        assert!(!super::super::waited(address + 8, 8));
    }

    #[test]
    fn commands_can_cross_threads() {
        // (Checked when it compiles, above; here it runs.)
        let mut s = Stream::default();
        s.cmds.push(Cmd::Topology(4));
        let s = std::thread::spawn(move || s).join().unwrap();
        assert!(matches!(s.cmds[0], Cmd::Topology(4)));
    }

    #[test]
    fn arrays_are_copied_by_value_and_start_on_a_word() {
        let mut s = Stream::default();
        let mut viewports = [
            1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0,
        ];
        let a = s.put(&viewports[..]);
        let odd = [7u32, 8, 9];
        let b = s.put(&odd);
        let c = s.put_one(0x1122_3344_5566_7788u64);
        let empty: [u16; 0] = [];
        let d = s.put(&empty);
        // The title reuses its memory after the call.
        viewports.fill(0.0);
        assert_eq!(s.get::<f32>(a, 12)[11], 12.0);
        assert_eq!(s.get::<f32>(a, 12)[0], 1.0);
        assert_eq!(s.get::<u32>(b, 3), &[7, 8, 9]);
        assert_eq!(s.get::<u64>(c, 1), &[0x1122_3344_5566_7788]);
        assert_eq!(d as usize, s.words.len());
        assert!(!s.ptr::<u8>(d).is_null());
        assert_eq!(s.ptr::<u8>(a) as usize % 8, 0);
        assert_eq!(s.ptr::<u8>(b) as usize % 8, 0);
        // Six words, two (three u32 are twelve bytes), one.
        assert_eq!((b - a, c - b), (6, 2));
    }

    #[test]
    fn the_stream_keeps_its_room_over_a_clear_and_gives_back_a_big_one() {
        let mut s = Stream::default();
        for i in 0..100u32 {
            s.cmds.push(Cmd::Topology(i));
            s.put(&[i; 5]);
        }
        let (cmds, words) = (s.cmds.capacity(), s.words.capacity());
        s.clear();
        assert!(s.cmds.is_empty() && s.words.is_empty() && s.records.is_empty());
        assert_eq!((s.cmds.capacity(), s.words.capacity()), (cmds, words));
        for i in 0..KEEP_CMDS as u32 * 4 {
            s.cmds.push(Cmd::Topology(i));
        }
        s.clear();
        assert!(s.cmds.capacity() < KEEP_CMDS * 2);
    }

    /// Title groups: a buffer group of two records, a texture group of one, a
    /// group of a kind the host does not read, and a group without records.
    fn title_groups() -> (Vec<RawGroup>, Vec<[u8; 40]>, Vec<[u8; 64]>) {
        let buffers = vec![[0xB1u8; 40], [0xB2u8; 40]];
        let textures = vec![[0x71u8; 64]];
        let groups = vec![
            RawGroup {
                kind: crate::barriers::GROUP_BUFFER,
                count: 2,
                records: buffers.as_ptr() as u64,
            },
            RawGroup {
                kind: crate::barriers::GROUP_TEXTURE,
                count: 1,
                records: textures.as_ptr() as u64,
            },
            RawGroup {
                kind: 7,
                count: 3,
                records: textures.as_ptr() as u64,
            },
            RawGroup {
                kind: crate::barriers::GROUP_BUFFER,
                count: 4,
                records: 0,
            },
        ];
        (groups, buffers, textures)
    }

    #[test]
    fn barrier_groups_are_copied_with_their_records() {
        let (groups, mut buffers, mut textures) = title_groups();
        let mut s = Stream::default();
        let at = put_groups(&mut s, groups.len() as u32, groups.as_ptr().cast()).unwrap();
        // The title's memory goes away.
        buffers.iter_mut().for_each(|b| b.fill(0));
        textures.iter_mut().for_each(|b| b.fill(0));
        let words = s.get::<u64>(at, 8).to_vec();
        let kind_and_count = |kind: u32, count: u32| u64::from(kind) | u64::from(count) << 32;
        assert_eq!(words[0], kind_and_count(crate::barriers::GROUP_BUFFER, 2));
        assert_eq!(words[2], kind_and_count(crate::barriers::GROUP_TEXTURE, 1));
        assert_eq!(words[4], kind_and_count(7, 3));
        assert_eq!(words[6], kind_and_count(crate::barriers::GROUP_BUFFER, 4));
        // The records stand where the groups say.
        let at_place = |place: u64, n: usize| s.get::<u8>(place as u32 - 1, n);
        assert_eq!(&at_place(words[1], 80)[..40], &[0xB1; 40]);
        assert_eq!(&at_place(words[1], 80)[40..80], &[0xB2; 40]);
        assert_eq!(at_place(words[3], 64), &[0x71; 64]);
        // A kind the host does not read is not followed. No records: none.
        assert_eq!(words[5], UNREAD_RECORDS);
        assert_eq!(words[7], 0);
    }

    /// The replay of one barrier call builds its groups on the stack or as
    /// a vector. The host must get the same groups either way: the drop of
    /// repeats (`SIMONE_BARRIER_DEDUP`) and the twin batch read them.
    #[test]
    fn the_groups_of_a_replayed_call_are_the_same_on_the_stack_and_as_a_vector() {
        use crate::barriers::{GROUP_BUFFER, GROUP_TEXTURE};
        let (four, _buffers, _textures) = title_groups();
        let kind_and_count = |kind: u32, count: u32| u64::from(kind) | u64::from(count) << 32;
        // 4 and 8 groups are built on the stack, 12 are past its limit.
        for times in [1usize, 2, 3] {
            let title: Vec<RawGroup> = (0..times)
                .flat_map(|_| four.iter())
                .map(|g| RawGroup {
                    kind: g.kind,
                    count: g.count,
                    records: g.records,
                })
                .collect();
            let n = title.len() as u32;
            assert_eq!(n as usize <= GROUPS_ON_STACK, times < 3);
            let mut s = Stream::default();
            // (A call before it: the groups do not start at the first word.)
            put_groups(&mut s, 1, title.as_ptr().cast()).unwrap();
            let at = put_groups(&mut s, n, title.as_ptr().cast()).unwrap();
            assert_ne!(at, 0);
            let as_vector = noted_groups(&s, n, at);
            let given = with_noted_groups(&s, n, at, |groups| groups.to_vec());
            assert_eq!(given, as_vector, "{n} groups");
            assert_eq!(given.len(), n as usize);
            // Each group is the title's: its kind and count, and its
            // records in the arena.
            for (i, group) in given.iter().enumerate() {
                // SAFETY: the records that the call noted in the arena.
                let records = |bytes: usize| unsafe {
                    std::slice::from_raw_parts(group[1] as usize as *const u8, bytes)
                };
                match i % 4 {
                    0 => {
                        assert_eq!(group[0], kind_and_count(GROUP_BUFFER, 2));
                        assert_eq!(&records(80)[..40], &[0xB1; 40]);
                        assert_eq!(&records(80)[40..], &[0xB2; 40]);
                    }
                    1 => {
                        assert_eq!(group[0], kind_and_count(GROUP_TEXTURE, 1));
                        assert_eq!(records(64), &[0x71; 64]);
                    }
                    // A kind the host does not read: a place that is not null.
                    2 => assert_eq!(*group, [kind_and_count(7, 3), 8]),
                    // No records.
                    _ => assert_eq!(*group, [kind_and_count(GROUP_BUFFER, 4), 0]),
                }
            }
        }
    }

    #[test]
    fn barrier_groups_the_host_does_not_read_are_not_copied() {
        let mut s = Stream::default();
        assert_eq!(put_groups(&mut s, 3, std::ptr::null()), None);
        let one = [RawGroup {
            kind: 1,
            count: 1,
            records: 0,
        }];
        assert_eq!(
            put_groups(
                &mut s,
                crate::barriers::MOST_GROUPS + 1,
                one.as_ptr().cast()
            ),
            None
        );
        // A count of records past the host's limit is read as no records.
        let over = [RawGroup {
            kind: 1,
            count: crate::barriers::MOST_RECORDS + 1,
            records: 8,
        }];
        let at = put_groups(&mut s, 1, over.as_ptr().cast()).unwrap();
        assert_eq!(s.get::<u64>(at, 2)[1], 0);
    }

    /// A fill noted, a bind that takes it at its call, and the replay that
    /// puts it back for the bind and leaves the thread's own note as it was.
    #[test]
    fn the_note_of_a_fill_goes_with_its_bind() {
        use crate::tablefill;
        // A layout the fill's check reads: zero words.
        let layout = [0u64; 16];
        let layout_at = layout.as_ptr() as u64;
        let table = 0x7000_0000u64;
        tablefill::filled(table, layout_at);
        // The call of a bind of another table takes nothing.
        assert_eq!(tablefill::noted(table + 32), None);
        // The call of the bind of the filled table takes the note.
        let taken = tablefill::noted(table);
        assert_eq!(taken, Some(layout_at));
        assert_eq!(tablefill::note(), (0, 0));
        // The thread fills another table before the close.
        tablefill::filled(table + 64, layout_at);
        let mine = tablefill::note();
        // The replay puts the first note back for the bind, which takes it.
        tablefill::put_note((table, taken.unwrap_or(0)));
        assert_eq!(tablefill::noted(table), Some(layout_at));
        // A bind that had no note finds none, whatever the thread filled since.
        tablefill::put_note((0, 0));
        assert_eq!(tablefill::noted(table + 64), None);
        // After the replay the thread's own note is back.
        tablefill::put_note(mine);
        assert_eq!(tablefill::noted(table + 64), Some(layout_at));
    }

    static COUNTED: Table<24> = {
        let mut f = object::missing_table::<{ object::LIST }, 24>();
        f[1] = object::add_ref as *const ();
        f[2] = object::release as *const ();
        Table(f)
    };

    #[test]
    fn a_pinned_object_is_held_until_the_stream_is_cleared() {
        let object = Object::new(&COUNTED);
        let this: This = &object;
        let mut s = Stream::default();
        s.pin(this);
        s.pin(std::ptr::null());
        s.pin(this);
        assert_eq!(s.pins.len(), 2);
        // Two references are held: the next adds the third.
        assert_eq!(object::add_ref(this), 3);
        object::release(this);
        s.clear();
        assert!(s.pins.is_empty());
        assert_eq!(object::add_ref(this), 1);
        object::release(this);
        // A stream that is dropped with its pins lets them go.
        s.pin(this);
        drop(s);
        assert_eq!(object::add_ref(this), 1);
    }

    /// Every command is made on no list: each call leaves its function with
    /// nothing to do, so this checks only that each arm names a function, with
    /// arguments it can read from the arena, and runs.
    #[test]
    fn every_command_replays_on_no_list() {
        let mut s = Stream::default();
        let viewports = s.put(&[0.0f32; 6]);
        let words = s.put(&[1u64, 2, 3]);
        s.records.extend([None; 3]);
        let locations = s.put(&[0u8; 96]);
        let groups = {
            let (groups, _b, _t) = title_groups();
            put_groups(&mut s, groups.len() as u32, groups.as_ptr().cast())
        };
        let indirect = s.put(&[0u64, 0x1000, NONE, 0, 0]);
        // A hook whose work was made already: the slot is empty.
        s.hooks.push(Mutex::new(None));
        let cmds = [
            Cmd::Draw {
                vertices: 3,
                instances: 1,
                first: 0,
                first_instance: 0,
            },
            Cmd::DrawIndexed {
                indices: 3,
                instances: 1,
                first: 0,
                base: 0,
                first_instance: 0,
            },
            Cmd::Dispatch {
                x: 1,
                y: 1,
                z: 1,
                threads: false,
            },
            Cmd::DispatchMesh { x: 1 },
            Cmd::Indirect {
                kind: 0,
                stride: 16,
                max: 1,
                counted: false,
                at: indirect,
            },
            Cmd::Topology(4),
            Cmd::Viewports {
                n: 1,
                at: viewports,
            },
            Cmd::Scissors {
                n: 1,
                at: viewports,
            },
            Cmd::BlendFactor {
                at: Some(viewports),
            },
            Cmd::BlendFactor { at: None },
            Cmd::StencilRef(1),
            Cmd::DepthBounds { min: 0.0, max: 1.0 },
            Cmd::QuadMask(u64::MAX),
            Cmd::Heaps { n: 0, at: words },
            Cmd::Pipeline(0),
            Cmd::Table {
                compute: false,
                slot: 1,
                handle: 0x1000,
                layout: 0,
            },
            Cmd::Table {
                compute: true,
                slot: 1,
                handle: 0x1000,
                layout: 0x2000,
            },
            Cmd::Constants {
                compute: true,
                slot: 0,
                offset: 0,
                n: 2,
                at: words,
            },
            Cmd::Constants {
                compute: false,
                slot: 0,
                offset: 1,
                n: 1,
                at: words,
            },
            Cmd::View {
                compute: false,
                slot: 2,
                address: 0x1000,
                size: 64,
            },
            Cmd::IndexBuffer { at: Some(words) },
            Cmd::IndexBuffer { at: None },
            Cmd::VertexBuffers {
                start: 0,
                n: 0,
                at: words,
            },
            Cmd::ClearVertexBuffers { start: 0, n: 1 },
            Cmd::Targets {
                n: 2,
                at: words,
                depth: 0,
                records: 0,
            },
            Cmd::UploadBlock {
                at: 0x1000,
                len: 16,
            },
            Cmd::Barrier { n: 0, at: words },
            Cmd::BarrierGroups { n: 4, at: groups },
            Cmd::BarrierGroups { n: 4, at: None },
            Cmd::CopyBuffer {
                dst: 0,
                dst_offset: 0,
                src: 0,
                src_offset: 0,
                len: 4,
            },
            Cmd::CopyResource { dst: 0, src: 0 },
            Cmd::CopyTexture {
                x: 0,
                y: 0,
                z: 0,
                at: locations,
                source_box: Some(viewports),
            },
            Cmd::CopyTexture {
                x: 0,
                y: 0,
                z: 0,
                at: locations,
                source_box: None,
            },
            Cmd::Resolve {
                dst: 0,
                dst_sub: 0,
                src: 0,
                src_sub: 0,
                format: 0,
            },
            Cmd::ClearRtv {
                records: 0,
                color: viewports,
                count: 1,
                rects: Some(viewports),
            },
            Cmd::ClearDsv {
                records: 1,
                flags: 3,
                depth: 1.0,
                stencil: 0,
                count: 0,
                rects: None,
            },
            Cmd::CopyMemory {
                dst: 0x1000,
                src: 0x2000,
                len: 4,
                flags: 0,
            },
            Cmd::BeginQuery {
                heap: 0,
                kind: 0,
                index: 0,
            },
            Cmd::EndQuery {
                heap: 0,
                kind: 0,
                index: 0,
            },
            Cmd::ResolveQueries {
                heap: 0,
                kind: 0,
                first: 0,
                count: 1,
                buffer: 0,
                offset: 0,
            },
            Cmd::Write32 {
                address: 0,
                value: 1,
                waited: false,
            },
            Cmd::Write64 {
                address: 0,
                value: 1,
                flags: 1,
                waited: false,
            },
            Cmd::Wait {
                address: 0,
                comparison: 3,
                reference: 1,
                wide: true,
            },
            Cmd::SyncCache {
                flags: 0,
                control: 0,
            },
            Cmd::SyncWait {
                flags: 0,
                control: 0,
            },
            Cmd::Scope(None),
            Cmd::Phase(None),
            Cmd::Hook(0),
        ];
        s.cmds.extend(cmds);
        run(std::ptr::null(), &s);
    }

    #[test]
    fn the_switch_of_the_hooks_names_off_and_on() {
        assert_eq!(parse_hooks(None), (false, true));
        assert_eq!(parse_hooks(Some("")), (false, true));
        assert_eq!(parse_hooks(Some("off")), (false, true));
        assert_eq!(parse_hooks(Some(" 0 ")), (false, true));
        assert_eq!(parse_hooks(Some("1")), (true, true));
        assert_eq!(parse_hooks(Some(" On ")), (true, true));
        assert_eq!(parse_hooks(Some("yes")), (false, false));
    }

    /// A hook's work that notes in `seen` the scope the replay is in when it runs, and tells
    /// `dropped` when it is let go.
    fn work_noting(
        seen: &Arc<Mutex<Vec<Option<&'static str>>>>,
        dropped: &Arc<AtomicU32>,
    ) -> Mutex<Option<HookWork>> {
        struct Guard(Arc<AtomicU32>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.fetch_add(1, Relaxed);
            }
        }
        let (seen, guard) = (seen.clone(), Guard(dropped.clone()));
        Mutex::new(Some(Box::new(move |_| {
            let _held = &guard;
            seen.lock().unwrap().push(crate::cardzones::scope());
        })))
    }

    #[test]
    fn a_hook_is_made_once_at_its_place_in_the_stream() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let dropped = Arc::new(AtomicU32::new(0));
        let mut s = Stream::default();
        s.hooks.push(work_noting(&seen, &dropped));
        s.hooks.push(work_noting(&seen, &dropped));
        // The hooks stand between commands that change what the replay is in.
        s.cmds.extend([
            Cmd::Scope(Some("before")),
            Cmd::Hook(0),
            Cmd::Scope(Some("between")),
            Cmd::Topology(4),
            Cmd::Hook(1),
            Cmd::Scope(None),
        ]);
        run(std::ptr::null(), &s);
        assert_eq!(*seen.lock().unwrap(), [Some("before"), Some("between")]);
        // Each work is let go when it has been made.
        assert_eq!(dropped.load(Relaxed), 2);
        // A second replay of the same stream makes nothing again.
        run(std::ptr::null(), &s);
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_cleared_stream_lets_go_of_the_hooks_it_never_made() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let dropped = Arc::new(AtomicU32::new(0));
        let mut s = Stream::default();
        s.hooks.push(work_noting(&seen, &dropped));
        s.cmds.push(Cmd::Hook(0));
        s.clear();
        assert!(s.hooks.is_empty() && s.cmds.is_empty());
        assert_eq!(dropped.load(Relaxed), 1);
        assert!(seen.lock().unwrap().is_empty());
    }

    #[test]
    fn a_hook_of_a_list_that_notes_no_calls_is_left_to_the_caller() {
        // The switch is off here, and a null list notes nothing: `record` is not called.
        let mut called = false;
        let made = in_part(std::ptr::null(), |_| called = true);
        assert!(made.is_none() && !called);
        let list = bare_list();
        let this = std::ptr::from_ref(&*list) as This;
        assert!(in_part(this, |_| called = true).is_none() && !called);
        // The callers fall back to the list's own host list, which a null list has not.
        crate::list::with_state_part(std::ptr::null(), |_, _| called = true);
        assert!(!called);
        assert!(crate::list::with_recording_part(std::ptr::null(), |_, _| called = true).is_none());
        assert!(!called);
        assert!(list.rec.noted().stream.cmds.is_empty());
    }
}
