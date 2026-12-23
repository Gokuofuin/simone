//! How often a build of a table's list repeats an earlier build (step 0 of the
//! design note for a content cache of table lists; a measurement, no
//! behaviour change).
//!
//! `State::stand` builds a table's list from the table's records: one 32-byte
//! record for each entry its layout names. Two builds from the same count,
//! entries and record bytes give the same words as long as the staged slots
//! the records name stand where they were (one live serial of a state). A
//! second hash leaves out the constant buffer views' records, which differ
//! with each draw: a build that is equal in the rest would be a hit of a
//! cache that takes the constant views' words anew.
//!
//! Each build (the lists made from the list of the fill before included) is
//! hashed ([`content`]) and looked up in two places ([`note`]): the builds of
//! the same state in its live serial ([`InState`]), and the builds the
//! calling thread made in the 2 frames before this one and the frame now
//! ([`Recent`]). The counts are in `crate::tablefill`'s report. Only with
//! `SIMONE_CARD_TIMES` or in a diagnostics build ([`crate::tablefill::counting`]).

use crate::host::{FastSet, Reuse};
use crate::tablefill::{CBV, CLASS_SHIFT, INDEX};
use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// What a build's content hashes to: all its entries, and its entries but
/// the constant buffer views.
pub(crate) struct Hashes {
    pub(crate) all: u64,
    pub(crate) no_cbv: u64,
}

const SEED: u64 = 0x2545_F491_4F6C_DD1D;
/// What an entry with no record (past the heap's end) hashes as.
const NO_RECORD: u64 = 0xA5A5_5A5A_C3C3_3C3C;

/// One step of the hash: each step is a bijection of the hash for a given
/// word, so two inputs that differ in one word never have the same hash.
fn mix(h: u64, x: u64) -> u64 {
    (h.rotate_left(5) ^ x).wrapping_mul(0x517C_C1B7_2722_0A95)
}

/// The hash `h` after an entry: its index and class, then its record's 32
/// bytes (as four words) or the mark of none.
fn entry(h: u64, shape: u64, record: Option<[u64; 4]>) -> u64 {
    let h = mix(h, shape);
    match record {
        Some(words) => words.into_iter().fold(h, mix),
        None => mix(h, NO_RECORD),
    }
}

/// The content hashes of a table's build: its `count` of slots, its entries
/// that lie in the heap (`in_heap`), the entries as the layout names them
/// (`entries`: each its index in the table and its class at
/// `CLASS_SHIFT`, as `crate::tablefill::entries` puts them) and the record
/// of each, which `record` reads by the entry's index (none past the heap's
/// end).
pub(crate) fn content(
    count: u32,
    in_heap: u32,
    entries: &[u32],
    mut record: impl FnMut(u32) -> Option<[u64; 4]>,
) -> Hashes {
    let start = mix(mix(SEED, u64::from(count)), u64::from(in_heap.min(count)));
    let (mut all, mut no_cbv) = (start, start);
    for &e in entries {
        let shape = u64::from(e & (INDEX | 3 << CLASS_SHIFT));
        let words = record(e & INDEX);
        all = entry(all, shape, words);
        if e >> CLASS_SHIFT & 3 != CBV {
            no_cbv = entry(no_cbv, shape, words);
        }
    }
    Hashes { all, no_cbv }
}

/// The hashes of the builds of one state in its live serial.
#[derive(Default)]
pub(crate) struct InState {
    serial: u64,
    all: FastSet<u64>,
    no_cbv: FastSet<u64>,
}

impl InState {
    /// Whether builds of `h` were made under `serial` before, for each hash;
    /// `h` is noted. Another serial than the last one forgets the rest.
    fn probe(&mut self, serial: u64, h: &Hashes) -> (bool, bool) {
        if self.serial != serial {
            self.clear();
            self.serial = serial;
        }
        (!self.all.insert(h.all), !self.no_cbv.insert(h.no_cbv))
    }

    /// For the end of the state's live serial (`State::tables_done`).
    pub(crate) fn clear(&mut self) {
        self.serial = 0;
        self.all.reuse();
        self.no_cbv.reuse();
    }
}

/// Frames ended (the present) since the start: the clock of [`Recent`].
static FRAME: AtomicU64 = AtomicU64::new(0);

/// At the end of a frame, with the sums on.
pub(crate) fn frame() {
    FRAME.fetch_add(1, Relaxed);
}

/// The hashes of a thread's builds in the frame now and the 2 frames before
/// it: the sets of the frame now, one frame ago and two frames ago.
#[derive(Default)]
struct Recent {
    frame: u64,
    sets: [(FastSet<u64>, FastSet<u64>); 3],
}

impl Recent {
    /// The clock reads `now`: each frame that went by moves the sets back.
    fn advance(&mut self, now: u64) {
        let behind = now.saturating_sub(self.frame);
        self.frame = now;
        if behind >= 3 {
            for (all, no_cbv) in &mut self.sets {
                all.clear();
                no_cbv.clear();
            }
            return;
        }
        for _ in 0..behind {
            self.sets.rotate_right(1);
            self.sets[0].0.clear();
            self.sets[0].1.clear();
        }
    }

    /// Whether a build of `h` was made in the 2 frames before this one, for
    /// each hash; `h` is noted for the frame now.
    fn probe(&mut self, h: &Hashes) -> (bool, bool) {
        let [_, (all1, cbv1), (all2, cbv2)] = &self.sets;
        let seen = (
            all1.contains(&h.all) || all2.contains(&h.all),
            cbv1.contains(&h.no_cbv) || cbv2.contains(&h.no_cbv),
        );
        self.sets[0].0.insert(h.all);
        self.sets[0].1.insert(h.no_cbv);
        seen
    }
}

thread_local! {
    static RECENT: RefCell<Recent> = RefCell::new(Recent::default());
}

/// A build of the state `in_state` under live serial `serial` has the
/// content hashes `h`; `fresh`: it was not made from the list of the fill
/// before. Counted in `crate::tablefill`'s report.
pub(crate) fn note(in_state: &mut InState, serial: u64, h: &Hashes, fresh: bool) {
    use crate::tablefill::{N, add};
    let (serial_all, serial_no_cbv) = in_state.probe(serial, h);
    let (recent_all, recent_no_cbv) = RECENT.with(|r| {
        let mut r = r.borrow_mut();
        r.advance(FRAME.load(Relaxed));
        r.probe(h)
    });
    let count = |n: N, fresh_n: N, hit: bool| {
        if hit {
            add(n, 1);
            if fresh {
                add(fresh_n, 1);
            }
        }
    };
    count(N::HashSerial, N::HashFreshSerial, serial_all);
    count(N::HashSerialNoCbv, N::HashFreshSerialNoCbv, serial_no_cbv);
    count(N::HashFrames, N::HashFreshFrames, recent_all);
    count(N::HashFramesNoCbv, N::HashFreshFramesNoCbv, recent_no_cbv);
    add(N::HashBuilds, 1);
    if fresh {
        add(N::HashFresh, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tablefill::{SRV, UAV};

    fn entries() -> Vec<u32> {
        vec![
            SRV << CLASS_SHIFT,
            1 | UAV << CLASS_SHIFT,
            2 | CBV << CLASS_SHIFT,
            3 | SRV << CLASS_SHIFT,
        ]
    }

    fn record(k: u32) -> Option<[u64; 4]> {
        (k < 4).then(|| {
            [
                u64::from(k) + 1,
                0x1111 * u64::from(k),
                0xFFFF_0000_0000_0000,
                7,
            ]
        })
    }

    #[test]
    fn the_same_content_has_the_same_hashes() {
        let a = content(8, 6, &entries(), record);
        let b = content(8, 6, &entries(), record);
        assert_eq!((a.all, a.no_cbv), (b.all, b.no_cbv));
    }

    #[test]
    fn one_changed_byte_changes_the_hash() {
        let a = content(8, 6, &entries(), record);
        for (entry, word, bit) in [(0, 0, 0), (1, 2, 63), (3, 3, 17), (3, 1, 40)] {
            let b = content(8, 6, &entries(), |k| {
                let mut r = record(k)?;
                if k == entry {
                    r[word] ^= 1 << bit;
                }
                Some(r)
            });
            assert_ne!(a.all, b.all, "record {entry} word {word} bit {bit}");
        }
    }

    #[test]
    fn the_count_the_heap_and_the_entries_are_part_of_the_content() {
        let a = content(8, 6, &entries(), record);
        assert_ne!(a.all, content(9, 6, &entries(), record).all);
        assert_ne!(a.all, content(8, 5, &entries(), record).all);
        let mut moved = entries();
        moved[3] = 4 | SRV << CLASS_SHIFT;
        assert_ne!(a.all, content(8, 6, &moved, record).all);
        let mut class = entries();
        class[3] = 3 | UAV << CLASS_SHIFT;
        assert_ne!(a.all, content(8, 6, &class, record).all);
        // An entry with no record (past the heap) is not an entry with
        // zero words.
        let none = content(8, 6, &entries(), |k| if k == 3 { None } else { record(k) });
        let zero = content(8, 6, &entries(), |k| {
            if k == 3 { Some([0; 4]) } else { record(k) }
        });
        assert_ne!(none.all, zero.all);
        // The heap is clamped to the count.
        assert_eq!(
            content(8, 8, &entries(), record).all,
            content(8, 99, &entries(), record).all
        );
    }

    #[test]
    fn the_variant_without_constant_views_ignores_their_records() {
        let a = content(8, 6, &entries(), record);
        // Entry 2 is the constant buffer view.
        let b = content(8, 6, &entries(), |k| {
            if k == 2 {
                Some([9, 9, 9, 9])
            } else {
                record(k)
            }
        });
        assert_eq!(a.no_cbv, b.no_cbv);
        assert_ne!(a.all, b.all);
        // The other entries still count.
        let c = content(8, 6, &entries(), |k| {
            if k == 1 {
                Some([9, 9, 9, 9])
            } else {
                record(k)
            }
        });
        assert_ne!(a.no_cbv, c.no_cbv);
    }

    #[test]
    fn a_state_knows_the_builds_of_its_live_serial() {
        let (a, b) = (
            content(8, 6, &entries(), record),
            content(9, 6, &entries(), record),
        );
        let mut s = InState::default();
        assert_eq!(s.probe(5, &a), (false, false));
        assert_eq!(s.probe(5, &a), (true, true));
        assert_eq!(s.probe(5, &b), (false, false));
        // Another serial forgets the builds.
        assert_eq!(s.probe(6, &a), (false, false));
        // So does the end of the serial.
        s.clear();
        assert_eq!(s.probe(6, &a), (false, false));
    }

    #[test]
    fn a_thread_knows_the_builds_of_the_last_two_frames() {
        let a = content(8, 6, &entries(), record);
        let b = content(8, 6, &entries(), |k| {
            if k == 2 { Some([1; 4]) } else { record(k) }
        });
        let mut r = Recent::default();
        r.advance(10);
        assert_eq!(r.probe(&a), (false, false));
        // The frame now is not "before".
        assert_eq!(r.probe(&a), (false, false));
        r.advance(11);
        assert_eq!(r.probe(&a), (true, true));
        // `b` equals `a` but for the constant view.
        assert_eq!(r.probe(&b), (false, true));
        r.advance(12);
        assert_eq!(r.probe(&a), (true, true));
        // Two frames after the last build of `a`, it is known still.
        r.advance(14);
        assert_eq!(r.probe(&a), (true, true));
        // Three or more frames after, no more.
        r.advance(20);
        assert_eq!(r.probe(&b), (false, false));
    }

    #[test]
    fn a_hash_seen_two_frames_ago_is_still_known() {
        let a = content(8, 6, &entries(), record);
        let mut r = Recent::default();
        r.advance(1);
        r.probe(&a);
        r.advance(3);
        assert_eq!(r.probe(&a), (true, true));
        r.advance(4);
        // (Seen again at frame 3, so known now.)
        assert_eq!(r.probe(&a), (true, true));
        r.advance(7);
        assert_eq!(r.probe(&a), (false, false));
    }
}
