//! CoreText and CoreGraphics implementation of [`TextBackend`].

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ptr;

use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::attributed_string::CFMutableAttributedString;
use core_foundation::base::{CFIndex, CFRange, CFType, TCFType};
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use core_graphics::base::{CGFloat, kCGImageAlphaPremultipliedLast};
use core_graphics::color_space::CGColorSpace;
use core_graphics::context::{CGContext, CGTextDrawingMode};
use core_graphics::font::CGGlyph;
use core_graphics::geometry::{CGPoint, CGSize};
use core_text::font::{CTFont, CTFontNameSpecifier, CTFontRef, kCTFontSystemFontType};
use core_text::font_descriptor::{
    CTFontDescriptor, CTFontDescriptorCopyAttribute, CTFontDescriptorCreateMatchingFontDescriptors,
    CTFontDescriptorRef, kCTFontBoldTrait, kCTFontCascadeListAttribute, kCTFontColorGlyphsTrait,
    kCTFontFamilyNameAttribute, kCTFontFeatureSettingsAttribute, kCTFontItalicTrait,
    kCTFontNameAttribute, kCTFontOrientationHorizontal, kCTFontSlantTrait, kCTFontSymbolicTrait,
    kCTFontTraitsAttribute, kCTFontWeightTrait,
};
use core_text::font_manager::{copy_available_font_family_names, create_font_descriptor};
use core_text::line::CTLine;
use core_text::string_attributes::kCTFontAttributeName;
use objc2::rc::autoreleasepool;
use parking_lot::RwLock;
use rustc_hash::FxHashMap;

use crate::geometry::{Bounds, DevicePixels, Pixels, Point, Size, point, px, size};
use crate::id::{FontId, HandleTable};
use crate::platform::{
    Font, FontMetrics, FontRun, FontStyle, GlyphId, LineLayout, PlatformError, RenderGlyphParams,
    Result, ShapedGlyph, ShapedRun, TextBackend,
};

/// `CGImageAlphaInfo::kCGImageAlphaOnly` (`7`), omitted from `core_graphics::base`.
const K_CG_IMAGE_ALPHA_ONLY: u32 = 7;
const SUBPIXEL_VARIANTS: f64 = 4.0;
const GLYPH_CACHE_LIMIT: usize = 131_072;

thread_local! {
    static DEVICE_RGB_COLOR_SPACE: CGColorSpace = CGColorSpace::create_device_rgb();
    static DEVICE_GRAY_COLOR_SPACE: CGColorSpace = CGColorSpace::create_device_gray();
}

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    fn CTFontCreateCopyWithAttributes(
        font: CTFontRef,
        size: CGFloat,
        matrix: *const core_graphics::geometry::CGAffineTransform,
        attributes: CTFontDescriptorRef,
    ) -> CTFontRef;
    static kCTFontFeatureTypeIdentifierKey: CFStringRef;
    static kCTFontFeatureSelectorIdentifierKey: CFStringRef;
}

struct LoadedFont {
    ct_font: CTFont,
    units_per_em: u32,
    metrics: FontMetrics,
    is_emoji: bool,
}

#[derive(Default)]
struct CoreTextState {
    fonts: HandleTable<FontId, LoadedFont>,
    registered_families: BTreeMap<String, Vec<CTFontDescriptor>>,
    font_selections: FxHashMap<Font, FontId>,
    font_ids_by_postscript: FxHashMap<String, FontId>,
    glyph_cache: FxHashMap<(FontId, char), Option<GlyphId>>,
}

/// Native macOS CoreText/CoreGraphics text shaping and rasterization backend.
pub struct CoreTextBackend {
    state: RwLock<CoreTextState>,
}

impl Default for CoreTextBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreTextBackend {
    /// Creates a new [`CoreTextBackend`].
    pub fn new() -> Self {
        Self {
            state: RwLock::new(CoreTextState::default()),
        }
    }

    fn loaded_font_clone(&self, font_id: FontId) -> Option<(CTFont, u32, FontMetrics, bool)> {
        let state = self.state.read();
        let out = state.fonts.get(font_id).map(|entry| {
            (
                entry.ct_font.clone(),
                entry.units_per_em,
                entry.metrics,
                entry.is_emoji,
            )
        });
        drop(state);
        out
    }

    fn id_for_native_font(&self, ct_font: &CTFont) -> (FontId, bool) {
        let ps_name = ct_font.get_string_by_name_key(CTFontNameSpecifier::PostScript);
        if let Some(ref name) = ps_name {
            let state = self.state.read();
            if let Some(&id) = state.font_ids_by_postscript.get(name) {
                let is_emoji = state.fonts.get(id).is_some_and(|f| f.is_emoji);
                drop(state);
                return (id, is_emoji);
            }
            drop(state);
        }

        let loaded = build_loaded_font(ct_font.clone(), ps_name.clone());
        let is_emoji = loaded.is_emoji;
        let mut state = self.state.write();
        if let Some(ref name) = ps_name
            && let Some(&existing) = state.font_ids_by_postscript.get(name)
        {
            let existing_emoji = state.fonts.get(existing).is_some_and(|f| f.is_emoji);
            drop(state);
            return (existing, existing_emoji);
        }
        let result = match state.fonts.try_insert(loaded) {
            Ok(id) => {
                if let Some(name) = ps_name {
                    state.font_ids_by_postscript.insert(name, id);
                }
                (id, is_emoji)
            }
            Err(_) => (FontId::INVALID, is_emoji),
        };
        drop(state);
        result
    }

    fn resolve_family(&self, family: &str, descriptor: &Font) -> Option<CTFont> {
        let mut ct_font = if family == ".SystemUIFont" || family == ".AppleSystemUIFont" {
            core_text::font::new_ui_font_for_language(kCTFontSystemFontType, 16.0, None)
        } else {
            let registered = {
                let state = self.state.read();
                state.registered_families.get(family).cloned()
            };
            if let Some(descriptors) = registered {
                let best = select_best_descriptor(&descriptors, descriptor)?;
                core_text::font::new_from_descriptor(best, 16.0)
            } else {
                let matching = match_system_descriptors(family)?;
                let best = select_best_descriptor(&matching, descriptor)?;
                core_text::font::new_from_descriptor(best, 16.0)
            }
        };

        let want_italic = matches!(descriptor.style, FontStyle::Italic | FontStyle::Oblique);
        let want_bold = descriptor.weight.0 >= 600.0;
        let current_traits = ct_font.symbolic_traits();

        if want_italic
            && (current_traits & kCTFontItalicTrait) == 0
            && let Some(italicized) =
                ct_font.clone_with_symbolic_traits(kCTFontItalicTrait, kCTFontItalicTrait)
        {
            ct_font = italicized;
        }
        if want_bold
            && (ct_font.symbolic_traits() & kCTFontBoldTrait) == 0
            && let Some(boldened) =
                ct_font.clone_with_symbolic_traits(kCTFontBoldTrait, kCTFontBoldTrait)
        {
            ct_font = boldened;
        }

        if let Some(with_attrs) = apply_font_attributes(&ct_font, descriptor) {
            ct_font = with_attrs;
        }

        Some(ct_font)
    }
}

fn match_system_descriptors(family: &str) -> Option<Vec<CTFontDescriptor>> {
    if family.is_empty() {
        return None;
    }
    if let Some(found) = query_descriptors_by_attr(unsafe { kCTFontFamilyNameAttribute }, family) {
        return Some(found);
    }
    query_descriptors_by_attr(unsafe { kCTFontNameAttribute }, family)
}

fn query_descriptors_by_attr(attr_key: CFStringRef, value: &str) -> Option<Vec<CTFontDescriptor>> {
    // SAFETY: `attr_key` is a valid CoreText attribute key constant.
    let key = unsafe { CFString::wrap_under_get_rule(attr_key) };
    let val = CFString::new(value).as_CFType();
    let attrs = CFDictionary::from_CFType_pairs(&[(key, val)]);
    let query = core_text::font_descriptor::new_from_attributes(&attrs);
    // SAFETY: `query` is a valid CTFontDescriptor; null mandatoryAttributes is valid.
    let array_ref: CFArrayRef = unsafe {
        CTFontDescriptorCreateMatchingFontDescriptors(query.as_concrete_TypeRef(), ptr::null())
    };
    if array_ref.is_null() {
        return None;
    }
    // SAFETY: `CreateMatchingFontDescriptors` follows the Create rule (+1 retain count).
    let array: CFArray<CTFontDescriptor> = unsafe { CFArray::wrap_under_create_rule(array_ref) };
    if array.is_empty() {
        return None;
    }
    Some(array.iter().map(|d| d.clone()).collect())
}

fn descriptor_traits(desc: &CTFontDescriptor) -> (u32, f64) {
    // SAFETY: `desc` and `kCTFontTraitsAttribute` are valid CoreText references.
    let traits_ref = unsafe {
        CTFontDescriptorCopyAttribute(desc.as_concrete_TypeRef(), kCTFontTraitsAttribute)
    };
    if traits_ref.is_null() {
        return (0, 0.0);
    }
    // SAFETY: `CopyAttribute` follows the Copy rule (+1 retain count).
    let traits_type = unsafe { CFType::wrap_under_create_rule(traits_ref) };
    let Some(dict) = traits_type.downcast::<CFDictionary>() else {
        return (0, 0.0);
    };
    let untyped = dict.to_untyped();

    // SAFETY: `kCTFontSymbolicTrait` is a valid CFString constant.
    let sym_key = unsafe { CFString::wrap_under_get_rule(kCTFontSymbolicTrait) };
    let symbolic = untyped
        .find(sym_key.as_CFTypeRef())
        .and_then(|v| {
            // SAFETY: `v` is a borrowed CFTypeRef from `dict`.
            let cf = unsafe { CFType::wrap_under_get_rule(*v) };
            cf.downcast::<CFNumber>()
        })
        .and_then(|n| n.to_i64())
        .map(|n| n as u32)
        .unwrap_or(0);

    // SAFETY: `kCTFontWeightTrait` is a valid CFString constant.
    let weight_key = unsafe { CFString::wrap_under_get_rule(kCTFontWeightTrait) };
    let weight = untyped
        .find(weight_key.as_CFTypeRef())
        .and_then(|v| {
            // SAFETY: `v` is a borrowed CFTypeRef from `dict`.
            let cf = unsafe { CFType::wrap_under_get_rule(*v) };
            cf.downcast::<CFNumber>()
        })
        .and_then(|n| n.to_f64())
        .unwrap_or(0.0);

    let _slant_key = unsafe { kCTFontSlantTrait };
    (symbolic, weight)
}

fn target_normalized_weight(css_weight: f32) -> f64 {
    // Approximate mapping from CSS 100..=900 to CoreText -0.8..=1.0 trait scale.
    let w = f64::from(css_weight.clamp(100.0, 900.0));
    if w <= 400.0 {
        (w - 400.0) / 375.0
    } else {
        (w - 400.0) / 500.0
    }
}

fn select_best_descriptor<'a>(
    descriptors: &'a [CTFontDescriptor],
    requested: &Font,
) -> Option<&'a CTFontDescriptor> {
    let want_italic = matches!(requested.style, FontStyle::Italic | FontStyle::Oblique);
    let target_weight = target_normalized_weight(requested.weight.0);

    descriptors.iter().min_by(|a, b| {
        let (sym_a, weight_a) = descriptor_traits(a);
        let (sym_b, weight_b) = descriptor_traits(b);

        let italic_mismatch_a = ((sym_a & kCTFontItalicTrait) != 0) != want_italic;
        let italic_mismatch_b = ((sym_b & kCTFontItalicTrait) != 0) != want_italic;

        italic_mismatch_a.cmp(&italic_mismatch_b).then_with(|| {
            let diff_a = (weight_a - target_weight).abs();
            let diff_b = (weight_b - target_weight).abs();
            diff_a.total_cmp(&diff_b)
        })
    })
}

fn opentype_feature_settings(features: &crate::platform::FontFeatures) -> Option<CFArray<CFType>> {
    let list = features.tag_value_list();
    if list.is_empty() {
        return None;
    }
    let mut dicts: Vec<CFType> = Vec::new();
    for (tag, val) in list {
        // CoreText `kCTFontFeatureSettingsAttribute` uses AAT `(type, selector)` pairs.
        let (feat_type, selector): (i32, i32) = match tag.as_str() {
            "liga" | "clig" => (1, if *val != 0 { 2 } else { 3 }),
            "dlig" => (1, if *val != 0 { 4 } else { 5 }),
            "calt" => (36, if *val != 0 { 0 } else { 1 }),
            _ => continue,
        };
        // SAFETY: CoreText feature identifier keys are valid CFStringRef constants.
        let type_key = unsafe { CFString::wrap_under_get_rule(kCTFontFeatureTypeIdentifierKey) };
        let sel_key = unsafe { CFString::wrap_under_get_rule(kCTFontFeatureSelectorIdentifierKey) };
        let pair = CFDictionary::from_CFType_pairs(&[
            (type_key, CFNumber::from(feat_type).as_CFType()),
            (sel_key, CFNumber::from(selector).as_CFType()),
        ]);
        dicts.push(pair.as_CFType());
    }
    if dicts.is_empty() {
        return None;
    }
    Some(CFArray::from_CFTypes(&dicts))
}

fn cascade_list_descriptors(fallbacks: &crate::platform::FontFallbacks) -> Option<CFArray<CFType>> {
    let names = fallbacks.fallback_list();
    if names.is_empty() {
        return None;
    }
    let mut descs: Vec<CFType> = Vec::with_capacity(names.len());
    for name in names {
        let key = unsafe { CFString::wrap_under_get_rule(kCTFontFamilyNameAttribute) };
        let attrs = CFDictionary::from_CFType_pairs(&[(key, CFString::new(name).as_CFType())]);
        let desc = core_text::font_descriptor::new_from_attributes(&attrs);
        descs.push(desc.as_CFType());
    }
    Some(CFArray::from_CFTypes(&descs))
}

fn apply_font_attributes(ct_font: &CTFont, descriptor: &Font) -> Option<CTFont> {
    let mut pairs: Vec<(CFString, CFType)> = Vec::new();
    if let Some(feat_arr) = opentype_feature_settings(&descriptor.features) {
        let key = unsafe { CFString::wrap_under_get_rule(kCTFontFeatureSettingsAttribute) };
        pairs.push((key, feat_arr.as_CFType()));
    }
    if let Some(ref fallbacks) = descriptor.fallbacks
        && let Some(cascade) = cascade_list_descriptors(fallbacks)
    {
        let key = unsafe { CFString::wrap_under_get_rule(kCTFontCascadeListAttribute) };
        pairs.push((key, cascade.as_CFType()));
    }
    if pairs.is_empty() {
        return None;
    }
    let attrs_dict = CFDictionary::from_CFType_pairs(&pairs);
    let attr_desc = core_text::font_descriptor::new_from_attributes(&attrs_dict);
    // SAFETY: `ct_font` and `attr_desc` are valid CoreText references.
    let copied = unsafe {
        CTFontCreateCopyWithAttributes(
            ct_font.as_concrete_TypeRef(),
            0.0,
            ptr::null(),
            attr_desc.as_concrete_TypeRef(),
        )
    };
    if copied.is_null() {
        None
    } else {
        // SAFETY: `CTFontCreateCopyWithAttributes` follows the Create rule.
        Some(unsafe { CTFont::wrap_under_create_rule(copied) })
    }
}

fn is_emoji_font(ct_font: &CTFont, postscript_name: Option<&str>) -> bool {
    if (ct_font.symbolic_traits() & kCTFontColorGlyphsTrait) != 0 {
        return true;
    }
    matches!(
        postscript_name,
        Some("AppleColorEmoji" | ".AppleColorEmojiUI")
    )
}

fn build_loaded_font(ct_font: CTFont, postscript_name: Option<String>) -> LoadedFont {
    let units_per_em = ct_font.units_per_em().max(1);
    let pt_size = ct_font.pt_size().max(1.0);
    let scale = f64::from(units_per_em) / pt_size;
    let bbox = ct_font.bounding_box();
    let metrics = FontMetrics {
        units_per_em,
        ascent: (ct_font.ascent() * scale) as f32,
        // `FontMetrics::descent` is a positive downward magnitude; `CTFont::descent()` is positive.
        descent: (ct_font.descent().abs() * scale) as f32,
        line_gap: (ct_font.leading() * scale) as f32,
        underline_position: (ct_font.underline_position() * scale) as f32,
        underline_thickness: (ct_font.underline_thickness() * scale) as f32,
        cap_height: (ct_font.cap_height() * scale) as f32,
        x_height: (ct_font.x_height() * scale) as f32,
        bounding_box: Bounds::new(
            point(
                (bbox.origin.x * scale) as f32,
                (bbox.origin.y * scale) as f32,
            ),
            size(
                (bbox.size.width * scale) as f32,
                (bbox.size.height * scale) as f32,
            ),
        ),
    };
    let is_emoji = is_emoji_font(&ct_font, postscript_name.as_deref());
    LoadedFont {
        ct_font,
        units_per_em,
        metrics,
        is_emoji,
    }
}

impl TextBackend for CoreTextBackend {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        let mut parsed = Vec::with_capacity(fonts.len());
        for bytes in fonts {
            if bytes.is_empty() {
                return Err(PlatformError::FontLoadFailed("empty font data".to_owned()));
            }
            let desc = create_font_descriptor(bytes.as_ref()).map_err(|()| {
                PlatformError::FontLoadFailed("invalid or corrupt font data".to_owned())
            })?;
            let ct_font = core_text::font::new_from_descriptor(&desc, 16.0);
            let family = ct_font
                .get_string_by_name_key(CTFontNameSpecifier::Family)
                .unwrap_or_else(|| "Unknown".to_owned());
            parsed.push((family, desc));
        }

        {
            let mut state = self.state.write();
            for (family, desc) in parsed {
                state
                    .registered_families
                    .entry(family)
                    .or_default()
                    .push(desc);
            }
            state.font_selections.clear();
        }
        Ok(())
    }

    fn all_font_names(&self) -> Vec<String> {
        autoreleasepool(|_| {
            let cf_names = copy_available_font_family_names();
            let mut names: Vec<String> = cf_names.iter().map(|s| s.to_string()).collect();
            {
                let state = self.state.read();
                names.extend(state.registered_families.keys().cloned());
            }
            names.sort();
            names.dedup();
            names
        })
    }

    fn resolve_font(&self, descriptor: &Font) -> Result<FontId> {
        autoreleasepool(|_| {
            {
                let state = self.state.read();
                if let Some(&cached) = state.font_selections.get(descriptor) {
                    return Ok(cached);
                }
            }

            let mut candidates: Vec<&str> = Vec::with_capacity(
                1 + descriptor
                    .fallbacks
                    .as_ref()
                    .map_or(0, |f| f.fallback_list().len()),
            );
            candidates.push(descriptor.family.as_str());
            if let Some(ref fallbacks) = descriptor.fallbacks {
                for fb in fallbacks.fallback_list() {
                    candidates.push(fb.as_str());
                }
            }

            let mut resolved_font = None;
            for candidate in candidates {
                if let Some(ct_font) = self.resolve_family(candidate, descriptor) {
                    resolved_font = Some(ct_font);
                    break;
                }
            }

            let ct_font = resolved_font
                .ok_or_else(|| PlatformError::FontNotFound(descriptor.family.to_string()))?;
            let ps_name = ct_font.get_string_by_name_key(CTFontNameSpecifier::PostScript);
            let loaded = build_loaded_font(ct_font, ps_name.clone());

            let mut state = self.state.write();
            if let Some(&cached) = state.font_selections.get(descriptor) {
                return Ok(cached);
            }
            let font_id = state
                .fonts
                .try_insert(loaded)
                .map_err(|_| PlatformError::InvalidHandle)?;
            state.font_selections.insert(descriptor.clone(), font_id);
            if let Some(ps) = ps_name {
                state.font_ids_by_postscript.entry(ps).or_insert(font_id);
            }
            drop(state);
            Ok(font_id)
        })
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        let state = self.state.read();
        state
            .fonts
            .get(font_id)
            .map(|f| f.metrics)
            .unwrap_or_default()
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        {
            let state = self.state.read();
            if let Some(&cached) = state.glyph_cache.get(&(font_id, ch)) {
                return cached;
            }
        }

        let (ct_font, _, _, _) = self.loaded_font_clone(font_id)?;
        let mut utf16_buf = [0_u16; 2];
        let units = ch.encode_utf16(&mut utf16_buf);
        let mut glyphs = [0_u16; 2];
        // SAFETY: `units` and `glyphs` have identical length `units.len() <= 2`.
        let ok = unsafe {
            ct_font.get_glyphs_for_characters(
                units.as_ptr(),
                glyphs.as_mut_ptr(),
                units.len() as CFIndex,
            )
        };
        let result = if ok && glyphs[0] != 0 {
            Some(GlyphId(u32::from(glyphs[0])))
        } else {
            None
        };

        let mut state = self.state.write();
        if state.glyph_cache.len() >= GLYPH_CACHE_LIMIT {
            state.glyph_cache.clear();
        }
        state.glyph_cache.insert((font_id, ch), result);
        result
    }

    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        let (ct_font, upem, _, _) = self
            .loaded_font_clone(font_id)
            .ok_or(PlatformError::InvalidHandle)?;
        let cg_glyph: CGGlyph =
            u16::try_from(glyph_id.0).map_err(|_| PlatformError::GlyphNotFound)?;
        let rect = ct_font.get_bounding_rects_for_glyphs(kCTFontOrientationHorizontal, &[cg_glyph]);
        let scale = f64::from(upem.max(1)) / ct_font.pt_size().max(1.0);
        Ok(Bounds::new(
            point(
                (rect.origin.x * scale) as f32,
                (rect.origin.y * scale) as f32,
            ),
            size(
                (rect.size.width * scale) as f32,
                (rect.size.height * scale) as f32,
            ),
        ))
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        let (ct_font, upem, _, _) = self
            .loaded_font_clone(font_id)
            .ok_or(PlatformError::InvalidHandle)?;
        let cg_glyph: CGGlyph =
            u16::try_from(glyph_id.0).map_err(|_| PlatformError::GlyphNotFound)?;
        let mut adv = CGSize::new(0.0, 0.0);
        // SAFETY: `cg_glyph` and `adv` point to 1 valid element each.
        unsafe {
            let _total = ct_font.get_advances_for_glyphs(
                kCTFontOrientationHorizontal,
                &cg_glyph,
                &mut adv,
                1,
            );
        }
        let scale = f64::from(upem.max(1)) / ct_font.pt_size().max(1.0);
        Ok(Size::new(
            (adv.width * scale) as f32,
            (adv.height * scale) as f32,
        ))
    }

    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        let (ct_font, _, _, _) = self
            .loaded_font_clone(params.font_id)
            .ok_or(PlatformError::InvalidHandle)?;
        let cg_glyph: CGGlyph =
            u16::try_from(params.glyph_id.0).map_err(|_| PlatformError::GlyphNotFound)?;
        let scale = if params.scale_factor.is_finite() && params.scale_factor > 0.0 {
            f64::from(params.scale_factor)
        } else {
            1.0
        };
        let scaled_pt = (f64::from(params.font_size.0) * scale).max(0.0);
        if scaled_pt <= 0.0 {
            return Ok(Bounds::default());
        }
        let scaled_font = ct_font.clone_with_font_size(scaled_pt);
        let rect =
            scaled_font.get_bounding_rects_for_glyphs(kCTFontOrientationHorizontal, &[cg_glyph]);
        if !rect.size.width.is_finite()
            || !rect.size.height.is_finite()
            || rect.size.width <= 0.0
            || rect.size.height <= 0.0
        {
            return Ok(Bounds::default());
        }

        let x0 = rect.origin.x.floor() as i32;
        let x1 = (rect.origin.x + rect.size.width).ceil() as i32;
        let y_top = (-(rect.origin.y + rect.size.height)).floor() as i32;
        let y_bottom = (-rect.origin.y).ceil() as i32;

        let w = (x1 - x0).max(0);
        let h = (y_bottom - y_top).max(0);
        if w == 0 || h == 0 {
            return Ok(Bounds::default());
        }
        Ok(Bounds::new(
            point(DevicePixels(x0), DevicePixels(y_top)),
            size(DevicePixels(w), DevicePixels(h)),
        ))
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        let base_w = raster_bounds.size.width.0;
        let base_h = raster_bounds.size.height.0;
        if base_w <= 0 || base_h <= 0 {
            return Ok((Size::default(), Vec::new()));
        }

        let (ct_font, _, _, _) = self
            .loaded_font_clone(params.font_id)
            .ok_or(PlatformError::InvalidHandle)?;
        let cg_glyph: CGGlyph =
            u16::try_from(params.glyph_id.0).map_err(|_| PlatformError::GlyphNotFound)?;

        let scale = if params.scale_factor.is_finite() && params.scale_factor > 0.0 {
            f64::from(params.scale_factor)
        } else {
            1.0
        };
        let logical_pt = f64::from(params.font_size.0);
        if !logical_pt.is_finite() || logical_pt <= 0.0 {
            return Ok((Size::default(), Vec::new()));
        }

        let extra_x = i32::from(params.subpixel_variant.x > 0);
        let extra_y = i32::from(params.subpixel_variant.y > 0);
        let width_px = base_w + extra_x;
        let height_px = base_h + extra_y;
        let w = width_px as usize;
        let h = height_px as usize;

        let bytes_per_pixel = if params.is_emoji { 4 } else { 1 };
        let bytes_per_row = w
            .checked_mul(bytes_per_pixel)
            .ok_or_else(|| PlatformError::FontLoadFailed("glyph bitmap overflow".to_owned()))?;
        let total_bytes = bytes_per_row
            .checked_mul(h)
            .ok_or_else(|| PlatformError::FontLoadFailed("glyph bitmap overflow".to_owned()))?;
        let mut buffer = vec![0_u8; total_bytes];

        let ctx = if params.is_emoji {
            DEVICE_RGB_COLOR_SPACE.with(|color_space| {
                CGContext::create_bitmap_context(
                    Some(buffer.as_mut_ptr().cast()),
                    w,
                    h,
                    8,
                    bytes_per_row,
                    color_space,
                    kCGImageAlphaPremultipliedLast,
                )
            })
        } else {
            DEVICE_GRAY_COLOR_SPACE.with(|color_space| {
                CGContext::create_bitmap_context(
                    Some(buffer.as_mut_ptr().cast()),
                    w,
                    h,
                    8,
                    bytes_per_row,
                    color_space,
                    K_CG_IMAGE_ALPHA_ONLY,
                )
            })
        };

        ctx.set_allows_antialiasing(true);
        ctx.set_should_antialias(true);
        ctx.set_allows_font_subpixel_positioning(true);
        ctx.set_should_subpixel_position_fonts(true);
        ctx.set_allows_font_subpixel_quantization(false);
        ctx.set_should_subpixel_quantize_fonts(false);

        ctx.translate(
            f64::from(-raster_bounds.origin.x.0),
            f64::from(raster_bounds.origin.y.0 + height_px),
        );
        ctx.scale(scale, scale);

        if !params.is_emoji {
            ctx.set_text_drawing_mode(CGTextDrawingMode::CGTextFill);
            ctx.set_gray_fill_color(0.0, 1.0);
        }

        let sub_x = f64::from(params.subpixel_variant.x) / SUBPIXEL_VARIANTS;
        let sub_y = f64::from(params.subpixel_variant.y) / SUBPIXEL_VARIANTS;
        let draw_font = ct_font.clone_with_font_size(logical_pt);
        draw_font.draw_glyphs(
            &[cg_glyph],
            &[CGPoint::new(sub_x / scale, -sub_y / scale)],
            ctx,
        );

        Ok((
            size(DevicePixels(width_px), DevicePixels(height_px)),
            buffer,
        ))
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        #[cfg(any(test, feature = "test-support"))]
        crate::platform::record_layout_line_call();
        autoreleasepool(|_| {
            if text.is_empty() || runs.is_empty() {
                return LineLayout {
                    font_size,
                    width: px(0.0),
                    ascent: px(0.0),
                    descent: px(0.0),
                    runs: Vec::new(),
                    len: text.len(),
                };
            }

            let logical_pt = f64::from(font_size.0.max(0.0));
            if logical_pt <= 0.0 {
                return LineLayout {
                    font_size,
                    width: px(0.0),
                    ascent: px(0.0),
                    descent: px(0.0),
                    runs: Vec::new(),
                    len: text.len(),
                };
            }

            // Build O(1) lookup from UTF-16 code unit offset in `text` to UTF-8 byte offset.
            let mut utf16_to_utf8 = Vec::with_capacity(text.len() + 1);
            for (byte_idx, ch) in text.char_indices() {
                utf16_to_utf8.push(byte_idx);
                if ch.len_utf16() == 2 {
                    utf16_to_utf8.push(byte_idx);
                }
            }
            utf16_to_utf8.push(text.len());

            let mut attr_string = CFMutableAttributedString::new();
            let mut zwnj_utf16_indices: Vec<usize> = Vec::new();
            let mut max_ascent = 0.0_f32;
            let mut max_descent = 0.0_f32;
            let mut cursor_utf8 = 0_usize;
            let mut prev_font_id: Option<FontId> = None;

            for run in runs {
                let mut run_end = cursor_utf8.saturating_add(run.len).min(text.len());
                while run_end > cursor_utf8 && !text.is_char_boundary(run_end) {
                    run_end -= 1;
                }
                if run_end <= cursor_utf8 {
                    continue;
                }
                let slice = &text[cursor_utf8..run_end];
                cursor_utf8 = run_end;

                let Some((base_ct_font, _, metrics, _)) = self.loaded_font_clone(run.font_id)
                else {
                    continue;
                };
                max_ascent = max_ascent.max(metrics.ascent(font_size).0);
                max_descent = max_descent.max(metrics.descent(font_size).0);

                // Insert ZWNJ between consecutive runs sharing `FontId` so CoreText does not merge
                // adjacent runs across run boundaries.
                if prev_font_id == Some(run.font_id) {
                    let zwnj_pos = attr_string.char_len() as usize;
                    let end = attr_string.char_len();
                    attr_string.replace_str(&CFString::new("\u{200C}"), CFRange::init(end, 0));
                    zwnj_utf16_indices.push(zwnj_pos);
                }
                prev_font_id = Some(run.font_id);

                let start_utf16 = attr_string.char_len();
                attr_string.replace_str(&CFString::new(slice), CFRange::init(start_utf16, 0));
                let len_utf16 = attr_string.char_len() - start_utf16;
                if len_utf16 > 0 {
                    let sized_font = base_ct_font.clone_with_font_size(logical_pt);
                    // SAFETY: `kCTFontAttributeName` is a valid CFStringRef and `sized_font` is a CTFont.
                    unsafe {
                        attr_string.set_attribute(
                            CFRange::init(start_utf16, len_utf16),
                            kCTFontAttributeName,
                            &sized_font,
                        );
                    }
                }
            }

            let line = CTLine::new_with_attributed_string(attr_string.as_concrete_TypeRef());
            let bounds = line.get_typographic_bounds();
            let line_width = px((bounds.width as f32).max(0.0));
            let line_ascent = px(max_ascent.max(bounds.ascent as f32));
            let line_descent = px(max_descent.max((bounds.descent.abs()) as f32));

            let fallback_font_id = runs.first().map(|r| r.font_id).unwrap_or(FontId::INVALID);
            let font_attr_key = unsafe { CFString::wrap_under_get_rule(kCTFontAttributeName) };

            let mut shaped_runs: Vec<ShapedRun> = Vec::new();
            let ct_runs = line.glyph_runs();
            for ct_run in ct_runs.iter() {
                let glyph_count = ct_run.glyph_count();
                if glyph_count <= 0 {
                    continue;
                }

                let run_ct_font = ct_run.attributes().and_then(|attrs| {
                    attrs
                        .find(font_attr_key.clone())
                        .and_then(|v| v.downcast::<CTFont>())
                });

                let (run_font_id, is_emoji) = match run_ct_font {
                    Some(ref native_font) => {
                        let (fid, emoji) = self.id_for_native_font(native_font);
                        (
                            if fid.is_valid() {
                                fid
                            } else {
                                fallback_font_id
                            },
                            emoji,
                        )
                    }
                    None => (fallback_font_id, false),
                };

                let glyphs = ct_run.glyphs();
                let positions = ct_run.positions();
                let indices = ct_run.string_indices();
                let count = glyphs.len().min(positions.len()).min(indices.len());

                let mut shaped_glyphs = Vec::with_capacity(count);
                for idx in 0..count {
                    let raw_utf16 = usize::try_from(indices[idx]).unwrap_or(0);
                    if zwnj_utf16_indices.binary_search(&raw_utf16).is_ok() {
                        continue;
                    }
                    let removed_zwnj = zwnj_utf16_indices.partition_point(|&z| z < raw_utf16);
                    let orig_utf16 = raw_utf16.saturating_sub(removed_zwnj);
                    let utf8_idx = utf16_to_utf8.get(orig_utf16).copied().unwrap_or(text.len());

                    let pos = positions[idx];
                    shaped_glyphs.push(ShapedGlyph {
                        id: GlyphId(u32::from(glyphs[idx])),
                        position: Point::new(px(pos.x as f32), px(-(pos.y as f32))),
                        index: utf8_idx,
                        is_emoji,
                    });
                }

                if !shaped_glyphs.is_empty() {
                    if let Some(last) = shaped_runs.last_mut()
                        && last.font_id == run_font_id
                    {
                        last.glyphs.extend(shaped_glyphs);
                    } else {
                        shaped_runs.push(ShapedRun {
                            font_id: run_font_id,
                            glyphs: shaped_glyphs,
                        });
                    }
                }
            }

            LineLayout {
                font_size,
                width: line_width,
                ascent: line_ascent,
                descent: line_descent,
                runs: shaped_runs,
                len: text.len(),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{FontFallbacks, font};

    #[test]
    fn coretext_all_font_names_deterministic_and_bounded() {
        let backend = CoreTextBackend::new();
        let first = backend.all_font_names();
        let second = backend.all_font_names();
        assert_eq!(first, second);
        assert!(first.len() > 10);
        assert!(first.iter().any(|name| name == "Menlo"));
        assert!(first.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn coretext_add_fonts_valid_and_invalid_payloads() {
        let backend = CoreTextBackend::new();
        let empty_err = backend.add_fonts(vec![Cow::Borrowed(&[])]).unwrap_err();
        assert!(matches!(empty_err, PlatformError::FontLoadFailed(_)));

        let corrupt_err = backend
            .add_fonts(vec![Cow::Owned(vec![0xDE, 0xAD, 0xBE, 0xEF, 0, 1, 2, 3])])
            .unwrap_err();
        assert!(matches!(corrupt_err, PlatformError::FontLoadFailed(_)));

        let candidates = [
            "/System/Library/Fonts/Supplemental/Courier New.ttf",
            "/System/Library/Fonts/Monaco.ttf",
            "/System/Library/Fonts/Geneva.ttf",
        ];
        if let Some(bytes) = candidates.iter().find_map(|p| std::fs::read(p).ok()) {
            assert!(backend.add_fonts(vec![Cow::Owned(bytes)]).is_ok());
        }
    }

    #[test]
    fn coretext_resolve_font_guards_missing_family_and_supports_fallbacks() {
        let backend = CoreTextBackend::new();
        let missing = font("NonExistentSpriteFontFamilyXYZ_42");
        let err = backend.resolve_font(&missing).unwrap_err();
        assert!(matches!(err, PlatformError::FontNotFound(_)));

        let mut with_fallback = missing;
        with_fallback.fallbacks = Some(FontFallbacks::from_fonts(vec!["Menlo".to_owned()]));
        let resolved = backend.resolve_font(&with_fallback).unwrap();
        assert!(resolved.is_valid());

        let sys_ui = backend.resolve_font(&font(".SystemUIFont")).unwrap();
        assert!(sys_ui.is_valid());
    }

    #[test]
    fn coretext_font_metrics_and_scalar_glyphs() {
        let backend = CoreTextBackend::new();
        let menlo = backend.resolve_font(&font("Menlo")).unwrap();
        let metrics = backend.font_metrics(menlo);
        assert!(metrics.units_per_em > 0);
        assert!(metrics.ascent > 0.0);
        assert!(metrics.descent > 0.0);
        assert!(backend.ascent(menlo, px(16.0)).0 > 0.0);
        assert!(backend.descent(menlo, px(16.0)).0 > 0.0);

        let a = backend.glyph_for_char(menlo, 'A').unwrap();
        let m = backend.glyph_for_char(menlo, 'm').unwrap();
        assert_ne!(a.0, 0);
        assert_ne!(a, m);
        let adv_a = backend.advance(menlo, a).unwrap();
        let adv_m = backend.advance(menlo, m).unwrap();
        assert!((adv_a.width - adv_m.width).abs() < 1.0);
        let bounds = backend.typographic_bounds(menlo, a).unwrap();
        assert!(bounds.size.width > 0.0 && bounds.size.height > 0.0);

        // Non-BMP surrogate scalar lookup + unmapped PUA deterministic caching.
        let _ = backend.glyph_for_char(menlo, '🦀');
        let miss1 = backend.glyph_for_char(menlo, '\u{10FFFE}');
        let miss2 = backend.glyph_for_char(menlo, '\u{10FFFE}');
        assert_eq!(miss1, miss2);
    }

    #[test]
    fn coretext_rasterize_r8_mono_and_rgba_emoji_no_swizzle() {
        let backend = CoreTextBackend::new();
        let menlo = backend.resolve_font(&font("Menlo")).unwrap();
        let w_gid = backend.glyph_for_char(menlo, 'W').unwrap();
        let params = RenderGlyphParams {
            font_id: menlo,
            glyph_id: w_gid,
            font_size: px(16.0),
            subpixel_variant: point(0, 0),
            scale_factor: 2.0,
            is_emoji: false,
        };
        let bounds = backend.glyph_raster_bounds(&params).unwrap();
        assert!(bounds.size.width.0 > 0 && bounds.size.height.0 > 0);
        let (sz, buf) = backend.rasterize_glyph(&params, bounds).unwrap();
        assert_eq!(buf.len(), (sz.width.0 as usize) * (sz.height.0 as usize));
        assert!(buf.iter().any(|&b| b > 0));

        if let Ok(emoji_font) = backend.resolve_font(&font("Apple Color Emoji"))
            && let Some(crab) = backend.glyph_for_char(emoji_font, '🦀')
        {
            let emoji_params = RenderGlyphParams {
                font_id: emoji_font,
                glyph_id: crab,
                font_size: px(16.0),
                subpixel_variant: point(0, 0),
                scale_factor: 2.0,
                is_emoji: true,
            };
            let e_bounds = backend.glyph_raster_bounds(&emoji_params).unwrap();
            if e_bounds.size.width.0 > 0 && e_bounds.size.height.0 > 0 {
                let (e_sz, e_buf) = backend.rasterize_glyph(&emoji_params, e_bounds).unwrap();
                assert_eq!(
                    e_buf.len(),
                    (e_sz.width.0 as usize) * (e_sz.height.0 as usize) * 4
                );
            }
        }
    }

    #[test]
    fn coretext_layout_line_empty_rtl_combining_zwj_and_bom() {
        let backend = CoreTextBackend::new();
        let helv = backend.resolve_font(&font("Helvetica")).unwrap();

        let empty = backend.layout_line(
            "",
            px(14.0),
            &[FontRun {
                len: 0,
                font_id: helv,
            }],
        );
        assert_eq!(empty.len, 0);
        assert_eq!(empty.width, px(0.0));

        for sample in [
            "iiWWW",
            "e\u{0301}a\u{0308}",
            "שלום עולם",
            "👩🏽\u{200D}💻",
            "日本語🦀",
        ] {
            let layout = backend.layout_line(
                sample,
                px(16.0),
                &[FontRun {
                    len: sample.len(),
                    font_id: helv,
                }],
            );
            assert_eq!(layout.len, sample.len());
            assert!(layout.width.0 > 0.0);
            assert!(!layout.runs.is_empty());
        }

        // Consecutive same-FontId runs preserve separate glyphs without merging across runs.
        let two_runs = backend.layout_line(
            "fi",
            px(16.0),
            &[
                FontRun {
                    len: 1,
                    font_id: helv,
                },
                FontRun {
                    len: 1,
                    font_id: helv,
                },
            ],
        );
        assert_eq!(two_runs.len, 2);
        let glyph_count: usize = two_runs.runs.iter().map(|r| r.glyphs.len()).sum();
        assert_eq!(glyph_count, 2);

        // Misaligned FontRun.len inside a multi-byte UTF-8 sequence must clamp safely without panic.
        let misaligned = backend.layout_line(
            "a🦀b",
            px(16.0),
            &[
                FontRun {
                    len: 3, // lands inside 4-byte '🦀' (bytes 1..5); clamps to byte 1 ("a")
                    font_id: helv,
                },
                FontRun {
                    len: usize::MAX,
                    font_id: helv,
                },
            ],
        );
        assert_eq!(misaligned.len, "a🦀b".len());
        assert!(misaligned.width.0 > 0.0);
    }
}
