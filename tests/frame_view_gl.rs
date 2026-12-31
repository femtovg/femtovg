//! Each OpenGL program keeps its own uniforms, the view size among them. A
//! frame starts with program 0 bound; it must be given the screen's view
//! there, or the frame's first draws with it read the view of the target it
//! last drew to - a layer's - and land in the wrong place. Skips without an
//! EGL device unless FEMTOVG_REQUIRE_GPU=gl.
#![cfg(target_os = "linux")]

use std::num::NonZeroU32;

use femtovg::{renderer::OpenGl, Canvas, Color, ImageFilter, LayerEffects, Paint, Path};
use glutin::{
    api::egl::{device::Device, display::Display},
    config::{Api, ConfigSurfaceTypes, ConfigTemplateBuilder},
    context::{ContextApi, ContextAttributesBuilder, Version},
    display::GlDisplay,
    prelude::*,
    surface::{PbufferSurface, SurfaceAttributesBuilder},
};

const W: u32 = 96;
const H: u32 = 48;

/// A gradient under a transform, then a blurred layer: the second and third
/// frames draw the gradient where the first did.
#[test]
fn the_screen_view_holds_in_every_frame_after_a_layer() {
    let found = Device::query_devices().ok().and_then(|mut devices| {
        devices.find_map(|device| unsafe {
            let display = Display::with_device(&device, None).ok()?;
            let template = ConfigTemplateBuilder::new()
                .with_surface_type(ConfigSurfaceTypes::PBUFFER)
                .with_alpha_size(8)
                .with_stencil_size(8)
                .with_api(Api::GLES3)
                .build();
            let config = display.find_configs(template).ok()?.next()?;
            let surface = display
                .create_pbuffer_surface(
                    &config,
                    &SurfaceAttributesBuilder::<PbufferSurface>::new()
                        .build(NonZeroU32::new(W).unwrap(), NonZeroU32::new(H).unwrap()),
                )
                .ok()?;
            let context = display
                .create_context(
                    &config,
                    &ContextAttributesBuilder::new()
                        .with_context_api(ContextApi::Gles(Some(Version::new(3, 0))))
                        .build(None),
                )
                .ok()?
                .make_current(&surface)
                .ok()?;
            Some((display, surface, context))
        })
    });
    let Some((display, _surface, _context)) = found else {
        let require = std::env::var("FEMTOVG_REQUIRE_GPU").unwrap_or_default();
        assert!(
            !require.trim().eq_ignore_ascii_case("gl"),
            "FEMTOVG_REQUIRE_GPU=gl but no EGL device with a pbuffer was found"
        );
        eprintln!("skipping: no EGL device with a pbuffer");
        return;
    };
    let renderer = unsafe { OpenGl::new_from_function_cstr(|name| display.get_proc_address(name)) }.expect("renderer");
    let mut canvas = Canvas::new(renderer).expect("canvas");
    canvas.set_size(W, H, 1.0);
    let mut first = None;
    for frame in 0..3 {
        canvas.clear_rect(0, 0, W, H, Color::white());
        canvas.save();
        canvas.translate(24.0, 0.0);
        canvas.scale(1.2, 1.2);
        let mut background = Path::new();
        background.rect(0.0, 0.0, 40.0, 40.0);
        let gradient = Paint::linear_gradient(0.0, 0.0, 40.0, 40.0, Color::rgb(0, 0, 255), Color::rgb(255, 0, 0));
        canvas.fill_path(&background, &gradient);
        assert!(
            canvas.begin_layer(&LayerEffects::new().with_filters(&[ImageFilter::GaussianBlur {
                sigma_x: 2.0,
                sigma_y: 2.0,
            }]))
        );
        let mut square = Path::new();
        square.rect(15.0, 15.0, 10.0, 10.0);
        canvas.fill_path(&square, &Paint::color(Color::rgb(0, 255, 0)));
        canvas.end_layer();
        canvas.restore();
        canvas.flush();
        let shot = canvas.screenshot().expect("screenshot");
        let row: Vec<[u8; 4]> = shot.buf()[4 * W as usize..5 * W as usize]
            .iter()
            .map(|p| [p.r, p.g, p.b, p.a])
            .collect();
        match &first {
            None => first = Some(row),
            Some(first) => assert_eq!(&row, first, "frame {frame} draws the gradient elsewhere than frame 0"),
        }
    }
}
