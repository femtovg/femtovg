//! Headless GPU tests for `LayerEffects::with_content_bounds`: a layer told
//! where its content stays draws the same pixels from a store cropped to it,
//! for a single-pass blur, a pyramid blur, a layer that casts a shadow and a
//! rotated layer; and a filter the budget has no room for is left out
//! visibly - the content draws sharp - and counted. Skips without a GPU
//! adapter.
#![cfg(feature = "wgpu")]

use femtovg::{renderer::WGPURenderer, Canvas, Color, ImageFilter, LayerEffects, Paint, Path};

mod common;
use common::{headless_device, pixel, render_rgba};

const W: u32 = 320;
const H: u32 = 240;

/// A disc at (110, 120) of radius 20 in a layer with `filters`, bounded or
/// not, under a rotation about the disc's centre by `angle`, on white.
fn disc_layer(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    filters: &[ImageFilter],
    shadow: bool,
    angle: f32,
    bounded: bool,
) -> (Vec<u8>, usize) {
    let mut bytes = 0;
    let out = render_rgba(
        device,
        queue,
        W,
        H,
        Color::white(),
        |canvas: &mut Canvas<WGPURenderer>| {
            canvas.set_filter_work_budget(u64::MAX);
            canvas.translate(110.0, 120.0);
            canvas.rotate(angle);
            if shadow {
                canvas.set_shadow_color(Color::rgba(0, 0, 0, 160));
                canvas.set_shadow_offset(12.0, 8.0);
                canvas.set_shadow_blur(10.0);
            }
            let mut fx = LayerEffects::new().with_opacity(0.8).with_filters(filters);
            if bounded {
                fx = fx.with_content_bounds(-21.0, -21.0, 42.0, 42.0);
            }
            assert!(canvas.begin_layer(&fx));
            bytes = canvas.transient_image_bytes();
            let mut path = Path::new();
            path.circle(0.0, 0.0, 20.0);
            canvas.fill_path(&path, &Paint::color(Color::rgb(20, 90, 200)));
            canvas.end_layer();
        },
    );
    (out, bytes)
}

fn worst_difference(a: &[u8], b: &[u8]) -> (i32, (u32, u32)) {
    let (worst, at) = a
        .iter()
        .zip(b)
        .enumerate()
        .map(|(i, (a, b))| ((*a as i32 - *b as i32).abs(), i / 4))
        .max()
        .unwrap_or((0, 0));
    (worst, (at as u32 % W, at as u32 / W))
}

/// The cropped store holds everything the content and its filters reach, so
/// the composite is the same, from a fraction of the memory.
#[test]
fn bounded_layers_draw_what_unbounded_layers_draw() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    for (name, filters, shadow, angle) in [
        ("blur 4", vec![ImageFilter::gaussian_blur(4.0)], false, 0.0),
        ("blur 24, a pyramid", vec![ImageFilter::gaussian_blur(24.0)], false, 0.0),
        ("a shadow", vec![], true, 0.0),
        ("blur 6, rotated", vec![ImageFilter::gaussian_blur(6.0)], false, 0.6),
    ] {
        let (full, full_bytes) = disc_layer(&device, &queue, &filters, shadow, angle, false);
        let (bounded, bytes) = disc_layer(&device, &queue, &filters, shadow, angle, true);
        assert_ne!(
            pixel(&full, W, 110, 120),
            [255, 255, 255, 255],
            "{name}: the disc is drawn"
        );
        let (worst, at) = worst_difference(&full, &bounded);
        assert_eq!(
            worst,
            0,
            "{name}: differs by {worst}/255 at {at:?}: {:?} vs {:?}",
            pixel(&full, W, at.0, at.1),
            pixel(&bounded, W, at.0, at.1)
        );
        assert!(bytes < full_bytes, "{name}: {bytes} bytes bounded, {full_bytes} not");
    }
}

/// A filter that does not fit the transient budget is left out: the disc
/// composites sharp, where the blur would have spread it, and the canvas
/// counts the omission.
#[test]
fn an_over_budget_filter_is_left_out_visibly_and_counted() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let draw = |budget: Option<usize>| {
        let mut degraded = Default::default();
        let out = render_rgba(
            &device,
            &queue,
            W,
            H,
            Color::white(),
            |canvas: &mut Canvas<WGPURenderer>| {
                if let Some(bytes) = budget {
                    // The capture fits, its filter images do not.
                    canvas.set_transient_image_budget(bytes);
                }
                let fx = LayerEffects::new()
                    .with_filters(&[ImageFilter::gaussian_blur(6.0)])
                    .with_content_bounds(90.0, 100.0, 40.0, 40.0);
                assert!(canvas.begin_layer(&fx), "the layer captures");
                let mut path = Path::new();
                path.circle(110.0, 120.0, 20.0);
                canvas.fill_path(&path, &Paint::color(Color::rgb(20, 90, 200)));
                canvas.end_layer();
                degraded = canvas.degraded_effects();
            },
        );
        (out, degraded)
    };
    let (blurred, degraded) = draw(None);
    assert!(degraded.is_empty(), "{degraded:?}");
    let (sharp, degraded) = draw(Some(common_capture_budget(&device, &queue)));
    assert_eq!(degraded.filters_omitted_for_memory, 1, "{degraded:?}");
    // Just inside the disc's edge the blur lightens it; just outside it tints.
    assert_eq!(pixel(&sharp, W, 110, 102), [20, 90, 200, 255]);
    assert_ne!(pixel(&blurred, W, 110, 102), [20, 90, 200, 255]);
    assert_eq!(pixel(&sharp, W, 110, 97), [255, 255, 255, 255]);
    assert_ne!(pixel(&blurred, W, 110, 97), [255, 255, 255, 255]);
}

/// Room for the bounded layer's capture and nothing more.
fn common_capture_budget(device: &wgpu::Device, queue: &wgpu::Queue) -> usize {
    let renderer = WGPURenderer::new(device.clone(), queue.clone());
    let canvas = Canvas::new(renderer).expect("canvas");
    // A 40 px disc and a blur reach of 20 px: 80 px, a 128 px store.
    common::layer_store_cost(&canvas, 128, 128)
}
