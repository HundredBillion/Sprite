struct Overflow {
    slot_and_col: u32,
    glyph_origin: u32,
    glyph_size: u32,
    glyph_offset: u32,
    foreground: u32,
    flags: u32,
    reserved: u32,
}

@group(0) @binding(1) var<storage, read> overflow: array<Overflow>;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) color: vec4<f32>,
    // Left and right edges of the cells this glyph may cover.
    @location(1) @interpolate(flat) span: vec2<f32>,
    @location(2) @interpolate(flat) flags: u32,
    @location(3) texel: vec2<f32>,
}

fn place(
    corner: u32, row: u32, col: u32,
    glyph_origin: u32, glyph_size: u32, glyph_offset: u32, foreground: u32, flags: u32,
) -> Varying {
    var out: Varying;
    let size = unpack_u16(glyph_size);
    if size.x == 0.0 || size.y == 0.0 {
        out.position = NOWHERE;
        return out;
    }
    let origin = cell_origin(row, col);
    let unit = unit_corner(corner);
    let columns = max((flags >> 8u) & 3u, 1u);
    // Between pixels, a glyph would be blurred and show its neighbors in the atlas.
    let start = floor(origin + 0.5) + unpack_i16(glyph_offset);
    out.position = to_clip_space(start + unit * size);
    out.color = unpack4x8unorm(foreground);
    out.span = vec2<f32>(origin.x, origin.x + f32(columns) * grid.cell.x);
    out.flags = flags;
    out.texel = unpack_u16(glyph_origin) + unit * size;
    return out;
}

@vertex
fn cell_vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Varying {
    let row = index / grid.cols;
    let col = index % grid.cols;
    let cell = cell_at(row, col);
    return place(corner, row, col, cell.glyph_origin, cell.glyph_size,
        cell.glyph_offset, cell.foreground, cell.flags);
}

@vertex
fn overflow_vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Varying {
    let glyph = overflow[index];
    let slot = glyph.slot_and_col & 0xffffu;
    let col = glyph.slot_and_col >> 16u;
    for (var row = 0u; row < grid.rows; row++) {
        if row_slots[grid.first_row + row] == slot && col < grid.cols {
            return place(corner, row, col, glyph.glyph_origin, glyph.glyph_size,
                glyph.glyph_offset, glyph.foreground, glyph.flags);
        }
    }
    var hidden: Varying;
    hidden.position = NOWHERE;
    return hidden;
}

@fragment
fn glyph_fragment(in: Varying) -> @location(0) vec4<f32> {
    if !inside(in.position.xy, grid.clip) || in.position.x < in.span.x || in.position.x >= in.span.y {
        return vec4<f32>(0.0);
    }
    return glyph_color(in.texel, in.flags & 0xffu, ((in.flags >> 10u) & 1u) != 0u, in.color);
}
