//! Which of the host's processors the title runs on.
//!
//! The console is uniform: eight cores of one kind with two hardware
//! threads each, seven of them the title's, which are the fourteen
//! processors its masks count. The title places its threads by those
//! numbers with `SetThreadGroupAffinity`, its only placement call (the five
//! recording threads share 8 to 12). On the console that only keeps groups
//! of threads apart; it says nothing about which of a host's cores are the
//! better ones, and a host has kinds: cores with a larger shared cache, or
//! cores of a faster class.
//!
//! `SIMONE_CORES` says what is done:
//! - `fast`, the default: the threads that run the title are bound to the
//!   host's better cores ([`better`]), with the layer's threads that do a
//!   frame's work beside them, and the title's masks are not passed on: the
//!   host's scheduler spreads those threads over those cores. Every other
//!   thread runs on all the processors the process was started with, so
//!   that compiles and writes do not take processors from the title's
//!   threads while the others idle: the layer's pipeline workers, its
//!   writers and watchers, the emulated console units (storage, XMA), and
//!   the host libraries' threads (the host D3D12's, the card driver's, the
//!   host's thread pool). The process itself is not bound: a thread's mask
//!   must lie inside its process's. A new thread starts with its process's
//!   mask, not its creator's (on Windows; Wine's server does the same), so
//!   each thread is bound by itself, before it runs anything of its own:
//!   - the title's main thread first thing (`spawn_main`'s start, [`title_thread`]);
//!   - every thread a title image creates: the title's `CreateThread` is
//!     this module's, which creates it suspended and binds it ([`CreateThread`]);
//!   - the layer's threads that run title code (the task queues' workers,
//!     delayed deliveries and completions, input callbacks, suspend
//!     routines) as each starts ([`title_thread`]);
//!   - the layer's frame threads as each starts (`simone_gpu::on_frame_thread`).
//!
//!   A mask a title image gives a thread with `SetThreadAffinityMask` (the
//!   video library's, for its own threads: one console processor) is not
//!   passed on either ([`SetThreadAffinityMask`]): it would take the thread
//!   off those cores, or put it on one processor of them.
//!
//!   A thread the card driver starts from the host's own side under Proton
//!   is not a Windows thread: it takes its creator's mask (Linux), which is
//!   all of the process's processors unless a bound thread created it. A host
//!   whose cores are all alike to the process binds nothing.
//! - `title`: the process is not bound, and a mask of console processors is
//!   translated: each console processor is one host core, taken in the
//!   host's order, and the thread may run on every hardware thread of the
//!   cores its mask names. (The call as it was put the five recording
//!   threads on two cores and a half on Windows, which numbers a core's two
//!   hardware threads next to each other: the other hardware thread of a
//!   recording thread's core busy for 76 to 84% of its running time, kernel
//!   traces.) A host that cannot give each console processor
//!   a core of its own gets no placement.
//! - `free`: nothing is bound and no mask is passed on.
//!
//! `SIMONE_CPU_RESERVE=<n>` leaves the SMT siblings of the last `n` physical
//! cores to the rest of the system ([`reserve_cpu`]): the process's affinity
//! mask is set at the start of the run, before any pool is sized. The three
//! modes above work inside that mask (they read it with
//! `GetProcessAffinityMask`). Pools of ours are sized from
//! `simone_core::cpu::usable_processors`, and the title's own counts
//! (`GetSystemInfo`, `GetNativeSystemInfo`, `GetActiveProcessorCount`) are
//! answered from the mask ([`GetSystemInfo`]).
//!
//! `SIMONE_CPU_SPLIT=<n>` (with the reserve; off unless asked) keeps the
//! reserve with CPU sets in place of the mask ([`reserve_cpu`],
//! `simone_gpu::threadgroups`): the process keeps the machine's processors
//! in its affinity mask, its threads run on the title's processors unless
//! they say otherwise, and the layer's threads that no frame waits for may
//! use `n` logical processors of the reserved cores. What the title and the
//! pools count is the title's processors all the same
//! (`simone_core::cpu::set_title_view`, [`GetProcessAffinityMask`]), and a
//! mask of the title that names a processor outside them is refused as the
//! host refused it with the mask ([`outside_view`]).
//!
//! `SIMONE_TITLE_PRIORITY_CAP` holds the priorities the title gives its
//! threads at above normal at most ([`SetThreadPriority`]).
//!
//! The title's threads are noted by group for `simone_gpu::threadgroups`
//! (`SIMONE_THREAD_STATS`, `SIMONE_RECORD_PRIORITY`, `SIMONE_JOB_PRIORITY`)
//! where this module sees them: as each is created ([`CreateThread`], [`title_thread`]) and by the
//! priority the title asks for it ([`asked_group`]).
#![allow(non_snake_case)]
// Title code calls this through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, OnceLock};

use crate::modules::files::host;
use crate::{HleModule, hle_export};

/// `GROUP_AFFINITY`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

/// Processors the console gives a title, numbered from 0.
const CONSOLE_PROCESSORS: usize = 14;

/// Why the host has no core for each console processor.
#[derive(Clone, Copy)]
enum NoCores {
    /// The host would not describe its cores.
    NotTold,
    /// Its processors are in more than one group: a thread's mask names
    /// processors of one group only.
    Groups,
    /// It has this many cores of its fastest kind, fewer than the console
    /// has processors.
    Few(usize),
}

/// The host's cores of its fastest kind in the host's order, as the mask of
/// each core's processors: the first [`CONSOLE_PROCESSORS`] of them, one
/// for each console processor.
fn cores() -> &'static Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    static CORES: OnceLock<Result<[u64; CONSOLE_PROCESSORS], NoCores>> = OnceLock::new();
    CORES.get_or_init(|| {
        let cores = host_cores();
        match &cores {
            Ok(cores) => tracing::info!(
                "thread placement: a console processor is a host core; console processors 0 to {} are the host's \
                 processors {}",
                CONSOLE_PROCESSORS - 1,
                cores.iter().map(|&core| listed(core)).collect::<Vec<_>>().join(", ")
            ),
            Err(why) => tracing::info!(
                "thread placement: the host has no core for each of the console's {CONSOLE_PROCESSORS} processors \
                 ({}); the title's placement of its threads is not passed on",
                match why {
                    NoCores::NotTold => "it would not describe its cores".to_owned(),
                    NoCores::Groups => "its processors are in more than one group".to_owned(),
                    NoCores::Few(cores) => format!("it has {cores} cores of its fastest kind"),
                }
            ),
        }
        cores
    })
}

/// The fewest physical cores `SIMONE_CPU_RESERVE` leaves to the title.
const MIN_GAME_CORES: usize = 4;

/// The most cores `SIMONE_CPU_RESERVE` may name.
const RESERVE_MOST: usize = 64;

/// The number of cores `SIMONE_CPU_RESERVE` names (0: none, also unset and
/// empty), or the text if it is not a whole number from 0 to 64.
fn parse_reserve(value: Option<&str>) -> Result<usize, String> {
    match value.map(str::trim) {
        None | Some("") => Ok(0),
        Some(text) => match text.parse::<usize>() {
            Ok(n) if n <= RESERVE_MOST => Ok(n),
            _ => Err(text.to_owned()),
        },
    }
}

/// What [`reserve_mask`] decides.
#[derive(Debug, PartialEq, Eq)]
struct Reserve {
    /// The process's new mask.
    mask: u64,
    /// The processors taken out of it (not already out).
    left_out: u64,
    /// Cores left to the system: `n` asked for, or fewer if the title would
    /// have less than [`MIN_GAME_CORES`].
    cores: usize,
}

/// The affinity mask that leaves the last `reserve` physical cores to the
/// system. `cores` is the mask of each physical core of the machine (its
/// SMT siblings together), `allowed` the process's mask now. The cores are
/// taken in the order of their first processor, from the end: the
/// machine's, not the process's, so that a second run of this (a title that
/// starts the program again, which inherits the mask) changes nothing. At
/// least [`MIN_GAME_CORES`] cores of `allowed` stay: `reserve` is lowered
/// until they do. `None` if there is nothing to take out.
fn reserve_mask(cores: &[u64], allowed: u64, reserve: usize) -> Option<Reserve> {
    let mut cores: Vec<u64> = cores.iter().copied().filter(|&c| c != 0).collect();
    cores.sort_unstable_by_key(|core| core.trailing_zeros());
    for n in (1..=reserve.min(cores.len())).rev() {
        let left_out = cores[cores.len() - n..].iter().fold(0, |all, core| all | core);
        let mask = allowed & !left_out;
        let kept = cores.iter().filter(|&&core| core & mask != 0).count();
        if kept >= MIN_GAME_CORES && mask != allowed {
            return Some(Reserve { mask, left_out: allowed & left_out, cores: n });
        }
        if kept >= MIN_GAME_CORES && mask == allowed {
            // Already left out (inherited from a first run).
            return None;
        }
    }
    None
}

/// `SIMONE_CPU_RESERVE=<n>`: sets the process's affinity mask so that the
/// SMT siblings of the last `n` physical cores are left to Windows (see
/// [`reserve_mask`]). Called once, first thing in the run, before any pool
/// is sized and any thread is placed. Never fails the start: if the host
/// will not say or will not set the mask, the line in the log says so and
/// the process keeps all its processors.
pub fn reserve_cpu() {
    let value = std::env::var("SIMONE_CPU_RESERVE").ok();
    let reserve = match parse_reserve(value.as_deref()) {
        Ok(0) => {
            if simone_gpu::threadgroups::split_asked().is_some() {
                tracing::warn!(
                    "SIMONE_CPU_SPLIT: no processors are left out (SIMONE_CPU_RESERVE), so there is nothing to \
                     split"
                );
            }
            return;
        }
        Ok(n) => n,
        Err(text) => {
            tracing::warn!(
                value = text,
                "SIMONE_CPU_RESERVE: not a whole number from 0 to {RESERVE_MOST}; no processors are left out"
            );
            return;
        }
    };
    let Some((allowed, _)) = simone_core::cpu::affinity_masks() else {
        tracing::warn!("SIMONE_CPU_RESERVE: the host would not say the process's processors; none are left out");
        return;
    };
    let cores = match classed_cores() {
        Ok(cores) => cores.iter().map(|core| core.1).collect::<Vec<_>>(),
        Err(_) => {
            tracing::warn!(
                "SIMONE_CPU_RESERVE: the host does not describe its cores in one group; none are left out"
            );
            return;
        }
    };
    let Some(r) = reserve_mask(&cores, allowed, reserve) else {
        tracing::info!(
            reserve,
            processors = listed(allowed),
            "SIMONE_CPU_RESERVE: nothing to leave out (the title keeps at least {MIN_GAME_CORES} cores, or the \
             mask already leaves them out)"
        );
        return;
    };
    if let Some(most) = simone_gpu::threadgroups::split_asked() {
        match simone_gpu::threadgroups::split(r.mask, r.left_out, most) {
            Ok(service) => {
                // What the title and the pools count: the title's processors.
                simone_core::cpu::set_title_view(r.mask);
                tracing::info!(
                    asked = reserve,
                    cores_left_out = r.cores,
                    title = listed(r.mask),
                    service = listed(service),
                    untouched = listed(r.left_out & !service),
                    "SIMONE_CPU_SPLIT: the process's threads run on the title's processors (CPU sets, not the \
                     affinity mask); the layer's threads that no frame waits for may use the service processors; \
                     the untouched ones get no thread of the process"
                );
                return;
            }
            Err(why) => tracing::warn!(
                why,
                "SIMONE_CPU_SPLIT: no split; the affinity mask leaves the processors out as without the switch"
            ),
        }
    }
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let set = host!("kernel32.dll", "SetProcessAffinityMask": extern "system" fn(*mut c_void, usize) -> i32);
    if set(process, r.mask as usize) == 0 {
        tracing::warn!(
            error = %std::io::Error::last_os_error(),
            "SIMONE_CPU_RESERVE: the host refused the affinity mask; the process keeps all its processors"
        );
        return;
    }
    tracing::info!(
        asked = reserve,
        cores_left_out = r.cores,
        left_out = listed(r.left_out),
        mask = format_args!("{:#x}", r.mask),
        processors = listed(r.mask),
        "SIMONE_CPU_RESERVE: the process runs on these processors; the others are left to the rest of the system"
    );
}

/// `SYSTEM_INFO` (x64): the mask of the processors at 24, their count at 32.
fn restrict_system_info(info: *mut u8) {
    if info.is_null() {
        return;
    }
    let Some((process, system)) = simone_core::cpu::affinity_masks() else { return };
    if let Some((mask, count)) = simone_core::cpu::restricted_view(process, system) {
        // SAFETY: the title passes a `SYSTEM_INFO` (48 bytes), which the host has filled in.
        unsafe {
            info.add(24).cast::<usize>().write_unaligned(mask as usize);
            info.add(32).cast::<u32>().write_unaligned(count);
        }
    }
}

/// `GetSystemInfo`: the host's answer, with the processors of the process's
/// affinity mask when the mask is a restriction (`SIMONE_CPU_RESERVE`): the
/// host counts the machine's processors, and a title sizes its pools from it.
pub extern "system" fn GetSystemInfo(info: *mut u8) {
    host!("kernel32.dll", "GetSystemInfo": extern "system" fn(*mut u8))(info);
    restrict_system_info(info);
}

/// `GetNativeSystemInfo`: as [`GetSystemInfo`].
pub extern "system" fn GetNativeSystemInfo(info: *mut u8) {
    host!("kernel32.dll", "GetNativeSystemInfo": extern "system" fn(*mut u8))(info);
    restrict_system_info(info);
}

/// `ALL_PROCESSOR_GROUPS`.
const ALL_PROCESSOR_GROUPS: u16 = 0xffff;

/// `GetActiveProcessorCount(group)`: the host's answer, or the process's
/// processors for group 0 and all groups when its affinity mask is a
/// restriction.
pub extern "system" fn GetActiveProcessorCount(group: u16) -> u32 {
    let host = host!("kernel32.dll", "GetActiveProcessorCount": extern "system" fn(u16) -> u32)(group);
    if group != 0 && group != ALL_PROCESSOR_GROUPS {
        return host;
    }
    match simone_core::cpu::affinity_masks().and_then(|(process, system)| simone_core::cpu::restricted_view(process, system)) {
        // (A machine of more than one group is not described by one group's mask: left as it is.)
        Some((_, count)) if u64::from(host) <= 64 => count,
        _ => host,
    }
}

/// `GetProcessAffinityMask`: the host's answer, and for this process with
/// the processor split (`SIMONE_CPU_SPLIT`) the title's processors as the
/// process's mask: what the host answered with the mask that the split
/// replaces. A title that places threads by this mask then stays on those.
pub extern "system" fn GetProcessAffinityMask(process: *mut c_void, mask: *mut usize, system: *mut usize) -> i32 {
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let done = get(process, mask, system);
    let view = simone_core::cpu::title_view();
    let own = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    if done != 0 && view != 0 && process == own && !mask.is_null() {
        // SAFETY: the host has just written the mask there.
        unsafe { mask.write_unaligned(simone_core::cpu::viewed(mask.read_unaligned() as u64, view) as usize) };
    }
    done
}

/// Whether a thread's `mask` names a processor that the title may not have
/// with the processor split (`view`: the title's processors; 0: no split).
/// With the affinity mask the host refused such a mask itself (a thread's
/// mask must lie in its process's). With the split the process's mask is
/// the machine's, so the host would take it, and a mask of reserved
/// processors alone would put the thread there against the CPU sets.
fn outside_view(mask: u64, view: u64) -> bool {
    view != 0 && mask & !view != 0
}

/// Refuses a thread's mask as the host does ([`outside_view`]): the last
/// error is `ERROR_INVALID_PARAMETER`.
fn refuse_mask() {
    /// `ERROR_INVALID_PARAMETER`.
    const INVALID_PARAMETER: u32 = 87;
    host!("kernel32.dll", "SetLastError": extern "system" fn(u32))(INVALID_PARAMETER);
}

/// `RelationProcessorCore`.
const CORE: u32 = 0;
/// `RelationCache`.
const CACHE: u32 = 2;

/// The host's description of itself by `relation`
/// (`GetLogicalProcessorInformationEx`): of each entry, its bytes.
fn described(relation: u32) -> Option<Vec<Vec<u8>>> {
    let describe = host!("kernel32.dll", "GetLogicalProcessorInformationEx": extern "system" fn(u32, *mut u8, *mut u32) -> i32);
    let mut len = 0u32;
    describe(relation, std::ptr::null_mut(), &mut len);
    // (In 8-byte words: the entries hold 8-byte masks.)
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    if len == 0 || describe(relation, words.as_mut_ptr().cast(), &mut len) == 0 {
        return None;
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect();
    let mut entries = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let size = word(&bytes, at + 4, 4) as usize;
        if size < 8 || at + size > bytes.len() {
            return None;
        }
        if word(&bytes, at, 4) as u32 == relation {
            entries.push(bytes[at..at + size].to_vec());
        }
        at += size;
    }
    Some(entries)
}

/// The `n` bytes of `bytes` at `at` as a number.
fn word(bytes: &[u8], at: usize, n: usize) -> u64 {
    bytes[at..at + n].iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b))
}

/// The host's cores: of each, its efficiency class and its processors.
fn classed_cores() -> Result<Vec<(u8, u64)>, NoCores> {
    /// A `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` of a core with one group:
    /// relationship and size, flags, efficiency class, 20 reserved bytes,
    /// the group count at 30, the group's mask at 32 and its number at 40.
    const ENTRY: usize = 48;
    let mut found = Vec::new();
    for entry in described(CORE).ok_or(NoCores::NotTold)? {
        if entry.len() < ENTRY {
            return Err(NoCores::NotTold);
        }
        if word(&entry, 30, 2) != 1 || word(&entry, 40, 2) != 0 {
            return Err(NoCores::Groups);
        }
        found.push((entry[9], word(&entry, 32, 8)));
    }
    Ok(found)
}

/// The host's better cores, as a mask of their processors: of its cores of
/// the fastest class, those under the largest third-level cache where the
/// sizes of those caches differ (a processor with the stacked cache on one
/// half of its cores), else all of that class. `None` where the host does
/// not describe its cores or has several processor groups.
fn better() -> Option<u64> {
    /// A cache's entry: its level at 8, its size at 12, its processors'
    /// mask at 40 and their group at 48.
    const ENTRY: usize = 56;
    let cores = classed_cores().ok()?;
    let fastest = cores.iter().map(|core| core.0).max()?;
    let fast = cores.iter().filter(|core| core.0 == fastest).fold(0, |all, core| all | core.1);
    // (size, the processors under it) of each third-level cache over them.
    let caches: Vec<(u64, u64)> = described(CACHE)
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.len() >= ENTRY && entry[8] == 3 && word(entry, 48, 2) == 0)
        .map(|entry| (word(entry, 12, 4), word(entry, 40, 8)))
        .filter(|cache| cache.1 & fast != 0)
        .collect();
    let largest = caches.iter().map(|cache| cache.0).max();
    let under = caches.iter().filter(|cache| Some(cache.0) == largest).fold(0, |all, cache| all | cache.1);
    Some(if under & fast != 0 { under & fast } else { fast })
}

/// What `SIMONE_CORES` asks for (the module's text).
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Fast,
    Title,
    Free,
}

/// The mode, read when first asked ([`start`]).
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("SIMONE_CORES").as_deref().map(str::trim) {
            Ok("title") => Mode::Title,
            Ok("free") => Mode::Free,
            Ok("fast") | Err(_) => Mode::Fast,
            Ok(other) => {
                tracing::warn!("thread placement: SIMONE_CORES={other} is none of fast, title and free; fast is used");
                Mode::Fast
            }
        };
        if mode == Mode::Free {
            tracing::info!("thread placement: SIMONE_CORES=free; nothing is bound");
        }
        mode
    })
}

/// Reads the mode and, in [`Mode::Fast`], which processors threads are
/// bound to, and has the layer's frame threads bound as they start. Called
/// once, before any title code runs.
pub fn start() {
    // (The thread groups' sums and the look for the host's background threads.)
    simone_gpu::threadgroups::start();
    if bound_to().is_some() {
        simone_gpu::on_frame_thread(frame_thread);
        #[cfg(feature = "diagnostics")]
        simone_gpu::on_report(report);
    }
}

/// The processors the title's threads and the layer's frame threads are
/// bound to (the module's text): in [`Mode::Fast`] the host's better cores
/// within the process's processors, where they are fewer than those;
/// otherwise none, and nothing is bound.
fn bound_to() -> Option<usize> {
    static BOUND: OnceLock<Option<usize>> = OnceLock::new();
    *BOUND.get_or_init(|| if mode() == Mode::Fast { chosen() } else { None })
}

fn chosen() -> Option<usize> {
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    if get(process, &mut allowed, &mut system) == 0 {
        tracing::warn!("thread placement: the host would not say the process's processors; nothing is bound");
        return None;
    }
    let Some(better) = better() else {
        tracing::info!("thread placement: the host does not describe its cores in one group; nothing is bound");
        return None;
    };
    // (With the processor split, the title's processors: the process's mask is the machine's then.)
    let allowed = simone_core::cpu::viewed(allowed as u64, simone_core::cpu::title_view()) as usize;
    // (Inside what the process was started with.)
    let wanted = better & allowed as u64;
    if wanted == 0 || wanted == allowed as u64 {
        tracing::info!(
            processors = listed(allowed as u64),
            "thread placement: the host's cores are all alike to the process; nothing is bound"
        );
        return None;
    }
    tracing::info!(
        bound = listed(wanted),
        free = listed(allowed as u64),
        "thread placement: the title's threads and the layer's frame threads are bound to the host's better cores \
         as each starts; every other thread (pipeline compiles, the layer's writers, storage and XMA, the host \
         libraries' threads) runs on all of the process's processors"
    );
    Some(wanted as usize)
}

/// Whose a bound thread is.
#[derive(Clone, Copy)]
enum Side {
    Title,
    Layer,
}

/// Threads bound so far: the title's, the layer's frame threads; and binds
/// the host refused.
static BOUND_THREADS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Binds `thread` to [`bound_to`]'s processors, if any.
fn bind(thread: *mut c_void, side: Side) {
    let Some(mask) = bound_to() else { return };
    let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    if set(thread, mask) == 0 {
        if BOUND_THREADS[2].fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                error = %std::io::Error::last_os_error(),
                "thread placement: the host refused to bind a thread; it runs on all of the process's processors"
            );
        }
        return;
    }
    BOUND_THREADS[side as usize].fetch_add(1, Relaxed);
}

fn current_thread() -> *mut c_void {
    host!("kernel32.dll", "GetCurrentThread": extern "system" fn() -> *mut c_void)()
}

/// Binds the calling thread, one that runs title code, where the title's
/// threads run (the module's text). Called first by such a thread.
pub fn title_thread() {
    simone_gpu::threadgroups::title_thread();
    bind(current_thread(), Side::Title);
}

/// [`title_thread`] for a thread of the layer's that does a frame's work
/// (`simone_gpu::on_frame_thread`).
fn frame_thread() {
    bind(current_thread(), Side::Layer);
}

/// The report's line, when threads were bound since the last one.
#[cfg(feature = "diagnostics")]
fn report() {
    static SAID: Mutex<[u64; 3]> = Mutex::new([0; 3]);
    let now: [u64; 3] = std::array::from_fn(|i| BOUND_THREADS[i].load(Relaxed));
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if *said == now {
        return;
    }
    *said = now;
    tracing::debug!(
        "thread placement: bound to the better cores so far: {} title threads, {} of the layer's frame threads; \
         {} binds refused",
        now[0],
        now[1],
        now[2]
    );
}

/// `CREATE_SUSPENDED`.
const CREATE_SUSPENDED: u32 = 4;

/// A title image's new thread, bound where the title's threads run (the
/// module's text) before it runs: created suspended, bound, then let go
/// unless the title asked for it suspended.
pub extern "system" fn CreateThread(
    attributes: *const c_void,
    stack: usize,
    start: *const c_void,
    parameter: *mut c_void,
    flags: u32,
    id: *mut u32,
) -> *mut c_void {
    let create = host!("kernel32.dll", "CreateThread": extern "system" fn(*const c_void, usize, *const c_void, *mut c_void, u32, *mut u32) -> *mut c_void);
    let counted = simone_gpu::threadgroups::counted();
    if bound_to().is_none() && !counted {
        return create(attributes, stack, start, parameter, flags, id);
    }
    let thread = create(attributes, stack, start, parameter, flags | CREATE_SUSPENDED, id);
    if thread.is_null() {
        return thread;
    }
    bind(thread, Side::Title);
    if counted {
        // (Before it runs: what it is seen to be later is not lost to this note.)
        simone_gpu::threadgroups::note_new(thread_id(thread), simone_gpu::threadgroups::Group::Title);
    }
    if flags & CREATE_SUSPENDED == 0 {
        host!("kernel32.dll", "ResumeThread": extern "system" fn(*mut c_void) -> u32)(thread);
    }
    thread
}

/// A title image's mask for a thread: in [`Mode::Fast`] not passed on (the
/// module's text; the answer is the mask the thread is taken to have, the
/// better cores); in the other modes the host's call as it is.
pub extern "system" fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize {
    static SAID: std::sync::Once = std::sync::Once::new();
    match bound_to() {
        Some(bound) => {
            SAID.call_once(|| {
                tracing::debug!(
                    asked = listed(mask as u64),
                    "thread placement: a title image places a thread with SetThreadAffinityMask; not passed on"
                )
            });
            bound
        }
        None if outside_view(mask as u64, simone_core::cpu::title_view()) => {
            refuse_mask();
            0
        }
        None => host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize)(thread, mask),
    }
}

/// The id of `thread` (0: the host would not say).
fn thread_id(thread: *mut c_void) -> u32 {
    host!("kernel32.dll", "GetThreadId": extern "system" fn(*mut c_void) -> u32)(thread)
}

fn host_cores() -> Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    // (efficiency class, the core's processors)
    let found = classed_cores()?;
    // On a host with two kinds of core, the faster kind (the higher class).
    let fastest = found.iter().map(|core| core.0).max().ok_or(NoCores::NotTold)?;
    let mut masks: Vec<u64> = found.iter().filter(|core| core.0 == fastest && core.1 != 0).map(|core| core.1).collect();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() < CONSOLE_PROCESSORS {
        return Err(NoCores::Few(masks.len()));
    }
    Ok(std::array::from_fn(|k| masks[k]))
}

/// The processors of `mask` as text: "8-12", "0-7, 13".
fn listed(mask: u64) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut n = 0;
    while n < 64 {
        if mask >> n & 1 == 0 {
            n += 1;
            continue;
        }
        let first = n;
        while n < 64 && mask >> n & 1 == 1 {
            n += 1;
        }
        out.push(if n - 1 == first { format!("{first}") } else { format!("{first}-{}", n - 1) });
    }
    out.join(", ")
}

/// What the layer does with a mask the title places a thread with, in
/// [`Mode::Title`].
enum Placed {
    /// A mask of console processors: these host processors.
    Host(u64),
    /// A mask of console processors on a host with no core for each: the
    /// thread is not placed.
    Dropped,
    /// Not console processors (no processor, or one past the console's:
    /// the title's mask of "all", which it makes from the host's own
    /// count): to the host as it is.
    AsItIs,
}

fn placed(mask: u64) -> Placed {
    if mask == 0 || mask >> CONSOLE_PROCESSORS != 0 {
        return Placed::AsItIs;
    }
    match cores() {
        Ok(cores) => Placed::Host(
            (0..CONSOLE_PROCESSORS).filter(|k| mask >> k & 1 == 1).fold(0, |host, k| host | cores[k]),
        ),
        Err(_) => Placed::Dropped,
    }
}

/// Says each mask of console processors the title places threads with once,
/// with what became of it.
fn said(mask: u64, host: Option<u64>, done: bool) {
    static SAID: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.contains(&mask) {
        return;
    }
    said.push(mask);
    match host {
        Some(host) => tracing::debug!(
            console = listed(mask),
            host = listed(host),
            accepted = done,
            "thread placement: the title places a thread on console processors; it runs on the host's"
        ),
        None => tracing::debug!(console = listed(mask), "thread placement: the title places a thread on console processors; not passed on"),
    }
}

/// The title's placement of a thread: not passed on, or translated from the
/// console's processors to the host's, by the mode (the module's text).
pub extern "system" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
) -> i32 {
    let set = host!("kernel32.dll", "SetThreadGroupAffinity": extern "system" fn(*mut c_void, *const GroupAffinity, *mut GroupAffinity) -> i32);
    if affinity.is_null() {
        return set(thread, affinity, previous);
    }
    // SAFETY: the title passes a `GROUP_AFFINITY`.
    let asked = unsafe { affinity.read_unaligned() };
    let placed = if mode() == Mode::Title { placed(asked.mask as u64) } else { Placed::Dropped };
    // (With the processor split: a mask the host refused with the affinity mask is refused here.)
    let view = simone_core::cpu::title_view();
    let host_mask = match placed {
        Placed::AsItIs => Some(asked.mask as u64),
        Placed::Host(mask) => Some(mask),
        Placed::Dropped => None,
    };
    if asked.group == 0 && host_mask.is_some_and(|mask| outside_view(mask, view)) {
        refuse_mask();
        return 0;
    }
    match placed {
        Placed::AsItIs => set(thread, affinity, previous),
        Placed::Host(mask) => {
            // (The group as the title has it: it reads the thread's own
            // first, and the cores are all of group 0.)
            let host = GroupAffinity { mask: mask as usize, ..asked };
            let done = set(thread, &host, previous);
            said(asked.mask as u64, Some(mask), done != 0);
            done
        }
        Placed::Dropped => {
            said(asked.mask as u64, None, true);
            if previous.is_null() {
                return 1;
            }
            // What the thread has, as the call would have told it.
            let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
            get(thread, previous)
        }
    }
}

/// `THREAD_PRIORITY_ABOVE_NORMAL`.
const ABOVE_NORMAL: i32 = 1;
/// `THREAD_PRIORITY_TIME_CRITICAL`.
const TIME_CRITICAL: i32 = 15;

/// The most usable processors at which the cap holds unless asked
/// otherwise: the count of a six-core processor with two hardware threads a
/// core. A processor with more has room for the title's highest threads.
const CAP_PROCESSORS: usize = 12;

/// A title image's priority for a thread, held at above normal at most
/// ([`capped`]) by `SIMONE_TITLE_PRIORITY_CAP` ([`priority_cap`]). The
/// title lifts some of its job threads to highest. On the console each has
/// cores set apart for it, but on a PC of few cores they take the processor
/// from the threads the title waits on in a frame, and the frame waits on
/// threads that cannot run. Time critical passes as asked: it is the level
/// of the title's audio mixer, which must not run late, and a thread cannot
/// be told for the title's audio at the call.
///
/// The title imports this from `api-ms-win-core-processthreads-l1-1-0.dll`
/// (as its video library does), which this module serves.
///
/// A thread the audio module marked as an audio thread of the title
/// ([`exempt_audio_thread`]) is not capped: its request passes as asked
/// ([`held`]).
pub extern "system" fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32 {
    let set = host!("kernel32.dll", "SetThreadPriority": extern "system" fn(*mut c_void, i32) -> i32);
    if !priority_cap() {
        return set(thread, grouped(thread, priority, priority));
    }
    let mut audio = false;
    let held = held(priority, || {
        audio = is_exempt_in(&AUDIO_THREAD_IDS, thread_id(thread));
        audio
    });
    count_priority(priority, held, audio);
    set(thread, grouped(thread, priority, held))
}

/// The group a thread of the title is seen to be of by the priority the
/// title asks for it (`simone_gpu::threadgroups`): time critical is its
/// audio mixer's level, as are the title's audio threads whatever they ask
/// (`audio`, [`exempt_audio_thread`]); highest (and the levels between) is
/// what it lifts its job threads to. Another request says nothing.
fn asked_group(asked: i32, audio: bool) -> Option<simone_gpu::threadgroups::Group> {
    use simone_gpu::threadgroups::Group;
    if asked == TIME_CRITICAL || (audio && (ABOVE_NORMAL..TIME_CRITICAL).contains(&asked)) {
        Some(Group::Urgent)
    } else if asked > ABOVE_NORMAL && asked < TIME_CRITICAL {
        Some(Group::Jobs)
    } else {
        None
    }
}

/// With the thread groups in use (`simone_gpu::threadgroups::counted`): the
/// title's thread is noted by what it `asked` ([`asked_group`]), and the
/// priority the host is given in place of `held` is a record thread's with
/// `SIMONE_RECORD_PRIORITY`, or a job thread's with `SIMONE_JOB_PRIORITY`.
/// Without them: `held`, at the cost of one check.
fn grouped(thread: *mut c_void, asked: i32, held: i32) -> i32 {
    if !simone_gpu::threadgroups::counted() {
        return held;
    }
    let id = thread_id(thread);
    let group = asked_group(asked, is_exempt_in(&AUDIO_THREAD_IDS, id));
    if let Some(group) = group {
        simone_gpu::threadgroups::note(id, group);
    }
    simone_gpu::threadgroups::title_priority(id, group, held)
}

/// What a request of the title for `priority` is held at under the cap:
/// [`capped`], but as asked for an audio thread (`audio` is asked only when
/// the cap would change the request, so the common request costs no look).
///
/// The rule for the cap and the audio module's raise
/// (`super::audio::mark_audio_thread`, `SIMONE_AUDIO_PRIORITY`): the cap acts
/// on a thread until the audio module marks it. The mark raises a thread
/// that runs below the audio priority (a thread the cap held at above
/// normal too), and from then on the cap leaves that thread's requests
/// alone, so that a later "highest" of the title does not lower it to above
/// normal again.
fn held(priority: i32, audio: impl FnOnce() -> bool) -> i32 {
    let capped = capped(priority);
    if capped != priority && audio() { priority } else { capped }
}

/// The most threads the cap leaves alone for the audio module: the four it
/// raises at most (`super::audio`'s `MARKED_THREADS`) and as many it finds
/// at the audio priority or above.
const AUDIO_THREADS: usize = 8;

/// The ids of the title's audio threads the cap leaves alone (0: free).
static AUDIO_THREAD_IDS: [std::sync::atomic::AtomicU32; AUDIO_THREADS] =
    [const { std::sync::atomic::AtomicU32::new(0) }; AUDIO_THREADS];

/// Takes the thread `id` out of the cap for the rest of the run: the audio
/// module raised it for audio work with a deadline, or found it at the audio
/// priority or above. False when [`AUDIO_THREADS`] others are out already
/// (the cap then still holds this thread's later requests).
// (Its caller is compiled only for a Windows build that is not a test.)
#[cfg_attr(any(test, not(windows)), allow(dead_code))]
pub(crate) fn exempt_audio_thread(id: u32) -> bool {
    simone_gpu::threadgroups::audio_thread(id);
    exempt_in(&AUDIO_THREAD_IDS, id)
}

/// [`exempt_audio_thread`] on `table`.
fn exempt_in(table: &[std::sync::atomic::AtomicU32], id: u32) -> bool {
    if id == 0 {
        return false;
    }
    for slot in table {
        match slot.compare_exchange(0, id, Relaxed, Relaxed) {
            Ok(_) => return true,
            Err(there) if there == id => return true,
            Err(_) => {}
        }
    }
    false
}

/// Whether the thread `id` is in `table` (0, an id that could not be read, is not).
fn is_exempt_in(table: &[std::sync::atomic::AtomicU32], id: u32) -> bool {
    id != 0 && table.iter().any(|slot| slot.load(Relaxed) == id)
}

/// `priority` held at above normal at most: highest (and the levels between
/// it and time critical, which a process of a normal class cannot have)
/// become above normal. Time critical, the lower levels and the background
/// mode's begin and end (`0x10000`, `0x20000`) pass as they are.
fn capped(priority: i32) -> i32 {
    if priority > ABOVE_NORMAL && priority < TIME_CRITICAL { ABOVE_NORMAL } else { priority }
}

/// The title's priority requests so far, those of them the cap changed, and
/// those it left as asked for an audio thread.
static PRIORITY_CALLS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The least time between two lines of [`count_priority`], in ms.
const PRIORITY_SAY_MS: u64 = 60_000;

/// Counts a request under the cap, and says the counts in the log when a
/// request was changed: at the first one, then at most once a minute (the
/// title sets most of its priorities as its threads start). A request left
/// as asked for an audio thread (`audio`) has a line of its own, the first
/// four times.
fn count_priority(asked: i32, held: i32, audio: bool) {
    let calls = PRIORITY_CALLS[0].fetch_add(1, Relaxed) + 1;
    if audio {
        let passed = PRIORITY_CALLS[2].fetch_add(1, Relaxed) + 1;
        if passed <= 4 {
            tracing::info!(
                "thread priority cap: a request of the title for {asked} passed as asked, because the thread is \
                 an audio thread (SIMONE_AUDIO_PRIORITY)"
            );
        }
        return;
    }
    if asked == held {
        return;
    }
    let changed = PRIORITY_CALLS[1].fetch_add(1, Relaxed) + 1;
    // (ms since the first request, + 1: 0 is "nothing said yet".)
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    static SAID_AT: AtomicU64 = AtomicU64::new(0);
    let now = EPOCH.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1;
    let said = SAID_AT.load(Relaxed);
    if !due(said, now) || SAID_AT.compare_exchange(said, now, Relaxed, Relaxed).is_err() {
        return;
    }
    tracing::info!(
        "thread priority cap: {changed} of the title's {calls} requests so far were held at above normal (the \
         last one asked for {asked})"
    );
}

/// Whether a line of [`count_priority`] is due at `now` (ms, not 0), the
/// last one said at `said` (0: none yet).
fn due(said: u64, now: u64) -> bool {
    said == 0 || now.saturating_sub(said) >= PRIORITY_SAY_MS
}

/// `SIMONE_TITLE_PRIORITY_CAP`, read at the title's first request: as
/// asked, or by the processors the process may use
/// (`simone_core::cpu::usable_processors`, after `SIMONE_CPU_RESERVE`).
fn priority_cap() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let value = std::env::var("SIMONE_TITLE_PRIORITY_CAP").ok();
        let asked = match parse_priority_cap(value.as_deref()) {
            Ok(asked) => asked,
            Err(text) => {
                tracing::warn!(
                    value = text,
                    "SIMONE_TITLE_PRIORITY_CAP: none of 0, off, 1 and on; the processor count decides"
                );
                None
            }
        };
        let processors = simone_core::cpu::usable_processors();
        let on = priority_cap_on(asked, processors);
        if on {
            tracing::info!(
                processors,
                "thread priority cap: on. The title's threads run at above normal at most (time critical is \
                 kept, for its audio). SIMONE_TITLE_PRIORITY_CAP=0 passes its priorities on as asked"
            );
        } else {
            tracing::info!(
                processors,
                "thread priority cap: off. The title's threads run at the priorities it asks for (asked with \
                 SIMONE_TITLE_PRIORITY_CAP=0, or more than {CAP_PROCESSORS} usable processors; \
                 SIMONE_TITLE_PRIORITY_CAP=1 holds them at above normal)"
            );
        }
        on
    })
}

/// Whether the cap holds: as `asked` ([`parse_priority_cap`]), else with
/// [`CAP_PROCESSORS`] usable processors or fewer.
fn priority_cap_on(asked: Option<bool>, processors: usize) -> bool {
    asked.unwrap_or(processors <= CAP_PROCESSORS)
}

/// `Some(false)` for `0` or another off word, `Some(true)` for `1` or
/// another on word, `None` (by the processors) unset or empty; the text if
/// it is none of them.
fn parse_priority_cap(value: Option<&str>) -> Result<Option<bool>, String> {
    let Some(text) = value.map(str::trim).filter(|v| !v.is_empty()) else { return Ok(None) };
    match text.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Ok(Some(false)),
        "1" | "on" | "true" | "yes" => Ok(Some(true)),
        _ => Err(text.to_owned()),
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "placement",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-processthreads-*",
            "api-ms-win-core-sysinfo-*",
            "api-ms-win-core-kernel32-legacy-*",
        ],
        exports: vec![
            hle_export!(SetThreadGroupAffinity),
            hle_export!(SetThreadAffinityMask),
            hle_export!(CreateThread),
            hle_export!(GetSystemInfo),
            hle_export!(GetNativeSystemInfo),
            hle_export!(GetActiveProcessorCount),
            hle_export!(GetProcessAffinityMask),
            hle_export!(SetThreadPriority),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cores of a Ryzen 5 5600: six cores of two processors each, the
    /// siblings next to each other.
    fn six_cores() -> Vec<u64> {
        (0..6).map(|k| 0b11u64 << (2 * k)).collect()
    }

    #[test]
    fn the_title_s_priorities_are_held_at_above_normal_but_time_critical() {
        // Highest, and the levels only a realtime class has.
        for asked in 2..15 {
            assert_eq!(capped(asked), 1, "{asked}");
        }
        // Time critical (the audio mixer's), the lower levels and the background mode.
        for asked in [15, 1, 0, -1, -2, -15, 0x10000, 0x20000] {
            assert_eq!(capped(asked), asked, "{asked}");
        }
    }

    /// The cap and the audio module's raise on one thread: the cap holds the
    /// title's "highest" at above normal until the thread is marked, the mark
    /// raises it, and the cap then leaves that thread's requests alone.
    #[test]
    fn an_audio_thread_is_out_of_the_cap_and_no_other_thread_is() {
        use std::sync::atomic::AtomicU32;
        let table: [AtomicU32; AUDIO_THREADS] = [const { AtomicU32::new(0) }; AUDIO_THREADS];
        let (mixer, job) = (4242u32, 77u32);
        // Before the mark: the title's "highest" for the mixer is held at above normal.
        assert_eq!(held(2, || is_exempt_in(&table, mixer)), 1);
        // The audio module finds the thread below its priority (2), raises it and marks it.
        let raise = crate::modules::audio::audio_thread_priority(2, 1, 0);
        assert_eq!(raise, Some(2));
        assert!(exempt_in(&table, mixer));
        // After the mark: the title's "highest" passes, so the raise is not undone.
        assert_eq!(held(2, || is_exempt_in(&table, mixer)), 2);
        // The title's own lower request and time critical pass as asked, as for every thread.
        assert_eq!(held(0, || is_exempt_in(&table, mixer)), 0);
        assert_eq!(held(15, || is_exempt_in(&table, mixer)), 15);
        // A job thread stays under the cap.
        assert_eq!(held(2, || is_exempt_in(&table, job)), 1);
        // A request the cap does not change does not ask for the thread at all.
        assert_eq!(held(1, || panic!("no look for a request the cap leaves")), 1);
        assert_eq!(held(-2, || panic!("no look for a request the cap leaves")), -2);
    }

    #[test]
    fn the_threads_out_of_the_cap_are_few_and_each_is_there_once() {
        use std::sync::atomic::AtomicU32;
        let table: [AtomicU32; AUDIO_THREADS] = [const { AtomicU32::new(0) }; AUDIO_THREADS];
        // An id that could not be read is never out of the cap.
        assert!(!exempt_in(&table, 0));
        assert!(!is_exempt_in(&table, 0));
        for id in 1..=AUDIO_THREADS as u32 {
            assert!(exempt_in(&table, id * 4));
            // A second mark of the same thread takes no second place.
            assert!(exempt_in(&table, id * 4));
        }
        assert_eq!(table.iter().filter(|slot| slot.load(Relaxed) != 0).count(), AUDIO_THREADS);
        // The table is full: one more thread stays under the cap.
        assert!(!exempt_in(&table, 999));
        assert!(!is_exempt_in(&table, 999));
        assert!(is_exempt_in(&table, 4));
    }

    /// The processor split on a six-core processor: the title's processors
    /// are 0 to 9, and the process's mask is the machine's.
    #[test]
    fn a_mask_outside_the_title_s_processors_is_refused_with_the_split() {
        let view = 0x3ff;
        // Inside the title's processors: passed on.
        assert!(!outside_view(0x3ff, view));
        assert!(!outside_view(0x1, view));
        // A reserved processor alone, or beside the title's: refused, as the host refused it with the mask.
        assert!(outside_view(0x400, view));
        assert!(outside_view(0xc00, view));
        assert!(outside_view(0xfff, view));
        // No split: the host decides.
        assert!(!outside_view(0xfff, 0));
        assert!(!outside_view(0x400, 0));
    }

    #[test]
    fn a_thread_of_the_title_is_grouped_by_the_priority_it_asks_for() {
        use simone_gpu::threadgroups::Group;
        // Time critical: the audio mixer's level.
        assert_eq!(asked_group(15, false), Some(Group::Urgent));
        // Highest and the levels a realtime class has: the job threads.
        assert_eq!(asked_group(2, false), Some(Group::Jobs));
        assert_eq!(asked_group(14, false), Some(Group::Jobs));
        // An audio thread of the title is no job thread.
        assert_eq!(asked_group(2, true), Some(Group::Urgent));
        assert_eq!(asked_group(1, true), Some(Group::Urgent));
        // What says nothing: above normal and lower, and the background mode.
        for asked in [1, 0, -1, -2, -15, 0x10000, 0x20000] {
            assert_eq!(asked_group(asked, false), None, "{asked}");
        }
        assert_eq!(asked_group(0, true), None);
    }

    /// The title's `GetProcessAffinityMask` import resolves to this module's.
    #[test]
    fn the_title_s_process_mask_import_is_ours() {
        let ours = GetProcessAffinityMask as *const () as usize;
        for dll in ["kernel32.dll", "KERNELBASE.dll"] {
            assert_eq!(crate::registry::lookup(dll, "GetProcessAffinityMask"), Some(ours), "{dll}");
        }
    }

    #[test]
    fn the_priority_cap_is_as_asked_or_left_to_the_processors() {
        assert_eq!(parse_priority_cap(None), Ok(None));
        assert_eq!(parse_priority_cap(Some("  ")), Ok(None));
        for on in ["1", "on", " TRUE ", "yes"] {
            assert_eq!(parse_priority_cap(Some(on)), Ok(Some(true)), "{on:?}");
        }
        for off in ["0", "off", " Off\r", "false", "no"] {
            assert_eq!(parse_priority_cap(Some(off)), Ok(Some(false)), "{off:?}");
        }
        assert_eq!(parse_priority_cap(Some("x")), Err("x".to_owned()));
    }

    /// Unset, the cap holds with 12 usable processors or fewer; asked, on every count.
    #[test]
    fn the_priority_cap_is_by_the_processors_unless_asked() {
        // A Ryzen 5 5600, whole and with `SIMONE_CPU_RESERVE=1`.
        assert!(priority_cap_on(None, 12));
        assert!(priority_cap_on(None, 10));
        assert!(!priority_cap_on(None, 16));
        assert!(priority_cap_on(Some(true), 16));
        assert!(!priority_cap_on(Some(false), 6));
    }

    #[test]
    fn a_line_of_the_cap_s_counts_is_due_first_and_then_once_a_minute() {
        assert!(due(0, 1));
        assert!(!due(1, 2));
        assert!(!due(1, PRIORITY_SAY_MS));
        assert!(due(1, PRIORITY_SAY_MS + 1));
    }

    /// The title imports `SetThreadPriority` from this API set (read from its
    /// import table): the name resolves to this module's function.
    #[test]
    fn the_title_s_set_thread_priority_import_is_ours() {
        let ours = SetThreadPriority as *const () as usize;
        for dll in ["api-ms-win-core-processthreads-l1-1-0.dll", "kernel32.dll", "KERNELBASE.dll"] {
            assert_eq!(crate::registry::lookup(dll, "SetThreadPriority"), Some(ours), "{dll}");
        }
    }

    #[test]
    fn the_reserve_is_a_whole_number_from_0_to_64() {
        assert_eq!(parse_reserve(None), Ok(0));
        assert_eq!(parse_reserve(Some("")), Ok(0));
        assert_eq!(parse_reserve(Some(" 2 ")), Ok(2));
        assert_eq!(parse_reserve(Some("0")), Ok(0));
        assert_eq!(parse_reserve(Some("64")), Ok(64));
        for bad in ["65", "-1", "1.5", "two", "1c"] {
            assert_eq!(parse_reserve(Some(bad)), Err(bad.to_owned()), "{bad}");
        }
    }

    #[test]
    fn one_core_takes_both_siblings_of_the_last_core() {
        let r = reserve_mask(&six_cores(), 0xfff, 1).expect("a reserve");
        assert_eq!(r, Reserve { mask: 0x3ff, left_out: 0xc00, cores: 1 });
    }

    #[test]
    fn two_cores_leave_eight_processors() {
        let r = reserve_mask(&six_cores(), 0xfff, 2).expect("a reserve");
        assert_eq!(r.mask, 0xff);
        assert_eq!(r.mask.count_ones(), 8);
        assert_eq!(r.left_out, 0xf00);
        assert_eq!(r.cores, 2);
    }

    #[test]
    fn at_least_four_cores_stay() {
        // Asked for 4 of 6: only 2 can go.
        let r = reserve_mask(&six_cores(), 0xfff, 4).expect("a reserve");
        assert_eq!(r.mask, 0xff);
        assert_eq!(r.cores, 2);
        // Four cores: none can go.
        assert_eq!(reserve_mask(&six_cores()[..4], 0xff, 1), None);
        assert_eq!(reserve_mask(&six_cores()[..4], 0xff, 99), None);
    }

    #[test]
    fn nothing_asked_changes_nothing() {
        assert_eq!(reserve_mask(&six_cores(), 0xfff, 0), None);
        assert_eq!(reserve_mask(&[], 0, 2), None);
    }

    #[test]
    fn a_second_run_with_the_inherited_mask_changes_nothing() {
        let first = reserve_mask(&six_cores(), 0xfff, 2).expect("a reserve");
        assert_eq!(reserve_mask(&six_cores(), first.mask, 2), None);
        // A larger ask the second time is held to the same four cores.
        assert_eq!(reserve_mask(&six_cores(), first.mask, 4), None);
    }

    #[test]
    fn cores_without_pairs_and_unsorted_input_work() {
        // Eight cores of one processor each, given out of order.
        let cores: Vec<u64> = [5u64, 0, 7, 2, 1, 6, 3, 4].iter().map(|k| 1 << k).collect();
        let r = reserve_mask(&cores, 0xff, 2).expect("a reserve");
        assert_eq!(r.mask, 0x3f);
        assert_eq!(r.left_out, 0xc0);
    }

    #[test]
    fn a_process_already_narrowed_only_loses_what_it_has() {
        // The process has processors 0 to 9 (five cores); the last core is not in it already.
        let r = reserve_mask(&six_cores(), 0x3ff, 2);
        // Taking the last two cores leaves 4 cores of 0x3ff: allowed.
        assert_eq!(r, Some(Reserve { mask: 0xff, left_out: 0x300, cores: 2 }));
    }
}
