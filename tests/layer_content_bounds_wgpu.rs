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

// Large enough that a crop, at least 512 px a side, is smaller than the store.
const W: u32 = 1200;
const H: u32 = 900;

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
        // The shadow's blur samples where its coverage image's size puts
        // them, which the crop changes: 1/255 at most.
        let tolerance = if shadow { 1 } else { 0 };
        assert!(
            worst <= tolerance,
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
    // A 40 px disc and a blur reach of 20 px: 80 px, a crop of the least
    // side, 512 px.
    common::layer_store_cost(&canvas, 512, 512)
}

/// A blurred disc whose crop takes the store a larger layer just released:
/// the store is cleared and spans a region placed around the disc, so the
/// disc draws exactly as it does alone, with nothing left of the first
/// layer's red and no blur clamped at a store edge inside its reach; and the
/// frame allocates nothing for it.
#[test]
fn a_crop_in_a_reused_larger_store_draws_what_it_draws_alone() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    // Large enough that both crops are smaller than the canvas's store.
    const BW: u32 = 1600;
    const BH: u32 = 1000;
    let blur = [ImageFilter::gaussian_blur(5.0)];
    let disc = |canvas: &mut Canvas<WGPURenderer>| {
        // Near the canvas's bottom-right corner, so a store placed at the
        // first crop's origin would cut it.
        let fx = LayerEffects::new()
            .with_filters(&blur)
            .with_content_bounds(1520.0, 920.0, 40.0, 40.0);
        assert!(canvas.begin_layer(&fx));
        let mut path = Path::new();
        path.circle(1540.0, 940.0, 20.0);
        canvas.fill_path(&path, &Paint::color(Color::rgb(20, 90, 200)));
        canvas.end_layer();
    };
    let red = |canvas: &mut Canvas<WGPURenderer>| {
        // An opaque layer filling a store larger than the disc's 512 x 512.
        let fx = LayerEffects::new()
            .with_opacity(0.0)
            .with_filters(&blur)
            .with_content_bounds(10.0, 10.0, 700.0, 300.0);
        assert!(canvas.begin_layer(&fx));
        canvas.clear_rect(0, 0, BW, BH, Color::rgb(255, 0, 0));
        canvas.end_layer();
    };
    let mut bytes = (0, 0);
    let alone = render_rgba(&device, &queue, BW, BH, Color::white(), |canvas| disc(canvas));
    let after = render_rgba(&device, &queue, BW, BH, Color::white(), |canvas| {
        red(canvas);
        bytes.0 = canvas.transient_image_bytes();
        disc(canvas);
        bytes.1 = canvas.transient_image_bytes();
    });
    assert_eq!(bytes.1, bytes.0, "the disc's layer took a store of its own");
    let (worst, at) = alone
        .iter()
        .zip(&after)
        .enumerate()
        .map(|(i, (a, b))| ((*a as i32 - *b as i32).abs(), i / 4))
        .max()
        .unwrap_or((0, 0));
    let at = (at as u32 % BW, at as u32 / BW);
    assert_ne!(pixel(&alone, BW, 1540, 940), [255, 255, 255, 255], "the disc is drawn");
    assert_eq!(
        worst,
        0,
        "differs by {worst}/255 at {at:?}: {:?} vs {:?}",
        pixel(&alone, BW, at.0, at.1),
        pixel(&after, BW, at.0, at.1)
    );
}

/// A gradient dithers by where each pixel lands on the canvas, not where a
/// crop puts it in its store: a gradient disc in a layer, alone or nested in
/// a second one, draws the same from a store spanning the canvas, from a
/// crop, and from a crop placed in a larger store another layer released - a
/// placement that depends on what was drawn before.
#[test]
fn a_gradient_in_a_crop_dithers_as_in_a_full_store() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    const BW: u32 = 1600;
    const BH: u32 = 1000;
    // Both stops half way between two 8-bit levels: every pixel rounds by the
    // dither alone, whatever the gradient's position rounds to.
    let grey = Color::rgbf(90.5 / 255.0, 90.5 / 255.0, 90.5 / 255.0);
    let disc = |canvas: &mut Canvas<WGPURenderer>, bounded: bool| {
        let mut fx = LayerEffects::new().with_opacity(0.8);
        if bounded {
            fx = fx.with_content_bounds(1300.0, 700.0, 200.0, 200.0);
        }
        assert!(canvas.begin_layer(&fx));
        let mut path = Path::new();
        path.circle(1400.0, 800.0, 100.0);
        canvas.fill_path(&path, &Paint::linear_gradient(1300.0, 700.0, 1500.0, 900.0, grey, grey));
        canvas.end_layer();
    };
    let nested = |canvas: &mut Canvas<WGPURenderer>, bounded: bool| {
        let mut fx = LayerEffects::new().with_opacity(0.9);
        if bounded {
            fx = fx.with_content_bounds(1200.0, 600.0, 400.0, 400.0);
        }
        assert!(canvas.begin_layer(&fx));
        disc(canvas, bounded);
        canvas.end_layer();
    };
    let red = |canvas: &mut Canvas<WGPURenderer>| {
        let fx = LayerEffects::new()
            .with_opacity(0.0)
            .with_filters(&[ImageFilter::gaussian_blur(5.0)])
            .with_content_bounds(10.0, 10.0, 700.0, 300.0);
        assert!(canvas.begin_layer(&fx));
        canvas.clear_rect(0, 0, BW, BH, Color::rgb(255, 0, 0));
        canvas.end_layer();
    };
    for (name, draw) in [
        ("alone", &disc as &dyn Fn(&mut Canvas<WGPURenderer>, bool)),
        ("nested", &nested),
    ] {
        let full = render_rgba(&device, &queue, BW, BH, Color::white(), |canvas| draw(canvas, false));
        let cropped = render_rgba(&device, &queue, BW, BH, Color::white(), |canvas| draw(canvas, true));
        let placed = render_rgba(&device, &queue, BW, BH, Color::white(), |canvas| {
            red(canvas);
            draw(canvas, true);
        });
        let disc_pixels = (1350..1450).flat_map(|x| (750..850).map(move |y| (x, y)));
        let levels: std::collections::BTreeSet<u8> = disc_pixels.map(|(x, y)| pixel(&full, BW, x, y)[0]).collect();
        assert_eq!(
            levels.len(),
            2,
            "{name}: the dither picks between two levels: {levels:?}"
        );
        // Inside the disc's antialiased edge, whose coverage the shifted
        // geometry rounds differently by a few millionths.
        let inside: Vec<(u32, u32)> = (1300..1500)
            .flat_map(|x| (700..900).map(move |y| (x, y)))
            .filter(|&(x, y)| (x as f32 + 0.5 - 1400.0).hypot(y as f32 + 0.5 - 800.0) < 98.0)
            .collect();
        for (how, other) in [("cropped", &cropped), ("placed in a released store", &placed)] {
            let moved: Vec<_> = inside
                .iter()
                .filter(|&&(x, y)| pixel(&full, BW, x, y) != pixel(other, BW, x, y))
                .collect();
            assert!(
                moved.is_empty(),
                "{name}, {how}: {} pixels differ, first at {:?}",
                moved.len(),
                moved[0]
            );
            let (worst, _) = worst_difference(&full, other);
            assert!(worst <= 1, "{name}, {how}: an edge pixel differs by {worst}/255");
        }
    }
}
