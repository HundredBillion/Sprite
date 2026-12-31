//! Application lifecycle, `App`, `Context<T>`, `AsyncApp`, `AsyncWindowContext`,
//! globals, observers, `open_url` allowlist, terminate gate, and M1a minimal `Window`.

use std::any::{Any, TypeId};
use std::cell::{BorrowError, BorrowMutError, Cell, Ref, RefCell, RefMut};
use std::collections::VecDeque;
use std::future::Future;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::task::Poll;
use std::time::Duration;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::entity::{
    AnyEntity, AnyView, Entity, EntityMap, Error, EventEmitter, Flatten, Global, Render,
    Reservation, Result, SubscriberSet, Subscription, WeakEntity,
};
use crate::executor::{BackgroundExecutor, ForegroundExecutor, Task};
use crate::focus::{FocusHandle, FocusMap, FocusOutEvent};
use crate::geometry::{Bounds, Pixels, Point, Size, point, px};
use crate::id::{EntityId, HandleTable, WindowId};
use crate::input::{DispatchEventResult, MouseExitEvent, PlatformInput};
use crate::platform::{
    AnyWindowHandle, ClipboardItem, CursorStyle, DisplayId, FRAME_IDLE_PAUSE, HeadlessPlatform,
    Platform, PlatformDisplay, TerminateAnswer, TerminateReply, TestTerminateRequest, TextSystem,
    WindowBounds, WindowHandle, WindowInvalidator, WindowOptions, WindowParams,
};
pub use crate::window::Window;

/// Maximum duration [`App::shutdown`] polls async `on_app_quit` futures.
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(100);

type GlobalObserver = Box<dyn FnMut(&mut App) -> bool>;
type Observer = Box<dyn FnMut(&mut App) -> bool>;
type EventSubscriber = Box<dyn FnMut(&dyn Any, &mut App) -> bool>;
type ReleaseListener = Box<dyn FnOnce(&mut dyn Any, &mut App)>;
type EntityCreatedListener = Box<dyn FnMut(&AnyEntity, &mut App) -> bool>;
type QuitObserver = Box<dyn FnMut(&mut App) -> Pin<Box<dyn Future<Output = ()>>>>;
type TerminateCallback = Box<dyn FnMut(TerminateReply, &mut App)>;

#[derive(Default)]
struct TerminateCoordinator {
    in_flight: bool,
    quitting: bool,
    callback: Option<TerminateCallback>,
}

struct TerminateCallbackGuard {
    state_rc: Rc<RefCell<TerminateCoordinator>>,
    cb: Option<TerminateCallback>,
    panicked: Rc<Cell<bool>>,
    completed: bool,
}

impl Drop for TerminateCallbackGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.panicked.set(true);
        }
        if let Ok(mut state) = self.state_rc.try_borrow_mut() {
            if let Some(cb) = self.cb.take()
                && state.callback.is_none()
            {
                state.callback = Some(cb);
            }
            if !self.completed {
                state.in_flight = false;
            }
        }
    }
}

fn run_terminate_coordinator(
    state_rc: &Rc<RefCell<TerminateCoordinator>>,
    reply: TerminateReply,
    invoke: impl FnOnce(
        &mut dyn FnMut(TerminateReply, &mut App),
        TerminateReply,
    ) -> Option<TerminateReply>,
) {
    let cb = {
        let mut state = state_rc.borrow_mut();
        if state.quitting {
            drop(state);
            reply.allow();
            return;
        }
        if state.in_flight {
            drop(state);
            reply.cancel();
            return;
        }
        let Some(cb) = state.callback.take() else {
            drop(state);
            reply.allow();
            return;
        };
        state.in_flight = true;
        cb
    };

    let panicked = Rc::new(Cell::new(false));
    let panicked_cb = Rc::clone(&panicked);
    let state_done = Rc::clone(state_rc);
    let wrapped_reply = TerminateReply::new(move |allowed| {
        if panicked_cb.get() {
            return;
        }
        state_done.borrow_mut().in_flight = false;
        if allowed {
            reply.allow();
        } else {
            reply.cancel();
        }
    });

    let mut guard = TerminateCallbackGuard {
        state_rc: Rc::clone(state_rc),
        cb: Some(cb),
        panicked,
        completed: false,
    };

    if let Some(ref mut cb) = guard.cb
        && let Some(unused_reply) = invoke(cb.as_mut(), wrapped_reply)
    {
        drop(unused_reply);
    }
    guard.completed = true;
}

fn is_disallowed_url_char(c: char) -> bool {
    c.is_control()
        || c.is_whitespace()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061C}'
                | '\u{06DD}'
                | '\u{070F}'
                | '\u{0890}'..='\u{0891}'
                | '\u{08E2}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{110BD}'
                | '\u{110CD}'
                | '\u{13430}'..='\u{1343F}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0001}'
                | '\u{E0020}'..='\u{E007F}'
        )
}

/// Validates whether `url` is safe to pass to the OS URL opener (`http://` or `https://` only).
pub fn is_allowed_url(url: &str) -> bool {
    if url.is_empty() || url.trim() != url {
        return false;
    }
    if url.chars().any(is_disallowed_url_char) {
        return false;
    }
    let rest = if let Some(after) = url
        .get(.."https://".len())
        .filter(|s| s.eq_ignore_ascii_case("https://"))
    {
        let _ = after;
        &url["https://".len()..]
    } else if let Some(after) = url
        .get(.."http://".len())
        .filter(|s| s.eq_ignore_ascii_case("http://"))
    {
        let _ = after;
        &url["http://".len()..]
    } else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.starts_with('@') || authority.ends_with('@') {
        return false;
    }
    let host_port = match authority.split_once('@') {
        Some((user, host)) if !user.is_empty() => host,
        Some(_) => return false,
        None => authority,
    };
    !host_port.is_empty() && !host_port.starts_with(':')
}

/// RefCell wrapper owning [`App`] on the main UI thread.
pub struct AppCell {
    app: RefCell<App>,
}

/// Shared borrow guard returned by [`AppCell::borrow`].
pub struct AppRef<'a>(Ref<'a, App>);

/// Mutable borrow guard returned by [`AppCell::borrow_mut`].
pub struct AppRefMut<'a>(RefMut<'a, App>);

impl Deref for AppRef<'_> {
    type Target = App;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Deref for AppRefMut<'_> {
    type Target = App;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for AppRefMut<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for AppRefMut<'_> {
    fn drop(&mut self) {
        if !std::thread::panicking() && !self.0.flushing_effects.get() {
            self.0.flush_effects();
        }
    }
}

impl AppCell {
    /// Creates a new [`AppCell`] wrapping `app`.
    pub fn new(app: App) -> Rc<Self> {
        let cell = Rc::new(Self {
            app: RefCell::new(app),
        });
        {
            let mut app_mut = cell.app.borrow_mut();
            app_mut.self_cell = Rc::downgrade(&cell);
        }
        cell
    }

    /// Immutably borrows [`App`].
    pub fn borrow(&self) -> AppRef<'_> {
        AppRef(self.app.borrow())
    }

    /// Mutably borrows [`App`], flushing queued reactive effects on drop.
    pub fn borrow_mut(&self) -> AppRefMut<'_> {
        AppRefMut(self.app.borrow_mut())
    }

    /// Fallibly borrows [`App`] immutably.
    pub fn try_borrow(&self) -> std::result::Result<AppRef<'_>, BorrowError> {
        self.app.try_borrow().map(AppRef)
    }

    /// Fallibly borrows [`App`] mutably.
    pub fn try_borrow_mut(&self) -> std::result::Result<AppRefMut<'_>, BorrowMutError> {
        self.app.try_borrow_mut().map(AppRefMut)
    }
}

/// Top-level entry point for creating and running a `sprite-ui` application.
pub struct Application {
    platform: Rc<dyn Platform>,
    app: Rc<AppCell>,
}

impl Application {
    /// Creates a desktop application backed by the native platform runtime.
    ///
    /// Fails on Linux if there is no Wayland compositor to connect to.
    pub fn new() -> crate::platform::Result<Self> {
        #[cfg(target_os = "macos")]
        let platform = crate::platform::macos::MacPlatform::new();
        #[cfg(target_os = "linux")]
        let platform = crate::platform::linux::WaylandPlatform::connect()?;
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let platform = HeadlessPlatform::new();
        Ok(Self::with_platform(Rc::new(platform)))
    }

    /// Creates a headless application suitable for tests and CLI tooling.
    pub fn headless() -> Self {
        Self::with_platform(Rc::new(HeadlessPlatform::new()))
    }

    /// Creates an [`Application`] backed by an explicit [`Platform`] implementation.
    pub fn with_platform(platform: Rc<dyn Platform>) -> Self {
        let app = App::new_cell(Rc::clone(&platform));
        Self { platform, app }
    }

    /// Returns the background task executor.
    pub fn background_executor(&self) -> BackgroundExecutor {
        self.platform.background_executor()
    }

    /// Returns the foreground main-thread task executor.
    pub fn foreground_executor(&self) -> ForegroundExecutor {
        self.platform.foreground_executor()
    }

    /// Returns the shared text system.
    pub fn text_system(&self) -> Arc<TextSystem> {
        self.platform.text_system()
    }

    /// Registers a callback invoked when the OS asks the app to open URLs.
    pub fn on_open_urls(&self, mut callback: impl FnMut(Vec<String>) + 'static) {
        self.platform.on_open_urls(Box::new(move |urls| {
            callback(urls);
        }));
    }

    /// Registers a callback invoked when the user reopens the application (e.g. Dock click).
    pub fn on_reopen(&self, mut callback: impl FnMut(&mut App) + 'static) {
        let app_weak = Rc::downgrade(&self.app);
        self.platform.on_reopen(Box::new(move || {
            if let Some(app_cell) = app_weak.upgrade()
                && let Ok(mut app) = app_cell.try_borrow_mut()
            {
                callback(&mut app);
            }
        }));
    }

    /// Starts the platform event loop and invokes `on_finish_launching`.
    pub fn run<F>(self, on_finish_launching: F)
    where
        F: 'static + FnOnce(&mut App),
    {
        let app_for_quit = Rc::clone(&self.app);
        self.platform.on_quit(Box::new(move || {
            if let Ok(mut app) = app_for_quit.try_borrow_mut() {
                app.shutdown();
            }
        }));

        let app_for_launch = Rc::clone(&self.app);
        self.platform.run(Box::new(move || {
            let mut app = app_for_launch.borrow_mut();
            on_finish_launching(&mut app);
        }));
    }
}

/// Core context trait shared by [`App`], [`Context<T>`], [`AsyncApp`], and [`AsyncWindowContext`].
pub trait AppContext {
    /// Result wrapper (`T` for synchronous contexts, `Result<T>` for async contexts).
    type Result<T>;

    /// Allocates and initializes a new entity of type `T`.
    #[allow(clippy::wrong_self_convention)]
    fn new<T: 'static>(
        &mut self,
        build_entity: impl FnOnce(&mut Context<T>) -> T,
    ) -> Self::Result<Entity<T>>;

    /// Reserves a slot for a new entity before constructing its value.
    fn reserve_entity<T: 'static>(&mut self) -> Self::Result<Reservation<T>>;

    /// Completes construction of a previously reserved entity.
    fn insert_entity<T: 'static>(
        &mut self,
        reservation: Reservation<T>,
        build_entity: impl FnOnce(&mut Context<T>) -> T,
    ) -> Self::Result<Entity<T>>;

    /// Mutably updates an entity inside a scoped [`Context<T>`].
    fn update_entity<T: 'static, R>(
        &mut self,
        handle: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> Self::Result<R>;

    /// Immutably reads an entity alongside `&App`.
    fn read_entity<T: 'static, R>(
        &self,
        handle: &Entity<T>,
        read: impl FnOnce(&T, &App) -> R,
    ) -> Self::Result<R>;

    /// Mutably updates a window and its root view.
    fn update_window<T, F>(&mut self, window: AnyWindowHandle, f: F) -> Result<T>
    where
        F: FnOnce(AnyView, &mut Window, &mut App) -> T;

    /// Immutably reads a window's root entity.
    fn read_window<T, R>(
        &self,
        window: &WindowHandle<T>,
        read: impl FnOnce(Entity<T>, &App) -> R,
    ) -> Result<R>
    where
        T: 'static;

    /// Spawns a future onto the background thread pool.
    fn background_spawn<R>(&self, future: impl Future<Output = R> + Send + 'static) -> Task<R>
    where
        R: Send + 'static;

    /// Reads a [`Global`] singleton.
    fn read_global<G: Global, R>(&self, callback: impl FnOnce(&G, &App) -> R) -> Self::Result<R>;
}

/// Extension trait for contexts that mutably borrow [`App`] to manage [`Global`] singletons.
pub trait BorrowAppContext {
    /// Stores or replaces a global singleton of type `T`.
    fn set_global<T: Global>(&mut self, global: T);

    /// Mutably leases global `G`, passing `&mut G` and `&mut Self` to `f`.
    fn update_global<G: Global, R>(&mut self, f: impl FnOnce(&mut G, &mut Self) -> R) -> R;

    /// Mutably leases global `G`, inserting `G::default()` first if absent.
    fn update_default_global<G: Global + Default, R>(
        &mut self,
        f: impl FnOnce(&mut G, &mut Self) -> R,
    ) -> R;
}

impl<C: std::borrow::BorrowMut<App>> BorrowAppContext for C {
    fn set_global<T: Global>(&mut self, global: T) {
        self.borrow_mut().set_global(global);
    }

    fn update_global<G: Global, R>(&mut self, f: impl FnOnce(&mut G, &mut Self) -> R) -> R {
        let mut lease = self.borrow_mut().lease_global::<G>();
        let call_result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut lease, self)));
        match call_result {
            Ok(result) => {
                self.borrow_mut().end_global_lease(lease);
                result
            }
            Err(payload) => {
                self.borrow_mut().restore_global_lease(lease);
                std::panic::resume_unwind(payload);
            }
        }
    }

    fn update_default_global<G: Global + Default, R>(
        &mut self,
        f: impl FnOnce(&mut G, &mut Self) -> R,
    ) -> R {
        if !std::borrow::Borrow::<App>::borrow(self).has_global::<G>() {
            self.borrow_mut().set_global(G::default());
        }
        self.update_global(f)
    }
}

/// Context bound to a specific [`Window`].
pub trait VisualContext: AppContext {
    /// Returns the handle of the associated window.
    fn window_handle(&self) -> AnyWindowHandle;

    /// Updates `entity` with access to both `&mut Window` and `&mut Context<T>`.
    fn update_window_entity<T: 'static, R>(
        &mut self,
        entity: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Window, &mut Context<T>) -> R,
    ) -> Self::Result<R>;

    /// Creates a new entity with access to `&mut Window` and `&mut Context<T>`.
    fn new_window_entity<T: 'static>(
        &mut self,
        build_entity: impl FnOnce(&mut Window, &mut Context<T>) -> T,
    ) -> Self::Result<Entity<T>>;
}

/// Active drag-and-drop payload and cursor metadata.
pub struct AnyDrag {
    /// Dragged payload.
    pub value: Arc<dyn Any>,
    /// Drag preview view.
    pub view: AnyView,
    /// Cursor position where the drag started.
    pub cursor_offset: Point<Pixels>,
    /// Optional override cursor style.
    pub cursor_style: Option<CursorStyle>,
}

enum Effect {
    Notify {
        emitter: EntityId,
    },
    Emit {
        emitter: EntityId,
        event_type: TypeId,
        event: Box<dyn Any>,
    },
    RefreshWindows,
    NotifyGlobalObservers {
        global_type: TypeId,
    },
    Defer {
        callback: Box<dyn FnOnce(&mut App)>,
    },
    EntityCreated {
        entity: AnyEntity,
    },
}

fn update_window_or_defer(
    app_weak: &Weak<AppCell>,
    fg_exec: &ForegroundExecutor,
    handle: AnyWindowHandle,
    mut f: impl FnMut(&mut Window, &mut App) + 'static,
) {
    if let Some(app_cell) = app_weak.upgrade() {
        if let Ok(mut app) = app_cell.try_borrow_mut() {
            let _res = app.update_window(handle, |_, window, cx| f(window, cx));
        } else {
            let app_weak_deferred = Weak::clone(app_weak);
            fg_exec
                .spawn(async move {
                    if let Some(app_cell) = app_weak_deferred.upgrade()
                        && let Ok(mut app) = app_cell.try_borrow_mut()
                    {
                        let _res = app.update_window(handle, |_, window, cx| f(window, cx));
                    }
                })
                .detach();
        }
    }
}

/// Central single-threaded reactive state, entity arena, globals, windows, and effect queue.
pub struct App {
    pub(crate) self_cell: Weak<AppCell>,
    pub(crate) platform: Rc<dyn Platform>,
    pub(crate) entities: EntityMap,
    pub(crate) focus_handles: Arc<FocusMap>,
    globals_by_type: FxHashMap<TypeId, Box<dyn Any>>,
    global_observers: SubscriberSet<TypeId, GlobalObserver>,
    observers: SubscriberSet<EntityId, Observer>,
    event_listeners: SubscriberSet<(EntityId, TypeId), EventSubscriber>,
    release_listeners: SubscriberSet<EntityId, ReleaseListener>,
    new_entity_observers: SubscriberSet<TypeId, EntityCreatedListener>,
    quit_observers: SubscriberSet<(), QuitObserver>,
    windows: HandleTable<WindowId, Option<Box<Window>>>,
    window_stack: Vec<WindowId>,
    window_invalidators_by_entity: FxHashMap<EntityId, Vec<(WindowId, Weak<WindowInvalidator>)>>,
    window_entities: FxHashMap<WindowId, Vec<EntityId>>,
    pending_effects: VecDeque<Effect>,
    flushing_effects: Rc<Cell<bool>>,
    propagate_event: bool,
    active_drag: Option<AnyDrag>,
    terminate_state: Rc<RefCell<TerminateCoordinator>>,
    background_executor: BackgroundExecutor,
    foreground_executor: ForegroundExecutor,
    text_system: Arc<TextSystem>,
}

impl App {
    fn new_cell(platform: Rc<dyn Platform>) -> Rc<AppCell> {
        let background_executor = platform.background_executor();
        let foreground_executor = platform.foreground_executor();
        let text_system = platform.text_system();
        let app = Self {
            self_cell: Weak::new(),
            platform,
            entities: EntityMap::new(),
            focus_handles: Arc::new(FocusMap::default()),
            globals_by_type: FxHashMap::default(),
            global_observers: SubscriberSet::new(),
            observers: SubscriberSet::new(),
            event_listeners: SubscriberSet::new(),
            release_listeners: SubscriberSet::new(),
            new_entity_observers: SubscriberSet::new(),
            quit_observers: SubscriberSet::new(),
            windows: HandleTable::new(),
            window_stack: Vec::new(),
            window_invalidators_by_entity: FxHashMap::default(),
            window_entities: FxHashMap::default(),
            pending_effects: VecDeque::new(),
            flushing_effects: Rc::new(Cell::new(false)),
            propagate_event: true,
            active_drag: None,
            terminate_state: Rc::new(RefCell::new(TerminateCoordinator::default())),
            background_executor,
            foreground_executor,
            text_system,
        };
        AppCell::new(app)
    }

    /// Creates a standalone [`Rc<AppCell>`] for tests without running an event loop.
    #[cfg(any(test, feature = "test-support"))]
    pub fn new_for_test(platform: Rc<dyn Platform>) -> Rc<AppCell> {
        Self::new_cell(platform)
    }

    /// Returns the background task executor.
    pub fn background_executor(&self) -> &BackgroundExecutor {
        &self.background_executor
    }

    /// Returns the foreground main-thread task executor.
    pub fn foreground_executor(&self) -> &ForegroundExecutor {
        &self.foreground_executor
    }

    /// Returns the shared [`TextSystem`].
    pub fn text_system(&self) -> &Arc<TextSystem> {
        &self.text_system
    }

    /// Allocates a new [`FocusHandle`] registered in this application's focus table.
    pub fn focus_handle(&self) -> FocusHandle {
        FocusHandle::new(&self.focus_handles)
    }

    /// Marks `entity_id` as modified, queuing observer notifications and window invalidations.
    ///
    /// Callable as `cx.notify(id)` or `App::notify(cx, id)`.
    pub fn notify(&mut self, entity_id: EntityId) {
        self.entities.bump_state_generation(entity_id);
        if let Some(entries) = self.window_invalidators_by_entity.get_mut(&entity_id) {
            entries.retain(|(_, weak)| {
                if let Some(invalidator) = weak.upgrade() {
                    invalidator.invalidate_view(entity_id);
                    true
                } else {
                    false
                }
            });
        }
        self.pending_effects
            .push_back(Effect::Notify { emitter: entity_id });
    }

    pub(crate) fn register_window_views(
        &mut self,
        window_id: WindowId,
        view_ids: &[EntityId],
        invalidator: &Rc<WindowInvalidator>,
    ) {
        if let Some(prev) = self.window_entities.remove(&window_id) {
            for eid in prev {
                if let Some(entries) = self.window_invalidators_by_entity.get_mut(&eid) {
                    entries.retain(|(wid, _)| *wid != window_id);
                    if entries.is_empty() {
                        self.window_invalidators_by_entity.remove(&eid);
                    }
                }
            }
        }
        let weak = Rc::downgrade(invalidator);
        let mut unique = Vec::with_capacity(view_ids.len());
        let mut seen = FxHashSet::default();
        for &eid in view_ids {
            if seen.insert(eid) {
                unique.push(eid);
                self.window_invalidators_by_entity
                    .entry(eid)
                    .or_default()
                    .push((window_id, Weak::clone(&weak)));
            }
        }
        self.window_entities.insert(window_id, unique);
    }

    /// Executes `f`, returning its result and the set of entities read or leased during execution.
    pub fn detect_accessed_entities<R>(
        &mut self,
        f: impl FnOnce(&mut Self) -> R,
    ) -> (R, FxHashSet<EntityId>) {
        let prev: FxHashSet<EntityId> = {
            let mut guard = self.entities.accessed_entities.borrow_mut();
            std::mem::take(&mut *guard)
        };
        let call_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        match call_result {
            Ok(result) => {
                let accessed: FxHashSet<EntityId> = {
                    let mut guard = self.entities.accessed_entities.borrow_mut();
                    let current = std::mem::take(&mut *guard);
                    guard.extend(prev.iter().copied());
                    guard.extend(current.iter().copied());
                    current
                };
                (result, accessed)
            }
            Err(payload) => {
                *self.entities.accessed_entities.borrow_mut() = prev;
                std::panic::resume_unwind(payload)
            }
        }
    }

    /// Records `entities` as accessed in the current detection scope.
    pub fn extend_accessed(&mut self, entities: &FxHashSet<EntityId>) {
        self.entities.extend_accessed(entities);
    }

    /// Records externally accessed entities for view cache dependency tracking.
    pub fn record_entities_accessed(&mut self, entities: &[EntityId]) {
        let set: FxHashSet<EntityId> = entities.iter().copied().collect();
        self.entities.extend_accessed(&set);
    }

    /// Returns the current mutation/notify generation for `entity_id`.
    pub fn state_generation(&self, entity_id: EntityId) -> u64 {
        self.entities.state_generation(entity_id)
    }

    /// Releases a [`RenderImage`] handle cleanly on the main thread, retiring any cached GPU texture.
    pub fn drop_image(&mut self, image: Arc<crate::widgets::image::RenderImage>) {
        let image_id = image.id();
        for (_, slot) in self.windows.iter_mut() {
            if let Some(win) = slot.as_deref_mut() {
                win.retire_render_image(image_id);
            }
        }
        drop(image);
    }

    /// Queues `callback` to run with `&mut App` at the end of the current update cycle.
    pub fn defer(&mut self, callback: impl FnOnce(&mut App) + 'static) {
        self.pending_effects.push_back(Effect::Defer {
            callback: Box::new(callback),
        });
    }

    /// Returns an [`AsyncApp`] handle usable across `.await` points on the main thread.
    pub fn to_async(&self) -> AsyncApp {
        AsyncApp {
            app: Weak::clone(&self.self_cell),
            background_executor: self.background_executor.clone(),
            foreground_executor: self.foreground_executor.clone(),
        }
    }

    /// Spawns a `!Send` async task receiving `&mut AsyncApp`.
    #[track_caller]
    pub fn spawn<AsyncFn, R>(&self, f: AsyncFn) -> Task<R>
    where
        AsyncFn: AsyncFnOnce(&mut AsyncApp) -> R + 'static,
        R: 'static,
    {
        let mut cx = self.to_async();
        self.foreground_executor
            .spawn(async move { f(&mut cx).await })
    }

    /// Opens `url` in the system handler only if it passes the `http://` / `https://` allowlist.
    pub fn open_url(&self, url: &str) {
        if self.try_open_url(url).is_err() {}
    }

    /// Validates `url` against the `http://` / `https://` allowlist and opens it.
    pub fn try_open_url(&self, url: &str) -> Result<()> {
        if !is_allowed_url(url) {
            return Err(Error::DisallowedUrlScheme(url.to_owned()));
        }
        self.platform.open_url(url);
        Ok(())
    }

    /// Requests application termination via the underlying platform.
    pub fn quit(&self) {
        self.terminate_state.borrow_mut().quitting = true;
        self.platform.quit();
    }

    /// Registers a single-flight termination gate callback invoked on OS Quit requests.
    pub fn on_should_terminate(&self, callback: impl FnMut(TerminateReply, &mut App) + 'static) {
        self.terminate_state.borrow_mut().callback = Some(Box::new(callback));

        let state_rc = Rc::clone(&self.terminate_state);
        let app_weak = Weak::clone(&self.self_cell);
        self.platform.on_should_terminate(Box::new(move |reply| {
            run_terminate_coordinator(&state_rc, reply, |cb, wrapped_reply| {
                if let Some(app_cell) = app_weak.upgrade()
                    && let Ok(mut app) = app_cell.try_borrow_mut()
                {
                    cb(wrapped_reply, &mut app);
                    None
                } else {
                    Some(wrapped_reply)
                }
            });
        }));
    }

    /// Evaluates the single-flight should-terminate gate synchronously/asynchronously in tests.
    pub fn dispatch_should_terminate(&mut self) -> TestTerminateRequest {
        let answer = Rc::new(Cell::new(TerminateAnswer::Pending));
        let answer_cb = Rc::clone(&answer);
        let reply = TerminateReply::new(move |allowed| {
            answer_cb.set(if allowed {
                TerminateAnswer::Allowed
            } else {
                TerminateAnswer::Cancelled
            });
        });

        let state_rc = Rc::clone(&self.terminate_state);
        run_terminate_coordinator(&state_rc, reply, |cb, wrapped_reply| {
            cb(wrapped_reply, self);
            None
        });
        TestTerminateRequest::new(answer)
    }

    /// Registers an async callback polled up to [`SHUTDOWN_TIMEOUT`] during [`Self::shutdown`].
    pub fn on_app_quit<Fut: 'static + Future<Output = ()>>(
        &self,
        mut on_quit: impl FnMut(&mut App) -> Fut + 'static,
    ) -> Subscription {
        let (subscription, activate) = self
            .quit_observers
            .insert((), Box::new(move |cx| Box::pin(on_quit(cx))));
        activate();
        subscription
    }

    /// Runs registered quit observers up to [`SHUTDOWN_TIMEOUT`], closes windows, and flushes effects.
    pub fn shutdown(&mut self) {
        let mut futures: Vec<Option<Pin<Box<dyn Future<Output = ()>>>>> = Vec::new();
        if let Some(observers) = self.quit_observers.remove(&()) {
            for (active, mut observer) in observers {
                if active.get() {
                    futures.push(Some(observer(self)));
                }
            }
        }
        if !futures.is_empty() {
            let join_fut = async move {
                let mut futs = futures;
                std::future::poll_fn(|cx| {
                    let mut all_done = true;
                    for slot in &mut futs {
                        if let Some(fut) = slot.as_mut() {
                            if fut.as_mut().poll(cx).is_ready() {
                                *slot = None;
                            } else {
                                all_done = false;
                            }
                        }
                    }
                    if all_done {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    }
                })
                .await;
            };
            let _completed = self
                .background_executor
                .block_with_timeout(SHUTDOWN_TIMEOUT, join_fut)
                .is_ok();
        }
        self.windows.clear();
        self.window_stack.clear();
        self.window_invalidators_by_entity.clear();
        self.window_entities.clear();
        self.flush_effects();
    }

    /// Writes `item` to the OS clipboard.
    pub fn write_to_clipboard(&self, item: ClipboardItem) {
        self.platform.write_to_clipboard(item);
    }

    /// Reads the current OS clipboard item, if any.
    pub fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        self.platform.read_from_clipboard()
    }

    /// Activates the application.
    pub fn activate(&self, ignoring_other_apps: bool) {
        self.platform.activate(ignoring_other_apps);
    }

    /// Returns all connected displays.
    pub fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        self.platform.displays()
    }

    /// Returns the primary display, if any.
    pub fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        self.platform.primary_display()
    }

    /// Finds a display matching `id`.
    pub fn find_display(&self, id: DisplayId) -> Option<Rc<dyn PlatformDisplay>> {
        self.displays().into_iter().find(|d| d.id() == id)
    }

    // --- Globals ---

    /// Stores or replaces a [`Global`] singleton of type `T`.
    pub fn set_global<T: Global>(&mut self, global: T) {
        let global_type = TypeId::of::<T>();
        self.globals_by_type.insert(global_type, Box::new(global));
        self.pending_effects
            .push_back(Effect::NotifyGlobalObservers { global_type });
    }

    /// Returns `true` if a global of type `T` is currently set.
    pub fn has_global<T: Global>(&self) -> bool {
        self.globals_by_type.contains_key(&TypeId::of::<T>())
    }

    /// Returns an immutable reference to global `T`, panicking if unset.
    pub fn global<T: Global>(&self) -> &T {
        match self.try_global::<T>() {
            Some(g) => g,
            None => panic!("global {} not set", std::any::type_name::<T>()),
        }
    }

    /// Returns an immutable reference to global `T`, or `None` if unset.
    pub fn try_global<T: Global>(&self) -> Option<&T> {
        self.globals_by_type
            .get(&TypeId::of::<T>())
            .and_then(|b| b.downcast_ref::<T>())
    }

    /// Returns a mutable reference to global `T`, panicking if unset.
    pub fn global_mut<T: Global>(&mut self) -> &mut T {
        match self.try_global_mut::<T>() {
            Some(g) => g,
            None => panic!("global {} not set", std::any::type_name::<T>()),
        }
    }

    /// Returns a mutable reference to global `T`, or `None` if unset.
    pub fn try_global_mut<T: Global>(&mut self) -> Option<&mut T> {
        let global_type = TypeId::of::<T>();
        self.pending_effects
            .push_back(Effect::NotifyGlobalObservers { global_type });
        self.globals_by_type
            .get_mut(&global_type)
            .and_then(|b| b.downcast_mut::<T>())
    }

    /// Returns a mutable reference to global `T`, inserting `T::default()` if absent.
    pub fn default_global<T: Global + Default>(&mut self) -> &mut T {
        let global_type = TypeId::of::<T>();
        self.globals_by_type
            .entry(global_type)
            .or_insert_with(|| Box::new(T::default()));
        self.pending_effects
            .push_back(Effect::NotifyGlobalObservers { global_type });
        match self
            .globals_by_type
            .get_mut(&global_type)
            .and_then(|b| b.downcast_mut::<T>())
        {
            Some(g) => g,
            None => unreachable!("global just inserted"),
        }
    }

    /// Removes and returns global `T` if present.
    pub fn remove_global<T: Global>(&mut self) -> Option<T> {
        let global_type = TypeId::of::<T>();
        let removed = self.globals_by_type.remove(&global_type)?;
        self.pending_effects
            .push_back(Effect::NotifyGlobalObservers { global_type });
        removed.downcast::<T>().ok().map(|b| *b)
    }

    fn lease_global<G: Global>(&mut self) -> Box<G> {
        let global_type = TypeId::of::<G>();
        let Some(boxed) = self.globals_by_type.remove(&global_type) else {
            panic!("global {} not set", std::any::type_name::<G>());
        };
        match boxed.downcast::<G>() {
            Ok(g) => g,
            Err(_) => panic!("global {} type mismatch", std::any::type_name::<G>()),
        }
    }

    fn end_global_lease<G: Global>(&mut self, global: Box<G>) {
        let global_type = TypeId::of::<G>();
        self.globals_by_type.insert(global_type, global);
        self.pending_effects
            .push_back(Effect::NotifyGlobalObservers { global_type });
    }

    fn restore_global_lease<G: Global>(&mut self, global: Box<G>) {
        self.globals_by_type.insert(TypeId::of::<G>(), global);
    }

    /// Registers an observer invoked whenever global `G` changes.
    pub fn observe_global<G: Global>(
        &mut self,
        mut f: impl FnMut(&mut App) + 'static,
    ) -> Subscription {
        let (subscription, activate) = self.global_observers.insert(
            TypeId::of::<G>(),
            Box::new(move |cx| {
                f(cx);
                true
            }),
        );
        self.defer(move |_| activate());
        subscription
    }

    // --- Observers & Subscriptions ---

    /// Registers an observer invoked whenever `entity` calls `cx.notify()`.
    pub fn observe<T: 'static>(
        &mut self,
        entity: &Entity<T>,
        mut on_notify: impl FnMut(Entity<T>, &mut App) + 'static,
    ) -> Subscription {
        let weak = entity.downgrade();
        let (subscription, activate) = self.observers.insert(
            entity.entity_id(),
            Box::new(move |cx| {
                if let Some(strong) = weak.upgrade() {
                    on_notify(strong, cx);
                    true
                } else {
                    false
                }
            }),
        );
        activate();
        subscription
    }

    /// Subscribes to typed events emitted by `entity`.
    pub fn subscribe<T, E>(
        &mut self,
        entity: &Entity<T>,
        mut on_event: impl FnMut(Entity<T>, &E, &mut App) + 'static,
    ) -> Subscription
    where
        T: EventEmitter<E>,
        E: Any,
    {
        let weak = entity.downgrade();
        let (subscription, activate) = self.event_listeners.insert(
            (entity.entity_id(), TypeId::of::<E>()),
            Box::new(move |any_event, cx| {
                if let Some(strong) = weak.upgrade()
                    && let Some(event) = any_event.downcast_ref::<E>()
                {
                    on_event(strong, event, cx);
                    true
                } else {
                    false
                }
            }),
        );
        activate();
        subscription
    }

    /// Registers a callback invoked whenever a new entity of type `T` is created.
    pub fn observe_new<T: 'static>(
        &mut self,
        mut on_new: impl FnMut(&mut T, &mut Context<T>) + 'static,
    ) -> Subscription {
        let (subscription, activate) = self.new_entity_observers.insert(
            TypeId::of::<T>(),
            Box::new(move |any_entity, cx| {
                if let Ok(entity) = any_entity.clone().downcast::<T>() {
                    entity.update(cx, |val, cx| on_new(val, cx));
                }
                true
            }),
        );
        activate();
        subscription
    }

    /// Registers a one-shot callback invoked right before `entity` is dropped.
    pub fn observe_release<T: 'static>(
        &self,
        entity: &Entity<T>,
        on_release: impl FnOnce(&mut T, &mut App) + 'static,
    ) -> Subscription {
        let (subscription, activate) = self.release_listeners.insert(
            entity.entity_id(),
            Box::new(move |any, cx| {
                if let Some(val) = any.downcast_mut::<T>() {
                    on_release(val, cx);
                }
            }),
        );
        activate();
        subscription
    }

    /// Registers a one-shot callback invoked right before `entity` is dropped, with `&mut Window`.
    pub fn observe_release_in<T: 'static>(
        &self,
        entity: &Entity<T>,
        window: &Window,
        on_release: impl FnOnce(&mut T, &mut Window, &mut App) + 'static,
    ) -> Subscription {
        let window_handle = window.window_handle();
        self.observe_release(entity, move |val, cx| {
            if window_handle
                .update(cx, |_, window, cx| on_release(val, window, cx))
                .is_err()
            {}
        })
    }

    // --- Event Propagation & Drag ---

    /// Stops further propagation of the currently dispatching UI event.
    pub fn stop_propagation(&mut self) {
        self.propagate_event = false;
    }

    /// Returns whether the currently dispatching event should keep propagating.
    pub fn propagate(&self) -> bool {
        self.propagate_event
    }

    /// Resets propagation to `true` (used at event dispatch boundaries).
    pub fn reset_propagation(&mut self) {
        self.propagate_event = true;
    }

    /// Returns `true` if a drag operation is currently active.
    pub fn has_active_drag(&self) -> bool {
        self.active_drag.is_some()
    }

    /// Returns the active drag cursor style override, if any.
    pub fn active_drag_cursor_style(&self) -> Option<CursorStyle> {
        self.active_drag.as_ref().and_then(|d| d.cursor_style)
    }

    /// Sets a cursor style override on the currently active drag.
    pub fn set_active_drag_cursor_style(&mut self, style: Option<CursorStyle>) {
        if let Some(drag) = self.active_drag.as_mut() {
            drag.cursor_style = style;
        }
    }

    /// Cancels and drops any active drag.
    pub fn stop_active_drag(&mut self) {
        self.active_drag = None;
    }

    /// Starts an active drag.
    pub fn start_drag(&mut self, drag: AnyDrag) {
        self.active_drag = Some(drag);
    }

    /// Returns a reference to the active drag, if any.
    pub fn active_drag(&self) -> Option<&AnyDrag> {
        self.active_drag.as_ref()
    }

    // --- Windows ---

    /// Marks all windows dirty so they refresh on the next frame.
    pub fn refresh_windows(&mut self) {
        self.pending_effects.push_back(Effect::RefreshWindows);
    }

    /// Opens a new window with a root view created by `build_root_view`.
    pub fn open_window<V: 'static + Render>(
        &mut self,
        options: WindowOptions,
        build_root_view: impl FnOnce(&mut Window, &mut App) -> Entity<V>,
    ) -> Result<WindowHandle<V>> {
        let window_id = self.windows.insert(None);
        let any_handle = AnyWindowHandle::new(window_id, TypeId::of::<V>());
        let handle = WindowHandle {
            any_handle,
            _marker: PhantomData,
        };

        let bounds = options
            .window_bounds
            .map(|wb| wb.get_bounds())
            .unwrap_or_else(|| {
                let display = options
                    .display_id
                    .and_then(|id| self.find_display(id))
                    .or_else(|| self.primary_display());
                display.map(|d| d.default_bounds()).unwrap_or_else(|| {
                    Bounds::new(point(px(0.0), px(0.0)), Size::new(px(1024.0), px(768.0)))
                })
            });

        let params = WindowParams {
            app_id: options.app_id.clone(),
            bounds,
            titlebar: options.titlebar.clone(),
            kind: options.kind,
            is_movable: options.is_movable,
            is_resizable: options.is_resizable,
            is_minimizable: options.is_minimizable,
            focus: options.focus,
            show: options.show,
            window_min_size: options.window_min_size,
            tabbing_identifier: options.tabbing_identifier.clone(),
            atlas_page_size: options.atlas_page_size,
            vram_budget_bytes: options.vram_budget_bytes,
        };

        let platform_window = match self.platform.open_window(any_handle, params) {
            Ok(pw) => pw,
            Err(err) => {
                self.windows.remove(window_id);
                return Err(Error::Other(err.to_string()));
            }
        };

        platform_window.set_background_appearance(options.window_background);

        let invalidator = Rc::new(WindowInvalidator::new());
        invalidator.set_waker(platform_window.frame_waker());

        let app_weak = Weak::clone(&self.self_cell);
        let fg_exec = self.foreground_executor.clone();

        {
            let app_weak = Weak::clone(&app_weak);
            let last_dirty = Rc::new(Cell::new(std::time::Instant::now()));
            platform_window.on_request_frame(Box::new(move |opts| {
                let Some(app_cell) = app_weak.upgrade() else {
                    return;
                };
                let Ok(mut app) = app_cell.try_borrow_mut() else {
                    return;
                };
                let _res = app.update_window(any_handle, |_, window, cx| {
                    if window.dirty
                        || window.invalidator.is_dirty()
                        || window.has_next_frame_callbacks()
                        || opts.force_render
                    {
                        last_dirty.set(std::time::Instant::now());
                        window.draw(cx);
                        if let Some(handler) = window.take_last_input_handler() {
                            window.platform_window_mut().set_input_handler(handler);
                        } else {
                            drop(window.platform_window_mut().take_input_handler());
                        }
                        window.present_to_platform();
                    } else if last_dirty.get().elapsed() >= FRAME_IDLE_PAUSE {
                        window.invalidator.pause();
                        window.platform_window_mut().set_frame_delivery(false);
                    }
                });
            }));
        }

        {
            let app_weak = Weak::clone(&app_weak);
            platform_window.on_input(Box::new(move |input| {
                let Some(app_cell) = app_weak.upgrade() else {
                    return DispatchEventResult::default();
                };
                let Ok(mut app) = app_cell.try_borrow_mut() else {
                    return DispatchEventResult::default();
                };
                app.update_window(any_handle, |_, window, cx| {
                    let res = window.dispatch_event(input, cx);
                    if window.dirty {
                        window.invalidator.set_dirty(true);
                    }
                    res
                })
                .unwrap_or_default()
            }));
        }

        {
            let app_weak = Weak::clone(&app_weak);
            let fg_exec = fg_exec.clone();
            platform_window.on_resize(Box::new(move |size, scale| {
                update_window_or_defer(&app_weak, &fg_exec, any_handle, move |window, cx| {
                    window.set_viewport_and_scale(size, scale, cx);
                });
            }));
        }

        {
            let app_weak = Weak::clone(&app_weak);
            let fg_exec = fg_exec.clone();
            platform_window.on_active_status_change(Box::new(move |active| {
                update_window_or_defer(&app_weak, &fg_exec, any_handle, move |window, cx| {
                    window.set_window_active(active, cx);
                });
            }));
        }

        {
            let app_weak = Weak::clone(&app_weak);
            let fg_exec = fg_exec.clone();
            platform_window.on_hover_status_change(Box::new(move |hovered| {
                if !hovered {
                    update_window_or_defer(&app_weak, &fg_exec, any_handle, move |window, cx| {
                        let exit = MouseExitEvent {
                            position: window.mouse_position(),
                            pressed_button: None,
                            modifiers: window.modifiers(),
                        };
                        let _res = window.dispatch_event(PlatformInput::MouseExited(exit), cx);
                    });
                }
            }));
        }

        {
            let app_weak = Weak::clone(&app_weak);
            let fg_exec = fg_exec.clone();
            platform_window.on_moved(Box::new(move || {
                update_window_or_defer(&app_weak, &fg_exec, any_handle, move |window, cx| {
                    window.dispatch_bounds_observers(cx);
                });
            }));
        }

        {
            let app_weak = Weak::clone(&app_weak);
            platform_window.on_should_close(Box::new(move || {
                let Some(app_cell) = app_weak.upgrade() else {
                    return true;
                };
                let Ok(mut app) = app_cell.try_borrow_mut() else {
                    return false;
                };
                app.update_window(any_handle, |_, window, cx| window.should_close(cx))
                    .unwrap_or(true)
            }));
        }

        {
            let app_weak = Weak::clone(&app_weak);
            let fg_exec = fg_exec.clone();
            platform_window.on_close(Box::new(move || {
                if let Some(app_cell) = app_weak.upgrade() {
                    if let Ok(mut app) = app_cell.try_borrow_mut() {
                        let _res = app.update_window(any_handle, |_, window, _| {
                            window.remove_window();
                        });
                    } else {
                        let app_weak_deferred = Weak::clone(&app_weak);
                        fg_exec
                            .spawn(async move {
                                if let Some(app_cell) = app_weak_deferred.upgrade()
                                    && let Ok(mut app) = app_cell.try_borrow_mut()
                                {
                                    let _res = app.update_window(any_handle, |_, window, _| {
                                        window.remove_window();
                                    });
                                }
                            })
                            .detach();
                    }
                }
            }));
        }

        {
            let app_weak = Weak::clone(&app_weak);
            platform_window.on_appearance_changed(Box::new(move || {
                update_window_or_defer(&app_weak, &fg_exec, any_handle, move |window, cx| {
                    let appearance = window.platform_window_mut().appearance();
                    window.set_appearance(appearance, cx);
                });
            }));
        }

        let mut window = Box::new(Window::new_with_limits(
            any_handle,
            platform_window,
            Arc::clone(&self.text_system),
            Rc::clone(&invalidator),
            options.atlas_page_size,
        ));
        let self_ref = &mut *self;
        let root_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            build_root_view(&mut window, self_ref)
        }));
        let root_entity = match root_res {
            Ok(entity) => entity,
            Err(payload) => {
                self.windows.remove(window_id);
                std::panic::resume_unwind(payload);
            }
        };
        let root_id = root_entity.entity_id();
        window.root = Some(root_entity.into());
        self.register_window_views(window_id, &[root_id], &invalidator);

        match options.window_bounds {
            Some(WindowBounds::Fullscreen(_)) => {
                if !window.platform_window_mut().is_fullscreen() {
                    window.platform_window_mut().toggle_fullscreen();
                }
            }
            Some(WindowBounds::Maximized(_)) => {
                if !window.platform_window_mut().is_maximized() {
                    window.platform_window_mut().zoom();
                }
            }
            Some(WindowBounds::Windowed(_)) | None => {}
        }

        invalidator.set_dirty(true);
        window.platform_window_mut().set_frame_delivery(true);

        if let Some(slot) = self.windows.get_mut(window_id) {
            *slot = Some(window);
        }
        self.window_stack.push(window_id);
        Ok(handle)
    }

    /// Returns handles to all currently open windows.
    pub fn windows(&self) -> Vec<AnyWindowHandle> {
        self.windows
            .iter()
            .filter_map(|(_, win)| win.as_ref().map(|w| w.handle))
            .collect()
    }

    /// Returns the active window handle, if any.
    pub fn active_window(&self) -> Option<AnyWindowHandle> {
        if let Some(active) = self.platform.active_window() {
            return Some(active);
        }
        self.window_stack.last().and_then(|&id| {
            self.windows
                .get(id)
                .and_then(|w| w.as_ref().map(|w| w.handle))
        })
    }

    /// Returns open window handles in front-to-back or stack order.
    pub fn window_stack(&self) -> Option<Vec<AnyWindowHandle>> {
        Some(
            self.window_stack
                .iter()
                .rev()
                .filter_map(|&id| {
                    self.windows
                        .get(id)
                        .and_then(|w| w.as_ref().map(|w| w.handle))
                })
                .collect(),
        )
    }

    /// Fallibly updates `entity` with `&mut Context<T>`.
    pub fn try_update_entity<T: 'static, R>(
        &mut self,
        handle: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> Result<R> {
        let mut lease = self.entities.try_lease(handle)?;
        let weak = handle.downgrade();
        let self_ref = &mut *self;
        let call_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut cx = Context::new_context(self_ref, weak);
            update(&mut lease.entity, &mut cx)
        }));
        self.entities.end_lease(lease);
        match call_result {
            Ok(result) => Ok(result),
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    /// Flushes all pending effects, dropped entities, and reclaimed focus handles.
    pub fn flush_effects(&mut self) {
        if self.flushing_effects.get() {
            return;
        }
        let _guard = ReentrancyGuard::enter(&self.flushing_effects);

        loop {
            self.release_dropped_entities();
            self.release_dropped_focus_handles();
            let Some(effect) = self.pending_effects.pop_front() else {
                break;
            };
            match effect {
                Effect::Notify { emitter } => {
                    let observers = self.observers.clone();
                    observers.retain(&emitter, |cb| cb(self));
                }
                Effect::Emit {
                    emitter,
                    event_type,
                    event,
                } => {
                    let event_listeners = self.event_listeners.clone();
                    event_listeners.retain(&(emitter, event_type), |cb| cb(event.as_ref(), self));
                }
                Effect::RefreshWindows => {
                    let ids: Vec<WindowId> = self.windows.iter().map(|(id, _)| id).collect();
                    for id in ids {
                        if let Some(Some(win)) = self.windows.get_mut(id) {
                            win.dirty = true;
                            win.invalidator.set_dirty(true);
                        }
                    }
                }
                Effect::NotifyGlobalObservers { global_type } => {
                    let global_observers = self.global_observers.clone();
                    global_observers.retain(&global_type, |cb| cb(self));
                }
                Effect::Defer { callback } => {
                    callback(self);
                }
                Effect::EntityCreated { entity } => {
                    let ty = entity.entity_type();
                    let new_entity_observers = self.new_entity_observers.clone();
                    new_entity_observers.retain(&ty, |cb| cb(&entity, self));
                }
            }
        }
    }

    /// Flushes effects and redraws any dirty test windows (matching GPUI's test harness).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn flush_test_effects(&mut self) {
        loop {
            self.flush_effects();
            let dirty_windows: Vec<AnyWindowHandle> = self
                .windows
                .iter()
                .filter_map(|(_, slot)| {
                    let win = slot.as_deref()?;
                    win.invalidator.is_dirty().then_some(win.handle)
                })
                .collect();
            if dirty_windows.is_empty() {
                break;
            }
            for handle in dirty_windows {
                if self
                    .update_window(handle, |_, window, cx| {
                        window.draw(cx);
                    })
                    .is_err()
                {}
            }
        }
    }

    fn release_dropped_entities(&mut self) {
        let dropped = self.entities.take_dropped();
        for (entity_id, mut entity_box) in dropped {
            let _ = self.observers.remove(&entity_id);
            if let Some(listeners) = self.release_listeners.remove(&entity_id) {
                for (active, listener) in listeners {
                    if active.get() {
                        listener(entity_box.as_mut(), self);
                    }
                }
            }
            drop(entity_box);
        }
    }

    fn release_dropped_focus_handles(&mut self) {
        let _reclaimed = self.focus_handles.write().reclaim_dropped();
    }
}

impl AppContext for App {
    type Result<T> = T;

    fn new<T: 'static>(&mut self, build_entity: impl FnOnce(&mut Context<T>) -> T) -> Entity<T> {
        let reservation = self.reserve_entity::<T>();
        self.insert_entity(reservation, build_entity)
    }

    fn reserve_entity<T: 'static>(&mut self) -> Reservation<T> {
        Reservation(self.entities.reserve::<T>())
    }

    fn insert_entity<T: 'static>(
        &mut self,
        reservation: Reservation<T>,
        build_entity: impl FnOnce(&mut Context<T>) -> T,
    ) -> Entity<T> {
        let slot = reservation.0;
        let weak = slot.downgrade();
        let value = {
            let mut cx = Context::new_context(self, weak);
            build_entity(&mut cx)
        };
        let entity = self.entities.insert(slot, value);
        self.pending_effects.push_back(Effect::EntityCreated {
            entity: entity.clone().into_any(),
        });
        entity
    }

    fn update_entity<T: 'static, R>(
        &mut self,
        handle: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> R {
        match self.try_update_entity(handle, update) {
            Ok(result) => result,
            Err(err) => panic!("failed to lease entity {}: {err}", handle.entity_id()),
        }
    }

    fn read_entity<T: 'static, R>(
        &self,
        handle: &Entity<T>,
        read: impl FnOnce(&T, &App) -> R,
    ) -> R {
        let entity = self.entities.read(handle);
        read(entity, self)
    }

    fn update_window<T, F>(&mut self, window: AnyWindowHandle, f: F) -> Result<T>
    where
        F: FnOnce(AnyView, &mut Window, &mut App) -> T,
    {
        let Some(slot) = self.windows.get_mut(window.id) else {
            return Err(Error::WindowNotFound);
        };
        let Some(mut win) = slot.take() else {
            return Err(Error::WindowAlreadyBorrowed);
        };
        let Some(root) = win.root.clone() else {
            if let Some(slot) = self.windows.get_mut(window.id) {
                *slot = Some(win);
            }
            return Err(Error::WindowNotFound);
        };
        let self_ref = &mut *self;
        let call_result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(root, &mut win, self_ref)));
        if !win.removed {
            if call_result.is_err() {
                win.reset_transient_draw_state();
            }
            if let Some(slot) = self.windows.get_mut(window.id)
                && slot.is_none()
            {
                *slot = Some(win);
            }
        } else {
            self.windows.remove(window.id);
            self.window_stack.retain(|&id| id != window.id);
            let empty_inv = Rc::new(WindowInvalidator::new());
            self.register_window_views(window.id, &[], &empty_inv);
        }
        match call_result {
            Ok(result) => Ok(result),
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    fn read_window<T, R>(
        &self,
        window: &WindowHandle<T>,
        read: impl FnOnce(Entity<T>, &App) -> R,
    ) -> Result<R>
    where
        T: 'static,
    {
        let Some(slot) = self.windows.get(window.any_handle.id) else {
            return Err(Error::WindowNotFound);
        };
        let Some(win) = slot.as_deref() else {
            return Err(Error::WindowAlreadyBorrowed);
        };
        let Some(root) = win.root.clone() else {
            return Err(Error::WindowNotFound);
        };
        let Ok(entity) = root.downcast::<T>() else {
            return Err(Error::WindowRootTypeMismatch);
        };
        Ok(read(entity, self))
    }

    fn background_spawn<R>(&self, future: impl Future<Output = R> + Send + 'static) -> Task<R>
    where
        R: Send + 'static,
    {
        self.background_executor.spawn(future)
    }

    fn read_global<G: Global, R>(&self, callback: impl FnOnce(&G, &App) -> R) -> R {
        callback(self.global::<G>(), self)
    }
}

/// Entity-scoped mutable context passed into entity update and render callbacks.
pub struct Context<'a, T> {
    app: &'a mut App,
    entity_id: EntityId,
    weak_entity: Option<WeakEntity<T>>,
    _marker: PhantomData<fn(T) -> T>,
}

/// Compatibility alias matching GPUI `ViewContext<T>`.
pub type ViewContext<'a, T> = Context<'a, T>;

impl<'a, T> Deref for Context<'a, T> {
    type Target = App;

    fn deref(&self) -> &Self::Target {
        self.app
    }
}

impl<'a, T> DerefMut for Context<'a, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.app
    }
}

impl<'a, T> std::borrow::Borrow<App> for Context<'a, T> {
    fn borrow(&self) -> &App {
        self.app
    }
}

impl<'a, T> std::borrow::BorrowMut<App> for Context<'a, T> {
    fn borrow_mut(&mut self) -> &mut App {
        self.app
    }
}

impl<'a, T: 'static> Context<'a, T> {
    fn new_context(app: &'a mut App, weak: WeakEntity<T>) -> Self {
        Self {
            app,
            entity_id: weak.entity_id(),
            weak_entity: Some(weak),
            _marker: PhantomData,
        }
    }

    /// Returns the entity's [`EntityId`].
    pub fn entity_id(&self) -> EntityId {
        self.entity_id
    }

    /// Returns a [`WeakEntity<T>`] handle to the current entity.
    pub fn weak_entity(&self) -> WeakEntity<T> {
        self.weak_entity
            .clone()
            .unwrap_or_else(WeakEntity::new_invalid)
    }

    /// Returns a strong [`Entity<T>`] handle to the current entity.
    ///
    /// # Panics
    ///
    /// Panics if called during initial construction before insertion or after release.
    pub fn entity(&self) -> Entity<T> {
        match self.weak_entity().upgrade() {
            Some(entity) => entity,
            None => panic!("Context::entity called before insertion or after release"),
        }
    }

    /// Notifies all observers of this entity and schedules window refresh.
    pub fn notify(&mut self) {
        self.app.notify(self.entity_id);
    }

    /// Emits a typed event `E` to all subscribers of this entity.
    pub fn emit<E: Any>(&mut self, event: E)
    where
        T: EventEmitter<E>,
    {
        self.app.pending_effects.push_back(Effect::Emit {
            emitter: self.entity_id,
            event_type: TypeId::of::<E>(),
            event: Box::new(event),
        });
    }

    /// Allocates a new [`FocusHandle`].
    pub fn focus_handle(&self) -> FocusHandle {
        self.app.focus_handle()
    }

    /// Wraps a method callback receiving `(&mut T, &E, &mut Window, &mut Context<T>)`
    /// into a window-level callback `Fn(&E, &mut Window, &mut App)`.
    pub fn listener<E: ?Sized>(
        &self,
        f: impl Fn(&mut T, &E, &mut Window, &mut Context<T>) + 'static,
    ) -> impl Fn(&E, &mut Window, &mut App) + 'static {
        let view = self.weak_entity();
        move |e: &E, window: &mut Window, cx: &mut App| {
            if view.update(cx, |view, cx| f(view, e, window, cx)).is_err() {}
        }
    }

    /// Wraps a method callback receiving `(&mut T, &E, &mut Context<T>)`
    /// into an app-level callback `Fn(&E, &mut App)`.
    pub fn processor<E: ?Sized>(
        &self,
        f: impl Fn(&mut T, &E, &mut Context<T>) + 'static,
    ) -> impl Fn(&E, &mut App) + 'static {
        let view = self.weak_entity();
        move |e: &E, cx: &mut App| {
            if view.update(cx, |view, cx| f(view, e, cx)).is_err() {}
        }
    }

    /// Spawns a `!Send` main-thread task scoped to this entity.
    #[track_caller]
    pub fn spawn<AsyncFn, R>(&self, f: AsyncFn) -> Task<R>
    where
        AsyncFn: AsyncFnOnce(WeakEntity<T>, &mut AsyncApp) -> R + 'static,
        R: 'static,
    {
        let this = self.weak_entity();
        self.app.spawn(async move |cx| f(this, cx).await)
    }

    /// Spawns a `!Send` main-thread task scoped to this entity and `window`.
    #[track_caller]
    pub fn spawn_in<AsyncFn, R>(&self, window: &Window, f: AsyncFn) -> Task<R>
    where
        AsyncFn: AsyncFnOnce(WeakEntity<T>, &mut AsyncWindowContext) -> R + 'static,
        R: 'static,
    {
        let this = self.weak_entity();
        let mut window_cx = window.to_async(self.app);
        self.app
            .foreground_executor
            .spawn(async move { f(this, &mut window_cx).await })
    }

    /// Defers `f` to run with `(&mut T, &mut Context<T>)` after the current update.
    pub fn defer(&mut self, f: impl FnOnce(&mut T, &mut Context<T>) + 'static) {
        let weak = self.weak_entity();
        self.app.defer(move |cx| if weak.update(cx, f).is_err() {});
    }

    /// Defers `f` to run with `(&mut T, &mut Window, &mut Context<T>)` after the current update.
    pub fn defer_in(
        &mut self,
        window: &Window,
        f: impl FnOnce(&mut T, &mut Window, &mut Context<T>) + 'static,
    ) {
        let weak = self.weak_entity();
        let win_handle = window.window_handle();
        self.app.defer(move |cx| {
            if win_handle
                .update(cx, |_, window, cx| {
                    if weak.update(cx, |entity, cx| f(entity, window, cx)).is_err() {}
                })
                .is_err()
            {}
        });
    }

    /// Observes changes on `observed_entity`, invoking `on_notify`.
    pub fn observe<T2: 'static>(
        &mut self,
        observed_entity: &Entity<T2>,
        mut on_notify: impl FnMut(&mut T, Entity<T2>, &mut Context<T>) + 'static,
    ) -> Subscription {
        let this = self.weak_entity();
        self.app.observe(observed_entity, move |observed, cx| {
            if this
                .update(cx, |this, cx| on_notify(this, observed, cx))
                .is_err()
            {}
        })
    }

    /// Observes changes on `self`.
    pub fn observe_self(
        &mut self,
        mut on_notify: impl FnMut(&mut T, &mut Context<T>) + 'static,
    ) -> Subscription {
        let entity = self.entity();
        self.observe(&entity, move |this, _, cx| on_notify(this, cx))
    }

    /// Observes changes on `observed_entity` with `&mut Window` access.
    pub fn observe_in<T2: 'static>(
        &mut self,
        observed_entity: &Entity<T2>,
        window: &Window,
        mut on_notify: impl FnMut(&mut T, Entity<T2>, &mut Window, &mut Context<T>) + 'static,
    ) -> Subscription {
        let this = self.weak_entity();
        let win_handle = window.window_handle();
        self.app.observe(observed_entity, move |observed, cx| {
            if win_handle
                .update(cx, |_, window, cx| {
                    if this
                        .update(cx, |this, cx| on_notify(this, observed, window, cx))
                        .is_err()
                    {}
                })
                .is_err()
            {}
        })
    }

    /// Subscribes to events of type `E` emitted by `emitter`.
    pub fn subscribe<T2, E>(
        &mut self,
        emitter: &Entity<T2>,
        mut on_event: impl FnMut(&mut T, Entity<T2>, &E, &mut Context<T>) + 'static,
    ) -> Subscription
    where
        T2: EventEmitter<E>,
        E: Any,
    {
        let this = self.weak_entity();
        self.app.subscribe(emitter, move |emitter, event, cx| {
            if this
                .update(cx, |this, cx| on_event(this, emitter, event, cx))
                .is_err()
            {}
        })
    }

    /// Subscribes to events of type `E` emitted by `self`.
    pub fn subscribe_self<E: Any>(
        &mut self,
        mut on_event: impl FnMut(&mut T, &E, &mut Context<T>) + 'static,
    ) -> Subscription
    where
        T: EventEmitter<E>,
    {
        let entity = self.entity();
        self.subscribe(&entity, move |this, _, event, cx| on_event(this, event, cx))
    }

    /// Subscribes to events of type `E` emitted by `emitter` with `&mut Window` access.
    pub fn subscribe_in<T2, E>(
        &mut self,
        emitter: &Entity<T2>,
        window: &Window,
        mut on_event: impl FnMut(&mut T, Entity<T2>, &E, &mut Window, &mut Context<T>) + 'static,
    ) -> Subscription
    where
        T2: EventEmitter<E>,
        E: Any,
    {
        let this = self.weak_entity();
        let win_handle = window.window_handle();
        self.app.subscribe(emitter, move |emitter, event, cx| {
            if win_handle
                .update(cx, |_, window, cx| {
                    if this
                        .update(cx, |this, cx| on_event(this, emitter, event, window, cx))
                        .is_err()
                    {}
                })
                .is_err()
            {}
        })
    }

    /// Registers a one-shot callback invoked when `self` is released.
    pub fn on_release(&self, on_release: impl FnOnce(&mut T, &mut App) + 'static) -> Subscription {
        let entity = self.entity();
        self.app.observe_release(&entity, on_release)
    }

    /// Registers a callback invoked when `observed` is released.
    pub fn observe_release<T2: 'static>(
        &self,
        observed: &Entity<T2>,
        on_release: impl FnOnce(&mut T, &mut T2, &mut App) + 'static,
    ) -> Subscription {
        let this = self.weak_entity();
        self.app.observe_release(observed, move |observed, cx| {
            if this
                .update(cx, |this, cx| on_release(this, observed, cx))
                .is_err()
            {}
        })
    }

    /// Registers a callback invoked when `self` is released, with `&mut Window` access.
    pub fn on_release_in(
        &self,
        window: &Window,
        on_release: impl FnOnce(&mut T, &mut Window, &mut App) + 'static,
    ) -> Subscription {
        let entity = self.entity();
        self.app.observe_release_in(&entity, window, on_release)
    }

    /// Registers a callback invoked when `observed` is released, with `&mut Window` access.
    pub fn observe_release_in<T2: 'static>(
        &self,
        observed: &Entity<T2>,
        window: &Window,
        on_release: impl FnOnce(&mut T, &mut T2, &mut Window, &mut Context<T>) + 'static,
    ) -> Subscription {
        let this = self.weak_entity();
        self.app
            .observe_release_in(observed, window, move |observed, window, cx| {
                if this
                    .update(cx, |this, cx| on_release(this, observed, window, cx))
                    .is_err()
                {}
            })
    }

    /// Observes changes to global `G`.
    pub fn observe_global<G: Global>(
        &mut self,
        mut f: impl FnMut(&mut T, &mut Context<T>) + 'static,
    ) -> Subscription {
        let handle = self.weak_entity();
        self.app.observe_global::<G>(
            move |cx| {
                if handle.update(cx, |this, cx| f(this, cx)).is_err() {}
            },
        )
    }

    /// Observes changes to global `G` with `&mut Window` access.
    pub fn observe_global_in<G: Global>(
        &mut self,
        window: &Window,
        mut f: impl FnMut(&mut T, &mut Window, &mut Context<T>) + 'static,
    ) -> Subscription {
        let handle = self.weak_entity();
        let win_handle = window.window_handle();
        self.app.observe_global::<G>(move |cx| {
            if win_handle
                .update(cx, |_, window, cx| {
                    if handle.update(cx, |this, cx| f(this, window, cx)).is_err() {}
                })
                .is_err()
            {}
        })
    }

    /// Registers a quit observer scoped to this entity.
    pub fn on_app_quit<Fut: 'static + Future<Output = ()>>(
        &self,
        mut on_quit: impl FnMut(&mut T, &mut Context<T>) -> Fut + 'static,
    ) -> Subscription {
        let handle = self.weak_entity();
        self.app.on_app_quit(move |cx| {
            let fut = handle.update(cx, |entity, cx| on_quit(entity, cx)).ok();
            async move {
                if let Some(f) = fut {
                    f.await;
                }
            }
        })
    }

    /// Registers a callback invoked on the next frame rendered by `window`.
    pub fn on_next_frame(
        &self,
        window: &mut Window,
        f: impl FnOnce(&mut T, &mut Window, &mut Context<T>) + 'static,
    ) {
        let weak = self.weak_entity();
        window.on_next_frame(
            move |window, cx| {
                if weak.update(cx, |this, cx| f(this, window, cx)).is_err() {}
            },
        );
    }

    /// Observes window resize/move events.
    pub fn observe_window_bounds(
        &self,
        window: &mut Window,
        mut callback: impl FnMut(&mut T, &mut Window, &mut Context<T>) + 'static,
    ) -> Subscription {
        let view = self.weak_entity();
        let (subscription, activate) = window.bounds_observers.insert(
            (),
            Box::new(move |window, cx| {
                view.update(cx, |view, cx| callback(view, window, cx))
                    .is_ok()
            }),
        );
        activate();
        subscription
    }

    /// Observes window activation/deactivation events.
    pub fn observe_window_activation(
        &self,
        window: &mut Window,
        mut callback: impl FnMut(&mut T, &mut Window, &mut Context<T>) + 'static,
    ) -> Subscription {
        let view = self.weak_entity();
        let (subscription, activate) = window.activation_observers.insert(
            (),
            Box::new(move |window, cx| {
                view.update(cx, |view, cx| callback(view, window, cx))
                    .is_ok()
            }),
        );
        activate();
        subscription
    }

    /// Observes window appearance (light/dark) changes.
    pub fn observe_window_appearance(
        &self,
        window: &mut Window,
        mut callback: impl FnMut(&mut T, &mut Window, &mut Context<T>) + 'static,
    ) -> Subscription {
        let view = self.weak_entity();
        let (subscription, activate) = window.appearance_observers.insert(
            (),
            Box::new(move |window, cx| {
                view.update(cx, |view, cx| callback(view, window, cx))
                    .is_ok()
            }),
        );
        activate();
        subscription
    }

    /// Registers a listener fired when `handle` directly gains focus.
    pub fn on_focus(
        &self,
        handle: &FocusHandle,
        window: &mut Window,
        mut listener: impl FnMut(&mut T, &mut Window, &mut Context<T>) + 'static,
    ) -> Subscription {
        let view = self.weak_entity();
        let target_id = handle.focus_id();
        window.on_focus_in(target_id, move |event, window, cx| {
            if event.current_focus_path.last() == Some(&target_id) {
                view.update(cx, |this, cx| listener(this, window, cx))
                    .is_ok()
            } else {
                true
            }
        })
    }

    /// Registers a listener fired when `handle` or any descendant gains focus.
    pub fn on_focus_in(
        &self,
        handle: &FocusHandle,
        window: &mut Window,
        mut listener: impl FnMut(&mut T, &mut Window, &mut Context<T>) + 'static,
    ) -> Subscription {
        let view = self.weak_entity();
        let target_id = handle.focus_id();
        window.on_focus_in(target_id, move |event, window, cx| {
            if event.is_focus_in(target_id) {
                view.update(cx, |this, cx| listener(this, window, cx))
                    .is_ok()
            } else {
                true
            }
        })
    }

    /// Registers a listener fired when `handle` directly loses focus.
    pub fn on_blur(
        &self,
        handle: &FocusHandle,
        window: &mut Window,
        mut listener: impl FnMut(&mut T, &mut Window, &mut Context<T>) + 'static,
    ) -> Subscription {
        let view = self.weak_entity();
        let target_id = handle.focus_id();
        window.on_focus_out(target_id, move |event, window, cx| {
            if event.previous_focus_path.last() == Some(&target_id) {
                view.update(cx, |this, cx| listener(this, window, cx))
                    .is_ok()
            } else {
                true
            }
        })
    }

    /// Registers a listener fired when window focus is lost globally.
    pub fn on_focus_lost(
        &self,
        window: &mut Window,
        mut listener: impl FnMut(&mut T, &mut Window, &mut Context<T>) + 'static,
    ) -> Subscription {
        let view = self.weak_entity();
        window.on_focus_lost(move |window, cx| {
            view.update(cx, |this, cx| listener(this, window, cx))
                .is_ok()
        })
    }

    /// Registers a listener fired when focus moves out of `handle`'s subtree.
    pub fn on_focus_out(
        &self,
        handle: &FocusHandle,
        window: &mut Window,
        mut listener: impl FnMut(&mut T, FocusOutEvent, &mut Window, &mut Context<T>) + 'static,
    ) -> Subscription {
        let view = self.weak_entity();
        let target_id = handle.focus_id();
        window.on_focus_out(target_id, move |event, window, cx| {
            if event.is_focus_out(target_id) {
                let blurred_id = event
                    .previous_focus_path
                    .last()
                    .copied()
                    .unwrap_or(target_id);
                let out = FocusOutEvent {
                    blurred: crate::focus::WeakFocusHandle::from_id(blurred_id, &cx.focus_handles),
                };
                view.update(cx, |this, cx| listener(this, out, window, cx))
                    .is_ok()
            } else {
                true
            }
        })
    }

    /// Focuses another focusable view `view`.
    pub fn focus_view<V: crate::focus::Focusable>(&self, view: &Entity<V>, window: &mut Window) {
        let handle = view.read(self.app).focus_handle(self.app);
        window.focus(&handle);
    }

    /// Focuses `self` if `T: Focusable`.
    pub fn focus_self(&self, window: &mut Window)
    where
        T: crate::focus::Focusable,
    {
        let entity = self.entity();
        let handle = entity.read(self.app).focus_handle(self.app);
        window.focus(&handle);
    }

    /// Registers a one-shot callback invoked when this entity is released (alias of `on_release`).
    pub fn on_drop(&self, on_drop: impl FnOnce(&mut T, &mut App) + 'static) -> Subscription {
        self.on_release(on_drop)
    }
}

impl<'a, T: 'static> AppContext for Context<'a, T> {
    type Result<R> = R;

    fn new<U: 'static>(&mut self, build_entity: impl FnOnce(&mut Context<U>) -> U) -> Entity<U> {
        self.app.new(build_entity)
    }

    fn reserve_entity<U: 'static>(&mut self) -> Reservation<U> {
        self.app.reserve_entity()
    }

    fn insert_entity<U: 'static>(
        &mut self,
        reservation: Reservation<U>,
        build_entity: impl FnOnce(&mut Context<U>) -> U,
    ) -> Entity<U> {
        self.app.insert_entity(reservation, build_entity)
    }

    fn update_entity<U: 'static, R>(
        &mut self,
        handle: &Entity<U>,
        update: impl FnOnce(&mut U, &mut Context<U>) -> R,
    ) -> R {
        self.app.update_entity(handle, update)
    }

    fn read_entity<U: 'static, R>(
        &self,
        handle: &Entity<U>,
        read: impl FnOnce(&U, &App) -> R,
    ) -> R {
        self.app.read_entity(handle, read)
    }

    fn update_window<U, F>(&mut self, window: AnyWindowHandle, f: F) -> Result<U>
    where
        F: FnOnce(AnyView, &mut Window, &mut App) -> U,
    {
        self.app.update_window(window, f)
    }

    fn read_window<U, R>(
        &self,
        window: &WindowHandle<U>,
        read: impl FnOnce(Entity<U>, &App) -> R,
    ) -> Result<R>
    where
        U: 'static,
    {
        self.app.read_window(window, read)
    }

    fn background_spawn<R>(&self, future: impl Future<Output = R> + Send + 'static) -> Task<R>
    where
        R: Send + 'static,
    {
        self.app.background_spawn(future)
    }

    fn read_global<G: Global, R>(&self, callback: impl FnOnce(&G, &App) -> R) -> R {
        self.app.read_global(callback)
    }
}

/// Asynchronous handle to [`App`] usable across `.await` points on the main thread.
#[derive(Clone)]
pub struct AsyncApp {
    pub(crate) app: Weak<AppCell>,
    pub(crate) background_executor: BackgroundExecutor,
    pub(crate) foreground_executor: ForegroundExecutor,
}

impl AsyncApp {
    /// Mutably borrows [`App`] and executes `f`.
    pub fn update<R>(&self, f: impl FnOnce(&mut App) -> R) -> Result<R> {
        let app_cell = self.app.upgrade().ok_or(Error::WindowNotFound)?;
        let mut app = app_cell
            .try_borrow_mut()
            .map_err(|_| Error::EntityAlreadyBorrowed)?;
        Ok(f(&mut app))
    }

    /// Immutably borrows [`App`] and executes `f`.
    pub fn read<R>(&self, f: impl FnOnce(&App) -> R) -> Result<R> {
        let app_cell = self.app.upgrade().ok_or(Error::WindowNotFound)?;
        let app = app_cell
            .try_borrow()
            .map_err(|_| Error::EntityAlreadyBorrowed)?;
        Ok(f(&app))
    }

    /// Returns the background executor.
    pub fn background_executor(&self) -> &BackgroundExecutor {
        &self.background_executor
    }

    /// Returns the foreground executor.
    pub fn foreground_executor(&self) -> &ForegroundExecutor {
        &self.foreground_executor
    }

    /// Opens a new window asynchronously.
    pub fn open_window<V: 'static + Render>(
        &self,
        options: WindowOptions,
        build_root_view: impl FnOnce(&mut Window, &mut App) -> Entity<V>,
    ) -> Result<WindowHandle<V>> {
        self.update(|cx| cx.open_window(options, build_root_view))?
    }

    /// Updates a global singleton asynchronously.
    pub fn update_global<G: Global, R>(&self, f: impl FnOnce(&mut G, &mut App) -> R) -> Result<R> {
        self.update(|cx| cx.update_global(f))
    }
}

impl AppContext for AsyncApp {
    type Result<T> = Result<T>;

    fn new<T: 'static>(
        &mut self,
        build_entity: impl FnOnce(&mut Context<T>) -> T,
    ) -> Result<Entity<T>> {
        self.update(|cx| cx.new(build_entity))
    }

    fn reserve_entity<T: 'static>(&mut self) -> Result<Reservation<T>> {
        self.update(|cx| cx.reserve_entity())
    }

    fn insert_entity<T: 'static>(
        &mut self,
        reservation: Reservation<T>,
        build_entity: impl FnOnce(&mut Context<T>) -> T,
    ) -> Result<Entity<T>> {
        self.update(|cx| cx.insert_entity(reservation, build_entity))
    }

    fn update_entity<T: 'static, R>(
        &mut self,
        handle: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> Result<R> {
        let app_cell = self.app.upgrade().ok_or(Error::EntityReleased)?;
        let mut app = app_cell
            .try_borrow_mut()
            .map_err(|_| Error::EntityAlreadyBorrowed)?;
        app.try_update_entity(handle, update)
    }

    fn read_entity<T: 'static, R>(
        &self,
        handle: &Entity<T>,
        read: impl FnOnce(&T, &App) -> R,
    ) -> Result<R> {
        let app_cell = self.app.upgrade().ok_or(Error::EntityReleased)?;
        let app = app_cell
            .try_borrow()
            .map_err(|_| Error::EntityAlreadyBorrowed)?;
        let entity = app.entities.try_read(handle)?;
        Ok(read(entity, &app))
    }

    fn update_window<T, F>(&mut self, window: AnyWindowHandle, f: F) -> Result<T>
    where
        F: FnOnce(AnyView, &mut Window, &mut App) -> T,
    {
        self.update(|cx| cx.update_window(window, f))?
    }

    fn read_window<T, R>(
        &self,
        window: &WindowHandle<T>,
        read: impl FnOnce(Entity<T>, &App) -> R,
    ) -> Result<R>
    where
        T: 'static,
    {
        self.read(|cx| cx.read_window(window, read))?
    }

    fn background_spawn<R>(&self, future: impl Future<Output = R> + Send + 'static) -> Task<R>
    where
        R: Send + 'static,
    {
        self.background_executor.spawn(future)
    }

    fn read_global<G: Global, R>(&self, callback: impl FnOnce(&G, &App) -> R) -> Result<R> {
        self.read(|cx| callback(cx.global::<G>(), cx))
    }
}

/// Asynchronous handle bound to both [`App`] and a specific [`Window`].
#[derive(Clone)]
pub struct AsyncWindowContext {
    pub(crate) app: AsyncApp,
    pub(crate) window: AnyWindowHandle,
}

impl AsyncWindowContext {
    /// Creates an [`AsyncWindowContext`].
    pub fn new(app: AsyncApp, window: AnyWindowHandle) -> Self {
        Self { app, window }
    }

    /// Returns the underlying [`AsyncApp`].
    pub fn app_cx(&self) -> &AsyncApp {
        &self.app
    }

    /// Returns the background executor.
    pub fn background_executor(&self) -> &BackgroundExecutor {
        self.app.background_executor()
    }

    /// Returns the foreground executor.
    pub fn foreground_executor(&self) -> &ForegroundExecutor {
        self.app.foreground_executor()
    }

    /// Updates the associated window and executes `f`.
    pub fn update<R>(&mut self, f: impl FnOnce(&mut Window, &mut App) -> R) -> Result<R> {
        self.app
            .update_window(self.window, |_, window, cx| f(window, cx))
    }

    /// Updates the window's root view of type `V`.
    pub fn update_root<V: 'static, R>(
        &mut self,
        f: impl FnOnce(&mut V, &mut Window, &mut Context<V>) -> R,
    ) -> Result<R> {
        self.app.update_window(self.window, |root, window, cx| {
            let entity = root
                .downcast::<V>()
                .map_err(|_| Error::WindowRootTypeMismatch)?;
            entity.try_update(cx, |val, cx| f(val, window, cx))
        })?
    }
}

impl AppContext for AsyncWindowContext {
    type Result<T> = Result<T>;

    fn new<T: 'static>(
        &mut self,
        build_entity: impl FnOnce(&mut Context<T>) -> T,
    ) -> Result<Entity<T>> {
        self.app.new(build_entity)
    }

    fn reserve_entity<T: 'static>(&mut self) -> Result<Reservation<T>> {
        self.app.reserve_entity()
    }

    fn insert_entity<T: 'static>(
        &mut self,
        reservation: Reservation<T>,
        build_entity: impl FnOnce(&mut Context<T>) -> T,
    ) -> Result<Entity<T>> {
        self.app.insert_entity(reservation, build_entity)
    }

    fn update_entity<T: 'static, R>(
        &mut self,
        handle: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> Result<R> {
        self.app.update_entity(handle, update)
    }

    fn read_entity<T: 'static, R>(
        &self,
        handle: &Entity<T>,
        read: impl FnOnce(&T, &App) -> R,
    ) -> Result<R> {
        self.app.read_entity(handle, read)
    }

    fn update_window<T, F>(&mut self, window: AnyWindowHandle, f: F) -> Result<T>
    where
        F: FnOnce(AnyView, &mut Window, &mut App) -> T,
    {
        self.app.update_window(window, f)
    }

    fn read_window<T, R>(
        &self,
        window: &WindowHandle<T>,
        read: impl FnOnce(Entity<T>, &App) -> R,
    ) -> Result<R>
    where
        T: 'static,
    {
        self.app.read_window(window, read)
    }

    fn background_spawn<R>(&self, future: impl Future<Output = R> + Send + 'static) -> Task<R>
    where
        R: Send + 'static,
    {
        self.app.background_spawn(future)
    }

    fn read_global<G: Global, R>(&self, callback: impl FnOnce(&G, &App) -> R) -> Result<R> {
        self.app.read_global(callback)
    }
}

impl VisualContext for AsyncWindowContext {
    fn window_handle(&self) -> AnyWindowHandle {
        self.window
    }

    fn update_window_entity<T: 'static, R>(
        &mut self,
        entity: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Window, &mut Context<T>) -> R,
    ) -> Result<R> {
        self.app.update_window(self.window, |_, window, cx| {
            entity.try_update(cx, |val, cx| update(val, window, cx))
        })?
    }

    fn new_window_entity<T: 'static>(
        &mut self,
        build_entity: impl FnOnce(&mut Window, &mut Context<T>) -> T,
    ) -> Result<Entity<T>> {
        self.app.update_window(self.window, |_, window, cx| {
            let slot = cx.reserve_entity::<T>();
            let weak = slot.0.downgrade();
            let value = {
                let mut entity_cx = Context::new_context(cx, weak);
                build_entity(window, &mut entity_cx)
            };
            let entity = cx.entities.insert(slot.0, value);
            cx.pending_effects.push_back(Effect::EntityCreated {
                entity: entity.clone().into_any(),
            });
            entity
        })
    }
}

impl AnyWindowHandle {
    /// Updates the window associated with this handle inside `cx`.
    pub fn update<C, R>(
        self,
        cx: &mut C,
        update: impl FnOnce(AnyView, &mut Window, &mut App) -> R,
    ) -> Result<R>
    where
        C: AppContext,
    {
        cx.update_window(self, update)
    }

    /// Reads the root view of this window inside `cx`.
    pub fn read<V: 'static, R>(
        self,
        cx: &App,
        read: impl FnOnce(Entity<V>, &App) -> R,
    ) -> Result<R> {
        let typed = self.downcast::<V>().ok_or(Error::WindowRootTypeMismatch)?;
        cx.read_window(&typed, read)
    }
}

impl<V: 'static> WindowHandle<V> {
    /// Updates the root view `V` and window inside `cx`.
    pub fn update<C, R>(
        &self,
        cx: &mut C,
        update: impl FnOnce(&mut V, &mut Window, &mut Context<V>) -> R,
    ) -> Result<R>
    where
        C: AppContext,
    {
        cx.update_window(self.any_handle, |root, window, cx| {
            let entity = root
                .downcast::<V>()
                .map_err(|_| Error::WindowRootTypeMismatch)?;
            entity.try_update(cx, |view, cx| update(view, window, cx))
        })?
    }

    /// Reads the root view `V` inside `cx`.
    pub fn read_with<C, R>(&self, cx: &C, read: impl FnOnce(&V, &App) -> R) -> Result<R>
    where
        C: AppContext,
        Result<C::Result<R>>: Flatten<R>,
    {
        Flatten::flatten(cx.read_window(self, |entity, cx| cx.read_entity(&entity, read)))
    }
}

impl Bounds<Pixels> {
    /// Computes window bounds of `size` centered on `display_id` (or the primary display).
    pub fn centered(display_id: Option<DisplayId>, size: Size<Pixels>, cx: &App) -> Self {
        let display = display_id
            .and_then(|id| cx.find_display(id))
            .or_else(|| cx.primary_display());
        if let Some(display) = display {
            Bounds::centered_in(size, display.bounds())
        } else {
            Bounds::new(point(px(0.0), px(0.0)), size)
        }
    }

    /// Returns the usable bounds of `display_id` (or the primary display).
    pub fn maximized(display_id: Option<DisplayId>, cx: &App) -> Self {
        let display = display_id
            .and_then(|id| cx.find_display(id))
            .or_else(|| cx.primary_display());
        if let Some(display) = display {
            display.visible_bounds()
        } else {
            Bounds::new(point(px(0.0), px(0.0)), Size::new(px(1024.0), px(768.0)))
        }
    }
}

struct ReentrancyGuard(Rc<Cell<bool>>);

impl ReentrancyGuard {
    fn enter(flag: &Rc<Cell<bool>>) -> Self {
        flag.set(true);
        Self(Rc::clone(flag))
    }
}

impl Drop for ReentrancyGuard {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// Ensures `Application::headless().run(...)` and `App::new_for_test` remain thread-safe
/// without any `unsafe` traits; `AppCell` is `!Send` via `Rc`/`RefCell`.
static _APP_IS_SYNC_MARKER: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::WindowAppearance;

    struct Counter {
        count: i32,
        focus: FocusHandle,
    }

    impl Render for Counter {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> impl crate::element::IntoElement {
            crate::element::Empty
        }
    }

    impl crate::focus::Focusable for Counter {
        fn focus_handle(&self, _cx: &App) -> FocusHandle {
            self.focus.clone()
        }
    }

    #[derive(Debug, PartialEq)]
    struct CounterChanged(i32);

    impl EventEmitter<CounterChanged> for Counter {}

    #[derive(Default, Debug, PartialEq)]
    struct TestGlobal {
        clicks: usize,
    }

    impl Global for TestGlobal {}

    #[test]
    fn open_url_enforces_http_https_allowlist() {
        assert!(is_allowed_url("http://example.com"));
        assert!(is_allowed_url("https://example.com/path?a=1#frag"));
        assert!(is_allowed_url("HTTPS://EXAMPLE.COM"));
        assert!(is_allowed_url("https://example.com/café"));

        for bad in [
            "",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,hi",
            "mailto:user@example.com",
            "ssh://host",
            "http://",
            "https:///path",
            "https://example.com\n",
            " https://example.com",
            "https://user@",
            "http://:80",
            "https://:443",
            "http://user@:80",
            "https://example.com/\u{00A0}foo",
            "https://example.com/\u{2003}foo",
            "https://example.com/\u{0085}foo",
            "https://example.com/\u{3000}foo",
            "https://example.com/\u{200B}foo",
            "https://example.com/\u{FEFF}foo",
            "https://example.com/\u{202E}foo",
            "https://example.com/\u{00AD}foo",
            "https://example.com/\u{034F}foo",
            "https://example.com/\u{061C}foo",
            "https://example.com/\u{180E}foo",
            "https://example.com/\u{2066}foo",
        ] {
            assert!(!is_allowed_url(bad), "should reject {bad:?}");
        }

        let platform = Rc::new(HeadlessPlatform::new());
        let app_cell = App::new_for_test(platform);
        let app = app_cell.borrow();
        assert!(app.try_open_url("https://sprite.dev/docs").is_ok());
        assert!(matches!(
            app.try_open_url("file:///etc/passwd"),
            Err(Error::DisallowedUrlScheme(_))
        ));
        // `open_url` returns `()` and silently ignores rejected schemes.
        app.open_url("javascript:alert(1)");
    }

    #[test]
    fn should_terminate_state_machine_matches_single_flight_contract() {
        let platform = Rc::new(HeadlessPlatform::new());
        let app_cell = App::new_for_test(platform);
        let mut app = app_cell.borrow_mut();

        // 1. Without callback, immediately allowed.
        assert_eq!(
            app.dispatch_should_terminate().answer(),
            TerminateAnswer::Allowed
        );

        // 2. Callback holding reply: pending -> cancel / allow.
        let held: Rc<RefCell<Vec<TerminateReply>>> = Rc::default();
        let held_cb = Rc::clone(&held);
        app.on_should_terminate(move |reply, _| held_cb.borrow_mut().push(reply));

        let req1 = app.dispatch_should_terminate();
        assert_eq!(req1.answer(), TerminateAnswer::Pending);
        let req2 = app.dispatch_should_terminate();
        assert_eq!(req2.answer(), TerminateAnswer::Cancelled);
        assert_eq!(held.borrow().len(), 1);

        held.borrow_mut().pop().unwrap().cancel();
        assert_eq!(req1.answer(), TerminateAnswer::Cancelled);

        let req3 = app.dispatch_should_terminate();
        assert_eq!(req3.answer(), TerminateAnswer::Pending);
        held.borrow_mut().pop().unwrap().allow();
        assert_eq!(req3.answer(), TerminateAnswer::Allowed);

        // 3. Dropped reply allows termination.
        app.on_should_terminate(|reply, _| drop(reply));
        assert_eq!(
            app.dispatch_should_terminate().answer(),
            TerminateAnswer::Allowed
        );

        // 4. App::quit() bypasses callback.
        let asked = Rc::new(Cell::new(false));
        let asked_cb = Rc::clone(&asked);
        app.on_should_terminate(move |_reply, _| asked_cb.set(true));
        app.quit();
        assert_eq!(
            app.dispatch_should_terminate().answer(),
            TerminateAnswer::Allowed
        );
        assert!(!asked.get());
    }

    #[test]
    fn globals_entities_observers_and_associated_notify() {
        let ran = Rc::new(Cell::new(false));
        let ran_clone = Rc::clone(&ran);

        Application::headless().run(move |cx| {
            ran_clone.set(true);

            // Globals lifecycle.
            assert!(!cx.has_global::<TestGlobal>());
            cx.default_global::<TestGlobal>().clicks += 1;
            assert_eq!(cx.global::<TestGlobal>().clicks, 1);
            let global_notified = Rc::new(Cell::new(0_usize));
            let gn = Rc::clone(&global_notified);
            let _gsub = cx.observe_global::<TestGlobal>(move |_| gn.set(gn.get() + 1));
            cx.flush_effects(); // activate deferred global observer
            cx.update_global::<TestGlobal, _>(|g, _| g.clicks += 5);
            cx.flush_effects();
            assert_eq!(cx.global::<TestGlobal>().clicks, 6);
            assert_eq!(global_notified.get(), 1);
            assert_eq!(
                cx.remove_global::<TestGlobal>(),
                Some(TestGlobal { clicks: 6 })
            );
            assert!(!cx.has_global::<TestGlobal>());

            // Entities, associated App::notify(cx, id), events, and ViewContext alias.
            let entity = cx.new(|cx: &mut ViewContext<Counter>| Counter {
                count: 1,
                focus: cx.focus_handle(),
            });
            let observed = Rc::new(Cell::new(0_i32));
            let obs_clone = Rc::clone(&observed);
            let _osub = cx.observe(&entity, move |e, app| {
                obs_clone.set(e.read(app).count);
            });

            let emitted = Rc::new(Cell::new(0_i32));
            let em_clone = Rc::clone(&emitted);
            let _esub = cx.subscribe(&entity, move |_, ev: &CounterChanged, _| {
                em_clone.set(ev.0);
            });

            let id = entity.entity_id();
            entity.update(cx, |state, cx| {
                state.count = 42;
                cx.emit(CounterChanged(42));
                App::notify(cx, id);
            });
            cx.flush_effects();
            assert_eq!(observed.get(), 42);
            assert_eq!(emitted.get(), 42);
        });

        assert!(ran.get());
    }

    #[test]
    fn window_focus_and_inactive_window_blur_behavior() {
        Application::headless().run(|cx| {
            let handle = cx
                .open_window(Default::default(), |_, cx| {
                    cx.new(|cx| Counter {
                        count: 0,
                        focus: cx.focus_handle(),
                    })
                })
                .unwrap();

            let blurred_hits = Rc::new(Cell::new(0_usize));
            let hits_clone = Rc::clone(&blurred_hits);
            let focus_handle = handle.read_with(cx, |c, _| c.focus.clone()).unwrap();

            handle
                .update(cx, |counter, window, cx| {
                    let fh = counter.focus.clone();
                    let fh_expected = fh.clone();
                    cx.on_focus_out(&fh, window, move |_, out, _, _| {
                        assert_eq!(out.blurred, fh_expected);
                        hits_clone.set(hits_clone.get() + 1);
                    })
                    .detach();

                    window.focus_tree.push_node();
                    window.focus_tree.set_focus_id(fh.focus_id());
                    window.focus_tree.pop_node();
                    window.focus_with_events(&fh, cx);
                    assert!(fh.is_focused(window));
                })
                .unwrap();

            // OS window deactivation arrives at window level and triggers on_focus_out.
            handle
                .into_any()
                .update(cx, |_, window, cx| {
                    window.set_window_active(false, cx);
                    assert!(!focus_handle.is_focused(window));
                })
                .unwrap();

            assert_eq!(blurred_hits.get(), 1);
        });
    }

    #[test]
    fn context_weak_entity_spawn_listener_during_cx_new_and_window_focused_handle() {
        let platform: Rc<dyn Platform> = Rc::new(HeadlessPlatform::new());
        let app_cell = App::new_for_test(Rc::clone(&platform));

        type ClickListener = Box<dyn Fn(&(), &mut Window, &mut App)>;
        struct SelfWiringView {
            count: i32,
            focus: FocusHandle,
            weak_id_during_new: EntityId,
            on_click: ClickListener,
        }
        impl Render for SelfWiringView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl crate::element::IntoElement {
                crate::element::Empty
            }
        }

        let spawned_ran = Rc::new(Cell::new(false));
        let spawned_ran_cb = Rc::clone(&spawned_ran);

        let (view, win_handle) = {
            let mut cx = app_cell.borrow_mut();
            let view = cx.new(|cx: &mut Context<SelfWiringView>| {
                let weak_id_during_new = cx.weak_entity().entity_id();
                assert!(weak_id_during_new.is_valid());
                assert_eq!(weak_id_during_new, cx.entity_id());

                let flag = Rc::clone(&spawned_ran_cb);
                cx.spawn(async move |this, cx| {
                    let updated = this.update(cx, |view, _| {
                        view.count += 10;
                        flag.set(true);
                    });
                    assert!(updated.is_ok());
                })
                .detach();

                let on_click = Box::new(cx.listener(|view, _: &(), _, cx| {
                    view.count += 5;
                    cx.notify();
                }));

                SelfWiringView {
                    count: 1,
                    focus: cx.focus_handle(),
                    weak_id_during_new,
                    on_click,
                }
            });

            let win_handle = cx
                .open_window(Default::default(), |_, cx| {
                    cx.new(|cx| Counter {
                        count: 0,
                        focus: cx.focus_handle(),
                    })
                })
                .unwrap();
            (view, win_handle)
        };

        // Drain foreground executor while `app_cell` is unborrowed so `cx.spawn` can borrow `App`.
        platform.run(Box::new(|| {}));

        let mut cx = app_cell.borrow_mut();
        assert!(spawned_ran.get());
        assert_eq!(view.read(&cx).weak_id_during_new, view.entity_id());
        assert_eq!(view.read(&cx).count, 11);

        // Invoke the listener captured during cx.new inside a window update.
        let listener = view.update(&mut *cx, |v, _| {
            std::mem::replace(&mut v.on_click, Box::new(|_, _, _| {}))
        });
        win_handle
            .into_any()
            .update(&mut *cx, |_, window, cx| {
                listener(&(), window, cx);
                // Test Window::focused returning Option<FocusHandle>.
                assert!(window.focused(cx).is_none());
                let fh = view.read(cx).focus.clone();
                window.focus(&fh);
                let focused: Option<FocusHandle> = window.focused(cx);
                assert_eq!(
                    focused.as_ref().map(FocusHandle::focus_id),
                    Some(fh.focus_id())
                );

                // FocusId::contains_focused and within_focused work via window.focused(cx).
                window.focus_tree.push_node();
                window.focus_tree.set_focus_id(fh.focus_id());
                window.focus_tree.pop_node();
                assert!(fh.contains_focused(window, cx));
                assert!(fh.within_focused(window, cx));

                window.disable_focus();
                assert!(window.focused(cx).is_none());
            })
            .unwrap();

        assert_eq!(view.read(&cx).count, 16);
    }

    #[test]
    fn shutdown_retires_completed_on_app_quit_futures_without_repoll() {
        let platform = Rc::new(HeadlessPlatform::new());
        let app_cell = App::new_for_test(platform);

        let immediate_polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let immediate_done = Arc::new(AtomicBool::new(false));
        let delayed_done = Arc::new(AtomicBool::new(false));

        {
            let mut app = app_cell.borrow_mut();

            // Observer 1: async block that panics if polled after Ready(()), plus poll counter.
            let polls = Arc::clone(&immediate_polls);
            let done1 = Arc::clone(&immediate_done);
            app.on_app_quit(move |_| {
                let polls = Arc::clone(&polls);
                let done1 = Arc::clone(&done1);
                async move {
                    polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    done1.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            })
            .detach();

            // Observer 2: yields via a short background timer before completing.
            let done2 = Arc::clone(&delayed_done);
            app.on_app_quit(move |cx| {
                let timer = cx
                    .background_executor()
                    .timer(std::time::Duration::from_millis(5));
                let done2 = Arc::clone(&done2);
                async move {
                    timer.await;
                    done2.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            })
            .detach();

            app.shutdown();
        }

        assert_eq!(immediate_polls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(immediate_done.load(std::sync::atomic::Ordering::SeqCst));
        assert!(delayed_done.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn async_window_context_new_window_entity_notifies_observe_new() {
        let platform = Rc::new(HeadlessPlatform::new());
        let app_cell = App::new_for_test(platform);
        let created_ids: Rc<RefCell<Vec<EntityId>>> = Rc::new(RefCell::new(Vec::new()));
        let created_cb = Rc::clone(&created_ids);

        let mut app = app_cell.borrow_mut();
        app.observe_new::<Counter>(move |_counter, cx| {
            created_cb.borrow_mut().push(cx.entity_id());
        })
        .detach();

        let win = app
            .open_window(Default::default(), |_, cx| {
                cx.new(|cx| Counter {
                    count: 1,
                    focus: cx.focus_handle(),
                })
            })
            .unwrap();
        app.flush_effects();
        assert_eq!(created_ids.borrow().len(), 1);

        let mut async_win = win
            .into_any()
            .update(&mut *app, |_, window, cx| window.to_async(cx))
            .unwrap();
        drop(app);

        let created_async = async_win
            .new_window_entity(|_, cx| Counter {
                count: 2,
                focus: cx.focus_handle(),
            })
            .unwrap();

        let mut app = app_cell.borrow_mut();
        app.flush_effects();
        assert_eq!(created_ids.borrow().len(), 2);
        assert_eq!(created_ids.borrow()[1], created_async.entity_id());
    }

    #[test]
    fn nested_focus_and_window_observer_reentrancy_delivers_all_events() {
        Application::headless().run(|cx| {
            let win = cx
                .open_window(Default::default(), |_, cx| {
                    cx.new(|cx| Counter {
                        count: 0,
                        focus: cx.focus_handle(),
                    })
                })
                .unwrap();

            let fh1 = cx.focus_handle();
            let fh2 = cx.focus_handle();
            let fh3 = cx.focus_handle();

            let events: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
            let bounds_hits = Rc::new(Cell::new(0_usize));
            let activation_hits = Rc::new(Cell::new(0_usize));
            let appearance_hits = Rc::new(Cell::new(0_usize));

            let e1 = cx.new(|cx| Counter {
                count: 0,
                focus: cx.focus_handle(),
            });
            let e2 = cx.new(|cx| Counter {
                count: 0,
                focus: cx.focus_handle(),
            });
            let e3 = cx.new(|cx| Counter {
                count: 0,
                focus: cx.focus_handle(),
            });
            let e_win = cx.new(|cx| Counter {
                count: 0,
                focus: cx.focus_handle(),
            });

            win.into_any()
                .update(cx, |_, window, cx| {
                    for fh in [&fh1, &fh2, &fh3] {
                        window.focus_tree.push_node();
                        window.focus_tree.set_focus_id(fh.focus_id());
                        window.focus_tree.pop_node();
                    }

                    e1.update(cx, |_, cx| {
                        let ev1 = Rc::clone(&events);
                        let fh3_redirect = fh3.clone();
                        cx.on_focus_out(&fh1, window, move |_, _, window, cx| {
                            ev1.borrow_mut().push("fh1_out");
                            window.focus_with_events(&fh3_redirect, cx);
                        })
                        .detach();
                    });

                    e2.update(cx, |_, cx| {
                        let ev2_in = Rc::clone(&events);
                        cx.on_focus_in(&fh2, window, move |_, window, cx| {
                            let _ = (window, cx);
                            ev2_in.borrow_mut().push("fh2_in");
                        })
                        .detach();

                        let ev2_out = Rc::clone(&events);
                        cx.on_focus_out(&fh2, window, move |_, _, window, cx| {
                            let _ = (window, cx);
                            ev2_out.borrow_mut().push("fh2_out");
                        })
                        .detach();
                    });

                    e3.update(cx, |_, cx| {
                        let ev3_in = Rc::clone(&events);
                        cx.on_focus_in(&fh3, window, move |_, window, cx| {
                            let _ = (window, cx);
                            ev3_in.borrow_mut().push("fh3_in");
                        })
                        .detach();
                    });

                    e_win.update(cx, |_, cx| {
                        let bh = Rc::clone(&bounds_hits);
                        cx.observe_window_bounds(window, move |_, window, cx| {
                            let hit = bh.get() + 1;
                            bh.set(hit);
                            if hit == 1 {
                                window.set_viewport_and_scale(
                                    Size::new(px(900.0), px(700.0)),
                                    2.0,
                                    cx,
                                );
                            }
                        })
                        .detach();

                        let ah = Rc::clone(&activation_hits);
                        cx.observe_window_activation(window, move |_, window, cx| {
                            let hit = ah.get() + 1;
                            ah.set(hit);
                            if hit == 1 {
                                window.set_window_active(true, cx);
                            }
                        })
                        .detach();

                        let aph = Rc::clone(&appearance_hits);
                        cx.observe_window_appearance(window, move |_, window, cx| {
                            let hit = aph.get() + 1;
                            aph.set(hit);
                            if hit == 1 {
                                window.set_appearance(WindowAppearance::VibrantDark, cx);
                            }
                        })
                        .detach();
                    });

                    window.focus_with_events(&fh1, cx);
                    window.focus_with_events(&fh2, cx);

                    assert_eq!(
                        window.focused(cx).as_ref().map(FocusHandle::focus_id),
                        Some(fh3.focus_id())
                    );
                    assert_eq!(
                        &*events.borrow(),
                        &["fh1_out", "fh2_in", "fh2_out", "fh3_in"]
                    );

                    window.set_viewport_and_scale(Size::new(px(800.0), px(600.0)), 2.0, cx);
                    assert_eq!(bounds_hits.get(), 2);

                    window.set_window_active(false, cx);
                    assert_eq!(activation_hits.get(), 2);

                    window.set_appearance(WindowAppearance::Dark, cx);
                    assert_eq!(appearance_hits.get(), 2);
                })
                .unwrap();
        });
    }

    #[test]
    fn focus_contains_and_within_focused_respect_window_active() {
        Application::headless().run(|cx| {
            let win = cx
                .open_window(Default::default(), |_, cx| {
                    cx.new(|cx| Counter {
                        count: 0,
                        focus: cx.focus_handle(),
                    })
                })
                .unwrap();

            let parent = cx.focus_handle();
            let child = cx.focus_handle();
            let grandchild = cx.focus_handle();

            win.into_any()
                .update(cx, |_, window, cx| {
                    window.focus_tree.push_node();
                    window.focus_tree.set_focus_id(parent.focus_id());
                    window.focus_tree.push_node();
                    window.focus_tree.set_focus_id(child.focus_id());
                    window.focus_tree.push_node();
                    window.focus_tree.set_focus_id(grandchild.focus_id());
                    window.focus_tree.pop_node();
                    window.focus_tree.pop_node();
                    window.focus_tree.pop_node();

                    window.focus(&child);
                    assert!(window.is_window_active());
                    assert!(child.is_focused(window));
                    assert!(parent.contains_focused(window, cx));
                    assert!(child.contains_focused(window, cx));
                    assert!(child.within_focused(window, cx));
                    assert!(grandchild.within_focused(window, cx));
                    assert!(!parent.within_focused(window, cx));

                    window.set_window_active(false, cx);
                    assert!(!window.is_window_active());
                    // Window::focused(cx) preserves logical focus while inactive.
                    assert_eq!(
                        window.focused(cx).as_ref().map(FocusHandle::focus_id),
                        Some(child.focus_id())
                    );
                    assert!(!child.is_focused(window));
                    assert!(!parent.contains_focused(window, cx));
                    assert!(!child.contains_focused(window, cx));
                    assert!(!child.within_focused(window, cx));
                    assert!(!grandchild.within_focused(window, cx));
                })
                .unwrap();
        });
    }

    #[test]
    fn flush_effects_and_focus_listeners_recover_after_caught_panic() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let platform = Rc::new(HeadlessPlatform::new());
        let app_cell = App::new_for_test(platform);

        let e1 = {
            let mut app = app_cell.borrow_mut();
            app.new(|cx| Counter {
                count: 0,
                focus: cx.focus_handle(),
            })
        };
        let e2 = {
            let mut app = app_cell.borrow_mut();
            app.new(|cx| Counter {
                count: 0,
                focus: cx.focus_handle(),
            })
        };

        let panic_once = Rc::new(Cell::new(true));
        let survivor_hits = Rc::new(Cell::new(0_usize));
        let sub1 = {
            let mut app = app_cell.borrow_mut();
            let panic_flag = Rc::clone(&panic_once);
            let s1 = app.observe(&e1, move |_, _| {
                if panic_flag.replace(false) {
                    panic!("intentional observer panic");
                }
            });
            let hits = Rc::clone(&survivor_hits);
            app.observe(&e2, move |_, _| {
                hits.set(hits.get() + 1);
            })
            .detach();
            s1
        };

        // Caught panic inside `flush_effects` must reset `flushing_effects` and preserve `observers`.
        let res = catch_unwind(AssertUnwindSafe(|| {
            let mut app = app_cell.borrow_mut();
            let id1 = e1.entity_id();
            app.notify(id1);
            app.flush_effects();
        }));
        assert!(res.is_err());
        drop(sub1);

        {
            let mut app = app_cell.borrow_mut();
            let id1 = e1.entity_id();
            let id2 = e2.entity_id();
            app.notify(id1);
            app.notify(id2);
            app.flush_effects();
        }
        assert_eq!(survivor_hits.get(), 1);

        // Now verify `Window::focus_listeners` recovers after caught panics in `on_focus_in` & `on_focus_out`.
        let mut app = app_cell.borrow_mut();
        let win = app
            .open_window(Default::default(), |_, cx| {
                cx.new(|cx| Counter {
                    count: 0,
                    focus: cx.focus_handle(),
                })
            })
            .unwrap();

        let fh1 = app.focus_handle();
        let fh2 = app.focus_handle();
        let fh3 = app.focus_handle();
        let focus_events: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));

        win.into_any()
            .update(&mut *app, |_, window, cx| {
                for fh in [&fh1, &fh2, &fh3] {
                    window.focus_tree.push_node();
                    window.focus_tree.set_focus_id(fh.focus_id());
                    window.focus_tree.pop_node();
                }

                let panic_in = Rc::new(Cell::new(true));
                let panic_out = Rc::new(Cell::new(true));
                e1.update(cx, |_, cx| {
                    let p_in = Rc::clone(&panic_in);
                    cx.on_focus_in(&fh1, window, move |_, _, _| {
                        if p_in.replace(false) {
                            panic!("intentional focus_in panic");
                        }
                    })
                    .detach();

                    let p_out = Rc::clone(&panic_out);
                    cx.on_focus_out(&fh1, window, move |_, _, _, _| {
                        if p_out.replace(false) {
                            panic!("intentional focus_out panic");
                        }
                    })
                    .detach();
                });

                e2.update(cx, |_, cx| {
                    let ev2_in = Rc::clone(&focus_events);
                    cx.on_focus_in(&fh2, window, move |_, _, _| {
                        ev2_in.borrow_mut().push("fh2_in");
                    })
                    .detach();
                    let ev2_out = Rc::clone(&focus_events);
                    cx.on_focus_out(&fh2, window, move |_, _, _, _| {
                        ev2_out.borrow_mut().push("fh2_out");
                    })
                    .detach();
                    let ev3_in = Rc::clone(&focus_events);
                    cx.on_focus_in(&fh3, window, move |_, _, _| {
                        ev3_in.borrow_mut().push("fh3_in");
                    })
                    .detach();
                });

                assert!(
                    catch_unwind(AssertUnwindSafe(|| {
                        window.focus_with_events(&fh1, cx);
                    }))
                    .is_err()
                );
                assert!(
                    catch_unwind(AssertUnwindSafe(|| {
                        window.focus_with_events(&fh2, cx);
                    }))
                    .is_err()
                );

                // Subsequent focus transitions still deliver to surviving focus listeners.
                window.focus_with_events(&fh2, cx);
                window.focus_with_events(&fh3, cx);
                assert_eq!(&*focus_events.borrow(), &["fh2_out", "fh3_in"]);
            })
            .unwrap();
    }

    #[test]
    fn on_app_quit_and_observe_release_sibling_drop_skips_dropped_callback() {
        // 1. `on_app_quit` sibling drop during `App::shutdown`.
        {
            let platform = Rc::new(HeadlessPlatform::new());
            let app_cell = App::new_for_test(platform);
            let q1_ran = Rc::new(Cell::new(false));
            let q2_ran = Rc::new(Cell::new(false));
            let q2_sub: Rc<RefCell<Option<Subscription>>> = Rc::new(RefCell::new(None));

            let mut app = app_cell.borrow_mut();
            let q1_flag = Rc::clone(&q1_ran);
            let q2_sub_cb = Rc::clone(&q2_sub);
            app.on_app_quit(move |_| {
                q1_flag.set(true);
                let _ = q2_sub_cb.borrow_mut().take();
                std::future::ready(())
            })
            .detach();

            let q2_flag = Rc::clone(&q2_ran);
            *q2_sub.borrow_mut() = Some(app.on_app_quit(move |_| {
                q2_flag.set(true);
                std::future::ready(())
            }));

            app.shutdown();
            assert!(q1_ran.get());
            assert!(
                !q2_ran.get(),
                "dropped sibling on_app_quit must not run during shutdown"
            );
        }

        // 2. `observe_release` sibling drop during `App::release_dropped_entities`.
        {
            let platform = Rc::new(HeadlessPlatform::new());
            let app_cell = App::new_for_test(platform);
            let r1_ran = Rc::new(Cell::new(false));
            let r2_ran = Rc::new(Cell::new(false));
            let r2_sub: Rc<RefCell<Option<Subscription>>> = Rc::new(RefCell::new(None));

            let mut app = app_cell.borrow_mut();
            let entity = app.new(|cx| Counter {
                count: 1,
                focus: cx.focus_handle(),
            });

            let r1_flag = Rc::clone(&r1_ran);
            let r2_sub_cb = Rc::clone(&r2_sub);
            app.observe_release(&entity, move |_, _| {
                r1_flag.set(true);
                let _ = r2_sub_cb.borrow_mut().take();
            })
            .detach();

            let r2_flag = Rc::clone(&r2_ran);
            *r2_sub.borrow_mut() = Some(app.observe_release(&entity, move |_, _| {
                r2_flag.set(true);
            }));

            drop(entity);
            app.flush_effects();
            assert!(r1_ran.get());
            assert!(
                !r2_ran.get(),
                "dropped sibling observe_release must not run during entity release"
            );
        }
    }

    #[test]
    fn update_window_recovers_slot_and_transient_state_after_caught_panic() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let platform = Rc::new(HeadlessPlatform::new());
        let app_cell = App::new_for_test(platform);
        let handle = {
            let mut app = app_cell.borrow_mut();
            app.open_window(Default::default(), |_, cx| {
                cx.new(|cx| Counter {
                    count: 0,
                    focus: cx.focus_handle(),
                })
            })
            .unwrap()
        };

        // Case 1: panic inside `update_window` must restore `Box<Window>` and reset transient
        // draw stacks before resuming unwind, so subsequent `update_window` returns `Ok(())`
        // rather than `Err(Error::WindowAlreadyBorrowed)`.
        let panic_res = catch_unwind(AssertUnwindSafe(|| {
            let mut app = app_cell.borrow_mut();
            app.update_window(handle.into_any(), |_, window, _| {
                window.with_element_offset(point(px(12.0), px(24.0)), |window| {
                    window.with_element_opacity(Some(0.25), |_| {
                        panic!("simulated panic inside update_window");
                    });
                });
            })
        }));
        assert!(panic_res.is_err());

        {
            let mut app = app_cell.borrow_mut();
            let update_res = app.update_window(handle.into_any(), |_, window, _| {
                assert_eq!(window.element_offset(), Point::default());
                assert!((window.element_opacity() - 1.0).abs() < f32::EPSILON);
            });
            assert!(
                update_res.is_ok(),
                "update_window must recover slot after caught panic, got {update_res:?}"
            );
        }

        // Case 2: if `remove_window()` was called before panicking, the window is cleanly removed
        // and subsequent `update_window` returns `Err(Error::WindowNotFound)`.
        let remove_panic_res = catch_unwind(AssertUnwindSafe(|| {
            let mut app = app_cell.borrow_mut();
            app.update_window(handle.into_any(), |_, window, _| {
                window.remove_window();
                panic!("simulated panic after remove_window");
            })
        }));
        assert!(remove_panic_res.is_err());

        let mut app = app_cell.borrow_mut();
        let after_remove = app.update_window(handle.into_any(), |_, _, _| {});
        assert!(
            matches!(after_remove, Err(Error::WindowNotFound)),
            "expected WindowNotFound after remove_window + panic, got {after_remove:?}"
        );
    }

    #[test]
    fn on_should_terminate_and_dispatch_recover_callback_and_in_flight_after_panic() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let platform = Rc::new(HeadlessPlatform::new());
        let platform_dyn: Rc<dyn Platform> = Rc::clone(&platform) as Rc<dyn Platform>;
        let app_cell = App::new_for_test(platform_dyn);
        let calls = Rc::new(Cell::new(0_usize));
        let held_stale: Rc<RefCell<Option<TerminateReply>>> = Rc::new(RefCell::new(None));

        {
            let app = app_cell.borrow_mut();
            let calls_cb = Rc::clone(&calls);
            let held_cb = Rc::clone(&held_stale);
            app.on_should_terminate(move |reply, _| {
                let n = calls_cb.get() + 1;
                calls_cb.set(n);
                match n {
                    // Panic while dropping reply during unwind.
                    1 => panic!("should_terminate panic 1"),
                    // Panic after moving reply out so it does not drop during unwind.
                    2 => {
                        *held_cb.borrow_mut() = Some(reply);
                        panic!("should_terminate panic 2 (reply escaped)");
                    }
                    3 | 4 => reply.cancel(),
                    _ => reply.allow(),
                }
            });
        }

        // 1 & 2: test `dispatch_should_terminate` panic recovery.
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                let mut app = app_cell.borrow_mut();
                let _ = app.dispatch_should_terminate();
            }))
            .is_err()
        );
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                let mut app = app_cell.borrow_mut();
                let _ = app.dispatch_should_terminate();
            }))
            .is_err()
        );
        // Dropping the escaped stale reply later must not break subsequent calls.
        drop(held_stale.borrow_mut().take());

        {
            let mut app = app_cell.borrow_mut();
            let req3 = app.dispatch_should_terminate();
            assert_eq!(req3.answer(), TerminateAnswer::Cancelled);
        }
        assert_eq!(calls.get(), 3);

        // 3: test `App::on_should_terminate`'s platform closure under panic + recovery.
        {
            let app = app_cell.borrow_mut();
            let calls_cb = Rc::clone(&calls);
            let held_cb = Rc::clone(&held_stale);
            app.on_should_terminate(move |reply, _| {
                let n = calls_cb.get() + 1;
                calls_cb.set(n);
                if n == 4 {
                    *held_cb.borrow_mut() = Some(reply);
                    panic!("platform should_terminate panic");
                }
                reply.cancel();
            });
        }
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                let _ = platform.trigger_should_terminate();
            }))
            .is_err()
        );
        drop(held_stale.borrow_mut().take());
        assert_eq!(
            platform.trigger_should_terminate(),
            TerminateAnswer::Cancelled
        );
        assert_eq!(calls.get(), 5);
    }

    #[test]
    fn update_entity_and_try_update_entity_recover_lease_after_caught_panic() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let platform = Rc::new(HeadlessPlatform::new());
        let app_cell = App::new_for_test(platform);
        let notify_hits = Rc::new(Cell::new(0_usize));

        let (outer, inner) = {
            let mut app = app_cell.borrow_mut();
            let outer = app.new(|cx| Counter {
                count: 0,
                focus: cx.focus_handle(),
            });
            let inner = app.new(|cx| Counter {
                count: 0,
                focus: cx.focus_handle(),
            });
            let hits_cb = Rc::clone(&notify_hits);
            app.observe(&inner, move |_, _| {
                hits_cb.set(hits_cb.get() + 1);
            })
            .detach();
            (outer, inner)
        };

        // 1. Nested `try_update` panic inside `update` restores both leases and keeps pending notify.
        let res_try = catch_unwind(AssertUnwindSafe(|| {
            let mut app = app_cell.borrow_mut();
            outer.update(&mut *app, |_, cx| {
                let _res = inner.try_update(cx, |inner, cx| {
                    inner.count += 1;
                    cx.notify();
                    panic!("intentional try_update panic");
                });
            });
        }));
        assert!(res_try.is_err());

        {
            let mut app = app_cell.borrow_mut();
            let outer_res = outer.try_update(&mut app, |o, _| o.count);
            assert_eq!(outer_res.ok(), Some(0));
            let inner_res = inner.try_update(&mut app, |i, _| i.count);
            assert_eq!(inner_res.ok(), Some(1));
            app.flush_effects();
        }
        assert_eq!(notify_hits.get(), 1);

        // 2. Nested `update` panic inside `update` restores both leases and keeps pending notify.
        let res_upd = catch_unwind(AssertUnwindSafe(|| {
            let mut app = app_cell.borrow_mut();
            outer.update(&mut *app, |_, cx| {
                inner.update(cx, |inner, cx| {
                    inner.count += 10;
                    cx.notify();
                    panic!("intentional update panic");
                });
            });
        }));
        assert!(res_upd.is_err());

        {
            let mut app = app_cell.borrow_mut();
            assert_eq!(outer.try_update(&mut app, |o, _| o.count).ok(), Some(0));
            assert_eq!(inner.try_update(&mut app, |i, _| i.count).ok(), Some(11));
            app.flush_effects();
        }
        assert_eq!(notify_hits.get(), 2);

        // 3. Re-entrant try_update failure followed by panic still restores outer lease.
        let inner_clone = inner.clone();
        let res_reentrant = catch_unwind(AssertUnwindSafe(|| {
            let mut app = app_cell.borrow_mut();
            inner.update(&mut *app, |_, cx| {
                assert!(matches!(
                    inner_clone.try_update(cx, |_, _| {}),
                    Err(Error::EntityAlreadyBorrowed)
                ));
                panic!("panic after re-entrant borrow attempt");
            });
        }));
        assert!(res_reentrant.is_err());

        let mut app = app_cell.borrow_mut();
        assert_eq!(inner.try_update(&mut app, |i, _| i.count).ok(), Some(11));
    }

    #[test]
    fn update_global_recovers_global_after_caught_panic() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        #[derive(Default, Debug, PartialEq)]
        struct SecondGlobal(usize);
        impl Global for SecondGlobal {}

        let platform = Rc::new(HeadlessPlatform::new());
        let app_cell = App::new_for_test(platform);
        let global_notifies = Rc::new(Cell::new(0_usize));

        {
            let mut app = app_cell.borrow_mut();
            app.set_global(TestGlobal { clicks: 5 });
            let notifies_cb = Rc::clone(&global_notifies);
            app.observe_global::<TestGlobal>(move |_| {
                notifies_cb.set(notifies_cb.get() + 1);
            })
            .detach();
            app.flush_effects();
        }
        assert_eq!(global_notifies.get(), 0);

        let res = catch_unwind(AssertUnwindSafe(|| {
            let mut app = app_cell.borrow_mut();
            app.update_global::<TestGlobal, ()>(|g, cx| {
                g.clicks = 42;
                cx.update_default_global::<SecondGlobal, ()>(|s, _| {
                    s.0 = 7;
                    panic!("intentional nested global panic");
                });
            });
        }));
        assert!(res.is_err());

        {
            let mut app = app_cell.borrow_mut();
            assert!(app.has_global::<TestGlobal>());
            assert!(app.has_global::<SecondGlobal>());
            assert_eq!(app.global::<TestGlobal>().clicks, 42);
            assert_eq!(app.global::<SecondGlobal>().0, 7);

            // Panicking update_global must not enqueue a spurious global notify.
            app.flush_effects();
            assert_eq!(global_notifies.get(), 0);

            let updated = app.update_global::<TestGlobal, usize>(|g, _| {
                g.clicks += 1;
                g.clicks
            });
            assert_eq!(updated, 43);
            app.flush_effects();
        }
        assert_eq!(global_notifies.get(), 1);
    }

    #[test]
    fn render_panic_recovers_entity_lease_window_and_accessed_entities() {
        use crate::element::IntoElement;
        use std::panic::{AssertUnwindSafe, catch_unwind};

        struct AuxModel {
            value: i32,
        }

        struct ChildPanicView {
            aux: Entity<AuxModel>,
            panic_next: bool,
            renders: usize,
        }

        impl Render for ChildPanicView {
            fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                self.renders += 1;
                let _ = self.aux.read(cx).value;
                if self.panic_next {
                    self.panic_next = false;
                    panic!("intentional child render panic");
                }
                crate::element::Empty
            }
        }

        struct RootPanicView {
            aux: Entity<AuxModel>,
            child_cached: AnyView,
            panic_next: bool,
            renders: usize,
        }

        impl Render for RootPanicView {
            fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                self.renders += 1;
                let _ = self.aux.read(cx).value;
                if self.panic_next {
                    self.panic_next = false;
                    panic!("intentional root render panic");
                }
                self.child_cached.clone()
            }
        }

        let platform = Rc::new(HeadlessPlatform::new());
        let app_cell = App::new_for_test(platform);

        let (aux, child, root, win) = {
            let mut app = app_cell.borrow_mut();
            let aux = app.new(|_| AuxModel { value: 9 });
            let aux_child = aux.clone();
            let child = app.new(move |_| ChildPanicView {
                aux: aux_child,
                panic_next: true,
                renders: 0,
            });
            let child_cached = AnyView::from(child.clone()).cached(Default::default());
            let aux_root = aux.clone();
            let root_holder: Rc<RefCell<Option<Entity<RootPanicView>>>> =
                Rc::new(RefCell::new(None));
            let holder_cb = Rc::clone(&root_holder);
            let win = app
                .open_window(Default::default(), move |_, cx| {
                    let root = cx.new(move |_| RootPanicView {
                        aux: aux_root,
                        child_cached,
                        panic_next: false,
                        renders: 0,
                    });
                    *holder_cb.borrow_mut() = Some(root.clone());
                    root
                })
                .expect("open window");
            let root = root_holder.borrow_mut().take().expect("root view");
            (aux, child, root, win)
        };

        // 1. Panic inside cached child Render::render during window.draw.
        let child_draw_res = catch_unwind(AssertUnwindSafe(|| {
            let mut app = app_cell.borrow_mut();
            let _res = app.update_window(win.into_any(), |_, window, cx| {
                window.draw(cx);
            });
        }));
        assert!(child_draw_res.is_err());

        {
            let mut app = app_cell.borrow_mut();
            assert_eq!(
                win.into_any().update(&mut *app, |_, _, _| 7_i32).ok(),
                Some(7)
            );
            assert_eq!(child.try_update(&mut app, |c, _| c.renders).ok(), Some(1));
            assert_eq!(root.try_update(&mut app, |r, _| r.renders).ok(), Some(1));
            assert_eq!(aux.read(&app).value, 9);

            let ((), leftover) = app.detect_accessed_entities(|_| {});
            assert!(
                leftover.is_empty(),
                "aborted render must not pollute accessed_entities: {leftover:?}"
            );

            // Subsequent draw succeeds cleanly.
            app.update_window(win.into_any(), |_, window, cx| {
                window.draw(cx);
            })
            .expect("second draw after child render panic");
            assert_eq!(child.read(&app).renders, 2);
            assert_eq!(root.read(&app).renders, 2);

            // 2. Arm root render panic and verify recovery as well.
            root.update(&mut *app, |r, _| r.panic_next = true);
        }

        let root_draw_res = catch_unwind(AssertUnwindSafe(|| {
            let mut app = app_cell.borrow_mut();
            let _res = app.update_window(win.into_any(), |_, window, cx| {
                window.draw(cx);
            });
        }));
        assert!(root_draw_res.is_err());

        let mut app = app_cell.borrow_mut();
        assert_eq!(root.try_update(&mut app, |r, _| r.renders).ok(), Some(3));
        assert_eq!(child.try_update(&mut app, |c, _| c.renders).ok(), Some(2));
        let ((), leftover_after_root) = app.detect_accessed_entities(|_| {});
        assert!(leftover_after_root.is_empty());
        app.update_window(win.into_any(), |_, window, cx| {
            window.draw(cx);
        })
        .expect("draw after root render panic");
    }
}
