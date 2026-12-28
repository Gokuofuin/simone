//! Compute programs of the title that store every texel of the area they are
//! dispatched over, whatever their inputs hold (`SIMONE_TWIN_FILL`): what the
//! texture held before cannot be seen behind them. A program belongs here only
//! when its console code was read: no branch, no discard and no execution mask
//! around the store, no read of the texture it stores to, and no constant but
//! the ones named here that moves or limits the area.

/// One such program. A group stores `group` texels of one slice, and the
/// groups in z go over the slices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FullCopy {
    /// The first 8 bytes of the container's BLAKE3, hex, as logged.
    pub hash: &'static str,
    /// The texels one group stores, in x and y.
    pub group: [u32; 2],
    /// The entries of its one descriptor table that are the view it stores to
    /// and its constants.
    pub destination: u32,
    pub constants: u32,
    /// The word of the constants that is the first slice it stores to.
    pub first_slice: u32,
}

pub const FULL_COPIES: &[FullCopy] = &[
    // A light's kept shadow map (what stands still) over all slices of the map
    // of this frame: 16 x 16 threads, each stores the 2 x 2 texels of one
    // gather. Constants: 1 / size (words 0 and 1), the source's first slice
    // (2), the destination's (3).
    FullCopy {
        hash: "ec982aaadc623a49",
        group: [32, 32],
        destination: 1,
        constants: 2,
        first_slice: 3,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_program_is_named_once_by_a_short_hash() {
        for (i, p) in FULL_COPIES.iter().enumerate() {
            assert_eq!(p.hash.len(), 16, "{}", p.hash);
            assert!(
                p.hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            );
            assert!(
                FULL_COPIES[..i].iter().all(|q| q.hash != p.hash),
                "{} twice",
                p.hash
            );
            assert!(p.group.iter().all(|&n| n > 0) && p.destination != p.constants);
        }
    }
}
