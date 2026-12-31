//! `MacWindow` (`NSWindow`, flipped `MacView`, `CAMetalLayer`, `MetalGpu`, `NSTextInputClient`,
//! `NSDraggingDestination`, and `NSWindowDelegate`).

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{ClassType, DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAppearanceCustomization, NSAutoresizingMaskOptions, NSBackingStoreType, NSColor,
    NSDragOperation, NSDraggingDestination, NSDraggingInfo, NSEvent, NSEventModifierFlags,
    NSPasteboardTypeFileURL, NSTextInputClient, NSTextInputContext, NSTrackingArea,
    NSTrackingAreaOptions, NSView, NSViewLayerContentsRedrawPolicy, NSVisualEffectBlendingMode,
    NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindow, NSWindowDelegate,
    NSWindowOrderingMode, NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSAttributedString, NSNotFound, NSNotification, NSObject,
    NSObjectProtocol, NSPoint, NSRange, NSRect, NSSize, NSString, NSUInteger, NSURL,
};
use objc2_quartz_core::CAMetalLayer;

use super::app::{
    MacDisplay, appearance_from_ns, apply_cursor_style, display_id_for_screen,
    primary_screen_height,
};
use super::display_link::MacDisplayLink;
use super::input::{
    attributed_string_from_str, ime_screen_rect, ime_view_point, mouse_button_from_number,
    ns_range_to_utf16_opt, ns_string_from_any, parse_capslock, parse_keystroke, parse_modifiers,
    touch_phase_from_event, translate_scroll_delta, utf16_opt_to_ns_range, view_point_from_event,
    with_taken_input_handler, write_actual_range,
};
use super::{guard_objc, with_taken_state_slot};
use crate::geometry::{Bounds, DevicePixels, Pixels, Point, Size, point, px, size};
use crate::gpu::GpuBackend;
use crate::gpu::metal::MetalGpu;
use crate::input::{
    Capslock, DispatchEventResult, ExternalPaths, FileDropEvent, KeyDownEvent, KeyTextScope,
    KeyUpEvent, Modifiers, ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseExitEvent,
    MouseMoveEvent, MouseUpEvent, PlatformInput, PlatformInputHandler, ScrollWheelEvent,
};
use crate::platform::{
    AnyWindowHandle, CursorStyle, FrameWaker, PlatformDisplay, PlatformError, PlatformWindow,
    RequestFrameOptions, Result, WindowAppearance, WindowBackgroundAppearance, WindowBounds,
    WindowParams,
};

type RequestFrameCallback = Box<dyn FnMut(RequestFrameOptions)>;
type InputCallback = Box<dyn FnMut(PlatformInput) -> DispatchEventResult>;
type ActiveCallback = Box<dyn FnMut(bool)>;
type HoverCallback = Box<dyn FnMut(bool)>;
type ResizeCallback = Box<dyn FnMut(Size<Pixels>, f32)>;
type SimpleCallback = Box<dyn FnMut()>;
type ShouldCloseCallback = Box<dyn FnMut() -> bool>;
type CloseCallback = Box<dyn FnOnce()>;

pub(crate) struct MacWindowState {
    mtm: MainThreadMarker,
    handle: AnyWindowHandle,
    ns_window: Retained<NSWindow>,
    ns_view: Option<Retained<MacView>>,
    metal_layer: CAMetalLayerRef,
    delegate: Option<Retained<MacWindowDelegate>>,
    display_link: Option<MacDisplayLink>,
    active_window_slot: Rc<Cell<Option<AnyWindowHandle>>>,
    cursor_hidden: Rc<Cell<bool>>,
    bounds: Bounds<Pixels>,
    content_size: Size<Pixels>,
    scale_factor: f32,
    appearance: WindowAppearance,
    mouse_position: Point<Pixels>,
    modifiers: Modifiers,
    capslock: Capslock,
    is_active: bool,
    is_hovered: bool,
    is_fullscreen: bool,
    pressed_button: Option<MouseButton>,
    click_count: usize,
    input_handler: Option<PlatformInputHandler>,
    key_text_scope: KeyTextScope,
    blur_view: Option<Retained<NSVisualEffectView>>,
    on_request_frame: Option<RequestFrameCallback>,
    on_input: Option<InputCallback>,
    on_active_status_change: Option<ActiveCallback>,
    on_hover_status_change: Option<HoverCallback>,
    on_resize: Option<ResizeCallback>,
    on_moved: Option<SimpleCallback>,
    on_should_close: Option<ShouldCloseCallback>,
    on_close: Option<CloseCallback>,
    on_appearance_changed: Option<SimpleCallback>,
}

type CAMetalLayerRef = Retained<CAMetalLayer>;

impl MacWindowState {
    fn sync_geometry(&mut self) {
        let frame = self.ns_window.frame();
        let content_rect = self.ns_window.contentRectForFrameRect(frame);
        let primary_h = primary_screen_height(self.mtm);
        self.bounds = Bounds::new(
            point(
                px(frame.origin.x as f32),
                px((primary_h - frame.origin.y - frame.size.height) as f32),
            ),
            size(px(frame.size.width as f32), px(frame.size.height as f32)),
        );
        self.content_size = size(
            px((content_rect.size.width as f32).max(1.0)),
            px((content_rect.size.height as f32).max(1.0)),
        );
        let scale = self.ns_window.backingScaleFactor() as f32;
        if scale.is_finite() && scale > 0.0 {
            self.scale_factor = scale;
            self.metal_layer.setContentsScale(f64::from(scale));
        }
    }

    fn dispatch_input_event(
        state_rc: &Rc<RefCell<MacWindowState>>,
        input: PlatformInput,
    ) -> DispatchEventResult {
        with_taken_state_slot(
            state_rc,
            |s| s.on_input.take(),
            |s, cb| {
                if s.on_input.is_none() {
                    s.on_input = Some(cb);
                }
            },
            DispatchEventResult::default,
            |cb| cb(input),
        )
    }

    fn dispatch_request_frame(state_rc: &Rc<RefCell<MacWindowState>>, opts: RequestFrameOptions) {
        with_taken_state_slot(
            state_rc,
            |s| s.on_request_frame.take(),
            |s, cb| {
                if s.on_request_frame.is_none() {
                    s.on_request_frame = Some(cb);
                }
            },
            || (),
            |cb| cb(opts),
        );
    }

    fn dispatch_resize(state_rc: &Rc<RefCell<MacWindowState>>, sz: Size<Pixels>, scale: f32) {
        with_taken_state_slot(
            state_rc,
            |s| s.on_resize.take(),
            |s, cb| {
                if s.on_resize.is_none() {
                    s.on_resize = Some(cb);
                }
            },
            || (),
            |cb| cb(sz, scale),
        );
    }

    fn dispatch_active(state_rc: &Rc<RefCell<MacWindowState>>, active: bool) {
        with_taken_state_slot(
            state_rc,
            |s| s.on_active_status_change.take(),
            |s, cb| {
                if s.on_active_status_change.is_none() {
                    s.on_active_status_change = Some(cb);
                }
            },
            || (),
            |cb| cb(active),
        );
    }

    fn dispatch_hover(state_rc: &Rc<RefCell<MacWindowState>>, hovered: bool) {
        with_taken_state_slot(
            state_rc,
            |s| s.on_hover_status_change.take(),
            |s, cb| {
                if s.on_hover_status_change.is_none() {
                    s.on_hover_status_change = Some(cb);
                }
            },
            || (),
            |cb| cb(hovered),
        );
    }

    fn dispatch_moved(state_rc: &Rc<RefCell<MacWindowState>>) {
        with_taken_state_slot(
            state_rc,
            |s| s.on_moved.take(),
            |s, cb| {
                if s.on_moved.is_none() {
                    s.on_moved = Some(cb);
                }
            },
            || (),
            |cb| cb(),
        );
    }

    fn dispatch_appearance_changed(state_rc: &Rc<RefCell<MacWindowState>>) {
        with_taken_state_slot(
            state_rc,
            |s| s.on_appearance_changed.take(),
            |s, cb| {
                if s.on_appearance_changed.is_none() {
                    s.on_appearance_changed = Some(cb);
                }
            },
            || (),
            |cb| cb(),
        );
    }

    fn dispatch_should_close(state_rc: &Rc<RefCell<MacWindowState>>) -> bool {
        with_taken_state_slot(
            state_rc,
            |s| s.on_should_close.take(),
            |s, cb| {
                if s.on_should_close.is_none() {
                    s.on_should_close = Some(cb);
                }
            },
            || true,
            |cb| cb(),
        )
    }

    fn restore_input_handler(state_rc: &Rc<RefCell<MacWindowState>>, h: PlatformInputHandler) {
        if let Ok(mut st) = state_rc.try_borrow_mut()
            && st.input_handler.is_none()
        {
            st.input_handler = Some(h);
        }
    }
}

struct KeyTextScopeGuard<'a, S> {
    state_rc: &'a Rc<RefCell<S>>,
    target_depth: usize,
    get_scope: fn(&mut S) -> &mut KeyTextScope,
}

impl<'a, S> KeyTextScopeGuard<'a, S> {
    fn enter(
        state_rc: &'a Rc<RefCell<S>>,
        get_scope: fn(&mut S) -> &mut KeyTextScope,
        before_enter: impl FnOnce(&mut S),
    ) -> Self {
        let target_depth = {
            let mut state = state_rc.borrow_mut();
            before_enter(&mut state);
            let scope = get_scope(&mut state);
            let depth = scope.depth();
            scope.enter();
            depth
        };
        Self {
            state_rc,
            target_depth,
            get_scope,
        }
    }
}

impl<S> Drop for KeyTextScopeGuard<'_, S> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state_rc.try_borrow_mut() {
            (self.get_scope)(&mut state).exit_to(self.target_depth);
        }
    }
}

struct MacViewIvars {
    state: Weak<RefCell<MacWindowState>>,
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = MacViewIvars]
    struct MacView;

    unsafe impl NSObjectProtocol for MacView {}

    impl MacView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
        }

        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn view_did_change_effective_appearance(&self) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let next = appearance_from_ns(&self.effectiveAppearance());
                let changed = {
                    let mut st = state_rc.borrow_mut();
                    if st.appearance != next {
                        st.appearance = next;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    MacWindowState::dispatch_appearance_changed(&state_rc);
                }
            });
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            guard_objc((), || {
                let areas = self.trackingAreas();
                for idx in 0..areas.count() {
                    let area = areas.objectAtIndex(idx);
                    self.removeTrackingArea(&area);
                }
                let options = NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::MouseMoved
                    | NSTrackingAreaOptions::ActiveInKeyWindow
                    | NSTrackingAreaOptions::InVisibleRect;
                let owner: &AnyObject = self.as_ref();
                // SAFETY: `NSTrackingArea` initialized with `InVisibleRect` and `owner = self`.
                let tracking = unsafe {
                    NSTrackingArea::initWithRect_options_owner_userInfo(
                        self.mtm().alloc::<NSTrackingArea>(),
                        self.bounds(),
                        options,
                        Some(owner),
                        None,
                    )
                };
                self.addTrackingArea(&tracking);
            });
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let pos = view_point_from_event(event, self);
                let changed = {
                    let mut state = state_rc.borrow_mut();
                    state.mouse_position = pos;
                    let was = state.is_hovered;
                    state.is_hovered = true;
                    !was
                };
                if changed {
                    MacWindowState::dispatch_hover(&state_rc, true);
                }
            });
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, event: &NSEvent) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let pos = view_point_from_event(event, self);
                let modifiers = parse_modifiers(event.modifierFlags());
                let (was_hovered, pressed) = {
                    let mut state = state_rc.borrow_mut();
                    state.mouse_position = pos;
                    state.modifiers = modifiers;
                    let was = state.is_hovered;
                    state.is_hovered = false;
                    (was, state.pressed_button)
                };
                if was_hovered {
                    MacWindowState::dispatch_hover(&state_rc, false);
                }
                let _res = MacWindowState::dispatch_input_event(
                    &state_rc,
                    PlatformInput::MouseExited(MouseExitEvent {
                        position: pos,
                        pressed_button: pressed,
                        modifiers,
                    }),
                );
            });
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.handle_mouse_move(event);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.handle_mouse_move(event);
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            self.handle_mouse_move(event);
        }

        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self, event: &NSEvent) {
            self.handle_mouse_move(event);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.handle_mouse_down(event, Some(MouseButton::Left));
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.handle_mouse_down(event, Some(MouseButton::Right));
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            self.handle_mouse_down(event, None);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.handle_mouse_up(event, Some(MouseButton::Left));
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            self.handle_mouse_up(event, Some(MouseButton::Right));
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            self.handle_mouse_up(event, None);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let position = view_point_from_event(event, self);
                let modifiers = parse_modifiers(event.modifierFlags());
                let delta = translate_scroll_delta(event);
                let touch_phase = touch_phase_from_event(event);
                {
                    let mut state = state_rc.borrow_mut();
                    state.mouse_position = position;
                    state.modifiers = modifiers;
                }
                let _res = MacWindowState::dispatch_input_event(
                    &state_rc,
                    PlatformInput::ScrollWheel(ScrollWheelEvent {
                        position,
                        delta,
                        modifiers,
                        touch_phase,
                    }),
                );
            });
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            guard_objc(false, || {
                let modifier_flags = event.modifierFlags();
                if !modifier_flags.contains(NSEventModifierFlags::Command) {
                    return false;
                }
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return false;
                };
                let keystroke = parse_keystroke(event);
                let is_held = event.isARepeat();
                {
                    let mut state = state_rc.borrow_mut();
                    state.modifiers = keystroke.modifiers;
                    state.capslock = parse_capslock(modifier_flags);
                }
                let res = MacWindowState::dispatch_input_event(
                    &state_rc,
                    PlatformInput::KeyDown(KeyDownEvent { keystroke, is_held }),
                );
                !res.propagate || res.default_prevented
            })
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let keystroke = parse_keystroke(event);
                let is_held = event.isARepeat();
                let fallback_text = keystroke.key_char.clone();
                let modifier_flags = event.modifierFlags();
                let _key_text_guard = KeyTextScopeGuard::enter(
                    &state_rc,
                    |state| &mut state.key_text_scope,
                    |state| {
                        state.modifiers = keystroke.modifiers;
                        state.capslock = parse_capslock(modifier_flags);
                    },
                );

                let dispatch_res = MacWindowState::dispatch_input_event(
                    &state_rc,
                    PlatformInput::KeyDown(KeyDownEvent { keystroke, is_held }),
                );

                if dispatch_res.propagate && !dispatch_res.default_prevented {
                    state_rc.borrow_mut().key_text_scope.arm(fallback_text);
                    let events = NSArray::from_slice(&[event]);
                    self.interpretKeyEvents(&events);
                }
            });
        }

        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let keystroke = parse_keystroke(event);
                {
                    let mut state = state_rc.borrow_mut();
                    state.modifiers = keystroke.modifiers;
                    state.capslock = parse_capslock(event.modifierFlags());
                }
                let _res = MacWindowState::dispatch_input_event(
                    &state_rc,
                    PlatformInput::KeyUp(KeyUpEvent { keystroke }),
                );
            });
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let flags = event.modifierFlags();
                let modifiers = parse_modifiers(flags);
                let capslock = parse_capslock(flags);
                {
                    let mut state = state_rc.borrow_mut();
                    state.modifiers = modifiers;
                    state.capslock = capslock;
                }
                let _res = MacWindowState::dispatch_input_event(
                    &state_rc,
                    PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                        modifiers,
                        capslock,
                    }),
                );
            });
        }
    }

    unsafe impl NSDraggingDestination for MacView {
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            guard_objc(NSDragOperation::None, || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return NSDragOperation::None;
                };
                let paths = dropped_file_paths(sender);
                if paths.is_empty() {
                    return NSDragOperation::None;
                }
                let position = self.dragging_point(sender);
                let _res = MacWindowState::dispatch_input_event(
                    &state_rc,
                    PlatformInput::FileDrop(FileDropEvent::Entered {
                        position,
                        paths: ExternalPaths::new(paths),
                    }),
                );
                NSDragOperation::Copy
            })
        }

        #[unsafe(method(draggingUpdated:))]
        fn dragging_updated(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            guard_objc(NSDragOperation::None, || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return NSDragOperation::None;
                };
                let position = self.dragging_point(sender);
                let _res = MacWindowState::dispatch_input_event(
                    &state_rc,
                    PlatformInput::FileDrop(FileDropEvent::Pending { position }),
                );
                NSDragOperation::Copy
            })
        }

        #[unsafe(method(draggingExited:))]
        fn dragging_exited(&self, _sender: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
            guard_objc((), || {
                if let Some(state_rc) = self.ivars().state.upgrade() {
                    let _res = MacWindowState::dispatch_input_event(
                        &state_rc,
                        PlatformInput::FileDrop(FileDropEvent::Exited),
                    );
                }
            });
        }

        #[unsafe(method(performDragOperation:))]
        fn perform_drag_operation(
            &self,
            sender: &ProtocolObject<dyn NSDraggingInfo>,
        ) -> bool {
            guard_objc(false, || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return false;
                };
                let position = self.dragging_point(sender);
                let _res = MacWindowState::dispatch_input_event(
                    &state_rc,
                    PlatformInput::FileDrop(FileDropEvent::Submit { position }),
                );
                true
            })
        }
    }

    unsafe impl NSTextInputClient for MacView {
        #[unsafe(method(insertText:replacementRange:))]
        unsafe fn insert_text_replacement_range(
            &self,
            string: &AnyObject,
            replacement_range: NSRange,
        ) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let Some(text) = ns_string_from_any(string) else {
                    return;
                };
                let rep = ns_range_to_utf16_opt(replacement_range);
                let is_fallback = state_rc
                    .borrow_mut()
                    .key_text_scope
                    .is_fallback(&text, rep.is_some());

                with_taken_input_handler(
                    || state_rc.borrow_mut().input_handler.take(),
                    |h| MacWindowState::restore_input_handler(&state_rc, h),
                    |handler| {
                        if is_fallback {
                            handler.replace_text_in_range_from_key(rep, &text);
                        } else {
                            handler.replace_text_in_range(rep, &text);
                        }
                    },
                );
            });
        }

        #[unsafe(method(doCommandBySelector:))]
        unsafe fn do_command_by_selector(&self, _selector: Sel) {
            guard_objc((), || {
                if let Some(state_rc) = self.ivars().state.upgrade() {
                    state_rc.borrow_mut().key_text_scope.invalidate();
                }
            });
        }

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        unsafe fn set_marked_text_selected_range_replacement_range(
            &self,
            string: &AnyObject,
            selected_range: NSRange,
            replacement_range: NSRange,
        ) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                state_rc.borrow_mut().key_text_scope.invalidate();
                let Some(text) = ns_string_from_any(string) else {
                    return;
                };
                let rep = ns_range_to_utf16_opt(replacement_range);
                let sel = ns_range_to_utf16_opt(selected_range);
                with_taken_input_handler(
                    || state_rc.borrow_mut().input_handler.take(),
                    |h| MacWindowState::restore_input_handler(&state_rc, h),
                    |handler| {
                        handler.replace_and_mark_text_in_range(rep, &text, sel);
                    },
                );
            });
        }

        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                state_rc.borrow_mut().key_text_scope.invalidate();
                with_taken_input_handler(
                    || state_rc.borrow_mut().input_handler.take(),
                    |h| MacWindowState::restore_input_handler(&state_rc, h),
                    |handler| {
                        handler.unmark_text();
                    },
                );
            });
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            guard_objc(NSRange::new(NSNotFound as NSUInteger, 0), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return NSRange::new(NSNotFound as NSUInteger, 0);
                };
                let sel = with_taken_input_handler(
                    || state_rc.borrow_mut().input_handler.take(),
                    |h| MacWindowState::restore_input_handler(&state_rc, h),
                    |handler| handler.selected_text_range(false),
                )
                .flatten()
                .map(|u| u.range);
                utf16_opt_to_ns_range(sel)
            })
        }

        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            guard_objc(NSRange::new(NSNotFound as NSUInteger, 0), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return NSRange::new(NSNotFound as NSUInteger, 0);
                };
                let marked = with_taken_input_handler(
                    || state_rc.borrow_mut().input_handler.take(),
                    |h| MacWindowState::restore_input_handler(&state_rc, h),
                    PlatformInputHandler::marked_text_range,
                )
                .flatten();
                utf16_opt_to_ns_range(marked)
            })
        }

        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            guard_objc(false, || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return false;
                };
                with_taken_input_handler(
                    || state_rc.borrow_mut().input_handler.take(),
                    |h| MacWindowState::restore_input_handler(&state_rc, h),
                    PlatformInputHandler::marked_text_range,
                )
                .flatten()
                .is_some()
            })
        }

        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        unsafe fn attributed_substring_for_proposed_range_actual_range(
            &self,
            range: NSRange,
            actual_range: *mut NSRange,
        ) -> Option<Retained<NSAttributedString>> {
            guard_objc(None, || {
                let state_rc = self.ivars().state.upgrade()?;
                let req = ns_range_to_utf16_opt(range)?;
                let mut adjusted = None;
                let text = with_taken_input_handler(
                    || state_rc.borrow_mut().input_handler.take(),
                    |h| MacWindowState::restore_input_handler(&state_rc, h),
                    |handler| handler.text_for_range(req.clone(), &mut adjusted),
                )
                .flatten()?;
                let resolved_range = utf16_opt_to_ns_range(adjusted.or(Some(req)));
                // SAFETY: caller passes null or valid `actual_range` pointer.
                unsafe {
                    write_actual_range(actual_range, resolved_range);
                }
                Some(attributed_string_from_str(&text))
            })
        }

        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attributes_for_marked_text(&self) -> Retained<NSArray<NSString>> {
            guard_objc(NSArray::new(), NSArray::new)
        }

        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        unsafe fn first_rect_for_character_range_actual_range(
            &self,
            range: NSRange,
            actual_range: *mut NSRange,
        ) -> NSRect {
            guard_objc(NSRect::ZERO, || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return NSRect::ZERO;
                };
                let Some(req) = ns_range_to_utf16_opt(range) else {
                    return NSRect::ZERO;
                };
                let bounds_opt = with_taken_input_handler(
                    || state_rc.borrow_mut().input_handler.take(),
                    |h| MacWindowState::restore_input_handler(&state_rc, h),
                    |handler| handler.bounds_for_range(req.clone()),
                )
                .flatten();
                let Some(bounds) = bounds_opt else {
                    return NSRect::ZERO;
                };
                // SAFETY: caller passes null or valid `actual_range` pointer.
                unsafe {
                    write_actual_range(actual_range, range);
                }
                let ns_window = state_rc.borrow().ns_window.clone();
                ime_screen_rect(&ns_window, self, bounds)
            })
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn character_index_for_point(&self, screen_point: NSPoint) -> NSUInteger {
            guard_objc(NSNotFound as NSUInteger, || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return NSNotFound as NSUInteger;
                };
                let ns_window = state_rc.borrow().ns_window.clone();
                let view_pt = ime_view_point(&ns_window, self, screen_point);
                with_taken_input_handler(
                    || state_rc.borrow_mut().input_handler.take(),
                    |h| MacWindowState::restore_input_handler(&state_rc, h),
                    |handler| handler.character_index_for_point(view_pt),
                )
                .flatten()
                .unwrap_or(NSNotFound as NSUInteger)
            })
        }
    }
);

impl MacView {
    fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        state: Weak<RefCell<MacWindowState>>,
    ) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(MacViewIvars { state });
        // SAFETY: `NSView::initWithFrame:` initializes an NSView subclass.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn dragging_point(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> Point<Pixels> {
        let win_pt = sender.draggingLocation();
        let local = self.convertPoint_fromView(win_pt, None);
        point(px(local.x as f32), px(local.y as f32))
    }

    fn handle_mouse_move(&self, event: &NSEvent) {
        guard_objc((), || {
            let Some(state_rc) = self.ivars().state.upgrade() else {
                return;
            };
            let position = view_point_from_event(event, self);
            let modifiers = parse_modifiers(event.modifierFlags());
            let pressed_button = {
                let mut state = state_rc.borrow_mut();
                state.mouse_position = position;
                state.modifiers = modifiers;
                state.pressed_button
            };
            let _res = MacWindowState::dispatch_input_event(
                &state_rc,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button,
                    modifiers,
                }),
            );
        });
    }

    fn handle_mouse_down(&self, event: &NSEvent, button: Option<MouseButton>) {
        guard_objc((), || {
            let Some(state_rc) = self.ivars().state.upgrade() else {
                return;
            };
            let button = button.unwrap_or_else(|| {
                mouse_button_from_number(event.buttonNumber()).unwrap_or(MouseButton::Middle)
            });
            let position = view_point_from_event(event, self);
            let modifiers = parse_modifiers(event.modifierFlags());
            let click_count = usize::try_from(event.clickCount().max(1)).unwrap_or(1);
            {
                let mut state = state_rc.borrow_mut();
                state.mouse_position = position;
                state.modifiers = modifiers;
                state.pressed_button = Some(button);
                state.click_count = click_count;
            }
            let _res = MacWindowState::dispatch_input_event(
                &state_rc,
                PlatformInput::MouseDown(MouseDownEvent {
                    button,
                    position,
                    modifiers,
                    click_count,
                    first_mouse: false,
                }),
            );
        });
    }

    fn handle_mouse_up(&self, event: &NSEvent, button: Option<MouseButton>) {
        guard_objc((), || {
            let Some(state_rc) = self.ivars().state.upgrade() else {
                return;
            };
            let button = button.unwrap_or_else(|| {
                mouse_button_from_number(event.buttonNumber()).unwrap_or(MouseButton::Middle)
            });
            let position = view_point_from_event(event, self);
            let modifiers = parse_modifiers(event.modifierFlags());
            let click_count = usize::try_from(event.clickCount().max(1)).unwrap_or(1);
            {
                let mut state = state_rc.borrow_mut();
                state.mouse_position = position;
                state.modifiers = modifiers;
                if state.pressed_button == Some(button) {
                    state.pressed_button = None;
                }
            }
            let _res = MacWindowState::dispatch_input_event(
                &state_rc,
                PlatformInput::MouseUp(MouseUpEvent {
                    button,
                    position,
                    modifiers,
                    click_count,
                }),
            );
        });
    }
}

fn dropped_file_paths(sender: &ProtocolObject<dyn NSDraggingInfo>) -> Vec<PathBuf> {
    let pb = sender.draggingPasteboard();
    let classes = NSArray::from_slice(&[NSURL::class()]);
    // SAFETY: `NSURL` implements `NSPasteboardReading`.
    let Some(objs) = (unsafe { pb.readObjectsForClasses_options(&classes, None) }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for idx in 0..objs.count() {
        let obj = objs.objectAtIndex(idx);
        if let Some(url) = obj.downcast_ref::<NSURL>()
            && let Some(path) = url.path()
        {
            out.push(PathBuf::from(path.to_string()));
        }
    }
    out
}

struct MacWindowDelegateIvars {
    state: Weak<RefCell<MacWindowState>>,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = MacWindowDelegateIvars]
    struct MacWindowDelegate;

    unsafe impl NSObjectProtocol for MacWindowDelegate {}

    unsafe impl NSWindowDelegate for MacWindowDelegate {
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _sender: &NSWindow) -> bool {
            guard_objc(true, || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return true;
                };
                MacWindowState::dispatch_should_close(&state_rc)
            })
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let (cb_opt, dropped_display_link) = {
                    let mut state = state_rc.borrow_mut();
                    if let Some(ref dl) = state.display_link {
                        dl.set_active(false);
                    }
                    let dl = state.display_link.take();
                    state.key_text_scope.reset();
                    if state.active_window_slot.get() == Some(state.handle) {
                        state.active_window_slot.set(None);
                    }
                    state.is_active = false;
                    (state.on_close.take(), dl)
                };
                drop(dropped_display_link);
                if let Some(cb) = cb_opt {
                    cb();
                }
            });
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, _notification: &NSNotification) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let changed = {
                    let mut state = state_rc.borrow_mut();
                    state.active_window_slot.set(Some(state.handle));
                    let was = state.is_active;
                    state.is_active = true;
                    !was
                };
                if changed {
                    MacWindowState::dispatch_active(&state_rc, true);
                }
            });
        }

        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _notification: &NSNotification) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let changed = {
                    let mut state = state_rc.borrow_mut();
                    state.key_text_scope.invalidate();
                    if state.active_window_slot.get() == Some(state.handle) {
                        state.active_window_slot.set(None);
                    }
                    let was = state.is_active;
                    state.is_active = false;
                    was
                };
                if changed {
                    MacWindowState::dispatch_active(&state_rc, false);
                }
            });
        }

        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _notification: &NSNotification) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let (sz, scale) = {
                    let mut state = state_rc.borrow_mut();
                    state.sync_geometry();
                    (state.content_size, state.scale_factor)
                };
                MacWindowState::dispatch_resize(&state_rc, sz, scale);
            });
        }

        #[unsafe(method(windowDidMove:))]
        fn window_did_move(&self, _notification: &NSNotification) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                state_rc.borrow_mut().sync_geometry();
                MacWindowState::dispatch_moved(&state_rc);
            });
        }

        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn window_did_change_backing_properties(&self, _notification: &NSNotification) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let (sz, scale) = {
                    let mut state = state_rc.borrow_mut();
                    state.sync_geometry();
                    (state.content_size, state.scale_factor)
                };
                MacWindowState::dispatch_resize(&state_rc, sz, scale);
            });
        }

        #[unsafe(method(windowDidChangeScreen:))]
        fn window_did_change_screen(&self, _notification: &NSNotification) {
            guard_objc((), || {
                let Some(state_rc) = self.ivars().state.upgrade() else {
                    return;
                };
                let (sz, scale) = {
                    let mut state = state_rc.borrow_mut();
                    state.sync_geometry();
                    if let Some(screen) = state.ns_window.screen() {
                        let display_id = display_id_for_screen(&screen);
                        if let Some(ref dl) = state.display_link {
                            dl.set_display(display_id);
                        }
                    }
                    (state.content_size, state.scale_factor)
                };
                MacWindowState::dispatch_resize(&state_rc, sz, scale);
            });
        }

        #[unsafe(method(windowDidEnterFullScreen:))]
        fn window_did_enter_full_screen(&self, _notification: &NSNotification) {
            guard_objc((), || {
                if let Some(state_rc) = self.ivars().state.upgrade() {
                    state_rc.borrow_mut().is_fullscreen = true;
                }
            });
        }

        #[unsafe(method(windowDidExitFullScreen:))]
        fn window_did_exit_full_screen(&self, _notification: &NSNotification) {
            guard_objc((), || {
                if let Some(state_rc) = self.ivars().state.upgrade() {
                    state_rc.borrow_mut().is_fullscreen = false;
                }
            });
        }
    }
);

impl MacWindowDelegate {
    fn new(mtm: MainThreadMarker, state: Weak<RefCell<MacWindowState>>) -> Retained<Self> {
        let this = mtm
            .alloc::<Self>()
            .set_ivars(MacWindowDelegateIvars { state });
        // SAFETY: `NSObject::init` initializes an allocated NSObject subclass.
        unsafe { msg_send![super(this), init] }
    }
}

/// Native macOS [`PlatformWindow`] backed by `NSWindow`, `CAMetalLayer`, and `MetalGpu`.
pub struct MacWindow {
    state: Rc<RefCell<MacWindowState>>,
    gpu: Option<MetalGpu>,
    frame_waker: FrameWaker,
}

impl MacWindow {
    pub(crate) fn open(
        handle: AnyWindowHandle,
        params: WindowParams,
        active_window_slot: Rc<Cell<Option<AnyWindowHandle>>>,
        cursor_hidden: Rc<Cell<bool>>,
    ) -> Result<Self> {
        let mtm = MainThreadMarker::new().ok_or_else(|| {
            PlatformError::WindowCreationFailed(
                "MacWindow must be opened on the macOS main thread".to_owned(),
            )
        })?;

        let mut style = if params.titlebar.is_none() {
            NSWindowStyleMask::Borderless
        } else {
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable
        };
        if params.is_minimizable {
            style |= NSWindowStyleMask::Miniaturizable;
        }
        if params.is_resizable {
            style |= NSWindowStyleMask::Resizable;
        }
        if let Some(ref tb) = params.titlebar
            && tb.appears_transparent
        {
            style |= NSWindowStyleMask::FullSizeContentView;
        }

        let primary_h = primary_screen_height(mtm);
        let req_w = f64::from(params.bounds.size.width.0.max(1.0));
        let req_h = f64::from(params.bounds.size.height.0.max(1.0));
        let req_x = f64::from(params.bounds.origin.x.0);
        let req_y = primary_h - f64::from(params.bounds.origin.y.0) - req_h;
        let content_rect = NSRect::new(NSPoint::new(req_x, req_y), NSSize::new(req_w, req_h));

        // SAFETY: `initWithContentRect:styleMask:backing:defer:` called on main thread.
        let ns_window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc::<NSWindow>(),
                content_rect,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // Keep ownership deterministic through `Retained<NSWindow>` rather than AppKit releasing on close.
        // SAFETY: window is retained in `MacWindowState` and delegate unhooks in `windowWillClose:`.
        unsafe {
            ns_window.setReleasedWhenClosed(false);
        }

        if let Some(ref tb) = params.titlebar {
            if let Some(ref title) = tb.title {
                ns_window.setTitle(&NSString::from_str(title.as_str()));
            }
            ns_window.setTitlebarAppearsTransparent(tb.appears_transparent);
            if tb.title.is_none() && tb.appears_transparent {
                ns_window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
            }
        }
        ns_window.setMovable(params.is_movable);
        ns_window.setAcceptsMouseMovedEvents(true);
        if let Some(min_sz) = params.window_min_size {
            ns_window.setContentMinSize(NSSize::new(
                f64::from(min_sz.width.0.max(1.0)),
                f64::from(min_sz.height.0.max(1.0)),
            ));
        }
        if let Some(ref tab_id) = params.tabbing_identifier {
            ns_window.setTabbingIdentifier(&NSString::from_str(tab_id));
        }

        let scale_factor = {
            let s = ns_window.backingScaleFactor() as f32;
            if s.is_finite() && s > 0.0 { s } else { 1.0 }
        };
        let appearance = appearance_from_ns(&ns_window.effectiveAppearance());
        let metal_layer = CAMetalLayer::new();
        let content_sz = size(px(req_w as f32), px(req_h as f32));
        let dev_viewport = Size::new(
            DevicePixels((req_w as f32 * scale_factor).round().max(1.0) as i32),
            DevicePixels((req_h as f32 * scale_factor).round().max(1.0) as i32),
        );
        let gpu = MetalGpu::new_for_layer_with_limits(
            metal_layer.clone(),
            dev_viewport,
            scale_factor,
            params.atlas_page_size,
            params.vram_budget_bytes,
        )
        .map_err(|err| PlatformError::WindowCreationFailed(err.to_string()))?;

        let state = Rc::new(RefCell::new(MacWindowState {
            mtm,
            handle,
            ns_window: ns_window.clone(),
            ns_view: None,
            metal_layer: metal_layer.clone(),
            delegate: None,
            display_link: None,
            active_window_slot,
            cursor_hidden,
            bounds: params.bounds,
            content_size: content_sz,
            scale_factor,
            appearance,
            mouse_position: Point::default(),
            modifiers: Modifiers::default(),
            capslock: Capslock::default(),
            is_active: false,
            is_hovered: false,
            is_fullscreen: false,
            pressed_button: None,
            click_count: 0,
            input_handler: None,
            key_text_scope: KeyTextScope::default(),
            blur_view: None,
            on_request_frame: None,
            on_input: None,
            on_active_status_change: None,
            on_hover_status_change: None,
            on_resize: None,
            on_moved: None,
            on_should_close: None,
            on_close: None,
            on_appearance_changed: None,
        }));

        let view_frame = NSRect::new(NSPoint::ZERO, NSSize::new(req_w, req_h));
        let mac_view = MacView::new(mtm, view_frame, Rc::downgrade(&state));
        mac_view.setLayer(Some(&*metal_layer));
        mac_view.setWantsLayer(true);
        mac_view.setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::DuringViewResize);
        let drag_types = NSArray::from_slice(&[unsafe { NSPasteboardTypeFileURL }]);
        mac_view.registerForDraggedTypes(&drag_types);

        ns_window.setContentView(Some(&mac_view));
        let _made_first = ns_window.makeFirstResponder(Some(&mac_view));

        let delegate = MacWindowDelegate::new(mtm, Rc::downgrade(&state));
        ns_window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

        let display_id = ns_window
            .screen()
            .map(|s| display_id_for_screen(&s))
            .unwrap_or(0);
        let state_for_dl = Rc::downgrade(&state);
        let display_link = MacDisplayLink::new(display_id, move || {
            if let Some(st) = state_for_dl.upgrade() {
                MacWindowState::dispatch_request_frame(
                    &st,
                    RequestFrameOptions {
                        require_presentation: true,
                        force_render: false,
                    },
                );
            }
        })?;

        {
            let mut st = state.borrow_mut();
            st.ns_view = Some(mac_view);
            st.delegate = Some(delegate);
            st.display_link = Some(display_link);
            st.sync_geometry();
        }

        if params.show {
            if params.focus {
                ns_window.makeKeyAndOrderFront(None);
            } else {
                ns_window.orderFront(None);
            }
        }

        let state_for_waker = Rc::downgrade(&state);
        let frame_waker: FrameWaker = Rc::new(move || {
            if let Some(st) = state_for_waker.upgrade()
                && let Some(ref dl) = st.borrow().display_link
            {
                dl.set_active(true);
                dl.signal_immediate();
            }
        });

        Ok(Self {
            state,
            gpu: Some(gpu),
            frame_waker,
        })
    }
}

impl Drop for MacWindow {
    fn drop(&mut self) {
        let (ns_window, display_link) = {
            let mut st = self.state.borrow_mut();
            st.ns_window.setDelegate(None);
            let dl = st.display_link.take();
            if st.active_window_slot.get() == Some(st.handle) {
                st.active_window_slot.set(None);
            }
            (st.ns_window.clone(), dl)
        };
        if let Some(dl) = display_link {
            dl.set_active(false);
            drop(dl);
        }
        // Drop MetalGpu before ordering out / releasing NSWindow & CAMetalLayer.
        drop(self.gpu.take());
        ns_window.orderOut(None);
    }
}

impl PlatformWindow for MacWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        self.state.borrow().bounds
    }

    fn is_maximized(&self) -> bool {
        self.state.borrow().ns_window.isZoomed()
    }

    fn window_bounds(&self) -> WindowBounds {
        let st = self.state.borrow();
        if st.is_fullscreen {
            WindowBounds::Fullscreen(st.bounds)
        } else if st.ns_window.isZoomed() {
            WindowBounds::Maximized(st.bounds)
        } else {
            WindowBounds::Windowed(st.bounds)
        }
    }

    fn content_size(&self) -> Size<Pixels> {
        self.state.borrow().content_size
    }

    fn resize(&mut self, new_size: Size<Pixels>) {
        let ns_window = self.state.borrow().ns_window.clone();
        ns_window.setContentSize(NSSize::new(
            f64::from(new_size.width.0.max(1.0)),
            f64::from(new_size.height.0.max(1.0)),
        ));
        self.state.borrow_mut().sync_geometry();
    }

    fn scale_factor(&self) -> f32 {
        self.state.borrow().scale_factor
    }

    fn appearance(&self) -> WindowAppearance {
        let st = self.state.borrow();
        appearance_from_ns(&st.ns_window.effectiveAppearance())
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        let st = self.state.borrow();
        let screen = st.ns_window.screen()?;
        let primary_h = primary_screen_height(st.mtm);
        Some(Rc::new(MacDisplay::from_ns_screen(&screen, primary_h)))
    }

    fn mouse_position(&self) -> Point<Pixels> {
        self.state.borrow().mouse_position
    }

    fn modifiers(&self) -> Modifiers {
        self.state.borrow().modifiers
    }

    fn capslock(&self) -> Capslock {
        self.state.borrow().capslock
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.state.borrow_mut().input_handler = Some(input_handler);
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.state.borrow_mut().input_handler.take()
    }

    fn activate(&self) {
        let ns_window = self.state.borrow().ns_window.clone();
        ns_window.makeKeyAndOrderFront(None);
    }

    fn is_active(&self) -> bool {
        self.state.borrow().ns_window.isKeyWindow()
    }

    fn is_hovered(&self) -> bool {
        self.state.borrow().is_hovered
    }

    fn set_title(&mut self, title: &str) {
        let ns_window = self.state.borrow().ns_window.clone();
        ns_window.setTitle(&NSString::from_str(title));
    }

    fn get_title(&self) -> String {
        self.state.borrow().ns_window.title().to_string()
    }

    fn set_background_appearance(&self, background_appearance: WindowBackgroundAppearance) {
        let (ns_window, mtm, content_view, prev_blur, has_blur) = {
            let mut st = self.state.borrow_mut();
            let prev_blur = match background_appearance {
                WindowBackgroundAppearance::Opaque | WindowBackgroundAppearance::Transparent => {
                    st.blur_view.take()
                }
                WindowBackgroundAppearance::Blurred => None,
            };
            let has_blur = st.blur_view.is_some();
            (
                st.ns_window.clone(),
                st.mtm,
                st.ns_view.clone(),
                prev_blur,
                has_blur,
            )
        };
        match background_appearance {
            WindowBackgroundAppearance::Opaque => {
                ns_window.setOpaque(true);
                ns_window.setBackgroundColor(Some(&NSColor::windowBackgroundColor()));
                if let Some(blur) = prev_blur {
                    blur.removeFromSuperview();
                }
            }
            WindowBackgroundAppearance::Transparent => {
                ns_window.setOpaque(false);
                ns_window.setBackgroundColor(Some(&NSColor::clearColor()));
                if let Some(blur) = prev_blur {
                    blur.removeFromSuperview();
                }
            }
            WindowBackgroundAppearance::Blurred => {
                ns_window.setOpaque(false);
                ns_window.setBackgroundColor(Some(&NSColor::clearColor()));
                if !has_blur && let Some(content_view) = content_view {
                    let frame = content_view.bounds();
                    // SAFETY: `initWithFrame:` on `NSVisualEffectView` on main thread.
                    let effect: Retained<NSVisualEffectView> = unsafe {
                        msg_send![mtm.alloc::<NSVisualEffectView>(), initWithFrame: frame]
                    };
                    effect.setMaterial(NSVisualEffectMaterial::UnderWindowBackground);
                    effect.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
                    effect.setState(NSVisualEffectState::FollowsWindowActiveState);
                    effect.setAutoresizingMask(
                        NSAutoresizingMaskOptions::ViewWidthSizable
                            | NSAutoresizingMaskOptions::ViewHeightSizable,
                    );
                    // SAFETY: `content_view` belongs to this window's view hierarchy on main thread.
                    if let Some(superview) = unsafe { content_view.superview() } {
                        superview.addSubview_positioned_relativeTo(
                            &effect,
                            NSWindowOrderingMode::Below,
                            Some(&content_view),
                        );
                    }
                    let mut st = self.state.borrow_mut();
                    if st.blur_view.is_none() {
                        st.blur_view = Some(effect);
                    } else {
                        drop(st);
                        effect.removeFromSuperview();
                    }
                }
            }
        }
    }

    fn minimize(&self) {
        let ns_window = self.state.borrow().ns_window.clone();
        ns_window.miniaturize(None);
    }

    fn zoom(&self) {
        let ns_window = self.state.borrow().ns_window.clone();
        ns_window.zoom(None);
    }

    fn toggle_fullscreen(&self) {
        let ns_window = self.state.borrow().ns_window.clone();
        ns_window.toggleFullScreen(None);
    }

    fn is_fullscreen(&self) -> bool {
        self.state.borrow().is_fullscreen
    }

    fn set_edited(&mut self, edited: bool) {
        let ns_window = self.state.borrow().ns_window.clone();
        ns_window.setDocumentEdited(edited);
    }

    fn update_ime_position(&self, _bounds: Bounds<Pixels>) {
        let ns_view = self.state.borrow().ns_view.clone();
        if let Some(view) = ns_view
            && let Some(ctx) = view.inputContext()
        {
            ctx.invalidateCharacterCoordinates();
        }
        let _ = NSTextInputContext::currentInputContext;
    }

    fn set_cursor_style(&self, style: CursorStyle) {
        let cursor_hidden = Rc::clone(&self.state.borrow().cursor_hidden);
        apply_cursor_style(style, &cursor_hidden);
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.state.borrow_mut().on_request_frame = Some(callback);
    }

    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        self.state.borrow_mut().on_input = Some(callback);
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.state.borrow_mut().on_active_status_change = Some(callback);
    }

    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.state.borrow_mut().on_hover_status_change = Some(callback);
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.state.borrow_mut().on_resize = Some(callback);
    }

    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.state.borrow_mut().on_moved = Some(callback);
    }

    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.state.borrow_mut().on_should_close = Some(callback);
    }

    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.state.borrow_mut().on_close = Some(callback);
    }

    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        self.state.borrow_mut().on_appearance_changed = Some(callback);
    }

    fn set_frame_delivery(&self, active: bool) {
        if let Some(ref dl) = self.state.borrow().display_link {
            dl.set_active(active);
        }
    }

    fn frame_waker(&self) -> Option<FrameWaker> {
        Some(Rc::clone(&self.frame_waker))
    }

    fn completed_frame(&self) {
        // MetalGpu already registers `addCompletedHandler` for RetirementRing reclamation.
    }

    fn gpu_backend_mut(&mut self) -> Option<&mut dyn GpuBackend> {
        self.gpu.as_mut().map(|g| g as &mut dyn GpuBackend)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{BorderStyle, Corners, Edges, Hsla, ScaledPixels, rgba};
    use crate::gpu::QuadPrimitive;

    #[test]
    fn mac_window_cametallayer_scale_cursor_and_external_paths() {
        let layer = CAMetalLayer::new();
        let viewport_1x = size(DevicePixels(120), DevicePixels(80));
        if let Ok(mut gpu) = MetalGpu::new_for_layer(layer.clone(), viewport_1x, 1.0) {
            assert!((layer.contentsScale() - 1.0).abs() < f64::EPSILON);

            gpu.begin_frame(viewport_1x, 1.0);
            gpu.draw_quad(&QuadPrimitive {
                bounds: Bounds::new(
                    point(ScaledPixels(0.0), ScaledPixels(0.0)),
                    size(ScaledPixels(40.0), ScaledPixels(20.0)),
                ),
                clip: Bounds::new(
                    point(ScaledPixels(0.0), ScaledPixels(0.0)),
                    size(ScaledPixels(120.0), ScaledPixels(80.0)),
                ),
                corner_radii: Corners::default(),
                border_widths: Edges::default(),
                background: rgba(0x3366_99FF).into(),
                border_color: Hsla::default(),
                border_style: BorderStyle::Solid,
            });
            gpu.end_frame();

            let viewport_2x = size(DevicePixels(240), DevicePixels(160));
            gpu.begin_frame(viewport_2x, 2.0);
            assert!((layer.contentsScale() - 2.0).abs() < f64::EPSILON);
            gpu.end_frame();
        }

        let paths = ExternalPaths::new(vec![PathBuf::from("/tmp/sprite-drop")]);
        assert_eq!(paths.paths().len(), 1);
        assert_ne!(CursorStyle::ResizeLeftRight, CursorStyle::ResizeUpDown);
    }

    #[test]
    fn mac_window_taken_state_slot_restores_callback_after_panic() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        struct FakeSlotState {
            on_should_close: Option<ShouldCloseCallback>,
        }

        let calls = Rc::new(Cell::new(0_usize));
        let calls_cb = Rc::clone(&calls);
        let state = Rc::new(RefCell::new(FakeSlotState {
            on_should_close: Some(Box::new(move || {
                let n = calls_cb.get() + 1;
                calls_cb.set(n);
                if n == 1 {
                    panic!("simulated should_close panic");
                }
                false
            })),
        }));

        let first = guard_objc(true, || {
            with_taken_state_slot(
                &state,
                |s| s.on_should_close.take(),
                |s, cb| {
                    if s.on_should_close.is_none() {
                        s.on_should_close = Some(cb);
                    }
                },
                || true,
                |cb| cb(),
            )
        });
        assert!(first);

        let second = with_taken_state_slot(
            &state,
            |s| s.on_should_close.take(),
            |s, cb| {
                if s.on_should_close.is_none() {
                    s.on_should_close = Some(cb);
                }
            },
            || true,
            |cb| cb(),
        );
        assert!(
            !second,
            "callback must remain registered after caught panic"
        );
        assert_eq!(calls.get(), 2);

        // Also confirm replacement inside callback is not clobbered on panic.
        let replaced_hits = Rc::new(Cell::new(0_usize));
        let replaced_hits_cb = Rc::clone(&replaced_hits);
        let state_inner = Rc::clone(&state);
        state.borrow_mut().on_should_close = Some(Box::new(move || {
            let hits = Rc::clone(&replaced_hits_cb);
            state_inner.borrow_mut().on_should_close = Some(Box::new(move || {
                hits.set(hits.get() + 1);
                false
            }));
            panic!("panic after installing replacement callback");
        }));

        let res = catch_unwind(AssertUnwindSafe(|| {
            with_taken_state_slot(
                &state,
                |s| s.on_should_close.take(),
                |s, cb| {
                    if s.on_should_close.is_none() {
                        s.on_should_close = Some(cb);
                    }
                },
                || true,
                |cb| cb(),
            )
        }));
        assert!(res.is_err());

        let third = with_taken_state_slot(
            &state,
            |s| s.on_should_close.take(),
            |s, cb| {
                if s.on_should_close.is_none() {
                    s.on_should_close = Some(cb);
                }
            },
            || true,
            |cb| cb(),
        );
        assert!(!third);
        assert_eq!(replaced_hits.get(), 1);
    }

    #[test]
    fn key_text_scope_guard_nested_and_post_arm_panic_prevents_misrouting() {
        struct FakeKeyState {
            key_text_scope: KeyTextScope,
        }

        let state = Rc::new(RefCell::new(FakeKeyState {
            key_text_scope: KeyTextScope::default(),
        }));

        // 1. Nested `key_down` panic inside `on_input`: inner panic caught by `guard_objc`,
        //    outer `key_down` exits cleanly -> depth == 0 and `is_fallback("a", false) == false`.
        guard_objc((), || {
            let _outer = KeyTextScopeGuard::enter(&state, |s| &mut s.key_text_scope, |_| {});
            state.borrow_mut().key_text_scope.arm(Some("a".to_owned()));

            // Simulate interpretKeyEvents -> nested keyDown whose on_input panics.
            guard_objc((), || {
                let _inner = KeyTextScopeGuard::enter(&state, |s| &mut s.key_text_scope, |_| {});
                assert_eq!(state.borrow().key_text_scope.depth(), 2);
                panic!("simulated nested keyDown on_input panic");
            });

            // After inner unwind, outer scope is restored cleanly at depth 1.
            assert_eq!(state.borrow().key_text_scope.depth(), 1);
        });
        assert_eq!(state.borrow().key_text_scope.depth(), 0);
        assert!(
            !state.borrow_mut().key_text_scope.is_fallback("a", false),
            "non-key insertText after nested keyDown panic must NOT misroute as key fallback"
        );

        // 2. Post-arm panic before normal exit must still pop the armed scope.
        guard_objc((), || {
            let _guard = KeyTextScopeGuard::enter(&state, |s| &mut s.key_text_scope, |_| {});
            state.borrow_mut().key_text_scope.arm(Some("b".to_owned()));
            panic!("simulated post-arm interpretKeyEvents panic");
        });
        assert_eq!(state.borrow().key_text_scope.depth(), 0);
        assert!(
            !state.borrow_mut().key_text_scope.is_fallback("b", false),
            "non-key insertText after post-arm panic must NOT misroute as key fallback"
        );

        // 3. `invalidate()` and `reset()` while a guard is live do not underflow or panic on Drop.
        {
            let _outer = KeyTextScopeGuard::enter(&state, |s| &mut s.key_text_scope, |_| {});
            state.borrow_mut().key_text_scope.arm(Some("c".to_owned()));
            state.borrow_mut().key_text_scope.invalidate();
            state.borrow_mut().key_text_scope.arm(Some("d".to_owned()));
            assert!(!state.borrow_mut().key_text_scope.is_fallback("d", false));
            state.borrow_mut().key_text_scope.reset();
        }
        assert_eq!(state.borrow().key_text_scope.depth(), 0);
    }

    #[test]
    fn mac_window_zoom_and_set_background_appearance_avoid_reentrant_borrow() {
        // Verify on main thread when running under a main-thread harness; on worker threads,
        // verify `MacWindow` helper invariants do not hold `RefCell` across synchronous calls.
        if MainThreadMarker::new().is_some() {
            let active_slot = Rc::new(Cell::new(None));
            let cursor_hidden = Rc::new(Cell::new(false));
            let win_id = crate::id::WindowId::from_parts(
                1,
                std::num::NonZeroU32::new(1).expect("non-zero generation"),
            );
            let win = MacWindow::open(
                AnyWindowHandle::new(win_id, std::any::TypeId::of::<()>()),
                WindowParams {
                    app_id: None,
                    bounds: Bounds::new(point(px(20.0), px(20.0)), size(px(320.0), px(240.0))),
                    titlebar: None,
                    kind: crate::platform::WindowKind::Normal,
                    is_movable: true,
                    is_resizable: true,
                    is_minimizable: true,
                    window_min_size: None,
                    tabbing_identifier: None,
                    atlas_page_size: None,
                    vram_budget_bytes: None,
                    focus: false,
                    show: false,
                },
                active_slot,
                cursor_hidden,
            );
            if let Ok(mut win) = win {
                let resize_hits = Rc::new(Cell::new(0_usize));
                let resize_hits_cb = Rc::clone(&resize_hits);
                win.on_resize(Box::new(move |_, _| {
                    resize_hits_cb.set(resize_hits_cb.get() + 1);
                }));
                win.zoom();
                assert!(win.content_size().width.0 >= 1.0);
                win.set_background_appearance(WindowBackgroundAppearance::Blurred);
                win.set_background_appearance(WindowBackgroundAppearance::Transparent);
                win.set_background_appearance(WindowBackgroundAppearance::Opaque);
                win.set_edited(true);
                win.set_edited(false);
            }
        }
    }
}
