// Shared by every pipeline. The color and text math follows
// ../../metal/shaders/common.metal; change both together.

struct Frame {
    viewport: vec2<f32>,
    text_contrast: f32,
    pad: f32,
    text_gamma: vec4<f32>,
}

@group(0) @binding(0) var<uniform> frame: Frame;

const PI: f32 = 3.14159265;
const NOWHERE: vec4<f32> = vec4<f32>(2.0, 2.0, 0.0, 1.0);

// Corners of a triangle strip.
fn unit_corner(vertex: u32) -> vec2<f32> {
    return vec2<f32>(f32(vertex & 1u), f32(vertex >> 1u));
}

fn to_clip_space(position: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(position / frame.viewport * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
}

// `rect` is left, top, width, height.
fn inside(position: vec2<f32>, rect: vec4<f32>) -> bool {
    return all(position >= rect.xy) && all(position < rect.xy + rect.zw);
}

fn srgb_to_linear(color: vec3<f32>) -> vec3<f32> {
    let c = clamp(color, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

fn hsla_to_srgb(hsla: vec4<f32>) -> vec4<f32> {
    let h = (max(hsla.x, 0.0) % 1.0) * 6.0;
    let s = clamp(hsla.y, 0.0, 1.0);
    let l = clamp(hsla.z, 0.0, 1.0);
    let c = (1.0 - abs(2.0 * l - 1.0)) * s;
    let x = c * (1.0 - abs(h % 2.0 - 1.0));
    var rgb: vec3<f32>;
    switch u32(h) {
        case 0u: { rgb = vec3<f32>(c, x, 0.0); }
        case 1u: { rgb = vec3<f32>(x, c, 0.0); }
        case 2u: { rgb = vec3<f32>(0.0, c, x); }
        case 3u: { rgb = vec3<f32>(0.0, x, c); }
        case 4u: { rgb = vec3<f32>(x, 0.0, c); }
        default: { rgb = vec3<f32>(c, 0.0, x); }
    }
    return vec4<f32>(rgb + (l - c * 0.5), clamp(hsla.w, 0.0, 1.0));
}

fn premultiplied(srgb: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(srgb_to_linear(srgb.rgb) * srgb.a, srgb.a);
}

fn hsla_to_premultiplied(hsla: vec4<f32>) -> vec4<f32> {
    return premultiplied(hsla_to_srgb(hsla));
}

fn srgb_to_oklab(color: vec4<f32>) -> vec4<f32> {
    let rgb = srgb_to_linear(color.rgb);
    let lms = pow(max(vec3<f32>(
        dot(rgb, vec3<f32>(0.4122214708, 0.5363325363, 0.0514459929)),
        dot(rgb, vec3<f32>(0.2119034982, 0.6806995451, 0.1073969566)),
        dot(rgb, vec3<f32>(0.0883024619, 0.2817188376, 0.6299787005)),
    ), vec3<f32>(0.0)), vec3<f32>(1.0 / 3.0));
    return vec4<f32>(
        dot(lms, vec3<f32>(0.2104542553, 0.7936177850, -0.0040720468)),
        dot(lms, vec3<f32>(1.9779984951, -2.4285922050, 0.4505937099)),
        dot(lms, vec3<f32>(0.0259040371, 0.7827717662, -0.8086757660)),
        color.a,
    );
}

fn oklab_to_linear(lab: vec4<f32>) -> vec4<f32> {
    let root = vec3<f32>(
        dot(lab.xyz, vec3<f32>(1.0, 0.3963377774, 0.2158037573)),
        dot(lab.xyz, vec3<f32>(1.0, -0.1055613458, -0.0638541728)),
        dot(lab.xyz, vec3<f32>(1.0, -0.0894841775, -1.2914855480)),
    );
    let lms = root * root * root;
    return vec4<f32>(max(vec3<f32>(
        dot(lms, vec3<f32>(4.0767416621, -3.3077115913, 0.2309699292)),
        dot(lms, vec3<f32>(-1.2684380046, 2.6097574011, -0.3413193965)),
        dot(lms, vec3<f32>(-0.0041960863, -0.7034186147, 1.7076147010)),
    ), vec3<f32>(0.0)), lab.a);
}

// Adjusts glyph coverage for the text color.
fn text_coverage(coverage: f32, rgb: vec3<f32>) -> f32 {
    let g = frame.text_gamma;
    let brightness = dot(rgb, vec3<f32>(0.30, 0.59, 0.11));
    let contrast = frame.text_contrast * clamp(4.0 * (0.75 - brightness), 0.0, 1.0);
    let contrasted = coverage * (contrast + 1.0) / max(coverage * contrast + 1.0, 1e-5);
    let correction = (g.x * brightness + g.y) * contrasted + (g.z * brightness + g.w);
    return clamp(contrasted + contrasted * (1.0 - contrasted) * correction, 0.0, 1.0);
}

// Distance from `position` to a wave along the middle of a `height` tall box.
fn wave_alpha(position: vec2<f32>, height: f32, thickness: f32) -> f32 {
    let st = position / height - vec2<f32>(0.0, 0.5);
    let frequency = PI * 2.0 * thickness / height;
    let amplitude = thickness * 0.8 / height;
    let wave = sin(st.x * frequency) * amplitude;
    let slope = cos(st.x * frequency) * amplitude * frequency;
    let distance = (st.y - wave) / sqrt(1.0 + slope * slope) * height;
    return clamp(0.5 - (abs(distance) - thickness * 0.5), 0.0, 1.0);
}

// `radii` is top left, top right, bottom right, bottom left.
fn pick_corner_radius(from_center: vec2<f32>, radii: vec4<f32>) -> f32 {
    if from_center.x < 0.0 {
        return select(radii.w, radii.x, from_center.y < 0.0);
    }
    return select(radii.z, radii.y, from_center.y < 0.0);
}

fn rounded_distance(from_corner_center: vec2<f32>, radius: f32) -> f32 {
    let outside = max(from_corner_center.x, from_corner_center.y);
    if radius <= 0.0 {
        return outside;
    }
    return length(max(from_corner_center, vec2<f32>(0.0))) + min(outside, 0.0) - radius;
}
