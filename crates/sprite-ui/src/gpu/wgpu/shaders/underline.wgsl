struct Underline {
    bounds: vec4<f32>,
    clip: vec4<f32>,
    color: vec4<f32>,
    thickness: f32,
    wavy: u32,
    pad: vec2<f32>,
}

@group(0) @binding(1) var<storage, read> underlines: array<Underline>;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) index: u32,
    @location(1) @interpolate(flat) color: vec4<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Varying {
    let line = underlines[index];
    var out: Varying;
    out.position = to_clip_space(line.bounds.xy + unit_corner(corner) * line.bounds.zw);
    out.index = index;
    out.color = hsla_to_premultiplied(line.color);
    return out;
}

@fragment
fn fragment(in: Varying) -> @location(0) vec4<f32> {
    let line = underlines[in.index];
    if !inside(in.position.xy, line.clip) {
        return vec4<f32>(0.0);
    }
    if line.wavy == 0u {
        return in.color;
    }
    return in.color * wave_alpha(
        in.position.xy - line.bounds.xy, max(line.bounds.w, 1.0), max(line.thickness, 0.5));
}
