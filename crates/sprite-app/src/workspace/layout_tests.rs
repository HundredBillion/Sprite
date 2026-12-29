use super::test_support::*;
use super::*;

#[sprite_ui::test]
fn quit_toast_is_centered_above_panes_without_moving_their_geometry(
    cx: &mut sprite_ui::TestAppContext,
) {
    let (workspace, cx) = test_workspace(cx);
    cx.simulate_resize(sprite_ui::size(px(1000.0), px(700.0)));
    draw_workspace(cx);
    let panes = cx.debug_bounds("workspace-panes").unwrap();
    let published = publications(&workspace, cx);
    workspace.update(cx, |workspace, cx| {
        assert!(!workspace.confirm_close(cx));
    });
    draw_workspace(cx);
    let toast = cx.debug_bounds("workspace-quit-toast").unwrap();
    assert!((toast.center().x - px(500.0)).abs() < px(1.0));
    assert_eq!(toast.origin.y, px(154.0));
    assert!(toast.size.width < px(1000.0));
    assert!(toast.size.height > px(40.0));
    assert!(toast.bottom() < px(350.0));
    assert_eq!(cx.debug_bounds("workspace-panes").unwrap(), panes);
    assert_eq!(publications(&workspace, cx), published);
    assert!(cx.debug_bounds("workspace-confirmation").is_none());
}
fn publications(
    workspace: &sprite_ui::Entity<super::Workspace>,
    cx: &mut sprite_ui::VisualTestContext,
) -> usize {
    workspace.read_with(cx, |workspace, _| workspace.panes.layout_publications())
}
#[sprite_ui::test]
fn idle_workspace_does_not_refresh_titles_or_publish_layout(cx: &mut sprite_ui::TestAppContext) {
    let (workspace, cx) = test_workspace(cx);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.split(Orientation::Horizontal, window, cx);
        workspace.open_tab(window, cx);
        workspace.switch_tab(false, cx);
        workspace.begin_rename(cx);
    });
    draw_workspace(cx);
    let before = (
        super::DISPLAY_STRINGS.with(|count| count.get()),
        crate::terminal_view::TITLE_QUERIES.with(|count| count.get()),
        crate::terminal_view::TITLE_STRINGS.with(|count| count.get()),
        crate::terminal_view::FOREGROUND_QUERIES.with(|count| count.get()),
        workspace.read_with(cx, |workspace, _| workspace.panes.layout_publications()),
    );
    for _ in 0..4 {
        draw_workspace(cx);
    }
    let after = (
        super::DISPLAY_STRINGS.with(|count| count.get()),
        crate::terminal_view::TITLE_QUERIES.with(|count| count.get()),
        crate::terminal_view::TITLE_STRINGS.with(|count| count.get()),
        crate::terminal_view::FOREGROUND_QUERIES.with(|count| count.get()),
        workspace.read_with(cx, |workspace, _| workspace.panes.layout_publications()),
    );
    assert_eq!(
        after, before,
        "idle frames must only consume cached titles and layout"
    );
}
#[sprite_ui::test]
fn layout_mutations_publish_only_changed_observation_geometry(cx: &mut sprite_ui::TestAppContext) {
    let (workspace, cx) = test_workspace(cx);
    assert_eq!(publications(&workspace, cx), 1);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.split(Orientation::Horizontal, window, cx)
    });
    assert_eq!(publications(&workspace, cx), 2);
    let placed = workspace.read_with(cx, |workspace, _| workspace.dividers[0].0);
    workspace.update(cx, |workspace, cx| {
        workspace.begin_divider_drag(placed, placed.boundary, cx);
        workspace.drag_divider(
            sprite_ui::point(sprite_ui::px(placed.boundary - 40.0), sprite_ui::px(0.0)),
            cx,
        );
        workspace.end_divider_drag(cx);
    });
    assert_eq!(publications(&workspace, cx), 3);
    workspace.update(cx, |workspace, cx| {
        workspace.reset_divider(placed.pane, placed.direction, cx)
    });
    assert_eq!(publications(&workspace, cx), 4);
    workspace.update(cx, |workspace, cx| {
        workspace.reset_divider(placed.pane, placed.direction, cx)
    });
    assert_eq!(publications(&workspace, cx), 4);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.nudge_divider(Direction::Left, window, cx)
    });
    assert_eq!(publications(&workspace, cx), 5);
    workspace.update(cx, |workspace, cx| {
        workspace.focus_direction(Direction::Left, cx)
    });
    assert_eq!(publications(&workspace, cx), 6);
    let size = sprite_ui::size(sprite_ui::px(1000.0), sprite_ui::px(700.0));
    cx.simulate_resize(size);
    draw_workspace(cx);
    assert_eq!(
        publications(&workspace, cx),
        6,
        "pixel resize does not change normalized observation geometry"
    );
    workspace.read_with(cx, |workspace, _| {
        assert_eq!(workspace.viewport, size);
    });
    let background = workspace.read_with(cx, |workspace, _| {
        (
            workspace.tabs.active_tab().unwrap(),
            workspace.tabs.active().unwrap().focus().unwrap(),
        )
    });
    workspace.update_in(cx, |workspace, window, cx| workspace.open_tab(window, cx));
    assert_eq!(publications(&workspace, cx), 7);
    workspace.update(cx, |workspace, cx| workspace.switch_tab(false, cx));
    assert_eq!(
        publications(&workspace, cx),
        7,
        "observation focus belongs to each tab, not only the active tab"
    );
    workspace.read_with(cx, |workspace, _| {
        assert_eq!(workspace.placements.len(), 2);
        assert_eq!(
            workspace.placements[0].4,
            700.0 - super::TAB_STRIP_HEIGHT - super::DIVIDER_PX
        );
    });
    workspace.update(cx, |workspace, cx| workspace.switch_tab(true, cx));
    workspace.update(cx, |workspace, cx| {
        workspace.close_exited_pane(background.0, background.1, cx)
    });
    assert_eq!(publications(&workspace, cx), 8);
    workspace.update(cx, |workspace, cx| workspace.close_active_tab(false, cx));
    assert_eq!(publications(&workspace, cx), 9);
    workspace.read_with(cx, |workspace, _| {
        assert_eq!(workspace.placements.len(), 1);
        assert_eq!(workspace.placements[0].4, 699.0);
        assert_eq!(workspace.pane_titles.len(), 1);
    });
    assert_eq!(publications(&workspace, cx), 9);
    workspace.update(cx, |workspace, cx| workspace.close_focused_pane(false, cx));
    assert_eq!(publications(&workspace, cx), 10);
    workspace.read_with(cx, |workspace, _| {
        assert!(workspace.placements.is_empty());
        assert!(workspace.pane_titles.is_empty());
    });
}

#[sprite_ui::test]
fn resized_workspace_allocates_each_retained_terminal_its_placement(
    cx: &mut sprite_ui::TestAppContext,
) {
    let (workspace, cx) = test_workspace(cx);
    let terminals = workspace.update_in(cx, |workspace, window, cx| {
        let mut terminals = Vec::new();
        let mut make = |tab, pane| {
            let terminal = cx.new(|cx| {
                TerminalView::new(
                    workspace.command.clone(),
                    workspace.settings.clone(),
                    Vec::new(),
                    None,
                    PaneExit {
                        sender: workspace.exit_sender.clone(),
                        identity: (tab, pane),
                    },
                    window,
                    cx,
                )
            });
            terminals.push((pane, terminal.clone()));
            Rc::new(terminal) as Rc<dyn PaneHandle<Request = SurfaceRequest>>
        };
        workspace.tabs = Tabs::new(&mut make);
        workspace.tabs.split(Orientation::Horizontal, make);
        workspace.refresh_layout(cx);
        terminals
    });
    cx.simulate_resize(sprite_ui::size(px(1000.0), px(700.0)));
    draw_workspace(cx);
    workspace.read_with(cx, |workspace, cx| {
        assert_eq!(workspace.placements.len(), terminals.len());
        for (pane, _, _, width, height, _) in &workspace.placements {
            let (_, terminal) = terminals.iter().find(|(id, _)| id == pane).unwrap();
            assert_eq!(
                terminal.read(cx).allocated_for_test(),
                Some(sprite_ui::size(px(*width), px(*height)))
            );
        }
    });
}

#[sprite_ui::test]
fn drawn_panes_and_dividers_stay_in_window_coordinates(cx: &mut sprite_ui::TestAppContext) {
    for tabs in [1, 2] {
        for orientation in [Orientation::Horizontal, Orientation::Vertical] {
            let (workspace, cx) = test_workspace(cx);
            workspace.update_in(cx, |workspace, window, cx| {
                if tabs == 2 {
                    workspace.open_tab(window, cx);
                }
                workspace.split(orientation, window, cx);
            });
            cx.simulate_resize(sprite_ui::size(px(1000.0), px(700.0)));
            draw_workspace(cx);
            let published = publications(&workspace, cx);
            for size in [
                sprite_ui::size(px(1000.0), px(700.0)),
                sprite_ui::size(px(840.0), px(560.0)),
            ] {
                cx.simulate_resize(size);
                draw_workspace(cx);
                let bounds = cx.debug_bounds("workspace-panes").unwrap();
                let strip = if tabs == 2 { TAB_STRIP_HEIGHT } else { 0.0 };
                assert_eq!(bounds.origin.y, px(strip));
                assert_eq!(bounds.bottom(), size.height);
                let placements = workspace.read_with(cx, |workspace, _| {
                    workspace
                        .placements
                        .iter()
                        .map(|(pane, x, y, width, height, _)| (*pane, *x, *y, *width, *height))
                        .collect::<Vec<_>>()
                });
                for (pane, x, y, width, height) in placements {
                    let selector = match pane.0 {
                        0 => "workspace-pane-0",
                        1 => "workspace-pane-1",
                        2 => "workspace-pane-2",
                        _ => panic!("unexpected test pane"),
                    };
                    assert_eq!(
                        cx.debug_bounds(selector).unwrap(),
                        sprite_ui::Bounds {
                            origin: sprite_ui::point(px(x), px(y + strip)),
                            size: sprite_ui::size(px(width), px(height)),
                        }
                    );
                }
                workspace.read_with(cx, |workspace, _| {
                    for (_, x, y, width, height, _) in &workspace.placements {
                        assert!(*x + *width <= f32::from(size.width));
                        assert!(*y + *height <= f32::from(size.height) - strip);
                    }
                });
            }
            let placed = workspace.read_with(cx, |workspace, _| workspace.dividers[0].0);
            let start = match orientation {
                Orientation::Horizontal => sprite_ui::point(
                    px(placed.boundary - 0.5),
                    px(placed.across + placed.span * 0.5),
                ),
                Orientation::Vertical => sprite_ui::point(
                    px(placed.across + placed.span * 0.5),
                    px(placed.boundary - 0.5),
                ),
            };
            cx.simulate_mouse_down(
                start,
                sprite_ui::MouseButton::Left,
                sprite_ui::Modifiers::default(),
            );
            workspace.read_with(cx, |workspace, _| {
                assert!(workspace.mode.divider_drag().is_some())
            });
            draw_workspace(cx);
            cx.simulate_mouse_move(
                start,
                Some(sprite_ui::MouseButton::Left),
                sprite_ui::Modifiers::default(),
            );
            workspace.read_with(cx, |workspace, _| {
                assert!((workspace.dividers[0].0.boundary - placed.boundary).abs() < 0.01)
            });
            let end = match orientation {
                Orientation::Horizontal => start + sprite_ui::point(px(40.0), px(0.0)),
                Orientation::Vertical => start + sprite_ui::point(px(0.0), px(40.0)),
            };
            cx.simulate_mouse_move(
                end,
                Some(sprite_ui::MouseButton::Left),
                sprite_ui::Modifiers::default(),
            );
            cx.simulate_mouse_up(
                end,
                sprite_ui::MouseButton::Left,
                sprite_ui::Modifiers::default(),
            );
            draw_workspace(cx);
            workspace.read_with(cx, |workspace, _| {
                assert!((workspace.dividers[0].0.boundary - placed.boundary - 40.0).abs() < 0.01);
                assert!(matches!(workspace.mode, Mode::Idle));
            });
            assert_eq!(publications(&workspace, cx), published + 1);
        }
    }
}

struct CountedPane {
    focus: FocusHandle,
    allocations: Vec<Size<Pixels>>,
}
impl Focusable for CountedPane {
    fn focus_handle(&self, _: &sprite_ui::App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Render for CountedPane {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
impl sprite_ui::EventEmitter<sprite_pane::TitleChanged> for CountedPane {}
impl sprite_pane::Pane for CountedPane {
    type Request = SurfaceRequest;
    fn title(&self) -> Option<SharedString> {
        None
    }
    fn set_allocated(&mut self, size: Size<Pixels>) {
        self.allocations.push(size);
    }
    fn begin_shutdown(&mut self) -> Option<Box<dyn FnOnce() + Send>> {
        None
    }
}

fn reconciliation_counts(cx: &mut sprite_ui::TestAppContext) -> Vec<(usize, usize, usize)> {
    let mut results = Vec::new();
    for count in [4, 8, 16] {
        let (workspace, cx) = test_workspace(cx);
        let mut entities = Vec::new();
        workspace.update(cx, |workspace, cx| {
            let mut make = |_, _| {
                let pane = cx.new(|cx| CountedPane {
                    focus: cx.focus_handle(),
                    allocations: Vec::new(),
                });
                entities.push(pane.clone());
                Rc::new(pane) as Rc<dyn PaneHandle<Request = SurfaceRequest>>
            };
            workspace.tabs = Tabs::new(&mut make);
            for _ in 1..count {
                workspace.tabs.split(Orientation::Horizontal, &mut make);
            }
            workspace.tabs.open(&mut make);
            for _ in 1..count {
                workspace.tabs.split(Orientation::Vertical, &mut make);
            }
            workspace.refresh_layout(cx);
        });
        let subscriptions = TITLE_SUBSCRIPTIONS.with(|work| work.get());
        let order = workspace.read_with(cx, |workspace, _| {
            workspace.placements.iter().map(|p| p.0).collect::<Vec<_>>()
        });
        TITLE_MEMBERSHIP_WORK.with(|work| work.set(0));
        PLACEMENT_MATCH_WORK.with(|work| work.set(0));
        workspace.update(cx, |workspace, cx| workspace.refresh_layout(cx));
        let title_work = TITLE_MEMBERSHIP_WORK.with(|work| work.get());
        let placement_work = PLACEMENT_MATCH_WORK.with(|work| work.get());
        eprintln!(
            "panes per tab={count}, title membership work={title_work}, placement match work={placement_work}"
        );
        results.push((count, title_work, placement_work));
        assert_eq!(TITLE_SUBSCRIPTIONS.with(|work| work.get()), subscriptions);
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.pane_titles.len(), count * 2);
            assert_eq!(
                workspace.placements.iter().map(|p| p.0).collect::<Vec<_>>(),
                order
            );
        });
        for (index, entity) in entities.iter().enumerate() {
            entity.read_with(cx, |pane, _| {
                assert_eq!(pane.allocations.len(), usize::from(index >= count))
            });
        }
        entities[0].update(cx, |_, cx| {
            cx.emit(sprite_pane::TitleChanged(Some("background".into())))
        });
        cx.run_until_parked();
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(
                workspace.pane_titles[&entities[0].entity_id()]
                    .title
                    .as_ref()
                    .map(|title| title.as_ref()),
                Some("background")
            );
        });
        workspace.update(cx, |workspace, cx| {
            workspace.viewport.width += px(100.0);
            workspace.refresh_layout(cx);
        });
        for entity in entities.iter().skip(count) {
            entity.read_with(cx, |pane, _| assert_eq!(pane.allocations.len(), 2));
        }
        let removed = entities.last().unwrap().entity_id();
        workspace.update(cx, |workspace, cx| {
            workspace.tabs.close_focused_pane();
            workspace.refresh_layout(cx);
            assert!(!workspace.pane_titles.contains_key(&removed));
            assert_eq!(workspace.pane_titles.len(), count * 2 - 1);
        });
        assert_eq!(TITLE_SUBSCRIPTIONS.with(|work| work.get()), subscriptions);
    }
    results
}

#[sprite_ui::test]
fn title_membership_reconciliation_scales_linearly(cx: &mut sprite_ui::TestAppContext) {
    let results = reconciliation_counts(cx);
    assert!(
        results
            .iter()
            .all(|(panes, titles, _)| *titles <= 4 * panes),
        "{results:?}"
    );
}

#[sprite_ui::test]
fn placement_matching_scales_linearly(cx: &mut sprite_ui::TestAppContext) {
    let results = reconciliation_counts(cx);
    assert!(
        results
            .iter()
            .all(|(panes, _, placements)| *placements <= 2 * panes),
        "{results:?}"
    );
}

/// A workspace in which every pane draws one Kitty image through two Unicode
/// placeholder cells, row 0 columns 0 and 1, and then waits.
fn image_workspace(
    cx: &mut sprite_ui::TestAppContext,
) -> (
    sprite_ui::Entity<super::Workspace>,
    &mut sprite_ui::VisualTestContext,
) {
    // A 1x1 RGBA image as a virtual placement two cells wide. Then its two
    // placeholder cells: U+10EEEE followed by the row and column diacritics
    // (U+0305 is 0, U+030D is 1), in the foreground colour that names
    // image 1.
    #[cfg(not(windows))]
    let command = {
        let emit = "\\033_Ga=T,U=1,f=32,s=1,v=1,i=1,c=2,r=1,q=2;/////w==\\033\\\\\\033[38;2;0;0;1m\\364\\216\\273\\256\\314\\205\\314\\205\\364\\216\\273\\256\\314\\205\\314\\215\\033[39m";
        crate::test_event_pressure::child_command(&["--emit", emit, "--sleep", "30"])
    };
    // The console host built into Windows drops the image, so the test puts
    // it in the terminal itself once the child has answered a line.
    #[cfg(windows)]
    let command = crate::test_event_pressure::child_command(&[
        "--noecho",
        "--wait-line",
        "--emit",
        "READY",
        "--sleep",
        "30",
    ]);
    cx.add_window_view(|window, cx| {
        let settings = crate::config::Settings::default();
        super::Workspace::new(Some(command), settings, None, window, cx)
    })
}

/// Placeholder tiles land on the cells the frame after a display-scale
/// change paints. In a 1000x700 window split once, each pane's grid sits
/// (699 - 42 rows of 16) / 2 = 13.5 logical pixels down. That is a whole
/// device pixel at 2x but not at 1x, where layout rounds it to 14. The
/// window moves to a 1x display, and GPUI draws once, as it does when macOS
/// reports the change. The pane without Pane Focus gets no blink to repaint
/// it, so that one frame is what stays on screen.
#[sprite_ui::test]
fn placeholder_tiles_land_on_this_frames_cells_after_a_scale_change(
    cx: &mut sprite_ui::TestAppContext,
) {
    let (workspace, cx) = image_workspace(cx);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.split(Orientation::Horizontal, window, cx)
    });
    cx.simulate_resize(sprite_ui::size(px(1000.0), px(700.0)));
    draw_workspace(cx);
    let (focused, panes) = workspace.read_with(cx, |workspace, _| {
        (
            workspace
                .tabs
                .active()
                .and_then(|tree| tree.focus())
                .unwrap(),
            workspace
                .tabs
                .all_panes()
                .into_iter()
                .map(|(_, pane, _)| pane)
                .collect::<Vec<_>>(),
        )
    });
    let unfocused = panes.into_iter().find(|pane| *pane != focused).unwrap();
    let view = terminal_view(&workspace, unfocused, cx);
    // The console host erases every row when it starts and when it is resized,
    // which would take the placeholders with it. The child's answer to a line
    // sent after both comes behind them.
    #[cfg(windows)]
    {
        view.update(cx, |view, _| view.send_line_for_test());
        wait_for_text(&view, "READY", cx);
    }
    #[cfg(windows)]
    view.update(cx, |view, _| {
        view.inject_test_vt_output(
            b"\x1b[2J\x1b[H\x1b_Ga=T,U=1,f=32,s=1,v=1,i=1,c=2,r=1,q=2;/////w==\x1b\\\x1b[38;2;0;0;1m\xf4\x8e\xbb\xae\xcc\x85\xcc\x85\xf4\x8e\xbb\xae\xcc\x85\xcc\x8d\x1b[39m",
        );
    });
    let executor = cx.executor();
    executor.allow_parking();
    executor.block_test(crate::test_blocking_wait::condition(
        &view,
        cx,
        |view, _| {
            view.bundle_for_test().is_some_and(|bundle| {
                bundle.graphics.as_ref().is_some_and(|frame| {
                    frame
                        .placements
                        .iter()
                        .any(|placement| placement.image == 1 && placement.is_virtual)
                }) && bundle.render.rows.iter().any(|row| {
                    row.cells
                        .iter()
                        .any(|cell| cell.text.starts_with('\u{10eeee}'))
                })
            })
        },
    ));
    draw_workspace(cx);
    assert!(
        !view
            .read_with(cx, |view, _| view.painted_tiles_for_test())
            .is_empty(),
        "the unfocused pane painted no placeholder tiles"
    );
    let at_two = view
        .read_with(cx, |view, _| view.content_origin_for_test())
        .unwrap();
    assert_eq!(
        f32::from(at_two.y).fract(),
        0.5,
        "the layout no longer puts the grid's corner on a half pixel at 2x: {at_two:?}"
    );

    // The scale change draws its own frame; the test draws none.
    cx.simulate_scale_factor(1.0);
    let (at_one, painted, cells) = view.read_with(cx, |view, _| {
        let painted = view.painted_tiles_for_test();
        let cells = painted
            .iter()
            .map(|(column, row, _)| view.cell_bounds_for_test(*column, *row, 1.0))
            .collect::<Vec<_>>();
        (view.content_origin_for_test(), painted, cells)
    });
    let at_one = at_one.unwrap();
    assert_eq!(
        f32::from(at_one.y).fract(),
        0.0,
        "no frame was drawn at 1x: the grid's corner is still {at_one:?}"
    );
    assert!(
        painted
            .iter()
            .any(|(column, row, _)| (*column, *row) == (0, 0)),
        "the tile at the grid's corner was painted: {painted:?}"
    );
    let close =
        |a: sprite_ui::Pixels, b: sprite_ui::Pixels| (f32::from(a) - f32::from(b)).abs() < 1e-3;
    for ((column, row, tile), cell) in painted.iter().zip(cells) {
        let cell = cell.unwrap();
        assert!(
            close(tile.origin.x, cell.origin.x)
                && close(tile.origin.y, cell.origin.y)
                && close(tile.size.width, cell.size.width)
                && close(tile.size.height, cell.size.height),
            "tile ({column}, {row}) painted at {tile:?}, but this frame's cell is {cell:?}"
        );
    }
}

#[sprite_ui::test]
fn the_window_releases_pictures_let_go_before_it_draws(cx: &mut sprite_ui::TestAppContext) {
    let (_workspace, cx) = test_workspace(cx);
    draw_workspace(cx);
    drop(crate::picture::Picture::new(image::RgbaImage::new(1, 1)).expect("1x1 picture allocates"));
    assert_eq!(crate::picture::queued(), 1);
    draw_workspace(cx);
    assert_eq!(crate::picture::queued(), 0);
}
