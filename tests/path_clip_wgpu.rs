//! Headless GPU tests for arbitrary-path clipping (`Canvas::clip_path`):
//! stencil-plane clips must match scissor results for rects, clip circle
//! corners (the #292 class), intersect when nested, replay on restore,
//! honor the even-odd clip-rule, compose with clipped concave fills and
//! stencil strokes, and clip image blits routed off the unclipped fast
//! path. A clip that is a single box or ellipse would be taken as a shape
//! (tests/clip_shape_wgpu.rs), so those here are traced twice: the same
//! region under the nonzero rule, and no single outline. Skips without a GPU
//! adapter.
#![cfg(feature = "wgpu")]

use femtovg::{renderer::WGPURenderer, Canvas, Color, FillRule, ImageFlags, Paint, Path, PixelFormat, RenderTarget};

mod common;
use common::headless_device;

const W: u32 = 64;
const H: u32 = 64;

/// Renders `draw` twice - its path clips on the stencil, and as coverage
/// masks - and returns the stencil's frame, which the assertions here were
/// written against, after checking that the masks' frame differs from it
/// only where a clip's edge passes: there a mask covers a pixel by its
/// share inside and the stencil by its center.
fn render(device: &wgpu::Device, queue: &wgpu::Queue, draw: impl Fn(&mut Canvas<WGPURenderer>)) -> Vec<u8> {
    let stencil = render_with(device, queue, false, &draw);
    let masks = render_with(device, queue, true, &draw);
    let at = |frame: &[u8], x: i64, y: i64| {
        let (x, y) = (x.clamp(0, i64::from(W) - 1), y.clamp(0, i64::from(H) - 1));
        let i = ((y * i64::from(W) + x) * 4) as usize;
        [frame[i], frame[i + 1], frame[i + 2], frame[i + 3]]
    };
    for y in 0..i64::from(H) {
        for x in 0..i64::from(W) {
            if at(&stencil, x, y) == at(&masks, x, y) {
                continue;
            }
            let here = at(&stencil, x, y);
            let on_an_edge = (-1..=1).any(|dy| (-1..=1).any(|dx| at(&stencil, x + dx, y + dy) != here));
            assert!(
                on_an_edge,
                "({x}, {y}) is {:?} under a mask and {here:?} on the stencil, away from any edge",
                at(&masks, x, y)
            );
        }
    }
    stencil
}

fn render_with(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    masks: bool,
    draw: &dyn Fn(&mut Canvas<WGPURenderer>),
) -> Vec<u8> {
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("clip test target"),
        size: wgpu::Extent3d {
            width: W,
            height: H,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });

    let renderer = WGPURenderer::new(device.clone(), queue.clone());
    let mut canvas = Canvas::new(renderer).expect("canvas");
    canvas.set_size(W, H, 1.0);
    if !masks {
        canvas.set_clip_mask_budget(0);
    }
    canvas.clear_rect(0, 0, W, H, Color::white());

    draw(&mut canvas);

    let commands = canvas.flush_to_output(&target);
    queue.submit(commands);

    let unpadded = W * 4;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let padded = unpadded.div_ceil(align) * align;
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: (padded * H) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(H),
            },
        },
        wgpu::Extent3d {
            width: W,
            height: H,
            depth_or_array_layers: 1,
        },
    );
    queue.submit(Some(enc.finish()));
    let slice = readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let mapped = slice.get_mapped_range().expect("readback");
    let mut out = vec![0u8; (unpadded * H) as usize];
    for row in 0..H as usize {
        let src = row * padded as usize;
        let dst = row * unpadded as usize;
        out[dst..dst + unpadded as usize].copy_from_slice(&mapped[src..src + unpadded as usize]);
    }
    out
}

fn px(buf: &[u8], x: u32, y: u32) -> [u8; 3] {
    let i = ((y * W + x) * 4) as usize;
    [buf[i], buf[i + 1], buf[i + 2]]
}

fn red() -> Paint {
    Paint::color(Color::rgb(255, 0, 0))
}

fn full_red_rect(canvas: &mut Canvas<WGPURenderer>) {
    let mut p = Path::new();
    p.rect(0.0, 0.0, W as f32, H as f32);
    canvas.fill_path(&p, &red());
}

const WHITE: [u8; 3] = [255, 255, 255];
const RED: [u8; 3] = [255, 0, 0];

/// A rectangular path clip must clip exactly like the scissor does.
#[test]
fn rect_clip_matches_scissor() {
    let Some((device, queue)) = headless_device() else {
        eprintln!("skipping: no wgpu adapter available");
        return;
    };
    let clipped = render(&device, &queue, |canvas| {
        let mut clip = Path::new();
        clip.rect(16.0, 16.0, 24.0, 24.0);
        clip.rect(16.0, 16.0, 24.0, 24.0);
        canvas.clip_path(&clip, FillRule::NonZero);
        full_red_rect(canvas);
    });
    let scissored = render(&device, &queue, |canvas| {
        canvas.scissor(16.0, 16.0, 24.0, 24.0);
        full_red_rect(canvas);
    });
    for (x, y) in [(20, 20), (39, 39), (10, 10), (50, 50), (20, 50), (50, 20)] {
        assert_eq!(
            px(&clipped, x, y),
            px(&scissored, x, y),
            "clip and scissor disagree at ({x},{y})"
        );
    }
}

/// A circular clip cuts the corners a bounding rect would keep (the class
/// the rounded-scissor blit fix #292 guarded).
#[test]
fn circle_clip_cuts_corners() {
    let Some((device, queue)) = headless_device() else {
        eprintln!("skipping: no wgpu adapter available");
        return;
    };
    let out = render(&device, &queue, |canvas| {
        let mut clip = Path::new();
        clip.circle(32.0, 32.0, 20.0);
        clip.circle(32.0, 32.0, 20.0);
        canvas.clip_path(&clip, FillRule::NonZero);
        full_red_rect(canvas);
    });
    assert_eq!(px(&out, 32, 32), RED, "center paints");
    // Inside the bounding rect of the circle but outside the circle.
    assert_eq!(px(&out, 16, 16), WHITE, "corner is clipped");
    assert_eq!(px(&out, 48, 48), WHITE, "corner is clipped");
    // On-axis extremes stay painted.
    assert_eq!(px(&out, 32, 14), RED, "top of the circle paints");
}

/// Nested clips intersect; restore() replays the survivors.
#[test]
fn nested_clips_intersect_and_restore_replays() {
    let Some((device, queue)) = headless_device() else {
        eprintln!("skipping: no wgpu adapter available");
        return;
    };
    let out = render(&device, &queue, |canvas| {
        let mut a = Path::new();
        a.rect(8.0, 8.0, 32.0, 32.0); // 8..40
        a.rect(8.0, 8.0, 32.0, 32.0);
        canvas.clip_path(&a, FillRule::NonZero);

        canvas.save();
        let mut b = Path::new();
        b.rect(24.0, 24.0, 32.0, 32.0); // 24..56; intersection 24..40
        b.rect(24.0, 24.0, 32.0, 32.0);
        canvas.clip_path(&b, FillRule::NonZero);
        full_red_rect(canvas); // paints only 24..40
        canvas.restore();

        // Back to clip A alone: paint blue, lands in 8..40.
        let mut p = Path::new();
        p.rect(0.0, 0.0, 20.0, 20.0);
        canvas.fill_path(&p, &Paint::color(Color::rgb(0, 0, 255)));
    });
    assert_eq!(px(&out, 32, 32), RED, "intersection painted red");
    assert_eq!(
        px(&out, 12, 32),
        WHITE,
        "inside A, outside B stays white for the red fill"
    );
    assert_eq!(px(&out, 44, 44), WHITE, "inside B, outside A never paints");
    assert_eq!(
        px(&out, 12, 12),
        [0, 0, 255],
        "after restore, clip A alone gates the blue fill"
    );
    assert_eq!(
        px(&out, 4, 4),
        WHITE,
        "outside A the blue fill is clipped even after restore"
    );
}

/// The even-odd clip-rule punches the hole out of a donut clip.
#[test]
fn evenodd_clip_rule_respects_holes() {
    let Some((device, queue)) = headless_device() else {
        eprintln!("skipping: no wgpu adapter available");
        return;
    };
    let out = render(&device, &queue, |canvas| {
        let mut donut = Path::new();
        donut.circle(32.0, 32.0, 24.0);
        donut.circle(32.0, 32.0, 10.0);
        canvas.clip_path(&donut, FillRule::EvenOdd);
        full_red_rect(canvas);
    });
    assert_eq!(px(&out, 32, 16), RED, "ring paints");
    assert_eq!(px(&out, 32, 32), WHITE, "donut hole is clipped out");
    assert_eq!(px(&out, 4, 4), WHITE, "outside the donut is clipped");
}

/// Replaying a cached multi-contour clip preserves signed winding for
/// concave and self-intersecting contours under both fill rules.
#[test]
fn complex_multi_contour_clip_replays_for_both_fill_rules() {
    let Some((device, queue)) = headless_device() else {
        eprintln!("skipping: no wgpu adapter available");
        return;
    };

    for fill_rule in [FillRule::NonZero, FillRule::EvenOdd] {
        let out = render(&device, &queue, |canvas| {
            let mut clip = Path::new();

            // Concave L.
            clip.move_to(4.0, 4.0);
            clip.line_to(28.0, 4.0);
            clip.line_to(28.0, 12.0);
            clip.line_to(12.0, 12.0);
            clip.line_to(12.0, 28.0);
            clip.line_to(4.0, 28.0);
            clip.close();

            // Self-intersecting bowtie.
            clip.move_to(36.0, 4.0);
            clip.line_to(60.0, 28.0);
            clip.line_to(60.0, 4.0);
            clip.line_to(36.0, 28.0);
            clip.close();

            // Two coincident contours distinguish nonzero from even-odd.
            clip.rect(4.0, 36.0, 24.0, 24.0);
            clip.rect(4.0, 36.0, 24.0, 24.0);
            canvas.clip_path(&clip, fill_rule);

            // Pop a child clip so the next draw rebuilds the surviving clip
            // from its cached triangle list.
            canvas.save();
            let mut child = Path::new();
            child.rect(0.0, 0.0, 1.0, 1.0);
            child.rect(0.0, 0.0, 1.0, 1.0);
            canvas.clip_path(&child, FillRule::NonZero);
            canvas.restore();
            full_red_rect(canvas);
        });

        assert_eq!(px(&out, 8, 8), RED, "{fill_rule:?}: concave arm");
        assert_eq!(px(&out, 24, 24), WHITE, "{fill_rule:?}: concave cutout");
        assert_eq!(px(&out, 56, 12), RED, "{fill_rule:?}: self-intersecting lobe");
        assert_eq!(
            px(&out, 16, 48),
            if fill_rule == FillRule::NonZero { RED } else { WHITE },
            "{fill_rule:?}: coincident contours",
        );
    }
}

/// A self-intersecting concave fill inside a clip: the winding bits and the
/// clip bit share the stencil without corrupting each other.
#[test]
fn clipped_concave_fill_keeps_winding_and_clip_separate() {
    let Some((device, queue)) = headless_device() else {
        eprintln!("skipping: no wgpu adapter available");
        return;
    };
    let out = render(&device, &queue, |canvas| {
        let mut clip = Path::new();
        clip.rect(0.0, 0.0, 32.0, 64.0); // left half only
        clip.rect(0.0, 0.0, 32.0, 64.0);
        canvas.clip_path(&clip, FillRule::NonZero);

        // Self-intersecting bowtie spanning the whole canvas: concave path.
        let mut bowtie = Path::new();
        bowtie.move_to(4.0, 8.0);
        bowtie.line_to(60.0, 56.0);
        bowtie.line_to(60.0, 8.0);
        bowtie.line_to(4.0, 56.0);
        bowtie.close();
        canvas.fill_path(&bowtie, &red());

        // A second fill AFTER the concave one must still be clipped
        // correctly (the concave pass must not have destroyed the clip bit).
        let mut p = Path::new();
        p.rect(0.0, 58.0, 64.0, 6.0);
        canvas.fill_path(&p, &Paint::color(Color::rgb(0, 128, 0)));
    });
    assert_eq!(px(&out, 12, 30), RED, "bowtie interior paints inside the clip");
    assert_eq!(px(&out, 52, 30), WHITE, "bowtie clipped on the right half");
    assert_eq!(px(&out, 16, 60), [0, 128, 0], "later fill still clipped correctly");
    assert_eq!(px(&out, 48, 60), WHITE, "later fill clipped on the right");
}

/// Strokes (incl. the stencil-stroke path) respect the clip.
#[test]
fn strokes_respect_the_clip() {
    let Some((device, queue)) = headless_device() else {
        eprintln!("skipping: no wgpu adapter available");
        return;
    };
    let out = render(&device, &queue, |canvas| {
        let mut clip = Path::new();
        clip.rect(0.0, 0.0, 64.0, 32.0); // top half
        clip.rect(0.0, 0.0, 64.0, 32.0);
        canvas.clip_path(&clip, FillRule::NonZero);
        let mut line = Path::new();
        line.move_to(32.0, 0.0);
        line.line_to(32.0, 64.0);
        canvas.stroke_path(&line, &red().with_line_width(8.0));
    });
    assert_eq!(px(&out, 32, 16), RED, "stroke paints inside the clip");
    assert_eq!(px(&out, 32, 48), WHITE, "stroke clipped in the bottom half");
}

/// Image fills that would take the unclipped blit fast path are routed
/// through the masked path while a clip is active.
#[test]
fn image_blit_respects_the_clip() {
    let Some((device, queue)) = headless_device() else {
        eprintln!("skipping: no wgpu adapter available");
        return;
    };
    let out = render(&device, &queue, |canvas| {
        let image = canvas
            .create_image_empty(
                64,
                64,
                PixelFormat::Rgba8,
                ImageFlags::PREMULTIPLIED | ImageFlags::FLIP_Y,
            )
            .unwrap();
        canvas.save();
        canvas.set_render_target(RenderTarget::Image(image));
        canvas.clear_rect(0, 0, 64, 64, Color::rgb(255, 0, 0));
        canvas.set_render_target(RenderTarget::Screen);
        canvas.restore();

        let mut clip = Path::new();
        clip.circle(32.0, 32.0, 16.0);
        clip.circle(32.0, 32.0, 16.0);
        canvas.clip_path(&clip, FillRule::NonZero);

        let mut p = Path::new();
        p.rect(0.0, 0.0, 64.0, 64.0);
        let mut paint = Paint::image(image, 0.0, 0.0, 64.0, 64.0, 0.0, 1.0);
        paint.set_anti_alias(false);
        canvas.fill_path(&p, &paint);
    });
    assert_eq!(px(&out, 32, 32), RED, "blit paints inside the clip circle");
    assert_eq!(px(&out, 6, 6), WHITE, "blit clipped outside the circle");
}

/// The nested-clip scenario BabylonNative pinned on its Canvas2D polyfill
/// (BabylonJS/BabylonNative#1872): a translated child clip intersects the
/// parent instead of replacing it, a disjoint child clips everything out,
/// and restores bring back the parent and then the unclipped state.
#[test]
fn nested_translated_and_disjoint_clips_keep_parent_bounds() {
    let Some((device, queue)) = headless_device() else {
        eprintln!("skipping: no wgpu adapter available");
        return;
    };
    for translated in [false, true] {
        let out = render(&device, &queue, |canvas| {
            let rect = |x: f32, y: f32, w: f32, h: f32| {
                let mut p = Path::new();
                p.rect(x, y, w, h);
                p.rect(x, y, w, h);
                p
            };
            let fill = |canvas: &mut Canvas<WGPURenderer>, x: f32, w: f32, rgb: [u8; 3]| {
                canvas.fill_path(
                    &rect(x, 0.0, w, 64.0),
                    &Paint::color(Color::rgb(rgb[0], rgb[1], rgb[2])),
                );
            };
            canvas.save();
            canvas.clip_path(&rect(8.0, 0.0, 24.0, 64.0), FillRule::NonZero); // parent 8..32

            canvas.save();
            if translated {
                canvas.translate(16.0, 0.0);
            }
            canvas.clip_path(&rect(0.0, 0.0, 64.0, 64.0), FillRule::NonZero); // child: 0..64 or 16..80
            fill(canvas, -16.0, 96.0, RED);
            canvas.restore();

            fill(canvas, 24.0, 16.0, [0, 255, 0]); // parent alone: 24..32 of it
            canvas.save();
            canvas.clip_path(&rect(40.0, 0.0, 16.0, 64.0), FillRule::NonZero); // disjoint from the parent
            fill(canvas, 0.0, 64.0, [255, 0, 255]);
            canvas.restore();
            canvas.restore();

            fill(canvas, 40.0, 8.0, [0, 0, 255]); // unclipped again
        });
        let at = |x: u32| px(&out, x, 32);
        assert_eq!(at(4), WHITE, "translated={translated}: outside the parent");
        assert_eq!(
            at(12),
            if translated { WHITE } else { RED },
            "translated={translated}: child boundary"
        );
        assert_eq!(at(20), RED, "translated={translated}: inside the intersection");
        assert_eq!(at(28), [0, 255, 0], "translated={translated}: restored parent");
        assert_eq!(at(36), WHITE, "translated={translated}: outside the restored parent");
        assert_eq!(at(44), [0, 0, 255], "translated={translated}: restored unclipped state");
        assert_eq!(at(52), WHITE, "translated={translated}: disjoint clip painted nothing");
        assert_eq!(at(60), WHITE, "translated={translated}: outside every fill");
    }
}

/// A clip taken inside a layer lives on the layer's store: it gates the
/// layer's content, and the clip underneath still gates the composite.
#[test]
fn a_clip_inside_a_layer_clips_its_content() {
    let Some((device, queue)) = headless_device() else {
        eprintln!("skipping: no wgpu adapter available");
        return;
    };
    let out = render(&device, &queue, |canvas| {
        canvas.save();
        let mut left = Path::new();
        left.rect(0.0, 0.0, 32.0, 64.0);
        left.rect(0.0, 0.0, 32.0, 64.0);
        canvas.clip_path(&left, FillRule::NonZero);
        assert!(canvas.begin_layer(&femtovg::LayerEffects::new().with_opacity(1.0)));
        let mut band = Path::new();
        band.rect(0.0, 16.0, 64.0, 32.0);
        band.rect(0.0, 16.0, 64.0, 32.0);
        canvas.clip_path(&band, FillRule::NonZero);
        full_red_rect(canvas);
        canvas.end_layer();
        canvas.restore();
        let mut p = Path::new();
        p.rect(40.0, 40.0, 16.0, 16.0);
        canvas.fill_path(&p, &Paint::color(Color::rgb(0, 0, 255)));
    });
    assert_eq!(px(&out, 16, 32), RED, "inside both clips");
    assert_eq!(
        px(&out, 16, 8),
        WHITE,
        "above the band: the clip inside the layer applied"
    );
    assert_eq!(
        px(&out, 48, 32),
        WHITE,
        "right half: the outer clip gated the composite"
    );
    assert_eq!(
        px(&out, 48, 48),
        [0, 0, 255],
        "after end_layer and restore, draws are unclipped"
    );
}

#[test]
fn a_reused_layer_store_clears_its_previous_stencil_clip() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    for color_only_pass in [false, true] {
        let out = render_with(&device, &queue, false, &|canvas| {
            assert!(canvas.begin_layer(&femtovg::LayerEffects::new()));
            let mut left = Path::new();
            left.rect(0.0, 0.0, 32.0, 64.0);
            left.rect(0.0, 0.0, 32.0, 64.0);
            canvas.clip_path(&left, FillRule::NonZero);
            canvas.end_layer();

            assert!(canvas.begin_layer(&femtovg::LayerEffects::new()));
            if color_only_pass {
                // End the sibling's initial clear-only pass before it needs stencil.
                canvas.with_render_target(RenderTarget::Screen, |_| {});
            }
            let mut sides = Path::new();
            sides.rect(1.0, 4.0, 8.0, 55.0);
            sides.rect(55.0, 4.0, 8.0, 55.0);
            canvas.fill_path(&sides, &red());
            canvas.end_layer();
        });
        assert_eq!(px(&out, 4, 32), RED);
        assert_eq!(px(&out, 58, 32), RED);
        assert_eq!(
            px(&out, 16, 32),
            WHITE,
            "old clip between the bars, color-only pass {color_only_pass}"
        );
        assert_eq!(px(&out, 48, 32), WHITE);
    }
}

/// A layer's clip survives target switches and a flush whether its Stencil8
/// has backing memory or must be replayed into tile memory.
#[test]
fn a_layer_clip_survives_pass_breaks_at_the_stencil_budget_boundary() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let memoryless = device.adapter_info().transient_saves_memory == Some(true);
    let pixels = (W * H) as usize;
    let store = pixels * if memoryless { 4 } else { 5 };
    for headroom in [pixels - 1, pixels, pixels + 1] {
        let frames = common::render_frames(&device, &queue, W, H, Color::white(), 2, |canvas, frame| {
            if frame == 0 {
                canvas.set_clip_mask_budget(0);
                assert!(canvas.begin_layer(&femtovg::LayerEffects::new()));
                assert_eq!(canvas.transient_image_bytes(), store);
                // Two contours take the winding stencil in a clip-free pass.
                let mut compound = Path::new();
                compound.rect(0.0, 0.0, 32.0, 64.0);
                compound.rect(0.0, 0.0, 32.0, 64.0);
                canvas.fill_path(&compound, &red());
                assert!(canvas.begin_layer(&femtovg::LayerEffects::new()));
                canvas.end_layer();
                assert_eq!(canvas.transient_image_bytes(), 2 * store);
                canvas.set_transient_image_budget(2 * store + headroom);
                canvas.clip_path(&compound, FillRule::NonZero);
                let reserved = if memoryless && headroom >= pixels { pixels } else { 0 };
                assert_eq!(canvas.transient_image_bytes(), 2 * store + reserved);
                full_red_rect(canvas);
            } else {
                canvas.set_size(W, H, 1.0);
                full_red_rect(canvas);
                assert!(canvas.begin_layer(&femtovg::LayerEffects::new()));
                let mut bottom = Path::new();
                bottom.rect(0.0, 32.0, W as f32, 32.0);
                canvas.fill_path(&bottom, &Paint::color(Color::rgb(0, 0, 255)));
                canvas.end_layer();
                canvas.end_layer();
            }
        });
        assert_eq!(px(&frames[1], 16, 16), RED, "cross-frame clip, headroom {headroom}");
        assert_eq!(px(&frames[1], 48, 16), WHITE);
        assert_eq!(px(&frames[1], 16, 48), [0, 0, 255], "nested layer, headroom {headroom}");
        assert_eq!(px(&frames[1], 48, 48), WHITE);
    }
}

#[test]
fn a_suppressed_layer_does_not_charge_its_parent_for_a_stencil() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let out = common::render_rgba(&device, &queue, W, H, Color::white(), |canvas| {
        canvas.set_clip_mask_budget(0);
        assert!(canvas.begin_layer(&femtovg::LayerEffects::new()));
        let store = canvas.transient_image_bytes();
        canvas.set_transient_image_budget(store + (W * H) as usize);
        let mask = canvas
            .create_image_empty(1, 1, PixelFormat::Rgba8, ImageFlags::empty())
            .unwrap();
        let masked = femtovg::LayerEffects::new().with_mask(mask, femtovg::MaskKind::Alpha, 0.0, 0.0, 1.0, 1.0);
        assert!(canvas.begin_layer(&masked));
        let mut clip = Path::new();
        clip.rect(2.0, 2.0, 16.0, 16.0);
        clip.rect(4.0, 4.0, 8.0, 8.0);
        canvas.clip_path(&clip, FillRule::EvenOdd);
        canvas.clip_paths(&[(&clip, FillRule::NonZero), (&clip, FillRule::NonZero)]);
        canvas.end_layer();
        assert_eq!(canvas.transient_image_bytes(), store);
        full_red_rect(canvas);
        canvas.end_layer();
    });
    assert_eq!(px(&out, 32, 32), RED);
}

/// `clear_rect` is a raw clear: the clip does not apply to it (documented),
/// while the Canvas 2D `clearRect` form - an opaque DestinationOut fill -
/// clears only inside the clip. The clear zeroes the stencil's winding bits
/// (so nothing a cover pass missed leaks into the next frame) but leaves
/// the clip plane armed: the clip still gates what is drawn after it.
#[test]
fn clear_rect_is_unclipped_and_destination_out_is_the_clipped_clear() {
    let Some((device, queue)) = headless_device() else {
        eprintln!("skipping: no wgpu adapter available");
        return;
    };
    let out = render(&device, &queue, |canvas| {
        full_red_rect(canvas);
        let mut band = Path::new();
        band.rect(8.0, 0.0, 24.0, 64.0);
        band.rect(8.0, 0.0, 24.0, 64.0);
        canvas.clip_path(&band, FillRule::NonZero);
        canvas.clear_rect(0, 0, W, H, Color::white());
        let mut p = Path::new();
        p.rect(0.0, 40.0, 64.0, 24.0);
        canvas.fill_path(&p, &Paint::color(Color::rgb(0, 0, 255)));
    });
    assert_eq!(px(&out, 48, 32), WHITE, "clear_rect cleared outside the clip too");
    assert_eq!(px(&out, 16, 52), [0, 0, 255], "the clip is still armed after the clear");
    assert_eq!(px(&out, 48, 52), WHITE, "and still gates draws outside it");
    let out = render(&device, &queue, |canvas| {
        full_red_rect(canvas);
        let mut band = Path::new();
        band.rect(8.0, 0.0, 24.0, 64.0);
        band.rect(8.0, 0.0, 24.0, 64.0);
        canvas.clip_path(&band, FillRule::NonZero);
        // Canvas clearRect ignores globalAlpha, composite operation, shadows
        // and filters: the recipe pins the state it needs.
        canvas.set_global_alpha(1.0);
        canvas.global_composite_operation(femtovg::CompositeOperation::DestinationOut);
        full_red_rect(canvas);
    });
    let inside = ((32 * W + 16) * 4) as usize;
    assert_eq!(
        &out[inside..inside + 4],
        &[0, 0, 0, 0],
        "inside the clip the DestinationOut fill cleared to transparent"
    );
    assert_eq!(
        px(&out, 48, 32),
        RED,
        "outside the clip the DestinationOut fill changed nothing"
    );
}

fn output_texture_sized(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("clip resize test target"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

fn readback_sized(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    target: &wgpu::Texture,
    width: u32,
    height: u32,
) -> Vec<u8> {
    let unpadded = width * 4;
    let padded = unpadded.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: (padded * height) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    queue.submit(Some(enc.finish()));
    let slice = buffer.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let mapped = slice.get_mapped_range().unwrap();
    let mut out = vec![0u8; (width * height * 4) as usize];
    for y in 0..height as usize {
        let s = y * padded as usize;
        let d = y * (width * 4) as usize;
        out[d..d + (width * 4) as usize].copy_from_slice(&mapped[s..s + (width * 4) as usize]);
    }
    out
}

/// A resize replaces the stencil attachment, so an active clip has to be
/// re-armed from the logical clip stack: after set_size, clipped draws must
/// still appear inside the clip and stay out of the rest.
#[test]
fn active_clip_survives_a_resize() {
    let Some((device, queue)) = headless_device() else {
        eprintln!("skipping: no wgpu adapter available");
        return;
    };
    let renderer = WGPURenderer::new(device.clone(), queue.clone());
    let mut canvas = Canvas::new(renderer).expect("canvas");
    canvas.set_size(64, 64, 1.0);
    canvas.clear_rect(0, 0, 64, 64, Color::white());
    let mut left_half = Path::new();
    left_half.rect(0.0, 0.0, 32.0, 64.0);
    left_half.rect(0.0, 0.0, 32.0, 64.0);
    canvas.clip_path(&left_half, FillRule::NonZero);
    let mut full = Path::new();
    full.rect(0.0, 0.0, 128.0, 128.0);
    canvas.fill_path(&full, &Paint::color(Color::rgb(0, 255, 0)));
    let small = output_texture_sized(&device, 64, 64);
    queue.submit(canvas.flush_to_output(&small));

    // Grow the output while the clip is still active.
    canvas.set_size(128, 128, 1.0);
    canvas.clear_rect(0, 0, 128, 128, Color::white());
    canvas.fill_path(&full, &Paint::color(Color::rgb(0, 255, 0)));
    let large = output_texture_sized(&device, 128, 128);
    queue.submit(canvas.flush_to_output(&large));
    let out = readback_sized(&device, &queue, &large, 128, 128);
    let at = |x: usize, y: usize| {
        let i = (y * 128 + x) * 4;
        [out[i], out[i + 1], out[i + 2]]
    };
    assert_eq!(
        at(16, 16),
        [0, 255, 0],
        "inside the clip must still draw after the resize"
    );
    assert_eq!(
        at(96, 16),
        [255, 255, 255],
        "outside the clip must stay clear after the resize"
    );
}

/// `reset()` returns the current state level to its defaults, and the clips
/// that level added are part of that state: after a reset, draws must land
/// where the clip used to exclude them. The recorded clip depth used to go to
/// zero while the stencil plane stayed armed, so draws stayed clipped until
/// the next `restore()` happened to resynchronize them.
#[test]
fn reset_drops_the_clips_of_its_level() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let out = render(&device, &queue, |canvas| {
        let mut left = Path::new();
        left.rect(0.0, 0.0, 32.0, 64.0);
        left.rect(0.0, 0.0, 32.0, 64.0);
        canvas.clip_path(&left, FillRule::NonZero);
        canvas.reset();
        let mut full = Path::new();
        full.rect(0.0, 0.0, 64.0, 64.0);
        canvas.fill_path(&full, &Paint::color(Color::rgb(0, 255, 0)));
    });
    assert_eq!(px(&out, 16, 32), [0, 255, 0], "inside the old clip");
    assert_eq!(
        px(&out, 48, 32),
        [0, 255, 0],
        "outside the old clip must paint after reset()"
    );
}

/// A reset only affects its own state level: clips established by outer
/// levels survive it, exactly as they survive a `restore()`, and the stack
/// stays consistent for the restores that follow.
#[test]
fn reset_keeps_the_clips_of_outer_levels() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    // Control: both clips in force paint only the top-left quadrant.
    let out = render(&device, &queue, |canvas| {
        let mut left = Path::new();
        left.rect(0.0, 0.0, 32.0, 64.0);
        left.rect(0.0, 0.0, 32.0, 64.0);
        let mut top = Path::new();
        top.rect(0.0, 0.0, 64.0, 32.0);
        top.rect(0.0, 0.0, 64.0, 32.0);
        canvas.save();
        canvas.clip_path(&left, FillRule::NonZero);
        canvas.save();
        canvas.clip_path(&top, FillRule::NonZero);
        let mut full = Path::new();
        full.rect(0.0, 0.0, 64.0, 64.0);
        canvas.fill_path(&full, &Paint::color(Color::rgb(255, 0, 0)));
    });
    assert_eq!(px(&out, 16, 16), [255, 0, 0], "inside both clips");
    assert_eq!(px(&out, 16, 48), WHITE, "outside the inner clip");
    assert_eq!(px(&out, 48, 16), WHITE, "outside the outer clip");

    let out = render(&device, &queue, |canvas| {
        let mut left = Path::new();
        left.rect(0.0, 0.0, 32.0, 64.0);
        left.rect(0.0, 0.0, 32.0, 64.0);
        let mut top = Path::new();
        top.rect(0.0, 0.0, 64.0, 32.0);
        top.rect(0.0, 0.0, 64.0, 32.0);
        canvas.save();
        canvas.clip_path(&left, FillRule::NonZero);
        canvas.save();
        canvas.clip_path(&top, FillRule::NonZero);
        canvas.reset();
        let mut full = Path::new();
        full.rect(0.0, 0.0, 64.0, 64.0);
        canvas.fill_path(&full, &Paint::color(Color::rgb(0, 255, 0)));
        // Back out of both levels: nothing is clipped any more.
        canvas.restore();
        canvas.restore();
        let mut right = Path::new();
        right.rect(32.0, 0.0, 32.0, 64.0);
        canvas.fill_path(&right, &Paint::color(Color::rgb(0, 0, 255)));
    });
    assert_eq!(
        px(&out, 16, 16),
        [0, 255, 0],
        "inner level reset: outer clip still admits the top-left"
    );
    assert_eq!(px(&out, 16, 48), [0, 255, 0], "inner level reset: its own clip is gone");
    assert_eq!(
        px(&out, 48, 16),
        [0, 0, 255],
        "after both restores the outer clip is gone too"
    );
    assert_eq!(px(&out, 48, 48), [0, 0, 255], "after both restores nothing is clipped");
}

/// Renders `draw` into a 64x64 image target, then blits that image to the
/// screen unclipped so `px` reads the image's pixels.
fn render_via_image(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    draw: impl Fn(&mut Canvas<WGPURenderer>, femtovg::ImageId),
) -> Vec<u8> {
    render(device, queue, |canvas| {
        let image = canvas
            .create_image_empty(
                64,
                64,
                PixelFormat::Rgba8,
                ImageFlags::PREMULTIPLIED | ImageFlags::FLIP_Y,
            )
            .unwrap();
        canvas.set_render_target(RenderTarget::Image(image));
        canvas.clear_rect(0, 0, 64, 64, Color::white());
        draw(canvas, image);
        canvas.set_render_target(RenderTarget::Screen);
        let mut p = Path::new();
        p.rect(0.0, 0.0, 64.0, 64.0);
        let mut paint = Paint::image(image, 0.0, 0.0, 64.0, 64.0, 0.0, 1.0);
        paint.set_anti_alias(false);
        canvas.fill_path(&p, &paint);
    })
}

/// A clip popped by `restore()` while another target is current must still
/// come off its own target: an image clipped to its left half, then to a
/// middle band inside a save level, restored with the screen current, is
/// clipped to the left half alone when drawing into it resumes.
#[test]
fn restore_with_another_target_current_reconciles_the_image_clip() {
    let Some((device, queue)) = headless_device() else {
        eprintln!("skipping: no wgpu adapter available");
        return;
    };
    let out = render_via_image(&device, &queue, |canvas, image| {
        let mut left = Path::new();
        left.rect(0.0, 0.0, 32.0, 64.0);
        left.rect(0.0, 0.0, 32.0, 64.0);
        canvas.clip_path(&left, FillRule::NonZero);
        canvas.save();
        let mut band = Path::new();
        band.rect(16.0, 0.0, 32.0, 64.0);
        band.rect(16.0, 0.0, 32.0, 64.0);
        canvas.clip_path(&band, FillRule::NonZero);
        canvas.set_render_target(RenderTarget::Screen);
        canvas.restore();
        canvas.set_render_target(RenderTarget::Image(image));
        full_red_rect(canvas);
    });
    assert_eq!(
        px(&out, 8, 32),
        RED,
        "inside the surviving clip, outside the popped one"
    );
    assert_eq!(px(&out, 24, 32), RED, "inside both clips");
    assert_eq!(px(&out, 40, 32), WHITE, "outside the surviving clip");
}

/// The same with the roles swapped: the screen's inner clip is popped while
/// an image is the current target.
#[test]
fn restore_with_an_image_current_reconciles_the_screen_clip() {
    let Some((device, queue)) = headless_device() else {
        eprintln!("skipping: no wgpu adapter available");
        return;
    };
    let out = render(&device, &queue, |canvas| {
        let image = canvas
            .create_image_empty(16, 16, PixelFormat::Rgba8, ImageFlags::PREMULTIPLIED)
            .unwrap();
        let mut left = Path::new();
        left.rect(0.0, 0.0, 32.0, 64.0);
        left.rect(0.0, 0.0, 32.0, 64.0);
        canvas.clip_path(&left, FillRule::NonZero);
        canvas.save();
        let mut band = Path::new();
        band.rect(16.0, 0.0, 32.0, 64.0);
        band.rect(16.0, 0.0, 32.0, 64.0);
        canvas.clip_path(&band, FillRule::NonZero);
        canvas.set_render_target(RenderTarget::Image(image));
        canvas.restore();
        canvas.set_render_target(RenderTarget::Screen);
        full_red_rect(canvas);
    });
    assert_eq!(
        px(&out, 8, 32),
        RED,
        "inside the surviving clip, outside the popped one"
    );
    assert_eq!(px(&out, 24, 32), RED, "inside both clips");
    assert_eq!(px(&out, 40, 32), WHITE, "outside the surviving clip");
}

/// When the last clip of an image is popped while the screen is current, the
/// image's plane must be disarmed too: a later concave fill into it, which
/// counts winding in the stencil, must not read the old clip region as
/// coverage and paint its bounding box there.
#[test]
fn last_clip_popped_with_another_target_current_disarms_the_image_plane() {
    let Some((device, queue)) = headless_device() else {
        eprintln!("skipping: no wgpu adapter available");
        return;
    };
    let out = render_via_image(&device, &queue, |canvas, image| {
        canvas.save();
        let mut left = Path::new();
        left.rect(0.0, 0.0, 32.0, 64.0);
        left.rect(0.0, 0.0, 32.0, 64.0);
        canvas.clip_path(&left, FillRule::NonZero);
        canvas.set_render_target(RenderTarget::Screen);
        canvas.restore();
        canvas.set_render_target(RenderTarget::Image(image));

        // Self-intersecting bowtie spanning the whole image: concave path.
        let mut bowtie = Path::new();
        bowtie.move_to(4.0, 8.0);
        bowtie.line_to(60.0, 56.0);
        bowtie.line_to(60.0, 8.0);
        bowtie.line_to(4.0, 56.0);
        bowtie.close();
        canvas.fill_path(&bowtie, &red());
    });
    assert_eq!(px(&out, 12, 30), RED, "bowtie interior on the left");
    assert_eq!(px(&out, 52, 30), RED, "bowtie interior on the right: no clip is active");
    assert_eq!(
        px(&out, 28, 10),
        WHITE,
        "outside the bowtie, inside the old clip region"
    );
    assert_eq!(
        px(&out, 36, 10),
        WHITE,
        "outside the bowtie, outside the old clip region"
    );
}

/// Clearing the whole target is a raw write, as `clearRect` is in Canvas 2D: it
/// leaves the clip in place for the next frame's draws.
#[test]
fn a_full_target_clear_keeps_the_clip() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let frames = common::render_frames(&device, &queue, W, H, Color::white(), 2, |canvas, frame| {
        if frame == 0 {
            // Two contours keep the clip off the analytic shape paths.
            let mut left = Path::new();
            left.rect(0.0, 0.0, 32.0, 64.0);
            left.rect(0.0, 0.0, 32.0, 64.0);
            canvas.clip_path(&left, FillRule::NonZero);
        } else {
            canvas.clear_rect(0, 0, W, H, Color::white());
        }
        full_red_rect(canvas);
    });
    assert_eq!(px(&frames[1], 16, 32), RED);
    assert_eq!(px(&frames[1], 48, 32), WHITE, "the clip outlives the clear");
}
