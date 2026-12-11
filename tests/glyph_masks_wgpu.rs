//! Glyph masks are the exact area their outlines cover at the size they are drawn at (the eight
//! samples of a mask gave nine coverage levels, and its scale was rounded to 1/32), and the two
//! passes that draw them on the GPU agree with the CPU's rasterizer.
#![cfg(all(feature = "wgpu", feature = "textlayout"))]

use femtovg::{renderer::WGPURenderer, Canvas, Color, LineJoin, Paint};

mod common;
use common::{headless_device, render_rgba, render_rgba_on};

const W: u32 = 480;
const H: u32 = 240;
const FONT: &[u8] = include_bytes!("../examples/assets/RobotoFlex-VariableFont.ttf");
const LINES: [&str; 4] = [
    "Sphinx of black quartz, judge my vow 0123456789",
    "Settings · Brightness 72% · Shadows: On",
    "WAVE Typography fjord minimum illicit",
    "Open recent… Save as… Export",
];

/// The lines filled at 11 to 20 px and one stroked, under `scale`.
fn page(canvas: &mut Canvas<WGPURenderer>, scale: f32) {
    let font = canvas.add_font_mem(FONT).unwrap();
    canvas.save();
    canvas.scale(scale, scale);
    let mut y = 0.0;
    for (line, size) in LINES.iter().zip([11.0, 13.0, 16.0, 20.0]) {
        y += size * 1.5;
        let paint = Paint::color(Color::black()).with_font(&[font]).with_font_size(size);
        canvas.fill_text(6.3, y, line, &paint).unwrap();
    }
    let paint = Paint::color(Color::black())
        .with_font(&[font])
        .with_font_size(28.0)
        .with_line_width(1.5);
    canvas.stroke_text(6.3, y + 40.0, "Stroked 48", &paint).unwrap();
    canvas.restore();
}

/// The ink of a frame of black on white, in pixels.
fn ink(rgba: &[u8]) -> f64 {
    rgba.chunks_exact(4).map(|px| f64::from(255 - px[0])).sum::<f64>() / 255.0
}

#[test]
fn gpu_masks_agree_with_the_cpu_rasterizer() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    for scale in [1.0, 0.61, 1.37] {
        let frame = |cpu: bool| {
            let mut renderer = WGPURenderer::new(device.clone(), queue.clone());
            renderer.set_cpu_coverage_masks(cpu);
            render_rgba_on(&device, &queue, W, H, Color::white(), renderer, |canvas| {
                page(canvas, scale)
            })
            .0
        };
        let (gpu, cpu) = (frame(false), frame(true));
        assert!(ink(&cpu) > 1000.0, "scale {scale}: the page has text");
        let worst = gpu.iter().zip(&cpu).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(worst <= 2, "scale {scale}: GPU and CPU masks differ by {worst}/255");
    }
}

/// A frame whose new glyphs take more than one atlas texture: the textures' sums lie side by
/// side in one float target, and each texture's masks are read from its own part of it.
#[test]
fn gpu_masks_in_several_textures_agree_with_the_cpu_rasterizer() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let frame = |cpu: bool| {
        let mut renderer = WGPURenderer::new(device.clone(), queue.clone());
        renderer.set_cpu_coverage_masks(cpu);
        render_rgba_on(&device, &queue, 1600, 400, Color::white(), renderer, |canvas| {
            let font = canvas.add_font_mem(FONT).unwrap();
            // 130 glyphs near 85 px, the most the atlas keeps: more texels than one 512 x 512
            // texture has.
            for (row, size) in [80.0, 83.0, 86.0, 89.0, 92.0].into_iter().enumerate() {
                let paint = Paint::color(Color::black()).with_font(&[font]).with_font_size(size);
                canvas
                    .fill_text(4.3, 75.0 + 78.0 * row as f32, "ABCDEFGHIJKLMNOPQRSTUVWXYZ", &paint)
                    .unwrap();
            }
        })
        .0
    };
    let (gpu, cpu) = (frame(false), frame(true));
    assert!(ink(&cpu) > 100_000.0, "the page has text: {}", ink(&cpu));
    let worst = gpu.iter().zip(&cpu).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    assert!(worst <= 2, "GPU and CPU masks differ by {worst}/255");
}

/// A wide stroke's outline overlaps itself, so a row of its mask takes dozens of edges. The
/// float target is of half floats: edge areas added as they come are rounded at each add, 4/255
/// off by the right of these glyphs; in 1024ths they add exactly up to a winding of two.
#[test]
fn masks_of_many_edges_a_row_agree_with_the_cpu_rasterizer() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let frame = |cpu: bool| {
        let mut renderer = WGPURenderer::new(device.clone(), queue.clone());
        renderer.set_cpu_coverage_masks(cpu);
        render_rgba_on(&device, &queue, 1200, 260, Color::white(), renderer, |canvas| {
            let font = canvas.add_font_mem(FONT).unwrap();
            let paint = Paint::color(Color::black())
                .with_font(&[font])
                .with_font_size(60.0)
                .with_line_width(14.0)
                .with_line_join(LineJoin::Round);
            canvas.stroke_text(12.3, 100.0, "@%&WM#$8B", &paint).unwrap();
        })
        .0
    };
    let (gpu, cpu) = (frame(false), frame(true));
    assert!(ink(&cpu) > 10_000.0, "the page has text: {}", ink(&cpu));
    let worst = gpu.iter().zip(&cpu).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    assert!(worst <= 2, "GPU and CPU masks differ by {worst}/255");
}

/// The edge of a glyph takes any share of a pixel, not one of nine.
#[test]
fn a_mask_has_more_than_nine_coverage_levels() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let frame = render_rgba(&device, &queue, W, H, Color::white(), |canvas| page(canvas, 1.0));
    let mut seen = [false; 256];
    for px in frame.chunks_exact(4) {
        seen[usize::from(px[0])] = true;
    }
    let levels = seen.iter().filter(|seen| **seen).count();
    assert!(levels > 64, "{levels} levels of grey in a page of antialiased text");
}

/// A mask is made at the scale it is drawn at: at 0.3, a scale rounded to 1/32 is 0.3125, which
/// draws 8 % more ink. The reference is the same page eight times as large, where its glyphs are
/// filled as outlines (over 92 px), averaged down.
#[test]
fn text_at_a_small_scale_has_the_ink_of_its_outlines() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let scale = 0.3;
    let draw = |canvas: &mut Canvas<WGPURenderer>, scale: f32| {
        let font = canvas.add_font_mem(FONT).unwrap();
        let paint = Paint::color(Color::black()).with_font(&[font]).with_font_size(40.0);
        canvas.scale(scale, scale);
        for (row, line) in LINES.iter().enumerate() {
            canvas.fill_text(20.0, 60.0 + 56.0 * row as f32, line, &paint).unwrap();
        }
    };
    let small = render_rgba(&device, &queue, W, H, Color::white(), |canvas| draw(canvas, scale));
    let large = render_rgba(&device, &queue, W * 8, H * 8, Color::white(), |canvas| {
        draw(canvas, scale * 8.0)
    });
    let (small, exact) = (ink(&small), ink(&large) / 64.0);
    assert!(exact > 500.0, "the page has text");
    assert!(
        (small / exact - 1.0).abs() < 0.02,
        "{small:.0} px of ink at scale {scale}, {exact:.0} px in the outlines"
    );
}

/// A stroked glyph's mask is its stroke's triangles under the nonzero rule: what they cover
/// once, however they overlap at the joins. The reference is the stroke drawn eight times as
/// large, as geometry, averaged down.
#[test]
fn stroked_text_has_the_ink_of_its_stroke() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let draw = |canvas: &mut Canvas<WGPURenderer>, scale: f32| {
        let font = canvas.add_font_mem(FONT).unwrap();
        let paint = Paint::color(Color::black())
            .with_font(&[font])
            .with_font_size(30.0)
            .with_line_width(2.0);
        canvas.scale(scale, scale);
        for (row, line) in LINES.iter().enumerate() {
            let text: String = line.chars().take(24).collect();
            canvas
                .stroke_text(8.0, 40.0 + 44.0 * row as f32, &text, &paint)
                .unwrap();
        }
    };
    let small = render_rgba(&device, &queue, W, H, Color::white(), |canvas| draw(canvas, 1.0));
    let large = render_rgba(&device, &queue, W * 8, H * 8, Color::white(), |canvas| {
        draw(canvas, 8.0)
    });
    let (small, exact) = (ink(&small), ink(&large) / 64.0);
    assert!(exact > 2000.0, "the page has text");
    assert!(
        (small / exact - 1.0).abs() < 0.02,
        "{small:.0} px of ink in the masks, {exact:.0} px in the strokes"
    );
}
