// SPDX-License-Identifier: Apache-2.0
// Copyright Zed Industries, Inc.
// Adapted for Sprite from GPUI 0.2.2, `src/platform/linux/wayland/client.rs`,
// with Sprite's changes from v0.9.1: https://github.com/zed-industries/zed.
// Changed to use `Keyboard` and Sprite's own event loop, to report missing
// protocols instead of panicking, and to follow displays that come and go.

//! The connection to the Wayland compositor, and the events it sends.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use wayland_client::backend::ObjectId;
use wayland_client::globals::{GlobalList, GlobalListContents};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    Shape, WpCursorShapeDeviceV1,
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::{
    self, WpFractionalScaleV1,
};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::activation::v1::client::xdg_activation_token_v1::{
    self, XdgActivationTokenV1,
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1;
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

use super::clipboard::Clipboard;
use super::links;
use super::text_input::TextInput;
use super::window::{WaylandWindow, WindowInner};
use crate::geometry::{Bounds, Pixels, Point, Size, point, px, size};
use crate::input::{
    Capslock, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    NavigationDirection, PlatformInput, ScrollDelta, ScrollWheelEvent, TouchPhase,
};
use crate::platform::linux::Keyboard;
use crate::platform::{
    AnyWindowHandle, ClipboardItem, CursorStyle, DisplayId, PlatformDisplay, PlatformError, Result,
    WindowParams,
};

/// How far one notch of a mouse wheel scrolls.
const SCROLL_LINES: f32 = 3.0;
/// How much further than the fingers a touchpad scrolls.
const TOUCHPAD_SPEED: f32 = 3.0;
// These are GTK's defaults.
const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(400);
const DOUBLE_CLICK_DISTANCE: f32 = 5.0;

/// What the compositor offers.
pub(super) struct Globals {
    pub queue: QueueHandle<Client>,
    pub compositor: WlCompositor,
    pub wm_base: XdgWmBase,
    seat: WlSeat,
    pub viewporter: Option<WpViewporter>,
    pub fractional_scale: Option<WpFractionalScaleManagerV1>,
    pub decorations: Option<ZxdgDecorationManagerV1>,
    activation: Option<XdgActivationV1>,
    cursor_shapes: Option<WpCursorShapeManagerV1>,
}

impl Globals {
    fn bind(globals: &GlobalList, queue: &QueueHandle<Client>) -> Result<Self> {
        fn needed<T, E: std::fmt::Display>(
            name: &str,
            global: std::result::Result<T, E>,
        ) -> Result<T> {
            global.map_err(|error| {
                PlatformError::NoDisplay(format!(
                    "the Wayland compositor lacks what Sprite needs: {name}: {error}"
                ))
            })
        }
        Ok(Self {
            queue: queue.clone(),
            compositor: needed("wl_compositor", globals.bind(queue, 3..=6, ()))?,
            wm_base: needed("xdg_wm_base", globals.bind(queue, 2..=5, ()))?,
            // Version 5 marks where a group of pointer events ends.
            seat: needed("wl_seat", globals.bind(queue, 5..=9, ()))?,
            viewporter: globals.bind(queue, 1..=1, ()).ok(),
            fractional_scale: globals.bind(queue, 1..=1, ()).ok(),
            decorations: globals.bind(queue, 1..=1, ()).ok(),
            activation: globals.bind(queue, 1..=1, ()).ok(),
            cursor_shapes: globals.bind(queue, 1..=1, ()).ok(),
        })
    }
}

/// A display, as far as the compositor has described it.
struct Output {
    /// The name of the global, by which the compositor removes it.
    global: u32,
    output: WlOutput,
    position: Point<Pixels>,
    pixels: Size<Pixels>,
    scale: i32,
}

#[derive(Debug)]
struct WaylandDisplay {
    id: DisplayId,
    bounds: Bounds<Pixels>,
}

impl PlatformDisplay for WaylandDisplay {
    fn id(&self) -> DisplayId {
        self.id
    }

    fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }
}

impl Output {
    fn display(&self) -> Rc<dyn PlatformDisplay> {
        let scale = self.scale.max(1) as f32;
        Rc::new(WaylandDisplay {
            id: DisplayId(self.output.id().protocol_id()),
            bounds: Bounds::new(
                self.position,
                size(
                    px(self.pixels.width.0 / scale),
                    px(self.pixels.height.0 / scale),
                ),
            ),
        })
    }
}

/// Counts clicks that belong together.
#[derive(Default)]
struct Clicks {
    last: Option<(MouseButton, Instant, Point<Pixels>)>,
    count: usize,
}

impl Clicks {
    fn press(&mut self, button: MouseButton, now: Instant, position: Point<Pixels>) -> usize {
        let again = self.last.is_some_and(|(last_button, at, place)| {
            last_button == button
                && now.duration_since(at) < DOUBLE_CLICK_INTERVAL
                && (position.x.0 - place.x.0).abs() <= DOUBLE_CLICK_DISTANCE
                && (position.y.0 - place.y.0).abs() <= DOUBLE_CLICK_DISTANCE
        });
        self.count = if again { self.count + 1 } else { 1 };
        self.last = Some((button, now, position));
        self.count
    }
}

/// Scrolling since the last pointer frame. A wheel reports both kinds, and
/// its lines are the ones to use.
#[derive(Default)]
struct Scroll {
    lines: Option<Point<f32>>,
    pixels: Option<Point<f32>>,
}

impl Scroll {
    /// Adds `amount`, which Wayland counts downwards and Sprite upwards.
    fn add(total: &mut Option<Point<f32>>, axis: wl_pointer::Axis, shift: bool, amount: f32) {
        let total = total.get_or_insert_default();
        if shift || axis == wl_pointer::Axis::HorizontalScroll {
            total.x -= amount;
        } else {
            total.y -= amount;
        }
    }

    fn take(&mut self) -> Option<ScrollDelta> {
        let Self { lines, pixels } = std::mem::take(self);
        lines
            .map(ScrollDelta::Lines)
            .or_else(|| pixels.map(|by| ScrollDelta::Pixels(point(px(by.x), px(by.y)))))
    }
}

#[derive(Default)]
struct Pointer {
    device: Option<WlPointer>,
    cursor: Option<WpCursorShapeDeviceV1>,
    style: CursorStyle,
    /// When the pointer entered the window, which allows changing its shape.
    entered: u32,
    window: Option<Rc<WindowInner>>,
    position: Point<Pixels>,
    pressed: Option<MouseButton>,
    clicks: Clicks,
    scroll: Scroll,
}

impl Pointer {
    /// Tells the compositor which shape the pointer has.
    fn show_style(&self) {
        if let Some(shape) = shape(self.style) {
            if let Some(cursor) = &self.cursor {
                cursor.set_shape(self.entered, shape);
            }
        } else if let Some(device) = &self.device {
            device.set_cursor(self.entered, None, 0, 0);
        }
    }
}

/// The compositor's name for a style, or nothing for a hidden pointer.
const fn shape(style: CursorStyle) -> Option<Shape> {
    Some(match style {
        CursorStyle::Arrow => Shape::Default,
        CursorStyle::IBeam => Shape::Text,
        CursorStyle::Crosshair => Shape::Crosshair,
        CursorStyle::ClosedHand => Shape::Grabbing,
        CursorStyle::OpenHand => Shape::Grab,
        CursorStyle::PointingHand => Shape::Pointer,
        CursorStyle::ResizeLeft => Shape::WResize,
        CursorStyle::ResizeRight => Shape::EResize,
        CursorStyle::ResizeLeftRight => Shape::EwResize,
        CursorStyle::ResizeUp => Shape::NResize,
        CursorStyle::ResizeDown => Shape::SResize,
        CursorStyle::ResizeUpDown => Shape::NsResize,
        CursorStyle::ResizeUpLeftDownRight => Shape::NwseResize,
        CursorStyle::ResizeUpRightDownLeft => Shape::NeswResize,
        CursorStyle::ResizeColumn => Shape::ColResize,
        CursorStyle::ResizeRow => Shape::RowResize,
        CursorStyle::IBeamCursorForVerticalLayout => Shape::VerticalText,
        CursorStyle::OperationNotAllowed => Shape::NotAllowed,
        CursorStyle::DragLink => Shape::Alias,
        CursorStyle::DragCopy => Shape::Copy,
        CursorStyle::ContextualMenu => Shape::ContextMenu,
        CursorStyle::None => return None,
    })
}

/// What a token from the compositor is for.
enum Token {
    /// Bringing this window to the front.
    Activate(WlSurface),
    OpenUrl(String),
}

struct Seat {
    keyboard_device: Option<WlKeyboard>,
    keyboard: Keyboard,
    keyboard_window: Option<Rc<WindowInner>>,
    modifiers: Modifiers,
    capslock: Capslock,
    pointer: Pointer,
    /// Whether the window was given the keyboard and not used since, so that
    /// the click that did it can be told apart.
    just_entered: bool,
    /// The user's last action, which shows that a request comes from them.
    serial: u32,
}

/// The connection. Every copy is the same one.
///
/// Nothing in it stays borrowed while a window runs a callback, because
/// callbacks open and close windows.
#[derive(Clone)]
pub(super) struct Client(Rc<Shared>);

struct Shared {
    connection: Connection,
    globals: Rc<Globals>,
    quitting: Cell<bool>,
    windows: RefCell<HashMap<ObjectId, Rc<WindowInner>>>,
    outputs: RefCell<HashMap<ObjectId, Output>>,
    seat: RefCell<Seat>,
    clipboard: RefCell<Clipboard>,
    text_input: RefCell<TextInput>,
    /// Tests have no compositor that can show frames.
    #[cfg(test)]
    draws: Cell<bool>,
}

impl Client {
    pub fn new(
        connection: &Connection,
        globals: &GlobalList,
        queue: &QueueHandle<Self>,
    ) -> Result<Self> {
        let bound = Rc::new(Globals::bind(globals, queue)?);
        let clipboard = Clipboard::new(globals, &bound.seat, queue);
        let text_input = TextInput::new(globals, &bound.seat, queue);
        let this = Self(Rc::new(Shared {
            connection: connection.clone(),
            globals: bound,
            quitting: Cell::new(false),
            windows: RefCell::default(),
            outputs: RefCell::default(),
            seat: RefCell::new(Seat {
                keyboard_device: None,
                keyboard: Keyboard::new(),
                keyboard_window: None,
                modifiers: Modifiers::default(),
                capslock: Capslock::default(),
                pointer: Pointer::default(),
                just_entered: false,
                serial: 0,
            }),
            clipboard: RefCell::new(clipboard),
            text_input: RefCell::new(text_input),
            #[cfg(test)]
            draws: Cell::new(true),
        }));
        for global in globals.contents().clone_list() {
            if global.interface == WlOutput::interface().name {
                this.add_output(globals.registry(), global.name, global.version, queue);
            }
        }
        Ok(this)
    }

    #[cfg(test)]
    pub fn draw_nothing(&self) {
        self.0.draws.set(false);
    }

    #[cfg(test)]
    pub fn use_keyboard(&self, keyboard: Keyboard) {
        self.0.seat.borrow_mut().keyboard = keyboard;
    }

    #[cfg(test)]
    fn draws(&self) -> bool {
        self.0.draws.get()
    }

    #[cfg(not(test))]
    const fn draws(&self) -> bool {
        true
    }

    pub fn is_quitting(&self) -> bool {
        self.0.quitting.get()
    }

    pub fn quit(&self) {
        self.0.quitting.set(true);
    }

    pub fn open_window(
        &self,
        handle: AnyWindowHandle,
        params: &WindowParams,
    ) -> Result<WaylandWindow> {
        let window = WaylandWindow::open(
            self,
            &self.0.connection,
            &self.0.globals,
            handle,
            params,
            self.draws(),
        )?;
        let inner = Rc::clone(window.inner());
        self.0
            .windows
            .borrow_mut()
            .insert(inner.surface().id(), inner);
        Ok(window)
    }

    /// Sprite ends with its last window.
    pub fn forget_window(&self, surface: &ObjectId) {
        let is_it = |window: &mut Rc<WindowInner>| window.surface().id() == *surface;
        {
            let mut seat = self.0.seat.borrow_mut();
            // Dropped later: a window must not be freed while this is borrowed.
            let keyboard = seat.keyboard_window.take_if(is_it);
            let pointer = seat.pointer.window.take_if(is_it);
            drop(seat);
            drop((keyboard, pointer));
        }
        let (window, last) = {
            let mut windows = self.0.windows.borrow_mut();
            (windows.remove(surface), windows.is_empty())
        };
        if window.is_some() && last {
            self.quit();
        }
    }

    pub fn window(&self, surface: &ObjectId) -> Option<Rc<WindowInner>> {
        self.0.windows.borrow().get(surface).cloned()
    }

    pub fn active_window(&self) -> Option<AnyWindowHandle> {
        let seat = self.0.seat.borrow();
        seat.keyboard_window.as_ref().map(|window| window.handle())
    }

    pub fn mouse_position(&self) -> Point<Pixels> {
        self.0.seat.borrow().pointer.position
    }

    pub fn modifiers(&self) -> Modifiers {
        self.0.seat.borrow().modifiers
    }

    pub fn capslock(&self) -> Capslock {
        self.0.seat.borrow().capslock
    }

    pub fn clipboard(&self) -> &RefCell<Clipboard> {
        &self.0.clipboard
    }

    pub fn text_input(&self) -> &RefCell<TextInput> {
        &self.0.text_input
    }

    pub fn copy(&self, item: ClipboardItem) {
        let serial = self.0.seat.borrow().serial;
        let mut clipboard = self.0.clipboard.borrow_mut();
        clipboard.write(item, serial, &self.0.globals.queue);
    }

    /// Waits for the program that has the text, but not for long.
    pub fn paste(&self) -> Option<ClipboardItem> {
        self.0.clipboard.borrow().read(&self.0.connection)
    }

    /// Changes the pointer while it is over the window.
    pub fn set_cursor_style(&self, surface: &ObjectId, style: CursorStyle) {
        let mut seat = self.0.seat.borrow_mut();
        let pointer = &mut seat.pointer;
        let is_over = |window: &Rc<WindowInner>| window.surface().id() == *surface;
        if pointer.style == style || !pointer.window.as_ref().is_some_and(is_over) {
            return;
        }
        pointer.style = style;
        pointer.show_style();
    }

    /// Opens a link, after asking for a token that lets the browser come to
    /// the front.
    pub fn open_url(&self, url: &str) {
        let globals = &self.0.globals;
        let seat = self.0.seat.borrow();
        let Some((activation, window)) = globals.activation.as_ref().zip(
            seat.keyboard_window
                .as_ref()
                .or(seat.pointer.window.as_ref()),
        ) else {
            links::open(url, None);
            return;
        };
        let purpose = Token::OpenUrl(url.to_owned());
        let token = activation.get_activation_token(&globals.queue, purpose);
        token.set_serial(seat.serial, &globals.seat);
        token.set_surface(window.surface());
        token.commit();
    }

    /// Asks the compositor to bring a window to the front. It may only mark
    /// the window as wanting attention, for which it needs the `app_id`.
    pub fn activate(&self, surface: &WlSurface, app_id: Option<&str>) {
        let globals = &self.0.globals;
        let Some(activation) = &globals.activation else {
            return;
        };
        let token =
            activation.get_activation_token(&globals.queue, Token::Activate(surface.clone()));
        if let Some(app_id) = app_id {
            token.set_app_id(app_id.to_owned());
        }
        token.set_serial(self.0.seat.borrow().serial, &globals.seat);
        token.set_surface(surface);
        token.commit();
    }

    pub fn next_repeat(&self) -> Option<Instant> {
        self.0.seat.borrow().keyboard.next_repeat()
    }

    pub fn repeat_key(&self, now: Instant) {
        let repeated = {
            let mut seat = self.0.seat.borrow_mut();
            seat.keyboard.repeat(now).zip(seat.keyboard_window.clone())
        };
        if let Some((event, window)) = repeated {
            window.key_down(event);
        }
    }

    fn add_output(
        &self,
        registry: &WlRegistry,
        name: u32,
        version: u32,
        queue: &QueueHandle<Self>,
    ) {
        // Version 2 says when the description is complete.
        if version < 2 {
            return;
        }
        let output = registry.bind::<WlOutput, _, _>(name, version.min(4), queue, ());
        self.0.outputs.borrow_mut().insert(
            output.id(),
            Output {
                global: name,
                output,
                position: Point::default(),
                pixels: Size::default(),
                scale: 1,
            },
        );
    }

    pub fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        let outputs = self.0.outputs.borrow();
        outputs.values().map(Output::display).collect()
    }

    /// The sharpest of `outputs`.
    pub fn display_of(&self, outputs: &HashSet<ObjectId>) -> Option<Rc<dyn PlatformDisplay>> {
        let known = self.0.outputs.borrow();
        outputs
            .iter()
            .filter_map(|id| known.get(id))
            .max_by_key(|output| output.scale)
            .map(Output::display)
    }

    pub fn largest_scale(&self, outputs: &HashSet<ObjectId>) -> Option<i32> {
        let known = self.0.outputs.borrow();
        outputs
            .iter()
            .filter_map(|id| known.get(id))
            .map(|output| output.scale)
            .max()
    }

    fn update_output_scales(&self) {
        let windows: Vec<_> = self.0.windows.borrow().values().cloned().collect();
        for window in windows {
            window.use_output_scale(self);
        }
    }

    /// Gives the keyboard to a window, or to none.
    fn focus(&self, window: Option<Rc<WindowInner>>) {
        let (previous, unfinished) = {
            let mut seat = self.0.seat.borrow_mut();
            let unfinished = seat.keyboard.leave();
            seat.just_entered = window.is_some();
            (
                std::mem::replace(&mut seat.keyboard_window, window.clone()),
                unfinished,
            )
        };
        if let Some(previous) = previous {
            if let Some(unfinished) = unfinished {
                previous.key(unfinished);
            }
            if !window
                .as_ref()
                .is_some_and(|window| Rc::ptr_eq(window, &previous))
            {
                previous.set_active(false);
            }
        }
        if let Some(window) = window {
            window.set_active(true);
        }
    }

    fn press_button(&self, button: MouseButton, serial: u32) {
        let now = Instant::now();
        let (keyboard_window, unfinished) = {
            let mut seat = self.0.seat.borrow_mut();
            seat.serial = serial;
            (seat.keyboard_window.clone(), seat.keyboard.finish())
        };
        if let Some((window, unfinished)) = keyboard_window.zip(unfinished) {
            window.key(unfinished);
        }
        self.stop_composing();
        let (window, event) = {
            let mut seat = self.0.seat.borrow_mut();
            let first_mouse = std::mem::take(&mut seat.just_entered);
            let modifiers = seat.modifiers;
            let pointer = &mut seat.pointer;
            pointer.pressed = Some(button);
            let event = MouseDownEvent {
                button,
                position: pointer.position,
                modifiers,
                click_count: pointer.clicks.press(button, now, pointer.position),
                first_mouse,
            };
            (pointer.window.clone(), event)
        };
        if let Some(window) = window {
            window.input(PlatformInput::MouseDown(event));
        }
    }

    /// Builds an event for the window under the pointer and sends it there.
    fn pointer_input(&self, input: impl FnOnce(&mut Seat) -> Option<PlatformInput>) {
        let (window, input) = {
            let mut seat = self.0.seat.borrow_mut();
            let input = input(&mut seat);
            (seat.pointer.window.clone(), input)
        };
        if let Some((window, input)) = window.zip(input) {
            window.input(input);
        }
    }
}

// Needed objects that send nothing Sprite uses.
delegate_noop!(Client: ignore WlCompositor);
delegate_noop!(Client: ignore WlRegion);
delegate_noop!(Client: ignore WpViewporter);
delegate_noop!(Client: ignore WpViewport);
delegate_noop!(Client: ignore WpFractionalScaleManagerV1);
delegate_noop!(Client: ignore ZxdgDecorationManagerV1);
delegate_noop!(Client: ignore ZxdgToplevelDecorationV1);
delegate_noop!(Client: ignore XdgActivationV1);
delegate_noop!(Client: ignore WpCursorShapeManagerV1);
delegate_noop!(Client: ignore WpCursorShapeDeviceV1);

impl Dispatch<WlRegistry, GlobalListContents> for Client {
    fn event(
        this: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == WlOutput::interface().name => {
                this.add_output(registry, name, version, queue);
            }
            wl_registry::Event::GlobalRemove { name } => {
                let mut outputs = this.0.outputs.borrow_mut();
                outputs.retain(|_, output| {
                    let stays = output.global != name;
                    if !stays && output.output.version() >= wl_output::REQ_RELEASE_SINCE {
                        output.output.release();
                    }
                    stays
                });
                drop(outputs);
                this.update_output_scales();
            }
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, ()> for Client {
    fn event(
        this: &mut Self,
        output: &WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let done = matches!(event, wl_output::Event::Done);
        if let Some(output) = this.0.outputs.borrow_mut().get_mut(&output.id()) {
            match event {
                wl_output::Event::Geometry { x, y, .. } => {
                    output.position = point(px(x as f32), px(y as f32));
                }
                wl_output::Event::Mode {
                    flags: WEnum::Value(flags),
                    width,
                    height,
                    ..
                } if flags.contains(wl_output::Mode::Current) => {
                    output.pixels = size(px(width as f32), px(height as f32));
                }
                wl_output::Event::Scale { factor } => output.scale = factor,
                _ => {}
            }
        }
        if done {
            this.update_output_scales();
        }
    }
}

/// The compositor is ready for a window's next frame.
impl Dispatch<WlCallback, ObjectId> for Client {
    fn event(
        this: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        surface: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. })
            && let Some(window) = this.window(surface)
        {
            window.frame();
            this.follow_cursor(&window);
        }
    }
}

impl Dispatch<WlSurface, ()> for Client {
    fn event(
        this: &mut Self,
        surface: &WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(window) = this.window(&surface.id()) {
            window.surface_event(event, this);
        }
    }
}

impl Dispatch<XdgWmBase, ()> for Client {
    fn event(
        _: &mut Self,
        wm_base: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ObjectId> for Client {
    fn event(
        this: &mut Self,
        _: &XdgSurface,
        event: xdg_surface::Event,
        surface: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event
            && let Some(window) = this.window(surface)
        {
            window.configure(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ObjectId> for Client {
    fn event(
        this: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        surface: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(window) = this.window(surface) {
            window.toplevel_event(event);
        }
    }
}

impl Dispatch<WpFractionalScaleV1, ObjectId> for Client {
    fn event(
        this: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        surface: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && let Some(window) = this.window(surface)
        {
            window.set_scale(scale as f32 / 120.0);
        }
    }
}

impl Dispatch<XdgActivationTokenV1, Token> for Client {
    fn event(
        this: &mut Self,
        token: &XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        purpose: &Token,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let xdg_activation_token_v1::Event::Done { token: granted } = event else {
            return;
        };
        token.destroy();
        match purpose {
            Token::Activate(surface) => {
                if let Some(activation) = &this.0.globals.activation
                    && this.window(&surface.id()).is_some()
                {
                    activation.activate(granted, surface);
                }
            }
            Token::OpenUrl(url) => links::open(url, Some(&granted)),
        }
    }
}

impl Dispatch<WlSeat, ()> for Client {
    fn event(
        this: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        else {
            return;
        };
        let has_keyboard = capabilities.contains(wl_seat::Capability::Keyboard);
        let has_pointer = capabilities.contains(wl_seat::Capability::Pointer);
        let mut state = this.0.seat.borrow_mut();
        if has_keyboard && state.keyboard_device.is_none() {
            state.keyboard_device = Some(seat.get_keyboard(queue, ()));
        }
        if has_pointer && state.pointer.device.is_none() {
            let device = seat.get_pointer(queue, ());
            state.pointer.cursor = (this.0.globals.cursor_shapes.as_ref())
                .map(|shapes| shapes.get_pointer(&device, queue, ()));
            state.pointer.device = Some(device);
        }
        if !has_pointer && let Some(device) = state.pointer.device.take() {
            if let Some(cursor) = state.pointer.cursor.take() {
                cursor.destroy();
            }
            device.release();
        }
        let keyboard = state.keyboard_device.take_if(|_| !has_keyboard);
        drop(state);
        if let Some(keyboard) = keyboard {
            keyboard.release();
            this.focus(None);
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Client {
    fn event(
        this: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                let mut seat = this.0.seat.borrow_mut();
                if let Err(error) = seat.keyboard.set_keymap(&fd.into(), size) {
                    eprintln!("sprite: {error}");
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                this.0.seat.borrow_mut().keyboard.set_repeat(rate, delay);
            }
            wl_keyboard::Event::Enter {
                serial, surface, ..
            } => {
                this.0.seat.borrow_mut().serial = serial;
                this.focus(this.window(&surface.id()));
            }
            wl_keyboard::Event::Leave { .. } => this.focus(None),
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                let (window, event) = {
                    let mut seat = this.0.seat.borrow_mut();
                    let event = seat.keyboard.set_modifiers(
                        mods_depressed,
                        mods_latched,
                        mods_locked,
                        group,
                    );
                    seat.modifiers = event.modifiers;
                    seat.capslock = event.capslock;
                    (seat.keyboard_window.clone(), event)
                };
                if let Some(window) = window {
                    window.input(PlatformInput::ModifiersChanged(event));
                }
            }
            wl_keyboard::Event::Key {
                serial,
                key,
                state: WEnum::Value(state),
                ..
            } => {
                let mut seat = this.0.seat.borrow_mut();
                let Some(window) = seat.keyboard_window.clone() else {
                    return;
                };
                match state {
                    wl_keyboard::KeyState::Pressed => {
                        seat.serial = serial;
                        let outputs = seat.keyboard.press(key, Instant::now());
                        drop(seat);
                        for output in outputs {
                            window.key(output);
                        }
                    }
                    wl_keyboard::KeyState::Released => {
                        let released = seat.keyboard.release(key);
                        drop(seat);
                        if let Some(event) = released {
                            window.input(PlatformInput::KeyUp(event));
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// Names a button from `<linux/input-event-codes.h>`.
const fn mouse_button(code: u32) -> Option<MouseButton> {
    Some(match code {
        0x110 => MouseButton::Left,
        0x111 => MouseButton::Right,
        0x112 => MouseButton::Middle,
        // The side and back buttons, then the extra and forward ones.
        0x113 | 0x116 => MouseButton::Navigate(NavigationDirection::Back),
        0x114 | 0x115 => MouseButton::Navigate(NavigationDirection::Forward),
        _ => return None,
    })
}

impl Dispatch<WlPointer, ()> for Client {
    fn event(
        this: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                let window = this.window(&surface.id());
                {
                    let mut seat = this.0.seat.borrow_mut();
                    let pointer = &mut seat.pointer;
                    pointer.position = point(px(surface_x as f32), px(surface_y as f32));
                    pointer.pressed = None;
                    pointer.window.clone_from(&window);
                    // The pointer keeps its last shape until someone sets one.
                    pointer.entered = serial;
                    pointer.style = CursorStyle::default();
                    pointer.show_style();
                }
                if let Some(window) = window {
                    window.set_hovered(true);
                }
            }
            wl_pointer::Event::Leave { .. } => {
                let window = {
                    let mut seat = this.0.seat.borrow_mut();
                    seat.pointer.pressed = None;
                    seat.pointer.window.take()
                };
                if let Some(window) = window {
                    window.set_hovered(false);
                }
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => this.pointer_input(|seat| {
                let position = point(px(surface_x as f32), px(surface_y as f32));
                seat.pointer.position = position;
                seat.just_entered = false;
                Some(PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: seat.pointer.pressed,
                    modifiers: seat.modifiers,
                }))
            }),
            wl_pointer::Event::Button {
                serial,
                button,
                state: WEnum::Value(state),
                ..
            } => {
                let Some(button) = mouse_button(button) else {
                    return;
                };
                if state == wl_pointer::ButtonState::Pressed {
                    this.press_button(button, serial);
                } else {
                    this.pointer_input(|seat| {
                        seat.pointer.pressed = None;
                        Some(PlatformInput::MouseUp(MouseUpEvent {
                            button,
                            position: seat.pointer.position,
                            modifiers: seat.modifiers,
                            click_count: seat.pointer.clicks.count,
                        }))
                    });
                }
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => this.scroll(
                |scroll| &mut scroll.pixels,
                axis,
                value as f32 * TOUCHPAD_SPEED,
            ),
            wl_pointer::Event::AxisDiscrete {
                axis: WEnum::Value(axis),
                discrete,
            } => this.scroll(
                |scroll| &mut scroll.lines,
                axis,
                discrete as f32 * SCROLL_LINES,
            ),
            // Replaces `AxisDiscrete` from version 8.
            wl_pointer::Event::AxisValue120 {
                axis: WEnum::Value(axis),
                value120,
            } => this.scroll(
                |scroll| &mut scroll.lines,
                axis,
                value120 as f32 / 120.0 * SCROLL_LINES,
            ),
            wl_pointer::Event::Frame => this.pointer_input(|seat| {
                let delta = seat.pointer.scroll.take()?;
                Some(PlatformInput::ScrollWheel(ScrollWheelEvent {
                    position: seat.pointer.position,
                    delta,
                    modifiers: seat.modifiers,
                    touch_phase: TouchPhase::Moved,
                }))
            }),
            _ => {}
        }
    }
}

impl Client {
    fn scroll(
        &self,
        total: fn(&mut Scroll) -> &mut Option<Point<f32>>,
        axis: wl_pointer::Axis,
        amount: f32,
    ) {
        let mut seat = self.0.seat.borrow_mut();
        let shift = seat.modifiers.shift;
        Scroll::add(total(&mut seat.pointer.scroll), axis, shift, amount);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_clicks_in_one_place_count_together() {
        let start = Instant::now();
        let later = |ms| start + Duration::from_millis(ms);
        let at = |x| point(px(x), px(0.0));
        let (left, right) = (MouseButton::Left, MouseButton::Right);
        let mut clicks = Clicks::default();
        assert_eq!(clicks.press(left, start, at(0.0)), 1);
        assert_eq!(clicks.press(left, later(300), at(5.0)), 2);
        assert_eq!(clicks.press(left, later(600), at(5.0)), 3);
        assert_eq!(clicks.press(left, later(1100), at(5.0)), 1, "too late");
        assert_eq!(clicks.press(left, later(1200), at(11.0)), 1, "too far");
        assert_eq!(
            clicks.press(right, later(1300), at(11.0)),
            1,
            "another button"
        );
    }

    #[test]
    fn a_wheel_scrolls_by_lines_and_a_touchpad_by_pixels() {
        let (up_down, sideways) = (
            wl_pointer::Axis::VerticalScroll,
            wl_pointer::Axis::HorizontalScroll,
        );
        let mut scroll = Scroll::default();
        assert!(scroll.take().is_none());
        Scroll::add(&mut scroll.pixels, up_down, false, 15.0);
        Scroll::add(&mut scroll.pixels, sideways, false, -2.0);
        let Some(ScrollDelta::Pixels(by)) = scroll.take() else {
            panic!("a touchpad scrolls by pixels");
        };
        assert_eq!((by.x.0, by.y.0), (2.0, -15.0));

        Scroll::add(&mut scroll.pixels, up_down, true, 15.0);
        Scroll::add(&mut scroll.lines, up_down, true, SCROLL_LINES);
        let Some(ScrollDelta::Lines(by)) = scroll.take() else {
            panic!("a wheel scrolls by lines");
        };
        assert_eq!((by.x, by.y), (-3.0, 0.0), "Shift scrolls sideways");
        assert!(scroll.take().is_none());
    }

    #[test]
    fn extra_mouse_buttons_go_back_and_forward() {
        let back = MouseButton::Navigate(NavigationDirection::Back);
        assert_eq!(mouse_button(0x113), Some(back));
        assert_eq!(mouse_button(0x120), None);
    }
}
