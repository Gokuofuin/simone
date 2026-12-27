//! The adaptive frame cap (`SIMONE_FRAME_CAP=<low>-<high>`, `25-30` for one): the frame clock
//! (`crate::frame`) ticks `high` times a second while the frames of play have clear room in the
//! high rate's frame time, and `low` times when they do not.
//!
//! The frame rate cannot say whether there is room: it is held at the cap. Two times of each
//! frame can ([`Frame`]), both cheap and both there in every build:
//!
//! - the processor side: the time from the present before to this one, less what the presenting
//!   thread slept in a frame event wait. It is the time from the tick until the title was ready
//!   for the next frame, waits for its other threads and for the card among it;
//! - the card: the same time less what the card had nothing of ours queued (the card's clock,
//!   `crate::host::card_idle_us`), frame generation's lists counted as ours.
//!
//! The larger of the two is the frame's work: the measure of the room for a step up. A step up
//! asks two things of the work of the last 10 s: a mean under [`ROOM_PERCENT`] of the high rate's
//! frame time, and few frames over [`SLOW_PERCENT`] of it. A step down looks at the frame times
//! alone, at what the high rate delivers. [`Governor`] decides (tested below), [`presented`]
//! measures, and [`Minute`] makes the line of each minute.
//!
//! The work of single frames scatters around its mean (a view with a mean of 30.4 ms has a 95th
//! percentile of 31.6 to 34 ms), and the queue of frames takes that up. At a fixed 30 the windows
//! of 5 s with a mean card time of up to 30.5 ms held 29 to 30 frames a second, those from
//! 32 ms held 25 to 27. A rule of "95 % of the frames under 29.0 ms" thus stayed at the low rate
//! in views that hold the high one.
//!
//! A frame is late if the presenting thread's blocking wait found its tick already past. At a
//! fixed 30 runs had stretches of 3 to 18 s in which 8 in 10 frames were late, at 29 to 30 frames
//! a second, and the title came out of them by itself. Late frames are thus no reason to step
//! down. They are counted for the line of each minute, and `crate::frame` refills the title's
//! queue of frames at them.
//!
//! A frame that is not late waited for its tick: its time is the clock's and not the title's. A
//! step down counts it with the high rate's frame time at the most. A refill's ticks are later
//! than the grid's (36.0 ms at 30): counted as they are, they brought a step down by themselves
//! (32 of 45 frames in one, 5 of the 45 late).
//!
//! That count cannot see a load of 34 to 36 ms whose refills follow each other: most of its frames
//! are on a tick. A second step down thus looks at all frame times of about 10 s as they are
//! ([`REAL_WINDOW`]).
//!
//! Each step up that fails doubles the wait for the next, except soon after a break of play (a
//! pause, the map, a load).

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// A frame with fewer draws is not one of play (a load, a menu, a video). In runs of the test PC
/// play has 2500 to 6500 draws a frame, loads 1 to 15 and a menu about 360.
const PLAY_DRAWS: u64 = 1000;
/// Frames not of play for this long make what was seen before them count no more.
const AWAY_FORGETS_US: u64 = 1_000_000;
/// The stretch of play a step up looks at, and the fewest frames in it.
const UP_SPAN_US: u64 = 10_000_000;
const UP_FRAMES_LEAST: usize = 100;
/// The room: a step up needs the mean of those frames' work at or under this share (percent) of
/// the high rate's frame time (30.7 ms of 33.3 ms at 30), each frame counted with [`LONG_US`] at
/// the most. The rest is for a scene that grows and for what the two times do not see.
const ROOM_PERCENT: u64 = 92;
/// And it needs at most [`UP_SLOW_MOST_PERCENT`] percent of those frames with work over this
/// share (percent) of the high rate's frame time (34.0 ms at 30): a mean in the room must not
/// hide frames that would miss.
const SLOW_PERCENT: u64 = 102;
const UP_SLOW_MOST_PERCENT: usize = 5;
/// A step down comes when the last [`DOWN_WINDOW`] frames of play, or fewer, took
/// [`DOWN_EXCESS_US`] more than the high rate's time for them (35.6 ms a frame over 45 frames at
/// 30), each late frame counted with [`LONG_US`] at the most and each other frame with the high
/// rate's time at the most. Thus a load of 40 ms a frame steps down in 0.6 s, one long frame or a
/// few never do, a stretch of late frames at 30 frames a second does not, and the ticks of a
/// refill do not.
const DOWN_WINDOW: usize = 45;
const DOWN_EXCESS_US: u64 = 100_000;
const LONG_US: u64 = 50_000;
/// A step down also comes when the last this many frames of play (10 s at 30) took more than
/// [`REAL_MOST_PERMILLE`] thousandths of the high rate's frame time on average (34.5 ms at 30,
/// under 29 frames a second), every frame counted as it is, with [`LONG_US`] at the most. In runs
/// of the test PC the pictures at 29 frames a second and more were more even than at 25, and at
/// 28.5 to 29 no better.
const REAL_WINDOW: usize = 300;
const REAL_MOST_PERMILLE: u64 = 1035;
/// The least time from a step down to the next step up. Doubled, up to the most, each time the
/// high rate held less than [`HELD_US`] of play.
const WAIT_US: u64 = 30_000_000;
const WAIT_MOST_US: u64 = 300_000_000;
const HELD_US: u64 = 60_000_000;
/// The frames of play after a step that count for nothing: they show the change of pace (after a
/// step down the processor side reads 20 to 31 ms for some 5 frames, against 11 after them).
const SETTLE_FRAMES: u32 = 8;
/// Frames not of play for this long are a break (a pause, the map, a load). A step up that fails
/// in the first [`FRESH_US`] of play after one asks the short wait: the title still streams
/// then, or the scene is another one.
const BREAK_US: u64 = 5_000_000;
const FRESH_US: u64 = 30_000_000;

/// One frame of the title, from one present to the next.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Frame {
    pub period_us: u64,
    /// The processor side's time ([module](self)).
    pub cpu_us: u64,
    /// The card's busy time.
    pub card_us: u64,
    /// Draws, by which play is told from a load or a menu.
    pub draws: u64,
    /// The presenting thread's blocking wait found its tick already past.
    pub late: bool,
}

/// A change of the cap, with what made it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Step {
    /// To the high rate; else to the low one.
    pub up: bool,
    /// The frames of play looked at, how many of them had work over the slow limit (a step up),
    /// and the mean, microseconds: of their work, [`LONG_US`] at the most for each (a step up),
    /// or of their frame times as a step down counts them ([`DOWN_WINDOW`] or, `real`,
    /// [`REAL_WINDOW`]).
    pub frames: usize,
    pub slow: usize,
    pub mean_us: u64,
    /// A step down by the real frame times of [`REAL_WINDOW`] frames.
    pub real: bool,
    /// The 95th percentile of those frames' work, processor side and card time, microseconds.
    pub work_us: u64,
    pub cpu_us: u64,
    pub card_us: u64,
    /// After a step down: how long until the next step up at the soonest.
    pub wait_us: u64,
}

/// What is kept of a frame of play.
#[derive(Clone, Copy)]
struct Seen {
    period_us: u64,
    cpu_us: u64,
    card_us: u64,
    late: bool,
}

impl Seen {
    fn work_us(&self) -> u64 {
        self.cpu_us.max(self.card_us)
    }

    /// The work as the mean counts it.
    fn counted_work_us(&self) -> u64 {
        self.work_us().min(LONG_US)
    }
}

/// The value at `percent` of `values` (0 for none).
fn percentile(mut values: Vec<u64>, percent: usize) -> u64 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    values[((values.len() - 1) * percent + 50) / 100]
}

fn median3(a: u64, b: u64, c: u64) -> u64 {
    a.max(b).min(a.min(b).max(c))
}

/// Which of the two rates the clock ticks at.
pub(crate) struct Governor {
    /// The high rate's frame time.
    budget_us: u64,
    /// The high rate now.
    high: bool,
    /// The frames of play since the last step, oldest first: at the low rate the last
    /// [`UP_SPAN_US`] of them, at the high one the last [`DOWN_WINDOW`].
    seen: VecDeque<Seen>,
    /// The sum of their periods (at the high rate as [`Governor::counted`] has them), the sum of
    /// their work (each with [`LONG_US`] at the most), and how many have work over the slow
    /// limit.
    span_us: u64,
    work_sum_us: u64,
    slow: usize,
    /// At the high rate, the periods of the last [`REAL_WINDOW`] frames of play, each with
    /// [`LONG_US`] at the most, and their sum.
    real: VecDeque<u64>,
    real_sum_us: u64,
    /// The card's time of the two frames before. An idle stretch of the card is noted at the
    /// send that ends it, which can fall into the next frame: the middle one of three is taken.
    card_before: [u64; 2],
    /// Time since the last frame of play.
    away_us: u64,
    /// Time since the last step down, and the wait asked after it (0 before the first).
    since_down_us: u64,
    wait_us: u64,
    /// Time of play at the high rate since the last step up.
    held_us: u64,
    /// Frames of play still left out after the last step.
    settle: u32,
    /// Time of play since the last break (the most there is before the first one).
    fresh_us: u64,
}

impl Governor {
    /// Starts at the low rate.
    pub(crate) fn new(high_fps: u32) -> Self {
        Governor {
            budget_us: 1_000_000 / u64::from(high_fps.max(1)),
            high: false,
            seen: VecDeque::new(),
            span_us: 0,
            work_sum_us: 0,
            slow: 0,
            real: VecDeque::new(),
            real_sum_us: 0,
            card_before: [0; 2],
            away_us: 0,
            since_down_us: 0,
            wait_us: 0,
            held_us: 0,
            settle: 0,
            fresh_us: u64::MAX,
        }
    }

    /// The most the mean work may be for a step up.
    fn room_us(&self) -> u64 {
        self.budget_us * ROOM_PERCENT / 100
    }

    /// A frame with more work counts as slow for a step up.
    fn slow_us(&self) -> u64 {
        self.budget_us * SLOW_PERCENT / 100
    }

    /// What a frame counts in the span of the rate now. At the high rate, a frame that was not
    /// late waited for its tick, and the clock set its time.
    fn counted(&self, f: &Seen) -> u64 {
        if !self.high {
            f.period_us
        } else if f.late {
            f.period_us.min(LONG_US)
        } else {
            f.period_us.min(self.budget_us)
        }
    }

    /// The most the real frame times of [`REAL_WINDOW`] frames may have on average.
    fn real_most_us(&self) -> u64 {
        self.budget_us * REAL_MOST_PERMILLE / 1000
    }

    fn forget(&mut self) {
        self.real.clear();
        self.real_sum_us = 0;
        self.seen.clear();
        self.span_us = 0;
        self.work_sum_us = 0;
        self.slow = 0;
    }

    /// Takes a frame: the step it brings, if any.
    pub(crate) fn frame(&mut self, f: Frame) -> Option<Step> {
        let card = median3(self.card_before[0], self.card_before[1], f.card_us);
        self.card_before = [self.card_before[1], f.card_us];
        self.since_down_us = self.since_down_us.saturating_add(f.period_us);
        if f.draws < PLAY_DRAWS {
            self.away_us = self.away_us.saturating_add(f.period_us);
            if self.away_us >= AWAY_FORGETS_US {
                self.forget();
            }
            if self.away_us >= BREAK_US {
                self.fresh_us = 0;
            }
            return None;
        }
        self.away_us = 0;
        self.fresh_us = self.fresh_us.saturating_add(f.period_us);
        if self.high {
            self.held_us = self.held_us.saturating_add(f.period_us);
        }
        if self.settle > 0 {
            self.settle -= 1;
            return None;
        }
        let new = Seen {
            period_us: f.period_us,
            cpu_us: f.cpu_us,
            card_us: card,
            late: f.late,
        };
        self.seen.push_back(new);
        self.span_us = self.span_us.saturating_add(self.counted(&new));
        self.work_sum_us += new.counted_work_us();
        self.slow += usize::from(new.work_us() > self.slow_us());
        while let Some(&old) = self.seen.front() {
            let too_old = if self.high {
                self.seen.len() > DOWN_WINDOW
            } else {
                self.span_us - old.period_us >= UP_SPAN_US
            };
            if !too_old {
                break;
            }
            self.seen.pop_front();
            self.span_us -= self.counted(&old);
            self.work_sum_us -= old.counted_work_us();
            self.slow -= usize::from(old.work_us() > self.slow_us());
        }
        if self.high {
            let period = new.period_us.min(LONG_US);
            self.real.push_back(period);
            self.real_sum_us += period;
            if self.real.len() > REAL_WINDOW {
                self.real_sum_us -= self.real.pop_front().unwrap_or(0);
            }
        }
        let frames = self.seen.len();
        let late = self.high && self.span_us > frames as u64 * self.budget_us + DOWN_EXCESS_US;
        let real = self.high
            && !late
            && self.real.len() == REAL_WINDOW
            && self.real_sum_us > REAL_WINDOW as u64 * self.real_most_us();
        let step = if self.high {
            late || real
        } else {
            self.span_us >= UP_SPAN_US
                && frames >= UP_FRAMES_LEAST
                && self.work_sum_us <= frames as u64 * self.room_us()
                && self.slow * 100 <= frames * UP_SLOW_MOST_PERCENT
                && self.since_down_us >= self.wait_us
        };
        if !step {
            return None;
        }
        if self.high {
            let doubles = self.held_us < HELD_US && self.fresh_us >= FRESH_US;
            self.wait_us = if doubles && self.wait_us > 0 {
                (self.wait_us * 2).min(WAIT_MOST_US)
            } else {
                WAIT_US
            };
            self.since_down_us = 0;
        } else {
            self.held_us = 0;
        }
        let p95 = |of: fn(&Seen) -> u64| percentile(self.seen.iter().map(of).collect(), 95);
        let (of, sum_us) = if real {
            (self.real.len(), self.real_sum_us)
        } else if self.high {
            (frames, self.span_us)
        } else {
            (frames, self.work_sum_us)
        };
        let step = Step {
            up: !self.high,
            frames: of,
            slow: self.slow,
            mean_us: sum_us / of.max(1) as u64,
            real,
            work_us: p95(Seen::work_us),
            cpu_us: p95(|f| f.cpu_us),
            card_us: p95(|f| f.card_us),
            wait_us: if self.high { self.wait_us } else { 0 },
        };
        self.high = !self.high;
        self.settle = SETTLE_FRAMES;
        self.forget();
        Some(step)
    }
}

/// The line of a step.
fn step_line(step: &Step, low: u32, high: u32, governor: &Governor) -> String {
    let ms = |us: u64| us as f64 / 1e3;
    let (from, to) = if step.up { (low, high) } else { (high, low) };
    let why = if step.up {
        format!(
            "the last {} frames of play ({} s) needed {:.1} ms each on average (at most {:.1} ms), {} of them more \
             than {:.1} ms",
            step.frames,
            UP_SPAN_US / 1_000_000,
            ms(step.mean_us),
            ms(governor.room_us()),
            step.slow,
            ms(governor.slow_us())
        )
    } else if step.real {
        format!(
            "the last {} frames of play took {:.1} ms each on average (more than {:.1} ms); the next step up in {} s \
             at the soonest",
            step.frames,
            ms(step.mean_us),
            ms(governor.real_most_us()),
            step.wait_us / 1_000_000
        )
    } else {
        format!(
            "the last {} frames of play took {:.1} ms each on average, a frame that waited for its tick counted with \
             {:.1} ms at the most (more than {:.1} ms); the next step up in {} s at the soonest",
            step.frames,
            ms(step.mean_us),
            ms(governor.budget_us),
            ms(governor.budget_us + DOWN_EXCESS_US / DOWN_WINDOW as u64),
            step.wait_us / 1_000_000
        )
    };
    format!(
        "adaptive frame cap: {from} -> {to} frames a second: {why} (95th percentile of the work {:.1} ms, processor \
         side {:.1}, card {:.1})",
        ms(step.work_us),
        ms(step.cpu_us),
        ms(step.card_us)
    )
}

/// What the last minute held, for its line.
#[derive(Default)]
pub(crate) struct Minute {
    /// Time at the low and at the high rate, and the part of both not in play.
    at_us: [u64; 2],
    away_us: u64,
    ups: u32,
    downs: u32,
    /// Frames of play that were late.
    late: u32,
    /// Of each frame of play.
    work: Vec<u64>,
    cpu: Vec<u64>,
    card: Vec<u64>,
}

impl Minute {
    /// Takes a frame that ran at the high rate (`high`) or the low one, and the step it brought:
    /// the line, once the minute is full.
    pub(crate) fn add(
        &mut self,
        f: Frame,
        high: bool,
        step: Option<Step>,
        rates: (u32, u32),
    ) -> Option<String> {
        self.at_us[usize::from(high)] += f.period_us;
        if f.draws < PLAY_DRAWS {
            self.away_us += f.period_us;
        } else {
            self.late += u32::from(f.late);
            self.work.push(f.cpu_us.max(f.card_us));
            self.cpu.push(f.cpu_us);
            self.card.push(f.card_us);
        }
        match step {
            Some(s) if s.up => self.ups += 1,
            Some(_) => self.downs += 1,
            None => {}
        }
        if self.at_us[0] + self.at_us[1] < 60_000_000 {
            return None;
        }
        let m = std::mem::take(self);
        let s = |us: u64| us as f64 / 1e6;
        let ms = |values: &[u64], percent: usize| percentile(values.to_vec(), percent) as f64 / 1e3;
        Some(format!(
            "adaptive frame cap, the last {:.0} s: {:.1} s at {} frames a second, {:.1} s at {} ({:.1} s of both in \
             loads and menus); steps up {}, down {}; of {} frames of play, work median {:.1} ms, 95th percentile \
             {:.1}, longest {:.1}; processor side median {:.1}, 95th percentile {:.1}; card median {:.1}, 95th \
             percentile {:.1}; {} of the frames of play late",
            s(m.at_us[0] + m.at_us[1]),
            s(m.at_us[1]),
            rates.1,
            s(m.at_us[0]),
            rates.0,
            s(m.away_us),
            m.ups,
            m.downs,
            m.work.len(),
            ms(&m.work, 50),
            ms(&m.work, 95),
            ms(&m.work, 100),
            ms(&m.cpu, 50),
            ms(&m.cpu, 95),
            ms(&m.card, 50),
            ms(&m.card, 95),
            m.late,
        ))
    }
}

/// Whether the clock ticks at the high rate now (read by `crate::frame`).
static HIGH: AtomicBool = AtomicBool::new(false);

pub(crate) fn high() -> bool {
    HIGH.load(Relaxed)
}

thread_local! {
    /// What this thread slept in frame event waits since its last present, microseconds, and
    /// whether one of its blocking waits found its tick past.
    static SLEPT_US: Cell<u64> = const { Cell::new(0) };
    static LATE: Cell<bool> = const { Cell::new(false) };
}

/// A frame event wait on this thread slept for `time`.
pub(crate) fn slept(time: Duration) {
    SLEPT_US.set(SLEPT_US.get() + time.as_micros() as u64);
}

/// A blocking frame event wait on this thread found its tick past.
pub(crate) fn late() {
    LATE.set(true);
}

/// What [`presented`] keeps.
struct Live {
    /// Of the present before: its moment, the card's idle time so far and the draws so far.
    at: Instant,
    idle_us: u64,
    draws: u64,
    governor: Governor,
    minute: Minute,
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);

/// The title presented a frame, on the thread that calls this. Nothing without a range in
/// `SIMONE_FRAME_CAP`.
pub(crate) fn presented() {
    let Some((low, high)) = crate::frame::range() else {
        return;
    };
    let slept = SLEPT_US.replace(0);
    let late = LATE.replace(false);
    let (at, idle_us, draws) = (
        Instant::now(),
        crate::host::card_idle_us(),
        crate::draw::drawn(),
    );
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(l) = live.as_mut() else {
        *live = Some(Live {
            at,
            idle_us,
            draws,
            governor: Governor::new(high),
            minute: Minute::default(),
        });
        return;
    };
    let period_us = at.duration_since(l.at).as_micros() as u64;
    let frame = Frame {
        period_us,
        cpu_us: period_us.saturating_sub(slept),
        card_us: period_us.saturating_sub(idle_us.saturating_sub(l.idle_us)),
        draws: draws.saturating_sub(l.draws),
        late,
    };
    (l.at, l.idle_us, l.draws) = (at, idle_us, draws);
    let ran_high = l.governor.high;
    let step = l.governor.frame(frame);
    if let Some(step) = &step {
        HIGH.store(step.up, Relaxed);
        crate::frame::recap();
        tracing::info!("{}", step_line(step, low, high, &l.governor));
    }
    if let Some(line) = l.minute.add(frame, ran_high, step, (low, high)) {
        let refills = crate::frame::refills();
        tracing::info!("{line}; {refills} refills of the queue");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame of play at the governor's rate (25 or 30 a second) with `cpu` and `card` ms of
    /// work: its period is the rate's, or the work's if that is longer.
    fn frame(g: &Governor, cpu: f64, card: f64) -> Frame {
        let interval = if g.high { 33_333 } else { 40_000 };
        let us = |ms: f64| (ms * 1000.0) as u64;
        Frame {
            period_us: us(cpu.max(card)).max(interval),
            cpu_us: us(cpu),
            card_us: us(card),
            draws: 5000,
            late: us(cpu.max(card)) > interval,
        }
    }

    /// Runs `seconds` of frames with the loads `load` gives by frame number: the steps, each
    /// with the second it came at.
    fn run(g: &mut Governor, seconds: f64, load: impl Fn(u64) -> (f64, f64)) -> Vec<(bool, f64)> {
        let (mut t, mut n, mut steps) = (0u64, 0u64, Vec::new());
        while (t as f64) < seconds * 1e6 {
            let (cpu, card) = load(n);
            let f = frame(g, cpu, card);
            t += f.period_us;
            n += 1;
            if let Some(step) = g.frame(f) {
                steps.push((step.up, t as f64 / 1e6));
            }
        }
        steps
    }

    /// A governor at the high rate.
    fn high() -> Governor {
        let mut g = Governor::new(30);
        assert_eq!(run(&mut g, 11.0, |_| (20.0, 18.0)).len(), 1);
        assert!(g.high);
        g
    }

    #[test]
    fn a_steady_light_load_goes_up_once_after_ten_seconds() {
        let mut g = Governor::new(30);
        let steps = run(&mut g, 120.0, |_| (20.0, 25.0));
        assert_eq!(steps.len(), 1, "{steps:?}");
        assert!(steps[0].0);
        assert!((9.9..11.0).contains(&steps[0].1), "{steps:?}");
    }

    #[test]
    fn a_heavy_load_comes_down_within_a_second() {
        for load in [(44.0, 20.0), (20.0, 40.0), (36.0, 36.0)] {
            let mut g = high();
            let steps = run(&mut g, 20.0, |_| load);
            assert_eq!(steps.len(), 1, "{load:?} {steps:?}");
            assert!(!steps[0].0);
            assert!(steps[0].1 <= 2.0, "{load:?} {steps:?}");
        }
    }

    #[test]
    fn a_load_near_the_border_does_not_swing() {
        // Between the room (30.7) and the step down (35.6): neither up nor down.
        for load in [31.0, 32.5, 34.0] {
            let mut g = Governor::new(30);
            assert!(run(&mut g, 120.0, |_| (load, 20.0)).is_empty(), "{load}");
            let mut g = high();
            assert!(run(&mut g, 120.0, |_| (load, 20.0)).is_empty(), "{load}");
        }
        // A mean in the room, but one frame in ten slow: not room.
        let mut g = Governor::new(30);
        assert!(
            run(&mut g, 120.0, |n| (
                if n % 10 == 0 { 36.0 } else { 27.0 },
                20.0
            ))
            .is_empty()
        );
        // Every other frame over the mean's limit, none slow, the mean over it: not room.
        let mut g = Governor::new(30);
        assert!(
            run(&mut g, 120.0, |n| (
                if n % 2 == 0 { 29.0 } else { 33.0 },
                20.0
            ))
            .is_empty()
        );
        // One frame in four over the frame time at the high rate: it stays.
        let mut g = high();
        assert!(
            run(&mut g, 120.0, |n| (
                if n % 4 == 0 { 36.0 } else { 27.0 },
                20.0
            ))
            .is_empty()
        );
    }

    #[test]
    fn the_work_is_the_larger_of_the_processor_side_and_the_card() {
        let mut g = Governor::new(30);
        assert!(run(&mut g, 60.0, |_| (10.0, 31.0)).is_empty());
        let mut g = Governor::new(30);
        assert!(run(&mut g, 60.0, |_| (31.0, 10.0)).is_empty());
    }

    #[test]
    fn one_long_frame_or_a_short_burst_does_not_step_down() {
        let mut g = high();
        assert!(
            run(&mut g, 30.0, |n| (
                if n == 100 { 500.0 } else { 25.0 },
                20.0
            ))
            .is_empty()
        );
        // Hitches of five frames, far apart.
        let mut g = high();
        assert!(
            run(&mut g, 30.0, |n| (
                if n % 100 < 5 { 60.0 } else { 25.0 },
                20.0
            ))
            .is_empty()
        );
    }

    #[test]
    fn an_idle_stretch_of_the_card_noted_one_frame_late_is_not_work() {
        // Every tenth frame gets no idle time (the whole period as card time), the next one
        // all of two frames' idle time.
        let mut g = Governor::new(30);
        let steps = run(&mut g, 30.0, |n| match n % 10 {
            0 => (10.0, 40.0),
            1 => (10.0, 0.0),
            _ => (10.0, 20.0),
        });
        assert_eq!(steps.len(), 1, "{steps:?}");
    }

    #[test]
    fn after_a_step_down_the_next_step_up_waits_and_waits_longer_when_tries_fail() {
        // A load that looks light at the low rate and is too high at the high one.
        let mut g = Governor::new(30);
        let (mut t, mut steps) = (0u64, Vec::new());
        while t < 1_000_000_000 {
            let f = frame(&g, if g.high { 36.0 } else { 25.0 }, 20.0);
            t += f.period_us;
            if let Some(step) = g.frame(f) {
                steps.push((step.up, t));
            }
        }
        // From each step down to the step up that follows it, in microseconds.
        let waits: Vec<u64> = steps
            .windows(2)
            .filter(|w| !w[0].0)
            .map(|w| w[1].1 - w[0].1)
            .collect();
        for (wait, least) in waits.iter().zip([30, 60, 120, 240, 300]) {
            let least = least * 1_000_000;
            assert!(*wait >= least && *wait < least + 1_000_000, "{waits:?}");
        }
        assert!(waits.len() >= 5, "{waits:?}");
        // A high rate that held a minute of play: the short wait again.
        run(&mut g, 400.0, |_| (20.0, 20.0));
        assert!(g.high);
        run(&mut g, 70.0, |_| (20.0, 20.0));
        let down = run(&mut g, 2.0, |_| (40.0, 20.0));
        assert_eq!(down.len(), 1);
        assert_eq!(g.wait_us, WAIT_US);
    }

    /// The frames at 30 of a step up that failed in a run of the test PC (an indoor scene, each
    /// as period, processor side and card time in microseconds, and whether it was late). The
    /// presenting thread's wait for the tick goes from 22 ms to none in 15 frames, because a
    /// thread before it needs a little more than 33.3 ms. Then the frames are late.
    const DRAIN: [(u64, u64, u64, bool); 37] = [
        (33_781, 11_662, 27_861, false),
        (33_372, 11_817, 28_340, false),
        (33_800, 13_833, 28_331, false),
        (32_778, 13_367, 27_676, false),
        (34_515, 18_356, 28_983, false),
        (32_296, 14_938, 27_866, false),
        (34_096, 16_240, 29_647, false),
        (32_794, 18_051, 28_426, false),
        (33_850, 15_326, 28_504, false),
        (32_703, 17_679, 28_368, false),
        (32_769, 23_393, 24_038, false),
        (33_688, 23_350, 30_053, false),
        (38_025, 24_230, 33_015, false),
        (29_353, 18_746, 24_945, false),
        (34_165, 23_957, 30_672, false),
        (34_499, 34_423, 18_795, true),
        (33_145, 33_090, 26_386, true),
        (35_620, 35_504, 28_926, true),
        (30_998, 30_991, 26_572, true),
        (31_496, 29_790, 26_159, false),
        (38_215, 38_170, 30_172, true),
        (33_818, 33_809, 28_217, true),
        (37_672, 37_629, 24_904, true),
        (38_132, 38_097, 29_908, true),
        (31_330, 31_239, 26_993, true),
        (32_706, 32_701, 26_661, true),
        (34_296, 34_217, 26_355, true),
        (32_776, 32_699, 26_934, true),
        (31_420, 31_291, 27_894, true),
        (30_445, 30_413, 26_256, true),
        (33_857, 33_834, 27_374, true),
        (29_641, 29_637, 26_205, true),
        (32_442, 32_441, 26_617, true),
        (30_779, 28_966, 30_284, false),
        (39_907, 39_750, 28_173, true),
        (24_851, 24_114, 24_851, false),
        (41_878, 41_796, 30_601, true),
    ];

    /// A frame of a run: period, processor side and card time, microseconds.
    fn recorded(period_us: u64, cpu_us: u64, card_us: u64, late: bool) -> Frame {
        Frame {
            period_us,
            cpu_us,
            card_us,
            draws: 2000,
            late,
        }
    }

    #[test]
    fn late_frames_at_30_frames_a_second_do_not_step_down() {
        let mut g = high();
        for &(period, cpu, card, late) in DRAIN.iter().cycle().take(DRAIN.len() * 4) {
            assert!(g.frame(recorded(period, cpu, card, late)).is_none());
        }
        assert!(g.high);
    }

    /// The first frames of a heavy view at 30 in the same run (25 frames a second).
    const HEAVY: [(u64, u64, u64); 30] = [
        (33_842, 33_282, 32_903),
        (36_340, 36_336, 34_189),
        (38_850, 38_651, 30_920),
        (42_597, 42_545, 42_597),
        (45_266, 45_043, 36_974),
        (36_962, 36_946, 36_610),
        (33_091, 32_994, 27_178),
        (38_839, 38_672, 38_839),
        (35_912, 35_867, 34_128),
        (51_594, 51_309, 30_350),
        (33_619, 33_489, 31_099),
        (42_220, 42_059, 41_194),
        (41_530, 41_477, 33_095),
        (40_346, 40_089, 35_416),
        (38_574, 38_482, 34_393),
        (32_196, 32_017, 24_116),
        (38_179, 37_746, 37_884),
        (40_774, 40_738, 36_132),
        (39_997, 39_696, 36_606),
        (34_846, 34_813, 31_723),
        (41_020, 40_778, 34_813),
        (41_472, 41_460, 33_342),
        (36_842, 36_262, 33_026),
        (35_106, 34_244, 34_427),
        (40_784, 40_588, 36_563),
        (42_653, 42_621, 27_193),
        (36_027, 35_836, 31_138),
        (41_111, 40_833, 35_412),
        (48_991, 48_979, 39_315),
        (35_799, 35_787, 32_975),
    ];

    /// 40 frames of an indoor view at 25 (card time 30.4 ms, none under 29.0 ms). A later view
    /// of this kind held 29.9 frames a second at a fixed 30.
    const HOLDS: [(u64, u64, u64); 40] = [
        (40_818, 9_737, 29_942),
        (39_769, 11_554, 31_050),
        (39_686, 9_234, 29_283),
        (39_680, 10_694, 31_081),
        (40_371, 9_960, 30_179),
        (40_703, 11_355, 30_452),
        (39_616, 12_241, 30_346),
        (39_770, 10_730, 30_355),
        (40_207, 11_350, 30_583),
        (39_400, 10_774, 29_827),
        (40_703, 11_482, 29_442),
        (39_760, 10_687, 30_906),
        (40_296, 9_020, 29_986),
        (39_299, 9_874, 30_330),
        (41_164, 10_305, 29_835),
        (38_956, 10_585, 30_485),
        (40_799, 11_541, 30_913),
        (39_204, 11_130, 30_091),
        (40_705, 10_823, 29_758),
        (39_478, 10_131, 30_317),
        (39_847, 11_063, 30_071),
        (41_214, 13_253, 30_959),
        (38_620, 8_698, 29_624),
        (40_068, 11_107, 30_406),
        (39_774, 9_437, 29_690),
        (40_415, 11_046, 30_437),
        (39_758, 9_445, 30_358),
        (40_225, 11_155, 30_332),
        (39_812, 10_176, 30_317),
        (40_245, 11_234, 30_819),
        (39_829, 9_963, 29_930),
        (40_036, 10_386, 30_906),
        (40_879, 10_942, 30_137),
        (40_341, 11_563, 33_847),
        (38_966, 10_344, 29_649),
        (39_727, 10_843, 30_733),
        (40_979, 11_153, 30_143),
        (39_077, 13_074, 31_429),
        (40_074, 11_064, 29_839),
        (40_650, 10_482, 30_314),
    ];

    #[test]
    fn a_view_with_a_card_time_of_30_ms_goes_up() {
        let mut g = Governor::new(30);
        let up = HOLDS
            .iter()
            .cycle()
            .take(600)
            .position(|&(period, cpu, card)| {
                g.frame(recorded(period, cpu, card, false))
                    .is_some_and(|step| step.up && step.slow == 0 && step.mean_us < 30_700)
            });
        // After 10 s of play.
        assert!(up.is_some_and(|n| (245..260).contains(&n)), "{up:?}");
    }

    #[test]
    fn a_heavy_view_does_not_go_up() {
        let mut g = Governor::new(30);
        for &(period, cpu, card) in HEAVY.iter().cycle().take(1500) {
            assert!(g.frame(recorded(period, cpu, card, false)).is_none());
        }
    }

    #[test]
    fn one_long_frame_in_ten_seconds_does_not_hold_back_a_step_up() {
        let mut g = Governor::new(30);
        let steps = run(&mut g, 12.0, |n| (if n == 50 { 800.0 } else { 27.0 }, 20.0));
        assert_eq!(steps.len(), 1, "{steps:?}");
    }

    /// The 45 frames before a step down in a run at 30 (period, late). Their mean is 35.6 ms, but
    /// only 5 are late: the others waited for the ticks of a refill.
    #[rustfmt::skip]
    const REFILLED: [(u64, bool); 45] = [
        (35_700, false), (35_700, false), (36_100, false), (36_600, false),
        (35_300, false), (32_700, false), (33_500, false), (33_400, false),
        (33_600, false), (34_200, false), (36_800, true), (36_400, false),
        (37_200, true), (36_600, false), (36_400, false), (35_400, false),
        (36_100, false), (35_900, false), (36_600, false), (36_000, false),
        (35_700, false), (35_500, false), (36_500, false), (36_000, false),
        (35_500, false), (36_700, false), (35_400, false), (36_700, false),
        (35_300, false), (31_500, false), (32_800, false), (33_200, false),
        (33_900, true), (37_300, true), (36_500, false), (35_600, false),
        (36_500, false), (36_300, false), (35_400, false), (36_500, false),
        (35_300, false), (36_500, false), (36_200, false), (36_000, false),
        (37_600, true),
    ];

    #[test]
    fn the_ticks_of_a_refill_do_not_step_down_in_a_few_seconds() {
        // For 9 s: no step, though the frames take 35.6 ms on average.
        let mut g = high();
        for &(period, late) in REFILLED.iter().cycle().take(270) {
            assert!(g.frame(recorded(period, period, 30_000, late)).is_none());
        }
        // The same frames, all late, are slow frames.
        let mut g = high();
        assert!(
            REFILLED
                .iter()
                .cycle()
                .take(90)
                .any(|&(period, _)| g.frame(recorded(period, period, 30_000, true)).is_some())
        );
    }

    /// Takes `frames` frames of a pattern of refills that follow each other: `on` frames of
    /// 36.0 ms on a tick, `late` late ones of 36.0 ms, `plain` ones of 33.3 ms. The frame of the
    /// step down and its mean.
    fn refills(on: u64, late: u64, plain: u64, frames: u64) -> Option<(u64, Step)> {
        let mut g = high();
        // Only the frames of the pattern count.
        g.forget();
        (0..frames).find_map(|n| {
            let at = n % (on + late + plain);
            let period = if at < on + late { 36_000 } else { 33_333 };
            let is_late = at >= on && at < on + late;
            g.frame(recorded(period, period, 30_000, is_late))
                .map(|step| (n, step))
        })
    }

    #[test]
    fn refills_that_follow_each_other_step_down_after_ten_seconds() {
        let (n, step) = refills(20, 3, 0, 900).expect("a step down");
        assert!(!step.up && step.real);
        assert_eq!((step.frames, step.mean_us), (300, 36_000));
        // The 300th frame.
        assert_eq!(n, 299);
    }

    #[test]
    fn a_rate_of_29_frames_a_second_with_refills_stays() {
        // One refill of 8 ticks and 1 late frame in 45 frames: 33.9 ms on average.
        assert!(refills(8, 1, 36, 3000).is_none());
    }

    #[test]
    fn a_heavy_view_steps_down_in_about_a_second() {
        let mut g = high();
        let down = HEAVY.iter().chain(&HEAVY).position(|&(period, cpu, card)| {
            g.frame(recorded(period, cpu, card, true))
                .is_some_and(|step| !step.up)
        });
        // After the 8 frames left out, within 30 more.
        assert!(down.is_some_and(|n| (8..38).contains(&n)), "{down:?}");
    }

    #[test]
    fn the_frames_right_after_a_step_count_for_nothing() {
        let mut g = high();
        assert!(run(&mut g, 1.0, |_| (40.0, 20.0)).iter().any(|s| !s.0));
        // The processor side still reads high after the step down.
        let mut g = high();
        while {
            let f = frame(&g, 40.0, 20.0);
            g.frame(f).is_none()
        } {}
        for cpu in [28.0, 31.1, 24.5, 19.6, 13.8, 8.4, 10.5, 11.8] {
            let f = frame(&g, cpu, 28.0);
            assert!(g.frame(f).is_none());
        }
        assert!(g.seen.is_empty());
    }

    #[test]
    fn a_step_up_that_fails_soon_after_a_break_asks_the_short_wait() {
        // Light until the step up, then too much until the step down: the wait it asks.
        let fails = |g: &mut Governor| {
            for cpu in [25.0, 36.0] {
                while {
                    let f = frame(g, cpu, 20.0);
                    g.frame(f).is_none()
                } {}
            }
            g.wait_us / 1_000_000
        };
        let mut g = Governor::new(30);
        assert_eq!([fails(&mut g), fails(&mut g), fails(&mut g)], [30, 60, 120]);
        // A break of 150 s, then the try after it fails.
        for _ in 0..3750 {
            g.frame(menu(40, 2));
        }
        assert_eq!(fails(&mut g), 30);
        // The next one is in steady play: the wait doubles again.
        assert_eq!(fails(&mut g), 60);
    }

    /// A frame of a load or a menu: `ms` long, with `work` ms of processor side.
    fn menu(ms: u64, work: u64) -> Frame {
        Frame {
            period_us: ms * 1000,
            cpu_us: work * 1000,
            card_us: 1000,
            draws: 11,
            late: false,
        }
    }

    #[test]
    fn loads_and_menus_bring_no_step_and_forget_what_was_seen() {
        // A light menu at the low rate and a loading screen whose present blocks at the high
        // one, each for a minute.
        let mut g = Governor::new(30);
        for _ in 0..1500 {
            assert!(g.frame(menu(40, 2)).is_none());
        }
        let mut g = high();
        for _ in 0..1800 {
            assert!(g.frame(menu(33, 40)).is_none());
        }
        assert!(g.high);
        // Nine seconds of light play, a menu, and nine more: not ten in one piece.
        let mut g = Governor::new(30);
        assert!(run(&mut g, 9.0, |_| (20.0, 20.0)).is_empty());
        for _ in 0..50 {
            g.frame(menu(40, 2));
        }
        assert!(run(&mut g, 9.0, |_| (20.0, 20.0)).is_empty());
        assert_eq!(run(&mut g, 2.0, |_| (20.0, 20.0)).len(), 1);
    }

    #[test]
    fn a_minute_has_one_line_with_the_time_at_each_rate() {
        let mut minute = Minute::default();
        let f = Frame {
            period_us: 40_000,
            cpu_us: 20_000,
            card_us: 30_000,
            draws: 5000,
            late: false,
        };
        let mut lines = Vec::new();
        for n in 0..1500 {
            if let Some(line) = minute.add(f, n >= 1000, None, (25, 30)) {
                lines.push(line);
            }
        }
        assert_eq!(lines.len(), 1);
        let line = &lines[0];
        assert!(
            line.contains("the last 60 s: 20.0 s at 30 frames a second, 40.0 s at 25"),
            "{line}"
        );
        assert!(
            line.contains("of 1500 frames of play, work median 30.0 ms"),
            "{line}"
        );
        assert!(line.contains("processor side median 20.0"), "{line}");
    }
}
