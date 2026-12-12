//! Headless GPU tests for `ImageFilter::Composite` (SVG `feComposite`): every
//! operator in both input orders against the formulas, the clamps of
//! `arithmetic`, and each kind of second input - the chain's source and its
//! alpha behind any number of passes, from an upload and from a layer's
//! capture, a flood with a region, and a placed image. Skips without a GPU
//! adapter.
#![cfg(feature = "wgpu")]

use femtovg::{
    imgref::Img, renderer::WGPURenderer, rgb::RGBA8, Canvas, Color, CompositeInput, CompositeOperator, ErrorKind,
    ImageFilter, ImageFlags, ImageId, LayerEffects, Paint, Path, PixelFormat,
};

mod common;
use common::blend::{backdrop_pixel, source_pixel};
use common::{headless_device, render_rgba};

const W: u32 = 16;
const H: u32 = 16;

type C = Canvas<WGPURenderer>;

/// Uploads a premultiplied RGBA8 image whose pixel (x, y) is `f(x, y)`.
fn upload(canvas: &mut C, w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> ImageId {
    let f = &f;
    let pixels: Vec<RGBA8> = (0..h)
        .flat_map(|y| (0..w).map(move |x| f(x, y)))
        .map(|[r, g, b, a]| RGBA8::new(r, g, b, a))
        .collect();
    canvas
        .create_image(
            Img::new(pixels.as_slice(), w as usize, h as usize),
            ImageFlags::PREMULTIPLIED,
        )
        .expect("upload")
}

/// Runs `filters` from `source` into a fresh chain target and draws that
/// target 1:1 onto a transparent output, so the readback is the result.
fn chain_to_screen(canvas: &mut C, filters: &[ImageFilter], source: ImageId) {
    let target = canvas
        .create_image_empty(
            W as usize,
            H as usize,
            PixelFormat::Rgba8,
            ImageFlags::PREMULTIPLIED | ImageFlags::FLIP_Y | ImageFlags::NEAREST,
        )
        .expect("target");
    canvas.filter_image_chain(target, filters, source).expect("chain");
    let mut p = Path::new();
    p.rect(0.0, 0.0, W as f32, H as f32);
    let mut paint = Paint::image(target, 0.0, 0.0, W as f32, H as f32, 0.0, 1.0);
    paint.set_anti_alias(false);
    canvas.fill_path(&p, &paint);
}

fn px(buf: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * W + x) * 4) as usize;
    [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
}

fn near(got: [u8; 4], want: [u8; 4], tolerance: i32) -> bool {
    got.iter()
        .zip(want)
        .all(|(g, w)| (*g as i32 - w as i32).abs() <= tolerance)
}

const ARITHMETIC: CompositeOperator = CompositeOperator::Arithmetic {
    k1: 0.5,
    k2: 0.75,
    k3: -0.25,
    k4: 0.125,
};

const OPERATORS: [CompositeOperator; 7] = [
    CompositeOperator::Over,
    CompositeOperator::In,
    CompositeOperator::Out,
    CompositeOperator::Atop,
    CompositeOperator::Xor,
    CompositeOperator::Lighter,
    ARITHMETIC,
];

/// Filter Effects' `feComposite` on premultiplied 8-bit pixels: `a` is `in`
/// and `b` is `in2`.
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

/// Every operator, both input orders, every pixel, within rounding of the
/// formulas, with the second input a placed image.
#[test]
fn every_operator_matches_its_formula_in_both_orders() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    for operator in OPERATORS {
        for other_first in [false, true] {
            let out = render_rgba(&device, &queue, W, H, Color::rgba(0, 0, 0, 0), |c| {
                let source = upload(c, W, H, source_pixel);
                let image = upload(c, W, H, backdrop_pixel);
                let composite = ImageFilter::Composite {
                    operator,
                    other: CompositeInput::Image {
                        image,
                        x: 0.0,
                        y: 0.0,
                        width: W as f32,
                        height: H as f32,
                    },
                    other_first,
                };
                chain_to_screen(c, &[composite], source);
            });
            for y in 0..H {
                for x in 0..W {
                    let (image, other) = (source_pixel(x, y), backdrop_pixel(x, y));
                    let want = if other_first {
                        expected(operator, other, image)
                    } else {
                        expected(operator, image, other)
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

fn arithmetic(k1: f32, k2: f32, k3: f32, k4: f32, other: CompositeInput) -> ImageFilter {
    ImageFilter::Composite {
        operator: CompositeOperator::Arithmetic { k1, k2, k3, k4 },
        other,
        other_first: false,
    }
}

fn flood(r: f32, g: f32, b: f32, a: f32) -> CompositeInput {
    CompositeInput::Flood {
        color: Color::rgbaf(r, g, b, a),
        region: None,
    }
}

/// `arithmetic` is not a Porter-Duff operator: its constant lands on pixels
/// neither input covers (Gecko's and WebKit's k4 tests), a sum above one
/// stops at one, one below zero at zero, and a color left above its alpha
/// comes down to it, as Skia's arithmetic filter and Gecko's store
/// premultiplied results.
#[test]
fn arithmetic_clamps_its_result_and_covers_transparent_pixels() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let run = |source: [u8; 4], filter: ImageFilter| {
        let out = render_rgba(&device, &queue, W, H, Color::rgba(0, 0, 0, 0), |c| {
            let source = upload(c, W, H, |_, _| source);
            chain_to_screen(c, &[filter], source);
        });
        px(&out, 8, 8)
    };
    let clear = flood(0.0, 0.0, 0.0, 0.0);
    assert!(
        near(
            run([0, 0, 0, 0], arithmetic(0.0, 0.0, 0.0, 0.5, clear)),
            [128, 128, 128, 128],
            1
        ),
        "k4 alone fills transparent pixels with itself on every channel"
    );
    assert_eq!(
        run([200, 100, 0, 255], arithmetic(0.0, 2.0, 0.0, 0.0, clear)),
        [255, 200, 0, 255],
        "a sum above one stops at one"
    );
    assert_eq!(
        run(
            [200, 100, 0, 255],
            arithmetic(0.0, 1.0, -1.0, 0.0, flood(1.0, 1.0, 1.0, 1.0))
        ),
        [0, 0, 0, 0],
        "a sum below zero stops at zero"
    );
    assert!(
        near(
            run(
                [255, 0, 0, 255],
                arithmetic(0.0, 1.0, -1.0, 0.0, flood(0.0, 0.0, 0.0, 0.5))
            ),
            [127, 0, 0, 127],
            1
        ),
        "a color above the alpha the sum leaves comes down to that alpha"
    );
    assert_eq!(
        run([0, 0, 0, 0], arithmetic(f32::NAN, f32::INFINITY, 0.0, 0.0, clear)),
        [0, 0, 0, 0],
        "a factor that is no number counts as zero"
    );
}

/// The top `rows` rows opaque red, the rest transparent.
fn top_rows(rows: u32) -> impl Fn(u32, u32) -> [u8; 4] {
    move |_, y| if y < rows { [255, 0, 0, 255] } else { [0, 0, 0, 0] }
}

/// A matrix that paints every pixel opaque green, whatever it was.
fn all_green() -> ImageFilter {
    let mut matrix = [0.0f32; 20];
    matrix[9] = 1.0;
    matrix[19] = 1.0;
    ImageFilter::ColorMatrix { matrix }
}

/// `passes` single-draw passes that each turn the stored image over, then
/// green kept where the chain's source has alpha.
fn green_in_source_alpha(passes: usize) -> Vec<ImageFilter> {
    let mut filters = vec![ImageFilter::Offset { dx: 1.0, dy: 0.0 }; passes];
    filters.push(all_green());
    filters.push(ImageFilter::Composite {
        operator: CompositeOperator::In,
        other: CompositeInput::SourceAlpha { gain: 1.0 },
        other_first: false,
    });
    filters
}

/// The chain's source is read where it is, however many passes turned the
/// image over since: its top rows stay the result's top rows.
#[test]
fn the_source_keeps_its_orientation_behind_any_number_of_passes() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    for passes in 0..4 {
        let out = render_rgba(&device, &queue, W, H, Color::rgba(0, 0, 0, 0), |c| {
            let source = upload(c, W, H, top_rows(5));
            chain_to_screen(c, &green_in_source_alpha(passes), source);
        });
        assert_eq!(px(&out, 8, 2), [0, 255, 0, 255], "{passes} passes: inside the source");
        assert_eq!(px(&out, 8, 4), [0, 255, 0, 255], "{passes} passes: its last row");
        assert_eq!(px(&out, 8, 5), [0, 0, 0, 0], "{passes} passes: below the source");
        assert_eq!(px(&out, 8, 13), [0, 0, 0, 0], "{passes} passes: far below it");
    }
}

/// A composite reads each input as the texel under the fragment, never a
/// blend of two: Mali and Adreno weigh a bilinear lookup in 256ths, and a
/// texel center computed a hair off takes 1/256 of the neighbor, which a
/// hardening gain multiplies. No desktop GPU shows that 1:1, so the source
/// is read into a target half as wide again, where a filtered read blends
/// its columns in plain sight.
#[test]
fn a_composite_reads_texels_not_blends_of_them() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let wide = W * 3 / 2;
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
    // One pass each, straight into the wider target: the image and the
    // second input both read there, then the image alone.
    for filters in [[source_alpha], [nothing_over]] {
        let out = render_rgba(&device, &queue, wide, H, Color::rgba(0, 0, 0, 0), |c| {
            let stripes = |x: u32, _| if x % 2 == 0 { [255, 0, 0, 255] } else { [0, 0, 0, 0] };
            let source = upload(c, W, H, stripes);
            let target = c
                .create_image_empty(
                    wide as usize,
                    H as usize,
                    PixelFormat::Rgba8,
                    ImageFlags::PREMULTIPLIED | ImageFlags::FLIP_Y | ImageFlags::NEAREST,
                )
                .expect("target");
            c.filter_image_chain(target, &filters, source).expect("chain");
            let mut p = Path::new();
            p.rect(0.0, 0.0, wide as f32, H as f32);
            let mut paint = Paint::image(target, 0.0, 0.0, wide as f32, H as f32, 0.0, 1.0);
            paint.set_anti_alias(false);
            c.fill_path(&p, &paint);
        });
        let (mut whole, mut clear) = (0, 0);
        for pixel in out.chunks_exact(4) {
            if pixel == [255, 0, 0, 255] {
                whole += 1;
            } else {
                assert_eq!(pixel, [0, 0, 0, 0], "a blend of two texels under {:?}", filters[0]);
                clear += 1;
            }
        }
        assert!(whole > 0 && clear > 0);
    }
}

fn px64(buf: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * 64 + x) * 4) as usize;
    [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
}

/// A layer's capture is a render target, stored the other way up from an
/// upload, in a store that does not start at the canvas origin. The layers
/// of these tests are 32 pixels a side: the layer's own composite back onto
/// the canvas is a filtered 1:1 draw, exact on every GPU at a power of two
/// and 1/255 off at hard edges on Mali and Adreno at other sizes.
#[test]
fn a_layers_capture_is_the_source_of_its_chain() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    for passes in 0..4 {
        let out = render_rgba(&device, &queue, 64, 64, Color::white(), |c| {
            c.scissor(16.0, 8.0, 32.0, 32.0);
            assert!(c.begin_layer(&LayerEffects::new().with_filters(&green_in_source_alpha(passes))));
            let mut p = Path::new();
            p.rect(16.0, 8.0, 32.0, 12.0);
            let mut paint = Paint::color(Color::rgb(255, 0, 0));
            paint.set_anti_alias(false);
            c.fill_path(&p, &paint);
            c.end_layer();
        });
        assert_eq!(
            px64(&out, 40, 10),
            [0, 255, 0, 255],
            "{passes} passes: inside the source"
        );
        assert_eq!(px64(&out, 40, 19), [0, 255, 0, 255], "{passes} passes: its last row");
        assert_eq!(px64(&out, 40, 20), [255, 255, 255, 255], "{passes} passes: below it");
        assert_eq!(
            px64(&out, 40, 36),
            [255, 255, 255, 255],
            "{passes} passes: far below it"
        );
    }
}

/// The source graphic over its own shifted copy - the merge that ends a
/// shadow chain - in one pass that reads the source's color.
#[test]
fn the_source_composites_over_the_chains_result() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let out = render_rgba(&device, &queue, W, H, Color::rgba(0, 0, 0, 0), |c| {
        let source = upload(c, W, H, |x, _| if x < 4 { [255, 0, 0, 255] } else { [0, 0, 0, 0] });
        let mut black = [0.0f32; 20];
        black[18] = 0.5;
        let filters = [
            ImageFilter::Offset { dx: 2.0, dy: 0.0 },
            ImageFilter::ColorMatrix { matrix: black },
            ImageFilter::Composite {
                operator: CompositeOperator::Over,
                other: CompositeInput::Source { to_linear_rgb: false },
                other_first: true,
            },
        ];
        chain_to_screen(c, &filters, source);
    });
    assert_eq!(px(&out, 1, 8), [255, 0, 0, 255], "the source on top");
    assert_eq!(px(&out, 3, 8), [255, 0, 0, 255], "the source over its shadow");
    assert!(near(px(&out, 5, 8), [0, 0, 0, 128], 1), "the shadow alone");
    assert_eq!(px(&out, 7, 8), [0, 0, 0, 0], "neither");
}

/// A source read into a linearRGB chain is converted as it is read, rounded
/// to 8 bits as a conversion pass would store it.
#[test]
fn the_source_is_converted_to_linear_rgb_as_it_is_read() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let out = render_rgba(&device, &queue, W, H, Color::rgba(0, 0, 0, 0), |c| {
        // sRGB 128 at half alpha, premultiplied.
        let source = upload(c, W, H, |_, _| [64, 64, 64, 128]);
        let filters = [
            ImageFilter::ColorMatrix { matrix: [0.0; 20] },
            ImageFilter::Composite {
                operator: CompositeOperator::Lighter,
                other: CompositeInput::Source { to_linear_rgb: true },
                other_first: false,
            },
        ];
        chain_to_screen(c, &filters, source);
    });
    // linear(128 / 255) = 0.2158, times the alpha of 128 / 255: 27.6.
    assert!(near(px(&out, 8, 8), [28, 28, 28, 128], 1), "{:?}", px(&out, 8, 8));
}

/// A gain hardens the source's alpha: one step of alpha at a gain of 127 is
/// half coverage, three are full, and the color stays zero.
#[test]
fn a_gain_hardens_the_source_alpha() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let out = render_rgba(&device, &queue, W, H, Color::rgba(0, 0, 0, 0), |c| {
        let source = upload(c, W, H, |x, _| match x {
            0..4 => [0, 0, 0, 0],
            4..8 => [1, 0, 0, 1],
            8..12 => [3, 0, 0, 3],
            _ => [200, 0, 0, 200],
        });
        let filters = [
            ImageFilter::ColorMatrix { matrix: [0.0; 20] },
            ImageFilter::Composite {
                operator: CompositeOperator::Lighter,
                other: CompositeInput::SourceAlpha { gain: 127.0 },
                other_first: false,
            },
        ];
        chain_to_screen(c, &filters, source);
    });
    assert_eq!(px(&out, 2, 8), [0, 0, 0, 0]);
    assert!(near(px(&out, 6, 8), [0, 0, 0, 127], 1), "{:?}", px(&out, 6, 8));
    assert_eq!(px(&out, 10, 8), [0, 0, 0, 255]);
    assert_eq!(px(&out, 14, 8), [0, 0, 0, 255]);
}

fn blue_flood_over(region: [f32; 4]) -> ImageFilter {
    ImageFilter::Composite {
        operator: CompositeOperator::Over,
        other: CompositeInput::Flood {
            color: Color::rgb(0, 0, 255),
            region: Some(region),
        },
        other_first: true,
    }
}

/// A flood fills its region, rounded out to whole pixels, and nothing
/// outside it, behind any number of passes over an upload.
#[test]
fn a_flood_fills_its_region_of_an_image() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    for passes in 0..3 {
        let out = render_rgba(&device, &queue, W, H, Color::rgba(0, 0, 0, 0), |c| {
            let source = upload(c, W, H, |_, _| [255, 0, 0, 255]);
            let mut filters = vec![ImageFilter::Offset { dx: 1.0, dy: 0.0 }; passes];
            filters.push(blue_flood_over([4.5, 2.0, 7.0, 3.5]));
            chain_to_screen(c, &filters, source);
        });
        let (red, blue) = ([255, 0, 0, 255], [0, 0, 255, 255]);
        assert_eq!(
            px(&out, 4, 2),
            blue,
            "{passes} passes: the region's first pixel, rounded out"
        );
        assert_eq!(px(&out, 11, 5), blue, "{passes} passes: its last pixel, rounded out");
        assert_eq!(px(&out, 3, 2), red, "{passes} passes: left of it");
        assert_eq!(px(&out, 4, 1), red, "{passes} passes: above it");
        assert_eq!(px(&out, 12, 5), red, "{passes} passes: right of it");
        assert_eq!(px(&out, 11, 6), red, "{passes} passes: below it");
        assert_eq!(px(&out, 8, 12), red, "{passes} passes: where it would be upside down");
    }
}

/// A flood's alpha is the one an 8-bit pixel of it would hold: half-opaque
/// blue is (0, 0, 128, 128), which leaves 127/255 of what is under it. Kept
/// at 0.5 it would leave 3.5 of a 7, a tie that renderers round either way.
#[test]
fn a_floods_alpha_is_one_of_256_steps() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let out = render_rgba(&device, &queue, W, H, Color::rgba(0, 0, 0, 0), |c| {
        let source = upload(c, W, H, |x, _| if x < 8 { [7, 7, 7, 255] } else { [9, 9, 9, 255] });
        let flood = ImageFilter::Composite {
            operator: CompositeOperator::Over,
            other: CompositeInput::Flood {
                color: Color::rgbaf(0.0, 0.0, 1.0, 0.5),
                region: None,
            },
            other_first: true,
        };
        chain_to_screen(c, &[flood], source);
    });
    // 7 * 127 / 255 = 3.49 and 9 * 127 / 255 = 4.48; at 0.5 both are ties.
    assert_eq!(px(&out, 4, 8), [3, 3, 131, 255]);
    assert_eq!(px(&out, 12, 8), [4, 4, 132, 255]);
}

/// A layer's flood region is root device space, as a crop's rect is.
#[test]
fn a_flood_fills_its_region_of_a_layer_in_device_space() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    for passes in 0..3 {
        let out = render_rgba(&device, &queue, 64, 64, Color::white(), |c| {
            c.scissor(16.0, 8.0, 32.0, 32.0);
            let mut filters = vec![ImageFilter::Offset { dx: 1.0, dy: 0.0 }; passes];
            filters.push(blue_flood_over([30.0, 14.0, 10.0, 6.0]));
            assert!(c.begin_layer(&LayerEffects::new().with_filters(&filters)));
            c.end_layer();
        });
        let (white, blue) = ([255, 255, 255, 255], [0, 0, 255, 255]);
        assert_eq!(px64(&out, 30, 14), blue, "{passes} passes: the region's first pixel");
        assert_eq!(px64(&out, 39, 19), blue, "{passes} passes: its last pixel");
        assert_eq!(px64(&out, 29, 14), white, "{passes} passes: left of it");
        assert_eq!(px64(&out, 30, 13), white, "{passes} passes: above it");
        assert_eq!(px64(&out, 40, 19), white, "{passes} passes: right of it");
        assert_eq!(px64(&out, 39, 20), white, "{passes} passes: below it");
        assert_eq!(
            px64(&out, 35, 30),
            white,
            "{passes} passes: where it would be upside down"
        );
    }
}

/// A placed image is transparent outside its rect and keeps its orientation
/// against an upload and against a layer's capture.
#[test]
fn a_placed_image_keeps_its_rect_and_orientation() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let halves = |_: u32, y: u32| if y < 4 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
    let placed = |image: ImageId, x: f32, y: f32| ImageFilter::Composite {
        operator: CompositeOperator::Over,
        other: CompositeInput::Image {
            image,
            x,
            y,
            width: 8.0,
            height: 8.0,
        },
        other_first: true,
    };
    let out = render_rgba(&device, &queue, W, H, Color::rgba(0, 0, 0, 0), |c| {
        let source = upload(c, W, H, |_, _| [0, 255, 0, 255]);
        let image = upload(c, 8, 8, halves);
        chain_to_screen(c, &[placed(image, 4.0, 2.0)], source);
    });
    assert_eq!(px(&out, 8, 3), [255, 0, 0, 255], "the image's top half");
    assert_eq!(px(&out, 8, 8), [0, 0, 255, 255], "its bottom half");
    assert_eq!(px(&out, 8, 1), [0, 255, 0, 255], "above its rect");
    assert_eq!(px(&out, 8, 10), [0, 255, 0, 255], "below its rect");

    let out = render_rgba(&device, &queue, 64, 64, Color::white(), |c| {
        let image = upload(c, 8, 8, halves);
        c.scissor(16.0, 8.0, 32.0, 32.0);
        let filters = [ImageFilter::identity(), placed(image, 30.0, 14.0)];
        assert!(c.begin_layer(&LayerEffects::new().with_filters(&filters)));
        c.end_layer();
    });
    assert_eq!(px64(&out, 34, 15), [255, 0, 0, 255], "the image's top half");
    assert_eq!(px64(&out, 34, 20), [0, 0, 255, 255], "its bottom half");
    assert_eq!(px64(&out, 34, 13), [255, 255, 255, 255], "above its rect");
    assert_eq!(px64(&out, 34, 22), [255, 255, 255, 255], "below its rect");
}

/// One composite through `filter_image` is the one-pass chain, and a chain
/// that reads its source cannot write over it.
#[test]
fn a_lone_composite_runs_and_a_source_chain_cannot_run_in_place() {
    let Some((device, queue)) = headless_device() else {
        return;
    };
    let out = render_rgba(&device, &queue, W, H, Color::rgba(0, 0, 0, 0), |c| {
        let source = upload(c, W, H, |_, _| [255, 0, 0, 255]);
        let target = c
            .create_image_empty(
                W as usize,
                H as usize,
                PixelFormat::Rgba8,
                ImageFlags::PREMULTIPLIED | ImageFlags::FLIP_Y | ImageFlags::NEAREST,
            )
            .unwrap();
        let in_source = ImageFilter::Composite {
            operator: CompositeOperator::In,
            other: CompositeInput::SourceAlpha { gain: 1.0 },
            other_first: false,
        };
        let in_place = c.filter_image_chain(target, &[in_source], target);
        assert!(matches!(in_place, Err(ErrorKind::UnsupportedOperation)), "{in_place:?}");
        c.filter_image(
            target,
            arithmetic(0.0, 0.5, 0.0, 0.0, flood(0.0, 0.0, 0.0, 0.0)),
            source,
        );
        let mut p = Path::new();
        p.rect(0.0, 0.0, W as f32, H as f32);
        let mut paint = Paint::image(target, 0.0, 0.0, W as f32, H as f32, 0.0, 1.0);
        paint.set_anti_alias(false);
        c.fill_path(&p, &paint);
    });
    assert!(near(px(&out, 8, 8), [128, 0, 0, 128], 1), "{:?}", px(&out, 8, 8));
}
