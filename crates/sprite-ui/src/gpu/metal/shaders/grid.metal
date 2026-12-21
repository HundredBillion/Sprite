#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

// Exact 32-byte layout matching Rust #[repr(C)] GridCellInstance.
struct GridCellInstance {
    ushort col;
    ushort row_slot;
    ushort glyph_rect[4];
    short glyph_offset[2];
    uchar fg_rgba[4];
    uchar bg_rgba[4];
    uint flags;
    uint reserved;
};

// Exact 28-byte layout matching Rust #[repr(C)] OverflowGlyph.
struct OverflowGlyph {
    ushort row_slot;
    ushort col;
    ushort glyph_rect[4];
    short glyph_offset[2];
    uchar fg_rgba[4];
    uint flags;
    uint reserved;
};

// Exact 24-byte layout matching Rust #[repr(C)] GridDecorationInstance.
struct GridDecorationInstance {
    float bounds[4];
    uchar color_rgba[4];
    uint kind;
};

struct MetalGridUniforms {
    float origin_x;
    float origin_y;
    float cell_width;
    float cell_height;
    float viewport_width;
    float viewport_height;
    float clip[4];
    uint rows;
    uint cols;
    uint cell_count;
    uint mono_atlas_pages;
    uint poly_atlas_pages;
    float mono_atlas_width;
    float mono_atlas_height;
    float poly_atlas_width;
    float poly_atlas_height;
    uint overflow_count;
    uint decoration_count;
    float grayscale_enhanced_contrast;
    float gamma_ratios[4];
};

static inline float2 grid_unit_vertex(uint vid) {
    switch (vid) {
        case 0u: return float2(0.0f, 0.0f);
        case 1u: return float2(1.0f, 0.0f);
        case 2u: return float2(0.0f, 1.0f);
        case 3u: return float2(1.0f, 0.0f);
        case 4u: return float2(1.0f, 1.0f);
        default: return float2(0.0f, 1.0f);
    }
}

static inline float4 grid_unpack_rgba(uchar4 raw) {
    return float4(raw) / 255.0f;
}

static inline float grid_srgb_channel_to_linear(float c) {
    c = clamp(c, 0.0f, 1.0f);
    return (c <= 0.04045f) ? (c / 12.92f) : pow((c + 0.055f) / 1.055f, 2.4f);
}

static inline float3 grid_srgb_to_linear(float3 color) {
    return float3(
        grid_srgb_channel_to_linear(color.r),
        grid_srgb_channel_to_linear(color.g),
        grid_srgb_channel_to_linear(color.b)
    );
}

// Sprite v0.9.1 macOS text gamma and contrast correction curve.
static inline float grid_apply_gamma_contrast(
    float sample_alpha,
    float3 rgb,
    float enhanced_contrast_factor,
    float4 g
) {
    float brightness = dot(rgb, float3(0.30f, 0.59f, 0.11f));
    float enhanced = enhanced_contrast_factor * clamp(4.0f * (0.75f - brightness), 0.0f, 1.0f);
    float contrasted = (sample_alpha * (enhanced + 1.0f)) / max(sample_alpha * enhanced + 1.0f, 1e-5f);
    float b_adj = g.x * brightness + g.y;
    float corr = b_adj * contrasted + (g.z * brightness + g.w);
    return clamp(contrasted + contrasted * (1.0f - contrasted) * corr, 0.0f, 1.0f);
}

struct GridBgOut {
    float4 position [[position]];
    float4 color [[flat]];
    uint valid [[flat]];
    float clip_distance [[clip_distance]][4];
};

struct GridBgIn {
    float4 position [[position]];
    float4 color [[flat]];
    uint valid [[flat]];
};

vertex GridBgOut grid_bg_vertex(
    uint vertex_id [[vertex_id]],
    uint instance_id [[instance_id]],
    constant GridCellInstance *cells [[buffer(0)]],
    constant uint *row_slots [[buffer(1)]],
    constant MetalGridUniforms &uniforms [[buffer(2)]]
) {
    GridBgOut out;
    out.color = float4(0.0f);
    out.valid = 0u;
    out.clip_distance[0] = -1.0f;
    out.clip_distance[1] = -1.0f;
    out.clip_distance[2] = -1.0f;
    out.clip_distance[3] = -1.0f;

    if (instance_id >= uniforms.cell_count || vertex_id >= 6u ||
        uniforms.cols == 0u || uniforms.rows == 0u) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    float2 c_size = max(float2(uniforms.clip[2], uniforms.clip[3]), float2(0.0f));
    float cell_w = max(uniforms.cell_width, 0.0f);
    float cell_h = max(uniforms.cell_height, 0.0f);
    if (c_size.x <= 0.0f || c_size.y <= 0.0f || cell_w <= 0.0f || cell_h <= 0.0f) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    uint logical_row = min(instance_id / uniforms.cols, uniforms.rows - 1u);
    uint col = instance_id % uniforms.cols;
    uint slot = min(row_slots[logical_row], uniforms.rows - 1u);
    uint cell_idx = min(slot * uniforms.cols + col, uniforms.cell_count - 1u);
    GridCellInstance cell = cells[cell_idx];

    if (cell.bg_rgba[3] == 0u) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    float2 cell_origin = float2(
        uniforms.origin_x + float(col) * cell_w,
        uniforms.origin_y + float(logical_row) * cell_h
    );
    float2 unit = grid_unit_vertex(vertex_id);
    float2 pos = cell_origin + unit * float2(cell_w, cell_h);
    float2 vp = max(float2(uniforms.viewport_width, uniforms.viewport_height), float2(1.0f));
    float2 ndc = (pos / vp) * float2(2.0f, -2.0f) + float2(-1.0f, 1.0f);

    out.position = float4(ndc, 0.0f, 1.0f);
    float4 bg_srgb = grid_unpack_rgba(uchar4(cell.bg_rgba[0], cell.bg_rgba[1], cell.bg_rgba[2], cell.bg_rgba[3]));
    out.color = float4(grid_srgb_to_linear(bg_srgb.rgb), bg_srgb.a);
    out.valid = 1u;
    out.clip_distance[0] = pos.x - uniforms.clip[0];
    out.clip_distance[1] = (uniforms.clip[0] + c_size.x) - pos.x;
    out.clip_distance[2] = pos.y - uniforms.clip[1];
    out.clip_distance[3] = (uniforms.clip[1] + c_size.y) - pos.y;
    return out;
}

fragment float4 grid_bg_fragment(GridBgIn in [[stage_in]]) {
    if (in.valid == 0u) {
        return float4(0.0f);
    }
    return in.color;
}

struct GridFgOut {
    float4 position [[position]];
    float2 uv;
    float4 color [[flat]];
    uint atlas_page [[flat]];
    uint polychrome [[flat]];
    uint valid [[flat]];
    float clip_distance [[clip_distance]][4];
};

struct GridFgIn {
    float4 position [[position]];
    float2 uv;
    float4 color [[flat]];
    uint atlas_page [[flat]];
    uint polychrome [[flat]];
    uint valid [[flat]];
};

vertex GridFgOut grid_fg_vertex(
    uint vertex_id [[vertex_id]],
    uint instance_id [[instance_id]],
    constant GridCellInstance *cells [[buffer(0)]],
    constant uint *row_slots [[buffer(1)]],
    constant MetalGridUniforms &uniforms [[buffer(2)]]
) {
    GridFgOut out;
    out.uv = float2(0.0f);
    out.color = float4(0.0f);
    out.atlas_page = 0u;
    out.polychrome = 0u;
    out.valid = 0u;
    out.clip_distance[0] = -1.0f;
    out.clip_distance[1] = -1.0f;
    out.clip_distance[2] = -1.0f;
    out.clip_distance[3] = -1.0f;

    if (instance_id >= uniforms.cell_count || vertex_id >= 6u ||
        uniforms.cols == 0u || uniforms.rows == 0u) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    float2 c_size = max(float2(uniforms.clip[2], uniforms.clip[3]), float2(0.0f));
    float cell_w = max(uniforms.cell_width, 0.0f);
    float cell_h = max(uniforms.cell_height, 0.0f);
    if (c_size.x <= 0.0f || c_size.y <= 0.0f || cell_w <= 0.0f || cell_h <= 0.0f) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    uint logical_row = min(instance_id / uniforms.cols, uniforms.rows - 1u);
    uint col = instance_id % uniforms.cols;
    uint slot = min(row_slots[logical_row], uniforms.rows - 1u);
    uint cell_idx = min(slot * uniforms.cols + col, uniforms.cell_count - 1u);
    GridCellInstance cell = cells[cell_idx];

    uint atlas_page = cell.flags & 0xFFu;
    uint raw_span = (cell.flags >> 8u) & 0x3u;
    uint col_span = clamp(raw_span == 0u ? 1u : raw_span, 1u, 3u);
    bool is_polychrome = ((cell.flags >> 10u) & 0x1u) != 0u;

    uint page_cap = is_polychrome ? uniforms.poly_atlas_pages : uniforms.mono_atlas_pages;
    if (cell.glyph_rect[2] == 0u || cell.glyph_rect[3] == 0u ||
        page_cap == 0u || atlas_page >= page_cap) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    float2 cell_origin = float2(
        uniforms.origin_x + float(col) * cell_w,
        uniforms.origin_y + float(logical_row) * cell_h
    );
    float2 glyph_origin = cell_origin + float2(float(cell.glyph_offset[0]), float(cell.glyph_offset[1]));
    float2 glyph_size = float2(float(cell.glyph_rect[2]), float(cell.glyph_rect[3]));

    float2 unit = grid_unit_vertex(vertex_id);
    float2 pos = glyph_origin + unit * glyph_size;
    float2 vp = max(float2(uniforms.viewport_width, uniforms.viewport_height), float2(1.0f));
    float2 ndc = (pos / vp) * float2(2.0f, -2.0f) + float2(-1.0f, 1.0f);

    float2 atlas_size = is_polychrome
        ? max(float2(uniforms.poly_atlas_width, uniforms.poly_atlas_height), float2(1.0f))
        : max(float2(uniforms.mono_atlas_width, uniforms.mono_atlas_height), float2(1.0f));
    float2 tile_uv = (float2(float(cell.glyph_rect[0]), float(cell.glyph_rect[1])) + unit * glyph_size) / atlas_size;

    float span_left = max(cell_origin.x, uniforms.clip[0]);
    float span_right = min(cell_origin.x + float(col_span) * cell_w, uniforms.clip[0] + c_size.x);

    out.position = float4(ndc, 0.0f, 1.0f);
    out.uv = clamp(tile_uv, float2(0.0f), float2(1.0f));
    out.color = grid_unpack_rgba(uchar4(cell.fg_rgba[0], cell.fg_rgba[1], cell.fg_rgba[2], cell.fg_rgba[3]));
    out.atlas_page = min(atlas_page, page_cap - 1u);
    out.polychrome = is_polychrome ? 1u : 0u;
    out.valid = (span_right > span_left) ? 1u : 0u;

    out.clip_distance[0] = pos.x - span_left;
    out.clip_distance[1] = span_right - pos.x;
    out.clip_distance[2] = pos.y - uniforms.clip[1];
    out.clip_distance[3] = (uniforms.clip[1] + c_size.y) - pos.y;
    return out;
}

fragment float4 grid_fg_fragment(
    GridFgIn in [[stage_in]],
    constant MetalGridUniforms &uniforms [[buffer(2)]],
    texture2d_array<float> mono_atlas [[texture(0)]],
    texture2d_array<float> poly_atlas [[texture(1)]]
) {
    if (in.valid == 0u) {
        return float4(0.0f);
    }

    constexpr sampler atlas_sampler(mag_filter::linear, min_filter::linear, address::clamp_to_edge);
    float2 safe_uv = clamp(in.uv, float2(0.0f), float2(1.0f));

    if (in.polychrome != 0u) {
        if (uniforms.poly_atlas_pages == 0u || in.atlas_page >= uniforms.poly_atlas_pages) {
            return float4(0.0f);
        }
        uint safe_page = min(in.atlas_page, uniforms.poly_atlas_pages - 1u);
        float4 c = poly_atlas.sample(atlas_sampler, safe_uv, safe_page);
        if (c.a > 1e-4f) {
            c.rgb /= c.a;
        }
        return c;
    }

    if (uniforms.mono_atlas_pages == 0u || in.atlas_page >= uniforms.mono_atlas_pages) {
        return float4(0.0f);
    }
    uint safe_page = min(in.atlas_page, uniforms.mono_atlas_pages - 1u);
    float raw_a = mono_atlas.sample(atlas_sampler, safe_uv, safe_page).r;
    float4 g_ratios = float4(
        uniforms.gamma_ratios[0],
        uniforms.gamma_ratios[1],
        uniforms.gamma_ratios[2],
        uniforms.gamma_ratios[3]
    );
    float corrected_a = grid_apply_gamma_contrast(
        raw_a,
        in.color.rgb,
        uniforms.grayscale_enhanced_contrast,
        g_ratios
    );
    return float4(grid_srgb_to_linear(in.color.rgb), in.color.a * corrected_a);
}

vertex GridFgOut grid_overflow_vertex(
    uint vertex_id [[vertex_id]],
    uint instance_id [[instance_id]],
    constant OverflowGlyph *overflows [[buffer(0)]],
    constant uint *row_slots [[buffer(1)]],
    constant MetalGridUniforms &uniforms [[buffer(2)]]
) {
    GridFgOut out;
    out.uv = float2(0.0f);
    out.color = float4(0.0f);
    out.atlas_page = 0u;
    out.polychrome = 0u;
    out.valid = 0u;
    out.clip_distance[0] = -1.0f;
    out.clip_distance[1] = -1.0f;
    out.clip_distance[2] = -1.0f;
    out.clip_distance[3] = -1.0f;

    if (instance_id >= uniforms.overflow_count || vertex_id >= 6u ||
        uniforms.cols == 0u || uniforms.rows == 0u) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    float2 c_size = max(float2(uniforms.clip[2], uniforms.clip[3]), float2(0.0f));
    float cell_w = max(uniforms.cell_width, 0.0f);
    float cell_h = max(uniforms.cell_height, 0.0f);
    if (c_size.x <= 0.0f || c_size.y <= 0.0f || cell_w <= 0.0f || cell_h <= 0.0f) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    OverflowGlyph ov = overflows[instance_id];
    uint logical_row = 0u;
    bool found_row = false;
    for (uint r = 0u; r < uniforms.rows; r++) {
        if (row_slots[r] == uint(ov.row_slot)) {
            logical_row = r;
            found_row = true;
            break;
        }
    }
    if (!found_row || uint(ov.col) >= uniforms.cols) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    uint atlas_page = ov.flags & 0xFFu;
    uint raw_span = (ov.flags >> 8u) & 0x3u;
    uint col_span = clamp(raw_span == 0u ? 1u : raw_span, 1u, 3u);
    bool is_polychrome = ((ov.flags >> 10u) & 0x1u) != 0u;

    uint page_cap = is_polychrome ? uniforms.poly_atlas_pages : uniforms.mono_atlas_pages;
    if (ov.glyph_rect[2] == 0u || ov.glyph_rect[3] == 0u ||
        page_cap == 0u || atlas_page >= page_cap) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    float2 cell_origin = float2(
        uniforms.origin_x + float(ov.col) * cell_w,
        uniforms.origin_y + float(logical_row) * cell_h
    );
    float2 glyph_origin = cell_origin + float2(float(ov.glyph_offset[0]), float(ov.glyph_offset[1]));
    float2 glyph_size = float2(float(ov.glyph_rect[2]), float(ov.glyph_rect[3]));

    float2 unit = grid_unit_vertex(vertex_id);
    float2 pos = glyph_origin + unit * glyph_size;
    float2 vp = max(float2(uniforms.viewport_width, uniforms.viewport_height), float2(1.0f));
    float2 ndc = (pos / vp) * float2(2.0f, -2.0f) + float2(-1.0f, 1.0f);

    float2 atlas_size = is_polychrome
        ? max(float2(uniforms.poly_atlas_width, uniforms.poly_atlas_height), float2(1.0f))
        : max(float2(uniforms.mono_atlas_width, uniforms.mono_atlas_height), float2(1.0f));
    float2 tile_uv = (float2(float(ov.glyph_rect[0]), float(ov.glyph_rect[1])) + unit * glyph_size) / atlas_size;

    float span_left = max(cell_origin.x, uniforms.clip[0]);
    float span_right = min(cell_origin.x + float(col_span) * cell_w, uniforms.clip[0] + c_size.x);

    out.position = float4(ndc, 0.0f, 1.0f);
    out.uv = clamp(tile_uv, float2(0.0f), float2(1.0f));
    out.color = grid_unpack_rgba(uchar4(ov.fg_rgba[0], ov.fg_rgba[1], ov.fg_rgba[2], ov.fg_rgba[3]));
    out.atlas_page = min(atlas_page, page_cap - 1u);
    out.polychrome = is_polychrome ? 1u : 0u;
    out.valid = (span_right > span_left) ? 1u : 0u;

    out.clip_distance[0] = pos.x - span_left;
    out.clip_distance[1] = span_right - pos.x;
    out.clip_distance[2] = pos.y - uniforms.clip[1];
    out.clip_distance[3] = (uniforms.clip[1] + c_size.y) - pos.y;
    return out;
}

struct GridDecorationOut {
    float4 position [[position]];
    float4 color [[flat]];
    uint decoration_id [[flat]];
    uint valid [[flat]];
    float clip_distance [[clip_distance]][4];
};

struct GridDecorationIn {
    float4 position [[position]];
    float4 color [[flat]];
    uint decoration_id [[flat]];
    uint valid [[flat]];
};

vertex GridDecorationOut grid_decoration_vertex(
    uint vertex_id [[vertex_id]],
    uint instance_id [[instance_id]],
    constant GridDecorationInstance *decorations [[buffer(0)]],
    constant MetalGridUniforms &uniforms [[buffer(2)]]
) {
    GridDecorationOut out;
    out.color = float4(0.0f);
    out.decoration_id = instance_id;
    out.valid = 0u;
    out.clip_distance[0] = -1.0f;
    out.clip_distance[1] = -1.0f;
    out.clip_distance[2] = -1.0f;
    out.clip_distance[3] = -1.0f;

    if (instance_id >= uniforms.decoration_count || vertex_id >= 6u) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    GridDecorationInstance d = decorations[instance_id];
    float2 d_size = max(float2(d.bounds[2], d.bounds[3]), float2(0.0f));
    float2 c_size = max(float2(uniforms.clip[2], uniforms.clip[3]), float2(0.0f));
    if (d_size.x <= 0.0f || d_size.y <= 0.0f || c_size.x <= 0.0f || c_size.y <= 0.0f) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    float2 unit = grid_unit_vertex(vertex_id);
    float2 pos = float2(d.bounds[0], d.bounds[1]) + unit * d_size;
    float2 vp = max(float2(uniforms.viewport_width, uniforms.viewport_height), float2(1.0f));
    float2 ndc = (pos / vp) * float2(2.0f, -2.0f) + float2(-1.0f, 1.0f);

    out.position = float4(ndc, 0.0f, 1.0f);
    float4 deco_srgb = grid_unpack_rgba(uchar4(d.color_rgba[0], d.color_rgba[1], d.color_rgba[2], d.color_rgba[3]));
    out.color = float4(grid_srgb_to_linear(deco_srgb.rgb), deco_srgb.a);
    out.valid = 1u;
    out.clip_distance[0] = pos.x - uniforms.clip[0];
    out.clip_distance[1] = (uniforms.clip[0] + c_size.x) - pos.x;
    out.clip_distance[2] = pos.y - uniforms.clip[1];
    out.clip_distance[3] = (uniforms.clip[1] + c_size.y) - pos.y;
    return out;
}

fragment float4 grid_decoration_fragment(
    GridDecorationIn in [[stage_in]],
    constant GridDecorationInstance *decorations [[buffer(0)]],
    constant MetalGridUniforms &uniforms [[buffer(2)]]
) {
    if (in.valid == 0u || in.decoration_id >= uniforms.decoration_count) {
        return float4(0.0f);
    }

    GridDecorationInstance d = decorations[in.decoration_id];
    float2 local = in.position.xy - float2(d.bounds[0], d.bounds[1]);
    float w = max(d.bounds[2], 1.0f);
    float h = max(d.bounds[3], 1.0f);

    if (d.kind == 1u) {
        // Double underline: top and bottom bands.
        float band = max(1.0f, h * 0.25f);
        if (local.y > band && local.y < (h - band)) {
            return float4(0.0f);
        }
        return in.color;
    } else if (d.kind == 2u) {
        // Curly/wavy underline.
        float thickness = max(1.0f, h * 0.25f);
        float half_t = thickness * 0.5f;
        float2 st = (local / h) - float2(0.0f, 0.5f);
        float freq = (M_PI_F * 2.0f * thickness) / h;
        float amp = (thickness * 0.8f) / h;
        float sine = sin(st.x * freq) * amp;
        float dsine = cos(st.x * freq) * amp * freq;
        float dist_px = ((st.y - sine) / sqrt(1.0f + dsine * dsine)) * h;
        float alpha = clamp(0.5f - max(-(dist_px + half_t), dist_px - half_t), 0.0f, 1.0f);
        return float4(in.color.rgb, in.color.a * alpha);
    } else if (d.kind == 3u) {
        // Dotted underline.
        float period = max(2.0f, h * 2.0f);
        if (fmod(local.x, period) > period * 0.5f) {
            return float4(0.0f);
        }
        return in.color;
    } else if (d.kind == 4u) {
        // Dashed underline.
        float period = max(4.0f, h * 4.0f);
        if (fmod(local.x, period) > period * 0.65f) {
            return float4(0.0f);
        }
        return in.color;
    } else if (d.kind == 7u) {
        // Hollow box cursor outline.
        float t = max(1.0f, min(2.0f, min(w, h) * 0.2f));
        if (local.x >= t && local.x <= (w - t) && local.y >= t && local.y <= (h - t)) {
            return float4(0.0f);
        }
        return in.color;
    }

    // Solid single underline (0), strikethrough (5), bar cursor (6).
    return in.color;
}
