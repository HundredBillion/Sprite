// SPDX-License-Identifier: Apache-2.0
// Copyright Zed Industries, Inc.
// Adapted for Sprite from GPUI 0.2.2, `src/platform/linux/text_system.rs`:
// https://github.com/zed-industries/zed. Changed to implement `TextBackend`, to
// use cosmic-text 0.19, and to ask Fontconfig for the default families.

//! `cosmic-text` implementation of [`TextBackend`].

use std::borrow::Cow;
use std::process::Command;
use std::sync::Arc;

use cosmic_text::fontdb::{Family, ID, Query, Stretch, Style, Weight};
use cosmic_text::skrifa::instance::{LocationRef, Size as FontUnits};
use cosmic_text::skrifa::{self, MetadataProvider as _};
use cosmic_text::{
    Attrs, AttrsList, CacheKey, CacheKeyFlags, Ellipsize, Fallback, FeatureTag, FontSystem,
    Hinting, PlatformFallback, ShapeBuffer, ShapeLine, Shaping, SwashCache, SwashContent,
    SwashImage, Wrap,
};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use unicode_script::Script;

use crate::geometry::{Bounds, DevicePixels, Pixels, Size, point, px, size};
use crate::id::{FontId, HandleTable};
use crate::platform::{
    Font, FontMetrics, FontRun, FontStyle, GlyphId, LineLayout, PlatformError, RenderGlyphParams,
    Result, ShapedGlyph, ShapedRun, TextBackend,
};

const SUBPIXEL_VARIANTS: f32 = 4.0;
/// The name `sprite-ui` uses for the desktop's interface font.
const SYSTEM_UI: &str = ".SystemUIFont";

/// `cosmic-text`'s fallback fonts, with color emoji ahead of the fonts that
/// carry their own black and white emoji, such as DejaVu Sans.
struct ColorEmojiFirst;

impl Fallback for ColorEmojiFirst {
    fn common_fallback(&self) -> &[&'static str] {
        &[
            "Noto Sans",
            "Noto Sans Mono",
            "Noto Sans Symbols",
            "Noto Sans Symbols2",
            "Noto Color Emoji",
            "DejaVu Sans",
            "DejaVu Sans Mono",
            "FreeSans",
            "FreeMono",
        ]
    }

    fn forbidden_fallback(&self) -> &[&'static str] {
        PlatformFallback.forbidden_fallback()
    }

    fn script_fallback(&self, script: Script, locale: &str) -> &[&'static str] {
        PlatformFallback.script_fallback(script, locale)
    }
}

struct LoadedFont {
    font: Arc<cosmic_text::Font>,
    /// Which face of the file this is, for font collections.
    index: u32,
    family: String,
    style: Style,
    stretch: Stretch,
    weight: Weight,
    features: cosmic_text::FontFeatures,
    metrics: FontMetrics,
    is_emoji: bool,
}

struct State {
    system: FontSystem,
    swash: SwashCache,
    scratch: ShapeBuffer,
    fonts: HandleTable<FontId, LoadedFont>,
    selections: FxHashMap<Font, FontId>,
    /// Faces `cosmic-text` chose itself, for characters a run's font lacks.
    fallbacks: FxHashMap<(ID, Weight), FontId>,
    /// The last glyph drawn: its bounds are asked for just before its pixels.
    last_image: Option<(RenderGlyphParams, SwashImage)>,
}

/// Linux text shaping and rasterization backend.
pub struct CosmicTextBackend {
    state: Mutex<State>,
}

impl Default for CosmicTextBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CosmicTextBackend {
    /// Creates a backend that knows every font installed on the system.
    pub fn new() -> Self {
        let (locale, fonts) = FontSystem::new().into_locale_and_db();
        Self {
            state: Mutex::new(State {
                system: FontSystem::new_with_locale_and_db_and_fallback(
                    locale,
                    fonts,
                    ColorEmojiFirst,
                ),
                swash: SwashCache::new(),
                scratch: ShapeBuffer::default(),
                fonts: HandleTable::default(),
                selections: FxHashMap::default(),
                fallbacks: FxHashMap::default(),
                last_image: None,
            }),
        }
    }
}

/// Asks Fontconfig which family a generic name means. `fontdb` reads the same
/// settings but not their order of preference, so it answers differently.
fn fontconfig_family(generic: &str) -> Option<String> {
    let output = Command::new("fc-match")
        .args(["-f", "%{family[0]}", generic])
        .output()
        .ok()?;
    let family = String::from_utf8(output.stdout).ok()?;
    (output.status.success() && !family.is_empty()).then_some(family)
}

impl State {
    fn load(
        &mut self,
        id: ID,
        weight: Weight,
        features: cosmic_text::FontFeatures,
    ) -> Option<LoadedFont> {
        let font = self.system.get_font(id, weight)?;
        let face = self.system.db().face(id)?;
        let family = face.families.first()?.0.clone();
        let is_emoji = family.contains("Emoji")
            && [*b"CBDT", *b"COLR", *b"sbix"]
                .iter()
                .any(|tag| font.as_swash().table(u32::from_be_bytes(*tag)).is_some());
        Some(LoadedFont {
            metrics: metrics(&font),
            font,
            index: face.index,
            family,
            style: face.style,
            stretch: face.stretch,
            weight,
            features,
            is_emoji,
        })
    }

    fn select(&mut self, family: &str, descriptor: &Font) -> Option<LoadedFont> {
        let named = if family == SYSTEM_UI {
            fontconfig_family("sans-serif")?
        } else {
            family.to_owned()
        };
        let id = self.system.db().query(&Query {
            families: &[Family::Name(&named)],
            weight: Weight(descriptor.weight.0 as u16),
            stretch: Stretch::Normal,
            style: match descriptor.style {
                FontStyle::Normal => Style::Normal,
                FontStyle::Italic => Style::Italic,
                FontStyle::Oblique => Style::Oblique,
            },
        })?;
        let mut features = cosmic_text::FontFeatures::new();
        for (tag, value) in descriptor.features.tag_value_list() {
            if let Ok(tag) = <&[u8; 4]>::try_from(tag.as_bytes()) {
                features.set(FeatureTag::new(tag), *value);
            }
        }
        let weight = self.system.db().face(id)?.weight;
        self.load(id, weight, features)
    }

    /// The handle for a face `cosmic-text` drew part of a line with.
    fn fallback(&mut self, id: ID, weight: Weight) -> FontId {
        if let Some(&known) = self.fallbacks.get(&(id, weight)) {
            return known;
        }
        let font_id = self
            .load(id, weight, cosmic_text::FontFeatures::new())
            .and_then(|loaded| self.fonts.try_insert(loaded).ok())
            .unwrap_or(FontId::INVALID);
        self.fallbacks.insert((id, weight), font_id);
        font_id
    }

    fn image(&mut self, params: &RenderGlyphParams) -> Result<&SwashImage> {
        if self.last_image.as_ref().is_none_or(|(p, _)| p != params) {
            let loaded = self
                .fonts
                .get(params.font_id)
                .ok_or(PlatformError::InvalidHandle)?;
            let glyph =
                u16::try_from(params.glyph_id.0).map_err(|_| PlatformError::GlyphNotFound)?;
            let scale = if params.scale_factor.is_finite() && params.scale_factor > 0.0 {
                params.scale_factor
            } else {
                1.0
            };
            let (key, _, _) = CacheKey::new(
                loaded.font.id(),
                glyph,
                params.font_size.0 * scale,
                (
                    f32::from(params.subpixel_variant.x) / SUBPIXEL_VARIANTS,
                    0.0,
                ),
                loaded.weight,
                CacheKeyFlags::empty(),
            );
            // A glyph with no picture, such as a space, is an empty image.
            let image = self
                .swash
                .get_image_uncached(&mut self.system, key)
                .unwrap_or_default();
            self.last_image = Some((*params, image));
        }
        self.last_image
            .as_ref()
            .map(|(_, image)| image)
            .ok_or(PlatformError::GlyphNotFound)
    }
}

fn metrics(font: &cosmic_text::Font) -> FontMetrics {
    let metrics = font.metrics();
    let defaults = FontMetrics::default();
    let scale = f32::from(metrics.units_per_em) / defaults.units_per_em as f32;
    let (underline_position, underline_thickness) = metrics.underline.map_or(
        (
            defaults.underline_position * scale,
            defaults.underline_thickness * scale,
        ),
        |underline| (underline.offset, underline.thickness),
    );
    FontMetrics {
        units_per_em: u32::from(metrics.units_per_em),
        ascent: metrics.ascent,
        // `FontMetrics::descent` is a positive downward magnitude.
        descent: metrics.descent.abs(),
        line_gap: metrics.leading,
        underline_position,
        underline_thickness,
        cap_height: metrics.cap_height.unwrap_or(defaults.cap_height * scale),
        x_height: metrics.x_height.unwrap_or(defaults.x_height * scale),
        bounding_box: metrics.bounds.map_or_else(Bounds::default, bounds),
    }
}

fn bounds(rect: skrifa::metrics::BoundingBox) -> Bounds<f32> {
    Bounds::new(
        point(rect.x_min, rect.y_min),
        size(rect.x_max - rect.x_min, rect.y_max - rect.y_min),
    )
}

/// Runs `read` with a glyph's metrics in font design units.
fn glyph_units<T>(
    loaded: &LoadedFont,
    glyph: GlyphId,
    read: impl FnOnce(&skrifa::metrics::GlyphMetrics<'_>, skrifa::GlyphId) -> Option<T>,
) -> Result<T> {
    let font = skrifa::FontRef::from_index(loaded.font.data(), loaded.index)
        .map_err(|_| PlatformError::GlyphNotFound)?;
    let location = font
        .axes()
        .location([(skrifa::Tag::new(b"wght"), f32::from(loaded.weight.0))]);
    let metrics = font.glyph_metrics(FontUnits::unscaled(), LocationRef::from(&location));
    read(&metrics, skrifa::GlyphId::new(glyph.0)).ok_or(PlatformError::GlyphNotFound)
}

impl TextBackend for CosmicTextBackend {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        let mut state = self.state.lock();
        for bytes in fonts {
            let before = state.system.db().len();
            state.system.db_mut().load_font_data(bytes.into_owned());
            if state.system.db().len() == before {
                return Err(PlatformError::FontLoadFailed(
                    "empty, invalid or corrupt font data".to_owned(),
                ));
            }
        }
        state.selections.clear();
        drop(state);
        Ok(())
    }

    fn all_font_names(&self) -> Vec<String> {
        let state = self.state.lock();
        let mut names: Vec<String> = state
            .system
            .db()
            .faces()
            .filter_map(|face| face.families.first())
            .map(|(name, _)| name.clone())
            .collect();
        drop(state);
        names.sort();
        names.dedup();
        names
    }

    fn system_monospace_family(&self) -> Option<String> {
        let family = fontconfig_family("monospace")?;
        let id = self
            .resolve_font(&crate::platform::font(family.clone()))
            .ok()?;
        // Nerd Fonts do not mark themselves monospaced, so compare widths.
        let width = |ch| {
            let glyph = self.glyph_for_char(id, ch)?;
            Some(self.advance(id, glyph).ok()?.width)
        };
        (width('i')? == width('W')?).then_some(family)
    }

    fn resolve_font(&self, descriptor: &Font) -> Result<FontId> {
        let mut state = self.state.lock();
        if let Some(&known) = state.selections.get(descriptor) {
            return Ok(known);
        }
        let fallbacks = descriptor
            .fallbacks
            .iter()
            .flat_map(|list| list.fallback_list())
            .map(String::as_str);
        let loaded = std::iter::once(descriptor.family.as_str())
            .chain(fallbacks)
            .find_map(|family| state.select(family, descriptor))
            .ok_or_else(|| PlatformError::FontNotFound(descriptor.family.to_string()))?;
        let font_id = state
            .fonts
            .try_insert(loaded)
            .map_err(|_| PlatformError::InvalidHandle)?;
        state.selections.insert(descriptor.clone(), font_id);
        drop(state);
        Ok(font_id)
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        let state = self.state.lock();
        state
            .fonts
            .get(font_id)
            .map(|loaded| loaded.metrics)
            .unwrap_or_default()
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        let state = self.state.lock();
        let glyph = state.fonts.get(font_id)?.font.as_swash().charmap().map(ch);
        drop(state);
        (glyph != 0).then_some(GlyphId(u32::from(glyph)))
    }

    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        let state = self.state.lock();
        let units = state
            .fonts
            .get(font_id)
            .ok_or(PlatformError::InvalidHandle)
            .and_then(|loaded| {
                glyph_units(loaded, glyph_id, |metrics, glyph| metrics.bounds(glyph))
            });
        drop(state);
        units.map(bounds)
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        let state = self.state.lock();
        let units = state
            .fonts
            .get(font_id)
            .ok_or(PlatformError::InvalidHandle)
            .and_then(|loaded| {
                glyph_units(loaded, glyph_id, |metrics, glyph| {
                    metrics.advance_width(glyph)
                })
            });
        drop(state);
        units.map(|width| size(width, 0.0))
    }

    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        if params.font_size.0 <= 0.0 {
            return Ok(Bounds::default());
        }
        let mut state = self.state.lock();
        let placement = state.image(params)?.placement;
        drop(state);
        if placement.width == 0 || placement.height == 0 {
            return Ok(Bounds::default());
        }
        Ok(Bounds::new(
            point(DevicePixels(placement.left), DevicePixels(-placement.top)),
            size(
                DevicePixels(placement.width as i32),
                DevicePixels(placement.height as i32),
            ),
        ))
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        if raster_bounds.size.width.0 <= 0 || raster_bounds.size.height.0 <= 0 {
            return Ok((Size::default(), Vec::new()));
        }
        let mut state = self.state.lock();
        let image = state.image(params)?;
        let size = size(
            DevicePixels(image.placement.width as i32),
            DevicePixels(image.placement.height as i32),
        );
        let pixels = match (image.content, params.is_emoji) {
            (SwashContent::Color, true) => image
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(premultiply)
                .collect(),
            (SwashContent::Color, false) => {
                image.data.as_chunks::<4>().0.iter().map(|p| p[3]).collect()
            }
            (_, false) => image.data.clone(),
            (_, true) => image.data.iter().flat_map(|&a| [a; 4]).collect(),
        };
        drop(state);
        Ok((size, pixels))
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        #[cfg(any(test, feature = "test-support"))]
        crate::platform::record_layout_line_call();
        let empty = LineLayout {
            font_size,
            len: text.len(),
            ..LineLayout::default()
        };
        if text.is_empty() || runs.is_empty() || font_size.0 <= 0.0 {
            return empty;
        }
        let mut guard = self.state.lock();
        let state = &mut *guard;

        let mut attrs = AttrsList::new(&Attrs::new());
        let (mut ascent, mut descent) = (0.0_f32, 0.0_f32);
        let mut start = 0_usize;
        for (index, run) in runs.iter().enumerate() {
            let mut end = start.saturating_add(run.len).min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            let Some(loaded) = state.fonts.get(run.font_id).filter(|_| end > start) else {
                start = end.max(start);
                continue;
            };
            ascent = ascent.max(loaded.metrics.ascent(font_size).0);
            descent = descent.max(loaded.metrics.descent(font_size).0);
            attrs.add_span(
                start..end,
                &Attrs::new()
                    .metadata(index)
                    .family(Family::Name(&loaded.family))
                    .stretch(loaded.stretch)
                    .style(loaded.style)
                    .weight(loaded.weight)
                    .font_features(loaded.features.clone()),
            );
            start = end;
        }

        let mut lines = Vec::with_capacity(1);
        ShapeLine::new(&mut state.system, text, &attrs, Shaping::Advanced, 4).layout_to_buffer(
            &mut state.scratch,
            font_size.0,
            None,
            Wrap::None,
            Ellipsize::None,
            None,
            &mut lines,
            None,
            Hinting::Disabled,
        );
        let Some(line) = lines.first() else {
            return empty;
        };

        let mut shaped: Vec<ShapedRun> = Vec::new();
        for glyph in &line.glyphs {
            let requested = runs
                .get(glyph.metadata)
                .map(|run| run.font_id)
                .filter(|&id| {
                    state
                        .fonts
                        .get(id)
                        .is_some_and(|loaded| loaded.font.id() == glyph.font_id)
                });
            let font_id = match requested {
                Some(id) => id,
                None => state.fallback(glyph.font_id, glyph.font_weight),
            };
            let positioned = ShapedGlyph {
                id: GlyphId(u32::from(glyph.glyph_id)),
                position: point(
                    px(glyph.x + glyph.x_offset * font_size.0),
                    px(glyph.y - glyph.y_offset * font_size.0),
                ),
                index: glyph.start,
                is_emoji: state
                    .fonts
                    .get(font_id)
                    .is_some_and(|loaded| loaded.is_emoji),
            };
            match shaped.last_mut() {
                Some(last) if last.font_id == font_id => last.glyphs.push(positioned),
                _ => shaped.push(ShapedRun {
                    font_id,
                    glyphs: vec![positioned],
                }),
            }
        }
        drop(guard);

        LineLayout {
            font_size,
            width: px(line.w),
            ascent: px(ascent.max(line.max_ascent)),
            descent: px(descent.max(line.max_descent)),
            runs: shaped,
            len: text.len(),
        }
    }
}

/// `swash` leaves color pixels straight; the atlas stores them premultiplied.
fn premultiply(pixel: &[u8; 4]) -> [u8; 4] {
    let alpha = u16::from(pixel[3]);
    let channel = |value: u8| ((u16::from(value) * alpha + 127) / 255) as u8;
    [
        channel(pixel[0]),
        channel(pixel[1]),
        channel(pixel[2]),
        pixel[3],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{FontFallbacks, FontFeatures, font};

    const REGULAR: &[u8] =
        include_bytes!("../../../../sprite-app/assets/fonts/AdwaitaSans-Regular.ttf");
    const BOLD: &[u8] = include_bytes!("../../../../sprite-app/assets/fonts/AdwaitaSans-Bold.ttf");

    fn backend() -> CosmicTextBackend {
        let backend = CosmicTextBackend::new();
        backend
            .add_fonts(vec![Cow::Borrowed(REGULAR), Cow::Borrowed(BOLD)])
            .unwrap();
        backend
    }

    fn params(font_id: FontId, glyph_id: GlyphId, is_emoji: bool) -> RenderGlyphParams {
        RenderGlyphParams {
            font_id,
            glyph_id,
            font_size: px(16.0),
            subpixel_variant: point(0, 0),
            scale_factor: 2.0,
            is_emoji,
        }
    }

    fn line(backend: &CosmicTextBackend, font_id: FontId, text: &str) -> LineLayout {
        let runs = [FontRun {
            len: text.len(),
            font_id,
        }];
        backend.layout_line(text, px(16.0), &runs)
    }

    #[test]
    fn bad_font_data_is_an_error() {
        for bytes in [vec![], vec![0xDE, 0xAD, 0xBE, 0xEF]] {
            let error = backend().add_fonts(vec![Cow::Owned(bytes)]).unwrap_err();
            assert!(matches!(error, PlatformError::FontLoadFailed(_)));
        }
    }

    #[test]
    fn names_are_sorted_and_unique() {
        let names = backend().all_font_names();
        assert!(names.iter().any(|name| name == "Adwaita Sans"));
        assert!(names.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn a_missing_family_is_an_error_unless_a_fallback_exists() {
        let backend = backend();
        let mut missing = font("No Such Family 42");
        let error = backend.resolve_font(&missing).unwrap_err();
        assert!(matches!(error, PlatformError::FontNotFound(_)));
        missing.fallbacks = Some(FontFallbacks::from_fonts(vec!["Adwaita Sans".to_owned()]));
        assert!(backend.resolve_font(&missing).unwrap().is_valid());
        assert!(backend.resolve_font(&font(SYSTEM_UI)).unwrap().is_valid());
    }

    #[test]
    fn bold_is_a_different_wider_face() {
        let backend = backend();
        let regular = backend.resolve_font(&font("Adwaita Sans")).unwrap();
        let bold = backend.resolve_font(&font("Adwaita Sans").bold()).unwrap();
        assert_ne!(regular, bold);
        assert!(line(&backend, bold, "Sprite").width > line(&backend, regular, "Sprite").width);
    }

    #[test]
    fn metrics_and_bounds_are_in_design_units_with_y_up() {
        let backend = backend();
        let id = backend.resolve_font(&font("Adwaita Sans")).unwrap();
        let metrics = backend.font_metrics(id);
        assert!(metrics.ascent > 0.0 && metrics.descent > 0.0);
        assert!(metrics.cap_height > metrics.x_height);
        let h = backend.glyph_for_char(id, 'H').unwrap();
        let g = backend.glyph_for_char(id, 'g').unwrap();
        let tall = backend.typographic_bounds(id, h).unwrap();
        assert_eq!(tall.origin.y, 0.0);
        assert!((tall.size.height - metrics.cap_height).abs() < 2.0);
        assert!(backend.typographic_bounds(id, g).unwrap().origin.y < 0.0);
        assert!(backend.advance(id, h).unwrap().width > tall.size.width);
        assert_eq!(backend.glyph_for_char(id, '\u{10FFFE}'), None);
    }

    #[test]
    fn raster_bounds_are_top_down_from_the_baseline_and_hold_ink() {
        let backend = backend();
        let id = backend.resolve_font(&font("Adwaita Sans")).unwrap();
        let glyph = |ch| params(id, backend.glyph_for_char(id, ch).unwrap(), false);
        let tall = backend.glyph_raster_bounds(&glyph('H')).unwrap();
        assert!(tall.origin.y.0 < 0);
        assert_eq!(tall.origin.y.0 + tall.size.height.0, 0);
        let hanging = backend.glyph_raster_bounds(&glyph('g')).unwrap();
        assert!(hanging.origin.y.0 + hanging.size.height.0 > 0);
        let (size, pixels) = backend.rasterize_glyph(&glyph('H'), tall).unwrap();
        assert_eq!(size, tall.size);
        assert_eq!(pixels.len(), (size.width.0 * size.height.0) as usize);
        assert!(pixels.iter().any(|&coverage| coverage > 200));
        let space = backend.glyph_raster_bounds(&glyph(' ')).unwrap();
        assert_eq!(space, Bounds::default());
    }

    #[test]
    fn emoji_fall_back_to_a_color_font_with_premultiplied_rgba() {
        let backend = backend();
        let id = backend.resolve_font(&font("Adwaita Sans")).unwrap();
        let layout = line(&backend, id, "a😀b");
        let emoji = &layout.runs[1];
        assert!(emoji.glyphs[0].is_emoji);
        assert_eq!(emoji.glyphs[0].index, 1);
        assert_eq!(layout.runs[2].glyphs[0].index, 5);
        assert_eq!(layout.runs[0].font_id, layout.runs[2].font_id);
        let params = params(emoji.font_id, emoji.glyphs[0].id, true);
        let bounds = backend.glyph_raster_bounds(&params).unwrap();
        let (size, pixels) = backend.rasterize_glyph(&params, bounds).unwrap();
        assert_eq!(pixels.len(), (size.width.0 * size.height.0 * 4) as usize);
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[..3].iter().all(|&c| c <= p[3]))
        );
        // The face is yellow: red well above blue catches swapped channels.
        let sum = |i: usize| {
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| u32::from(p[i]))
                .sum::<u32>()
        };
        assert!(sum(0) > sum(2) * 2);
    }

    #[test]
    fn a_nerd_font_icon_has_a_glyph_and_ink() {
        let backend = backend();
        let id = backend.resolve_font(&font("Adwaita Sans")).unwrap();
        let layout = line(&backend, id, "\u{f07b}");
        let icon = layout.runs[0].glyphs[0];
        assert_ne!(icon.id, GlyphId(0), "install a Nerd Font to run this test");
        let bounds = backend
            .glyph_raster_bounds(&params(layout.runs[0].font_id, icon.id, false))
            .unwrap();
        assert!(bounds.size.width.0 > 0 && bounds.size.height.0 > 0);
    }

    #[test]
    fn layout_survives_every_kind_of_text() {
        let backend = backend();
        let id = backend.resolve_font(&font("Adwaita Sans")).unwrap();
        assert_eq!(line(&backend, id, "").width, px(0.0));
        for text in [
            "iiWWW",
            "e\u{0301}",
            "שלום עולם",
            "👩🏽\u{200D}💻",
            "日本語🦀",
        ] {
            let layout = line(&backend, id, text);
            assert_eq!(layout.len, text.len());
            assert!(layout.width.0 > 0.0 && layout.ascent.0 > 0.0, "{text}");
        }
        // A run that ends inside a character is cut back to its start.
        let runs = [3, usize::MAX].map(|len| FontRun { len, font_id: id });
        let layout = backend.layout_line("a🦀b", px(16.0), &runs);
        assert_eq!(
            layout
                .runs
                .iter()
                .map(|run| run.glyphs.len())
                .sum::<usize>(),
            3
        );
    }

    #[test]
    fn ligatures_can_be_turned_off() {
        let backend = backend();
        let on = backend.resolve_font(&font("Adwaita Sans")).unwrap();
        let mut plain = font("Adwaita Sans");
        plain.features = FontFeatures::disable_ligatures();
        let off = backend.resolve_font(&plain).unwrap();
        assert_ne!(on, off);
        let ids = |id| {
            let layout = line(&backend, id, "->");
            layout.runs[0]
                .glyphs
                .iter()
                .map(|g| g.id)
                .collect::<Vec<_>>()
        };
        let plain_ids = ['-', '>'].map(|ch| backend.glyph_for_char(off, ch).unwrap());
        assert_eq!(ids(off), plain_ids);
        assert_ne!(ids(on), plain_ids);
    }

    #[test]
    fn the_system_monospace_family_has_equal_widths() {
        let backend = backend();
        let family = backend
            .system_monospace_family()
            .expect("Fontconfig names a monospaced font");
        assert_eq!(fontconfig_family("monospace"), Some(family.clone()));
        let id = backend.resolve_font(&font(family)).unwrap();
        assert_eq!(
            line(&backend, id, "iiii").width,
            line(&backend, id, "WWWW").width
        );
    }
}
