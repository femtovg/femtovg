//! The OpenGL renderer bounds what a frame's offscreen passes queue in the
//! driver: once the targets of the passes issued since the driver last
//! finished pass the transient image budget, it calls `glFinish` before the
//! next pass, since a deferred driver keeps a pooled store's old contents
//! for every pass that reads them until then. A frame within the budget, and
//! a frame without offscreen passes, never waits, and waiting changes no
//! pixel. Runs on a headless EGL device (Mesa's llvmpipe works); without one
//! it skips, unless `FEMTOVG_REQUIRE_GPU` is `gl`.
#![cfg(target_os = "linux")]

use std::{cell::Cell, ffi::c_void};

use femtovg::{renderer::OpenGl, Canvas, Color, ImageFlags, LayerEffects, Paint, Path, PixelFormat, RenderTarget};
use glow::HasContext;
use glutin::{
    api::egl::{context::PossiblyCurrentContext, device::Device, display::Display},
    config::{ConfigSurfaceTypes, ConfigTemplateBuilder},
    context::{ContextApi, ContextAttributesBuilder},
    display::GlDisplay,
};

thread_local! {
    /// The driver's `glFinish`, which the counting hook calls through to.
    static FINISH: Cell<usize> = const { Cell::new(0) };
    /// The `glFinish` calls made on this thread.
    static FINISHES: Cell<usize> = const { Cell::new(0) };
}

extern "system" fn counting_finish() {
    FINISHES.set(FINISHES.get() + 1);
    let real: extern "system" fn() = unsafe { std::mem::transmute(FINISH.get()) };
    real()
}

struct Gl {
    canvas: Canvas<OpenGl>,
    gl: glow::Context,
    _context: PossiblyCurrentContext,
}

const SIZE: u32 = 128;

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
    let renderer = unsafe {
        OpenGl::new_from_function_cstr(|name| {
            let real = display.get_proc_address(name);
            if name.to_bytes() == b"glFinish" {
                FINISH.set(real as usize);
                return counting_finish as *const c_void;
            }
            real
        })
    }
    .expect("renderer");
    let mut canvas = Canvas::new(renderer).expect("canvas");
    canvas.set_size(SIZE, SIZE, 1.0);
    Some(Gl {
        canvas,
        gl,
        _context: context,
    })
}

impl Gl {
    /// Draws `layers` overlapping half-opacity discs, each in its own
    /// canvas-sized layer, into a cleared image; returns the `glFinish` calls
    /// the flush made and the image's pixels.
    fn frame(&mut self, layers: usize) -> (usize, Vec<u8>) {
        let target = self
            .canvas
            .create_image_empty(SIZE as usize, SIZE as usize, PixelFormat::Rgba8, ImageFlags::empty())
            .expect("target");
        self.canvas.set_render_target(RenderTarget::Image(target));
        self.canvas.clear_rect(0, 0, SIZE, SIZE, Color::white());
        for i in 0..layers {
            assert!(self.canvas.begin_layer(&LayerEffects::new().with_opacity(0.5)));
            let mut path = Path::new();
            path.circle(20.0 + (i * 7 % 90) as f32, 64.0, 12.0);
            self.canvas
                .fill_path(&path, &Paint::color(Color::rgb((i * 40 % 256) as u8, 60, 200)));
            self.canvas.end_layer();
        }
        let before = FINISHES.get();
        self.canvas.flush();
        let finishes = FINISHES.get() - before;
        assert_eq!(unsafe { self.gl.get_error() }, glow::NO_ERROR);
        let texture = self.canvas.get_native_texture(target).expect("texture");
        let mut out = vec![0u8; (SIZE * SIZE * 4) as usize];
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
                0,
                0,
                SIZE as i32,
                SIZE as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut out)),
            );
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.delete_framebuffer(fbo);
        }
        self.canvas.set_render_target(RenderTarget::Screen);
        self.canvas.delete_image(target);
        (finishes, out)
    }
}

#[test]
fn a_frame_finishes_once_its_queued_targets_pass_the_budget() {
    let Some(mut gl) = headless_gl() else { return };
    // Forty passes into 128 px stores: within the default budget.
    let (finishes, unbounded) = gl.frame(40);
    assert_eq!(finishes, 0, "within the budget nothing waits");

    // A budget of four stores' worth: the queue drains about every four.
    let store = 128 * 128 * 4;
    gl.canvas.set_transient_image_budget(5 * store);
    let (finishes, bounded) = gl.frame(40);
    assert!(
        (5..=80).contains(&finishes),
        "{finishes} finishes for 40 layers, a budget of 5 stores"
    );
    assert!(unbounded == bounded, "finishing changes no pixel");

    // A frame without layers queues no offscreen pass.
    let (finishes, _) = gl.frame(0);
    assert_eq!(finishes, 0);
}
