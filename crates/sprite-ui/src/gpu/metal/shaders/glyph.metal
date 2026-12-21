#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct MetalGlyphUniforms {
    float viewport_width;
    float viewport_height;
    uint count;
    uint mono_atlas_pages;
    uint poly_atlas_pages;
    float mono_atlas_width;
    float mono_atlas_height;
    float poly_atlas_width;
    float poly_atlas_height;
    float grayscale_enhanced_contrast;
    float gamma_ratios[4];
};

struct MetalGlyphInstance {
    float bounds[4];
    float clip[4];
    float tile_rect[4];
    float color_hsla[4];
    uint atlas_page;
    uint polychrome;
};

static inline float2 glyph_unit_vertex(uint vid) {
    switch (vid) {
        case 0u: return float2(0.0f, 0.0f);
        case 1u: return float2(1.0f, 0.0f);
        case 2u: return float2(0.0f, 1.0f);
        case 3u: return float2(1.0f, 0.0f);
        case 4u: return float2(1.0f, 1.0f);
        default: return float2(0.0f, 1.0f);
    }
}

static inline float4 glyph_hsla_to_rgba(float h_in, float s_in, float l_in, float a_in) {
    float h = fmod(max(h_in, 0.0f), 1.0f) * 6.0f;
    float s = clamp(s_in, 0.0f, 1.0f);
    float l = clamp(l_in, 0.0f, 1.0f);
    float a = clamp(a_in, 0.0f, 1.0f);

    float c = (1.0f - fabs(2.0f * l - 1.0f)) * s;
    float x = c * (1.0f - fabs(fmod(h, 2.0f) - 1.0f));
    float m = l - c * 0.5f;

    float r = 0.0f;
    float g = 0.0f;
    float b = 0.0f;
    if (h >= 0.0f && h < 1.0f) {
        r = c; g = x;
    } else if (h >= 1.0f && h < 2.0f) {
        r = x; g = c;
    } else if (h >= 2.0f && h < 3.0f) {
        g = c; b = x;
    } else if (h >= 3.0f && h < 4.0f) {
        g = x; b = c;
    } else if (h >= 4.0f && h < 5.0f) {
        r = x; b = c;
    } else {
        r = c; b = x;
    }
    return float4(r + m, g + m, b + m, a);
}

static inline float glyph_srgb_channel_to_linear(float c) {
    c = clamp(c, 0.0f, 1.0f);
    return (c <= 0.04045f) ? (c / 12.92f) : pow((c + 0.055f) / 1.055f, 2.4f);
}

static inline float3 glyph_srgb_to_linear(float3 color) {
    return float3(
        glyph_srgb_channel_to_linear(color.r),
        glyph_srgb_channel_to_linear(color.g),
        glyph_srgb_channel_to_linear(color.b)
    );
}

// Sprite v0.9.1 macOS text gamma and contrast correction curve.
static inline float glyph_apply_gamma_contrast(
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

struct GlyphVertexOut {
    float4 position [[position]];
    float2 uv;
    float4 color [[flat]];
    uint atlas_page [[flat]];
    uint polychrome [[flat]];
    uint valid [[flat]];
    float clip_distance [[clip_distance]][4];
};

struct GlyphFragmentIn {
    float4 position [[position]];
    float2 uv;
    float4 color [[flat]];
    uint atlas_page [[flat]];
    uint polychrome [[flat]];
    uint valid [[flat]];
};

vertex GlyphVertexOut glyph_vertex(
    uint vertex_id [[vertex_id]],
    uint instance_id [[instance_id]],
    constant MetalGlyphInstance *glyphs [[buffer(0)]],
    constant MetalGlyphUniforms &uniforms [[buffer(1)]]
) {
    GlyphVertexOut out;
    out.uv = float2(0.0f);
    out.color = float4(0.0f);
    out.atlas_page = 0u;
    out.polychrome = 0u;
    out.valid = 0u;
    out.clip_distance[0] = -1.0f;
    out.clip_distance[1] = -1.0f;
    out.clip_distance[2] = -1.0f;
    out.clip_distance[3] = -1.0f;

    if (instance_id >= uniforms.count || vertex_id >= 6u) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    MetalGlyphInstance g = glyphs[instance_id];
    uint page_cap = g.polychrome != 0u ? uniforms.poly_atlas_pages : uniforms.mono_atlas_pages;
    if (page_cap == 0u || g.atlas_page >= page_cap) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    float2 g_size = max(float2(g.bounds[2], g.bounds[3]), float2(0.0f));
    float2 c_size = max(float2(g.clip[2], g.clip[3]), float2(0.0f));
    float2 tile_size = max(float2(g.tile_rect[2], g.tile_rect[3]), float2(0.0f));
    if (g_size.x <= 0.0f || g_size.y <= 0.0f || c_size.x <= 0.0f || c_size.y <= 0.0f ||
        tile_size.x <= 0.0f || tile_size.y <= 0.0f) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    float2 unit = glyph_unit_vertex(vertex_id);
    float2 pos = float2(g.bounds[0], g.bounds[1]) + unit * g_size;
    float2 vp = max(float2(uniforms.viewport_width, uniforms.viewport_height), float2(1.0f));
    float2 ndc = (pos / vp) * float2(2.0f, -2.0f) + float2(-1.0f, 1.0f);

    float2 atlas_size = g.polychrome != 0u
        ? max(float2(uniforms.poly_atlas_width, uniforms.poly_atlas_height), float2(1.0f))
        : max(float2(uniforms.mono_atlas_width, uniforms.mono_atlas_height), float2(1.0f));
    float2 tile_uv = (float2(g.tile_rect[0], g.tile_rect[1]) + unit * tile_size) / atlas_size;

    out.position = float4(ndc, 0.0f, 1.0f);
    out.uv = clamp(tile_uv, float2(0.0f), float2(1.0f));
    out.color = glyph_hsla_to_rgba(g.color_hsla[0], g.color_hsla[1], g.color_hsla[2], g.color_hsla[3]);
    out.atlas_page = min(g.atlas_page, page_cap - 1u);
    out.polychrome = g.polychrome;
    out.valid = 1u;

    out.clip_distance[0] = pos.x - g.clip[0];
    out.clip_distance[1] = (g.clip[0] + c_size.x) - pos.x;
    out.clip_distance[2] = pos.y - g.clip[1];
    out.clip_distance[3] = (g.clip[1] + c_size.y) - pos.y;
    return out;
}

fragment float4 glyph_fragment(
    GlyphFragmentIn in [[stage_in]],
    constant MetalGlyphUniforms &uniforms [[buffer(1)]],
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
    float corrected_a = glyph_apply_gamma_contrast(
        raw_a,
        in.color.rgb,
        uniforms.grayscale_enhanced_contrast,
        g_ratios
    );
    return float4(glyph_srgb_to_linear(in.color.rgb), in.color.a * corrected_a);
}
