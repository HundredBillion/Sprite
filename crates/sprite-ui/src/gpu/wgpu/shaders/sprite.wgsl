struct Sprite {
    bounds: vec4<f32>,
    clip: vec4<f32>,
    source: vec4<f32>,
    opacity: f32,
    pad0: f32,
    pad1: f32,
    pad2: f32,
}

@group(0) @binding(1) var<storage, read> sprites: array<Sprite>;
@group(1) @binding(0) var image: texture_2d<f32>;
@group(1) @binding(1) var image_sampler: sampler;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) index: u32,
    @location(1) uv: vec2<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Varying {
    let sprite = sprites[index];
    let unit = unit_corner(corner);
    return Varying(
        to_clip_space(sprite.bounds.xy + unit * sprite.bounds.zw),
        index,
        sprite.source.xy + unit * sprite.source.zw,
    );
}

@fragment
fn fragment(in: Varying) -> @location(0) vec4<f32> {
    let color = textureSample(image, image_sampler, in.uv);
    let sprite = sprites[in.index];
    if !inside(in.position.xy, sprite.clip) {
        return vec4<f32>(0.0);
    }
    let half_size = sprite.bounds.zw * 0.5;
    let from_edge = abs(in.position.xy - sprite.bounds.xy - half_size) - half_size;
    let edge = clamp(0.5 - max(from_edge.x, from_edge.y), 0.0, 1.0);
    let alpha = color.a * sprite.opacity * edge;
    return vec4<f32>(color.rgb * alpha, alpha);
}
