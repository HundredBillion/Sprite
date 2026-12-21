#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct MetalPathUniforms {
    float viewport_width;
    float viewport_height;
    uint vertex_count;
    uint _pad;
    float clip[4];
    float color_hsla[4];
};

struct MetalPathVertex {
    float x;
    float y;
};

static inline float4 path_hsla_to_rgba(float h_in, float s_in, float l_in, float a_in) {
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

static inline float path_srgb_channel_to_linear(float c) {
    c = clamp(c, 0.0f, 1.0f);
    return (c <= 0.04045f) ? (c / 12.92f) : pow((c + 0.055f) / 1.055f, 2.4f);
}

static inline float3 path_srgb_to_linear(float3 color) {
    return float3(
        path_srgb_channel_to_linear(color.r),
        path_srgb_channel_to_linear(color.g),
        path_srgb_channel_to_linear(color.b)
    );
}

struct PathVertexOut {
    float4 position [[position]];
    float4 color [[flat]];
    uint valid [[flat]];
    float clip_distance [[clip_distance]][4];
};

struct PathFragmentIn {
    float4 position [[position]];
    float4 color [[flat]];
    uint valid [[flat]];
};

vertex PathVertexOut path_vertex(
    uint vertex_id [[vertex_id]],
    constant MetalPathVertex *vertices [[buffer(0)]],
    constant MetalPathUniforms &uniforms [[buffer(1)]]
) {
    PathVertexOut out;
    out.color = float4(0.0f);
    out.valid = 0u;
    out.clip_distance[0] = -1.0f;
    out.clip_distance[1] = -1.0f;
    out.clip_distance[2] = -1.0f;
    out.clip_distance[3] = -1.0f;

    if (vertex_id >= uniforms.vertex_count) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    float2 c_size = max(float2(uniforms.clip[2], uniforms.clip[3]), float2(0.0f));
    if (c_size.x <= 0.0f || c_size.y <= 0.0f) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    MetalPathVertex v = vertices[vertex_id];
    float2 pos = float2(v.x, v.y);
    float2 vp = max(float2(uniforms.viewport_width, uniforms.viewport_height), float2(1.0f));
    float2 ndc = (pos / vp) * float2(2.0f, -2.0f) + float2(-1.0f, 1.0f);

    out.position = float4(ndc, 0.0f, 1.0f);
    float4 rgba = path_hsla_to_rgba(
        uniforms.color_hsla[0],
        uniforms.color_hsla[1],
        uniforms.color_hsla[2],
        uniforms.color_hsla[3]
    );
    out.color = float4(path_srgb_to_linear(rgba.rgb), rgba.a);
    out.valid = 1u;
    out.clip_distance[0] = pos.x - uniforms.clip[0];
    out.clip_distance[1] = (uniforms.clip[0] + c_size.x) - pos.x;
    out.clip_distance[2] = pos.y - uniforms.clip[1];
    out.clip_distance[3] = (uniforms.clip[1] + c_size.y) - pos.y;
    return out;
}

fragment float4 path_fragment(PathFragmentIn in [[stage_in]]) {
    if (in.valid == 0u) {
        return float4(0.0f);
    }
    return in.color;
}
