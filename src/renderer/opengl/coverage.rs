//! `CommandType::CoverageMasks` on the GPU, where the context can draw to a
//! half-float target and instance a draw (OpenGL ES 3 with
//! `EXT_color_buffer_half_float` or `EXT_color_buffer_float`, OpenGL 3.3;
//! not WebGL 2, which the renderer drives as OpenGL ES 2): every edge of a frame's masks for one image is one
//! instance adding the signed area it sweeps into the float target, and a
//! second draw folds the sums by the fill rule into the image. Elsewhere the
//! masks are rasterized on the CPU and uploaded.

use std::rc::Rc;

use glow::HasContext;
use rgb::bytemuck;

use super::{
    program::{Program, Shader},
    GlTexture,
};
use crate::{renderer::CoverageMasks, ErrorKind, FillRule};

type Gl = glow::Context;

const VERTEX: &str = "
uniform vec2 size;
in vec4 edge;
in vec4 rect;
// A mask's rule in x, or the edge's upper end, its slope dx/dy and its lower end's y.
flat out vec4 v_edge;
// The mask's corner, and 1 for an edge that runs down, -1 for one that runs up.
flat out vec3 v_corner;

void main() {
    vec2 corner = vec2(float(gl_VertexID & 1), float((gl_VertexID >> 1) & 1));
#ifdef CELLS
    vec2 texel = rect.xy + rect.zw * corner;
    v_edge = edge;
    v_corner = vec3(rect.xy, 0.0);
#else
    // A quad over the edge's rows, from the texel the edge starts in to the mask's right
    // side, kept inside the mask's rect.
    vec2 high = vec2(rect.z, min(ceil(max(edge.y, edge.w)), rect.w));
    vec2 low = min(max(floor(min(edge.xy, edge.zw)), vec2(0.0)), high);
    vec2 texel = rect.xy + mix(low, high, corner);
    // What is the same for all of an edge's texels is worked out here, four times an edge.
    bool down = edge.y < edge.w;
    vec2 upper = down ? edge.xy : edge.zw;
    vec2 lower = down ? edge.zw : edge.xy;
    v_edge = vec4(upper, (lower.x - upper.x) / (lower.y - upper.y), lower.y);
    v_corner = vec3(rect.xy, down ? 1.0 : -1.0);
#endif
    // A texture's first uploaded row is the framebuffer's first row.
    gl_Position = vec4(2.0 * texel / size - 1.0, 0.0, 1.0);
}
";

const FRAGMENT: &str = "
flat in vec4 v_edge;
flat in vec3 v_corner;
out vec4 color;

#ifdef CELLS
uniform sampler2D sums;

void main() {
    float winding = abs(texelFetch(sums, ivec2(gl_FragCoord.xy), 0).r);
    float folded = winding - 2.0 * floor(0.5 * winding);
    float even_odd = folded > 1.0 ? 2.0 - folded : folded;
    color = vec4(v_edge.x > 0.5 ? even_odd : min(winding, 1.0));
}
#else
// The integral of the share of a unit texel right of x: all of it left of the texel, none
// right of it.
float right_of(float x) {
    float inside = clamp(x, 0.0, 1.0);
    return min(x, 0.0) + inside - 0.5 * inside * inside;
}

// The edge is counted from its mask's corner, and so is every sum here: a mask comes out
// the same wherever its rect lies.
void main() {
    vec2 texel = floor(gl_FragCoord.xy) - v_corner.xy;
    vec2 upper = v_edge.xy;
    float slope = v_edge.z;
    float top = max(upper.y, texel.y);
    float bottom = min(v_edge.w, texel.y + 1.0);
    float xa = upper.x + (top - upper.y) * slope - texel.x;
    float xb = upper.x + (bottom - upper.y) * slope - texel.x;
    float lo = min(xa, xb);
    float span = abs(xb - xa);
    float share = clamp(1.0 - lo, 0.0, 1.0);
    if (span > 1e-4) {
        share = (right_of(lo + span) - right_of(lo)) / span;
    }
    // In 1024ths of a texel, which half floats add without rounding while a sum stays under
    // two, and to a 1024th up to four: a row of a mask takes dozens of edges, and a sum
    // rounded at each as it comes would be several 255ths off at its far end.
    float area = floor(max(bottom - top, 0.0) * share * 1024.0 + 0.5) / 1024.0;
    color = vec4(v_corner.z * area, 0.0, 0.0, 0.0);
}
#endif
";

/// An edge, or a mask's rect with its rule where the edge would be.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct Instance {
    edge: [f32; 4],
    rect: [u16; 4],
}

#[derive(Debug)]
struct Draw {
    program: Program,
    size: Option<<Gl as HasContext>::UniformLocation>,
}

impl Draw {
    fn new(context: &Rc<Gl>, cells: bool) -> Result<Self, ErrorKind> {
        let version = if context.version().is_embedded {
            // ES 3.00 declares samplers lowp in a fragment shader, and texelFetch returns at
            // the sampler's precision: lowp cannot hold the sums.
            "#version 300 es\nprecision highp float;\nprecision highp int;\nprecision highp sampler2D;\n"
        } else {
            "#version 330 core\n"
        };
        let define = if cells { "#define CELLS\n" } else { "" };
        let stage = |source, kind| Shader::new(context, &format!("{version}{define}{source}"), kind);
        let program = Program::new(
            context,
            &[
                stage(VERTEX, glow::VERTEX_SHADER)?,
                stage(FRAGMENT, glow::FRAGMENT_SHADER)?,
            ],
            &["edge", "rect"],
        )?;
        let size = program.uniform_location("size");
        if cells {
            program.bind();
            unsafe { context.uniform_1_i32(program.uniform_location("sums").as_ref(), 0) };
        }
        Ok(Self { program, size })
    }
}

#[derive(Debug)]
pub(super) struct CoveragePass {
    context: Rc<Gl>,
    edges: Draw,
    cells: Draw,
    vertex_array: <Gl as HasContext>::VertexArray,
    instances: <Gl as HasContext>::Buffer,
    /// The float target and the framebuffer it is attached to, as large as the largest image
    /// written so far.
    sums: <Gl as HasContext>::Texture,
    sums_framebuffer: <Gl as HasContext>::Framebuffer,
    sums_size: [i32; 2],
    /// The framebuffer the image being written is attached to.
    image_framebuffer: <Gl as HasContext>::Framebuffer,
    staged: Vec<Instance>,
}

impl CoveragePass {
    /// Fails where the context cannot build the programs or draw to a half-float texture.
    pub(super) fn new(context: &Rc<Gl>) -> Result<Self, ErrorKind> {
        let edges = Draw::new(context, false)?;
        let cells = Draw::new(context, true)?;
        let unsupported = |what: &str| ErrorKind::RenderTargetError(format!("coverage masks: {what}"));
        unsafe {
            let made = (
                context.create_vertex_array(),
                context.create_buffer(),
                context.create_texture(),
                context.create_framebuffer(),
                context.create_framebuffer(),
            );
            let (Ok(vertex_array), Ok(instances), Ok(sums), Ok(sums_framebuffer), Ok(image_framebuffer)) = made else {
                return Err(unsupported("no objects"));
            };
            let mut pass = Self {
                context: context.clone(),
                edges,
                cells,
                vertex_array,
                instances,
                sums,
                sums_framebuffer,
                sums_size: [0, 0],
                image_framebuffer,
                staged: Vec::new(),
            };
            // A target of the atlas's size tells whether the format can be drawn to at all.
            let complete = pass.size_sums([512; 2]);
            context.bind_framebuffer(glow::FRAMEBUFFER, None);
            if !complete {
                return Err(unsupported("no half-float render target"));
            }
            Ok(pass)
        }
    }

    /// Makes the float target at least `size` and leaves its framebuffer bound; false if the
    /// framebuffer is not complete.
    unsafe fn size_sums(&mut self, size: [i32; 2]) -> bool {
        let context = &self.context;
        context.bind_framebuffer(glow::FRAMEBUFFER, Some(self.sums_framebuffer));
        if self.sums_size[0] >= size[0] && self.sums_size[1] >= size[1] {
            return true;
        }
        let size = [size[0].max(self.sums_size[0]), size[1].max(self.sums_size[1])];
        context.bind_texture(glow::TEXTURE_2D, Some(self.sums));
        context.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::R16F as i32,
            size[0],
            size[1],
            0,
            glow::RED,
            glow::HALF_FLOAT,
            glow::PixelUnpackData::Slice(None),
        );
        for (parameter, value) in [
            (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
            (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            context.tex_parameter_i32(glow::TEXTURE_2D, parameter, value as i32);
        }
        context.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(self.sums),
            0,
        );
        context.bind_texture(glow::TEXTURE_2D, None);
        // The storage is replaced whether the target completes or not: after a failure the size
        // is forgotten, so the next draw allocates again rather than drawing into it.
        let complete = context.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE;
        self.sums_size = if complete { size } else { [0, 0] };
        complete
    }

    /// Writes `masks` into `image` in two draws; false, with nothing written, if the float target
    /// cannot be made that large. Leaves the blend, the viewport, the framebuffer, the program, the
    /// vertex array and texture unit 0 changed.
    pub(super) fn draw(&mut self, image: &GlTexture, masks: &CoverageMasks) -> bool {
        self.staged.clear();
        for cell in &masks.cells {
            let (start, count) = cell.edges;
            let edges = &masks.edges[start as usize..(start + count) as usize];
            self.staged
                .extend(edges.iter().map(|&edge| Instance { edge, rect: cell.rect }));
        }
        let edges = self.staged.len();
        self.staged.extend(masks.cells.iter().map(|cell| Instance {
            edge: [f32::from(u8::from(cell.fill_rule == FillRule::EvenOdd)), 0.0, 0.0, 0.0],
            rect: cell.rect,
        }));
        let size = [image.info().width() as i32, image.info().height() as i32];
        let stride = size_of::<Instance>() as i32;
        unsafe {
            if !self.size_sums(size) {
                log::info!("femtovg: coverage masks are rasterized on the CPU: the half-float target of {size:?} is incomplete");
                return false;
            }
            let context = &self.context;
            context.disable(glow::CULL_FACE);
            context.disable(glow::SCISSOR_TEST);
            context.disable(glow::STENCIL_TEST);
            context.disable(glow::DEPTH_TEST);
            context.color_mask(true, true, true, true);
            context.viewport(0, 0, size[0], size[1]);

            context.bind_vertex_array(Some(self.vertex_array));
            context.bind_buffer(glow::ARRAY_BUFFER, Some(self.instances));
            context.buffer_data_u8_slice(
                glow::ARRAY_BUFFER,
                bytemuck::cast_slice(&self.staged),
                glow::STREAM_DRAW,
            );
            // Each draw's instances start at `first`: OpenGL ES 3.0 has no base instance.
            let instances_from = |first: usize| {
                let offset = first as i32 * stride;
                context.enable_vertex_attrib_array(0);
                context.vertex_attrib_pointer_f32(0, 4, glow::FLOAT, false, stride, offset);
                context.vertex_attrib_divisor(0, 1);
                context.enable_vertex_attrib_array(1);
                context.vertex_attrib_pointer_f32(1, 4, glow::UNSIGNED_SHORT, false, stride, offset + 16);
                context.vertex_attrib_divisor(1, 1);
            };

            // The sums start from zero each time, which a tiler does without loading a texel.
            context.clear_color(0.0, 0.0, 0.0, 0.0);
            context.clear(glow::COLOR_BUFFER_BIT);
            context.enable(glow::BLEND);
            context.blend_equation(glow::FUNC_ADD);
            context.blend_func(glow::ONE, glow::ONE);
            self.edges.program.bind();
            context.uniform_2_f32(self.edges.size.as_ref(), size[0] as f32, size[1] as f32);
            instances_from(0);
            context.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, edges as i32);

            // The image keeps the masks it has: only the new ones' rects are drawn.
            context.bind_framebuffer(glow::FRAMEBUFFER, Some(self.image_framebuffer));
            context.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(image.id()),
                0,
            );
            context.disable(glow::BLEND);
            context.active_texture(glow::TEXTURE0);
            context.bind_texture(glow::TEXTURE_2D, Some(self.sums));
            self.cells.program.bind();
            context.uniform_2_f32(self.cells.size.as_ref(), size[0] as f32, size[1] as f32);
            instances_from(edges);
            context.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, (self.staged.len() - edges) as i32);

            // The image must not stay attached: it may be deleted, or sampled while bound.
            context.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, None, 0);
            context.bind_texture(glow::TEXTURE_2D, None);
            context.bind_vertex_array(None);
        }
        true
    }
}

impl Drop for CoveragePass {
    fn drop(&mut self) {
        unsafe {
            self.context.delete_vertex_array(self.vertex_array);
            self.context.delete_buffer(self.instances);
            self.context.delete_texture(self.sums);
            self.context.delete_framebuffer(self.sums_framebuffer);
            self.context.delete_framebuffer(self.image_framebuffer);
        }
    }
}
