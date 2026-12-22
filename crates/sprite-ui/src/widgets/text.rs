//! Text elements (`&'static str`, `String`, `SharedString`), `StyledText`, `TextLayout`,
//! `WrappedLine`, and `ShapedLine::paint` / `paint_background`.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use crate::app::App;
use crate::element::{Element, ElementId, GlobalElementId, InspectorElementId, IntoElement};
use crate::entity::Result;
use crate::geometry::{Bounds, Hsla, Pixels, Point, SharedString, bounds, fill, point, px, size};
use crate::gpu::{AtlasTextureId, AtlasTextureKind, AtlasTile};
use crate::layout::{AvailableSpace, LayoutId};
use crate::platform::{
    DecorationRun, LineLayout, RenderGlyphParams, ShapedLine, StrikethroughStyle, TextRun,
    UnderlineStyle,
};
use crate::style::{HighlightStyle, Style, TextAlign, TextOverflow, TextStyle, WhiteSpace};
use crate::window::Window;

/// Line-wrap boundary pointing to `(run_ix, glyph_ix)` inside an unwrapped [`LineLayout`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WrapBoundary {
    /// Run index inside [`LineLayout::runs`].
    pub run_ix: usize,
    /// Glyph index inside that run's `glyphs`.
    pub glyph_ix: usize,
}

/// Wrapped single-paragraph layout derived from an unwrapped [`LineLayout`].
#[derive(Clone, Debug, Default)]
pub struct WrappedLineLayout {
    /// Underlying unwrapped line metrics and runs.
    pub unwrapped_layout: Arc<LineLayout>,
    /// Wrap break positions.
    pub wrap_boundaries: Vec<WrapBoundary>,
    /// Optional wrap constraint width.
    pub wrap_width: Option<Pixels>,
}

impl WrappedLineLayout {
    /// Total byte length of the paragraph text.
    pub fn len(&self) -> usize {
        self.unwrapped_layout.len
    }

    /// Returns `true` if the paragraph is empty.
    pub fn is_empty(&self) -> bool {
        self.unwrapped_layout.len == 0
    }
}

/// Shaped, decorated, and wrapped paragraph line.
#[derive(Clone, Debug, Default)]
pub struct WrappedLine {
    /// Shared wrapped layout metrics.
    pub layout: Arc<WrappedLineLayout>,
    /// Source line text.
    pub text: SharedString,
    /// Decoration runs covering `text`.
    pub decoration_runs: Vec<DecorationRun>,
}

impl WrappedLine {
    /// Byte length of the underlying unwrapped line.
    pub fn len(&self) -> usize {
        self.layout.len()
    }

    /// Returns `true` if the line is empty.
    pub fn is_empty(&self) -> bool {
        self.layout.is_empty()
    }

    /// Computes horizontal position for byte `index` relative to `(0, 0)`.
    pub fn position_for_index(&self, index: usize, line_height: Pixels) -> Option<Point<Pixels>> {
        let unwrapped = &self.layout.unwrapped_layout;
        if index > unwrapped.len {
            return None;
        }
        let mut line_ix = 0_usize;
        let mut line_start_x = Pixels::ZERO;
        for boundary in &self.layout.wrap_boundaries {
            if let Some(glyph) = unwrapped
                .runs
                .get(boundary.run_ix)
                .and_then(|r| r.glyphs.get(boundary.glyph_ix))
            {
                if glyph.index <= index {
                    line_ix += 1;
                    line_start_x = glyph.position.x;
                } else {
                    break;
                }
            }
        }
        let x = unwrapped.x_for_index(index) - line_start_x;
        Some(point(x, px(line_ix as f32 * line_height.0)))
    }

    /// Finds the nearest UTF-8 byte index for local `position`.
    pub fn index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
    ) -> std::result::Result<usize, usize> {
        let unwrapped = &self.layout.unwrapped_layout;
        if unwrapped.len == 0 {
            return Ok(0);
        }
        let lh = line_height.0.max(1.0);
        let row = (position.y.0 / lh).floor().max(0.0) as usize;
        let num_rows = self.layout.wrap_boundaries.len() + 1;
        if row >= num_rows {
            return Err(unwrapped.len);
        }
        let line_start_x = if row == 0 {
            Pixels::ZERO
        } else if let Some(b) = self.layout.wrap_boundaries.get(row - 1) {
            unwrapped
                .runs
                .get(b.run_ix)
                .and_then(|r| r.glyphs.get(b.glyph_ix))
                .map_or(Pixels::ZERO, |g| g.position.x)
        } else {
            Pixels::ZERO
        };

        let target_x = line_start_x + position.x;
        let idx = unwrapped.index_for_x(target_x).unwrap_or(unwrapped.len);
        if position.y.0 < 0.0 || position.x.0 < 0.0 {
            Err(idx)
        } else {
            Ok(idx)
        }
    }

    /// Paints this wrapped line's text and decorations at `origin`.
    pub fn paint(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        bounds_opt: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<()> {
        let align_width = bounds_opt.map(|b| b.size.width).or(self.layout.wrap_width);
        paint_line(
            origin,
            &self.layout.unwrapped_layout,
            line_height,
            align,
            align_width,
            &self.decoration_runs,
            &self.layout.wrap_boundaries,
            window,
            cx,
        );
        Ok(())
    }

    /// Paints background highlights for this wrapped line at `origin`.
    pub fn paint_background(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        bounds_opt: Option<Bounds<Pixels>>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<()> {
        let align_width = bounds_opt.map(|b| b.size.width).or(self.layout.wrap_width);
        paint_line_background(
            origin,
            &self.layout.unwrapped_layout,
            line_height,
            align,
            align_width,
            &self.decoration_runs,
            &self.layout.wrap_boundaries,
            window,
            cx,
        );
        Ok(())
    }
}

impl ShapedLine {
    /// Paints this shaped line of text and its decorations at `origin`.
    pub fn paint(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<()> {
        paint_line(
            origin,
            &self.layout,
            line_height,
            TextAlign::default(),
            None,
            &self.decoration_runs,
            &[],
            window,
            cx,
        );
        Ok(())
    }

    /// Paints background highlights for this shaped line at `origin`.
    pub fn paint_background(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<()> {
        paint_line_background(
            origin,
            &self.layout,
            line_height,
            TextAlign::default(),
            None,
            &self.decoration_runs,
            &[],
            window,
            cx,
        );
        Ok(())
    }
}

fn aligned_origin_x(
    origin: Point<Pixels>,
    align_width: Pixels,
    line_start_x: Pixels,
    align: TextAlign,
    line_width: Pixels,
) -> Pixels {
    let remaining = (align_width.0 - line_width.0).max(0.0);
    let offset = match align {
        TextAlign::Left => 0.0,
        TextAlign::Center => remaining * 0.5,
        TextAlign::Right => remaining,
    };
    px(origin.x.0 + offset - line_start_x.0)
}

#[allow(clippy::too_many_arguments)]
fn paint_line_background(
    origin: Point<Pixels>,
    layout: &LineLayout,
    line_height: Pixels,
    align: TextAlign,
    align_width: Option<Pixels>,
    decoration_runs: &[DecorationRun],
    wrap_boundaries: &[WrapBoundary],
    window: &mut Window,
    _cx: &mut App,
) {
    let line_bounds = bounds(
        origin,
        size(
            align_width.unwrap_or(layout.width),
            px(line_height.0 * (wrap_boundaries.len() as f32 + 1.0)),
        ),
    );
    window.paint_layer(line_bounds, |window| {
        let mut cursor_byte = 0_usize;
        for run in decoration_runs {
            let run_end = cursor_byte + run.len as usize;
            if let Some(bg) = run.background_color {
                let start_x = layout.x_for_index(cursor_byte);
                let end_x = layout.x_for_index(run_end);
                let width = px((end_x.0 - start_x.0).max(0.0));
                if width.0 > 0.0 {
                    let x = aligned_origin_x(
                        origin,
                        align_width.unwrap_or(layout.width),
                        Pixels::ZERO,
                        align,
                        layout.width,
                    ) + start_x;
                    window.paint_quad(fill(
                        bounds(point(x, origin.y), size(width, line_height)),
                        bg,
                    ));
                }
            }
            cursor_byte = run_end;
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn paint_line(
    origin: Point<Pixels>,
    layout: &LineLayout,
    line_height: Pixels,
    align: TextAlign,
    align_width: Option<Pixels>,
    decoration_runs: &[DecorationRun],
    wrap_boundaries: &[WrapBoundary],
    window: &mut Window,
    _cx: &mut App,
) {
    let line_bounds = bounds(
        origin,
        size(
            align_width.unwrap_or(layout.width).max(layout.width),
            px(line_height.0 * (wrap_boundaries.len() as f32 + 1.0)),
        ),
    );
    window.paint_layer(line_bounds, |window| {
        let mut dec_iter = decoration_runs.iter();
        let mut run_end = 0_usize;
        let mut color = window.text_style().color;
        let mut current_underline: Option<(Point<Pixels>, UnderlineStyle)> = None;
        let mut current_strike: Option<(Point<Pixels>, StrikethroughStyle)> = None;

        if let Some(first_dec) = dec_iter.next() {
            run_end = first_dec.len as usize;
            color = first_dec.color;
            if let Some(u) = first_dec.underline {
                current_underline = Some((origin, u));
            }
            if let Some(s) = first_dec.strikethrough {
                current_strike = Some((origin, s));
            }
        }

        let mut wraps = wrap_boundaries.iter().peekable();
        let mut row = 0_usize;
        let mut line_start_x = Pixels::ZERO;
        let mut base_x = aligned_origin_x(
            origin,
            align_width.unwrap_or(layout.width),
            line_start_x,
            align,
            layout.width,
        );
        let glyph_w = px((layout.font_size.0 * 0.6).max(1.0));
        let scale = window.scale_factor();
        let inv_scale = if scale.is_finite() && scale > 0.0 {
            1.0 / scale
        } else {
            1.0
        };
        let padding_top = ((line_height.0 - layout.ascent.0 - layout.descent.0) * 0.5).max(0.0);
        let has_gpu = window.has_gpu_backend();

        for (run_ix, run) in layout.runs.iter().enumerate() {
            for (glyph_ix, glyph) in run.glyphs.iter().enumerate() {
                if wraps.peek() == Some(&&WrapBoundary { run_ix, glyph_ix }) {
                    wraps.next();
                    row += 1;
                    line_start_x = glyph.position.x;
                    base_x = aligned_origin_x(
                        origin,
                        align_width.unwrap_or(layout.width),
                        line_start_x,
                        align,
                        layout.width,
                    );
                }

                while glyph.index >= run_end {
                    let Some(next_dec) = dec_iter.next() else {
                        break;
                    };
                    if let Some((u_origin, u_style)) = current_underline.take() {
                        let width = px((base_x.0 + glyph.position.x.0 - u_origin.x.0).max(0.0));
                        window.paint_underline(
                            point(u_origin.x, px(u_origin.y.0 + line_height.0 - 2.0)),
                            width,
                            &u_style,
                        );
                    }
                    if let Some((s_origin, s_style)) = current_strike.take() {
                        let width = px((base_x.0 + glyph.position.x.0 - s_origin.x.0).max(0.0));
                        window.paint_strikethrough(
                            point(s_origin.x, px(s_origin.y.0 + line_height.0 * 0.5)),
                            width,
                            &s_style,
                        );
                    }
                    run_end += next_dec.len as usize;
                    color = next_dec.color;
                    let gy = px(origin.y.0 + row as f32 * line_height.0);
                    let gx = base_x + glyph.position.x;
                    if let Some(u) = next_dec.underline {
                        current_underline = Some((point(gx, gy), u));
                    }
                    if let Some(s) = next_dec.strikethrough {
                        current_strike = Some((point(gx, gy), s));
                    }
                }

                let gx = base_x + glyph.position.x;
                let gy = px(origin.y.0 + row as f32 * line_height.0);
                let params = RenderGlyphParams {
                    font_id: run.font_id,
                    glyph_id: glyph.id,
                    font_size: layout.font_size,
                    subpixel_variant: point(0, 0),
                    scale_factor: scale,
                    is_emoji: glyph.is_emoji,
                };
                if let Some((tile, raster_bounds)) = window.get_or_rasterize_glyph(&params) {
                    let baseline_y = gy.0 + padding_top + layout.ascent.0 + glyph.position.y.0;
                    let dev_x = (gx.0 * scale).round() + raster_bounds.origin.x.0 as f32;
                    let dev_y = (baseline_y * scale).round() + raster_bounds.origin.y.0 as f32;
                    let glyph_bounds = bounds(
                        point(px(dev_x * inv_scale), px(dev_y * inv_scale)),
                        size(
                            px(raster_bounds.size.width.0 as f32 * inv_scale),
                            px(raster_bounds.size.height.0 as f32 * inv_scale),
                        ),
                    );
                    if glyph.is_emoji {
                        window.paint_emoji(glyph_bounds, tile);
                    } else {
                        window.paint_glyph(glyph_bounds, tile, color);
                    }
                } else if !has_gpu {
                    let glyph_bounds = bounds(point(gx, gy), size(glyph_w, line_height));
                    let tile = AtlasTile {
                        texture_id: AtlasTextureId {
                            index: 0,
                            kind: if glyph.is_emoji {
                                AtlasTextureKind::Polychrome
                            } else {
                                AtlasTextureKind::Monochrome
                            },
                        },
                        tile_id: glyph.id.0,
                        padding: 0,
                        bounds: glyph_bounds.to_device_pixels(scale),
                    };
                    if glyph.is_emoji {
                        window.paint_emoji(glyph_bounds, tile);
                    } else {
                        window.paint_glyph(glyph_bounds, tile, color);
                    }
                }
            }
        }

        let end_x = base_x + layout.width;
        if let Some((u_origin, u_style)) = current_underline.take() {
            let width = px((end_x.0 - u_origin.x.0).max(0.0));
            window.paint_underline(
                point(u_origin.x, px(u_origin.y.0 + line_height.0 - 2.0)),
                width,
                &u_style,
            );
        }
        if let Some((s_origin, s_style)) = current_strike.take() {
            let width = px((end_x.0 - s_origin.x.0).max(0.0));
            window.paint_strikethrough(
                point(s_origin.x, px(s_origin.y.0 + line_height.0 * 0.5)),
                width,
                &s_style,
            );
        }
    });
}

#[derive(Default)]
struct TextLayoutInner {
    text: Option<SharedString>,
    lines: Vec<WrappedLine>,
    line_byte_offsets: Vec<usize>,
    bounds: Option<Bounds<Pixels>>,
    line_height: Pixels,
    align: TextAlign,
}

/// Shared handle to computed text layout lines and bounds for index/position hit-testing.
#[derive(Clone, Default)]
pub struct TextLayout(Rc<RefCell<TextLayoutInner>>);

impl std::fmt::Debug for TextLayout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = self.0.borrow();
        f.debug_struct("TextLayout")
            .field("len", &inner.text.as_ref().map_or(0, |t| t.len()))
            .field("lines", &inner.lines.len())
            .field("bounds", &inner.bounds)
            .finish()
    }
}

impl TextLayout {
    /// Creates a new empty [`TextLayout`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the underlying laid-out text string, if laid out.
    pub fn text(&self) -> Option<SharedString> {
        self.0.borrow().text.clone()
    }

    /// Returns the total UTF-8 byte length of the laid-out text.
    pub fn len(&self) -> usize {
        self.0.borrow().text.as_ref().map_or(0, |t| t.len())
    }

    /// Returns `true` if the text is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the resolved line height in logical pixels.
    pub fn line_height(&self) -> Pixels {
        self.0.borrow().line_height
    }

    /// Returns the most recently prepainted bounds of this text block.
    pub fn bounds(&self) -> Bounds<Pixels> {
        self.0.borrow().bounds.unwrap_or_default()
    }

    /// Returns the [`LineLayout`] containing UTF-8 byte `index`.
    pub fn line_layout_for_index(&self, index: usize) -> Option<Arc<LineLayout>> {
        let inner = self.0.borrow();
        for (i, line) in inner.lines.iter().enumerate() {
            let start = inner.line_byte_offsets.get(i).copied().unwrap_or(0);
            let end = start + line.len();
            if index >= start && index <= end {
                return Some(Arc::clone(&line.layout.unwrapped_layout));
            }
        }
        None
    }

    /// Computes the window-space pixel position for UTF-8 byte `index`.
    pub fn position_for_index(&self, index: usize) -> Option<Point<Pixels>> {
        let inner = self.0.borrow();
        let origin = inner.bounds?.origin;
        let line_height = inner.line_height;
        let mut y = origin.y;

        for (i, line) in inner.lines.iter().enumerate() {
            let start = inner.line_byte_offsets.get(i).copied().unwrap_or(0);
            let end = start + line.len();
            if index >= start && index <= end {
                let local = line.position_for_index(index - start, line_height)?;
                return Some(point(origin.x + local.x, y + local.y));
            }
            let visual_lines = line.layout.wrap_boundaries.len() + 1;
            y += px(visual_lines as f32 * line_height.0);
        }
        None
    }

    /// Maps window-space `position` to the nearest UTF-8 byte index (`Ok` if inside, `Err` if clamped).
    pub fn index_for_position(&self, position: Point<Pixels>) -> std::result::Result<usize, usize> {
        let inner = self.0.borrow();
        let Some(bounds) = inner.bounds else {
            return Err(0);
        };
        if inner.lines.is_empty() {
            return Ok(0);
        }
        if position.y < bounds.origin.y {
            return Err(0);
        }
        let line_height = inner.line_height;
        let mut y = bounds.origin.y;

        for (i, line) in inner.lines.iter().enumerate() {
            let start = inner.line_byte_offsets.get(i).copied().unwrap_or(0);
            let visual_lines = line.layout.wrap_boundaries.len() + 1;
            let block_h = px(visual_lines as f32 * line_height.0);
            if position.y < y + block_h {
                let local = point(position.x - bounds.origin.x, position.y - y);
                return match line.index_for_position(local, line_height) {
                    Ok(rel) => Ok(start + rel),
                    Err(rel) => Err(start + rel),
                };
            }
            y += block_h;
        }
        Err(inner.text.as_ref().map_or(0, |t| t.len()))
    }

    fn layout(
        &self,
        text: SharedString,
        runs: Option<&[TextRun]>,
        window: &mut Window,
        _cx: &mut App,
    ) -> LayoutId {
        let text_style = window.text_style();
        let rem_size = window.rem_size();
        let font_size = text_style.font_size.to_pixels(rem_size);
        let line_height = text_style.line_height_in_pixels(rem_size);

        let default_runs: Vec<TextRun>;
        let active_runs: &[TextRun] = match runs {
            Some(r) => r,
            None => {
                default_runs = vec![text_style.to_run(text.len())];
                &default_runs
            }
        };

        {
            let mut inner = self.0.borrow_mut();
            inner.text = Some(text.clone());
            inner.line_height = line_height;
            inner.align = text_style.text_align;
        }

        let self_clone = self.clone();
        let runs_owned = active_runs.to_vec();
        let text_for_measure = text;

        window.request_measured_layout(
            Style::default(),
            move |known_dims, available_space, window, cx| {
                let wrap_width = match (
                    text_style.white_space,
                    known_dims.width,
                    available_space.width,
                ) {
                    (WhiteSpace::Nowrap, _, _) => None,
                    (WhiteSpace::Normal, Some(w), _) => Some(w),
                    (WhiteSpace::Normal, None, AvailableSpace::Definite(w)) => Some(w),
                    (WhiteSpace::Normal, None, AvailableSpace::MinContent) => Some(px(1.0)),
                    (WhiteSpace::Normal, None, AvailableSpace::MaxContent) => None,
                };
                let truncate_width = known_dims.width.or(match available_space.width {
                    AvailableSpace::Definite(w) => Some(w),
                    AvailableSpace::MinContent | AvailableSpace::MaxContent => None,
                });

                let shaped_lines = shape_paragraphs(
                    &text_for_measure,
                    font_size,
                    &runs_owned,
                    wrap_width,
                    truncate_width,
                    text_style.text_overflow.as_ref(),
                    text_style.line_clamp,
                    &text_style,
                    window,
                    cx,
                );

                let mut max_w = Pixels::ZERO;
                let mut total_visual_lines = 0_usize;
                let mut offsets = Vec::with_capacity(shaped_lines.len());
                let mut byte_cursor = 0_usize;

                for (i, line) in shaped_lines.iter().enumerate() {
                    offsets.push(byte_cursor);
                    byte_cursor += line.text.len();
                    if i + 1 < shaped_lines.len() {
                        byte_cursor += 1; // '\n'
                    }
                    let line_w = wrap_width.map_or(line.layout.unwrapped_layout.width, |w| {
                        px(line.layout.unwrapped_layout.width.0.min(w.0))
                    });
                    if line_w > max_w {
                        max_w = line_w;
                    }
                    total_visual_lines += line.layout.wrap_boundaries.len() + 1;
                }

                let total_h = px((total_visual_lines.max(1) as f32) * line_height.0);
                let measured = size(
                    known_dims.width.unwrap_or(max_w),
                    known_dims.height.unwrap_or(total_h),
                );

                let mut inner = self_clone.0.borrow_mut();
                inner.lines = shaped_lines;
                inner.line_byte_offsets = offsets;
                measured
            },
        )
    }

    fn prepaint(&self, bounds: Bounds<Pixels>) {
        self.0.borrow_mut().bounds = Some(bounds);
    }

    fn paint(&self, window: &mut Window, cx: &mut App) {
        let (lines, bounds_opt, line_height, align) = {
            let inner = self.0.borrow();
            (
                inner.lines.clone(),
                inner.bounds,
                inner.line_height,
                inner.align,
            )
        };
        let Some(bounds) = bounds_opt else {
            return;
        };

        let mut y = bounds.origin.y;
        for line in &lines {
            if let Err(_err) = line.paint_background(
                point(bounds.origin.x, y),
                line_height,
                align,
                Some(bounds),
                window,
                cx,
            ) {}
            if let Err(_err) = line.paint(
                point(bounds.origin.x, y),
                line_height,
                align,
                Some(bounds),
                window,
                cx,
            ) {}
            let visual_lines = line.layout.wrap_boundaries.len() + 1;
            y += px(visual_lines as f32 * line_height.0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn shape_paragraphs(
    text: &str,
    font_size: Pixels,
    runs: &[TextRun],
    wrap_width: Option<Pixels>,
    truncate_width: Option<Pixels>,
    text_overflow: Option<&TextOverflow>,
    line_clamp: Option<usize>,
    text_style: &TextStyle,
    window: &Window,
    _cx: &App,
) -> Vec<WrappedLine> {
    let ts = window.text_system();
    let mut result = Vec::new();
    let mut byte_offset = 0_usize;
    let max_lines = line_clamp.unwrap_or(usize::MAX);

    for raw_line in text.split('\n') {
        if result.len() >= max_lines {
            break;
        }
        let line_end = byte_offset + raw_line.len();
        let mut line_runs = slice_runs_range(runs, byte_offset..line_end);
        let mut line_text = SharedString::new(raw_line.to_owned());

        if let (Some(TextOverflow::Truncate(suffix)), Some(w)) =
            (text_overflow, wrap_width.or(truncate_width))
            && line_clamp.is_none_or(|c| c <= 1)
        {
            let font = line_runs
                .first()
                .map_or_else(|| text_style.font(), |r| r.font.clone());
            let mut wrapper = ts.line_wrapper(font, font_size);
            line_text = wrapper.truncate_line(line_text, w, suffix.as_str(), &mut line_runs);
        }

        let shaped = ts.shape_line(line_text.clone(), font_size, &line_runs, None);
        let mut wrap_boundaries = Vec::new();

        if let Some(w) = wrap_width {
            let font = line_runs
                .first()
                .map_or_else(|| text_style.font(), |r| r.font.clone());
            let mut wrapper = ts.line_wrapper(font, font_size);
            let ranges = wrapper.wrap_line(line_text.as_str(), w);
            for range in ranges.into_iter().skip(1) {
                if let Some((run_ix, glyph_ix)) = find_glyph_at_byte(&shaped.layout, range.start) {
                    wrap_boundaries.push(WrapBoundary { run_ix, glyph_ix });
                }
            }
            if let Some(clamp) = line_clamp {
                let remaining = clamp.saturating_sub(result.len());
                if remaining > 0 && wrap_boundaries.len() >= remaining {
                    wrap_boundaries.truncate(remaining - 1);
                }
            }
        }

        result.push(WrappedLine {
            layout: Arc::new(WrappedLineLayout {
                unwrapped_layout: shaped.layout,
                wrap_boundaries,
                wrap_width,
            }),
            text: shaped.text,
            decoration_runs: shaped.decoration_runs,
        });

        byte_offset = line_end + 1;
    }

    result
}

fn find_glyph_at_byte(layout: &LineLayout, byte_idx: usize) -> Option<(usize, usize)> {
    for (run_ix, run) in layout.runs.iter().enumerate() {
        for (glyph_ix, glyph) in run.glyphs.iter().enumerate() {
            if glyph.index >= byte_idx {
                return Some((run_ix, glyph_ix));
            }
        }
    }
    None
}

fn slice_runs_range(runs: &[TextRun], range: Range<usize>) -> Vec<TextRun> {
    let mut offset = 0_usize;
    let mut out = Vec::new();
    for run in runs {
        let start = offset;
        offset += run.len;
        let overlap_start = start.max(range.start);
        let overlap_end = offset.min(range.end);
        if overlap_start < overlap_end {
            let mut r = run.clone();
            r.len = overlap_end - overlap_start;
            out.push(r);
        }
    }
    out
}

impl Element for &'static str {
    type RequestLayoutState = TextLayout;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let layout = TextLayout::default();
        let layout_id = layout.layout(SharedString::new_static(self), None, window, cx);
        (layout_id, layout)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        state.prepaint(bounds);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        state.paint(window, cx);
    }
}

impl IntoElement for &'static str {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl IntoElement for String {
    type Element = SharedString;

    fn into_element(self) -> Self::Element {
        SharedString::new(self)
    }
}

impl Element for SharedString {
    type RequestLayoutState = TextLayout;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let layout = TextLayout::default();
        let layout_id = layout.layout(self.clone(), None, window, cx);
        (layout_id, layout)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        state.prepaint(bounds);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        state.paint(window, cx);
    }
}

impl IntoElement for SharedString {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// Multi-run styled text element exposing [`TextLayout`] for hit-testing and caret mapping.
pub struct StyledText {
    text: SharedString,
    runs: Option<Vec<TextRun>>,
    delayed_highlights: Option<Vec<(Range<usize>, HighlightStyle)>>,
    layout: TextLayout,
}

impl StyledText {
    /// Creates a [`StyledText`] element for `text`.
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            runs: None,
            delayed_highlights: None,
            layout: TextLayout::default(),
        }
    }

    /// Returns a handle to the shared [`TextLayout`] populated during layout/prepaint.
    pub fn layout(&self) -> &TextLayout {
        &self.layout
    }

    /// Sets explicit [`TextRun`]s covering `self.text`.
    pub fn with_runs(mut self, runs: Vec<TextRun>) -> Self {
        self.runs = Some(runs);
        self
    }

    /// Sets sparse highlight ranges applied over the inherited [`TextStyle`].
    pub fn with_highlights(
        mut self,
        highlights: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
    ) -> Self {
        self.delayed_highlights = Some(highlights.into_iter().collect());
        self
    }

    /// Computes and sets runs from `default_style` plus `highlights`.
    pub fn with_default_highlights(
        mut self,
        default_style: &TextStyle,
        highlights: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
    ) -> Self {
        let runs = Self::compute_runs(&self.text, default_style, highlights);
        self.runs = Some(runs);
        self
    }

    /// Splits `text` into contiguous [`TextRun`]s combining `default_style` and `highlights`.
    pub fn compute_runs(
        text: &str,
        default_style: &TextStyle,
        highlights: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
    ) -> Vec<TextRun> {
        let len = text.len();
        if len == 0 {
            return Vec::new();
        }
        let mut boundaries = vec![0_usize, len];
        let collected: Vec<(Range<usize>, HighlightStyle)> = highlights.into_iter().collect();
        for (range, _) in &collected {
            let start = range.start.min(len);
            let end = range.end.min(len);
            if start < end {
                boundaries.push(start);
                boundaries.push(end);
            }
        }
        boundaries.sort_unstable();
        boundaries.dedup();

        let mut runs = Vec::with_capacity(boundaries.len().saturating_sub(1));
        for pair in boundaries.windows(2) {
            let start = pair[0];
            let end = pair[1];
            if start >= end {
                continue;
            }
            let mut seg_style = default_style.clone();
            for (range, hl) in &collected {
                if range.start <= start && range.end >= end {
                    seg_style = seg_style.highlight(hl.clone());
                }
            }
            runs.push(seg_style.to_run(end - start));
        }
        runs
    }
}

impl Element for StyledText {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let runs = if let Some(r) = &self.runs {
            r.clone()
        } else if let Some(hl) = self.delayed_highlights.take() {
            let ts = window.text_style();
            let computed = Self::compute_runs(&self.text, &ts, hl);
            self.runs = Some(computed.clone());
            computed
        } else {
            let ts = window.text_style();
            vec![ts.to_run(self.text.len())]
        };

        let layout_id = self
            .layout
            .layout(self.text.clone(), Some(&runs), window, cx);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        self.layout.prepaint(bounds);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.layout.paint(window, cx);
    }
}

impl IntoElement for StyledText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// Helper re-exporting [`Hsla`] highlight convenience if needed.
#[allow(dead_code)]
fn _default_color_hint() -> Hsla {
    crate::geometry::black()
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;
    use crate::app::AppContext as _;
    use crate::element::ParentElement as _;
    use crate::geometry::{red, size};
    use crate::gpu::DrawnKind;
    use crate::platform::{HeadlessPlatform, WindowBounds, WindowOptions, ink_test_glyphs};
    use crate::style::Styled as _;
    use crate::view::Render;
    use crate::widgets::div;

    #[test]
    fn styled_text_layout_positions_highlights_and_truncate() {
        let st = StyledText::new("hello world\nsecond").with_highlights([(
            0..5,
            HighlightStyle {
                color: Some(red()),
                ..HighlightStyle::default()
            },
        )]);
        let layout_handle = st.layout().clone();

        struct TextView {
            st: Option<StyledText>,
        }
        impl Render for TextView {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut crate::app::Context<Self>,
            ) -> impl IntoElement {
                let mut container = div().w(px(200.0)).h(px(100.0)).text_size(px(14.0));
                if let Some(el) = self.st.take() {
                    container = container.child(el);
                }
                container.child("plain")
            }
        }

        ink_test_glyphs(true);
        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app_guard = app_cell.borrow_mut();
        let app: &mut App = &mut app_guard;
        let mut st_opt = Some(st);
        let win = app
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(200.0), px(100.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| TextView { st: st_opt.take() }),
            )
            .expect("open");

        let prims = win
            .into_any()
            .update(app, |_, window, cx| {
                window.draw(cx);
                window.drawn_primitives()
            })
            .expect("draw");
        ink_test_glyphs(false);

        assert!(prims.iter().any(|p| p.kind == DrawnKind::MonochromeSprite));
        assert_eq!(layout_handle.len(), "hello world\nsecond".len());
        let p0 = layout_handle.position_for_index(0).expect("pos 0");
        let p5 = layout_handle.position_for_index(5).expect("pos 5");
        assert!(p5.x > p0.x);
        assert!(layout_handle.line_layout_for_index(0).is_some());
        assert_eq!(
            layout_handle.index_for_position(point(px(0.0), px(-5.0))),
            Err(0)
        );
        assert!(layout_handle.index_for_position(p5).is_ok());

        // Verify nowrap truncation with .truncate()
        struct TruncView;
        impl Render for TruncView {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut crate::app::Context<Self>,
            ) -> impl IntoElement {
                div()
                    .w(px(40.0))
                    .h(px(20.0))
                    .truncate()
                    .child("abcdefghijklmnop")
            }
        }
        let win2 = app
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(100.0), px(50.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| TruncView),
            )
            .expect("open2");
        win2.into_any()
            .update(app, |_, window, cx| window.draw(cx))
            .expect("draw");
    }
}
