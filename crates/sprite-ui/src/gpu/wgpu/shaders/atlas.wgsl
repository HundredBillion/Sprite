@group(1) @binding(0) var mono_atlas: texture_2d_array<f32>;
@group(1) @binding(1) var color_atlas: texture_2d_array<f32>;
@group(1) @binding(2) var atlas_sampler: sampler;

// `texel` is a position in the atlas page. `tint` is straight sRGB.
fn glyph_color(texel: vec2<f32>, page: u32, polychrome: bool, tint: vec4<f32>) -> vec4<f32> {
    if polychrome {
        if page >= textureNumLayers(color_atlas) {
            return vec4<f32>(0.0);
        }
        let uv = texel / vec2<f32>(textureDimensions(color_atlas));
        return textureSampleLevel(color_atlas, atlas_sampler, uv, page, 0.0);
    }
    if page >= textureNumLayers(mono_atlas) {
        return vec4<f32>(0.0);
    }
    let uv = texel / vec2<f32>(textureDimensions(mono_atlas));
    let coverage = textureSampleLevel(mono_atlas, atlas_sampler, uv, page, 0.0).r;
    let alpha = tint.a * text_coverage(coverage, tint.rgb);
    return vec4<f32>(srgb_to_linear(tint.rgb) * alpha, alpha);
}
