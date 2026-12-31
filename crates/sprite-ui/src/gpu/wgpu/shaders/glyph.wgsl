struct Glyph {
    bounds: vec4<f32>,
    clip: vec4<f32>,
    tile: vec4<f32>,
    color: vec4<f32>,
    page: u32,
    polychrome: u32,
    pad: vec2<f32>,
}

@group(0) @binding(1) var<storage, read> glyphs: array<Glyph>;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) index: u32,
    @location(1) @interpolate(flat) color: vec4<f32>,
    @location(2) texel: vec2<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Varying {
    let glyph = glyphs[index];
    let unit = unit_corner(corner);
    return Varying(
        to_clip_space(glyph.bounds.xy + unit * glyph.bounds.zw),
        index,
        hsla_to_srgb(glyph.color),
        glyph.tile.xy + unit * glyph.tile.zw,
    );
}

@fragment
fn fragment(in: Varying) -> @location(0) vec4<f32> {
    let glyph = glyphs[in.index];
    if !inside(in.position.xy, glyph.clip) {
        return vec4<f32>(0.0);
    }
    return glyph_color(in.texel, glyph.page, glyph.polychrome != 0u, in.color);
}
