//! Finds which parts of the image differ from the last frame.
//!
//! The image is divided into tiles. Everything drawn adds a digest of itself, in
//! order, to each tile it touches. A tile whose sum is the same as in the last
//! frame holds the same pixels and is left alone.

/// Pixels from `left` and `top` up to but not including `right` and `bottom`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PixelRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl PixelRect {
    /// The pixels whose centers are inside `left, top, width, height`, which is
    /// how a GPU decides what a rectangle covers.
    pub fn covered_by([left, top, width, height]: [f32; 4]) -> Self {
        Self::between([left, top], [left + width, top + height])
    }

    /// The same for a rectangle given by two corners.
    pub fn between([left, top]: [f32; 2], [right, bottom]: [f32; 2]) -> Self {
        let edge = |at: f32| (at - 0.5).ceil() as i32;
        Self {
            left: edge(left),
            top: edge(top),
            right: edge(right),
            bottom: edge(bottom),
        }
    }

    pub fn intersect(self, other: Self) -> Self {
        Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }

    /// The smallest rectangle around both. Neither may be empty.
    pub fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    pub const fn is_empty(self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }

    pub const fn contains(self, other: Self) -> bool {
        self.left <= other.left
            && self.top <= other.top
            && self.right >= other.right
            && self.bottom >= other.bottom
    }

    pub const fn area(self) -> usize {
        if self.is_empty() {
            return 0;
        }
        (self.right - self.left) as usize * (self.bottom - self.top) as usize
    }
}

const TILE_WIDTH: i32 = 64;
const TILE_HEIGHT: i32 = 32;

pub(super) struct Damage {
    viewport: PixelRect,
    columns: usize,
    current: Vec<u64>,
    /// Empty if nothing in the image can be kept.
    previous: Vec<u64>,
}

impl Damage {
    pub fn new(width: i32, height: i32) -> Self {
        let columns = (width as usize).div_ceil(TILE_WIDTH as usize);
        let rows = (height as usize).div_ceil(TILE_HEIGHT as usize);
        Self {
            viewport: PixelRect {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
            columns,
            current: vec![0; columns * rows],
            previous: Vec::new(),
        }
    }

    pub const fn viewport(&self) -> PixelRect {
        self.viewport
    }

    pub fn begin(&mut self) {
        self.current.fill(0);
    }

    /// Adds something that looks like `digest` to the tiles that `rect` touches.
    pub fn add(&mut self, rect: PixelRect, digest: u64) {
        let rect = rect.intersect(self.viewport);
        if rect.is_empty() {
            return;
        }
        let columns = (rect.left / TILE_WIDTH) as usize..=((rect.right - 1) / TILE_WIDTH) as usize;
        for row in rect.top / TILE_HEIGHT..=(rect.bottom - 1) / TILE_HEIGHT {
            let start = row as usize * self.columns;
            for tile in &mut self.current[start..][columns.clone()] {
                *tile = (tile.rotate_left(5) ^ digest).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            }
        }
    }

    /// Ends the frame and returns what must be drawn again, without overlaps.
    pub fn finish(&mut self) -> Vec<PixelRect> {
        let mut damaged: Vec<PixelRect> = Vec::new();
        let is_damaged = |tile: usize| self.previous.get(tile) != self.current.get(tile);
        // Where the last row of tiles added its rectangles.
        let mut above = 0;
        for (row, top) in (0..self.viewport.bottom)
            .step_by(TILE_HEIGHT as usize)
            .enumerate()
        {
            let start = damaged.len();
            let mut column = 0;
            while column < self.columns {
                let first = column;
                while column < self.columns && is_damaged(row * self.columns + column) {
                    column += 1;
                }
                if column > first {
                    let run = PixelRect {
                        left: first as i32 * TILE_WIDTH,
                        top,
                        right: column as i32 * TILE_WIDTH,
                        bottom: top + TILE_HEIGHT,
                    };
                    damaged.push(run.intersect(self.viewport));
                }
                column += 1;
            }
            // Join a single wide run to the one above it.
            if let [upper, lower] = &mut damaged[above..]
                && start == above + 1
                && (upper.left, upper.right, upper.bottom) == (lower.left, lower.right, lower.top)
            {
                upper.bottom = lower.bottom;
                damaged.pop();
            } else {
                above = start;
            }
        }
        std::mem::swap(&mut self.current, &mut self.previous);
        self.current.resize(self.previous.len(), 0);
        damaged
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn rect(left: i32, top: i32, right: i32, bottom: i32) -> PixelRect {
        PixelRect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn frame(damage: &mut Damage, drawn: &[(PixelRect, u64)]) -> Vec<PixelRect> {
        damage.begin();
        for (rect, digest) in drawn {
            damage.add(*rect, *digest);
        }
        damage.finish()
    }

    #[test]
    fn only_tiles_that_changed_are_damaged() {
        let mut damage = Damage::new(200, 100);
        let whole = rect(0, 0, 200, 100);
        let small = rect(70, 40, 80, 50);
        assert_eq!(frame(&mut damage, &[(whole, 1)]), [whole]);
        assert_eq!(frame(&mut damage, &[(whole, 1)]), []);
        let tile = rect(64, 32, 128, 64);
        assert_eq!(frame(&mut damage, &[(whole, 1), (small, 2)]), [tile]);
        assert_eq!(frame(&mut damage, &[(small, 2), (whole, 1)]), [tile]);
        assert_eq!(frame(&mut damage, &[(whole, 1)]), [tile]);
    }

    #[test]
    fn damage_apart_stays_apart() {
        let mut damage = Damage::new(200, 100);
        frame(&mut damage, &[]);
        let corners = [(rect(0, 0, 1, 70), 1), (rect(199, 0, 900, 1), 1)];
        assert_eq!(
            frame(&mut damage, &corners),
            [
                rect(0, 0, 64, 32),
                rect(192, 0, 200, 32),
                rect(0, 32, 64, 96),
            ]
        );
    }

    #[test]
    fn a_pixel_is_covered_when_its_center_is() {
        assert_eq!(
            PixelRect::covered_by([0.5, 0.6, 2.0, 2.0]),
            rect(0, 1, 2, 3)
        );
        assert!(PixelRect::covered_by([0.6, 0.0, 0.8, 1.0]).is_empty());
    }
}
