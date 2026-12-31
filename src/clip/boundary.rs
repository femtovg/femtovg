//! An outline's edges reduced to those that bound what its fill rule fills.
//!
//! Folding a pixel's mean winding is exact wherever the pixel holds only windings 0 and
//! `±1`. An outline whose contours cross, nest the same way round or lie apart wound
//! against each other holds others (#431). Swept top to bottom, each edge is given, over
//! the heights where its neighbours keep their order, what the fill changes by across it:
//! 1, -1 or nothing. At every height those add up to nothing whatever order the edges are
//! found in, so a misjudged tie moves a boundary by the tie's width and never leaks along
//! a row.

use crate::FillRule;
use std::cell::Cell;

/// Under each fill rule, the size in pixels at which a path's outline was last found to hold
/// no windings but 0 and one of 1 and -1. A path that moves or shrinks makes its masks for
/// nothing more. One that grows is flattened finer and shows crossings too small to tell
/// before, so it is swept again at every quarter more: once in some thirty frames of a zoom.
#[derive(Clone, Debug, Default)]
pub(crate) struct Folds(Cell<[[f32; 2]; 2]>);

impl Folds {
    fn known(&self, rule: FillRule, size: [f32; 2]) -> bool {
        let found = self.0.get()[usize::from(rule == FillRule::EvenOdd)];
        size[0] <= found[0] * 1.25 && size[1] <= found[1] * 1.25
    }

    fn learn(&self, rule: FillRule, size: [f32; 2]) {
        let mut found = self.0.get();
        found[usize::from(rule == FillRule::EvenOdd)] = size;
        self.0.set(found);
    }
}

/// The width and height of what `edges` span.
fn size(edges: &[[f32; 4]]) -> [f32; 2] {
    let none = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    let [left, top, right, bottom] = edges
        .iter()
        .fold(none, |[left, top, right, bottom], &[x0, y0, x1, y1]| {
            [
                left.min(x0).min(x1),
                top.min(y0).min(y1),
                right.max(x0).max(x1),
                bottom.max(y0).max(y1),
            ]
        });
    [right - left, bottom - top]
}

/// Edges `first..end` of an outline that go on from one another one way, down or up.
#[derive(Clone, Copy, Debug)]
struct Run {
    first: u32,
    end: u32,
    /// 1 down, -1 up.
    down: i32,
    left: f32,
    right: f32,
}

/// A run the sweep is on, at one of its edges.
#[derive(Clone, Copy, Debug)]
struct Live {
    /// The edge from its top to its bottom.
    x: f32,
    y: f32,
    end: f32,
    bottom: f32,
    slope: f32,
    /// Its place in the outline, and that of the run's lowest.
    place: u32,
    last: u32,
    down: i32,
    /// What the fill changes by across it since `since`.
    step: i32,
    since: f32,
    /// Its x at the two ends of the band being ordered.
    ends: [f32; 2],
}

impl Live {
    fn new(run: &Run, outline: &[[f32; 4]]) -> Self {
        let (place, last) = if run.down > 0 {
            (run.first, run.end - 1)
        } else {
            (run.end - 1, run.first)
        };
        let mut live = Self {
            x: 0.0,
            y: 0.0,
            end: 0.0,
            bottom: 0.0,
            slope: 0.0,
            place,
            last,
            down: run.down,
            step: 0,
            since: 0.0,
            ends: [0.0; 2],
        };
        live.read(outline);
        live
    }

    fn read(&mut self, outline: &[[f32; 4]]) {
        let [x0, y0, x1, y1] = outline[self.place as usize];
        [self.x, self.y, self.end, self.bottom] = if self.down > 0 {
            [x0, y0, x1, y1]
        } else {
            [x1, y1, x0, y0]
        };
        self.slope = (self.end - self.x) / (self.bottom - self.y);
        self.since = self.y;
    }

    /// Goes on to the run's next edge down, if there is one.
    fn go_on(&mut self, outline: &[[f32; 4]]) -> bool {
        let on = self.place != self.last;
        if on {
            self.place = self.place.wrapping_add_signed(self.down);
            self.read(outline);
        }
        on
    }

    fn at(&self, y: f32) -> f32 {
        if y == self.bottom {
            self.end
        } else {
            self.x + (y - self.y) * self.slope
        }
    }

    /// Whether `other`, right of it now, stays there for as long as both go on.
    fn stays_left_of(&self, other: &Self) -> bool {
        let bottom = self.bottom.min(other.bottom);
        self.at(bottom) <= other.at(bottom)
    }

    /// Adds what it bounds of the fill from `since` to `to`.
    fn emit(&self, to: f32, out: &mut Vec<[f32; 4]>) {
        if self.step != 0 && to > self.since {
            let (x0, x1) = (self.at(self.since), self.at(to));
            out.push(if self.step > 0 {
                [x0, self.since, x1, to]
            } else {
                [x1, to, x0, self.since]
            });
        }
    }
}

/// What reducing outlines reuses from one to the next.
#[derive(Default, Debug)]
pub(crate) struct Boundary {
    runs: Vec<Run>,
    /// A part's runs by their tops: the top as an ordered integer above the run's place.
    order: Vec<u64>,
    live: Vec<Live>,
    turns: Vec<f32>,
    out: Vec<[f32; 4]>,
}

/// The most edges looked at for each edge of the outline: past it the outline is left
/// as it is, folded by its mean winding.
const WORK: usize = 64;

/// The edges that a small outline may put in order past that: all of a knot's strokes cross.
const KNOT: usize = 1 << 14;

/// What a sweep may still do.
struct Work {
    looks: usize,
    swaps: usize,
}

/// What a sweep finds an outline to be.
enum Outline {
    /// Its windings are 0 and one of 1 and -1.
    Folds,
    /// They are not: its boundary is what was left of it.
    Bounded,
    /// Its edges cross too often to go through them all, or do not close.
    Unknown,
}

/// `value` as an integer that orders as it does, above the `index` of a run.
fn key(value: f32, index: u32) -> u64 {
    // Floats order as their bits do, the negative ones backwards.
    let bits = value.to_bits();
    let ordered = if bits >> 31 == 0 { bits | 1 << 31 } else { !bits };
    u64::from(ordered) << 32 | u64::from(index)
}

impl Boundary {
    /// Reduces `edges`, the closed outline from `first` on, each `[x0, y0, x1, y1]` and none
    /// horizontal, unless its path's `folds` tell that it needs none. Returns the rule their sum
    /// folds by.
    pub(crate) fn reduce(
        &mut self,
        edges: &mut Vec<[f32; 4]>,
        first: usize,
        rule: FillRule,
        folds: Option<&Folds>,
    ) -> FillRule {
        let folds = folds.map(|folds| (folds, size(&edges[first..])));
        if folds.is_some_and(|(folds, size)| folds.known(rule, size)) {
            return rule;
        }
        match self.sweep(&edges[first..], rule) {
            Outline::Bounded => {
                edges.truncate(first);
                edges.append(&mut self.out);
                // The windings left are 0 and 1.
                FillRule::NonZero
            }
            Outline::Folds => {
                if let Some((folds, size)) = folds {
                    folds.learn(rule, size);
                }
                rule
            }
            Outline::Unknown => rule,
        }
    }

    /// Leaves the edges that bound what `outline` fills in `out`. Where no edge spans an x and
    /// those left of it go down as far as up, the outline is closed on either side, and each
    /// is swept by itself: a line of text costs what its glyphs do, not every glyph's edges
    /// at each glyph's points.
    fn sweep(&mut self, outline: &[[f32; 4]], rule: FillRule) -> Outline {
        let mut runs = std::mem::take(&mut self.runs);
        runs.clear();
        let mut to = [f32::NAN; 2];
        for (at, &[x0, y0, x1, y1]) in (0u32..).zip(outline) {
            let down = if y0 < y1 { 1 } else { -1 };
            match runs.last_mut() {
                Some(run) if to == [x0, y0] && run.down == down => {
                    run.end = at + 1;
                    run.left = run.left.min(x1);
                    run.right = run.right.max(x1);
                }
                _ => runs.push(Run {
                    first: at,
                    end: at + 1,
                    down,
                    left: x0.min(x1),
                    right: x0.max(x1),
                }),
            }
            to = [x1, y1];
        }
        runs.sort_unstable_by(|a, b| a.left.total_cmp(&b.left));
        let mut work = Work {
            looks: WORK * outline.len(),
            swaps: WORK * outline.len() + KNOT,
        };
        let mut swept = self.sweep_parts(outline, &runs, rule, true, &mut work);
        if swept.is_none() {
            // Two parts that only add up to closed ones: a horizontal edge joins them.
            swept = self.sweep_parts(outline, &runs, rule, false, &mut work);
        }
        self.runs = runs;
        match swept {
            Some([lowest, highest]) if highest - lowest <= 1 => Outline::Folds,
            Some(_) => Outline::Bounded,
            None => Outline::Unknown,
        }
    }

    /// Sweeps the parts of `outline`, its `runs` by their left ends, or all of it as one.
    /// Returns the least and the greatest winding; `None` if a part does not close or `work`
    /// is used up.
    fn sweep_parts(
        &mut self,
        outline: &[[f32; 4]],
        runs: &[Run],
        rule: FillRule,
        split: bool,
        work: &mut Work,
    ) -> Option<[i32; 2]> {
        self.out.clear();
        let mut windings = [0; 2];
        let (mut from, mut right, mut fall) = (0, f32::NEG_INFINITY, 0.0);
        for (at, run) in runs.iter().enumerate() {
            if split && fall == 0.0 && run.left > right && at > from {
                self.sweep_part(outline, &runs[from..at], rule, &mut windings, work)?;
                from = at;
            }
            right = right.max(run.right);
            // Exact: each y is taken off again by the run that goes on from it.
            fall += f64::from(outline[run.end as usize - 1][3]) - f64::from(outline[run.first as usize][1]);
        }
        self.sweep_part(outline, &runs[from..], rule, &mut windings, work)?;
        Some(windings)
    }

    /// Sweeps the edges of `outline` in the runs of `part`, a closed outline of their own, and
    /// widens the range of `windings` by theirs. `None` if they do not close at some
    /// height, or once `work` is used up.
    fn sweep_part(
        &mut self,
        outline: &[[f32; 4]],
        part: &[Run],
        rule: FillRule,
        [lowest, highest]: &mut [i32; 2],
        work: &mut Work,
    ) -> Option<()> {
        let Self {
            order,
            live,
            turns,
            out,
            ..
        } = self;
        order.clear();
        live.clear();
        order.extend((0u32..).zip(part).map(|(at, run)| {
            let top = if run.down > 0 {
                outline[run.first as usize][1]
            } else {
                outline[run.end as usize - 1][3]
            };
            key(top, at)
        }));
        order.sort_unstable();
        let start = |at: usize| order.get(at).map(|&key| Live::new(&part[key as u32 as usize], outline));
        let fill = |winding: i32| match rule {
            FillRule::NonZero => i32::from(winding != 0),
            FillRule::EvenOdd => winding & 1,
        };
        let mut next = 0;
        let mut starting = start(0);
        let mut top = starting.map_or(f32::INFINITY, |edge| edge.y);
        // Whether the live edges are in order and none passes the next before one of the two
        // ends: where runs only go on, no more than the edges they go on to is looked at then.
        let mut settled = false;
        while top < f32::INFINITY {
            // An edge that ends here gives way to its run's next; runs that end leave, and
            // those that start here join.
            let mut bottom = f32::INFINITY;
            let mut at = 0;
            while at < live.len() {
                let edge = &mut live[at];
                if edge.bottom <= top {
                    edge.emit(edge.bottom, out);
                    if !edge.go_on(outline) {
                        // Out of order until they are put in order below.
                        live.swap_remove(at);
                        settled = false;
                        continue;
                    }
                    settled = settled
                        && (at == 0 || live[at - 1].stays_left_of(&live[at]))
                        && (at + 1 == live.len() || live[at].stays_left_of(&live[at + 1]));
                }
                bottom = bottom.min(live[at].bottom);
                at += 1;
            }
            while let Some(edge) = starting.filter(|edge| edge.y == top) {
                bottom = bottom.min(edge.bottom);
                live.push(edge);
                next += 1;
                starting = start(next);
                settled = false;
            }
            bottom = starting.map_or(bottom, |edge| bottom.min(edge.y));
            if work.looks < live.len() {
                return None;
            }
            work.looks -= live.len();
            if settled || live.is_empty() {
                top = bottom;
                continue;
            }
            for edge in live.iter_mut() {
                edge.ends = [edge.at(top), edge.at(bottom)];
            }
            // In order at the band's top; an edge that must pass another to be in
            // order at its bottom crosses it in between.
            insert(
                live,
                &mut work.swaps,
                |a, b| (a.ends[0], a.ends[1]) < (b.ends[0], b.ends[1]),
                |_, _| {},
            )?;
            turns.clear();
            insert(
                live,
                &mut work.swaps,
                |a, b| a.ends[1] < b.ends[1],
                |a, b| {
                    let gaps = [b.ends[0] - a.ends[0], a.ends[1] - b.ends[1]];
                    turns.push(top + (bottom - top) * (gaps[0] / (gaps[0] + gaps[1])));
                },
            )?;
            if !turns.is_empty() {
                turns.retain(|&y| y > top && y < bottom);
                turns.sort_unstable_by(f32::total_cmp);
                turns.dedup();
                if work.looks < turns.len() * live.len() {
                    return None;
                }
                work.looks -= turns.len() * live.len();
            }
            let mut from = top;
            for turn in 0..=turns.len() {
                let to = turns.get(turn).copied().unwrap_or(bottom);
                if !turns.is_empty() {
                    let middle = 0.5 * (from + to);
                    for edge in live.iter_mut() {
                        edge.ends[0] = edge.at(middle);
                    }
                    insert(live, &mut work.swaps, |a, b| a.ends[0] < b.ends[0], |_, _| {})?;
                }
                let mut winding = 0;
                for edge in live.iter_mut() {
                    let filled = fill(winding);
                    winding += edge.down;
                    let step = fill(winding) - filled;
                    *lowest = winding.min(*lowest);
                    *highest = winding.max(*highest);
                    if step != edge.step {
                        edge.emit(from, out);
                        edge.step = step;
                        edge.since = from;
                    }
                }
                if winding != 0 {
                    return None;
                }
                from = to;
            }
            settled = live.windows(2).all(|two| two[0].stays_left_of(&two[1]));
            top = bottom;
        }
        Some(())
    }
}

/// Sorts what is nearly in order, telling `passed` each pair taken out of it. `None` once
/// `swaps` is used up: strokes that all cross are as many pairs as their number squared.
fn insert(
    live: &mut [Live],
    swaps: &mut usize,
    before: impl Fn(&Live, &Live) -> bool,
    mut passed: impl FnMut(&Live, &Live),
) -> Option<()> {
    for i in 1..live.len() {
        let mut at = i;
        while at > 0 && before(&live[at], &live[at - 1]) {
            *swaps = swaps.checked_sub(1)?;
            passed(&live[at - 1], &live[at]);
            live.swap(at - 1, at);
            at -= 1;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::{coverage::SUBPIXELS, Coverage};

    fn edges_of(contours: &[&[[f32; 2]]]) -> Vec<[f32; 4]> {
        let mut edges = Vec::new();
        for contour in contours {
            let ends = contour.iter().zip(contour.iter().cycle().skip(1));
            edges.extend(
                ends.map(|(a, b)| [a[0], a[1], b[0], b[1]])
                    .filter(|edge| edge[1] != edge[3]),
            );
        }
        edges
    }

    /// The outline's mask as clips and thin fills make it.
    fn rasterized(size: [usize; 2], contours: &[&[[f32; 2]]], rule: FillRule) -> Vec<u8> {
        let mut edges = edges_of(contours);
        let rule = Boundary::default().reduce(&mut edges, 0, rule, None);
        let mut coverage = Coverage::new(size[0], size[1]);
        for &[x0, y0, x1, y1] in &edges {
            coverage.edge([x0, y0], [x1, y1]);
        }
        let mut mask = vec![0; size[0] * size[1]];
        coverage.resolve(rule, &mut mask);
        mask
    }

    /// The share of each pixel of a `size` mask that `contours` cover by
    /// `rule`, measured apart from the rasterizer: along the middle of 256
    /// lines a pixel, where the edges cross each line and which spans
    /// between those crossings the rule fills.
    fn scanned(size: [usize; 2], contours: &[&[[f32; 2]]], rule: FillRule) -> Vec<f64> {
        const LINES: usize = 256;
        let [width, height] = size;
        let mut shares = vec![0.0; width * height];
        let mut crossings: Vec<(f64, f64)> = Vec::new();
        for line in 0..height * LINES {
            let y = (line as f64 + 0.5) / LINES as f64;
            crossings.clear();
            for contour in contours {
                for (index, a) in contour.iter().enumerate() {
                    let b = contour[(index + 1) % contour.len()];
                    let (a, b) = ([f64::from(a[0]), f64::from(a[1])], [f64::from(b[0]), f64::from(b[1])]);
                    let (upper, lower, down) = if a[1] < b[1] { (a, b, 1.0) } else { (b, a, -1.0) };
                    if upper[1] <= y && y < lower[1] {
                        let x = upper[0] + (y - upper[1]) * (lower[0] - upper[0]) / (lower[1] - upper[1]);
                        crossings.push((x, down));
                    }
                }
            }
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding: f64 = 0.0;
            let row = line / LINES;
            for pair in crossings.windows(2) {
                winding += pair[0].1;
                let filled = match rule {
                    FillRule::NonZero => winding != 0.0,
                    FillRule::EvenOdd => winding.abs() % 2.0 == 1.0,
                };
                if !filled {
                    continue;
                }
                let (from, to) = (pair[0].0.max(0.0), pair[1].0.min(width as f64));
                let mut x = from;
                while x < to {
                    let cell = x.floor() as usize;
                    let end = to.min(cell as f64 + 1.0);
                    shares[row * width + cell] += (end - x) / LINES as f64;
                    x = end;
                }
            }
        }
        shares
    }

    /// Asserts every pixel of `contours`' mask is within `levels` of 255 of
    /// the share `scanned` measures, under both rules, and returns the worst.
    fn assert_exact(size: [usize; 2], contours: &[&[[f32; 2]]], levels: f64, what: &str) -> f64 {
        let mut worst: f64 = 0.0;
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            let mask = rasterized(size, contours, rule);
            let shares = scanned(size, contours, rule);
            for (index, (&got, &share)) in mask.iter().zip(&shares).enumerate() {
                let off = (f64::from(got) - share * 255.0).abs();
                worst = worst.max(off);
                assert!(
                    off <= levels,
                    "{what}, {rule:?}, pixel ({}, {}): {got} for {:.1}",
                    index % size[0],
                    index / size[0],
                    share * 255.0
                );
            }
        }
        worst
    }

    /// The repro of #431: an even-odd pentagram at 1.25x, whose inner
    /// vertices hold windings 0, 1 and 2 in one pixel. Folding the mean
    /// made pixel (148, 93) 155/255 where the area is 95.
    #[test]
    fn a_pentagram_covers_its_area_where_its_edges_cross() {
        let star: Vec<[f32; 2]> = [
            [100.0, 15.0],
            [150.0, 175.0],
            [20.0, 75.0],
            [180.0, 75.0],
            [50.0, 175.0],
        ]
        .iter()
        .map(|p| [p[0] * 1.25, p[1] * 1.25])
        .collect();
        let worst = assert_exact([256, 256], &[&star], 1.0, "pentagram at 1.25x");
        assert!(worst > 0.0);
        let mask = rasterized([256, 256], &[&star], FillRule::EvenOdd);
        let share = scanned([256, 256], &[&star], FillRule::EvenOdd)[93 * 256 + 148];
        assert!((f64::from(mask[93 * 256 + 148]) - share * 255.0).abs() <= 1.0);
        assert!((share * 255.0 - 95.0).abs() < 1.0, "{}", share * 255.0);
    }

    /// Bars 0.8 px wide crossed in one path, the second wound against the
    /// first (windings -1, 0 and 1 meet) or with it (0, 1 and 2), at angles
    /// and offsets that put the crossing anywhere in its pixel; and a
    /// contour drawn twice, whose edge is a step of two.
    #[test]
    fn crossed_and_doubled_edges_cover_their_area() {
        for step in 0..24 {
            let (offset, turn) = (step as f32 * 0.137, step as f32 * 0.31);
            let (sin, cos) = turn.sin_cos();
            let bar = |length: f32, along: f32| -> Vec<[f32; 2]> {
                [[-length, -0.4], [length, -0.4], [length, 0.4], [-length, 0.4]]
                    .iter()
                    .map(|&[x, y]| {
                        let (x, y) = (x * along.cos() - y * along.sin(), x * along.sin() + y * along.cos());
                        [8.0 + offset + x * cos - y * sin, 8.3 + offset * 0.7 + x * sin + y * cos]
                    })
                    .collect()
            };
            let first = bar(6.0, 0.0);
            let second = bar(6.0, 1.1);
            let against: Vec<[f32; 2]> = second.iter().rev().copied().collect();
            assert_exact(
                [20, 20],
                &[&first, &second],
                1.0,
                &format!("bars wound alike, step {step}"),
            );
            assert_exact(
                [20, 20],
                &[&first, &against],
                1.0,
                &format!("bars wound apart, step {step}"),
            );
            assert_exact([20, 20], &[&first, &first], 1.0, &format!("a bar twice, step {step}"));
        }
    }

    /// Random self-crossing polygons of a few points, from fixed seeds:
    /// every pixel within a level of its area under both rules.
    #[test]
    fn random_self_crossing_polygons_cover_their_area() {
        let mut state: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 40) as f32 / (1u64 << 24) as f32
        };
        // FEMTOVG_FUZZ_CASES runs more than the 300 CI runs.
        let cases = std::env::var("FEMTOVG_FUZZ_CASES")
            .ok()
            .and_then(|cases| cases.parse().ok())
            .unwrap_or(300);
        for case in 0..cases {
            let points = 3 + (next() * 8.0) as usize;
            let scale = if case % 3 == 0 { 3.0 } else { 14.0 };
            let polygon: Vec<[f32; 2]> = (0..points)
                .map(|_| {
                    let [x, y] = [1.0 + next() * scale, 1.0 + next() * scale];
                    [(x * SUBPIXELS).round() / SUBPIXELS, (y * SUBPIXELS).round() / SUBPIXELS]
                })
                .collect();
            assert_exact([16, 16], &[&polygon], 1.0, &format!("case {case}: {polygon:?}"));
        }
    }

    /// Random outlines of other kinds, from fixed seeds: smooth closed
    /// curves of many points, thin sinuous ones, staircases of horizontal and
    /// vertical edges, several contours either way round, and points on a
    /// coarse grid so that they coincide.
    #[test]
    fn random_curves_stairs_and_contours_cover_their_area() {
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 40) as f32 / (1u64 << 24) as f32
        };
        let quantize = |v: f32| (v * SUBPIXELS).round() / SUBPIXELS;
        let cases = std::env::var("FEMTOVG_FUZZ_CASES")
            .ok()
            .and_then(|cases| cases.parse().ok())
            .unwrap_or(300);
        for case in 0..cases {
            let mut contours: Vec<Vec<[f32; 2]>> = Vec::new();
            let kinds = 1 + (next() * 3.0) as usize;
            for _ in 0..kinds {
                let kind = (next() * 4.0) as usize;
                let (cx, cy) = (3.0 + next() * 10.0, 3.0 + next() * 10.0);
                let way = if next() < 0.5 { 1.0 } else { -1.0 };
                let contour: Vec<[f32; 2]> = match kind {
                    // A smooth closed curve, its radius wobbling.
                    0 | 1 => {
                        let points = 24 + (next() * 72.0) as usize;
                        let (radius, wobble, lobes) = (
                            1.0 + next() * 6.0,
                            next() * if kind == 1 { 0.9 } else { 0.4 },
                            1 + (next() * 5.0) as usize,
                        );
                        let phase = next() * 6.28;
                        (0..points)
                            .map(|index| {
                                let angle = way * index as f32 * std::f32::consts::TAU / points as f32;
                                let r = radius * (1.0 + wobble * (lobes as f32 * angle + phase).sin());
                                [quantize(cx + r * angle.cos()), quantize(cy + 0.7 * r * angle.sin())]
                            })
                            .collect()
                    }
                    // A staircase of horizontal and vertical edges.
                    2 => {
                        let steps = 2 + (next() * 6.0) as usize;
                        let mut points = Vec::new();
                        let (mut x, mut y) = (cx - 3.0, cy - 3.0);
                        for _ in 0..steps {
                            x = quantize(x + 0.3 + next() * 1.2);
                            points.push([x, y]);
                            y = quantize(y + 0.3 + next() * 1.2);
                            points.push([x, y]);
                        }
                        points.push([quantize(cx - 3.0), y]);
                        if way < 0.0 {
                            points.reverse();
                        }
                        points
                    }
                    // Points on a grid of quarter pixels.
                    _ => (0..3 + (next() * 7.0) as usize)
                        .map(|_| [(1.0 + next() * 14.0) * 4.0, (1.0 + next() * 14.0) * 4.0])
                        .map(|[x, y]: [f32; 2]| [x.round() / 4.0, y.round() / 4.0])
                        .collect(),
                };
                contours.push(contour);
            }
            let refs: Vec<&[[f32; 2]]> = contours.iter().map(Vec::as_slice).collect();
            assert_exact([16, 16], &refs, 1.0, &format!("case {case}: {contours:?}"));
        }
    }

    /// A ring, whose hole is wound against it, folds as it is: its edges are left alone,
    /// and its path is asked once under each rule until it changes. Two circles wound
    /// alike do not: the inner one bounds nothing under the nonzero rule.
    #[test]
    fn an_outline_that_folds_is_left_alone_and_told_once() {
        let circle = |radius: f32, turn: f32| -> Vec<[f32; 2]> {
            (0..64)
                .map(|index| {
                    let angle = turn * index as f32 * std::f32::consts::TAU / 64.0;
                    [16.3 + radius * angle.cos(), 16.6 + radius * angle.sin()]
                })
                .collect()
        };
        let (outer, hole, inner) = (circle(12.0, 1.0), circle(11.4, -1.0), circle(11.4, 1.0));
        let mut boundary = Boundary::default();
        let folds = Folds::default();
        let ring = edges_of(&[&outer, &hole]);
        let mut edges = ring.clone();
        assert_eq!(
            boundary.reduce(&mut edges, 0, FillRule::EvenOdd, Some(&folds)),
            FillRule::EvenOdd
        );
        assert_eq!(edges, ring);
        let asked = size(&ring);
        assert!(folds.known(FillRule::EvenOdd, asked) && !folds.known(FillRule::NonZero, asked));
        let grown = [asked[0], asked[1] * 1.3];
        assert!(!folds.known(FillRule::EvenOdd, grown), "taller by more than a quarter");

        let mut edges = edges_of(&[&outer, &inner]);
        let folds = Folds::default();
        assert_eq!(
            boundary.reduce(&mut edges, 0, FillRule::NonZero, Some(&folds)),
            FillRule::NonZero
        );
        assert_eq!(
            edges.len(),
            edges_of(&[&outer]).len(),
            "only the outer circle bounds the fill"
        );
        assert!(!folds.known(FillRule::NonZero, [1.0; 2]));
        assert_exact([34, 34], &[&outer, &inner], 1.0, "circles wound alike");

        let mut path = crate::Path::new();
        path.rect(0.0, 0.0, 8.0, 8.0);
        path.folds.learn(FillRule::NonZero, [8.0; 2]);
        path.rect(2.0, 2.0, 8.0, 8.0);
        assert!(!path.folds.known(FillRule::NonZero, [8.0; 2]), "another outline");
    }

    /// What a path's mask is does not depend on the sizes it was drawn at before: a path
    /// drawn from a speck up, and one drawn at sizes in any order, come out as a new one
    /// does, but for crossings no wider than its flattening and a quarter's growth hide.
    #[test]
    fn masks_do_not_depend_on_the_sizes_drawn_before() {
        let mut state: u64 = 0x1234_5678_9abc_def1;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 40) as f32 / (1u64 << 24) as f32
        };
        let mask = |path: &crate::Path, scale: f32, rule: FillRule, folds: &Folds| {
            let to_mask = crate::Transform2D([scale, 0.0, 0.0, scale, 1.0, 1.0]);
            let mut edges = Vec::new();
            crate::path::outline_edges(path.verbs(), &to_mask, 0.25, 0.01, |a, b| {
                let [x0, y0, x1, y1] = [a[0], a[1], b[0], b[1]].map(|v| (v * SUBPIXELS).round() / SUBPIXELS);
                if y0 != y1 {
                    edges.push([x0, y0, x1, y1]);
                }
            });
            let rule = Boundary::default().reduce(&mut edges, 0, rule, Some(folds));
            let mut coverage = Coverage::new(44, 44);
            for &[x0, y0, x1, y1] in &edges {
                coverage.edge([x0, y0], [x1, y1]);
            }
            let mut mask = vec![0; 44 * 44];
            coverage.resolve(rule, &mut mask);
            mask
        };
        let mut reswept = 0;
        for case in 0..150 {
            let mut path = crate::Path::new();
            let mut point = || 1.0 + next() * 39.0;
            path.move_to(point(), point());
            for _ in 0..2 + case % 3 {
                path.bezier_to(point(), point(), point(), point(), point(), point());
            }
            path.close();
            for rule in [FillRule::NonZero, FillRule::EvenOdd] {
                let kept = Folds::default();
                let sizes = [0.0005, 0.02, 0.02 + next() * 0.9, 0.02 + next() * 0.9, 1.0];
                for scale in sizes {
                    let speck = kept.known(rule, [1e-3; 2]);
                    let (drawn, new) = (
                        mask(&path, scale, rule, &kept),
                        mask(&path, scale, rule, &Folds::default()),
                    );
                    reswept += usize::from(speck && drawn != mask(&path, scale, rule, &learnt(rule)));
                    let off = drawn.iter().zip(&new).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
                    assert!(off <= 8, "case {case}, {rule:?}, {scale} after {sizes:?}: {off}");
                }
            }
        }
        assert!(
            reswept > 20,
            "{reswept} masks of paths told to fold when smaller needed reducing"
        );
    }

    /// Of an outline told to fold at any size.
    fn learnt(rule: FillRule) -> Folds {
        let folds = Folds::default();
        folds.learn(rule, [f32::INFINITY; 2]);
        folds
    }

    /// Outlines side by side are each swept alone, and one that a horizontal edge joins across
    /// an x no other edge spans is not taken for two - not even where what lies left of there
    /// goes down as far as up, at other heights.
    #[test]
    fn parts_side_by_side_are_told_from_one_outline() {
        let square = |x: f32| [[x, 2.0], [x + 3.3, 2.0], [x + 3.3, 9.5], [x, 9.5]];
        let (a, b, c) = (square(1.2), square(6.4), square(6.4));
        assert_exact([20, 12], &[&a, &b, &c], 1.0, "a square beside two on one another");
        let bracket: Vec<[f32; 2]> = [
            [2.0, 1.0],
            [2.0, 3.0],
            [9.0, 3.0],
            [9.0, 7.0],
            [2.0, 7.0],
            [2.0, 5.0],
            [12.0, 5.0],
            [12.0, 1.0],
        ]
        .to_vec();
        assert_exact([16, 12], &[&bracket], 1.0, "a bracket");
        assert_exact([16, 12], &[&bracket, &bracket], 1.0, "a bracket twice");
    }

    /// Edges after those of another outline, and an outline that crosses itself too often
    /// to sweep, are left as they were.
    #[test]
    fn a_dense_outline_and_the_edges_before_one_are_left_as_they_are() {
        let comb: Vec<[f32; 2]> = (0..400)
            .flat_map(|i| [[i as f32 * 0.1, 0.0], [40.0 - i as f32 * 0.1, 30.0]])
            .collect();
        let before = edges_of(&[&comb]);
        let mut edges = before.clone();
        let mut boundary = Boundary::default();
        assert_eq!(
            boundary.reduce(&mut edges, 0, FillRule::EvenOdd, None),
            FillRule::EvenOdd
        );
        assert_eq!(edges, before);
        // Nor is there room taken for its crossings, half as many as its edges squared.
        let room = boundary.turns.capacity();
        assert!(room <= 2 * (WORK * edges.len() + KNOT), "room for {room}");
        let star = [[1.0, 1.0], [9.0, 9.0], [1.0, 9.0], [9.0, 1.0]];
        let mut edges = before.clone();
        edges.extend(edges_of(&[&star, &star]));
        assert_eq!(
            Boundary::default().reduce(&mut edges, before.len(), FillRule::NonZero, None),
            FillRule::NonZero
        );
        assert_eq!(edges[..before.len()], before);
    }

    /// Many contours inside one another never cross, and still are too many to look at
    /// wherever one of them has a point.
    #[test]
    fn a_deep_nest_of_contours_is_left_as_it_is() {
        let ring = |i: usize| -> Vec<[f32; 2]> {
            let points = (0..64).map(|at| (at as f32 + i as f32 / 400.0) * std::f32::consts::TAU / 64.0);
            let radius = 50.0 + i as f32;
            points
                .map(|turn| [500.0 + radius * turn.cos(), 500.0 + radius * turn.sin()])
                .collect()
        };
        let rings: Vec<_> = (0..400).map(ring).collect();
        let before = edges_of(&rings.iter().map(Vec::as_slice).collect::<Vec<_>>());
        let mut edges = before.clone();
        Boundary::default().reduce(&mut edges, 0, FillRule::NonZero, None);
        assert!(edges == before, "{} edges of {}", edges.len(), before.len());
    }
}
