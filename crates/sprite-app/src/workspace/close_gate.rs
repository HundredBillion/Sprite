use super::*;

#[cfg(test)]
thread_local! {
    static QUIT_REQUESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Ends Sprite once pane cleanup has finished: by allowing the platform's
/// Quit Request when one is waiting, otherwise by asking the platform to quit.
fn quit_app(reply: Option<sprite_ui::TerminateReply>, cx: &mut sprite_ui::App) {
    #[cfg(test)]
    QUIT_REQUESTS.with(|requests| requests.set(requests.get() + 1));
    match reply {
        Some(reply) => reply.allow(),
        None => cx.quit(),
    }
}

/// What each pane cleanup thread is called, so a stuck one can be found by
/// name in a debugger or a process listing.
const CLEANUP_THREAD: &str = "sprite-pane-cleanup";

impl Workspace {
    /// Starts current pane cleanup and hands over any cleanup still running from removed panes.
    pub fn begin_shutdown(&mut self, cx: &mut Context<Self>) -> Vec<sprite_ui::Task<()>> {
        if self.stopping {
            return Vec::new();
        }
        self.cancel_quit();
        self.stopping = true;
        self.control.close(None);
        self.surfaces = None;
        let mut panes = self.tabs.all_panes();
        panes.sort_unstable_by_key(|(_, pane, _)| *pane);
        let panes: Vec<_> = panes
            .into_iter()
            .map(|(_, _, pane)| Rc::clone(pane))
            .collect();
        for pane in panes {
            self.shut_down(pane, cx);
        }
        std::mem::take(&mut self.pending_cleanups)
            .into_iter()
            .map(|cleanup| cleanup.task)
            .collect()
    }

    /// Starts a pane's blocking cleanup and keeps track of it until it
    /// finishes, even after the pane has left the layout.
    ///
    /// The cleanup — hangup, terminate and kill escalation, then joins — can
    /// take seconds, so it runs on a short-lived thread of its own rather than
    /// on GPUI's shared background executor. On Linux that executor is a fixed
    /// pool, and enough busy panes closing at once would occupy all of it and
    /// starve every other piece of background work. One thread per cleanup
    /// also keeps cleanups concurrent, so quitting takes as long as the slowest
    /// pane rather than the sum of them. What the window keeps is a task that
    /// only awaits the thread's report, which holds no executor thread while
    /// it waits.
    pub(super) fn shut_down(
        &mut self,
        pane: Rc<dyn PaneHandle<Request = SurfaceRequest>>,
        cx: &mut Context<Self>,
    ) {
        self.pending_cleanups
            .retain(|cleanup| !cleanup.completed.load(std::sync::atomic::Ordering::Acquire));
        tracing::info!(target: "sprite_app::pane", "pane cleanup starting");
        let Some(cleanup) = pane.begin_shutdown(cx) else {
            return;
        };
        let started = std::time::Instant::now();
        let closed = move || {
            tracing::debug!(target: "sprite_app::perf", elapsed_ms = started.elapsed().as_millis() as u64, "pane closed");
        };
        let completed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mark_completed = completed.clone();
        // The channel closing counts as the report too, so a cleanup that
        // panics still lets quit go ahead instead of holding it forever.
        let (report, reported) = async_channel::bounded::<()>(1);
        // Kept where a failed spawn can hand it back: a cleanup that never
        // runs leaves a busy child without its escalation.
        let slot = Arc::new(std::sync::Mutex::new(Some(cleanup)));
        #[cfg(test)]
        let gate = self.cleanup_gates.pop_front();
        let spawned = std::thread::Builder::new()
            .name(CLEANUP_THREAD.to_owned())
            .spawn({
                let slot = Arc::clone(&slot);
                move || {
                    #[cfg(test)]
                    if let Some(gate) = gate {
                        // A dropped gate releases the cleanup as surely as an
                        // opened one.
                        gate.recv_blocking().ok();
                    }
                    let cleanup = crate::locked::locked(&slot).take();
                    if let Some(cleanup) = cleanup {
                        cleanup();
                    }
                    report.send_blocking(()).ok();
                }
            });
        let task = match spawned {
            Ok(thread) => {
                // Detached: the report, not a join, is how the window learns
                // the cleanup finished. Tests keep the handle to wait on it.
                #[cfg(test)]
                self.cleanup_threads.push(Some(thread));
                #[cfg(not(test))]
                drop(thread);
                cx.background_executor().spawn(async move {
                    reported.recv().await.ok();
                    closed();
                    mark_completed.store(true, std::sync::atomic::Ordering::Release);
                })
            }
            Err(_) => {
                // A machine that cannot start one more thread is better served
                // by a slow cleanup on the shared executor than by a skipped
                // one, which would leave the pane's children running.
                let cleanup = crate::locked::locked(&slot).take();
                cx.background_executor().spawn(async move {
                    if let Some(cleanup) = cleanup {
                        cleanup();
                    }
                    closed();
                    mark_completed.store(true, std::sync::atomic::Ordering::Release);
                })
            }
        };
        self.pending_cleanups
            .push(PendingCleanup { task, completed });
    }

    fn shutdown_and_quit(&mut self, cx: &mut Context<Self>) {
        if self.stopping {
            return;
        }
        tracing::info!(target: "sprite_app::shutdown", "window cleanup starting");
        let cleanups = self.begin_shutdown(cx);
        if cleanups.is_empty() {
            let reply = self.quit_request.take();
            quit_app(reply, cx);
            return;
        }
        let finished = cx.background_executor().spawn(async move {
            for cleanup in cleanups {
                cleanup.await;
            }
        });
        cx.spawn(async move |workspace, cx| {
            finished.await;
            // Taken only now: a Quit Request that arrived while cleanup ran
            // is answered by this quit.
            let reply = workspace
                .update(cx, |workspace, _| workspace.quit_request.take())
                .ok()
                .flatten();
            cx.update(|cx| quit_app(reply, cx)).ok();
        })
        .detach();
    }

    pub(super) fn close_focused_pane(&mut self, is_held: bool, cx: &mut Context<Self>) {
        if !self.may_close(CloseScope::Pane, is_held, cx) {
            return;
        }
        let Some(view) = self.tabs.close_focused_pane() else {
            return;
        };
        self.shut_down(view, cx);
        self.after_close(cx);
    }
    /// A shell can exit in a background tab, so close by identity rather than focus.
    pub(super) fn close_exited_pane(
        &mut self,
        _original_tab: TabId,
        pane: PaneId,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.tab_of(pane) else {
            return;
        };
        let was_active = self.tabs.active_tab() == Some(tab);
        let Some(view) = self.tabs.close_pane(tab, pane) else {
            return;
        };
        tracing::info!(target: "sprite_app::pane", tab = tab.0, pane = pane.0, "exited pane closing");
        self.shut_down(view, cx);
        if was_active || self.tabs.is_empty() {
            self.after_close(cx);
        } else {
            self.refresh_layout(cx);
            cx.notify();
        }
    }
    pub(super) fn close_active_tab(&mut self, is_held: bool, cx: &mut Context<Self>) {
        if !self.may_close(CloseScope::Tab, is_held, cx) {
            return;
        }
        let Some(tab) = self.tabs.active_tab() else {
            return;
        };
        for view in self.tabs.close_tab(tab) {
            self.shut_down(view, cx);
        }
        self.after_close(cx);
    }
    /// Whether the window may close now, or must ask first.
    ///
    /// Even an idle window asks before quitting.
    /// A second close request within the double-press interval answers the question.
    ///
    /// Public because the close handler lives in the `sprite` binary rather
    /// than in this library. `CloseScope` stays private.
    pub fn confirm_close(&mut self, cx: &mut Context<Self>) -> bool {
        // A click is never held.
        self.may_close(CloseScope::Window, false, cx)
    }
    /// Keeps the native window alive until pane cleanup has finished.
    pub fn close_window(&mut self, cx: &mut Context<Self>) -> bool {
        if self.confirm_close(cx) {
            self.shutdown_and_quit(cx);
        }
        false
    }

    /// Applies the same confirmation and cleanup to the platform quit shortcut.
    pub(super) fn quit(&mut self, is_held: bool, _window: &mut Window, cx: &mut Context<Self>) {
        if self.may_close(CloseScope::Quit, is_held, cx) {
            self.shutdown_and_quit(cx);
        }
    }

    /// Sends every Quit Request the platform asks about through the quit
    /// key's decision, so a Quit from the Dock or the menu bar, or the session
    /// ending, asks about running programs and waits for pane cleanup.
    ///
    /// Public because start-up lives in the `sprite` binary rather than in
    /// this library.
    pub fn answer_platform_quit_requests(
        workspace: &sprite_ui::Entity<Self>,
        cx: &mut sprite_ui::App,
    ) {
        let workspace = workspace.downgrade();
        cx.on_should_terminate(move |reply, cx| {
            // A window already gone has no panes left to clean up. Its reply
            // is dropped unanswered, which lets the quit go ahead.
            workspace
                .update(cx, |workspace, cx| workspace.answer_quit_request(reply, cx))
                .ok();
        });
    }

    /// Answers one Quit Request from the platform.
    ///
    /// The first request is refused immediately, even with idle panes.
    /// A second timely request permits quitting after every pane cleanup finishes.
    /// Refusing promptly keeps logout from waiting on an unseen question.
    fn answer_quit_request(&mut self, reply: sprite_ui::TerminateReply, cx: &mut Context<Self>) {
        if self.stopping {
            // Cleanup is already under way and ends in a quit, which answers
            // this request. GPUI refuses further requests itself while a
            // reply is unanswered, so none is held here yet. Should one ever
            // be, it is refused rather than dropped: a dropped reply allows
            // the quit, which would end Sprite before its panes are cleaned
            // up.
            let earlier = self.quit_request.replace(reply);
            debug_assert!(earlier.is_none(), "GPUI hands out one quit reply at a time");
            if let Some(earlier) = earlier {
                earlier.cancel();
            }
            return;
        }
        // A click in the Dock or the menu bar, or the system, is never a held key.
        if self.request_quit(QuitSource::Platform, false, cx) {
            self.quit_request = Some(reply);
            self.shutdown_and_quit(cx);
        } else {
            reply.cancel();
        }
    }
    /// Whether a close may go ahead now.
    ///
    /// Closing a pane or a tab always goes ahead. Closing the window or
    /// quitting asks through the timed quit gesture.
    pub(super) fn may_close(
        &mut self,
        scope: CloseScope,
        is_held: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.stopping {
            return false;
        }
        match scope {
            CloseScope::Window => self.request_quit(QuitSource::Window, is_held, cx),
            CloseScope::Quit => self.request_quit(QuitSource::Shortcut, is_held, cx),
            CloseScope::Pane | CloseScope::Tab => {
                self.cancel_quit();
                self.mode = Mode::Idle;
                true
            }
        }
    }
    pub(super) fn dismiss_pending_close(&mut self, cx: &mut Context<Self>) {
        if self.quit_gesture.visible() {
            self.cancel_quit();
            cx.notify();
        }
    }
    pub(super) fn after_close(&mut self, cx: &mut Context<Self>) {
        self.cancel_quit();
        self.mode = Mode::Idle;
        self.refresh_layout(cx);
        if self.tabs.is_empty() {
            self.shutdown_and_quit(cx);
            return;
        }
        cx.notify();
    }

    fn request_quit(
        &mut self,
        source: QuitSource,
        is_repeat: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.stopping {
            return false;
        }
        self.mode = Mode::Idle;
        let confirmed = self
            .quit_gesture
            .press(source, is_repeat, cx.background_executor().now());
        self.refresh_quit_timer(cx);
        cx.notify();
        confirmed
    }

    pub(super) fn is_quit_key(key: &str) -> bool {
        if cfg!(target_os = "macos") {
            key == "q"
        } else if cfg!(target_os = "linux") {
            key == "w"
        } else {
            false
        }
    }

    pub(super) fn quit_key_up(
        &mut self,
        event: &sprite_ui::KeyUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.quit_key_claimed && Self::is_quit_key(&event.keystroke.key) {
            self.quit_key_claimed = false;
            cx.stop_propagation();
            let confirmed = self.quit_gesture.source() == Some(QuitSource::Shortcut)
                && self.quit_gesture.release();
            self.refresh_quit_timer(cx);
            if confirmed {
                self.shutdown_and_quit(cx);
            }
            cx.notify();
        }
    }

    pub(super) fn quit_modifiers_changed(
        &mut self,
        event: &sprite_ui::ModifiersChangedEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.quit_gesture.source() != Some(QuitSource::Shortcut) {
            return;
        }
        if event.modifiers.alt
            || event.modifiers.shift
            || event.modifiers.control
            || event.modifiers.function
        {
            self.dismiss_pending_close(cx);
        } else if !event.modifiers.platform {
            self.quit_gesture.modifier_released();
        }
    }

    fn cancel_quit(&mut self) {
        self.quit_gesture.cancel();
        self.quit_timer = None;
    }

    fn refresh_quit_timer(&mut self, cx: &mut Context<Self>) {
        self.quit_timer = self.quit_gesture.deadline().map(|deadline| {
            let delay = deadline.saturating_duration_since(cx.background_executor().now());
            cx.spawn(async move |workspace, cx| {
                cx.background_executor().timer(delay).await;
                workspace
                    .update(cx, |workspace, cx| {
                        if workspace.quit_gesture.poll(cx.background_executor().now()) {
                            workspace.shutdown_and_quit(cx);
                        }
                        cx.notify();
                    })
                    .ok();
            })
        });
    }
}
pub(super) struct PendingCleanup {
    task: sprite_ui::Task<()>,
    pub(super) completed: Arc<std::sync::atomic::AtomicBool>,
}

/// How much a close would take with it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CloseScope {
    Pane,
    Tab,
    Window,
    Quit,
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;

    #[sprite_ui::test]
    fn an_idle_window_requires_two_timely_close_requests(cx: &mut sprite_ui::TestAppContext) {
        QUIT_REQUESTS.with(|requests| requests.set(0));
        let (workspace, cx) = test_workspace(cx);
        workspace.update(cx, |workspace, cx| {
            assert!(
                !workspace.confirm_close(cx),
                "the first idle close must ask"
            );
        });
        draw_workspace(cx);
        assert!(cx.debug_bounds("workspace-quit-toast").is_some());
        workspace.update(cx, |workspace, cx| {
            workspace.close_window(cx);
        });
        finish_cleanup(&workspace, cx);
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 1);
    }

    #[cfg(not(target_os = "windows"))]
    #[sprite_ui::test]
    fn a_native_quit_hold_requires_a_repeat_then_releases_to_quit(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        QUIT_REQUESTS.with(|requests| requests.set(0));
        let (workspace, cx) = test_workspace(cx);
        draw_workspace(cx);
        let quit = press(
            if cfg!(target_os = "macos") { "q" } else { "w" },
            platform(),
        );
        cx.simulate_event(sprite_ui::KeyDownEvent {
            keystroke: quit.clone(),
            is_held: false,
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(1200));
        cx.run_until_parked();
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 0);
        cx.simulate_event(sprite_ui::KeyDownEvent {
            keystroke: quit.clone(),
            is_held: true,
        });
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 0);
        cx.simulate_event(sprite_ui::KeyUpEvent { keystroke: quit });
        finish_cleanup(&workspace, cx);
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 1);
    }

    #[cfg(not(target_os = "windows"))]
    #[sprite_ui::test]
    fn a_native_quit_hold_waits_for_quiet_when_key_up_is_missing(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        QUIT_REQUESTS.with(|requests| requests.set(0));
        let (workspace, cx) = test_workspace(cx);
        draw_workspace(cx);
        let quit = press(
            if cfg!(target_os = "macos") { "q" } else { "w" },
            platform(),
        );
        cx.simulate_event(sprite_ui::KeyDownEvent {
            keystroke: quit.clone(),
            is_held: false,
        });
        for _ in 0..12 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            cx.simulate_event(sprite_ui::KeyDownEvent {
                keystroke: quit.clone(),
                is_held: true,
            });
        }
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(599));
        cx.run_until_parked();
        workspace.read_with(cx, |workspace, _| assert!(!workspace.stopping));
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 0);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(1));
        cx.run_until_parked();
        workspace.read_with(cx, |workspace, _| assert!(workspace.stopping));
        finish_cleanup(&workspace, cx);
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 1);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(5));
        cx.run_until_parked();
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 1);
    }

    #[sprite_ui::test]
    fn a_slow_second_window_close_starts_a_new_confirmation(cx: &mut sprite_ui::TestAppContext) {
        QUIT_REQUESTS.with(|requests| requests.set(0));
        let (workspace, cx) = test_workspace(cx);
        workspace.update(cx, |workspace, cx| assert!(!workspace.confirm_close(cx)));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(501));
        workspace.update(cx, |workspace, cx| assert!(!workspace.confirm_close(cx)));
        workspace.read_with(cx, |workspace, _| assert!(!workspace.stopping));
        workspace.update(cx, |workspace, cx| {
            workspace.close_window(cx);
        });
        finish_cleanup(&workspace, cx);
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 1);
    }

    #[cfg(not(target_os = "windows"))]
    #[sprite_ui::test]
    fn a_quit_tap_with_no_release_expires_without_quitting(cx: &mut sprite_ui::TestAppContext) {
        QUIT_REQUESTS.with(|requests| requests.set(0));
        let (workspace, cx) = test_workspace(cx);
        draw_workspace(cx);
        cx.simulate_event(sprite_ui::KeyDownEvent {
            keystroke: press(
                if cfg!(target_os = "macos") { "q" } else { "w" },
                platform(),
            ),
            is_held: false,
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(5));
        cx.run_until_parked();
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 0);
        workspace.read_with(cx, |workspace, _| {
            assert!(!workspace.quit_gesture.visible());
            assert!(!workspace.stopping);
        });
    }

    #[sprite_ui::test]
    fn deliberate_input_and_deactivation_cancel_quit_and_its_timer(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        use sprite_ui::{ElementInputHandler, InputHandler};
        QUIT_REQUESTS.with(|requests| requests.set(0));
        for cancellation in [
            "escape",
            "a",
            "repeat",
            "mouse",
            "scroll",
            "deactivate",
            "native-text",
        ] {
            let (workspace, cx) = test_workspace(cx);
            let view = terminal_view(&workspace, PaneId(0), cx);
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            draw_workspace(cx);
            #[cfg(not(target_os = "windows"))]
            {
                let quit = press(
                    if cfg!(target_os = "macos") { "q" } else { "w" },
                    platform(),
                );
                cx.simulate_event(sprite_ui::KeyDownEvent {
                    keystroke: quit.clone(),
                    is_held: false,
                });
            }
            #[cfg(target_os = "windows")]
            workspace.update(cx, |workspace, cx| {
                assert!(!workspace.confirm_close(cx));
            });
            match cancellation {
                "scroll" => cx.simulate_event(sprite_ui::ScrollWheelEvent {
                    position: sprite_ui::point(px(20.0), px(250.0)),
                    delta: sprite_ui::ScrollDelta::Lines(sprite_ui::point(0.0, 3.0)),
                    ..Default::default()
                }),
                "repeat" => cx.simulate_event(sprite_ui::KeyDownEvent {
                    keystroke: plain("a", Some("a")),
                    is_held: true,
                }),
                "mouse" => cx.simulate_event(sprite_ui::MouseDownEvent {
                    position: sprite_ui::point(px(20.0), px(250.0)),
                    button: sprite_ui::MouseButton::Left,
                    ..Default::default()
                }),
                "deactivate" => cx.deactivate_window(),
                "native-text" => {
                    let mut handler = ElementInputHandler::new(sprite_ui::Bounds::default(), view);
                    cx.update(|window, cx| handler.replace_text_in_range(None, "é", window, cx));
                }
                key => cx.simulate_keystrokes(key),
            }
            workspace.read_with(cx, |workspace, _| {
                assert!(
                    !workspace.quit_gesture.visible(),
                    "{cancellation} kept quit armed"
                );
            });
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(5));
            cx.run_until_parked();
            assert_eq!(
                QUIT_REQUESTS.with(|requests| requests.get()),
                0,
                "{cancellation}"
            );
        }
    }

    #[sprite_ui::test]
    fn native_text_commit_without_key_cancels_a_pending_quit(cx: &mut sprite_ui::TestAppContext) {
        use sprite_ui::{AppContext, ElementInputHandler, InputHandler};
        let (workspace, cx) = test_workspace(cx);
        let view = terminal_view(&workspace, PaneId(0), cx);
        workspace.update(cx, |workspace, cx| {
            workspace.tabs.split(Orientation::Horizontal, |_, _| {
                Rc::new(cx.new(|cx| BusyPane {
                    focus: cx.focus_handle(),
                })) as Rc<dyn PaneHandle<Request = SurfaceRequest>>
            });
            workspace.refresh_layout(cx);
            workspace.focus_pane(PaneId(0), cx);
        });
        draw_workspace(cx);
        let mut handler = ElementInputHandler::new(sprite_ui::Bounds::default(), view);
        for scope in [CloseScope::Window, CloseScope::Quit] {
            workspace.update(cx, |workspace, cx| {
                assert!(!workspace.may_close(scope, false, cx));
                assert!(workspace.quit_gesture.visible());
            });
            cx.update(|window, cx| {
                handler.replace_text_in_range(None, "", window, cx);
                handler.replace_text_in_range_from_key(None, "a", window, cx);
            });
            workspace.read_with(cx, |workspace, _| {
                assert!(workspace.quit_gesture.visible());
            });
            cx.update(|window, cx| handler.replace_text_in_range(None, "é", window, cx));
            workspace.update(cx, |workspace, cx| {
                assert!(
                    !workspace.quit_gesture.visible(),
                    "native text left the quit armed"
                );
                assert!(
                    !workspace.may_close(scope, false, cx),
                    "a new close must ask again"
                );
                workspace.dismiss_pending_close(cx);
            });
        }
    }

    struct ShutdownPane {
        focus: sprite_ui::FocusHandle,
        id: PaneId,
        started: std::rc::Rc<std::cell::RefCell<Vec<PaneId>>>,
        completed: std::sync::Arc<std::sync::Mutex<Vec<PaneId>>>,
        shutting_down: bool,
    }

    impl sprite_ui::Focusable for ShutdownPane {
        fn focus_handle(&self, _: &sprite_ui::App) -> sprite_ui::FocusHandle {
            self.focus.clone()
        }
    }

    impl sprite_ui::Render for ShutdownPane {
        fn render(
            &mut self,
            _: &mut sprite_ui::Window,
            _: &mut sprite_ui::Context<Self>,
        ) -> impl sprite_ui::IntoElement {
            sprite_ui::div()
        }
    }

    impl sprite_ui::EventEmitter<sprite_pane::TitleChanged> for ShutdownPane {}

    impl sprite_pane::Pane for ShutdownPane {
        type Request = crate::surface::channel::SurfaceRequest;
        fn title(&self) -> Option<sprite_ui::SharedString> {
            None
        }
        fn set_allocated(&mut self, _: sprite_ui::Size<sprite_ui::Pixels>) {}
        fn begin_shutdown(&mut self) -> Option<Box<dyn FnOnce() + Send>> {
            if std::mem::replace(&mut self.shutting_down, true) {
                return None;
            }
            self.started.borrow_mut().push(self.id);
            let completed = self.completed.clone();
            let id = self.id;
            Some(Box::new(move || completed.lock().unwrap().push(id)))
        }
    }

    /// The quit shortcut asks like any close, and holding it down cannot
    /// answer its own question.
    #[cfg(not(target_os = "windows"))]
    #[sprite_ui::test]
    fn a_held_quit_shortcut_cannot_answer_its_own_question(cx: &mut sprite_ui::TestAppContext) {
        use sprite_ui::AppContext;
        QUIT_REQUESTS.with(|requests| requests.set(0));
        let (workspace, cx) = test_workspace(cx);
        workspace.update(cx, |workspace, cx| {
            workspace.tabs = Tabs::new(|_, _| {
                Rc::new(cx.new(|cx| BusyPane {
                    focus: cx.focus_handle(),
                })) as Rc<dyn PaneHandle<Request = SurfaceRequest>>
            });
            workspace.refresh_layout(cx);
        });
        draw_workspace(cx);
        let quit = if cfg!(target_os = "macos") {
            press("q", platform())
        } else {
            press("w", platform())
        };
        cx.simulate_event(sprite_ui::KeyDownEvent {
            keystroke: quit.clone(),
            is_held: false,
        });
        workspace.read_with(cx, |workspace, _| assert!(workspace.quit_gesture.visible()));
        for _ in 0..3 {
            cx.simulate_event(sprite_ui::KeyDownEvent {
                keystroke: quit.clone(),
                is_held: true,
            });
        }
        assert_eq!(
            QUIT_REQUESTS.with(|requests| requests.get()),
            0,
            "a held repeat answered the quit question"
        );
        workspace.read_with(cx, |workspace, _| assert!(workspace.quit_gesture.visible()));
        cx.simulate_event(sprite_ui::KeyDownEvent {
            keystroke: quit,
            is_held: false,
        });
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 1);
    }

    fn gated_panes(
        workspace: &sprite_ui::Entity<Workspace>,
        cx: &mut sprite_ui::VisualTestContext,
    ) -> (
        std::sync::Arc<std::sync::Mutex<Vec<PaneId>>>,
        Vec<async_channel::Sender<()>>,
    ) {
        use sprite_ui::AppContext;
        QUIT_REQUESTS.with(|requests| requests.set(0));
        let completed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (gates, receivers): (Vec<_>, Vec<_>) =
            (0..2).map(|_| async_channel::bounded(1)).unzip();
        cx.background_executor.allow_parking();
        workspace.update(cx, |workspace, cx| {
            workspace.cleanup_gates = receivers.into();
            let started = Rc::new(std::cell::RefCell::new(Vec::new()));
            let mut make = |_, id: PaneId| {
                Rc::new(cx.new(|cx| ShutdownPane {
                    focus: cx.focus_handle(),
                    id,
                    started: started.clone(),
                    completed: completed.clone(),
                    shutting_down: false,
                })) as Rc<dyn PaneHandle<Request = SurfaceRequest>>
            };
            workspace.tabs = Tabs::new(&mut make);
            workspace.tabs.split(Orientation::Vertical, &mut make);
            workspace.tabs.focus_pane(PaneId(0));
            workspace.refresh_layout(cx);
        });
        (completed, gates)
    }

    /// Opens one cleanup's gate and waits until its thread has reported, so
    /// the executor then has the report to run rather than racing the thread.
    fn release(
        workspace: &sprite_ui::Entity<Workspace>,
        cx: &mut sprite_ui::VisualTestContext,
        gates: &[async_channel::Sender<()>],
        index: usize,
    ) {
        gates[index].try_send(()).unwrap();
        let thread = workspace
            .update(cx, |workspace, _| workspace.cleanup_threads[index].take())
            .expect("that cleanup's thread was started");
        thread.join().expect("the cleanup thread finished");
        cx.run_until_parked();
    }

    #[sprite_ui::test]
    fn last_pane_waits_for_prior_and_final_cleanup_before_quit(cx: &mut sprite_ui::TestAppContext) {
        let (workspace, cx) = test_workspace(cx);
        let (completed, gates) = gated_panes(&workspace, cx);
        workspace.update(cx, |workspace, cx| workspace.close_focused_pane(false, cx));
        assert!(completed.lock().unwrap().is_empty());
        workspace.update(cx, |workspace, cx| workspace.close_focused_pane(false, cx));
        assert_eq!(
            QUIT_REQUESTS.with(|requests| requests.get()),
            0,
            "quit before cleanup"
        );
        release(&workspace, cx, &gates, 0);
        assert_eq!(*completed.lock().unwrap(), vec![PaneId(0)]);
        assert_eq!(
            QUIT_REQUESTS.with(|requests| requests.get()),
            0,
            "final cleanup still gated"
        );
        release(&workspace, cx, &gates, 1);
        let mut done = completed.lock().unwrap().clone();
        done.sort_unstable();
        assert_eq!(done, vec![PaneId(0), PaneId(1)]);
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 1);
    }

    #[sprite_ui::test]
    fn native_close_keeps_window_until_prior_and_current_cleanup_finish(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        let (workspace, cx) = test_workspace(cx);
        let (completed, gates) = gated_panes(&workspace, cx);
        workspace.update(cx, |workspace, cx| workspace.close_focused_pane(false, cx));
        assert!(
            !workspace.update(cx, |workspace, cx| workspace.close_window(cx)),
            "native close released the last window before cleanup"
        );
        assert!(!workspace.update(cx, |workspace, cx| workspace.close_window(cx)));
        assert_eq!(cx.windows().len(), 1);
        cx.run_until_parked();
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 0);
        release(&workspace, cx, &gates, 1);
        assert_eq!(*completed.lock().unwrap(), vec![PaneId(1)]);
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 0);
        release(&workspace, cx, &gates, 0);
        assert_eq!(completed.lock().unwrap().len(), 2);
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 1);
    }

    #[sprite_ui::test]
    fn shortcut_quit_keeps_window_until_prior_and_current_cleanup_finish(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        let (workspace, cx) = test_workspace(cx);
        let (completed, gates) = gated_panes(&workspace, cx);
        workspace.update(cx, |workspace, cx| workspace.close_focused_pane(false, cx));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.quit(false, window, cx)
        });
        assert_eq!(
            cx.windows().len(),
            1,
            "shortcut removed the last window before cleanup"
        );
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.quit(false, window, cx)
        });
        cx.run_until_parked();
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 0);
        release(&workspace, cx, &gates, 1);
        assert_eq!(*completed.lock().unwrap(), vec![PaneId(1)]);
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 0);
        release(&workspace, cx, &gates, 0);
        assert_eq!(completed.lock().unwrap().len(), 2);
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 1);
    }

    /// A Quit from the Dock, the menu bar or logout, with nothing running,
    /// lets the platform end Sprite only once every pane cleanup has finished.
    #[sprite_ui::test]
    fn a_platform_quit_request_is_allowed_only_after_pane_cleanup(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        let (workspace, cx) = test_workspace(cx);
        let (completed, gates) = gated_panes(&workspace, cx);
        cx.update(|_, cx| Workspace::answer_platform_quit_requests(&workspace, cx));
        let first = cx.simulate_should_terminate();
        assert_eq!(first.answer(), sprite_ui::TerminateAnswer::Cancelled);
        let request = cx.simulate_should_terminate();
        cx.run_until_parked();
        assert_eq!(
            request.answer(),
            sprite_ui::TerminateAnswer::Pending,
            "allowed before cleanup"
        );
        release(&workspace, cx, &gates, 0);
        assert_eq!(
            request.answer(),
            sprite_ui::TerminateAnswer::Pending,
            "allowed with a cleanup still running"
        );
        release(&workspace, cx, &gates, 1);
        assert_eq!(completed.lock().unwrap().len(), 2);
        assert_eq!(request.answer(), sprite_ui::TerminateAnswer::Allowed);
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 1);
    }

    /// With a program running, a Quit Request from the platform puts the quit
    /// question on screen and is refused at once, so a logout never waits on
    /// a question nobody has seen. The next request answers the question and
    /// is allowed once pane cleanup has finished.
    #[sprite_ui::test]
    fn a_platform_quit_request_with_a_busy_pane_asks_then_the_next_one_quits(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        use sprite_ui::AppContext;
        let (workspace, cx) = test_workspace(cx);
        let (completed, gates) = gated_panes(&workspace, cx);
        workspace.update(cx, |workspace, cx| {
            workspace.tabs.split(Orientation::Horizontal, |_, _| {
                Rc::new(cx.new(|cx| BusyPane {
                    focus: cx.focus_handle(),
                })) as Rc<dyn PaneHandle<Request = SurfaceRequest>>
            });
            workspace.refresh_layout(cx);
        });
        cx.update(|_, cx| Workspace::answer_platform_quit_requests(&workspace, cx));
        let first = cx.simulate_should_terminate();
        cx.run_until_parked();
        assert_eq!(
            first.answer(),
            sprite_ui::TerminateAnswer::Cancelled,
            "a busy pane must refuse the first request"
        );
        workspace.read_with(cx, |workspace, _| {
            assert!(
                workspace.quit_gesture.visible(),
                "the quit question is not on screen"
            );
            assert!(!workspace.stopping, "cleanup began before the answer");
        });
        let second = cx.simulate_should_terminate();
        cx.run_until_parked();
        assert_eq!(
            second.answer(),
            sprite_ui::TerminateAnswer::Pending,
            "allowed before cleanup"
        );
        release(&workspace, cx, &gates, 0);
        release(&workspace, cx, &gates, 1);
        assert_eq!(completed.lock().unwrap().len(), 2);
        assert_eq!(second.answer(), sprite_ui::TerminateAnswer::Allowed);
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 1);
    }

    /// A Quit Request that arrives while the quit key's shutdown is already
    /// running is answered by that shutdown's quit, never sooner.
    #[sprite_ui::test]
    fn a_platform_quit_request_during_an_in_flight_shutdown_waits_for_its_cleanup(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        let (workspace, cx) = test_workspace(cx);
        let (completed, gates) = gated_panes(&workspace, cx);
        cx.update(|_, cx| Workspace::answer_platform_quit_requests(&workspace, cx));
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.quit(false, window, cx);
            workspace.quit(false, window, cx);
        });
        let request = cx.simulate_should_terminate();
        cx.run_until_parked();
        assert_eq!(
            request.answer(),
            sprite_ui::TerminateAnswer::Pending,
            "allowed while cleanup was still running"
        );
        release(&workspace, cx, &gates, 0);
        release(&workspace, cx, &gates, 1);
        cx.run_until_parked();
        assert_eq!(completed.lock().unwrap().len(), 2);
        assert_eq!(request.answer(), sprite_ui::TerminateAnswer::Allowed);
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 1);
    }

    #[sprite_ui::test]
    fn waiting_for_shutdown_refuses_new_tabs_and_splits(cx: &mut sprite_ui::TestAppContext) {
        let (workspace, cx) = test_workspace(cx);
        let (_completed, gates) = gated_panes(&workspace, cx);
        workspace.update(cx, |workspace, cx| workspace.close_focused_pane(false, cx));
        workspace.update(cx, |workspace, cx| {
            workspace.close_window(cx);
            workspace.close_window(cx);
        });
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_tab(window, cx);
            workspace.split(Orientation::Vertical, window, cx);
        });
        assert_eq!(
            workspace.read_with(cx, |workspace, _| workspace.tabs.all_panes().len()),
            1
        );
        for index in 0..gates.len() {
            release(&workspace, cx, &gates, index);
        }
    }

    #[sprite_ui::test]
    fn a_queued_reload_is_not_applied_during_shutdown(cx: &mut sprite_ui::TestAppContext) {
        let (workspace, cx) = test_workspace(cx);
        let (_completed, gates) = gated_panes(&workspace, cx);
        let path =
            std::env::temp_dir().join(format!("sprite-stop-reload-{}.toml", std::process::id()));
        std::fs::write(&path, "[font]\nsize = 31.0\n").unwrap();
        let (reply, receiver) = std::sync::mpsc::sync_channel(1);
        workspace.update(cx, |workspace, cx| {
            workspace.config_path = Some(path.clone());
            workspace.close_window(cx);
            workspace.close_window(cx);
            workspace
                .reload_sender
                .try_send(ReloadRequest {
                    what: ConfigVerb::Reload,
                    reply: reply.into(),
                })
                .unwrap();
        });
        cx.run_until_parked();
        let answer = receiver.try_recv().unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(answer, "this window is closing");
        workspace.read_with(cx, |workspace, _| {
            assert_ne!(workspace.settings.font.size.get(), 31.0);
        });
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 0);
        for index in 0..gates.len() {
            release(&workspace, cx, &gates, index);
        }
        assert_eq!(QUIT_REQUESTS.with(|requests| requests.get()), 1);
    }

    #[sprite_ui::test]
    fn completed_removed_cleanup_is_pruned_before_shutdown(cx: &mut sprite_ui::TestAppContext) {
        let (workspace, cx) = test_workspace(cx);
        let (completed, gates) = gated_panes(&workspace, cx);
        workspace.update(cx, |workspace, cx| workspace.close_focused_pane(false, cx));
        release(&workspace, cx, &gates, 0);
        assert_eq!(*completed.lock().unwrap(), vec![PaneId(0)]);
        let cleanups = workspace.update(cx, |workspace, cx| workspace.begin_shutdown(cx));
        assert_eq!(cleanups.len(), 1, "only the remaining pane is pending");
        assert!(
            workspace
                .update(cx, |workspace, cx| workspace.begin_shutdown(cx))
                .is_empty()
        );
        gates[1].try_send(()).unwrap();
        cx.background_executor.block_test(async move {
            for cleanup in cleanups {
                cleanup.await;
            }
        });
        assert_eq!(completed.lock().unwrap().len(), 2);
    }

    #[sprite_ui::test]
    fn window_shutdown_includes_background_panes_in_identity_order_once(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        use sprite_ui::AppContext;
        let (workspace, cx) = test_workspace(cx);
        cx.background_executor.allow_parking();
        let started = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let completed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        workspace.update(cx, |workspace, cx| {
            let mut make = |_, id| {
                std::rc::Rc::new(cx.new(|cx| ShutdownPane {
                    focus: cx.focus_handle(),
                    id,
                    started: started.clone(),
                    completed: completed.clone(),
                    shutting_down: false,
                }))
                    as std::rc::Rc<
                        dyn sprite_pane::PaneHandle<
                                Request = crate::surface::channel::SurfaceRequest,
                            >,
                    >
            };
            workspace.tabs = crate::tabs::Tabs::new(&mut make);
            workspace.tabs.split(Orientation::Vertical, &mut make);
            workspace.tabs.focus_pane(PaneId(0));
            workspace.tabs.split(Orientation::Horizontal, &mut make);
            assert_eq!(
                workspace
                    .tabs
                    .layout()
                    .iter()
                    .map(|(id, _, _)| id.0)
                    .collect::<Vec<_>>(),
                vec![0, 2, 1]
            );
            workspace.tabs.open(make);
            workspace.refresh_layout(cx);
        });
        let cleanups = workspace.update(cx, |workspace, cx| workspace.begin_shutdown(cx));
        assert_eq!(
            *started.borrow(),
            vec![PaneId(0), PaneId(1), PaneId(2), PaneId(3)]
        );
        assert_eq!(cleanups.len(), 4);
        assert!(
            workspace
                .update(cx, |workspace, cx| workspace.begin_shutdown(cx))
                .is_empty()
        );
        cx.background_executor.block_test(async move {
            for cleanup in cleanups {
                cleanup.await;
            }
        });
        completed.lock().unwrap().sort_unstable();
        assert_eq!(*completed.lock().unwrap(), *started.borrow());
        assert_eq!(started.borrow().len(), 4);
    }

    /// Where each cleanup ran, and whether it ever saw every other cleanup
    /// running at the same moment as itself.
    struct Rendezvous {
        expected: usize,
        arrived: std::sync::Mutex<Vec<(Option<String>, std::thread::ThreadId)>>,
        everyone: std::sync::Condvar,
        met: std::sync::atomic::AtomicUsize,
    }

    impl Rendezvous {
        /// Blocks, as a real cleanup does, until every cleanup has arrived or
        /// five seconds pass. Cleanups that share one thread can never all
        /// arrive together, so they time out instead of hanging the test.
        fn arrive(&self) {
            let current = std::thread::current();
            let waited = {
                let mut arrived = self.arrived.lock().unwrap();
                arrived.push((current.name().map(str::to_owned), current.id()));
                self.everyone.notify_all();
                self.everyone
                    .wait_timeout_while(arrived, std::time::Duration::from_secs(5), |arrived| {
                        arrived.len() < self.expected
                    })
                    .unwrap()
                    .1
            };
            if !waited.timed_out() {
                self.met.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
    }

    struct RendezvousPane {
        focus: sprite_ui::FocusHandle,
        rendezvous: std::sync::Arc<Rendezvous>,
        shutting_down: bool,
    }

    impl sprite_ui::Focusable for RendezvousPane {
        fn focus_handle(&self, _: &sprite_ui::App) -> sprite_ui::FocusHandle {
            self.focus.clone()
        }
    }

    impl sprite_ui::Render for RendezvousPane {
        fn render(
            &mut self,
            _: &mut sprite_ui::Window,
            _: &mut sprite_ui::Context<Self>,
        ) -> impl sprite_ui::IntoElement {
            sprite_ui::div()
        }
    }

    impl sprite_ui::EventEmitter<sprite_pane::TitleChanged> for RendezvousPane {}

    impl sprite_pane::Pane for RendezvousPane {
        type Request = crate::surface::channel::SurfaceRequest;
        fn title(&self) -> Option<sprite_ui::SharedString> {
            None
        }
        fn set_allocated(&mut self, _: sprite_ui::Size<sprite_ui::Pixels>) {}
        fn begin_shutdown(&mut self) -> Option<Box<dyn FnOnce() + Send>> {
            if std::mem::replace(&mut self.shutting_down, true) {
                return None;
            }
            let rendezvous = self.rendezvous.clone();
            Some(Box::new(move || rendezvous.arrive()))
        }
    }

    /// Blocking cleanup never runs on the GPUI thread or the shared background
    /// executor, whose fixed pool enough closing panes would otherwise fill.
    /// Each cleanup has a named thread of its own, and all of them block at
    /// once, so quitting takes as long as the slowest pane, not the sum.
    #[sprite_ui::test]
    fn pane_cleanups_run_together_on_their_own_named_threads(cx: &mut sprite_ui::TestAppContext) {
        use sprite_ui::AppContext;
        const PANES: usize = 3;
        let (workspace, cx) = test_workspace(cx);
        cx.background_executor.allow_parking();
        let test_thread = std::thread::current().id();
        let rendezvous = std::sync::Arc::new(Rendezvous {
            expected: PANES,
            arrived: Default::default(),
            everyone: Default::default(),
            met: Default::default(),
        });
        workspace.update(cx, |workspace, cx| {
            let mut make = |_, _| {
                Rc::new(cx.new(|cx| RendezvousPane {
                    focus: cx.focus_handle(),
                    rendezvous: rendezvous.clone(),
                    shutting_down: false,
                })) as Rc<dyn PaneHandle<Request = SurfaceRequest>>
            };
            workspace.tabs = Tabs::new(&mut make);
            for _ in 1..PANES {
                workspace.tabs.split(Orientation::Vertical, &mut make);
            }
            workspace.refresh_layout(cx);
        });
        let cleanups = workspace.update(cx, |workspace, cx| workspace.begin_shutdown(cx));
        assert_eq!(cleanups.len(), PANES);
        cx.background_executor.block_test(async move {
            for cleanup in cleanups {
                cleanup.await;
            }
        });

        let arrived = rendezvous.arrived.lock().unwrap().clone();
        assert_eq!(arrived.len(), PANES);
        for (name, thread) in &arrived {
            assert_eq!(
                name.as_deref(),
                Some("sprite-pane-cleanup"),
                "a cleanup ran on the shared executor or the GPUI thread"
            );
            assert_ne!(*thread, test_thread);
        }
        let threads: std::collections::HashSet<_> =
            arrived.iter().map(|(_, thread)| *thread).collect();
        assert_eq!(threads.len(), PANES, "each cleanup has a thread of its own");
        assert_eq!(
            rendezvous.met.load(std::sync::atomic::Ordering::SeqCst),
            PANES,
            "every cleanup was running at the same time as all the others"
        );
    }
}
