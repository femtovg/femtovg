//! The WGPU backend builds a render pipeline only from fixed-function state -
//! blend, topology, cull mode, stencil and render target - and from whether
//! the draw is under a clip shape, which has a fragment entry point of its
//! own. The shader type and the glyph texture reach the shader through the
//! uniform and the bind group, so a pipeline cache keyed on them built
//! identical pipelines once per shader type, and again for glyph quads.
//!
//! Live pipelines are read from wgpu's internal counters, enabled by the
//! `counters` feature on the `wgpu` dev-dependency. Feature unification also
//! enables counters in examples. We accept the extra atomic updates so
//! these tests run with just the `wgpu` feature.
#![cfg(feature = "wgpu")]

use femtovg::{
    renderer::WGPURenderer, Canvas, Color, DrawCommand, FillRule, GlyphDrawCommands, ImageFilter, ImageFlags,
    LayerEffects, Paint, Path, PixelFormat, Quad,
};

mod common;
use common::headless_device;
use common::pipelines::{live_pipelines_after_flush, rect, target, SIZE};

/// Filling one rectangle with each kind of paint, eight shader types between
/// them, needs no pipeline beyond those a solid fill of it needs.
#[test]
fn fills_that_differ_only_in_paint_share_their_pipelines() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let target = target(&device);
    let mut canvas = Canvas::new(WGPURenderer::new(device.clone(), queue.clone())).expect("canvas");
    canvas.set_size(SIZE, SIZE, 1.0);
    let pattern = canvas
        .create_image_empty(4, 4, PixelFormat::Rgba8, ImageFlags::empty())
        .expect("pattern image");

    let (red, blue) = (Color::rgb(255, 0, 0), Color::rgb(0, 0, 255));
    let stops = [(0.0, red), (0.5, Color::rgb(0, 255, 0)), (1.0, blue)];
    let solid = Paint::color(red);

    canvas.fill_path(&rect(), &solid);
    let solid_only = live_pipelines_after_flush(&device, &queue, &mut canvas, &target);

    let paints = [
        solid,
        Paint::linear_gradient(8.0, 0.0, 56.0, 0.0, red, blue),
        Paint::linear_gradient_stops(8.0, 0.0, 56.0, 0.0, stops),
        Paint::radial_gradient(32.0, 32.0, 4.0, 24.0, red, blue),
        Paint::box_gradient(16.0, 16.0, 32.0, 32.0, 4.0, 8.0, red, blue),
        Paint::conic_gradient(32.0, 32.0, red, blue),
        Paint::conic_gradient_stops(32.0, 32.0, stops),
        Paint::two_point_radial_gradient(24.0, 32.0, 4.0, 40.0, 32.0, 24.0, red, blue),
        Paint::two_point_radial_gradient_stops(24.0, 32.0, 4.0, 40.0, 32.0, 24.0, stops),
        Paint::image(pattern, 8.0, 8.0, 4.0, 4.0, 0.0, 1.0),
    ];
    for paint in &paints {
        canvas.fill_path(&rect(), paint);
    }
    let every_paint = live_pipelines_after_flush(&device, &queue, &mut canvas, &target);

    assert_eq!(
        every_paint, solid_only,
        "a solid fill needs {solid_only} pipelines, but the same fill in every kind of paint left {every_paint} alive"
    );
}

/// A fill under a clip shape runs the fragment entry point that evaluates the
/// shape, so it needs the pipelines of the fill once more; the fill outside
/// the shape keeps its own, which evaluate none. The fill is a triangle
/// across the shape's edge: a box that covers the shape would be drawn as
/// a quad with no fringe, and a fill inside the shape with no clip at all.
#[test]
fn a_fill_under_a_clip_shape_has_pipelines_of_its_own() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let target = target(&device);
    let mut canvas = Canvas::new(WGPURenderer::new(device.clone(), queue.clone())).expect("canvas");
    canvas.set_size(SIZE, SIZE, 1.0);
    let solid = Paint::color(Color::rgb(255, 0, 0));
    let mut triangle = Path::new();
    triangle.move_to(8.0, 8.0);
    triangle.line_to(56.0, 8.0);
    triangle.line_to(8.0, 56.0);
    triangle.close();

    canvas.fill_path(&triangle, &solid);
    let fill_only = live_pipelines_after_flush(&device, &queue, &mut canvas, &target);

    canvas.fill_path(&triangle, &solid);
    canvas.save();
    let mut clip = Path::new();
    clip.circle(32.0, 32.0, 20.0);
    canvas.clip_path(&clip, FillRule::NonZero);
    canvas.fill_path(&triangle, &solid);
    canvas.fill_path(
        &triangle,
        &Paint::linear_gradient(8.0, 0.0, 56.0, 0.0, Color::white(), Color::black()),
    );
    canvas.restore();
    let with_shape = live_pipelines_after_flush(&device, &queue, &mut canvas, &target);

    assert_eq!(
        with_shape,
        2 * fill_only,
        "a fill needs {fill_only} pipelines, and the same fill under a clip shape as well left {with_shape} alive"
    );
}

/// A glyph quad is drawn with the same fixed-function state as the interior of
/// a convex fill, so it shares that fill's pipeline.
#[test]
fn glyph_quads_share_the_pipeline_of_a_plain_fill() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let target = target(&device);
    let mut canvas = Canvas::new(WGPURenderer::new(device.clone(), queue.clone())).expect("canvas");
    canvas.set_size(SIZE, SIZE, 1.0);
    let atlas = canvas
        .create_image_empty(8, 8, PixelFormat::Gray8, ImageFlags::empty())
        .expect("glyph atlas");
    let solid = Paint::color(Color::rgb(255, 0, 0));

    canvas.fill_path(&rect(), &solid);
    let fill_only = live_pipelines_after_flush(&device, &queue, &mut canvas, &target);

    canvas.fill_path(&rect(), &solid);
    let glyph = Quad {
        x0: 8.0,
        y0: 8.0,
        s0: 0.0,
        t0: 0.0,
        x1: 16.0,
        y1: 16.0,
        s1: 1.0,
        t1: 1.0,
    };
    canvas.draw_glyph_commands(
        GlyphDrawCommands {
            alpha_glyphs: vec![DrawCommand {
                image_id: atlas,
                quads: vec![glyph],
            }],
            color_glyphs: Vec::new(),
        },
        &solid,
    );
    let with_glyphs = live_pipelines_after_flush(&device, &queue, &mut canvas, &target);

    assert_eq!(
        with_glyphs, fill_only,
        "a solid fill needs {fill_only} pipelines, but adding a glyph quad in the same paint left {with_glyphs} alive"
    );
}

/// Ordinary paints do not share pipelines with image filter draws, and
/// repeated filter flushes reuse their cached filter pipelines.
#[test]
fn filter_draws_use_their_own_pipelines_without_affecting_ordinary_paints() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let target = target(&device);
    let mut canvas = Canvas::new(WGPURenderer::new(device.clone(), queue.clone())).expect("canvas");
    canvas.set_size(SIZE, SIZE, 1.0);
    let red = Paint::color(Color::rgb(255, 0, 0));

    canvas.fill_path(&rect(), &red);
    let ordinary_only = live_pipelines_after_flush(&device, &queue, &mut canvas, &target);

    assert!(
        canvas.begin_layer(&LayerEffects::new().with_filters(&[ImageFilter::GaussianBlur {
            sigma_x: 3.0,
            sigma_y: 3.0,
        }]))
    );
    canvas.fill_path(&rect(), &red);
    canvas.end_layer();
    let after_first_filter = live_pipelines_after_flush(&device, &queue, &mut canvas, &target);
    assert!(
        after_first_filter > ordinary_only,
        "a filter draw should build its own filter pipeline(s) beyond the {ordinary_only} ordinary-paint pipelines"
    );

    assert!(
        canvas.begin_layer(&LayerEffects::new().with_filters(&[ImageFilter::GaussianBlur {
            sigma_x: 2.0,
            sigma_y: 2.0,
        }]))
    );
    canvas.fill_path(&rect(), &red);
    canvas.end_layer();
    let after_second_filter = live_pipelines_after_flush(&device, &queue, &mut canvas, &target);
    assert_eq!(
        after_second_filter, after_first_filter,
        "subsequent filter draws must reuse cached filter pipelines"
    );
}
