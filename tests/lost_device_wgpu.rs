//! Frames flushed after the device is lost, as by a GPU reset or a driver
//! update, are skipped instead of panicking: the application hears of the loss
//! from wgpu, which can be after the next frame. Skips without a GPU adapter.
#![cfg(feature = "wgpu")]

mod common;

use common::{headless_device, render_rgba};
use femtovg::{
    renderer::{SubmissionSlicing, WGPURenderer},
    Canvas, Color, ImageFilter, ImageFlags, ImageId, LayerEffects, Paint, Path, PixelFormat, RenderTarget,
};
use rgb::RGBA8;

const SIZE: u32 = 64;

/// A frame with an upload, a filtered layer, fills and a stroke, and `squares`
/// more fills, enough of which outgrow the renderer's buffers.
fn draw(canvas: &mut Canvas<WGPURenderer>, image: ImageId, squares: usize) {
    let source = vec![RGBA8::new(200, 40, 40, 255); 16 * 16];
    // An upload to a lost device can be an error, but no panic.
    let _ = canvas.update_image(image, imgref::Img::new(&source[..], 16, 16), 0, 0);
    canvas.set_size(SIZE, SIZE, 1.0);
    canvas.clear_rect(0, 0, SIZE, SIZE, Color::white());
    let mut concave = Path::new();
    concave.move_to(4.0, 4.0);
    concave.line_to(60.0, 4.0);
    concave.line_to(32.0, 20.0);
    concave.line_to(60.0, 60.0);
    concave.line_to(4.0, 60.0);
    concave.close();
    canvas.fill_path(&concave, &Paint::color(Color::black()));
    canvas.stroke_path(&concave, &Paint::color(Color::rgb(0, 0, 255)).with_line_width(3.0));
    let mut square = Path::new();
    square.rect(20.0, 20.0, 16.0, 16.0);
    canvas.save();
    canvas.begin_layer(&LayerEffects::new().with_filters(&[ImageFilter::gaussian_blur(2.0)]));
    canvas.fill_path(&square, &Paint::image(image, 20.0, 20.0, 16.0, 16.0, 0.0, 1.0));
    canvas.end_layer();
    canvas.restore();
    for _ in 0..squares {
        canvas.fill_path(&square, &Paint::color(Color::rgb(200, 40, 40)));
    }
}

#[test]
fn frames_on_a_lost_device_are_skipped() {
    for slicing in [None, Some(SubmissionSlicing { passes: 1 })] {
        // Before the first frame, once the belt has staging to reuse, and with
        // an upload staged for the next frame.
        for (frames, upload) in [(0, false), (3, false), (1, true)] {
            let Some((device, queue)) = headless_device() else {
                return;
            };
            let mut renderer = WGPURenderer::new(device.clone(), queue.clone());
            renderer.set_submission_slicing(slicing);
            let mut canvas = Canvas::new(renderer).unwrap();
            let output = output(&device);
            let image = canvas
                .create_image_empty(16, 16, PixelFormat::Rgba8, ImageFlags::empty())
                .unwrap();
            for _ in 0..frames {
                draw(&mut canvas, image, 0);
                let commands = canvas.flush_to_output(&output);
                assert!(commands.is_some());
                queue.submit(commands);
                device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            }
            if upload {
                let source = vec![RGBA8::new(1, 2, 3, 255); 16 * 16];
                canvas
                    .update_image(image, imgref::Img::new(&source[..], 16, 16), 0, 0)
                    .unwrap();
            }

            device.destroy();
            for frame in 0..3 {
                draw(&mut canvas, image, frame * 1000);
                let commands = canvas.flush_to_output(&output);
                if slicing.is_none() {
                    assert!(
                        commands.is_none(),
                        "frame {frame} after the loss, {frames} before it, upload {upload}"
                    );
                }
                queue.submit(commands);
            }
            canvas.set_render_target(RenderTarget::Image(image));
            canvas.delete_image(image);
            drop(canvas);
        }
    }

    // The application goes on with a new device.
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let pixels = render_rgba(&device, &queue, SIZE, SIZE, Color::white(), |canvas| {
        let image = canvas
            .create_image_empty(16, 16, PixelFormat::Rgba8, ImageFlags::empty())
            .unwrap();
        draw(canvas, image, 0);
    });
    let at = |x: usize, y: usize| &pixels[(y * SIZE as usize + x) * 4..][..3];
    assert_eq!(at(10, 50), [0, 0, 0]);
    assert_eq!(at(28, 28), [200, 40, 40]);
}

fn output(device: &wgpu::Device) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}
