//! A glyph from the atlas does not depend on what the canvas drew before. The atlas keys sizes
//! and stroke widths in 64ths of a pixel, so every size in a 64th has to be drawn as the same
//! image: a draw must match the same draw on a fresh canvas, bit for bit.
#![cfg(all(feature = "wgpu", feature = "textlayout"))]

use femtovg::{renderer::WGPURenderer, Canvas, Color, FontId, Paint, PositionedGlyph};

mod common;
use common::{headless_device, render_frames};

#[allow(dead_code)]
#[path = "../src/text/test_fonts.rs"]
mod test_fonts;

const W: u32 = 300;
const H: u32 = 64;
const ROBOTO: &[u8] = include_bytes!("../examples/assets/RobotoFlex-VariableFont.ttf");

#[derive(Clone, Copy, Debug, PartialEq)]
enum Face {
    /// Outlines, from a variable font.
    Roboto,
    /// A PNG glyph with strikes at 16, 20, 24 and 32 ppem.
    Strikes,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Fill,
    Stroke(f32),
}

/// One glyph run, drawn under `scale` and `rotation` on a canvas of device pixel ratio `dpr`.
/// `size` and `x` are in device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Draw {
    face: Face,
    size: f32,
    mode: Mode,
    x: f32,
    scale: f32,
    rotation: f32,
    /// Roboto Flex's normalized weight coordinate: 0 is its default, 400; -16384 is 100.
    weight: i16,
    /// Drawn with the fonts added again, so every glyph gets new atlas cells.
    reload: bool,
    /// Sets the tolerances that outlines are flattened with, not the size of the canvas.
    dpr: f32,
}

struct Fonts {
    roboto: FontId,
    strikes: FontId,
    /// The glyphs of "Hag8&S@" in Roboto Flex.
    text: Vec<u16>,
}

fn add_fonts(canvas: &mut Canvas<WGPURenderer>) -> Fonts {
    Fonts {
        roboto: canvas.add_font_mem(ROBOTO).unwrap(),
        strikes: canvas.add_font_mem(&test_fonts::multi_strike_png_glyph_font()).unwrap(),
        text: {
            let charmap = swash::FontRef::from_index(ROBOTO, 0).unwrap().charmap();
            "Hag8&S@".chars().map(|c| charmap.map(c)).collect()
        },
    }
}

fn draw(canvas: &mut Canvas<WGPURenderer>, fonts: &Fonts, d: Draw) {
    let (font, glyph_ids): (FontId, &[u16]) = match d.face {
        Face::Roboto => (fonts.roboto, &fonts.text),
        Face::Strikes => (fonts.strikes, &[0, 0]),
    };
    let weight = [d.weight];
    let coords: &[i16] = if d.weight == 0 { &[] } else { &weight };
    // Positions and sizes are given in device pixels and drawn in user space.
    let glyphs: Vec<_> = glyph_ids
        .iter()
        .enumerate()
        .map(|(i, &glyph_id)| PositionedGlyph {
            x: (d.x + i as f32 * 40.0) / d.scale,
            y: 44.0 / d.scale,
            glyph_id,
        })
        .collect();
    let mut paint = Paint::color(Color::rgb(0x22, 0x22, 0x22)).with_font_size(d.size / d.scale);
    canvas.set_size(W, H, d.dpr);
    canvas.save();
    canvas.translate(W as f32 / 2.0, H as f32 / 2.0);
    canvas.rotate(d.rotation);
    canvas.translate(-(W as f32) / 2.0, -(H as f32) / 2.0);
    canvas.scale(d.scale, d.scale);
    match d.mode {
        Mode::Fill => canvas.fill_glyph_run(font, coords, glyphs, &paint).unwrap(),
        Mode::Stroke(width) => {
            paint.set_line_width(width / d.scale);
            canvas.stroke_glyph_run(font, coords, glyphs, &paint).unwrap();
        }
    }
    canvas.restore();
}

/// Draws `draws` on one canvas, one frame each, and returns the frames.
fn draw_in_turn(device: &wgpu::Device, queue: &wgpu::Queue, draws: &[Draw]) -> Vec<Vec<u8>> {
    let mut fonts = None;
    render_frames(device, queue, W, H, Color::white(), draws.len(), |canvas, frame| {
        if fonts.is_none() || draws[frame].reload {
            fonts = Some(add_fonts(canvas));
        }
        draw(canvas, fonts.as_ref().unwrap(), draws[frame]);
    })
}

/// How many pixels of `a` and `b` differ, and by up to how much.
fn difference(a: &[u8], b: &[u8]) -> (usize, u8) {
    a.chunks_exact(4)
        .zip(b.chunks_exact(4))
        .fold((0, 0), |(n, max), (p, q)| {
            let d = p.iter().zip(q).map(|(x, y)| x.abs_diff(*y)).max().unwrap();
            (n + usize::from(d > 0), max.max(d))
        })
}

/// How the last of `draws`, drawn after the others, differs from it on a fresh canvas.
fn history_difference(device: &wgpu::Device, queue: &wgpu::Queue, draws: &[Draw]) -> (usize, u8) {
    let frames = draw_in_turn(device, queue, draws);
    let fresh = draw_in_turn(device, queue, &draws[draws.len() - 1..]);
    difference(frames.last().unwrap(), &fresh[0])
}

/// Sizes and widths in one tenth of a pixel, which used to share an atlas entry with the first
/// of them drawn; f32 noise on a whole size, which picked the next strike up; a stroke width
/// whose half rounds up to a different cell margin; a mask drawn in another atlas cell; and a
/// change of device pixel ratio.
#[test]
fn a_glyph_does_not_depend_on_the_glyphs_drawn_before_it() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let at = |face, size, mode, scale| Draw {
        face,
        size,
        mode,
        x: 10.0,
        scale,
        rotation: 0.0,
        weight: 0,
        reload: false,
        dpr: 1.0,
    };
    let at_dpr = |draw, dpr| Draw { dpr, ..draw };
    let cases = [
        // Outlines, unscaled and through the scale-baked atlas.
        (
            at(Face::Roboto, 20.0, Mode::Fill, 1.0),
            at(Face::Roboto, 20.04, Mode::Fill, 1.0),
        ),
        (
            at(Face::Roboto, 20.04, Mode::Fill, 1.0),
            at(Face::Roboto, 20.0, Mode::Fill, 1.0),
        ),
        (
            at(Face::Roboto, 13.0, Mode::Fill, 1.25),
            at(Face::Roboto, 13.04, Mode::Fill, 1.25),
        ),
        // Inside one 64th, on both sides of where the key rounds.
        (
            at(Face::Roboto, 20.0078, Mode::Fill, 1.0),
            at(Face::Roboto, 19.993, Mode::Fill, 1.0),
        ),
        // A stroke width of 2 has a 1 px margin, one of 2.04 a 2 px margin.
        (
            at(Face::Roboto, 24.0, Mode::Stroke(2.0), 1.0),
            at(Face::Roboto, 24.0, Mode::Stroke(2.04), 1.0),
        ),
        (
            at(Face::Roboto, 24.0, Mode::Stroke(1.0), 1.0),
            at(Face::Roboto, 24.0, Mode::Stroke(1.04), 1.0),
        ),
        // A whole size and the same size with f32 noise above it.
        (
            at(Face::Strikes, 20.0, Mode::Fill, 1.0),
            at(Face::Strikes, 20.000002, Mode::Fill, 1.0),
        ),
        (
            at(Face::Strikes, 20.000002, Mode::Fill, 1.0),
            at(Face::Strikes, 20.0, Mode::Fill, 1.0),
        ),
        (
            at(Face::Strikes, 19.96, Mode::Fill, 1.0),
            at(Face::Strikes, 20.04, Mode::Fill, 1.0),
        ),
        // A mask drawn as a path in a cell further into the atlas, after another glyph took
        // the first cell.
        (
            at(Face::Strikes, 22.0, Mode::Fill, 1.0),
            Draw {
                x: 10.25,
                ..at(Face::Roboto, 32.0, Mode::Stroke(3.0), 1.0)
            },
        ),
        // Masks drawn as paths are flattened at tolerances the device pixel ratio sets.
        (
            at(Face::Roboto, 24.0, Mode::Fill, 1.0),
            at_dpr(at(Face::Roboto, 24.0, Mode::Fill, 1.0), 2.0),
        ),
        (
            at_dpr(at(Face::Roboto, 24.0, Mode::Stroke(1.0), 1.0), 2.0),
            at(Face::Roboto, 24.0, Mode::Stroke(1.0), 1.0),
        ),
    ];
    let failures: Vec<String> = cases
        .iter()
        .filter_map(|&(first, second)| {
            let (differing, max) = history_difference(&device, &queue, &[first, second]);
            (differing > 0).then(|| {
                format!("{second:?} after {first:?} differs from a fresh canvas in {differing} px, by up to {max}/255")
            })
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A small linear congruential generator, so the sequences are the same on every run.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.next() as usize % items.len()]
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.next() % n == 0
    }
}

/// A random draw to vary. Sizes are whole and half sizes, at the strikes' ppem and between them;
/// every scale is a multiple of 1/32, as the scale-baked atlas uses it.
fn random_theme(rng: &mut Lcg) -> Draw {
    let face = if rng.one_in(3) { Face::Strikes } else { Face::Roboto };
    let mode = if face == Face::Roboto && rng.one_in(2) {
        Mode::Stroke(rng.pick(&[0.5, 1.0, 1.5, 2.0, 3.0]))
    } else {
        Mode::Fill
    };
    Draw {
        face,
        size: rng.pick(&[8.0, 12.0, 13.5, 16.0, 19.5, 20.0, 22.0, 24.0, 28.0, 32.0]),
        mode,
        x: 10.0 + rng.pick(&[0.0, 0.125, 0.25, 0.5, 0.75]),
        scale: rng.pick(&[1.0, 1.0, 1.25, 0.5, 0.75, 1.5, 33.0 / 32.0]),
        // Mostly the atlas; now and then a rotation, which draws outlines directly and bitmap
        // glyphs from the per-frame atlas.
        rotation: if rng.one_in(8) { 0.2 } else { 0.0 },
        weight: rng.pick(&[0, 0, 8192, -16384]),
        reload: false,
        dpr: rng.pick(&[1.0, 1.0, 1.5, 2.0]),
    }
}

/// `theme` moved by less than its keys tell apart, or by little more: sizes and widths inside one
/// 64th or one tenth (the step the atlas used to key them in), on both sides of the half-step
/// where a key rounds, or by f32 noise; x inside one subpixel step; or
/// the same device size through another scale, which adds the noise of dividing by the scale
/// and multiplying by it again; the canvas's device pixel ratio changed; or the fonts added
/// again, which puts the glyphs in new atlas cells.
fn vary(rng: &mut Lcg, theme: Draw) -> Draw {
    let mut draw = theme;
    draw.size += rng.pick(&[
        0.0, 2e-6, -2e-6, 0.005, 0.0078, -0.0078, 0.008, 0.01, -0.01, 0.04, -0.04, 0.049, -0.049, 0.051, 0.09,
    ]);
    if let Mode::Stroke(width) = theme.mode {
        draw.mode = Mode::Stroke(width + rng.pick(&[0.0, 2e-6, -2e-6, 0.0078, 0.008, 0.01, 0.04, -0.04, 0.049, 0.051]));
    }
    draw.x += rng.pick(&[0.0, 1e-4, 0.01, -0.01]);
    if rng.one_in(4) {
        draw.scale = rng.pick(&[1.0, 1.25, 0.75, 1.5, 33.0 / 32.0]);
    }
    if rng.one_in(4) {
        draw.dpr = rng.pick(&[1.0, 1.5, 2.0]);
    }
    draw.reload = rng.one_in(2);
    draw
}

/// Random sequences of glyph runs on one canvas: each run matches itself drawn on a fresh
/// canvas. On a failure, the history is shrunk to the draws it needs and printed with the seed.
#[test]
fn random_glyph_runs_match_a_fresh_canvas() {
    // FEMTOVG_FUZZ_SEED explores other sequences. One seed keeps the test near 5 s in debug; the
    // cell-placement property is swept on the CPU by a_path_glyphs_mask_does_not_depend_on_where_its_cell_is.
    let seed = std::env::var("FEMTOVG_FUZZ_SEED").map_or(0x61f7_c0de_5eed_0001, |seed| seed.parse().unwrap());
    const SEQUENCES: usize = 20;
    const DRAWS: usize = 6;

    let Some((device, queue)) = headless_device() else {
        return;
    };
    random_glyph_runs_from_seed(&device, &queue, seed, SEQUENCES, DRAWS);
}

/// One seed's sequences of `random_glyph_runs_match_a_fresh_canvas`.
fn random_glyph_runs_from_seed(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    seed: u64,
    sequences: usize,
    draws_per: usize,
) {
    let mut rng = Lcg(seed);
    for sequence in 0..sequences {
        // Variations of two themes, so that later draws hit the entries of earlier ones.
        let themes = [random_theme(&mut rng), random_theme(&mut rng)];
        let draws: Vec<Draw> = (0..draws_per)
            .map(|_| {
                let theme = rng.pick(&themes);
                vary(&mut rng, theme)
            })
            .collect();
        let frames = draw_in_turn(device, queue, &draws);
        for (index, (draw, frame)) in draws.iter().zip(&frames).enumerate() {
            let fresh = draw_in_turn(device, queue, &[*draw]);
            let (differing, _) = difference(frame, &fresh[0]);
            if differing == 0 {
                continue;
            }
            // Drop each earlier draw that the difference does not need.
            let mut history = draws[..=index].to_vec();
            let mut i = 0;
            while i + 1 < history.len() {
                let mut shorter = history.clone();
                shorter.remove(i);
                if history_difference(device, queue, &shorter).0 > 0 {
                    history = shorter;
                } else {
                    i += 1;
                }
            }
            let (differing, max) = history_difference(device, queue, &history);
            panic!(
                "seed {seed}, sequence {sequence}, draw {index}: the last draw of\n{history:#?}\n\
                 differs from a fresh canvas in {differing} px, by up to {max}/255"
            );
        }
    }
}

/// A bitmap glyph takes the smallest strike that is not below its size, as FreeType and Skia
/// choose it (Chromium on Linux and Android): at 20.05 px the 24 ppem strike, while CoreText
/// rounds the size first and takes the 20. A size within a 64th above a strike is that size.
#[test]
fn a_bitmap_glyph_takes_the_smallest_strike_not_below_its_size() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    // The strikes of multi_strike_png_glyph_font(), by color.
    let (s20, s24, s32) = ([0, 160, 64], [0, 64, 255], [255, 160, 0]);
    for (size, strike) in [(20.0, s20), (20.005, s20), (20.05, s24), (23.9, s24), (24.05, s32)] {
        let draw = Draw {
            face: Face::Strikes,
            size,
            mode: Mode::Fill,
            x: 10.0,
            scale: 1.0,
            rotation: 0.0,
            weight: 0,
            reload: false,
            dpr: 1.0,
        };
        let frame = &draw_in_turn(&device, &queue, &[draw])[0];
        // The em square stands on the baseline at y = 44 from x = 10: its centre.
        let (x, y) = ((10.0 + size / 2.0) as usize, (44.0 - size / 2.0) as usize);
        let i = (y * W as usize + x) * 4;
        assert_eq!(frame[i..i + 3], strike, "at {size} px");
    }
}
