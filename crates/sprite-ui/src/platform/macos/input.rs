//! macOS `NSEvent` translation and `NSTextInputClient` IME helpers.

use std::ops::Range;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSClearLineFunctionKey, NSDeleteFunctionKey, NSDownArrowFunctionKey, NSEndFunctionKey, NSEvent,
    NSEventModifierFlags, NSEventPhase, NSF1FunctionKey, NSF35FunctionKey, NSHelpFunctionKey,
    NSHomeFunctionKey, NSInsertFunctionKey, NSLeftArrowFunctionKey, NSPageDownFunctionKey,
    NSPageUpFunctionKey, NSRightArrowFunctionKey, NSUpArrowFunctionKey, NSView, NSWindow,
};
use objc2_foundation::{
    NSAttributedString, NSInteger, NSNotFound, NSPoint, NSRange, NSRect, NSSize, NSString,
    NSUInteger,
};

use crate::geometry::{Pixels, Point, point, px};
use crate::input::{
    Capslock, Keystroke, Modifiers, MouseButton, NavigationDirection, PlatformInputHandler,
    RawKeyInput, ScrollDelta, TouchPhase, checked_utf16_range, normalize_keystroke,
};

/// Translates `NSEventModifierFlags` into [`Modifiers`].
pub(crate) fn parse_modifiers(flags: NSEventModifierFlags) -> Modifiers {
    Modifiers {
        control: flags.contains(NSEventModifierFlags::Control),
        alt: flags.contains(NSEventModifierFlags::Option),
        shift: flags.contains(NSEventModifierFlags::Shift),
        platform: flags.contains(NSEventModifierFlags::Command),
        function: flags.contains(NSEventModifierFlags::Function),
    }
}

/// Translates `NSEventModifierFlags` into [`Capslock`].
pub(crate) fn parse_capslock(flags: NSEventModifierFlags) -> Capslock {
    Capslock {
        on: flags.contains(NSEventModifierFlags::CapsLock),
    }
}

const FUNCTION_KEY_NAMES: [&str; 35] = [
    "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12", "f13", "f14", "f15",
    "f16", "f17", "f18", "f19", "f20", "f21", "f22", "f23", "f24", "f25", "f26", "f27", "f28",
    "f29", "f30", "f31", "f32", "f33", "f34", "f35",
];

fn map_macos_keycode(key_code: u16) -> Option<&'static str> {
    match key_code {
        36 | 76 => Some("enter"),
        48 => Some("tab"),
        49 => Some("space"),
        51 => Some("backspace"),
        53 => Some("escape"),
        71 => Some("clear"),
        114 => Some("insert"),
        115 => Some("home"),
        116 => Some("pageup"),
        117 => Some("delete"),
        119 => Some("end"),
        121 => Some("pagedown"),
        123 => Some("left"),
        124 => Some("right"),
        125 => Some("down"),
        126 => Some("up"),
        122 => Some("f1"),
        120 => Some("f2"),
        99 => Some("f3"),
        118 => Some("f4"),
        96 => Some("f5"),
        97 => Some("f6"),
        98 => Some("f7"),
        100 => Some("f8"),
        101 => Some("f9"),
        109 => Some("f10"),
        103 => Some("f11"),
        111 => Some("f12"),
        _ => None,
    }
}

fn is_macos_function_keycode(key_code: u16) -> bool {
    matches!(
        key_code,
        71 | 114
            | 115
            | 116
            | 117
            | 119
            | 121
            | 123
            | 124
            | 125
            | 126
            | 122
            | 120
            | 99
            | 118
            | 96
            | 97
            | 98
            | 100
            | 101
            | 109
            | 103
            | 111
    )
}

fn map_special_key(code: u32) -> Option<&'static str> {
    match code {
        0x20 => Some("space"),
        0x09 | 0x19 => Some("tab"),
        0x0D | 0x0A | 0x03 => Some("enter"),
        0x08 | 0x7F => Some("backspace"),
        0x1B => Some("escape"),
        0x1E => Some("up"),
        0x1F => Some("down"),
        0x1C => Some("left"),
        0x1D => Some("right"),
        x if x == NSUpArrowFunctionKey => Some("up"),
        x if x == NSDownArrowFunctionKey => Some("down"),
        x if x == NSLeftArrowFunctionKey => Some("left"),
        x if x == NSRightArrowFunctionKey => Some("right"),
        x if (NSF1FunctionKey..=NSF35FunctionKey).contains(&x) => FUNCTION_KEY_NAMES
            .get((x - NSF1FunctionKey) as usize)
            .copied(),
        x if x == NSDeleteFunctionKey => Some("delete"),
        x if x == NSHomeFunctionKey => Some("home"),
        x if x == NSEndFunctionKey => Some("end"),
        x if x == NSPageUpFunctionKey => Some("pageup"),
        x if x == NSPageDownFunctionKey => Some("pagedown"),
        x if x == NSInsertFunctionKey || x == NSHelpFunctionKey => Some("insert"),
        x if x == NSClearLineFunctionKey => Some("clear"),
        _ => None,
    }
}

/// Translates an AppKit key event into a `sprite-ui` [`Keystroke`].
pub(crate) fn parse_keystroke(event: &NSEvent) -> Keystroke {
    let key_code = event.keyCode();
    let flags = event.modifierFlags();
    let ignoring_modifiers = event
        .charactersIgnoringModifiers()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let unmodified = event
        .charactersByApplyingModifiers(NSEventModifierFlags::empty())
        .map(|s| s.to_string())
        .unwrap_or_default();
    let with_shift = event
        .charactersByApplyingModifiers(NSEventModifierFlags::Shift)
        .map(|s| s.to_string())
        .unwrap_or_default();
    let characters = event
        .characters()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let printable_flags = flags
        & (NSEventModifierFlags::Shift
            | NSEventModifierFlags::Option
            | NSEventModifierFlags::CapsLock);
    let printable = event
        .charactersByApplyingModifiers(printable_flags)
        .map(|s| s.to_string());
    parse_keystroke_parts(
        Some(key_code),
        flags,
        ignoring_modifiers,
        unmodified,
        with_shift,
        characters,
        printable,
    )
}

fn parse_keystroke_parts(
    key_code: Option<u16>,
    flags: NSEventModifierFlags,
    ignoring_modifiers: String,
    unmodified: String,
    with_shift: String,
    characters: String,
    printable: Option<String>,
) -> Keystroke {
    let mut modifiers = parse_modifiers(flags);

    let first_code = ignoring_modifiers
        .chars()
        .next()
        .or_else(|| unmodified.chars().next())
        .or_else(|| characters.chars().next())
        .map(u32::from);

    if key_code.is_some_and(is_macos_function_keycode)
        || first_code
            .is_some_and(|code| (0x1C..=0x1F).contains(&code) || (0xF700..=0xF8FF).contains(&code))
    {
        modifiers.function = false;
    }

    let named_key = key_code
        .and_then(map_macos_keycode)
        .or_else(|| first_code.and_then(map_special_key));

    normalize_keystroke(RawKeyInput {
        modifiers,
        named_key,
        unmodified: &unmodified,
        with_shift: &with_shift,
        characters: &characters,
        printable: printable.as_deref(),
    })
}

/// Converts an AppKit `NSEvent::buttonNumber` to a [`MouseButton`].
pub(crate) fn mouse_button_from_number(button_number: NSInteger) -> Option<MouseButton> {
    match button_number {
        0 => Some(MouseButton::Left),
        1 => Some(MouseButton::Right),
        2 => Some(MouseButton::Middle),
        3 => Some(MouseButton::Navigate(NavigationDirection::Back)),
        4 => Some(MouseButton::Navigate(NavigationDirection::Forward)),
        _ => None,
    }
}

/// Converts an event's window location into flipped `NSView` logical coordinates.
pub(crate) fn view_point_from_event(event: &NSEvent, view: &NSView) -> Point<Pixels> {
    let win_pt = event.locationInWindow();
    let local = view.convertPoint_fromView(win_pt, None);
    point(px(local.x as f32), px(local.y as f32))
}

/// Converts AppKit `NSEvent::phase` / `momentumPhase` to [`TouchPhase`].
pub(crate) fn touch_phase_from_event(event: &NSEvent) -> TouchPhase {
    let phase = event.phase();
    if phase.contains(NSEventPhase::Began) || phase.contains(NSEventPhase::MayBegin) {
        return TouchPhase::Started;
    }
    if phase.contains(NSEventPhase::Ended) || phase.contains(NSEventPhase::Cancelled) {
        return TouchPhase::Ended;
    }
    if phase.contains(NSEventPhase::Changed) || phase.contains(NSEventPhase::Stationary) {
        return TouchPhase::Moved;
    }
    let momentum = event.momentumPhase();
    if momentum.contains(NSEventPhase::Ended) || momentum.contains(NSEventPhase::Cancelled) {
        return TouchPhase::Ended;
    }
    TouchPhase::Moved
}

/// Converts AppKit scroll wheel deltas to [`ScrollDelta`].
pub(crate) fn translate_scroll_delta(event: &NSEvent) -> ScrollDelta {
    let dx = event.scrollingDeltaX() as f32;
    let dy = event.scrollingDeltaY() as f32;
    if event.hasPreciseScrollingDeltas() {
        ScrollDelta::Pixels(point(px(dx), px(dy)))
    } else {
        ScrollDelta::Lines(point(dx, dy))
    }
}

/// Extracts UTF-8 text from an Objective-C `NSString` or `NSAttributedString`.
pub(crate) fn ns_string_from_any(obj: &AnyObject) -> Option<String> {
    if let Some(attr) = obj.downcast_ref::<NSAttributedString>() {
        Some(attr.string().to_string())
    } else {
        obj.downcast_ref::<NSString>().map(ToString::to_string)
    }
}

/// Converts an AppKit `NSRange` (`NSNotFound` -> `None`) into a checked UTF-16 `Range<usize>`.
pub(crate) fn ns_range_to_utf16_opt(range: NSRange) -> Option<Range<usize>> {
    if range.location == NSNotFound as NSUInteger {
        return None;
    }
    checked_utf16_range(range.location, range.length)
}

/// Converts an optional UTF-16 `Range<usize>` into an AppKit `NSRange` (`None` -> `NSNotFound`).
pub(crate) fn utf16_opt_to_ns_range(range: Option<Range<usize>>) -> NSRange {
    match range {
        Some(r) => NSRange::new(r.start, r.end.saturating_sub(r.start)),
        None => NSRange::new(NSNotFound as NSUInteger, 0),
    }
}

/// Converts flipped view bounds in logical pixels into macOS screen coordinates for IME popups.
pub(crate) fn ime_screen_rect(
    ns_window: &NSWindow,
    view: &NSView,
    bounds: crate::geometry::Bounds<Pixels>,
) -> NSRect {
    let local_rect = NSRect::new(
        NSPoint::new(f64::from(bounds.origin.x.0), f64::from(bounds.origin.y.0)),
        NSSize::new(
            f64::from(bounds.size.width.0.max(1.0)),
            f64::from(bounds.size.height.0.max(1.0)),
        ),
    );
    let win_rect = view.convertRect_toView(local_rect, None);
    ns_window.convertRectToScreen(win_rect)
}

/// Converts a macOS screen-space point into flipped view coordinates for `characterIndexForPoint:`.
pub(crate) fn ime_view_point(
    ns_window: &NSWindow,
    view: &NSView,
    screen_point: NSPoint,
) -> Point<Pixels> {
    let win_pt = ns_window.convertPointFromScreen(screen_point);
    let local_pt = view.convertPoint_fromView(win_pt, None);
    point(px(local_pt.x as f32), px(local_pt.y as f32))
}

/// Builds an `NSAttributedString` from UTF-8 text.
pub(crate) fn attributed_string_from_str(text: &str) -> Retained<NSAttributedString> {
    let ns_str = NSString::from_str(text);
    NSAttributedString::from_nsstring(&ns_str)
}

/// Writes `range` into `actual_range` pointer if non-null.
///
/// # Safety
/// `actual_range` must be null or point to a valid writable `NSRange`.
pub(crate) unsafe fn write_actual_range(actual_range: *mut NSRange, range: NSRange) {
    if !actual_range.is_null() {
        // SAFETY: caller guarantees `actual_range` is valid when non-null.
        unsafe {
            *actual_range = range;
        }
    }
}

/// Invokes a closure with take-and-restore semantics on `handler_slot` so no `RefCell`
/// borrow is held across `PlatformInputHandler` re-entrant callbacks, using an RAII `Drop`
/// guard so the handler is restored even if `f` panics.
pub(crate) fn with_taken_input_handler<R>(
    take: impl FnOnce() -> Option<PlatformInputHandler>,
    restore: impl FnOnce(PlatformInputHandler),
    f: impl FnOnce(&mut PlatformInputHandler) -> R,
) -> Option<R> {
    struct Guard<F: FnOnce(PlatformInputHandler)> {
        handler: Option<PlatformInputHandler>,
        restore: Option<F>,
    }

    impl<F: FnOnce(PlatformInputHandler)> Drop for Guard<F> {
        fn drop(&mut self) {
            if let (Some(handler), Some(restore)) = (self.handler.take(), self.restore.take()) {
                restore(handler);
            }
        }
    }

    let handler = take()?;
    let mut guard = Guard {
        handler: Some(handler),
        restore: Some(restore),
    };
    let handler_ref = guard.handler.as_mut()?;
    Some(f(handler_ref))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ime_nsrange_notfound_and_overflow_safety() {
        let not_found = NSRange::new(NSNotFound as NSUInteger, 0);
        assert_eq!(ns_range_to_utf16_opt(not_found), None);
        assert_eq!(utf16_opt_to_ns_range(None), not_found);

        let valid = NSRange::new(2, 5);
        assert_eq!(ns_range_to_utf16_opt(valid), Some(2..7));
        assert_eq!(utf16_opt_to_ns_range(Some(2..7)), valid);

        let overflow = NSRange::new(usize::MAX - 1, 10);
        assert_eq!(ns_range_to_utf16_opt(overflow), None);
    }

    #[test]
    fn macos_keycode_table_covers_special_nav_and_function_keys() {
        let cases = [
            (36, "enter"),
            (76, "enter"),
            (48, "tab"),
            (49, "space"),
            (51, "backspace"),
            (53, "escape"),
            (71, "clear"),
            (114, "insert"),
            (115, "home"),
            (116, "pageup"),
            (117, "delete"),
            (119, "end"),
            (121, "pagedown"),
            (123, "left"),
            (124, "right"),
            (125, "down"),
            (126, "up"),
            (122, "f1"),
            (120, "f2"),
            (99, "f3"),
            (118, "f4"),
            (96, "f5"),
            (97, "f6"),
            (98, "f7"),
            (100, "f8"),
            (101, "f9"),
            (109, "f10"),
            (103, "f11"),
            (111, "f12"),
        ];
        for (code, expected) in cases {
            assert_eq!(
                map_macos_keycode(code),
                Some(expected),
                "keycode {code} should map to {expected}"
            );
        }
        assert_eq!(map_macos_keycode(0), None);
        assert_eq!(map_macos_keycode(17), None);
    }

    #[test]
    fn special_key_mapping_and_buttons() {
        assert_eq!(map_special_key(0x20), Some("space"));
        assert_eq!(map_special_key(0x09), Some("tab"));
        assert_eq!(map_special_key(0x0D), Some("enter"));
        assert_eq!(map_special_key(0x08), Some("backspace"));
        assert_eq!(map_special_key(0x7F), Some("backspace"));
        assert_eq!(map_special_key(0x1B), Some("escape"));
        assert_eq!(map_special_key(0x1E), Some("up"));
        assert_eq!(map_special_key(0x1F), Some("down"));
        assert_eq!(map_special_key(0x1C), Some("left"));
        assert_eq!(map_special_key(0x1D), Some("right"));
        assert_eq!(map_special_key(NSUpArrowFunctionKey), Some("up"));
        assert_eq!(map_special_key(NSF1FunctionKey), Some("f1"));
        assert_eq!(map_special_key(NSF35FunctionKey), Some("f35"));
        assert_eq!(map_special_key(NSDeleteFunctionKey), Some("delete"));
        assert_eq!(map_special_key(NSHelpFunctionKey), Some("insert"));

        assert_eq!(mouse_button_from_number(0), Some(MouseButton::Left));
        assert_eq!(mouse_button_from_number(1), Some(MouseButton::Right));
        assert_eq!(mouse_button_from_number(2), Some(MouseButton::Middle));
        assert_eq!(
            mouse_button_from_number(3),
            Some(MouseButton::Navigate(NavigationDirection::Back))
        );
        assert_eq!(
            mouse_button_from_number(4),
            Some(MouseButton::Navigate(NavigationDirection::Forward))
        );
        assert_eq!(mouse_button_from_number(99), None);
    }

    #[test]
    fn parse_keystroke_handles_real_macos_arrows_backspace_and_shortcuts() {
        // Hardware keycode-first: arrow & F-key keycodes resolve directly and clear `function`
        // even when character strings are empty or non-standard.
        let fn_flags = NSEventModifierFlags::Function | NSEventModifierFlags::NumericPad;
        for (keycode, expected) in [
            (126, "up"),
            (125, "down"),
            (123, "left"),
            (124, "right"),
            (115, "home"),
            (119, "end"),
            (116, "pageup"),
            (121, "pagedown"),
            (117, "delete"),
            (122, "f1"),
            (111, "f12"),
        ] {
            let ks = parse_keystroke_parts(
                Some(keycode),
                fn_flags,
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                None,
            );
            assert_eq!(ks.key, expected);
            assert!(
                !ks.modifiers.function,
                "keycode {keycode} ({expected}) must clear function flag"
            );
            assert_eq!(ks.key_char, None);
        }

        // Character-code fallback when key_code is None: macOS arrow keys carry Function | NumericPad.
        let arrow_flags = NSEventModifierFlags::Function | NSEventModifierFlags::NumericPad;
        for (ignoring, unmodified, expected) in [
            ("\u{f700}", "\u{1e}", "up"),
            ("\u{f701}", "\u{1f}", "down"),
            ("\u{f702}", "\u{1c}", "left"),
            ("\u{f703}", "\u{1d}", "right"),
            ("", "\u{1e}", "up"),
        ] {
            let ks = parse_keystroke_parts(
                None,
                arrow_flags,
                ignoring.to_owned(),
                unmodified.to_owned(),
                unmodified.to_owned(),
                ignoring.to_owned(),
                Some(unmodified.to_owned()),
            );
            assert_eq!(ks.key, expected);
            assert!(
                !ks.modifiers.function,
                "{expected} must clear function flag"
            );
            assert_eq!(ks.key_char, None);
        }

        // Backspace via hardware keycode 51 and via fallback characters.
        let ks_bs_hw = parse_keystroke_parts(
            Some(51),
            NSEventModifierFlags::empty(),
            "\u{7f}".to_owned(),
            "\u{08}".to_owned(),
            "\u{08}".to_owned(),
            "\u{7f}".to_owned(),
            Some("\u{08}".to_owned()),
        );
        assert_eq!(ks_bs_hw.key, "backspace");
        assert_eq!(ks_bs_hw.key_char, None);

        for (ignoring, unmodified) in [("\u{7f}", "\u{08}"), ("", "\u{08}")] {
            let ks = parse_keystroke_parts(
                None,
                NSEventModifierFlags::empty(),
                ignoring.to_owned(),
                unmodified.to_owned(),
                unmodified.to_owned(),
                "\u{7f}".to_owned(),
                Some(unmodified.to_owned()),
            );
            assert_eq!(ks.key, "backspace");
            assert_eq!(ks.key_char, None);
        }

        // Space vs Ctrl+Space via hardware keycode 49.
        let ks_space = parse_keystroke_parts(
            Some(49),
            NSEventModifierFlags::empty(),
            " ".to_owned(),
            " ".to_owned(),
            " ".to_owned(),
            " ".to_owned(),
            Some(" ".to_owned()),
        );
        assert_eq!(ks_space.key, "space");
        assert_eq!(ks_space.key_char.as_deref(), Some(" "));

        let ks_ctrl_space = parse_keystroke_parts(
            Some(49),
            NSEventModifierFlags::Control,
            " ".to_owned(),
            " ".to_owned(),
            " ".to_owned(),
            "\0".to_owned(),
            Some(" ".to_owned()),
        );
        assert_eq!(ks_ctrl_space.key, "space");
        assert!(ks_ctrl_space.modifiers.control);
        assert_eq!(ks_ctrl_space.key_char, None);

        // Shift+Tab via hardware keycode 48 preserves shift.
        let ks_shift_tab = parse_keystroke_parts(
            Some(48),
            NSEventModifierFlags::Shift,
            "\u{19}".to_owned(),
            "\t".to_owned(),
            "\u{19}".to_owned(),
            "\u{19}".to_owned(),
            Some("\u{19}".to_owned()),
        );
        assert_eq!(ks_shift_tab.key, "tab");
        assert!(ks_shift_tab.modifiers.shift);
        assert_eq!(ks_shift_tab.key_char, None);

        // Ctrl+Shift+T preserves shift on ASCII letters (NewTab).
        let ctrl_shift = NSEventModifierFlags::Control | NSEventModifierFlags::Shift;
        let ks_cst = parse_keystroke_parts(
            Some(17),
            ctrl_shift,
            "T".to_owned(),
            "t".to_owned(),
            "T".to_owned(),
            "\u{14}".to_owned(),
            Some("T".to_owned()),
        );
        assert_eq!(ks_cst.key, "t");
        assert!(ks_cst.modifiers.control);
        assert!(ks_cst.modifiers.shift);

        // Ctrl+Shift+- clears shift and reports shifted punctuation "_" (FontSmaller).
        let ks_minus = parse_keystroke_parts(
            Some(27),
            ctrl_shift,
            "_".to_owned(),
            "-".to_owned(),
            "_".to_owned(),
            "\u{1f}".to_owned(),
            Some("_".to_owned()),
        );
        assert_eq!(ks_minus.key, "_");
        assert!(ks_minus.modifiers.control);
        assert!(!ks_minus.modifiers.shift);

        // Cmd+V produces platform=true, key="v".
        let ks_cv = parse_keystroke_parts(
            Some(9),
            NSEventModifierFlags::Command,
            "v".to_owned(),
            "v".to_owned(),
            "V".to_owned(),
            "v".to_owned(),
            Some("v".to_owned()),
        );
        assert_eq!(ks_cv.key, "v");
        assert!(ks_cv.modifiers.platform);
        assert!(!ks_cv.modifiers.control);
        assert!(!ks_cv.modifiers.shift);
    }

    #[test]
    fn ns_string_and_attributed_string_extraction() {
        let s = NSString::from_str("hello🦀");
        let obj: &AnyObject = s.as_ref();
        assert_eq!(ns_string_from_any(obj).as_deref(), Some("hello🦀"));

        let attr = attributed_string_from_str("日本語");
        let attr_obj: &AnyObject = attr.as_ref();
        assert_eq!(ns_string_from_any(attr_obj).as_deref(), Some("日本語"));
    }

    #[test]
    fn with_taken_input_handler_restores_on_panic_without_clobbering_new_handler() {
        use std::cell::RefCell;
        use std::panic::{AssertUnwindSafe, catch_unwind};
        use std::rc::Rc;

        use crate::app::{App, AppContext as _, Context};
        use crate::element::IntoElement;
        use crate::geometry::Bounds;
        use crate::input::{InputHandler, UTF16Selection};
        use crate::platform::{HeadlessPlatform, WindowOptions};
        use crate::view::Render;
        use crate::widgets::div;
        use crate::window::Window;

        struct EmptyRoot;
        impl Render for EmptyRoot {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div()
            }
        }

        struct TaggedHandler(&'static str);
        impl InputHandler for TaggedHandler {
            fn selected_text_range(
                &mut self,
                _ignore_disabled_input: bool,
                _window: &mut Window,
                _cx: &mut App,
            ) -> Option<UTF16Selection> {
                None
            }
            fn marked_text_range(
                &mut self,
                _window: &mut Window,
                _cx: &mut App,
            ) -> Option<std::ops::Range<usize>> {
                None
            }
            fn unmark_text(&mut self, _window: &mut Window, _cx: &mut App) {}
            fn replace_text_in_range(
                &mut self,
                _replacement_range: Option<std::ops::Range<usize>>,
                _text: &str,
                _window: &mut Window,
                _cx: &mut App,
            ) {
            }
            fn replace_and_mark_text_in_range(
                &mut self,
                _range_utf16: Option<std::ops::Range<usize>>,
                _new_text: &str,
                _new_selected_range: Option<std::ops::Range<usize>>,
                _window: &mut Window,
                _cx: &mut App,
            ) {
            }
            fn bounds_for_range(
                &mut self,
                _range_utf16: std::ops::Range<usize>,
                _window: &mut Window,
                _cx: &mut App,
            ) -> Option<Bounds<Pixels>> {
                None
            }
            fn character_index_for_point(
                &mut self,
                _point: Point<Pixels>,
                _window: &mut Window,
                _cx: &mut App,
            ) -> Option<usize> {
                None
            }
            fn text_for_range(
                &mut self,
                _range_utf16: std::ops::Range<usize>,
                _adjusted_range: &mut Option<std::ops::Range<usize>>,
                _window: &mut Window,
                _cx: &mut App,
            ) -> Option<String> {
                Some(self.0.to_owned())
            }
        }

        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let async_win_cx = {
            let mut app = app_cell.borrow_mut();
            let win = app
                .open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyRoot))
                .unwrap();
            win.into_any()
                .update(&mut *app, |_, window, cx| window.to_async(cx))
                .unwrap()
        };

        let slot = Rc::new(RefCell::new(Some(PlatformInputHandler::new(
            async_win_cx.clone(),
            Box::new(TaggedHandler("original")),
        ))));

        // Case 1: panic restores original handler into empty slot.
        let res1 = catch_unwind(AssertUnwindSafe(|| {
            let _ = with_taken_input_handler(
                || slot.borrow_mut().take(),
                |h| {
                    let mut st = slot.borrow_mut();
                    if st.is_none() {
                        st.replace(h);
                    }
                },
                |_| panic!("simulated IME handler panic"),
            );
        }));
        assert!(res1.is_err());
        let mut adjusted = None;
        let restored_tag = with_taken_input_handler(
            || slot.borrow_mut().take(),
            |h| {
                let mut st = slot.borrow_mut();
                if st.is_none() {
                    st.replace(h);
                }
            },
            |h| h.text_for_range(0..1, &mut adjusted),
        )
        .flatten();
        assert_eq!(restored_tag.as_deref(), Some("original"));

        // Case 2: if a new handler was installed before panicking, restore does not clobber it.
        let res2 = catch_unwind(AssertUnwindSafe(|| {
            let _ = with_taken_input_handler(
                || slot.borrow_mut().take(),
                |h| {
                    let mut st = slot.borrow_mut();
                    if st.is_none() {
                        st.replace(h);
                    }
                },
                |_| {
                    *slot.borrow_mut() = Some(PlatformInputHandler::new(
                        async_win_cx.clone(),
                        Box::new(TaggedHandler("newest")),
                    ));
                    panic!("simulated panic after draw installed new handler");
                },
            );
        }));
        assert!(res2.is_err());
        let newest_tag = with_taken_input_handler(
            || slot.borrow_mut().take(),
            |h| {
                let mut st = slot.borrow_mut();
                if st.is_none() {
                    st.replace(h);
                }
            },
            |h| h.text_for_range(0..1, &mut adjusted),
        )
        .flatten();
        assert_eq!(newest_tag.as_deref(), Some("newest"));
    }
}
