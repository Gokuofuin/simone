//! How many graphics pipelines the world still draws with, counted in every run, and, with
//! `SIMONE_PIPELINE_RELEASE` (off unless set), the host's objects of the ones no draw asked for
//! in a long time let go and made again from their blobs at the next ask. Two rules say which
//! and when ([`Rule`]): by the count of drawn pipelines, or by their age alone.
//!
//! **The space that runs out.** The driver has a fixed space for shader code (1,024 MiB with
//! the profile of `simone.exe`, 512 MiB by default). It takes space at the first draw or
//! dispatch with a pipeline and gives the space of a released one to the next new one. When
//! the space is full the device is removed (`0x887A0005`, with no Windows event): a probe
//! outside the build died so at 3,072 drawn pipelines of its own at 512 MiB. A session of
//! 5 h 14 min ended with that code with 3,831 graphics pipelines drawn and none released (at
//! most some 1,420 compute pipelines beside them). That the space was the cause there is
//! likely, not proved. The count rule keeps the drawn ones below that figure.
//!
//! The title's host pipelines are kept to the end of the run (`super::make`): 4,600 to 6,000
//! graphics pipelines in a session of five hours. The card's memory that no pool names grew
//! from 1,162 MB to 1,858 MB in such a session, and the streamed textures paid for it. A probe
//! outside the build (4,000 pipelines of its own on the same card and driver) showed where that
//! memory comes from and what a release can do about it: the driver takes card memory at the
//! first draw with a pipeline, not at its creation; it gives none of it back when the pipeline
//! is released (not at once, not 30 s later, not for a random half); but pipelines drawn with
//! after a release go into the space of the released ones and take nothing more. So a release
//! cannot lower what the card holds. It can stop the growth: the driver's space then follows
//! the pipelines the world draws with, not every pipeline the session ever drew with. For that
//! it has to come before the space has grown too far; a release that waits for the card to be
//! full comes too late. The age rule comes very early and pays for it: at 30 minutes, a
//! session of 3 h 35 min let go 2,350 and made 1,490 again, 25 s of the title's thread in all.
//! The count rule starts only when the drawn ones pass a limit.
//!
//! **The count** (always on, [`minute_text`]). Each host pipeline has the second of the world
//! a draw last asked for it in ([`Slot::used`], [`Slot::asked`]). Once a minute a thread of
//! its own ([`minute_work`]) goes over the graphics pipelines draws asked for
//! (`super::make::asked_since`) and says how many were asked for in the last 10, 30 and 60
//! minutes of the world ([`WINDOWS_MIN`]) beside the ones alive. The world's clock
//! ([`world_now`]) stands while the title is paused or has no world. With the switch off this
//! costs a draw nothing, and a list's change of pipeline one load and, in the first change of
//! a second, one store, both relaxed.
//!
//! **What stays.** The [`super::host::HostPipeline`] of a pipeline stays for the run: its
//! stages, its root signature, its name. Only the host's own object goes (`ID3D12PipelineState`,
//! in a [`Slot`]). So every borrow of a `HostPipeline` is as good as before, and nothing keys on
//! the address of the host's object any more: lists and the draw state know a pipeline by its
//! slot's number ([`Slot::id`]), which no other pipeline of the run gets.
//!
//! **Why letting go is safe.** The slot owns one reference. A list that changes to the pipeline
//! takes the slot's read lock, sets the pipeline and takes a reference of its own
//! ([`Slot::with`], `crate::host::HostList::keep`), which it holds until it is cleared after
//! its submission ran. [`Slot::let_go`] takes the write lock, so it never runs between a
//! list's look and that list's reference. The object ends with its last reference: the slot's
//! or the last list's, whichever goes later.
//!
//! **What may go at all**: a graphics pipeline with a host object that a draw asked for in
//! this run. Never a compute pipeline, and never one whose draw would be lost for good
//! (`super::make::in_use`, `super::make::let_go`). One that no draw asked for in this run
//! (kept from the list of earlier runs' draws) stays and is not counted: by the probe it
//! holds no driver space yet, and letting it go would only move its making to the title's
//! thread.
//!
//! **The count rule** ([`choose`], `count` or `count:<n>`). Nothing goes while at most
//! [`Limits::limit`] graphics pipelines that a draw asked for have a host object
//! ([`InUse::drawn`]). Above it, the ones with no ask for the longest go, until
//! [`Limits::to`] are left. One that a draw asked for in the last [`PROTECT_S`] seconds of the
//! world stays, unless the count is over [`Limits::hard`] even so: then the longest unused of
//! those go too, down to [`Limits::hard_to`], never one asked for in the last [`FLOOR_S`]
//! seconds.
//!
//! **The age rule** ([`stale`], `1`, `on` or a number of minutes): a pipeline goes that no
//! draw asked for in the last N minutes of the world (the switch's number,
//! [`IDLE_MINUTES`]), and that did not come back in the last [`BACK_HOLD_S`] seconds of it.
//!
//! **When.** After each minute's count the same thread lets go of what the rule chose, [`STEP`]
//! at a time with [`STEP_EVERY`] between ([`round`]), whatever the card's use is. Two
//! presented frames after the last one it says the card's use before and after
//! ([`round_text`]).
//!
//! **Coming back.** The next ask for a pipeline whose object is gone makes it again from its
//! blob on the thread that asks (`super::make::ready`) before it returns: 1.6 to 2 ms at a
//! world's entry, 17 ms on average and once 1.3 s in the session above. Nothing bounds how
//! many a frame makes, which is why as few as possible go. The ask and the release cannot
//! both miss each other: the ask stores its second and then reads the state, the release
//! stores the state and then reads the second ([`Slot::asked`], [`Slot::let_go`]). A draw
//! whose pipeline went between its ask and its bind all the same ([`FLOOR_S`] or the idle
//! time would have to pass between the two) is left out for that frame ([`missed`]). The
//! count and the time of the ones that came back are in the minute line, split into the blob's
//! read and the driver's creation, and each slow one has a line of its own ([`came_back`]).

use std::sync::atomic::Ordering::{Relaxed, SeqCst};
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize};
use std::sync::{Arc, OnceLock, PoisonError, RwLock, mpsc};
use std::time::{Duration, Instant};

use super::blobs::Took;
use super::make::Pending;

/// The drawn graphics pipelines with a host object the count rule starts above, with the
/// switch at `count`.
///
/// The session that ended with the device removed had 3,831 drawn and none released; one with
/// the age rule ran 3 h 35 min with 2,800 to 3,000 drawn ones alive and no fault; the ones a
/// draw asked for in the last 10 minutes of the world were at most some 2,330. So 3,000 is
/// above what the world draws with at one time (the release costs little), and some 830 below
/// the figure of the fault.
pub(crate) const COUNT_LIMIT: u32 = 3000;
/// The bounds of a limit given to the switch (`count:<n>`).
const COUNT_LIMIT_BOUNDS: (u32, u32) = (1000, 20_000);
/// A round goes this far below the limit, so that it does not run for each new pipeline.
const COUNT_MARGIN: u32 = 100;
/// The hard limit is this far above the limit: at 3,400 it is still some 430 below the figure
/// of the fault.
const COUNT_HARD_ABOVE: u32 = 400;
/// Seconds of the world after an ask in which the count rule keeps a pipeline, unless the
/// count is over the hard limit.
pub(crate) const PROTECT_S: u32 = 10 * 60;
/// Seconds of the world after an ask in which the count rule keeps a pipeline whatever the
/// count is: a draw that just asked for it has to find it at its bind.
pub(crate) const FLOOR_S: u32 = 60;
/// A pipeline made again slower than this has a line of its own, for the first
/// [`SLOW_BACK_SAID`].
const SLOW_BACK: Duration = Duration::from_millis(40);
const SLOW_BACK_SAID: u64 = 256;

/// The minutes of the world a pipeline goes unasked for before it may go, with the switch at
/// `1` or `on`.
///
/// Not measured in a game yet: the minute line's counts of a long session say whether it is
/// right. Shorter, more of what the world comes back to is made again on the title's thread,
/// and nothing bounds how many of them one frame makes: a scene cut after a long drive asks
/// for hundreds at once (`super::make::keep_drawn`: 1,450 at a world's entry and at scene
/// cuts before the drawn list kept them). Longer, less is let go before the driver's space
/// has grown. An hour is the careful end: the growth it is to stop takes five to seven.
pub(crate) const IDLE_MINUTES: u32 = 60;
/// The bounds of a number of minutes given to the switch.
const IDLE_MINUTES_BOUNDS: (u32, u32) = (5, 240);
/// Seconds of the world a pipeline that came back stays, whatever asks for it: the world
/// came back to it once, after longer than the idle time.
pub(crate) const BACK_HOLD_S: u32 = 2 * 60 * 60;
/// The minutes of the world the minute line counts the asked-for pipelines over.
pub(crate) const WINDOWS_MIN: [u32; 3] = [10, 30, 60];
/// Pipelines let go in a step, and the wait between two steps.
const STEP: usize = 8;
const STEP_EVERY: Duration = Duration::from_millis(25);
/// How long a round's line waits for the two frames after the last release.
const FRAMES_WAIT: Duration = Duration::from_secs(2);

/// Which pipelines the switch lets go, and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rule {
    /// The ones no draw asked for in `idle_s` seconds of the world ([`stale`]).
    Age { idle_s: u32 },
    /// The longest unused ones, only above a count.
    Count(Limits),
}

/// The counts of the count rule, all of drawn graphics pipelines with a host object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Limits {
    /// Above this a round lets go, down to `to`.
    pub(crate) limit: u32,
    pub(crate) to: u32,
    /// Above this, after what may go by [`PROTECT_S`], the protected ones go too, down to
    /// `hard_to`.
    pub(crate) hard: u32,
    pub(crate) hard_to: u32,
}

impl Limits {
    pub(crate) fn of(limit: u32) -> Self {
        let hard = limit + COUNT_HARD_ABOVE;
        Limits {
            limit,
            to: limit - COUNT_MARGIN,
            hard,
            hard_to: hard - COUNT_MARGIN,
        }
    }
}

/// What `SIMONE_PIPELINE_RELEASE` asks for, or `None` (off): not set, `0`, `off`, or anything
/// that is not `count`, `count:<n>`, `1`, `on` or a number of minutes.
pub(crate) fn setting_of(value: Option<&str>) -> Option<Rule> {
    let value = value?.trim().to_ascii_lowercase();
    if value == "count" {
        return Some(Rule::Count(Limits::of(COUNT_LIMIT)));
    }
    if let Some(limit) = value.strip_prefix("count:") {
        let limit = limit.trim().parse::<u32>().ok().filter(|&n| n != 0)?;
        let limit = limit.clamp(COUNT_LIMIT_BOUNDS.0, COUNT_LIMIT_BOUNDS.1);
        return Some(Rule::Count(Limits::of(limit)));
    }
    let minutes = if value == "on" || value == "1" {
        IDLE_MINUTES
    } else {
        let minutes = value.parse::<u32>().ok().filter(|&m| m != 0)?;
        minutes.clamp(IDLE_MINUTES_BOUNDS.0, IDLE_MINUTES_BOUNDS.1)
    };
    Some(Rule::Age {
        idle_s: minutes * 60,
    })
}

/// The switch, read once ([`setting_of`]).
fn setting() -> Option<Rule> {
    static SETTING: OnceLock<Option<Rule>> = OnceLock::new();
    *SETTING.get_or_init(|| {
        let setting = setting_of(std::env::var("SIMONE_PIPELINE_RELEASE").ok().as_deref());
        match setting {
            Some(Rule::Age { idle_s }) => tracing::info!(
                "pipelines: the host objects of graphics pipelines that no draw asked for in \
                 {} min of the world are let go, and made again from their blobs at the next \
                 ask (SIMONE_PIPELINE_RELEASE)",
                idle_s / 60
            ),
            Some(Rule::Count(limits)) => tracing::info!(
                "pipelines: when more than {} graphics pipelines that draws asked for have a \
                 host object, the longest unused are let go down to {}, none asked for in the \
                 last {} min of the world unless more than {} stay, and each is made again from \
                 its blob at its next ask (SIMONE_PIPELINE_RELEASE)",
                limits.limit,
                limits.to,
                PROTECT_S / 60,
                limits.hard,
            ),
            None => {}
        }
        setting
    })
}

/// Whether pipelines are let go at all. One load once the switch is read.
pub(crate) fn on() -> bool {
    setting().is_some()
}

/// The seconds the world has run for ([`second`]): the clock of the asks.
static WORLD_NOW: AtomicU32 = AtomicU32::new(0);
/// The seconds [`second`] was called for: the clock of the tries to make an object again.
static SECONDS: AtomicU32 = AtomicU32::new(0);

pub(crate) fn world_now() -> u32 {
    WORLD_NOW.load(Relaxed)
}

pub(crate) fn seconds() -> u32 {
    SECONDS.load(Relaxed)
}

/// Where a slot stands.
pub(crate) const HERE: u8 = 0;
/// Let go: the next ask makes it again.
const GONE: u8 = 1;

/// How [`Slot::come_back`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Back {
    /// Another thread had made it again meanwhile, or it never went.
    WasThere,
    Made,
    /// The host did not make it again: no object, and no other try in this second.
    Failed,
    /// A try failed earlier in this second: not tried.
    NotTried,
}

/// What [`Slot::look`] sees, with no lock: whether the object is there, the world second of
/// the last ask (`None`: no draw asked in this run) and the one it came back in (`None`: it
/// never went).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Seen {
    pub(crate) here: bool,
    pub(crate) asked: Option<u32>,
    pub(crate) back: Option<u32>,
}

/// The host's own object of a pipeline, which can go and come back while everything else of
/// the pipeline stays (module comment).
pub(crate) struct Slot<T> {
    /// The object of a slot that never lets it go (the switch is off, or a compute pipeline),
    /// read with no lock: a list's change of pipeline costs what it cost before there were
    /// slots.
    fixed: Option<T>,
    /// The object of a slot that can let it go; `None` while it is let go.
    now: RwLock<Option<T>>,
    /// [`HERE`] or [`GONE`].
    state: AtomicU8,
    /// The world second of the last ask, plus 1; 0: never asked. Written by the lists'
    /// changes of pipeline in a slot that never lets go ([`Slot::used`], relaxed), by the
    /// asks in one that can ([`Slot::asked`], in the order of the release).
    asked: AtomicU32,
    /// The world second it came back in, plus 1; 0: it never went.
    back: AtomicU32,
    /// The second ([`seconds`]) a try to make it again failed in, plus 1; 0: none did.
    tried: AtomicU32,
    id: usize,
}

impl<T> Slot<T> {
    /// A slot whose object can go if the switch says so.
    pub(crate) fn new(object: T) -> Self {
        Self::of(object, on())
    }

    /// A slot whose object stays for the run.
    pub(crate) fn fixed(object: T) -> Self {
        Self::of(object, false)
    }

    fn of(object: T, may_go: bool) -> Self {
        /// Numbers given so far.
        static GIVEN: AtomicUsize = AtomicUsize::new(0);
        let (fixed, now) = if may_go {
            (None, Some(object))
        } else {
            (Some(object), None)
        };
        Slot {
            fixed,
            now: RwLock::new(now),
            state: AtomicU8::new(HERE),
            asked: AtomicU32::new(0),
            back: AtomicU32::new(0),
            tried: AtomicU32::new(0),
            // As an address was: never 0, the low four bits clear (`crate::cardzones::mark`
            // sets bit 1 in its other keys).
            id: (GIVEN.fetch_add(1, Relaxed) + 1) << 4,
        }
    }

    /// The number lists and the draw state know the pipeline by: its own for the run, the
    /// same before and after the object went and came back.
    pub(crate) fn id(&self) -> usize {
        self.id
    }

    /// Whether the object can be let go: an ask has to go through [`Slot::asked`] then.
    pub(crate) fn may_go(&self) -> bool {
        self.fixed.is_none()
    }

    /// Runs `f` with the object, which cannot go meanwhile; false if it is let go.
    pub(crate) fn with(&self, f: impl FnOnce(&T)) -> bool {
        if let Some(object) = &self.fixed {
            f(object);
            return true;
        }
        let now = self.now.read().unwrap_or_else(PoisonError::into_inner);
        match now.as_ref() {
            Some(object) => {
                f(object);
                true
            }
            None => false,
        }
    }

    /// The object itself, of a slot nothing else has.
    pub(crate) fn into_object(self) -> Option<T> {
        self.fixed.or(self
            .now
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner))
    }

    /// A list changed to the pipeline, in a slot that never lets go: the world's second is
    /// noted for the minute's count. One load and, in the first change of a second, one
    /// store. (A slot that can let go has its second from [`Slot::asked`], which every draw
    /// went through before it came here; a relaxed store here would be outside the order the
    /// release goes by.)
    pub(crate) fn used(&self) {
        if self.fixed.is_some() {
            let now = WORLD_NOW.load(Relaxed) + 1;
            if self.asked.load(Relaxed) < now {
                self.asked.store(now, Relaxed);
            }
        }
    }

    /// An ask in world second `now`, in a slot that can let go: noted, and where the slot
    /// stands.
    ///
    /// The second is stored (or seen stored) before the state is read, and [`Slot::let_go`]
    /// stores the state before it reads the second, all in one order (`SeqCst`): of an ask
    /// and a release at the same moment, the ask sees the release ([`GONE`]) or the release
    /// sees the ask. The second kept is the latest of all asks (a thread that read the
    /// world's clock and was held up does not set it back), so a release that finds it
    /// stale is later than every ask by the idle time. A draw pays two loads; the first ask
    /// of a second pays the store.
    pub(crate) fn asked(&self, now: u32) -> u8 {
        if self.asked.load(SeqCst) <= now {
            self.asked.fetch_max(now + 1, SeqCst);
        }
        self.state.load(SeqCst)
    }

    /// The slot as the minute's count and a round's choice see it, with no lock.
    pub(crate) fn look(&self) -> Seen {
        Seen {
            here: self.state.load(Relaxed) == HERE,
            asked: self.asked.load(Relaxed).checked_sub(1),
            back: self.back.load(Relaxed).checked_sub(1),
        }
    }

    /// Takes the object out if `stale` says so of the last ask's and the coming back's world
    /// seconds: the caller drops it, outside the lock. No list is between its look at the
    /// slot and its own reference meanwhile ([`Slot::with`] holds the read lock). A slot that
    /// never lets go has nothing here to take.
    pub(crate) fn let_go(&self, stale: impl FnOnce(Option<u32>, Option<u32>) -> bool) -> Option<T> {
        let mut now = self.now.write().unwrap_or_else(PoisonError::into_inner);
        now.as_ref()?;
        self.state.store(GONE, SeqCst);
        let asked = self.asked.load(SeqCst).checked_sub(1);
        if !stale(asked, self.back.load(Relaxed).checked_sub(1)) {
            self.state.store(HERE, SeqCst);
            return None;
        }
        now.take()
    }

    /// Puts back the object `make` gives, in world second `now_s`, unless one is there. When
    /// `make` gives none, it is not asked again in second `try_s` ([`seconds`]): each try
    /// holds a draw for a compile.
    pub(crate) fn come_back(
        &self,
        now_s: u32,
        try_s: u32,
        make: impl FnOnce() -> Option<T>,
    ) -> Back {
        let mut now = self.now.write().unwrap_or_else(PoisonError::into_inner);
        if now.is_some() || self.fixed.is_some() {
            return Back::WasThere;
        }
        if self.tried.load(Relaxed) == try_s + 1 {
            return Back::NotTried;
        }
        match make() {
            Some(object) => {
                *now = Some(object);
                self.back.store(now_s + 1, Relaxed);
                self.state.store(HERE, SeqCst);
                Back::Made
            }
            None => {
                self.tried.store(try_s + 1, Relaxed);
                Back::Failed
            }
        }
    }
}

/// Whether a pipeline last asked for in world second `asked` (`None`: by no draw of this run,
/// and it stays) and that came back in world second `back` (`None`: it never went) may go in
/// world second `now`, with an idle time of `idle_s`.
pub(crate) fn stale(now: u32, asked: Option<u32>, back: Option<u32>, idle_s: u32) -> bool {
    asked.is_some_and(|asked| now.saturating_sub(asked) >= idle_s)
        && back.is_none_or(|back| now.saturating_sub(back) >= BACK_HOLD_S)
}

/// A pipeline that may be let go at all, as the minute's count saw it: the world second of
/// the last ask, the one it came back in, and the pipeline.
#[derive(Debug)]
pub(crate) struct Candidate<T> {
    pub(crate) asked: u32,
    pub(crate) back: Option<u32>,
    pub(crate) of: T,
}

/// What `rule` lets go of `could` in world second `now`, when `drawn` graphics pipelines that
/// draws asked for have a host object ([`InUse::drawn`]; the ones in `could` and the ones that
/// never go). The count rule gives them the longest unused first. Beside them, how many of
/// them a draw asked for in the last [`PROTECT_S`] seconds (only over the hard limit).
pub(crate) fn choose<T>(
    now: u32,
    drawn: u32,
    mut could: Vec<Candidate<T>>,
    rule: Rule,
) -> (Vec<Candidate<T>>, u32) {
    let limits = match rule {
        Rule::Age { idle_s } => {
            could.retain(|c| stale(now, Some(c.asked), c.back, idle_s));
            return (could, 0);
        }
        Rule::Count(limits) => limits,
    };
    if drawn <= limits.limit {
        return (Vec::new(), 0);
    }
    // (A stable sort: of two asked for in the same second, the one asked for first in the
    // run goes first.)
    could.sort_by_key(|c| c.asked);
    // Of the sorted ones, how many have had no ask for `age` seconds: the first that many.
    let unasked = |could: &[Candidate<T>], age: u32| {
        could.partition_point(|c| now.saturating_sub(c.asked) >= age)
    };
    let rested = unasked(&could, PROTECT_S);
    let mut take = rested.min((drawn - limits.to) as usize);
    if drawn - take as u32 > limits.hard {
        take = unasked(&could, FLOOR_S).min((drawn - limits.hard_to) as usize);
    }
    could.truncate(take);
    (could, take.saturating_sub(rested) as u32)
}

/// Whether a pipeline `rule` chose, last asked for then in world second `chosen`, may still go
/// in world second `now`, by what its slot says with its lock held.
pub(crate) fn still(
    rule: Rule,
    now: u32,
    chosen: u32,
    asked: Option<u32>,
    back: Option<u32>,
) -> bool {
    match rule {
        Rule::Age { idle_s } => stale(now, asked, back, idle_s),
        // A draw asked for it since the choice: it is not the longest unused any more.
        Rule::Count(_) => asked.is_some_and(|asked| asked <= chosen),
    }
}

/// The minute's count of the graphics pipelines draws asked for in this run
/// (`super::make::in_use`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InUse {
    /// The ones that have a host pipeline, and of them the ones whose host object is let go.
    pub(crate) made: u32,
    pub(crate) gone: u32,
    /// The ones a draw asked for in the last [`WINDOWS_MIN`] minutes of the world, each
    /// window with the shorter ones in it.
    pub(crate) asked: [u32; 3],
    /// The ones a draw asked for in this run at all.
    pub(crate) ever: u32,
}

impl InUse {
    /// The ones a draw asked for that have a host object: the ones that hold driver space,
    /// and what the count rule goes by. (Only one that a draw asked for is ever let go.)
    pub(crate) fn drawn(&self) -> u32 {
        self.ever.saturating_sub(self.gone)
    }

    /// Counts one pipeline, seen in world second `now`.
    pub(crate) fn note(&mut self, now: u32, seen: &Seen) {
        self.made += 1;
        self.gone += u32::from(!seen.here);
        let Some(asked) = seen.asked else { return };
        self.ever += 1;
        let ago = now.saturating_sub(asked);
        for (count, minutes) in self.asked.iter_mut().zip(WINDOWS_MIN) {
            *count += u32::from(ago < minutes * 60);
        }
    }
}

static MINUTE_GATE: crate::minute::Gate = crate::minute::Gate::new();

/// For the minute line: [let go, came back, the microseconds of coming back, tries to make
/// one again that failed, draws left out ([`missed`]), and of the ones that came back the
/// microseconds of reading their blobs and in the driver's creation, the ones with no usable
/// blob, and the ones slower than [`SLOW_BACK`]], since the start; the longest coming back of
/// the minute in microseconds; and the counts at the last line.
static COUNTS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
static BACK_LONGEST_US: AtomicU64 = AtomicU64::new(0);
static COUNTS_BEFORE: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const LET_GO: usize = 0;
const CAME_BACK: usize = 1;
const BACK_US: usize = 2;
const FAILED: usize = 3;
const MISSED: usize = 4;
const READ_US: usize = 5;
const DRIVER_US: usize = 6;
const NO_BLOB: usize = 7;
const SLOW: usize = 8;

/// Once a second, in every build (`crate::hostmem::second`, on the thread that presents):
/// the clocks, and once a minute a word to the thread that counts and lets go.
pub(crate) fn second() {
    SECONDS.fetch_add(1, Relaxed);
    if !crate::pager::paused_now() && crate::pager::world_runs() {
        WORLD_NOW.fetch_add(1, Relaxed);
    }
    if MINUTE_GATE.due(crate::host::now_ms()).is_some() {
        minute_due();
    }
}

/// Tells the minute's thread that a minute is over; the first call starts it. The thread
/// that presents counts nothing and lets nothing go itself.
fn minute_due() {
    static WORKER: OnceLock<Option<mpsc::Sender<()>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (due, minutes) = mpsc::channel();
        let spawned = std::thread::Builder::new().name("simone-pipeline-use".into()).spawn(move || {
            // The graphics pipelines draws asked for, as far as this thread knows them.
            let mut known = Vec::new();
            while minutes.recv().is_ok() {
                minute_work(&mut known);
            }
        });
        match spawned {
            Ok(_) => Some(due),
            Err(e) => {
                tracing::warn!(error = %e, "card memory, pipelines in use: no thread for the minute's count");
                None
            }
        }
    });
    if let Some(worker) = worker {
        let _ = worker.send(());
    }
}

/// A minute's work, on its own thread: the count and its line, then a round if the switch
/// is on and its rule chooses something. `known` is brought up to the pipelines asked for
/// since the last minute (a short look under their list's lock); the count itself takes no
/// lock.
fn minute_work(known: &mut Vec<Arc<Pending>>) {
    known.extend(super::make::asked_since(known.len()));
    let now = world_now();
    let rule = setting();
    let (in_use, could) = super::make::in_use(known, now, rule.is_some());
    let [kept, ..] = super::make::kept();
    let compute = super::make::compute_asked();
    tracing::info!("{}", minute_text(&minute(in_use, kept, compute, now, rule)));
    if let Some(rule) = rule {
        let (chosen, early) = choose(now, in_use.drawn(), could, rule);
        if !chosen.is_empty() {
            round(&chosen, early, in_use, now, rule);
        }
    }
}

/// A round: lets go of the host objects of the pipelines the rule chose in world second `now`
/// ([`choose`]; [`still`] is asked again of each one with its slot's lock held), [`STEP`] at a
/// time; then, two presented frames later, the line.
fn round(chosen: &[Candidate<Arc<Pending>>], early: u32, in_use: InUse, now: u32, rule: Rule) {
    let started = Instant::now();
    let before = crate::drivermem::card();
    let (mut gone, mut steps) = (0u32, 0u32);
    for step in chosen.chunks(STEP) {
        gone += step
            .iter()
            .filter(|c| {
                super::make::let_go(&c.of, |asked, back| still(rule, now, c.asked, asked, back))
            })
            .count() as u32;
        steps += 1;
        std::thread::sleep(STEP_EVERY);
    }
    if gone == 0 {
        tracing::debug!(
            "card memory, pipeline release: nothing let go ({} could go when the round started, \
             and draws asked for them since)",
            chosen.len()
        );
        return;
    }
    COUNTS[LET_GO].fetch_add(u64::from(gone), Relaxed);
    let took = started.elapsed();
    let from = crate::queue::presented();
    let waited = Instant::now();
    while crate::queue::presented() < from + 2 && waited.elapsed() < FRAMES_WAIT {
        std::thread::sleep(Duration::from_millis(5));
    }
    let done = Round {
        rule,
        gone,
        could: chosen.len() as u32,
        here: match rule {
            Rule::Age { .. } => in_use.made - in_use.gone,
            Rule::Count(_) => in_use.drawn(),
        },
        early,
        steps,
        ms: took.as_millis() as u64,
        frames: crate::queue::presented() - from,
        before,
        after: crate::drivermem::card(),
    };
    tracing::info!("{}", round_text(&done));
}

/// A round that let something go, for its line.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Round {
    pub(crate) rule: Rule,
    /// Let go; the ones the rule chose; the graphics pipelines draws asked for that had a
    /// host object then; of the chosen, the ones asked for in the last [`PROTECT_S`]
    /// seconds (count rule, over the hard limit).
    pub(crate) gone: u32,
    pub(crate) could: u32,
    pub(crate) here: u32,
    pub(crate) early: u32,
    pub(crate) steps: u32,
    pub(crate) ms: u64,
    /// The frames presented between the last release and the second look at the card.
    pub(crate) frames: u64,
    /// The card's use and what of it no pool names (`crate::drivermem::card`), before the
    /// first release and after those frames.
    pub(crate) before: Option<[u64; 2]>,
    pub(crate) after: Option<[u64; 2]>,
}

/// The round's line.
pub(crate) fn round_text(r: &Round) -> String {
    use crate::minute::mb;
    let card = match (r.before, r.after) {
        (Some(before), Some(after)) => {
            let change = |i: usize| (after[i] as i64 - before[i] as i64) / (1 << 20);
            format!(
                "the card's use {} MB before and {} MB {} frames after the last release ({:+} \
                 MB); named by no pool {} MB before and {} MB after ({:+} MB)",
                mb(before[0]),
                mb(after[0]),
                r.frames,
                change(0),
                mb(before[1]),
                mb(after[1]),
                change(1),
            )
        }
        _ => "the system reports no figures of the card's use".to_owned(),
    };
    let which = match r.rule {
        Rule::Age { idle_s } => format!(
            "{} of the {} that draws asked for and that had a host object had no ask in the \
             last {} min of the world",
            r.could,
            r.here,
            idle_s / 60,
        ),
        Rule::Count(limits) => format!(
            "{} that draws asked for had a host object, over the limit of {}; the {} with no \
             ask for the longest were chosen, {} of them with an ask in the last {} min of the \
             world (only over the hard limit of {})",
            r.here,
            limits.limit,
            r.could,
            r.early,
            PROTECT_S / 60,
            limits.hard,
        ),
    };
    format!(
        "card memory, pipeline release: the host objects of {} graphics pipelines let go in {} \
         steps over {} ms; {which}; {card}",
        r.gone, r.steps, r.ms,
    )
}

/// A pipeline's host object was asked for while it was gone, and [`Slot::come_back`] ended
/// with `back` after `took` (`super::make::ready`), of which the creation took `split`:
/// counted for the minute line, and a slow one said in a line of its own.
pub(crate) fn came_back(back: Back, took: Duration, split: Took, key: &str) {
    match back {
        Back::WasThere | Back::NotTried => {}
        Back::Made => {
            let us = took.as_micros() as u64;
            let nth = COUNTS[CAME_BACK].fetch_add(1, Relaxed) + 1;
            COUNTS[BACK_US].fetch_add(us, Relaxed);
            BACK_LONGEST_US.fetch_max(us, Relaxed);
            COUNTS[READ_US].fetch_add(split.read_us, Relaxed);
            COUNTS[DRIVER_US].fetch_add(split.driver_us, Relaxed);
            COUNTS[NO_BLOB].fetch_add(u64::from(split.no_blob), Relaxed);
            if took >= SLOW_BACK && COUNTS[SLOW].fetch_add(1, Relaxed) < SLOW_BACK_SAID {
                tracing::info!(
                    pipeline = key,
                    "pipeline release: a pipeline was made again in {:.1} ms: {:.1} ms to read \
                     its blob, {:.1} ms in the driver's creation, {}",
                    us as f64 / 1000.0,
                    split.read_us as f64 / 1000.0,
                    split.driver_us as f64 / 1000.0,
                    if split.no_blob {
                        "with no usable blob (the driver compiled it)"
                    } else {
                        "from its blob"
                    },
                );
            }
            tracing::debug!(
                nth,
                us,
                pipeline = key,
                "pipeline release: a draw asked for a pipeline whose host object was let go, made again from its blob"
            );
        }
        Back::Failed => {
            if COUNTS[FAILED].fetch_add(1, Relaxed) < 16 {
                tracing::warn!(
                    pipeline = key,
                    "pipeline release: the host did not make a pipeline again whose host object was let go; draws \
                     with it are left out, and the next second tries again (the first 16 are said)"
                );
            }
        }
    }
}

/// A draw found its pipeline's host object gone between its ask and its bind, and is left
/// out (`crate::draw` `bind`).
pub(crate) fn missed() {
    COUNTS[MISSED].fetch_add(1, Relaxed);
}

/// The counts of the minute line.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Minute {
    /// The graphics pipelines draws asked for in this run ([`InUse`]).
    pub(crate) in_use: InUse,
    /// The title's graphics host pipelines kept for the run (`super::make::kept`): the ones
    /// draws asked for and the ones kept from the list of earlier runs' draws.
    pub(crate) kept: u64,
    /// The compute pipelines dispatches asked for in this run (`super::make::compute_asked`):
    /// they take the same driver space and never go.
    pub(crate) compute: u64,
    /// Seconds the world has run for.
    pub(crate) world_s: u32,
    /// The switch; `None`: off.
    pub(crate) rule: Option<Rule>,
    /// Host objects let go, in the minute and in the run.
    pub(crate) let_go: [u64; 2],
    /// The ones that came back at an ask, in the minute and in the run; the milliseconds of
    /// the minute's, and the longest of them in microseconds.
    pub(crate) back: [u64; 2],
    pub(crate) back_ms: u64,
    pub(crate) back_longest_us: u64,
    /// Of the minute's coming back: the milliseconds of reading the blobs and in the driver's
    /// creation, and the ones with no usable blob.
    pub(crate) read_ms: u64,
    pub(crate) driver_ms: u64,
    pub(crate) no_blob: u64,
    /// The tries to make one again that failed, and the draws left out, in the run.
    pub(crate) failed: u64,
    pub(crate) missed: u64,
}

/// The counts now; the minute's are since the last call.
fn minute(in_use: InUse, kept: u64, compute: u64, world_s: u32, rule: Option<Rule>) -> Minute {
    let now: [u64; 9] = std::array::from_fn(|i| COUNTS[i].load(Relaxed));
    let before: [u64; 9] = std::array::from_fn(|i| COUNTS_BEFORE[i].swap(now[i], Relaxed));
    let since = |i: usize| now[i].saturating_sub(before[i]);
    Minute {
        in_use,
        kept,
        compute,
        world_s,
        rule,
        let_go: [since(LET_GO), now[LET_GO]],
        back: [since(CAME_BACK), now[CAME_BACK]],
        back_ms: since(BACK_US) / 1000,
        back_longest_us: BACK_LONGEST_US.swap(0, Relaxed),
        read_ms: since(READ_US) / 1000,
        driver_ms: since(DRIVER_US) / 1000,
        no_blob: since(NO_BLOB),
        failed: now[FAILED],
        missed: now[MISSED],
    }
}

/// The minute line's text.
pub(crate) fn minute_text(m: &Minute) -> String {
    let [w10, w30, w60] = WINDOWS_MIN;
    let [a10, a30, a60] = m.in_use.asked;
    let when = m.rule.map(|rule| match rule {
        Rule::Age { idle_s } => format!(
            "let go after {} min of the world without an ask",
            idle_s / 60
        ),
        Rule::Count(l) => format!(
            "let go above {} drawn ones down to {}, the longest unused first (above {} also ones \
             asked for in the last {} min, down to {})",
            l.limit,
            l.to,
            l.hard,
            PROTECT_S / 60,
            l.hard_to,
        ),
    });
    let release = match when {
        None => "none is let go (SIMONE_PIPELINE_RELEASE is off)".to_owned(),
        Some(when) => format!(
            "{when}: {} in the minute ({} in the run); {} made again from their blobs at an ask \
             in the minute ({} in the run) in {} ms (the longest {:.1} ms; {} ms to read blobs, \
             {} ms in the driver, {} with no usable blob); {} without a host object now; {} tries \
             to make one again failed and {} draws left out in the run",
            m.let_go[0],
            m.let_go[1],
            m.back[0],
            m.back[1],
            m.back_ms,
            m.back_longest_us as f64 / 1000.0,
            m.read_ms,
            m.driver_ms,
            m.no_blob,
            m.in_use.gone,
            m.failed,
            m.missed,
        ),
    };
    format!(
        "card memory, pipelines in use, last minute: {} graphics pipelines have a host object; a \
         draw asked for {a10} in the last {w10} min of the world, {a30} in the last {w30} min, \
         {a60} in the last {w60} min and {} in the run; drawn with and with a host object: {} \
         graphics and {} compute; the world has run for {} min; {release}",
        m.kept.saturating_sub(u64::from(m.in_use.gone)),
        m.in_use.ever,
        m.in_use.drawn(),
        m.compute,
        m.world_s / 60,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn the_switch_is_off_unless_it_says_count_on_or_a_number_of_minutes() {
        let age = |minutes: u32| {
            Some(Rule::Age {
                idle_s: minutes * 60,
            })
        };
        for off in [
            None,
            Some(""),
            Some("0"),
            Some("off"),
            Some("no"),
            Some("-3"),
            Some("all"),
            Some("count:"),
            Some("count:0"),
            Some("count:many"),
            Some("counts"),
        ] {
            assert_eq!(setting_of(off), None, "{off:?}");
        }
        assert_eq!(setting_of(Some("1")), age(IDLE_MINUTES));
        assert_eq!(setting_of(Some(" ON ")), age(IDLE_MINUTES));
        assert_eq!(setting_of(Some("20")), age(20));
        assert_eq!(setting_of(Some("30")), age(30));
        assert_eq!(setting_of(Some("60")), age(60));
        // Out of the bounds: the nearest bound.
        assert_eq!(setting_of(Some("2")), age(5));
        assert_eq!(setting_of(Some("100000")), age(240));
        // The count rule.
        let count = |limit, to, hard, hard_to| {
            Some(Rule::Count(Limits {
                limit,
                to,
                hard,
                hard_to,
            }))
        };
        assert_eq!(setting_of(Some("count")), count(3000, 2900, 3400, 3300));
        assert_eq!(setting_of(Some(" COUNT ")), count(3000, 2900, 3400, 3300));
        assert_eq!(
            setting_of(Some("count:1500")),
            count(1500, 1400, 1900, 1800)
        );
        assert_eq!(
            setting_of(Some("count: 3200")),
            count(3200, 3100, 3600, 3500)
        );
        assert_eq!(setting_of(Some("count:5")), count(1000, 900, 1400, 1300));
        assert_eq!(
            setting_of(Some("count:100000")),
            count(20_000, 19_900, 20_400, 20_300)
        );
    }

    /// The world second the tests of the count rule choose in.
    const NOW: u32 = 10 * 3600;

    /// `n` candidates, each last asked for `ago` seconds before [`NOW`]; `of` is the number
    /// of the pipeline, from `first` up.
    fn unused(first: u32, n: u32, ago: u32) -> impl Iterator<Item = Candidate<u32>> {
        (first..first + n).map(move |of| Candidate {
            asked: NOW - ago,
            back: None,
            of,
        })
    }

    /// The numbers the count rule with a limit of 3,000 chooses, in its order, and how many of
    /// them a draw asked for in the last 10 minutes.
    fn chosen(drawn: u32, could: Vec<Candidate<u32>>) -> (Vec<u32>, u32) {
        let (chosen, early) = choose(NOW, drawn, could, Rule::Count(Limits::of(3000)));
        (chosen.iter().map(|c| c.of).collect(), early)
    }

    #[test]
    fn the_count_rule_lets_nothing_go_up_to_its_limit() {
        let could: Vec<_> = unused(0, 3000, 3600).collect();
        assert_eq!(chosen(2999, unused(0, 2999, 3600).collect()).0, [0u32; 0]);
        assert_eq!(chosen(3000, could).0, [0u32; 0]);
    }

    #[test]
    fn the_count_rule_takes_the_longest_unused_first_and_only_down_to_its_target() {
        // Given in no order: 40 unused for 20 min, 80 for two hours, 30 for one hour.
        let could = unused(0, 40, 1200)
            .chain(unused(100, 80, 7200))
            .chain(unused(200, 30, 3600))
            .collect();
        // 3,050 drawn: down to 2,900 are 150, and the 150 are all there is.
        let (all, early) = chosen(3050, could);
        let want: Vec<u32> = (100..180).chain(200..230).chain(0..40).collect();
        assert_eq!((all, early), (want, 0));
        // 3,001 drawn: 101 go, the two hour ones first, then of the one hour ones 21.
        let could = unused(0, 40, 1200)
            .chain(unused(100, 80, 7200))
            .chain(unused(200, 30, 3600))
            .collect();
        let (some, early) = chosen(3001, could);
        let want: Vec<u32> = (100..180).chain(200..221).collect();
        assert_eq!((some, early), (want, 0));
    }

    #[test]
    fn the_count_rule_keeps_what_was_asked_for_in_the_last_ten_minutes() {
        // 3,200 drawn (over the limit, under the hard limit), 50 of them unused for 10 min or
        // more and all the others asked for more lately: only the 50 go.
        let could = unused(0, 500, 599).chain(unused(1000, 50, 600)).collect();
        let (some, early) = chosen(3200, could);
        assert_eq!((some, early), ((1000..1050).collect(), 0));
        // At the hard limit itself nothing protected goes either.
        let (none, early) = chosen(3400, unused(0, 3400, 599).collect());
        assert_eq!((none.len(), early), (0, 0));
    }

    #[test]
    fn over_the_hard_limit_the_longest_unused_of_the_protected_go_down_to_just_under_it() {
        // 3,500 drawn: 20 unused for 10 min or more, the rest asked for 5 and 2 min ago.
        let could = unused(0, 2000, 120)
            .chain(unused(3000, 100, 300))
            .chain(unused(5000, 20, 900))
            .collect();
        let (some, early) = chosen(3500, could);
        // Down to 3,300 are 200: the 20 rested, the 100 of 5 min ago, 80 of 2 min ago.
        let want: Vec<u32> = (5000..5020).chain(3000..3100).chain(0..80).collect();
        assert_eq!((some, early), (want, 180));
        // What rests is enough to come under the hard limit: no protected one goes.
        let could = unused(0, 100, 30).chain(unused(1000, 150, 900)).collect();
        let (some, early) = chosen(3500, could);
        assert_eq!((some.len(), early), (150, 0));
    }

    #[test]
    fn nothing_asked_for_in_the_last_minute_goes_even_over_the_hard_limit() {
        let could = unused(0, 4000, 59).chain(unused(5000, 10, 60)).collect();
        let (some, early) = chosen(4010, could);
        assert_eq!((some, early), ((5000..5010).collect(), 10));
        // An ask after the clock was read is no age at all.
        let later = vec![Candidate {
            asked: NOW + 1,
            back: None,
            of: 1,
        }];
        assert_eq!(chosen(9000, later).0, [0u32; 0]);
    }

    #[test]
    fn the_count_rule_takes_no_note_of_a_coming_back_and_the_age_rule_does() {
        let could = || {
            vec![Candidate {
                asked: NOW - 3000,
                back: Some(NOW - 3000),
                of: 7,
            }]
        };
        assert_eq!(chosen(3001, could()).0, [7]);
        let (age, _) = choose(NOW, 3001, could(), Rule::Age { idle_s: 1800 });
        assert!(age.is_empty());
        // The age rule by the age alone, whatever the count is.
        let (age, early) = choose(
            NOW,
            0,
            unused(0, 3, 1800).collect(),
            Rule::Age { idle_s: 1800 },
        );
        assert_eq!((age.len(), early), (3, 0));
    }

    #[test]
    fn a_chosen_pipeline_a_draw_asked_for_since_stays() {
        let rule = Rule::Count(Limits::of(3000));
        assert!(still(rule, NOW, NOW - 900, Some(NOW - 900), None));
        assert!(!still(rule, NOW, NOW - 900, Some(NOW), None));
        assert!(!still(rule, NOW, NOW - 900, Some(NOW - 899), None));
        assert!(!still(rule, NOW, NOW - 900, None, None));
        let slot = Slot::of(1u32, true);
        assert_eq!(slot.asked(100), HERE);
        // Chosen with that ask, and a draw asks for it before the release reaches it.
        assert_eq!(slot.asked(800), HERE);
        assert_eq!(
            slot.let_go(|asked, back| still(rule, 900, 100, asked, back)),
            None
        );
        assert_eq!(
            slot.let_go(|asked, back| still(rule, 900, 800, asked, back)),
            Some(1)
        );
    }

    #[test]
    fn a_pipeline_goes_only_after_the_idle_time_without_an_ask() {
        let idle = 1800;
        // Asked 29 min 59 s ago: stays. Asked 30 min ago: may go.
        assert!(!stale(5000, Some(3201), None, idle));
        assert!(stale(5000, Some(3200), None, idle));
        // The card's use is no part of it: by the age alone.
        assert!(stale(u32::MAX, Some(0), None, idle));
    }

    #[test]
    fn a_pipeline_no_draw_of_this_run_asked_for_stays() {
        // Kept from the list of earlier runs' draws and not drawn with yet.
        assert!(!stale(1800, None, None, 1800));
        assert!(!stale(u32::MAX, None, None, 1800));
    }

    #[test]
    fn a_pipeline_that_came_back_stays_for_a_long_time() {
        let idle = 1800;
        // It came back at 4000 and was not asked again: the idle time alone would let it go.
        assert!(!stale(4000 + idle, Some(4000), Some(4000), idle));
        assert!(!stale(4000 + BACK_HOLD_S - 1, Some(4000), Some(4000), idle));
        assert!(stale(4000 + BACK_HOLD_S, Some(4000), Some(4000), idle));
    }

    #[test]
    fn the_count_puts_each_pipeline_in_every_window_its_last_ask_is_in() {
        let now = 4 * 3600;
        let seen = |ago_min: u32, here| Seen {
            here,
            asked: Some(now - ago_min * 60),
            back: None,
        };
        let mut in_use = InUse::default();
        // Asked for 0, 9, 10, 29, 30, 59, 60 and 200 minutes ago, the last one let go; and
        // one a draw asked for that was not bound in this run.
        for ago in [0, 9, 10, 29, 30, 59, 60] {
            in_use.note(now, &seen(ago, true));
        }
        in_use.note(now, &seen(200, false));
        in_use.note(
            now,
            &Seen {
                here: true,
                asked: None,
                back: None,
            },
        );
        assert_eq!(
            in_use,
            InUse {
                made: 9,
                gone: 1,
                asked: [2, 4, 6],
                ever: 8
            }
        );
        // Asked for and with a host object: the count rule's figure.
        assert_eq!(in_use.drawn(), 7);
        // A world younger than a window: all that were asked for are in it.
        let mut young = InUse::default();
        young.note(
            120,
            &Seen {
                here: true,
                asked: Some(0),
                back: None,
            },
        );
        assert_eq!(young.asked, [1, 1, 1]);
    }

    #[test]
    fn each_slot_has_a_number_of_its_own_that_reads_as_an_address_did() {
        let (a, b) = (Slot::of(1u32, true), Slot::of(2u32, false));
        assert_ne!(a.id(), b.id());
        for slot in [&a, &b] {
            assert_ne!(slot.id(), 0);
            assert_eq!(slot.id() & 15, 0);
        }
        assert!(a.may_go());
        assert!(!b.may_go());
    }

    #[test]
    fn an_object_goes_only_when_stale_and_comes_back_at_the_next_ask() {
        let idle = 1800;
        let slot = Slot::of("object", true);
        let go = |now: u32| slot.let_go(|asked, back| stale(now, asked, back, idle));
        // No draw asked yet: it stays, however old the world is.
        assert_eq!(
            slot.look(),
            Seen {
                here: true,
                asked: None,
                back: None
            }
        );
        assert_eq!(go(100_000), None);
        assert_eq!(slot.asked(100), HERE);
        // Asked 20 min ago: it stays, and a list can bind it.
        assert_eq!(go(1300), None);
        assert_eq!(slot.asked(1300), HERE);
        assert!(slot.with(|object| assert_eq!(*object, "object")));
        // 30 min after the last ask: it goes. A list that looks now binds nothing.
        assert_eq!(go(3100), Some("object"));
        assert_eq!(
            slot.look(),
            Seen {
                here: false,
                asked: Some(1300),
                back: None
            }
        );
        assert!(!slot.with(|_| panic!("nothing to bind")));
        assert_eq!(go(3100), None);
        // The next ask sees it gone and makes it again; the id is the same.
        let id = slot.id();
        assert_eq!(slot.asked(3101), GONE);
        assert_eq!(slot.come_back(3101, 7, || Some("again")), Back::Made);
        assert_eq!(slot.asked(3101), HERE);
        assert!(slot.with(|object| assert_eq!(*object, "again")));
        assert_eq!(slot.id(), id);
        assert_eq!(
            slot.look(),
            Seen {
                here: true,
                asked: Some(3101),
                back: Some(3101)
            }
        );
        // A second thread that saw it gone finds it there and makes nothing.
        assert_eq!(
            slot.come_back(3101, 7, || panic!("made twice")),
            Back::WasThere
        );
        // It came back: no ask for the idle time does not let it go again, two hours do.
        assert_eq!(go(3101 + idle), None);
        assert_eq!(go(3101 + BACK_HOLD_S), Some("again"));
    }

    #[test]
    fn an_ask_during_a_release_sees_the_release() {
        // The release has stored its state when it reads the last ask (`stale` runs there):
        // an ask at that moment reads GONE and goes to `come_back`, which waits for the lock.
        let slot = Slot::of(7u32, true);
        let seen = std::cell::Cell::new(HERE);
        let gone = slot.let_go(|_, _| {
            seen.set(slot.asked(5000));
            true
        });
        assert_eq!(gone, Some(7));
        assert_eq!(seen.get(), GONE);
        // A release that gives up says so again.
        let slot = Slot::of(7u32, true);
        assert_eq!(slot.let_go(|_, _| false), None);
        assert_eq!(slot.asked(1), HERE);
    }

    #[test]
    fn an_object_the_host_refuses_to_make_again_is_tried_again_in_the_next_second() {
        let slot = Slot::of(1u32, true);
        assert_eq!(slot.let_go(|_, _| true), Some(1));
        assert_eq!(slot.come_back(10, 40, || None), Back::Failed);
        assert_eq!(slot.asked(10), GONE);
        // The same second: no second compile for the draws that follow.
        assert_eq!(
            slot.come_back(10, 40, || panic!("tried again")),
            Back::NotTried
        );
        assert!(!slot.with(|_| panic!("nothing to bind")));
        // The next second: tried again, and it is there.
        assert_eq!(slot.come_back(10, 41, || Some(2)), Back::Made);
        assert_eq!(slot.asked(10), HERE);
        assert_eq!(slot.into_object(), Some(2));
    }

    #[test]
    fn a_slot_that_never_lets_go_keeps_its_object_and_notes_the_changes_of_pipeline() {
        let slot = Slot::fixed(3u32);
        assert_eq!(
            slot.look(),
            Seen {
                here: true,
                asked: None,
                back: None
            }
        );
        // A list changed to it: the world's second, for the count.
        slot.used();
        assert_eq!(slot.look().asked, Some(world_now()));
        assert_eq!(slot.let_go(|_, _| true), None);
        assert!(slot.with(|object| assert_eq!(*object, 3)));
        assert_eq!(
            slot.come_back(9, 9, || panic!("made again")),
            Back::WasThere
        );
        assert_eq!(slot.into_object(), Some(3));
        // In a slot that can let go, the second comes from the ask alone.
        let slot = Slot::of(3u32, true);
        slot.used();
        assert_eq!(slot.look().asked, None);
    }

    /// A pipeline as `super::make` holds it, as far as its host object goes: not made, then
    /// made once (`Pending::made`), and from then on only its slot changes.
    struct Model {
        made: OnceLock<Slot<Arc<u32>>>,
    }

    /// How a draw of the [`Model`] ended.
    #[derive(Debug)]
    enum Draw {
        /// The pipeline is not made yet.
        NotMade,
        /// The list set the object and holds this reference to it.
        Bound(Arc<u32>),
        /// The object went between the ask and the bind: the draw is left out.
        Missed,
    }

    impl Model {
        /// A draw's ask in world second `now` (`super::make::ready`) and its bind
        /// (`crate::draw` `bind`).
        fn draw(&self, now: u32, made_again: &AtomicU32) -> Draw {
            let Some(slot) = self.made.get() else {
                return Draw::NotMade;
            };
            if slot.asked(now) != HERE {
                let again = || Some(Arc::new(made_again.fetch_add(1, Relaxed) + 1));
                let back = slot.come_back(now, now, again);
                assert!(matches!(back, Back::Made | Back::WasThere), "{back:?}");
            }
            let mut kept = None;
            // What the list does with the slot's lock held: set it, take its own reference.
            if slot.with(|object| kept = Some(object.clone())) {
                Draw::Bound(kept.expect("set with the object"))
            } else {
                Draw::Missed
            }
        }
    }

    #[test]
    fn a_pipeline_goes_from_not_made_to_made_to_released_to_made_again() {
        let idle = 1800;
        let made_again = AtomicU32::new(0);
        let p = Model {
            made: OnceLock::new(),
        };
        // Not made: a draw has nothing to bind.
        assert!(matches!(p.draw(10, &made_again), Draw::NotMade));
        // Made: the draw's list holds the first object.
        assert!(p.made.set(Slot::of(Arc::new(0), true)).is_ok());
        let Draw::Bound(first) = p.draw(20, &made_again) else {
            panic!("made and not bound")
        };
        assert_eq!((*first, Arc::strong_count(&first)), (0, 2));
        // Released after the idle time: the slot's reference goes, the list's holds the
        // object until the list is cleared.
        let slot = p.made.get().expect("made");
        let gone = slot
            .let_go(|asked, back| stale(20 + idle, asked, back, idle))
            .expect("stale");
        drop(gone);
        assert_eq!((*first, Arc::strong_count(&first)), (0, 1));
        assert!(!slot.look().here);
        // Made again at the next draw: another object under the same number.
        let id = slot.id();
        let Draw::Bound(second) = p.draw(30 + idle, &made_again) else {
            panic!("not made again")
        };
        assert_eq!((*second, made_again.load(Relaxed), slot.id()), (1, 1, id));
        assert!(slot.look().here);
        // The first list still has what it set.
        assert_eq!(*first, 0);
    }

    #[test]
    fn draws_on_two_threads_and_a_release_on_a_third_keep_every_draw_its_object() {
        // The world's clock, which the release's thread moves on by the idle time before
        // each look: every pipeline is stale to it unless a draw asked at the new time.
        const IDLE: u32 = 10;
        const BINDS: u32 = 20_000;
        let clock = AtomicU32::new(0);
        let made_again = AtomicU32::new(0);
        let released = AtomicU32::new(0);
        let stop = AtomicBool::new(false);
        let p = Model {
            made: OnceLock::new(),
        };
        std::thread::scope(|threads| {
            let draws = || {
                let (mut bound, mut missed) = (0u32, 0u32);
                while bound < BINDS {
                    // (The clock is read once for a draw, as a draw has one ask.)
                    let asked = clock.load(Relaxed);
                    match p.draw(asked, &made_again) {
                        // The object is whole while the list holds it, whatever the release
                        // does meanwhile.
                        Draw::Bound(kept) => {
                            assert!(*kept <= made_again.load(Relaxed));
                            bound += 1;
                        }
                        // Once made, a pipeline is never "not made" again.
                        Draw::NotMade => assert_eq!(bound + missed, 0),
                        // Only if the idle time passed between the ask and the bind: a
                        // release never takes an object a draw asked for more lately.
                        Draw::Missed => {
                            let passed = clock.load(Relaxed) - asked;
                            assert!(passed >= IDLE, "let go {passed} s after an ask");
                            missed += 1;
                        }
                    }
                }
            };
            let drawing = [threads.spawn(draws), threads.spawn(draws)];
            let releasing = threads.spawn(|| {
                // (The clock stops well before it would wrap, and the releases with it.)
                while !stop.load(Relaxed) && clock.load(Relaxed) < u32::MAX / 2 {
                    let now = clock.fetch_add(IDLE, Relaxed) + IDLE;
                    // (No hold after a coming back here: every release is tried.)
                    let stale = |asked: Option<u32>, _: Option<u32>| {
                        asked.is_some_and(|asked| now.saturating_sub(asked) >= IDLE)
                    };
                    if let Some(slot) = p.made.get()
                        && let Some(gone) = slot.let_go(stale)
                    {
                        released.fetch_add(1, Relaxed);
                        drop(gone);
                    }
                    std::thread::yield_now();
                }
            });
            // Made while the draws run: from not made to made under their eyes.
            std::thread::sleep(Duration::from_millis(2));
            assert!(p.made.set(Slot::of(Arc::new(0), true)).is_ok());
            // (The release's thread is stopped before a failed draw's thread is told of.)
            let drawn = drawing.map(|thread| thread.join());
            stop.store(true, Relaxed);
            releasing.join().expect("the release's thread");
            for thread in drawn {
                thread.expect("a draw's thread");
            }
        });
        // Every release was answered by one making again, but for a last release after the
        // last draw; and the slot holds the last object made, with no other reference left,
        // or none.
        let (released, again) = (released.load(Relaxed), made_again.load(Relaxed));
        assert!(
            released == again || released == again + 1,
            "{released} released, {again} made again"
        );
        let slot = p.made.into_inner().expect("made");
        assert_eq!(slot.look().here, released == again);
        match slot.into_object() {
            Some(last) => assert_eq!(
                (*last, Arc::strong_count(&last), released),
                (again, 1, again)
            ),
            None => assert_eq!(released, again + 1),
        }
    }

    #[test]
    fn the_round_line_says_what_went_and_the_card_before_and_after() {
        let round = Round {
            rule: Rule::Age { idle_s: 1800 },
            gone: 64,
            could: 70,
            here: 3200,
            early: 0,
            steps: 9,
            ms: 231,
            frames: 2,
            before: Some([7000 << 20, 1800 << 20]),
            after: Some([7000 << 20, 1800 << 20]),
        };
        assert_eq!(
            round_text(&round),
            "card memory, pipeline release: the host objects of 64 graphics pipelines let go in 9 \
             steps over 231 ms; 70 of the 3200 that draws asked for and that had a host object had \
             no ask in the last 30 min of the world; the card's use 7000 MB before and 7000 MB 2 \
             frames after the last release (+0 MB); named by no pool 1800 MB before and 1800 MB \
             after (+0 MB)"
        );
        let text = round_text(&Round {
            before: None,
            ..round
        });
        assert!(
            text.ends_with("the system reports no figures of the card's use"),
            "{text}"
        );
        let text = round_text(&Round {
            rule: Rule::Count(Limits::of(3000)),
            gone: 112,
            could: 112,
            here: 3012,
            steps: 14,
            ms: 360,
            before: None,
            ..round
        });
        assert_eq!(
            text,
            "card memory, pipeline release: the host objects of 112 graphics pipelines let go in \
             14 steps over 360 ms; 3012 that draws asked for had a host object, over the limit of \
             3000; the 112 with no ask for the longest were chosen, 0 of them with an ask in the \
             last 10 min of the world (only over the hard limit of 3400); the system reports no \
             figures of the card's use"
        );
    }

    #[test]
    fn the_minute_line_says_the_count_with_the_switch_off() {
        let minute = Minute {
            in_use: InUse {
                made: 3270,
                gone: 0,
                asked: [812, 1630, 2204],
                ever: 3270,
            },
            kept: 5210,
            compute: 912,
            world_s: 95 * 60 + 59,
            rule: None,
            let_go: [0, 0],
            back: [0, 0],
            back_ms: 0,
            back_longest_us: 0,
            read_ms: 0,
            driver_ms: 0,
            no_blob: 0,
            failed: 0,
            missed: 0,
        };
        assert_eq!(
            minute_text(&minute),
            "card memory, pipelines in use, last minute: 5210 graphics pipelines have a host \
             object; a draw asked for 812 in the last 10 min of the world, 1630 in the last 30 \
             min, 2204 in the last 60 min and 3270 in the run; drawn with and with a host object: \
             3270 graphics and 912 compute; the world has run for 95 min; none is let go \
             (SIMONE_PIPELINE_RELEASE is off)"
        );
    }

    #[test]
    fn the_minute_line_says_what_went_and_what_came_back_and_its_time() {
        let minute = Minute {
            in_use: InUse {
                made: 3270,
                gone: 600,
                asked: [812, 1630, 2204],
                ever: 3270,
            },
            kept: 5210,
            compute: 912,
            world_s: 95 * 60,
            rule: Some(Rule::Age { idle_s: 1800 }),
            let_go: [64, 640],
            back: [3, 40],
            back_ms: 5,
            back_longest_us: 2100,
            read_ms: 1,
            driver_ms: 3,
            no_blob: 0,
            failed: 0,
            missed: 0,
        };
        assert_eq!(
            minute_text(&minute),
            "card memory, pipelines in use, last minute: 4610 graphics pipelines have a host \
             object; a draw asked for 812 in the last 10 min of the world, 1630 in the last 30 \
             min, 2204 in the last 60 min and 3270 in the run; drawn with and with a host object: \
             2670 graphics and 912 compute; the world has run for 95 min; let go after 30 min of \
             the world without an ask: 64 in the minute (640 in the run); 3 made again from their \
             blobs at an ask in the minute (40 in the run) in 5 ms (the longest 2.1 ms; 1 ms to \
             read blobs, 3 ms in the driver, 0 with no usable blob); 600 without a host object \
             now; 0 tries to make one again failed and 0 draws left out in the run"
        );
        let text = minute_text(&Minute {
            rule: Some(Rule::Count(Limits::of(3000))),
            ..minute
        });
        assert!(
            text.contains(
                "; let go above 3000 drawn ones down to 2900, the longest unused first (above 3400 \
                 also ones asked for in the last 10 min, down to 3300): 64 in the minute (640 in \
                 the run); "
            ),
            "{text}"
        );
    }
}
