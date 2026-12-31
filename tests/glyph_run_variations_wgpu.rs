//! A variable font's glyphs are outlined at the normalized coordinates they are
//! drawn with, as they come: `fill_glyph_run` takes coordinates a shaper reports,
//! already through `avar`, and `fill_text` makes the same ones from the paint's
//! variations. The two used to differ for a font whose `avar` is not the
//! identity - the glyph-run path mapped `avar` a second time - and the font's
//! outline cache, keyed on the coordinates, kept whichever outline came first.
#![cfg(all(feature = "wgpu", feature = "textlayout"))]

use femtovg::{renderer::WGPURenderer, Canvas, Color, Paint, PositionedGlyph};
use rand::{RngExt, SeedableRng};

mod common;
use common::avar_font::{roboto_flex, roboto_flex_with_avar, shaper_coords};
use common::{headless_device, render_frames, render_rgba};

const W: u32 = 360;
const H: u32 = 120;
const TEXT: &str = "Hamburgefonstiv";

#[derive(Clone, Copy, Debug)]
enum Api {
    FillText,
    GlyphRun,
}

/// Draws `TEXT` at weight `wght` through `api`, the glyph run placed where `fill_text` places it.
fn draw(canvas: &mut Canvas<WGPURenderer>, font_data: &[u8], api: Api, wght: f32, size: f32, y: f32) {
    let font = canvas.add_font_mem(font_data).unwrap();
    draw_with(canvas, font, font_data, api, wght, size, y);
}

fn draw_with(
    canvas: &mut Canvas<WGPURenderer>,
    font: femtovg::FontId,
    font_data: &[u8],
    api: Api,
    wght: f32,
    size: f32,
    y: f32,
) {
    let paint = Paint::color(Color::black())
        .with_font(&[font])
        .with_font_size(size)
        .with_font_variation(b"wght", wght);
    match api {
        Api::FillText => {
            canvas.fill_text(10.0, y, TEXT, &paint).unwrap();
        }
        Api::GlyphRun => {
            // Shaped in a context of its own, as an app with its own shaper does: shaping on the
            // canvas would outline the glyphs at the paint's variations first.
            let shaper = femtovg::TextContext::default();
            let shaper_font = shaper.add_font_mem(font_data).unwrap();
            let glyphs: Vec<_> = shaper
                .measure_text(10.0, y, TEXT, &paint.clone().with_font(&[shaper_font]))
                .unwrap()
                .glyphs
                .iter()
                .map(|g| PositionedGlyph {
                    x: g.x,
                    y: g.y,
                    glyph_id: g.glyph_id,
                })
                .collect();
            let coords = shaper_coords(font_data, &[(b"wght", wght)]);
            canvas.fill_glyph_run(font, &coords, glyphs, &paint).unwrap();
        }
    }
}

fn differing(a: &[u8], b: &[u8]) -> usize {
    a.chunks_exact(4).zip(b.chunks_exact(4)).filter(|(p, q)| p != q).count()
}

/// A glyph run at the coordinates a shaper reports draws what `fill_text` draws
/// at the variations they come from, for a font that maps them through `avar`.
#[test]
fn glyph_run_matches_fill_text_under_avar() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let font = roboto_flex_with_avar();
    assert_eq!(
        shaper_coords(&font, &[(b"wght", 700.0)])[0],
        4096,
        "avar maps 0.5 to 0.25"
    );
    for api in [Api::FillText, Api::GlyphRun] {
        let fresh = |api| {
            render_rgba(&device, &queue, W, H, Color::white(), |c| {
                draw(c, &font, api, 700.0, 40.0, 70.0)
            })
        };
        assert_eq!(
            differing(&fresh(Api::FillText), &fresh(api)),
            0,
            "{api:?} differs from fill_text"
        );
    }
}

/// The glyph-run outline is the one the coordinates name: a font whose `avar`
/// sends weight 700 to 0.25 draws at coordinate 0.25 what the same font with
/// an identity `avar` draws there, weight 550.
#[test]
fn glyph_run_is_outlined_at_the_coordinates_given() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let (mapped, plain) = (roboto_flex_with_avar(), roboto_flex());
    assert_eq!(
        shaper_coords(&mapped, &[(b"wght", 700.0)]),
        shaper_coords(&plain, &[(b"wght", 550.0)])
    );
    let at = |font: &[u8], wght| {
        render_rgba(&device, &queue, W, H, Color::white(), |c| {
            draw(c, font, Api::GlyphRun, wght, 40.0, 70.0)
        })
    };
    let reference = render_rgba(&device, &queue, W, H, Color::white(), |c| {
        draw(c, &plain, Api::FillText, 550.0, 40.0, 70.0)
    });
    assert_eq!(differing(&at(&mapped, 700.0), &reference), 0, "glyph run under avar");
    assert_eq!(differing(&at(&plain, 550.0), &reference), 0, "glyph run, identity avar");
}

/// Draw order: each of a seeded run of glyph runs and `fill_text` calls, at
/// weights and sizes the earlier draws share or not, draws on a canvas that
/// drew the others what it draws on a fresh one.
#[test]
fn variable_text_does_not_depend_on_earlier_draws() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let font = roboto_flex_with_avar();
    for seed in 0..4u64 {
        let mut rng = rand::rngs::StdRng::seed_from_u64(seed);
        let draws: Vec<(Api, f32, f32, f32)> = (0..8)
            .map(|_| {
                let api = if rng.random_bool(0.5) {
                    Api::FillText
                } else {
                    Api::GlyphRun
                };
                let wght = [100.0, 400.0, 550.0, 700.0, 1000.0][rng.random_range(0..5)];
                let size = [12.0, 16.0, 24.0, 40.0][rng.random_range(0..4)];
                let y = 20.0 + rng.random_range(0..8) as f32 * 10.0 + [0.0, 0.25, 0.5][rng.random_range(0..3)];
                (api, wght, size, y)
            })
            .collect();
        // One font for the whole run, so that its outline cache and the glyph atlas carry over.
        let mut font_id = None;
        let in_turn = render_frames(&device, &queue, W, H, Color::white(), draws.len(), |canvas, frame| {
            let (api, wght, size, y) = draws[frame];
            let id = *font_id.get_or_insert_with(|| canvas.add_font_mem(&font).unwrap());
            draw_with(canvas, id, &font, api, wght, size, y);
        });
        for (frame, (&(api, wght, size, y), pixels)) in draws.iter().zip(&in_turn).enumerate() {
            let fresh = render_rgba(&device, &queue, W, H, Color::white(), |c| {
                draw(c, &font, api, wght, size, y)
            });
            assert_eq!(
                differing(pixels, &fresh),
                0,
                "seed {seed}, draw {frame}: {api:?} wght {wght} size {size} y {y} after {:?}",
                &draws[..frame]
            );
        }
    }
}
