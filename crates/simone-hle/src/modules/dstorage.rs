//! The console's DirectStorage (`XCRDAPI.dll`): a factory that opens files
//! and creates request queues and status arrays the title polls. Its
//! interfaces have grown since 2020 (new interface ids, new slots); the
//! slots here are the ones the title calls, read from its call
//! sites. Slots nobody has needed yet log their offset.
//!
//! Submitted requests of every queue run on one pool of workers, as the
//! console's hardware runs them: in parallel, started in queue order,
//! queues served by weighted round robin over their priorities (about 10x
//! per level, counted in bytes), with at most the staging buffer's worth of
//! compressed source in flight. Among the queues of one priority, the one
//! nearest its next status entry goes first, and helpers join the workers
//! while requests are late ([`catchup`]). While the title runs its world
//! the workers run only a few requests at a time ([`world`]). Each request reads its source (a file or
//! memory), inflates zlib data and/or unpacks BCPack data, and writes the
//! destination, an address (a request whose destination is physical pages
//! fails, [`execute`]). Completion is what stays
//! in order: a status entry is written once every request enqueued before
//! it on its queue has finished, with the first failure (in queue order)
//! since the previous status entry, or success.
//!
//! A BCPack request from a file is served from the decoded-result store
//! when it holds the same request's bytes, and its decoded bytes are kept
//! there when not ([`store`]); every other request is decoded.
//! Diagnostics builds count the requests and their time ([`stats`]); every
//! build says their sums in one line a minute ([`minute`]).
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::os::windows::fs::FileExt;
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

use simone_formats::bcpack::{self, Tables};
use simone_gpu::mips::Destination;

mod catchup;
mod destinations;
mod inflate;
mod minute;
mod stats;
mod store;
mod world;

use stats::{Phase, Served, Stamp};

use super::xasync::{E_INVALIDARG, E_NOTIMPL, E_PENDING};
use super::xgameruntime::{Guid, HRESULT, Methods, Object, S_OK, add_ref, missing, put};
use crate::{HleModule, hle_export};

/// The factory interface the title asks for.
const FACTORY: Guid = Guid::new(
    0x6295_9d11,
    0xd45f,
    0x4884,
    [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae],
);
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_HANDLE_EOF)`: the source ends early.
const END_OF_FILE: HRESULT = 0x8007_0026_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_INVALID_DATA)`: a bad compressed stream.
const INVALID_DATA: HRESULT = 0x8007_000D_u32 as i32;

type Out = *mut *mut c_void;

static FACTORY_OBJECT: Object = Object::new("dstorage factory", &FACTORY_VTABLE);

pub extern "system" fn DStorageGetFactory(iid: *const Guid, out: Out) -> HRESULT {
    // SAFETY: the title passes a GUID (null tolerated).
    match unsafe { iid.as_ref() } {
        Some(&iid) if iid == FACTORY => {
            put(out, std::ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast())
        }
        iid => {
            tracing::warn!(iid = ?iid.map(Guid::to_string), "DStorageGetFactory: unknown interface");
            E_NOINTERFACE
        }
    }
}

/// One of our objects with state: the runtime's object header (method
/// table first), a reference count, then `T`.
#[repr(C)]
struct Instance<T> {
    base: Object,
    refs: AtomicU32,
    state: T,
}

impl<T> Instance<T> {
    fn create(base: Object, state: T) -> *mut c_void {
        Box::into_raw(Box::new(Instance {
            base,
            refs: AtomicU32::new(1),
            state,
        }))
        .cast()
    }
}

extern "system" fn add_ref_instance<T>(this: *const Instance<T>) -> u32 {
    // SAFETY: an instance we created and the title still holds.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn release<T>(this: *mut Instance<T>) -> u32 {
    // SAFETY: as above.
    let left = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference; created by `Instance::create`.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

fn iid_text(iid: *const Guid) -> String {
    // SAFETY: the title passes a GUID (null tolerated).
    unsafe { iid.as_ref() }.map_or_else(|| "null".into(), Guid::to_string)
}

/// `HRESULT_FROM_WIN32` of a host error.
fn from_win32(error: &std::io::Error) -> HRESULT {
    error
        .raw_os_error()
        .map_or(E_INVALIDARG, |e| (0x8007_0000 | (e as u32 & 0xffff)) as i32)
}

// The factory.

type Factory = *const Object;

/// Opens `path` for reading; the file object owns the handle.
extern "system" fn open_file(_: Factory, path: *const u16, iid: *const Guid, out: Out) -> HRESULT {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const OPEN_EXISTING: u32 = 3;
    if path.is_null() {
        return E_INVALIDARG;
    }
    // Goes through `files`, so paths on our virtual drives work too.
    let handle = super::files::CreateFileW(
        path,
        GENERIC_READ,
        FILE_SHARE_READ,
        std::ptr::null(),
        OPEN_EXISTING,
        0,
        std::ptr::null_mut(),
    );
    // SAFETY: the title passes a NUL-terminated path.
    let name = unsafe {
        let len = (0..).take_while(|&i| *path.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(path, len))
    };
    if handle as isize == -1 {
        let error = std::io::Error::last_os_error();
        tracing::warn!(path = name, %error, "dstorage: opening a file failed");
        return from_win32(&error);
    }
    tracing::debug!(path = name, iid = iid_text(iid), "dstorage: file opened");
    // SAFETY: a handle we just opened and nobody else owns.
    let file = unsafe { std::fs::File::from_raw_handle(handle) };
    let id = store::FileId::of(&name, &file);
    let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), File { file, id });
    put(out, file)
}

/// `(capacity, name, iid, out)`.
extern "system" fn create_status_array(
    _: Factory,
    capacity: u32,
    name: *const c_char,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    tracing::debug!(
        capacity,
        name = text(name),
        iid = iid_text(iid),
        "dstorage: status array"
    );
    let entries = (0..capacity).map(|_| AtomicI32::new(S_OK)).collect();
    let array = Instance::create(
        Object::new("dstorage status array", &STATUS_VTABLE),
        StatusArray { entries },
    );
    put(out, array)
}

/// The queue's description: as in 2020 (source type, capacity, priority,
/// name), plus a field the title sets to 1.
#[repr(C)]
struct QueueDesc {
    source_type: u64,
    capacity: u16,
    priority: i8,
    name: *const c_char,
    unknown: u64,
}

extern "system" fn create_queue(
    _: Factory,
    desc: *const QueueDesc,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    // SAFETY: the title passes its description (null tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let name = text(desc.name);
    tracing::debug!(
        source = desc.source_type,
        capacity = desc.capacity,
        priority = desc.priority,
        name,
        unknown = desc.unknown,
        iid = iid_text(iid),
        "dstorage: queue"
    );
    let Some(scheduler) = scheduler() else {
        return E_OUTOFMEMORY;
    };
    let mut lanes = scheduler.lock();
    let id = lanes.next_id;
    lanes.next_id += 1;
    let lane = Lane::new(desc.priority, desc.capacity);
    lanes.lanes.insert(id, lane);
    drop(lanes);
    put(
        out,
        Instance::create(Object::new("dstorage queue", &QUEUE_VTABLE), Queue { id }),
    )
}

fn staging_override() -> Option<u64> {
    static BYTES: OnceLock<Option<u64>> = OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("SIMONE_DSTORAGE_STAGING_MB")
            .or_else(|_| std::env::var("DARNER_DSTORAGE_STAGING_MB"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|mb| mb.clamp(16, 512) << 20)
    })
}

/// The title asks for 32 MiB and stops if this fails.
extern "system" fn set_staging_buffer_size(_: Factory, size: u32) -> HRESULT {
    let effective = staging_override().unwrap_or_else(|| u64::from(size));
    tracing::debug!(requested = size, effective, "dstorage: staging buffer size");
    if let Some(scheduler) = scheduler() {
        scheduler.lock().staging = effective;
    }
    S_OK
}

fn text(name: *const c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated name from the title.
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

static FACTORY_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),            // 0x18 (2020: queue creation)
    open_file as *const (),               // 0x20
    create_status_array as *const (),     // 0x28
    missing::<6> as *const (),            // 0x30 (2020: CPU affinity)
    missing::<7> as *const (),            // 0x38 (2020: debug flags)
    set_staging_buffer_size as *const (), // 0x40
    missing::<9> as *const (),
    create_queue as *const (), // 0x50
    missing::<11> as *const (),
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

// Files.

struct File {
    file: std::fs::File,
    /// What the decoded-result store knows it by (`None`: its size and
    /// time could not be read; nothing of it is stored).
    id: Option<store::FileId>,
}

static FILE_VTABLE: Methods<8> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<File> as *const (),
    release::<File> as *const (),
    missing::<3> as *const (),
    missing::<4> as *const (),
    missing::<5> as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
]);

// Status arrays.

struct StatusArray {
    entries: Box<[AtomicI32]>,
}

type Array = *mut Instance<StatusArray>;

/// The result of the requests before entry `index`: pending, the first
/// failure, or success.
extern "system" fn status_result(this: Array, index: u32) -> HRESULT {
    // SAFETY: an array we created and the title still holds.
    let entries = &unsafe { &*this }.state.entries;
    let result = entries
        .get(index as usize)
        .map_or(E_INVALIDARG, |e| e.load(Ordering::Acquire));
    // The title waits: where a request is late and every worker may be
    // busy, a helper is called here.
    if result == E_PENDING
        && catchup::call_for_help()
        && let Some(scheduler) = scheduler()
    {
        scheduler.help.notify_one();
    }
    result
}

/// The title polls this (entry 0, a `Sleep(1)` loop) and never
/// reads the result itself.
extern "system" fn is_complete(this: Array, index: u32) -> bool {
    status_result(this, index) != E_PENDING
}

static STATUS_VTABLE: Methods<5> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<StatusArray> as *const (),
    release::<StatusArray> as *const (),
    is_complete as *const (),   // 0x18
    status_result as *const (), // 0x20
]);

// Queues.

/// A queue object: its lane in the scheduler.
struct Queue {
    id: u64,
}

impl Drop for Queue {
    fn drop(&mut self) {
        close_lane(self.id);
    }
}

type QueueRef = *const Instance<Queue>;

/// Every queue's requests, run by a pool of workers.
struct Scheduler {
    lanes: Mutex<Lanes>,
    /// Requests to start, or staging space freed.
    work: Condvar,
    /// A request finished (for full queues and `close`).
    finished: Condvar,
    /// Requests pile up or are late: the helpers take some
    /// ([`catchup::needs_help`]).
    help: Condvar,
    /// The workers that started (not the helpers).
    workers: AtomicUsize,
}

/// Priority weights per class (low, normal, high and real-time), as the
/// console's: about 10x per level, counted against request sizes.
const COST: [u64; 3] = [100, 10, 1];
/// The console's default staging buffer.
const STAGING: u64 = 32 << 20;

struct Lanes {
    lanes: HashMap<u64, Lane>,
    destinations: destinations::Destinations,
    next_id: u64,
    /// Submission order over all queues.
    next_seq: u64,
    /// Bytes of staging held by running requests, and the limit.
    staged: u64,
    staging: u64,
    /// A start waited for staging space since the last finish.
    starved: bool,
    /// Weighted round robin: each class's virtual time (bytes × cost), and
    /// the time of the last start; within a class, the lane clock of the
    /// last start.
    clock: [u64; 3],
    now: u64,
    lane_now: [u64; 3],
    /// Submitted reads no worker has taken, over every lane.
    waiting: usize,
    /// The least bytes to a status entry go first
    /// (`SIMONE_DSTORAGE_ORDER=urgent`, [`catchup`]), and the reads started
    /// in each class: each class's every [`catchup::OLDEST_EVERY`]th takes
    /// its oldest read.
    urgent: bool,
    turns: [u64; 3],
    /// Requests running now, by the workers and by the helpers (for the
    /// world limit, [`world`]).
    busy: [usize; 2],
}

impl Lanes {
    fn new(staging: u64, urgent: bool) -> Lanes {
        Lanes {
            lanes: HashMap::new(),
            destinations: Default::default(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging,
            starved: false,
            clock: [0; 3],
            now: 0,
            lane_now: [0; 3],
            waiting: 0,
            urgent,
            turns: [0; 3],
            busy: [0; 2],
        }
    }
}

/// A queue's requests in the scheduler.
struct Lane {
    class: usize,
    capacity: usize,
    /// Bytes started, for round robin among the lanes of a class.
    clock: u64,
    /// Enqueued, not yet submitted.
    unsubmitted: Vec<Command>,
    /// Submitted, by sequence number: reads not started (with when they
    /// were submitted, and their destination: [`Command::Read`]), status
    /// entries not written, reads running, and failures not yet reported.
    reads: VecDeque<(u64, Request, Stamp, Option<Destination>)>,
    statuses: VecDeque<(u64, Status)>,
    /// Bytes of the reads not started before each status entry that has
    /// any, by its sequence number; and of those after the last one.
    batches: VecDeque<(u64, u64)>,
    loose: u64,
    /// Reads running, each with its destination range if it names an
    /// address ([`Request::address_destination`]).
    running: BTreeMap<u64, Option<(usize, usize)>>,
    failures: BTreeMap<u64, HRESULT>,
    closed: bool,
}

// SAFETY: requests point into title memory and our own objects, which stay
// valid until the title has seen them complete; status arrays count their
// references atomically.
unsafe impl Send for Lane {}

/// A read a worker runs.
struct Job {
    lane: u64,
    seq: u64,
    request: Request,
    /// Its destination ([`Command::Read`]), taken when it has run.
    into: Option<Destination>,
    staging: u64,
    queued: Stamp,
}

// SAFETY: as for `Lane`.
unsafe impl Send for Job {}

/// The most workers by the installed memory (in GiB, rounded down: a 32 GB
/// PC says 31): the workers share it with the pipeline compiles and each
/// holds its request's buffers. 8 where the host does not tell.
fn memory_cap(ram_gib: Option<u64>) -> usize {
    match ram_gib {
        Some(gb) if gb <= 16 => 4,
        Some(gb) if gb <= 24 => 6,
        Some(gb) if gb <= 32 => 12,
        Some(gb) if gb <= 64 => 16,
        Some(_) => 24,
        None => 8,
    }
}

/// The most usable processors of a small processor: a six-core with two
/// hardware threads a core.
const SMALL_PROCESSORS: usize = 12;

/// The workers of a small processor at most. A worker for each processor
/// took turns with the title's threads there for little more read speed.
const SMALL_WORKERS: usize = 4;

/// A small processor with [`ROOMY_RAM_GIB`] or more keeps this many (or
/// [`memory_cap`]'s, where less): the small cap is there to leave the
/// title's threads the processor, not to hold back reads on a PC with the
/// memory for more of them at a time.
const ROOMY_SMALL_WORKERS: usize = 6;

/// A 24 GB PC, which the host reports as 23 (rounded down).
const ROOMY_RAM_GIB: u64 = 23;

/// The workers started when `SIMONE_DSTORAGE_WORKERS` does not say, for
/// `parallelism` processors the process may run on: one for each, up to
/// [`memory_cap`], and to [`SMALL_WORKERS`] on a small processor, but there
/// never under [`ROOMY_SMALL_WORKERS`] (or [`memory_cap`]'s, where less)
/// with [`ROOMY_RAM_GIB`] or more.
fn dstorage_workers_for(ram_gib: Option<u64>, parallelism: usize) -> usize {
    let cap = memory_cap(ram_gib);
    let workers = parallelism.max(1).min(cap);
    if parallelism > SMALL_PROCESSORS {
        return workers;
    }
    let small = if ram_gib.is_some_and(|gb| gb >= ROOMY_RAM_GIB) {
        SMALL_WORKERS.max(cap.min(ROOMY_SMALL_WORKERS))
    } else {
        SMALL_WORKERS
    };
    workers.min(small)
}

/// What `SIMONE_DSTORAGE_WORKERS` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkersAsked {
    /// Unset, empty or not understood: [`dstorage_workers_for`].
    Default,
    /// `all`: one for each usable processor, the count before the default
    /// followed the processor and the memory.
    All,
    /// A count, 1 to 64.
    Count(usize),
}

fn workers_asked(value: Option<&str>) -> WorkersAsked {
    match value.map(str::trim) {
        None | Some("") => WorkersAsked::Default,
        Some(v) if v.eq_ignore_ascii_case("all") => WorkersAsked::All,
        Some(v) => v.parse::<usize>().map_or(WorkersAsked::Default, |n| WorkersAsked::Count(n.clamp(1, 64))),
    }
}

/// The workers to start: as asked, else by the processors and the memory.
fn workers_to_start(asked: WorkersAsked, ram_gib: Option<u64>, parallelism: usize) -> usize {
    match asked {
        WorkersAsked::Count(n) => n,
        WorkersAsked::All => parallelism.clamp(1, 64),
        WorkersAsked::Default => dstorage_workers_for(ram_gib, parallelism),
    }
}

/// The scheduler, with its workers started on first use; `None` if not
/// even one worker could start.
fn scheduler() -> Option<&'static Scheduler> {
    static SCHEDULER: OnceLock<Option<Scheduler>> = OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let scheduler = SCHEDULER
        .get_or_init(|| {
            Some(Scheduler {
                lanes: Mutex::new(Lanes::new(staging_override().unwrap_or(STAGING), catchup::policy().urgent)),
                work: Condvar::new(),
                finished: Condvar::new(),
                help: Condvar::new(),
                workers: AtomicUsize::new(0),
            })
        })
        .as_ref()?;
    STARTED.call_once(|| {
        let processors = simone_core::cpu::usable_processors();
        let ram_gib = super::resident::physical_memory().map(|bytes| bytes >> 30);
        let value = std::env::var("SIMONE_DSTORAGE_WORKERS").or_else(|_| std::env::var("DARNER_DSTORAGE_WORKERS")).ok();
        let asked = workers_asked(value.as_deref());
        let workers = workers_to_start(asked, ram_gib, processors);
        let started = (0..workers)
            .filter(|i| {
                std::thread::Builder::new()
                    .name(format!("dstorage {i}"))
                    .spawn(|| work(scheduler, false))
                    .is_ok()
            })
            .count();
        scheduler.workers.store(started, Ordering::Release);
        world::start(processors, started);
        let helpers = (0..catchup::policy().helpers)
            .filter(|i| {
                std::thread::Builder::new()
                    .name(format!("dstorage helper {i}"))
                    .spawn(|| work(scheduler, true))
                    .is_ok()
            })
            .count();
        tracing::info!(
            workers = started,
            helpers,
            processors,
            ram_gib,
            asked = ?asked,
            "dstorage: workers (SIMONE_DSTORAGE_WORKERS: a count, or `all` for one for each usable processor)"
        );
        #[cfg(feature = "diagnostics")]
        simone_gpu::on_report(stats::report);
    });
    Some(scheduler)
}

impl Scheduler {
    fn lock(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wakes the helpers where they are needed: one, or all (`every`).
    fn call_help(&self, lanes: &Lanes, every: bool) {
        if catchup::policy().helpers == 0 || !self.needs_help(lanes) {
            return;
        }
        if every { self.help.notify_all() } else { self.help.notify_one() }
    }

    fn needs_help(&self, lanes: &Lanes) -> bool {
        let age = lanes.oldest_waiting().map(|s| s.elapsed());
        catchup::needs_help(lanes.waiting, age, self.workers.load(Ordering::Relaxed), world::limited())
    }

    /// Whether a worker that would take a request waits for the world limit.
    fn held(&self, lanes: &Lanes) -> bool {
        lanes.waiting > 0 && world::held(lanes.busy[0])
    }

    /// Under a world limit, wakes one more worker while requests wait and
    /// the limit lets one start: a worker the limit held sleeps until the
    /// next Submit otherwise, also when a pause has lifted the limit.
    fn call_worker(&self, lanes: &Lanes) {
        if world::jobs() != 0 && lanes.waiting > 0 && !world::held(lanes.busy[0]) {
            self.work.notify_one();
        }
    }
}

/// Keeps BCPack requests' decoded bytes in `dir` (a folder of the cache)
/// across runs ([`store`]).
pub fn use_cache(dir: std::path::PathBuf) {
    store::open(dir);
}

/// Requests waiting for a worker and running, over every queue.
#[cfg(feature = "diagnostics")]
fn depth_now() -> (usize, usize) {
    let Some(scheduler) = scheduler() else {
        return (0, 0);
    };
    let lanes = scheduler.lock();
    lanes
        .lanes
        .values()
        .fold((0, 0), |(w, r), l| (w + l.reads.len(), r + l.running.len()))
}

/// A worker: runs the next read of the most deserving queue. A `helper`
/// ([`catchup`]) only while the others need it.
fn work(scheduler: &'static Scheduler, helper: bool) {
    simone_gpu::threadgroups::enter(simone_gpu::threadgroups::Group::Storage);
    let mut lanes = scheduler.lock();
    loop {
        let job = if helper {
            if scheduler.needs_help(&lanes) { lanes.start() } else { None }
        } else if scheduler.held(&lanes) {
            minute::held_by_limit();
            None
        } else {
            lanes.start()
        };
        let Some(mut job) = job else {
            let signal = if helper { &scheduler.help } else { &scheduler.work };
            lanes = signal.wait(lanes).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        lanes.busy[usize::from(helper)] += 1;
        scheduler.call_help(&lanes, false);
        scheduler.call_worker(&lanes);
        let running = lanes.busy[0] + lanes.busy[1];
        drop(lanes);
        stats::started(job.queued);
        minute::started(job.queued.elapsed(), helper, running);
        let began = std::time::Instant::now();
        let result = execute(&job.request, job.into.as_ref());
        // A read into a mip handle's transient buffer: its bytes are in
        // (or failed), and the buffer it completes is detiled and its copy
        // queued here, before the status entry after it is written
        // (`Lanes::finish`): a view the title writes after the status never
        // names a level whose copy is not queued. Its hold on the buffer's
        // memory goes with it.
        if let Some(into) = job.into.take() {
            simone_gpu::mips::landed(into, result.is_ok());
        }
        let served = *result.as_ref().unwrap_or(&Served::Failed);
        stats::finished(&job.request, served);
        let memory_source = job.request.options & MEMORY_SOURCE != 0;
        minute::finished(served, job.request.destination_size, memory_source, began.elapsed());
        minute::tick();
        lanes = scheduler.lock();
        lanes.busy[usize::from(helper)] -= 1;
        lanes.finish(&job, result.map(drop));
        if std::mem::take(&mut lanes.starved) {
            scheduler.work.notify_all();
        }
        scheduler.finished.notify_all();
    }
}

impl Lanes {
    /// When the oldest read no worker has taken was submitted: the first of
    /// some lane, as a lane's are in the order of their Submits.
    fn oldest_waiting(&self) -> Option<Stamp> {
        self.lanes.values().filter_map(|l| l.reads.front()).map(|r| r.2).min_by_key(|s| s.at())
    }

    /// The reads waiting have changed: said to the call for help at the
    /// title's polls ([`catchup::call_for_help`]).
    fn waiting_changed(&self) {
        if catchup::policy().helpers != 0 {
            catchup::waits(self.oldest_waiting().map(Stamp::at));
        }
    }

    /// Starts the next read of the class with the least virtual time, if
    /// the staging buffer has room for it (or nothing else holds any): from
    /// its lane that has started the fewest bytes, or in the urgent order
    /// ([`catchup`]) from its lane nearest its next status entry, and each
    /// [`catchup::OLDEST_EVERY`]th start of the class its oldest read.
    fn start(&mut self) -> Option<Job> {
        let busy = || self.lanes.iter().filter(|(_, l)| !l.reads.is_empty());
        let (_, class) = busy().map(|(_, l)| (self.clock[l.class], l.class)).min()?;
        let urgent = self.urgent;
        let oldest = self.turns[class] % catchup::OLDEST_EVERY == catchup::OLDEST_EVERY - 1;
        let order = |l: &Lane| match (urgent, oldest) {
            (false, _) => l.clock,
            (true, false) => l.bytes_to_status(),
            (true, true) => 0,
        };
        let (_, _, id) = busy()
            .filter(|(_, l)| l.class == class)
            .filter_map(|(&id, l)| Some((order(l), l.reads.front()?.0, id)))
            .min()?;
        let lane = self.lanes.get_mut(&id)?;
        let staging = staging_bytes(&lane.reads.front()?.1);
        if self.staged > 0 && self.staged + staging > self.staging {
            self.starved = true;
            stats::refused();
            minute::refused();
            return None;
        }
        let (seq, request, queued, into) = lane.reads.pop_front()?;
        lane.running.insert(seq, request.address_destination());
        self.staged += staging;
        let size = cost_bytes(&request);
        lane.batch_started(size);
        self.now = self.clock[class];
        self.clock[class] += size * COST[class];
        self.lane_now[class] = lane.clock;
        lane.clock += size;
        self.waiting -= 1;
        self.turns[class] += 1;
        self.waiting_changed();
        Some(Job {
            lane: id,
            seq,
            request,
            into,
            staging,
            queued,
        })
    }

    fn finish(&mut self, job: &Job, result: Result<(), HRESULT>) {
        self.staged -= job.staging;
        if let Some(lane) = self.lanes.get_mut(&job.lane) {
            if let Some(dest) = lane.running.remove(&job.seq) { self.destinations.remove(dest); }
            if let Err(hr) = result {
                lane.failures.insert(job.seq, hr);
            }
            lane.flush();
        }
    }

    /// Moves a queue's enqueued commands to the workers (on the title's
    /// Submit, or because the queue fills).
    fn submit(&mut self, id: u64) {
        let Some(class) = self.lanes.get(&id).map(|l| l.class) else {
            return;
        };
        // A class that had nothing waiting starts from now, not from the
        // credit it left behind.
        if !self
            .lanes
            .values()
            .any(|l| l.class == class && !l.reads.is_empty())
        {
            self.clock[class] = self.clock[class].max(self.now);
        }
        let Some(lane) = self.lanes.get_mut(&id) else {
            return;
        };
        if lane.reads.is_empty() {
            lane.clock = lane.clock.max(self.lane_now[class]);
        }
        let now = Stamp::now();
        for command in std::mem::take(&mut lane.unsubmitted) {
            let seq = self.next_seq;
            self.next_seq += 1;
            match command {
                Command::Read(request, into) => {
                    lane.loose += cost_bytes(&request);
                    self.waiting += 1;
                    lane.reads.push_back((seq, request, now, into));
                }
                Command::Status(mut status) => {
                    status.submitted = now;
                    if lane.loose > 0 {
                        lane.batches.push_back((seq, std::mem::take(&mut lane.loose)));
                    }
                    lane.statuses.push_back((seq, status));
                }
            }
        }
        lane.flush();
        stats::depth(self.waiting);
        minute::waiting(self.waiting);
        self.waiting_changed();
    }
}

impl Lane {
    fn new(priority: i8, capacity: u16) -> Lane {
        Lane {
            class: priority.clamp(-1, 1).wrapping_add(1) as usize,
            capacity: usize::from(capacity),
            clock: 0,
            unsubmitted: Vec::new(),
            reads: VecDeque::new(),
            statuses: VecDeque::new(),
            batches: VecDeque::new(),
            loose: 0,
            running: BTreeMap::new(),
            failures: BTreeMap::new(),
            closed: false,
        }
    }

    /// Bytes of reads still to start before the lane's next status entry
    /// that waits for any (of all of them, where none does).
    fn bytes_to_status(&self) -> u64 {
        self.batches.front().map_or(self.loose, |b| b.1)
    }

    /// The first read of `size` ([`cost_bytes`]) started: it leaves its batch.
    fn batch_started(&mut self, size: u64) {
        match self.batches.front_mut() {
            Some((_, left)) => {
                *left = left.saturating_sub(size);
                if *left == 0 {
                    self.batches.pop_front();
                }
            }
            None => self.loose = self.loose.saturating_sub(size),
        }
    }

    /// Requests and status entries held, submitted or not.
    fn entries(&self) -> usize {
        self.unsubmitted.len() + self.reads.len() + self.statuses.len() + self.running.len()
    }

    /// Writes the status entries whose earlier reads have all finished.
    fn flush(&mut self) {
        while let Some(&(seq, _)) = self.statuses.front() {
            let waiting = self.reads.front().map(|r| r.0);
            if waiting.into_iter().chain(self.running.first_key_value().map(|r| *r.0)).any(|s| s < seq) {
                return;
            }
            let Some((_, status)) = self.statuses.pop_front() else {
                return;
            };
            let later = self.failures.split_off(&seq);
            let first = std::mem::replace(&mut self.failures, later)
                .into_values()
                .next();
            status
                .entry()
                .store(first.unwrap_or(S_OK), Ordering::Release);
            stats::status_written(status.submitted);
            minute::status_written(status.submitted.elapsed());
        }
    }
}

/// What a request counts for between the lanes, in bytes.
fn cost_bytes(request: &Request) -> u64 {
    u64::from(request.destination_size.max(request.source_size)).max(1)
}

/// Staging bytes a request holds while it runs: what it buffers between
/// the file and the destination. Raw reads go straight to their
/// destination, memory sources need none (as on the console).
fn staging_bytes(request: &Request) -> u64 {
    let buffered = request.options & (ZLIB | BCPACK) != 0;
    if buffered && request.options & MEMORY_SOURCE == 0 {
        u64::from(request.source_size)
    } else {
        0
    }
}

/// Ends a queue: what was not started is dropped, and this waits for the
/// reads already running (they write title memory).
fn close_lane(id: u64) {
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let Lanes { lanes: queues, destinations, waiting, .. } = &mut *lanes;
    let Some(lane) = queues.get_mut(&id) else {
        return;
    };
    lane.closed = true;
    *waiting -= lane.reads.len();
    for command in lane.unsubmitted.drain(..) {
        if let Command::Read(r, _) = command { destinations.remove(r.address_destination()); }
    }
    for (_, r, _, _) in lane.reads.drain(..) { destinations.remove(r.address_destination()); }
    lane.batches.clear();
    lane.loose = 0;
    lane.statuses.clear(); // releases their arrays
    lanes.waiting_changed();
    while lanes.lanes.get(&id).is_some_and(|l| !l.running.is_empty()) {
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    lanes.lanes.remove(&id);
    scheduler.finished.notify_all();
}

/// A read request as the title builds it, 0x48 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    options: u64,
    /// An address, or with `PAGE_DESTINATION` an array of 64 KiB page
    /// numbers (such a request fails, [`execute`]).
    destination: *mut c_void,
    /// With `PAGE_DESTINATION`, the low 16 bits are where in the first page
    /// the destination starts.
    _page_offset: u64,
    destination_size: u32,
    /// Our file object, or with `MEMORY_SOURCE` an address.
    source: *const c_void,
    offset: u64,
    source_size: u32,
    /// Compressed size between two decompression stages; unused here.
    intermediate_size: u32,
    /// Matched by cancellation; the title leaves it 0.
    tag: u64,
    name: *const c_char,
}

impl Request {
    /// The range of title memory the read writes, if it names it by address
    /// (not with `PAGE_DESTINATION`).
    fn address_destination(&self) -> Option<(usize, usize)> {
        (self.options & PAGE_DESTINATION == 0).then_some((self.destination as usize, self.destination_size as usize))
    }
}

/// Whether a read the layer serves, enqueued and not finished or dropped,
/// writes title memory in `[at, at + len)` by address: the streaming
/// allocator's question before it hands a released block out again
/// (`simone_gpu::pager` `install`).
pub fn destination_in_flight(at: usize, len: usize) -> bool {
    let Some(scheduler) = scheduler() else {
        return false;
    };
    scheduler.lock().destinations.meets(at, len)
}

// Request options.
/// Inflate zlib (RFC 1950) data.
const ZLIB: u64 = 1;
/// Bits 1-4: decode BCPack data of this BC format number (0: none).
const BCPACK: u64 = 0xf << 1;
/// The destination is physical pages: the title's streaming pager's pool
/// named its pages so, and it does not run (`simone_gpu::pager`), so every
/// read names its destination by address. A request with it fails, said
/// once ([`execute`]).
const PAGE_DESTINATION: u64 = 1 << 21;
const MEMORY_SOURCE: u64 = 1 << 22;
// Bits 5-20 select a further transform, bit 23 a source in physical pages;
// The title's packages need neither, so requests with them fail.

enum Command {
    /// A read, with where its address destination lies, asked at its
    /// enqueue (`simone_gpu::mips::destination`; none for page
    /// destinations): from then on the request names that memory, and one
    /// in a mip handle's transient buffer holds the buffer's memory until
    /// the request has run (`simone_gpu::mips::landed`) or is dropped
    /// unrun (a queue closed).
    Read(Request, Option<Destination>),
    Status(Status),
}


/// A status entry to write, holding a reference on its array.
struct Status {
    array: Array,
    index: u32,
    /// When the title submitted it.
    submitted: Stamp,
}

impl Drop for Status {
    fn drop(&mut self) {
        release(self.array);
    }
}

impl Status {
    fn entry(&self) -> &AtomicI32 {
        // SAFETY: we hold a reference; the index was checked when enqueued.
        &unsafe { &*self.array }.state.entries[self.index as usize]
    }
}

extern "system" fn enqueue_request(this: QueueRef, request: *const Request) {
    // SAFETY: the title passes its request (null tolerated).
    let Some(&request) = (unsafe { request.as_ref() }) else {
        return;
    };
    let into = request
        .address_destination()
        .map(|(at, len)| simone_gpu::mips::destination(at, len));
    queue(this, Command::Read(request, into));
}

extern "system" fn enqueue_status(this: QueueRef, array: Array, index: u32) {
    // SAFETY: the title passes an array we created (null tolerated).
    let Some(entries) = (unsafe { array.as_ref() }).map(|a| &a.state.entries) else {
        return;
    };
    let Some(entry) = entries.get(index as usize) else {
        tracing::warn!(index, "dstorage: status entry out of range");
        return;
    };
    entry.store(E_PENDING, Ordering::Release);
    add_ref_instance(array);
    queue(
        this,
        Command::Status(Status {
            array,
            index,
            submitted: Stamp::now(),
        }),
    );
}

/// Adds a command to the queue; blocks while the queue is full. A queue's
/// requests start at the title's Submit and not before.
///
/// The title fills a batch of up to 4,095 requests into a queue of 4,159
/// (`g_xmem_stream_batch_request_limit` 4095, set by sub_1428CB7D0; the
/// queue line in the log says its capacity) and only at its own Submit
/// (`xmem_pager_submit_vfn` 0x1400E88F0) makes their destinations: first
/// `xmem_pager_flush` 0x140F2C470 maps the batch's pages in its CPU window
/// (`XMemMapPhysicalPagesScatter`) and its GPU window (the page-mapping
/// copies) and writes each mapped page's physical frame into
/// `g_xmem_pager_page_frames` (`xmem_pager_set_page_frame` 0x1455AA6A0,
/// called only there), the array a page-destination request names; then
/// it enqueues the status entry and submits. A request started before
/// that reads the page array of the last mapping of those pages (no code
/// clears an entry when a page is unmapped: `xmem_pager_take_page_frame`
/// 0x14221BA60 leaves it) or zeros (`filled`), and an address destination
/// in the CPU window is written before its pages are mapped there: the
/// bytes go to the pages of the range's previous owner, and the pages the
/// title's resource gets keep what they held. The title sees the request
/// complete all the same and places the resource.
///
/// A queue submits on its own only when it is full and the title could
/// otherwise wait for room forever (never with the title's batches, which
/// fit).
fn queue(this: QueueRef, command: Command) {
    // SAFETY: a queue we created and the title still holds.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    loop {
        let Some(lane) = lanes.lanes.get(&id).filter(|l| !l.closed) else {
            return; // closed: dropped (a status releases its array)
        };
        // One slot stays free, as the console's count of empty slots says.
        if lane.entries() + 1 < lane.capacity.max(2) {
            break;
        }
        // Full with commands the title has not submitted: nothing would
        // ever make room. They go now.
        if !lane.unsubmitted.is_empty() {
            lanes.submit(id);
            scheduler.work.notify_all();
            continue;
        }
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    let Lanes { lanes: queues, destinations, .. } = &mut *lanes;
    let Some(lane) = queues.get_mut(&id) else {
        return;
    };
    if let Command::Read(r, _) = &command { destinations.add(r.address_destination()); }
    lane.unsubmitted.push(command);
}

extern "system" fn submit(this: QueueRef) {
    let _zone = simone_tracy::zone!("dstorage: the title submits");
    // SAFETY: as above.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let pending = lanes.lanes.get(&id).map_or(0, |l| l.unsubmitted.len());
    tracing::trace!(commands = pending, "dstorage: submit");
    lanes.submit(id);
    scheduler.call_help(&lanes, true);
    scheduler.work.notify_all();
}

/// Ends the queue whatever its reference count: what was not started never
/// completes, and this returns once the reads already running have
/// finished. The title calls this, not `Release`.
extern "system" fn close(this: QueueRef) {
    // SAFETY: as above.
    close_lane(unsafe { &*this }.state.id);
}

/// Says why a request failed; its result.
fn fail(request: &Request, hr: HRESULT, why: &str) -> HRESULT {
    tracing::warn!(
        options = format_args!("{:#x}", request.options),
        offset = request.offset,
        source_size = request.source_size,
        destination_size = request.destination_size,
        intermediate_size = request.intermediate_size,
        tag = request.tag,
        name = text(request.name),
        hr = format_args!("{:#010x}", hr as u32),
        "dstorage: request failed: {why}"
    );
    hr
}

/// Reads, inflates and/or unpacks, and writes one request; how it was
/// served.
fn execute(request: &Request, into: Option<&Destination>) -> Result<Served, HRESULT> {
    let _zone = simone_tracy::zone!("dstorage: request", "{} B", request.destination_size);
    let options = request.options;
    let fail = |hr: HRESULT, why: &str| fail(request, hr, why);
    if options & PAGE_DESTINATION != 0 {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                options = format_args!("{options:#x}"),
                destination_size = request.destination_size,
                name = text(request.name),
                "dstorage: requests that name their destination by physical pages are not supported: they fail \
                 with their destinations unwritten"
            );
        });
        return Err(E_NOTIMPL);
    }
    if options & !(ZLIB | BCPACK | MEMORY_SOURCE) != 0 {
        return Err(fail(E_NOTIMPL, "unsupported options"));
    }
    if request.source.is_null() || request.destination.is_null() {
        return Err(fail(E_INVALIDARG, "no source or destination"));
    }
    let bc = ((options & BCPACK) >> 1) as u8;
    let size = request.destination_size as usize;
    if options & (ZLIB | BCPACK) == 0 {
        if request.source_size > request.destination_size {
            return Err(fail(E_INVALIDARG, "source larger than destination"));
        }
        let size = request.source_size as usize;
        // A file read into a title address is the kernel's write, and the
        // kernel does not fault into the GPU side's guard: a block guarded
        // again between `kernel_write_begins` and the read (the guard over all
        // the views of a page protects other views from other threads) made
        // the read fail with ERROR_INVALID_USER_BUFFER, and the title stops
        // at the failed request (runs amd-C and amd-C2, seconds after the
        // world's first frame). It is read beside and copied in: our copy
        // faults into the guard like the title's own writes.
        let bounce = options & MEMORY_SOURCE == 0;
        return stats::timed(Phase::Write, || {
            into_destination(request, into, size, |out| {
                if !bounce {
                    return read_into(request, out).map(|()| size);
                }
                let mut data = vec![0; size];
                read_into(request, &mut data)?;
                out.copy_from_slice(&data);
                Ok(size)
            })
        })
        .map(|()| Served::Plain)
        .map_err(|hr| fail(hr, "copying"));
    }
    let tables = if bc != 0 { Some(bcpack_tables()?) } else { None };
    // The store: a BCPack request from a file it holds is written from
    // there, through the same destination path as a decode.
    let wanted = store::wanted(request, file_id(request));
    let stored = wanted.as_ref().and_then(|w| stats::timed(Phase::Store, || w.get()));
    if wanted.is_some() {
        minute::store_asked(stored.is_some());
    }
    if let (Some(wanted), Some(stored)) = (&wanted, stored) {
        let bytes = stored.bytes();
        if store::check() {
            let mut decoded = vec![0; size];
            let n = unpacked_source(request, bc)
                .and_then(|source| unpack(request, bc, tables, &source, &mut decoded))
                .ok();
            wanted.checked(request, bytes, n.map(|n| &decoded[..n]));
        }
        let n = bytes.len().min(size);
        stats::timed(Phase::Write, || {
            into_destination(request, into, size, |out| {
                out[..n].copy_from_slice(&bytes[..n]);
                Ok(n)
            })
        })?;
        return Ok(Served::Stored);
    }
    let source = unpacked_source(request, bc)?;
    let mut kept = None;
    stats::timed(Phase::Write, || {
        into_destination(request, into, size, |out| {
            let n = unpack(request, bc, tables, &source, out)?;
            if let Some(wanted) = &wanted {
                kept = stats::timed(Phase::Store, || wanted.keep(&out[..n]));
                if kept.is_some() {
                    minute::store_put(n);
                }
            }
            Ok(n)
        })
    })?;
    if let (Some(wanted), Some(kept)) = (wanted, kept) {
        wanted.put(kept);
    }
    tracing::trace!(
        options = format_args!("{options:#x}"),
        offset = request.offset,
        size,
        "dstorage: request done"
    );
    Ok(Served::Decoded)
}

/// The store's name for a request's file (none for a memory source).
fn file_id(request: &Request) -> Option<&store::FileId> {
    if request.options & MEMORY_SOURCE != 0 {
        return None;
    }
    // SAFETY: a file object we created; the title keeps it open until the
    // request completes.
    unsafe { &*request.source.cast::<Instance<File>>() }
        .state
        .id
        .as_ref()
}

/// A compressed request's source as the last stage takes it: read, and
/// with zlib before BCPack (the console's order) inflated.
fn unpacked_source(request: &Request, bc: u8) -> Result<Cow<'static, [u8]>, HRESULT> {
    let source = read_source(request).map_err(|hr| fail(request, hr, "reading the source"))?;
    if bc != 0 && request.options & ZLIB != 0 {
        let mut packed = vec![0; request.intermediate_size as usize];
        let n = inflate(&source, &mut packed).map_err(|hr| fail(request, hr, "zlib"))?;
        packed.truncate(n);
        return Ok(Cow::Owned(packed));
    }
    Ok(source)
}

/// The last stage into `out` (the destination's size): BCPack with
/// `tables`, else zlib. Returns the bytes it produced.
fn unpack(request: &Request, bc: u8, tables: Option<&Tables>, source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    match tables {
        Some(tables) => {
            let began = std::time::Instant::now();
            let decoded = stats::timed(Phase::Unpack, || bcpack::decode(bc, source, out, tables));
            minute::unpacked(began.elapsed(), out.len());
            decoded.map(|()| out.len()).map_err(|e| fail(request, INVALID_DATA, &e.to_string()))
        }
        None => inflate(source, out).map_err(|hr| fail(request, hr, "zlib")),
    }
}

/// Inflates a zlib stream into `out`, returning the bytes written. A stream
/// that ends short of `out` passes: the title's chunks fill it exactly, and
/// nothing says that is required.
fn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    let _zone = simone_tracy::zone!("dstorage: inflate");
    let began = std::time::Instant::now();
    let done = stats::timed(Phase::Inflate, || inflate_into(source, out));
    minute::inflated(began.elapsed(), done.unwrap_or(0));
    done
}

/// By `SIMONE_DSTORAGE_INFLATE` ([`inflate::inflate`]): whole-buffer,
/// streaming, or both compared.
fn inflate_into(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    inflate::inflate(source, out).ok_or(INVALID_DATA)
}

/// The name of the BCPack table file in the release package's `bin\` folder.
const BCPACK_TABLES_FILE: &str = "bcpack-tables.bin";

/// The BCPack table file: its bytes (they are part of the decoded-result
/// store's identity) and the tables parsed from them.
struct BcpackFile {
    bytes: Vec<u8>,
    tables: Tables,
}

/// Where the table file is: `SIMONE_BCPACK_TABLES` (a file path) if it is
/// set and not empty, else [`BCPACK_TABLES_FILE`] beside the running exe.
fn bcpack_tables_path(
    var: Option<std::ffi::OsString>,
    exe: Option<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    match var {
        Some(path) if !path.is_empty() => Some(path.into()),
        _ => Some(exe?.parent()?.join(BCPACK_TABLES_FILE)),
    }
}

/// Reads and parses the table file at `path`. The error text names the file
/// and the path that was tried.
fn read_bcpack_file(path: &std::path::Path) -> Result<BcpackFile, String> {
    let why = |what: &dyn std::fmt::Display| {
        format!(
            "BCPack tables: {what} (file `{BCPACK_TABLES_FILE}`, path tried: `{}`). The release \
             package ships this file in its `bin\\` folder, and a self-built exe needs it beside \
             it (or set SIMONE_BCPACK_TABLES to its path). BCPack streams cannot be decoded \
             without it.",
            path.display()
        )
    };
    let bytes =
        std::fs::read(path).map_err(|e| why(&format_args!("cannot read the file: {e}")))?;
    let tables =
        Tables::parse(&bytes).map_err(|e| why(&format_args!("the file is not valid: {e}")))?;
    Ok(BcpackFile { bytes, tables })
}

/// The BCPack format's constant tables, read once for the process. If the
/// file is missing or does not parse, every BCPack request fails (nothing
/// else) and one error line in the log says why.
fn bcpack_file() -> &'static Result<BcpackFile, String> {
    static FILE: OnceLock<Result<BcpackFile, String>> = OnceLock::new();
    FILE.get_or_init(|| {
        let path = bcpack_tables_path(
            std::env::var_os("SIMONE_BCPACK_TABLES"),
            std::env::current_exe().ok(),
        )
        .ok_or_else(|| {
            format!(
                "BCPack tables: the exe's folder is not known. Set SIMONE_BCPACK_TABLES to the \
                 path of `{BCPACK_TABLES_FILE}`."
            )
        });
        let loaded = path.and_then(|path| read_bcpack_file(&path));
        match &loaded {
            Ok(file) => tracing::debug!(bytes = file.bytes.len(), "dstorage: BCPack tables read"),
            Err(why) => tracing::error!("dstorage: {why}"),
        }
        loaded
    })
}

/// The bytes of the table file, for the identity of the decoded-result store.
fn bcpack_table_bytes() -> Result<&'static [u8], &'static str> {
    match bcpack_file() {
        Ok(file) => Ok(&file.bytes),
        Err(why) => Err(why),
    }
}

/// The parsed tables, or the error that fails a BCPack request.
fn bcpack_tables() -> Result<&'static Tables, HRESULT> {
    match bcpack_file() {
        Ok(file) => Ok(&file.tables),
        Err(_) => {
            tracing::trace!("dstorage: BCPack request failed: no tables");
            Err(E_NOTIMPL)
        }
    }
}

/// A compressed request's source: borrowed from memory, or read from the
/// file.
fn read_source(request: &Request) -> Result<Cow<'static, [u8]>, HRESULT> {
    let _zone = simone_tracy::zone!("dstorage: read the source");
    let size = request.source_size as usize;
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `size` bytes until completion.
        let bytes = unsafe { std::slice::from_raw_parts(request.source.cast(), size) };
        return Ok(Cow::Borrowed(bytes));
    }
    let mut bytes = vec![0; size];
    read_into(request, &mut bytes)?;
    Ok(Cow::Owned(bytes))
}

/// Fills `out` (the source size) from the request's file or memory.
fn read_into(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    let _zone = simone_tracy::zone!("dstorage: read");
    stats::timed(Phase::Read, || read_from(request, out))
}

/// Limits concurrent archive reads independently of the workers that decode them.
struct FileReadLimit {
    available: Mutex<usize>,
    ready: Condvar,
}

impl FileReadLimit {
    fn acquire(&self) -> FileReadPermit<'_> {
        let available = self.available.lock().unwrap_or_else(|e| e.into_inner());
        let mut available = self.ready.wait_while(available, |n| *n == 0).unwrap_or_else(|e| e.into_inner());
        *available -= 1;
        FileReadPermit(self)
    }
}

struct FileReadPermit<'a>(&'a FileReadLimit);

impl Drop for FileReadPermit<'_> {
    fn drop(&mut self) {
        *self.0.available.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.0.ready.notify_one();
    }
}

fn file_read_limit() -> Option<&'static FileReadLimit> {
    static LIMIT: OnceLock<Option<FileReadLimit>> = OnceLock::new();
    LIMIT.get_or_init(|| {
        let value = std::env::var("SIMONE_DSTORAGE_FILE_READS").ok()?;
        let Ok(reads @ 1..=64) = value.trim().parse::<usize>() else {
            tracing::warn!(%value, "dstorage: SIMONE_DSTORAGE_FILE_READS must be between 1 and 64");
            return None;
        };
        tracing::info!(reads, "dstorage: concurrent archive reads limited");
        Some(FileReadLimit { available: Mutex::new(reads), ready: Condvar::new() })
    }).as_ref()
}

fn read_from(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `out.len()` bytes until completion.
        out.copy_from_slice(unsafe { std::slice::from_raw_parts(request.source.cast(), out.len()) });
        return Ok(());
    }
    let _permit = file_read_limit().map(FileReadLimit::acquire);
    // SAFETY: a file object we created; the title keeps it open.
    let file = &unsafe { &*request.source.cast::<Instance<File>>() }
        .state
        .file;
    let mut done = 0;
    loop {
        if done == out.len() {
            break Ok(());
        }
        match file.seek_read(&mut out[done..], request.offset + done as u64) {
            Ok(0) => break Err(END_OF_FILE),
            Ok(n) => done += n,
            Err(error) => break Err(from_win32(&error)),
        }
    }
}

/// Runs `fill` on the destination's first `len` bytes; `fill` returns how
/// many it produced. GPU-visible destinations are host memory like the
/// rest (GPU address = CPU address), so the address is written in place.
/// `into` is where the destination lies, asked at the request's enqueue
/// ([`Command::Read`]). One inside a mip handle's transient buffer
/// (`simone_gpu::mips::read_into`) is the layer's own memory: written
/// there, with nothing announced. One that is a handle, or that runs past
/// such a buffer, is no memory to write: the request fails.
fn into_destination(
    request: &Request,
    into: Option<&Destination>,
    len: usize,
    fill: impl FnOnce(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    let _zone = simone_tracy::zone!("dstorage: into the destination");
    match into {
        Some(Destination::Title) => {}
        Some(Destination::Buffer(_)) => {
            // SAFETY: the buffer holds the request's `destination_size`
            // bytes, at least `len`, and the request's hold keeps them until
            // it has run.
            let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
            return fill(out).map(drop);
        }
        // (None: a page destination, which `execute` fails before.)
        Some(Destination::Refused) | None => return Err(E_INVALIDARG),
    }
    // Opens the guarded blocks. `fill` writes from user mode (a file read is
    // read beside first, see `execute`), so a block guarded again meanwhile
    // faults into the guard instead of failing the write.
    simone_gpu::kernel_write_begins(request.destination as usize, len);
    // SAFETY: the title's destination holds `destination_size` bytes, at
    // least `len`, and nothing else writes it until completion.
    let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
    let done = fill(out);
    // The GPU side is told the bytes changed once they are in: `fill` reads
    // the file and decodes, and told before it a submission or a texture
    // drain that began meanwhile took the destination half written, with
    // nothing to tell it again. (After a failure too: part may be written.)
    simone_gpu::kernel_wrote(request.destination as usize, len);
    done.map(drop)
}

/// Slots by the 2020 order, which the argument shapes at
/// the title's call sites match (0x18, 0x20, 0x30 and 0x40 are called).
/// Spare slots follow, as on the factory: a method a newer interface adds
/// logs its offset instead of jumping into whatever lies past the table.
static QUEUE_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<Queue> as *const (),
    release::<Queue> as *const (),
    enqueue_request as *const (), // 0x18
    enqueue_status as *const (),  // 0x20
    missing::<5> as *const (),    // 0x28 (2020: fence signal)
    submit as *const (),          // 0x30
    missing::<7> as *const (),    // 0x38 (2020: cancel by tag)
    close as *const (),           // 0x40
    missing::<9> as *const (),    // 0x48 (2020: error event)
    missing::<10> as *const (),   // 0x50 (2020: error record)
    missing::<11> as *const (),   // 0x58 (2020: queue info)
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dstorage",
        dlls: &["xcrdapi.dll"],
        exports: vec![hle_export!(DStorageGetFactory)],
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    /// The queue's table has spare slots past the 2020 ones, each its own
    /// logging stub, so a newer method never jumps past the table.
    #[test]
    fn the_queue_table_has_room_after_its_last_method() {
        let table = &QUEUE_VTABLE.0;
        assert!(table.len() >= 16, "{} slots", table.len());
        let spares = &table[12..];
        assert!(spares.iter().all(|f| !f.is_null()));
        for (i, f) in spares.iter().enumerate() {
            assert!(!spares[..i].contains(f), "spare slot {} repeats", 12 + i);
        }
    }

    fn queue_for_test() -> *mut Instance<Queue> {
        let desc = QueueDesc { source_type: 0, capacity: 8, priority: 0, name: std::ptr::null(), unknown: 1 };
        let mut raw = std::ptr::null_mut();
        assert_eq!(create_queue(std::ptr::null(), &desc, std::ptr::null(), &mut raw), S_OK);
        raw.cast()
    }

    /// A request of `size` bytes from a memory source, never run.
    fn test_req(size: u32) -> Request {
        Request {
            options: MEMORY_SOURCE, destination: std::ptr::dangling_mut(), _page_offset: 0, destination_size: size,
            source: std::ptr::dangling(), offset: 0, source_size: size, intermediate_size: 0, tag: 0,
            name: std::ptr::null(),
        }
    }

    fn status_array_for_test(capacity: u32) -> Array {
        let mut raw = std::ptr::null_mut();
        assert_eq!(create_status_array(std::ptr::null(), capacity, std::ptr::null(), std::ptr::null(), &mut raw), S_OK);
        raw.cast()
    }

    /// Puts a read of `size` bytes into lane `id`, and submits it.
    fn push_read(lanes: &mut Lanes, id: u64, size: u32) {
        lanes.lanes.get_mut(&id).unwrap().unsubmitted.push(Command::Read(test_req(size), None));
        lanes.submit(id);
    }

    /// Puts `count` reads of `size` bytes and a status entry into lane `id`, and submits them.
    fn push_batch(lanes: &mut Lanes, id: u64, count: u32, size: u32, array: Array) {
        let lane = lanes.lanes.get_mut(&id).unwrap();
        for _ in 0..count {
            lane.unsubmitted.push(Command::Read(test_req(size), None));
        }
        add_ref_instance(array);
        lane.unsubmitted.push(Command::Status(Status { array, index: 0, submitted: Stamp::now() }));
        lanes.submit(id);
    }

    #[test]
    fn the_small_batch_goes_before_the_one_read_ahead_only_on_request_and_the_oldest_still_moves() {
        let array = status_array_for_test(1);
        let starts = |urgent: bool| {
            let mut lanes = Lanes::new(1 << 30, urgent);
            // As the title's queues: all of one class.
            lanes.lanes.insert(1, Lane::new(1, 100));
            lanes.lanes.insert(2, Lane::new(1, 100));
            push_batch(&mut lanes, 1, 40, 1 << 20, array);
            push_batch(&mut lanes, 2, 6, 1 << 20, array);
            assert_eq!(lanes.waiting, 46);
            assert_eq!(lanes.lanes[&1].bytes_to_status(), 40 << 20);
            let order: Vec<u64> = (0..46)
                .map(|_| {
                    let job = lanes.start().unwrap();
                    lanes.finish(&job, Ok(()));
                    job.lane
                })
                .collect();
            assert_eq!(lanes.waiting, 0);
            assert!(lanes.lanes.values().all(|l| l.batches.is_empty() && l.loose == 0));
            order
        };
        // The order of before: turns by bytes started.
        assert_eq!(starts(false)[..6], [1, 2, 1, 2, 1, 2]);
        // Urgent: the six first, but each fourth start the oldest's.
        assert_eq!(starts(true)[..9], [2, 2, 2, 1, 2, 2, 2, 1, 1]);
        release(array);
    }

    #[test]
    fn each_class_counts_its_own_turns_for_its_oldest_read() {
        let mut lanes = Lanes::new(1 << 30, true);
        lanes.lanes.insert(1, Lane::new(0, 100));
        lanes.lanes.insert(2, Lane::new(1, 100));
        for _ in 0..6 {
            push_read(&mut lanes, 1, 1 << 20);
            push_read(&mut lanes, 2, 1 << 20);
        }
        while let Some(job) = lanes.start() {
            lanes.finish(&job, Ok(()));
        }
        assert_eq!((lanes.turns[0], lanes.turns[1], lanes.turns[2]), (0, 6, 6));
    }

    #[test]
    fn reads_with_no_status_after_them_and_a_later_status_are_one_batch() {
        let array = status_array_for_test(1);
        let mut lanes = Lanes::new(1 << 30, true);
        lanes.lanes.insert(1, Lane::new(1, 100));
        push_read(&mut lanes, 1, 10);
        push_read(&mut lanes, 1, 20);
        assert_eq!(lanes.lanes[&1].bytes_to_status(), 30);
        let job = lanes.start().unwrap();
        lanes.finish(&job, Ok(()));
        assert_eq!(lanes.lanes[&1].bytes_to_status(), 20);
        push_batch(&mut lanes, 1, 1, 5, array);
        assert_eq!(lanes.lanes[&1].batches.len(), 1);
        assert_eq!(lanes.lanes[&1].bytes_to_status(), 25);
        // A status entry with no read before it waits for none.
        push_batch(&mut lanes, 1, 0, 0, array);
        assert_eq!(lanes.lanes[&1].batches.len(), 1);
        while let Some(job) = lanes.start() {
            lanes.finish(&job, Ok(()));
        }
        assert_eq!((lanes.waiting, lanes.lanes[&1].bytes_to_status()), (0, 0));
        assert!(lanes.oldest_waiting().is_none());
        release(array);
    }

    #[test]
    fn cancelling_a_queue_leaves_an_overlapping_running_read_protected() {
        let (a, b) = (queue_for_test(), queue_for_test());
        let mut bytes = [0u8; 96];
        let source = [1u8; 32];
        let at = bytes.as_ptr() as usize;
        let r = Request {
            options: MEMORY_SOURCE, destination: bytes.as_mut_ptr().cast(), _page_offset: 0, destination_size: 32,
            source: source.as_ptr().cast(), offset: 0, source_size: 32, intermediate_size: 0, tag: 0, name: std::ptr::null(),
        };
        enqueue_request(a, &r);
        enqueue_request(b, &r);
        enqueue_request(b, &Request { destination: bytes[64..].as_mut_ptr().cast(), ..r });
        assert!(destination_in_flight(at + 64, 32));

        let scheduler = scheduler().unwrap();
        let job = {
            let mut lanes = scheduler.lock();
            // SAFETY: the test holds its newly created queue until `release`.
            let id = unsafe { (*a).state.id };
            lanes.submit(id);
            assert!(lanes.destinations.meets(at, 32));
            let job = lanes.start().expect("the submitted read");
            assert_eq!(job.lane, id);
            job
        };
        close(b);
        assert!(!destination_in_flight(at + 64, 32));
        assert!(destination_in_flight(at + 31, 1));
        scheduler.lock().finish(&job, Err(E_INVALIDARG));
        assert!(!destination_in_flight(at, 32));
        release(a);
        release(b);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    #[test]
    fn workers_are_capped_by_installed_memory() {
        assert_eq!(dstorage_workers_for(Some(15), 16), 4);
        assert_eq!(dstorage_workers_for(Some(16), 16), 4);
        assert_eq!(dstorage_workers_for(Some(17), 16), 6);
        assert_eq!(dstorage_workers_for(Some(24), 16), 6);
        assert_eq!(dstorage_workers_for(Some(25), 16), 12);
        assert_eq!(dstorage_workers_for(Some(31), 24), 12);
        assert_eq!(dstorage_workers_for(Some(33), 32), 16);
        assert_eq!(dstorage_workers_for(Some(64), 32), 16);
        assert_eq!(dstorage_workers_for(Some(65), 32), 24);
        assert_eq!(dstorage_workers_for(None, 16), 8);
        assert_eq!(dstorage_workers_for(Some(32), 4), 4);
        assert_eq!(dstorage_workers_for(Some(16), 0), 1);
    }

    #[test]
    fn workers_are_four_at_most_on_a_small_processor_with_little_memory() {
        assert_eq!(dstorage_workers_for(Some(15), 12), 4);
        assert_eq!(dstorage_workers_for(Some(22), 12), 4);
        assert_eq!(dstorage_workers_for(None, 12), 4);
        assert_eq!(dstorage_workers_for(Some(15), 8), 4);
        assert_eq!(dstorage_workers_for(Some(15), 3), 3);
        // Past 12, as many as the memory lets.
        assert_eq!(dstorage_workers_for(Some(31), 13), 12);
        assert_eq!(dstorage_workers_for(Some(31), 20), 12);
    }

    #[test]
    fn a_small_processor_with_24_gb_or_more_keeps_six_workers() {
        // 24 GB (reported 23), 32, 64, 128: min(memory cap, 6), never under it.
        for gb in [23, 24, 31, 64, 128] {
            assert_eq!(dstorage_workers_for(Some(gb), 12), 6, "{gb} GiB");
        }
        // A Ryzen 5 5600 with 32 GB, whole and with `SIMONE_CPU_RESERVE=1`.
        assert_eq!(dstorage_workers_for(Some(31), 12), 6);
        assert_eq!(dstorage_workers_for(Some(31), 10), 6);
        // Still no more than one a processor.
        assert_eq!(dstorage_workers_for(Some(31), 6), 6);
        assert_eq!(dstorage_workers_for(Some(31), 4), 4);
        assert_eq!(dstorage_workers_for(Some(31), 3), 3);
        for gb in [23, 24, 31, 64, 128] {
            for p in 1..=12 {
                let n = dstorage_workers_for(Some(gb), p);
                assert!(n <= memory_cap(Some(gb)) && n <= p, "{gb} GiB, {p} processors: {n}");
                assert!(n >= p.min(memory_cap(Some(gb))).min(ROOMY_SMALL_WORKERS), "{gb} GiB, {p} processors: {n}");
            }
        }
    }

    #[test]
    fn the_workers_variable_is_a_count_or_all_and_wins() {
        assert_eq!(workers_asked(None), WorkersAsked::Default);
        assert_eq!(workers_asked(Some(" ")), WorkersAsked::Default);
        assert_eq!(workers_asked(Some("many")), WorkersAsked::Default);
        assert_eq!(workers_asked(Some(" All ")), WorkersAsked::All);
        assert_eq!(workers_asked(Some("3")), WorkersAsked::Count(3));
        assert_eq!(workers_asked(Some("0")), WorkersAsked::Count(1));
        assert_eq!(workers_asked(Some("900")), WorkersAsked::Count(64));
        // The count before: one for each usable processor.
        assert_eq!(workers_to_start(WorkersAsked::All, Some(31), 10), 10);
        assert_eq!(workers_to_start(WorkersAsked::Count(12), Some(15), 4), 12);
        assert_eq!(workers_to_start(WorkersAsked::Default, Some(31), 10), 6);
    }

    #[test]
    fn tables_path_prefers_the_variable_then_the_exe_folder() {
        let exe = Some(PathBuf::from(r"C:\game\bin\simone.exe"));
        assert_eq!(
            bcpack_tables_path(Some(OsString::from(r"D:\x\t.bin")), exe.clone()),
            Some(PathBuf::from(r"D:\x\t.bin"))
        );
        let beside = Some(PathBuf::from(r"C:\game\bin\bcpack-tables.bin"));
        assert_eq!(bcpack_tables_path(None, exe.clone()), beside);
        assert_eq!(bcpack_tables_path(Some(OsString::new()), exe), beside);
        assert_eq!(bcpack_tables_path(None, None), None);
    }

    #[test]
    fn a_missing_table_file_gives_an_error_that_names_the_path() {
        let path = Path::new(r"C:\no\such\folder\bcpack-tables.bin");
        let Err(why) = read_bcpack_file(path) else { panic!("the file cannot exist") };
        assert!(why.contains(r"C:\no\such\folder\bcpack-tables.bin"), "{why}");
        assert!(why.contains("bcpack-tables.bin") && why.contains(r"bin\"), "{why}");
    }

    #[test]
    fn a_wrong_table_file_gives_an_error() {
        let dir = std::env::temp_dir().join(format!("simone-bcpack-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bcpack-tables.bin");
        std::fs::write(&path, [0u8; 100]).unwrap();
        let result = read_bcpack_file(&path);
        std::fs::remove_dir_all(&dir).ok();
        let Err(why) = result else { panic!("100 bytes are not a table file") };
        assert!(why.contains("not valid") && why.contains("bcpack-tables.bin"), "{why}");
    }

    /// Needs the real file: `SIMONE_BCPACK_TABLES` is its path. The
    /// repository does not hold the file, so the test skips without it.
    #[test]
    fn the_real_table_file_reads() {
        let Some(path) = std::env::var_os("SIMONE_BCPACK_TABLES") else {
            eprintln!("skipped: SIMONE_BCPACK_TABLES is not set (path of bcpack-tables.bin)");
            return;
        };
        let file = read_bcpack_file(Path::new(&path)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(file.bytes.len(), simone_formats::bcpack::TABLES_SIZE);
    }
}
