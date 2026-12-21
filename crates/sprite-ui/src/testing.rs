//! Deterministic headless testing harness (`TestPlatform`, `TestWindow`, `TestAppContext`,
//! `TestApp`, `VisualTestContext`, `VisualTestWindow`).

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;
use std::sync::Arc;

use crate::app::{App, AppCell, AppContext, BorrowAppContext as _, Context, VisualContext, Window};
use crate::entity::{AnyView, Entity, Global, Render, Reservation, Result};
use crate::executor::{
    BackgroundExecutor, ForegroundExecutor, PlatformDispatcher, SplitMix64, Task, TestDispatcher,
};
use crate::geometry::{Bounds, Pixels, Point, Size, point, px, size};
use crate::gpu::test_gpu::TestGpu;
use crate::gpu::{DrawnPrimitive, GpuBackend};
use crate::input::{
    Capslock, DispatchEventResult, KeyDownEvent, Keystroke, Modifiers, ModifiersChangedEvent,
    MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
    PlatformInputHandler,
};
use crate::platform::{
    AnyWindowHandle, ClipboardItem, CursorStyle, DisplayId, NoopTextBackend, Platform,
    PlatformDisplay, PlatformError, PlatformWindow, RequestFrameOptions, TerminateReply,
    TestTerminateRequest, TextSystem, WindowAppearance, WindowBounds, WindowHandle, WindowOptions,
    WindowParams, ink_test_glyphs as set_ink_test_glyphs,
};

#[derive(Debug)]
struct TestDisplay;

impl PlatformDisplay for TestDisplay {
    fn id(&self) -> DisplayId {
        DisplayId(1)
    }

    fn bounds(&self) -> Bounds<Pixels> {
        Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0)))
    }
}

type ResizeCallback = Box<dyn FnMut(Size<Pixels>, f32)>;

#[derive(Default)]
struct TestWindowCallbacks {
    on_request_frame: Option<Box<dyn FnMut(RequestFrameOptions)>>,
    on_input: Option<Box<dyn FnMut(PlatformInput) -> DispatchEventResult>>,
    on_active_status_change: Option<Box<dyn FnMut(bool)>>,
    on_hover_status_change: Option<Box<dyn FnMut(bool)>>,
    on_resize: Option<ResizeCallback>,
    on_moved: Option<Box<dyn FnMut()>>,
    on_should_close: Option<Box<dyn FnMut() -> bool>>,
    on_close: Option<Box<dyn FnOnce()>>,
    on_appearance_changed: Option<Box<dyn FnMut()>>,
}

struct TestWindowInner {
    handle: AnyWindowHandle,
    bounds: Bounds<Pixels>,
    scale_factor: f32,
    appearance: WindowAppearance,
    title: String,
    active: bool,
    hovered: bool,
    fullscreen: bool,
    edited: bool,
    mouse_position: Point<Pixels>,
    modifiers: Modifiers,
    capslock: Capslock,
    cursor_style: CursorStyle,
    input_handler: Option<PlatformInputHandler>,
    callbacks: TestWindowCallbacks,
}

/// Headless [`PlatformWindow`] implementation used by [`TestPlatform`] and [`VisualTestContext`].
pub struct TestWindow {
    inner: Rc<RefCell<TestWindowInner>>,
}

impl TestWindow {
    /// Returns the window's [`AnyWindowHandle`].
    pub fn handle(&self) -> AnyWindowHandle {
        self.inner.borrow().handle
    }

    /// Updates simulated window size and invokes the registered resize callback, if any.
    pub fn set_size(&self, new_size: Size<Pixels>) {
        let (scale, mut on_resize) = {
            let mut inner = self.inner.borrow_mut();
            inner.bounds.size = new_size;
            (inner.scale_factor, inner.callbacks.on_resize.take())
        };
        if let Some(ref mut cb) = on_resize {
            cb(new_size, scale);
            let mut inner = self.inner.borrow_mut();
            if inner.callbacks.on_resize.is_none() {
                inner.callbacks.on_resize = on_resize;
            }
        }
    }

    /// Updates simulated backing scale factor and invokes the registered resize callback, if any.
    pub fn set_scale_factor(&self, scale_factor: f32) {
        let (sz, mut on_resize) = {
            let mut inner = self.inner.borrow_mut();
            inner.scale_factor = scale_factor;
            (inner.bounds.size, inner.callbacks.on_resize.take())
        };
        if let Some(ref mut cb) = on_resize {
            cb(sz, scale_factor);
            let mut inner = self.inner.borrow_mut();
            if inner.callbacks.on_resize.is_none() {
                inner.callbacks.on_resize = on_resize;
            }
        }
    }

    /// Updates simulated active status and invokes the registered callback, if any.
    pub fn set_active(&self, active: bool) {
        let mut cb = {
            let mut inner = self.inner.borrow_mut();
            inner.active = active;
            inner.callbacks.on_active_status_change.take()
        };
        if let Some(ref mut func) = cb {
            func(active);
            let mut inner = self.inner.borrow_mut();
            if inner.callbacks.on_active_status_change.is_none() {
                inner.callbacks.on_active_status_change = cb;
            }
        }
    }

    /// Updates simulated pointer position.
    pub fn set_mouse_position(&self, position: Point<Pixels>) {
        self.inner.borrow_mut().mouse_position = position;
    }

    /// Updates simulated keyboard modifiers.
    pub fn set_modifiers(&self, modifiers: Modifiers) {
        self.inner.borrow_mut().modifiers = modifiers;
    }

    /// Invokes the registered close callback once, if present.
    pub fn close_window(&self) {
        let cb = self.inner.borrow_mut().callbacks.on_close.take();
        if let Some(func) = cb {
            func();
        }
    }
}

impl PlatformWindow for TestWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        self.inner.borrow().bounds
    }

    fn content_size(&self) -> Size<Pixels> {
        self.inner.borrow().bounds.size
    }

    fn resize(&mut self, size: Size<Pixels>) {
        self.set_size(size);
    }

    fn scale_factor(&self) -> f32 {
        self.inner.borrow().scale_factor
    }

    fn appearance(&self) -> WindowAppearance {
        self.inner.borrow().appearance
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        Some(Rc::new(TestDisplay))
    }

    fn mouse_position(&self) -> Point<Pixels> {
        self.inner.borrow().mouse_position
    }

    fn modifiers(&self) -> Modifiers {
        self.inner.borrow().modifiers
    }

    fn capslock(&self) -> Capslock {
        self.inner.borrow().capslock
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.inner.borrow_mut().input_handler = Some(input_handler);
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.inner.borrow_mut().input_handler.take()
    }

    fn activate(&self) {
        self.set_active(true);
    }

    fn is_active(&self) -> bool {
        self.inner.borrow().active
    }

    fn is_hovered(&self) -> bool {
        self.inner.borrow().hovered
    }

    fn set_title(&mut self, title: &str) {
        self.inner.borrow_mut().title = title.to_owned();
    }

    fn get_title(&self) -> String {
        self.inner.borrow().title.clone()
    }

    fn toggle_fullscreen(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.fullscreen = !inner.fullscreen;
    }

    fn is_fullscreen(&self) -> bool {
        self.inner.borrow().fullscreen
    }

    fn set_edited(&mut self, edited: bool) {
        self.inner.borrow_mut().edited = edited;
    }

    fn set_cursor_style(&self, style: CursorStyle) {
        self.inner.borrow_mut().cursor_style = style;
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.inner.borrow_mut().callbacks.on_request_frame = Some(callback);
    }

    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        self.inner.borrow_mut().callbacks.on_input = Some(callback);
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.inner.borrow_mut().callbacks.on_active_status_change = Some(callback);
    }

    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.inner.borrow_mut().callbacks.on_hover_status_change = Some(callback);
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.inner.borrow_mut().callbacks.on_resize = Some(callback);
    }

    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.inner.borrow_mut().callbacks.on_moved = Some(callback);
    }

    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.inner.borrow_mut().callbacks.on_should_close = Some(callback);
    }

    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.inner.borrow_mut().callbacks.on_close = Some(callback);
    }

    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        self.inner.borrow_mut().callbacks.on_appearance_changed = Some(callback);
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[derive(Default)]
struct TestPlatformCallbacks {
    on_quit: Option<Box<dyn FnMut()>>,
    on_reopen: Option<Box<dyn FnMut()>>,
    on_open_urls: Option<Box<dyn FnMut(Vec<String>)>>,
    on_should_terminate: Option<Box<dyn FnMut(TerminateReply)>>,
    on_keyboard_layout_change: Option<Box<dyn FnMut()>>,
}

/// Deterministic test [`Platform`] backed by [`TestDispatcher`].
pub struct TestPlatform {
    dispatcher: Arc<TestDispatcher>,
    background_executor: BackgroundExecutor,
    foreground_executor: ForegroundExecutor,
    text_system: Arc<TextSystem>,
    clipboard: RefCell<Option<ClipboardItem>>,
    cursor_style: Cell<CursorStyle>,
    active_window: Cell<Option<AnyWindowHandle>>,
    opened_urls: RefCell<Vec<String>>,
    quitting: Cell<bool>,
    callbacks: RefCell<TestPlatformCallbacks>,
}

impl Default for TestPlatform {
    fn default() -> Self {
        Self::new()
    }
}

impl TestPlatform {
    /// Creates a [`TestPlatform`] seeded via `SplitMix64::from_env()`.
    pub fn new() -> Self {
        Self::with_dispatcher(Arc::new(TestDispatcher::new(SplitMix64::from_env())))
    }

    /// Creates a [`TestPlatform`] with an explicit deterministic PRNG seed.
    pub fn with_seed(seed: u64) -> Self {
        Self::with_dispatcher(Arc::new(TestDispatcher::new(SplitMix64::new(seed))))
    }

    fn with_dispatcher(dispatcher: Arc<TestDispatcher>) -> Self {
        let dispatcher_trait: Arc<dyn PlatformDispatcher> =
            Arc::clone(&dispatcher) as Arc<dyn PlatformDispatcher>;
        let background_executor = BackgroundExecutor::new(Arc::clone(&dispatcher_trait));
        let foreground_executor = ForegroundExecutor::new(dispatcher_trait);
        let text_system = Arc::new(TextSystem::new(Arc::new(NoopTextBackend::new())));
        Self {
            dispatcher,
            background_executor,
            foreground_executor,
            text_system,
            clipboard: RefCell::new(None),
            cursor_style: Cell::new(CursorStyle::Arrow),
            active_window: Cell::new(None),
            opened_urls: RefCell::new(Vec::new()),
            quitting: Cell::new(false),
            callbacks: RefCell::new(TestPlatformCallbacks::default()),
        }
    }

    /// Returns the underlying deterministic [`TestDispatcher`].
    pub const fn dispatcher(&self) -> &Arc<TestDispatcher> {
        &self.dispatcher
    }

    /// Returns the most recently opened external URL passed via `App::open_url`, if any.
    pub fn opened_url(&self) -> Option<String> {
        self.opened_urls.borrow().last().cloned()
    }

    /// Returns all URLs opened via `App::open_url` in chronological order.
    pub fn opened_urls(&self) -> Vec<String> {
        self.opened_urls.borrow().clone()
    }

    /// Returns `true` if `Platform::quit` was invoked.
    pub fn did_quit(&self) -> bool {
        self.quitting.get()
    }

    /// Overrides the active window tracked by the platform.
    pub fn set_active_window(&self, handle: Option<AnyWindowHandle>) {
        self.active_window.set(handle);
    }
}

impl Platform for TestPlatform {
    fn background_executor(&self) -> BackgroundExecutor {
        self.background_executor.clone()
    }

    fn foreground_executor(&self) -> ForegroundExecutor {
        self.foreground_executor.clone()
    }

    fn text_system(&self) -> Arc<TextSystem> {
        Arc::clone(&self.text_system)
    }

    fn run(&self, on_finish_launching: Box<dyn FnOnce()>) {
        on_finish_launching();
        self.dispatcher.run_until_parked();
        let on_quit = self.callbacks.borrow_mut().on_quit.take();
        if let Some(mut cb) = on_quit {
            cb();
        }
    }

    fn quit(&self) {
        self.quitting.set(true);
        let on_quit = self.callbacks.borrow_mut().on_quit.take();
        if let Some(mut cb) = on_quit {
            cb();
        }
    }

    fn activate(&self, _ignoring_other_apps: bool) {}

    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        vec![Rc::new(TestDisplay)]
    }

    fn active_window(&self) -> Option<AnyWindowHandle> {
        self.active_window.get()
    }

    fn open_window(
        &self,
        handle: AnyWindowHandle,
        params: WindowParams,
    ) -> std::result::Result<Box<dyn PlatformWindow>, PlatformError> {
        let title = params
            .titlebar
            .and_then(|tb| tb.title)
            .map(|s| s.as_str().to_owned())
            .unwrap_or_default();
        if params.focus {
            self.active_window.set(Some(handle));
        }
        Ok(Box::new(TestWindow {
            inner: Rc::new(RefCell::new(TestWindowInner {
                handle,
                bounds: params.bounds,
                scale_factor: 2.0,
                appearance: WindowAppearance::Light,
                title,
                active: params.focus,
                hovered: false,
                fullscreen: false,
                edited: false,
                mouse_position: Point::default(),
                modifiers: Modifiers::default(),
                capslock: Capslock::default(),
                cursor_style: CursorStyle::Arrow,
                input_handler: None,
                callbacks: TestWindowCallbacks::default(),
            })),
        }))
    }

    fn open_url(&self, url: &str) {
        self.opened_urls.borrow_mut().push(url.to_owned());
    }

    fn on_open_urls(&self, callback: Box<dyn FnMut(Vec<String>)>) {
        self.callbacks.borrow_mut().on_open_urls = Some(callback);
    }

    fn on_quit(&self, callback: Box<dyn FnMut()>) {
        self.callbacks.borrow_mut().on_quit = Some(callback);
    }

    fn on_reopen(&self, callback: Box<dyn FnMut()>) {
        self.callbacks.borrow_mut().on_reopen = Some(callback);
    }

    fn on_should_terminate(&self, callback: Box<dyn FnMut(TerminateReply)>) {
        self.callbacks.borrow_mut().on_should_terminate = Some(callback);
    }

    fn set_cursor_style(&self, style: CursorStyle) {
        self.cursor_style.set(style);
    }

    fn write_to_clipboard(&self, item: ClipboardItem) {
        *self.clipboard.borrow_mut() = Some(item);
    }

    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        self.clipboard.borrow().clone()
    }

    fn on_keyboard_layout_change(&self, callback: Box<dyn FnMut()>) {
        self.callbacks.borrow_mut().on_keyboard_layout_change = Some(callback);
    }
}

/// Top-level test application context injected into `#[sprite_ui::test]` functions.
pub struct TestAppContext {
    /// Underlying [`AppCell`] for direct main-thread app borrows in tests.
    pub app: Rc<AppCell>,
    /// Deterministic background executor tied to [`TestPlatform`].
    pub background_executor: BackgroundExecutor,
    platform: Rc<TestPlatform>,
    dispatcher: Arc<TestDispatcher>,
    foreground_executor: ForegroundExecutor,
    test_function_name: Option<String>,
    active_visual_context: Option<Box<VisualTestContext>>,
}

impl Clone for TestAppContext {
    fn clone(&self) -> Self {
        Self {
            app: Rc::clone(&self.app),
            background_executor: self.background_executor.clone(),
            platform: Rc::clone(&self.platform),
            dispatcher: Arc::clone(&self.dispatcher),
            foreground_executor: self.foreground_executor.clone(),
            test_function_name: self.test_function_name.clone(),
            active_visual_context: None,
        }
    }
}

impl Default for TestAppContext {
    fn default() -> Self {
        Self::build()
    }
}

impl TestAppContext {
    /// Creates a new headless [`TestAppContext`] with deterministic executors.
    pub fn build() -> Self {
        Self::with_platform_and_name(Rc::new(TestPlatform::new()), None)
    }

    /// Creates a new [`TestAppContext`] tagged with the running test function name.
    pub fn with_name(name: impl Into<String>) -> Self {
        Self::with_platform_and_name(Rc::new(TestPlatform::new()), Some(name.into()))
    }

    /// Creates a new [`TestAppContext`] with an explicit deterministic PRNG seed.
    pub fn with_seed(seed: u64) -> Self {
        Self::with_platform_and_name(Rc::new(TestPlatform::with_seed(seed)), None)
    }

    fn with_platform_and_name(platform: Rc<TestPlatform>, name: Option<String>) -> Self {
        let dispatcher = Arc::clone(platform.dispatcher());
        let background_executor = platform.background_executor();
        let foreground_executor = platform.foreground_executor();
        let app = App::new_for_test(Rc::clone(&platform) as Rc<dyn Platform>);
        Self {
            app,
            background_executor,
            platform,
            dispatcher,
            foreground_executor,
            test_function_name: name,
            active_visual_context: None,
        }
    }

    /// Spawns a fresh independent [`TestAppContext`] (e.g. for multi-instance isolation tests).
    pub fn new_app(&self) -> Self {
        match &self.test_function_name {
            Some(name) => Self::with_name(name.clone()),
            None => Self::build(),
        }
    }

    /// Returns the bare function name passed by `#[sprite_ui::test]`, if available.
    pub fn test_function_name(&self) -> Option<&str> {
        self.test_function_name.as_deref()
    }

    /// Returns a cloned [`BackgroundExecutor`] for spawning or driving deterministic tasks.
    pub fn executor(&self) -> BackgroundExecutor {
        self.background_executor.clone()
    }

    /// Returns a reference to the deterministic [`BackgroundExecutor`].
    pub const fn background_executor(&self) -> &BackgroundExecutor {
        &self.background_executor
    }

    /// Returns a reference to the deterministic [`ForegroundExecutor`].
    pub const fn foreground_executor(&self) -> &ForegroundExecutor {
        &self.foreground_executor
    }

    /// Returns a reference to the deterministic [`TestDispatcher`].
    pub const fn dispatcher(&self) -> &Arc<TestDispatcher> {
        &self.dispatcher
    }

    /// Flushes queued app effects and drives all ready foreground/background tasks until idle.
    pub fn run_until_parked(&self) {
        if let Ok(mut app) = self.app.try_borrow_mut() {
            app.flush_test_effects();
        }
        self.dispatcher.run_until_parked();
        if let Ok(mut app) = self.app.try_borrow_mut() {
            app.flush_test_effects();
        }
    }

    /// Returns the shared [`TextSystem`].
    pub fn text_system(&self) -> Arc<TextSystem> {
        self.platform.text_system()
    }

    /// Allocates and initializes a new entity of type `T`.
    #[allow(clippy::new_ret_no_self, clippy::wrong_self_convention)]
    pub fn new<T: 'static>(&self, build_entity: impl FnOnce(&mut Context<T>) -> T) -> Entity<T> {
        self.update(|cx| cx.new(build_entity))
    }

    /// Mutably borrows [`App`], executes `f`, and flushes reactive effects.
    pub fn update<R>(&self, f: impl FnOnce(&mut App) -> R) -> R {
        let mut app = self.app.borrow_mut();
        let result = f(&mut app);
        app.flush_test_effects();
        result
    }

    /// Immutably borrows [`App`] and executes `f`.
    pub fn read<R>(&self, f: impl FnOnce(&App) -> R) -> R {
        let app = self.app.borrow();
        f(&app)
    }

    /// Immutably reads an entity inside [`App`].
    pub fn read_entity<T: 'static, R>(
        &self,
        handle: &Entity<T>,
        read: impl FnOnce(&T, &App) -> R,
    ) -> R {
        let app = self.app.borrow();
        app.read_entity(handle, read)
    }

    /// Stores or replaces a [`Global`] singleton of type `G`.
    pub fn set_global<G: Global>(&self, global: G) {
        self.update(|cx| cx.set_global(global));
    }

    /// Mutably updates a [`Global`] singleton of type `G`.
    pub fn update_global<G: Global, R>(&self, f: impl FnOnce(&mut G, &mut App) -> R) -> R {
        self.update(|cx| cx.update_global(f))
    }

    /// Immutably reads a [`Global`] singleton of type `G`.
    pub fn read_global<G: Global, R>(&self, f: impl FnOnce(&G, &App) -> R) -> R {
        self.read(|cx| f(cx.global::<G>(), cx))
    }

    /// Returns handles to all currently open windows.
    pub fn windows(&self) -> Vec<AnyWindowHandle> {
        self.read(|cx| cx.windows())
    }

    /// Registers a termination gate callback on [`App`].
    pub fn on_should_terminate(&self, callback: impl FnMut(TerminateReply, &mut App) + 'static) {
        self.update(|cx| cx.on_should_terminate(callback));
    }

    /// Simulates an OS Quit / should-terminate request and returns its inspectable answer handle.
    pub fn simulate_should_terminate(&self) -> TestTerminateRequest {
        self.update(|cx| cx.dispatch_should_terminate())
    }

    /// Returns the last URL passed to `App::open_url` that passed the scheme allowlist.
    pub fn opened_url(&self) -> Option<String> {
        self.platform.opened_url()
    }

    /// Reads the simulated OS clipboard item.
    pub fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        self.platform.read_from_clipboard()
    }

    /// Writes `item` to the simulated OS clipboard.
    pub fn write_to_clipboard(&self, item: ClipboardItem) {
        self.platform.write_to_clipboard(item);
    }

    /// Opens a window of `window_size` and wraps it in a [`VisualTestWindow`].
    pub fn open_window<V: Render + 'static>(
        &mut self,
        window_size: Size<Pixels>,
        build_root_view: impl FnOnce(&mut Window, &mut App) -> Entity<V>,
    ) -> VisualTestWindow {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                Point::default(),
                window_size,
            ))),
            ..WindowOptions::default()
        };
        let handle = match self.update(|cx| cx.open_window(options, build_root_view)) {
            Ok(h) => h,
            Err(err) => panic!("TestAppContext::open_window failed: {err}"),
        };
        let vcx = VisualTestContext {
            cx: self.clone(),
            window: handle.into_any(),
            gpu: TestGpu::new(),
        };
        VisualTestWindow {
            inner: Rc::new(RefCell::new(vcx)),
        }
    }

    /// Opens a window with explicit `options` and returns `(WindowHandle<V>, &mut VisualTestContext)`.
    pub fn add_window<V: Render + 'static>(
        &mut self,
        options: WindowOptions,
        build_root_view: impl FnOnce(&mut Window, &mut App) -> Entity<V>,
    ) -> (WindowHandle<V>, &mut VisualTestContext) {
        let handle = match self.update(|cx| cx.open_window(options, build_root_view)) {
            Ok(h) => h,
            Err(err) => panic!("TestAppContext::add_window failed: {err}"),
        };
        let vcx = Box::new(VisualTestContext {
            cx: self.clone(),
            window: handle.into_any(),
            gpu: TestGpu::new(),
        });
        let slot = self.active_visual_context.insert(vcx);
        (handle, slot)
    }

    /// Opens a default window hosting view `V` and returns `(Entity<V>, &mut VisualTestContext)`.
    pub fn add_window_view<V: Render + 'static>(
        &mut self,
        build_root_view: impl FnOnce(&mut Window, &mut Context<V>) -> V,
    ) -> (Entity<V>, &mut VisualTestContext) {
        let mut built_entity: Option<Entity<V>> = None;
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                Point::default(),
                size(px(1024.0), px(768.0)),
            ))),
            ..WindowOptions::default()
        };
        let handle = match self.update(|cx| {
            cx.open_window(options, |window, cx| {
                let entity = cx.new(|cx| build_root_view(window, cx));
                built_entity = Some(entity.clone());
                entity
            })
        }) {
            Ok(h) => h,
            Err(err) => panic!("TestAppContext::add_window_view failed: {err}"),
        };
        let entity = match built_entity {
            Some(e) => e,
            None => panic!("TestAppContext::add_window_view did not construct entity"),
        };
        let vcx = Box::new(VisualTestContext {
            cx: self.clone(),
            window: handle.into_any(),
            gpu: TestGpu::new(),
        });
        let slot = self.active_visual_context.insert(vcx);
        slot.draw();
        (entity, slot)
    }
}

impl AppContext for TestAppContext {
    type Result<T> = T;

    fn new<T: 'static>(
        &mut self,
        build_entity: impl FnOnce(&mut Context<T>) -> T,
    ) -> Self::Result<Entity<T>> {
        self.update(|cx| cx.new(build_entity))
    }

    fn reserve_entity<T: 'static>(&mut self) -> Self::Result<Reservation<T>> {
        self.update(|cx| cx.reserve_entity())
    }

    fn insert_entity<T: 'static>(
        &mut self,
        reservation: Reservation<T>,
        build_entity: impl FnOnce(&mut Context<T>) -> T,
    ) -> Self::Result<Entity<T>> {
        self.update(|cx| cx.insert_entity(reservation, build_entity))
    }

    fn update_entity<T: 'static, R>(
        &mut self,
        handle: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> Self::Result<R> {
        self.update(|cx| cx.update_entity(handle, update))
    }

    fn read_entity<T: 'static, R>(
        &self,
        handle: &Entity<T>,
        read: impl FnOnce(&T, &App) -> R,
    ) -> Self::Result<R> {
        self.read(|cx| cx.read_entity(handle, read))
    }

    fn update_window<T, F>(&mut self, window: AnyWindowHandle, f: F) -> Result<T>
    where
        F: FnOnce(AnyView, &mut Window, &mut App) -> T,
    {
        self.update(|cx| cx.update_window(window, f))
    }

    fn read_window<T, R>(
        &self,
        window: &WindowHandle<T>,
        read: impl FnOnce(Entity<T>, &App) -> R,
    ) -> Result<R>
    where
        T: 'static,
    {
        self.read(|cx| cx.read_window(window, read))
    }

    fn background_spawn<R>(&self, future: impl Future<Output = R> + Send + 'static) -> Task<R>
    where
        R: Send + 'static,
    {
        self.background_executor.spawn(future)
    }

    fn read_global<G: Global, R>(&self, callback: impl FnOnce(&G, &App) -> R) -> Self::Result<R> {
        self.read(|cx| cx.read_global(callback))
    }
}

/// Convenience wrapper matching `TestApp::new()` in standalone tests.
pub struct TestApp(pub TestAppContext);

impl Default for TestApp {
    fn default() -> Self {
        Self::new()
    }
}

impl TestApp {
    /// Creates a new headless [`TestApp`].
    pub fn new() -> Self {
        Self(TestAppContext::build())
    }
}

impl Deref for TestApp {
    type Target = TestAppContext;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for TestApp {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Window-bound test context providing mutable visual and input simulation methods.
pub struct VisualTestContext {
    /// Underlying [`TestAppContext`] accessible via `cx.cx` or `Deref`.
    pub cx: TestAppContext,
    window: AnyWindowHandle,
    gpu: TestGpu,
}

impl Deref for VisualTestContext {
    type Target = TestAppContext;

    fn deref(&self) -> &Self::Target {
        &self.cx
    }
}

impl DerefMut for VisualTestContext {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.cx
    }
}

impl VisualTestContext {
    /// Mutably accesses `&mut Window` and `&mut App` for this window, flushing effects and
    /// updating [`TestGpu`] presentation if the window remains open.
    pub fn update<R>(&mut self, f: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let window_handle = self.window;
        let gpu = &mut self.gpu;
        let mut app = self.cx.app.borrow_mut();
        let outcome = window_handle.update(&mut *app, |_, window, cx| f(window, cx));
        let result = match outcome {
            Ok(val) => val,
            Err(err) => panic!("VisualTestContext::update failed: {err}"),
        };
        app.flush_test_effects();
        let _presented = window_handle.update(&mut *app, |_, window, _| {
            window.present(gpu);
        });
        result
    }

    /// Updates the window's root view `V` with `(&mut V, &mut Window, &mut Context<V>)`.
    pub fn update_root<V: 'static, R>(
        &mut self,
        f: impl FnOnce(&mut V, &mut Window, &mut Context<V>) -> R,
    ) -> R {
        self.update(|window, cx| {
            let Some(root) = window.root.clone() else {
                panic!("VisualTestContext::update_root: window has no root view");
            };
            let Ok(entity) = root.downcast::<V>() else {
                panic!(
                    "VisualTestContext::update_root: root view is not {}",
                    std::any::type_name::<V>()
                );
            };
            entity.update(cx, |view, cx| f(view, window, cx))
        })
    }

    /// Returns a typed [`Entity<V>`] handle to the window's root view.
    pub fn root_entity<V: 'static>(&self) -> Entity<V> {
        let mut app = self.cx.app.borrow_mut();
        match self
            .window
            .update(&mut *app, |root, _, _| root.downcast::<V>())
        {
            Ok(Ok(entity)) => entity,
            Ok(Err(_)) => panic!(
                "VisualTestContext::root_entity: root view is not {}",
                std::any::type_name::<V>()
            ),
            Err(err) => panic!("VisualTestContext::root_entity failed: {err}"),
        }
    }

    /// Draws dirty window state and presents the scene onto [`TestGpu`].
    pub fn draw(&mut self) {
        let window_handle = self.window;
        let gpu = &mut self.gpu;
        let mut app = self.cx.app.borrow_mut();
        let outcome = window_handle.update(&mut *app, |_, window, cx| {
            if window.dirty || window.invalidator.is_dirty() {
                window.draw(cx);
            }
            window.present(gpu);
        });
        if let Err(err) = outcome {
            panic!("VisualTestContext::draw failed: {err}");
        }
        app.flush_effects();
    }

    /// Deactivates the window and runs pending tasks/effects.
    pub fn deactivate_window(&mut self) {
        let window_handle = self.window;
        if self.cx.platform.active_window() == Some(window_handle) {
            self.cx.platform.set_active_window(None);
        }
        self.update(|window, cx| {
            if let Some(test_win) = window
                .platform_window_mut()
                .as_any_mut()
                .downcast_mut::<TestWindow>()
            {
                test_win.set_active(false);
            }
            window.set_window_active(false, cx);
        });
        self.cx.run_until_parked();
    }

    /// Activates the window and runs pending tasks/effects.
    pub fn activate_window(&mut self) {
        let window_handle = self.window;
        self.cx.platform.set_active_window(Some(window_handle));
        self.update(|window, cx| {
            if let Some(test_win) = window
                .platform_window_mut()
                .as_any_mut()
                .downcast_mut::<TestWindow>()
            {
                test_win.set_active(true);
            }
            window.set_window_active(true, cx);
        });
        self.cx.run_until_parked();
    }

    /// Resizes the window to `new_size`, triggers bounds observers, and draws a frame.
    pub fn simulate_resize(&mut self, new_size: Size<Pixels>) {
        self.update(|window, cx| {
            if let Some(test_win) = window
                .platform_window_mut()
                .as_any_mut()
                .downcast_mut::<TestWindow>()
            {
                test_win.set_size(new_size);
            }
            let scale = window.scale_factor();
            window.set_viewport_and_scale(new_size, scale, cx);
        });
        self.draw();
        self.cx.run_until_parked();
    }

    /// Updates the window's backing scale factor, triggers bounds observers, and draws a frame.
    pub fn simulate_scale_factor(&mut self, scale: f32) {
        self.update(|window, cx| {
            if let Some(test_win) = window
                .platform_window_mut()
                .as_any_mut()
                .downcast_mut::<TestWindow>()
            {
                test_win.set_scale_factor(scale);
            }
            let size = window.viewport_size();
            window.set_viewport_and_scale(size, scale, cx);
        });
        self.draw();
        self.cx.run_until_parked();
    }

    /// Dispatches a space-separated sequence of keystroke specs (e.g. `"ctrl-shift-d"` or `"a enter"`).
    pub fn simulate_keystrokes(&mut self, keystrokes: &str) {
        for token in keystrokes.split_whitespace() {
            let parsed = match Keystroke::parse(token) {
                Ok(ks) => ks,
                Err(err) => panic!("simulate_keystrokes invalid keystroke {token:?}: {err}"),
            };
            let ks = parsed.with_simulated_ime();

            let (text_opt, handler_opt) = {
                let mut app = self.cx.app.borrow_mut();
                let res = self.window.update(&mut *app, |_, window, cx| {
                    let dispatch = window.dispatch_keystroke(ks.clone(), cx);
                    let text = if !dispatch.default_prevented && dispatch.propagate {
                        ks.key_char.clone()
                    } else {
                        None
                    };
                    let handler = if text.is_some() {
                        window.take_last_input_handler()
                    } else {
                        None
                    };
                    (text, handler)
                });
                app.flush_effects();
                match res {
                    Ok(pair) => pair,
                    Err(err) => panic!("simulate_keystrokes failed: {err}"),
                }
            };

            if let (Some(mut handler), Some(text)) = (handler_opt, text_opt) {
                handler.dispatch_input(&text);
                let mut app = self.cx.app.borrow_mut();
                let _restored = self.window.update(&mut *app, |_, window, _| {
                    window.push_input_handler(handler);
                });
                app.flush_effects();
            }
        }
        self.cx.run_until_parked();
    }

    /// Dispatches a [`ModifiersChangedEvent`] to the window.
    pub fn simulate_modifiers_change(&mut self, modifiers: Modifiers) {
        self.simulate_event(ModifiersChangedEvent {
            modifiers,
            capslock: Capslock::default(),
        });
    }

    /// Dispatches a [`MouseDownEvent`] to the window.
    pub fn simulate_mouse_down(
        &mut self,
        position: Point<Pixels>,
        button: MouseButton,
        modifiers: Modifiers,
    ) {
        self.simulate_event(MouseDownEvent {
            button,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        });
    }

    /// Dispatches a [`MouseMoveEvent`] to the window.
    pub fn simulate_mouse_move(
        &mut self,
        position: Point<Pixels>,
        pressed_button: impl Into<Option<MouseButton>>,
        modifiers: Modifiers,
    ) {
        self.simulate_event(MouseMoveEvent {
            position,
            pressed_button: pressed_button.into(),
            modifiers,
        });
    }

    /// Dispatches a [`MouseUpEvent`] to the window.
    pub fn simulate_mouse_up(
        &mut self,
        position: Point<Pixels>,
        button: MouseButton,
        modifiers: Modifiers,
    ) {
        self.simulate_event(MouseUpEvent {
            button,
            position,
            modifiers,
            click_count: 1,
        });
    }

    /// Dispatches a [`MouseExitEvent`] to the window.
    pub fn simulate_mouse_exit(
        &mut self,
        position: Point<Pixels>,
        pressed_button: impl Into<Option<MouseButton>>,
        modifiers: Modifiers,
    ) {
        self.simulate_event(MouseExitEvent {
            position,
            pressed_button: pressed_button.into(),
            modifiers,
        });
    }

    /// Dispatches any typed input event convertible into [`PlatformInput`].
    pub fn simulate_event<E: Into<PlatformInput>>(&mut self, event: E) {
        let platform_input: PlatformInput = event.into();
        self.update(|window, cx| {
            if let Some(test_win) = window
                .platform_window_mut()
                .as_any_mut()
                .downcast_mut::<TestWindow>()
            {
                match &platform_input {
                    PlatformInput::MouseDown(ev) => {
                        test_win.set_mouse_position(ev.position);
                        test_win.set_modifiers(ev.modifiers);
                    }
                    PlatformInput::MouseUp(ev) => {
                        test_win.set_mouse_position(ev.position);
                        test_win.set_modifiers(ev.modifiers);
                    }
                    PlatformInput::MouseMove(ev) => {
                        test_win.set_mouse_position(ev.position);
                        test_win.set_modifiers(ev.modifiers);
                    }
                    PlatformInput::MouseExited(ev) => {
                        test_win.set_mouse_position(ev.position);
                        test_win.set_modifiers(ev.modifiers);
                    }
                    PlatformInput::ScrollWheel(ev) => {
                        test_win.set_mouse_position(ev.position);
                        test_win.set_modifiers(ev.modifiers);
                    }
                    PlatformInput::KeyDown(ev) => {
                        test_win.set_modifiers(ev.keystroke.modifiers);
                    }
                    PlatformInput::KeyUp(ev) => {
                        test_win.set_modifiers(ev.keystroke.modifiers);
                    }
                    PlatformInput::ModifiersChanged(ev) => {
                        test_win.set_modifiers(ev.modifiers);
                    }
                    PlatformInput::FileDrop(_) => {}
                }
            }
            let _res = window.dispatch_event(platform_input, cx);
        });
        self.cx.run_until_parked();
    }

    /// Simulates a raw [`KeyDownEvent`] directly.
    pub fn simulate_key_down(&mut self, keystroke: Keystroke, is_held: bool) {
        self.simulate_event(KeyDownEvent { keystroke, is_held });
    }

    /// Returns all [`DrawnPrimitive`]s recorded in [`TestGpu`] for the last presented frame.
    pub fn drawn_primitives(&self) -> Vec<DrawnPrimitive> {
        self.gpu.drawn_primitives().to_vec()
    }

    /// Returns recorded element debug bounds for `selector` from the last drawn frame.
    pub fn debug_bounds(&self, selector: &str) -> Option<Bounds<Pixels>> {
        let mut app = self.cx.app.borrow_mut();
        self.window
            .update(&mut *app, |_, window, _| window.debug_bounds(selector))
            .ok()
            .flatten()
    }

    /// Returns the number of ordering regions in the last rendered scene.
    pub fn ordered_regions(&self) -> usize {
        let mut app = self.cx.app.borrow_mut();
        self.window
            .update(&mut *app, |_, window, _| window.ordered_regions())
            .unwrap_or(0)
    }

    /// Returns the number of distinct atlas tiles recorded by [`TestGpu`].
    pub fn atlas_tile_count(&self) -> usize {
        self.gpu.atlas_tile_count()
    }

    /// Returns live texture bytes tracked by [`TestGpu`] (own + referenced live [`MutableTexture`](crate::retained::MutableTexture)s).
    pub fn live_texture_bytes(&self) -> usize {
        self.gpu.live_texture_bytes()
    }

    /// Toggles em-box test glyph inking on the current thread.
    pub fn ink_test_glyphs(&self, enabled: bool) {
        set_ink_test_glyphs(enabled);
    }
}

impl AppContext for VisualTestContext {
    type Result<T> = T;

    fn new<T: 'static>(
        &mut self,
        build_entity: impl FnOnce(&mut Context<T>) -> T,
    ) -> Self::Result<Entity<T>> {
        self.cx.update(|cx| cx.new(build_entity))
    }

    fn reserve_entity<T: 'static>(&mut self) -> Self::Result<Reservation<T>> {
        self.cx.update(|cx| cx.reserve_entity())
    }

    fn insert_entity<T: 'static>(
        &mut self,
        reservation: Reservation<T>,
        build_entity: impl FnOnce(&mut Context<T>) -> T,
    ) -> Self::Result<Entity<T>> {
        self.cx
            .update(|cx| cx.insert_entity(reservation, build_entity))
    }

    fn update_entity<T: 'static, R>(
        &mut self,
        handle: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> Self::Result<R> {
        self.cx.update(|cx| cx.update_entity(handle, update))
    }

    fn read_entity<T: 'static, R>(
        &self,
        handle: &Entity<T>,
        read: impl FnOnce(&T, &App) -> R,
    ) -> Self::Result<R> {
        self.cx.read(|cx| cx.read_entity(handle, read))
    }

    fn update_window<T, F>(&mut self, window: AnyWindowHandle, f: F) -> Result<T>
    where
        F: FnOnce(AnyView, &mut Window, &mut App) -> T,
    {
        self.cx.update(|cx| cx.update_window(window, f))
    }

    fn read_window<T, R>(
        &self,
        window: &WindowHandle<T>,
        read: impl FnOnce(Entity<T>, &App) -> R,
    ) -> Result<R>
    where
        T: 'static,
    {
        self.cx.read(|cx| cx.read_window(window, read))
    }

    fn background_spawn<R>(&self, future: impl Future<Output = R> + Send + 'static) -> Task<R>
    where
        R: Send + 'static,
    {
        self.cx.background_executor.spawn(future)
    }

    fn read_global<G: Global, R>(&self, callback: impl FnOnce(&G, &App) -> R) -> Self::Result<R> {
        self.cx.read(|cx| cx.read_global(callback))
    }
}

impl VisualContext for VisualTestContext {
    fn window_handle(&self) -> AnyWindowHandle {
        self.window
    }

    fn update_window_entity<T: 'static, R>(
        &mut self,
        entity: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Window, &mut Context<T>) -> R,
    ) -> Self::Result<R> {
        self.update(|window, cx| entity.update(cx, |val, cx| update(val, window, cx)))
    }

    fn new_window_entity<T: 'static>(
        &mut self,
        build_entity: impl FnOnce(&mut Window, &mut Context<T>) -> T,
    ) -> Self::Result<Entity<T>> {
        self.update(|window, cx| cx.new(|cx| build_entity(window, cx)))
    }
}

/// Shareable interior-mutable window test handle returned by [`TestAppContext::open_window`].
///
/// All methods take `&self` so tests can bind `let win = app.open_window(...)` without `mut`.
#[derive(Clone)]
pub struct VisualTestWindow {
    inner: Rc<RefCell<VisualTestContext>>,
}

impl VisualTestWindow {
    /// Draws dirty window state and presents onto [`TestGpu`].
    pub fn draw(&self) {
        self.inner.borrow_mut().draw();
    }

    /// Mutably accesses `&mut Window` and `&mut App` for this window.
    pub fn update<R>(&self, f: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        self.inner.borrow_mut().update(f)
    }

    /// Updates the window's root view `V`.
    pub fn update_root<V: 'static, R>(
        &self,
        f: impl FnOnce(&mut V, &mut Window, &mut Context<V>) -> R,
    ) -> R {
        self.inner.borrow_mut().update_root(f)
    }

    /// Returns a typed [`Entity<V>`] handle to the window's root view.
    pub fn root_entity<V: 'static>(&self) -> Entity<V> {
        self.inner.borrow().root_entity::<V>()
    }

    /// Returns the underlying [`AnyWindowHandle`].
    pub fn window_handle(&self) -> AnyWindowHandle {
        self.inner.borrow().window_handle()
    }

    /// Deactivates the window.
    pub fn deactivate_window(&self) {
        self.inner.borrow_mut().deactivate_window();
    }

    /// Activates the window.
    pub fn activate_window(&self) {
        self.inner.borrow_mut().activate_window();
    }

    /// Resizes the window and draws a frame.
    pub fn simulate_resize(&self, new_size: Size<Pixels>) {
        self.inner.borrow_mut().simulate_resize(new_size);
    }

    /// Updates backing scale factor and draws a frame.
    pub fn simulate_scale_factor(&self, scale: f32) {
        self.inner.borrow_mut().simulate_scale_factor(scale);
    }

    /// Dispatches a space-separated sequence of keystroke specs.
    pub fn simulate_keystrokes(&self, keystrokes: &str) {
        self.inner.borrow_mut().simulate_keystrokes(keystrokes);
    }

    /// Dispatches a [`ModifiersChangedEvent`].
    pub fn simulate_modifiers_change(&self, modifiers: Modifiers) {
        self.inner.borrow_mut().simulate_modifiers_change(modifiers);
    }

    /// Dispatches a [`MouseDownEvent`].
    pub fn simulate_mouse_down(
        &self,
        position: Point<Pixels>,
        button: MouseButton,
        modifiers: Modifiers,
    ) {
        self.inner
            .borrow_mut()
            .simulate_mouse_down(position, button, modifiers);
    }

    /// Dispatches a [`MouseMoveEvent`].
    pub fn simulate_mouse_move(
        &self,
        position: Point<Pixels>,
        pressed_button: impl Into<Option<MouseButton>>,
        modifiers: Modifiers,
    ) {
        self.inner
            .borrow_mut()
            .simulate_mouse_move(position, pressed_button, modifiers);
    }

    /// Dispatches a [`MouseUpEvent`].
    pub fn simulate_mouse_up(
        &self,
        position: Point<Pixels>,
        button: MouseButton,
        modifiers: Modifiers,
    ) {
        self.inner
            .borrow_mut()
            .simulate_mouse_up(position, button, modifiers);
    }

    /// Dispatches any typed input event convertible into [`PlatformInput`].
    pub fn simulate_event<E: Into<PlatformInput>>(&self, event: E) {
        self.inner.borrow_mut().simulate_event(event);
    }

    /// Simulates an OS Quit / should-terminate request on the owning [`TestAppContext`].
    pub fn simulate_should_terminate(&self) -> TestTerminateRequest {
        self.inner.borrow().cx.simulate_should_terminate()
    }

    /// Reads the simulated OS clipboard item.
    pub fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        self.inner.borrow().cx.read_from_clipboard()
    }

    /// Writes `item` to the simulated OS clipboard.
    pub fn write_to_clipboard(&self, item: ClipboardItem) {
        self.inner.borrow().cx.write_to_clipboard(item);
    }

    /// Returns all [`DrawnPrimitive`]s recorded in [`TestGpu`] for the last presented frame.
    pub fn drawn_primitives(&self) -> Vec<DrawnPrimitive> {
        self.inner.borrow().drawn_primitives()
    }

    /// Returns recorded element debug bounds for `selector`.
    pub fn debug_bounds(&self, selector: &str) -> Option<Bounds<Pixels>> {
        self.inner.borrow().debug_bounds(selector)
    }

    /// Returns the number of ordering regions in the last rendered scene.
    pub fn ordered_regions(&self) -> usize {
        self.inner.borrow().ordered_regions()
    }

    /// Returns the number of distinct atlas tiles recorded by [`TestGpu`].
    pub fn atlas_tile_count(&self) -> usize {
        self.inner.borrow().atlas_tile_count()
    }

    /// Returns live texture bytes tracked by [`TestGpu`].
    pub fn live_texture_bytes(&self) -> usize {
        self.inner.borrow().live_texture_bytes()
    }

    /// Toggles em-box test glyph inking on the current thread.
    pub fn ink_test_glyphs(&self, enabled: bool) {
        self.inner.borrow().ink_test_glyphs(enabled);
    }

    /// Returns the test function name, if attached.
    pub fn test_function_name(&self) -> Option<String> {
        self.inner
            .borrow()
            .cx
            .test_function_name()
            .map(str::to_owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::element::{InteractiveElement as _, IntoElement};
    use crate::focus::FocusHandle;
    use crate::geometry::rgb;
    use crate::gpu::DrawnKind;
    use crate::platform::TerminateAnswer;
    use crate::style::Styled as _;
    use crate::widgets::div;

    struct DemoView {
        focus: FocusHandle,
        clicks: usize,
        keys: Vec<String>,
    }

    impl Render for DemoView {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("demo")
                .debug_selector(|| "demo.root".to_owned())
                .track_focus(&self.focus)
                .w(px(120.0))
                .h(px(60.0))
                .bg(rgb(0x224466))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.clicks += 1;
                        cx.notify();
                    }),
                )
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                    this.keys.push(ev.keystroke.key.clone());
                    cx.notify();
                }))
        }
    }

    #[test]
    fn testing_harness_window_input_clipboard_and_terminate() {
        let mut cx =
            TestAppContext::with_name("testing_harness_window_input_clipboard_and_terminate");
        assert_eq!(
            cx.test_function_name(),
            Some("testing_harness_window_input_clipboard_and_terminate")
        );

        let (view, vcx) = cx.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus);
            DemoView {
                focus,
                clicks: 0,
                keys: Vec::new(),
            }
        });

        vcx.draw();
        let bounds = vcx.debug_bounds("demo.root").expect("debug bounds");
        assert_eq!(bounds.size, size(px(120.0), px(60.0)));
        assert!(vcx.ordered_regions() > 0);
        assert!(
            vcx.drawn_primitives()
                .iter()
                .any(|p| p.kind == DrawnKind::Quad)
        );

        vcx.simulate_mouse_down(
            point(px(10.0), px(10.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        vcx.simulate_mouse_up(
            point(px(10.0), px(10.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        vcx.simulate_keystrokes("a b");
        view.read_with(vcx, |v, _| {
            assert_eq!(v.clicks, 1);
            assert_eq!(v.keys, vec!["a", "b"]);
        });

        vcx.write_to_clipboard(ClipboardItem::new_string("hello"));
        assert_eq!(
            vcx.read_from_clipboard().and_then(|c| c.text()),
            Some("hello".to_owned())
        );

        vcx.update(|_, app| app.open_url("https://sprite.dev"));
        assert_eq!(vcx.opened_url(), Some("https://sprite.dev".to_owned()));

        vcx.on_should_terminate(|reply, _| reply.cancel());
        assert_eq!(
            vcx.simulate_should_terminate().answer(),
            TerminateAnswer::Cancelled
        );
    }

    #[test]
    fn testing_harness_test_app_and_visual_test_window_api() {
        let mut app = TestApp::new();
        let win = app.open_window(size(px(200.0), px(150.0)), |_, cx| {
            cx.new(|cx| DemoView {
                focus: cx.focus_handle(),
                clicks: 0,
                keys: Vec::new(),
            })
        });
        win.draw();
        assert_eq!(win.live_texture_bytes(), 0);
        win.simulate_scale_factor(2.0);
        let q = win
            .drawn_primitives()
            .into_iter()
            .find(|p| p.kind == DrawnKind::Quad)
            .expect("quad");
        assert!((q.bounds.size.width.0 - 240.0).abs() < 0.5);

        win.update_root(|v: &mut DemoView, _, _| {
            v.clicks = 42;
        });
        let root = win.root_entity::<DemoView>();
        assert_eq!(app.read_entity(&root, |v, _| v.clicks), 42);
    }

    #[test]
    fn testing_harness_clears_stale_input_handlers_when_focus_moves_away() {
        use crate::element::ParentElement as _;
        use crate::input::{ElementInputHandler, EntityInputHandler, UTF16Selection};
        use std::ops::Range;

        struct InputFocusView {
            input_focus: FocusHandle,
            other_focus: FocusHandle,
            ime_commits: Rc<RefCell<Vec<String>>>,
        }

        impl EntityInputHandler for InputFocusView {
            fn text_for_range(
                &mut self,
                _: Range<usize>,
                _: &mut Option<Range<usize>>,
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
            ) -> Option<UTF16Selection> {
                None
            }

            fn marked_text_range(
                &mut self,
                _: &mut Window,
                _: &mut Context<Self>,
            ) -> Option<Range<usize>> {
                None
            }

            fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}

            fn replace_text_in_range(
                &mut self,
                _: Option<Range<usize>>,
                text: &str,
                _: &mut Window,
                _: &mut Context<Self>,
            ) {
                self.ime_commits.borrow_mut().push(text.to_owned());
            }

            fn replace_and_mark_text_in_range(
                &mut self,
                _: Option<Range<usize>>,
                _: &str,
                _: Option<Range<usize>>,
                _: &mut Window,
                _: &mut Context<Self>,
            ) {
            }

            fn bounds_for_range(
                &mut self,
                _: Range<usize>,
                _: Bounds<Pixels>,
                _: &mut Window,
                _: &mut Context<Self>,
            ) -> Option<Bounds<Pixels>> {
                None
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

        impl Render for InputFocusView {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let handler = ElementInputHandler::new(Bounds::default(), cx.entity());
                window.handle_input(&self.input_focus, handler, cx);
                div()
                    .size_full()
                    .child(
                        div()
                            .id("input-target")
                            .track_focus(&self.input_focus)
                            .w(px(50.0))
                            .h(px(20.0)),
                    )
                    .child(
                        div()
                            .id("plain-target")
                            .track_focus(&self.other_focus)
                            .w(px(50.0))
                            .h(px(20.0)),
                    )
            }
        }

        let mut cx = TestAppContext::with_name(
            "testing_harness_clears_stale_input_handlers_when_focus_moves_away",
        );
        let commits = Rc::new(RefCell::new(Vec::new()));
        let commits_c = Rc::clone(&commits);
        let (view, vcx) = cx.add_window_view(|window, cx| {
            let input_focus = cx.focus_handle();
            let other_focus = cx.focus_handle();
            window.focus(&input_focus);
            InputFocusView {
                input_focus,
                other_focus,
                ime_commits: commits_c,
            }
        });

        // Draw multiple times while focused: must not accumulate duplicate input handlers.
        vcx.draw();
        vcx.draw();
        vcx.simulate_keystrokes("a");
        assert_eq!(commits.borrow().as_slice(), &["a"]);

        // Move focus to a non-input element, re-draw, and send another keystroke:
        // stale PlatformInputHandler from prior frame must NOT receive "b".
        let other = view.read_with(vcx, |this, _| this.other_focus.clone());
        vcx.update(|window, _| {
            window.focus(&other);
        });
        vcx.draw();
        vcx.simulate_keystrokes("b");
        assert_eq!(commits.borrow().as_slice(), &["a"]);
    }

    #[test]
    fn testing_harness_retained_grid_surface_bounds_match_scene_with_custom_cell_size() {
        use crate::gpu::GridCellInstance;
        use crate::retained::RetainedGrid;

        struct GridSurfaceView {
            grid: Rc<RetainedGrid>,
        }

        impl Render for GridSurfaceView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let grid = Rc::clone(&self.grid);
                crate::widgets::canvas(
                    move |_, _, _| {},
                    move |bounds, _, window, _| {
                        window.paint_retained_grid(bounds.origin, &grid, &[]);
                    },
                )
                .w(px(100.0))
                .h(px(100.0))
            }
        }

        let mut cx = TestAppContext::with_name(
            "testing_harness_retained_grid_surface_bounds_match_scene_with_custom_cell_size",
        );
        let (_view, vcx) = cx.add_window_view(|_, _| {
            let mut grid = RetainedGrid::new(2, 3);
            grid.set_cell_size(size(px(12.0), px(24.0)));
            grid.set_row(0, 1, &[GridCellInstance::default(); 3]);
            grid.set_row(1, 2, &[GridCellInstance::default(); 3]);
            GridSurfaceView {
                grid: Rc::new(grid),
            }
        });

        vcx.simulate_scale_factor(1.0);
        vcx.draw();
        let gpu_surface = vcx
            .drawn_primitives()
            .into_iter()
            .find(|p| p.kind == DrawnKind::Surface)
            .expect("gpu surface primitive");
        let scene_surface = vcx.update(|window, _| {
            window
                .drawn_primitives()
                .into_iter()
                .find(|p| p.kind == DrawnKind::Surface)
                .expect("scene surface primitive")
        });
        assert_eq!(gpu_surface.bounds.size, scene_surface.bounds.size);
        assert_eq!(
            gpu_surface.bounds.size,
            size(
                crate::geometry::ScaledPixels(36.0),
                crate::geometry::ScaledPixels(48.0)
            )
        );

        // Also verify fractional scale factor (< 1.0) is preserved without .max(1.0) clamping.
        vcx.simulate_scale_factor(0.5);
        let gpu_scaled = vcx
            .drawn_primitives()
            .into_iter()
            .find(|p| p.kind == DrawnKind::Surface)
            .expect("scaled gpu surface");
        let scene_scaled = vcx.update(|window, _| {
            window
                .drawn_primitives()
                .into_iter()
                .find(|p| p.kind == DrawnKind::Surface)
                .expect("scaled scene surface")
        });
        assert_eq!(gpu_scaled.bounds.size, scene_scaled.bounds.size);
        assert_eq!(
            gpu_scaled.bounds.size,
            size(
                crate::geometry::ScaledPixels(18.0),
                crate::geometry::ScaledPixels(24.0)
            )
        );
    }

    #[crate::test]
    fn testing_macro_one_arg_sync_injects_name_and_parks(cx: &mut TestAppContext) {
        assert_eq!(
            cx.test_function_name(),
            Some("testing_macro_one_arg_sync_injects_name_and_parks")
        );
        let flag = Rc::new(Cell::new(false));
        let flag_c = Rc::clone(&flag);
        cx.update(|cx| {
            cx.spawn(async move |_| {
                flag_c.set(true);
            })
            .detach();
        });
        assert!(!flag.get());
        // Macro calls cx.run_until_parked() after returning; verify explicitly too:
        cx.run_until_parked();
        assert!(flag.get());
    }

    #[crate::test]
    async fn testing_macro_one_arg_async_drives_timers(cx: &mut TestAppContext) {
        assert_eq!(
            cx.test_function_name(),
            Some("testing_macro_one_arg_async_drives_timers")
        );
        let executor = cx.executor();
        let done = executor.spawn(async { 123_usize }).await;
        assert_eq!(done, 123);
    }
}
