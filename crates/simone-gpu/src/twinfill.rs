//! The copies of depth textures into their colour twins that nothing reads
//! (`SIMONE_TWIN_FILL`, off by default).
//!
//! A depth texture that the title's shaders write as unordered access has a
//! colour twin (`crate::resource::Twin`). Where the title's barriers take the
//! texture into unordered access the twin is given what the texture holds
//! (the fill), and where they take it out of it the texture is given what the
//! twin holds (the copy out). The copies out bring the shaders' work to the
//! texture and all stay. A fill is only for a shader that sees texels it did
//! not write itself. This leaves out a fill where the next program writes
//! every texel ([`covers`]).
//!
//! The fill waits in the list ([`Fills`]). A dispatch of a program that is
//! known to store every texel it is dispatched over ([`FullCopy`], from the
//! front end: a program's hash is the title's) over every slice takes the fill
//! away. Whatever else can see or write the twin, or the texture, makes the
//! waiting fill first: a program that stores to textures or can reach one that
//! its tables do not name, any use of the texture (`HostList::uses`), a barrier
//! of the title's that names it, and the list's close. So no fill waits across
//! lists, and the fill made late is the copy that would have stood behind the
//! barrier: the depth texture has not changed and has not left its layout in
//! between.
//!
//! A list that is cut (`crate::list::cut`) goes on in another host list: what
//! waits is made at the close of the first. That costs a copy and is never
//! wrong.
//!
//! `turns` does this in every second window of `SIMONE_GPU_PASSES` and says so
//! in the log: old and new in one run. `check` does it always and proves it on
//! the card ([`checks`]).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use crate::host::HostList;
use crate::resource::{HostTexture, Twin};

mod checks;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Off,
    On,
    Turns,
    Check,
}

fn mode_of(value: Option<&str>) -> Mode {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => Mode::On,
        Some("turns") => Mode::Turns,
        Some("check") => Mode::Check,
        _ => Mode::Off,
    }
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = mode_of(std::env::var("SIMONE_TWIN_FILL").ok().as_deref());
        if mode != Mode::Off {
            tracing::info!(
                ?mode,
                programs = programs().len(),
                "copies of depth textures into their twins: left out where nothing reads them (SIMONE_TWIN_FILL)"
            );
        }
        mode
    })
}

/// Whether anything here runs.
#[inline]
pub(crate) fn on() -> bool {
    mode() != Mode::Off
}

/// A compute program that is known to store every texel of the area it is
/// dispatched over, with no branch around the store and no read of what it
/// stores to: one slice for each group in z, from the slice that a word of
/// its constants names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FullCopy {
    /// The program's short hash, as logged.
    pub hash: &'static str,
    /// The texels one group stores, in x and y.
    pub group: [u32; 2],
    /// The entries of its one table that are the view it stores to and its
    /// constants.
    pub destination: u32,
    pub constants: u32,
    /// The word of the constants that is the first slice it stores to.
    pub first_slice: u32,
}

static PROGRAMS: OnceLock<Vec<FullCopy>> = OnceLock::new();

/// The programs known to write every texel, told by the front end before the
/// title runs. Without them only the first rule runs.
pub fn full_copies(programs: Vec<FullCopy>) {
    let _ = PROGRAMS.set(programs);
}

fn programs() -> &'static [FullCopy] {
    PROGRAMS.get().map_or(&[], Vec::as_slice)
}

/// The known program of short hash `hash`.
pub(crate) fn program(hash: &str) -> Option<&'static FullCopy> {
    programs().iter().find(|p| p.hash == hash)
}

/// Whether a dispatch of `groups` groups of `program` through the unordered
/// access view `view` (`D3D12_UNORDERED_ACCESS_VIEW_DESC`'s words), its
/// constants' first slice `first`, stores every texel of a texture of `size`
/// texels and `shape` (mips, slices, planes).
pub(crate) fn covers(
    program: &FullCopy,
    groups: [u32; 3],
    size: [u32; 2],
    shape: [u32; 3],
    view: &[u32; 10],
    first: u32,
) -> bool {
    const TEXTURE_2D: u32 = 4;
    const TEXTURE_2D_ARRAY: u32 = 5;
    let [mips, slices, planes] = shape;
    let whole = match view[1] {
        TEXTURE_2D => slices == 1 && view[2] == 0,
        TEXTURE_2D_ARRAY => view[2] == 0 && view[3] == 0 && view[4] >= slices,
        _ => false,
    };
    let reaches =
        |i: usize| u64::from(groups[i]) * u64::from(program.group[i]) >= u64::from(size[i]);
    whole
        && mips == 1
        && planes == 1
        && first == 0
        && reaches(0)
        && reaches(1)
        && groups[2] >= slices
}

/// Whether the range `sub` of a barrier names every subresource of a texture
/// of `shape`, by the one value or by its counts.
fn whole(sub: [u32; 6], shape: [u32; 3]) -> bool {
    let [mips, slices, planes] = shape;
    sub == crate::barriers::WHOLE
        || planes == 1
            && sub[0] == 0
            && sub[1] >= mips
            && sub[2] == 0
            && sub[3] >= slices
            && sub[5] >= 1
}

/// Whether fills are left out now. In `turns` it changes with each window.
static ACTIVE: AtomicBool = AtomicBool::new(true);
/// Windows of the pass report so far.
static WINDOWS: AtomicU64 = AtomicU64::new(0);

fn active_in(mode: Mode, window: u64) -> bool {
    match mode {
        Mode::On | Mode::Check => true,
        Mode::Turns => window % 2 == 1,
        Mode::Off => false,
    }
}

/// What is counted between two reports.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum N {
    Frames,
    /// Fills the title's barriers ask for.
    Asked,
    /// Left out: a program wrote every texel.
    Covered,
    /// Made where they were asked.
    AtOnce,
    /// Made later than asked, by what came first.
    Stores,
    Touched,
    Barrier,
    Close,
    Unbound,
    /// Dispatches of a known program that did not show that they cover the
    /// texture of a waiting fill.
    NotShown,
}
const COUNTS: usize = N::NotShown as usize + 1;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

pub(crate) fn add(n: N, by: u64) {
    COUNT[n as usize].fetch_add(by, Relaxed);
}

/// At each frame presented.
#[inline]
pub(crate) fn frame() {
    if !on() {
        return;
    }
    ACTIVE.store(active_in(mode(), WINDOWS.load(Relaxed)), Relaxed);
    add(N::Frames, 1);
    if mode() == Mode::Check {
        checks::frame();
    }
}

/// Behind each report of `SIMONE_GPU_PASSES`: what was counted in its window,
/// and in turns the other side begins.
pub(crate) fn window() {
    if !on() {
        return;
    }
    let n: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let frames = n[N::Frames as usize].max(1) as f64;
    let each = |k: N| n[k as usize] as f64 / frames;
    tracing::info!(
        "twin fill: this window {} ({} frames), a frame: {:.2} fills asked, {:.2} left out (written whole), \
         {:.2} made at once; made later: {:.2} at a program that stores, {:.2} at a use, \
         {:.2} at a barrier, {:.2} at the close; in all {} not bound, {} dispatches not shown to cover",
        if ACTIVE.load(Relaxed) {
            "LEAVES OUT"
        } else {
            "makes all"
        },
        n[N::Frames as usize],
        each(N::Asked),
        each(N::Covered),
        each(N::AtOnce),
        each(N::Stores),
        each(N::Touched),
        each(N::Barrier),
        each(N::Close),
        n[N::Unbound as usize],
        n[N::NotShown as usize],
    );
    if mode() == Mode::Check {
        checks::line();
    }
    WINDOWS.fetch_add(1, Relaxed);
}

/// The fills that wait in a list, by a key of each one's texture.
struct Fills<T>(Vec<(usize, T)>);

impl<T> Default for Fills<T> {
    fn default() -> Self {
        Fills(Vec::new())
    }
}

impl<T> Fills<T> {
    /// The fill `item` of the whole texture `key` waits from here on.
    fn wait(&mut self, key: usize, item: T) {
        self.0.push((key, item));
    }

    /// The waiting fill of `key`, which waits no more.
    fn take(&mut self, key: usize) -> Option<T> {
        let at = self.0.iter().position(|w| w.0 == key)?;
        Some(self.0.remove(at).1)
    }

    fn take_all(&mut self) -> Vec<T> {
        self.0.drain(..).map(|w| w.1).collect()
    }
}

/// A waiting fill's textures.
struct Held {
    depth: Arc<HostTexture>,
    twin: Arc<Twin>,
}

/// The fills of one host list (`HostList::fills`).
#[derive(Default)]
pub(crate) struct OnList {
    /// Something waits: asked at every use and every bind.
    waits: AtomicBool,
    fills: Mutex<Fills<Held>>,
}

impl OnList {
    /// Changes what waits, under the lock.
    fn change<R>(&self, f: impl FnOnce(&mut Fills<Held>) -> R) -> R {
        let mut fills: MutexGuard<'_, Fills<Held>> =
            self.fills.lock().unwrap_or_else(|e| e.into_inner());
        let r = f(&mut fills);
        self.waits.store(!fills.0.is_empty(), Relaxed);
        r
    }

    /// The list is opened again: what waited was made at its close.
    pub(crate) fn clear(&self) {
        if self.waits.load(Relaxed) {
            self.change(|f| *f = Fills::default());
        }
    }
}

fn key(depth: &Arc<HostTexture>) -> usize {
    Arc::as_ptr(depth) as usize
}

/// A fill that a dispatch about to be recorded makes needless.
pub(crate) struct Covered {
    held: Held,
    check: Option<checks::Ticket>,
}

/// One entry of a barrier call that copies a texture and its twin.
type Item<'a> = (&'a Arc<HostTexture>, &'a Arc<Twin>, [u32; 6]);

impl HostList {
    /// Whether a fill waits in this list.
    #[inline]
    pub(crate) fn fills_wait(&self) -> bool {
        self.fills.waits.load(Relaxed)
    }

    fn fills_make(&self, held: Vec<Held>, why: N) {
        if held.is_empty() {
            return;
        }
        add(why, held.len() as u64);
        let items: Vec<Item<'_>> = held
            .iter()
            .map(|h| (&h.depth, &h.twin, crate::barriers::WHOLE))
            .collect();
        self.twins(&items, true);
    }

    /// Every waiting fill is made, ahead of what is about to be recorded.
    pub(crate) fn fills_first(&self, why: N) {
        if self.fills_wait() {
            let held = self.fills.change(Fills::take_all);
            self.fills_make(held, why);
        }
    }

    /// Ahead of a use of `depth`: its waiting fill is made.
    pub(crate) fn fills_used(&self, depth: &Arc<HostTexture>) {
        let held = self.fills.change(|f| f.take(key(depth)));
        self.fills_make(held.into_iter().collect(), N::Touched);
    }

    /// Ahead of all that a barrier call of the title's records, which names
    /// the textures `named`: their waiting fills are made.
    pub(crate) fn fills_named(&self, named: &[Arc<HostTexture>]) {
        if !self.fills_wait() {
            return;
        }
        let held = self
            .fills
            .change(|f| named.iter().filter_map(|t| f.take(key(t))).collect());
        self.fills_make(held, N::Barrier);
    }

    /// Behind a barrier call: its fills `items` wait or are made.
    pub(crate) fn fills_in(&self, items: &[Item<'_>]) {
        add(N::Asked, items.len() as u64);
        let leaves = ACTIVE.load(Relaxed) && !programs().is_empty();
        // (A stencil plane's goes through a buffer, and the program of the
        // title's that follows it writes only some of its texels.)
        let (wait, now): (Vec<Item<'_>>, Vec<Item<'_>>) =
            items.iter().copied().partition(|&(depth, twin, sub)| {
                leaves && twin.through.is_none() && whole(sub, depth.shape())
            });
        if !now.is_empty() {
            add(N::AtOnce, now.len() as u64);
            self.twins(&now, true);
        }
        if !wait.is_empty() {
            self.fills.change(|f| {
                for (depth, twin, _) in wait {
                    let held = Held {
                        depth: depth.clone(),
                        twin: twin.clone(),
                    };
                    f.wait(key(depth), held);
                }
            });
            // A draw whose targets were noted before must say so again.
            self.uses_anew();
        }
    }

    /// Ahead of a dispatch that writes every texel of `depth`'s twin: its
    /// waiting fill, if there is one, taken away.
    pub(crate) fn fill_covered(&self, depth: &Arc<HostTexture>) -> Option<Covered> {
        let held = self.fills.change(|f| f.take(key(depth)))?;
        self.holds_twin(&held.twin);
        let check = (mode() == Mode::Check)
            .then(|| checks::ahead(self, &held.twin))
            .flatten();
        Some(Covered { held, check })
    }

    /// Behind that dispatch (`ran`), or in place of it: it was not recorded,
    /// and the fill is made.
    pub(crate) fn fill_done(&self, covered: Covered, ran: bool) {
        if !ran {
            if let Some(ticket) = covered.check {
                checks::given_up(&covered.held.twin, ticket);
            }
            self.fills_make(vec![covered.held], N::Unbound);
            return;
        }
        add(N::Covered, 1);
        if let Some(ticket) = covered.check {
            checks::behind(self, &covered.held.twin, ticket);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROGRAM: FullCopy = FullCopy {
        hash: "0123456789abcdef",
        group: [32, 32],
        destination: 1,
        constants: 2,
        first_slice: 3,
    };

    /// A view of `count` slices from `first` of level `mip`.
    fn array(mip: u32, first: u32, count: u32) -> [u32; 10] {
        [54, 5, mip, first, count, 0, 0, 0, 0, 0]
    }

    #[test]
    fn the_switch_is_off_unless_it_is_asked_for() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("other")] {
            assert_eq!(mode_of(off), Mode::Off, "{off:?}");
        }
        for on in ["1", " on ", "TRUE", "yes"] {
            assert_eq!(mode_of(Some(on)), Mode::On, "{on}");
        }
        assert_eq!(mode_of(Some("turns")), Mode::Turns);
        assert_eq!(mode_of(Some("Check")), Mode::Check);
    }

    #[test]
    fn turns_change_with_each_window() {
        let turns: Vec<bool> = (0..4).map(|w| active_in(Mode::Turns, w)).collect();
        assert_eq!(turns, [false, true, false, true]);
        assert!(active_in(Mode::On, 0) && active_in(Mode::Check, 0) && !active_in(Mode::Off, 1));
    }

    #[test]
    fn the_dispatches_of_the_title_cover_its_maps() {
        for (side, slices, groups) in [(768, 3, 24), (512, 6, 16), (256, 3, 8), (256, 6, 8)] {
            assert!(
                covers(
                    &PROGRAM,
                    [groups, groups, slices],
                    [side, side],
                    [1, slices, 1],
                    &array(0, 0, slices),
                    0
                ),
                "{side}x{side}x{slices}"
            );
        }
    }

    #[test]
    fn a_dispatch_that_leaves_a_texel_covers_nothing() {
        let shape = [1, 3, 1];
        let ok = |groups, size, shape, view: [u32; 10], first| {
            covers(&PROGRAM, groups, size, shape, &view, first)
        };
        assert!(ok([8, 8, 3], [256, 256], shape, array(0, 0, 3), 0));
        // (Every slice by the count that means "the rest".)
        assert!(ok([8, 8, 3], [256, 256], shape, array(0, 0, u32::MAX), 0));
        assert!(
            !ok([7, 8, 3], [256, 256], shape, array(0, 0, 3), 0),
            "too few in x"
        );
        assert!(
            !ok([8, 7, 3], [256, 256], shape, array(0, 0, 3), 0),
            "too few in y"
        );
        assert!(
            !ok([8, 8, 2], [256, 256], shape, array(0, 0, 3), 0),
            "too few slices"
        );
        assert!(
            !ok([8, 8, 3], [257, 256], shape, array(0, 0, 3), 0),
            "a column over"
        );
        assert!(
            !ok([8, 8, 3], [256, 256], shape, array(0, 1, 3), 0),
            "a view from slice 1"
        );
        assert!(
            !ok([8, 8, 3], [256, 256], shape, array(0, 0, 2), 0),
            "a view of 2 slices"
        );
        assert!(
            !ok([8, 8, 3], [256, 256], shape, array(1, 0, 3), 0),
            "a view of level 1"
        );
        assert!(
            !ok([8, 8, 3], [256, 256], shape, array(0, 0, 3), 1),
            "from slice 1"
        );
        assert!(
            !ok([8, 8, 3], [256, 256], [2, 3, 1], array(0, 0, 3), 0),
            "two levels"
        );
        assert!(
            !ok([8, 8, 3], [256, 256], [1, 3, 2], array(0, 0, 3), 0),
            "two planes"
        );
        // A view of a 2D texture shows one slice; of a volume, no array.
        let flat = [54, 4, 0, 0, 0, 0, 0, 0, 0, 0];
        assert!(ok([8, 8, 1], [256, 256], [1, 1, 1], flat, 0));
        assert!(!ok([8, 8, 3], [256, 256], shape, flat, 0));
        let volume = [54, 8, 0, 0, 3, 0, 0, 0, 0, 0];
        assert!(!ok([8, 8, 3], [256, 256], shape, volume, 0));
    }

    #[test]
    fn a_range_that_names_all_is_the_whole() {
        assert!(whole(crate::barriers::WHOLE, [1, 6, 1]));
        assert!(whole(crate::barriers::WHOLE, [1, 1, 2]));
        assert!(whole([0, 1, 0, 6, 0, 1], [1, 6, 1]));
        assert!(!whole([0, 1, 0, 5, 0, 1], [1, 6, 1]));
        assert!(!whole([0, 1, 1, 6, 0, 1], [1, 6, 1]));
        assert!(!whole([0, 1, 0, 1, 0, 1], [1, 1, 2]), "one of two planes");
        // Subresource 0 alone.
        assert!(!whole([0, 0, 0, 0, 0, 0], [1, 1, 1]));
    }

    const X: usize = 1;
    const Y: usize = 2;

    #[test]
    fn a_fill_waits_until_it_is_taken() {
        let mut f = Fills::default();
        f.wait(X, 'x');
        f.wait(Y, 'y');
        assert_eq!(f.take(X), Some('x'));
        assert_eq!(f.take(X), None);
        assert_eq!(f.take_all(), ['y']);
        assert_eq!(f.take(Y), None);
    }

    /// `SIMONE_SHADOW_HALF` and this together, as the hooks call them. The
    /// card is a model: the depth texture's and the twin's value, and the
    /// kept copy's. What the texture shows must be the same as with every
    /// fill made.
    #[test]
    fn a_held_shadow_map_shows_the_same_with_and_without_the_fills() {
        #[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
        struct Card {
            depth: u32,
            twin: u32,
            kept: u32,
        }
        // One frame of a map: into unordered access (the kept copy reads the
        // depth texture), the still part written by the program that covers or
        // by one that writes nothing here, out, then the held faces put back
        // or the draws. `again`: into unordered access once more behind it.
        let frame = |card: &mut Card,
                     leaves: bool,
                     still: Option<u32>,
                     held: bool,
                     moving: u32,
                     again: bool| {
            let mut f = Fills::<()>::default();
            let into = |f: &mut Fills<()>, card: &mut Card| {
                if leaves {
                    f.wait(X, ());
                } else {
                    card.twin = card.depth;
                }
            };
            into(&mut f, card);
            // `shadows_kept`, behind the fill or the fill that waits.
            card.kept = card.depth;
            match still {
                Some(value) => {
                    f.take(X);
                    card.twin = value;
                }
                None => {
                    if f.take(X).is_some() {
                        card.twin = card.depth;
                    }
                }
            }
            card.depth = card.twin;
            // `shadow_put_back` or a draw writes the texture.
            card.depth = if held { card.kept } else { moving };
            if again {
                into(&mut f, card);
                if f.take(X).is_some() {
                    card.twin = card.depth;
                }
                card.depth = card.twin;
            }
        };
        let (mut old, mut new) = (Card::default(), Card::default());
        for n in 0..32u32 {
            let still = (n % 5 != 0).then_some(1000 + n);
            let (held, again) = (n % 2 == 1, n % 3 == 0);
            frame(&mut old, false, still, held, 2000 + n, again);
            frame(&mut new, true, still, held, 2000 + n, again);
            assert_eq!(old.depth, new.depth, "frame {n}");
            assert_eq!(old.kept, new.kept, "frame {n}");
        }
    }
}
