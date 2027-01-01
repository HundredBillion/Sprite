// SPDX-License-Identifier: Apache-2.0
// Copyright Zed Industries, Inc.
// Adapted for Sprite from GPUI 0.2.2, `src/platform/linux/wayland/window.rs`,
// with Sprite's changes from v0.9.1: https://github.com/zed-industries/zed.
// Changed to draw with `wgpu`, to use no client-side decorations, and to keep
// frames coming when Sprite has nothing to draw.

//! One Wayland window.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Arc;

use wayland_client::backend::ObjectId;
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Proxy as _};
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::WpFractionalScaleV1;
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::{
    self, ZxdgToplevelDecorationV1,
};
use wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface;
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wgpu::rwh;

use super::client::{Client, Globals};
use crate::geometry::{Bounds, Pixels, Point, Size, px, size};
use crate::gpu::GpuBackend;
use crate::gpu::wgpu::WgpuGpu;
use crate::input::{
    Capslock, DispatchEventResult, KeyDownEvent, Modifiers, PlatformInput, PlatformInputHandler,
};
use crate::platform::linux::KeyOutput;
use crate::platform::{
    AnyWindowHandle, CursorStyle, FrameWaker, PlatformDisplay, PlatformError, PlatformWindow,
    RequestFrameOptions, Result, WindowBackgroundAppearance, WindowBounds, WindowParams,
};

type ResizeCallback = Box<dyn FnMut(Size<Pixels>, f32)>;

#[derive(Default)]
struct Callbacks {
    request_frame: Option<Box<dyn FnMut(RequestFrameOptions)>>,
    input: Option<Box<dyn FnMut(PlatformInput) -> DispatchEventResult>>,
    active_status_change: Option<Box<dyn FnMut(bool)>>,
    hover_status_change: Option<Box<dyn FnMut(bool)>>,
    resize: Option<ResizeCallback>,
    should_close: Option<Box<dyn FnMut() -> bool>>,
    close: Option<Box<dyn FnOnce()>>,
}

/// What the compositor asks for, until it says that this is all.
#[derive(Clone, Copy, Default)]
struct Configure {
    size: Option<Size<Pixels>>,
    fullscreen: bool,
    maximized: bool,
    resizing: bool,
}

struct State {
    configured: bool,
    frame_delivery: bool,
    frame_pending: bool,
    /// Whether the frame being drawn reached the compositor.
    presented: bool,
    force_render: bool,
    /// Limits interactive resizing to one size for each frame.
    resize_throttle: bool,
    pending: Configure,
    size: Size<Pixels>,
    /// The size to go back to after full screen.
    floating_size: Size<Pixels>,
    scale: f32,
    fullscreen: bool,
    maximized: bool,
    active: bool,
    hovered: bool,
    opaque: bool,
    outputs: HashSet<ObjectId>,
    title: String,
    input_handler: Option<PlatformInputHandler>,
}

/// The window as the connection sees it.
pub(super) struct WindowInner {
    handle: AnyWindowHandle,
    app_id: Option<String>,
    globals: Rc<Globals>,
    surface: WlSurface,
    xdg_surface: XdgSurface,
    toplevel: XdgToplevel,
    decoration: Option<ZxdgToplevelDecorationV1>,
    viewport: Option<WpViewport>,
    fractional_scale: Option<WpFractionalScaleV1>,
    state: RefCell<State>,
    callbacks: RefCell<Callbacks>,
}

/// Lets `wgpu` draw into the window. It keeps the connection and the surface
/// alive for as long as the GPU uses them.
struct DrawTarget {
    connection: Connection,
    surface: WlSurface,
}

impl rwh::HasWindowHandle for DrawTarget {
    fn window_handle(&self) -> std::result::Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        let surface =
            NonNull::new(self.surface.id().as_ptr().cast()).ok_or(rwh::HandleError::Unavailable)?;
        let handle = rwh::WaylandWindowHandle::new(surface);
        // SAFETY: `WaylandWindow` destroys the surface only after its GPU,
        // which holds this target.
        Ok(unsafe { rwh::WindowHandle::borrow_raw(handle.into()) })
    }
}

impl rwh::HasDisplayHandle for DrawTarget {
    fn display_handle(&self) -> std::result::Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        let display = NonNull::new(self.connection.backend().display_ptr().cast())
            .ok_or(rwh::HandleError::Unavailable)?;
        let handle = rwh::WaylandDisplayHandle::new(display);
        // SAFETY: `self.connection` keeps the display open.
        Ok(unsafe { rwh::DisplayHandle::borrow_raw(handle.into()) })
    }
}

impl WindowInner {
    pub(super) fn surface(&self) -> &WlSurface {
        &self.surface
    }

    pub(super) const fn handle(&self) -> AnyWindowHandle {
        self.handle
    }

    /// Runs a callback. Nothing is borrowed meanwhile, because callbacks call
    /// back into the window.
    fn call<T, R>(
        &self,
        slot: fn(&mut Callbacks) -> &mut Option<T>,
        run: impl FnOnce(&mut T) -> R,
    ) -> Option<R> {
        let mut callback = slot(&mut self.callbacks.borrow_mut()).take()?;
        let result = run(&mut callback);
        slot(&mut self.callbacks.borrow_mut()).get_or_insert(callback);
        Some(result)
    }

    fn with_input_handler(&self, run: impl FnOnce(&mut PlatformInputHandler)) {
        let handler = self.state.borrow_mut().input_handler.take();
        if let Some(mut handler) = handler {
            run(&mut handler);
            self.state.borrow_mut().input_handler.get_or_insert(handler);
        }
    }

    /// Where the text cursor is: its left, top, width and height.
    pub(super) fn cursor_area(&self) -> Option<[i32; 4]> {
        let mut area = None;
        self.with_input_handler(|handler| area = handler.bounds_for_range(0..0));
        area.map(|area| {
            let edges = [
                area.origin.x,
                area.origin.y,
                area.size.width,
                area.size.height,
            ];
            edges.map(|edge| edge.0.round() as i32)
        })
    }

    /// Asks the compositor to say when the next frame should be drawn. This
    /// takes effect with the next commit.
    fn request_frame(&self, state: &mut State) {
        self.surface.frame(&self.globals.queue, self.surface.id());
        state.frame_pending = true;
    }

    fn set_frame_delivery(&self, active: bool) {
        let mut state = self.state.borrow_mut();
        state.frame_delivery = active;
        // Drawing before the compositor gives a size is a protocol error.
        if active && state.configured && !state.frame_pending {
            self.request_frame(&mut state);
            self.surface.commit();
        }
    }

    /// Draws a frame, if there is anything new.
    pub(super) fn frame(&self) {
        let options = {
            let mut state = self.state.borrow_mut();
            state.frame_pending = false;
            state.resize_throttle = false;
            if !state.frame_delivery {
                return;
            }
            self.request_frame(&mut state);
            state.presented = false;
            RequestFrameOptions {
                force_render: std::mem::take(&mut state.force_render),
                ..Default::default()
            }
        };
        self.call(
            |callbacks| &mut callbacks.request_frame,
            |draw| draw(options),
        );
        // Drawing commits the surface. Without a commit the compositor would
        // never answer the request for the next frame.
        if !self.state.borrow().presented {
            self.surface.commit();
        }
    }

    pub(super) fn toplevel_event(&self, event: xdg_toplevel::Event) {
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                let mut pending = Configure {
                    size: (width > 0 && height > 0)
                        .then(|| size(px(width as f32), px(height as f32))),
                    ..Default::default()
                };
                for state in states.as_chunks().0 {
                    let state = u32::from_ne_bytes(*state);
                    pending.fullscreen |= state == xdg_toplevel::State::Fullscreen as u32;
                    pending.maximized |= state == xdg_toplevel::State::Maximized as u32;
                    pending.resizing |= state == xdg_toplevel::State::Resizing as u32;
                }
                self.state.borrow_mut().pending = pending;
            }
            xdg_toplevel::Event::Close => {
                let close = self.call(|callbacks| &mut callbacks.should_close, |ask| ask());
                if close.unwrap_or(true) {
                    let close = self.callbacks.borrow_mut().close.take();
                    if let Some(close) = close {
                        close();
                    }
                }
            }
            _ => {}
        }
    }

    /// The compositor described the whole of the next state.
    pub(super) fn configure(&self, serial: u32) {
        let (size, first) = {
            let mut state = self.state.borrow_mut();
            let pending = state.pending;
            let filled = pending.fullscreen || pending.maximized;
            let was_filled = state.fullscreen || state.maximized;
            state.fullscreen = pending.fullscreen;
            state.maximized = pending.maximized;
            if pending.resizing && state.resize_throttle {
                return;
            }
            let size = pending.size.unwrap_or(if was_filled && !filled {
                state.floating_size
            } else {
                state.size
            });
            if !filled {
                state.floating_size = size;
            }
            // The same size draws no frame, which would lift the limit.
            state.resize_throttle = pending.resizing && size != state.size;
            (size, !std::mem::replace(&mut state.configured, true))
        };
        self.xdg_surface.ack_configure(serial);
        self.set_size_and_scale(Some(size), None);
        if first {
            self.frame();
        }
    }

    pub(super) fn set_scale(&self, scale: f32) {
        self.set_size_and_scale(None, Some(scale));
    }

    fn set_size_and_scale(&self, size: Option<Size<Pixels>>, scale: Option<f32>) {
        let (size, scale) = {
            let mut state = self.state.borrow_mut();
            let next = (size.unwrap_or(state.size), scale.unwrap_or(state.scale));
            if next == (state.size, state.scale) {
                return;
            }
            (state.size, state.scale) = next;
            next
        };
        self.update_surface();
        self.call(
            |callbacks| &mut callbacks.resize,
            |resize| resize(size, scale),
        );
    }

    /// Tells the compositor the size of the window and which part hides what
    /// is behind it.
    fn update_surface(&self) {
        let state = self.state.borrow();
        let (width, height) = (state.size.width.0 as i32, state.size.height.0 as i32);
        if let Some(viewport) = &self.viewport {
            viewport.set_destination(width.max(1), height.max(1));
        }
        if state.opaque {
            let region = self
                .globals
                .compositor
                .create_region(&self.globals.queue, ());
            region.add(0, 0, width, height);
            self.surface.set_opaque_region(Some(&region));
            region.destroy();
        } else {
            self.surface.set_opaque_region(None);
        }
    }

    pub(super) fn surface_event(&self, event: wl_surface::Event, client: &Client) {
        match event {
            wl_surface::Event::Enter { output } => {
                self.state.borrow_mut().outputs.insert(output.id());
                self.use_output_scale(client);
            }
            wl_surface::Event::Leave { output } => {
                self.state.borrow_mut().outputs.remove(&output.id());
                self.use_output_scale(client);
            }
            wl_surface::Event::PreferredBufferScale { factor }
                if self.fractional_scale.is_none() =>
            {
                self.surface.set_buffer_scale(factor);
                self.set_scale(factor as f32);
            }
            _ => {}
        }
    }

    /// Follows the displays the window is on, for compositors that do not say
    /// which scale they prefer.
    pub(super) fn use_output_scale(&self, client: &Client) {
        if self.fractional_scale.is_some()
            || self.surface.version() >= wl_surface::EVT_PREFERRED_BUFFER_SCALE_SINCE
        {
            return;
        }
        let scale = client.largest_scale(&self.state.borrow().outputs);
        if let Some(scale) = scale {
            self.surface.set_buffer_scale(scale);
            self.set_scale(scale as f32);
        }
    }

    pub(super) fn input(&self, input: PlatformInput) -> DispatchEventResult {
        self.call(|callbacks| &mut callbacks.input, |handle| handle(input))
            .unwrap_or_default()
    }

    pub(super) fn key(&self, output: KeyOutput) {
        match output {
            KeyOutput::Key(event) => self.key_down(event),
            KeyOutput::Preedit(text) => self.with_input_handler(|handler| {
                if !text.is_empty() {
                    handler.replace_and_mark_text_in_range(None, &text, None);
                } else if let Some(marked) = handler.marked_text_range() {
                    handler.replace_text_in_range(Some(marked), "");
                }
            }),
            KeyOutput::Commit(text) => {
                self.with_input_handler(|handler| handler.replace_text_in_range(None, &text));
            }
        }
    }

    /// Offers a key to Sprite, then types it if nothing used it.
    pub(super) fn key_down(&self, event: KeyDownEvent) {
        let text = event
            .keystroke
            .key_char
            .clone()
            .filter(|_| event.keystroke.modifiers.is_subset_of(&Modifiers::shift()));
        let result = self.input(PlatformInput::KeyDown(event));
        if result.propagate
            && !result.default_prevented
            && let Some(text) = text
        {
            self.with_input_handler(|handler| {
                handler.replace_text_in_range_from_key(None, &text);
            });
        }
    }

    pub(super) fn set_active(&self, active: bool) {
        if std::mem::replace(&mut self.state.borrow_mut().active, active) != active {
            self.call(
                |callbacks| &mut callbacks.active_status_change,
                |changed| changed(active),
            );
        }
    }

    pub(super) fn set_hovered(&self, hovered: bool) {
        if std::mem::replace(&mut self.state.borrow_mut().hovered, hovered) != hovered {
            self.call(
                |callbacks| &mut callbacks.hover_status_change,
                |changed| changed(hovered),
            );
        }
    }
}

/// The window as Sprite sees it.
pub struct WaylandWindow {
    /// `None` only in tests without a compositor that can show frames.
    gpu: Option<WgpuGpu>,
    window: Rc<WindowInner>,
    client: Client,
}

impl WaylandWindow {
    pub(super) fn open(
        client: &Client,
        connection: &Connection,
        globals: &Rc<Globals>,
        handle: AnyWindowHandle,
        params: &WindowParams,
        draws: bool,
    ) -> Result<Self> {
        let queue = &globals.queue;
        let surface = globals.compositor.create_surface(queue, ());
        let id = surface.id();
        let xdg_surface = globals.wm_base.get_xdg_surface(&surface, queue, id.clone());
        let toplevel = xdg_surface.get_toplevel(queue, id.clone());
        let title = params
            .titlebar
            .as_ref()
            .and_then(|titlebar| titlebar.title.as_ref())
            .map(ToString::to_string)
            .unwrap_or_default();
        toplevel.set_title(title.clone());
        if let Some(app_id) = &params.app_id {
            toplevel.set_app_id(app_id.clone());
        }
        if let Some(least) = params.window_min_size {
            toplevel.set_min_size(least.width.0 as i32, least.height.0 as i32);
        }
        // Where a compositor offers none, as on GNOME, the window has no title bar.
        let decoration = globals.decorations.as_ref().map(|decorations| {
            let decoration = decorations.get_toplevel_decoration(&toplevel, queue, ());
            decoration.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
            decoration
        });
        let viewport = globals
            .viewporter
            .as_ref()
            .map(|viewporter| viewporter.get_viewport(&surface, queue, ()));
        // A fractional scale needs a viewport to state the size of the window.
        let fractional_scale = globals
            .fractional_scale
            .as_ref()
            .filter(|_| viewport.is_some())
            .map(|scales| scales.get_fractional_scale(&surface, queue, id));

        let mut this = Self {
            gpu: None,
            window: Rc::new(WindowInner {
                handle,
                app_id: params.app_id.clone(),
                globals: Rc::clone(globals),
                surface: surface.clone(),
                xdg_surface,
                toplevel,
                decoration,
                viewport,
                fractional_scale,
                state: RefCell::new(State {
                    configured: false,
                    frame_delivery: true,
                    frame_pending: false,
                    presented: false,
                    force_render: false,
                    resize_throttle: false,
                    pending: Configure::default(),
                    size: params.bounds.size,
                    floating_size: params.bounds.size,
                    scale: 1.0,
                    fullscreen: false,
                    maximized: false,
                    active: false,
                    hovered: false,
                    opaque: true,
                    outputs: HashSet::new(),
                    title,
                    input_handler: None,
                }),
                callbacks: RefCell::default(),
            }),
            client: client.clone(),
        };
        if draws {
            let target = DrawTarget {
                connection: connection.clone(),
                surface: surface.clone(),
            };
            let gpu = WgpuGpu::new_for_window(
                Arc::new(target),
                params.bounds.size.to_surface_pixels(1.0),
                1.0,
                params.atlas_page_size,
                params.vram_budget_bytes,
            )
            .map_err(|error| PlatformError::WindowCreationFailed(error.to_string()))?;
            this.gpu = Some(gpu);
        }
        this.window.update_surface();
        surface.commit();
        Ok(this)
    }

    pub(super) const fn inner(&self) -> &Rc<WindowInner> {
        &self.window
    }
}

impl Drop for WaylandWindow {
    fn drop(&mut self) {
        // The GPU draws into the surface, so it goes first.
        self.gpu = None;
        let window = &self.window;
        self.client.forget_window(&window.surface.id());
        if let Some(fractional_scale) = &window.fractional_scale {
            fractional_scale.destroy();
        }
        if let Some(viewport) = &window.viewport {
            viewport.destroy();
        }
        if let Some(decoration) = &window.decoration {
            decoration.destroy();
        }
        window.toplevel.destroy();
        window.xdg_surface.destroy();
        window.surface.destroy();
    }
}

impl PlatformWindow for WaylandWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        Bounds::new(Point::default(), self.content_size())
    }

    fn is_maximized(&self) -> bool {
        self.window.state.borrow().maximized
    }

    fn window_bounds(&self) -> WindowBounds {
        let state = self.window.state.borrow();
        let floating = Bounds::new(Point::default(), state.floating_size);
        if state.fullscreen {
            WindowBounds::Fullscreen(floating)
        } else if state.maximized {
            WindowBounds::Maximized(floating)
        } else {
            WindowBounds::Windowed(Bounds::new(Point::default(), state.size))
        }
    }

    fn content_size(&self) -> Size<Pixels> {
        self.window.state.borrow().size
    }

    fn resize(&mut self, size: Size<Pixels>) {
        self.window.set_size_and_scale(Some(size), None);
    }

    fn scale_factor(&self) -> f32 {
        self.window.state.borrow().scale
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        self.client.display_of(&self.window.state.borrow().outputs)
    }

    fn mouse_position(&self) -> Point<Pixels> {
        self.client.mouse_position()
    }

    fn modifiers(&self) -> Modifiers {
        self.client.modifiers()
    }

    fn capslock(&self) -> Capslock {
        self.client.capslock()
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.window.state.borrow_mut().input_handler = Some(input_handler);
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.window.state.borrow_mut().input_handler.take()
    }

    fn activate(&self) {
        self.client
            .activate(&self.window.surface, self.window.app_id.as_deref());
    }

    fn is_active(&self) -> bool {
        self.window.state.borrow().active
    }

    fn is_hovered(&self) -> bool {
        self.window.state.borrow().hovered
    }

    fn set_title(&mut self, title: &str) {
        title.clone_into(&mut self.window.state.borrow_mut().title);
        self.window.toplevel.set_title(title.to_owned());
    }

    fn get_title(&self) -> String {
        self.window.state.borrow().title.clone()
    }

    fn set_background_appearance(&self, background: WindowBackgroundAppearance) {
        self.window.state.borrow_mut().opaque = background == WindowBackgroundAppearance::Opaque;
        self.window.update_surface();
    }

    fn minimize(&self) {
        self.window.toplevel.set_minimized();
    }

    fn zoom(&self) {
        if self.is_maximized() {
            self.window.toplevel.unset_maximized();
        } else {
            self.window.toplevel.set_maximized();
        }
    }

    fn toggle_fullscreen(&self) {
        if self.is_fullscreen() {
            self.window.toplevel.unset_fullscreen();
        } else {
            self.window.toplevel.set_fullscreen(None);
        }
    }

    fn is_fullscreen(&self) -> bool {
        self.window.state.borrow().fullscreen
    }

    fn wanted_cursor_style(&self, style: CursorStyle) {
        self.client
            .set_cursor_style(&self.window.surface.id(), style);
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.window.callbacks.borrow_mut().request_frame = Some(callback);
    }

    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        self.window.callbacks.borrow_mut().input = Some(callback);
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.window.callbacks.borrow_mut().active_status_change = Some(callback);
    }

    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.window.callbacks.borrow_mut().hover_status_change = Some(callback);
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.window.callbacks.borrow_mut().resize = Some(callback);
    }

    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.window.callbacks.borrow_mut().should_close = Some(callback);
    }

    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.window.callbacks.borrow_mut().close = Some(callback);
    }

    fn set_frame_delivery(&self, active: bool) {
        self.window.set_frame_delivery(active);
    }

    fn frame_waker(&self) -> Option<FrameWaker> {
        let window = Rc::downgrade(&self.window);
        Some(Rc::new(move || {
            if let Some(window) = window.upgrade() {
                window.set_frame_delivery(true);
            }
        }))
    }

    fn completed_frame(&self) {
        let shown = self.gpu.as_ref().is_some_and(|gpu| gpu.last_frame().shown);
        let mut state = self.window.state.borrow_mut();
        state.presented = shown;
        // Try again with the next frame.
        state.force_render |= self.gpu.is_some() && !shown;
    }

    fn gpu_backend_mut(&mut self) -> Option<&mut dyn GpuBackend> {
        self.gpu.as_mut().map(|gpu| gpu as &mut dyn GpuBackend)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
