//! zlib (RFC 1950) inflate for the storage workers. A request's output size
//! is known (its destination, or the intermediate size before BCPack), so
//! the stream is inflated whole, in one call, by a decoder made for whole
//! buffers (one for each worker thread). The streaming inflate it replaces
//! keeps a window and its state between calls, which a request that is
//! whole in memory does not need. A stream the whole-buffer decoder refuses
//! goes to the streaming inflate, which then decides.
//!
//! `SIMONE_DSTORAGE_INFLATE` (docs/environment-variables.md): unset or
//! `whole`, the whole-buffer decoder; `streaming`, the streaming one alone,
//! as before; `check`, both, compared (a difference is said once, the
//! streaming result used).

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Whole,
    Streaming,
    Check,
}

impl Mode {
    fn parse(value: Option<&str>) -> Result<Mode, ()> {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            None | Some("" | "whole" | "libdeflate" | "auto" | "1" | "on") => Ok(Mode::Whole),
            Some("streaming" | "zlib" | "0" | "off") => Ok(Mode::Streaming),
            Some("check") => Ok(Mode::Check),
            Some(_) => Err(()),
        }
    }
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var("SIMONE_DSTORAGE_INFLATE").ok();
        let mode = Mode::parse(value.as_deref()).unwrap_or_else(|()| {
            tracing::warn!(
                value = value.as_deref().unwrap_or(""),
                "dstorage: SIMONE_DSTORAGE_INFLATE is whole, streaming or check; whole is used"
            );
            Mode::Whole
        });
        tracing::info!(
            ?mode,
            "dstorage: inflate (SIMONE_DSTORAGE_INFLATE: whole, streaming or check)"
        );
        mode
    })
}

/// Inflates the zlib stream `source` into `out`, returning the bytes
/// written; `None` if the stream is invalid, truncated or does not fit.
/// A stream that ends short of `out` passes (bytes past its end may be
/// written).
pub(super) fn inflate(source: &[u8], out: &mut [u8]) -> Option<usize> {
    inflate_with(mode(), source, out)
}

fn inflate_with(mode: Mode, source: &[u8], out: &mut [u8]) -> Option<usize> {
    match mode {
        Mode::Whole => whole(source, out).or_else(|| streaming(source, out)),
        Mode::Streaming => streaming(source, out),
        Mode::Check => {
            let mut other = vec![0; out.len()];
            let quick = whole(source, &mut other);
            let reference = streaming(source, out);
            let same = match (quick, reference) {
                (Some(a), Some(b)) => a == b && other[..a] == out[..b],
                (None, None) => true,
                // The whole-buffer decoder refusing what the streaming one
                // takes costs only time (it falls back); the reverse is a
                // difference.
                (None, Some(_)) => true,
                (Some(_), None) => false,
            };
            static SAID: AtomicBool = AtomicBool::new(false);
            if !same && !SAID.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    source = source.len(),
                    whole = ?quick,
                    streaming = ?reference,
                    "dstorage: SIMONE_DSTORAGE_INFLATE=check: the two inflates differ; the streaming one's output is used"
                );
            }
            reference
        }
    }
}

/// The whole stream in one call, with this thread's decoder.
fn whole(source: &[u8], out: &mut [u8]) -> Option<usize> {
    thread_local! {
        static DECODER: RefCell<libdeflater::Decompressor> = RefCell::new(libdeflater::Decompressor::new());
    }
    DECODER.with_borrow_mut(|decoder| decoder.zlib_decompress(source, out).ok())
}

/// The streaming inflate, with this thread's state.
fn streaming(source: &[u8], out: &mut [u8]) -> Option<usize> {
    thread_local! {
        static INFLATE: RefCell<zlib_rs::Inflate> = RefCell::new(zlib_rs::Inflate::new(true, 15));
    }
    INFLATE.with_borrow_mut(|state| {
        state.reset(true);
        // `Inflate::decompress` cannot distinguish a valid empty stream from
        // an insufficient buffer when `avail_out == 0`, so use a 1-byte scratch
        // destination and verify `written <= out_len` afterward.
        let out_len = out.len();
        let mut scratch = [0u8; 1];
        let dest = if out_len == 0 { &mut scratch[..] } else { out };
        let (mut in_pos, mut out_pos) = (0usize, 0usize);
        let status = loop {
            match state.decompress(
                &source[in_pos..],
                &mut dest[out_pos..],
                zlib_rs::InflateFlush::NoFlush,
            ) {
                Ok(zlib_rs::Status::StreamEnd) => break Ok(zlib_rs::Status::StreamEnd),
                Ok(zlib_rs::Status::Ok) => {
                    let next_in = state.total_in() as usize;
                    let next_out = state.total_out() as usize;
                    if next_in == in_pos && next_out == out_pos {
                        break Ok(zlib_rs::Status::BufError);
                    }
                    in_pos = next_in;
                    out_pos = next_out;
                }
                other => break other,
            }
        };
        let written = state.total_out() as usize;
        match status {
            Ok(zlib_rs::Status::StreamEnd) if written <= out_len => Some(written),
            other => {
                tracing::debug!(?other, "dstorage: zlib stream");
                None
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small deterministic generator (xorshift64*).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// Data of the kinds a package holds: noise, runs, repeated records
    /// with small changes (meshes, tables), text, and mixes of them.
    fn sample(rng: &mut Rng, len: usize) -> Vec<u8> {
        let mut data = Vec::with_capacity(len);
        while data.len() < len {
            let piece = (1 + rng.below(4096)).min(len - data.len());
            match rng.below(5) {
                0 => data.extend((0..piece).map(|_| rng.next() as u8)),
                1 => data.extend(std::iter::repeat_n(rng.next() as u8, piece)),
                2 => {
                    let record: Vec<u8> =
                        (0..1 + rng.below(48)).map(|_| rng.next() as u8).collect();
                    for i in 0..piece {
                        let b = record[i % record.len()];
                        data.push(if rng.below(16) == 0 {
                            b ^ rng.next() as u8
                        } else {
                            b
                        });
                    }
                }
                3 => {
                    const WORDS: [&str; 8] = [
                        "vertex ", "index ", "normal ", "0.000 ", "1.000 ", "\n", "uv ", "bone ",
                    ];
                    while data.len() < len && piece > 0 {
                        data.extend_from_slice(WORDS[rng.below(WORDS.len())].as_bytes());
                        if rng.below(8) == 0 {
                            break;
                        }
                    }
                    data.truncate(len);
                }
                _ => {
                    // A copy of earlier data, near or far.
                    if data.is_empty() {
                        continue;
                    }
                    let from = rng.below(data.len());
                    for i in 0..piece {
                        data.push(data[from + i % (data.len() - from).max(1)]);
                    }
                }
            }
        }
        data.truncate(len);
        data
    }

    fn compress(data: &[u8], level: i32, strategy: zlib_rs::Strategy) -> Vec<u8> {
        let mut out = vec![0; zlib_rs::compress_bound(data.len())];
        let config = zlib_rs::DeflateConfig {
            strategy,
            ..zlib_rs::DeflateConfig::new(level)
        };
        let (done, code) = zlib_rs::compress_slice(&mut out, data, config);
        assert_eq!(code, zlib_rs::ReturnCode::Ok);
        let n = done.len();
        out.truncate(n);
        out
    }

    /// Both inflates into fresh buffers of `size`: their results, and the
    /// output where they succeeded.
    fn both(stream: &[u8], size: usize) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
        let mut a = vec![0; size];
        let mut b = vec![0; size];
        let a = whole(stream, &mut a).map(|n| a[..n].to_vec());
        let b = streaming(stream, &mut b).map(|n| b[..n].to_vec());
        (a, b)
    }

    #[test]
    fn mode_parses() {
        assert_eq!(Mode::parse(None), Ok(Mode::Whole));
        assert_eq!(Mode::parse(Some("whole")), Ok(Mode::Whole));
        assert_eq!(Mode::parse(Some(" Streaming ")), Ok(Mode::Streaming));
        assert_eq!(Mode::parse(Some("0")), Ok(Mode::Streaming));
        assert_eq!(Mode::parse(Some("check")), Ok(Mode::Check));
        assert_eq!(Mode::parse(Some("fast")), Err(()));
    }

    #[test]
    fn same_output_every_level_and_strategy() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let strategies = [
            zlib_rs::Strategy::Default,
            zlib_rs::Strategy::Filtered,
            zlib_rs::Strategy::HuffmanOnly,
            zlib_rs::Strategy::Rle,
            zlib_rs::Strategy::Fixed,
        ];
        let mut cases = 0;
        for level in 0..=9 {
            for round in 0..24 {
                let len = match round % 6 {
                    0 => rng.below(64),
                    1 => rng.below(4096),
                    2 => 65536,
                    3 => rng.below(1 << 20),
                    _ => rng.below(200_000),
                };
                let data = sample(&mut rng, len);
                let strategy = strategies[round % strategies.len()];
                let stream = compress(&data, level, strategy);
                // The exact size, and room to spare (a stream ending short
                // of its destination passes).
                for size in [len, len + 1 + rng.below(1000)] {
                    let (a, b) = both(&stream, size);
                    assert_eq!(
                        a.as_deref(),
                        Some(&data[..]),
                        "level {level} round {round} size {size}"
                    );
                    assert_eq!(a, b, "level {level} round {round} size {size}");
                    let mut out = vec![0; size];
                    for mode in [Mode::Whole, Mode::Streaming, Mode::Check] {
                        out.fill(0xa5);
                        assert_eq!(inflate_with(mode, &stream, &mut out), Some(len));
                        assert_eq!(&out[..len], &data[..]);
                    }
                    cases += 1;
                }
            }
        }
        assert!(cases >= 400);
    }

    #[test]
    fn empty_stream_and_empty_destination() {
        for level in 0..=9 {
            let stream = compress(&[], level, zlib_rs::Strategy::Default);
            for size in [0, 1, 64] {
                let (a, b) = both(&stream, size);
                assert_eq!(a, Some(Vec::new()));
                assert_eq!(b, Some(Vec::new()));
            }
        }
        // Nothing at all is not a stream.
        assert_eq!(both(&[], 16), (None, None));
    }

    #[test]
    fn both_refuse_truncated_corrupt_and_too_small() {
        let mut rng = Rng(7);
        for level in 0..=9 {
            let len = 30_000 + rng.below(30_000);
            let data = sample(&mut rng, len);
            let stream = compress(&data, level, zlib_rs::Strategy::Default);
            // Every cut short of the end, sampled.
            for cut in (0..stream.len())
                .step_by(1 + stream.len() / 64)
                .chain([stream.len() - 1])
            {
                assert_eq!(
                    both(&stream[..cut], data.len()),
                    (None, None),
                    "level {level} cut {cut}"
                );
            }
            // A destination one byte short.
            assert_eq!(
                both(&stream, data.len() - 1),
                (None, None),
                "level {level} short"
            );
            // The checksum (the last four bytes) changed.
            let mut bad = stream.clone();
            *bad.last_mut().unwrap() ^= 1;
            assert_eq!(
                both(&bad, data.len()),
                (None, None),
                "level {level} checksum"
            );
            // The header's check bits wrong.
            let mut bad = stream.clone();
            bad[1] ^= 1;
            assert_eq!(both(&bad, data.len()), (None, None), "level {level} header");
        }
    }

    #[test]
    fn random_bytes_agree() {
        // Garbage, and streams with a byte changed: whatever the whole-buffer
        // decoder takes, the streaming one takes with the same bytes (the
        // reverse falls back, so only costs time).
        let mut rng = Rng(42);
        let data = sample(&mut rng, 50_000);
        let stream = compress(&data, 6, zlib_rs::Strategy::Default);
        for round in 0..2000 {
            let input = if round % 2 == 0 {
                let mut s = stream.clone();
                let at = 2 + rng.below(s.len() - 2);
                s[at] ^= 1 << rng.below(8);
                s
            } else {
                let mut s: Vec<u8> = (0..rng.below(2000)).map(|_| rng.next() as u8).collect();
                if s.len() >= 2 {
                    s[0] = 0x78;
                    s[1] = 0x9c;
                }
                s
            };
            let (a, b) = both(&input, data.len());
            if a.is_some() {
                assert_eq!(a, b, "round {round}");
            }
        }
    }

    /// Inflate throughput both ways on 256 MB of compressed streams of
    /// 64 KB-4 MB. `cargo test --release -p simone-hle inflate_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark; run alone in release mode with --nocapture"]
    fn inflate_bench() {
        use std::time::Instant;
        let mut rng = Rng(0x1234_5678);
        let mut streams = Vec::new();
        let (mut packed, mut unpacked) = (0usize, 0usize);
        while packed < 256 << 20 {
            let len = (64 << 10) + rng.below((4 << 20) - (64 << 10));
            let data = sample(&mut rng, len);
            let stream = compress(&data, 1 + rng.below(9) as i32, zlib_rs::Strategy::Default);
            packed += stream.len();
            unpacked += len;
            streams.push((stream, len));
        }
        let mut out = vec![0; 4 << 20];
        for (name, mode) in [
            ("streaming", Mode::Streaming),
            ("whole", Mode::Whole),
            ("streaming", Mode::Streaming),
            ("whole", Mode::Whole),
        ] {
            let start = Instant::now();
            for (stream, len) in &streams {
                assert_eq!(inflate_with(mode, stream, &mut out[..*len]), Some(*len));
            }
            let s = start.elapsed().as_secs_f64();
            println!(
                "{name:>9}: {} streams, {:.0} MB in, {:.0} MB out, {:.3} s: {:.0} MB/s in, {:.0} MB/s out",
                streams.len(),
                packed as f64 / 1e6,
                unpacked as f64 / 1e6,
                s,
                packed as f64 / 1e6 / s,
                unpacked as f64 / 1e6 / s,
            );
        }
    }
}
