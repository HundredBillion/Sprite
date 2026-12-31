//! As much of a Wayland compositor as the tests need, for one window.

#![expect(
    clippy::significant_drop_tightening,
    reason = "events that belong together are sent under one lock"
)]

use std::io::{Read as _, Write as _};
use std::os::fd::{AsFd as _, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use wayland_protocols::wp::cursor_shape::v1::server::wp_cursor_shape_device_v1::{
    self, WpCursorShapeDeviceV1,
};
use wayland_protocols::wp::cursor_shape::v1::server::wp_cursor_shape_manager_v1::{
    self, WpCursorShapeManagerV1,
};
use wayland_protocols::wp::fractional_scale::v1::server::wp_fractional_scale_manager_v1::{
    self, WpFractionalScaleManagerV1,
};
use wayland_protocols::wp::fractional_scale::v1::server::wp_fractional_scale_v1::WpFractionalScaleV1;
use wayland_protocols::wp::text_input::zv3::server::zwp_text_input_manager_v3::{
    self, ZwpTextInputManagerV3,
};
use wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{self, ZwpTextInputV3};
use wayland_protocols::wp::viewporter::server::wp_viewport::{self, WpViewport};
use wayland_protocols::wp::viewporter::server::wp_viewporter::{self, WpViewporter};
use wayland_protocols::xdg::activation::v1::server::xdg_activation_token_v1::{
    self, XdgActivationTokenV1,
};
use wayland_protocols::xdg::activation::v1::server::xdg_activation_v1::{self, XdgActivationV1};
use wayland_protocols::xdg::shell::server::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::server::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::server::xdg_wm_base::{self, XdgWmBase};
use wayland_server::backend::ClientData;
use wayland_server::protocol::wl_callback::WlCallback;
use wayland_server::protocol::wl_compositor::{self, WlCompositor};
use wayland_server::protocol::wl_data_device::{self, WlDataDevice};
use wayland_server::protocol::wl_data_device_manager::{self, DndAction, WlDataDeviceManager};
use wayland_server::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_server::protocol::wl_data_source::{self, WlDataSource};
use wayland_server::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_server::protocol::wl_output::{self, WlOutput};
use wayland_server::protocol::wl_pointer::{self, WlPointer};
use wayland_server::protocol::wl_region::WlRegion;
use wayland_server::protocol::wl_seat::{self, WlSeat};
use wayland_server::protocol::wl_surface::{self, WlSurface};
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, New, Resource,
};
use xkbcommon::xkb;

// Key positions, named after what a US keyboard types there.
pub const E: u32 = 18;
pub const O: u32 = 24;
pub const A: u32 = 30;
pub const C: u32 = 46;
pub const V: u32 = 47;
pub const APOSTROPHE: u32 = 40;

const LEFT_BUTTON: u32 = 0x110;

/// Long enough for a busy computer.
const DEADLINE: Duration = Duration::from_secs(10);

pub fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < DEADLINE, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// What the compositor supports besides the basics.
#[derive(Clone, Copy)]
pub struct Offers {
    pub fractional_scale: bool,
}

impl Default for Offers {
    fn default() -> Self {
        Self {
            fractional_scale: true,
        }
    }
}

/// The window as the application described it.
#[derive(Clone, Debug, Default)]
pub struct WindowState {
    pub app_id: String,
    pub title: String,
    /// The size stated through the viewport.
    pub shown_size: (i32, i32),
    pub buffer_scale: Option<i32>,
    /// How many frames the application asked for.
    pub frames: usize,
    /// The shape of the pointer, as its number in the protocol.
    pub pointer_shape: Option<u32>,
    /// The forms in which the application offers what it copied.
    pub copied_types: Vec<String>,
    /// The text cursor's place that the input method was told last, and how
    /// often input methods were turned on.
    pub text_cursor: Option<(i32, i32, i32, i32)>,
    pub text_enabled: usize,
    /// Whether the application finished taking dropped files.
    pub drop_finished: bool,
}

/// What another program offers.
#[derive(Clone, Default)]
pub struct Offered {
    pub types: Vec<&'static str>,
    /// `None` if the program never answers.
    pub data: Option<String>,
}

#[derive(Default)]
struct State {
    window: WindowState,
    surface: Option<WlSurface>,
    xdg_surface: Option<XdgSurface>,
    toplevel: Option<XdgToplevel>,
    fractional_scale: Option<WpFractionalScaleV1>,
    output: Option<WlOutput>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    data_device: Option<WlDataDevice>,
    data_source: Option<WlDataSource>,
    text_input: Option<ZwpTextInputV3>,
    offered: Offered,
    /// Pipes that the silent program keeps open.
    unanswered: Vec<OwnedFd>,
    /// Frames asked for since the last commit, and those that are due.
    asked: Vec<WlCallback>,
    due: Vec<WlCallback>,
    last_frame: Option<Instant>,
}

struct Server {
    display: Display<State>,
    state: State,
}

pub struct Compositor {
    server: Arc<Mutex<Server>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

struct Peer;
impl ClientData for Peer {}

impl Compositor {
    pub fn start(socket: UnixStream, offers: Offers) -> Self {
        let display = Display::<State>::new().expect("display");
        let mut handle = display.handle();
        handle.create_global::<State, WlCompositor, ()>(4, ());
        handle.create_global::<State, XdgWmBase, ()>(5, ());
        handle.create_global::<State, WlSeat, ()>(5, ());
        handle.create_global::<State, WlOutput, ()>(4, ());
        handle.create_global::<State, WpViewporter, ()>(1, ());
        handle.create_global::<State, WlDataDeviceManager, ()>(3, ());
        handle.create_global::<State, WpCursorShapeManagerV1, ()>(1, ());
        handle.create_global::<State, XdgActivationV1, ()>(1, ());
        handle.create_global::<State, ZwpTextInputManagerV3, ()>(1, ());
        if offers.fractional_scale {
            handle.create_global::<State, WpFractionalScaleManagerV1, ()>(1, ());
        }
        handle
            .insert_client(socket, Arc::new(Peer))
            .expect("client");

        let server = Arc::new(Mutex::new(Server {
            display,
            state: State::default(),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let (for_thread, stopped) = (Arc::clone(&server), Arc::clone(&stop));
        let thread = std::thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                for_thread.lock().expect("server").turn();
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        Self {
            server,
            stop,
            thread: Some(thread),
        }
    }

    fn server(&self) -> MutexGuard<'_, Server> {
        self.server.lock().expect("server")
    }

    pub fn window(&self) -> WindowState {
        self.server().state.window.clone()
    }

    pub fn wait(&self, what: &str, done: impl Fn(&WindowState) -> bool) {
        wait_until(what, || done(&self.server().state.window));
    }

    /// Waits until the application stops asking for frames.
    pub fn wait_for_rest(&self) {
        wait_until("frames to stop", || {
            let server = self.server();
            let last = server.state.last_frame;
            last.is_some_and(|last| last.elapsed() > Duration::from_millis(200))
        });
    }

    /// Gives the window a size, or lets it choose if both are 0.
    pub fn configure(&self, width: i32, height: i32) {
        self.configure_as(width, height, &[]);
    }

    pub fn fill_screen(&self, width: i32, height: i32) {
        self.configure_as(width, height, &[xdg_toplevel::State::Fullscreen]);
    }

    fn configure_as(&self, width: i32, height: i32, states: &[xdg_toplevel::State]) {
        wait_until("a window", || self.server().state.toplevel.is_some());
        let server = self.server();
        let state = &server.state;
        let toplevel = state.toplevel.as_ref().expect("window");
        let states = states
            .iter()
            .flat_map(|state| (*state as u32).to_ne_bytes());
        toplevel.configure(width, height, states.collect());
        state.xdg_surface.as_ref().expect("window").configure(1);
    }

    pub fn scale(&self, scale: f64) {
        let server = self.server();
        let scales = server.state.fractional_scale.as_ref();
        scales
            .expect("a fractional scale")
            .preferred_scale((scale * 120.0) as u32);
    }

    /// Puts the window on a display with this scale.
    pub fn enter_output(&self, scale: i32) {
        let server = self.server();
        let output = server.state.output.as_ref().expect("display");
        output.scale(scale);
        output.done();
        server.state.surface.as_ref().expect("window").enter(output);
    }

    pub fn focus_keyboard(&self) {
        wait_until("a keyboard", || self.server().state.keyboard.is_some());
        let server = self.server();
        let surface = server.state.surface.as_ref().expect("window");
        let keyboard = server.state.keyboard.as_ref().expect("keyboard");
        keyboard.enter(1, surface, Vec::new());
        keyboard.modifiers(1, 0, 0, 0, 0);
    }

    pub fn type_key(&self, key: u32) {
        self.key(key, wl_keyboard::KeyState::Pressed);
        self.key(key, wl_keyboard::KeyState::Released);
    }

    pub fn key(&self, key: u32, state: wl_keyboard::KeyState) {
        let server = self.server();
        let keyboard = server.state.keyboard.as_ref().expect("keyboard");
        keyboard.key(1, 0, key, state);
    }

    /// Copies something in another program.
    pub fn offer(&self, offered: Offered) {
        let mut server = self.server();
        let offer = server.introduce(offered);
        let device = server.state.data_device.as_ref().expect("device");
        device.selection(Some(&offer));
    }

    /// Asks the application for what it copied.
    pub fn read_copied(&self) -> String {
        let (mut reader, writer) = std::io::pipe().expect("pipe");
        {
            let mut server = self.server();
            let source = server.state.data_source.as_ref().expect("copied");
            source.send("UTF8_STRING".to_owned(), writer.as_fd());
            server.display.flush_clients().expect("flush");
        }
        drop(writer);
        let mut text = String::new();
        reader.read_to_string(&mut text).expect("text");
        text
    }

    /// Drags something over the window and drops it at this place.
    pub fn drop_at(&self, x: f64, y: f64, offered: Offered) {
        let mut server = self.server();
        let offer = server.introduce(offered);
        let state = &server.state;
        let device = state.data_device.as_ref().expect("device");
        let surface = state.surface.as_ref().expect("window");
        device.enter(1, surface, 0.0, 0.0, Some(&offer));
        offer.action(DndAction::Copy);
        device.motion(0, x, y);
        device.drop();
    }

    pub fn focus_text_input(&self) {
        let server = self.server();
        let surface = server.state.surface.as_ref().expect("window");
        let input = server.state.text_input.as_ref().expect("text input");
        input.enter(surface);
    }

    pub fn leave_text_input(&self) {
        let server = self.server();
        let surface = server.state.surface.as_ref().expect("window");
        let input = server.state.text_input.as_ref().expect("text input");
        input.leave(surface);
    }

    /// Sends what an input method makes of some keys.
    pub fn compose(&self, finished: Option<&str>, unfinished: Option<&str>) {
        let server = self.server();
        let input = server.state.text_input.as_ref().expect("text input");
        if let Some(text) = unfinished {
            input.preedit_string(Some(text.to_owned()), 0, 0);
        }
        if let Some(text) = finished {
            input.commit_string(Some(text.to_owned()));
        }
        input.done(1);
    }

    pub fn move_pointer(&self, x: f64, y: f64) {
        wait_until("a pointer", || self.server().state.pointer.is_some());
        let server = self.server();
        let surface = server.state.surface.as_ref().expect("window");
        let pointer = server.state.pointer.as_ref().expect("pointer");
        pointer.enter(1, surface, x, y);
        pointer.motion(0, x, y);
        pointer.frame();
    }

    pub fn click(&self, x: f64, y: f64) {
        wait_until("a pointer", || self.server().state.pointer.is_some());
        let server = self.server();
        let surface = server.state.surface.as_ref().expect("window");
        let pointer = server.state.pointer.as_ref().expect("pointer");
        pointer.enter(1, surface, x, y);
        pointer.button(1, 0, LEFT_BUTTON, wl_pointer::ButtonState::Pressed);
        pointer.button(1, 0, LEFT_BUTTON, wl_pointer::ButtonState::Released);
        pointer.frame();
    }

    pub fn close(&self) {
        self.server()
            .state
            .toplevel
            .as_ref()
            .expect("window")
            .close();
        // Dropping the compositor would end the application as well.
        wait_until("the window to close", || {
            self.server().state.toplevel.is_none()
        });
    }
}

impl Drop for Compositor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

impl Server {
    /// Tells the application about data from another program.
    fn introduce(&mut self, offered: Offered) -> WlDataOffer {
        let device = self.state.data_device.as_ref().expect("device");
        let client = device.client().expect("client");
        let offer = client
            .create_resource::<WlDataOffer, _, State>(&self.display.handle(), 3, ())
            .expect("offer");
        device.data_offer(&offer);
        for name in &offered.types {
            offer.offer((*name).to_owned());
        }
        self.state.offered = offered;
        offer
    }

    fn turn(&mut self) {
        self.display
            .dispatch_clients(&mut self.state)
            .expect("requests");
        for frame in self.state.due.drain(..) {
            frame.done(0);
        }
        // The application may have ended.
        self.display.flush_clients().ok();
    }
}

/// Accepts a global whose requests need no answer when it is bound.
macro_rules! global {
    ($interface:ty) => {
        impl GlobalDispatch<$interface, ()> for State {
            fn bind(
                _: &mut Self,
                _: &DisplayHandle,
                _: &Client,
                new: New<$interface>,
                (): &(),
                init: &mut DataInit<'_, Self>,
            ) {
                init.init(new, ());
            }
        }
    };
}

/// Handles the requests of an interface.
macro_rules! requests {
    ($interface:ty, |$state:ident, $request:ident, $init:ident| $body:expr) => {
        impl Dispatch<$interface, ()> for State {
            fn request(
                $state: &mut Self,
                _: &Client,
                _: &$interface,
                $request: <$interface as Resource>::Request,
                (): &(),
                _: &DisplayHandle,
                $init: &mut DataInit<'_, Self>,
            ) {
                $body
            }
        }
    };
}

global!(WlCompositor);
global!(XdgWmBase);
global!(WpViewporter);
global!(WpFractionalScaleManagerV1);
global!(WlDataDeviceManager);
global!(WpCursorShapeManagerV1);
global!(XdgActivationV1);
global!(ZwpTextInputManagerV3);

impl GlobalDispatch<WlSeat, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<WlSeat>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let seat = init.init(new, ());
        seat.capabilities(wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer);
    }
}

impl GlobalDispatch<WlOutput, ()> for State {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<WlOutput>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let output = init.init(new, ());
        output.mode(wl_output::Mode::Current, 1920, 1200, 60_000);
        output.done();
        state.output = Some(output);
    }
}

requests!(WlOutput, |_state, _request, _init| {});
requests!(WlRegion, |_state, _request, _init| {});
requests!(WlKeyboard, |_state, _request, _init| {});
requests!(WlPointer, |_state, _request, _init| {});
requests!(WpFractionalScaleV1, |_state, _request, _init| {});
requests!(WlCallback, |_state, _request, _init| {});

requests!(WlCompositor, |state, request, init| match request {
    wl_compositor::Request::CreateSurface { id } => state.surface = Some(init.init(id, ())),
    wl_compositor::Request::CreateRegion { id } => {
        init.init(id, ());
    }
    _ => {}
});

requests!(WlSurface, |state, request, init| match request {
    wl_surface::Request::Frame { callback } => {
        state.window.frames += 1;
        state.last_frame = Some(Instant::now());
        state.asked.push(init.init(callback, ()));
    }
    // Requests for frames count only from the commit that follows them.
    wl_surface::Request::Commit => state.due.append(&mut state.asked),
    wl_surface::Request::SetBufferScale { scale } => state.window.buffer_scale = Some(scale),
    _ => {}
});

requests!(WlSeat, |state, request, init| match request {
    wl_seat::Request::GetKeyboard { id } => {
        let keyboard = init.init(id, ());
        let (keymap, size) = keymap();
        keyboard.keymap(wl_keyboard::KeymapFormat::XkbV1, keymap.as_fd(), size);
        state.keyboard = Some(keyboard);
    }
    wl_seat::Request::GetPointer { id } => state.pointer = Some(init.init(id, ())),
    _ => {}
});

requests!(XdgWmBase, |state, request, init| {
    if let xdg_wm_base::Request::GetXdgSurface { id, .. } = request {
        state.xdg_surface = Some(init.init(id, ()));
    }
});

requests!(XdgSurface, |state, request, init| {
    if let xdg_surface::Request::GetToplevel { id } = request {
        state.toplevel = Some(init.init(id, ()));
    }
});

requests!(XdgToplevel, |state, request, _init| match request {
    xdg_toplevel::Request::SetTitle { title } => state.window.title = title,
    xdg_toplevel::Request::SetAppId { app_id } => state.window.app_id = app_id,
    xdg_toplevel::Request::Destroy => state.toplevel = None,
    _ => {}
});

requests!(WpViewporter, |_state, request, init| {
    if let wp_viewporter::Request::GetViewport { id, .. } = request {
        init.init(id, ());
    }
});

requests!(WpViewport, |state, request, _init| {
    if let wp_viewport::Request::SetDestination { width, height } = request {
        state.window.shown_size = (width, height);
    }
});

requests!(WlDataDeviceManager, |state, request, init| match request {
    wl_data_device_manager::Request::CreateDataSource { id } => {
        init.init(id, ());
        state.window.copied_types.clear();
    }
    wl_data_device_manager::Request::GetDataDevice { id, .. } => {
        state.data_device = Some(init.init(id, ()));
    }
    _ => {}
});

requests!(WlDataSource, |state, request, _init| {
    if let wl_data_source::Request::Offer { mime_type } = request {
        state.window.copied_types.push(mime_type);
    }
});

requests!(WlDataDevice, |state, request, _init| {
    if let wl_data_device::Request::SetSelection { source, .. } = request
        && let Some(earlier) = std::mem::replace(&mut state.data_source, source)
    {
        earlier.cancelled();
    }
});

requests!(WlDataOffer, |state, request, _init| match request {
    wl_data_offer::Request::Receive { fd, .. } => match &state.offered.data {
        Some(data) => std::fs::File::from(fd)
            .write_all(data.as_bytes())
            .expect("send"),
        None => state.unanswered.push(fd),
    },
    wl_data_offer::Request::Finish => state.window.drop_finished = true,
    _ => {}
});

requests!(WpCursorShapeManagerV1, |_state, request, init| {
    if let wp_cursor_shape_manager_v1::Request::GetPointer {
        cursor_shape_device,
        ..
    } = request
    {
        init.init(cursor_shape_device, ());
    }
});

requests!(WpCursorShapeDeviceV1, |state, request, _init| {
    if let wp_cursor_shape_device_v1::Request::SetShape { shape, .. } = request {
        state.window.pointer_shape = Some(shape.into());
    }
});

requests!(XdgActivationV1, |_state, request, init| {
    if let xdg_activation_v1::Request::GetActivationToken { id } = request {
        init.init(id, ());
    }
});

impl Dispatch<XdgActivationTokenV1, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        token: &XdgActivationTokenV1,
        request: xdg_activation_token_v1::Request,
        (): &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, xdg_activation_token_v1::Request::Commit) {
            token.done("a token".to_owned());
        }
    }
}

requests!(ZwpTextInputManagerV3, |state, request, init| {
    if let zwp_text_input_manager_v3::Request::GetTextInput { id, .. } = request {
        state.text_input = Some(init.init(id, ()));
    }
});

requests!(ZwpTextInputV3, |state, request, _init| match request {
    zwp_text_input_v3::Request::Enable => state.window.text_enabled += 1,
    zwp_text_input_v3::Request::SetCursorRectangle {
        x,
        y,
        width,
        height,
    } => state.window.text_cursor = Some((x, y, width, height)),
    _ => {}
});

requests!(WpFractionalScaleManagerV1, |state, request, init| {
    if let wp_fractional_scale_manager_v1::Request::GetFractionalScale { id, .. } = request {
        state.fractional_scale = Some(init.init(id, ()));
    }
});

/// A US keyboard with accents, as a file to share, and its size.
fn keymap() -> (std::fs::File, u32) {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let flags = xkb::KEYMAP_COMPILE_NO_FLAGS;
    let keymap =
        xkb::Keymap::new_from_names(&context, "evdev", "pc105", "us(intl)", "", None, flags)
            .expect("keymap")
            .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
    let (reader, mut writer) = {
        let path = std::env::temp_dir().join(format!(
            "sprite-keymap-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let writer = std::fs::File::create(&path).expect("keymap file");
        let reader = std::fs::File::open(&path).expect("keymap file");
        std::fs::remove_file(&path).expect("keymap file");
        (reader, writer)
    };
    writer.write_all(keymap.as_bytes()).expect("keymap file");
    let size = u32::try_from(keymap.len()).expect("size");
    (reader, size)
}
