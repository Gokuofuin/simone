//! The hash of the shape of a view of placed memory, which the title's
//! threads take for each placed view they make (`super::shape_number`).
//!
//! A shape is 29 words. The hash that took them one by one is a chain of 28
//! multiplications, each of which waits for the one before. `pairs` takes
//! two words at a time, in two chains that the processor runs at once: 7
//! multiplications deep. The hash places a shape in tables of this run only,
//! and a shape's number does not come from it, so either hash gives the same
//! numbers. A run takes one of them from its start (`SIMONE_SHAPE_PAIRS`).

use super::Shape;

const A: u64 = 0x9E37_79B9_7F4A_7C15;
const B: u64 = 0xC2B2_AE3D_27D4_EB4F;

/// The hash the run uses. Its low bits place a shape in a thread's list, its
/// high bits in the index of all shapes.
pub(super) fn of(shape: &Shape) -> u64 {
    if crate::perf_flags::shape_pairs() {
        pairs(shape)
    } else {
        words(shape)
    }
}

/// Word by word (`SIMONE_SHAPE_PAIRS=0`).
fn words(shape: &Shape) -> u64 {
    let mut h = u64::from(shape.0);
    for &word in shape.1.iter().chain(&shape.2) {
        h = (h ^ u64::from(word)).wrapping_mul(A);
        h ^= h >> 29;
    }
    h
}

/// Two words at a time, the resource description in one chain and the view in
/// the other.
fn pairs(shape: &Shape) -> u64 {
    let pair = |w: &[u32; 2]| u64::from(w[0]) | u64::from(w[1]) << 32;
    // The flag chooses the first state of a chain. As a bit xored in, it
    // would cancel bit 0 of the first word (`words` has that: a flag set
    // with word `w` hashes as a flag clear with word `w ^ 1`).
    let (mut a, mut b) = (if shape.0 { B } else { A }, B);
    for (x, y) in shape
        .1
        .as_chunks::<2>()
        .0
        .iter()
        .zip(shape.2.as_chunks::<2>().0)
    {
        a = (a ^ pair(x)).wrapping_mul(A);
        a ^= a >> 29;
        b = (b ^ pair(y)).wrapping_mul(B);
        b ^= b >> 29;
    }
    let mut h = (a ^ b.rotate_left(32)).wrapping_mul(A);
    h ^= h >> 32;
    h = h.wrapping_mul(B);
    h ^ (h >> 29)
}

#[cfg(test)]
mod tests {
    use super::{Shape, pairs, words};
    use std::collections::HashSet;

    /// Shapes as the title has them: most words 0 or the same, and a size,
    /// a format or a count that goes up in small steps, in one word or two.
    fn shapes() -> Vec<Shape> {
        let mut base: Shape = (false, [0; 14], [0; 14]);
        base.1[0] = 1;
        base.1[6] = 1;
        base.2[0] = 41;
        let mut out = Vec::new();
        for i in 0..20_000u32 {
            for (uav, at) in [(false, 4usize), (true, 4), (false, 12)] {
                let mut s = base;
                s.0 = uav;
                s.1[at] = i * 16;
                s.2[5] = i;
                out.push(s);
                // The same numbers in other places.
                let mut s = base;
                s.0 = uav;
                s.1[(i % 14) as usize] = 1 + i / 14;
                s.2[13] = u32::from(at == 12) << 31 | 7;
                out.push(s);
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// How many places of the index and of a thread's list the shapes fall
    /// into, and the most in one place of the list.
    fn spread(hash: fn(&Shape) -> u64, shapes: &[Shape]) -> (usize, usize, usize) {
        let mut index = HashSet::new();
        let mut list = vec![0usize; super::super::SHAPE_NUMBERS_KEPT];
        for s in shapes {
            let h = hash(s);
            index.insert(h >> (64 - (super::super::SHAPES * 2).trailing_zeros()));
            list[h as usize % super::super::SHAPE_NUMBERS_KEPT] += 1;
        }
        let used = list.iter().filter(|&&n| n > 0).count();
        (index.len(), used, list.into_iter().max().unwrap_or(0))
    }

    #[test]
    fn pairs_spread_the_shapes_as_well_as_words() {
        let shapes = shapes();
        assert!(shapes.len() > 80_000, "{}", shapes.len());
        let full: HashSet<u64> = shapes.iter().map(pairs).collect();
        assert_eq!(full.len(), shapes.len(), "no two shapes with one hash");
        let (index_words, _, _) = spread(words, &shapes);
        let (index_pairs, used, most) = spread(pairs, &shapes);
        assert!(
            index_pairs * 100 >= index_words * 98,
            "places of the index used: {index_pairs} by pairs, {index_words} by words"
        );
        assert_eq!(used, super::super::SHAPE_NUMBERS_KEPT);
        assert!(
            most < 2 * shapes.len() / super::super::SHAPE_NUMBERS_KEPT,
            "{most}"
        );
    }

    #[test]
    fn each_word_counts() {
        let base: Shape = (false, [3; 14], [5; 14]);
        let h = pairs(&base);
        let mut uav = base;
        uav.0 = true;
        assert_ne!(pairs(&uav), h);
        let mut low = base;
        low.1[0] ^= 1;
        assert_ne!(
            pairs(&uav),
            pairs(&low),
            "the flag against bit 0 of the first word"
        );
        for i in 0..14 {
            for bit in [0, 31] {
                let mut s = base;
                s.1[i] ^= 1 << bit;
                assert_ne!(pairs(&s), h, "resource word {i} bit {bit}");
                let mut s = base;
                s.2[i] ^= 1 << bit;
                assert_ne!(pairs(&s), h, "view word {i} bit {bit}");
            }
        }
    }

    /// A measurement, not a check. Run by hand:
    /// `cargo test --profile fast -p simone-gpu --lib -- --ignored --nocapture measure_the_shape_hash`.
    #[test]
    #[ignore = "a measurement: run by hand with --ignored --nocapture"]
    fn measure_the_shape_hash() {
        let shapes = shapes();
        let time = |hash: fn(&Shape) -> u64| {
            let began = std::time::Instant::now();
            for _ in 0..20 {
                for s in &shapes {
                    std::hint::black_box(hash(std::hint::black_box(s)));
                }
            }
            began.elapsed().as_nanos() as f64 / (20 * shapes.len()) as f64
        };
        println!(
            "shape hash: {:.1} ns word by word (SIMONE_SHAPE_PAIRS=0), {:.1} ns two words at a time",
            time(words),
            time(pairs)
        );
    }
}
