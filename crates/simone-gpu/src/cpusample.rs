//! A sampling profiler for the threads that record the title's frame
//! (`SIMONE_SAMPLE=1`; nothing otherwise: each place that asks costs one load
//! of a cached flag).
//!
//! The question it answers: where does the time of the title's recording
//! jobs go? In the title's own code, in the layer's Rust code, in the video
//! driver, or in waits of ntdll and the kernel. Zones in the profiler cost
//! about twice the time they measure, and its own sampling needs an
//! administrator. This one runs in the process.
//!
//! A thread registers when it first enters a render phase ([`enter`], from
//! the front end's detour of the title's phase function, through
//! `phasetimes::phase`) or when it first makes a call that this module is
//! told about ([`note_thread`]: the title's `ExecuteCommandLists` and
//! present). Registration copies the thread's handle and notes its stack
//! limits into a slot of a fixed table. A slot also holds the phase the
//! thread is in (`0xFFFF`: none), which the thread writes at each phase
//! enter and leave.
//!
//! The sampler thread wakes every period (`SIMONE_SAMPLE_US`, default 1000).
//! For each slot it suspends the thread, reads its context, walks its stack
//! with the unwind data of the images (the title's image has it too, the
//! Windows loader registered it) and resumes it. **While a thread is
//! suspended the sampler allocates nothing, takes no lock, logs nothing and
//! traces nothing**: the thread may hold the heap's lock or one of the
//! layer's. The stack goes into a buffer made before. Then the sampler
//! counts the sample by phase, by the module of its leaf, and by function
//! (exclusive: the leaf; inclusive: each function of the stack once).
//!
//! The sampler also keeps each unique stack of a sample that is in a phase
//! (its function keys and the phase, with a count: at most [`MAX_STACKS`] in
//! a report's span). The keys are made after the resume, like the sums.
//!
//! Every 20 seconds the sampler writes a report to the log (lines that begin
//! with `sampler:`) and starts the sums again. Names come from dbghelp, which
//! looks for the `.pdb` in the folder of the exe. The first report is slow
//! (dbghelp reads the `.pdb`), and sampling stops meanwhile. The report has
//! the flat lists (exclusive and inclusive) and, from the unique stacks, the
//! call paths: the callers of the functions in [`CALLER_TARGETS`] (the waits)
//! and the direct callees of the functions in [`CALLEE_TARGETS`].
//!
//! The cost to the sampled threads is each suspension: tens of microseconds
//! a sample. The report says the mean.
//!
//! `SIMONE_SAMPLE_ALL=1` makes the sampler take every thread of the process,
//! not only the registered ones. Once a second it lists the process's threads
//! (a toolhelp snapshot), opens the new ones, and keeps the ones that
//! ended until the next report (for their CPU time). Each thread is named by
//! its description (`GetThreadDescription`: Rust names its threads) or else by
//! the function at its start address. The sampler spreads the stops of a
//! pass over one period, and samples a thread at most once a period. The
//! report then adds the scope "all threads" and the lines
//! `threads by cpu`: the CPU time of each thread (`GetThreadTimes`, exact),
//! its samples that are not in a wait (a guess from the name of the leaf), its
//! name, its leaf functions and its modules.
//!
//! `SIMONE_SAMPLE_PHASES=<id>,<id>` adds to the report the scope `in phase N`
//! for each listed phase: the samples that were taken while a thread was in it.
//!
//! The threads of the replay pool (`SIMONE_DEFER_RECORD`, [`KIND_REPLAY`]) have
//! a scope of their own, `replay threads`: the samples whose leaf is not a
//! wait, by leaf function, by function in the stack, and, for a leaf outside
//! the exe (the video driver, the heap, a copy), by the module with the
//! nearest function of the exe that called into it.

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{
    AtomicPtr, AtomicU8, AtomicU16, AtomicU32, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, FILETIME, HANDLE, HMODULE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_CONTROL_AMD64, CONTEXT_INTEGER_AMD64, GetThreadContext,
    IMAGE_RUNTIME_FUNCTION_ENTRY, RtlLookupFunctionEntry, RtlVirtualUnwind, SYMBOL_INFOW,
    UNW_FLAG_NHANDLER,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW, GetModuleHandleW, GetProcAddress, LoadLibraryW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId,
    GetCurrentThreadStackLimits, GetThreadDescription, GetThreadTimes, OpenThread, ResumeThread,
    SetThreadPriority, SuspendThread, THREAD_GET_CONTEXT, THREAD_PRIORITY_ABOVE_NORMAL,
    THREAD_QUERY_INFORMATION, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
};

/// Threads that can register.
const MAX_THREADS: usize = 32;
/// Frames of a stack that a sample keeps.
const DEPTH: usize = 24;
/// The phase of a thread that is in none.
const NO_PHASE: u16 = 0xFFFF;
/// The numbers a phase can have (the title's record holds one byte).
const PHASES: usize = 256;
/// Time between two reports.
const REPORT_EVERY: Duration = Duration::from_secs(20);
/// Functions in each list of the report.
const TOP: usize = 40;
/// Characters of a function's name that a line of the report shows.
const MAX_SHOWN: usize = 200;
/// The phase that the report lists apart (the title's lighting).
const LIGHTING: u16 = 1;
/// Unique stacks that the sampler keeps in a report's span. A new stack past
/// this count is lost (the report says how many samples).
const MAX_STACKS: usize = 200_000;
/// Frames above a target that a path of the caller lists has.
const CALLER_FRAMES: usize = 5;
/// Paths in each list of callers.
const TOP_PATHS: usize = 15;
/// Callees in each list of callees.
const TOP_CALLEES: usize = 25;
/// Characters of the name of one frame in a path.
const PATH_FRAME_SHOWN: usize = 90;
/// Characters of a line of a path list.
const MAX_PATH_SHOWN: usize = 600;
/// Threads that `SIMONE_SAMPLE_ALL` keeps at a time (a table made once, at start).
const MAX_TARGETS: usize = 256;
/// Time between two looks at the process's list of threads.
const REFRESH_EVERY: Duration = Duration::from_secs(1);
/// Lines of `threads by cpu` in a report.
const TOP_THREADS: usize = 40;
/// Leaf functions and modules that a line of `threads by cpu` lists.
const THREAD_LEAVES: usize = 5;
const THREAD_MODULES: usize = 3;
/// Characters of the name of a leaf function in a line of `threads by cpu`.
const LEAF_SHOWN: usize = 70;
/// Functions in each list of the scope `replay threads`.
const TOP_REPLAY: usize = 70;
/// Unique stacks of the replay threads that a report's span keeps.
const MAX_REPLAY_STACKS: usize = 100_000;
/// Functions in each list of a scope `in phase N` (`SIMONE_SAMPLE_PHASES`).
const TOP_PHASE: usize = 30;
/// A leaf whose name begins with one of these is a wait: the thread is idle.
const WAIT_PREFIXES: &[&str] = &[
    "NtWaitFor",
    "ZwWaitFor",
    "NtDelayExecution",
    "ZwDelayExecution",
    "NtRemoveIoCompletion",
    "ZwRemoveIoCompletion",
    "NtSignalAndWait",
    "ZwSignalAndWait",
    "NtUserMsgWaitFor",
    "ZwUserMsgWaitFor",
    "NtUserWaitMessage",
    "NtAlpcSendWaitReceivePort",
    "WaitOnAddress",
    "RtlWaitOnAddress",
];
/// The functions whose callers the report lists. A frame is a target when its
/// resolved name contains the text.
const CALLER_TARGETS: &[&str] = &[
    "Mutex::lock_contended",
    "RwLock::read_contended",
    "RwLock::write_contended",
    "Condvar::wait",
    "ZwWaitForSingleObject",
    "NtWaitForAlertByThreadId",
    "SwitchToThread",
    "Sleep",
    // Leaf functions that are hot in the lighting phase: who calls them.
    "RtlQueryPerformanceCounter",
    "RtlAllocateHeap",
    "RtlFreeHeap",
    "HeapFree",
    "HashMap::insert<u64,tuple$<>",
    "memmove",
    "memcmp",
    "simone_read_in_place",
    "HostList::hold_copy",
    "HostList::keep",
    "descriptor::stage::take_entry",
    "Seen::ready",
    "tablehits::",
    "cardzones::marked",
];
/// The functions whose direct callees the report lists. A frame is a target
/// when its resolved name has the text as a whole path (`State::bind` does not
/// match `State::bind_all`; `State::bind::{{closure}}` matches).
const CALLEE_TARGETS: &[&str] = &[
    "simone_gpu::draw::State::bind",
    "simone_gpu::draw::State::stage_lists",
    "simone_gpu::draw::State::execute_indirect",
    "simone_gpu::draw::State::dispatch",
    "simone_gpu::draw::State::prepare_for",
    "simone_gpu::draw::State::list_entry",
];

/// What a thread registered for.
pub(crate) const KIND_PHASE: u8 = 1;
pub(crate) const KIND_EXECUTE: u8 = 2;
pub(crate) const KIND_PRESENT: u8 = 4;
/// A thread of the replay pool (`SIMONE_DEFER_RECORD`).
pub(crate) const KIND_REPLAY: u8 = 8;

/// Whether `SIMONE_SAMPLE` is set and not 0. The front end asks too, for its
/// detour of the title's render phases.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("SIMONE_SAMPLE").is_ok_and(|v| !v.is_empty() && v != "0"))
}

/// Whether `SIMONE_SAMPLE_ALL` is set and not 0, with `SIMONE_SAMPLE`: the sampler
/// takes every thread of the process.
fn all() -> bool {
    static ALL: OnceLock<bool> = OnceLock::new();
    *ALL.get_or_init(|| {
        on() && std::env::var("SIMONE_SAMPLE_ALL").is_ok_and(|v| !v.is_empty() && v != "0")
    })
}

/// The ids in a list of phases (`"78,1"`): those that are numbers below
/// [`PHASES`], each once, in the order given.
fn parse_phases(text: &str) -> Vec<u16> {
    let mut ids: Vec<u16> = Vec::new();
    for part in text.split([',', ';', ' ']) {
        if let Ok(id) = part.trim().parse::<u16>()
            && (id as usize) < PHASES
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}

/// The phases that the report lists apart (`SIMONE_SAMPLE_PHASES`).
fn watched_phases() -> &'static [u16] {
    static WATCHED: OnceLock<Vec<u16>> = OnceLock::new();
    WATCHED.get_or_init(|| {
        if !on() {
            return Vec::new();
        }
        std::env::var("SIMONE_SAMPLE_PHASES")
            .map(|v| parse_phases(&v))
            .unwrap_or_default()
    })
}

/// The time between two samples (`SIMONE_SAMPLE_US`, from 100 on).
fn period() -> Duration {
    let us = std::env::var("SIMONE_SAMPLE_US")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(1000);
    Duration::from_micros(us.clamp(100, 1_000_000))
}

// ---------------------------------------------------------------------
// The table of threads.
// ---------------------------------------------------------------------

/// One registered thread. The sampler reads `handle` first (its store is the
/// last of the registration).
struct Slot {
    /// A duplicate of the thread's handle (0: the slot is not in use).
    handle: AtomicUsize,
    tid: AtomicU32,
    /// The thread's stack, `low..high`.
    low: AtomicUsize,
    high: AtomicUsize,
    /// The title's phase the thread is in, or [`NO_PHASE`].
    phase: AtomicU16,
    /// What the thread registered for (`KIND_*`).
    kind: AtomicU8,
}

impl Slot {
    const fn new() -> Slot {
        Slot {
            handle: AtomicUsize::new(0),
            tid: AtomicU32::new(0),
            low: AtomicUsize::new(0),
            high: AtomicUsize::new(0),
            phase: AtomicU16::new(NO_PHASE),
            kind: AtomicU8::new(0),
        }
    }
}

static SLOTS: [Slot; MAX_THREADS] = [const { Slot::new() }; MAX_THREADS];
/// The next slot to give.
static NEXT: AtomicUsize = AtomicUsize::new(0);
/// By phase number, the name the title's hook gave it (leaked, once).
static NAMES: [AtomicPtr<&'static str>; PHASES] = [const { AtomicPtr::new(null_mut()) }; PHASES];
/// The base of the title's image (0: not told).
static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);

/// No slot yet, and no slot to be had.
const NONE: usize = usize::MAX;
const REFUSED: usize = usize::MAX - 1;

thread_local! {
    /// The slot of this thread.
    static MINE: Cell<usize> = const { Cell::new(NONE) };
}

/// The title's image is mapped at `base`: its functions are named by
/// offset in it (`title+0x...`).
pub fn title_image(base: usize) {
    TITLE_BASE.store(base, Relaxed);
    // With `SIMONE_SAMPLE_ALL` the sampler needs no registered thread: it starts
    // now, as the title's code begins to make its threads.
    if all() {
        start();
    }
}

/// Registers the calling thread (once; later calls add `kind`) and starts
/// the sampler with the first one. `None` when the table is full or the
/// handle cannot be made. The callers look at `SIMONE_SAMPLE`.
pub(crate) fn register_current(kind: u8) -> Option<usize> {
    let mine = MINE.get();
    if mine < MAX_THREADS {
        SLOTS[mine].kind.fetch_or(kind, Relaxed);
        return Some(mine);
    }
    if mine == REFUSED {
        return None;
    }
    let slot = NEXT.fetch_add(1, Relaxed);
    if slot >= MAX_THREADS {
        MINE.set(REFUSED);
        tracing::warn!(
            "sampler: more than {MAX_THREADS} threads asked to be sampled, the rest are not"
        );
        return None;
    }
    let mut handle: HANDLE = null_mut();
    // SAFETY: makes a handle of this thread, with only the rights the sampler
    // needs, in this process. The pseudo handles stand for this process and
    // thread; `handle` is a local.
    let made = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentThread(),
            GetCurrentProcess(),
            &mut handle,
            THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
            0,
            0,
        )
    };
    if made == 0 {
        MINE.set(REFUSED);
        tracing::warn!("sampler: the handle of a thread was not made, so it is not sampled");
        return None;
    }
    let (mut low, mut high) = (0usize, 0usize);
    // SAFETY: writes the bounds of this thread's stack into the locals.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    let s = &SLOTS[slot];
    // SAFETY: a plain query of this thread's id.
    s.tid.store(unsafe { GetCurrentThreadId() }, Relaxed);
    s.low.store(low, Relaxed);
    s.high.store(high, Relaxed);
    s.kind.store(kind, Relaxed);
    s.phase.store(NO_PHASE, Relaxed);
    s.handle.store(handle as usize, Release);
    MINE.set(slot);
    if on() {
        start();
    }
    Some(slot)
}

/// The calling thread made a call that the sampler labels (`KIND_*`):
/// registers it, with `SIMONE_SAMPLE`.
#[inline]
pub(crate) fn note_thread(kind: u8) {
    if on() {
        register_current(kind);
    }
}

/// The calling thread is in phase `id`, called `name`, until the guard goes.
/// `None` unless `SIMONE_SAMPLE` is on.
pub(crate) fn enter(id: u32, name: &'static str) -> Option<Entered> {
    if !on() {
        return None;
    }
    let slot = register_current(KIND_PHASE)?;
    let id = (id as usize).min(PHASES - 1);
    if NAMES[id].load(Relaxed).is_null() {
        let leaked = Box::into_raw(Box::new(name));
        if NAMES[id]
            .compare_exchange(null_mut(), leaked, Release, Relaxed)
            .is_err()
        {
            // SAFETY: made just above and not shared: another thread put its own.
            drop(unsafe { Box::from_raw(leaked) });
        }
    }
    let before = SLOTS[slot].phase.swap(id as u16, Release);
    Some(Entered { slot, before })
}

/// A thread in a phase for the sampler.
pub(crate) struct Entered {
    slot: usize,
    /// The phase the thread was in before (it is put back).
    before: u16,
}

impl Drop for Entered {
    fn drop(&mut self) {
        SLOTS[self.slot].phase.store(self.before, Release);
    }
}

fn phase_name(id: u16) -> String {
    if id == NO_PHASE {
        return "outside any phase".to_owned();
    }
    let named = NAMES
        .get(id as usize)
        // SAFETY: a name is a leaked box and is never freed or changed.
        .and_then(|p| unsafe { p.load(Acquire).as_ref() })
        .copied()
        .filter(|n| *n != "a phase");
    match named {
        Some(n) if n.starts_with("phase") => n.to_owned(),
        Some(n) => format!("phase {id}: {n}"),
        None => format!("phase {id}"),
    }
}

fn kind_label(kind: u8) -> String {
    let parts: Vec<&str> = [
        (KIND_PHASE, "phase"),
        (KIND_EXECUTE, "execute"),
        (KIND_PRESENT, "present"),
        (KIND_REPLAY, "replay"),
    ]
    .iter()
    .filter(|(bit, _)| kind & bit != 0)
    .map(|(_, name)| *name)
    .collect();
    parts.join("+")
}

/// Starts the sampler thread, once.
fn start() {
    static START: Once = Once::new();
    START.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("simone-sampler".to_owned())
            .spawn(run);
        match spawned {
            Ok(_) => tracing::info!(
                "sampler: SIMONE_SAMPLE is on, every {} us, a report every {} s",
                period().as_micros(),
                REPORT_EVERY.as_secs()
            ),
            Err(e) => tracing::warn!("sampler: the thread did not start: {e}"),
        }
    });
}

// ---------------------------------------------------------------------
// One sample: the thread is suspended from the start to the end of this.
// ---------------------------------------------------------------------

/// A `CONTEXT` at the 16-byte alignment the unwind needs (windows-sys
/// declares it without).
#[repr(C, align(16))]
struct Aligned16(CONTEXT);

impl Aligned16 {
    fn zeroed() -> Box<Aligned16> {
        // SAFETY: the all-zero bit pattern is a valid `CONTEXT` (plain integers).
        Box::new(Aligned16(unsafe { std::mem::zeroed() }))
    }
}

/// The general register an unwind code numbers `n` (0 rax .. 15 r15).
fn register(context: &CONTEXT, n: u8) -> u64 {
    match n {
        1 => context.Rcx,
        2 => context.Rdx,
        3 => context.Rbx,
        4 => context.Rsp,
        5 => context.Rbp,
        6 => context.Rsi,
        7 => context.Rdi,
        8 => context.R8,
        9 => context.R9,
        10 => context.R10,
        11 => context.R11,
        12 => context.R12,
        13 => context.R13,
        14 => context.R14,
        15 => context.R15,
        _ => context.Rax,
    }
}

/// The return addresses of a thread from its `context`, the first being its
/// instruction, into `out`: how many. The stack is `low..high`. A frame
/// with no unwind data is a leaf (its return address is at the stack's top).
/// Stops at a zero address, at a stack pointer that does not rise, and at
/// one outside the stack. Allocates nothing and cannot panic: the thread is
/// suspended.
fn unwind(context: &mut CONTEXT, low: usize, high: usize, out: &mut [u64; DEPTH]) -> usize {
    let mut n = 0;
    while n < DEPTH {
        let rip = context.Rip;
        if rip == 0 {
            break;
        }
        if let Some(slot) = out.get_mut(n) {
            *slot = rip;
        }
        n += 1;
        let rsp = context.Rsp as usize;
        if n == DEPTH || rsp < low || rsp.checked_add(8).is_none_or(|end| end > high) {
            break;
        }
        let mut image = 0u64;
        // SAFETY: looks up the function table entry that covers `rip`, if any.
        let entry = unsafe { RtlLookupFunctionEntry(rip, &mut image, null_mut()) };
        if entry.is_null() {
            // SAFETY: `rsp..rsp + 8` is inside the thread's stack (checked above).
            context.Rip = unsafe { (rsp as *const u64).read() };
            context.Rsp += 8;
        } else {
            // A function with a frame register is unwound through it: the
            // unwind reads the stack there. A thread stopped anywhere can
            // have anything in the register.
            // SAFETY: `entry` is the entry the lookup gave for `image`: its
            // unwind data lies in that image, the frame register in the low
            // four bits of the data's fourth byte.
            let frame_register = unsafe {
                let info = image as usize + (*entry).Anonymous.UnwindInfoAddress as usize;
                (info as *const u8).add(3).read() & 0x0F
            };
            if frame_register != 0 {
                let value = register(context, frame_register) as usize;
                if value < low || value >= high {
                    break;
                }
            }
            let (mut data, mut frame) = (null_mut(), 0u64);
            // SAFETY: `entry` belongs to `image`; the context is a copy of the
            // thread's, 16-byte aligned by the caller.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    image,
                    rip,
                    entry,
                    context,
                    &mut data,
                    &mut frame,
                    null_mut(),
                );
            }
        }
        if (context.Rsp as usize) <= rsp {
            break;
        }
    }
    n
}

/// What one sample of a thread got.
struct Sampled {
    depth: usize,
    phase: u16,
    /// Nanoseconds of the suspend and the read of the context, of the unwind,
    /// and of the resume.
    suspend_ns: u64,
    unwind_ns: u64,
    resume_ns: u64,
}

/// Where the bounds of a thread's stack come from.
#[derive(Clone, Copy)]
enum Bounds {
    /// Known: `low..high`.
    Fixed(usize, usize),
    /// Read from the thread's TEB (its address) while the thread is suspended:
    /// `StackBase` (offset 8) and `StackLimit` (offset 0x10) of its `NT_TIB`.
    Teb(usize),
}

/// Suspends the thread of `slot`, reads its stack into `out`, resumes it.
/// `None` when the thread cannot be suspended (it ended) or its context
/// cannot be read.
fn sample_slot(slot: &Slot, context: &mut Aligned16, out: &mut [u64; DEPTH]) -> Option<Sampled> {
    let handle = slot.handle.load(Acquire) as HANDLE;
    if handle.is_null() {
        return None;
    }
    let (low, high) = (slot.low.load(Relaxed), slot.high.load(Relaxed));
    sample_thread(
        handle,
        Bounds::Fixed(low, high),
        Some(&slot.phase),
        context,
        out,
    )
}

/// [`sample_slot`] for any thread: `handle` has the suspend and context
/// rights, `phase` is where the thread tells its phase (none: [`NO_PHASE`]).
fn sample_thread(
    handle: HANDLE,
    bounds: Bounds,
    phase: Option<&AtomicU16>,
    context: &mut Aligned16,
    out: &mut [u64; DEPTH],
) -> Option<Sampled> {
    // (The clock reads in the window allocate and lock nothing.)
    let t0 = Instant::now();
    // SAFETY: `handle` has the suspend right. From here to the resume nothing
    // allocates, locks or logs.
    if unsafe { SuspendThread(handle) } == u32::MAX {
        return None;
    }
    context.0.ContextFlags = CONTEXT_CONTROL_AMD64 | CONTEXT_INTEGER_AMD64;
    // SAFETY: the thread is suspended; the context is 16-byte aligned.
    let read = unsafe { GetThreadContext(handle, &mut context.0) } != 0;
    let t1 = Instant::now();
    let (low, high) = match bounds {
        Bounds::Fixed(low, high) => (low, high),
        // SAFETY: the thread is suspended, so it has not ended and its TEB is
        // mapped (the caller got the address from the thread's own handle).
        // `NT_TIB` is `ExceptionList`, `StackBase`, `StackLimit`.
        Bounds::Teb(teb) => unsafe {
            let tib = teb as *const usize;
            (tib.add(2).read(), tib.add(1).read())
        },
    };
    let depth = if read {
        unwind(&mut context.0, low, high, out)
    } else {
        0
    };
    let t2 = Instant::now();
    let phase = phase.map_or(NO_PHASE, |p| p.load(Acquire));
    // SAFETY: resumes the thread suspended above.
    unsafe { ResumeThread(handle) };
    let t3 = Instant::now();
    (depth > 0).then(|| Sampled {
        depth,
        phase,
        suspend_ns: (t1 - t0).as_nanos() as u64,
        unwind_ns: (t2 - t1).as_nanos() as u64,
        resume_ns: (t3 - t2).as_nanos() as u64,
    })
}

// ---------------------------------------------------------------------
// What the samples add up to.
// ---------------------------------------------------------------------

/// The functions of a set of samples, by key (the start of the function: see
/// [`Frames::lookup`]).
#[derive(Default)]
struct Profile {
    samples: u64,
    /// By function: samples whose leaf is in it.
    excl: HashMap<u64, u64>,
    /// By function: samples with it in the stack (once each).
    incl: HashMap<u64, u64>,
    /// By module base: samples whose leaf is in it.
    modules: HashMap<usize, u64>,
}

impl Profile {
    /// One sample of the functions `keys` (the leaf first), whose leaf is in
    /// `module`.
    fn add(&mut self, keys: &[u64], module: usize) {
        let Some(&leaf) = keys.first() else { return };
        self.samples += 1;
        *self.excl.entry(leaf).or_default() += 1;
        *self.modules.entry(module).or_default() += 1;
        for (i, key) in keys.iter().enumerate() {
            if !keys[..i].contains(key) {
                *self.incl.entry(*key).or_default() += 1;
            }
        }
    }
}

/// What the samples of one thread add up to (`SIMONE_SAMPLE_ALL`): only the leaf.
#[derive(Default)]
struct ThreadAcc {
    samples: u64,
    /// By function key: samples whose leaf is in it.
    excl: HashMap<u64, u64>,
    /// By module base: samples whose leaf is in it.
    modules: HashMap<usize, u64>,
}

impl ThreadAcc {
    fn add(&mut self, keys: &[u64], module: usize) {
        let Some(&leaf) = keys.first() else { return };
        self.samples += 1;
        *self.excl.entry(leaf).or_default() += 1;
        *self.modules.entry(module).or_default() += 1;
    }
}

/// The unique stacks of the samples that are in a phase, in a report's span.
struct Stacks {
    /// By phase, then by the function keys of the stack (the leaf first): the
    /// samples.
    by_phase: HashMap<u16, HashMap<Box<[u64]>, u64>>,
    /// Stacks in `by_phase`, and the most it may hold.
    unique: usize,
    limit: usize,
    /// Samples whose stack was new when the table was full.
    lost: u64,
}

impl Stacks {
    fn new(limit: usize) -> Stacks {
        Stacks {
            by_phase: HashMap::new(),
            unique: 0,
            limit,
            lost: 0,
        }
    }

    /// One sample in `phase` with the function keys `keys` (the leaf first).
    /// Allocates for a new stack: the caller has resumed the thread.
    fn add(&mut self, phase: u16, keys: &[u64]) {
        let known = self.by_phase.entry(phase).or_default();
        if let Some(count) = known.get_mut(keys) {
            *count += 1;
        } else if self.unique >= self.limit {
            self.lost += 1;
        } else {
            known.insert(keys.into(), 1);
            self.unique += 1;
        }
    }
}

/// The unique stacks of the samples of the replay threads ([`KIND_REPLAY`]) in
/// a report's span: by the function keys of the stack (the leaf first), the
/// samples.
#[derive(Default)]
struct ReplayStacks {
    stacks: HashMap<Box<[u64]>, u64>,
    /// Samples whose stack was new when the table was full.
    lost: u64,
}

impl ReplayStacks {
    /// One sample with the function keys `keys` (the leaf first). Allocates
    /// for a new stack: the caller has resumed the thread.
    fn add(&mut self, keys: &[u64], limit: usize) {
        if let Some(count) = self.stacks.get_mut(keys) {
            *count += 1;
        } else if self.stacks.len() >= limit {
            self.lost += 1;
        } else {
            self.stacks.insert(keys.into(), 1);
        }
    }
}

/// The sums of a report's span.
struct Stats {
    /// Samples taken, and the thread's samples that got nothing.
    samples: u64,
    lost: u64,
    /// Of `samples`: those of registered threads (the others are only in
    /// `every` and `per_thread`).
    registered: u64,
    /// Nanoseconds the sampled threads were suspended.
    suspended: u64,
    /// Of the samples taken: nanoseconds of the suspend with the read of the
    /// context, of the unwind, and of the resume.
    suspend_ns: u64,
    unwind_ns: u64,
    resume_ns: u64,
    /// Samples whose stack was cut at [`DEPTH`] frames.
    cut: u64,
    threads: [u64; MAX_THREADS],
    phases: HashMap<u16, u64>,
    all: Profile,
    /// The samples that are in a phase.
    in_phases: Profile,
    lighting: Profile,
    /// The phases of `SIMONE_SAMPLE_PHASES`, each with its samples.
    watched: Vec<(u16, Profile)>,
    /// `SIMONE_SAMPLE_ALL`: the samples of every thread, and by thread id.
    track: bool,
    every: Profile,
    per_thread: HashMap<u32, ThreadAcc>,
    stacks: Stacks,
    /// The samples of the replay threads.
    replay: ReplayStacks,
}

impl Stats {
    fn new() -> Stats {
        Stats::with(all(), watched_phases())
    }

    /// Sums for the threads `track` says, with a scope for each of `watched`.
    fn with(track: bool, watched: &[u16]) -> Stats {
        Stats {
            samples: 0,
            lost: 0,
            registered: 0,
            suspended: 0,
            suspend_ns: 0,
            unwind_ns: 0,
            resume_ns: 0,
            cut: 0,
            threads: [0; MAX_THREADS],
            phases: HashMap::new(),
            all: Profile::default(),
            in_phases: Profile::default(),
            lighting: Profile::default(),
            watched: watched.iter().map(|&id| (id, Profile::default())).collect(),
            track,
            every: Profile::default(),
            per_thread: if track {
                HashMap::with_capacity(MAX_TARGETS)
            } else {
                HashMap::new()
            },
            stacks: Stacks::new(MAX_STACKS),
            replay: ReplayStacks::default(),
        }
    }
}

/// Maps the addresses of stacks to functions.
#[derive(Default)]
struct Frames {
    /// By address looked up: the function's key and its module's base.
    cache: HashMap<u64, (u64, usize)>,
    /// By key: the module's base.
    module_of: HashMap<u64, usize>,
}

/// The start of the function whose table entry is `entry` in `image`. An
/// entry that is a piece of a function (split code) is chained to the
/// function's own: that start is taken.
fn function_start(image: u64, entry: *const IMAGE_RUNTIME_FUNCTION_ENTRY) -> u64 {
    let mut entry = entry;
    for _ in 0..8 {
        // SAFETY: an entry that the system gave for `image` (or a chained one,
        // read below from the image's unwind data).
        let (begin, info) =
            unsafe { ((*entry).BeginAddress, (*entry).Anonymous.UnwindInfoAddress) };
        // SAFETY: the unwind data of the entry, in the image: a header of four
        // bytes, the codes (`count` of two bytes, padded to an even count),
        // and for a chained entry the parent's entry after them.
        let parent = unsafe {
            let data = (image as usize + info as usize) as *const u8;
            if data.read() >> 3 & 4 == 0 {
                None
            } else {
                let count = data.add(2).read() as usize;
                Some(data.add(4 + ((count + 1) & !1) * 2) as *const IMAGE_RUNTIME_FUNCTION_ENTRY)
            }
        };
        match parent {
            Some(p) => entry = p,
            None => return image + u64::from(begin),
        }
    }
    // SAFETY: as above.
    image + u64::from(unsafe { (*entry).BeginAddress })
}

/// The base of the module that holds `address`, or 0.
fn module_of(address: u64) -> usize {
    let mut module: HMODULE = null_mut();
    // SAFETY: asks for the module that holds the address, without taking a
    // reference on it.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as usize as *const u16,
            &mut module,
        )
    };
    if found == 0 { 0 } else { module as usize }
}

impl Frames {
    /// The key of the function that holds `pc` and the base of its module.
    /// The key is the function's start from the unwind data, else `pc` itself
    /// (a leaf function has none: each of its addresses is a key, that the
    /// names merge).
    fn lookup(&mut self, pc: u64) -> (u64, usize) {
        if let Some(&found) = self.cache.get(&pc) {
            return found;
        }
        let mut image = 0u64;
        // SAFETY: looks up the table entry that covers `pc`, if any.
        let entry = unsafe { RtlLookupFunctionEntry(pc, &mut image, null_mut()) };
        let found = if entry.is_null() {
            (pc, module_of(pc))
        } else {
            (function_start(image, entry), image as usize)
        };
        self.cache.insert(pc, found);
        self.module_of.insert(found.0, found.1);
        found
    }

    /// Adds one sample's frames to the stats. `slot` is the thread's slot if it
    /// is registered, `tid` its id.
    fn add(&mut self, stats: &mut Stats, slot: Option<usize>, tid: u32, phase: u16, rips: &[u64]) {
        let mut keys = [0u64; DEPTH];
        let mut module = 0;
        for (i, (&rip, key)) in rips.iter().zip(keys.iter_mut()).enumerate() {
            // A return address can be one past its function's end.
            let (k, m) = self.lookup(if i == 0 { rip } else { rip - 1 });
            *key = k;
            if i == 0 {
                module = m;
            }
        }
        let keys = &keys[..rips.len().min(DEPTH)];
        stats.samples += 1;
        if rips.len() >= DEPTH {
            stats.cut += 1;
        }
        if stats.track {
            stats.every.add(keys, module);
            stats.per_thread.entry(tid).or_default().add(keys, module);
        }
        // The other sums are of the registered threads only.
        let Some(slot) = slot else { return };
        stats.registered += 1;
        stats.threads[slot] += 1;
        if SLOTS[slot].kind.load(Relaxed) & KIND_REPLAY != 0 {
            stats.replay.add(keys, MAX_REPLAY_STACKS);
        }
        *stats.phases.entry(phase).or_default() += 1;
        stats.all.add(keys, module);
        if phase != NO_PHASE {
            stats.in_phases.add(keys, module);
            stats.stacks.add(phase, keys);
        }
        if phase == LIGHTING {
            stats.lighting.add(keys, module);
        }
        if let Some((_, profile)) = stats.watched.iter_mut().find(|(id, _)| *id == phase) {
            profile.add(keys, module);
        }
    }
}

// ---------------------------------------------------------------------
// Names.
// ---------------------------------------------------------------------

/// Rust's legacy mangling (`_ZN4core3ptr13drop_in_place17h0123456789abcdefE`)
/// as the path it stands for. Any other name is returned as it is.
fn demangle(name: &str) -> String {
    let Some(mut rest) = name.strip_prefix("_ZN") else {
        return name.to_owned();
    };
    let mut parts: Vec<String> = Vec::new();
    while !rest.starts_with('E') {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let Some(len) = rest[..digits].parse::<usize>().ok().filter(|n| *n > 0) else {
            return name.to_owned();
        };
        let Some(part) = rest.get(digits..digits + len) else {
            return name.to_owned();
        };
        parts.push(part.to_owned());
        rest = &rest[digits + len..];
    }
    let hash = |p: &String| {
        p.len() == 17 && p.starts_with('h') && p[1..].bytes().all(|b| b.is_ascii_hexdigit())
    };
    if parts.last().is_some_and(hash) {
        parts.pop();
    }
    let unescape = |part: &String| {
        let mut part = part
            .strip_prefix('_')
            .filter(|p| p.starts_with('$'))
            .unwrap_or(part)
            .to_owned();
        for (from, to) in [
            ("$SP$", "@"),
            ("$BP$", "*"),
            ("$RF$", "&"),
            ("$LT$", "<"),
            ("$GT$", ">"),
            ("$LP$", "("),
            ("$RP$", ")"),
            ("$C$", ","),
            ("$u20$", " "),
            ("$u27$", "'"),
            ("$u5b$", "["),
            ("$u5d$", "]"),
            ("$u7b$", "{"),
            ("$u7d$", "}"),
            ("$u3b$", ";"),
            ("$u2b$", "+"),
            ("$u22$", "\""),
            ("..", "::"),
        ] {
            part = part.replace(from, to);
        }
        part
    };
    parts.iter().map(unescape).collect::<Vec<_>>().join("::")
}

/// The file name of a path.
fn file_of(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// The name of the module with base `module`: its file's name.
fn module_name(module: usize) -> String {
    if module == 0 {
        return "unknown (in no module)".to_owned();
    }
    if module == TITLE_BASE.load(Relaxed) {
        return "title image".to_owned();
    }
    let mut buf = [0u16; 520];
    // SAFETY: writes at most `buf.len()` characters into the buffer.
    let len = unsafe { GetModuleFileNameW(module as HMODULE, buf.as_mut_ptr(), buf.len() as u32) }
        as usize;
    let path = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
    match file_of(&path) {
        "" => format!("module {module:#x}"),
        file => file.to_owned(),
    }
}

type SymSetOptionsFn = unsafe extern "system" fn(u32) -> u32;
type SymInitializeWFn = unsafe extern "system" fn(HANDLE, *const u16, i32) -> i32;
type SymFromAddrWFn = unsafe extern "system" fn(HANDLE, u64, *mut u64, *mut SYMBOL_INFOW) -> i32;
type SymRefreshFn = unsafe extern "system" fn(HANDLE) -> i32;

/// Longest name that dbghelp gives, in characters.
const MAX_NAME: usize = 1024;

/// For an exe that is not called `simone.exe`: a folder in the temp folder that
/// has the exe's own `<stem>.pdb` as `simone.pdb` (a hard link, else a copy), or
/// `None` when the exe is `simone.exe` or has no `.pdb` beside it. Debug data
/// is not game data.
fn renamed_symbols(exe: &std::path::Path) -> Option<std::path::PathBuf> {
    let stem = exe.file_stem()?.to_str()?;
    if stem.eq_ignore_ascii_case("simone") {
        return None;
    }
    let own = exe.with_extension("pdb");
    let meta = own.metadata().ok()?;
    let dir = std::env::temp_dir().join("simone-sampler-symbols");
    std::fs::create_dir_all(&dir).ok()?;
    let dest = dir.join("simone.pdb");
    let same = dest
        .metadata()
        .is_ok_and(|m| m.len() == meta.len() && m.modified().ok() == meta.modified().ok());
    if !same {
        let _ = std::fs::remove_file(&dest);
        if std::fs::hard_link(&own, &dest).is_err() {
            std::fs::copy(&own, &dest).ok()?;
            // So that the next run sees the copy as current.
            if let (Ok(file), Ok(time)) = (
                std::fs::File::options().write(true).open(&dest),
                meta.modified(),
            ) {
                let _ = file.set_modified(time);
            }
        }
    }
    Some(dir)
}

/// dbghelp, loaded when the first report needs it (the exe does not import it).
struct Dbghelp {
    process: HANDLE,
    from_addr: SymFromAddrWFn,
    refresh: SymRefreshFn,
    /// The `SYMBOL_INFOW` and room for its name.
    buffer: Vec<u64>,
}

impl Dbghelp {
    fn load() -> Option<Dbghelp> {
        let name: Vec<u16> = "dbghelp.dll\0".encode_utf16().collect();
        // SAFETY: loads a system library by name.
        let lib = unsafe { LoadLibraryW(name.as_ptr()) };
        if lib.is_null() {
            return None;
        }
        // SAFETY: looks up four exports by name.
        let (set_options, initialize, from_addr, refresh) = unsafe {
            (
                GetProcAddress(lib, c"SymSetOptions".as_ptr().cast()),
                GetProcAddress(lib, c"SymInitializeW".as_ptr().cast()),
                GetProcAddress(lib, c"SymFromAddrW".as_ptr().cast()),
                GetProcAddress(lib, c"SymRefreshModuleList".as_ptr().cast()),
            )
        };
        type Raw = unsafe extern "system" fn() -> isize;
        // SAFETY: the exports have the signatures that the types name (dbghelp.h).
        let (set_options, initialize, from_addr, refresh) = unsafe {
            (
                std::mem::transmute::<Raw, SymSetOptionsFn>(set_options?),
                std::mem::transmute::<Raw, SymInitializeWFn>(initialize?),
                std::mem::transmute::<Raw, SymFromAddrWFn>(from_addr?),
                std::mem::transmute::<Raw, SymRefreshFn>(refresh?),
            )
        };
        // A handle of our own, so that no other user of dbghelp in the process
        // has the same one.
        let mut process: HANDLE = null_mut();
        // SAFETY: a duplicate of this process's pseudo handle, with its rights
        // (`DUPLICATE_SAME_ACCESS`).
        let made = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                GetCurrentProcess(),
                GetCurrentProcess(),
                &mut process,
                0,
                0,
                2,
            )
        };
        if made == 0 {
            return None;
        }
        let exe = std::env::current_exe().ok();
        let mut folders: Vec<String> = Vec::new();
        // A renamed exe (`simone-x.exe` with `simone-x.pdb`): dbghelp asks for the
        // name in the exe's debug data (`simone.pdb`), so a folder with that name
        // comes first.
        if let Some(dir) = exe.as_deref().and_then(renamed_symbols) {
            folders.push(dir.display().to_string());
        }
        folders.extend(
            exe.as_deref()
                .and_then(|exe| exe.parent())
                .map(|p| p.display().to_string()),
        );
        let path: Vec<u16> = folders.join(";").encode_utf16().chain(Some(0)).collect();
        // SAFETY: the options (SYMOPT_UNDNAME | SYMOPT_DEFERRED_LOADS |
        // SYMOPT_LOAD_LINES), then the start with the exe's folder as the
        // search path, loading the process's modules.
        let started = unsafe {
            set_options(0x2 | 0x4 | 0x10);
            initialize(process, path.as_ptr(), 1)
        };
        if started == 0 {
            return None;
        }
        let words = (std::mem::size_of::<SYMBOL_INFOW>() + MAX_NAME * 2).div_ceil(8);
        Some(Dbghelp {
            process,
            from_addr,
            refresh,
            buffer: vec![0; words],
        })
    }

    /// Takes in the modules loaded since the last time.
    fn refresh(&self) {
        // SAFETY: the handle dbghelp was started with.
        unsafe { (self.refresh)(self.process) };
    }

    /// The symbol that holds `address` and the distance from its start.
    fn name(&mut self, address: u64) -> Option<(String, u64)> {
        let info = self.buffer.as_mut_ptr().cast::<SYMBOL_INFOW>();
        let mut displacement = 0u64;
        // SAFETY: the buffer is 8-byte aligned and holds the struct and room
        // for `MAX_NAME` characters after its first.
        let found = unsafe {
            (*info).SizeOfStruct = std::mem::size_of::<SYMBOL_INFOW>() as u32;
            (*info).MaxNameLen = MAX_NAME as u32;
            (self.from_addr)(self.process, address, &mut displacement, info)
        };
        if found == 0 {
            return None;
        }
        // SAFETY: the call wrote `NameLen` characters at `Name`, inside the buffer.
        let name = unsafe {
            let len = ((*info).NameLen as usize).min(MAX_NAME - 1);
            let chars =
                std::slice::from_raw_parts(std::ptr::addr_of!((*info).Name).cast::<u16>(), len);
            String::from_utf16_lossy(chars)
        };
        Some((name, displacement))
    }
}

/// Names for the keys of a report.
struct Names {
    dbghelp: Option<Dbghelp>,
    /// dbghelp was tried (it may not have loaded).
    tried: bool,
    by_key: HashMap<u64, String>,
    modules: HashMap<usize, String>,
}

impl Names {
    fn new() -> Names {
        Names {
            dbghelp: None,
            tried: false,
            by_key: HashMap::new(),
            modules: HashMap::new(),
        }
    }

    /// Before a report: dbghelp, and the modules loaded since.
    fn prepare(&mut self) {
        if !self.tried {
            self.tried = true;
            self.dbghelp = Dbghelp::load();
            if self.dbghelp.is_none() {
                tracing::warn!(
                    "sampler: dbghelp did not start: functions are named by module and offset"
                );
            }
        } else if let Some(d) = &self.dbghelp {
            d.refresh();
        }
        // Names that were only an offset are tried again: a module may be new.
        self.by_key.retain(|_, name| !name.contains("+0x"));
        self.modules.clear();
    }

    fn module(&mut self, module: usize) -> String {
        self.modules
            .entry(module)
            .or_insert_with(|| module_name(module))
            .clone()
    }

    /// The name of the function with key `key` in the module `module`.
    fn function(&mut self, key: u64, module: usize) -> String {
        if let Some(name) = self.by_key.get(&key) {
            return name.clone();
        }
        let symbol = self
            .dbghelp
            .as_mut()
            .and_then(|d| d.name(key))
            .filter(|(_, displacement)| *displacement < 0x1000)
            .map(|(name, displacement)| {
                let name = demangle(&name);
                if displacement == 0 {
                    name
                } else {
                    format!("{name}+{displacement:#x}")
                }
            });
        let name = symbol.unwrap_or_else(|| {
            if module == 0 {
                format!("{key:#x}")
            } else {
                let place = if module == TITLE_BASE.load(Relaxed) {
                    "title".to_owned()
                } else {
                    self.module(module)
                };
                format!("{place}+{:#x}", key.wrapping_sub(module as u64))
            }
        });
        self.by_key.insert(key, name.clone());
        name
    }
}

// ---------------------------------------------------------------------
// The report.
// ---------------------------------------------------------------------

/// The `n` most counted names of `counts` (keys merged by name), most first.
/// Only the most counted keys are named: a name has few pieces.
fn top_named(
    counts: &HashMap<u64, u64>,
    n: usize,
    name: &mut dyn FnMut(u64) -> String,
) -> Vec<(String, u64)> {
    let mut keys: Vec<(u64, u64)> = counts.iter().map(|(k, c)| (*k, *c)).collect();
    keys.sort_by_key(|&(k, c)| (std::cmp::Reverse(c), k));
    keys.truncate(n * 3);
    let mut merged: HashMap<String, u64> = HashMap::new();
    for (key, count) in keys {
        *merged.entry(name(key)).or_default() += count;
    }
    let mut named: Vec<(String, u64)> = merged.into_iter().collect();
    named.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    named.truncate(n);
    named
}

/// The lines of one list: `sampler: <what> <scope> <rank>  <share>  <samples>  <name>`.
fn list_lines(what: &str, scope: &str, total: u64, rows: &[(String, u64)]) -> Vec<String> {
    list_lines_to(what, scope, total, rows, MAX_SHOWN)
}

/// [`list_lines`] with names cut at `shown` characters.
fn list_lines_to(
    what: &str,
    scope: &str,
    total: u64,
    rows: &[(String, u64)],
    shown: usize,
) -> Vec<String> {
    rows.iter()
        .enumerate()
        .map(|(i, (name, count))| {
            let share = *count as f64 * 100.0 / total.max(1) as f64;
            // (Names of generic code run to several hundred characters.)
            let name: String = if name.chars().count() > shown {
                name.chars().take(shown).chain("...".chars()).collect()
            } else {
                name.clone()
            };
            format!(
                "sampler: {what} {scope} {:>2}  {share:>5.1}%  {count:>6}  {name}",
                i + 1
            )
        })
        .collect()
}

/// The lines for one profile: its modules, then its two lists.
fn profile_lines(scope: &str, p: &Profile, names: &mut Names, frames: &Frames) -> Vec<String> {
    profile_lines_top(scope, p, names, frames, TOP)
}

/// [`profile_lines`] with `top` functions in each list.
fn profile_lines_top(
    scope: &str,
    p: &Profile,
    names: &mut Names,
    frames: &Frames,
    top: usize,
) -> Vec<String> {
    if p.samples == 0 {
        return vec![format!("sampler: {scope}: no samples")];
    }
    let mut merged: HashMap<String, u64> = HashMap::new();
    for (&module, &count) in &p.modules {
        *merged.entry(names.module(module)).or_default() += count;
    }
    let mut modules: Vec<(String, u64)> = merged.into_iter().collect();
    modules.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let shown: Vec<String> = modules
        .iter()
        .take(12)
        .map(|(name, count)| format!("{name} {:.1}%", *count as f64 * 100.0 / p.samples as f64))
        .collect();
    let mut lines = vec![format!(
        "sampler: modules of the leaf, {scope} ({} samples): {}",
        p.samples,
        shown.join(", ")
    )];
    let module_of = |key: u64| frames.module_of.get(&key).copied().unwrap_or(0);
    let exclusive = top_named(&p.excl, top, &mut |key| names.function(key, module_of(key)));
    lines.extend(list_lines("excl", scope, p.samples, &exclusive));
    let inclusive = top_named(&p.incl, top, &mut |key| names.function(key, module_of(key)));
    lines.extend(list_lines("incl", scope, p.samples, &inclusive));
    lines
}

/// One unique stack of a replay thread with names: each frame (the leaf
/// first) as the report shows it ([`shown_name`]) with whether it is in the
/// exe itself, the module of the leaf, and the samples.
struct ReplayStack {
    frames: Vec<(String, bool)>,
    module: String,
    count: u64,
}

/// How the scope of the replay threads shows the function `name` of the
/// module `module`: a function of another module that has no name of its own
/// (`module+0xoffset`) counts for its module, and a name loses the offset
/// into the function.
fn shown_name(name: &str, module: &str, own: bool) -> String {
    let unnamed = name.starts_with("0x")
        || name.starts_with("title+0x")
        || name
            .strip_prefix(module)
            .is_some_and(|rest| rest.starts_with("+0x"));
    if unnamed {
        return if own || module.is_empty() {
            name.to_owned()
        } else {
            module.to_owned()
        };
    }
    match name.rsplit_once("+0x") {
        Some((function, offset)) if offset.chars().all(|c| c.is_ascii_hexdigit()) => {
            function.to_owned()
        }
        _ => name.to_owned(),
    }
}

/// The lines of the scope `replay threads`: the samples at work (the leaf is
/// not a wait), by leaf, by function in the stack (once a stack), and, for a
/// leaf outside the exe, by the leaf's module with the nearest function of
/// the exe above it. The shares are of the samples at work.
fn replay_lines(stacks: &[ReplayStack], lost: u64) -> Vec<String> {
    const SCOPE: &str = "replay threads";
    let total: u64 = stacks.iter().map(|s| s.count).sum();
    if total == 0 {
        return vec![format!("sampler: {SCOPE}: no samples")];
    }
    let work = || {
        stacks
            .iter()
            .filter(|s| s.frames.first().is_some_and(|(leaf, _)| !is_wait(leaf)))
    };
    let busy: u64 = work().map(|s| s.count).sum();
    let mut lines = vec![format!(
        "sampler: {SCOPE}: {total} samples, {busy} at work ({:.1}%), the others in a wait; {lost} samples with a new \
         stack did not fit; the shares of the lists are of the samples at work",
        busy as f64 * 100.0 / total as f64
    )];
    let [mut modules, mut excl, mut incl, mut outside]: [HashMap<String, u64>; 4] =
        Default::default();
    for s in work() {
        let (leaf, own) = &s.frames[0];
        *modules.entry(s.module.clone()).or_default() += s.count;
        *excl.entry(leaf.clone()).or_default() += s.count;
        for (i, (name, _)) in s.frames.iter().enumerate() {
            if !s.frames[..i].iter().any(|(before, _)| before == name) {
                *incl.entry(name.clone()).or_default() += s.count;
            }
        }
        if !own {
            let caller = s.frames[1..]
                .iter()
                .find(|(_, own)| *own)
                .map_or("(no function of the exe)", |(name, _)| name.as_str());
            *outside
                .entry(format!("{} <- {caller}", s.module))
                .or_default() += s.count;
        }
    }
    let top = |counts: HashMap<String, u64>, n: usize| {
        let mut rows: Vec<(String, u64)> = counts.into_iter().collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        rows.truncate(n);
        rows
    };
    let shown: Vec<String> = top(modules, 12)
        .iter()
        .map(|(name, count)| format!("{name} {:.1}%", *count as f64 * 100.0 / busy.max(1) as f64))
        .collect();
    lines.push(format!(
        "sampler: modules of the leaf, {SCOPE} ({busy} samples): {}",
        shown.join(", ")
    ));
    lines.extend(list_lines("excl", SCOPE, busy, &top(excl, TOP_REPLAY)));
    lines.extend(list_lines("incl", SCOPE, busy, &top(incl, TOP_REPLAY)));
    lines.extend(list_lines(
        "outside",
        SCOPE,
        busy,
        &top(outside, TOP_REPLAY),
    ));
    lines.extend(replay_caller_lines(work(), busy));
    lines
}

/// The functions whose callers the scope of the replay threads lists: what
/// allocates and copies, which a list by leaf or by function does not place.
/// Each is looked for as a part of a frame's name.
const REPLAY_CALLERS: &[&str] = &[
    "RawVecInner::finish_grow",
    "RtlAllocateHeap",
    "RtlFreeHeap",
    "memmove",
];

/// For each of [`REPLAY_CALLERS`], the [`CALLER_FRAMES`] frames above it in
/// the `stacks` at work that have it (above its run nearest the leaf), most
/// counted first. `busy`: the samples at work.
fn replay_caller_lines<'a>(
    stacks: impl Iterator<Item = &'a ReplayStack> + Clone,
    busy: u64,
) -> Vec<String> {
    const SCOPE: &str = "(replay threads)";
    let mut lines = Vec::new();
    for target in REPLAY_CALLERS {
        let mut total = 0;
        let mut paths: HashMap<String, u64> = HashMap::new();
        for s in stacks.clone() {
            let hit = |frame: &(String, bool)| frame.0.contains(target);
            let Some(first) = s.frames.iter().position(hit) else {
                continue;
            };
            total += s.count;
            let run = s.frames[first..].iter().take_while(|f| hit(f)).count();
            let above: Vec<String> = s.frames[first + run..]
                .iter()
                .take(CALLER_FRAMES)
                .map(|(name, _)| short(name))
                .collect();
            let path = if above.is_empty() {
                "<top of the stack>".to_owned()
            } else {
                above.join(" <- ")
            };
            *paths.entry(path).or_default() += s.count;
        }
        if total == 0 {
            continue;
        }
        let mut rows: Vec<(String, u64)> = paths.into_iter().collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        rows.truncate(TOP_PATHS);
        lines.push(format!(
            "sampler: callers of {target} {SCOPE}: {total} samples, {:.1}% of the {busy} at work",
            total as f64 * 100.0 / busy.max(1) as f64
        ));
        lines.extend(list_lines_to(
            &format!("callers of {target}"),
            SCOPE,
            total,
            &rows,
            MAX_PATH_SHOWN,
        ));
    }
    lines
}

/// The lines that open a report: totals, threads, phases.
fn summary_lines(stats: &Stats, seconds: f64, number: u64, period: Duration) -> Vec<String> {
    let per_sample_us = if stats.samples + stats.lost > 0 {
        stats.suspended as f64 / 1000.0 / (stats.samples + stats.lost) as f64
    } else {
        0.0
    };
    let part_us = |ns: u64| ns as f64 / 1000.0 / stats.samples.max(1) as f64;
    let mut lines = vec![
        format!(
            "sampler: report {number}: {} samples in {seconds:.1} s ({} lost), period {} us, \
             a sample took {per_sample_us:.0} us with its thread suspended",
            stats.samples,
            stats.lost,
            period.as_micros()
        ),
        format!(
            "sampler: parts of a sample while its thread was suspended: suspend and read of \
             the context {:.0} us, unwind {:.0} us, resume {:.0} us",
            part_us(stats.suspend_ns),
            part_us(stats.unwind_ns),
            part_us(stats.resume_ns)
        ),
        format!(
            "sampler: {} unique stacks in phases kept (limit {MAX_STACKS}), {} samples with a \
             new stack did not fit, {} samples were cut at {DEPTH} frames",
            stats.stacks.unique, stats.stacks.lost, stats.cut
        ),
    ];
    let known = NEXT.load(Relaxed).min(MAX_THREADS);
    let threads: Vec<String> = (0..known)
        .filter(|&i| stats.threads[i] > 0)
        .map(|i| {
            format!(
                "slot {i} tid {} ({}): {}",
                SLOTS[i].tid.load(Relaxed),
                kind_label(SLOTS[i].kind.load(Relaxed)),
                stats.threads[i]
            )
        })
        .collect();
    lines.push(format!(
        "sampler: samples by thread: {}",
        threads.join("; ")
    ));
    let mut phases: Vec<(u16, u64)> = stats.phases.iter().map(|(p, c)| (*p, *c)).collect();
    phases.sort_by_key(|&(p, c)| (std::cmp::Reverse(c), p));
    let phases: Vec<String> = phases
        .iter()
        .map(|&(p, c)| {
            format!(
                "{} {c} ({:.1}%)",
                phase_name(p),
                c as f64 * 100.0 / stats.registered.max(1) as f64
            )
        })
        .collect();
    lines.push(format!("sampler: samples by phase: {}", phases.join("; ")));
    lines
}

// ---------------------------------------------------------------------
// Call paths: from the unique stacks.
// ---------------------------------------------------------------------

/// The unique stacks with names. Frames are indexes into `names`.
struct NamedStacks {
    names: Vec<String>,
    /// The phase, the frames (the leaf first), and the samples.
    stacks: Vec<(u16, Vec<u32>, u64)>,
}

impl NamedStacks {
    /// Names the keys of `stacks` with `name`, and merges the stacks that have
    /// the same names in the same phase.
    fn build(stacks: &Stacks, name: &mut dyn FnMut(u64) -> String) -> NamedStacks {
        let mut names: Vec<String> = Vec::new();
        let mut ids: HashMap<String, u32> = HashMap::new();
        let mut by_key: HashMap<u64, u32> = HashMap::new();
        let mut merged: HashMap<(u16, Vec<u32>), u64> = HashMap::new();
        for (&phase, known) in &stacks.by_phase {
            for (keys, &count) in known {
                let frames: Vec<u32> = keys
                    .iter()
                    .map(|&key| {
                        *by_key.entry(key).or_insert_with(|| {
                            let text = name(key);
                            *ids.entry(text.clone()).or_insert_with(|| {
                                names.push(text);
                                (names.len() - 1) as u32
                            })
                        })
                    })
                    .collect();
                *merged.entry((phase, frames)).or_default() += count;
            }
        }
        let stacks = merged
            .into_iter()
            .map(|((phase, frames), count)| (phase, frames, count))
            .collect();
        NamedStacks { names, stacks }
    }

    /// The samples of the stacks that `scope` accepts.
    fn samples(&self, scope: &dyn Fn(u16) -> bool) -> u64 {
        self.stacks
            .iter()
            .filter(|(phase, _, _)| scope(*phase))
            .map(|(_, _, count)| count)
            .sum()
    }

    /// Per name: whether `matches` accepts it.
    fn flags(&self, matches: &dyn Fn(&str) -> bool) -> Vec<bool> {
        self.names.iter().map(|n| matches(n)).collect()
    }
}

/// Whether `name` has `target` as a whole path: it is not the end of a longer
/// word, and a path, `+offset` or a generic list or the end follows it.
fn has_function(name: &str, target: &str) -> bool {
    name.match_indices(target).any(|(at, _)| {
        let before = name[..at].chars().next_back();
        let after = &name[at + target.len()..];
        before.is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
            && (after.is_empty()
                || after.starts_with("::")
                || after.starts_with('+')
                || after.starts_with('<'))
    })
}

/// The name of a frame as a path shows it.
fn short(name: &str) -> String {
    if name.chars().count() > PATH_FRAME_SHOWN {
        name.chars()
            .take(PATH_FRAME_SHOWN)
            .chain("...".chars())
            .collect()
    } else {
        name.to_owned()
    }
}

/// The paths above the stacks that have a frame that `matches`. Per sample the
/// target is the run of frames that match, starting at the first (the one
/// nearest the leaf): the path is the `up` frames above the run. Returns the
/// samples with a target, and the paths, most counted first.
fn caller_paths(
    ns: &NamedStacks,
    scope: &dyn Fn(u16) -> bool,
    matches: &dyn Fn(&str) -> bool,
    up: usize,
) -> (u64, Vec<(String, u64)>) {
    let hit = ns.flags(matches);
    let is_hit = |id: u32| hit.get(id as usize).copied().unwrap_or(false);
    let mut total = 0;
    let mut paths: HashMap<&[u32], u64> = HashMap::new();
    for (phase, frames, count) in &ns.stacks {
        if !scope(*phase) {
            continue;
        }
        let Some(first) = frames.iter().position(|&f| is_hit(f)) else {
            continue;
        };
        total += count;
        let run = frames[first..].iter().take_while(|&&f| is_hit(f)).count();
        let above = &frames[first + run..];
        *paths.entry(&above[..above.len().min(up)]).or_default() += count;
    }
    let mut rows: Vec<(String, u64)> = paths
        .into_iter()
        .map(|(path, count)| {
            let text = if path.is_empty() {
                "<top of the stack>".to_owned()
            } else {
                path.iter()
                    .map(|&f| short(&ns.names[f as usize]))
                    .collect::<Vec<_>>()
                    .join(" <- ")
            };
            (text, count)
        })
        .collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    (total, rows)
}

/// The direct callees of the functions that `matches`: per sample, the frame
/// right below the run of frames that match (the run starts at the one
/// nearest the leaf), or `<self>` when the run has the leaf. Returns the
/// samples with the function in the stack (once each), and the callees, most
/// counted first.
fn callees(
    ns: &NamedStacks,
    scope: &dyn Fn(u16) -> bool,
    matches: &dyn Fn(&str) -> bool,
) -> (u64, Vec<(String, u64)>) {
    let hit = ns.flags(matches);
    let is_hit = |id: u32| hit.get(id as usize).copied().unwrap_or(false);
    let mut total = 0;
    let mut below: HashMap<String, u64> = HashMap::new();
    for (phase, frames, count) in &ns.stacks {
        if !scope(*phase) {
            continue;
        }
        let Some(first) = frames.iter().position(|&f| is_hit(f)) else {
            continue;
        };
        total += count;
        let callee = match first.checked_sub(1) {
            None => "<self>".to_owned(),
            Some(i) => ns.names[frames[i] as usize].clone(),
        };
        *below.entry(callee).or_default() += count;
    }
    let mut rows: Vec<(String, u64)> = below.into_iter().collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    (total, rows)
}

/// The lines for the call paths: for each scope, the callers of each of
/// [`CALLER_TARGETS`] and the callees of each of [`CALLEE_TARGETS`] that has
/// samples.
fn path_lines(ns: &NamedStacks) -> Vec<String> {
    let in_phases = |phase: u16| phase != NO_PHASE;
    let lighting = |phase: u16| phase == LIGHTING;
    let phase_one = format!("phase {LIGHTING}");
    let scopes: [(&str, &dyn Fn(u16) -> bool); 2] =
        [("in phases", &in_phases), (&phase_one, &lighting)];
    let mut lines = Vec::new();
    for (label, scope) in scopes {
        let scope_total = ns.samples(scope);
        if scope_total == 0 {
            lines.push(format!("sampler: call paths ({label}): no samples"));
            continue;
        }
        let share = |n: u64| n as f64 * 100.0 / scope_total as f64;
        for target in CALLER_TARGETS {
            let (total, mut rows) = caller_paths(ns, scope, &|n| n.contains(target), CALLER_FRAMES);
            if total == 0 {
                continue;
            }
            lines.push(format!(
                "sampler: callers of {target} ({label}): {total} samples, {:.1}% of the \
                 {scope_total} of the scope",
                share(total)
            ));
            rows.truncate(TOP_PATHS);
            lines.extend(list_lines_to(
                &format!("callers of {target}"),
                &format!("({label})"),
                total,
                &rows,
                MAX_PATH_SHOWN,
            ));
        }
        for target in CALLEE_TARGETS {
            let (total, mut rows) = callees(ns, scope, &|n| has_function(n, target));
            if total == 0 {
                continue;
            }
            lines.push(format!(
                "sampler: callees of {target} ({label}): {total} samples, {:.1}% of the \
                 {scope_total} of the scope",
                share(total)
            ));
            rows.truncate(TOP_CALLEES);
            lines.extend(list_lines(
                &format!("callees of {target}"),
                &format!("({label})"),
                total,
                &rows,
            ));
        }
    }
    lines
}

/// Whether a leaf with this name is a wait (the thread is idle in it).
fn is_wait(name: &str) -> bool {
    WAIT_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// What the report knows of one thread of `SIMONE_SAMPLE_ALL`, apart from its samples.
struct ThreadRow {
    tid: u32,
    /// The thread's description (may be empty), and its start address.
    description: String,
    start: u64,
    /// What it registered for, if it did (`KIND_*`).
    kind: u8,
    /// Its CPU time in the span, in 100 ns units.
    cpu: u64,
}

/// The threads of a report.
struct ThreadReport {
    rows: Vec<ThreadRow>,
    alive: usize,
    /// Threads that could not be opened, and threads past [`MAX_TARGETS`].
    unopened: usize,
    over: u64,
}

/// `name` cut to `shown` characters.
fn cut(name: &str, shown: usize) -> String {
    if name.chars().count() > shown {
        name.chars().take(shown).chain("...".chars()).collect()
    } else {
        name.to_owned()
    }
}

/// The base of the image that holds `address` (by its unwind data, which the
/// title's image has, else the module list), or 0.
fn image_of(address: u64) -> usize {
    let mut image = 0u64;
    // SAFETY: looks up the table entry that covers `address`, if any.
    let entry = unsafe { RtlLookupFunctionEntry(address, &mut image, null_mut()) };
    if entry.is_null() {
        module_of(address)
    } else {
        image as usize
    }
}

/// The lines `threads by cpu`: the threads with the most CPU time first.
fn thread_lines(
    stats: &Stats,
    threads: &ThreadReport,
    seconds: f64,
    frames: &Frames,
    names: &mut Names,
) -> Vec<String> {
    let seconds = seconds.max(0.001);
    // 100 ns units to milliseconds in each second of the span.
    let cpu_of = |row: &ThreadRow| row.cpu as f64 / 10_000.0 / seconds;
    let samples_of = |row: &ThreadRow| stats.per_thread.get(&row.tid).map_or(0, |acc| acc.samples);
    let mut order: Vec<&ThreadRow> = threads.rows.iter().collect();
    order.sort_by(|a, b| {
        b.cpu
            .cmp(&a.cpu)
            .then_with(|| samples_of(b).cmp(&samples_of(a)))
            .then_with(|| a.tid.cmp(&b.tid))
    });
    let total: f64 = threads.rows.iter().map(cpu_of).sum();
    let mut lines = vec![format!(
        "sampler: threads by cpu: {} threads in the span ({} alive, {} not opened, {} past the \
         limit of {MAX_TARGETS}), cpu of all {total:.0} ms/s = {:.2} cores, {} samples",
        threads.rows.len(),
        threads.alive,
        threads.unopened,
        threads.over,
        total / 1000.0,
        stats.samples
    )];
    let module_of_key = |key: u64| frames.module_of.get(&key).copied().unwrap_or(0);
    for (rank, row) in order.iter().take(TOP_THREADS).enumerate() {
        let name = if row.description.is_empty() {
            names.function(row.start, image_of(row.start))
        } else {
            row.description.clone()
        };
        let kind = match kind_label(row.kind) {
            k if k.is_empty() => String::new(),
            k => format!(" [{k}]"),
        };
        let acc = stats.per_thread.get(&row.tid);
        let samples = acc.map_or(0, |a| a.samples);
        let (busy, leaves, modules) = match acc {
            Some(acc) if acc.samples > 0 => {
                let idle: u64 = acc
                    .excl
                    .iter()
                    .filter(|&(&key, _)| is_wait(&names.function(key, module_of_key(key))))
                    .map(|(_, count)| *count)
                    .sum();
                let share = |n: u64| n as f64 * 100.0 / acc.samples as f64;
                let busy = format!("{:>5.1}%", share(acc.samples - idle));
                let leaves = top_named(&acc.excl, THREAD_LEAVES, &mut |key| {
                    names.function(key, module_of_key(key))
                })
                .iter()
                .map(|(name, count)| format!("{} {:.0}%", cut(name, LEAF_SHOWN), share(*count)))
                .collect::<Vec<_>>()
                .join(", ");
                let mut merged: HashMap<String, u64> = HashMap::new();
                for (&module, &count) in &acc.modules {
                    *merged.entry(names.module(module)).or_default() += count;
                }
                let mut merged: Vec<(String, u64)> = merged.into_iter().collect();
                merged.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                let modules = merged
                    .iter()
                    .take(THREAD_MODULES)
                    .map(|(name, count)| format!("{name} {:.0}%", share(*count)))
                    .collect::<Vec<_>>()
                    .join(", ");
                (busy, leaves, modules)
            }
            _ => ("   n/a".to_owned(), "no samples".to_owned(), String::new()),
        };
        lines.push(format!(
            "sampler: threads by cpu {:>2}  {:>8.1} ms/s  busy {busy}  samples {samples:>5}  \
             tid {:>5}  {}{kind}  leaves: {leaves}  modules: {modules}",
            rank + 1,
            cpu_of(row),
            row.tid,
            cut(&name, MAX_SHOWN)
        ));
    }
    if order.len() > TOP_THREADS {
        let rest: f64 = order[TOP_THREADS..].iter().map(|r| cpu_of(r)).sum();
        lines.push(format!(
            "sampler: threads by cpu: {} more threads, {rest:.1} ms/s together",
            order.len() - TOP_THREADS
        ));
    }
    lines
}

/// Writes one report to the log. `threads` is there with `SIMONE_SAMPLE_ALL`.
fn report(
    stats: &Stats,
    frames: &Frames,
    names: &mut Names,
    threads: Option<&ThreadReport>,
    seconds: f64,
    number: u64,
    period: Duration,
) {
    names.prepare();
    for line in summary_lines(stats, seconds, number, period) {
        tracing::info!("{line}");
    }
    if let Some(threads) = threads {
        for line in thread_lines(stats, threads, seconds, frames, names) {
            tracing::info!("{line}");
        }
        for line in profile_lines("all threads", &stats.every, names, frames) {
            tracing::info!("{line}");
        }
    }
    for line in profile_lines("in phases", &stats.in_phases, names, frames) {
        tracing::info!("{line}");
    }
    for line in profile_lines("all phases", &stats.all, names, frames) {
        tracing::info!("{line}");
    }
    if !stats.replay.stacks.is_empty() {
        // SAFETY: asks for the base of the exe itself.
        let own = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        let module_of = |key: u64| frames.module_of.get(&key).copied().unwrap_or(0);
        let named: Vec<ReplayStack> = stats
            .replay
            .stacks
            .iter()
            .map(|(keys, &count)| ReplayStack {
                frames: keys
                    .iter()
                    .map(|&key| {
                        let module = module_of(key);
                        let name = names.function(key, module);
                        (
                            shown_name(&name, &names.module(module), module == own),
                            module == own,
                        )
                    })
                    .collect(),
                module: names.module(keys.first().map_or(0, |&key| module_of(key))),
                count,
            })
            .collect();
        for line in replay_lines(&named, stats.replay.lost) {
            tracing::info!("{line}");
        }
    }
    let scope = format!("phase {LIGHTING}");
    for line in profile_lines(&scope, &stats.lighting, names, frames) {
        tracing::info!("{line}");
    }
    for (id, profile) in &stats.watched {
        let scope = format!("in phase {id}");
        for line in profile_lines_top(&scope, profile, names, frames, TOP_PHASE) {
            tracing::info!("{line}");
        }
    }
    let module_of = |key: u64| frames.module_of.get(&key).copied().unwrap_or(0);
    let named = NamedStacks::build(&stats.stacks, &mut |key| {
        names.function(key, module_of(key))
    });
    for line in path_lines(&named) {
        tracing::info!("{line}");
    }
}

// ---------------------------------------------------------------------
// Every thread of the process (`SIMONE_SAMPLE_ALL`).
// ---------------------------------------------------------------------

type NtQueryInformationThreadFn =
    unsafe extern "system" fn(HANDLE, u32, *mut c_void, u32, *mut u32) -> i32;

/// `THREAD_BASIC_INFORMATION` (class 0 of `NtQueryInformationThread`).
#[repr(C)]
#[derive(Default)]
struct ThreadBasicInformation {
    exit_status: i32,
    teb: usize,
    process_id: usize,
    thread_id: usize,
    affinity_mask: usize,
    priority: i32,
    base_priority: i32,
}

/// `ThreadQuerySetWin32StartAddress`.
const THREAD_START_ADDRESS: u32 = 9;

fn nt_query_information_thread() -> Option<NtQueryInformationThreadFn> {
    let name: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
    // SAFETY: ntdll is in every process; a lookup by name.
    let found = unsafe {
        let ntdll = GetModuleHandleW(name.as_ptr());
        if ntdll.is_null() {
            return None;
        }
        GetProcAddress(ntdll, c"NtQueryInformationThread".as_ptr().cast())?
    };
    type Raw = unsafe extern "system" fn() -> isize;
    // SAFETY: the export has the signature that the type names (winternl.h).
    Some(unsafe { std::mem::transmute::<Raw, NtQueryInformationThreadFn>(found) })
}

/// One thread of the process that the sampler takes.
struct Target {
    tid: u32,
    /// Opened by the sampler (it closes it).
    handle: HANDLE,
    /// The address of the thread's TEB.
    teb: usize,
    /// The registered slot of the thread, once it has one.
    slot: Option<usize>,
    description: String,
    start: u64,
    alive: bool,
    /// The thread's CPU time (kernel and user, 100 ns units) at the start of
    /// the span and at the last read.
    base_cpu: u64,
    last_cpu: u64,
}

impl Target {
    /// Reads the thread's CPU time. The handle stays good after the thread ended.
    fn read_times(&mut self) {
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: writes four `FILETIME`s of locals; the handle has the query right.
        let read = unsafe {
            GetThreadTimes(
                self.handle,
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        };
        if read != 0 {
            let value =
                |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
            self.last_cpu = value(kernel) + value(user);
        }
    }

    /// The thread's description, if it has one.
    fn read_description(&mut self) {
        let mut text: *mut u16 = null_mut();
        // SAFETY: gives a buffer that the system allocated (`LocalFree`).
        let made = unsafe { GetThreadDescription(self.handle, &mut text) };
        if made < 0 || text.is_null() {
            return;
        }
        // SAFETY: the buffer is a zero-terminated string; it is freed once.
        unsafe {
            let mut len = 0;
            while text.add(len).read() != 0 {
                len += 1;
            }
            self.description = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
        }
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        // SAFETY: the handle was opened for this target and is closed once.
        unsafe { CloseHandle(self.handle) };
    }
}

/// The threads that the sampler takes, with `SIMONE_SAMPLE_ALL`. The table is
/// made at its full size at start: no growth while a thread is suspended.
struct Targets {
    list: Vec<Target>,
    /// Ids that could not be opened (they are not tried again while they live).
    unopenable: Vec<u32>,
    /// The ids that the last look found.
    seen: Vec<u32>,
    /// Threads that came when the table was full.
    over: u64,
    own: u32,
    query: Option<NtQueryInformationThreadFn>,
    /// The first look: its threads have run since before the span began.
    first: bool,
}

impl Targets {
    fn new() -> Targets {
        Targets {
            list: Vec::with_capacity(MAX_TARGETS),
            unopenable: Vec::with_capacity(MAX_TARGETS),
            seen: Vec::with_capacity(4 * MAX_TARGETS),
            over: 0,
            // SAFETY: a plain query of this thread's id (the sampler's).
            own: unsafe { GetCurrentThreadId() },
            query: nt_query_information_thread(),
            first: true,
        }
    }

    /// The ids of the process's threads, into `seen` (sorted).
    fn list_threads(&mut self) -> bool {
        self.seen.clear();
        // SAFETY: a snapshot of the system's threads; closed below.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
            return false;
        }
        // SAFETY: a plain query of this process's id.
        let pid = unsafe { GetCurrentProcessId() };
        let mut entry = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        // SAFETY: `entry` has its size set; the snapshot is a thread snapshot.
        let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                self.seen.push(entry.th32ThreadID);
            }
            // SAFETY: as above.
            more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
        }
        // SAFETY: closes the snapshot made above.
        unsafe { CloseHandle(snapshot) };
        self.seen.sort_unstable();
        true
    }

    /// Opens the thread `tid`. `None` when it ended or is not to be had.
    fn open(&mut self, tid: u32) -> Option<Target> {
        let rights = THREAD_SUSPEND_RESUME
            | THREAD_GET_CONTEXT
            | THREAD_QUERY_INFORMATION
            | THREAD_QUERY_LIMITED_INFORMATION;
        // SAFETY: opens a thread of this process by id.
        let mut handle = unsafe { OpenThread(rights, 0, tid) };
        if handle.is_null() {
            // SAFETY: as above, without the full query right.
            handle = unsafe {
                OpenThread(
                    THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION,
                    0,
                    tid,
                )
            };
        }
        if handle.is_null() {
            return None;
        }
        let query = self.query;
        let ask = |class: u32, out: *mut c_void, size: usize| -> bool {
            // SAFETY: `out` points at `size` bytes of a local.
            query.is_some_and(|q| unsafe { q(handle, class, out, size as u32, null_mut()) } >= 0)
        };
        let mut info = ThreadBasicInformation::default();
        let mut start = 0usize;
        let have_teb = ask(
            0,
            (&mut info as *mut ThreadBasicInformation).cast(),
            std::mem::size_of::<ThreadBasicInformation>(),
        ) && info.teb != 0;
        if !have_teb {
            // SAFETY: closes the handle opened above.
            unsafe { CloseHandle(handle) };
            return None;
        }
        ask(
            THREAD_START_ADDRESS,
            (&mut start as *mut usize).cast(),
            std::mem::size_of::<usize>(),
        );
        let mut target = Target {
            tid,
            handle,
            teb: info.teb,
            slot: None,
            description: String::new(),
            start: start as u64,
            alive: true,
            base_cpu: 0,
            last_cpu: 0,
        };
        target.read_description();
        if self.first {
            target.read_times();
            target.base_cpu = target.last_cpu;
        }
        Some(target)
    }

    /// Looks at the process's threads: opens the new ones, notes the ones that
    /// ended, finds the slot of the registered ones, and asks again for the
    /// description of those that have none yet.
    fn refresh(&mut self) {
        if !self.list_threads() {
            return;
        }
        for target in &mut self.list {
            if target.alive && self.seen.binary_search(&target.tid).is_err() {
                target.read_times();
                target.alive = false;
            }
        }
        let seen = std::mem::take(&mut self.seen);
        self.unopenable
            .retain(|tid| seen.binary_search(tid).is_ok());
        for &tid in &seen {
            if tid == self.own
                || self.list.iter().any(|t| t.tid == tid && t.alive)
                || self.unopenable.contains(&tid)
            {
                continue;
            }
            if self.list.len() >= MAX_TARGETS {
                self.over += 1;
                continue;
            }
            match self.open(tid) {
                Some(target) => self.list.push(target),
                None => self.unopenable.push(tid),
            }
        }
        self.seen = seen;
        self.first = false;
        let known = NEXT.load(Relaxed).min(MAX_THREADS);
        for target in self.list.iter_mut().filter(|t| t.alive) {
            if target.slot.is_none() {
                target.slot = SLOTS
                    .iter()
                    .take(known)
                    .position(|s| s.handle.load(Acquire) != 0 && s.tid.load(Relaxed) == target.tid);
            }
            if target.description.is_empty() {
                target.read_description();
            }
        }
    }

    /// The report's view of the threads, with their CPU time read now.
    fn rows(&mut self) -> ThreadReport {
        let known = NEXT.load(Relaxed).min(MAX_THREADS);
        let mut rows = Vec::with_capacity(self.list.len());
        for target in &mut self.list {
            if target.alive {
                target.read_times();
            }
            let kind = target
                .slot
                .filter(|&s| s < known)
                .map_or(0, |s| SLOTS[s].kind.load(Relaxed));
            rows.push(ThreadRow {
                tid: target.tid,
                description: target.description.clone(),
                start: target.start,
                kind,
                cpu: target.last_cpu.saturating_sub(target.base_cpu),
            });
        }
        ThreadReport {
            rows,
            alive: self.list.iter().filter(|t| t.alive).count(),
            unopened: self.unopenable.len(),
            over: self.over,
        }
    }

    /// A new span begins: the CPU time counts from now, the threads that ended
    /// are dropped.
    fn rebase(&mut self) {
        self.list.retain(|t| t.alive);
        for target in &mut self.list {
            target.read_times();
            target.base_cpu = target.last_cpu;
        }
        self.over = 0;
    }
}

// ---------------------------------------------------------------------
// The sampler thread.
// ---------------------------------------------------------------------

/// One pass: a sample of each registered thread.
fn pass(stats: &mut Stats, frames: &mut Frames, context: &mut Aligned16, rips: &mut [u64; DEPTH]) {
    let known = NEXT.load(Relaxed).min(MAX_THREADS);
    for (i, slot) in SLOTS.iter().enumerate().take(known) {
        if slot.handle.load(Acquire) == 0 {
            continue;
        }
        let since = Instant::now();
        let sampled = sample_slot(slot, context, rips);
        stats.suspended += since.elapsed().as_nanos() as u64;
        match sampled {
            Some(Sampled {
                depth,
                phase,
                suspend_ns,
                unwind_ns,
                resume_ns,
            }) => {
                stats.suspend_ns += suspend_ns;
                stats.unwind_ns += unwind_ns;
                stats.resume_ns += resume_ns;
                frames.add(
                    stats,
                    Some(i),
                    slot.tid.load(Relaxed),
                    phase,
                    &rips[..depth.min(DEPTH)],
                )
            }
            None => stats.lost += 1,
        }
    }
}

/// One pass with `SIMONE_SAMPLE_ALL`: a sample of each thread of `targets`, the
/// stops spread over one `period` (a thread is sampled at most once in it).
fn pass_all(
    stats: &mut Stats,
    frames: &mut Frames,
    targets: &Targets,
    context: &mut Aligned16,
    rips: &mut [u64; DEPTH],
    period: Duration,
) {
    let known = NEXT.load(Relaxed).min(MAX_THREADS);
    let count = targets.list.iter().filter(|t| t.alive).count().max(1) as u32;
    let began = Instant::now();
    for (k, target) in targets.list.iter().filter(|t| t.alive).enumerate() {
        // The sleep is coarse (about a millisecond): short waits are skipped,
        // and the stops of a few threads come together.
        let due = began + period * k as u32 / count;
        let now = Instant::now();
        if due > now + Duration::from_micros(500) {
            std::thread::sleep(due - now);
        }
        let slot = target.slot.filter(|&s| s < known);
        let phase = slot.map(|s| &SLOTS[s].phase);
        let since = Instant::now();
        let sampled = sample_thread(target.handle, Bounds::Teb(target.teb), phase, context, rips);
        stats.suspended += since.elapsed().as_nanos() as u64;
        match sampled {
            Some(Sampled {
                depth,
                phase,
                suspend_ns,
                unwind_ns,
                resume_ns,
            }) => {
                stats.suspend_ns += suspend_ns;
                stats.unwind_ns += unwind_ns;
                stats.resume_ns += resume_ns;
                frames.add(stats, slot, target.tid, phase, &rips[..depth.min(DEPTH)])
            }
            None => stats.lost += 1,
        }
    }
}

fn run() {
    // SAFETY: lets the sampler keep its time when the sampled threads use every
    // processor.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
    let period = period();
    let mut stats = Stats::new();
    let mut frames = Frames::default();
    let mut names = Names::new();
    let mut context = Aligned16::zeroed();
    let mut rips = [0u64; DEPTH];
    let mut targets = all().then(Targets::new);
    let mut refreshed: Option<Instant> = None;
    let mut number = 0;
    let mut began = Instant::now();
    let mut next = began + period;
    loop {
        // (`sleep` waits on a high-resolution timer on Windows 10 1803 and later.)
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        }
        match targets.as_mut() {
            Some(targets) => {
                if refreshed.is_none_or(|at| at.elapsed() >= REFRESH_EVERY) {
                    targets.refresh();
                    refreshed = Some(Instant::now());
                }
                pass_all(
                    &mut stats,
                    &mut frames,
                    targets,
                    &mut context,
                    &mut rips,
                    period,
                );
            }
            None => pass(&mut stats, &mut frames, &mut context, &mut rips),
        }
        let now = Instant::now();
        next = (next + period).max(now);
        if now - began >= REPORT_EVERY {
            number += 1;
            let threads = targets.as_mut().map(Targets::rows);
            report(
                &stats,
                &frames,
                &mut names,
                threads.as_ref(),
                (now - began).as_secs_f64(),
                number,
                period,
            );
            stats = Stats::new();
            if let Some(targets) = targets.as_mut() {
                targets.rebase();
            }
            began = Instant::now();
            next = began + period;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn rust_names_are_demangled() {
        assert_eq!(
            demangle("_ZN4core3ptr13drop_in_place17h0123456789abcdefE"),
            "core::ptr::drop_in_place"
        );
        assert_eq!(
            demangle("_ZN5alloc3vec16Vec$LT$T$C$A$GT$4push17hfedcba9876543210E"),
            "alloc::vec::Vec<T,A>::push"
        );
        // Not Rust, or not whole: returned as it is.
        assert_eq!(demangle("RtlUserThreadStart"), "RtlUserThreadStart");
        assert_eq!(demangle("_ZN4core3p"), "_ZN4core3p");
        assert_eq!(demangle("simone_gpu::draw::go"), "simone_gpu::draw::go");
    }

    #[test]
    fn a_sample_counts_its_leaf_once_and_each_function_of_its_stack_once() {
        let mut p = Profile::default();
        // leaf 1, called by 2, called by 3, called by 2 again (recursion).
        p.add(&[1, 2, 3, 2], 7);
        p.add(&[2, 3], 7);
        p.add(&[], 7);
        assert_eq!(p.samples, 2);
        assert_eq!(p.excl.get(&1), Some(&1));
        assert_eq!(p.excl.get(&2), Some(&1));
        assert_eq!(p.incl.get(&1), Some(&1));
        assert_eq!(p.incl.get(&2), Some(&2));
        assert_eq!(p.incl.get(&3), Some(&2));
        assert_eq!(p.modules.get(&7), Some(&2));
    }

    #[test]
    fn keys_with_one_name_are_merged_and_the_list_is_ordered() {
        let counts: HashMap<u64, u64> = [(10, 5), (11, 4), (20, 6), (30, 1)].into_iter().collect();
        let mut name = |key: u64| match key {
            10 | 11 => "split".to_owned(),
            20 => "whole".to_owned(),
            _ => "rare".to_owned(),
        };
        let top = top_named(&counts, 2, &mut name);
        assert_eq!(top, vec![("split".to_owned(), 9), ("whole".to_owned(), 6)]);
        let lines = list_lines("excl", "all phases", 20, &top);
        assert_eq!(
            lines[0],
            "sampler: excl all phases  1   45.0%       9  split"
        );
        assert_eq!(
            lines[1],
            "sampler: excl all phases  2   30.0%       6  whole"
        );
    }

    /// Fake names for keys: the key is the position in the list.
    const FAKE: &[&str] = &[
        "NtWaitForAlertByThreadId",                            // 0
        "WaitOnAddress",                                       // 1
        "std::sys::sync::mutex::futex::Mutex::lock_contended", // 2
        "simone_gpu::a",                                         // 3
        "simone_gpu::b",                                         // 4
        "simone_gpu::c",                                         // 5
        "simone_gpu::d",                                         // 6
        "simone_gpu::e",                                         // 7
        "simone_gpu::f",                                         // 8
        "simone_gpu::draw::State::bind",                         // 9
        "simone_gpu::draw::State::bind::{{closure}}",            // 10
        "simone_gpu::draw::State::bind_all",                     // 11
        "hash",                                                // 12
        "title+0x10",                                          // 13
        "SleepEx",                                             // 14
        "Sleep",                                               // 15
    ];

    fn fake_stacks(rows: &[(u16, &[u64], u64)], limit: usize) -> Stacks {
        let mut stacks = Stacks::new(limit);
        for &(phase, keys, count) in rows {
            for _ in 0..count {
                stacks.add(phase, keys);
            }
        }
        stacks
    }

    fn fake_named(stacks: &Stacks) -> NamedStacks {
        NamedStacks::build(stacks, &mut |key| FAKE[key as usize].to_owned())
    }

    #[test]
    fn stacks_are_counted_by_phase_and_the_table_is_bounded() {
        let stacks = fake_stacks(
            &[
                (1, &[0, 1, 2], 3),
                (2, &[0, 1, 2], 2),
                (1, &[3, 4], 1),
                // Past the limit of 3 unique stacks: lost, each sample.
                (1, &[5, 6], 2),
                // A known stack still counts when the table is full.
                (1, &[3, 4], 4),
            ],
            3,
        );
        assert_eq!(stacks.unique, 3);
        assert_eq!(stacks.lost, 2);
        assert_eq!(stacks.by_phase[&1][&[0u64, 1, 2][..]], 3);
        assert_eq!(stacks.by_phase[&2][&[0u64, 1, 2][..]], 2);
        assert_eq!(stacks.by_phase[&1][&[3u64, 4][..]], 5);
    }

    #[test]
    fn stacks_with_one_name_are_merged_when_named() {
        // Keys 12 and 13 have different names: two stacks. The same key twice
        // in a stack is one name twice.
        let stacks = fake_stacks(&[(1, &[12, 3], 2), (1, &[13, 3], 1), (1, &[3, 3], 1)], 100);
        let ns = fake_named(&stacks);
        assert_eq!(ns.stacks.len(), 3);
        assert_eq!(ns.samples(&|p| p == 1), 4);
        assert_eq!(ns.samples(&|p| p == 2), 0);
        let double = ns.stacks.iter().find(|(_, f, _)| f[0] == f[1]).unwrap();
        assert_eq!(double.2, 1);
    }

    #[test]
    fn callers_are_paths_above_the_target() {
        let stacks = fake_stacks(
            &[
                // wait <- WaitOnAddress <- lock_contended <- a <- b <- c <- d <- e
                (1, &[0, 1, 2, 3, 4, 5, 6, 7], 6),
                // one frame more above: the path stops at five frames.
                (1, &[0, 1, 2, 3, 4, 5, 6, 7, 8], 2),
                // another phase, a shorter path
                (2, &[0, 1, 2, 4], 3),
                // the target is the top of the stack
                (1, &[0, 1, 2], 1),
                // no target
                (1, &[12, 3], 9),
            ],
            100,
        );
        let ns = fake_named(&stacks);
        let target = |n: &str| n.contains("Mutex::lock_contended");
        let (total, rows) = caller_paths(&ns, &|p| p != NO_PHASE, &target, 5);
        assert_eq!(total, 12);
        // The two longer stacks share one path of five frames (the sixth is cut).
        assert_eq!(
            rows,
            vec![
                (
                    "simone_gpu::a <- simone_gpu::b <- simone_gpu::c <- simone_gpu::d <- simone_gpu::e"
                        .to_owned(),
                    8
                ),
                ("simone_gpu::b".to_owned(), 3),
                ("<top of the stack>".to_owned(), 1),
            ]
        );
        let (total, rows) = caller_paths(&ns, &|p| p == 2, &target, 5);
        assert_eq!(total, 3);
        assert_eq!(rows, vec![("simone_gpu::b".to_owned(), 3)]);
        let (total, rows) = caller_paths(&ns, &|p| p == 1, &|n| n == "WaitOnAddress", 1);
        assert_eq!(total, 9);
        assert_eq!(rows.iter().map(|r| r.1).sum::<u64>(), 9);
        let (none, rows) = caller_paths(&ns, &|_| true, &|n| n.contains("SwitchToThread"), 5);
        assert_eq!((none, rows.len()), (0, 0));
    }

    #[test]
    fn a_run_of_matching_frames_is_one_target() {
        // Sleep called SleepEx: the path starts above both.
        let stacks = fake_stacks(&[(1, &[0, 14, 15, 3, 4], 5), (1, &[14, 15], 2)], 100);
        let ns = fake_named(&stacks);
        let (total, rows) = caller_paths(&ns, &|_| true, &|n| n.contains("Sleep"), 5);
        assert_eq!(total, 7);
        assert_eq!(rows[0], ("simone_gpu::a <- simone_gpu::b".to_owned(), 5));
        assert_eq!(rows[1], ("<top of the stack>".to_owned(), 2));
    }

    #[test]
    fn callees_are_the_frames_below_the_target() {
        let stacks = fake_stacks(
            &[
                // hash called by bind, called by a
                (1, &[12, 9, 3], 4),
                // bind is the leaf
                (1, &[9, 3], 2),
                // the closure of bind is the leaf: still bind's own time
                (1, &[10, 9, 3], 1),
                // a callee of the closure counts as a callee of bind
                (1, &[13, 10, 9, 3], 3),
                // bind twice (recursion): once, and the callee of the first
                (1, &[12, 9, 4, 9, 3], 5),
                // a function with a longer name is not bind
                (1, &[12, 11, 3], 7),
                // another phase
                (2, &[13, 9, 3], 6),
            ],
            100,
        );
        let ns = fake_named(&stacks);
        let target = |n: &str| has_function(n, "simone_gpu::draw::State::bind");
        let (total, rows) = callees(&ns, &|p| p == 1, &target);
        assert_eq!(total, 15);
        assert_eq!(
            rows,
            vec![
                ("hash".to_owned(), 9),
                ("<self>".to_owned(), 3),
                ("title+0x10".to_owned(), 3),
            ]
        );
        let (total, _) = callees(&ns, &|_| true, &target);
        assert_eq!(total, 21);
    }

    #[test]
    fn a_target_matches_whole_paths() {
        let t = "simone_gpu::draw::State::bind";
        assert!(has_function("simone_gpu::draw::State::bind", t));
        assert!(has_function("simone_gpu::draw::State::bind+0x1c", t));
        assert!(has_function("simone_gpu::draw::State::bind::{{closure}}", t));
        assert!(has_function("simone_gpu::draw::State::bind<T>", t));
        assert!(!has_function("simone_gpu::draw::State::bind_all", t));
        assert!(!has_function("xsimone_gpu::draw::State::bind", t));
        assert!(!has_function("simone_gpu::draw::State::binder", t));
    }

    #[test]
    fn the_path_lines_have_the_scopes_and_skip_targets_without_samples() {
        let stacks = fake_stacks(
            &[
                (1, &[0, 1, 2, 12, 9, 3], 8),
                (2, &[0, 1, 2, 4, 9, 5], 2),
                (1, &[7], 1),
            ],
            100,
        );
        let lines = path_lines(&fake_named(&stacks));
        let text = lines.join("\n");
        assert!(lines.iter().all(|l| l.starts_with("sampler: ")), "{text}");
        assert!(
            text.contains("sampler: callers of Mutex::lock_contended (in phases): 10 samples"),
            "{text}"
        );
        assert!(
            text.contains("sampler: callers of Mutex::lock_contended (phase 1): 8 samples"),
            "{text}"
        );
        assert!(
            text.contains(
                "sampler: callers of NtWaitForAlertByThreadId (phase 1)  1  100.0%       8  \
                 WaitOnAddress <- std::sys::sync::mutex::futex::Mutex::lock_contended <- hash \
                 <- simone_gpu::draw::State::bind <- simone_gpu::a"
            ),
            "{text}"
        );
        assert!(
            text.contains("sampler: callees of simone_gpu::draw::State::bind (in phases): 10"),
            "{text}"
        );
        assert!(
            text.contains(
                "sampler: callees of simone_gpu::draw::State::bind (phase 1)  1  100.0%       8  hash"
            ),
            "{text}"
        );
        assert!(!text.contains("SwitchToThread"), "{text}");
        assert!(!text.contains("State::dispatch"), "{text}");
        let empty = path_lines(&fake_named(&Stacks::new(10)));
        assert_eq!(empty.len(), 2, "{empty:?}");
        assert!(empty[0].contains("no samples"));
    }

    /// What `enter` does with a name, without the thread and `SIMONE_SAMPLE`.
    fn name_phase(id: usize, name: &'static str) {
        NAMES[id].store(Box::into_raw(Box::new(name)), Release);
    }

    #[test]
    fn phases_are_named() {
        assert_eq!(phase_name(NO_PHASE), "outside any phase");
        assert_eq!(phase_name(200), "phase 200");
        name_phase(201, "phase 201: shadows");
        assert_eq!(phase_name(201), "phase 201: shadows");
        name_phase(202, "particles");
        assert_eq!(phase_name(202), "phase 202: particles");
        name_phase(203, "a phase");
        assert_eq!(phase_name(203), "phase 203");
        assert_eq!(kind_label(KIND_PHASE | KIND_PRESENT), "phase+present");
        assert_eq!(kind_label(KIND_REPLAY), "replay");
    }

    #[inline(never)]
    fn spin_here(stop: &AtomicBool) -> u64 {
        let mut x = 1u64;
        while !stop.load(Relaxed) {
            for _ in 0..1000 {
                x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
            }
        }
        x
    }

    #[test]
    fn a_spinning_thread_is_sampled_and_named() {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let slot = register_current(KIND_PHASE).expect("a slot");
                SLOTS[slot].phase.store(LIGHTING, Release);
                tx.send(slot).unwrap();
                spin_here(&stop)
            })
        };
        let slot = rx.recv().unwrap();
        let mut stats = Stats::new();
        let mut frames = Frames::default();
        let mut context = Aligned16::zeroed();
        let mut rips = [0u64; DEPTH];
        let mut deepest = 0;
        let end = Instant::now() + Duration::from_millis(300);
        while Instant::now() < end {
            if let Some(Sampled {
                depth,
                phase,
                suspend_ns,
                unwind_ns,
                resume_ns,
            }) = sample_slot(&SLOTS[slot], &mut context, &mut rips)
            {
                stats.suspend_ns += suspend_ns;
                stats.unwind_ns += unwind_ns;
                stats.resume_ns += resume_ns;
                deepest = deepest.max(depth);
                assert_eq!(phase, LIGHTING);
                frames.add(&mut stats, Some(slot), 0, phase, &rips[..depth]);
            } else {
                stats.lost += 1;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        stop.store(true, Relaxed);
        worker.join().unwrap();

        assert!(stats.samples >= 20, "{} samples", stats.samples);
        assert!(deepest >= 3, "the stack was {deepest} frames deep");
        assert_eq!(stats.lighting.samples, stats.samples);
        assert_eq!(stats.in_phases.samples, stats.samples);
        assert!(stats.unwind_ns > 0 && stats.suspend_ns > 0);
        assert!(stats.stacks.unique > 0 && stats.stacks.lost == 0);
        assert!(stats.stacks.by_phase.contains_key(&LIGHTING));

        let mut names = Names::new();
        names.prepare();
        let lines = profile_lines("phase 1", &stats.lighting, &mut names, &frames);
        let listing = lines.join("\n");
        let exe = std::env::current_exe().unwrap();
        let exe = exe.file_name().unwrap().to_string_lossy().into_owned();
        // With the `.pdb` beside the test exe the function has its name. Without
        // symbols the leaf is named by its module: the test exe.
        assert!(
            listing.contains("spin_here") || listing.contains(&exe),
            "neither the function nor the test exe is named:\n{listing}"
        );
        // (`cargo test -- --nocapture` shows the report as the log gets it.)
        eprintln!(
            "{}
{listing}",
            summary_lines(&stats, 0.3, 1, Duration::from_millis(1)).join(
                "
"
            )
        );
        // The function is in the stack of every sample (its leaf can be a helper
        // that a build without optimization does not inline: the range's `next`).
        let incl = lines
            .iter()
            .filter(|l| l.starts_with("sampler: incl"))
            .collect::<Vec<_>>();
        assert!(
            incl.iter()
                .any(|l| l.contains("spin_here") || l.contains(&exe)),
            "{incl:#?}"
        );
        assert!(
            listing.contains("sampler: modules of the leaf"),
            "{listing}"
        );
        // The summary names the thread and its phase.
        let summary = summary_lines(&stats, 0.3, 1, Duration::from_millis(1)).join("\n");
        assert!(summary.contains("(phase)"), "{summary}");
        assert!(summary.contains("phase 1"), "{summary}");
    }

    #[test]
    fn lists_of_phases_are_parsed() {
        assert_eq!(parse_phases("78,1"), vec![78, 1]);
        assert_eq!(
            parse_phases(" 78 , 1,78;5 x,999,-3,256,255"),
            vec![78, 1, 5, 255]
        );
        assert!(parse_phases("").is_empty());
    }

    #[test]
    fn waits_are_found_by_the_name_of_the_leaf() {
        assert!(is_wait("NtWaitForSingleObject+0x14"));
        assert!(is_wait("ZwWaitForAlertByThreadId"));
        assert!(is_wait("NtDelayExecution+0x14"));
        assert!(is_wait("WaitOnAddress"));
        assert!(!is_wait("SwitchToThread"));
        assert!(!is_wait("simone_gpu::draw::State::bind"));
        assert!(!is_wait("ntdll.dll+0x9c4f0"));
    }

    #[test]
    fn a_frame_of_another_module_with_no_name_counts_for_its_module() {
        assert_eq!(
            shown_name("nvwgf2umx.dll+0x1234", "nvwgf2umx.dll", false),
            "nvwgf2umx.dll"
        );
        assert_eq!(
            shown_name("simone.exe+0x1234", "simone.exe", true),
            "simone.exe+0x1234"
        );
        assert_eq!(
            shown_name("RtlAllocateHeap+0x1c", "ntdll.dll", false),
            "RtlAllocateHeap"
        );
        assert_eq!(
            shown_name("simone_gpu::draw::State::bind", "simone.exe", true),
            "simone_gpu::draw::State::bind"
        );
        assert_eq!(shown_name("title+0x10", "game.exe", false), "game.exe");
        // (Not an offset into a function: the name stays.)
        assert_eq!(shown_name("a+0xzz", "m.dll", false), "a+0xzz");
    }

    #[test]
    fn the_replay_stacks_keep_a_count_for_each_stack_up_to_their_limit() {
        let mut stacks = ReplayStacks::default();
        stacks.add(&[1, 2], 2);
        stacks.add(&[1, 2], 2);
        stacks.add(&[3], 2);
        stacks.add(&[4], 2);
        stacks.add(&[3], 2);
        assert_eq!(stacks.stacks[&[1u64, 2][..]], 2);
        assert_eq!(stacks.stacks[&[3u64][..]], 2);
        assert_eq!((stacks.stacks.len(), stacks.lost), (2, 1));
    }

    #[test]
    fn the_replay_scope_counts_the_work_and_names_who_called_out_of_the_exe() {
        let frame = |name: &str, own: bool| (name.to_owned(), own);
        let stacks = [
            ReplayStack {
                frames: vec![
                    frame("NtWaitForAlertByThreadId", false),
                    frame("pool::next", true),
                ],
                module: "ntdll.dll".to_owned(),
                count: 6,
            },
            ReplayStack {
                frames: vec![
                    frame("nvwgf2umx.dll", false),
                    frame("nvwgf2umx.dll", false),
                    frame("draw::bind", true),
                    frame("run_job", true),
                ],
                module: "nvwgf2umx.dll".to_owned(),
                count: 3,
            },
            ReplayStack {
                frames: vec![frame("draw::bind", true), frame("run_job", true)],
                module: "simone.exe".to_owned(),
                count: 1,
            },
        ];
        let text = replay_lines(&stacks, 2).join("\n");
        assert!(
            text.contains("sampler: replay threads: 10 samples, 4 at work (40.0%)"),
            "{text}"
        );
        assert!(
            text.contains("2 samples with a new stack did not fit"),
            "{text}"
        );
        assert!(text.contains("sampler: modules of the leaf, replay threads (4 samples): nvwgf2umx.dll 75.0%, simone.exe 25.0%"), "{text}");
        assert!(
            text.contains("sampler: excl replay threads  1   75.0%       3  nvwgf2umx.dll"),
            "{text}"
        );
        assert!(
            text.contains("sampler: excl replay threads  2   25.0%       1  draw::bind"),
            "{text}"
        );
        // In the stack once, however many of its frames a function has.
        assert!(
            text.contains("sampler: incl replay threads  1  100.0%       4  draw::bind"),
            "{text}"
        );
        assert!(
            text.contains("sampler: incl replay threads  3   75.0%       3  nvwgf2umx.dll"),
            "{text}"
        );
        assert!(
            text.contains(
                "sampler: outside replay threads  1   75.0%       3  nvwgf2umx.dll <- draw::bind"
            ),
            "{text}"
        );
        assert!(!text.contains("pool::next"), "{text}");
        assert_eq!(
            replay_lines(&[], 0),
            vec!["sampler: replay threads: no samples".to_owned()]
        );
    }

    #[test]
    fn the_replay_scope_names_who_allocates() {
        let frame = |name: &str| (name.to_owned(), true);
        let grow = |caller: &str, count| ReplayStack {
            frames: vec![
                frame("RtlAllocateHeap"),
                frame("alloc::raw_vec::RawVecInner::finish_grow<alloc::alloc::Global>"),
                frame("grow_one"),
                frame(caller),
                frame("run_job"),
            ],
            module: "ntdll.dll".to_owned(),
            count,
        };
        let stacks = [grow("draw::bind", 1), grow("draw::stage", 3)];
        let text = replay_lines(&stacks, 0).join("\n");
        assert!(
            text.contains(
                "sampler: callers of RawVecInner::finish_grow (replay threads): 4 samples, 100.0% of the 4 at work"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "sampler: callers of RawVecInner::finish_grow (replay threads)  1   75.0%       3  grow_one <- draw::stage <- run_job"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "sampler: callers of RtlAllocateHeap (replay threads)  2   25.0%       1  alloc::raw_vec::RawVecInner::finish_grow<alloc::alloc::Global> <- grow_one <- draw::bind <- run_job"
            ),
            "{text}"
        );
        assert!(!text.contains("callers of memmove"), "{text}");
    }

    #[test]
    fn a_watched_phase_gets_its_own_profile_and_other_threads_stay_out_of_the_phase_sums() {
        let mut stats = Stats::with(true, &[78, 1]);
        let mut frames = Frames::default();
        // Registered: two samples in phase 78, one in phase 1, one in none.
        frames.add(&mut stats, Some(0), 10, 78, &[0x1000, 0x2000]);
        frames.add(&mut stats, Some(0), 10, 78, &[0x1004, 0x2000]);
        frames.add(&mut stats, Some(0), 10, 1, &[0x3000]);
        frames.add(&mut stats, Some(0), 10, NO_PHASE, &[0x4000]);
        // Not registered: only the all-threads sums count it.
        frames.add(&mut stats, None, 11, NO_PHASE, &[0x5000, 0x2000]);
        assert_eq!(stats.samples, 5);
        assert_eq!(stats.registered, 4);
        assert_eq!(stats.all.samples, 4);
        assert_eq!(stats.in_phases.samples, 3);
        assert_eq!(stats.phases.values().sum::<u64>(), 4);
        assert_eq!(stats.watched[0].0, 78);
        assert_eq!(stats.watched[0].1.samples, 2);
        assert_eq!(stats.watched[1].1.samples, 1);
        assert_eq!(stats.every.samples, 5);
        assert_eq!(stats.per_thread[&10].samples, 4);
        assert_eq!(stats.per_thread[&11].samples, 1);
        // Without `track` the per-thread sums stay empty.
        let mut plain = Stats::with(false, &[]);
        frames.add(&mut plain, Some(0), 10, 78, &[0x1000]);
        assert_eq!(plain.every.samples + plain.per_thread.len() as u64, 0);
        assert!(plain.watched.is_empty());

        let mut names = Names::new();
        let lines = profile_lines_top("in phase 78", &stats.watched[0].1, &mut names, &frames, 30);
        let text = lines.join("\n");
        assert!(
            text.contains("sampler: modules of the leaf, in phase 78 (2 samples)"),
            "{text}"
        );
        assert!(text.contains("sampler: excl in phase 78"), "{text}");
        assert!(text.contains("sampler: incl in phase 78"), "{text}");
        let none = profile_lines_top("in phase 5", &Profile::default(), &mut names, &frames, 30);
        assert_eq!(none, vec!["sampler: in phase 5: no samples".to_owned()]);
    }

    #[test]
    fn threads_are_listed_by_cpu_with_their_idle_share_and_the_list_is_capped() {
        let mut stats = Stats::with(true, &[]);
        let mut acc = ThreadAcc {
            samples: 10,
            ..Default::default()
        };
        acc.excl.insert(100, 8);
        acc.excl.insert(200, 2);
        acc.modules.insert(0, 10);
        stats.per_thread.insert(1, acc);
        stats.samples = 10;
        let mut names = Names::new();
        names
            .by_key
            .insert(100, "NtWaitForSingleObject+0x14".to_owned());
        names.by_key.insert(200, "simone_gpu::x".to_owned());
        let row = |tid: u32, cpu: u64, description: &str| ThreadRow {
            tid,
            description: description.to_owned(),
            start: 0,
            kind: 0,
            cpu,
        };
        let report = ThreadReport {
            rows: vec![row(1, 5_000_000, "idler"), row(2, 20_000_000, "busy-one")],
            alive: 2,
            unopened: 0,
            over: 0,
        };
        let lines = thread_lines(&stats, &report, 1.0, &Frames::default(), &mut names);
        assert_eq!(lines.len(), 3, "{lines:#?}");
        assert!(lines[0].contains("2 threads in the span"), "{}", lines[0]);
        assert!(lines[0].contains("2500 ms/s = 2.50 cores"), "{}", lines[0]);
        // Most CPU first; no samples: n/a.
        assert!(lines[1].contains("tid     2  busy-one"), "{}", lines[1]);
        assert!(
            lines[1].contains("2000.0 ms/s  busy    n/a"),
            "{}",
            lines[1]
        );
        assert!(lines[2].contains("500.0 ms/s  busy  20.0%"), "{}", lines[2]);
        assert!(lines[2].contains("samples    10"), "{}", lines[2]);
        assert!(
            lines[2].contains("leaves: NtWaitForSingleObject+0x14 80%, simone_gpu::x 20%"),
            "{}",
            lines[2]
        );
        assert!(
            lines[2].contains("modules: unknown (in no module) 100%"),
            "{}",
            lines[2]
        );

        let many = ThreadReport {
            rows: (0..45)
                .map(|i| row(100 + i, u64::from(i) * 10_000, "t"))
                .collect(),
            alive: 45,
            unopened: 3,
            over: 0,
        };
        let lines = thread_lines(&stats, &many, 1.0, &Frames::default(), &mut names);
        assert_eq!(lines.len(), 1 + TOP_THREADS + 1);
        assert!(lines[1].contains("tid   144"), "{}", lines[1]);
        assert!(
            lines.last().unwrap().contains("5 more threads"),
            "{lines:#?}"
        );
    }

    #[test]
    fn every_thread_is_found_named_sampled_and_timed() {
        let stop = Arc::new(AtomicBool::new(false));
        let worker = {
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("sampler-test-spinner".to_owned())
                .spawn(move || spin_here(&stop))
                .unwrap()
        };
        let mut targets = Targets::new();
        let find = |targets: &Targets| {
            targets
                .list
                .iter()
                .position(|t| t.description == "sampler-test-spinner")
        };
        let mut at = None;
        for _ in 0..40 {
            targets.refresh();
            at = find(&targets);
            if at.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let at = at.expect("the spinning thread was found by its description");
        let own = unsafe { GetCurrentThreadId() };
        assert!(targets.list.iter().all(|t| t.tid != targets.own));
        assert_eq!(targets.own, own);
        assert!(targets.list.len() >= 2, "{} threads", targets.list.len());
        let (tid, handle, teb) = {
            let t = &targets.list[at];
            assert!(t.alive && t.teb != 0 && t.start != 0);
            (t.tid, t.handle, t.teb)
        };
        let mut context = Aligned16::zeroed();
        let mut rips = [0u64; DEPTH];
        let mut deepest = 0;
        let end = Instant::now() + Duration::from_millis(300);
        let mut taken = 0;
        while Instant::now() < end {
            if let Some(s) = sample_thread(handle, Bounds::Teb(teb), None, &mut context, &mut rips)
            {
                deepest = deepest.max(s.depth);
                assert_eq!(s.phase, NO_PHASE);
                taken += 1;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(taken >= 20, "{taken} samples");
        assert!(deepest >= 3, "the stack was {deepest} frames deep");
        let rows = targets.rows();
        let row = rows.rows.iter().find(|r| r.tid == tid).unwrap();
        assert!(row.cpu > 0, "the spinning thread used no cpu");
        assert!(rows.alive >= 2);

        stop.store(true, Relaxed);
        worker.join().unwrap();
        for _ in 0..40 {
            targets.refresh();
            if !targets.list[at].alive {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!targets.list[at].alive, "the ended thread is noted");
        // A new span drops it.
        targets.rebase();
        assert!(targets.list.iter().all(|t| t.tid != tid));
    }
}
