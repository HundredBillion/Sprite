//! Headless [`GpuBackend`] implementation for deterministic visual, Z-order, VRAM, and atlas tests.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::geometry::{
    Background, Bounds, DevicePixels, Hsla, Point, Rgba, ScaledPixels, Size, point, size,
};
use crate::gpu::{
    AtlasTextureId, AtlasTextureKind, DEFAULT_VRAM_BUDGET_BYTES, DrawnKind, DrawnPrimitive,
    GlyphPrimitive, GpuBackend, GpuError, GridCellInstance, GridDecorationInstance,
    MAX_TEXTURE_DIMENSION, PathPrimitive, QuadPrimitive, RetirementRing, ShadowPrimitive,
    SpritePrimitive, TextureLayer, TexturePlacementRef, UnderlinePrimitive, VramBudget,
};
use crate::id::TextureId;
use crate::retained::{alloc_texture_id, free_texture_id, live_bytes_for_handle};

const TEST_GPU_FRAMES_IN_FLIGHT: u64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RecordedAtlasTile {
    Drawn(AtlasTextureId, u32),
    Uploaded(AtlasTextureId, i32, i32),
}

#[derive(Clone, Debug)]
struct TestTextureRecord {
    width: u32,
    height: u32,
    byte_len: usize,
    pixels: Vec<u8>,
    retired: bool,
}

/// Deterministic headless GPU backend recording primitives, clip masks, atlas tiles,
/// VRAM budget enforcement, and deferred [`RetirementRing`] frees.
#[derive(Debug)]
pub struct TestGpu {
    max_dim: u32,
    vram_budget: VramBudget,
    frame_index: u64,
    completed_frame: u64,
    viewport: Size<DevicePixels>,
    scale_factor: f32,
    drawn_primitives: Vec<DrawnPrimitive>,
    textures: FxHashMap<TextureId, TestTextureRecord>,
    retirement_ring: RetirementRing<(TextureId, usize)>,
    referenced_mutable_textures: FxHashSet<TextureId>,
    atlas_tiles: FxHashSet<RecordedAtlasTile>,
}

impl Default for TestGpu {
    fn default() -> Self {
        Self::new()
    }
}

impl TestGpu {
    /// Creates a [`TestGpu`] with default limits (`MAX_TEXTURE_DIMENSION`, 512 MiB VRAM).
    pub fn new() -> Self {
        Self::with_limits(MAX_TEXTURE_DIMENSION, DEFAULT_VRAM_BUDGET_BYTES)
    }

    /// Creates a [`TestGpu`] capped at `max_dim.min(MAX_TEXTURE_DIMENSION)` and `vram_limit`.
    pub fn with_limits(max_dim: u32, vram_limit: usize) -> Self {
        Self {
            max_dim: max_dim.min(MAX_TEXTURE_DIMENSION),
            vram_budget: VramBudget::new(vram_limit),
            frame_index: 0,
            completed_frame: 0,
            viewport: Size::default(),
            scale_factor: 1.0,
            drawn_primitives: Vec::new(),
            textures: FxHashMap::default(),
            retirement_ring: RetirementRing::new(),
            referenced_mutable_textures: FxHashSet::default(),
            atlas_tiles: FxHashSet::default(),
        }
    }

    /// Marks GPU commands up through `frame` complete and reclaims eligible retired textures.
    pub fn complete_frame(&mut self, frame: u64) -> usize {
        self.completed_frame = self.completed_frame.max(frame);
        self.reclaim_retired()
    }

    /// Reclaims all retired textures whose retirement frame `<= completed_frame`.
    pub fn reclaim_retired(&mut self) -> usize {
        let textures = &mut self.textures;
        let budget = &self.vram_budget;
        self.retirement_ring
            .reclaim(self.completed_frame, |(id, bytes)| {
                textures.remove(&id);
                budget.release(bytes);
                free_texture_id(id);
            })
    }

    /// Returns the number of textures waiting in the [`RetirementRing`].
    pub fn pending_retirements(&self) -> usize {
        self.retirement_ring.pending_count()
    }

    /// Returns the monotonic frame index counter.
    pub const fn current_frame(&self) -> u64 {
        self.frame_index
    }

    /// Returns the most recent viewport size passed to [`GpuBackend::begin_frame`].
    pub const fn viewport(&self) -> Size<DevicePixels> {
        self.viewport
    }

    /// Returns the most recent scale factor passed to [`GpuBackend::begin_frame`].
    pub const fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    /// Returns a reference to this backend's [`VramBudget`].
    pub const fn vram_budget(&self) -> &VramBudget {
        &self.vram_budget
    }

    /// Returns stored RGBA8 pixels for `id` if currently allocated.
    pub fn texture_pixels(&self, id: TextureId) -> Option<&[u8]> {
        self.textures.get(&id).map(|rec| rec.pixels.as_slice())
    }

    fn record_retained_grid(
        &mut self,
        surface_bounds: Option<Bounds<ScaledPixels>>,
        clip: Bounds<ScaledPixels>,
        row_slots: &[u32],
        cells: &[GridCellInstance],
        decorations: &[GridDecorationInstance],
        placements: &[TexturePlacementRef],
    ) {
        let _ = (row_slots, cells);
        for placement in placements {
            if placement.texture.is_valid() {
                self.referenced_mutable_textures.insert(placement.texture);
            }
        }

        // Stage 1: BelowBackground inline texture placements.
        for placement in placements {
            if placement.layer == TextureLayer::BelowBackground {
                self.drawn_primitives.push(DrawnPrimitive {
                    kind: DrawnKind::PolychromeSprite,
                    bounds: placement.dest_bounds,
                    background: None,
                    clip: placement.clip,
                });
            }
        }

        // Stage 2: grid_bg surface pass.
        if let Some(bounds) = surface_bounds {
            self.drawn_primitives.push(DrawnPrimitive {
                kind: DrawnKind::Surface,
                bounds,
                background: None,
                clip,
            });
        }

        // Stage 3: BelowText inline texture placements.
        for placement in placements {
            if placement.layer == TextureLayer::BelowText {
                self.drawn_primitives.push(DrawnPrimitive {
                    kind: DrawnKind::PolychromeSprite,
                    bounds: placement.dest_bounds,
                    background: None,
                    clip: placement.clip,
                });
            }
        }

        // Stage 4: grid_fg decorations (underlines, strikethroughs, cursors).
        for deco in decorations {
            let color = Hsla::from(Rgba {
                r: f32::from(deco.color_rgba[0]) / 255.0,
                g: f32::from(deco.color_rgba[1]) / 255.0,
                b: f32::from(deco.color_rgba[2]) / 255.0,
                a: f32::from(deco.color_rgba[3]) / 255.0,
            });
            self.drawn_primitives.push(DrawnPrimitive {
                kind: DrawnKind::Underline,
                bounds: Bounds::new(
                    point(ScaledPixels(deco.bounds[0]), ScaledPixels(deco.bounds[1])),
                    size(ScaledPixels(deco.bounds[2]), ScaledPixels(deco.bounds[3])),
                ),
                background: Some(Background::from(color)),
                clip,
            });
        }

        // Stage 5: AboveText inline texture placements.
        for placement in placements {
            if placement.layer == TextureLayer::AboveText {
                self.drawn_primitives.push(DrawnPrimitive {
                    kind: DrawnKind::PolychromeSprite,
                    bounds: placement.dest_bounds,
                    background: None,
                    clip: placement.clip,
                });
            }
        }
    }
}

impl Drop for TestGpu {
    fn drop(&mut self) {
        let textures = &mut self.textures;
        let budget = &self.vram_budget;
        let _drained = self.retirement_ring.drain_all(|(id, bytes)| {
            textures.remove(&id);
            budget.release(bytes);
            free_texture_id(id);
        });
        for (id, rec) in self.textures.drain() {
            self.vram_budget.release(rec.byte_len);
            free_texture_id(id);
        }
    }
}

impl GpuBackend for TestGpu {
    fn begin_frame(&mut self, viewport: Size<DevicePixels>, scale_factor: f32) {
        self.viewport = viewport;
        self.scale_factor = scale_factor;
        self.drawn_primitives.clear();
        self.referenced_mutable_textures.clear();
    }

    fn draw_quad(&mut self, quad: &QuadPrimitive) {
        self.drawn_primitives.push(DrawnPrimitive {
            kind: DrawnKind::Quad,
            bounds: quad.bounds,
            background: Some(quad.background),
            clip: quad.clip,
        });
    }

    fn draw_shadow(&mut self, shadow: &ShadowPrimitive) {
        self.drawn_primitives.push(DrawnPrimitive {
            kind: DrawnKind::Shadow,
            bounds: shadow.bounds,
            background: Some(Background::from(shadow.color)),
            clip: shadow.clip,
        });
    }

    fn draw_glyph(&mut self, glyph: &GlyphPrimitive) {
        self.atlas_tiles.insert(RecordedAtlasTile::Drawn(
            glyph.tile.texture_id,
            glyph.tile.tile_id,
        ));
        self.drawn_primitives.push(DrawnPrimitive {
            kind: DrawnKind::MonochromeSprite,
            bounds: glyph.bounds,
            background: Some(Background::from(glyph.color)),
            clip: glyph.clip,
        });
    }

    fn draw_sprite(&mut self, sprite: &SpritePrimitive) {
        if sprite.texture.is_valid() {
            self.referenced_mutable_textures.insert(sprite.texture);
        }
        self.drawn_primitives.push(DrawnPrimitive {
            kind: DrawnKind::PolychromeSprite,
            bounds: sprite.bounds,
            background: None,
            clip: sprite.clip,
        });
    }

    fn draw_path(&mut self, path: &PathPrimitive) {
        self.drawn_primitives.push(DrawnPrimitive {
            kind: DrawnKind::Path,
            bounds: path.bounds,
            background: Some(Background::from(path.color)),
            clip: path.clip,
        });
    }

    fn draw_underline(&mut self, underline: &UnderlinePrimitive) {
        self.drawn_primitives.push(DrawnPrimitive {
            kind: DrawnKind::Underline,
            bounds: underline.bounds,
            background: Some(Background::from(underline.color)),
            clip: underline.clip,
        });
    }

    fn draw_retained_grid(
        &mut self,
        origin: Point<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        row_slots: &[u32],
        cells: &[GridCellInstance],
        decorations: &[GridDecorationInstance],
        placements: &[TexturePlacementRef],
    ) {
        let has_content = !row_slots.is_empty()
            || !cells.is_empty()
            || !decorations.is_empty()
            || !placements.is_empty();
        let surface_bounds = if has_content {
            let rows_len = row_slots.len().max(1);
            let cols_len = if !row_slots.is_empty() && !cells.is_empty() {
                (cells.len() / row_slots.len()).max(1)
            } else {
                1
            };
            let mut grid_bounds = Bounds::new(
                origin,
                size(
                    ScaledPixels((cols_len as f32) * 8.0 * self.scale_factor.max(1.0)),
                    ScaledPixels((rows_len as f32) * 16.0 * self.scale_factor.max(1.0)),
                ),
            );
            for placement in placements {
                if !placement.dest_bounds.is_empty() {
                    grid_bounds = grid_bounds.union(&placement.dest_bounds);
                }
            }
            Some(grid_bounds)
        } else {
            None
        };
        self.record_retained_grid(
            surface_bounds,
            clip,
            row_slots,
            cells,
            decorations,
            placements,
        );
    }

    fn draw_retained_grid_in_bounds(
        &mut self,
        bounds: Bounds<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        row_slots: &[u32],
        cells: &[GridCellInstance],
        decorations: &[GridDecorationInstance],
        placements: &[TexturePlacementRef],
    ) {
        self.record_retained_grid(
            Some(bounds),
            clip,
            row_slots,
            cells,
            decorations,
            placements,
        );
    }

    fn end_frame(&mut self) {
        self.frame_index += 1;
        if let Some(done) = self.frame_index.checked_sub(TEST_GPU_FRAMES_IN_FLIGHT) {
            self.complete_frame(done);
        }
    }

    fn create_texture(
        &mut self,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Result<TextureId, GpuError> {
        if width == 0 || height == 0 || width > self.max_dim || height > self.max_dim {
            return Err(GpuError::InvalidDimensions {
                width,
                height,
                max: self.max_dim,
            });
        }

        let Some(expected) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px_count| px_count.checked_mul(4))
        else {
            return Err(GpuError::PixelBufferMismatch {
                expected: usize::MAX,
                actual: pixels.len(),
            });
        };

        if pixels.len() != expected {
            return Err(GpuError::PixelBufferMismatch {
                expected,
                actual: pixels.len(),
            });
        }

        self.vram_budget
            .try_reserve(expected)
            .map_err(GpuError::VramBudgetExceeded)?;

        let id = alloc_texture_id();
        self.textures.insert(
            id,
            TestTextureRecord {
                width,
                height,
                byte_len: expected,
                pixels: pixels.to_vec(),
                retired: false,
            },
        );
        Ok(id)
    }

    fn update_texture(
        &mut self,
        id: TextureId,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Result<(), GpuError> {
        let Some(rec) = self.textures.get_mut(&id) else {
            return Err(GpuError::InvalidTexture(id));
        };
        if rec.retired {
            return Err(GpuError::InvalidTexture(id));
        }

        let Some(end_x) = x.checked_add(width) else {
            return Err(GpuError::OutOfBoundsRegion);
        };
        let Some(end_y) = y.checked_add(height) else {
            return Err(GpuError::OutOfBoundsRegion);
        };
        if end_x > rec.width || end_y > rec.height {
            return Err(GpuError::OutOfBoundsRegion);
        }

        let Some(expected) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px_count| px_count.checked_mul(4))
        else {
            return Err(GpuError::OutOfBoundsRegion);
        };
        if pixels.len() != expected {
            return Err(GpuError::PixelBufferMismatch {
                expected,
                actual: pixels.len(),
            });
        }

        let row_bytes = (width as usize) * 4;
        let stride = (rec.width as usize) * 4;
        let x_offset = (x as usize) * 4;
        for row in 0..(height as usize) {
            let src_start = row * row_bytes;
            let dst_start = (y as usize + row) * stride + x_offset;
            if let (Some(src), Some(dst)) = (
                pixels.get(src_start..src_start + row_bytes),
                rec.pixels.get_mut(dst_start..dst_start + row_bytes),
            ) {
                dst.copy_from_slice(src);
            }
        }
        Ok(())
    }

    fn retire_texture(&mut self, id: TextureId) {
        let Some(rec) = self.textures.get_mut(&id) else {
            return;
        };
        if rec.retired {
            return;
        }
        rec.retired = true;
        self.retirement_ring
            .retire(self.frame_index, (id, rec.byte_len));
    }

    fn upload_atlas_tile(
        &mut self,
        kind: AtlasTextureKind,
        page: u16,
        origin: Point<DevicePixels>,
        tile_size: Size<DevicePixels>,
        pixels: &[u8],
    ) -> Result<(), GpuError> {
        if tile_size.width.0 <= 0 || tile_size.height.0 <= 0 {
            return Err(GpuError::InvalidDimensions {
                width: tile_size.width.0.max(0) as u32,
                height: tile_size.height.0.max(0) as u32,
                max: self.max_dim,
            });
        }
        let channels = match kind {
            AtlasTextureKind::Monochrome => 1_usize,
            AtlasTextureKind::Polychrome => 4_usize,
        };
        let Some(expected) = (tile_size.width.0 as usize)
            .checked_mul(tile_size.height.0 as usize)
            .and_then(|n| n.checked_mul(channels))
        else {
            return Err(GpuError::PixelBufferMismatch {
                expected: usize::MAX,
                actual: pixels.len(),
            });
        };
        if pixels.len() != expected {
            return Err(GpuError::PixelBufferMismatch {
                expected,
                actual: pixels.len(),
            });
        }
        self.atlas_tiles.insert(RecordedAtlasTile::Uploaded(
            AtlasTextureId {
                index: u32::from(page),
                kind,
            },
            origin.x.0,
            origin.y.0,
        ));
        Ok(())
    }

    fn max_texture_dimension(&self) -> u32 {
        self.max_dim
    }

    fn atlas_tile_count(&self) -> usize {
        self.atlas_tiles.len()
    }

    fn live_texture_bytes(&self) -> usize {
        let own = self.vram_budget.used_bytes();
        let referenced: usize = self
            .referenced_mutable_textures
            .iter()
            .filter_map(|id| live_bytes_for_handle(*id))
            .sum();
        own + referenced
    }

    fn completed_frame(&self) -> u64 {
        self.completed_frame
    }

    fn drawn_primitives(&self) -> &[DrawnPrimitive] {
        &self.drawn_primitives
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{bounds, px, rgb};
    use crate::retained::{MutableTexture, TexturePlacement};

    fn sp_bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<ScaledPixels> {
        bounds(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(w), ScaledPixels(h)),
        )
    }

    #[test]
    fn test_gpu_validates_textures_and_defers_retirement() {
        let mut gpu = TestGpu::with_limits(64, 128);
        assert_eq!(gpu.max_texture_dimension(), 64);

        assert!(gpu.create_texture(0, 4, &[]).is_err());
        assert!(gpu.create_texture(65, 1, &[0; 65 * 4]).is_err());
        assert!(gpu.create_texture(4, 4, &[0; 12]).is_err());
        assert!(gpu.create_texture(u32::MAX, 2, &[]).is_err());
        assert_eq!(gpu.live_texture_bytes(), 0);

        let id = gpu.create_texture(4, 4, &[7; 64]).expect("4x4 texture");
        assert_eq!(gpu.live_texture_bytes(), 64);

        assert!(gpu.update_texture(id, 3, 0, 2, 1, &[1; 8]).is_err());
        assert!(gpu.update_texture(id, u32::MAX, 0, 1, 1, &[1; 4]).is_err());
        gpu.update_texture(id, 1, 1, 2, 2, &[9; 16])
            .expect("valid update");
        assert_eq!(gpu.texture_pixels(id).unwrap()[(4 + 1) * 4], 9);

        // Retiring defers VRAM release until GPU frame completes.
        gpu.retire_texture(id);
        assert_eq!(gpu.pending_retirements(), 1);
        assert_eq!(gpu.live_texture_bytes(), 64);
        assert!(gpu.update_texture(id, 0, 0, 1, 1, &[0; 4]).is_err());

        gpu.end_frame();
        assert_eq!(gpu.live_texture_bytes(), 64);
        gpu.complete_frame(0);
        assert_eq!(gpu.pending_retirements(), 0);
        assert_eq!(gpu.live_texture_bytes(), 0);
    }

    #[test]
    fn test_gpu_records_z_order_clips_and_atlas_tiles() {
        let budget = VramBudget::new(4096);
        let tex = MutableTexture::create_rgba(&budget, 4, 4, &[255; 64]).expect("mutable tex");

        let mut gpu = TestGpu::new();
        let clip = sp_bounds(0.0, 0.0, 100.0, 100.0);
        gpu.begin_frame(size(DevicePixels(100), DevicePixels(100)), 1.0);
        gpu.draw_quad(&QuadPrimitive {
            bounds: sp_bounds(0.0, 0.0, 50.0, 50.0),
            clip,
            corner_radii: Default::default(),
            border_widths: Default::default(),
            background: Background::from(rgb(0x112233)),
            border_color: Default::default(),
            border_style: Default::default(),
        });

        let placements = [
            TexturePlacement {
                texture: tex.handle(),
                layer: TextureLayer::BelowBackground,
                source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
                dest_bounds: bounds(point(px(0.0), px(0.0)), size(px(10.0), px(10.0))),
                clip: None,
            }
            .to_ref(1.0, clip),
            TexturePlacement {
                texture: tex.handle(),
                layer: TextureLayer::BelowText,
                source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
                dest_bounds: bounds(point(px(0.0), px(0.0)), size(px(20.0), px(20.0))),
                clip: None,
            }
            .to_ref(1.0, clip),
            TexturePlacement {
                texture: tex.handle(),
                layer: TextureLayer::AboveText,
                source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
                dest_bounds: bounds(point(px(0.0), px(0.0)), size(px(30.0), px(30.0))),
                clip: None,
            }
            .to_ref(1.0, clip),
        ];
        gpu.draw_retained_grid(
            point(ScaledPixels(0.0), ScaledPixels(0.0)),
            clip,
            &[0],
            &[GridCellInstance::default()],
            &[],
            &placements,
        );
        gpu.upload_atlas_tile(
            AtlasTextureKind::Monochrome,
            0,
            point(DevicePixels(0), DevicePixels(0)),
            size(DevicePixels(8), DevicePixels(8)),
            &[255; 64],
        )
        .expect("upload atlas tile");
        gpu.end_frame();

        let prims = gpu.drawn_primitives();
        assert_eq!(prims.len(), 5);
        assert_eq!(prims[0].kind, DrawnKind::Quad);
        assert_eq!(prims[1].bounds.size.width.0, 10.0);
        assert_eq!(prims[2].kind, DrawnKind::Surface);
        assert_eq!(prims[3].bounds.size.width.0, 20.0);
        assert_eq!(prims[4].bounds.size.width.0, 30.0);
        assert_eq!(gpu.live_texture_bytes(), 64);
        assert_eq!(gpu.atlas_tile_count(), 1);
    }

    #[test]
    fn test_gpu_draw_retained_grid_in_bounds_uses_explicit_bounds_and_fractional_scale() {
        let mut gpu = TestGpu::new();
        let clip = sp_bounds(0.0, 0.0, 200.0, 200.0);
        gpu.begin_frame(size(DevicePixels(200), DevicePixels(200)), 0.5);
        gpu.draw_retained_grid_in_bounds(
            sp_bounds(4.0, 6.0, 18.0, 24.0),
            clip,
            &[0, 1],
            &[GridCellInstance::default(); 6],
            &[],
            &[],
        );
        gpu.end_frame();

        let prims = gpu.drawn_primitives();
        assert_eq!(prims.len(), 1);
        assert_eq!(prims[0].kind, DrawnKind::Surface);
        assert_eq!(prims[0].bounds, sp_bounds(4.0, 6.0, 18.0, 24.0));
    }

    #[test]
    fn test_gpu_texture_id_isolated_from_mutable_texture() {
        let budget = VramBudget::new(4096);
        let tex_m = MutableTexture::create_rgba(&budget, 4, 4, &[0x11; 64]).expect("mutable tex");
        let mut gpu = TestGpu::new();
        let tex_b = gpu.create_texture(4, 4, &[0x22; 64]).expect("backend tex");
        assert_ne!(tex_m.handle(), tex_b);

        let clip = sp_bounds(0.0, 0.0, 100.0, 100.0);
        gpu.begin_frame(size(DevicePixels(100), DevicePixels(100)), 1.0);
        gpu.draw_sprite(&SpritePrimitive {
            bounds: sp_bounds(0.0, 0.0, 16.0, 16.0),
            clip,
            texture: tex_b,
            source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
            opacity: 1.0,
        });
        gpu.end_frame();

        assert_eq!(gpu.live_texture_bytes(), 64);
    }
}
