//! The OpenGL renderer builds a draw's program the first time that shader type is drawn with, not
//! all of them at start-up: `glLinkProgram` runs three times in `OpenGl::new`, once more for the
//! first draw of a new type and not again for the next. Runs on a headless EGL device (Mesa's
//! llvmpipe works); without one it skips, unless `FEMTOVG_REQUIRE_GPU` is `gl`.
#![cfg(target_os = "linux")]

use std::{cell::Cell, ffi::c_void};

use femtovg::{renderer::OpenGl, Canvas, Color, ImageFlags, ImageId, Paint, Path, PixelFormat, RenderTarget};
use glow::HasContext;
use glutin::{
    api::egl::{context::PossiblyCurrentContext, device::Device, display::Display},
    config::{ConfigSurfaceTypes, ConfigTemplateBuilder},
    context::{ContextApi, ContextAttributesBuilder},
    display::GlDisplay,
};

thread_local! {
    /// The driver's `glLinkProgram`, which the counting hook calls through to.
    static LINK_PROGRAM: Cell<usize> = const { Cell::new(0) };
    /// The `glLinkProgram` calls made on this thread.
    static LINKS: Cell<usize> = const { Cell::new(0) };
}

extern "system" fn counting_link_program(program: u32) {
    LINKS.set(LINKS.get() + 1);
    let real: extern "system" fn(u32) = unsafe { std::mem::transmute(LINK_PROGRAM.get()) };
    real(program)
}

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
    LINKS.set(0);
    let renderer = unsafe {
        OpenGl::new_from_function_cstr(|name| {
            let real = display.get_proc_address(name);
            if name.to_bytes() == b"glLinkProgram" {
                LINK_PROGRAM.set(real as usize);
                return counting_link_program as *const c_void;
            }
            real
        })
    }
    .expect("renderer");
    // Program 0 with and without the glyph texture, and one clip program.
    assert_eq!(LINKS.get(), 3, "programs linked by OpenGl::new");
    Some(Gl {
        canvas: Canvas::new(renderer).expect("canvas"),
        gl,
        _context: context,
    })
}

impl Gl {
    /// Fills a 4×4 image with `paint`, and returns the programs linked and the centre pixel.
    fn fill(&mut self, target: ImageId, paint: &Paint) -> (usize, [u8; 4]) {
        let links = LINKS.get();
        self.canvas.set_render_target(RenderTarget::Image(target));
        self.canvas.clear_rect(0, 0, 4, 4, Color::rgba(0, 0, 0, 0));
        let mut path = Path::new();
        path.rect(0.0, 0.0, 4.0, 4.0);
        self.canvas.fill_path(&path, paint);
        self.canvas.flush();
        assert_eq!(unsafe { self.gl.get_error() }, glow::NO_ERROR);
        (LINKS.get() - links, self.pixel(target))
    }

    fn pixel(&self, id: ImageId) -> [u8; 4] {
        let texture = self.canvas.get_native_texture(id).expect("texture");
        let mut out = [0u8; 4];
        unsafe {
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

#[test]
fn programs_are_built_on_first_draw() {
    let Some(mut gl) = headless_gl() else { return };
    let target = gl
        .canvas
        .create_image_empty(4, 4, PixelFormat::Rgba8, ImageFlags::empty())
        .expect("target");
    gl.canvas.set_size(4, 4, 1.0);

    let red = Paint::color(Color::rgb(255, 0, 0));
    assert_eq!(gl.fill(target, &red), (1, [255, 0, 0, 255]), "first solid fill");
    assert_eq!(gl.fill(target, &red), (0, [255, 0, 0, 255]), "second solid fill");

    // Program 0, built at start-up.
    let gradient = Paint::linear_gradient(0.0, 0.0, 4.0, 0.0, Color::rgb(0, 0, 255), Color::rgb(0, 0, 255));
    assert_eq!(gl.fill(target, &gradient), (0, [0, 0, 255, 255]), "gradient fill");

    let image = gl
        .canvas
        .create_image_empty(4, 4, PixelFormat::Rgba8, ImageFlags::empty())
        .expect("image");
    gl.fill(image, &Paint::color(Color::rgb(0, 255, 0)));
    let pattern = Paint::image(image, 0.0, 0.0, 4.0, 4.0, 0.0, 1.0);
    assert_eq!(gl.fill(target, &pattern), (1, [0, 255, 0, 255]), "first image fill");
    assert_eq!(gl.fill(target, &pattern), (0, [0, 255, 0, 255]), "second image fill");
}
