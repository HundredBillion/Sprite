// The structs match GridCellInstance, OverflowGlyph and GridDecorationInstance.
// Their 16-bit fields are packed in pairs, the first in the low half.

struct Grid {
    origin: vec2<f32>,
    cell: vec2<f32>,
    clip: vec4<f32>,
    rows: u32,
    cols: u32,
    // Where this grid's rows start in `row_slots`.
    first_row: u32,
    pad: u32,
}

struct Cell {
    col_and_slot: u32,
    glyph_origin: u32,
    glyph_size: u32,
    glyph_offset: u32,
    foreground: u32,
    background: u32,
    flags: u32,
    reserved: u32,
}

@group(2) @binding(0) var<uniform> grid: Grid;
@group(2) @binding(1) var<storage, read> row_slots: array<u32>;
@group(2) @binding(2) var<storage, read> cells: array<Cell>;

fn unpack_u16(packed: u32) -> vec2<f32> {
    return vec2<f32>(f32(packed & 0xffffu), f32(packed >> 16u));
}

fn unpack_i16(packed: u32) -> vec2<f32> {
    return vec2<f32>(f32(extractBits(i32(packed), 0u, 16u)), f32(extractBits(i32(packed), 16u, 16u)));
}

fn cell_origin(row: u32, col: u32) -> vec2<f32> {
    return grid.origin + vec2<f32>(f32(col), f32(row)) * grid.cell;
}

fn cell_at(row: u32, col: u32) -> Cell {
    let slot = min(row_slots[grid.first_row + row], grid.rows - 1u);
    return cells[slot * grid.cols + col];
}

struct Background {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) color: vec4<f32>,
}

@vertex
fn background_vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Background {
    let row = index / grid.cols;
    let col = index % grid.cols;
    let color = unpack4x8unorm(cell_at(row, col).background);
    if color.a == 0.0 {
        return Background(NOWHERE, color);
    }
    let position = cell_origin(row, col) + unit_corner(corner) * grid.cell;
    return Background(to_clip_space(position), premultiplied(color));
}

@fragment
fn background_fragment(in: Background) -> @location(0) vec4<f32> {
    return select(vec4<f32>(0.0), in.color, inside(in.position.xy, grid.clip));
}
