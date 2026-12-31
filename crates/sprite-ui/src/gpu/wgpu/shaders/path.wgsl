struct PathVertex {
    clip: vec4<f32>,
    color: vec4<f32>,
    position: vec2<f32>,
    pad: vec2<f32>,
}

@group(0) @binding(1) var<storage, read> vertices: array<PathVertex>;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) clip: vec4<f32>,
    @location(1) @interpolate(flat) color: vec4<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) index: u32) -> Varying {
    let source = vertices[index];
    return Varying(
        to_clip_space(source.position), source.clip, hsla_to_premultiplied(source.color));
}

@fragment
fn fragment(in: Varying) -> @location(0) vec4<f32> {
    return select(vec4<f32>(0.0), in.color, inside(in.position.xy, in.clip));
}
