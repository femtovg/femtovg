//! The OpenGL renderer builds a draw's program the first time that shader type is drawn with, not
//! all of them at start-up: `glLinkProgram` runs three times in `OpenGl::new`, once more for the
//! first draw of a new type and not again for the next. A draw whose program fails to build is
//! skipped. Runs on a headless EGL device (Mesa's llvmpipe works); without one it skips, unless
//! `FEMTOVG_REQUIRE_GPU` is `gl`.
#![cfg(target_os = "linux")]

use std::{cell::Cell, ffi::c_void};

use femtovg::{
    renderer::OpenGl, Canvas, Color, ImageFilter, ImageFlags, ImageId, Paint, Path, PixelFormat, RenderTarget,
};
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
    /// Whether `glLinkProgram` leaves the program unlinked, as a driver that rejects it would.
    static FAIL_LINKS: Cell<bool> = const { Cell::new(false) };
}

extern "system" fn counting_link_program(program: u32) {
    LINKS.set(LINKS.get() + 1);
    if FAIL_LINKS.get() {
        return;
    }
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
    FAIL_LINKS.set(false);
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

    /// Runs `draw` into a cleared 4×4 `target`, and returns the programs linked.
    fn draw(&mut self, target: ImageId, draw: impl FnOnce(&mut Canvas<OpenGl>)) -> usize {
        let links = LINKS.get();
        self.canvas.set_render_target(RenderTarget::Image(target));
        self.canvas.clear_rect(0, 0, 4, 4, Color::rgba(0, 0, 0, 0));
        draw(&mut self.canvas);
        self.canvas.flush();
        assert_eq!(unsafe { self.gl.get_error() }, glow::NO_ERROR);
        LINKS.get() - links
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

#[test]
fn text_and_filters_build_their_programs_on_first_use() {
    let Some(mut gl) = headless_gl() else { return };
    gl.canvas.set_size(4, 4, 1.0);
    let target = gl
        .canvas
        .create_image_empty(4, 4, PixelFormat::Rgba8, ImageFlags::empty())
        .expect("target");
    let font = gl
        .canvas
        .add_font_mem(include_bytes!("../examples/assets/RobotoFlex-VariableFont.ttf"))
        .expect("font");
    let text = |canvas: &mut Canvas<OpenGl>| {
        let paint = Paint::color(Color::rgb(255, 255, 255))
            .with_font(&[font])
            .with_font_size(4.0);
        canvas.fill_text(0.0, 4.0, "H", &paint).expect("text");
    };
    gl.fill(target, &Paint::color(Color::rgb(0, 0, 255)));
    // The glyph-texture variant of the solid fill, and the two programs that draw the glyph's
    // mask where the context can draw one.
    let built = gl.draw(target, text);
    let masks = if gl.canvas.renderer().cpu_coverage_masks() {
        0
    } else {
        2
    };
    assert_eq!(built, 1 + masks, "first text");
    assert_eq!(gl.draw(target, text), 0, "second text");

    let source = gl
        .canvas
        .create_image_empty(4, 4, PixelFormat::Rgba8, ImageFlags::empty())
        .expect("source");
    gl.fill(source, &Paint::color(Color::rgb(0, 255, 0)));
    // Swaps red and green.
    #[rustfmt::skip]
    let swap = ImageFilter::ColorMatrix {
        matrix: [
            0.0, 1.0, 0.0, 0.0, 0.0,
            1.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 1.0, 0.0,
        ],
    };
    let filter = |canvas: &mut Canvas<OpenGl>| canvas.filter_image(target, swap, source);
    assert_eq!(gl.draw(target, filter), 1, "first color matrix");
    assert_eq!(gl.pixel(target), [255, 0, 0, 255], "color matrix output");
    assert_eq!(gl.draw(target, filter), 0, "second color matrix");
}

#[test]
fn a_draw_whose_program_fails_to_build_is_skipped() {
    let Some(mut gl) = headless_gl() else { return };
    gl.canvas.set_size(4, 4, 1.0);
    let target = gl
        .canvas
        .create_image_empty(4, 4, PixelFormat::Rgba8, ImageFlags::empty())
        .expect("target");
    let image = gl
        .canvas
        .create_image_empty(4, 4, PixelFormat::Rgba8, ImageFlags::empty())
        .expect("image");
    let red = Paint::color(Color::rgb(255, 0, 0));
    assert_eq!(gl.fill(image, &red), (1, [255, 0, 0, 255]), "solid fill");

    // The driver rejects the image program: the draw leaves the target as cleared, rather than
    // running the bound program with the image paint's uniforms.
    FAIL_LINKS.set(true);
    let pattern = Paint::image(image, 0.0, 0.0, 4.0, 4.0, 0.0, 1.0);
    assert_eq!(gl.fill(target, &pattern), (1, [0, 0, 0, 0]), "failed image fill");
    // The failure is kept: no second attempt, and the draw is skipped again.
    assert_eq!(gl.fill(target, &pattern), (0, [0, 0, 0, 0]), "failed image fill, again");

    // The other programs still draw.
    FAIL_LINKS.set(false);
    assert_eq!(
        gl.fill(target, &red),
        (0, [255, 0, 0, 255]),
        "solid fill after the failure"
    );
}

#[test]
fn build_all_programs_builds_the_rest_and_reports_a_failure() {
    let Some(gl) = headless_gl() else { return };
    let mut renderer = gl.canvas;

    FAIL_LINKS.set(true);
    assert!(
        renderer.renderer_mut().build_all_programs().is_err(),
        "a program fails to link"
    );

    FAIL_LINKS.set(false);
    let links = LINKS.get();
    renderer
        .renderer_mut()
        .build_all_programs()
        .expect("every program builds");
    // The 26 programs of draws with no clip, but the 2 built by `OpenGl::new`.
    assert_eq!(LINKS.get() - links, 24, "programs linked");
    renderer.renderer_mut().build_all_programs().expect("again");
    assert_eq!(LINKS.get() - links, 24, "programs linked again");
}
