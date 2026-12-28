//! The shadow maps of the local lights, half of them each frame
//! (`SIMONE_SHADOW_HALF`, off by default).
//!
//! What the title does each frame with a light whose shadow moves (its phase
//! 21): the map is a depth texture array, one texture for a light and one
//! slice for a face. A compute program copies the light's kept map of what
//! stands still over all slices of it (through the colour twin,
//! `crate::resource::Twin`), then one list draws the cars, people and other
//! moving things into the slices, then all maps go to the lighting together.
//!
//! What this does: in every second frame the draws into a map are left out,
//! and the slices that the last frame drew are put back from a copy of the
//! map as the last frame left it. So the map shows the moving things one
//! frame late. The copy is made where the title takes the whole map from the
//! shaders into unordered access, ahead of the program that overwrites it
//! ([`Map::entered`]).
//!
//! The draws cannot be left out together with the title's copy of the still
//! part: that copy is in another list, which can be replayed before the
//! lists of the draws are recorded, so nothing there says whether the light
//! has moved. At the draw it is known ([`Map::drawn`]): the light's view
//! constants are in the table of the draw. A map is drawn at once when
//! - the last frame did not draw it (nothing to hold),
//! - the light's constants differ from the last frame's (another light, or
//!   one that moves),
//! - the face was not drawn in the last frame (something came into it), or
//! - the title did not enter the map in the usual way.
//!
//! `turns` holds in every second window of `SIMONE_GPU_PASSES` and says so
//! in the log: old and new in one run. `probe` holds nothing and reports
//! which words of the constants change.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// The 32-bit words of the light's view constants (480 bytes).
pub(crate) const WORDS: usize = 120;
/// The bytes of the view constants, and of the frame's constants that the
/// title's tables have just before them.
pub(crate) const VIEW_BYTES: u32 = 480;
pub(crate) const BEFORE_BYTES: u32 = 656;
pub(crate) type Words = [u32; WORDS];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Off,
    On,
    Turns,
    Probe,
}

fn mode_of(value: Option<&str>) -> Mode {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => Mode::On,
        Some("turns") => Mode::Turns,
        Some("probe") => Mode::Probe,
        _ => Mode::Off,
    }
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = mode_of(std::env::var("SIMONE_SHADOW_HALF").ok().as_deref());
        if mode != Mode::Off {
            tracing::info!(
                ?mode,
                "shadow maps of the local lights: half of them each frame (SIMONE_SHADOW_HALF)"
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

/// Whether a depth texture of `shape` (mips, slices, planes) can be a local
/// light's map: an array of one mip with one plane. `stencil`: its twin
/// stands for a stencil plane.
pub(crate) fn takes(shape: [u32; 3], stencil: bool) -> bool {
    let [mips, slices, planes] = shape;
    mips == 1 && (2..=6).contains(&slices) && planes == 1 && !stencil
}

/// The frame that is recorded (the presents so far, from 1) and whether maps
/// are held in it (bit 0), in one word: the save and the draws of a map in
/// one frame must agree on both.
static NOW: AtomicU64 = AtomicU64::new(1 << 1);
/// Windows of the pass report so far.
static WINDOWS: AtomicU64 = AtomicU64::new(0);

/// The frame recorded now, and whether maps are held in it.
#[inline]
pub(crate) fn now() -> (u64, bool) {
    let word = NOW.load(Relaxed);
    (word >> 1, word & 1 != 0)
}

fn holds_in(mode: Mode, window: u64) -> bool {
    match mode {
        Mode::On => true,
        Mode::Turns => window % 2 == 1,
        Mode::Off | Mode::Probe => false,
    }
}

/// At each frame presented.
#[inline]
pub(crate) fn frame() {
    if !on() {
        return;
    }
    let next = (NOW.load(Relaxed) >> 1) + 1;
    NOW.store(
        next << 1 | u64::from(holds_in(mode(), WINDOWS.load(Relaxed))),
        Relaxed,
    );
    add(N::Frames, 1);
}

/// What is counted between two reports.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum N {
    Frames,
    /// Maps drawn, and maps held.
    Drawn,
    Held,
    /// Draw-type commands left out.
    Left,
    /// Maps due to be held that were drawn: not drawn in the last frame,
    /// other constants, a face the last frame did not draw, the map not
    /// entered as usual.
    Gap,
    Moved,
    NewFace,
    NotEntered,
    /// Draws whose tables did not show the constants.
    NoWords,
    /// In a held map: a face with other constants than the held ones.
    Late,
    /// A held map whose copy was not made in its frame (it rests, [`REST`]).
    Missed,
    /// Draws or entries of a frame before the one the map is in.
    Old,
    /// Maps entered, and entered twice in one frame.
    Entered,
    Twice,
}
const COUNTS: usize = N::Twice as usize + 1;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
/// `probe`: faces compared with the last frame's, those with a word changed,
/// and how often each word had changed.
static COMPARED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static CHANGED: [AtomicU64; WORDS] = [const { AtomicU64::new(0) }; WORDS];

pub(crate) fn add(n: N, by: u64) {
    COUNT[n as usize].fetch_add(by, Relaxed);
}

/// Behind each report of `SIMONE_GPU_PASSES`: what was counted in its
/// window, and in turns the other side begins.
pub(crate) fn window() {
    if !on() {
        return;
    }
    let (_, held) = now();
    let n: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let frames = n[N::Frames as usize].max(1) as f64;
    let each = |k: N| n[k as usize] as f64 / frames;
    tracing::info!(
        "shadow half: this window {} the maps ({} frames), a frame: {:.2} maps drawn, {:.2} held, {:.1} draws left out, \
         {:.2} entered; due but drawn: {:.2} not drawn before, {:.2} other constants, {:.2} new face, {:.2} not entered; in all: \
         {} draws with no constants, {} late, {} missed, {} old, {} entered twice",
        if held { "HOLDS" } else { "draws" },
        n[N::Frames as usize],
        each(N::Drawn),
        each(N::Held),
        each(N::Left),
        each(N::Entered),
        each(N::Gap),
        each(N::Moved),
        each(N::NewFace),
        each(N::NotEntered),
        n[N::NoWords as usize],
        n[N::Late as usize],
        n[N::Missed as usize],
        n[N::Old as usize],
        n[N::Twice as usize],
    );
    if mode() == Mode::Probe {
        let words: Vec<String> = CHANGED
            .iter()
            .enumerate()
            .filter_map(|(i, c)| match c.swap(0, Relaxed) {
                0 => None,
                c => Some(format!("{i}:{c}")),
            })
            .collect();
        tracing::info!(
            "shadow half: {} faces compared with the last frame's, {} with a change; changes by word: {}",
            COMPARED[0].swap(0, Relaxed),
            COMPARED[1].swap(0, Relaxed),
            words.join(" "),
        );
    }
    WINDOWS.fetch_add(1, Relaxed);
}

/// What a draw into a face does.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Answer {
    Draw,
    /// The draw is left out: the map is held and was put back already.
    Leave,
    /// The first draw of a held map: these faces are put back from the copy,
    /// and the draw is left out.
    PutBack(Vec<u32>),
}

/// The most sets of constants a face is known by.
const SETS: usize = 4;
/// The frames a map is not held for after a held frame that had no copy,
/// doubled with each such frame, at most this many times: while the world
/// loads, presents and lists do not go in step.
const REST: u64 = 32;
const MOST_REST: u32 = 7;

/// The draws of one frame into a map.
#[derive(Default, Debug)]
struct Drawn {
    frame: u64,
    held: bool,
    /// The list the held map was last put back in.
    list: u64,
    /// A face had no constants to be known by, or more than [`SETS`] sets.
    unclear: bool,
    /// The faces drawn, each with the sets of constants it was drawn with:
    /// the title draws some faces with two.
    faces: Vec<(u32, Vec<Words>)>,
}

impl Drawn {
    fn face(&self, face: u32) -> Option<&[Words]> {
        self.faces
            .iter()
            .find(|f| f.0 == face)
            .map(|f| f.1.as_slice())
    }

    /// A draw into `face` with `words`, in a frame that draws the map.
    fn note(&mut self, face: u32, words: Option<&Words>) {
        let Some(words) = words else {
            self.unclear = true;
            return;
        };
        let Some((_, sets)) = self.faces.iter_mut().find(|f| f.0 == face) else {
            self.faces.push((face, vec![*words]));
            return;
        };
        if sets.contains(words) {
            return;
        }
        say_two(face, &sets[0], words);
        if sets.len() < SETS {
            sets.push(*words);
        } else {
            self.unclear = true;
        }
    }
}

/// What is known of one light's map: kept with the depth texture's twin.
#[derive(Debug)]
pub(crate) struct Map {
    /// Which half of the maps it is in.
    half: u64,
    known: Mutex<Known>,
}

#[derive(Default, Debug)]
struct Known {
    /// The frame the title last entered the map in, and the one the copy was
    /// last made in (0: none).
    entered: u64,
    copied: u64,
    /// Not held before this frame: a held frame had no copy, which has
    /// happened `misses` times.
    rests: u64,
    misses: u32,
    drawn: Drawn,
}

impl Default for Map {
    fn default() -> Map {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Map {
            half: NEXT.fetch_add(1, Relaxed) % 2,
            known: Mutex::default(),
        }
    }
}

impl Map {
    fn due(&self, frame: u64) -> bool {
        frame % 2 == self.half
    }

    /// The title takes the whole map from the shaders into unordered access
    /// in `frame`: whether the copy of the map is to be made here.
    pub(crate) fn entered(&self, frame: u64, holds: bool) -> bool {
        let mut k = self.known.lock().unwrap_or_else(|e| e.into_inner());
        if frame < k.entered {
            add(N::Old, 1);
            return false;
        }
        add(
            if frame == k.entered {
                N::Twice
            } else {
                N::Entered
            },
            1,
        );
        k.entered = frame;
        let copy = holds && frame >= k.rests && self.due(frame);
        if copy {
            k.copied = frame;
        }
        copy
    }

    /// A draw into `face` of the map in `frame`, whose light has the
    /// constants `words`. `list`: the number of the list it is in. All draws
    /// into a map in one frame are in one list, so another list in the same
    /// frame is the title's next frame, recorded ahead of the present: its
    /// map has been overwritten since, and is put back once more.
    pub(crate) fn drawn(
        &self,
        frame: u64,
        holds: bool,
        list: u64,
        face: u32,
        words: Option<&Words>,
    ) -> Answer {
        let mut k = self.known.lock().unwrap_or_else(|e| e.into_inner());
        let k = &mut *k;
        if frame < k.drawn.frame {
            add(N::Old, 1);
            return Answer::Draw;
        }
        if words.is_none() {
            add(N::NoWords, 1);
        }
        if frame > k.drawn.frame {
            if k.drawn.held && k.copied != k.drawn.frame {
                add(N::Missed, 1);
                k.misses += 1;
                k.rests = frame + (REST << k.misses.min(MOST_REST));
            }
            let before = std::mem::take(&mut k.drawn);
            if mode() == Mode::Probe {
                compare(&before, frame, face, words);
            }
            let hold = holds && frame >= k.rests && self.due(frame) && {
                let why = if before.frame + 1 != frame || before.held {
                    Some(N::Gap)
                } else if k.copied == 0 || k.entered + 1 < frame {
                    Some(N::NotEntered)
                } else {
                    match (before.face(face), words) {
                        _ if before.unclear => Some(N::Moved),
                        (None, _) => Some(N::NewFace),
                        (Some(sets), Some(words)) if sets.contains(words) => None,
                        _ => Some(N::Moved),
                    }
                };
                if let Some(why) = why {
                    add(why, 1);
                }
                why.is_none()
            };
            add(if hold { N::Held } else { N::Drawn }, 1);
            if hold {
                let faces = before.faces.iter().map(|f| f.0).collect();
                k.drawn = Drawn {
                    frame,
                    held: true,
                    list,
                    ..before
                };
                return Answer::PutBack(faces);
            }
            k.drawn.frame = frame;
        }
        let same = match (k.drawn.face(face), words) {
            (Some(sets), Some(words)) => Some(sets.contains(words)),
            _ => None,
        };
        if k.drawn.held {
            if list != k.drawn.list && same == Some(true) {
                k.drawn.list = list;
                return Answer::PutBack(k.drawn.faces.iter().map(|f| f.0).collect());
            }
            // (A face the last frame did not draw has the still part from the
            // title's copy: what came into it is drawn on that.)
            if same == Some(true) {
                return Answer::Leave;
            }
            if same == Some(false) {
                add(N::Late, 1);
            }
            return Answer::Draw;
        }
        k.drawn.note(face, words);
        Answer::Draw
    }
}

/// A face drawn with two sets of constants in one frame: the words that
/// differ, for the first few.
fn say_two(face: u32, a: &Words, b: &Words) {
    static LEFT: AtomicU64 = AtomicU64::new(6);
    if LEFT
        .fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1))
        .is_err()
    {
        return;
    }
    let words: Vec<String> = (0..WORDS)
        .filter(|&i| a[i] != b[i])
        .map(|i| format!("{i}: {} / {}", f32::from_bits(a[i]), f32::from_bits(b[i])))
        .collect();
    tracing::info!(
        face,
        "shadow half: a face drawn with two sets of constants: {}",
        words.join(", ")
    );
}

/// `probe`: the words of the first drawn face against the last frame's.
fn compare(before: &Drawn, frame: u64, face: u32, words: Option<&Words>) {
    let (Some([a, ..]), Some(b)) = (before.face(face), words) else {
        return;
    };
    if before.frame + 1 != frame {
        return;
    }
    COMPARED[0].fetch_add(1, Relaxed);
    let mut any = false;
    for (i, (a, b)) in a.iter().zip(b).enumerate() {
        if a != b {
            CHANGED[i].fetch_add(1, Relaxed);
            any = true;
        }
    }
    COMPARED[1].fetch_add(u64::from(any), Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Words = [1; WORDS];
    const B: Words = [2; WORDS];
    const LIST: u64 = 7;

    fn map() -> Map {
        Map {
            half: 0,
            known: Mutex::default(),
        }
    }

    /// A frame of the title: the map entered, then a draw into each face.
    fn frame(m: &Map, at: u64, faces: &[(u32, &Words)]) -> Vec<Answer> {
        m.entered(at, true);
        faces
            .iter()
            .map(|&(f, w)| m.drawn(at, true, LIST, f, Some(w)))
            .collect()
    }

    fn put(faces: &[u32]) -> Answer {
        Answer::PutBack(faces.to_vec())
    }

    #[test]
    fn a_light_that_stands_still_is_drawn_and_held_in_turns() {
        let m = map();
        let faces = [(0, &A), (2, &B)];
        assert_eq!(frame(&m, 10, &faces), [Answer::Draw, Answer::Draw]);
        assert_eq!(frame(&m, 11, &faces), [Answer::Draw, Answer::Draw]);
        assert_eq!(frame(&m, 12, &faces), [put(&[0, 2]), Answer::Leave]);
        assert_eq!(frame(&m, 13, &faces), [Answer::Draw, Answer::Draw]);
        assert_eq!(frame(&m, 14, &faces), [put(&[0, 2]), Answer::Leave]);
    }

    #[test]
    fn the_other_half_is_held_in_the_other_frames() {
        let m = Map {
            half: 1,
            known: Mutex::default(),
        };
        for at in 10..14 {
            frame(&m, at, &[(0, &A)]);
        }
        assert_eq!(frame(&m, 14, &[(0, &A)]), [Answer::Draw]);
        assert_eq!(frame(&m, 15, &[(0, &A)]), [put(&[0])]);
    }

    #[test]
    fn a_light_that_moved_is_drawn_at_once() {
        let m = map();
        frame(&m, 10, &[(0, &A)]);
        frame(&m, 11, &[(0, &A), (1, &A)]);
        assert_eq!(
            frame(&m, 12, &[(0, &B), (1, &B)]),
            [Answer::Draw, Answer::Draw]
        );
        // One word is enough.
        frame(&m, 13, &[(0, &A)]);
        let mut near = A;
        near[WORDS - 1] = 7;
        assert_eq!(frame(&m, 14, &[(0, &near)]), [Answer::Draw]);
    }

    #[test]
    fn a_map_the_last_frame_did_not_draw_is_drawn() {
        let m = map();
        frame(&m, 10, &[(0, &A)]);
        // Nothing moved near the light in frame 11.
        m.entered(11, true);
        assert_eq!(frame(&m, 12, &[(0, &A)]), [Answer::Draw]);
    }

    #[test]
    fn what_comes_into_a_new_face_is_drawn() {
        let m = map();
        frame(&m, 10, &[(0, &A)]);
        frame(&m, 11, &[(0, &A)]);
        // First in the frame: the whole map is drawn.
        assert_eq!(
            frame(&m, 12, &[(3, &B), (0, &A)]),
            [Answer::Draw, Answer::Draw]
        );
        frame(&m, 13, &[(0, &A)]);
        // Behind a held face: that face alone, on the title's still part, and
        // the put back does not name it.
        assert_eq!(
            frame(&m, 14, &[(0, &A), (3, &B)]),
            [put(&[0]), Answer::Draw]
        );
    }

    #[test]
    fn nothing_is_held_before_there_is_a_copy() {
        let m = map();
        frame(&m, 11, &[(0, &A)]);
        // The draws of frame 12 are replayed before the entry of frame 12.
        assert_eq!(m.drawn(12, true, LIST, 0, Some(&A)), Answer::Draw);
        assert!(m.entered(12, true));
        frame(&m, 13, &[(0, &A)]);
        assert_eq!(m.drawn(14, true, LIST, 0, Some(&A)), put(&[0]));
        assert!(m.entered(14, true));
    }

    #[test]
    fn a_map_held_with_no_copy_rests_and_is_held_again() {
        let m = map();
        for at in 10..14 {
            frame(&m, at, &[(0, &A)]);
        }
        assert_eq!(m.drawn(14, true, LIST, 0, Some(&A)), put(&[0]));
        // Frame 14 never entered it.
        let end = 15 + 2 * REST;
        for at in 15..=end {
            assert_eq!(frame(&m, at, &[(0, &A)]), [Answer::Draw], "frame {at}");
        }
        assert_eq!(frame(&m, end + 1, &[(0, &A)]), [put(&[0])]);
        // The next one rests twice as long.
        frame(&m, end + 2, &[(0, &A)]);
        assert_eq!(m.drawn(end + 3, true, LIST, 0, Some(&A)), put(&[0]));
        for at in end + 4..end + 4 + 4 * REST {
            assert_eq!(frame(&m, at, &[(0, &A)]), [Answer::Draw], "frame {at}");
        }
    }

    #[test]
    fn a_second_list_in_a_held_frame_gets_the_map_put_back_too() {
        let m = map();
        let faces = [(0, &A), (2, &B)];
        for at in 10..12 {
            frame(&m, at, &faces);
        }
        assert_eq!(frame(&m, 12, &faces), [put(&[0, 2]), Answer::Leave]);
        // The title's next frame, recorded before the present: the map was
        // entered and overwritten once more, and copied again ahead of that.
        assert!(m.entered(12, true));
        assert_eq!(m.drawn(12, true, 8, 0, Some(&A)), put(&[0, 2]));
        assert_eq!(m.drawn(12, true, 8, 2, Some(&B)), Answer::Leave);
        assert_eq!(frame(&m, 13, &faces), [Answer::Draw, Answer::Draw]);
    }

    #[test]
    fn constants_that_are_not_found_or_not_clear_draw_the_map() {
        let m = map();
        frame(&m, 10, &[(0, &A)]);
        frame(&m, 11, &[(0, &A)]);
        assert_eq!(m.drawn(12, true, LIST, 0, None), Answer::Draw);
        // A draw with no constants to be known by: not held in the next frame.
        m.entered(13, true);
        m.drawn(13, true, LIST, 0, Some(&A));
        m.drawn(13, true, LIST, 1, None);
        assert_eq!(frame(&m, 14, &[(0, &A)]), [Answer::Draw]);
    }

    #[test]
    fn a_face_with_two_sets_of_constants_is_held_while_both_stay() {
        let m = map();
        let both = [(0, &A), (0, &B)];
        frame(&m, 10, &both);
        frame(&m, 11, &both);
        assert_eq!(frame(&m, 12, &both), [put(&[0]), Answer::Leave]);
        frame(&m, 13, &both);
        // A third set in a held face: drawn.
        let c: Words = [3; WORDS];
        assert_eq!(
            frame(&m, 14, &[(0, &B), (0, &c)]),
            [put(&[0]), Answer::Draw]
        );
        // More sets than a face is known by: the next frame draws the map.
        let many: Vec<Words> = (10..11 + SETS as u32).map(|v| [v; WORDS]).collect();
        let many: Vec<_> = many.iter().map(|w| (0, w)).collect();
        frame(&m, 15, &many);
        assert_eq!(frame(&m, 16, &many)[0], Answer::Draw);
    }

    #[test]
    fn a_draw_of_a_frame_that_is_past_is_drawn() {
        let m = map();
        frame(&m, 11, &[(0, &A)]);
        assert_eq!(m.drawn(10, true, LIST, 0, Some(&A)), Answer::Draw);
        assert!(!m.entered(10, true));
    }

    #[test]
    fn the_copy_is_made_only_for_the_frames_that_hold() {
        let m = map();
        assert!(m.entered(12, true));
        assert!(!m.entered(13, true));
        assert!(!m.entered(14, false));
        frame(&m, 15, &[(0, &A)]);
        assert_eq!(m.drawn(16, false, LIST, 0, Some(&A)), Answer::Draw);
    }

    #[test]
    fn the_switch_and_the_turns() {
        assert_eq!(mode_of(None), Mode::Off);
        for off in ["", "0", "off", "no", "2"] {
            assert_eq!(mode_of(Some(off)), Mode::Off, "{off:?}");
        }
        for on in ["1", "on", "Yes", " true "] {
            assert_eq!(mode_of(Some(on)), Mode::On, "{on:?}");
        }
        assert_eq!(mode_of(Some("turns")), Mode::Turns);
        assert_eq!(mode_of(Some("probe")), Mode::Probe);
        assert_eq!(
            [0, 1, 2, 3].map(|w| holds_in(Mode::Turns, w)),
            [false, true, false, true]
        );
        assert!(holds_in(Mode::On, 0) && !holds_in(Mode::Probe, 1) && !holds_in(Mode::Off, 1));
    }
}
