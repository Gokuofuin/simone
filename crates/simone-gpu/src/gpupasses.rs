//! The card's time by pass (`SIMONE_GPU_PASSES`): a timestamp at each pass
//! boundary of the host command lists, and every few seconds a log report of
//! the heaviest passes of the title's frame. Nothing is done without the
//! switch: each place that calls into this module costs one load of a cached
//! flag ([`on`]).
//!
//! It uses the machinery of [`crate::cardzones`]: a pass starts with a mark
//! (one timestamp of the card's clock in the list's query heap), the list's
//! close resolves all of them into a read-back buffer, and the landing of the
//! list's flight reads them. The time of a pass is the time between its mark
//! and the next pass's mark (or the list's close).
//!
//! How passes are cut (the key of a pass decides where one ends):
//!
//! - draws and `ExecuteIndirect` calls that draw: a run with the same set of
//!   render targets and depth texture, in the same render phase of the title
//!   ([`crate::cardzones::title_records`]);
//! - compute dispatches (also indirect ones): a run of them, in one phase,
//!   whatever their programs are, until work of another kind comes;
//! - copies (`CopyResource`, `CopyTextureRegion`), resolves and clears: each
//!   a run of its own kind;
//! - work of the layer's own ([`crate::cardzones::own`] and the layer's own
//!   lists, [`crate::cardzones::layer`]): one pass for each kind of work, named
//!   by the layer ("simone: ...").
//!
//! Barriers, state changes and everything else recorded between two of these
//! belong to the pass that is open. Work that no timestamp covers (the frame
//! generation's lists, a present, the time between lists) is not in a pass:
//! the report's coverage line says how much that is.
//!
//! Passes are summed by the queue and the pass's signature (its kind, targets
//! as sizes and formats, the title's phase, and for compute the first
//! program). All passes of one signature are one row of the report, however
//! many a frame has. The report sums these over its window (every
//! `SIMONE_GPU_PASSES` seconds, 10 for `1`) and divides by the presents of the
//! window ([`frame`]). The lists of two frames can land in turn (the title
//! records the next frame while the last lists of this one run), so the frame
//! a pass was recorded in is not used to count frames.
//!
//! After the rows of the passes the report has one row for each render phase
//! of the title (`gpu phase`), with the time of its draws, compute
//! dispatches, copies, resolves and clears, and one row for all work of the
//! layer's own.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::cardzones::Mark;
use crate::host::HostList;
use crate::pipeline::host::HostPipeline;

/// Seconds between two reports for `SIMONE_GPU_PASSES=1`.
const DEFAULT_SECONDS: u64 = 10;
/// The passes a report lists.
const TOP: usize = 70;
/// Most pipelines one pass counts apart; the rest are counted as others.
const PROGRAMS_PER_PASS: usize = 64;
/// Most pass identities one window keeps (a safety net against signatures
/// that change with every frame).
const IDENTITIES: usize = 8192;
/// Marks (passes) a list's query heap holds, at least and at most.
const MARKS_LEAST: usize = 511;
const MARKS_MOST: usize = 4095;

/// What `SIMONE_GPU_PASSES` asks: the seconds between reports, 0 for off.
fn parse(value: &str) -> Result<u64, ()> {
    let value = value.trim().to_ascii_lowercase();
    match value.as_str() {
        "" | "0" | "off" | "false" | "no" => Ok(0),
        "1" | "on" | "true" | "yes" => Ok(DEFAULT_SECONDS),
        other => match other.parse::<u64>() {
            Ok(seconds) => Ok(seconds.clamp(2, 3600)),
            Err(_) => Err(()),
        },
    }
}

/// The seconds between reports (0: off), read once.
fn seconds() -> u64 {
    static SECONDS: OnceLock<u64> = OnceLock::new();
    *SECONDS.get_or_init(|| match std::env::var("SIMONE_GPU_PASSES") {
        Err(_) => 0,
        Ok(value) => parse(&value).unwrap_or_else(|()| {
            tracing::warn!(value, "SIMONE_GPU_PASSES: not 0, 1 or a number of seconds; the card's time by pass stays off");
            0
        }),
    })
}

/// Whether the card's time is taken by pass (`SIMONE_GPU_PASSES`, not 0).
/// The front end asks too, for its detour of the title's render phases.
#[inline(always)]
pub fn on() -> bool {
    seconds() != 0
}

/// The presents so far: the frame a pass is recorded in.
static FRAME: AtomicU64 = AtomicU64::new(0);

/// At each frame presented.
#[inline]
pub(crate) fn frame() {
    FRAME.fetch_add(1, Relaxed);
}

/// The presents so far (0 with the passes off): the frame that is recorded
/// now, for the probe's arms (`crate::order`).
#[inline]
pub(crate) fn frame_now() -> u64 {
    FRAME.load(Relaxed)
}

/// Passes not taken since the last report because their list was full.
static DROPPED: AtomicU64 = AtomicU64::new(0);
/// The most passes any list wanted to take (the ones it took and the ones it
/// dropped): the next query heaps are made for it.
static WANTED: AtomicU32 = AtomicU32::new(0);

/// How many marks a list's query heap is made for: what the lists wanted
/// so far, in powers of two, at least [`MARKS_LEAST`] and at most
/// [`MARKS_MOST`] (a heap holds the marks and two more timestamps).
pub(crate) fn marks_per_list() -> usize {
    let wanted = WANTED.load(Relaxed) as usize;
    (wanted + 2)
        .next_power_of_two()
        .clamp(MARKS_LEAST + 1, MARKS_MOST + 1)
        - 1
}

/// A list took no more marks: `wanted` is how many it would have taken.
pub(crate) fn dropped(wanted: usize) {
    DROPPED.fetch_add(1, Relaxed);
    WANTED.fetch_max(wanted.min(u32::MAX as usize) as u32, Relaxed);
}

/// What a pass is made of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Draws,
    Compute,
    Copies,
    Resolves,
    Clears,
    /// Work of the layer's own, named.
    Own,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Draws => "draws",
            Kind::Compute => "compute",
            Kind::Copies => "copies",
            Kind::Resolves => "resolves",
            Kind::Clears => "clears",
            Kind::Own => "simone",
        }
    }
}

/// What a call counts for in the open pass.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Count {
    Draw,
    Dispatch,
    Copy,
}

/// A pipeline of a pass: its identity, its name, and its calls.
struct Program {
    id: usize,
    name: &'static str,
    calls: u32,
}

/// One pass of one list, as recorded: what it is and what it holds.
pub(crate) struct PassInfo {
    kind: Kind,
    /// The count of presents when it was recorded.
    frame: u64,
    /// The targets of draws ("1920x1080 R8G8B8A8_UNORM, depth ..."), the name
    /// of work of the layer's own, else empty.
    desc: Cow<'static, str>,
    /// The title's render phase while it was recorded.
    phase: Option<&'static str>,
    /// Compute: the program of the first dispatch.
    first: Option<&'static str>,
    sig: u64,
    draws: u32,
    indirects: u32,
    dispatches: u32,
    copies: u32,
    programs: Vec<Program>,
    /// Calls of pipelines past [`PROGRAMS_PER_PASS`].
    others: u32,
    /// With the probe (`crate::order`, `SIMONE_SYNC_PROBE`), for a pass of a
    /// phase it watches: the arm the pass was recorded in, and the calls of
    /// the pass with a barrier of the probe's in front.
    arm: Option<crate::order::Arm>,
    points: u32,
}

fn hash_of(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for &b in *part {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        h = (h ^ 0xff).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

impl PassInfo {
    fn new(
        kind: Kind,
        desc: Cow<'static, str>,
        phase: Option<&'static str>,
        first: Option<&'static str>,
    ) -> PassInfo {
        let sig = hash_of(&[
            &[kind as u8],
            desc.as_bytes(),
            phase.unwrap_or("").as_bytes(),
            if kind == Kind::Compute {
                first.unwrap_or("").as_bytes()
            } else {
                b""
            },
        ]);
        PassInfo {
            kind,
            frame: FRAME.load(Relaxed),
            desc,
            phase,
            first,
            sig,
            draws: 0,
            indirects: 0,
            dispatches: 0,
            copies: 0,
            programs: Vec::new(),
            others: 0,
            arm: None,
            points: 0,
        }
    }

    /// The pass of work that a list's first mark stands for when no pass
    /// began it: what the title records before its first draw or dispatch.
    pub(crate) fn lead() -> PassInfo {
        PassInfo::new(
            Kind::Own,
            Cow::Borrowed("layer: list start, before a draw or dispatch"),
            None,
            None,
        )
    }

    /// The pass of work of the layer's own under `name`.
    pub(crate) fn own(name: &'static str) -> PassInfo {
        PassInfo::new(Kind::Own, Cow::Borrowed(name), None, None)
    }

    /// One more call. `program`: the pipeline's identity, and a way to its
    /// name, which is asked for the first call of the pipeline in the pass
    /// only.
    fn note(&mut self, what: Count, program: Option<(usize, impl FnOnce() -> &'static str)>) {
        match what {
            Count::Draw => self.draws += 1,
            Count::Dispatch => self.dispatches += 1,
            Count::Copy => self.copies += 1,
        }
        let Some((id, name)) = program else { return };
        if let Some(p) = self.programs.iter_mut().find(|p| p.id == id) {
            p.calls += 1;
        } else if self.programs.len() < PROGRAMS_PER_PASS {
            self.programs.push(Program {
                id,
                name: name(),
                calls: 1,
            });
        } else {
            self.others += 1;
        }
    }
}

/// A pass key: what ends the open pass when it changes. Never 0.
fn key_of(kind: Kind, what: u64, scope: Option<&'static str>) -> u64 {
    let scope = scope.map_or(0, |s| s.as_ptr() as u64);
    ((u64::from(kind as u8) << 56) ^ what.rotate_left(13) ^ scope.rotate_left(32))
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        | 1
}

/// In a draw state's `bind`, before the draw or dispatch it prepares: the
/// call is counted in its pass, and a new pass begins when the kind, the
/// targets (`targets_key`) or the title's phase are not the open pass's.
/// `targets` makes the key's text, only when a pass begins.
///
/// With the probe (`crate::order`, `SIMONE_SYNC_PROBE`), a call of a phase it
/// watches is in a pass of the probe's arm (a pass ends where the arm
/// changes). Whether the caller records the probe's barrier in front of the
/// call: the call is then counted as one with a barrier.
pub(crate) fn bind(
    list: &HostList,
    p: &HostPipeline,
    compute: bool,
    targets_key: u64,
    targets: impl FnOnce() -> String,
) -> bool {
    let scope = crate::cardzones::scope();
    let (kind, what, count) = if compute {
        (Kind::Compute, 0, Count::Dispatch)
    } else {
        (Kind::Draws, targets_key, Count::Draw)
    };
    let probed = crate::order::probe_call(scope, compute);
    // (The arm in the key: 0 with no probe, so the keys are as before.)
    let what = what ^ probed.map_or(0, |(arm, _)| (arm as u64 + 1) << 48);
    // The pipeline's own number for the run (`crate::pipeline::release::Slot::id`).
    let id = p.pso.id();
    let mut point = false;
    crate::cardzones::pass(
        list,
        key_of(kind, what, scope),
        || {
            let desc = if compute {
                Cow::Borrowed("")
            } else {
                Cow::Owned(targets())
            };
            let first = compute.then(|| crate::cardzones::last_program(p));
            let mut info = PassInfo::new(kind, desc, scope, first);
            info.arm = probed.map(|(arm, _)| arm);
            (Cow::Borrowed(kind.label()), info)
        },
        |info| {
            info.note(count, Some((id, || crate::cardzones::last_program(p))));
            // (Only in a pass of the probe's: a list with no room for the
            // pass's mark has the call in another pass, with no barrier.)
            if info.arm.is_some() && probed.is_some_and(|(_, point)| point) {
                info.points += 1;
                point = true;
            }
        },
    );
    point
}

/// After an indirect execution was prepared: the call that `bind` counted
/// as a draw or a dispatch is one of the pass's indirect executions.
pub(crate) fn indirect(list: &HostList, compute: bool) {
    crate::cardzones::open_pass(list, |info| {
        let counted = if compute {
            &mut info.dispatches
        } else {
            &mut info.draws
        };
        *counted = counted.saturating_sub(1);
        info.indirects += 1;
    });
}

/// Before a copy, a resolve or a clear (`kind`) is recorded into `list`.
pub(crate) fn other(list: &HostList, kind: Kind) {
    if !on() {
        return;
    }
    let scope = crate::cardzones::scope();
    crate::cardzones::pass(
        list,
        key_of(kind, 0, scope),
        || {
            (
                Cow::Borrowed(kind.label()),
                PassInfo::new(kind, Cow::Borrowed(""), scope, None),
            )
        },
        |info| info.note(Count::Copy, None::<(usize, fn() -> &'static str)>),
    );
}

/// Before work of the layer's own is recorded into `list` under `name`.
pub(crate) fn own(list: &HostList, name: &'static str) {
    crate::cardzones::pass(
        list,
        key_of(Kind::Own, name.as_ptr() as u64, None),
        || (Cow::Borrowed(name), PassInfo::own(name)),
        |_| {},
    );
}

/// A DXGI format's name; the common ones of targets.
fn format_name(format: i32) -> Cow<'static, str> {
    Cow::Borrowed(match format {
        0 => "UNKNOWN",
        1 => "R32G32B32A32_TYPELESS",
        2 => "R32G32B32A32_FLOAT",
        6 => "R32G32B32_FLOAT",
        9 => "R16G16B16A16_TYPELESS",
        10 => "R16G16B16A16_FLOAT",
        11 => "R16G16B16A16_UNORM",
        15 => "R32G32_TYPELESS",
        16 => "R32G32_FLOAT",
        19 => "R32G8X24_TYPELESS",
        20 => "D32_FLOAT_S8X24_UINT",
        23 => "R10G10B10A2_TYPELESS",
        24 => "R10G10B10A2_UNORM",
        26 => "R11G11B10_FLOAT",
        27 => "R8G8B8A8_TYPELESS",
        28 => "R8G8B8A8_UNORM",
        29 => "R8G8B8A8_UNORM_SRGB",
        31 => "R8G8B8A8_SNORM",
        33 => "R16G16_TYPELESS",
        34 => "R16G16_FLOAT",
        35 => "R16G16_UNORM",
        39 => "R32_TYPELESS",
        40 => "D32_FLOAT",
        41 => "R32_FLOAT",
        42 => "R32_UINT",
        44 => "R24G8_TYPELESS",
        45 => "D24_UNORM_S8_UINT",
        48 => "R8G8_TYPELESS",
        49 => "R8G8_UNORM",
        53 => "R16_TYPELESS",
        54 => "R16_FLOAT",
        55 => "D16_UNORM",
        56 => "R16_UNORM",
        60 => "R8_TYPELESS",
        61 => "R8_UNORM",
        87 => "B8G8R8A8_UNORM",
        90 => "B8G8R8A8_TYPELESS",
        91 => "B8G8R8A8_UNORM_SRGB",
        other => return Cow::Owned(format!("f{other}")),
    })
}

/// A target's size and format as the text of a pass's signature.
pub(crate) fn target_text(width: u64, height: u32, format: i32) -> String {
    format!("{width}x{height} {}", format_name(format))
}

/// The text of a pass's targets: each as its size and format, and `depth`
/// the same, after a semicolon.
pub(crate) fn targets_text(targets: &[String], depth: Option<String>) -> String {
    let mut text = if targets.is_empty() {
        "no target".to_owned()
    } else {
        targets.join(", ")
    };
    if let Some(depth) = depth {
        text.push_str("; depth ");
        text.push_str(&depth);
    }
    text
}

/// One pass's sums over the window, by identity.
struct Agg {
    kind: Kind,
    desc: Cow<'static, str>,
    phase: Option<&'static str>,
    first: Option<&'static str>,
    ticks: u64,
    longest: u64,
    occurrences: u64,
    draws: u64,
    indirects: u64,
    dispatches: u64,
    copies: u64,
    /// Where in its frame (its queue's passes in order of running) it was, summed.
    order_sum: u64,
    programs: HashMap<&'static str, u64>,
}

/// A host queue's part of the window.
#[derive(Default)]
struct QueueSums {
    /// The frame whose passes are landing, and whether one is.
    frame: u64,
    started: bool,
    /// Passes of each signature in the frame so far.
    seen: HashMap<u64, u32>,
    /// Passes in the frame so far.
    order: u32,
    /// The open frame's first and last timestamp.
    lo: u64,
    hi: u64,
    /// Over the window: the ticks from the first to the last timestamp of
    /// each frame, of all lists, of all passes.
    span_ticks: u64,
    list_ticks: u64,
    pass_ticks: u64,
    passes: u64,
}

struct Window {
    since: Instant,
    /// The presents at the window's start ([`FRAME`]).
    first_frame: u64,
    queues: [QueueSums; 2],
    aggs: HashMap<(usize, u64), Agg>,
    /// Ticks of passes past [`IDENTITIES`].
    overflow_ticks: u64,
}

impl Window {
    fn new() -> Window {
        Window {
            since: Instant::now(),
            first_frame: FRAME.load(Relaxed),
            queues: Default::default(),
            aggs: HashMap::new(),
            overflow_ticks: 0,
        }
    }

    /// The window again from now, the open frames of the queues kept.
    fn restart(&mut self) {
        let mut queues: [QueueSums; 2] = Default::default();
        for (new, old) in queues.iter_mut().zip(&mut self.queues) {
            (new.frame, new.started, new.seen, new.order) = (
                old.frame,
                old.started,
                std::mem::take(&mut old.seen),
                old.order,
            );
            (new.lo, new.hi) = (old.lo, old.hi);
        }
        *self = Window {
            since: Instant::now(),
            first_frame: FRAME.load(Relaxed),
            queues,
            aggs: HashMap::new(),
            overflow_ticks: 0,
        };
    }
}

static WINDOW: Mutex<Option<Window>> = Mutex::new(None);

/// A list landed on host queue `queue` (`crate::cardzones::landed`): `marks`
/// are its marks, `t` its timestamps (one more than the marks: the close's).
pub(crate) fn landed(queue: usize, marks: &[Mark], t: &[u64]) {
    let n = marks.len();
    if n == 0 || t.len() <= n {
        return;
    }
    let mut guard = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    let w = guard.get_or_insert_with(Window::new);
    w.queues[queue].list_ticks += t[n].saturating_sub(t[0]);
    let mut i = 0;
    while i < n {
        let Some(info) = &marks[i].pass else {
            i += 1;
            continue;
        };
        let end = (i + 1..n).find(|&j| marks[j].pass.is_some()).unwrap_or(n);
        let (from, to) = (t[i], t[end].max(t[i]));
        let ticks = to - from;
        let q = &mut w.queues[queue];
        if !q.started || q.frame != info.frame {
            if q.started {
                q.span_ticks += q.hi.saturating_sub(q.lo);
                if queue == crate::queues::GRAPHICS {
                    crate::order::probe_span(q.frame, q.hi.saturating_sub(q.lo));
                }
            }
            // The graphics queue's frames bound the window.
            if queue == crate::queues::GRAPHICS
                && seconds() != 0
                && w.since.elapsed() >= Duration::from_secs(seconds())
            {
                report(w);
                w.restart();
                crate::shadowhalf::window();
                crate::twinfill::window();
                crate::sharpen::window();
                crate::copyback::backqueue::window();
            }
            let q = &mut w.queues[queue];
            (q.frame, q.started, q.order) = (info.frame, true, 0);
            q.seen.clear();
            (q.lo, q.hi) = (from, to);
        } else {
            q.lo = q.lo.min(from);
            q.hi = q.hi.max(to);
        }
        if let Some(arm) = info.arm {
            let calls: u64 = [info.draws, info.dispatches, info.indirects].map(u64::from).iter().sum();
            let compute = info.kind == Kind::Compute;
            crate::order::probe_pass(queue, arm, compute, ticks, calls, u64::from(info.points));
        }
        let q = &mut w.queues[queue];
        *q.seen.entry(info.sig).or_insert(0) += 1;
        let order = q.order;
        q.order += 1;
        q.pass_ticks += ticks;
        q.passes += 1;
        let key = (queue, info.sig);
        if !w.aggs.contains_key(&key) && w.aggs.len() >= IDENTITIES {
            w.overflow_ticks += ticks;
        } else {
            let agg = w.aggs.entry(key).or_insert_with(|| Agg {
                kind: info.kind,
                desc: info.desc.clone(),
                phase: info.phase,
                first: info.first,
                ticks: 0,
                longest: 0,
                occurrences: 0,
                draws: 0,
                indirects: 0,
                dispatches: 0,
                copies: 0,
                order_sum: 0,
                programs: HashMap::new(),
            });
            agg.ticks += ticks;
            agg.longest = agg.longest.max(ticks);
            agg.occurrences += 1;
            agg.draws += u64::from(info.draws);
            agg.indirects += u64::from(info.indirects);
            agg.dispatches += u64::from(info.dispatches);
            agg.copies += u64::from(info.copies);
            agg.order_sum += u64::from(order);
            for p in &info.programs {
                *agg.programs.entry(p.name).or_default() += u64::from(p.calls);
            }
        }
        i = end;
    }
}

/// A pass's name for the report.
fn name_of(a: &Agg) -> String {
    let phase = a.phase.map_or(String::new(), |p| format!("[{p}] "));
    match a.kind {
        Kind::Draws => format!("{phase}draws into {}", a.desc),
        Kind::Compute => format!("{phase}compute from {}", a.first.unwrap_or("?")),
        Kind::Own => format!(
            "simone: {}",
            a.desc.strip_prefix("layer: ").unwrap_or(&a.desc)
        ),
        other => format!("{phase}{}", other.label()),
    }
}

/// The window's report: a line of sums, and a line for each of the heaviest
/// [`TOP`] passes.
fn report(w: &Window) {
    let frames = presents(w.first_frame, FRAME.load(Relaxed));
    if frames == 0 {
        return;
    }
    let seconds = w.since.elapsed().as_secs_f64();
    let frames_f = frames as f64;
    let clock = |queue: usize| {
        crate::host::host()
            .and_then(|h| h.queue_clock(queue))
            .map(|(_, hz)| hz)
            .filter(|&hz| hz != 0)
    };
    let hz = [clock(0), clock(1)];
    let ms_of =
        |queue: usize, ticks: u64| hz[queue].map_or(0.0, |hz| ticks as f64 * 1e3 / hz as f64);
    let names = ["graphics queue", "compute queue"];
    let mut sums: Vec<String> = Vec::new();
    let mut total_ms = 0.0;
    for (queue, q) in w.queues.iter().enumerate() {
        if q.passes == 0 {
            continue;
        }
        let queue_frames = frames_f;
        let (passes, lists, span) = (
            ms_of(queue, q.pass_ticks),
            ms_of(queue, q.list_ticks),
            ms_of(queue, q.span_ticks),
        );
        if queue == crate::queues::GRAPHICS {
            total_ms = passes;
        }
        sums.push(format!(
            "{}: passes {:.2} ms a frame in {:.0} passes, lists {:.2} ms, span from the first list's start to the last list's end {:.2} ms, \
             passes are {:.1}% of the lists' time and {:.1}% of the span",
            names[queue],
            passes / queue_frames,
            q.passes as f64 / queue_frames,
            lists / queue_frames,
            span / queue_frames,
            100.0 * passes / lists.max(f64::MIN_POSITIVE),
            100.0 * passes / span.max(f64::MIN_POSITIVE),
        ));
    }
    let mut rows: Vec<(f64, &(usize, u64), &Agg)> = w
        .aggs
        .iter()
        .map(|(k, a)| (ms_of(k.0, a.ticks), k, a))
        .collect();
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    let top_ms: f64 = rows
        .iter()
        .take(TOP)
        .filter(|r| r.1.0 == crate::queues::GRAPHICS)
        .map(|r| r.0)
        .sum();
    let distinct = rows.len();
    tracing::info!(
        "gpu passes (SIMONE_GPU_PASSES), {frames} frames in {seconds:.1} s, {distinct} pass identities, passes not taken \
         (list full) {} (a list's heap holds {} passes): {}; the top {} of the graphics queue are {:.1}% of its passes' time; \
         work no list's timestamps cover (frame generation, presents, idle) is outside these sums",
        DROPPED.swap(0, Relaxed),
        marks_per_list(),
        sums.join("; "),
        TOP.min(distinct),
        100.0 * top_ms / total_ms.max(f64::MIN_POSITIVE),
    );
    if w.overflow_ticks > 0 {
        tracing::info!(
            "gpu passes: {:.2} ms a frame is in passes past the {IDENTITIES} identities the window keeps",
            ms_of(crate::queues::GRAPHICS, w.overflow_ticks) / frames_f
        );
    }
    for (rank, (ms, key, a)) in rows.iter().take(TOP).enumerate() {
        let mut programs: Vec<(&&str, &u64)> = a.programs.iter().collect();
        programs.sort_by(|x, y| y.1.cmp(x.1).then(x.0.cmp(y.0)));
        let top: Vec<String> = programs
            .iter()
            .take(3)
            .map(|(n, c)| format!("{n} x{:.1}", **c as f64 / a.occurrences as f64))
            .collect();
        let occ = a.occurrences as f64;
        tracing::info!(
            "gpu pass {:>2}: {:.3} ms a frame ({:.1}% of the graphics passes), {:.3} ms each, longest {:.3} ms, {:.2} a frame, \
             {} [{}], at {:.0} of its frame, a frame: draws {:.1} ei {:.1} dispatches {:.1} copies {:.1}, top: {}",
            rank + 1,
            ms / frames_f,
            100.0 * ms / total_ms.max(f64::MIN_POSITIVE),
            ms / occ,
            ms_of(key.0, a.longest),
            occ / frames_f,
            name_of(a),
            ["graphics", "compute"][key.0],
            a.order_sum as f64 / occ,
            a.draws as f64 / frames_f,
            a.indirects as f64 / frames_f,
            a.dispatches as f64 / frames_f,
            a.copies as f64 / frames_f,
            if top.is_empty() {
                "none".to_owned()
            } else {
                top.join(", ")
            },
        );
    }
    // The same time by the title's render phase.
    let mut groups: HashMap<(usize, &str), [f64; 6]> = HashMap::new();
    for (ms, key, a) in &rows {
        let group = if a.kind == Kind::Own {
            "simone's own work"
        } else {
            a.phase.unwrap_or("no phase")
        };
        groups.entry((key.0, group)).or_default()[kind_column(a.kind)] += ms;
    }
    let mut groups: Vec<((usize, &str), [f64; 6])> = groups.into_iter().collect();
    groups.sort_by(|a, b| b.1.iter().sum::<f64>().total_cmp(&a.1.iter().sum::<f64>()));
    for ((queue, group), by_kind) in groups {
        let all: f64 = by_kind.iter().sum();
        tracing::info!(
            "gpu phase: {:.3} ms a frame ({:.1}% of the graphics passes), {group} [{}]: draws {:.3}, compute {:.3}, \
             copies {:.3}, resolves {:.3}, clears {:.3}, simone {:.3}",
            all / frames_f,
            100.0 * all / total_ms.max(f64::MIN_POSITIVE),
            ["graphics", "compute"][queue],
            by_kind[0] / frames_f,
            by_kind[1] / frames_f,
            by_kind[2] / frames_f,
            by_kind[3] / frames_f,
            by_kind[4] / frames_f,
            by_kind[5] / frames_f,
        );
    }
}

/// The presents of a window: the count at its end less the count at its
/// start.
fn presents(first: u64, now: u64) -> u64 {
    now.saturating_sub(first)
}

/// The column of a kind in a phase's row of the report.
fn kind_column(kind: Kind) -> usize {
    match kind {
        Kind::Draws => 0,
        Kind::Compute => 1,
        Kind::Copies => 2,
        Kind::Resolves => 3,
        Kind::Clears => 4,
        Kind::Own => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_a_flag_or_seconds() {
        assert_eq!(parse(""), Ok(0));
        assert_eq!(parse("0"), Ok(0));
        assert_eq!(parse("off"), Ok(0));
        assert_eq!(parse("1"), Ok(DEFAULT_SECONDS));
        assert_eq!(parse(" On "), Ok(DEFAULT_SECONDS));
        assert_eq!(parse("30"), Ok(30));
        assert_eq!(parse("2"), Ok(2));
        assert_eq!(parse("999999"), Ok(3600));
        assert_eq!(parse("fast"), Err(()));
        assert_eq!(parse("-4"), Err(()));
    }

    #[test]
    fn keys_differ_by_kind_targets_and_phase() {
        let a = key_of(Kind::Draws, 7, None);
        assert_ne!(a, 0);
        assert_eq!(a, key_of(Kind::Draws, 7, None));
        assert_ne!(a, key_of(Kind::Draws, 8, None));
        assert_ne!(a, key_of(Kind::Compute, 7, None));
        assert_ne!(a, key_of(Kind::Draws, 7, Some("phase 3")));
        assert_ne!(key_of(Kind::Copies, 0, None), key_of(Kind::Clears, 0, None));
    }

    #[test]
    fn signatures_ignore_counts_and_follow_what_the_pass_is() {
        let mut a = PassInfo::new(
            Kind::Draws,
            Cow::Borrowed("1920x1080 R8G8B8A8_UNORM"),
            Some("phase 1"),
            None,
        );
        let b = PassInfo::new(
            Kind::Draws,
            Cow::Borrowed("1920x1080 R8G8B8A8_UNORM"),
            Some("phase 1"),
            Some("ps x"),
        );
        a.note(Count::Draw, Some((1, || "ps a")));
        assert_eq!(
            a.sig, b.sig,
            "draws: the first program is not in the signature"
        );
        let c = PassInfo::new(
            Kind::Draws,
            Cow::Borrowed("1280x720 R8G8B8A8_UNORM"),
            Some("phase 1"),
            None,
        );
        assert_ne!(a.sig, c.sig);
        let x = PassInfo::new(Kind::Compute, Cow::Borrowed(""), None, Some("cs 1"));
        let y = PassInfo::new(Kind::Compute, Cow::Borrowed(""), None, Some("cs 2"));
        assert_ne!(x.sig, y.sig, "compute: the first program is");
    }

    #[test]
    fn a_pass_counts_calls_by_pipeline_up_to_its_cap() {
        let mut p = PassInfo::new(Kind::Draws, Cow::Borrowed(""), None, None);
        for _ in 0..3 {
            p.note(Count::Draw, Some((1, || "ps a")));
        }
        p.note(Count::Dispatch, Some((2, || "cs b")));
        assert_eq!((p.draws, p.dispatches, p.programs.len()), (3, 1, 2));
        assert_eq!(p.programs[0].calls, 3);
        for id in 10..10 + PROGRAMS_PER_PASS + 5 {
            p.note(Count::Draw, Some((id, || "ps many")));
        }
        assert_eq!(p.programs.len(), PROGRAMS_PER_PASS);
        assert_eq!(p.others, 7);
    }

    #[test]
    fn the_heap_grows_with_what_lists_wanted() {
        assert_eq!(marks_per_list(), MARKS_LEAST);
        dropped(700);
        assert_eq!(marks_per_list(), 1023);
        dropped(100_000);
        assert_eq!(marks_per_list(), MARKS_MOST);
    }

    #[test]
    fn a_window_counts_its_presents_and_a_kind_has_its_column() {
        assert_eq!(presents(10, 110), 100);
        assert_eq!(presents(10, 10), 0);
        assert_eq!(presents(10, 3), 0, "never below zero");
        let kinds = [
            Kind::Draws,
            Kind::Compute,
            Kind::Copies,
            Kind::Resolves,
            Kind::Clears,
            Kind::Own,
        ];
        let mut columns: Vec<usize> = kinds.iter().map(|&k| kind_column(k)).collect();
        columns.sort_unstable();
        assert_eq!(columns, [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn names_say_what_a_pass_is() {
        let agg = |kind, desc: &'static str, phase| Agg {
            kind,
            desc: Cow::Borrowed(desc),
            phase,
            first: Some("cs 1234"),
            ticks: 0,
            longest: 0,
            occurrences: 1,
            draws: 0,
            indirects: 0,
            dispatches: 0,
            copies: 0,
            order_sum: 0,
            programs: HashMap::new(),
        };
        assert_eq!(
            name_of(&agg(Kind::Draws, "no target", None)),
            "draws into no target"
        );
        assert_eq!(
            name_of(&agg(Kind::Compute, "", Some("phase 2"))),
            "[phase 2] compute from cs 1234"
        );
        assert_eq!(
            name_of(&agg(Kind::Own, "layer: texture uploads", None)),
            "simone: texture uploads"
        );
        assert_eq!(name_of(&agg(Kind::Clears, "", None)), "clears");
        assert_eq!(targets_text(&[], None), "no target");
        assert_eq!(
            targets_text(
                &[target_text(1920, 1080, 28)],
                Some(target_text(1920, 1080, 40))
            ),
            "1920x1080 R8G8B8A8_UNORM; depth 1920x1080 D32_FLOAT"
        );
    }

    /// Frames of the same passes land as the same identities: one for each
    /// signature, however many passes of it a frame has.
    #[test]
    fn passes_are_summed_by_signature() {
        let mark = |info: PassInfo| Mark::for_test(info);
        let frame = |n: u64| {
            let mut a = PassInfo::new(Kind::Draws, Cow::Borrowed("a"), None, None);
            let mut b = PassInfo::new(Kind::Draws, Cow::Borrowed("a"), None, None);
            let mut c = PassInfo::new(Kind::Draws, Cow::Borrowed("b"), None, None);
            for p in [&mut a, &mut b, &mut c] {
                p.frame = n;
                p.note(Count::Draw, Some((1, || "ps x")));
            }
            vec![mark(a), mark(b), mark(c)]
        };
        let mut guard = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(Window::new());
        drop(guard);
        for n in 1..=3 {
            landed(0, &frame(n), &[0, 10, 30, 60]);
        }
        let guard = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        let w = guard.as_ref().unwrap();
        assert_eq!(w.aggs.len(), 2, "a and b");
        let mut counts: Vec<u64> = w.aggs.values().map(|a| a.occurrences).collect();
        counts.sort_unstable();
        assert_eq!(counts, [3, 6], "b one time a frame, a two times");
        assert_eq!(w.queues[0].pass_ticks, 3 * 60);
        assert_eq!(w.queues[0].list_ticks, 3 * 60);
    }
}
