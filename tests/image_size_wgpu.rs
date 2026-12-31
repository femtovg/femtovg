//! An image of a size wgpu cannot create is an error of the call that asks
//! for it. wgpu itself only tells the device's error handler, which panics by
//! default, as the one `headless_device_limited` sets does.
//! Skips without a GPU adapter.
#![cfg(feature = "wgpu")]

mod common;

use common::{headless_device_limited, render_rgba};
use femtovg::{renderer::WGPURenderer, Canvas, Color, ErrorKind, ImageFlags, Paint, Path, PixelFormat};
use rgb::RGBA8;

const LIMIT: usize = 2048;
const UNSUPPORTED: [(usize, usize); 6] = [
    (LIMIT + 1, 4),
    (4, LIMIT + 1),
    // Its low 32 bits are a size wgpu would create.
    ((1 << 32) + 4, 4),
    (0, 4),
    (4, 0),
    (0, 0),
];

fn canvas() -> Option<Canvas<WGPURenderer>> {
    let (device, queue) = headless_device_limited(LIMIT as u32)?;
    Some(Canvas::new(WGPURenderer::new(device, queue)).unwrap())
}

#[test]
fn an_unsupported_size_is_an_error() {
    let Some(mut canvas) = canvas() else { return };
    for format in [PixelFormat::Rgba8, PixelFormat::Rgb8, PixelFormat::Gray8] {
        for flags in [ImageFlags::empty(), ImageFlags::GENERATE_MIPMAPS] {
            for (width, height) in UNSUPPORTED {
                let result = canvas.create_image_empty(width, height, format, flags);
                assert!(
                    matches!(result, Err(ErrorKind::UnsupportedImageSize)),
                    "{width}x{height} {format:?} {flags:?}: {result:?}"
                );
            }
            for (width, height) in [(LIMIT, 1), (1, LIMIT)] {
                canvas.create_image_empty(width, height, format, flags).unwrap();
            }
        }
    }

    let pixels = vec![RGBA8::new(1, 2, 3, 255); LIMIT + 1];
    for (width, height) in [(LIMIT + 1, 1), (1, LIMIT + 1)] {
        let result = canvas.create_image(imgref::Img::new(&pixels[..], width, height), ImageFlags::empty());
        assert!(
            matches!(result, Err(ErrorKind::UnsupportedImageSize)),
            "{width}x{height} with pixels: {result:?}"
        );
    }
}

#[test]
fn a_failed_realloc_keeps_the_image() {
    let Some((device, queue)) = headless_device_limited(LIMIT as u32) else {
        return;
    };
    let red = [255, 0, 0, 255];
    let pixels = render_rgba(&device, &queue, 64, 8, Color::black(), |canvas| {
        let source = vec![RGBA8::from(red); 64 * 8];
        let image = canvas
            .create_image(imgref::Img::new(&source[..], 64, 8), ImageFlags::empty())
            .unwrap();
        for (width, height) in UNSUPPORTED {
            let result = canvas.realloc_image(image, width, height, PixelFormat::Rgba8, ImageFlags::empty());
            assert!(
                matches!(result, Err(ErrorKind::UnsupportedImageSize)),
                "{width}x{height}: {result:?}"
            );
            assert_eq!(canvas.image_size(image).unwrap(), (64, 8));
        }
        let mut path = Path::new();
        path.rect(0.0, 0.0, 64.0, 8.0);
        canvas.fill_path(&path, &Paint::image(image, 0.0, 0.0, 64.0, 8.0, 0.0, 1.0));
    });
    assert!(pixels.chunks(4).all(|pixel| pixel == red));
}
