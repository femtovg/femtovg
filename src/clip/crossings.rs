//! The pixels where folding the mean winding by the fill rule is wrong, and
//! their exact coverage (#431).
//!
//! The accumulation sums the signed area every edge sweeps into a pixel, the
//! pixel's mean winding, and folds that by the fill rule. Both rules fold
//! linearly between two windings one apart, so the fold is exact wherever a
//! pixel holds only windings `k` and `k + 1`. Two edges that cross in a
//! pixel, or nest the same way round in it, leave windings two apart there:
//! 0, 1 and 2 at a pentagram's inner vertices, -1, 0 and 1 where bars wound
//! against each other cross. Such a pixel is found by a test on each pair of
//! edges that pass through it, and its coverage is worked out from the
//! windings of the regions the edges cut it into, as Skia's analytic
//! rasterizer and Core Graphics do. A thin fill's two sides face each other
//! and a curve's chords meet end to end: neither pair is taken.

use crate::FillRule;

/// What is left of one edge inside a row of pixels: from `top` to `bottom`,
/// its x at either, `xa` and `xb`, and the change in x a unit of y. A
/// horizontal edge has `top == bottom` and runs from `xa` to `xb`: it adds
/// no area but parts the windings above it from those below.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Piece {
    pub(crate) top: f32,
    pub(crate) bottom: f32,
    pub(crate) xa: f32,
    pub(crate) xb: f32,
    pub(crate) slope: f32,
    /// 1 if the edge was drawn downwards, -1 if upwards: what it adds to the
    /// winding of what is right of it. A horizontal one: 1 if drawn
    /// rightwards.
    pub(crate) down: f32,
    /// The edge's place in the order edges were added, and that of the edge
    /// after it in its contour.
    pub(crate) id: u32,
    pub(crate) next: u32,
}

/// What working out a pixel reuses from one to the next.
#[derive(Debug, Default)]
pub(crate) struct Scratch {
    breaks: Vec<f64>,
    within: Vec<(f64, f64)>,
}

/// Within this many pixels of a line a point is taken to lie on it: a
/// quarter of the 256th of a pixel points are rounded to, and more than the
/// rounding of a piece's ends, worked out in f32 up to 4096 px from the
/// mask's corner.
const ON_LINE: f32 = 1.0 / 1024.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    On,
    Left,
    Right,
    Across,
}

impl Piece {
    /// The first and last cell of a row `width` wide the piece passes
    /// through; the first past the last for one outside it.
    pub(crate) fn cells(&self, width: usize) -> [u32; 2] {
        let [lo, hi] = self.range();
        if hi >= 0.0 && lo < width as f32 {
            [lo.max(0.0) as u32, (hi as u32).min(width as u32 - 1)]
        } else {
            [u32::MAX, 0]
        }
    }

    pub(crate) fn horizontal(&self) -> bool {
        self.top == self.bottom
    }

    /// The x range of the piece inside its row.
    pub(crate) fn range(&self) -> [f32; 2] {
        [self.xa.min(self.xb), self.xa.max(self.xb)]
    }

    /// Which side of this edge, taken the way it was drawn, the point lies:
    /// the sign of the cross product of the edge's direction and the point,
    /// from its horizontal distance to the edge (its vertical one to a
    /// horizontal edge), which stays small inside a row.
    fn side(&self, [x, y]: [f32; 2]) -> Side {
        let (distance, within) = if self.horizontal() {
            (self.top - y, ON_LINE)
        } else {
            (
                x - (self.xa + (y - self.top) * self.slope),
                ON_LINE * self.slope.abs().max(1.0),
            )
        };
        if distance.abs() <= within {
            Side::On
        } else if (distance > 0.0) == (self.down > 0.0) {
            Side::Right
        } else {
            Side::Left
        }
    }

    /// Which side of this edge `other`'s piece lies.
    fn side_of(&self, other: &Self) -> Side {
        let ends = [[other.xa, other.top], [other.xb, other.bottom]];
        match (self.side(ends[0]), self.side(ends[1])) {
            (a, b) if a == b => a,
            (Side::On, b) => b,
            (a, Side::On) => a,
            _ => Side::Across,
        }
    }

    /// Whether one of the two follows the other in their contour: they meet
    /// end to end, and two chords meeting at a point lie on the same side of
    /// each other.
    pub(crate) fn chained(&self, other: &Self) -> bool {
        self.next == other.id || other.next == self.id
    }

    /// Whether the two edges, near each other, may leave windings two apart
    /// in a pixel they share. One after the other in their contour, they
    /// meet end to end: no. Over the same heights each lies on one side of
    /// the other wherever both are: they cross if their order at the top is
    /// not that at the bottom, and nest if not and both run the same way.
    /// Otherwise they can share a pixel at different heights, and which side
    /// of each the other lies decides, the same for every row they share:
    /// two straight edges keep their sides of each other along their length.
    pub(crate) fn may_nest(&self, other: &Self) -> bool {
        if self.chained(other) {
            return false;
        }
        if self.top == other.top && self.bottom == other.bottom && !self.horizontal() {
            let (above, below) = (self.xa - other.xa, self.xb - other.xb);
            return above * below <= 0.0 || self.down == other.down;
        }
        self.nests_by_sides(other)
    }

    /// Whether, by which side of each the other lies, the region between
    /// two pieces may be on the higher side of one and the lower side of the
    /// other: they cross, lie across each other's lines, or run along one
    /// line the same way.
    pub(crate) fn nests_by_sides(&self, other: &Self) -> bool {
        match (other.side_of(self), self.side_of(other)) {
            (Side::Across, _) | (_, Side::Across) => true,
            (Side::On, Side::On) => {
                // Along one line: doubled if they run the same way and overlap.
                let overlap = if self.horizontal() {
                    let ([a, b], [c, d]) = (self.range(), other.range());
                    a.max(c) < b.min(d)
                } else {
                    self.top.max(other.top) < self.bottom.min(other.bottom)
                };
                self.down == other.down && overlap
            }
            (Side::On, _) | (_, Side::On) => true,
            (a, b) => a != b,
        }
    }

    fn at(&self, y: f64) -> f64 {
        f64::from(self.xa) + (y - f64::from(self.top)) * f64::from(self.slope)
    }
}

/// The coverage of the pixel from `left` to `left + 1` in the row from `top`
/// to `bottom`, by the fill rule, if the pieces cut it into regions whose
/// windings are two or more apart; `None` where they are not, and folding
/// the mean is exact. `pieces` are all the pieces in the row, those left of
/// the pixel included: they give the winding at its left side.
pub(crate) fn exact(
    pieces: &[Piece],
    left: f64,
    [top, bottom]: [f64; 2],
    rule: FillRule,
    scratch: &mut Scratch,
) -> Option<f32> {
    let Scratch { breaks, within } = scratch;
    let right = left + 1.0;
    let inside = |piece: &Piece| {
        let [lo, hi] = piece.range();
        !piece.horizontal() && f64::from(hi) > left && f64::from(lo) < right
    };
    // Where what is inside the pixel changes: where a piece starts or ends,
    // anywhere in the row (a horizontal edge between two such ends changes
    // the winding at the pixel's left side), where one inside the pixel
    // crosses its left or right side, and where two inside it cross.
    breaks.clear();
    breaks.extend([top, bottom]);
    for (index, piece) in pieces.iter().enumerate() {
        let (above, slope) = (f64::from(piece.top), f64::from(piece.slope));
        breaks.extend([above, f64::from(piece.bottom)]);
        if !inside(piece) {
            continue;
        }
        let x = f64::from(piece.xa);
        if slope != 0.0 {
            breaks.extend([above + (left - x) / slope, above + (right - x) / slope]);
        }
        for other in pieces[index + 1..].iter().filter(|other| inside(other)) {
            let other_slope = f64::from(other.slope);
            if other_slope != slope {
                // Where x + (y - top) slope = x' + (y - top) slope'.
                breaks.push(above + (other.at(above) - x) / (slope - other_slope));
            }
        }
    }
    breaks.retain(|y| *y >= top && *y <= bottom);
    breaks.sort_unstable_by(f64::total_cmp);
    breaks.dedup();

    let fold = |winding: f64| -> f64 {
        let winding = winding.abs();
        match rule {
            FillRule::NonZero => winding.min(1.0),
            FillRule::EvenOdd => winding % 2.0,
        }
    };
    let (mut covered, mut lowest, mut highest) = (0.0, f64::INFINITY, f64::NEG_INFINITY);
    for strip in breaks.windows(2) {
        let [above, below] = [strip[0], strip[1]];
        let height = below - above;
        if height <= 0.0 {
            continue;
        }
        // Nothing crosses inside the strip: the pieces keep their order and
        // their sides of the pixel, and each region between two is a
        // trapezoid whose mean width is its width halfway down.
        let middle = 0.5 * (above + below);
        let mut winding = 0.0;
        within.clear();
        for piece in pieces
            .iter()
            .filter(|piece| f64::from(piece.top) < middle && middle < f64::from(piece.bottom))
        {
            let (x, down) = (piece.at(middle), f64::from(piece.down));
            if x <= left {
                winding += down;
            } else if x < right {
                within.push((x, down));
            }
        }
        within.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut from = left;
        for (x, down) in within.iter().copied().chain([(right, 0.0)]) {
            let area = height * (x - from);
            if area > 0.0 {
                covered += area * fold(winding);
                lowest = f64::min(lowest, winding);
                highest = f64::max(highest, winding);
            }
            winding += down;
            from = x;
        }
    }
    (highest - lowest >= 2.0).then_some(covered as f32)
}
