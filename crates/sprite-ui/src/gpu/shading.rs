//! Input checks and text constants shared by the renderers that are not Metal.

use crate::geometry::{Bounds, ScaledPixels};

// The text gamma and contrast of the Metal renderer, which are v0.9.1's.
const NORM13: f32 = (65536.0_f64 / (255.0 * 255.0) * 4.0) as f32;
const NORM24: f32 = (256.0_f64 / 255.0 * 4.0) as f32;

pub(super) const TEXT_CONTRAST: f32 = 1.0;
pub(super) const TEXT_GAMMA: [f32; 4] = [
    (0.1469 / 4.0) * NORM13,
    (-0.8911 / 4.0) * NORM24,
    (1.4644 / 4.0) * NORM13,
    (-0.3234 / 4.0) * NORM24,
];

/// Returns `bounds` as left, top, width, height, or `None` if it covers nothing.
pub(super) fn rect(bounds: Bounds<ScaledPixels>) -> Option<[f32; 4]> {
    let rect = [
        bounds.origin.x.0,
        bounds.origin.y.0,
        bounds.size.width.0,
        bounds.size.height.0,
    ];
    (rect.iter().all(|side| side.is_finite()) && rect[2] > 0.0 && rect[3] > 0.0).then_some(rect)
}

pub(super) const fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

/// Clamps one axis of a source rectangle to the image: its start and length.
fn source_axis(start: f32, length: f32) -> [f32; 2] {
    if !start.is_finite() || !length.is_finite() || length <= 0.0 {
        return [0.0; 2];
    }
    let from = start.clamp(0.0, 1.0);
    [from, (start + length).clamp(from, 1.0) - from]
}

/// Clamps a source rectangle to the image, as left, top, width, height.
pub(super) fn source_rect(source: Bounds<f32>) -> [f32; 4] {
    let [left, width] = source_axis(source.origin.x, source.size.width);
    let [top, height] = source_axis(source.origin.y, source.size.height);
    [left, top, width, height]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_rectangle_stays_inside_the_image() {
        assert_eq!(source_axis(0.25, 0.5), [0.25, 0.5]);
        assert_eq!(source_axis(-0.5, 1.0), [0.0, 0.5]);
        assert_eq!(source_axis(0.75, 1.0), [0.75, 0.25]);
        assert_eq!(source_axis(f32::NAN, 1.0), [0.0, 0.0]);
    }
}
