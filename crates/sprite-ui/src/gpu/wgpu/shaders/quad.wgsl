struct Quad {
    bounds: vec4<f32>,
    clip: vec4<f32>,
    corner_radii: vec4<f32>,
    border_widths: vec4<f32>,
    background: u32,
    color_space: u32,
    border_style: u32,
    angle_or_pattern: f32,
    solid: vec4<f32>,
    stop0: vec4<f32>,
    stop1: vec4<f32>,
    border: vec4<f32>,
    stop0_at: f32,
    stop1_at: f32,
    pad: vec2<f32>,
}

const GRADIENT: u32 = 1u;
const STRIPES: u32 = 2u;
const OKLAB: u32 = 1u;
const DASHED: u32 = 1u;

@group(0) @binding(1) var<storage, read> quads: array<Quad>;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) index: u32,
    @location(1) @interpolate(flat) solid: vec4<f32>,
    @location(2) @interpolate(flat) border: vec4<f32>,
    @location(3) @interpolate(flat) stop0: vec4<f32>,
    @location(4) @interpolate(flat) stop1: vec4<f32>,
    @location(5) @interpolate(flat) clip: vec4<f32>,
    // One color, with square corners and no border.
    @location(6) @interpolate(flat) plain: u32,
}

@vertex
fn vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Varying {
    let quad = quads[index];
    var out: Varying;
    out.position = to_clip_space(quad.bounds.xy + unit_corner(corner) * quad.bounds.zw);
    out.index = index;
    out.solid = hsla_to_premultiplied(quad.solid);
    out.border = hsla_to_premultiplied(quad.border);
    out.stop0 = hsla_to_srgb(quad.stop0);
    out.stop1 = hsla_to_srgb(quad.stop1);
    if quad.color_space == OKLAB {
        out.stop0 = srgb_to_oklab(out.stop0);
        out.stop1 = srgb_to_oklab(out.stop1);
    }
    out.clip = quad.clip;
    let square = all(quad.corner_radii <= vec4<f32>(0.0));
    let borderless = all(quad.border_widths <= vec4<f32>(0.0));
    let one_color = quad.background != GRADIENT && quad.background != STRIPES;
    out.plain = select(0u, 1u, square && borderless && one_color);
    return out;
}

fn gradient(in: Varying, quad: Quad, from_center: vec2<f32>) -> vec4<f32> {
    let size = quad.bounds.zw;
    let angle = (quad.angle_or_pattern % 360.0 - 90.0) * (PI / 180.0);
    var direction = vec2<f32>(cos(angle), sin(angle));
    if size.x > size.y {
        direction.y *= size.y / size.x;
    } else {
        direction.x *= size.x / size.y;
    }
    var t = dot(from_center, direction) / max(length(direction), 1e-5);
    if abs(direction.x) > abs(direction.y) {
        t = t / size.x + 0.5;
    } else {
        t = t / size.y + 0.5;
    }
    let span = quad.stop1_at - quad.stop0_at;
    if abs(span) > 1e-5 {
        t = (t - quad.stop0_at) / span;
    }
    let mixed = mix(in.stop0, in.stop1, clamp(t, 0.0, 1.0));
    if quad.color_space == OKLAB {
        let linear = oklab_to_linear(mixed);
        return vec4<f32>(linear.rgb * linear.a, linear.a);
    }
    return premultiplied(mixed);
}

fn stripes(quad: Quad, from_origin: vec2<f32>) -> f32 {
    let encoded = max(quad.angle_or_pattern, 1.0);
    let width = max(encoded / 65535.0 / 255.0, 1.0);
    let height = width + max(encoded % 65535.0 / 255.0, 1.0);
    let diagonal = sin(PI * 0.25);
    let period = max(height * diagonal, 1e-4);
    let offset = abs(diagonal * (from_origin.x - from_origin.y)) % period;
    let distance = min(offset, period - offset) - period * (width / height) * 0.5;
    return clamp(0.5 - distance, 0.0, 1.0);
}

fn inner_distance(corner_to_point: vec2<f32>, corner_center_to_point: vec2<f32>, border: vec2<f32>, radius: f32, outer: f32) -> f32 {
    let straight = corner_to_point + border;
    if corner_center_to_point.x <= 0.0 || corner_center_to_point.y <= 0.0 {
        return -max(straight.x, straight.y);
    }
    if straight.x > 0.0 || straight.y > 0.0 {
        return -1.0;
    }
    if border.x == border.y {
        return -(outer + border.x);
    }
    let radii = max(vec2<f32>(radius) - border, vec2<f32>(0.0));
    if radii.x <= 0.0 || radii.y <= 0.0 {
        return -max(corner_center_to_point.x, corner_center_to_point.y);
    }
    let scaled = max(corner_center_to_point, vec2<f32>(0.0)) / max(radii, vec2<f32>(1e-4));
    return -(length(scaled) - 1.0) * min(radii.x, radii.y);
}

@fragment
fn fragment(in: Varying) -> @location(0) vec4<f32> {
    if !inside(in.position.xy, in.clip) {
        return vec4<f32>(0.0);
    }
    // Backgrounds cover the whole window, and loading the quad for each of
    // their pixels takes most of the frame.
    if in.plain != 0u {
        return in.solid;
    }
    let quad = quads[in.index];
    let from_origin = in.position.xy - quad.bounds.xy;
    let half_size = quad.bounds.zw * 0.5;
    let from_center = from_origin - half_size;

    var color = in.solid;
    if quad.background == GRADIENT {
        color = gradient(in, quad, from_center);
    } else if quad.background == STRIPES {
        color *= stripes(quad, from_origin);
    }

    let radii = clamp(quad.corner_radii, vec4<f32>(0.0), vec4<f32>(min(half_size.x, half_size.y)));
    let widths = max(quad.border_widths, vec4<f32>(0.0));
    if all(radii == vec4<f32>(0.0)) && all(widths == vec4<f32>(0.0)) {
        return color;
    }

    let radius = pick_corner_radius(from_center, radii);
    let border = vec2<f32>(
        select(widths.y, widths.w, from_center.x < 0.0),
        select(widths.z, widths.x, from_center.y < 0.0),
    );
    // A missing side is pushed out by half a pixel so it leaves no seam.
    let reduced = select(border, vec2<f32>(-0.5), border == vec2<f32>(0.0));
    let corner_to_point = abs(from_center) - half_size;
    let corner_center_to_point = corner_to_point + radius;
    let outer = rounded_distance(corner_center_to_point, radius);
    let inner = inner_distance(corner_to_point, corner_center_to_point, reduced, radius, outer);
    let border_distance = max(inner, outer);

    if border_distance < 0.5 {
        var line = in.border;
        let width = max(max(border.x, border.y), 1.0);
        if quad.border_style == DASHED && (in.position.x + in.position.y) % (width * 3.0) > width * 2.0 {
            line = vec4<f32>(0.0);
        }
        line *= clamp(0.5 - border_distance, 0.0, 1.0);
        color = line + color * (1.0 - line.a);
    }
    return color * clamp(0.5 - outer, 0.0, 1.0);
}
