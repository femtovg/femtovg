#![cfg(feature = "wgpu")]
//! The driver keeps memory for every render pass of a submission until the
//! GPU has finished it: on Metal wgpu opens a command buffer per pass
//! (gfx-rs/wgpu#5738), about 2.4 MiB each on an M4, so a frame of a
//! thousand filter passes in one submission held 4 GB. The renderer charges
//! each pass against the pass memory budget and, once a frame's passes pass
//! it, submits the frame in slices, each after the GPU has finished the one
//! before, as the OpenGL renderer calls `glFinish`. A frame within the
//! budget is submitted as before, in one command buffer and without a wait;
//! a bounded frame draws the same pixels.

use femtovg::{renderer::WGPURenderer, Canvas, Color, ImageFilter, LayerEffects, Paint, Path};

mod common;
use common::{headless_device, render_rgba_on};

const W: u32 = 320;
const H: u32 = 240;

/// `layers` blurred squares, each in its own layer, under `budget`: the
/// pixels, the passes of each command buffer and the waits.
fn blurred_squares(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layers: usize,
    budget: usize,
) -> (Vec<u8>, Vec<u32>, u32) {
    let mut renderer = WGPURenderer::new(device.clone(), queue.clone());
    // Layers in images of their own, and so passes of their own.
    renderer.set_shared_layer_budget(0);
    let (pixels, canvas) = render_rgba_on(
        device,
        queue,
        W,
        H,
        Color::white(),
        renderer,
        |canvas: &mut Canvas<WGPURenderer>| {
            canvas.set_pass_memory_budget(budget);
            canvas.set_filter_work_budget(u64::MAX);
            for i in 0..layers {
                let fx = LayerEffects::new().with_filters(&[ImageFilter::gaussian_blur(3.0)]);
                assert!(canvas.begin_layer(&fx));
                let mut path = Path::new();
                path.rect((i % 10) as f32 * 30.0 + 8.0, (i / 10) as f32 * 30.0 + 8.0, 16.0, 16.0);
                canvas.fill_path(&path, &Paint::color(Color::rgb((i * 40 % 256) as u8, 90, 200)));
                canvas.end_layer();
            }
        },
    );
    let renderer = canvas.renderer();
    (
        pixels,
        renderer.last_frame_slices().to_vec(),
        renderer.last_frame_waits(),
    )
}

/// Past the budget the frame goes in slices, after waits, and draws what it
/// draws in one submission.
#[test]
fn a_frame_past_the_pass_budget_is_submitted_in_slices_and_draws_the_same() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let (whole, slices, waits) = blurred_squares(&device, &queue, 60, usize::MAX);
    assert_eq!((slices.len(), waits), (1, 0), "an unbounded frame is one submission");
    // Room for a few passes' driver memory.
    let (bounded, slices, waits) = blurred_squares(&device, &queue, 60, 24 << 20);
    if device.adapter_info().backend == wgpu::Backend::Vulkan {
        // Vulkan keeps a pass's memory in its encoder's pool: not sliced, but
        // the canvas leaves filters out past the budget.
        assert_eq!((slices.len(), waits), (1, 0));
        return;
    } else {
        assert!(waits > 0 && slices.len() > 1, "{waits} waits, slices {slices:?}");
    }
    let worst = whole
        .iter()
        .zip(&bounded)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap_or(0);
    assert_eq!(worst, 0, "the bounded frame differs by {worst}/255");
}

/// A frame of a dozen blurred layers, as a busy UI draws, stays within the
/// default budget: one submission, no wait.
#[test]
fn an_ordinary_frame_never_waits() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let (_, slices, waits) = blurred_squares(&device, &queue, 12, 384 << 20);
    assert_eq!((slices.len(), waits), (1, 0), "slices {slices:?}");
}
