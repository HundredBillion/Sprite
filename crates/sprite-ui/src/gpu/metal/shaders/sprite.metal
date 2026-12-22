#include "common.metal"

struct MetalSpriteUniforms {
    float viewport_width;
    float viewport_height;
    uint count;
    uint _pad;
};

struct MetalSpriteInstance {
    float bounds[4];
    float clip[4];
    float source_uv[4];
    float corner_radii[4];
    float opacity;
    uint grayscale;
};

static inline float2 sprite_unit_vertex(uint vid) {
    switch (vid) {
        case 0u: return float2(0.0f, 0.0f);
        case 1u: return float2(1.0f, 0.0f);
        case 2u: return float2(0.0f, 1.0f);
        case 3u: return float2(1.0f, 0.0f);
        case 4u: return float2(1.0f, 1.0f);
        default: return float2(0.0f, 1.0f);
    }
}

static inline float sprite_pick_corner_radius(float2 center_to_point, float4 radii) {
    if (center_to_point.x < 0.0f) {
        return center_to_point.y < 0.0f ? radii.x : radii.w;
    } else {
        return center_to_point.y < 0.0f ? radii.y : radii.z;
    }
}

static inline float sprite_quad_sdf(float2 point, float2 origin, float2 size, float4 radii) {
    float2 half_size = size * 0.5f;
    float2 center = origin + half_size;
    float2 center_to_point = point - center;
    float max_r = 0.5f * min(size.x, size.y);
    float corner_radius = clamp(sprite_pick_corner_radius(center_to_point, radii), 0.0f, max_r);
    float2 corner_to_point = fabs(center_to_point) - half_size;
    float2 corner_center = corner_to_point + corner_radius;
    if (corner_radius <= 0.0f) {
        return max(corner_center.x, corner_center.y);
    }
    return length(max(float2(0.0f), corner_center)) +
           min(0.0f, max(corner_center.x, corner_center.y)) -
           corner_radius;
}

struct SpriteVertexOut {
    float4 position [[position]];
    float2 uv;
    uint sprite_id [[flat]];
    uint valid [[flat]];
    float clip_distance [[clip_distance]][4];
};

struct SpriteFragmentIn {
    float4 position [[position]];
    float2 uv;
    uint sprite_id [[flat]];
    uint valid [[flat]];
};

vertex SpriteVertexOut sprite_vertex(
    uint vertex_id [[vertex_id]],
    uint instance_id [[instance_id]],
    constant MetalSpriteInstance *sprites [[buffer(0)]],
    constant MetalSpriteUniforms &uniforms [[buffer(1)]]
) {
    SpriteVertexOut out;
    out.uv = float2(0.0f);
    out.sprite_id = instance_id;
    out.valid = 0u;
    out.clip_distance[0] = -1.0f;
    out.clip_distance[1] = -1.0f;
    out.clip_distance[2] = -1.0f;
    out.clip_distance[3] = -1.0f;

    if (instance_id >= uniforms.count || vertex_id >= 6u) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    MetalSpriteInstance s = sprites[instance_id];
    float2 b_size = max(float2(s.bounds[2], s.bounds[3]), float2(0.0f));
    float2 c_size = max(float2(s.clip[2], s.clip[3]), float2(0.0f));
    if (b_size.x <= 0.0f || b_size.y <= 0.0f || c_size.x <= 0.0f || c_size.y <= 0.0f) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    float2 unit = sprite_unit_vertex(vertex_id);
    float2 pos = float2(s.bounds[0], s.bounds[1]) + unit * b_size;
    float2 vp = max(float2(uniforms.viewport_width, uniforms.viewport_height), float2(1.0f));
    float2 ndc = (pos / vp) * float2(2.0f, -2.0f) + float2(-1.0f, 1.0f);

    float2 uv0 = clamp(float2(s.source_uv[0], s.source_uv[1]), float2(0.0f), float2(1.0f));
    float2 uv1 = clamp(uv0 + max(float2(s.source_uv[2], s.source_uv[3]), float2(0.0f)), uv0, float2(1.0f));

    out.position = float4(ndc, 0.0f, 1.0f);
    out.uv = mix(uv0, uv1, unit);
    out.valid = 1u;

    out.clip_distance[0] = pos.x - s.clip[0];
    out.clip_distance[1] = (s.clip[0] + c_size.x) - pos.x;
    out.clip_distance[2] = pos.y - s.clip[1];
    out.clip_distance[3] = (s.clip[1] + c_size.y) - pos.y;
    return out;
}

fragment float4 sprite_fragment(
    SpriteFragmentIn in [[stage_in]],
    constant MetalSpriteInstance *sprites [[buffer(0)]],
    constant MetalSpriteUniforms &uniforms [[buffer(1)]],
    texture2d<float> sprite_tex [[texture(0)]]
) {
    if (in.valid == 0u || in.sprite_id >= uniforms.count) {
        return float4(0.0f);
    }

    MetalSpriteInstance s = sprites[in.sprite_id];
    constexpr sampler tex_sampler(mag_filter::linear, min_filter::linear, address::clamp_to_edge);
    float2 safe_uv = clamp(in.uv, float2(0.0f), float2(1.0f));
    float4 color = sprite_tex.sample(tex_sampler, safe_uv);

    if (s.grayscale != 0u) {
        float gray = 0.2126f * color.r + 0.7152f * color.g + 0.0722f * color.b;
        color.rgb = float3(gray);
    }

    float4 radii = max(
        float4(s.corner_radii[0], s.corner_radii[1], s.corner_radii[2], s.corner_radii[3]),
        float4(0.0f)
    );
    float sdf = sprite_quad_sdf(
        in.position.xy,
        float2(s.bounds[0], s.bounds[1]),
        max(float2(s.bounds[2], s.bounds[3]), float2(1e-4f)),
        radii
    );
    float opacity = clamp(s.opacity, 0.0f, 1.0f);
    float mask = clamp(0.5f - sdf, 0.0f, 1.0f);
    float eff_alpha = color.a * opacity * mask;
    return float4(color.rgb * eff_alpha, eff_alpha);
}
