//! Keyboard, mouse, scroll, drag-and-drop, IME input handling, and UTF-16 conversion helpers.

use std::any::Any;
use std::cell::RefCell;
use std::error::Error as StdError;
use std::fmt::{self, Display, Formatter, Write};
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign, BitXor, BitXorAssign, Deref, Range};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use crate::app::{App, AsyncWindowContext, Context, Window};
use crate::entity::{Entity, Render};
use crate::geometry::{Bounds, Pixels, Point, point};
pub use crate::platform::KeyTextScope;

mod seal {
    pub trait Sealed {}
}

/// Helper trait returning a reference to a [`Keystroke`].
pub trait AsKeystroke {
    /// Returns the underlying [`Keystroke`].
    fn as_keystroke(&self) -> &Keystroke;
}

/// Modifier key bitmask state.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default, Hash)]
pub struct Modifiers {
    /// Control key.
    pub control: bool,
    /// Alt / Option key.
    pub alt: bool,
    /// Shift key.
    pub shift: bool,
    /// Command (macOS), Windows (Windows), or Super (Linux).
    pub platform: bool,
    /// Function (`fn`) key.
    pub function: bool,
}

impl Modifiers {
    /// Returns `true` if any modifier key is pressed.
    pub fn modified(&self) -> bool {
        self.control || self.alt || self.shift || self.platform || self.function
    }

    /// Returns `true` when the platform-conventional shortcut modifier is pressed
    /// (`platform` on macOS, `control` elsewhere).
    pub fn secondary(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.platform
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.control
        }
    }

    /// Returns the count of active modifiers.
    pub fn number_of_modifiers(&self) -> u8 {
        u8::from(self.control)
            + u8::from(self.alt)
            + u8::from(self.shift)
            + u8::from(self.platform)
            + u8::from(self.function)
    }

    /// Empty modifiers.
    pub fn none() -> Self {
        Self::default()
    }

    /// Command / platform modifier only.
    pub fn command() -> Self {
        Self {
            platform: true,
            ..Self::default()
        }
    }

    /// Secondary shortcut modifier (`platform` on macOS, `control` elsewhere).
    pub fn secondary_key() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::command()
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::control()
        }
    }

    /// Windows modifier only.
    pub fn windows() -> Self {
        Self::command()
    }

    /// Super modifier only.
    pub fn super_key() -> Self {
        Self::command()
    }

    /// Control modifier only.
    pub fn control() -> Self {
        Self {
            control: true,
            ..Self::default()
        }
    }

    /// Alt/Option modifier only.
    pub fn alt() -> Self {
        Self {
            alt: true,
            ..Self::default()
        }
    }

    /// Shift modifier only.
    pub fn shift() -> Self {
        Self {
            shift: true,
            ..Self::default()
        }
    }

    /// Command + Shift modifiers.
    pub fn command_shift() -> Self {
        Self {
            shift: true,
            platform: true,
            ..Self::default()
        }
    }

    /// Control + Shift modifiers.
    pub fn control_shift() -> Self {
        Self {
            shift: true,
            control: true,
            ..Self::default()
        }
    }

    /// Returns `true` if every modifier active in `self` is also active in `other`.
    pub fn is_subset_of(&self, other: &Self) -> bool {
        (*other & *self) == *self
    }
}

impl BitOr for Modifiers {
    type Output = Self;
    fn bitor(mut self, rhs: Self) -> Self::Output {
        self |= rhs;
        self
    }
}

impl BitOrAssign for Modifiers {
    fn bitor_assign(&mut self, rhs: Self) {
        self.control |= rhs.control;
        self.alt |= rhs.alt;
        self.shift |= rhs.shift;
        self.platform |= rhs.platform;
        self.function |= rhs.function;
    }
}

impl BitXor for Modifiers {
    type Output = Self;
    fn bitxor(mut self, rhs: Self) -> Self::Output {
        self ^= rhs;
        self
    }
}

impl BitXorAssign for Modifiers {
    fn bitxor_assign(&mut self, rhs: Self) {
        self.control ^= rhs.control;
        self.alt ^= rhs.alt;
        self.shift ^= rhs.shift;
        self.platform ^= rhs.platform;
        self.function ^= rhs.function;
    }
}

impl BitAnd for Modifiers {
    type Output = Self;
    fn bitand(mut self, rhs: Self) -> Self::Output {
        self &= rhs;
        self
    }
}

impl BitAndAssign for Modifiers {
    fn bitand_assign(&mut self, rhs: Self) {
        self.control &= rhs.control;
        self.alt &= rhs.alt;
        self.shift &= rhs.shift;
        self.platform &= rhs.platform;
        self.function &= rhs.function;
    }
}

/// Caps Lock state.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Default, Hash)]
pub struct Capslock {
    /// Whether Caps Lock is engaged.
    pub on: bool,
}

/// Error returned when parsing a keystroke string fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidKeystrokeError {
    /// Original invalid keystroke input.
    pub keystroke: String,
}

impl StdError for InvalidKeystrokeError {}

impl Display for InvalidKeystrokeError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Invalid keystroke \"{}\". Expected a sequence of modifiers \
             (`ctrl`, `alt`, `shift`, `fn`, `cmd`, `super`, or `win`) \
             followed by a key, separated by `-`.",
            self.keystroke
        )
    }
}

/// Keyboard event payload representing a pressed or released key.
#[derive(Clone, Debug, Eq, PartialEq, Default, Hash)]
pub struct Keystroke {
    /// Active modifiers when the keystroke occurred.
    pub modifiers: Modifiers,
    /// Normalized key identifier (e.g. `"a"`, `"enter"`, `"_"`, `"="`).
    pub key: String,
    /// Produced character text if any (e.g. `"A"`, `"ß"`).
    pub key_char: Option<String>,
}

/// Keystroke normalized for keybinding lookup/display.
#[derive(Debug, Clone, Eq, PartialEq, Hash)]
pub struct KeybindingKeystroke {
    inner: Keystroke,
}

impl KeybindingKeystroke {
    /// Wraps a [`Keystroke`] without platform remapping.
    pub fn from_keystroke(keystroke: Keystroke) -> Self {
        Self { inner: keystroke }
    }

    /// Returns the underlying [`Keystroke`].
    pub fn inner(&self) -> &Keystroke {
        &self.inner
    }

    /// Returns the modifiers.
    pub fn modifiers(&self) -> &Modifiers {
        &self.inner.modifiers
    }

    /// Returns the key string.
    pub fn key(&self) -> &str {
        &self.inner.key
    }

    /// Serializes back to parseable syntax.
    pub fn unparse(&self) -> String {
        self.inner.unparse()
    }
}

impl AsKeystroke for Keystroke {
    fn as_keystroke(&self) -> &Keystroke {
        self
    }
}

impl AsKeystroke for KeybindingKeystroke {
    fn as_keystroke(&self) -> &Keystroke {
        &self.inner
    }
}

fn is_shifted_punctuation_symbol(key: &str) -> bool {
    matches!(
        key,
        "!" | "@"
            | "#"
            | "$"
            | "%"
            | "^"
            | "&"
            | "*"
            | "("
            | ")"
            | "_"
            | "+"
            | "{"
            | "}"
            | "|"
            | ":"
            | "\""
            | "<"
            | ">"
            | "?"
            | "~"
    )
}

fn is_printable_key(key: &str) -> bool {
    !matches!(
        key,
        "f1" | "f2"
            | "f3"
            | "f4"
            | "f5"
            | "f6"
            | "f7"
            | "f8"
            | "f9"
            | "f10"
            | "f11"
            | "f12"
            | "f13"
            | "f14"
            | "f15"
            | "f16"
            | "f17"
            | "f18"
            | "f19"
            | "f20"
            | "f21"
            | "f22"
            | "f23"
            | "f24"
            | "f25"
            | "f26"
            | "f27"
            | "f28"
            | "f29"
            | "f30"
            | "f31"
            | "f32"
            | "f33"
            | "f34"
            | "f35"
            | "backspace"
            | "delete"
            | "left"
            | "right"
            | "up"
            | "down"
            | "pageup"
            | "pagedown"
            | "insert"
            | "home"
            | "end"
            | "back"
            | "forward"
            | "escape"
    )
}

impl Keystroke {
    /// Parses `[secondary-][ctrl-][alt-][shift-][cmd-|super-|win-|fn-]key[->key_char]`.
    ///
    /// Clears `modifiers.shift` on US shifted punctuation symbols (e.g. `_`, `+`, `)`)
    /// while preserving `modifiers.shift` on unshifted base keys (`ctrl-shift-=`, `ctrl-shift-0`).
    pub fn parse(source: &str) -> Result<Self, InvalidKeystrokeError> {
        if source.is_empty() {
            return Err(InvalidKeystrokeError {
                keystroke: source.to_owned(),
            });
        }

        let mut modifiers = Modifiers::none();
        let mut key: Option<String> = None;
        let mut key_char: Option<String> = None;

        let mut components = source.split('-').peekable();
        while let Some(component) = components.next() {
            if component.eq_ignore_ascii_case("ctrl") {
                modifiers.control = true;
                continue;
            }
            if component.eq_ignore_ascii_case("alt") {
                modifiers.alt = true;
                continue;
            }
            if component.eq_ignore_ascii_case("shift") {
                modifiers.shift = true;
                continue;
            }
            if component.eq_ignore_ascii_case("fn") {
                modifiers.function = true;
                continue;
            }
            if component.eq_ignore_ascii_case("secondary") {
                if cfg!(target_os = "macos") {
                    modifiers.platform = true;
                } else {
                    modifiers.control = true;
                }
                continue;
            }
            if component.eq_ignore_ascii_case("cmd")
                || component.eq_ignore_ascii_case("super")
                || component.eq_ignore_ascii_case("win")
            {
                modifiers.platform = true;
                continue;
            }

            if component.is_empty() {
                if matches!(components.next(), Some("")) && components.peek().is_none() {
                    key = Some("-".to_owned());
                    break;
                }
                return Err(InvalidKeystrokeError {
                    keystroke: source.to_owned(),
                });
            }

            if component.len() > 1 && component.starts_with('>') {
                return Err(InvalidKeystrokeError {
                    keystroke: source.to_owned(),
                });
            }

            let mut key_str = component.to_owned();
            if component.len() == 1 && component.as_bytes()[0].is_ascii_uppercase() {
                modifiers.shift = true;
                key_str.make_ascii_lowercase();
            } else {
                key_str.make_ascii_lowercase();
            }

            if let Some(next) = components.peek() {
                if next.len() > 1 && next.starts_with('>') {
                    key = Some(key_str);
                    key_char = Some(next[1..].to_owned());
                    let _consumed = components.next();
                    if components.peek().is_some() {
                        return Err(InvalidKeystrokeError {
                            keystroke: source.to_owned(),
                        });
                    }
                    break;
                }
                return Err(InvalidKeystrokeError {
                    keystroke: source.to_owned(),
                });
            }

            key = Some(key_str);
        }

        let key = key.or_else(|| {
            if std::mem::take(&mut modifiers.shift) {
                Some("shift".to_owned())
            } else if std::mem::take(&mut modifiers.control) {
                Some("control".to_owned())
            } else if std::mem::take(&mut modifiers.alt) {
                Some("alt".to_owned())
            } else if std::mem::take(&mut modifiers.platform) {
                Some("platform".to_owned())
            } else if std::mem::take(&mut modifiers.function) {
                Some("function".to_owned())
            } else {
                None
            }
        });

        let key = key.ok_or_else(|| InvalidKeystrokeError {
            keystroke: source.to_owned(),
        })?;

        if modifiers.shift && is_shifted_punctuation_symbol(&key) {
            modifiers.shift = false;
        }

        Ok(Self {
            modifiers,
            key,
            key_char,
        })
    }

    /// Formats back into canonical parseable syntax.
    pub fn unparse(&self) -> String {
        let mut result = String::new();
        if self.modifiers.function {
            result.push_str("fn-");
        }
        if self.modifiers.control {
            result.push_str("ctrl-");
        }
        if self.modifiers.alt {
            result.push_str("alt-");
        }
        if self.modifiers.platform {
            if cfg!(target_os = "macos") {
                result.push_str("cmd-");
            } else if cfg!(target_os = "windows") {
                result.push_str("win-");
            } else {
                result.push_str("super-");
            }
        }
        if self.modifiers.shift {
            result.push_str("shift-");
        }
        result.push_str(&self.key);
        result
    }

    /// Returns `true` if IME composition is expected for this keystroke.
    pub fn is_ime_in_progress(&self) -> bool {
        self.key_char.is_none()
            && (is_printable_key(&self.key) || self.key.is_empty())
            && !(self.modifiers.platform
                || self.modifiers.control
                || self.modifiers.function
                || self.modifiers.alt)
    }

    /// Returns a copy with `key_char` populated for simulated text input.
    pub fn with_simulated_ime(mut self) -> Self {
        if self.key_char.is_none()
            && !self.modifiers.platform
            && !self.modifiers.control
            && !self.modifiers.function
            && !self.modifiers.alt
        {
            self.key_char = match self.key.as_str() {
                "space" => Some(" ".into()),
                "tab" => Some("\t".into()),
                "enter" => Some("\n".into()),
                key if !is_printable_key(key) || key.is_empty() => None,
                key => {
                    if self.modifiers.shift {
                        Some(key.to_uppercase())
                    } else {
                        Some(key.into())
                    }
                }
            };
        }
        self
    }

    /// Checks whether `self` matches `target` keybinding.
    pub fn should_match(&self, target: &KeybindingKeystroke) -> bool {
        if let Some(key_char) = self.key_char.as_ref().filter(|kc| *kc != &self.key) {
            let ime_modifiers = Modifiers {
                control: self.modifiers.control,
                platform: self.modifiers.platform,
                ..Modifiers::default()
            };
            if &target.inner.key == key_char && target.inner.modifiers == ime_modifiers {
                return true;
            }
        }
        target.inner.modifiers == self.modifiers && target.inner.key == self.key
    }
}

/// Platform-independent raw keyboard event inputs fed into [`normalize_keystroke`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RawKeyInput<'a> {
    /// Active modifier keys reported by the platform event.
    pub modifiers: Modifiers,
    /// Named/special key resolved from OS hardware keycode (e.g. `"enter"`, `"tab"`,
    /// `"space"`, `"up"`, `"f1"`), taking precedence over character strings.
    pub named_key: Option<&'static str>,
    /// Unmodified character string for the physical key (e.g. layout base key without Shift).
    pub unmodified: &'a str,
    /// Character string with Shift applied.
    pub with_shift: &'a str,
    /// Fallback character string from the platform event.
    pub characters: &'a str,
    /// Printable text produced by the keystroke with layout modifiers applied.
    pub printable: Option<&'a str>,
}

const FUNCTION_KEY_PUA_START: u32 = 0xF700;
const FUNCTION_KEY_PUA_END: u32 = 0xF8FF;

/// Normalizes platform-independent [`RawKeyInput`] into a canonical [`Keystroke`].
///
/// Rules:
/// 1. When `named_key` is `Some`, it takes precedence without consulting character strings;
///    for `"space"`, `key_char` is `Some(" ")` only when `!control && !platform`.
/// 2. Under `Ctrl+Shift`, consumes `shift` and uses `with_shift` only for non-alphabetic
///    keys where `with_shift != unmodified` (preserving `shift = true` for `Ctrl+Shift+T/D/E`).
/// 3. Lowercases single ASCII characters for `key`.
/// 4. Filters `key_char` to non-empty printable strings when `!control && !platform`,
///    rejecting control characters and the `0xF700..=0xF8FF` function key range.
pub fn normalize_keystroke(raw: RawKeyInput<'_>) -> Keystroke {
    let mut modifiers = raw.modifiers;

    if let Some(named) = raw.named_key {
        let key_char = if named == "space" && !modifiers.control && !modifiers.platform {
            Some(" ".to_owned())
        } else {
            None
        };
        return Keystroke {
            modifiers,
            key: named.to_owned(),
            key_char,
        };
    }

    let is_caseless_shifted = modifiers.control
        && modifiers.shift
        && !raw.with_shift.is_empty()
        && raw.with_shift != raw.unmodified
        && !raw.unmodified.chars().any(char::is_alphabetic);

    let mut key = if is_caseless_shifted {
        modifiers.shift = false;
        raw.with_shift.to_owned()
    } else if !raw.unmodified.is_empty() {
        raw.unmodified.to_owned()
    } else {
        raw.characters.to_owned()
    };

    if key.len() == 1 && key.is_ascii() {
        key.make_ascii_lowercase();
    }

    let key_char = if !modifiers.control && !modifiers.platform {
        raw.printable
            .filter(|s| {
                !s.is_empty()
                    && !s.chars().any(|c| {
                        c.is_control()
                            || (FUNCTION_KEY_PUA_START..=FUNCTION_KEY_PUA_END)
                                .contains(&u32::from(c))
                    })
            })
            .map(str::to_owned)
    } else {
        None
    };

    Keystroke {
        modifiers,
        key,
        key_char,
    }
}

fn display_modifiers(modifiers: &Modifiers, f: &mut Formatter<'_>) -> fmt::Result {
    if modifiers.control {
        if cfg!(target_os = "macos") {
            f.write_char('^')?;
        } else {
            f.write_str("ctrl-")?;
        }
    }
    if modifiers.alt {
        if cfg!(target_os = "macos") {
            f.write_char('⌥')?;
        } else {
            f.write_str("alt-")?;
        }
    }
    if modifiers.platform {
        if cfg!(target_os = "macos") {
            f.write_char('⌘')?;
        } else if cfg!(target_os = "windows") {
            f.write_char('⊞')?;
        } else {
            f.write_char('❖')?;
        }
    }
    if modifiers.shift {
        if cfg!(target_os = "macos") {
            f.write_char('⇧')?;
        } else {
            f.write_str("shift-")?;
        }
    }
    Ok(())
}

fn display_key(key: &str, f: &mut Formatter<'_>) -> fmt::Result {
    #[cfg(target_os = "macos")]
    match key {
        "backspace" => return f.write_char('⌫'),
        "up" => return f.write_char('↑'),
        "down" => return f.write_char('↓'),
        "left" => return f.write_char('←'),
        "right" => return f.write_char('→'),
        "tab" => return f.write_char('⇥'),
        "escape" => return f.write_char('⎋'),
        "shift" => return f.write_char('⇧'),
        "control" => return f.write_char('⌃'),
        "alt" => return f.write_char('⌥'),
        "platform" => return f.write_char('⌘'),
        _ => {}
    }

    if key.len() == 1
        && let Some(ch) = key.chars().next()
    {
        return f.write_char(ch.to_ascii_uppercase());
    }
    f.write_str(key)
}

impl Display for Keystroke {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        display_modifiers(&self.modifiers, f)?;
        display_key(&self.key, f)
    }
}

impl Display for KeybindingKeystroke {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.inner, f)
    }
}

/// Propagation phase for UI event dispatch.
#[derive(Default, Copy, Clone, Debug, Eq, PartialEq)]
pub enum DispatchPhase {
    /// Bottom-up bubbling from target to ancestors.
    #[default]
    Bubble,
    /// Top-down capture from root to target.
    Capture,
}

impl DispatchPhase {
    /// Returns `true` if `self` is [`Self::Bubble`].
    pub fn bubble(self) -> bool {
        matches!(self, Self::Bubble)
    }

    /// Returns `true` if `self` is [`Self::Capture`].
    pub fn capture(self) -> bool {
        matches!(self, Self::Capture)
    }
}

/// Sealed base trait for all platform input events.
pub trait InputEvent: seal::Sealed + 'static {
    /// Converts this typed event into [`PlatformInput`].
    fn to_platform_input(self) -> PlatformInput;
}

/// Marker trait for keyboard events.
pub trait KeyEvent: InputEvent {}

/// Marker trait for pointer/mouse/file-drop events.
pub trait MouseEvent: InputEvent {}

/// Keyboard key-down event.
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct KeyDownEvent {
    /// Keystroke metadata.
    pub keystroke: Keystroke,
    /// `true` if generated by OS key auto-repeat.
    pub is_held: bool,
}

impl seal::Sealed for KeyDownEvent {}
impl InputEvent for KeyDownEvent {
    fn to_platform_input(self) -> PlatformInput {
        PlatformInput::KeyDown(self)
    }
}
impl KeyEvent for KeyDownEvent {}

/// Keyboard key-up event (retains `keystroke.key_char`).
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct KeyUpEvent {
    /// Keystroke metadata including `key_char`.
    pub keystroke: Keystroke,
}

impl seal::Sealed for KeyUpEvent {}
impl InputEvent for KeyUpEvent {
    fn to_platform_input(self) -> PlatformInput {
        PlatformInput::KeyUp(self)
    }
}
impl KeyEvent for KeyUpEvent {}

/// Modifier keys or Caps Lock state change event.
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct ModifiersChangedEvent {
    /// Current modifier mask.
    pub modifiers: Modifiers,
    /// Current Caps Lock state.
    pub capslock: Capslock,
}

impl Deref for ModifiersChangedEvent {
    type Target = Modifiers;
    fn deref(&self) -> &Self::Target {
        &self.modifiers
    }
}

impl seal::Sealed for ModifiersChangedEvent {}
impl InputEvent for ModifiersChangedEvent {
    fn to_platform_input(self) -> PlatformInput {
        PlatformInput::ModifiersChanged(self)
    }
}
impl KeyEvent for ModifiersChangedEvent {}

/// Touch/trackpad gesture phase for scroll events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TouchPhase {
    /// Gesture started.
    Started,
    /// Gesture in progress.
    #[default]
    Moved,
    /// Gesture ended.
    Ended,
}

/// Browser-like mouse navigation button direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NavigationDirection {
    /// Navigate backward.
    #[default]
    Back,
    /// Navigate forward.
    Forward,
}

/// Mouse button identifier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MouseButton {
    /// Primary (left) mouse button.
    #[default]
    Left,
    /// Secondary (right) mouse button.
    Right,
    /// Middle mouse button.
    Middle,
    /// Navigation back/forward mouse button.
    Navigate(NavigationDirection),
}

impl MouseButton {
    /// Returns all standard mouse button variants.
    pub fn all() -> Vec<Self> {
        vec![
            Self::Left,
            Self::Right,
            Self::Middle,
            Self::Navigate(NavigationDirection::Back),
            Self::Navigate(NavigationDirection::Forward),
        ]
    }
}

/// Mouse button press event.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MouseDownEvent {
    /// Button that was pressed.
    pub button: MouseButton,
    /// Pointer position in window logical pixels.
    pub position: Point<Pixels>,
    /// Active modifier keys.
    pub modifiers: Modifiers,
    /// Sequential click count (1 = single, 2 = double, ...).
    pub click_count: usize,
    /// `true` if this click also activated an unfocused window.
    pub first_mouse: bool,
}

impl Deref for MouseDownEvent {
    type Target = Modifiers;
    fn deref(&self) -> &Self::Target {
        &self.modifiers
    }
}

impl seal::Sealed for MouseDownEvent {}
impl InputEvent for MouseDownEvent {
    fn to_platform_input(self) -> PlatformInput {
        PlatformInput::MouseDown(self)
    }
}
impl MouseEvent for MouseDownEvent {}

/// Mouse pointer movement event.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MouseMoveEvent {
    /// Pointer position in window logical pixels.
    pub position: Point<Pixels>,
    /// Button held during movement, if any.
    pub pressed_button: Option<MouseButton>,
    /// Active modifier keys.
    pub modifiers: Modifiers,
}

impl MouseMoveEvent {
    /// Returns `true` if the left mouse button is held while moving.
    pub fn dragging(&self) -> bool {
        self.pressed_button == Some(MouseButton::Left)
    }
}

impl Deref for MouseMoveEvent {
    type Target = Modifiers;
    fn deref(&self) -> &Self::Target {
        &self.modifiers
    }
}

impl seal::Sealed for MouseMoveEvent {}
impl InputEvent for MouseMoveEvent {
    fn to_platform_input(self) -> PlatformInput {
        PlatformInput::MouseMove(self)
    }
}
impl MouseEvent for MouseMoveEvent {}

/// Mouse button release event.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MouseUpEvent {
    /// Button that was released.
    pub button: MouseButton,
    /// Pointer position in window logical pixels.
    pub position: Point<Pixels>,
    /// Active modifier keys.
    pub modifiers: Modifiers,
    /// Click count matching the press.
    pub click_count: usize,
}

impl Deref for MouseUpEvent {
    type Target = Modifiers;
    fn deref(&self) -> &Self::Target {
        &self.modifiers
    }
}

impl seal::Sealed for MouseUpEvent {}
impl InputEvent for MouseUpEvent {
    fn to_platform_input(self) -> PlatformInput {
        PlatformInput::MouseUp(self)
    }
}
impl MouseEvent for MouseUpEvent {}

/// Pointer left the window bounds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MouseExitEvent {
    /// Last pointer position.
    pub position: Point<Pixels>,
    /// Button held when exiting, if any.
    pub pressed_button: Option<MouseButton>,
    /// Active modifiers.
    pub modifiers: Modifiers,
}

impl Deref for MouseExitEvent {
    type Target = Modifiers;
    fn deref(&self) -> &Self::Target {
        &self.modifiers
    }
}

impl seal::Sealed for MouseExitEvent {}
impl InputEvent for MouseExitEvent {
    fn to_platform_input(self) -> PlatformInput {
        PlatformInput::MouseExited(self)
    }
}
impl MouseEvent for MouseExitEvent {}

/// Scroll wheel / trackpad delta representation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollDelta {
    /// Smooth pixel delta.
    Pixels(Point<Pixels>),
    /// Discrete line delta.
    Lines(Point<f32>),
}

impl Default for ScrollDelta {
    fn default() -> Self {
        Self::Lines(point(0.0, 0.0))
    }
}

impl ScrollDelta {
    /// Returns `true` if this is a pixel-precise delta.
    pub fn precise(&self) -> bool {
        matches!(self, Self::Pixels(_))
    }

    /// Converts line or pixel deltas into logical pixel deltas.
    pub fn pixel_delta(&self, line_height: Pixels) -> Point<Pixels> {
        match self {
            Self::Pixels(delta) => *delta,
            Self::Lines(delta) => point(line_height * delta.x, line_height * delta.y),
        }
    }

    /// Coalesces two scroll deltas when moving in the same direction.
    pub fn coalesce(self, other: Self) -> Self {
        match (self, other) {
            (Self::Pixels(a), Self::Pixels(b)) => {
                let x = if a.x.signum() == b.x.signum() {
                    a.x + b.x
                } else {
                    b.x
                };
                let y = if a.y.signum() == b.y.signum() {
                    a.y + b.y
                } else {
                    b.y
                };
                Self::Pixels(point(x, y))
            }
            (Self::Lines(a), Self::Lines(b)) => {
                let x = if a.x.signum() == b.x.signum() {
                    a.x + b.x
                } else {
                    b.x
                };
                let y = if a.y.signum() == b.y.signum() {
                    a.y + b.y
                } else {
                    b.y
                };
                Self::Lines(point(x, y))
            }
            _ => other,
        }
    }
}

/// Mouse wheel / trackpad scroll event.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScrollWheelEvent {
    /// Pointer position.
    pub position: Point<Pixels>,
    /// Scroll delta.
    pub delta: ScrollDelta,
    /// Active modifier keys.
    pub modifiers: Modifiers,
    /// Gesture phase.
    pub touch_phase: TouchPhase,
}

impl Deref for ScrollWheelEvent {
    type Target = Modifiers;
    fn deref(&self) -> &Self::Target {
        &self.modifiers
    }
}

impl seal::Sealed for ScrollWheelEvent {}
impl InputEvent for ScrollWheelEvent {
    fn to_platform_input(self) -> PlatformInput {
        PlatformInput::ScrollWheel(self)
    }
}
impl MouseEvent for ScrollWheelEvent {}

/// External file paths dragged into a window from the OS.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExternalPaths(pub(crate) Vec<PathBuf>);

impl ExternalPaths {
    /// Creates [`ExternalPaths`] from a list of paths.
    pub fn new(paths: Vec<PathBuf>) -> Self {
        Self(paths)
    }

    /// Returns the dragged file paths.
    pub fn paths(&self) -> &[PathBuf] {
        &self.0
    }
}

impl Render for ExternalPaths {
    fn render(
        &mut self,
        _window: &mut crate::window::Window,
        _cx: &mut crate::app::Context<Self>,
    ) -> impl crate::element::IntoElement {
        crate::element::Empty
    }
}

/// File drag-and-drop event from the OS.
#[derive(Debug, Clone, PartialEq)]
pub enum FileDropEvent {
    /// Dragged files entered the window.
    Entered {
        /// Pointer position.
        position: Point<Pixels>,
        /// Dragged paths.
        paths: ExternalPaths,
    },
    /// Dragged files are moving over the window.
    Pending {
        /// Pointer position.
        position: Point<Pixels>,
    },
    /// Dragged files were dropped onto the window.
    Submit {
        /// Drop position.
        position: Point<Pixels>,
    },
    /// Dragged files exited the window without dropping.
    Exited,
}

impl seal::Sealed for FileDropEvent {}
impl InputEvent for FileDropEvent {
    fn to_platform_input(self) -> PlatformInput {
        PlatformInput::FileDrop(self)
    }
}
impl MouseEvent for FileDropEvent {}

/// Keyboard button used to synthesize click events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyboardButton {
    /// Enter / Return key.
    Enter,
    /// Space bar.
    Space,
}

/// Click originated by a mouse button press/release.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MouseClickEvent {
    /// Button that clicked.
    pub button: MouseButton,
    /// Mouse position at release.
    pub position: Point<Pixels>,
    /// Active modifiers.
    pub modifiers: Modifiers,
    /// Click count.
    pub click_count: usize,
    /// Whether the click activated an unfocused window.
    pub first_mouse: bool,
}

/// Click originated by keyboard activation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyboardClickEvent {
    /// Keyboard button that activated the control.
    pub button: KeyboardButton,
    /// Bounds center or reference position.
    pub position: Point<Pixels>,
}

/// Unified mouse or keyboard click event.
#[derive(Clone, Debug, PartialEq)]
pub enum ClickEvent {
    /// Mouse click.
    Mouse(MouseClickEvent),
    /// Keyboard activation click.
    Keyboard(KeyboardClickEvent),
}

impl ClickEvent {
    /// Returns the click position if originated by mouse, or `(0, 0)`.
    pub fn position(&self) -> Point<Pixels> {
        match self {
            Self::Mouse(ev) => ev.position,
            Self::Keyboard(ev) => ev.position,
        }
    }

    /// Returns modifiers active during the click.
    pub fn modifiers(&self) -> Modifiers {
        match self {
            Self::Mouse(ev) => ev.modifiers,
            Self::Keyboard(_) => Modifiers::default(),
        }
    }

    /// Returns the click count (`1` for keyboard activations).
    pub fn click_count(&self) -> usize {
        match self {
            Self::Mouse(ev) => ev.click_count,
            Self::Keyboard(_) => 1,
        }
    }
}

/// Unified platform input event delivered to windows.
#[derive(Clone, Debug, PartialEq)]
pub enum PlatformInput {
    /// Key press.
    KeyDown(KeyDownEvent),
    /// Key release.
    KeyUp(KeyUpEvent),
    /// Modifier change.
    ModifiersChanged(ModifiersChangedEvent),
    /// Mouse press.
    MouseDown(MouseDownEvent),
    /// Mouse release.
    MouseUp(MouseUpEvent),
    /// Mouse move.
    MouseMove(MouseMoveEvent),
    /// Mouse exit.
    MouseExited(MouseExitEvent),
    /// Scroll wheel / trackpad gesture.
    ScrollWheel(ScrollWheelEvent),
    /// File drop event.
    FileDrop(FileDropEvent),
}

impl PlatformInput {
    /// Returns a reference to the inner mouse event as `&dyn Any` if applicable.
    pub fn mouse_event(&self) -> Option<&dyn Any> {
        match self {
            Self::KeyDown(_) | Self::KeyUp(_) | Self::ModifiersChanged(_) => None,
            Self::MouseDown(ev) => Some(ev),
            Self::MouseUp(ev) => Some(ev),
            Self::MouseMove(ev) => Some(ev),
            Self::MouseExited(ev) => Some(ev),
            Self::ScrollWheel(ev) => Some(ev),
            Self::FileDrop(ev) => Some(ev),
        }
    }

    /// Returns a reference to the inner keyboard event as `&dyn Any` if applicable.
    pub fn keyboard_event(&self) -> Option<&dyn Any> {
        match self {
            Self::KeyDown(ev) => Some(ev),
            Self::KeyUp(ev) => Some(ev),
            Self::ModifiersChanged(ev) => Some(ev),
            Self::MouseDown(_)
            | Self::MouseUp(_)
            | Self::MouseMove(_)
            | Self::MouseExited(_)
            | Self::ScrollWheel(_)
            | Self::FileDrop(_) => None,
        }
    }
}

impl From<KeyDownEvent> for PlatformInput {
    fn from(event: KeyDownEvent) -> Self {
        Self::KeyDown(event)
    }
}

impl From<KeyUpEvent> for PlatformInput {
    fn from(event: KeyUpEvent) -> Self {
        Self::KeyUp(event)
    }
}

impl From<ModifiersChangedEvent> for PlatformInput {
    fn from(event: ModifiersChangedEvent) -> Self {
        Self::ModifiersChanged(event)
    }
}

impl From<MouseDownEvent> for PlatformInput {
    fn from(event: MouseDownEvent) -> Self {
        Self::MouseDown(event)
    }
}

impl From<MouseUpEvent> for PlatformInput {
    fn from(event: MouseUpEvent) -> Self {
        Self::MouseUp(event)
    }
}

impl From<MouseMoveEvent> for PlatformInput {
    fn from(event: MouseMoveEvent) -> Self {
        Self::MouseMove(event)
    }
}

impl From<MouseExitEvent> for PlatformInput {
    fn from(event: MouseExitEvent) -> Self {
        Self::MouseExited(event)
    }
}

impl From<ScrollWheelEvent> for PlatformInput {
    fn from(event: ScrollWheelEvent) -> Self {
        Self::ScrollWheel(event)
    }
}

impl From<FileDropEvent> for PlatformInput {
    fn from(event: FileDropEvent) -> Self {
        Self::FileDrop(event)
    }
}

/// Result returned by platform input callbacks controlling propagation and OS default actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DispatchEventResult {
    /// Whether the event may continue propagating to parent/OS handlers.
    pub propagate: bool,
    /// Whether OS default handling was suppressed.
    pub default_prevented: bool,
}

impl Default for DispatchEventResult {
    fn default() -> Self {
        Self {
            propagate: true,
            default_prevented: false,
        }
    }
}

/// Event delivered while an active drag of type `T` moves across an element.
#[derive(Clone)]
pub struct DragMoveEvent<T> {
    /// Underlying mouse move event.
    pub event: MouseMoveEvent,
    /// Target element bounds.
    pub bounds: Bounds<Pixels>,
    dragged_item: Arc<dyn Any>,
    _marker: std::marker::PhantomData<fn() -> T>,
}

impl<T: 'static> DragMoveEvent<T> {
    /// Creates a new [`DragMoveEvent`].
    pub fn new(event: MouseMoveEvent, bounds: Bounds<Pixels>, dragged_item: Arc<dyn Any>) -> Self {
        Self {
            event,
            bounds,
            dragged_item,
            _marker: std::marker::PhantomData,
        }
    }

    /// Returns a reference to the dragged payload of type `T`.
    ///
    /// # Panics
    ///
    /// Panics if the active drag payload is not of type `T`.
    pub fn drag<'b>(&'b self, _cx: &'b App) -> &'b T {
        match self.dragged_item.downcast_ref::<T>() {
            Some(val) => val,
            None => panic!("DragMoveEvent::drag type mismatch"),
        }
    }

    /// Fallibly downcasts the dragged payload to `T`.
    pub fn try_drag<'b>(&'b self, _cx: &'b App) -> Option<&'b T> {
        self.dragged_item.downcast_ref::<T>()
    }

    /// Returns the raw type-erased dragged payload.
    pub fn dragged_item(&self) -> &dyn Any {
        self.dragged_item.as_ref()
    }
}

/// UTF-16 selection range and direction used by OS IME bridges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UTF16Selection {
    /// Selection range in UTF-16 code units.
    pub range: Range<usize>,
    /// `true` if the caret/head is at `range.start` rather than `range.end`.
    pub reversed: bool,
}

/// Window-level IME text input handler trait.
pub trait InputHandler: 'static {
    /// Returns the currently selected text range in UTF-16 code units.
    fn selected_text_range(
        &mut self,
        ignore_disabled_input: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<UTF16Selection>;

    /// Returns the current IME marked/composition range in UTF-16 code units.
    fn marked_text_range(&mut self, window: &mut Window, cx: &mut App) -> Option<Range<usize>>;

    /// Extracts text for `range_utf16` and optionally adjusts the returned range.
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<String>;

    /// Replaces `replacement_range` (or current selection) with `text`.
    fn replace_text_in_range(
        &mut self,
        replacement_range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut App,
    );

    /// Replaces text from a direct key event; defaults to [`Self::replace_text_in_range`].
    fn replace_text_in_range_from_key(
        &mut self,
        replacement_range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.replace_text_in_range(replacement_range, text, window, cx);
    }

    /// Replaces `range_utf16` with marked composition `new_text` and updates selection.
    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut App,
    );

    /// Commits and clears any active marked composition text.
    fn unmark_text(&mut self, window: &mut Window, cx: &mut App);

    /// Returns screen/window bounds for `range_utf16` to anchor IME candidate windows.
    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Bounds<Pixels>>;

    /// Returns the UTF-16 character index at `point`.
    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<usize>;

    /// Whether macOS press-and-hold character accent picker should appear.
    fn apple_press_and_hold_enabled(&mut self) -> bool {
        false
    }
}

/// Entity-scoped IME text input handler trait.
pub trait EntityInputHandler: 'static + Sized {
    /// Returns the selected UTF-16 range.
    fn selected_text_range(
        &mut self,
        ignore_disabled_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<UTF16Selection>;

    /// Returns the marked UTF-16 range.
    fn marked_text_range(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Range<usize>>;

    /// Returns text for `range_utf16`.
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String>;

    /// Replaces `replacement_range` with `text`.
    fn replace_text_in_range(
        &mut self,
        replacement_range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    );

    /// Replaces text from a direct key event; defaults to [`Self::replace_text_in_range`].
    fn replace_text_in_range_from_key(
        &mut self,
        replacement_range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace_text_in_range(replacement_range, text, window, cx);
    }

    /// Replaces and marks composition text.
    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    );

    /// Unmarks active composition text.
    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>);

    /// Returns window bounds for `range_utf16` relative to `element_bounds`.
    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>>;

    /// Returns the UTF-16 character index at `point`.
    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize>;
}

/// Bridges an [`Entity<V>`] implementing [`EntityInputHandler`] to [`InputHandler`].
pub struct ElementInputHandler<V> {
    view: Entity<V>,
    element_bounds: Bounds<Pixels>,
}

impl<V: EntityInputHandler> ElementInputHandler<V> {
    /// Creates a new [`ElementInputHandler`] for `view` painted at `element_bounds`.
    pub fn new(element_bounds: Bounds<Pixels>, view: Entity<V>) -> Self {
        Self {
            view,
            element_bounds,
        }
    }
}

impl<V: EntityInputHandler> InputHandler for ElementInputHandler<V> {
    fn selected_text_range(
        &mut self,
        ignore_disabled_input: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<UTF16Selection> {
        self.view
            .try_update(cx, |view, cx| {
                view.selected_text_range(ignore_disabled_input, window, cx)
            })
            .ok()
            .flatten()
    }

    fn marked_text_range(&mut self, window: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        self.view
            .try_update(cx, |view, cx| view.marked_text_range(window, cx))
            .ok()
            .flatten()
    }

    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<String> {
        self.view
            .try_update(cx, |view, cx| {
                view.text_for_range(range_utf16, adjusted_range, window, cx)
            })
            .ok()
            .flatten()
    }

    fn replace_text_in_range(
        &mut self,
        replacement_range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        if self
            .view
            .try_update(cx, |view, cx| {
                view.replace_text_in_range(replacement_range, text, window, cx);
            })
            .is_err()
        {}
    }

    fn replace_text_in_range_from_key(
        &mut self,
        replacement_range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        if self
            .view
            .try_update(cx, |view, cx| {
                view.replace_text_in_range_from_key(replacement_range, text, window, cx);
            })
            .is_err()
        {}
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if self
            .view
            .try_update(cx, |view, cx| {
                view.replace_and_mark_text_in_range(
                    range_utf16,
                    new_text,
                    new_selected_range,
                    window,
                    cx,
                );
            })
            .is_err()
        {}
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut App) {
        if self
            .view
            .try_update(cx, |view, cx| view.unmark_text(window, cx))
            .is_err()
        {}
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        self.view
            .try_update(cx, |view, cx| {
                view.bounds_for_range(range_utf16, self.element_bounds, window, cx)
            })
            .ok()
            .flatten()
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<usize> {
        self.view
            .try_update(cx, |view, cx| {
                view.character_index_for_point(point, window, cx)
            })
            .ok()
            .flatten()
    }
}

/// Platform-facing wrapper binding an [`AsyncWindowContext`] to a boxed [`InputHandler`].
#[derive(Clone)]
pub struct PlatformInputHandler {
    cx: AsyncWindowContext,
    handler: Rc<RefCell<Box<dyn InputHandler>>>,
}

impl PlatformInputHandler {
    /// Creates a new [`PlatformInputHandler`].
    pub fn new(cx: AsyncWindowContext, handler: Box<dyn InputHandler>) -> Self {
        Self {
            cx,
            handler: Rc::new(RefCell::new(handler)),
        }
    }

    /// Queries the selected UTF-16 range.
    pub fn selected_text_range(&mut self, ignore_disabled_input: bool) -> Option<UTF16Selection> {
        self.cx
            .update(|window, cx| {
                self.handler
                    .borrow_mut()
                    .selected_text_range(ignore_disabled_input, window, cx)
            })
            .ok()
            .flatten()
    }

    /// Queries the marked UTF-16 range.
    pub fn marked_text_range(&mut self) -> Option<Range<usize>> {
        self.cx
            .update(|window, cx| self.handler.borrow_mut().marked_text_range(window, cx))
            .ok()
            .flatten()
    }

    /// Reads text in `range_utf16`.
    pub fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
    ) -> Option<String> {
        self.cx
            .update(|window, cx| {
                self.handler
                    .borrow_mut()
                    .text_for_range(range_utf16, adjusted_range, window, cx)
            })
            .ok()
            .flatten()
    }

    /// Dispatches a direct key-derived text replacement (`replace_text_in_range_from_key`).
    pub fn dispatch_input(&mut self, text: &str) {
        if self
            .cx
            .update(|window, cx| {
                self.handler
                    .borrow_mut()
                    .replace_text_in_range_from_key(None, text, window, cx);
            })
            .is_err()
        {}
    }

    /// Replaces `replacement_range` with `text`.
    pub fn replace_text_in_range(&mut self, replacement_range: Option<Range<usize>>, text: &str) {
        if self
            .cx
            .update(|window, cx| {
                self.handler.borrow_mut().replace_text_in_range(
                    replacement_range,
                    text,
                    window,
                    cx,
                );
            })
            .is_err()
        {}
    }

    /// Replaces `replacement_range` with `text` from a key fallback.
    pub fn replace_text_in_range_from_key(
        &mut self,
        replacement_range: Option<Range<usize>>,
        text: &str,
    ) {
        if self
            .cx
            .update(|window, cx| {
                self.handler.borrow_mut().replace_text_in_range_from_key(
                    replacement_range,
                    text,
                    window,
                    cx,
                );
            })
            .is_err()
        {}
    }

    /// Replaces and marks composition text.
    pub fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
    ) {
        if self
            .cx
            .update(|window, cx| {
                self.handler.borrow_mut().replace_and_mark_text_in_range(
                    range_utf16,
                    new_text,
                    new_selected_range,
                    window,
                    cx,
                );
            })
            .is_err()
        {}
    }

    /// Commits and clears marked composition text.
    pub fn unmark_text(&mut self) {
        if self
            .cx
            .update(|window, cx| self.handler.borrow_mut().unmark_text(window, cx))
            .is_err()
        {}
    }

    /// Returns window bounds for `range_utf16`.
    pub fn bounds_for_range(&mut self, range_utf16: Range<usize>) -> Option<Bounds<Pixels>> {
        self.cx
            .update(|window, cx| {
                self.handler
                    .borrow_mut()
                    .bounds_for_range(range_utf16, window, cx)
            })
            .ok()
            .flatten()
    }

    /// Returns the UTF-16 character index for `point`.
    pub fn character_index_for_point(&mut self, point: Point<Pixels>) -> Option<usize> {
        self.cx
            .update(|window, cx| {
                self.handler
                    .borrow_mut()
                    .character_index_for_point(point, window, cx)
            })
            .ok()
            .flatten()
    }

    /// Returns whether Apple press-and-hold is enabled.
    pub fn apple_press_and_hold_enabled(&mut self) -> bool {
        self.handler.borrow_mut().apple_press_and_hold_enabled()
    }
}

// ---------------------------------------------------------------------------
// Checked, surrogate-pair-safe UTF-16 <-> UTF-8 conversion helpers
// ---------------------------------------------------------------------------

/// Returns the length of `text` in UTF-16 code units.
pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Converts a UTF-16 code-unit offset into a UTF-8 byte offset in `text`.
///
/// Returns `None` if `utf16_offset` is out of bounds or lands in the middle of a
/// UTF-16 surrogate pair.
pub fn utf16_offset_to_utf8(text: &str, utf16_offset: usize) -> Option<usize> {
    let mut utf16_pos = 0_usize;
    for (byte_idx, ch) in text.char_indices() {
        if utf16_pos == utf16_offset {
            return Some(byte_idx);
        }
        let step = ch.len_utf16();
        utf16_pos = utf16_pos.checked_add(step)?;
        if utf16_offset < utf16_pos {
            // Landed between high and low surrogate of a 2-unit scalar.
            return None;
        }
    }
    if utf16_pos == utf16_offset {
        Some(text.len())
    } else {
        None
    }
}

/// Converts a UTF-16 code-unit range into a UTF-8 byte range in `text`.
///
/// Returns `None` if `range_utf16.start > range_utf16.end`, out of bounds, or if
/// either boundary splits a UTF-16 surrogate pair.
pub fn utf16_range_to_utf8(text: &str, range_utf16: Range<usize>) -> Option<Range<usize>> {
    if range_utf16.start > range_utf16.end {
        return None;
    }
    let start = utf16_offset_to_utf8(text, range_utf16.start)?;
    let end = utf16_offset_to_utf8(text, range_utf16.end)?;
    Some(start..end)
}

/// Converts a UTF-8 byte offset into a UTF-16 code-unit offset.
///
/// Returns `None` if `utf8_offset > text.len()` or does not lie on a UTF-8 character boundary.
pub fn utf8_offset_to_utf16(text: &str, utf8_offset: usize) -> Option<usize> {
    if !text.is_char_boundary(utf8_offset) {
        return None;
    }
    Some(utf16_len(&text[..utf8_offset]))
}

/// Converts a UTF-8 byte range into a UTF-16 code-unit range.
pub fn utf8_range_to_utf16(text: &str, range_utf8: Range<usize>) -> Option<Range<usize>> {
    if range_utf8.start > range_utf8.end {
        return None;
    }
    let start = utf8_offset_to_utf16(text, range_utf8.start)?;
    let end = utf8_offset_to_utf16(text, range_utf8.end)?;
    Some(start..end)
}

/// Safely constructs a `Range<usize>` from OS `(location, length)` UTF-16 counts without overflowing.
pub fn checked_utf16_range(location: usize, length: usize) -> Option<Range<usize>> {
    let end = location.checked_add(length)?;
    Some(location..end)
}

/// Defensively converts a potentially out-of-bounds or mid-surrogate UTF-16 range
/// into a valid UTF-8 byte range in `text`, snapping `start` down and `end` up to
/// scalar boundaries and clamping to `text.len()`.
pub fn utf16_range_to_utf8_clamped(text: &str, range_utf16: Range<usize>) -> Range<usize> {
    let total_utf16 = utf16_len(text);
    let raw_start = range_utf16.start.min(total_utf16);
    let raw_end = range_utf16.end.max(raw_start).min(total_utf16);

    let mut utf8_start = 0_usize;
    let mut utf8_end = text.len();
    let mut found_start = false;
    let mut found_end = false;
    let mut utf16_pos = 0_usize;

    for (byte_idx, ch) in text.char_indices() {
        let next_utf16 = utf16_pos + ch.len_utf16();
        let next_byte = byte_idx + ch.len_utf8();
        if !found_start && raw_start < next_utf16 {
            utf8_start = byte_idx;
            found_start = true;
        }
        if !found_end && raw_end <= utf16_pos {
            utf8_end = byte_idx;
            found_end = true;
        } else if !found_end && raw_end < next_utf16 {
            utf8_end = next_byte;
            found_end = true;
        }
        utf16_pos = next_utf16;
    }

    if !found_start {
        utf8_start = text.len();
    }
    if !found_end {
        utf8_end = text.len();
    }
    utf8_start..utf8_end.max(utf8_start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{AppContext, Application};
    use proptest::prelude::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn key_normalizer_contract() {
        // 1. All named/special keys take precedence over character strings.
        for special in [
            "enter",
            "tab",
            "backspace",
            "escape",
            "delete",
            "left",
            "right",
            "up",
            "down",
            "home",
            "end",
            "pageup",
            "pagedown",
            "insert",
            "clear",
            "f1",
            "f2",
            "f3",
            "f4",
            "f5",
            "f6",
            "f7",
            "f8",
            "f9",
            "f10",
            "f11",
            "f12",
        ] {
            let ks = normalize_keystroke(RawKeyInput {
                modifiers: Modifiers::none(),
                named_key: Some(special),
                unmodified: "x",
                with_shift: "X",
                characters: "x",
                printable: Some("x"),
            });
            assert_eq!(ks.key, special, "named_key must take precedence");
            assert_eq!(ks.key_char, None, "{special} must not emit key_char");
        }

        // 2. Shift+Tab preserves shift modifier and uses named_key.
        let shift_tab = normalize_keystroke(RawKeyInput {
            modifiers: Modifiers::shift(),
            named_key: Some("tab"),
            unmodified: "\t",
            with_shift: "\u{19}",
            characters: "\u{19}",
            printable: Some("\u{19}"),
        });
        assert_eq!(shift_tab.key, "tab");
        assert!(shift_tab.modifiers.shift);
        assert_eq!(shift_tab.key_char, None);

        // 3. Space vs Ctrl+Space vs Cmd+Space.
        let space = normalize_keystroke(RawKeyInput {
            modifiers: Modifiers::none(),
            named_key: Some("space"),
            unmodified: " ",
            with_shift: " ",
            characters: " ",
            printable: Some(" "),
        });
        assert_eq!(space.key, "space");
        assert_eq!(space.key_char.as_deref(), Some(" "));

        let ctrl_space = normalize_keystroke(RawKeyInput {
            modifiers: Modifiers::control(),
            named_key: Some("space"),
            unmodified: " ",
            with_shift: " ",
            characters: "\0",
            printable: Some(" "),
        });
        assert_eq!(ctrl_space.key, "space");
        assert!(ctrl_space.modifiers.control);
        assert_eq!(ctrl_space.key_char, None);

        let cmd_space = normalize_keystroke(RawKeyInput {
            modifiers: Modifiers::command(),
            named_key: Some("space"),
            unmodified: " ",
            with_shift: " ",
            characters: " ",
            printable: Some(" "),
        });
        assert_eq!(cmd_space.key, "space");
        assert!(cmd_space.modifiers.platform);
        assert_eq!(cmd_space.key_char, None);

        // 4. Ctrl+Shift+T / D / E preserve shift = true and lowercase ASCII letter.
        for (lower, upper, ctrl_char) in [
            ("t", "T", "\u{14}"),
            ("d", "D", "\u{04}"),
            ("e", "E", "\u{05}"),
        ] {
            let ks = normalize_keystroke(RawKeyInput {
                modifiers: Modifiers::control_shift(),
                named_key: None,
                unmodified: lower,
                with_shift: upper,
                characters: ctrl_char,
                printable: Some(upper),
            });
            assert_eq!(ks.key, lower);
            assert!(ks.modifiers.control);
            assert!(ks.modifiers.shift, "Ctrl+Shift+{upper} must preserve shift");
            assert_eq!(ks.key_char, None);
        }

        // 5. Ctrl+Shift+- / = / 0 consume shift and produce shifted punctuation.
        for (unmod, shifted, ctrl_char) in [("-", "_", "\u{1f}"), ("=", "+", "="), ("0", ")", "0")]
        {
            let ks = normalize_keystroke(RawKeyInput {
                modifiers: Modifiers::control_shift(),
                named_key: None,
                unmodified: unmod,
                with_shift: shifted,
                characters: ctrl_char,
                printable: Some(shifted),
            });
            assert_eq!(ks.key, shifted);
            assert!(ks.modifiers.control);
            assert!(
                !ks.modifiers.shift,
                "Ctrl+Shift+{unmod} must consume shift and yield {shifted:?}"
            );
            assert_eq!(ks.key_char, None);
        }

        // 6. Cmd+C / V / Q / [ / ].
        for (unmod, shifted) in [("c", "C"), ("v", "V"), ("q", "Q"), ("[", "{"), ("]", "}")] {
            let ks = normalize_keystroke(RawKeyInput {
                modifiers: Modifiers::command(),
                named_key: None,
                unmodified: unmod,
                with_shift: shifted,
                characters: unmod,
                printable: Some(unmod),
            });
            assert_eq!(ks.key, unmod);
            assert!(ks.modifiers.platform);
            assert!(!ks.modifiers.control);
            assert!(!ks.modifiers.shift);
            assert_eq!(ks.key_char, None);
        }

        // 7. ASCII single-char lowercasing & printable key_char filtering.
        let shift_a = normalize_keystroke(RawKeyInput {
            modifiers: Modifiers::shift(),
            named_key: None,
            unmodified: "A",
            with_shift: "A",
            characters: "A",
            printable: Some("A"),
        });
        assert_eq!(shift_a.key, "a");
        assert!(shift_a.modifiers.shift);
        assert_eq!(shift_a.key_char.as_deref(), Some("A"));

        let ctrl_filtered = normalize_keystroke(RawKeyInput {
            modifiers: Modifiers::none(),
            named_key: None,
            unmodified: "a",
            with_shift: "A",
            characters: "a",
            printable: Some("\u{07}"),
        });
        assert_eq!(ctrl_filtered.key_char, None);

        for pua in ["\u{f700}", "\u{f704}", "\u{f8ff}"] {
            let pua_filtered = normalize_keystroke(RawKeyInput {
                modifiers: Modifiers::none(),
                named_key: None,
                unmodified: "a",
                with_shift: "A",
                characters: "a",
                printable: Some(pua),
            });
            assert_eq!(
                pua_filtered.key_char, None,
                "0xF700..=0xF8FF must be filtered out of key_char"
            );
        }

        // 8. Unicode text passes through with printable key_char intact.
        for text in ["é", "ß", "日", "🦀"] {
            let ks = normalize_keystroke(RawKeyInput {
                modifiers: Modifiers::none(),
                named_key: None,
                unmodified: text,
                with_shift: text,
                characters: text,
                printable: Some(text),
            });
            assert_eq!(ks.key, text);
            assert_eq!(ks.key_char.as_deref(), Some(text));
        }
    }

    #[test]
    fn keystroke_parse_shift_and_punctuation_rules() {
        // Uppercase letter sets shift + lowercases key.
        let upper = Keystroke::parse("A").unwrap();
        assert_eq!(upper.key, "a");
        assert!(upper.modifiers.shift);

        // Unshifted base keys with shift keep modifiers.shift == true.
        let zoom_in = Keystroke::parse("ctrl-shift-=").unwrap();
        assert_eq!(zoom_in.key, "=");
        assert!(zoom_in.modifiers.control);
        assert!(zoom_in.modifiers.shift);

        let zoom_reset = Keystroke::parse("ctrl-shift-0").unwrap();
        assert_eq!(zoom_reset.key, "0");
        assert!(zoom_reset.modifiers.control);
        assert!(zoom_reset.modifiers.shift);

        // Shifted punctuation symbols clear modifiers.shift.
        for (input, expected_key) in [
            ("ctrl-shift-_", "_"),
            ("ctrl-shift-+", "+"),
            ("ctrl-shift-)", ")"),
            ("shift-!", "!"),
            ("ctrl-shift-?", "?"),
        ] {
            let parsed = Keystroke::parse(input).unwrap();
            assert_eq!(parsed.key, expected_key);
            assert!(
                !parsed.modifiers.shift,
                "{input} should clear modifiers.shift"
            );
        }

        // Trailing hyphen and modifier-as-key.
        let dash = Keystroke::parse("-").unwrap();
        assert_eq!(dash.key, "-");
        assert!(!dash.modifiers.modified());

        let ctrl_dash = Keystroke::parse("ctrl--").unwrap();
        assert_eq!(ctrl_dash.key, "-");
        assert!(ctrl_dash.modifiers.control);
        assert!(!ctrl_dash.modifiers.shift);

        let ctrl_shift_dash = Keystroke::parse("ctrl-shift--").unwrap();
        assert_eq!(ctrl_shift_dash.key, "-");
        assert!(ctrl_shift_dash.modifiers.control);
        assert!(ctrl_shift_dash.modifiers.shift);

        let bare_shift = Keystroke::parse("shift").unwrap();
        assert_eq!(bare_shift.key, "shift");
        assert!(!bare_shift.modifiers.shift);

        let gt = Keystroke::parse("ctrl->").unwrap();
        assert_eq!(gt.key, ">");
        assert!(gt.modifiers.control);

        // KeyUpEvent retains key_char.
        let up = KeyUpEvent {
            keystroke: Keystroke::parse("a->a").unwrap(),
        };
        assert_eq!(up.keystroke.key_char.as_deref(), Some("a"));

        // Uppercase key with ->key_char normalizes key to lowercase and sets shift.
        let upper_char = Keystroke::parse("ctrl-A->A").unwrap();
        assert!(upper_char.modifiers.control);
        assert!(upper_char.modifiers.shift);
        assert_eq!(upper_char.key, "a");
        assert_eq!(upper_char.key_char.as_deref(), Some("A"));

        // Malformed inputs and extra '-' components are rejected.
        for bad in [
            "",
            "ctrl-",
            "ctrl-shift-",
            "a-",
            "-a",
            "--",
            "---",
            "ctrl---",
            "->a",
            "ctrl->a",
            ">a",
            "a->",
            "a->b-c",
            "ctrl-a->b-shift",
            "ctrl-a-b",
        ] {
            assert!(Keystroke::parse(bad).is_err(), "should reject {bad:?}");
        }

        // MouseMoveEvent::dragging() checks Left button.
        let mv_left = MouseMoveEvent {
            pressed_button: Some(MouseButton::Left),
            ..Default::default()
        };
        assert!(mv_left.dragging());
        let mv_right = MouseMoveEvent {
            pressed_button: Some(MouseButton::Right),
            ..Default::default()
        };
        assert!(!mv_right.dragging());
    }

    #[test]
    fn key_text_scope_behaviors() {
        let mut scope = KeyTextScope::default();
        scope.enter();
        scope.arm(Some("a".into()));
        assert!(scope.is_fallback("a", false));
        scope.exit();
        assert!(!scope.is_fallback("a", false));

        scope.enter();
        assert!(!scope.is_fallback("a", false));
        scope.arm(Some("a".into()));
        assert!(!scope.is_fallback("愛", false));
        assert!(!scope.is_fallback("a", false));
        scope.exit();

        for marked in [true, false] {
            let mut nested = KeyTextScope::default();
            nested.enter();
            nested.arm(Some("a".into()));
            nested.enter();
            nested.arm(Some("b".into()));
            if marked {
                nested.invalidate();
            } else {
                assert!(!nested.is_fallback("日本", false));
            }
            nested.exit();
            assert!(!nested.is_fallback("a", false));
            nested.exit();
        }

        let mut rearm = KeyTextScope::default();
        rearm.enter();
        rearm.invalidate();
        rearm.arm(Some("a".into()));
        assert!(!rearm.is_fallback("a", false));
        rearm.exit();

        let mut outer = KeyTextScope::default();
        outer.enter();
        outer.arm(Some("a".into()));
        outer.enter();
        outer.arm(Some("b".into()));
        assert!(outer.is_fallback("b", false));
        outer.exit();
        assert!(outer.is_fallback("a", false));
        assert!(!outer.is_fallback("a", true));
        outer.exit();
    }

    type RecordedCalls = Rc<RefCell<Vec<(Option<Range<usize>>, String)>>>;

    struct RecordingEntityInput {
        calls: RecordedCalls,
    }

    impl Render for RecordingEntityInput {
        fn render(
            &mut self,
            _window: &mut crate::window::Window,
            _cx: &mut crate::app::Context<Self>,
        ) -> impl crate::element::IntoElement {
            crate::element::Empty
        }
    }

    impl EntityInputHandler for RecordingEntityInput {
        fn selected_text_range(
            &mut self,
            _ignore_disabled_input: bool,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<UTF16Selection> {
            Some(UTF16Selection {
                range: 0..0,
                reversed: false,
            })
        }

        fn marked_text_range(
            &mut self,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<Range<usize>> {
            None
        }

        fn text_for_range(
            &mut self,
            _range_utf16: Range<usize>,
            _adjusted_range: &mut Option<Range<usize>>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<String> {
            None
        }

        fn replace_text_in_range(
            &mut self,
            replacement_range: Option<Range<usize>>,
            text: &str,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) {
            self.calls
                .borrow_mut()
                .push((replacement_range, text.to_owned()));
        }

        fn replace_and_mark_text_in_range(
            &mut self,
            _range_utf16: Option<Range<usize>>,
            _new_text: &str,
            _new_selected_range: Option<Range<usize>>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) {
        }

        fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}

        fn bounds_for_range(
            &mut self,
            _range_utf16: Range<usize>,
            element_bounds: Bounds<Pixels>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<Bounds<Pixels>> {
            Some(element_bounds)
        }

        fn character_index_for_point(
            &mut self,
            _point: Point<Pixels>,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) -> Option<usize> {
            Some(0)
        }
    }

    #[test]
    fn element_input_handler_forwards_replace_text_in_range_from_key() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let calls_ref = Rc::clone(&calls);

        Application::headless().run(move |cx| {
            let entity = cx.new(|_| RecordingEntityInput { calls: calls_ref });
            let win_handle = cx
                .open_window(Default::default(), |_, cx| {
                    cx.new(|_| RecordingEntityInput {
                        calls: Rc::new(RefCell::new(Vec::new())),
                    })
                })
                .unwrap();

            let mut handler = ElementInputHandler::new(Bounds::default(), entity);

            // Call directly through window + app update:
            cx.update_window(win_handle.into_any(), |_, window, cx| {
                handler.replace_text_in_range_from_key(Some(1..3), "hi", window, cx);
            })
            .unwrap();
        });

        assert_eq!(&*calls.borrow(), &[(Some(1..3), "hi".to_owned())]);
    }

    #[test]
    fn element_input_handler_recovers_after_caught_panic() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        struct PanickingEntityInput {
            panic_selected: bool,
            panic_replace: bool,
            selected_calls: usize,
            replaced: Vec<(Option<Range<usize>>, String)>,
        }

        impl Render for PanickingEntityInput {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl crate::element::IntoElement {
                crate::element::Empty
            }
        }

        impl EntityInputHandler for PanickingEntityInput {
            fn selected_text_range(
                &mut self,
                _ignore_disabled_input: bool,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> Option<UTF16Selection> {
                self.selected_calls += 1;
                if self.panic_selected {
                    self.panic_selected = false;
                    panic!("intentional EntityInputHandler::selected_text_range panic");
                }
                Some(UTF16Selection {
                    range: 1..2,
                    reversed: false,
                })
            }

            fn marked_text_range(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> Option<Range<usize>> {
                Some(0..1)
            }

            fn text_for_range(
                &mut self,
                _range_utf16: Range<usize>,
                _adjusted_range: &mut Option<Range<usize>>,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> Option<String> {
                Some("ok".to_owned())
            }

            fn replace_text_in_range(
                &mut self,
                replacement_range: Option<Range<usize>>,
                text: &str,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) {
                if self.panic_replace {
                    self.panic_replace = false;
                    panic!("intentional EntityInputHandler::replace_text_in_range panic");
                }
                self.replaced.push((replacement_range, text.to_owned()));
            }

            fn replace_and_mark_text_in_range(
                &mut self,
                _range_utf16: Option<Range<usize>>,
                _new_text: &str,
                _new_selected_range: Option<Range<usize>>,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) {
            }

            fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}

            fn bounds_for_range(
                &mut self,
                _range_utf16: Range<usize>,
                element_bounds: Bounds<Pixels>,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> Option<Bounds<Pixels>> {
                Some(element_bounds)
            }

            fn character_index_for_point(
                &mut self,
                _point: Point<Pixels>,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> Option<usize> {
                Some(0)
            }
        }

        let app_cell =
            crate::app::App::new_for_test(Rc::new(crate::platform::HeadlessPlatform::new()));
        let (entity, win_handle, mut platform_handler) = {
            let mut app = app_cell.borrow_mut();
            let entity = app.new(|_| PanickingEntityInput {
                panic_selected: true,
                panic_replace: true,
                selected_calls: 0,
                replaced: Vec::new(),
            });
            let entity_clone = entity.clone();
            let win_handle = app
                .open_window(Default::default(), move |_, _| entity_clone)
                .expect("open window");
            let platform_handler = win_handle
                .into_any()
                .update(&mut *app, |_, window, cx| {
                    let focus = cx.focus_handle();
                    window.focus(&focus);
                    window.handle_input(
                        &focus,
                        ElementInputHandler::new(Bounds::default(), entity.clone()),
                        cx,
                    );
                    window.take_last_input_handler().expect("input handler")
                })
                .expect("setup input handler");
            (entity, win_handle, platform_handler)
        };

        // 1. Panic inside `selected_text_range` through `PlatformInputHandler`.
        let sel_panic = catch_unwind(AssertUnwindSafe(|| {
            let _ = platform_handler.selected_text_range(false);
        }));
        assert!(sel_panic.is_err());

        // Lease and window must both be intact; subsequent IME queries must work.
        {
            let mut app = app_cell.borrow_mut();
            assert_eq!(
                win_handle
                    .into_any()
                    .update(&mut *app, |_, _, _| 11_i32)
                    .ok(),
                Some(11)
            );
            assert_eq!(
                entity.try_update(&mut app, |v, _| v.selected_calls).ok(),
                Some(1)
            );
        }
        assert_eq!(
            platform_handler.selected_text_range(false),
            Some(UTF16Selection {
                range: 1..2,
                reversed: false,
            })
        );
        assert_eq!(platform_handler.marked_text_range(), Some(0..1));

        // 2. Panic inside `replace_text_in_range` through `PlatformInputHandler`.
        let rep_panic = catch_unwind(AssertUnwindSafe(|| {
            platform_handler.replace_text_in_range(None, "boom");
        }));
        assert!(rep_panic.is_err());

        {
            let mut app = app_cell.borrow_mut();
            assert_eq!(
                entity.try_update(&mut app, |v, _| v.selected_calls).ok(),
                Some(2)
            );
        }
        platform_handler.replace_text_in_range(Some(0..1), "ok");
        let mut app = app_cell.borrow_mut();
        assert_eq!(
            entity.try_update(&mut app, |v, _| v.replaced.clone()).ok(),
            Some(vec![(Some(0..1), "ok".to_owned())])
        );
    }

    #[test]
    fn utf16_surrogate_pair_boundary_checks() {
        let text = "a😀é";
        // 'a' = 1 UTF-16 unit (0..1 UTF-8)
        // '😀' = 2 UTF-16 units (1..5 UTF-8)
        // 'é' = 1 UTF-16 unit (5..7 UTF-8)
        assert_eq!(utf16_len(text), 4);
        assert_eq!(utf16_offset_to_utf8(text, 0), Some(0));
        assert_eq!(utf16_offset_to_utf8(text, 1), Some(1));
        assert_eq!(utf16_offset_to_utf8(text, 2), None); // splits surrogate pair!
        assert_eq!(utf16_offset_to_utf8(text, 3), Some(5));
        assert_eq!(utf16_offset_to_utf8(text, 4), Some(7));
        assert_eq!(utf16_offset_to_utf8(text, 5), None);

        assert_eq!(utf16_range_to_utf8(text, 1..3), Some(1..5));
        assert_eq!(utf16_range_to_utf8(text, 1..2), None);
        assert_eq!(utf16_range_to_utf8(text, 2..3), None);
        assert_eq!(utf16_range_to_utf8(text, Range { start: 3, end: 1 }), None);

        assert_eq!(utf8_offset_to_utf16(text, 2), None);
        assert_eq!(utf8_offset_to_utf16(text, 5), Some(3));
        assert_eq!(utf8_range_to_utf16(text, 1..5), Some(1..3));

        assert_eq!(checked_utf16_range(usize::MAX, 1), None);
        assert_eq!(checked_utf16_range(2, 3), Some(2..5));

        assert_eq!(utf16_range_to_utf8_clamped(text, 2..2), 1..5);
        assert_eq!(utf16_range_to_utf8_clamped(text, 1..99), 1..7);
    }

    #[test]
    fn click_event_click_count_mouse_and_keyboard() {
        use crate::px;
        let mouse_click = ClickEvent::Mouse(MouseClickEvent {
            button: MouseButton::Left,
            position: Point::new(px(10.0), px(20.0)),
            modifiers: Modifiers::default(),
            click_count: 2,
            first_mouse: false,
        });
        assert_eq!(mouse_click.click_count(), 2);

        let keyboard_click = ClickEvent::Keyboard(KeyboardClickEvent {
            button: KeyboardButton::Enter,
            position: Point::new(px(5.0), px(5.0)),
        });
        assert_eq!(keyboard_click.click_count(), 1);
    }

    proptest! {
        #[test]
        fn proptest_utf16_utf8_roundtrip_and_surrogate_safety(
            s in "([a-zA-Z0-9]|[\u{00E9}\u{4E2D}\u{1F600}\u{10FFFF}]){0,32}",
            raw_a in 0usize..128,
            raw_b in 0usize..128,
        ) {
            let total_utf16 = utf16_len(&s);
            let mut valid_utf8_offsets: Vec<usize> = s.char_indices().map(|(i, _)| i).collect();
            valid_utf8_offsets.push(s.len());

            for &b in &valid_utf8_offsets {
                let u16 = utf8_offset_to_utf16(&s, b);
                prop_assert!(u16.is_some());
                let back = utf16_offset_to_utf8(&s, u16.unwrap());
                prop_assert_eq!(back, Some(b));
            }

            // Any mid-UTF-8 byte must return None.
            for idx in 0..=s.len() {
                if !s.is_char_boundary(idx) {
                    prop_assert_eq!(utf8_offset_to_utf16(&s, idx), None);
                }
            }

            // Any mid-surrogate UTF-16 index must return None from strict conversion,
            // while clamped conversion always produces valid UTF-8 char boundaries.
            let mut u16_cursor = 0;
            for ch in s.chars() {
                if ch.len_utf16() == 2 {
                    prop_assert_eq!(utf16_offset_to_utf8(&s, u16_cursor + 1), None);
                    prop_assert_eq!(utf16_range_to_utf8(&s, u16_cursor..u16_cursor + 1), None);
                }
                u16_cursor += ch.len_utf16();
            }
            prop_assert_eq!(u16_cursor, total_utf16);

            let clamped = utf16_range_to_utf8_clamped(&s, raw_a..raw_b);
            prop_assert!(s.is_char_boundary(clamped.start));
            prop_assert!(s.is_char_boundary(clamped.end));
            prop_assert!(clamped.start <= clamped.end);
            prop_assert!(clamped.end <= s.len());
        }

        #[test]
        fn proptest_checked_utf16_range_never_panics(loc: usize, len: usize) {
            let res = checked_utf16_range(loc, len);
            if let Some(r) = res {
                prop_assert_eq!(r.start, loc);
                prop_assert_eq!(r.end, loc + len);
            } else {
                prop_assert!(loc.checked_add(len).is_none());
            }
        }
    }
}
