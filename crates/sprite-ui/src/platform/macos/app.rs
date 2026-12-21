//! `MacPlatform`, `MacDisplay`, `NSApplicationDelegate`, `NSPasteboard`, and `CursorStyle`.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use core_graphics::display::CGDisplay;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{ClassType, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameDarkAqua, NSAppearanceNameVibrantDark,
    NSAppearanceNameVibrantLight, NSApplication, NSApplicationActivationPolicy,
    NSApplicationDelegate, NSApplicationTerminateReply, NSCursor, NSCursorFrameResizeDirections,
    NSCursorFrameResizePosition, NSEvent, NSEventModifierFlags, NSEventType,
    NSHorizontalDirections, NSPasteboard, NSPasteboardTypeString, NSPasteboardWriting, NSScreen,
    NSVerticalDirections, NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSNotification, NSNumber, NSObject, NSObjectProtocol, NSPoint,
    NSString, NSURL, ns_string,
};

use super::text::CoreTextBackend;
use super::window::MacWindow;
use super::{MainRunLoopSource, guard_objc, with_taken_state_slot};
use crate::executor::{BackgroundExecutor, ForegroundExecutor, PlatformDispatcher, ProdDispatcher};
use crate::geometry::{Bounds, Pixels, point, px, size};
use crate::platform::{
    AnyWindowHandle, ClipboardEntry, ClipboardItem, ClipboardString, CursorStyle, DisplayId,
    Platform, PlatformDisplay, PlatformWindow, Result, TerminateReply, TextSystem,
    WindowAppearance, WindowParams,
};

const SPRITE_PASTEBOARD_META_TYPE: &str = "dev.sprite.clipboard.metadata";

/// macOS display descriptor backed by `NSScreen` / `CGDisplay`.
#[derive(Clone, Debug)]
pub struct MacDisplay {
    id: DisplayId,
    bounds: Bounds<Pixels>,
    visible_bounds: Bounds<Pixels>,
}

impl MacDisplay {
    pub(crate) fn from_ns_screen(screen: &NSScreen, primary_height: f64) -> Self {
        let id = DisplayId(display_id_for_screen(screen));
        let frame = screen.frame();
        let visible = screen.visibleFrame();
        let bounds = Bounds::new(
            point(
                px(frame.origin.x as f32),
                px((primary_height - frame.origin.y - frame.size.height) as f32),
            ),
            size(px(frame.size.width as f32), px(frame.size.height as f32)),
        );
        let visible_bounds = Bounds::new(
            point(
                px(visible.origin.x as f32),
                px((primary_height - visible.origin.y - visible.size.height) as f32),
            ),
            size(
                px(visible.size.width as f32),
                px(visible.size.height as f32),
            ),
        );
        Self {
            id,
            bounds,
            visible_bounds,
        }
    }

    pub(crate) fn from_cg_display(display_id: u32, primary_height: f64) -> Self {
        let cg = CGDisplay::new(display_id);
        let rect = cg.bounds();
        let bounds = Bounds::new(
            point(
                px(rect.origin.x as f32),
                px((primary_height - rect.origin.y - rect.size.height) as f32),
            ),
            size(px(rect.size.width as f32), px(rect.size.height as f32)),
        );
        Self {
            id: DisplayId(display_id),
            bounds,
            visible_bounds: bounds,
        }
    }
}

impl PlatformDisplay for MacDisplay {
    fn id(&self) -> DisplayId {
        self.id
    }

    fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }

    fn visible_bounds(&self) -> Bounds<Pixels> {
        self.visible_bounds
    }
}

pub(crate) fn display_id_for_screen(screen: &NSScreen) -> u32 {
    let desc = screen.deviceDescription();
    let key = ns_string!("NSScreenNumber");
    let Some(obj) = desc.objectForKey(key) else {
        return 0;
    };
    obj.downcast_ref::<NSNumber>()
        .map(|num| num.unsignedIntValue())
        .unwrap_or(0)
}

pub(crate) fn primary_screen_height(mtm: MainThreadMarker) -> f64 {
    let screens = NSScreen::screens(mtm);
    if !screens.is_empty() {
        screens.objectAtIndex(0).frame().size.height
    } else {
        CGDisplay::main().bounds().size.height
    }
}

pub(crate) fn appearance_from_ns(appearance: &NSAppearance) -> WindowAppearance {
    let name = appearance.name();
    // SAFETY: `NSAppearanceName*` are AppKit extern static `&NSAppearanceName` references.
    unsafe {
        if &*name == NSAppearanceNameVibrantDark {
            WindowAppearance::VibrantDark
        } else if &*name == NSAppearanceNameDarkAqua {
            WindowAppearance::Dark
        } else if &*name == NSAppearanceNameVibrantLight {
            WindowAppearance::VibrantLight
        } else {
            WindowAppearance::Light
        }
    }
}

pub(crate) fn apply_cursor_style(style: CursorStyle, cursor_hidden: &Cell<bool>) {
    if style == CursorStyle::None {
        if !cursor_hidden.get() {
            NSCursor::hide();
            cursor_hidden.set(true);
        }
        return;
    }

    if cursor_hidden.get() {
        NSCursor::unhide();
        cursor_hidden.set(false);
    }

    let cursor = match style {
        CursorStyle::Arrow => NSCursor::arrowCursor(),
        CursorStyle::IBeam => NSCursor::IBeamCursor(),
        CursorStyle::Crosshair => NSCursor::crosshairCursor(),
        CursorStyle::ClosedHand => NSCursor::closedHandCursor(),
        CursorStyle::OpenHand => NSCursor::openHandCursor(),
        CursorStyle::PointingHand => NSCursor::pointingHandCursor(),
        CursorStyle::ResizeLeft => NSCursor::frameResizeCursorFromPosition_inDirections(
            NSCursorFrameResizePosition::Left,
            NSCursorFrameResizeDirections::All,
        ),
        CursorStyle::ResizeRight => NSCursor::frameResizeCursorFromPosition_inDirections(
            NSCursorFrameResizePosition::Right,
            NSCursorFrameResizeDirections::All,
        ),
        CursorStyle::ResizeLeftRight => {
            NSCursor::columnResizeCursorInDirections(NSHorizontalDirections::All)
        }
        CursorStyle::ResizeUp => NSCursor::frameResizeCursorFromPosition_inDirections(
            NSCursorFrameResizePosition::Top,
            NSCursorFrameResizeDirections::All,
        ),
        CursorStyle::ResizeDown => NSCursor::frameResizeCursorFromPosition_inDirections(
            NSCursorFrameResizePosition::Bottom,
            NSCursorFrameResizeDirections::All,
        ),
        CursorStyle::ResizeUpDown => {
            NSCursor::rowResizeCursorInDirections(NSVerticalDirections::All)
        }
        CursorStyle::ResizeUpLeftDownRight => NSCursor::frameResizeCursorFromPosition_inDirections(
            NSCursorFrameResizePosition::TopLeft,
            NSCursorFrameResizeDirections::All,
        ),
        CursorStyle::ResizeUpRightDownLeft => NSCursor::frameResizeCursorFromPosition_inDirections(
            NSCursorFrameResizePosition::TopRight,
            NSCursorFrameResizeDirections::All,
        ),
        CursorStyle::ResizeColumn => NSCursor::columnResizeCursor(),
        CursorStyle::ResizeRow => NSCursor::rowResizeCursor(),
        CursorStyle::IBeamCursorForVerticalLayout => NSCursor::IBeamCursorForVerticalLayout(),
        CursorStyle::OperationNotAllowed => NSCursor::operationNotAllowedCursor(),
        CursorStyle::DragLink => NSCursor::dragLinkCursor(),
        CursorStyle::DragCopy => NSCursor::dragCopyCursor(),
        CursorStyle::ContextualMenu => NSCursor::contextualMenuCursor(),
        CursorStyle::None => return,
    };
    cursor.set();
}

struct MacPlatformState {
    on_finish_launching: Option<Box<dyn FnOnce()>>,
    on_open_urls: Option<Box<dyn FnMut(Vec<String>)>>,
    on_quit: Option<Box<dyn FnMut()>>,
    on_reopen: Option<Box<dyn FnMut()>>,
    on_should_terminate: Option<Box<dyn FnMut(TerminateReply)>>,
    on_keyboard_layout_change: Option<Box<dyn FnMut()>>,
    active_window: Rc<Cell<Option<AnyWindowHandle>>>,
    cursor_hidden: Rc<Cell<bool>>,
    delegate: Option<Retained<MacAppDelegate>>,
    quit_requested: bool,
    inside_run: bool,
    did_run_quit: bool,
    terminate_reply_outstanding: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminateDecision {
    Now,
    Cancel,
    Later,
}

impl MacPlatformState {
    fn evaluate_should_terminate(
        state_rc: &Rc<RefCell<MacPlatformState>>,
        on_async_reply: impl Fn(bool) + 'static,
    ) -> TerminateDecision {
        let cb = {
            let mut state = state_rc.borrow_mut();
            if state.quit_requested {
                return TerminateDecision::Now;
            }
            if state.terminate_reply_outstanding {
                return TerminateDecision::Cancel;
            }
            match state.on_should_terminate.take() {
                Some(cb) => cb,
                None => return TerminateDecision::Now,
            }
        };

        struct RestoreGuard<'a> {
            state_rc: &'a Rc<RefCell<MacPlatformState>>,
            cb: Option<Box<dyn FnMut(TerminateReply)>>,
            panicked: Rc<Cell<bool>>,
            completed: bool,
        }

        impl Drop for RestoreGuard<'_> {
            fn drop(&mut self) {
                if !self.completed {
                    self.panicked.set(true);
                }
                if let Ok(mut state) = self.state_rc.try_borrow_mut() {
                    if let Some(cb) = self.cb.take()
                        && state.on_should_terminate.is_none()
                    {
                        state.on_should_terminate = Some(cb);
                    }
                    if !self.completed {
                        state.terminate_reply_outstanding = false;
                    }
                }
            }
        }

        let sync_answer = Rc::new(Cell::new(None::<bool>));
        let returned = Rc::new(Cell::new(false));
        let panicked = Rc::new(Cell::new(false));
        let sync_answer_cb = Rc::clone(&sync_answer);
        let returned_cb = Rc::clone(&returned);
        let panicked_cb = Rc::clone(&panicked);
        let state_done = Rc::downgrade(state_rc);

        let reply = TerminateReply::new(move |allow| {
            if panicked_cb.get() {
                return;
            }
            if let Some(st) = state_done.upgrade() {
                st.borrow_mut().terminate_reply_outstanding = false;
            }
            if returned_cb.get() {
                on_async_reply(allow);
            } else {
                sync_answer_cb.set(Some(allow));
            }
        });

        let mut guard = RestoreGuard {
            state_rc,
            cb: Some(cb),
            panicked,
            completed: false,
        };
        if let Some(ref mut cb) = guard.cb {
            cb(reply);
        }
        guard.completed = true;
        drop(guard);

        returned.set(true);
        match sync_answer.get() {
            Some(true) => TerminateDecision::Now,
            Some(false) => TerminateDecision::Cancel,
            None => {
                state_rc.borrow_mut().terminate_reply_outstanding = true;
                TerminateDecision::Later
            }
        }
    }
}

struct MacAppDelegateIvars {
    state: Weak<RefCell<MacPlatformState>>,
    dispatcher: Arc<ProdDispatcher>,
    mtm: MainThreadMarker,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = MacAppDelegateIvars]
    struct MacAppDelegate;

    unsafe impl NSObjectProtocol for MacAppDelegate {}

    unsafe impl NSApplicationDelegate for MacAppDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn application_did_finish_launching(&self, _notification: &NSNotification) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let cb_opt = state_rc.borrow_mut().on_finish_launching.take();
                if let Some(cb) = cb_opt {
                    cb();
                }
                let _drained = self.ivars().dispatcher.drain_main_thread();
            });
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn application_should_terminate(
            &self,
            _sender: &NSApplication,
        ) -> NSApplicationTerminateReply {
            guard_objc(NSApplicationTerminateReply::TerminateNow, || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return NSApplicationTerminateReply::TerminateNow;
                };
                let mtm = self.ivars().mtm;
                match MacPlatformState::evaluate_should_terminate(&state_rc, move |allow| {
                    NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(allow);
                }) {
                    TerminateDecision::Now => NSApplicationTerminateReply::TerminateNow,
                    TerminateDecision::Cancel => NSApplicationTerminateReply::TerminateCancel,
                    TerminateDecision::Later => NSApplicationTerminateReply::TerminateLater,
                }
            })
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn application_will_terminate(&self, _notification: &NSNotification) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let cb_opt = {
                    let mut state = state_rc.borrow_mut();
                    if state.did_run_quit {
                        None
                    } else {
                        state.did_run_quit = true;
                        state.on_quit.take()
                    }
                };
                if let Some(mut cb) = cb_opt {
                    cb();
                }
            });
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn application_should_handle_reopen(
            &self,
            _sender: &NSApplication,
            _has_visible_windows: bool,
        ) -> bool {
            guard_objc(true, || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return true;
                };
                with_taken_state_slot(
                    &state_rc,
                    |s| s.on_reopen.take(),
                    |s, cb| {
                        if s.on_reopen.is_none() {
                            s.on_reopen = Some(cb);
                        }
                    },
                    || (),
                    |cb| cb(),
                );
                true
            })
        }

        #[unsafe(method(application:openURLs:))]
        fn application_open_urls(&self, _application: &NSApplication, urls: &NSArray<NSURL>) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let mut collected = Vec::with_capacity(urls.count());
                for idx in 0..urls.count() {
                    if let Some(s) = urls.objectAtIndex(idx).absoluteString() {
                        collected.push(s.to_string());
                    }
                }
                if collected.is_empty() {
                    return;
                }
                with_taken_state_slot(
                    &state_rc,
                    |s| s.on_open_urls.take(),
                    |s, cb| {
                        if s.on_open_urls.is_none() {
                            s.on_open_urls = Some(cb);
                        }
                    },
                    || (),
                    |cb| cb(collected),
                );
            });
        }
    }
);

impl MacAppDelegate {
    fn new(
        mtm: MainThreadMarker,
        state: Weak<RefCell<MacPlatformState>>,
        dispatcher: Arc<ProdDispatcher>,
    ) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(MacAppDelegateIvars {
            state,
            dispatcher,
            mtm,
        });
        // SAFETY: `NSObject::init` initializes an allocated NSObject subclass.
        unsafe { msg_send![super(this), init] }
    }
}

/// Native macOS [`Platform`] implementation backed by `AppKit`, `Metal`, and `CoreText`.
pub struct MacPlatform {
    dispatcher: Arc<ProdDispatcher>,
    background_executor: BackgroundExecutor,
    foreground_executor: ForegroundExecutor,
    text_system: Arc<TextSystem>,
    _main_source: Option<MainRunLoopSource>,
    state: Rc<RefCell<MacPlatformState>>,
}

impl Default for MacPlatform {
    fn default() -> Self {
        Self::new()
    }
}

impl MacPlatform {
    /// Initializes a new [`MacPlatform`] (safe to construct on non-main threads for text/CLI probes).
    pub fn new() -> Self {
        let dispatcher = Arc::new(ProdDispatcher::new());
        let dispatcher_trait: Arc<dyn PlatformDispatcher> =
            Arc::clone(&dispatcher) as Arc<dyn PlatformDispatcher>;
        let background_executor = BackgroundExecutor::new(Arc::clone(&dispatcher_trait));
        let foreground_executor = ForegroundExecutor::new(dispatcher_trait);
        let text_system = Arc::new(TextSystem::new(Arc::new(CoreTextBackend::new())));

        let main_source = if MainThreadMarker::new().is_some() {
            let disp_for_source = Arc::clone(&dispatcher);
            MainRunLoopSource::new(
                0,
                Arc::new(move || {
                    let _drained = disp_for_source.drain_main_thread();
                }),
            )
        } else {
            None
        };

        if let Some(ref src) = main_source {
            let signal = src.signal_handle();
            dispatcher.set_main_thread_waker(Some(Arc::new(move || {
                signal.signal();
            })));
        }

        Self {
            dispatcher,
            background_executor,
            foreground_executor,
            text_system,
            _main_source: main_source,
            state: Rc::new(RefCell::new(MacPlatformState {
                on_finish_launching: None,
                on_open_urls: None,
                on_quit: None,
                on_reopen: None,
                on_should_terminate: None,
                on_keyboard_layout_change: None,
                active_window: Rc::new(Cell::new(None)),
                cursor_hidden: Rc::new(Cell::new(false)),
                delegate: None,
                quit_requested: false,
                inside_run: false,
                did_run_quit: false,
                terminate_reply_outstanding: false,
            })),
        }
    }
}

impl Platform for MacPlatform {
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
        let Some(mtm) = MainThreadMarker::new() else {
            on_finish_launching();
            let _drained = self.dispatcher.drain_main_thread();
            let on_quit = self.state.borrow_mut().on_quit.take();
            if let Some(mut cb) = on_quit {
                cb();
            }
            return;
        };

        // Ensure `ProdDispatcher`'s main-thread waker signals a `MainRunLoopSource` attached to main CFRunLoop.
        let disp_for_source = Arc::clone(&self.dispatcher);
        let runloop_source = MainRunLoopSource::new(
            0,
            Arc::new(move || {
                let _drained = disp_for_source.drain_main_thread();
            }),
        );
        if let Some(ref src) = runloop_source {
            let signal = src.signal_handle();
            self.dispatcher
                .set_main_thread_waker(Some(Arc::new(move || {
                    signal.signal();
                })));
        }

        let ns_app = NSApplication::sharedApplication(mtm);
        ns_app.setActivationPolicy(NSApplicationActivationPolicy::Regular);

        let delegate = MacAppDelegate::new(
            mtm,
            Rc::downgrade(&self.state),
            Arc::clone(&self.dispatcher),
        );
        {
            let mut state = self.state.borrow_mut();
            state.on_finish_launching = Some(on_finish_launching);
            state.delegate = Some(delegate.clone());
            state.inside_run = true;
            state.quit_requested = false;
            state.did_run_quit = false;
        }
        ns_app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

        ns_app.run();

        self.dispatcher.set_main_thread_waker(None);
        drop(runloop_source);

        ns_app.setDelegate(None);
        let on_quit = {
            let mut state = self.state.borrow_mut();
            state.inside_run = false;
            state.delegate = None;
            if state.did_run_quit {
                None
            } else {
                state.did_run_quit = true;
                state.on_quit.take()
            }
        };
        if let Some(mut cb) = on_quit {
            cb();
        }
    }

    fn quit(&self) {
        let inside_run = {
            let mut state = self.state.borrow_mut();
            state.quit_requested = true;
            state.inside_run
        };
        if inside_run && let Some(mtm) = MainThreadMarker::new() {
            let ns_app = NSApplication::sharedApplication(mtm);
            ns_app.stop(None);
            // Post a synthetic ApplicationDefined event so `[NSApp run]` returns on this pass
            // rather than waiting for the next user event or calling `exit(0)`.
            if let Some(ev) =
                NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                    NSEventType::ApplicationDefined,
                    NSPoint::ZERO,
                    NSEventModifierFlags::empty(),
                    0.0,
                    0,
                    None,
                    0,
                    0,
                    0,
                )
            {
                ns_app.postEvent_atStart(&ev, false);
            }
        }
    }

    fn activate(&self, ignoring_other_apps: bool) {
        if let Some(mtm) = MainThreadMarker::new() {
            let ns_app = NSApplication::sharedApplication(mtm);
            #[allow(deprecated)]
            ns_app.activateIgnoringOtherApps(ignoring_other_apps);
        }
    }

    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        if let Some(mtm) = MainThreadMarker::new() {
            let screens = NSScreen::screens(mtm);
            let count = screens.count();
            if count > 0 {
                let primary_height = screens.objectAtIndex(0).frame().size.height;
                let mut out: Vec<Rc<dyn PlatformDisplay>> = Vec::with_capacity(count);
                for idx in 0..count {
                    let screen = screens.objectAtIndex(idx);
                    out.push(Rc::new(MacDisplay::from_ns_screen(&screen, primary_height)));
                }
                return out;
            }
        }
        let primary_height = CGDisplay::main().bounds().size.height;
        match CGDisplay::active_displays() {
            Ok(ids) => ids
                .into_iter()
                .map(|id| {
                    Rc::new(MacDisplay::from_cg_display(id, primary_height))
                        as Rc<dyn PlatformDisplay>
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    fn active_window(&self) -> Option<AnyWindowHandle> {
        self.state.borrow().active_window.get()
    }

    fn open_window(
        &self,
        handle: AnyWindowHandle,
        params: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        let (active_slot, cursor_hidden) = {
            let state = self.state.borrow();
            (
                Rc::clone(&state.active_window),
                Rc::clone(&state.cursor_hidden),
            )
        };
        let win = MacWindow::open(handle, params, active_slot, cursor_hidden)?;
        Ok(Box::new(win))
    }

    fn window_appearance(&self) -> WindowAppearance {
        if let Some(mtm) = MainThreadMarker::new() {
            let ns_app = NSApplication::sharedApplication(mtm);
            let appearance = ns_app.effectiveAppearance();
            appearance_from_ns(&appearance)
        } else {
            WindowAppearance::Light
        }
    }

    fn open_url(&self, url: &str) {
        if let Some(nsurl) = NSURL::URLWithString(&NSString::from_str(url)) {
            let _opened = NSWorkspace::sharedWorkspace().openURL(&nsurl);
        }
    }

    fn on_open_urls(&self, callback: Box<dyn FnMut(Vec<String>)>) {
        self.state.borrow_mut().on_open_urls = Some(callback);
    }

    fn on_quit(&self, callback: Box<dyn FnMut()>) {
        self.state.borrow_mut().on_quit = Some(callback);
    }

    fn on_reopen(&self, callback: Box<dyn FnMut()>) {
        self.state.borrow_mut().on_reopen = Some(callback);
    }

    fn on_should_terminate(&self, callback: Box<dyn FnMut(TerminateReply)>) {
        self.state.borrow_mut().on_should_terminate = Some(callback);
    }

    fn set_cursor_style(&self, style: CursorStyle) {
        if MainThreadMarker::new().is_some() {
            let cursor_hidden = Rc::clone(&self.state.borrow().cursor_hidden);
            apply_cursor_style(style, &cursor_hidden);
        }
    }

    fn write_to_clipboard(&self, item: ClipboardItem) {
        let pb = NSPasteboard::generalPasteboard();
        let _change = pb.clearContents();

        let mut url_objects: Vec<Retained<NSURL>> = Vec::new();
        for entry in item.entries() {
            match entry {
                ClipboardEntry::String(s) => {
                    let _ok = pb.setString_forType(&NSString::from_str(&s.text), unsafe {
                        NSPasteboardTypeString
                    });
                    if let Some(ref meta) = s.metadata {
                        let _ok_meta = pb.setString_forType(
                            &NSString::from_str(meta),
                            &NSString::from_str(SPRITE_PASTEBOARD_META_TYPE),
                        );
                    }
                }
                ClipboardEntry::ExternalPaths(paths) => {
                    for path in paths {
                        let path_ns = NSString::from_str(&path.to_string_lossy());
                        url_objects.push(NSURL::fileURLWithPath(&path_ns));
                    }
                }
            }
        }
        if !url_objects.is_empty() {
            let writing: Vec<&ProtocolObject<dyn NSPasteboardWriting>> = url_objects
                .iter()
                .map(|u| ProtocolObject::from_ref(&**u))
                .collect();
            let arr = NSArray::from_slice(&writing);
            let _ok = pb.writeObjects(&arr);
        }
    }

    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        let pb = NSPasteboard::generalPasteboard();
        if let Some(text) = pb.stringForType(unsafe { NSPasteboardTypeString }) {
            let metadata = pb
                .stringForType(&NSString::from_str(SPRITE_PASTEBOARD_META_TYPE))
                .map(|m| m.to_string());
            return Some(ClipboardItem::from_entries(vec![ClipboardEntry::String(
                ClipboardString {
                    text: text.to_string(),
                    metadata,
                },
            )]));
        }

        let classes = NSArray::from_slice(&[NSURL::class()]);
        // SAFETY: `NSURL` implements `NSPasteboardReading` and `classes` contains `AnyClass` pointers.
        if let Some(objs) = unsafe { pb.readObjectsForClasses_options(&classes, None) } {
            let mut paths = Vec::new();
            for idx in 0..objs.count() {
                let obj = objs.objectAtIndex(idx);
                if let Some(url) = obj.downcast_ref::<NSURL>()
                    && let Some(p) = url.path()
                {
                    paths.push(PathBuf::from(p.to_string()));
                }
            }
            if !paths.is_empty() {
                return Some(ClipboardItem::from_entries(vec![
                    ClipboardEntry::ExternalPaths(paths),
                ]));
            }
        }
        None
    }

    fn on_keyboard_layout_change(&self, callback: Box<dyn FnMut()>) {
        self.state.borrow_mut().on_keyboard_layout_change = Some(callback);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::ClipboardItem;

    fn make_test_platform_state() -> Rc<RefCell<MacPlatformState>> {
        Rc::new(RefCell::new(MacPlatformState {
            on_finish_launching: None,
            on_open_urls: None,
            on_quit: None,
            on_reopen: None,
            on_should_terminate: None,
            on_keyboard_layout_change: None,
            active_window: Rc::new(Cell::new(None)),
            cursor_hidden: Rc::new(Cell::new(false)),
            delegate: None,
            quit_requested: false,
            inside_run: false,
            did_run_quit: false,
            terminate_reply_outstanding: false,
        }))
    }

    #[test]
    fn mac_pasteboard_clipboard_item_encoding_and_metadata() {
        let item = ClipboardItem::new_string_with_metadata("hello-mac", "meta-tag");
        assert_eq!(item.text().as_deref(), Some("hello-mac"));
        assert_eq!(
            item.entries(),
            &[ClipboardEntry::String(ClipboardString {
                text: "hello-mac".to_owned(),
                metadata: Some("meta-tag".to_owned()),
            })]
        );
        assert_eq!(SPRITE_PASTEBOARD_META_TYPE, "dev.sprite.clipboard.metadata");

        let paths_item =
            ClipboardItem::from_entries(vec![ClipboardEntry::ExternalPaths(vec![PathBuf::from(
                "/tmp/sprite-test-a",
            )])]);
        assert!(paths_item.text().is_none());

        // Verify MacPlatform::new() succeeds off/on main thread without panicking.
        let platform = MacPlatform::new();
        assert!(!platform.text_system().all_font_names().is_empty());
        assert_eq!(platform.keyboard_layout(), "us");
    }

    #[test]
    fn mac_should_terminate_state_machine() {
        let state = make_test_platform_state();

        // No callback installed => TerminateNow.
        assert_eq!(
            MacPlatformState::evaluate_should_terminate(&state, |_| {}),
            TerminateDecision::Now
        );

        // Synchronous cancel => TerminateCancel.
        state.borrow_mut().on_should_terminate = Some(Box::new(|reply| reply.cancel()));
        assert_eq!(
            MacPlatformState::evaluate_should_terminate(&state, |_| {}),
            TerminateDecision::Cancel
        );

        // Synchronous allow => TerminateNow.
        state.borrow_mut().on_should_terminate = Some(Box::new(|reply| reply.allow()));
        assert_eq!(
            MacPlatformState::evaluate_should_terminate(&state, |_| {}),
            TerminateDecision::Now
        );

        // Async hold => TerminateLater, second request while outstanding => TerminateCancel.
        let held = Rc::new(RefCell::new(None::<TerminateReply>));
        let held_cb = Rc::clone(&held);
        state.borrow_mut().on_should_terminate = Some(Box::new(move |reply| {
            *held_cb.borrow_mut() = Some(reply);
        }));
        let async_res = Rc::new(Cell::new(None::<bool>));
        let async_res_cb = Rc::clone(&async_res);
        assert_eq!(
            MacPlatformState::evaluate_should_terminate(&state, move |allow| {
                async_res_cb.set(Some(allow));
            }),
            TerminateDecision::Later
        );
        assert_eq!(
            MacPlatformState::evaluate_should_terminate(&state, |_| {}),
            TerminateDecision::Cancel
        );
        held.borrow_mut().take().unwrap().allow();
        assert_eq!(async_res.get(), Some(true));
        assert!(!state.borrow().terminate_reply_outstanding);

        // Programmatic quit bypasses should_terminate gate.
        state.borrow_mut().quit_requested = true;
        assert_eq!(
            MacPlatformState::evaluate_should_terminate(&state, |_| {}),
            TerminateDecision::Now
        );
    }

    #[test]
    fn mac_should_terminate_restores_callback_and_clears_outstanding_on_panic() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let state = make_test_platform_state();
        let calls = Rc::new(Cell::new(0_usize));
        let held_stale = Rc::new(RefCell::new(None::<TerminateReply>));
        let held_later = Rc::new(RefCell::new(None::<TerminateReply>));

        let calls_cb = Rc::clone(&calls);
        let held_stale_cb = Rc::clone(&held_stale);
        let held_later_cb = Rc::clone(&held_later);
        state.borrow_mut().on_should_terminate = Some(Box::new(move |reply| {
            let n = calls_cb.get() + 1;
            calls_cb.set(n);
            match n {
                1 => panic!("panic without consuming reply"),
                2 => {
                    *held_stale_cb.borrow_mut() = Some(reply);
                    panic!("panic after moving reply out");
                }
                3 => {
                    *held_later_cb.borrow_mut() = Some(reply);
                }
                _ => reply.cancel(),
            }
        }));

        // 1. Panic with dropped reply -> restores callback, outstanding stays false.
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                let _ = MacPlatformState::evaluate_should_terminate(&state, |_| {});
            }))
            .is_err()
        );
        assert!(state.borrow().on_should_terminate.is_some());
        assert!(!state.borrow().terminate_reply_outstanding);

        // 2. Panic with escaped reply -> restores callback, outstanding stays false.
        let stale_async = Rc::new(Cell::new(0_usize));
        let stale_async_cb = Rc::clone(&stale_async);
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                let _ = MacPlatformState::evaluate_should_terminate(&state, move |_| {
                    stale_async_cb.set(stale_async_cb.get() + 1);
                });
            }))
            .is_err()
        );
        assert!(state.borrow().on_should_terminate.is_some());
        assert!(!state.borrow().terminate_reply_outstanding);

        // 3. Subsequent async TerminateLater holds outstanding=true; dropping stale panicked reply
        //    must NOT clobber outstanding or fire stale async reply.
        let later_async = Rc::new(Cell::new(None::<bool>));
        let later_async_cb = Rc::clone(&later_async);
        assert_eq!(
            MacPlatformState::evaluate_should_terminate(&state, move |allow| {
                later_async_cb.set(Some(allow));
            }),
            TerminateDecision::Later
        );
        assert!(state.borrow().terminate_reply_outstanding);

        drop(held_stale.borrow_mut().take());
        assert_eq!(stale_async.get(), 0);
        assert!(state.borrow().terminate_reply_outstanding);

        // Resolve the real in-flight reply and verify callback still runs afterward.
        if let Some(reply) = held_later.borrow_mut().take() {
            reply.cancel();
        }
        assert_eq!(later_async.get(), Some(false));
        assert!(!state.borrow().terminate_reply_outstanding);

        assert_eq!(
            MacPlatformState::evaluate_should_terminate(&state, |_| {}),
            TerminateDecision::Cancel
        );
        assert_eq!(calls.get(), 4);
    }
}
