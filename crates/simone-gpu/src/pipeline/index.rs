//! An index from a title pipeline to the name of its blob on disk, so that the hold
//! (`super::make`) passes over an entry whose blob is there without its shaders.
//!
//! A blob's name (`super::blobs::name`) is a hash of the host root signature, the translated code
//! and the graphics state, so asking "is the blob there?" took reading and decoding every
//! translation of the listed set: 98,000 of 102,865 entries of a hold of 20 s were read for
//! that question alone. The index answers it from the entry's key (`super::make::key_of`).
//!
//! It is an accelerator and nothing is made by it:
//!
//! - A pipeline is always made under the name worked out from its code. A line of the index only
//!   says that a pipeline nothing asked for need not be made now. So a wrong line cannot give a
//!   wrong blob; the most it can do is leave a pipeline for its first draw.
//! - A line counts only if the blob it names is on disk at this start ([`blobs_in`]).
//! - The file is of one key ([`key`]): everything that decides a name and is not in the entry's
//!   own key. Another build, driver or switch has a file of its own.
//! - Every entry passed over is worked out the long way after the hold (`super::make`, the
//!   `later` lane), and the drawn ones and one in [`SAMPLE`] in it. The first name that differs
//!   from its line ends the trust in the index ([`distrust`]): what it passed over is queued as
//!   without it.
//! - A file that is missing, short, of another key or whose hash does not match is not read, and
//!   the start is as it was before the index.
//!
//! The file, `blob-index-<16 hex digits of the key>.bin` beside the lists: [`TAG`], the key (32
//! bytes), the number of lines (u64), each line (16 bytes of the entry's key, 16 of the blob's
//! name), and the blake3 hash of all of it (32 bytes). 100,000 lines are 3.2 MB. It is written to
//! a temporary name and renamed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const TAG: &[u8; 8] = b"VICPIDX1";
/// What comes before the lines.
const HEAD: usize = 8 + 32 + 8;
const LINE: usize = 32;
const HASH: usize = 32;
/// Files kept, the newest first: builds and switches that take turns keep theirs.
const FILES: usize = 4;
/// One entry in this many is made the long way in the hold itself, others at each start.
const SAMPLE: u16 = 1024;

/// New lines the index is written for in play, beside the lists of the title's creations. (At
/// the end of the hold and of the run it is written for one.)
pub(super) const WORTH_A_WRITE: u64 = 1000;

/// An entry's key or a blob's name: 32 hex digits, as bytes.
type Id = [u8; 16];
type Names = HashMap<Id, Id>;

fn id(hex: &str) -> Option<Id> {
    let hex = hex.as_bytes();
    if hex.len() != 32 {
        return None;
    }
    let digit = |b: u8| char::from(b).to_digit(16);
    let mut id = Id::default();
    for (out, pair) in id.iter_mut().zip(hex.chunks_exact(2)) {
        *out = (digit(pair[0])? << 4 | digit(pair[1])?) as u8;
    }
    Some(id)
}

/// `SIMONE_PIPELINE_INDEX`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Mode {
    /// Not read and not written.
    Off,
    /// Read and written; what it passed over is worked out after the hold.
    On,
    /// Read and written; what it passed over is not worked out, so its translations are not in
    /// memory when a first draw comes (for a measurement).
    Lean,
}

fn parse(value: Option<&str>) -> Mode {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off") => Mode::Off,
        Some("lean") => Mode::Lean,
        _ => Mode::On,
    }
}

pub(super) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| parse(std::env::var("SIMONE_PIPELINE_INDEX").ok().as_deref()))
}

/// Where the translations are kept (`crate::shader_cache`): two kinds of file there decide what a
/// translation is and are in no other part of the key ([`translations_state`]).
static TRANSLATIONS: OnceLock<PathBuf> = OnceLock::new();

/// The translations are kept in `dir`.
pub(super) fn use_translations(dir: PathBuf) {
    let _ = TRANSLATIONS.set(dir);
}

/// What the translations' folder says of how translations are made: the programs learned from
/// device removals (`no-live-quads-learned.txt`) and the marks of kept translations that differed
/// (`stale-translations-<key>.txt`, with which the shader cache keys on other things).
fn translations_state(dir: &Path) -> Vec<u8> {
    let mut marks: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("stale-translations-"))
        .collect();
    marks.sort();
    let mut state = marks.join("\n").into_bytes();
    state.push(0);
    state.extend(std::fs::read(dir.join("no-live-quads-learned.txt")).unwrap_or_default());
    state
}

/// The hash of `parts`, each behind its length.
fn key_of(parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(TAG);
    for part in parts {
        hash.update(&(part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    *hash.finalize().as_bytes()
}

/// All that decides a blob's name beside the entry's own key (its shaders' hashes and its graphics
/// state), once a run:
///
/// - this program's file, whole: the translator, its rules by hash, the shader cache's version,
///   how a root signature is put together, how the state is written out, the sampler places;
/// - the host's translation settings (`crate::shader_cache::host_signature`): the view heap's
///   limits, the wave widths, the 16-bit outputs, and every `SIMONE_` switch a translation reads
///   (`simone_shader::SWITCHES`, `SIMONE_NO_LIVE_QUADS`);
/// - the blobs' folder, which is named by the card and its driver's version
///   (`super::blobs::entries`);
/// - the replacement shaders in use (`crate::shader_replace::digest`);
/// - what the translations' folder says ([`translations_state`]).
///
/// `None` where one of them is not to be had: there is no index then.
fn key() -> Option<&'static [u8; 32]> {
    static KEY: OnceLock<Option<[u8; 32]>> = OnceLock::new();
    KEY.get_or_init(|| {
        let folder = super::blobs::entries()?;
        let folder = folder.file_name()?.to_string_lossy().into_owned();
        let program = std::env::current_exe().and_then(std::fs::read).ok()?;
        let program = blake3::hash(&program);
        // (The settings hold the view heap's limits.)
        crate::descriptor::host::probe_view_limit();
        let settings = crate::shader_cache::host_signature();
        let replaced = crate::shader_replace::digest()?;
        let translations = translations_state(TRANSLATIONS.get()?);
        Some(key_of(&[
            program.as_bytes(),
            settings.as_bytes(),
            folder.as_bytes(),
            &replaced,
            &translations,
        ]))
    })
    .as_ref()
}

/// The file of the index with `key`.
fn file_of(dir: &Path, key: &[u8; 32]) -> PathBuf {
    let hex = blake3::Hash::from_bytes(*key).to_hex();
    dir.join(format!("blob-index-{}.bin", &hex[..16]))
}

fn encode(key: &[u8; 32], names: &Names) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEAD + names.len() * LINE + HASH);
    out.extend_from_slice(TAG);
    out.extend_from_slice(key);
    out.extend_from_slice(&(names.len() as u64).to_le_bytes());
    for (entry, name) in names {
        out.extend_from_slice(entry);
        out.extend_from_slice(name);
    }
    let hash = blake3::hash(&out);
    out.extend_from_slice(hash.as_bytes());
    out
}

/// The lines of a file's `bytes`, or why they are not taken.
fn decode(bytes: &[u8], key: &[u8; 32]) -> Result<Names, &'static str> {
    if bytes.len() < HEAD + HASH || &bytes[..8] != TAG {
        return Err("it is no index of this version, or cut short");
    }
    let (body, hash) = bytes.split_at(bytes.len() - HASH);
    if blake3::hash(body).as_bytes()[..] != *hash {
        return Err("it is damaged");
    }
    if body[8..40] != key[..] {
        return Err("it is for another build, driver or setting");
    }
    let lines = &body[HEAD..];
    let count = u64::from_le_bytes(body[40..HEAD].try_into().unwrap_or_default());
    if lines.len() % LINE != 0 || (lines.len() / LINE) as u64 != count {
        return Err("its number of lines is not the one it says");
    }
    let half = |b: &[u8]| Id::try_from(b).unwrap_or_default();
    Ok(lines
        .chunks_exact(LINE)
        .map(|l| (half(&l[..16]), half(&l[16..])))
        .collect())
}

/// The names of the blobs in `folder`, longer than their header: one listing of its 256 folders
/// (a listing on Windows has the files' lengths) in place of a question for each of 100,000 files.
fn blobs_in(folder: &Path) -> HashSet<Id> {
    let mut found = HashSet::new();
    let mut name = String::with_capacity(32);
    for half in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let first = half.file_name();
        let Some(first) = first.to_str().filter(|f| f.len() == 2) else {
            continue;
        };
        for blob in std::fs::read_dir(half.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            name.clear();
            name.push_str(first);
            name.push_str(blob.file_name().to_str().unwrap_or_default());
            if let Some(id) = id(&name)
                && blob
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.len() > super::blobs::HEADER as u64)
            {
                found.insert(id);
            }
        }
    }
    found
}

/// The index as this start found it.
#[derive(Default)]
pub(super) struct Index {
    names: Names,
    blobs: HashSet<Id>,
    /// Which entries are made the long way at this start.
    turn: u16,
}

impl Index {
    /// Reads the file for `key` in `dir`, and lists the blobs in `folder` if there is one.
    fn read(dir: &Path, folder: &Path, key: &[u8; 32], turn: u16) -> Result<Index, String> {
        let bytes = std::fs::read(file_of(dir, key)).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "there is none for this build, driver and settings yet".to_owned()
            } else {
                format!("it cannot be read: {e}")
            }
        })?;
        let names = decode(&bytes, key)?;
        Ok(Index {
            names,
            blobs: blobs_in(folder),
            turn: turn % SAMPLE,
        })
    }

    /// Whether the entry with `key` can be passed over: it has a line, the blob the line names is
    /// there, and it is not one of those this start makes the long way.
    pub(super) fn passes(&self, key: &str) -> bool {
        let Some(key) = id(key) else { return false };
        u16::from_le_bytes([key[0], key[1]]) % SAMPLE != self.turn
            && self
                .names
                .get(&key)
                .is_some_and(|name| self.blobs.contains(name))
    }
}

/// The milliseconds the index took to read, for the line of the hold.
pub(super) static READ_MS: AtomicU64 = AtomicU64::new(0);

/// The index, read at the first call (which others wait for); `None` without one.
pub(super) fn index() -> Option<&'static Index> {
    static INDEX: OnceLock<Option<Index>> = OnceLock::new();
    INDEX
        .get_or_init(|| {
            if mode() == Mode::Off {
                tracing::info!("pipeline index: off (SIMONE_PIPELINE_INDEX=0)");
                return None;
            }
            let began = Instant::now();
            let dir = super::blobs::dir()?;
            let folder = super::blobs::entries()?;
            let Some(key) = key() else {
                tracing::info!("pipeline index: not used, what names the blobs is not all known");
                return None;
            };
            let turn = std::time::UNIX_EPOCH.elapsed().map_or(0, |t| t.as_secs() as u16);
            let read = Index::read(dir, &folder, key, turn);
            let ms = began.elapsed().as_millis() as u64;
            READ_MS.store(ms, Relaxed);
            match read {
                Ok(index) => {
                    tracing::info!(
                        lines = index.names.len(),
                        blobs = index.blobs.len(),
                        kb = (HEAD + index.names.len() * LINE + HASH) / 1024,
                        ms,
                        "pipeline index: read, pipelines whose blob it finds on disk are passed over without their \
                         shaders (SIMONE_PIPELINE_INDEX)"
                    );
                    Some(index)
                }
                Err(why) => {
                    tracing::info!(ms, "pipeline index: not used, {why}. This run writes it");
                    None
                }
            }
        })
        .as_ref()
}

/// No name differed from its line yet.
static TRUSTED: AtomicBool = AtomicBool::new(true);

pub(super) fn trusted() -> bool {
    TRUSTED.load(Relaxed)
}

/// The index is not gone by from now on; whether it was until now. Under the queue's lock.
pub(super) fn distrust() -> bool {
    TRUSTED.swap(false, Relaxed)
}

/// What this run worked out and the file lacks or has otherwise.
#[derive(Default)]
struct Fresh {
    names: Names,
    /// Of them, not written yet.
    unsaved: u64,
}

impl Fresh {
    /// Takes down that the entry with `key` has the blob `name` (none: it has none), where its
    /// line in the index says `line`. Whether the line is wrong.
    fn note(&mut self, key: Id, name: Option<Id>, line: Option<Id>) -> bool {
        if let Some(name) = name
            && self.names.get(&key).copied().or(line) != Some(name)
        {
            self.names.insert(key, name);
            self.unsaved += 1;
        }
        line.is_some() && line != name
    }
}

static FRESH: Mutex<Option<Fresh>> = Mutex::new(None);

/// The graphics pipeline with `key` was worked out the long way: its blob's `name`, `None` if it
/// has none a later start can read. Whether the index said otherwise.
pub(super) fn note(key: &str, name: Option<&str>) -> bool {
    if mode() == Mode::Off || super::blobs::dir().is_none() {
        return false;
    }
    let Some(key) = id(key) else { return false };
    let line = index().and_then(|i| i.names.get(&key).copied());
    let mut fresh = FRESH.lock().unwrap_or_else(|e| e.into_inner());
    fresh
        .get_or_insert_with(Fresh::default)
        .note(key, name.and_then(id), line)
}

/// Writes the index if at least `least` lines (one, at the least) are new since the last write.
pub(super) fn save(least: u64) {
    static SAVING: Mutex<()> = Mutex::new(());
    let _one = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    let (mut names, new) = {
        let mut fresh = FRESH.lock().unwrap_or_else(|e| e.into_inner());
        let Some(fresh) = fresh.as_mut().filter(|f| f.unsaved >= least.max(1)) else {
            return;
        };
        (fresh.names.clone(), std::mem::take(&mut fresh.unsaved))
    };
    let (Some(dir), Some(key)) = (super::blobs::dir(), key()) else {
        return;
    };
    // The lines as they were read, where this run has no other, and only while none was wrong.
    if trusted()
        && let Some(index) = index()
    {
        for (&entry, &name) in &index.names {
            names.entry(entry).or_insert(name);
        }
    }
    let began = Instant::now();
    match write(dir, key, &names) {
        Ok(bytes) => tracing::info!(
            lines = names.len(),
            new,
            kb = bytes / 1024,
            ms = began.elapsed().as_millis() as u64,
            "pipeline index: written for the next start"
        ),
        Err(e) => {
            if let Some(fresh) = FRESH.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                fresh.unsaved += new;
            }
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(error = %e, "pipeline index: not written, the next start is without the new lines")
            });
        }
    }
}

/// Writes the file for `key` in `dir` (a temporary name, then renamed over it) and removes the
/// oldest files past [`FILES`]. Its length.
fn write(dir: &Path, key: &[u8; 32], names: &Names) -> std::io::Result<usize> {
    simone_core::policy::ensure_outside_repo(dir).map_err(std::io::Error::other)?;
    let path = file_of(dir, key);
    let bytes = encode(key, names);
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    if let Err(e) = std::fs::write(&tmp, &bytes).and_then(|()| std::fs::rename(&tmp, &path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let mut files: Vec<_> = std::fs::read_dir(dir)?
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with("blob-index-") && name.ends_with(".bin") && e.path() != path
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort();
    let old = (files.len() + 1).saturating_sub(FILES);
    for (_, path) in &files[..old] {
        let _ = std::fs::remove_file(path);
    }
    Ok(bytes.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of the test's own in the system's temporary folder, removed at its end.
    struct Folder(PathBuf);

    impl Folder {
        fn new(test: &str) -> Folder {
            let dir =
                std::env::temp_dir().join(format!("simone-index-{test}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Folder(dir)
        }

        /// A blob named `name`, `len` bytes long.
        fn blob(&self, name: &str, len: usize) -> PathBuf {
            let dir = self.0.join("blobs-test").join(&name[..2]);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(&name[2..]);
            std::fs::write(&path, vec![0; len]).unwrap();
            path
        }

        fn read(&self, key: &[u8; 32]) -> Result<Index, String> {
            // (A turn none of the tests' entries has.)
            Index::read(&self.0, &self.0.join("blobs-test"), key, 77)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const KEY: [u8; 32] = [7; 32];
    const WHOLE: usize = super::super::blobs::HEADER + 100;

    fn hex(n: u32) -> String {
        blake3::hash(&n.to_le_bytes()).to_hex()[..32].to_owned()
    }

    fn names(pairs: &[(String, String)]) -> Names {
        pairs
            .iter()
            .map(|(k, n)| (id(k).unwrap(), id(n).unwrap()))
            .collect()
    }

    #[test]
    fn ids_are_32_hex_digits() {
        assert_eq!(
            id("000102030405060708090a0b0c0d0eff").unwrap()[14..],
            [0x0e, 0xff]
        );
        assert_eq!(id("00"), None);
        assert_eq!(id("g00102030405060708090a0b0c0d0eff"), None);
        assert_eq!(id("000102030405060708090a0b0c0d0ef\u{e9}"), None);
    }

    #[test]
    fn switch_parses() {
        assert_eq!(parse(None), Mode::On);
        assert_eq!(parse(Some("1")), Mode::On);
        assert_eq!(parse(Some(" OFF ")), Mode::Off);
        assert_eq!(parse(Some("0")), Mode::Off);
        assert_eq!(parse(Some("lean")), Mode::Lean);
    }

    #[test]
    fn an_entry_is_passed_over_only_with_a_line_and_its_blob() {
        let dir = Folder::new("hit");
        let [there, gone, short] = [(hex(1), hex(11)), (hex(2), hex(12)), (hex(3), hex(13))];
        dir.blob(&there.1, WHOLE);
        let deleted = dir.blob(&gone.1, WHOLE);
        dir.blob(&short.1, super::super::blobs::HEADER);
        write(
            &dir.0,
            &KEY,
            &names(&[there.clone(), gone.clone(), short.clone()]),
        )
        .unwrap();
        let index = dir.read(&KEY).unwrap();
        assert!(index.passes(&there.0) && index.passes(&gone.0));
        // A blob of no more than its header, and an entry without a line.
        assert!(!index.passes(&short.0));
        assert!(!index.passes(&hex(4)));
        // A blob's name is no entry.
        assert!(!index.passes(&there.1));
        // The blob deleted after the index was written: the next start does not pass it over.
        std::fs::remove_file(deleted).unwrap();
        let index = dir.read(&KEY).unwrap();
        assert!(index.passes(&there.0) && !index.passes(&gone.0));
        // All of them deleted, the folder too.
        std::fs::remove_dir_all(dir.0.join("blobs-test")).unwrap();
        assert!(!dir.read(&KEY).unwrap().passes(&there.0));
    }

    #[test]
    fn one_entry_in_1024_is_made_the_long_way_in_turns() {
        let key = hex(1);
        let first = id(&key).unwrap();
        let mut index = Index {
            names: names(&[(key.clone(), hex(11))]),
            blobs: [id(&hex(11)).unwrap()].into(),
            turn: 0,
        };
        let passed = (0..SAMPLE).filter(|&turn| {
            index.turn = turn;
            index.passes(&key)
        });
        assert_eq!(passed.count(), usize::from(SAMPLE) - 1);
        index.turn = u16::from_le_bytes([first[0], first[1]]) % SAMPLE;
        assert!(!index.passes(&key));
    }

    #[test]
    fn a_missing_damaged_cut_or_stale_file_is_not_read() {
        let dir = Folder::new("damaged");
        assert!(dir.read(&KEY).err().unwrap().contains("there is none"));
        write(
            &dir.0,
            &KEY,
            &names(&[(hex(1), hex(11)), (hex(2), hex(12))]),
        )
        .unwrap();
        let path = file_of(&dir.0, &KEY);
        let whole = std::fs::read(&path).unwrap();
        assert_eq!(whole.len(), HEAD + 2 * LINE + HASH);
        assert_eq!(dir.read(&KEY).unwrap().names.len(), 2);
        // Any byte changed, any length short, and bytes behind it.
        for at in 0..whole.len() {
            let mut bytes = whole.clone();
            bytes[at] ^= 1;
            assert!(decode(&bytes, &KEY).is_err(), "byte {at}");
            assert!(decode(&whole[..at], &KEY).is_err(), "length {at}");
        }
        assert!(decode(&[&whole[..], &[0; LINE]].concat(), &KEY).is_err());
        std::fs::write(&path, &whole[..whole.len() - 40]).unwrap();
        assert!(dir.read(&KEY).is_err());
        // Whole, and of another key: also under this key's file name.
        let other = [8; 32];
        assert!(
            decode(&whole, &other)
                .err()
                .unwrap()
                .contains("another build")
        );
        std::fs::write(file_of(&dir.0, &other), &whole).unwrap();
        assert!(dir.read(&other).is_err());
    }

    #[test]
    fn the_key_is_of_every_part_and_of_where_one_ends() {
        let key = key_of(&[
            b"program",
            b"settings",
            b"folder",
            b"replaced",
            b"translations",
        ]);
        assert_eq!(
            key,
            key_of(&[
                b"program",
                b"settings",
                b"folder",
                b"replaced",
                b"translations"
            ])
        );
        for other in [
            [
                &b"Program"[..],
                b"settings",
                b"folder",
                b"replaced",
                b"translations",
            ],
            [
                b"program",
                b"Settings",
                b"folder",
                b"replaced",
                b"translations",
            ],
            [
                b"program",
                b"settings",
                b"Folder",
                b"replaced",
                b"translations",
            ],
            [
                b"program",
                b"settings",
                b"folder",
                b"Replaced",
                b"translations",
            ],
            [
                b"program",
                b"settings",
                b"folder",
                b"replaced",
                b"Translations",
            ],
            [
                b"programs",
                b"ettings",
                b"folder",
                b"replaced",
                b"translations",
            ],
        ] {
            assert_ne!(key, key_of(&other));
        }
    }

    #[test]
    fn learned_programs_and_stale_marks_are_of_the_key() {
        let dir = Folder::new("state");
        let none = translations_state(&dir.0);
        std::fs::write(
            dir.0.join("no-live-quads-learned.txt"),
            "35dff73759428365\n",
        )
        .unwrap();
        let learned = translations_state(&dir.0);
        std::fs::write(dir.0.join("stale-translations-0011223344556677.txt"), "").unwrap();
        let stale = translations_state(&dir.0);
        assert!(none != learned && learned != stale && none != stale);
        std::fs::write(dir.0.join("another file"), "x").unwrap();
        assert_eq!(translations_state(&dir.0), stale);
    }

    #[test]
    fn a_line_that_says_another_name_is_wrong_and_replaced() {
        let [key, a, b] = [1, 11, 12].map(|n| id(&hex(n)).unwrap());
        let mut fresh = Fresh::default();
        // As the line says: nothing new. No line: a new one, once.
        assert!(!fresh.note(key, Some(a), Some(a)));
        assert_eq!(fresh.unsaved, 0);
        assert!(!fresh.note(key, Some(a), None) && !fresh.note(key, Some(a), None));
        assert_eq!((fresh.unsaved, fresh.names[&key]), (1, a));
        // Another name than the line's, or none.
        let mut fresh = Fresh::default();
        assert!(fresh.note(key, Some(b), Some(a)));
        assert_eq!((fresh.unsaved, fresh.names[&key]), (1, b));
        assert!(Fresh::default().note(key, None, Some(a)));
        // None and no line: nothing to say, nothing to write.
        let mut fresh = Fresh::default();
        assert!(!fresh.note(key, None, None));
        assert_eq!(fresh.unsaved, 0);
    }

    #[test]
    fn a_write_replaces_its_file_and_keeps_the_newest_of_the_others() {
        let dir = Folder::new("files");
        std::fs::write(dir.0.join("created-pipelines.bin"), "x").unwrap();
        for n in 0..6u8 {
            write(&dir.0, &[n; 32], &names(&[(hex(1), hex(11))])).unwrap();
            let file = std::fs::File::options()
                .write(true)
                .open(file_of(&dir.0, &[n; 32]))
                .unwrap();
            let at =
                std::time::SystemTime::now() - std::time::Duration::from_secs(100 - u64::from(n));
            file.set_modified(at).unwrap();
        }
        let left: Vec<u8> = (0..6)
            .filter(|&n| file_of(&dir.0, &[n; 32]).exists())
            .collect();
        assert_eq!(left, [2, 3, 4, 5]);
        write(
            &dir.0,
            &[2; 32],
            &names(&[(hex(1), hex(11)), (hex(2), hex(12))]),
        )
        .unwrap();
        assert_eq!(dir.read(&[2; 32]).unwrap().names.len(), 2);
        // Four files of the index and the other file, no temporary one.
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 5);
        assert!(dir.0.join("created-pipelines.bin").exists());
    }

    /// What a start pays for the index: a file of 102,865 lines written, read and decoded, this
    /// program's file hashed, and the blobs of `SIMONE_INDEX_BENCH_DIR` (a folder `blobs-<...>`,
    /// only listed) listed.
    #[test]
    #[ignore = "a measurement, with SIMONE_INDEX_BENCH_DIR a private folder of blobs"]
    fn index_costs() {
        let dir = Folder::new("bench");
        let lines: Names = (0..102_865)
            .map(|n| (id(&hex(n)).unwrap(), id(&hex(n + 1_000_000)).unwrap()))
            .collect();
        let at = Instant::now();
        let bytes = write(&dir.0, &KEY, &lines).unwrap();
        println!(
            "written: {bytes} bytes in {:.1} ms",
            at.elapsed().as_secs_f64() * 1e3
        );
        let at = Instant::now();
        assert_eq!(dir.read(&KEY).unwrap().names.len(), lines.len());
        println!(
            "read and decoded in {:.1} ms",
            at.elapsed().as_secs_f64() * 1e3
        );
        let at = Instant::now();
        let program = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        let _ = blake3::hash(&program);
        println!(
            "program of {} bytes hashed in {:.1} ms",
            program.len(),
            at.elapsed().as_secs_f64() * 1e3
        );
        let Some(blobs) = std::env::var_os("SIMONE_INDEX_BENCH_DIR") else {
            return;
        };
        for round in 0..2 {
            let at = Instant::now();
            let found = blobs_in(Path::new(&blobs)).len();
            println!(
                "round {round}: {found} blobs listed in {:.1} ms",
                at.elapsed().as_secs_f64() * 1e3
            );
        }
    }
}
