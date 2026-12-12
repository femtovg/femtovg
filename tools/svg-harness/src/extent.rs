//! Where a subtree paints: the device rect a layer's content stays within, which the layer is told so that its store
//! spans the group rather than the group's clip (a filter region as large as the canvas).

use femtovg::{LayerEffects, Transform2D};
use usvg::filtra_types::{ColorMatrix, CompositeOperator, Primitive as Kind, TransferFunction};

use crate::{
    filters::{device_bounds, FilterSpace, Filters},
    scene::{Canvas, Painter},
    text::TextMode,
};

/// Where drawing lands, in the device pixels of the current target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Extent {
    Nothing,
    /// x0, y0, x1, y1.
    Within(f32, f32, f32, f32),
    /// Not known, or not bounded by the content: a filter that paints its whole region.
    Anywhere,
}

impl Extent {
    fn union(self, other: Self) -> Self {
        match (self, other) {
            (Self::Anywhere, _) | (_, Self::Anywhere) => Self::Anywhere,
            (Self::Nothing, e) | (e, Self::Nothing) => e,
            (Self::Within(ax0, ay0, ax1, ay1), Self::Within(bx0, by0, bx1, by1)) => {
                Self::Within(ax0.min(bx0), ay0.min(by0), ax1.max(bx1), ay1.max(by1))
            }
        }
    }

    /// Grown by `spread` device pixels per axis on every side.
    pub fn grown(self, [x, y]: [f32; 2]) -> Self {
        match self {
            Self::Within(x0, y0, x1, y1) => Self::Within(x0 - x, y0 - y, x1 + x, y1 + y),
            other => other,
        }
    }

    /// Cut to the rect `(x0, y0, x1, y1)`; `Anywhere` becomes the rect.
    fn within(self, (bx0, by0, bx1, by1): (f32, f32, f32, f32)) -> Self {
        match self {
            Self::Nothing => Self::Nothing,
            Self::Anywhere => Self::Within(bx0, by0, bx1, by1),
            Self::Within(x0, y0, x1, y1) => {
                let (x0, y0, x1, y1) = (x0.max(bx0), y0.max(by0), x1.min(bx1), y1.min(by1));
                if x1 > x0 && y1 > y0 {
                    Self::Within(x0, y0, x1, y1)
                } else {
                    Self::Nothing
                }
            }
        }
    }

    /// The extent as a layer's content bounds: a rect under the canvas's current transform, as the layer takes them.
    /// Take them before any other layer is begun: a layer shifts the device space its content is drawn in, while
    /// the rect under the transform stays put.
    pub fn bounds(self, canvas: &Canvas) -> Bounds {
        let (x0, y0, x1, y1) = match self {
            Self::Anywhere => return Bounds(None),
            Self::Nothing => (0.0, 0.0, 0.0, 0.0),
            Self::Within(x0, y0, x1, y1) => (x0, y0, x1, y1),
        };
        let to_user = canvas.transform().inverse();
        let corners = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| to_user.transform_point(x, y));
        let min = |pick: fn(&(f32, f32)) -> f32| corners.iter().map(pick).fold(f32::INFINITY, f32::min);
        let max = |pick: fn(&(f32, f32)) -> f32| corners.iter().map(pick).fold(f32::NEG_INFINITY, f32::max);
        let (ux0, uy0, ux1, uy1) = (min(|c| c.0), min(|c| c.1), max(|c| c.0), max(|c| c.1));
        Bounds(Some([ux0, uy0, ux1 - ux0, uy1 - uy0]))
    }
}

/// A layer's content bounds under the transform current when they were taken; `None` when not known.
#[derive(Clone, Copy, Debug)]
pub struct Bounds(Option<[f32; 4]>);

impl Bounds {
    /// `fx` promising them.
    pub fn bound(self, fx: LayerEffects) -> LayerEffects {
        match self.0 {
            Some([x, y, w, h]) => fx.with_content_bounds(x, y, w, h),
            None => fx,
        }
    }
}

/// How far a filter's result reaches beyond its source graphic, in device pixels per axis, summed over its
/// primitives: three deviations of a blur and two pixels for its fringe, a morphology's radius, an offset's shift.
/// `None` when a primitive paints where its inputs are transparent (a flood, noise, an image, lighting, a transfer or
/// matrix that adds to alpha), or reaches in a way not followed here: the result then fills the filter region.
pub fn spread(group: &usvg::Group, filters: &Filters, scale: f32) -> Option<[f32; 2]> {
    let space = FilterSpace::of(group, scale);
    let mut reach = [0.0f32; 2];
    let blur = |sigma_x: f32, sigma_y: f32, reach: &mut [f32; 2]| {
        let (x, y) = space.deviations(sigma_x.max(0.0), sigma_y.max(0.0));
        reach[0] += (3.0 * x).ceil() + 2.0;
        reach[1] += (3.0 * y).ceil() + 2.0;
    };
    let shift = |dx: f32, dy: f32, reach: &mut [f32; 2]| {
        let (x, y) = space.vector(dx, dy);
        reach[0] += x.abs().ceil() + 1.0;
        reach[1] += y.abs().ceil() + 1.0;
    };
    // A transfer function's alpha for a transparent input.
    let lifts_alpha = |f: &TransferFunction| match f {
        TransferFunction::Identity => false,
        TransferFunction::Table(values) | TransferFunction::Discrete(values) => {
            values.first().is_some_and(|v| *v > 0.0)
        }
        TransferFunction::Linear { intercept, .. } => *intercept > 0.0,
        TransferFunction::Gamma { offset, .. } => *offset > 0.0,
    };
    for prim in filters.iter().flat_map(|f| f.nodes()) {
        match &prim.primitive {
            Kind::GaussianBlur(b) => blur(b.std_dev_x, b.std_dev_y, &mut reach),
            Kind::DropShadow(s) => {
                blur(s.std_dev_x, s.std_dev_y, &mut reach);
                shift(s.dx, s.dy, &mut reach);
            }
            Kind::Offset(o) => shift(o.dx, o.dy, &mut reach),
            Kind::Morphology(m) => {
                let (x, y) = space.radii(m.radius_x.max(0.0), m.radius_y.max(0.0));
                reach[0] += x.ceil() + 1.0;
                reach[1] += y.ceil() + 1.0;
            }
            Kind::ColorMatrix(ColorMatrix::Matrix(m)) if m[19] <= 0.0 => {}
            Kind::ColorMatrix(ColorMatrix::Saturate(_) | ColorMatrix::HueRotate(_) | ColorMatrix::LuminanceToAlpha) => {
            }
            Kind::ComponentTransfer(t) if !lifts_alpha(&t.alpha) => {}
            Kind::Blend(_) | Kind::Merge(_) => {}
            Kind::Composite(c) if !matches!(c.operator, CompositeOperator::Arithmetic { k4, .. } if k4 > 0.0) => {}
            Kind::Flood(f) if f.color.a * f.opacity <= 0.0 => {}
            _ => return None,
        }
    }
    reach.iter().all(|r| r.is_finite()).then_some(reach)
}

impl Painter {
    /// Where `nodes` paint under the canvas's current transform, which is what their absolute transforms are
    /// applied on top of (see `set_node_transform`).
    pub(crate) fn extent(&self, canvas: &Canvas, nodes: &[usvg::Node]) -> Extent {
        self.extent_under(&canvas.transform(), nodes)
    }

    fn extent_under(&self, device: &Transform2D, nodes: &[usvg::Node]) -> Extent {
        // An antialiased edge covers part of the next pixel out.
        let rect = |r: usvg::Rect| match r.transform(self.abs_base) {
            Some(r) => {
                let (x0, y0, x1, y1) = device_bounds(device, r);
                Extent::Within(x0 - 1.0, y0 - 1.0, x1 + 1.0, y1 + 1.0)
            }
            None => Extent::Anywhere,
        };
        nodes.iter().fold(Extent::Nothing, |extent, node| {
            if extent == Extent::Anywhere {
                return extent;
            }
            extent.union(match node {
                usvg::Node::Group(group) => self.group_extent(device, group),
                usvg::Node::Path(path) if !path.is_visible() => Extent::Nothing,
                usvg::Node::Path(path) => path.abs_stroke_bounding_box().map_or(Extent::Nothing, rect),
                usvg::Node::Image(image) => match image.kind() {
                    usvg::ImageKind::PNG(_) | usvg::ImageKind::JPEG(_) => rect(image.abs_bounding_box()),
                    // A nested document is drawn without its viewport's clip.
                    usvg::ImageKind::SVG(_) => Extent::Anywhere,
                    usvg::ImageKind::GIF(_) | usvg::ImageKind::WEBP(_) => Extent::Nothing,
                },
                usvg::Node::Text(_) if self.opts.without.text => Extent::Nothing,
                // usvg's boxes are those of its own layout and outlines.
                usvg::Node::Text(text) if self.opts.text == TextMode::Outlines => {
                    rect(text.abs_stroke_bounding_box()).union(rect(text.abs_bounding_box()))
                }
                usvg::Node::Text(_) => Extent::Anywhere,
            })
        })
    }

    /// Where a group paints: its children, grown by its filter's reach within the filter region, or the region when
    /// the filter paints all of it.
    fn group_extent(&self, device: &Transform2D, group: &usvg::Group) -> Extent {
        if self.opts.without.blend && group.blend_mode() != usvg::BlendMode::Normal {
            return Extent::Nothing;
        }
        let filters = self.filters(group);
        let children = self.extent_under(device, group.children());
        if filters.is_empty() {
            return children;
        }
        let painted = match spread(group, filters, self.scale) {
            Some(reach) => children.grown(reach),
            None => Extent::Anywhere,
        };
        let region = filters
            .iter()
            .filter_map(|f| f.rect().transform(group.abs_transform())?.transform(self.abs_base))
            .map(|r| device_bounds(device, r.to_rect()))
            .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)));
        match region {
            // The region's edge pixels are filled whole (see `scissor_to`).
            Some((x0, y0, x1, y1)) => painted.within((x0.floor(), y0.floor(), x1.ceil(), y1.ceil())),
            None => painted,
        }
    }
}
