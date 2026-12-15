// The composite pass, in a module of its own: appended to shader.wgsl and
// filters.wgsl, which stay the module every other draw runs. Even unused,
// its code in that module cost every draw on Vulkan drivers (Adreno 540,
// Mali-G52).

@fragment
fn fs_composite(vertex: VertexOutput) -> @location(0) vec4<f32> {
    return renderComposite(vertex, params);
}

// SVG feComposite. `a` is the image and `b` the second input: the texture in
// the glyph slot - the chain's source or a placed image - with its color and
// alpha each through a gain (scissor_mat[2].xy), converted to linearRGB first
// when scissor_mat[1].w is set, plus the flood color paint_mat[0] inside the
// rect paint_mat[1] (x0, y0, x1, y1 in the image's pixels). Every operator is
// k1 a b + k2 a + k3 b + k4 + pa a b.a + pb b a.a with the factors in
// scissor_mat[0] and scissor_mat[1].xy, so the pass has no branch on it; the
// result is clamped to [0, 1] and its color to its alpha, as Skia's
// arithmetic filter and Gecko's store it. scissor_mat[1].z says `b` is
// stored the other way up. Each input is read as the one texel under the
// fragment, not filtered: the pass is 1:1, and a bilinear lookup at a texel
// center is exact only where the coordinate is - Mali and Adreno keep 8 bits
// of the weight, so a center computed a millionth of a texel off takes 1/256
// of the neighbor, which a hardening gain of 127 on alpha turns into half.
fn renderComposite(vertex: VertexOutput, params: Params) -> vec4<f32> {
    let uv = vertex.fpos.xy / params.extent;
    let buv = select(uv, vec2<f32>(uv.x, 1.0 - uv.y), params.scissor_mat[1].z > 0.5);
    let a = textureLoad(image_texture, vec2<i32>(uv * vec2<f32>(textureDimensions(image_texture))), 0);
    var t = textureLoad(glyph_texture, vec2<i32>(buv * vec2<f32>(textureDimensions(glyph_texture))), 0);
    if (params.scissor_mat[1].w > 0.5) {
        t = floor(transferColor(t, false) * 255.0 + 0.5) / 255.0;
    }
    let rect = params.paint_mat[1];
    let p = vertex.fpos.xy;
    let inside = step(rect.x, p.x) * step(p.x, rect.z) * step(rect.y, p.y) * step(p.y, rect.w);
    let gain = params.scissor_mat[2].xy;
    let b = clamp(vec4<f32>(t.rgb * gain.x, t.a * gain.y), vec4<f32>(0.0), vec4<f32>(1.0)) + params.paint_mat[0] * inside;
    let k = params.scissor_mat[0];
    let pd = params.scissor_mat[1].xy;
    let sum = k.x * a * b + k.y * a + k.z * b + vec4<f32>(k.w) + pd.x * a * b.a + pd.y * b * a.a;
    let alpha = clamp(sum.a, 0.0, 1.0);
    return vec4<f32>(clamp(sum.rgb, vec3<f32>(0.0), vec3<f32>(alpha)), alpha);
}
