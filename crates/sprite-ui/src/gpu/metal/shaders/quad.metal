#include "common.metal"

struct MetalQuadUniforms {
    float viewport_width;
    float viewport_height;
    uint count;
    uint _pad;
};

struct MetalQuadInstance {
    float bounds[4];
    float clip[4];
    float corner_radii[4];
    float border_widths[4];
    uint background_tag;
    uint color_space;
    uint border_style;
    float gradient_angle;
    float solid_hsla[4];
    float stop0_hsla[4];
    float stop1_hsla[4];
    float stop0_pct;
    float stop1_pct;
    float border_hsla[4];
};

struct MetalUnderlineInstance {
    float bounds[4];
    float clip[4];
    float color_hsla[4];
    float thickness;
    uint wavy;
};

struct MetalShadowInstance {
    float bounds[4];
    float clip[4];
    float corner_radii[4];
    float color_hsla[4];
    float blur_radius;
    float _pad[3];
};

static inline float2 quad_unit_vertex(uint vid) {
    switch (vid) {
        case 0u: return float2(0.0f, 0.0f);
        case 1u: return float2(1.0f, 0.0f);
        case 2u: return float2(0.0f, 1.0f);
        case 3u: return float2(1.0f, 0.0f);
        case 4u: return float2(1.0f, 1.0f);
        default: return float2(0.0f, 1.0f);
    }
}

static inline float quad_pick_corner_radius(float2 center_to_point, float4 radii) {
    if (center_to_point.x < 0.0f) {
        return center_to_point.y < 0.0f ? radii.x : radii.w;
    } else {
        return center_to_point.y < 0.0f ? radii.y : radii.z;
    }
}

static inline float quad_sdf_impl(float2 corner_center_to_point, float corner_radius) {
    if (corner_radius <= 0.0f) {
        return max(corner_center_to_point.x, corner_center_to_point.y);
    }
    float signed_dist = length(max(float2(0.0f), corner_center_to_point)) +
                        min(0.0f, max(corner_center_to_point.x, corner_center_to_point.y));
    return signed_dist - corner_radius;
}

static inline float quad_quarter_ellipse_sdf(float2 pt, float2 radii) {
    if (radii.x <= 0.0f || radii.y <= 0.0f) {
        return -max(pt.x, pt.y);
    }
    float2 p = max(pt, float2(0.0f));
    float2 inv = float2(1.0f / max(radii.x, 1e-4f), 1.0f / max(radii.y, 1e-4f));
    float d = length(p * inv) - 1.0f;
    return -d * min(radii.x, radii.y);
}

static inline float4 quad_over(float4 below, float4 above) {
    return above + below * (1.0f - above.a);
}

struct QuadVertexOut {
    float4 position [[position]];
    uint quad_id [[flat]];
    uint valid [[flat]];
    float4 border_color [[flat]];
    float4 solid_color [[flat]];
    float4 stop0_color [[flat]];
    float4 stop1_color [[flat]];
    float clip_distance [[clip_distance]][4];
};

struct QuadFragmentIn {
    float4 position [[position]];
    uint quad_id [[flat]];
    uint valid [[flat]];
    float4 border_color [[flat]];
    float4 solid_color [[flat]];
    float4 stop0_color [[flat]];
    float4 stop1_color [[flat]];
};

vertex QuadVertexOut quad_vertex(
    uint vertex_id [[vertex_id]],
    uint instance_id [[instance_id]],
    constant MetalQuadInstance *quads [[buffer(0)]],
    constant MetalQuadUniforms &uniforms [[buffer(1)]]
) {
    QuadVertexOut out;
    out.quad_id = instance_id;
    out.valid = 0u;
    out.border_color = float4(0.0f);
    out.solid_color = float4(0.0f);
    out.stop0_color = float4(0.0f);
    out.stop1_color = float4(0.0f);
    out.clip_distance[0] = -1.0f;
    out.clip_distance[1] = -1.0f;
    out.clip_distance[2] = -1.0f;
    out.clip_distance[3] = -1.0f;

    if (instance_id >= uniforms.count || vertex_id >= 6u) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    MetalQuadInstance q = quads[instance_id];
    float2 q_size = max(float2(q.bounds[2], q.bounds[3]), float2(0.0f));
    float2 c_size = max(float2(q.clip[2], q.clip[3]), float2(0.0f));
    if (q_size.x <= 0.0f || q_size.y <= 0.0f || c_size.x <= 0.0f || c_size.y <= 0.0f) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    float2 unit = quad_unit_vertex(vertex_id);
    float2 pos = float2(q.bounds[0], q.bounds[1]) + unit * q_size;
    float2 vp = max(float2(uniforms.viewport_width, uniforms.viewport_height), float2(1.0f));
    float2 ndc = (pos / vp) * float2(2.0f, -2.0f) + float2(-1.0f, 1.0f);

    out.position = float4(ndc, 0.0f, 1.0f);
    out.valid = 1u;
    out.border_color = hsla_to_linear_premul(q.border_hsla[0], q.border_hsla[1], q.border_hsla[2], q.border_hsla[3]);
    out.solid_color = hsla_to_linear_premul(q.solid_hsla[0], q.solid_hsla[1], q.solid_hsla[2], q.solid_hsla[3]);
    float4 c0 = hsla_to_srgb(q.stop0_hsla[0], q.stop0_hsla[1], q.stop0_hsla[2], q.stop0_hsla[3]);
    float4 c1 = hsla_to_srgb(q.stop1_hsla[0], q.stop1_hsla[1], q.stop1_hsla[2], q.stop1_hsla[3]);
    if (q.background_tag == 1u && q.color_space == 1u) {
        c0 = srgb_to_oklab(c0);
        c1 = srgb_to_oklab(c1);
    }
    out.stop0_color = c0;
    out.stop1_color = c1;

    out.clip_distance[0] = pos.x - q.clip[0];
    out.clip_distance[1] = (q.clip[0] + c_size.x) - pos.x;
    out.clip_distance[2] = pos.y - q.clip[1];
    out.clip_distance[3] = (q.clip[1] + c_size.y) - pos.y;
    return out;
}

fragment float4 quad_fragment(
    QuadFragmentIn in [[stage_in]],
    constant MetalQuadInstance *quads [[buffer(0)]],
    constant MetalQuadUniforms &uniforms [[buffer(1)]]
) {
    if (in.valid == 0u || in.quad_id >= uniforms.count) {
        return float4(0.0f);
    }

    MetalQuadInstance q = quads[in.quad_id];
    float2 q_origin = float2(q.bounds[0], q.bounds[1]);
    float2 q_size = max(float2(q.bounds[2], q.bounds[3]), float2(1e-4f));

    float4 bg = in.solid_color;
    if (q.background_tag == 1u) {
        float rad = (fmod(q.gradient_angle, 360.0f) - 90.0f) * (M_PI_F / 180.0f);
        float2 dir = float2(cos(rad), sin(rad));
        if (q_size.x > q_size.y) {
            dir.y *= q_size.y / q_size.x;
        } else {
            dir.x *= q_size.x / q_size.y;
        }
        float2 half_sz = q_size * 0.5f;
        float2 center = q_origin + half_sz;
        float2 rel = in.position.xy - center;
        float len_dir = max(length(dir), 1e-5f);
        float t = dot(rel, dir) / len_dir;
        if (fabs(dir.x) > fabs(dir.y)) {
            t = (t + half_sz.x) / q_size.x;
        } else {
            t = (t + half_sz.y) / q_size.y;
        }
        float denom = q.stop1_pct - q.stop0_pct;
        if (fabs(denom) > 1e-5f) {
            t = clamp((t - q.stop0_pct) / denom, 0.0f, 1.0f);
        } else {
            t = clamp(t, 0.0f, 1.0f);
        }
        float4 mixed = mix(in.stop0_color, in.stop1_color, t);
        float4 bg_lin = (q.color_space == 1u)
            ? oklab_to_linear(mixed)
            : float4(srgb_to_linear(mixed.rgb), mixed.a);
        bg = float4(bg_lin.rgb * bg_lin.a, bg_lin.a);
    } else if (q.background_tag == 2u) {
        float h_enc = max(q.gradient_angle, 1.0f);
        float pattern_w = max((h_enc / 65535.0f) / 255.0f, 1.0f);
        float pattern_i = max(fmod(h_enc, 65535.0f) / 255.0f, 1.0f);
        float pattern_h = pattern_w + pattern_i;
        float angle = M_PI_F * 0.25f;
        float period = max(pattern_h * sin(angle), 1e-4f);
        float s = sin(angle);
        float c = cos(angle);
        float2 rel = in.position.xy - q_origin;
        float rx = c * rel.x - s * rel.y;
        float pat = fmod(fabs(rx), period);
        float dist = min(pat, period - pat) - period * (pattern_w / pattern_h) * 0.5f;
        bg *= clamp(0.5f - dist, 0.0f, 1.0f);
    }

    float max_r = 0.5f * min(q_size.x, q_size.y);
    float4 radii = clamp(
        float4(q.corner_radii[0], q.corner_radii[1], q.corner_radii[2], q.corner_radii[3]),
        float4(0.0f),
        float4(max_r)
    );
    float4 borders = max(
        float4(q.border_widths[0], q.border_widths[1], q.border_widths[2], q.border_widths[3]),
        float4(0.0f)
    );

    bool unrounded = (radii.x == 0.0f && radii.y == 0.0f && radii.z == 0.0f && radii.w == 0.0f);
    if (unrounded && borders.x == 0.0f && borders.y == 0.0f && borders.z == 0.0f && borders.w == 0.0f) {
        return bg;
    }

    float2 half_size = q_size * 0.5f;
    float2 center_to_point = (in.position.xy - q_origin) - half_size;
    float corner_radius = quad_pick_corner_radius(center_to_point, radii);
    float2 border = float2(
        center_to_point.x < 0.0f ? borders.w : borders.y,
        center_to_point.y < 0.0f ? borders.x : borders.z
    );
    const float aa = 0.5f;
    float2 reduced_border = float2(
        border.x == 0.0f ? -aa : border.x,
        border.y == 0.0f ? -aa : border.y
    );

    float2 corner_to_point = fabs(center_to_point) - half_size;
    float2 corner_center_to_point = corner_to_point + corner_radius;
    float outer_sdf = quad_sdf_impl(corner_center_to_point, corner_radius);

    float2 straight_inner = corner_to_point + reduced_border;
    float inner_sdf = 0.0f;
    if (corner_center_to_point.x <= 0.0f || corner_center_to_point.y <= 0.0f) {
        inner_sdf = -max(straight_inner.x, straight_inner.y);
    } else if (straight_inner.x > 0.0f || straight_inner.y > 0.0f) {
        inner_sdf = -1.0f;
    } else if (reduced_border.x == reduced_border.y) {
        inner_sdf = -(outer_sdf + reduced_border.x);
    } else {
        float2 e_radii = max(float2(0.0f), float2(corner_radius) - reduced_border);
        inner_sdf = quad_quarter_ellipse_sdf(corner_center_to_point, e_radii);
    }

    float border_sdf = max(inner_sdf, outer_sdf);
    float4 color = bg;
    if (border_sdf < aa) {
        float4 bc = in.border_color;
        if (q.border_style == 1u) {
            float bw = max(max(border.x, border.y), 1.0f);
            float t = fmod(in.position.x + in.position.y, bw * 3.0f);
            if (t > bw * 2.0f) {
                bc = float4(0.0f);
            }
        }
        if (bc.a > 0.0f) {
            float2 d = float2(outer_sdf, border_sdf);
            float2 b_aa = clamp(0.5f - d, 0.0f, 1.0f);
            bc *= b_aa.y;
            color = quad_over(color, bc);
            return color * b_aa.x;
        }
    }

    float outer_alpha = clamp(0.5f - outer_sdf, 0.0f, 1.0f);
    return color * outer_alpha;
}

struct UnderlineVertexOut {
    float4 position [[position]];
    uint underline_id [[flat]];
    uint valid [[flat]];
    float4 color [[flat]];
    float clip_distance [[clip_distance]][4];
};

struct UnderlineFragmentIn {
    float4 position [[position]];
    uint underline_id [[flat]];
    uint valid [[flat]];
    float4 color [[flat]];
};

vertex UnderlineVertexOut underline_vertex(
    uint vertex_id [[vertex_id]],
    uint instance_id [[instance_id]],
    constant MetalUnderlineInstance *underlines [[buffer(0)]],
    constant MetalQuadUniforms &uniforms [[buffer(1)]]
) {
    UnderlineVertexOut out;
    out.underline_id = instance_id;
    out.valid = 0u;
    out.color = float4(0.0f);
    out.clip_distance[0] = -1.0f;
    out.clip_distance[1] = -1.0f;
    out.clip_distance[2] = -1.0f;
    out.clip_distance[3] = -1.0f;

    if (instance_id >= uniforms.count || vertex_id >= 6u) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    MetalUnderlineInstance u = underlines[instance_id];
    float2 u_size = max(float2(u.bounds[2], u.bounds[3]), float2(0.0f));
    float2 c_size = max(float2(u.clip[2], u.clip[3]), float2(0.0f));
    if (u_size.x <= 0.0f || u_size.y <= 0.0f || c_size.x <= 0.0f || c_size.y <= 0.0f) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    float2 unit = quad_unit_vertex(vertex_id);
    float2 pos = float2(u.bounds[0], u.bounds[1]) + unit * u_size;
    float2 vp = max(float2(uniforms.viewport_width, uniforms.viewport_height), float2(1.0f));
    float2 ndc = (pos / vp) * float2(2.0f, -2.0f) + float2(-1.0f, 1.0f);

    out.position = float4(ndc, 0.0f, 1.0f);
    out.valid = 1u;
    out.color = hsla_to_linear_premul(u.color_hsla[0], u.color_hsla[1], u.color_hsla[2], u.color_hsla[3]);
    out.clip_distance[0] = pos.x - u.clip[0];
    out.clip_distance[1] = (u.clip[0] + c_size.x) - pos.x;
    out.clip_distance[2] = pos.y - u.clip[1];
    out.clip_distance[3] = (u.clip[1] + c_size.y) - pos.y;
    return out;
}

fragment float4 underline_fragment(
    UnderlineFragmentIn in [[stage_in]],
    constant MetalUnderlineInstance *underlines [[buffer(0)]],
    constant MetalQuadUniforms &uniforms [[buffer(1)]]
) {
    if (in.valid == 0u || in.underline_id >= uniforms.count) {
        return float4(0.0f);
    }

    MetalUnderlineInstance u = underlines[in.underline_id];
    if (u.wavy == 0u) {
        return in.color;
    }

    float h = max(u.bounds[3], 1.0f);
    float thickness = max(u.thickness, 0.5f);
    float half_t = thickness * 0.5f;
    float2 st = ((in.position.xy - float2(u.bounds[0], u.bounds[1])) / h) - float2(0.0f, 0.5f);
    float freq = (M_PI_F * 2.0f * thickness) / h;
    float amp = (thickness * 0.8f) / h;
    float sine = sin(st.x * freq) * amp;
    float dsine = cos(st.x * freq) * amp * freq;
    float dist = (st.y - sine) / sqrt(1.0f + dsine * dsine);
    float dist_px = dist * h;
    float alpha = clamp(0.5f - max(-(dist_px + half_t), dist_px - half_t), 0.0f, 1.0f);
    return in.color * alpha;
}

// Analytical Gaussian-blurred rounded rectangle shadow (Evan Wallace / GPUI formulation).
static inline float2 shadow_erf(float2 x) {
    float2 s = sign(x);
    float2 a = fabs(x);
    float2 t = 1.0f + (0.278393f + (0.230389f + 0.078108f * (a * a)) * a) * a;
    float2 t2 = t * t;
    return s - s / (t2 * t2);
}

static inline float shadow_blur_along_x(float x, float y, float sigma, float corner, float2 half_size) {
    float delta = min(half_size.y - corner - fabs(y), 0.0f);
    float curved = half_size.x - corner + sqrt(max(0.0f, corner * corner - delta * delta));
    float2 integral = 0.5f + 0.5f * shadow_erf((x + float2(-curved, curved)) * (sqrt(0.5f) / sigma));
    return integral.y - integral.x;
}

struct ShadowVertexOut {
    float4 position [[position]];
    uint shadow_id [[flat]];
    uint valid [[flat]];
    float4 color [[flat]];
    float clip_distance [[clip_distance]][4];
};

struct ShadowFragmentIn {
    float4 position [[position]];
    uint shadow_id [[flat]];
    uint valid [[flat]];
    float4 color [[flat]];
};

vertex ShadowVertexOut shadow_vertex(
    uint vertex_id [[vertex_id]],
    uint instance_id [[instance_id]],
    constant MetalShadowInstance *shadows [[buffer(0)]],
    constant MetalQuadUniforms &uniforms [[buffer(1)]]
) {
    ShadowVertexOut out;
    out.shadow_id = instance_id;
    out.valid = 0u;
    out.color = float4(0.0f);
    out.clip_distance[0] = -1.0f;
    out.clip_distance[1] = -1.0f;
    out.clip_distance[2] = -1.0f;
    out.clip_distance[3] = -1.0f;

    if (instance_id >= uniforms.count || vertex_id >= 6u) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    MetalShadowInstance s = shadows[instance_id];
    float2 s_size = max(float2(s.bounds[2], s.bounds[3]), float2(0.0f));
    float2 c_size = max(float2(s.clip[2], s.clip[3]), float2(0.0f));
    if (s_size.x <= 0.0f || s_size.y <= 0.0f || c_size.x <= 0.0f || c_size.y <= 0.0f) {
        out.position = float4(2.0f, 2.0f, 0.0f, 1.0f);
        return out;
    }

    float margin = 3.0f * max(s.blur_radius, 0.0f);
    float2 expanded_origin = float2(s.bounds[0], s.bounds[1]) - float2(margin);
    float2 expanded_size = s_size + float2(margin * 2.0f);

    float2 unit = quad_unit_vertex(vertex_id);
    float2 pos = expanded_origin + unit * expanded_size;
    float2 vp = max(float2(uniforms.viewport_width, uniforms.viewport_height), float2(1.0f));
    float2 ndc = (pos / vp) * float2(2.0f, -2.0f) + float2(-1.0f, 1.0f);

    out.position = float4(ndc, 0.0f, 1.0f);
    out.valid = 1u;
    out.color = hsla_to_linear_premul(s.color_hsla[0], s.color_hsla[1], s.color_hsla[2], s.color_hsla[3]);

    out.clip_distance[0] = pos.x - s.clip[0];
    out.clip_distance[1] = (s.clip[0] + c_size.x) - pos.x;
    out.clip_distance[2] = pos.y - s.clip[1];
    out.clip_distance[3] = (s.clip[1] + c_size.y) - pos.y;
    return out;
}

fragment float4 shadow_fragment(
    ShadowFragmentIn in [[stage_in]],
    constant MetalShadowInstance *shadows [[buffer(0)]],
    constant MetalQuadUniforms &uniforms [[buffer(1)]]
) {
    if (in.valid == 0u || in.shadow_id >= uniforms.count) {
        return float4(0.0f);
    }

    MetalShadowInstance s = shadows[in.shadow_id];
    float2 origin = float2(s.bounds[0], s.bounds[1]);
    float2 sz = float2(s.bounds[2], s.bounds[3]);
    float2 half_size = sz * 0.5f;
    float2 center = origin + half_size;
    float2 center_to_point = in.position.xy - center;

    float4 radii = float4(s.corner_radii[0], s.corner_radii[1], s.corner_radii[2], s.corner_radii[3]);
    float corner_radius = clamp(quad_pick_corner_radius(center_to_point, radii), 0.0f, min(half_size.x, half_size.y));

    float sigma = max(s.blur_radius, 0.0f);
    if (sigma <= 0.5f) {
        float2 corner_to_point = fabs(center_to_point) - half_size + float2(corner_radius);
        float outer_sdf = quad_sdf_impl(corner_to_point, corner_radius);
        float alpha = clamp(0.5f - outer_sdf, 0.0f, 1.0f);
        return in.color * alpha;
    }

    float low = max(center_to_point.y - 3.0f * sigma, -half_size.y);
    float high = min(center_to_point.y + 3.0f * sigma, half_size.y);
    if (low >= high) {
        return float4(0.0f);
    }

    float step = (high - low) / 12.0f;
    float inv_2sigma2 = 0.5f / (sigma * sigma);
    float norm = 1.0f / (sqrt(2.0f * M_PI_F) * sigma);
    float sum = 0.0f;
    for (int i = 0; i < 12; ++i) {
        float y = low + (float(i) + 0.5f) * step;
        float dy = center_to_point.y - y;
        float weight = exp(-(dy * dy) * inv_2sigma2) * norm * step;
        sum += shadow_blur_along_x(center_to_point.x, y, sigma, corner_radius, half_size) * weight;
    }
    return in.color * clamp(sum, 0.0f, 1.0f);
}
