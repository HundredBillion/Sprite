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
    AnyWindowHandle, App, Bounds, CachedCellGlyph, ContentMask, Element, ElementId, Font,
    FontFeatures, FontId, FontStyle, FontWeight, GlobalElementId, GlyphCacheKey, GlyphId,
    GridCellInstance, GridDecorationInstance, InspectorElementId, IntoElement, LayoutId,
    OverflowGlyph, PaintOperation, Pixels, Point, PolychromeSource, Position, Primitive,
    RenderGlyphParams, RetainedGrid, Rgba, ShapedLine, SharedString, StrikethroughStyle, Style,
    TextRun, TextSystem, TextureId, TextureLayer, TexturePlacement, Window, fill, point, px,
    relative, rgb, size,
};

use crate::block_elements::{BlockFill, block_fill, fill_rects};
use crate::box_drawing::{self, BoxGlyph, box_glyph, box_outlines, box_rects};
use crate::graphics_cache::GraphicsCache;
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

/// Fixed Kitty image placement ready to be resolved against the grid's window
/// origin and scale factor at paint time.
#[derive(Clone, Debug)]
pub(crate) struct FixedGridPlacement {
    pub texture: TextureId,
    pub placement: sprite_term::Placement,
    pub image_width: u32,
    pub image_height: u32,
}

/// Virtual Kitty placeholder tile ready to be resolved against the grid's
/// window origin and scale factor at paint time.
#[derive(Clone, Debug)]
pub(crate) struct PlaceholderGridTile {
    pub texture: TextureId,
    pub column: u16,
    pub row: usize,
    pub image_column: u32,
    pub image_row: u32,
    pub fit_left: f32,
    pub fit_top: f32,
    pub fit_width: f32,
    pub fit_height: f32,
}

impl PlaceholderGridTile {
    fn bounds(
        &self,
        grid_origin: Point<Pixels>,
        cell_width: Pixels,
        cell_height: Pixels,
        scale: f32,
    ) -> (Bounds<Pixels>, Bounds<Pixels>) {
        let column = u32::from(self.column);
        let (x, y) = (grid_origin.x, grid_origin.y);
        let left = column_edge(x, cell_width, Col(column), scale).pixels() - x;
        let right = column_edge(x, cell_width, Col(column + 1), scale).pixels() - x;
        let top = row_edge(y, cell_height, Row(self.row), scale).pixels() - y;
        let bottom = row_edge(y, cell_height, Row(self.row + 1), scale).pixels() - y;
        let image_left = px((f32::from(self.column) - self.image_column as f32)
            * f32::from(cell_width)
            + self.fit_left);
        let image_top =
            px((self.row as f32 - self.image_row as f32) * f32::from(cell_height) + self.fit_top);
        let corner = grid_origin + point(left, top);
        (
            Bounds::new(corner, size(right - left, bottom - top)),
            Bounds::new(
                corner + point(image_left - left, image_top - top),
                size(px(self.fit_width), px(self.fit_height)),
            ),
        )
    }
}

/// Live Kitty/image placements (fixed and virtual placeholder tiles) attached
/// to a [`GridPaint`] for single-call submission via
/// [`Window::paint_retained_grid`].
#[derive(Clone, Debug, Default)]
pub(crate) struct GridPlacements {
    pub fixed: Vec<FixedGridPlacement>,
    pub tiles: Vec<PlaceholderGridTile>,
    #[cfg(test)]
    pub painted_tiles: Option<Rc<RefCell<Vec<(u16, usize, Bounds<Pixels>)>>>>,
}

impl GridPlacements {
    pub(crate) fn has_below_background(&self) -> bool {
        self.fixed
            .iter()
            .any(|item| item.placement.layer == sprite_term::Layer::BelowBackground)
    }

    pub(crate) fn resolve_into(
        &self,
        grid_bounds: Bounds<Pixels>,
        cell_width: Pixels,
        cell_height: Pixels,
        scale: f32,
        out: &mut Vec<TexturePlacement>,
    ) {
        out.clear();
        for item in &self.fixed {
            if let Some(tp) = GraphicsCache::build_texture_placement(
                item.texture,
                &item.placement,
                item.image_width,
                item.image_height,
                grid_bounds.origin,
                cell_width,
                cell_height,
                scale,
                Some(grid_bounds),
            ) {
                out.push(tp);
            }
        }
        for tile in &self.tiles {
            if !tile.texture.is_valid() {
                continue;
            }
            let (clip, picture) = tile.bounds(grid_bounds.origin, cell_width, cell_height, scale);
            #[cfg(test)]
            if let Some(log) = &self.painted_tiles {
                log.borrow_mut().push((tile.column, tile.row, clip));
            }
            out.push(TexturePlacement {
                texture: tile.texture,
                layer: TextureLayer::BelowText,
                source_uv: sprite_ui::bounds(point(0.0, 0.0), size(1.0, 1.0)),
                dest_bounds: picture,
                clip: Some(clip),
            });
        }
    }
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

fn cell_has_explicit_background(cell: &PositionedCell, drawn: &Drawn) -> bool {
    let is_block = drawn.cursor.is_some_and(|c| c.style == CursorStyle::Block);
    is_block
        || cell.selected
        || drawn.cursor.is_some()
        || !matches!(cell.style.background, SnapshotColor::Default)
        || cell.style.inverse
}

fn clamp_u16(v: i32) -> u16 {
    v.clamp(0, i32::from(u16::MAX)) as u16
}

fn clamp_i16(v: f32) -> i16 {
    v.round().clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

type ResolvedAtlasGlyph = ([u16; 4], [i16; 2], u16, bool);

/// Probes `line` into `window`'s GPU glyph atlas inside an empty clip mask so
/// the GPU uploads the rasterized tile(s) without emitting visible draw work,
/// and returns each glyph's `(glyph_rect, glyph_offset, atlas_page, polychrome)`.
fn probe_shaped_line_into_atlas(
    window: &mut Window,
    cx: &mut App,
    line: &ShapedLine,
    cell_height: Pixels,
) -> Vec<ResolvedAtlasGlyph> {
    let empty_mask = ContentMask {
        bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(0.0))),
    };
    let (_, recording) = window.with_content_mask(Some(empty_mask), |window| {
        window.record_paint(|window| {
            let _ = line.paint(point(px(0.0), px(0.0)), cell_height, window, cx);
        })
    });
    let mut out = Vec::new();
    for op in &recording.operations {
        let PaintOperation::Primitive(prim) = op else {
            continue;
        };
        match prim {
            Primitive::MonochromeSprite(m) => {
                out.push((
                    [
                        clamp_u16(m.tile.bounds.origin.x.0),
                        clamp_u16(m.tile.bounds.origin.y.0),
                        clamp_u16(m.tile.bounds.size.width.0),
                        clamp_u16(m.tile.bounds.size.height.0),
                    ],
                    [
                        clamp_i16(m.bounds.origin.x.0),
                        clamp_i16(m.bounds.origin.y.0),
                    ],
                    m.tile.texture_id.index.min(u32::from(u16::MAX)) as u16,
                    false,
                ));
            }
            Primitive::PolychromeSprite(p) => {
                if let PolychromeSource::Atlas(tile) = p.source {
                    out.push((
                        [
                            clamp_u16(tile.bounds.origin.x.0),
                            clamp_u16(tile.bounds.origin.y.0),
                            clamp_u16(tile.bounds.size.width.0),
                            clamp_u16(tile.bounds.size.height.0),
                        ],
                        [
                            clamp_i16(p.bounds.origin.x.0),
                            clamp_i16(p.bounds.origin.y.0),
                        ],
                        tile.texture_id.index.min(u32::from(u16::MAX)) as u16,
                        true,
                    ));
                }
            }
            _ => {}
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn resolve_single_char_with_window(
    window: &mut Window,
    cx: &mut App,
    family: &SharedString,
    font_size: Pixels,
    cell_height: Pixels,
    scale: f32,
    primary_font_id: FontId,
    ch: char,
    bold: bool,
    italic: bool,
    fallback_w: u16,
    fallback_h: u16,
) -> CachedCellGlyph {
    #[cfg(test)]
    SHAPED_CELLS.with(|count| count.set(count.get() + 1));

    let text = Arc::clone(window.text_system());
    let backend = text.backend();
    let mut utf8 = [0_u8; 4];
    let ch_str = ch.encode_utf8(&mut utf8);

    if let Some(glyph_id) = backend.glyph_for_char(primary_font_id, ch)
        && glyph_id.0 != 0
    {
        let params = RenderGlyphParams {
            font_id: primary_font_id,
            glyph_id,
            font_size,
            subpixel_variant: point(0, 0),
            scale_factor: scale,
            is_emoji: false,
        };
        let raster_bounds = backend.glyph_raster_bounds(&params).unwrap_or_default();
        if raster_bounds.size.width.0 > 0 && raster_bounds.size.height.0 > 0 {
            let run = TextRun {
                len: ch_str.len(),
                font: terminal_font(family, bold, italic),
                color: rgb(0xffffff).into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let line = text.shape_line(SharedString::new(ch_str), font_size, &[run], None);
            if let Some(&(glyph_rect, glyph_offset, atlas_page, polychrome)) =
                probe_shaped_line_into_atlas(window, cx, &line, cell_height).first()
            {
                return CachedCellGlyph::Resolved {
                    font_id: primary_font_id,
                    glyph_id,
                    glyph_rect,
                    glyph_offset,
                    atlas_page,
                    polychrome,
                    is_fallback: false,
                };
            }
        }
        return CachedCellGlyph::Resolved {
            font_id: primary_font_id,
            glyph_id,
            glyph_rect: [0, 0, fallback_w, fallback_h],
            glyph_offset: [0, 0],
            atlas_page: 0,
            polychrome: false,
            is_fallback: false,
        };
    }

    let run = TextRun {
        len: ch_str.len(),
        font: terminal_font(family, bold, italic),
        color: rgb(0xffffff).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = text.shape_line(SharedString::new(ch_str), font_size, &[run], None);
    let first = line.layout.runs.iter().find_map(|run| {
        run.glyphs
            .first()
            .filter(|g| g.id.0 != 0)
            .map(|g| (run.font_id, g.id, g.is_emoji))
    });
    let Some((font_id, glyph_id, is_emoji)) = first else {
        return CachedCellGlyph::Notdef;
    };
    let is_fallback = font_id != primary_font_id;
    let params = RenderGlyphParams {
        font_id,
        glyph_id,
        font_size,
        subpixel_variant: point(0, 0),
        scale_factor: scale,
        is_emoji,
    };
    let raster_bounds = backend.glyph_raster_bounds(&params).unwrap_or_default();
    if raster_bounds.size.width.0 > 0
        && raster_bounds.size.height.0 > 0
        && let Some(&(glyph_rect, glyph_offset, atlas_page, polychrome)) =
            probe_shaped_line_into_atlas(window, cx, &line, cell_height).first()
    {
        return CachedCellGlyph::Resolved {
            font_id,
            glyph_id,
            glyph_rect,
            glyph_offset,
            atlas_page,
            polychrome,
            is_fallback,
        };
    }
    CachedCellGlyph::Resolved {
        font_id,
        glyph_id,
        glyph_rect: [0, 0, fallback_w, fallback_h],
        glyph_offset: [0, 0],
        atlas_page: 0,
        polychrome: is_emoji,
        is_fallback,
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_cluster_with_window(
    window: &mut Window,
    cx: &mut App,
    family: &SharedString,
    cell_text: &str,
    font_size: Pixels,
    cell_height: Pixels,
    scale: f32,
    bold: bool,
    italic: bool,
    fallback_w: u16,
    fallback_h: u16,
) -> Vec<ResolvedAtlasGlyph> {
    #[cfg(test)]
    SHAPED_CELLS.with(|count| count.set(count.get() + 1));

    let text = Arc::clone(window.text_system());
    let run = TextRun {
        len: cell_text.len(),
        font: terminal_font(family, bold, italic),
        color: rgb(0xffffff).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = text.shape_line(SharedString::new(cell_text), font_size, &[run], None);
    let backend = text.backend();
    let has_ink = line.layout.runs.iter().any(|r| {
        r.glyphs.iter().any(|g| {
            if g.id.0 == 0 {
                return false;
            }
            let params = RenderGlyphParams {
                font_id: r.font_id,
                glyph_id: g.id,
                font_size,
                subpixel_variant: point(0, 0),
                scale_factor: scale,
                is_emoji: g.is_emoji,
            };
            backend
                .glyph_raster_bounds(&params)
                .is_ok_and(|b| b.size.width.0 > 0 && b.size.height.0 > 0)
        })
    });
    if has_ink {
        let probed = probe_shaped_line_into_atlas(window, cx, &line, cell_height);
        if !probed.is_empty() {
            return probed;
        }
    }
    let mut out = Vec::new();
    for r in &line.layout.runs {
        for g in &r.glyphs {
            if g.id.0 == 0 {
                continue;
            }
            out.push((
                [0, 0, fallback_w, fallback_h],
                [
                    clamp_i16(f32::from(g.position.x) * scale),
                    clamp_i16(f32::from(g.position.y) * scale),
                ],
                0,
                g.is_emoji,
            ));
        }
    }
    out
}

#[derive(Clone, PartialEq)]
struct RetainedContext {
    window: Option<AnyWindowHandle>,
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
    has_below_background: bool,
}

impl RetainedContext {
    fn from_paint(
        paint: &GridPaint,
        window: Option<AnyWindowHandle>,
        rows: usize,
        cols: usize,
        scale: f32,
    ) -> Self {
        Self {
            window,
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
            has_below_background: paint.placements.has_below_background(),
        }
    }

    fn matches(
        &self,
        paint: &GridPaint,
        window: Option<AnyWindowHandle>,
        rows: usize,
        cols: usize,
        scale: f32,
    ) -> bool {
        self.window == window
            && self.rows == rows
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
            && self.has_below_background == paint.placements.has_below_background()
            && match (&self.palette, &paint.palette) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
                (None, None) => true,
                _ => false,
            }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ClusterCacheKey {
    text: CellText,
    bold: bool,
    italic: bool,
    enlarged: bool,
}

/// Retained GPU grid state kept persistently per pane, maintaining
/// row-indirected [`RetainedGrid`] slots, 32-byte [`GridCellInstance`] rows,
/// [`OverflowGlyph`] multi-glyph clusters, and [`GridDecorationInstance`]
/// overlays with zero allocations on same-generation blink and O(changed rows)
/// upload bytes.
pub(crate) struct RetainedGridState {
    grid: RetainedGrid,
    context: Option<RetainedContext>,
    font_ids: [Option<FontId>; 4],
    decoration_metrics: DecorationMetricsCache,
    cluster_cache: HashMap<ClusterCacheKey, Vec<ResolvedAtlasGlyph>>,
    last_tokens: Vec<u64>,
    tokens_scratch: Vec<u64>,
    row_cells_scratch: Vec<GridCellInstance>,
    placements_scratch: Vec<TexturePlacement>,
    row_has_geometry: Vec<bool>,
    last_dirty_rows: usize,
    last_upload_bytes: usize,
}

impl Default for RetainedGridState {
    fn default() -> Self {
        Self {
            grid: RetainedGrid::new(0, 0),
            context: None,
            font_ids: [None; 4],
            decoration_metrics: [None; 8],
            cluster_cache: HashMap::new(),
            last_tokens: Vec::new(),
            tokens_scratch: Vec::new(),
            row_cells_scratch: Vec::new(),
            placements_scratch: Vec::new(),
            row_has_geometry: Vec::new(),
            last_dirty_rows: 0,
            last_upload_bytes: 0,
        }
    }
}

impl RetainedGridState {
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

    fn primary_font_id(
        &mut self,
        family: &SharedString,
        bold: bool,
        italic: bool,
        text: &TextSystem,
    ) -> FontId {
        let slot = usize::from(bold) | (usize::from(italic) << 1);
        *self.font_ids[slot]
            .get_or_insert_with(|| text.resolve_font(&terminal_font(family, bold, italic)))
    }

    fn paint(
        &mut self,
        paint: &GridPaint,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let scale = window.scale_factor();
        self.sync_with_window(paint, bounds.origin, scale, Some((window, cx)));
        paint.placements.resolve_into(
            bounds,
            paint.cell_width,
            paint.cell_height,
            scale,
            &mut self.placements_scratch,
        );
        window.paint_retained_grid(bounds.origin, &self.grid, &self.placements_scratch);
        if paint.pass != RowPass::Background && self.row_has_geometry.iter().any(|&has| has) {
            paint.paint_geometry_cells(bounds, scale, &self.row_has_geometry, window);
        }
    }

    fn sync(&mut self, paint: &GridPaint, origin: Point<Pixels>, scale: f32) {
        self.sync_with_window(paint, origin, scale, None);
    }

    fn sync_with_window(
        &mut self,
        paint: &GridPaint,
        origin: Point<Pixels>,
        scale: f32,
        mut target: Option<(&mut Window, &mut App)>,
    ) {
        let window_handle = target.as_ref().map(|(w, _)| w.window_handle());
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
            .is_some_and(|ctx| ctx.matches(paint, window_handle, row_count, cols, scale));
        if !context_matches {
            let font_or_window_changed = self.context.as_ref().is_none_or(|ctx| {
                ctx.font_family != paint.font_family || ctx.window != window_handle
            });
            let metrics_changed = font_or_window_changed
                || self.context.as_ref().is_none_or(|ctx| {
                    ctx.font_size != paint.font_size
                        || ctx.cell_height != paint.cell_height
                        || ctx.scale_bits != scale.to_bits()
                });
            if font_or_window_changed {
                self.font_ids = [None; 4];
                self.grid.glyph_cache_mut().clear();
            }
            if metrics_changed {
                self.decoration_metrics = [None; 8];
                self.cluster_cache.clear();
            }
            self.grid.resize(row_count, cols);
            self.grid
                .set_cell_size(size(paint.cell_width, paint.cell_height));
            self.grid
                .glyph_cache_mut()
                .set_font_size_and_scale(f32::from(paint.font_size), scale);
            self.last_tokens.clear();
            self.row_has_geometry.clear();
            self.row_has_geometry.resize(row_count, false);
            self.context = Some(RetainedContext::from_paint(
                paint,
                window_handle,
                row_count,
                cols,
                scale,
            ));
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
                self.populate_row(
                    paint,
                    row_idx,
                    cols,
                    token,
                    scale,
                    target.as_mut().map(|(w, cx)| (&mut **w, &mut **cx)),
                );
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
                self.populate_row(
                    paint,
                    row_idx,
                    cols,
                    token,
                    scale,
                    target.as_mut().map(|(w, cx)| (&mut **w, &mut **cx)),
                );
                self.last_tokens[row_idx] = token;
                self.last_dirty_rows = 1;
                self.last_upload_bytes = cols * cell_stride;
            } else {
                self.grid.clear_dirty();
                let dirty = self.grid.sync_row_tokens(&self.tokens_scratch);
                for &row_idx in &dirty {
                    let token = self.tokens_scratch[row_idx];
                    self.populate_row(
                        paint,
                        row_idx,
                        cols,
                        token,
                        scale,
                        target.as_mut().map(|(w, cx)| (&mut **w, &mut **cx)),
                    );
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
                self.populate_row(
                    paint,
                    row_idx,
                    cols,
                    token,
                    scale,
                    target.as_mut().map(|(w, cx)| (&mut **w, &mut **cx)),
                );
            }
            self.last_tokens.clear();
            self.last_tokens.extend_from_slice(&self.tokens_scratch);
            self.last_dirty_rows = dirty.len();
            self.last_upload_bytes = dirty.len() * cols * cell_stride;
        }

        self.sync_decorations(
            paint,
            origin,
            scale,
            target.as_ref().map(|(w, _)| w.text_system().as_ref()),
        );
    }

    fn populate_row(
        &mut self,
        paint: &GridPaint,
        row_idx: usize,
        cols: usize,
        token: u64,
        scale: f32,
        mut target: Option<(&mut Window, &mut App)>,
    ) {
        #[cfg(test)]
        PAINTED_ROWS.with(|count| count.set(count.get() + 1));

        self.row_cells_scratch.clear();
        self.row_cells_scratch
            .resize(cols, GridCellInstance::default());
        self.grid.clear_overflow_row(row_idx);

        let Some(cells) = paint.rows.get(row_idx) else {
            if let Some(slot) = self.row_has_geometry.get_mut(row_idx) {
                *slot = false;
            }
            self.grid.set_row(row_idx, token, &self.row_cells_scratch);
            return;
        };

        let glyph_w = (f32::from(paint.cell_width) * scale)
            .round()
            .clamp(1.0, f32::from(u16::MAX)) as u16;
        let glyph_h = (f32::from(paint.cell_height) * scale)
            .round()
            .clamp(1.0, f32::from(u16::MAX)) as u16;
        let has_below_background = paint.placements.has_below_background();
        let mut has_geometry = false;

        for (cell, drawn) in cells.iter().zip(paint.resolve_row(row_idx, cells)) {
            let col = usize::from(cell.column);
            if col >= cols {
                continue;
            }
            let bg_rgba = if has_below_background && !cell_has_explicit_background(cell, &drawn) {
                [0, 0, 0, 0]
            } else {
                drawn.background.map_or([0, 0, 0, 0], rgba_u8)
            };
            let fg_rgba = rgba_u8(drawn.foreground);
            let col_span = cell.columns.clamp(1, 3) as u8;
            let kind = glyph_kind(cell);
            if matches!(kind, GlyphKind::Block(_) | GlyphKind::Box(_)) {
                has_geometry = true;
            }

            let (glyph_rect, glyph_offset, atlas_page, polychrome) =
                if paint.pass != RowPass::Background && kind == GlyphKind::Text {
                    let mut chars = cell.text.chars();
                    match (chars.next(), chars.next()) {
                        (Some(primary), None) if !cell.hovered_link => {
                            let resolved = if let Some((window, cx)) = target.as_mut() {
                                let text = Arc::clone(window.text_system());
                                let primary_font_id = self.primary_font_id(
                                    &paint.font_family,
                                    cell.style.bold,
                                    cell.style.italic,
                                    &text,
                                );
                                let key = GlyphCacheKey::new(
                                    primary_font_id,
                                    primary,
                                    cell.style.bold,
                                    cell.style.italic,
                                );
                                self.grid.glyph_cache_mut().resolve_or_cache(key, |_| {
                                    resolve_single_char_with_window(
                                        window,
                                        cx,
                                        &paint.font_family,
                                        paint.font_size,
                                        paint.cell_height,
                                        scale,
                                        primary_font_id,
                                        primary,
                                        cell.style.bold,
                                        cell.style.italic,
                                        glyph_w,
                                        glyph_h,
                                    )
                                })
                            } else {
                                Self::resolve_cached_glyph_headless(
                                    self.grid.glyph_cache_mut(),
                                    primary,
                                    cell.style.bold,
                                    cell.style.italic,
                                    glyph_w,
                                    glyph_h,
                                )
                            };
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
                        }
                        (Some(primary), second) => {
                            if let Some((window, cx)) = target.as_mut() {
                                let cluster_key = ClusterCacheKey {
                                    text: cell.text.clone(),
                                    bold: cell.style.bold,
                                    italic: cell.style.italic,
                                    enlarged: cell.hovered_link,
                                };
                                let glyphs =
                                    if let Some(cached) = self.cluster_cache.get(&cluster_key) {
                                        cached.as_slice()
                                    } else {
                                        let font_size = if cell.hovered_link {
                                            paint.font_size + px(1.0)
                                        } else {
                                            paint.font_size
                                        };
                                        let resolved = resolve_cluster_with_window(
                                            window,
                                            cx,
                                            &paint.font_family,
                                            cell.text.as_str(),
                                            font_size,
                                            paint.cell_height,
                                            scale,
                                            cell.style.bold,
                                            cell.style.italic,
                                            glyph_w,
                                            glyph_h,
                                        );
                                        if self.cluster_cache.len() >= MAX_DISTINCT_SHAPES {
                                            self.cluster_cache.clear();
                                        }
                                        self.cluster_cache
                                            .entry(cluster_key)
                                            .or_insert(resolved)
                                            .as_slice()
                                    };
                                let mut iter = glyphs.iter().copied();
                                let first = iter.next().unwrap_or(([0, 0, 0, 0], [0, 0], 0, false));
                                for (o_rect, o_offset, o_page, o_poly) in iter {
                                    self.grid.push_overflow_glyph(
                                        row_idx,
                                        OverflowGlyph {
                                            row_slot: 0,
                                            col: cell.column,
                                            glyph_rect: o_rect,
                                            glyph_offset: o_offset,
                                            fg_rgba,
                                            flags: pack_cell_flags(o_page, col_span, o_poly),
                                            reserved: 0,
                                        },
                                    );
                                }
                                first
                            } else {
                                let resolved = Self::resolve_cached_glyph_headless(
                                    self.grid.glyph_cache_mut(),
                                    primary,
                                    cell.style.bold,
                                    cell.style.italic,
                                    glyph_w,
                                    glyph_h,
                                );
                                for extra_ch in second.into_iter().chain(chars) {
                                    if let CachedCellGlyph::Resolved {
                                        glyph_rect,
                                        glyph_offset,
                                        atlas_page,
                                        polychrome,
                                        ..
                                    } = Self::resolve_cached_glyph_headless(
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
                                                flags: pack_cell_flags(
                                                    atlas_page, col_span, polychrome,
                                                ),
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
                            }
                        }
                        (None, _) => ([0, 0, 0, 0], [0, 0], 0, false),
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

        if let Some(slot) = self.row_has_geometry.get_mut(row_idx) {
            *slot = has_geometry;
        }
        self.grid.set_row(row_idx, token, &self.row_cells_scratch);
    }

    fn resolve_cached_glyph_headless(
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

    fn sync_decorations(
        &mut self,
        paint: &GridPaint,
        origin: Point<Pixels>,
        scale: f32,
        text: Option<&TextSystem>,
    ) {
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

                let deco_metrics = if (has_underline || has_strike)
                    && let Some(text) = text
                {
                    let slot =
                        decoration_slot(cell.style.bold, cell.style.italic, cell.hovered_link);
                    Some(*self.decoration_metrics[slot].get_or_insert_with(|| {
                        let font =
                            terminal_font(&paint.font_family, cell.style.bold, cell.style.italic);
                        let font_size =
                            paint.font_size + if cell.hovered_link { px(1.0) } else { px(0.0) };
                        let font_id = text.resolve_font(&font);
                        DecorationMetrics {
                            baseline: text.baseline_offset(font_id, font_size, paint.cell_height),
                            descent: text.descent(font_id, font_size),
                            ascent: text.ascent(font_id, font_size),
                        }
                    }))
                } else {
                    None
                };

                if has_underline && let Some(kind) = underline_decoration_kind(cell.style.underline)
                {
                    let color = match cell.style.underline_color {
                        SnapshotColor::Default => drawn.foreground,
                        other @ (SnapshotColor::Palette(_) | SnapshotColor::Rgb(_)) => {
                            resolve(other, paint.default_fg, paint.palette.as_deref())
                        }
                    };
                    let y_px = if let Some(m) = deco_metrics {
                        let y_logical = f32::from(top.pixels())
                            + f32::from(m.baseline)
                            + f32::from(m.descent) * 0.618;
                        (y_logical * effective_scale)
                            .clamp(top_px, (bottom_px - thickness).max(top_px))
                    } else {
                        (bottom_px - thickness).max(top_px)
                    };
                    self.grid.push_decoration(GridDecorationInstance {
                        bounds: [left_px, y_px, width_px, thickness],
                        color_rgba: rgba_u8(color),
                        kind,
                    });
                }

                if has_strike {
                    let y_px = if let Some(m) = deco_metrics {
                        let y_logical = f32::from(top.pixels())
                            + (f32::from(m.ascent) * 0.5 + f32::from(m.baseline)) * 0.5;
                        (y_logical * effective_scale)
                            .clamp(top_px, (bottom_px - thickness).max(top_px))
                    } else {
                        top_px + (row_h_px - thickness) * 0.5
                    };
                    self.grid.push_decoration(GridDecorationInstance {
                        bounds: [left_px, y_px, width_px, thickness],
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

/// Persistent per-pane retained GPU grid state kept across frames so unchanged
/// rows reuse their GPU slots and cached atlas rects.
#[derive(Default)]
pub(crate) struct RowPaints {
    /// Retained GPU grid state updated on every frame.
    retained: RetainedGridState,
}

impl RowPaints {
    #[cfg(test)]
    pub(crate) fn retained(&self) -> &RetainedGridState {
        &self.retained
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
    placements: GridPlacements,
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

    /// Submits this grid's [`RetainedGrid`] and attached [`TexturePlacement`]s
    /// directly to `window.paint_retained_grid`.
    #[cfg(test)]
    pub(crate) fn paint_retained_surface(
        &self,
        state: &mut RetainedGridState,
        origin: Point<Pixels>,
        placements: &[TexturePlacement],
        window: &mut Window,
        cx: &mut App,
    ) {
        let scale = window.scale_factor();
        state.sync_with_window(self, origin, scale, Some((window, cx)));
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
            placements: GridPlacements::default(),
        }
    }

    /// Attaches live Kitty/image placements to be submitted alongside this
    /// grid in a single [`Window::paint_retained_grid`] call.
    pub(crate) fn with_placements(mut self, placements: GridPlacements) -> Self {
        self.placements = placements;
        self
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

/// The snapped rectangle one cell occupies.
///
/// Bundled rather than passed as four separate lengths: the block and box
/// geometry passes need a cell's edges, and four positional `Pixels` at a call
/// site is exactly the kind of argument list a transposition hides in.
#[derive(Clone, Copy)]
struct CellBounds {
    left: Snapped,
    right: Snapped,
    top: Snapped,
    bottom: Snapped,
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
        let width = f32::from(self.cell_width);
        let height = f32::from(self.cell_height);
        if width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0 {
            if let Some(kept) = self.row_paints.clone() {
                let mut kept = kept.borrow_mut();
                kept.retained.paint(self, bounds, window, cx);
            } else {
                let mut state = RetainedGridState::default();
                state.paint(self, bounds, window, cx);
            }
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
    /// The cursor on row `index`, if it is drawn there.
    fn row_cursor(&self, index: usize) -> Option<CursorSnapshot> {
        self.cursor
            .filter(|cursor| cursor.visible && usize::from(cursor.row) == index)
    }

    /// Paints any block-element or box-drawing geometry cells on rows flagged
    /// during retained grid sync.
    fn paint_geometry_cells(
        &self,
        bounds: Bounds<Pixels>,
        scale: f32,
        row_has_geometry: &[bool],
        window: &mut Window,
    ) {
        let edge = |column: Col| column_edge(bounds.origin.x, self.cell_width, column, scale);
        let row_edge = |row: Row| row_edge(bounds.origin.y, self.cell_height, row, scale);
        for (index, cells) in self.rows.iter().enumerate() {
            if !row_has_geometry.get(index).copied().unwrap_or(false) {
                continue;
            }
            let top = row_edge(Row(index));
            let bottom = row_edge(Row(index + 1));
            for (cell, drawn) in cells.iter().zip(self.resolve_row(index, cells)) {
                let kind = glyph_kind(cell);
                if !matches!(kind, GlyphKind::Block(_) | GlyphKind::Box(_)) {
                    continue;
                }
                let span = cell.span();
                let cell_bounds = CellBounds {
                    left: edge(Col(span.start)),
                    right: edge(Col(span.end)),
                    top,
                    bottom,
                };
                match kind {
                    GlyphKind::Block(shape) => {
                        self.paint_block(shape, &drawn, cell_bounds, scale, window);
                    }
                    GlyphKind::Box(glyph) => {
                        self.paint_box(glyph, &drawn, cell_bounds, scale, window);
                    }
                    GlyphKind::Blank | GlyphKind::Text => {}
                }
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
}

impl IntoElement for GridPaint {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[cfg(test)]
mod tests;
