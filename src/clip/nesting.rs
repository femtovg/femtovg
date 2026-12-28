//! Where folding the mean winding by the fill rule is wrong in a mask, found
//! once a mask (#431): see `crossings` for why and for each pixel's exact
//! coverage.
//!
//! Two contours that cross neither themselves nor each other leave windings
//! two apart only in pixels both their outlines pass through, and there only
//! if one lies inside the other and both run the same way round (windings 0,
//! 1 and 2), or each lies outside the other and they run opposite ways (1, 0
//! and -1); a contour alone, never. Whether contours cross is told run by
//! run: a run, the edges of a contour between two turns in y, has one point
//! at each height, so two runs cross where their order in x turns. A mask
//! whose contours cross, or reach past its top or bottom where they may cross
//! unseen, is swept edge by edge instead (`Piece::may_nest`).

use super::coverage::{Edge, Link};
use super::crossings::{self, Piece};
use crate::FillRule;

/// A run of a contour whose edges all run down, or all up: the edges
/// `start..end`, in the order they were added.
#[derive(Clone, Copy, Debug)]
pub(super) struct Chain {
    pub(super) start: u32,
    pub(super) end: u32,
    pub(super) down: f32,
    /// The runs it meets end to end before and after it in its contour,
    /// and the heights where; `NONE` where a horizontal edge or a cut lies
    /// between.
    pub(super) before: u32,
    pub(super) after: u32,
    pub(super) meets: [f32; 2],
}

/// No run meets this end of a run.
pub(super) const NONE: u32 = u32::MAX;

/// A run's edges among a mask's, in order of height, with its bounds, and
/// where the boxes of each `BLOCK` of them start.
#[derive(Clone, Copy, Debug, Default)]
struct Span {
    start: u32,
    end: u32,
    boxes: u32,
    top: f32,
    bottom: f32,
    lo: f32,
    hi: f32,
}

/// The edges a box bounds.
const BLOCK: usize = 8;

impl Span {
    /// Whether the two pass through a row both, within a pixel in x.
    fn near(&self, other: &Self) -> bool {
        share_rows([self.top, self.bottom], [other.top, other.bottom])
            && self.hi + 1.0 > other.lo
            && other.hi + 1.0 > self.lo
    }

    fn edges<'a>(&self, runs: &'a [Edge]) -> &'a [Edge] {
        &runs[self.start as usize..self.end as usize]
    }

    fn boxes<'a>(&self, boxes: &'a [[f32; 4]]) -> &'a [[f32; 4]] {
        let count = ((self.end - self.start) as usize).div_ceil(BLOCK);
        &boxes[self.boxes as usize..self.boxes as usize + count]
    }

    /// The winding the run adds at a point left of which it passes.
    fn winding_at(&self, runs: &[Edge], [x, y]: [f32; 2]) -> f32 {
        if y < self.top || y >= self.bottom {
            return 0.0;
        }
        let edges = self.edges(runs);
        let edge = &edges[edges.partition_point(|edge| edge.bottom <= y).min(edges.len() - 1)];
        if edge.at(y) < x {
            edge.down
        } else {
            0.0
        }
    }

    /// The least and greatest x of the run in each row it passes through,
    /// top first, into `rows`, as (row, lo, hi).
    fn row_ranges(&self, runs: &[Edge], height: usize, rows: &mut Vec<(u32, f32, f32)>) {
        rows.clear();
        for edge in self.edges(runs) {
            let first = edge.y.max(0.0) as usize;
            let last = (edge.bottom.ceil() as usize).min(height);
            for row in first..last.max(first + 1).min(height) {
                let (top, bottom) = (edge.y.max(row as f32), edge.bottom.min((row + 1) as f32));
                if bottom < top {
                    continue;
                }
                let (a, b) = (edge.at(top), edge.at(bottom));
                let (lo, hi) = (a.min(b), a.max(b));
                match rows.last_mut() {
                    Some(last) if last.0 == row as u32 => {
                        last.1 = last.1.min(lo);
                        last.2 = last.2.max(hi);
                    }
                    _ => rows.push((row as u32, lo, hi)),
                }
            }
        }
    }
}

/// Whether two runs, their edges `a` and `b` by height with the boxes of
/// each `BLOCK` of them, cross or touch inside the heights both span but
/// at `meets`, where they meet end to end: their order in x turns, or they
/// share a point, at one of their points in those heights (between two
/// such points both are straight). Where two boxes lie apart in x the order
/// holds without a look at their points.
fn crosses(
    [a, b]: [&[Edge]; 2],
    [boxes_a, boxes_b]: [&[[f32; 4]]; 2],
    [top, bottom]: [f32; 2],
    meets: Option<[f32; 4]>,
) -> bool {
    let mut i = a.partition_point(|edge| edge.bottom <= top).min(a.len() - 1);
    let mut j = b.partition_point(|edge| edge.bottom <= top).min(b.len() - 1);
    let (mut y, mut sign) = (top, 0.0f32);
    // The boxes last looked at: only a new one can lie apart.
    let mut looked = [usize::MAX; 2];
    loop {
        let blocks = [i / BLOCK, j / BLOCK];
        if blocks != looked {
            looked = blocks;
            let ([_, bottom_a, lo_a, hi_a], [_, bottom_b, lo_b, hi_b]) = (boxes_a[blocks[0]], boxes_b[blocks[1]]);
            if hi_a < lo_b || hi_b < lo_a {
                let side = if lo_a > hi_b { 1.0 } else { -1.0 };
                if side * sign < 0.0 {
                    return true;
                }
                sign = side;
                y = bottom_a.min(bottom_b);
                if y >= bottom {
                    return false;
                }
                while a[i].bottom <= y && i + 1 < a.len() {
                    i += 1;
                }
                while b[j].bottom <= y && j + 1 < b.len() {
                    j += 1;
                }
                continue;
            }
        }
        let (edge_a, edge_b) = (&a[i], &b[j]);
        if !meets.is_some_and(|meets| meets.contains(&y)) {
            let gap = edge_a.at(y) - edge_b.at(y);
            if gap == 0.0 || gap * sign < 0.0 {
                return true;
            }
            sign = gap;
        }
        if y >= bottom {
            return false;
        }
        y = edge_a.bottom.min(edge_b.bottom).min(bottom);
        if edge_a.bottom <= y && i + 1 < a.len() {
            i += 1;
        }
        if edge_b.bottom <= y && j + 1 < b.len() {
            j += 1;
        }
    }
}

/// A contour's runs and horizontal edges, which way round it runs (the
/// sign of the winding inside it), and one of its points.
#[derive(Clone, Copy, Debug)]
pub(super) struct Contour {
    pub(super) chains: [u32; 2],
    pub(super) flats: [u32; 2],
    pub(super) inside: f32,
    pub(super) point: [f32; 2],
}

/// Whether what spans heights `a` and what spans `b` pass through a row
/// both: at different heights in it, they can share a pixel.
fn share_rows(a: [f32; 2], b: [f32; 2]) -> bool {
    let rows = |[top, bottom]: [f32; 2]| [top.floor(), bottom.ceil().max(top.floor() + 1.0)];
    let ([a0, a1], [b0, b1]) = (rows(a), rows(b));
    a0 < b1 && b0 < a1
}

/// The cells where edges cross or nest, found and worked out once a mask,
/// and what doing so reuses.
#[derive(Debug, Default)]
pub(super) struct Nesting {
    /// The runs' edges by height, each run's, the boxes of each few, and
    /// each contour's bounds.
    runs: Vec<Edge>,
    spans: Vec<Span>,
    boxes: Vec<[f32; 4]>,
    bounds: Vec<[f32; 4]>,
    /// For the sweep over edges: the whole edges by the row they start in,
    /// with the rows each spans and its x range, and those it is still in.
    whole: Vec<Piece>,
    reach: Vec<[f32; 4]>,
    near: Vec<u32>,
    /// Two runs' x ranges by row.
    rows: [Vec<(u32, f32, f32)>; 2],
    /// The cells to work out, as (row, cell), in order.
    marks: Vec<[u32; 2]>,
    /// The edges crossing a marked row, and the horizontal ones by height.
    active: Vec<Edge>,
    levels: Vec<u32>,
    pieces: Vec<Piece>,
    scratch: crossings::Scratch,
    /// Each cell worked out apart: its index in the mask, its coverage, and
    /// what the mask held there before.
    pub(super) exact: Vec<(usize, u8, u8)>,
    /// How many cells were worked out apart, for the tests.
    #[cfg(test)]
    pub(super) solved: usize,
}

/// What a mask is made of, for finding where its edges cross or nest.
pub(super) struct Outline<'a> {
    pub(super) edges: &'a [Edge],
    pub(super) links: &'a [Link],
    pub(super) chains: &'a [Chain],
    pub(super) contours: &'a [Contour],
    pub(super) flats: &'a [Piece],
    /// The edges by the row they start in.
    pub(super) order: &'a [Edge],
    pub(super) size: [usize; 2],
    /// Whether an edge reaches past the mask's top or bottom.
    pub(super) cut: bool,
}

impl Nesting {
    /// Finds and works out the cells of `outline` where windings two apart
    /// may meet, and leaves them in `exact` with what `mask` holds there.
    pub(super) fn find(&mut self, outline: &Outline, rule: FillRule, mask: &[u8]) {
        self.exact.clear();
        self.marks.clear();
        if outline.cut {
            self.sweep_edges(outline);
        } else {
            self.lay_out(outline);
            if self.crossing(outline) {
                self.sweep_edges(outline);
            } else {
                self.nested(outline);
            }
        }
        if self.marks.is_empty() {
            return;
        }
        self.marks.sort_unstable();
        self.marks.dedup();
        self.solve(outline, rule, mask);
    }

    /// Each run's edges by height, its bounds and boxes; each contour's bounds.
    fn lay_out(&mut self, outline: &Outline) {
        self.runs.clear();
        self.spans.clear();
        self.boxes.clear();
        for chain in outline.chains {
            let edges = &outline.edges[chain.start as usize..chain.end as usize];
            let start = self.runs.len();
            if chain.down > 0.0 {
                self.runs.extend_from_slice(edges);
            } else {
                self.runs.extend(edges.iter().rev());
            }
            let run = &self.runs[start..];
            let boxes = self.boxes.len() as u32;
            let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
            for block in run.chunks(BLOCK) {
                let mut bounds = [
                    block[0].y,
                    block[block.len() - 1].bottom,
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                ];
                for edge in block {
                    let (a, b) = (edge.x, edge.at(edge.bottom));
                    bounds[2] = bounds[2].min(a.min(b));
                    bounds[3] = bounds[3].max(a.max(b));
                }
                lo = lo.min(bounds[2]);
                hi = hi.max(bounds[3]);
                self.boxes.push(bounds);
            }
            self.spans.push(Span {
                start: start as u32,
                end: self.runs.len() as u32,
                boxes,
                top: run[0].y,
                bottom: run[run.len() - 1].bottom,
                lo,
                hi,
            });
        }
        self.bounds.clear();
        for contour in outline.contours {
            let mut bounds = [f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY];
            for span in &self.spans[contour.chains[0] as usize..contour.chains[1] as usize] {
                bounds = [
                    bounds[0].min(span.lo),
                    bounds[1].max(span.hi),
                    bounds[2].min(span.top),
                    bounds[3].max(span.bottom),
                ];
            }
            for flat in &outline.flats[contour.flats[0] as usize..contour.flats[1] as usize] {
                let [lo, hi] = flat.range();
                bounds = [
                    bounds[0].min(lo),
                    bounds[1].max(hi),
                    bounds[2].min(flat.top),
                    bounds[3].max(flat.top),
                ];
            }
            self.bounds.push(bounds);
        }
    }

    /// Whether two contours pass through a row both, within a pixel in x.
    fn contours_near(&self, a: usize, b: usize) -> bool {
        let ([a0, a1, a2, a3], [b0, b1, b2, b3]) = (self.bounds[a], self.bounds[b]);
        share_rows([a2, a3], [b2, b3]) && a1 + 1.0 > b0 && b1 + 1.0 > a0
    }

    /// Whether any contour crosses or touches itself or another.
    fn crossing(&self, outline: &Outline) -> bool {
        let Outline {
            chains,
            contours,
            flats,
            links,
            ..
        } = *outline;
        let (spans, runs, boxes) = (&self.spans, &self.runs, &self.boxes);
        let runs_cross = |first: usize, second: usize| {
            let (x, y) = (&spans[first], &spans[second]);
            if !x.near(y) {
                return false;
            }
            let (top, bottom) = (x.top.max(y.top), x.bottom.min(y.bottom));
            if top > bottom {
                return false;
            }
            let (c, d) = (&chains[first], &chains[second]);
            let meets = (c.before == second as u32 || c.after == second as u32).then(|| {
                let pick = |chain: &Chain, other: usize| {
                    [
                        if chain.before == other as u32 {
                            chain.meets[0]
                        } else {
                            f32::NAN
                        },
                        if chain.after == other as u32 {
                            chain.meets[1]
                        } else {
                            f32::NAN
                        },
                    ]
                };
                let ([p, q], [r, t]) = (pick(c, second), pick(d, first));
                [p, q, r, t]
            });
            crosses(
                [x.edges(runs), y.edges(runs)],
                [x.boxes(boxes), y.boxes(boxes)],
                [top, bottom],
                meets,
            )
        };
        // A horizontal edge crosses a run that passes through its height
        // inside it, or at its ends but for the two edges it joins.
        let flat_crosses = |flat: &Piece, chain: usize| {
            let span = &spans[chain];
            let ([lo, hi], y) = (flat.range(), flat.top);
            if y < span.top || y > span.bottom || span.hi < lo || span.lo > hi {
                return false;
            }
            let edges = span.edges(runs);
            let step = edges.partition_point(|edge| edge.bottom < y).min(edges.len() - 1);
            let x = edges[step].at(y);
            let chain = &chains[chain];
            let at = if chain.down > 0.0 {
                chain.start as usize + step
            } else {
                chain.end as usize - 1 - step
            };
            let [id, next] = links[at];
            let joined = next == flat.id || flat.next == id;
            (x > lo && x < hi) || ((x == lo || x == hi) && !joined)
        };
        for (index, a) in contours.iter().enumerate() {
            let runs_of = |contour: &Contour| contour.chains[0] as usize..contour.chains[1] as usize;
            let flats_of = |contour: &Contour| &flats[contour.flats[0] as usize..contour.flats[1] as usize];
            for first in runs_of(a) {
                if (first + 1..runs_of(a).end).any(|second| runs_cross(first, second)) {
                    return true;
                }
            }
            for (at, flat) in flats_of(a).iter().enumerate() {
                if runs_of(a).any(|chain| flat_crosses(flat, chain)) {
                    return true;
                }
                if flats_of(a)[at + 1..].iter().any(|other| {
                    let ([a0, a1], [b0, b1]) = (flat.range(), other.range());
                    flat.top == other.top && a0 <= b1 && b0 <= a1 && !flat.chained(other)
                }) {
                    return true;
                }
            }
            for (other_index, b) in contours.iter().enumerate().skip(index + 1) {
                if !self.contours_near(index, other_index) {
                    continue;
                }
                for first in runs_of(a) {
                    if runs_of(b).any(|second| runs_cross(first, second)) {
                        return true;
                    }
                }
                for (flats, chains) in [(flats_of(a), runs_of(b)), (flats_of(b), runs_of(a))] {
                    for flat in flats {
                        if chains.clone().any(|chain| flat_crosses(flat, chain)) {
                            return true;
                        }
                    }
                }
                for flat in flats_of(a) {
                    if flats_of(b).iter().any(|other| {
                        let ([a0, a1], [b0, b1]) = (flat.range(), other.range());
                        flat.top == other.top && a0 <= b1 && b0 <= a1
                    }) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Marks, for each two contours near each other that leave windings two
    /// apart between their outlines, the cells both outlines pass through.
    fn nested(&mut self, outline: &Outline) {
        let contours = outline.contours;
        for (index, a) in contours.iter().enumerate() {
            for (other_index, b) in contours.iter().enumerate().skip(index + 1) {
                if !self.contours_near(index, other_index) {
                    continue;
                }
                let winding = |contour: &Contour, point: [f32; 2]| -> f32 {
                    self.spans[contour.chains[0] as usize..contour.chains[1] as usize]
                        .iter()
                        .map(|span| span.winding_at(&self.runs, point))
                        .sum()
                };
                let nested = winding(a, b.point) != 0.0 || winding(b, a.point) != 0.0;
                if nested == (a.inside == b.inside) {
                    self.mark_contours(outline, a, b);
                }
            }
        }
    }

    /// Marks the cells two contours' outlines both pass through.
    fn mark_contours(&mut self, outline: &Outline, a: &Contour, b: &Contour) {
        let (edges, [width, height]) = (outline.edges, outline.size);
        for first in a.chains[0]..a.chains[1] {
            for second in b.chains[0]..b.chains[1] {
                let (x, y) = (&self.spans[first as usize], &self.spans[second as usize]);
                if !x.near(y) {
                    continue;
                }
                let [rows_a, rows_b] = &mut self.rows;
                x.row_ranges(&self.runs, height, rows_a);
                y.row_ranges(&self.runs, height, rows_b);
                let (mut i, mut j) = (0, 0);
                while i < rows_a.len() && j < rows_b.len() {
                    let ((row, lo_a, hi_a), (row_b, lo_b, hi_b)) = (rows_a[i], rows_b[j]);
                    if row < row_b {
                        i += 1;
                    } else if row_b < row {
                        j += 1;
                    } else {
                        let cells = |lo: f32, hi: f32| {
                            Piece {
                                xa: lo,
                                xb: hi,
                                ..Piece::default()
                            }
                            .cells(width)
                        };
                        let ([c0, c1], [d0, d1]) = (cells(lo_a, hi_a), cells(lo_b, hi_b));
                        self.marks.extend((c0.max(d0)..=c1.min(d1)).map(|cell| [row, cell]));
                        i += 1;
                        j += 1;
                    }
                }
            }
        }
        // Horizontal edges of either against the other's edges, horizontal
        // or not, as pieces: rare enough to take every pair.
        let level = |contour: &Contour| &outline.flats[contour.flats[0] as usize..contour.flats[1] as usize];
        let parts = |flat: &&Piece| flat.top.fract() != 0.0;
        for flat in level(a).iter().filter(parts) {
            for other in level(b).iter().filter(parts) {
                Self::mark(&mut self.marks, flat, other, outline.size);
            }
        }
        for (flats, other) in [(a.flats, b), (b.flats, a)] {
            if other.chains[0] == other.chains[1] {
                continue;
            }
            for flat in outline.flats[flats[0] as usize..flats[1] as usize].iter().filter(parts) {
                for at in
                    outline.chains[other.chains[0] as usize].start..outline.chains[(other.chains[1] - 1) as usize].end
                {
                    let edge = &edges[at as usize];
                    let piece = edge.piece([edge.y, edge.bottom], outline.links[at as usize]);
                    Self::mark(&mut self.marks, flat, &piece, outline.size);
                }
            }
        }
    }

    /// Marks the cells where two edges near each other, not one after the
    /// other in their contour, may leave windings two apart: each against
    /// those whose rows it shares, by the pair test of `Piece::may_nest`,
    /// which holds for every row they share.
    fn sweep_edges(&mut self, outline: &Outline) {
        let [width, height] = outline.size;
        let last = height as u32 - 1;
        let reach = |piece: &Piece| {
            let first = (piece.top.max(0.0) as u32).min(last);
            let [lo, hi] = piece.range();
            [
                first as f32,
                ((piece.bottom.ceil() as u32).saturating_sub(1)).max(first).min(last) as f32,
                lo,
                hi,
            ]
        };
        self.whole.clear();
        self.whole.extend(
            outline
                .edges
                .iter()
                .zip(outline.links)
                .map(|(edge, &link)| edge.piece([edge.y, edge.bottom], link)),
        );
        self.whole
            .extend(outline.flats.iter().filter(|flat| flat.top.fract() != 0.0));
        self.whole.sort_unstable_by(|a, b| a.top.total_cmp(&b.top));
        self.reach.clear();
        self.reach.extend(self.whole.iter().map(reach));
        self.near.clear();
        for index in 0..self.whole.len() {
            let here = self.reach[index];
            let reaches = &self.reach;
            self.near.retain(|&other| reaches[other as usize][1] >= here[0]);
            for &other in &self.near {
                let there = self.reach[other as usize];
                if there[3] + 1.0 > here[2]
                    && here[3] + 1.0 > there[2]
                    && self.whole[other as usize].may_nest(&self.whole[index])
                {
                    Self::mark(
                        &mut self.marks,
                        &self.whole[other as usize],
                        &self.whole[index],
                        [width, height],
                    );
                }
            }
            self.near.push(index as u32);
        }
    }

    /// Works out the marked cells, row by row, from the pieces crossing each.
    fn solve(&mut self, outline: &Outline, rule: FillRule, mask: &[u8]) {
        let ([width, height], order, flats) = (outline.size, outline.order, outline.flats);
        let last = height as u32 - 1;
        let mut next = 0;
        let mut marks = 0;
        self.active.clear();
        // The horizontal edges by height; each contour keeps its own in order.
        self.levels.clear();
        self.levels
            .extend((0..flats.len() as u32).filter(|&at| flats[at as usize].top.fract() != 0.0));
        self.levels
            .sort_unstable_by(|&a, &b| flats[a as usize].top.total_cmp(&flats[b as usize].top));
        let mut flats_at = 0;
        while let Some(&[row, _]) = self.marks.get(marks) {
            let (top, bottom) = (row as f32, ((row + 1) as f32).min(height as f32));
            while next < order.len() && (order[next].y.max(0.0) as u32).min(last) <= row {
                self.active.push(order[next]);
                next += 1;
            }
            self.active.retain(|edge| edge.bottom > top);
            self.pieces.clear();
            self.pieces.extend(self.active.iter().filter_map(|edge| {
                let (y, below) = (edge.y.max(top), edge.bottom.min(bottom));
                (below > y).then(|| edge.piece([y, below], [u32::MAX; 2]))
            }));
            while flats_at < self.levels.len() && flats[self.levels[flats_at] as usize].top < top {
                flats_at += 1;
            }
            self.pieces.extend(
                self.levels[flats_at..]
                    .iter()
                    .map(|&at| flats[at as usize])
                    .take_while(|flat| flat.top < bottom),
            );
            let span = [f64::from(top), f64::from(bottom)];
            while let Some(&[_, cell]) = self.marks.get(marks).filter(|mark| mark[0] == row) {
                marks += 1;
                #[cfg(test)]
                {
                    self.solved += 1;
                }
                if let Some(share) = crossings::exact(&self.pieces, f64::from(cell), span, rule, &mut self.scratch) {
                    let at = row as usize * width + cell as usize;
                    self.exact.push((at, (share * 255.0 + 0.5) as u8, mask[at]));
                }
            }
        }
    }

    /// Marks the cells `a` and `b` both pass through, row by row.
    fn mark(marks: &mut Vec<[u32; 2]>, a: &Piece, b: &Piece, [width, height]: [usize; 2]) {
        let rows = |piece: &Piece| {
            let first = (piece.top.max(0.0) as usize).min(height - 1);
            [
                first,
                ((piece.bottom.ceil() as usize).saturating_sub(1)).clamp(first, height - 1),
            ]
        };
        let ([a0, a1], [b0, b1]) = (rows(a), rows(b));
        for row in a0.max(b0)..=a1.min(b1) {
            let within = |piece: &Piece| {
                if piece.horizontal() {
                    return *piece;
                }
                let (top, bottom) = (piece.top.max(row as f32), piece.bottom.min((row + 1) as f32));
                Piece {
                    xa: piece.xa + (top - piece.top) * piece.slope,
                    xb: piece.xa + (bottom - piece.top) * piece.slope,
                    top,
                    bottom,
                    ..*piece
                }
            };
            let ([c0, c1], [d0, d1]) = (within(a).cells(width), within(b).cells(width));
            marks.extend((c0.max(d0)..=c1.min(d1)).map(|cell| [row as u32, cell]));
        }
    }
}
