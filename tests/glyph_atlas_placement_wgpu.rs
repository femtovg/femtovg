//! Text from the glyph atlas is placed on the device pixel grid: a frame does not depend on
//! what the canvas drew before (#426), and a glyph follows a fractional translation.
#![cfg(all(feature = "wgpu", feature = "textlayout"))]

use femtovg::{renderer::WGPURenderer, Canvas, Color, Paint, PositionedGlyph};

mod common;
use common::{headless_device, render_frames, render_rgba};

const W: u32 = 460;
const H: u32 = 260;
const FONT: &[u8] = include_bytes!("../examples/assets/RobotoFlex-VariableFont.ttf");

const LINES: [(f32, f32, &str); 3] = [
    (-0.3, 40.0, "Offset -0.3px"),
    (-0.7, 80.0, "Offset -0.7px"),
    (-15.4, 120.0, "Offset -15.4px"),
];

#[derive(Clone, Copy, Debug)]
enum Api {
    GlyphRun,
    FillText,
}

/// Draws the lines at `scale`, translated by (`tx`, `ty`).
fn draw(canvas: &mut Canvas<WGPURenderer>, api: Api, (scale, tx, ty): (f32, f32, f32)) {
    let font = canvas.add_font_mem(FONT).unwrap();
    let paint = Paint::color(Color::rgb(0x22, 0x22, 0x22))
        .with_font(&[font])
        .with_font_size(20.0);
    canvas.save();
    canvas.translate(tx, ty);
    canvas.scale(scale, scale);
    for &(x, y, text) in &LINES {
        match api {
            Api::FillText => {
                canvas.fill_text(x, y, text, &paint).unwrap();
            }
            Api::GlyphRun => {
                let glyphs: Vec<_> = canvas
                    .measure_text(x, y, text, &paint)
                    .unwrap()
                    .glyphs
                    .iter()
                    .map(|g| PositionedGlyph {
                        x: g.x,
                        y: g.y,
                        glyph_id: g.glyph_id,
                    })
                    .collect();
                canvas.fill_glyph_run(font, &[], glyphs, &paint).unwrap();
            }
        }
    }
    canvas.restore();
}

/// The frames that used to differ: a half-pixel translation put every quad edge on a pixel
/// centre, where NEAREST sampling took whichever texel the glyph's atlas cell made nearer.
/// The cells depend on the glyphs packed before, so the second frame of a canvas that drew
/// the first differed from the same frame on a fresh canvas.
#[test]
fn atlas_text_does_not_depend_on_earlier_frames() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let cases = [
        // The scaled atlas: 0.5 first, then 0.625 at a half-pixel translation.
        [(0.5, 180.0, 30.0), (0.625, 167.5, 5.0)],
        // The unscaled atlas after a scaled one.
        [(0.5, 180.0, 30.0), (1.0, 100.5, 0.0)],
    ];
    for api in [Api::GlyphRun, Api::FillText] {
        for [first, second] in cases {
            let frames = render_frames(&device, &queue, W, H, Color::white(), 2, |canvas, frame| {
                draw(canvas, api, if frame == 0 { first } else { second });
            });
            let fresh = render_rgba(&device, &queue, W, H, Color::white(), |canvas| {
                draw(canvas, api, second)
            });
            let differing = frames[1]
                .chunks_exact(4)
                .zip(fresh.chunks_exact(4))
                .filter(|(a, b)| a != b)
                .count();
            assert_eq!(
                differing, 0,
                "{api:?}: {second:?} after {first:?} differs from a fresh canvas in {differing} px"
            );
        }
    }
}

/// The horizontal ink centroid of a frame of dark text on white.
fn ink_centroid(rgba: &[u8]) -> f64 {
    let (mut sum, mut weight) = (0.0, 0.0);
    for (i, px) in rgba.chunks_exact(4).enumerate() {
        let ink = f64::from(255 - px[0]);
        sum += ink * (i % W as usize) as f64;
        weight += ink;
    }
    sum / weight
}

/// A glyph from the atlas moves with a fractional translation instead of snapping to a whole
/// pixel: the outline is rasterized at the key's subpixel offset, as swash does it. Offsets are
/// keyed in quarter pixels and a GPU-drawn mask's samples are 1/8 px apart, so the ink follows
/// the offset to within about 1/8 px.
#[test]
fn atlas_text_follows_a_fractional_translation() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    for scale in [1.0, 1.25] {
        let centroid = |dx: f32| {
            ink_centroid(&render_rgba(&device, &queue, W, H, Color::white(), |canvas| {
                draw(canvas, Api::GlyphRun, (scale, 100.0 + dx, 0.0));
            }))
        };
        let base = centroid(0.0);
        for dx in [0.25f32, 0.5, 0.75] {
            let moved = centroid(dx) - base;
            assert!(
                (moved - f64::from(dx)).abs() < 0.15,
                "scale {scale}: a translation of {dx} px moved the text {moved:.3} px"
            );
        }
    }
}
