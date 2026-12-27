//! Ordering points on the card: what a frame has of them, the changes that
//! take some away, and the probe that measures what one costs.
//!
//! An ordering point is a place in the host's command stream where the card
//! may have to finish what it runs before it goes on: a `Barrier` call, the
//! start of a host list. A frame of the title has several hundred.
//!
//! **Counts** (every build, one INFO line a minute, [`frame`]): the host
//! lists and `ExecuteCommandLists` calls of the submissions, the host
//! `Barrier` calls by who asked for them, the global and texture barriers
//! passed, and what each change below took away.
//!
//! **Changes**, each behind a switch of its own:
//!
//! - `SIMONE_BARRIER_DEDUP` (on unless `0` or `off`): a global barrier of a
//!   host `Barrier` call that has the four values of an earlier one of the
//!   same call is not passed ([`drop_repeats`]). A global barrier names no
//!   resource and changes no layout: it states an order between the work
//!   before the call and the work after it, by its two syncs and two
//!   accesses. No work stands between the entries of one call, so two equal
//!   entries state the same order between the same work, and the call
//!   without the second states what the call with it states. The entries
//!   left keep their order.
//! - `SIMONE_BARRIER_JOIN=1` (off): title barrier calls that follow each
//!   other with no command between, in a replayed stream
//!   (`SIMONE_DEFER_RECORD`), go to the host as one `Barrier` call
//!   (`crate::barriers::title_groups_joined`). Off by default: that one call
//!   of two calls' entries orders what the two calls order is read from the
//!   D3D12 specification, not proved from this code.
//! - `SIMONE_SKIP_IDLE_LISTS=1` (off): a host list with no work by what the
//!   layer keeps of its recording (`crate::host::HostList::no_work`) is not
//!   given to `ExecuteCommandLists`. Off by default: the measure is not
//!   proved for every place that records a command.
//!
//! **Probe** (`SIMONE_SYNC_PROBE=<draw phase>:<dispatch phase>[:<frames>[:<draws>]]`,
//! with `SIMONE_GPU_PASSES`; off by default): the run goes through four
//! arms in turn, each `frames` presents long ([`Arm`]). One arm adds
//! nothing. One records a global barrier in front of each draw of the draw
//! phase, one in front of each dispatch of the dispatch phase, and one cuts
//! the host list after each `draws` draws of the draw phase
//! (`SIMONE_DEFER_RECORD=stream`). The card's time of the two phases'
//! passes and the graphics queue's span of a frame are summed by arm
//! (`crate::gpupasses`), and once a minute a line says what one more
//! barrier and one more list cost ([`probe_text`]). The extra barriers and
//! cuts only add order: the picture is the same.

use std::sync::OnceLock;

use crate::barriers::Global;

/// Host lists the submissions gave to `ExecuteCommandLists`.
pub(crate) const LISTS: usize = 0;
/// `ExecuteCommandLists` calls of the submissions.
pub(crate) const CALLS: usize = 1;
/// Host lists of the title's with no work (counted with the probe or the
/// skip on), and those of them left out of the call.
pub(crate) const IDLE: usize = 2;
pub(crate) const LEFT_OUT: usize = 3;
/// Barrier calls of the title, and host `Barrier` calls recorded for them.
pub(crate) const TITLE_CALLS: usize = 4;
pub(crate) const TITLE_HOST: usize = 5;
/// Title calls that went into the host call of the title call before.
pub(crate) const JOINED: usize = 6;
/// Host `Barrier` calls for the layer's own waits, and for the title's
/// waits for earlier work.
pub(crate) const WAITS: usize = 7;
pub(crate) const SYNCS: usize = 8;
/// Global barriers passed, and entries not passed as repeats.
pub(crate) const GLOBALS: usize = 9;
pub(crate) const REPEATS: usize = 10;
/// Texture barriers passed for the title's entries.
pub(crate) const TEXTURES: usize = 11;
/// Presents.
const FRAMES: usize = 12;
const COUNTS: usize = 13;

static MINUTE: crate::minute::Sums<COUNTS> = crate::minute::Sums::new();
static MINUTE_GATE: crate::minute::Gate = crate::minute::Gate::new();

/// Adds `n` to count `c` of the minute.
#[inline]
pub(crate) fn add(c: usize, n: u64) {
    MINUTE.add(c, n);
}

/// Whether a switch that is on by default is on for `value` (`None`: not
/// set): on unless the value is `0` or `off` (any case).
fn not_off(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .is_none_or(|v| v != "0" && !v.eq_ignore_ascii_case("off"))
}

/// Whether a switch that is off by default is on for `value`: only for `1`,
/// `on`, `true` or `yes` (any case).
fn yes(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|v| {
        v == "1"
            || v.eq_ignore_ascii_case("on")
            || v.eq_ignore_ascii_case("true")
            || v.eq_ignore_ascii_case("yes")
    })
}

/// A switch, read once and said once.
fn switch(cell: &OnceLock<bool>, var: &str, label: &str, read: fn(Option<&str>) -> bool) -> bool {
    *cell.get_or_init(|| {
        let on = read(std::env::var(var).ok().as_deref());
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

/// `SIMONE_BARRIER_DEDUP`: repeats of a global barrier in one host call
/// are not passed. On by default.
#[inline]
pub(crate) fn dedup() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    switch(
        &ON,
        "SIMONE_BARRIER_DEDUP",
        "repeats of a global barrier in one call not passed",
        not_off,
    )
}

/// `SIMONE_BARRIER_JOIN=1`: title barrier calls with no command between
/// are one host call. Off by default.
#[inline]
pub(crate) fn join() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    switch(
        &ON,
        "SIMONE_BARRIER_JOIN",
        "title barrier calls with no command between as one host call",
        yes,
    )
}

/// `SIMONE_SKIP_IDLE_LISTS=1`: a host list with no work is not sent. Off by
/// default.
#[inline]
pub(crate) fn skip_idle() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    switch(
        &ON,
        "SIMONE_SKIP_IDLE_LISTS",
        "host lists with no work not sent",
        yes,
    )
}

/// Whether the submissions count their lists with no work: with the skip or
/// the probe on (the count takes three locks a list).
#[inline]
pub(crate) fn counts_idle() -> bool {
    skip_idle() || probe().is_some()
}

/// Up to this many entries a call's repeats are found by a scan of the
/// entries kept so far (a title call has 3.5 on average).
const SCAN_MOST: usize = 16;

/// Takes out of `globals` each entry equal to an earlier one, the others in
/// their order: how many went (`SIMONE_BARRIER_DEDUP`, the module's notes
/// say why the call states the same).
pub(crate) fn drop_repeats(globals: &mut Vec<Global>) -> u32 {
    let before = globals.len();
    if before < 2 {
        return 0;
    }
    if before <= SCAN_MOST {
        // (In place: the entries kept so far stand in front.)
        let (mut kept, mut next) = (0, 0);
        while next < before {
            let g = globals[next];
            if !globals[..kept].contains(&g) {
                globals[kept] = g;
                kept += 1;
            }
            next += 1;
        }
        globals.truncate(kept);
    } else {
        let mut seen = std::collections::HashSet::with_capacity(before);
        globals.retain(|g| seen.insert(*g));
    }
    (before - globals.len()) as u32
}

/// What the probe does in a stretch of the run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Arm {
    /// Nothing: what the other arms are compared with.
    Base = 0,
    /// A global barrier in front of each draw of the draw phase.
    DrawBarrier = 1,
    /// A global barrier in front of each dispatch of the dispatch phase.
    DispatchBarrier = 2,
    /// The host list cut after each few draws of the draw phase.
    ListCut = 3,
}

const ARMS: usize = 4;

impl Arm {
    fn of(n: u64) -> Arm {
        match n % ARMS as u64 {
            0 => Arm::Base,
            1 => Arm::DrawBarrier,
            2 => Arm::DispatchBarrier,
            _ => Arm::ListCut,
        }
    }
}

/// What `SIMONE_SYNC_PROBE` asks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Probe {
    /// The title's render phases whose draws and whose dispatches are
    /// probed, by number.
    draw_phase: u16,
    dispatch_phase: u16,
    /// Presents an arm lasts.
    frames: u64,
    /// Draws of the draw phase between two cuts of the host list.
    cut: usize,
}

/// Presents an arm lasts, and draws between two cuts, when the value does
/// not say.
const PROBE_FRAMES: u64 = 30;
const PROBE_CUT: usize = 16;

/// The probe a value of `SIMONE_SYNC_PROBE` names: `Ok(None)` for off
/// (unset, empty, `0`, `off`), `Err` for a value that is none of
/// `<draw phase>:<dispatch phase>[:<frames>[:<draws>]]`.
fn parse_probe(value: Option<&str>) -> Result<Option<Probe>, ()> {
    let value = match value.map(str::trim) {
        None | Some("") | Some("0") => return Ok(None),
        Some(v) if v.eq_ignore_ascii_case("off") => return Ok(None),
        Some(v) => v,
    };
    let mut parts = value.split(':').map(str::trim);
    let mut phase = || {
        parts
            .next()
            .and_then(|p| p.parse::<u16>().ok())
            .filter(|&p| p < 256)
            .ok_or(())
    };
    let (draw_phase, dispatch_phase) = (phase()?, phase()?);
    let frames = match parts.next() {
        None => PROBE_FRAMES,
        Some(f) => f
            .parse::<u64>()
            .ok()
            .filter(|f| (1..=100_000).contains(f))
            .ok_or(())?,
    };
    let cut = match parts.next() {
        None => PROBE_CUT,
        Some(c) => c
            .parse::<usize>()
            .ok()
            .filter(|c| (1..=100_000).contains(c))
            .ok_or(())?,
    };
    if parts.next().is_some() {
        return Err(());
    }
    Ok(Some(Probe {
        draw_phase,
        dispatch_phase,
        frames,
        cut,
    }))
}

/// The probe of this run (`SIMONE_SYNC_PROBE`), read once: none without
/// `SIMONE_GPU_PASSES`, which names the phases and times their passes.
pub(crate) fn probe() -> Option<&'static Probe> {
    static PROBE: OnceLock<Option<Probe>> = OnceLock::new();
    PROBE
        .get_or_init(|| {
            let value = std::env::var("SIMONE_SYNC_PROBE").ok();
            let probe = match parse_probe(value.as_deref()) {
                Ok(probe) => probe?,
                Err(()) => {
                    tracing::warn!(
                        value = value.as_deref().unwrap_or_default(),
                        "SIMONE_SYNC_PROBE: not <draw phase>:<dispatch phase>[:<frames>[:<draws>]]; the probe stays off"
                    );
                    return None;
                }
            };
            if !crate::gpupasses::on() {
                tracing::warn!("SIMONE_SYNC_PROBE: needs SIMONE_GPU_PASSES (the card's time by pass); the probe stays off");
                return None;
            }
            tracing::info!(
                "sync probe (SIMONE_SYNC_PROBE): on; arms of {} presents in turn: nothing, a global barrier before each \
                 draw of phase {}, a global barrier before each dispatch of phase {}, the host list cut after each {} \
                 draws of phase {}",
                probe.frames,
                probe.draw_phase,
                probe.dispatch_phase,
                probe.cut,
                probe.draw_phase,
            );
            Some(probe)
        })
        .as_ref()
}

/// The number of the title's phase a scope names (`crate::cardzones::scope`:
/// the front end's "phase N" or "phase N: name").
fn phase_of(scope: &str) -> Option<u16> {
    let rest = scope.strip_prefix("phase ")?;
    let digits = rest.split(|c: char| !c.is_ascii_digit()).next()?;
    let after = &rest[digits.len()..];
    if !(after.is_empty() || after.starts_with(':')) {
        return None;
    }
    digits.parse().ok()
}

impl Probe {
    /// The arm of the stretch that present `frame` is in.
    fn arm(&self, frame: u64) -> Arm {
        Arm::of(frame / self.frames)
    }

    /// For a draw (`compute`: a dispatch) recorded under `scope` at present
    /// `frame`: the arm, if the call is one of the phase the probe watches
    /// for its kind.
    fn watched(&self, scope: Option<&str>, compute: bool, frame: u64) -> Option<Arm> {
        let phase = phase_of(scope?)?;
        let wanted = if compute {
            self.dispatch_phase
        } else {
            self.draw_phase
        };
        (phase == wanted).then(|| self.arm(frame))
    }
}

/// With the probe on, for a draw (`compute`: a dispatch) about to be
/// recorded under `scope`: the arm it is counted in, and whether a global
/// barrier goes in front of it.
pub(crate) fn probe_call(scope: Option<&str>, compute: bool) -> Option<(Arm, bool)> {
    let arm = probe()?.watched(scope, compute, crate::gpupasses::frame_now())?;
    let point = arm
        == if compute {
            Arm::DispatchBarrier
        } else {
            Arm::DrawBarrier
        };
    Some((arm, point))
}

/// With the probe on and in its arm of list cuts: the draws after which a
/// stream noted under `scope` is cut (`crate::list`'s `deferred`), for the
/// draw phase.
pub(crate) fn probe_chunk(scope: Option<&str>) -> Option<usize> {
    let probe = probe()?;
    (probe.watched(scope, false, crate::gpupasses::frame_now())? == Arm::ListCut)
        .then_some(probe.cut)
}

/// What the probe sums of an arm in a minute.
const P_DRAW_NS: usize = 0;
const P_DRAW_CALLS: usize = 1;
const P_DISPATCH_NS: usize = 2;
const P_DISPATCH_CALLS: usize = 3;
/// Global barriers the probe recorded, and list cuts it made.
const P_POINTS: usize = 4;
const P_CUTS: usize = 5;
/// The graphics queue's spans of the frames that ended, and how many.
const P_SPAN_NS: usize = 6;
const P_SPAN_FRAMES: usize = 7;
/// Host lists the submissions sent, and presents.
const P_LISTS: usize = 8;
const P_FRAMES: usize = 9;
const P_SUMS: usize = 10;

static PROBED: [crate::minute::Sums<P_SUMS>; ARMS] = [const { crate::minute::Sums::new() }; ARMS];

/// The ticks a second of a host queue's clock, asked once (0: not known).
fn hz(queue: usize) -> u64 {
    static HZ: [OnceLock<u64>; 2] = [const { OnceLock::new() }; 2];
    *HZ[queue.min(1)].get_or_init(|| {
        crate::host::host()
            .and_then(|h| h.queue_clock(queue))
            .map_or(0, |(_, hz)| hz)
    })
}

/// `ticks` of a clock of `hz` ticks a second, in nanoseconds (0 for a
/// clock that is not known).
fn nanos(ticks: u64, hz: u64) -> u64 {
    if hz == 0 {
        0
    } else {
        (u128::from(ticks) * 1_000_000_000 / u128::from(hz)) as u64
    }
}

/// A pass of a watched phase landed on host queue `queue`: `ticks` of the
/// queue's clock, `calls` draws or dispatches, `points` of them with a
/// barrier of the probe's in front.
pub(crate) fn probe_pass(
    queue: usize,
    arm: Arm,
    compute: bool,
    ticks: u64,
    calls: u64,
    points: u64,
) {
    let sums = &PROBED[arm as usize];
    let (ns, n) = if compute {
        (P_DISPATCH_NS, P_DISPATCH_CALLS)
    } else {
        (P_DRAW_NS, P_DRAW_CALLS)
    };
    sums.add(ns, nanos(ticks, hz(queue)));
    sums.add(n, calls);
    sums.add(P_POINTS, points);
}

/// The graphics queue's passes of the frame recorded at present `frame`
/// have landed: `ticks` from its first timestamp to its last.
pub(crate) fn probe_span(frame: u64, ticks: u64) {
    let Some(probe) = probe() else { return };
    let sums = &PROBED[probe.arm(frame) as usize];
    sums.add(P_SPAN_NS, nanos(ticks, hz(crate::queues::GRAPHICS)));
    sums.add(P_SPAN_FRAMES, 1);
}

/// The probe cut a host list.
pub(crate) fn probe_cut() {
    PROBED[Arm::ListCut as usize].add(P_CUTS, 1);
}

/// A submission gave `lists` host lists to a queue in one call.
#[inline]
pub(crate) fn sent(lists: usize) {
    if lists == 0 {
        return;
    }
    add(LISTS, lists as u64);
    add(CALLS, 1);
    if let Some(probe) = probe() {
        PROBED[probe.arm(crate::gpupasses::frame_now()) as usize].add(P_LISTS, lists as u64);
    }
}

/// At each frame presented: the frame is counted, and once a minute the
/// counts are a line (and the probe's sums another).
pub(crate) fn frame() {
    add(FRAMES, 1);
    if let Some(probe) = probe() {
        PROBED[probe.arm(crate::gpupasses::frame_now()) as usize].add(P_FRAMES, 1);
    }
    if MINUTE_GATE.due(crate::host::now_ms()).is_none() {
        return;
    }
    let counts = MINUTE.take();
    let (stand_us, stands) = crate::host::take_copy_stand();
    tracing::info!(
        "{}{}",
        minute_text(&counts, [dedup(), join(), skip_idle()], counts_idle()),
        copy_stand_text(counts[FRAMES], stand_us, stands)
    );
    if let Some(probe) = probe() {
        let sums: [[u64; P_SUMS]; ARMS] = std::array::from_fn(|arm| PROBED[arm].take());
        tracing::info!("{}", probe_text(probe, &sums));
    }
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// The minute's line of the counts `c`, a frame; `switches`: whether the
/// repeats are taken out, the title calls joined and the lists with no work
/// left out; `idle_counted`: whether the lists with no work were counted.
fn minute_text(c: &[u64; COUNTS], switches: [bool; 3], idle_counted: bool) -> String {
    let frames = c[FRAMES];
    if frames == 0 {
        return "ordering points: no frame was presented in the last minute".to_owned();
    }
    let per = |i: usize| c[i] as f64 / frames as f64;
    let idle = if idle_counted {
        format!(
            "{:.1} of the title's with no work, {:.1} of them left out",
            per(IDLE),
            per(LEFT_OUT)
        )
    } else {
        "those with no work not counted".to_owned()
    };
    format!(
        "ordering points a frame ({frames} frames): {:.1} host lists in {:.1} ExecuteCommandLists calls of the \
         submissions, {idle} (SIMONE_SKIP_IDLE_LISTS {}); {:.1} host Barrier calls: {:.1} for {:.1} barrier calls of the \
         title ({:.1} of them joined into the call before, SIMONE_BARRIER_JOIN {}), {:.1} for waits of the layer, {:.1} \
         for the title's waits for earlier work; {:.1} global barriers passed and {:.1} repeats in one call not passed \
         (SIMONE_BARRIER_DEDUP {}); {:.1} texture barriers passed",
        per(LISTS),
        per(CALLS),
        on_off(switches[2]),
        per(TITLE_HOST) + per(WAITS) + per(SYNCS),
        per(TITLE_HOST),
        per(TITLE_CALLS),
        per(JOINED),
        on_off(switches[1]),
        per(WAITS),
        per(SYNCS),
        per(GLOBALS),
        per(REPEATS),
        on_off(switches[0]),
        per(TEXTURES),
    )
}

/// The end of the minute's line: how long the graphics queue stood at waits for the copy queue
/// (`crate::host::take_copy_stand`), a frame. Empty without a frame.
fn copy_stand_text(frames: u64, us: u64, stands: u64) -> String {
    if frames == 0 {
        return String::new();
    }
    let per = |n: u64| n as f64 / frames as f64;
    format!(
        "; the graphics queue stood at waits for the copy queue {:.2} ms a frame, \
         at {:.1} waits a frame",
        per(us) / 1000.0,
        per(stands)
    )
}

/// What one more ordering point costs, in microseconds: the time of a call
/// in the arm less the time of a call in the base arm, for each point the
/// arm added (`points` in `calls` calls). None without calls in the two
/// arms or without a point.
fn point_cost_us(
    base_ns: u64,
    base_calls: u64,
    arm_ns: u64,
    arm_calls: u64,
    points: u64,
) -> Option<f64> {
    if base_calls == 0 || arm_calls == 0 || points == 0 {
        return None;
    }
    let (base, arm) = (
        base_ns as f64 / base_calls as f64,
        arm_ns as f64 / arm_calls as f64,
    );
    Some((arm - base) * arm_calls as f64 / points as f64 / 1e3)
}

/// The same from the graphics queue's span of a frame: the span of a frame
/// in the arm less the span of a frame in the base arm, for each point a
/// frame of the arm added (`points` in `arm_frames` presents). None without
/// spans in the two arms or without a point.
fn span_cost_us(base: (u64, u64), arm: (u64, u64), points: u64, arm_frames: u64) -> Option<f64> {
    let ((base_ns, base_spans), (arm_ns, arm_spans)) = (base, arm);
    if base_spans == 0 || arm_spans == 0 || points == 0 || arm_frames == 0 {
        return None;
    }
    let more = arm_ns as f64 / arm_spans as f64 - base_ns as f64 / base_spans as f64;
    Some(more / (points as f64 / arm_frames as f64) / 1e3)
}

fn us_text(cost: Option<f64>) -> String {
    cost.map_or_else(|| "not known".to_owned(), |us| format!("{us:.2} us"))
}

/// The probe's line of a minute's sums by arm.
fn probe_text(probe: &Probe, sums: &[[u64; P_SUMS]; ARMS]) -> String {
    let [base, draws, dispatches, cuts] = sums;
    let call_us = |s: &[u64; P_SUMS], ns: usize, calls: usize| {
        if s[calls] == 0 {
            "no call".to_owned()
        } else {
            format!("{:.2} us", s[ns] as f64 / s[calls] as f64 / 1e3)
        }
    };
    let span_ms = |s: &[u64; P_SUMS]| {
        if s[P_SPAN_FRAMES] == 0 {
            "no span".to_owned()
        } else {
            format!(
                "{:.2} ms",
                s[P_SPAN_NS] as f64 / s[P_SPAN_FRAMES] as f64 / 1e6
            )
        }
    };
    let a_frame = |s: &[u64; P_SUMS], i: usize| {
        if s[P_FRAMES] == 0 {
            0.0
        } else {
            s[i] as f64 / s[P_FRAMES] as f64
        }
    };
    let span = |s: &[u64; P_SUMS]| (s[P_SPAN_NS], s[P_SPAN_FRAMES]);
    // The lists a frame of the cut arm has more than a frame of the base arm.
    let more_lists = a_frame(cuts, P_LISTS) - a_frame(base, P_LISTS);
    let list_cost = (more_lists > 0.0 && base[P_SPAN_FRAMES] != 0 && cuts[P_SPAN_FRAMES] != 0)
        .then(|| {
            (cuts[P_SPAN_NS] as f64 / cuts[P_SPAN_FRAMES] as f64
                - base[P_SPAN_NS] as f64 / base[P_SPAN_FRAMES] as f64)
                / more_lists
                / 1e3
        });
    format!(
        "sync probe (SIMONE_SYNC_PROBE), the last minute by arm (presents: {} base, {} draw barriers, {} dispatch \
         barriers, {} list cuts). A draw of phase {}: base {}, with a global barrier in front {} ({:.1} barriers a \
         frame): one barrier costs {} by the phase's passes and {} by the graphics queue's span. A dispatch of phase \
         {}: base {}, with a global barrier in front {} ({:.1} barriers a frame): one barrier costs {} by the phase's \
         passes and {} by the span. List cuts after each {} draws of phase {}: {:.1} cuts a frame, {:.1} host lists a \
         frame against {:.1} in the base arm, a draw {}: one more host list costs {} by the span. The graphics \
         queue's span of a frame: base {}, draw barriers {}, dispatch barriers {}, list cuts {}",
        base[P_FRAMES],
        draws[P_FRAMES],
        dispatches[P_FRAMES],
        cuts[P_FRAMES],
        probe.draw_phase,
        call_us(base, P_DRAW_NS, P_DRAW_CALLS),
        call_us(draws, P_DRAW_NS, P_DRAW_CALLS),
        a_frame(draws, P_POINTS),
        us_text(point_cost_us(
            base[P_DRAW_NS],
            base[P_DRAW_CALLS],
            draws[P_DRAW_NS],
            draws[P_DRAW_CALLS],
            draws[P_POINTS]
        )),
        us_text(span_cost_us(
            span(base),
            span(draws),
            draws[P_POINTS],
            draws[P_FRAMES]
        )),
        probe.dispatch_phase,
        call_us(base, P_DISPATCH_NS, P_DISPATCH_CALLS),
        call_us(dispatches, P_DISPATCH_NS, P_DISPATCH_CALLS),
        a_frame(dispatches, P_POINTS),
        us_text(point_cost_us(
            base[P_DISPATCH_NS],
            base[P_DISPATCH_CALLS],
            dispatches[P_DISPATCH_NS],
            dispatches[P_DISPATCH_CALLS],
            dispatches[P_POINTS]
        )),
        us_text(span_cost_us(
            span(base),
            span(dispatches),
            dispatches[P_POINTS],
            dispatches[P_FRAMES]
        )),
        probe.cut,
        probe.draw_phase,
        a_frame(cuts, P_CUTS),
        a_frame(cuts, P_LISTS),
        a_frame(base, P_LISTS),
        call_us(cuts, P_DRAW_NS, P_DRAW_CALLS),
        us_text(list_cost),
        span_ms(base),
        span_ms(draws),
        span_ms(dispatches),
        span_ms(cuts),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(sync: [u32; 2], access: [u32; 2]) -> Global {
        Global { sync, access }
    }

    #[test]
    fn repeats_go_and_the_order_of_the_rest_stays() {
        let (a, b, c) = (
            g([0x1000, 0x1000], [0x10, 0x10]),
            g([0x1000, 0x1000], [0x10, 0x80]),
            g([0x800, 0x1000], [0x200, 0x10]),
        );
        let mut globals = vec![a, b, a, c, b, a];
        assert_eq!(drop_repeats(&mut globals), 3);
        assert_eq!(globals, vec![a, b, c]);
    }

    #[test]
    fn a_call_without_repeats_is_unchanged() {
        let mut none: Vec<Global> = Vec::new();
        assert_eq!(drop_repeats(&mut none), 0);
        let one = g([1, 1], [0, 0]);
        let mut single = vec![one];
        assert_eq!(drop_repeats(&mut single), 0);
        assert_eq!(single, vec![one]);
        // Entries that differ in one value only are not repeats.
        let mut near = vec![
            g([0x1000, 0x1000], [0x10, 0x10]),
            g([0x1000, 0x80], [0x10, 0x10]),
            g([0x1000, 0x1000], [0x10, 0x80]),
        ];
        let before = near.clone();
        assert_eq!(drop_repeats(&mut near), 0);
        assert_eq!(near, before);
    }

    #[test]
    fn a_long_call_gives_what_the_scan_gives() {
        // Past the scan's size the set is used: the same entries stay, in
        // the same order.
        let entries: Vec<Global> = (0..200u32)
            .map(|i| g([0x1000, 0x1000], [i % 7, i % 5]))
            .collect();
        let mut long = entries.clone();
        let removed = drop_repeats(&mut long);
        let mut by_scan: Vec<Global> = Vec::new();
        for e in &entries {
            if !by_scan.contains(e) {
                by_scan.push(*e);
            }
        }
        assert_eq!(long, by_scan);
        assert_eq!(removed as usize, entries.len() - by_scan.len());
        assert_eq!(long.len(), 35);
    }

    #[test]
    fn switch_values() {
        assert!(not_off(None));
        assert!(not_off(Some("1")));
        assert!(not_off(Some("")));
        assert!(!not_off(Some("0")));
        assert!(!not_off(Some(" OFF ")));
        assert!(!yes(None));
        assert!(!yes(Some("")));
        assert!(!yes(Some("0")));
        assert!(yes(Some("1")));
        assert!(yes(Some(" Yes ")));
        assert!(yes(Some("on")));
    }

    #[test]
    fn probe_values() {
        assert_eq!(parse_probe(None), Ok(None));
        assert_eq!(parse_probe(Some("")), Ok(None));
        assert_eq!(parse_probe(Some("0")), Ok(None));
        assert_eq!(parse_probe(Some("Off")), Ok(None));
        assert_eq!(
            parse_probe(Some("25:36")),
            Ok(Some(Probe {
                draw_phase: 25,
                dispatch_phase: 36,
                frames: PROBE_FRAMES,
                cut: PROBE_CUT
            }))
        );
        assert_eq!(
            parse_probe(Some(" 25 : 36 : 60 : 8 ")),
            Ok(Some(Probe {
                draw_phase: 25,
                dispatch_phase: 36,
                frames: 60,
                cut: 8
            }))
        );
        for bad in [
            "1",
            "25",
            "25:",
            "a:b",
            "25:36:0",
            "25:36:30:0",
            "25:36:30:8:1",
            "256:36",
            "-1:3",
        ] {
            assert_eq!(parse_probe(Some(bad)), Err(()), "{bad}");
        }
    }

    #[test]
    fn phases_of_scopes() {
        assert_eq!(phase_of("phase 25: cascade shadows 2"), Some(25));
        assert_eq!(phase_of("phase 36"), Some(36));
        assert_eq!(phase_of("phase 255: x"), Some(255));
        assert_eq!(phase_of("phase 25x"), None);
        assert_eq!(phase_of("phase "), None);
        assert_eq!(phase_of("title records phase 25"), None);
        assert_eq!(phase_of("inner"), None);
    }

    #[test]
    fn arms_take_turns_and_watch_their_phase_only() {
        let probe = Probe {
            draw_phase: 25,
            dispatch_phase: 36,
            frames: 30,
            cut: 16,
        };
        assert_eq!(probe.arm(0), Arm::Base);
        assert_eq!(probe.arm(29), Arm::Base);
        assert_eq!(probe.arm(30), Arm::DrawBarrier);
        assert_eq!(probe.arm(60), Arm::DispatchBarrier);
        assert_eq!(probe.arm(90), Arm::ListCut);
        assert_eq!(probe.arm(120), Arm::Base);
        assert_eq!(
            probe.watched(Some("phase 25: a"), false, 30),
            Some(Arm::DrawBarrier)
        );
        assert_eq!(probe.watched(Some("phase 25: a"), true, 30), None);
        assert_eq!(
            probe.watched(Some("phase 36"), true, 60),
            Some(Arm::DispatchBarrier)
        );
        assert_eq!(probe.watched(Some("phase 36"), false, 60), None);
        assert_eq!(probe.watched(Some("phase 7"), false, 30), None);
        assert_eq!(probe.watched(None, false, 30), None);
    }

    #[test]
    fn the_cost_of_a_point_is_the_slope() {
        // 1,000 draws at 0.64 us in the base arm. With a barrier in front of
        // each, 2,000 draws at 1.90 us: 1.26 us a barrier.
        let cost = point_cost_us(640_000, 1_000, 3_800_000, 2_000, 2_000).unwrap();
        assert!((cost - 1.26).abs() < 1e-9, "{cost}");
        // A barrier in front of each fourth draw: the same cost a barrier.
        let cost = point_cost_us(640_000, 1_000, 1_910_000, 2_000, 500).unwrap();
        assert!((cost - 1.26).abs() < 1e-9, "{cost}");
        assert_eq!(point_cost_us(0, 0, 1, 1, 1), None);
        assert_eq!(point_cost_us(1, 1, 0, 0, 1), None);
        assert_eq!(point_cost_us(1, 1, 1, 1, 0), None);
    }

    #[test]
    fn the_cost_of_a_point_by_the_span() {
        // Spans of 29.6 ms in the base arm and 30.5 ms in an arm that adds
        // 900 points a frame: 1 us a point.
        let cost =
            span_cost_us((29_600_000 * 10, 10), (30_500_000 * 20, 20), 900 * 30, 30).unwrap();
        assert!((cost - 1.0).abs() < 1e-9, "{cost}");
        assert_eq!(span_cost_us((0, 0), (1, 1), 1, 1), None);
        assert_eq!(span_cost_us((1, 1), (1, 1), 0, 1), None);
    }

    #[test]
    fn nanoseconds_of_ticks() {
        assert_eq!(nanos(10_000_000, 10_000_000), 1_000_000_000);
        assert_eq!(nanos(5, 0), 0);
        assert_eq!(nanos(u64::MAX / 2, 1_000_000_000), u64::MAX / 2);
    }

    #[test]
    fn the_minute_line_divides_by_the_frames() {
        let mut c = [0u64; COUNTS];
        c[FRAMES] = 10;
        c[LISTS] = 2_500;
        c[CALLS] = 300;
        c[IDLE] = 20;
        c[LEFT_OUT] = 0;
        c[TITLE_CALLS] = 5_860;
        c[TITLE_HOST] = 5_800;
        c[JOINED] = 60;
        c[WAITS] = 370;
        c[SYNCS] = 10;
        c[GLOBALS] = 7_350;
        c[REPEATS] = 5_000;
        c[TEXTURES] = 16_240;
        let text = minute_text(&c, [true, false, false], true);
        assert!(
            text.contains("(10 frames): 250.0 host lists in 30.0 ExecuteCommandLists calls"),
            "{text}"
        );
        assert!(
            text.contains(
                "2.0 of the title's with no work, 0.0 of them left out (SIMONE_SKIP_IDLE_LISTS off)"
            ),
            "{text}"
        );
        assert!(
            text.contains("618.0 host Barrier calls: 580.0 for 586.0 barrier calls of the title"),
            "{text}"
        );
        assert!(
            text.contains("6.0 of them joined into the call before, SIMONE_BARRIER_JOIN off"),
            "{text}"
        );
        assert!(text.contains("735.0 global barriers passed and 500.0 repeats in one call not passed (SIMONE_BARRIER_DEDUP on)"), "{text}");
        assert!(text.contains("1624.0 texture barriers passed"), "{text}");
        assert!(
            minute_text(&c, [true, false, false], false).contains("those with no work not counted")
        );
        assert!(minute_text(&[0; COUNTS], [true, false, false], true).contains("no frame"));
    }

    #[test]
    fn the_stand_at_the_copy_queue_is_per_frame() {
        assert_eq!(copy_stand_text(0, 500, 1), "");
        assert_eq!(
            copy_stand_text(100, 176_000, 250),
            "; the graphics queue stood at waits for the copy queue 1.76 ms a frame, \
             at 2.5 waits a frame"
        );
    }

    #[test]
    fn the_probe_line_gives_the_costs() {
        let probe = Probe {
            draw_phase: 25,
            dispatch_phase: 36,
            frames: 30,
            cut: 16,
        };
        let mut sums = [[0u64; P_SUMS]; ARMS];
        for arm in &mut sums {
            arm[P_FRAMES] = 100;
            arm[P_SPAN_FRAMES] = 100;
            arm[P_SPAN_NS] = 100 * 29_600_000;
            arm[P_LISTS] = 100 * 250;
            arm[P_DRAW_CALLS] = 100 * 890;
            arm[P_DRAW_NS] = 100 * 890 * 640;
            arm[P_DISPATCH_CALLS] = 100 * 185;
            arm[P_DISPATCH_NS] = 100 * 185 * 12_000;
        }
        let draws = &mut sums[Arm::DrawBarrier as usize];
        draws[P_POINTS] = 100 * 890;
        draws[P_DRAW_NS] = 100 * 890 * 2_640;
        draws[P_SPAN_NS] = 100 * (29_600_000 + 890 * 2_000);
        let cuts = &mut sums[Arm::ListCut as usize];
        cuts[P_CUTS] = 100 * 55;
        cuts[P_LISTS] = 100 * 305;
        cuts[P_SPAN_NS] = 100 * (29_600_000 + 55 * 18_000);
        let text = probe_text(&probe, &sums);
        assert!(text.contains("A draw of phase 25: base 0.64 us, with a global barrier in front 2.64 us (890.0 barriers a frame)"), "{text}");
        assert!(text.contains("one barrier costs 2.00 us by the phase's passes and 2.00 us by the graphics queue's span"), "{text}");
        // No barrier was recorded in the dispatch arm of this made-up minute.
        assert!(
            text.contains("A dispatch of phase 36: base 12.00 us"),
            "{text}"
        );
        assert!(
            text.contains(
                "one barrier costs not known by the phase's passes and not known by the span"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "55.0 cuts a frame, 305.0 host lists a frame against 250.0 in the base arm"
            ),
            "{text}"
        );
        assert!(
            text.contains("one more host list costs 18.00 us by the span"),
            "{text}"
        );
    }
}
