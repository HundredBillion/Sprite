//! Textures for the images a pane is showing.
//!
//! **Why Sprite keeps its own cache.** Sprite keys on the terminal's identity —
//! image id plus content generation — which is the pair that actually changes
//! when a picture changes. Each cached entry owns a [`Picture`] backed by a
//! [`sprite_ui::MutableTexture`] in native RGBA8 format, honoring
//! [`sprite_ui::VramBudget`] and [`sprite_ui::RetirementRing`] deferral.
//!
//! **Zero RGBA→BGRA swizzling.** `sprite-ui` and Metal consume RGBA8 directly,
//! so 4-byte RGBA images upload without CPU channel swizzling; narrower
//! transmitted formats (RGB, gray, gray+alpha) expand straight to RGBA8 once
//! per image generation rather than once per frame.

use std::collections::HashMap;
use std::sync::Arc;

use sprite_term::{ImagePixels, Layer, Placement};
use sprite_ui::{
    Bounds, Pixels, Point, RenderImage, TextureId, TextureLayer, TexturePlacement, bounds, point,
    px, size,
};

use crate::picture::Picture;

/// How much decoded image a pane may hold on the GPU side.
///
/// Independent of the terminal's own storage limit, as the PRD requires: the
/// terminal holds what a program transmitted, and this holds what is actually
/// being drawn. They bound different things and are exceeded at different
/// times.
pub const DEFAULT_BUDGET_BYTES: usize = 128 * 1024 * 1024;

struct Entry {
    generation: u64,
    texture: Arc<Picture>,
    bytes: usize,
    /// When this was last asked for, so the least recently *placed* image is
    /// the one evicted — not the least recently transmitted.
    last_used: u64,
}

/// One pane's textures.
pub struct GraphicsCache {
    entries: HashMap<u32, Entry>,
    budget: usize,
    used: usize,
    clock: u64,
}

impl Default for GraphicsCache {
    fn default() -> Self {
        Self::with_budget(DEFAULT_BUDGET_BYTES)
    }
}

impl GraphicsCache {
    pub fn with_budget(budget: usize) -> Self {
        Self {
            entries: HashMap::new(),
            budget,
            used: 0,
            clock: 0,
        }
    }

    /// The texture for these pixels, converting only if this is new content.
    ///
    /// Returns `None` when the image cannot be represented — a size that does
    /// not match its pixels, or one too large for the whole budget. A pane
    /// missing one image still draws its text and its other images.
    pub fn texture(&mut self, pixels: &ImagePixels) -> Option<Arc<RenderImage>> {
        self.clock += 1;
        let now = self.clock;

        if let Some(entry) = self.entries.get_mut(&pixels.id)
            && entry.generation == pixels.generation
        {
            entry.last_used = now;
            return Some(entry.texture.image());
        }

        let (_, bytes) = rgba_layout(pixels)?;
        if bytes > self.budget {
            // Refused rather than admitted and then evicting everything else to
            // make room for something that still would not fit.
            return None;
        }

        let rgba = to_rgba(pixels)?;
        let texture = Picture::from_rgba(pixels.width, pixels.height, rgba)?;

        // Replacing an entry lets go of the old picture, whose GPU copy is then
        // released before the next frame: a generation change reclaims rather
        // than accumulates.
        if let Some(previous) = self.entries.remove(&pixels.id) {
            self.used = self.used.saturating_sub(previous.bytes);
        }
        self.make_room(bytes, Some(pixels.id));

        self.entries.insert(
            pixels.id,
            Entry {
                generation: pixels.generation,
                texture: Arc::clone(&texture),
                bytes,
                last_used: now,
            },
        );
        self.used += bytes;
        Some(texture.image())
    }

    /// The texture already built for this image, if it is the current content.
    ///
    /// Drawing looks up rather than builds: textures are made when a snapshot
    /// arrives, so a frame that asked to build one would be converting during
    /// paint.
    #[cfg(test)]
    pub fn get(&self, id: u32, generation: u64) -> Option<Arc<RenderImage>> {
        self.entries
            .get(&id)
            .filter(|entry| entry.generation == generation)
            .map(|entry| entry.texture.image())
    }

    /// The generational [`TextureId`] for this image, if it is the current content.
    pub fn texture_id(&self, id: u32, generation: u64) -> Option<TextureId> {
        self.entries
            .get(&id)
            .filter(|entry| entry.generation == generation)
            .map(|entry| entry.texture.texture_id())
    }

    /// Maps a terminal graphics layer onto [`sprite_ui::TextureLayer`].
    pub const fn texture_layer(layer: Layer) -> TextureLayer {
        match layer {
            Layer::BelowBackground => TextureLayer::BelowBackground,
            Layer::BelowText => TextureLayer::BelowText,
            Layer::AboveText => TextureLayer::AboveText,
        }
    }

    /// Builds a [`TexturePlacement`] for a fixed Kitty placement against `grid_origin`.
    #[allow(clippy::too_many_arguments)]
    pub fn build_texture_placement(
        texture: TextureId,
        placement: &Placement,
        image_width: u32,
        image_height: u32,
        grid_origin: Point<Pixels>,
        cell_width: Pixels,
        cell_height: Pixels,
        display_scale: f32,
        clip: Option<Bounds<Pixels>>,
    ) -> Option<TexturePlacement> {
        if !texture.is_valid()
            || placement.is_virtual
            || !placement.visible
            || placement.source.width == 0
            || placement.source.height == 0
            || image_width == 0
            || image_height == 0
            || !display_scale.is_finite()
            || display_scale <= 0.0
        {
            return None;
        }
        let width = placement.pixel_width as f32 / display_scale;
        let height = placement.pixel_height as f32 / display_scale;
        let left = f32::from(grid_origin.x)
            + placement.viewport_column as f32 * f32::from(cell_width)
            + placement.x_offset as f32 / display_scale;
        let top = f32::from(grid_origin.y)
            + placement.viewport_row as f32 * f32::from(cell_height)
            + placement.y_offset as f32 / display_scale;
        let source_uv = bounds(
            point(
                placement.source.x as f32 / image_width as f32,
                placement.source.y as f32 / image_height as f32,
            ),
            size(
                placement.source.width as f32 / image_width as f32,
                placement.source.height as f32 / image_height as f32,
            ),
        );
        Some(TexturePlacement {
            texture,
            layer: Self::texture_layer(placement.layer),
            source_uv,
            dest_bounds: bounds(point(px(left), px(top)), size(px(width), px(height))),
            clip,
        })
    }

    /// Builds a [`TexturePlacement`] for a fixed Kitty placement against `grid_origin`.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn texture_placement(
        &self,
        placement: &Placement,
        image: &ImagePixels,
        grid_origin: Point<Pixels>,
        cell_width: Pixels,
        cell_height: Pixels,
        display_scale: f32,
        clip: Option<Bounds<Pixels>>,
    ) -> Option<TexturePlacement> {
        let texture = self.texture_id(image.id, image.generation)?;
        Self::build_texture_placement(
            texture,
            placement,
            image.width,
            image.height,
            grid_origin,
            cell_width,
            cell_height,
            display_scale,
            clip,
        )
    }

    /// Preserves current textures before admitting images into the remaining budget.
    ///
    /// A snapshot must not evict its own unchanged images while filling the cache.
    /// Returns IDs whose current pixels could not be admitted.
    pub fn refresh(&mut self, images: &[Arc<ImagePixels>]) -> Vec<u32> {
        self.entries.retain(|id, entry| {
            let keep = images
                .iter()
                .any(|image| image.id == *id && image.generation == entry.generation);
            if !keep {
                self.used = self.used.saturating_sub(entry.bytes);
            }
            keep
        });

        let mut refused = Vec::new();
        for image in images {
            if !self.entries.contains_key(&image.id)
                && rgba_layout(image)
                    .is_none_or(|(_, bytes)| bytes > self.budget.saturating_sub(self.used))
            {
                refused.push(image.id);
                continue;
            }
            if self.texture(image).is_none() {
                refused.push(image.id);
            }
        }
        refused
    }

    /// Releases everything, for a pane that is closing.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.used = 0;
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    pub fn used_bytes(&self) -> usize {
        self.used
    }

    /// Changes the budget, evicting immediately if the new one is smaller.
    ///
    /// Immediately rather than at the next image: a person who lowers the limit
    /// has asked for the memory back now, and a pane showing nothing new would
    /// otherwise hold the old textures until it did.
    pub fn set_budget(&mut self, budget: usize) {
        self.budget = budget;
        // `keep` names an image that must survive; nothing is being admitted
        // here, so no id is exempt. Zero is not special-cased because an image
        // id of zero is a real id — it is simply as evictable as any other.
        self.make_room(0, None);
    }

    /// Evicts least-recently-placed entries until `wanted` bytes will fit.
    fn make_room(&mut self, wanted: usize, keep: Option<u32>) {
        while self.used + wanted > self.budget {
            let Some(victim) = self
                .entries
                .iter()
                .filter(|(id, _)| Some(**id) != keep)
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(id, _)| *id)
            else {
                break;
            };
            if let Some(entry) = self.entries.remove(&victim) {
                self.used = self.used.saturating_sub(entry.bytes);
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    static CONVERSIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn rgba_layout(pixels: &ImagePixels) -> Option<(usize, usize)> {
    let count = (pixels.width as usize).checked_mul(pixels.height as usize)?;
    let bytes = count.checked_mul(4)?;
    if count == 0 {
        return None;
    }
    let stride = pixels.pixels.len() / count;
    if !(1..=4).contains(&stride) || count.checked_mul(stride)? != pixels.pixels.len() {
        return None;
    }
    Some((stride, bytes))
}

/// Produces native RGBA8 bytes for [`sprite_ui::MutableTexture`] without any
/// CPU RGBA→BGRA swizzling.
fn to_rgba(pixels: &ImagePixels) -> Option<Vec<u8>> {
    let (stride, bytes) = rgba_layout(pixels)?;
    #[cfg(test)]
    CONVERSIONS.with(|count| count.set(count.get() + 1));
    if stride == 4 {
        return Some(pixels.pixels.clone());
    }
    let mut out = Vec::with_capacity(bytes);
    for chunk in pixels.pixels.chunks_exact(stride) {
        let (red, green, blue, alpha) = match stride {
            3 => (chunk[0], chunk[1], chunk[2], 0xff),
            2 => (chunk[0], chunk[0], chunk[0], chunk[1]),
            1 => (chunk[0], chunk[0], chunk[0], 0xff),
            _ => return None,
        };
        out.extend_from_slice(&[red, green, blue, alpha]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sprite_term::TransmittedFormat;

    fn image(id: u32, generation: u64, size: u32, value: u8) -> ImagePixels {
        ImagePixels {
            id,
            generation,
            width: size,
            height: size,
            transmitted: TransmittedFormat::Rgba,
            pixels: vec![value; (size * size * 4) as usize],
        }
    }

    #[test]
    fn admission_checks_layout_and_budget_before_conversion() {
        let mut cache = GraphicsCache::with_budget(usize::MAX);
        for (width, height, data) in [
            (u32::MAX, u32::MAX, vec![]),
            (0, 1, vec![]),
            (2, 2, vec![0; 7]),
            (1, 1, vec![0; 5]),
        ] {
            let mut pixels = image(1, 1, 1, 0);
            pixels.width = width;
            pixels.height = height;
            pixels.pixels = data;
            CONVERSIONS.set(0);
            assert!(cache.texture(&pixels).is_none());
            assert_eq!(CONVERSIONS.get(), 0);
        }
        cache.set_budget(0);
        CONVERSIONS.set(0);
        assert!(cache.texture(&image(1, 1, 1, 0)).is_none());
        assert_eq!(CONVERSIONS.get(), 0);
    }

    #[test]
    fn exact_fit_generation_and_collective_pressure_account_for_conversions() {
        let mut cache = GraphicsCache::with_budget(8);
        CONVERSIONS.set(0);
        let first = cache.texture(&image(1, 1, 1, 1)).unwrap();
        cache.texture(&image(2, 1, 1, 2)).unwrap();
        assert_eq!(cache.used_bytes(), 8);
        assert!(Arc::ptr_eq(
            &first,
            &cache.texture(&image(1, 1, 1, 1)).unwrap()
        ));
        assert_eq!(CONVERSIONS.get(), 2);
        cache.texture(&image(3, 1, 1, 3)).unwrap();
        assert!(cache.get(2, 1).is_none());
        let changed = cache.texture(&image(1, 2, 1, 4)).unwrap();
        assert!(!Arc::ptr_eq(&first, &changed));
        assert_eq!(cache.used_bytes(), 8);
        assert_eq!(CONVERSIONS.get(), 4);
        for _ in 0..2 {
            assert!(cache.texture(&image(1, 3, 2, 5)).is_none());
        }
        assert_eq!(CONVERSIONS.get(), 4);
        assert!(cache.get(1, 2).is_some());
        assert!(cache.get(1, 3).is_none());
    }

    #[test]
    fn over_budget_images_never_allocate_conversion_output() {
        let mut cache = GraphicsCache::with_budget(63);
        let pixels = image(1, 1, 4, 17);
        CONVERSIONS.set(0);
        assert!(cache.texture(&pixels).is_none());
        assert!(cache.texture(&pixels).is_none());
        assert_eq!(CONVERSIONS.get(), 0, "refused images must not convert");
        assert_eq!(cache.used_bytes(), 0);
    }

    #[test]
    fn maximum_image_id_is_evictable() {
        let mut cache = GraphicsCache::with_budget(1024);
        let mut image = image(1, 1, 1, 1);
        image.id = u32::MAX;
        assert!(cache.texture(&image).is_some());
        cache.set_budget(0);
        assert!(cache.is_empty());
        assert_eq!(cache.used_bytes(), 0);
    }

    /// `sprite-ui` and Metal sample RGBA8 directly, so RGBA input reaches the
    /// GPU in red, green, blue, alpha order without any CPU channel swizzle.
    #[test]
    fn pixels_reach_the_gpu_in_rgba_order_without_swizzling() {
        let pixels = ImagePixels {
            id: 1,
            generation: 1,
            width: 1,
            height: 1,
            transmitted: TransmittedFormat::Rgba,
            pixels: vec![0x10, 0x20, 0x30, 0x40],
        };

        assert_eq!(
            to_rgba(&pixels).expect("rgba bytes"),
            vec![0x10, 0x20, 0x30, 0x40],
            "native RGBA8 order — no CPU RGBA→BGRA swizzle"
        );
    }

    #[test]
    fn stored_formats_other_than_rgba_are_expanded() {
        let rgb = ImagePixels {
            id: 1,
            generation: 1,
            width: 1,
            height: 1,
            transmitted: TransmittedFormat::Rgb,
            pixels: vec![0x10, 0x20, 0x30],
        };
        assert_eq!(
            to_rgba(&rgb).expect("converted"),
            vec![0x10, 0x20, 0x30, 0xff],
            "opaque RGBA, since no alpha was sent"
        );

        let gray = ImagePixels {
            id: 2,
            generation: 1,
            width: 1,
            height: 1,
            transmitted: TransmittedFormat::Gray,
            pixels: vec![0x77],
        };
        assert_eq!(
            to_rgba(&gray).expect("converted"),
            vec![0x77, 0x77, 0x77, 0xff]
        );

        let gray_alpha = ImagePixels {
            id: 3,
            generation: 1,
            width: 1,
            height: 1,
            transmitted: TransmittedFormat::GrayAlpha,
            pixels: vec![0x55, 0x80],
        };
        assert_eq!(
            to_rgba(&gray_alpha).expect("converted"),
            vec![0x55, 0x55, 0x55, 0x80]
        );
    }

    #[test]
    fn pixels_that_do_not_match_their_declared_size_are_refused() {
        let lying = ImagePixels {
            id: 1,
            generation: 1,
            width: 8,
            height: 8,
            transmitted: TransmittedFormat::Rgba,
            pixels: vec![0; 12],
        };
        assert!(to_rgba(&lying).is_none());

        let empty = ImagePixels {
            id: 2,
            generation: 1,
            width: 0,
            height: 0,
            transmitted: TransmittedFormat::Rgba,
            pixels: Vec::new(),
        };
        assert!(to_rgba(&empty).is_none());
    }

    #[test]
    fn texture_placements_map_all_three_layers_and_uv_bounds() {
        let mut cache = GraphicsCache::default();
        let img = image(7, 1, 8, 0x55);
        let render_img = cache.texture(&img).expect("admitted");
        let tex_id = cache.texture_id(7, 1).expect("live texture id");
        assert!(tex_id.is_valid());
        assert_eq!(render_img.texture_id(), Some(tex_id));

        for (term_layer, ui_layer) in [
            (Layer::BelowBackground, TextureLayer::BelowBackground),
            (Layer::BelowText, TextureLayer::BelowText),
            (Layer::AboveText, TextureLayer::AboveText),
        ] {
            let placement = Placement {
                image: 7,
                placement: 1,
                layer: term_layer,
                viewport_column: 2,
                viewport_row: 3,
                x_offset: 4,
                y_offset: 6,
                source: sprite_term::Rectangle {
                    x: 2,
                    y: 4,
                    width: 4,
                    height: 2,
                },
                pixel_width: 32,
                pixel_height: 16,
                columns: 2,
                rows: 1,
                is_virtual: false,
                visible: true,
            };
            let tp = cache
                .texture_placement(
                    &placement,
                    &img,
                    point(px(10.0), px(20.0)),
                    px(8.0),
                    px(16.0),
                    2.0,
                    None,
                )
                .expect("placement");
            assert_eq!(tp.texture, tex_id);
            assert_eq!(tp.layer, ui_layer);
            assert_eq!(tp.source_uv, bounds(point(0.25, 0.5), size(0.5, 0.25)));
            assert_eq!(
                tp.dest_bounds,
                bounds(point(px(28.0), px(71.0)), size(px(16.0), px(8.0)))
            );
        }
    }

    /// The point of the cache: one conversion per generation, however many
    /// frames ask for it.
    #[test]
    fn a_still_image_is_converted_once_however_often_it_is_drawn() {
        let mut cache = GraphicsCache::default();
        let pixels = image(1, 7, 4, 0x40);

        let first = cache.texture(&pixels).expect("a texture");
        for _ in 0..10 {
            let again = cache.texture(&pixels).expect("a texture");
            assert!(
                Arc::ptr_eq(&first, &again),
                "the same texture, so nothing was converted again"
            );
        }
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn new_content_under_one_id_replaces_the_texture_and_releases_the_old() {
        let mut cache = GraphicsCache::default();

        let first = cache.texture(&image(1, 1, 4, 0x10)).expect("a texture");
        let bytes_after_first = cache.used_bytes();
        let second = cache.texture(&image(1, 2, 4, 0x20)).expect("a texture");

        assert!(
            !Arc::ptr_eq(&first, &second),
            "a new generation is a new texture"
        );
        assert_eq!(
            cache.len(),
            1,
            "and the old one is gone, not kept beside it"
        );
        assert_eq!(
            cache.used_bytes(),
            bytes_after_first,
            "so the memory is reclaimed rather than doubled"
        );
    }

    /// A pane that has shown a thousand images holds textures for the few it is
    /// showing now.
    #[test]
    fn images_no_longer_shown_are_evicted() {
        let mut cache = GraphicsCache::default();
        for id in 0..1000 {
            assert!(cache.refresh(&[Arc::new(image(id, 1, 4, 0x30))]).is_empty());
        }

        assert_eq!(cache.len(), 1, "one image on screen, one texture held");
        assert_eq!(cache.used_bytes(), 4 * 4 * 4);
    }

    #[test]
    fn closing_a_pane_releases_every_texture() {
        let mut cache = GraphicsCache::default();
        cache.texture(&image(1, 1, 8, 0x10));
        cache.texture(&image(2, 1, 8, 0x20));
        assert_eq!(cache.len(), 2);

        cache.clear();

        assert!(cache.is_empty());
        assert_eq!(cache.used_bytes(), 0);
    }

    /// A lowered limit is a request for the memory back now, not at whatever
    /// moment the pane happens to show its next image.
    #[test]
    fn lowering_the_budget_releases_textures_at_once() {
        let mut cache = GraphicsCache::with_budget(4096);
        cache.texture(&image(1, 1, 8, 0x10));
        cache.texture(&image(2, 1, 8, 0x20));
        let before = cache.used_bytes();
        assert!(before > 0, "two images are held");

        cache.set_budget(before / 2);
        assert!(
            cache.used_bytes() <= before / 2,
            "the memory is given back when the limit falls, not at the next image"
        );
    }

    /// The GPU-side ceiling is its own limit, and is enforced by evicting what
    /// was placed longest ago rather than whatever the map happens to yield.
    #[test]
    fn the_budget_evicts_the_least_recently_placed() {
        // Room for two 8x8 textures (256 bytes each) and not three.
        let mut cache = GraphicsCache::with_budget(600);

        cache.texture(&image(1, 1, 8, 0x10)).expect("a texture");
        cache.texture(&image(2, 1, 8, 0x20)).expect("a texture");
        // Touching image 1 makes image 2 the least recently placed.
        cache.texture(&image(1, 1, 8, 0x10)).expect("a texture");
        cache.texture(&image(3, 1, 8, 0x30)).expect("a texture");

        assert!(cache.used_bytes() <= 600, "inside the budget");
        assert_eq!(cache.len(), 2);
        assert!(
            cache.entries.contains_key(&1),
            "the recently drawn image survived"
        );
        assert!(
            !cache.entries.contains_key(&2),
            "and the one nobody had drawn for longest went"
        );
    }

    #[test]
    fn an_image_larger_than_the_whole_budget_is_refused_rather_than_emptying_it() {
        let mut cache = GraphicsCache::with_budget(1024);
        cache.texture(&image(1, 1, 8, 0x10)).expect("a texture");

        // 32x32 RGBA is 4 KiB: larger than the entire budget.
        assert!(
            cache.texture(&image(2, 1, 32, 0x20)).is_none(),
            "refused, because admitting it would evict everything and still not fit"
        );
        assert_eq!(
            cache.len(),
            1,
            "the image already being drawn was not sacrificed for it"
        );
    }
    #[test]
    fn every_image_id_is_evicted_when_the_budget_becomes_zero() {
        for id in [0, u32::MAX] {
            let mut cache = GraphicsCache::with_budget(1024);
            assert!(cache.texture(&image(id, 1, 16, 255)).is_some());
            cache.set_budget(0);
            assert_eq!(cache.used_bytes(), 0, "image id {id} must obey the budget");
            assert!(cache.get(id, 1).is_none());
        }
    }

    #[test]
    fn every_way_the_cache_lets_go_of_a_texture_releases_its_gpu_copy() {
        use crate::picture::released_by;
        // Room for two 1×1 images.
        let mut cache = GraphicsCache::with_budget(8);
        cache.texture(&image(1, 1, 1, 1)).unwrap();
        assert_eq!(
            released_by(|| {
                cache.texture(&image(1, 2, 1, 1)).unwrap();
            }),
            1,
            "a new generation replaces the old picture"
        );
        cache.texture(&image(2, 1, 1, 2)).unwrap();
        assert_eq!(
            released_by(|| {
                cache.texture(&image(3, 1, 1, 3)).unwrap();
            }),
            1,
            "the least recently placed picture is evicted for room"
        );
        assert_eq!(
            released_by(|| {
                cache.refresh(&[Arc::new(image(3, 1, 1, 3))]);
            }),
            1,
            "a picture no longer shown"
        );
        assert_eq!(released_by(|| cache.clear()), 1, "cleared");
        cache.texture(&image(4, 1, 1, 4)).unwrap();
        cache.texture(&image(4, 1, 1, 4)).unwrap();
        assert_eq!(
            released_by(|| drop(cache)),
            1,
            "dropped with its pane, once"
        );
    }
}

#[cfg(test)]
#[path = "graphics_cache_snapshot_tests.rs"]
mod snapshot_tests;
