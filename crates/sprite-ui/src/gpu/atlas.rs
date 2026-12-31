//! Bounded LRU glyph and sprite texture atlases backed by `etagere::AtlasAllocator`
//! and deferred tile reclamation via [`RetirementRing`].

use std::collections::BTreeMap;
use std::hash::Hash;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use etagere::{AllocId, AtlasAllocator, size2};
use rustc_hash::FxHashMap;

use crate::geometry::{Bounds, DevicePixels, Point, Size, point};
use crate::gpu::{AtlasTextureId, AtlasTextureKind, AtlasTile, GpuError, RetirementRing};
use crate::id::FontId;
use crate::platform::GlyphId;
use crate::retained::{CachedCellGlyph, CellGlyphCache, GlyphCacheKey};

/// Hard per-atlas VRAM ceiling (`64 MiB`) for [`MonochromeAtlas`] and [`PolychromeAtlas`].
pub const ATLAS_BYTE_CAP: usize = 64 * 1024 * 1024;

/// Default width and height of a single atlas texture page in device pixels.
pub const DEFAULT_ATLAS_PAGE_SIZE: u32 = 1024;

/// Default tile padding around each rasterized glyph bitmap in pixels.
pub const ATLAS_TILE_PADDING: u32 = 1;

/// Lookup key for a rasterized glyph tile stored inside [`MonochromeAtlas`] or [`PolychromeAtlas`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AtlasGlyphKey {
    /// Font face identifier.
    pub font_id: FontId,
    /// Glyph index within `font_id`.
    pub glyph_id: GlyphId,
    /// Subpixel phase bin `[x_bin, y_bin]`.
    pub subpixel_variant: [u8; 2],
    /// Font size bit pattern (`f32::to_bits`).
    pub font_size_bits: u32,
    /// Scale factor bit pattern (`f32::to_bits`).
    pub scale_bits: u32,
}

impl AtlasGlyphKey {
    /// Creates a new [`AtlasGlyphKey`].
    pub fn new(
        font_id: FontId,
        glyph_id: GlyphId,
        subpixel_variant: [u8; 2],
        font_size: f32,
        scale_factor: f32,
    ) -> Self {
        Self {
            font_id,
            glyph_id,
            subpixel_variant,
            font_size_bits: font_size.to_bits(),
            scale_bits: scale_factor.to_bits(),
        }
    }
}

/// Pending texel upload emitted when a tile is newly allocated in an atlas page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingAtlasUpload {
    /// Target atlas texture kind (`Monochrome` = R8, `Polychrome` = RGBA8 sRGB).
    pub kind: AtlasTextureKind,
    /// Target atlas page index.
    pub page: u16,
    /// Destination texel origin inside the page.
    pub origin: Point<DevicePixels>,
    /// Tile texel dimensions.
    pub size: Size<DevicePixels>,
    /// Tightly packed pixel payload (`w * h * channels`).
    pub pixels: Vec<u8>,
}

#[derive(Clone, Debug)]
struct EvictedAtlasTile {
    page: u16,
    alloc_id: AllocId,
    byte_len: usize,
}

struct AtlasPage {
    allocator: AtlasAllocator,
    backing_bytes: usize,
    live_tile_bytes: usize,
}

struct AtlasEntry<K> {
    tile: AtlasTile,
    alloc_id: AllocId,
    byte_len: usize,
    last_used_frame: u64,
    lru_seq: u64,
    _key_marker: std::marker::PhantomData<K>,
}

/// Generic bounded LRU atlas backed by `etagere::AtlasAllocator` and [`RetirementRing`].
pub struct BoundedAtlas<K = AtlasGlyphKey>
where
    K: Copy + Eq + Hash,
{
    kind: AtlasTextureKind,
    channels: usize,
    page_size: u32,
    byte_cap: usize,
    pages: Vec<AtlasPage>,
    entries: FxHashMap<K, AtlasEntry<K>>,
    lru_order: BTreeMap<(u64, u64), K>,
    retirement_ring: RetirementRing<EvictedAtlasTile>,
    pending_uploads: Vec<PendingAtlasUpload>,
    next_tile_id: u32,
    next_lru_seq: u64,
    eviction_count: u64,
    dealloc_count: u64,
    completed_frame: u64,
    completed_frame_source: Option<Arc<AtomicU64>>,
}

impl<K> BoundedAtlas<K>
where
    K: Copy + Eq + Hash,
{
    /// Creates a new atlas of `kind` with [`DEFAULT_ATLAS_PAGE_SIZE`] and [`ATLAS_BYTE_CAP`] (64 MiB).
    pub fn new(kind: AtlasTextureKind) -> Self {
        Self::with_page_size_and_cap(kind, DEFAULT_ATLAS_PAGE_SIZE, ATLAS_BYTE_CAP)
    }

    /// Creates an atlas with custom `page_size` and hard `byte_cap`.
    pub fn with_page_size_and_cap(kind: AtlasTextureKind, page_size: u32, byte_cap: usize) -> Self {
        let channels = match kind {
            AtlasTextureKind::Monochrome => 1,
            AtlasTextureKind::Polychrome => 4,
        };
        let clamped_page_size = page_size.max(16);
        Self {
            kind,
            channels,
            page_size: clamped_page_size,
            byte_cap,
            pages: Vec::new(),
            entries: FxHashMap::default(),
            lru_order: BTreeMap::new(),
            retirement_ring: RetirementRing::new(),
            pending_uploads: Vec::new(),
            next_tile_id: 1,
            next_lru_seq: 1,
            eviction_count: 0,
            dealloc_count: 0,
            completed_frame: 0,
            completed_frame_source: None,
        }
    }

    /// Wires an external GPU completion frame counter so [`BoundedAtlas`] can consult
    /// the real GPU fence automatically during slot allocation under cap pressure.
    pub fn set_completed_frame_source(&mut self, source: Arc<AtomicU64>) {
        self.completed_frame_source = Some(source);
    }

    fn effective_completed_frame(&mut self) -> u64 {
        if let Some(source) = &self.completed_frame_source {
            let observed = source.load(Ordering::Acquire);
            self.completed_frame = self.completed_frame.max(observed);
        }
        self.completed_frame
    }

    /// Returns the texture format kind (`Monochrome` or `Polychrome`).
    pub const fn kind(&self) -> AtlasTextureKind {
        self.kind
    }

    /// Returns the per-page side length in device pixels.
    pub const fn page_size(&self) -> u32 {
        self.page_size
    }

    /// Returns the hard VRAM byte ceiling for this atlas.
    pub const fn byte_cap(&self) -> usize {
        self.byte_cap
    }

    /// Returns the number of backing pages currently allocated.
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Returns total backing texture bytes allocated across all pages.
    pub fn allocated_bytes(&self) -> usize {
        self.pages.iter().map(|page| page.backing_bytes).sum()
    }

    /// Returns total live tile bytes currently cached in the atlas.
    pub fn live_tile_bytes(&self) -> usize {
        self.pages.iter().map(|page| page.live_tile_bytes).sum()
    }

    /// Returns the number of currently cached live tiles.
    pub fn tile_count(&self) -> usize {
        self.entries.len()
    }

    /// Returns the number of evicted tiles awaiting GPU frame completion in [`RetirementRing`].
    pub fn pending_retirement_count(&self) -> usize {
        self.retirement_ring.pending_count()
    }

    /// Returns cumulative evicted tile count.
    pub const fn eviction_count(&self) -> u64 {
        self.eviction_count
    }

    /// Returns cumulative `etagere::AtlasAllocator::deallocate` call count.
    pub const fn dealloc_count(&self) -> u64 {
        self.dealloc_count
    }

    /// Reclaims evicted tiles whose retirement frame has completed (`retired_at_frame <= completed_frame`),
    /// calling `etagere::AtlasAllocator::deallocate` only after frame completion.
    pub fn reclaim_retired(&mut self, completed_frame: u64) -> usize {
        self.completed_frame = self.completed_frame.max(completed_frame);
        let pages = &mut self.pages;
        let deallocs = &mut self.dealloc_count;
        self.retirement_ring.reclaim(completed_frame, |evicted| {
            if let Some(page) = pages.get_mut(usize::from(evicted.page)) {
                page.allocator.deallocate(evicted.alloc_id);
                page.live_tile_bytes = page.live_tile_bytes.saturating_sub(evicted.byte_len);
                *deallocs += 1;
            }
        })
    }

    /// Unconditionally drains all pending retired tiles (e.g., on device teardown).
    pub fn drain_retired(&mut self) -> usize {
        let pages = &mut self.pages;
        let deallocs = &mut self.dealloc_count;
        self.retirement_ring.drain_all(|evicted| {
            if let Some(page) = pages.get_mut(usize::from(evicted.page)) {
                page.allocator.deallocate(evicted.alloc_id);
                page.live_tile_bytes = page.live_tile_bytes.saturating_sub(evicted.byte_len);
                *deallocs += 1;
            }
        })
    }

    /// Returns every cached tile with its key.
    pub fn tiles(&self) -> impl Iterator<Item = (K, AtlasTile)> + '_ {
        self.entries.iter().map(|(key, entry)| (*key, entry.tile))
    }

    /// Drains pending tile pixel uploads for GPU staging submission.
    pub fn take_pending_uploads(&mut self) -> Vec<PendingAtlasUpload> {
        std::mem::take(&mut self.pending_uploads)
    }

    /// Looks up `key` and updates its LRU timestamp to `current_frame` on hit.
    pub fn get(&mut self, key: &K, current_frame: u64) -> Option<AtlasTile> {
        let entry = self.entries.get_mut(key)?;
        if entry.last_used_frame != current_frame {
            let old_order = (entry.last_used_frame, entry.lru_seq);
            self.lru_order.remove(&old_order);
            let next_seq = self.next_lru_seq;
            self.next_lru_seq = self.next_lru_seq.wrapping_add(1);
            entry.last_used_frame = current_frame;
            entry.lru_seq = next_seq;
            self.lru_order.insert((current_frame, next_seq), *key);
        }
        Some(entry.tile)
    }

    /// Inserts or retrieves a tile for `key`, rasterizing once on miss.
    pub fn get_or_insert(
        &mut self,
        key: K,
        current_frame: u64,
        tile_size: Size<DevicePixels>,
        rasterize: impl FnOnce() -> Result<Vec<u8>, GpuError>,
    ) -> Result<AtlasTile, GpuError> {
        if let Some(tile) = self.get(&key, current_frame) {
            return Ok(tile);
        }
        let pixels = rasterize()?;
        self.insert_with_pixels(key, current_frame, tile_size, &pixels)
    }

    /// Inserts a tile with caller-provided pixel bytes (`width * height * channels`).
    pub fn insert_with_pixels(
        &mut self,
        key: K,
        current_frame: u64,
        tile_size: Size<DevicePixels>,
        pixels: &[u8],
    ) -> Result<AtlasTile, GpuError> {
        if let Some(tile) = self.get(&key, current_frame) {
            return Ok(tile);
        }

        let w = u32::try_from(tile_size.width.0).unwrap_or(0);
        let h = u32::try_from(tile_size.height.0).unwrap_or(0);
        if w == 0 || h == 0 || w > self.page_size || h > self.page_size {
            return Err(GpuError::InvalidDimensions {
                width: w,
                height: h,
                max: self.page_size,
            });
        }

        let Some(expected_bytes) = (w as usize)
            .checked_mul(h as usize)
            .and_then(|px_count| px_count.checked_mul(self.channels))
        else {
            return Err(GpuError::PixelBufferMismatch {
                expected: usize::MAX,
                actual: pixels.len(),
            });
        };
        if pixels.len() != expected_bytes {
            return Err(GpuError::PixelBufferMismatch {
                expected: expected_bytes,
                actual: pixels.len(),
            });
        }

        let (page_idx, alloc) = self.allocate_slot(w, h)?;
        let tile_id = self.next_tile_id;
        self.next_tile_id = self.next_tile_id.wrapping_add(1).max(1);

        let origin = point(
            DevicePixels(alloc.rectangle.min.x),
            DevicePixels(alloc.rectangle.min.y),
        );
        let tile = AtlasTile {
            texture_id: AtlasTextureId {
                index: u32::from(page_idx),
                kind: self.kind,
            },
            tile_id,
            padding: 0,
            bounds: Bounds::new(origin, tile_size),
        };

        if let Some(page) = self.pages.get_mut(usize::from(page_idx)) {
            page.live_tile_bytes = page.live_tile_bytes.saturating_add(expected_bytes);
        }

        let lru_seq = self.next_lru_seq;
        self.next_lru_seq = self.next_lru_seq.wrapping_add(1);
        self.lru_order.insert((current_frame, lru_seq), key);
        self.entries.insert(
            key,
            AtlasEntry {
                tile,
                alloc_id: alloc.id,
                byte_len: expected_bytes,
                last_used_frame: current_frame,
                lru_seq,
                _key_marker: std::marker::PhantomData,
            },
        );

        self.pending_uploads.push(PendingAtlasUpload {
            kind: self.kind,
            page: page_idx,
            origin,
            size: tile_size,
            pixels: pixels.to_vec(),
        });

        Ok(tile)
    }

    /// Evicts the least-recently-used tile and queues its `etagere::AllocId` into [`RetirementRing`]
    /// at `retire_frame`. Returns `true` if a tile was evicted.
    pub fn evict_one_lru(&mut self, retire_frame: u64) -> bool {
        self.evict_one_lru_with_frame(Some(retire_frame)).is_some()
    }

    fn evict_one_lru_with_frame(&mut self, retire_frame: Option<u64>) -> Option<u16> {
        let (&lru_key, &entry_key) = self.lru_order.iter().next()?;
        self.lru_order.remove(&lru_key);
        let removed = self.entries.remove(&entry_key)?;
        let page = u16::try_from(removed.tile.texture_id.index).unwrap_or(0);
        let effective_retire_frame = retire_frame.unwrap_or(removed.last_used_frame);
        self.retirement_ring.retire(
            effective_retire_frame,
            EvictedAtlasTile {
                page,
                alloc_id: removed.alloc_id,
                byte_len: removed.byte_len,
            },
        );
        self.eviction_count += 1;
        Some(page)
    }

    fn allocate_slot(&mut self, w: u32, h: u32) -> Result<(u16, etagere::Allocation), GpuError> {
        let req_size = size2(w as i32, h as i32);

        // 1. Try existing pages.
        for (idx, page) in self.pages.iter_mut().enumerate() {
            if let Some(alloc) = page.allocator.allocate(req_size)
                && let Ok(page_idx) = u16::try_from(idx)
            {
                return Ok((page_idx, alloc));
            }
        }

        // 2. Allocate a new page if within the 64 MiB hard cap.
        let page_bytes = (self.page_size as usize)
            .saturating_mul(self.page_size as usize)
            .saturating_mul(self.channels);
        let current_allocated = self.allocated_bytes();
        if page_bytes > 0
            && current_allocated.saturating_add(page_bytes) <= self.byte_cap
            && self.pages.len() < usize::from(u16::MAX)
        {
            let page_idx = self.pages.len() as u16;
            let mut allocator =
                AtlasAllocator::new(size2(self.page_size as i32, self.page_size as i32));
            let alloc = allocator.allocate(req_size);
            self.pages.push(AtlasPage {
                allocator,
                backing_bytes: page_bytes,
                live_tile_bytes: 0,
            });
            if let Some(allocation) = alloc {
                return Ok((page_idx, allocation));
            }
        }

        // 3. Under 64 MiB cap pressure: reclaim any previously retired tiles past the real GPU fence,
        //    then evict and immediately reclaim LRU tiles whose `last_used_frame <= safe_reclaim_frame`.
        //    Never advance `self.completed_frame` past actual GPU completion or evict in-flight tiles.
        let safe_reclaim_frame = self.effective_completed_frame();
        if self.reclaim_retired(safe_reclaim_frame) > 0 {
            for (idx, page) in self.pages.iter_mut().enumerate() {
                if let Some(alloc) = page.allocator.allocate(req_size)
                    && let Ok(page_idx) = u16::try_from(idx)
                {
                    return Ok((page_idx, alloc));
                }
            }
        }

        while let Some((&(lru_frame, _), _)) = self.lru_order.iter().next() {
            if lru_frame > safe_reclaim_frame {
                break;
            }
            let Some(evicted_page) = self.evict_one_lru_with_frame(None) else {
                break;
            };
            if self.reclaim_retired(safe_reclaim_frame) > 0 {
                if let Some(page) = self.pages.get_mut(usize::from(evicted_page))
                    && let Some(alloc) = page.allocator.allocate(req_size)
                {
                    return Ok((evicted_page, alloc));
                }
                for (idx, page) in self.pages.iter_mut().enumerate() {
                    if let Some(alloc) = page.allocator.allocate(req_size)
                        && let Ok(page_idx) = u16::try_from(idx)
                    {
                        return Ok((page_idx, alloc));
                    }
                }
            }
        }

        Err(GpuError::Backend(format!(
            "{:?} atlas exhausted {} byte cap ({} pages, {} live tiles, {} pending retirement)",
            self.kind,
            self.byte_cap,
            self.pages.len(),
            self.entries.len(),
            self.retirement_ring.pending_count()
        )))
    }
}

/// Single-channel `R8Unorm` glyph coverage atlas capped at [`ATLAS_BYTE_CAP`] (64 MiB).
#[derive(Default)]
pub struct MonochromeAtlas<K = AtlasGlyphKey>
where
    K: Copy + Eq + Hash,
{
    inner: BoundedAtlas<K>,
}

impl<K> Default for BoundedAtlas<K>
where
    K: Copy + Eq + Hash,
{
    fn default() -> Self {
        Self::new(AtlasTextureKind::Monochrome)
    }
}

impl<K> MonochromeAtlas<K>
where
    K: Copy + Eq + Hash,
{
    /// Creates a `MonochromeAtlas` (`R8Unorm`, 64 MiB hard cap).
    pub fn new() -> Self {
        Self {
            inner: BoundedAtlas::new(AtlasTextureKind::Monochrome),
        }
    }

    /// Creates a `MonochromeAtlas` with explicit `page_size` and `byte_cap`.
    pub fn with_page_size_and_cap(page_size: u32, byte_cap: usize) -> Self {
        Self {
            inner: BoundedAtlas::with_page_size_and_cap(
                AtlasTextureKind::Monochrome,
                page_size,
                byte_cap,
            ),
        }
    }

    /// Returns the underlying [`BoundedAtlas`].
    pub const fn inner(&self) -> &BoundedAtlas<K> {
        &self.inner
    }

    /// Returns a mutable reference to the underlying [`BoundedAtlas`].
    pub fn inner_mut(&mut self) -> &mut BoundedAtlas<K> {
        &mut self.inner
    }
}

/// Four-channel `RGBA8UnormSrgb` emoji/image glyph atlas capped at [`ATLAS_BYTE_CAP`] (64 MiB).
pub struct PolychromeAtlas<K = AtlasGlyphKey>
where
    K: Copy + Eq + Hash,
{
    inner: BoundedAtlas<K>,
}

impl<K> Default for PolychromeAtlas<K>
where
    K: Copy + Eq + Hash,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<K> PolychromeAtlas<K>
where
    K: Copy + Eq + Hash,
{
    /// Creates a `PolychromeAtlas` (`RGBA8UnormSrgb`, 64 MiB hard cap).
    pub fn new() -> Self {
        Self {
            inner: BoundedAtlas::new(AtlasTextureKind::Polychrome),
        }
    }

    /// Creates a `PolychromeAtlas` with explicit `page_size` and `byte_cap`.
    pub fn with_page_size_and_cap(page_size: u32, byte_cap: usize) -> Self {
        Self {
            inner: BoundedAtlas::with_page_size_and_cap(
                AtlasTextureKind::Polychrome,
                page_size,
                byte_cap,
            ),
        }
    }

    /// Returns the underlying [`BoundedAtlas`].
    pub const fn inner(&self) -> &BoundedAtlas<K> {
        &self.inner
    }

    /// Returns a mutable reference to the underlying [`BoundedAtlas`].
    pub fn inner_mut(&mut self) -> &mut BoundedAtlas<K> {
        &mut self.inner
    }
}

/// Combined monochrome + polychrome atlases and O(1) [`CellGlyphCache`] coordinator.
pub struct AtlasSet {
    /// Monochrome `R8Unorm` glyph atlas (64 MiB cap).
    pub monochrome: MonochromeAtlas,
    /// Polychrome `RGBA8UnormSrgb` emoji/sprite atlas (64 MiB cap).
    pub polychrome: PolychromeAtlas,
    /// O(1) cell glyph lookup cache for primary hits, fallback resolutions, and `.notdef` misses.
    pub cell_cache: CellGlyphCache,
}

impl Default for AtlasSet {
    fn default() -> Self {
        Self::new()
    }
}

impl AtlasSet {
    /// Creates a new [`AtlasSet`] with [`DEFAULT_ATLAS_PAGE_SIZE`] and [`ATLAS_BYTE_CAP`].
    pub fn new() -> Self {
        Self::with_page_size_and_cap(DEFAULT_ATLAS_PAGE_SIZE, ATLAS_BYTE_CAP)
    }

    /// Creates a new [`AtlasSet`] with explicit `page_size` and per-atlas `byte_cap`.
    pub fn with_page_size_and_cap(page_size: u32, byte_cap: usize) -> Self {
        Self {
            monochrome: MonochromeAtlas::with_page_size_and_cap(page_size, byte_cap),
            polychrome: PolychromeAtlas::with_page_size_and_cap(page_size, byte_cap),
            cell_cache: CellGlyphCache::new(),
        }
    }

    /// Resolves a terminal cell glyph in O(1) using `cell_cache`, inserting newly rasterized
    /// monochrome or polychrome tiles into the appropriate bounded atlas on miss.
    pub fn resolve_cell_glyph(
        &mut self,
        key: GlyphCacheKey,
        current_frame: u64,
        resolve: impl FnOnce(
            &GlyphCacheKey,
        ) -> Option<(
            FontId,
            GlyphId,
            bool,
            bool,
            Size<DevicePixels>,
            [i16; 2],
            Vec<u8>,
        )>,
    ) -> CachedCellGlyph {
        let (font_size, scale_factor) = self.cell_cache.font_size_and_scale();
        self.resolve_cell_glyph_at(key, current_frame, font_size, scale_factor, [0, 0], resolve)
    }

    /// Resolves a terminal cell glyph at explicit `font_size`, `scale_factor`, and `subpixel_variant`,
    /// invalidating `cell_cache` automatically when font size or display scale changes.
    pub fn resolve_cell_glyph_at(
        &mut self,
        key: GlyphCacheKey,
        current_frame: u64,
        font_size: f32,
        scale_factor: f32,
        subpixel_variant: [u8; 2],
        resolve: impl FnOnce(
            &GlyphCacheKey,
        ) -> Option<(
            FontId,
            GlyphId,
            bool,
            bool,
            Size<DevicePixels>,
            [i16; 2],
            Vec<u8>,
        )>,
    ) -> CachedCellGlyph {
        self.cell_cache
            .set_font_size_and_scale(font_size, scale_factor);
        if let Some(&cached) = self.cell_cache.get(&key) {
            match cached {
                CachedCellGlyph::Notdef => {
                    self.cell_cache.record_hit(CachedCellGlyph::Notdef);
                    return CachedCellGlyph::Notdef;
                }
                CachedCellGlyph::Resolved {
                    font_id,
                    glyph_id,
                    glyph_offset,
                    polychrome,
                    is_fallback,
                    ..
                } => {
                    let atlas_key = AtlasGlyphKey::new(
                        font_id,
                        glyph_id,
                        subpixel_variant,
                        font_size,
                        scale_factor,
                    );
                    let tile_opt = if polychrome {
                        self.polychrome.inner_mut().get(&atlas_key, current_frame)
                    } else {
                        self.monochrome.inner_mut().get(&atlas_key, current_frame)
                    };
                    if let Some(tile) = tile_opt {
                        let refreshed = CachedCellGlyph::Resolved {
                            font_id,
                            glyph_id,
                            glyph_rect: [
                                tile.bounds.origin.x.0 as u16,
                                tile.bounds.origin.y.0 as u16,
                                tile.bounds.size.width.0 as u16,
                                tile.bounds.size.height.0 as u16,
                            ],
                            glyph_offset,
                            atlas_page: tile.texture_id.index as u16,
                            polychrome,
                            is_fallback,
                        };
                        if refreshed != cached {
                            self.cell_cache.insert(key, refreshed);
                        }
                        self.cell_cache.record_hit(refreshed);
                        return refreshed;
                    }
                    let _stale = self.cell_cache.remove(&key);
                }
            }
        }

        let Some((font_id, glyph_id, is_polychrome, is_fallback, tile_size, offset, pixels)) =
            resolve(&key)
        else {
            return self
                .cell_cache
                .record_miss_and_insert(key, CachedCellGlyph::Notdef);
        };

        let atlas_key =
            AtlasGlyphKey::new(font_id, glyph_id, subpixel_variant, font_size, scale_factor);
        let atlas = if is_polychrome {
            self.polychrome.inner_mut()
        } else {
            self.monochrome.inner_mut()
        };
        let Ok(tile) = atlas.insert_with_pixels(atlas_key, current_frame, tile_size, &pixels)
        else {
            return CachedCellGlyph::Notdef;
        };

        let entry = CachedCellGlyph::Resolved {
            font_id,
            glyph_id,
            glyph_rect: [
                tile.bounds.origin.x.0 as u16,
                tile.bounds.origin.y.0 as u16,
                tile.bounds.size.width.0 as u16,
                tile.bounds.size.height.0 as u16,
            ],
            glyph_offset: offset,
            atlas_page: tile.texture_id.index as u16,
            polychrome: is_polychrome,
            is_fallback,
        };
        self.cell_cache.record_miss_and_insert(key, entry)
    }

    /// Reclaims retired tiles across both atlases at `completed_frame`.
    pub fn reclaim_retired(&mut self, completed_frame: u64) -> usize {
        self.monochrome.inner_mut().reclaim_retired(completed_frame)
            + self.polychrome.inner_mut().reclaim_retired(completed_frame)
    }

    /// Returns total live tile count across monochrome and polychrome atlases.
    pub fn total_tile_count(&self) -> usize {
        self.monochrome.inner().tile_count() + self.polychrome.inner().tile_count()
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::geometry::size;

    fn test_font_id(slot: u32) -> FontId {
        FontId::from_parts(slot, NonZeroU32::MIN)
    }

    #[test]
    fn monochrome_atlas_r8_allocates_tiles_and_respects_64mib_cap() {
        let mut atlas = MonochromeAtlas::<u32>::new();
        assert_eq!(atlas.inner().kind(), AtlasTextureKind::Monochrome);
        assert_eq!(atlas.inner().byte_cap(), ATLAS_BYTE_CAP);

        let tile_sz = size(DevicePixels(16), DevicePixels(16));
        let r8_pixels = vec![0xAA_u8; 16 * 16];
        let t1 = atlas
            .inner_mut()
            .insert_with_pixels(1, 1, tile_sz, &r8_pixels)
            .expect("R8 tile inserts cleanly");
        assert_eq!(t1.texture_id.kind, AtlasTextureKind::Monochrome);
        assert_eq!(atlas.inner().tile_count(), 1);
        assert_eq!(atlas.inner().live_tile_bytes(), 256);
        assert!(atlas.inner().allocated_bytes() <= ATLAS_BYTE_CAP);

        let uploads = atlas.inner_mut().take_pending_uploads();
        assert_eq!(uploads.len(), 1);
        assert_eq!(uploads[0].pixels.len(), 256);

        // Verify 64 MiB hard cap cannot be exceeded by page allocations.
        let mut capped = MonochromeAtlas::<u32>::with_page_size_and_cap(1024, 2 * 1024 * 1024);
        let big_tile = size(DevicePixels(1024), DevicePixels(1024));
        let big_pixels = vec![0x7F_u8; 1024 * 1024];
        assert!(
            capped
                .inner_mut()
                .insert_with_pixels(1, 1, big_tile, &big_pixels)
                .is_ok()
        );
        assert!(
            capped
                .inner_mut()
                .insert_with_pixels(2, 2, big_tile, &big_pixels)
                .is_ok()
        );
        assert_eq!(capped.inner().allocated_bytes(), 2 * 1024 * 1024);
        // Third 1 MiB tile exceeds 2 MiB cap while both existing tiles are in-flight (`frame 1, 2` vs `3`).
        assert!(
            capped
                .inner_mut()
                .insert_with_pixels(3, 3, big_tile, &big_pixels)
                .is_err()
        );
        assert!(capped.inner().allocated_bytes() <= 2 * 1024 * 1024);
    }

    #[test]
    fn polychrome_atlas_rgba_emoji_isolates_pages_and_respects_64mib_cap() {
        let mut mono = MonochromeAtlas::<u32>::new();
        let mut poly = PolychromeAtlas::<u32>::new();
        assert_eq!(poly.inner().kind(), AtlasTextureKind::Polychrome);
        assert_eq!(poly.inner().byte_cap(), ATLAS_BYTE_CAP);

        let sz = size(DevicePixels(8), DevicePixels(8));
        let mono_tile = mono
            .inner_mut()
            .insert_with_pixels(10, 1, sz, &[0xFF; 64])
            .expect("mono tile");
        let poly_tile = poly
            .inner_mut()
            .insert_with_pixels(10, 1, sz, &vec![0xFF; 64 * 4])
            .expect("poly RGBA tile");

        assert_ne!(mono_tile.texture_id, poly_tile.texture_id);
        assert_eq!(mono_tile.texture_id.kind, AtlasTextureKind::Monochrome);
        assert_eq!(poly_tile.texture_id.kind, AtlasTextureKind::Polychrome);
        assert_eq!(mono.inner().live_tile_bytes(), 64);
        assert_eq!(poly.inner().live_tile_bytes(), 256);

        // Verify 4-channel RGBA cap enforcement: 64 * 64 * 4 = 16384 bytes per page.
        let mut capped_poly = PolychromeAtlas::<u32>::with_page_size_and_cap(64, 16 * 1024);
        let half = size(DevicePixels(64), DevicePixels(32));
        let half_rgba = vec![0x88_u8; 64 * 32 * 4];
        assert!(
            capped_poly
                .inner_mut()
                .insert_with_pixels(1, 1, half, &half_rgba)
                .is_ok()
        );
        assert!(
            capped_poly
                .inner_mut()
                .insert_with_pixels(2, 2, half, &half_rgba)
                .is_ok()
        );
        assert_eq!(capped_poly.inner().page_count(), 1);
        assert_eq!(capped_poly.inner().allocated_bytes(), 16 * 1024);
        assert!(
            capped_poly
                .inner_mut()
                .insert_with_pixels(3, 3, half, &half_rgba)
                .is_err()
        );
    }

    #[test]
    fn atlas_glyph_cache_o1_lookup_primary_fallback_and_notdef() {
        let mut set = AtlasSet::new();
        let primary = test_font_id(1);
        let fallback = test_font_id(2);
        let calls = AtomicUsize::new(0);

        let k_primary = GlyphCacheKey::new(primary, 'A', false, false);
        let k_fallback = GlyphCacheKey::new(primary, '🦀', false, false);
        let k_notdef = GlyphCacheKey::new(primary, '\u{10FFFD}', false, false);

        let p1 = set.resolve_cell_glyph(k_primary, 1, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Some((
                primary,
                GlyphId(65),
                false,
                false,
                size(DevicePixels(8), DevicePixels(16)),
                [0, -12],
                vec![0xFF; 8 * 16],
            ))
        });
        let p2 = set.resolve_cell_glyph(k_primary, 2, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            None
        });
        assert_eq!(p1, p2);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(set.cell_cache.primary_hits(), 1);

        let f1 = set.resolve_cell_glyph(k_fallback, 1, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Some((
                fallback,
                GlyphId(512),
                true,
                true,
                size(DevicePixels(16), DevicePixels(16)),
                [0, -14],
                vec![0xFF; 16 * 16 * 4],
            ))
        });
        let f2 = set.resolve_cell_glyph(k_fallback, 2, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            None
        });
        assert_eq!(f1, f2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(set.cell_cache.fallback_hits(), 1);

        let n1 = set.resolve_cell_glyph(k_notdef, 1, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            None
        });
        let n2 = set.resolve_cell_glyph(k_notdef, 2, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            None
        });
        assert_eq!(n1, CachedCellGlyph::Notdef);
        assert_eq!(n2, CachedCellGlyph::Notdef);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(set.cell_cache.notdef_hits(), 1);
        assert_eq!(set.total_tile_count(), 2);
    }

    #[test]
    fn atlas_lru_eviction_at_64mib_limit_defers_etagere_dealloc_via_retire() {
        // One 64x64 R8 page = 4096 bytes. Fill with two 64x32 tiles (key 1 at frame 1, key 2 at frame 2).
        let mut atlas = MonochromeAtlas::<u32>::with_page_size_and_cap(64, 4096);
        let half = size(DevicePixels(64), DevicePixels(32));
        let pixels = vec![0xCC_u8; 64 * 32];

        assert!(
            atlas
                .inner_mut()
                .insert_with_pixels(1, 1, half, &pixels)
                .is_ok()
        );
        assert!(
            atlas
                .inner_mut()
                .insert_with_pixels(2, 2, half, &pixels)
                .is_ok()
        );
        assert_eq!(atlas.inner().tile_count(), 2);

        // Touch key 1 at frame 3 so key 2 (frame 2) becomes the oldest LRU entry.
        assert!(atlas.inner_mut().get(&1, 3).is_some());

        // At frame 10 (where frame 2 <= 10 - 3), inserting key 3 triggers LRU eviction of key 2,
        // pushes its etagere AllocId into RetirementRing, and reclaims it because frame 2 <= 7!
        // First test explicit deferred retirement boundary directly:
        assert!(atlas.inner_mut().evict_one_lru(8));
        assert_eq!(atlas.inner().eviction_count(), 1);
        assert_eq!(atlas.inner().pending_retirement_count(), 1);
        // Before frame 8 completes, deallocate has NOT run yet!
        assert_eq!(atlas.inner_mut().reclaim_retired(7), 0);
        assert_eq!(atlas.inner().dealloc_count(), 0);
        assert_eq!(atlas.inner().pending_retirement_count(), 1);

        // Once completed_frame >= 8, RetirementRing runs etagere::deallocate and frees the slot!
        assert_eq!(atlas.inner_mut().reclaim_retired(8), 1);
        assert_eq!(atlas.inner().dealloc_count(), 1);
        assert_eq!(atlas.inner().pending_retirement_count(), 0);

        // Freed etagere slot is now reusable for key 3, while key 1 remained intact.
        assert!(
            atlas
                .inner_mut()
                .insert_with_pixels(3, 10, half, &pixels)
                .is_ok()
        );
        assert!(atlas.inner_mut().get(&1, 10).is_some());
        assert!(atlas.inner_mut().get(&2, 10).is_none());
        assert!(atlas.inner_mut().get(&3, 10).is_some());
        assert_eq!(atlas.inner().tile_count(), 2);
    }

    #[test]
    fn monochrome_and_polychrome_atlas_cap_pressure_evicts_lru_without_manual_retire() {
        let half = size(DevicePixels(64), DevicePixels(32));

        let mut mono = MonochromeAtlas::<u32>::with_page_size_and_cap(64, 4096);
        let mono_pixels = vec![0xAA_u8; 64 * 32];
        assert!(
            mono.inner_mut()
                .insert_with_pixels(1, 1, half, &mono_pixels)
                .is_ok()
        );
        assert!(
            mono.inner_mut()
                .insert_with_pixels(2, 2, half, &mono_pixels)
                .is_ok()
        );
        assert!(mono.inner_mut().get(&1, 18).is_some());
        assert_eq!(mono.inner_mut().reclaim_retired(17), 0);
        assert!(
            mono.inner_mut()
                .insert_with_pixels(3, 20, half, &mono_pixels)
                .is_ok()
        );
        assert_eq!(mono.inner().tile_count(), 2);
        assert_eq!(mono.inner().eviction_count(), 1);
        assert_eq!(mono.inner().dealloc_count(), 1);
        assert_eq!(mono.inner().pending_retirement_count(), 0);
        assert!(mono.inner().allocated_bytes() <= mono.inner().byte_cap());
        assert!(mono.inner_mut().get(&1, 20).is_some());
        assert!(mono.inner_mut().get(&2, 20).is_none());
        assert!(mono.inner_mut().get(&3, 20).is_some());

        let mut poly = PolychromeAtlas::<u32>::with_page_size_and_cap(64, 16 * 1024);
        let poly_pixels = vec![0xBB_u8; 64 * 32 * 4];
        assert!(
            poly.inner_mut()
                .insert_with_pixels(1, 1, half, &poly_pixels)
                .is_ok()
        );
        assert!(
            poly.inner_mut()
                .insert_with_pixels(2, 2, half, &poly_pixels)
                .is_ok()
        );
        assert!(poly.inner_mut().get(&1, 18).is_some());
        assert_eq!(poly.inner_mut().reclaim_retired(17), 0);
        assert!(
            poly.inner_mut()
                .insert_with_pixels(3, 20, half, &poly_pixels)
                .is_ok()
        );
        assert_eq!(poly.inner().tile_count(), 2);
        assert_eq!(poly.inner().eviction_count(), 1);
        assert_eq!(poly.inner().dealloc_count(), 1);
        assert_eq!(poly.inner().pending_retirement_count(), 0);
        assert!(poly.inner().allocated_bytes() <= poly.inner().byte_cap());
        assert!(poly.inner_mut().get(&1, 20).is_some());
        assert!(poly.inner_mut().get(&2, 20).is_none());
        assert!(poly.inner_mut().get(&3, 20).is_some());
    }

    #[test]
    fn atlas_cap_pressure_preserves_in_flight_tiles_on_exhaustion() {
        let half = size(DevicePixels(64), DevicePixels(32));
        let pixels = vec![0xCC_u8; 64 * 32];
        let mut atlas = MonochromeAtlas::<u32>::with_page_size_and_cap(64, 4096);

        assert!(
            atlas
                .inner_mut()
                .insert_with_pixels(1, 1, half, &pixels)
                .is_ok()
        );
        assert!(
            atlas
                .inner_mut()
                .insert_with_pixels(2, 2, half, &pixels)
                .is_ok()
        );
        // At frame 100 without GPU completion (`completed_frame == 0`), both tiles remain in-flight
        // and must NOT be evicted via a fabricated GPU fence.
        assert!(
            atlas
                .inner_mut()
                .insert_with_pixels(3, 100, half, &pixels)
                .is_err()
        );
        assert_eq!(atlas.inner().tile_count(), 2);
        assert_eq!(atlas.inner().eviction_count(), 0);
        assert!(atlas.inner_mut().get(&1, 3).is_some());
        assert!(atlas.inner_mut().get(&2, 3).is_some());
    }

    #[test]
    fn atlas_set_resolve_cell_glyph_refreshes_lru_and_invalidates_evicted_tiles() {
        let mut set = AtlasSet {
            monochrome: MonochromeAtlas::with_page_size_and_cap(64, 4096),
            polychrome: PolychromeAtlas::with_page_size_and_cap(64, 16 * 1024),
            cell_cache: CellGlyphCache::new(),
        };
        let font = test_font_id(1);
        let k_a = GlyphCacheKey::new(font, 'A', false, false);
        let k_b = GlyphCacheKey::new(font, 'B', false, false);
        let k_c = GlyphCacheKey::new(font, 'C', false, false);
        let k_d = GlyphCacheKey::new(font, 'D', false, false);
        let half = size(DevicePixels(64), DevicePixels(32));
        let calls = AtomicUsize::new(0);

        let a1 = set.resolve_cell_glyph(k_a, 1, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Some((
                font,
                GlyphId(65),
                false,
                false,
                half,
                [0, 0],
                vec![0x11; 64 * 32],
            ))
        });
        assert!(matches!(a1, CachedCellGlyph::Resolved { .. }));

        let b1 = set.resolve_cell_glyph(k_b, 2, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Some((
                font,
                GlyphId(66),
                false,
                false,
                half,
                [0, 0],
                vec![0x22; 64 * 32],
            ))
        });
        assert!(matches!(b1, CachedCellGlyph::Resolved { .. }));
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Cache hit for 'A' at frame 18 must NOT re-invoke resolver, and MUST refresh LRU to frame 18.
        let a2 = set.resolve_cell_glyph(k_a, 18, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            None
        });
        assert_eq!(a1, a2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(set.cell_cache.primary_hits(), 1);

        // Advance real GPU fence past frame 2 (while keeping frame 18 in-flight).
        // Inserting 'C' at frame 20 must evict 'B' (frame 2) and keep 'A' (refreshed at frame 18).
        let _ = set.reclaim_retired(17);
        let c1 = set.resolve_cell_glyph(k_c, 20, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Some((
                font,
                GlyphId(67),
                false,
                false,
                half,
                [0, 0],
                vec![0x33; 64 * 32],
            ))
        });
        assert!(matches!(c1, CachedCellGlyph::Resolved { .. }));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert!(
            set.monochrome
                .inner_mut()
                .get(
                    &AtlasGlyphKey::new(font, GlyphId(65), [0, 0], 14.0, 1.0),
                    20
                )
                .is_some()
        );
        assert!(
            set.monochrome
                .inner_mut()
                .get(
                    &AtlasGlyphKey::new(font, GlyphId(66), [0, 0], 14.0, 1.0),
                    20
                )
                .is_none()
        );

        // Resolving 'B' again at frame 21 must invalidate the stale cell_cache entry, invoke resolver,
        // and re-insert 'B' cleanly (evicting 'A' at frame 20? Wait: both 'A' and 'C' are at frame 20,
        // so at frame 24 'A'/'C' at 20 are reclaimable). Test at frame 21 first: all live tiles are in-flight,
        // so transient insert failure must NOT poison cell_cache with Notdef!
        let d_transient = set.resolve_cell_glyph(k_d, 21, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Some((
                font,
                GlyphId(68),
                false,
                false,
                half,
                [0, 0],
                vec![0x44; 64 * 32],
            ))
        });
        assert_eq!(d_transient, CachedCellGlyph::Notdef);
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        assert!(set.cell_cache.get(&k_d).is_none());

        // Later at frame 30 (once GPU fence passes frame 20), 'D' is NOT poisoned in cell_cache and resolves cleanly!
        let _ = set.reclaim_retired(27);
        let d_ok = set.resolve_cell_glyph(k_d, 30, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Some((
                font,
                GlyphId(68),
                false,
                false,
                half,
                [0, 0],
                vec![0x44; 64 * 32],
            ))
        });
        assert!(matches!(d_ok, CachedCellGlyph::Resolved { .. }));
        assert_eq!(calls.load(Ordering::SeqCst), 5);

        // And resolving evicted 'B' at frame 35 (once GPU fence passes frame 30) invalidates stale cell_cache entry and re-inserts 'B'.
        let _ = set.reclaim_retired(32);
        let b2 = set.resolve_cell_glyph(k_b, 35, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Some((
                font,
                GlyphId(66),
                false,
                false,
                half,
                [0, 0],
                vec![0x22; 64 * 32],
            ))
        });
        assert!(matches!(b2, CachedCellGlyph::Resolved { .. }));
        assert_eq!(calls.load(Ordering::SeqCst), 6);
        assert!(
            set.monochrome
                .inner_mut()
                .get(
                    &AtlasGlyphKey::new(font, GlyphId(66), [0, 0], 14.0, 1.0),
                    35
                )
                .is_some()
        );
    }

    #[test]
    fn atlas_four_tile_page_avoids_bucket_pinning_after_lru_eviction() {
        let tile_sz = size(DevicePixels(32), DevicePixels(32));
        let pixels = vec![0xAA_u8; 32 * 32];

        // Case A: 4 tiles across frames 1..=4 in a 64x64 page (2 shelves x 2 tiles),
        // refresh tile 1 at frame 5, then insert tile 5 at frame 6.
        let mut atlas = MonochromeAtlas::<u32>::with_page_size_and_cap(64, 4096);
        for key in 1..=4_u32 {
            assert!(
                atlas
                    .inner_mut()
                    .insert_with_pixels(key, u64::from(key), tile_sz, &pixels)
                    .is_ok()
            );
        }
        assert_eq!(atlas.inner().tile_count(), 4);
        assert!(atlas.inner_mut().get(&1, 5).is_some());
        let _ = atlas.inner_mut().reclaim_retired(3);

        assert!(
            atlas
                .inner_mut()
                .insert_with_pixels(5, 6, tile_sz, &pixels)
                .is_ok(),
            "tile 5 should reuse evicted cold slot in shelf 0 without bucket pinning"
        );
        assert_eq!(atlas.inner().tile_count(), 4);
        assert!(atlas.inner_mut().get(&1, 6).is_some());
        assert!(atlas.inner_mut().get(&2, 6).is_none());
        assert!(atlas.inner_mut().get(&5, 6).is_some());

        // Case B: 2 hot in-flight tiles in separate shelves (tile 1 in shelf 0, tile 3 in shelf 1)
        // + 2 cold tiles (tile 2 in shelf 0, tile 4 in shelf 1); inserting tiles 5 and 6 at frame 6
        // must evict both cold tiles and reuse their slots across both pinned shelves.
        let mut two_shelf = MonochromeAtlas::<u32>::with_page_size_and_cap(64, 4096);
        for key in 1..=4_u32 {
            assert!(
                two_shelf
                    .inner_mut()
                    .insert_with_pixels(key, u64::from(key), tile_sz, &pixels)
                    .is_ok()
            );
        }
        // Keep tile 1 (shelf 0) and tile 3 (shelf 1) hot/in-flight at frame 5; leave 2 & 4 cold.
        assert!(two_shelf.inner_mut().get(&1, 5).is_some());
        assert!(two_shelf.inner_mut().get(&3, 5).is_some());
        let _ = two_shelf.inner_mut().reclaim_retired(4);
        assert!(
            two_shelf
                .inner_mut()
                .insert_with_pixels(5, 6, tile_sz, &pixels)
                .is_ok()
        );
        assert!(
            two_shelf
                .inner_mut()
                .insert_with_pixels(6, 7, tile_sz, &pixels)
                .is_ok()
        );
        assert_eq!(two_shelf.inner().tile_count(), 4);
        assert!(two_shelf.inner_mut().get(&1, 7).is_some());
        assert!(two_shelf.inner_mut().get(&3, 7).is_some());
        assert!(two_shelf.inner_mut().get(&5, 7).is_some());
        assert!(two_shelf.inner_mut().get(&6, 7).is_some());
    }

    #[test]
    fn atlas_set_50k_codepoint_flood_with_2000_scattered_hot_glyphs_has_zero_failures() {
        let mut set = AtlasSet::new();
        let font = test_font_id(1);
        let tile_sz = size(DevicePixels(64), DevicePixels(64));
        let glyph_pixels = vec![0x7F_u8; 64 * 64];

        let mut hot_keys: Vec<(GlyphCacheKey, GlyphId)> = Vec::with_capacity(2_000);
        let mut failures = 0usize;
        let mut lookups = 0usize;

        for idx in 0..50_000_u32 {
            let frame = u64::from(idx / 250) + 1;
            let ch = char::from_u32(0xF0000 + idx).unwrap_or('\u{FFFD}');
            let key = GlyphCacheKey::new(font, ch, false, false);
            let gid = GlyphId(idx + 1);

            let resolved = set.resolve_cell_glyph(key, frame, |_| {
                Some((
                    font,
                    gid,
                    false,
                    false,
                    tile_sz,
                    [0, 0],
                    glyph_pixels.clone(),
                ))
            });
            if !matches!(resolved, CachedCellGlyph::Resolved { .. }) {
                failures += 1;
            }
            lookups += 1;

            if hot_keys.len() < 2_000 && idx.is_multiple_of(8) {
                hot_keys.push((key, gid));
            }

            if lookups.is_multiple_of(250) {
                for &(hot_key, hot_gid) in &hot_keys {
                    let hot_res = set.resolve_cell_glyph(hot_key, frame, |_| {
                        Some((
                            font,
                            hot_gid,
                            false,
                            false,
                            tile_sz,
                            [0, 0],
                            glyph_pixels.clone(),
                        ))
                    });
                    if !matches!(hot_res, CachedCellGlyph::Resolved { .. }) {
                        failures += 1;
                    }
                }
                let _reclaimed = set.reclaim_retired(frame.saturating_sub(3));
                let _uploads = set.monochrome.inner_mut().take_pending_uploads();
            }
        }

        assert_eq!(
            failures, 0,
            "scattered hot glyphs must not exhaust 64 MiB atlas"
        );
        assert!(set.monochrome.inner().allocated_bytes() <= ATLAS_BYTE_CAP);
        assert!(set.monochrome.inner().eviction_count() > 0);
        assert!(set.monochrome.inner().dealloc_count() > 0);
        assert_eq!(hot_keys.len(), 2_000);
    }

    #[test]
    fn atlas_set_resolve_cell_glyph_at_invalidates_on_scale_or_size_change() {
        let mut set = AtlasSet::new();
        let font = test_font_id(1);
        let key = GlyphCacheKey::new(font, 'A', false, false);
        let calls = AtomicUsize::new(0);

        let r1 = set.resolve_cell_glyph_at(key, 1, 14.0, 1.0, [0, 0], |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Some((
                font,
                GlyphId(65),
                false,
                false,
                size(DevicePixels(8), DevicePixels(14)),
                [0, 0],
                vec![0xAA; 8 * 14],
            ))
        });
        assert!(matches!(r1, CachedCellGlyph::Resolved { .. }));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Same scale & size hits O(1) cache without calling resolver.
        let r1_hit = set.resolve_cell_glyph_at(key, 2, 14.0, 1.0, [0, 0], |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            None
        });
        assert_eq!(r1_hit, r1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Scale change clears cell_cache and inserts distinct 2x atlas tile.
        let r2 = set.resolve_cell_glyph_at(key, 3, 14.0, 2.0, [0, 0], |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Some((
                font,
                GlyphId(65),
                false,
                false,
                size(DevicePixels(16), DevicePixels(28)),
                [0, 0],
                vec![0xBB; 16 * 28],
            ))
        });
        assert!(matches!(r2, CachedCellGlyph::Resolved { .. }));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_ne!(r1, r2);
        assert_eq!(set.cell_cache.font_size_and_scale(), (14.0, 2.0));
    }

    #[test]
    fn bounded_atlas_consults_completed_frame_source_atomic_under_cap_pressure() {
        let gpu_fence = Arc::new(AtomicU64::new(0));
        let mut atlas = MonochromeAtlas::<u32>::with_page_size_and_cap(32, 32 * 32);
        atlas
            .inner_mut()
            .set_completed_frame_source(Arc::clone(&gpu_fence));

        let full_tile = size(DevicePixels(32), DevicePixels(32));
        let pixels = vec![0xAA_u8; 32 * 32];
        assert!(
            atlas
                .inner_mut()
                .insert_with_pixels(1, 5, full_tile, &pixels)
                .is_ok()
        );

        // With GPU fence still at 4 (< 5), tile 1 is in-flight and cannot be evicted.
        gpu_fence.store(4, Ordering::Release);
        assert!(
            atlas
                .inner_mut()
                .insert_with_pixels(2, 6, full_tile, &pixels)
                .is_err()
        );

        // Once GPU fence advances to 5, allocate_slot consults the atomic automatically and reclaims.
        gpu_fence.store(5, Ordering::Release);
        assert!(
            atlas
                .inner_mut()
                .insert_with_pixels(2, 6, full_tile, &pixels)
                .is_ok()
        );
        assert_eq!(atlas.inner().eviction_count(), 1);
        assert_eq!(atlas.inner().dealloc_count(), 1);
    }

    #[test]
    fn bounded_atlas_and_atlas_set_support_512_page_size_and_custom_cap() {
        let mut mono = BoundedAtlas::<u32>::with_page_size_and_cap(
            AtlasTextureKind::Monochrome,
            512,
            1024 * 1024,
        );
        assert_eq!(mono.page_size(), 512);
        assert_eq!(mono.byte_cap(), 1024 * 1024);

        let tile = mono
            .insert_with_pixels(
                1,
                1,
                size(DevicePixels(16), DevicePixels(16)),
                &[0xFF; 16 * 16],
            )
            .expect("insert 16x16 into 512 page");
        assert_eq!(tile.texture_id.index, 0);
        assert_eq!(mono.allocated_bytes(), 512 * 512);

        let set = AtlasSet::with_page_size_and_cap(512, 8 * 1024 * 1024);
        assert_eq!(set.monochrome.inner().page_size(), 512);
        assert_eq!(set.polychrome.inner().page_size(), 512);
        assert_eq!(set.monochrome.inner().byte_cap(), 8 * 1024 * 1024);
        assert_eq!(set.polychrome.inner().byte_cap(), 8 * 1024 * 1024);
    }
}
