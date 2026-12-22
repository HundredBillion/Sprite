#include "common.metal"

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
    out.color = hsla_to_linear_premul(
        uniforms.color_hsla[0],
        uniforms.color_hsla[1],
        uniforms.color_hsla[2],
        uniforms.color_hsla[3]
    );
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
