//! What the shaders read. Each struct matches the one of the same name in
//! `shaders/`, whose `vec4` fields start at multiples of 16 bytes.

use bytemuck::{Pod, Zeroable};

use crate::geometry::{
    BackgroundTag, BorderStyle, Bounds, ColorSpace, Corners, Hsla, ScaledPixels,
};
use crate::gpu::{
    AtlasTextureKind, GlyphPrimitive, PathPrimitive, QuadPrimitive, ShadowPrimitive,
    TexturePlacementRef, UnderlinePrimitive,
};

// The text gamma and contrast of the Metal renderer, which are v0.9.1's.
const NORM13: f32 = (65536.0_f64 / (255.0 * 255.0) * 4.0) as f32;
const NORM24: f32 = (256.0_f64 / 255.0 * 4.0) as f32;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct FrameUniforms {
    viewport: [f32; 2],
    text_contrast: f32,
    pad: f32,
    text_gamma: [f32; 4],
}

impl FrameUniforms {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            viewport: [width as f32, height as f32],
            text_contrast: 1.0,
            pad: 0.0,
            text_gamma: [
                (0.1469 / 4.0) * NORM13,
                (-0.8911 / 4.0) * NORM24,
                (1.4644 / 4.0) * NORM13,
                (-0.3234 / 4.0) * NORM24,
            ],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct GridUniforms {
    pub origin: [f32; 2],
    pub cell: [f32; 2],
    pub clip: [f32; 4],
    pub rows: u32,
    pub cols: u32,
    pub first_row: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Quad {
    bounds: [f32; 4],
    clip: [f32; 4],
    corner_radii: [f32; 4],
    border_widths: [f32; 4],
    background: u32,
    color_space: u32,
    border_style: u32,
    angle_or_pattern: f32,
    solid: [f32; 4],
    stop0: [f32; 4],
    stop1: [f32; 4],
    border: [f32; 4],
    stop0_at: f32,
    stop1_at: f32,
    pad: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Shadow {
    bounds: [f32; 4],
    clip: [f32; 4],
    corner_radii: [f32; 4],
    color: [f32; 4],
    blur: f32,
    pad: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Underline {
    bounds: [f32; 4],
    clip: [f32; 4],
    color: [f32; 4],
    thickness: f32,
    wavy: u32,
    pad: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Glyph {
    bounds: [f32; 4],
    clip: [f32; 4],
    tile: [f32; 4],
    color: [f32; 4],
    page: u32,
    polychrome: u32,
    pad: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Sprite {
    bounds: [f32; 4],
    clip: [f32; 4],
    source: [f32; 4],
    opacity: f32,
    pad: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct PathVertex {
    clip: [f32; 4],
    color: [f32; 4],
    position: [f32; 2],
    pad: [f32; 2],
}

/// Returns `bounds` for a shader, or `None` if it covers nothing.
pub(super) fn rect(bounds: Bounds<ScaledPixels>) -> Option<[f32; 4]> {
    let rect = [
        bounds.origin.x.0,
        bounds.origin.y.0,
        bounds.size.width.0,
        bounds.size.height.0,
    ];
    (rect.iter().all(|side| side.is_finite()) && rect[2] > 0.0 && rect[3] > 0.0).then_some(rect)
}

const fn hsla(color: Hsla) -> [f32; 4] {
    [color.h, color.s, color.l, color.a]
}

const fn corners(radii: Corners<ScaledPixels>) -> [f32; 4] {
    [
        radii.top_left.0,
        radii.top_right.0,
        radii.bottom_right.0,
        radii.bottom_left.0,
    ]
}

const fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

impl Quad {
    pub fn new(quad: &QuadPrimitive) -> Option<Self> {
        let background = &quad.background;
        Some(Self {
            bounds: rect(quad.bounds)?,
            clip: rect(quad.clip)?,
            corner_radii: corners(quad.corner_radii),
            border_widths: [
                quad.border_widths.top.0,
                quad.border_widths.right.0,
                quad.border_widths.bottom.0,
                quad.border_widths.left.0,
            ],
            background: match background.tag {
                BackgroundTag::Solid => 0,
                BackgroundTag::LinearGradient => 1,
                BackgroundTag::PatternSlash => 2,
            },
            color_space: match background.color_space {
                ColorSpace::Srgb => 0,
                ColorSpace::Oklab => 1,
            },
            border_style: match quad.border_style {
                BorderStyle::Solid => 0,
                BorderStyle::Dashed => 1,
            },
            angle_or_pattern: background.gradient_angle_or_pattern_height,
            solid: hsla(background.solid),
            stop0: hsla(background.colors[0].color),
            stop1: hsla(background.colors[1].color),
            border: hsla(quad.border_color),
            stop0_at: background.colors[0].percentage,
            stop1_at: background.colors[1].percentage,
            pad: [0.0; 2],
        })
    }
}

impl Shadow {
    pub fn new(shadow: &ShadowPrimitive) -> Option<Self> {
        Some(Self {
            bounds: rect(shadow.bounds)?,
            clip: rect(shadow.clip)?,
            corner_radii: corners(shadow.corner_radii),
            color: hsla(shadow.color),
            blur: finite_or(shadow.blur_radius.0, 0.0).max(0.0),
            pad: [0.0; 3],
        })
    }
}

impl Underline {
    pub fn new(underline: &UnderlinePrimitive) -> Option<Self> {
        Some(Self {
            bounds: rect(underline.bounds)?,
            clip: rect(underline.clip)?,
            color: hsla(underline.color),
            thickness: finite_or(underline.thickness.0, 1.0),
            wavy: underline.wavy.into(),
            pad: [0.0; 2],
        })
    }
}

impl Glyph {
    pub fn new(glyph: &GlyphPrimitive) -> Option<Self> {
        let tile = glyph.tile.bounds;
        if tile.size.width.0 <= 0 || tile.size.height.0 <= 0 {
            return None;
        }
        Some(Self {
            bounds: rect(glyph.bounds)?,
            clip: rect(glyph.clip)?,
            tile: [
                tile.origin.x.0 as f32,
                tile.origin.y.0 as f32,
                tile.size.width.0 as f32,
                tile.size.height.0 as f32,
            ],
            color: hsla(glyph.color),
            page: glyph.tile.texture_id.index,
            polychrome: (glyph.tile.texture_id.kind == AtlasTextureKind::Polychrome).into(),
            pad: [0.0; 2],
        })
    }
}

/// Clamps one axis of a source rectangle to the image: its start and length.
fn source_axis(start: f32, length: f32) -> [f32; 2] {
    if !start.is_finite() || !length.is_finite() || length <= 0.0 {
        return [0.0; 2];
    }
    let from = start.clamp(0.0, 1.0);
    [from, (start + length).clamp(from, 1.0) - from]
}

impl Sprite {
    pub fn new(
        bounds: Bounds<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        source: Bounds<f32>,
        opacity: f32,
    ) -> Option<Self> {
        let [left, width] = source_axis(source.origin.x, source.size.width);
        let [top, height] = source_axis(source.origin.y, source.size.height);
        Some(Self {
            bounds: rect(bounds)?,
            clip: rect(clip)?,
            source: [left, top, width, height],
            opacity: finite_or(opacity, 0.0).clamp(0.0, 1.0),
            pad: [0.0; 3],
        })
    }

    pub fn placed(placement: &TexturePlacementRef) -> Option<Self> {
        Self::new(
            placement.dest_bounds,
            placement.clip,
            placement.source_uv,
            1.0,
        )
    }
}

impl PathVertex {
    /// The vertices of `path`'s whole triangles.
    pub fn all(path: &PathPrimitive) -> Vec<Self> {
        let Some(clip) = rect(path.clip) else {
            return Vec::new();
        };
        let finite = path
            .vertices
            .iter()
            .all(|vertex| vertex.position.x.0.is_finite() && vertex.position.y.0.is_finite());
        if !finite {
            return Vec::new();
        }
        path.vertices
            .as_chunks::<3>()
            .0
            .iter()
            .flatten()
            .map(|vertex| Self {
                clip,
                color: hsla(path.color),
                position: [vertex.position.x.0, vertex.position.y.0],
                pad: [0.0; 2],
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instances_have_the_size_their_shaders_expect() {
        assert_eq!(size_of::<FrameUniforms>(), 32);
        assert_eq!(size_of::<GridUniforms>(), 48);
        assert_eq!(size_of::<Quad>(), 160);
        assert_eq!(size_of::<Shadow>(), 80);
        assert_eq!(size_of::<Underline>(), 64);
        assert_eq!(size_of::<Glyph>(), 80);
        assert_eq!(size_of::<Sprite>(), 64);
        assert_eq!(size_of::<PathVertex>(), 48);
    }

    #[test]
    fn a_source_rectangle_stays_inside_the_image() {
        assert_eq!(source_axis(0.25, 0.5), [0.25, 0.5]);
        assert_eq!(source_axis(-0.5, 1.0), [0.0, 0.5]);
        assert_eq!(source_axis(0.75, 1.0), [0.75, 0.25]);
        assert_eq!(source_axis(f32::NAN, 1.0), [0.0, 0.0]);
    }
}
