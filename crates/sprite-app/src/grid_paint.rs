//! Painting the grid, one element for the whole pane.
//!
//! Checkpoint 5 drew every cell as its own `div`, positioned at its column's
//! fractional offset. GPUI lays those out through taffy with rounding enabled,
//! and taffy rounds a node's position and its size against different origins:
//! the position in the node's own coordinates, the size against the cumulative
//! absolute position of its ancestors (`round_layout_inner`). When the grid's
//! corner sits at a fractional offset — which it does whenever the leftover
//! from rounding the pane down to whole cells is odd — the two roundings
//! disagree, and a cell here and there is laid out one logical pixel narrower
//! than the gap to its neighbour. What shows is a vertical line of window
//! background between two cells, repeating at whatever period the cell width's
//! fraction gives: every fifth column at the 8.4px cell a 14px JetBrains Mono
//! produces. Rows never showed it, because the line height is a whole number.
//!
//! Nothing about that is fixable from inside the layout: a grid is not a
//! layout problem, and taffy is being asked a question it was never meant to
//! answer 7,000 times a frame. So the grid is painted directly instead. One
//! element covers the pane, and everything inside it is placed in absolute
//! coordinates that no layout pass touches.
//!
//! That leaves the question of where a cell edge falls, which the terminal now
//! answers for itself: the grid is measured in the font's own fractional cell,
//! and every edge it *draws* is rounded to a whole device pixel. Both halves
//! matter.
//!
//! Keeping the cell fractional is what keeps the columns honest. A grid of 109
//! cells 8.4 logical pixels wide is 915.6 wide; rounding the cell to 8 would
//! lose 43 pixels off the right of the pane, and rounding to 9 would overrun it
//! by 65. Only the true width fills what was measured.
//!
//! Rounding what is drawn is what removes the seam, and it has to be done for
//! two different reasons:
//!
//! - A quad's edge is antialiased. Two quads meeting mid-pixel each cover a
//!   fraction of it and, composited one over the other, cover less than all of
//!   it — the window background shows through as a faint line, which is the
//!   original bug arriving by a second route. Snapped, they share one edge and
//!   each covers the pixels on its own side completely.
//! - A glyph is rasterised at one of four subpixel offsets. A column whose
//!   start lands on a different fraction in each of five cells gets a different
//!   rasterisation in each, and a character meant to meet the one beside it —
//!   a rule, a block — joins imperfectly wherever two offsets disagree. Every
//!   cell starting on a whole device pixel gets the same rasterisation of the
//!   same character, so a run of them is continuous.
//!
//! What that costs is half a device pixel of position on each glyph, which is
//! the same trade every terminal makes and is the reason they all draw their
//! grid on whole pixels. What it buys is that no edge in the pane is ever half
//! covered.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use sprite_term::{
    CellStyle, CellText, CursorSnapshot, CursorStyle, RenderSnapshot, Rgb, SnapshotColor,
    UnderlineStyle,
};
use sprite_ui::{
    App, Bounds, CachedCellGlyph, ContentMask, Element, ElementId, Font, FontFeatures, FontId,
    FontStyle, FontWeight, GlobalElementId, GlyphCacheKey, GlyphId, GridCellInstance,
    GridDecorationInstance, InspectorElementId, IntoElement, LayoutId, OverflowGlyph, Pixels,
    Point, Position, RetainedGrid, Rgba, ShapedLine, SharedString, StrikethroughStyle, Style,
    TextRun, Window, fill, outline, point, px, relative, rgb, size,
};

use crate::block_elements::{BlockFill, block_fill, fill_rects};
use crate::box_drawing::{self, BoxGlyph, box_glyph, box_outlines, box_rects};
use crate::grid::PositionedCell;
use crate::grid::{Col, Row, Snapped, column_edge, row_edge};

/// How thick a bar or underline cursor is drawn, as a fraction of a cell.
///
/// A fraction rather than a constant, because a cursor two logical pixels wide
/// is a bold stripe at size 8 and nearly invisible at size 48.
pub(crate) const CURSOR_STROKE: f32 = 0.12;

#[cfg(test)]
thread_local! {
    /// How many cells this thread has asked the text system to shape. Counted
    /// beside the one grid `shape_line` call, so a test can see what a frame
    /// actually cost.
    pub(crate) static SHAPED_CELLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many rows this thread has painted cell by cell rather than
    /// replayed from an earlier frame.
    pub(crate) static PAINTED_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The most distinct shapes a pane's shared pool keeps for reuse.
///
/// A shaped line carries room for thirty-two decoration runs inline, a few
/// kilobytes per line, so one shape is shared by every cell that would shape
/// identically. A screen of ordinary text needs a few hundred; when the pool
/// fills it is emptied and starts again.
///
/// This caps only the pool. Each row also keeps the shape of every glyph cell
/// it painted, which the visible grid bounds rather than this constant: output
/// that gives every cell its own truecolour leaves one shape per glyph cell,
/// tens of megabytes for a 200x60 pane, until those rows change.
const MAX_DISTINCT_SHAPES: usize = 4096;

/// What every cached shape depends on besides the cell itself.
///
/// A change to any of it changes how every glyph is shaped or coloured, so the
/// whole cache goes rather than being checked cell by cell.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ShapeContext {
    pub family: SharedString,
    pub font_size: Pixels,
    pub scale: f32,
    pub default_fg: Rgb,
    pub default_bg: Rgb,
    pub palette: Option<Arc<[Rgb; 256]>>,
}

/// Everything that makes two cells shape to the same line.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ShapeKey {
    text: CellText,
    bold: bool,
    italic: bool,
    /// A hovered link is drawn a pixel larger.
    enlarged: bool,
    /// The drawn colour, bit for bit: the text system bakes it into the line.
    color: [u32; 4],
}

fn color_bits(color: Rgba) -> [u32; 4] {
    [
        color.r.to_bits(),
        color.g.to_bits(),
        color.b.to_bits(),
        color.a.to_bits(),
    ]
}

/// One cell's slot: the colour it was shaped in, and the shape.
type ShapedSlot = Option<(Rgba, Arc<ShapedLine>)>;

/// The shapes of one laid-out row.
#[derive(Default)]
struct ShapedRow {
    /// The row these shapes belong to. The layout cache hands back the same
    /// allocation while a row is unchanged, so a different one means the row
    /// was rebuilt and its shapes start again.
    source: Option<Arc<Vec<PositionedCell>>>,
    cells: Vec<ShapedSlot>,
}

/// Shaped glyphs kept between frames, filled lazily as cells are painted.
///
/// Sits beside the layout cache: rows the layout reuses keep their shapes, and
/// a cell is shaped again only when the colour it is drawn in differs from the
/// one it was shaped in. Shapes themselves are pooled, so a rebuilt row whose
/// cells look as they did before finds them without asking the text system.
#[derive(Default)]
pub(crate) struct ShapeCache {
    context: Option<ShapeContext>,
    rows: Vec<ShapedRow>,
    shapes: HashMap<ShapeKey, Arc<ShapedLine>>,
}

impl ShapeCache {
    /// Starts a frame of `rows` rows drawn under `context`, dropping every
    /// shape if the font, theme or scale changed since the last.
    pub(crate) fn begin_frame(&mut self, context: ShapeContext, rows: usize) {
        if self.context.as_ref() != Some(&context) {
            self.context = Some(context);
            self.rows.clear();
            self.shapes.clear();
        }
        self.rows.truncate(rows);
    }

    /// The shape for cell `column` of row `row`, drawn in `color`, calling
    /// `shape` only when neither the row nor the pool already holds it.
    pub(crate) fn shaped(
        &mut self,
        row: usize,
        cells: &Arc<Vec<PositionedCell>>,
        column: usize,
        color: Rgba,
        shape: impl FnOnce() -> ShapedLine,
    ) -> Arc<ShapedLine> {
        if self.rows.len() <= row {
            self.rows.resize_with(row + 1, ShapedRow::default);
        }
        let slots = &mut self.rows[row];
        if !slots
            .source
            .as_ref()
            .is_some_and(|source| Arc::ptr_eq(source, cells))
        {
            slots.source = Some(Arc::clone(cells));
            slots.cells.clear();
            slots.cells.resize(cells.len(), None);
        }
        if let Some((drawn, line)) = &slots.cells[column]
            && *drawn == color
        {
            return Arc::clone(line);
        }
        let cell = &cells[column];
        let key = ShapeKey {
            text: cell.text.clone(),
            bold: cell.style.bold,
            italic: cell.style.italic,
            enlarged: cell.hovered_link,
            color: color_bits(color),
        };
        let line = match self.shapes.get(&key) {
            Some(line) => Arc::clone(line),
            None => {
                if self.shapes.len() >= MAX_DISTINCT_SHAPES {
                    // Only a shape no visible slot holds can go: one still
                    // drawn would be shaped again on the next frame. Each
                    // slot holds a clone, so the pool's own reference is the
                    // only one left on an unused shape.
                    self.shapes.retain(|_, line| Arc::strong_count(line) > 1);
                    if self.shapes.len() >= MAX_DISTINCT_SHAPES {
                        self.shapes.clear();
                    }
                }
                let line = Arc::new(shape());
                self.shapes.insert(key, Arc::clone(&line));
                line
            }
        };
        slots.cells[column] = Some((color, Arc::clone(&line)));
        line
    }
}

/// What every kept row was painted under, besides the row itself.
///
/// A recorded row holds its primitives where they were drawn, clipped as they
/// were clipped and in the colours they were drawn in. A change to any of this
/// moves or recolours every row, so every row is painted again.
#[derive(Clone, PartialEq)]
struct RowFrame {
    bounds: Bounds<Pixels>,
    mask: ContentMask<Pixels>,
    /// Font, size, scale, default colours and palette.
    shapes: ShapeContext,
    cell_width: Pixels,
    cell_height: Pixels,
    stroke_height: Pixels,
    cursor_color: Option<Rgb>,
    pass: RowPass,
}

/// One row as an earlier frame painted it.
struct KeptRow {
    /// The laid-out row. The layout cache hands back the same allocation
    /// while a row is unchanged — selection and link hover included — so
    /// the same allocation means the same cells. Holding it also keeps the
    /// allocation from being reused for a different row.
    cells: Arc<Vec<PositionedCell>>,
    /// The cursor drawn on this row, which colours the cell under a block.
    cursor: Option<CursorSnapshot>,
    paint: sprite_ui::PaintRecording,
    /// What the row adds over the grid: decorations, and the cursor if it is
    /// here.
    overlay: Overlay,
}

const DECORATION_KIND_STRIKETHROUGH: u32 = 5;
const DECORATION_KIND_BAR_CURSOR: u32 = 6;
const DECORATION_KIND_HOLLOW_CURSOR: u32 = 7;

fn rgba_u8(color: Rgba) -> [u8; 4] {
    [
        (color.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (color.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (color.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        (color.a.clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

const fn pack_cell_flags(atlas_page: u16, col_span: u8, polychrome: bool) -> u32 {
    let span = if col_span == 0 {
        1
    } else if col_span > 3 {
        3
    } else {
        col_span
    };
    ((atlas_page as u32) & 0xFF) | (((span as u32) & 0x3) << 8) | ((polychrome as u32) << 10)
}

const fn underline_decoration_kind(style: UnderlineStyle) -> Option<u32> {
    match style {
        UnderlineStyle::None => None,
        UnderlineStyle::Single => Some(0),
        UnderlineStyle::Double => Some(1),
        UnderlineStyle::Curly => Some(2),
        UnderlineStyle::Dotted => Some(3),
        UnderlineStyle::Dashed => Some(4),
    }
}

fn retained_row_token(cells: &Arc<Vec<PositionedCell>>, cursor: Option<CursorSnapshot>) -> u64 {
    let base = Arc::as_ptr(cells) as usize as u64;
    match cursor {
        Some(c) if c.visible && c.style == CursorStyle::Block => {
            base ^ (u64::from(c.column).wrapping_add(1) << 48) ^ 0x8000_0000_0000_0000
        }
        _ => base,
    }
}

#[derive(Clone, PartialEq)]
struct RetainedContext {
    rows: usize,
    cols: usize,
    cell_width: Pixels,
    cell_height: Pixels,
    stroke_height: Pixels,
    font_family: SharedString,
    font_size: Pixels,
    scale_bits: u32,
    default_fg: Rgb,
    default_bg: Rgb,
    palette: Option<Arc<[Rgb; 256]>>,
    cursor_color: Option<Rgb>,
    pass: RowPass,
}

impl RetainedContext {
    fn from_paint(paint: &GridPaint, rows: usize, cols: usize, scale: f32) -> Self {
        Self {
            rows,
            cols,
            cell_width: paint.cell_width,
            cell_height: paint.cell_height,
            stroke_height: paint.stroke_height,
            font_family: paint.font_family.clone(),
            font_size: paint.font_size,
            scale_bits: scale.to_bits(),
            default_fg: paint.default_fg,
            default_bg: paint.default_bg,
            palette: paint.palette.clone(),
            cursor_color: paint.cursor_color,
            pass: paint.pass,
        }
    }

    fn matches(&self, paint: &GridPaint, rows: usize, cols: usize, scale: f32) -> bool {
        self.rows == rows
            && self.cols == cols
            && self.cell_width == paint.cell_width
            && self.cell_height == paint.cell_height
            && self.stroke_height == paint.stroke_height
            && self.font_family == paint.font_family
            && self.font_size == paint.font_size
            && self.scale_bits == scale.to_bits()
            && self.default_fg == paint.default_fg
            && self.default_bg == paint.default_bg
            && self.cursor_color == paint.cursor_color
            && self.pass == paint.pass
            && match (&self.palette, &paint.palette) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
                (None, None) => true,
                _ => false,
            }
    }
}

/// Retained GPU grid state kept beside [`RowPaints`], maintaining row-indirected
/// [`RetainedGrid`] slots, 32-byte [`GridCellInstance`] rows, [`OverflowGlyph`]
/// combining-mark clusters, and [`GridDecorationInstance`] overlays with
/// zero allocations on same-generation blink and O(changed rows) upload bytes.
pub(crate) struct RetainedGridState {
    grid: RetainedGrid,
    context: Option<RetainedContext>,
    last_tokens: Vec<u64>,
    tokens_scratch: Vec<u64>,
    row_cells_scratch: Vec<GridCellInstance>,
    last_dirty_rows: usize,
    last_upload_bytes: usize,
}

impl Default for RetainedGridState {
    fn default() -> Self {
        Self {
            grid: RetainedGrid::new(0, 0),
            context: None,
            last_tokens: Vec::new(),
            tokens_scratch: Vec::new(),
            row_cells_scratch: Vec::new(),
            last_dirty_rows: 0,
            last_upload_bytes: 0,
        }
    }
}

impl RetainedGridState {
    #[cfg(test)]
    pub(crate) fn grid(&self) -> &RetainedGrid {
        &self.grid
    }

    #[cfg(test)]
    pub(crate) const fn last_dirty_rows(&self) -> usize {
        self.last_dirty_rows
    }

    #[cfg(test)]
    pub(crate) const fn last_upload_bytes(&self) -> usize {
        self.last_upload_bytes
    }

    fn sync(&mut self, paint: &GridPaint, origin: Point<Pixels>, scale: f32) {
        let row_count = paint.rows.len();
        let cols = paint
            .rows
            .iter()
            .map(|row| row.last().map_or(0, |cell| cell.span().end as usize))
            .max()
            .unwrap_or(0);

        let context_matches = self
            .context
            .as_ref()
            .is_some_and(|ctx| ctx.matches(paint, row_count, cols, scale));
        if !context_matches {
            self.grid.resize(row_count, cols);
            self.grid
                .set_cell_size(size(paint.cell_width, paint.cell_height));
            self.grid
                .glyph_cache_mut()
                .set_font_size_and_scale(f32::from(paint.font_size), scale);
            self.last_tokens.clear();
            self.context = Some(RetainedContext::from_paint(paint, row_count, cols, scale));
        }

        self.tokens_scratch.clear();
        for (row_idx, cells) in paint.rows.iter().enumerate() {
            let cursor = paint.row_cursor(row_idx);
            self.tokens_scratch.push(retained_row_token(cells, cursor));
        }

        let cell_stride = std::mem::size_of::<GridCellInstance>();
        if self.last_tokens == self.tokens_scratch {
            self.grid.clear_dirty();
            self.last_dirty_rows = 0;
            self.last_upload_bytes = 0;
        } else if self.last_tokens.is_empty() {
            self.grid.clear_dirty();
            for row_idx in 0..row_count {
                let token = self.tokens_scratch[row_idx];
                self.populate_row(paint, row_idx, cols, token, scale);
            }
            self.last_tokens.clear();
            self.last_tokens.extend_from_slice(&self.tokens_scratch);
            self.last_dirty_rows = row_count;
            self.last_upload_bytes = row_count * cols * cell_stride;
        } else if self.last_tokens.len() == self.tokens_scratch.len() {
            let mut changed_row = None;
            let mut diff_count = 0_usize;
            for (idx, (&old, &new)) in self
                .last_tokens
                .iter()
                .zip(self.tokens_scratch.iter())
                .enumerate()
            {
                if old != new {
                    changed_row = Some(idx);
                    diff_count += 1;
                    if diff_count > 1 {
                        break;
                    }
                }
            }
            if diff_count == 1
                && let Some(row_idx) = changed_row
            {
                self.grid.clear_dirty();
                let token = self.tokens_scratch[row_idx];
                self.populate_row(paint, row_idx, cols, token, scale);
                self.last_tokens[row_idx] = token;
                self.last_dirty_rows = 1;
                self.last_upload_bytes = cols * cell_stride;
            } else {
                self.grid.clear_dirty();
                let dirty = self.grid.sync_row_tokens(&self.tokens_scratch);
                for &row_idx in &dirty {
                    let token = self.tokens_scratch[row_idx];
                    self.populate_row(paint, row_idx, cols, token, scale);
                }
                self.last_tokens.clear();
                self.last_tokens.extend_from_slice(&self.tokens_scratch);
                self.last_dirty_rows = dirty.len();
                self.last_upload_bytes = dirty.len() * cols * cell_stride;
            }
        } else {
            let dirty = self.grid.sync_row_tokens(&self.tokens_scratch);
            for &row_idx in &dirty {
                let token = self.tokens_scratch[row_idx];
                self.populate_row(paint, row_idx, cols, token, scale);
            }
            self.last_tokens.clear();
            self.last_tokens.extend_from_slice(&self.tokens_scratch);
            self.last_dirty_rows = dirty.len();
            self.last_upload_bytes = dirty.len() * cols * cell_stride;
        }

        self.sync_decorations(paint, origin, scale);
    }

    fn populate_row(
        &mut self,
        paint: &GridPaint,
        row_idx: usize,
        cols: usize,
        token: u64,
        scale: f32,
    ) {
        self.row_cells_scratch.clear();
        self.row_cells_scratch
            .resize(cols, GridCellInstance::default());
        self.grid.clear_overflow_row(row_idx);

        let Some(cells) = paint.rows.get(row_idx) else {
            self.grid.set_row(row_idx, token, &self.row_cells_scratch);
            return;
        };

        let glyph_w = (f32::from(paint.cell_width) * scale)
            .round()
            .clamp(1.0, f32::from(u16::MAX)) as u16;
        let glyph_h = (f32::from(paint.cell_height) * scale)
            .round()
            .clamp(1.0, f32::from(u16::MAX)) as u16;

        for (cell, drawn) in cells.iter().zip(paint.resolve_row(row_idx, cells)) {
            let col = usize::from(cell.column);
            if col >= cols {
                continue;
            }
            let bg_rgba = drawn.background.map_or([0, 0, 0, 0], rgba_u8);
            let fg_rgba = rgba_u8(drawn.foreground);
            let col_span = cell.columns.clamp(1, 3) as u8;

            let (glyph_rect, glyph_offset, atlas_page, polychrome) =
                if paint.pass != RowPass::Background && glyph_kind(cell) == GlyphKind::Text {
                    let mut chars = cell.text.chars();
                    if let Some(primary) = chars.next() {
                        let resolved = Self::resolve_cached_glyph(
                            self.grid.glyph_cache_mut(),
                            primary,
                            cell.style.bold,
                            cell.style.italic,
                            glyph_w,
                            glyph_h,
                        );
                        for extra_ch in chars {
                            if let CachedCellGlyph::Resolved {
                                glyph_rect,
                                glyph_offset,
                                atlas_page,
                                polychrome,
                                ..
                            } = Self::resolve_cached_glyph(
                                self.grid.glyph_cache_mut(),
                                extra_ch,
                                cell.style.bold,
                                cell.style.italic,
                                glyph_w,
                                glyph_h,
                            ) {
                                self.grid.push_overflow_glyph(
                                    row_idx,
                                    OverflowGlyph {
                                        row_slot: 0,
                                        col: cell.column,
                                        glyph_rect,
                                        glyph_offset,
                                        fg_rgba,
                                        flags: pack_cell_flags(atlas_page, 1, polychrome),
                                        reserved: 0,
                                    },
                                );
                            }
                        }
                        match resolved {
                            CachedCellGlyph::Resolved {
                                glyph_rect,
                                glyph_offset,
                                atlas_page,
                                polychrome,
                                ..
                            } => (glyph_rect, glyph_offset, atlas_page, polychrome),
                            CachedCellGlyph::Notdef => ([0, 0, 0, 0], [0, 0], 0, false),
                        }
                    } else {
                        ([0, 0, 0, 0], [0, 0], 0, false)
                    }
                } else {
                    ([0, 0, 0, 0], [0, 0], 0, false)
                };

            self.row_cells_scratch[col] = GridCellInstance {
                col: cell.column,
                row_slot: 0,
                glyph_rect,
                glyph_offset,
                fg_rgba,
                bg_rgba,
                flags: pack_cell_flags(atlas_page, col_span, polychrome),
                reserved: 0,
            };

            let span_end = (col + usize::from(col_span)).min(cols);
            for tail_col in (col + 1)..span_end {
                self.row_cells_scratch[tail_col].col = tail_col as u16;
                self.row_cells_scratch[tail_col].bg_rgba = bg_rgba;
            }
        }

        self.grid.set_row(row_idx, token, &self.row_cells_scratch);
    }

    fn resolve_cached_glyph(
        cache: &mut sprite_ui::CellGlyphCache,
        ch: char,
        bold: bool,
        italic: bool,
        glyph_w: u16,
        glyph_h: u16,
    ) -> CachedCellGlyph {
        let key = GlyphCacheKey::new(FontId::INVALID, ch, bold, italic);
        cache.resolve_or_cache(key, |k| CachedCellGlyph::Resolved {
            font_id: k.font_id,
            glyph_id: GlyphId(u32::from(k.ch)),
            glyph_rect: [0, 0, glyph_w, glyph_h],
            glyph_offset: [0, 0],
            atlas_page: 0,
            polychrome: false,
            is_fallback: false,
        })
    }

    fn sync_decorations(&mut self, paint: &GridPaint, origin: Point<Pixels>, scale: f32) {
        self.grid.clear_decorations();
        if paint.pass == RowPass::Background {
            return;
        }
        let effective_scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let thickness = (f32::from(paint.stroke_height) * DECORATION_STROKE)
            .round()
            .max(1.0)
            * effective_scale;

        for (row_idx, cells) in paint.rows.iter().enumerate() {
            let top = row_edge(origin.y, paint.cell_height, Row(row_idx), effective_scale);
            let bottom = row_edge(
                origin.y,
                paint.cell_height,
                Row(row_idx + 1),
                effective_scale,
            );
            let top_px = f32::from(top.pixels()) * effective_scale;
            let bottom_px = f32::from(bottom.pixels()) * effective_scale;
            let row_h_px = (bottom_px - top_px).max(1.0);

            for (cell, drawn) in cells.iter().zip(paint.resolve_row(row_idx, cells)) {
                let has_underline = drawn.underline.is_some();
                let has_strike = drawn.strikethrough.is_some();
                let has_overlay_cursor =
                    drawn.cursor.is_some_and(|c| c.style != CursorStyle::Block);
                if !has_underline && !has_strike && !has_overlay_cursor {
                    continue;
                }

                let span = cell.span();
                let left =
                    column_edge(origin.x, paint.cell_width, Col(span.start), effective_scale);
                let right = column_edge(origin.x, paint.cell_width, Col(span.end), effective_scale);
                let left_px = f32::from(left.pixels()) * effective_scale;
                let right_px = f32::from(right.pixels()) * effective_scale;
                let width_px = (right_px - left_px).max(1.0);

                if has_underline && let Some(kind) = underline_decoration_kind(cell.style.underline)
                {
                    let color = match cell.style.underline_color {
                        SnapshotColor::Default => drawn.foreground,
                        other @ (SnapshotColor::Palette(_) | SnapshotColor::Rgb(_)) => {
                            resolve(other, paint.default_fg, paint.palette.as_deref())
                        }
                    };
                    self.grid.push_decoration(GridDecorationInstance {
                        bounds: [
                            left_px,
                            (bottom_px - thickness).max(top_px),
                            width_px,
                            thickness,
                        ],
                        color_rgba: rgba_u8(color),
                        kind,
                    });
                }

                if has_strike {
                    self.grid.push_decoration(GridDecorationInstance {
                        bounds: [
                            left_px,
                            top_px + (row_h_px - thickness) * 0.5,
                            width_px,
                            thickness,
                        ],
                        color_rgba: rgba_u8(drawn.foreground),
                        kind: DECORATION_KIND_STRIKETHROUGH,
                    });
                }

                if let Some(cursor) = drawn.cursor {
                    let stroke_w =
                        (f32::from(paint.cell_width) * CURSOR_STROKE).max(1.0) * effective_scale;
                    let stroke_h =
                        (f32::from(paint.stroke_height) * CURSOR_STROKE).max(1.0) * effective_scale;
                    let color_rgba = rgba_u8(drawn.cursor_paint);
                    match cursor.style {
                        CursorStyle::Block => {}
                        CursorStyle::Bar => {
                            self.grid.push_decoration(GridDecorationInstance {
                                bounds: [left_px, top_px, stroke_w.round().max(1.0), row_h_px],
                                color_rgba,
                                kind: DECORATION_KIND_BAR_CURSOR,
                            });
                        }
                        CursorStyle::Underline => {
                            let h = stroke_h.round().max(1.0);
                            self.grid.push_decoration(GridDecorationInstance {
                                bounds: [left_px, (bottom_px - h).max(top_px), width_px, h],
                                color_rgba,
                                kind: DECORATION_KIND_BAR_CURSOR,
                            });
                        }
                        CursorStyle::BlockHollow => {
                            self.grid.push_decoration(GridDecorationInstance {
                                bounds: [left_px, top_px, width_px, row_h_px],
                                color_rgba,
                                kind: DECORATION_KIND_HOLLOW_CURSOR,
                            });
                        }
                    }
                }
            }
        }
    }
}

/// Rows painted in earlier frames, kept so an unchanged row is replayed
/// rather than painted cell by cell again, alongside the pane's retained GPU
/// [`RetainedGrid`].
///
/// One per pane, holding at most the rows on screen.
///
/// Keeping a row costs a copy of what it painted, which only pays if the row
/// is still there next frame. While most of the screen changes from one frame
/// to the next — output scrolling, a full-screen program redrawing — nothing
/// is kept; rows are kept again from the first frame where most stay put.
#[derive(Default)]
pub(crate) struct RowPaints {
    frame: Option<RowFrame>,
    rows: Vec<Option<KeptRow>>,
    /// The rows the last frame drew, to tell how much of the screen changed.
    last: Vec<Arc<Vec<PositionedCell>>>,
    /// Whether this frame keeps the rows it paints.
    keeping: bool,
    /// Retained GPU grid state updated on every frame.
    retained: RetainedGridState,
}

impl RowPaints {
    #[cfg(test)]
    pub(crate) fn retained(&self) -> &RetainedGridState {
        &self.retained
    }

    pub(crate) fn retained_mut(&mut self) -> &mut RetainedGridState {
        &mut self.retained
    }
    /// Starts a frame of `rows` painted under `frame`, dropping every kept
    /// row if anything they were all painted under changed, and deciding
    /// whether rows painted this frame are kept.
    fn begin_frame(&mut self, frame: RowFrame, rows: &[Arc<Vec<PositionedCell>>]) {
        if self.frame.as_ref() != Some(&frame) {
            self.frame = Some(frame);
            self.rows.clear();
        }
        self.rows.truncate(rows.len());
        self.rows.resize_with(rows.len(), || None);
        let changed = rows
            .iter()
            .enumerate()
            .filter(|(index, row)| {
                self.last
                    .get(*index)
                    .is_none_or(|last| !Arc::ptr_eq(last, row))
            })
            .count();
        self.keeping = changed * 2 <= rows.len();
        self.last.clear();
        self.last.extend(rows.iter().cloned());
    }

    /// Row `index` as last painted, if it held `cells` under `cursor` then.
    fn unchanged(
        &self,
        index: usize,
        cells: &Arc<Vec<PositionedCell>>,
        cursor: Option<CursorSnapshot>,
    ) -> Option<&KeptRow> {
        self.rows[index]
            .as_ref()
            .filter(|row| Arc::ptr_eq(&row.cells, cells) && row.cursor == cursor)
    }

    fn keep(&mut self, index: usize, row: KeptRow) {
        self.rows[index] = Some(row);
    }

    /// Forgets row `index`, which this frame painted without keeping.
    fn forget(&mut self, index: usize) {
        self.rows[index] = None;
    }
}

/// Which part of a row a pass draws.
///
/// Cells normally paint their background and their glyph together, which is
/// cheapest and is what a pane without images does. An image that belongs
/// *between* those two — Ghostty's below-text band is above the background and
/// under the glyphs — can only be drawn if they are separate passes, so the
/// split is made only when such an image exists.
/// One frame at 60 Hz. A grid that takes longer to paint than this has cost
/// the window a frame by itself.
pub(crate) const SLOW_PAINT: std::time::Duration = std::time::Duration::from_millis(16);

#[cfg(test)]
thread_local! {
    static SLOW_PAINT_FOR_TEST: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(SLOW_PAINT) };
}

/// Lets a test make every paint count as slow, since a real one cannot be
/// made slow on demand.
#[cfg(test)]
pub(crate) fn set_slow_paint_for_test(threshold: std::time::Duration) {
    SLOW_PAINT_FOR_TEST.with(|slow| slow.set(threshold));
}

fn slow_paint() -> std::time::Duration {
    #[cfg(test)]
    return SLOW_PAINT_FOR_TEST.with(std::cell::Cell::get);
    #[cfg(not(test))]
    SLOW_PAINT
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RowPass {
    Whole,
    Background,
    Text,
}

/// Resolves a snapshot colour against the terminal's current defaults.
///
/// The 256-colour palette is not carried in the snapshot yet, so an indexed
/// colour falls back to the default foreground rather than being guessed at.
/// Checkpoint 2's palette work replaces this.
fn resolve(color: SnapshotColor, default: Rgb, palette: Option<&[Rgb; 256]>) -> Rgba {
    match color {
        SnapshotColor::Default => rgb(pack(default)),
        SnapshotColor::Rgb(value) => rgb(pack(value)),
        // The common case by far: `\x1b[31m` is an index, not a colour. Without
        // the palette every one of them resolves to the default and a terminal
        // renders in one shade.
        SnapshotColor::Palette(index) => match palette {
            Some(palette) => rgb(pack(palette[usize::from(index)])),
            // Only before the first snapshot, when there is no palette to
            // consult and nothing on screen to colour.
            None => rgb(pack(default)),
        },
    }
}

pub(crate) fn pack(color: Rgb) -> u32 {
    (u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b)
}

/// How strongly faint (SGR 2) text is inked: Ghostty's default
/// `faint-opacity`.
const FAINT_OPACITY: f32 = 0.5;

/// A cell's foreground and background, honouring reverse video.
///
/// Hidden and faint text are drawing decisions rather than colours: both
/// depend on whether the cell is selected or under the cursor, so `draw`
/// applies them once it knows.
pub(crate) fn cell_colors(
    style: &CellStyle,
    default_fg: Rgb,
    default_bg: Rgb,
    palette: Option<&[Rgb; 256]>,
) -> (Rgba, Rgba) {
    let mut foreground = resolve(style.foreground, default_fg, palette);
    let mut background = resolve(style.background, default_bg, palette);
    if style.inverse {
        std::mem::swap(&mut foreground, &mut background);
    }
    (foreground, background)
}

pub(crate) fn terminal_font(family: &SharedString, bold: bool, italic: bool) -> Font {
    Font {
        family: family.clone(),
        features: FontFeatures::default(),
        fallbacks: None,
        weight: if bold {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        },
        style: if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
    }
}

/// One sixteenth of the row, and never less than a logical pixel: an
/// underline two pixels thick is a bold stripe at size 8 and a hairline at
/// size 48, so the thickness follows the row the way the cursor's does.
const DECORATION_STROKE: f32 = 1.0 / 16.0;

/// The underline and strikethrough a cell asks for, as GPUI draws them.
///
/// GPUI can draw a straight or a wavy line, so double, dotted, and dashed
/// underlines draw straight: a program that asked for an underline gets one,
/// rather than nothing, while the exact dash pattern waits on the toolkit.
/// The underline colour is the cell's own when it set one and its text colour
/// otherwise, which is what terminals do with SGR 58.
pub(crate) fn decorations(
    style: &CellStyle,
    foreground: Rgba,
    default_fg: Rgb,
    palette: Option<&[Rgb; 256]>,
    cell_height: Pixels,
) -> (
    Option<sprite_ui::UnderlineStyle>,
    Option<StrikethroughStyle>,
) {
    let thickness = px((f32::from(cell_height) * DECORATION_STROKE)
        .round()
        .max(1.0));
    let underline = match style.underline {
        UnderlineStyle::None => None,
        kind @ (UnderlineStyle::Single
        | UnderlineStyle::Double
        | UnderlineStyle::Curly
        | UnderlineStyle::Dotted
        | UnderlineStyle::Dashed) => {
            let color = match style.underline_color {
                SnapshotColor::Default => foreground,
                other @ (SnapshotColor::Palette(_) | SnapshotColor::Rgb(_)) => {
                    resolve(other, default_fg, palette)
                }
            };
            Some(sprite_ui::UnderlineStyle {
                thickness,
                color: Some(color.into()),
                wavy: kind == UnderlineStyle::Curly,
            })
        }
    };
    let strikethrough = style.strikethrough.then(|| StrikethroughStyle {
        thickness,
        color: Some(foreground.into()),
    });
    (underline, strikethrough)
}

/// The grid of one pane, painted without a layout pass.
pub(crate) struct GridPaint {
    rows: crate::grid::PositionedRows,
    pass: RowPass,
    cursor: Option<CursorSnapshot>,
    cursor_color: Option<Rgb>,
    default_fg: Rgb,
    default_bg: Rgb,
    palette: Option<Arc<[Rgb; 256]>>,
    cell_width: Pixels,
    cell_height: Pixels,
    stroke_height: Pixels,
    font_family: SharedString,
    font_size: Pixels,
    shapes: Rc<RefCell<ShapeCache>>,
    row_paints: Option<Rc<RefCell<RowPaints>>>,
}

/// Everything one row pass needs to paint itself.
///
/// A struct rather than eleven positional arguments: five of them are colours
/// and three are lengths, so at a call site the positional form is unreadable
/// and a transposition would be invisible.
pub(crate) struct GridPaintSpec {
    pub rows: crate::grid::PositionedRows,
    pub pass: RowPass,
    pub cursor: Option<CursorSnapshot>,
    pub cursor_color: Option<Rgb>,
    pub default_fg: Rgb,
    pub default_bg: Rgb,
    pub palette: Option<Arc<[Rgb; 256]>>,
    pub cell_width: Pixels,
    pub cell_height: Pixels,
    /// The font's own row height. A filling grid's rows can be drawn a
    /// little taller (`cell_height`); strokes keep to the font, so an
    /// underline or a rule is as thick in every pane.
    pub stroke_height: Pixels,
    pub font_family: SharedString,
    pub font_size: Pixels,
    pub shapes: Rc<RefCell<ShapeCache>>,
    /// Where rows painted in earlier frames are kept, so a frame paints cell
    /// by cell only the rows that changed. `None` paints every row afresh.
    pub row_paints: Option<Rc<RefCell<RowPaints>>>,
    /// Whether the pane has Pane Focus. Without it a block cursor is drawn as
    /// its outline.
    pub focused: bool,
}

impl GridPaint {
    pub(crate) fn prepare(
        snapshot: Option<&RenderSnapshot>,
        rows: crate::grid::PositionedRows,
        metrics: &crate::surface::render::GridMetrics,
        split: bool,
        shapes: &Rc<RefCell<ShapeCache>>,
        row_paints: &Rc<RefCell<RowPaints>>,
    ) -> (Self, Option<Self>) {
        let cursor = snapshot
            .map(|snapshot| snapshot.cursor)
            .filter(|cursor| metrics.blink_on || !cursor.blinking);
        let cursor_color = snapshot.and_then(|snapshot| snapshot.cursor_color);
        let palette = snapshot.map(|snapshot| Arc::clone(&snapshot.palette));
        Self::prepare_spec(
            GridPaintSpec {
                rows,
                pass: RowPass::Whole,
                cursor,
                cursor_color,
                default_fg: metrics.defaults.0,
                default_bg: metrics.defaults.1,
                palette,
                cell_width: metrics.cells.width(),
                cell_height: metrics.cells.height(),
                stroke_height: metrics.cells.natural_height(),
                font_family: metrics.cells.family(),
                font_size: metrics.cells.font_size(),
                shapes: Rc::clone(shapes),
                row_paints: Some(Rc::clone(row_paints)),
                focused: metrics.focused,
            },
            split,
        )
    }

    pub(crate) fn prepare_spec(mut spec: GridPaintSpec, split: bool) -> (Self, Option<Self>) {
        if split {
            let background = Self::new(GridPaintSpec {
                rows: spec.rows.clone(),
                pass: RowPass::Background,
                palette: spec.palette.clone(),
                font_family: spec.font_family.clone(),
                shapes: Rc::clone(&spec.shapes),
                row_paints: None,
                ..spec
            });
            spec.pass = RowPass::Text;
            spec.row_paints = None;
            (background, Some(Self::new(spec)))
        } else {
            (Self::new(spec), None)
        }
    }

    fn resolve_row<'a>(
        &'a self,
        index: usize,
        cells: &'a [PositionedCell],
    ) -> impl Iterator<Item = Drawn> + Clone + 'a {
        let on_cursor = self
            .cursor
            .filter(|cursor| cursor.visible && usize::from(cursor.row) == index);
        cells.iter().map(move |cell| self.draw(cell, on_cursor))
    }

    /// Exercises the same decision passes as live painting, including syncing
    /// the retained [`RetainedGrid`] when `row_paints` is present, without
    /// glyph rasterisation or GPU submission.
    pub(crate) fn benchmark_draw_decisions(&self) {
        if let Some(kept) = self.row_paints.as_ref() {
            kept.borrow_mut()
                .retained
                .sync(self, point(px(0.0), px(0.0)), 2.0);
        }
        for (index, cells) in self.rows.iter().enumerate() {
            let resolved = self.resolve_row(index, cells);
            for drawn in resolved.clone() {
                std::hint::black_box(drawn);
            }
            if self.pass != RowPass::Background {
                for drawn in resolved {
                    std::hint::black_box(drawn);
                }
            }
        }
    }

    /// Synchronises `state` with this grid's rows, decorations, and overflow
    /// clusters at `origin` and `scale`.
    pub(crate) fn sync_retained_grid(
        &self,
        state: &mut RetainedGridState,
        origin: Point<Pixels>,
        scale: f32,
    ) {
        state.sync(self, origin, scale);
    }

    /// Submits this grid's [`RetainedGrid`] and attached [`TexturePlacement`]s
    /// directly to `window.paint_retained_grid`.
    #[cfg(test)]
    pub(crate) fn paint_retained_surface(
        &self,
        state: &mut RetainedGridState,
        origin: Point<Pixels>,
        placements: &[sprite_ui::TexturePlacement],
        window: &mut Window,
    ) {
        state.sync(self, origin, window.scale_factor());
        window.paint_retained_grid(origin, state.grid(), placements);
    }

    /// Walks every glyph live painting would hand to the text system, through
    /// the same shape cache, and returns how many there were and how many the
    /// cache had to shape. Nothing is actually shaped: GPUI shapes only
    /// through a window, so a default line stands in for each shape.
    pub(crate) fn benchmark_shaping(&self, scale: f32) -> (usize, usize) {
        if self.pass == RowPass::Background {
            return (0, 0);
        }
        let mut shapes = self.shapes.borrow_mut();
        shapes.begin_frame(self.shape_context(scale), self.rows.len());
        let (mut glyphs, mut shaped) = (0, 0);
        for (row, cells) in self.rows.iter().enumerate() {
            for (column, (cell, drawn)) in
                cells.iter().zip(self.resolve_row(row, cells)).enumerate()
            {
                if glyph_kind(cell) != GlyphKind::Text {
                    continue;
                }
                glyphs += 1;
                let line = shapes.shaped(row, cells, column, drawn.foreground, || {
                    shaped += 1;
                    ShapedLine::default()
                });
                std::hint::black_box(line);
            }
        }
        (glyphs, shaped)
    }

    pub(crate) fn new(spec: GridPaintSpec) -> Self {
        // A pane without Pane Focus shows where its cursor is without
        // competing with the one being typed into: a block becomes its
        // outline, while a bar or an underline is already slight enough to
        // keep its shape. The pane holds such a cursor's blink phase visible.
        let cursor = spec.cursor.map(|cursor| match cursor.style {
            CursorStyle::Block if !spec.focused => CursorSnapshot {
                style: CursorStyle::BlockHollow,
                ..cursor
            },
            CursorStyle::Block
            | CursorStyle::Bar
            | CursorStyle::Underline
            | CursorStyle::BlockHollow => cursor,
        });
        Self {
            rows: spec.rows,
            pass: spec.pass,
            cursor,
            cursor_color: spec.cursor_color,
            default_fg: spec.default_fg,
            default_bg: spec.default_bg,
            palette: spec.palette,
            cell_width: spec.cell_width,
            cell_height: spec.cell_height,
            stroke_height: spec.stroke_height,
            font_family: spec.font_family,
            font_size: spec.font_size,
            shapes: spec.shapes,
            row_paints: spec.row_paints,
        }
    }

    /// What the shapes this element paints depend on, at `scale`.
    fn shape_context(&self, scale: f32) -> ShapeContext {
        ShapeContext {
            family: self.font_family.clone(),
            font_size: self.font_size,
            scale,
            default_fg: self.default_fg,
            default_bg: self.default_bg,
            palette: self.palette.clone(),
        }
    }
}

/// Where a decoration sits in a cell, which depends only on the font variant.
#[derive(Clone, Copy)]
struct DecorationMetrics {
    baseline: Pixels,
    descent: Pixels,
    ascent: Pixels,
}

/// One slot per (bold, italic, enlarged), filled on first use in a pass.
type DecorationMetricsCache = [Option<DecorationMetrics>; 8];

fn decoration_slot(bold: bool, italic: bool, enlarged: bool) -> usize {
    usize::from(bold) | usize::from(italic) << 1 | usize::from(enlarged) << 2
}

/// What a pass draws over its grounds and glyphs: the shapes that must sit on
/// top of a glyph, which a layer would put beneath it.
#[derive(Clone, Default)]
struct Overlay {
    decorations: Vec<(PositionedCell, Drawn, CellBounds)>,
    cursor: Option<(Drawn, CellBounds)>,
}

impl Overlay {
    /// Adds this row's share of what is drawn over the grid to the frame's.
    fn add_to(&self, frame: &mut Overlay) {
        frame.decorations.extend(self.decorations.iter().cloned());
        if self.cursor.is_some() {
            frame.cursor.clone_from(&self.cursor);
        }
    }
}

/// What one cell contributes to the frame, resolved once and used by both
/// halves of the paint.
#[derive(Clone)]
struct Drawn {
    /// The colour to fill the cell with, or `None` if this pass leaves it bare.
    background: Option<Rgba>,
    /// The colour its glyph is drawn in.
    foreground: Rgba,
    /// The cursor sitting on this cell, if one is.
    cursor: Option<CursorSnapshot>,
    /// The colour that cursor is drawn in.
    cursor_paint: Rgba,
    underline: Option<sprite_ui::UnderlineStyle>,
    strikethrough: Option<StrikethroughStyle>,
}

impl GridPaint {
    /// Resolves one cell against the pass being painted.
    ///
    /// The rules are the ones the per-cell `div` used, kept in one place now
    /// that two different pieces of the paint need the answer.
    fn draw(&self, cell: &PositionedCell, on_cursor: Option<CursorSnapshot>) -> Drawn {
        let (foreground, background) = cell_colors(
            &cell.style,
            self.default_fg,
            self.default_bg,
            self.palette.as_deref(),
        );
        let here = on_cursor.filter(|c| c.column == cell.column);
        // Only a block covers the cell it sits on. A bar or an underline is a
        // mark drawn beside the glyph, so the text under them keeps the colours
        // it would have had.
        let is_block = here.is_some_and(|c| c.style == CursorStyle::Block);
        // Selection and a block cursor both invert. The cursor wins where they
        // overlap so it stays findable inside a selected run.
        let inverted = is_block || cell.selected;
        // "Painted" means the cell asked for a colour of its own, whether
        // directly or by being inverted. A cell showing the terminal's default
        // background has asked for nothing, and is where an image behind the
        // text is meant to show through.
        let painted = inverted
            || here.is_some()
            || !matches!(cell.style.background, SnapshotColor::Default)
            || cell.style.inverse;

        // A configured or program-set cursor colour paints the cursor; without
        // one it is drawn in the cell's own foreground, which is legible
        // against that cell's background by definition.
        let cursor_paint = self
            .cursor_color
            .map_or(foreground, |color| rgb(pack(color)));

        // The colour the cell's ground is, whether or not this pass paints it.
        let ground = match (is_block, inverted) {
            (true, _) => cursor_paint,
            (false, true) => foreground,
            (false, false) => background,
        };
        let fill = match self.pass {
            // The text half of a split draws no ground at all: the background
            // half already did, and an image may be sitting between them.
            RowPass::Text => None,
            // In a split pass a cell whose background is the terminal's default
            // is left unpainted, so an image behind it shows through. A cell
            // with a background of its own still covers the image, which is
            // what an explicit background means.
            RowPass::Background if !painted => None,
            RowPass::Whole | RowPass::Background => Some(ground),
        };

        let foreground = if cell.style.invisible {
            // Hidden text keeps the ground it is shown on, a selection
            // included, so selecting hidden text still shows the selection.
            // None of it is drawn — its glyph is a blank and it has no
            // decorations — and its ink is that same ground besides.
            ground
        } else {
            let ink = if inverted { background } else { foreground };
            if cell.style.faint {
                // Faint dims the ink only. The ground stays opaque even where
                // it is the foreground colour, as it is under a selection.
                Rgba {
                    a: ink.a * FAINT_OPACITY,
                    ..ink
                }
            } else {
                ink
            }
        };
        // Hidden text has no decorations either: in the text half of a split
        // its ground is not painted, so a line in that colour would show over
        // an image, and an underline may have a colour of its own.
        let (underline, strikethrough) = if cell.style.invisible {
            (None, None)
        } else {
            decorations(
                &cell.style,
                foreground,
                self.default_fg,
                self.palette.as_deref(),
                self.stroke_height,
            )
        };
        Drawn {
            background: fill,
            foreground,
            underline,
            strikethrough,
            cursor: here,
            cursor_paint,
        }
    }
}

/// Rounds a coordinate to the nearest device pixel.
///
/// Two edges snapped this way are either the same edge or a whole pixel apart,
/// which is what lets neighbouring quads tile without a seam.
pub(crate) fn snap(value: Pixels, scale: f32) -> Pixels {
    if !scale.is_finite() || scale <= 0.0 {
        return value;
    }
    px((f32::from(value) * scale).round() / scale)
}

/// Snaps one edge-to-edge span to the device grid, without letting a span the
/// terminal asked for round away to nothing.
///
/// The endpoints a block fill is placed against are already snapped, so
/// snapping them again changes nothing and the tiling holds. What this adds is
/// the floor: an eighth of a small cell can be half a device pixel, and both
/// its edges would otherwise land on the same one.
fn snapped_span(start: f32, end: f32, scale: f32) -> (Pixels, Pixels) {
    let (left, right) = (snap(px(start), scale), snap(px(end), scale));
    if right > left || end <= start {
        return (left, right);
    }
    let device_pixel = if scale.is_finite() && scale > 0.0 {
        1.0 / scale
    } else {
        1.0
    };
    (left, px(f32::from(left) + device_pixel))
}

/// How thick a light and a heavy box drawing stroke are, in logical pixels.
///
/// Taken from the narrower side of the cell, not the taller one. A cell is
/// about twice as tall as it is wide, so keying the weight to its height draws
/// a "light" rule at twice the weight the text around it reads at.
///
/// Both are whole device pixels: half a pixel of stroke is drawn as two grey
/// ones, and a grid of rules at slightly different offsets is the beading this
/// is all here to remove.
fn stroke_widths(cell_width: Pixels, cell_height: Pixels, scale: f32) -> box_drawing::Strokes {
    let device = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let narrow = f32::from(cell_width).min(f32::from(cell_height)) * device;
    let light = (narrow / 8.0).round().max(1.0);
    box_drawing::Strokes {
        light: light / device,
        heavy: (light * 2.0) / device,
    }
}

/// One stretch of cells sharing a background colour.
struct Run {
    start: u32,
    end: u32,
    color: Rgba,
}

/// The snapped rectangle one cell occupies.
///
/// Bundled rather than passed as four separate lengths: the glyph and cursor
/// passes both need a cell's edges, and four positional `Pixels` at a call
/// site is exactly the kind of argument list a transposition hides in.
#[derive(Clone, Copy)]
struct CellBounds {
    left: Snapped,
    right: Snapped,
    top: Snapped,
    bottom: Snapped,
}

/// Which laid-out cell a glyph is, and the cache its shape is kept in.
///
/// One argument rather than four: the cache keys a shape by the row's
/// allocation and the cell's place in it, and those travel together.
struct GlyphTarget<'a> {
    row: usize,
    cells: &'a Arc<Vec<PositionedCell>>,
    column: usize,
    shapes: &'a mut ShapeCache,
}

impl Element for GridPaint {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, ()) {
        // The grid covers its parent and takes part in no layout of its own.
        // Taffy still rounds this one node's corner to a whole logical pixel,
        // which is all the paint below needs from it: a fixed origin to measure
        // from, the same one every frame.
        let style = Style {
            position: Position::Absolute,
            inset: sprite_ui::Edges {
                left: px(0.0).into(),
                top: px(0.0).into(),
                ..Default::default()
            },
            size: sprite_ui::Size {
                width: relative(1.0).into(),
                height: relative(1.0).into(),
            },
            ..Default::default()
        };
        (window.request_layout(style, &[]), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let started = crate::diagnostics::perf_enabled().then(std::time::Instant::now);
        // Every cell's ground and glyph go in one layer, which gives them one
        // draw order. Outside a layer GPUI orders each primitive by searching
        // for every earlier one it overlaps, and every glyph overlaps the
        // ground beneath it, so a full grid cost a search per glyph through
        // most of the frame. Inside, it draws quads before glyphs, so a shape
        // that belongs on top of a glyph is painted after the layer instead.
        let overlay = window.paint_layer(bounds, |window| self.paint_rows(bounds, window, cx));
        let mut decoration_metrics: DecorationMetricsCache = [None; 8];
        for (cell, drawn, bounds) in &overlay.decorations {
            self.paint_decorations(cell, drawn, *bounds, &mut decoration_metrics, window);
        }
        if let Some((drawn, cell)) = overlay.cursor {
            self.paint_cursor(&drawn, cell, window.scale_factor(), window);
        }
        let slow = started
            .map(|started| started.elapsed())
            .filter(|elapsed| *elapsed >= slow_paint());
        if let Some(elapsed) = slow {
            tracing::debug!(target: "sprite_app::perf", pass = ?self.pass, rows = self.rows.len(), elapsed_ms = elapsed.as_millis() as u64, "slow paint");
        }
    }
}

impl GridPaint {
    /// Paints the pass's grounds and glyphs, and returns what is drawn over
    /// them for the caller to paint once they are done.
    ///
    /// A row painted in an earlier frame under the same conditions, and
    /// unchanged since, is replayed from what it painted then instead of
    /// being painted cell by cell: a status line redrawn forty times a second
    /// over a screen of text would otherwise paint the whole screen each time.
    fn paint_rows(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) -> Overlay {
        let scale = window.scale_factor();
        let width = f32::from(self.cell_width);
        let height = f32::from(self.cell_height);
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return Overlay::default();
        }

        let rows = Arc::clone(&self.rows);
        let shapes = Rc::clone(&self.shapes);
        let mut shapes = shapes.borrow_mut();
        if self.pass != RowPass::Background {
            shapes.begin_frame(self.shape_context(scale), rows.len());
        }
        let kept = self.row_paints.clone();
        let mut kept = kept.as_ref().map(|kept| kept.borrow_mut());
        if let Some(kept) = kept.as_deref_mut() {
            kept.retained.sync(self, bounds.origin, scale);
            kept.begin_frame(
                RowFrame {
                    bounds,
                    mask: window.content_mask(),
                    shapes: self.shape_context(scale),
                    cell_width: self.cell_width,
                    cell_height: self.cell_height,
                    stroke_height: self.stroke_height,
                    cursor_color: self.cursor_color,
                    pass: self.pass,
                },
                &rows,
            );
        }
        let mut overlay = Overlay::default();
        for (index, cells) in rows.iter().enumerate() {
            let Some(kept) = kept.as_deref_mut() else {
                self.paint_row(
                    index,
                    cells,
                    bounds,
                    scale,
                    &mut shapes,
                    &mut overlay,
                    window,
                    cx,
                );
                continue;
            };
            let cursor = self.row_cursor(index);
            if let Some(row) = kept.unchanged(index, cells, cursor)
                && window.replay_paint(&row.paint)
            {
                row.overlay.add_to(&mut overlay);
                continue;
            }
            if !kept.keeping {
                kept.forget(index);
                self.paint_row(
                    index,
                    cells,
                    bounds,
                    scale,
                    &mut shapes,
                    &mut overlay,
                    window,
                    cx,
                );
                continue;
            }
            let mut row_overlay = Overlay::default();
            let ((), paint) = window.record_paint(|window| {
                self.paint_row(
                    index,
                    cells,
                    bounds,
                    scale,
                    &mut shapes,
                    &mut row_overlay,
                    window,
                    cx,
                );
            });
            row_overlay.add_to(&mut overlay);
            kept.keep(
                index,
                KeptRow {
                    cells: Arc::clone(cells),
                    cursor,
                    paint,
                    overlay: row_overlay,
                },
            );
        }
        overlay
    }

    /// The cursor on row `index`, if it is drawn there.
    fn row_cursor(&self, index: usize) -> Option<CursorSnapshot> {
        self.cursor
            .filter(|cursor| cursor.visible && usize::from(cursor.row) == index)
    }

    /// Paints one row's grounds and glyphs, adding what is drawn over them to
    /// `overlay`.
    #[allow(clippy::too_many_arguments)]
    fn paint_row(
        &self,
        index: usize,
        cells: &Arc<Vec<PositionedCell>>,
        bounds: Bounds<Pixels>,
        scale: f32,
        shapes: &mut ShapeCache,
        overlay: &mut Overlay,
        window: &mut Window,
        cx: &mut App,
    ) {
        #[cfg(test)]
        PAINTED_ROWS.with(|count| count.set(count.get() + 1));
        let edge = |column: Col| column_edge(bounds.origin.x, self.cell_width, column, scale);
        let row_edge = |row: Row| row_edge(bounds.origin.y, self.cell_height, row, scale);
        let top = row_edge(Row(index));
        let bottom = row_edge(Row(index + 1));

        // Resolving colors twice avoids allocating scratch storage for every ephemeral element.
        let resolved = self.resolve_row(index, cells);

        // The ground first, for the whole row, so that a glyph is never
        // covered by the cell painted after it.
        let mut run: Option<Run> = None;
        let flush = |run: Option<Run>, window: &mut Window| {
            let Some(run) = run else { return };
            window.paint_quad(fill(
                Bounds::from_corners(
                    point(edge(Col(run.start)).pixels(), top.pixels()),
                    point(edge(Col(run.end)).pixels(), bottom.pixels()),
                ),
                run.color,
            ));
        };
        for (cell, drawn) in cells.iter().zip(resolved.clone()) {
            let span = cell.span();
            let (start, end) = (span.start, span.end);
            match drawn.background {
                Some(color) => match run.take() {
                    // Neighbours in the same colour become one quad, which
                    // is both fewer quads and one less edge to get wrong:
                    // the seam this element exists to remove cannot happen
                    // where there is no boundary.
                    Some(open) if open.end == start && open.color == color => {
                        run = Some(Run {
                            start: open.start,
                            end,
                            color,
                        });
                    }
                    other => {
                        flush(other, window);
                        run = Some(Run { start, end, color });
                    }
                },
                None => {
                    flush(run.take(), window);
                }
            }
        }
        flush(run.take(), window);

        if self.pass == RowPass::Background {
            return;
        }

        for (column, (cell, drawn)) in cells.iter().zip(resolved).enumerate() {
            let span = cell.span();
            let bounds = CellBounds {
                left: edge(Col(span.start)),
                right: edge(Col(span.end)),
                top,
                bottom,
            };
            let target = GlyphTarget {
                row: index,
                cells,
                column,
                shapes: &mut *shapes,
            };
            self.paint_glyph(target, &drawn, bounds, scale, window, cx);
            if drawn.underline.is_some() || drawn.strikethrough.is_some() {
                overlay
                    .decorations
                    .push((cell.clone(), drawn.clone(), bounds));
            }
            if drawn.cursor.is_some() {
                overlay.cursor = Some((drawn, bounds));
            }
        }
    }
}

fn blank_glyph(text: &str) -> bool {
    text.is_empty() || text.chars().all(char::is_whitespace) || text.starts_with('\u{10eeee}')
}

/// How a cell's text is drawn. Painting and the shaping bench both branch on
/// this one decision, so they cannot disagree about which cells reach the
/// text system.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum GlyphKind {
    /// No ink: blank text, and hidden text whatever it holds. Shaping a
    /// blank costs the same as shaping a letter, and most of a terminal is
    /// blank. Hidden text is not inked even in its own ground's colour,
    /// because the text half of a split paints no ground and an image may
    /// lie beneath.
    Blank,
    /// A block element, drawn as geometry against the cell's own snapped
    /// edges, never shaped: a glyph's ink is as wide as the font's advance,
    /// which is not the snapped cell width, so a run of shaped blocks is
    /// beaded with seams. See `block_elements`.
    Block(BlockFill),
    /// Box drawing is geometry for the same reason, and additionally has to
    /// be drawn on whole device pixels to stay one pixel thick. See
    /// `box_drawing`.
    Box(BoxGlyph),
    /// Everything else goes to the text system.
    Text,
}

pub(crate) fn glyph_kind(cell: &PositionedCell) -> GlyphKind {
    if cell.style.invisible || blank_glyph(&cell.text) {
        return GlyphKind::Blank;
    }
    let mut chars = cell.text.chars();
    // A cell carrying a combining mark on top of a block or a rule is left to
    // the font, which is the only half of the pair that can place the mark.
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        if let Some(fill) = block_fill(ch) {
            return GlyphKind::Block(fill);
        }
        if let Some(glyph) = box_glyph(ch) {
            return GlyphKind::Box(glyph);
        }
    }
    GlyphKind::Text
}

impl GridPaint {
    /// Draws one cell's text on its own pixel, clipped to its own column.
    fn paint_glyph(
        &self,
        target: GlyphTarget<'_>,
        drawn: &Drawn,
        bounds: CellBounds,
        scale: f32,
        window: &mut Window,
        cx: &mut App,
    ) {
        let cell = &target.cells[target.column];
        match glyph_kind(cell) {
            GlyphKind::Blank => return,
            GlyphKind::Block(shape) => {
                return self.paint_block(shape, drawn, bounds, scale, window);
            }
            GlyphKind::Box(glyph) => return self.paint_box(glyph, drawn, bounds, scale, window),
            GlyphKind::Text => {}
        }

        // Shaped once for the colour it is drawn in and kept with its row: a
        // frame that changes nothing about this cell reuses the shape, so an
        // idle or blinking pane asks the text system for nothing.
        let line = target.shapes.shaped(
            target.row,
            target.cells,
            target.column,
            drawn.foreground,
            || {
                #[cfg(test)]
                SHAPED_CELLS.with(|count| count.set(count.get() + 1));
                let run = TextRun {
                    len: cell.text.len(),
                    font: terminal_font(&self.font_family, cell.style.bold, cell.style.italic),
                    color: drawn.foreground.into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let font_size = if cell.hovered_link {
                    self.font_size + px(1.0)
                } else {
                    self.font_size
                };
                // The text system takes its own string type. Making it here,
                // only when the pool has no shape for this cell, keeps the copy
                // off the layout and frame paths.
                window.text_system().shape_line(
                    SharedString::new(cell.text.as_str()),
                    font_size,
                    &[run],
                    None,
                )
            },
        );

        // The origin is the cell's snapped corner, the same one its background
        // and its neighbours use. The text system rasterises a glyph at one of
        // four subpixel offsets, so a column whose position lands on a
        // different fraction in each of five cells gets a differently
        // rasterised glyph in each — and a rule or a block, which is meant to
        // meet the one beside it, joins imperfectly wherever the two chosen
        // offsets disagree. Every cell starting on a whole device pixel gets
        // the same rasterisation of the same character, and a run of them is
        // continuous. The cell *width* is still the font's own 8.4, so the
        // columns do not drift: only where each one starts is rounded, by less
        // than half a device pixel.
        let origin = point(bounds.left.pixels(), bounds.top.pixels());

        // Every cell is clipped to its own column, not only the ones holding a
        // glyph too wide for it. A character that fills its cell — a rule, a
        // block — carries ink a little past its own advance so that a run of
        // them joins up; two neighbours both painting that overlap composite to
        // something brighter than either, and a bead appears at every join.
        //
        // The bounds are the snapped ones, so the mask follows the glyph rather
        // than cutting across it, and two neighbouring masks divide the pixels
        // between them exactly.
        let mask = ContentMask {
            bounds: Bounds::from_corners(
                point(bounds.left.pixels(), bounds.top.pixels()),
                point(bounds.right.pixels(), bounds.bottom.pixels()),
            ),
        };
        window.with_content_mask(Some(mask), |window| {
            line.paint(origin, self.cell_height, window, cx).ok();
        });
    }

    fn paint_decorations(
        &self,
        cell: &PositionedCell,
        drawn: &Drawn,
        bounds: CellBounds,
        metrics: &mut DecorationMetricsCache,
        window: &mut Window,
    ) {
        if drawn.underline.is_none() && drawn.strikethrough.is_none() {
            return;
        }
        let slot = decoration_slot(cell.style.bold, cell.style.italic, cell.hovered_link);
        let DecorationMetrics {
            baseline,
            descent,
            ascent,
        } = *metrics[slot].get_or_insert_with(|| {
            // Decorations span the cell even when its glyph has no ink or uses geometry.
            let font = terminal_font(&self.font_family, cell.style.bold, cell.style.italic);
            let font_size = self.font_size + if cell.hovered_link { px(1.0) } else { px(0.0) };
            let text = window.text_system();
            let font_id = text.resolve_font(&font);
            DecorationMetrics {
                baseline: text.baseline_offset(font_id, font_size, self.cell_height),
                descent: text.descent(font_id, font_size),
                ascent: text.ascent(font_id, font_size),
            }
        });
        let left = bounds.left.pixels();
        let top = bounds.top.pixels();
        let width = bounds.right.pixels() - left;
        let mask = ContentMask {
            bounds: Bounds::from_corners(
                point(left, top),
                point(bounds.right.pixels(), bounds.bottom.pixels()),
            ),
        };
        window.with_content_mask(Some(mask), |window| {
            if let Some(style) = drawn.underline.as_ref() {
                window.paint_underline(point(left, top + baseline + descent * 0.618), width, style);
            }
            if let Some(style) = drawn.strikethrough.as_ref() {
                window.paint_strikethrough(
                    point(left, top + (ascent * 0.5 + baseline) * 0.5),
                    width,
                    style,
                );
            }
        });
    }

    /// Fills a Block Elements character as rectangles.
    fn paint_block(
        &self,
        shape: BlockFill,
        drawn: &Drawn,
        bounds: CellBounds,
        scale: f32,
        window: &mut Window,
    ) {
        // The shades are a proportion of ink rather than a smaller area of it,
        // so coverage rides on the alpha channel of the cell's own foreground.
        let color = Rgba {
            a: drawn.foreground.a * shape.alpha,
            ..drawn.foreground
        };
        for (left, top, right, bottom) in fill_rects(
            &shape,
            f32::from(bounds.left.pixels()),
            f32::from(bounds.top.pixels()),
            f32::from(bounds.right.pixels()),
            f32::from(bounds.bottom.pixels()),
        ) {
            let (left, right) = snapped_span(left, right, scale);
            let (top, bottom) = snapped_span(top, bottom, scale);
            window.paint_quad(fill(
                Bounds::from_corners(point(left, top), point(right, bottom)),
                color,
            ));
        }
    }

    /// Fills a Box Drawing character from its arms.
    fn paint_box(
        &self,
        glyph: BoxGlyph,
        drawn: &Drawn,
        bounds: CellBounds,
        scale: f32,
        window: &mut Window,
    ) {
        let area = box_drawing::Cell::new(bounds.left, bounds.top, bounds.right, bounds.bottom);
        let strokes = stroke_widths(self.cell_width, self.stroke_height, scale);
        let color = drawn.foreground;

        box_rects(&glyph, area, strokes, |(left, top, right, bottom)| {
            // Snapped on both axes: along the line so neighbours meet, and
            // across it so a rule is a crisp pixel rather than a grey smear.
            let (left, right) = snapped_span(left, right, scale);
            let (top, bottom) = snapped_span(top, bottom, scale);
            window.paint_quad(fill(
                Bounds::from_corners(point(left, top), point(right, bottom)),
                color,
            ));
        });

        // The arcs and diagonals are curves, so they are filled as paths and
        // left antialiased rather than snapped: snapping a curve to the pixel
        // grid is what makes one look like a staircase.
        box_outlines(&glyph, area, strokes, |outline| {
            let mut path = sprite_ui::Path::new(point(px(outline.start.0), px(outline.start.1)));
            for step in &outline.steps {
                match *step {
                    box_drawing::Step::Line(to) => path.line_to(point(px(to.0), px(to.1))),
                    box_drawing::Step::Curve { ctrl, to } => {
                        path.curve_to(point(px(to.0), px(to.1)), point(px(ctrl.0), px(ctrl.1)))
                    }
                }
            }
            window.paint_path(path, color);
        });
    }

    /// Draws the mark a non-block cursor leaves on the cell it sits on.
    ///
    /// A block is not drawn here: it is the cell's background, painted with the
    /// rest of the row. Everything else goes over the glyph, which is what
    /// makes a bar between two characters visible at all.
    fn paint_cursor(&self, drawn: &Drawn, bounds: CellBounds, scale: f32, window: &mut Window) {
        let Some(cursor) = drawn.cursor else { return };
        let CellBounds {
            left,
            right,
            top,
            bottom,
        } = bounds;
        let (left, right, top, bottom) =
            (left.pixels(), right.pixels(), top.pixels(), bottom.pixels());
        // At least one logical pixel: a stroke that rounds to nothing is a
        // cursor nobody can find.
        let stroke = |extent: Pixels| px((f32::from(extent) * CURSOR_STROKE).max(1.0));

        let quad = match cursor.style {
            CursorStyle::Block => return,
            CursorStyle::Bar => fill(
                Bounds::from_corners(
                    point(left, top),
                    point(
                        snap(
                            px(f32::from(left) + f32::from(stroke(self.cell_width))),
                            scale,
                        ),
                        bottom,
                    ),
                ),
                drawn.cursor_paint,
            ),
            CursorStyle::Underline => fill(
                Bounds::from_corners(
                    point(
                        left,
                        snap(
                            px(f32::from(bottom) - f32::from(stroke(self.stroke_height))),
                            scale,
                        ),
                    ),
                    point(right, bottom),
                ),
                drawn.cursor_paint,
            ),
            // An outline: the shape a terminal shows for an unfocused cursor,
            // and the one DECSCUSR cannot ask for.
            CursorStyle::BlockHollow => outline(
                Bounds::from_corners(point(left, top), point(right, bottom)),
                drawn.cursor_paint,
                sprite_ui::BorderStyle::Solid,
            ),
        };
        window.paint_quad(quad);
    }
}

impl IntoElement for GridPaint {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[cfg(test)]
mod tests;
