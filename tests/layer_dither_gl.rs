//! On OpenGL, a gradient in a layer dithers by where each pixel lands on the
//! target, not where a crop puts it in its store: the store's place in the
//! pool depends on what was drawn before. Runs on a headless EGL device
//! (Mesa's llvmpipe works); without one it skips, unless
//! `FEMTOVG_REQUIRE_GPU` is `gl`.
#![cfg(target_os = "linux")]

use femtovg::{
    renderer::OpenGl, Canvas, Color, ImageFilter, ImageFlags, LayerEffects, Paint, Path, PixelFormat, RenderTarget,
};
use glow::HasContext;
use glutin::{
    api::egl::{context::PossiblyCurrentContext, device::Device, display::Display},
    config::{ConfigSurfaceTypes, ConfigTemplateBuilder},
    context::{ContextApi, ContextAttributesBuilder},
    display::GlDisplay,
};

// Large enough that a crop, at least 512 px a side, is smaller than the store.
const W: u32 = 1600;
const H: u32 = 1000;

fn headless_gl() -> Option<(Canvas<OpenGl>, glow::Context, PossiblyCurrentContext)> {
    let found = Device::query_devices().ok().and_then(|mut devices| {
        devices.find_map(|device| unsafe {
            let display = Display::with_device(&device, None).ok()?;
            let template = ConfigTemplateBuilder::new()
                .with_surface_type(ConfigSurfaceTypes::empty())
                .build();
            let config = display.find_configs(template).ok()?.next()?;
            let context = display
                .create_context(
                    &config,
                    &ContextAttributesBuilder::new()
                        .with_context_api(ContextApi::OpenGl(None))
                        .build(None),
                )
                .ok()?;
            Some((display, context.make_current_surfaceless().ok()?))
        })
    });
    let Some((display, context)) = found else {
        let require = std::env::var("FEMTOVG_REQUIRE_GPU").unwrap_or_default();
        assert!(
            !require.trim().eq_ignore_ascii_case("gl"),
            "FEMTOVG_REQUIRE_GPU=gl but no EGL device was found"
        );
        eprintln!("skipping: no EGL device");
        return None;
    };
    let gl = unsafe { glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name)) };
    let renderer = unsafe { OpenGl::new_from_function_cstr(|name| display.get_proc_address(name)) }.expect("renderer");
    let mut canvas = Canvas::new(renderer).expect("canvas");
    canvas.set_size(W, H, 1.0);
    Some((canvas, gl, context))
}

/// Draws `draw` into a white image target and reads its pixels back.
fn render(canvas: &mut Canvas<OpenGl>, gl: &glow::Context, draw: impl FnOnce(&mut Canvas<OpenGl>)) -> Vec<u8> {
    let target = canvas
        .create_image_empty(W as usize, H as usize, PixelFormat::Rgba8, ImageFlags::empty())
        .expect("target");
    canvas.set_render_target(RenderTarget::Image(target));
    canvas.clear_rect(0, 0, W, H, Color::white());
    draw(canvas);
    canvas.flush();
    let texture = canvas.get_native_texture(target).expect("texture");
    let mut out = vec![0u8; (W * H * 4) as usize];
    unsafe {
        assert_eq!(gl.get_error(), glow::NO_ERROR);
        let fbo = gl.create_framebuffer().expect("framebuffer");
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        gl.read_pixels(
            0,
            0,
            W as i32,
            H as i32,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut out)),
        );
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.delete_framebuffer(fbo);
    }
    canvas.set_render_target(RenderTarget::Screen);
    canvas.delete_image(target);
    out
}

/// The red of a pixel at (x, y) counted from the image's first row.
fn red(pixels: &[u8], x: u32, y: u32) -> u8 {
    pixels[((y * W + x) * 4) as usize]
}

/// A gradient disc in a layer, alone or nested in a second one, draws the
/// same from a store spanning the target, from a crop, and from a crop
/// placed in a larger store another layer released.
#[test]
fn a_gradient_in_a_crop_dithers_as_in_a_full_store() {
    let Some((mut canvas, gl, _context)) = headless_gl() else {
        return;
    };
    // Both stops half way between two 8-bit levels: every pixel rounds by the
    // dither alone, whatever the gradient's position rounds to.
    let grey = Color::rgbf(90.5 / 255.0, 90.5 / 255.0, 90.5 / 255.0);
    let disc = |canvas: &mut Canvas<OpenGl>, bounded: bool| {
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
    let nested = |canvas: &mut Canvas<OpenGl>, bounded: bool| {
        let mut fx = LayerEffects::new().with_opacity(0.9);
        if bounded {
            fx = fx.with_content_bounds(1200.0, 600.0, 400.0, 400.0);
        }
        assert!(canvas.begin_layer(&fx));
        disc(canvas, bounded);
        canvas.end_layer();
    };
    let released = |canvas: &mut Canvas<OpenGl>| {
        let fx = LayerEffects::new()
            .with_opacity(0.0)
            .with_filters(&[ImageFilter::gaussian_blur(5.0)])
            .with_content_bounds(10.0, 10.0, 700.0, 300.0);
        assert!(canvas.begin_layer(&fx));
        canvas.clear_rect(0, 0, W, H, Color::rgb(255, 0, 0));
        canvas.end_layer();
    };
    // Inside the disc's antialiased edge, whose coverage the shifted geometry
    // rounds differently by a few millionths. Rows are the image's, which
    // holds the target bottom up; the disc is symmetric about its centre.
    let inside: Vec<(u32, u32)> = (1300..1500)
        .flat_map(|x| (100..300).map(move |y| (x, y)))
        .filter(|&(x, y)| (x as f32 + 0.5 - 1400.0).hypot(y as f32 + 0.5 - 200.0) < 98.0)
        .collect();
    for (name, draw) in [
        ("alone", &disc as &dyn Fn(&mut Canvas<OpenGl>, bool)),
        ("nested", &nested),
    ] {
        let full = render(&mut canvas, &gl, |canvas| draw(canvas, false));
        let cropped = render(&mut canvas, &gl, |canvas| draw(canvas, true));
        let placed = render(&mut canvas, &gl, |canvas| {
            released(canvas);
            draw(canvas, true);
        });
        let levels: std::collections::BTreeSet<u8> = inside.iter().map(|&(x, y)| red(&full, x, y)).collect();
        assert_eq!(
            levels.len(),
            2,
            "{name}: the dither picks between two levels: {levels:?}"
        );
        for (how, other) in [("cropped", &cropped), ("placed in a released store", &placed)] {
            let moved: Vec<_> = inside
                .iter()
                .filter(|&&(x, y)| red(&full, x, y) != red(other, x, y))
                .collect();
            assert!(
                moved.is_empty(),
                "{name}, {how}: {} pixels differ, first at {:?}",
                moved.len(),
                moved[0]
            );
        }
    }
}
