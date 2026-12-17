//! Tests that drawing text through the glyph atlas does not change the caller's
//! canvas: open layers, state stack, current state and render target.
//! With `swash`, they also check that a glyph is drawn with the mask for its
//! own subpixel offset.

use super::*;
use crate::{
    budgets::MAX_STATE_DEPTH,
    renderer::{CommandType, Vertex},
    LayerEffects, RecordingRenderer,
};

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

/// One glyph mask in the command queue: the atlas image, the cleared rect as
/// `[x0, y0, x1, y1]`, and the vertices of each sample drawn after the clear.
#[derive(Debug, PartialEq)]
struct QueuedMask {
    image: ImageId,
    clear: [f32; 4],
    samples: Vec<Vec<Vertex>>,
}

/// Parses the command queue into the masks drawn on atlas textures, in order.
fn queued_masks(canvas: &TestCanvas) -> Vec<QueuedMask> {
    let textures = canvas.glyph_atlas.glyph_textures.borrow();
    let verts =
        |range: Option<(usize, usize)>| range.map_or(&[][..], |(start, count)| &canvas.verts[start..start + count]);
    let mut atlas = None;
    let mut masks = Vec::new();
    for command in &canvas.commands {
        match command.cmd_type {
            CommandType::SetRenderTarget(target) => {
                atlas = textures
                    .iter()
                    .map(|texture| texture.image_id)
                    .find(|image| target == RenderTarget::Image(*image));
            }
            CommandType::ClearRect { .. } => {
                let Some(image) = atlas else { continue };
                let corners = verts(command.triangles_verts);
                let bound = |pick: fn(&Vertex) -> f32, fold: fn(f32, f32) -> f32| {
                    corners.iter().map(pick).reduce(fold).unwrap()
                };
                masks.push(QueuedMask {
                    image,
                    clear: [
                        bound(|v| v.x, f32::min),
                        bound(|v| v.y, f32::min),
                        bound(|v| v.x, f32::max),
                        bound(|v| v.y, f32::max),
                    ],
                    samples: Vec::new(),
                });
            }
            _ => {
                if let (Some(_), Some(mask)) = (atlas, masks.last_mut()) {
                    let mut sample = verts(command.triangles_verts).to_vec();
                    for drawable in &command.drawables {
                        sample.extend_from_slice(verts(drawable.fill_verts));
                        sample.extend_from_slice(verts(drawable.stroke_verts));
                    }
                    mask.samples.push(sample);
                }
            }
        }
    }
    masks
}

/// Returns a cached glyph's atlas cell in `clear_rect()` coordinates, where y is
/// measured from the bottom of the texture.
fn cell(glyph: &RenderedGlyph) -> [f32; 4] {
    let x0 = glyph.atlas_x as f32;
    let y0 = (TEXTURE_SIZE as u32 - glyph.atlas_y - glyph.height) as f32;
    [x0, y0, x0 + glyph.width as f32, y0 + glyph.height as f32]
}

/// Asserts that every cached glyph has a clear and eight samples queued for its
/// cell. A cached glyph without them would be drawn from an empty cell. Only
/// valid when every cached glyph is a path glyph, as with stroked text.
fn assert_every_cached_glyph_has_its_mask_queued(canvas: &TestCanvas) {
    let masks = queued_masks(canvas);
    let textures = canvas.glyph_atlas.glyph_textures.borrow();
    let margin = GLYPH_MARGIN as f32;
    for glyph in canvas.glyph_atlas.rendered_glyphs.borrow().values().flatten() {
        let [x0, y0, x1, y1] = cell(glyph);
        let cleared = [x0 - margin, y0 - margin, x1 + margin, y1 + margin];
        let image = textures[glyph.texture_index].image_id;
        let mask = masks.iter().find(|mask| mask.image == image && mask.clear == cleared);
        assert!(
            mask.is_some_and(|mask| mask.samples.len() == 8 && mask.samples.iter().all(|sample| !sample.is_empty())),
            "{glyph:?} is cached but has no clear and eight samples queued for {cleared:?}"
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

/// Swash uploads glyphs immediately, but a queued `ClearRect` runs at flush.
/// A clear that overlaps an uploaded glyph would erase it.
#[cfg(all(feature = "swash", feature = "debug_inspector"))]
#[test]
fn no_queued_clear_covers_an_uploaded_glyph() {
    let (mut canvas, font) = canvas();
    let paint = Paint::color(Color::black()).with_font_size(24.0);
    canvas.fill_glyph_run(font, &[], glyphs("Atlas"), &paint).unwrap();

    let rendered = canvas.glyph_atlas.rendered_glyphs.borrow();
    let textures = canvas.glyph_atlas.glyph_textures.borrow();
    assert_eq!(rendered.values().flatten().count(), 5, "every glyph is in the atlas");
    for glyph in rendered.values().flatten() {
        let [left, top, right, bottom] = cell(glyph);
        let image = textures[glyph.texture_index].image_id;
        for mask in queued_masks(&canvas).iter().filter(|mask| mask.image == image) {
            let [x0, y0, x1, y1] = mask.clear;
            assert!(
                x1 <= left || right <= x0 || y1 <= top || bottom <= y0,
                "ClearRect ({x0}, {y0})..({x1}, {y1}) overlaps the uploaded glyph at ({left}, {top})..({right}, {bottom})"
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
    assert_eq!(at_root[0].samples.len(), 8);
    assert!(at_root[0].samples.iter().all(|sample| !sample.is_empty()));

    for past in [0, 1, 3] {
        assert!(
            masks_at(MAX_STATE_DEPTH + past, past) == at_root,
            "{past} past the limit: mask differs from the one drawn at depth 1"
        );
    }
}

/// All masks for a run are drawn in one switch to the atlas texture and back,
/// before the quad that samples them.
#[test]
fn a_cold_run_visits_the_atlas_once() {
    let (mut canvas, font) = canvas();
    let queued = canvas.commands.len();
    canvas
        .stroke_glyph_run(font, &[], glyphs("Batch"), &stroke_paint())
        .unwrap();

    let atlas = RenderTarget::Image(canvas.glyph_atlas.glyph_textures.borrow()[0].image_id);
    let kinds: String = canvas.commands[queued..]
        .iter()
        .map(|command| match command.cmd_type {
            CommandType::SetRenderTarget(target) if target == atlas => 'A',
            CommandType::SetRenderTarget(RenderTarget::Screen) => 'S',
            CommandType::SetRenderTarget(_) => '?',
            CommandType::ClearRect { .. } => 'c',
            CommandType::Triangles { .. } => 'q',
            _ => 'm',
        })
        .collect();
    let mask = "cmmmmmmmm";
    assert_eq!(kinds, format!("A{}Sq", mask.repeat(5)));
}

/// When a run's masks land in two atlas textures, each mask is drawn on the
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

/// If the debug fill upload fails, the draw returns the error, the texture is
/// not registered and its image is deleted.
#[cfg(feature = "debug_inspector")]
#[test]
fn a_failed_debug_fill_releases_the_new_atlas_texture() {
    let (mut canvas, font) = canvas();
    let paint = Paint::color(Color::black()).with_font_size(24.0);
    let allocated = canvas.renderer.image_allocation_attempts;
    canvas.renderer.fail_image_updates = true;

    let result = keeping_caller_state(&mut canvas, "failed fill", |canvas| {
        canvas.fill_glyph_run(font, &[], glyphs("A"), &paint)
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
                true,
            )
            .unwrap();
        let command = &commands.alpha_glyphs[0];
        let quad = &command.quads[0];

        // The mask that the quad samples is the upload to the quad's atlas cell, without the
        // padding. Its coverage is in the red channel.
        let cell = (
            (quad.s0 * TEXTURE_SIZE as f32).round() as usize,
            (quad.t0 * TEXTURE_SIZE as f32).round() as usize,
        );
        let uploads = &canvas.images.get(command.image_id).unwrap().updates;
        let (_, _, upload) = uploads
            .iter()
            .find(|(x, y, _)| (*x, *y) == cell)
            .expect("Swash should have uploaded a mask to the quad's atlas cell");
        let padding = GLYPH_PADDING as usize;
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

/// Draws glyph 0 of `font_data` at (`x`, `y`) under `transform` and returns the canvas before
/// its flush, with the device positions of the color quad's top left, top right and bottom
/// right corners.
#[cfg(any(feature = "swash", all(feature = "textlayout", feature = "image-loading")))]
fn draw_png_glyph(
    font_data: &[u8],
    font_size: f32,
    (x, y): (f32, f32),
    transform: Transform2D,
) -> (TestCanvas, [[f32; 2]; 3]) {
    use crate::paint::GlyphTexture;

    let mut renderer = RecordingRenderer::default();
    renderer.retain_image_updates = true;
    let text_context = crate::TextContext::default();
    let font = text_context.add_font_mem(font_data).unwrap();
    let mut canvas = Canvas::new_with_text_context(renderer, text_context).unwrap();
    canvas.set_size(1000, 1000, 1.0);
    canvas.set_transform(&transform);
    let paint = Paint::color(Color::black()).with_font_size(font_size);
    canvas
        .fill_glyph_run(font, &[], [PositionedGlyph { x, y, glyph_id: 0 }], &paint)
        .unwrap();

    let quads: Vec<_> = canvas
        .commands
        .iter()
        .filter(|command| matches!(command.glyph_texture, GlyphTexture::ColorTexture(_)))
        .filter_map(|command| command.triangles_verts)
        .collect();
    assert_eq!(quads.len(), 1, "one color quad");
    let (offset, count) = quads[0];
    assert_eq!(count, 6);
    // Its vertices: top left, bottom right, top right, then the second triangle.
    let corner = |index: usize| {
        let vertex: &Vertex = &canvas.verts[offset + index];
        [vertex.x, vertex.y]
    };
    let corners = [corner(0), corner(2), corner(1)];
    (canvas, corners)
}

/// The only glyph in an atlas of `canvas`, the ephemeral one if it has one.
#[cfg(any(feature = "swash", all(feature = "textlayout", feature = "image-loading")))]
fn only_rendered_glyph(canvas: &TestCanvas) -> (RenderedGlyph, ImageId) {
    let atlas = canvas.ephemeral_glyph_atlas.as_ref().unwrap_or(&canvas.glyph_atlas);
    let glyphs: Vec<_> = atlas.rendered_glyphs.borrow().values().flatten().copied().collect();
    assert_eq!(glyphs.len(), 1);
    let image_id = atlas.glyph_textures.borrow()[glyphs[0].texture_index].image_id;
    (glyphs[0], image_id)
}

/// A PNG glyph is drawn at the whole size nearest its size, not the next larger one, with
/// its bottom left corner at the nearest pixel corner: CoreText draws a color emoji so.
#[cfg(any(feature = "swash", all(feature = "textlayout", feature = "image-loading")))]
#[test]
fn a_png_glyph_is_drawn_at_its_nearest_whole_size_from_a_snapped_corner() {
    // A 36 by 24 pixel bitmap at 24 ppem, its corner 3 pixels right of and 5 below the origin.
    // At 30.4 px it is 45.6 by 30.4 pixels, its corner 3.8 right of and 6.33 below the origin.
    let font = test_fonts::offset_png_glyph_font();
    // The pen's x is rounded to a quarter pixel, and the corner from there.
    for (pen_x, left) in [(50.0, 54.0), (50.3, 54.0), (50.4, 55.0), (50.9, 55.0)] {
        let (_, [top_left, _, bottom_right]) = draw_png_glyph(&font, 30.4, (pen_x, 100.0), Transform2D::identity());
        let padding = GLYPH_PADDING as f32;
        let bitmap = [
            top_left[0] + padding,
            top_left[1] + padding,
            bottom_right[0] - padding,
            bottom_right[1] - padding,
        ];
        assert_eq!(bitmap, [left, 76.0, left + 46.0, 106.0], "pen at x {pen_x}");
    }
}

/// The font named Apple Color Emoji is drawn an eighth of an em below the origin in its
/// `sbix` table, as CoreText draws the system's; a font of another name is not.
#[cfg(any(feature = "swash", all(feature = "textlayout", feature = "image-loading")))]
#[test]
fn apple_color_emoji_is_drawn_an_eighth_of_an_em_below_its_origin() {
    for (family, drop) in [("Apple Color Emoji", 6.0), ("Another Color Emoji", 0.0)] {
        let font = test_fonts::png_glyph_font_named(family);
        let (_, [top_left, _, bottom_right]) = draw_png_glyph(&font, 48.0, (50.0, 100.0), Transform2D::identity());
        let padding = GLYPH_PADDING as f32;
        let bitmap = [
            top_left[0] + padding,
            top_left[1] + padding,
            bottom_right[0] - padding,
            bottom_right[1] - padding,
        ];
        assert_eq!(bitmap, [50.0, 52.0 + drop, 98.0, 100.0 + drop], "{family}");
    }
}

/// A PNG glyph drawn away from its strike's size is resized with a filter: an edge inside
/// the bitmap comes out blended, not as whole texels of either side.
#[cfg(any(feature = "swash", all(feature = "textlayout", feature = "image-loading")))]
#[test]
fn a_png_glyph_is_resized_with_a_filter() {
    // 24 texels at 24 ppem drawn at 33 px: the edge between the halves falls inside a texel.
    let font = test_fonts::half_opaque_png_glyph_font();
    let (canvas, _) = draw_png_glyph(&font, 33.0, (50.0, 100.0), Transform2D::identity());
    let (_, image_id) = only_rendered_glyph(&canvas);
    let uploads = &canvas.images.get(image_id).unwrap().updates;
    let (_, _, upload) = uploads.last().expect("the bitmap's upload");
    let alphas: Vec<u8> = upload.pixels().map(|pixel| pixel.a).collect();
    assert!(alphas.contains(&255) && alphas.contains(&0));
    assert!(
        alphas.iter().any(|alpha| (64..192).contains(alpha)),
        "the edge between the halves should be blended"
    );
    // Colors stay premultiplied through the resize.
    assert!(upload
        .pixels()
        .all(|pixel| pixel.r <= pixel.a && pixel.g <= pixel.a && pixel.b <= pixel.a));
}

/// Past the atlas route (here a rotation, and a size above 92 px on the device), a PNG glyph
/// is baked at its size on the device into an atlas that is sampled linearly, and its quad
/// keeps that size. The glyph atlas itself stays NEAREST.
#[cfg(any(feature = "swash", all(feature = "textlayout", feature = "image-loading")))]
#[test]
fn a_png_glyph_drawn_through_a_transform_is_baked_at_its_device_size() {
    let font = test_fonts::png_glyph_font();
    let flags = |canvas: &TestCanvas, image_id| canvas.images.info(image_id).unwrap().flags();
    let length = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let padded = |side: f32| side + 2.0 * GLYPH_PADDING as f32;

    let mut rotated = Transform2D::scaling(3.0, 3.0);
    rotated.rotate(0.5);
    rotated.translate(300.0, 300.0);
    let (canvas, [top_left, top_right, bottom_right]) = draw_png_glyph(&font, 24.0, (10.0, 20.0), rotated);
    assert!(canvas.ephemeral_glyph_atlas.is_some());
    let (glyph, image_id) = only_rendered_glyph(&canvas);
    assert_eq!((glyph.width as f32, glyph.height as f32), (padded(72.0), padded(72.0)));
    assert!(!flags(&canvas, image_id).contains(ImageFlags::NEAREST));
    assert!((length(top_left, top_right) - padded(72.0)).abs() < 1e-3);
    assert!((length(top_right, bottom_right) - padded(72.0)).abs() < 1e-3);

    // A scale and a translation: the quad lies on whole pixels, one texel to a pixel.
    let mut scaled = Transform2D::scaling(5.0, 5.0);
    scaled.translate(7.3, 0.0);
    let (canvas, [top_left, _, bottom_right]) = draw_png_glyph(&font, 24.0, (10.0, 40.0), scaled);
    assert!(canvas.ephemeral_glyph_atlas.is_some());
    let (glyph, image_id) = only_rendered_glyph(&canvas);
    assert_eq!(glyph.width as f32, padded(120.0));
    assert!(!flags(&canvas, image_id).contains(ImageFlags::NEAREST));
    let padding = GLYPH_PADDING as f32;
    // The pen is at x 57.3, y 200 on the device.
    assert_eq!(
        [top_left, bottom_right],
        [[57.0 - padding, 80.0 - padding], [177.0 + padding, 200.0 + padding]]
    );

    let (canvas, _) = draw_png_glyph(&font, 24.0, (10.0, 40.0), Transform2D::identity());
    assert!(canvas.ephemeral_glyph_atlas.is_none());
    let (_, image_id) = only_rendered_glyph(&canvas);
    assert!(flags(&canvas, image_id).contains(ImageFlags::NEAREST));
}

/// Under a mirroring transform a PNG glyph's triangles keep facing the viewer; the renderers
/// cull the ones that face away.
#[cfg(any(feature = "swash", all(feature = "textlayout", feature = "image-loading")))]
#[test]
fn a_mirrored_png_glyph_keeps_its_winding() {
    let font = test_fonts::png_glyph_font();
    // Twice the signed area of the quad's first triangle: top left, bottom right, top right.
    let winding = |transform: Transform2D| {
        let (_, [a, c, b]) = draw_png_glyph(&font, 24.0, (10.0, 40.0), transform);
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    };
    let mut mirrored = Transform2D::scaling(-1.0, 1.0);
    mirrored.translate(500.0, 0.0);
    let upright = winding(Transform2D::identity());
    assert!(upright != 0.0);
    assert_eq!(winding(mirrored).signum(), upright.signum());
}

/// A path glyph's mask is the same image wherever its atlas cell is: the vertices it is drawn
/// with, less the cell's corner, do not depend on the cell. Tessellated where the cell is, they
/// rounded to the f32 steps of their distance from the texture's corner, which change at each
/// power of two, and a sample on an edge could flip. Swept over glyphs of three fonts, sizes,
/// fills and strokes, and cells in every power-of-two range of the atlas.
#[test]
fn a_path_glyphs_mask_does_not_depend_on_where_its_cell_is() {
    let fonts: [&[u8]; 3] = [
        FONT,
        include_bytes!("../../examples/assets/entypo.ttf"),
        include_bytes!("../../examples/assets/amiri-regular.ttf"),
    ];
    // Sizes from 8 to 96 px, some of them a few 64ths off a whole size.
    let sizes = [8.0, 11.015625, 16.5, 23.984375, 40.0, 96.0];
    // Strokes take their own widths; a fill none.
    let modes = [
        (RenderMode::Fill, 0.0),
        (RenderMode::Stroke, 1.0),
        (RenderMode::Stroke, 2.53125),
    ];
    // Cell corners whose glyphs fall in different power-of-two ranges: [0, 32), [32, 64), [64, 128),
    // [128, 256) and [256, 512), the whole texture.
    let corners = [(0, 0), (29, 3), (61, 60), (125, 127), (253, 250), (380, 420)];
    let padding = GLYPH_PADDING + GLYPH_MARGIN;

    let (mut canvas, _) = canvas();
    let image = canvas
        .create_image_empty(TEXTURE_SIZE, TEXTURE_SIZE, PixelFormat::Rgba8, ImageFlags::empty())
        .unwrap();
    let text_context = canvas.text_context.clone();
    let mut checked = 0;
    for data in fonts {
        let font_id = RefCell::borrow_mut(&text_context).add_font_mem(data).unwrap();
        let glyph_count = swash::FontRef::from_index(data, 0).unwrap().metrics(&[]).glyph_count;
        let step = usize::from(glyph_count / 110).max(1);
        for (n, glyph_id) in (0..glyph_count).step_by(step).enumerate() {
            let context = RefCell::borrow(&text_context);
            let font = context.font(font_id).unwrap();
            let face = font.face_ref_with_normalized_coords(&[]);
            // Three sizes for each glyph, in turn, and every mode.
            for size in [0, 2, 4].map(|k| sizes[(n + k) % sizes.len()]) {
                for (mode, width) in modes {
                    let Some(glyph) = font.glyph(&face, glyph_id, &[]) else {
                        continue;
                    };
                    if glyph.path.is_none() {
                        continue;
                    }
                    // The cell and origin place_glyph() gives the glyph.
                    let scale = font.scale(size);
                    let metrics = glyph.metrics.clone();
                    let margin = (width / 2.0f32).ceil();
                    let cell_width = (metrics.width * scale).ceil() as u32 + 1 + 2 * margin as u32 + 2 * padding;
                    let cell_height = (metrics.height * scale).ceil() as u32 + 2 * margin as u32 + 2 * padding;
                    let origin = (
                        -(metrics.bearing_x * scale).round() + margin + padding as f32 + 0.25,
                        cell_height as f32 - (metrics.bearing_y * scale).round() - margin - padding as f32,
                    );
                    let mut first: Option<Vec<[f32; 4]>> = None;
                    for (x, y) in corners {
                        if x + cell_width > TEXTURE_SIZE as u32 || y + cell_height > TEXTURE_SIZE as u32 {
                            continue;
                        }
                        let mask = PendingMask {
                            path: std::cell::Ref::map(std::cell::Ref::clone(&glyph), |g| g.path.as_ref().unwrap()),
                            image_id: image,
                            cell: (x, y, cell_width, cell_height),
                            origin,
                            scale,
                            line_width: width / scale,
                        };
                        let start = canvas.verts.len();
                        let commands = canvas.commands.len();
                        canvas.save();
                        mask.draw(&mut canvas, mode);
                        canvas.restore();
                        let local: Vec<[f32; 4]> = canvas.verts[start..]
                            .iter()
                            .map(|v| [v.x - x as f32, v.y - y as f32, v.u, v.v])
                            .collect();
                        canvas.verts.truncate(start);
                        canvas.commands.truncate(commands);
                        match &first {
                            None => first = Some(local),
                            Some(first) => assert!(
                                *first == local,
                                "glyph {glyph_id} of font {font_id:?} at {size} px, {mode:?} {width}: the mask in \
                                 the cell at ({x}, {y}) differs from the one in the first cell"
                            ),
                        }
                        checked += 1;
                    }
                }
            }
        }
    }
    eprintln!("{checked} masks compared");
    assert!(checked > 4000, "only {checked} masks compared");
}
