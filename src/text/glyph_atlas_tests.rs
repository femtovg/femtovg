//! Tests that drawing text through the glyph atlas does not change the caller's
//! canvas: open layers, state stack, current state and render target.
//! With `swash`, they also check that a glyph is drawn with the mask for its
//! own subpixel offset.

use super::*;
use crate::{budgets::MAX_STATE_DEPTH, renderer::CommandType, Color, LayerEffects, RecordingRenderer, RenderTarget};

const FONT: &[u8] = include_bytes!("../../examples/assets/RobotoFlex-VariableFont.ttf");

type TestCanvas = Canvas<RecordingRenderer>;

fn canvas() -> (TestCanvas, FontId) {
    let mut canvas = Canvas::new(RecordingRenderer::default()).unwrap();
    canvas.set_size(400, 200, 1.0);
    let font = canvas.text_context.borrow_mut().add_font_mem(FONT).unwrap();
    (canvas, font)
}

/// Returns a glyph run for `text`: one glyph per character, 30px apart.
fn glyphs(text: &str) -> Vec<PositionedGlyph> {
    let charmap = swash::FontRef::from_index(FONT, 0).unwrap().charmap();
    text.chars()
        .enumerate()
        .map(|(index, c)| PositionedGlyph {
            x: 10.0 + 30.0 * index as f32,
            y: 70.0,
            glyph_id: charmap.map(c),
        })
        .collect()
}

/// The render target the test draws text on.
#[derive(Clone, Copy, Debug)]
enum Target {
    Screen,
    Image,
    Layer,
}

const TARGETS: [Target; 3] = [Target::Screen, Target::Image, Target::Layer];

/// Sets non-default state (a saved level, transform, alpha, scissor and blend
/// mode) and switches to `target`.
fn enter(canvas: &mut TestCanvas, target: Target) {
    canvas.save();
    canvas.translate(7.0, 11.0);
    canvas.set_global_alpha(0.5);
    canvas.scissor(0.0, 0.0, 300.0, 150.0);
    canvas.global_composite_operation(crate::CompositeOperation::Lighter);
    match target {
        Target::Screen => {}
        Target::Image => {
            let image = canvas
                .create_image_empty(400, 200, PixelFormat::Rgba8, ImageFlags::empty())
                .unwrap();
            canvas.set_render_target(RenderTarget::Image(image));
        }
        Target::Layer => {
            assert!(canvas.begin_layer(&LayerEffects::new()));
            assert!(matches!(canvas.current_render_target, RenderTarget::Image(_)));
        }
    }
}

/// Snapshot of the canvas state that a text draw must not change.
#[derive(Debug, PartialEq)]
struct CallerState {
    /// Debug output of the open layers.
    layers: String,
    /// Lengths of the state stack and of the overflow list.
    depth: (usize, usize),
    /// Debug output of the current state.
    state: String,
    /// `Canvas::current_render_target`.
    target: RenderTarget,
    /// The last render target set in the command queue.
    queued_target: RenderTarget,
}

impl CallerState {
    fn of(canvas: &TestCanvas) -> Self {
        Self {
            layers: format!("{:?}", canvas.layers),
            depth: (canvas.state_stack.len(), canvas.overflow.len()),
            state: format!("{:?}", canvas.state()),
            target: canvas.current_render_target,
            queued_target: canvas
                .commands
                .iter()
                .rev()
                .find_map(|command| match command.cmd_type {
                    CommandType::SetRenderTarget(target) => Some(target),
                    _ => None,
                })
                .unwrap_or(RenderTarget::Screen),
        }
    }
}

/// Runs `draw` and asserts that `CallerState` is the same before and after.
fn keeping_caller_state<R>(canvas: &mut TestCanvas, context: &str, draw: impl FnOnce(&mut TestCanvas) -> R) -> R {
    let before = CallerState::of(canvas);
    let result = draw(canvas);
    assert_eq!(CallerState::of(canvas), before, "{context}");
    result
}

/// One glyph mask in the command queue: the atlas image, the texels written as
/// `[x, y, width, height]`, and the outline's edges.
#[derive(Debug, PartialEq)]
struct QueuedMask {
    image: ImageId,
    rect: [u16; 4],
    edges: Vec<[f32; 4]>,
}

/// The masks queued for atlas textures, in order.
fn queued_masks(canvas: &TestCanvas) -> Vec<QueuedMask> {
    let mut queued = Vec::new();
    for command in &canvas.commands {
        if let CommandType::CoverageMasks { image, masks } = &command.cmd_type {
            queued.extend(masks.cells.iter().map(|cell| {
                let (first, count) = cell.edges;
                QueuedMask {
                    image: *image,
                    rect: cell.rect,
                    edges: masks.edges[first as usize..(first + count) as usize].to_vec(),
                }
            }));
        }
    }
    queued
}

/// A cached glyph's atlas cell with its margin, as a mask's rect: `[x, y, width, height]`.
fn cell(glyph: &RenderedGlyph) -> [u16; 4] {
    [
        glyph.atlas_x - GLYPH_MARGIN,
        glyph.atlas_y - GLYPH_MARGIN,
        glyph.width + 2 * GLYPH_MARGIN,
        glyph.height + 2 * GLYPH_MARGIN,
    ]
    .map(|v| v as u16)
}

/// Asserts that every cached glyph has a mask with edges queued for its cell. A cached glyph
/// without one would be drawn from an empty cell. Only valid when every cached glyph is a
/// path glyph, as with stroked text.
fn assert_every_cached_glyph_has_its_mask_queued(canvas: &TestCanvas) {
    let masks = queued_masks(canvas);
    let textures = canvas.glyph_atlas.glyph_textures.borrow();
    for glyph in canvas.glyph_atlas.rendered_glyphs.borrow().values().flatten() {
        let rect = cell(glyph);
        let image = textures[glyph.texture_index].image_id;
        let mask = masks.iter().find(|mask| mask.image == image && mask.rect == rect);
        assert!(
            mask.is_some_and(|mask| !mask.edges.is_empty()),
            "{glyph:?} is cached but has no mask with edges queued for {rect:?}"
        );
    }
}

fn stroke_paint() -> Paint {
    Paint::color(Color::black()).with_font_size(24.0).with_line_width(1.5)
}

/// A stroke wide enough that "." still fits in an atlas texture but "W" does not.
fn oversized_stroke_paint() -> Paint {
    Paint::color(Color::black()).with_font_size(40.0).with_line_width(480.0)
}

/// Swash uploads glyphs as they are placed, and a queued mask is written when the frame is
/// drawn: one that overlaps an uploaded glyph would overwrite it.
#[cfg(feature = "swash")]
#[test]
fn no_queued_mask_covers_an_uploaded_glyph() {
    let (mut canvas, font) = canvas();
    let paint = Paint::color(Color::black()).with_font_size(24.0);
    canvas.fill_glyph_run(font, &[], glyphs("Atlas"), &paint).unwrap();
    canvas
        .stroke_glyph_run(font, &[], glyphs("Atlas"), &stroke_paint())
        .unwrap();

    let rendered = canvas.glyph_atlas.rendered_glyphs.borrow();
    let textures = canvas.glyph_atlas.glyph_textures.borrow();
    let masks = queued_masks(&canvas);
    assert_eq!(rendered.values().flatten().count(), 10, "every glyph is in the atlas");
    assert_eq!(masks.len(), 5, "the strokes are masks, the fills swash's uploads");
    for glyph in rendered.values().flatten() {
        let [left, top, width, height] = cell(glyph);
        let image = textures[glyph.texture_index].image_id;
        for mask in masks
            .iter()
            .filter(|mask| mask.image == image && mask.rect != cell(glyph))
        {
            let [x, y, w, h] = mask.rect;
            assert!(
                x + w <= left || left + width <= x || y + h <= top || top + height <= y,
                "the mask at {:?} overlaps the glyph at {:?}",
                mask.rect,
                cell(glyph)
            );
        }
    }
}

/// Stroked text is used because it takes the path-glyph code in every feature set.
#[test]
fn stroking_text_keeps_the_callers_state() {
    for target in TARGETS {
        let (mut canvas, font) = canvas();
        enter(&mut canvas, target);
        for atlas in ["cold", "warm"] {
            keeping_caller_state(&mut canvas, &format!("{target:?}, {atlas} atlas"), |canvas| {
                canvas
                    .stroke_glyph_run(font, &[], glyphs("Atlas"), &stroke_paint())
                    .unwrap();
            });
        }
        assert_eq!(queued_masks(&canvas).len(), 5, "the cold draw queued every mask");
        assert_every_cached_glyph_has_its_mask_queued(&canvas);
    }
}

/// A run where "." fits in the atlas and "W" then fails as too large. The draw
/// returns the error, the caller's canvas is unchanged, and the mask for "."
/// is still queued, so the next draw of "." uses the cached glyph.
#[test]
fn a_failed_draw_keeps_the_callers_state_and_the_masks_placed_before_it() {
    let paint = oversized_stroke_paint();

    for target in TARGETS {
        for warm in [false, true] {
            let context = format!("{target:?}, {} atlas", if warm { "warm" } else { "cold" });
            let (mut canvas, font) = canvas();
            if warm {
                canvas
                    .stroke_glyph_run(font, &[], glyphs("Atlas"), &stroke_paint())
                    .unwrap();
            }
            let cached = canvas.glyph_atlas.rendered_glyphs.borrow().len();
            enter(&mut canvas, target);

            let result = keeping_caller_state(&mut canvas, &context, |canvas| {
                canvas.stroke_glyph_run(font, &[], glyphs(".W"), &paint)
            });

            assert!(
                matches!(result, Err(ErrorKind::FontSizeTooLargeForAtlas)),
                "{context}: {result:?}"
            );
            assert_eq!(
                canvas.glyph_atlas.rendered_glyphs.borrow().len(),
                cached + 1,
                "{context}: \".\" was placed before \"W\" failed"
            );
            assert_every_cached_glyph_has_its_mask_queued(&canvas);

            let queued = canvas.commands.len();
            keeping_caller_state(&mut canvas, &context, |canvas| {
                canvas.stroke_glyph_run(font, &[], glyphs("."), &paint).unwrap();
            });
            assert_eq!(
                canvas.commands.len() - queued,
                1,
                "{context}: the next draw should queue only the glyph quad"
            );
        }
    }
}

/// Returns a canvas with `depth` saved levels, `past` of them beyond `MAX_STATE_DEPTH`.
fn canvas_at_depth(depth: usize, past: usize) -> (TestCanvas, FontId) {
    let (mut canvas, font) = canvas();
    while canvas.state_stack.len() + canvas.overflow.len() < depth {
        canvas.save();
    }
    assert_eq!((canvas.state_stack.len(), canvas.overflow.len()), (depth - past, past));
    (canvas, font)
}

/// A mask is cached, so it has to be drawn correctly even when the state stack
/// is at or past `MAX_STATE_DEPTH`, where the caller's own draws are dropped.
/// The caller's canvas is unchanged there too.
#[test]
fn stroking_text_at_the_depth_limit_draws_the_mask_and_keeps_the_callers_state() {
    let masks_at = |depth: usize, past: usize| {
        let (mut canvas, font) = canvas_at_depth(depth, past);
        keeping_caller_state(&mut canvas, &format!("{past} past the limit"), |canvas| {
            // The second draw finds the glyph cached.
            for _ in 0..2 {
                canvas
                    .stroke_glyph_run(font, &[], glyphs("g"), &stroke_paint())
                    .unwrap();
            }
        });
        queued_masks(&canvas)
    };
    let at_root = masks_at(1, 0);
    assert_eq!(at_root.len(), 1);
    assert!(!at_root[0].edges.is_empty());

    for past in [0, 1, 3] {
        assert!(
            masks_at(MAX_STATE_DEPTH + past, past) == at_root,
            "{past} past the limit: mask differs from the one drawn at depth 1"
        );
    }
}

/// All masks for a run are queued as one command, before the quad that samples them, and
/// the render target is not switched for them.
#[test]
fn a_cold_run_queues_its_masks_as_one_command() {
    let (mut canvas, font) = canvas();
    let queued = canvas.commands.len();
    canvas
        .stroke_glyph_run(font, &[], glyphs("Batch"), &stroke_paint())
        .unwrap();

    let kinds: String = canvas.commands[queued..]
        .iter()
        .map(|command| match &command.cmd_type {
            CommandType::CoverageMasks { masks, .. } if masks.cells.len() == 5 => 'M',
            CommandType::Triangles { .. } => 'q',
            _ => '?',
        })
        .collect();
    assert_eq!(kinds, "Mq");
}

/// A frame's runs add their masks to the command the first one queued for the texture: a
/// renderer pays for each command with passes of its own.
#[test]
fn the_runs_of_a_frame_queue_a_textures_masks_as_one_command() {
    let (mut canvas, font) = canvas();
    for text in ["Batch", "Other", "Batch"] {
        canvas
            .stroke_glyph_run(font, &[], glyphs(text), &stroke_paint())
            .unwrap();
    }
    let commands: Vec<_> = canvas
        .commands
        .iter()
        .filter_map(|command| match &command.cmd_type {
            CommandType::CoverageMasks { image, masks } => Some((*image, masks.cells.len())),
            _ => None,
        })
        .collect();
    // B a t c h O e r: "Other" shares t and h, and the second "Batch" is cached.
    assert_eq!(commands.len(), 1, "{commands:?}");
    assert_eq!(commands[0].1, 8);
    assert_every_cached_glyph_has_its_mask_queued(&canvas);

    // The next frame starts a command of its own.
    canvas.flush_to_output(());
    canvas
        .stroke_glyph_run(font, &[], glyphs("Nix"), &stroke_paint())
        .unwrap();
    assert_eq!(queued_masks(&canvas).len(), 3);
}

/// Fills `letter` at `size` and returns how many masks the draw queued.
#[cfg(not(feature = "swash"))]
fn fill_at(canvas: &mut TestCanvas, font: FontId, letter: char, size: f32) -> usize {
    let queued = queued_masks(canvas).len();
    let paint = Paint::color(Color::black()).with_font_size(size);
    canvas
        .fill_glyph_run(font, &[], glyphs(&letter.to_string()), &paint)
        .unwrap();
    queued_masks(canvas).len() - queued
}

/// Sixty sizes of one letter near 85 px: more masks than one texture holds.
#[cfg(not(feature = "swash"))]
fn sizes() -> impl Iterator<Item = f32> {
    (0..60).map(|step| 82.0 + step as f32 * 0.1)
}

/// The atlas keeps `MASK_TEXTURES_KEPT` mask textures: past them the one drawn from longest
/// ago starts over, and a glyph that was in it is made again when it is next drawn.
#[cfg(not(feature = "swash"))]
#[test]
fn the_mask_texture_drawn_from_longest_ago_starts_over() {
    let (mut canvas, font) = canvas();
    let letters: Vec<char> = ('a'..='z').chain('A'..='Z').collect();
    // Each frame draws a letter of its own and fills a texture or more.
    for &letter in &letters[..2 * MASK_TEXTURES_KEPT] {
        for size in sizes() {
            assert_eq!(fill_at(&mut canvas, font, letter, size), 1);
        }
        canvas.flush_to_output(());
    }
    assert_eq!(canvas.glyph_atlas.glyph_textures.borrow().len(), MASK_TEXTURES_KEPT);
    let last = letters[2 * MASK_TEXTURES_KEPT - 1];
    assert_eq!(
        fill_at(&mut canvas, font, last, 82.0),
        0,
        "the last frame's glyphs are known"
    );
    assert_eq!(
        fill_at(&mut canvas, font, 'a', 82.0),
        1,
        "the first frame's are made again"
    );
    assert_eq!(fill_at(&mut canvas, font, 'a', 82.0), 0, "and then known");
}

/// A frame that draws from more textures than the atlas keeps has them all: none of them
/// starts over under the frame's own draws.
#[cfg(not(feature = "swash"))]
#[test]
fn a_frame_keeps_every_texture_it_draws_from() {
    let (mut canvas, font) = canvas();
    let letters: Vec<char> = ('a'..='z').chain('A'..='Z').collect();
    let mut drawn = 0;
    while canvas.glyph_atlas.glyph_textures.borrow().len() <= MASK_TEXTURES_KEPT {
        for size in sizes() {
            assert_eq!(fill_at(&mut canvas, font, letters[drawn], size), 1);
        }
        drawn += 1;
    }
    for &letter in &letters[..drawn] {
        for size in sizes() {
            assert_eq!(
                fill_at(&mut canvas, font, letter, size),
                0,
                "{letter} at {size} px is still known"
            );
        }
    }
}

/// When a run's masks land in two atlas textures, each mask is queued for the
/// texture its glyph was placed in.
#[test]
fn a_run_spilling_into_a_second_atlas_texture_draws_each_mask_on_its_own() {
    let (mut canvas, font) = canvas();
    canvas
        .stroke_glyph_run(font, &[], glyphs(".,"), &oversized_stroke_paint())
        .unwrap();

    assert_eq!(canvas.glyph_atlas.glyph_textures.borrow().len(), 2);
    let masks = queued_masks(&canvas);
    assert_eq!(masks.len(), 2);
    assert_ne!(masks[0].image, masks[1].image);
    assert_every_cached_glyph_has_its_mask_queued(&canvas);
    assert_eq!(canvas.current_render_target, RenderTarget::Screen);
}

/// If the debug fill upload of a texture of color glyphs fails, the draw returns the error,
/// the texture is not registered and its image is deleted.
#[cfg(all(
    feature = "debug_inspector",
    debug_assertions,
    any(feature = "swash", feature = "image-loading")
))]
#[test]
fn a_failed_debug_fill_releases_the_new_atlas_texture() {
    let (mut canvas, _) = canvas();
    let font = canvas
        .text_context
        .borrow_mut()
        .add_font_mem(&test_fonts::png_glyph_font())
        .unwrap();
    let paint = Paint::color(Color::black()).with_font_size(24.0);
    let allocated = canvas.renderer.image_allocation_attempts;
    canvas.renderer.fail_image_updates = true;

    let result = keeping_caller_state(&mut canvas, "failed fill", |canvas| {
        let glyph = PositionedGlyph {
            x: 40.0,
            y: 70.0,
            glyph_id: 0,
        };
        canvas.fill_glyph_run(font, &[], [glyph], &paint)
    });

    assert!(matches!(result, Err(ErrorKind::UnknownError)), "{result:?}");
    assert!(canvas.glyph_atlas.glyph_textures.borrow().is_empty());
    assert!(canvas.glyph_atlas.rendered_glyphs.borrow().is_empty());
    canvas.flush_to_output(());
    assert_eq!(canvas.renderer.image_allocation_attempts - allocated, 1);
    assert_eq!(
        canvas.renderer.image_deletion_count, 1,
        "the texture's image is released"
    );
}

/// If the upload of a PNG glyph fails, the draw returns the error and the
/// caller's canvas is unchanged.
#[cfg(all(feature = "textlayout", feature = "image-loading"))]
#[test]
fn a_failed_png_glyph_upload_fails_the_draw_and_keeps_the_callers_state() {
    let paint = stroke_paint();
    let canvas_with_png_font = || {
        let (canvas, font) = canvas();
        let png_font = canvas
            .text_context
            .borrow_mut()
            .add_font_mem(&test_fonts::png_glyph_font())
            .unwrap();
        (canvas, font, png_font)
    };
    // Glyph 0 is the only glyph in `png_glyph_font()`.
    let png_glyph = || {
        [PositionedGlyph {
            x: 40.0,
            y: 70.0,
            glyph_id: 0,
        }]
    };

    let (mut canvas, _, png_font) = canvas_with_png_font();
    canvas.stroke_glyph_run(png_font, &[], png_glyph(), &paint).unwrap();
    let cached: Vec<bool> = canvas
        .glyph_atlas
        .rendered_glyphs
        .borrow()
        .values()
        .flatten()
        .map(|glyph| glyph.color_glyph)
        .collect();
    assert_eq!(cached, [true], "the PNG glyph is uploaded as an image");

    for target in TARGETS {
        let (mut canvas, font, png_font) = canvas_with_png_font();
        // Draw once so the atlas texture exists before uploads start failing.
        // Otherwise, with debug_inspector, the texture's debug fill would fail first.
        canvas.stroke_glyph_run(font, &[], glyphs("g"), &paint).unwrap();
        enter(&mut canvas, target);
        canvas.renderer.fail_image_updates = true;

        let result = keeping_caller_state(&mut canvas, &format!("{target:?}"), |canvas| {
            canvas.stroke_glyph_run(png_font, &[], png_glyph(), &paint)
        });

        assert!(matches!(result, Err(ErrorKind::UnknownError)), "{target:?}: {result:?}");
        assert_eq!(
            canvas.glyph_atlas.rendered_glyphs.borrow().len(),
            1,
            "only \"g\" is cached"
        );
        assert_every_cached_glyph_has_its_mask_queued(&canvas);
    }
}

/// Without swash, a PNG glyph drawn at its strike's size is uploaded inside the 1-texel padding
/// of the cell its quad samples, so the padding stays blank and the glyph is drawn at the size
/// of its bitmap.
#[cfg(all(feature = "textlayout", feature = "image-loading", not(feature = "swash")))]
#[test]
fn png_glyphs_are_uploaded_inside_the_padding_of_their_cell() {
    let (mut canvas, _) = canvas();
    canvas.renderer.retain_image_updates = true;
    let png_font = canvas
        .text_context
        .borrow_mut()
        .add_font_mem(&test_fonts::png_glyph_font())
        .unwrap();
    // The font's only strike is 24 ppem, and its PNG is 24 by 24 pixels of one opaque color.
    let paint = Paint::color(Color::black()).with_font_size(24.0);
    let glyph = PositionedGlyph {
        x: 40.0,
        y: 70.0,
        glyph_id: 0,
    };
    canvas.fill_glyph_run(png_font, &[], [glyph], &paint).unwrap();

    let rendered = *canvas
        .glyph_atlas
        .rendered_glyphs
        .borrow()
        .values()
        .flatten()
        .next()
        .unwrap();
    let image_id = canvas.glyph_atlas.glyph_textures.borrow()[rendered.texture_index].image_id;
    let padding = GLYPH_PADDING as usize;
    let inside_padding = (rendered.atlas_x as usize + padding, rendered.atlas_y as usize + padding);
    let uploads = &canvas.images.get(image_id).unwrap().updates;
    let (_, _, upload) = uploads
        .iter()
        .find(|(x, y, _)| (*x, *y) == inside_padding)
        .expect("the PNG should be uploaded inside the padding of its cell");
    assert_eq!(
        (rendered.width, rendered.height),
        (24 + 2 * GLYPH_PADDING, 24 + 2 * GLYPH_PADDING)
    );
    assert_eq!((upload.width(), upload.height()), (24, 24));
    assert!(upload.pixels().all(|pixel| pixel.a == 255));
}

/// Renders a glyph of `FONT` with Swash at `font_size` and subpixel offset `subpixel_x`,
/// with the hinting and format that `render_glyph_swash` uses.
#[cfg(feature = "swash")]
fn swash_image(glyph_id: u16, font_size: f32, subpixel_x: f32) -> swash::scale::image::Image {
    use swash::scale::{Render, ScaleContext, Source};

    let mut context = ScaleContext::new();
    let mut scaler = context
        .builder(swash::FontRef::from_index(FONT, 0).unwrap())
        .size(font_size)
        .hint(true)
        .build();
    Render::new(&[Source::Outline])
        .format(swash::zeno::Format::Alpha)
        .offset(swash::zeno::Vector::new(subpixel_x, 0.0))
        .render(&mut scaler, glyph_id)
        .unwrap()
}

#[cfg(feature = "swash")]
#[test]
fn swash_fill_at_negative_x_uses_the_mask_for_its_subpixel_offset() {
    const FONT_SIZE: f32 = 24.0;
    let (mut canvas, font_id) = canvas();
    canvas.renderer.retain_image_updates = true;
    let glyph_id = swash::FontRef::from_index(FONT, 0).unwrap().charmap().map('g');

    let atlas = canvas.glyph_atlas.clone();
    let text_context = canvas.text_context.clone();
    let text_context = RefCell::borrow(&text_context);
    let font = text_context.font(font_id).unwrap();
    let font_face = font.face_ref_with_normalized_coords(&[]);

    // Each entry is (x, pixel, quarters). x rounded to a quarter of a pixel is
    // `pixel + quarters / 4`, where `pixel` is a whole number. -0.1 rounds to 0.0.
    for (x, pixel, quarters) in [
        (-0.3, -1.0, 3_u8),
        (-0.7, -1.0, 1),
        (0.3, 0.0, 1),
        (5.0, 5.0, 0),
        (-0.96, -1.0, 0),
        (-0.1, 0.0, 0),
        (-2.0, -2.0, 0),
    ] {
        let glyph = PositionedGlyph { x, y: 70.0, glyph_id };
        let commands = atlas
            .render_atlas(
                &mut canvas,
                font_id,
                font,
                &font_face,
                [glyph].into_iter(),
                FONT_SIZE,
                0.0,
                RenderMode::Fill,
                &[],
                None,
            )
            .unwrap();
        let command = &commands.alpha_glyphs[0];
        let quad = &command.quads[0];

        // The mask that the quad samples is the upload to the quad's atlas cell with its margin,
        // without margin and padding. Its coverage is in the red channel.
        let cell = (
            (quad.s0 * TEXTURE_SIZE as f32).round() as usize - GLYPH_MARGIN as usize,
            (quad.t0 * TEXTURE_SIZE as f32).round() as usize - GLYPH_MARGIN as usize,
        );
        let uploads = &canvas.images.get(command.image_id).unwrap().updates;
        let (_, _, upload) = uploads
            .iter()
            .find(|(x, y, _)| (*x, *y) == cell)
            .expect("Swash should have uploaded a mask to the quad's atlas cell");
        let padding = (GLYPH_PADDING + GLYPH_MARGIN) as usize;
        let (width, height) = (upload.width() - 2 * padding, upload.height() - 2 * padding);
        let mask = upload.as_ref().sub_image(padding, padding, width, height);
        let coverage: Vec<u8> = mask.pixels().map(|pixel| pixel.r).collect();

        let expected = swash_image(glyph_id, FONT_SIZE, f32::from(quarters) / 4.0);
        // `assert!`, not `assert_eq!`, so that a failure does not print both pixel arrays.
        assert!(
            (width, coverage) == (expected.placement.width as usize, expected.data),
            "the glyph at x = {x} should sample Swash's image for the subpixel offset {quarters}/4"
        );
        assert_eq!(
            quad.x0,
            pixel + expected.placement.left as f32 - GLYPH_PADDING as f32,
            "left edge of the quad of the glyph at x = {x}"
        );
    }
}

/// The pixel at the center of the image that `fill_glyph_run` uploaded for the atlas entry with
/// this text color: it is uploaded with its padding at the glyph's cell.
#[cfg(feature = "swash")]
fn uploaded_center_pixel(canvas: &TestCanvas, foreground: Option<[u8; 3]>) -> rgb::RGBA8 {
    let rendered = canvas
        .glyph_atlas
        .rendered_glyphs
        .borrow()
        .iter()
        .find(|(id, _)| id.foreground == foreground)
        .and_then(|(_, rendered)| *rendered)
        .expect("the glyph should be in the atlas with this color");
    let image_id = canvas.glyph_atlas.glyph_textures.borrow()[rendered.texture_index].image_id;
    let cell = (rendered.atlas_x as usize, rendered.atlas_y as usize);
    let uploads = &canvas.images.get(image_id).unwrap().updates;
    let (_, _, upload) = uploads
        .iter()
        .rev()
        .find(|(x, y, _)| (*x, *y) == cell)
        .expect("the glyph should be uploaded at its cell");
    upload.buf()[upload.height() / 2 * upload.stride() + upload.width() / 2]
}

/// A color bitmap is decoded with straight alpha and uploaded premultiplied, as the shader expects
/// for every color glyph.
#[cfg(feature = "swash")]
#[test]
fn a_translucent_bitmap_glyph_is_uploaded_premultiplied() {
    let (mut canvas, _) = canvas();
    canvas.renderer.retain_image_updates = true;
    let font = canvas
        .text_context
        .borrow_mut()
        .add_font_mem(&test_fonts::translucent_png_glyph_font())
        .unwrap();
    let paint = Paint::color(Color::black()).with_font_size(24.0);
    let glyph = PositionedGlyph {
        x: 40.0,
        y: 70.0,
        glyph_id: 0,
    };
    canvas.fill_glyph_run(font, &[], [glyph], &paint).unwrap();

    // (255, 0, 64) at alpha 128.
    assert_eq!(uploaded_center_pixel(&canvas, None), rgb::RGBA8::new(128, 0, 32, 128));
}

/// Asserts that `pixel` is a premultiplied color whose channels are 0 or full where `channels`
/// are 0 or 1, and nearly opaque (swash's antialiasing leaves the center a little below 255).
#[cfg(feature = "swash")]
fn assert_layer_color(pixel: rgb::RGBA8, channels: [u8; 3]) {
    assert!(pixel.a > 240, "{pixel:?} is nearly opaque");
    assert_eq!([pixel.r, pixel.g, pixel.b], channels.map(|c| c * pixel.a), "{pixel:?}");
}

/// A color layer that uses the text's color (palette index 0xFFFF) is drawn in the paint's color,
/// opaque, and each color gets its own atlas entry.
#[cfg(feature = "swash")]
#[test]
fn a_color_layer_takes_the_paints_color() {
    let (mut canvas, _) = canvas();
    canvas.renderer.retain_image_updates = true;
    let font = canvas
        .text_context
        .borrow_mut()
        .add_font_mem(&test_fonts::color_layer_font())
        .unwrap();
    let glyph = PositionedGlyph {
        x: 40.0,
        y: 70.0,
        glyph_id: 0,
    };

    // The paint's alpha is left to the shader, so the layer is uploaded opaque.
    let blue = Paint::color(Color::rgba(0, 0, 255, 128)).with_font_size(24.0);
    canvas.fill_glyph_run(font, &[], [glyph.clone()], &blue).unwrap();
    assert_layer_color(uploaded_center_pixel(&canvas, Some([0, 0, 255])), [0, 0, 1]);

    let green = Paint::color(Color::rgb(0, 255, 0)).with_font_size(24.0);
    canvas.fill_glyph_run(font, &[], [glyph], &green).unwrap();
    assert_layer_color(uploaded_center_pixel(&canvas, Some([0, 255, 0])), [0, 1, 0]);

    let cached: Vec<bool> = canvas
        .glyph_atlas
        .rendered_glyphs
        .borrow()
        .values()
        .flatten()
        .map(|glyph| glyph.color_glyph)
        .collect();
    assert_eq!(cached, [true, true], "one color glyph for each text color");
}

/// The atlas never evicts, so a text color animation must not add entries for glyphs that don't
/// take the color: here a color layer with its own color (glyph 0) and a plain glyph (glyph 1).
#[cfg(feature = "swash")]
#[test]
fn only_a_glyph_in_the_texts_color_gets_an_atlas_entry_for_each_color() {
    let (mut canvas, _) = canvas();
    let font = canvas
        .text_context
        .borrow_mut()
        .add_font_mem(&test_fonts::fixed_color_layer_font())
        .unwrap();

    for color in [Color::rgb(0, 0, 255), Color::rgb(0, 255, 0)] {
        let paint = Paint::color(color).with_font_size(24.0);
        let glyphs = [0, 1].map(|glyph_id| PositionedGlyph {
            x: 40.0,
            y: 70.0,
            glyph_id,
        });
        canvas.fill_glyph_run(font, &[], glyphs, &paint).unwrap();
    }

    assert_eq!(canvas.glyph_atlas.rendered_glyphs.borrow().len(), 2);
}

/// A skew draws text as outlines. A glyph of color layers has no outline of its own, so it is
/// drawn as an image like a bitmap glyph instead of not at all.
#[cfg(feature = "swash")]
#[test]
fn a_skewed_color_layer_glyph_is_drawn_as_an_image() {
    let (mut canvas, _) = canvas();
    let font = canvas
        .text_context
        .borrow_mut()
        .add_font_mem(&test_fonts::color_layer_font())
        .unwrap();
    canvas.skew_x(-0.2);
    let paint = Paint::color(Color::black()).with_font_size(24.0);
    let glyph = PositionedGlyph {
        x: 40.0,
        y: 70.0,
        glyph_id: 0,
    };
    canvas.fill_glyph_run(font, &[], [glyph], &paint).unwrap();

    let atlas = canvas
        .ephemeral_glyph_atlas
        .as_ref()
        .expect("the glyph goes to the atlas for images");
    let cached: Vec<bool> = atlas
        .rendered_glyphs
        .borrow()
        .values()
        .flatten()
        .map(|glyph| glyph.color_glyph)
        .collect();
    assert_eq!(cached, [true]);
}

/// Only a mask texture starts over and reads the list of the glyphs placed in it; a texture of
/// color glyphs keeps no list, which would only grow.
#[cfg(any(feature = "swash", feature = "image-loading"))]
#[test]
fn a_color_glyph_texture_keeps_no_list_of_its_glyphs() {
    let (mut canvas, font) = canvas();
    let png_font = canvas
        .text_context
        .borrow_mut()
        .add_font_mem(&test_fonts::png_glyph_font())
        .unwrap();
    let paint = Paint::color(Color::black()).with_font_size(24.0);
    canvas.fill_glyph_run(font, &[], glyphs("g"), &paint).unwrap();
    for x in [40.0, 80.0] {
        let png_glyph = [PositionedGlyph {
            x,
            y: 70.0,
            glyph_id: 0,
        }];
        canvas.fill_glyph_run(png_font, &[], png_glyph, &paint).unwrap();
    }
    let textures = canvas.glyph_atlas.glyph_textures.borrow();
    assert!(textures.iter().any(|texture| texture.color), "a color texture was made");
    for texture in textures.iter() {
        if texture.color {
            assert!(texture.glyphs.is_empty(), "{:?}", texture.glyphs);
        } else {
            assert!(!texture.glyphs.is_empty());
        }
    }
}
