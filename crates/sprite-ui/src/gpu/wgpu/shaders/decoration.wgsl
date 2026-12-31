struct Decoration {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    color: u32,
    kind: u32,
}

const DOUBLE: u32 = 1u;
const CURLY: u32 = 2u;
const DOTTED: u32 = 3u;
const DASHED: u32 = 4u;
const HOLLOW: u32 = 7u;

@group(0) @binding(1) var<storage, read> decorations: array<Decoration>;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) index: u32,
    @location(1) @interpolate(flat) color: vec4<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Varying {
    let line = decorations[index];
    let position = vec2<f32>(line.x, line.y) + unit_corner(corner) * vec2<f32>(line.width, line.height);
    return Varying(to_clip_space(position), index, premultiplied(unpack4x8unorm(line.color)));
}

@fragment
fn fragment(in: Varying) -> @location(0) vec4<f32> {
    let line = decorations[in.index];
    let at = in.position.xy - vec2<f32>(line.x, line.y);
    let width = max(line.width, 1.0);
    let height = max(line.height, 1.0);
    let band = max(1.0, height * 0.25);
    var alpha = 1.0;
    switch line.kind {
        case DOUBLE: {
            alpha = select(1.0, 0.0, at.y > band && at.y < height - band);
        }
        case CURLY: {
            alpha = wave_alpha(at, height, band);
        }
        case DOTTED: {
            let period = max(2.0, height * 2.0);
            alpha = select(1.0, 0.0, at.x % period > period * 0.5);
        }
        case DASHED: {
            let period = max(4.0, height * 4.0);
            alpha = select(1.0, 0.0, at.x % period > period * 0.65);
        }
        case HOLLOW: {
            let edge = clamp(min(width, height) * 0.2, 1.0, 2.0);
            alpha = select(1.0, 0.0,
                at.x >= edge && at.x <= width - edge && at.y >= edge && at.y <= height - edge);
        }
        default: {}
    }
    return select(vec4<f32>(0.0), in.color * alpha, inside(in.position.xy, grid.clip));
}
