//! Runs an application against a small compositor on another thread. Its
//! windows draw nothing, so these tests need neither a display nor a GPU.

mod compositor;

use std::ops::Range;
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use wayland_client::Connection;
use wayland_server::protocol::wl_keyboard::KeyState;

use self::compositor::{Compositor, Offered, Offers};
use super::{WaylandPlatform, links};
use crate::app::{App, AppContext as _, Application, Context};
use crate::element::{InteractiveElement as _, IntoElement, ParentElement as _};
use crate::focus::FocusHandle;
use crate::geometry::{Bounds, Pixels, Point, point, px, size};
use crate::input::{EntityInputHandler, ExternalPaths, UTF16Selection};
use crate::platform::linux::Keyboard;
use crate::platform::{ClipboardItem, TitlebarOptions, WindowBounds, WindowOptions};
use crate::view::Render;
use crate::window::Window;
use crate::{Styled as _, canvas, div};

/// What happened in the window, for the test to read from its own thread.
type Log = Arc<Mutex<Vec<String>>>;

struct Editor {
    focus: FocusHandle,
    log: Log,
    marked: Option<Range<usize>>,
    /// How many times text arrived. Each moves the cursor.
    typed: usize,
    seen: Option<(f32, f32, f32)>,
}

impl Editor {
    fn note(&self, line: String) {
        self.log.lock().expect("log").push(line);
    }
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let now = (viewport.width.0, viewport.height.0, window.scale_factor());
        if self.seen.replace(now) != Some(now) {
            self.note(format!("size {}x{} at {}", now.0, now.1, now.2));
        }
        let editor = cx.entity();
        let focus = self.focus.clone();
        let files = cx.listener(|editor, paths: &ExternalPaths, _, _| {
            editor.note(format!("files {:?}", paths.paths()));
        });
        // The pointer is a hand over a strip at the left.
        let strip = div().absolute().w(px(100.0)).h_full().cursor_pointer();
        div().size_full().on_drop(files).child(strip).child(
            canvas(
                |_, _, _| {},
                move |bounds, (), window, cx| {
                    let handler = crate::input::ElementInputHandler::new(bounds, editor);
                    window.handle_input(&focus, handler, cx);
                },
            )
            .size_full(),
        )
    }
}

impl EntityInputHandler for Editor {
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        None
    }

    fn marked_text_range(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.clone()
    }

    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = None;
        self.typed += 1;
        self.note(format!("text {text}"));
        match text {
            "o" => cx.open_url("https://example.com/"),
            "c" => cx.write_to_clipboard(ClipboardItem::new_string("copied".to_owned())),
            "v" => {
                let pasted = cx.read_from_clipboard().and_then(|item| item.text());
                self.note(format!("pasted {pasted:?}"));
            }
            _ => {}
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = Some(0..text.encode_utf16().count());
        self.note(format!("marked {text}"));
        cx.notify();
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked = None;
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let left = px(self.typed as f32 * 10.0);
        Some(Bounds::new(point(left, px(5.0)), size(px(10.0), px(20.0))))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

/// Opens one window in an application, runs `script` beside it, and returns
/// what the window noted once the application has ended.
fn run(offers: Offers, script: impl FnOnce(&Compositor, &Log) + Send + 'static) -> Vec<String> {
    let (ours, theirs) = UnixStream::pair().expect("socket");
    let compositor = Compositor::start(theirs, offers);
    let connection = Connection::from_socket(ours).expect("connection");
    let platform = WaylandPlatform::with_connection(connection).expect("platform");
    platform.client.draw_nothing();
    platform.client.use_keyboard(Keyboard::for_test(
        "us(intl)",
        "<dead_acute> <dead_acute> : \"´\" acute\n<dead_acute> <e> : \"é\" eacute\n",
    ));

    let log = Log::default();
    let for_script = Arc::clone(&log);
    // If the script fails, dropping the compositor ends the application.
    let script = std::thread::spawn(move || script(&compositor, &for_script));
    let for_window = Arc::clone(&log);
    Application::with_platform(Rc::new(platform)).run(move |cx| open(cx, for_window));
    if let Err(panic) = script.join() {
        std::panic::resume_unwind(panic);
    }
    log.lock().expect("log").clone()
}

fn open(cx: &mut App, log: Log) {
    let options = WindowOptions {
        app_id: Some("sprite-test".to_owned()),
        titlebar: Some(TitlebarOptions {
            title: Some("A title".into()),
            ..Default::default()
        }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Point::default(),
            size(px(640.0), px(480.0)),
        ))),
        ..Default::default()
    };
    cx.open_window(options, |window, cx| {
        let focus = cx.focus_handle();
        window.focus(&focus);
        cx.new(|_| Editor {
            focus,
            log,
            marked: None,
            typed: 0,
            seen: None,
        })
    })
    .expect("window");
}

fn wait_for_line(log: &Log, line: &str) {
    compositor::wait_until(&format!("{line:?} in {log:?}"), || {
        log.lock().expect("log").iter().any(|have| have == line)
    });
}

#[test]
fn a_window_names_itself_and_ends_the_application_when_closed() {
    let log = run(Offers::default(), |compositor, log| {
        compositor.configure(0, 0);
        wait_for_line(log, "size 640x480 at 1");
        let window = compositor.window();
        assert_eq!(window.app_id, "sprite-test");
        assert_eq!(window.title, "A title");
        compositor.close();
    });
    assert_eq!(log, ["size 640x480 at 1"]);
}

#[test]
fn a_fractional_scale_leaves_the_window_its_size() {
    run(Offers::default(), |compositor, log| {
        compositor.configure(960, 600);
        compositor.scale(1.6);
        wait_for_line(log, "size 960x600 at 1.6");
        assert_eq!(compositor.window().shown_size, (960, 600));
        assert_eq!(compositor.window().buffer_scale, None);
        compositor.close();
    });
}

#[test]
fn a_compositor_without_fractional_scales_sets_a_whole_one() {
    let offers = Offers {
        fractional_scale: false,
    };
    run(offers, |compositor, log| {
        compositor.configure(960, 600);
        compositor.enter_output(2);
        wait_for_line(log, "size 960x600 at 2");
        compositor.wait("the buffer scale", |window| window.buffer_scale == Some(2));
        compositor.close();
    });
}

#[test]
fn leaving_full_screen_goes_back_to_the_earlier_size() {
    run(Offers::default(), |compositor, log| {
        compositor.configure(800, 500);
        wait_for_line(log, "size 800x500 at 1");
        compositor.fill_screen(1920, 1200);
        wait_for_line(log, "size 1920x1200 at 1");
        log.lock().expect("log").clear();
        compositor.configure(0, 0);
        wait_for_line(log, "size 800x500 at 1");
        compositor.close();
    });
}

#[test]
fn frames_stop_when_nothing_changes_and_start_again() {
    run(Offers::default(), |compositor, log| {
        compositor.configure(0, 0);
        wait_for_line(log, "size 640x480 at 1");
        compositor.wait_for_rest();
        let frames = compositor.window().frames;
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(compositor.window().frames, frames, "frames while idle");

        compositor.focus_keyboard();
        compositor.type_key(compositor::A);
        wait_for_line(log, "text a");
        compositor.wait("a new frame", |window| window.frames > frames);
        compositor.wait_for_rest();
        compositor.close();
    });
}

#[test]
fn keys_type_text_and_a_click_keeps_an_unfinished_accent() {
    let log = run(Offers::default(), |compositor, log| {
        compositor.configure(0, 0);
        wait_for_line(log, "size 640x480 at 1");
        compositor.focus_keyboard();
        compositor.type_key(compositor::A);
        compositor.type_key(compositor::APOSTROPHE);
        compositor.type_key(compositor::E);
        wait_for_line(log, "text é");
        compositor.type_key(compositor::APOSTROPHE);
        compositor.click(10.0, 10.0);
        wait_for_line(log, "text ´");
        compositor.close();
    });
    assert_eq!(
        log,
        [
            "size 640x480 at 1",
            "text a",
            "marked ´",
            "text é",
            "marked ´",
            "text ´",
        ]
    );
}

#[test]
fn a_lost_connection_ends_the_application() {
    run(Offers::default(), |compositor, log| {
        compositor.configure(0, 0);
        wait_for_line(log, "size 640x480 at 1");
    });
}

#[test]
fn a_failed_connection_says_what_sprite_needs() {
    let error = wayland_client::ConnectError::NoCompositor;
    let x11 = super::no_display(&error, true).to_string();
    assert!(x11.contains("X11 is not supported yet"), "{x11}");
    let none = super::no_display(&error, false).to_string();
    assert!(none.contains("needs a Wayland session"), "{none}");
}

/// Opens the window and gives it the keyboard.
fn ready(compositor: &Compositor, log: &Log) {
    compositor.configure(0, 0);
    wait_for_line(log, "size 640x480 at 1");
    compositor.focus_keyboard();
}

fn text_offer(data: Option<&str>) -> Offered {
    Offered {
        types: vec!["text/html", "text/plain;charset=utf-8"],
        data: data.map(str::to_owned),
    }
}

#[test]
fn copied_text_reaches_other_programs_and_sprite_itself() {
    run(Offers::default(), |compositor, log| {
        ready(compositor, log);
        compositor.type_key(compositor::C);
        compositor.wait("the copy", |window| window.copied_types.len() == 4);
        assert_eq!(compositor.read_copied(), "copied");
        compositor.type_key(compositor::V);
        wait_for_line(log, "pasted Some(\"copied\")");
        compositor.close();
    });
}

#[test]
fn text_from_another_program_replaces_a_copy() {
    run(Offers::default(), |compositor, log| {
        ready(compositor, log);
        compositor.type_key(compositor::C);
        compositor.wait("the copy", |window| window.copied_types.len() == 4);
        compositor.offer(text_offer(Some("one\r\ntwo é")));
        compositor.type_key(compositor::V);
        wait_for_line(log, "pasted Some(\"one\\ntwo é\")");
        compositor.close();
    });
}

#[test]
fn pasting_gives_up_on_a_silent_program() {
    run(Offers::default(), |compositor, log| {
        ready(compositor, log);
        compositor.offer(text_offer(None));
        compositor.type_key(compositor::V);
        wait_for_line(log, "pasted None");
        compositor.type_key(compositor::A);
        wait_for_line(log, "text a");
        compositor.close();
    });
}

#[test]
fn a_key_released_during_a_long_wait_does_not_repeat() {
    let log = run(Offers::default(), |compositor, log| {
        ready(compositor, log);
        compositor.offer(text_offer(None));
        compositor.key(compositor::V, KeyState::Pressed);
        // Sprite is now waiting for the paste, for longer than the repeat delay.
        std::thread::sleep(std::time::Duration::from_millis(200));
        compositor.key(compositor::V, KeyState::Released);
        compositor.type_key(compositor::A);
        wait_for_line(log, "text a");
        compositor.close();
    });
    let pastes = log.iter().filter(|line| *line == "pasted None").count();
    assert_eq!(pastes, 1, "{log:?}");
}

#[test]
fn dropped_files_reach_the_window_and_other_things_do_not() {
    let log = run(Offers::default(), |compositor, log| {
        ready(compositor, log);
        compositor.drop_at(200.0, 50.0, text_offer(Some("file:///not/a/file")));
        let files = "file:///a%20b\r\nhttps://example.com/\r\nfile:///c\r\n";
        compositor.drop_at(
            200.0,
            50.0,
            Offered {
                types: vec!["text/plain", "text/uri-list"],
                data: Some(files.to_owned()),
            },
        );
        wait_for_line(log, "files [\"/a b\", \"/c\"]");
        compositor.wait("the end of the drop", |window| window.drop_finished);
        compositor.close();
    });
    assert_eq!(log.len(), 2, "{log:?}");
}

#[test]
fn a_link_opens_with_a_token_for_the_browser() {
    run(Offers::default(), |compositor, log| {
        ready(compositor, log);
        compositor.type_key(compositor::O);
        let expected = (
            "https://example.com/".to_owned(),
            Some("a token".to_owned()),
        );
        compositor::wait_until("the link", || {
            links::OPENED.lock().expect("links").contains(&expected)
        });
        compositor.close();
    });
}

#[test]
fn the_pointer_changes_over_links_and_back() {
    use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::Shape;
    let is = |shape: Shape| {
        move |window: &compositor::WindowState| window.pointer_shape == Some(shape.into())
    };
    run(Offers::default(), move |compositor, log| {
        ready(compositor, log);
        compositor.move_pointer(300.0, 50.0);
        compositor.wait("an arrow", is(Shape::Default));
        compositor.move_pointer(50.0, 50.0);
        compositor.wait("a hand", is(Shape::Pointer));
        compositor.move_pointer(300.0, 50.0);
        compositor.wait("an arrow again", is(Shape::Default));
        compositor.close();
    });
}

#[test]
fn an_input_method_types_each_text_once() {
    let log = run(Offers::default(), |compositor, log| {
        ready(compositor, log);
        compositor.focus_text_input();
        compositor.wait("the cursor", |window| {
            window.text_cursor == Some((0, 5, 10, 20))
        });
        compositor.compose(None, Some("ni"));
        compositor.compose(None, Some("nih"));
        // Finishing a word can start the next one.
        compositor.compose(Some("你"), Some("h"));
        compositor.compose(Some("好"), None);
        // An ordinary key that the input method sends as text.
        compositor.compose(Some("a"), None);
        wait_for_line(log, "text a");
        compositor.wait("the cursor to move", |window| {
            window.text_cursor == Some((30, 5, 10, 20))
        });
        compositor.close();
    });
    assert_eq!(
        log[1..],
        [
            "marked ni",
            "marked nih",
            "text 你",
            "marked h",
            "text 好",
            "text a"
        ]
    );
}

#[test]
fn unfinished_text_goes_away_with_a_click_or_the_keyboard() {
    let log = run(Offers::default(), |compositor, log| {
        ready(compositor, log);
        compositor.focus_text_input();
        compositor.compose(None, Some("ni"));
        wait_for_line(log, "marked ni");
        compositor.click(300.0, 10.0);
        compositor.wait("a fresh start", |window| window.text_enabled == 2);
        compositor.compose(None, Some("hao"));
        compositor.leave_text_input();
        compositor.type_key(compositor::A);
        wait_for_line(log, "text a");
        compositor.close();
    });
    assert_eq!(
        log[1..],
        ["marked ni", "text ", "marked hao", "text ", "text a"]
    );
}
