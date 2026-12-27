//! The card's memory as one budget for the whole layer: what the system
//! allows, what the layer aims to stay under, and what each pool may be
//! asked to give up for it.
//!
//! The system accounts a budget of the card's own memory to the process and
//! does not refuse what goes past it: it moves the excess to the PC's
//! memory, the card then reads it from there, and frames take seconds until
//! the device is removed (two release runs on a card with a budget of
//! 7.1 GB, as a Series S: 11.8 and 13.6 GB in use at the removal). Nothing
//! of the title's sizes itself by the host's card (its budgets are constants
//! by console), so the bound is the layer's to keep. `crate::hostmem` is
//! the account of what each pool holds; this module is what is done with it.
//!
//! **The figures.** The system's budget and use ([`figures`]) are asked once
//! a frame and held: every reader in a frame goes by the same figures, and
//! a copy made on a title thread costs no call into the system. The launch
//! may name a lower budget (`simone run --card-budget`, [`ask`]): for a
//! card other programs share, and for a run on a large card that is to
//! behave as a small one.
//!
//! **The target** is the budget less a margin ([`Figures::target`]): the
//! system's budget moves by hundreds of MB while a title runs, and what no
//! pool names (the runtime's and the driver's own) grows with it. The layer
//! aims to keep the use at or under the target.
//!
//! **The classes.** A pool is of one class ([`Class`]), which says what is
//! done with it when the use nears the target, in this order:
//! - a cache is dropped (the kept mip textures, `crate::mips` `Store::trim`;
//!   free space of the layer's heaps);
//! - what can be placed in the PC's memory instead is placed there
//!   ([`may_place`], asked when a copy is made);
//! - the title's own demand is left to the title, which bounds it by its
//!   stream budget: that budget stepped down while the world ran had the
//!   title retry refused loads tens of thousands of times a frame and shed
//!   slowly, so nothing here moves it (`crate::pager` steps a budget it
//!   lowered up while the card has room, and back down a step at a time, never below where it
//!   started, when the card is over its target); the
//!   player can ask for coarser
//!   streamed textures (the texture detail, [`ask_texture_drop`]), which the
//!   title then streams by its own level choice;
//! - the rest is required and is never refused.
//!
//! What was given up is counted in every build and said with the account's
//! line ([`line`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::hostmem::Pool;

/// What may be done with a pool's memory when the use nears the target
/// (module comment), in the order it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// Held to save work, made again from what the title or the layer still
    /// has: dropped first.
    Cache = 0,
    /// On the card for speed, with a variant in the PC's memory.
    Placeable,
    /// What the title streams, bounded by its own stream budget.
    TitleDemand,
    /// What the title's frame cannot do without.
    Required,
}

/// Every class, in [`Class`]'s order, with its name in the line.
pub(crate) const CLASSES: [(Class, &str); 4] = [
    (Class::Cache, "cache"),
    (Class::Placeable, "placeable"),
    (Class::TitleDemand, "the title's streaming"),
    (Class::Required, "required"),
];

/// The class of `pool`'s memory on the card. The streamed textures are two
/// classes in one pool: the kept ones are a cache, counted apart by the
/// caller (`crate::mips::kept_bytes`).
pub(crate) fn class(pool: Pool) -> Class {
    match pool {
        Pool::Streamed | Pool::Geometry => Class::TitleDemand,
        Pool::Copies | Pool::Bind => Class::Placeable,
        Pool::Textures
        | Pool::FedHeap
        | Pool::RayTracing
        | Pool::FrameGen
        | Pool::Sharpen
        | Pool::Upload
        | Pool::ReadBack
        | Pool::Diagnostics
        | Pool::AliasPool => Class::Required,
    }
}

/// The budget the launch asked for, in bytes; 0: the system's.
static ASKED: AtomicU64 = AtomicU64::new(0);

/// The launch names a budget of the card's memory (`simone run
/// --card-budget`), in bytes: it takes the place of the system's where it
/// is lower. Call before the title runs.
pub fn ask(budget: Option<u64>) {
    ASKED.store(budget.unwrap_or(0), Relaxed);
    if let Some(b) = budget {
        tracing::info!("card memory: budget {} MB (--card-budget); the lower of it and the system's holds", b >> 20);
    }
}

/// The card's memory as the layer goes by it, in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Figures {
    /// The budget: the system's, or the launch's where that is lower.
    pub(crate) budget: u64,
    /// The system's own budget.
    pub(crate) system: u64,
    /// The card's own memory in use, by the system's count.
    pub(crate) used: u64,
}

impl Figures {
    /// What the layer aims to stay under: the budget less a sixteenth of
    /// it, at least [`MARGIN_LEAST`].
    pub(crate) fn target(&self) -> u64 {
        self.budget.saturating_sub((self.budget / 16).max(MARGIN_LEAST))
    }

    /// The free space the streamed textures' heaps are held at while the
    /// use is near the target (`crate::mips` `Store::trim`): what the
    /// textures of the next frames take with no heap made. A sixteenth of
    /// the budget, between [`RESERVE_LEAST`] and [`RESERVE_MOST`].
    pub(crate) fn reserve(&self) -> u64 {
        (self.budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
    }
}

/// The least margin between the budget and the target.
const MARGIN_LEAST: u64 = 256 << 20;
/// The bounds of [`Figures::reserve`].
const RESERVE_LEAST: u64 = 256 << 20;
const RESERVE_MOST: u64 = 1 << 30;

/// How long figures are held when no frame begins (a load).
const HELD: Duration = Duration::from_millis(50);

/// The last look at the system: the frame and the time of it, what it
/// gave, and the bytes of the streamed textures' heaps then.
struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Figures>,
    heaps: u64,
}

static LOOK: Mutex<Look> = Mutex::new(Look { frame: 0, at: None, figures: None, heaps: 0 });

/// The figures of this frame and the streamed textures' heaps' bytes at the
/// look that gave them; the system is asked at the first call of a frame
/// (and after [`HELD`] where none begins). `None`: the system reports none.
fn look() -> (Option<Figures>, u64) {
    let frame = crate::frame::current();
    let mut l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if l.at.is_some_and(|at| l.frame == frame && at.elapsed() < HELD) {
        return (l.figures, l.heaps);
    }
    let asked = ASKED.load(Relaxed);
    l.figures = crate::host::host().and_then(|h| h.video_memory()).map(|[system, used, ..]| Figures {
        budget: if asked == 0 { system } else { system.min(asked) },
        system,
        used,
    });
    l.heaps = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps);
    PLACED_SINCE.store(0, Relaxed);
    (l.frame, l.at) = (frame, Some(Instant::now()));
    add(LOOKS, 1);
    if l.figures.is_some_and(|f| f.used > f.target()) {
        add(LOOKS_OVER, 1);
    }
    (l.figures, l.heaps)
}

/// The card's memory as the layer goes by it this frame; `None`: the
/// system reports no figures.
pub(crate) fn figures() -> Option<Figures> {
    look().0
}

/// The texture detail the player asked for (`simone_game` `settings.rs`
/// `Target::TextureDetail`): how many levels below the title's choice every
/// streamed texture is asked for, 0 to 2. The title's own band choice is
/// replaced whole by one that takes this many bands off its answer
/// (`apps/simone` `hooks.rs` `stream_band`); the title then drops the
/// levels through its own jobs and sets its own views. Textures loaded
/// whole with their resource have no bands and keep every level.
static TEXTURE_DROP: AtomicU64 = AtomicU64::new(0);

/// Whether the title's band choice is the layer's (`stream_band` placed).
static TEXTURE_DROP_PLACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The player's texture detail: `levels` below the title's choice.
pub fn ask_texture_drop(levels: u32) {
    let levels = levels.min(MOST_TEXTURE_DROP);
    if TEXTURE_DROP.swap(u64::from(levels), Relaxed) != u64::from(levels) {
        tracing::info!("card memory: streamed textures {levels} levels below the title's choice");
    }
}

/// The most levels [`ask_texture_drop`] takes: the bands are four, and the
/// coarsest stays.
const MOST_TEXTURE_DROP: u32 = 2;

/// The levels below the title's choice; read at every band the title
/// chooses.
pub fn texture_drop() -> u32 {
    TEXTURE_DROP.load(Relaxed) as u32
}

/// The title's band choice is the layer's: [`ask_texture_drop`] reaches it.
pub fn texture_drop_placed() {
    TEXTURE_DROP_PLACED.store(true, Relaxed);
}

/// The texture detail's line for the menu: empty when it takes effect.
pub fn texture_drop_status() -> String {
    if TEXTURE_DROP_PLACED.load(Relaxed) {
        String::new()
    } else {
        simone_core::i18n::text("status.texture_drop_inactive").to_owned()
    }
}

/// Whether the streamed textures' heaps may grow by `bytes`: the use, with
/// what those heaps grew by since the frame's look, stays at or under the
/// target. With no figures, they may.
pub(crate) fn may_grow(bytes: u64) -> bool {
    let (Some(f), at_look) = look() else { return true };
    let grown = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps.saturating_sub(at_look));
    f.used + grown + bytes <= f.target()
}

/// Whether a copy of title memory of `bytes` may be made in the card's
/// memory instead of the PC's (`crate::shadow`): with it the use stays
/// under four fifths of the budget. Copies are made as the world loads,
/// before its textures and targets are on the card: the fifth is theirs.
/// With no figures, it may. What was allowed since the frame's look is
/// counted with the use: a load makes many copies between two looks.
pub(crate) fn may_place(bytes: u64) -> bool {
    let Some(f) = figures() else { return true };
    let may = f.used + PLACED_SINCE.load(Relaxed) + bytes <= f.budget / 10 * 8;
    if may {
        PLACED_SINCE.fetch_add(bytes, Relaxed);
    }
    may
}

/// Whether the host copies of the title's alias pool share memory as the
/// title's resources share pages (`crate::poolheap`): on a card whose
/// budget is under [`SHARE_UNDER`]. Sharing saves memory and nothing else,
/// so a card with room keeps a host copy of its own for each resource.
/// `SIMONE_ALIAS_SHARE=1` or `0` says it for the run, whatever the card.
pub(crate) fn share_pool() -> bool {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| match std::env::var("SIMONE_ALIAS_SHARE").as_deref() {
            Ok("1") => Some(true),
            Ok("0") => Some(false),
            _ => None,
        });
    // By the first figures there are, and then for the run: the budget
    // moves while the title runs, and a pool laid out is not taken apart.
    static BY_BUDGET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    ASKED.unwrap_or_else(|| match BY_BUDGET.get() {
        Some(&share) => share,
        None => figures().is_some_and(|f| *BY_BUDGET.get_or_init(|| f.budget < SHARE_UNDER)),
    })
}

/// The budget under which the alias pool's host copies share memory
/// ([`share_pool`]): as a Series S, with a host copy each, the layer held
/// 9.4 to 9.7 GB on the card. (The system's budget is under the card's
/// size: a card of 10 GB has about 9.)
const SHARE_UNDER: u64 = 10 << 30;

/// The bytes [`may_place`] allowed since the last look at the system.
static PLACED_SINCE: AtomicU64 = AtomicU64::new(0);

// What was given up and what went past the target, since the last line.
const LOOKS: usize = 0;
const LOOKS_OVER: usize = 1;
/// Kept textures dropped for the target, and their bytes.
pub(crate) const KEPT_DROPPED: usize = 2;
pub(crate) const KEPT_DROPPED_BYTES: usize = 3;
/// Textures placed in a heap made past the target (no room in the heaps
/// there were), and textures larger than a heap, given one of their own.
pub(crate) const PAST_TARGET: usize = 4;
pub(crate) const OWN_HEAP: usize = 5;
/// Streamed textures placed; those of them placed on 4 KiB, and the bytes
/// that took less than the default alignment would have
/// (`crate::texheap`).
pub(crate) const PLACED: usize = 6;
pub(crate) const PLACED_SMALL: usize = 7;
pub(crate) const PLACED_SMALL_SAVED: usize = 8;
const COUNTS: usize = 9;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counts `n` of `what` (one of the constants above).
pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
}

/// The card's bytes by class, in [`CLASSES`]' order, from the account `a`:
/// `kept` bytes of the streamed pool are kept textures and so a cache, the
/// free space of the layer's heaps on the card is nobody's and is with the
/// cache, and what the system counts in use (`used`) and no pool names is
/// with the required.
pub(crate) fn by_class(a: &crate::hostmem::Account, kept: u64, used: u64) -> [u64; CLASSES.len()] {
    let mut by = [0u64; CLASSES.len()];
    for (pool, bytes) in a.largest(crate::hostmem::Place::Card) {
        by[class(pool) as usize] += bytes;
    }
    let kept = kept.min(by[Class::TitleDemand as usize]);
    by[Class::TitleDemand as usize] -= kept;
    by[Class::Cache as usize] += kept + a.free[crate::hostmem::Place::Card as usize];
    let named: u64 = by.iter().sum();
    by[Class::Required as usize] += used.saturating_sub(named);
    by
}

/// Presents that got no back buffer from the swap chain ([`said_some`]).
pub(crate) static NO_BACK_BUFFER: AtomicU64 = AtomicU64::new(0);

/// Counts a failure that leaves the picture or a part of it not shown, and says it with a warning
/// at the first, second, fourth, eighth... time: a release build's log had no word of these.
pub(crate) fn said_some(count: &AtomicU64, what: &str) {
    let n = count.fetch_add(1, Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::warn!(times = n, "{what} (said at 1, 2, 4, ... times)");
    }
}

/// `SIMONE_TEST_CARD_BALLAST_MB=<n>` with `SIMONE_TEST_CARD_BALLAST_AFTER_S=<s>`: a test takes
/// `n` MiB of the card's memory away once the world has run for `s` seconds (60 where not named),
/// and with `SIMONE_TEST_CARD_BALLAST_FOR_S=<t>` gives it back `t` seconds of the world later (0 or
/// not named: never). The bytes, and the two times in seconds. Not set, 0 or not a number: none.
/// At most 16 GiB.
fn ballast_asked(
    mb: Option<&str>,
    after: Option<&str>,
    held: Option<&str>,
) -> Option<(u64, u64, u64)> {
    let seconds = |v: Option<&str>| v.and_then(|v| v.trim().parse::<u64>().ok());
    let mb = seconds(mb).filter(|&mb| mb != 0)?;
    Some((
        mb.min(16 << 10) << 20,
        seconds(after).unwrap_or(60),
        seconds(held).unwrap_or(0),
    ))
}

/// The test's ballast ([`ballast_asked`]): heaps of the card's memory that nothing uses, made in
/// [`second`] once the world has run long enough, and held to the end or for the time named. It
/// puts the card over its target as a long session does, in a test of minutes.
fn ballast() {
    use windows::Win32::Graphics::Direct3D12::*;
    static ASKED: std::sync::LazyLock<Option<(u64, u64, u64)>> = std::sync::LazyLock::new(|| {
        ballast_asked(
            std::env::var("SIMONE_TEST_CARD_BALLAST_MB").ok().as_deref(),
            std::env::var("SIMONE_TEST_CARD_BALLAST_AFTER_S")
                .ok()
                .as_deref(),
            std::env::var("SIMONE_TEST_CARD_BALLAST_FOR_S")
                .ok()
                .as_deref(),
        )
    });
    static WORLD_SECONDS: AtomicU64 = AtomicU64::new(0);
    static HELD: Mutex<Vec<ID3D12Heap>> = Mutex::new(Vec::new());
    let Some((bytes, after, hold)) = *ASKED else {
        return;
    };
    if !crate::pager::world_runs() {
        return;
    }
    let world = WORLD_SECONDS.fetch_add(1, Relaxed) + 1;
    let mut held = HELD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if hold != 0 && world == after.max(1) + hold && !held.is_empty() {
        held.clear();
        tracing::warn!(
            "card memory: TEST: the card's memory taken away by SIMONE_TEST_CARD_BALLAST_MB is \
             given back after {hold} s of the world (SIMONE_TEST_CARD_BALLAST_FOR_S)"
        );
        return;
    }
    if world != after.max(1) {
        return;
    }
    let Some(host) = crate::host::host() else {
        return;
    };
    const PIECE: u64 = 256 << 20;
    let (mut made, before) = (0u64, figures().map_or(0, |f| f.used));
    while made < bytes {
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: PIECE.min(bytes - made),
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        let result = unsafe { host.device.CreateHeap(&desc, &mut heap) };
        let Some(heap) = result.ok().and(heap) else {
            break;
        };
        made += desc.SizeInBytes;
        held.push(heap);
    }
    tracing::warn!(
        "card memory: TEST: {} MB of the card's memory taken away by SIMONE_TEST_CARD_BALLAST_MB \
         ({} MB asked for) after {} s of the world; the card had {} MB in use before",
        made >> 20,
        bytes >> 20,
        after,
        before >> 20
    );
}

/// Seconds since the last minute line at which the use was over the target
/// ([`second`]), and when that line was written.
static OVER_SECONDS: AtomicU64 = AtomicU64::new(0);
static MINUTE_GATE: crate::minute::Gate = crate::minute::Gate::new();

/// The minute line's text: the figures `f`, the bytes by class, the kept
/// textures' bytes, the free bytes inside the streamed textures' heaps, and
/// the seconds of the minute with the use over the target.
fn minute_text(
    f: &Figures,
    by: &[u64; CLASSES.len()],
    kept: u64,
    heap_free: u64,
    over_seconds: u64,
) -> String {
    use crate::minute::mb;
    let classes = CLASSES
        .iter()
        .map(|&(class, name)| format!("{name} {} MB", mb(by[class as usize])))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "card memory, last minute: budget {} MB{}, in use {} MB, target {} MB, reserve {} MB; by \
         class: {classes}; kept textures {} MB, free in the texture heaps {} MB; over the target \
         for {} s",
        mb(f.budget),
        if f.budget < f.system {
            " (--card-budget)"
        } else {
            ""
        },
        mb(f.used),
        mb(f.target()),
        mb(f.reserve()),
        mb(kept),
        mb(heap_free),
        over_seconds,
    )
}

/// The second minute line's text: the card's bytes pool by pool (`on_card`, largest first, by the
/// pools' names in the code), the free space of the layer's heaps there, and what the system
/// counts in use (`used`) and no pool names. The classes' line sums the pools; a class that grows
/// over a session is found here by its pool. A pool under 1 MB is left out.
fn pools_text(on_card: &[(Pool, u64)], free: u64, used: u64) -> String {
    use crate::minute::mb;
    let named: u64 = on_card.iter().map(|&(_, bytes)| bytes).sum::<u64>() + free;
    let pools = on_card
        .iter()
        .filter(|&&(_, bytes)| bytes >= 1 << 20)
        .map(|&(pool, bytes)| format!("{pool:?} {} MB", mb(bytes)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "card memory by pool, last minute: {pools}; free in the layer's heaps {} MB; named by no \
         pool (the runtime, the driver, pipelines, the swap chain) {} MB",
        mb(free),
        mb(used.saturating_sub(named)),
    )
}

/// Once a second, in every build (`crate::hostmem::second`): counts a second
/// with the use over the target, and once a minute says the card's memory
/// at INFO (a release build's log has no other word of it). The figures are
/// the frame's ([`figures`]); the account is atomics and the allocator's own
/// counts (`crate::hostmem::now`); the kept textures' bytes are the copy
/// the mip handles keep for readers without their lock
/// (`crate::mips::kept_now`).
pub(crate) fn second() {
    ballast();
    // The heaps held past the target, looked at (`crate::texheap`, "Heaps
    // that go and come"): nothing while none is held.
    crate::texheap::second();
    let f = figures();
    if f.is_some_and(|f| f.used > f.target()) {
        OVER_SECONDS.fetch_add(1, Relaxed);
    }
    if MINUTE_GATE.due(crate::host::now_ms()).is_none() {
        return;
    }
    let over = OVER_SECONDS.swap(0, Relaxed);
    let Some(f) = f else {
        tracing::info!(
            "card memory, last minute: the system reports no figures, so nothing is bounded"
        );
        return;
    };
    let a = crate::hostmem::now();
    let kept = crate::mips::kept_now();
    tracing::info!(
        "{}",
        minute_text(&f, &by_class(&a, kept, f.used), kept, a.streamed_free, over)
    );
    let card = crate::hostmem::Place::Card;
    tracing::info!(
        "{}",
        pools_text(&a.largest(card), a.free[card as usize], f.used)
    );
    // The heaps' line and the mover's.
    for line in crate::texheap::minute_lines().into_iter().flatten() {
        tracing::info!("{line}");
    }
}

/// The budget's part of the account's line (`crate::hostmem` `line`), with
/// `kept` bytes of kept textures and the account `a`; the counts are since
/// the last call.
pub(crate) fn line(a: &crate::hostmem::Account, kept: u64) -> String {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let mb = |b: u64| b >> 20;
    let Some(f) = figures() else {
        return "; the card's budget: the system reports no figures, so nothing is bounded".to_owned();
    };
    let by = by_class(a, kept, f.used);
    let classes = CLASSES.iter().map(|&(class, name)| format!("{name} {}", mb(by[class as usize]))).collect::<Vec<_>>().join(", ");
    let heaps = crate::texheap::blocks().map_or(String::new(), |[blocks, pooled, all]| {
        format!(
            "; the streamed textures' heaps: {blocks} of {} MB, {} MB in heaps of one texture",
            mb(crate::texheap::block()),
            mb(all.saturating_sub(pooled))
        )
    });
    format!(
        "; the card's budget: target {} of a budget of {}{}, the use {} it by {}; by class: {classes} (what no pool names \
         is with the required){heaps}; since the last line: {} of {} looks over the target, {} kept textures dropped for \
         it ({} MB), {} textures placed in a heap made past it, {} given a heap of their own; of {} streamed textures \
         placed {} on 4 KiB, {} MB less than at 64 KiB",
        mb(f.target()),
        mb(f.budget),
        if f.budget < f.system { " (--card-budget)" } else { "" },
        if f.used > f.target() { "over" } else { "under" },
        mb(f.used.abs_diff(f.target())),
        c[LOOKS_OVER],
        c[LOOKS],
        c[KEPT_DROPPED],
        mb(c[KEPT_DROPPED_BYTES]),
        c[PAST_TARGET],
        c[OWN_HEAP],
        c[PLACED],
        c[PLACED_SMALL],
        mb(c[PLACED_SMALL_SAVED]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hostmem::{Account, POOLS, Place};

    const MIB: u64 = 1 << 20;

    /// An account with `bytes` on the card in each named pool, and `free`
    /// bytes free in the layer's heaps there.
    fn account(on_card: &[(Pool, u64)], free: u64) -> Account {
        let mut pools = [[0u64; 2]; POOLS.len()];
        for &(pool, bytes) in on_card {
            pools[pool as usize][Place::Card as usize] = bytes;
        }
        Account {
            pools,
            free: [free, 0],
            streamed_free: free,
        }
    }

    #[test]
    fn kept_textures_and_free_heap_space_are_cache_and_the_unnamed_is_required() {
        let a = account(
            &[
                (Pool::Streamed, 3000 * MIB),
                (Pool::Copies, 400 * MIB),
                (Pool::Textures, 900 * MIB),
            ],
            200 * MIB,
        );
        // 3000 streamed of which 1000 kept; 5200 in use by the system.
        let by = by_class(&a, 1000 * MIB, 5200 * MIB);
        assert_eq!(by[Class::Cache as usize], 1200 * MIB);
        assert_eq!(by[Class::Placeable as usize], 400 * MIB);
        assert_eq!(by[Class::TitleDemand as usize], 2000 * MIB);
        // 900 named, and 5200 - (1200 + 400 + 2000 + 900) = 700 that no pool names.
        assert_eq!(by[Class::Required as usize], 1600 * MIB);
        assert_eq!(by.iter().sum::<u64>(), 5200 * MIB);
    }

    #[test]
    fn kept_bytes_never_pass_the_streamed_pool_and_a_low_system_count_adds_nothing() {
        let a = account(&[(Pool::Streamed, 100 * MIB)], 0);
        let by = by_class(&a, 500 * MIB, 50 * MIB);
        assert_eq!(by[Class::Cache as usize], 100 * MIB);
        assert_eq!(by[Class::TitleDemand as usize], 0);
        assert_eq!(by[Class::Required as usize], 0);
    }

    #[test]
    fn the_pools_line_names_each_pool_the_free_space_and_the_unnamed() {
        const MIB: u64 = 1 << 20;
        let on_card = [
            (Pool::Textures, 1900 * MIB),
            (Pool::Streamed, 1614 * MIB),
            (Pool::RayTracing, 700 * MIB),
            (Pool::Sharpen, MIB / 2),
        ];
        assert_eq!(
            pools_text(&on_card, 861 * MIB, 7254 * MIB),
            "card memory by pool, last minute: Textures 1900 MB, Streamed 1614 MB, RayTracing 700 \
             MB; free in the layer's heaps 861 MB; named by no pool (the runtime, the driver, \
             pipelines, the swap chain) 2178 MB"
        );
        // The system's count under what the pools name (two counts read apart): no underflow.
        assert!(pools_text(&on_card, 0, MIB).ends_with(" 0 MB"));
    }

    #[test]
    fn the_test_ballast_is_megabytes_after_seconds_of_the_world() {
        assert_eq!(ballast_asked(None, None, None), None);
        assert_eq!(ballast_asked(Some("0"), Some("5"), None), None);
        assert_eq!(ballast_asked(Some("lots"), None, None), None);
        assert_eq!(
            ballast_asked(Some(" 1500 "), None, None),
            Some((1500 << 20, 60, 0))
        );
        assert_eq!(
            ballast_asked(Some("1500"), Some(" 90 "), None),
            Some((1500 << 20, 90, 0))
        );
        assert_eq!(
            ballast_asked(Some("1500"), Some("x"), Some("y")),
            Some((1500 << 20, 60, 0))
        );
        assert_eq!(
            ballast_asked(Some("99999999"), Some("0"), None),
            Some((16 << 30, 0, 0))
        );
        assert_eq!(
            ballast_asked(Some("1500"), Some("90"), Some(" 600 ")),
            Some((1500 << 20, 90, 600))
        );
    }

    #[test]
    fn the_minute_line_says_the_figures_the_classes_and_the_seconds_over() {
        let f = Figures {
            budget: 7188 * MIB,
            system: 7188 * MIB,
            used: 6300 * MIB,
        };
        let by = [1200 * MIB, 400 * MIB, 2000 * MIB, 2700 * MIB];
        assert_eq!(
            minute_text(&f, &by, 1000 * MIB, 200 * MIB, 3),
            "card memory, last minute: budget 7188 MB, in use 6300 MB, target 6738 MB, reserve 449 \
             MB; by class: cache 1200 MB, placeable 400 MB, the title's streaming 2000 MB, \
             required 2700 MB; kept textures 1000 MB, free in the texture heaps 200 MB; over the \
             target for 3 s"
        );
        // A budget the launch named is said.
        let f = Figures {
            budget: 6000 * MIB,
            ..f
        };
        assert!(
            minute_text(&f, &by, 0, 0, 0)
                .starts_with("card memory, last minute: budget 6000 MB (--card-budget), ")
        );
    }
}
