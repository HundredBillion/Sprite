//! The `sprite` executable.
//!
//! With no arguments it opens a window, which is all it has ever done. The
//! command line is read before anything else starts, so `sprite panes list`
//! never touches a display, a GPU, or a terminal session — it is a small client
//! that happens to live in the same binary.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::cell::Cell;
use std::process::ExitCode;
use std::rc::Rc;

mod reference_fonts;

use sprite_app::{
    Invocation, Settings, USAGE, WindowArgs, Workspace, parse_arguments, run_config_print,
    run_config_reload, run_surface_focus, run_surface_open, run_token_register,
};
use sprite_ui::{
    App, AppContext, Application, Bounds, Focusable, TitlebarOptions, WindowBounds, WindowOptions,
    px, size,
};

fn main() -> ExitCode {
    match parse_arguments(std::env::args_os().skip(1)) {
        Ok(Invocation::Window(args)) => {
            let started = std::time::Instant::now();
            let logging = sprite_app::diagnostics::init();
            tracing::info!(target: "sprite_app::startup", "window starting");
            open_window(args, started, logging)
        }
        Ok(Invocation::PaneControl(args)) => ExitCode::from(sprite_app::control::client::run(
            &args,
            &mut std::io::stdout().lock(),
            &mut std::io::stderr().lock(),
        )),
        Ok(Invocation::ConfigReload(window)) => {
            let mut out = std::io::stdout().lock();
            let mut errors = std::io::stderr().lock();
            ExitCode::from(run_config_reload(window.as_deref(), &mut out, &mut errors))
        }
        Ok(Invocation::ConfigPrint(args)) => {
            let mut out = std::io::stdout().lock();
            let mut errors = std::io::stderr().lock();
            ExitCode::from(run_config_print(&args, &mut out, &mut errors))
        }
        Ok(Invocation::SurfaceOpen(args)) => {
            let mut errors = std::io::stderr().lock();
            ExitCode::from(
                run_surface_open(&args, std::io::stdin(), std::io::stdout(), &mut errors) as u8,
            )
        }
        Ok(Invocation::SurfaceFocus(target)) => {
            let mut out = std::io::stdout().lock();
            let mut errors = std::io::stderr().lock();
            ExitCode::from(run_surface_focus(target, &mut out, &mut errors) as u8)
        }
        Ok(Invocation::TokenRegister(args)) => {
            let mut out = std::io::stdout().lock();
            let mut errors = std::io::stderr().lock();
            ExitCode::from(run_token_register(&args, &mut out, &mut errors) as u8)
        }
        Ok(Invocation::Help) => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(Invocation::Version) => {
            println!("sprite {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("sprite: {error}");
            eprintln!("\n{USAGE}");
            // Two, not one: a shell can tell a misspelled option from a window
            // that opened and then failed.
            ExitCode::from(2)
        }
    }
}

#[expect(
    clippy::expect_used,
    reason = "while the window is being opened there is nowhere else to report"
)]
fn open_window(
    args: WindowArgs,
    started: std::time::Instant,
    mut logging: Option<sprite_app::diagnostics::Guard>,
) -> ExitCode {
    let startup = std::time::Instant::now();
    // Read before the window exists, so a session never starts under one set of
    // settings and is then told about another.
    let (mut settings, complaints) = match &args.config {
        // Explicit, so it wins over discovery — and must be there: a named
        // file that cannot be read is said rather than silently replaced.
        Some(path) => Settings::load_explicit(path),
        None => Settings::load(),
    };
    if args.low_memory {
        settings.apply_low_memory();
    }
    if !complaints.0.is_empty() {
        tracing::warn!(target: "sprite_app::configuration", count = complaints.0.len(), "configuration complaints");
    }
    for complaint in complaints.0 {
        eprintln!("sprite: {complaint}");
    }
    let (atlas_page_size, vram_budget_bytes) = if settings.is_compact() {
        Workspace::init_compact_runtime();
        (
            Some(Settings::COMPACT_ATLAS_PAGE_SIZE),
            Some(Settings::COMPACT_VRAM_BUDGET_BYTES),
        )
    } else {
        (None, None)
    };
    tracing::debug!(target: "sprite_app::startup", elapsed_ms = startup.elapsed().as_millis() as u64, "configuration read");

    let application = match Application::new() {
        Ok(application) => application,
        Err(error) => return cannot_start(&error),
    };
    let outcome = Rc::new(Cell::new(ExitCode::SUCCESS));
    let result = Rc::clone(&outcome);
    application.run(move |cx: &mut App| {
        tracing::debug!(target: "sprite_app::startup", elapsed_ms = startup.elapsed().as_millis() as u64, "platform ready");
        // On macOS the process ends inside the quit, so `run` never returns:
        // this is the last moment to say so and to write what is queued.
        cx.on_app_quit(move |_| {
            tracing::info!(target: "sprite_app::shutdown", elapsed_ms = started.elapsed().as_millis() as u64, "application stopped");
            drop(logging.take());
            async {}
        })
        .detach();
        #[cfg(all(target_os = "linux", feature = "svg-surfaces"))]
        reference_fonts::install(cx);
        let bounds = Bounds::centered(None, size(px(960.0), px(640.0)), cx);
        let command = args.command.clone();
        let config_path = args.config.clone();
        let low_memory = args.low_memory;
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    // Without these the window reaches the compositor with an
                    // empty class and title, so no window manager rule, task
                    // switcher, or dock entry can identify Sprite.
                    app_id: Some("sprite".to_owned()),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Sprite".into()),
                        ..Default::default()
                    }),
                    atlas_page_size,
                    vram_budget_bytes,
                    ..Default::default()
                },
                |window, cx| {
                    tracing::debug!(target: "sprite_app::startup", elapsed_ms = startup.elapsed().as_millis() as u64, "window created");
                    let view = cx.new(|cx| {
                        Workspace::new_with_low_memory(
                            command,
                            settings,
                            config_path,
                            low_memory,
                            window,
                            cx,
                        )
                    });
                    window.focus(&view.focus_handle(cx));
                    view
                },
            );
        let window = match window {
            Ok(window) => window,
            Err(error) => {
                result.set(cannot_start(&error));
                cx.quit();
                return;
            }
        };
        tracing::debug!(target: "sprite_app::startup", elapsed_ms = startup.elapsed().as_millis() as u64, "window opened");

        window
            .update(cx, |_view, window, cx| {
                let view = cx.entity();
                Workspace::answer_platform_quit_requests(&view, cx);
                window.on_window_should_close(cx, move |_window, cx| {
                    view.update(cx, |view, cx| view.close_window(cx))
                });
            })
            .expect("install the close and quit handlers");

        cx.activate(true);
        tracing::debug!(target: "sprite_app::startup", elapsed_ms = startup.elapsed().as_millis() as u64, "window activated");
    });
    outcome.get()
}

/// Says why Sprite has no window.
fn cannot_start(error: &dyn std::fmt::Display) -> ExitCode {
    tracing::error!(target: "sprite_app::startup", %error, "no window");
    eprintln!("sprite: {error}");
    ExitCode::FAILURE
}
