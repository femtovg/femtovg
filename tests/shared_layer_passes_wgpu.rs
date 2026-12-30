#![cfg(feature = "wgpu")]
//! Layers that do not depend on each other draw side by side in shared
//! textures, a pass for all their contents and one for each filter draw they
//! have in common. That moves where a layer's pixels are made, never what
//! they are.

use femtovg::{
    renderer::WGPURenderer, BlendMode, Canvas, Color, CompositeOperation, FillRule, ImageFilter, ImageFlags, ImageId,
    LayerEffects, MaskKind, MorphologyOperator, Paint, Path, PixelFormat, RenderTarget, Transform2D, TurbulenceKind,
};
use rand::{rngs::StdRng, RngExt, SeedableRng};

mod common;
use common::{headless_device, render_frames_on};

const W: u32 = 240;
const H: u32 = 180;

/// Two frames of `draw`, with layers sharing passes or not, and the render
/// passes of the last one.
fn frames(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    shared: bool,
    mut draw: impl FnMut(&mut Canvas<WGPURenderer>, usize),
) -> (Vec<Vec<u8>>, u32) {
    let mut renderer = WGPURenderer::new(device.clone(), queue.clone());
    if !shared {
        renderer.set_shared_layer_budget(0);
    }
    let (frames, canvas) = render_frames_on(device, queue, W, H, Color::white(), renderer, 2, |canvas, frame| {
        draw(canvas, frame)
    });
    (frames, canvas.renderer().last_frame_slices().iter().sum())
}

fn max_difference(a: &[u8], b: &[u8]) -> (u8, usize) {
    let differences = || a.iter().zip(b).map(|(a, b)| a.abs_diff(*b));
    (
        differences().max().unwrap_or(0),
        differences().filter(|&difference| difference > 0).count(),
    )
}

fn square(x: f32, y: f32, side: f32) -> Path {
    let mut path = Path::new();
    path.rect(x, y, side, side);
    path
}

/// Twenty blurred layers take the passes of one: their contents, the two
/// draws of the blur, and the screen.
#[test]
fn layers_side_by_side_share_their_passes() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let draw = |canvas: &mut Canvas<WGPURenderer>, _| {
        for i in 0..20 {
            let blur = LayerEffects::new().with_filters(&[ImageFilter::gaussian_blur(2.0)]);
            assert!(canvas.begin_layer(&blur));
            let (x, y) = ((i % 5) as f32 * 45.0 + 10.0, (i / 5) as f32 * 40.0 + 10.0);
            canvas.fill_path(&square(x, y, 20.0), &Paint::color(Color::rgb(i * 12, 90, 200)));
            canvas.end_layer();
        }
    };
    let (apart, passes) = frames(&device, &queue, false, draw);
    assert!(passes >= 80, "{passes} passes apart");
    let (shared, passes) = frames(&device, &queue, true, draw);
    assert_eq!(passes, 4);
    assert_eq!(max_difference(&apart[1], &shared[1]).0, 0);
}

/// A large blur's halvings and its scale back up join in, between images of
/// other sizes than the layer's.
#[test]
fn large_blurs_share_their_passes() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let draw = |canvas: &mut Canvas<WGPURenderer>, _| {
        for (i, sigma) in [10.0, 18.0, 40.0, 10.0, 18.0, 40.0].into_iter().enumerate() {
            let blur = LayerEffects::new().with_filters(&[ImageFilter::gaussian_blur(sigma)]);
            assert!(canvas.begin_layer(&blur));
            canvas.fill_path(
                &square(i as f32 * 37.0, 60.0, 31.0),
                &Paint::color(Color::rgb(200, 40, 90)),
            );
            canvas.end_layer();
        }
    };
    let (apart, before) = frames(&device, &queue, false, draw);
    let (shared, after) = frames(&device, &queue, true, draw);
    assert!(after * 3 < before, "{before} passes apart, {after} shared");
    assert!(max_difference(&apart[1], &shared[1]).0 <= 1);
}

/// Every kind of layer, nested and in a row, drawn over and read back,
/// clipped, masked and blended, comes out as it does in images of its own.
/// Where on a texture a shape is drawn decides how its edge rounds, which a
/// blend that divides by the coverage or a chain of filters may widen.
#[test]
fn random_layers_draw_the_same_side_by_side() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let mut fewer = 0;
    for seed in 0..64 {
        let (apart, before) = frames(&device, &queue, false, scene(seed));
        let (shared, after) = frames(&device, &queue, true, scene(seed));
        for (frame, (apart, shared)) in apart.iter().zip(&shared).enumerate() {
            let (max, count) = max_difference(apart, shared);
            assert!(
                max <= 3 && count < apart.len() / 100,
                "seed {seed}, frame {frame}: {count} channels differ, by up to {max}"
            );
        }
        assert!(after <= before, "seed {seed}: {before} passes apart, {after} shared");
        fewer += u32::from(after < before);
    }
    assert!(fewer > 40, "only {fewer} scenes shared a pass");
}

fn scene(seed: u64) -> impl FnMut(&mut Canvas<WGPURenderer>, usize) {
    let mut mask: Option<ImageId> = None;
    move |canvas, frame| {
        let mut rng = StdRng::seed_from_u64(seed * 2 + frame as u64);
        let mask = *mask.get_or_insert_with(|| {
            let flags = ImageFlags::PREMULTIPLIED | ImageFlags::FLIP_Y;
            let image = canvas.create_image_empty(64, 64, PixelFormat::Rgba8, flags).unwrap();
            canvas.with_render_target(RenderTarget::Image(image), |canvas| {
                canvas.clear_rect(0, 0, 64, 64, Color::rgbaf(0.0, 0.0, 0.0, 0.0));
                canvas.fill_path(&square(8.0, 8.0, 40.0), &Paint::color(Color::white()));
            });
            image
        });
        canvas.set_filter_work_budget(u64::MAX);
        let mut open = 0;
        for _ in 0..60 {
            match rng.random_range(0..14) {
                0..=3 if open < 5 => {
                    canvas.save();
                    let opened = canvas.begin_layer(&effects(&mut rng, mask));
                    assert!(opened);
                    open += 1;
                }
                4..=6 if open > 0 => {
                    canvas.end_layer();
                    canvas.restore();
                    open -= 1;
                }
                7 => {
                    canvas.save();
                    let mut clip = Path::new();
                    clip.circle(rng.random_range(0.0..240.0), rng.random_range(0.0..180.0), 50.0);
                    canvas.clip_path(&clip, FillRule::NonZero);
                    fill(canvas, &mut rng);
                    canvas.restore();
                }
                8 => {
                    canvas.save();
                    canvas.scissor(rng.random_range(0.0..200.0), rng.random_range(0.0..150.0), 60.5, 40.0);
                    fill(canvas, &mut rng);
                    canvas.restore();
                }
                9 => {
                    canvas.save();
                    canvas.global_composite_operation(CompositeOperation::DestinationIn);
                    canvas.scissor(20.0, 20.0, 180.0, 130.0);
                    fill(canvas, &mut rng);
                    canvas.restore();
                }
                10 => {
                    // Layers that read the image before and after see it so.
                    canvas.with_render_target(RenderTarget::Image(mask), |canvas| {
                        let (x, alpha) = (rng.random_range(0..40), rng.random());
                        canvas.clear_rect(x, 10, 20, 30, Color::rgbaf(0.0, alpha, 0.0, alpha));
                    });
                }
                11 => {
                    canvas.with_render_target(RenderTarget::Image(mask), |canvas| {
                        canvas.clear_rect(0, 0, 64, 64, Color::rgbaf(1.0, 0.5, 0.0, 1.0));
                    });
                }
                _ => fill(canvas, &mut rng),
            }
        }
        for _ in 0..open {
            canvas.end_layer();
            canvas.restore();
        }
    }
}

fn effects(rng: &mut StdRng, mask: ImageId) -> LayerEffects {
    let mut effects = LayerEffects::new().with_opacity(rng.random_range(0.3..1.0));
    let mut filters = Vec::new();
    for _ in 0..rng.random_range(0..3) {
        filters.push(match rng.random_range(0..8) {
            0 | 1 => ImageFilter::gaussian_blur(rng.random_range(0.5..7.0)),
            2 => ImageFilter::gaussian_blur(rng.random_range(8.5..40.0)),
            3 => ImageFilter::brightness(rng.random_range(0.3..1.0)),
            4 => ImageFilter::Offset {
                dx: rng.random_range(-20.0..20.0_f32).round(),
                dy: rng.random_range(-20.0..20.0_f32).round(),
            },
            5 => ImageFilter::Morphology {
                radius_x: rng.random_range(0..5) as f32,
                radius_y: rng.random_range(0..5) as f32,
                operator: MorphologyOperator::Dilate,
            },
            6 => {
                // A constant alpha paints beyond the content.
                let mut matrix = ImageFilter::IDENTITY_MATRIX;
                matrix[19] = 0.2;
                ImageFilter::ColorMatrix { matrix }
            }
            _ => ImageFilter::Turbulence {
                base_frequency: [0.05, 0.08],
                num_octaves: 2,
                seed: 3,
                stitch_tiles: rng.random(),
                kind: TurbulenceKind::FractalNoise,
                transform: Transform2D::identity(),
            },
        });
    }
    if !filters.is_empty() {
        effects = effects.with_filters(&filters);
    }
    match rng.random_range(0..7) {
        0 => effects.with_blend(BlendMode::Multiply),
        1 => effects.with_blend(BlendMode::Screen),
        2 => effects.with_mask(mask, MaskKind::Alpha, 30.0, 20.0, 150.0, 120.0),
        3 => effects.with_mask(mask, MaskKind::Luminance, 0.0, 0.0, 200.0, 160.0),
        _ => effects,
    }
}

fn fill(canvas: &mut Canvas<WGPURenderer>, rng: &mut StdRng) {
    let (x, y) = (rng.random_range(-20.0..220.0), rng.random_range(-20.0..170.0));
    let color = Color::rgba(rng.random(), rng.random(), rng.random(), rng.random_range(100..=255));
    let mut path = Path::new();
    let paint = match rng.random_range(0..4) {
        0 => {
            path.circle(x, y, 25.0);
            Paint::linear_gradient(x, y, x + 30.0, y + 20.0, color, Color::white())
        }
        1 => {
            path.move_to(x, y);
            path.line_to(x + 50.0, y + 10.0);
            path.line_to(x + 5.0, y + 40.0);
            path.line_to(x + 30.0, y - 20.0);
            path.line_to(x + 40.0, y + 45.0);
            path.close();
            Paint::color(color)
        }
        2 => {
            path.move_to(x, y);
            path.bezier_to(x + 40.0, y, x, y + 50.0, x + 60.0, y + 30.0);
            canvas.stroke_path(&path, &Paint::color(color).with_line_width(4.0));
            return;
        }
        _ => {
            path.rect(x, y, 33.0, 27.0);
            Paint::color(color)
        }
    };
    canvas.fill_path(&path, &paint);
}
