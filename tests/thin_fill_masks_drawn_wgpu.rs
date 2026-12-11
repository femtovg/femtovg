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
