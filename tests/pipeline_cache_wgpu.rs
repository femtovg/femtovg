//! The WGPU backend keeps its render pipelines across flushes. A flush that
//! binds only some of them, such as a lone clear, must leave the rest cached,
//! or the next flush that draws builds them again. Past its capacity the cache
//! evicts the pipelines used longest ago, but never one used in the last few
//! flushes; that boundary is tested without a GPU in src/renderer/wgpu.rs.
#![cfg(feature = "wgpu")]

use femtovg::{
    renderer::{WGPUDeviceContext, WGPURenderer},
    BlendFactor, Canvas, Color, DrawCommand, FillRule, GlyphDrawCommands, ImageFilter, ImageFlags, LayerEffects, Paint,
    Path, PixelFormat, Quad,
};

mod common;
use common::headless_device;
use common::pipelines::{live_pipelines_after_flush, rect, target, SIZE};

/// Distinct pipelines the drawing flush binds, the clear pipeline included. Far
/// below the renderer's capacity, so nothing can be evicted.
const STATES: usize = 100;

/// Each round flushes `STATES - 1` fills in distinct blend states, then a
/// clear-only flush. Every pipeline stays alive, so an unchanged count after
/// the first round means no later flush built one. Before the fix the
/// clear-only flush left one pipeline alive.
#[test]
fn pipelines_stay_alive_across_flushes_that_do_not_use_them() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let target = target(&device);
    let factors = [
        BlendFactor::One,
        BlendFactor::OneMinusSrcAlpha,
        BlendFactor::Zero,
        BlendFactor::SrcColor,
        BlendFactor::OneMinusSrcColor,
        BlendFactor::DstColor,
        BlendFactor::OneMinusDstColor,
        BlendFactor::SrcAlpha,
        BlendFactor::DstAlpha,
        BlendFactor::OneMinusDstAlpha,
    ];
    // No anti-aliasing: each fill's blend state needs one pipeline, and the clear one more.
    let red = Paint::color(Color::rgb(255, 0, 0)).with_anti_alias(false);
    let mut canvas = Canvas::new(WGPURenderer::new(device.clone(), queue.clone())).expect("canvas");
    canvas.set_size(SIZE, SIZE, 1.0);
    for round in 0..2 {
        canvas.save();
        for i in 0..STATES - 1 {
            canvas.global_composite_blend_func_separate(
                factors[i % 10],
                factors[i / 10],
                BlendFactor::One,
                BlendFactor::OneMinusSrcAlpha,
            );
            canvas.fill_path(&rect(), &red);
        }
        canvas.restore();
        let drawn = live_pipelines_after_flush(&device, &queue, &mut canvas, &target);
        // Part of the target: a clear of all of it before any draw is the
        // pass's load op and binds no pipeline.
        canvas.clear_rect(0, 0, SIZE, SIZE - 1, Color::black());
        let cleared = live_pipelines_after_flush(&device, &queue, &mut canvas, &target);

        let expected_drawn = if round == 0 { STATES - 1 } else { STATES };
        assert_eq!(
            drawn, expected_drawn as isize,
            "round {round}: pipelines alive after the drawing flush"
        );
        assert_eq!(
            cleared, STATES as isize,
            "round {round}: pipelines alive after the clear-only flush"
        );
    }
}

/// Glyph, clipped-layer, filter, screen and clear-only flushes in turn. Their
/// pipelines stay far below the capacity, so nothing can be evicted, and every
/// flush after the first round leaving the count unchanged means none built a
/// pipeline.
#[test]
fn alternating_flushes_reuse_their_pipelines_after_the_first_round() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let target = target(&device);
    let mut canvas = Canvas::new(WGPURenderer::new(device.clone(), queue.clone())).expect("canvas");
    canvas.set_size(SIZE, SIZE, 1.0);
    let atlas = canvas
        .create_image_empty(8, 8, PixelFormat::Gray8, ImageFlags::empty())
        .expect("glyph atlas");
    let red = Paint::color(Color::rgb(255, 0, 0));
    let mut circle = Path::new();
    circle.circle(32.0, 32.0, 24.0);
    let mut concave = Path::new();
    concave.move_to(0.0, 0.0);
    concave.line_to(60.0, 10.0);
    concave.line_to(10.0, 60.0);
    concave.line_to(50.0, 50.0);
    concave.close();

    let mut rounds = Vec::new();
    for _ in 0..2 {
        let mut alive = Vec::new();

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
            &red,
        );
        alive.push(live_pipelines_after_flush(&device, &queue, &mut canvas, &target));

        canvas.save();
        canvas.clip_path(&circle, FillRule::NonZero);
        assert!(canvas.begin_layer(&LayerEffects::new().with_opacity(0.5)));
        canvas.fill_path(&rect(), &red);
        canvas.end_layer();
        canvas.restore();
        alive.push(live_pipelines_after_flush(&device, &queue, &mut canvas, &target));

        assert!(
            canvas.begin_layer(&LayerEffects::new().with_filters(&[ImageFilter::GaussianBlur {
                sigma_x: 3.0,
                sigma_y: 3.0
            }]))
        );
        canvas.fill_path(&rect(), &red);
        canvas.end_layer();
        alive.push(live_pipelines_after_flush(&device, &queue, &mut canvas, &target));

        canvas.fill_path(&rect(), &red);
        canvas.fill_path(
            &circle,
            &Paint::linear_gradient(0.0, 0.0, 64.0, 64.0, Color::black(), Color::white()),
        );
        canvas.stroke_path(&circle, &Paint::color(Color::rgb(0, 0, 255)).with_line_width(3.0));
        canvas.save();
        canvas.scissor(0.0, 0.0, 30.0, 30.0);
        canvas.fill_path(&concave, &red);
        canvas.restore();
        alive.push(live_pipelines_after_flush(&device, &queue, &mut canvas, &target));

        canvas.clear_rect(0, 0, SIZE, SIZE, Color::black());
        alive.push(live_pipelines_after_flush(&device, &queue, &mut canvas, &target));

        rounds.push(alive);
    }

    let settled = rounds[0][rounds[0].len() - 1];
    assert!(
        rounds[1].iter().all(|&alive| alive == settled),
        "{settled} pipelines were alive after the first round, but the second round's flushes left {:?}",
        rounds[1]
    );
}

/// Two renderers sharing a [`WGPUDeviceContext`] handle reuse the same
/// pipeline layouts and cached render pipelines.
#[test]
fn device_context_reuses_layouts_and_pipelines_across_renderers() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let baseline_pl = device.get_internal_counters().hal.pipeline_layouts.read();

    let context = WGPUDeviceContext::new(device.clone(), queue.clone());
    let mut canvas_a = Canvas::new(WGPURenderer::new_with_device_context(&context)).expect("canvas_a");
    let mut canvas_b = Canvas::new(WGPURenderer::new_with_device_context(
        &canvas_a.renderer().device_context(),
    ))
    .expect("canvas_b");

    assert_eq!(
        device.get_internal_counters().hal.pipeline_layouts.read() - baseline_pl,
        2,
        "shared renderers should create only 2 draw pipeline layouts"
    );

    let target = target(&device);
    let red = Paint::color(Color::rgb(255, 0, 0));
    canvas_a.set_size(SIZE, SIZE, 1.0);
    canvas_b.set_size(SIZE, SIZE, 1.0);

    canvas_a.fill_path(&rect(), &red);
    let after_a = live_pipelines_after_flush(&device, &queue, &mut canvas_a, &target);

    canvas_b.fill_path(&rect(), &red);
    let after_b = live_pipelines_after_flush(&device, &queue, &mut canvas_b, &target);
    assert_eq!(
        after_b, after_a,
        "second renderer sharing WGPUDeviceContext should reuse all {after_a} cached pipelines"
    );
}

/// Renderers created with [`WGPURenderer::new`] do not implicitly share
/// layouts or pipeline caches through global or thread-local state.
#[test]
fn unshared_renderers_keep_independent_layouts_and_pipelines() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let baseline_pl = device.get_internal_counters().hal.pipeline_layouts.read();

    let mut canvas_a = Canvas::new(WGPURenderer::new(device.clone(), queue.clone())).expect("canvas_a");
    let mut canvas_b = Canvas::new(WGPURenderer::new(device.clone(), queue.clone())).expect("canvas_b");

    assert_eq!(
        device.get_internal_counters().hal.pipeline_layouts.read() - baseline_pl,
        4,
        "two unshared renderers should each create their own 2 pipeline layouts"
    );

    let target = target(&device);
    let red = Paint::color(Color::rgb(255, 0, 0));
    canvas_a.set_size(SIZE, SIZE, 1.0);
    canvas_b.set_size(SIZE, SIZE, 1.0);

    canvas_a.fill_path(&rect(), &red);
    let after_a = live_pipelines_after_flush(&device, &queue, &mut canvas_a, &target);

    canvas_b.fill_path(&rect(), &red);
    let after_b = live_pipelines_after_flush(&device, &queue, &mut canvas_b, &target);
    assert_eq!(
        after_b,
        2 * after_a,
        "two unshared renderers should keep independent pipeline caches"
    );
}

/// Concurrent flushes across threads sharing a [`WGPUDeviceContext`] compile
/// disjoint pipeline states in parallel and deduplicate shared ones.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn device_context_concurrent_flushes_share_pipelines_across_threads() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let factors = [
        BlendFactor::One,
        BlendFactor::OneMinusSrcAlpha,
        BlendFactor::Zero,
        BlendFactor::SrcColor,
        BlendFactor::OneMinusSrcColor,
        BlendFactor::DstColor,
        BlendFactor::OneMinusDstColor,
        BlendFactor::SrcAlpha,
        BlendFactor::DstAlpha,
        BlendFactor::OneMinusDstAlpha,
    ];
    let context = WGPUDeviceContext::new(device.clone(), queue.clone());
    let barrier = std::sync::Barrier::new(2);

    // Thread 0 draws blend states 0..10; thread 1 draws 5..15 (5 shared, 10 disjoint = 15 unique).
    let ranges = [0usize..10, 5..15];
    let command_buffers: Vec<wgpu::CommandBuffer> = std::thread::scope(|scope| {
        let handles: Vec<_> = ranges
            .into_iter()
            .map(|range| {
                let context = context.clone();
                let target = target(&device);
                let barrier = &barrier;
                scope.spawn(move || {
                    let mut canvas = Canvas::new(WGPURenderer::new_with_device_context(&context)).expect("canvas");
                    canvas.set_size(SIZE, SIZE, 1.0);
                    let red = Paint::color(Color::rgb(255, 0, 0)).with_anti_alias(false);
                    for i in range {
                        canvas.global_composite_blend_func_separate(
                            factors[i % 10],
                            factors[i / 10],
                            BlendFactor::One,
                            BlendFactor::OneMinusSrcAlpha,
                        );
                        canvas.fill_path(&rect(), &red);
                    }
                    barrier.wait();
                    canvas
                        .flush_to_output(&target)
                        .expect("flush_to_output produced no command buffer")
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("thread panicked"))
            .collect()
    });

    queue.submit(command_buffers);
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("device poll failed");

    let live = device.get_internal_counters().hal.render_pipelines.read();
    assert_eq!(
        live, 15,
        "concurrent flushes should share the 5 overlapping pipelines and keep 15 unique pipelines total"
    );
    drop(context);
}
