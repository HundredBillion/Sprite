//! Backend-agnostic GPU primitive, VRAM budget, retirement ring, and trait contracts.

use std::collections::VecDeque;
use std::fmt::{self, Display, Formatter};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::geometry::{
    Background, BorderStyle, Bounds, Corners, DevicePixels, Edges, Hsla, Point, ScaledPixels, Size,
};
use crate::id::TextureId;

/// Default process-wide GPU texture VRAM ceiling (512 MiB).
pub const DEFAULT_VRAM_BUDGET_BYTES: usize = 512 * 1024 * 1024;

/// Maximum texture dimension allowed across GPU backends.
pub const MAX_TEXTURE_DIMENSION: u32 = 16_384;

/// Errors returned by [`GpuBackend`] implementations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GpuError {
    /// Requested texture dimension is invalid (0 or exceeds backend limits).
    InvalidDimensions { width: u32, height: u32, max: u32 },
    /// Pixel slice length does not match `width * height * 4` (or overflowed).
    PixelBufferMismatch { expected: usize, actual: usize },
    /// Sub-region update exceeds texture bounds or overflows.
    OutOfBoundsRegion,
    /// Texture handle is unknown or already retired.
    InvalidTexture(TextureId),
    /// Process-wide VRAM budget ceiling would be exceeded.
    VramBudgetExceeded(VramBudgetError),
    /// Backend-specific driver error.
    Backend(String),
}

impl Display for GpuError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions { width, height, max } => {
                write!(f, "invalid texture dimensions {width}x{height} (max {max})")
            }
            Self::PixelBufferMismatch { expected, actual } => {
                write!(
                    f,
                    "pixel buffer size mismatch: expected {expected} bytes, got {actual}"
                )
            }
            Self::OutOfBoundsRegion => f.write_str("texture update region out of bounds"),
            Self::InvalidTexture(id) => write!(f, "invalid or retired texture handle {id}"),
            Self::VramBudgetExceeded(err) => Display::fmt(err, f),
            Self::Backend(msg) => write!(f, "GPU backend error: {msg}"),
        }
    }
}

impl std::error::Error for GpuError {}

/// Primitive category recorded for visual verification in test GPU backends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawnKind {
    /// Drop shadow primitive.
    Shadow,
    /// Solid, gradient, or bordered quad.
    Quad,
    /// Vector path primitive.
    Path,
    /// Text underline or strikethrough primitive.
    Underline,
    /// Monochrome alpha-mask glyph or sprite.
    MonochromeSprite,
    /// Polychrome RGBA sprite/image/emoji.
    PolychromeSprite,
    /// Retained surface or texture placement.
    Surface,
}

/// Recorded draw primitive emitted during headless test rendering.
#[derive(Clone, Debug, PartialEq)]
pub struct DrawnPrimitive {
    /// Primitive kind.
    pub kind: DrawnKind,
    /// Drawn bounds in scaled device pixels.
    pub bounds: Bounds<ScaledPixels>,
    /// Optional background fill associated with the primitive.
    pub background: Option<Background>,
    /// Effective clip rectangle in scaled device pixels.
    pub clip: Bounds<ScaledPixels>,
}

/// Quad draw payload submitted to [`GpuBackend::draw_quad`].
#[derive(Clone, Debug, PartialEq)]
pub struct QuadPrimitive {
    /// Outer quad bounds in scaled pixels.
    pub bounds: Bounds<ScaledPixels>,
    /// Clip bounds in scaled pixels.
    pub clip: Bounds<ScaledPixels>,
    /// Corner radii in scaled pixels.
    pub corner_radii: Corners<ScaledPixels>,
    /// Border widths in scaled pixels.
    pub border_widths: Edges<ScaledPixels>,
    /// Background fill.
    pub background: Background,
    /// Border color.
    pub border_color: Hsla,
    /// Border style.
    pub border_style: BorderStyle,
}

/// Drop-shadow draw payload submitted to [`GpuBackend::draw_shadow`].
#[derive(Clone, Debug, PartialEq)]
pub struct ShadowPrimitive {
    /// Unblurred shadow box bounds in scaled pixels.
    pub bounds: Bounds<ScaledPixels>,
    /// Clip bounds in scaled pixels.
    pub clip: Bounds<ScaledPixels>,
    /// Corner radii in scaled pixels.
    pub corner_radii: Corners<ScaledPixels>,
    /// Shadow color.
    pub color: Hsla,
    /// Gaussian blur radius in scaled pixels.
    pub blur_radius: ScaledPixels,
}

/// Glyph draw payload submitted to [`GpuBackend::draw_glyph`].
#[derive(Clone, Debug, PartialEq)]
pub struct GlyphPrimitive {
    /// Destination bounds in scaled pixels.
    pub bounds: Bounds<ScaledPixels>,
    /// Clip bounds in scaled pixels.
    pub clip: Bounds<ScaledPixels>,
    /// Source atlas tile.
    pub tile: AtlasTile,
    /// Foreground tint color (used for monochrome glyphs).
    pub color: Hsla,
}

/// Sprite/image draw payload submitted to [`GpuBackend::draw_sprite`].
#[derive(Clone, Debug, PartialEq)]
pub struct SpritePrimitive {
    /// Destination bounds in scaled pixels.
    pub bounds: Bounds<ScaledPixels>,
    /// Clip bounds in scaled pixels.
    pub clip: Bounds<ScaledPixels>,
    /// Texture handle.
    pub texture: TextureId,
    /// Normalized source UV rectangle.
    pub source_uv: Bounds<f32>,
    /// Opacity multiplier in `0.0..=1.0`.
    pub opacity: f32,
}

/// Vector path vertex in scaled pixels.
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct PathVertex {
    /// Position in scaled pixels.
    pub position: Point<ScaledPixels>,
}

/// Vector path draw payload submitted to [`GpuBackend::draw_path`].
#[derive(Clone, Debug, PartialEq)]
pub struct PathPrimitive {
    /// Bounding box in scaled pixels.
    pub bounds: Bounds<ScaledPixels>,
    /// Clip bounds in scaled pixels.
    pub clip: Bounds<ScaledPixels>,
    /// Triangle vertices.
    pub vertices: Vec<PathVertex>,
    /// Fill color.
    pub color: Hsla,
}

/// Underline or strikethrough draw payload submitted to [`GpuBackend::draw_underline`].
#[derive(Clone, Debug, PartialEq)]
pub struct UnderlinePrimitive {
    /// Bounds in scaled pixels.
    pub bounds: Bounds<ScaledPixels>,
    /// Clip bounds in scaled pixels.
    pub clip: Bounds<ScaledPixels>,
    /// Stroke color.
    pub color: Hsla,
    /// Line thickness in scaled pixels.
    pub thickness: ScaledPixels,
    /// Whether the underline is wavy (squiggly).
    pub wavy: bool,
}

/// Kind of glyph/icon atlas texture.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AtlasTextureKind {
    /// Single-channel `R8Unorm` coverage mask tinted by shader.
    Monochrome = 0,
    /// Four-channel `RGBA8UnormSrgb` color image/emoji.
    Polychrome = 1,
}

/// Identifies a specific texture page in an atlas.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AtlasTextureId {
    /// Zero-based page index within its kind.
    pub index: u32,
    /// Pixel format kind.
    pub kind: AtlasTextureKind,
}

/// A packed rectangle inside a glyph atlas page.
#[repr(C)]
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtlasTile {
    /// Atlas page containing this tile.
    pub texture_id: AtlasTextureId,
    /// Unique tile identifier within the atlas.
    pub tile_id: u32,
    /// Padding pixels around the glyph bitmap.
    pub padding: u32,
    /// Texel bounds inside the atlas texture.
    pub bounds: Bounds<DevicePixels>,
}

impl AtlasTile {
    /// Creates a new [`AtlasTile`] descriptor.
    pub const fn new(
        texture_id: AtlasTextureId,
        tile_id: u32,
        padding: u32,
        bounds: Bounds<DevicePixels>,
    ) -> Self {
        Self {
            texture_id,
            tile_id,
            padding,
            bounds,
        }
    }
}

/// Layer ordering for retained texture placements relative to terminal grid text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureLayer {
    /// Drawn behind terminal cell backgrounds.
    BelowBackground,
    /// Drawn after cell backgrounds and before foreground glyphs.
    BelowText,
    /// Drawn over foreground glyphs.
    AboveText,
}

/// Lightweight texture placement descriptor passed into [`GpuBackend::draw_retained_grid`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TexturePlacementRef {
    /// Texture handle.
    pub texture: TextureId,
    /// Layer relative to grid background and glyphs.
    pub layer: TextureLayer,
    /// Normalized source UV rectangle.
    pub source_uv: Bounds<f32>,
    /// Destination bounds in scaled pixels.
    pub dest_bounds: Bounds<ScaledPixels>,
    /// Clip bounds in scaled pixels.
    pub clip: Bounds<ScaledPixels>,
}

/// Compact 32-byte GPU-ready terminal cell instance shared across `grid_bg` and `grid_fg`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct GridCellInstance {
    /// Logical column index.
    pub col: u16,
    /// Row-indirection slot index into `row_slots`.
    pub row_slot: u16,
    /// Atlas texel rectangle `[x, y, w, h]` (`w == 0` when blank).
    pub glyph_rect: [u16; 4],
    /// Bearing offset in device pixels `[dx, dy]`.
    pub glyph_offset: [i16; 2],
    /// Foreground RGBA tint.
    pub fg_rgba: [u8; 4],
    /// Cell background RGBA fill (`a == 0` for transparent/default).
    pub bg_rgba: [u8; 4],
    /// Packed flags (`atlas_page` 8 bits, `col_span` 2 bits, `polychrome` 1 bit, etc.).
    pub flags: u32,
    /// Reserved padding keeping instance stride at exact 32 bytes.
    pub reserved: u32,
}

/// Compact GPU-ready overlay decoration instance (underlines, strikethroughs, cursors).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct GridDecorationInstance {
    /// Snapped device-pixel bounds `[x, y, w, h]`.
    pub bounds: [f32; 4],
    /// Independent SGR 58 underline or cursor RGBA color.
    pub color_rgba: [u8; 4],
    /// Decoration style discriminant (single, double, curly, dotted, dashed, strike, bar, hollow).
    pub kind: u32,
}

/// Error returned when [`VramBudget::try_reserve`] refuses an allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VramBudgetError {
    /// Bytes requested by the caller.
    pub requested: usize,
    /// Currently reserved bytes at the time of refusal.
    pub used: usize,
    /// Configured process-wide ceiling in bytes.
    pub limit: usize,
}

impl Display for VramBudgetError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "VRAM budget exceeded: requested {} bytes with {} / {} bytes used",
            self.requested, self.used, self.limit
        )
    }
}

impl std::error::Error for VramBudgetError {}

/// Process-wide atomic GPU VRAM byte ceiling.
#[derive(Clone, Debug)]
pub struct VramBudget {
    used: Arc<AtomicUsize>,
    limit: usize,
}

impl Default for VramBudget {
    fn default() -> Self {
        Self::new(DEFAULT_VRAM_BUDGET_BYTES)
    }
}

impl VramBudget {
    /// Creates a new [`VramBudget`] capped at `limit_bytes`.
    pub fn new(limit_bytes: usize) -> Self {
        Self {
            used: Arc::new(AtomicUsize::new(0)),
            limit: limit_bytes,
        }
    }

    /// Atomically reserves `bytes`, rejecting arithmetic overflow or ceiling breaches.
    pub fn try_reserve(&self, bytes: usize) -> Result<usize, VramBudgetError> {
        let result = self
            .used
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                cur.checked_add(bytes).filter(|&next| next <= self.limit)
            });
        match result {
            Ok(_) => Ok(bytes),
            Err(cur) => Err(VramBudgetError {
                requested: bytes,
                used: cur,
                limit: self.limit,
            }),
        }
    }

    /// Releases previously reserved `bytes`, saturating at `0`.
    pub fn release(&self, bytes: usize) {
        let _released = self
            .used
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                Some(cur.saturating_sub(bytes))
            })
            .is_ok();
    }

    /// Returns the number of bytes currently reserved.
    pub fn used_bytes(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }

    /// Returns the configured maximum byte ceiling.
    pub const fn limit_bytes(&self) -> usize {
        self.limit
    }
}

/// Monotonic GPU frame sequence token tagging deferred [`RetirementRing`] entries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FrameToken(pub u64);

impl FrameToken {
    /// Returns the raw monotonic frame sequence number.
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl From<u64> for FrameToken {
    fn from(frame: u64) -> Self {
        Self(frame)
    }
}

impl From<FrameToken> for u64 {
    fn from(token: FrameToken) -> Self {
        token.0
    }
}

/// Entry waiting in a [`RetirementRing`] until its referencing GPU frame completes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetiredEntry<T> {
    /// Frame number at which this resource was last potentially referenced by GPU commands.
    pub retired_at_frame: u64,
    /// Deferred resource payload.
    pub item: T,
}

/// Frame-in-flight deferred resource retirement queue.
#[derive(Debug)]
pub struct RetirementRing<T> {
    queue: VecDeque<RetiredEntry<T>>,
}

impl<T> Default for RetirementRing<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> RetirementRing<T> {
    /// Creates an empty [`RetirementRing`].
    pub const fn new() -> Self {
        Self {
            queue: VecDeque::new(),
        }
    }

    /// Enqueues `item` for release once the GPU has completed `retired_at_frame`.
    pub fn retire(&mut self, retired_at_frame: impl Into<FrameToken>, item: T) {
        self.queue.push_back(RetiredEntry {
            retired_at_frame: retired_at_frame.into().0,
            item,
        });
    }

    /// Reclaims all items whose `retired_at_frame <= completed_frame`, invoking `on_reclaim`.
    pub fn reclaim(
        &mut self,
        completed_frame: impl Into<FrameToken>,
        mut on_reclaim: impl FnMut(T),
    ) -> usize {
        let completed = completed_frame.into().0;
        let mut reclaimed = 0;
        let mut remaining = VecDeque::with_capacity(self.queue.len());
        while let Some(entry) = self.queue.pop_front() {
            if entry.retired_at_frame <= completed {
                on_reclaim(entry.item);
                reclaimed += 1;
            } else {
                remaining.push_back(entry);
            }
        }
        self.queue = remaining;
        reclaimed
    }

    /// Reclaims every pending item unconditionally (e.g. on device teardown).
    pub fn drain_all(&mut self, mut on_reclaim: impl FnMut(T)) -> usize {
        let mut reclaimed = 0;
        while let Some(entry) = self.queue.pop_front() {
            on_reclaim(entry.item);
            reclaimed += 1;
        }
        reclaimed
    }

    /// Returns the number of items awaiting GPU frame completion.
    pub fn pending_count(&self) -> usize {
        self.queue.len()
    }

    /// Returns `true` if no items are pending retirement.
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

/// Internal GPU backend contract implemented by `TestGpu` (M1c), `MetalGpu` (M2),
/// `WgpuGpu` and `SoftwareGpu`.
pub trait GpuBackend {
    /// Begins recording commands for a frame of `viewport` size at `scale_factor`.
    fn begin_frame(&mut self, viewport: Size<DevicePixels>, scale_factor: f32);

    /// Draws a quad primitive.
    fn draw_quad(&mut self, quad: &QuadPrimitive);

    /// Draws a Gaussian-blurred drop shadow primitive.
    ///
    /// Default implementation falls back to [`Self::draw_quad`].
    fn draw_shadow(&mut self, shadow: &ShadowPrimitive) {
        self.draw_quad(&QuadPrimitive {
            bounds: shadow.bounds,
            clip: shadow.clip,
            corner_radii: shadow.corner_radii,
            border_widths: Edges::all(ScaledPixels::ZERO),
            background: Background::from(shadow.color),
            border_color: crate::geometry::transparent_black(),
            border_style: BorderStyle::Solid,
        });
    }

    /// Draws a rasterized glyph tile.
    fn draw_glyph(&mut self, glyph: &GlyphPrimitive);

    /// Draws an RGBA sprite/texture quad.
    fn draw_sprite(&mut self, sprite: &SpritePrimitive);

    /// Draws a vector path primitive.
    fn draw_path(&mut self, path: &PathPrimitive);

    /// Draws an underline or strikethrough primitive.
    fn draw_underline(&mut self, underline: &UnderlinePrimitive);

    /// Draws a retained terminal grid with its row indirection table, overlays, and texture placements.
    fn draw_retained_grid(
        &mut self,
        origin: Point<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        row_slots: &[u32],
        cells: &[GridCellInstance],
        decorations: &[GridDecorationInstance],
        placements: &[TexturePlacementRef],
    );

    /// Draws a retained terminal grid using explicit `bounds`, row indirection table, overlays,
    /// and texture placements.
    ///
    /// Default implementation delegates to [`Self::draw_retained_grid`] using `bounds.origin`.
    fn draw_retained_grid_in_bounds(
        &mut self,
        bounds: Bounds<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        row_slots: &[u32],
        cells: &[GridCellInstance],
        decorations: &[GridDecorationInstance],
        placements: &[TexturePlacementRef],
    ) {
        self.draw_retained_grid(
            bounds.origin,
            clip,
            row_slots,
            cells,
            decorations,
            placements,
        );
    }

    /// Draws a retained terminal grid surface with explicit scaled `cell_size` and `overflow_glyphs`.
    ///
    /// Default implementation delegates to [`Self::draw_retained_grid_in_bounds`].
    #[allow(clippy::too_many_arguments)]
    fn draw_retained_grid_surface(
        &mut self,
        bounds: Bounds<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        cell_size: Size<ScaledPixels>,
        row_slots: &[u32],
        cells: &[GridCellInstance],
        overflow_glyphs: &[crate::retained::OverflowGlyph],
        decorations: &[GridDecorationInstance],
        placements: &[TexturePlacementRef],
    ) {
        let _ = (cell_size, overflow_glyphs);
        self.draw_retained_grid_in_bounds(bounds, clip, row_slots, cells, decorations, placements);
    }

    /// Draws a retained terminal grid identified by `grid_id`, uploading only slots whose
    /// generation in `slot_generations` differs from the GPU backend's confirmed per-slot
    /// generations into a persistent per-grid GPU buffer when supported by the backend.
    ///
    /// Default implementation delegates to [`Self::draw_retained_grid_surface`].
    #[allow(clippy::too_many_arguments)]
    fn draw_retained_grid_retained(
        &mut self,
        grid_id: crate::id::GridId,
        bounds: Bounds<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        cell_size: Size<ScaledPixels>,
        row_slots: &[u32],
        cells: &[GridCellInstance],
        slot_generations: &[u64],
        overflow_glyphs: &[crate::retained::OverflowGlyph],
        decorations: &[GridDecorationInstance],
        placements: &[TexturePlacementRef],
    ) {
        let _ = (grid_id, slot_generations);
        self.draw_retained_grid_surface(
            bounds,
            clip,
            cell_size,
            row_slots,
            cells,
            overflow_glyphs,
            decorations,
            placements,
        );
    }

    /// Draws a retained terminal grid using shared `Arc<[T]>` buffers so unchanged frames
    /// avoid CPU/GPU copies and buffer reallocations when supported by the backend.
    ///
    /// Default implementation delegates to [`Self::draw_retained_grid_retained`] when
    /// `grid_id.is_valid()`, or [`Self::draw_retained_grid_surface`] otherwise.
    #[allow(clippy::too_many_arguments)]
    fn draw_retained_grid_shared(
        &mut self,
        grid_id: crate::id::GridId,
        bounds: Bounds<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        cell_size: Size<ScaledPixels>,
        row_slots: Arc<[u32]>,
        cells: Arc<[GridCellInstance]>,
        slot_generations: Arc<[u64]>,
        overflow_glyphs: Arc<[crate::retained::OverflowGlyph]>,
        decorations: Arc<[GridDecorationInstance]>,
        placements: &[TexturePlacementRef],
    ) {
        if grid_id.is_valid() {
            self.draw_retained_grid_retained(
                grid_id,
                bounds,
                clip,
                cell_size,
                &row_slots,
                &cells,
                &slot_generations,
                &overflow_glyphs,
                &decorations,
                placements,
            );
        } else {
            self.draw_retained_grid_surface(
                bounds,
                clip,
                cell_size,
                &row_slots,
                &cells,
                &overflow_glyphs,
                &decorations,
                placements,
            );
        }
    }

    /// Finishes and submits the current frame.
    fn end_frame(&mut self);

    /// Creates a mutable RGBA8 texture after validating dimensions and VRAM budget.
    fn create_texture(
        &mut self,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Result<TextureId, GpuError>;

    /// Updates a sub-rectangle of an existing RGBA8 texture.
    fn update_texture(
        &mut self,
        id: TextureId,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Result<(), GpuError>;

    /// Marks `id` for deferred retirement once in-flight frames complete.
    fn retire_texture(&mut self, id: TextureId);

    /// Uploads a rasterized glyph tile into the specified atlas page.
    fn upload_atlas_tile(
        &mut self,
        kind: AtlasTextureKind,
        page: u16,
        origin: Point<DevicePixels>,
        size: Size<DevicePixels>,
        pixels: &[u8],
    ) -> Result<(), GpuError>;

    /// Returns the maximum texture dimension supported by the device (clamped to `16384`).
    fn max_texture_dimension(&self) -> u32;

    /// Returns the number of live cached glyph atlas tiles.
    fn atlas_tile_count(&self) -> usize;

    /// Returns the total live texture memory bytes tracked by this backend.
    fn live_texture_bytes(&self) -> usize;

    /// Returns the highest GPU frame sequence number known to have completed execution.
    fn completed_frame(&self) -> u64 {
        0
    }

    /// Opens the GPU again if it was lost, and returns `true` if it did.
    ///
    /// Everything uploaded before is then gone: atlas tiles must be uploaded
    /// again, and textures from [`Self::create_texture`] no longer exist.
    fn recover_lost_device(&mut self) -> bool {
        false
    }

    /// Returns primitives recorded in the current/last frame for headless visual assertions.
    #[cfg(any(test, feature = "test-support"))]
    fn drawn_primitives(&self) -> &[DrawnPrimitive] {
        &[]
    }
}

pub mod atlas;
#[cfg(target_os = "macos")]
pub mod metal;

#[cfg(any(target_os = "linux", windows, test))]
mod shading;

// The tests run everywhere so that it cannot fall behind the other renderers.
#[cfg(any(windows, test))]
pub mod software;

#[cfg(target_os = "linux")]
pub mod wgpu;

#[cfg(any(test, feature = "test-support"))]
pub mod test_gpu;

#[cfg(all(test, target_os = "linux"))]
mod renderers_agree;

#[cfg(target_os = "macos")]
pub use metal::MetalGpu;
#[cfg(any(windows, test))]
pub use software::SoftwareGpu;
#[cfg(any(test, feature = "test-support"))]
pub use test_gpu::TestGpu;
#[cfg(target_os = "linux")]
pub use wgpu::WgpuGpu;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_instance_sizes_and_bytemuck() {
        assert_eq!(std::mem::size_of::<GridCellInstance>(), 32);
        assert_eq!(std::mem::size_of::<GridDecorationInstance>(), 24);

        let cell = GridCellInstance {
            col: 5,
            row_slot: 12,
            glyph_rect: [10, 20, 8, 16],
            glyph_offset: [1, -2],
            fg_rgba: [255, 255, 255, 255],
            bg_rgba: [0, 0, 0, 255],
            flags: 0x03,
            reserved: 0,
        };
        let bytes = bytemuck::bytes_of(&cell);
        let decoded: GridCellInstance = *bytemuck::from_bytes(bytes);
        assert_eq!(decoded, cell);
    }

    #[test]
    fn vram_budget_enforces_ceiling_and_overflow_safety() {
        let budget = VramBudget::new(1024);
        assert_eq!(budget.used_bytes(), 0);
        assert_eq!(budget.limit_bytes(), 1024);

        assert_eq!(budget.try_reserve(600), Ok(600));
        assert_eq!(budget.used_bytes(), 600);

        let err = budget.try_reserve(500).unwrap_err();
        assert_eq!(
            err,
            VramBudgetError {
                requested: 500,
                used: 600,
                limit: 1024
            }
        );
        assert_eq!(budget.used_bytes(), 600);

        // Overflow must be safely rejected without wrapping.
        assert!(budget.try_reserve(usize::MAX).is_err());
        assert_eq!(budget.used_bytes(), 600);

        budget.release(600);
        assert_eq!(budget.used_bytes(), 0);
        assert_eq!(budget.try_reserve(1024), Ok(1024));
    }

    #[test]
    fn retirement_ring_defers_until_completed_frame() {
        let mut ring = RetirementRing::<u32>::new();
        ring.retire(10, 100);
        ring.retire(12, 200);
        ring.retire(11, 300);
        assert_eq!(ring.pending_count(), 3);

        let mut reclaimed = Vec::new();
        assert_eq!(ring.reclaim(9, |v| reclaimed.push(v)), 0);
        assert!(reclaimed.is_empty());

        assert_eq!(ring.reclaim(11, |v| reclaimed.push(v)), 2);
        assert_eq!(reclaimed, vec![100, 300]);
        assert_eq!(ring.pending_count(), 1);

        assert_eq!(ring.drain_all(|v| reclaimed.push(v)), 1);
        assert_eq!(reclaimed, vec![100, 300, 200]);
        assert!(ring.is_empty());
    }
}
