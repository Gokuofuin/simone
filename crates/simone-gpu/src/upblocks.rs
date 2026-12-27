//! Uploads of written buffer objects by 4 KiB block (`SIMONE_UPLOAD_BLOCKS`).
//!
//! A buffer object (`crate::bufobj`) is title memory the CPU writes and the
//! GPU only reads. Its copy on the card gets the whole object at each close
//! of a write lock (`crate::shadow::object_written`), and most of those
//! bytes are the bytes the copy holds already. Here the upload reads the
//! object once, beside, takes a sum of each 4 KiB block, and sends only the
//! blocks whose sum differs from the sum of the last upload of that block.
//!
//! What is compared. The sums are of the bytes of the last upload that was
//! queued for the copy, block by block: the copy holds those bytes once the
//! queue has run, because the uploads of a copy are queued in the order they
//! were read (the copy's lock, [`Blocks::kept`]) and the card runs them in
//! that order. That is true only while nothing but these uploads writes the
//! copy. So the sums are dropped ([`Kept::forget`]) and the whole object goes
//! up whenever that is not sure:
//!
//! - a new copy has no sums (a release, a move, another type or size make a
//!   new copy: the sums live in the copy, [`Blocks`]);
//! - the object left the class of buffer objects (a read lock, a shader
//!   write, a copy into it, a write of the layer's: `Object::leave`);
//! - the copy was named in a GPU write ([`Blocks::gpu_may_write`]), for the
//!   rest of its life;
//! - an upload that could not be queued (no upload memory).
//!
//! With `SIMONE_UPLOAD_WATCH` (on by default) a compared upload asks the
//! host's write watch first ([`crate::watch::fresh`]) and reads only the
//! blocks the title wrote since the read whose sums are kept
//! ([`Kept::read`]): the other blocks hold the bytes of their sums, so they
//! are not changed. The asking comes before the read: a write between the
//! two is still with the kernel at the next asking, so the next read takes
//! it.
//!
//! Taken buffers and readback objects (`crate::wcheap`) are not compared:
//! shaders rewrite their copies in place and nothing declares it, so the
//! copy does not hold the bytes of the last upload.
//!
//! The sum is NH, the universal hash of UMAC, on 64-bit words with 128-bit
//! products ([`sum`]): for two different blocks of one length the sums are
//! equal with a chance of at most 2^-64 over the key, which is random and
//! made once a run ([`key`]). At 100,000 compares a second that is about
//! 2e-11 an hour of play. 16 bytes are kept for each 4 KiB (0.4 % of the
//! object). Every [`REFRESH`]th compared upload of a copy sends the whole
//! object, which ends whatever a stale block could show.
//!
//! What it costs where nothing is saved. An upload that finds more than
//! half the object changed sends the whole object and counts as a miss;
//! [`MISSES`] in a row and the copy's uploads go up with no sum for
//! [`REST_FIRST`] uploads, then one trial (a build and a compare), and the
//! rest doubles at each failed trial up to [`REST_MOST`] ([`Kept`]).
//! Objects under [`LEAST`] or over [`MOST`] bytes are never compared.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use crate::watch::Fresh;

/// The bytes one sum covers.
pub(crate) const BLOCK: usize = 4096;
/// Objects under this many bytes go up whole with no compare: the copy is
/// cheaper than the sum and a copy command for each run.
const LEAST: u64 = 64 << 10;
/// Objects over this many bytes go up whole with no compare: what is read
/// beside is kept by each thread that uploads, and stays this small.
const MOST: u64 = 4 << 20;
/// The bytes read from title memory at a time; their sums are taken while
/// they are in the cache. A multiple of [`BLOCK`].
const CHUNK: usize = 64 << 10;
/// Two runs of changed blocks with this many unchanged blocks between them,
/// or fewer, go up as one run.
const GAP: usize = 2;
/// The most runs one upload sends; over it the gap that joins two runs
/// grows.
const RUNS_MOST: usize = 16;
/// Every this many compared uploads of a copy the whole object goes up.
const REFRESH: u32 = 64;
/// This many misses in a row and the copy's uploads rest from the compare.
const MISSES: u8 = 2;
/// The uploads a copy rests after its first run of misses.
const REST_FIRST: u32 = 16;
/// The most uploads a copy rests between two trials.
const REST_MOST: u32 = 256;
/// `SIMONE_UPLOAD_BLOCKS=check`: the least time between two read backs of
/// a copy from the card, in milliseconds.
const CHECK_EVERY_MS: u64 = 50;
/// `SIMONE_UPLOAD_BLOCKS=check`, `SIMONE_UPLOAD_WATCH=check`: the faults
/// said in full; the rest are counted only.
const FAULTS_SAID: u64 = 32;

/// What `SIMONE_UPLOAD_BLOCKS` asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// Every upload sends the whole object, as before.
    Off,
    /// Compared uploads.
    On,
    /// Compared uploads, each held against the whole object.
    Check,
}

/// The mode for the switch's value (`None`: not set): on unless it is `0`,
/// `off`, `false` or `no`; `check` adds the check. Any case.
fn parse(value: Option<&str>) -> Mode {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => Mode::Off,
        Some("check") => Mode::Check,
        _ => Mode::On,
    }
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse(std::env::var("SIMONE_UPLOAD_BLOCKS").ok().as_deref());
        tracing::info!(
            ?mode,
            "perf: uploads of written buffer objects by 4 KiB block (SIMONE_UPLOAD_BLOCKS)"
        );
        mode
    })
}

/// Whether written buffer objects go up by block.
#[inline]
pub(crate) fn on() -> bool {
    mode() != Mode::Off
}

/// Whether each compared upload is held against the whole object
/// (`SIMONE_UPLOAD_BLOCKS=check`).
#[inline]
pub(crate) fn check() -> bool {
    mode() == Mode::Check
}

/// What `SIMONE_UPLOAD_WATCH` asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum WatchMode {
    /// Every compared upload reads the whole object.
    Off,
    /// A compared upload reads the blocks the write watch reports written.
    On,
    /// As `On`, and the blocks left out are read too, last, and held
    /// against their sums.
    Check,
}

/// The mode for the switch's value (`None`: not set): on unless it is `0`,
/// `off`, `false` or `no`; `check` adds the check. Any case.
fn parse_watch(value: Option<&str>) -> WatchMode {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => WatchMode::Off,
        Some("check") => WatchMode::Check,
        _ => WatchMode::On,
    }
}

/// The mode of the write watch (`SIMONE_UPLOAD_WATCH`).
#[inline]
pub(crate) fn watch_mode() -> WatchMode {
    static MODE: OnceLock<WatchMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_watch(std::env::var("SIMONE_UPLOAD_WATCH").ok().as_deref());
        tracing::info!(
            ?mode,
            "perf: compared uploads read only the blocks that the write watch reports written (SIMONE_UPLOAD_WATCH)"
        );
        mode
    })
}

/// Whether an object of `len` bytes is compared at all.
#[inline]
pub(crate) fn sized(len: u64) -> bool {
    (LEAST..=MOST).contains(&len)
}

/// The 64-bit words of the key: one for each word of a block.
const KEY_WORDS: usize = BLOCK / 8;

/// The key of the sums: random, made once a run from the standard
/// library's keyed hash, whose own key comes from the system's random
/// source. The bound on equal sums holds for a key the data does not know.
fn key() -> &'static [u64; KEY_WORDS] {
    static KEY: OnceLock<Box<[u64; KEY_WORDS]>> = OnceLock::new();
    KEY.get_or_init(|| {
        use std::hash::BuildHasher;
        let state = std::collections::hash_map::RandomState::new();
        let mut key = Box::new([0u64; KEY_WORDS]);
        for (i, word) in key.iter_mut().enumerate() {
            *word = state.hash_one(i as u64);
        }
        key
    })
}

/// 64 bytes of a block into the four sums: each pair of words, with its
/// pair of key words added, multiplied to 128 bits.
#[inline(always)]
fn sum_64(acc: &mut [u128; 4], bytes: &[u8], key: &[u64]) {
    for (j, acc) in acc.iter_mut().enumerate() {
        let a = u64::from_le_bytes(bytes[j * 16..j * 16 + 8].try_into().unwrap())
            .wrapping_add(key[j * 2]);
        let b = u64::from_le_bytes(bytes[j * 16 + 8..j * 16 + 16].try_into().unwrap())
            .wrapping_add(key[j * 2 + 1]);
        *acc = acc.wrapping_add(u128::from(a) * u128::from(b));
    }
}

/// The NH sum of `block` (at most [`BLOCK`] bytes) under `key`: the sum,
/// modulo 2^128, of the 128-bit products of each two 64-bit words of the
/// block, each word with its key word added modulo 2^64. A block that does
/// not end on 64 bytes is filled with zeros (a block has one length for
/// the life of its sums, so the fill is not confused with data).
fn sum(key: &[u64; KEY_WORDS], block: &[u8]) -> u128 {
    debug_assert!(block.len() <= BLOCK);
    let mut acc = [0u128; 4];
    let mut whole = block.chunks_exact(64);
    for (bytes, key) in (&mut whole).zip(key.chunks_exact(8)) {
        sum_64(&mut acc, bytes, key);
    }
    let rest = whole.remainder();
    if !rest.is_empty() {
        let mut last = [0u8; 64];
        last[..rest.len()].copy_from_slice(rest);
        let at = block.len() / 64 * 8;
        sum_64(&mut acc, &last, &key[at..at + 8]);
    }
    acc[0]
        .wrapping_add(acc[1])
        .wrapping_add(acc[2])
        .wrapping_add(acc[3])
}

/// Bytes of an object that go up: `len` bytes from offset `at`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub(crate) at: usize,
    pub(crate) len: usize,
}

/// Why a compared upload sends the whole object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// No sums were kept: this upload makes them.
    Build,
    /// More than half the object changed (a miss).
    Most,
    /// The [`REFRESH`]th compared upload.
    Refresh,
    /// A check found the runs short of the whole (`SIMONE_UPLOAD_BLOCKS`),
    /// or a block left out that changed (`SIMONE_UPLOAD_WATCH`).
    Fault,
}

/// What a compared upload sends.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Plan {
    /// The whole object.
    Whole(Why),
    /// These runs, in rising order; none: no block changed.
    Runs(Vec<Run>),
}

/// Why an upload sends the whole object with no sum taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Plain {
    /// The object is under [`LEAST`] or over [`MOST`].
    Size,
    /// The copy rests after misses.
    Rest,
    /// The GPU may write the copy, or the object left its class.
    Gpu,
}

/// The changed blocks of an object of `len` bytes as runs of bytes: blocks
/// next to each other are one run, and so are two runs that `gap` unchanged
/// blocks or fewer part (those go up again: a copy command costs more than
/// their bytes).
fn join(changed: &[bool], len: usize, gap: usize) -> Vec<Run> {
    let mut runs = Vec::new();
    // The run under way: its first block and its last changed one.
    let mut open: Option<(usize, usize)> = None;
    let mut close = |first: usize, last: usize| {
        let at = first * BLOCK;
        runs.push(Run {
            at,
            len: ((last + 1) * BLOCK).min(len) - at,
        });
    };
    for (i, _) in changed.iter().enumerate().filter(|(_, c)| **c) {
        open = match open {
            Some((first, last)) if i - last - 1 <= gap => Some((first, i)),
            Some((first, last)) => {
                close(first, last);
                Some((i, i))
            }
            None => Some((i, i)),
        };
    }
    if let Some((first, last)) = open {
        close(first, last);
    }
    runs
}

/// [`join`] with the gap grown until at most [`RUNS_MOST`] runs are left.
fn runs(changed: &[bool], len: usize) -> Vec<Run> {
    let mut gap = GAP;
    loop {
        let runs = join(changed, len, gap);
        if runs.len() <= RUNS_MOST {
            return runs;
        }
        gap *= 4;
    }
}

/// The asking of the write watch made just before a compared read
/// ([`Kept::ask`], [`Kept::read`]).
#[derive(Clone, Copy)]
pub(crate) struct Watch<'a> {
    /// The object's address.
    pub(crate) start: usize,
    pub(crate) fresh: &'a Fresh,
    /// The blocks the read leaves out are read too, last, and held against
    /// their sums: the bytes read are then the whole object.
    pub(crate) verify: bool,
}

/// What a compared read found ([`Kept::read`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Read {
    /// What the caller sends.
    pub(crate) plan: Plan,
    /// [`Watch::verify`]: the blocks left out whose bytes are not those of
    /// their sums ([`watch_differs`]). The plan is then the whole object.
    pub(crate) differ: Vec<usize>,
}

/// For each block of the object of `len` bytes at `start` (which need not lie
/// on a page): whether a page that holds a byte of it was written since the
/// asking `seen`, by the asking `fresh` made now. A page is if the kernel
/// names it, or if another asking after `seen` found its 64 KiB page written
/// and so reset it: the journal does not keep which 4 KiB of it.
fn written_blocks(start: usize, len: usize, seen: u64, fresh: &Fresh) -> Vec<bool> {
    use crate::watch::{KERNEL_PAGE, PAGE};
    let mut marks = vec![false; len.div_ceil(BLOCK)];
    let mut mark = |from: usize, bytes: usize| {
        let (from, to) = (from.max(start), (from + bytes).min(start + len));
        if from < to {
            marks[(from - start) / BLOCK..=(to - 1 - start) / BLOCK].fill(true);
        }
    };
    for &at in &fresh.found {
        mark(at, KERNEL_PAGE);
    }
    for &(page, asked) in &fresh.earlier {
        if asked > seen {
            mark(page * PAGE, PAGE);
        }
    }
    marks
}

/// The write watch asked about the object of `len` bytes at `start`, counted
/// with its time. `None`: the kernel refused it.
fn asked(start: usize, len: usize) -> Option<Fresh> {
    let before = Instant::now();
    let fresh = crate::watch::fresh(start, start + len);
    SUMS.add(WATCH_ASKS, 1);
    SUMS.add(WATCH_REFUSED, u64::from(fresh.is_none()));
    SUMS.add(WATCH_NS, before.elapsed().as_nanos() as u64);
    fresh
}

/// What a copy keeps between its uploads: the sums of its last upload and
/// where it stands with the compare. Under the copy's lock
/// ([`Blocks::kept`]).
#[derive(Default)]
pub(crate) struct Kept {
    /// The sum of each block of the last upload; empty: none kept, and the
    /// next compared upload sends the whole object and makes them.
    sums: Vec<u128>,
    /// The blocks the upload under way found changed.
    changed: Vec<bool>,
    /// Uploads still to go up whole with no sum (a rest after misses).
    rest: u32,
    /// The length of the rest the next run of misses gets (0: none yet).
    pause: u32,
    /// Misses in a row.
    misses: u8,
    /// Compared uploads since the whole object last went up.
    age: u32,
    /// Whether the copy's first upload was waited for ([`Kept::gate`]).
    gated: bool,
    /// The asking of the write watch made before the read whose sums are
    /// kept; 0: none, and the next compared upload reads every block.
    seen: u64,
    /// The kernel refused an asking about the object (no write watch over
    /// its memory): it is not asked again.
    unwatched: bool,
    /// `SIMONE_UPLOAD_BLOCKS=check`: the bytes the copy holds if every
    /// upload did what was planned.
    model: Vec<u8>,
}

impl Kept {
    /// The sums are dropped: the copy may hold other bytes than the last
    /// upload's, or this upload did not reach it. The next compared upload
    /// sends the whole object. The rest and the misses stay.
    pub(crate) fn forget(&mut self) {
        self.sums = Vec::new();
        self.changed = Vec::new();
        self.model = Vec::new();
        self.age = 0;
        self.seen = 0;
    }

    /// The write watch's answer for the object of `len` bytes at `start`,
    /// asked before its compared read. `None`: no write watch over it, and
    /// every block is read.
    pub(crate) fn ask(&mut self, start: usize, len: usize) -> Option<Fresh> {
        if self.unwatched {
            SUMS.add(WATCH_NONE, 1);
            return None;
        }
        let fresh = asked(start, len);
        self.unwatched = fresh.is_none();
        fresh
    }

    /// An upload begins. `allowed`: nothing but these uploads writes the
    /// copy. `None`: the upload is compared ([`Kept::read`]). Else it goes
    /// up whole with no sum, and no sums are kept after it.
    pub(crate) fn begin(&mut self, allowed: bool) -> Option<Plain> {
        if !allowed {
            self.forget();
            return Some(Plain::Gpu);
        }
        if self.rest > 0 {
            self.rest -= 1;
            return Some(Plain::Rest);
        }
        None
    }

    /// Whether the caller still has to wait for the copy's first upload
    /// (once in the copy's life, before its first compared read).
    pub(crate) fn gate(&mut self) -> bool {
        !std::mem::replace(&mut self.gated, true)
    }

    /// The sums of `chunk`'s blocks, the first of which is block `first`,
    /// against the sums kept, which they replace.
    fn chunk_sums(&mut self, key: &[u64; KEY_WORDS], first: usize, chunk: &[u8]) {
        for (b, block) in chunk.chunks(BLOCK).enumerate() {
            let s = sum(key, block);
            let i = first + b;
            self.changed[i] = self.sums[i] != s;
            self.sums[i] = s;
        }
    }

    /// A compared upload: the object's bytes are read once into `bytes`
    /// (`read(at, into)` reads title memory from offset `at`; false: not
    /// readable, and the whole object then goes up as zeros, as an upload
    /// with no compare sends it), their sums are taken and held against the
    /// sums kept, which they replace. What the caller sends from `bytes`.
    ///
    /// With `watch` and sums kept from a read that had an asking of its own,
    /// only the blocks written since that asking are read and compared. A
    /// block that was not written holds the bytes of its sum, which are the
    /// bytes the copy holds: it is read only where the plan sends it all the
    /// same (a block between two changed ones that joins their runs, or the
    /// whole object). The bytes of the others in `bytes` are NOT the
    /// object's, and nothing but the plan may be sent from it.
    pub(crate) fn read(
        &mut self,
        bytes: &mut [u8],
        watch: Option<Watch<'_>>,
        read: impl FnMut(usize, &mut [u8]) -> bool,
    ) -> Read {
        self.read_keyed(key(), bytes, watch, read)
    }

    /// Reads the blocks marked in `want` into their places in `bytes`, at
    /// most [`CHUNK`] bytes at a time, and takes their sums, which replace
    /// the sums kept. False at the first read that fails.
    fn take(
        &mut self,
        key: &[u64; KEY_WORDS],
        bytes: &mut [u8],
        want: &[bool],
        read: &mut impl FnMut(usize, &mut [u8]) -> bool,
    ) -> bool {
        let len = bytes.len();
        let mut i = 0;
        while i < want.len() {
            let run = want[i..].iter().take(CHUNK / BLOCK);
            let n = run.take_while(|w| **w).count();
            if n == 0 {
                i += 1;
                continue;
            }
            let chunk = &mut bytes[i * BLOCK..((i + n) * BLOCK).min(len)];
            let before = Instant::now();
            let readable = read(i * BLOCK, chunk);
            let between = Instant::now();
            // (No sums are kept any more where the plan put the copy to
            // rest: the blocks are read to go up, and that is all.)
            if readable && !self.sums.is_empty() {
                self.chunk_sums(key, i, chunk);
            }
            SUMS.add(READ_NS, (between - before).as_nanos() as u64);
            SUMS.add(SUM_NS, between.elapsed().as_nanos() as u64);
            if !readable {
                return false;
            }
            i += n;
        }
        true
    }

    /// The object could not be read: `bytes` are zeros, which go up whole,
    /// and the sums are theirs. Every block counts as changed: the sums of
    /// the blocks read before the unreadable one were replaced already, so
    /// they do not say what the copy holds. The next compared upload reads
    /// every block: these sums are not of the object's bytes.
    fn zeros(&mut self, key: &[u64; KEY_WORDS], bytes: &mut [u8]) {
        let before = Instant::now();
        self.seen = 0;
        bytes.fill(0);
        if !self.sums.is_empty() {
            self.chunk_sums(key, 0, bytes);
        }
        self.changed.fill(true);
        SUMS.add(SUM_NS, before.elapsed().as_nanos() as u64);
    }

    fn read_keyed(
        &mut self,
        key: &[u64; KEY_WORDS],
        bytes: &mut [u8],
        watch: Option<Watch<'_>>,
        mut read: impl FnMut(usize, &mut [u8]) -> bool,
    ) -> Read {
        let len = bytes.len();
        let blocks = len.div_ceil(BLOCK);
        let had = self.sums.len() == blocks;
        if !had {
            self.sums.clear();
            self.sums.resize(blocks, 0);
        }
        self.changed.clear();
        self.changed.resize(blocks, false);
        SUMS.add(HASHED, len as u64);
        // The asking kept from now on is the one made before this read.
        let seen = std::mem::replace(&mut self.seen, watch.map_or(0, |w| w.fresh.asked));
        let mut want = match watch {
            Some(w) if had && seen != 0 => written_blocks(w.start, len, seen, w.fresh),
            _ => vec![true; blocks],
        };
        if !self.take(key, bytes, &want, &mut read) {
            self.zeros(key, bytes);
            return Read {
                plan: self.plan(had, len),
                differ: Vec::new(),
            };
        }
        let mut plan = self.plan(had, len);
        // The blocks left out: those the plan sends are read now.
        let mut left: Vec<bool> = want.iter().map(|w| !*w).collect();
        want.fill(false);
        let whole = [Run { at: 0, len }];
        let sent: &[Run] = match &plan {
            Plan::Whole(_) => &whole,
            Plan::Runs(runs) => runs,
        };
        for r in sent {
            let run = r.at / BLOCK..(r.at + r.len).div_ceil(BLOCK);
            want[run.clone()].copy_from_slice(&left[run.clone()]);
            left[run].fill(false);
        }
        let mut readable = self.take(key, bytes, &want, &mut read);
        let mut differ = Vec::new();
        if left.contains(&true) {
            let bytes_of = |i: usize| ((i + 1) * BLOCK).min(len) - i * BLOCK;
            let skipped: usize = (0..blocks).filter(|&i| left[i]).map(bytes_of).sum();
            SUMS.add(SKIPPED, skipped as u64);
            if readable && watch.is_some_and(|w| w.verify) {
                readable = self.take(key, bytes, &left, &mut read);
                differ = (0..blocks)
                    .filter(|&i| left[i] && self.changed[i])
                    .collect();
            }
        }
        if !readable {
            // After the plan was made: the whole object goes up as zeros.
            self.zeros(key, bytes);
            differ.clear();
            plan = Plan::Whole(Why::Most);
        } else if !differ.is_empty() {
            self.age = 0;
            plan = Plan::Whole(Why::Fault);
        }
        Read { plan, differ }
    }

    /// What goes up of an object of `len` bytes whose changed blocks are
    /// marked (`had`: against sums kept), and where the copy stands after
    /// it.
    fn plan(&mut self, had: bool, len: usize) -> Plan {
        if !had {
            self.age = 0;
            return Plan::Whole(Why::Build);
        }
        let runs = runs(&self.changed, len);
        let sent: usize = runs.iter().map(|r| r.len).sum();
        if sent * 2 > len {
            // A miss: the sum was paid for and the whole object goes up.
            self.age = 0;
            self.misses += 1;
            if self.misses >= MISSES {
                let rest = self.pause.max(REST_FIRST);
                self.forget();
                self.rest = rest;
                self.pause = (rest * 2).min(REST_MOST);
                // The trial after the rest is one build and one compare.
                self.misses = MISSES - 1;
            }
            return Plan::Whole(Why::Most);
        }
        self.misses = 0;
        self.pause = 0;
        self.age += 1;
        if self.age >= REFRESH {
            self.age = 0;
            return Plan::Whole(Why::Refresh);
        }
        Plan::Runs(runs)
    }

    /// `SIMONE_UPLOAD_BLOCKS=check`: the bytes the copy holds after `plan`
    /// is carried out, against `bytes`, the whole object as it was read.
    /// False where they differ (said, counted): the caller then sends the
    /// whole object. `start`: the object's address, for the line.
    pub(crate) fn model(&mut self, start: u64, bytes: &[u8], plan: &Plan) -> bool {
        let good = match plan {
            Plan::Whole(_) => {
                self.model.clear();
                self.model.extend_from_slice(bytes);
                true
            }
            Plan::Runs(runs) if self.model.len() == bytes.len() => {
                for r in runs {
                    self.model[r.at..r.at + r.len].copy_from_slice(&bytes[r.at..r.at + r.len]);
                }
                self.model == bytes
            }
            Plan::Runs(_) => false,
        };
        if !good {
            fault(MODEL_FAULTS, "the runs sent", start, bytes, &self.model);
            self.model.clear();
            self.model.extend_from_slice(bytes);
        }
        good
    }
}

/// What a copy holds for these uploads (`crate::shadow::Shadow`).
pub(crate) struct Blocks {
    /// The copy was named in a GPU write: never compared again.
    gpu: AtomicBool,
    /// The copy's lock: held from the read of title memory to the upload's
    /// place in the queue, so that a later upload of the copy holds later
    /// bytes, and the sums are of the upload queued last.
    kept: Mutex<Kept>,
}

impl Blocks {
    pub(crate) fn new() -> Self {
        Blocks {
            gpu: AtomicBool::new(false),
            kept: Mutex::new(Kept::default()),
        }
    }

    /// The GPU may write the copy (a list declared it, a copy on the card
    /// named it): from now on every upload sends the whole object.
    pub(crate) fn gpu_may_write(&self) {
        if !self.gpu.load(Ordering::Relaxed) {
            self.gpu.store(true, Ordering::SeqCst);
        }
    }

    /// Whether [`Blocks::gpu_may_write`] was told.
    pub(crate) fn gpu(&self) -> bool {
        self.gpu.load(Ordering::SeqCst)
    }

    /// The copy's lock, with what it keeps.
    pub(crate) fn kept(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }
}

// The minute's sums.
const UPLOADS: usize = 0;
const ASKED: usize = 1;
const HASHED: usize = 2;
const SENT: usize = 3;
const READ_NS: usize = 4;
const SUM_NS: usize = 5;
const NOTHING: usize = 6;
const PARTIAL: usize = 7;
const RUNS: usize = 8;
/// Whole objects sent by a compared upload, by [`Why`] (4).
const WHOLE: usize = 9;
/// Whole objects sent with no sum, by [`Plain`] (3).
const PLAIN: usize = 13;
const NO_MEMORY: usize = 16;
const MODEL_FAULTS: usize = 17;
const CARD_CHECKS: usize = 18;
const CARD_FAULTS: usize = 19;
const CARD_UNREAD: usize = 20;
/// Bytes of the objects not compared for their size: under [`LEAST`], over
/// [`MOST`].
const SMALL_BYTES: usize = 21;
const LARGE: usize = 22;
const LARGE_BYTES: usize = 23;
/// `SIMONE_UPLOAD_WATCH`: the askings of the write watch, those the kernel
/// refused, their nanoseconds, the compared uploads not asked about (no
/// write watch over them), the bytes the upload did not need read, and for
/// the check the blocks of them whose bytes were not their sum's: in a write
/// that raced with the read, and with no write reported (faults).
const WATCH_ASKS: usize = 24;
const WATCH_REFUSED: usize = 25;
const WATCH_NS: usize = 26;
const WATCH_NONE: usize = 27;
const SKIPPED: usize = 28;
const WATCH_RACED: usize = 29;
const WATCH_FAULTS: usize = 30;
const N: usize = 31;

static SUMS: crate::minute::Sums<N> = crate::minute::Sums::new();
static MINUTE_GATE: crate::minute::Gate = crate::minute::Gate::new();
/// [`WATCH_RACED`] and [`WATCH_FAULTS`] since the start, up to the last line.
static WATCH_TOTALS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// An upload of `len` bytes went up whole with no sum.
pub(crate) fn plain(len: u64, why: Plain) {
    SUMS.add(UPLOADS, 1);
    SUMS.add(ASKED, len);
    SUMS.add(SENT, len);
    SUMS.add(PLAIN + why as usize, 1);
    if why == Plain::Size {
        if len < LEAST {
            SUMS.add(SMALL_BYTES, len);
        } else {
            SUMS.add(LARGE, 1);
            SUMS.add(LARGE_BYTES, len);
        }
    }
}

/// A compared upload of an object of `len` bytes was queued as `plan`:
/// `sent` bytes went to upload memory.
pub(crate) fn sent(len: u64, plan: &Plan, sent: u64) {
    SUMS.add(UPLOADS, 1);
    SUMS.add(ASKED, len);
    SUMS.add(SENT, sent);
    match plan {
        Plan::Whole(why) => SUMS.add(WHOLE + *why as usize, 1),
        Plan::Runs(runs) if runs.is_empty() => SUMS.add(NOTHING, 1),
        Plan::Runs(runs) => {
            SUMS.add(PARTIAL, 1);
            SUMS.add(RUNS, runs.len() as u64);
        }
    }
}

/// A compared upload of `len` bytes found no upload memory: nothing went
/// up (`crate::shadow` says so), and the copy's sums are dropped.
pub(crate) fn no_memory(len: u64) {
    SUMS.add(UPLOADS, 1);
    SUMS.add(ASKED, len);
    SUMS.add(NO_MEMORY, 1);
}

/// [`Watch::verify`] found the blocks `differ` of the object of `len` bytes
/// at `start` changed, though the asking `seen` before the read reported no
/// write of them. A second asking, after the read, tells those written since
/// (a write that raced with the read: counted) from the faults of the write
/// watch (counted, the first ones said). The whole object goes up either
/// way.
#[cold]
pub(crate) fn watch_differs(start: usize, len: usize, differ: &[usize], seen: u64) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    let written = asked(start, len).map(|again| written_blocks(start, len, seen, &again));
    for &block in differ {
        if written.as_ref().is_some_and(|w| w[block]) {
            SUMS.add(WATCH_RACED, 1);
            continue;
        }
        SUMS.add(WATCH_FAULTS, 1);
        if SAID.fetch_add(1, Ordering::Relaxed) < FAULTS_SAID {
            tracing::error!(
                "SIMONE_UPLOAD_WATCH=check: block {block} (4 KiB at {:#x}) of the buffer object at {start:#x} ({len} \
                 bytes) changed since its last upload, and the write watch reports no write of it, before the read \
                 and after it",
                start + block * BLOCK,
            );
        }
    }
}

/// `SIMONE_UPLOAD_BLOCKS=check`: whether a read back of a copy from the
/// card is due now (at most one each [`CHECK_EVERY_MS`]).
pub(crate) fn check_due() -> bool {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms().max(1);
    let last = LAST.load(Ordering::Relaxed);
    (last == 0 || now >= last + CHECK_EVERY_MS)
        && LAST
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
}

/// `SIMONE_UPLOAD_BLOCKS=check`: the copy of the object at `start` was
/// read back from the card behind its last upload (`card`; none: the read
/// failed), and `expected` is the whole object as that upload read it.
pub(crate) fn card_checked(start: u64, expected: &[u8], card: Option<&[u8]>) {
    match card {
        None => SUMS.add(CARD_UNREAD, 1),
        Some(card) => {
            SUMS.add(CARD_CHECKS, 1);
            if card != expected {
                fault(CARD_FAULTS, "the copy on the card", start, expected, card);
            }
        }
    }
}

/// Where `have` differs from `want`: the first byte, and how many blocks.
fn differs(want: &[u8], have: &[u8]) -> (usize, usize) {
    let first = want
        .iter()
        .zip(have)
        .position(|(a, b)| a != b)
        .unwrap_or(want.len().min(have.len()));
    let blocks = want
        .chunks(BLOCK)
        .zip(have.chunks(BLOCK))
        .filter(|(a, b)| a != b)
        .count();
    (first, blocks)
}

/// `SIMONE_UPLOAD_BLOCKS=check` found `what` (`have`) other than the whole
/// object (`want`): counted in sum `which`, and the first ones said.
#[cold]
fn fault(which: usize, what: &str, start: u64, want: &[u8], have: &[u8]) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    SUMS.add(which, 1);
    if SAID.fetch_add(1, Ordering::Relaxed) >= FAULTS_SAID {
        return;
    }
    let (first, blocks) = differs(want, have);
    tracing::error!(
        "SIMONE_UPLOAD_BLOCKS=check: {what} of the buffer object at {start:#x} ({} bytes) is not the whole object: \
         {} bytes held, first other byte at {first:#x}, {blocks} blocks of 4 KiB differ",
        want.len(),
        have.len(),
    );
}

/// `SIMONE_UPLOAD_WATCH`: its part of the minute's line. `totals`:
/// [`WATCH_TOTALS`].
fn watch_words(s: &[u64; N], totals: [u64; 2], ms: u64) -> String {
    let rate = |i: usize| crate::minute::a_second(s[i], ms);
    format!(
        "; write watch (SIMONE_UPLOAD_WATCH): {:.0} askings ({:.0} refused), {:.2} ms in them, {:.1} MiB of the \
         compared not needed, {:.0} compared uploads with no write watch; check, blocks not needed whose bytes \
         changed: {} in a write that raced with the read and {} with no write reported (faults) in these {:.0} s, {} \
         and {} since the start",
        rate(WATCH_ASKS),
        rate(WATCH_REFUSED),
        rate(WATCH_NS) / 1e6,
        rate(SKIPPED) / (1u64 << 20) as f64,
        rate(WATCH_NONE),
        s[WATCH_RACED],
        s[WATCH_FAULTS],
        ms as f64 / 1000.0,
        totals[0],
        totals[1],
    )
}

/// The minute's line from its sums `s` over `ms` milliseconds.
fn line(s: &[u64; N], ms: u64) -> String {
    let rate = |i: usize| crate::minute::a_second(s[i], ms);
    let mib = |i: usize| rate(i) / (1u64 << 20) as f64;
    let ms_a_second = |i: usize| rate(i) / 1e6;
    let saved = if s[ASKED] == 0 {
        0.0
    } else {
        100.0 - s[SENT] as f64 * 100.0 / s[ASKED] as f64
    };
    let mut line = format!(
        "uploads of written buffer objects by 4 KiB block (SIMONE_UPLOAD_BLOCKS), a second over {:.0} s: {:.0} \
         uploads, {:.1} MiB asked, {:.1} MiB compared, {:.1} MiB uploaded ({saved:.1} % less than asked); {:.2} ms in \
         the read of the compared, {:.2} ms in the compare; compared uploads: {:.0} with no block changed, {:.0} in \
         part ({:.0} runs), whole {:.1} to make sums, {:.1} over half changed, {:.1} each {REFRESH}th; not compared: \
         {:.0} by size ({:.1} MiB under 64 KiB, {:.1} uploads and {:.1} MiB over 4 MiB), {:.0} at rest, {:.1} the \
         GPU may write; {} with no upload memory",
        ms as f64 / 1000.0,
        rate(UPLOADS),
        mib(ASKED),
        mib(HASHED),
        mib(SENT),
        ms_a_second(READ_NS),
        ms_a_second(SUM_NS),
        rate(NOTHING),
        rate(PARTIAL),
        rate(RUNS),
        rate(WHOLE + Why::Build as usize),
        rate(WHOLE + Why::Most as usize),
        rate(WHOLE + Why::Refresh as usize),
        rate(PLAIN + Plain::Size as usize),
        mib(SMALL_BYTES),
        rate(LARGE),
        mib(LARGE_BYTES),
        rate(PLAIN + Plain::Rest as usize),
        rate(PLAIN + Plain::Gpu as usize),
        s[NO_MEMORY],
    );
    if check() {
        line.push_str(&format!(
            "; check: {} uploads whose runs were not the whole object, {} copies read back from the card, {} of \
             them not the whole object, {} not read",
            s[MODEL_FAULTS], s[CARD_CHECKS], s[CARD_FAULTS], s[CARD_UNREAD],
        ));
    }
    line
}

/// At each frame presented: once a minute the sums are a line.
pub(crate) fn frame() {
    if !on() {
        return;
    }
    let Some(ms) = MINUTE_GATE.due(crate::host::now_ms()) else {
        return;
    };
    let s = SUMS.take();
    let mut line = line(&s, ms);
    if watch_mode() != WatchMode::Off {
        let totals = [(0, WATCH_RACED), (1, WATCH_FAULTS)]
            .map(|(i, sum)| WATCH_TOTALS[i].fetch_add(s[sum], Ordering::Relaxed) + s[sum]);
        line.push_str(&watch_words(&s, totals, ms));
    }
    tracing::info!("{line}");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key for the tests: fixed, every word odd and its own.
    fn test_key() -> Box<[u64; KEY_WORDS]> {
        let mut key = Box::new([0u64; KEY_WORDS]);
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for word in key.iter_mut() {
            x = x.wrapping_mul(0xD134_2543_DE82_EF95).wrapping_add(1);
            *word = x | 1;
        }
        key
    }

    /// `len` bytes that depend on `seed`, no two the same for long.
    fn bytes(len: usize, seed: u64) -> Vec<u8> {
        let mut x = seed.wrapping_mul(0x2545_F491_4F6C_DD1D) | 1;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect()
    }

    fn marks(len: usize, changed: &[usize]) -> Vec<bool> {
        let mut m = vec![false; len];
        for &i in changed {
            m[i] = true;
        }
        m
    }

    /// One compared upload of `now` with nothing unreadable.
    fn upload(kept: &mut Kept, key: &[u64; KEY_WORDS], now: &[u8]) -> (Vec<u8>, Plan) {
        let mut beside = vec![0xEEu8; now.len()];
        let read = kept.read_keyed(key, &mut beside, None, |at, into| {
            into.copy_from_slice(&now[at..at + into.len()]);
            true
        });
        assert!(read.differ.is_empty());
        (beside, read.plan)
    }

    /// The asking `asked` of the write watch that found the 4 KiB pages at
    /// `found` written, with nothing in the journal from before.
    fn fresh(asked: u64, found: &[usize]) -> Fresh {
        Fresh {
            asked,
            earlier: Vec::new(),
            found: found.to_vec(),
        }
    }

    /// One compared upload of `now`, which lies at `start`, after the
    /// asking `fresh` (`SIMONE_UPLOAD_WATCH`): what was read beside, what
    /// the read found, and the blocks read, in the order they were read.
    fn watched(
        kept: &mut Kept,
        key: &[u64; KEY_WORDS],
        now: &[u8],
        start: usize,
        fresh: &Fresh,
        verify: bool,
    ) -> (Vec<u8>, Read, Vec<usize>) {
        let mut beside = vec![0xEEu8; now.len()];
        let mut blocks = Vec::new();
        let watch = Watch {
            start,
            fresh,
            verify,
        };
        let read = kept.read_keyed(key, &mut beside, Some(watch), |at, into| {
            assert_eq!(at % BLOCK, 0);
            blocks.extend(at / BLOCK..(at + into.len()).div_ceil(BLOCK));
            into.copy_from_slice(&now[at..at + into.len()]);
            true
        });
        (beside, read, blocks)
    }

    /// A model of the kernel's write watch over an object and of the
    /// journal of `crate::watch`, with another reader that resets pages.
    struct Kernel {
        /// The number of the first 4 KiB page modelled.
        base: usize,
        /// Written since last reset, for each 4 KiB page.
        dirty: Vec<bool>,
        /// 64 KiB page → the asking that last found it written.
        journal: std::collections::BTreeMap<usize, u64>,
        asked: u64,
    }

    impl Kernel {
        const WIDE: usize = crate::watch::PAGE;

        fn new(start: usize, len: usize) -> Self {
            let base = start / BLOCK;
            Kernel {
                base,
                dirty: vec![false; (start + len).div_ceil(BLOCK) - base],
                journal: Default::default(),
                asked: 0,
            }
        }

        /// The title wrote `[at, at + len)`.
        fn wrote(&mut self, at: usize, len: usize) {
            for p in at / BLOCK..(at + len).div_ceil(BLOCK) {
                self.dirty[p - self.base] = true;
            }
        }

        /// Another reader asks about the pages `from..to` and resets them.
        fn other(&mut self, from: usize, to: usize) {
            self.asked += 1;
            for (i, dirty) in self.dirty.iter_mut().enumerate().take(to).skip(from) {
                if std::mem::take(dirty) {
                    self.journal
                        .insert((self.base + i) * BLOCK / Self::WIDE, self.asked);
                }
            }
        }

        /// `crate::watch::fresh` of the whole object.
        fn fresh(&mut self) -> Fresh {
            let earlier = self.journal.iter().map(|(&p, &w)| (p, w)).collect();
            self.asked += 1;
            let mine = self.asked;
            let mut found = Vec::new();
            for (i, dirty) in self.dirty.iter_mut().enumerate() {
                if std::mem::take(dirty) {
                    found.push((self.base + i) * BLOCK);
                    self.journal
                        .insert((self.base + i) * BLOCK / Self::WIDE, mine);
                }
            }
            Fresh {
                asked: mine,
                earlier,
                found,
            }
        }
    }

    /// What the card holds after `plan` of `beside` over `card`.
    fn apply(card: &mut [u8], beside: &[u8], plan: &Plan) -> usize {
        match plan {
            Plan::Whole(_) => {
                card.copy_from_slice(beside);
                beside.len()
            }
            Plan::Runs(runs) => {
                for r in runs {
                    card[r.at..r.at + r.len].copy_from_slice(&beside[r.at..r.at + r.len]);
                }
                runs.iter().map(|r| r.len).sum()
            }
        }
    }

    #[test]
    fn the_switch_is_on_unless_told_off_and_check_adds_the_check() {
        assert_eq!(parse(None), Mode::On);
        assert_eq!(parse(Some("")), Mode::On);
        assert_eq!(parse(Some("1")), Mode::On);
        assert_eq!(parse(Some("on")), Mode::On);
        for off in ["0", "off", "OFF", " false ", "No"] {
            assert_eq!(parse(Some(off)), Mode::Off, "{off:?}");
        }
        assert_eq!(parse(Some("check")), Mode::Check);
        assert_eq!(parse(Some(" Check ")), Mode::Check);
    }

    #[test]
    fn the_write_watch_is_on_unless_told_off_and_check_adds_the_check() {
        for on in [
            None,
            Some(""),
            Some("1"),
            Some(" On "),
            Some("TRUE"),
            Some("2"),
        ] {
            assert_eq!(parse_watch(on), WatchMode::On, "{on:?}");
        }
        for off in ["0", "off", "OFF", " false ", "No"] {
            assert_eq!(parse_watch(Some(off)), WatchMode::Off, "{off:?}");
        }
        assert_eq!(parse_watch(Some("check")), WatchMode::Check);
        assert_eq!(parse_watch(Some(" Check ")), WatchMode::Check);
    }

    /// The fallback of the default: over memory the write watch does not
    /// watch, the asking is refused, once, and no answer is given, so the
    /// compared read takes every block.
    #[test]
    fn memory_with_no_write_watch_is_refused_and_not_asked_again() {
        let title = bytes(LEAST as usize, 65);
        let (start, len) = (title.as_ptr() as usize, title.len());
        let mut kept = Kept::default();
        assert!(kept.ask(start, len).is_none());
        assert!(kept.unwatched);
        assert!(kept.ask(start, len).is_none());
    }

    #[test]
    fn a_block_is_written_if_a_page_that_holds_a_byte_of_it_is() {
        const WIDE: usize = crate::watch::PAGE;
        let start = 9 * WIDE;
        // On a page: block and page are the same. Pages beside the object
        // mark nothing.
        let f = fresh(8, &[start - BLOCK, start + BLOCK, start + 4 * BLOCK]);
        let marks = written_blocks(start, 3 * BLOCK + 10, 5, &f);
        assert_eq!(marks, vec![false, true, false, false]);
        // 16 bytes off a page: one written page marks both blocks on it.
        let marks = written_blocks(start + 16, 3 * BLOCK, 5, &f);
        assert_eq!(marks, vec![true, true, false]);
        // Another asking after ours (5) reset 64 KiB page 9, one before it
        // page 10: all 16 blocks of the first count, none of the second.
        let mut f = fresh(8, &[]);
        f.earlier = vec![(9, 6), (10, 5)];
        let marks = written_blocks(start, 2 * WIDE, 5, &f);
        assert_eq!(marks, [vec![true; 16], vec![false; 16]].concat());
    }

    #[test]
    fn only_objects_between_the_two_sizes_are_compared() {
        assert!(!sized(0));
        assert!(!sized(LEAST - 1));
        assert!(sized(LEAST));
        assert!(sized(MOST));
        assert!(!sized(MOST + 1));
    }

    #[test]
    fn the_sum_of_a_block_follows_every_byte_of_it() {
        let key = test_key();
        let block = bytes(BLOCK, 1);
        let s = sum(&key, &block);
        assert_eq!(s, sum(&key, &bytes(BLOCK, 1)));
        // Each byte, and each bit of some: another sum.
        for at in 0..BLOCK {
            let mut other = block.clone();
            other[at] ^= 1 << (at % 8);
            assert_ne!(sum(&key, &other), s, "byte {at}");
        }
        // Two words of a pair swapped, and two pairs swapped.
        let mut swapped = block.clone();
        swapped.copy_within(8..16, 0);
        swapped[8..16].copy_from_slice(&block[0..8]);
        assert_ne!(sum(&key, &swapped), s);
        let mut swapped = block.clone();
        swapped.copy_within(64..80, 0);
        swapped[64..80].copy_from_slice(&block[0..16]);
        assert_ne!(sum(&key, &swapped), s);
        // Another key: another sum.
        let mut key2 = test_key();
        key2[3] ^= 2;
        assert_ne!(sum(&key2, &block), s);
    }

    #[test]
    fn the_sum_of_a_short_last_block_follows_every_byte_of_it() {
        let key = test_key();
        for len in [1usize, 15, 16, 17, 63, 64, 65, 100, 4095] {
            let block = bytes(len, len as u64);
            let s = sum(&key, &block);
            for at in [0, len / 2, len - 1] {
                let mut other = block.clone();
                other[at] ^= 0x80;
                assert_ne!(sum(&key, &other), s, "len {len} byte {at}");
            }
        }
    }

    #[test]
    fn the_sum_is_the_plain_nh_sum() {
        // Against the definition, word by word, with no fold in four.
        let key = test_key();
        let block = bytes(BLOCK, 7);
        let mut want = 0u128;
        for (i, pair) in block.chunks_exact(16).enumerate() {
            let a = u64::from_le_bytes(pair[..8].try_into().unwrap()).wrapping_add(key[i * 2]);
            let b = u64::from_le_bytes(pair[8..].try_into().unwrap()).wrapping_add(key[i * 2 + 1]);
            want = want.wrapping_add(u128::from(a) * u128::from(b));
        }
        assert_eq!(sum(&key, &block), want);
    }

    #[test]
    fn the_key_of_a_run_is_made_once_and_is_not_all_one_word() {
        let key = key();
        assert!(std::ptr::eq(key, super::key()));
        let first = key[0];
        assert!(key.iter().any(|w| *w != first));
    }

    #[test]
    fn neighbour_blocks_join_to_one_run() {
        let len = 16 * BLOCK;
        assert_eq!(join(&marks(16, &[]), len, 0), Vec::<Run>::new());
        assert_eq!(
            join(&marks(16, &[5]), len, 0),
            vec![Run {
                at: 5 * BLOCK,
                len: BLOCK
            }]
        );
        assert_eq!(
            join(&marks(16, &[5, 6, 7]), len, 0),
            vec![Run {
                at: 5 * BLOCK,
                len: 3 * BLOCK
            }]
        );
        assert_eq!(
            join(&marks(16, &[0, 1, 3, 15]), len, 0),
            vec![
                Run {
                    at: 0,
                    len: 2 * BLOCK
                },
                Run {
                    at: 3 * BLOCK,
                    len: BLOCK
                },
                Run {
                    at: 15 * BLOCK,
                    len: BLOCK
                }
            ]
        );
        let all: Vec<usize> = (0..16).collect();
        assert_eq!(join(&marks(16, &all), len, 0), vec![Run { at: 0, len }]);
    }

    #[test]
    fn runs_a_small_gap_parts_join_and_the_gap_goes_up_with_them() {
        let len = 32 * BLOCK;
        // Two unchanged blocks between: one run with gap 2, two with gap 1.
        let m = marks(32, &[4, 7]);
        assert_eq!(
            join(&m, len, 2),
            vec![Run {
                at: 4 * BLOCK,
                len: 4 * BLOCK
            }]
        );
        assert_eq!(
            join(&m, len, 1),
            vec![
                Run {
                    at: 4 * BLOCK,
                    len: BLOCK
                },
                Run {
                    at: 7 * BLOCK,
                    len: BLOCK
                }
            ]
        );
        // Three between: two runs with gap 2.
        assert_eq!(join(&marks(32, &[4, 8]), len, 2).len(), 2);
        // A chain of small gaps is one run, and it ends on its last changed block.
        assert_eq!(
            join(&marks(32, &[1, 3, 6, 9]), len, 2),
            vec![Run {
                at: BLOCK,
                len: 9 * BLOCK
            }]
        );
    }

    #[test]
    fn the_last_run_ends_where_the_object_ends() {
        // 10 blocks and 100 bytes: the last block is short.
        let len = 10 * BLOCK + 100;
        assert_eq!(
            join(&marks(11, &[10]), len, 0),
            vec![Run {
                at: 10 * BLOCK,
                len: 100
            }]
        );
        assert_eq!(
            join(&marks(11, &[9, 10]), len, 0),
            vec![Run {
                at: 9 * BLOCK,
                len: BLOCK + 100
            }]
        );
        let all: Vec<usize> = (0..11).collect();
        assert_eq!(join(&marks(11, &all), len, 2), vec![Run { at: 0, len }]);
    }

    #[test]
    fn runs_never_overlap_cover_every_changed_block_and_stay_inside() {
        for seed in 0..200u64 {
            let blocks = 1 + (seed as usize * 37) % 300;
            let len = blocks * BLOCK - (seed as usize * 911) % BLOCK;
            let noise = bytes(blocks, seed + 1);
            let changed: Vec<bool> = noise
                .iter()
                .map(|b| (*b as u64).is_multiple_of(2 + seed % 9))
                .collect();
            for gap in [0, 1, 2, 8] {
                let runs = join(&changed, len, gap);
                let mut end = 0;
                let mut covered = vec![false; blocks];
                for (n, r) in runs.iter().enumerate() {
                    assert!(r.len > 0 && r.at % BLOCK == 0);
                    assert!(n == 0 || r.at > end, "runs touch or overlap");
                    end = r.at + r.len;
                    assert!(end <= len);
                    // A run begins and ends on a changed block.
                    assert!(changed[r.at / BLOCK] && changed[(end - 1) / BLOCK]);
                    for c in covered
                        .iter_mut()
                        .take((end - 1) / BLOCK + 1)
                        .skip(r.at / BLOCK)
                    {
                        *c = true;
                    }
                }
                assert!(changed.iter().zip(&covered).all(|(c, v)| !*c || *v));
                if gap == 0 {
                    assert_eq!(changed, covered);
                }
            }
        }
    }

    #[test]
    fn many_runs_join_over_a_wider_gap_until_few_are_left() {
        // Every tenth block of 1000 changed: 100 runs at the first gap.
        let blocks = 1000;
        let len = blocks * BLOCK;
        let every: Vec<usize> = (0..blocks).step_by(10).collect();
        let m = marks(blocks, &every);
        assert_eq!(join(&m, len, GAP).len(), 100);
        let few = runs(&m, len);
        assert!(few.len() <= RUNS_MOST);
        assert_eq!(
            few,
            vec![Run {
                at: 0,
                len: 991 * BLOCK
            }]
        );
        // Few runs stay as they are.
        let m = marks(blocks, &[0, 500, 999]);
        assert_eq!(runs(&m, len).len(), 3);
    }

    #[test]
    fn the_first_compared_upload_sends_the_whole_object_and_the_next_what_changed() {
        let key = test_key();
        let mut kept = Kept::default();
        let len = 40 * BLOCK + 123;
        let mut title = bytes(len, 3);
        let mut card = vec![0u8; len];
        let (beside, plan) = upload(&mut kept, &key, &title);
        assert_eq!(beside, title);
        assert_eq!(plan, Plan::Whole(Why::Build));
        apply(&mut card, &beside, &plan);
        // Nothing written: nothing goes up.
        let (beside, plan) = upload(&mut kept, &key, &title);
        assert_eq!(plan, Plan::Runs(vec![]));
        apply(&mut card, &beside, &plan);
        assert_eq!(card, title);
        // One byte in block 7 and the last byte of the object.
        title[7 * BLOCK + 5] ^= 0xFF;
        title[len - 1] ^= 1;
        let (beside, plan) = upload(&mut kept, &key, &title);
        assert_eq!(
            plan,
            Plan::Runs(vec![
                Run {
                    at: 7 * BLOCK,
                    len: BLOCK
                },
                Run {
                    at: 40 * BLOCK,
                    len: 123
                }
            ])
        );
        apply(&mut card, &beside, &plan);
        assert_eq!(card, title);
        // Written back to what it was: the block goes up again.
        title[7 * BLOCK + 5] ^= 0xFF;
        let (beside, plan) = upload(&mut kept, &key, &title);
        assert_eq!(
            plan,
            Plan::Runs(vec![Run {
                at: 7 * BLOCK,
                len: BLOCK
            }])
        );
        apply(&mut card, &beside, &plan);
        assert_eq!(card, title);
    }

    #[test]
    fn the_card_holds_the_title_bytes_after_every_upload_of_a_long_run_of_writes() {
        let key = test_key();
        for seed in 0..6u64 {
            let mut kept = Kept::default();
            let len = (40 + seed as usize * 5) * BLOCK + (seed as usize * 333) % BLOCK;
            let mut title = bytes(len, seed + 100);
            let mut card = vec![0u8; len];
            let mut noise = bytes(4000, seed + 200).into_iter().map(usize::from).cycle();
            let (mut asked, mut went) = (0usize, 0usize);
            for step in 0..120 {
                // Some writes, of some lengths; now and then most of the object.
                let writes = noise.next().unwrap() % 4;
                for _ in 0..writes {
                    let at = (noise.next().unwrap() * 4099 + noise.next().unwrap()) % len;
                    let n = (1 + noise.next().unwrap() * 13).min(len - at);
                    for b in &mut title[at..at + n] {
                        *b = b.wrapping_add((step as u8) | 1);
                    }
                }
                if step % 29 == 28 {
                    title = bytes(len, seed * 1000 + step);
                }
                let allowed = step % 53 != 52;
                if kept.begin(allowed).is_some() {
                    // Whole, with no sum.
                    card.copy_from_slice(&title);
                    continue;
                }
                let (beside, plan) = upload(&mut kept, &key, &title);
                assert_eq!(beside, title);
                asked += len;
                went += apply(&mut card, &beside, &plan);
                assert_eq!(card, title, "seed {seed} step {step}");
            }
            assert!(went < asked / 2, "seed {seed}: {went} of {asked} went up");
        }
    }

    #[test]
    fn a_title_write_between_the_read_and_the_send_is_not_lost() {
        // What goes up is what was read beside and summed, never a second
        // read: a write after the read is in neither, and the next upload
        // finds its block changed.
        let key = test_key();
        let mut kept = Kept::default();
        let len = 20 * BLOCK;
        let mut title = bytes(len, 9);
        let mut card = vec![0u8; len];
        let (beside, plan) = upload(&mut kept, &key, &title);
        apply(&mut card, &beside, &plan);
        title[3 * BLOCK] ^= 1;
        let (beside, plan) = upload(&mut kept, &key, &title);
        // The title writes block 12 after the read, before the send.
        title[12 * BLOCK + 9] ^= 1;
        apply(&mut card, &beside, &plan);
        assert_eq!(card, beside);
        assert_ne!(card, title);
        let (beside, plan) = upload(&mut kept, &key, &title);
        assert_eq!(
            plan,
            Plan::Runs(vec![Run {
                at: 12 * BLOCK,
                len: BLOCK
            }])
        );
        apply(&mut card, &beside, &plan);
        assert_eq!(card, title);
    }

    #[test]
    fn sums_are_dropped_when_the_gpu_may_write_and_when_an_upload_is_lost() {
        let key = test_key();
        let len = 20 * BLOCK;
        let title = bytes(len, 11);
        // A new copy (a release, a move, another type or size): no sums.
        let mut kept = Kept::default();
        assert_eq!(kept.begin(true), None);
        assert_eq!(upload(&mut kept, &key, &title).1, Plan::Whole(Why::Build));
        assert_eq!(upload(&mut kept, &key, &title).1, Plan::Runs(vec![]));
        // The GPU may write the copy: whole with no sum, and no sums after.
        assert_eq!(kept.begin(false), Some(Plain::Gpu));
        assert!(kept.sums.is_empty() && kept.model.is_empty());
        // Were it allowed again, the whole object would go up first.
        assert_eq!(kept.begin(true), None);
        assert_eq!(upload(&mut kept, &key, &title).1, Plan::Whole(Why::Build));
        assert_eq!(upload(&mut kept, &key, &title).1, Plan::Runs(vec![]));
        // An upload that was not queued: the sums it made are dropped.
        kept.forget();
        assert_eq!(upload(&mut kept, &key, &title).1, Plan::Whole(Why::Build));
        // Another length (it cannot be, a copy has one): the whole object.
        assert_eq!(
            upload(&mut kept, &key, &title[..len - BLOCK]).1,
            Plan::Whole(Why::Build)
        );
    }

    #[test]
    fn the_flag_of_a_gpu_write_stays_for_the_life_of_the_copy() {
        let blocks = Blocks::new();
        assert!(!blocks.gpu());
        blocks.gpu_may_write();
        assert!(blocks.gpu());
        blocks.gpu_may_write();
        assert!(blocks.gpu());
        // The first upload is waited for once.
        let mut kept = blocks.kept();
        assert!(kept.gate());
        assert!(!kept.gate());
        kept.forget();
        assert!(!kept.gate());
    }

    #[test]
    fn memory_not_readable_goes_up_whole_as_zeros() {
        let key = test_key();
        let mut kept = Kept::default();
        let len = 40 * BLOCK;
        let title = bytes(len, 13);
        upload(&mut kept, &key, &title);
        // The second chunk is not readable.
        let mut beside = vec![0xEEu8; len];
        let read = kept.read_keyed(&key, &mut beside, None, |at, into| {
            into.copy_from_slice(&title[at..at + into.len()]);
            at == 0
        });
        assert!(beside.iter().all(|b| *b == 0));
        assert_eq!(read.plan, Plan::Whole(Why::Most));
        // The sums are of the zeros that went up.
        let mut beside = vec![0u8; len];
        let read = kept.read_keyed(&key, &mut beside, None, |_, into| {
            into.fill(0);
            true
        });
        assert_eq!(read.plan, Plan::Runs(vec![]));
    }

    #[test]
    fn with_the_write_watch_only_the_written_blocks_are_read() {
        let key = test_key();
        let mut kept = Kept::default();
        let len = 40 * BLOCK + 123;
        let start = 0x50_0000usize;
        let mut title = bytes(len, 61);
        let mut card = vec![0u8; len];
        // The first compared upload has no asking kept: every block.
        let (beside, read, blocks) = watched(&mut kept, &key, &title, start, &fresh(3, &[]), false);
        assert_eq!(blocks, (0..41).collect::<Vec<_>>());
        assert_eq!(read.plan, Plan::Whole(Why::Build));
        apply(&mut card, &beside, &read.plan);
        // The title writes block 7: that block alone is read.
        title[7 * BLOCK + 5] ^= 0xFF;
        let f = fresh(5, &[start + 7 * BLOCK]);
        let (beside, read, blocks) = watched(&mut kept, &key, &title, start, &f, false);
        assert_eq!(blocks, vec![7]);
        assert_eq!(
            read.plan,
            Plan::Runs(vec![Run {
                at: 7 * BLOCK,
                len: BLOCK
            }])
        );
        apply(&mut card, &beside, &read.plan);
        assert_eq!(card, title);
        // The short last block.
        title[len - 1] ^= 1;
        let f = fresh(7, &[start + 40 * BLOCK]);
        let (beside, read, blocks) = watched(&mut kept, &key, &title, start, &f, false);
        assert_eq!(blocks, vec![40]);
        assert_eq!(
            read.plan,
            Plan::Runs(vec![Run {
                at: 40 * BLOCK,
                len: 123
            }])
        );
        apply(&mut card, &beside, &read.plan);
        assert_eq!(card, title);
        // Nothing written: nothing read, nothing sent.
        let (_, read, blocks) = watched(&mut kept, &key, &title, start, &fresh(9, &[]), false);
        assert!(blocks.is_empty());
        assert_eq!(read.plan, Plan::Runs(vec![]));
        // A block written with the bytes it had: read, and not sent.
        let f = fresh(11, &[start + 20 * BLOCK]);
        let (_, read, blocks) = watched(&mut kept, &key, &title, start, &f, false);
        assert_eq!(blocks, vec![20]);
        assert_eq!(read.plan, Plan::Runs(vec![]));
        // Another asking reset the first 64 KiB page since ours (11): the
        // kernel names nothing now, and its 16 blocks are read.
        let mut f = fresh(15, &[]);
        f.earlier = vec![(start / crate::watch::PAGE, 13)];
        title[3 * BLOCK] ^= 1;
        let (beside, read, blocks) = watched(&mut kept, &key, &title, start, &f, false);
        assert_eq!(blocks, (0..16).collect::<Vec<_>>());
        assert_eq!(
            read.plan,
            Plan::Runs(vec![Run {
                at: 3 * BLOCK,
                len: BLOCK
            }])
        );
        apply(&mut card, &beside, &read.plan);
        assert_eq!(card, title);
        // Its number at our own asking, or below, is no write since.
        let mut f = fresh(17, &[]);
        f.earlier = vec![(start / crate::watch::PAGE, 15)];
        let (_, _, blocks) = watched(&mut kept, &key, &title, start, &f, false);
        assert!(blocks.is_empty());
    }

    #[test]
    fn with_the_write_watch_the_blocks_between_two_runs_are_read_to_go_up() {
        let key = test_key();
        let mut kept = Kept::default();
        let len = 40 * BLOCK;
        let start = 0x70_0000usize;
        let mut title = bytes(len, 62);
        let mut card = vec![0u8; len];
        let (beside, read, _) = watched(&mut kept, &key, &title, start, &fresh(3, &[]), false);
        apply(&mut card, &beside, &read.plan);
        // Blocks 4 and 7 change: one run of four blocks, and the two
        // between, which the title did not write, are read after the plan.
        title[4 * BLOCK] ^= 1;
        title[7 * BLOCK + 9] ^= 1;
        let f = fresh(5, &[start + 4 * BLOCK, start + 7 * BLOCK]);
        let (beside, read, blocks) = watched(&mut kept, &key, &title, start, &f, false);
        assert_eq!(blocks, vec![4, 7, 5, 6]);
        assert_eq!(
            read.plan,
            Plan::Runs(vec![Run {
                at: 4 * BLOCK,
                len: 4 * BLOCK
            }])
        );
        assert_eq!(beside[4 * BLOCK..8 * BLOCK], title[4 * BLOCK..8 * BLOCK]);
        apply(&mut card, &beside, &read.plan);
        assert_eq!(card, title);
    }

    #[test]
    fn with_the_write_watch_a_whole_upload_reads_every_block() {
        let key = test_key();
        let mut kept = Kept::default();
        let len = 20 * BLOCK;
        let start = 0x90_0000usize;
        let title = bytes(len, 63);
        watched(&mut kept, &key, &title, start, &fresh(1, &[]), false);
        for n in 1..=REFRESH {
            let f = fresh(1 + 2 * u64::from(n), &[]);
            let (beside, read, blocks) = watched(&mut kept, &key, &title, start, &f, false);
            if n < REFRESH {
                assert!(blocks.is_empty());
                assert_eq!(read.plan, Plan::Runs(vec![]));
            } else {
                // The refresh sends the whole object: all of it is read.
                assert_eq!(blocks, (0..20).collect::<Vec<_>>());
                assert_eq!(read.plan, Plan::Whole(Why::Refresh));
                assert_eq!(beside, title);
            }
        }
        // More than half written and changed: whole, and the rest is read.
        let mut now = title.clone();
        let mut found = Vec::new();
        for b in 0..11 {
            now[b * BLOCK] ^= 1;
            found.push(start + b * BLOCK);
        }
        let f = fresh(1001, &found);
        let (beside, read, blocks) = watched(&mut kept, &key, &now, start, &f, false);
        assert_eq!(blocks, (0..20).collect::<Vec<_>>());
        assert_eq!(read.plan, Plan::Whole(Why::Most));
        assert_eq!(beside, now);
    }

    #[test]
    fn no_block_is_left_out_before_an_asking_is_kept_with_the_sums() {
        let key = test_key();
        let mut kept = Kept::default();
        let len = 20 * BLOCK;
        let start = 0xB0_0000usize;
        let title = bytes(len, 64);
        // Sums made by a read with no asking: the next read, with one, has
        // nothing to hold the write watch's answer against.
        upload(&mut kept, &key, &title);
        let (_, read, blocks) = watched(&mut kept, &key, &title, start, &fresh(5, &[]), false);
        assert_eq!(blocks.len(), 20);
        assert_eq!(read.plan, Plan::Runs(vec![]));
        // Now an asking is kept.
        let (_, _, blocks) = watched(&mut kept, &key, &title, start, &fresh(7, &[]), false);
        assert!(blocks.is_empty());
        // A read with no asking between (the kernel refused one): the
        // asking kept is dropped.
        upload(&mut kept, &key, &title);
        let (_, _, blocks) = watched(&mut kept, &key, &title, start, &fresh(9, &[]), false);
        assert_eq!(blocks.len(), 20);
        let (_, _, blocks) = watched(&mut kept, &key, &title, start, &fresh(11, &[]), false);
        assert!(blocks.is_empty());
        // The sums dropped (the GPU may write, an upload lost): all again.
        kept.forget();
        let (_, read, blocks) = watched(&mut kept, &key, &title, start, &fresh(13, &[]), false);
        assert_eq!(blocks.len(), 20);
        assert_eq!(read.plan, Plan::Whole(Why::Build));
    }

    #[test]
    fn the_check_of_the_write_watch_finds_a_block_that_changed_with_no_write_reported() {
        let key = test_key();
        let len = 20 * BLOCK;
        let start = 0xD0_0000usize;
        let title = bytes(len, 65);
        let mut now = title.clone();
        now[9 * BLOCK + 1] ^= 1;
        // Without the check the block is not read: the fault the check is
        // there to find.
        let mut kept = Kept::default();
        watched(&mut kept, &key, &title, start, &fresh(3, &[]), false);
        let (_, read, blocks) = watched(&mut kept, &key, &now, start, &fresh(5, &[]), false);
        assert!(blocks.is_empty() && read.differ.is_empty());
        assert_eq!(read.plan, Plan::Runs(vec![]));
        // With it every block is read, the one that differs is named, and
        // the whole object goes up.
        let mut kept = Kept::default();
        watched(&mut kept, &key, &title, start, &fresh(3, &[]), true);
        let (beside, read, blocks) = watched(&mut kept, &key, &now, start, &fresh(5, &[]), true);
        assert_eq!(blocks.len(), 20);
        assert_eq!(read.differ, vec![9]);
        assert_eq!(read.plan, Plan::Whole(Why::Fault));
        assert_eq!(beside, now);
        // The sums are of the object that went up.
        let (beside, read, blocks) = watched(&mut kept, &key, &now, start, &fresh(7, &[]), true);
        assert_eq!(blocks.len(), 20);
        assert!(read.differ.is_empty());
        assert_eq!(read.plan, Plan::Runs(vec![]));
        assert_eq!(beside, now);
        // A written block is not a block left out: it is compared as ever.
        let mut then = now.clone();
        then[2 * BLOCK] ^= 1;
        let f = fresh(9, &[start + 2 * BLOCK]);
        let (_, read, _) = watched(&mut kept, &key, &then, start, &f, true);
        assert!(read.differ.is_empty());
        assert_eq!(
            read.plan,
            Plan::Runs(vec![Run {
                at: 2 * BLOCK,
                len: BLOCK
            }])
        );
    }

    #[test]
    fn memory_not_readable_after_the_plan_goes_up_whole_as_zeros_and_all_is_read_next() {
        let key = test_key();
        let mut kept = Kept::default();
        let len = 40 * BLOCK;
        let start = 0xF0_0000usize;
        let mut title = bytes(len, 66);
        watched(&mut kept, &key, &title, start, &fresh(3, &[]), false);
        title[4 * BLOCK] ^= 1;
        title[7 * BLOCK] ^= 1;
        // The blocks between the two changed ones are not readable.
        let f = fresh(5, &[start + 4 * BLOCK, start + 7 * BLOCK]);
        let mut beside = vec![0xEEu8; len];
        let watch = Watch {
            start,
            fresh: &f,
            verify: false,
        };
        let read = kept.read_keyed(&key, &mut beside, Some(watch), |at, into| {
            into.copy_from_slice(&title[at..at + into.len()]);
            at != 5 * BLOCK
        });
        assert!(beside.iter().all(|b| *b == 0));
        assert_eq!(read.plan, Plan::Whole(Why::Most));
        assert!(read.differ.is_empty());
        // The sums are of zeros, not of the object: the next upload reads
        // every block, whatever the write watch says.
        assert_eq!(kept.seen, 0);
        let (beside, read, blocks) = watched(&mut kept, &key, &title, start, &fresh(7, &[]), false);
        assert_eq!(blocks.len(), 40);
        assert_eq!(read.plan, Plan::Whole(Why::Most));
        assert_eq!(beside, title);
    }

    #[test]
    fn with_the_write_watch_the_card_holds_the_title_bytes_after_every_upload() {
        let key = test_key();
        for seed in 0..8u64 {
            let mut kept = Kept::default();
            let len = (40 + seed as usize * 5) * BLOCK + (seed as usize * 333) % BLOCK;
            // Half the objects do not start on a page.
            let start = 0x110_0000 + (seed as usize % 2) * 0x30;
            let mut kernel = Kernel::new(start, len);
            let mut title = bytes(len, seed + 300);
            let mut card = vec![0u8; len];
            let mut noise = bytes(6000, seed + 400).into_iter().map(usize::from).cycle();
            let verify = seed % 4 == 3;
            let (mut asked, mut read_blocks) = (0usize, 0usize);
            for step in 0..200 {
                let writes = noise.next().unwrap() % 4;
                for _ in 0..writes {
                    let at = (noise.next().unwrap() * 4099 + noise.next().unwrap()) % len;
                    let n = (1 + noise.next().unwrap() * 13).min(len - at);
                    // One write in four writes the bytes that are there.
                    if noise.next().unwrap() % 4 != 0 {
                        for b in &mut title[at..at + n] {
                            *b = b.wrapping_add((step as u8) | 1);
                        }
                    }
                    kernel.wrote(start + at, n);
                }
                if step % 37 == 36 {
                    title = bytes(len, seed * 1000 + step);
                    kernel.wrote(start, len);
                }
                // Another reader asks about some pages, now and then.
                if noise.next().unwrap() % 3 == 0 {
                    let from = noise.next().unwrap() % 40;
                    kernel.other(from, from + 1 + noise.next().unwrap() % 24);
                }
                // The asking comes before the read.
                let f = kernel.fresh();
                if kept.begin(true).is_some() {
                    // Whole, with no sum.
                    card.copy_from_slice(&title);
                    continue;
                }
                let (beside, read, blocks) = watched(&mut kept, &key, &title, start, &f, verify);
                assert!(read.differ.is_empty(), "seed {seed} step {step}");
                asked += len.div_ceil(BLOCK);
                read_blocks += blocks.len();
                apply(&mut card, &beside, &read.plan);
                assert_eq!(card, title, "seed {seed} step {step}");
            }
            assert!(
                verify || read_blocks < asked / 2,
                "seed {seed}: {read_blocks} of {asked} blocks read"
            );
        }
    }

    #[test]
    fn an_object_that_changes_always_stops_paying_for_the_compare() {
        let key = test_key();
        let mut kept = Kept::default();
        let len = 20 * BLOCK;
        // Counts the uploads that took sums, and the rests between them.
        let mut hashed = 0;
        let mut rests = Vec::new();
        let mut rest = 0u32;
        for step in 0..1200u64 {
            let title = bytes(len, step + 1000);
            match kept.begin(true) {
                Some(why) => {
                    assert_eq!(why, Plain::Rest);
                    assert!(kept.sums.is_empty());
                    rest += 1;
                }
                None => {
                    if rest > 0 {
                        rests.push(rest);
                        rest = 0;
                    }
                    hashed += 1;
                    let (_, plan) = upload(&mut kept, &key, &title);
                    assert!(
                        matches!(plan, Plan::Whole(Why::Build | Why::Most)),
                        "{plan:?}"
                    );
                }
            }
        }
        // A build and two misses, then trials of a build and a miss, with
        // rests that double up to the most.
        assert_eq!(
            &rests[..6],
            &[REST_FIRST, 32, 64, 128, REST_MOST, REST_MOST]
        );
        assert!(rest > 0, "the run ends in a rest");
        assert_eq!(hashed, 3 + 2 * rests.len());
        assert!(hashed <= 20, "{hashed} uploads took sums");
    }

    #[test]
    fn a_trial_that_saves_ends_the_rest_and_starts_the_rests_anew() {
        let key = test_key();
        let mut kept = Kept::default();
        let len = 20 * BLOCK;
        let mut step = 0u64;
        // Changes always, until its second rest is over.
        while !(kept.pause == 64 && kept.rest == 0) {
            step += 1;
            if kept.begin(true).is_none() {
                upload(&mut kept, &key, &bytes(len, step));
            }
        }
        assert!(kept.sums.is_empty());
        // From now on it stays as it is: the trial's build, then compares
        // that save.
        let title = bytes(len, 5);
        assert_eq!(kept.begin(true), None);
        assert_eq!(upload(&mut kept, &key, &title).1, Plan::Whole(Why::Build));
        for _ in 0..10 {
            assert_eq!(kept.begin(true), None);
            assert_eq!(upload(&mut kept, &key, &title).1, Plan::Runs(vec![]));
        }
        assert_eq!((kept.misses, kept.pause, kept.rest), (0, 0, 0));
        // One miss does not send it to rest; two in a row do, for the first rest again.
        assert_eq!(
            upload(&mut kept, &key, &bytes(len, 6)).1,
            Plan::Whole(Why::Most)
        );
        assert_eq!(kept.begin(true), None);
        assert_eq!(
            upload(&mut kept, &key, &bytes(len, 6)).1,
            Plan::Runs(vec![])
        );
        assert_eq!(
            upload(&mut kept, &key, &bytes(len, 7)).1,
            Plan::Whole(Why::Most)
        );
        assert_eq!(
            upload(&mut kept, &key, &bytes(len, 8)).1,
            Plan::Whole(Why::Most)
        );
        assert_eq!(kept.rest, REST_FIRST);
        assert!(kept.sums.is_empty());
    }

    #[test]
    fn half_the_object_changed_still_goes_up_in_part_and_more_goes_up_whole() {
        let key = test_key();
        let len = 20 * BLOCK;
        let title = bytes(len, 21);
        for (changed, whole) in [(10usize, false), (11, true)] {
            let mut kept = Kept::default();
            upload(&mut kept, &key, &title);
            let mut now = title.clone();
            for b in 0..changed {
                now[b * BLOCK] ^= 1;
            }
            let (_, plan) = upload(&mut kept, &key, &now);
            if whole {
                assert_eq!(plan, Plan::Whole(Why::Most));
            } else {
                assert_eq!(
                    plan,
                    Plan::Runs(vec![Run {
                        at: 0,
                        len: 10 * BLOCK
                    }])
                );
            }
        }
    }

    #[test]
    fn the_whole_object_goes_up_at_every_refresh() {
        let key = test_key();
        let mut kept = Kept::default();
        let len = 20 * BLOCK;
        let title = bytes(len, 31);
        assert_eq!(upload(&mut kept, &key, &title).1, Plan::Whole(Why::Build));
        let mut whole = Vec::new();
        for n in 1..=(3 * REFRESH) {
            match upload(&mut kept, &key, &title).1 {
                Plan::Whole(why) => {
                    assert_eq!(why, Why::Refresh);
                    whole.push(n);
                }
                Plan::Runs(runs) => assert!(runs.is_empty()),
            }
        }
        assert_eq!(whole, vec![REFRESH, 2 * REFRESH, 3 * REFRESH]);
    }

    #[test]
    fn the_check_follows_the_copy_and_finds_runs_that_are_short() {
        let key = test_key();
        let mut kept = Kept::default();
        let len = 20 * BLOCK;
        let mut title = bytes(len, 41);
        let (beside, plan) = upload(&mut kept, &key, &title);
        assert!(kept.model(0x1000, &beside, &plan));
        title[5 * BLOCK] ^= 1;
        let (beside, plan) = upload(&mut kept, &key, &title);
        assert_eq!(
            plan,
            Plan::Runs(vec![Run {
                at: 5 * BLOCK,
                len: BLOCK
            }])
        );
        assert!(kept.model(0x1000, &beside, &plan));
        assert_eq!(kept.model, title);
        // A plan that leaves a changed block out is found, and the model
        // then holds the whole object, which the caller sends.
        title[9 * BLOCK] ^= 1;
        title[2 * BLOCK] ^= 1;
        let short = Plan::Runs(vec![Run {
            at: 9 * BLOCK,
            len: BLOCK,
        }]);
        assert!(!kept.model(0x1000, &title, &short));
        assert_eq!(kept.model, title);
        // Runs with no model to lay them on are a fault too.
        kept.forget();
        assert!(!kept.model(0x1000, &title, &Plan::Runs(vec![])));
        assert_eq!(kept.model, title);
    }

    #[test]
    fn the_card_check_counts_where_the_copy_differs() {
        let want = bytes(3 * BLOCK + 10, 51);
        assert_eq!(differs(&want, &want), (want.len(), 0));
        let mut have = want.clone();
        have[BLOCK + 3] ^= 1;
        have[3 * BLOCK + 9] ^= 1;
        assert_eq!(differs(&want, &have), (BLOCK + 3, 2));
    }

    #[test]
    fn the_line_of_the_minute_says_bytes_asked_compared_and_uploaded_and_the_time() {
        let mut s = [0u64; N];
        s[UPLOADS] = 600;
        s[ASKED] = 600 << 20;
        s[HASHED] = 300 << 20;
        s[SENT] = 60 << 20;
        s[READ_NS] = 120_000_000;
        s[SUM_NS] = 60_000_000;
        let line = line(&s, 60_000);
        assert!(
            line.contains(
                "10 uploads, 10.0 MiB asked, 5.0 MiB compared, 1.0 MiB uploaded (90.0 % less"
            ),
            "{line}"
        );
        assert!(
            line.contains("2.00 ms in the read of the compared, 1.00 ms in the compare"),
            "{line}"
        );
        s[PLAIN + Plain::Size as usize] = 120;
        s[SMALL_BYTES] = 30 << 20;
        s[LARGE] = 60;
        s[LARGE_BYTES] = 600 << 20;
        let line = super::line(&s, 60_000);
        assert!(
            line.contains("2 by size (0.5 MiB under 64 KiB, 1.0 uploads and 10.0 MiB over 4 MiB)"),
            "{line}"
        );
    }

    #[test]
    fn the_part_of_the_write_watch_tells_the_minute_from_the_run() {
        let mut s = [0u64; N];
        s[WATCH_ASKS] = 600;
        s[WATCH_NS] = 30_000_000;
        s[SKIPPED] = 120 << 20;
        s[WATCH_RACED] = 7;
        let words = watch_words(&s, [21, 1], 60_000);
        assert!(
            words.contains("10 askings (0 refused), 0.50 ms in them, 2.0 MiB of the"),
            "{words}"
        );
        assert!(
            words.contains("7 in a write that raced with the read and 0 with no write reported"),
            "{words}"
        );
        assert!(words.ends_with("in these 60 s, 21 and 1 since the start"));
    }
}
