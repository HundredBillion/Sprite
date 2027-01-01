//! Draws with the CPU, for Windows.
//!
//! Many Windows machines, cloud ones above all, have no graphics card. Direct3D
//! then runs on the CPU and takes several times as long as drawing there directly.
//!
//! The finished image is kept. [`SoftwareGpu::end_frame`] finds the tiles that
//! would look different, draws only those again, and lists them in
//! [`SoftwareGpu::damage`] so that a window can copy just that much. Colors are
//! premultiplied and blended in linear light, as in the other renderers.

mod color;
mod damage;
mod draw;
mod images;
#[cfg(test)]
#[path = "../pixel_tests.rs"]
#[allow(clippy::duplicate_mod, reason = "each renderer runs the same tests")]
mod pixel_tests;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use self::damage::{Damage, PixelRect};
use self::draw::{Grid, Painter, Scene, Sources};
use self::images::{Atlases, Images, check_pixels};
use crate::geometry::{Bounds, DevicePixels, Point, ScaledPixels, Size};
use crate::gpu::atlas::DEFAULT_ATLAS_PAGE_SIZE;
use crate::gpu::shading::rect;
use crate::gpu::{
    AtlasTextureKind, GlyphPrimitive, GpuBackend, GpuError, GridCellInstance,
    GridDecorationInstance, MAX_TEXTURE_DIMENSION, PathPrimitive, QuadPrimitive, ShadowPrimitive,
    SpritePrimitive, TextureLayer, TexturePlacementRef, UnderlinePrimitive, VramBudget,
};
use crate::id::{GridId, TextureId};
use crate::retained::{
    OverflowGlyph, TextureDirtyRect, alloc_texture_id, free_texture_id,
    total_live_mutable_texture_bytes,
};

/// Starting threads costs more than it saves below this many pixels each.
const PIXELS_PER_THREAD: usize = 256 * 1024;
const MOST_THREADS: usize = 4;

/// What the last frame cost.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// Pixels drawn again.
    pub pixels: usize,
    /// Bytes of changed [`MutableTexture`](crate::retained::MutableTexture)s copied.
    pub texture_bytes: usize,
}

/// A renderer that needs no GPU, for one window or offscreen image.
pub struct SoftwareGpu {
    width: i32,
    height: i32,
    pixels: Vec<u32>,
    damage: Damage,
    damaged: Vec<PixelRect>,
    scene: Scene,
    atlases: Atlases,
    images: Images,
    scale_factor: f32,
    frame_index: u64,
    threads: usize,
    vram_budget: VramBudget,
    stats: FrameStats,
}

impl SoftwareGpu {
    /// Creates a renderer for an image of `viewport` size. `atlas_page_size` must
    /// match the window's glyph atlases, whose positions this draws from.
    pub fn new(
        viewport: Size<DevicePixels>,
        scale_factor: f32,
        atlas_page_size: Option<u32>,
        vram_budget_bytes: Option<usize>,
    ) -> Self {
        let (width, height) = Self::clamp_viewport(viewport);
        Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize],
            damage: Damage::new(width, height),
            damaged: Vec::new(),
            scene: Scene::default(),
            atlases: Atlases::new(atlas_page_size.unwrap_or(DEFAULT_ATLAS_PAGE_SIZE)),
            images: Images::default(),
            scale_factor,
            frame_index: 0,
            threads: std::thread::available_parallelism()
                .map_or(1, usize::from)
                .min(MOST_THREADS),
            vram_budget: vram_budget_bytes.map_or_else(VramBudget::default, VramBudget::new),
            stats: FrameStats::default(),
        }
    }

    fn clamp_viewport(viewport: Size<DevicePixels>) -> (i32, i32) {
        let clamp = |side: DevicePixels| side.0.clamp(1, MAX_TEXTURE_DIMENSION as i32);
        (clamp(viewport.width), clamp(viewport.height))
    }

    /// Returns the size of the image.
    pub const fn size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(self.width),
            height: DevicePixels(self.height),
        }
    }

    /// Returns the finished image from the top row down, each pixel `0xAARRGGBB`
    /// with premultiplied alpha. That is BGRA in memory, as GDI expects.
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    /// Returns the parts of the image that the last frame changed, which do not
    /// overlap. It is empty if the frame looks the same as the one before.
    pub fn damage(&self) -> impl ExactSizeIterator<Item = Bounds<DevicePixels>> + '_ {
        self.damaged.iter().map(|area| Bounds {
            origin: Point {
                x: DevicePixels(area.left),
                y: DevicePixels(area.top),
            },
            size: Size {
                width: DevicePixels(area.right - area.left),
                height: DevicePixels(area.bottom - area.top),
            },
        })
    }

    /// Returns what the last frame cost.
    pub const fn last_frame(&self) -> FrameStats {
        self.stats
    }

    /// Returns a copy of the image as BGRA bytes.
    #[cfg(any(test, feature = "test-support"))]
    pub fn readback_offscreen_bgra(&self) -> Result<Vec<u8>, GpuError> {
        Ok(self.pixels.iter().flat_map(|p| p.to_le_bytes()).collect())
    }

    /// The size of a cell when the caller does not give one.
    fn default_cell_size(&self) -> Size<ScaledPixels> {
        let scale = if self.scale_factor.is_finite() {
            self.scale_factor.max(1.0)
        } else {
            1.0
        };
        Size::new(ScaledPixels(8.0 * scale), ScaledPixels(16.0 * scale))
    }

    fn sprite(&mut self, sprite: &SpritePrimitive) {
        self.stats.texture_bytes += self.images.sync(sprite.texture);
        if let Some(image) = self.images.get(sprite.texture) {
            self.scene.sprite(&mut self.damage, image, sprite);
        }
    }

    fn placements(&mut self, placements: &[TexturePlacementRef], layer: TextureLayer) {
        for placement in placements {
            if placement.layer == layer {
                self.sprite(&SpritePrimitive {
                    bounds: placement.dest_bounds,
                    clip: placement.clip,
                    texture: placement.texture,
                    source_uv: placement.source_uv,
                    opacity: 1.0,
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_grid(
        &mut self,
        origin: Point<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        cell_size: Size<ScaledPixels>,
        row_slots: Arc<[u32]>,
        cells: Arc<[GridCellInstance]>,
        overflow_glyphs: &[OverflowGlyph],
        decorations: &[GridDecorationInstance],
        placements: &[TexturePlacementRef],
    ) {
        self.placements(placements, TextureLayer::BelowBackground);

        let cell = [cell_size.width.0, cell_size.height.0];
        let origin = [origin.x.0, origin.y.0];
        let placed = origin.iter().chain(&cell).all(|side| side.is_finite())
            && cell.iter().all(|side| *side > 0.0);
        let clip = rect(clip).map(PixelRect::covered_by);
        let cols = cells.len().checked_div(row_slots.len()).unwrap_or(0);
        let grid = clip.filter(|_| placed && cols > 0).map(|clip| {
            let mut overflow = Vec::new();
            for glyph in overflow_glyphs {
                let row = row_slots
                    .iter()
                    .position(|slot| *slot == u32::from(glyph.row_slot));
                if let Some(row) = row
                    && usize::from(glyph.col) < cols
                {
                    overflow.push((row, *glyph));
                }
            }
            let mut grid = Grid {
                origin,
                cell: cell.map(|side| side.max(1.0)),
                clip,
                cols,
                row_slots,
                cells,
                overflow,
                reach: [0; 2],
            };
            grid.add_damage(&self.atlases, &mut self.damage);
            Arc::new(grid)
        });

        if let Some(grid) = &grid {
            self.scene.grid_backgrounds(grid);
        }
        self.placements(placements, TextureLayer::BelowText);
        if let Some(grid) = &grid {
            self.scene.grid_glyphs(grid);
        }
        if let Some(clip) = clip {
            for line in decorations {
                self.scene.decoration(&mut self.damage, clip, line);
            }
        }
        self.placements(placements, TextureLayer::AboveText);
    }

    /// Draws the damaged parts again, on several threads if there is much to do.
    fn paint(&mut self) {
        let (Some(top), Some(bottom)) = (
            self.damaged.iter().map(|area| area.top).min(),
            self.damaged.iter().map(|area| area.bottom).max(),
        ) else {
            return;
        };
        let width = self.width as usize;
        let rows = (bottom - top) as usize;
        let threads = (self.stats.pixels / PIXELS_PER_THREAD).clamp(1, self.threads);
        let rows_each = rows.div_ceil(threads);
        let sources = Sources {
            atlases: &self.atlases,
            images: &self.images,
        };
        let (scene, damaged) = (&self.scene, &self.damaged);
        let paint = |band: usize, pixels: &mut [u32]| {
            let first_row = top + (band * rows_each) as i32;
            let mut painter = Painter::new(pixels, width, first_row, sources);
            for area in damaged {
                painter.paint(scene, *area);
            }
        };
        let paint = &paint;
        let changed = &mut self.pixels[top as usize * width..bottom as usize * width];
        let mut bands = changed.chunks_mut(rows_each * width).enumerate();
        let Some((_, first)) = bands.next() else {
            return;
        };
        std::thread::scope(|scope| {
            for (band, pixels) in bands {
                scope.spawn(move || paint(band, pixels));
            }
            paint(0, first);
        });
    }
}

impl Drop for SoftwareGpu {
    fn drop(&mut self) {
        for (id, image) in self.images.drain() {
            if image.reserved.is_some() {
                free_texture_id(id);
            }
        }
    }
}

impl GpuBackend for SoftwareGpu {
    fn begin_frame(&mut self, viewport: Size<DevicePixels>, scale_factor: f32) {
        self.scene.clear();
        self.stats = FrameStats::default();
        self.scale_factor = scale_factor;
        let (width, height) = Self::clamp_viewport(viewport);
        if (width, height) != (self.width, self.height) {
            (self.width, self.height) = (width, height);
            self.pixels.clear();
            self.pixels.resize(width as usize * height as usize, 0);
            self.damage = Damage::new(width, height);
        }
        self.damage.begin();
    }

    fn draw_quad(&mut self, quad: &QuadPrimitive) {
        self.scene.quad(&mut self.damage, quad);
    }

    fn draw_shadow(&mut self, shadow: &ShadowPrimitive) {
        self.scene.shadow(&mut self.damage, shadow);
    }

    fn draw_glyph(&mut self, glyph: &GlyphPrimitive) {
        self.scene.glyph(&mut self.damage, &self.atlases, glyph);
    }

    fn draw_sprite(&mut self, sprite: &SpritePrimitive) {
        self.sprite(sprite);
    }

    fn draw_path(&mut self, path: &PathPrimitive) {
        self.scene.path(&mut self.damage, path);
    }

    fn draw_underline(&mut self, underline: &UnderlinePrimitive) {
        self.scene.underline(&mut self.damage, underline);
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
        let cell_size = self.default_cell_size();
        self.draw_grid(
            origin,
            clip,
            cell_size,
            row_slots.into(),
            cells.into(),
            &[],
            decorations,
            placements,
        );
    }

    fn draw_retained_grid_surface(
        &mut self,
        bounds: Bounds<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        cell_size: Size<ScaledPixels>,
        row_slots: &[u32],
        cells: &[GridCellInstance],
        overflow_glyphs: &[OverflowGlyph],
        decorations: &[GridDecorationInstance],
        placements: &[TexturePlacementRef],
    ) {
        self.draw_grid(
            bounds.origin,
            clip,
            cell_size,
            row_slots.into(),
            cells.into(),
            overflow_glyphs,
            decorations,
            placements,
        );
    }

    /// Shares the cells instead of copying them. The slot generations are not
    /// needed, because damage is found from the cells themselves.
    fn draw_retained_grid_shared(
        &mut self,
        _: GridId,
        bounds: Bounds<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        cell_size: Size<ScaledPixels>,
        row_slots: Arc<[u32]>,
        cells: Arc<[GridCellInstance]>,
        _: Arc<[u64]>,
        overflow_glyphs: Arc<[OverflowGlyph]>,
        decorations: Arc<[GridDecorationInstance]>,
        placements: &[TexturePlacementRef],
    ) {
        self.draw_grid(
            bounds.origin,
            clip,
            cell_size,
            row_slots,
            cells,
            &overflow_glyphs,
            &decorations,
            placements,
        );
    }

    fn end_frame(&mut self) {
        self.images.remove_dead();
        self.damaged = self.damage.finish();
        self.stats.pixels = self.damaged.iter().map(|area| area.area()).sum();
        self.paint();
        // Lets go of the grid's cells, so that changing one does not copy them all.
        self.scene.clear();
        self.frame_index += 1;
    }

    fn create_texture(
        &mut self,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Result<TextureId, GpuError> {
        let max = MAX_TEXTURE_DIMENSION;
        if width == 0 || height == 0 || width > max || height > max {
            return Err(GpuError::InvalidDimensions { width, height, max });
        }
        check_pixels(width as usize * height as usize * 4, pixels)?;
        self.vram_budget
            .try_reserve(pixels.len())
            .map_err(GpuError::VramBudgetExceeded)?;
        let id = alloc_texture_id();
        self.images.insert(id, width, height, pixels);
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
        let area = TextureDirtyRect {
            x,
            y,
            width,
            height,
        };
        self.images.update(id, area, pixels)
    }

    fn retire_texture(&mut self, id: TextureId) {
        if let Some(image) = self.images.remove(id)
            && let Some(bytes) = image.reserved
        {
            self.vram_budget.release(bytes);
            free_texture_id(id);
        }
    }

    fn upload_atlas_tile(
        &mut self,
        kind: AtlasTextureKind,
        page: u16,
        origin: Point<DevicePixels>,
        size: Size<DevicePixels>,
        pixels: &[u8],
    ) -> Result<(), GpuError> {
        let side = |value: DevicePixels| u32::try_from(value.0).ok();
        let (Some(x), Some(y), Some(width), Some(height)) = (
            side(origin.x),
            side(origin.y),
            side(size.width),
            side(size.height),
        ) else {
            return Err(GpuError::OutOfBoundsRegion);
        };
        let area = TextureDirtyRect {
            x,
            y,
            width,
            height,
        };
        self.atlases.upload(kind, page.into(), area, pixels)
    }

    fn max_texture_dimension(&self) -> u32 {
        MAX_TEXTURE_DIMENSION
    }

    /// Always 0: the window keeps the glyph cache, and this only stores pixels.
    fn atlas_tile_count(&self) -> usize {
        0
    }

    fn live_texture_bytes(&self) -> usize {
        self.vram_budget.used_bytes() + total_live_mutable_texture_bytes()
    }

    fn completed_frame(&self) -> u64 {
        self.frame_index
    }
}
