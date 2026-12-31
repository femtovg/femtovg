//! `Canvas::clear_rect` on the OpenGL backend stores the premultiplied color, as every draw does
//! and as the WGPU backend's clear does, so an image cleared to a translucent color composites as
//! that color. Runs on a headless EGL device (Mesa's llvmpipe works); without one it skips, unless
//! `FEMTOVG_REQUIRE_GPU` is `gl`.
#![cfg(target_os = "linux")]

use femtovg::{
    renderer::OpenGl, Canvas, Color, CompositeOperation, ImageFlags, ImageId, Paint, Path, PixelFormat, RenderTarget,
};
use glow::HasContext;
use glutin::{
    api::egl::{context::PossiblyCurrentContext, device::Device, display::Display},
    config::{ConfigSurfaceTypes, ConfigTemplateBuilder},
    context::{ContextApi, ContextAttributesBuilder},
    display::GlDisplay,
};

const SIZE: u32 = 4;

struct Gl {
    canvas: Canvas<OpenGl>,
    gl: glow::Context,
    _context: PossiblyCurrentContext,
}

fn headless_gl() -> Option<Gl> {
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
    canvas.set_size(SIZE, SIZE, 1.0);
    Some(Gl {
        canvas,
        gl,
        _context: context,
    })
}

impl Gl {
    fn image(&mut self) -> ImageId {
        self.canvas
            .create_image_empty(
                SIZE as usize,
                SIZE as usize,
                PixelFormat::Rgba8,
                ImageFlags::PREMULTIPLIED,
            )
            .expect("image")
    }

    /// Runs `draw` into `target` and returns its centre pixel.
    fn draw(&mut self, target: ImageId, draw: impl FnOnce(&mut Canvas<OpenGl>)) -> [u8; 4] {
        self.canvas.set_render_target(RenderTarget::Image(target));
        draw(&mut self.canvas);
        self.canvas.flush();
        let texture = self.canvas.get_native_texture(target).expect("texture");
        let mut out = [0u8; 4];
        unsafe {
            assert_eq!(self.gl.get_error(), glow::NO_ERROR);
            let fbo = self.gl.create_framebuffer().expect("framebuffer");
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            self.gl.read_pixels(
                2,
                2,
                1,
                1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut out)),
            );
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.delete_framebuffer(fbo);
        }
        out
    }
}

fn whole() -> Path {
    let mut path = Path::new();
    path.rect(0.0, 0.0, SIZE as f32, SIZE as f32);
    path
}

#[test]
fn a_translucent_clear_stores_the_premultiplied_color() {
    let Some(mut gl) = headless_gl() else {
        return;
    };
    let color = Color::rgba(200, 100, 50, 128);
    let target = gl.image();
    let filled = gl.draw(target, |canvas| {
        canvas.global_composite_operation(CompositeOperation::Copy);
        canvas.fill_path(&whole(), &Paint::color(color));
        canvas.global_composite_operation(CompositeOperation::SourceOver);
    });
    assert_eq!(filled, [100, 50, 25, 128], "a Copy fill");
    let cleared = gl.draw(target, |canvas| canvas.clear_rect(0, 0, SIZE, SIZE, color));
    assert_eq!(cleared, filled, "a clear");

    let over = gl.image();
    let composited = gl.draw(over, |canvas| {
        canvas.clear_rect(0, 0, SIZE, SIZE, Color::white());
        canvas.fill_path(
            &whole(),
            &Paint::image(target, 0.0, 0.0, SIZE as f32, SIZE as f32, 0.0, 1.0),
        );
    });
    assert_eq!(composited, [227, 177, 152, 255], "the cleared image over white");
}
