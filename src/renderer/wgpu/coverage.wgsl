// Coverage masks (CommandType::CoverageMasks): each edge of an outline adds, into a float
// target, the signed area it sweeps to its right in every texel of its rows; a second draw
// folds the sum by the fill rule into the mask image. The float target holds the sums of
// several images side by side: an edge's rect is where its mask's sums are in it, and a
// cell carries where its image's sums start. See src/clip/coverage.rs for the same
// sums on the CPU.

// Sixteen bytes: WebGL 2 takes no uniform block of another size.
struct Target {
    size: vec2<f32>,
    unused: vec2<f32>,
}

@group(0) @binding(0)
var<uniform> image: Target;

@group(0) @binding(1)
var sums: texture_2d<f32>;

fn clip_position(texel: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(2.0 * texel.x / image.size.x - 1.0, 1.0 - 2.0 * texel.y / image.size.y, 0.0, 1.0);
}

struct EdgeVertex {
    @builtin(position) position: vec4<f32>,
    // The edge's upper end, its slope dx/dy and its lower end's y.
    @location(0) @interpolate(flat) line: vec4<f32>,
    // The mask's corner, and 1 for an edge that runs down, -1 for one that runs up.
    @location(1) @interpolate(flat) corner: vec3<f32>,
}

// A quad over the edge's rows, from the texel the edge starts in to the mask's right side,
// kept inside the mask's rect. The edge is counted from the rect's corner, and so is every
// sum in the fragment shader: a mask comes out the same wherever its rect lies. What is the
// same for all of an edge's texels is worked out here, four times an edge.
@vertex
fn vs_edge(
    @builtin(vertex_index) index: u32,
    @location(0) edge: vec4<f32>,
    @location(1) rect: vec4<u32>,
) -> EdgeVertex {
    let r = vec4<f32>(rect);
    let high = vec2<f32>(r.z, min(ceil(max(edge.y, edge.w)), r.w));
    let low = min(max(floor(min(edge.xy, edge.zw)), vec2<f32>(0.0)), high);
    let corner = vec2<f32>(f32(index & 1u), f32((index >> 1u) & 1u));
    let down = edge.y < edge.w;
    let upper = select(edge.zw, edge.xy, down);
    let lower = select(edge.xy, edge.zw, down);
    var out: EdgeVertex;
    out.position = clip_position(r.xy + mix(low, high, corner));
    out.line = vec4<f32>(upper, (lower.x - upper.x) / (lower.y - upper.y), lower.y);
    out.corner = vec3<f32>(r.xy, select(-1.0, 1.0, down));
    return out;
}

// The integral of the share of a unit texel right of x: all of it left of the texel, none
// right of it.
fn right_of(x: f32) -> f32 {
    let inside = clamp(x, 0.0, 1.0);
    return min(x, 0.0) + inside - 0.5 * inside * inside;
}

@fragment
fn fs_edge(in: EdgeVertex) -> @location(0) vec4<f32> {
    let texel = floor(in.position.xy) - in.corner.xy;
    let upper = in.line.xy;
    let slope = in.line.z;
    let top = max(upper.y, texel.y);
    let bottom = min(in.line.w, texel.y + 1.0);
    let xa = upper.x + (top - upper.y) * slope - texel.x;
    let xb = upper.x + (bottom - upper.y) * slope - texel.x;
    let lo = min(xa, xb);
    let span = abs(xb - xa);
    var share = clamp(1.0 - lo, 0.0, 1.0);
    if (span > 1e-4) {
        share = (right_of(lo + span) - right_of(lo)) / span;
    }
    // In 1024ths of a texel, which half floats add without rounding while a sum stays under
    // two, and to a 1024th up to four: a row of a mask takes dozens of edges, and a sum
    // rounded at each as it comes would be several 255ths off at its far end.
    let area = floor(max(bottom - top, 0.0) * share * 1024.0 + 0.5) / 1024.0;
    return vec4<f32>(in.corner.z * area, 0.0, 0.0, 0.0);
}

struct CellVertex {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) even_odd: f32,
    @location(1) @interpolate(flat) sums_origin: vec2<f32>,
}

@vertex
fn vs_cell(
    @builtin(vertex_index) index: u32,
    @location(0) rule: vec4<f32>,
    @location(1) rect: vec4<u32>,
) -> CellVertex {
    let r = vec4<f32>(rect);
    let corner = vec2<f32>(f32(index & 1u), f32((index >> 1u) & 1u));
    var out: CellVertex;
    out.position = clip_position(r.xy + r.zw * corner);
    out.even_odd = rule.x;
    out.sums_origin = rule.yz;
    return out;
}

@fragment
fn fs_cell(in: CellVertex) -> @location(0) vec4<f32> {
    let winding = abs(textureLoad(sums, vec2<i32>(in.position.xy + in.sums_origin), 0).r);
    let folded = winding - 2.0 * floor(0.5 * winding);
    let even_odd = select(folded, 2.0 - folded, folded > 1.0);
    let coverage = select(min(winding, 1.0), even_odd, in.even_odd > 0.5);
    return vec4<f32>(coverage);
}

// Zeroes a mask's rect in an image that keeps the sums themselves, ahead of the mask's edges.
@fragment
fn fs_zero(in: CellVertex) -> @location(0) vec4<f32> {
    return vec4<f32>(0.0);
}
