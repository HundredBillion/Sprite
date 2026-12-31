use super::*;

impl Workspace {
    pub(super) fn focus_direction(&mut self, direction: Direction, cx: &mut Context<Self>) {
        if self.tabs.focus_direction(direction).is_some() {
            self.refresh_layout(cx);
            cx.notify();
        }
    }
    pub(super) fn switch_tab(&mut self, forwards: bool, cx: &mut Context<Self>) {
        if forwards {
            self.tabs.next_tab();
        } else {
            self.tabs.previous_tab();
        }
        self.refresh_layout(cx);
        cx.notify();
    }
    pub(super) fn focus_tab(&mut self, tab: TabId, cx: &mut Context<Self>) {
        self.mode = Mode::Idle;
        if self.tabs.focus_tab(tab) {
            self.refresh_layout(cx);
            cx.notify();
        }
    }
    /// Changes the text size of every pane in this window.
    ///
    /// Every pane rather than the focused one: a window with one pane in a
    /// different size from its neighbours looks broken. Each pane re-measures
    /// its cell and tells its child the new grid, which is why this resizes
    /// rather than merely redraws.
    pub(super) fn adjust_font(&mut self, delta: f32, cx: &mut Context<Self>) {
        // A keystroke has no complaints channel, so the size is simply held
        // inside the readable range; a file setting goes through the same
        // rule and says so when it had to.
        let wanted = crate::config::FontSize::new(self.font_size().get() + delta);
        self.apply_font_size(wanted, cx);
    }
    /// Back to the configured size, which is what a person means by "reset" —
    /// not back to Sprite's built-in default.
    pub(super) fn reset_font(&mut self, cx: &mut Context<Self>) {
        let configured = self.settings.font.size;
        self.apply_font_size(configured, cx);
    }
    /// Zooms to `size`. A size equal to the file's is no zoom at all, so the
    /// window goes back to following the file.
    pub(super) fn apply_font_size(
        &mut self,
        size: crate::config::FontSize,
        cx: &mut Context<Self>,
    ) {
        let zoom = (size != self.settings.font.size).then_some(size);
        if zoom == self.font_zoom {
            return;
        }
        self.font_zoom = zoom;
        // The size travels the way a reload does: published once, applied by
        // every pane with its own window.
        cx.set_global(crate::config::ActiveSettings(self.active_settings()));
        cx.notify();
    }
    /// The size panes draw at: the zoom while there is one, else the file's.
    pub(super) fn font_size(&self) -> crate::config::FontSize {
        self.font_zoom.unwrap_or(self.settings.font.size)
    }
    /// What this window's panes run with: the file's settings, at the zoomed
    /// size when there is one.
    pub(super) fn active_settings(&self) -> crate::config::Settings {
        let mut settings = self.settings.clone();
        let delta = self.font_size().get() - settings.font.size.get();
        settings.font.size = self.font_size();
        if let Some(font) = &mut settings.surface_font {
            font.size = crate::config::FontSize::new(font.size.get() + delta);
        }
        settings
    }
    pub(super) fn focus_active_pane(&self, window: &mut Window, cx: &Context<Self>) {
        let Some(pane) = self.tabs.active().and_then(|tab| tab.focused()) else {
            return;
        };
        // Hosted Surfaces share the pane's focus subtree and keep their keyboard focus.
        if !pane.focus_handle(cx).contains_focused(window, cx) {
            // Arriving from another pane: back to whatever in this pane held
            // the keyboard last, which may be a Surface rather than the pane.
            window.focus(&pane.keyboard_handle(cx));
        }
    }
    pub(super) fn focus_pane(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        if self.tabs.focus_pane(pane) {
            self.mode = Mode::Idle;
            self.refresh_layout(cx);
            cx.notify();
        }
    }
}
/// The workspace's own bindings, resolved before anything reaches a terminal.
///
/// Deliberately few, and all requiring Ctrl+Shift so they cannot collide with
/// what a child program expects to receive.
///
/// Shift is not always a *flag*. GPUI clears `modifiers.shift` for a key whose
/// character has no case to carry it — `-`, `=`, `0` — and reports the shifted
/// glyph instead, so Ctrl+Shift+Minus arrives as Ctrl with the key `_`. The
/// shift is in the glyph rather than the flag, and a binding that insists on
/// the flag never fires. That cost this checkpoint a live test to find.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WorkspaceAction {
    SplitRight,
    SplitDown,
    ClosePane,
    FontLarger,
    FontSmaller,
    FontReset,
    NewTab,
    CloseTab,
    Quit,
    RenameTab,
    NextTab,
    PreviousTab,
    CycleFocus,
    Focus(Direction),
    Resize(Direction),
}

impl WorkspaceAction {
    /// Whether holding the binding down acts again on every auto-repeat.
    ///
    /// Moving focus, nudging a boundary and stepping the font size are
    /// movements, and a person holds the key to keep them going. Everything
    /// else is one act per press: holding the split key makes one split, and
    /// holding a close key cannot answer the question its own first press
    /// raised. Resetting the size is one act too; repeating it would change
    /// nothing anyway.
    pub(super) fn repeats(self) -> bool {
        matches!(
            self,
            Self::Focus(_) | Self::Resize(_) | Self::FontLarger | Self::FontSmaller
        )
    }
}

pub(super) fn workspace_action(keystroke: &sprite_ui::Keystroke) -> Option<WorkspaceAction> {
    let modifiers = &keystroke.modifiers;
    // Command on macOS and Super on Linux are GPUI's platform modifier. These
    // are direct alternatives to the arrow bindings below, matching the
    // platform-native left/right pane navigation used by Ghostty.
    if !cfg!(target_os = "windows")
        && modifiers.platform
        && !modifiers.control
        && !modifiers.shift
        && !modifiers.alt
        && !modifiers.function
    {
        return match keystroke.key.as_str() {
            "[" => Some(WorkspaceAction::Focus(Direction::Left)),
            "]" => Some(WorkspaceAction::Focus(Direction::Right)),
            "q" if cfg!(target_os = "macos") => Some(WorkspaceAction::Quit),
            "w" if cfg!(target_os = "linux") => Some(WorkspaceAction::Quit),
            _ => None,
        };
    }
    if !modifiers.control || modifiers.platform {
        return None;
    }
    let key = keystroke.key.as_str();
    // Either spelling of shift counts: the flag, or a glyph that only a shifted
    // key produces. Requiring one means Ctrl+Minus still reaches the child,
    // which is what a program that binds it expects.
    if !(modifiers.shift || matches!(key, "_" | "+" | ")")) {
        return None;
    }
    // Alt belongs to the child, with one exception: the arrows move a boundary.
    // Carving out four keystrokes costs the child nothing a program is likely
    // to want, and resizing without a mouse has to be spelled somehow.
    if modifiers.alt {
        return match key {
            "left" => Some(WorkspaceAction::Resize(Direction::Left)),
            "right" => Some(WorkspaceAction::Resize(Direction::Right)),
            "up" => Some(WorkspaceAction::Resize(Direction::Up)),
            "down" => Some(WorkspaceAction::Resize(Direction::Down)),
            _ => None,
        };
    }
    match key {
        "d" => Some(WorkspaceAction::SplitRight),
        "e" => Some(WorkspaceAction::SplitDown),
        "w" => Some(WorkspaceAction::ClosePane),
        // Both spellings, because a keyboard reports the unshifted key on some
        // layouts and the shifted one on others, and a size binding that works
        // on only one machine is not a binding.
        "=" | "+" => Some(WorkspaceAction::FontLarger),
        "-" | "_" => Some(WorkspaceAction::FontSmaller),
        "0" | ")" => Some(WorkspaceAction::FontReset),
        "t" => Some(WorkspaceAction::NewTab),
        "q" => Some(WorkspaceAction::CloseTab),
        "r" => Some(WorkspaceAction::RenameTab),
        "pagedown" => Some(WorkspaceAction::NextTab),
        "pageup" => Some(WorkspaceAction::PreviousTab),
        "space" => Some(WorkspaceAction::CycleFocus),
        "left" => Some(WorkspaceAction::Focus(Direction::Left)),
        "right" => Some(WorkspaceAction::Focus(Direction::Right)),
        "up" => Some(WorkspaceAction::Focus(Direction::Up)),
        "down" => Some(WorkspaceAction::Focus(Direction::Down)),
        _ => None,
    }
}

impl Workspace {
    pub(super) fn key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let action = workspace_action(&event.keystroke);
        if !event.is_held && Self::is_quit_key(&event.keystroke.key) {
            self.quit_key_claimed = action == Some(WorkspaceAction::Quit);
        }
        if action == Some(WorkspaceAction::Quit)
            || (event.is_held && self.quit_key_claimed && Self::is_quit_key(&event.keystroke.key))
        {
            self.quit_key_claimed = true;
            cx.stop_propagation();
            self.quit(event.is_held, window, cx);
            return;
        }
        if self.quit_gesture.visible() {
            self.dismiss_pending_close(cx);
            if event.keystroke.key == "escape" {
                cx.stop_propagation();
                return;
            }
        }
        match &self.mode {
            Mode::Renaming(_) => {
                self.rename_key(&event.keystroke, cx);
                cx.stop_propagation();
                return;
            }
            Mode::DraggingDivider(_) => {
                if action.is_some() {
                    self.end_divider_drag(cx);
                }
            }
            Mode::Idle => {}
        }
        let Some(action) = action else {
            return;
        };
        // Claimed even when ignored below, so a held binding is never typed
        // into the child either.
        cx.stop_propagation();
        if event.is_held && !action.repeats() {
            return;
        }
        match action {
            WorkspaceAction::SplitRight => {
                self.split(Orientation::Horizontal, window, cx);
            }
            WorkspaceAction::SplitDown => {
                self.split(Orientation::Vertical, window, cx);
            }
            WorkspaceAction::ClosePane => self.close_focused_pane(event.is_held, cx),
            WorkspaceAction::FontLarger => self.adjust_font(1.0, cx),
            WorkspaceAction::FontSmaller => self.adjust_font(-1.0, cx),
            WorkspaceAction::FontReset => self.reset_font(cx),
            WorkspaceAction::NewTab => self.open_tab(window, cx),
            WorkspaceAction::CloseTab => self.close_active_tab(event.is_held, cx),
            WorkspaceAction::Quit => self.quit(event.is_held, window, cx),
            WorkspaceAction::RenameTab => self.begin_rename(cx),
            WorkspaceAction::NextTab => self.switch_tab(true, cx),
            WorkspaceAction::PreviousTab => self.switch_tab(false, cx),
            WorkspaceAction::CycleFocus => self.cycle_surface_focus(window, cx),
            WorkspaceAction::Focus(direction) => {
                self.focus_direction(direction, cx);
            }
            WorkspaceAction::Resize(direction) => {
                self.nudge_divider(direction, window, cx);
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;
    use sprite_ui::Modifiers;

    struct KeyboardPane {
        focus: sprite_ui::FocusHandle,
        keys: Rc<std::cell::RefCell<Vec<String>>>,
        releases: Rc<std::cell::RefCell<Vec<String>>>,
    }

    impl sprite_ui::Focusable for KeyboardPane {
        fn focus_handle(&self, _: &sprite_ui::App) -> sprite_ui::FocusHandle {
            self.focus.clone()
        }
    }
    impl sprite_ui::Render for KeyboardPane {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .track_focus(&self.focus)
                .on_key_down(cx.listener(|pane, event: &KeyDownEvent, _, _| {
                    pane.keys.borrow_mut().push(event.keystroke.key.clone());
                }))
                .on_key_up(cx.listener(|pane, event: &sprite_ui::KeyUpEvent, _, _| {
                    pane.releases.borrow_mut().push(event.keystroke.key.clone());
                }))
        }
    }
    impl sprite_ui::EventEmitter<sprite_pane::TitleChanged> for KeyboardPane {}
    impl sprite_pane::Pane for KeyboardPane {
        type Request = SurfaceRequest;
        fn title(&self) -> Option<SharedString> {
            None
        }
        fn set_allocated(&mut self, _: Size<Pixels>) {}
        fn begin_shutdown(&mut self) -> Option<Box<dyn FnOnce() + Send>> {
            None
        }
    }

    /// One auto-repeat of a key that is still held down.
    fn hold(cx: &mut sprite_ui::VisualTestContext, keystroke: sprite_ui::Keystroke) {
        cx.simulate_event(KeyDownEvent {
            keystroke,
            is_held: true,
        });
    }

    #[sprite_ui::test]
    fn surface_font_zoom_uses_the_same_delta_and_reset_restores_both(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        let (workspace, cx) = test_workspace(cx);
        workspace.update(cx, |workspace, cx| {
            workspace.settings.font.size = crate::config::FontSize::new(12.0);
            workspace.settings.surface_font = Some(crate::config::Font {
                size: crate::config::FontSize::new(20.0),
                ..Default::default()
            });
            workspace.adjust_font(3.0, cx);
            let active = workspace.active_settings();
            assert_eq!(active.font.size, 15.0);
            assert_eq!(active.effective_surface_font().size, 23.0);
            assert_eq!(workspace.settings.effective_surface_font().size, 20.0);
            workspace.reset_font(cx);
            let active = workspace.active_settings();
            assert_eq!(active.font.size, 12.0);
            assert_eq!(active.effective_surface_font().size, 20.0);
            workspace.settings.surface_font = None;
            workspace.adjust_font(2.0, cx);
            let active = workspace.active_settings();
            assert_eq!(active.effective_surface_font(), &active.font);
        });
    }

    /// Closing a pane or a tab whose program is still running closes it at
    /// once. Sprite asks nothing first; the program is ended by the usual
    /// bounded cleanup.
    #[sprite_ui::test]
    fn closing_a_busy_pane_or_tab_closes_it_at_once(cx: &mut sprite_ui::TestAppContext) {
        let (workspace, cx) = test_workspace(cx);
        busy_panes(&workspace, cx);
        cx.simulate_keystrokes("ctrl-shift-w");
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.tabs.active().unwrap().len(), 1, "the pane closed");
        });
        workspace.update(cx, |workspace, cx| {
            workspace.tabs.open(&mut |_, _| {
                Rc::new(cx.new(|cx| BusyPane {
                    focus: cx.focus_handle(),
                })) as Rc<dyn PaneHandle<Request = SurfaceRequest>>
            });
            workspace.refresh_layout(cx);
        });
        draw_workspace(cx);
        cx.simulate_keystrokes("ctrl-shift-q");
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.tabs.len(), 1, "the tab closed");
        });
    }

    /// Two panes, the first focused.
    fn busy_panes(workspace: &sprite_ui::Entity<Workspace>, cx: &mut sprite_ui::VisualTestContext) {
        workspace.update(cx, |workspace, cx| {
            let mut make = |_, _| {
                Rc::new(cx.new(|cx| BusyPane {
                    focus: cx.focus_handle(),
                })) as Rc<dyn PaneHandle<Request = SurfaceRequest>>
            };
            workspace.tabs = Tabs::new(&mut make);
            workspace.tabs.split(Orientation::Horizontal, &mut make);
            workspace.tabs.focus_pane(PaneId(0));
            workspace.refresh_layout(cx);
        });
        draw_workspace(cx);
    }

    /// Holding a close key auto-repeats it, and the repeats are the same press:
    /// one pane or one tab closes, however long the key is held.
    #[sprite_ui::test]
    fn holding_a_close_key_closes_once(cx: &mut sprite_ui::TestAppContext) {
        let (workspace, cx) = test_workspace(cx);
        busy_panes(&workspace, cx);
        workspace.update(cx, |workspace, cx| {
            workspace.tabs.split(Orientation::Horizontal, |_, _| {
                Rc::new(cx.new(|cx| BusyPane {
                    focus: cx.focus_handle(),
                })) as Rc<dyn PaneHandle<Request = SurfaceRequest>>
            });
            workspace.refresh_layout(cx);
        });
        draw_workspace(cx);

        cx.simulate_keystrokes("ctrl-shift-w");
        for _ in 0..3 {
            hold(cx, press("w", ctrl_shift()));
        }
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(
                workspace.tabs.active().unwrap().len(),
                2,
                "a held repeat closed another pane"
            );
        });

        // The same for a tab. A second tab keeps the window open when one closes.
        workspace.update(cx, |workspace, cx| {
            workspace.tabs.open(|_, _| {
                Rc::new(cx.new(|cx| BusyPane {
                    focus: cx.focus_handle(),
                })) as Rc<dyn PaneHandle<Request = SurfaceRequest>>
            });
            workspace.tabs.open(|_, _| {
                Rc::new(cx.new(|cx| BusyPane {
                    focus: cx.focus_handle(),
                })) as Rc<dyn PaneHandle<Request = SurfaceRequest>>
            });
            workspace.refresh_layout(cx);
        });
        draw_workspace(cx);
        cx.simulate_keystrokes("ctrl-shift-q");
        for _ in 0..3 {
            hold(cx, press("q", ctrl_shift()));
        }
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.tabs.len(), 2, "a held repeat closed another tab");
        });
    }

    /// Holding the split key makes one split and holding the new-tab key one
    /// tab. Movement is what holding a key is for, so the font keeps growing.
    #[sprite_ui::test]
    fn a_held_binding_acts_once_unless_it_is_movement(cx: &mut sprite_ui::TestAppContext) {
        let (workspace, cx) = test_workspace(cx);
        draw_workspace(cx);
        cx.simulate_keystrokes("ctrl-shift-d");
        for _ in 0..3 {
            hold(cx, press("d", ctrl_shift()));
        }
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(
                workspace.tabs.active().unwrap().len(),
                2,
                "holding the split key made more than one split"
            );
        });
        draw_workspace(cx);
        cx.simulate_keystrokes("ctrl-shift-t");
        for _ in 0..3 {
            hold(cx, press("t", ctrl_shift()));
        }
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(
                workspace.tabs.len(),
                2,
                "holding the new-tab key opened more than one tab"
            );
        });
        draw_workspace(cx);
        let before = workspace.read_with(cx, |workspace, _| workspace.font_size().get());
        cx.simulate_keystrokes("ctrl-shift-=");
        for _ in 0..2 {
            hold(cx, press("=", ctrl_shift()));
        }
        let after = workspace.read_with(cx, |workspace, _| workspace.font_size().get());
        assert!(
            (after - before - 3.0).abs() < 1e-3,
            "a held zoom key keeps stepping: {before} -> {after}"
        );
    }

    #[sprite_ui::test]
    fn modal_keys_reach_only_the_intended_consumer(cx: &mut sprite_ui::TestAppContext) {
        let (workspace, cx) = test_workspace(cx);
        let keys = Rc::new(std::cell::RefCell::new(Vec::new()));
        workspace.update(cx, |workspace, cx| {
            let mut make = |_, _| {
                Rc::new(cx.new(|cx| KeyboardPane {
                    focus: cx.focus_handle(),
                    keys: keys.clone(),
                    releases: Rc::default(),
                })) as Rc<dyn PaneHandle<Request = SurfaceRequest>>
            };
            workspace.tabs = Tabs::new(&mut make);
            workspace.tabs.split(Orientation::Horizontal, make);
            workspace.tabs.focus_pane(PaneId(0));
            workspace.refresh_layout(cx);
        });
        draw_workspace(cx);
        let first_focus = focused_handle(&workspace, cx);
        cx.simulate_keystrokes("a");
        assert_eq!(&*keys.borrow(), &["a"]);
        cx.simulate_keystrokes("ctrl-shift-r b backspace c enter");
        workspace.read_with(cx, |workspace, _| {
            assert!(matches!(workspace.mode, Mode::Idle));
            assert_eq!(
                workspace.tabs.name(workspace.tabs.active_tab().unwrap()),
                Some("c")
            );
        });
        assert_eq!(&*keys.borrow(), &["a"]);
        cx.simulate_keystrokes("ctrl-shift-r d escape");
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(
                workspace.tabs.name(workspace.tabs.active_tab().unwrap()),
                Some("c")
            )
        });
        workspace.update(cx, |workspace, cx| {
            let placed = workspace.dividers[0].0;
            workspace.begin_divider_drag(placed, placed.boundary, cx);
        });
        draw_workspace(cx);
        cx.simulate_keystrokes("y");
        workspace.read_with(cx, |workspace, _| {
            assert!(matches!(workspace.mode, Mode::DraggingDivider(_)))
        });
        assert_eq!(&*keys.borrow(), &["a", "y"]);
        cx.simulate_keystrokes("ctrl-shift-right");
        draw_workspace(cx);
        workspace.read_with(cx, |workspace, _| {
            assert!(matches!(workspace.mode, Mode::Idle))
        });
        let second_focus = focused_handle(&workspace, cx);
        assert_ne!(first_focus, second_focus);
        cx.update(|window, _| assert!(second_focus.is_focused(window)));
        assert_eq!(&*keys.borrow(), &["a", "y"]);
    }

    #[cfg(not(target_os = "windows"))]
    #[sprite_ui::test]
    fn quit_keys_and_their_release_never_reach_the_focused_pane(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        let (workspace, cx) = test_workspace(cx);
        let keys = Rc::new(std::cell::RefCell::new(Vec::new()));
        let releases = Rc::new(std::cell::RefCell::new(Vec::new()));
        workspace.update(cx, |workspace, cx| {
            workspace.tabs = Tabs::new(|_, _| {
                Rc::new(cx.new(|cx| KeyboardPane {
                    focus: cx.focus_handle(),
                    keys: keys.clone(),
                    releases: releases.clone(),
                })) as Rc<dyn PaneHandle<Request = SurfaceRequest>>
            });
            workspace.refresh_layout(cx);
        });
        draw_workspace(cx);
        let quit = press(
            if cfg!(target_os = "macos") { "q" } else { "w" },
            platform(),
        );
        cx.simulate_event(KeyDownEvent {
            keystroke: quit.clone(),
            is_held: false,
        });
        hold(cx, quit.clone());
        cx.simulate_keystrokes("escape");
        hold(cx, quit.clone());
        cx.simulate_event(sprite_ui::KeyUpEvent { keystroke: quit });
        assert!(keys.borrow().is_empty());
        assert!(releases.borrow().is_empty());
    }

    #[sprite_ui::test]
    fn window_focus_follows_split_tab_switch_and_close(cx: &mut sprite_ui::TestAppContext) {
        let (workspace, cx) = test_workspace(cx);
        draw_workspace(cx);
        let first = focused_handle(&workspace, cx);
        cx.update(|window, _| assert!(first.is_focused(window)));
        cx.simulate_keystrokes("ctrl-shift-d");
        draw_workspace(cx);
        let split = focused_handle(&workspace, cx);
        assert_ne!(first, split);
        cx.update(|window, _| assert!(split.is_focused(window)));
        cx.simulate_keystrokes("ctrl-shift-t");
        draw_workspace(cx);
        let second_tab = focused_handle(&workspace, cx);
        assert_ne!(split, second_tab);
        cx.update(|window, _| assert!(second_tab.is_focused(window)));
        cx.simulate_keystrokes("ctrl-shift-pageup");
        draw_workspace(cx);
        cx.update(|window, _| assert!(split.is_focused(window)));
        cx.simulate_keystrokes("ctrl-shift-w");
        draw_workspace(cx);
        cx.update(|window, _| assert!(first.is_focused(window)));
        cx.simulate_keystrokes("ctrl-shift-q");
        draw_workspace(cx);
        cx.update(|window, _| assert!(second_tab.is_focused(window)));
        workspace.update(cx, |workspace, cx| workspace.close_active_tab(false, cx));
        draw_workspace(cx);
        workspace.read_with(cx, |workspace, _| {
            assert!(workspace.tabs.active().is_none());
            assert_eq!(workspace.tabs.active_tab(), None);
        });
        workspace.update_in(cx, |workspace, window, cx| workspace.open_tab(window, cx));
        draw_workspace(cx);
        workspace.read_with(cx, |workspace, _| {
            assert!(workspace.tabs.active().is_none());
        });
    }

    /// The workspace's focus routing and the window's activation together
    /// decide which terminal has Pane Focus.
    #[sprite_ui::test]
    fn clicking_native_editor_activates_its_workspace_pane(cx: &mut sprite_ui::TestAppContext) {
        use crate::surface::channel::{Open, Placement, SurfaceConnection};
        let (workspace, cx) = test_workspace(cx);
        draw_workspace(cx);
        cx.simulate_keystrokes("ctrl-shift-d");
        draw_workspace(cx);
        let second = terminal_view(&workspace, PaneId(1), cx);
        let (stream, _peer) = crate::local_socket::LocalStream::pair().unwrap();
        let connection = SurfaceConnection::new(&stream).unwrap();
        connection.establish(crate::surface::SurfaceId(998));
        second.update_in(cx, |view, window, cx| {
            view.open_surface(crate::surface::SurfaceId(998), Open {
                placement: Placement::Fill { owner_pid: None }, focus: false,
                description: serde_json::json!({"version":1,"root":{"kind":"grid","cols":80,"rows":24}}),
            }, connection, window, cx).unwrap();
        });
        workspace.update(cx, |workspace, cx| workspace.focus_pane(PaneId(0), cx));
        draw_workspace(cx);
        draw_workspace(cx);
        let previous_focus = cx.update(|window, cx| window.focused(cx));
        let right = cx.debug_bounds("workspace-pane-1").unwrap().center();
        cx.simulate_mouse_down(right, sprite_ui::MouseButton::Left, Default::default());
        cx.simulate_mouse_up(right, sprite_ui::MouseButton::Left, Default::default());
        let clicked_focus = cx.update(|window, cx| window.focused(cx));
        assert!(clicked_focus.is_some());
        assert_ne!(
            clicked_focus, previous_focus,
            "click must move keyboard focus into the editor"
        );
        draw_workspace(cx);
        draw_workspace(cx);
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.tabs.active().unwrap().focus(), Some(PaneId(1)));
        });
        assert_eq!(
            cx.update(|window, cx| window.focused(cx)),
            clicked_focus,
            "workspace redraw must not steal focus from the clicked native editor"
        );
        let left = cx.debug_bounds("workspace-pane-0").unwrap().center();
        cx.simulate_mouse_down(left, sprite_ui::MouseButton::Left, Default::default());
        cx.simulate_mouse_up(left, sprite_ui::MouseButton::Left, Default::default());
        draw_workspace(cx);
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.tabs.active().unwrap().focus(), Some(PaneId(0)));
        });
    }

    #[sprite_ui::test]
    fn pane_focus_follows_the_focused_pane_and_the_active_window(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        let (workspace, cx) = test_workspace(cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        draw_workspace(cx);
        cx.simulate_keystrokes("ctrl-shift-d");
        // The first frame moves the keyboard; the second reports the move.
        draw_workspace(cx);
        draw_workspace(cx);
        let first = terminal_view(&workspace, PaneId(0), cx);
        let second = terminal_view(&workspace, PaneId(1), cx);
        let focused = |cx: &mut sprite_ui::VisualTestContext| {
            (
                first.read_with(cx, |view, _| view.pane_focused()),
                second.read_with(cx, |view, _| view.pane_focused()),
            )
        };
        assert_eq!(focused(cx), (false, true), "the split took the keyboard");
        workspace.update(cx, |workspace, cx| workspace.focus_pane(PaneId(0), cx));
        draw_workspace(cx);
        draw_workspace(cx);
        assert_eq!(focused(cx), (true, false));
        cx.deactivate_window();
        assert_eq!(
            focused(cx),
            (false, false),
            "a background window has no Pane Focus"
        );
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        assert_eq!(focused(cx), (true, false), "and coming back restores it");
    }

    #[sprite_ui::test]
    fn a_close_ends_rename_and_divider_drag(cx: &mut sprite_ui::TestAppContext) {
        use super::Mode;
        use sprite_ui::AppContext;
        let (workspace, cx) = test_workspace(cx);
        workspace.update(cx, |workspace, cx| {
            workspace.tabs = crate::tabs::Tabs::new(|_, _| {
                std::rc::Rc::new(cx.new(|cx| BusyPane {
                    focus: cx.focus_handle(),
                }))
                    as std::rc::Rc<
                        dyn sprite_pane::PaneHandle<
                                Request = crate::surface::channel::SurfaceRequest,
                            >,
                    >
            });
            workspace.tabs.split(Orientation::Horizontal, |_, _| {
                std::rc::Rc::new(cx.new(|cx| BusyPane {
                    focus: cx.focus_handle(),
                }))
                    as std::rc::Rc<
                        dyn sprite_pane::PaneHandle<
                                Request = crate::surface::channel::SurfaceRequest,
                            >,
                    >
            });
            workspace.refresh_layout(cx);
            workspace.begin_rename(cx);
            assert!(matches!(workspace.mode, Mode::Renaming(_)));
            let placed = divider_placements(&workspace.tabs.dividers(), 800.0, 600.0, 0.0)[0];
            workspace.begin_divider_drag(placed, 400.0, cx);
            assert!(matches!(workspace.mode, Mode::DraggingDivider(_)));
            assert!(workspace.mode.renaming().is_none());
            assert!(workspace.may_close(CloseScope::Pane, false, cx));
            assert!(matches!(workspace.mode, Mode::Idle));
            assert!(workspace.mode.divider_drag().is_none());
        });
        draw_workspace(cx);
        cx.simulate_keystrokes("ctrl-shift-w");
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.tabs.active().unwrap().len(), 1)
        });
    }
    #[test]
    fn only_movement_and_zoom_repeat_while_held() {
        use WorkspaceAction::*;
        for action in [
            Focus(Direction::Left),
            Focus(Direction::Right),
            Focus(Direction::Up),
            Focus(Direction::Down),
            Resize(Direction::Left),
            Resize(Direction::Right),
            Resize(Direction::Up),
            Resize(Direction::Down),
            FontLarger,
            FontSmaller,
        ] {
            assert!(action.repeats(), "{action:?}");
        }
        for action in [
            SplitRight,
            SplitDown,
            ClosePane,
            FontReset,
            NewTab,
            CloseTab,
            Quit,
            RenameTab,
            NextTab,
            PreviousTab,
            CycleFocus,
        ] {
            assert!(!action.repeats(), "{action:?}");
        }
    }

    #[test]
    fn rename_is_bound_to_ctrl_shift_r() {
        assert_eq!(
            workspace_action(&press("r", ctrl_shift())),
            Some(WorkspaceAction::RenameTab)
        );
        assert_eq!(workspace_action(&press("r", ctrl())), None);
    }
    #[test]
    fn a_letter_binding_needs_both_modifiers() {
        assert_eq!(
            workspace_action(&press("d", ctrl_shift())),
            Some(WorkspaceAction::SplitRight)
        );
        assert_eq!(workspace_action(&press("d", ctrl())), None);
        assert_eq!(workspace_action(&press("d", Modifiers::default())), None);
    }
    #[test]
    fn ctrl_shift_space_cycles_focus_between_the_terminal_and_its_surfaces() {
        assert_eq!(
            workspace_action(&press("space", ctrl_shift())),
            Some(WorkspaceAction::CycleFocus)
        );
        assert_eq!(workspace_action(&press("space", ctrl())), None);
        assert_eq!(
            workspace_action(&press("space", Modifiers::default())),
            None
        );
    }
    /// The defect this checkpoint's live test found: GPUI folds shift into the
    /// glyph for keys with no case, so the size bindings arrive with the flag
    /// already cleared. Insisting on the flag made all three dead keys.
    #[test]
    fn size_bindings_accept_shift_folded_into_the_glyph() {
        assert_eq!(
            workspace_action(&press("_", ctrl())),
            Some(WorkspaceAction::FontSmaller)
        );
        assert_eq!(
            workspace_action(&press("+", ctrl())),
            Some(WorkspaceAction::FontLarger)
        );
        assert_eq!(
            workspace_action(&press(")", ctrl())),
            Some(WorkspaceAction::FontReset)
        );
    }
    #[test]
    fn size_bindings_also_accept_the_flag() {
        assert_eq!(
            workspace_action(&press("-", ctrl_shift())),
            Some(WorkspaceAction::FontSmaller)
        );
        assert_eq!(
            workspace_action(&press("=", ctrl_shift())),
            Some(WorkspaceAction::FontLarger)
        );
        assert_eq!(
            workspace_action(&press("0", ctrl_shift())),
            Some(WorkspaceAction::FontReset)
        );
    }
    /// Ctrl alone belongs to the child. A program that binds Ctrl+Minus keeps
    /// it; only the shifted spelling is the workspace's.
    #[test]
    fn unshifted_ctrl_symbols_reach_the_child() {
        for key in ["-", "=", "0"] {
            assert_eq!(workspace_action(&press(key, ctrl())), None);
        }
    }
    #[test]
    fn other_modifiers_disqualify_a_binding() {
        let with_alt = Modifiers {
            control: true,
            shift: true,
            alt: true,
            ..Modifiers::default()
        };
        assert_eq!(workspace_action(&press("d", with_alt)), None);

        let with_platform = Modifiers {
            control: true,
            shift: true,
            platform: true,
            ..Modifiers::default()
        };
        assert_eq!(workspace_action(&press("_", with_platform)), None);
    }
    #[test]
    fn navigation_keys_keep_their_names() {
        assert_eq!(
            workspace_action(&press("left", ctrl_shift())),
            Some(WorkspaceAction::Focus(Direction::Left))
        );
        assert_eq!(
            workspace_action(&press("right", ctrl_shift())),
            Some(WorkspaceAction::Focus(Direction::Right))
        );
        assert_eq!(
            workspace_action(&press("up", ctrl_shift())),
            Some(WorkspaceAction::Focus(Direction::Up))
        );
        assert_eq!(
            workspace_action(&press("down", ctrl_shift())),
            Some(WorkspaceAction::Focus(Direction::Down))
        );
        assert_eq!(
            workspace_action(&press("pagedown", ctrl_shift())),
            Some(WorkspaceAction::NextTab)
        );
        assert_eq!(workspace_action(&press("f5", ctrl_shift())), None);
    }
    #[cfg(not(target_os = "windows"))]
    #[test]
    fn platform_brackets_move_focus_left_and_right() {
        assert_eq!(
            workspace_action(&press("[", platform())),
            Some(WorkspaceAction::Focus(Direction::Left))
        );
        assert_eq!(
            workspace_action(&press("]", platform())),
            Some(WorkspaceAction::Focus(Direction::Right))
        );
    }
    #[cfg(target_os = "windows")]
    #[test]
    fn platform_brackets_are_not_claimed_on_windows() {
        assert_eq!(workspace_action(&press("[", platform())), None);
        assert_eq!(workspace_action(&press("]", platform())), None);
    }
    #[test]
    fn platform_brackets_require_only_the_platform_modifier() {
        for modifiers in [
            Modifiers {
                platform: true,
                control: true,
                ..Modifiers::default()
            },
            Modifiers {
                platform: true,
                shift: true,
                ..Modifiers::default()
            },
            Modifiers {
                platform: true,
                alt: true,
                ..Modifiers::default()
            },
            Modifiers {
                platform: true,
                function: true,
                ..Modifiers::default()
            },
        ] {
            assert_eq!(workspace_action(&press("[", modifiers)), None);
            assert_eq!(workspace_action(&press("]", modifiers)), None);
        }
    }
    #[test]
    fn platform_quit_shortcut_follows_the_host_convention() {
        #[cfg(target_os = "macos")]
        assert_eq!(
            workspace_action(&press("q", platform())),
            Some(WorkspaceAction::Quit)
        );

        #[cfg(target_os = "linux")]
        assert_eq!(
            workspace_action(&press("w", platform())),
            Some(WorkspaceAction::Quit)
        );

        #[cfg(target_os = "windows")]
        {
            assert_eq!(workspace_action(&press("q", platform())), None);
            assert_eq!(workspace_action(&press("w", platform())), None);
            assert_eq!(
                workspace_action(&press("q", ctrl_shift())),
                Some(WorkspaceAction::CloseTab)
            );
        }
    }
    #[test]
    fn ctrl_shift_alt_arrows_resize() {
        let modifiers = Modifiers {
            control: true,
            shift: true,
            alt: true,
            ..Modifiers::default()
        };
        assert_eq!(
            workspace_action(&press("left", modifiers)),
            Some(WorkspaceAction::Resize(Direction::Left))
        );
        assert_eq!(
            workspace_action(&press("right", modifiers)),
            Some(WorkspaceAction::Resize(Direction::Right))
        );
        assert_eq!(
            workspace_action(&press("up", modifiers)),
            Some(WorkspaceAction::Resize(Direction::Up))
        );
        assert_eq!(
            workspace_action(&press("down", modifiers)),
            Some(WorkspaceAction::Resize(Direction::Down))
        );
    }
    /// Alt still belongs to the child everywhere else, so a program that binds
    /// an alt key keeps it.
    #[test]
    fn alt_disqualifies_every_binding_but_the_arrows() {
        let modifiers = Modifiers {
            control: true,
            shift: true,
            alt: true,
            ..Modifiers::default()
        };
        for key in ["d", "e", "w", "t", "q", "=", "-", "0", "pageup", "pagedown"] {
            assert_eq!(workspace_action(&press(key, modifiers)), None, "{key}");
        }
    }
    /// Without alt the arrows still move focus rather than a boundary.
    #[test]
    fn arrows_without_alt_still_move_focus() {
        assert_eq!(
            workspace_action(&press("left", ctrl_shift())),
            Some(WorkspaceAction::Focus(Direction::Left))
        );
    }

    /// From a key on a real layout, through `xkbcommon`, to what Sprite does.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_keys_reach_shortcuts_and_the_terminal() {
        use crate::input::gpui_key_event;
        use sprite_term::KeyAction;
        use sprite_ui::platform::linux::{KeyOutput, Keyboard};

        const SHIFT: u32 = 1;
        const CONTROL: u32 = 1 << 2;
        const ALT: u32 = 1 << 3;
        const SUPER: u32 = 1 << 6;
        const ALTGR: u32 = 1 << 7;

        let press = |layout: &str, key: u32, modifiers: u32| {
            let mut keyboard = Keyboard::for_test(layout, "");
            keyboard.set_modifiers(modifiers, 0, 0, 0);
            let output = keyboard.press(key, std::time::Instant::now());
            let [KeyOutput::Key(event)] = output.as_slice() else {
                panic!("expected one key, not {output:?}");
            };
            event.keystroke.clone()
        };

        use WorkspaceAction as Action;
        for (layout, key, modifiers, action) in [
            ("us", 26, SUPER, Action::Focus(Direction::Left)),
            ("us", 27, SUPER, Action::Focus(Direction::Right)),
            ("de", 9, SUPER | ALTGR, Action::Focus(Direction::Left)),
            ("us", 17, SUPER, Action::Quit),
            ("us", 20, CONTROL | SHIFT, Action::NewTab),
            ("ru", 20, CONTROL | SHIFT, Action::NewTab),
            ("us", 32, CONTROL | SHIFT, Action::SplitRight),
            ("us", 13, CONTROL | SHIFT, Action::FontLarger),
            ("us", 12, CONTROL | SHIFT, Action::FontSmaller),
            ("us", 11, CONTROL | SHIFT, Action::FontReset),
            ("us", 57, CONTROL | SHIFT, Action::CycleFocus),
            ("us", 109, CONTROL | SHIFT, Action::NextTab),
            (
                "us",
                105,
                CONTROL | SHIFT | ALT,
                Action::Resize(Direction::Left),
            ),
        ] {
            assert_eq!(
                workspace_action(&press(layout, key, modifiers)),
                Some(action),
                "{layout} key {key} with modifiers {modifiers}"
            );
        }

        for (layout, key, modifiers, name, text) in [
            ("us", 30, 0, "a", Some("a")),
            ("us", 30, SHIFT, "a", Some("A")),
            ("us", 46, CONTROL, "c", None),
            ("ru", 46, CONTROL, "c", None),
            ("ru", 46, 0, "с", Some("с")),
            ("de", 9, ALTGR, "8", Some("[")),
            ("us", 28, 0, "enter", None),
            ("us", 103, 0, "up", None),
            ("us", 63, 0, "f5", None),
        ] {
            let keystroke = press(layout, key, modifiers);
            assert_eq!(workspace_action(&keystroke), None);
            let event = gpui_key_event(&keystroke, KeyAction::Press);
            assert_eq!(event.logical_key, name);
            assert_eq!(event.text.as_deref(), text, "{layout} {name}");
            assert_eq!(event.modifiers.control, modifiers & CONTROL != 0);
        }
    }
}
