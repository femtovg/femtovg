//! Thin fills' masks drawn by the renderer in the coverage passes, as glyphs' are, agree with
//! the masks the canvas rasterizes and uploads - in the frame that makes them, the frames
//! that find them again, and when the atlas grows under them.
#![cfg(feature = "wgpu")]

use femtovg::{renderer::WGPURenderer, Canvas, Color, FillRule, Paint, Path};

mod common;
use common::{headless_device, render_frames_on};

const W: u32 = 900;
const H: u32 = 300;

/// Slivers, stars with thin arms, rings under even-odd and one sliver taller than wide, kept
/// transposed; from the second frame on, a bar longer than the first atlas is wide.
fn fills(canvas: &mut Canvas<WGPURenderer>, frame: usize) {
    let mut seed = 7u32;
    let mut next = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as f32 / (1u32 << 24) as f32
    };
    for i in 0..90 {
        let (x, y) = (30.0 + next() * (W as f32 - 120.0), 30.0 + next() * (H as f32 - 90.0));
        let size = 10.0 + next() * 20.0;
        let turn = next() * std::f32::consts::TAU;
        let paint = Paint::color(Color::rgb((i * 37 % 200) as u8, (i * 91 % 160) as u8, 40));
        let mut path = Path::new();
        match i % 3 {
            0 => {
                let (dx, dy) = (turn.cos(), turn.sin());
                let (length, half) = (size * 2.5, 0.3);
                path.move_to(x - dy * half, y + dx * half);
                path.line_to(x + dx * length - dy * half, y + dy * length + dx * half);
                path.line_to(x + dx * length + dy * half, y + dy * length - dx * half);
                path.line_to(x + dy * half, y - dx * half);
                path.close();
                canvas.fill_path(&path, &paint);
            }
            1 => {
                for k in 0..10 {
                    let angle = turn + k as f32 * std::f32::consts::TAU / 10.0;
                    let radius = if k % 2 == 0 { size * 0.5 } else { size * 0.06 };
                    let (px, py) = (x + angle.cos() * radius, y + angle.sin() * radius);
                    if k == 0 {
                        path.move_to(px, py);
                    } else {
                        path.line_to(px, py);
                    }
                }
                path.close();
                canvas.fill_path(&path, &paint);
            }
            _ => {
                path.circle(x, y, size * 0.5);
                path.circle(x, y, size * 0.5 - 0.8);
                canvas.fill_path(&path, &paint.with_fill_rule(FillRule::EvenOdd));
            }
        }
    }
    let black = Paint::color(Color::black());
    let mut tall = Path::new();
    tall.rect(880.3, 20.0, 0.4, 250.0);
    canvas.fill_path(&tall, &black);
    if frame >= 1 {
        let mut bar = Path::new();
        bar.rect(40.0, 290.3, 800.0, 0.4);
        canvas.fill_path(&bar, &black);
    }
}

#[test]
fn thin_fills_drawn_by_the_renderer_agree_with_the_rasterized_ones() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let frames = |cpu: bool| {
        let mut renderer = WGPURenderer::new(device.clone(), queue.clone());
        renderer.set_cpu_coverage_masks(cpu);
        renderer.set_draw_fill_masks(true);
        render_frames_on(&device, &queue, W, H, Color::white(), renderer, 3, fills).0
    };
    let (drawn, rasterized) = (frames(false), frames(true));
    for (frame, (drawn, rasterized)) in drawn.iter().zip(&rasterized).enumerate() {
        let inked = rasterized.chunks_exact(4).filter(|px| px[1] < 250).count();
        assert!(inked > 3000, "frame {frame}: the fills are drawn ({inked} pixels)");
        let worst = drawn.iter().zip(rasterized).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        // A texel that several edges cross takes each one's area in 1024ths.
        assert!(
            worst <= 2,
            "frame {frame}: drawn and rasterized masks differ by {worst}/255"
        );
    }
}

/// One fill of many contours, wide: a bar at its right end, and 160 leaning strokes left of it
/// whose ends lie at every height. Each row of the bar's texels has the area of every stroke
/// end in that row added and taken off again. The sums are half floats; each edge's area is in
/// 1024ths, which they add exactly up to a winding of two, where a sum rounded at each edge came out several 255ths
/// off.
#[test]
fn a_wide_mask_of_many_contours_adds_up_without_rounding() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let frame = |cpu: bool| {
        let mut renderer = WGPURenderer::new(device.clone(), queue.clone());
        renderer.set_cpu_coverage_masks(cpu);
        renderer.set_draw_fill_masks(true);
        let draw = |canvas: &mut Canvas<WGPURenderer>, _| {
            let mut seed = 99u32;
            let mut next = || {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1u32 << 24) as f32
            };
            let mut path = Path::new();
            path.rect(880.0, 40.0, 1.6, 50.0);
            for i in 0..160 {
                let x = 12.3 + i as f32 * 5.3;
                let (top, bottom) = (40.0 + next() * 12.0, 62.0 + next() * 27.0);
                path.move_to(x, top);
                path.line_to(x + 0.35, top + 0.07);
                path.line_to(x + 9.2, bottom);
                path.line_to(x + 8.85, bottom - 0.07);
                path.close();
            }
            canvas.fill_path(&path, &Paint::color(Color::black()));
        };
        render_frames_on(&device, &queue, W, H, Color::white(), renderer, 1, draw)
            .0
            .remove(0)
    };
    let (drawn, rasterized) = (frame(false), frame(true));
    let inked = rasterized.chunks_exact(4).filter(|px| px[1] < 250).count();
    assert!(inked > 2000, "the strokes are drawn ({inked} pixels)");
    let worst = drawn
        .iter()
        .zip(&rasterized)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap();
    assert!(worst <= 2, "drawn and rasterized masks differ by {worst}/255");
}

/// Stars with thin arms that turn every frame: each frame makes every mask anew, where the
/// frame before had other masks. An atlas that keeps the masks' sums has each new mask's
/// rect zeroed ahead of its edges; left as it was, a mask would carry the last one's ink.
#[test]
fn a_mask_made_where_another_was_starts_from_nothing() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let draw = |canvas: &mut Canvas<WGPURenderer>, frame: usize| {
        for i in 0..60 {
            let (x, y) = (40.0 + (i % 12) as f32 * 70.0, 40.0 + (i / 12) as f32 * 52.0);
            let turn = frame as f32 * 0.7 + i as f32;
            let mut path = Path::new();
            for k in 0..10 {
                let angle = turn + k as f32 * std::f32::consts::TAU / 10.0;
                let radius = if k % 2 == 0 {
                    14.0 + (frame % 3) as f32 * 5.0
                } else {
                    1.2
                };
                let (px, py) = (x + angle.cos() * radius, y + angle.sin() * radius);
                if k == 0 {
                    path.move_to(px, py);
                } else {
                    path.line_to(px, py);
                }
            }
            path.close();
            canvas.fill_path(&path, &Paint::color(Color::black()));
        }
    };
    let frames = |cpu: bool| {
        let mut renderer = WGPURenderer::new(device.clone(), queue.clone());
        renderer.set_cpu_coverage_masks(cpu);
        renderer.set_draw_fill_masks(true);
        render_frames_on(&device, &queue, W, H, Color::white(), renderer, 5, draw).0
    };
    let (drawn, rasterized) = (frames(false), frames(true));
    for (frame, (drawn, rasterized)) in drawn.iter().zip(&rasterized).enumerate() {
        let inked = rasterized.chunks_exact(4).filter(|px| px[1] < 250).count();
        assert!(inked > 1500, "frame {frame}: the stars are drawn ({inked} pixels)");
        let worst = drawn.iter().zip(rasterized).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(
            worst <= 2,
            "frame {frame}: drawn and rasterized masks differ by {worst}/255"
        );
    }
}

/// A sliver whose outline goes round it twice is wound twice where its two rounds overlap:
/// the even-odd rule and the nonzero rule take those texels differently. A mask kept as sums
/// is folded by the draw's own rule where it is read, as the rasterizer folds its own.
#[test]
fn a_mask_kept_as_sums_is_folded_by_the_fill_rule() {
    // Alone, the two are rasterized on the CPU and uploaded into the atlas of sums; among
    // thirty more slivers, the frame's masks are drawn in a pass.
    for others in [0, 30] {
        slivers_under_both_rules(others);
    }
}

fn slivers_under_both_rules(others: usize) {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let rows = [40.0f32, 80.0];
    let draw = |canvas: &mut Canvas<WGPURenderer>, _: usize| {
        for i in 0..others {
            let mut path = Path::new();
            path.rect(200.0 + 12.0 * i as f32, 150.3, 0.4, 60.0);
            canvas.fill_path(&path, &Paint::color(Color::black()));
        }
        for (y, rule) in rows.iter().zip([FillRule::EvenOdd, FillRule::NonZero]) {
            let mut path = Path::new();
            path.move_to(30.0, *y);
            for _ in 0..2 {
                path.line_to(90.0, y + 6.0);
                path.line_to(90.0, y + 6.7);
                path.line_to(30.0, y + 0.7);
                path.line_to(30.0, *y);
            }
            path.close();
            canvas.fill_path(&path, &Paint::color(Color::black()).with_fill_rule(rule));
        }
    };
    let frame = |cpu: bool| {
        let mut renderer = WGPURenderer::new(device.clone(), queue.clone());
        renderer.set_cpu_coverage_masks(cpu);
        renderer.set_draw_fill_masks(true);
        render_frames_on(&device, &queue, W, H, Color::white(), renderer, 1, draw)
            .0
            .remove(0)
    };
    let (drawn, rasterized) = (frame(false), frame(true));
    // The ink of the rows around each sliver, in pixels.
    let ink = |frame: &[u8], y: f32| -> f64 {
        let rows = y as usize - 2..y as usize + 10;
        rows.flat_map(|row| frame[row * W as usize * 4..][..W as usize * 4].chunks_exact(4))
            .map(|px| f64::from(255 - px[0]) / 255.0)
            .sum()
    };
    let (even_odd, nonzero) = (ink(&rasterized, rows[0]), ink(&rasterized, rows[1]));
    assert!(
        nonzero > even_odd + 5.0,
        "the rules differ on this sliver: {even_odd} and {nonzero}"
    );
    for (y, expected) in rows.iter().zip([even_odd, nonzero]) {
        let ink = ink(&drawn, *y);
        assert!(
            (ink - expected).abs() < 1.0,
            "the sliver at {y} has {ink} pixels of ink, not {expected}"
        );
    }
    let worst = drawn
        .iter()
        .zip(&rasterized)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap();
    assert!(
        worst <= 2,
        "{others} others: drawn and rasterized masks differ by {worst}/255"
    );
}

/// A sliver that turns back under itself: two bars in one row of pixels, wound against each
/// other, that cover 0.6 of it between them. The sum of the outline's edges is nothing there;
/// the sum of those that bound the fill is what they cover (#431).
#[test]
fn bars_wound_against_each_other_in_a_pixel_cover_their_area() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    // Alone on the CPU, and drawn in a pass among thirty more.
    for others in [0, 30] {
        let draw = |canvas: &mut Canvas<WGPURenderer>, _: usize| {
            for i in 0..others {
                let mut path = Path::new();
                path.rect(200.0 + 12.0 * i as f32, 150.3, 0.4, 60.0);
                canvas.fill_path(&path, &Paint::color(Color::black()));
            }
            let mut path = Path::new();
            path.move_to(30.0, 40.1);
            for [x, y] in [
                [90.0, 40.1],
                [90.0, 40.4],
                [30.0, 40.4],
                [30.0, 40.9],
                [90.0, 40.9],
                [90.0, 40.6],
                [30.0, 40.6],
            ] {
                path.line_to(x, y);
            }
            path.close();
            canvas.fill_path(&path, &Paint::color(Color::black()));
        };
        for cpu in [false, true] {
            let mut renderer = WGPURenderer::new(device.clone(), queue.clone());
            renderer.set_cpu_coverage_masks(cpu);
            renderer.set_draw_fill_masks(true);
            let frame = render_frames_on(&device, &queue, W, H, Color::white(), renderer, 1, draw)
                .0
                .remove(0);
            for x in 31..89 {
                let ink = 255 - frame[(40 * W as usize + x) * 4];
                assert!(
                    ink.abs_diff(153) <= 2,
                    "{others} others, cpu {cpu}, x {x}: {ink} of 153"
                );
            }
        }
    }
}
