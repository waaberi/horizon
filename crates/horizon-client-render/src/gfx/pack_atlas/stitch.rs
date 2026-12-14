//! Where a shader pack's block atlas puts each sprite: vanilla's `Stitcher`, so every sprite keeps
//! its own size and the atlas comes out as large as the game's (`atlasSize`). Holders are sorted
//! by height, then width, then (where vanilla compares names) sprite layer.

/// The atlas a set of sprites stitches into.
#[derive(Debug, PartialEq)]
pub(super) struct Stitched {
    pub width: u32,
    pub height: u32,
    /// Each sprite's padded holder: its top left corner. The sprite itself starts `padding` in.
    pub holders: Vec<[u32; 2]>,
    pub padding: u32,
}

/// `Stitcher.smallestFittingMinTexel`.
fn fit(input: u32, mip_level: u32) -> u32 {
    let step = 1 << mip_level;
    input.div_ceil(step) * step
}

/// `Stitcher` over square sprites of `sides` pixels, with vanilla's padding for `mip_level` and
/// `anisotropy_bit`; `None` when they don't fit in `max` by `max`.
pub(super) fn stitch(
    sides: &[u32],
    mip_level: u32,
    anisotropy_bit: u32,
    max: u32,
) -> Option<Stitched> {
    let padding = (1 << mip_level) << anisotropy_bit.saturating_sub(1).min(4);
    let mut order: Vec<usize> = (0..sides.len()).collect();
    let holder = |i: usize| fit(sides[i] + padding * 2, mip_level);
    order.sort_by_key(|&i| (std::cmp::Reverse(holder(i)), i));
    let layout = crate::atlas_stitch::stitch(order.into_iter().map(|i| (i, [holder(i); 2])), max)?;
    let mut holders = vec![[0, 0]; sides.len()];
    for (index, position) in layout.placements() {
        holders[index] = position;
    }
    Some(Stitched {
        width: layout.width,
        height: layout.height,
        holders,
        padding,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Five 16 px sprites with one pixel of padding (no mipmaps), worked through vanilla's
    /// `Stitcher` by hand: 18 px holders in a 64 by 64 atlas.
    #[test]
    fn equal_sprites_follow_vanillas_regions() {
        let stitched = stitch(&[16; 5], 0, 0, 1 << 14).unwrap();
        assert_eq!(
            (stitched.width, stitched.height, stitched.padding),
            (64, 64, 1)
        );
        assert_eq!(
            stitched.holders,
            [[0, 0], [32, 0], [0, 32], [18, 32], [36, 32]]
        );
    }

    /// The largest sprite goes first; padding and holders round up to the mip step.
    #[test]
    fn larger_sprites_go_first_and_holders_round_to_the_mip_step() {
        // Mip level 2: 4 px padding, holders 24 (16 + 8) and 40 (32 + 8) px.
        let stitched = stitch(&[16, 32], 2, 0, 1 << 14).unwrap();
        assert_eq!(stitched.padding, 4);
        assert_eq!(stitched.holders[1], [0, 0]);
        // 40 px grows the atlas to 64 by 64; the 24 px holder fits below the first.
        assert_eq!((stitched.width, stitched.height), (64, 64));
        assert_eq!(stitched.holders[0], [0, 40]);
        // Anisotropy 16x (bit 4) multiplies the padding by 8.
        assert_eq!(stitch(&[16], 4, 4, 1 << 14).unwrap().padding, 128);
        assert_eq!(stitch(&[16; 2], 0, 0, 16), None);
    }
}
