#ifndef SPRITE_COMMON_METAL
#define SPRITE_COMMON_METAL

#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

// Once-per-frame uniform payload shared by quad, underline, shadow, glyph, and sprite shaders.
// Exact 64-byte layout matching Rust #[repr(C)] MetalFrameUniforms.
struct MetalFrameUniforms {
    float viewport_width;
    float viewport_height;
    uint mono_atlas_pages;
    uint poly_atlas_pages;
    float mono_atlas_width;
    float mono_atlas_height;
    float poly_atlas_width;
    float poly_atlas_height;
    float grayscale_enhanced_contrast;
    float _pad0;
    float _pad1;
    float _pad2;
    float gamma_ratios[4];
};

static inline float srgb_channel_to_linear(float c) {
    c = clamp(c, 0.0f, 1.0f);
    return (c <= 0.04045f) ? (c / 12.92f) : pow((c + 0.055f) / 1.055f, 2.4f);
}

static inline float3 srgb_to_linear(float3 color) {
    return float3(
        srgb_channel_to_linear(color.r),
        srgb_channel_to_linear(color.g),
        srgb_channel_to_linear(color.b)
    );
}

static inline float4 hsla_to_srgb(float h_in, float s_in, float l_in, float a_in) {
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

static inline float4 hsla_to_linear_premul(float h_in, float s_in, float l_in, float a_in) {
    float4 srgb = hsla_to_srgb(h_in, s_in, l_in, a_in);
    float3 lin = srgb_to_linear(srgb.rgb);
    return float4(lin * srgb.a, srgb.a);
}

static inline float4 srgb_to_oklab(float4 color) {
    float3 lin = srgb_to_linear(color.rgb);
    float l = 0.4122214708f * lin.r + 0.5363325363f * lin.g + 0.0514459929f * lin.b;
    float m = 0.2119034982f * lin.r + 0.6806995451f * lin.g + 0.1073969566f * lin.b;
    float s = 0.0883024619f * lin.r + 0.2817188376f * lin.g + 0.6299787005f * lin.b;

    float l_ = pow(max(l, 0.0f), 1.0f / 3.0f);
    float m_ = pow(max(m, 0.0f), 1.0f / 3.0f);
    float s_ = pow(max(s, 0.0f), 1.0f / 3.0f);

    return float4(
        0.2104542553f * l_ + 0.7936177850f * m_ - 0.0040720468f * s_,
        1.9779984951f * l_ - 2.4285922050f * m_ + 0.4505937099f * s_,
        0.0259040371f * l_ + 0.7827717662f * m_ - 0.8086757660f * s_,
        color.a
    );
}

static inline float4 oklab_to_linear(float4 color) {
    float l_ = color.r + 0.3963377774f * color.g + 0.2158037573f * color.b;
    float m_ = color.r - 0.1055613458f * color.g - 0.0638541728f * color.b;
    float s_ = color.r - 0.0894841775f * color.g - 1.2914855480f * color.b;

    float l = l_ * l_ * l_;
    float m = m_ * m_ * m_;
    float s = s_ * s_ * s_;

    float3 linear_rgb = float3(
         4.0767416621f * l - 3.3077115913f * m + 0.2309699292f * s,
        -1.2684380046f * l + 2.6097574011f * m - 0.3413193965f * s,
        -0.0041960863f * l - 0.7034186147f * m + 1.7076147010f * s
    );
    return float4(max(linear_rgb, float3(0.0f)), color.a);
}

// Sprite v0.9.1 macOS text gamma and contrast correction curve.
static inline float apply_gamma_contrast(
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

#endif
