//! Vanilla's `Stitcher` for padded sprites. Both the item and the block
//! atlas visit regions in the same order, with different holder sizes and ties.

#[derive(Default)]
pub struct Layout {
    pub width: u32,
    pub height: u32,
    regions: Vec<Region>,
}

struct Region {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    sprite: Option<usize>,
}
impl Region {
    fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
        Self {
            x,
            y,
            w,
            h,
            sprite: None,
        }
    }
}

impl Layout {
    /// Holder indices and their top left corners in `Stitcher.gatherSprites` order.
    pub fn placements(&self) -> impl Iterator<Item = (usize, [u32; 2])> {
        self.regions
            .iter()
            .filter_map(|r| Some((r.sprite?, [r.x, r.y])))
    }

    /// `Stitcher.expand` grows the shorter side when either side can grow.
    /// Both extents are already powers of two (or zero), and holders include padding.
    fn expand(&mut self, w: u32, h: u32, max: u32) -> Option<Region> {
        let width = self.width.checked_add(w)?.checked_next_power_of_two()?;
        let height = self.height.checked_add(h)?.checked_next_power_of_two()?;
        if width <= max && (height > max || self.width <= self.height) {
            if self.height == 0 {
                self.height = height;
            }
            let region = Region::new(self.width, 0, width - self.width, self.height);
            self.width = width;
            Some(region)
        } else if height <= max {
            let region = Region::new(0, self.height, self.width, height - self.height);
            self.height = height;
            Some(region)
        } else {
            None
        }
    }

    /// Keep just the leaves of vanilla's tree in visit order. A split replaces
    /// one free leaf with the holder and up to two free leaves immediately after it.
    fn place(&mut self, at: usize, sprite: usize, w: u32, h: u32) {
        let r = &mut self.regions[at];
        r.sprite = Some(sprite);
        let (x, y, width, height) = (r.x, r.y, r.w, r.h);
        let (dw, dh) = (width - w, height - h);
        if dw > 0 && dh > 0 {
            let spare = if height.max(dw) >= width.max(dh) {
                [
                    Region::new(x, y + h, w, dh),
                    Region::new(x + w, y, dw, height),
                ]
            } else {
                [
                    Region::new(x + w, y, dw, h),
                    Region::new(x, y + h, width, dh),
                ]
            };
            self.regions.splice(at + 1..at + 1, spare);
        } else if dh > 0 {
            self.regions.insert(at + 1, Region::new(x, y + h, w, dh));
        } else if dw > 0 {
            self.regions.insert(at + 1, Region::new(x + w, y, dw, h));
        }
    }
}

/// Place padded holders sorted by descending height, then descending width.
/// A failed expansion rejects the atlas. An oversized holder that still doesn't
/// fit after expansion has no placement (the item atlas uses missingno for it).
pub fn stitch(ordered: impl Iterator<Item = (usize, [u32; 2])>, max: u32) -> Option<Layout> {
    let mut layout = Layout::default();
    layout.regions.reserve(ordered.size_hint().0);
    let mut last = [0, 0];
    let mut start = 0;
    for (index, size @ [w, h]) in ordered {
        // Earlier regions already failed the same fit test. A different
        // holder size must try them all again, including narrow gaps.
        if size != last {
            start = 0;
            last = size;
        }
        let at = match layout.regions[start..]
            .iter()
            .position(|r| r.sprite.is_none() && w <= r.w && h <= r.h)
        {
            Some(offset) => start + offset,
            None => {
                let region = layout.expand(w, h, max)?;
                let fits = w <= region.w && h <= region.h;
                let at = layout.regions.len();
                layout.regions.push(region);
                if !fits {
                    continue;
                }
                at
            }
        };
        layout.place(at, index, w, h);
        start = at + 1;
    }
    Some(layout)
}
