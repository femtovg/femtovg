//! A rounded clip holds a draw - draws it without its coverage - when the
//! draw stays within its box grown at the corners by how far the clip's
//! outline strays from that box. Nested clips leave one box and one such
//! distance. A rounded rect with cubic corners strays about 0.03 % of its
//! radius from its box, one with quadratic corners ten times as far, so two
//! clips of one box held a fill at the corners as the looser of the two
//! would, and a clip inside a looser one took the looser one's distance:
//! what the pair drew had more ink than the stricter clip alone draws.
#![cfg(feature = "wgpu")]

use femtovg::{renderer::WGPURenderer, Canvas, Color, FillRule, Paint, Path};

mod common;
use common::{headless_device, render_rgba};

const W: u32 = 320;
const H: u32 = 240;
const R: f32 = 60.0;

/// A rounded rect whose corners are two quadratics each, the control points
/// where the tangents meet: the box `Path::rounded_rect` fits.
fn quad_rounded_rect(x: f32, y: f32, w: f32, h: f32) -> Path {
    let r = R;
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

/// Fills `fill` under `clips`, nested in turn.
fn clipped(device: &wgpu::Device, queue: &wgpu::Queue, clips: &[&Path], fill: &Path) -> Vec<u8> {
    render_rgba(
        device,
        queue,
        W,
        H,
        Color::white(),
        |canvas: &mut Canvas<WGPURenderer>| {
            canvas.save();
            for clip in clips {
                canvas.clip_path(clip, FillRule::NonZero);
            }
            canvas.fill_path(fill, &Paint::color(Color::rgb(0, 0, 160)));
            canvas.restore();
        },
    )
}

fn differing(a: &[u8], b: &[u8]) -> usize {
    a.chunks_exact(4).zip(b.chunks_exact(4)).filter(|(p, q)| p != q).count()
}

/// The fill is the clip's rect with corners 0.3 px tighter: at 45 degrees it
/// pokes out of the box by 0.12 px, more than the cubic outline strays, less
/// than the quadratic one. Under each pair it is drawn as under the stricter
/// clip alone, which clips it.
#[test]
fn nested_clips_hold_a_draw_no_further_than_the_stricter_clip() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let (x, y, w, h) = (40.0, 30.0, 240.0, 180.0);
    let fill = cubic_rounded_rect(x, y, w, h, R - 0.3);
    let (cubic, quad) = (cubic_rounded_rect(x, y, w, h, R), quad_rounded_rect(x, y, w, h));
    let alone = clipped(&device, &queue, &[&cubic], &fill);
    assert_ne!(
        differing(&alone, &clipped(&device, &queue, &[&quad], &fill)),
        0,
        "the quadratic clip alone must hold the fill"
    );
    let around = [
        ("the same box", quad_rounded_rect(x, y, w, h)),
        (
            "a larger box about the same centre",
            quad_rounded_rect(x - 20.0, y - 20.0, w + 40.0, h + 40.0),
        ),
        (
            "a larger box off centre",
            quad_rounded_rect(x - 10.0, y - 25.0, w + 30.0, h + 40.0),
        ),
    ];
    let moved: Vec<_> = around
        .iter()
        .map(|(name, outer)| {
            (
                *name,
                differing(&clipped(&device, &queue, &[outer, &cubic], &fill), &alone),
            )
        })
        .collect();
    assert!(
        moved.iter().all(|(_, n)| *n == 0),
        "pixels moved against the cubic clip alone: {moved:?}"
    );
    // The other way round each pair already drew as the cubic clip alone.
    assert_eq!(differing(&clipped(&device, &queue, &[&cubic, &quad], &fill), &alone), 0);
}

/// A looser clip inside a stricter one's larger box is held by its own
/// outline: the pair draws as the inner clip alone, so the distance a pair
/// takes is the inner clip's, not the smaller of the two.
#[test]
fn a_clip_inside_another_is_held_by_its_own_outline() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let (x, y, w, h) = (40.0, 30.0, 240.0, 180.0);
    let fill = cubic_rounded_rect(x, y, w, h, R - 0.3);
    let quad = quad_rounded_rect(x, y, w, h);
    let outer = cubic_rounded_rect(x - 20.0, y - 20.0, w + 40.0, h + 40.0, R);
    let alone = clipped(&device, &queue, &[&quad], &fill);
    assert_eq!(differing(&clipped(&device, &queue, &[&outer, &quad], &fill), &alone), 0);
}

/// Two clips whose boxes overlap leave a box with the corners of both: here
/// the left two of a quadratic-cornered clip, the right two of a cubic one.
/// Each corner holds a draw as far as its own clip's outline strays. A fill
/// that pokes out at every corner is clipped, as under a cubic clip of that
/// box alone; one that pokes out only at the quadratic corners is held.
#[test]
fn overlapping_clips_hold_each_corner_by_its_own_clip() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let (y, w, h) = (30.0, 240.0, 180.0);
    let cubic = cubic_rounded_rect(40.0, y, w, h, R);
    let quad = quad_rounded_rect(70.0, y, w, h);
    // What the two leave: x from 70 to 280.
    let (x, w) = (70.0, 210.0);
    let everywhere = cubic_rounded_rect(x, y, w, h, R - 0.3);
    let at_the_left = {
        let mut p = Path::new();
        p.rounded_rect_varying(x, y, w, h, R - 0.3, R, R, R - 0.3);
        p
    };
    let unclipped = |fill: &Path| clipped(&device, &queue, &[], fill);
    let cubic_alone = clipped(&device, &queue, &[&cubic_rounded_rect(x, y, w, h, R)], &everywhere);
    assert_ne!(
        differing(&cubic_alone, &unclipped(&everywhere)),
        0,
        "the cubic corners must clip"
    );
    let mut moved = Vec::new();
    for (order, clips) in [
        ("cubic, then quad", [&cubic, &quad]),
        ("quad, then cubic", [&quad, &cubic]),
    ] {
        let held = clipped(&device, &queue, &clips, &at_the_left);
        moved.push((
            order,
            "poking out at every corner",
            differing(&clipped(&device, &queue, &clips, &everywhere), &cubic_alone),
        ));
        moved.push((
            order,
            "poking out at the quadratic corners",
            differing(&held, &unclipped(&at_the_left)),
        ));
    }
    assert!(moved.iter().all(|(_, _, n)| *n == 0), "pixels moved: {moved:?}");
}
