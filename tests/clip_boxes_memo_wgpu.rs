//! A clip shape's boxes are worked out once and kept for the draws that follow
//! under the same scissor and shape. Two clips can fit one box and stray from
//! it by different amounts - a rounded rect with cubic corners hugs its box, one
//! with quadratic corners strays ten times as far - and how far decides whether
//! a draw at a round corner is held by the clip, so drawn without it. A draw
//! must not be clipped as an earlier clip with the same box would clip it.
#![cfg(feature = "wgpu")]

use femtovg::{renderer::WGPURenderer, Canvas, Color, FillRule, Paint, Path};
use rand::{RngExt, SeedableRng};

mod common;
use common::{headless_device, render_frames, render_rgba};

const W: u32 = 320;
const H: u32 = 240;

/// A rounded rect of radius `r` whose corners are two quadratics each, the
/// control points where the tangents meet: the box `Path::rounded_rect` fits,
/// strayed from by about 0.3 % of the radius instead of 0.03 %.
fn quad_rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Path {
    let k = r * (1.0 - std::f32::consts::FRAC_PI_4.cos());
    let t = r * std::f32::consts::FRAC_PI_8.tan();
    let mut p = Path::new();
    p.move_to(x + r, y);
    p.line_to(x + w - r, y);
    p.quad_to(x + w - r + t, y, x + w - k, y + k);
    p.quad_to(x + w, y + r - t, x + w, y + r);
    p.line_to(x + w, y + h - r);
    p.quad_to(x + w, y + h - r + t, x + w - k, y + h - k);
    p.quad_to(x + w - r + t, y + h, x + w - r, y + h);
    p.line_to(x + r, y + h);
    p.quad_to(x + r - t, y + h, x + k, y + h - k);
    p.quad_to(x, y + h - r + t, x, y + h - r);
    p.line_to(x, y + r);
    p.quad_to(x, y + r - t, x + k, y + k);
    p.quad_to(x + r - t, y, x + r, y);
    p.close();
    p
}

fn cubic_rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Path {
    let mut p = Path::new();
    p.rounded_rect(x, y, w, h, r);
    p
}

fn differing(a: &[u8], b: &[u8]) -> (usize, u8) {
    let mut count = 0;
    let mut most = 0;
    for (p, q) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        let d = p.iter().zip(q).map(|(x, y)| x.abs_diff(*y)).max().unwrap();
        count += usize::from(d > 0);
        most = most.max(d);
    }
    (count, most)
}

fn clipped_fill(canvas: &mut Canvas<WGPURenderer>, clip: &Path, fill: &Path) {
    canvas.save();
    canvas.clip_path(clip, FillRule::NonZero);
    canvas.fill_path(fill, &Paint::color(Color::rgb(0, 0, 160)));
    canvas.restore();
}

/// The fill pokes out of the clip's corners by about 0.15 px: by more than
/// the cubic-cornered clip strays, by less than the quadratic one. Under each
/// clip it is drawn as it is on a fresh canvas, after a fill under the other.
#[test]
fn a_clip_is_not_held_by_the_strays_of_an_earlier_clip_with_its_box() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let (x, y, w, h, r) = (40.0, 30.0, 240.0, 180.0, 60.0);
    let (cubic, quad) = (cubic_rounded_rect(x, y, w, h, r), quad_rounded_rect(x, y, w, h, r));
    let fill = cubic_rounded_rect(x, y, w, h, r - 0.36);
    let fresh = |clip: &Path| render_rgba(&device, &queue, W, H, Color::white(), |c| clipped_fill(c, clip, &fill));
    let (under_cubic, under_quad) = (fresh(&cubic), fresh(&quad));
    assert!(
        differing(&under_cubic, &under_quad).0 > 0,
        "the two clips must hold the fill differently"
    );
    for (first, second, expected) in [(&quad, &cubic, &under_cubic), (&cubic, &quad, &under_quad)] {
        let frames = render_frames(&device, &queue, W, H, Color::white(), 2, |canvas, frame| {
            clipped_fill(canvas, if frame == 0 { first } else { second }, &fill);
        });
        assert_eq!(differing(&frames[1], expected), (0, 0));
    }
}

/// One random step: under a scissor or none, one or two fills of a rounded
/// rect under a clip of one box with cubic or quadratic corners, the radii
/// of the clip and the fill a little apart or the same.
#[derive(Clone, Copy, Debug)]
struct Step {
    quad_corners: bool,
    clip_radius: f32,
    fill_radius: f32,
    scissor: Option<(f32, f32, f32, f32)>,
    fills: usize,
}

fn draw_step(canvas: &mut Canvas<WGPURenderer>, step: Step) {
    let (x, y, w, h) = (40.0, 30.0, 240.0, 180.0);
    let clip = if step.quad_corners {
        quad_rounded_rect(x, y, w, h, step.clip_radius)
    } else {
        cubic_rounded_rect(x, y, w, h, step.clip_radius)
    };
    let fill = cubic_rounded_rect(x, y, w, h, step.fill_radius);
    canvas.save();
    if let Some((sx, sy, sw, sh)) = step.scissor {
        canvas.scissor(sx, sy, sw, sh);
    }
    for _ in 0..step.fills {
        clipped_fill(canvas, &clip, &fill);
    }
    canvas.restore();
}

/// Draw order: each step of a seeded run draws on a canvas that drew the
/// steps before it what it draws on a fresh canvas.
#[test]
fn clipped_draws_do_not_depend_on_earlier_clips() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    for seed in 0..6u64 {
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        let steps: Vec<Step> = (0..10)
            .map(|_| {
                let clip_radius = [40.0, 40.25, 40.5, 60.0][rng.random_range(0..4)];
                Step {
                    quad_corners: rng.random_bool(0.5),
                    clip_radius,
                    fill_radius: clip_radius - [0.0, 0.1, 0.36, 0.6][rng.random_range(0..4)],
                    scissor: rng.random_bool(0.4).then(|| {
                        [
                            (0.0, 0.0, 320.0, 240.0),
                            (20.0, 20.0, 200.0, 150.0),
                            (100.0, 0.0, 220.0, 240.0),
                        ][rng.random_range(0..3)]
                    }),
                    fills: rng.random_range(1..3),
                }
            })
            .collect();
        let in_turn = render_frames(&device, &queue, W, H, Color::white(), steps.len(), |canvas, frame| {
            draw_step(canvas, steps[frame]);
        });
        for (index, (step, pixels)) in steps.iter().zip(&in_turn).enumerate() {
            let fresh = render_rgba(&device, &queue, W, H, Color::white(), |c| draw_step(c, *step));
            assert_eq!(
                differing(pixels, &fresh),
                (0, 0),
                "seed {seed}, step {index}: {step:?} after {:?}",
                &steps[..index]
            );
        }
    }
}
