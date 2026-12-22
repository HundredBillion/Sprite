//! Turning the newest snapshot into a frame: the images, the cursor's blink, and
//! the element tree the whole pane paints. A child of `terminal_view` because
//! drawing reads nearly every field the view holds, from the bundle to the
//! textures to the grid's corner.

use super::input::{
    Drag, LinkClickBehavior, application_shortcut, dropped_paths_text, link_click_behavior,
};
use super::surfaces::{Body, SurfaceLayers};
use super::*;

use sprite_ui::prelude::*;

use sprite_term::{
    CellPosition, KeyAction, MouseAction, SnapshotBundle, TerminalCommand, WheelEvent,
};
use sprite_ui::{
    Context, DispatchPhase, ElementInputHandler, ExternalPaths, InteractiveElement, KeyDownEvent,
    KeyUpEvent, ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, ScrollDelta, ScrollWheelEvent, SharedString, Window, canvas, div, px, rgb,
};

use crate::grid::{PositionedCell, prepare_rows};
use crate::grid_paint::{FixedGridPlacement, GridPaint, GridPlacements, PlaceholderGridTile, pack};
use crate::input::gpui_key_event;
use crate::tokens::TokenRegistry;

const STATUS: u32 = 0xf0a0a0;

impl TerminalView {
    /// One beat of the window's clock.
    ///
    /// Every pane refreshes its title on every beat — a program that starts
    /// without output gives no other sign — but only the pane with Pane Focus
    /// blinks, so a window of many panes repaints one of them, not all. A pane
    /// without Pane Focus, or with nothing blinking, holds its cursor visible,
    /// so neither losing focus nor a program stopping the blink can leave the
    /// cursor hidden.
    pub(super) fn clock_tick(&mut self, cx: &mut Context<Self>) {
        // Checked here as well as when rendering: a pane nothing has changed
        // keeps its last drawing and is not rendered, however long its
        // Surface's owner has been gone.
        if self
            .surfaces
            .iter()
            .any(|surface| surface.connection().is_dead())
            || self.has_invalid_owned_surface()
        {
            let view = cx.entity().downgrade();
            let window = self.surface_window;
            // Background panes also need cleanup, even when they never render.
            sprite_ui::App::defer(cx, move |cx| {
                window
                    .update(cx, |_, window, cx| {
                        view.update(cx, |view, cx| {
                            view.close_dead_surfaces(window, cx);
                            view.close_invalid_owned_surfaces(window, cx);
                        })
                        .ok();
                    })
                    .ok();
            });
        }
        self.refresh_display_title(cx);
        let terminal_blinks = self
            .bundle
            .as_ref()
            .is_some_and(|bundle| bundle.render.cursor.blinking && bundle.render.cursor.visible);
        // A grid Surface draws its cursor from this same phase, and a fill
        // grid hides the terminal behind it, so a grid asking for a blink is
        // reason enough for the pane to keep one.
        let grid_blinks = self.surfaces.iter().any(|surface| match &surface.body {
            Body::Grid { grid, .. } => grid.cursor_blinks(),
            Body::Elements { .. } | Body::List { .. } => false,
        });
        if !(self.pane_focused() && (terminal_blinks || grid_blinks)) {
            if !self.blink_on {
                self.blink_on = true;
                cx.notify();
            }
            return;
        }
        self.blink_on = !self.blink_on;
        cx.notify();
    }

    /// Collects live fixed Kitty placements and virtual placeholder tiles as
    /// [`GridPlacements`] backed by generational [`sprite_ui::TextureId`]s so
    /// [`GridPaint`] submits them alongside the [`sprite_ui::RetainedGrid`] in
    /// a single `window.paint_retained_grid` call.
    pub(super) fn grid_placements(
        &self,
        rows: &[std::sync::Arc<Vec<PositionedCell>>],
        cell_width: Pixels,
        cell_height: Pixels,
    ) -> GridPlacements {
        let mut placements = GridPlacements {
            #[cfg(test)]
            painted_tiles: Some(std::rc::Rc::clone(&self.painted_tiles)),
            ..GridPlacements::default()
        };
        let Some(frame) = self.bundle.as_ref().and_then(|b| b.graphics.as_ref()) else {
            return placements;
        };

        for placement in &frame.placements {
            if placement.is_virtual
                || !placement.visible
                || placement.source.width == 0
                || placement.source.height == 0
            {
                continue;
            }
            let Some(image) = frame.image(placement.image) else {
                continue;
            };
            let Some(texture) = self.textures.texture_id(image.id, image.generation) else {
                // No texture means the image was refused — too large, or its
                // pixels disagreed with its size. The rest of the pane still
                // draws.
                continue;
            };
            placements.fixed.push(FixedGridPlacement {
                texture,
                placement: *placement,
                image_width: image.width,
                image_height: image.height,
            });
        }
        for cell in super::placeholder::image_cells(rows, &frame.placements) {
            let placement = cell.placement;
            if cell.image_column >= placement.columns || cell.image_row >= placement.rows {
                continue;
            }
            let Some(image) = frame.image(placement.image) else {
                continue;
            };
            let Some(texture) = self.textures.texture_id(image.id, image.generation) else {
                continue;
            };
            let Some(fit) = super::placeholder::fit_image(
                image.width,
                image.height,
                placement.columns as f32 * f32::from(cell_width),
                placement.rows as f32 * f32::from(cell_height),
            ) else {
                continue;
            };
            placements.tiles.push(PlaceholderGridTile {
                texture,
                column: cell.column,
                row: cell.row,
                image_column: cell.image_column,
                image_row: cell.image_row,
                fit_left: fit.left,
                fit_top: fit.top,
                fit_width: fit.width,
                fit_height: fit.height,
            });
        }
        placements
    }

    /// Builds textures for the images this generation shows, and lets go of the
    /// rest.
    ///
    /// Driven by the snapshot rather than by drawing, so a still image is
    /// converted once when it arrives instead of once per frame.
    pub(super) fn refresh_textures(&mut self, bundle: &SnapshotBundle) {
        if let Some(warning) = self.texture_warning.take()
            && self.status.as_ref() == Some(&warning)
        {
            self.status = None;
        }
        let Some(frame) = bundle.graphics.as_ref() else {
            // Nothing shown: hold nothing. A pane that displayed images an hour
            // ago should not still be paying for them.
            self.textures.clear();
            return;
        };
        let refused = self.textures.refresh(&frame.images);
        if !refused.is_empty() {
            // Said out loud rather than left as a blank space where a picture
            // should be: a person seeing nothing cannot tell a refused image
            // from one the program never sent.
            let names = refused
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let warning: SharedString = format!(
                "image {names} not shown: invalid pixels or insufficient texture budget \
                 (graphics.texture_bytes)"
            )
            .into();
            self.texture_warning = Some(warning.clone());
            self.status = Some(warning);
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Every terminal pane rendered on this thread, in order, for tests that
    /// check which panes a frame redrew.
    pub(crate) static RENDERED: std::cell::RefCell<Vec<sprite_ui::EntityId>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        RENDERED.with(|rendered| rendered.borrow_mut().push(cx.entity_id()));
        // Terminal activity renders this pane, so ownership is rechecked
        // without an idle timer; a pane left untouched is rechecked on the
        // window's clock (`clock_tick`), because a frame reuses its drawing.
        self.close_invalid_owned_surfaces(window, cx);
        self.synchronise_size(window);

        #[cfg(any(test, feature = "startup-benchmark"))]
        let paint_probe =
            crate::startup_benchmark::capture(cx.entity_id(), self.bundle.as_deref(), cx);
        let snapshot = self.bundle.as_ref().map(|bundle| bundle.render.as_ref());
        let rows = prepare_rows(&mut self.layout_cache, snapshot, self.hovered_link);
        let metrics = self.terminal_grid_metrics();
        let surface_metrics = self.grid_metrics();
        let (default_fg, default_bg) = metrics.defaults;
        let cell_width = metrics.cells.width();
        let cell_height = metrics.cells.height();
        // Composition follows the terminal position even while GridPaint hides the cursor.
        let cursor = self.bundle.as_ref().map(|bundle| bundle.render.cursor);
        let status = self.status.clone();
        let preedit = self.preedit.clone();
        // The terminal draws its own composition only when the terminal holds
        // the keyboard: a focused Surface either draws its own (a grid) or
        // must show nothing until the commit (an element), so showing it here
        // too would either duplicate it or show it where it does not belong.
        let terminal_preedit = preedit
            .clone()
            .filter(|_| self.focused_surface(window).is_none());
        let focus_for_input = self.focus.clone();
        let entity_for_input = cx.entity();
        let entity_for_drag_move = cx.entity();
        let entity_for_drag_up = cx.entity();
        let entity_for_hover = cx.entity();
        let entity_for_bounds = cx.entity();
        // Where the grid sits inside the pane, and how much of it it covers.
        // Both are needed here: the padding is what separates the two, and the
        // extent is what clips a glyph wider than its cell to the grid rather
        // than letting it run out into the padding.
        let origin = self.origin;
        let extent = self.size.map(|size| {
            sprite_ui::size(
                px(f32::from(size.cols()) * f32::from(cell_width)),
                px(f32::from(size.rows()) * f32::from(cell_height)),
            )
        });

        #[cfg(test)]
        self.painted_tiles.borrow_mut().clear();
        let placements = self.grid_placements(&rows, cell_width, cell_height);
        let (grid, _) = GridPaint::prepare(
            snapshot,
            rows,
            &metrics,
            false,
            &self.shape_cache,
            &self.row_paints,
        );
        let grid = grid.with_placements(placements);

        // With nothing hosted, the frame must cost what it cost before
        // Surfaces existed: no registry clone, no layer construction.
        let allocated = self.allocated.unwrap_or_else(|| window.viewport_size());
        let layers = if self.surfaces.is_empty() {
            SurfaceLayers::default()
        } else {
            let registry = cx.global::<TokenRegistry>().clone();
            let highlights = cx
                .global::<crate::config::ActiveSettings>()
                .0
                .highlights
                .clone();
            let focused = window.focused(cx);
            self.surface_layers(
                allocated,
                &registry,
                &surface_metrics,
                &highlights,
                focused.as_ref(),
                preedit.as_deref(),
                cx,
            )
        };

        // Everything the terminal draws lives inside the grid box, which is
        // inset from the pane by the padding. Row and cell offsets are
        // measured from its corner, so nothing below here knows the padding
        // exists.
        let grid_box = div()
            .absolute()
            .left(origin.x)
            .top(origin.y)
            .map(|element| match extent {
                Some(extent) => element.w(extent.width).h(extent.height),
                None => element.size_full(),
            })
            .overflow_hidden()
            .child(grid)
            // Composition is drawn at the cursor and nowhere else. It is
            // view state: the terminal has not been told anything about
            // it.
            .children(terminal_preedit.map(|text| {
                div()
                    .debug_selector(|| "review-preedit".into())
                    .absolute()
                    .top(px(
                        f32::from(cursor.map_or(0, |c| c.row)) * f32::from(cell_height)
                    ))
                    .left(px(
                        f32::from(cursor.map_or(0, |c| c.column)) * f32::from(cell_width)
                    ))
                    .h(cell_height)
                    .bg(rgb(pack(default_fg)))
                    .text_color(rgb(pack(default_bg)))
                    .underline()
                    .child(SharedString::from(text))
            }))
            // Installs the input handler during paint, which is the only
            // point GPUI accepts one. `canvas` exists to reach paint
            // from a `div`, and it sits inside the grid box so the
            // bounds it reports are the grid's own — which is where an
            // input method should place its window, and what mouse
            // positions are measured against.
            .child(canvas(
                move |bounds, _window, cx| {
                    entity_for_bounds.update(cx, |view, _cx| {
                        view.content_origin = Some(bounds.origin);
                    });
                },
                move |bounds, (), window, cx| {
                    #[cfg(any(test, feature = "startup-benchmark"))]
                    crate::startup_benchmark::painted(paint_probe, window, cx);
                    window.handle_input(
                        &focus_for_input,
                        ElementInputHandler::new(bounds, entity_for_input),
                        cx,
                    );
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        entity_for_drag_move.update(cx, |view, cx| {
                            if view.drag.is_none() {
                                return;
                            }
                            if event.pressed_button == Some(MouseButton::Left) {
                                view.drag_to(event.position, window, cx);
                            } else {
                                view.drag = None;
                                view.stop_edge_scroll();
                            }
                            cx.stop_propagation();
                        });
                    });
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                        if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                            return;
                        }
                        entity_for_drag_up.update(cx, |view, cx| {
                            let Some(drag) = view.drag.take() else {
                                return;
                            };
                            view.stop_edge_scroll();
                            if let Some(cell) = view.cell_under(event.position) {
                                let open_link = view.link_click.release(cell)
                                    && link_click_behavior(event.modifiers)
                                        == LinkClickBehavior::Plain;
                                if !drag.moved && open_link {
                                    view.request_link_click(cell);
                                }
                            } else {
                                view.link_click.cancel();
                            }
                            cx.stop_propagation();
                        });
                    });
                },
            ))
            .children(status.map(|status| {
                div()
                    .debug_selector(|| "terminal-status".into())
                    .absolute()
                    .bottom(px(0.0))
                    .left(px(0.0))
                    .text_color(rgb(STATUS))
                    .child(status)
            }));

        let pane = sprite_ui::StatefulInteractiveElement::on_hover(
            div().id("terminal-link-hover"),
            move |hovered, _, cx| {
                if !*hovered {
                    entity_for_hover.update(cx, |view, cx| {
                        view.hovered_cell = None;
                        view.hovered_link = None;
                        cx.notify();
                    });
                }
            },
        );

        pane.relative()
            .size_full()
            // The terminal's own colours, not a constant: a pane whose
            // background is configured — or set by a program — must not show a
            // different colour below its last row than inside it.
            .bg(rgb(pack(default_bg)))
            .text_color(rgb(pack(default_fg)))
            .font_family(metrics.cells.family().clone())
            .text_size(metrics.cells.font_size())
            .line_height(metrics.cells.height())
            .track_focus(&self.focus)
            .on_drop(cx.listener(|view, paths: &ExternalPaths, _window, _cx| {
                let text = dropped_paths_text(paths.paths());
                if !text.is_empty() {
                    view.send(TerminalCommand::Paste(text));
                }
            }))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                // The terminal types only what it holds the keyboard for. A
                // focused Surface lets an ordinary key propagate so the input
                // method can see it, and this handler is below that Surface in
                // the tree: without this gate the child would also be typed
                // what the Surface owns.
                if !view.focus.is_focused(window) {
                    return;
                }

                // Application shortcuts are resolved first and explicitly. Only
                // what they do not claim reaches the terminal, so a binding can
                // never also be typed into the child.
                if let Some(shortcut) = application_shortcut(&event.keystroke) {
                    view.perform(shortcut, cx);
                    cx.stop_propagation();
                    return;
                }

                // While a composition is in progress the input method owns the
                // keyboard. Anything still reaching here belongs to that
                // composition and must not also be typed.
                if view.preedit.is_some() {
                    return;
                }

                let action = if event.is_held {
                    KeyAction::Repeat
                } else {
                    KeyAction::Press
                };
                let key = gpui_key_event(&event.keystroke, action);
                // The keystroke returns the Pane to live output, so a partial
                // row left over from an earlier gesture no longer means
                // anything.
                view.scroll.reset();
                view.send(TerminalCommand::Key(key));
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, _window, _cx| {
                    view.stop_edge_scroll();
                    view.link_click.cancel();
                    let Some(cell) = view.cell_under(event.position) else {
                        return;
                    };
                    let behavior = link_click_behavior(event.modifiers);
                    // Modified clicks open links immediately; a plain click
                    // waits until release so a drag remains a text selection.
                    if behavior == LinkClickBehavior::Modified {
                        view.link_click.press(cell, behavior);
                        view.request_link_click(cell);
                        return;
                    }
                    if view.route_mouse(
                        cell,
                        MouseAction::Press,
                        Some(event.button),
                        event.modifiers,
                    ) {
                        // A reporting program can open its own links, so only local clicks arm Sprite.
                        view.link_click.press(cell, behavior);
                        // The press drops whatever was selected and pins where
                        // a drag would start from to the content under it, so
                        // output that scrolls before the drag cannot move the
                        // start. It selects nothing itself — see `Drag::moved`.
                        // A refused press leaves the worker's previous anchor intact.
                        view.drag = view
                            .submit(TerminalCommand::BeginSelection { anchor: cell })
                            .then_some(Drag {
                                anchor: cell,
                                moved: false,
                            });
                    }
                }),
            )
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, window, cx| {
                if event.pressed_button.is_none() {
                    view.stop_edge_scroll();
                    let cell = view.cell_under(event.position);
                    if view.hovered_cell != cell {
                        view.hovered_cell = cell;
                        let remains_on_link = cell.is_some_and(|cell| {
                            view.hovered_link.is_some_and(|(generation, span)| {
                                view.bundle.as_ref().is_some_and(|bundle| {
                                    bundle.generation == generation && span.contains(cell)
                                })
                            })
                        });
                        // The pane is a cached view: un-drawing the link takes
                        // a notify of its own, or the underline stays until the
                        // pane next changes.
                        if !remains_on_link && view.hovered_link.take().is_some() {
                            cx.notify();
                        }
                        if !remains_on_link && let Some(cell) = cell {
                            view.request_hover_link(cell);
                        }
                    }
                    if let Some(cell) = cell {
                        view.route_mouse(cell, MouseAction::Motion, None, event.modifiers);
                    }
                    return;
                }
                if view.link_click.is_modified() {
                    view.stop_edge_scroll();
                    return;
                }
                let Some(cell) = view.cell_under(event.position) else {
                    view.stop_edge_scroll();
                    view.link_click.cancel();
                    return;
                };
                view.link_click.moved_to(cell);
                if view.drag.is_none() {
                    view.stop_edge_scroll();
                    view.route_mouse(
                        cell,
                        MouseAction::Motion,
                        event.pressed_button,
                        event.modifiers,
                    );
                    return;
                };
                view.drag_to(event.position, window, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, event: &MouseUpEvent, _window, _cx| {
                    view.stop_edge_scroll();
                    if view.link_click.is_modified() {
                        view.link_click.cancel();
                        return;
                    }
                    let Some(cell) = view.cell_under(event.position) else {
                        view.link_click.cancel();
                        return;
                    };
                    let open_link = view.link_click.release(cell)
                        && link_click_behavior(event.modifiers) == LinkClickBehavior::Plain;
                    if let Some(drag) = view.drag.take() {
                        if !drag.moved && open_link {
                            view.request_link_click(cell);
                        }
                    } else {
                        view.route_mouse(
                            cell,
                            MouseAction::Release,
                            Some(event.button),
                            event.modifiers,
                        );
                        if open_link {
                            view.request_link_click(cell);
                        }
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|view, event: &MouseDownEvent, _window, _cx| {
                    if let Some(cell) = view.cell_under(event.position) {
                        view.route_mouse(
                            cell,
                            MouseAction::Press,
                            Some(event.button),
                            event.modifiers,
                        );
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|view, event: &MouseUpEvent, _window, _cx| {
                    if let Some(cell) = view.cell_under(event.position) {
                        view.route_mouse(
                            cell,
                            MouseAction::Release,
                            Some(event.button),
                            event.modifiers,
                        );
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &MouseDownEvent, _window, _cx| {
                    if let Some(cell) = view.cell_under(event.position) {
                        view.route_mouse(
                            cell,
                            MouseAction::Press,
                            Some(event.button),
                            event.modifiers,
                        );
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|view, event: &MouseUpEvent, _window, _cx| {
                    if let Some(cell) = view.cell_under(event.position) {
                        view.route_mouse(
                            cell,
                            MouseAction::Release,
                            Some(event.button),
                            event.modifiers,
                        );
                    }
                }),
            )
            .on_scroll_wheel(cx.listener(|view, event: &ScrollWheelEvent, _window, _cx| {
                // A wheel notch reports in lines; a trackpad reports in pixels.
                // Both become whole terminal rows through the same accumulator.
                let pixels = match event.delta {
                    ScrollDelta::Pixels(delta) => f32::from(delta.y),
                    ScrollDelta::Lines(delta) => delta.y * f32::from(view.metrics.height()),
                };
                let rows = view.scroll.accumulate(pixels, view.metrics.height());
                if rows == 0 {
                    return;
                }
                // Sent as a wheel turn rather than a viewport move: a
                // full-screen child has no scrollback to move over, and only
                // Terminal Core knows whether this belongs to the child. A
                // position outside the grid still scrolls, at the nearest edge
                // cell, which is what the padding does for a click.
                let position = view
                    .cell_under(event.position)
                    .unwrap_or(CellPosition { row: 0, column: 0 });
                view.send(TerminalCommand::Wheel(WheelEvent {
                    rows,
                    position,
                    shift: event.modifiers.shift,
                    alt: event.modifiers.alt,
                    control: event.modifiers.control,
                }));
            }))
            .on_modifiers_changed(cx.listener(
                |view, _event: &ModifiersChangedEvent, window, cx| {
                    view.update_definition_modifiers(window, cx);
                },
            ))
            .on_key_up(cx.listener(|view, event: &KeyUpEvent, window, _cx| {
                // A release belongs to whoever saw the press: with a Surface
                // focused the child never saw the key-down, so it must not be
                // sent the key-up either.
                if !view.focus.is_focused(window) {
                    return;
                }
                let key = gpui_key_event(&event.keystroke, KeyAction::Release);
                view.send(TerminalCommand::Key(key));
            }))
            // A fill takes the grid box's place; docks and overlays paint
            // above whatever is there.
            .children(layers.fill.is_none().then_some(grid_box))
            .children(layers.fill)
            .children(layers.left)
            .children(layers.right)
            .children(layers.bottom)
            .children(layers.dock_edges)
            .children(layers.footer)
            .children(layers.overlays)
            .children(layers.dock_capture)
    }
}
