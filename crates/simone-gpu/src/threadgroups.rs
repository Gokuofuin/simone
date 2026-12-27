//! The groups of the process's threads, and the processors each group may
//! use.
//!
//! A drive on a processor with six cores has every processor of the title
//! busy, and the title's record threads are ready with no processor for two
//! thirds of the time they could run. `SIMONE_CPU_RESERVE` keeps the last
//! cores for the rest of the system with a hard affinity mask of the
//! process, which also keeps every thread of ours off them: the threads
//! that no frame waits for take processor time from the threads that a
//! frame does wait for.
//!
//! `SIMONE_CPU_SPLIT=<n>` (with `SIMONE_CPU_RESERVE`; off unless asked):
//! the reserve is kept with CPU sets, not with the hard mask. The process
//! keeps the machine's processors in its mask, its default CPU sets are the
//! title's processors (every thread runs there unless it says otherwise,
//! the host libraries' threads too), and the lowest `n` logical processors
//! of the reserved cores are the service processors. A thread of ours takes
//! its seat as it starts ([`enter`], [`seat`]):
//! - [`Seat::Title`]: the title's processors, as with the hard mask. The
//!   threads a frame or the sound waits for: the replay pool, the XMA
//!   decoder, the submit path's threads, and every thread of the title.
//! - [`Seat::Wide`]: the title's processors and the service processors. The
//!   threads that have a deadline or a burst but that no frame waits for:
//!   the audio decoder threads, the storage workers, the lander, the
//!   pipeline workers. Such a thread loses no processor it had, so it is
//!   never squeezed; the host puts a thread that wakes on an idle processor
//!   of its set, which is a service processor while the title's are busy.
//! - [`Seat::Service`]: the service processors only. Threads that nothing
//!   waits for: the host D3D12's background threads (found by their
//!   description, [`scan`]) and the writers and tools of ours.
//!
//! What the title and the pools of ours count stays the title's processors
//! (`simone_core::cpu::set_title_view`), so a run with the split has the
//! pool sizes of a run with the hard mask.
//!
//! `SIMONE_SPLIT_ALTERNATE=<seconds>` (a measurement tool, with
//! `SIMONE_FRAME_TRACE`): the seats apply and do not apply in turns
//! (`crate::threadprio`), so that one run compares the two.
//!
//! The groups are also what `SIMONE_THREAD_STATS` sums by
//! (`crate::threadstats`), and how the title's record threads are known for
//! `SIMONE_RECORD_PRIORITY`, and which threads `SIMONE_JOB_PRIORITY` leaves
//! out (`crate::threadprio`): a thread of ours says its group as it starts, a thread of the title is noted where the layer
//! sees what it is ([`note`]).

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// A group of threads of the process. The order is the order of the lines
/// of `crate::threadstats`, and of what a thread of the title is taken for
/// when it is noted for more than one group ([`kept`]): the lower one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Group {
    /// The title's record threads (its parallel render phases).
    Record,
    /// The thread of the title that calls `ExecuteCommandLists` and the
    /// present.
    Submit,
    /// Threads of the title that asked for the highest priority: its job
    /// threads.
    Jobs,
    /// Threads of the title that asked for time critical, and its audio
    /// threads: its audio mixer.
    Urgent,
    /// Every other thread of the title.
    Title,
    /// The replay pool.
    Replay,
    /// The XMA decoder.
    Xma,
    /// The audio decoder threads (Opus).
    Opus,
    /// The storage workers, their helpers and the store's thread.
    Storage,
    /// The lander of the submit path.
    Land,
    /// The other threads of ours that do a frame's work: the relay, the
    /// watchers of the queues, the frame pacer, the texture thread, the
    /// shadow refresh workers.
    Frame,
    /// The pipeline workers.
    Compile,
    /// Writers and tools of ours that nothing waits for.
    Service,
    /// The host D3D12's background threads.
    HostBackground,
    /// Every thread that nobody noted: the host libraries', the card
    /// driver's, the system's pool, and threads of ours without a group.
    Other,
}

/// The number of groups.
pub(crate) const GROUPS: usize = Group::Other as usize + 1;

impl Group {
    /// Every group, in its order.
    pub(crate) const ALL: [Group; GROUPS] = [
        Group::Record,
        Group::Submit,
        Group::Jobs,
        Group::Urgent,
        Group::Title,
        Group::Replay,
        Group::Xma,
        Group::Opus,
        Group::Storage,
        Group::Land,
        Group::Frame,
        Group::Compile,
        Group::Service,
        Group::HostBackground,
        Group::Other,
    ];

    /// The group's key in a line of the log.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Group::Record => "record",
            Group::Submit => "submit",
            Group::Jobs => "jobs",
            Group::Urgent => "urgent",
            Group::Title => "title",
            Group::Replay => "replay",
            Group::Xma => "xma",
            Group::Opus => "opus",
            Group::Storage => "storage",
            Group::Land => "land",
            Group::Frame => "frame",
            Group::Compile => "compile",
            Group::Service => "service",
            Group::HostBackground => "hostbg",
            Group::Other => "other",
        }
    }
}

/// The group of a thread noted for `old` that is noted for `new` too: the
/// lower one (a record thread of the title stays one when the title gives
/// it a priority that would make it a job thread, and the submitting thread
/// stays that whatever priority it asks for).
fn kept(old: Group, new: Group) -> Group {
    old.min(new)
}

/// The processors a thread may use with the split on (the module's text).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Seat {
    /// The title's processors: the process's default.
    Title,
    /// The title's processors and the service processors.
    Wide,
    /// The service processors only.
    Service,
}

/// The seat of a thread of `group` (the module's text has the reasons).
///
/// A thread that can delay the frame or the sound keeps the title's
/// processors: alone ([`Seat::Title`]) when it must stay beside the threads
/// it works for, or with the service processors added ([`Seat::Wide`]).
/// Only a thread that nothing waits for is held on the service processors
/// ([`Seat::Service`]), where the rest of the system can take its time.
pub(crate) fn seat(group: Group) -> Seat {
    match group {
        Group::Opus | Group::Storage | Group::Land | Group::Compile => Seat::Wide,
        Group::Service | Group::HostBackground => Seat::Service,
        Group::Record
        | Group::Jobs
        | Group::Submit
        | Group::Urgent
        | Group::Title
        | Group::Replay
        | Group::Xma
        | Group::Frame
        | Group::Other => Seat::Title,
    }
}

/// The most logical processors `SIMONE_CPU_SPLIT` may name.
const SPLIT_MOST: usize = 64;

/// What `SIMONE_CPU_SPLIT` asks for: nothing (unset, empty, `0`, `off`),
/// the most service processors (`on` is 1, `all` is every reserved one), or
/// the text that is none.
fn asked_split(value: Option<&str>) -> Result<Option<usize>, String> {
    let Some(text) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    match text.to_ascii_lowercase().as_str() {
        "0" | "off" => Ok(None),
        "on" => Ok(Some(1)),
        "all" => Ok(Some(SPLIT_MOST)),
        number => match number.parse::<usize>() {
            Ok(n) if (1..=SPLIT_MOST).contains(&n) => Ok(Some(n)),
            _ => Err(text.to_owned()),
        },
    }
}

/// The most service processors that `SIMONE_CPU_SPLIT` asks for, read
/// once; none: no split.
pub fn split_asked() -> Option<usize> {
    static ASKED: OnceLock<Option<usize>> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let value = std::env::var("SIMONE_CPU_SPLIT").ok();
        asked_split(value.as_deref()).unwrap_or_else(|text| {
            tracing::warn!(
                value = text,
                "SIMONE_CPU_SPLIT: none of off, on, all and a number from 1 to {SPLIT_MOST}; no split"
            );
            None
        })
    })
}

/// The service processors: the lowest `most` processors of `reserved`.
fn service_mask(reserved: u64, most: usize) -> u64 {
    let (mut mask, mut left) = (0u64, reserved);
    for _ in 0..most.min(64) {
        if left == 0 {
            break;
        }
        let lowest = left & left.wrapping_neg();
        mask |= lowest;
        left &= !lowest;
    }
    mask
}

/// A CPU set of the host: its id, its processor group and its logical
/// processor in the group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CpuSet {
    id: u32,
    group: u16,
    processor: u8,
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from(u32_at(bytes, at)) | u64::from(u32_at(bytes, at + 4)) << 32
}

/// The CPU sets in the host's answer `bytes`
/// (`GetSystemCpuSetInformation`): entries of `SYSTEM_CPU_SET_INFORMATION`,
/// each with its size at 0, its type at 4 (0: a CPU set), the id at 8, the
/// group at 12 and the logical processor at 14.
fn cpu_sets(bytes: &[u8]) -> Vec<CpuSet> {
    /// The bytes of an entry that are read.
    const ENTRY: usize = 16;
    let mut sets = Vec::new();
    let mut at = 0;
    while at + ENTRY <= bytes.len() {
        let size = u32_at(bytes, at) as usize;
        if size < ENTRY || at + size > bytes.len() {
            break;
        }
        if u32_at(bytes, at + 4) == 0 {
            sets.push(CpuSet {
                id: u32_at(bytes, at + 8),
                group: u16::from_le_bytes([bytes[at + 12], bytes[at + 13]]),
                processor: bytes[at + 14],
            });
        }
        at += size;
    }
    sets
}

/// The ids of the CPU sets of the processors of `mask` (of group 0), if
/// each of them has one.
fn ids_of(sets: &[CpuSet], mask: u64) -> Option<Vec<u32>> {
    let ids: Vec<u32> = sets
        .iter()
        .filter(|set| set.group == 0 && set.processor < 64 && mask >> set.processor & 1 == 1)
        .map(|set| set.id)
        .collect();
    (mask != 0 && ids.len() == mask.count_ones() as usize).then_some(ids)
}

/// `GetSystemCpuSetInformation(information, length, returned, process, flags)`.
type SystemCpuSets = unsafe extern "system" fn(*mut u8, u32, *mut u32, *mut c_void, u32) -> i32;
/// `SetProcessDefaultCpuSets(process, ids, count)` and
/// `SetThreadSelectedCpuSets(thread, ids, count)`.
type SetCpuSets = unsafe extern "system" fn(*mut c_void, *const u32, u32) -> i32;

/// The host's CPU set calls (Windows 10 and later), looked up by name: a
/// host without them starts the program all the same.
struct Calls {
    system: SystemCpuSets,
    process: SetCpuSets,
    thread: SetCpuSets,
}

fn calls() -> Option<Calls> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    type Raw = unsafe extern "system" fn() -> isize;
    let name: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
    // SAFETY: kernel32 is in every process; lookups by name. Each export has
    // the signature that its type names (processthreadsapi.h).
    unsafe {
        let kernel32 = GetModuleHandleW(name.as_ptr());
        if kernel32.is_null() {
            return None;
        }
        let system = GetProcAddress(kernel32, c"GetSystemCpuSetInformation".as_ptr().cast())?;
        let process = GetProcAddress(kernel32, c"SetProcessDefaultCpuSets".as_ptr().cast())?;
        let thread = GetProcAddress(kernel32, c"SetThreadSelectedCpuSets".as_ptr().cast())?;
        Some(Calls {
            system: std::mem::transmute::<Raw, SystemCpuSets>(system),
            process: std::mem::transmute::<Raw, SetCpuSets>(process),
            thread: std::mem::transmute::<Raw, SetCpuSets>(thread),
        })
    }
}

/// The host's CPU sets.
fn system_sets(calls: &Calls) -> Result<Vec<CpuSet>, String> {
    let mut len = 0u32;
    // SAFETY: asks for the length only.
    unsafe { (calls.system)(std::ptr::null_mut(), 0, &mut len, std::ptr::null_mut(), 0) };
    if len == 0 {
        return Err("the host does not describe its CPU sets".to_owned());
    }
    // (In 8-byte words: an entry holds a 64-bit tag.)
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    let size = (words.len() * 8) as u32;
    // SAFETY: a buffer of `size` bytes and a valid place for the length.
    let told = unsafe {
        (calls.system)(
            words.as_mut_ptr().cast(),
            size,
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if told == 0 {
        return Err(format!(
            "the host would not describe its CPU sets: {}",
            std::io::Error::last_os_error()
        ));
    }
    let bytes: Vec<u8> = words
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .take(len as usize)
        .collect();
    Ok(cpu_sets(&bytes))
}

/// The split that is on: the host's call for a thread's sets, and the ids
/// of the sets of the two seats that are not the process's default.
struct Split {
    select: SetCpuSets,
    wide: Vec<u32>,
    service: Vec<u32>,
}

static SPLIT: OnceLock<Split> = OnceLock::new();

/// Turns the split on (`SIMONE_CPU_SPLIT`): the process's default CPU sets
/// become the processors of `title`, and the lowest `most` processors of
/// `reserved` become the service processors, whose mask this returns. The
/// caller leaves the process's affinity mask as it is. Called once, first
/// thing in the run, before any thread of ours starts. An error changes
/// nothing: the caller then sets the hard mask.
pub fn split(title: u64, reserved: u64, most: usize) -> Result<u64, String> {
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let service = service_mask(reserved, most);
    if title == 0 || service == 0 || title & service != 0 {
        return Err("there are no processors to split".to_owned());
    }
    let calls = calls().ok_or_else(|| "the host has no CPU set calls".to_owned())?;
    let sets = system_sets(&calls)?;
    let ids = |mask: u64| {
        ids_of(&sets, mask)
            .ok_or_else(|| format!("the host names no CPU set for each processor of {mask:#x}"))
    };
    let (default, service_ids, wide) = (ids(title)?, ids(service)?, ids(title | service)?);
    // SAFETY: the pseudo handle of this process, and ids the host gave.
    let done =
        unsafe { (calls.process)(GetCurrentProcess(), default.as_ptr(), default.len() as u32) };
    if done == 0 {
        return Err(format!(
            "the host refused the default CPU sets of the process: {}",
            std::io::Error::last_os_error()
        ));
    }
    let _ = SPLIT.set(Split {
        select: calls.thread,
        wide,
        service: service_ids,
    });
    Ok(service)
}

/// A thread with a seat that is not the title's: a handle of its own
/// (never closed: such a thread lives as long as the process), the seat,
/// and whether it keeps the seat in a stretch in which the seats do not
/// apply (a tool that measures the stretches must not change with them).
struct Seated {
    thread: usize,
    seat: Seat,
    always: bool,
}

/// The threads with a seat, and whether the seats apply now
/// (`SIMONE_SPLIT_ALTERNATE`; always without it).
struct Seats {
    threads: Vec<Seated>,
    applied: bool,
}

static SEATS: Mutex<Seats> = Mutex::new(Seats {
    threads: Vec::new(),
    applied: true,
});

/// The CPU sets a thread with `seat` selects: those of its seat while the
/// seats apply, else none (the thread then has the process's default, the
/// title's processors, as it has with the hard mask).
fn selected(split: &Split, seat: Seat, applied: bool) -> &[u32] {
    match (applied, seat) {
        (true, Seat::Wide) => &split.wide,
        (true, Seat::Service) => &split.service,
        _ => &[],
    }
}

/// The thread of `handle` selects the CPU sets `ids` (none: the process's
/// default).
fn select(split: &Split, handle: usize, ids: &[u32]) {
    static SAID: AtomicBool = AtomicBool::new(false);
    let first = if ids.is_empty() {
        std::ptr::null()
    } else {
        ids.as_ptr()
    };
    // SAFETY: a handle of a thread of this process that is never closed, and
    // ids the host gave.
    let done = unsafe { (split.select)(handle as *mut c_void, first, ids.len() as u32) };
    if done == 0 && !SAID.swap(true, Relaxed) {
        tracing::warn!(
            error = %std::io::Error::last_os_error(),
            "processor split: the host refused the CPU sets of a thread; it keeps the title's \
             processors (said once)"
        );
    }
}

/// The thread of `handle` (a handle that stays open) takes `seat`, for
/// every stretch (`always`) or for those in which the seats apply.
fn sit(split: &Split, handle: usize, seat: Seat, always: bool) {
    let mut seats = SEATS.lock().unwrap_or_else(|e| e.into_inner());
    select(
        split,
        handle,
        selected(split, seat, always || seats.applied),
    );
    seats.threads.push(Seated {
        thread: handle,
        seat,
        always,
    });
}

/// With `SIMONE_SPLIT_ALTERNATE` (`crate::threadprio::frame`): the seats
/// apply from now on, or they do not.
pub(crate) fn seats_apply(applied: bool) {
    let Some(split) = SPLIT.get() else {
        return;
    };
    let mut seats = SEATS.lock().unwrap_or_else(|e| e.into_inner());
    if seats.applied == applied {
        return;
    }
    seats.applied = applied;
    for seated in seats.threads.iter().filter(|seated| !seated.always) {
        select(split, seated.thread, selected(split, seated.seat, applied));
    }
}

/// A handle of the calling thread that stays open, if the host gives one.
pub(crate) fn own_handle() -> Option<usize> {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread};
    let mut own: HANDLE = std::ptr::null_mut();
    // SAFETY: the pseudo handles of this process and this thread, and a
    // valid place for the new handle.
    let made = unsafe {
        let process = GetCurrentProcess();
        DuplicateHandle(
            process,
            GetCurrentThread(),
            process,
            &mut own,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    (made != 0 && !own.is_null()).then_some(own as usize)
}

fn current_id() -> u32 {
    // SAFETY: no arguments.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

/// Whether the split is on ([`split`]).
pub(crate) fn split_on() -> bool {
    SPLIT.get().is_some()
}

/// Whether threads are noted by group: with the split, with
/// `SIMONE_THREAD_STATS`, with `SIMONE_RECORD_PRIORITY` or with
/// `SIMONE_JOB_PRIORITY`. Without them each hook of this module is this
/// check and nothing more.
pub fn counted() -> bool {
    static COUNTED: OnceLock<bool> = OnceLock::new();
    *COUNTED.get_or_init(|| {
        // (What is asked, not what is on: the answer is the same before and
        // after the split is made.)
        split_asked().is_some()
            || crate::threadstats::on()
            || crate::threadprio::record_on()
            || crate::threadprio::jobs_on()
    })
}

/// A thread noted for a group: its id, the group, and the number of the
/// note that put it there as a new thread ([`note_new`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Noted {
    pub(crate) id: u32,
    pub(crate) group: Group,
    pub(crate) seq: u32,
}

static NOTED: Mutex<Vec<Noted>> = Mutex::new(Vec::new());
static SEQ: AtomicU32 = AtomicU32::new(0);

/// `noted` after the thread `id` is noted for `group`: as a thread that
/// just started (`new`: what an ended thread with the same id was noted for
/// goes), or as a thread that is known and is now seen to be of `group`
/// too ([`kept`]). `seq` numbers a new thread's note.
fn note_in(noted: &mut Vec<Noted>, id: u32, group: Group, new: bool, seq: u32) {
    match noted.iter_mut().find(|n| n.id == id) {
        Some(n) if new => {
            n.group = group;
            n.seq = seq;
        }
        Some(n) => n.group = kept(n.group, group),
        None => noted.push(Noted { id, group, seq }),
    }
}

/// The thread `id` has just started and is of `group`.
pub fn note_new(id: u32, group: Group) {
    if id == 0 || !counted() {
        return;
    }
    // (A record thread or a job thread that had this id has ended.)
    crate::threadprio::record_gone(id);
    crate::threadprio::job_gone(id);
    let seq = SEQ.fetch_add(1, Relaxed) + 1;
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    note_in(&mut noted, id, group, true, seq);
}

/// The thread `id`, which runs already, is seen to be of `group`.
pub fn note(id: u32, group: Group) {
    if id == 0 || !counted() {
        return;
    }
    let seq = SEQ.fetch_add(1, Relaxed) + 1;
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    note_in(&mut noted, id, group, false, seq);
}

/// Every thread noted so far.
pub(crate) fn noted() -> Vec<Noted> {
    NOTED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The thread `id` ended, and another thread has its id now: the note with
/// the number `seq` goes (a newer note of that id stays).
pub(crate) fn forget(id: u32, seq: u32) {
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    noted.retain(|n| n.id != id || n.seq != seq);
}

/// The calling thread, one of ours, starts and is of `group`: it is noted,
/// and with the split it takes its seat ([`seat`]). Called first by the
/// thread.
pub fn enter(group: Group) {
    enter_as(group, false);
}

/// [`enter`] for a measuring tool of ours ([`Group::Service`]): it keeps
/// its seat in every stretch of `SIMONE_SPLIT_ALTERNATE`, so that what it
/// costs the title's threads is the same in both.
pub(crate) fn enter_tool() {
    enter_as(Group::Service, true);
}

fn enter_as(group: Group, always: bool) {
    if !counted() {
        return;
    }
    note_new(current_id(), group);
    let Some(split) = SPLIT.get() else {
        return;
    };
    let seat = seat(group);
    if seat == Seat::Title {
        return;
    }
    match own_handle() {
        Some(own) => sit(split, own, seat, always),
        None => tracing::warn!(
            ?group,
            "processor split: no handle of a thread; it keeps the title's processors"
        ),
    }
}

/// The calling thread starts and runs code of the title (the title's main
/// thread, and the threads of ours that run its callbacks).
pub fn title_thread() {
    note_new(current_id(), Group::Title);
}

/// What says whether the calling thread is a record thread of the title
/// ([`on_record_test`]).
static RECORD_TEST: OnceLock<fn() -> bool> = OnceLock::new();

/// Sets the test for a record thread of the title: the front end has the
/// build's table that says where the title keeps that.
pub fn on_record_test(test: fn() -> bool) {
    let _ = RECORD_TEST.set(test);
}

thread_local! {
    /// Whether this thread was looked at as a recorder ([`recording`]).
    static RECORD_ASKED: Cell<bool> = const { Cell::new(false) };
    /// Whether this thread was noted as the submitting one ([`submitting`]).
    static SUBMIT_ASKED: Cell<bool> = const { Cell::new(false) };
}

/// The calling thread notes a call on a command list of the title
/// (`crate::list`): at its first one, a record thread of the title is
/// noted as one, and takes the priority of `SIMONE_RECORD_PRIORITY`.
#[inline]
pub(crate) fn recording() {
    if !RECORD_ASKED.get() {
        RECORD_ASKED.set(true);
        first_recording();
    }
}

#[cold]
fn first_recording() {
    if !counted() || !RECORD_TEST.get().is_some_and(|test| test()) {
        return;
    }
    note(current_id(), Group::Record);
    crate::threadprio::no_job();
    crate::threadprio::record_thread();
}

/// The calling thread makes an `ExecuteCommandLists` or a present of the
/// title (`crate::framewaits`): at its first one it is noted as the
/// submitting thread.
#[inline]
pub(crate) fn submitting() {
    if !SUBMIT_ASKED.get() {
        SUBMIT_ASKED.set(true);
        if counted() {
            note(current_id(), Group::Submit);
            crate::threadprio::no_job();
        }
    }
}

/// The title asks the host for `priority` for its thread `id` (after the
/// title's priority cap), and its request shows the thread to be of `group`
/// (none: it says nothing): what the host is to be given. A record thread
/// with `SIMONE_RECORD_PRIORITY` gets a step more while that applies. A job
/// thread ([`is_job`]) has the normal priority with `SIMONE_JOB_PRIORITY`.
pub fn title_priority(id: u32, group: Option<Group>, priority: i32) -> i32 {
    if crate::threadprio::jobs_on() {
        let noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
        let known = noted.iter().find(|n| n.id == id).map(|n| n.group);
        drop(noted);
        if is_job(known, group) {
            return crate::threadprio::job_priority(id, priority);
        }
        crate::threadprio::job_gone(id);
    }
    crate::threadprio::title_priority(id, priority)
}

/// The thread `id` of the title is an audio thread: `SIMONE_JOB_PRIORITY`
/// does not reach it.
pub fn audio_thread(id: u32) {
    crate::threadprio::job_gone(id);
}

/// Whether a thread noted for `known` for which the title now makes a
/// request of `asked` is a job thread for `SIMONE_JOB_PRIORITY`: the title
/// asks the highest priority for it, and no frame was seen to wait for it
/// (it records no list and submits none).
fn is_job(known: Option<Group>, asked: Option<Group>) -> bool {
    asked == Some(Group::Jobs) && !matches!(known, Some(Group::Record | Group::Submit))
}

/// A thread of the process as the host lists it: its id, when it was
/// created (the host's clock; it tells two threads with one id apart), the
/// processor time it has had so far (kernel and user, in 100 ns), and its
/// state in the scheduler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Look {
    pub(crate) id: u32,
    pub(crate) created: i64,
    pub(crate) time: u64,
    pub(crate) state: u32,
}

/// The threads of the process `pid` in the host's list of all processes
/// `bytes` (`NtQuerySystemInformation`, class 5): entries of
/// `SYSTEM_PROCESS_INFORMATION` (x64: the offset of the next entry at 0, the
/// thread count at 4, the process's id at 80, 256 bytes), each followed by
/// its threads' `SYSTEM_THREAD_INFORMATION` (the kernel time at 0, the user
/// time at 8, the create time at 16, the thread's id at 48, its state at 68,
/// 80 bytes).
fn threads_of(bytes: &[u8], pid: u32) -> Vec<Look> {
    const PROCESS: usize = 256;
    const THREAD: usize = 80;
    let mut at = 0;
    while at + PROCESS <= bytes.len() {
        if u64_at(bytes, at + 80) == u64::from(pid) {
            let count = u32_at(bytes, at + 4) as usize;
            return (0..count)
                .map(|n| at + PROCESS + n * THREAD)
                .take_while(|&thread| thread + THREAD <= bytes.len())
                .map(|thread| Look {
                    id: u64_at(bytes, thread + 48) as u32,
                    created: u64_at(bytes, thread + 16) as i64,
                    time: u64_at(bytes, thread).saturating_add(u64_at(bytes, thread + 8)),
                    state: u32_at(bytes, thread + 68),
                })
                .collect();
        }
        let next = u32_at(bytes, at) as usize;
        if next == 0 {
            break;
        }
        at += next;
    }
    Vec::new()
}

/// What a thread's state in the scheduler says: `Some(true)` on a
/// processor (running), `Some(false)` ready with no processor (ready,
/// standby, deferred ready), `None` not able to run (it waits) or ended.
pub(crate) fn runs(state: u32) -> Option<bool> {
    match state {
        2 => Some(true),
        1 | 3 | 7 => Some(false),
        _ => None,
    }
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    /// `(class, information, length, returned length)`: an NTSTATUS.
    fn NtQuerySystemInformation(
        class: u32,
        information: *mut c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
}

/// The threads of this process as the host lists them now; none if the
/// host does not tell. `buffer` is kept between calls (the list of all
/// processes is some hundred KiB).
pub(crate) fn look(buffer: &mut Vec<u64>) -> Vec<Look> {
    /// `SystemProcessInformation`.
    const PROCESSES: u32 = 5;
    /// `STATUS_INFO_LENGTH_MISMATCH`.
    const TOO_SHORT: i32 = 0xC000_0004_u32 as i32;
    if buffer.is_empty() {
        buffer.resize(1 << 17, 0);
    }
    // SAFETY: no arguments.
    let pid = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() };
    for _ in 0..4 {
        let mut needed = 0u32;
        let length = (buffer.len() * 8) as u32;
        // SAFETY: a buffer of `length` bytes and a valid place for the length.
        let status = unsafe {
            NtQuerySystemInformation(PROCESSES, buffer.as_mut_ptr().cast(), length, &mut needed)
        };
        if status == TOO_SHORT {
            let words = (needed as usize + (64 << 10)).div_ceil(8);
            buffer.resize(words.max(buffer.len() * 2), 0);
            continue;
        }
        if status < 0 {
            break;
        }
        // SAFETY: the words of the buffer as their bytes.
        let bytes =
            unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), buffer.len() * 8) };
        return threads_of(bytes, pid);
    }
    Vec::new()
}

/// `THREAD_SET_LIMITED_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION`: the
/// rights to read a thread's description and to select its CPU sets.
const SEAT_RIGHTS: u32 = 0x0400 | 0x0800;

/// Whether a thread with this description is a background thread of the
/// host D3D12: it works behind the frames (it makes pipelines again with
/// what it learnt), at the lowest priority, and nothing waits for it.
fn is_host_background(description: &str) -> bool {
    description.starts_with("D3D Background Thread")
}

/// The description of the thread of `handle` (empty: none).
fn description(handle: *mut c_void) -> String {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::System::Threading::GetThreadDescription;
    let mut text: *mut u16 = std::ptr::null_mut();
    // SAFETY: gives a buffer that the system allocated (`LocalFree`).
    let made = unsafe { GetThreadDescription(handle, &mut text) };
    if made < 0 || text.is_null() {
        return String::new();
    }
    // SAFETY: the buffer is a zero-terminated string; it is freed once.
    unsafe {
        let mut len = 0;
        while text.add(len).read() != 0 {
            len += 1;
        }
        let description = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        description
    }
}

/// How often the host's threads are looked at for background threads.
const SCAN_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

/// Finds the host D3D12's background threads, which start when the device
/// is made and say nothing to the layer: every [`SCAN_EVERY`], each thread
/// of the process that was not looked at yet is read by its description
/// (at its second sight: a thread names itself as it starts). Such a
/// thread is noted, and with the split it sits on the service processors.
fn scan() {
    use std::collections::HashMap;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::OpenThread;
    enter_tool();
    let mut buffer = Vec::new();
    // How often each thread (its id and when it was created) was seen.
    let mut sights: HashMap<(u32, i64), u8> = HashMap::new();
    loop {
        for thread in look(&mut buffer) {
            let sight = sights.entry((thread.id, thread.created)).or_insert(0);
            *sight = sight.saturating_add(1);
            if *sight != 2 {
                continue;
            }
            // SAFETY: opens a thread of this process by id.
            let handle = unsafe { OpenThread(SEAT_RIGHTS, 0, thread.id) };
            if handle.is_null() {
                continue;
            }
            if is_host_background(&description(handle)) {
                note_new(thread.id, Group::HostBackground);
                if let Some(split) = SPLIT.get() {
                    // (The handle stays open: the seat can change.)
                    sit(split, handle as usize, Seat::Service, false);
                    continue;
                }
            }
            // SAFETY: a handle this opened, closed once.
            unsafe { CloseHandle(handle) };
        }
        std::thread::sleep(SCAN_EVERY);
    }
}

/// Starts what the switches of the thread groups need: the sums of
/// `SIMONE_THREAD_STATS`, and the look for the host's background threads
/// (with those sums or with the split). Called once, before the title runs.
pub fn start() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        crate::threadstats::start();
        if SPLIT.get().is_none() && !crate::threadstats::on() {
            return;
        }
        if let Err(e) = std::thread::Builder::new()
            .name("simone-thread-seats".into())
            .spawn(scan)
        {
            tracing::warn!(error = %e, "thread groups: no thread to find the host's background threads");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_split_switch_names_a_count_or_nothing_or_is_refused() {
        for none in [
            None,
            Some(""),
            Some("  "),
            Some("0"),
            Some("off"),
            Some(" OFF "),
        ] {
            assert_eq!(asked_split(none), Ok(None), "{none:?}");
        }
        assert_eq!(asked_split(Some("on")), Ok(Some(1)));
        assert_eq!(asked_split(Some("1")), Ok(Some(1)));
        assert_eq!(asked_split(Some(" 2 ")), Ok(Some(2)));
        assert_eq!(asked_split(Some("All")), Ok(Some(SPLIT_MOST)));
        for bad in ["65", "-1", "1.5", "both"] {
            assert_eq!(asked_split(Some(bad)), Err(bad.to_owned()), "{bad}");
        }
    }

    /// A six-core processor with one core left out: processors 10 and 11.
    #[test]
    fn the_service_processors_are_the_lowest_of_the_reserved_ones() {
        assert_eq!(service_mask(0xc00, 1), 0x400);
        assert_eq!(service_mask(0xc00, 2), 0xc00);
        // More asked for than there are: all of them.
        assert_eq!(service_mask(0xc00, SPLIT_MOST), 0xc00);
        assert_eq!(service_mask(0xf00, 3), 0x700);
        // Nothing reserved, or nothing asked for: none.
        assert_eq!(service_mask(0, 2), 0);
        assert_eq!(service_mask(0xc00, 0), 0);
        assert_eq!(service_mask(u64::MAX, 64), u64::MAX);
    }

    /// The seat of each thread group, with the reason (the module's text).
    #[test]
    fn a_thread_that_a_frame_or_the_sound_waits_for_keeps_the_title_s_processors() {
        // The frame waits for these, or they are the title's own.
        for group in [
            Group::Record,
            Group::Jobs,
            Group::Submit,
            Group::Urgent,
            Group::Title,
            Group::Replay,
            Group::Xma,
            Group::Frame,
            Group::Other,
        ] {
            assert_eq!(seat(group), Seat::Title, "{group:?}");
        }
        // A deadline or a burst, and no frame waits: the service processors
        // are added, and no processor is taken away.
        for group in [Group::Opus, Group::Storage, Group::Land, Group::Compile] {
            assert_eq!(seat(group), Seat::Wide, "{group:?}");
        }
        // Nothing waits for these.
        for group in [Group::Service, Group::HostBackground] {
            assert_eq!(seat(group), Seat::Service, "{group:?}");
        }
    }

    #[test]
    fn every_group_has_its_place_and_a_key_of_its_own() {
        for (at, group) in Group::ALL.iter().enumerate() {
            assert_eq!(*group as usize, at);
        }
        let mut names: Vec<&str> = Group::ALL.iter().map(|group| group.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), GROUPS);
    }

    /// One entry of the host's CPU set list, as the host lays it out.
    fn set_entry(id: u32, group: u16, processor: u8, kind: u32) -> Vec<u8> {
        let mut entry = vec![0u8; 32];
        entry[0..4].copy_from_slice(&32u32.to_le_bytes());
        entry[4..8].copy_from_slice(&kind.to_le_bytes());
        entry[8..12].copy_from_slice(&id.to_le_bytes());
        entry[12..14].copy_from_slice(&group.to_le_bytes());
        entry[14] = processor;
        entry
    }

    #[test]
    fn the_host_s_cpu_sets_are_read_by_their_size_and_named_by_processor() {
        let mut bytes = Vec::new();
        for processor in 0..12u8 {
            bytes.extend(set_entry(0x100 + u32::from(processor), 0, processor, 0));
        }
        // An entry of another kind, and one of a second processor group.
        bytes.extend(set_entry(0x900, 0, 3, 1));
        bytes.extend(set_entry(0x200, 1, 0, 0));
        let sets = cpu_sets(&bytes);
        assert_eq!(sets.len(), 13);
        assert_eq!(
            sets[10],
            CpuSet {
                id: 0x10a,
                group: 0,
                processor: 10
            }
        );
        // The title's ten processors, the service processor, and both.
        assert_eq!(ids_of(&sets, 0x3ff), Some((0x100..0x10a).collect()));
        assert_eq!(ids_of(&sets, 0x400), Some(vec![0x10a]));
        assert_eq!(ids_of(&sets, 0x7ff).map(|ids| ids.len()), Some(11));
        // A processor without a set, and no processor at all: no ids.
        assert_eq!(ids_of(&sets, 0x1fff), None);
        assert_eq!(ids_of(&sets, 0), None);
        // A list cut in the middle of an entry gives the whole entries.
        assert_eq!(cpu_sets(&bytes[..40]).len(), 1);
        assert_eq!(cpu_sets(&[]), Vec::new());
    }

    #[test]
    fn a_thread_selects_the_sets_of_its_seat_while_the_seats_apply() {
        // SAFETY: a call of this type that is never made.
        unsafe extern "system" fn never(_: *mut c_void, _: *const u32, _: u32) -> i32 {
            0
        }
        let split = Split {
            select: never,
            wide: vec![1, 2, 3],
            service: vec![3],
        };
        assert_eq!(selected(&split, Seat::Wide, true), &[1, 2, 3]);
        assert_eq!(selected(&split, Seat::Service, true), &[3]);
        assert!(selected(&split, Seat::Title, true).is_empty());
        // A stretch without the seats: the process's default for each.
        assert!(selected(&split, Seat::Wide, false).is_empty());
        assert!(selected(&split, Seat::Service, false).is_empty());
    }

    #[test]
    fn a_new_thread_replaces_a_note_and_a_known_thread_keeps_the_lower_group() {
        let mut noted = Vec::new();
        note_in(&mut noted, 7, Group::Title, true, 1);
        // The title gives it the highest priority: a job thread.
        note_in(&mut noted, 7, Group::Jobs, false, 2);
        assert_eq!(
            noted,
            vec![Noted {
                id: 7,
                group: Group::Jobs,
                seq: 1
            }]
        );
        // A record thread stays one whatever it is seen as later.
        note_in(&mut noted, 9, Group::Title, true, 3);
        note_in(&mut noted, 9, Group::Record, false, 4);
        note_in(&mut noted, 9, Group::Jobs, false, 5);
        assert_eq!(noted[1].group, Group::Record);
        // Thread 7 ended and a new thread has its id: the old group goes.
        note_in(&mut noted, 7, Group::Title, true, 6);
        assert_eq!(
            noted[0],
            Noted {
                id: 7,
                group: Group::Title,
                seq: 6
            }
        );
        // A thread first seen without a start is noted all the same.
        note_in(&mut noted, 11, Group::Submit, false, 7);
        assert_eq!(noted[2].group, Group::Submit);
        assert_eq!(kept(Group::Submit, Group::Urgent), Group::Submit);
        assert_eq!(kept(Group::Jobs, Group::Submit), Group::Submit);
    }

    #[test]
    fn a_thread_the_title_asks_the_highest_priority_for_is_a_job_thread_unless_it_feeds_the_card() {
        let highest = Some(Group::Jobs);
        for known in [
            None,
            Some(Group::Title),
            Some(Group::Jobs),
            Some(Group::Urgent),
        ] {
            assert!(is_job(known, highest), "{known:?}");
        }
        assert!(!is_job(Some(Group::Record), highest));
        assert!(!is_job(Some(Group::Submit), highest));
        // An audio thread's request, time critical, above normal and lower.
        assert!(!is_job(Some(Group::Jobs), Some(Group::Urgent)));
        assert!(!is_job(Some(Group::Jobs), None));
    }

    /// One process of the host's list with `threads` (id, created, state);
    /// each thread has had 3 units of kernel time and its id of user time.
    fn process_entry(pid: u32, threads: &[(u32, i64, u32)], last: bool) -> Vec<u8> {
        let mut bytes = vec![0u8; 256 + threads.len() * 80];
        let next = if last { 0 } else { bytes.len() as u32 };
        bytes[0..4].copy_from_slice(&next.to_le_bytes());
        bytes[4..8].copy_from_slice(&(threads.len() as u32).to_le_bytes());
        bytes[80..88].copy_from_slice(&u64::from(pid).to_le_bytes());
        for (n, &(id, created, state)) in threads.iter().enumerate() {
            let at = 256 + n * 80;
            bytes[at..at + 8].copy_from_slice(&3u64.to_le_bytes());
            bytes[at + 8..at + 16].copy_from_slice(&u64::from(id).to_le_bytes());
            bytes[at + 16..at + 24].copy_from_slice(&created.to_le_bytes());
            bytes[at + 48..at + 56].copy_from_slice(&u64::from(id).to_le_bytes());
            bytes[at + 68..at + 72].copy_from_slice(&state.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn the_threads_of_one_process_are_read_from_the_host_s_list() {
        let mut bytes = process_entry(4, &[(8, 1, 5)], false);
        bytes.extend(process_entry(
            1234,
            &[(100, 50, 2), (104, 60, 1), (108, 70, 5)],
            false,
        ));
        bytes.extend(process_entry(9999, &[], true));
        assert_eq!(
            threads_of(&bytes, 1234),
            vec![
                Look {
                    id: 100,
                    created: 50,
                    time: 103,
                    state: 2
                },
                Look {
                    id: 104,
                    created: 60,
                    time: 107,
                    state: 1
                },
                Look {
                    id: 108,
                    created: 70,
                    time: 111,
                    state: 5
                },
            ]
        );
        assert_eq!(threads_of(&bytes, 9999), Vec::new());
        // A process that is not in the list, and a list cut short.
        assert_eq!(threads_of(&bytes, 77), Vec::new());
        assert_eq!(threads_of(&bytes[..300], 1234), Vec::new());
        assert_eq!(threads_of(&bytes[..336 + 256 + 100], 1234).len(), 1);
    }

    #[test]
    fn a_state_is_on_a_processor_or_ready_without_one_or_neither() {
        assert_eq!(runs(2), Some(true));
        for ready in [1, 3, 7] {
            assert_eq!(runs(ready), Some(false), "{ready}");
        }
        for neither in [0, 4, 5, 6, 8, 9] {
            assert_eq!(runs(neither), None, "{neither}");
        }
    }

    #[test]
    fn a_background_thread_of_the_host_is_told_by_its_description() {
        assert!(is_host_background("D3D Background Thread"));
        assert!(is_host_background("D3D Background Thread 3"));
        assert!(!is_host_background("simone-replay 1"));
        assert!(!is_host_background(""));
    }
}
