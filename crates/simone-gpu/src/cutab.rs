//! Cuts of the replay path, old against new, in turns inside one run.
//!
//! A cut that takes a few percent from the processor time of a draw cannot be
//! shown with one run for each side: the place, the load and the frames differ
//! between two runs by more than that. `SIMONE_CUT_AB=<names>[:<frames>]`
//! (a measurement tool, off by default) gives the named cuts their old path
//! for `frames` frames of the title, their new path for the next `frames`,
//! and so on in turns. The names are those of [`Cut::name`], with commas, or
//! `all`. A cut with no name in the value follows its own switch. A named cut
//! whose own switch is off takes its old path in both arms.
//!
//! `each` measures every cut by itself in the one run: each turn of new paths
//! follows a turn in which one cut takes its old path, the cuts one after the
//! other, and the report has one line for each cut.
//!
//! Each replay job (`crate::list::deferred`) is timed with the processor time
//! of its thread and counts its draw-type commands. A job counts for the arm
//! of its turn when it began and ended in that turn, and began after the
//! first frames of the turn ([`guard`]): a job that runs while the paths
//! change counts for no arm. Once a minute a line gives, since the start of
//! the run, the processor microseconds for each draw or dispatch of the two
//! arms, the spread of that number over the turns, and the difference between
//! each turn of old paths and the turn of new paths after it.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// A cut that can take its old path for a turn. The bit of a cut in [`OLD`]
/// is its place in [`Cut::ALL`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Cut {
    FedBorrow,
    StripedCounts,
    HostedOnce,
}

impl Cut {
    pub(crate) const ALL: [Cut; 3] = [Cut::FedBorrow, Cut::StripedCounts, Cut::HostedOnce];

    /// The cut's name in `SIMONE_CUT_AB`.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Cut::FedBorrow => "fed_borrow",
            Cut::StripedCounts => "striped_counts",
            Cut::HostedOnce => "hosted_once",
        }
    }

    const fn bit(self) -> u32 {
        1 << self as u32
    }
}

/// The cuts that take their old path now, one bit each. 0 in a run with no
/// turns. Alone on its line of memory: every replay thread reads it at every
/// place that asks, and only a change of turn writes it.
#[repr(align(64))]
struct Alone(AtomicU32);

static OLD: Alone = Alone(AtomicU32::new(0));

/// Whether `cut` takes its old path now, by the turns. False in a run with
/// no `SIMONE_CUT_AB`: the cut's own switch then says which path it takes.
#[inline]
pub(crate) fn old(cut: Cut) -> bool {
    OLD.0.load(Relaxed) & cut.bit() != 0
}

/// Frames of a turn when the value names none.
const TURN: u64 = 60;
/// Draws and dispatches a frame below which a turn does not count: the menu,
/// the map and a load are not what the cuts are for.
const LEAST_DRAWS_A_FRAME: u64 = 1_000;

/// What `SIMONE_CUT_AB` asks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Config {
    /// The bits of the named cuts.
    cuts: u32,
    /// Frames a turn lasts.
    frames: u64,
    /// Whether an old turn gives one of the named cuts its old path, the
    /// cuts one after the other (`each`), and not all of them.
    each: bool,
}

impl Config {
    fn names(&self) -> String {
        Self::names_of(self.cuts)
    }

    fn names_of(cuts: u32) -> String {
        let names: Vec<&str> = Cut::ALL
            .iter()
            .filter(|c| cuts & c.bit() != 0)
            .map(|c| c.name())
            .collect();
        names.join(", ")
    }

    /// The sets of cuts that take their old path together: the named ones as
    /// one set, or with `each` one set for each.
    fn sets(&self) -> usize {
        if self.each {
            self.cuts.count_ones().max(1) as usize
        } else {
            1
        }
    }

    /// The set that old turn `turn` is for.
    fn set_of(&self, turn: u64) -> usize {
        (turn / 2 % self.sets() as u64) as usize
    }

    /// The bits of set `set`.
    fn set_bits(&self, set: usize) -> u32 {
        if !self.each {
            return self.cuts;
        }
        Cut::ALL
            .iter()
            .map(|c| c.bit())
            .filter(|bit| self.cuts & bit != 0)
            .nth(set)
            .unwrap_or(0)
    }

    /// The turn that frame `frame` is in, and whether the frame is past the
    /// first frames of its turn ([`guard`]).
    fn place(&self, frame: u64) -> (u64, bool) {
        (
            frame / self.frames,
            frame % self.frames >= guard(self.frames),
        )
    }

    /// The bits of the cuts that take their old path in turn `turn`: the
    /// set of the turn in an even turn, none in an odd turn.
    fn old_bits(&self, turn: u64) -> u32 {
        if turn.is_multiple_of(2) {
            self.set_bits(self.set_of(turn))
        } else {
            0
        }
    }
}

/// Frames at the start of a turn whose jobs do not count: lists recorded in
/// the turn before are still replayed then.
fn guard(frames: u64) -> u64 {
    (frames / 8).clamp(1, 8)
}

/// What a value of `SIMONE_CUT_AB` asks: `Ok(None)` for off (unset, empty,
/// `0`, `off`), `Err` for a value that is not `<names>[:<frames>]` with
/// names of [`Cut::name`] (commas between) or `all`, and 8 to 100,000 frames.
fn parse(value: Option<&str>) -> Result<Option<Config>, ()> {
    let value = match value.map(str::trim) {
        None | Some("") | Some("0") => return Ok(None),
        Some(v) if v.eq_ignore_ascii_case("off") => return Ok(None),
        Some(v) => v,
    };
    let (names, frames) = match value.split_once(':') {
        None => (value, TURN),
        Some((names, frames)) => (
            names,
            frames
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|f| (8..=100_000).contains(f))
                .ok_or(())?,
        ),
    };
    let all = Cut::ALL.iter().fold(0, |bits, c| bits | c.bit());
    if names.trim().eq_ignore_ascii_case("each") {
        return Ok(Some(Config {
            cuts: all,
            frames,
            each: true,
        }));
    }
    let mut cuts = 0;
    for name in names.split(',').map(str::trim) {
        if name.eq_ignore_ascii_case("all") {
            cuts |= all;
        } else {
            cuts |= Cut::ALL
                .iter()
                .find(|c| name.eq_ignore_ascii_case(c.name()))
                .ok_or(())?
                .bit();
        }
    }
    Ok(Some(Config {
        cuts,
        frames,
        each: false,
    }))
}

/// The run's config, with the time and the ticks at its first ask (for the
/// rate of the ticks).
struct Run {
    config: Config,
    started: Instant,
    ticks: u64,
}

fn run() -> Option<&'static Run> {
    static RUN: OnceLock<Option<Run>> = OnceLock::new();
    RUN.get_or_init(|| {
        let value = std::env::var("SIMONE_CUT_AB").ok();
        let config = match parse(value.as_deref()) {
            Ok(config) => config?,
            Err(()) => {
                tracing::warn!(
                    value = value.as_deref().unwrap_or_default(),
                    "SIMONE_CUT_AB: not <names>[:<frames>] (names: {}, with commas, or all, or each; frames from 8); no turns",
                    Cut::ALL.map(Cut::name).join(", ")
                );
                return None;
            }
        };
        tracing::info!(
            "cut A/B (SIMONE_CUT_AB): on; turns of {} frames of the title: the old paths of {}{}, then the new \
             paths (a measurement tool)",
            config.frames,
            config.names(),
            if config.each { ", one cut at a time" } else { "" }
        );
        Some(Run { config, started: Instant::now(), ticks: crate::replaycost::ticks() })
    })
    .as_ref()
}

/// A replay job that is timed.
pub(crate) struct Job {
    turn: u64,
    /// Whether it began past the first frames of its turn.
    settled: bool,
    ticks: u64,
    draws: u64,
}

/// A replay job starts on this thread: the paths of the turn are set, and
/// the job is timed. `draws` gives the job's draw-type commands, asked only
/// in a run with turns. None without `SIMONE_CUT_AB`.
#[inline]
pub(crate) fn begin(draws: impl FnOnce() -> usize) -> Option<Job> {
    let run = run()?;
    let (turn, settled) = run.config.place(crate::frame::current());
    let bits = run.config.old_bits(turn);
    // (Only at a change of turn, so that the line stays shared.)
    if OLD.0.load(Relaxed) != bits {
        OLD.0.store(bits, Relaxed);
    }
    let draws = draws() as u64;
    Some(Job {
        turn,
        settled,
        ticks: crate::replaycost::thread_ticks(),
        draws,
    })
}

static TALLY: Mutex<Tally> = Mutex::new(Tally::new());
static GATE: crate::minute::Gate = crate::minute::Gate::new();

/// The job that [`begin`] timed is done.
pub(crate) fn end(job: Option<Job>) {
    let (Some(job), Some(run)) = (job, run()) else {
        return;
    };
    let ticks = crate::replaycost::thread_ticks().saturating_sub(job.ticks);
    let frame = crate::frame::current();
    let (turn, _) = run.config.place(frame);
    let mut tally = TALLY.lock().unwrap_or_else(|e| e.into_inner());
    if job.settled && turn == job.turn {
        tally.add(&run.config, turn, frame, ticks, job.draws);
    }
    if GATE.due(crate::host::now_ms()).is_some() {
        // Ticks a microsecond, over the whole run so far.
        let micros = run.started.elapsed().as_micros() as f64;
        let rate = crate::replaycost::ticks().saturating_sub(run.ticks) as f64 / micros.max(1.0);
        for set in 0..run.config.sets() {
            tracing::info!("{}", tally.text(&run.config, set, rate));
        }
    }
}

/// The mean and the spread of numbers given one by one.
#[derive(Clone, Copy, Debug)]
struct Spread {
    n: u64,
    mean: f64,
    /// The sum of the squares of the distances from the mean.
    squares: f64,
}

impl Spread {
    const fn new() -> Self {
        Spread {
            n: 0,
            mean: 0.0,
            squares: 0.0,
        }
    }

    fn add(&mut self, x: f64) {
        self.n += 1;
        let off = x - self.mean;
        self.mean += off / self.n as f64;
        self.squares += off * (x - self.mean);
    }

    /// The standard deviation of the numbers (0 with less than two).
    fn sd(&self) -> f64 {
        if self.n < 2 {
            0.0
        } else {
            (self.squares / (self.n - 1) as f64).sqrt()
        }
    }

    /// The standard error of the mean (0 with less than two).
    fn error(&self) -> f64 {
        if self.n < 2 {
            0.0
        } else {
            self.sd() / (self.n as f64).sqrt()
        }
    }
}

/// The sums of one turn.
#[derive(Clone, Copy, Debug)]
struct Turn {
    number: u64,
    ticks: u64,
    draws: u64,
    jobs: u64,
    frames: u64,
    last_frame: u64,
}

/// The sums of one arm: old paths or new paths.
#[derive(Clone, Copy, Debug)]
struct Arm {
    ticks: u64,
    draws: u64,
    jobs: u64,
    frames: u64,
    /// The ticks for each draw, turn by turn.
    turns: Spread,
}

impl Arm {
    const fn new() -> Self {
        Arm {
            ticks: 0,
            draws: 0,
            jobs: 0,
            frames: 0,
            turns: Spread::new(),
        }
    }
}

/// The sets of cuts there can be: one for each cut ([`Config::sets`]).
const SETS: usize = Cut::ALL.len();

/// The sums of the run.
struct Tally {
    /// The turn that jobs are being added to.
    open: Option<Turn>,
    /// The old turns, set by set.
    old: [Arm; SETS],
    /// The turns of new paths.
    new: Arm,
    /// The ticks for each draw of an old turn less those of the new turn
    /// after it, pair by pair, set by set.
    pairs: [Spread; SETS],
    /// The last old turn that counted: its number and ticks for each draw.
    old_turn: Option<(u64, f64)>,
    /// Turns left out for too few draws.
    skipped: u64,
}

impl Tally {
    const fn new() -> Self {
        Tally {
            open: None,
            old: [const { Arm::new() }; SETS],
            new: Arm::new(),
            pairs: [const { Spread::new() }; SETS],
            old_turn: None,
            skipped: 0,
        }
    }

    /// Adds a job of turn `turn` that ended in frame `frame`.
    fn add(&mut self, config: &Config, turn: u64, frame: u64, ticks: u64, draws: u64) {
        if let Some(open) = self.open {
            // (A job of a turn that is closed already counts for nothing.)
            if turn < open.number {
                return;
            }
            if turn > open.number {
                self.close(config, open);
                self.open = None;
            }
        }
        let open = self.open.get_or_insert(Turn {
            number: turn,
            ticks: 0,
            draws: 0,
            jobs: 0,
            frames: 0,
            last_frame: 0,
        });
        open.ticks += ticks;
        open.draws += draws;
        open.jobs += 1;
        if open.frames == 0 || frame > open.last_frame {
            open.frames += 1;
            open.last_frame = frame;
        }
    }

    /// Takes a turn that is over into the sums of its arm.
    fn close(&mut self, config: &Config, turn: Turn) {
        if turn.draws < LEAST_DRAWS_A_FRAME * turn.frames.max(1) {
            self.skipped += 1;
            return;
        }
        let new = !turn.number.is_multiple_of(2);
        let arm = if new {
            &mut self.new
        } else {
            &mut self.old[config.set_of(turn.number)]
        };
        arm.ticks += turn.ticks;
        arm.draws += turn.draws;
        arm.jobs += turn.jobs;
        arm.frames += turn.frames;
        let each = turn.ticks as f64 / turn.draws as f64;
        arm.turns.add(each);
        if !new {
            self.old_turn = Some((turn.number, each));
        } else if let Some((number, old)) = self.old_turn
            && number + 1 == turn.number
        {
            self.pairs[config.set_of(number)].add(old - each);
        }
    }

    /// The line of the sums of set `set`, with `rate` ticks a microsecond.
    fn text(&self, config: &Config, set: usize, rate: f64) -> String {
        let rate = if rate > 0.0 { rate } else { f64::INFINITY };
        let arm = |a: &Arm| {
            let each = if a.draws == 0 {
                0.0
            } else {
                a.ticks as f64 / a.draws as f64 / rate
            };
            format!(
                "{each:.3} us (sd {:.3} over {} turns, {} frames, {} draws and dispatches, {} jobs)",
                a.turns.sd() / rate,
                a.turns.n,
                a.frames,
                a.draws,
                a.jobs
            )
        };
        let (old, pairs) = (&self.old[set], &self.pairs[set]);
        let share = if old.turns.mean > 0.0 {
            pairs.mean / old.turns.mean * 100.0
        } else {
            0.0
        };
        format!(
            "cut A/B (SIMONE_CUT_AB: {}; turns of {} frames, the first {} left out), since the start: processor time \
             for each draw or dispatch: old paths {}; new paths {}; old less new, turn by turn: {:+.3} us ({share:+.1} \
             %), standard error {:.3} us, {} pairs; {} turns with too few draws left out",
            Config::names_of(config.set_bits(set)),
            config.frames,
            guard(config.frames),
            arm(old),
            arm(&self.new),
            pairs.mean / rate,
            pairs.error() / rate,
            pairs.n,
            self.skipped
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Config, Cut, Spread, TURN, Tally, guard, parse};

    #[test]
    fn values_of_the_switch() {
        for off in [None, Some(""), Some("0"), Some("Off")] {
            assert_eq!(parse(off), Ok(None), "{off:?}");
        }
        let all = Cut::ALL.iter().fold(0, |bits, c| bits | c.bit());
        assert_eq!(
            parse(Some("all")),
            Ok(Some(Config {
                cuts: all,
                frames: TURN,
                each: false
            }))
        );
        assert_eq!(
            parse(Some(" fed_borrow , Striped_Counts : 120 ")),
            Ok(Some(Config {
                cuts: Cut::FedBorrow.bit() | Cut::StripedCounts.bit(),
                frames: 120,
                each: false
            }))
        );
        assert_eq!(
            parse(Some("Each:120")),
            Ok(Some(Config {
                cuts: all,
                frames: 120,
                each: true
            }))
        );
        for bad in [
            "1",
            "none",
            "all:7",
            "all:",
            "all:x",
            "fed_borrow,,",
            "all:30:2",
            "each,fed_borrow",
        ] {
            assert_eq!(parse(Some(bad)), Err(()), "{bad}");
        }
    }

    #[test]
    fn each_cut_has_its_own_bit_and_name() {
        let mut bits = 0;
        for cut in Cut::ALL {
            assert_eq!(bits & cut.bit(), 0, "{cut:?}");
            bits |= cut.bit();
            assert_eq!(
                parse(Some(cut.name())),
                Ok(Some(Config {
                    cuts: cut.bit(),
                    frames: TURN,
                    each: false
                }))
            );
        }
    }

    #[test]
    fn turns_take_the_old_paths_and_the_new_paths_in_turn() {
        let config = Config {
            cuts: 5,
            frames: 60,
            each: false,
        };
        assert_eq!(guard(60), 7);
        assert_eq!(guard(8), 1);
        assert_eq!(guard(1_000), 8);
        assert_eq!(config.place(0), (0, false));
        assert_eq!(config.place(6), (0, false));
        assert_eq!(config.place(7), (0, true));
        assert_eq!(config.place(59), (0, true));
        assert_eq!(config.place(60), (1, false));
        assert_eq!(config.old_bits(0), 5);
        assert_eq!(config.old_bits(1), 0);
        assert_eq!(config.old_bits(2), 5);
    }

    #[test]
    fn the_spread_is_that_of_the_numbers() {
        let mut spread = Spread::new();
        assert_eq!((spread.sd(), spread.error()), (0.0, 0.0));
        for x in [2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0] {
            spread.add(x);
        }
        assert!((spread.mean - 5.0).abs() < 1e-12);
        assert!((spread.sd() - (32.0f64 / 7.0).sqrt()).abs() < 1e-12);
        assert!((spread.error() - spread.sd() / 8.0f64.sqrt()).abs() < 1e-12);
    }

    /// Turns of 2 frames of 2,000 draws: an old turn takes 10 ticks a draw,
    /// the new turn after it 9.
    #[test]
    fn a_pair_of_turns_gives_the_difference() {
        let config = Config {
            cuts: Cut::FedBorrow.bit(),
            frames: 60,
            each: false,
        };
        let mut tally = Tally::new();
        let mut frame = 0;
        for turn in 0..7u64 {
            let each = if turn % 2 == 0 { 10 } else { 9 };
            for _ in 0..2 {
                tally.add(&config, turn, frame, 1_000 * each, 1_000);
                tally.add(&config, turn, frame, 1_000 * each, 1_000);
                frame += 1;
            }
        }
        // (Turn 6 is still open.)
        let (old, new) = (tally.old[0], tally.new);
        assert_eq!((old.turns.n, new.turns.n), (3, 3));
        assert_eq!((old.frames, new.frames), (6, 6));
        assert_eq!((old.draws, old.ticks), (12_000, 120_000));
        assert_eq!((new.draws, new.ticks), (12_000, 108_000));
        assert_eq!(old.jobs, 12);
        assert_eq!(tally.pairs[0].n, 3);
        assert!((tally.pairs[0].mean - 1.0).abs() < 1e-12);
        assert_eq!(tally.skipped, 0);
        // A late job of a closed turn counts for nothing.
        tally.add(&config, 3, frame, 999_999, 1);
        assert_eq!(tally.new.ticks, 108_000);
        let text = tally.text(&config, 0, 1_000.0);
        assert!(
            text.contains("SIMONE_CUT_AB: fed_borrow; turns of 60 frames, the first 7 left out"),
            "{text}"
        );
        assert!(text.contains("old paths 0.010 us"), "{text}");
        assert!(text.contains("new paths 0.009 us"), "{text}");
        assert!(
            text.contains("+0.001 us (+10.0 %), standard error 0.000 us, 3 pairs"),
            "{text}"
        );
    }

    #[test]
    fn a_turn_of_the_menu_is_left_out_and_makes_no_pair() {
        let config = Config {
            cuts: 1,
            frames: 60,
            each: false,
        };
        let mut tally = Tally::new();
        tally.add(&config, 0, 0, 100_000, 10_000);
        tally.add(&config, 1, 60, 500, 10);
        tally.add(&config, 2, 120, 100_000, 10_000);
        tally.add(&config, 3, 180, 90_000, 10_000);
        tally.add(&config, 4, 240, 1, 1);
        assert_eq!(tally.skipped, 1);
        assert_eq!((tally.old[0].turns.n, tally.new.turns.n), (2, 1));
        assert_eq!(tally.pairs[0].n, 1);
    }

    /// `each`: the old turns take the cuts one after the other, and each
    /// cut's differences go to its own sums.
    #[test]
    fn each_takes_the_cuts_one_after_the_other() {
        let config = parse(Some("each:8")).expect("a value").expect("on");
        assert_eq!(config.sets(), Cut::ALL.len());
        for (set, cut) in Cut::ALL.into_iter().enumerate() {
            let turn = 2 * set as u64;
            assert_eq!(config.old_bits(turn), cut.bit());
            assert_eq!(config.old_bits(turn + 1), 0);
            assert_eq!(config.old_bits(turn + 2 * Cut::ALL.len() as u64), cut.bit());
        }
        // The old turn of cut `set` takes `set` ticks a draw more than the
        // new turn after it.
        let mut tally = Tally::new();
        for turn in 0..13u64 {
            let more = if turn % 2 == 0 {
                config.set_of(turn) as u64
            } else {
                0
            };
            tally.add(&config, turn, turn * 8, 10_000 * (10 + more), 10_000);
        }
        for set in 0..config.sets() {
            assert_eq!(tally.pairs[set].n, 2, "{set}");
            assert!((tally.pairs[set].mean - set as f64).abs() < 1e-12, "{set}");
            let name = Cut::ALL[set].name();
            let text = tally.text(&config, set, 1_000.0);
            assert!(
                text.contains(&format!("SIMONE_CUT_AB: {name}; turns of 8 frames")),
                "{text}"
            );
        }
    }
}
