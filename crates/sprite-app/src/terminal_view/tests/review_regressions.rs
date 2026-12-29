use super::*;

fn with_view(
    cx: &mut sprite_ui::TestAppContext,
    command: Vec<std::ffi::OsString>,
    run: impl FnOnce(&sprite_ui::Entity<TerminalView>, &mut sprite_ui::VisualTestContext),
) {
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    cx.set_global(crate::tokens::TokenRegistry::new(&settings.colors));
    let (sender, _exits) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::new(
            Some(command),
            settings,
            Vec::new(),
            None,
            PaneExit {
                sender,
                identity: (crate::tabs::TabId(1), crate::pane_tree::PaneId(1)),
            },
            window,
            cx,
        )
    });
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for_bundle(&view, cx, |_| true);
        run(&view, cx);
    }));
    if let Some(cleanup) = view.update(cx, |view, _| view.begin_shutdown()) {
        cleanup.wait().unwrap();
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

fn shell(args: &[&str]) -> Vec<std::ffi::OsString> {
    crate::test_event_pressure::child_command(args)
}

/// An image placed below the text (a negative z-index) is drawn between the
/// cells' grounds and their glyphs, so text printed over it stays readable.
/// The grid's two passes are each one layer, and this is the order those two
/// layers and the image between them reach the renderer in.
#[sprite_ui::test]
fn an_image_below_the_text_is_drawn_under_the_glyphs_over_it(cx: &mut sprite_ui::TestAppContext) {
    use sprite_ui::DrawnKind;
    sprite_ui::ink_test_glyphs(true);
    #[cfg(not(windows))]
    let command = shell(&[
        "--emit",
        r"\033_Ga=T,f=32,s=1,v=1,i=1,c=4,r=1,z=-1,C=1,q=2;/////w==\033\\WWWW",
        "--sleep",
        "30",
    ]);
    #[cfg(windows)]
    let command = shell(&["--emit", "READY", "--sleep", "30"]);
    with_view(cx, command, |view, cx| {
        // ConPTY's first paint of its own buffer would blank injected text,
        // so the letters go in only after that paint has arrived.
        #[cfg(windows)]
        {
            wait_for_bundle(view, cx, |bundle| {
                bundle
                    .pane
                    .rows
                    .iter()
                    .any(|row| row.text.contains("READY"))
            });
            view.update(cx, |view, _| {
                view.inject_test_vt_output(
                    b"\x1b_Ga=T,f=32,s=1,v=1,i=1,c=4,r=1,z=-1,C=1,q=2;/////w==\x1b\\WWWW",
                );
            });
        }
        wait_for_bundle(view, cx, |bundle| {
            bundle
                .graphics
                .as_ref()
                .is_some_and(|frame| !frame.placements.is_empty())
                && bundle
                    .render
                    .rows
                    .iter()
                    .any(|row| row.cells.iter().any(|cell| cell.text == "W"))
        });
        focus_and_draw(view, cx);
        let drawn = cx.drawn_primitives();
        let surface = drawn
            .iter()
            .position(|primitive| primitive.kind == DrawnKind::Surface)
            .unwrap_or_else(|| panic!("the retained grid surface is drawn: {drawn:?}"));
        let image = drawn
            .iter()
            .position(|primitive| primitive.kind == DrawnKind::PolychromeSprite)
            .unwrap_or_else(|| panic!("the image is drawn: {drawn:?}"));
        assert!(
            drawn[image].bounds.intersects(&drawn[surface].bounds),
            "the below-text image overlaps the grid surface: {drawn:?}"
        );
        assert!(
            image > surface,
            "below-text placement is submitted with the retained grid surface: {drawn:?}"
        );
        let placements = view.read_with(cx, |view, _| {
            let snapshot = view.bundle.as_ref().map(|b| b.render.as_ref());
            let mut cache = crate::grid::LayoutCache::default();
            let rows = crate::grid::prepare_rows(&mut cache, snapshot, None);
            let metrics = view.terminal_grid_metrics();
            view.grid_placements(&rows, metrics.cells.width(), metrics.cells.height())
        });
        assert_eq!(placements.fixed.len(), 1);
        assert_eq!(
            placements.fixed[0].placement.layer,
            sprite_term::Layer::BelowText
        );
    });
}

#[sprite_ui::test]
fn review_fixed_image_matches_requested_columns_at_two_x(cx: &mut sprite_ui::TestAppContext) {
    #[cfg(not(windows))]
    let command = shell(&[
        "--emit",
        r"\033_Ga=T,f=32,s=1,v=1,i=1,c=10,r=2,q=2;/////w==\033\\",
        "--sleep",
        "30",
    ]);
    #[cfg(windows)]
    let command = shell(&["--sleep", "30"]);
    with_view(cx, command, |view, cx| {
        #[cfg(windows)]
        view.update(cx, |view, _| {
            view.inject_test_vt_output(b"\x1b_Ga=T,f=32,s=1,v=1,i=1,c=10,r=2,q=2;/////w==\x1b\\");
        });
        cx.simulate_scale_factor(2.0);
        wait_for_bundle(view, cx, |bundle| {
            bundle
                .graphics
                .as_ref()
                .is_some_and(|frame| !frame.placements.is_empty())
        });
        focus_and_draw(view, cx);
        let scale = cx.update(|window, _| window.scale_factor());
        assert_eq!(scale, 2.0);
        let expected = view.read_with(cx, |view, _| {
            let placement = &view
                .bundle
                .as_ref()
                .unwrap()
                .graphics
                .as_ref()
                .unwrap()
                .placements[0];
            px(placement.pixel_width as f32 / scale)
        });
        let drawn = cx
            .drawn_primitives()
            .into_iter()
            .find(|primitive| primitive.kind == sprite_ui::DrawnKind::PolychromeSprite)
            .expect("fixed image placement was drawn");
        let drawn_logical_width = px(drawn.bounds.size.width.0 / scale);
        eprintln!("requested 10 columns: expected={expected:?}, drawn={drawn_logical_width:?}");
        assert!(
            (f32::from(drawn_logical_width) - f32::from(expected)).abs() < 1.0,
            "physical placement dimensions must be converted to logical pixels"
        );
    });
}

#[sprite_ui::test]
fn fixed_image_crop_and_offsets_use_logical_pixels_at_each_scale(
    cx: &mut sprite_ui::TestAppContext,
) {
    let payload = "/".repeat(256);
    #[cfg(not(windows))]
    let command = {
        let emit = format!(
            "\\033_Ga=T,f=32,s=8,v=6,i=11,c=10,r=2,x=2,y=1,w=4,h=3,X=4,Y=6,q=2;{payload}\\033\\\\"
        );
        shell(&["--emit", &emit, "--sleep", "30"])
    };
    #[cfg(windows)]
    let command = shell(&["--sleep", "30"]);
    for scale in [1.0, 2.0] {
        with_view(cx, command.clone(), |view, cx| {
            #[cfg(windows)]
            view.update(cx, |view, _| {
                let raw = format!(
                    "\x1b_Ga=T,f=32,s=8,v=6,i=11,c=10,r=2,x=2,y=1,w=4,h=3,X=4,Y=6,q=2;{payload}\x1b\\"
                );
                view.inject_test_vt_output(raw.as_bytes());
            });
            cx.simulate_scale_factor(scale);
            wait_for_bundle(view, cx, |bundle| {
                bundle
                    .graphics
                    .as_ref()
                    .is_some_and(|frame| !frame.placements.is_empty())
            });
            focus_and_draw(view, cx);
            let placement = view.read_with(cx, |view, _| {
                view.bundle
                    .as_ref()
                    .unwrap()
                    .graphics
                    .as_ref()
                    .unwrap()
                    .placements[0]
            });
            assert_eq!(
                (
                    placement.source.x,
                    placement.source.y,
                    placement.source.width,
                    placement.source.height
                ),
                (2, 1, 4, 3)
            );
            assert_eq!((placement.x_offset, placement.y_offset), (4, 6));
            let origin = view
                .read_with(cx, |view, _| view.content_origin_for_test())
                .unwrap();
            let metrics = view.read_with(cx, |view, _| view.terminal_grid_metrics());
            let sprite = cx
                .drawn_primitives()
                .into_iter()
                .find(|primitive| primitive.kind == sprite_ui::DrawnKind::PolychromeSprite)
                .expect("fixed image texture placement was drawn");
            let width = px(placement.pixel_width as f32 / scale);
            let height = px(placement.pixel_height as f32 / scale);
            let expected_origin = sprite_ui::point(
                origin.x
                    + metrics.cells.width() * placement.viewport_column as f32
                    + px(4.0 / scale),
                origin.y + metrics.cells.height() * placement.viewport_row as f32 + px(6.0 / scale),
            );
            let drawn_origin = sprite_ui::point(
                px(sprite.bounds.origin.x.0 / scale),
                px(sprite.bounds.origin.y.0 / scale),
            );
            let drawn_size = sprite_ui::size(
                px(sprite.bounds.size.width.0 / scale),
                px(sprite.bounds.size.height.0 / scale),
            );
            assert!((drawn_origin.x - expected_origin.x).abs() <= px(1e-3));
            assert!((drawn_origin.y - expected_origin.y).abs() <= px(1e-3));
            assert!((drawn_size.width - width).abs() <= px(1e-3));
            assert!((drawn_size.height - height).abs() <= px(1e-3));
            let tp = view.read_with(cx, |view, _| {
                let frame = view.bundle.as_ref().unwrap().graphics.as_ref().unwrap();
                let image = frame.image(placement.image).unwrap();
                view.textures
                    .texture_placement(
                        &placement,
                        image,
                        origin,
                        metrics.cells.width(),
                        metrics.cells.height(),
                        scale,
                        None,
                    )
                    .unwrap()
            });
            assert_eq!(
                tp.source_uv,
                sprite_ui::bounds(
                    sprite_ui::point(2.0 / 8.0, 1.0 / 6.0),
                    sprite_ui::size(4.0 / 8.0, 3.0 / 6.0),
                )
            );
        });
    }
}

#[sprite_ui::test]
fn review_ime_stays_at_cursor_across_blink(cx: &mut sprite_ui::TestAppContext) {
    with_view(
        cx,
        shell(&["--emit", r"\033[5;9H\033[?12h", "--sleep", "30"]),
        |view, cx| {
            wait_for_bundle(view, cx, |bundle| {
                bundle.render.cursor.row == 4
                    && bundle.render.cursor.column == 8
                    && bundle.render.cursor.blinking
            });
            focus_and_draw(view, cx);
            view.update_in(cx, |view, window, cx| {
                sprite_ui::EntityInputHandler::replace_and_mark_text_in_range(
                    view, None, "日本", None, window, cx,
                );
                view.blink_on = true;
            });
            redraw(cx);
            let visible = cx
                .debug_bounds("review-preedit")
                .expect("composition is drawn");
            clock_beat(view, cx);
            assert!(!view.read_with(cx, |view, _| view.blink_on));
            redraw(cx);
            let hidden = cx
                .debug_bounds("review-preedit")
                .expect("composition remains drawn");
            eprintln!(
                "composition blink on={:?}, off={:?}",
                visible.origin, hidden.origin
            );
            assert_eq!(
                visible.origin, hidden.origin,
                "blinking must not move composition text"
            );
        },
    );
}

#[sprite_ui::test]
fn review_unchanged_images_reuse_textures_under_collective_pressure(
    cx: &mut sprite_ui::TestAppContext,
) {
    #[cfg(not(windows))]
    let command = shell(&[
        "--noecho",
        "--emit",
        r"\033_Ga=T,f=32,s=1,v=1,i=1,q=2;/////w==\033\\\033_Ga=T,f=32,s=1,v=1,i=2,q=2;/////w==\033\\\033_Ga=T,f=32,s=1,v=1,i=3,q=2;/////w==\033\\READY",
        "--on-line-emit",
        "UPDATED",
    ]);
    #[cfg(windows)]
    let command = shell(&["--noecho", "--on-line-emit", "UPDATED"]);
    with_view(cx, command, |view, cx| {
        #[cfg(windows)]
        view.update(cx, |view, _| {
            view.inject_test_vt_output(
                b"\x1b_Ga=T,f=32,s=1,v=1,i=1,q=2;/////w==\x1b\\\x1b_Ga=T,f=32,s=1,v=1,i=2,q=2;/////w==\x1b\\\x1b_Ga=T,f=32,s=1,v=1,i=3,q=2;/////w==\x1b\\READY",
            );
        });
        let initial = wait_for_bundle(view, cx, |bundle| {
            bundle
                .graphics
                .as_ref()
                .is_some_and(|frame| frame.images.len() == 3)
                && bundle
                    .pane
                    .rows
                    .iter()
                    .any(|row| row.text.contains("READY"))
        });
        let before = view.update(cx, |view, _| {
            view.textures.set_budget(8);
            view.refresh_textures(&initial);
            initial
                .graphics
                .as_ref()
                .unwrap()
                .images
                .iter()
                .filter_map(|image| {
                    view.textures
                        .get(image.id, image.generation)
                        .map(|texture| (image.id, image.generation, texture))
                })
                .collect::<Vec<_>>()
        });
        assert_eq!(before.len(), 2);
        view.update(cx, |view, _| {
            view.send(TerminalCommand::Input(b"go\n".to_vec()))
        });
        let next = wait_for_bundle(view, cx, |bundle| {
            bundle
                .pane
                .rows
                .iter()
                .any(|row| row.text.contains("UPDATED"))
        });
        for (a, b) in initial
            .graphics
            .as_ref()
            .unwrap()
            .images
            .iter()
            .zip(&next.graphics.as_ref().unwrap().images)
        {
            assert_eq!((a.id, a.generation), (b.id, b.generation));
        }
        let rebuilt = view.read_with(cx, |view, _| {
            before
                .iter()
                .filter(|(id, generation, texture)| {
                    view.textures
                        .get(*id, *generation)
                        .is_none_or(|after| !Arc::ptr_eq(texture, &after))
                })
                .count()
        });
        eprintln!(
            "unchanged cached textures replaced after text-only output: {rebuilt}/{}",
            before.len()
        );
        assert_eq!(
            rebuilt, 0,
            "text-only output must not rebuild retained unchanged images"
        );
    });
}
