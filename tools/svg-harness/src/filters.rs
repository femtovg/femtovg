//! usvg filter chains as femtovg layer passes: the chains this backend can run, the drop-shadow idioms it draws
//! with the canvas shadow, the `feTurbulence` chains it renders into an image, and the graphs of two-input
//! primitives it lays out as one chain of composites.

use std::sync::Arc;

use femtovg::{BlendMode, Color, CompositeInput, CompositeOperation, ImageFilter, Transform2D, TurbulenceKind};
use usvg::filter::Filter;
use usvg::filtra_types::{
    self as ft, ColorInterpolation, ColorMatrix, CompositeOperator, Input, Node, Primitive as Kind, TransferFunction,
};

use crate::scene::ts_to_t2d;

pub type Filters = [Arc<Filter>];

/// The linear part of the map from a group's user space to device pixels: the frame's scale times the group's
/// absolute transform. A filter's parameters are user units along the group's axes; the layer runs in device pixels
/// along the frame's. An offset maps exactly; a blur's deviations and a morphology's radii take the extent of the
/// mapped kernel on each device axis, exact for scales and quarter turns (Blink filters in the element's own space and
/// transforms the result).
#[derive(Clone, Copy)]
pub struct FilterSpace {
    sx: f32,
    kx: f32,
    ky: f32,
    sy: f32,
}

impl FilterSpace {
    pub fn of(group: &usvg::Group, scale: f32) -> Self {
        let t = group.abs_transform();
        Self {
            sx: t.sx * scale,
            kx: t.kx * scale,
            ky: t.ky * scale,
            sy: t.sy * scale,
        }
    }

    /// A user-space vector in device pixels.
    pub fn vector(&self, x: f32, y: f32) -> (f32, f32) {
        (self.sx * x + self.kx * y, self.ky * x + self.sy * y)
    }

    /// A Gaussian's deviations along the device axes: the marginals of the mapped distribution.
    fn deviations(&self, sigma_x: f32, sigma_y: f32) -> (f32, f32) {
        (
            (self.sx * sigma_x).hypot(self.kx * sigma_y),
            (self.ky * sigma_x).hypot(self.sy * sigma_y),
        )
    }

    /// A rectangular kernel's half-extents along the device axes.
    fn radii(&self, radius_x: f32, radius_y: f32) -> (f32, f32) {
        (
            (self.sx * radius_x).abs() + (self.kx * radius_y).abs(),
            (self.ky * radius_x).abs() + (self.sy * radius_y).abs(),
        )
    }

    /// Whether the map takes an axis-aligned rect to one: a scale, a flip or a quarter turn.
    fn keeps_rects(&self) -> bool {
        const EPSILON: f32 = 1e-6;
        (self.kx.abs() < EPSILON && self.ky.abs() < EPSILON) || (self.sx.abs() < EPSILON && self.sy.abs() < EPSILON)
    }

    /// The one deviation a shadow blurs by: the larger device one.
    pub fn shadow_sigma(&self, sigma: f32) -> f32 {
        let (x, y) = self.deviations(sigma, sigma);
        x.max(y)
    }
}

/// The group's filter as layer passes, each in the colour space its primitive asks for: blurs, colour matrices,
/// affine transfers, morphologies and offsets chained from the source graphic or its alpha. Stops at a primitive it
/// cannot map, before a final `feBlend` (see `blur_blend`), and at a final `feMerge` or `feComposite` that composites
/// the source graphic with the chain's result (`with_source`).
pub struct LayerChain {
    pub passes: Vec<ImageFilter>,
    /// The passes end in linearRGB.
    pub linear: bool,
    /// Nothing was left out.
    pub complete: bool,
    /// The Porter-Duff operator the group's filtered layer and the group itself composite under, and whether the
    /// layer draws first.
    pub with_source: Option<(CompositeOperation, bool)>,
    /// The primitive an incomplete chain stops at.
    pub stopped_at: Option<&'static str>,
}

impl LayerChain {
    /// The passes as a layer's filters, back in sRGB at the end.
    pub fn filters(&self) -> Vec<ImageFilter> {
        let mut filters = self.passes.clone();
        if self.linear {
            filters.push(color_space_pass(false));
        }
        filters
    }
}

/// How `prim`, with the chain's last result `previous`, composites the source graphic with that result, when it
/// does: the operator, and whether the chain's layer draws first (the source graphic is then the operator's source)
/// or the source graphic draws first and the chain's layer composites with it. `feMerge` of the two with the source
/// last is `over`. `SourceAlpha` serves as the second input of `in` and `out`, which read only its alpha.
fn composites_with_source(prim: &Node<usvg::Group>, previous: Option<usize>) -> Option<(CompositeOperation, bool)> {
    let is_previous = |input: &Input| matches!(input, Input::Result(r) if Some(*r) == previous);
    match &prim.primitive {
        Kind::Merge(_) => matches!(prim.inputs.as_slice(), [below, Input::SourceGraphic] if is_previous(below))
            .then_some((CompositeOperation::SourceOver, true)),
        Kind::Composite(c) => {
            let op = match c.operator {
                CompositeOperator::Over => CompositeOperation::SourceOver,
                CompositeOperator::In => CompositeOperation::SourceIn,
                CompositeOperator::Out => CompositeOperation::SourceOut,
                CompositeOperator::Atop => CompositeOperation::Atop,
                CompositeOperator::Xor => CompositeOperation::Xor,
                CompositeOperator::Lighter => CompositeOperation::Lighter,
                CompositeOperator::Arithmetic { .. } => return None,
            };
            let alpha_only = matches!(op, CompositeOperation::SourceIn | CompositeOperation::SourceOut);
            let is_source = |input: &Input| {
                matches!(input, Input::SourceGraphic) || (alpha_only && matches!(input, Input::SourceAlpha))
            };
            let [input1, input2] = prim.inputs.as_slice() else {
                return None;
            };
            if matches!(input1, Input::SourceGraphic) && is_previous(input2) {
                Some((op, true))
            } else if is_previous(input1) && is_source(input2) {
                Some((op, false))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// `root` is the canvas transform at the root of the scene, which primitive subregions are cropped in.
pub fn layer_chain(group: &usvg::Group, filters: &Filters, scale: f32, root: Transform2D) -> LayerChain {
    let space = FilterSpace::of(group, scale);
    let mut chain = LayerChain {
        passes: Vec::new(),
        linear: false,
        complete: true,
        with_source: None,
        stopped_at: None,
    };
    let [f] = filters else {
        chain.complete = filters.is_empty();
        return chain;
    };
    let mut previous: Option<usize> = None;
    // Fully transparent results (`feFlood` at opacity 0): blending the chain with one is the identity, the export
    // idiom `feFlood -> feBlend in=SourceGraphic in2=flood -> feGaussianBlur`.
    let mut transparent: Vec<usize> = Vec::new();
    let primitives = f.nodes();
    let subregions = f.subregions();
    for (index, prim) in primitives.iter().enumerate() {
        if index + 1 == primitives.len() && previous.is_some() {
            if let Some(with_source) = composites_with_source(prim, previous) {
                chain.with_source = Some(with_source);
                break;
            }
        }
        // The chain may start from the source's alpha (the shadow chains of Sketch and Figma).
        let from_previous = |input: &Input| match (input, previous) {
            (Input::SourceGraphic | Input::SourceAlpha, None) => true,
            (Input::Result(r), Some(p)) => *r == p,
            _ => false,
        };
        let is_transparent = |input: &Input| matches!(input, Input::Result(r) if transparent.contains(r));
        let input = |i: usize| prim.inputs.get(i).copied().unwrap_or(Input::SourceGraphic);
        let pass = match &prim.primitive {
            Kind::Flood(fl) if fl.color.a * fl.opacity <= 0.0 => {
                transparent.push(index);
                continue;
            }
            Kind::Blend(_)
                if (from_previous(&input(0)) && is_transparent(&input(1)))
                    || (from_previous(&input(1)) && is_transparent(&input(0))) =>
            {
                previous = Some(index);
                continue;
            }
            Kind::GaussianBlur(b) if from_previous(&input(0)) => {
                let Some(blur) = gaussian_blur(b, space) else {
                    previous = Some(index);
                    continue;
                };
                Some(blur)
            }
            Kind::ColorMatrix(cm) if from_previous(&input(0)) => color_matrix(cm),
            Kind::ComponentTransfer(ct) if from_previous(&input(0)) => affine_transfer_matrix(ct),
            // A radius that is not positive on both axes disables the primitive (Filter Effects 1, 9.17).
            Kind::Morphology(m) if from_previous(&input(0)) && !(m.radius_x > 0.0 && m.radius_y > 0.0) => {
                previous = Some(index);
                continue;
            }
            Kind::Morphology(m) if from_previous(&input(0)) => Some(morphology(m, space)),
            Kind::Offset(o) if from_previous(&input(0)) => {
                let (dx, dy) = space.vector(o.dx, o.dy);
                Some(ImageFilter::Offset { dx, dy })
            }
            _ => None,
        };
        let Some(pass) = pass else {
            chain.complete = matches!(prim.primitive, Kind::Blend(_));
            chain.stopped_at = Some(primitive_name(&prim.primitive));
            break;
        };
        if previous.is_none() && matches!(primary_input(prim), Some(Input::SourceAlpha)) {
            chain.passes.push(source_alpha());
        }
        let linear = prim.color_interpolation == ColorInterpolation::LinearRgb;
        if linear != chain.linear {
            chain.passes.push(color_space_pass(linear));
            chain.linear = linear;
        }
        chain.passes.push(pass);
        chain.passes.extend(primitive_crop(group, f, subregions[index], root));
        previous = Some(index);
    }
    // A chain this backend cannot finish does not run at all: its first passes alone (an offset without the
    // composite that reads it, a blur without the merge) land further from a browser than the source drawn raw.
    // A chain that stops at an `feBlend` has run (see `complete`).
    if !chain.complete {
        chain.passes.clear();
        chain.linear = false;
    }
    chain
}

/// The input a one-input primitive reads.
fn primary_input(prim: &Node<usvg::Group>) -> Option<&Input> {
    match prim.primitive {
        Kind::GaussianBlur(_)
        | Kind::ColorMatrix(_)
        | Kind::ComponentTransfer(_)
        | Kind::Morphology(_)
        | Kind::Offset(_) => prim.inputs.first(),
        _ => None,
    }
}

/// `SourceAlpha` as a pass: the colour matrix that keeps alpha and zeroes the colour.
fn source_alpha() -> ImageFilter {
    let mut matrix = [0.0f32; 20];
    matrix[18] = 1.0;
    ImageFilter::ColorMatrix { matrix }
}

/// An `feMorphology` in device pixels.
fn morphology(m: &ft::Morphology, space: FilterSpace) -> ImageFilter {
    let (radius_x, radius_y) = space.radii(m.radius_x, m.radius_y);
    ImageFilter::Morphology {
        radius_x,
        radius_y,
        operator: match m.operator {
            ft::MorphologyOperator::Erode => femtovg::MorphologyOperator::Erode,
            ft::MorphologyOperator::Dilate => femtovg::MorphologyOperator::Dilate,
        },
    }
}

/// The pass into (`to_linear`) or out of linearRGB.
pub fn color_space_pass(to_linear: bool) -> ImageFilter {
    if to_linear {
        ImageFilter::SrgbToLinearRgb
    } else {
        ImageFilter::LinearRgbToSrgb
    }
}

fn color_matrix(kind: &ColorMatrix) -> Option<ImageFilter> {
    match kind {
        ColorMatrix::Matrix(v) => Some(ImageFilter::ColorMatrix { matrix: *v }),
        ColorMatrix::Saturate(s) => Some(ImageFilter::saturate(*s)),
        ColorMatrix::HueRotate(_) | ColorMatrix::LuminanceToAlpha => None,
    }
}

/// A component transfer whose functions are all affine (`identity`, `linear`, or a two-entry `table`) as the colour
/// matrix with `c' = slope * c + intercept` on each channel's diagonal. Anything else is not translated.
fn affine_transfer_matrix(ct: &ft::ComponentTransfer) -> Option<ImageFilter> {
    let affine = |function: &TransferFunction| match function {
        TransferFunction::Identity => Some((1.0, 0.0)),
        TransferFunction::Linear { slope, intercept } => Some((*slope, *intercept)),
        TransferFunction::Table(values) if values.len() == 2 => Some((values[1] - values[0], values[0])),
        _ => None,
    };
    let mut matrix = [0.0f32; 20];
    for (row, function) in [&ct.red, &ct.green, &ct.blue, &ct.alpha].into_iter().enumerate() {
        let (slope, intercept) = affine(function)?;
        matrix[row * 6] = slope;
        matrix[row * 5 + 4] = intercept;
    }
    Some(ImageFilter::ColorMatrix { matrix })
}

/// The device-space bounds of the corners of `r` under `t`.
fn device_bounds(t: &Transform2D, r: usvg::Rect) -> (f32, f32, f32, f32) {
    let corners = [
        (r.x(), r.y()),
        (r.right(), r.y()),
        (r.x(), r.bottom()),
        (r.right(), r.bottom()),
    ]
    .map(|(x, y)| t.transform_point(x, y));
    let x0 = corners.iter().map(|c| c.0).fold(f32::INFINITY, f32::min);
    let y0 = corners.iter().map(|c| c.1).fold(f32::INFINITY, f32::min);
    let x1 = corners.iter().map(|c| c.0).fold(f32::NEG_INFINITY, f32::max);
    let y1 = corners.iter().map(|c| c.1).fold(f32::NEG_INFINITY, f32::max);
    (x0, y0, x1, y1)
}

/// The crop a primitive's result takes: its subregion within the filter region, in root device pixels. Every
/// primitive's result is clipped to it, not only the chain's last.
fn primitive_crop(group: &usvg::Group, f: &Filter, subregion: ft::Rect, root: Transform2D) -> Option<ImageFilter> {
    let ts = group.abs_transform();
    let (region, subregion) = (f.rect().transform(ts)?, user_rect(subregion)?.transform(ts)?);
    let Some(r) = region.to_rect().intersect(&subregion.to_rect()) else {
        // Nothing of the result is inside both.
        return Some(ImageFilter::Crop {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        });
    };
    let (x0, y0, x1, y1) = device_bounds(&root, r);
    Some(ImageFilter::Crop {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    })
}

/// A primitive's subregion within the filter region for a graph chain, in root device pixels: x, y, width,
/// height. Empty when nothing is inside both or the subregion has no size, which makes the primitive's result
/// transparent. A flood fills every pixel its region touches, so an edge that lands on a pixel boundary must
/// stay there: an edge within 1/256 px of a whole pixel, as f32 transforms leave it, is that pixel.
fn graph_region(group: &usvg::Group, f: &Filter, subregion: ft::Rect, root: Transform2D) -> Option<[f32; 4]> {
    let ts = group.abs_transform();
    let region = f.rect().transform(ts)?;
    let inside = user_rect(subregion)
        .and_then(|r| r.transform(ts))
        .and_then(|r| region.to_rect().intersect(&r.to_rect()));
    let Some(r) = inside else {
        return Some([0.0; 4]);
    };
    let snap = |v: f32| {
        if (v - v.round()).abs() < 1.0 / 256.0 {
            v.round()
        } else {
            v
        }
    };
    let (x0, y0, x1, y1) = device_bounds(&root, r);
    let (x0, y0, x1, y1) = (snap(x0), snap(y0), snap(x1), snap(y1));
    Some([x0, y0, x1 - x0, y1 - y0])
}

/// The rects a browser hard-clips a filtered group to, in root space: the filter region bounds the source graphic
/// (Blink `FilterEffect::ApplyBounds` on `SourceGraphic`), the last primitive's subregion within the region bounds
/// the result.
pub fn filter_region(group: &usvg::Group, filters: &Filters) -> Option<(usvg::NonZeroRect, usvg::NonZeroRect)> {
    let [f] = filters else { return None };
    let ts = group.abs_transform();
    let region = f.rect().transform(ts)?;
    let last = user_rect(*f.subregions().last()?)?.transform(ts)?;
    let result = region.to_rect().intersect(&last.to_rect())?.to_non_zero_rect()?;
    Some((region, result))
}

/// Scissors to `r`, snapped outward to whole device pixels: Blink sizes a filter's raster to the enclosing pixel
/// rect of the region, so an edge pixel the region only partly covers is still filled in full.
pub fn scissor_to(canvas: &mut crate::scene::Canvas, r: usvg::NonZeroRect) {
    let t = canvas.transform();
    let (x0, y0, x1, y1) = device_bounds(&t, r.to_rect());
    let (x0, y0, x1, y1) = (x0.floor(), y0.floor(), x1.ceil(), y1.ceil());
    canvas.reset_transform();
    canvas.intersect_scissor(x0, y0, x1 - x0, y1 - y0);
    canvas.set_transform(&t);
}

/// The group's `feGaussianBlur` primitives as layer filters, in device pixels.
pub fn blur_filters(group: &usvg::Group, filters: &Filters, scale: f32) -> Vec<ImageFilter> {
    let space = FilterSpace::of(group, scale);
    filters
        .iter()
        .flat_map(|f| f.nodes())
        .filter_map(|prim| match &prim.primitive {
            Kind::GaussianBlur(b) => gaussian_blur(b, space),
            _ => None,
        })
        .collect()
}

/// An `feGaussianBlur` in device pixels; `None` when neither axis blurs.
fn gaussian_blur(b: &ft::GaussianBlur, space: FilterSpace) -> Option<ImageFilter> {
    let (sigma_x, sigma_y) = space.deviations(b.std_dev_x.max(0.0), b.std_dev_y.max(0.0));
    if sigma_x <= 0.0 && sigma_y <= 0.0 {
        return None;
    }
    Some(ImageFilter::GaussianBlur { sigma_x, sigma_y })
}

pub fn isotropic_blur(sigma: f32) -> ImageFilter {
    ImageFilter::GaussianBlur {
        sigma_x: sigma,
        sigma_y: sigma,
    }
}

/// The glow idiom: `feGaussianBlur` then `feComposite operator="over" in="SourceGraphic" in2=<the blur>`, the group
/// sharp over its own blur.
pub fn glow(filters: &Filters) -> bool {
    let [f] = filters else { return false };
    let [blur, composite] = f.nodes() else {
        return false;
    };
    matches!(blur.primitive, Kind::GaussianBlur(_))
        && matches!(blur.inputs.as_slice(), [Input::SourceGraphic])
        && matches!(composite.primitive, Kind::Composite(c) if c.operator == CompositeOperator::Over)
        && matches!(composite.inputs.as_slice(), [Input::SourceGraphic, Input::Result(0)])
}

/// Whether any group in the subtree composites with a blend mode.
pub fn has_blend_group(group: &usvg::Group) -> bool {
    group.children().iter().any(|node| match node {
        usvg::Node::Group(g) => g.blend_mode() != usvg::BlendMode::Normal || has_blend_group(g),
        _ => false,
    })
}

/// Does this filter replace its source graphic rather than augment it? A chain that never reads `SourceGraphic` or
/// `SourceAlpha` synthesises its output from nothing (`feTurbulence`, `feFlood`, `feImage`), so the shape it hangs
/// off is scaffolding, typically a fill-less rect that would paint black. A backend that cannot run such a chain
/// must drop the subtree; a chain that reads the source only decorates it, so the subtree is still drawn.
pub fn replaces_source(f: &Filter) -> bool {
    let consumes = |i: &Input| matches!(i, Input::SourceGraphic | Input::SourceAlpha);
    !f.nodes().iter().any(|p| match p.primitive {
        Kind::Flood(_) | Kind::Image(_) | Kind::Turbulence(_) => false,
        _ => p.inputs.iter().any(consumes),
    })
}

/// A drop shadow of the source graphic: `feDropShadow`, or the chain it expands to written out
/// (`feGaussianBlur in="SourceAlpha"`, `feOffset`, `feFlood`, `feComposite operator="in"`), with an `feMerge` that
/// puts the source back over it (`merged`) or without one, when the group draws only its shadow.
pub struct ShadowChain {
    pub dx: f32,
    pub dy: f32,
    pub sigma: f32,
    /// The shadow's colour in sRGB.
    pub color: Color,
    pub merged: bool,
    /// The merge runs in linearRGB (color-interpolation-filters' default): the shadow's colour there.
    pub linear_color: Option<Color>,
}

/// An sRGB-encoded colour's linearRGB value, alpha kept.
fn linear_rgb(c: Color) -> Color {
    Color::rgbaf(srgb_to_linear(c.r), srgb_to_linear(c.g), srgb_to_linear(c.b), c.a)
}

pub fn srgb_to_linear(x: f32) -> f32 {
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

pub fn drop_shadow(filters: &Filters) -> Option<ShadowChain> {
    let [f] = filters else { return None };
    let shorthand = f.nodes().iter().find_map(|p| match &p.primitive {
        Kind::DropShadow(ds) if matches!(p.inputs.as_slice(), [Input::SourceGraphic]) => {
            Some((ds, p.color_interpolation == ColorInterpolation::LinearRgb))
        }
        _ => None,
    });
    if let Some((ds, linear)) = shorthand {
        let color = flood_color(ds.color, ds.opacity);
        return Some(ShadowChain {
            dx: ds.dx,
            dy: ds.dy,
            sigma: ds.std_dev_x.max(ds.std_dev_y).max(0.0),
            color: skia_drop_shadow_color(color),
            merged: true,
            linear_color: linear.then(|| skia_drop_shadow_color(linear_rgb(color))),
        });
    }
    shadow_chain(f.nodes())
}

/// A linearRGB colour's sRGB encoding, alpha kept, rounded to 8 bits as `matrix_shadow_color` rounds an sRGB
/// matrix's constants.
fn srgb_encoded(c: Color) -> Color {
    let channel = |x: f32| {
        let s = if x <= 0.003_130_8 {
            x * 12.92
        } else {
            1.055 * x.powf(1.0 / 2.4) - 0.055
        };
        (s.clamp(0.0, 1.0) * 255.0).round() / 255.0
    };
    Color::rgbaf(channel(c.r), channel(c.g), channel(c.b), c.a)
}

/// The shadow colour of an `feDropShadow` as Chromium draws it. Skia's drop shadow colours its input before the
/// blur, in 8 bits premultiplied, so the blur spreads the flood colour's 8-bit premultiplied value: a channel that is
/// a fraction of a step there, a dark colour in linearRGB, spreads as a whole step or none.
fn skia_drop_shadow_color(c: Color) -> Color {
    let alpha = (c.a * 255.0).round();
    if alpha == 0.0 {
        return Color::rgbaf(0.0, 0.0, 0.0, 0.0);
    }
    let channel = |x: f32| ((x * c.a * 255.0).round() / alpha).min(1.0);
    Color::rgbaf(channel(c.r), channel(c.g), channel(c.b), alpha / 255.0)
}

/// A flood colour with its alpha and the flood opacity folded together.
fn flood_color(c: ft::Color, opacity: f32) -> Color {
    Color::rgbaf(c.r, c.g, c.b, c.a * opacity)
}

/// The written-out chain: the blur of `SourceAlpha`, then in either order its offset (optional) and its colouring
/// (optional: `feFlood` with `feComposite operator="in"`, or an `feColorMatrix` that sets a constant colour and
/// scales alpha; without one the silhouette is `SourceAlpha`'s opaque black), and after them nothing or the merge
/// that puts the source back over the shadow. The offset may instead come before the blur: a translation and a blur
/// commute.
fn shadow_chain(prims: &[Node<usvg::Group>]) -> Option<ShadowChain> {
    let by_result = |input: &Input| match input {
        Input::Result(index) => prims.get(*index),
        _ => None,
    };
    let first = |p: &Node<usvg::Group>| p.inputs.first().copied().unwrap_or(Input::SourceGraphic);
    let (chain, merged) = match prims.last()?.primitive {
        Kind::Merge(_) => {
            let [Input::Result(shadow), Input::SourceGraphic] = prims.last()?.inputs.as_slice() else {
                return None;
            };
            let chain = &prims[..prims.len() - 1];
            if chain.len().checked_sub(1)? != *shadow {
                return None;
            }
            (chain, true)
        }
        _ => (prims, false),
    };
    let merge_linear = merged && prims.last()?.color_interpolation == ColorInterpolation::LinearRgb;
    // Peel the offset and the colouring off the end, each at most once, down to the blur; `accounted` counts the
    // primitives they are.
    let mut cursor = chain.last()?;
    let mut shift: Option<(f32, f32)> = None;
    let mut color: Option<Color> = None;
    // The colouring in linearRGB: a flood colour converted from sRGB; a matrix's constants as they come out of it
    // when the matrix runs in linearRGB, converted when it runs in sRGB.
    let mut linear: Option<Color> = None;
    let mut accounted = 1;
    loop {
        match &cursor.primitive {
            Kind::Offset(o) if shift.is_none() => {
                shift = Some((o.dx, o.dy));
                cursor = by_result(&first(cursor))?;
                accounted += 1;
            }
            Kind::Composite(c) if color.is_none() && c.operator == CompositeOperator::In => {
                let [input1, input2] = cursor.inputs.as_slice() else {
                    return None;
                };
                let Kind::Flood(flood) = &by_result(input1)?.primitive else {
                    return None;
                };
                let flood = flood_color(flood.color, flood.opacity);
                color = Some(flood);
                linear = Some(linear_rgb(flood));
                cursor = by_result(input2)?;
                accounted += 2;
            }
            Kind::ColorMatrix(cm) if color.is_none() => {
                let constants = matrix_shadow_color(cm)?;
                // A matrix that runs in linearRGB sets linear values: the colour it paints in sRGB is their
                // encoding, as the browsers draw it.
                if cursor.color_interpolation == ColorInterpolation::LinearRgb {
                    let constants = matrix_constants(cm)?;
                    color = Some(srgb_encoded(constants));
                    linear = Some(constants);
                } else {
                    color = Some(constants);
                    linear = Some(linear_rgb(constants));
                }
                cursor = by_result(&first(cursor))?;
                accounted += 1;
            }
            Kind::GaussianBlur(blur) => {
                let input = match (first(cursor), shift) {
                    (input @ Input::Result(_), None) => {
                        let offset = by_result(&input)?;
                        match &offset.primitive {
                            Kind::Offset(o) => {
                                shift = Some((o.dx, o.dy));
                                accounted += 1;
                                first(offset)
                            }
                            _ => return None,
                        }
                    }
                    (input, _) => input,
                };
                if !matches!(input, Input::SourceAlpha) || chain.len() != accounted {
                    return None;
                }
                let (dx, dy) = shift.unwrap_or((0.0, 0.0));
                return Some(ShadowChain {
                    dx,
                    dy,
                    sigma: blur.std_dev_x.max(blur.std_dev_y).max(0.0),
                    color: color.unwrap_or(Color::rgb(0, 0, 0)),
                    merged,
                    linear_color: merge_linear.then(|| linear.unwrap_or(Color::rgb(0, 0, 0))),
                });
            }
            _ => return None,
        }
    }
}

/// The colour an `feColorMatrix` paints a silhouette: a matrix whose colour rows are constants (`0 0 0 0 r`, ...)
/// and whose alpha row scales alpha (`0 0 0 k 0`) gives (r, g, b) at opacity k; any other matrix is no colouring.
fn matrix_shadow_color(kind: &ColorMatrix) -> Option<Color> {
    let ColorMatrix::Matrix(m) = kind else {
        return None;
    };
    let constant_row = |row: usize| m[row * 5..row * 5 + 4].iter().all(|c| *c == 0.0);
    if !(constant_row(0) && constant_row(1) && constant_row(2)) || m[15..18].iter().any(|c| *c != 0.0) || m[19] != 0.0 {
        return None;
    }
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut color = Color::rgb(channel(m[4]), channel(m[9]), channel(m[14]));
    color.set_alphaf(m[18].clamp(0.0, 1.0));
    Some(color)
}

/// A colouring matrix's constants (see `matrix_shadow_color`) unrounded: the colour in the matrix's own space.
fn matrix_constants(kind: &ColorMatrix) -> Option<Color> {
    let ColorMatrix::Matrix(v) = kind else {
        return None;
    };
    let unit = |i: usize| v.get(i).map(|c| c.clamp(0.0, 1.0));
    Some(Color::rgbaf(unit(4)?, unit(9)?, unit(14)?, unit(18)?))
}

/// How a merged shadow composites with its group. The group's layer receives the merge (the shadow cast by an inner
/// layer that holds the source) and applies the group's opacity, mask and blend to that result, which is what SVG
/// applies them to. When the merge runs in linearRGB, the default, the inner layer converts the source into
/// linearRGB, the shadow is cast in the merge's colour, and the group's layer converts the result back to sRGB, as
/// both Chromium and Firefox do through 8-bit linear intermediates.
pub struct ShadowMerge {
    /// The shadow's colour in the merge's colour space.
    pub color: Color,
    /// The inner layer's passes: the source into linearRGB, or none.
    pub to_merge_space: Vec<ImageFilter>,
}

pub fn shadow_merge(shadow: &ShadowChain) -> ShadowMerge {
    match shadow.linear_color {
        Some(color) => ShadowMerge {
            color,
            to_merge_space: vec![color_space_pass(true)],
        },
        None => ShadowMerge {
            color: shadow.color,
            to_merge_space: Vec::new(),
        },
    }
}

/// A blur followed by `feBlend in=<the blur> in2=SourceGraphic|SourceAlpha`: the blurred group blended over itself
/// (or its silhouette).
pub struct BlurBlend {
    pub mode: BlendMode,
    pub alpha_only: bool,
    pub linear: bool,
}

pub fn blur_blend(filters: &Filters) -> Option<BlurBlend> {
    let [f] = filters else { return None };
    let [blur, blend] = f.nodes() else { return None };
    let (Kind::GaussianBlur(_), Kind::Blend(k)) = (&blur.primitive, &blend.primitive) else {
        return None;
    };
    if !matches!(blur.inputs.as_slice(), [Input::SourceGraphic]) {
        return None;
    }
    let alpha_only = match blend.inputs.as_slice() {
        [Input::Result(0), Input::SourceGraphic] => false,
        [Input::Result(0), Input::SourceAlpha] => true,
        _ => return None,
    };
    Some(BlurBlend {
        mode: fe_blend_mode(k.mode),
        alpha_only,
        linear: blend.color_interpolation == ColorInterpolation::LinearRgb,
    })
}

pub fn blend_mode(mode: usvg::BlendMode) -> BlendMode {
    use usvg::BlendMode as M;
    match mode {
        M::Normal => BlendMode::Normal,
        M::Multiply => BlendMode::Multiply,
        M::Screen => BlendMode::Screen,
        M::Overlay => BlendMode::Overlay,
        M::Darken => BlendMode::Darken,
        M::Lighten => BlendMode::Lighten,
        M::ColorDodge => BlendMode::ColorDodge,
        M::ColorBurn => BlendMode::ColorBurn,
        M::HardLight => BlendMode::HardLight,
        M::SoftLight => BlendMode::SoftLight,
        M::Difference => BlendMode::Difference,
        M::Exclusion => BlendMode::Exclusion,
        M::Hue => BlendMode::Hue,
        M::Saturation => BlendMode::Saturation,
        M::Color => BlendMode::Color,
        M::Luminosity => BlendMode::Luminosity,
        M::PlusLighter => BlendMode::PlusLighter,
    }
}

/// An `feBlend` mode.
pub fn fe_blend_mode(mode: ft::BlendMode) -> BlendMode {
    use ft::BlendMode as M;
    match mode {
        M::Normal => BlendMode::Normal,
        M::Multiply => BlendMode::Multiply,
        M::Screen => BlendMode::Screen,
        M::Overlay => BlendMode::Overlay,
        M::Darken => BlendMode::Darken,
        M::Lighten => BlendMode::Lighten,
        M::ColorDodge => BlendMode::ColorDodge,
        M::ColorBurn => BlendMode::ColorBurn,
        M::HardLight => BlendMode::HardLight,
        M::SoftLight => BlendMode::SoftLight,
        M::Difference => BlendMode::Difference,
        M::Exclusion => BlendMode::Exclusion,
        M::Hue => BlendMode::Hue,
        M::Saturation => BlendMode::Saturation,
        M::Color => BlendMode::Color,
        M::Luminosity => BlendMode::Luminosity,
    }
}

/// The separable modes whose blend function is symmetric in its inputs.
fn blend_commutes(mode: ft::BlendMode) -> bool {
    use ft::BlendMode as M;
    matches!(
        mode,
        M::Multiply | M::Screen | M::Darken | M::Lighten | M::Difference | M::Exclusion
    )
}

/// An `feTurbulence` (or `feFlood`) chain this backend runs as a whole into an image of its own.
pub struct NoisePlan {
    pub chain: Vec<ImageFilter>,
    /// Device-pixel size of the noise image.
    pub size: (f32, f32),
    /// That image's rect in the group's user space, so it is drawn through the same transform as the group's paths:
    /// a layer shifts device space to its own origin, so device coordinates are not stable.
    pub user_rect: (f32, f32, f32, f32),
    pub abs_transform: Transform2D,
    /// The canvas transform to draw the source's nodes under so they land on the noise image's pixels.
    pub stencil_transform: Transform2D,
    /// The result is stencilled by the source (`feComposite operator="in" in2=Source*`) rather than replacing it.
    pub stencil: bool,
    /// The chain starts with `feFlood`: the image is filled with this colour (already in the blend's colour space)
    /// over the primitive's subregion, and `chain` is empty.
    pub flood: Option<Color>,
    pub blend: Option<BlendPlan>,
}

/// The chain ends in `feBlend` (or `feComposite operator="lighter"`) between the noise and the source graphic.
#[derive(Clone, Copy)]
pub struct BlendPlan {
    pub mode: BlendMode,
    pub linear: bool,
    /// The noise's rect in root device space, for the layer's blend pass.
    pub root_rect: (f32, f32, f32, f32),
    /// `feComposite operator="in" in2=Source*` stencilled the noise before the blend.
    pub stencilled: bool,
    /// The noise is `in` and the source graphic `in2` of a mode where the order matters: the noise is the layer's
    /// content and the group's precaptured source its backdrop.
    pub swapped: bool,
}

/// Translates a group's filter into a NoisePlan when it is
/// `feTurbulence|feFlood -> (feColorMatrix | feComponentTransfer)* [-> feComposite in Source*] [-> feBlend]`. The
/// chain runs in the primitives' color-interpolation-filters space and ends with the transfer back to sRGB, as a
/// browser's does. `canvas_transform` is the canvas's current transform, `root` the scene root's.
pub fn turbulence_plan(
    canvas_transform: Transform2D,
    root: Transform2D,
    frame: (u32, u32),
    group: &usvg::Group,
    filters: &Filters,
) -> Option<NoisePlan> {
    let [f] = filters else { return None };
    let prims = f.nodes();
    let (turbulence, flood) = match &prims.first()?.primitive {
        Kind::Turbulence(t) => (Some(t), None),
        Kind::Flood(fl) => (None, Some(fl)),
        _ => return None,
    };

    // The region in device pixels, clamped to the frame, and the transform that maps the group's user space (where
    // the noise lives) onto that image's pixels. A noise chain fills the filter region, a flood its own subregion.
    let abs = ts_to_t2d(group.abs_transform());
    let mut device = canvas_transform;
    device.premultiply(&abs);
    let r = if flood.is_some() {
        user_rect(f.subregions()[0])?
    } else {
        f.rect()
    };
    let corners = [
        (r.x(), r.y()),
        (r.right(), r.y()),
        (r.x(), r.bottom()),
        (r.right(), r.bottom()),
    ]
    .map(|(x, y)| device.transform_point(x, y));
    // Inside a layer the canvas transform carries the store's shift: a store that starts above or left of the frame
    // (an ancestor's blur or shadow reach) puts the frame's corner at that shift, not at the origin. The store
    // reaches about as far past the far sides, so the far clamp moves out by twice the shift.
    let (shift_x, shift_y) = {
        let mut root = root;
        root.premultiply(&abs);
        let (root_x, root_y) = root.transform_point(r.x(), r.y());
        (corners[0].0 - root_x, corners[0].1 - root_y)
    };
    let x0 = corners
        .iter()
        .map(|c| c.0)
        .fold(f32::INFINITY, f32::min)
        .floor()
        .max(0.0);
    let y0 = corners
        .iter()
        .map(|c| c.1)
        .fold(f32::INFINITY, f32::min)
        .floor()
        .max(0.0);
    let x1 = corners
        .iter()
        .map(|c| c.0)
        .fold(f32::NEG_INFINITY, f32::max)
        .ceil()
        .min(frame.0 as f32 + (2.0 * shift_x).max(0.0).ceil());
    let y1 = corners
        .iter()
        .map(|c| c.1)
        .fold(f32::NEG_INFINITY, f32::max)
        .ceil()
        .min(frame.1 as f32 + (2.0 * shift_y).max(0.0).ceil());
    if !(x1 > x0 && y1 > y0) {
        return None;
    }
    let mut noise_transform = Transform2D::translation(-x0, -y0);
    noise_transform.premultiply(&device);
    let mut stencil_transform = Transform2D::translation(-x0, -y0);
    stencil_transform.premultiply(&canvas_transform);
    // The pixel rect back in user space, so the image lands 1:1 on the pixels it was made for.
    let inverse = device.inverse();
    let (ux0, uy0) = inverse.transform_point(x0, y0);
    let (ux1, uy1) = inverse.transform_point(x1, y1);
    let user_rect = (ux0.min(ux1), uy0.min(uy1), (ux1 - ux0).abs(), (uy1 - uy0).abs());
    let root_rect = || {
        let mut root = root;
        root.premultiply(&abs);
        let (rx0, ry0) = root.transform_point(ux0.min(ux1), uy0.min(uy1));
        let (rx1, ry1) = root.transform_point(ux0.max(ux1), uy0.max(uy1));
        (rx0.min(rx1), ry0.min(ry1), (rx1 - rx0).abs(), (ry1 - ry0).abs())
    };

    let mut chain = match turbulence {
        Some(t) => vec![ImageFilter::Turbulence {
            base_frequency: [t.base_frequency_x, t.base_frequency_y],
            num_octaves: t.num_octaves.max(0) as u32,
            // The spec's seed is a number; the noise takes its integer part, as usvg 0.49 did.
            seed: t.seed.trunc() as i32,
            stitch_tiles: t.stitch_tiles,
            kind: match t.kind {
                ft::TurbulenceType::FractalNoise => TurbulenceKind::FractalNoise,
                ft::TurbulenceType::Turbulence => TurbulenceKind::Turbulence,
            },
            transform: noise_transform,
        }],
        None => Vec::new(),
    };
    let mut interpolation = prims[0].color_interpolation;
    let mut stencil = false;
    let mut blend: Option<BlendPlan> = None;
    for (i, p) in prims.iter().enumerate().skip(1) {
        let previous = i - 1;
        let last = i == prims.len() - 1;
        let from_previous = |input: &Input| matches!(input, Input::Result(r) if *r == previous);
        let input = |n: usize| p.inputs.get(n).copied().unwrap_or(Input::SourceGraphic);
        // The noise and the source graphic, in either order.
        let with_source = |a: &Input, b: &Input| {
            (from_previous(a) && matches!(b, Input::SourceGraphic))
                || (matches!(a, Input::SourceGraphic) && from_previous(b))
        };
        match &p.primitive {
            Kind::ColorMatrix(cm) if from_previous(&input(0)) => {
                chain.push(color_matrix(cm)?);
                interpolation = p.color_interpolation;
            }
            // `feComposite in` against the source stencils the noise by the source's alpha: last, the plan draws
            // the noise SourceIn; before a blend, the source is drawn into the noise DestinationIn first.
            Kind::Composite(c)
                if (last || matches!(prims[i + 1].primitive, Kind::Blend(_)))
                    && matches!(c.operator, CompositeOperator::In)
                    && from_previous(&input(0))
                    && matches!(input(1), Input::SourceGraphic | Input::SourceAlpha) =>
            {
                stencil = true;
            }
            // An `feComponentTransfer` of affine functions is one colour matrix.
            Kind::ComponentTransfer(ct) if from_previous(&input(0)) => {
                chain.push(affine_transfer_matrix(ct)?);
                interpolation = p.color_interpolation;
            }
            // `feBlend` of the noise with the source graphic, last. For a mode where the order matters and the
            // noise is `in`, the noise becomes the layer's content (`swapped`).
            Kind::Blend(b) if last && with_source(&input(0), &input(1)) => {
                blend = Some(BlendPlan {
                    mode: fe_blend_mode(b.mode),
                    linear: p.color_interpolation == ColorInterpolation::LinearRgb,
                    root_rect: root_rect(),
                    stencilled: stencil,
                    swapped: from_previous(&input(0)) && !blend_commutes(b.mode),
                });
                stencil = false;
            }
            // `feComposite operator="lighter"` with the source graphic, last: the clamped sum of premultiplied
            // colour and alpha, which is the blend mode plus-lighter (and commutes).
            Kind::Composite(c)
                if last && matches!(c.operator, CompositeOperator::Lighter) && with_source(&input(0), &input(1)) =>
            {
                blend = Some(BlendPlan {
                    mode: BlendMode::PlusLighter,
                    linear: p.color_interpolation == ColorInterpolation::LinearRgb,
                    root_rect: root_rect(),
                    stencilled: stencil,
                    swapped: false,
                });
                stencil = false;
            }
            _ => return None,
        }
    }
    // The noise stays in the blend's space when a blend follows; the layer's chain converts the source into that
    // space and back.
    if turbulence.is_some() && interpolation == ColorInterpolation::LinearRgb && !blend.is_some_and(|b| b.linear) {
        chain.push(ImageFilter::LinearRgbToSrgb);
    }
    // A flood alone replaces the source; blended, it is authored in sRGB and read in the blend's space.
    let flood = flood.map(|fl| {
        let linear = blend.is_some_and(|b| b.linear);
        let c = fl.color;
        let channel = |x: f32| {
            if linear {
                srgb_to_linear(x)
            } else {
                x
            }
        };
        let mut color = Color::rgbf(channel(c.r), channel(c.g), channel(c.b));
        color.set_alphaf(c.a * fl.opacity);
        color
    });
    Some(NoisePlan {
        chain,
        size: (x1 - x0, y1 - y0),
        user_rect,
        abs_transform: abs,
        stencil_transform,
        stencil,
        flood,
        blend,
    })
}

/// A filtra rect as a usvg one; `None` when it is empty.
fn user_rect(r: ft::Rect) -> Option<usvg::NonZeroRect> {
    usvg::NonZeroRect::from_xywh(r.x, r.y, r.width, r.height)
}

/// A primitive's element name, with a composite's operator.
fn primitive_name(primitive: &Kind<usvg::Group>) -> &'static str {
    match primitive {
        Kind::Blend(_) => "feBlend",
        Kind::ColorMatrix(_) => "feColorMatrix",
        Kind::ComponentTransfer(_) => "feComponentTransfer",
        Kind::Composite(c) => match c.operator {
            CompositeOperator::Arithmetic { .. } => "feComposite arithmetic",
            _ => "feComposite",
        },
        Kind::ConvolveMatrix(_) => "feConvolveMatrix",
        Kind::DiffuseLighting(_) => "feDiffuseLighting",
        Kind::DisplacementMap(_) => "feDisplacementMap",
        Kind::DropShadow(_) => "feDropShadow",
        Kind::Flood(_) => "feFlood",
        Kind::GaussianBlur(_) => "feGaussianBlur",
        Kind::Image(_) => "feImage",
        Kind::Merge(_) => "feMerge",
        Kind::Morphology(_) => "feMorphology",
        Kind::Offset(_) => "feOffset",
        Kind::SpecularLighting(_) => "feSpecularLighting",
        Kind::Tile(_) => "feTile",
        Kind::Turbulence(_) => "feTurbulence",
    }
}

/// The filters' primitives with their inputs, for the filter log: `feOffset(SourceAlpha) feComposite(1 0) ...`.
pub fn describe(filters: &Filters) -> String {
    let input = |input: &Input| match input {
        Input::SourceGraphic => "SourceGraphic".to_string(),
        Input::SourceAlpha => "SourceAlpha".to_string(),
        Input::Result(index) => index.to_string(),
    };
    let chains: Vec<String> = filters
        .iter()
        .map(|f| {
            let nodes: Vec<String> = f
                .nodes()
                .iter()
                .map(|node| {
                    let inputs: Vec<String> = node.inputs.iter().map(input).collect();
                    format!("{}({})", primitive_name(&node.primitive), inputs.join(" "))
                })
                .collect();
            nodes.join(" ")
        })
        .collect();
    chains.join(" | ")
}

/// One pass of a [`GraphChain`].
#[derive(Clone, Copy)]
pub enum GraphPass {
    Filter(ImageFilter),
    /// `feBlend` of the chain's image over a flood: the colour, in the blend's colour space, and its region in root
    /// device pixels.
    BlendFlood {
        mode: BlendMode,
        color: Color,
        region: [f32; 4],
    },
    /// `feBlend` of the chain's image over the source graphic, precaptured in the blend's colour space.
    BlendSource {
        mode: BlendMode,
        linear: bool,
    },
    /// `feComposite` of the chain's image with an `feImage`: the primitive's place in the filter, the pixels its
    /// picture covers in root device space, and whether the composite runs in linearRGB. The picture is
    /// precaptured (see [`GraphChain::images`]).
    CompositeImage {
        operator: femtovg::CompositeOperator,
        other_first: bool,
        node: usize,
        region: [u32; 4],
        linear: bool,
    },
}

/// A filter whose primitives read results other than the one before them, as one chain of layer passes (see
/// [`graph_chain`]), back in sRGB at its end.
pub struct GraphChain {
    pub passes: Vec<GraphPass>,
}

impl GraphChain {
    /// Whether a pass blends with the precaptured source graphic, and in linearRGB.
    pub fn blend_source(&self) -> Option<bool> {
        self.passes.iter().find_map(|pass| match pass {
            GraphPass::BlendSource { linear, .. } => Some(*linear),
            _ => None,
        })
    }

    /// The `feImage` pictures the passes read: each primitive's place in the filter, its pixels in root device
    /// space, and whether it is read in linearRGB.
    pub fn images(&self) -> impl Iterator<Item = (usize, [u32; 4], bool)> + '_ {
        self.passes.iter().filter_map(|pass| match pass {
            GraphPass::CompositeImage {
                node, region, linear, ..
            } => Some((*node, *region, *linear)),
            _ => None,
        })
    }
}

/// The picture of the filter's `feImage` at `node`: the subtree usvg made of it, and the transform that places it
/// in the user space of `group` (its primitive subregion's corner).
pub fn fe_image(filters: &Filters, node: usize) -> Option<(&usvg::Group, usvg::Transform)> {
    let [f] = filters else { return None };
    let Kind::Image(root) = &f.nodes().get(node)?.primitive else {
        return None;
    };
    let subregion = f.subregions()[node];
    Some((root, usvg::Transform::from_translate(subregion.x, subregion.y)))
}

/// What a primitive's result is while a filter graph is laid out as one chain.
#[derive(Clone, Copy, PartialEq)]
enum Value {
    /// The source graphic.
    Source,
    /// The source's alpha times a gain, clamped, with no colour.
    Alpha(f32),
    /// A flood: its colour (sRGB, not premultiplied) and its region in root device pixels.
    Flood(Color, [f32; 4]),
    /// The image the chain held after its pass of this number. Only the newest can be read.
    Chain(u32),
    /// An `feImage`: the primitive's place in the filter and the whole pixels its subregion touches, in root
    /// device space (x, y, width, height).
    Image(usize, [u32; 4]),
}

/// The second operation a two-input primitive runs as.
#[derive(Clone, Copy)]
enum Combine {
    Composite(femtovg::CompositeOperator),
    Blend(ft::BlendMode),
}

struct Graph<'a> {
    group: &'a usvg::Group,
    filter: &'a Filter,
    root: Transform2D,
    passes: Vec<GraphPass>,
    /// The number of the value the chain's image holds; `None` while it is still the source graphic.
    holds: Option<u32>,
    count: u32,
    /// The image is in linearRGB.
    linear: bool,
    /// The image has no colour (it derives from the source's alpha), so it is the same in either colour space.
    colorless: bool,
}

impl Graph<'_> {
    fn push(&mut self, filter: ImageFilter) {
        self.passes.push(GraphPass::Filter(filter));
    }

    fn running(&self, value: Value) -> bool {
        match value {
            Value::Source => self.holds.is_none(),
            Value::Chain(n) => self.holds == Some(n),
            Value::Alpha(_) | Value::Flood(..) | Value::Image(..) => false,
        }
    }

    /// Takes the image into the colour space of the primitive about to read it.
    fn enter_space(&mut self, linear: bool) {
        if self.linear != linear {
            if !self.colorless {
                self.push(color_space_pass(linear));
            }
            self.linear = linear;
        }
    }

    /// A flood's colour in a colour space.
    fn flood_color(color: Color, linear: bool) -> Color {
        if linear {
            linear_rgb(color)
        } else {
            color
        }
    }

    fn as_input(value: Value, linear: bool) -> Option<CompositeInput> {
        match value {
            Value::Source => Some(CompositeInput::Source { to_linear_rgb: linear }),
            Value::Alpha(gain) => Some(CompositeInput::SourceAlpha { gain }),
            Value::Flood(color, region) => Some(CompositeInput::Flood {
                color: Self::flood_color(color, linear),
                region: Some(region),
            }),
            Value::Chain(_) | Value::Image(..) => None,
        }
    }

    /// A composite pass of the chain's image with `other`.
    fn composite(
        &mut self,
        operator: femtovg::CompositeOperator,
        other: Value,
        other_first: bool,
        linear: bool,
    ) -> Option<()> {
        match other {
            Value::Image(node, region) => self.passes.push(GraphPass::CompositeImage {
                operator,
                other_first,
                node,
                region,
                linear,
            }),
            other => self.push(ImageFilter::Composite {
                operator,
                other: Self::as_input(other, linear)?,
                other_first,
            }),
        }
        Some(())
    }

    /// Makes `value` the chain's image, in the given colour space: where it is not already, the image is replaced
    /// by it with a composite that keeps only its second input.
    fn materialize(&mut self, value: Value, linear: bool) -> Option<()> {
        if self.running(value) {
            self.enter_space(linear);
            return Some(());
        }
        match value {
            // From the untouched source its alpha is one matrix, which a blur after it takes into its own draw.
            Value::Alpha(gain) if self.holds.is_none() => {
                let mut matrix = [0.0f32; 20];
                matrix[18] = gain;
                self.push(ImageFilter::ColorMatrix { matrix });
            }
            Value::Chain(_) => return None,
            _ => self.composite(
                femtovg::CompositeOperator::Arithmetic {
                    k1: 0.0,
                    k2: 0.0,
                    k3: 1.0,
                    k4: 0.0,
                },
                value,
                false,
                linear,
            )?,
        }
        self.linear = linear;
        self.colorless = matches!(value, Value::Alpha(_));
        // Not the source any more, and no primitive's result yet.
        self.holds = Some(0);
        Some(())
    }

    /// The image now holds a new result.
    fn result(&mut self) -> Value {
        self.count += 1;
        self.holds = Some(self.count);
        Value::Chain(self.count)
    }

    /// Whether a primitive's subregion takes nothing from the filter region.
    fn covers_region(&self, subregion: ft::Rect) -> bool {
        let ts = self.group.abs_transform();
        let (Some(region), Some(sub)) = (
            self.filter.rect().transform(ts),
            user_rect(subregion).and_then(|r| r.transform(ts)),
        ) else {
            return false;
        };
        const EPSILON: f32 = 1e-3;
        sub.x() <= region.x() + EPSILON
            && sub.y() <= region.y() + EPSILON
            && sub.right() >= region.right() - EPSILON
            && sub.bottom() >= region.bottom() - EPSILON
    }

    fn crop(&mut self, subregion: ft::Rect) {
        if let Some([x, y, width, height]) = graph_region(self.group, self.filter, subregion, self.root) {
            self.push(ImageFilter::Crop { x, y, width, height });
        }
    }

    /// A primitive that leaves its input as it is: the same value where its subregion crops nothing, else the
    /// input cropped.
    fn pass_through(&mut self, value: Value, subregion: ft::Rect, linear: bool) -> Option<Value> {
        if self.covers_region(subregion) {
            return Some(value);
        }
        self.materialize(value, linear)?;
        self.crop(subregion);
        Some(self.result())
    }

    /// A one-input primitive's pass over `value`.
    fn unary(&mut self, value: Value, pass: ImageFilter, subregion: ft::Rect, linear: bool) -> Option<Value> {
        self.materialize(value, linear)?;
        // A matrix that leaves colour alone keeps a colourless image colourless.
        if let ImageFilter::ColorMatrix { matrix } = pass {
            self.colorless &= matrix[..15].iter().all(|v| *v == 0.0);
        }
        self.push(pass);
        self.crop(subregion);
        Some(self.result())
    }

    /// A two-input primitive: `first` is its `in`.
    fn binary(
        &mut self,
        combine: Combine,
        first: Value,
        second: Value,
        subregion: ft::Rect,
        linear: bool,
    ) -> Option<Value> {
        use femtovg::CompositeOperator as Op;
        let combine = match combine {
            Combine::Blend(ft::BlendMode::Normal) => Combine::Composite(Op::Over),
            other => other,
        };
        // Over, a blend, lighter and xor leave the other input as it is where one is fully transparent.
        let transparent = |value: Value| matches!(value, Value::Flood(color, _) if color.a <= 0.0);
        if matches!(
            combine,
            Combine::Blend(_) | Combine::Composite(Op::Over | Op::Lighter | Op::Xor)
        ) {
            if transparent(second) {
                return self.pass_through(first, subregion, linear);
            }
            if transparent(first) {
                return self.pass_through(second, subregion, linear);
            }
        }
        // The image is one input and the other rides the pass; when it is neither, it becomes the second.
        let (other, other_first) = if self.running(first) {
            (second, false)
        } else if self.running(second) {
            (first, true)
        } else {
            self.materialize(second, linear)?;
            (first, true)
        };
        self.enter_space(linear);
        match combine {
            Combine::Composite(operator) => {
                self.composite(operator, other, other_first, linear)?;
                self.colorless &= matches!(other, Value::Alpha(_));
            }
            Combine::Blend(mode) => {
                // The blend pass has the image on top: with it below, the mode must not care.
                if other_first && !blend_commutes(mode) {
                    return None;
                }
                let mode = fe_blend_mode(mode);
                self.passes.push(match other {
                    Value::Flood(color, region) => GraphPass::BlendFlood {
                        mode,
                        color: Self::flood_color(color, linear),
                        region,
                    },
                    Value::Source => GraphPass::BlendSource { mode, linear },
                    Value::Alpha(_) | Value::Chain(_) | Value::Image(..) => return None,
                });
                self.colorless = false;
            }
        }
        self.crop(subregion);
        Some(self.result())
    }
}

/// A filter whose primitives read the source graphic, its alpha, a flood or an `feImage` beside the result before them - an
/// inner shadow's `feComposite operator="arithmetic"` against the source's alpha, a flood composited or blended
/// with the chain, a final merge with the source - as one chain of passes: the chain holds one image, and a
/// two-input primitive runs as a composite (or blend) of that image with the other input, which the pass reads
/// from the layer's capture or carries as a colour. `None` when a primitive needs an earlier result the chain no
/// longer holds, or is not mapped.
pub fn graph_chain(group: &usvg::Group, filters: &Filters, scale: f32, root: Transform2D) -> Option<GraphChain> {
    let [f] = filters else { return None };
    let space = FilterSpace::of(group, scale);
    let subregions = f.subregions();
    let mut graph = Graph {
        group,
        filter: f,
        root,
        passes: Vec::new(),
        holds: None,
        count: 0,
        linear: false,
        colorless: false,
    };
    let mut values: Vec<Value> = Vec::with_capacity(f.nodes().len());
    for (index, prim) in f.nodes().iter().enumerate() {
        let input = |i: usize| match prim.inputs.get(i) {
            Some(Input::SourceGraphic) | None => Some(Value::Source),
            Some(Input::SourceAlpha) => Some(Value::Alpha(1.0)),
            Some(Input::Result(r)) => values.get(*r).copied(),
        };
        let linear = prim.color_interpolation == ColorInterpolation::LinearRgb;
        let subregion = subregions[index];
        let value = match &prim.primitive {
            Kind::Flood(flood) => {
                let color = flood_color(flood.color, flood.opacity);
                // A flood's region is a rect of device pixels: under a rotation or a skew, where it is not, a
                // flood that shows is not mapped.
                if color.a > 0.0 && !space.keeps_rects() {
                    return None;
                }
                Value::Flood(color, graph_region(group, f, subregion, root)?)
            }
            Kind::Image(_) => {
                // As a flood's, its subregion is a rect of device pixels.
                if !space.keeps_rects() {
                    return None;
                }
                let [x, y, width, height] = graph_region(group, f, subregion, root)?;
                let (x0, y0) = (x.floor().max(0.0), y.floor().max(0.0));
                let (x1, y1) = ((x + width).ceil(), (y + height).ceil());
                if x1 > x0 && y1 > y0 {
                    Value::Image(index, [x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32])
                } else {
                    Value::Flood(Color::rgbaf(0.0, 0.0, 0.0, 0.0), [0.0; 4])
                }
            }
            Kind::GaussianBlur(b) => match gaussian_blur(b, space) {
                Some(blur) => graph.unary(input(0)?, blur, subregion, linear)?,
                None => graph.pass_through(input(0)?, subregion, linear)?,
            },
            Kind::Offset(o) => {
                let (dx, dy) = space.vector(o.dx, o.dy);
                graph.unary(input(0)?, ImageFilter::Offset { dx, dy }, subregion, linear)?
            }
            Kind::Morphology(m) if !(m.radius_x > 0.0 && m.radius_y > 0.0) => {
                graph.pass_through(input(0)?, subregion, linear)?
            }
            Kind::Morphology(m) => graph.unary(input(0)?, morphology(m, space), subregion, linear)?,
            Kind::ColorMatrix(cm) => {
                let pass = color_matrix(cm)?;
                // A matrix that only scales the source's alpha stays an input a later pass reads in place
                // (Figma's `hardAlpha`).
                match (input(0)?, pass) {
                    (Value::Alpha(gain), ImageFilter::ColorMatrix { matrix })
                        if matrix[15..18] == [0.0; 3]
                            && matrix[19] == 0.0
                            && matrix[18] >= 0.0
                            && graph.covers_region(subregion) =>
                    {
                        Value::Alpha(gain * matrix[18])
                    }
                    (value, pass) => graph.unary(value, pass, subregion, linear)?,
                }
            }
            Kind::ComponentTransfer(ct) => graph.unary(input(0)?, affine_transfer_matrix(ct)?, subregion, linear)?,
            Kind::Composite(c) => {
                use femtovg::CompositeOperator as Op;
                let operator = match c.operator {
                    CompositeOperator::Over => Op::Over,
                    CompositeOperator::In => Op::In,
                    CompositeOperator::Out => Op::Out,
                    CompositeOperator::Atop => Op::Atop,
                    CompositeOperator::Xor => Op::Xor,
                    CompositeOperator::Lighter => Op::Lighter,
                    CompositeOperator::Arithmetic { k1, k2, k3, k4 } => Op::Arithmetic { k1, k2, k3, k4 },
                };
                graph.binary(Combine::Composite(operator), input(0)?, input(1)?, subregion, linear)?
            }
            Kind::Blend(b) => graph.binary(Combine::Blend(b.mode), input(0)?, input(1)?, subregion, linear)?,
            // Each node over the ones before it.
            Kind::Merge(_) => {
                let mut below = input(0)?;
                for i in 1..prim.inputs.len() {
                    let last = i + 1 == prim.inputs.len();
                    // Only the merge's own result is cropped to its subregion.
                    let region = if last { subregion } else { ft_rect(f.rect()) };
                    below = graph.binary(
                        Combine::Composite(femtovg::CompositeOperator::Over),
                        input(i)?,
                        below,
                        region,
                        linear,
                    )?;
                }
                if prim.inputs.len() == 1 {
                    below = graph.pass_through(below, subregion, linear)?;
                }
                below
            }
            _ => return None,
        };
        values.push(value);
    }
    let last = *values.last()?;
    let space = graph.linear;
    graph.materialize(last, space)?;
    graph.enter_space(false);
    Some(GraphChain { passes: graph.passes })
}

/// A usvg rect as a filtra one.
fn ft_rect(r: usvg::NonZeroRect) -> ft::Rect {
    ft::Rect {
        x: r.x(),
        y: r.y(),
        width: r.width(),
        height: r.height(),
    }
}
