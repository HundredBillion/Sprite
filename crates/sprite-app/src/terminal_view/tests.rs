use super::*;

mod focus;
mod history;
mod hyperlinks;
mod no_paint;
mod paint;
mod paste;
mod pressure;

impl sprite_ui::EventEmitter<()> for TerminalView {}

fn wait_for_bundle(
    view: &sprite_ui::Entity<TerminalView>,
    cx: &mut sprite_ui::VisualTestContext,
    predicate: impl Fn(&SnapshotBundle) -> bool,
) -> Arc<SnapshotBundle> {
    let executor = cx.executor();
    executor.allow_parking();
    executor.block_test(crate::test_blocking_wait::condition(view, cx, |view, _| {
        view.bundle.as_ref().is_some_and(|bundle| predicate(bundle))
    }));
    view.read_with(cx, |view, _| view.bundle.clone().unwrap())
}

/// Waits for the view itself to reach a state. The worker's answers
/// land through the event task, not as a snapshot, so `wait_for_bundle` cannot
/// see them. Polled rather than waited for by condition: an answer that
/// changes nothing on screen does not notify, and a condition would only look
/// again at its deadline.
fn wait_for_view(
    view: &sprite_ui::Entity<TerminalView>,
    cx: &mut sprite_ui::VisualTestContext,
    predicate: impl Fn(&TerminalView) -> bool,
) {
    let deadline = std::time::Instant::now() + crate::test_blocking_wait::watchdog();
    loop {
        cx.run_until_parked();
        if view.read_with(cx, |view, _| predicate(view)) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the view did not reach the state in time"
        );
        crate::test_blocking_wait::pause(std::time::Duration::from_millis(1));
    }
}

fn redraw(cx: &mut sprite_ui::VisualTestContext) {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx);
    });
    cx.run_until_parked();
}

/// Gives the view the keyboard in an active window, and draws so that key and
/// mouse events find it.
fn focus_and_draw(view: &sprite_ui::Entity<TerminalView>, cx: &mut sprite_ui::VisualTestContext) {
    view.update_in(cx, |view, window, _| window.focus(&view.focus));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    redraw(cx);
}

/// One beat of the window clock, delivered the way the workspace delivers it.
fn clock_beat(view: &sprite_ui::Entity<TerminalView>, cx: &mut sprite_ui::VisualTestContext) {
    view.update(cx, |view, cx| view.clock_tick(cx));
    cx.run_until_parked();
}

#[sprite_ui::test]
fn idle_view_accepts_colour_and_cursor_reloads(cx: &mut sprite_ui::TestAppContext) {
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    cx.set_global(crate::tokens::TokenRegistry::new(&settings.colors));
    let (sender, _exits) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::new(
            Some(crate::test_event_pressure::child_command(&[
                "--sleep", "30",
            ])),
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
    let initial = wait_for_bundle(&view, cx, |_| true);
    let foreground = Rgb {
        r: 0x11,
        g: 0x22,
        b: 0x33,
    };
    view.update(cx, |view, _| {
        let SessionState::Running(session) = &mut view.session else {
            panic!("session is running")
        };
        session
            .send(TerminalCommand::SetColors(sprite_term::ColorDefaults {
                base: Some(sprite_term::BaseColors {
                    foreground,
                    background: initial.render.default_background,
                }),
                ..Default::default()
            }))
            .unwrap();
    });
    let coloured = wait_for_bundle(&view, cx, |bundle| {
        bundle.render.default_foreground == foreground
    });
    assert!(coloured.generation > initial.generation);
    view.update(cx, |view, _| {
        let SessionState::Running(session) = &mut view.session else {
            panic!("session is running")
        };
        session
            .send(TerminalCommand::SetCursor(sprite_term::CursorDefaults {
                style: Some(sprite_term::CursorStyle::Bar),
                blink: Some(false),
            }))
            .unwrap();
    });
    let cursor = wait_for_bundle(&view, cx, |bundle| {
        bundle.render.cursor.style == sprite_term::CursorStyle::Bar
    });
    assert!(cursor.generation > coloured.generation);
    assert!(!cursor.render.cursor.blinking);
    assert_eq!(cursor.render.default_foreground, foreground);
}

#[test]
fn session_defaults_pair_fallbacks_and_preserve_configured_preferences() {
    let mut settings = crate::config::Settings::default();
    settings.colors.foreground = None;
    settings.colors.background = None;
    let defaults = theme::session_defaults(&settings);
    assert_eq!(
        defaults.fallback_colors,
        (unpack(FOREGROUND), unpack(BACKGROUND))
    );
    assert_eq!(
        defaults.colors.base,
        Some(sprite_term::BaseColors {
            foreground: unpack(FOREGROUND),
            background: unpack(BACKGROUND),
        })
    );

    let foreground = Rgb { r: 1, g: 2, b: 3 };
    settings.colors.foreground = Some(foreground);
    settings.colors.cursor = Some(foreground);
    settings.colors.palette = vec![(9, foreground)].into();
    settings.cursor.style = Some(sprite_term::CursorStyle::Underline);
    settings.cursor.blink = Some(false);
    let defaults = theme::session_defaults(&settings);
    assert_eq!(defaults.fallback_colors, (foreground, unpack(BACKGROUND)));
    assert_eq!(
        defaults.colors.base,
        Some(sprite_term::BaseColors {
            foreground,
            background: unpack(BACKGROUND),
        })
    );
    assert_eq!(defaults.colors.cursor, Some(foreground));
    assert_eq!(defaults.colors.palette, vec![(9, foreground)]);
    assert_eq!(
        defaults.cursor,
        sprite_term::CursorDefaults {
            style: Some(sprite_term::CursorStyle::Underline),
            blink: Some(false),
        }
    );
}

#[sprite_ui::test]
fn startup_and_reload_apply_identical_session_defaults(cx: &mut sprite_ui::TestAppContext) {
    let mut settings = crate::config::Settings::default();
    settings.colors.foreground = Some(Rgb {
        r: 11,
        g: 22,
        b: 33,
    });
    settings.colors.background = None;
    settings.colors.cursor = Some(Rgb {
        r: 44,
        g: 55,
        b: 66,
    });
    settings.colors.palette = vec![(
        9,
        Rgb {
            r: 77,
            g: 88,
            b: 99,
        },
    )]
    .into();
    settings.cursor.style = Some(sprite_term::CursorStyle::Bar);
    settings.cursor.blink = Some(false);
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    cx.set_global(crate::tokens::TokenRegistry::new(&settings.colors));
    let (sender, _exits) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::new(
            Some(crate::test_event_pressure::child_command(&[
                "--sleep", "30",
            ])),
            settings.clone(),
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
    let initial = wait_for_bundle(&view, cx, |_| true);
    let expected = theme::session_defaults(&settings);
    assert_eq!(
        initial.render.default_foreground,
        expected.fallback_colors.0
    );
    assert_eq!(
        initial.render.default_background,
        expected.fallback_colors.1
    );
    assert_eq!(initial.render.cursor_color, settings.colors.cursor);
    assert_eq!(initial.render.palette[9], settings.colors.palette[0].1);
    assert_eq!(initial.render.cursor.style, sprite_term::CursorStyle::Bar);
    assert!(!initial.render.cursor.blinking);
    view.update_in(cx, |view, window, cx| {
        view.apply_settings(&crate::config::Settings::default(), window, cx);
        view.apply_settings(&settings, window, cx);
    });
    let reloaded = wait_for_bundle(&view, cx, |bundle| {
        bundle.generation > initial.generation
            && bundle.render.default_foreground == initial.render.default_foreground
            && bundle.render.cursor.style == initial.render.cursor.style
    });
    assert_eq!(
        reloaded.render.default_foreground,
        initial.render.default_foreground
    );
    assert_eq!(
        reloaded.render.default_background,
        initial.render.default_background
    );
    assert_eq!(reloaded.render.cursor_color, initial.render.cursor_color);
    assert_eq!(reloaded.render.palette, initial.render.palette);
    assert_eq!(reloaded.render.cursor.style, initial.render.cursor.style);
    assert_eq!(
        reloaded.render.cursor.blinking,
        initial.render.cursor.blinking
    );
    view.update(cx, |view, _| {
        let SessionState::Running(session) =
            std::mem::replace(&mut view.session, SessionState::NeverStarted)
        else {
            panic!("session is running");
        };
        view.session = SessionState::Ended(session);
        assert_eq!(view.foreground(), sprite_term::ForegroundState::Idle);
        assert!(view.foreground_owner_group(std::process::id()).is_none());
        view.send(TerminalCommand::Input(vec![0]));
        assert!(view.status.is_none());
        assert!(view.begin_shutdown().is_some());
        assert!(view.begin_shutdown().is_none());
    });
}

#[sprite_ui::test]
fn fallback_titles_use_existing_blink_activity_and_close_checks_stay_live(
    cx: &mut sprite_ui::TestAppContext,
) {
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    cx.set_global(crate::tokens::TokenRegistry::new(&settings.colors));
    let exe = crate::test_event_pressure::child_program();
    let expected_program = crate::test_event_pressure::child_program_name();
    #[cfg(windows)]
    struct ShellDirCleanup(std::path::PathBuf);
    #[cfg(windows)]
    impl Drop for ShellDirCleanup {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }
    #[cfg(windows)]
    let (_shell_cleanup, shell_command) = {
        static NEXT_SHELL_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "sprite-shell-runner-{}-{}",
            std::process::id(),
            NEXT_SHELL_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sh_exe = dir.join("sh.exe");
        std::fs::copy(&exe, &sh_exe).unwrap();
        (
            ShellDirCleanup(dir),
            vec![
                sh_exe.into_os_string(),
                "--noecho".into(),
                "--emit".into(),
                "READY\\n".into(),
                "--shell-runner".into(),
            ],
        )
    };
    #[cfg(not(windows))]
    let shell_command: Vec<std::ffi::OsString> = vec!["/bin/sh".into(), "-i".into()];
    let launch_line = if cfg!(windows) {
        format!("\"{}\" --noecho --wait-line\r\n", exe.display())
    } else {
        format!("\"{}\" --noecho --wait-line\n", exe.display())
    };
    let stop_line = if cfg!(windows) {
        b"\r".to_vec()
    } else {
        b"\n".to_vec()
    };
    let (sender, _exits) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::new(
            Some(shell_command),
            settings,
            Vec::new(),
            None,
            PaneExit {
                sender,
                identity: (crate::tabs::TabId(0), crate::pane_tree::PaneId(0)),
            },
            window,
            cx,
        )
    });
    if cfg!(windows) {
        wait_for_bundle(&view, cx, |bundle| {
            bundle
                .pane
                .rows
                .iter()
                .any(|row| row.text.contains("READY"))
        });
    } else {
        wait_for_bundle(&view, cx, |_| true);
    }
    view.update(cx, |view, _| {
        view.send(TerminalCommand::SetCursor(sprite_term::CursorDefaults {
            style: None,
            blink: Some(false),
        }))
    });
    wait_for_bundle(&view, cx, |bundle| !bundle.render.cursor.blinking);
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let received = events.clone();
    let _subscription = cx.update(|_, cx| {
        cx.subscribe(&view, move |_, event: &sprite_pane::TitleChanged, _| {
            received.borrow_mut().push(event.0.clone());
        })
    });
    view.update(cx, |view, cx| {
        view.apply(
            crate::terminal_events::Effect::Title(Some("explicit".into())),
            cx,
        );
        view.send(TerminalCommand::Input(launch_line.clone().into_bytes()));
    });
    // Wait on the kernel condition without advancing GPUI's blink clock or delivering snapshots.
    let deadline = std::time::Instant::now() + crate::test_blocking_wait::watchdog();
    loop {
        if view.read_with(cx, |view, _| {
            view.foreground().program() == Some(expected_program)
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{expected_program} did not become the foreground job"
        );
        std::thread::yield_now();
    }
    cx.run_until_parked();
    let queries = FOREGROUND_QUERIES.with(|count| count.get());
    clock_beat(&view, cx);
    assert_eq!(
        FOREGROUND_QUERIES.with(|count| count.get()),
        queries,
        "explicit titles skip foreground lookups even on blink activity"
    );
    view.update(cx, |view, cx| {
        let queries = FOREGROUND_QUERIES.with(|count| count.get());
        assert_eq!(view.foreground().program(), Some(expected_program));
        assert_eq!(
            FOREGROUND_QUERIES.with(|count| count.get()),
            queries + 1,
            "the foreground is asked of live state, not the explicit display title"
        );
        assert!(view.foreground_owner_group(std::process::id()).is_none());
        view.apply(crate::terminal_events::Effect::Title(None), cx);
        assert_eq!(view.title().unwrap().as_ref(), expected_program);
    });
    assert_eq!(
        events
            .borrow()
            .iter()
            .map(|title| title.as_ref().map(|title| title.as_ref()))
            .collect::<Vec<_>>(),
        [Some("explicit"), Some(expected_program)]
    );
    let strings = TITLE_STRINGS.with(|count| count.get());
    clock_beat(&view, cx);
    assert_eq!(
        TITLE_STRINGS.with(|count| count.get()),
        strings,
        "unchanged fallback names reuse the cached display String"
    );
    assert_eq!(events.borrow().len(), 2);
    view.update(cx, |view, _| view.send(TerminalCommand::Input(stop_line)));
    let deadline = std::time::Instant::now() + crate::test_blocking_wait::watchdog();
    loop {
        if view.read_with(cx, |view, _| {
            view.foreground() == sprite_term::ForegroundState::Idle
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{expected_program} did not leave the foreground"
        );
        std::thread::yield_now();
    }
    clock_beat(&view, cx);
    view.read_with(cx, |view, _| {
        assert!(view.title().is_none());
    });
    // Isolate blink activity from shell output snapshots that may still be queued.
    view.update(cx, |view, _| view._snapshots = Task::ready(()));
    let generation = view.read_with(cx, |view, _| view.bundle.as_ref().unwrap().generation);
    view.update(cx, |view, _| {
        view.send(TerminalCommand::Input(launch_line.into_bytes()))
    });
    let deadline = std::time::Instant::now() + crate::test_blocking_wait::watchdog();
    loop {
        if view.read_with(cx, |view, _| {
            view.foreground().program() == Some(expected_program)
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "silent {expected_program} did not become the foreground job"
        );
        std::thread::yield_now();
    }
    clock_beat(&view, cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.title().unwrap().as_ref(), expected_program)
    });
    assert_eq!(
        view.read_with(cx, |view, _| view.bundle.as_ref().unwrap().generation),
        generation,
        "the window clock discovers a silent job without a new snapshot"
    );
    assert_eq!(
        events.borrow().last().unwrap().as_ref().unwrap().as_ref(),
        expected_program
    );
    assert!(
        !view.read_with(cx, |view, _| view.pane_focused()),
        "the clock found that title for a pane without Pane Focus"
    );
    #[cfg(windows)]
    {
        view.update(cx, |view, _| {
            view.send(TerminalCommand::Input(b"\r".to_vec()))
        });
        if let Some(handle) = view.update(cx, |view, _| view.begin_shutdown()) {
            handle.wait().ok();
        }
    }
}

#[sprite_ui::test]
fn closing_an_owned_terminal_unregisters_before_retained_handles_drop(
    cx: &mut sprite_ui::TestAppContext,
) {
    use crate::observation::broker::PaneSource;
    use crate::observation::panes::{PaneLink, WindowPanes};
    use crate::pane_tree::{PaneId, PaneTree};
    use crate::tabs::TabId;
    use sprite_ui::AppContext;
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    cx.set_global(crate::tokens::TokenRegistry::new(&settings.colors));
    let panes = WindowPanes::new();
    let (sender, _exits) = async_channel::unbounded();
    let (host, cx) = cx.add_window_view(|_, _| sprite_ui::EmptyView);
    let view = host.update_in(cx, |_, window, cx| {
        cx.new(|cx| {
            TerminalView::new(
                Some(crate::test_event_pressure::child_command(&["--cat"])),
                settings,
                Vec::new(),
                Some(PaneLink {
                    pane: PaneId(0),
                    tab: TabId(0),
                    panes: Arc::clone(&panes),
                }),
                PaneExit {
                    sender,
                    identity: (TabId(0), PaneId(0)),
                },
                window,
                cx,
            )
        })
    });
    let mut tree = PaneTree::new(PaneId(0), view.clone());
    assert_eq!(panes.panes().len(), 1);
    let pending = panes
        .begin(PaneId(0), sprite_term::HistoryLines::default())
        .unwrap();
    let closed = tree.close(PaneId(0)).unwrap();
    let cleanup = closed.update(cx, |view, _| {
        view.begin_shutdown().expect("first shutdown owns worker")
    });
    assert!(
        panes.panes().is_empty(),
        "closing must revoke command access while another handle lives"
    );
    assert!(
        panes
            .begin(PaneId(0), sprite_term::HistoryLines::default())
            .is_err()
    );
    assert!(
        pending.answer.try_recv().unwrap().is_err(),
        "pending capture is released immediately"
    );
    assert!(view.update(cx, |view, _| view.begin_shutdown()).is_none());
    cleanup.wait().unwrap();
    drop(closed);
    let weak = view.downgrade();
    drop(view);
    cx.run_until_parked();
    assert!(weak.upgrade().is_none());
    assert!(panes.panes().is_empty());
}

#[sprite_ui::test]
fn texture_budget_growth_restores_a_quiet_terminal_image(cx: &mut sprite_ui::TestAppContext) {
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    cx.set_global(crate::tokens::TokenRegistry::new(&settings.colors));
    let (sender, _exits) = async_channel::unbounded();
    #[cfg(not(windows))]
    let command = crate::test_event_pressure::child_command(&[
        "--emit",
        "\\033_Ga=T,f=32,s=1,v=1,i=1,q=2;/////w==\\033\\\\",
        "--sleep",
        "30",
    ]);
    #[cfg(windows)]
    let command = crate::test_event_pressure::child_command(&["--sleep", "30"]);
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::new(
            Some(command),
            settings.clone(),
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
    #[cfg(windows)]
    view.update(cx, |view, _| {
        view.inject_test_vt_output(b"\x1b_Ga=T,f=32,s=1,v=1,i=1,q=2;/////w==\x1b\\");
    });
    let initial = wait_for_bundle(&view, cx, |bundle| {
        bundle
            .graphics
            .as_ref()
            .is_some_and(|frame| frame.images.iter().any(|image| image.id == 1))
    });
    let image_generation = initial
        .graphics
        .as_ref()
        .unwrap()
        .images
        .iter()
        .find(|image| image.id == 1)
        .unwrap()
        .generation;
    view.update_in(cx, |view, window, cx| {
        assert!(view.textures.get(1, image_generation).is_some());
        let mut low = settings.clone();
        low.graphics.texture_bytes = crate::config::TextureBytes::new(0);
        view.apply_settings(&low, window, cx);
        assert!(view.textures.get(1, image_generation).is_none());
        view.apply_settings(&settings, window, cx);
        assert!(
            view.textures.get(1, image_generation).is_some(),
            "budget growth must replay the current pixels"
        );
        assert!(
            view.status.is_none(),
            "a recovered image must clear its budget warning"
        );
        view.apply_settings(&low, window, cx);
        view.status = Some("unrelated terminal failure".into());
        view.apply_settings(&settings, window, cx);
        assert_eq!(view.status, Some("unrelated terminal failure".into()));
        assert_eq!(view.bundle.as_ref().unwrap().generation, initial.generation);
    });
}

#[sprite_ui::test]
fn explicit_application_command_receives_sprite_terminal_identity(
    cx: &mut sprite_ui::TestAppContext,
) {
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    cx.set_global(crate::tokens::TokenRegistry::new(&settings.colors));
    let (sender, _exits) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::new(
            Some(crate::test_event_pressure::child_command(&[
                "--print-identity-short",
                "--sleep",
                "30",
            ])),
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
    let bundle = wait_for_bundle(&view, cx, |b| {
        let has_ident = b.pane.rows.iter().any(|row| row.text.contains("IDENT:"));
        #[cfg(unix)]
        let has_terminfo = b
            .pane
            .rows
            .iter()
            .any(|row| row.text.contains("TERMINFO_OK"));
        #[cfg(not(unix))]
        let has_terminfo = true;
        has_ident && has_terminfo
    });
    let text = bundle
        .pane
        .rows
        .iter()
        .map(|row| row.text.as_ref())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("IDENT:xterm-ghostty:Sprite:truecolor"),
        "explicit child identity: {text}"
    );
    #[cfg(unix)]
    assert!(
        text.contains("TERMINFO_OK"),
        "explicit child can find bundled terminfo: {text}"
    );
}

#[sprite_ui::test]
fn native_ime_ranges_use_utf16(cx: &mut sprite_ui::TestAppContext) {
    use sprite_ui::{ElementInputHandler, InputHandler};
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings));
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::failed("probe".into(), ".SystemUIFont".into(), window, cx)
    });
    let mut handler = ElementInputHandler::new(sprite_ui::Bounds::default(), view.clone());
    cx.update(|window, cx| {
        for (text, units) in [
            ("abc", 3),
            ("é", 1),
            ("日本", 2),
            ("a😀é", 4),
            ("😀", 2),
            ("e\u{301}", 2),
            ("a😀日e\u{301}", 6),
        ] {
            handler.replace_and_mark_text_in_range(None, text, None, window, cx);
            assert_eq!(
                handler
                    .selected_text_range(false, window, cx)
                    .unwrap()
                    .range,
                units..units
            );
            assert_eq!(handler.marked_text_range(window, cx).unwrap(), 0..units);
        }
        handler.replace_and_mark_text_in_range(None, "", None, window, cx);
        assert_eq!(handler.marked_text_range(window, cx), None);
        handler.unmark_text(window, cx);
        assert_eq!(
            handler
                .selected_text_range(false, window, cx)
                .unwrap()
                .range,
            0..0
        );
        assert_eq!(handler.marked_text_range(window, cx), None);
    });
}

#[sprite_ui::test]
fn pointer_events_preserve_buttons_modifiers_and_buttonless_motion(
    cx: &mut sprite_ui::TestAppContext,
) {
    use sprite_ui::{Modifiers, MouseButton};
    let expected = "\x1b[<59;2;2M\x1b[<24;2;2M\x1b[<56;3;2M\x1b[<24;3;2m\x1b[<25;2;2M\x1b[<57;3;2M\x1b[<25;3;2m\x1b[<26;2;2M\x1b[<58;3;2M\x1b[<26;3;2m";
    let count = (expected.len() + 1).to_string();
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    let (sender, _exits) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::new(
            Some(crate::test_event_pressure::child_command(&[
                "--raw-noecho",
                "--emit",
                "\\033[?1003h\\033[?1006hREADY\\r\\n",
                "--wait-line",
                "--emit",
                "CAPTURING\\r\\n",
                "--hex-read-compact",
                &count,
                "--emit",
                "\\r\\nDONE\\r\\n",
                "--sleep",
                "30",
            ])),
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
        wait_for_bundle(&view, cx, |bundle| {
            bundle
                .pane
                .rows
                .iter()
                .any(|row| row.text.contains("READY"))
        });
        cx.update(|window, cx| {
            window.activate_window();
            window.refresh();
            window.draw(cx);
        });
        let (start, end) = view.read_with(cx, |view, _| {
            let origin = view.content_origin.unwrap_or(view.origin);
            let width = view.metrics.width();
            let height = view.metrics.height();
            (
                sprite_ui::point(origin.x + width * 1.5, origin.y + height * 1.5),
                sprite_ui::point(origin.x + width * 2.5, origin.y + height * 1.5),
            )
        });
        view.update(cx, |view, _| {
            view.send(TerminalCommand::Input(b"GO\n".to_vec()))
        });
        wait_for_bundle(&view, cx, |bundle| {
            bundle
                .pane
                .rows
                .iter()
                .any(|row| row.text.contains("CAPTURING"))
        });
        // Readiness must not expire the capture before the first event is sent.
        crate::test_blocking_wait::pause(std::time::Duration::from_millis(600));
        let modifiers = Modifiers {
            alt: true,
            control: true,
            ..Default::default()
        };
        cx.simulate_mouse_move(start, None, modifiers);
        view.read_with(cx, |v, _| {
            assert!(
                v.status.as_ref().is_none_or(|s| !s.contains(BUSY_STATUS)),
                "fixture refused its first motion: {:?}",
                v.status
            )
        });
        for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
            cx.simulate_mouse_down(start, button, modifiers);
            cx.simulate_mouse_move(end, Some(button), modifiers);
            cx.simulate_mouse_up(end, button, modifiers);
        }
        // An ordered end marker makes missing or extra input visible without a quiet-period timer.
        view.update(cx, |view, _| {
            assert!(view.submit(TerminalCommand::Input(vec![0])));
        });
        let bundle = wait_for_bundle(&view, cx, |bundle| {
            bundle.pane.rows.iter().any(|row| row.text.contains("DONE"))
        });
        let text: String = bundle.pane.rows.iter().map(|row| row.text.trim()).collect();
        let actual = text
            .split("CAPTURING")
            .nth(1)
            .unwrap()
            .split("DONE")
            .next()
            .unwrap();
        let expected: String = expected
            .bytes()
            .chain(std::iter::once(0))
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(actual, expected);
        view.read_with(cx, |view, _| {
            assert!(view.drag.is_none());
            assert_eq!(
                view.hovered_cell,
                Some(sprite_term::CellPosition { row: 1, column: 1 })
            );
        });
    }));
    if let Some(cleanup) = view.update(cx, |view, _| view.begin_shutdown()) {
        cleanup.wait().unwrap();
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[sprite_ui::test]
fn pointer_selection_keeps_shift_override_and_click_drag_semantics(
    cx: &mut sprite_ui::TestAppContext,
) {
    use sprite_ui::{Modifiers, MouseButton};
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    let (sender, _exits) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::new(
            Some(crate::test_event_pressure::child_command(&[
                "--noecho",
                "--emit",
                "SELECTABLE",
                "--wait-line",
                "--raw-noecho",
                "--emit",
                "\\033[?1003h\\033[?1006h",
                "--hex-read-compact-timeout-tagged",
                "1",
                "500",
                "\\r\\nMOUSE:",
                ":END\\r\\n",
                "--sleep",
                "30",
            ])),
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
        wait_for_bundle(&view, cx, |bundle| {
            bundle
                .pane
                .rows
                .iter()
                .any(|row| row.text.contains("SELECTABLE"))
        });
        cx.update(|window, cx| {
            window.activate_window();
            window.refresh();
            window.draw(cx);
        });
        let (start, end) = view.read_with(cx, |view, _| {
            let origin = view.content_origin.unwrap_or(view.origin);
            let width = view.metrics.width();
            let height = view.metrics.height();
            (
                sprite_ui::point(origin.x + width * 1.5, origin.y + height * 0.5),
                sprite_ui::point(origin.x + width * 3.5, origin.y + height * 0.5),
            )
        });
        for reporting in [false, true] {
            if reporting {
                view.update(cx, |view, _| {
                    view.send(TerminalCommand::Input(b"GO\n".to_vec()))
                });
                wait_for_bundle(&view, cx, |bundle| bundle.render.mouse_tracking);
            }
            let modifiers = Modifiers {
                shift: reporting,
                ..Default::default()
            };
            cx.simulate_mouse_down(start, MouseButton::Left, modifiers);
            view.read_with(cx, |view, _| {
                assert!(view.drag.is_some_and(|drag| !drag.moved))
            });
            cx.simulate_mouse_up(start, MouseButton::Left, modifiers);
            view.read_with(cx, |view, _| assert!(view.drag.is_none()));
            cx.simulate_mouse_down(start, MouseButton::Left, modifiers);
            cx.simulate_mouse_move(end, Some(MouseButton::Left), modifiers);
            view.read_with(cx, |view, _| {
                assert!(view.drag.is_some_and(|drag| drag.moved))
            });
            cx.simulate_mouse_up(end, MouseButton::Left, modifiers);
            let bundle = wait_for_bundle(&view, cx, |bundle| {
                bundle
                    .render
                    .rows
                    .iter()
                    .any(|row| row.cells.iter().any(|cell| cell.selected))
            });
            assert!(bundle.render.rows[0].cells.iter().any(|cell| cell.selected));
            view.read_with(cx, |view, _| assert!(view.drag.is_none()));
        }
        let bundle = wait_for_bundle(&view, cx, |bundle| {
            bundle.pane.rows.iter().any(|row| row.text.contains(":END"))
        });
        assert!(
            bundle
                .pane
                .rows
                .iter()
                .any(|row| row.text.contains("MOUSE::END")),
            "Shift selection must not report bytes to the child"
        );
    }));
    if let Some(cleanup) = view.update(cx, |view, _| view.begin_shutdown()) {
        cleanup.wait().unwrap();
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[sprite_ui::test]
fn dragging_above_the_grid_scrolls_history_and_extends_selection(
    cx: &mut sprite_ui::TestAppContext,
) {
    use sprite_ui::{Modifiers, MouseButton};
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    let (sender, _exits) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::new(
            Some(crate::test_event_pressure::child_command(&[
                "--seq", "1", "100", "--sleep", "30",
            ])),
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
        let before = wait_for_bundle(&view, cx, |bundle| {
            bundle.pane.rows.iter().any(|row| row.text.contains("100"))
        });
        focus_and_draw(&view, cx);
        let (start, above) = view.read_with(cx, |view, _| {
            let origin = view.content_origin.unwrap_or(view.origin);
            let height = view.metrics.height();
            let width = view.metrics.width();
            (
                sprite_ui::point(origin.x + width * 0.5, origin.y + height * 0.5),
                sprite_ui::point(origin.x + width * 0.5, origin.y - height * 2.0),
            )
        });
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(above, Some(MouseButton::Left), Modifiers::default());
        view.read_with(cx, |view, _| {
            assert!(
                view.drag.is_some_and(|drag| drag.moved),
                "drag did not reach the pane"
            );
            assert!(view.edge_scroll_target.is_some(), "edge was not armed");
        });
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
        let after = wait_for_bundle(&view, cx, |bundle| {
            bundle.pane.rows[0].text != before.pane.rows[0].text
        });
        assert!(after.render.rows[0].cells.iter().any(|cell| cell.selected));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
        let continued = wait_for_bundle(&view, cx, |bundle| {
            bundle.pane.rows[0].text != after.pane.rows[0].text
        });
        assert!(
            continued.render.rows[0]
                .cells
                .iter()
                .any(|cell| cell.selected)
        );
        let below = view.read_with(cx, |view, _| {
            let origin = view.content_origin.unwrap_or(view.origin);
            let height = view.metrics.height();
            let rows = view.size.unwrap().rows();
            sprite_ui::point(start.x, origin.y + height * (f32::from(rows) + 2.0))
        });
        cx.simulate_mouse_move(below, Some(MouseButton::Left), Modifiers::default());
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
        let reversed = wait_for_bundle(&view, cx, |bundle| {
            bundle.render.viewport.offset > continued.render.viewport.offset
        });
        cx.simulate_mouse_move(start, Some(MouseButton::Left), Modifiers::default());
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(300));
        cx.run_until_parked();
        let stopped = view.read_with(cx, |view, _| view.bundle.clone().unwrap());
        assert_eq!(stopped.pane.rows[0].text, reversed.pane.rows[0].text);
        cx.simulate_mouse_up(start, MouseButton::Left, Modifiers::default());
    }));
    if let Some(cleanup) = view.update(cx, |view, _| view.begin_shutdown()) {
        cleanup.wait().unwrap();
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[sprite_ui::test]
fn dragging_below_the_grid_scrolls_toward_live_output_until_release(
    cx: &mut sprite_ui::TestAppContext,
) {
    use sprite_ui::{Modifiers, MouseButton};
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    let (sender, _exits) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::new(
            Some(crate::test_event_pressure::child_command(&[
                "--seq", "1", "100", "--sleep", "30",
            ])),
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
        let live = wait_for_bundle(&view, cx, |bundle| {
            bundle.pane.rows.iter().any(|row| row.text.contains("100"))
        });
        view.update(cx, |view, _| {
            view.send(TerminalCommand::Scroll(sprite_term::Scroll::Delta(-5)))
        });
        let before = wait_for_bundle(&view, cx, |bundle| {
            bundle.pane.rows[0].text != live.pane.rows[0].text
        });
        focus_and_draw(&view, cx);
        let (start, below) = view.read_with(cx, |view, _| {
            let origin = view.content_origin.unwrap_or(view.origin);
            let height = view.metrics.height();
            let width = view.metrics.width();
            let rows = view.size.unwrap().rows();
            (
                sprite_ui::point(
                    origin.x + width * 0.5,
                    origin.y + height * (f32::from(rows) - 0.5),
                ),
                sprite_ui::point(
                    origin.x + width * 0.5,
                    origin.y + height * (f32::from(rows) + 2.0),
                ),
            )
        });
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(below, Some(MouseButton::Left), Modifiers::default());
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
        let after = wait_for_bundle(&view, cx, |bundle| {
            bundle.pane.rows[0].text != before.pane.rows[0].text
        });
        assert!(
            after
                .render
                .rows
                .last()
                .unwrap()
                .cells
                .iter()
                .any(|cell| cell.selected)
        );
        cx.simulate_mouse_up(below, MouseButton::Left, Modifiers::default());
        view.read_with(cx, |view, _| {
            assert!(view.drag.is_none());
            assert!(view.edge_scroll_target.is_none());
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(300));
        cx.run_until_parked();
        let stopped = view.read_with(cx, |view, _| view.bundle.clone().unwrap());
        assert_eq!(stopped.pane.rows[0].text, after.pane.rows[0].text);
    }));
    if let Some(cleanup) = view.update(cx, |view, _| view.begin_shutdown()) {
        cleanup.wait().unwrap();
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[sprite_ui::test]
fn buttonless_reporting_preserves_hyperlink_hover_and_owns_plain_clicks(
    cx: &mut sprite_ui::TestAppContext,
) {
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    let (sender, _exits) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| TerminalView::new(
        Some(crate::test_event_pressure::child_command(&[
            "--noecho",
            "--emit",
            "\\033[?1003h\\033[?1006h\\033]8;;https://example.com\\007https://example.com\\033]8;;\\007",
            "--sleep",
            "30",
        ])), settings,
        Vec::new(), None, PaneExit { sender, identity: (crate::tabs::TabId(1), crate::pane_tree::PaneId(1)) }, window, cx,
    ));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for_bundle(&view, cx, |bundle| {
            bundle
                .pane
                .rows
                .iter()
                .any(|row| row.text.contains("https://example.com"))
        });
        cx.update(|window, cx| {
            window.activate_window();
            window.refresh();
            window.draw(cx);
        });
        let (start, inside, outside) = view.read_with(cx, |view, _| {
            let origin = view.content_origin.unwrap_or(view.origin);
            let width = view.metrics.width();
            let height = view.metrics.height();
            (
                sprite_ui::point(origin.x + width * 0.5, origin.y + height * 0.5),
                sprite_ui::point(origin.x + width * 1.5, origin.y + height * 0.5),
                sprite_ui::point(origin.x + width * 22.5, origin.y + height * 0.5),
            )
        });
        cx.simulate_mouse_move(start, None, sprite_ui::Modifiers::default());
        let executor = cx.executor();
        executor.allow_parking();
        executor.block_test(crate::test_blocking_wait::condition(
            &view,
            cx,
            |view, _| view.hovered_link.is_some(),
        ));
        let link = view.read_with(cx, |view, _| view.hovered_link);
        cx.simulate_mouse_move(inside, None, sprite_ui::Modifiers::default());
        // If ConPTY delivered a fresh snapshot generation between the two moves,
        // `on_mouse_move` invalidates the stale-generation cache and kicks off an
        // async re-query for the same link; otherwise hover stays populated inline.
        let generation_advanced = view.read_with(cx, |view, _| {
            link.map(|(generation, _)| generation)
                != view.bundle.as_ref().map(|bundle| bundle.generation)
        });
        if generation_advanced {
            executor.block_test(crate::test_blocking_wait::condition(
                &view,
                cx,
                |view, _| view.hovered_link.is_some(),
            ));
        }
        view.read_with(cx, |view, _| {
            let (generation, span) = view
                .hovered_link
                .expect("moving inside the link preserves hover");
            assert_eq!(Some(span), link.map(|(_, span)| span));
            assert_eq!(generation, view.bundle.as_ref().unwrap().generation);
        });
        cx.simulate_mouse_move(outside, None, sprite_ui::Modifiers::default());
        view.read_with(cx, |view, _| assert!(view.hovered_link.is_none()));
        cx.simulate_mouse_down(
            start,
            sprite_ui::MouseButton::Left,
            sprite_ui::Modifiers::default(),
        );
        assert!(
            cx.opened_url().is_none(),
            "plain link opens only on release"
        );
        cx.simulate_mouse_up(
            start,
            sprite_ui::MouseButton::Left,
            sprite_ui::Modifiers::default(),
        );
        wait_for_view(&view, cx, |view| view.pending_link_click.is_none());
        assert!(
            cx.opened_url().is_none(),
            "the program owns ordinary reported clicks"
        );
        let modifiers = sprite_ui::Modifiers {
            control: cfg!(target_os = "windows"),
            platform: !cfg!(target_os = "windows"),
            ..Default::default()
        };
        cx.simulate_mouse_down(start, sprite_ui::MouseButton::Left, modifiers);
        cx.simulate_mouse_up(start, sprite_ui::MouseButton::Left, modifiers);
        wait_for_view(&view, cx, |view| view.pending_link_click.is_none());
        assert_eq!(cx.opened_url().as_deref(), Some("https://example.com"));
    }));
    if let Some(cleanup) = view.update(cx, |view, _| view.begin_shutdown()) {
        cleanup.wait().unwrap();
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

/// Waits for the outstanding hover answer by polling, not by condition: an
/// answer that changes nothing no longer notifies, and a notification-driven
/// condition would never wake for it.
fn settle_hover(view: &sprite_ui::Entity<TerminalView>, cx: &mut sprite_ui::VisualTestContext) {
    let deadline = std::time::Instant::now() + crate::test_blocking_wait::watchdog();
    loop {
        cx.run_until_parked();
        if view.read_with(cx, |view, _| view.hover_request.is_none()) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the hover answer did not arrive"
        );
        std::thread::yield_now();
    }
}

#[sprite_ui::test]
fn hover_link_requests_and_repaints_follow_only_real_changes(cx: &mut sprite_ui::TestAppContext) {
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    let (sender, _exits) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::new(
            Some(crate::test_event_pressure::child_command(&[
                "--noecho",
                "--emit",
                "\\033]8;;https://example.com\\007https://example.com\\033]8;;\\007\\r\\nREADY\\r\\n",
                "--wait-line",
                "--emit-rows-stepped",
                "5",
                "50",
                "--emit",
                "\\033[4;1HQUIET",
                "--wait-line",
                "--emit",
                "\\033[1;10HCHANGED",
                "--sleep",
                "30",
            ])),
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
    let requests = || HOVER_LINK_REQUESTS.with(|count| count.get());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for_bundle(&view, cx, |bundle| {
            bundle
                .pane
                .rows
                .iter()
                .any(|row| row.text.contains("READY"))
        });
        cx.update(|window, cx| {
            window.activate_window();
            window.refresh();
            window.draw(cx);
        });
        // The first frame fits the grid to the window, and that resize
        // redraws every row; it has to land before the hover is taken.
        let sized = view.read_with(cx, |view, _| view.size);
        wait_for_bundle(&view, cx, |bundle| {
            sized.is_none_or(|size| bundle.render.size == size)
        });
        let (on_link, along_link, plain, beside) = view.read_with(cx, |view, _| {
            let origin = view.content_origin.unwrap_or(view.origin);
            let width = view.metrics.width();
            let height = view.metrics.height();
            (
                sprite_ui::point(origin.x + width * 0.5, origin.y + height * 0.5),
                sprite_ui::point(origin.x + width * 1.5, origin.y + height * 0.5),
                sprite_ui::point(origin.x + width * 30.5, origin.y + height * 10.5),
                sprite_ui::point(origin.x + width * 31.5, origin.y + height * 10.5),
            )
        });
        let executor = cx.executor();
        executor.allow_parking();
        cx.simulate_mouse_move(on_link, None, sprite_ui::Modifiers::default());
        executor.block_test(crate::test_blocking_wait::condition(
            &view,
            cx,
            |view, _| view.hovered_link.is_some() && view.hover_request.is_none(),
        ));
        let before = requests();
        let generation = view.read_with(cx, |view, _| view.bundle.as_ref().unwrap().generation);

        // Output on other rows: the snapshots arrive, the link under the
        // pointer is not asked about again, and it stays drawn. The pointer
        // has moved along the link since its first cell was asked about.
        cx.simulate_mouse_move(along_link, None, sprite_ui::Modifiers::default());
        view.update(cx, |view, _| {
            view.send(TerminalCommand::Input(b"GO\n".to_vec()))
        });
        let quiet = wait_for_bundle(&view, cx, |bundle| {
            bundle
                .pane
                .rows
                .iter()
                .any(|row| row.text.contains("QUIET"))
        });
        assert!(
            quiet.generation > generation,
            "output elsewhere produced snapshots"
        );
        assert_eq!(
            requests(),
            before,
            "snapshots that leave the hovered row alone must not re-request its link"
        );
        view.read_with(cx, |view, _| {
            let (stamped, _) = view.hovered_link.expect("the link stays hovered");
            assert_eq!(
                stamped,
                view.bundle.as_ref().unwrap().generation,
                "the kept answer is restamped so the painter still draws it"
            );
        });

        // Output on the hovered row: its link is asked about again.
        view.update(cx, |view, _| {
            view.send(TerminalCommand::Input(b"GO\n".to_vec()))
        });
        wait_for_bundle(&view, cx, |bundle| {
            bundle.pane.rows[0].text.contains("CHANGED")
        });
        executor.block_test(crate::test_blocking_wait::condition(
            &view,
            cx,
            |view, _| view.hover_request.is_none() && view.hovered_link.is_some(),
        ));
        assert!(
            requests() > before,
            "a change to the hovered row re-requests its link"
        );

        // Leaving the link un-draws it at once. A pane is a cached view, so
        // nothing else would redraw it: without a notify here the underline
        // stays until the pane next changes.
        let left = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let counter = left.clone();
        let observer =
            cx.update(|_, cx| cx.observe(&view, move |_, _| counter.set(counter.get() + 1)));
        cx.simulate_mouse_move(plain, None, sprite_ui::Modifiers::default());
        view.read_with(cx, |view, _| {
            assert!(view.hovered_link.is_none(), "the link is no longer hovered")
        });
        assert!(
            left.get() > 0,
            "leaving a link repaints the pane before any answer arrives"
        );
        drop(observer);

        // Two plain cells in turn: the second answer agrees with the first,
        // so it must not repaint.
        settle_hover(&view, cx);
        let notified = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let counter = notified.clone();
        let _observer =
            cx.update(|_, cx| cx.observe(&view, move |_, _| counter.set(counter.get() + 1)));
        let asked = requests();
        cx.simulate_mouse_move(beside, None, sprite_ui::Modifiers::default());
        assert_eq!(
            requests(),
            asked + 1,
            "moving to another cell asks about it"
        );
        settle_hover(&view, cx);
        assert_eq!(
            notified.get(),
            0,
            "an answer that changes nothing must not repaint"
        );
    }));
    if let Some(cleanup) = view.update(cx, |view, _| view.begin_shutdown()) {
        cleanup.wait().unwrap();
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[sprite_ui::test]
fn native_commit_without_preedit_reaches_actual_pty(cx: &mut sprite_ui::TestAppContext) {
    use sprite_ui::{ElementInputHandler, InputHandler};
    let expected = "日本😀aaa";
    let count = (expected.len() + 1).to_string();
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    let (sender, _exits) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::new(
            Some(crate::test_event_pressure::child_command(&[
                "--raw-noecho",
                "--emit",
                "READY\\r\\n",
                "--hex-read-compact",
                &count,
                "--emit",
                "\\r\\nDONE\\r\\n",
                "--sleep",
                "30",
            ])),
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
        wait_for_bundle(&view, cx, |b| {
            b.pane.rows.iter().any(|r| r.text.contains("READY"))
        });
        let mut handler = ElementInputHandler::new(sprite_ui::Bounds::default(), view.clone());
        cx.update(|window, cx| {
            for text in ["日本", "😀", "a", "a", "a"] {
                handler.replace_text_in_range(None, text, window, cx);
            }
        });
        // An ordered end marker makes missing or extra input visible without a quiet-period timer.
        view.update(cx, |view, _| {
            assert!(view.submit(TerminalCommand::Input(vec![0])));
        });
        let bundle = wait_for_bundle(&view, cx, |b| {
            b.pane.rows.iter().any(|r| r.text.contains("DONE"))
        });
        let text = bundle
            .pane
            .rows
            .iter()
            .map(|r| r.text.as_ref())
            .collect::<Vec<_>>()
            .join("\n");
        let hex = expected
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .chain(std::iter::once("00".to_owned()))
            .collect::<String>();
        assert!(text.contains(&hex), "native commits at PTY: {text}");
    }));
    if let Some(cleanup) = view.update(cx, |view, _| view.begin_shutdown()) {
        cleanup.wait().unwrap();
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[sprite_ui::test]
fn ordinary_key_fallback_preserves_enhanced_protocol_and_native_identical_commit(
    cx: &mut sprite_ui::TestAppContext,
) {
    use sprite_ui::{ElementInputHandler, InputHandler, Keystroke};
    let expected = "\x1b[97ua";
    let count = (expected.len() + 1).to_string();
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    let (sender, _exits) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::new(
            Some(crate::test_event_pressure::child_command(&[
                "--raw-noecho",
                "--emit",
                "\\033[>8uREADY\\r\\n",
                "--hex-read-compact",
                &count,
                "--emit",
                "\\r\\nDONE\\r\\n",
                "--sleep",
                "30",
            ])),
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
        wait_for_bundle(&view, cx, |b| {
            b.pane.rows.iter().any(|r| r.text.contains("READY"))
        });
        // Readiness must not expire the capture before the first key is sent.
        crate::test_blocking_wait::pause(std::time::Duration::from_millis(600));
        view.update_in(cx, |view, window, _| window.focus(&view.focus));
        cx.update(|window, cx| {
            window.activate_window();
            window.refresh();
            window.draw(cx);
            window.dispatch_keystroke(
                Keystroke {
                    key: "a".into(),
                    key_char: Some("a".into()),
                    modifiers: Default::default(),
                },
                cx,
            );
        });
        let mut handler = ElementInputHandler::new(sprite_ui::Bounds::default(), view.clone());
        cx.update(|window, cx| {
            handler.replace_text_in_range(None, "a", window, cx);
        });
        // An ordered end marker makes missing or extra input visible without a quiet-period timer.
        view.update(cx, |view, _| {
            assert!(view.submit(TerminalCommand::Input(vec![0])));
        });
        let bundle = wait_for_bundle(&view, cx, |b| {
            b.pane.rows.iter().any(|r| r.text.contains("DONE"))
        });
        let text: String = bundle.pane.rows.iter().map(|r| r.text.trim()).collect();
        let actual = text
            .split("READY")
            .nth(1)
            .unwrap()
            .split("DONE")
            .next()
            .unwrap();
        let hex = expected
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .chain(std::iter::once("00".to_owned()))
            .collect::<String>();
        assert_eq!(
            actual, hex,
            "one encoded key and one independent identical commit"
        );
    }));
    if let Some(cleanup) = view.update(cx, |view, _| view.begin_shutdown()) {
        cleanup.wait().unwrap();
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
#[sprite_ui::test]
fn ordinary_repeated_shift_unicode_keys_and_delayed_native_ascii_are_not_doubled(
    cx: &mut sprite_ui::TestAppContext,
) {
    use sprite_ui::{ElementInputHandler, InputHandler, Keystroke};
    let expected = "aaAé a";
    let count = (expected.len() + 1).to_string();
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    let (sender, _exits) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::new(
            Some(crate::test_event_pressure::child_command(&[
                "--raw-noecho",
                "--emit",
                "READY\\r\\n",
                "--hex-read-compact",
                &count,
                "--emit",
                "\\r\\nDONE\\r\\n",
                "--sleep",
                "30",
            ])),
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
        wait_for_bundle(&view, cx, |b| {
            b.pane.rows.iter().any(|r| r.text.contains("READY"))
        });
        view.update_in(cx, |view, window, _| window.focus(&view.focus));
        cx.update(|window, cx| {
            window.activate_window();
            window.refresh();
            window.draw(cx);
            for (key, text, shift) in [
                ("a", "a", false),
                ("a", "a", false),
                ("a", "A", true),
                ("é", "é", false),
                ("space", " ", false),
            ] {
                window.dispatch_keystroke(
                    Keystroke {
                        key: key.into(),
                        key_char: Some(text.into()),
                        modifiers: sprite_ui::Modifiers {
                            shift,
                            ..Default::default()
                        },
                    },
                    cx,
                );
            }
        });
        let mut handler = ElementInputHandler::new(sprite_ui::Bounds::default(), view.clone());
        cx.update(|window, cx| {
            handler.replace_text_in_range(None, "a", window, cx);
        });
        // An ordered end marker makes missing or extra input visible without a quiet-period timer.
        view.update(cx, |view, _| {
            assert!(view.submit(TerminalCommand::Input(vec![0])));
        });
        let bundle = wait_for_bundle(&view, cx, |b| {
            b.pane.rows.iter().any(|r| r.text.contains("DONE"))
        });
        let text: String = bundle.pane.rows.iter().map(|r| r.text.trim()).collect();
        let actual = text
            .split("READY")
            .nth(1)
            .unwrap()
            .split("DONE")
            .next()
            .unwrap();
        let hex = expected
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .chain(std::iter::once("00".to_owned()))
            .collect::<String>();
        assert_eq!(
            actual, hex,
            "ordinary keys appear once each; identical later native commit remains independent"
        );
    }));
    if let Some(cleanup) = view.update(cx, |view, _| view.begin_shutdown()) {
        cleanup.wait().unwrap();
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[derive(Default)]
struct DefaultTextClient(Vec<String>);

impl sprite_ui::EntityInputHandler for DefaultTextClient {
    fn text_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<sprite_ui::UTF16Selection> {
        None
    }
    fn marked_text_range(
        &mut self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        None
    }
    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}
    fn replace_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.0.push(text.into());
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        _: &str,
        _: Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }
    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: sprite_ui::Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<sprite_ui::Bounds<Pixels>> {
        None
    }
    fn character_index_for_point(
        &mut self,
        _: sprite_ui::Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[sprite_ui::test]
fn gpui_default_client_forwards_key_fallback_through_element_bridge(
    cx: &mut sprite_ui::TestAppContext,
) {
    use sprite_ui::{AppContext, ElementInputHandler, InputHandler};
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings));
    let (_view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::failed("probe".into(), ".SystemUIFont".into(), window, cx)
    });
    let client = cx.new(|_| DefaultTextClient::default());
    let mut handler = ElementInputHandler::new(sprite_ui::Bounds::default(), client.clone());
    cx.update(|window, cx| {
        handler.replace_text_in_range_from_key(None, "a", window, cx);
        handler.replace_text_in_range(None, "a", window, cx);
    });
    client.read_with(cx, |client, _| assert_eq!(client.0, ["a", "a"]));
}

/// The centre of a viewport cell, in window coordinates.
fn cell_center(
    view: &sprite_ui::Entity<TerminalView>,
    cx: &mut sprite_ui::VisualTestContext,
    row: usize,
    column: usize,
) -> sprite_ui::Point<sprite_ui::Pixels> {
    view.read_with(cx, |view, _| {
        let origin = view.content_origin.unwrap_or(view.origin);
        sprite_ui::point(
            origin.x + view.metrics.width() * (column as f32 + 0.5),
            origin.y + view.metrics.height() * (row as f32 + 0.5),
        )
    })
}

/// A screen the worker produces more than a second after the wait began is
/// still waited for. GPUI's own `condition` gives up after one second, which a
/// debug build on a loaded runner can outlast with nothing wrong.
#[sprite_ui::test]
fn a_screen_that_takes_longer_than_a_second_is_still_waited_for(
    cx: &mut sprite_ui::TestAppContext,
) {
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    let (sender, _exits) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::new(
            Some(crate::test_event_pressure::child_command(&[
                "--noecho",
                "--sleep",
                "2",
                "--emit",
                "LATE-MARK",
                "--sleep",
                "300",
            ])),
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
        wait_for_bundle(&view, cx, |bundle| {
            bundle
                .pane
                .rows
                .iter()
                .any(|row| row.text.contains("LATE-MARK"))
        });
    }));
    if let Some(cleanup) = view.update(cx, |view, _| view.begin_shutdown()) {
        cleanup.wait().unwrap();
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[sprite_ui::test]
fn a_drag_extends_from_the_pressed_content_after_output_scrolls(
    cx: &mut sprite_ui::TestAppContext,
) {
    use sprite_ui::{Modifiers, MouseButton};
    let settings = crate::config::Settings::default();
    cx.set_global(crate::config::ActiveSettings(settings.clone()));
    let (sender, _exits) = async_channel::unbounded();
    let (view, cx) = cx.add_window_view(|window, cx| {
        TerminalView::new(
            Some(crate::test_event_pressure::child_command(&[
                "--noecho",
                "--seq",
                "1",
                "300",
                "--emit",
                "ANCHOR-TEXT\\nREADY",
                "--wait-line",
                "--emit",
                "\\nafter-1\\nafter-2\\nafter-3",
                "--sleep",
                "30",
            ])),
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
        let row_of = |bundle: &SnapshotBundle, text: &str| {
            bundle
                .pane
                .rows
                .iter()
                .position(|row| row.text.trim_end() == text)
        };
        let before = wait_for_bundle(&view, cx, |bundle| {
            bundle
                .pane
                .rows
                .iter()
                .any(|row| row.text.trim_end() == "READY")
        });
        let pressed_row = row_of(&before, "ANCHOR-TEXT").expect("the anchor line is on screen");
        cx.update(|window, cx| {
            window.activate_window();
            window.refresh();
            window.draw(cx);
        });
        let press = cell_center(&view, cx, pressed_row, 0);
        cx.simulate_mouse_down(press, MouseButton::Left, Modifiers::default());
        view.update(cx, |view, _| {
            view.send(TerminalCommand::Input(b"go\n".to_vec()))
        });
        let after = wait_for_bundle(&view, cx, |bundle| {
            bundle
                .pane
                .rows
                .iter()
                .any(|row| row.text.trim_end() == "after-3")
        });
        let moved_row = row_of(&after, "ANCHOR-TEXT").expect("the anchor line is still on screen");
        assert!(
            moved_row < pressed_row,
            "output scrolled the anchor line up"
        );
        let release = cell_center(&view, cx, moved_row, 10);
        cx.simulate_mouse_move(release, Some(MouseButton::Left), Modifiers::default());
        cx.simulate_mouse_up(release, MouseButton::Left, Modifiers::default());
        let bundle = wait_for_bundle(&view, cx, |bundle| {
            bundle
                .render
                .rows
                .iter()
                .any(|row| row.cells.iter().any(|cell| cell.selected))
        });
        let selected_rows: Vec<usize> = bundle
            .render
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.cells.iter().any(|cell| cell.selected))
            .map(|(index, _)| index)
            .collect();
        assert_eq!(
            selected_rows,
            vec![moved_row],
            "only the pressed line is selected"
        );
        let selected: String = bundle.render.rows[moved_row]
            .cells
            .iter()
            .filter(|cell| cell.selected)
            .map(|cell| cell.text.as_str())
            .collect();
        assert_eq!(selected, "ANCHOR-TEXT");
    }));
    if let Some(cleanup) = view.update(cx, |view, _| view.begin_shutdown()) {
        cleanup.wait().unwrap();
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

mod review_regressions;
