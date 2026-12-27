//! One log line for each frame of the title (`SIMONE_FRAME_TRACE`; nothing
//! otherwise): the time between two presents, and what the layer did in
//! that time, so that a long frame can be laid beside the work that fell
//! into it. The frame line's averages over five seconds cannot say that: a
//! frame of 120 ms among 100 of 40 ms moves them by a millisecond.
//!
//! A frame here is the stretch from one return of the title's present to
//! the next ([`frame`], called where the frame meter counts a frame). The
//! counts ([`Count`]) are relaxed atomics that any thread adds to; each is
//! taken (set to 0) at the present, so a count lands in the frame its add
//! fell into, which for the calls of the title's submitting thread is the
//! frame they belong to. Work of other threads (the DirectStorage workers,
//! the texture thread) is counted in the frame it ran beside.
//!
//! The line also has what the system counts for the whole process over the
//! frame: processor time (how many processors were busy) and page faults.
//! A long frame with few busy processors waited (for the card, the drive,
//! a lock); one with many was short of processors.
//!
//! The line ends with the title's camera (position and heading), where the
//! layer reads one ([`camera`]): a scripted test drive steers by it.
//!
//! Off, each hook is one load of a `OnceLock` and a branch.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

/// What is counted over a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Count {
    /// `ExecuteCommandLists` calls of the title, their microseconds inside
    /// the layer, and the longest one's.
    Executes,
    ExecuteUs,
    ExecuteMostUs,
    /// Microseconds inside the title's present call.
    PresentUs,
    /// Microseconds inside blocking waits for a frame event, and the part
    /// of them asleep until the clock's tick (the frame cap).
    EventWaitUs,
    SleptUs,
    /// Microseconds inside the title's `Wait` and `Signal` calls of a queue.
    QueueWaitUs,
    SignalUs,
    /// Microseconds the title's render thread was blocked for the card's
    /// fence (the detour of the title's fence wait).
    FenceWaitUs,
    /// The title's own `Sleep` calls (its polls), and their microseconds.
    TitleSleeps,
    TitleSleepUs,
    /// `Host::mips_send`: microseconds on the submitting thread, the ops it
    /// took, and the bytes detiled into upload memory for them.
    MipsSendUs,
    MipsOps,
    UploadBytes,
    /// `Host::texture_drain`: microseconds and uploads.
    DrainUs,
    DrainUploads,
    /// Host textures made for a placement by the submitting thread (in a
    /// drain), and the microseconds that took.
    TexturesMadeByDrain,
    TexturesMadeUs,
    /// Level reads asked of the title's files, and their bytes.
    LevelReads,
    LevelReadBytes,
    /// DirectStorage requests finished by the workers, their destination
    /// bytes, and the microseconds the workers were busy with them.
    StorageRequests,
    StorageBytes,
    StorageBusyUs,
    /// DirectStorage requests that a worker took, the microseconds they
    /// waited since the title's Submit (their sum and the longest), and the
    /// most requests that waited for a worker at one time.
    StorageStarts,
    StorageWaitUs,
    StorageWaitMostUs,
    StorageWaiting,
    /// Hand-outs of streamed memory to the title, refusals for the
    /// budget, and the microseconds in the system's commits and decommits
    /// for the arena (under the title's lock).
    StreamHandOuts,
    StreamRefused,
    StreamSystemUs,
    /// The replay pool (`SIMONE_DEFER_RECORD`): microseconds the title's
    /// `ExecuteCommandLists` waited for the pool to finish its lists, the
    /// pool's jobs, the microseconds they ran (all pool threads), and the
    /// longest job's.
    ReplayWaitUs,
    ReplayJobs,
    ReplayRunUs,
    ReplayMostUs,
    /// The processor time of the pool's jobs in microseconds (a job that
    /// runs for longer than its processor time waited for a processor), and
    /// of the longest job ([`longest`]): its processor time and how many
    /// commands it made. Then the jobs that a waiting thread of the title
    /// made itself (no pool thread had started them), and the microseconds
    /// they ran.
    ReplayCpuUs,
    ReplayMostCpu,
    ReplayMostCmds,
    ReplayByWaiter,
    ReplayByWaiterUs,
}

const COUNTS: usize = Count::ReplayByWaiterUs as usize + 1;

static SUMS: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// The stages of the submit path (`crate::submitzones`), by place: the
/// nanoseconds of the frame that runs now.
const STAGES: usize = crate::submitzones::PLACES;
static STAGE_NANOS: [AtomicU64; STAGES] = [const { AtomicU64::new(0) }; STAGES];

/// How many stages a line names: the longest ones.
const STAGES_NAMED: usize = 6;

/// A stage of the submit path at `place` ran for `nanos`
/// (`crate::submitzones`' clock).
pub(crate) fn stage(place: usize, nanos: u64) {
    if on() {
        STAGE_NANOS[place].fetch_add(nanos, Relaxed);
    }
}

/// The longest stages of `nanos` (by place), longest first: at most
/// [`STAGES_NAMED`], none under a tenth of a millisecond. `-` with none.
fn stages_text(nanos: &[u64; STAGES]) -> String {
    let mut order: Vec<usize> = (0..STAGES).filter(|&i| nanos[i] >= 100_000).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(nanos[i]), i));
    if order.is_empty() {
        return "-".into();
    }
    let named: Vec<String> = order
        .iter()
        .take(STAGES_NAMED)
        .map(|&i| {
            format!(
                "{}:{:.2}",
                crate::submitzones::SHORT[i],
                nanos[i] as f64 / 1e6
            )
        })
        .collect();
    named.join(",")
}

/// The title's camera as it was last read ([`camera`]): the bits of its
/// position in the world (x, y, z) and of its heading in degrees.
static CAMERA: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// Whether [`CAMERA`] holds a camera.
static CAMERA_SEEN: AtomicU32 = AtomicU32::new(0);

/// The heading of a camera that looks along `forward` (its x and y in the
/// world, whose third axis is up): degrees from the x axis towards the y
/// axis, above -180 and at most 180.
fn heading_degrees(forward: [f32; 2]) -> f32 {
    forward[1].atan2(forward[0]).to_degrees()
}

/// The title's camera matrix of the frame it draws (rows right, up, back
/// and position in the world), where the layer reads it for frame
/// generation. The line then has the camera's position and heading, which
/// a test drive steers by.
pub fn camera(matrix: &[[f32; 4]; 4]) {
    if !on() {
        return;
    }
    let (back, at) = (matrix[2], matrix[3]);
    let values = [at[0], at[1], at[2], heading_degrees([-back[0], -back[1]])];
    if !values.iter().all(|v| v.is_finite()) {
        return;
    }
    for (kept, v) in CAMERA.iter().zip(values) {
        kept.store(v.to_bits(), Relaxed);
    }
    CAMERA_SEEN.store(1, Relaxed);
}

/// The camera a line names: `x/y/z/heading`, or `-` with none read.
fn camera_text(camera: Option<[f32; 4]>) -> String {
    match camera {
        Some([x, y, z, heading]) => format!("{x:.2}/{y:.2}/{z:.2}/{heading:.1}"),
        None => "-".into(),
    }
}

/// What `SIMONE_FRAME_TRACE` asks for: `None` (unset, empty, `0`, `off`)
/// for no trace, else the least frame time in milliseconds that gets a
/// line (`1`, `on` and `all`: every frame, which is 0 here).
fn parse(value: Option<&str>) -> Option<u32> {
    match value.map(str::trim) {
        None | Some("" | "0" | "off") => None,
        Some("1" | "on" | "all") => Some(0),
        Some(text) => text.parse::<u32>().ok(),
    }
}

/// The least frame time that gets a line, in microseconds, if the trace
/// is on.
fn threshold_us() -> Option<u64> {
    static ON: OnceLock<Option<u64>> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = parse(std::env::var("SIMONE_FRAME_TRACE").ok().as_deref());
        if let Some(ms) = asked {
            tracing::info!(
                "frame trace (SIMONE_FRAME_TRACE): one line for each frame of {ms} ms or longer, with what the layer did \
                 in it. A measurement tool, not for play"
            );
        }
        asked.map(|ms| u64::from(ms) * 1000)
    })
}

/// Whether the trace is on.
pub fn on() -> bool {
    threshold_us().is_some()
}

/// `n` more of `what` in the frame that runs now.
pub fn add(what: Count, n: u64) {
    if on() {
        SUMS[what as usize].fetch_add(n, Relaxed);
    }
}

/// `what` is at least `n` in the frame that runs now.
pub fn most(what: Count, n: u64) {
    if on() {
        SUMS[what as usize].fetch_max(n, Relaxed);
    }
}

/// `what` holds `with` of the longest stretch of the frame that runs now:
/// this stretch took `us` and has `with`. ([`with_of_longest`] reads it.)
pub fn longest(what: Count, us: u64, with: u64) {
    most(what, pack(us, with));
}

/// A time with a figure that belongs to it, in an order that is the order of
/// the times. Each is cut at 32 bits.
fn pack(us: u64, with: u64) -> u64 {
    us.min(u64::from(u32::MAX)) << 32 | with.min(u64::from(u32::MAX))
}

/// The figure of the longest stretch ([`longest`]).
fn with_of_longest(packed: u64) -> u64 {
    packed & u64::from(u32::MAX)
}

/// A moment to measure the processor's ticks against ([`ticks_us`]).
static TICKS_BASE: std::sync::OnceLock<(std::time::Instant, u64)> = std::sync::OnceLock::new();

/// The processor's tick count.
fn ticks() -> u64 {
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

/// The processor time of the calling thread so far, in the processor's
/// ticks: it does not count the time the thread waits for a processor or
/// sleeps. 0 with the trace off.
pub fn thread_ticks() -> u64 {
    if !on() {
        return 0;
    }
    TICKS_BASE.get_or_init(|| (std::time::Instant::now(), ticks()));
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

/// `ticks` of the processor as microseconds, by the rate of the ticks since
/// the first [`thread_ticks`]. 0 while that rate is not known (the first
/// 50 ms).
pub fn ticks_us(ticks_taken: u64) -> u64 {
    let Some(&(then, base)) = TICKS_BASE.get() else {
        return 0;
    };
    micros(
        ticks_taken,
        ticks().wrapping_sub(base),
        then.elapsed().as_micros() as u64,
    )
}

/// `taken` ticks as microseconds, when `ticks` ticks pass in `us`
/// microseconds. 0 when the stretch is too short to give a rate.
fn micros(taken: u64, ticks: u64, us: u64) -> u64 {
    if us < 50_000 || ticks == 0 {
        return 0;
    }
    (u128::from(taken) * u128::from(us) / u128::from(ticks)) as u64
}

/// A stretch being timed into `what` ([`timed`]).
pub struct Timed(Option<(Count, std::time::Instant)>);

/// Times from here until what this returns is dropped, into `what`
/// (microseconds). Nothing when the trace is off.
pub fn timed(what: Count) -> Timed {
    Timed(on().then(|| (what, std::time::Instant::now())))
}

impl Drop for Timed {
    fn drop(&mut self) {
        if let Some((what, since)) = self.0 {
            SUMS[what as usize].fetch_add(since.elapsed().as_micros() as u64, Relaxed);
        }
    }
}

/// A call of the title's frame threads into the layer took `us`
/// (`crate::framewaits::call`).
pub(crate) fn call(what: crate::framewaits::Call, us: u64) {
    use crate::framewaits::Call;
    if !on() {
        return;
    }
    match what {
        Call::Execute => {
            add(Count::Executes, 1);
            add(Count::ExecuteUs, us);
            most(Count::ExecuteMostUs, us);
        }
        Call::Present => add(Count::PresentUs, us),
        Call::EventWait => add(Count::EventWaitUs, us),
        Call::Wait => add(Count::QueueWaitUs, us),
        Call::Signal => add(Count::SignalUs, us),
        Call::EventPoll => {}
    }
}

/// The process's figures at the last present: processor time in
/// microseconds, page faults (the system's wrapping count), draws so far.
struct Before {
    cpu_us: u64,
    faults: u32,
    drawn: u64,
}

static BEFORE: std::sync::Mutex<Option<Before>> = std::sync::Mutex::new(None);
static FRAMES: AtomicU64 = AtomicU64::new(0);

/// The process's processor time so far (user and kernel), in microseconds.
fn process_cpu_us() -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: our own process and four valid out pointers.
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    let micros =
        |t: FILETIME| (u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)) / 10;
    micros(kernel) + micros(user)
}

/// The process's page faults so far (soft and hard, 32 bits that wrap).
fn process_faults() -> u32 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.PageFaultCount
}

/// The figures of one frame's line.
#[derive(Debug, PartialEq)]
struct Line {
    frame: u64,
    gap_us: u64,
    cpu_us: u64,
    faults: u32,
    draws: u64,
    sums: [u64; COUNTS],
    stages: [u64; STAGES],
    /// The title's camera: x, y, z and heading ([`camera`]).
    camera: Option<[f32; 4]>,
    /// With an alternation (`SIMONE_REPLAY_ALTERNATE`,
    /// `SIMONE_RECORD_ALTERNATE`, `SIMONE_SPLIT_ALTERNATE`): whether what
    /// alternates applies from this frame's end on (`crate::threadprio`).
    alternate: Option<bool>,
}

/// The line's text: fixed keys in a fixed order, so that a script reads it
/// by key. Times are in milliseconds, sizes in KiB.
fn text(l: &Line) -> String {
    let s = |c: Count| l.sums[c as usize];
    let ms = |us: u64| us as f64 / 1e3;
    // Processors busy over the frame, from the process's processor time.
    let busy = if l.gap_us == 0 {
        0.0
    } else {
        l.cpu_us as f64 / l.gap_us as f64
    };
    format!(
        "frame trace: n={} gap={:.2} busy={:.2} faults={} draws={} exec={:.2}/{}/{:.2} present={:.2} evwait={:.2} \
         slept={:.2} qwait={:.2} signal={:.2} fence={:.2} tsleep={:.2}/{} mips={:.2}/{}/{} drain={:.2}/{} texmade={}/{:.2} \
         reads={}/{} ds={}/{}/{:.2} dsq={}/{:.2}/{:.2}/{} stream={}/{}/{:.2} replay={:.2}/{}/{:.2}/{:.2} \
         rcpu={:.2}/{:.2}/{}/{}/{:.2} alt={} cam={} stages={}",
        l.frame,
        ms(l.gap_us),
        busy,
        l.faults,
        l.draws,
        ms(s(Count::ExecuteUs)),
        s(Count::Executes),
        ms(s(Count::ExecuteMostUs)),
        ms(s(Count::PresentUs)),
        ms(s(Count::EventWaitUs)),
        ms(s(Count::SleptUs)),
        ms(s(Count::QueueWaitUs)),
        ms(s(Count::SignalUs)),
        ms(s(Count::FenceWaitUs)),
        ms(s(Count::TitleSleepUs)),
        s(Count::TitleSleeps),
        ms(s(Count::MipsSendUs)),
        s(Count::MipsOps),
        s(Count::UploadBytes) >> 10,
        ms(s(Count::DrainUs)),
        s(Count::DrainUploads),
        s(Count::TexturesMadeByDrain),
        ms(s(Count::TexturesMadeUs)),
        s(Count::LevelReads),
        s(Count::LevelReadBytes) >> 10,
        s(Count::StorageRequests),
        s(Count::StorageBytes) >> 10,
        ms(s(Count::StorageBusyUs)),
        s(Count::StorageStarts),
        ms(s(Count::StorageWaitUs)),
        ms(s(Count::StorageWaitMostUs)),
        s(Count::StorageWaiting),
        s(Count::StreamHandOuts),
        s(Count::StreamRefused),
        ms(s(Count::StreamSystemUs)),
        ms(s(Count::ReplayWaitUs)),
        s(Count::ReplayJobs),
        ms(s(Count::ReplayRunUs)),
        ms(s(Count::ReplayMostUs)),
        ms(s(Count::ReplayCpuUs)),
        ms(with_of_longest(s(Count::ReplayMostCpu))),
        with_of_longest(s(Count::ReplayMostCmds)),
        s(Count::ReplayByWaiter),
        ms(s(Count::ReplayByWaiterUs)),
        match l.alternate {
            None => "-",
            Some(true) => "1",
            Some(false) => "0",
        },
        camera_text(l.camera),
        stages_text(&l.stages),
    )
}

/// The title's present returned `gap_us` after the one before: the frame's
/// line, and the counts start again.
pub(crate) fn frame(gap_us: u64) {
    let Some(threshold) = threshold_us() else {
        return;
    };
    let sums: [u64; COUNTS] = std::array::from_fn(|i| SUMS[i].swap(0, Relaxed));
    let stages: [u64; STAGES] = std::array::from_fn(|i| STAGE_NANOS[i].swap(0, Relaxed));
    let now = Before {
        cpu_us: process_cpu_us(),
        faults: process_faults(),
        drawn: crate::draw::drawn(),
    };
    let frame = FRAMES.fetch_add(1, Relaxed) + 1;
    let alternate = crate::threadprio::frame();
    let before = BEFORE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(Before { ..now });
    let Some(before) = before else { return };
    if gap_us < threshold {
        return;
    }
    let seen = CAMERA_SEEN.load(Relaxed) != 0;
    let camera = seen.then(|| CAMERA.each_ref().map(|v| f32::from_bits(v.load(Relaxed))));
    let line = Line {
        frame,
        gap_us,
        cpu_us: now.cpu_us.saturating_sub(before.cpu_us),
        faults: now.faults.wrapping_sub(before.faults),
        draws: now.drawn.saturating_sub(before.drawn),
        sums,
        stages,
        camera,
        alternate,
    };
    tracing::info!("{}", text(&line));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_names_no_trace_every_frame_or_a_least_frame_time() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("  ")] {
            assert_eq!(parse(off), None, "{off:?}");
        }
        for all in ["1", "on", "all", " all "] {
            assert_eq!(parse(Some(all)), Some(0), "{all}");
        }
        assert_eq!(parse(Some("75")), Some(75));
        assert_eq!(parse(Some(" 150 ")), Some(150));
        // Not a number: no trace.
        assert_eq!(parse(Some("long")), None);
        assert_eq!(parse(Some("-5")), None);
    }

    #[test]
    fn a_line_has_its_keys_in_a_fixed_order_with_times_in_milliseconds() {
        let mut sums = [0u64; COUNTS];
        sums[Count::Executes as usize] = 7;
        sums[Count::ExecuteUs as usize] = 12_340;
        sums[Count::ExecuteMostUs as usize] = 9_000;
        sums[Count::PresentUs as usize] = 1_500;
        sums[Count::EventWaitUs as usize] = 20_000;
        sums[Count::SleptUs as usize] = 19_000;
        sums[Count::MipsSendUs as usize] = 2_250;
        sums[Count::MipsOps as usize] = 31;
        sums[Count::UploadBytes as usize] = 3 << 20;
        sums[Count::StorageRequests as usize] = 4;
        sums[Count::StorageBytes as usize] = 2048;
        sums[Count::StorageBusyUs as usize] = 5_000;
        sums[Count::StorageStarts as usize] = 3;
        sums[Count::StorageWaitUs as usize] = 45_000;
        sums[Count::StorageWaitMostUs as usize] = 30_500;
        sums[Count::StorageWaiting as usize] = 17;
        sums[Count::StreamHandOuts as usize] = 9;
        sums[Count::ReplayWaitUs as usize] = 4_000;
        sums[Count::ReplayJobs as usize] = 60;
        sums[Count::ReplayRunUs as usize] = 55_500;
        sums[Count::ReplayMostUs as usize] = 3_250;
        sums[Count::ReplayCpuUs as usize] = 41_000;
        sums[Count::ReplayMostCpu as usize] = pack(3_250, 1_500);
        sums[Count::ReplayMostCmds as usize] = pack(3_250, 812);
        sums[Count::ReplayByWaiter as usize] = 2;
        sums[Count::ReplayByWaiterUs as usize] = 750;
        let mut stages = [0u64; STAGES];
        stages[8] = 6_500_000;
        stages[17] = 12_250_000;
        stages[0] = 99_999;
        let camera = Some([-1234.5, 678.25, 9.0, -90.0]);
        let line = Line {
            frame: 42,
            gap_us: 80_000,
            cpu_us: 400_000,
            faults: 123,
            draws: 5000,
            sums,
            stages,
            camera,
            alternate: Some(true),
        };
        assert_eq!(
            text(&line),
            "frame trace: n=42 gap=80.00 busy=5.00 faults=123 draws=5000 exec=12.34/7/9.00 present=1.50 \
             evwait=20.00 slept=19.00 qwait=0.00 signal=0.00 fence=0.00 tsleep=0.00/0 mips=2.25/31/3072 drain=0.00/0 \
             texmade=0/0.00 reads=0/0 ds=4/2/5.00 dsq=3/45.00/30.50/17 stream=9/0/0.00 \
             replay=4.00/60/55.50/3.25 rcpu=41.00/1.50/812/2/0.75 alt=1 cam=-1234.50/678.25/9.00/-90.0 \
             stages=execute:12.25,steps:6.50"
        );
    }

    #[test]
    fn a_frame_of_no_length_has_no_busy_share() {
        let line = Line {
            frame: 1,
            gap_us: 0,
            cpu_us: 10,
            faults: 0,
            draws: 0,
            sums: [0; COUNTS],
            stages: [0; STAGES],
            camera: None,
            alternate: None,
        };
        assert!(text(&line).contains(" busy=0.00 "));
        // No camera was read, and no stage ran.
        assert!(text(&line).ends_with(" alt=- cam=- stages=-"));
    }

    #[test]
    fn the_figure_of_the_longest_stretch_is_kept_with_its_time() {
        // The longer stretch wins, whatever its figure is.
        let (short, long) = (pack(2_000, 900), pack(5_000, 3));
        assert!(long > short);
        assert_eq!(with_of_longest(short.max(long)), 3);
        // Equal times: the larger figure.
        assert_eq!(with_of_longest(pack(7, 1).max(pack(7, 2))), 2);
        // A figure above 32 bits is cut and does not reach the time.
        assert_eq!(pack(1, u64::MAX) >> 32, 1);
        assert_eq!(pack(u64::MAX, 0) >> 32, u64::from(u32::MAX));
    }

    #[test]
    fn ticks_are_microseconds_by_the_rate_since_the_base() {
        // 3,000 ticks in each microsecond (3 GHz): 6 million ticks are 2 ms.
        assert_eq!(micros(6_000_000, 3_000_000_000, 1_000_000), 2_000);
        // Too short a stretch gives no rate.
        assert_eq!(micros(6_000_000, 30_000_000, 10_000), 0);
        assert_eq!(micros(6_000_000, 0, 1_000_000), 0);
        // Hours of ticks do not overflow.
        assert_eq!(micros(1 << 40, 1 << 44, 3_600_000_000), 225_000_000);
    }

    #[test]
    fn a_heading_is_the_angle_from_the_x_axis_towards_the_y_axis() {
        assert_eq!(heading_degrees([1.0, 0.0]), 0.0);
        assert_eq!(heading_degrees([0.0, 1.0]), 90.0);
        assert_eq!(heading_degrees([0.0, -1.0]), -90.0);
        assert_eq!(heading_degrees([-1.0, 0.0]), 180.0);
        // The length of the vector does not count (a camera that looks down).
        assert!((heading_degrees([0.3, 0.3]) - 45.0).abs() < 1e-4);
    }

    #[test]
    fn a_line_names_the_longest_stages_longest_first() {
        let mut nanos = [0u64; STAGES];
        for (i, n) in nanos.iter_mut().enumerate().take(10) {
            *n = (i as u64 + 1) * 1_000_000;
        }
        // Ten stages ran: the six longest are named, the longest first.
        assert_eq!(
            stages_text(&nanos),
            "preludes:10.00,steps:9.00,stale:8.00,askonce:7.00,earlycopies:6.00,begin:5.00"
        );
        // Two of the same length: in the order of the submit path.
        let mut same = [0u64; STAGES];
        (same[3], same[1]) = (2_000_000, 2_000_000);
        assert_eq!(stages_text(&same), "plan:2.00,sweep:2.00");
    }
}
