//! The color math of `../wgpu/shaders/common.wgsl`, with tables for the parts
//! that every pixel needs. Change both together.

use std::rc::Rc;
use std::sync::LazyLock;

use rustc_hash::FxHashMap;

use crate::geometry::Hsla;
use crate::gpu::shading::{TEXT_CONTRAST, TEXT_GAMMA};

/// Red, green, blue and alpha. Colors ready to draw are premultiplied linear.
pub(super) type Color = [f32; 4];

/// Fine enough that decoding and encoding any stored value returns it.
const ENCODE_STEPS: usize = 8192;

pub(super) struct Tables {
    decode: [f32; 256],
    encode: [u8; ENCODE_STEPS + 1],
}

pub(super) static TABLES: LazyLock<Tables> = LazyLock::new(|| {
    let mut tables = Tables {
        decode: [0.0; 256],
        encode: [0; ENCODE_STEPS + 1],
    };
    for (value, linear) in tables.decode.iter_mut().enumerate() {
        *linear = channel_to_linear(value as f32 / 255.0);
    }
    for (step, value) in tables.encode.iter_mut().enumerate() {
        let linear = step as f32 / ENCODE_STEPS as f32;
        let srgb = if linear <= 0.003_130_8 {
            linear * 12.92
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        };
        *value = (srgb * 255.0 + 0.5) as u8;
    }
    tables
});

impl Tables {
    pub fn decode(&self, value: u8) -> f32 {
        self.decode[usize::from(value)]
    }

    fn encode(&self, linear: f32) -> u32 {
        let step = (linear * ENCODE_STEPS as f32 + 0.5) as usize;
        self.encode[step.min(ENCODE_STEPS)].into()
    }

    /// Packs a color as `0xAARRGGBB`, which is BGRA in memory.
    pub fn pack(&self, [red, green, blue, alpha]: Color) -> u32 {
        let alpha = (alpha * 255.0 + 0.5) as u32;
        alpha.min(255) << 24 | self.encode(red) << 16 | self.encode(green) << 8 | self.encode(blue)
    }

    /// Draws `color` over the packed pixel `below`.
    pub fn over(&self, below: u32, color: Color) -> u32 {
        let [blue, green, red, alpha] = below.to_le_bytes();
        let through = 1.0 - color[3];
        self.pack([
            color[0] + self.decode(red) * through,
            color[1] + self.decode(green) * through,
            color[2] + self.decode(blue) * through,
            color[3] + f32::from(alpha) / 255.0 * through,
        ])
    }

    /// Decodes stored sRGB bytes, leaving alpha as it is.
    pub fn decode_rgba(&self, [red, green, blue, alpha]: [u8; 4]) -> Color {
        [
            self.decode(red),
            self.decode(green),
            self.decode(blue),
            f32::from(alpha) / 255.0,
        ]
    }
}

pub(super) fn scaled(color: Color, by: f32) -> Color {
    color.map(|channel| channel * by)
}

fn channel_to_linear(value: f32) -> f32 {
    let value = value.clamp(0.0, 1.0);
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

pub(super) fn hsla_to_srgb(color: Hsla) -> Color {
    let hue = color.h.max(0.0).fract() * 6.0;
    let saturation = color.s.clamp(0.0, 1.0);
    let lightness = color.l.clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let x = c * (1.0 - (hue % 2.0 - 1.0).abs());
    let [red, green, blue] = match hue as u32 {
        0 => [c, x, 0.0],
        1 => [x, c, 0.0],
        2 => [0.0, c, x],
        3 => [0.0, x, c],
        4 => [x, 0.0, c],
        _ => [c, 0.0, x],
    };
    let base = lightness - c * 0.5;
    [
        red + base,
        green + base,
        blue + base,
        color.a.clamp(0.0, 1.0),
    ]
}

pub(super) fn premultiplied([red, green, blue, alpha]: Color) -> Color {
    [
        channel_to_linear(red) * alpha,
        channel_to_linear(green) * alpha,
        channel_to_linear(blue) * alpha,
        alpha,
    ]
}

pub(super) fn hsla_to_premultiplied(color: Hsla) -> Color {
    premultiplied(hsla_to_srgb(color))
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub(super) fn srgb_to_oklab([red, green, blue, alpha]: Color) -> Color {
    let rgb = [red, green, blue].map(channel_to_linear);
    let lms = [
        dot(rgb, [0.412_221_46, 0.536_332_55, 0.051_445_995]),
        dot(rgb, [0.211_903_5, 0.680_699_5, 0.107_396_96]),
        dot(rgb, [0.088_302_46, 0.281_718_85, 0.629_978_7]),
    ]
    .map(|value| value.max(0.0).cbrt());
    [
        dot(lms, [0.210_454_26, 0.793_617_8, -0.004_072_047]),
        dot(lms, [1.977_998_5, -2.428_592_2, 0.450_593_7]),
        dot(lms, [0.025_904_037, 0.782_771_77, -0.808_675_77]),
        alpha,
    ]
}

/// Returns a linear color that is not premultiplied.
pub(super) fn oklab_to_linear([lightness, a, b, alpha]: Color) -> Color {
    let lab = [lightness, a, b];
    let lms = [
        dot(lab, [1.0, 0.396_337_78, 0.215_803_76]),
        dot(lab, [1.0, -0.105_561_346, -0.063_854_17]),
        dot(lab, [1.0, -0.089_484_18, -1.291_485_5]),
    ]
    .map(|root| root * root * root);
    [
        dot(lms, [4.076_741_7, -3.307_711_6, 0.230_969_94]).max(0.0),
        dot(lms, [-1.268_438, 2.609_757_4, -0.341_319_38]).max(0.0),
        dot(lms, [-0.004_196_086_3, -0.703_418_6, 1.707_614_7]).max(0.0),
        alpha,
    ]
}

fn brightness([red, green, blue, _]: Color) -> f32 {
    dot([red, green, blue], [0.30, 0.59, 0.11])
}

/// Adjusts glyph coverage for the brightness of the text color.
fn text_coverage(coverage: f32, brightness: f32) -> f32 {
    let [g0, g1, g2, g3] = TEXT_GAMMA;
    let contrast = TEXT_CONTRAST * (4.0 * (0.75 - brightness)).clamp(0.0, 1.0);
    let contrasted = coverage * (contrast + 1.0) / (coverage * contrast + 1.0).max(1e-5);
    let correction = (g0 * brightness + g1) * contrasted + (g2 * brightness + g3);
    (contrasted + contrasted * (1.0 - contrasted) * correction).clamp(0.0, 1.0)
}

/// The color of text, ready to be scaled by glyph coverage.
pub(super) struct TextColor {
    /// Linear and not premultiplied.
    linear: [f32; 3],
    alpha: f32,
    brightness: f32,
    coverage: Rc<[f32; 256]>,
}

impl TextColor {
    /// The color where a glyph's coverage is `value` of 255.
    pub fn at(&self, value: u8) -> Color {
        self.with_alpha(self.coverage[usize::from(value)])
    }

    /// The color where a glyph's coverage is between two values.
    pub fn between(&self, coverage: f32) -> Color {
        self.with_alpha(text_coverage(coverage, self.brightness))
    }

    fn with_alpha(&self, coverage: f32) -> Color {
        let alpha = self.alpha * coverage;
        let [red, green, blue] = self.linear;
        [red * alpha, green * alpha, blue * alpha, alpha]
    }
}

/// Coverage tables for the text colors in use, by brightness.
#[derive(Default)]
pub(super) struct TextColors(FxHashMap<u32, Rc<[f32; 256]>>);

impl TextColors {
    pub fn get(&mut self, srgb: Color) -> TextColor {
        let brightness = brightness(srgb);
        let coverage = self.0.entry(brightness.to_bits()).or_insert_with(|| {
            Rc::new(std::array::from_fn(|value| {
                text_coverage(value as f32 / 255.0, brightness)
            }))
        });
        TextColor {
            linear: [srgb[0], srgb[1], srgb[2]].map(channel_to_linear),
            alpha: srgb[3],
            brightness,
            coverage: Rc::clone(coverage),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_colors_survive_a_round_trip() {
        for value in 0..=255_u8 {
            let pixel = u32::from_le_bytes([value; 4]);
            assert_eq!(TABLES.over(pixel, [0.0; 4]), pixel);
        }
    }

    #[test]
    fn oklab_round_trips() {
        let [red, green, blue, _] = oklab_to_linear(srgb_to_oklab([0.2, 0.5, 0.9, 1.0]));
        for (linear, srgb) in [(red, 0.2), (green, 0.5), (blue, 0.9)] {
            assert!((linear - channel_to_linear(srgb)).abs() < 1e-3);
        }
    }
}
