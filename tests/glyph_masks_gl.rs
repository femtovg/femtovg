//! Glyph masks and thin fills' masks on the OpenGL backend: the two draws that write a frame's masks
//! agree with the CPU's rasterizer. Runs on a headless EGL device (Mesa's llvmpipe works); without one it skips, unless
//! `FEMTOVG_REQUIRE_GPU` is `gl`.
#![cfg(all(target_os = "linux", feature = "textlayout"))]

use femtovg::{renderer::OpenGl, Canvas, Color, ImageFlags, Paint, PixelFormat, RenderTarget};
use glow::HasContext;
use glutin::{
    api::egl::{context::PossiblyCurrentContext, device::Device, display::Display},
    config::{ConfigSurfaceTypes, ConfigTemplateBuilder},
    context::{ContextApi, ContextAttributesBuilder},
    display::GlDisplay,
};

const W: u32 = 480;
const H: u32 = 200;
const FONT: &[u8] = include_bytes!("../examples/assets/RobotoFlex-VariableFont.ttf");

struct Gl {
    canvas: Canvas<OpenGl>,
    gl: glow::Context,
    _context: PossiblyCurrentContext,
}

fn required() -> bool {
    std::env::var("FEMTOVG_REQUIRE_GPU")
        .unwrap_or_default()
        .trim()
        .eq_ignore_ascii_case("gl")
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
        assert!(!required(), "FEMTOVG_REQUIRE_GPU=gl but no EGL device was found");
        eprintln!("skipping: no EGL device");
        return None;
    };
    let gl = unsafe { glow::Context::from_loader_function_cstr(|name| display.get_proc_address(name)) };
    let renderer = unsafe { OpenGl::new_from_function_cstr(|name| display.get_proc_address(name)) }.expect("renderer");
    let mut canvas = Canvas::new(renderer).expect("canvas");
    canvas.set_size(W, H, 1.0);
    Some(Gl {
        canvas,
        gl,
        _context: context,
    })
}

impl Gl {
    /// Draws filled and stroked text into an image and returns its red channel.
    fn page(&mut self, cpu_masks: bool) -> Vec<u8> {
        self.canvas.renderer_mut().set_cpu_coverage_masks(cpu_masks);
        let font = self.canvas.add_font_mem(FONT).expect("font");
        let target = self
            .canvas
            .create_image_empty(W as usize, H as usize, PixelFormat::Rgba8, ImageFlags::empty())
            .expect("image");
        self.canvas.set_render_target(RenderTarget::Image(target));
        self.canvas.clear_rect(0, 0, W, H, Color::white());
        let mut y = 0.0;
        for (line, size) in [
            "Sphinx of black quartz, judge my vow",
            "Settings · Brightness 72%",
            "WAVE fjord",
        ]
        .iter()
        .zip([11.0, 16.0, 28.0])
        {
            y += size * 1.6;
            let paint = Paint::color(Color::black()).with_font(&[font]).with_font_size(size);
            self.canvas.fill_text(6.3, y, line, &paint).expect("text");
        }
        let stroke = Paint::color(Color::black())
            .with_font(&[font])
            .with_font_size(30.0)
            .with_line_width(1.5);
        self.canvas
            .stroke_text(6.3, y + 44.0, "Stroked 48", &stroke)
            .expect("text");
        self.canvas.flush();
        self.read(target)
    }

    /// Draws thin fills - slivers, stars with thin arms, rings under even-odd, and from the
    /// second frame a bar longer than the first atlas is wide - and returns each frame's red
    /// channel.
    fn fills(&mut self, cpu_masks: bool, frames: usize) -> Vec<Vec<u8>> {
        use femtovg::{FillRule, Path};
        self.canvas.renderer_mut().set_cpu_coverage_masks(cpu_masks);
        let target = self
            .canvas
            .create_image_empty(W as usize, H as usize, PixelFormat::Rgba8, ImageFlags::empty())
            .expect("image");
        (0..frames)
            .map(|frame| {
                self.canvas.set_render_target(RenderTarget::Image(target));
                self.canvas.clear_rect(0, 0, W, H, Color::white());
                let mut seed = 7u32;
                let mut next = || {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 8) as f32 / (1u32 << 24) as f32
                };
                let paint = Paint::color(Color::black());
                for i in 0..60 {
                    let (x, y) = (30.0 + next() * (W as f32 - 110.0), 25.0 + next() * (H as f32 - 70.0));
                    let size = 10.0 + next() * 20.0;
                    let turn = next() * std::f32::consts::TAU;
                    let mut path = Path::new();
                    match i % 3 {
                        0 => {
                            let (dx, dy) = (turn.cos(), turn.sin());
                            let (length, half) = (size * 2.0, 0.3);
                            path.move_to(x - dy * half, y + dx * half);
                            path.line_to(x + dx * length - dy * half, y + dy * length + dx * half);
                            path.line_to(x + dx * length + dy * half, y + dy * length - dx * half);
                            path.line_to(x + dy * half, y - dx * half);
                            path.close();
                            self.canvas.fill_path(&path, &paint);
                        }
                        1 => {
                            for k in 0..10 {
                                let angle = turn + k as f32 * std::f32::consts::TAU / 10.0;
                                let radius = if k % 2 == 0 { size * 0.5 } else { size * 0.06 };
                                let (px, py) = (x + angle.cos() * radius, y + angle.sin() * radius);
                                if k == 0 {
                                    path.move_to(px, py);
                                } else {
                                    path.line_to(px, py);
                                }
                            }
                            path.close();
                            self.canvas.fill_path(&path, &paint);
                        }
                        _ => {
                            path.circle(x, y, size * 0.5);
                            path.circle(x, y, size * 0.5 - 0.8);
                            self.canvas
                                .fill_path(&path, &paint.clone().with_fill_rule(FillRule::EvenOdd));
                        }
                    }
                }
                if frame >= 1 {
                    let mut bar = Path::new();
                    bar.rect(10.0, 190.3, 460.0, 0.4);
                    bar.rect(10.0, 195.3, 1.0, 0.4);
                    self.canvas.fill_path(&bar, &paint);
                    let mut long = Path::new();
                    long.move_to(4.0, 3.2);
                    long.line_to(476.0, 8.2);
                    long.line_to(476.0, 8.6);
                    long.line_to(4.0, 3.6);
                    long.close();
                    self.canvas.fill_path(&long, &paint);
                }
                self.canvas.flush();
                self.read(target)
            })
            .collect()
    }

    /// The red channel of `target`, and the screen bound again.
    fn read(&mut self, target: femtovg::ImageId) -> Vec<u8> {
        let texture = self.canvas.get_native_texture(target).expect("texture");
        let mut rgba = vec![0u8; (W * H * 4) as usize];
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
                0,
                0,
                W as i32,
                H as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut rgba)),
            );
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.delete_framebuffer(fbo);
        }
        self.canvas.set_render_target(RenderTarget::Screen);
        rgba.chunks_exact(4).map(|px| px[0]).collect()
    }
}

#[test]
fn gpu_masks_agree_with_the_cpu_rasterizer() {
    let (Some(mut gpu), Some(mut cpu)) = (headless_gl(), headless_gl()) else {
        return;
    };
    let on_gpu = gpu.page(false);
    if gpu.canvas.renderer().cpu_coverage_masks() {
        assert!(!required(), "the context cannot draw coverage masks");
        eprintln!("skipping: the context has no half-float render target or instanced draws");
        return;
    }
    let on_cpu = cpu.page(true);
    let ink = on_cpu.iter().map(|&v| u64::from(255 - v)).sum::<u64>() / 255;
    assert!(ink > 1000, "the page has text: {ink} px of ink");
    let worst = on_gpu.iter().zip(&on_cpu).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    assert!(worst <= 2, "GPU and CPU masks differ by {worst}/255");
}

/// Thin fills' masks, which this renderer draws with the glyphs' where it draws those, agree
/// with the masks the canvas rasterizes and uploads where it does not - in the frame that
/// makes them, when the atlas grows under them, and in a frame that finds them again.
#[test]
fn thin_fills_drawn_by_the_renderer_agree_with_the_rasterized_ones() {
    let (Some(mut gpu), Some(mut cpu)) = (headless_gl(), headless_gl()) else {
        return;
    };
    let drawn = gpu.fills(false, 3);
    if gpu.canvas.renderer().cpu_coverage_masks() {
        assert!(!required(), "the context cannot draw coverage masks");
        eprintln!("skipping: the context has no half-float render target or instanced draws");
        return;
    }
    let rasterized = cpu.fills(true, 3);
    for (frame, (drawn, rasterized)) in drawn.iter().zip(&rasterized).enumerate() {
        let ink = rasterized.iter().map(|&v| u64::from(255 - v)).sum::<u64>() / 255;
        assert!(ink > 300, "frame {frame}: the fills are drawn: {ink} px of ink");
        let worst = drawn.iter().zip(rasterized).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(
            worst <= 2,
            "frame {frame}: drawn and rasterized masks differ by {worst}/255"
        );
    }
}
