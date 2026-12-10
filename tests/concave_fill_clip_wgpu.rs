//! Headless GPU regression test: a concave fill stays inside a scissor or
//! rectangular clip path that holds its bounds (#470).
//!
//! A concave fill's fringe runs 1.5 fringe widths inward from each edge, and
//! where the fill is narrower than that it crosses the opposite edge onto
//! pixels past the path's bounds - at a miter, several pixels past. The clip
//! may be dropped only for a draw it holds with that reach.
//!
//! Skips (prints and returns) when no GPU adapter is available.
#![cfg(feature = "wgpu")]

use femtovg::{Color, FillRule, Paint, Path, Solidity};

mod common;
use common::{headless_device, render_rgba};

const W: u32 = 400;
const H: u32 = 200;

/// A frame with a 0.5 px left wall: the hole's fringe crosses it.
fn hole_wall() -> Path {
    let mut path = Path::new();
    path.rect(16.0, 72.0, 104.0, 16.0);
    path.rect(16.5, 76.0, 93.5, 8.0);
    path.solidity(Solidity::Hole);
    path
}

/// A U whose arms taper from 0.5 px to nothing.
fn taper() -> Path {
    let mut path = Path::new();
    path.move_to(16.0, 72.0);
    path.line_to(16.0, 88.0);
    path.line_to(120.0, 88.0);
    path.line_to(120.0, 72.0);
    path.line_to(119.5, 85.0);
    path.line_to(16.5, 85.0);
    path.close();
    path
}

/// A sliver mitered to a point at its left end: its fringe reaches
/// several pixels past the path's bounds.
fn notch() -> Path {
    let mut path = Path::new();
    path.move_to(20.0, 100.0);
    path.line_to(380.0, 100.0);
    path.line_to(380.0, 190.0);
    path.line_to(20.0, 101.0);
    path.line_to(200.0, 190.0);
    path.close();
    path
}

#[derive(Clone, Copy, Debug)]
enum Clip {
    None,
    Scissor,
    ClipPath,
}

/// Fills `path` green on red at device pixel ratio `dpr`, which sets the
/// fringe's width, under `clip` set to `rect`, and returns how many pixels
/// outside `rect` turned green, and the greenest.
fn outside(path: &Path, rect: [f32; 4], clip: Clip, dpr: f32) -> Option<(usize, u8)> {
    let (device, queue) = headless_device()?;
    let out = render_rgba(&device, &queue, W, H, Color::rgba(255, 0, 0, 255), |canvas| {
        canvas.set_size(W, H, dpr);
        let [x, y, w, h] = rect;
        match clip {
            Clip::None => {}
            Clip::Scissor => canvas.scissor(x, y, w, h),
            Clip::ClipPath => {
                let mut shape = Path::new();
                shape.rect(x, y, w, h);
                canvas.clip_path(&shape, FillRule::NonZero);
            }
        }
        canvas.fill_path(path, &Paint::color(Color::rgba(0, 255, 0, 255)));
    });
    let [x, y, w, h] = rect;
    let (x0, x1, y0, y1) = (x.floor(), (x + w).ceil(), y.floor(), (y + h).ceil());
    let (mut count, mut peak) = (0, 0);
    for py in 0..H {
        for px in 0..W {
            let (fx, fy) = (px as f32, py as f32);
            if (x0..x1).contains(&fx) && (y0..y1).contains(&fy) {
                continue;
            }
            let green = out[((py * W + px) * 4 + 1) as usize];
            if green > 0 {
                count += 1;
                peak = peak.max(green);
            }
        }
    }
    Some((count, peak))
}

#[test]
fn concave_fill_stays_inside_clip_holding_its_bounds() {
    let cases = [
        ("hole wall", hole_wall(), [16.0, 16.0, 104.0, 72.0], 1.0),
        ("taper", taper(), [16.0, 16.0, 104.0, 72.0], 1.0),
        ("taper", taper(), [16.0, 16.0, 104.0, 72.0], 2.0),
        // Bounds 20..380 x 100..190; the clip 2 px out on every side.
        ("notch", notch(), [18.0, 98.0, 364.0, 94.0], 1.0),
        ("notch", notch(), [18.0, 98.0, 364.0, 94.0], 2.0),
    ];
    for (name, path, rect, dpr) in cases {
        let Some(unclipped) = outside(&path, rect, Clip::None, dpr) else {
            eprintln!("no GPU adapter; skipping");
            return;
        };
        // The fringe must reach past the clip for the case to test anything.
        assert!(unclipped.0 > 0, "{name} at DPR {dpr}: no ink past the clip without it");
        for clip in [Clip::Scissor, Clip::ClipPath] {
            let leaked = outside(&path, rect, clip, dpr).unwrap();
            assert_eq!(
                leaked,
                (0, 0),
                "{name} at DPR {dpr} under {clip:?}: (pixels, peak green) past the clip"
            );
        }
    }
}
