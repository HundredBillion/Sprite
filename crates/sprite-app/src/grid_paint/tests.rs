use super::*;
use crate::tokens::unpack;

/// A view that paints one fixture snapshot through the live painter, so a
/// test can count what a real frame asks the text system for.
struct ShapeProbe {
    snapshot: RenderSnapshot,
    layout: crate::grid::LayoutCache,
    shapes: Rc<RefCell<ShapeCache>>,
    row_paints: Option<Rc<RefCell<RowPaints>>>,
    blink_on: bool,
    font_size: Pixels,
}

impl sprite_ui::Render for ShapeProbe {
    fn render(
        &mut self,
        _window: &mut Window,
        _cx: &mut sprite_ui::Context<Self>,
    ) -> impl IntoElement {
        use sprite_ui::{ParentElement, Styled};
        let rows = crate::grid::prepare_rows(&mut self.layout, Some(&self.snapshot), None);
        let cursor = Some(self.snapshot.cursor).filter(|cursor| self.blink_on || !cursor.blinking);
        let (paint, _) = GridPaint::prepare_spec(
            GridPaintSpec {
                rows,
                pass: RowPass::Whole,
                cursor,
                cursor_color: self.snapshot.cursor_color,
                default_fg: self.snapshot.default_foreground,
                default_bg: self.snapshot.default_background,
                palette: Some(Arc::clone(&self.snapshot.palette)),
                cell_width: px(8.4),
                cell_height: px(18.0),
                stroke_height: px(18.0),
                font_family: "monospace".into(),
                font_size: self.font_size,
                focused: true,
                shapes: Rc::clone(&self.shapes),
                row_paints: self.row_paints.clone(),
            },
            false,
        );
        sprite_ui::div().size_full().child(paint)
    }
}

/// Asks the cache for one cell and reports whether it had to shape.
fn shapes_anew(cache: &mut ShapeCache, cells: &Arc<Vec<PositionedCell>>, color: Rgba) -> bool {
    let mut shaped = false;
    let _ = cache.shaped(0, cells, 0, color, || {
        shaped = true;
        ShapedLine::default()
    });
    shaped
}

#[test]
fn a_full_pool_keeps_the_shapes_rows_still_hold() {
    let mut cache = ShapeCache::default();
    let style = plain_style(SnapshotColor::Default, SnapshotColor::Default, false);
    let color = Rgba {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    let row_of = |text: &str| {
        let mut cell = positioned(style);
        cell.text = text.into();
        Arc::new(vec![cell])
    };
    // A visible row whose shape the pool must keep.
    let kept = row_of("kept");
    let _shaped = cache.shaped(0, &kept, 0, color, ShapedLine::default);
    // Each filler replaces the previous one in row 1's slot, so only the
    // newest is still held; the pool fills with shapes nothing draws.
    for n in 0..MAX_DISTINCT_SHAPES {
        let filler = row_of(&format!("f{n}"));
        let _shaped = cache.shaped(1, &filler, 0, color, ShapedLine::default);
    }
    // Row 0 still holds its shape, so asking for the same cell from a row
    // with no slot of its own must be answered by the pool.
    let mut shaped_again = false;
    let _shaped = cache.shaped(2, &row_of("kept"), 0, color, || {
        shaped_again = true;
        ShapedLine::default()
    });
    assert!(
        !shaped_again,
        "a shape a visible slot still holds was evicted"
    );
}

#[test]
fn benchmark_samples_prepare_real_blink_hover_and_one_row_transitions() {
    use crate::paint_benchmark::{PaintBenchmark, Scenario};

    for split in [false, true] {
        let mut benchmark = PaintBenchmark::new();
        let (first, first_text) = benchmark.prepare(Scenario::FirstFrame, split);
        assert!(first.cursor.is_some());
        assert_eq!(first_text.is_some(), split);
        let (blink, _) = benchmark.prepare(Scenario::SameGenerationBlink, split);
        assert!(blink.cursor.is_none());
        assert_eq!(first.rows, blink.rows);
        assert!(Arc::ptr_eq(&first.rows, &blink.rows));
        assert!(Arc::ptr_eq(
            first.palette.as_ref().unwrap(),
            blink.palette.as_ref().unwrap()
        ));
        if let Some(text) = &first_text {
            assert!(Arc::ptr_eq(&first.rows, &text.rows));
        }
        let (hover, _) = benchmark.prepare(Scenario::Hover, split);
        assert!(!Arc::ptr_eq(&first.rows[12], &hover.rows[12]));
        assert!(
            first
                .rows
                .iter()
                .zip(hover.rows.iter())
                .enumerate()
                .all(|(index, (before, after))| index == 12 || Arc::ptr_eq(before, after))
        );
        assert!(hover.rows[12].iter().any(|cell| cell.hovered_link));
        assert!(
            hover
                .rows
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != 12)
                .all(|(_, row)| row.iter().all(|cell| !cell.hovered_link))
        );
        let (unhover, _) = benchmark.prepare(Scenario::FirstFrame, split);
        assert_eq!(first.rows, unhover.rows);
        let (changed, _) = benchmark.prepare(Scenario::OneRowChange, split);
        let changed_rows: Vec<_> = first
            .rows
            .iter()
            .zip(changed.rows.iter())
            .enumerate()
            .filter_map(|(index, (before, after))| (before != after).then_some(index))
            .collect();
        assert_eq!(changed_rows, [30]);
        assert!(
            unhover
                .rows
                .iter()
                .zip(changed.rows.iter())
                .enumerate()
                .all(|(index, (before, after))| Arc::ptr_eq(before, after) == (index != 30))
        );
        assert_eq!(changed.rows[30][10].text, "Z");
        let (fresh, _) = PaintBenchmark::new().prepare(Scenario::FirstFrame, split);
        assert_eq!(first.rows, fresh.rows);
        assert_eq!(first.cursor, fresh.cursor);
    }
}

/// Preparing a frame copies no cell text: a laid-out cell keeps the
/// terminal's compact text, and the text system's string is made only
/// when a shape is. A quarter of the benchmark fixture's cells are
/// non-ASCII, and none of them may cost an allocation, so a frame costs
/// only the rows it lays out: each row's vector and handle, plus the
/// frame's row list.
#[test]
fn preparing_a_frame_allocates_nothing_per_cell_text() {
    use crate::paint_benchmark::{PaintBenchmark, Scenario};
    use crate::surface_performance::measure;

    for split in [false, true] {
        let mut fresh = PaintBenchmark::new();
        let ((), first, _) = measure(|| fresh.run(Scenario::FirstFrame, split));
        assert!(
            first <= 400,
            "first frame (split {split}) allocated {first} times (expected << 3,000 non-ASCII cells)"
        );
        for scenario in [Scenario::Hover, Scenario::OneRowChange] {
            let mut benchmark = PaintBenchmark::new();
            benchmark.run(Scenario::FirstFrame, split);
            let ((), allocations, _) = measure(|| benchmark.run(scenario, split));
            assert!(
                allocations <= 3,
                "{scenario:?} (split {split}) allocated {allocations} times for one row"
            );
        }
    }
}

#[test]
fn image_placeholders_leave_no_glyph_under_transparent_pixels() {
    assert!(blank_glyph("\u{10eeee}\u{0305}\u{030d}"));
    assert!(blank_glyph(" "));
    assert!(!blank_glyph("file.lua"));
}

#[test]
fn snapping_lands_on_whole_device_pixels() {
    // The case from the bug: a 8.4px cell on a 2x display.
    for column in 0..40 {
        let edge = snap(px(12.7 + column as f32 * 8.4), 2.0);
        let device = f32::from(edge) * 2.0;
        assert!(
            (device - device.round()).abs() < 1e-3,
            "column {column} landed at {device} device pixels"
        );
    }
}

#[test]
fn snapped_cells_tile_without_a_gap() {
    // The property the old per-cell layout lost: laid end to end, the cells
    // cover every pixel from the first edge to the last, with none counted
    // twice and none left out. Walking the row cell by cell must arrive
    // where measuring the whole row at once does.
    let edge = |column: u32| snap(px(12.7 + column as f32 * 8.4), 2.0);
    let mut walked = edge(0);
    for column in 0..109u32 {
        let right = edge(column + 1);
        assert_eq!(
            walked,
            edge(column),
            "column {column} did not start where its neighbour ended"
        );
        walked = right;
    }
    assert_eq!(walked, edge(109));
}

#[test]
fn snapping_never_collapses_a_cell() {
    // A cell at least one device pixel wide keeps at least one device
    // pixel: a snapped grid must not swallow a column.
    for column in 0..200u32 {
        let left = snap(px(12.7 + column as f32 * 8.4), 2.0);
        let right = snap(px(12.7 + (column + 1) as f32 * 8.4), 2.0);
        assert!(right > left, "column {column} was snapped away");
    }
}

#[test]
fn a_degenerate_scale_leaves_coordinates_alone() {
    assert_eq!(snap(px(10.3), 0.0), px(10.3));
    assert_eq!(snap(px(10.3), f32::NAN), px(10.3));
}

/// One eighth of a small cell is thinner than a device pixel, and snapping
/// both its edges to the same pixel would erase it. A block the terminal
/// asked for has to leave a mark, so the thinnest one is a single pixel
/// rather than nothing.
#[test]
fn a_block_thinner_than_a_device_pixel_still_leaves_a_mark() {
    // An eighth of a 4px cell: 0.5 device pixels at scale 2.
    let (left, right) = snapped_span(10.0, 10.25, 2.0);
    assert!(right > left, "the block was snapped out of existence");
    assert_eq!(right, px(10.5), "a vanishing block should take one pixel");
}

/// An empty span is empty on purpose and must not be inflated into a mark.
#[test]
fn an_empty_span_stays_empty() {
    let (left, right) = snapped_span(10.0, 10.0, 2.0);
    assert_eq!(left, right);
}

/// A light rule is weighed against the narrow side of the cell. Keying it
/// to the tall side instead draws every box on screen at twice the weight
/// of the text inside it.
#[test]
fn a_light_stroke_is_weighed_against_the_narrow_side_of_the_cell() {
    // The 8.4 x 16.8 logical cell a 14pt JetBrains Mono gives, at 2x.
    let strokes = stroke_widths(px(8.4), px(16.8), 2.0);
    assert_eq!(
        strokes.light * 2.0,
        2.0,
        "a light rule should be two device pixels here, not four"
    );
    assert_eq!(strokes.heavy, strokes.light * 2.0);
}

/// Every stroke lands on whole device pixels, and none of them vanishes at
/// a tiny cell or a degenerate scale.
#[test]
fn a_stroke_is_always_a_whole_number_of_device_pixels_and_never_zero() {
    for (w, h, scale) in [
        (8.4, 16.8, 2.0),
        (6.0, 12.0, 1.0),
        (3.0, 4.0, 1.0),
        (0.5, 0.5, 1.0),
        (8.4, 16.8, 0.0),
    ] {
        let strokes = stroke_widths(px(w), px(h), scale);
        let device = if scale > 0.0 { scale } else { 1.0 };
        let in_pixels = strokes.light * device;
        assert!(in_pixels >= 1.0, "light vanished at {w}x{h}@{scale}");
        assert!(
            (in_pixels - in_pixels.round()).abs() < 1e-4,
            "light was {in_pixels} device pixels at {w}x{h}@{scale}"
        );
    }
}

/// A style with no colour of its own and a cell style carrying every other
/// field at its quietest setting.
fn plain_style(foreground: SnapshotColor, background: SnapshotColor, inverse: bool) -> CellStyle {
    CellStyle {
        foreground,
        background,
        underline_color: SnapshotColor::Default,
        bold: false,
        italic: false,
        faint: false,
        blink: false,
        inverse,
        invisible: false,
        strikethrough: false,
        overline: false,
        underline: UnderlineStyle::None,
    }
}

/// A painter over no rows, with the defaults the colour tests use.
fn painter(pass: RowPass) -> GridPaint {
    GridPaint::new(GridPaintSpec {
        rows: Arc::from([]),
        pass,
        cursor: None,
        cursor_color: None,
        default_fg: unpack(0xaabbcc),
        default_bg: unpack(0x112233),
        palette: None,
        cell_width: px(8.4),
        cell_height: px(16.8),
        stroke_height: px(16.8),
        font_family: ".SystemUIFont".into(),
        font_size: px(14.0),
        focused: true,
        shapes: Default::default(),
        row_paints: None,
    })
}

fn positioned(style: CellStyle) -> PositionedCell {
    PositionedCell {
        column: 0,
        columns: 1,
        text: "x".into(),
        style,
        selected: false,
        hovered_link: false,
    }
}

/// Colour resolution is arithmetic, not painting: it needs no Window.
#[test]
fn a_cell_with_no_opinion_takes_the_defaults() {
    let default_fg = Rgb {
        r: 0xaa,
        g: 0xbb,
        b: 0xcc,
    };
    let default_bg = Rgb {
        r: 0x11,
        g: 0x22,
        b: 0x33,
    };
    let style = plain_style(SnapshotColor::Default, SnapshotColor::Default, false);
    let (foreground, background) = cell_colors(&style, default_fg, default_bg, None);
    assert_eq!(foreground, rgb(pack(default_fg)));
    assert_eq!(background, rgb(pack(default_bg)));
}

/// Reverse video swaps them, which is the one rule worth pinning.
#[test]
fn reverse_video_swaps_foreground_and_background() {
    let default_fg = Rgb {
        r: 0xaa,
        g: 0xbb,
        b: 0xcc,
    };
    let default_bg = Rgb {
        r: 0x11,
        g: 0x22,
        b: 0x33,
    };
    let style = plain_style(SnapshotColor::Default, SnapshotColor::Default, true);
    let (foreground, background) = cell_colors(&style, default_fg, default_bg, None);
    assert_eq!(foreground, rgb(pack(default_bg)));
    assert_eq!(background, rgb(pack(default_fg)));
}

/// An invisible cell must vanish into its ground, not just match itself:
/// the glyph has to take on the ground's colour, so a bug that collapsed
/// the pair the other way round would still leave text visible.
#[test]
fn invisible_collapses_the_foreground_onto_the_background() {
    let fg_color = unpack(0x102030);
    let bg_color = unpack(0x405060);
    let mut style = plain_style(
        SnapshotColor::Rgb(fg_color),
        SnapshotColor::Rgb(bg_color),
        false,
    );
    style.invisible = true;
    let drawn = painter(RowPass::Whole).draw(&positioned(style), None);
    assert_eq!(Some(drawn.foreground), drawn.background);
    assert_eq!(
        drawn.foreground,
        rgb(pack(bg_color)),
        "invisible should collapse toward the background, not the foreground"
    );
}

/// A palette index is looked up in the supplied palette rather than
/// ignored: the chosen index's entry has to differ from both defaults, so
/// an implementation that fell back to a default (or read the wrong
/// slot) would be caught rather than accidentally matching by luck.
#[test]
fn a_palette_index_resolves_through_the_supplied_palette() {
    let default_fg = Rgb {
        r: 0xaa,
        g: 0xbb,
        b: 0xcc,
    };
    let default_bg = Rgb {
        r: 0x11,
        g: 0x22,
        b: 0x33,
    };
    // Every slot gets a distinct colour derived from its own index, so a
    // lookup that landed on the wrong slot (off by one, or any other
    // slot) would read back a different, and therefore wrong, colour.
    let palette: [Rgb; 256] = std::array::from_fn(|i| Rgb {
        r: i as u8,
        g: i as u8,
        b: i as u8,
    });
    let style = plain_style(SnapshotColor::Palette(42), SnapshotColor::Default, false);
    let (foreground, _background) = cell_colors(&style, default_fg, default_bg, Some(&palette));
    assert_eq!(
        foreground,
        rgb(pack(Rgb {
            r: 42,
            g: 42,
            b: 42
        }))
    );
}

/// An explicit RGB colour is not a default and not a palette index: it
/// must reach the drawn cell unchanged.
#[test]
fn an_explicit_rgb_colour_passes_through_unchanged() {
    let default_fg = Rgb {
        r: 0xaa,
        g: 0xbb,
        b: 0xcc,
    };
    let default_bg = Rgb {
        r: 0x11,
        g: 0x22,
        b: 0x33,
    };
    let fg_color = Rgb {
        r: 0x01,
        g: 0x02,
        b: 0x03,
    };
    let bg_color = Rgb {
        r: 0xfd,
        g: 0xfe,
        b: 0xff,
    };
    let style = plain_style(
        SnapshotColor::Rgb(fg_color),
        SnapshotColor::Rgb(bg_color),
        false,
    );
    let (foreground, background) = cell_colors(&style, default_fg, default_bg, None);
    assert_eq!(foreground, rgb(pack(fg_color)));
    assert_eq!(background, rgb(pack(bg_color)));
}

/// Inverse swaps first and hiding acts on the result, so a reversed hidden
/// cell settles on its original foreground, which is the ground it shows.
#[test]
fn inverse_and_invisible_together_collapse_onto_the_original_foreground() {
    let fg_color = unpack(0x102030);
    let bg_color = unpack(0x405060);
    let mut style = plain_style(
        SnapshotColor::Rgb(fg_color),
        SnapshotColor::Rgb(bg_color),
        true,
    );
    style.invisible = true;
    let drawn = painter(RowPass::Whole).draw(&positioned(style), None);
    assert_eq!(Some(drawn.foreground), drawn.background);
    assert_eq!(
        drawn.foreground,
        rgb(pack(fg_color)),
        "reversed and invisible together should settle on the pre-swap foreground"
    );
}

fn decorated(underline: UnderlineStyle, strikethrough: bool) -> CellStyle {
    CellStyle {
        underline,
        strikethrough,
        ..plain_style(SnapshotColor::Default, SnapshotColor::Default, false)
    }
}

#[test]
fn drawing_prepares_decorations_for_whitespace_without_glyph_ink() {
    let paint = GridPaint::new(GridPaintSpec {
        rows: Arc::from([]),
        pass: RowPass::Whole,
        cursor: None,
        cursor_color: None,
        default_fg: unpack(0xffffff),
        default_bg: unpack(0x112233),
        palette: None,
        cell_width: px(8.4),
        cell_height: px(16.8),
        stroke_height: px(16.8),
        font_family: ".SystemUIFont".into(),
        font_size: px(14.0),
        shapes: Default::default(),
        row_paints: None,
        focused: true,
    });
    for text in ["", " ", "\t", "\u{3000}", "\u{10eeee}"] {
        let mut cell = PositionedCell {
            column: 0,
            columns: 1,
            text: text.into(),
            style: decorated(UnderlineStyle::Single, true),
            selected: false,
            hovered_link: false,
        };
        assert!(blank_glyph(&cell.text));
        let drawn = paint.draw(&cell, None);
        assert!(
            drawn.underline.is_some(),
            "{text:?} must retain its underline"
        );
        assert!(drawn.strikethrough.is_some());
        let block = CursorSnapshot {
            row: 0,
            column: 0,
            visible: true,
            blinking: false,
            style: CursorStyle::Block,
        };
        let on_cursor = paint.draw(&cell, Some(block));
        assert_eq!(
            on_cursor.underline.unwrap().color,
            Some(rgb(0x112233).into())
        );
        assert_eq!(
            on_cursor.strikethrough.unwrap().color,
            Some(rgb(0x112233).into())
        );
        cell.selected = true;
        assert_eq!(
            paint.draw(&cell, None).underline.unwrap().color,
            Some(rgb(0x112233).into())
        );
        cell.style.underline_color = SnapshotColor::Rgb(unpack(0xff0000));
        assert_eq!(
            paint.draw(&cell, None).underline.unwrap().color,
            Some(rgb(0xff0000).into())
        );
        cell.style = decorated(UnderlineStyle::None, false);
        let drawn = paint.draw(&cell, None);
        assert!(drawn.underline.is_none());
        assert!(drawn.strikethrough.is_none());
    }
}

/// A pane without Pane Focus marks its cursor without competing with the
/// one being typed into: a block becomes its outline and leaves the cell
/// its own colours; a bar or an underline keeps its shape.
#[test]
fn an_unfocused_pane_outlines_a_block_cursor_and_keeps_other_shapes() {
    let spec = |cursor: CursorSnapshot, focused: bool| GridPaintSpec {
        rows: Arc::from([]),
        pass: RowPass::Whole,
        cursor: Some(cursor),
        cursor_color: None,
        default_fg: unpack(0xffffff),
        default_bg: unpack(0x112233),
        palette: None,
        cell_width: px(8.4),
        cell_height: px(16.8),
        stroke_height: px(16.8),
        font_family: ".SystemUIFont".into(),
        font_size: px(14.0),
        shapes: Default::default(),
        row_paints: None,
        focused,
    };
    let block = CursorSnapshot {
        row: 0,
        column: 0,
        visible: true,
        blinking: true,
        style: CursorStyle::Block,
    };
    assert_eq!(
        GridPaint::new(spec(block, true)).cursor.unwrap().style,
        CursorStyle::Block
    );
    let unfocused = GridPaint::new(spec(block, false));
    assert_eq!(unfocused.cursor.unwrap().style, CursorStyle::BlockHollow);
    let cell = PositionedCell {
        column: 0,
        columns: 1,
        text: "x".into(),
        style: plain_style(SnapshotColor::Default, SnapshotColor::Default, false),
        selected: false,
        hovered_link: false,
    };
    let drawn = unfocused.draw(&cell, unfocused.cursor);
    assert_eq!(
        drawn.background,
        Some(rgb(0x112233)),
        "the cell is not inverted"
    );
    assert_eq!(drawn.foreground, rgb(0xffffff));
    assert_eq!(
        drawn.cursor.map(|cursor| cursor.style),
        Some(CursorStyle::BlockHollow),
        "the outline is still drawn over the cell"
    );
    for style in [CursorStyle::Bar, CursorStyle::Underline] {
        let paint = GridPaint::new(spec(CursorSnapshot { style, ..block }, false));
        assert_eq!(paint.cursor.unwrap().style, style);
    }
}

#[test]
fn an_undecorated_cell_asks_for_no_underline_and_no_strikethrough() {
    let style = decorated(UnderlineStyle::None, false);
    let (underline, strikethrough) =
        decorations(&style, rgb(0xd8d8e0), unpack(0xd8d8e0), None, px(16.0));
    assert!(underline.is_none());
    assert!(strikethrough.is_none());
}

#[test]
fn a_single_underline_is_straight_and_a_curly_one_is_wavy() {
    let straight = decorations(
        &decorated(UnderlineStyle::Single, false),
        rgb(0xd8d8e0),
        unpack(0xd8d8e0),
        None,
        px(16.0),
    )
    .0
    .expect("an underline");
    assert!(!straight.wavy);
    let wavy = decorations(
        &decorated(UnderlineStyle::Curly, false),
        rgb(0xd8d8e0),
        unpack(0xd8d8e0),
        None,
        px(16.0),
    )
    .0
    .expect("an underline");
    assert!(wavy.wavy);
    // GPUI draws straight or wavy; the other kinds draw straight rather
    // than not at all.
    for kind in [
        UnderlineStyle::Double,
        UnderlineStyle::Dotted,
        UnderlineStyle::Dashed,
    ] {
        let line = decorations(
            &decorated(kind, false),
            rgb(0xd8d8e0),
            unpack(0xd8d8e0),
            None,
            px(16.0),
        )
        .0
        .expect("an underline");
        assert!(!line.wavy);
    }
}

#[test]
fn an_underline_takes_the_cells_underline_colour_or_its_foreground() {
    let mut style = decorated(UnderlineStyle::Single, false);
    let plain = decorations(&style, rgb(0x123456), unpack(0xd8d8e0), None, px(16.0))
        .0
        .expect("an underline");
    assert_eq!(plain.color, Some(rgb(0x123456).into()));

    style.underline_color = SnapshotColor::Rgb(unpack(0xff0000));
    let coloured = decorations(&style, rgb(0x123456), unpack(0xd8d8e0), None, px(16.0))
        .0
        .expect("an underline");
    assert_eq!(coloured.color, Some(rgb(0xff0000).into()));
}

#[test]
fn strikethrough_alone_asks_for_no_underline() {
    let style = decorated(UnderlineStyle::None, true);
    let (underline, strikethrough) =
        decorations(&style, rgb(0xd8d8e0), unpack(0xd8d8e0), None, px(16.0));
    assert!(underline.is_none());
    let strikethrough = strikethrough.expect("a strikethrough");
    assert_eq!(strikethrough.thickness, px(1.0));
}

#[test]
fn decoration_thickness_scales_with_the_row_and_never_vanishes() {
    let style = decorated(UnderlineStyle::Single, true);
    let (underline, strikethrough) =
        decorations(&style, rgb(0xd8d8e0), unpack(0xd8d8e0), None, px(48.0));
    assert_eq!(underline.expect("underline").thickness, px(3.0));
    assert_eq!(strikethrough.expect("strikethrough").thickness, px(3.0));
    let (thin, _) = decorations(&style, rgb(0xd8d8e0), unpack(0xd8d8e0), None, px(8.0));
    assert_eq!(thin.expect("underline").thickness, px(1.0));
}

/// The shaping gate, counted where Sprite calls `shape_line`: an
/// unchanged frame shapes nothing, a blink at most the cursor's cell, a
/// one-row change only that row, and a font or theme change everything a
/// cold cache would.
#[sprite_ui::test]
fn shaping_happens_only_for_cells_whose_drawn_text_changed(cx: &mut sprite_ui::TestAppContext) {
    let kept: Rc<RefCell<RowPaints>> = Rc::default();
    let (probe, cx) = cx.add_window_view({
        let kept = Rc::clone(&kept);
        move |_, _| ShapeProbe {
            snapshot: crate::paint_benchmark::fixture(),
            layout: Default::default(),
            shapes: Default::default(),
            row_paints: Some(kept),
            blink_on: true,
            font_size: px(14.0),
        }
    });
    let frame = |cx: &mut sprite_ui::VisualTestContext| -> usize {
        SHAPED_CELLS.with(|count| count.set(0));
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx);
        });
        SHAPED_CELLS.with(|count| count.get())
    };

    // Opening the window already painted a frame, so reset retained state to
    // measure a cold cache first frame.
    let fresh_kept: Rc<RefCell<RowPaints>> = Rc::default();
    probe.update(cx, |probe, _| {
        probe.row_paints = Some(Rc::clone(&fresh_kept))
    });
    let first = frame(cx);
    assert!(first > 0, "the first frame resolves the glyphs it shows");
    assert_eq!(frame(cx), 0, "an unchanged frame resolves nothing");

    probe.update(cx, |probe, _| probe.blink_on = false);
    assert_eq!(
        frame(cx),
        0,
        "a blink reuses cached single-char glyphs with zero new resolutions"
    );
    probe.update(cx, |probe, _| probe.blink_on = true);
    assert_eq!(
        frame(cx),
        0,
        "blinking back on reuses cached glyphs with zero new resolutions"
    );

    probe.update(cx, |probe, _| {
        probe.snapshot.generation += 1;
        Arc::make_mut(&mut probe.snapshot.rows[30]).cells[10].text = "Z".into();
    });
    let shapeable = probe.update(cx, |probe, _| {
        crate::grid::lay_out_row(&probe.snapshot.rows[30])
            .iter()
            .filter(|cell| glyph_kind(cell) == GlyphKind::Text)
            .count()
    });
    let one_row = frame(cx);
    assert!(one_row >= 1, "the newly introduced glyph is resolved");
    assert!(
        one_row <= shapeable,
        "only the changed row may resolve: {one_row} resolutions for {shapeable} cells"
    );

    probe.update(cx, |probe, _| probe.font_size = px(15.0));
    let refont = frame(cx);
    let cold_kept: Rc<RefCell<RowPaints>> = Rc::default();
    probe.update(cx, |probe, _| {
        probe.row_paints = Some(Rc::clone(&cold_kept))
    });
    let cold = frame(cx);
    assert!(cold > 0);
    assert_eq!(
        refont, cold,
        "a font size change invalidates the glyph cache and resolves like a cold cache"
    );

    // Theme changes update cell fg_rgba without invalidating cached monochrome
    // glyph atlas rects, so only multi-glyph clusters reshape.
    probe.update(cx, |probe, _| probe.snapshot.default_foreground.r ^= 0xff);
    let rethemed = frame(cx);
    assert!(
        rethemed <= cold,
        "a theme change reuses cached single-char glyphs"
    );
}

/// Hidden text has no ink to draw. In the text half of a split pass its
/// ground is not painted and an image may lie beneath, so even a glyph inked
/// in that ground's colour would show; it is drawn as a blank instead, which
/// also keeps it away from the text system.
#[test]
fn a_hidden_cell_is_drawn_as_a_blank_whatever_it_holds() {
    assert_eq!(glyph_kind(&one_cell_row(|_| {})[0]), GlyphKind::Text);
    for text in ["a", "\u{2588}", "\u{2500}", "e\u{301}"] {
        let row = one_cell_row(|cell| {
            cell.text = text.into();
            cell.style.invisible = true;
        });
        assert_eq!(glyph_kind(&row[0]), GlyphKind::Blank, "{text:?}");
    }
    // Its decorations would show the same way, an underline with a colour
    // of its own most of all.
    let mut style = decorated(UnderlineStyle::Single, true);
    style.underline_color = SnapshotColor::Rgb(unpack(0xff0000));
    style.invisible = true;
    let drawn = painter(RowPass::Text).draw(&positioned(style), None);
    assert!(drawn.underline.is_none() && drawn.strikethrough.is_none());
}

/// A screen of hidden text asks the text system for nothing.
#[sprite_ui::test]
fn a_frame_of_hidden_text_shapes_nothing(cx: &mut sprite_ui::TestAppContext) {
    let mut snapshot = crate::paint_benchmark::fixture();
    for row in &mut snapshot.rows {
        for cell in &mut Arc::make_mut(row).cells {
            cell.style.invisible = true;
        }
    }
    let (probe, cx) = cx.add_window_view(|_, _| ShapeProbe {
        snapshot,
        layout: Default::default(),
        shapes: Default::default(),
        row_paints: None,
        blink_on: true,
        font_size: px(14.0),
    });
    probe.update(cx, |probe, _| probe.shapes = Rc::default());
    SHAPED_CELLS.with(|count| count.set(0));
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx);
    });
    assert_eq!(SHAPED_CELLS.with(|count| count.get()), 0);
}

/// One plain cell reading `a`, with `change` applied, in a row of its own.
fn one_cell_row(change: impl FnOnce(&mut PositionedCell)) -> Arc<Vec<PositionedCell>> {
    let mut cell = PositionedCell {
        column: 0,
        columns: 1,
        text: "a".into(),
        style: plain_style(SnapshotColor::Default, SnapshotColor::Default, false),
        selected: false,
        hovered_link: false,
    };
    change(&mut cell);
    Arc::new(vec![cell])
}

/// Bold, italic and a hovered link each shape differently from the plain
/// cell, so none of them may reuse its shape even with the same text and
/// colour.
#[test]
fn cells_differing_only_in_weight_slant_or_link_hover_never_share_a_shape() {
    let context = ShapeContext {
        family: "monospace".into(),
        font_size: px(14.0),
        scale: 2.0,
        default_fg: unpack(0xffffff),
        default_bg: unpack(0x000000),
        palette: None,
    };
    let white = rgb(0xffffff);
    let mut cache = ShapeCache::default();
    cache.begin_frame(context, 1);
    assert!(shapes_anew(&mut cache, &one_cell_row(|_| {}), white));
    assert!(shapes_anew(
        &mut cache,
        &one_cell_row(|cell| cell.style.bold = true),
        white
    ));
    assert!(shapes_anew(
        &mut cache,
        &one_cell_row(|cell| cell.style.italic = true),
        white
    ));
    assert!(shapes_anew(
        &mut cache,
        &one_cell_row(|cell| cell.hovered_link = true),
        white
    ));
    assert!(
        !shapes_anew(&mut cache, &one_cell_row(|_| {}), white),
        "an identical plain cell still finds its shape in the pool"
    );
}

/// The pool holds at most `MAX_DISTINCT_SHAPES`; the shape that would go
/// past it drops every shape the row does not hold, so what was pooled
/// before is shaped again.
#[test]
fn filling_the_shape_pool_drops_only_unheld_shapes() {
    let context = ShapeContext {
        family: "monospace".into(),
        font_size: px(14.0),
        scale: 2.0,
        default_fg: unpack(0xffffff),
        default_bg: unpack(0x000000),
        palette: None,
    };
    let cells = one_cell_row(|_| {});
    let mut cache = ShapeCache::default();
    cache.begin_frame(context, 1);
    for color in 0..MAX_DISTINCT_SHAPES as u32 {
        assert!(shapes_anew(&mut cache, &cells, rgb(color)));
    }
    assert_eq!(cache.shapes.len(), MAX_DISTINCT_SHAPES);
    assert!(
        !shapes_anew(&mut cache, &cells, rgb(0)),
        "a full pool still serves what it holds"
    );

    assert!(shapes_anew(
        &mut cache,
        &cells,
        rgb(MAX_DISTINCT_SHAPES as u32)
    ));
    assert_eq!(
        cache.shapes.len(),
        2,
        "going past the cap drops every shape the row does not hold"
    );
    assert!(
        shapes_anew(&mut cache, &cells, rgb(1)),
        "a shape dropped with the pool is shaped again"
    );
}

/// Scale factor cannot be changed on a test window, so its invalidation is
/// checked on the cache directly, alongside colour and row identity.
#[test]
fn a_scale_or_font_change_drops_every_cached_shape() {
    let context = |scale: f32, font_size: f32| ShapeContext {
        family: "monospace".into(),
        font_size: px(font_size),
        scale,
        default_fg: unpack(0xffffff),
        default_bg: unpack(0x000000),
        palette: None,
    };
    let row = || {
        Arc::new(vec![PositionedCell {
            column: 0,
            columns: 1,
            text: "a".into(),
            style: plain_style(SnapshotColor::Default, SnapshotColor::Default, false),
            selected: false,
            hovered_link: false,
        }])
    };
    let white = rgb(0xffffff);
    let mut cache = ShapeCache::default();
    let cells = row();
    cache.begin_frame(context(2.0, 14.0), 1);
    assert!(shapes_anew(&mut cache, &cells, white));
    cache.begin_frame(context(2.0, 14.0), 1);
    assert!(
        !shapes_anew(&mut cache, &cells, white),
        "an unchanged frame reuses the shape"
    );
    assert!(
        shapes_anew(&mut cache, &cells, rgb(0xff0000)),
        "a new drawn colour reshapes"
    );
    assert!(
        !shapes_anew(&mut cache, &cells, white),
        "the earlier colour is still pooled"
    );
    let rebuilt = row();
    assert!(
        !shapes_anew(&mut cache, &rebuilt, white),
        "a rebuilt row with the same text finds its shape in the pool"
    );
    cache.begin_frame(context(1.0, 14.0), 1);
    assert!(
        shapes_anew(&mut cache, &rebuilt, white),
        "a scale change reshapes"
    );
    cache.begin_frame(context(1.0, 16.0), 1);
    assert!(
        shapes_anew(&mut cache, &rebuilt, white),
        "a font size change reshapes"
    );
}

/// Faint (SGR 2) is ink at half strength, Ghostty's default
/// `faint-opacity`, and never a translucent ground, even where the
/// ground is the foreground colour, as under a selection.
#[test]
fn faint_text_draws_its_glyph_at_half_alpha_over_an_opaque_ground() {
    let mut style = plain_style(
        SnapshotColor::Rgb(unpack(0x102030)),
        SnapshotColor::Rgb(unpack(0x405060)),
        false,
    );
    style.faint = true;
    let mut cell = positioned(style);
    let drawn = painter(RowPass::Whole).draw(&cell, None);
    assert_eq!(
        drawn.foreground,
        Rgba {
            a: 0.5,
            ..rgb(0x102030)
        }
    );
    assert_eq!(drawn.background, Some(rgb(0x405060)));

    cell.selected = true;
    let selected = painter(RowPass::Whole).draw(&cell, None);
    assert_eq!(
        selected.background,
        Some(rgb(0x102030)),
        "the selection ground stays opaque"
    );
    assert_eq!(
        selected.foreground,
        Rgba {
            a: 0.5,
            ..rgb(0x405060)
        }
    );
}

/// Selecting hidden text shows the selection over it while the glyphs
/// stay hidden, in every pass that draws them.
#[test]
fn a_selected_hidden_cell_shows_the_selection_and_still_hides_its_glyph() {
    let mut style = plain_style(
        SnapshotColor::Rgb(unpack(0x102030)),
        SnapshotColor::Rgb(unpack(0x405060)),
        false,
    );
    style.invisible = true;
    let mut cell = positioned(style);
    let plain = painter(RowPass::Whole).draw(&cell, None);
    assert_eq!(plain.background, Some(rgb(0x405060)));
    assert_eq!(
        plain.foreground,
        rgb(0x405060),
        "hidden text is inked in its own ground"
    );

    cell.selected = true;
    let selected = painter(RowPass::Whole).draw(&cell, None);
    assert_eq!(
        selected.background,
        Some(rgb(0x102030)),
        "the selection is shown"
    );
    assert_eq!(
        selected.foreground,
        rgb(0x102030),
        "the glyph stays hidden in the selection's colour"
    );
    let text = painter(RowPass::Text).draw(&cell, None);
    assert_eq!(text.background, None);
    assert_eq!(
        text.foreground,
        rgb(0x102030),
        "the text pass hides it against the same ground"
    );
}

/// Paints one cell holding `text`, optionally in its own style and with a
/// cursor on it.
struct OverlayProbe {
    text: &'static str,
    style: Option<CellStyle>,
    cursor: Option<CursorStyle>,
}

impl OverlayProbe {
    fn new(text: &'static str) -> Self {
        Self {
            text,
            style: None,
            cursor: None,
        }
    }
}

impl sprite_ui::Render for OverlayProbe {
    fn render(
        &mut self,
        _window: &mut Window,
        _cx: &mut sprite_ui::Context<Self>,
    ) -> impl IntoElement {
        use sprite_ui::{ParentElement, Styled};
        let (text, style) = (self.text, self.style);
        let paint = GridPaint::new(GridPaintSpec {
            rows: Arc::from([one_cell_row(|cell| {
                cell.text = text.into();
                if let Some(style) = style {
                    cell.style = style;
                }
            })]),
            pass: RowPass::Whole,
            cursor: self.cursor.map(|style| CursorSnapshot {
                row: 0,
                column: 0,
                visible: true,
                blinking: false,
                style,
            }),
            cursor_color: None,
            default_fg: unpack(0xffffff),
            default_bg: unpack(0x112233),
            palette: None,
            cell_width: px(8.4),
            cell_height: px(18.0),
            stroke_height: px(18.0),
            font_family: "monospace".into(),
            font_size: px(14.0),
            shapes: Default::default(),
            row_paints: None,
            focused: true,
        });
        sprite_ui::div().size_full().child(paint)
    }
}

/// A bar, an underline or an outline is the one shape a terminal draws over
/// the character it marks, so it must reach the screen after that
/// character's glyph wherever the two overlap; drawn first, the glyph's ink
/// would cover it. The order is read from the frame the renderer is given,
/// not from the order `paint` was called in, because GPUI decides the final
/// order.
#[sprite_ui::test]
fn a_cursor_drawn_as_a_shape_is_drawn_over_the_glyph_it_marks(cx: &mut sprite_ui::TestAppContext) {
    use sprite_ui::{DrawnKind, DrawnPrimitive};
    // Test text has no ink unless asked for, and a glyph without ink is
    // never drawn, which would leave nothing for the cursor to cover.
    sprite_ui::ink_test_glyphs(true);
    let mut covered = Vec::new();
    for (style, text) in [
        (CursorStyle::Bar, "W"),
        (CursorStyle::Underline, "g"),
        (CursorStyle::BlockHollow, "W"),
    ] {
        let (probe, cx) = cx.add_window_view(|_, _| OverlayProbe::new(text));
        let mut frame = |cursor: Option<CursorStyle>| -> Vec<DrawnPrimitive> {
            probe.update(cx, |probe, _| probe.cursor = cursor);
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx);
            });
            cx.drawn_primitives()
        };
        let without = frame(None);
        let with = frame(Some(style));

        let surface = with
            .iter()
            .position(|drawn| drawn.kind == DrawnKind::Surface)
            .unwrap_or_else(|| {
                panic!("{style:?}: {text:?} is drawn in a retained surface: {with:?}")
            });
        // The cursor is the one decoration the second frame adds after the surface.
        let cursor = (0..with.len())
            .rev()
            .find(|&index| {
                with[index].kind == DrawnKind::Underline && {
                    let mut rest = with.clone();
                    rest.remove(index);
                    rest == without
                }
            })
            .unwrap_or_else(|| panic!("{style:?}: the cursor adds one decoration: {with:?}"));
        assert!(
            with[cursor].bounds.intersects(&with[surface].bounds),
            "{style:?}: the cursor overlaps the cell surface, so the order is visible: {with:?}"
        );
        if cursor < surface {
            covered.push(format!("{style:?} under {text:?}: {with:?}"));
        }
    }
    assert!(
        covered.is_empty(),
        "each cursor is drawn after the glyph it marks; drawn first:\n{}",
        covered.join("\n")
    );
}

/// An underline or a strikethrough is drawn over its glyph, as the cursor is.
/// One in a colour of its own (SGR 58) would otherwise disappear under a
/// descender's ink, and a strikethrough under the very letters it strikes.
#[sprite_ui::test]
fn decorations_are_drawn_over_the_glyph_they_decorate(cx: &mut sprite_ui::TestAppContext) {
    use sprite_ui::{DrawnKind, DrawnPrimitive};
    sprite_ui::ink_test_glyphs(true);
    let (probe, cx) = cx.add_window_view(|_, _| OverlayProbe::new("g"));
    let mut frame = |style: Option<CellStyle>| -> Vec<DrawnPrimitive> {
        probe.update(cx, |probe, _| probe.style = style);
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx);
        });
        cx.drawn_primitives()
    };
    let plain = frame(None);
    let mut style = decorated(UnderlineStyle::Single, true);
    style.underline_color = SnapshotColor::Rgb(unpack(0xff0000));
    let with = frame(Some(style));

    let surface = with
        .iter()
        .position(|drawn| drawn.kind == DrawnKind::Surface)
        .unwrap_or_else(|| panic!("\"g\" is drawn in a retained surface: {with:?}"));
    let lines: Vec<usize> = (0..with.len())
        .filter(|&index| with[index].kind == DrawnKind::Underline)
        .collect();
    assert_eq!(lines.len(), 2, "an underline and a strikethrough: {with:?}");
    assert_eq!(
        plain
            .iter()
            .filter(|drawn| drawn.kind == DrawnKind::Underline)
            .count(),
        0,
        "the plain cell draws no lines: {plain:?}"
    );
    for line in lines {
        assert!(
            with[line].bounds.intersects(&with[surface].bounds),
            "the line crosses the cell surface, so the order is visible: {with:?}"
        );
        assert!(
            line > surface,
            "each line is drawn after the retained grid surface it decorates: {with:?}"
        );
    }
}

/// A cursor on a decorated cell is drawn too, and over the decorations as
/// well as the glyph: it marks the cell, whatever the cell holds.
#[sprite_ui::test]
fn a_cursor_on_a_decorated_cell_is_drawn_over_its_decorations(cx: &mut sprite_ui::TestAppContext) {
    use sprite_ui::{DrawnKind, DrawnPrimitive};
    sprite_ui::ink_test_glyphs(true);
    let (probe, cx) = cx.add_window_view(|_, _| OverlayProbe {
        style: Some(decorated(UnderlineStyle::Single, true)),
        ..OverlayProbe::new("W")
    });
    let mut frame = |cursor: Option<CursorStyle>| -> Vec<DrawnPrimitive> {
        probe.update(cx, |probe, _| probe.cursor = cursor);
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx);
        });
        cx.drawn_primitives()
    };
    let without = frame(None);
    let with = frame(Some(CursorStyle::Bar));
    assert_eq!(
        with.len(),
        without.len() + 1,
        "the cursor adds one decoration to the decorated cell: {with:?}"
    );
    let last_line = without
        .iter()
        .rposition(|drawn| drawn.kind == DrawnKind::Underline)
        .unwrap_or_else(|| panic!("the cell is decorated: {without:?}"));
    let cursor = with.len() - 1;
    assert_eq!(with[cursor].kind, DrawnKind::Underline, "{with:?}");
    assert!(
        cursor > last_line,
        "the cursor is drawn after the cell's decorations: {with:?}"
    );
}

/// A grid of text in one row of `columns` cells, every cell inked.
struct TextProbe {
    columns: u16,
}

impl sprite_ui::Render for TextProbe {
    fn render(
        &mut self,
        _window: &mut Window,
        _cx: &mut sprite_ui::Context<Self>,
    ) -> impl IntoElement {
        use sprite_ui::{ParentElement, Styled};
        let row: Vec<PositionedCell> = (0..self.columns)
            .map(|column| PositionedCell {
                column,
                columns: 1,
                text: "W".into(),
                style: plain_style(SnapshotColor::Default, SnapshotColor::Default, false),
                selected: false,
                hovered_link: false,
            })
            .collect();
        let paint = GridPaint::new(GridPaintSpec {
            rows: Arc::from([Arc::new(row)]),
            pass: RowPass::Whole,
            cursor: None,
            cursor_color: None,
            default_fg: unpack(0xffffff),
            default_bg: unpack(0x112233),
            palette: None,
            cell_width: px(8.4),
            cell_height: px(18.0),
            stroke_height: px(18.0),
            font_family: "monospace".into(),
            font_size: px(14.0),
            shapes: Default::default(),
            row_paints: None,
            focused: true,
        });
        sprite_ui::div().size_full().child(paint)
    }
}

/// GPUI decides draw order by searching a tree of every region drawn so far,
/// and each region costs one search. The grid's cells share its layer's
/// order, so a frame's ordering work must not grow with the glyphs on screen.
/// Each glyph is painted through a line that opens a layer of its own; when
/// that nested layer took its own place in the tree, a busy pane spent most of
/// its CPU there (#152 fixed the grounds, not the glyphs).
#[sprite_ui::test]
fn a_frame_orders_a_grid_once_however_many_glyphs_it_draws(cx: &mut sprite_ui::TestAppContext) {
    use sprite_ui::DrawnKind;
    sprite_ui::ink_test_glyphs(true);
    let mut regions = Vec::new();
    for columns in [1, 40] {
        let (_probe, cx) = cx.add_window_view(|_, _| TextProbe { columns });
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx);
        });
        let surfaces = cx
            .drawn_primitives()
            .iter()
            .filter(|drawn| drawn.kind == DrawnKind::Surface)
            .count();
        assert_eq!(surfaces, 1, "all cells submit through one retained surface");
        regions.push(cx.ordered_regions());
    }
    assert_eq!(
        regions[0], regions[1],
        "one glyph and forty cost the same ordering work: {regions:?}"
    );
}

/// Paints three rows, each one decorated "g" on its own background, in rows
/// `cell_height` tall with strokes measured against `stroke_height`.
struct RowsProbe {
    cell_height: Pixels,
    stroke_height: Pixels,
}

impl sprite_ui::Render for RowsProbe {
    fn render(
        &mut self,
        _window: &mut Window,
        _cx: &mut sprite_ui::Context<Self>,
    ) -> impl IntoElement {
        use sprite_ui::{ParentElement, Styled};
        let row = |background: u32| {
            one_cell_row(|cell| {
                cell.text = "g".into();
                cell.style = decorated(UnderlineStyle::Single, false);
                cell.style.background = SnapshotColor::Rgb(unpack(background));
            })
        };
        let paint = GridPaint::new(GridPaintSpec {
            rows: Arc::from([row(0x203040), row(0x402030), row(0x304020)]),
            pass: RowPass::Whole,
            cursor: None,
            cursor_color: None,
            default_fg: unpack(0xffffff),
            default_bg: unpack(0x112233),
            palette: None,
            cell_width: px(8.4),
            cell_height: self.cell_height,
            stroke_height: self.stroke_height,
            font_family: "monospace".into(),
            font_size: px(14.0),
            shapes: Default::default(),
            row_paints: None,
            focused: true,
        });
        sprite_ui::div().size_full().child(paint)
    }
}

/// A filling grid's rows can be a fractional height, and their edges land on
/// whole device pixels. Each glyph and each line is clipped to its own row as
/// drawn, so ink near a row's bottom neither spills into the next row nor
/// loses a sliver of its own.
#[sprite_ui::test]
fn ink_is_clipped_to_its_own_row_as_drawn(cx: &mut sprite_ui::TestAppContext) {
    use sprite_ui::DrawnKind;
    sprite_ui::ink_test_glyphs(true);
    let (_probe, cx) = cx.add_window_view(|_, _| RowsProbe {
        cell_height: px(18.4),
        stroke_height: px(18.0),
    });
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx);
    });
    let drawn = cx.drawn_primitives();
    let surface = drawn
        .iter()
        .find(|p| p.kind == DrawnKind::Surface)
        .expect("one retained grid surface covers all three rows");
    let lines: Vec<_> = drawn
        .iter()
        .filter(|p| p.kind == DrawnKind::Underline)
        .collect();
    assert_eq!(lines.len(), 3, "an underline per row: {drawn:?}");
    let scale = cx.update(|window, _| window.scale_factor());
    for (row_idx, p) in lines.iter().enumerate() {
        let top = f32::from(row_edge(px(0.0), px(18.4), Row(row_idx), scale).pixels()) * scale;
        let bottom =
            f32::from(row_edge(px(0.0), px(18.4), Row(row_idx + 1), scale).pixels()) * scale;
        assert!(
            p.bounds.top().0 >= top && p.bounds.bottom().0 <= bottom,
            "row {row_idx} underline {:?} stays within its snapped row [{top}, {bottom}]",
            p.bounds
        );
        assert!(
            p.bounds.intersects(&surface.bounds),
            "underline overlaps its retained surface"
        );
    }
}

/// Lines keep to the font's measure, not to how tall the rows are drawn, so
/// an underline is as thick in a pane whose rows share out a part-row as in
/// one whose rows fit exactly.
#[sprite_ui::test]
fn a_line_is_as_thick_however_tall_its_row_is_drawn(cx: &mut sprite_ui::TestAppContext) {
    use sprite_ui::DrawnKind;
    sprite_ui::ink_test_glyphs(true);
    let (probe, cx) = cx.add_window_view(|_, _| RowsProbe {
        cell_height: px(18.0),
        stroke_height: px(18.0),
    });
    let mut thickness = |cell_height: f32| {
        probe.update(cx, |probe, _| probe.cell_height = px(cell_height));
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx);
        });
        let lines: Vec<_> = cx
            .drawn_primitives()
            .into_iter()
            .filter(|p| p.kind == DrawnKind::Underline)
            .map(|p| p.bounds.size.height)
            .collect();
        assert_eq!(lines.len(), 3, "{lines:?}");
        lines[0]
    };
    let fitting = thickness(18.0);
    // 24.5 / 16 rounds to two pixels, where the font's 18 / 16 rounds to one.
    assert_eq!(thickness(24.5), fitting);
    assert_eq!(thickness(18.4), fitting);
}

/// #159: a status line redrawn forty times a second over a screen of text
/// cost several times what the line alone did, because every frame painted
/// every row cell by cell again. A frame paints only the rows that changed
/// and replays the rest, and what it draws is what painting every row draws.
#[sprite_ui::test]
fn a_small_update_paints_only_its_rows_and_draws_what_a_full_paint_draws(
    cx: &mut sprite_ui::TestAppContext,
) {
    sprite_ui::ink_test_glyphs(true);
    let kept: Rc<RefCell<RowPaints>> = Rc::default();
    let (probe, cx) = cx.add_window_view(|_, _| ShapeProbe {
        snapshot: crate::paint_benchmark::fixture(),
        layout: Default::default(),
        shapes: Default::default(),
        // Opening the window paints a frame; kept rows start with the first
        // frame below.
        row_paints: None,
        blink_on: true,
        font_size: px(14.0),
    });
    let rows = probe.update(cx, |probe, _| probe.snapshot.rows.len());
    let step = |cx: &mut sprite_ui::VisualTestContext,
                name: &str,
                painted: usize,
                change: fn(&mut ShapeProbe)| {
        probe.update(cx, |probe, _| change(probe));
        let (fresh, replayed) = row_paint_frame(&probe, cx, Some(&kept));
        // The same snapshot painted in full, with nothing kept from earlier
        // frames, is what the frame must look like.
        let (all, full) = row_paint_frame(&probe, cx, None);
        assert_eq!(all, rows, "{name}: the reference paints every row");
        assert_eq!(fresh, painted, "{name}: rows painted cell by cell");
        assert!(
            replayed == full,
            "{name}: a frame with rows replayed draws what a full paint draws"
        );
    };

    // RetainedGridState keeps every row from the first frame, so unchanged
    // frames update 0 rows, single-row edits update 1 row, and 1-line scrolls
    // reuse rows - 1 GPU slots via row_slots indirection.
    step(cx, "first frame", rows, |_| {});
    step(cx, "unchanged frame", 0, |_| {});
    step(cx, "one changed row", 1, |probe| {
        probe.snapshot.generation += 1;
        Arc::make_mut(&mut probe.snapshot.rows[30]).cells[10].text = "Z".into();
    });
    step(
        cx,
        "the cursor moved: the row it left and the one it entered",
        2,
        |probe| {
            probe.snapshot.cursor.row = 40;
        },
    );
    step(cx, "the cursor blinked off: its row", 1, |probe| {
        probe.blink_on = false;
    });
    step(cx, "the cursor blinked on: its row", 1, |probe| {
        probe.blink_on = true;
    });
    step(
        cx,
        "a 1-line scroll reuses all non-cursor rotated row slots",
        2,
        |probe| {
            probe.snapshot.generation += 1;
            probe.snapshot.rows.rotate_left(1);
        },
    );
    step(cx, "unchanged after scroll", 0, |_| {});
    step(cx, "a font change", rows, |probe| {
        probe.font_size = px(15.0)
    });
    step(cx, "a theme change", rows, |probe| {
        probe.snapshot.default_foreground.r ^= 0xff;
    });
}

/// Draws one frame of `probe`, keeping rows in `kept` or painting every row
/// afresh without it, and returns how many rows were painted cell by cell and
/// the frame the renderer was given.
fn row_paint_frame(
    probe: &sprite_ui::Entity<ShapeProbe>,
    cx: &mut sprite_ui::VisualTestContext,
    kept: Option<&Rc<RefCell<RowPaints>>>,
) -> (usize, Vec<sprite_ui::DrawnPrimitive>) {
    probe.update(cx, |probe, _| probe.row_paints = kept.cloned());
    PAINTED_ROWS.with(|count| count.set(0));
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx);
    });
    (
        PAINTED_ROWS.with(|count| count.get()),
        cx.drawn_primitives(),
    )
}

/// Paints one quad under `opacity`, recording it on the first frame and
/// replaying the recording on every later one.
struct ReplayProbe {
    opacity: f32,
    recording: Rc<RefCell<Option<sprite_ui::PaintRecording>>>,
    replayed: Rc<std::cell::Cell<Option<bool>>>,
}

impl sprite_ui::Render for ReplayProbe {
    fn render(
        &mut self,
        _window: &mut Window,
        _cx: &mut sprite_ui::Context<Self>,
    ) -> impl IntoElement {
        use sprite_ui::{ParentElement, Styled};
        let recording = Rc::clone(&self.recording);
        let replayed = Rc::clone(&self.replayed);
        sprite_ui::div().size_full().opacity(self.opacity).child(
            sprite_ui::canvas(
                |_, _, _| {},
                move |bounds, (), window, _| {
                    let mut kept = recording.borrow_mut();
                    match kept.as_ref() {
                        Some(recording) => replayed.set(Some(window.replay_paint(recording))),
                        None => {
                            let ((), recording) = window.record_paint(|window| {
                                window.paint_quad(fill(bounds, rgb(0xff0000)))
                            });
                            *kept = Some(recording);
                        }
                    }
                },
            )
            .size_full(),
        )
    }
}

/// A kept row holds primitives in the colours and atlas of the frame that
/// painted them. Replayed under another element opacity, or in another
/// window whose atlas does not hold its glyphs, it would draw wrongly, so
/// the replay refuses and the row is painted afresh.
#[sprite_ui::test]
fn a_recording_replays_only_in_its_own_window_and_opacity(cx: &mut sprite_ui::TestAppContext) {
    let recording: Rc<RefCell<Option<sprite_ui::PaintRecording>>> = Rc::default();
    let replayed: Rc<std::cell::Cell<Option<bool>>> = Rc::default();
    let probe = |opacity: f32| ReplayProbe {
        opacity,
        recording: Rc::clone(&recording),
        replayed: Rc::clone(&replayed),
    };
    let frame = |cx: &mut sprite_ui::VisualTestContext| {
        replayed.set(None);
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx);
        });
        replayed.get()
    };

    let first = probe(1.0);
    let (view, cx) = cx.add_window_view(|_, _| first);
    assert!(recording.borrow().is_some(), "the first frame records");
    assert_eq!(frame(cx), Some(true), "the same window and opacity replay");
    view.update(cx, |view, _| view.opacity = 0.5);
    assert_eq!(frame(cx), Some(false), "another opacity does not");
    view.update(cx, |view, _| view.opacity = 1.0);
    assert_eq!(frame(cx), Some(true));

    let second = probe(1.0);
    let (_other, cx) = cx.add_window_view(|_, _| second);
    assert_eq!(frame(cx), Some(false), "another window does not");
}

#[test]
fn retained_grid_tracks_o_changed_rows_upload_bytes_on_edit_and_scroll() {
    let mut snapshot = crate::paint_benchmark::fixture();
    let mut layout = crate::grid::LayoutCache::default();
    let shapes: Rc<RefCell<ShapeCache>> = Rc::default();
    let row_paints: Rc<RefCell<RowPaints>> = Rc::default();
    let rows_count = snapshot.rows.len();
    let cols_count = snapshot.rows[0].cells.len();
    let row_bytes = cols_count * std::mem::size_of::<GridCellInstance>();
    assert_eq!(std::mem::size_of::<GridCellInstance>(), 32);

    let sync_frame =
        |snapshot: &RenderSnapshot, layout: &mut crate::grid::LayoutCache, blink_on: bool| {
            let rows = crate::grid::prepare_rows(layout, Some(snapshot), None);
            let cursor = Some(snapshot.cursor).filter(|c| blink_on || !c.blinking);
            let paint = GridPaint::new(GridPaintSpec {
                rows,
                pass: RowPass::Whole,
                cursor,
                cursor_color: snapshot.cursor_color,
                default_fg: snapshot.default_foreground,
                default_bg: snapshot.default_background,
                palette: Some(Arc::clone(&snapshot.palette)),
                cell_width: px(8.4),
                cell_height: px(18.0),
                stroke_height: px(18.0),
                font_family: "monospace".into(),
                font_size: px(14.0),
                shapes: Rc::clone(&shapes),
                row_paints: Some(Rc::clone(&row_paints)),
                focused: true,
            });
            paint.benchmark_draw_decisions();
            let kept = row_paints.borrow();
            let retained = kept.retained();
            (
                retained.last_dirty_rows(),
                retained.last_upload_bytes(),
                retained.grid().overflow_glyphs().len(),
                retained.grid().decorations().len(),
            )
        };

    // First frame uploads all rows, populates overflow clusters ("e\u{301}") and decorations.
    let (dirty, bytes, overflow, decorations) = sync_frame(&snapshot, &mut layout, true);
    assert_eq!(dirty, rows_count);
    assert_eq!(bytes, rows_count * row_bytes);
    assert!(overflow > 0, "combining marks populate overflow glyph list");
    assert!(
        decorations > 0,
        "underlines and strikethroughs populate overlay decorations"
    );

    // Unchanged frame uploads 0 bytes.
    let (dirty, bytes, _, _) = sync_frame(&snapshot, &mut layout, true);
    assert_eq!(dirty, 0);
    assert_eq!(bytes, 0);

    // Same-generation blink on a block cursor dirties only the cursor's single row.
    let (dirty, bytes, _, _) = sync_frame(&snapshot, &mut layout, false);
    assert_eq!(dirty, 1);
    assert_eq!(bytes, row_bytes);

    // 1-row edit uploads only 1 row (O(cols) bytes).
    snapshot.generation += 1;
    Arc::make_mut(&mut snapshot.rows[30]).cells[10].text = "Z".into();
    let (dirty, bytes, _, _) = sync_frame(&snapshot, &mut layout, false);
    assert_eq!(dirty, 1);
    assert_eq!(bytes, row_bytes);

    // 1-line scroll rotates Arc<RenderRow> slots and uploads only the 1 new bottom row.
    snapshot.generation += 1;
    snapshot.rows.rotate_left(1);
    let bottom = rows_count - 1;
    Arc::make_mut(&mut snapshot.rows[bottom]).cells[0].text = "N".into();
    let (dirty, bytes, _, _) = sync_frame(&snapshot, &mut layout, false);
    assert_eq!(
        dirty, 1,
        "1-line scroll reuses rows - 1 GPU slots via row_slots indirection"
    );
    assert_eq!(bytes, row_bytes, "1-line scroll upload bytes are O(cols)");
}

#[sprite_ui::test]
fn retained_grid_paints_surface_decorations_and_three_texture_layers_in_order(
    cx: &mut sprite_ui::TestAppContext,
) {
    use sprite_ui::{
        DrawnKind, MutableTexture, ParentElement, Styled, TextureLayer, TexturePlacement,
        VramBudget,
    };

    struct InkGuard;
    impl Drop for InkGuard {
        fn drop(&mut self) {
            sprite_ui::ink_test_glyphs(false);
        }
    }
    sprite_ui::ink_test_glyphs(true);
    let _ink = InkGuard;

    struct RetainedSurfaceProbe {
        placements: Vec<TexturePlacement>,
    }

    impl sprite_ui::Render for RetainedSurfaceProbe {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut sprite_ui::Context<Self>,
        ) -> impl IntoElement {
            let placements = self.placements.clone();
            sprite_ui::div().size_full().child(
                sprite_ui::canvas(
                    |_, _, _| {},
                    move |bounds, (), window, cx| {
                        let row = one_cell_row(|cell| {
                            cell.text = "e\u{301}".into();
                            cell.style = decorated(UnderlineStyle::Curly, true);
                            cell.style.underline_color = SnapshotColor::Rgb(unpack(0x00ff88));
                        });
                        let paint = GridPaint::new(GridPaintSpec {
                            rows: Arc::from([row]),
                            pass: RowPass::Whole,
                            cursor: Some(CursorSnapshot {
                                row: 0,
                                column: 0,
                                visible: true,
                                blinking: false,
                                style: CursorStyle::Bar,
                            }),
                            cursor_color: Some(unpack(0xffaa00)),
                            default_fg: unpack(0xffffff),
                            default_bg: unpack(0x112233),
                            palette: None,
                            cell_width: px(8.0),
                            cell_height: px(16.0),
                            stroke_height: px(16.0),
                            font_family: "monospace".into(),
                            font_size: px(14.0),
                            shapes: Default::default(),
                            row_paints: None,
                            focused: true,
                        });
                        let mut state = RetainedGridState::default();
                        paint.paint_retained_surface(
                            &mut state,
                            bounds.origin,
                            &placements,
                            window,
                            cx,
                        );
                        assert_eq!(state.grid().overflow_for_row(0).len(), 1);
                        assert_eq!(state.grid().decorations().len(), 3);
                    },
                )
                .size_full(),
            )
        }
    }

    let budget = VramBudget::new(4096);
    let tex_bg = MutableTexture::create_rgba(&budget, 2, 2, &[0x11; 16]).expect("below bg");
    let tex_mid = MutableTexture::create_rgba(&budget, 2, 2, &[0x22; 16]).expect("below text");
    let tex_top = MutableTexture::create_rgba(&budget, 2, 2, &[0x33; 16]).expect("above text");
    let make_placement = |texture, layer| TexturePlacement {
        texture,
        layer,
        source_uv: sprite_ui::bounds(point(0.0, 0.0), size(1.0, 1.0)),
        dest_bounds: sprite_ui::bounds(point(px(0.0), px(0.0)), size(px(16.0), px(16.0))),
        clip: None,
    };
    let placements = vec![
        make_placement(tex_top.handle(), TextureLayer::AboveText),
        make_placement(tex_bg.handle(), TextureLayer::BelowBackground),
        make_placement(tex_mid.handle(), TextureLayer::BelowText),
    ];

    let (_view, cx) = cx.add_window_view(move |_, _| RetainedSurfaceProbe { placements });
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx);
    });
    let kinds: Vec<DrawnKind> = cx.drawn_primitives().into_iter().map(|p| p.kind).collect();
    assert_eq!(
        kinds,
        vec![
            DrawnKind::PolychromeSprite, // BelowBackground
            DrawnKind::Surface,          // RetainedGrid cells
            DrawnKind::PolychromeSprite, // BelowText
            DrawnKind::Underline,        // Curly underline
            DrawnKind::Underline,        // Strikethrough
            DrawnKind::Underline,        // Bar cursor decoration
            DrawnKind::PolychromeSprite, // AboveText
        ]
    );
    drop((tex_bg, tex_mid, tex_top));
    assert_eq!(budget.used_bytes(), 0);
}

#[sprite_ui::test]
fn live_grid_paint_resolves_real_fonts_caches_glyphs_and_invalidates_on_font_or_scale_change(
    cx: &mut sprite_ui::TestAppContext,
) {
    use sprite_ui::{DrawnKind, ParentElement, Styled};

    struct InkGuard;
    impl Drop for InkGuard {
        fn drop(&mut self) {
            sprite_ui::ink_test_glyphs(false);
        }
    }
    sprite_ui::ink_test_glyphs(true);
    let _ink = InkGuard;

    struct LiveProbe {
        font_family: SharedString,
        font_size: Pixels,
        cell_height: Pixels,
        cursor_visible: bool,
        row_paints: Rc<RefCell<RowPaints>>,
        rows: crate::grid::PositionedRows,
    }

    impl sprite_ui::Render for LiveProbe {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut sprite_ui::Context<Self>,
        ) -> impl IntoElement {
            let paint = GridPaint::new(GridPaintSpec {
                rows: Arc::clone(&self.rows),
                pass: RowPass::Whole,
                cursor: self.cursor_visible.then_some(CursorSnapshot {
                    row: 0,
                    column: 0,
                    visible: true,
                    blinking: true,
                    style: CursorStyle::Bar,
                }),
                cursor_color: Some(unpack(0xffaa00)),
                default_fg: unpack(0xffffff),
                default_bg: unpack(0x112233),
                palette: None,
                cell_width: px(8.0),
                cell_height: self.cell_height,
                stroke_height: px(16.0),
                font_family: self.font_family.clone(),
                font_size: self.font_size,
                shapes: Default::default(),
                row_paints: Some(Rc::clone(&self.row_paints)),
                focused: true,
            });
            sprite_ui::div().size_full().child(paint)
        }
    }

    let row = Arc::new(vec![
        PositionedCell {
            column: 0,
            columns: 1,
            text: "A".into(),
            style: plain_style(SnapshotColor::Default, SnapshotColor::Default, false),
            selected: false,
            hovered_link: false,
        },
        PositionedCell {
            column: 1,
            columns: 1,
            text: "B".into(),
            style: plain_style(SnapshotColor::Default, SnapshotColor::Default, false),
            selected: false,
            hovered_link: false,
        },
        PositionedCell {
            column: 2,
            columns: 1,
            text: "A".into(),
            style: plain_style(SnapshotColor::Default, SnapshotColor::Default, false),
            selected: false,
            hovered_link: false,
        },
    ]);
    let row_paints: Rc<RefCell<RowPaints>> = Rc::default();
    let (probe, cx) = cx.add_window_view({
        let row_paints = Rc::clone(&row_paints);
        move |_, _| LiveProbe {
            font_family: "monospace".into(),
            font_size: px(14.0),
            cell_height: px(16.0),
            cursor_visible: true,
            row_paints,
            rows: Arc::from([row]),
        }
    });

    let draw_frame = |cx: &mut sprite_ui::VisualTestContext| {
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx);
        });
    };

    // First frame resolves real FontId (not FontId::INVALID) and caches 'A' and 'B' into
    // distinct real atlas tiles (not the old [0, 0, fallback_w, fallback_h] fallback).
    draw_frame(cx);
    assert!(
        cx.drawn_primitives()
            .iter()
            .any(|p| p.kind == DrawnKind::Surface),
        "live GridPaint submits RetainedGrid via paint_retained_grid"
    );
    let primary_font_id = cx.update(|window, _| {
        window
            .text_system()
            .resolve_font(&terminal_font(&"monospace".into(), false, false))
    });
    assert_ne!(primary_font_id, FontId::INVALID);
    let initial_offset_y_a;
    {
        let kept = row_paints.borrow();
        let grid = kept.retained().grid();
        assert_eq!(kept.retained().last_dirty_rows(), 0);
        let cell_a0 = grid.cells()[0];
        let cell_b = grid.cells()[1];
        let cell_a2 = grid.cells()[2];
        assert!(cell_a0.glyph_rect[2] > 0 && cell_a0.glyph_rect[3] > 0);
        assert!(cell_b.glyph_rect[2] > 0 && cell_b.glyph_rect[3] > 0);
        // 'A' and 'B' must pack to distinct atlas tile rectangles (not both at [0, 0, fallback]).
        assert_ne!(cell_a0.glyph_rect, cell_b.glyph_rect);
        assert_ne!(cell_a0.glyph_rect, [0, 0, 16, 32]);
        assert_ne!(cell_b.glyph_rect, [0, 0, 16, 32]);
        assert!(
            cell_a0.glyph_rect[0] > 0
                || cell_a0.glyph_rect[1] > 0
                || cell_b.glyph_rect[0] > 0
                || cell_b.glyph_rect[1] > 0,
            "at least one packed atlas tile must have a non-zero origin: A={:?}, B={:?}",
            cell_a0.glyph_rect,
            cell_b.glyph_rect,
        );
        // Repeated 'A' reuses the exact cached atlas rect & offset.
        assert_eq!(cell_a0.glyph_rect, cell_a2.glyph_rect);
        assert_eq!(cell_a0.glyph_offset, cell_a2.glyph_offset);
        initial_offset_y_a = cell_a0.glyph_offset[1];
    }

    // Same-generation blink on a bar cursor does 0 dirty row updates and 0 upload bytes.
    probe.update(cx, |p, _| p.cursor_visible = false);
    SHAPED_CELLS.with(|c| c.set(0));
    draw_frame(cx);
    assert_eq!(SHAPED_CELLS.with(|c| c.get()), 0);
    assert_eq!(row_paints.borrow().retained().last_dirty_rows(), 0);
    assert_eq!(row_paints.borrow().retained().last_upload_bytes(), 0);

    // Changing cell_height invalidates the glyph cache so vertical padding/offset updates.
    probe.update(cx, |p, _| p.cell_height = px(24.0));
    SHAPED_CELLS.with(|c| c.set(0));
    draw_frame(cx);
    assert!(SHAPED_CELLS.with(|c| c.get()) >= 2);
    assert_ne!(
        row_paints.borrow().retained().grid().cells()[0].glyph_offset[1],
        initial_offset_y_a
    );

    // Changing font family invalidates the glyph cache and re-resolves.
    probe.update(cx, |p, _| p.font_family = "Menlo".into());
    SHAPED_CELLS.with(|c| c.set(0));
    draw_frame(cx);
    assert!(SHAPED_CELLS.with(|c| c.get()) >= 1);
    assert_eq!(row_paints.borrow().retained().last_dirty_rows(), 1);

    // Changing font size invalidates the glyph cache and re-resolves.
    probe.update(cx, |p, _| p.font_size = px(16.0));
    SHAPED_CELLS.with(|c| c.set(0));
    draw_frame(cx);
    assert!(SHAPED_CELLS.with(|c| c.get()) >= 1);
    assert_eq!(row_paints.borrow().retained().last_dirty_rows(), 1);

    // Changing display scale factor (TestAppContext starts at 2.0) invalidates
    // the glyph cache and re-resolves (simulate_scale_factor draws its own frame).
    SHAPED_CELLS.with(|c| c.set(0));
    cx.simulate_scale_factor(1.0);
    assert!(SHAPED_CELLS.with(|c| c.get()) >= 1);
    SHAPED_CELLS.with(|c| c.set(0));
    draw_frame(cx);
    assert_eq!(SHAPED_CELLS.with(|c| c.get()), 0);
}

#[sprite_ui::test]
fn live_grid_paint_submits_all_three_texture_placement_layers_with_retained_grid(
    cx: &mut sprite_ui::TestAppContext,
) {
    use sprite_term::{Layer, Placement, Rectangle};
    use sprite_ui::{DrawnKind, MutableTexture, ParentElement, Styled, VramBudget};

    struct PlacementGridProbe {
        placements: GridPlacements,
        row_paints: Rc<RefCell<RowPaints>>,
    }

    impl sprite_ui::Render for PlacementGridProbe {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut sprite_ui::Context<Self>,
        ) -> impl IntoElement {
            let row = one_cell_row(|cell| {
                cell.text = "X".into();
            });
            let paint = GridPaint::new(GridPaintSpec {
                rows: Arc::from([row]),
                pass: RowPass::Whole,
                cursor: None,
                cursor_color: None,
                default_fg: unpack(0xffffff),
                default_bg: unpack(0x112233),
                palette: None,
                cell_width: px(8.0),
                cell_height: px(16.0),
                stroke_height: px(16.0),
                font_family: "monospace".into(),
                font_size: px(14.0),
                shapes: Default::default(),
                row_paints: Some(Rc::clone(&self.row_paints)),
                focused: true,
            })
            .with_placements(self.placements.clone());
            sprite_ui::div().size_full().child(paint)
        }
    }

    let budget = VramBudget::new(4096);
    let tex_bg = MutableTexture::create_rgba(&budget, 4, 4, &[0x11; 64]).expect("bg");
    let tex_mid = MutableTexture::create_rgba(&budget, 4, 4, &[0x22; 64]).expect("mid");
    let tex_top = MutableTexture::create_rgba(&budget, 4, 4, &[0x33; 64]).expect("top");
    let make_fixed = |texture, layer| FixedGridPlacement {
        texture,
        placement: Placement {
            image: 1,
            placement: 1,
            layer,
            viewport_column: 0,
            viewport_row: 0,
            x_offset: 0,
            y_offset: 0,
            source: Rectangle {
                x: 0,
                y: 0,
                width: 4,
                height: 4,
            },
            pixel_width: 16,
            pixel_height: 16,
            columns: 2,
            rows: 1,
            is_virtual: false,
            visible: true,
        },
        image_width: 4,
        image_height: 4,
    };
    let placements = GridPlacements {
        fixed: vec![
            make_fixed(tex_top.handle(), Layer::AboveText),
            make_fixed(tex_bg.handle(), Layer::BelowBackground),
            make_fixed(tex_mid.handle(), Layer::BelowText),
        ],
        tiles: Vec::new(),
        painted_tiles: None,
    };
    let row_paints: Rc<RefCell<RowPaints>> = Rc::default();
    let (_probe, cx) = cx.add_window_view({
        let row_paints = Rc::clone(&row_paints);
        move |_, _| PlacementGridProbe {
            placements,
            row_paints,
        }
    });
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx);
    });
    let kinds: Vec<DrawnKind> = cx.drawn_primitives().into_iter().map(|p| p.kind).collect();
    assert_eq!(
        kinds,
        vec![
            DrawnKind::PolychromeSprite, // BelowBackground
            DrawnKind::Surface,          // RetainedGrid cells
            DrawnKind::PolychromeSprite, // BelowText
            DrawnKind::PolychromeSprite, // AboveText
        ]
    );
    // Default-background cell leaves bg_rgba transparent when a BelowBackground image is present.
    assert_eq!(
        row_paints.borrow().retained().grid().cells()[0].bg_rgba,
        [0, 0, 0, 0]
    );
    drop((tex_bg, tex_mid, tex_top));
    assert_eq!(budget.used_bytes(), 0);
}

#[sprite_ui::test]
fn geometry_cells_paint_below_above_text_kitty_placements(cx: &mut sprite_ui::TestAppContext) {
    use sprite_term::{Layer, Placement, Rectangle};
    use sprite_ui::{DrawnKind, MutableTexture, ParentElement, Styled, VramBudget};

    struct GeometryAboveTextProbe {
        placements: GridPlacements,
        row_paints: Rc<RefCell<RowPaints>>,
    }

    impl sprite_ui::Render for GeometryAboveTextProbe {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut sprite_ui::Context<Self>,
        ) -> impl IntoElement {
            let row = one_cell_row(|cell| {
                cell.text = "▀".into();
            });
            let paint = GridPaint::new(GridPaintSpec {
                rows: Arc::from([row]),
                pass: RowPass::Whole,
                cursor: None,
                cursor_color: None,
                default_fg: unpack(0xffffff),
                default_bg: unpack(0x112233),
                palette: None,
                cell_width: px(8.0),
                cell_height: px(16.0),
                stroke_height: px(16.0),
                font_family: "monospace".into(),
                font_size: px(14.0),
                shapes: Default::default(),
                row_paints: Some(Rc::clone(&self.row_paints)),
                focused: true,
            })
            .with_placements(self.placements.clone());
            sprite_ui::div().size_full().child(paint)
        }
    }

    let budget = VramBudget::new(4096);
    let tex_bg = MutableTexture::create_rgba(&budget, 4, 4, &[0x11; 64]).expect("bg");
    let tex_top = MutableTexture::create_rgba(&budget, 4, 4, &[0x33; 64]).expect("top");
    let make_fixed = |texture, layer| FixedGridPlacement {
        texture,
        placement: Placement {
            image: 1,
            placement: 1,
            layer,
            viewport_column: 0,
            viewport_row: 0,
            x_offset: 0,
            y_offset: 0,
            source: Rectangle {
                x: 0,
                y: 0,
                width: 4,
                height: 4,
            },
            pixel_width: 16,
            pixel_height: 16,
            columns: 2,
            rows: 1,
            is_virtual: false,
            visible: true,
        },
        image_width: 4,
        image_height: 4,
    };
    let placements = GridPlacements {
        fixed: vec![
            make_fixed(tex_top.handle(), Layer::AboveText),
            make_fixed(tex_bg.handle(), Layer::BelowBackground),
        ],
        tiles: Vec::new(),
        painted_tiles: None,
    };
    let row_paints: Rc<RefCell<RowPaints>> = Rc::default();
    let (_probe, cx) = cx.add_window_view({
        let row_paints = Rc::clone(&row_paints);
        move |_, _| GeometryAboveTextProbe {
            placements,
            row_paints,
        }
    });
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx);
    });
    let kinds: Vec<DrawnKind> = cx.drawn_primitives().into_iter().map(|p| p.kind).collect();
    assert_eq!(
        kinds,
        vec![
            DrawnKind::PolychromeSprite, // BelowBackground
            DrawnKind::Surface,          // RetainedGrid cells
            DrawnKind::Quad,             // Block element geometry ('▀')
            DrawnKind::PolychromeSprite, // AboveText on top of geometry
        ]
    );
    drop((tex_bg, tex_top));
    assert_eq!(budget.used_bytes(), 0);
}
