struct Shadow {
    bounds: vec4<f32>,
    clip: vec4<f32>,
    corner_radii: vec4<f32>,
    color: vec4<f32>,
    blur: f32,
    pad0: f32,
    pad1: f32,
    pad2: f32,
}

const SAMPLES: i32 = 12;

@group(0) @binding(1) var<storage, read> shadows: array<Shadow>;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) index: u32,
    @location(1) @interpolate(flat) color: vec4<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Varying {
    let shadow = shadows[index];
    let margin = 3.0 * shadow.blur;
    var out: Varying;
    out.position = to_clip_space(
        shadow.bounds.xy - margin + unit_corner(corner) * (shadow.bounds.zw + 2.0 * margin));
    out.index = index;
    out.color = hsla_to_premultiplied(shadow.color);
    return out;
}

fn erf(x: vec2<f32>) -> vec2<f32> {
    let s = sign(x);
    let a = abs(x);
    let t = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    let t2 = t * t;
    return s - s / (t2 * t2);
}

fn blur_along_x(x: f32, y: f32, sigma: f32, radius: f32, half_size: vec2<f32>) -> f32 {
    let delta = min(half_size.y - radius - abs(y), 0.0);
    let curved = half_size.x - radius + sqrt(max(0.0, radius * radius - delta * delta));
    let integral = 0.5 + 0.5 * erf((x + vec2<f32>(-curved, curved)) * (sqrt(0.5) / sigma));
    return integral.y - integral.x;
}

@fragment
fn fragment(in: Varying) -> @location(0) vec4<f32> {
    let shadow = shadows[in.index];
    if !inside(in.position.xy, shadow.clip) {
        return vec4<f32>(0.0);
    }
    let half_size = shadow.bounds.zw * 0.5;
    let from_center = in.position.xy - shadow.bounds.xy - half_size;
    let radius = clamp(
        pick_corner_radius(from_center, shadow.corner_radii), 0.0, min(half_size.x, half_size.y));
    let sigma = shadow.blur;
    if sigma <= 0.5 {
        let distance = rounded_distance(abs(from_center) - half_size + radius, radius);
        return in.color * clamp(0.5 - distance, 0.0, 1.0);
    }

    let low = max(from_center.y - 3.0 * sigma, -half_size.y);
    let high = min(from_center.y + 3.0 * sigma, half_size.y);
    if low >= high {
        return vec4<f32>(0.0);
    }
    let step = (high - low) / f32(SAMPLES);
    var sum = 0.0;
    for (var i = 0; i < SAMPLES; i++) {
        let y = low + (f32(i) + 0.5) * step;
        let dy = from_center.y - y;
        let weight = exp(-dy * dy * 0.5 / (sigma * sigma)) / (sqrt(2.0 * PI) * sigma) * step;
        sum += blur_along_x(from_center.x, y, sigma, radius, half_size) * weight;
    }
    return in.color * clamp(sum, 0.0, 1.0);
}
