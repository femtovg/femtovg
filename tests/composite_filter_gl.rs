//! `ImageFilter::Composite` on the OpenGL backend: the operators against the formulas with a placed image as the
//! second input, `arithmetic`'s clamps with a flood (the program built without a second texture), the chain's
//! source behind any number of passes from an upload and from a layer's capture, and a flood's region. The same
//! cases as tests/composite_filter_wgpu.rs. Runs on a headless EGL device (Mesa's llvmpipe works); without one it
//! skips, unless `FEMTOVG_REQUIRE_GPU` is `gl`.
#![cfg(target_os = "linux")]

use femtovg::{
    imgref::Img, renderer::OpenGl, rgb::RGBA8, Canvas, Color, CompositeInput, CompositeOperator, ImageFilter,
    ImageFlags, ImageId, LayerEffects, Paint, Path, PixelFormat, RenderTarget,
};
use glow::HasContext;
use glutin::{
    api::egl::{context::PossiblyCurrentContext, device::Device, display::Display},
    config::{ConfigSurfaceTypes, ConfigTemplateBuilder},
    context::{ContextApi, ContextAttributesBuilder},
    display::GlDisplay,
};

const SIZE: u32 = 16;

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
    /// Uploads a premultiplied image whose pixel (x, y) is `f(x, y)`.
    fn upload(&mut self, f: impl Fn(u32, u32) -> [u8; 4]) -> ImageId {
        let f = &f;
        let pixels: Vec<RGBA8> = (0..SIZE)
            .flat_map(|y| (0..SIZE).map(move |x| f(x, y)))
            .map(|[r, g, b, a]| RGBA8::new(r, g, b, a))
            .collect();
        self.canvas
            .create_image(
                Img::new(pixels.as_slice(), SIZE as usize, SIZE as usize),
                ImageFlags::PREMULTIPLIED,
            )
            .expect("upload")
    }

    /// Runs `draw` on a cleared image target, draws that image upright into a second one and returns the second's
    /// pixels, rows top down.
    fn render(&mut self, draw: impl FnOnce(&mut Canvas<OpenGl>)) -> Vec<u8> {
        let flags = ImageFlags::PREMULTIPLIED | ImageFlags::FLIP_Y | ImageFlags::NEAREST;
        let (size, extent) = (SIZE as usize, SIZE as f32);
        let scene = self
            .canvas
            .create_image_empty(size, size, PixelFormat::Rgba8, flags)
            .expect("scene");
        let out = self
            .canvas
            .create_image_empty(size, size, PixelFormat::Rgba8, flags)
            .expect("out");
        self.canvas.set_render_target(RenderTarget::Image(scene));
        self.canvas
            .clear_rect(0, 0, SIZE, SIZE, Color::rgbaf(0.0, 0.0, 0.0, 0.0));
        draw(&mut self.canvas);
        self.canvas.set_render_target(RenderTarget::Image(out));
        self.canvas
            .clear_rect(0, 0, SIZE, SIZE, Color::rgbaf(0.0, 0.0, 0.0, 0.0));
        let mut whole = Path::new();
        whole.rect(0.0, 0.0, extent, extent);
        let mut paint = Paint::image(scene, 0.0, 0.0, extent, extent, 0.0, 1.0);
        paint.set_anti_alias(false);
        self.canvas.fill_path(&whole, &paint);
        self.canvas.flush();
        let texture = self.canvas.get_native_texture(out).expect("texture");
        let mut pixels = vec![0u8; size * size * 4];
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
                SIZE as i32,
                SIZE as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.delete_framebuffer(fbo);
        }
        // A render target's rows are stored bottom up.
        let mut upright = Vec::with_capacity(pixels.len());
        for row in pixels.chunks(size * 4).rev() {
            upright.extend_from_slice(row);
        }
        self.canvas.delete_image(scene);
        self.canvas.delete_image(out);
        upright
    }

    /// Runs `filters` over `source` and returns the result's pixels.
    fn chain(&mut self, filters: &[ImageFilter], source: ImageId) -> Vec<u8> {
        self.render(|canvas| {
            let target = canvas
                .create_image_empty(
                    SIZE as usize,
                    SIZE as usize,
                    PixelFormat::Rgba8,
                    ImageFlags::PREMULTIPLIED | ImageFlags::FLIP_Y | ImageFlags::NEAREST,
                )
                .expect("target");
            canvas.filter_image_chain(target, filters, source).expect("chain");
            let mut whole = Path::new();
            whole.rect(0.0, 0.0, SIZE as f32, SIZE as f32);
            let mut paint = Paint::image(target, 0.0, 0.0, SIZE as f32, SIZE as f32, 0.0, 1.0);
            paint.set_anti_alias(false);
            canvas.fill_path(&whole, &paint);
        })
    }
}

fn px(buf: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * SIZE + x) * 4) as usize;
    [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
}

fn near(got: [u8; 4], want: [u8; 4], tolerance: i32) -> bool {
    got.iter()
        .zip(want)
        .all(|(g, w)| (*g as i32 - w as i32).abs() <= tolerance)
}

fn image_pixel(x: u32, y: u32) -> [u8; 4] {
    let a = 0.35 + 0.65 * (x as f64 / 15.0);
    [x as f64 / 15.0, y as f64 / 15.0, 0.6, 1.0].map(|c| (c * a * 255.0).round() as u8)
}

fn other_pixel(x: u32, y: u32) -> [u8; 4] {
    let a = 0.5 + 0.5 * (y as f64 / 15.0);
    [0.8, 1.0 - y as f64 / 15.0, x as f64 / 15.0, 1.0].map(|c| (c * a * 255.0).round() as u8)
}

/// Filter Effects' `feComposite` on premultiplied 8-bit pixels: `a` is `in` and `b` is `in2`.
fn expected(operator: CompositeOperator, a: [u8; 4], b: [u8; 4]) -> [u8; 4] {
    let a = a.map(|c| c as f64 / 255.0);
    let b = b.map(|c| c as f64 / 255.0);
    let (aa, ba) = (a[3], b[3]);
    let mut out = [0.0f64; 4];
    for i in 0..4 {
        out[i] = match operator {
            CompositeOperator::Over => a[i] + b[i] * (1.0 - aa),
            CompositeOperator::In => a[i] * ba,
            CompositeOperator::Out => a[i] * (1.0 - ba),
            CompositeOperator::Atop => a[i] * ba + b[i] * (1.0 - aa),
            CompositeOperator::Xor => a[i] * (1.0 - ba) + b[i] * (1.0 - aa),
            CompositeOperator::Lighter => a[i] + b[i],
            CompositeOperator::Arithmetic { k1, k2, k3, k4 } => {
                k1 as f64 * a[i] * b[i] + k2 as f64 * a[i] + k3 as f64 * b[i] + k4 as f64
            }
        }
        .clamp(0.0, 1.0);
    }
    let alpha = out[3];
    [out[0].min(alpha), out[1].min(alpha), out[2].min(alpha), alpha].map(|c| (c * 255.0).round() as u8)
}

#[test]
fn every_operator_matches_its_formula_in_both_orders() {
    let Some(mut gl) = headless_gl() else {
        return;
    };
    let operators = [
        CompositeOperator::Over,
        CompositeOperator::In,
        CompositeOperator::Out,
        CompositeOperator::Atop,
        CompositeOperator::Xor,
        CompositeOperator::Lighter,
        CompositeOperator::Arithmetic {
            k1: 0.5,
            k2: 0.75,
            k3: -0.25,
            k4: 0.125,
        },
    ];
    let source = gl.upload(image_pixel);
    let image = gl.upload(other_pixel);
    for operator in operators {
        for other_first in [false, true] {
            let composite = ImageFilter::Composite {
                operator,
                other: CompositeInput::Image {
                    image,
                    x: 0.0,
                    y: 0.0,
                    width: SIZE as f32,
                    height: SIZE as f32,
                },
                other_first,
            };
            let out = gl.chain(&[composite], source);
            for y in 0..SIZE {
                for x in 0..SIZE {
                    let (a, b) = (image_pixel(x, y), other_pixel(x, y));
                    let want = if other_first {
                        expected(operator, b, a)
                    } else {
                        expected(operator, a, b)
                    };
                    let got = px(&out, x, y);
                    assert!(
                        near(got, want, 2),
                        "{operator:?} other_first={other_first} at ({x}, {y}): {got:?} vs {want:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn arithmetic_clamps_its_result_and_covers_transparent_pixels() {
    let Some(mut gl) = headless_gl() else {
        return;
    };
    let mut run = |source: [u8; 4], [k2, k3, k4]: [f32; 3], flood: [f32; 4]| {
        let source = gl.upload(|_, _| source);
        let filter = ImageFilter::Composite {
            operator: CompositeOperator::Arithmetic { k1: 0.0, k2, k3, k4 },
            other: CompositeInput::Flood {
                color: Color::rgbaf(flood[0], flood[1], flood[2], flood[3]),
                region: None,
            },
            other_first: false,
        };
        let out = gl.chain(&[filter], source);
        px(&out, 8, 8)
    };
    let k4 = run([0, 0, 0, 0], [0.0, 0.0, 0.5], [0.0; 4]);
    assert!(near(k4, [128, 128, 128, 128], 1), "k4 alone: {k4:?}");
    assert_eq!(run([200, 100, 0, 255], [2.0, 0.0, 0.0], [0.0; 4]), [255, 200, 0, 255]);
    assert_eq!(run([200, 100, 0, 255], [1.0, -1.0, 0.0], [1.0; 4]), [0, 0, 0, 0]);
    let above_alpha = run([255, 0, 0, 255], [1.0, -1.0, 0.0], [0.0, 0.0, 0.0, 0.5]);
    assert!(
        near(above_alpha, [127, 0, 0, 127], 1),
        "color above alpha: {above_alpha:?}"
    );
}

/// `passes` single-draw passes that each turn the stored image over, then green kept where the chain's source has
/// alpha.
fn green_in_source_alpha(passes: usize) -> Vec<ImageFilter> {
    let mut filters = vec![ImageFilter::Offset { dx: 1.0, dy: 0.0 }; passes];
    let mut matrix = [0.0f32; 20];
    matrix[9] = 1.0;
    matrix[19] = 1.0;
    filters.push(ImageFilter::ColorMatrix { matrix });
    filters.push(ImageFilter::Composite {
        operator: CompositeOperator::In,
        other: CompositeInput::SourceAlpha { gain: 1.0 },
        other_first: false,
    });
    filters
}

#[test]
fn the_source_keeps_its_orientation_behind_any_number_of_passes() {
    let Some(mut gl) = headless_gl() else {
        return;
    };
    let source = gl.upload(|_, y| if y < 5 { [255, 0, 0, 255] } else { [0, 0, 0, 0] });
    for passes in 0..4 {
        let out = gl.chain(&green_in_source_alpha(passes), source);
        assert_eq!(px(&out, 8, 2), [0, 255, 0, 255], "{passes} passes: inside the source");
        assert_eq!(px(&out, 8, 4), [0, 255, 0, 255], "{passes} passes: its last row");
        assert_eq!(px(&out, 8, 5), [0, 0, 0, 0], "{passes} passes: below the source");
        assert_eq!(px(&out, 8, 13), [0, 0, 0, 0], "{passes} passes: far below it");
    }
}

/// The layer is 8 pixels a side: its own composite back onto the canvas is a filtered 1:1 draw, exact on every GPU
/// at a power of two and 1/255 off at hard edges on Mali and Adreno at other sizes.
#[test]
fn a_layers_capture_is_the_source_of_its_chain() {
    let Some(mut gl) = headless_gl() else {
        return;
    };
    for passes in 0..4 {
        let out = gl.render(|canvas| {
            canvas.scissor(4.0, 2.0, 8.0, 8.0);
            assert!(canvas.begin_layer(&LayerEffects::new().with_filters(&green_in_source_alpha(passes))));
            let mut top = Path::new();
            top.rect(4.0, 2.0, 8.0, 4.0);
            let mut paint = Paint::color(Color::rgb(255, 0, 0));
            paint.set_anti_alias(false);
            canvas.fill_path(&top, &paint);
            canvas.end_layer();
            canvas.reset_scissor();
        });
        assert_eq!(px(&out, 10, 3), [0, 255, 0, 255], "{passes} passes: inside the source");
        assert_eq!(px(&out, 10, 5), [0, 255, 0, 255], "{passes} passes: its last row");
        assert_eq!(px(&out, 10, 6), [0, 0, 0, 0], "{passes} passes: below it");
        assert_eq!(px(&out, 10, 9), [0, 0, 0, 0], "{passes} passes: far below it");
    }
}

#[test]
fn a_flood_fills_its_region_and_a_gain_hardens_the_source_alpha() {
    let Some(mut gl) = headless_gl() else {
        return;
    };
    let source = gl.upload(|_, _| [255, 0, 0, 255]);
    for passes in 0..3 {
        let mut filters = vec![ImageFilter::Offset { dx: 1.0, dy: 0.0 }; passes];
        filters.push(ImageFilter::Composite {
            operator: CompositeOperator::Over,
            other: CompositeInput::Flood {
                color: Color::rgb(0, 0, 255),
                region: Some([4.5, 2.0, 7.0, 3.5]),
            },
            other_first: true,
        });
        let out = gl.chain(&filters, source);
        let (red, blue) = ([255, 0, 0, 255], [0, 0, 255, 255]);
        assert_eq!(px(&out, 4, 2), blue, "{passes} passes: the region's first pixel");
        assert_eq!(px(&out, 11, 5), blue, "{passes} passes: its last pixel");
        assert_eq!(px(&out, 4, 1), red, "{passes} passes: above it");
        assert_eq!(px(&out, 12, 5), red, "{passes} passes: right of it");
        assert_eq!(px(&out, 11, 6), red, "{passes} passes: below it");
        assert_eq!(px(&out, 8, 12), red, "{passes} passes: where it would be upside down");
    }
    let faint = gl.upload(|x, _| if x < 8 { [1, 0, 0, 1] } else { [3, 0, 0, 3] });
    let filters = [
        ImageFilter::ColorMatrix { matrix: [0.0; 20] },
        ImageFilter::Composite {
            operator: CompositeOperator::Lighter,
            other: CompositeInput::SourceAlpha { gain: 127.0 },
            other_first: false,
        },
    ];
    let out = gl.chain(&filters, faint);
    assert!(near(px(&out, 4, 8), [0, 0, 0, 127], 1), "{:?}", px(&out, 4, 8));
    assert_eq!(px(&out, 12, 8), [0, 0, 0, 255]);
}

/// As the wgpu test of the name: a composite reads each input as the texel under the fragment. The source is read
/// into a target half as wide again, where a filtered read blends its columns on any GPU; the target comes back
/// through a nearest lookup, which lands on blended columns too.
#[test]
fn a_composite_reads_texels_not_blends_of_them() {
    let Some(mut gl) = headless_gl() else {
        return;
    };
    let source = gl.upload(|x, _| if x % 2 == 0 { [255, 0, 0, 255] } else { [0, 0, 0, 0] });
    let source_alpha = ImageFilter::Composite {
        operator: CompositeOperator::In,
        other: CompositeInput::SourceAlpha { gain: 1.0 },
        other_first: false,
    };
    let nothing_over = ImageFilter::Composite {
        operator: CompositeOperator::Over,
        other: CompositeInput::Flood {
            color: Color::rgba(0, 0, 0, 0),
            region: None,
        },
        other_first: true,
    };
    for filter in [source_alpha, nothing_over] {
        let out = gl.render(|canvas| {
            let wide = SIZE as usize * 3 / 2;
            let target = canvas
                .create_image_empty(
                    wide,
                    SIZE as usize,
                    PixelFormat::Rgba8,
                    ImageFlags::PREMULTIPLIED | ImageFlags::FLIP_Y | ImageFlags::NEAREST,
                )
                .expect("target");
            canvas.filter_image_chain(target, &[filter], source).expect("chain");
            let mut whole = Path::new();
            whole.rect(0.0, 0.0, SIZE as f32, SIZE as f32);
            let mut paint = Paint::image(target, 0.0, 0.0, SIZE as f32, SIZE as f32, 0.0, 1.0);
            paint.set_anti_alias(false);
            canvas.fill_path(&whole, &paint);
        });
        let (mut whole, mut clear) = (0, 0);
        for pixel in out.chunks_exact(4) {
            if pixel == [255, 0, 0, 255] {
                whole += 1;
            } else {
                assert_eq!(pixel, [0, 0, 0, 0], "a blend of two texels under {filter:?}");
                clear += 1;
            }
        }
        assert!(whole > 0 && clear > 0);
    }
}

/// As the wgpu test of the name: half-opaque blue is (0, 0, 128, 128), and leaves 127/255 of what is under it.
#[test]
fn a_floods_alpha_is_one_of_256_steps() {
    let Some(mut gl) = headless_gl() else {
        return;
    };
    let source = gl.upload(|x, _| if x < 8 { [7, 7, 7, 255] } else { [9, 9, 9, 255] });
    let flood = ImageFilter::Composite {
        operator: CompositeOperator::Over,
        other: CompositeInput::Flood {
            color: Color::rgbaf(0.0, 0.0, 1.0, 0.5),
            region: None,
        },
        other_first: true,
    };
    let out = gl.chain(&[flood], source);
    assert_eq!(px(&out, 4, 8), [3, 3, 131, 255]);
    assert_eq!(px(&out, 12, 8), [4, 4, 132, 255]);
}
