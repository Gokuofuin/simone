//! The layer's allocator of streamed memory, in place of the title's pager.
//!
//! **What it replaces.** The title's pager hands streamed resources
//! address ranges in two windows (A for the CPU, B for the GPU) and
//! maps pool pages under them with page-mapping calls on its own copy
//! queue. Here the windows are one
//! arena of ordinary title memory, write-watched like any plain reservation
//! (`crate::watch`), and nothing is mapped or unmapped in it: the
//! front end replaces the pager's entry points whole (`apps/simone`
//! `hooks::stream_pager`) and they call this module. `xmem_pager_init`
//! publishes the arena as both windows, so every address the title derives
//! from them (window B to A and back) is the arena address itself; the
//! title's own windows stay reserved and idle.
//!
//! **The arena.** A reservation of the window's size in the title's own
//! window's address range, made by the runtime as the title's plain
//! reservations are (`simone_hle` xmem `XMemVirtualAlloc`, registered in
//! `crate::regions`). Its pages are committed where the title's pager
//! mapped pool pages and decommitted where it unmapped them: a block's
//! first pages, as many as its chunk's size rounded to 64 KiB (the title
//! maps no more of a block), and a small page, at the hand-out; all of them
//! when the block or the emptied small page goes back to the free ones
//! (one a storage read still writes: when it leaves its rest). So what the
//! process has committed of the arena is what is handed out, and a title
//! or layer access to memory given back faults as it would on the console
//! once the unmap ran, where it read whatever the next owner wrote. The
//! layer's own reads of title memory at an address it holds from before a
//! release go through the kernel and fail there (`crate::safecopy`). Two
//! of its accesses come after the recording. The rectangle expansion
//! (`crate::draw`) reads its vertices at the submission: a streamed
//! buffer's only where a pipeline got no rectangle stage and its vertex
//! buffer is a piece (the pieces' line counts those reads). It reads a
//! piece's system copy with a copy that fails instead of faulting
//! (`crate::safecopy` `copy_known`): a page decommitted by then leaves the
//! rectangles zeroed and not drawn (counted in the pieces' line), and one
//! handed out again holds the next owner's bytes, as on the console. A
//! read-back's rows (`crate::host` `read_backs`) are written to the
//! address of the title's buffer object, which for a streamed buffer is
//! its piece's and no memory at all (`crate::pieces`).
//!
//! **The shapes.** As the title's pager hands them out:
//! - A chunk of over 61441 bytes gets a block of its own: 64 KiB pages, a
//!   power of two of them, aligned to the block's size, from a buddy
//!   allocator over the arena's pages ([`Buddy`]); the lowest free address
//!   that fits is taken.
//! - A smaller chunk gets 4 KiB slots in a small page (one 64 KiB page of 16
//!   slots); a chunk of the CPU (a resource map's virtual chunk) and one of
//!   the GPU (a physical chunk) never share a page. The first run of free
//!   slots that fits is taken, in the lowest page that has one.
//! - A map with a page count (`small_pages`, the trim of its last virtual
//!   chunk) gives back all of that chunk but its first slots: its page
//!   becomes a small page whose first `small_pages` slots stay handed out.
//!
//! **The budget.** The title's counter `g_mem_stream_pool_used` is kept as
//! the title's pager keeps it, under the title's own lock
//! (`g_xmem_pager_lock`, through the title's lock functions): a block adds
//! its chunk's size rounded to 64 KiB at the map's success, a new small
//! page adds 64 KiB, a small page emptied takes it back. A map whose
//! estimate does not fit under `g_mem_stream_pool_budget` is refused and
//! sets `g_mem_stream_starved`; a new small page is refused when the
//! counter stands at the budget. The peak is kept. This module keeps its
//! own count from what it holds, for the frame line beside the title's.
//!
//! **The GPU side.** Nothing of the arena is on the card: a buffer whose
//! memory lies in it has a piece of the layer's buffers (`crate::pieces`),
//! made from its bytes there and released when the memory comes back here
//! (a block, a small page's slots), and the ray-tracing structures named
//! in that memory end with it (`crate::rt::released`). Mip levels hold no
//! range of the arena: they are held under handles (`crate::mips`). A
//! loaded texture's bytes come with its chunk and go to the card under a
//! handle at the place; the pages that hold nothing else stay handed out
//! and committed, their content given up (`crate::streamed::placed`). Where
//! the title's pager would have unmapped pages of window B, the texture
//! events hear it (`crate::texevents::unmapped`).
//!
//! **Reads in flight.** The title's pager counts a block's users: a storage
//! read into a block holds it from its enqueue to its batch's poll, so a
//! block released meanwhile is not handed out again until the read is done.
//! Here a block or an emptied small page that a read the layer serves still
//! writes ([`install`]'s question, answered by the storage queue) rests
//! until it does not, and is looked at again before the next block is taken.
//! The title's count leaves at the release, as the title's does.
//!
//! **Checks.** A wrong hand-out corrupts memory silently. Every hand-out is
//! taken from free space only, so two live ones cannot overlap; every
//! release is checked against what is live there (a block of that shape, or
//! slots all handed out), and one that does not match is refused and said
//! loudly ([`breach`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// The pager's page and a small page's slot.
pub const PAGE: usize = 64 << 10;
const SLOT: usize = 4 << 10;
/// The smallest chunk that gets a block of its own (the title's
/// `xmem_pager_alloc_resource_map`: a chunk of 0 to 61441 bytes gets slots).
const BIG: u64 = 61442;
/// Orders of the buddy allocator: blocks of 1 to 2^MAX_ORDER pages.
const MAX_ORDER: usize = 20;

/// Where the title keeps what the allocator works with: offsets resolved to
/// addresses in its image.
#[derive(Clone, Copy, Debug)]
pub struct Title {
    /// `g_xmem_pager_lock` and the title's functions that take and give
    /// it (`fn(&lock)`).
    pub lock: usize,
    pub lock_fn: usize,
    pub unlock_fn: usize,
    /// `g_mem_stream_pool_used`, `g_mem_stream_pool_budget` (eight bytes
    /// each), `g_mem_stream_starved` (a byte) and the peak of the used
    /// count (eight bytes).
    pub used: usize,
    pub budget: usize,
    pub starved: usize,
    pub peak: usize,
    /// `g_mem_stream_category_budgets`: [`CATEGORIES`] budgets of eight
    /// bytes each.
    pub categories: usize,
}

/// The title's streaming categories, each with a budget of its own.
const CATEGORIES: usize = 10;

/// Where the title keeps the allocator's lock and counters ([`install`]).
static TITLE: OnceLock<Title> = OnceLock::new();
/// The pool budget the launch asked for, in bytes; 0 for the title's own
/// ([`install`], [`lower_budget`]).
static ASKED: AtomicU64 = AtomicU64::new(0);
/// Whether a storage read the layer serves, not finished, writes `[at, at +
/// len)` (`simone_hle` dstorage `destination_in_flight`).
static IN_FLIGHT: OnceLock<fn(usize, usize) -> bool> = OnceLock::new();
/// The title's pool budget before [`lower_budget`] lowered it; 0 when it did not.
static OWN_BUDGET: AtomicU64 = AtomicU64::new(0);
/// Whether the title is on a pause menu, the map or a front-end screen (`simone_hle` mousehook), registered with
/// [`set_paused_probe`].
static PAUSED: OnceLock<fn() -> bool> = OnceLock::new();
/// What a hand-out may pass the lowered pool budget by while the title is paused ([`Locked::refuses`]).
const PAUSE_LOAN: u64 = 384 << 20;
/// Hand-outs lent past the budget while paused, and whether a pause is lending now (for its two log lines).
static LOANS: AtomicU64 = AtomicU64::new(0);
static LENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// When [`PAUSED`] was last asked by [`Locked::refuses`], in milliseconds from [`LOOKED_FROM`]: at most every
/// 200 ms (it walks the title's HUD table), the answer kept between.
static LOOKED: AtomicU64 = AtomicU64::new(0);
static LOOKED_PAUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static LOOKED_FROM: OnceLock<std::time::Instant> = OnceLock::new();

/// Whether the title is paused now ([`PAUSED`], asked at most every 200 ms).
fn paused_now() -> bool {
    let Some(probe) = PAUSED.get() else { return false };
    let ms = LOOKED_FROM.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1;
    let last = LOOKED.load(Relaxed);
    if last != 0 && ms < last + 200 {
        return LOOKED_PAUSED.load(Relaxed);
    }
    LOOKED.store(ms, Relaxed);
    let paused = probe();
    LOOKED_PAUSED.store(paused, Relaxed);
    paused
}

/// Registers the question whether the title is on a pause menu, the map or a front-end screen.
pub fn set_paused_probe(paused: fn() -> bool) {
    let _ = PAUSED.set(paused);
}

/// Whether the world runs: a player is in it and the title shows no menu, pause, map, front-end or
/// modal screen (`simone_hle` mousehook), registered with [`set_world_probe`]. Not registered: the
/// pool budget takes no step ([`budget_step`]).
static WORLD: OnceLock<fn() -> bool> = OnceLock::new();

/// Registers the question whether the world runs (a player in it, no menu and no pause).
pub fn set_world_probe(world: fn() -> bool) {
    let _ = WORLD.set(world);
}
/// The arena's start and length, from [`open`].
static ARENA: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
/// The length of the reservation [`open`] was given, which the title is told as its windows'
/// size (the arena is its whole 64 KiB pages).
static RESERVED: AtomicUsize = AtomicUsize::new(0);

/// Whether any of `[at, at + len)` lies in the address range of streamed memory: the
/// reservation published as the pager's windows, `[base, base + its size)` as the title tests
/// an address against them (false before [`open`]). No buffer of `crate::rt` that holds
/// ray-tracing structures has a card range that meets it, so a structure's card address is
/// never a prebuilt structure's title address, nor an address the title would rebase as one
/// of its windows'.
pub(crate) fn meets_window(at: u64, len: u64) -> bool {
    let (base, size) = (ARENA[0].load(Relaxed) as u64, RESERVED.load(Relaxed) as u64);
    size != 0 && at < base + size && base < at.saturating_add(len.max(1))
}

/// Whether `[at, at + len)` lies in the arena (none before [`open`]).
pub(crate) fn in_arena(at: usize, len: usize) -> bool {
    let (base, size) = (ARENA[0].load(Relaxed), ARENA[1].load(Relaxed));
    size != 0 && at >= base && at.checked_add(len).is_some_and(|end| end <= base + size)
}

/// The front end replaced the pager's entry points; `title` is where the
/// title keeps its lock and counters, `in_flight` whether a storage read
/// still writes a range, `budget` the pool budget the launch asked for in
/// place of the title's ([`lower_budget`]). Call before the title runs.
pub fn install(title: Title, in_flight: fn(usize, usize) -> bool, budget: Option<u64>) {
    let _ = TITLE.set(title);
    let _ = IN_FLIGHT.set(in_flight);
    ASKED.store(budget.unwrap_or(0), Relaxed);
}

/// The pool budget to lower the title's to: the launch's own where it asked
/// for one, else — on a card whose dedicated memory is under 10 GiB — a
/// third of the smaller of that and the process's current card budget,
/// else none (the title's stands). The classification is by the adapter's
/// physical memory, not the process budget (which moves with other
/// processes and `--card-budget`): a large card under pressure is not a
/// small card. The title's budgets are sized for a console's memory and
/// it asks the system nothing, so on an 8 GB card the unasked-for budget
/// streams past what the card can hold beside the title's other memory
/// and the layer's own heaps; a third leaves that memory its room while
/// staying near the 2500 MB the setup guide recommends there.
/// [`lower_budget`] still only ever lowers.
fn auto_stream_budget(asked: u64, process_budget: u64, physical: u64) -> u64 {
    if asked != 0 {
        return asked;
    }
    if physical == 0 || physical >= (10 << 30) {
        return 0;
    }
    (process_budget.min(physical) / 3) & !0xFFFF
}

/// The budget the launch asked for (`simone run --stream-budget`) takes
/// the place of the title's, with the category budgets lowered in its
/// ratio. Where the launch asked for none and the adapter's dedicated
/// memory is under 10 GiB, a third of the smaller of that and the
/// process's card budget is asked for instead ([`auto_stream_budget`]).
///
/// The title's budgets are constants its graphics init sets by the console
/// it sees (`xmem_set_stream_budgets`: the pool's and one for each
/// category), sized for a console's memory; it asks the system nothing.
/// The card's memory the layer takes for streamed textures and buffers
/// follows what the title streams, so a card with less memory than the
/// console needs the title to stream less, and the budgets are the title's
/// own means for that: its fit lowers the level caps of the lowest
/// priority owners of a category that is over its budget, and a hand-out
/// past the pool's is refused. Lowering the pool's alone would refuse
/// loads without telling the fit what to thin, hence the categories.
///
/// Called from [`open`]: the title's init calls the pager's init right
/// after it has set the budgets and has read the pool's for nothing but
/// that call's arguments, and no hand-out comes before it. A budget is a
/// multiple of 64 KiB, as the title counts its use (a small page is
/// refused where the use equals the budget). Only lower: one at or above
/// the title's leaves the title's.
fn lower_budget() {
    let asked = ASKED.load(Relaxed) & !0xFFFF;
    let source = if asked != 0 { "--stream-budget" } else { "auto for this card's memory" };
    let physical = crate::host::host().map_or(0, |h| h.adapter_memory());
    let process = crate::cardmem::figures().map_or(0, |f| f.budget);
    let asked = auto_stream_budget(asked, process, physical);
    if asked == 0 {
        return;
    }
    let t = title();
    // SAFETY: the title's pool budget, eight bytes in its mapped image.
    let own = unsafe { (t.budget as *const u64).read_volatile() };
    if own == 0 || asked >= own {
        tracing::warn!(
            asked_mb = asked >> 20,
            title_mb = own >> 20,
            "streamed memory: the budget asked for ({}) is not below the title's, which stays",
            source
        );
        return;
    }
    let mut protected = 0;
    let mut categories = [[0u64; 2]; CATEGORIES];
    for (i, c) in categories.iter_mut().enumerate() {
        let at = (t.categories + i * 8) as *mut u64;
        // SAFETY: the title's ten budgets, eight bytes each, in its mapped
        // image; its init thread is in the pager's init and nothing reads
        // them before a hand-out.
        unsafe {
            c[0] = at.read_volatile();
            protected += usize::from(c[0] != 0 && c[0] <= SMALL_CATEGORY);
            c[1] = category_budget(c[0], own, asked);
            at.write_volatile(c[1]);
        }
        OWN_CATEGORIES[i].store(c[0], Relaxed);
    }
    // SAFETY: the title's pool budget, as above.
    unsafe { (t.budget as *mut u64).write_volatile(asked) };
    OWN_BUDGET.store(own, Relaxed);
    let mb = |i: usize| categories.iter().map(|c| format!("{:.1}", c[i] as f64 / 1048576.0)).collect::<Vec<_>>().join(", ");
    tracing::info!(
        "streamed memory: the title's pool budget lowered from {} MB to {} MB ({}), its category budgets from {} MB to {} MB          ({protected} of 32 MiB or less kept)",
        own >> 20,
        asked >> 20,
        source,
        mb(0),
        mb(1)
    );
    // The budget the layer chose follows the card's free memory from here on ([`budget_step`]); one
    // the launch asked for stands as asked.
    let adapt = std::env::var("SIMONE_STREAM_BUDGET_ADAPT").ok();
    if (ASKED.load(Relaxed) & !0xFFFF) != 0 || !adapt_on(adapt.as_deref()) {
        return;
    }
    let cap = step_cap(
        std::env::var("SIMONE_STREAM_BUDGET_MAX_MB").ok().as_deref(),
        own,
    );
    *stepper() = Some(Stepper {
        start: asked,
        own,
        cap,
        ..Stepper::default()
    });
    ADAPT.store(true, Relaxed);
    tracing::info!(
        "streamed memory: the pool budget follows the card's free memory: steps of {} MB up from \
         {} MB to at most {} MB while the title is refused and the card has room \
         (SIMONE_STREAM_BUDGET_ADAPT=0 holds it; SIMONE_STREAM_BUDGET_MAX_MB sets the most)",
        STEP >> 20,
        asked >> 20,
        cap.min(own) >> 20
    );
}

/// Categories of 32 MiB or less keep the title's budget: lowering them in the pool's ratio (16, 8,
/// 16 and 1 MB to about half) gained some 20 MB and starved what the map and the interface stream
/// (a map that never finished loading, upstream issue 376; oloStar1337's analysis there).
const SMALL_CATEGORY: u64 = 32 << 20;

/// A category's budget under a pool budget of `pool`, where the title's own are `own` for the
/// category and `own_pool` for the pool: the title's in the pools' ratio, a multiple of 64 KiB; a
/// category of [`SMALL_CATEGORY`] or less keeps the title's ([`lower_budget`],
/// [`Locked::apply_pending`]).
fn category_budget(own: u64, own_pool: u64, pool: u64) -> u64 {
    if own <= SMALL_CATEGORY || own_pool == 0 {
        return own;
    }
    ((u128::from(own) * u128::from(pool) / u128::from(own_pool)) as u64).min(own) & !0xFFFF
}

// --------------------------------------------------------------------------- The pool budget that
// follows the card's free memory.
//
// [`lower_budget`] sets a third of the card's budget at the start, a fixed estimate of what the
// title's other memory and the layer's heaps leave. A session of five and a half hours on a card of
// 8 GB had the pool full at that budget nearly all the time, while the kept textures (a cache the
// layer drops at once, `crate::mips` `Store::trim`) filled the rest of the card. So the budget is
// stepped up while the title is refused and the card has room beside all that is no cache, a step
// at a time, each step waiting until the pool is full again so that the card's cost of the step
// before is in the system's count.
//
// It is never stepped down while the world runs (`crate::cardmem`'s module comment: a budget
// stepped down there had the title retry refused loads tens of thousands of times a frame). A card
// found over its target with nothing kept stops the steps up for a while, and one step is given
// back at the next pause, where the title evicts back under the budget anyway (the loan's end,
// [`Locked::refuses`]).
//
// The decision ([`next_budget`]) is made once a second on the submitting thread ([`budget_step`]),
// from figures that thread already reads; the budgets are written under the title's lock at the
// next hand-out or release ([`Locked::apply_pending`]), which hold it anyway. The title reads the
// pool's budget and, through a getter, the category budgets from its globals at every use (none is
// copied at its init), so both take effect at once.

/// One step of the pool budget.
const STEP: u64 = 64 << 20;
/// The room on the card a step up must leave beside itself ([`Look::room`]).
const STEP_MARGIN: u64 = 256 << 20;
/// The looks in a row (one a second) at which a step up must be wanted before it is made.
const STEP_UP_LOOKS: u32 = 3;
/// The looks in a row with the card over its target and nothing kept at which the stepper backs
/// off, and the looks it then makes no step up.
const OVER_LOOKS: u32 = 5;
const BACK_OFF_LOOKS: u32 = 60;
/// The looks in a row with the world running before a step up: after the start, a load, a menu or a
/// pause, when the card's use still moves (the loan's eviction, the world's own memory).
const SETTLE_LOOKS: u32 = 30;

/// Whether the budget is stepped ([`lower_budget`] armed [`STEPPER`]).
static ADAPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The title's own category budgets, before [`lower_budget`] lowered them.
static OWN_CATEGORIES: [AtomicU64; CATEGORIES] = [const { AtomicU64::new(0) }; CATEGORIES];
/// Hand-outs refused for the budget since the start (the frame counts are taken every second by
/// [`line`]).
static REFUSED_EVER: AtomicU64 = AtomicU64::new(0);
/// The frame and the clock (`crate::host::now_ms`) of the stepper's last look.
static STEP_FRAME: AtomicU64 = AtomicU64::new(0);
static STEP_AT: AtomicU64 = AtomicU64::new(0);
/// A pool budget the stepper decided, to be written under the title's lock
/// ([`Locked::apply_pending`]); 0: none. With it, for the line: whether it is a step up, and the
/// card's room, the kept bytes and the refusals of the look that decided it.
static PENDING: AtomicU64 = AtomicU64::new(0);
static PENDING_WHY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Steps up, steps down and back-offs since the start, for the minute line.
static STEPS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The stepper's state between looks; none while the budget is not stepped.
static STEPPER: Mutex<Option<Stepper>> = Mutex::new(None);

fn stepper() -> std::sync::MutexGuard<'static, Option<Stepper>> {
    STEPPER.lock().unwrap_or_else(|e| e.into_inner())
}

/// `SIMONE_STREAM_BUDGET_ADAPT`: on unless it is `0`.
fn adapt_on(value: Option<&str>) -> bool {
    value.map(str::trim) != Some("0")
}

/// `SIMONE_STREAM_BUDGET_MAX_MB=<n>`: the most the pool budget is stepped up to, in bytes, a
/// multiple of 64 KiB and never above the title's own (`own`); not set, or not a number: the
/// title's own.
fn step_cap(value: Option<&str>, own: u64) -> u64 {
    match value.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(mb) => (mb.min(1 << 20) << 20).min(own) & !0xFFFF,
        None => own,
    }
}

/// What the stepper keeps between looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Stepper {
    /// The budget [`lower_budget`] set (never stepped below), the title's own (never stepped above)
    /// and the most the switch allows ([`step_cap`]).
    start: u64,
    own: u64,
    cap: u64,
    /// Looks in a row with the world running, with a step up wanted, and with the card over its
    /// target and nothing kept.
    world: u32,
    wanted: u32,
    over: u32,
    /// Looks left without a step up after a back-off, and whether a step down is owed at the next
    /// pause.
    hold: u32,
    owed: bool,
    /// [`REFUSED_EVER`] at the last look.
    refused_seen: u64,
}

/// The card's memory at a look, in bytes (`crate::cardmem` `Figures`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Card {
    target: u64,
    reserve: u64,
    used: u64,
}

/// What the stepper looks at, once a second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Look {
    /// The title's pool budget and its count of the pool's use.
    budget: u64,
    used: u64,
    /// The card's memory; none: the system reports no figures.
    card: Option<Card>,
    /// Bytes of kept textures (a cache: dropped at once for room) and free bytes inside the
    /// streamed textures' heaps (on the card and taken by nothing).
    kept: u64,
    heap_free: u64,
    /// Hand-outs refused for the budget since the last look.
    refused: u64,
    /// The title is on a menu, the map or a pause with a player in the world (the loan's state),
    /// and the world runs (a player in it, nothing of that shown).
    paused: bool,
    world: bool,
}

impl Look {
    /// The card's memory that is free once the layer dropped all of its cache: what is under the
    /// target and its reserve and is taken by nothing but kept textures and the heaps' free space.
    /// None with no figures.
    fn room(&self) -> Option<u64> {
        let c = self.card?;
        let taken = c
            .used
            .saturating_sub(self.kept)
            .saturating_sub(self.heap_free);
        Some(c.target.saturating_sub(c.reserve).saturating_sub(taken))
    }
}

/// What a look decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    /// The budget stays.
    Hold,
    /// The budget is stepped up, or down in a pause, to this.
    Up(u64),
    Down(u64),
}

/// The stepper's decision at a look `l`, with its state `s` moved on. The rules, all of them:
/// - A step is [`STEP`], to a multiple of 64 KiB, never above the smaller of the title's own budget
///   and the cap and never below the start.
/// - Up only while the world runs and has run for [`SETTLE_LOOKS`], and only when for
///   [`STEP_UP_LOOKS`] looks in a row: the title was refused for the budget, the pool is full to
///   within a step, and the card has room for the step and [`STEP_MARGIN`] ([`Look::room`]).
/// - The card over its target with nothing kept for [`OVER_LOOKS`] looks in a row: no step up for
///   [`BACK_OFF_LOOKS`] (the look that finds it leaves `s.hold` at that), and, if the budget is
///   above the start, a step down is owed.
/// - Down only in a pause, one step for each time it is owed; no step up while one is owed.
/// - Never down while the world runs.
fn next_budget(s: &mut Stepper, l: &Look) -> Decision {
    s.hold = s.hold.saturating_sub(1);
    let over = l.kept == 0 && l.card.is_some_and(|c| c.used > c.target);
    s.over = if over { s.over + 1 } else { 0 };
    if s.over >= OVER_LOOKS {
        s.over = 0;
        s.hold = BACK_OFF_LOOKS;
        s.owed |= l.budget > s.start;
    }
    if l.paused || !l.world {
        (s.world, s.wanted) = (0, 0);
        if l.paused && s.owed {
            s.owed = false;
            if l.budget > s.start {
                return Decision::Down((l.budget.saturating_sub(STEP).max(s.start)) & !0xFFFF);
            }
        }
        return Decision::Hold;
    }
    s.world = s.world.saturating_add(1);
    let wanted = l.refused > 0
        && l.used.saturating_add(STEP) >= l.budget
        && l.budget.saturating_add(STEP) <= s.own.min(s.cap)
        && l.room().is_some_and(|room| room >= STEP + STEP_MARGIN);
    let may = s.hold == 0 && !s.owed && s.world >= SETTLE_LOOKS;
    s.wanted = if wanted && may { s.wanted + 1 } else { 0 };
    if s.wanted >= STEP_UP_LOOKS {
        s.wanted = 0;
        return Decision::Up((l.budget + STEP) & !0xFFFF);
    }
    Decision::Hold
}

/// The stepper's look, from every submission (`crate::mips::submission`, with the kept textures'
/// bytes it read under its own lock): at most one a second, and nothing but two atomic loads at the
/// others. The figures are the frame's (`crate::cardmem::figures`), the allocator's own count of
/// its heaps (`crate::texheap::bytes`) and the title's counters read as the frame line reads them;
/// no lock of the title's is taken here. A step decided is left for the next hand-out or release to
/// write ([`PENDING`]).
pub(crate) fn budget_step(kept: u64) {
    if !ADAPT.load(Relaxed) {
        return;
    }
    // (The clock is read once a frame, not once a submission.)
    let frame = crate::frame::current();
    if STEP_FRAME.load(Relaxed) == frame {
        return;
    }
    STEP_FRAME.store(frame, Relaxed);
    let now = crate::host::now_ms();
    let at = STEP_AT.load(Relaxed);
    if now < at + 1000 || STEP_AT.compare_exchange(at, now, Relaxed, Relaxed).is_err() {
        return;
    }
    // One decided and not yet written: the next look is after it took effect.
    if PENDING.load(Relaxed) != 0 {
        return;
    }
    let Ok(mut guard) = STEPPER.try_lock() else {
        return;
    };
    let Some(s) = guard.as_mut() else { return };
    let t = title();
    // SAFETY: the title's counters, eight bytes each in its image; read without its lock, as the
    // frame line's.
    let (used, budget) = unsafe {
        (
            (t.used as *const u64).read_volatile(),
            (t.budget as *const u64).read_volatile(),
        )
    };
    let ever = REFUSED_EVER.load(Relaxed);
    let refused = ever.saturating_sub(std::mem::replace(&mut s.refused_seen, ever));
    let paused = paused_now();
    let look = Look {
        budget,
        used,
        card: crate::cardmem::figures().map(|f| Card {
            target: f.target(),
            reserve: f.reserve(),
            used: f.used,
        }),
        kept,
        heap_free: crate::texheap::bytes().map_or(0, |[heaps, taken]| heaps.saturating_sub(taken)),
        refused,
        paused,
        world: !paused && WORLD.get().is_some_and(|world| world()),
    };
    let decision = next_budget(s, &look);
    // (The look that backs off leaves the hold whole.)
    let (backed_off, owed, room) = (s.hold == BACK_OFF_LOOKS, s.owed, look.room().unwrap_or(0));
    drop(guard);
    if backed_off {
        STEPS[2].fetch_add(1, Relaxed);
        tracing::info!(
            "streamed memory: the card is over its target with no kept textures (in use {} MB, \
             target {} MB); no pool budget step up for {BACK_OFF_LOOKS} s{} (pool budget {} MB)",
            look.card.map_or(0, |c| c.used) >> 20,
            look.card.map_or(0, |c| c.target) >> 20,
            if owed || matches!(decision, Decision::Down(_)) {
                ", and one step down in a pause"
            } else {
                ""
            },
            budget >> 20
        );
    }
    if let Decision::Up(to) | Decision::Down(to) = decision {
        PENDING_WHY[0].store(room, Relaxed);
        PENDING_WHY[1].store(kept, Relaxed);
        PENDING_WHY[2].store(refused, Relaxed);
        PENDING.store(to, Relaxed);
    }
}

/// The arena `[base, base + len)` was reserved (in place of
/// `xmem_pager_init`): hand-outs come from it from now on.
pub fn open(base: usize, len: usize) {
    let pages = (len / PAGE) as u32;
    RESERVED.store(len, Relaxed);
    ARENA[0].store(base, Relaxed);
    ARENA[1].store(pages as usize * PAGE, Relaxed);
    *state() = Some(State::new(base, pages));
    lower_budget();
    tracing::debug!(
        base = format_args!("{base:#x}"),
        len = format_args!("{:#x}", pages as usize * PAGE),
        "streamed memory: the layer's allocator serves the pager's hand-outs from this arena (both of the pager's \
         windows)"
    );
    // A structure buffer made before the range was known may meet it (counted).
    crate::rt::window_opened(base as u64, len as u64);
}

/// The arena of `len` bytes could not be reserved: the pager's windows
/// stay unset (said).
pub fn not_reserved(len: usize) {
    tracing::error!(
        len = format_args!("{len:#x}"),
        "streamed memory: the arena could not be reserved; the pager's windows stay unset"
    );
}

fn title() -> &'static Title {
    TITLE.get().expect("the allocator is installed before the title runs")
}

/// The title's lock, held while this lives.
struct Locked(&'static Title);

impl Locked {
    fn take() -> Locked {
        let t = title();
        // SAFETY: the title's lock function on its lock, as its pager calls it.
        let lock: extern "system" fn(usize) = unsafe { std::mem::transmute(t.lock_fn) };
        lock(t.lock);
        Locked(t)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: as above.
        let unlock: extern "system" fn(usize) = unsafe { std::mem::transmute(self.0.unlock_fn) };
        unlock(self.0.lock);
    }
}

impl Locked {
    fn used(&self) -> u64 {
        // SAFETY: the title's counter, eight bytes in its image; written
        // under the lock this holds.
        unsafe { (self.0.used as *const u64).read_volatile() }
    }
    fn set_used(&self, v: u64) {
        // SAFETY: as above.
        unsafe { (self.0.used as *mut u64).write_volatile(v) }
    }
    fn budget(&self) -> u64 {
        // SAFETY: as above.
        unsafe { (self.0.budget as *const u64).read_volatile() }
    }
    /// Whether `extra` more bytes pass the pool's budget. While the title is on a pause menu, the map or a
    /// front-end screen (a load that pauses it too: the two set the same flags) and the budget is one
    /// [`lower_budget`] lowered, up to [`PAUSE_LOAN`] past it (and never
    /// past the title's own) is lent: the title stops evicting the world there, and with the pool full the map's
    /// resources were refused, the map never finishing (upstream issue 376). Once the pause ends the title evicts
    /// back under the budget, as it does after any load.
    fn refuses(&self, extra: u64) -> bool {
        let used = self.used().wrapping_add(extra);
        let budget = self.budget();
        let now_paused = paused_now();
        let paused = || now_paused;
        if used <= budget {
            if LENDING.load(Relaxed) && !paused() {
                LENDING.store(false, Relaxed);
                tracing::info!(loans = LOANS.load(Relaxed), in_use_mb = self.used() >> 20, budget_mb = budget >> 20, "streamed memory: the pause ended; no more lent past the budget");
            }
            return false;
        }
        let own = OWN_BUDGET.load(Relaxed);
        if own == 0 || !paused() || used > budget.saturating_add(PAUSE_LOAN).min(own) {
            if LENDING.load(Relaxed) && !paused() {
                LENDING.store(false, Relaxed);
                tracing::info!(loans = LOANS.load(Relaxed), in_use_mb = self.used() >> 20, budget_mb = budget >> 20, "streamed memory: the pause ended; no more lent past the budget");
            }
            return true;
        }
        LOANS.fetch_add(1, Relaxed);
        if !LENDING.swap(true, Relaxed) {
            tracing::info!(in_use_mb = self.used() >> 20, budget_mb = budget >> 20, loan_mb = PAUSE_LOAN >> 20, "streamed memory: the title is paused with the pool full; lending past the budget");
        }
        false
    }
    /// Writes the pool budget the stepper decided ([`PENDING`]) and the category budgets in its
    /// ratio, under the title's lock this holds: each an aligned eight bytes the title reads at its
    /// next use. Said.
    fn apply_pending(&self) {
        if PENDING.load(Relaxed) == 0 {
            return;
        }
        let (to, from, own) = (
            PENDING.swap(0, Relaxed),
            self.budget(),
            OWN_BUDGET.load(Relaxed),
        );
        if to == 0 || to == from || own == 0 || to > own {
            return;
        }
        for (i, category) in OWN_CATEGORIES.iter().enumerate() {
            let at = (self.0.categories + i * 8) as *mut u64;
            // SAFETY: the title's ten budgets, eight bytes each, in its mapped image.
            unsafe { at.write_volatile(category_budget(category.load(Relaxed), own, to)) };
        }
        // SAFETY: the title's pool budget, eight bytes in its image, as `lower_budget` writes it.
        unsafe { (self.0.budget as *mut u64).write_volatile(to) };
        let [room, kept, refused] = [0, 1, 2].map(|i| PENDING_WHY[i].load(Relaxed));
        if to > from {
            STEPS[0].fetch_add(1, Relaxed);
            tracing::info!(
                "streamed memory: pool budget raised from {} MB to {} MB (card room {} MB, kept {} \
                 MB, refused {} in the last second)",
                from >> 20,
                to >> 20,
                room >> 20,
                kept >> 20,
                refused
            );
        } else {
            STEPS[1].fetch_add(1, Relaxed);
            tracing::info!(
                "streamed memory: pool budget lowered from {} MB to {} MB in a pause (the card was \
                 over its target; card room {} MB, kept {} MB)",
                from >> 20,
                to >> 20,
                room >> 20,
                kept >> 20
            );
        }
    }
    fn starve(&self) {
        // SAFETY: the title's flag, a byte in its image.
        unsafe { (self.0.starved as *mut u8).write_volatile(1) }
    }
    fn peak(&self) {
        let used = self.used();
        // SAFETY: the title's peak, eight bytes in its image.
        unsafe {
            let peak = self.0.peak as *mut u64;
            if peak.read_volatile() < used {
                peak.write_volatile(used);
            }
        }
    }
}

/// What a block was handed out for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A resource map's virtual chunk: the CPU's.
    Cpu,
    /// A physical chunk: the GPU's.
    Gpu,
}

#[derive(Clone, Copy, Debug)]
struct Block {
    order: u8,
    kind: Kind,
    /// Its first pages that are committed: its chunk's.
    committed: u32,
}

/// A small page: whether it holds GPU chunks, and which of its 16 slots are
/// handed out.
#[derive(Clone, Copy, Debug)]
struct Small {
    gpu: bool,
    used: u16,
}

/// The longest run of free slots in a small page's bitmap: its start and
/// length.
fn longest_free(used: u16) -> (u32, u32) {
    let (mut best, mut at, mut run) = ((0, 0), 0, 0);
    for slot in 0..16 {
        if used >> slot & 1 == 0 {
            if run == 0 {
                at = slot;
            }
            run += 1;
            if run > best.1 {
                best = (at, run);
            }
        } else {
            run = 0;
        }
    }
    best
}

/// The first run of `n` free slots in a small page's bitmap.
fn first_fit(used: u16, n: u32) -> Option<u32> {
    let mask = ((1u32 << n) - 1) as u16;
    (0..=16 - n).find(|&slot| used & (mask << slot) == 0)
}

/// The buddy allocator over the arena's pages: free blocks by order, each
/// at a page aligned to its size.
struct Buddy {
    free: Vec<BTreeSet<u32>>,
}

impl Buddy {
    fn new(pages: u32) -> Buddy {
        let mut free = vec![BTreeSet::new(); MAX_ORDER + 1];
        let mut at = 0u32;
        while at < pages {
            let order = (0..=MAX_ORDER as u32)
                .rev()
                .find(|&k| at % (1 << k) == 0 && at as u64 + (1u64 << k) <= pages as u64)
                .unwrap_or(0);
            free[order as usize].insert(at);
            at += 1 << order;
        }
        Buddy { free }
    }

    /// A block of 2^`order` pages: the lowest free one that fits.
    fn take(&mut self, order: usize) -> Option<u32> {
        let (mut k, at) =
            (order..=MAX_ORDER).filter_map(|k| Some((k, *self.free[k].first()?))).min_by_key(|&(_, at)| at)?;
        self.free[k].remove(&at);
        while k > order {
            k -= 1;
            self.free[k].insert(at + (1 << k));
        }
        Some(at)
    }

    fn give(&mut self, mut at: u32, mut order: usize) {
        while order < MAX_ORDER {
            let buddy = at ^ (1 << order);
            if !self.free[order].remove(&buddy) {
                break;
            }
            at = at.min(buddy);
            order += 1;
        }
        self.free[order].insert(at);
    }
}

/// The order of the block for `bytes`: the power of two of pages that holds
/// them.
fn order_for(bytes: u64) -> usize {
    let pages = bytes.div_ceil(PAGE as u64).max(1);
    pages.next_power_of_two().trailing_zeros() as usize
}

fn round64k(bytes: u64) -> u64 {
    bytes.wrapping_add(0xFFFF) & !0xFFFF
}

struct State {
    base: usize,
    pages: u32,
    buddy: Buddy,
    /// Live blocks by first page.
    blocks: BTreeMap<u32, Block>,
    /// Small pages by page, and per class (CPU 0, GPU 1) and longest free
    /// run (1 to 16) the pages that have it.
    small: BTreeMap<u32, Small>,
    runs: [[BTreeSet<u32>; 17]; 2],
    /// Blocks given back while a storage read still wrote them (first
    /// page, order and committed pages): free again once it does not
    /// ([`State::settle`]).
    resting: Vec<(u32, usize, u32)>,
    /// What is handed out, by the allocator's own count: blocks of chunks
    /// (their chunks' bytes rounded to 64 KiB), small pages (64 KiB each).
    counted: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    fn new(base: usize, pages: u32) -> State {
        State {
            base,
            pages,
            buddy: Buddy::new(pages),
            blocks: BTreeMap::new(),
            small: BTreeMap::new(),
            runs: std::array::from_fn(|_| std::array::from_fn(|_| BTreeSet::new())),
            resting: Vec::new(),
            counted: 0,
        }
    }

    fn address(&self, page: u32) -> usize {
        self.base + page as usize * PAGE
    }

    /// The arena page of `address`, if it lies in the arena.
    fn page_of(&self, address: usize) -> Option<u32> {
        let off = address.checked_sub(self.base)?;
        let page = (off / PAGE) as u32;
        (page < self.pages).then_some(page)
    }

    /// Whether a storage read still writes the block of 2^`order` pages at
    /// `page`. Asks the scheduler's destination index with the allocator's
    /// lock held: counted, with its time.
    fn written(&self, page: u32, order: usize) -> bool {
        let Some(f) = IN_FLIGHT.get() else { return false };
        let started = std::time::Instant::now();
        let written = f(self.address(page), PAGE << order);
        add(IN_FLIGHT_ASKS, 1);
        add(IN_FLIGHT_NS, started.elapsed().as_nanos() as u64);
        written
    }

    /// A block nothing holds any more, its first `committed` pages
    /// committed, goes back to the free ones and its pages to the system,
    /// unless a storage read still writes it: then it rests as it is.
    fn give(&mut self, page: u32, order: usize, committed: u32) {
        if self.written(page, order) {
            self.resting.push((page, order, committed));
            add(RESTED, 1);
        } else {
            self.decommit(page, committed);
            self.buddy.give(page, order);
        }
    }

    /// The resting blocks whose reads are done go back to the free ones.
    fn settle(&mut self) {
        if self.resting.is_empty() {
            return;
        }
        let resting = std::mem::take(&mut self.resting);
        for (page, order, committed) in resting {
            if self.written(page, order) {
                self.resting.push((page, order, committed));
            } else {
                self.decommit(page, committed);
                self.buddy.give(page, order);
            }
        }
    }

    /// Commits `pages` pages from `page`, which a hand-out takes from the
    /// free ones (none of them committed); false if the host refused.
    fn commit(&self, page: u32, pages: u32) -> bool {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};
        let _zone = simone_tracy::zone_fine!("streamed: arena pages committed");
        let started = std::time::Instant::now();
        let (at, len) = (self.address(page), pages as usize * PAGE);
        // SAFETY: inside the arena's reservation, which is ours.
        let done = unsafe { VirtualAlloc(at as *const _, len, MEM_COMMIT, PAGE_READWRITE) };
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if done.is_null() {
            tracing::error!(
                at = format_args!("{at:#x}"),
                len = format_args!("{len:#x}"),
                error = std::io::Error::last_os_error().to_string(),
                "streamed memory: the host refused to commit pages of the arena; the hand-out is refused"
            );
            return false;
        }
        add(COMMITS, 1);
        COMMITTED.fetch_add(len as u64, Relaxed);
        true
    }

    /// The `pages` committed pages from `page`, of a block that goes back
    /// to the free ones, go back to the system. Refused (said): they stay
    /// committed and counted, a later hand-out's commit finds them so, and
    /// the count of committed bytes runs high by them from then on.
    fn decommit(&self, page: u32, pages: u32) {
        use windows_sys::Win32::System::Memory::{MEM_DECOMMIT, VirtualFree};
        let _zone = simone_tracy::zone_fine!("streamed: arena pages decommitted");
        let started = std::time::Instant::now();
        let (at, len) = (self.address(page), pages as usize * PAGE);
        // SAFETY: pages of the arena's reservation that nothing is handed
        // out in and no storage read writes (`give`, `settle`).
        let done = unsafe { VirtualFree(at as *mut _, len, MEM_DECOMMIT) } != 0;
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if !done {
            tracing::error!(
                at = format_args!("{at:#x}"),
                len = format_args!("{len:#x}"),
                error = std::io::Error::last_os_error().to_string(),
                "streamed memory: the host refused to decommit pages of the arena; they stay committed"
            );
            return;
        }
        add(DECOMMITS, 1);
        COMMITTED.fetch_sub(len as u64, Relaxed);
    }

    /// A block that holds `bytes`, handed out as `kind`: it counts `bytes`
    /// (a multiple of 64 KiB).
    fn block(&mut self, bytes: u64, kind: Kind) -> Option<usize> {
        let order = order_for(bytes);
        self.settle();
        let Some(page) = self.buddy.take(order) else {
            add(REFUSED_ROOM, 1);
            return None;
        };
        let committed = (round64k(bytes) / PAGE as u64) as u32;
        if !self.commit(page, committed) {
            self.buddy.give(page, order);
            add(REFUSED_ROOM, 1);
            return None;
        }
        self.blocks.insert(page, Block { order: order as u8, kind, committed });
        self.counted += round64k(bytes);
        Some(self.address(page))
    }

    /// Gives back the block at `address` that was handed out as `kind` for
    /// `bytes`: its bytes counted, or None (said) if no such block is live.
    fn unblock(&mut self, address: usize, bytes: u64, kind: Kind, what: &str) -> Option<Block> {
        let page = self.page_of(address).filter(|&p| self.address(p) == address);
        let Some((page, b)) = page.and_then(|p| Some((p, *self.blocks.get(&p)?))) else {
            breach(format_args!("{what}: {address:#x}+{bytes:#x} is no block handed out; nothing is given back"));
            return None;
        };
        if b.kind != kind || (PAGE << b.order) < round64k(bytes) as usize {
            breach(format_args!(
                "{what}: {address:#x}+{bytes:#x} does not match the block handed out there ({:?}, {:#x} bytes); \
                 nothing is given back",
                b.kind,
                PAGE << b.order
            ));
            return None;
        }
        self.blocks.remove(&page);
        self.give(page, b.order as usize, b.committed);
        self.counted = self.counted.saturating_sub(round64k(bytes));
        // The buffers whose memory lies in it have their pieces released, and the
        // ray-tracing structures named in it end.
        crate::pieces::released(address, PAGE << b.order);
        crate::rt::released(address, PAGE << b.order);
        Some(b)
    }

    fn index(&mut self, page: u32, s: Small, on: bool) {
        let run = if s.used == u16::MAX { 0 } else { longest_free(s.used).1 } as usize;
        if run == 0 {
            return;
        }
        let set = &mut self.runs[usize::from(s.gpu)][run];
        if on {
            set.insert(page);
        } else {
            set.remove(&page);
        }
    }

    fn set_small(&mut self, page: u32, s: Small) {
        if let Some(old) = self.small.insert(page, s) {
            self.index(page, old, false);
        }
        self.index(page, s, true);
    }

    /// `n` slots (1 to 16) in a small page of the class, from an existing
    /// page if one has them; a new page adds 64 KiB to the title's count,
    /// unless it stands at the budget.
    fn slots(&mut self, t: &Locked, n: u32, gpu: bool) -> Option<usize> {
        if n <= 15 {
            let found = (n as usize..=16)
                .filter_map(|run| self.runs[usize::from(gpu)][run].first().copied())
                .min();
            if let Some(page) = found {
                let mut s = self.small[&page];
                let slot = first_fit(s.used, n).expect("a page indexed by its longest free run has it");
                s.used |= (((1u32 << n) - 1) as u16) << slot;
                self.set_small(page, s);
                return Some(self.address(page) + slot as usize * SLOT);
            }
        }
        if t.refuses(PAGE as u64) {
            add(REFUSED_BUDGET, 1);
            REFUSED_EVER.fetch_add(1, Relaxed);
            return None;
        }
        self.settle();
        let Some(page) = self.buddy.take(0) else {
            add(REFUSED_ROOM, 1);
            return None;
        };
        if !self.commit(page, 1) {
            self.buddy.give(page, 0);
            add(REFUSED_ROOM, 1);
            return None;
        }
        t.set_used(t.used() + PAGE as u64);
        self.counted += PAGE as u64;
        self.set_small(page, Small { gpu, used: ((1u32 << n) - 1) as u16 });
        add(SMALL_PAGES, 1);
        Some(self.address(page))
    }

    /// Gives back `n` slots from `address` (the title's
    /// `xmem_pager_free_small`): a page handed out as a one-page block
    /// becomes a small page first, all of its slots handed out; a small page
    /// emptied goes back, and takes 64 KiB from the title's count.
    fn unslot(&mut self, t: &Locked, address: usize, n: u32, what: &str) {
        let Some(page) = self.page_of(address) else {
            breach(format_args!("{what}: {address:#x} is outside the arena; nothing is given back"));
            return;
        };
        let slot = ((address - self.address(page)) / SLOT) as u32;
        if n == 0 || slot + n > 16 || address % SLOT != 0 {
            breach(format_args!(
                "{what}: {n} slots from {address:#x} do not lie in one small page; nothing is given back"
            ));
            return;
        }
        if !self.small.contains_key(&page) {
            match self.blocks.get(&page) {
                Some(b) if b.order == 0 => {
                    let gpu = b.kind == Kind::Gpu;
                    self.blocks.remove(&page);
                    // Its 64 KiB stay counted, as the small page's.
                    self.set_small(page, Small { gpu, used: u16::MAX });
                    add(MADE_SMALL, 1);
                }
                _ => {
                    breach(format_args!(
                        "{what}: {n} slots from {address:#x}, a page that is no small page; nothing is given back"
                    ));
                    return;
                }
            }
        }
        let mut s = self.small[&page];
        let mask = (((1u32 << n) - 1) as u16) << slot;
        if s.used & mask != mask {
            breach(format_args!(
                "{what}: {n} slots from {address:#x}, of which some were not handed out (page {:#06x}); nothing is \
                 given back",
                s.used
            ));
            return;
        }
        s.used &= !mask;
        // The buffers whose memory lies in the slots have their pieces
        // released, and the ray-tracing structures named in them end.
        crate::pieces::released(address, (n as usize) << 12);
        crate::rt::released(address, (n as usize) << 12);
        if s.used != 0 {
            self.set_small(page, s);
            return;
        }
        self.index(page, self.small[&page], false);
        self.small.remove(&page);
        self.give(page, 0, 1);
        t.set_used(t.used().wrapping_sub(PAGE as u64));
        self.counted = self.counted.saturating_sub(PAGE as u64);
        add(SMALL_EMPTIED, 1);
        // The title's pager unmaps it for both processors.
        let at = self.address(page);
        crate::texevents::unmapped(at, PAGE);
    }
}

/// A chunk of a resource map, 24 bytes from +16: `{source, destination,
/// size}`; the virtual chunks first.
///
/// # Safety
/// `map` is a live resource map with at least `i + 1` chunks.
unsafe fn chunk(map: *mut u8, i: usize) -> *mut u64 {
    // SAFETY: by the contract.
    unsafe { map.add(16 + 24 * i).cast::<u64>() }
}

/// In place of `xmem_pager_alloc_resource_map(cmds, map)`: every chunk of
/// the map gets its memory (the destination of each written in the map,
/// the map's base the first chunk's), or none does. True if they did.
///
/// # Safety
/// `map` is the title's resource map (`virtual_count` at +0,
/// `physical_count` at +1, the base at +8, the chunks from +16), alive and
/// the caller's for the call.
pub unsafe fn alloc_map(map: *mut u8) -> bool {
    let t = Locked::take();
    t.apply_pending();
    let before = t.used();
    // SAFETY: the map's header and chunks, by the contract.
    let (virtuals, physicals) = unsafe { (usize::from(map.read()), usize::from(map.add(1).read())) };
    let count = virtuals + physicals;
    // SAFETY: as above.
    let size = |i: usize| unsafe { chunk(map, i).add(2).read_unaligned() };
    // The title's estimate before any hand-out: blocks by their 64 KiB, the
    // slots of the small chunks (4 KiB each, summed in 32 bits) by the 64
    // KiB pages they would fill together.
    let (mut slots, mut blocks) = (0u32, 0u64);
    for i in 0..count {
        let s = size(i);
        if s.wrapping_add(4095) < 0x10000 {
            slots = slots.wrapping_add((s.wrapping_add(4095) & 0xF000) as u32);
        } else {
            blocks = blocks.wrapping_add(round64k(s));
        }
    }
    let total = blocks.wrapping_add(u64::from(slots.wrapping_add(0xFFFF) & 0xFFFF_0000));
    if t.refuses(total) {
        t.starve();
        add(REFUSED_BUDGET, 1);
        REFUSED_EVER.fetch_add(1, Relaxed);
        return false;
    }
    let mut g = state();
    let Some(st) = g.as_mut() else {
        breach(format_args!("a resource map's hand-out before the arena was opened; it is refused"));
        return false;
    };
    let mut done = 0;
    for i in 0..count {
        let s = size(i);
        let gpu = i >= virtuals;
        let at = if s < BIG {
            st.slots(&t, slots_for(s), gpu)
        } else {
            st.block(round64k(s), if gpu { Kind::Gpu } else { Kind::Cpu })
        };
        let Some(at) = at else { break };
        // SAFETY: as above.
        unsafe { chunk(map, i).add(1).write_unaligned(at as u64) };
        done += 1;
    }
    if done < count {
        // What was handed out goes back, the last first; the title's count
        // keeps only what its small pages did.
        for i in (0..done).rev() {
            let s = size(i);
            // SAFETY: as above.
            let at = unsafe { chunk(map, i).add(1).read_unaligned() } as usize;
            if s < BIG {
                st.unslot(&t, at, slots_for(s), "a refused map's hand-out back");
            } else {
                let kind = if i >= virtuals { Kind::Gpu } else { Kind::Cpu };
                let _ = st.unblock(at, round64k(s), kind, "a refused map's hand-out back");
            }
        }
        add(REFUSED_MAPS, 1);
        return false;
    }
    for i in 0..count {
        let s = size(i);
        let gpu = i >= virtuals;
        if s >= BIG {
            t.set_used(t.used().wrapping_add(round64k(s)));
            add(if gpu { BLOCKS_GPU } else { BLOCKS_CPU }, 1);
        } else {
            add(if gpu { SLOTS_GPU } else { SLOTS_CPU }, 1);
        }
    }
    t.peak();
    add(MAPS_OUT, 1);
    add(MAPS_OUT_BYTES, t.used().saturating_sub(before));
    // SAFETY: as above; the title's map takes its first chunk's address as
    // its base (whatever +24 holds when the map is empty).
    unsafe { map.add(8).cast::<u64>().write_unaligned(map.add(24).cast::<u64>().read_unaligned()) };
    true
}

/// The slots of a small chunk of `size` bytes; a chunk of no bytes takes
/// one, so that its address is its own.
fn slots_for(size: u64) -> u32 {
    (size.wrapping_add(4095) >> 12).clamp(1, 16) as u32
}

/// In place of `xmem_pager_free_resource_map(cmds, map)`: the map's chunks
/// go back, but with a page count at +2 (`small_pages`) the last virtual
/// chunk keeps its first `small_pages` slots (as a small page), and the
/// title's loop then walks one chunk fewer from the first.
///
/// # Safety
/// As [`alloc_map`].
pub unsafe fn free_map(map: *mut u8) {
    let t = Locked::take();
    t.apply_pending();
    let before = t.used();
    // SAFETY: the map's header, by the contract.
    let (mut virtuals, physicals, kept) =
        unsafe { (usize::from(map.read()), usize::from(map.add(1).read()), map.add(2).cast::<u16>().read_unaligned()) };
    // SAFETY: the map's chunks.
    let field = |i: usize, f: usize| unsafe { chunk(map, i).add(f).read_unaligned() };
    let mut g = state();
    let Some(st) = g.as_mut() else {
        breach(format_args!("a resource map's release before the arena was opened; nothing is given back"));
        return;
    };
    // The first physical chunk, as the header says.
    let first_physical = virtuals;
    if kept != 0 && virtuals != 0 {
        let i = virtuals - 1;
        let (at, size) = (field(i, 1) as usize, field(i, 2));
        trim(st, &t, at, size, kept);
        virtuals -= 1;
    } else if kept != 0 {
        breach(format_args!("a map with a page count and no virtual chunk; the count is not read"));
    }
    if kept != 0 && physicals != 0 {
        breach(format_args!(
            "a map with a page count and {physicals} physical chunks: the title's release walks its chunks from the \
             first to one before the last, as here"
        ));
    }
    for i in 0..virtuals + physicals {
        let (at, size) = (field(i, 1) as usize, field(i, 2));
        let gpu = i >= first_physical;
        if size < BIG {
            st.unslot(&t, at, slots_for(size), "a map's small chunk");
            add(if gpu { FREED_SLOTS_GPU } else { FREED_SLOTS_CPU }, 1);
            continue;
        }
        let bytes = round64k(size);
        if st.unblock(at, bytes, if gpu { Kind::Gpu } else { Kind::Cpu }, "a map's chunk").is_none() {
            continue;
        }
        t.set_used(t.used().wrapping_sub(bytes));
        add(if gpu { FREED_GPU } else { FREED_CPU }, 1);
        if gpu {
            crate::texevents::unmapped(at, bytes as usize);
        }
    }
    add(MAPS_BACK, 1);
    add(MAPS_BACK_BYTES, before.saturating_sub(t.used()));
}

/// The trim of the chunk at `at`, `size` bytes, to its first `kept` slots
/// (the title's release of a map with a page count): the 64 KiB pages past
/// the kept slots' go back (and leave the title's count), and the kept
/// slots' last page becomes a small page whose slots past them go back.
fn trim(st: &mut State, t: &Locked, at: usize, size: u64, kept: u16) {
    add(TRIMS, 1);
    let keep = (u64::from(kept) << 12).wrapping_add(0xFFFF) & 0x1FFF_0000;
    let gone = (size.wrapping_add(4095) & !0xFFFF).wrapping_sub(keep);
    if size >= BIG {
        let Some(page) = st.page_of(at).filter(|&p| st.address(p) == at) else {
            breach(format_args!("a trim of {at:#x}+{size:#x}, which is no block; nothing is given back"));
            return;
        };
        let Some(b) = st.blocks.get(&page).copied() else {
            breach(format_args!("a trim of {at:#x}+{size:#x}, which is no block; nothing is given back"));
            return;
        };
        if b.order != 0 || gone != 0 {
            // The title's trim writer trims chunks of at most 64 KiB, which
            // are one page.
            breach(format_args!(
                "a trim of {at:#x}+{size:#x} to {kept} slots, a block of {} pages: not a shape the title makes; the \
                 chunk is kept whole",
                1u32 << b.order
            ));
            return;
        }
        if kept & 0xF != 0 {
            st.unslot(t, at + (usize::from(kept) << 12), 16 - u32::from(kept & 0xF), "a trim");
        }
        return;
    }
    // A chunk of slots: the slots past the kept ones go back. Under 61441
    // bytes the title's own arithmetic would also give back a range of
    // pages that is not there (its 64 KiB rounding of the size is 0 and of
    // the kept slots is not).
    if gone != 0 {
        breach(format_args!(
            "a trim of the small chunk {at:#x}+{size:#x} to {kept} slots, which the title's release would mishandle; \
             its slots past those go back"
        ));
    }
    let n = slots_for(size);
    if u32::from(kept) < n {
        st.unslot(t, at + (usize::from(kept) << 12), n - u32::from(kept), "a trim of a small chunk");
    }
}

/// Something the allocator was asked that does not match what it holds:
/// said loudly (the first [`SAID`] of them), counted for the report.
fn breach(what: std::fmt::Arguments) {
    const SAID: u64 = 64;
    let n = BREACHES.fetch_add(1, Relaxed);
    if n < SAID {
        tracing::error!("streamed memory: {what} (an invariant of the allocator broken; {} so far)", n + 1);
    } else if n == SAID {
        tracing::error!("streamed memory: further broken invariants are counted in the report only");
    }
}

// Per-frame counts.
const BLOCKS_CPU: usize = 0;
const BLOCKS_GPU: usize = 1;
const SLOTS_CPU: usize = 2;
const SLOTS_GPU: usize = 3;
const FREED_CPU: usize = 5;
const FREED_GPU: usize = 6;
const FREED_SLOTS_CPU: usize = 7;
const FREED_SLOTS_GPU: usize = 8;
const SMALL_PAGES: usize = 10;
const SMALL_EMPTIED: usize = 11;
const MADE_SMALL: usize = 12;
const TRIMS: usize = 13;
const REFUSED_BUDGET: usize = 14;
const REFUSED_MAPS: usize = 15;
const REFUSED_ROOM: usize = 16;
const RESTED: usize = 21;
const COMMITS: usize = 22;
const DECOMMITS: usize = 23;
/// Nanoseconds in the system's commits and decommits.
const SYSTEM_NS: usize = 24;
/// Asks whether a storage read writes a block ([`State::written`]), and
/// the nanoseconds in them.
const IN_FLIGHT_ASKS: usize = 25;
const IN_FLIGHT_NS: usize = 26;
/// Maps handed out whole and maps given back, and the bytes the title's
/// count moved by for them (the minute line's).
const MAPS_OUT: usize = 27;
const MAPS_OUT_BYTES: usize = 28;
const MAPS_BACK: usize = 29;
const MAPS_BACK_BYTES: usize = 30;
const COUNTS: usize = 31;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static BREACHES: AtomicU64 = AtomicU64::new(0);
/// Bytes of the arena committed now.
static COMMITTED: AtomicU64 = AtomicU64::new(0);

fn add(i: usize, n: u64) {
    FRAME[i].fetch_add(n, Relaxed);
}

/// The frame counts summed since the last minute line, and of that time the
/// milliseconds the title was paused (by the look at every [`line`]).
static MINUTE: crate::minute::Sums<COUNTS> = crate::minute::Sums::new();
static MINUTE_GATE: crate::minute::Gate = crate::minute::Gate::new();
static PAUSED_MS: AtomicU64 = AtomicU64::new(0);
/// When [`minute`] last ran, by `crate::host::now_ms` (0: not yet), and
/// [`LOANS`] at the last minute line.
static LINE_AT: AtomicU64 = AtomicU64::new(0);
static LOANS_SAID: AtomicU64 = AtomicU64::new(0);

/// What a minute line says: the milliseconds it covers, the title's count
/// and budgets now (bytes), and the sums of the time covered.
#[derive(Debug, Clone, Copy, Default)]
struct Minute {
    ms: u64,
    used: u64,
    budget: u64,
    /// The title's own pool budget (the budget where it was not lowered).
    own: u64,
    out: u64,
    out_bytes: u64,
    back: u64,
    back_bytes: u64,
    refused_budget: u64,
    refused_maps: u64,
    refused_room: u64,
    loans: u64,
    paused_ms: u64,
    /// The pool budget's steps up, steps down and back-offs since the start ([`STEPS`]).
    steps: [u64; 3],
}

/// The minute line's text.
fn minute_text(m: &Minute) -> String {
    use crate::minute::{a_second, mb};
    format!(
        "streamed memory, last minute: in use {} MB of budget {} MB (the title's own {} MB), \
         hand-outs {} ({} MB), given back {} ({} MB), refused for the budget {} ({:.1} a second), \
         maps undone {}, refused for room {}, loans {}, paused {} s; budget steps since the start: \
         {} up, {} down, {} back-offs",
        mb(m.used),
        mb(m.budget),
        mb(m.own),
        m.out,
        mb(m.out_bytes),
        m.back,
        mb(m.back_bytes),
        m.refused_budget,
        a_second(m.refused_budget, m.ms),
        m.refused_maps,
        m.refused_room,
        m.loans,
        m.paused_ms / 1000,
        m.steps[0],
        m.steps[1],
        m.steps[2],
    )
}

/// Every build's minute line: the frame counts `raw` join the minute's
/// sums, and once a minute the sums are said at INFO (a release build's log
/// has no other word of what the allocator refused). No lock: the title's
/// counters are read as the frame line reads them.
fn minute(raw: &[u64; COUNTS]) {
    for (i, &n) in raw.iter().enumerate() {
        if n != 0 {
            MINUTE.add(i, n);
        }
    }
    let now = crate::host::now_ms().max(1);
    let before = LINE_AT.swap(now, Relaxed);
    // The time since the last look is paused time if the title is paused now.
    if before != 0 && paused_now() {
        PAUSED_MS.fetch_add(now.saturating_sub(before), Relaxed);
    }
    let Some(ms) = MINUTE_GATE.due(now) else {
        return;
    };
    let s = MINUTE.take();
    let t = title();
    // SAFETY: the title's counters, eight bytes each in its image; read
    // without its lock, for the log.
    let (used, budget) = unsafe {
        (
            (t.used as *const u64).read_volatile(),
            (t.budget as *const u64).read_volatile(),
        )
    };
    let loans = LOANS.load(Relaxed);
    let own = match OWN_BUDGET.load(Relaxed) {
        0 => budget,
        own => own,
    };
    tracing::info!(
        "{}",
        minute_text(&Minute {
            ms,
            used,
            budget,
            own,
            out: s[MAPS_OUT],
            out_bytes: s[MAPS_OUT_BYTES],
            back: s[MAPS_BACK],
            back_bytes: s[MAPS_BACK_BYTES],
            refused_budget: s[REFUSED_BUDGET],
            refused_maps: s[REFUSED_MAPS],
            refused_room: s[REFUSED_ROOM],
            loans: loans.saturating_sub(LOANS_SAID.swap(loans, Relaxed)),
            paused_ms: PAUSED_MS.swap(0, Relaxed),
            steps: [0, 1, 2].map(|i| STEPS[i].load(Relaxed)),
        })
    );
}

/// The allocator's frame line, in every build, beside the line of changes
/// of title memory's mapping (`crate::host`); its counts join the minute
/// line's sums first ([`minute`]).
pub(crate) fn line(frames: f64) {
    if ARENA[1].load(Relaxed) == 0 {
        return;
    }
    let raw: [u64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed));
    minute(&raw);
    let c: [f64; COUNTS] = raw.map(|n| n as f64 / frames);
    // The registry walk and allocator lock below are only for the debug
    // line. Do not stop a title present or streaming worker for a hidden line.
    if !tracing::enabled!(tracing::Level::DEBUG) { return; }
    let (counted, resting) = state().as_ref().map_or((0, 0), |s| (s.counted, s.resting.len()));
    let t = title();
    // SAFETY: the title's counters, eight bytes each in its image; read
    // without its lock, for the log.
    let (used, budget) =
        unsafe { ((t.used as *const u64).read_volatile(), (t.budget as *const u64).read_volatile()) };
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let (textures, texture_bytes, texture_pages) =
        crate::texevents::placed_in(ARENA[0].load(Relaxed) as u64, ARENA[1].load(Relaxed) as u64);
    tracing::debug!(
        "streamed memory per frame (the layer's allocator): handed out {:.1} CPU blocks, {:.1} GPU blocks, {:.1} CPU \
         slot runs, {:.1} GPU slot runs ({:.1} new small pages); given back {:.1} CPU blocks, {:.1} GPU blocks, \
         {:.1} CPU slot runs, {:.1} GPU slot runs ({:.1} small pages emptied, {:.2} trims, {:.2} blocks made small \
         pages); refused {:.2} for the budget, {:.2} maps undone, {:.2} for room in the arena; blocks given back \
         under a read {:.2} (resting now {}); now in use {:.1} MB by its count, {:.1} MB by the title's \
         (g_mem_stream_pool_used, budget {:.1} MB), arena committed {:.1} MB ({:.1} commits and {:.1} decommits a \
         frame, {:.3} ms in them); {:.1} asks whether a storage read writes a block, {:.3} ms in them; \
         textures placed in it now {} of \
         {:.1} MB, {:.1} MB of that on pages that hold nothing else; loaded textures' pages given up to the system \
         since the start {:.1} MB; broken invariants since the start {}",
        c[BLOCKS_CPU],
        c[BLOCKS_GPU],
        c[SLOTS_CPU],
        c[SLOTS_GPU],
        c[SMALL_PAGES],
        c[FREED_CPU],
        c[FREED_GPU],
        c[FREED_SLOTS_CPU],
        c[FREED_SLOTS_GPU],
        c[SMALL_EMPTIED],
        c[TRIMS],
        c[MADE_SMALL],
        c[REFUSED_BUDGET],
        c[REFUSED_MAPS],
        c[REFUSED_ROOM],
        c[RESTED],
        resting,
        mb(counted),
        mb(used),
        mb(budget),
        mb(COMMITTED.load(Relaxed)),
        c[COMMITS],
        c[DECOMMITS],
        c[SYSTEM_NS] / 1e6,
        c[IN_FLIGHT_ASKS],
        c[IN_FLIGHT_NS] / 1e6,
        textures,
        mb(texture_bytes),
        mb(texture_pages),
        mb(crate::mips::given_up_bytes()),
        BREACHES.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_stream_budget_only_lowers_small_cards_without_an_asked_budget() {
        const MIB: u64 = 1 << 20;
        // An asked-for budget always stands, whatever the card.
        assert_eq!(auto_stream_budget(2000 * MIB, 8 << 30, 8 << 30), 2000 * MIB);
        assert_eq!(auto_stream_budget(2000 * MIB, 16 << 30, 16 << 30), 2000 * MIB);
        // No ask: a third of the smaller of process budget and the adapter's
        // physical memory, gated on the physical size being under 10 GiB.
        assert_eq!(auto_stream_budget(0, 8 << 30, 8 << 30), ((8 << 30) / 3) & !0xFFFF);
        assert_eq!(auto_stream_budget(0, 6 << 30, 8 << 30), 2 << 30);
        // A larger adapter whose process budget currently sits below the
        // gate (pressure, or a low --card-budget) is not a small card.
        assert_eq!(auto_stream_budget(0, 8 << 30, 16 << 30), 0);
        assert_eq!(auto_stream_budget(0, 4 << 30, 16 << 30), 0);
        // At and above the physical gate, and with either figure unknown,
        // nothing is asked for.
        assert_eq!(auto_stream_budget(0, 10 << 30, 10 << 30), 0);
        assert_eq!(auto_stream_budget(0, 16 << 30, 16 << 30), 0);
        assert_eq!(auto_stream_budget(0, 0, 0), 0);
        assert_eq!(auto_stream_budget(0, 8 << 30, 0), 0);
    }

    #[test]
    fn the_minute_line_says_megabytes_counts_and_the_refusal_rate() {
        let text = minute_text(&Minute {
            ms: 60_000,
            used: 2394 * MIB,
            budget: 2396 * MIB,
            own: 3977 * MIB,
            out: 1200,
            out_bytes: 300 * MIB,
            back: 1100,
            back_bytes: 290 * MIB,
            refused_budget: 90,
            refused_maps: 2,
            refused_room: 1,
            loans: 7,
            paused_ms: 12_999,
            steps: [4, 1, 2],
        });
        assert_eq!(
            text,
            "streamed memory, last minute: in use 2394 MB of budget 2396 MB (the title's own 3977 \
             MB), hand-outs 1200 (300 MB), given back 1100 (290 MB), refused for the budget 90 \
             (1.5 a second), maps undone 2, refused for room 1, loans 7, paused 12 s; budget steps \
             since the start: 4 up, 1 down, 2 back-offs"
        );
    }

    const MIB: u64 = 1 << 20;
    const START: u64 = 2396 * MIB;
    const OWN: u64 = 3977 * MIB;

    /// A stepper as on a card of 8 GB: the start a third of the card's budget, no cap under the
    /// title's own.
    fn fresh() -> Stepper {
        Stepper {
            start: START,
            own: OWN,
            cap: OWN,
            ..Stepper::default()
        }
    }

    /// A stepper whose world has run long enough for a step up.
    fn settled() -> Stepper {
        Stepper {
            world: SETTLE_LOOKS,
            ..fresh()
        }
    }

    /// The card with `room` bytes free beside what is no cache, when nothing is kept and no heap
    /// has free space.
    fn card_with_room(room: u64) -> Option<Card> {
        let (target, reserve) = (6738 * MIB, 449 * MIB);
        Some(Card {
            target,
            reserve,
            used: target - reserve - room,
        })
    }

    /// A look at which a step up from `budget` is wanted: the world runs, the title was refused,
    /// the pool is full and the card has room (1089 MiB, most of it kept textures).
    fn wanting(budget: u64) -> Look {
        Look {
            budget,
            used: budget - MIB,
            card: Some(Card {
                target: 6738 * MIB,
                reserve: 449 * MIB,
                used: 6200 * MIB,
            }),
            kept: 900 * MIB,
            heap_free: 100 * MIB,
            refused: 12,
            paused: false,
            world: true,
        }
    }

    /// The decisions of `n` looks at `l`.
    fn looks(s: &mut Stepper, l: &Look, n: u32) -> Vec<Decision> {
        (0..n).map(|_| next_budget(s, l)).collect()
    }

    fn all_hold(decisions: &[Decision]) -> bool {
        decisions.iter().all(|&d| d == Decision::Hold)
    }

    #[test]
    fn a_step_up_needs_a_settled_world_and_three_wanted_looks_in_a_row() {
        let mut s = fresh();
        let l = wanting(START);
        // The world must run for SETTLE_LOOKS, then the step must be wanted at STEP_UP_LOOKS looks
        // in a row.
        let before = SETTLE_LOOKS + STEP_UP_LOOKS - 2;
        assert!(all_hold(&looks(&mut s, &l, before)));
        assert_eq!(next_budget(&mut s, &l), Decision::Up(START + STEP));
        // The next step counts its looks from the start again, at the budget as it is then.
        let l = wanting(START + STEP);
        assert!(all_hold(&looks(&mut s, &l, STEP_UP_LOOKS - 1)));
        assert_eq!(next_budget(&mut s, &l), Decision::Up(START + 2 * STEP));
    }

    #[test]
    fn a_run_of_wanted_looks_that_breaks_starts_again() {
        let mut s = settled();
        let l = wanting(START);
        assert!(all_hold(&looks(&mut s, &l, STEP_UP_LOOKS - 1)));
        // One look with no refusal between.
        assert_eq!(
            next_budget(&mut s, &Look { refused: 0, ..l }),
            Decision::Hold
        );
        assert!(all_hold(&looks(&mut s, &l, STEP_UP_LOOKS - 1)));
        assert_eq!(next_budget(&mut s, &l), Decision::Up(START + STEP));
    }

    #[test]
    fn no_step_up_without_refusals() {
        let mut s = settled();
        assert!(all_hold(&looks(
            &mut s,
            &Look {
                refused: 0,
                ..wanting(START)
            },
            20
        )));
    }

    #[test]
    fn no_step_up_while_the_pool_is_not_full() {
        // The card's cost of the step before is in the system's count only once the pool is full
        // again.
        let mut s = settled();
        let l = Look {
            used: START - STEP - PAGE as u64,
            ..wanting(START)
        };
        assert!(all_hold(&looks(&mut s, &l, 20)));
        // Full to within a step: stepped.
        let l = Look {
            used: START - STEP,
            ..l
        };
        assert_eq!(
            looks(&mut s, &l, STEP_UP_LOOKS).last(),
            Some(&Decision::Up(START + STEP))
        );
    }

    #[test]
    fn no_step_up_without_room_on_the_card_for_the_step_and_the_margin() {
        let bare = Look {
            kept: 0,
            heap_free: 0,
            ..wanting(START)
        };
        let mut s = settled();
        let l = Look {
            card: card_with_room(STEP + STEP_MARGIN - 1),
            ..bare
        };
        assert!(all_hold(&looks(&mut s, &l, 20)));
        // The system reports no figures: nothing says there is room.
        assert!(all_hold(&looks(&mut s, &Look { card: None, ..bare }, 20)));
        // Just the step and the margin: stepped.
        let l = Look {
            card: card_with_room(STEP + STEP_MARGIN),
            ..bare
        };
        assert_eq!(
            looks(&mut s, &l, STEP_UP_LOOKS).last(),
            Some(&Decision::Up(START + STEP))
        );
    }

    #[test]
    fn the_room_is_what_is_under_the_target_and_its_reserve_once_the_cache_is_dropped() {
        let card = Some(Card {
            target: 6738 * MIB,
            reserve: 449 * MIB,
            used: 6500 * MIB,
        });
        let l = Look {
            card,
            kept: 0,
            heap_free: 0,
            ..wanting(START)
        };
        // 6500 in use is past the 6289 under the reserve: no room, and no underflow.
        assert_eq!(l.room(), Some(0));
        // Kept textures and the heaps' free space are the layer's to drop or to fill.
        assert_eq!(
            Look {
                kept: 600 * MIB,
                ..l
            }
            .room(),
            Some(389 * MIB)
        );
        assert_eq!(
            Look {
                kept: 600 * MIB,
                heap_free: 100 * MIB,
                ..l
            }
            .room(),
            Some(489 * MIB)
        );
        // More kept than in use (two counts read apart) does not underflow.
        assert_eq!(
            Look {
                kept: 7000 * MIB,
                ..l
            }
            .room(),
            Some(6289 * MIB)
        );
        assert_eq!(Look { card: None, ..l }.room(), None);
    }

    #[test]
    fn never_above_the_title_own_budget_or_the_cap() {
        // A step that would pass the title's own budget is not made.
        let mut s = settled();
        assert!(all_hold(&looks(
            &mut s,
            &wanting(OWN - STEP + PAGE as u64),
            20
        )));
        // One that ends at it is.
        let mut s = Stepper {
            own: START + 3 * STEP,
            cap: u64::MAX,
            ..settled()
        };
        assert_eq!(
            looks(&mut s, &wanting(START + 2 * STEP), STEP_UP_LOOKS).last(),
            Some(&Decision::Up(START + 3 * STEP))
        );
        assert!(all_hold(&looks(&mut s, &wanting(START + 3 * STEP), 20)));
        // The cap of the switch, under the title's own.
        let mut s = Stepper {
            cap: START + STEP,
            ..settled()
        };
        assert_eq!(
            looks(&mut s, &wanting(START), STEP_UP_LOOKS).last(),
            Some(&Decision::Up(START + STEP))
        );
        assert!(all_hold(&looks(&mut s, &wanting(START + STEP), 20)));
        // A cap under the start: no step at all.
        let mut s = Stepper {
            cap: START - STEP,
            ..settled()
        };
        assert!(all_hold(&looks(&mut s, &wanting(START), 20)));
    }

    #[test]
    fn a_pause_or_a_world_with_no_player_holds_and_starts_the_settle_again() {
        for (paused, world) in [(true, false), (false, false), (true, true)] {
            let mut s = settled();
            let l = wanting(START);
            assert!(all_hold(&looks(&mut s, &l, STEP_UP_LOOKS - 1)));
            assert_eq!(
                next_budget(&mut s, &Look { paused, world, ..l }),
                Decision::Hold
            );
            assert_eq!((s.world, s.wanted), (0, 0));
            // The world settles anew before the next step.
            assert!(all_hold(&looks(
                &mut s,
                &l,
                SETTLE_LOOKS + STEP_UP_LOOKS - 2
            )));
            assert_eq!(next_budget(&mut s, &l), Decision::Up(START + STEP));
        }
    }

    #[test]
    fn the_card_over_its_target_with_nothing_kept_backs_off() {
        let over = |budget: u64| Look {
            card: Some(Card {
                target: 6738 * MIB,
                reserve: 449 * MIB,
                used: 6739 * MIB,
            }),
            kept: 0,
            heap_free: 0,
            ..wanting(budget)
        };
        // At the start budget: the steps up stop for BACK_OFF_LOOKS, and nothing is owed (there is
        // no step to give back).
        let mut s = settled();
        assert!(all_hold(&looks(&mut s, &over(START), OVER_LOOKS - 1)));
        assert_eq!((s.hold, s.owed), (0, false));
        assert_eq!(next_budget(&mut s, &over(START)), Decision::Hold);
        assert_eq!((s.hold, s.owed), (BACK_OFF_LOOKS, false));
        // The card has room again at once: still no step until the hold is over.
        let l = wanting(START);
        assert!(all_hold(&looks(
            &mut s,
            &l,
            BACK_OFF_LOOKS + STEP_UP_LOOKS - 2
        )));
        assert_eq!(next_budget(&mut s, &l), Decision::Up(START + STEP));

        // Above the start: a step down is owed too, and the world still gets no step down.
        let mut s = settled();
        assert!(all_hold(&looks(
            &mut s,
            &over(START + 2 * STEP),
            OVER_LOOKS
        )));
        assert_eq!((s.hold, s.owed), (BACK_OFF_LOOKS, true));

        // Over the target with textures still kept is the cache's to settle (`crate::mips` drops
        // them): no back-off.
        let mut s = settled();
        let kept = Look {
            kept: 300 * MIB,
            ..over(START + 2 * STEP)
        };
        assert!(all_hold(&looks(&mut s, &kept, 4 * OVER_LOOKS)));
        assert_eq!((s.hold, s.owed, s.over), (0, false, 0));
        // And a look under the target between starts the count again.
        let mut s = settled();
        assert!(all_hold(&looks(&mut s, &over(START), OVER_LOOKS - 1)));
        assert_eq!(
            next_budget(
                &mut s,
                &Look {
                    refused: 0,
                    ..wanting(START)
                }
            ),
            Decision::Hold
        );
        assert!(all_hold(&looks(&mut s, &over(START), OVER_LOOKS - 1)));
        assert_eq!(s.hold, 0);
    }

    #[test]
    fn a_step_down_is_made_only_in_a_pause_and_only_when_owed() {
        let budget = START + 2 * STEP;
        // Owed while the world runs: never down there, and no step up either, however long.
        let mut s = Stepper {
            owed: true,
            ..settled()
        };
        assert!(all_hold(&looks(&mut s, &wanting(budget), 200)));
        assert!(s.owed);
        // Before the world (no player, no pause): not down either.
        assert_eq!(
            next_budget(
                &mut s,
                &Look {
                    world: false,
                    ..wanting(budget)
                }
            ),
            Decision::Hold
        );
        assert!(s.owed);
        // In a pause: one step, once.
        let paused = Look {
            paused: true,
            world: false,
            ..wanting(budget)
        };
        assert_eq!(next_budget(&mut s, &paused), Decision::Down(START + STEP));
        assert!(!s.owed);
        assert!(all_hold(&looks(
            &mut s,
            &Look {
                budget: START + STEP,
                ..paused
            },
            20
        )));
        // A pause with nothing owed changes nothing.
        let mut s = settled();
        assert!(all_hold(&looks(&mut s, &paused, 20)));
    }

    #[test]
    fn a_step_down_never_goes_below_the_start() {
        let paused = |budget: u64| Look {
            paused: true,
            world: false,
            ..wanting(budget)
        };
        let mut s = Stepper {
            owed: true,
            ..settled()
        };
        assert_eq!(
            next_budget(&mut s, &paused(START + STEP / 2)),
            Decision::Down(START)
        );
        // At the start there is nothing to give back; what was owed is forgotten.
        let mut s = Stepper {
            owed: true,
            ..settled()
        };
        assert_eq!(next_budget(&mut s, &paused(START)), Decision::Hold);
        assert!(!s.owed);
    }

    #[test]
    fn every_budget_stepped_to_is_a_multiple_of_64_kib_between_the_start_and_the_title_own() {
        let mut s = settled();
        let (mut budget, mut steps) = (START, 0);
        for _ in 0..1000 {
            if let Decision::Up(to) = next_budget(&mut s, &wanting(budget)) {
                assert_eq!(to, budget + STEP);
                assert_eq!(to % PAGE as u64, 0);
                assert!(to > START && to <= OWN);
                (budget, steps) = (to, steps + 1);
            }
        }
        // 2396 MB to 3977 MB in steps of 64 MB: 24 whole steps, and the rest is not taken.
        assert_eq!((steps, budget), (24, START + 24 * STEP));
    }

    #[test]
    fn category_budgets_follow_the_pool_in_its_ratio_and_small_ones_stay() {
        // The session of 2026-12-23: 1029.0 MB to 619.9 MB under 2396 of 3977 MB.
        assert_eq!(category_budget(1029 * MIB, OWN, START), 9918 << 16);
        // 32 MiB or less: the title's own, whatever the pool.
        for small in [0, MIB, 8 * MIB, 16 * MIB, 32 * MIB] {
            assert_eq!(category_budget(small, OWN, START), small);
            assert_eq!(category_budget(small, OWN, START + 5 * STEP), small);
        }
        // A step up raises a large category, to a multiple of 64 KiB, never past the title's own.
        let mut last = category_budget(100 * MIB, OWN, START);
        let mut pool = START;
        while pool + STEP <= OWN {
            pool += STEP;
            let c = category_budget(100 * MIB, OWN, pool);
            assert!(c > last && c <= 100 * MIB && c.is_multiple_of(PAGE as u64));
            last = c;
        }
        assert_eq!(category_budget(100 * MIB, OWN, OWN), 100 * MIB);
        assert_eq!(category_budget(100 * MIB, OWN, OWN + STEP), 100 * MIB);
        // No pool budget of the title's known: the title's category stands.
        assert_eq!(category_budget(100 * MIB, 0, START), 100 * MIB);
    }

    #[test]
    fn the_switches_of_the_adaptive_budget() {
        // On unless it is 0.
        assert!(adapt_on(None));
        assert!(adapt_on(Some("1")));
        assert!(adapt_on(Some("")));
        assert!(!adapt_on(Some("0")));
        assert!(!adapt_on(Some(" 0 ")));
        // The most: megabytes, never above the title's own; unset or unreadable is the title's own.
        assert_eq!(step_cap(None, OWN), OWN);
        assert_eq!(step_cap(Some("lots"), OWN), OWN);
        assert_eq!(step_cap(Some("-1"), OWN), OWN);
        assert_eq!(step_cap(Some(" 3000 "), OWN), 3000 * MIB);
        assert_eq!(step_cap(Some("9999"), OWN), OWN);
        assert_eq!(step_cap(Some("18446744073709551615"), OWN), OWN);
        // 0 holds the budget at its start: no step fits under it.
        assert_eq!(step_cap(Some("0"), OWN), 0);
    }
}
