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
use std::sync::atomic::{
    AtomicU64, AtomicUsize,
    Ordering::{Relaxed, SeqCst},
};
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
    /// The use of each category, [`CATEGORIES`] counts of eight bytes each,
    /// which the title compares with its budget.
    pub category_use: usize,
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
/// What a hand-out may pass the lowered pool budget by while the title is paused
/// ([`Locked::refuses`]): all there is up to the title's own budget ([`loan_limit`] stops there),
/// unless `SIMONE_STREAM_PAUSE_LOAN_MB` names another ([`pause_loan`]). It was 384 MiB. What was
/// seen (2026-12-25): a save page that stayed blank stood at 2,779 MB of the 2,780 MB it was lent
/// up to and was refused 6.3 million times in its first 9 s, after five minutes of a starved
/// world. That the loan's end made it blank is not confirmed: at another place the same page
/// needed 190 to 220 MB past the budget, and with no loan at all (9.5 million refusals in the
/// pause) it still opened within 3 s. So the larger loan is a safety measure, not a proven fix.
static LOAN: AtomicU64 = AtomicU64::new(u64::MAX);
/// Hand-outs lent past the budget while paused, and whether a pause is lending now (for its two log lines).
static LOANS: AtomicU64 = AtomicU64::new(0);
static LENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The pool's use at the first hand-out past the budget of the pause that runs; 0: no pause, or
/// none yet ([`Locked::refuses`], [`loan_limit`]). Written under the title's lock.
static PAUSE_BASE: AtomicU64 = AtomicU64::new(0);
/// Whether a pause whose pool stands at its limit has the limit raised ([`pause_raise_on`]); set
/// once by [`lower_budget`].
static PAUSE_RAISE_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// What the pause that runs lends past [`LOAN`] because the title stood refused at its limit
/// ([`PauseWatch::look`], written at the stepper's look); 0: nothing, and after the pause.
static PAUSE_RAISE: AtomicU64 = AtomicU64::new(0);
/// The most the end of a pause may put the pool budget up to ([`fed_most`], written at every
/// look of the stepper); 0: nothing ([`Locked::cover_pause_end`]).
static FED_MOST: AtomicU64 = AtomicU64::new(0);
/// Whether the last hand-out or release found the title paused ([`Locked::cover_pause_end`]).
/// Written under the title's lock.
static WAS_PAUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether the shed is on ([`shed_on`]); set once by [`lower_budget`] when the budget is stepped.
static SHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether a pause has budgets of its own ([`pause_budgets_on`]); set once by [`lower_budget`]
/// when it lowered the title's.
static PAUSE_BUDGETS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The pool budget the layer decided, while the title's globals hold a pause's budgets in its
/// place ([`Locked::pause_budgets`]); 0: the globals hold the decided ones. Written under the
/// title's lock.
static PAUSE_DECIDED: AtomicU64 = AtomicU64::new(0);
/// When [`PAUSED`] was last asked by [`Locked::refuses`], in milliseconds from [`LOOKED_FROM`]: at most every
/// 200 ms (it walks the title's HUD table), the answer kept between.
static LOOKED: AtomicU64 = AtomicU64::new(0);
static LOOKED_PAUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static LOOKED_FROM: OnceLock<std::time::Instant> = OnceLock::new();

/// Whether the title is paused now ([`PAUSED`], asked at most every 200 ms).
pub(crate) fn paused_now() -> bool {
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

/// Whether the world runs now ([`WORLD`]); false where the question is not registered.
pub(crate) fn world_runs() -> bool {
    WORLD.get().is_some_and(|world| world())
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
    let pause_switch = std::env::var("SIMONE_STREAM_PAUSE_CATEGORIES").ok();
    let pause_budgets = pause_budgets_on(pause_switch.as_deref(), test_cut_asked().is_some());
    PAUSE_BUDGETS.store(pause_budgets, Relaxed);
    let mb = |i: usize| categories.iter().map(|c| format!("{:.1}", c[i] as f64 / 1048576.0)).collect::<Vec<_>>().join(", ");
    tracing::info!(
        "streamed memory: the title's pool budget lowered from {} MB to {} MB ({}), its category budgets from {} MB to {} MB          ({protected} of 32 MiB or less kept)",
        own >> 20,
        asked >> 20,
        source,
        mb(0),
        mb(1)
    );
    tracing::info!(
        "streamed memory: {}",
        if pause_budgets {
            "while the title is paused its pool budget is what the pause lends up to and its \
             category budgets are its own, and the lowered ones come back when the pause ends \
             (SIMONE_STREAM_PAUSE_CATEGORIES=0: the lowered budgets stay in a pause)"
        } else if test_cut_asked().is_some() {
            "the lowered budgets stay in a pause (a test cut is asked for, \
             SIMONE_TEST_PAUSE_BUDGET_CUT_MB)"
        } else {
            "the lowered budgets stay in a pause (SIMONE_STREAM_PAUSE_CATEGORIES=0)"
        }
    );
    let named = pause_loan(std::env::var("SIMONE_STREAM_PAUSE_LOAN_MB").ok().as_deref());
    LOAN.store(named.unwrap_or(own), Relaxed);
    match named {
        Some(loan) => tracing::info!(
            "streamed memory: a pause lends {} MB past the pool budget, never past the title's \
             own {} MB (SIMONE_STREAM_PAUSE_LOAN_MB; all up to the title's own without it)",
            loan >> 20,
            own >> 20
        ),
        None => tracing::info!(
            "streamed memory: a pause lends past the pool budget up to the title's own {} MB \
             (SIMONE_STREAM_PAUSE_LOAN_MB=<n> lends n MB; 384 is the loan before)",
            own >> 20
        ),
    }
    let raise = pause_raise_on(std::env::var("SIMONE_STREAM_PAUSE_RAISE").ok().as_deref());
    PAUSE_RAISE_ON.store(raise, Relaxed);
    tracing::info!(
        "streamed memory: a pause in which the title is refused at {} looks in a row (one a \
         second) with its pool at the pause's limit has a warning in the log, one for each \
         pause; {}",
        PAUSE_STUCK_LOOKS,
        if raise {
            format!(
                "the limit then goes up by {} MB at each second with a refusal, to at most the \
                 title's own {} MB (SIMONE_STREAM_PAUSE_RAISE=0: the limit stays)",
                STEP >> 20,
                own >> 20
            )
        } else {
            "the limit stays (SIMONE_STREAM_PAUSE_RAISE=0)".to_owned()
        }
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
    let shed = shed_on(std::env::var("SIMONE_STREAM_BUDGET_SHED").ok().as_deref());
    let margin = step_margin(
        std::env::var("SIMONE_STREAM_BUDGET_MARGIN_MB")
            .ok()
            .as_deref(),
        shed,
    );
    let starve = starve_on(
        std::env::var("SIMONE_STREAM_BUDGET_STARVE").ok().as_deref(),
        shed,
    );
    let fed = pause_cover_on(
        std::env::var("SIMONE_STREAM_PAUSE_COVER").ok().as_deref(),
        starve,
    );
    *stepper() = Some(Stepper {
        start: asked,
        own,
        cap,
        margin,
        shed,
        starve,
        fed,
        ..Stepper::default()
    });
    SHED.store(shed, Relaxed);
    ADAPT.store(true, Relaxed);
    tracing::info!(
        "streamed memory: the pool budget follows the card's free memory: steps of {} MB up from \
         {} MB to at most {} MB while the title is refused and the card has room \
         (SIMONE_STREAM_BUDGET_ADAPT=0 holds it; SIMONE_STREAM_BUDGET_MAX_MB sets the most); a \
         step up leaves {} MB of room (SIMONE_STREAM_BUDGET_MARGIN_MB); {}",
        STEP >> 20,
        asked >> 20,
        cap.min(own) >> 20,
        margin >> 20,
        if shed {
            "a step is given back while the world runs when the card is over its target, none \
             in a pause (SIMONE_STREAM_BUDGET_SHED=0: only in a pause, as before)"
        } else {
            "a step is given back only in a pause (SIMONE_STREAM_BUDGET_SHED=0)"
        }
    );
    if starve {
        tracing::info!(
            "streamed memory: a title that stays starved (refused with the pool full at {} of {} \
             s and {} times a second or more over them, or its pool turned over: {} hand-outs \
             or more in {} s, the pool within {} MB of its budget at {} of them and refused at \
             {} of those) gets a step up also with the card over its target: while the card's \
             use without the free space in its texture heaps leaves {} MB under the system's \
             budget, and to at most {} MB ({} MB past the start) where it does not; a step is \
             given back only when the title leaves it unused and is not starved, and a pool \
             over its budget is covered once its use stops falling \
             (SIMONE_STREAM_BUDGET_STARVE=0: the rules before)",
            STARVED_LOOKS,
            STARVED_WINDOW,
            STARVED_RATE,
            THRASH_HANDED,
            STARVED_WINDOW,
            THRASH_NEAR >> 20,
            STARVED_LOOKS,
            THRASH_REFUSED_LOOKS,
            (STARVE_MARGIN + STEP) >> 20,
            (asked.saturating_add(STARVE_OVER).min(cap.min(own))) >> 20,
            STARVE_OVER >> 20
        );
    } else if shed {
        tracing::info!(
            "streamed memory: a starved title gets no step of its own \
             (SIMONE_STREAM_BUDGET_STARVE=0)"
        );
    }
    if fed {
        tracing::info!(
            "streamed memory: the end of a pause puts the pool budget up to the first step of \
             {} MB that covers the pool's use, so that the title is not refused everything \
             until it gave back what the pause lent it: as far as the card's use leaves room \
             under the system's budget less {} MB, and to at most {} MB ({} MB past the start) \
             where it leaves none; the rest of a use above that is covered once it stops \
             falling, and a step comes down again only when the title leaves it unused \
             (SIMONE_STREAM_PAUSE_COVER=0: the budget stays, and the title gives the loan back)",
            STEP >> 20,
            STARVE_MARGIN >> 20,
            (asked.saturating_add(STARVE_OVER).min(cap.min(own))) >> 20,
            STARVE_OVER >> 20
        );
    } else if starve {
        tracing::info!(
            "streamed memory: the end of a pause leaves the pool budget as it is \
             (SIMONE_STREAM_PAUSE_COVER=0)"
        );
    }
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
// A card found over its target with nothing kept stops the steps up for a while, and one step is
// given back. With the shed ([`shed_on`], the default) it is given back while the world runs, a
// step at a time with a rest between, never below the start: the title then retries refused loads
// as it does at the start budget all the time (`crate::cardmem`'s module comment). Before the shed
// a step went back only in a pause: a session of 2 h 48 min stood over the target for 151 of 167
// minutes, and its last pause took four steps in 34 s, which left the budget 166 MB under the
// pool's use; in that pause no menu came up and the player saw a grey picture (2026-12-24). That
// those steps were the cause is not shown: a test that put the budgets 1,000 MB under the use at
// the start of a pause had the menu up in a second while the pool lent, and the title came down
// to what its scene cannot do without (2,339 MB where it stood) and no further, in the pause and
// in the world after it. What the tests do show is that a title holds a floor it does not evict
// under, so a budget stepped under that floor leaves it refused for everything with nothing
// gained. So: no step goes back in a pause, a step goes back in the world only while the title is
// at or under the budget, a step it does not come under is put back, and a pause that begins
// before it came under one puts it back at once ([`next_budget`], [`Locked::cover_pause`]).
//
// Those rules left a title starved (2026-12-25, a session of seven and a half hours on the same
// card). The card stood over its target by the system's count for 286 of 444 minutes, and by 45
// of them once the free space inside the streamed textures' heaps (650 to 910 MB, on the card
// and taken by nothing) is taken off. The shed took four steps to the start budget in a minute;
// the card's use stayed where it was (7,385 to 7,400 MB at 2,396 MB, 7,370 to 7,405 MB at 2,652
// MB), because what the title evicts leaves free space in heaps that do not go back. The last of
// the four put the budget 63 MB under a pool that was full, the scene then needed more, and for
// five minutes the title was refused 57,000 to 381,000 times a second with the pool at its
// budget: the player could not use what the house offers, and the page of the pause that
// followed stayed blank. No rule raised the budget: a step up needs the room and the margin
// under the target, and the card was over it. Every raise of that session after its first hour
// was a pause's use covered, each given back 900 s later.
//
// So, with the starve rule ([`starve_on`], the default; it needs the shed):
// - The heaps' free space is no use of the card where the stepper asks whether the card is over
//   its target.
// - A step is given back only when the title leaves it unused (the pool a step or more under its
//   budget) and is not starved.
// - A title that stays starved ([`Stepper::starved_now`]) gets a step up, also with the card
//   over its target: while the card's use that is no cache and no free heap space is
//   [`STARVE_MARGIN`] and a step under the system's budget, and where it is not, to at most
//   [`STARVE_OVER`] past the start budget. No step is given back for [`SHED_STUCK_REST_LOOKS`]
//   after it.
// - A pool over its budget (a pause's loan in the world) is covered once its use stops falling,
//   not while the title still evicts: a loan up to the title's own budget would stand on the
//   card otherwise.
// Refusals at such a rate do not prove a wrong picture: a stand right after a load had 120,000
// to 127,000 a second with the pool at the start budget and its pictures were right (it read 13
// to 15 GB a minute from the disk for them). So the step for a starved title is bounded by the
// card, and it is one step for each time the title is found starved anew.
//
// The end of a pause ([`pause_cover_on`], the default; it needs the starve rule). In that
// session the starved world had a pause of 4 s at 21:26:08 that lent 140 MB past a budget of
// 2,396 MB. The pause ended with the pool at 2,536 MB, the title's budget global fell back to
// 2,396 MB, and the title came down those 140 MB in under 6 s. From then on
// its world had a quarter of its draws, no voice played and no autosave followed a fade; the
// pause two minutes later had the blank page. That the 140 MB were what the scene missed is by
// the times only. The rules above leave this as it was: a pool over its budget is covered once
// its use stops falling, and a title that gives a loan back is left to (the unit test
// `the_rules_before_leave_the_budget_under_the_use_at_the_end_of_a_pause` replays it). So
// the first hand-out or release after a pause puts the budget up to the first step that covers
// the use, before the title's globals get the decided budget again
// ([`Locked::cover_pause_end`], [`pause_end_cover`]). The bounds are those of a starved title
// ([`fed_most`]): the pool may come to what the card's spare allows ([`Look::spare`], measured
// with the loan on the card), and without spare to [`STARVE_OVER`] past the start.
//
// This is so whether the world before the pause was starved or not. A run of 2026-12-26 with a
// fixed budget of 1,800 MB (no stepper, so nothing covered) came out of a load's pause with
// 2,458 MB in use: the title came down to 2,094 MB in 10 s, and in the minute after that to
// 1,984 MB, with no hand-out at all, 1,439 maps given back (110 MB) and 63 million refusals
// (1,045,927 a second). A title over its budget does not come under it by itself, and
// gets nothing meanwhile. With the stepper the rules above cover such a pool after
// [`SHED_STUCK_LOOKS`] to [`SHED_OVER_LOOKS`] looks; the cover at the pause's end leaves out
// those seconds where the card holds the use. Where it does not (no spare, and the use more
// than [`STARVE_OVER`] past the start), the budget goes as far as that, the title is refused
// and gives back, and the rules above cover what is left once its use stops falling: that
// cover has no bound of the card's, because a pool over its budget is worse than a card over
// its target. The budget comes down again only by the shed: a step at a time, while the card
// is over its target and the title leaves the step unused ([`next_budget`]).
//
// The decision ([`next_budget`]) is made once a second on the submitting thread ([`budget_step`]),
// from figures that thread already reads; the budgets are written under the title's lock at the
// next hand-out or release ([`Locked::apply_pending`]), which hold it anyway. The title reads the
// pool's budget and, through a getter, the category budgets from its globals at every use (none is
// copied at its init), so both take effect at once.

/// One step of the pool budget.
const STEP: u64 = 64 << 20;
/// The room on the card a step up must leave beside itself ([`Look::room`]), unless
/// `SIMONE_STREAM_BUDGET_MARGIN_MB` names another. A session of 2 h 48 min on a card of 8 GB
/// stepped up to within 266 MiB (the margin was 256 MiB then); what the title's frame cannot do
/// without then grew by some 500 MiB, and the card stood over its target for 151 of 167 minutes.
const STEP_MARGIN: u64 = 512 << 20;
/// The margin before the shed existed (`SIMONE_STREAM_BUDGET_SHED=0` with no margin named).
const STEP_MARGIN_OLD: u64 = 256 << 20;
/// Kept textures under this are no cache to speak of: the card over its target with less kept is
/// over it for what the title and the layer need ([`next_budget`], with the shed).
const KEPT_NOTHING: u64 = STEP;
/// With the shed: the looks with no step up after a step was given back, the looks between two
/// steps given back (the title evicts under the lower budget and the system's count follows), and
/// the looks the world must have run before one is given back (a pause's loan is evicted first).
const SHED_HOLD_LOOKS: u32 = 300;
const SHED_REST_LOOKS: u32 = 20;
const SHED_SETTLE_LOOKS: u32 = 10;
/// With the shed: the looks with the world running that the pool's use may stay over the budget
/// (after a step given back, a pause's loan, or anything else) before the budget is put up to
/// cover it, and the looks no step is given back after that. The title comes under its budget
/// within 2 s of the world after a load that was lent 198 MB (2026-12-25), and evicts what it can
/// within 6 s of a budget far under its use; what it still holds then, it keeps.
const SHED_STUCK_LOOKS: u32 = 6;
const SHED_STUCK_REST_LOOKS: u32 = 900;
/// The most of the pool's use over the budget that a pause's loan starts from ([`loan_limit`]).
const LOAN_BASE_OVER: u64 = 4 * STEP;
/// The looks in a row (one a second) at which a step up must be wanted before it is made.
const STEP_UP_LOOKS: u32 = 3;
/// The looks in a row with the card over its target and nothing kept at which the stepper backs
/// off, and the looks it then makes no step up.
const OVER_LOOKS: u32 = 5;
const BACK_OFF_LOOKS: u32 = 60;
/// The looks in a row with the world running before a step up: after the start, a load, a menu or a
/// pause. It was 30, for the card's use that still moves then (the loan's eviction, the world's
/// own memory), and the first step came 32 s into the world: at a stand the start budget of a card
/// of 8 GB (2,396 MB) is some 40 MB under what the title holds with room (2,436 MB), and for that
/// time the title was refused 5,900 to 86,700 times a second and read 14 to 41 MB a second from
/// the disk (none refused and 3.4 MB a second with room; 2026-12-25). What the 30 s guarded is
/// guarded otherwise now: no step up is made while the pool's use is over the budget (a loan not
/// yet evicted), and a step must leave [`STEP_MARGIN`] on the card, eight steps, where the
/// world's own memory grew by some 75 MB in its first two minutes. The start budget itself stays:
/// it is the floor no step goes under, also while the card is over its target, and a step made
/// here can be given back.
const SETTLE_LOOKS: u32 = 5;
/// A starved title ([`Stepper::starved_now`]): of the last [`STARVED_WINDOW`] looks in a row with
/// the world running and the pool at or under its budget, [`STARVED_LOOKS`] or more had a
/// hand-out refused with the pool full to within a step, and the refusals of all of them come to
/// [`STARVED_RATE`] a second or more. The session of 2026-12-25 has the refusals by the minute:
/// the minutes whose picture was as it should be had at most 10,083 a second (bursts of a few
/// seconds at 40,000 to 460,000 a second, after a load or a turn), and the minutes with missing
/// textures and things that could not be used had 39,286 or more. The rate is the geometric
/// middle of the two; the looks are what tells a burst from a state: 15 of 20 s is longer than
/// any burst of that session, and a burst of 460,000 a second for five seconds has the sum and
/// not the looks.
///
/// Or the title turns its pool over ([`Turn::over`]): the hand-outs of all the window's looks
/// come to [`THRASH_HANDED`] or more, the pool was within [`THRASH_NEAR`] of its budget at
/// [`STARVED_LOOKS`] of them, and [`THRASH_REFUSED_LOOKS`] or more of those had a refusal. A
/// title a little short of pool gives back as much as it gets, all the time, and is refused
/// less often than the rate: a run of 2026-12-26 stood at 2,576 to 2,587 MB of 2,588 MB for
/// two minutes after three steps, was refused 7,449 times a second (149,000 in 20 s, where
/// the rate asks 400,000) and got no fourth step, with 218,969 hand-outs of 22,187 MB in a
/// minute and as much given back. The same place in a run that got its fourth step (2,652
/// MB) then had 1,227 hand-outs (1,629 MB) in a minute and no refusal.
///
/// This measure asked for a refusal with the pool full at [`STARVED_LOOKS`] looks at first,
/// and a later run of that day was never found starved by it: 2,573 of 2,588 MB for three
/// minutes, 99,613 hand-outs (14,439 MB) in a minute, as many given back, 1,427 refusals a
/// second. The minute lines do not tell its looks. Most probably its refusals came in bursts
/// and its use fell more than a step under the budget where a large texture went back. So
/// the looks with a refusal that are left only tell a scene that streams fast through free
/// room (it has none), and the minute line says the figures that decide ([`TURN_SEEN`]).
const STARVED_WINDOW: usize = 20;
const STARVED_LOOKS: u32 = 15;
const STARVED_RATE: u64 = 20_000;
/// The hand-outs of all the looks of the window from which a title turns its pool over
/// ([`Turn::over`]). The count tells the states apart, the bytes do not. By 20 s, from the
/// minute lines of the runs of 2026-12-25 and 12-26:
/// - a stand with room: 409 to 894 hand-outs (543 to 1,038 MB), none refused;
/// - the pool turned over at a stand (above): 72,990 hand-outs (7,396 MB), and 33,204 (4,813
///   MB) in the later run;
/// - drives with the pool full that the rate finds starved too: 37,280 to 200,312;
/// - a session of seven hours, its minutes with the pool full and a refusal under the rate:
///   4,258 to 55,184, the middle at 15,468, and 274 to 3,862 MB.
///
/// So the count is 37 times and more apart between the stand with room and the stand that
/// turns over, the bytes 4.6 times, and a stand with room that loads has the bytes of a slow
/// turn-over. A drive with room has up to 13,372 hand-outs in 20 s: its pool is not near its
/// budget (166 to 328 MB under it at the minute lines of three drives) or it has no refusal.
/// A drive with the pool 2 MB under its budget and 906 refusals a second had 5,678.
const THRASH_HANDED: u64 = 10_000;
/// How far under its budget the pool's use is at the most at a look that counts for a pool
/// turned over ([`Look::near`]): two steps. The pool of the run that was not found starved
/// stood 2 to 50 MB under its budget at its minute lines.
const THRASH_NEAR: u64 = 2 * STEP;
/// The looks with the pool near its budget and a refusal that a pool turned over has in its
/// window, or more.
const THRASH_REFUSED_LOOKS: u64 = 3;
/// With the starve rule: what the card's use that is no cache and no free heap space
/// ([`Look::taken`]) must stay under the system's budget for the process by, beside the step,
/// for a starved title's step ([`Look::spare`]). It is the least margin the target keeps
/// (`crate::cardmem`); the reserve under the target (449 MB on a card of 8 GB) is for what the
/// layer cannot hold back, and a starved title is that. The steps of the session above would
/// have ended at 2,716 to 2,780 MB, the most that session ran with.
const STARVE_MARGIN: u64 = 256 << 20;
/// With the starve rule: the most past the start budget that a starved title is stepped to where
/// the card has no such room. Five steps: a card of 8 GB then has 2,716 MB. A stand right after
/// a load held 2,637 to 2,689 MB with a budget of 3,200 MB and was refused nothing, where the
/// start budget of 2,396 MB had it refused 108,000 to 136,000 times a second; the card's use
/// that is no free heap space was 70 to 135 MB more for it, not the 240 to 290 MB of pool (a
/// starved title turns its pool over, 17 GB a minute there, and the heaps hold the space of
/// that). The pause of that place needed no more. It is less than the 384 MiB every pause put on
/// the same card before. Past that the pool is not stepped without room: the pool must not run
/// away on a card that pages already.
const STARVE_OVER: u64 = 5 * STEP;
/// With the starve rule: a pool over its budget whose use fell by this or more since the look
/// before still evicts ([`next_budget`]). A title came down 166 MB in 4 s after a pause (some 40
/// MB a second, 2026-12-25).
const EVICTING: u64 = 8 << 20;
/// With the starve rule: the most looks of the world a pool may stay over its budget while its
/// use falls, before the budget covers what is left. A pool over its budget is refused
/// everything; at 40 MB a second this is a loan of some 1,200 MB evicted.
const SHED_OVER_LOOKS: u32 = 30;
/// The looks from one line of a card over its target with no kept textures to the next, and
/// the looks with no back-off after which that state is over ([`OverSaid`]). The line came with
/// every back-off, one each [`OVER_LOOKS`] s, for all the time a loaded scene stood over the
/// target.
const OVER_SAID_LOOKS: u32 = 60;
/// The looks of a pause in a row with a refusal and the pool within [`STEP`] of the pause's
/// limit at which the pause stands at its limit ([`PauseWatch::look`]). The pause of 2026-12-25
/// whose page stayed blank stood at 2,779 to 2,763 MB of 2,780 MB for all of its 84 s and was
/// refused 8.2 million times; a pause of the same session whose page came stood 31 MB under the
/// limit with 132,450 refusals in all.
const PAUSE_STUCK_LOOKS: u32 = 5;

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
/// ([`Locked::apply_pending`]); 0: none. With it, for the line: the card's room, the kept bytes
/// and the refusals of the look that decided it, what kind of step it is (`WHY_*`), and for a
/// starved title's step the card's use that is no cache and no free heap space, the system's
/// budget, the heaps' free bytes, the refusals and the looks with one of the window, and the
/// window's hand-outs, its looks with the pool near its budget and those of them with a
/// refusal ([`Turn`]).
static PENDING: AtomicU64 = AtomicU64::new(0);
static PENDING_WHY: [AtomicU64; WHY_COUNTS] = [const { AtomicU64::new(0) }; WHY_COUNTS];
/// The figures that go with a decided budget ([`PENDING_WHY`]).
const WHY_COUNTS: usize = 12;
/// The kinds of step ([`PENDING_WHY`]`[3]`): decided while the world runs or in a pause, a pool
/// over its budget covered (by the rules before the starve rule; when its use did not fall any
/// more; when it fell for [`SHED_OVER_LOOKS`]), and a starved title's step with room on the card
/// and without.
const WHY_WORLD: u64 = 0;
const WHY_PAUSE: u64 = 1;
const WHY_BACK: u64 = 2;
const WHY_BACK_STILL: u64 = 3;
const WHY_BACK_LATE: u64 = 4;
const WHY_STARVED: u64 = 5;
const WHY_STARVED_BARE: u64 = 6;
/// Steps up (with the steps put back), steps down and back-offs since the start, for the minute
/// line.
static STEPS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// The looks that found the title starved since the last minute line ([`minute`]).
static STARVED_S: AtomicU64 = AtomicU64::new(0);
/// What decides a pool turned over, since the last minute line: the looks that joined the
/// stepper's window, those with the pool within [`THRASH_NEAR`] of its budget, those of them
/// with a refusal, and the most hand-outs a window held ([`Turn`]).
static TURN_SEEN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// The budget before the step the shed gave back last, while the title has not come under that step
/// (`Stepper::back`, written at every look); 0: none. A pause puts the budget back to it
/// ([`Locked::cover_pause`]).
static SHED_BACK: AtomicU64 = AtomicU64::new(0);

/// The stepper's state between looks; none while the budget is not stepped.
static STEPPER: Mutex<Option<Stepper>> = Mutex::new(None);

fn stepper() -> std::sync::MutexGuard<'static, Option<Stepper>> {
    STEPPER.lock().unwrap_or_else(|e| e.into_inner())
}

/// `SIMONE_STREAM_BUDGET_ADAPT`: on unless it is `0`.
fn adapt_on(value: Option<&str>) -> bool {
    value.map(str::trim) != Some("0")
}

/// `SIMONE_STREAM_BUDGET_SHED`: on unless it is `0`. On: a step is given back while the world
/// runs when the card is over its target, none in a pause, and a pause's loan starts from the
/// pool's use. `0`: as before the shed (down only in a pause, the loan from the budget).
fn shed_on(value: Option<&str>) -> bool {
    value.map(str::trim) != Some("0")
}

/// `SIMONE_STREAM_BUDGET_STARVE`: on unless it is `0`, and only with the shed (`shed`). On: the
/// heaps' free space is no use of the card for the stepper, a step is given back only when the
/// title leaves it unused, a title that stays starved gets a step up, and a pool over its budget
/// is covered once its use stops falling ([`next_budget`]). `0`: the rules before.
fn starve_on(value: Option<&str>, shed: bool) -> bool {
    shed && value.map(str::trim) != Some("0")
}

/// `SIMONE_STREAM_PAUSE_COVER`: on unless it is `0`, and only with the starve rule (`starve`).
/// On: the end of a pause puts the pool budget up to cover the pool's use, as far as the card
/// holds it ([`fed_most`], [`pause_end_cover`]). `0`: the budget stays and the title gives the
/// pause's loan back, as before.
fn pause_cover_on(value: Option<&str>, starve: bool) -> bool {
    starve && value.map(str::trim) != Some("0")
}

/// `SIMONE_STREAM_PAUSE_RAISE`: on unless it is `0`. On: a pause that stands refused at its
/// limit has the limit raised, a step at each look with a refusal, to at most the title's own
/// budget ([`PauseWatch::look`]). `0`: the limit stays; the warning is written all the same.
fn pause_raise_on(value: Option<&str>) -> bool {
    value.map(str::trim) != Some("0")
}

/// `SIMONE_STREAM_BUDGET_MARGIN_MB=<n>`: the room a step up must leave on the card, in bytes; not
/// set or not a number: [`STEP_MARGIN`] with the shed, [`STEP_MARGIN_OLD`] without.
fn step_margin(value: Option<&str>, shed: bool) -> u64 {
    match value.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(mb) => mb.min(1 << 20) << 20,
        None if shed => STEP_MARGIN,
        None => STEP_MARGIN_OLD,
    }
}

/// The most the pool's use may come to with a hand-out lent in a pause: `loan` past the budget
/// ([`LOAN`]), never past the title's own budget `own`. With the shed (`base` is the pool's use
/// at the pause's first hand-out, 0 without it) the loan starts from that use where it is over
/// the budget,
/// by at most [`LOAN_BASE_OVER`]: a budget stepped down under the use (the shed, or the steps down
/// in a pause before it) left a menu less than the loan, or nothing.
fn loan_limit(budget: u64, base: u64, own: u64, loan: u64) -> u64 {
    budget
        .max(base.min(budget.saturating_add(LOAN_BASE_OVER)))
        .saturating_add(loan)
        .min(own)
}

/// The budget a pause puts back: `back`, the budget before the step the shed gave back last, where
/// the title is paused over the budget that step left (its use `used` over `budget`) and `back` is
/// above it and not above the title's own. None: nothing to put back.
fn pause_cover(back: u64, budget: u64, used: u64, own: u64) -> Option<u64> {
    (back != 0 && budget < back && used > budget && back <= own).then_some(back)
}

/// `SIMONE_STREAM_PAUSE_LOAN_MB=<n>`: what a pause lends past the pool budget, in bytes; none
/// where it is not set or not a number: a pause then lends up to the title's own budget
/// ([`LOAN`]).
fn pause_loan(value: Option<&str>) -> Option<u64> {
    value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|mb| mb.min(1 << 20) << 20)
}

/// What a pause lends past the pool budget now: the loan ([`LOAN`]) and what the pause that
/// runs was raised by ([`PAUSE_RAISE`]; 0 with no pause). [`loan_limit`] keeps the sum at or
/// under the title's own budget.
fn loan_now() -> u64 {
    LOAN.load(Relaxed).saturating_add(PAUSE_RAISE.load(Relaxed))
}

// --------------------------------------------------------------------------- A pause's budgets.
//
// The loan ([`Locked::refuses`]) lets a hand-out pass the lowered pool budget while the title is
// paused. The title asks for a hand-out only after two decisions of its own, and both read its
// pool budget global, which the loan does not change (static reading of the title's code):
// - Its stream tick opens a batch with the pool's free 64 KiB pages, (budget - use) >> 16, kept
//   as a signed 32-bit count. A change of an owner's levels joins the batch only while the
//   batch's pages are not above that count (a signed compare). With the pool's use over the
//   budget the count is negative and nothing joins: no level is raised and no hand-out is asked
//   for, so nothing is refused or lent for it either.
// - Its fit gives the owners their level caps, by priority, out of the same free bytes, and
//   lowers the caps of the lowest owners while those are negative.
// A pause stands over the lowered budget as a rule: the pool is full when it begins, and the loan
// is what a menu loads into. In the shop menu of one session (173 s, 2026-12-25) the pool stood
// at 2,415 to 2,535 MB of a budget of 2,396 MB, 42,233 hand-outs were lent and none refused, and
// textures the menu asked for (on the character and in its list) did not all come. Hand-outs
// went on in that pause (some 2,000 MB in two of its minutes), so the two decisions do not stop
// every load. That they withheld those textures is possible from the code and not shown by a
// run.
//
// So while the title is paused its pool budget global holds what the loan lends up to
// ([`loan_limit`]) and its category budgets the title's own ([`budgets_now`],
// [`Locked::pause_budgets`]). The layer's own arithmetic goes on with the budget it decided
// ([`PAUSE_DECIDED`], [`Locked::budget`]): what can be handed out does not grow. The category
// budgets only choose which owners a tick's fit looks at (when a category is over its budget,
// the owners of such categories and those with a low cap; every owner otherwise); they are put
// to the title's own so that a pause's fit looks at every owner. `SIMONE_STREAM_PAUSE_CATEGORIES=0`
// leaves the globals as they are in a pause, as before.
//
// A pause that stands at its limit ([`PauseWatch::look`], [`PAUSE_STUCK_LOOKS`]). The page of a
// pause stayed blank with the pool at the loan's limit for all of the pause (2026-12-25: 2,779
// of 2,780 MB, 8.2 million refusals, 330,499 hand-outs of 7.6 KB that all came back). A paused
// world does not change, and what a pause holds it kept there; so a limit of the layer's that
// refuses a pause for seconds on end is raised ([`pause_raise_on`], the default): a step at
// each look with a refusal, to at most the title's own budget, for that pause only
// ([`PAUSE_RAISE`]). With the loan up to the title's own budget (the default of
// `SIMONE_STREAM_PAUSE_LOAN_MB`) the limit is the title's own already and nothing is raised.
//
// The limit is not raised past the title's own budget, for three reasons:
// - It is not a limit of the layer's there. The title's pool has exactly that many pages on
//   its console (`xmem_pager_init(window_size, pool_size)` gets the pool's size from the
//   budget), so a title refused at its own budget stands where it would stand there.
// - What the title does with a pool budget over its own is not read. Its two decisions that
//   read the global (above) are read for a budget at or under its own; every writer here
//   keeps it so ([`lower_budget`] only lowers, [`loan_limit`] and [`Locked::apply_step`] stop
//   at the title's own), and nothing of the title's that is sized by the pool is known to
//   hold more.
// - The card has nothing left for it. The title's own budget is 1,581 MB past the start
//   budget on a card of 8 GB (3,977 of 2,396 MB), where a starved title's step stops at 320
//   to 384 MB past it for the card's sake; the pool follows nearly byte for byte onto the
//   card, which stood some 200 MB over the system's budget in that session already.
//   Past the system's budget the system demotes the process's memory to shared memory, and
//   the PC of that session had 0.4 GB of RAM free.
// So a pause that is refused at the title's own budget gets its warning and no more.

/// `SIMONE_STREAM_PAUSE_CATEGORIES`: on unless it is `0`. Off with a test cut asked for
/// ([`test_cut`]), which is there to see a pause with its budgets under the pool's use.
fn pause_budgets_on(value: Option<&str>, test_cut: bool) -> bool {
    value.map(str::trim) != Some("0") && !test_cut
}

/// Where a pause's loan starts from, for the title's globals ([`budgets_now`]): as
/// [`Locked::refuses`] has it (`stored`, [`PAUSE_BASE`]), and before the pause's first hand-out
/// past the budget the pool's use where that is over the budget already. 0 without the shed.
fn loan_base(shed: bool, stored: u64, used: u64, budget: u64) -> u64 {
    match (shed, stored) {
        (false, _) => 0,
        (true, 0) if used > budget => used,
        (true, stored) => stored,
    }
}

/// What the title's budget globals are to hold ([`budgets_now`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Budgets {
    /// What they hold.
    Keep,
    /// A pause's: the pool budget `pool`, which is what the loan lends up to. `begins`: the
    /// pause's first, which also puts the category budgets to the title's own and keeps the
    /// decided pool budget `decided` aside ([`PAUSE_DECIDED`]).
    Pause {
        pool: u64,
        decided: u64,
        begins: bool,
    },
    /// The decided ones again: the pool budget `pool` and the category budgets in its ratio.
    World { pool: u64 },
}

/// What the title's budget globals are to hold now. `on`: a pause has budgets of its own
/// ([`pause_budgets_on`]); `paused`: the title is paused, as the loan asks ([`paused_now`]);
/// `kept`: the decided pool budget while the globals hold a pause's (0: they hold the decided
/// ones, and `shown`, the pool budget global, is the decided one); `base`, `own` and `loan` as
/// for [`loan_limit`].
///
/// - In a pause the pool budget global is [`loan_limit`] of the decided budget, never above the
///   title's own: a hand-out is still judged against the decided budget and the same limit
///   ([`Locked::refuses`]), so no more can be handed out than before.
/// - A step, a shed or a step put back in a pause changes the decided budget (`kept`), and the
///   global follows at the next call.
/// - After the pause, and whenever budgets of a pause stand with the switch off, the decided
///   ones are written again.
fn budgets_now(
    on: bool,
    paused: bool,
    kept: u64,
    shown: u64,
    base: u64,
    own: u64,
    loan: u64,
) -> Budgets {
    let pause = on && paused && own != 0;
    if !pause {
        return match kept {
            0 => Budgets::Keep,
            kept => Budgets::World { pool: kept },
        };
    }
    let decided = if kept != 0 { kept } else { shown };
    let pool = loan_limit(decided, base, own, loan);
    if kept != 0 && pool == shown {
        Budgets::Keep
    } else {
        Budgets::Pause {
            pool,
            decided,
            begins: kept == 0,
        }
    }
}

/// The pool budget the layer decided, read without the title's lock (the stepper's look and
/// the log lines): the title's global, or what is kept aside while the global holds a pause's
/// ([`PAUSE_DECIDED`]). [`Locked::pause_budgets`] keeps the decided budget aside before it
/// writes a pause's, and writes the decided one back before it forgets what it kept, so a
/// read between its two writes is seen by the second look at what is kept and made again.
fn decided_budget(t: &Title) -> u64 {
    loop {
        let kept = PAUSE_DECIDED.load(SeqCst);
        // SAFETY: the title's pool budget, eight bytes in its image; read without its lock, as
        // the frame line's.
        let shown = unsafe { (t.budget as *const u64).read_volatile() };
        if PAUSE_DECIDED.load(SeqCst) == kept {
            return if kept != 0 { kept } else { shown };
        }
    }
}

/// Each category for the log: its use, the budget the title's global holds now, and the budget
/// it has while the world runs (the title's own in the ratio of the decided pool budget
/// `decided`; the global's where the layer lowered nothing). Read without the title's lock.
fn categories_seen(t: &Title, decided: u64) -> [[u64; 3]; CATEGORIES] {
    let own_pool = OWN_BUDGET.load(Relaxed);
    std::array::from_fn(|i| {
        // SAFETY: the title's ten counts and ten budgets, eight bytes each in its image; read
        // without its lock, for the log.
        let (used, now) = unsafe {
            (
                ((t.category_use + i * 8) as *const u64).read_volatile(),
                ((t.categories + i * 8) as *const u64).read_volatile(),
            )
        };
        let world = match own_pool {
            0 => now,
            own_pool => category_budget(OWN_CATEGORIES[i].load(Relaxed), own_pool, decided),
        };
        [used, now, world]
    })
}

/// The categories' line of a pause, `when` in it: each category's use of the budget it has
/// while the world runs, in MB, with the budget the title's global holds now where that is
/// another (a pause's), and which categories are over each. A category with no budget and no
/// use is left out. (The title compares a budget with the use less what it is about to give
/// back plus what it is about to take, which the layer does not see.)
fn categories_text(when: &str, pool_now: u64, cats: &[[u64; 3]; CATEGORIES]) -> String {
    let mb = |bytes: u64| bytes as f64 / 1048576.0;
    let over = |which: usize| {
        let over: Vec<String> = cats
            .iter()
            .enumerate()
            .filter(|(_, c)| c[0] > c[which])
            .map(|(i, _)| i.to_string())
            .collect();
        if over.is_empty() {
            "none".to_owned()
        } else {
            over.join(", ")
        }
    };
    let each: Vec<String> = cats
        .iter()
        .enumerate()
        .filter(|(_, c)| c.iter().any(|&bytes| bytes != 0))
        .map(|(i, c)| {
            if c[1] == c[2] {
                format!("{i}: {:.1} of {:.1}", mb(c[0]), mb(c[2]))
            } else {
                format!("{i}: {:.1} of {:.1} ({:.1})", mb(c[0]), mb(c[2]), mb(c[1]))
            }
        })
        .collect();
    format!(
        "streamed memory: the title's categories {when}, MB in use of the budget in the world \
         (of the title's budget now, where it is another): {}; over the budget in the world: {}; \
         over the title's budget now: {}; the title's pool budget now {} MB",
        each.join("; "),
        over(2),
        over(1),
        pool_now >> 20
    )
}

/// What a test cut lowers ([`test_cut`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CutWhat {
    Both,
    Pool,
    Categories,
}

/// Test only. `SIMONE_TEST_PAUSE_BUDGET_CUT_MB=<n>`: at the first look of every pause that follows
/// the world, the budgets are put `n` MB under the pool's use (never under [`TEST_CUT_FLOOR`]), as
/// the steps down in a pause did by less (2026-12-24), to see what the title does on a menu with
/// its budgets under its use. `SIMONE_TEST_PAUSE_BUDGET_CUT_WHAT=pool` or `categories` cuts only
/// those; anything else, both. The bytes and what is cut; none when not asked for.
fn test_cut(mb: Option<&str>, what: Option<&str>) -> Option<(u64, CutWhat)> {
    let mb = mb?.trim().parse::<u64>().ok().filter(|mb| *mb > 0)?;
    let what = match what.map(str::trim) {
        Some("pool") => CutWhat::Pool,
        Some("categories") => CutWhat::Categories,
        _ => CutWhat::Both,
    };
    Some((mb.min(1 << 20) << 20, what))
}

/// The least a test cut leaves the pool, and the budget one puts it to: `cut` under the use, a
/// multiple of 64 KiB.
const TEST_CUT_FLOOR: u64 = 256 << 20;
fn test_cut_budget(used: u64, cut: u64) -> u64 {
    used.saturating_sub(cut).max(TEST_CUT_FLOOR) & !0xFFFF
}

/// The test cut asked for at the launch ([`test_cut`]), the cut left for the next hand-out or
/// release to write ([`Locked::apply_test_cut`]; 0: none), and whether the last look saw the
/// world run.
static TEST_CUT_ASKED: OnceLock<Option<(u64, CutWhat)>> = OnceLock::new();
static TEST_CUT: AtomicU64 = AtomicU64::new(0);
static TEST_WORLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn test_cut_asked() -> Option<(u64, CutWhat)> {
    *TEST_CUT_ASKED.get_or_init(|| {
        test_cut(
            std::env::var("SIMONE_TEST_PAUSE_BUDGET_CUT_MB")
                .ok()
                .as_deref(),
            std::env::var("SIMONE_TEST_PAUSE_BUDGET_CUT_WHAT")
                .ok()
                .as_deref(),
        )
    })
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
    /// [`REFUSED_EVER`] at the last look, and the hand-outs so far ([`MAPS_EVER`]) at it.
    refused_seen: u64,
    handed_seen: u64,
    /// The room a step up must leave on the card ([`step_margin`]).
    margin: u64,
    /// Whether a step is given back while the world runs ([`shed_on`]), and the looks left before
    /// the next one is.
    shed: bool,
    rest: u32,
    /// Whether the last look backed off (for its line).
    backed: bool,
    /// With the shed: the budget before the step given back last while the title has not come
    /// under that step (0: none), and the looks with the world running at which the pool's use
    /// was over the budget, since it last was not. With the starve rule `stuck` counts those of
    /// them at which the use did not fall, in a row.
    back: u64,
    stuck: u32,
    /// Whether a starved title gets a step and the rules that go with it ([`starve_on`]).
    starve: bool,
    /// With the starve rule: the refusals with the pool full at each of the last looks in a row
    /// with the world running and the pool at or under its budget ([`Stepper::note`]), and where
    /// the next goes; the hand-outs at the same looks, and whether the pool was near its budget
    /// at each and refused then ([`NEAR`], [`NEAR_REFUSED`]). What the window told of a pool
    /// turned over at the last look (none: the look joined no window). Whether the last look
    /// found the title starved, and whether its cover came while the pool's use still fell
    /// (for their lines).
    recent: [u32; STARVED_WINDOW],
    turned: [u32; STARVED_WINDOW],
    close: [u8; STARVED_WINDOW],
    at: usize,
    last: Option<Turn>,
    starved: bool,
    late: bool,
    /// With the starve rule: the pool's use at the last look that found it over the budget (0:
    /// none since it last was not over), and all such looks since then.
    seen: u64,
    long: u32,
    /// Whether the end of a pause covers the pool's use ([`pause_cover_on`]).
    fed: bool,
    /// When the line of a card over its target was last said ([`OverSaid`]).
    said: OverSaid,
}

/// The line of a card over its target with no kept textures, which the stepper's back-off has
/// each [`OVER_LOOKS`] looks while that lasts: said when the state begins, then once every
/// [`OVER_SAID_LOOKS`] at the most, and once more when no back-off came for that long.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct OverSaid {
    /// Whether the state stands (a back-off's line was said and its end not yet).
    open: bool,
    /// Looks since the last line, looks since the last back-off, and the back-offs since the
    /// last line that had none.
    since: u32,
    quiet: u32,
    skipped: u32,
}

/// What [`OverSaid::look`] says at a look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverLine {
    /// Nothing.
    Silent,
    /// The back-off's line. `begins`: the state's first; `skipped`: the back-offs since the last
    /// line that had none.
    Over { begins: bool, skipped: u32 },
    /// The state is over: no back-off for [`OVER_SAID_LOOKS`] looks. `skipped` as above.
    Ended { skipped: u32 },
}

impl OverSaid {
    /// What to say at a look that backed off (`backed`) or did not, with the state moved on.
    fn look(&mut self, backed: bool) -> OverLine {
        self.since = self.since.saturating_add(1);
        if backed {
            self.quiet = 0;
            if self.open && self.since < OVER_SAID_LOOKS {
                self.skipped += 1;
                return OverLine::Silent;
            }
            let begins = !std::mem::replace(&mut self.open, true);
            self.since = 0;
            return OverLine::Over {
                begins,
                skipped: std::mem::take(&mut self.skipped),
            };
        }
        if !self.open {
            return OverLine::Silent;
        }
        self.quiet += 1;
        if self.quiet < OVER_SAID_LOOKS {
            return OverLine::Silent;
        }
        (self.open, self.quiet) = (false, 0);
        OverLine::Ended {
            skipped: std::mem::take(&mut self.skipped),
        }
    }
}

impl Stepper {
    /// The pool is at or under its budget again, or its use is covered.
    fn under(&mut self) {
        (self.stuck, self.seen, self.long) = (0, 0, 0);
    }
    /// The look `l` joins the window: its refusals with the pool full (`full`; 0 with it not
    /// full), its hand-outs, and whether the pool is near its budget and refused then. What
    /// the window tells of a pool turned over with it.
    fn note(&mut self, l: &Look, full: bool) -> Turn {
        let at = self.at % STARVED_WINDOW;
        let refused = u32::try_from(l.refused).unwrap_or(u32::MAX);
        self.recent[at] = if full { refused } else { 0 };
        self.turned[at] = u32::try_from(l.handed).unwrap_or(u32::MAX);
        self.close[at] = match (l.near(), refused) {
            (false, _) => 0,
            (true, 0) => NEAR,
            (true, _) => NEAR | NEAR_REFUSED,
        };
        self.at = (self.at + 1) % STARVED_WINDOW;
        self.turn()
    }
    /// The window starts again: after a pause, a pool over its budget, or a step.
    fn forget(&mut self) {
        self.recent = [0; STARVED_WINDOW];
        self.turned = [0; STARVED_WINDOW];
        self.close = [0; STARVED_WINDOW];
    }
    /// The refusals of the window and its looks with one.
    fn window(&self) -> (u64, u32) {
        let sum: u64 = self.recent.iter().map(|&n| u64::from(n)).sum();
        let looks = self.recent.iter().filter(|&&n| n != 0).count() as u32;
        (sum, looks)
    }
    /// What the window tells of a pool turned over.
    fn turn(&self) -> Turn {
        let looks = |flag: u8| self.close.iter().filter(|&&c| c & flag != 0).count() as u64;
        Turn {
            near: looks(NEAR),
            refused: looks(NEAR_REFUSED),
            handed: self.turned.iter().map(|&n| u64::from(n)).sum(),
        }
    }
    /// Whether the title is starved by the window: refused with the pool full at
    /// [`STARVED_LOOKS`] of its looks and at [`STARVED_RATE`] over all of them, or turning its
    /// pool over ([`Turn::over`]).
    fn starved_now(&self) -> bool {
        let (sum, looks) = self.window();
        (looks >= STARVED_LOOKS && refused_at_rate(sum)) || self.turn().over()
    }
}

/// What the stepper's window tells of a pool turned over: its looks with the pool within
/// [`THRASH_NEAR`] of its budget, those of them with a refusal, and the hand-outs of all its
/// looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Turn {
    near: u64,
    refused: u64,
    handed: u64,
}

impl Turn {
    /// Whether the title turns its pool over ([`THRASH_HANDED`]).
    fn over(&self) -> bool {
        self.near >= u64::from(STARVED_LOOKS)
            && self.refused >= THRASH_REFUSED_LOOKS
            && self.handed >= THRASH_HANDED
    }
}

/// A look of the window had the pool near its budget, and was refused then (`Stepper::close`).
const NEAR: u8 = 1;
const NEAR_REFUSED: u8 = 2;

/// Whether the refusals of a window come to [`STARVED_RATE`] a second over all of its looks.
fn refused_at_rate(refused: u64) -> bool {
    refused >= STARVED_RATE * STARVED_WINDOW as u64
}

/// The card's memory at a look, in bytes (`crate::cardmem` `Figures`): the layer's target and
/// the reserve under it, the system's count of the process's use, and the system's budget for
/// the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Card {
    target: u64,
    reserve: u64,
    used: u64,
    budget: u64,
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
    /// Hand-outs refused for the budget since the last look, and the hand-outs made since it.
    refused: u64,
    handed: u64,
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
        Some(c.target.saturating_sub(c.reserve).saturating_sub(self.taken()?))
    }
    /// The card's use that is no cache and no free space: the system's count less the kept
    /// textures and the free bytes inside the streamed textures' heaps. The heap mover
    /// (`crate::texheap`) lowers the count and the free bytes by the same bytes, so this does
    /// not move with it. None with no figures.
    fn taken(&self) -> Option<u64> {
        let c = self.card?;
        Some(
            c.used
                .saturating_sub(self.kept)
                .saturating_sub(self.heap_free),
        )
    }
    /// With the starve rule: what [`Look::taken`] leaves under the system's budget for the
    /// process less [`STARVE_MARGIN`]; 0 where it is over that. None with no figures.
    fn spare(&self) -> Option<u64> {
        let c = self.card?;
        Some(c.budget.saturating_sub(STARVE_MARGIN).saturating_sub(self.taken()?))
    }
    /// Whether the pool's use is within [`THRASH_NEAR`] of its budget.
    fn near(&self) -> bool {
        self.used.saturating_add(THRASH_NEAR) >= self.budget
    }
}

/// The first budget at whole steps above `budget` that is not under the pool's use `used`;
/// `budget` itself when the use is not over it.
fn cover(budget: u64, used: u64) -> u64 {
    budget.saturating_add(
        used.saturating_sub(budget)
            .div_ceil(STEP)
            .saturating_mul(STEP),
    )
}

/// With the cover at a pause's end (`s.fed`): the most the end of a pause may put the pool
/// budget up to, by the stepper's state `s` and its look `l`; 0: nothing (the switch is off).
/// The bounds are a starved title's ([`next_budget`]), the larger of:
/// - The pool's use at the look and the card's spare ([`Look::spare`]). The use is on the card
///   at the look, so a budget of that much lets the pool take what the card has under the
///   system's budget less [`STARVE_MARGIN`], and no more. In a pause the loan is in the use
///   and off the spare, so the sum stays where it was. With no spare this is the use, which
///   the card does not hold with that margin, and it does not count.
/// - [`STARVE_OVER`] past the start, which a starved title gets also with no room.
///
/// Never above the smaller of the title's own budget and the cap; a multiple of 64 KiB.
fn fed_most(s: &Stepper, l: &Look) -> u64 {
    if !s.fed || !s.starve {
        return 0;
    }
    let bare = s.start.saturating_add(STARVE_OVER);
    let room = l
        .spare()
        .filter(|&spare| spare != 0)
        .map_or(0, |spare| l.used.saturating_add(spare));
    bare.max(room).min(s.own.min(s.cap)) & !0xFFFF
}

/// The budget the end of a pause puts the pool up to: the first whole step above `budget` that
/// covers the pool's use `used` ([`cover`]), and not above `most` ([`fed_most`]; 0: nothing).
/// None where the use is not over the budget or the budget is at `most` already: the budget
/// stays. Where `most` is under the use, the budget goes up to `most`; the title is refused
/// and gives back, and the stepper covers what is left once the use stops falling
/// ([`next_budget`]).
fn pause_end_cover(budget: u64, used: u64, most: u64) -> Option<u64> {
    let to = cover(budget, used).min(most) & !0xFFFF;
    (used > budget && to > budget).then_some(to)
}

/// The line of [`Locked::cover_pause_end`]: the budget went from `from` to `to` with the pool's
/// use at `used` and the most it could go to `most`.
fn pause_end_cover_text(from: u64, to: u64, used: u64, most: u64) -> String {
    let mb = |bytes: u64| bytes >> 20;
    format!(
        "streamed memory: pool budget put up from {} MB to {} MB at the end of a pause (the \
         title holds {} MB now, and a pool over its budget is refused everything; {}; a step \
         comes down again only when the title leaves it unused)",
        mb(from),
        mb(to),
        mb(used),
        if to < used {
            format!(
                "the card's memory lets the end of a pause give no more than {} MB, so the \
                 title gives back the rest, or the budget covers it once its use stops falling",
                mb(most)
            )
        } else {
            format!(
                "the card's memory lets the end of a pause give up to {} MB",
                mb(most)
            )
        }
    )
}

/// What a look decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    /// The budget stays.
    Hold,
    /// The budget is stepped up, or down, to this.
    Up(u64),
    Down(u64),
    /// With the shed: the budget is put up to this, the first step that covers the pool's use (and
    /// the step given back last, if there is one), because the title did not come under it.
    Back(u64),
    /// With the starve rule: the budget is stepped up to `to` for a starved title, refused
    /// `refused` times at `looks` looks of the window with the pool full, with `handed`
    /// hand-outs at all its looks. `bare`: the card has no room for the step ([`Look::spare`])
    /// and the budget is within [`STARVE_OVER`] of the start.
    Starved {
        to: u64,
        bare: bool,
        refused: u64,
        looks: u32,
        handed: u64,
    },
}

/// The stepper's decision at a look `l`, with its state `s` moved on. The rules, all of them:
/// - A step is [`STEP`], to a multiple of 64 KiB, never above the smaller of the title's own budget
///   and the cap and never below the start.
/// - Up only while the world runs and has run for [`SETTLE_LOOKS`], and only when for
///   [`STEP_UP_LOOKS`] looks in a row: the title was refused for the budget, the pool is full to
///   within a step, and the card has room for the step and the margin ([`Look::room`],
///   `Stepper::margin`).
/// - The card over its target with nothing kept for [`OVER_LOOKS`] looks in a row: no step up for
///   [`BACK_OFF_LOOKS`] (the look that finds it leaves `s.hold` at that), and, if the budget is
///   above the start, a step down is owed.
/// - With the shed (`s.shed`): a step owed is given back while the world runs, once it has run for
///   [`SHED_SETTLE_LOOKS`], at most one every [`SHED_REST_LOOKS`]; then no step up for
///   [`SHED_HOLD_LOOKS`]. None is given back in a pause: the title then stands on the loan (four
///   steps in the first 34 s of one pause left the budget 166 MB under the pool's use,
///   2026-12-24). A step owed is forgotten when the world runs and the card is not over its target
///   any more. "Nothing kept" is less than [`KEPT_NOTHING`].
/// - With the shed, a step is given back only while the pool's use is at or under the budget, so
///   the budget is never more than one step under what the title holds.
/// - With the shed, a pool whose use stays over its budget for [`SHED_STUCK_LOOKS`] looks of the
///   world (whatever put it there: a step given back, a pause's loan the title keeps, steps made
///   in a pause before the shed existed) gets a budget that covers the use ([`Decision::Back`],
///   [`cover`]), and no step is given back for [`SHED_STUCK_REST_LOOKS`]: a pool over its budget
///   is refused everything, which is the state the session of 2026-12-24 ended in (its world had
///   a quarter of its draws left). No other step is made while the use is over the budget. A
///   pause that begins before the title came under a step given back puts it back at once
///   ([`Locked::cover_pause`]). The looks of a pause do not count.
/// - Without the shed: down only in a pause, one step for each time it is owed, and never down
///   while the world runs.
/// - No step up while a step down is owed.
///
/// With the starve rule (`s.starve`, which needs the shed), in place of what is said above:
/// - The card is over its target when its use without the free bytes inside the streamed
///   textures' heaps is: a step given back frees space in those heaps and the system's count
///   stays (2026-12-25: 7,385 to 7,400 MB at 2,396 MB, 7,370 to 7,405 MB at 2,652 MB).
/// - A step is given back only while the pool's use is a step or more under the budget and the
///   title is not starved: the shed takes what the title leaves unused, and never puts the
///   budget under the use.
/// - A starved title ([`Stepper::starved_now`]) with the pool full to within a step gets a step
///   up ([`Decision::Starved`]), whatever `s.hold` and a step owed say: while the card has a
///   step of room by [`Look::spare`], and without that room to at most [`STARVE_OVER`] past the
///   start. Then no step is given back for [`SHED_STUCK_REST_LOOKS`], and the window starts
///   again, so the next such step is [`STARVED_LOOKS`] looks or more later.
/// - A pool over its budget is covered when its use did not fall by [`EVICTING`] for
///   [`SHED_STUCK_LOOKS`] looks in a row, or when it was over the budget for
///   [`SHED_OVER_LOOKS`]: a title that still evicts a pause's loan is left to, so that a loan up
///   to the title's own budget does not become the budget.
/// - The window of a starved title starts again at a pause, with no world, with the pool over
///   its budget, and after every step.
/// - A title that turns its pool over is starved too ([`Turn::over`]): that many hand-outs at
///   the window's looks, the pool near its budget at [`STARVED_LOOKS`] of them and refused at
///   a few of those, at any rate. It gets the same step within the same bounds, also at a
///   look with the pool near its budget and not full to within a step, and the shed and the
///   cover at a pause's end take it for starved, since both read `s.starved`.
/// - With the cover at a pause's end (`s.fed`, which needs the starve rule): the end of a
///   pause covers the pool's use at its first hand-out or release, as far as the card holds
///   it ([`fed_most`], [`pause_end_cover`], [`Locked::cover_pause_end`]). No look decides
///   that. What the cover leaves over the budget is covered as said above, and what the title
///   then leaves unused comes down a step at a time by the shed.
fn next_budget(s: &mut Stepper, l: &Look) -> Decision {
    s.hold = s.hold.saturating_sub(1);
    s.rest = s.rest.saturating_sub(1);
    (s.backed, s.starved, s.late, s.last) = (false, false, false, None);
    if l.used <= l.budget {
        s.under();
    }
    // The title came under the step given back last, or the step was put back (a pause).
    if s.back != 0 && (l.used <= l.budget || l.budget >= s.back) {
        s.back = 0;
        s.under();
    }
    let nothing_kept = if s.shed {
        l.kept < KEPT_NOTHING
    } else {
        l.kept == 0
    };
    // With the starve rule the heaps' free space is no use of the card.
    let free = if s.starve { l.heap_free } else { 0 };
    let over = nothing_kept && l.card.is_some_and(|c| c.used.saturating_sub(free) > c.target);
    s.over = if over { s.over + 1 } else { 0 };
    if s.over >= OVER_LOOKS {
        s.over = 0;
        s.backed = true;
        s.hold = s.hold.max(BACK_OFF_LOOKS);
        s.owed |= l.budget > s.start;
    }
    let down = |budget: u64, start: u64| (budget.saturating_sub(STEP).max(start)) & !0xFFFF;
    if l.paused || !l.world {
        (s.world, s.wanted) = (0, 0);
        s.forget();
        if l.paused && s.owed && !s.shed {
            s.owed = false;
            if l.budget > s.start {
                return Decision::Down(down(l.budget, s.start));
            }
        }
        return Decision::Hold;
    }
    s.world = s.world.saturating_add(1);
    if s.shed && (s.back != 0 || l.used > l.budget) {
        // The pool's use is over the budget (the title has not come under the step given back
        // last, or holds a pause's loan): it is refused everything. No other step meanwhile, and
        // the budget is put up to cover the use when that lasts. With the starve rule a look at
        // which the use fell is none of those: the title still evicts.
        s.wanted = 0;
        s.forget();
        let falls = s.starve && s.seen != 0 && l.used.saturating_add(EVICTING) <= s.seen;
        s.stuck = if falls { 0 } else { s.stuck + 1 };
        if s.starve {
            (s.seen, s.long) = (l.used, s.long + 1);
        }
        let late = s.starve && s.long >= SHED_OVER_LOOKS;
        if s.stuck >= SHED_STUCK_LOOKS || late {
            let to = cover(l.budget, l.used).max(s.back).min(s.own.min(s.cap)) & !0xFFFF;
            s.back = 0;
            s.under();
            if to > l.budget {
                s.owed = false;
                s.rest = SHED_STUCK_REST_LOOKS;
                s.hold = s.hold.max(SHED_HOLD_LOOKS);
                s.late = late;
                return Decision::Back(to);
            }
        }
        return Decision::Hold;
    }
    let full = l.used.saturating_add(STEP) >= l.budget;
    if s.starve {
        let turn = s.note(l, full);
        (s.last, s.starved) = (Some(turn), s.starved_now());
        let to = l.budget.saturating_add(STEP) & !0xFFFF;
        let room = l.spare().is_some_and(|spare| spare >= STEP);
        let bare = to <= s.start.saturating_add(STARVE_OVER);
        // A pool turned over gets its step also where a texture given back left it a little
        // under the budget at this look.
        let close = full || (turn.over() && l.near());
        if s.starved && close && to <= s.own.min(s.cap) && (room || bare) {
            let (refused, looks) = s.window();
            s.forget();
            (s.wanted, s.owed, s.rest) = (0, false, SHED_STUCK_REST_LOOKS);
            return Decision::Starved {
                to,
                bare: !room,
                refused,
                looks,
                handed: turn.handed,
            };
        }
    }
    if s.shed && s.owed {
        s.wanted = 0;
        // With the starve rule only what the title leaves unused is given back.
        let unused = !s.starve || (!s.starved && l.used.saturating_add(STEP) <= l.budget);
        if l.budget <= s.start || !over {
            // Nothing to give back, or the card came under its target again before the step.
            s.owed = false;
        } else if s.world >= SHED_SETTLE_LOOKS && s.rest == 0 && l.used <= l.budget && unused {
            (s.owed, s.rest, s.hold) = (false, SHED_REST_LOOKS, SHED_HOLD_LOOKS);
            (s.back, s.stuck) = (l.budget, 0);
            s.forget();
            return Decision::Down(down(l.budget, s.start));
        }
        return Decision::Hold;
    }
    let wanted = l.refused > 0
        && full
        && l.budget.saturating_add(STEP) <= s.own.min(s.cap)
        && l.room()
            .is_some_and(|room| room >= STEP.saturating_add(s.margin));
    let may = s.hold == 0 && !s.owed && s.world >= SETTLE_LOOKS;
    s.wanted = if wanted && may { s.wanted + 1 } else { 0 };
    if s.wanted >= STEP_UP_LOOKS {
        s.wanted = 0;
        s.forget();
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
    let adapt = ADAPT.load(Relaxed);
    if !adapt && OWN_BUDGET.load(Relaxed) == 0 {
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
    let t = title();
    // SAFETY: the title's counters, eight bytes each in its image; read without its lock, as the
    // frame line's.
    let (used, shown) = unsafe {
        (
            (t.used as *const u64).read_volatile(),
            (t.budget as *const u64).read_volatile(),
        )
    };
    // The budget the layer decided: the title's global holds a pause's while it is paused.
    let budget = decided_budget(t);
    let ever = REFUSED_EVER.load(Relaxed);
    let paused = paused_now();
    // What every pause did with the pool, said (a budget that is not stepped has its pauses too).
    if let Ok(mut watch) = PAUSE_WATCH.try_lock() {
        let own = OWN_BUDGET.load(Relaxed);
        // What a hand-out of this pause may put the pool's use to, as `Locked::refuses` has it.
        let limit = if paused && own != 0 {
            let base = loan_base(SHED.load(Relaxed), PAUSE_BASE.load(Relaxed), used, budget);
            loan_limit(budget, base, own, loan_now())
        } else {
            budget
        };
        let seen = Seen {
            now,
            paused,
            used,
            budget,
            lent: LOANS.load(Relaxed),
            refused: ever,
            drawn: crate::draw::drawn(),
            frame,
            shown,
            cats: Some(categories_seen(t, budget)),
            limit,
            // Nothing lowered: the budget is the title's own.
            own: if own == 0 { budget } else { own },
            maps: std::array::from_fn(|i| MAPS_EVER[i].load(Relaxed)),
            fit: fit_seen(),
            raises: PAUSE_RAISE_ON.load(Relaxed),
        };
        for line in watch.look(&seen) {
            tracing::info!("{line}");
        }
        if let Some(line) = watch.warn.take() {
            tracing::warn!("{line}");
        }
        // The raise of the pause that runs, for the next hand-out; none after it.
        PAUSE_RAISE.store(watch.raise, Relaxed);
    }
    // One decided and not yet written: the next look is after it took effect.
    if !adapt || PENDING.load(Relaxed) != 0 {
        return;
    }
    let Ok(mut guard) = STEPPER.try_lock() else {
        return;
    };
    let Some(s) = guard.as_mut() else { return };
    let refused = ever.saturating_sub(std::mem::replace(&mut s.refused_seen, ever));
    let maps = MAPS_EVER[0].load(Relaxed);
    let handed = maps.saturating_sub(std::mem::replace(&mut s.handed_seen, maps));
    let look = Look {
        budget,
        used,
        card: crate::cardmem::figures().map(|f| Card {
            target: f.target(),
            reserve: f.reserve(),
            used: f.used,
            budget: f.budget,
        }),
        kept,
        heap_free: crate::texheap::bytes().map_or(0, |[heaps, taken]| heaps.saturating_sub(taken)),
        refused,
        handed,
        paused,
        world: !paused && WORLD.get().is_some_and(|world| world()),
    };
    if let Some((cut, _)) = test_cut_asked() {
        // The first look of a pause that follows the world arms the cut; a line a second tells
        // what the title does under it.
        if paused && TEST_WORLD.swap(look.world, Relaxed) {
            TEST_CUT.store(cut, Relaxed);
        } else if !paused {
            TEST_WORLD.store(look.world, Relaxed);
        }
        tracing::info!(
            "streamed memory: TEST: pool in use {} MB of budget {} MB, refused {} in the last \
             second, loans {} so far, {}",
            used >> 20,
            budget >> 20,
            refused,
            LOANS.load(Relaxed),
            if paused {
                "paused"
            } else if look.world {
                "the world runs"
            } else {
                "no world"
            }
        );
    }
    let was_starved = s.starved;
    let decision = next_budget(s, &look);
    SHED_BACK.store(s.back, Relaxed);
    // What the end of a pause may cover, from this look's figures of the card.
    FED_MOST.store(fed_most(s, &look), Relaxed);
    let backed_off = s.backed;
    let over_line = s.said.look(backed_off);
    let (owed, shed, hold, room) = (s.owed, s.shed, s.hold, look.room().unwrap_or(0));
    let (starve, starved, late) = (s.starve, s.starved, s.late);
    let (window, turn, most) = (s.window(), s.last, s.own.min(s.cap));
    let bare_most = s.start.saturating_add(STARVE_OVER).min(most);
    drop(guard);
    // What decides a pool turned over, for the minute line (a step's window as it was).
    if let Some(turn) = turn {
        let near = look.near();
        TURN_SEEN[0].fetch_add(1, Relaxed);
        TURN_SEEN[1].fetch_add(u64::from(near), Relaxed);
        TURN_SEEN[2].fetch_add(u64::from(near && look.refused != 0), Relaxed);
        TURN_SEEN[3].fetch_max(turn.handed, Relaxed);
    }
    let turn = turn.unwrap_or_default();
    if backed_off {
        STEPS[2].fetch_add(1, Relaxed);
    }
    // The back-off's line: when the state begins, then once a minute at the most, and its end.
    if over_line != OverLine::Silent {
        let down = match (owed || matches!(decision, Decision::Down(_)), shed, starve) {
            (false, _, _) => "",
            (true, false, _) => ", and one step down in a pause",
            (true, true, false) => ", and one step down while the world runs",
            (true, true, true) => {
                ", and one step down while the world runs once the title leaves a step of its \
                 pool unused and is not starved"
            }
        };
        tracing::info!("{}", over_text(over_line, &look, starve, hold, down));
    }
    if starved {
        STARVED_S.fetch_add(1, Relaxed);
        // A starved title that gets no step, said once for each time it is found so.
        if !was_starved && decision == Decision::Hold {
            let line = starved_held_text(&look, window, turn, most, bare_most);
            tracing::info!("{line}");
        }
    }
    let to = match decision {
        Decision::Hold => return,
        Decision::Up(to) | Decision::Down(to) | Decision::Back(to) => to,
        Decision::Starved { to, .. } => to,
    };
    PENDING_WHY[0].store(room, Relaxed);
    PENDING_WHY[1].store(kept, Relaxed);
    PENDING_WHY[2].store(refused, Relaxed);
    let why = match decision {
        Decision::Back(_) if !starve => WHY_BACK,
        Decision::Back(_) if late => WHY_BACK_LATE,
        Decision::Back(_) => WHY_BACK_STILL,
        Decision::Starved { bare: false, .. } => WHY_STARVED,
        Decision::Starved { bare: true, .. } => WHY_STARVED_BARE,
        _ if paused => WHY_PAUSE,
        _ => WHY_WORLD,
    };
    PENDING_WHY[3].store(why, Relaxed);
    if let Decision::Starved {
        refused,
        looks,
        handed,
        ..
    } = decision
    {
        PENDING_WHY[4].store(look.taken().unwrap_or(0), Relaxed);
        PENDING_WHY[5].store(look.card.map_or(0, |c| c.budget), Relaxed);
        PENDING_WHY[6].store(look.heap_free, Relaxed);
        PENDING_WHY[7].store(refused, Relaxed);
        PENDING_WHY[8].store(u64::from(looks), Relaxed);
        PENDING_WHY[9].store(handed, Relaxed);
        PENDING_WHY[10].store(turn.near, Relaxed);
        PENDING_WHY[11].store(turn.refused, Relaxed);
    }
    PENDING.store(to, Relaxed);
}

/// The line of a card over its target with no kept textures (`line`, not [`OverLine::Silent`]),
/// at the look `l`: the back-off's (`hold`: the looks without a step up; `down`: what it says
/// of a step down), with the back-offs since the last line that had none, or the state's end.
/// `starve`: the heaps' free space is no use of the card for the stepper.
fn over_text(line: OverLine, l: &Look, starve: bool, hold: u32, down: &str) -> String {
    let mb = |bytes: u64| bytes >> 20;
    let card = l.card.unwrap_or(Card {
        target: 0,
        reserve: 0,
        used: 0,
        budget: 0,
    });
    let figures = format!(
        "in use {} MB, target {} MB{}",
        mb(card.used),
        mb(card.target),
        if starve {
            format!(
                "; {} MB without the {} MB free in the texture heaps",
                mb(card.used.saturating_sub(l.heap_free)),
                mb(l.heap_free)
            )
        } else {
            String::new()
        }
    );
    let more = |skipped: u32| match skipped {
        0 => String::new(),
        n => format!("; {n} more back-offs since the last line of this"),
    };
    match line {
        OverLine::Silent => String::new(),
        OverLine::Over { begins, skipped } => format!(
            "streamed memory: the card is over its target with no kept textures ({figures}); no \
             pool budget step up for {hold} s{down} (pool budget {} MB){}{}",
            mb(l.budget),
            more(skipped),
            if begins {
                format!(
                    "; a back-off comes each {OVER_LOOKS} s while this lasts, and this line \
                     once in {OVER_SAID_LOOKS} s at the most"
                )
            } else {
                String::new()
            }
        ),
        OverLine::Ended { skipped } => format!(
            "streamed memory: the card is not over its target with no kept textures any more: \
             no back-off for {OVER_SAID_LOOKS} s ({figures}, kept {} MB; pool budget {} MB){}",
            mb(l.kept),
            mb(l.budget),
            more(skipped)
        ),
    }
}

/// What a starved title's window held, for its lines: the refusals and the looks with one
/// with the pool full, what it tells of a pool turned over (`turn`), and which of the two
/// measures found it starved (the rate of the refusals, [`STARVED_RATE`], or the pool turned
/// over, [`Turn::over`]).
fn starved_by_text(refused: u64, looks: u64, turn: Turn) -> String {
    format!(
        "refused {refused} times at {looks} of the last {STARVED_WINDOW} looks with the pool \
         full, {} hand-outs in the {STARVED_WINDOW}, the pool within {} MB of its budget at {} \
         of them and refused at {} of those: {}",
        turn.handed,
        THRASH_NEAR >> 20,
        turn.near,
        turn.refused,
        if looks >= u64::from(STARVED_LOOKS) && refused_at_rate(refused) {
            format!("refused {STARVED_RATE} times a second or more")
        } else {
            "the pool is turned over".to_owned()
        }
    )
}

/// The line of a starved title that gets no step: the pool budget is at its most (`most`), the
/// pool is not full at this look, or the card has no room for a step and the budget is at what
/// a starved title gets without room (`bare_most`). `window`: the refusals of the stepper's
/// window and its looks with one. `turn`: what the window tells of a pool turned over.
fn starved_held_text(
    l: &Look,
    window: (u64, u32),
    turn: Turn,
    most: u64,
    bare_most: u64,
) -> String {
    let mb = |bytes: u64| bytes >> 20;
    let head = format!(
        "streamed memory: the title is starved ({}; pool in use {} MB of budget {} MB) and gets \
         no step",
        starved_by_text(window.0, u64::from(window.1), turn),
        mb(l.used),
        mb(l.budget)
    );
    if l.budget.saturating_add(STEP) > most {
        return format!("{head}: the budget is at its most ({} MB)", mb(most));
    }
    // A pool turned over gets its step also near the budget ([`THRASH_NEAR`]).
    let slack = if turn.over() { THRASH_NEAR } else { STEP };
    if l.used.saturating_add(slack) < l.budget {
        return format!(
            "{head} at this look: the pool is more than {} MB under its budget",
            mb(slack)
        );
    }
    format!(
        "{head}: the card has no room ({} MB in use without the {} MB free in the texture heaps \
         and the {} MB kept, of the system's budget of {} MB less {} MB) and the budget is not \
         under the {} MB a starved title gets without room",
        mb(l.taken().unwrap_or(0)),
        mb(l.heap_free),
        mb(l.kept),
        mb(l.card.map_or(0, |c| c.budget)),
        mb(STARVE_MARGIN),
        mb(bare_most)
    )
}

/// The line of a starved title's step from `from` to `to` (bytes). `bare`: without room on the
/// card. `why`: what the look that decided it left ([`PENDING_WHY`]): the kept textures at 1,
/// and from 4 the card's use that is no cache and no free heap space, the system's budget for
/// the process, the heaps' free bytes, the refusals of the stepper's window and its looks with
/// one, and the window's hand-outs, its looks with the pool near its budget and those of them
/// with a refusal.
fn starved_step_text(from: u64, to: u64, bare: bool, why: &[u64; WHY_COUNTS]) -> String {
    let [
        _,
        kept,
        _,
        _,
        taken,
        system,
        heap_free,
        refused,
        looks,
        handed,
        near,
        near_refused,
    ] = *why;
    let turn = Turn {
        near,
        refused: near_refused,
        handed,
    };
    let mb = |bytes: u64| bytes >> 20;
    let card = format!(
        "{} MB in use without the {} MB free in the texture heaps and the {} MB kept, of the \
         system's budget of {} MB less {} MB",
        mb(taken),
        mb(heap_free),
        mb(kept),
        mb(system),
        mb(STARVE_MARGIN)
    );
    format!(
        "streamed memory: pool budget raised from {} MB to {} MB for a starved title ({}; {}; no \
         step is given back for {} s)",
        mb(from),
        mb(to),
        starved_by_text(refused, looks, turn),
        if bare {
            format!(
                "the card has no room for it: {card}; a starved title gets up to {} MB past the \
                 start budget also then",
                mb(STARVE_OVER)
            )
        } else {
            format!("the card has room for it: {card}")
        },
        SHED_STUCK_REST_LOOKS
    )
}

/// What [`PauseWatch`] sees at a look: the clock in milliseconds, whether the title is paused, the
/// pool's use and budget, the hand-outs lent and refused so far, and the draws and the frame so
/// far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Seen {
    now: u64,
    paused: bool,
    used: u64,
    budget: u64,
    lent: u64,
    refused: u64,
    drawn: u64,
    frame: u64,
    /// The pool budget the title's global holds (`budget` is the one the layer decided; the
    /// global holds a pause's while the title is paused, [`budgets_now`]), and each category's
    /// use and budgets ([`categories_seen`]; none: not read).
    shown: u64,
    cats: Option<[[u64; 3]; CATEGORIES]>,
    /// The most a hand-out may put the pool's use to now: in a pause what the pause lends up to
    /// ([`loan_limit`], with the pause's raise), else the budget. And the title's own budget
    /// (0: the layer lowered nothing).
    limit: u64,
    own: u64,
    /// So far ([`MAPS_EVER`]): the maps handed out whole and their bytes, the maps given back
    /// and their bytes. And the title's fit so far ([`fit_seen`]; none: not counted).
    maps: [u64; 4],
    fit: Option<[u64; FIT_COUNTS]>,
    /// Whether a pause that stands at its limit has the limit raised ([`pause_raise_on`]).
    raises: bool,
}

/// The look of a pause at which its account so far is said (a pause that ends with the window
/// closed has no end to say), and the shortest pause whose end is said, in milliseconds.
const PAUSE_SAID_LOOKS: u32 = 10;
const PAUSE_SAID_MS: u64 = 3000;
/// The looks from one line of a pause's categories to the next ([`PauseWatch::look`]).
const PAUSE_CATEGORIES_LOOKS: u32 = 20;

/// Every pause's account for the log: what the pool stood at when it began, what was lent and
/// refused in it, and the draws a frame of its picture (the pause menu over a blurred picture has
/// under 100, the map 250 to 400, the pause menu over the stopped world as many as the world).
/// The pauses of 2026-12-24 had no such line: whether the title was refused in them could only be
/// estimated from the minute's count.
#[derive(Debug, Default)]
struct PauseWatch {
    /// The look before this one, and the look at which the pause that runs began (none: no pause).
    last: Seen,
    began: Option<Seen>,
    /// The looks of this pause so far, and the draws a frame at the last of them.
    looks: u32,
    draws: u64,
    /// The looks of this pause in a row with a refusal and the pool at the pause's limit, and
    /// whether the pause was found standing there ([`PAUSE_STUCK_LOOKS`]), which is said once.
    stuck: u32,
    stood: bool,
    /// What this pause lends past the loan for that (0: nothing, and with no pause), for
    /// [`PAUSE_RAISE`]; and the warning of the look, for the caller to take.
    raise: u64,
    warn: Option<String>,
}

static PAUSE_WATCH: Mutex<PauseWatch> = Mutex::new(PauseWatch {
    last: Seen {
        now: 0,
        paused: false,
        used: 0,
        budget: 0,
        lent: 0,
        refused: 0,
        drawn: 0,
        frame: 0,
        shown: 0,
        cats: None,
        limit: 0,
        own: 0,
        maps: [0; 4],
        fit: None,
        raises: false,
    },
    began: None,
    looks: 0,
    draws: 0,
    stuck: 0,
    stood: false,
    raise: 0,
    warn: None,
});

/// What a pause did with the title's maps and what the title's fit did in it, for the pause's
/// lines: `s` now and `b` when the pause began.
fn pause_counts_text(s: &Seen, b: &Seen) -> String {
    let d: [u64; 4] = std::array::from_fn(|i| s.maps[i].saturating_sub(b.maps[i]));
    let fit = match (s.fit, b.fit) {
        (Some(now), Some(then)) => {
            let d = std::array::from_fn(|i| now[i].saturating_sub(then[i]));
            format!("; {}", fit_text(&d))
        }
        // Not counted (every build but a diagnostics build): nothing of it.
        _ => String::new(),
    };
    format!(
        "hand-outs {} ({} MB), given back {} ({} MB){fit}",
        d[0],
        d[1] >> 20,
        d[2],
        d[3] >> 20
    )
}

/// What a pause that stands at its limit does about it ([`PauseWatch::look`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AtLimit {
    /// The limit is under the title's own budget and goes up.
    Raised,
    /// The limit is under the title's own budget and the switch holds it.
    Held,
    /// The limit is the title's own budget.
    Own,
}

/// The warning of a pause that stands at its limit, `seconds` into it: `s` now, `b` when the
/// pause began.
fn at_limit_text(seconds: u64, s: &Seen, b: &Seen, what: AtLimit) -> String {
    let mb = |bytes: u64| bytes >> 20;
    format!(
        "streamed memory: the title is paused for {seconds} s and stands at the pause's limit: \
         refused at each of the last {PAUSE_STUCK_LOOKS} looks (one a second) with the pool in \
         use {} MB of the limit {} MB (the pool budget is {} MB, the title's own {} MB); in \
         this pause {} refused for the budget, {} hand-outs lent past the budget, {}; a page of \
         the pause can stay blank for this; {}",
        mb(s.used),
        mb(s.limit),
        mb(s.budget),
        mb(s.own),
        s.refused.saturating_sub(b.refused),
        s.lent.saturating_sub(b.lent),
        pause_counts_text(s, b),
        match what {
            AtLimit::Raised => format!(
                "the limit goes up by {} MB at each second with a refusal from now on, to at \
                 most the title's own budget, for this pause (SIMONE_STREAM_PAUSE_RAISE=0: the \
                 limit stays)",
                mb(STEP)
            ),
            AtLimit::Held => "the limit stays (SIMONE_STREAM_PAUSE_RAISE=0)".to_owned(),
            AtLimit::Own => "the limit is the title's own budget and is not raised past it: \
                             the title has no more pool than that on its console, so this is \
                             no limit of the layer's"
                .to_owned(),
        }
    )
}

impl PauseWatch {
    /// The lines of the look `s`, with the state moved on: one at the [`PAUSE_SAID_LOOKS`]th look
    /// of a pause, and one at the end of a pause of [`PAUSE_SAID_MS`] or more. Where the
    /// categories were read, each of the two has a line of them after it ([`categories_text`]),
    /// and so has every [`PAUSE_CATEGORIES_LOOKS`]th look of the pause after the first: the end's
    /// is of the pause's last look, as the title stood in the pause.
    ///
    /// A pause that stands at its limit: a look of a pause (after its first, whose refusals can
    /// be the world's) with a refusal since the look before and the pool's use within a step of
    /// what the pause lends up to. [`PAUSE_STUCK_LOOKS`] of them in a row leave one warning for
    /// the pause in `warn` ([`at_limit_text`]). From then on each look of the pause with a
    /// refusal puts `raise` up by a step while the limit is under the title's own budget and
    /// the switch allows (`s.raises`): the pool need not stand within a step of the limit for
    /// that, since one request of more than a step is refused short of it. The pause's end
    /// forgets all of it.
    fn look(&mut self, s: &Seen) -> Vec<String> {
        let mut lines = Vec::new();
        self.warn = None;
        let frames = s.frame.saturating_sub(self.last.frame);
        let draws = s
            .drawn
            .saturating_sub(self.last.drawn)
            .checked_div(frames)
            .unwrap_or(0);
        let mb = |bytes: u64| bytes >> 20;
        if s.paused && self.began.is_none() {
            (self.began, self.looks) = (Some(*s), 0);
        }
        if let Some(b) = self.began {
            let lent = s.lent.saturating_sub(b.lent);
            let refused = s.refused.saturating_sub(b.refused);
            let seconds = s.now.saturating_sub(b.now) / 1000;
            let raised = |raise: u64| match raise {
                0 => String::new(),
                raise => format!("; its limit was raised by {} MB", mb(raise)),
            };
            if s.paused {
                self.looks += 1;
                self.draws = draws;
                let refused_now = s.refused.saturating_sub(self.last.refused);
                let at_limit = self.looks > 1
                    && refused_now > 0
                    && s.limit != 0
                    && s.used.saturating_add(STEP) >= s.limit;
                self.stuck = if at_limit { self.stuck + 1 } else { 0 };
                let may_raise = s.raises && s.limit < s.own;
                if self.stuck >= PAUSE_STUCK_LOOKS && !self.stood {
                    self.stood = true;
                    let what = match (s.limit < s.own, s.raises) {
                        (false, _) => AtLimit::Own,
                        (true, true) => AtLimit::Raised,
                        (true, false) => AtLimit::Held,
                    };
                    self.warn = Some(at_limit_text(seconds, s, &b, what));
                }
                if self.stood && refused_now > 0 && may_raise {
                    // Never past the title's own budget: the limit is under it by this much.
                    self.raise = self.raise.saturating_add(STEP.min(s.own - s.limit));
                }
                if self.looks == PAUSE_SAID_LOOKS {
                    lines.push(format!(
                        "streamed memory: the title is paused for {seconds} s: {draws} draws a \
                         frame, pool in use {} MB of budget {} MB ({} MB of {} MB when the pause \
                         began), {lent} hand-outs lent past the budget and {refused} refused for \
                         the budget in this pause; {}{}",
                        mb(s.used),
                        mb(s.budget),
                        mb(b.used),
                        mb(b.budget),
                        pause_counts_text(s, &b),
                        raised(self.raise)
                    ));
                }
                let due = self.looks >= PAUSE_SAID_LOOKS
                    && (self.looks - PAUSE_SAID_LOOKS).is_multiple_of(PAUSE_CATEGORIES_LOOKS);
                if let (true, Some(cats)) = (due, &s.cats) {
                    lines.push(categories_text(
                        &format!("{seconds} s into a pause"),
                        s.shown,
                        cats,
                    ));
                }
            } else {
                if s.now.saturating_sub(b.now) >= PAUSE_SAID_MS {
                    lines.push(format!(
                        "streamed memory: a pause of {seconds} s ended: pool in use {} MB of \
                         budget {} MB at its start, {} MB of {} MB now; {lent} hand-outs lent \
                         past the budget and {refused} refused for the budget in it; {} draws a \
                         frame at its end; {}{}",
                        mb(b.used),
                        mb(b.budget),
                        mb(s.used),
                        mb(s.budget),
                        self.draws,
                        pause_counts_text(s, &b),
                        raised(self.raise)
                    ));
                    if let Some(cats) = &self.last.cats {
                        lines.push(categories_text(
                            &format!("at the last look of a pause of {seconds} s"),
                            self.last.shown,
                            cats,
                        ));
                    }
                }
                self.began = None;
                (self.stuck, self.stood, self.raise) = (0, false, 0);
            }
        }
        self.last = *s;
        lines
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
    /// The pool budget the layer decided: the title's global, or what is kept aside while the
    /// global holds a pause's ([`PAUSE_DECIDED`], [`Locked::pause_budgets`]). What a hand-out is
    /// judged against, and what a step starts from.
    fn budget(&self) -> u64 {
        match PAUSE_DECIDED.load(Relaxed) {
            0 => self.shown(),
            kept => kept,
        }
    }
    /// The pool budget the title's global holds.
    fn shown(&self) -> u64 {
        // SAFETY: as above.
        unsafe { (self.0.budget as *const u64).read_volatile() }
    }
    /// The pool budget and the category budgets in its ratio, written under the title's lock
    /// this holds: each an aligned eight bytes the title reads at its next use.
    fn write_budgets(&self, pool: u64) {
        let own = OWN_BUDGET.load(Relaxed);
        for (i, category) in OWN_CATEGORIES.iter().enumerate() {
            let at = (self.0.categories + i * 8) as *mut u64;
            // SAFETY: the title's ten budgets, eight bytes each, in its mapped image.
            unsafe { at.write_volatile(category_budget(category.load(Relaxed), own, pool)) };
        }
        // SAFETY: the title's pool budget, eight bytes in its image, as `lower_budget` writes it.
        unsafe { (self.0.budget as *mut u64).write_volatile(pool) };
    }
    /// The layer decided the pool budget `to` (a step, or a step put back). The title's globals
    /// get it and the category budgets in its ratio; while they hold a pause's it is kept aside,
    /// and the globals follow at the end of this call or of the pause ([`Locked::pause_budgets`]).
    fn set_budget(&self, to: u64) {
        if PAUSE_DECIDED.load(Relaxed) != 0 {
            PAUSE_DECIDED.store(to, SeqCst);
        } else {
            self.write_budgets(to);
        }
    }
    /// A pause's budgets ([`budgets_now`]), written under the title's lock this holds, last of
    /// what a hand-out or a release writes ([`Locked::apply_pending`]): a pause's first call
    /// puts the pool budget to what the pause lends up to and the category budgets to the
    /// title's own, a later call follows the loan's limit, and the first call after the pause
    /// (as [`paused_now`] sees it, within 200 ms) writes the decided ones again. A pause with no
    /// hand-out and no release in it gets none; one with none at its end keeps them until the
    /// first call in the world, which is judged against the decided budget as every call is.
    /// The beginning and the end are said.
    fn pause_budgets(&self, paused: bool) {
        let (on, kept) = (PAUSE_BUDGETS.load(Relaxed), PAUSE_DECIDED.load(Relaxed));
        if !on && kept == 0 {
            return;
        }
        let (shown, used, own) = (self.shown(), self.used(), OWN_BUDGET.load(Relaxed));
        let decided = if kept != 0 { kept } else { shown };
        let base = loan_base(SHED.load(Relaxed), PAUSE_BASE.load(Relaxed), used, decided);
        let loan = loan_now();
        match budgets_now(on, paused, kept, shown, base, own, loan) {
            Budgets::Keep => {}
            Budgets::Pause {
                pool,
                decided,
                begins,
            } => {
                if begins {
                    // Kept aside first: a reader without the lock sees the decided budget
                    // ([`decided_budget`]).
                    PAUSE_DECIDED.store(decided, SeqCst);
                    for (i, category) in OWN_CATEGORIES.iter().enumerate() {
                        let at = (self.0.categories + i * 8) as *mut u64;
                        // SAFETY: the title's ten budgets, as in `write_budgets`.
                        unsafe { at.write_volatile(category.load(Relaxed)) };
                    }
                }
                // SAFETY: the title's pool budget, as in `write_budgets`.
                unsafe { (self.0.budget as *mut u64).write_volatile(pool) };
                if begins {
                    tracing::info!(
                        "streamed memory: the title is paused: its pool budget is {} MB while the \
                         pause runs (what the pause lends up to; the budget decided is {} MB) and \
                         its category budgets are its own; pool in use {} MB",
                        pool >> 20,
                        decided >> 20,
                        used >> 20
                    );
                }
            }
            Budgets::World { pool } => {
                // The globals first, then what was kept: as above.
                self.write_budgets(pool);
                PAUSE_DECIDED.store(0, SeqCst);
                tracing::info!(
                    "streamed memory: the pause ended: the title's pool budget is {} MB again \
                     (from {} MB in the pause) and its category budgets are in its ratio; pool \
                     in use {} MB",
                    pool >> 20,
                    shown >> 20,
                    used >> 20
                );
            }
        }
    }
    /// Whether `extra` more bytes pass the pool's budget. While the title is on a pause menu, the map or a
    /// front-end screen (a load that pauses it too: the two set the same flags) and the budget is one
    /// [`lower_budget`] lowered, what [`LOAN`] holds past it (and never
    /// past the title's own) is lent: the title stops evicting the world there, and with the pool full the map's
    /// resources were refused, the map never finishing (upstream issue 376). Once the pause ends the title evicts
    /// back under the budget, as it does after any load.
    fn refuses(&self, extra: u64) -> bool {
        let used = self.used().wrapping_add(extra);
        let budget = self.budget();
        let now_paused = paused_now();
        let paused = || now_paused;
        if used <= budget {
            if !now_paused {
                PAUSE_BASE.store(0, Relaxed);
            }
            if LENDING.load(Relaxed) && !paused() {
                LENDING.store(false, Relaxed);
                tracing::info!(loans = LOANS.load(Relaxed), in_use_mb = self.used() >> 20, budget_mb = budget >> 20, "streamed memory: the pause ended; no more lent past the budget");
            }
            return false;
        }
        let own = OWN_BUDGET.load(Relaxed);
        // The pool's use at the first hand-out of this pause that passes the budget: where the
        // loan starts from, with the shed ([`loan_limit`]).
        let base = if !now_paused {
            PAUSE_BASE.store(0, Relaxed);
            0
        } else if !SHED.load(Relaxed) {
            0
        } else {
            match PAUSE_BASE.load(Relaxed) {
                0 => {
                    PAUSE_BASE.store(self.used().max(1), Relaxed);
                    self.used()
                }
                base => base,
            }
        };
        let loan = loan_now();
        if own == 0 || !paused() || used > loan_limit(budget, base, own, loan) {
            if LENDING.load(Relaxed) && !paused() {
                LENDING.store(false, Relaxed);
                tracing::info!(loans = LOANS.load(Relaxed), in_use_mb = self.used() >> 20, budget_mb = budget >> 20, "streamed memory: the pause ended; no more lent past the budget");
            }
            return true;
        }
        LOANS.fetch_add(1, Relaxed);
        if !LENDING.swap(true, Relaxed) {
            tracing::info!(
                in_use_mb = self.used() >> 20,
                budget_mb = budget >> 20,
                loan_mb = loan >> 20,
                lent_up_to_mb = loan_limit(budget, base, own, loan) >> 20,
                "streamed memory: the title is paused with the pool full; lending past the budget"
            );
        }
        false
    }
    /// Writes the pool budget the stepper decided ([`PENDING`]) and the category budgets in its
    /// ratio, under the title's lock this holds: each an aligned eight bytes the title reads at its
    /// next use. Said. Then a pause's budgets, which stand in the title's globals in place of the
    /// decided ones while the title is paused ([`Locked::pause_budgets`]).
    fn apply_pending(&self) {
        self.apply_test_cut();
        self.apply_step();
        self.cover_pause();
        // One reading of the pause for the two: the end's cover is decided and the globals get
        // the decided budget again in the same call.
        let paused = paused_now();
        self.cover_pause_end(paused);
        self.pause_budgets(paused);
    }
    /// With the cover at a pause's end ([`pause_cover_on`]; [`FED_MOST`] is not 0): the first
    /// hand-out or release after a pause finds the pool's use over the decided budget. The
    /// budget is put up to the first whole step that covers the use, within what the card
    /// holds ([`pause_end_cover`]), under the title's lock this holds and before the globals
    /// get the decided budget again ([`Locked::pause_budgets`]): the title then sees a budget
    /// its use is under, and is not refused everything until it gave back what the pause
    /// loaded. Said.
    fn cover_pause_end(&self, paused: bool) {
        if WAS_PAUSED.load(Relaxed) == paused {
            return;
        }
        WAS_PAUSED.store(paused, Relaxed);
        let (most, own) = (FED_MOST.load(Relaxed), OWN_BUDGET.load(Relaxed));
        if paused || most == 0 || own == 0 {
            return;
        }
        let (from, used) = (self.budget(), self.used());
        let Some(to) = pause_end_cover(from, used, most.min(own)) else {
            return;
        };
        self.set_budget(to);
        STEPS[0].fetch_add(1, Relaxed);
        tracing::info!("{}", pause_end_cover_text(from, to, used, most));
    }
    /// With the shed: the title is paused over a budget whose last step down it has not come under
    /// ([`SHED_BACK`], [`pause_cover`]): the step is put back, under the title's lock this holds,
    /// so that no pause stands with its budgets under the pool's use for a step of the layer's.
    /// Said.
    fn cover_pause(&self) {
        let back = SHED_BACK.load(Relaxed);
        if back == 0 {
            return;
        }
        let (from, own) = (self.budget(), OWN_BUDGET.load(Relaxed));
        let Some(to) = pause_cover(back, from, self.used(), own) else {
            return;
        };
        if !paused_now() {
            return;
        }
        SHED_BACK.store(0, Relaxed);
        self.set_budget(to);
        STEPS[0].fetch_add(1, Relaxed);
        tracing::info!(
            "streamed memory: pool budget put back from {} MB to {} MB at a pause (the title had \
             not come under the step given back while the world ran; pool in use {} MB)",
            from >> 20,
            to >> 20,
            self.used() >> 20
        );
    }
    fn apply_step(&self) {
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
        self.set_budget(to);
        let all: [u64; WHY_COUNTS] = std::array::from_fn(|i| PENDING_WHY[i].load(Relaxed));
        let [room, kept, refused, why, ..] = all;
        if to > from && matches!(why, WHY_STARVED | WHY_STARVED_BARE) {
            STEPS[0].fetch_add(1, Relaxed);
            tracing::info!("{}", starved_step_text(from, to, why == WHY_STARVED_BARE, &all));
        } else if to > from && matches!(why, WHY_BACK | WHY_BACK_STILL | WHY_BACK_LATE) {
            STEPS[0].fetch_add(1, Relaxed);
            tracing::info!(
                "streamed memory: pool budget put back from {} MB to {} MB ({}, and a pool over \
                 its budget is refused everything; pool in use {} MB)",
                from >> 20,
                to >> 20,
                match why {
                    WHY_BACK_STILL => format!(
                        "the pool's use was over its budget and did not fall for {} s of the \
                         world: the title evicts no more",
                        SHED_STUCK_LOOKS
                    ),
                    WHY_BACK_LATE => format!(
                        "the pool's use was over its budget for {} s of the world while it fell",
                        SHED_OVER_LOOKS
                    ),
                    _ => format!(
                        "the pool's use stayed over its budget for {} s of the world",
                        SHED_STUCK_LOOKS
                    ),
                },
                self.used() >> 20
            );
        } else if to > from {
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
                "streamed memory: pool budget lowered from {} MB to {} MB {} (the card was over \
                 its target; card room {} MB, kept {} MB, pool in use {} MB)",
                from >> 20,
                to >> 20,
                if why == WHY_PAUSE {
                    "in a pause"
                } else {
                    "while the world runs"
                },
                room >> 20,
                kept >> 20,
                self.used() >> 20
            );
        }
    }
    /// Test only ([`test_cut`]): writes the budgets a cut under the pool's use, under the title's
    /// lock this holds. Said.
    fn apply_test_cut(&self) {
        if TEST_CUT.load(Relaxed) == 0 {
            return;
        }
        let cut = TEST_CUT.swap(0, Relaxed);
        let Some((_, what)) = test_cut_asked() else {
            return;
        };
        let (from, own) = (self.budget(), OWN_BUDGET.load(Relaxed));
        let to = test_cut_budget(self.used(), cut);
        if cut == 0 || own == 0 || to >= from {
            return;
        }
        if what != CutWhat::Pool {
            for (i, category) in OWN_CATEGORIES.iter().enumerate() {
                let at = (self.0.categories + i * 8) as *mut u64;
                // SAFETY: the title's ten budgets, as in `write_budgets`.
                unsafe { at.write_volatile(category_budget(category.load(Relaxed), own, to)) };
            }
        }
        if what != CutWhat::Categories {
            // SAFETY: the title's pool budget, as in `write_budgets`.
            unsafe { (self.0.budget as *mut u64).write_volatile(to) };
        }
        tracing::warn!(
            "streamed memory: TEST: SIMONE_TEST_PAUSE_BUDGET_CUT_MB put {} {} MB under the pool's \
             use at the start of a pause: pool in use {} MB, budget from {} MB to {} MB",
            match what {
                CutWhat::Both => "the pool budget and the category budgets",
                CutWhat::Pool => "the pool budget (the category budgets stay)",
                CutWhat::Categories => "the category budgets (the pool budget stays)",
            },
            cut >> 20,
            self.used() >> 20,
            from >> 20,
            to >> 20
        );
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
    let bytes = t.used().saturating_sub(before);
    add(MAPS_OUT, 1);
    add(MAPS_OUT_BYTES, bytes);
    MAPS_EVER[0].fetch_add(1, Relaxed);
    MAPS_EVER[1].fetch_add(bytes, Relaxed);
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
    let bytes = before.saturating_sub(t.used());
    add(MAPS_BACK, 1);
    add(MAPS_BACK_BYTES, bytes);
    MAPS_EVER[2].fetch_add(1, Relaxed);
    MAPS_EVER[3].fetch_add(bytes, Relaxed);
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
/// Since the start, for the account of a pause ([`PauseWatch`]): the maps handed out whole and
/// the bytes the title's count went up by for them, the maps given back and the bytes it went
/// down by.
static MAPS_EVER: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

// The title's fit, counted in a diagnostics build. Each stream tick the title fits its owners'
// level caps into the pool's free bytes, and where those are short it lowers the caps of the
// lowest owners until the shortfall is covered (see "A pause's budgets" above). The front end
// detours that one function with the other counts of mip streaming (`apps/simone`
// `hooks::mip_counts`) and tells each call here: relaxed adds, once a call of the fit. A
// release build had the detour for one run (2026-12-26): the function was detoured and the
// title did not call it once in six minutes, also not in a minute with the pool 2 MB under
// its budget and 32,398 refusals a second, where a diagnostics run of 2026-12-24 with the
// budget held (`SIMONE_STREAM_BUDGET_ADAPT=0`) had 65 to 371 calls with a shortfall a frame.
// So it told nothing where it was wanted, and a release build does not detour it: no hook
// without a use.
/// The counts of [`FIT`]: its calls, those with a shortfall, the bytes of their shortfalls,
/// the bytes the lowered caps save, and the calls with a shortfall that lowered nothing.
const FIT_COUNTS: usize = 5;
const FIT_CALLS: usize = 0;
const FIT_SHORT: usize = 1;
const FIT_SHORT_BYTES: usize = 2;
const FIT_LOWERED: usize = 3;
const FIT_NOTHING: usize = 4;
/// The fit's counts since the start, whether its function is detoured, and the counts at the
/// last minute line.
static FIT: [AtomicU64; FIT_COUNTS] = [const { AtomicU64::new(0) }; FIT_COUNTS];
static FIT_HOOKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static FIT_SAID: [AtomicU64; FIT_COUNTS] = [const { AtomicU64::new(0) }; FIT_COUNTS];

/// The title's fit ran: its shortfall in bytes (0: none, it does nothing) and the bytes its
/// lowered caps save.
pub fn fit(shortfall: u64, lowered: u64) {
    FIT[FIT_CALLS].fetch_add(1, Relaxed);
    if shortfall == 0 {
        return;
    }
    FIT[FIT_SHORT].fetch_add(1, Relaxed);
    FIT[FIT_SHORT_BYTES].fetch_add(shortfall, Relaxed);
    if lowered == 0 {
        FIT[FIT_NOTHING].fetch_add(1, Relaxed);
    } else {
        FIT[FIT_LOWERED].fetch_add(lowered, Relaxed);
    }
}

/// The title's fit is detoured: its calls come to [`fit`] from now on.
pub fn fit_hooked() {
    FIT_HOOKED.store(true, Relaxed);
}

/// The fit's counts since the start; none: its function is not detoured.
fn fit_seen() -> Option<[u64; FIT_COUNTS]> {
    FIT_HOOKED
        .load(Relaxed)
        .then(|| std::array::from_fn(|i| FIT[i].load(Relaxed)))
}

/// The fit's counts `d` of a time, for the minute line and a pause's lines.
fn fit_text(d: &[u64; FIT_COUNTS]) -> String {
    format!(
        "the title's fit: {} calls, {} with a shortfall ({} MB a call), {} MB lowered, {} with \
         a shortfall lowered nothing",
        d[FIT_CALLS],
        d[FIT_SHORT],
        d[FIT_SHORT_BYTES].checked_div(d[FIT_SHORT]).unwrap_or(0) >> 20,
        d[FIT_LOWERED] >> 20,
        d[FIT_NOTHING]
    )
}

fn add(i: usize, n: u64) {
    FRAME[i].fetch_add(n, Relaxed);
    // (The frame trace, `SIMONE_FRAME_TRACE`, takes three of them by frame.)
    use crate::frametrace::Count;
    match i {
        MAPS_OUT => crate::frametrace::add(Count::StreamHandOuts, n),
        REFUSED_BUDGET => crate::frametrace::add(Count::StreamRefused, n),
        SYSTEM_NS => crate::frametrace::add(Count::StreamSystemUs, n / 1000),
        _ => {}
    }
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
    /// The stepper's looks, one a second, that found the title starved ([`STARVED_S`]).
    starved: u64,
    /// What decides a pool turned over, in the time covered ([`TURN_SEEN`]).
    turn: [u64; 4],
    /// The title's fit in the time covered ([`FIT`]; none: not counted).
    fit: Option<[u64; FIT_COUNTS]>,
}

/// The minute line's text.
fn minute_text(m: &Minute) -> String {
    use crate::minute::{a_second, mb};
    format!(
        "streamed memory, last minute: in use {} MB of budget {} MB (the title's own {} MB), \
         hand-outs {} ({} MB), given back {} ({} MB), refused for the budget {} ({:.1} a second), \
         maps undone {}, refused for room {}, loans {}, paused {} s; budget steps since the start: \
         {} up, {} down, {} back-offs; starved {} s; turn-over: {} looks, {} with the pool \
         within {} MB of its budget, {} of those with a refusal, at the most {} hand-outs in {} \
         looks{}",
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
        m.starved,
        m.turn[0],
        m.turn[1],
        THRASH_NEAR >> 20,
        m.turn[2],
        m.turn[3],
        STARVED_WINDOW,
        // Where the fit is counted (a diagnostics build).
        m.fit
            .map_or_else(String::new, |fit| format!("; {}", fit_text(&fit))),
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
    let used = unsafe { (t.used as *const u64).read_volatile() };
    // The budget the layer decided (the title's global holds a pause's while it is paused).
    let budget = decided_budget(t);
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
            starved: STARVED_S.swap(0, Relaxed),
            turn: [0, 1, 2, 3].map(|i| TURN_SEEN[i].swap(0, Relaxed)),
            // What the fit did since the last minute line.
            fit: fit_seen().map(|now| {
                std::array::from_fn(|i| now[i].saturating_sub(FIT_SAID[i].swap(now[i], Relaxed)))
            }),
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
        let minute = Minute {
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
            starved: 37,
            turn: [48, 44, 9, 33_204],
            fit: Some([3600, 1200, 1200 * 100 * MIB, 340 * MIB, 15]),
        };
        assert_eq!(
            minute_text(&minute),
            "streamed memory, last minute: in use 2394 MB of budget 2396 MB (the title's own 3977 \
             MB), hand-outs 1200 (300 MB), given back 1100 (290 MB), refused for the budget 90 \
             (1.5 a second), maps undone 2, refused for room 1, loans 7, paused 12 s; budget steps \
             since the start: 4 up, 1 down, 2 back-offs; starved 37 s; turn-over: 48 looks, 44 \
             with the pool within 128 MB of its budget, 9 of those with a refusal, at the most \
             33204 hand-outs in 20 looks; the title's fit: 3600 calls, 1200 with a shortfall \
             (100 MB a call), 340 MB lowered, 15 with a shortfall lowered nothing"
        );
        // A build that does not count the title's fit (a release build) says nothing of it.
        let text = minute_text(&Minute {
            fit: None,
            ..minute
        });
        assert!(text.ends_with("a refusal, at the most 33204 hand-outs in 20 looks"));
    }

    const MIB: u64 = 1 << 20;
    const START: u64 = 2396 * MIB;
    const OWN: u64 = 3977 * MIB;
    /// A loan of 384 MiB, the loan of a pause before one lent up to the title's own budget: what
    /// the tests of a pause's budgets lend (`SIMONE_STREAM_PAUSE_LOAN_MB=384`).
    const PAUSE_LOAN: u64 = 384 * MIB;

    /// A stepper as on a card of 8 GB: the start a third of the card's budget, no cap under the
    /// title's own.
    fn fresh() -> Stepper {
        Stepper {
            start: START,
            own: OWN,
            cap: OWN,
            margin: STEP_MARGIN,
            ..Stepper::default()
        }
    }

    /// The same with the shed on and the starve rule off (`SIMONE_STREAM_BUDGET_STARVE=0`), its
    /// world settled.
    fn shedding() -> Stepper {
        Stepper {
            shed: true,
            ..settled()
        }
    }

    /// The same with the starve rule on too (the default of a run).
    fn starving() -> Stepper {
        Stepper {
            starve: true,
            ..shedding()
        }
    }

    /// A look with the card over its target and nothing kept, the world running.
    fn over_target(budget: u64) -> Look {
        Look {
            card: Some(Card {
                target: 6738 * MIB,
                reserve: 449 * MIB,
                used: 7254 * MIB,
                budget: 7188 * MIB,
            }),
            kept: 0,
            heap_free: 861 * MIB,
            ..wanting(budget)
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
            budget: 7188 * MIB,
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
                budget: 7188 * MIB,
            }),
            kept: 900 * MIB,
            heap_free: 100 * MIB,
            refused: 12,
            handed: 0,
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
    fn the_first_step_up_comes_seven_seconds_into_the_world() {
        // A stand at the start budget with the pool full, the title refused and room on the card:
        // six looks hold, the seventh steps.
        let mut s = fresh();
        let l = wanting(START);
        assert!(all_hold(&looks(&mut s, &l, 6)));
        assert_eq!(next_budget(&mut s, &l), Decision::Up(START + STEP));
        // The same after a pause: the count starts again with the world.
        let paused = Look {
            paused: true,
            world: false,
            ..wanting(START + STEP)
        };
        assert!(all_hold(&looks(&mut s, &paused, 20)));
        let l = wanting(START + STEP);
        assert!(all_hold(&looks(&mut s, &l, 6)));
        assert_eq!(next_budget(&mut s, &l), Decision::Up(START + 2 * STEP));
        // With the pool's use over the budget (a pause's loan not yet evicted) no step up comes,
        // however long the world runs: the shed covers the use instead.
        let mut s = Stepper {
            shed: true,
            ..fresh()
        };
        let over = Look {
            used: START + 10 * MIB,
            ..wanting(START)
        };
        let decisions = looks(&mut s, &over, SHED_STUCK_LOOKS + 3);
        assert!(decisions.iter().all(|d| !matches!(d, Decision::Up(_))));
        assert!(decisions.contains(&Decision::Back(START + STEP)));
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
            budget: 7188 * MIB,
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
                budget: 7188 * MIB,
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
    fn with_the_shed_a_card_over_its_target_gives_the_steps_back_while_the_world_runs() {
        // The session of 2026-12-24: 5 steps above the start, the card over its target, nothing
        // kept. Every step comes back, one every SHED_REST_LOOKS at the most, and none goes below
        // the start.
        let mut s = shedding();
        let (mut budget, mut downs, mut last) = (START + 5 * STEP, Vec::new(), 0u32);
        for look in 1..=400u32 {
            match next_budget(&mut s, &over_target(budget)) {
                Decision::Down(to) => {
                    assert_eq!(to, budget - STEP);
                    assert!(to >= START && to.is_multiple_of(PAGE as u64));
                    assert!(last == 0 || look - last >= SHED_REST_LOOKS);
                    (budget, last) = (to, look);
                    downs.push(look);
                }
                Decision::Up(_) => panic!("a step up with the card over its target"),
                Decision::Back(_) => panic!("a step put back while the title comes under each"),
                Decision::Starved { .. } => panic!("a starved title's step without the rule"),
                Decision::Hold => {}
            }
        }
        assert_eq!((budget, downs.len()), (START, 5));
        // The first one after OVER_LOOKS looks over the target; all five within two minutes.
        assert_eq!(downs[0], OVER_LOOKS);
        assert!(downs[4] <= 120);
        assert!(!s.owed);
    }

    #[test]
    fn with_the_shed_no_step_is_given_back_in_a_pause_or_just_after_one() {
        let budget = START + 2 * STEP;
        let paused = Look {
            paused: true,
            world: false,
            ..over_target(budget)
        };
        let mut s = shedding();
        // A pause of ten minutes with the card over its target: the budget stands, the step stays
        // owed.
        assert!(all_hold(&looks(&mut s, &paused, 600)));
        assert!(s.owed);
        // The world runs again: the loan's eviction first (SHED_SETTLE_LOOKS), then the step.
        assert!(all_hold(&looks(
            &mut s,
            &over_target(budget),
            SHED_SETTLE_LOOKS - 1
        )));
        assert_eq!(
            next_budget(&mut s, &over_target(budget)),
            Decision::Down(START + STEP)
        );
        // Before the world (a load, no player): not down either.
        let mut s = Stepper {
            owed: true,
            ..shedding()
        };
        let load = Look {
            world: false,
            ..over_target(budget)
        };
        assert!(all_hold(&looks(&mut s, &load, 100)));
        // A step owed from a pause, and the card under its target when the world runs again: the
        // step is forgotten, and the budget stands.
        let mut s = shedding();
        assert!(all_hold(&looks(&mut s, &paused, 20)));
        assert!(s.owed);
        let under = Look {
            refused: 0,
            ..wanting(budget)
        };
        assert!(all_hold(&looks(&mut s, &under, 100)));
        assert!(!s.owed);
    }

    #[test]
    fn with_the_shed_a_step_given_back_is_not_taken_again_at_once() {
        let mut s = shedding();
        let budget = START + STEP;
        assert_eq!(
            looks(&mut s, &over_target(budget), OVER_LOOKS).last(),
            Some(&Decision::Down(START))
        );
        // The card has room again at once and the title is refused: no step up for
        // SHED_HOLD_LOOKS.
        let l = wanting(START);
        assert!(all_hold(&looks(
            &mut s,
            &l,
            SHED_HOLD_LOOKS + STEP_UP_LOOKS - 2
        )));
        assert_eq!(next_budget(&mut s, &l), Decision::Up(START + STEP));
        // At the start budget nothing is owed and nothing is given back, however long.
        let mut s = shedding();
        assert!(all_hold(&looks(&mut s, &over_target(START), 500)));
        assert!(!s.owed);
        // A cache of a step or more is the cache's to drop: no shed. Less than a step: shed.
        let mut s = shedding();
        let kept = |kept: u64| Look {
            kept,
            ..over_target(budget)
        };
        assert!(all_hold(&looks(&mut s, &kept(KEPT_NOTHING), 100)));
        assert_eq!(
            looks(&mut s, &kept(KEPT_NOTHING - 1), OVER_LOOKS).last(),
            Some(&Decision::Down(START))
        );
    }

    #[test]
    fn with_the_shed_no_step_is_given_back_while_the_pool_is_over_its_budget() {
        // The pool over the budget (a pause's loan not yet evicted, 2562 MB in use of 2524): a
        // step down now would put the budget further under what the title holds.
        let budget = START + 2 * STEP;
        let over_budget = Look {
            used: budget + 38 * MIB,
            ..over_target(budget)
        };
        let mut s = shedding();
        assert!(all_hold(&looks(&mut s, &over_budget, SHED_STUCK_LOOKS - 1)));
        assert!(s.owed);
        assert_eq!((s.back, s.stuck), (0, SHED_STUCK_LOOKS - 1));
        // The title came under the budget: the step.
        assert_eq!(
            next_budget(&mut s, &over_target(budget)),
            Decision::Down(START + STEP)
        );
        assert_eq!((s.back, s.stuck), (budget, 0));
    }

    #[test]
    fn the_cover_is_the_first_whole_step_at_or_over_the_use() {
        let budget = START + STEP;
        assert_eq!(cover(budget, budget - MIB), budget);
        assert_eq!(cover(budget, budget), budget);
        assert_eq!(cover(budget, budget + 1), budget + STEP);
        assert_eq!(cover(budget, budget + STEP), budget + STEP);
        // 2026-12-24: 2562 MB in use of a budget of 2396 MB (166 MB over) wants three steps.
        assert_eq!(cover(START, START + 166 * MIB), START + 3 * STEP);
        assert_eq!(cover(u64::MAX - 5, u64::MAX), u64::MAX);
    }

    #[test]
    fn with_the_shed_a_world_over_its_budget_gets_a_budget_that_covers_its_use() {
        // The state the session of 2026-12-24 ended in: the pool 166 MB over a budget at its start
        // (steps made in a pause), the world running, every hand-out refused, the card over its
        // target. No step given back is involved (`back` is 0).
        let stuck = Look {
            used: START + 166 * MIB,
            refused: 38_000,
            ..over_target(START)
        };
        let mut s = shedding();
        assert!(all_hold(&looks(&mut s, &stuck, SHED_STUCK_LOOKS - 1)));
        assert_eq!(
            next_budget(&mut s, &stuck),
            Decision::Back(START + 3 * STEP)
        );
        assert_eq!((s.back, s.stuck, s.owed), (0, 0, false));
        assert_eq!((s.rest, s.hold), (SHED_STUCK_REST_LOOKS, SHED_HOLD_LOOKS));
        // The looks of a pause do not count, and a look under the budget starts the count again.
        let mut s = shedding();
        let paused = Look {
            paused: true,
            world: false,
            ..stuck
        };
        assert!(all_hold(&looks(&mut s, &stuck, SHED_STUCK_LOOKS - 1)));
        assert!(all_hold(&looks(&mut s, &paused, 100)));
        assert_eq!(s.stuck, SHED_STUCK_LOOKS - 1);
        assert_eq!(next_budget(&mut s, &over_target(START)), Decision::Hold);
        assert_eq!(s.stuck, 0);
        assert!(all_hold(&looks(&mut s, &stuck, SHED_STUCK_LOOKS - 1)));
        assert_eq!(
            next_budget(&mut s, &stuck),
            Decision::Back(START + 3 * STEP)
        );
        // Never above the title's own budget or the cap: nothing is put back when the budget is
        // there already.
        let mut s = Stepper {
            cap: START + STEP,
            ..shedding()
        };
        assert!(all_hold(&looks(&mut s, &stuck, SHED_STUCK_LOOKS - 1)));
        assert_eq!(next_budget(&mut s, &stuck), Decision::Back(START + STEP));
        let at_cap = Look {
            budget: START + STEP,
            ..stuck
        };
        assert!(all_hold(&looks(&mut s, &at_cap, 3 * SHED_STUCK_LOOKS)));
        // Without the shed (the rules before it) nothing is put back.
        let mut s = settled();
        assert!(all_hold(&looks(&mut s, &stuck, 500)));
    }

    #[test]
    fn with_the_shed_a_step_the_title_does_not_come_under_is_put_back() {
        let budget = START + 2 * STEP;
        let mut s = shedding();
        assert_eq!(
            looks(&mut s, &over_target(budget), OVER_LOOKS).last(),
            Some(&Decision::Down(START + STEP))
        );
        // The title holds what it held (2026-12-24: 2562 MB for 45 s under a budget of 2396 MB).
        let held = Look {
            budget: START + STEP,
            used: budget - MIB,
            ..over_target(START + STEP)
        };
        assert!(all_hold(&looks(&mut s, &held, SHED_STUCK_LOOKS - 1)));
        assert_eq!(next_budget(&mut s, &held), Decision::Back(budget));
        assert_eq!((s.back, s.stuck), (0, 0));
        // No step is given back for SHED_STUCK_REST_LOOKS, with the card over its target all the
        // time; then the next one.
        assert!(all_hold(&looks(
            &mut s,
            &over_target(budget),
            SHED_STUCK_REST_LOOKS - 1
        )));
        assert_eq!(
            next_budget(&mut s, &over_target(budget)),
            Decision::Down(START + STEP)
        );
        // The title that comes under the step in time keeps the lower budget, and the next step
        // follows after the rest.
        let followed = over_target(START + STEP);
        assert!(all_hold(&looks(&mut s, &held, 3)));
        assert_eq!((s.back, s.stuck), (budget, 3));
        assert!(all_hold(&looks(&mut s, &followed, SHED_REST_LOOKS - 3 - 1)));
        assert_eq!((s.back, s.stuck), (0, 0));
        assert_eq!(next_budget(&mut s, &followed), Decision::Down(START));
        // A pause does not count as time the title had: the looks of a pause leave the count.
        let mut s = shedding();
        assert_eq!(
            looks(&mut s, &over_target(budget), OVER_LOOKS).last(),
            Some(&Decision::Down(START + STEP))
        );
        let paused = Look {
            paused: true,
            world: false,
            ..held
        };
        assert!(all_hold(&looks(&mut s, &paused, 600)));
        assert_eq!((s.back, s.stuck), (budget, 0));
        // The pause put the step back (`Locked::cover_pause`): the stepper sees the budget there.
        let covered = Look {
            budget,
            used: budget - MIB,
            ..paused
        };
        assert_eq!(next_budget(&mut s, &covered), Decision::Hold);
        assert_eq!(s.back, 0);
    }

    /// A look of the session of 2026-12-25 (a card of 8 GB, the system's budget 7,188 MB, nothing
    /// kept): the pool `under` bytes under its budget, the title refused `refused` times in the
    /// second, the card at `card_used` by the system's count with `heap_free` of it free inside
    /// the streamed textures' heaps, the world running.
    fn session(budget: u64, under: u64, refused: u64, card_used: u64, heap_free: u64) -> Look {
        Look {
            budget,
            used: budget - under,
            card: Some(Card {
                target: 6738 * MIB,
                reserve: 449 * MIB,
                used: card_used,
                budget: 7188 * MIB,
            }),
            kept: 0,
            heap_free,
            refused,
            // None: the rate of the refusals alone (the hand-outs: `turning`).
            handed: 0,
            paused: false,
            world: true,
        }
    }

    /// `n` looks at a title whose scene needs `need` bytes of pool, on the card of that session
    /// at 21:23 (7,385 MB at the start budget, a byte more for each byte of budget above it):
    /// the title fills the pool up to its need, and is refused 120,000 times a second while the
    /// budget is under that. The budget at the end, and each step with its look.
    fn replay(
        s: &mut Stepper,
        mut budget: u64,
        need: u64,
        heap_free: u64,
        n: u32,
    ) -> (u64, Vec<(u32, Decision)>) {
        let mut steps = Vec::new();
        for look in 1..=n {
            let l = Look {
                used: need.min(budget - MIB),
                refused: if budget < need { 120_000 } else { 0 },
                ..session(budget, 0, 0, 7385 * MIB + (budget - START), heap_free)
            };
            let d = next_budget(s, &l);
            if let Decision::Up(to)
            | Decision::Down(to)
            | Decision::Back(to)
            | Decision::Starved { to, .. } = d
            {
                assert!((START..=OWN).contains(&to) && to.is_multiple_of(PAGE as u64));
                budget = to;
                steps.push((look, d));
            }
        }
        (budget, steps)
    }

    #[test]
    fn with_the_starve_rule_the_shed_takes_only_what_the_title_leaves_unused() {
        // 21:21 of the session: the budget 2,652 MB, the pool at 2,164 MB, the card at 7,372 MB
        // by the system's count, 655 MB of that free inside the texture heaps: 6,717 MB in use,
        // under the target of 6,738 MB. Nothing is owed and nothing is given back. The rules
        // before gave four steps back in a minute, and the card's use stayed.
        let budget = START + 4 * STEP;
        let l = session(budget, 488 * MIB, 0, 7372 * MIB, 655 * MIB);
        let mut s = starving();
        assert!(all_hold(&looks(&mut s, &l, 400)));
        assert!(!s.owed && !s.backed && s.hold == 0);
        let mut s = shedding();
        assert_eq!(
            looks(&mut s, &l, OVER_LOOKS).last(),
            Some(&Decision::Down(budget - STEP))
        );
        // The card over its target also without the heaps' free space (7,700 MB less 655 MB): a
        // step the title leaves unused goes back, as before.
        let over = |budget: u64, under: u64| session(budget, under, 0, 7700 * MIB, 655 * MIB);
        let mut s = starving();
        assert_eq!(
            looks(&mut s, &over(budget, 488 * MIB), OVER_LOOKS).last(),
            Some(&Decision::Down(budget - STEP))
        );
        // The pool a step under the budget, to the byte: the step leaves the budget at the use.
        // A byte less unused: the step stays, however long, and it stays owed.
        let mut s = starving();
        assert_eq!(
            looks(&mut s, &over(budget, STEP), OVER_LOOKS).last(),
            Some(&Decision::Down(budget - STEP))
        );
        let mut s = starving();
        assert!(all_hold(&looks(&mut s, &over(budget, STEP - 1), 400)));
        assert!(s.owed);
        // 21:22:52 of the session: the pool at 2,459 MB of 2,460 MB. The rules before took the
        // step, which left the budget 63 MB under the use, at the start; the title was refused
        // for five minutes from there.
        let full = over(START + STEP, MIB);
        let mut s = starving();
        assert!(all_hold(&looks(&mut s, &full, 400)));
        let mut s = shedding();
        assert_eq!(
            looks(&mut s, &full, OVER_LOOKS).last(),
            Some(&Decision::Down(START))
        );
    }

    #[test]
    fn a_starved_title_is_one_refused_for_fifteen_of_twenty_seconds_with_the_pool_full() {
        // 21:23 to 21:27 of the session: the pool at its start budget, 57,000 to 381,000
        // refusals a second, the card at 7,385 MB with 867 MB of it free in the heaps.
        let starved = |refused: u64| session(START, MIB, refused, 7385 * MIB, 867 * MIB);
        let step = |refused: u64, looks: u32| Decision::Starved {
            to: START + STEP,
            bare: false,
            refused,
            looks,
            handed: 0,
        };
        let mut s = starving();
        assert!(all_hold(&looks(&mut s, &starved(120_000), STARVED_LOOKS - 1)));
        assert!(!s.starved);
        assert_eq!(
            next_budget(&mut s, &starved(120_000)),
            step(15 * 120_000, STARVED_LOOKS)
        );
        // The step leaves no step up held and none owed, and no step is given back for
        // SHED_STUCK_REST_LOOKS. The window starts again.
        assert_eq!((s.rest, s.owed), (SHED_STUCK_REST_LOOKS, false));
        assert_eq!(s.window(), (0, 0));
        // A burst after a load or a turn is no starved title: five seconds at 460,000 a second
        // have the refusals and not the looks.
        let mut s = starving();
        assert!(all_hold(&looks(&mut s, &starved(460_000), 5)));
        assert!(all_hold(&looks(&mut s, &starved(0), 200)));
        // Refusals all the time at the rate of the minutes whose picture was right (10,083 a
        // second at the most): the looks and not the refusals.
        let mut s = starving();
        assert!(all_hold(&looks(&mut s, &starved(10_083), 200)));
        assert!(!s.starved);
        // At the rate itself: starved.
        let mut s = starving();
        assert!(all_hold(&looks(&mut s, &starved(STARVED_RATE), STARVED_WINDOW as u32 - 1)));
        assert_eq!(
            next_budget(&mut s, &starved(STARVED_RATE)),
            step(20 * STARVED_RATE, STARVED_WINDOW as u32)
        );
        // A pause or a load starts the window again: 14 looks, a pause, and 14 looks more are
        // not 15 in a row.
        let mut s = starving();
        let paused = Look {
            paused: true,
            world: false,
            ..starved(120_000)
        };
        assert!(all_hold(&looks(&mut s, &starved(120_000), STARVED_LOOKS - 1)));
        assert_eq!(next_budget(&mut s, &paused), Decision::Hold);
        assert!(all_hold(&looks(&mut s, &starved(120_000), STARVED_LOOKS - 1)));
        assert_eq!(
            next_budget(&mut s, &starved(120_000)),
            step(15 * 120_000, STARVED_LOOKS)
        );
        // Refusals with the pool more than a step under its budget are not for the budget's
        // size: no look of them counts.
        let mut s = starving();
        let roomy = session(START + 4 * STEP, 2 * STEP, 120_000, 7385 * MIB, 867 * MIB);
        assert!(all_hold(&looks(&mut s, &roomy, 200)));
        assert_eq!(s.window(), (0, 0));
        // Without the rule (`SIMONE_STREAM_BUDGET_STARVE=0`) a starved title gets no step.
        let mut s = shedding();
        assert!(all_hold(&looks(&mut s, &starved(381_000), 600)));
    }

    #[test]
    fn a_starved_title_gets_its_steps_back_while_the_heaps_hold_free_space() {
        // The session after its shed: the budget at the start, the scene needs 2,700 MB, 867 MB
        // free in the heaps. The card's use that is no cache and no free space is 6,518 MB, 414
        // MB under the system's budget less the margin: a step every 15 s until the budget
        // covers the need, each with room.
        let mut s = starving();
        let (budget, steps) = replay(&mut s, START, 2700 * MIB, 867 * MIB, 3000);
        assert_eq!(budget, START + 5 * STEP);
        assert_eq!(
            steps.iter().map(|&(look, _)| look).collect::<Vec<_>>(),
            [15, 30, 45, 60, 75]
        );
        assert!(steps
            .iter()
            .all(|&(_, d)| matches!(d, Decision::Starved { bare: false, .. })));
        // The card is over its target now also without the heaps' free space, and the title
        // uses all but 16 MB of the budget: nothing was given back in the 2,925 looks since.
        assert!(s.owed);
        // The start budget of the rules before: the title stays starved, with no step at all.
        let mut s = shedding();
        let (budget, steps) = replay(&mut s, START, 2700 * MIB, 867 * MIB, 3000);
        assert_eq!((budget, steps.len()), (START, 0));
    }

    #[test]
    fn a_starved_title_does_not_run_away_with_the_card() {
        // A scene that needs all the title's own budget, 867 MB free in the heaps: the steps end
        // where the card's use is a step and the margin under the system's budget, at 2,780 MB
        // (the most the session ran with), and stay there.
        let mut s = starving();
        let (budget, steps) = replay(&mut s, START, OWN, 867 * MIB, 5000);
        assert_eq!((budget, steps.len()), (START + 6 * STEP, 6));
        assert!(steps
            .iter()
            .all(|&(_, d)| matches!(d, Decision::Starved { bare: false, .. })));
        // No free space in the heaps and the card over the system's budget: five steps without
        // room (2,716 MB), and no more however long the title is refused.
        let mut s = starving();
        let (budget, steps) = replay(&mut s, START, OWN, 0, 5000);
        assert_eq!((budget, steps.len()), (START + STARVE_OVER, 5));
        assert!(steps
            .iter()
            .all(|&(_, d)| matches!(d, Decision::Starved { bare: true, .. })));
        assert_eq!(steps.last().map(|&(look, _)| look), Some(75));
        // The same with no figures of the card.
        let mut s = starving();
        let blind = Look {
            card: None,
            ..session(START, MIB, 120_000, 0, 0)
        };
        assert_eq!(
            looks(&mut s, &blind, STARVED_LOOKS).last(),
            Some(&Decision::Starved {
                to: START + STEP,
                bare: true,
                refused: 15 * 120_000,
                looks: STARVED_LOOKS,
                handed: 0
            })
        );
        // Never above the cap or the title's own budget, with room or without.
        let mut s = Stepper {
            cap: START + STEP,
            ..starving()
        };
        let (budget, steps) = replay(&mut s, START, OWN, 867 * MIB, 2000);
        assert_eq!((budget, steps.len()), (START + STEP, 1));
        let mut s = Stepper {
            start: OWN - STEP,
            ..starving()
        };
        let (budget, steps) = replay(&mut s, OWN - STEP, OWN + STEP, 0, 2000);
        assert_eq!((budget, steps.len()), (OWN & !0xFFFF, 1));
    }

    #[test]
    fn a_starved_titles_step_does_not_wait_for_a_back_off_or_a_step_owed() {
        // The card over its target by the system's count and by the stepper's: steps up are
        // held and one is owed down. A starved title gets its step all the same.
        let mut s = Stepper {
            hold: SHED_HOLD_LOOKS,
            owed: true,
            ..starving()
        };
        let l = session(START + STEP, MIB, 120_000, 7700 * MIB, 867 * MIB);
        assert!(all_hold(&looks(&mut s, &l, STARVED_LOOKS - 1)));
        assert!(matches!(
            next_budget(&mut s, &l),
            Decision::Starved {
                to,
                bare: false,
                ..
            } if to == START + 2 * STEP
        ));
        assert!(!s.owed);
    }

    #[test]
    fn the_shed_and_a_starved_titles_step_do_not_take_turns() {
        // A scene that needs 2,700 MB, then 2,000 MB, then 2,700 MB again, an hour in all, on a
        // card that is over its target above 2,652 MB.
        let mut s = starving();
        let (budget, up) = replay(&mut s, START, 2700 * MIB, 867 * MIB, 1000);
        assert_eq!((budget, up.len()), (START + 5 * STEP, 5));
        // The need fell: the steps the title leaves unused go back while the card is over its
        // target, and not before SHED_STUCK_REST_LOOKS after the last step up.
        let (budget, down) = replay(&mut s, budget, 2000 * MIB, 867 * MIB, 2000);
        assert_eq!(budget, START + 3 * STEP);
        // No step went under what the title held.
        assert!(down
            .iter()
            .all(|&(_, d)| matches!(d, Decision::Down(to) if to >= 2000 * MIB)));
        assert_eq!(down.len(), 2);
        assert!(1000 + down[0].0 >= up[4].0 + SHED_STUCK_REST_LOOKS);
        assert!(down[1].0 >= down[0].0 + SHED_REST_LOOKS);
        // The need is back: two steps up, and nothing after them. Nine steps in 4,000 s.
        let (budget, again) = replay(&mut s, budget, 2700 * MIB, 867 * MIB, 1000);
        assert_eq!((budget, again.len()), (START + 5 * STEP, 2));
        assert!(again
            .iter()
            .all(|&(_, d)| matches!(d, Decision::Starved { .. })));
    }

    #[test]
    fn with_the_starve_rule_a_pool_over_its_budget_is_covered_once_its_use_stops_falling() {
        // The world after a pause that lent 600 MB: the title evicts 40 MB a second, every
        // hand-out refused meanwhile. `fall` bytes a look, down to `floor` over the budget.
        let run = |s: &mut Stepper, fall: u64, floor: u64, n: u32| {
            let mut used = START + 600 * MIB;
            (1..=n)
                .map(|_| {
                    let l = Look {
                        used,
                        refused: 3_000_000,
                        ..over_target(START)
                    };
                    used = used.saturating_sub(fall).max(START + floor);
                    next_budget(s, &l)
                })
                .collect::<Vec<_>>()
        };
        // It comes under the budget in 15 s: no step, and the budget stays where it was. The
        // rules before covered the use at the sixth look (2,796 MB in use: seven steps).
        let mut s = starving();
        assert!(all_hold(&run(&mut s, 40 * MIB, 0, 15)));
        assert_eq!(next_budget(&mut s, &over_target(START)), Decision::Hold);
        assert_eq!((s.stuck, s.seen, s.long), (0, 0, 0));
        let mut s = shedding();
        assert_eq!(
            run(&mut s, 40 * MIB, 0, SHED_STUCK_LOOKS).last(),
            Some(&Decision::Back(START + 7 * STEP))
        );
        // It evicts down to 100 MB over the budget and keeps that: covered six looks after the
        // use stopped falling, with two steps, and no step is given back for the rest.
        let mut s = starving();
        let decisions = run(&mut s, 40 * MIB, 100 * MIB, 20);
        assert!(all_hold(&decisions[..19]));
        assert_eq!(decisions[19], Decision::Back(START + 2 * STEP));
        assert_eq!((s.rest, s.late), (SHED_STUCK_REST_LOOKS, false));
        // A use that falls by less than EVICTING a look is one that stays.
        let mut s = starving();
        assert_eq!(
            run(&mut s, EVICTING - 1, 0, SHED_STUCK_LOOKS).last(),
            Some(&Decision::Back(START + 9 * STEP))
        );
        // A title that evicts 8 MB a second is not refused everything for longer than
        // SHED_OVER_LOOKS: what is left then (368 MB over) is covered.
        let mut s = starving();
        let decisions = run(&mut s, EVICTING, 0, SHED_OVER_LOOKS);
        assert!(all_hold(&decisions[..SHED_OVER_LOOKS as usize - 1]));
        assert_eq!(decisions.last(), Some(&Decision::Back(START + 6 * STEP)));
        assert!(s.late);
        // The looks of a pause do not count, as before.
        let mut s = starving();
        let held = Look {
            used: START + 100 * MIB,
            ..over_target(START)
        };
        let paused = Look {
            paused: true,
            world: false,
            ..held
        };
        assert!(all_hold(&looks(&mut s, &held, SHED_STUCK_LOOKS - 1)));
        assert!(all_hold(&looks(&mut s, &paused, 100)));
        assert_eq!(next_budget(&mut s, &held), Decision::Back(START + 2 * STEP));
    }

    #[test]
    fn each_step_of_a_starved_title_has_its_line() {
        // The card's use and the heaps' free bytes in MB, the window's refusals with the pool
        // full and its looks with one, and what the window tells of a pool turned over.
        let why = |taken: u64, heap_free: u64, (refused, looks): (u64, u64), t: Turn| {
            [
                0,
                0,
                120_000,
                WHY_STARVED,
                taken * MIB,
                7188 * MIB,
                heap_free * MIB,
                refused,
                looks,
                t.handed,
                t.near,
                t.refused,
            ]
        };
        let rate = ((1_800_000, 15), turn(15, 15, 3_000));
        assert_eq!(
            starved_step_text(START, START + STEP, false, &why(6518, 867, rate.0, rate.1)),
            "streamed memory: pool budget raised from 2396 MB to 2460 MB for a starved title \
             (refused 1800000 times at 15 of the last 20 looks with the pool full, 3000 \
             hand-outs in the 20, the pool within 128 MB of its budget at 15 of them and \
             refused at 15 of those: refused 20000 times a second or more; the card has room \
             for it: 6518 MB in use without the 867 MB free in the texture heaps and the 0 MB \
             kept, of the system's budget of 7188 MB less 256 MB; no step is given back for 900 \
             s)"
        );
        assert_eq!(
            starved_step_text(START, START + STEP, true, &why(7385, 0, rate.0, rate.1)),
            "streamed memory: pool budget raised from 2396 MB to 2460 MB for a starved title \
             (refused 1800000 times at 15 of the last 20 looks with the pool full, 3000 \
             hand-outs in the 20, the pool within 128 MB of its budget at 15 of them and \
             refused at 15 of those: refused 20000 times a second or more; the card has no room \
             for it: 7385 MB in use without the 0 MB free in the texture heaps and the 0 MB \
             kept, of the system's budget of 7188 MB less 256 MB; a starved title gets up to \
             320 MB past the start budget also then; no step is given back for 900 s)"
        );
        // The step of a title that turns its pool over says that measure (a run of 2026-12-26:
        // 33,000 hand-outs in 20 s and the refusals in bursts).
        let from = START + 3 * STEP;
        assert_eq!(
            starved_step_text(
                from,
                from + STEP,
                true,
                &why(6911, 0, (28_000, 4), turn(20, 4, 33_000))
            ),
            "streamed memory: pool budget raised from 2588 MB to 2652 MB for a starved title \
             (refused 28000 times at 4 of the last 20 looks with the pool full, 33000 hand-outs \
             in the 20, the pool within 128 MB of its budget at 20 of them and refused at 4 of \
             those: the pool is turned over; the card has no room for it: 6911 MB in use \
             without the 0 MB free in the texture heaps and the 0 MB kept, of the system's \
             budget of 7188 MB less 256 MB; a starved title gets up to 320 MB past the start \
             budget also then; no step is given back for 900 s)"
        );
        // Also with a refusal at 15 looks, under the rate (the run of 7,449 a second).
        let slow = why(6911, 0, (111_735, 15), turn(15, 15, 54_750));
        assert!(
            starved_step_text(from, from + STEP, true, &slow)
                .contains("refused at 15 of those: the pool is turned over; the card has no")
        );
        // A starved title that gets no step says why.
        let l = session(START + STARVE_OVER, MIB, 120_000, 7385 * MIB, 0);
        assert_eq!(
            starved_held_text(
                &l,
                (2_400_000, 20),
                turn(20, 20, 40_000),
                OWN,
                START + STARVE_OVER
            ),
            "streamed memory: the title is starved (refused 2400000 times at 20 of the last 20 \
             looks with the pool full, 40000 hand-outs in the 20, the pool within 128 MB of its \
             budget at 20 of them and refused at 20 of those: refused 20000 times a second or \
             more; pool in use 2715 MB of budget 2716 MB) and gets no step: the card has no \
             room (7385 MB in use without the 0 MB free in the texture heaps and the 0 MB kept, \
             of the system's budget of 7188 MB less 256 MB) and the budget is not under the \
             2716 MB a starved title gets without room"
        );
        let over = turn(20, 20, 73_000);
        let text = starved_held_text(&l, (148_980, 20), over, START + STARVE_OVER, START);
        assert!(text.contains("73000 hand-outs in the 20, the pool within 128 MB of its budget"));
        assert!(text.contains("of those: the pool is turned over; pool in use 2715 MB"));
        assert!(text.ends_with("and gets no step: the budget is at its most (2716 MB)"));
        // The pool under its budget at the look: by more than a step, or by more than what a
        // pool turned over can be under it.
        let low = session(START + STEP, 65 * MIB, 0, 6500 * MIB, 0);
        let text = starved_held_text(&low, (2_400_000, 20), turn(20, 20, 0), OWN, OWN);
        assert!(text.ends_with("at this look: the pool is more than 64 MB under its budget"));
        let low = session(START + STEP, 129 * MIB, 0, 6500 * MIB, 0);
        let text = starved_held_text(&low, (28_000, 4), turn(15, 4, 33_000), OWN, OWN);
        assert!(text.ends_with("at this look: the pool is more than 128 MB under its budget"));
    }

    /// What a window tells of a pool turned over.
    fn turn(near: u64, refused: u64, handed: u64) -> Turn {
        Turn {
            near,
            refused,
            handed,
        }
    }

    /// A look of the runs of 2026-12-26 (a card of 8 GB, the system's budget 7,170 MB, nothing
    /// kept and nothing free in the heaps): the pool `under` bytes under its budget, the title
    /// refused `refused` times and handed `handed` maps in the second, the card at `card_used`
    /// by the system's count, the world running. At 6,911 MB the card is over its target and
    /// has no room for a step ([`Look::spare`]: 3 MB).
    fn turning(budget: u64, under: u64, refused: u64, handed: u64, card_used: u64) -> Look {
        let l = session(budget, under, refused, card_used, 0);
        Look {
            handed,
            card: l.card.map(|c| Card {
                budget: 7170 * MIB,
                ..c
            }),
            ..l
        }
    }

    #[test]
    fn a_title_that_turns_its_pool_over_is_starved_at_a_rate_of_refusals_under_the_rules() {
        // The run of 2026-12-26 after its three steps: the pool at 2,587 of 2,588 MB for two
        // minutes, 7,449 refusals and 3,650 hand-outs a second (218,969 hand-outs of 22,187
        // MB in the minute), the card with no room. By the rate of its refusals alone it is
        // not starved (149,000 in 20 s of the 400,000), and that run got no fourth step.
        let at = START + 3 * STEP;
        let mut s = starving();
        assert!(all_hold(&looks(
            &mut s,
            &turning(at, MIB, 7_449, 0, 6911 * MIB),
            200
        )));
        assert!(!s.starved);
        assert_eq!(s.window(), (20 * 7_449, 20));
        // With its hand-outs it is: the fourth step, to 2,652 MB, at the fifteenth look.
        let mut s = starving();
        let over = turning(at, MIB, 7_449, 3_650, 6911 * MIB);
        assert!(all_hold(&looks(&mut s, &over, STARVED_LOOKS - 1)));
        assert_eq!(
            next_budget(&mut s, &over),
            Decision::Starved {
                to: 2652 * MIB,
                bare: true,
                refused: 15 * 7_449,
                looks: STARVED_LOOKS,
                handed: 15 * 3_650,
            }
        );
        assert_eq!((s.rest, s.owed), (SHED_STUCK_REST_LOOKS, false));
        assert_eq!((s.window(), s.turn()), ((0, 0), Turn::default()));
        // The run that got that step (2026-12-25): the pool at 2,588 of 2,652 MB, 1,227
        // hand-outs in the minute and no refusal. No step more, and none given back.
        let fed = turning(2652 * MIB, STEP, 0, 20, 6911 * MIB);
        assert!(all_hold(&looks(&mut s, &fed, 200)));
        assert!(!s.starved);
        assert_eq!((s.window(), s.turn()), ((0, 0), turn(20, 0, 20 * 20)));
    }

    #[test]
    fn a_pool_turned_over_with_its_refusals_in_bursts_is_starved() {
        // A later run of 2026-12-26, never found starved by a refusal at 15 of 20 looks: the
        // budget at 2,588 MB, 33,000 hand-outs in 20 s, the use 15 to 60 MB under the budget
        // as textures go back, and a refusal at 4 of 20 looks. The card with no room.
        let at = START + 3 * STEP;
        let burst = |under: [u64; 4], card_used: u64, look: u32| {
            let refused = if look.is_multiple_of(5) { 7_000 } else { 0 };
            let under = under[look as usize % 4] * MIB;
            turning(at, under, refused, 1_650, card_used)
        };
        let tight = |look: u32| burst([15, 60, 30, 45], 6911 * MIB, look);
        let mut s = starving();
        for look in 0..STARVED_LOOKS - 1 {
            let decision = next_budget(&mut s, &tight(look));
            assert_eq!(decision, Decision::Hold, "look {look}");
            assert!(!s.starved);
        }
        // The fifteenth look: the pool near its budget at 15 looks, three of them with a
        // refusal, and 24,750 hand-outs. The fourth step, to 2,652 MB.
        assert_eq!(
            next_budget(&mut s, &tight(STARVED_LOOKS - 1)),
            Decision::Starved {
                to: 2652 * MIB,
                bare: true,
                refused: 3 * 7_000,
                looks: 3,
                handed: 15 * 1_650,
            }
        );
        assert_eq!(s.last, Some(turn(15, 3, 15 * 1_650)));
        assert_eq!((s.window(), s.turn()), ((0, 0), Turn::default()));
        // The use more than a step under the budget at every second look, and at the look
        // that decides (120 MB): the same step, here with room on the card (a card over its
        // target has the shed take a step where the use is a step under the budget and the
        // title is not found starved yet). One of the three refusals had the pool full.
        let loose = |look: u32| burst([100, 20, 120, 40], 6500 * MIB, look);
        let mut s = starving();
        for look in 0..STARVED_LOOKS - 1 {
            let decision = next_budget(&mut s, &loose(look));
            assert_eq!(decision, Decision::Hold, "look {look}");
        }
        assert_eq!(
            next_budget(&mut s, &loose(STARVED_LOOKS - 1)),
            Decision::Starved {
                to: 2652 * MIB,
                bare: false,
                refused: 7_000,
                looks: 1,
                handed: 15 * 1_650,
            }
        );
        // Found starved with the budget where a starved title gets no step more, the pool
        // counts as starved for the shed at every look from the fifteenth on.
        let most = START + STARVE_OVER;
        let mut s = starving();
        for look in 0..200 {
            let l = Look {
                budget: most,
                used: most - 30 * MIB,
                ..burst([30; 4], 6911 * MIB, look)
            };
            assert_eq!(next_budget(&mut s, &l), Decision::Hold, "look {look}");
            assert_eq!(s.starved, look >= STARVED_LOOKS - 1, "look {look}");
        }
    }

    #[test]
    fn a_calm_scene_or_a_fast_drive_does_not_turn_its_pool_over() {
        let at = START + 4 * STEP;
        // A stand with room (2026-12-25, a budget of 2,652 MB): 785 to 894 hand-outs in 20 s,
        // none refused. Also with the pool full to within a step, and with a refusal at
        // every look.
        for (under, refused) in [(200 * MIB, 0), (30 * MIB, 0), (30 * MIB, 1)] {
            let mut s = starving();
            let calm = turning(at, under, refused, 45, 6500 * MIB);
            assert!(all_hold(&looks(&mut s, &calm, 200)), "{under} {refused}");
            assert!(!s.starved);
            assert_eq!(s.turn().handed, 20 * 45);
        }
        // A stand at 2,637 MB of a budget of 3,200 MB: 544 hand-outs in 20 s, none refused.
        let mut s = starving();
        let wide = turning(3200 * MIB, 563 * MIB, 0, 27, 6500 * MIB);
        assert!(all_hold(&looks(&mut s, &wide, 200)));
        assert_eq!((s.turn(), s.starved), (turn(0, 0, 20 * 27), false));
        // A fast drive with room in the pool (166 MB free): 13,372 hand-outs in 20 s at the
        // most, and a refusal now and then. No look of it has the pool near its budget.
        let mut s = starving();
        let drive = turning(at, 166 * MIB, 90, 669, 6500 * MIB);
        assert!(all_hold(&looks(&mut s, &drive, 200)));
        assert_eq!(s.window(), (0, 0));
        assert_eq!((s.turn(), s.starved), (turn(0, 0, 20 * 669), false));
        // The same drive with the pool full and nothing refused: the hand-outs, the looks
        // near the budget and none with a refusal.
        let mut s = starving();
        let drive = turning(at, MIB, 0, 669, 6500 * MIB);
        assert!(all_hold(&looks(&mut s, &drive, 200)));
        assert_eq!((s.turn(), s.starved), (turn(20, 0, 20 * 669), false));
        // The pool turned over and a refusal at 2 of every 20 looks: a scene that streams
        // fast through its pool and is refused now and then is not starved.
        let mut s = starving();
        for look in 0..200u32 {
            let refused = if look.is_multiple_of(10) { 7_449 } else { 0 };
            let l = turning(at, MIB, refused, 3_650, 6911 * MIB);
            assert_eq!(next_budget(&mut s, &l), Decision::Hold, "look {look}");
            assert!(!s.starved);
        }
        assert_eq!(s.turn(), turn(20, 2, 20 * 3_650));
        // The same drive refused at every look, the pool near its budget at 14 of every 20
        // looks and 166 MB under it at the others: the looks are not there.
        let mut s = starving();
        for look in 0..200u32 {
            let under = if look % 20 < 14 { MIB } else { 166 * MIB };
            let l = turning(at, under, 7_449, 669, 6500 * MIB);
            assert_eq!(next_budget(&mut s, &l), Decision::Hold, "look {look}");
            assert!(!s.starved);
        }
        // A drive with the pool 2 MB under its budget and 906 refusals a second (2026-12-26):
        // 5,678 hand-outs in 20 s are a pool that is full and not one turned over.
        let mut s = starving();
        let slow = turning(at, 2 * MIB, 906, 283, 6911 * MIB);
        assert!(all_hold(&looks(&mut s, &slow, 200)));
        assert_eq!((s.turn(), s.starved), (turn(20, 20, 20 * 283), false));
        // Refused at every look with the pool full and few hand-outs (a minute of the session
        // of seven hours had 4,258 in 20 s): one under the count is not starved, the count is,
        // once the window has it.
        let mut s = starving();
        let few = turning(at - STEP, MIB, 5_000, 499, 6911 * MIB);
        assert!(all_hold(&looks(&mut s, &few, 200)));
        assert!(!s.starved);
        let mut s = starving();
        let enough = turning(at - STEP, MIB, 5_000, 500, 6911 * MIB);
        assert!(all_hold(&looks(&mut s, &enough, STARVED_WINDOW as u32 - 1)));
        assert_eq!(
            next_budget(&mut s, &enough),
            Decision::Starved {
                to: at,
                bare: true,
                refused: 20 * 5_000,
                looks: STARVED_WINDOW as u32,
                handed: THRASH_HANDED,
            }
        );
    }

    #[test]
    fn a_title_that_turns_its_pool_over_gets_no_more_than_a_starved_title() {
        // Five steps past the start (2,716 MB) and no room on the card: starved, and no step.
        let most = START + STARVE_OVER;
        let mut s = starving();
        let bare = turning(most, MIB, 7_449, 3_650, 6911 * MIB);
        assert!(all_hold(&looks(&mut s, &bare, 200)));
        assert!(s.starved);
        // With a step of room under the system's budget less the margin: the step, with room.
        let mut s = starving();
        let roomy = turning(most, MIB, 7_449, 3_650, 6500 * MIB);
        assert!(all_hold(&looks(&mut s, &roomy, STARVED_LOOKS - 1)));
        assert_eq!(
            next_budget(&mut s, &roomy),
            Decision::Starved {
                to: most + STEP,
                bare: false,
                refused: 15 * 7_449,
                looks: STARVED_LOOKS,
                handed: 15 * 3_650,
            }
        );
        // Never above the cap.
        let at = START + 3 * STEP;
        let over = turning(at, MIB, 7_449, 3_650, 6911 * MIB);
        let mut s = Stepper {
            cap: at,
            ..starving()
        };
        assert!(all_hold(&looks(&mut s, &over, 200)));
        assert!(s.starved);
        // Without the rule (`SIMONE_STREAM_BUDGET_STARVE=0`) no step, also with that room.
        let mut s = shedding();
        let roomy = turning(at, MIB, 7_449, 3_650, 6500 * MIB);
        assert!(all_hold(&looks(&mut s, &roomy, 200)));
        assert!(!s.starved);
    }

    #[test]
    fn the_shed_takes_a_title_that_turns_its_pool_over_for_starved() {
        // The card over its target and a step owed, the budget where a starved title gets no
        // step more. Then the pool stands a step under its budget, to the byte: full for the
        // window, and unused for the shed. `handed`: the hand-outs a second.
        let run = |handed: u64| {
            let mut s = starving();
            let full = turning(START + STARVE_OVER, MIB, 7_449, handed, 6911 * MIB);
            assert!(all_hold(&looks(&mut s, &full, STARVED_WINDOW as u32)));
            assert!(s.owed);
            let edge = Look {
                used: full.budget - STEP,
                ..full
            };
            looks(&mut s, &edge, 5)
        };
        // By the rate of the refusals alone the title is not starved, and the shed takes
        // the step.
        assert_eq!(run(0)[0], Decision::Down(START + 4 * STEP));
        // Turning its pool over it is, and the shed leaves the step.
        assert!(all_hold(&run(3_650)));
    }

    #[test]
    fn every_pause_has_its_account_at_ten_seconds_and_at_its_end() {
        let at = |second: u64, paused: bool, drawn: u64| Seen {
            now: second * 1000,
            paused,
            used: 2562 * MIB,
            budget: if paused { START } else { START + 2 * STEP },
            lent: if paused { 1100 + second } else { 1100 },
            refused: 7 * second,
            drawn,
            frame: second * 25,
            // The categories not read: the two lines of the account alone.
            ..Seen::default()
        };
        // 5,276 draws a frame while the world runs and in the pause, as on 2026-12-24.
        let mut w = PauseWatch::default();
        let mut drawn = 0;
        let mut lines = Vec::new();
        for second in 1..=60u64 {
            drawn += 25 * 5276;
            let paused = (10..55).contains(&second);
            let said = w.look(&at(second, paused, drawn));
            lines.extend(said.into_iter().map(|l| (second, l)));
        }
        assert_eq!(lines.len(), 2, "{lines:?}");
        // The tenth look of the pause.
        assert_eq!(lines[0].0, 19);
        assert!(
            lines[0]
                .1
                .contains("is paused for 9 s: 5276 draws a frame, pool in use 2562 MB")
        );
        assert!(
            lines[0]
                .1
                .contains("of budget 2396 MB (2562 MB of 2396 MB when the pause began)")
        );
        assert!(
            lines[0]
                .1
                .contains("9 hand-outs lent past the budget and 63 refused")
        );
        // The end of the pause, with what it was lent and refused.
        assert_eq!(lines[1].0, 55);
        assert!(
            lines[1]
                .1
                .starts_with("streamed memory: a pause of 45 s ended: pool in use 2562")
        );
        assert!(
            lines[1]
                .1
                .contains("2562 MB of 2524 MB now; 0 hand-outs lent")
        );
        assert!(
            lines[1]
                .1
                .contains("315 refused for the budget in it; 5276 draws a frame at its end; ")
        );
        // The maps of the pause follow (none here; the fit is not counted, so nothing of it).
        let end = "5276 draws a frame at its end; hand-outs 0 (0 MB), given back 0 (0 MB)";
        assert!(lines[1].1.ends_with(end));
        assert!(lines[0].1.ends_with(
            "63 refused for the budget in this pause; hand-outs 0 (0 MB), given back 0 (0 MB)"
        ));
        // A pause with the menu up (80 draws a frame) says the same two, and one of under three
        // seconds says nothing.
        let mut w = PauseWatch::default();
        let (mut drawn, mut lines) = (0, Vec::new());
        for second in 1..=40u64 {
            let paused = (10..30).contains(&second) || second == 35;
            drawn += 25 * if paused { 80 } else { 5276 };
            lines.extend(w.look(&at(second, paused, drawn)));
        }
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains("is paused for 9 s: 80 draws a frame"));
        assert!(lines[1].starts_with("streamed memory: a pause of 20 s ended"));
        assert!(lines[1].contains("refused for the budget in it; 80 draws a frame at its end; "));
    }

    /// The title's globals as [`Locked::pause_budgets`] keeps them, without the title: the pool
    /// budget global and what is kept aside ([`PAUSE_DECIDED`]).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Globals {
        shown: u64,
        kept: u64,
    }

    impl Globals {
        /// The budget the layer decided, as [`Locked::budget`].
        fn decided(&self) -> u64 {
            if self.kept != 0 {
                self.kept
            } else {
                self.shown
            }
        }
        /// A step, as [`Locked::set_budget`].
        fn step(&mut self, to: u64) {
            if self.kept != 0 {
                self.kept = to;
            } else {
                self.shown = to;
            }
        }
        /// A hand-out or a release, as [`Locked::pause_budgets`]; what it decided.
        fn call(&mut self, on: bool, paused: bool, base: u64) -> Budgets {
            let now = budgets_now(on, paused, self.kept, self.shown, base, OWN, PAUSE_LOAN);
            match now {
                Budgets::Keep => {}
                Budgets::Pause { pool, decided, .. } => (self.shown, self.kept) = (pool, decided),
                Budgets::World { pool } => (self.shown, self.kept) = (pool, 0),
            }
            now
        }
    }

    #[test]
    fn a_pause_shows_the_title_the_budget_its_loan_reaches_and_the_world_the_decided_one() {
        const LOAN: u64 = PAUSE_LOAN;
        let mut g = Globals {
            shown: START,
            kept: 0,
        };
        // The world: nothing to write, at any call.
        assert_eq!(g.call(true, false, 0), Budgets::Keep);
        // The shop menu of 2026-12-25: paused with 2480 MB in use of a budget of 2396 MB. The
        // title's free pages were negative for the whole pause; now its pool budget is what the
        // loan reaches, and the decided one is kept aside.
        let base = 2480 * MIB;
        assert_eq!(
            g.call(true, true, base),
            Budgets::Pause {
                pool: base + LOAN,
                decided: START,
                begins: true
            }
        );
        assert_eq!((g.shown, g.decided()), (base + LOAN, START));
        // What the title is shown is what a hand-out is lent up to, not more.
        assert_eq!(g.shown, loan_limit(g.decided(), base, OWN, LOAN));
        // The next calls of the pause write nothing.
        for _ in 0..3 {
            assert_eq!(g.call(true, true, base), Budgets::Keep);
        }
        // A step in the pause (down without the shed, or a step put back) moves the decided
        // budget and not the title's global. Where the loan starts from the use, over both
        // budgets, its limit stays and nothing is written.
        g.step(START + STEP);
        assert_eq!((g.shown, g.decided()), (base + LOAN, START + STEP));
        assert_eq!(g.call(true, true, base), Budgets::Keep);
        // Where the step moves the loan's limit, the title's global follows at the same call.
        g.step(START + 2 * STEP);
        assert_eq!(
            g.call(true, true, 0),
            Budgets::Pause {
                pool: START + 2 * STEP + LOAN,
                decided: START + 2 * STEP,
                begins: false
            }
        );
        // The loan's base moves (the first hand-out past the budget names it): followed too.
        assert_eq!(
            g.call(true, true, START + 3 * STEP),
            Budgets::Pause {
                pool: START + 3 * STEP + LOAN,
                decided: START + 2 * STEP,
                begins: false
            }
        );
        // The pause ended: the first call writes the decided budget, with the step made in the
        // pause, and the categories in its ratio; after it nothing.
        assert_eq!(
            g.call(true, false, 0),
            Budgets::World {
                pool: START + 2 * STEP
            }
        );
        assert_eq!((g.shown, g.kept), (START + 2 * STEP, 0));
        assert_eq!(g.call(true, false, 0), Budgets::Keep);
        // A shed while the world runs after it is a plain step, and the next pause starts from it.
        g.step(START + STEP);
        assert_eq!((g.shown, g.kept), (START + STEP, 0));
        assert_eq!(
            g.call(true, true, 0),
            Budgets::Pause {
                pool: START + STEP + LOAN,
                decided: START + STEP,
                begins: true
            }
        );
        // A pause with no call at its end: the first call in the world puts the decided back.
        assert_eq!(
            g.call(true, false, 0),
            Budgets::World { pool: START + STEP }
        );
    }

    #[test]
    fn a_pause_never_shows_more_than_the_titles_own_budget_or_than_is_lent() {
        const LOAN: u64 = PAUSE_LOAN;
        for decided in [START, START + 5 * STEP, OWN - STEP, OWN - MIB, OWN] {
            for base in [0, decided - MIB, decided + MIB, decided + 2000 * MIB] {
                let Budgets::Pause {
                    pool,
                    decided: d,
                    begins,
                } = budgets_now(true, true, 0, decided, base, OWN, LOAN)
                else {
                    panic!("a pause begins at {decided} from {base}");
                };
                assert!(begins && d == decided);
                assert!(pool >= decided && pool <= OWN);
                assert_eq!(pool, loan_limit(decided, base, OWN, LOAN));
            }
        }
        // No loan (`SIMONE_STREAM_PAUSE_LOAN_MB=0`): the pool budget stays the decided one, and
        // the category budgets are still the title's own in the pause.
        assert_eq!(
            budgets_now(true, true, 0, START, 0, OWN, 0),
            Budgets::Pause {
                pool: START,
                decided: START,
                begins: true
            }
        );
        // The layer lowered nothing (no budget of the title's kept): nothing in a pause.
        assert_eq!(budgets_now(true, true, 0, OWN, 0, 0, LOAN), Budgets::Keep);
    }

    #[test]
    fn the_switch_and_a_test_cut_leave_the_lowered_budgets_in_a_pause() {
        // On unless `0`; never with a test cut, which needs the budgets under the use.
        assert!(pause_budgets_on(None, false));
        assert!(pause_budgets_on(Some("1"), false));
        assert!(pause_budgets_on(Some("x"), false));
        assert!(!pause_budgets_on(Some("0"), false));
        assert!(!pause_budgets_on(Some(" 0 "), false));
        assert!(!pause_budgets_on(None, true));
        assert!(!pause_budgets_on(Some("1"), true));
        // Off: a pause writes nothing, whatever the pool's use.
        let mut g = Globals {
            shown: START,
            kept: 0,
        };
        for paused in [true, true, false, true, false] {
            assert_eq!(g.call(false, paused, 2480 * MIB), Budgets::Keep);
        }
        assert_eq!((g.shown, g.kept), (START, 0));
        // Budgets of a pause that stand with it off are put back, paused or not.
        for paused in [true, false] {
            let mut g = Globals {
                shown: START + PAUSE_LOAN,
                kept: START,
            };
            assert_eq!(g.call(false, paused, 0), Budgets::World { pool: START });
            assert_eq!((g.shown, g.kept), (START, 0));
        }
    }

    #[test]
    fn the_loan_of_the_titles_globals_starts_where_the_next_hand_out_would() {
        // Without the shed the loan starts from the budget.
        assert_eq!(loan_base(false, 0, START + 84 * MIB, START), 0);
        assert_eq!(
            loan_base(false, START + 84 * MIB, START + 84 * MIB, START),
            0
        );
        // With it, from the pool's use at the pause's first hand-out past the budget; before that
        // hand-out, from the use where it is over the budget already (what the hand-out would
        // name), else from the budget.
        assert_eq!(
            loan_base(true, 0, START + 84 * MIB, START),
            START + 84 * MIB
        );
        assert_eq!(loan_base(true, 0, START, START), 0);
        assert_eq!(loan_base(true, 0, START - MIB, START), 0);
        assert_eq!(
            loan_base(true, START + 84 * MIB, START + 300 * MIB, START),
            START + 84 * MIB
        );
        assert_eq!(
            loan_base(true, START - MIB, START + 300 * MIB, START),
            START - MIB
        );
    }

    #[test]
    fn the_categories_of_a_pause_are_said_with_their_budgets_and_which_are_over() {
        let mut cats = [[0u64; 3]; CATEGORIES];
        // In the pause: the title's own budget in the global, the lowered one in the world.
        cats[0] = [700 * MIB, 1029 * MIB, 620 * MIB];
        cats[1] = [100 * MIB, 512 * MIB, 308 * MIB];
        // A small category keeps its budget; this one is over it.
        cats[4] = [17 * MIB, 16 * MIB, 16 * MIB];
        let text = categories_text("19 s into a pause", 2780 * MIB, &cats);
        assert_eq!(
            text,
            "streamed memory: the title's categories 19 s into a pause, MB in use of the budget \
             in the world (of the title's budget now, where it is another): 0: 700.0 of 620.0 \
             (1029.0); 1: 100.0 of 308.0 (512.0); 4: 17.0 of 16.0; over the budget in the world: \
             0, 4; over the title's budget now: 4; the title's pool budget now 2780 MB"
        );
        // None over: said so.
        let text = categories_text("at the last look of a pause of 45 s", START, &[[0; 3]; 10]);
        assert!(text.contains("of a pause of 45 s, MB in use"));
        assert!(text.ends_with(
            ": ; over the budget in the world: none; over the title's budget now: none; the \
             title's pool budget now 2396 MB"
        ));
    }

    #[test]
    fn a_pause_says_its_categories_at_ten_seconds_each_twenty_after_and_at_its_end() {
        let mut cats = [[0u64; 3]; CATEGORIES];
        cats[0] = [700 * MIB, 1029 * MIB, 620 * MIB];
        let at = |second: u64, paused: bool| Seen {
            now: second * 1000,
            paused,
            used: 2480 * MIB,
            budget: START,
            frame: second * 25,
            shown: if paused {
                2480 * MIB + PAUSE_LOAN
            } else {
                START
            },
            cats: Some(if paused { cats } else { [[0; 3]; CATEGORIES] }),
            ..Seen::default()
        };
        let mut w = PauseWatch::default();
        let mut lines = Vec::new();
        for second in 1..=80u64 {
            let said = w.look(&at(second, (10..65).contains(&second)));
            lines.extend(said.into_iter().map(|l| (second, l)));
        }
        let said: Vec<(u64, bool)> = lines
            .iter()
            .map(|(second, l)| (*second, l.contains("the title's categories")))
            .collect();
        // The account at the tenth look and at the end, each with the categories after it, and
        // the categories alone at the 30th and the 50th look.
        assert_eq!(
            said,
            [
                (19, false),
                (19, true),
                (39, true),
                (59, true),
                (65, false),
                (65, true)
            ],
            "{lines:?}"
        );
        assert!(lines[1].1.contains("9 s into a pause"));
        assert!(lines[3].1.contains("49 s into a pause"));
        // The end's line is of the last look in the pause: the pause's budgets, not the world's.
        assert!(lines[5].1.contains("at the last look of a pause of 55 s"));
        assert!(lines[5].1.contains("0: 700.0 of 620.0 (1029.0)"));
        assert!(lines[5].1.ends_with("the title's pool budget now 2864 MB"));
        // A pause of under three seconds says nothing.
        let mut w = PauseWatch::default();
        let mut lines = Vec::new();
        for second in 1..=10u64 {
            lines.extend(w.look(&at(second, second == 5)));
        }
        assert!(lines.is_empty(), "{lines:?}");
    }

    /// A look of a pause that loads against its limit, `second` into the run: the pool a
    /// megabyte under `limit`, 25,000 refusals a second, 330 maps of 9 KB out and back a
    /// second, and the title's fit short of 100 MB at each of its 60 calls a second with no
    /// cap left to lower (2026-12-25, 21:28).
    fn stood(second: u64, paused: bool, limit: u64, raises: bool) -> Seen {
        Seen {
            now: second * 1000,
            paused,
            used: limit - MIB,
            budget: START,
            lent: 40 * second,
            refused: 25_000 * second,
            frame: second * 25,
            limit,
            own: OWN,
            maps: [
                330 * second,
                3 * MIB * second,
                330 * second,
                3 * MIB * second,
            ],
            fit: Some([
                60 * second,
                60 * second,
                60 * second * 100 * MIB,
                0,
                60 * second,
            ]),
            raises,
            ..Seen::default()
        }
    }

    /// A run of `seconds` looks, paused from the tenth on, with the loan `loan`: the limit of
    /// each look is the loan's with the raise of the look before, as [`budget_step`] has it.
    /// The warnings with their seconds, the limits, and the lines.
    fn stand(
        w: &mut PauseWatch,
        seconds: std::ops::RangeInclusive<u64>,
        loan: u64,
        raises: bool,
    ) -> (Vec<(u64, String)>, Vec<u64>, Vec<String>) {
        let (mut warns, mut limits, mut lines) = (Vec::new(), Vec::new(), Vec::new());
        for second in seconds {
            let limit = loan_limit(START, 0, OWN, loan.saturating_add(w.raise));
            lines.extend(w.look(&stood(second, second >= 10, limit, raises)));
            warns.extend(w.warn.take().map(|warn| (second, warn)));
            limits.push(limit);
        }
        (warns, limits, lines)
    }

    #[test]
    fn a_pause_that_stands_at_its_limit_is_warned_of_once_and_its_limit_goes_up() {
        // The pause menu of 2026-12-25, 21:28: a loan of 384 MB, the pool at 2,779 MB of the
        // limit of 2,780 MB for all of the pause, refused all the time; its page stayed blank.
        let mut w = PauseWatch::default();
        let (warns, limits, lines) = stand(&mut w, 1..=60, PAUSE_LOAN, true);
        // One warning, at the sixth look of the pause: five looks in a row with a refusal at
        // the limit, the pause's first not among them (its refusals can be the world's).
        assert_eq!(warns.len(), 1, "{warns:?}");
        assert_eq!(warns[0].0, 15);
        assert_eq!(
            warns[0].1,
            "streamed memory: the title is paused for 5 s and stands at the pause's limit: \
             refused at each of the last 5 looks (one a second) with the pool in use 2779 MB of \
             the limit 2780 MB (the pool budget is 2396 MB, the title's own 3977 MB); in this \
             pause 125000 refused for the budget, 200 hand-outs lent past the budget, hand-outs \
             1650 (15 MB), given back 1650 (15 MB); the title's fit: 300 calls, 300 with a \
             shortfall (100 MB a call), 0 MB lowered, 300 with a shortfall lowered nothing; a \
             page of the pause can stay blank for this; the limit goes up by 64 MB at each \
             second with a refusal from now on, to at most the title's own budget, for this \
             pause (SIMONE_STREAM_PAUSE_RAISE=0: the limit stays)"
        );
        // The limit stays for the pause's first six looks, then goes up a step a look, and
        // stops at the title's own budget: never past it.
        assert!(limits[..15].iter().all(|&l| l == START + PAUSE_LOAN));
        assert_eq!(limits[15], START + PAUSE_LOAN + STEP);
        assert_eq!(limits[16], START + PAUSE_LOAN + 2 * STEP);
        assert!(
            limits
                .windows(2)
                .all(|w| w[1] >= w[0] && w[1] - w[0] <= STEP)
        );
        assert_eq!(limits.iter().max(), Some(&OWN));
        assert_eq!(w.raise, OWN - START - PAUSE_LOAN);
        // The pause's account at its tenth look says what it was raised by so far.
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].ends_with("; its limit was raised by 320 MB"),
            "{lines:?}"
        );
        // The end of the pause says the maps, the fit and the raise, and forgets the raise:
        // the next pause has the loan again, and its own warning.
        let (warns, limits, lines) = stand(&mut w, 61..=61, PAUSE_LOAN, true);
        assert!(warns.is_empty() && limits == [OWN]);
        let mut s = stood(61, false, START, true);
        s.used = START + 100 * MIB;
        let lines = [lines, w.look(&s)].concat();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("streamed memory: a pause of 51 s ended: pool in use"));
        assert!(
            lines[0].ends_with(
                "draws a frame at its end; hand-outs 16830 (153 MB), given back 16830 (153 MB); \
                 the title's fit: 3060 calls, 3060 with a shortfall (100 MB a call), 0 MB \
                 lowered, 3060 with a shortfall lowered nothing; its limit was raised by 1197 MB"
            ),
            "{lines:?}"
        );
        assert_eq!((w.raise, w.stuck, w.stood), (0, 0, false));
        let (warns, limits, _) = stand(&mut w, 10..=30, PAUSE_LOAN, true);
        assert_eq!(warns.len(), 1);
        assert_eq!((warns[0].0, limits[0]), (15, START + PAUSE_LOAN));
    }

    #[test]
    fn a_pause_at_its_limit_is_not_raised_with_the_switch_off_or_past_the_titles_own_budget() {
        // The switch off: the warning all the same, and the limit stays for all of the pause.
        let mut w = PauseWatch::default();
        let (warns, limits, lines) = stand(&mut w, 1..=60, PAUSE_LOAN, false);
        assert_eq!(warns.len(), 1, "{warns:?}");
        assert!(warns[0].1.ends_with(
            "a page of the pause can stay blank for this; the limit stays \
             (SIMONE_STREAM_PAUSE_RAISE=0)"
        ));
        assert!(limits.iter().all(|&l| l == START + PAUSE_LOAN));
        assert_eq!(w.raise, 0);
        assert!(!lines[0].contains("raised"));
        // The loan up to the title's own budget (the default): the limit is the title's own,
        // which is no limit of the layer's. The warning, and no raise.
        let mut w = PauseWatch::default();
        let (warns, limits, _) = stand(&mut w, 1..=60, u64::MAX, true);
        assert_eq!(warns.len(), 1, "{warns:?}");
        assert!(warns[0].1.contains("in use 3976 MB of the limit 3977 MB"));
        assert!(warns[0].1.ends_with(
            "the limit is the title's own budget and is not raised past it: the title has no \
             more pool than that on its console, so this is no limit of the layer's"
        ));
        assert!(limits.iter().all(|&l| l == OWN));
        assert_eq!(w.raise, 0);
        // A limit 10 MB under the title's own: the raise is those 10 MB and no more.
        let mut w = PauseWatch::default();
        let loan = OWN - START - 10 * MIB;
        let (warns, limits, _) = stand(&mut w, 1..=30, loan, true);
        assert_eq!(warns.len(), 1);
        assert_eq!(
            (limits[14], limits[15], limits[29]),
            (OWN - 10 * MIB, OWN, OWN)
        );
        assert_eq!(w.raise, 10 * MIB);
    }

    #[test]
    fn a_pause_that_loads_or_is_refused_now_and_then_is_no_pause_at_its_limit() {
        /// A minute paused from its tenth second on, each look changed by `change`: the
        /// warnings, and the raise at its end.
        fn run(change: &dyn Fn(u64, &mut Seen)) -> (u32, u64) {
            let mut w = PauseWatch::default();
            let (mut warned, mut refused) = (0, 0);
            for second in 1..=60u64 {
                let mut s = stood(second, second >= 10, START + PAUSE_LOAN, true);
                refused += 25_000;
                s.refused = refused;
                change(second, &mut s);
                refused = s.refused;
                w.look(&s);
                warned += u32::from(w.warn.take().is_some());
            }
            (warned, w.raise)
        }
        let limit = START + PAUSE_LOAN;
        // As it is: warned of once and raised.
        assert_eq!(run(&|_, _| {}), (1, 46 * STEP));
        // Refused, with the pool more than a step under the limit (a category's refusal is
        // none of the pool's limit, and a pool that fills is not one that stands).
        assert_eq!(run(&|_, s| s.used = limit - STEP - MIB), (0, 0));
        // At the limit and not refused: the pause has what it asked for.
        assert_eq!(run(&|_, s| s.refused -= 25_000), (0, 0));
        // Refused at the limit four looks of five: never five in a row.
        assert_eq!(
            run(&|second, s| {
                if second.is_multiple_of(5) {
                    s.refused -= 25_000;
                }
            }),
            (0, 0)
        );
        // The world at its budget, refused all the time (a starved world): no pause, nothing.
        let mut w = PauseWatch::default();
        for second in 1..=60u64 {
            let mut s = stood(second, false, START, true);
            s.limit = START;
            assert!(w.look(&s).is_empty());
            assert!(w.warn.is_none() && w.raise == 0);
        }
        // Once the pause was found at its limit, each look with a refusal raises it, also with
        // the pool short of the limit by more than a step (one request of more than a step is
        // refused there); a look with no refusal does not.
        let mut w = PauseWatch::default();
        let (warns, ..) = stand(&mut w, 1..=15, PAUSE_LOAN, true);
        assert_eq!((warns.len(), w.raise), (1, STEP));
        let mut s = stood(16, true, limit + STEP, true);
        s.used = limit - MIB;
        w.look(&s);
        assert_eq!(w.raise, 2 * STEP);
        let mut s = stood(17, true, limit + 2 * STEP, true);
        s.refused = 25_000 * 16;
        w.look(&s);
        assert_eq!(w.raise, 2 * STEP);
        assert!(w.warn.is_none());
    }

    #[test]
    fn the_line_of_a_card_over_its_target_comes_at_the_change_and_once_a_minute() {
        /// The lines of `looks` looks, each with the look it came at.
        fn said(
            state: &mut OverSaid,
            looks: u32,
            backed: &dyn Fn(u32) -> bool,
        ) -> Vec<(u32, OverLine)> {
            (1..=looks)
                .filter_map(|look| match state.look(backed(look)) {
                    OverLine::Silent => None,
                    line => Some((look, line)),
                })
                .collect()
        }
        // A loaded scene: a back-off each OVER_LOOKS looks for ten minutes. 120 back-offs, each
        // of which had its line before; ten lines now: the first, then one a minute with the
        // back-offs that had none.
        let mut state = OverSaid::default();
        let lines = said(&mut state, 600, &|look| look.is_multiple_of(OVER_LOOKS));
        assert_eq!(lines.len(), 10, "{lines:?}");
        assert_eq!(
            lines[0],
            (
                OVER_LOOKS,
                OverLine::Over {
                    begins: true,
                    skipped: 0
                }
            )
        );
        for (i, &(look, line)) in lines.iter().enumerate().skip(1) {
            assert_eq!(look, OVER_LOOKS + OVER_SAID_LOOKS * i as u32);
            assert_eq!(
                line,
                OverLine::Over {
                    begins: false,
                    skipped: 11
                }
            );
        }
        // The scene is left: one line when no back-off came for OVER_SAID_LOOKS, and no more.
        let lines = said(&mut state, 300, &|_| false);
        assert_eq!(lines, [(OVER_SAID_LOOKS, OverLine::Ended { skipped: 11 })]);
        // The next back-off is a change of state again.
        assert_eq!(
            state.look(true),
            OverLine::Over {
                begins: true,
                skipped: 0
            }
        );
        // A back-off now and then (each 50 looks) keeps the state: no end and no beginning
        // between them, and a line at each second one.
        let mut state = OverSaid::default();
        let lines = said(&mut state, 300, &|look| look.is_multiple_of(50));
        let (first, later) = (
            OverLine::Over {
                begins: true,
                skipped: 0,
            },
            OverLine::Over {
                begins: false,
                skipped: 1,
            },
        );
        assert_eq!(lines, [(50, first), (150, later), (250, later)]);
        // The stepper's own back-offs, five minutes over the target: 60 of them, five lines.
        let mut s = fresh();
        let (mut backed, mut lines) = (0, 0);
        for _ in 0..300 {
            next_budget(&mut s, &over_target(START));
            backed += u32::from(s.backed);
            lines += u32::from(s.said.look(s.backed) != OverLine::Silent);
        }
        assert_eq!((backed, lines), (60, 5));
    }

    #[test]
    fn the_line_of_a_card_over_its_target_says_the_back_offs_it_stands_for() {
        let l = over_target(START + STEP);
        let begins = OverLine::Over {
            begins: true,
            skipped: 0,
        };
        assert_eq!(
            over_text(begins, &l, true, 60, ""),
            "streamed memory: the card is over its target with no kept textures (in use 7254 MB, \
             target 6738 MB; 6393 MB without the 861 MB free in the texture heaps); no pool \
             budget step up for 60 s (pool budget 2460 MB); a back-off comes each 5 s while this \
             lasts, and this line once in 60 s at the most"
        );
        let later = OverLine::Over {
            begins: false,
            skipped: 11,
        };
        assert_eq!(
            over_text(later, &l, false, 60, ", and one step down in a pause"),
            "streamed memory: the card is over its target with no kept textures (in use 7254 MB, \
             target 6738 MB); no pool budget step up for 60 s, and one step down in a pause \
             (pool budget 2460 MB); 11 more back-offs since the last line of this"
        );
        assert_eq!(
            over_text(OverLine::Ended { skipped: 3 }, &l, false, 0, ""),
            "streamed memory: the card is not over its target with no kept textures any more: \
             no back-off for 60 s (in use 7254 MB, target 6738 MB, kept 0 MB; pool budget 2460 \
             MB); 3 more back-offs since the last line of this"
        );
    }

    /// As [`starving`], with the cover at a pause's end (the default of a run).
    fn feeding() -> Stepper {
        Stepper {
            fed: true,
            ..starving()
        }
    }

    #[test]
    fn the_rules_before_leave_the_budget_under_the_use_at_the_end_of_a_pause() {
        // The session of 2026-12-25 from 21:23, under the starve rule: the world is starved at
        // the start budget (the pool full, 120,000 refusals a second) on a card with 867 MB
        // free in its heaps. 40 s of it: two steps. Then the shop menu, 4 s, in which the pool
        // goes 140 MB over the budget on the loan; then the world, in which the title gives
        // back 25 MB a second while its use is over the budget.
        let budget = START + 2 * STEP;
        let pause = |s: &mut Stepper| {
            let (stepped, steps) = replay(s, START, OWN, 867 * MIB, 40);
            assert_eq!((stepped, steps.len()), (budget, 2));
            let used = budget + 140 * MIB;
            let paused = Look {
                used,
                paused: true,
                world: false,
                ..session(budget, 0, 0, 7385 * MIB + (used - START), 867 * MIB)
            };
            assert!(all_hold(&looks(s, &paused, 4)));
            (used, fed_most(s, &paused))
        };
        // The rules before (the cover's switch off): nothing for the end of the pause, and no
        // step in the world while the use falls. The budget stays 140 MB under the use, and the
        // title gives back all it loaded in the pause: six seconds refused everything, at a
        // budget that starved it.
        let mut s = starving();
        let (used, most) = pause(&mut s);
        assert_eq!(most, 0);
        assert_eq!(pause_end_cover(budget, used, most), None);
        for look in 0..6u64 {
            let used = used - look * 25 * MIB;
            assert!(used > budget);
            let l = Look {
                used,
                ..session(budget, 0, 3_000_000, 7385 * MIB + (used - START), 867 * MIB)
            };
            assert_eq!(next_budget(&mut s, &l), Decision::Hold);
        }
        // With the cover: the end of the pause puts the budget to the first step over the use,
        // which the card has room for, and the title keeps what it loaded. The shed does not
        // take it back while the title uses it, however long.
        let mut s = feeding();
        let (used, most) = pause(&mut s);
        assert_eq!(most, (used + 146 * MIB) & !0xFFFF);
        let to = pause_end_cover(budget, used, most);
        assert_eq!(to, Some(budget + 3 * STEP));
        let l = Look {
            used,
            ..session(
                budget + 3 * STEP,
                0,
                0,
                7385 * MIB + (used - START),
                867 * MIB,
            )
        };
        assert!(all_hold(&looks(&mut s, &l, 1000)));
        assert_eq!(s.back, 0);
        // The cover's switch changes no decision of the stepper: the same steps with it and
        // without it, an hour of a scene that needs 2,700 MB.
        let (mut with, mut without) = (feeding(), starving());
        assert_eq!(
            replay(&mut with, START, 2700 * MIB, 867 * MIB, 3600),
            replay(&mut without, START, 2700 * MIB, 867 * MIB, 3600)
        );
    }

    #[test]
    fn the_end_of_a_pause_covers_no_more_than_the_card_holds() {
        // Whether the world before the pause was starved or not: the pool's use and what the
        // card has spare under the system's budget less the margin (7,188 less 256 less 6,518
        // MB: 414 MB).
        let s = feeding();
        let l = session(START, 0, 0, 7385 * MIB, 867 * MIB);
        assert_eq!(fed_most(&s, &l), START + 414 * MIB);
        // A pause that lent 300 MB there: the loan is in the use and off the spare, and the
        // most stays where it was.
        let pause = |lent: u64| Look {
            used: START + lent,
            paused: true,
            world: false,
            ..session(START, 0, 0, 7385 * MIB + lent, 867 * MIB)
        };
        assert_eq!(pause(300 * MIB).spare(), Some(114 * MIB));
        assert_eq!(fed_most(&s, &pause(300 * MIB)), START + 414 * MIB);
        // One that lent 500 MB: the card does not hold that with the margin, and the most is
        // what a starved title gets without room. The end of the pause goes as far as that.
        let bare = START + STARVE_OVER;
        assert_eq!(pause(500 * MIB).spare(), Some(0));
        assert_eq!(fed_most(&s, &pause(500 * MIB)), bare);
        assert_eq!(pause_end_cover(START, START + 500 * MIB, bare), Some(bare));
        // The title then keeps the 180 MB over that budget: refused everything for
        // SHED_STUCK_LOOKS looks, and covered, whatever the card holds.
        let mut after = s;
        let kept = Look {
            used: START + 500 * MIB,
            ..session(bare, 0, 3_000_000, 7385 * MIB + 500 * MIB, 867 * MIB)
        };
        assert!(all_hold(&looks(&mut after, &kept, SHED_STUCK_LOOKS - 1)));
        assert_eq!(
            next_budget(&mut after, &kept),
            Decision::Back(bare + 3 * STEP)
        );
        assert!(bare + 3 * STEP >= kept.used);
        // No spare, or no figures of the card: what a starved title gets without room.
        assert_eq!(fed_most(&s, &session(START, MIB, 0, 7385 * MIB, 0)), bare);
        assert_eq!(fed_most(&s, &Look { card: None, ..l }), bare);
        // A spare of less than a step: the use and that spare, where it is the larger. The
        // card holds the use, so the end of the pause covers it.
        let thin = session(START, MIB, 0, 7385 * MIB, 516 * MIB);
        assert_eq!(thin.spare(), Some(63 * MIB));
        assert_eq!(fed_most(&s, &thin), bare);
        let thin = Look {
            used: START + 400 * MIB,
            ..thin
        };
        assert_eq!(fed_most(&s, &thin), START + 463 * MIB);
        assert_eq!(
            pause_end_cover(START, thin.used, fed_most(&s, &thin)),
            Some(START + 7 * STEP)
        );
        // Never above the cap or the title's own budget, and a multiple of 64 KiB.
        let capped = Stepper {
            cap: START + STEP,
            ..s
        };
        assert_eq!(fed_most(&capped, &l), START + STEP);
        let small = Stepper {
            own: START + 2 * STEP + 4095,
            ..s
        };
        assert_eq!(fed_most(&small, &l), START + 2 * STEP);
        // The switch off, or the starve rule off: nothing.
        assert_eq!(fed_most(&Stepper { fed: false, ..s }, &l), 0);
        let no_rule = Stepper { starve: false, ..s };
        assert_eq!(fed_most(&no_rule, &l), 0);
    }

    #[test]
    fn a_budget_put_up_at_the_end_of_a_pause_comes_down_only_as_the_title_gives_back() {
        // The end of a pause put the budget three steps up, on a card over its target with
        // nothing kept and nothing free in its heaps. `used`: what the title holds in the
        // world after it. The budget at the end of `n` looks, and each step with its look.
        let run = |used: u64, n: u32| {
            let mut s = feeding();
            let mut budget = START + 3 * STEP;
            let mut steps = Vec::new();
            for look in 1..=n {
                let l = Look {
                    used,
                    ..session(budget, 0, 0, 7385 * MIB, 0)
                };
                match next_budget(&mut s, &l) {
                    Decision::Hold => {}
                    Decision::Down(to) => {
                        steps.push((look, to));
                        budget = to;
                    }
                    other => panic!("{other:?} at look {look}"),
                }
            }
            (budget, steps)
        };
        // The title keeps what the pause lent it (140 MB past the start): no step comes
        // down, however long the card is over its target.
        assert_eq!(run(START + 140 * MIB, 2000), (START + 3 * STEP, vec![]));
        // It gives back all but 10 MB of it: a step for each one it leaves unused, a step
        // at a time, and none that would put the budget under a step over the use.
        let (budget, steps) = run(START + 10 * MIB, 2000);
        assert_eq!(budget, START + STEP);
        let to: Vec<u64> = steps.iter().map(|&(_, to)| to).collect();
        assert_eq!(to, [START + 2 * STEP, START + STEP]);
        assert!(steps[1].0 - steps[0].0 >= SHED_REST_LOOKS);
        // It gives back all of it: down to the start, and never under it.
        let (budget, steps) = run(START - 100 * MIB, 2000);
        assert_eq!((budget, steps.len()), (START, 3));
    }

    #[test]
    fn the_cover_at_the_end_of_a_pause_is_the_first_step_over_the_use_within_the_most() {
        let most = START + STARVE_OVER;
        // 2026-12-25, 21:26:11: 2,536 MB in use of a budget of 2,396 MB at the pause's end.
        assert_eq!(
            pause_end_cover(START, START + 140 * MIB, most),
            Some(START + 3 * STEP)
        );
        // A use on a step to the byte: that step.
        assert_eq!(
            pause_end_cover(START, START + 2 * STEP, most),
            Some(START + 2 * STEP)
        );
        // The most is under the use: up to the most, and the title gives back the rest.
        assert_eq!(
            pause_end_cover(START + 4 * STEP, START + 4 * STEP + 140 * MIB, most),
            Some(most)
        );
        // The budget is at the most already, the use is not over the budget, or the switch
        // is off (a most of 0): the budget stays.
        assert_eq!(pause_end_cover(most, most + 140 * MIB, most), None);
        assert_eq!(pause_end_cover(START, START, most), None);
        assert_eq!(pause_end_cover(START, START - MIB, most), None);
        assert_eq!(pause_end_cover(START, START + 140 * MIB, 0), None);
        // Whatever the figures: over the budget, not over the most, a multiple of 64 KiB, and
        // under a step over the use.
        for budget in [START, START + STEP, START + 5 * STEP, OWN - STEP, OWN] {
            for over in [1, MIB, STEP - 1, STEP, 140 * MIB, 600 * MIB, 3000 * MIB] {
                for most in [0, START, START + STARVE_OVER, budget + 100 * MIB, OWN] {
                    let used = budget + over;
                    let Some(to) = pause_end_cover(budget, used, most) else {
                        assert!(most <= budget || (most & !0xFFFF) == budget);
                        continue;
                    };
                    assert!(to > budget && to <= most && to.is_multiple_of(PAGE as u64));
                    assert!(to < used + STEP);
                    assert!(to >= used || to == most & !0xFFFF);
                }
            }
        }
        assert_eq!(
            pause_end_cover_text(START + 2 * STEP, START + 5 * STEP, 2664 * MIB, 2810 * MIB),
            "streamed memory: pool budget put up from 2524 MB to 2716 MB at the end of a pause \
             (the title holds 2664 MB now, and a pool over its budget is refused everything; \
             the card's memory lets the end of a pause give up to 2810 MB; a step comes down \
             again only when the title leaves it unused)"
        );
        let text = pause_end_cover_text(START + 4 * STEP, most, 2792 * MIB, most);
        assert!(text.contains(
            "the card's memory lets the end of a pause give no more than 2716 MB, so the title \
             gives back the rest, or the budget covers it once its use stops falling"
        ));
    }

    #[test]
    fn the_cover_at_the_end_of_a_pause_is_what_the_title_sees_first_after_it() {
        let mut g = Globals {
            shown: START,
            kept: 0,
        };
        let used = START + 140 * MIB;
        g.call(true, true, START);
        assert_eq!((g.shown, g.decided()), (START + PAUSE_LOAN, START));
        // The first call after the pause, as `Locked::apply_pending`: the cover, then the
        // globals. The title's pool budget goes from the pause's to one its use is under, and
        // is never the old one in between.
        let to = pause_end_cover(g.decided(), used, START + STARVE_OVER);
        assert_eq!(to, Some(START + 3 * STEP));
        g.step(START + 3 * STEP);
        assert_eq!(g.shown, START + PAUSE_LOAN);
        assert_eq!(
            g.call(true, false, 0),
            Budgets::World {
                pool: START + 3 * STEP
            }
        );
        assert_eq!((g.shown, g.kept), (START + 3 * STEP, 0));
        assert!(g.shown >= used);
        assert_eq!(g.call(true, false, 0), Budgets::Keep);
    }

    #[test]
    fn the_switches_of_a_pause_at_its_limit_and_of_the_cover_at_its_end() {
        // The raise of a pause's limit: on unless it is 0.
        assert!(pause_raise_on(None));
        assert!(pause_raise_on(Some("1")));
        assert!(pause_raise_on(Some("")));
        assert!(!pause_raise_on(Some("0")));
        assert!(!pause_raise_on(Some(" 0 ")));
        // The cover at a pause's end: on unless it is 0, and only with the starve rule.
        assert!(pause_cover_on(None, true));
        assert!(pause_cover_on(Some("1"), true));
        assert!(!pause_cover_on(Some("0"), true));
        assert!(!pause_cover_on(Some(" 0 "), true));
        assert!(!pause_cover_on(None, false));
        assert!(!pause_cover_on(Some("1"), false));
    }

    #[test]
    fn the_titles_fit_is_counted_by_its_calls_its_shortfalls_and_what_it_lowers() {
        // Not counted until its function is detoured (a diagnostics build does that).
        assert_eq!(fit_seen(), None);
        fit_hooked();
        let before = fit_seen().expect("the fit is detoured");
        // A call with no shortfall, one that lowers nothing and one that lowers 30 MB.
        fit(0, 0);
        fit(100 * MIB, 0);
        fit(60 * MIB, 30 * MIB);
        let after = fit_seen().expect("the fit is detoured");
        let d: [u64; FIT_COUNTS] = std::array::from_fn(|i| after[i] - before[i]);
        assert_eq!(d, [3, 2, 160 * MIB, 30 * MIB, 1]);
        assert_eq!(
            fit_text(&d),
            "the title's fit: 3 calls, 2 with a shortfall (80 MB a call), 30 MB lowered, 1 with \
             a shortfall lowered nothing"
        );
        assert_eq!(
            fit_text(&[0; FIT_COUNTS]),
            "the title's fit: 0 calls, 0 with a shortfall (0 MB a call), 0 MB lowered, 0 with a \
             shortfall lowered nothing"
        );
        // A pause's lines say what the maps and the fit did between two looks.
        let (b, s) = (stood(10, true, OWN, true), stood(20, true, OWN, true));
        assert_eq!(
            pause_counts_text(&s, &b),
            "hand-outs 3300 (30 MB), given back 3300 (30 MB); the title's fit: 600 calls, 600 \
             with a shortfall (100 MB a call), 0 MB lowered, 600 with a shortfall lowered nothing"
        );
        // Not counted: nothing of the fit.
        let uncounted = Seen { fit: None, ..s };
        assert_eq!(
            pause_counts_text(&uncounted, &b),
            "hand-outs 3300 (30 MB), given back 3300 (30 MB)"
        );
    }

    #[test]
    fn a_pause_puts_back_the_step_the_title_has_not_come_under() {
        let (back, budget) = (START + STEP, START);
        // Paused 40 MiB over the budget the step left: the budget before the step.
        assert_eq!(
            pause_cover(back, budget, budget + 40 * MIB, OWN),
            Some(back)
        );
        // No step outstanding, the title under the budget, or the budget back already: nothing.
        assert_eq!(pause_cover(0, budget, budget + 40 * MIB, OWN), None);
        assert_eq!(pause_cover(back, budget, budget, OWN), None);
        assert_eq!(pause_cover(back, budget, budget - MIB, OWN), None);
        assert_eq!(pause_cover(back, back, back + 40 * MIB, OWN), None);
        // Never above the title's own budget.
        assert_eq!(pause_cover(OWN + STEP, OWN, OWN + MIB, OWN), None);
    }

    #[test]
    fn a_step_up_leaves_the_margin_of_the_stepper() {
        let bare = Look {
            kept: 0,
            heap_free: 0,
            ..wanting(START)
        };
        for margin in [0, STEP_MARGIN_OLD, STEP_MARGIN, 1024 * MIB] {
            let mut s = Stepper {
                margin,
                ..shedding()
            };
            let short = Look {
                card: card_with_room(STEP + margin - 1),
                ..bare
            };
            assert!(all_hold(&looks(&mut s, &short, 20)));
            let enough = Look {
                card: card_with_room(STEP + margin),
                ..bare
            };
            assert_eq!(
                looks(&mut s, &enough, STEP_UP_LOOKS).last(),
                Some(&Decision::Up(START + STEP))
            );
        }
        // The session of 2026-12-24: the last step up was made with 330 MiB of room. The margin of
        // a run now refuses it.
        const { assert!(330 * MIB < STEP + STEP_MARGIN) };
    }

    #[test]
    fn the_loan_of_a_pause_starts_from_the_use_when_the_budget_is_under_it() {
        const LOAN: u64 = PAUSE_LOAN;
        // The pool full at the budget, or no base (the shed off): the loan past the budget.
        assert_eq!(loan_limit(START, 0, OWN, LOAN), START + LOAN);
        assert_eq!(loan_limit(START, START - MIB, OWN, LOAN), START + LOAN);
        // 2026-12-24, 19:45:38Z: budget 2396 MB, in use 2562 MB. The menu gets the whole loan.
        assert_eq!(loan_limit(START, 2562 * MIB, OWN, LOAN), 2562 * MIB + LOAN);
        // Not from more than LOAN_BASE_OVER over the budget (a loan not yet evicted and a new
        // pause do not add up without end), and never past the title's own budget.
        assert_eq!(
            loan_limit(START, START + 2000 * MIB, OWN, LOAN),
            START + LOAN_BASE_OVER + LOAN
        );
        assert_eq!(loan_limit(OWN - MIB, OWN, OWN, LOAN), OWN);
        assert_eq!(loan_limit(u64::MAX - 1, u64::MAX, u64::MAX, LOAN), u64::MAX);
        // The loan of the switch.
        assert_eq!(loan_limit(START, 0, OWN, 0), START);
        assert_eq!(loan_limit(START, 0, OWN, 4096 * MIB), OWN);
        // Not named: a pause lends up to the title's own budget ([`lower_budget`] puts the
        // title's own in the loan's place).
        assert_eq!(pause_loan(None), None);
        assert_eq!(pause_loan(Some("x")), None);
        assert_eq!(pause_loan(Some(" 512 ")), Some(512 * MIB));
        assert_eq!(pause_loan(Some("0")), Some(0));
        assert_eq!(pause_loan(Some("384")), Some(PAUSE_LOAN));
    }

    #[test]
    fn a_pause_lends_up_to_the_titles_own_budget_unless_the_switch_names_a_loan() {
        // The pause of 2026-12-25 whose page stayed blank: a loan of 384 MiB past the start
        // budget ends at 2,780 MB, and the pool stood at 2,779 MB of it.
        assert_eq!(loan_limit(START, 0, OWN, PAUSE_LOAN), 2780 * MIB);
        // With no loan named the title's own budget is the loan, and its limit: whatever the
        // budget and the use the pause began with.
        let loan = pause_loan(None).unwrap_or(OWN);
        assert_eq!(loan_limit(START, 0, OWN, loan), OWN);
        assert_eq!(loan_limit(START, START + 100 * MIB, OWN, loan), OWN);
        assert_eq!(loan_limit(START + 6 * STEP, 0, OWN, loan), OWN);
        // The loan a launch starts with, before the switch is read, has the same limit.
        assert_eq!(loan_limit(START, 0, OWN, u64::MAX), OWN);
        // The title's globals show the pause the title's own budget.
        assert_eq!(
            budgets_now(true, true, 0, START, 0, OWN, loan),
            Budgets::Pause {
                pool: OWN,
                decided: START,
                begins: true
            }
        );
    }

    #[test]
    fn the_test_cut_is_megabytes_under_the_use_of_what_is_named() {
        assert_eq!(test_cut(None, None), None);
        assert_eq!(test_cut(Some("0"), None), None);
        assert_eq!(test_cut(Some("x"), Some("pool")), None);
        assert_eq!(
            test_cut(Some(" 300 "), None),
            Some((300 * MIB, CutWhat::Both))
        );
        assert_eq!(
            test_cut(Some("300"), Some("pool")),
            Some((300 * MIB, CutWhat::Pool))
        );
        assert_eq!(
            test_cut(Some("300"), Some(" categories ")),
            Some((300 * MIB, CutWhat::Categories))
        );
        assert_eq!(
            test_cut(Some("300"), Some("all")),
            Some((300 * MIB, CutWhat::Both))
        );
        assert_eq!(test_cut_budget(2562 * MIB, 300 * MIB), 2262 * MIB);
        assert_eq!(test_cut_budget(2562 * MIB + 1, 300 * MIB), 2262 * MIB);
        assert_eq!(test_cut_budget(300 * MIB, 3000 * MIB), TEST_CUT_FLOOR);
    }

    #[test]
    fn the_switches_of_the_shed_and_the_margin() {
        assert!(shed_on(None));
        assert!(shed_on(Some("1")));
        assert!(!shed_on(Some("0")));
        assert!(!shed_on(Some(" 0 ")));
        // The starve rule: on unless it is 0, and never without the shed.
        assert!(starve_on(None, true));
        assert!(starve_on(Some("1"), true));
        assert!(!starve_on(Some("0"), true));
        assert!(!starve_on(Some(" 0 "), true));
        assert!(!starve_on(None, false));
        assert!(!starve_on(Some("1"), false));
        assert_eq!(step_margin(None, true), STEP_MARGIN);
        assert_eq!(step_margin(None, false), STEP_MARGIN_OLD);
        assert_eq!(step_margin(Some("x"), true), STEP_MARGIN);
        assert_eq!(step_margin(Some(" 256 "), true), 256 * MIB);
        assert_eq!(step_margin(Some("0"), false), 0);
        assert_eq!(
            step_margin(Some("18446744073709551615"), true),
            (1 << 20) * MIB
        );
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
