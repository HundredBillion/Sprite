//! Retained terminal grid primitives, cell glyph lookup cache, mutable textures, and layer placements.

use std::sync::Arc;

use parking_lot::Mutex;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::geometry::{Bounds, Pixels, Point, ScaledPixels, Size, bounds, point, px, size};
use crate::gpu::{
    GpuError, GridCellInstance, GridDecorationInstance, MAX_TEXTURE_DIMENSION, TextureLayer,
    TexturePlacementRef, VramBudget,
};
use crate::id::{FontId, GridId, SlotAllocator, TextureId};
use crate::platform::GlyphId;

static GRID_ALLOCATOR: Mutex<SlotAllocator<GridId>> = Mutex::new(SlotAllocator::new());
static TEXTURE_ALLOCATOR: Mutex<SlotAllocator<TextureId>> = Mutex::new(SlotAllocator::new());

pub(crate) fn alloc_texture_id() -> TextureId {
    TEXTURE_ALLOCATOR.lock().alloc()
}

pub(crate) fn free_texture_id(id: TextureId) {
    let _freed = TEXTURE_ALLOCATOR.lock().free(id);
}
static LIVE_TEXTURE_BYTES: Mutex<Option<FxHashMap<TextureId, usize>>> = Mutex::new(None);
static LIVE_MUTABLE_TEXTURES: Mutex<Option<FxHashMap<TextureId, MutableTextureSnapshot>>> =
    Mutex::new(None);
static RETIRED_MUTABLE_TEXTURES: Mutex<Vec<TextureId>> = Mutex::new(Vec::new());
static LIVE_GRIDS: Mutex<Option<FxHashSet<GridId>>> = Mutex::new(None);

const MAX_TEXTURE_DIRTY_RECTS: usize = 16;

/// Pixel-space dirty sub-rectangle within a [`MutableTexture`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureDirtyRect {
    /// Left texel coordinate.
    pub x: u32,
    /// Top texel coordinate.
    pub y: u32,
    /// Width in texels.
    pub width: u32,
    /// Height in texels.
    pub height: u32,
}

impl TextureDirtyRect {
    fn intersects_or_touches(self, other: Self) -> bool {
        let a_r = self.x.saturating_add(self.width);
        let a_b = self.y.saturating_add(self.height);
        let b_r = other.x.saturating_add(other.width);
        let b_b = other.y.saturating_add(other.height);
        self.x <= b_r && other.x <= a_r && self.y <= b_b && other.y <= a_b
    }

    fn union(self, other: Self) -> Self {
        let min_x = self.x.min(other.x);
        let min_y = self.y.min(other.y);
        let max_x = self
            .x
            .saturating_add(self.width)
            .max(other.x.saturating_add(other.width));
        let max_y = self
            .y
            .saturating_add(self.height)
            .max(other.y.saturating_add(other.height));
        Self {
            x: min_x,
            y: min_y,
            width: max_x.saturating_sub(min_x),
            height: max_y.saturating_sub(min_y),
        }
    }
}

fn coalesce_dirty_rects(rects: &[TextureDirtyRect]) -> Vec<TextureDirtyRect> {
    let mut merged: Vec<TextureDirtyRect> = Vec::with_capacity(rects.len());
    for &rect in rects {
        if rect.width == 0 || rect.height == 0 {
            continue;
        }
        let mut current = rect;
        let mut i = 0;
        while i < merged.len() {
            if current.intersects_or_touches(merged[i]) {
                current = current.union(merged.swap_remove(i));
                i = 0;
            } else {
                i += 1;
            }
        }
        merged.push(current);
    }
    merged
}

/// Immutable generation-stamped snapshot of a live [`MutableTexture`] for lazy GPU upload.
#[derive(Clone, Debug)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct MutableTextureSnapshot {
    pub width: u32,
    pub height: u32,
    pub byte_len: usize,
    pub generation: u64,
    pub pixels: Arc<[u8]>,
    pub dirty_base_generation: u64,
    pub dirty_rects: Vec<(u64, TextureDirtyRect)>,
}

/// Consumer-facing snapshot returned by [`snapshot_mutable_texture_if_stale`].
///
/// When `dirty_rects` is `None`, the consumer must upload the entire texture.
/// When `dirty_rects` is `Some(rects)`, only those sub-rectangles changed since
/// `synced_generation`.
#[derive(Clone, Debug)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct MutableTextureSyncSnapshot {
    pub width: u32,
    pub height: u32,
    pub byte_len: usize,
    pub generation: u64,
    pub pixels: Arc<[u8]>,
    pub dirty_rects: Option<Vec<TextureDirtyRect>>,
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn live_bytes_for_handle(id: TextureId) -> Option<usize> {
    if !id.is_valid() {
        return None;
    }
    let map_guard = LIVE_TEXTURE_BYTES.lock();
    map_guard.as_ref().and_then(|map| map.get(&id).copied())
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn total_live_mutable_texture_bytes() -> usize {
    let map_guard = LIVE_TEXTURE_BYTES.lock();
    map_guard
        .as_ref()
        .map_or(0, |map| map.values().copied().sum())
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn is_mutable_texture_live(id: TextureId) -> bool {
    if !id.is_valid() {
        return false;
    }
    let map_guard = LIVE_MUTABLE_TEXTURES.lock();
    map_guard.as_ref().is_some_and(|map| map.contains_key(&id))
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn snapshot_mutable_texture_if_stale(
    id: TextureId,
    synced_generation: u64,
) -> Option<MutableTextureSyncSnapshot> {
    if !id.is_valid() {
        return None;
    }
    let map_guard = LIVE_MUTABLE_TEXTURES.lock();
    let entry = map_guard.as_ref()?.get(&id)?;
    if entry.generation == synced_generation {
        return None;
    }
    let dirty_rects = if synced_generation == 0 || synced_generation < entry.dirty_base_generation {
        None
    } else {
        let raw: Vec<TextureDirtyRect> = entry
            .dirty_rects
            .iter()
            .filter_map(|&(rect_gen, rect)| (rect_gen > synced_generation).then_some(rect))
            .collect();
        Some(coalesce_dirty_rects(&raw))
    };
    let snap = MutableTextureSyncSnapshot {
        width: entry.width,
        height: entry.height,
        byte_len: entry.byte_len,
        generation: entry.generation,
        pixels: Arc::clone(&entry.pixels),
        dirty_rects,
    };
    drop(map_guard);
    Some(snap)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn take_retired_mutable_textures() -> Vec<TextureId> {
    let mut retired = RETIRED_MUTABLE_TEXTURES.lock();
    if retired.is_empty() {
        Vec::new()
    } else {
        std::mem::take(&mut *retired)
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn is_grid_live(id: GridId) -> bool {
    if !id.is_valid() {
        return false;
    }
    let set_guard = LIVE_GRIDS.lock();
    set_guard.as_ref().is_some_and(|set| set.contains(&id))
}

fn register_live_texture_snapshot(id: TextureId, snapshot: MutableTextureSnapshot) {
    {
        let mut bytes_guard = LIVE_TEXTURE_BYTES.lock();
        bytes_guard
            .get_or_insert_with(FxHashMap::default)
            .insert(id, snapshot.byte_len);
    }
    let mut snap_guard = LIVE_MUTABLE_TEXTURES.lock();
    snap_guard
        .get_or_insert_with(FxHashMap::default)
        .insert(id, snapshot);
}

fn update_live_texture_snapshot(
    id: TextureId,
    generation: u64,
    pixels: Arc<[u8]>,
    dirty_rect: Option<TextureDirtyRect>,
) {
    let mut snap_guard = LIVE_MUTABLE_TEXTURES.lock();
    if let Some(map) = snap_guard.as_mut()
        && let Some(entry) = map.get_mut(&id)
    {
        entry.generation = generation;
        entry.pixels = pixels;
        if let Some(rect) = dirty_rect {
            let covers_full = rect.width == entry.width
                && rect.height == entry.height
                && rect.x == 0
                && rect.y == 0;
            if covers_full || entry.dirty_rects.len() >= MAX_TEXTURE_DIRTY_RECTS {
                entry.dirty_rects.clear();
                entry.dirty_base_generation = generation;
            } else {
                entry.dirty_rects.push((generation, rect));
            }
        }
    }
}

fn unregister_live_texture_bytes(id: TextureId) {
    {
        let mut bytes_guard = LIVE_TEXTURE_BYTES.lock();
        if let Some(map) = bytes_guard.as_mut() {
            map.remove(&id);
        }
    }
    {
        let mut snap_guard = LIVE_MUTABLE_TEXTURES.lock();
        if let Some(map) = snap_guard.as_mut() {
            map.remove(&id);
        }
    }
    RETIRED_MUTABLE_TEXTURES.lock().push(id);
}

/// Cache key for O(1) terminal cell glyph lookup `(font, char, bold, italic)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GlyphCacheKey {
    /// Primary font identifier.
    pub font_id: FontId,
    /// Scalar character in the terminal cell.
    pub ch: char,
    /// Bold weight flag.
    pub bold: bool,
    /// Italic slant flag.
    pub italic: bool,
}

impl GlyphCacheKey {
    /// Creates a new [`GlyphCacheKey`].
    pub const fn new(font_id: FontId, ch: char, bold: bool, italic: bool) -> Self {
        Self {
            font_id,
            ch,
            bold,
            italic,
        }
    }
}

/// Cached glyph resolution state for a terminal cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CachedCellGlyph {
    /// Resolved to either the primary font or a fallback face.
    Resolved {
        /// Actual font face that provided the glyph (primary or fallback).
        font_id: FontId,
        /// Resolved glyph index within `font_id`.
        glyph_id: GlyphId,
        /// Atlas texel rectangle `[x, y, w, h]`.
        glyph_rect: [u16; 4],
        /// Bearing offset in device pixels `[dx, dy]`.
        glyph_offset: [i16; 2],
        /// Atlas page index.
        atlas_page: u16,
        /// `true` if rasterized in the polychrome RGBA atlas.
        polychrome: bool,
        /// `true` if resolved via a fallback font rather than the primary face.
        is_fallback: bool,
    },
    /// Negative cache entry: codepoint is missing in primary and all fallback fonts (`.notdef`).
    Notdef,
}

/// O(1) cell glyph lookup table caching primary hits, fallback resolutions, and `.notdef` misses.
#[derive(Clone, Debug)]
pub struct CellGlyphCache {
    entries: FxHashMap<GlyphCacheKey, CachedCellGlyph>,
    font_size_bits: u32,
    scale_bits: u32,
    primary_hits: u64,
    fallback_hits: u64,
    notdef_hits: u64,
    misses: u64,
}

impl Default for CellGlyphCache {
    fn default() -> Self {
        Self {
            entries: FxHashMap::default(),
            font_size_bits: 14.0_f32.to_bits(),
            scale_bits: 1.0_f32.to_bits(),
            primary_hits: 0,
            fallback_hits: 0,
            notdef_hits: 0,
            misses: 0,
        }
    }
}

impl CellGlyphCache {
    /// Creates an empty [`CellGlyphCache`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the `(font_size, scale_factor)` key currently associated with this cache.
    pub const fn font_size_and_scale(&self) -> (f32, f32) {
        (
            f32::from_bits(self.font_size_bits),
            f32::from_bits(self.scale_bits),
        )
    }

    /// Updates the active `(font_size, scale_factor)`, clearing stale cached entries if changed.
    pub fn set_font_size_and_scale(&mut self, font_size: f32, scale_factor: f32) -> bool {
        let fs_bits = font_size.to_bits();
        let sc_bits = scale_factor.to_bits();
        if self.font_size_bits != fs_bits || self.scale_bits != sc_bits {
            self.font_size_bits = fs_bits;
            self.scale_bits = sc_bits;
            self.clear();
            true
        } else {
            false
        }
    }

    /// Looks up `key` in O(1) time without mutating hit counters.
    pub fn get(&self, key: &GlyphCacheKey) -> Option<&CachedCellGlyph> {
        self.entries.get(key)
    }

    /// Inserts or replaces an entry for `key`.
    pub fn insert(
        &mut self,
        key: GlyphCacheKey,
        entry: CachedCellGlyph,
    ) -> Option<CachedCellGlyph> {
        self.entries.insert(key, entry)
    }

    /// Removes `key` from the lookup table (e.g., when its backing atlas tile is evicted).
    pub fn remove(&mut self, key: &GlyphCacheKey) -> Option<CachedCellGlyph> {
        self.entries.remove(key)
    }

    /// Records a cache hit for `entry` without performing an extra hash lookup.
    pub(crate) fn record_hit(&mut self, entry: CachedCellGlyph) {
        match entry {
            CachedCellGlyph::Resolved {
                is_fallback: false, ..
            } => self.primary_hits += 1,
            CachedCellGlyph::Resolved {
                is_fallback: true, ..
            } => self.fallback_hits += 1,
            CachedCellGlyph::Notdef => self.notdef_hits += 1,
        }
    }

    /// Records a cache miss and inserts `entry` for `key` in a single hash operation.
    pub(crate) fn record_miss_and_insert(
        &mut self,
        key: GlyphCacheKey,
        entry: CachedCellGlyph,
    ) -> CachedCellGlyph {
        self.misses += 1;
        self.entries.insert(key, entry);
        entry
    }

    /// Returns a cached glyph resolution in O(1), or computes and caches it once via `resolve`.
    pub fn resolve_or_cache(
        &mut self,
        key: GlyphCacheKey,
        resolve: impl FnOnce(&GlyphCacheKey) -> CachedCellGlyph,
    ) -> CachedCellGlyph {
        if let Some(&cached) = self.entries.get(&key) {
            match cached {
                CachedCellGlyph::Resolved {
                    is_fallback: false, ..
                } => self.primary_hits += 1,
                CachedCellGlyph::Resolved {
                    is_fallback: true, ..
                } => self.fallback_hits += 1,
                CachedCellGlyph::Notdef => self.notdef_hits += 1,
            }
            return cached;
        }
        self.misses += 1;
        let resolved = resolve(&key);
        self.entries.insert(key, resolved);
        resolved
    }

    /// Clears all cached entries and resets hit/miss counters.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.primary_hits = 0;
        self.fallback_hits = 0;
        self.notdef_hits = 0;
        self.misses = 0;
    }

    /// Returns the number of cached glyph keys.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no entries are cached.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the number of primary cache hits.
    pub const fn primary_hits(&self) -> u64 {
        self.primary_hits
    }

    /// Returns the number of fallback cache hits.
    pub const fn fallback_hits(&self) -> u64 {
        self.fallback_hits
    }

    /// Returns the number of cached `.notdef` negative hits.
    pub const fn notdef_hits(&self) -> u64 {
        self.notdef_hits
    }

    /// Returns the number of cache misses that invoked the resolver.
    pub const fn misses(&self) -> u64 {
        self.misses
    }
}

/// Secondary glyph instance for multi-codepoint / combining-mark overflow clusters.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct OverflowGlyph {
    /// Target row slot in the grid's row-indirection table.
    pub row_slot: u16,
    /// Logical column index.
    pub col: u16,
    /// Atlas texel rectangle `[x, y, w, h]`.
    pub glyph_rect: [u16; 4],
    /// Bearing offset in device pixels `[dx, dy]`.
    pub glyph_offset: [i16; 2],
    /// Foreground RGBA color.
    pub fg_rgba: [u8; 4],
    /// Packed flags (`atlas_page` 8 bits, `polychrome` 1 bit, etc.).
    pub flags: u32,
    /// Padding keeping alignment at 4 bytes with zero uninitialized padding.
    pub reserved: u32,
}

/// Row-indirected retained terminal grid holding GPU-ready cell instances,
/// dirty-row bitsets, overflow glyph clusters, overlay decorations, and an O(1) glyph cache.
#[derive(Debug)]
pub struct RetainedGrid {
    id: GridId,
    rows: usize,
    cols: usize,
    cell_size: Size<Pixels>,
    row_slots: Vec<u32>,
    row_tokens: Vec<Option<u64>>,
    slot_tokens: Vec<Option<u64>>,
    slot_generations: Vec<u64>,
    generation_counter: u64,
    dirty_rows: Vec<u64>,
    cells: Vec<GridCellInstance>,
    overflow_by_slot: Vec<Vec<OverflowGlyph>>,
    decorations: Vec<GridDecorationInstance>,
    glyph_cache: CellGlyphCache,
    cached_row_slots: Mutex<Option<Arc<[u32]>>>,
    cached_cells: Mutex<Option<Arc<[GridCellInstance]>>>,
    cached_slot_generations: Mutex<Option<Arc<[u64]>>>,
    cached_overflow_glyphs: Mutex<Option<Arc<[OverflowGlyph]>>>,
    cached_decorations: Mutex<Option<Arc<[GridDecorationInstance]>>>,
}

fn empty_arc_u32() -> Arc<[u32]> {
    static EMPTY: std::sync::OnceLock<Arc<[u32]>> = std::sync::OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

fn empty_arc_cells() -> Arc<[GridCellInstance]> {
    static EMPTY: std::sync::OnceLock<Arc<[GridCellInstance]>> = std::sync::OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

fn empty_arc_u64() -> Arc<[u64]> {
    static EMPTY: std::sync::OnceLock<Arc<[u64]>> = std::sync::OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

fn empty_arc_overflow() -> Arc<[OverflowGlyph]> {
    static EMPTY: std::sync::OnceLock<Arc<[OverflowGlyph]>> = std::sync::OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

fn empty_arc_decorations() -> Arc<[GridDecorationInstance]> {
    static EMPTY: std::sync::OnceLock<Arc<[GridDecorationInstance]>> = std::sync::OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

impl RetainedGrid {
    /// Creates a new [`RetainedGrid`] with `rows` rows and `cols` columns.
    pub fn new(rows: usize, cols: usize) -> Self {
        let id = GRID_ALLOCATOR.lock().alloc();
        LIVE_GRIDS
            .lock()
            .get_or_insert_with(FxHashSet::default)
            .insert(id);
        Self::with_id(id, rows, cols)
    }

    /// Creates an ephemeral [`RetainedGrid`] with [`GridId::INVALID`] that never allocates
    /// a persistent GPU buffer or registers with the global grid retirement list.
    pub fn new_ephemeral(rows: usize, cols: usize) -> Self {
        Self::with_id(GridId::INVALID, rows, cols)
    }

    fn with_id(id: GridId, rows: usize, cols: usize) -> Self {
        let mut grid = Self {
            id,
            rows: 0,
            cols: 0,
            cell_size: size(px(8.0), px(16.0)),
            row_slots: Vec::new(),
            row_tokens: Vec::new(),
            slot_tokens: Vec::new(),
            slot_generations: Vec::new(),
            generation_counter: 1,
            dirty_rows: Vec::new(),
            cells: Vec::new(),
            overflow_by_slot: Vec::new(),
            decorations: Vec::new(),
            glyph_cache: CellGlyphCache::new(),
            cached_row_slots: Mutex::new(None),
            cached_cells: Mutex::new(None),
            cached_slot_generations: Mutex::new(None),
            cached_overflow_glyphs: Mutex::new(None),
            cached_decorations: Mutex::new(None),
        };
        grid.resize(rows, cols);
        grid
    }

    fn next_generation(&mut self) -> u64 {
        let generation = self.generation_counter;
        self.generation_counter = self.generation_counter.wrapping_add(1).max(1);
        generation
    }

    /// Resizes the grid to `rows x cols`, resetting row indirection and clearing dirty flags.
    pub fn resize(&mut self, rows: usize, cols: usize) {
        let Some(total_cells) = rows.checked_mul(cols) else {
            return;
        };
        let generation = self.next_generation();
        self.rows = rows;
        self.cols = cols;
        self.row_slots = (0..rows).map(|r| r as u32).collect();
        self.row_tokens = vec![None; rows];
        self.slot_tokens = vec![None; rows];
        self.slot_generations = vec![generation; rows];
        self.dirty_rows = vec![0_u64; rows.div_ceil(64)];
        self.cells = vec![GridCellInstance::default(); total_cells];
        for r in 0..rows {
            for c in 0..cols {
                if let Some(cell) = self.cells.get_mut(r * cols + c) {
                    cell.col = c as u16;
                    cell.row_slot = r as u16;
                }
            }
        }
        self.overflow_by_slot = vec![Vec::new(); rows];
        self.decorations.clear();
        *self.cached_row_slots.get_mut() = None;
        *self.cached_cells.get_mut() = None;
        *self.cached_slot_generations.get_mut() = None;
        *self.cached_overflow_glyphs.get_mut() = None;
        *self.cached_decorations.get_mut() = None;
    }

    /// Returns the grid's 64-bit generational [`GridId`].
    pub const fn id(&self) -> GridId {
        self.id
    }

    /// Returns the row count.
    pub const fn rows(&self) -> usize {
        self.rows
    }

    /// Returns the column count.
    pub const fn cols(&self) -> usize {
        self.cols
    }

    /// Returns the logical cell size used to compute [`Self::pixel_bounds`].
    pub const fn cell_size(&self) -> Size<Pixels> {
        self.cell_size
    }

    /// Updates the logical cell size used to compute [`Self::pixel_bounds`].
    pub fn set_cell_size(&mut self, cell_size: Size<Pixels>) {
        self.cell_size = cell_size;
    }

    /// Computes logical pixel bounds starting at `origin`.
    pub fn pixel_bounds(&self, origin: Point<Pixels>) -> Bounds<Pixels> {
        Bounds::new(
            origin,
            size(
                px((self.cols as f32) * self.cell_size.width.0.max(0.0)),
                px((self.rows as f32) * self.cell_size.height.0.max(0.0)),
            ),
        )
    }

    /// Updates logical `row` with `token` and `row_cells`, marking that row dirty.
    ///
    /// Preserves `overflow_by_slot` for the row's physical slot so callers that push overflow
    /// clusters before committing cell instances keep them; callers rewriting a row should call
    /// [`Self::clear_overflow_row`] first.
    ///
    /// Out-of-bounds `row` values or zero-sized grids are safely ignored without setting dirty bits.
    pub fn set_row(&mut self, row: usize, token: u64, row_cells: &[GridCellInstance]) {
        if row >= self.rows || self.cols == 0 {
            return;
        }
        let Some(&slot_u32) = self.row_slots.get(row) else {
            return;
        };
        let slot = slot_u32 as usize;
        let Some(base) = slot.checked_mul(self.cols) else {
            return;
        };
        let Some(row_slice) = self.cells.get_mut(base..base + self.cols) else {
            return;
        };

        let copy_len = row_cells.len().min(self.cols);
        for (col_idx, dst) in row_slice.iter_mut().enumerate() {
            let mut instance = if col_idx < copy_len {
                row_cells[col_idx]
            } else {
                GridCellInstance::default()
            };
            instance.col = col_idx as u16;
            instance.row_slot = slot_u32 as u16;
            *dst = instance;
        }

        let generation = self.next_generation();
        if let Some(tok_slot) = self.row_tokens.get_mut(row) {
            *tok_slot = Some(token);
        }
        if let Some(tok_slot) = self.slot_tokens.get_mut(slot) {
            *tok_slot = Some(token);
        }
        if let Some(gen_slot) = self.slot_generations.get_mut(slot) {
            *gen_slot = generation;
        }
        *self.cached_cells.get_mut() = None;
        *self.cached_slot_generations.get_mut() = None;
        self.mark_row_dirty(row);
    }

    /// Reconciles `new_tokens` against cached GPU row slots in O(rows) without copying cells
    /// for any preserved token. Returns the logical row indices whose slots need upload.
    pub fn sync_row_tokens(&mut self, new_tokens: &[u64]) -> Vec<usize> {
        if self.rows == 0 {
            return Vec::new();
        }

        // O(N) stationary fast path: when all rows keep their exact tokens in place,
        // skip all temporary Vec/FxHashMap allocations and preserve existing row_slots.
        if new_tokens.len() >= self.rows
            && self
                .row_tokens
                .iter()
                .zip(new_tokens.iter())
                .all(|(&existing, &incoming)| existing == Some(incoming))
        {
            let mut dirty_indices = Vec::new();
            for row in 0..self.rows {
                if self.is_row_dirty(row) {
                    dirty_indices.push(row);
                }
            }
            return dirty_indices;
        }

        let mut prev_slot_dirty = vec![false; self.rows];
        for (old_row, &slot) in self.row_slots.iter().enumerate() {
            if self.is_row_dirty(old_row)
                && let Some(entry) = prev_slot_dirty.get_mut(slot as usize)
            {
                *entry = true;
            }
        }
        self.clear_dirty();

        let n = self.rows.min(new_tokens.len());
        let mut slot_used = vec![false; self.rows];
        let mut next_row_slots = vec![u32::MAX; self.rows];

        // Pass 1: preserve stationary rows whose token stayed in place.
        for row in 0..n {
            if self.row_tokens.get(row).copied().flatten() == Some(new_tokens[row])
                && let Some(&slot) = self.row_slots.get(row)
                && let Some(used) = slot_used.get_mut(slot as usize)
                && !*used
            {
                *used = true;
                next_row_slots[row] = slot;
            }
        }

        // Pass 2: match moved/scrolled rows using an intrusive bucket list over existing slots.
        let mut head: FxHashMap<u64, u32> =
            FxHashMap::with_capacity_and_hasher(self.rows, Default::default());
        let mut next_in_bucket = vec![u32::MAX; self.rows];
        for slot in 0..self.rows {
            if slot_used[slot] {
                continue;
            }
            if let Some(Some(tok)) = self.slot_tokens.get(slot).copied() {
                let prev = head.insert(tok, slot as u32).unwrap_or(u32::MAX);
                next_in_bucket[slot] = prev;
            }
        }

        for row in 0..n {
            if next_row_slots[row] != u32::MAX {
                continue;
            }
            let target_tok = new_tokens[row];
            if let Some(&slot) = head.get(&target_tok)
                && slot != u32::MAX
            {
                let next_slot = next_in_bucket[slot as usize];
                if next_slot == u32::MAX {
                    head.remove(&target_tok);
                } else {
                    head.insert(target_tok, next_slot);
                }
                if let Some(used) = slot_used.get_mut(slot as usize) {
                    *used = true;
                }
                next_row_slots[row] = slot;
            }
        }

        // Pass 3: assign unused slots to unmatched/new rows and mark dirty for both newly
        // assigned slots and any preserved slot that was already dirty before sync.
        let mut free_slots: Vec<u32> = (0..self.rows)
            .filter(|&s| !slot_used[s])
            .map(|s| s as u32)
            .collect();
        let mut dirty_indices = Vec::new();
        for (row, next_slot) in next_row_slots.iter_mut().enumerate().take(self.rows) {
            let mut is_dirty = false;
            if *next_slot == u32::MAX {
                if let Some(free_slot) = free_slots.pop() {
                    *next_slot = free_slot;
                    let new_tok = new_tokens.get(row).copied();
                    if let Some(slot_tok) = self.slot_tokens.get_mut(free_slot as usize) {
                        *slot_tok = new_tok;
                    }
                    if let Some(overflow) = self.overflow_by_slot.get_mut(free_slot as usize) {
                        overflow.clear();
                    }
                    if new_tok.is_none() {
                        self.clear_slot_cells(free_slot);
                    }
                    is_dirty = true;
                }
            } else if prev_slot_dirty
                .get(*next_slot as usize)
                .is_some_and(|&dirty| dirty)
            {
                is_dirty = true;
            }
            if is_dirty {
                self.mark_row_dirty(row);
                dirty_indices.push(row);
            }
            if let Some(row_tok) = self.row_tokens.get_mut(row) {
                *row_tok = new_tokens.get(row).copied();
            }
        }

        self.row_slots = next_row_slots;
        *self.cached_row_slots.get_mut() = None;
        *self.cached_overflow_glyphs.get_mut() = None;
        dirty_indices
    }

    /// Scrolls the grid up by `lines` rows via O(rows) row-slot rotation with zero cell copies
    /// for preserved rows. Newly exposed bottom rows are cleared of tokens/overflow/cells and marked dirty.
    pub fn scroll_up(&mut self, lines: usize) {
        if self.rows == 0 || lines == 0 {
            return;
        }
        let shift = lines.min(self.rows);

        // Snapshot dirty flags for preserved rows so logical dirty state rotates alongside slots.
        let mut prev_dirty = Vec::with_capacity(self.rows);
        for r in 0..self.rows {
            prev_dirty.push(self.is_row_dirty(r));
        }

        self.row_slots.rotate_left(shift);
        self.row_tokens.rotate_left(shift);
        self.clear_dirty();

        let preserved = self.rows - shift;
        for (r, was_dirty) in prev_dirty[shift..].iter().copied().enumerate() {
            if was_dirty {
                self.mark_row_dirty(r);
            }
        }

        for r in preserved..self.rows {
            if let Some(tok) = self.row_tokens.get_mut(r) {
                *tok = None;
            }
            if let Some(&slot) = self.row_slots.get(r) {
                let slot_usize = slot as usize;
                if let Some(stok) = self.slot_tokens.get_mut(slot_usize) {
                    *stok = None;
                }
                if let Some(overflow) = self.overflow_by_slot.get_mut(slot_usize) {
                    overflow.clear();
                }
                self.clear_slot_cells(slot);
            }
            self.mark_row_dirty(r);
        }
        *self.cached_row_slots.get_mut() = None;
        *self.cached_overflow_glyphs.get_mut() = None;
    }

    fn clear_slot_cells(&mut self, slot: u32) {
        let slot_usize = slot as usize;
        if let Some(base) = slot_usize.checked_mul(self.cols)
            && let Some(row_slice) = self.cells.get_mut(base..base + self.cols)
        {
            for (col_idx, cell) in row_slice.iter_mut().enumerate() {
                *cell = GridCellInstance {
                    col: col_idx as u16,
                    row_slot: slot as u16,
                    ..GridCellInstance::default()
                };
            }
            let generation = self.next_generation();
            if let Some(gen_slot) = self.slot_generations.get_mut(slot_usize) {
                *gen_slot = generation;
            }
            *self.cached_cells.get_mut() = None;
            *self.cached_slot_generations.get_mut() = None;
        }
    }

    fn mark_row_dirty(&mut self, row: usize) {
        let word = row / 64;
        let bit = row % 64;
        if let Some(entry) = self.dirty_rows.get_mut(word) {
            *entry |= 1_u64 << bit;
        }
    }

    /// Returns `true` if logical `row` is marked dirty (out-of-bounds returns `false`).
    pub fn is_row_dirty(&self, row: usize) -> bool {
        if row >= self.rows {
            return false;
        }
        let word = row / 64;
        let bit = row % 64;
        self.dirty_rows
            .get(word)
            .is_some_and(|entry| (*entry & (1_u64 << bit)) != 0)
    }

    /// Returns all currently dirty logical row indices in ascending order.
    pub fn dirty_row_indices(&self) -> Vec<usize> {
        let mut indices = Vec::new();
        for (word_idx, &word) in self.dirty_rows.iter().enumerate() {
            let mut rem = word;
            while rem != 0 {
                let tz = rem.trailing_zeros() as usize;
                let row = word_idx * 64 + tz;
                if row < self.rows {
                    indices.push(row);
                }
                rem &= rem - 1;
            }
        }
        indices
    }

    /// Returns the number of dirty rows.
    pub fn dirty_row_count(&self) -> usize {
        self.dirty_rows
            .iter()
            .map(|w| w.count_ones() as usize)
            .sum()
    }

    /// Clears all dirty-row bits.
    pub fn clear_dirty(&mut self) {
        self.dirty_rows.fill(0);
    }

    /// Returns the row-indirection table mapping logical row -> GPU slot index.
    pub fn row_slots(&self) -> &[u32] {
        &self.row_slots
    }

    /// Returns a shared immutable snapshot of [`Self::row_slots`], caching across unchanged frames.
    pub fn row_slots_arc(&self) -> Arc<[u32]> {
        if self.row_slots.is_empty() {
            return empty_arc_u32();
        }
        {
            let guard = self.cached_row_slots.lock();
            if let Some(arc) = guard.as_ref() {
                return Arc::clone(arc);
            }
        }
        let arc: Arc<[u32]> = Arc::from(self.row_slots.as_slice());
        *self.cached_row_slots.lock() = Some(Arc::clone(&arc));
        arc
    }

    /// Returns the monotonic per-slot write generations indexed by GPU slot (`0..rows`).
    pub fn slot_generations(&self) -> &[u64] {
        &self.slot_generations
    }

    /// Returns a shared immutable snapshot of [`Self::slot_generations`], caching across unchanged frames.
    pub fn slot_generations_arc(&self) -> Arc<[u64]> {
        if self.slot_generations.is_empty() {
            return empty_arc_u64();
        }
        {
            let guard = self.cached_slot_generations.lock();
            if let Some(arc) = guard.as_ref() {
                return Arc::clone(arc);
            }
        }
        let arc: Arc<[u64]> = Arc::from(self.slot_generations.as_slice());
        *self.cached_slot_generations.lock() = Some(Arc::clone(&arc));
        arc
    }

    /// Returns the flat backing slice of GPU cell instances (`rows * cols`).
    pub fn cells(&self) -> &[GridCellInstance] {
        &self.cells
    }

    /// Returns a shared immutable snapshot of [`Self::cells`], caching across unchanged frames.
    pub fn cells_arc(&self) -> Arc<[GridCellInstance]> {
        if self.cells.is_empty() {
            return empty_arc_cells();
        }
        {
            let guard = self.cached_cells.lock();
            if let Some(arc) = guard.as_ref() {
                return Arc::clone(arc);
            }
        }
        let arc: Arc<[GridCellInstance]> = Arc::from(self.cells.as_slice());
        *self.cached_cells.lock() = Some(Arc::clone(&arc));
        arc
    }

    /// Returns the GPU cell slice for logical `row`, or `&[]` if out of bounds.
    pub fn row_cells(&self, row: usize) -> &[GridCellInstance] {
        let Some(&slot) = self.row_slots.get(row) else {
            return &[];
        };
        let Some(start) = (slot as usize).checked_mul(self.cols) else {
            return &[];
        };
        self.cells.get(start..start + self.cols).unwrap_or(&[])
    }

    /// Appends an overflow glyph cluster entry for logical `row` (no-op if OOB).
    pub fn push_overflow_glyph(&mut self, row: usize, mut glyph: OverflowGlyph) {
        let Some(&slot) = self.row_slots.get(row) else {
            return;
        };
        if let Some(list) = self.overflow_by_slot.get_mut(slot as usize) {
            glyph.row_slot = slot as u16;
            list.push(glyph);
            *self.cached_overflow_glyphs.get_mut() = None;
        }
    }

    /// Clears overflow glyphs associated with logical `row` (no-op if OOB).
    pub fn clear_overflow_row(&mut self, row: usize) {
        let Some(&slot) = self.row_slots.get(row) else {
            return;
        };
        if let Some(list) = self.overflow_by_slot.get_mut(slot as usize)
            && !list.is_empty()
        {
            list.clear();
            *self.cached_overflow_glyphs.get_mut() = None;
        }
    }

    /// Returns overflow glyphs attached to logical `row` (`&[]` if OOB).
    pub fn overflow_for_row(&self, row: usize) -> &[OverflowGlyph] {
        let Some(&slot) = self.row_slots.get(row) else {
            return &[];
        };
        self.overflow_by_slot
            .get(slot as usize)
            .map_or(&[], Vec::as_slice)
    }

    /// Collects all overflow glyphs across all logical rows.
    pub fn overflow_glyphs(&self) -> Vec<OverflowGlyph> {
        let mut all = Vec::new();
        for row in 0..self.rows {
            all.extend_from_slice(self.overflow_for_row(row));
        }
        all
    }

    /// Returns a shared immutable snapshot of [`Self::overflow_glyphs`], caching across unchanged frames.
    pub fn overflow_glyphs_arc(&self) -> Arc<[OverflowGlyph]> {
        if self.overflow_by_slot.iter().all(Vec::is_empty) {
            return empty_arc_overflow();
        }
        {
            let guard = self.cached_overflow_glyphs.lock();
            if let Some(arc) = guard.as_ref() {
                return Arc::clone(arc);
            }
        }
        let all = self.overflow_glyphs();
        let arc: Arc<[OverflowGlyph]> = Arc::from(all);
        *self.cached_overflow_glyphs.lock() = Some(Arc::clone(&arc));
        arc
    }

    /// Appends an overlay decoration instance (underline, strikethrough, cursor).
    pub fn push_decoration(&mut self, decoration: GridDecorationInstance) {
        self.decorations.push(decoration);
        *self.cached_decorations.get_mut() = None;
    }

    /// Clears all overlay decoration instances.
    pub fn clear_decorations(&mut self) {
        if !self.decorations.is_empty() {
            self.decorations.clear();
            *self.cached_decorations.get_mut() = None;
        }
    }

    /// Returns all overlay decoration instances.
    pub fn decorations(&self) -> &[GridDecorationInstance] {
        &self.decorations
    }

    /// Returns a shared immutable snapshot of [`Self::decorations`], caching across unchanged frames.
    pub fn decorations_arc(&self) -> Arc<[GridDecorationInstance]> {
        if self.decorations.is_empty() {
            return empty_arc_decorations();
        }
        {
            let guard = self.cached_decorations.lock();
            if let Some(arc) = guard.as_ref() {
                return Arc::clone(arc);
            }
        }
        let arc: Arc<[GridDecorationInstance]> = Arc::from(self.decorations.as_slice());
        *self.cached_decorations.lock() = Some(Arc::clone(&arc));
        arc
    }

    /// Returns an immutable reference to the grid's O(1) [`CellGlyphCache`].
    pub const fn glyph_cache(&self) -> &CellGlyphCache {
        &self.glyph_cache
    }

    /// Returns a mutable reference to the grid's O(1) [`CellGlyphCache`].
    pub fn glyph_cache_mut(&mut self) -> &mut CellGlyphCache {
        &mut self.glyph_cache
    }
}

impl Drop for RetainedGrid {
    fn drop(&mut self) {
        if self.id.is_valid() {
            if let Some(set) = LIVE_GRIDS.lock().as_mut() {
                set.remove(&self.id);
            }
            GRID_ALLOCATOR.lock().free(self.id);
        }
    }
}

/// CPU/GPU-tracked RGBA8 mutable texture bounded by dimension limits, checked arithmetic,
/// and a shared [`VramBudget`]. Dropping releases its budget reservation.
#[derive(Debug)]
pub struct MutableTexture {
    id: TextureId,
    width: u32,
    height: u32,
    byte_len: usize,
    pixels: Vec<u8>,
    generation: u64,
    budget: VramBudget,
}

impl MutableTexture {
    /// Creates an RGBA8 mutable texture validated against [`MAX_TEXTURE_DIMENSION`] and `budget`.
    pub fn create_rgba(
        budget: &VramBudget,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Result<Self, GpuError> {
        Self::create_rgba_with_max_dim(budget, width, height, MAX_TEXTURE_DIMENSION, pixels)
    }

    /// Creates an RGBA8 mutable texture validated against `device_max_dim.min(MAX_TEXTURE_DIMENSION)`
    /// and `budget`.
    pub fn create_rgba_with_max_dim(
        budget: &VramBudget,
        width: u32,
        height: u32,
        device_max_dim: u32,
        pixels: &[u8],
    ) -> Result<Self, GpuError> {
        let effective_max = device_max_dim.min(MAX_TEXTURE_DIMENSION);
        if width == 0 || height == 0 || width > effective_max || height > effective_max {
            return Err(GpuError::InvalidDimensions {
                width,
                height,
                max: effective_max,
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

        budget
            .try_reserve(expected)
            .map_err(GpuError::VramBudgetExceeded)?;

        let id = alloc_texture_id();
        let pixel_vec = pixels.to_vec();
        let snapshot_arc: Arc<[u8]> = Arc::from(pixel_vec.as_slice());
        register_live_texture_snapshot(
            id,
            MutableTextureSnapshot {
                width,
                height,
                byte_len: expected,
                generation: 1,
                pixels: snapshot_arc,
                dirty_base_generation: 1,
                dirty_rects: Vec::new(),
            },
        );

        Ok(Self {
            id,
            width,
            height,
            byte_len: expected,
            pixels: pixel_vec,
            generation: 1,
            budget: budget.clone(),
        })
    }

    /// Updates a sub-rectangle `[x, y, width, height]` with RGBA8 `pixels`, enforcing checked bounds.
    pub fn update_region(
        &mut self,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Result<(), GpuError> {
        let Some(end_x) = x.checked_add(width) else {
            return Err(GpuError::OutOfBoundsRegion);
        };
        let Some(end_y) = y.checked_add(height) else {
            return Err(GpuError::OutOfBoundsRegion);
        };
        if end_x > self.width || end_y > self.height {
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
        let stride = (self.width as usize) * 4;
        let x_offset = (x as usize) * 4;
        for row in 0..(height as usize) {
            let src_start = row * row_bytes;
            let dst_start = (y as usize + row) * stride + x_offset;
            if let (Some(src), Some(dst)) = (
                pixels.get(src_start..src_start + row_bytes),
                self.pixels.get_mut(dst_start..dst_start + row_bytes),
            ) {
                dst.copy_from_slice(src);
            }
        }
        self.generation += 1;
        let snapshot_arc: Arc<[u8]> = Arc::from(self.pixels.as_slice());
        let dirty_rect = (width > 0 && height > 0).then_some(TextureDirtyRect {
            x,
            y,
            width,
            height,
        });
        update_live_texture_snapshot(self.id, self.generation, snapshot_arc, dirty_rect);
        Ok(())
    }

    /// Returns the generational [`TextureId`] handle.
    pub const fn handle(&self) -> TextureId {
        self.id
    }

    /// Alias for [`Self::handle`].
    pub const fn id(&self) -> TextureId {
        self.id
    }

    /// Returns texture width in texels.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Returns texture height in texels.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Returns total RGBA8 byte size (`width * height * 4`).
    pub const fn byte_len(&self) -> usize {
        self.byte_len
    }

    /// Returns the CPU-side RGBA8 pixel buffer.
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Returns the monotonic mutation counter (starts at `1`, incremented per [`Self::update_region`]).
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns a reference to the shared [`VramBudget`].
    pub const fn budget(&self) -> &VramBudget {
        &self.budget
    }
}

impl Drop for MutableTexture {
    fn drop(&mut self) {
        unregister_live_texture_bytes(self.id);
        self.budget.release(self.byte_len);
        free_texture_id(self.id);
    }
}

/// Logical-space inline texture placement descriptor attached to a retained terminal grid paint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TexturePlacement {
    /// Target mutable texture handle.
    pub texture: TextureId,
    /// Compositing layer relative to grid background and foreground text.
    pub layer: TextureLayer,
    /// Normalized source UV rectangle (clamped to `0.0..=1.0` when submitted to GPU).
    pub source_uv: Bounds<f32>,
    /// Destination bounds in window logical pixels.
    pub dest_bounds: Bounds<Pixels>,
    /// Optional extra clip rectangle in window logical pixels.
    pub clip: Option<Bounds<Pixels>>,
}

fn clamp_unit(v: f32) -> f32 {
    if v.is_nan() || v <= 0.0 {
        0.0
    } else {
        v.min(1.0)
    }
}

fn clamp_uv_axis(raw_origin: f32, raw_size: f32) -> (f32, f32) {
    let raw_extent = if raw_size.is_nan() || raw_size <= 0.0 {
        0.0
    } else {
        raw_size
    };
    let u0 = clamp_unit(raw_origin);
    let u1 = clamp_unit(raw_origin + raw_extent).max(u0);
    (u0, u1 - u0)
}

impl TexturePlacement {
    /// Returns [`Self::source_uv`] clamped to normalized `[0.0, 1.0]` UV bounds.
    pub fn clamped_source_uv(&self) -> Bounds<f32> {
        let (u0, w) = clamp_uv_axis(self.source_uv.origin.x, self.source_uv.size.width);
        let (v0, h) = clamp_uv_axis(self.source_uv.origin.y, self.source_uv.size.height);
        bounds(point(u0, v0), size(w, h))
    }

    /// Scales logical coordinates into a GPU-ready [`TexturePlacementRef`] clipped to `active_mask`.
    pub fn to_ref(
        &self,
        scale_factor: f32,
        active_mask: Bounds<ScaledPixels>,
    ) -> TexturePlacementRef {
        let clip = match self.clip {
            Some(c) => c.scale(scale_factor).intersect(&active_mask),
            None => active_mask,
        };
        TexturePlacementRef {
            texture: self.texture,
            layer: self.layer,
            source_uv: self.clamped_source_uv(),
            dest_bounds: self.dest_bounds.scale(scale_factor),
            clip,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::RetirementRing;
    use proptest::prelude::*;
    use std::num::NonZeroU32;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn make_row(tag: u8, cols: usize) -> Vec<GridCellInstance> {
        (0..cols)
            .map(|c| GridCellInstance {
                col: c as u16,
                row_slot: 0,
                glyph_rect: [u16::from(tag), c as u16, 8, 16],
                glyph_offset: [0, 0],
                fg_rgba: [tag, 255, 255, 255],
                bg_rgba: [0, 0, tag, 255],
                flags: 1,
                reserved: 0,
            })
            .collect()
    }

    #[test]
    fn glyph_cache_caches_primary_fallback_and_notdef_in_o1() {
        let primary = FontId::from_parts(1, NonZeroU32::MIN);
        let fallback = FontId::from_parts(2, NonZeroU32::MIN);
        let mut cache = CellGlyphCache::new();
        let calls = AtomicUsize::new(0);

        let k_primary = GlyphCacheKey::new(primary, 'A', false, false);
        let k_fallback = GlyphCacheKey::new(primary, '🚀', true, false);
        let k_notdef = GlyphCacheKey::new(primary, '\u{10FFFE}', false, true);

        let v1 = cache.resolve_or_cache(k_primary, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            CachedCellGlyph::Resolved {
                font_id: primary,
                glyph_id: GlyphId(65),
                glyph_rect: [0, 0, 8, 16],
                glyph_offset: [0, 0],
                atlas_page: 0,
                polychrome: false,
                is_fallback: false,
            }
        });
        let v2 = cache.resolve_or_cache(k_primary, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            CachedCellGlyph::Notdef
        });
        assert_eq!(v1, v2);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(cache.primary_hits(), 1);

        let f1 = cache.resolve_or_cache(k_fallback, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            CachedCellGlyph::Resolved {
                font_id: fallback,
                glyph_id: GlyphId(900),
                glyph_rect: [8, 0, 16, 16],
                glyph_offset: [0, 0],
                atlas_page: 0,
                polychrome: true,
                is_fallback: true,
            }
        });
        let f2 = cache.resolve_or_cache(k_fallback, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            CachedCellGlyph::Notdef
        });
        assert_eq!(f1, f2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(cache.fallback_hits(), 1);

        let m1 = cache.resolve_or_cache(k_notdef, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            CachedCellGlyph::Notdef
        });
        let m2 = cache.resolve_or_cache(k_notdef, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            CachedCellGlyph::Notdef
        });
        assert_eq!(m1, CachedCellGlyph::Notdef);
        assert_eq!(m2, CachedCellGlyph::Notdef);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(cache.notdef_hits(), 1);
        assert_eq!(cache.misses(), 3);
    }

    #[test]
    fn retained_grid_row_indirection_scroll_and_overflow() {
        let mut grid = RetainedGrid::new(4, 5);
        assert!(grid.id().is_valid());
        assert_eq!(grid.dirty_row_count(), 0);

        grid.set_row(0, 10, &make_row(1, 5));
        grid.set_row(1, 20, &make_row(2, 5));
        grid.set_row(2, 30, &make_row(3, 5));
        grid.set_row(3, 40, &make_row(4, 5));
        assert_eq!(grid.dirty_row_indices(), vec![0, 1, 2, 3]);
        grid.push_overflow_glyph(
            1,
            OverflowGlyph {
                col: 2,
                glyph_rect: [1, 2, 3, 4],
                ..OverflowGlyph::default()
            },
        );
        grid.clear_dirty();

        // Scroll up by 1 line via sync_row_tokens: rows 0..3 reuse slots 1..4 without dirtying.
        let dirty = grid.sync_row_tokens(&[20, 30, 40, 50]);
        assert_eq!(dirty, vec![3]);
        assert!(!grid.is_row_dirty(0));
        assert!(!grid.is_row_dirty(1));
        assert!(!grid.is_row_dirty(2));
        assert!(grid.is_row_dirty(3));
        assert_eq!(grid.row_slots()[0], 1);
        assert_eq!(grid.row_slots()[1], 2);
        assert_eq!(grid.row_slots()[2], 3);
        assert_eq!(grid.row_cells(0)[0].fg_rgba[0], 2);
        assert_eq!(grid.overflow_for_row(0).len(), 1);
        assert_eq!(grid.overflow_for_row(3).len(), 0);

        // Explicit scroll_up rotates row_slots and marks only bottom row dirty.
        grid.clear_dirty();
        grid.scroll_up(1);
        assert_eq!(grid.dirty_row_indices(), vec![3]);
        assert_eq!(grid.row_cells(0)[0].fg_rgba[0], 3);
    }

    #[test]
    fn sync_row_tokens_clears_stale_dirty_bits_and_preserves_dirty_moved_rows() {
        let mut grid = RetainedGrid::new(4, 3);
        grid.set_row(0, 10, &make_row(1, 3));
        grid.set_row(1, 20, &make_row(2, 3));
        grid.set_row(2, 30, &make_row(3, 3));
        grid.set_row(3, 40, &make_row(4, 3));
        grid.clear_dirty();

        // Dirty row 0 (token 10) without clearing dirty, then scroll token 20 into logical row 0.
        grid.set_row(0, 10, &make_row(11, 3));
        assert_eq!(grid.dirty_row_indices(), vec![0]);

        let dirty = grid.sync_row_tokens(&[20, 30, 40, 50]);
        assert_eq!(dirty, vec![3]);
        assert_eq!(grid.dirty_row_indices(), vec![3]);
        assert_eq!(grid.dirty_row_count(), 1);
        assert!(!grid.is_row_dirty(0));

        // Now dirty row 1 (token 30) and scroll it up into logical row 0 without clear_dirty:
        // its dirty bit must move with the GPU slot to row 0 (and NOT stay on row 1).
        grid.clear_dirty();
        grid.set_row(1, 30, &make_row(33, 3));
        assert_eq!(grid.dirty_row_indices(), vec![1]);

        let dirty2 = grid.sync_row_tokens(&[30, 40, 50, 60]);
        assert_eq!(dirty2, vec![0, 3]);
        assert_eq!(grid.dirty_row_indices(), vec![0, 3]);
        assert_eq!(grid.dirty_row_count(), 2);
        assert!(grid.is_row_dirty(0));
        assert!(!grid.is_row_dirty(1));
        assert_eq!(grid.row_cells(0)[0].fg_rgba[0], 33);
    }

    #[test]
    fn scroll_up_clears_recycled_slot_cells_on_newly_exposed_rows() {
        let mut grid = RetainedGrid::new(3, 4);
        grid.set_row(0, 10, &make_row(99, 4));
        grid.set_row(1, 20, &make_row(2, 4));
        grid.set_row(2, 30, &make_row(3, 4));
        grid.clear_dirty();

        grid.scroll_up(1);
        assert_eq!(grid.dirty_row_indices(), vec![2]);
        let expected_slot = grid.row_slots()[2] as u16;
        for (col_idx, cell) in grid.row_cells(2).iter().enumerate() {
            assert_eq!(cell.col, col_idx as u16);
            assert_eq!(cell.row_slot, expected_slot);
            assert_eq!(cell.glyph_rect, [0, 0, 0, 0]);
            assert_eq!(cell.fg_rgba, [0, 0, 0, 0]);
            assert_eq!(cell.bg_rgba, [0, 0, 0, 0]);
            assert_eq!(cell.flags, 0);
        }
    }

    #[test]
    fn sync_row_tokens_clears_stale_cells_on_trailing_unmatched_rows() {
        let mut grid = RetainedGrid::new(4, 3);
        grid.set_row(0, 10, &make_row(1, 3));
        grid.set_row(1, 20, &make_row(2, 3));
        grid.set_row(2, 30, &make_row(3, 3));
        grid.set_row(3, 40, &make_row(4, 3));
        grid.push_overflow_glyph(
            0,
            OverflowGlyph {
                col: 1,
                glyph_rect: [2, 3, 4, 5],
                ..OverflowGlyph::default()
            },
        );
        grid.push_overflow_glyph(
            3,
            OverflowGlyph {
                col: 2,
                glyph_rect: [6, 7, 8, 9],
                ..OverflowGlyph::default()
            },
        );
        grid.clear_dirty();

        // Sync with fewer tokens than rows: rows 2 and 3 become unmatched `None` rows and
        // must clear stale cell instances & overflow from previous occupants.
        let dirty = grid.sync_row_tokens(&[20, 30]);
        assert_eq!(dirty, vec![2, 3]);
        assert_eq!(grid.dirty_row_indices(), vec![2, 3]);
        assert_eq!(grid.row_cells(0)[0].fg_rgba[0], 2);
        assert_eq!(grid.row_cells(1)[0].fg_rgba[0], 3);

        for row in 2..4 {
            assert!(grid.overflow_for_row(row).is_empty());
            let expected_slot = grid.row_slots()[row] as u16;
            for (col_idx, cell) in grid.row_cells(row).iter().enumerate() {
                assert_eq!(cell.col, col_idx as u16);
                assert_eq!(cell.row_slot, expected_slot);
                assert_eq!(cell.glyph_rect, [0, 0, 0, 0]);
                assert_eq!(cell.glyph_offset, [0, 0]);
                assert_eq!(cell.fg_rgba, [0, 0, 0, 0]);
                assert_eq!(cell.bg_rgba, [0, 0, 0, 0]);
                assert_eq!(cell.flags, 0);
                assert_eq!(cell.reserved, 0);
            }
        }

        // Sync with empty slice clears all rows.
        grid.clear_dirty();
        let dirty_all = grid.sync_row_tokens(&[]);
        assert_eq!(dirty_all, vec![0, 1, 2, 3]);
        for row in 0..4 {
            assert!(grid.overflow_for_row(row).is_empty());
            for cell in grid.row_cells(row) {
                assert_eq!(cell.fg_rgba, [0, 0, 0, 0]);
                assert_eq!(cell.bg_rgba, [0, 0, 0, 0]);
                assert_eq!(cell.glyph_rect, [0, 0, 0, 0]);
            }
        }
    }

    #[test]
    fn mutable_texture_validation_and_retirement_drop() {
        let budget = VramBudget::new(128);
        assert!(MutableTexture::create_rgba(&budget, 0, 4, &[]).is_err());
        assert!(MutableTexture::create_rgba(&budget, 4, 0, &[]).is_err());
        assert!(MutableTexture::create_rgba_with_max_dim(&budget, 32, 1, 16, &[0; 128]).is_err());
        assert!(MutableTexture::create_rgba(&budget, u32::MAX, 2, &[]).is_err());
        assert!(MutableTexture::create_rgba(&budget, 4, 4, &[0; 12]).is_err());
        assert_eq!(budget.used_bytes(), 0);

        let mut tex = MutableTexture::create_rgba(&budget, 4, 4, &[1; 64]).expect("create 4x4");
        assert_eq!(budget.used_bytes(), 64);
        assert_eq!(live_bytes_for_handle(tex.handle()), Some(64));

        // Out-of-bounds and overflow region checks.
        assert!(tex.update_region(3, 0, 2, 1, &[2; 8]).is_err());
        assert!(tex.update_region(u32::MAX, 0, 1, 1, &[2; 4]).is_err());
        assert!(tex.update_region(0, 0, 2, 2, &[2; 8]).is_err());

        tex.update_region(1, 1, 2, 2, &[9; 16])
            .expect("valid patch");
        assert_eq!(tex.generation(), 2);
        assert_eq!(tex.pixels()[(4 + 1) * 4], 9);

        let handle = tex.handle();
        let mut ring = RetirementRing::new();
        ring.retire(5, tex);
        assert_eq!(budget.used_bytes(), 64);
        assert_eq!(ring.reclaim(4, drop), 0);
        assert_eq!(budget.used_bytes(), 64);
        assert_eq!(ring.reclaim(5, drop), 1);
        assert_eq!(budget.used_bytes(), 0);
        assert_eq!(live_bytes_for_handle(handle), None);
    }

    #[test]
    fn mutable_texture_dirty_subrects_coalesce_and_fallback_on_overflow() {
        let budget = VramBudget::new(64 * 1024);
        let mut tex = MutableTexture::create_rgba(&budget, 32, 32, &[0_u8; 32 * 32 * 4])
            .expect("create 32x32");

        // Initial sync (synced_generation = 0) requires full texture upload (dirty_rects = None).
        let snap0 = snapshot_mutable_texture_if_stale(tex.handle(), 0).expect("initial snap");
        assert_eq!(snap0.generation, 1);
        assert!(snap0.dirty_rects.is_none());

        // No change at synced_generation = 1 -> None.
        assert!(snapshot_mutable_texture_if_stale(tex.handle(), 1).is_none());

        // Two overlapping/adjacent sub-rect updates coalesce into one bounding rect.
        tex.update_region(2, 4, 4, 4, &[1_u8; 4 * 4 * 4])
            .expect("patch 1");
        tex.update_region(4, 4, 4, 4, &[2_u8; 4 * 4 * 4])
            .expect("patch 2");
        let snap1 = snapshot_mutable_texture_if_stale(tex.handle(), 1).expect("delta snap");
        assert_eq!(snap1.generation, 3);
        assert_eq!(
            snap1.dirty_rects,
            Some(vec![TextureDirtyRect {
                x: 2,
                y: 4,
                width: 6,
                height: 4,
            }])
        );

        // Disjoint sub-rect stays separate.
        tex.update_region(20, 20, 2, 2, &[3_u8; 2 * 2 * 4])
            .expect("patch 3");
        let snap2 = snapshot_mutable_texture_if_stale(tex.handle(), 3).expect("disjoint snap");
        assert_eq!(
            snap2.dirty_rects,
            Some(vec![TextureDirtyRect {
                x: 20,
                y: 20,
                width: 2,
                height: 2,
            }])
        );

        // Overflowing MAX_TEXTURE_DIRTY_RECTS falls back to full texture upload (None).
        let synced = snap2.generation;
        for i in 0..=MAX_TEXTURE_DIRTY_RECTS {
            let x = (i as u32 * 2) % 30;
            tex.update_region(x, 0, 1, 1, &[4_u8; 4])
                .expect("overflow patch");
        }
        let snap_overflow =
            snapshot_mutable_texture_if_stale(tex.handle(), synced).expect("overflow snap");
        assert!(snap_overflow.dirty_rects.is_none());
    }

    fn placement_with_uv(source_uv: Bounds<f32>) -> TexturePlacement {
        TexturePlacement {
            texture: TextureId::INVALID,
            layer: TextureLayer::BelowText,
            source_uv,
            dest_bounds: bounds(point(px(10.0), px(20.0)), size(px(30.0), px(40.0))),
            clip: None,
        }
    }

    #[test]
    fn texture_placement_clamps_source_uv() {
        let clamped =
            placement_with_uv(bounds(point(-0.5, 0.25), size(2.0, 1.5))).clamped_source_uv();
        assert_eq!(clamped.origin.x, 0.0);
        assert_eq!(clamped.origin.y, 0.25);
        assert_eq!(clamped.size.width, 1.0);
        assert!((clamped.size.height - 0.75).abs() < 1e-6);
    }

    #[test]
    fn texture_placement_clamps_partial_and_completely_negative_uv() {
        // Partial negative origin intersects with [0.0, 1.0]^2 rather than shifting right.
        let partial_x =
            placement_with_uv(bounds(point(-0.5, 0.0), size(0.75, 1.0))).clamped_source_uv();
        assert_eq!(partial_x.origin.x, 0.0);
        assert_eq!(partial_x.origin.y, 0.0);
        assert!((partial_x.size.width - 0.25).abs() < 1e-6);
        assert_eq!(partial_x.size.height, 1.0);

        let partial_xy =
            placement_with_uv(bounds(point(-0.25, -0.5), size(0.5, 0.75))).clamped_source_uv();
        assert_eq!(partial_xy.origin, point(0.0, 0.0));
        assert!((partial_xy.size.width - 0.25).abs() < 1e-6);
        assert!((partial_xy.size.height - 0.25).abs() < 1e-6);

        // Completely negative interval yields an empty 0x0 rect at (0.0, 0.0).
        let offscreen =
            placement_with_uv(bounds(point(-2.0, -2.0), size(1.0, 1.0))).clamped_source_uv();
        assert_eq!(offscreen.origin, point(0.0, 0.0));
        assert_eq!(offscreen.size, size(0.0, 0.0));

        // Interval touching 0.0 from the left also yields 0x0.
        let touching =
            placement_with_uv(bounds(point(-1.0, -0.5), size(1.0, 0.5))).clamped_source_uv();
        assert_eq!(touching.origin, point(0.0, 0.0));
        assert_eq!(touching.size, size(0.0, 0.0));
    }

    #[test]
    fn texture_placement_clamps_overflow_negative_zero_and_non_finite_uv() {
        // > 1.0 partial overflow and origin >= 1.0 offscreen.
        let overflow =
            placement_with_uv(bounds(point(0.75, 1.0), size(0.5, 0.5))).clamped_source_uv();
        assert_eq!(overflow.origin, point(0.75, 1.0));
        assert!((overflow.size.width - 0.25).abs() < 1e-6);
        assert_eq!(overflow.size.height, 0.0);

        let offscreen_pos =
            placement_with_uv(bounds(point(1.5, 2.0), size(0.5, 0.5))).clamped_source_uv();
        assert_eq!(offscreen_pos.origin, point(1.0, 1.0));
        assert_eq!(offscreen_pos.size, size(0.0, 0.0));

        // Negative and zero sizes.
        let neg_size =
            placement_with_uv(bounds(point(0.25, -0.5), size(-0.5, 0.0))).clamped_source_uv();
        assert_eq!(neg_size.origin, point(0.25, 0.0));
        assert_eq!(neg_size.size, size(0.0, 0.0));

        // NaN, -inf, +inf, and -inf + +inf.
        let cases = [
            (
                bounds(point(f32::NAN, 0.5), size(0.5, f32::NAN)),
                bounds(point(0.0, 0.5), size(0.0, 0.0)),
            ),
            (
                bounds(point(-f32::INFINITY, 0.25), size(10.0, f32::INFINITY)),
                bounds(point(0.0, 0.25), size(0.0, 0.75)),
            ),
            (
                bounds(
                    point(-f32::INFINITY, -0.5),
                    size(f32::INFINITY, f32::INFINITY),
                ),
                bounds(point(0.0, 0.0), size(0.0, 1.0)),
            ),
            (
                bounds(point(f32::INFINITY, 0.5), size(1.0, -f32::INFINITY)),
                bounds(point(1.0, 0.5), size(0.0, 0.0)),
            ),
        ];
        for (input, expected) in cases {
            let clamped = placement_with_uv(input).clamped_source_uv();
            assert!(!clamped.origin.x.is_nan());
            assert!(!clamped.origin.y.is_nan());
            assert!(!clamped.size.width.is_nan());
            assert!(!clamped.size.height.is_nan());
            assert!(clamped.size.width >= 0.0);
            assert!(clamped.size.height >= 0.0);
            assert_eq!(clamped, expected);
        }
    }

    proptest! {
        #[test]
        fn prop_sync_row_tokens_preserves_cells_and_bounds_dirty(
            tokens_a in proptest::collection::vec(0_u64..32, 1..20),
            tokens_b in proptest::collection::vec(0_u64..32, 1..20),
        ) {
            let rows = tokens_a.len().max(tokens_b.len());
            let cols = 4_usize;
            let mut grid = RetainedGrid::new(rows, cols);
            for (r, &tok) in tokens_a.iter().enumerate() {
                grid.set_row(r, tok, &make_row((tok & 0xff) as u8, cols));
            }
            grid.clear_dirty();

            let dirty = grid.sync_row_tokens(&tokens_b);
            prop_assert_eq!(dirty.len(), grid.dirty_row_count());
            for (r, &tok) in tokens_b.iter().enumerate() {
                if !grid.is_row_dirty(r) {
                    prop_assert_eq!(grid.row_cells(r)[0].fg_rgba[0], (tok & 0xff) as u8);
                }
            }
        }

        #[test]
        fn prop_mutable_texture_update_rejects_any_oob_or_mismatch(
            w in 1_u32..32,
            h in 1_u32..32,
            x in 0_u32..40,
            y in 0_u32..40,
            rw in 0_u32..40,
            rh in 0_u32..40,
        ) {
            let budget = VramBudget::new(64 * 1024);
            let buf = vec![0_u8; (w as usize) * (h as usize) * 4];
            let mut tex = MutableTexture::create_rgba(&budget, w, h, &buf).unwrap();
            let patch = vec![1_u8; (rw as usize) * (rh as usize) * 4];
            let res = tex.update_region(x, y, rw, rh, &patch);
            let in_bounds = x.checked_add(rw).is_some_and(|ex| ex <= w)
                && y.checked_add(rh).is_some_and(|ey| ey <= h);
            prop_assert_eq!(res.is_ok(), in_bounds);
        }
    }

    #[test]
    fn retained_grid_arc_snapshots_cache_across_stationary_frames_and_invalidate_selectively() {
        let mut grid = RetainedGrid::new(3, 4);
        grid.set_row(0, 10, &make_row(1, 4));
        grid.set_row(1, 20, &make_row(2, 4));
        grid.set_row(2, 30, &make_row(3, 4));
        grid.push_overflow_glyph(
            0,
            OverflowGlyph {
                col: 1,
                glyph_rect: [1, 2, 3, 4],
                ..OverflowGlyph::default()
            },
        );
        grid.push_decoration(GridDecorationInstance {
            bounds: [0.0, 14.0, 8.0, 2.0],
            color_rgba: [255, 255, 255, 255],
            kind: 1,
        });
        grid.clear_dirty();

        let slots_1 = grid.row_slots_arc();
        let cells_1 = grid.cells_arc();
        let gens_1 = grid.slot_generations_arc();
        let ov_1 = grid.overflow_glyphs_arc();
        let deco_1 = grid.decorations_arc();

        // Stationary sync_row_tokens + repeated *_arc() calls return identical Arc allocations.
        let dirty = grid.sync_row_tokens(&[10, 20, 30]);
        assert!(dirty.is_empty());
        assert!(Arc::ptr_eq(&slots_1, &grid.row_slots_arc()));
        assert!(Arc::ptr_eq(&cells_1, &grid.cells_arc()));
        assert!(Arc::ptr_eq(&gens_1, &grid.slot_generations_arc()));
        assert!(Arc::ptr_eq(&ov_1, &grid.overflow_glyphs_arc()));
        assert!(Arc::ptr_eq(&deco_1, &grid.decorations_arc()));

        // set_row invalidates only cells & slot_generations.
        grid.set_row(1, 21, &make_row(9, 4));
        let cells_2 = grid.cells_arc();
        let gens_2 = grid.slot_generations_arc();
        assert!(!Arc::ptr_eq(&cells_1, &cells_2));
        assert!(!Arc::ptr_eq(&gens_1, &gens_2));
        assert!(Arc::ptr_eq(&slots_1, &grid.row_slots_arc()));
        assert!(Arc::ptr_eq(&ov_1, &grid.overflow_glyphs_arc()));
        assert!(Arc::ptr_eq(&deco_1, &grid.decorations_arc()));

        // Non-stationary sync_row_tokens invalidates row_slots and overflow_glyphs.
        let _ = grid.sync_row_tokens(&[21, 30, 10]);
        let slots_2 = grid.row_slots_arc();
        let ov_2 = grid.overflow_glyphs_arc();
        assert!(!Arc::ptr_eq(&slots_1, &slots_2));
        assert!(!Arc::ptr_eq(&ov_1, &ov_2));
        assert!(Arc::ptr_eq(&cells_2, &grid.cells_arc()));
        assert!(Arc::ptr_eq(&gens_2, &grid.slot_generations_arc()));
        assert!(Arc::ptr_eq(&deco_1, &grid.decorations_arc()));

        // push_decoration / clear_decorations invalidate only decorations.
        grid.clear_decorations();
        let deco_2 = grid.decorations_arc();
        assert!(!Arc::ptr_eq(&deco_1, &deco_2));
        assert!(deco_2.is_empty());
        assert!(Arc::ptr_eq(&slots_2, &grid.row_slots_arc()));
        assert!(Arc::ptr_eq(&cells_2, &grid.cells_arc()));
        assert!(Arc::ptr_eq(&gens_2, &grid.slot_generations_arc()));
        assert!(Arc::ptr_eq(&ov_2, &grid.overflow_glyphs_arc()));

        // Empty overflow/decorations reuse static empty Arc across calls.
        grid.clear_overflow_row(2);
        let ov_empty_a = grid.overflow_glyphs_arc();
        let ov_empty_b = grid.overflow_glyphs_arc();
        assert!(ov_empty_a.is_empty());
        assert!(Arc::ptr_eq(&ov_empty_a, &ov_empty_b));

        // scroll_up invalidates row_slots, cells, slot_generations, overflow_glyphs.
        grid.scroll_up(1);
        assert!(!Arc::ptr_eq(&slots_2, &grid.row_slots_arc()));
        assert!(!Arc::ptr_eq(&cells_2, &grid.cells_arc()));
        assert!(!Arc::ptr_eq(&gens_2, &grid.slot_generations_arc()));
    }
}
