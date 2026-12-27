//! Frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Ours is a clock started by the first interval set, ticking
//! once per interval; the token is the frame number. Each event kind
//! (origin, vblank, flip) happens once per tick, so two waits for the same
//! kind never end on the same tick: the title polls the origin
//! with "token on time-out" (starting its next frame at once) and is paced
//! by a blocking wait for the flip before each present.
//!
//! `SIMONE_FRAME_CAP` holds the title to a rate of our own: one number, or a range `25-30`
//! whose rate `crate::framecap` picks from the frames of play. At the high rate of a range a late
//! flip also refills the title's queue of frames ([`Refill`]).
//!
//! shortcut: event offsets are ignored (every event is at the tick); tie
//! the clock to presentation if a title paces by them.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HRESULT, S_FALSE, S_OK, This};

/// What a wait returns when its time is up first.
const TIMEOUT: HRESULT = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// The event of the flip, which the title waits for before each present.
const FLIP: u32 = 2;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);

struct Clock {
    start: Instant,
    /// What the title asked for, and the interval used ([`capped`]).
    asked: Duration,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);
/// When the last frame began, for even pacing ([`even_pacing`]).
static LAST_BEGIN: Mutex<Option<Instant>> = Mutex::new(None);

/// `SIMONE_EVEN_PACING=1`: frames begin at least one interval apart, never
/// sooner to catch up (see [`wait`]). Off unless set.
fn even_pacing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("SIMONE_EVEN_PACING").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("frame pacing: even (a frame begins at least one interval after the last, never sooner to catch up)");
        }
        on
    })
}

/// The frames a second `SIMONE_FRAME_CAP` may name: from 15 to 60.
const CAP_RANGE: std::ops::RangeInclusive<u32> = 15..=60;

/// What `SIMONE_FRAME_CAP` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cap {
    /// One rate.
    Fixed(u32),
    /// A low and a higher rate, between which `crate::framecap` picks.
    Adaptive(u32, u32),
}

/// What `SIMONE_FRAME_CAP` asks for: the frames a second the title is held
/// to (a whole number from 15 to 60), or two such numbers as `<low>-<high>`
/// with the low one first, or `None` if it is unset or empty (`Err`: the
/// text of anything else, for a warning).
fn parse_cap(value: Option<&str>) -> Result<Option<Cap>, String> {
    let fps = |text: &str| {
        text.trim()
            .parse::<u32>()
            .ok()
            .filter(|fps| CAP_RANGE.contains(fps))
    };
    match value.map(str::trim) {
        None | Some("") => Ok(None),
        Some(text) => {
            let cap = match text.split_once('-') {
                None => fps(text).map(Cap::Fixed),
                Some((low, high)) => fps(low)
                    .zip(fps(high))
                    .filter(|(low, high)| low < high)
                    .map(|(low, high)| Cap::Adaptive(low, high)),
            };
            cap.map(Some).ok_or_else(|| text.to_owned())
        }
    }
}

/// What is asked, read once ([`parse_cap`]).
fn asked_cap() -> Option<Cap> {
    static CAP: std::sync::OnceLock<Option<Cap>> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        let value = std::env::var("SIMONE_FRAME_CAP").ok();
        match parse_cap(value.as_deref()) {
            Ok(Some(Cap::Fixed(fps))) => {
                tracing::info!(
                    fps,
                    "frame pacing: capped at {fps} frames a second (SIMONE_FRAME_CAP): the wait for a frame event sleeps \
                     until the next tick, so the CPU and the card idle between frames. A title that asks for a longer \
                     interval keeps it"
                );
                Some(Cap::Fixed(fps))
            }
            Ok(Some(Cap::Adaptive(low, high))) => {
                tracing::info!(
                    low,
                    high,
                    "frame pacing: adaptive cap (SIMONE_FRAME_CAP): {low} frames a second at the start, {high} when the \
                     frames of play have clear room for it, {low} again when they do not"
                );
                Some(Cap::Adaptive(low, high))
            }
            Ok(None) => None,
            Err(text) => {
                tracing::warn!(
                    value = text,
                    "SIMONE_FRAME_CAP: not a whole number from {} to {}, nor two such numbers as <low>-<high>; no cap \
                     is set",
                    CAP_RANGE.start(),
                    CAP_RANGE.end()
                );
                None
            }
        }
    })
}

/// The low and the high rate of an adaptive cap, if one is asked for.
pub(crate) fn range() -> Option<(u32, u32)> {
    match asked_cap()? {
        Cap::Adaptive(low, high) => Some((low, high)),
        Cap::Fixed(_) => None,
    }
}

/// The cap in frames a second now.
fn cap() -> Option<u32> {
    Some(match asked_cap()? {
        Cap::Fixed(fps) => fps,
        Cap::Adaptive(low, high) => {
            if crate::framecap::high() {
                high
            } else {
                low
            }
        }
    })
}

/// The interval the clock ticks at: the title's, or the cap's if that is
/// longer (a cap never makes the title faster than it asked to be).
fn capped(title: Duration, cap: Option<u32>) -> Duration {
    cap.map_or(title, |fps| title.max(Duration::from_micros(1_000_000 / u64::from(fps))))
}

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Device method: a frame every `length` microseconds. The period is how
/// many intervals a frame may take to reach the display (pipeline depth),
/// not part of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    _period: u32,
    _flags: u32,
) -> HRESULT {
    let asked = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    let interval = capped(asked, cap());
    tracing::info!(?asked, ?interval, "frame interval: asked by the title (and the interval used, with SIMONE_FRAME_CAP)");
    // A new interval starts from now, after the last tick handed out.
    let first = LAST
        .iter()
        .map(|t| t.load(Ordering::Relaxed))
        .max()
        .unwrap_or(0);
    *clock() = Some(Clock {
        start: Instant::now(),
        asked,
        interval,
        first,
    });
    S_OK
}

/// The clock `c` with the ticks `interval` apart from its tick `last` on, so that the next tick
/// comes one new interval after that one.
fn retimed(c: &Clock, interval: Duration, last: u64) -> Clock {
    let tick = last.max(c.first);
    let since = c.interval.as_nanos() as u64 * (tick - c.first);
    Clock {
        start: c.start + Duration::from_nanos(since),
        asked: c.asked,
        interval,
        first: tick,
    }
}

/// The adaptive cap changed its rate: the clock takes the new one from the last tick handed out.
pub(crate) fn recap() {
    let cap = cap();
    let last = LAST
        .iter()
        .map(|t| t.load(Ordering::Relaxed))
        .max()
        .unwrap_or(0);
    let mut clock = clock();
    if let Some(c) = clock.as_mut() {
        *c = retimed(c, capped(c.asked, cap), last);
    }
}

/// A refill of the title's queue of frames (adaptive cap, high rate). At a held rate the frame
/// that the presenting thread waits with is the reserve: some 23 ms of it in runs. A hitch uses it
/// up, and a clock that keeps its grid gives it back only if the title's threads are faster than
/// the grid. With their pace at about the interval, each flip stays a little late and the pictures
/// go out off the grid for seconds. The refill starts the grid again at the late flip and makes
/// each tick [`REFILL_STEP`] later than the grid (36.0 ms in place of 33.3 at 30) until a flip
/// waits [`REFILL_ENOUGH`] again.
const REFILL_STEP: Duration = Duration::from_micros(2_700);
const REFILL_ENOUGH: Duration = Duration::from_millis(16);
/// The most flips of one refill.
const REFILL_MOST: u32 = 20;
/// Flips without a refill after each one, also after one that got the reserve back. Refills one
/// after the next held a view at 28 frames a second whose frames needed 25 to 29 ms: with one
/// present in flight a flip seldom waits [`REFILL_ENOUGH`], and each late flip began a new one.
const REFILL_REST: u32 = 150;

/// Refills begun since the last line of `crate::framecap`.
static REFILLS: AtomicU64 = AtomicU64::new(0);
static REFILL: Mutex<Refill> = Mutex::new(Refill { left: 0, rest: 0 });

/// The refills begun since the last call.
pub(crate) fn refills() -> u64 {
    REFILLS.swap(0, Ordering::Relaxed)
}

/// The state of the refill: flips left of the one that runs, and flips left of the rest.
struct Refill {
    left: u32,
    rest: u32,
}

/// Where the grid goes after a flip.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Grid {
    Keep,
    /// The next tick one step later than the grid has it.
    Later,
    /// The next tick one interval and one step from now: the flip was late.
    FromNow,
}

impl Refill {
    /// Takes a blocking flip wait: `late` if its tick was past, `slack` what it had to sleep.
    fn flip(&mut self, late: bool, slack: Duration) -> Grid {
        if self.rest > 0 {
            self.rest -= 1;
            return Grid::Keep;
        }
        if self.left == 0 {
            if !late {
                return Grid::Keep;
            }
            self.left = REFILL_MOST;
        } else if !late && slack >= REFILL_ENOUGH {
            self.left = 0;
            self.rest = REFILL_REST;
            return Grid::Keep;
        } else {
            self.left -= 1;
            if self.left == 0 {
                self.rest = REFILL_REST;
                return Grid::Keep;
            }
        }
        if late { Grid::FromNow } else { Grid::Later }
    }
}

/// The clock `c` moved after the flip that ended on `tick`, at `now`.
fn shifted(c: &Clock, tick: u64, grid: Grid, now: Instant) -> Clock {
    let own = c.start + Duration::from_nanos(c.interval.as_nanos() as u64 * (tick - c.first));
    let at = match grid {
        Grid::Keep => own,
        Grid::Later => own + REFILL_STEP,
        Grid::FromNow => now + REFILL_STEP,
    };
    Clock {
        start: at,
        asked: c.asked,
        interval: c.interval,
        first: tick,
    }
}

/// Takes a blocking flip wait of the adaptive cap, before its sleep: the refill runs at the high
/// rate only.
fn refill(tick: u64, late: bool, slack: Duration) {
    let mut refill = REFILL.lock().unwrap_or_else(|e| e.into_inner());
    if !crate::framecap::high() {
        *refill = Refill { left: 0, rest: 0 };
        return;
    }
    let begins = refill.left == 0;
    let grid = refill.flip(late, slack);
    if grid == Grid::Keep {
        return;
    }
    if begins {
        REFILLS.fetch_add(1, Ordering::Relaxed);
    }
    let mut clock = clock();
    if let Some(c) = clock.as_mut()
        && tick >= c.first
    {
        *c = shifted(c, tick, grid, Instant::now());
    }
}

/// The clock's interval now (a sixtieth before the title set one).
fn clock_interval() -> Duration {
    clock().as_ref().map_or_else(|| capped(SIXTIETH, cap()), |c| c.interval)
}

/// Device method: events are scheduled at every tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HRESULT {
    S_OK
}

/// Frames begun so far (frame waits that ended).
pub fn current() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// Per event kind (origin, vblank, flip and later kinds): the last tick a
/// wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

/// The next tick after now and after the last one a wait for `kind` ended
/// on (an event happens once per tick: a wait woken a little early must not
/// let the next one end on the same tick), and how long until it.
fn next_tick(kind: u32) -> (u64, Duration) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        asked: SIXTIETH,
        interval: capped(SIXTIETH, cap()),
        first: 0,
    });
    // The start can be a moment ahead of now (a refill moved it past the tick just handed out).
    let now = Instant::now();
    let elapsed = now.saturating_duration_since(c.start).as_nanos();
    let interval = c.interval.as_nanos().max(1);
    let tick =
        (c.first + (elapsed / interval + 1) as u64).max(last(kind).load(Ordering::Relaxed) + 1);
    let at = u128::from(tick - c.first) * interval;
    let at = c.start + Duration::from_nanos(at as u64);
    (tick, at.saturating_duration_since(now))
}

/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token
/// the title passes. Ticks are absolute (start plus whole intervals), so
/// lateness never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HRESULT {
    simone_tracy::title_thread_name("title: waits for frame events");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::FrameWait);
    let origin = kind == ORIGIN;
    let (mut tick, mut wait) = next_tick(kind);
    let limit = Duration::from_millis(u64::from(timeout_ms));
    // A poll: its time is up before the clock's next tick can come.
    let _timed = crate::framewaits::call(if limit < clock_interval() {
        crate::framewaits::Call::EventPoll
    } else {
        crate::framewaits::Call::EventWait
    });
    // A blocking wait for an event that has happened since the last wait
    // for it ended (a frame took longer than a tick) ends at once, on the
    // tick that passed: sleeping on to the next one cost 17 ms of every
    // 730 ms frame (one run: "2.0 frame waits sleeping 16.8 ms"). Polls (a
    // time-out shorter than a tick) answer as before.
    let blocking = limit >= clock_interval();
    let even = origin && even_pacing() && blocking;
    if even {
        // Even pacing (`SIMONE_EVEN_PACING=1`): a frame begins one interval after the last one
        // began, or at once if it is late, but never sooner. On the grid a late frame is
        // followed by one begun at once to catch up (presents 14 ms apart after 45 ms ones at a
        // 33 ms cap), which frame generation shows as a judder.
        let begun = *LAST_BEGIN.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        wait = begun.map_or(Duration::ZERO, |b| (b + clock_interval()).saturating_duration_since(now));
    } else if limit >= wait
        && tick > last(kind).load(Ordering::Relaxed) + 1
    {
        tick -= 1;
        wait = Duration::ZERO;
    }
    crate::framewaits::slept(wait.min(limit).as_micros() as u64);
    if blocking && range().is_some() {
        // A blocking wait whose tick has passed: the frame is late (`crate::framecap`).
        let late = wait.is_zero();
        if late {
            crate::framecap::late();
        }
        if kind == FLIP {
            refill(tick, late, wait);
        }
    }
    // The adaptive cap takes the time asleep from the frame's time (`crate::framecap`).
    let asleep = range().map(|_| Instant::now());
    let hr = if wait > limit {
        std::thread::sleep(limit);
        TIMEOUT
    } else {
        std::thread::sleep(wait);
        last(kind).fetch_max(tick, Ordering::Relaxed);
        if even {
            // The begin kept on the even schedule when on time (the sleep's few hundred
            // microseconds over do not add up), moved to now when late.
            let now = Instant::now();
            let mut begun = LAST_BEGIN.lock().unwrap_or_else(|e| e.into_inner());
            let target = begun.map_or(now, |b| b + clock_interval());
            *begun = Some(if now.saturating_duration_since(target) < Duration::from_millis(2) { target } else { now });
        }
        S_OK
    };
    if let Some(since) = asleep {
        crate::framecap::slept(since.elapsed());
    }
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        add(C::PaceWaits, 1);
        add(C::PaceUs, wait.min(limit).as_micros() as u64);
    }
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        // The title's frame as it begins one: the origin event's new token.
        simone_tracy::frame_mark_named!("title frame (origin event)");
        crate::host::tick();
        crate::stall::start();
        crate::reflex::submit_begin();
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    #[cfg(feature = "diagnostics")]
    tracing::trace!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        wait_us = wait.as_micros() as u64,
        frame = current(),
        "frame wait: returned"
    );
    hr
}

/// Device method: no statistics are kept, so none are returned.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HRESULT {
    if !count.is_null() {
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
    }
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cap_is_a_whole_number_from_15_to_60() {
        assert_eq!(parse_cap(None), Ok(None));
        assert_eq!(parse_cap(Some("")), Ok(None));
        assert_eq!(parse_cap(Some("  ")), Ok(None));
        assert_eq!(parse_cap(Some("15")), Ok(Some(Cap::Fixed(15))));
        assert_eq!(parse_cap(Some(" 24 ")), Ok(Some(Cap::Fixed(24))));
        assert_eq!(parse_cap(Some("60")), Ok(Some(Cap::Fixed(60))));
        for bad in ["14", "61", "0", "-30", "24.5", "fast", "30fps"] {
            assert_eq!(parse_cap(Some(bad)), Err(bad.to_owned()), "{bad}");
        }
    }

    #[test]
    fn a_range_is_a_low_and_a_higher_cap() {
        assert_eq!(parse_cap(Some("25-30")), Ok(Some(Cap::Adaptive(25, 30))));
        assert_eq!(
            parse_cap(Some(" 20 - 30 ")),
            Ok(Some(Cap::Adaptive(20, 30)))
        );
        for bad in [
            "30-25", "25-25", "14-30", "25-61", "25-", "-", "25-30-40", "a-30",
        ] {
            assert_eq!(parse_cap(Some(bad)), Err(bad.to_owned()), "{bad}");
        }
    }

    #[test]
    fn a_new_rate_counts_from_the_last_tick_handed_out() {
        let ms = Duration::from_millis;
        let start = Instant::now();
        let clock = Clock {
            start,
            asked: ms(16),
            interval: ms(40),
            first: 100,
        };
        let new = retimed(&clock, ms(33), 110);
        assert_eq!(
            (new.first, new.start, new.interval),
            (110, start + ms(400), ms(33))
        );
        assert_eq!(new.asked, ms(16));
        // No tick handed out since the clock began: it begins where it did.
        let new = retimed(&clock, ms(33), 7);
        assert_eq!((new.first, new.start), (100, start));
    }

    /// A title whose threads make a frame every `paces` microseconds (in turn), against the clock
    /// at 30, from a queue that a hitch just emptied. `ahead`: they are one frame ahead at the
    /// most; else each frame is made after the present before it, so no reserve builds up. The
    /// late flips and the flips whose tick was made later, of `flips`, and the mean time from one
    /// present to the next after the first 20.
    fn after_a_hitch(paces: &[u64], ahead: bool, flips: u32, refill_on: bool) -> (u32, u32, u64) {
        const TICK_US: u64 = 33_333;
        let step = REFILL_STEP.as_micros() as u64;
        let mut refill = Refill { left: 0, rest: 0 };
        // The next tick, and when the frame for it is ready.
        let (mut tick, mut ready) = (TICK_US, TICK_US + 17_000);
        let (mut late_flips, mut moved) = (0, 0);
        let (mut first, mut last) = (0, 0);
        for n in 0..flips {
            let late = ready > tick;
            late_flips += u32::from(late);
            // The tick the flip ends on: a late one takes the last tick that passed.
            let on = if late {
                tick + (ready - tick) / TICK_US * TICK_US
            } else {
                tick
            };
            let presented = ready.max(tick);
            let slack = Duration::from_micros(on.saturating_sub(ready));
            let grid = if refill_on {
                refill.flip(late, slack)
            } else {
                Grid::Keep
            };
            moved += u32::from(grid != Grid::Keep);
            tick = TICK_US
                + match grid {
                    Grid::Keep => on,
                    Grid::Later => on + step,
                    Grid::FromNow => presented + step,
                };
            if n == 20 {
                first = presented;
            }
            last = presented;
            // The next frame: its maker waits for this present only if it is a frame ahead.
            let pace = paces[n as usize % paces.len()];
            ready = if ahead {
                (ready + pace).max(presented)
            } else {
                presented + pace
            };
        }
        (late_flips, moved, (last - first) / u64::from(flips - 21))
    }

    #[test]
    fn a_refill_gets_the_reserve_back_after_a_hitch() {
        // The threads are hardly faster than the clock: without a refill they stay late.
        assert!(after_a_hitch(&[33_200], true, 100, false).0 >= 100);
        let (late, moved, _) = after_a_hitch(&[33_200], true, 100, true);
        assert!(late <= 2 && moved <= 10, "{late} {moved}");
        // A little slower than the clock: the reserve drains, and the rest holds back the next
        // refill. The flips are late then, at the rate of the frames.
        assert!(after_a_hitch(&[34_000], true, 300, false).0 >= 299);
        let (late, moved, mean) = after_a_hitch(&[34_000], true, 300, true);
        assert!(late >= 200 && moved <= REFILL_MOST, "{late} {moved}");
        assert!(mean <= 34_000, "{mean}");
        // Too slow for the longer interval too: a refill of 20 flips, then 150 of rest.
        let (_, moved, _) = after_a_hitch(&[40_000], true, 340, true);
        assert!(moved <= 2 * REFILL_MOST, "{moved}");
    }

    #[test]
    fn a_refill_rests_after_each_run() {
        // Frames of 25 to 29 ms and one of 40 ms in eleven, with no reserve that builds up: a
        // flip never waits `REFILL_ENOUGH`, and late flips keep coming.
        const FRAMES: [u64; 11] = [
            25_000, 29_000, 26_000, 27_000, 25_000, 26_000, 29_000, 25_000, 26_000, 40_000, 27_000,
        ];
        // At most 20 moved flips in each 170, and 29.6 frames a second or more.
        let (_, moved, mean) = after_a_hitch(&FRAMES, false, 1700, true);
        assert!(moved <= 10 * REFILL_MOST, "{moved}");
        assert!(mean <= 33_700, "{mean}");
    }

    #[test]
    fn a_moved_grid_has_its_next_tick_one_interval_after_the_new_place() {
        let ms = |us: u64| Duration::from_micros(us);
        let start = Instant::now();
        let clock = Clock {
            start,
            asked: ms(33_333),
            interval: ms(33_333),
            first: 10,
        };
        let own = start + ms(33_333) * 4;
        let now = own + ms(9_000);
        let moved = |grid| {
            let c = shifted(&clock, 14, grid, now);
            (c.first, c.start)
        };
        assert_eq!(moved(Grid::Keep), (14, own));
        assert_eq!(moved(Grid::Later), (14, own + REFILL_STEP));
        assert_eq!(moved(Grid::FromNow), (14, now + REFILL_STEP));
    }

    #[test]
    fn a_cap_lengthens_the_interval_and_never_shortens_it() {
        let ms = |us: u64| Duration::from_micros(us);
        // No cap: the title's interval.
        assert_eq!(capped(ms(16_667), None), ms(16_667));
        // A cap below what the title asked for: the cap's interval.
        assert_eq!(capped(ms(16_667), Some(24)), ms(41_666));
        assert_eq!(capped(ms(33_333), Some(20)), ms(50_000));
        // A cap above what the title asked for: the title's interval.
        assert_eq!(capped(ms(33_333), Some(60)), ms(33_333));
        assert_eq!(capped(ms(33_333), Some(30)), ms(33_333));
    }
}
