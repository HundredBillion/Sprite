//! Platform abstraction traits, text backend contracts, window options,
//! frame invalidation, terminate gate, and internal headless fallback.

use std::any::TypeId;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt::{self, Debug, Display, Formatter};
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut, Range};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;

use crate::executor::{BackgroundExecutor, ForegroundExecutor, PlatformDispatcher, ProdDispatcher};
use crate::geometry::{
    Bounds, DevicePixels, Hsla, Pixels, Point, SharedString, Size, point, px, size,
};
use crate::id::{EntityId, FontId, SlotAllocator, WindowId};
use crate::input::{Capslock, DispatchEventResult, Modifiers, PlatformInput, PlatformInputHandler};

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;

/// Errors produced by [`Platform`], [`PlatformWindow`], and [`TextBackend`] operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlatformError {
    /// No display server to open windows on.
    NoDisplay(String),
    /// Window creation failed.
    WindowCreationFailed(String),
    /// Operation is unsupported on this platform or headless backend.
    Unsupported(String),
    /// Font data failed to load.
    FontLoadFailed(String),
    /// Requested font could not be resolved.
    FontNotFound(String),
    /// Requested glyph does not exist in the font.
    GlyphNotFound,
    /// Invalid or closed window/display handle.
    InvalidHandle,
}

impl Display for PlatformError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDisplay(msg) => f.write_str(msg),
            Self::WindowCreationFailed(msg) => write!(f, "window creation failed: {msg}"),
            Self::Unsupported(msg) => write!(f, "unsupported platform operation: {msg}"),
            Self::FontLoadFailed(msg) => write!(f, "font load failed: {msg}"),
            Self::FontNotFound(msg) => write!(f, "font not found: {msg}"),
            Self::GlyphNotFound => f.write_str("glyph not found"),
            Self::InvalidHandle => f.write_str("invalid platform handle"),
        }
    }
}

impl std::error::Error for PlatformError {}

/// Platform operation result alias.
pub type Result<T> = std::result::Result<T, PlatformError>;

/// Main-thread callback invoked to wake stopped platform frame delivery.
pub type FrameWaker = Rc<dyn Fn()>;

/// Idle duration after which a window pauses continuous frame callbacks.
pub const FRAME_IDLE_PAUSE: Duration = Duration::from_secs(1);

/// Tracks whether a window has pending visual work and wakes stopped frame delivery on demand.
#[derive(Default)]
pub struct WindowInvalidator {
    inner: RefCell<WindowInvalidatorState>,
}

#[derive(Default)]
struct WindowInvalidatorState {
    dirty: bool,
    in_draw: bool,
    paused: bool,
    invalidated_entities: Vec<EntityId>,
    waker: Option<FrameWaker>,
}

impl WindowInvalidator {
    /// Creates a new [`WindowInvalidator`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets whether the window is currently inside `Window::draw`.
    pub(crate) fn set_in_draw(&self, in_draw: bool) {
        self.inner.borrow_mut().in_draw = in_draw;
    }

    /// Marks `entity_id` dirty and wakes paused frame delivery if needed.
    pub fn invalidate_view(&self, entity_id: EntityId) {
        let waker = {
            let mut state = self.inner.borrow_mut();
            if !state.invalidated_entities.contains(&entity_id) {
                state.invalidated_entities.push(entity_id);
            }
            if !state.in_draw {
                state.dirty = true;
            }
            if !state.in_draw && state.paused {
                state.paused = false;
                state.waker.clone()
            } else {
                None
            }
        };
        if let Some(wake) = waker {
            wake();
        }
    }

    /// Returns `true` if the window has pending dirty work.
    pub fn is_dirty(&self) -> bool {
        self.inner.borrow().dirty
    }

    /// Sets the dirty flag, waking paused frame delivery when set to `true`.
    pub fn set_dirty(&self, dirty: bool) {
        let waker = {
            let mut state = self.inner.borrow_mut();
            state.dirty = dirty;
            if dirty && state.paused {
                state.paused = false;
                state.waker.clone()
            } else {
                None
            }
        };
        if let Some(wake) = waker {
            wake();
        }
    }

    /// Installs or clears the platform [`FrameWaker`].
    pub fn set_waker(&self, waker: Option<FrameWaker>) {
        self.inner.borrow_mut().waker = waker;
    }

    /// Marks frame delivery as paused.
    pub fn pause(&self) {
        self.inner.borrow_mut().paused = true;
    }

    /// Wakes frame delivery if currently paused.
    pub fn wake(&self) {
        let waker = {
            let mut state = self.inner.borrow_mut();
            if state.paused {
                state.paused = false;
                state.waker.clone()
            } else {
                None
            }
        };
        if let Some(wake) = waker {
            wake();
        }
    }

    /// Drains invalidated entity identifiers.
    pub fn take_invalidated_entities(&self) -> Vec<EntityId> {
        std::mem::take(&mut self.inner.borrow_mut().invalidated_entities)
    }
}

/// Answer state for an asynchronous OS termination request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminateAnswer {
    /// The application has not yet replied.
    #[default]
    Pending,
    /// Termination is allowed.
    Allowed,
    /// Termination was cancelled by the application.
    Cancelled,
}

/// One-shot reply token handed to `App::on_should_terminate`.
///
/// Dropping a [`TerminateReply`] without calling [`Self::allow`] or
/// [`Self::cancel`] allows termination so an unhandled callback never hangs OS
/// logout or Quit.
pub struct TerminateReply {
    send: Option<Box<dyn FnOnce(bool)>>,
    _not_send: PhantomData<Rc<()>>,
}

impl fmt::Debug for TerminateReply {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("TerminateReply")
            .field("pending", &self.send.is_some())
            .finish()
    }
}

impl TerminateReply {
    /// Creates a new [`TerminateReply`] backed by `send(allowed)`.
    pub fn new(send: impl FnOnce(bool) + 'static) -> Self {
        Self {
            send: Some(Box::new(send)),
            _not_send: PhantomData,
        }
    }

    /// Allows the application to terminate.
    pub fn allow(mut self) {
        if let Some(send) = self.send.take() {
            send(true);
        }
    }

    /// Cancels termination so the application remains open.
    pub fn cancel(mut self) {
        if let Some(send) = self.send.take() {
            send(false);
        }
    }
}

impl Drop for TerminateReply {
    fn drop(&mut self) {
        if let Some(send) = self.send.take() {
            send(true);
        }
    }
}

/// Handle returned by `TestAppContext::simulate_should_terminate` to inspect the answer.
#[derive(Clone, Debug)]
pub struct TestTerminateRequest {
    answer: Rc<Cell<TerminateAnswer>>,
}

impl TestTerminateRequest {
    /// Creates a new [`TestTerminateRequest`] with `Pending` initial state.
    pub fn new(answer: Rc<Cell<TerminateAnswer>>) -> Self {
        Self { answer }
    }

    /// Creates a request already resolved to `answer`.
    pub fn resolved(answer: TerminateAnswer) -> Self {
        Self {
            answer: Rc::new(Cell::new(answer)),
        }
    }

    /// Returns the current [`TerminateAnswer`].
    pub fn answer(&self) -> TerminateAnswer {
        self.answer.get()
    }
}

/// Distinguishes unchanged printable key fallback from IME-transformed or marked commits.
#[derive(Default, Debug)]
pub struct KeyTextScope {
    scopes: Vec<(Option<String>, bool)>,
}

impl KeyTextScope {
    /// Enters a new key-dispatch scope.
    pub fn enter(&mut self) {
        self.scopes.push((None, false));
    }

    /// Arms the innermost active scope with the expected fallback key text.
    pub fn arm(&mut self, text: Option<String>) {
        if let Some((scope, invalidated)) = self.scopes.last_mut()
            && !*invalidated
        {
            *scope = text;
        }
    }

    /// Exits the innermost scope.
    pub fn exit(&mut self) {
        self.scopes.pop();
    }

    /// Returns the current key-dispatch scope depth.
    pub fn depth(&self) -> usize {
        self.scopes.len()
    }

    /// Truncates active key-dispatch scopes back to `depth`.
    pub fn exit_to(&mut self, depth: usize) {
        self.scopes.truncate(depth);
    }

    /// Clears all active key-dispatch scopes.
    pub fn reset(&mut self) {
        self.scopes.clear();
    }

    /// Invalidates all enclosing scopes so nested composition cannot re-arm an outer key.
    pub fn invalidate(&mut self) {
        self.scopes.fill((None, true));
    }

    /// Returns `true` when `text` matches the armed unchanged key fallback without replacing a range.
    pub fn is_fallback(&mut self, text: &str, replaces_range: bool) -> bool {
        let matches =
            !replaces_range && self.scopes.last().and_then(|(t, _)| t.as_deref()) == Some(text);
        if !matches {
            self.invalidate();
        }
        matches
    }
}

/// Identifier of a physical or virtual display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DisplayId(pub u32);

/// Platform display descriptor.
pub trait PlatformDisplay: Send + Sync + Debug {
    /// Returns the display's unique identifier.
    fn id(&self) -> DisplayId;

    /// Returns a unique display UUID/bytes for persistence.
    fn uuid(&self) -> Result<[u8; 16]> {
        let mut bytes = [0u8; 16];
        bytes[..4].copy_from_slice(&self.id().0.to_le_bytes());
        Ok(bytes)
    }

    /// Returns the full bounds of this display in logical pixels.
    fn bounds(&self) -> Bounds<Pixels>;

    /// Returns usable bounds excluding menu bars/docks.
    fn visible_bounds(&self) -> Bounds<Pixels> {
        self.bounds()
    }

    /// Returns the default window bounds for centering a new window on this display.
    fn default_bounds(&self) -> Bounds<Pixels> {
        let b = self.bounds();
        let w = px((b.size.width.0 * 0.75).max(320.0));
        let h = px((b.size.height.0 * 0.75).max(240.0));
        Bounds::centered_in(size(w, h), b)
    }
}

/// Type-erased handle to a window managed by [`crate::App`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AnyWindowHandle {
    pub(crate) id: WindowId,
    pub(crate) state_type: TypeId,
}

impl AnyWindowHandle {
    /// Creates an [`AnyWindowHandle`] from a [`WindowId`] and root view [`TypeId`].
    pub fn new(id: WindowId, state_type: TypeId) -> Self {
        Self { id, state_type }
    }

    /// Returns the underlying 64-bit generational [`WindowId`].
    pub fn window_id(&self) -> WindowId {
        self.id
    }

    /// Attempts to downcast this handle to a typed [`WindowHandle<V>`].
    pub fn downcast<V: 'static>(&self) -> Option<WindowHandle<V>> {
        if self.state_type == TypeId::of::<V>() {
            Some(WindowHandle {
                any_handle: *self,
                _marker: PhantomData,
            })
        } else {
            None
        }
    }
}

/// Typed handle to a window whose root view has type `V`.
pub struct WindowHandle<V> {
    pub(crate) any_handle: AnyWindowHandle,
    pub(crate) _marker: PhantomData<fn(V) -> V>,
}

impl<V> Clone for WindowHandle<V> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<V> Copy for WindowHandle<V> {}

impl<V> Debug for WindowHandle<V> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowHandle")
            .field("id", &self.any_handle.id)
            .finish()
    }
}

impl<V> PartialEq for WindowHandle<V> {
    fn eq(&self, other: &Self) -> bool {
        self.any_handle == other.any_handle
    }
}

impl<V> Eq for WindowHandle<V> {}

impl<V> Hash for WindowHandle<V> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.any_handle.hash(state);
    }
}

impl<V: 'static> WindowHandle<V> {
    /// Converts into an untyped [`AnyWindowHandle`].
    pub fn into_any(self) -> AnyWindowHandle {
        self.any_handle
    }

    /// Returns the underlying [`WindowId`].
    pub fn window_id(&self) -> WindowId {
        self.any_handle.id
    }
}

impl<V: 'static> From<WindowHandle<V>> for AnyWindowHandle {
    fn from(handle: WindowHandle<V>) -> Self {
        handle.any_handle
    }
}

/// Initial window geometry and state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WindowBounds {
    /// Normal floating window bounds.
    Windowed(Bounds<Pixels>),
    /// Maximized window bounds.
    Maximized(Bounds<Pixels>),
    /// Fullscreen window bounds.
    Fullscreen(Bounds<Pixels>),
}

impl Default for WindowBounds {
    fn default() -> Self {
        Self::Windowed(Bounds::new(
            point(px(0.0), px(0.0)),
            size(px(1024.0), px(768.0)),
        ))
    }
}

impl WindowBounds {
    /// Returns the underlying logical [`Bounds<Pixels>`].
    pub fn get_bounds(&self) -> Bounds<Pixels> {
        match self {
            Self::Windowed(b) | Self::Maximized(b) | Self::Fullscreen(b) => *b,
        }
    }
}

/// Native titlebar configuration.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TitlebarOptions {
    /// Window title text.
    pub title: Option<SharedString>,
    /// Whether the titlebar blends transparently into content.
    pub appears_transparent: bool,
    /// Custom macOS traffic-light origin offset.
    pub traffic_light_position: Option<Point<Pixels>>,
}

/// High-level window classification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowKind {
    /// Standard top-level application window.
    #[default]
    Normal,
    /// Transient popup panel.
    PopUp,
    /// Floating utility window.
    Floating,
}

/// OS window appearance theme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowAppearance {
    /// Light mode.
    #[default]
    Light,
    /// Vibrant light mode.
    VibrantLight,
    /// Dark mode.
    Dark,
    /// Vibrant dark mode.
    VibrantDark,
}

/// Backdrop surface material.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowBackgroundAppearance {
    /// Solid opaque backing.
    #[default]
    Opaque,
    /// Transparent window backing.
    Transparent,
    /// OS vibrancy/blur backdrop.
    Blurred,
}

/// Window decoration ownership.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowDecorations {
    /// Server-side (OS) window decorations.
    #[default]
    Server,
    /// Client-side window decorations.
    Client,
}

/// Edge/corner hit-test identifier for interactive resizing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeEdge {
    /// Top edge.
    Top,
    /// Top-right corner.
    TopRight,
    /// Right edge.
    Right,
    /// Bottom-right corner.
    BottomRight,
    /// Bottom edge.
    Bottom,
    /// Bottom-left corner.
    BottomLeft,
    /// Left edge.
    Left,
    /// Top-left corner.
    TopLeft,
}

/// Options passed to the window's frame callback.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Default)]
pub struct RequestFrameOptions {
    /// Whether presentation to screen is required.
    pub require_presentation: bool,
    /// Forces full re-layout and re-paint even when cached.
    pub force_render: bool,
}

/// Options supplied by callers when opening a window.
#[derive(Clone, Debug)]
pub struct WindowOptions {
    /// Initial window bounds.
    pub window_bounds: Option<WindowBounds>,
    /// Titlebar options (`None` hides the titlebar).
    pub titlebar: Option<TitlebarOptions>,
    /// Whether the window should be focused upon opening.
    pub focus: bool,
    /// Whether the window should be shown immediately.
    pub show: bool,
    /// Window kind.
    pub kind: WindowKind,
    /// Whether the window can be moved by dragging.
    pub is_movable: bool,
    /// Whether the window can be resized.
    pub is_resizable: bool,
    /// Whether the window can be minimized.
    pub is_minimizable: bool,
    /// Preferred display identifier.
    pub display_id: Option<DisplayId>,
    /// Background appearance.
    pub window_background: WindowBackgroundAppearance,
    /// Application identifier (used on Wayland/X11).
    pub app_id: Option<String>,
    /// Minimum window dimensions.
    pub window_min_size: Option<Size<Pixels>>,
    /// Client vs. server decorations.
    pub window_decorations: Option<WindowDecorations>,
    /// macOS window tabbing group identifier.
    pub tabbing_identifier: Option<String>,
    /// Optional glyph atlas page side length in device pixels (`None` uses default `1024`).
    pub atlas_page_size: Option<u32>,
    /// Optional GPU VRAM budget ceiling in bytes (`None` uses default `512 MiB`).
    pub vram_budget_bytes: Option<usize>,
}

impl Default for WindowOptions {
    fn default() -> Self {
        Self {
            window_bounds: None,
            titlebar: Some(TitlebarOptions::default()),
            focus: true,
            show: true,
            kind: WindowKind::Normal,
            is_movable: true,
            is_resizable: true,
            is_minimizable: true,
            display_id: None,
            window_background: WindowBackgroundAppearance::Opaque,
            app_id: None,
            window_min_size: None,
            window_decorations: None,
            tabbing_identifier: None,
            atlas_page_size: None,
            vram_budget_bytes: None,
        }
    }
}

/// Resolved parameters passed to [`Platform::open_window`].
#[derive(Clone, Debug)]
pub struct WindowParams {
    /// Application name that compositor rules match (Linux).
    pub app_id: Option<String>,
    /// Initial content bounds.
    pub bounds: Bounds<Pixels>,
    /// Titlebar options.
    pub titlebar: Option<TitlebarOptions>,
    /// Window kind.
    pub kind: WindowKind,
    /// Whether the window is movable.
    pub is_movable: bool,
    /// Whether the window is resizable.
    pub is_resizable: bool,
    /// Whether the window is minimizable.
    pub is_minimizable: bool,
    /// Whether the window should request focus.
    pub focus: bool,
    /// Whether the window should be shown immediately.
    pub show: bool,
    /// Minimum size.
    pub window_min_size: Option<Size<Pixels>>,
    /// Tabbing identifier.
    pub tabbing_identifier: Option<String>,
    /// Optional glyph atlas page side length in device pixels (`None` uses default `1024`).
    pub atlas_page_size: Option<u32>,
    /// Optional GPU VRAM budget ceiling in bytes (`None` uses default `512 MiB`).
    pub vram_budget_bytes: Option<usize>,
}

/// Mouse cursor shape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CursorStyle {
    /// Standard arrow pointer.
    #[default]
    Arrow,
    /// Text selection I-beam.
    IBeam,
    /// Precision crosshair.
    Crosshair,
    /// Closed grabbing hand.
    ClosedHand,
    /// Open hand ready to grab.
    OpenHand,
    /// Pointing link hand.
    PointingHand,
    /// Resize left edge.
    ResizeLeft,
    /// Resize right edge.
    ResizeRight,
    /// Resize horizontally.
    ResizeLeftRight,
    /// Resize top edge.
    ResizeUp,
    /// Resize bottom edge.
    ResizeDown,
    /// Resize vertically.
    ResizeUpDown,
    /// Resize diagonally (top-left / bottom-right).
    ResizeUpLeftDownRight,
    /// Resize diagonally (top-right / bottom-left).
    ResizeUpRightDownLeft,
    /// Resize table column.
    ResizeColumn,
    /// Resize table row.
    ResizeRow,
    /// Vertical text I-beam.
    IBeamCursorForVerticalLayout,
    /// Forbidden / not allowed action.
    OperationNotAllowed,
    /// Drag-and-drop link cursor.
    DragLink,
    /// Drag-and-drop copy cursor.
    DragCopy,
    /// Contextual menu cursor.
    ContextualMenu,
    /// Hidden cursor.
    None,
}

/// A UTF-8 string entry stored on the clipboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardString {
    /// Clipboard text payload.
    pub text: String,
    /// Optional application-specific metadata.
    pub metadata: Option<String>,
}

/// An entry inside a [`ClipboardItem`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardEntry {
    /// Plain text entry.
    String(ClipboardString),
    /// External file paths.
    ExternalPaths(Vec<PathBuf>),
}

/// Cross-platform clipboard payload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipboardItem {
    entries: Vec<ClipboardEntry>,
}

impl ClipboardItem {
    /// Creates a [`ClipboardItem`] containing a single string.
    pub fn new_string(text: impl Into<String>) -> Self {
        Self {
            entries: vec![ClipboardEntry::String(ClipboardString {
                text: text.into(),
                metadata: None,
            })],
        }
    }

    /// Creates a [`ClipboardItem`] with associated metadata.
    pub fn new_string_with_metadata(text: impl Into<String>, metadata: impl Into<String>) -> Self {
        Self {
            entries: vec![ClipboardEntry::String(ClipboardString {
                text: text.into(),
                metadata: Some(metadata.into()),
            })],
        }
    }

    /// Creates a [`ClipboardItem`] from raw entries.
    pub fn from_entries(entries: Vec<ClipboardEntry>) -> Self {
        Self { entries }
    }

    /// Returns the first string entry if present.
    pub fn text(&self) -> Option<String> {
        for entry in &self.entries {
            if let ClipboardEntry::String(s) = entry {
                return Some(s.text.clone());
            }
        }
        None
    }

    /// Returns all entries in this clipboard item.
    pub fn entries(&self) -> &[ClipboardEntry] {
        &self.entries
    }
}

/// Font stroke weight (`100.0..=900.0`, default `400.0`).
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct FontWeight(pub f32);

impl FontWeight {
    /// Thin (100).
    pub const THIN: FontWeight = FontWeight(100.0);
    /// Extra light (200).
    pub const EXTRA_LIGHT: FontWeight = FontWeight(200.0);
    /// Light (300).
    pub const LIGHT: FontWeight = FontWeight(300.0);
    /// Normal (400).
    pub const NORMAL: FontWeight = FontWeight(400.0);
    /// Medium (500).
    pub const MEDIUM: FontWeight = FontWeight(500.0);
    /// Semibold (600).
    pub const SEMIBOLD: FontWeight = FontWeight(600.0);
    /// Bold (700).
    pub const BOLD: FontWeight = FontWeight(700.0);
    /// Extra bold (800).
    pub const EXTRA_BOLD: FontWeight = FontWeight(800.0);
    /// Black (900).
    pub const BLACK: FontWeight = FontWeight(900.0);

    /// All standard font weights in ascending order.
    pub const ALL: [FontWeight; 9] = [
        Self::THIN,
        Self::EXTRA_LIGHT,
        Self::LIGHT,
        Self::NORMAL,
        Self::MEDIUM,
        Self::SEMIBOLD,
        Self::BOLD,
        Self::EXTRA_BOLD,
        Self::BLACK,
    ];
}

impl Default for FontWeight {
    fn default() -> Self {
        Self::NORMAL
    }
}

impl Eq for FontWeight {}

impl Hash for FontWeight {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state);
    }
}

impl Display for FontWeight {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<f32> for FontWeight {
    fn from(weight: f32) -> Self {
        Self(weight)
    }
}

/// Font slant style.
#[derive(Clone, Copy, Eq, PartialEq, Debug, Hash, Default)]
pub enum FontStyle {
    /// Upright roman face.
    #[default]
    Normal,
    /// True italic face.
    Italic,
    /// Mechanically slanted oblique face.
    Oblique,
}

impl Display for FontStyle {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Debug::fmt(self, f)
    }
}

/// OpenType font feature tags and values.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FontFeatures(pub Arc<Vec<(String, u32)>>);

impl FontFeatures {
    /// Disables standard ligatures (`calt`, `liga`, `dlig`).
    pub fn disable_ligatures() -> Self {
        Self(Arc::new(vec![
            ("calt".to_owned(), 0),
            ("liga".to_owned(), 0),
            ("dlig".to_owned(), 0),
        ]))
    }

    /// Returns the raw `(tag, value)` pairs.
    pub fn tag_value_list(&self) -> &[(String, u32)] {
        &self.0
    }

    /// Returns `Some(true/false)` if `calt` is explicitly configured, or `None`.
    pub fn is_calt_enabled(&self) -> Option<bool> {
        self.0
            .iter()
            .find(|(tag, _)| tag == "calt")
            .map(|(_, val)| *val != 0)
    }
}

/// Ordered list of fallback font family names.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FontFallbacks(pub Arc<Vec<String>>);

impl FontFallbacks {
    /// Constructs fallbacks from a list of family names.
    pub fn from_fonts(fonts: Vec<String>) -> Self {
        Self(Arc::new(fonts))
    }

    /// Returns the fallback family names.
    pub fn fallback_list(&self) -> &[String] {
        &self.0
    }
}

/// Font descriptor specifying family, weight, style, features, and fallbacks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Font {
    /// Primary font family name.
    pub family: SharedString,
    /// OpenType features.
    pub features: FontFeatures,
    /// Optional fallback list.
    pub fallbacks: Option<FontFallbacks>,
    /// Stroke weight.
    pub weight: FontWeight,
    /// Slant style.
    pub style: FontStyle,
}

/// Creates a [`Font`] descriptor for `family` with default weight and normal style.
pub fn font(family: impl Into<SharedString>) -> Font {
    Font {
        family: family.into(),
        features: FontFeatures::default(),
        fallbacks: None,
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
    }
}

impl Font {
    /// Sets the font weight to bold.
    pub fn bold(mut self) -> Self {
        self.weight = FontWeight::BOLD;
        self
    }

    /// Sets the font style to italic.
    pub fn italic(mut self) -> Self {
        self.style = FontStyle::Italic;
        self
    }
}

/// Text underline styling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct UnderlineStyle {
    /// Stroke thickness in logical pixels.
    pub thickness: Pixels,
    /// Optional override color.
    pub color: Option<Hsla>,
    /// Whether to draw a wavy/curly underline.
    pub wavy: bool,
}

/// Text strikethrough styling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct StrikethroughStyle {
    /// Stroke thickness in logical pixels.
    pub thickness: Pixels,
    /// Optional override color.
    pub color: Option<Hsla>,
}

/// Styled run of text passed to [`TextSystem`] shaping methods.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextRun {
    /// Byte length of this run in UTF-8.
    pub len: usize,
    /// Font descriptor.
    pub font: Font,
    /// Text color.
    pub color: Hsla,
    /// Optional background highlight color.
    pub background_color: Option<Hsla>,
    /// Optional underline.
    pub underline: Option<UnderlineStyle>,
    /// Optional strikethrough.
    pub strikethrough: Option<StrikethroughStyle>,
}

/// Decoration attributes for a shaped run segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecorationRun {
    /// Run length in UTF-8 bytes.
    pub len: u32,
    /// Text color.
    pub color: Hsla,
    /// Optional background color.
    pub background_color: Option<Hsla>,
    /// Optional underline style.
    pub underline: Option<UnderlineStyle>,
    /// Optional strikethrough style.
    pub strikethrough: Option<StrikethroughStyle>,
}

/// Resolved font run passed to [`TextBackend::layout_line`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontRun {
    /// Run length in UTF-8 bytes.
    pub len: usize,
    /// Resolved font handle.
    pub font_id: FontId,
}

/// Glyph identifier within a font face (`0` = `.notdef`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct GlyphId(pub u32);

/// Font-wide unscaled metrics in font design units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontMetrics {
    /// Design units per em.
    pub units_per_em: u32,
    /// Ascender height (positive above baseline).
    pub ascent: f32,
    /// Descender depth (positive or negative depending on font; stored positive downward magnitude).
    pub descent: f32,
    /// Leading gap between lines.
    pub line_gap: f32,
    /// Underline vertical offset.
    pub underline_position: f32,
    /// Underline thickness.
    pub underline_thickness: f32,
    /// Cap height.
    pub cap_height: f32,
    /// X-height.
    pub x_height: f32,
    /// Enclosing glyph bounding box in font design units.
    pub bounding_box: Bounds<f32>,
}

impl Default for FontMetrics {
    fn default() -> Self {
        Self {
            units_per_em: 1000,
            ascent: 800.0,
            descent: 200.0,
            line_gap: 0.0,
            underline_position: -100.0,
            underline_thickness: 50.0,
            cap_height: 700.0,
            x_height: 500.0,
            bounding_box: Bounds::new(point(0.0, -200.0), size(1000.0, 1000.0)),
        }
    }
}

impl FontMetrics {
    /// Returns scaled ascent in [`Pixels`] for `font_size`.
    pub fn ascent(&self, font_size: Pixels) -> Pixels {
        let upem = self.units_per_em.max(1) as f32;
        px((self.ascent / upem) * font_size.0)
    }

    /// Returns scaled descent in [`Pixels`] for `font_size`.
    pub fn descent(&self, font_size: Pixels) -> Pixels {
        let upem = self.units_per_em.max(1) as f32;
        px((self.descent.abs() / upem) * font_size.0)
    }

    /// Returns the scaled bounding box in [`Pixels`].
    pub fn bounding_box(&self, font_size: Pixels) -> Bounds<Pixels> {
        let scale = font_size.0 / (self.units_per_em.max(1) as f32);
        self.bounding_box.map(|v| px(v * scale))
    }
}

/// Parameters controlling glyph rasterization and atlas keying.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderGlyphParams {
    /// Resolved font identifier.
    pub font_id: FontId,
    /// Glyph identifier inside `font_id`.
    pub glyph_id: GlyphId,
    /// Logical font size.
    pub font_size: Pixels,
    /// Subpixel phase offset `(0..4, 0..4)`.
    pub subpixel_variant: Point<u8>,
    /// Display scale factor.
    pub scale_factor: f32,
    /// Whether this glyph should be rasterized as a polychrome emoji bitmap.
    pub is_emoji: bool,
}

impl Eq for RenderGlyphParams {}

impl Hash for RenderGlyphParams {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.font_id.hash(state);
        self.glyph_id.hash(state);
        self.font_size.hash(state);
        self.subpixel_variant.hash(state);
        self.scale_factor.to_bits().hash(state);
        self.is_emoji.hash(state);
    }
}

/// A positioned glyph emitted by line shaping.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapedGlyph {
    /// Glyph ID within the run's font.
    pub id: GlyphId,
    /// Position relative to line origin.
    pub position: Point<Pixels>,
    /// UTF-8 byte index of the character cluster in the source line.
    pub index: usize,
    /// Whether this glyph is a color emoji.
    pub is_emoji: bool,
}

/// A run of shaped glyphs sharing a single [`FontId`].
#[derive(Clone, Debug, PartialEq)]
pub struct ShapedRun {
    /// Font used for all glyphs in this run.
    pub font_id: FontId,
    /// Shaped glyphs in visual order.
    pub glyphs: Vec<ShapedGlyph>,
}

/// Result of shaping a single line of text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LineLayout {
    /// Font size used to shape this line.
    pub font_size: Pixels,
    /// Total horizontal advance width.
    pub width: Pixels,
    /// Line ascent above baseline.
    pub ascent: Pixels,
    /// Line descent below baseline.
    pub descent: Pixels,
    /// Shaped font runs.
    pub runs: Vec<ShapedRun>,
    /// Length of the shaped text in UTF-8 bytes.
    pub len: usize,
}

impl LineLayout {
    /// Computes the horizontal x-offset for UTF-8 byte `index`.
    pub fn x_for_index(&self, index: usize) -> Pixels {
        for run in &self.runs {
            for glyph in &run.glyphs {
                if glyph.index >= index {
                    return glyph.position.x;
                }
            }
        }
        self.width
    }

    /// Finds the nearest UTF-8 byte index for horizontal coordinate `x`.
    pub fn index_for_x(&self, x: Pixels) -> Option<usize> {
        if x <= Pixels::ZERO {
            return Some(0);
        }
        for run in &self.runs {
            for glyph in &run.glyphs {
                if glyph.position.x >= x {
                    return Some(glyph.index);
                }
            }
        }
        Some(self.len)
    }
}

/// A shaped and decorated single line of text.
#[derive(Clone, Default, Debug)]
pub struct ShapedLine {
    /// Shared layout metrics and runs.
    pub layout: Arc<LineLayout>,
    /// Original line text.
    pub text: SharedString,
    /// Decoration runs covering the line.
    pub decoration_runs: Vec<DecorationRun>,
}

impl Deref for ShapedLine {
    type Target = LineLayout;

    fn deref(&self) -> &Self::Target {
        &self.layout
    }
}

impl ShapedLine {
    /// Returns the length of the line in UTF-8 bytes.
    pub fn len(&self) -> usize {
        self.layout.len
    }

    /// Returns `true` if the shaped line is empty.
    pub fn is_empty(&self) -> bool {
        self.layout.len == 0
    }

    /// Returns a copy with `layout.len` overridden (e.g. for invisible placeholders).
    pub fn with_len(mut self, len: usize) -> Self {
        let layout = self.layout.as_ref();
        self.layout = Arc::new(LineLayout {
            font_size: layout.font_size,
            width: layout.width,
            ascent: layout.ascent,
            descent: layout.descent,
            runs: layout.runs.clone(),
            len,
        });
        self
    }
}

/// Line wrapping and truncation helper bound to a font and size.
#[derive(Clone, Debug)]
pub struct LineWrapper {
    font_id: FontId,
    font_size: Pixels,
    char_width: Pixels,
}

impl LineWrapper {
    /// Creates a new [`LineWrapper`].
    pub fn new(font_id: FontId, font_size: Pixels, char_width: Pixels) -> Self {
        Self {
            font_id,
            font_size,
            char_width: if char_width.0 > 0.0 {
                char_width
            } else {
                px((font_size.0 * 0.6).max(1.0))
            },
        }
    }

    /// Truncates `line` with `truncation_suffix` so it fits within `truncate_width`.
    pub fn truncate_line(
        &mut self,
        line: SharedString,
        truncate_width: Pixels,
        truncation_suffix: &str,
        runs: &mut Vec<TextRun>,
    ) -> SharedString {
        let total_width = px((line.chars().count() as f32) * self.char_width.0);
        if total_width <= truncate_width {
            return line;
        }
        let suffix_chars = truncation_suffix.chars().count();
        let max_chars = ((truncate_width.0 / self.char_width.0).floor().max(0.0)) as usize;
        let keep_chars = max_chars.saturating_sub(suffix_chars);

        let mut kept_bytes = 0;
        for (idx, ch) in line.char_indices().take(keep_chars) {
            kept_bytes = idx + ch.len_utf8();
        }
        let mut out = String::with_capacity(kept_bytes + truncation_suffix.len());
        out.push_str(&line[..kept_bytes]);
        out.push_str(truncation_suffix);

        let new_len = out.len();
        let mut remaining = new_len;
        runs.retain_mut(|run| {
            if remaining == 0 {
                return false;
            }
            if run.len > remaining {
                run.len = remaining;
                remaining = 0;
            } else {
                remaining -= run.len;
            }
            true
        });

        SharedString::new(out)
    }

    /// Computes wrap byte boundaries for `line` at `wrap_width`.
    pub fn wrap_line(&mut self, line: &str, wrap_width: Pixels) -> Vec<Range<usize>> {
        if line.is_empty() {
            return vec![Range { start: 0, end: 0 }];
        }
        let max_chars = ((wrap_width.0 / self.char_width.0).floor().max(1.0)) as usize;
        let mut ranges = Vec::new();
        let mut start = 0;
        let mut count = 0;
        for (idx, ch) in line.char_indices() {
            if count >= max_chars && idx > start {
                ranges.push(start..idx);
                start = idx;
                count = 0;
            }
            let _ = ch;
            count += 1;
        }
        if start <= line.len() {
            ranges.push(start..line.len());
        }
        ranges
    }
}

/// Pooled handle wrapping a [`LineWrapper`] and returning it on drop.
pub struct LineWrapperHandle {
    wrapper: LineWrapper,
    text_system: Arc<TextSystem>,
}

impl Drop for LineWrapperHandle {
    fn drop(&mut self) {
        let key = FontIdWithSize {
            font_id: self.wrapper.font_id,
            font_size: self.wrapper.font_size,
        };
        let returned = LineWrapper {
            font_id: self.wrapper.font_id,
            font_size: self.wrapper.font_size,
            char_width: self.wrapper.char_width,
        };
        let mut pool = self.text_system.wrapper_pool.lock();
        pool.entry(key).or_default().push(returned);
    }
}

impl Deref for LineWrapperHandle {
    type Target = LineWrapper;

    fn deref(&self) -> &Self::Target {
        &self.wrapper
    }
}

impl DerefMut for LineWrapperHandle {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.wrapper
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static INK_TEST_GLYPHS: Cell<bool> = const { Cell::new(false) };
    static LAYOUT_LINE_CALLS: Cell<usize> = const { Cell::new(0) };
}

/// Enables or disables em-box glyph rasterization on the current thread for headless visual tests.
#[cfg(any(test, feature = "test-support"))]
pub fn ink_test_glyphs(enabled: bool) {
    INK_TEST_GLYPHS.with(|cell| cell.set(enabled));
}

/// Returns whether test glyph inking is currently enabled on this thread.
#[cfg(any(test, feature = "test-support"))]
pub fn test_glyphs_inked() -> bool {
    INK_TEST_GLYPHS.with(Cell::get)
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn record_layout_line_call() {
    LAYOUT_LINE_CALLS.with(|cell| cell.set(cell.get().saturating_add(1)));
}

/// Resets the per-thread `TextBackend::layout_line` invocation counter to zero for tests.
#[cfg(any(test, feature = "test-support"))]
pub fn reset_layout_line_calls_for_test() {
    LAYOUT_LINE_CALLS.with(|cell| cell.set(0));
}

/// Returns the number of `TextBackend::layout_line` calls recorded on the current thread.
#[cfg(any(test, feature = "test-support"))]
pub fn layout_line_calls_for_test() -> usize {
    LAYOUT_LINE_CALLS.with(Cell::get)
}

/// Platform text shaping and rasterization backend (implemented by CoreText in M3).
pub trait TextBackend: Send + Sync + 'static {
    /// Registers raw font file bytes with the backend.
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()>;

    /// Lists all available font family names.
    fn all_font_names(&self) -> Vec<String>;

    /// The family the system uses for `monospace`, if it says and is right.
    fn system_monospace_family(&self) -> Option<String> {
        None
    }

    /// Resolves a [`Font`] descriptor into a generational [`FontId`].
    fn resolve_font(&self, descriptor: &Font) -> Result<FontId>;

    /// Returns unscaled font metrics for `font_id`.
    fn font_metrics(&self, font_id: FontId) -> FontMetrics;

    /// Returns scaled ascent in logical pixels.
    fn ascent(&self, font_id: FontId, font_size: Pixels) -> Pixels {
        self.font_metrics(font_id).ascent(font_size)
    }

    /// Returns scaled descent in logical pixels.
    fn descent(&self, font_id: FontId, font_size: Pixels) -> Pixels {
        self.font_metrics(font_id).descent(font_size)
    }

    /// Returns the baseline y-offset inside a line of height `line_height`.
    fn baseline_offset(&self, font_id: FontId, font_size: Pixels, line_height: Pixels) -> Pixels {
        let ascent = self.ascent(font_id, font_size);
        let descent = self.descent(font_id, font_size);
        (line_height - ascent - descent) / 2.0 + ascent
    }

    /// Looks up the glyph identifier for `ch` in `font_id`.
    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId>;

    /// Returns unscaled typographic bounding box in design units.
    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>>;

    /// Returns unscaled advance width/height in design units.
    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>>;

    /// Computes rasterization bounds in physical device pixels.
    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>>;

    /// Rasterizes a glyph into an `R8` (monochrome) or `RGBA8` (emoji) pixel buffer.
    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)>;

    /// Shapes a single line of text across resolved [`FontRun`]s.
    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout;
}

#[derive(Hash, Eq, PartialEq)]
struct FontIdWithSize {
    font_id: FontId,
    font_size: Pixels,
}

/// High-level text shaping, font resolution, and wrapper pooling subsystem.
pub struct TextSystem {
    backend: Arc<dyn TextBackend>,
    font_ids_by_font: RwLock<FxHashMap<Font, Result<FontId>>>,
    font_metrics: RwLock<FxHashMap<FontId, FontMetrics>>,
    wrapper_pool: Mutex<FxHashMap<FontIdWithSize, Vec<LineWrapper>>>,
    fallback_font_stack: Vec<Font>,
}

impl TextSystem {
    /// Creates a [`TextSystem`] backed by `backend`.
    pub fn new(backend: Arc<dyn TextBackend>) -> Self {
        Self {
            backend,
            font_ids_by_font: RwLock::default(),
            font_metrics: RwLock::default(),
            wrapper_pool: Mutex::default(),
            // Names listed here are also reported as installed, so Linux names
            // only the one its backend always resolves.
            fallback_font_stack: if cfg!(target_os = "linux") {
                vec![font(".SystemUIFont")]
            } else {
                vec![
                    font("Menlo"),
                    font("Helvetica"),
                    font("Arial"),
                    font(".SystemUIFont"),
                ]
            },
        }
    }

    /// Returns a reference to the underlying [`TextBackend`].
    pub fn backend(&self) -> &Arc<dyn TextBackend> {
        &self.backend
    }

    /// Lists all available font family names from the backend plus fallback defaults.
    pub fn all_font_names(&self) -> Vec<String> {
        let mut names = self.backend.all_font_names();
        for fallback in &self.fallback_font_stack {
            names.push(fallback.family.to_string());
        }
        names.push(".SystemUIFont".to_owned());
        names.sort();
        names.dedup();
        names
    }

    /// The family the system uses for `monospace`, if it says and is right.
    pub fn system_monospace_family(&self) -> Option<String> {
        self.backend.system_monospace_family()
    }

    /// Registers font file data with the backend.
    pub fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        self.backend.add_fonts(fonts)?;
        self.font_ids_by_font.write().clear();
        Ok(())
    }

    fn font_id(&self, descriptor: &Font) -> Result<FontId> {
        {
            let guard = self.font_ids_by_font.read();
            if let Some(cached) = guard.get(descriptor) {
                return cached.clone();
            }
        }
        let resolved = self.backend.resolve_font(descriptor);
        self.font_ids_by_font
            .write()
            .insert(descriptor.clone(), resolved.clone());
        resolved
    }

    /// Resolves `descriptor`, falling back through the default font stack.
    pub fn resolve_font(&self, descriptor: &Font) -> FontId {
        if let Ok(id) = self.font_id(descriptor) {
            return id;
        }
        for fallback in &self.fallback_font_stack {
            if let Ok(id) = self.font_id(fallback) {
                return id;
            }
        }
        FontId::INVALID
    }

    /// Returns cached or backend-queried [`FontMetrics`] for `font_id`.
    pub fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        {
            let guard = self.font_metrics.read();
            if let Some(metrics) = guard.get(&font_id) {
                return *metrics;
            }
        }
        let metrics = self.backend.font_metrics(font_id);
        self.font_metrics.write().insert(font_id, metrics);
        metrics
    }

    /// Returns scaled ascent for `font_id` at `font_size`.
    pub fn ascent(&self, font_id: FontId, font_size: Pixels) -> Pixels {
        self.backend.ascent(font_id, font_size)
    }

    /// Returns scaled descent for `font_id` at `font_size`.
    pub fn descent(&self, font_id: FontId, font_size: Pixels) -> Pixels {
        self.backend.descent(font_id, font_size)
    }

    /// Returns baseline offset for `font_id` within `line_height`.
    pub fn baseline_offset(
        &self,
        font_id: FontId,
        font_size: Pixels,
        line_height: Pixels,
    ) -> Pixels {
        self.backend
            .baseline_offset(font_id, font_size, line_height)
    }

    /// Shapes a single line of text with decoration runs.
    pub fn shape_line(
        &self,
        text: SharedString,
        font_size: Pixels,
        runs: &[TextRun],
        force_width: Option<Pixels>,
    ) -> ShapedLine {
        let mut font_runs = Vec::with_capacity(runs.len());
        let mut decoration_runs = Vec::with_capacity(runs.len());

        for run in runs {
            if run.len == 0 {
                continue;
            }
            let font_id = self.resolve_font(&run.font);
            font_runs.push(FontRun {
                len: run.len,
                font_id,
            });
            decoration_runs.push(DecorationRun {
                len: run.len as u32,
                color: run.color,
                background_color: run.background_color,
                underline: run.underline,
                strikethrough: run.strikethrough,
            });
        }

        if font_runs.is_empty() && !text.is_empty() {
            let default_font = self.resolve_font(&font(".SystemUIFont"));
            font_runs.push(FontRun {
                len: text.len(),
                font_id: default_font,
            });
        }

        let mut layout = self.backend.layout_line(&text, font_size, &font_runs);
        if let Some(width) = force_width {
            layout.width = width;
        }
        ShapedLine {
            layout: Arc::new(layout),
            text,
            decoration_runs,
        }
    }

    /// Acquires a pooled [`LineWrapperHandle`] for `font` and `font_size`.
    pub fn line_wrapper(
        self: &Arc<Self>,
        descriptor: Font,
        font_size: Pixels,
    ) -> LineWrapperHandle {
        let font_id = self.resolve_font(&descriptor);
        let key = FontIdWithSize { font_id, font_size };
        let pooled = self.wrapper_pool.lock().get_mut(&key).and_then(Vec::pop);
        let wrapper = match pooled {
            Some(w) => w,
            None => {
                let char_width = self
                    .backend
                    .glyph_for_char(font_id, 'm')
                    .and_then(|gid| self.backend.advance(font_id, gid).ok())
                    .map(|sz| {
                        let upem = self.font_metrics(font_id).units_per_em.max(1) as f32;
                        px((sz.width / upem) * font_size.0)
                    })
                    .unwrap_or_else(|| px(font_size.0 * 0.6));
                LineWrapper::new(font_id, font_size, char_width)
            }
        };
        LineWrapperHandle {
            wrapper,
            text_system: Arc::clone(self),
        }
    }
}

/// Per-window text system wrapper exposing line shaping and layout helpers.
pub struct WindowTextSystem {
    text_system: Arc<TextSystem>,
}

impl WindowTextSystem {
    /// Creates a [`WindowTextSystem`] wrapping `text_system`.
    pub fn new(text_system: Arc<TextSystem>) -> Self {
        Self { text_system }
    }

    /// Returns the underlying shared [`TextSystem`].
    pub fn text_system(&self) -> &Arc<TextSystem> {
        &self.text_system
    }

    /// Shapes a single line of text with optional fixed width.
    pub fn shape_line(
        &self,
        text: SharedString,
        font_size: Pixels,
        runs: &[TextRun],
        force_width: Option<Pixels>,
    ) -> ShapedLine {
        self.text_system
            .shape_line(text, font_size, runs, force_width)
    }

    /// Acquires a [`LineWrapperHandle`] for `font` and `font_size`.
    pub fn line_wrapper(&self, font: Font, font_size: Pixels) -> LineWrapperHandle {
        self.text_system.line_wrapper(font, font_size)
    }
}

impl Deref for WindowTextSystem {
    type Target = TextSystem;

    fn deref(&self) -> &Self::Target {
        &self.text_system
    }
}

/// OS window interface implemented by `MacWindow` (M3) and `TestWindow` / `HeadlessWindow`.
pub trait PlatformWindow {
    /// Window outer bounds in screen coordinates.
    fn bounds(&self) -> Bounds<Pixels>;

    /// Returns `true` if the window is maximized.
    fn is_maximized(&self) -> bool {
        false
    }

    /// Returns the window's bounds and state variant.
    fn window_bounds(&self) -> WindowBounds {
        WindowBounds::Windowed(self.bounds())
    }

    /// Returns content size in logical pixels.
    fn content_size(&self) -> Size<Pixels>;

    /// Resizes the window's content area.
    fn resize(&mut self, size: Size<Pixels>);

    /// Returns the backing scale factor (e.g. `1.0` or `2.0`).
    fn scale_factor(&self) -> f32;

    /// Returns the current window appearance.
    fn appearance(&self) -> WindowAppearance {
        WindowAppearance::Light
    }

    /// Returns the display currently hosting the window.
    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        None
    }

    /// Current mouse cursor position in window-local logical pixels.
    fn mouse_position(&self) -> Point<Pixels>;

    /// Current modifier state.
    fn modifiers(&self) -> Modifiers;

    /// Current capslock state.
    fn capslock(&self) -> Capslock {
        Capslock::default()
    }

    /// Installs the active IME input handler.
    fn set_input_handler(&mut self, input_handler: PlatformInputHandler);

    /// Takes ownership of the installed IME input handler.
    fn take_input_handler(&mut self) -> Option<PlatformInputHandler>;

    /// Focuses and activates this window.
    fn activate(&self);

    /// Returns `true` if this window is currently active/key.
    fn is_active(&self) -> bool;

    /// Returns `true` if the pointer is hovering over this window.
    fn is_hovered(&self) -> bool {
        false
    }

    /// Sets the window title.
    fn set_title(&mut self, title: &str);

    /// Returns the current window title.
    fn get_title(&self) -> String {
        String::new()
    }

    /// Configures background material/opacity.
    fn set_background_appearance(&self, _background_appearance: WindowBackgroundAppearance) {}

    /// Minimizes the window.
    fn minimize(&self) {}

    /// Zooms/maximizes the window.
    fn zoom(&self) {}

    /// Toggles fullscreen mode.
    fn toggle_fullscreen(&self) {}

    /// Returns `true` if currently fullscreen.
    fn is_fullscreen(&self) -> bool {
        false
    }

    /// Marks the document-edited indicator on macOS.
    fn set_edited(&mut self, _edited: bool) {}

    /// Updates the OS IME candidate window position.
    fn update_ime_position(&self, _bounds: Bounds<Pixels>) {}

    /// Sets the cursor style for this window.
    fn set_cursor_style(&self, _style: CursorStyle) {}

    /// Says which cursor style the window wants now, after each frame and each
    /// pointer move: the arrow if nothing under the pointer wants another. For
    /// platforms that keep the last style until told otherwise.
    fn wanted_cursor_style(&self, _style: CursorStyle) {}

    /// Registers the frame callback.
    fn on_request_frame(&self, _callback: Box<dyn FnMut(RequestFrameOptions)>) {}

    /// Registers the input event callback.
    fn on_input(&self, _callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {}

    /// Registers the active status change callback.
    fn on_active_status_change(&self, _callback: Box<dyn FnMut(bool)>) {}

    /// Registers the hover status change callback.
    fn on_hover_status_change(&self, _callback: Box<dyn FnMut(bool)>) {}

    /// Registers the resize callback.
    fn on_resize(&self, _callback: Box<dyn FnMut(Size<Pixels>, f32)>) {}

    /// Registers the move callback.
    fn on_moved(&self, _callback: Box<dyn FnMut()>) {}

    /// Registers the close-confirmation callback.
    fn on_should_close(&self, _callback: Box<dyn FnMut() -> bool>) {}

    /// Registers the window-closed callback.
    fn on_close(&self, _callback: Box<dyn FnOnce()>) {}

    /// Registers the appearance-changed callback.
    fn on_appearance_changed(&self, _callback: Box<dyn FnMut()>) {}

    /// Enables or pauses platform frame callbacks (e.g. `CVDisplayLink`).
    fn set_frame_delivery(&self, _active: bool) {}

    /// Returns a waker that restarts paused frame callbacks.
    fn frame_waker(&self) -> Option<FrameWaker> {
        None
    }

    /// Notifies the window that GPU presentation finished for a frame.
    fn completed_frame(&self) {}

    /// Returns a mutable reference to this window's GPU backend, if present.
    fn gpu_backend_mut(&mut self) -> Option<&mut dyn crate::gpu::GpuBackend> {
        None
    }

    /// Returns the window's mutable `Any` view for test window downcasting.
    #[cfg(any(test, feature = "test-support"))]
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any;
}

/// Platform runtime abstraction implemented by `MacPlatform` (M3), `TestPlatform` (M1c),
/// and internal `HeadlessPlatform` (M1a).
pub trait Platform: 'static {
    /// Returns the background task executor.
    fn background_executor(&self) -> BackgroundExecutor;

    /// Returns the foreground main-thread task executor.
    fn foreground_executor(&self) -> ForegroundExecutor;

    /// Returns the shared text subsystem.
    fn text_system(&self) -> Arc<TextSystem>;

    /// Enters the platform event loop and invokes `on_finish_launching`.
    fn run(&self, on_finish_launching: Box<dyn FnOnce()>);

    /// Terminates the platform event loop.
    fn quit(&self);

    /// Activates the application.
    fn activate(&self, ignoring_other_apps: bool);

    /// Returns all connected displays.
    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>>;

    /// Returns the primary display.
    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        self.displays().into_iter().next()
    }

    /// Returns the currently active window handle, if any.
    fn active_window(&self) -> Option<AnyWindowHandle>;

    /// Opens a platform window for `handle` with `params`.
    fn open_window(
        &self,
        handle: AnyWindowHandle,
        params: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>>;

    /// Returns the current system window appearance.
    fn window_appearance(&self) -> WindowAppearance {
        WindowAppearance::Light
    }

    /// Opens an already-validated URL in the OS handler.
    fn open_url(&self, url: &str);

    /// Registers the OS open-URLs callback.
    fn on_open_urls(&self, callback: Box<dyn FnMut(Vec<String>)>);

    /// Registers the OS quit notification callback.
    fn on_quit(&self, callback: Box<dyn FnMut()>);

    /// Registers the OS dock/icon reopen callback.
    fn on_reopen(&self, callback: Box<dyn FnMut()>);

    /// Registers the asynchronous should-terminate gate callback.
    fn on_should_terminate(&self, callback: Box<dyn FnMut(TerminateReply)>);

    /// Updates the application cursor style.
    fn set_cursor_style(&self, style: CursorStyle);

    /// Writes `item` to the OS clipboard.
    fn write_to_clipboard(&self, item: ClipboardItem);

    /// Reads the current OS clipboard item, if available.
    fn read_from_clipboard(&self) -> Option<ClipboardItem>;

    /// Returns the current keyboard layout identifier.
    fn keyboard_layout(&self) -> String {
        "us".to_owned()
    }

    /// Registers a keyboard layout change callback.
    fn on_keyboard_layout_change(&self, callback: Box<dyn FnMut()>);
}

// ---------------------------------------------------------------------------
// Internal M1a HeadlessPlatform & NoopTextBackend (until M1c TestPlatform)
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct HeadlessDisplay;

impl PlatformDisplay for HeadlessDisplay {
    fn id(&self) -> DisplayId {
        DisplayId(1)
    }

    fn bounds(&self) -> Bounds<Pixels> {
        Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0)))
    }
}

struct NoopTextState {
    fonts: SlotAllocator<FontId>,
    by_family: BTreeMap<String, FontId>,
}

/// Minimal thread-safe [`TextBackend`] used by [`HeadlessPlatform`] in M1a.
pub struct NoopTextBackend {
    state: Mutex<NoopTextState>,
}

impl Default for NoopTextBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl NoopTextBackend {
    /// Creates a new [`NoopTextBackend`] pre-populated with common fallback font slots.
    pub fn new() -> Self {
        let mut fonts = SlotAllocator::new();
        let mut by_family = BTreeMap::new();
        for name in [".SystemUIFont", "Menlo", "Helvetica", "Arial"] {
            let id = fonts.alloc();
            by_family.insert(name.to_owned(), id);
        }
        Self {
            state: Mutex::new(NoopTextState { fonts, by_family }),
        }
    }
}

impl TextBackend for NoopTextBackend {
    fn add_fonts(&self, _fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        Ok(())
    }

    fn all_font_names(&self) -> Vec<String> {
        self.state.lock().by_family.keys().cloned().collect()
    }

    fn resolve_font(&self, descriptor: &Font) -> Result<FontId> {
        let mut state = self.state.lock();
        if let Some(&id) = state.by_family.get(descriptor.family.as_str()) {
            return Ok(id);
        }
        let id = state.fonts.alloc();
        state
            .by_family
            .insert(descriptor.family.as_str().to_owned(), id);
        drop(state);
        Ok(id)
    }

    fn font_metrics(&self, _font_id: FontId) -> FontMetrics {
        FontMetrics::default()
    }

    fn glyph_for_char(&self, _font_id: FontId, ch: char) -> Option<GlyphId> {
        Some(GlyphId(u32::from(ch)))
    }

    fn typographic_bounds(&self, _font_id: FontId, _glyph_id: GlyphId) -> Result<Bounds<f32>> {
        Ok(Bounds::new(point(0.0, 0.0), size(600.0, 800.0)))
    }

    fn advance(&self, _font_id: FontId, _glyph_id: GlyphId) -> Result<Size<f32>> {
        Ok(size(600.0, 0.0))
    }

    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        #[cfg(any(test, feature = "test-support"))]
        if test_glyphs_inked() {
            let px_size = (params.font_size.0 * params.scale_factor).ceil().max(1.0) as i32;
            let descent = (px_size / 4).max(1);
            let ascent = px_size - descent;
            return Ok(Bounds::new(
                point(DevicePixels(0), DevicePixels(-ascent)),
                size(DevicePixels(px_size), DevicePixels(px_size)),
            ));
        }
        let _ = params;
        Ok(Bounds::new(
            point(DevicePixels(0), DevicePixels(0)),
            size(DevicePixels(0), DevicePixels(0)),
        ))
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        let w = raster_bounds.size.width.0.max(0) as usize;
        let h = raster_bounds.size.height.0.max(0) as usize;
        let channels = if params.is_emoji { 4 } else { 1 };
        let fill_byte = {
            #[cfg(any(test, feature = "test-support"))]
            {
                if test_glyphs_inked() { 255 } else { 0 }
            }
            #[cfg(not(any(test, feature = "test-support")))]
            {
                0
            }
        };
        Ok((raster_bounds.size, vec![fill_byte; w * h * channels]))
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        #[cfg(any(test, feature = "test-support"))]
        record_layout_line_call();
        let char_advance = px(font_size.0 * 0.6);
        let mut shaped_runs = Vec::with_capacity(runs.len());
        let mut byte_cursor = 0;
        let mut x = Pixels::ZERO;

        for run in runs {
            let end = (byte_cursor + run.len).min(text.len());
            let slice = text.get(byte_cursor..end).unwrap_or("");
            let mut glyphs = Vec::new();
            for (rel_idx, ch) in slice.char_indices() {
                glyphs.push(ShapedGlyph {
                    id: GlyphId(u32::from(ch)),
                    position: point(x, Pixels::ZERO),
                    index: byte_cursor + rel_idx,
                    is_emoji: false,
                });
                x += char_advance;
            }
            shaped_runs.push(ShapedRun {
                font_id: run.font_id,
                glyphs,
            });
            byte_cursor = end;
        }

        LineLayout {
            font_size,
            width: x,
            ascent: px(font_size.0 * 0.8),
            descent: px(font_size.0 * 0.2),
            runs: shaped_runs,
            len: text.len(),
        }
    }
}

struct HeadlessWindow {
    #[allow(dead_code)]
    handle: AnyWindowHandle,
    bounds: Bounds<Pixels>,
    title: String,
    active: bool,
    input_handler: Option<PlatformInputHandler>,
}

impl PlatformWindow for HeadlessWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }

    fn content_size(&self) -> Size<Pixels> {
        self.bounds.size
    }

    fn resize(&mut self, size: Size<Pixels>) {
        self.bounds.size = size;
    }

    fn scale_factor(&self) -> f32 {
        1.0
    }

    fn appearance(&self) -> WindowAppearance {
        WindowAppearance::Light
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        Some(Rc::new(HeadlessDisplay))
    }

    fn mouse_position(&self) -> Point<Pixels> {
        point(Pixels::ZERO, Pixels::ZERO)
    }

    fn modifiers(&self) -> Modifiers {
        Modifiers::default()
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.input_handler = Some(input_handler);
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.input_handler.take()
    }

    fn activate(&self) {}

    fn is_active(&self) -> bool {
        self.active
    }

    fn set_title(&mut self, title: &str) {
        self.title = title.to_owned();
    }

    fn get_title(&self) -> String {
        self.title.clone()
    }

    #[cfg(any(test, feature = "test-support"))]
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        let _ = self.handle;
        self
    }
}

struct HeadlessCallbacks {
    on_quit: Option<Box<dyn FnMut()>>,
    on_reopen: Option<Box<dyn FnMut()>>,
    on_open_urls: Option<Box<dyn FnMut(Vec<String>)>>,
    on_should_terminate: Option<Box<dyn FnMut(TerminateReply)>>,
    on_keyboard_layout_change: Option<Box<dyn FnMut()>>,
}

/// Minimal internal headless [`Platform`] implementation for M1a before M1c/M3 backends land.
pub(crate) struct HeadlessPlatform {
    dispatcher: Arc<ProdDispatcher>,
    background_executor: BackgroundExecutor,
    foreground_executor: ForegroundExecutor,
    text_system: Arc<TextSystem>,
    clipboard: RefCell<Option<ClipboardItem>>,
    cursor_style: Cell<CursorStyle>,
    active_window: Cell<Option<AnyWindowHandle>>,
    opened_urls: RefCell<Vec<String>>,
    quitting: Rc<AtomicBool>,
    callbacks: RefCell<HeadlessCallbacks>,
}

impl HeadlessPlatform {
    pub(crate) fn new() -> Self {
        let dispatcher = Arc::new(ProdDispatcher::new());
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
            quitting: Rc::new(AtomicBool::new(false)),
            callbacks: RefCell::new(HeadlessCallbacks {
                on_quit: None,
                on_reopen: None,
                on_open_urls: None,
                on_should_terminate: None,
                on_keyboard_layout_change: None,
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn trigger_should_terminate(&self) -> TerminateAnswer {
        let cb_opt = self.callbacks.borrow_mut().on_should_terminate.take();
        let Some(cb) = cb_opt else {
            return TerminateAnswer::Allowed;
        };
        struct Guard<'a> {
            callbacks: &'a RefCell<HeadlessCallbacks>,
            cb: Option<Box<dyn FnMut(TerminateReply)>>,
        }
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                if let Some(cb) = self.cb.take()
                    && let Ok(mut cbs) = self.callbacks.try_borrow_mut()
                    && cbs.on_should_terminate.is_none()
                {
                    cbs.on_should_terminate = Some(cb);
                }
            }
        }
        let mut guard = Guard {
            callbacks: &self.callbacks,
            cb: Some(cb),
        };
        let answer = Rc::new(std::cell::Cell::new(TerminateAnswer::Pending));
        let answer_cb = Rc::clone(&answer);
        let reply = TerminateReply::new(move |allowed| {
            answer_cb.set(if allowed {
                TerminateAnswer::Allowed
            } else {
                TerminateAnswer::Cancelled
            });
        });
        if let Some(cb_ref) = guard.cb.as_mut() {
            cb_ref(reply);
        }
        answer.get()
    }
}

impl Platform for HeadlessPlatform {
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
        self.dispatcher.drain_main_thread();
        let on_quit = self.callbacks.borrow_mut().on_quit.take();
        if let Some(mut cb) = on_quit {
            cb();
        }
    }

    fn quit(&self) {
        self.quitting.store(true, Ordering::SeqCst);
        let on_quit = self.callbacks.borrow_mut().on_quit.take();
        if let Some(mut cb) = on_quit {
            cb();
        }
    }

    fn activate(&self, _ignoring_other_apps: bool) {}

    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        vec![Rc::new(HeadlessDisplay)]
    }

    fn active_window(&self) -> Option<AnyWindowHandle> {
        self.active_window.get()
    }

    fn open_window(
        &self,
        handle: AnyWindowHandle,
        params: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        let title = params
            .titlebar
            .and_then(|tb| tb.title)
            .map(|s| s.as_str().to_owned())
            .unwrap_or_default();
        self.active_window.set(Some(handle));
        Ok(Box::new(HeadlessWindow {
            handle,
            bounds: params.bounds,
            title,
            active: params.focus,
            input_handler: None,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell as StdCell;

    #[test]
    fn terminate_reply_allows_on_drop_and_records_allow_or_cancel() {
        let result = Rc::new(StdCell::new(None));
        {
            let r = Rc::clone(&result);
            let reply = TerminateReply::new(move |allowed| r.set(Some(allowed)));
            drop(reply);
        }
        assert_eq!(result.get(), Some(true));

        let r2 = Rc::clone(&result);
        TerminateReply::new(move |allowed| r2.set(Some(allowed))).cancel();
        assert_eq!(result.get(), Some(false));

        let r3 = Rc::clone(&result);
        TerminateReply::new(move |allowed| r3.set(Some(allowed))).allow();
        assert_eq!(result.get(), Some(true));
    }

    #[test]
    fn window_invalidator_wakes_only_when_paused() {
        let invalidator = WindowInvalidator::new();
        let wakes = Rc::new(StdCell::new(0_usize));
        let wakes_clone = Rc::clone(&wakes);
        invalidator.set_waker(Some(Rc::new(move || {
            wakes_clone.set(wakes_clone.get() + 1);
        })));

        invalidator.set_dirty(true);
        assert_eq!(wakes.get(), 0);

        invalidator.pause();
        invalidator.invalidate_view(EntityId::INVALID);
        assert_eq!(wakes.get(), 1);
        assert!(invalidator.is_dirty());

        // Subsequent invalidation while already awake does not re-trigger waker.
        invalidator.set_dirty(true);
        assert_eq!(wakes.get(), 1);
    }

    #[test]
    fn text_system_and_ink_test_glyphs() {
        let backend = Arc::new(NoopTextBackend::new());
        let ts = Arc::new(TextSystem::new(backend.clone()));
        let font_id = ts.resolve_font(&font("Menlo"));
        assert!(font_id.is_valid());
        assert!(ts.all_font_names().iter().any(|n| n == "Menlo"));

        let params = RenderGlyphParams {
            font_id,
            glyph_id: GlyphId(65),
            font_size: px(16.0),
            subpixel_variant: point(0, 0),
            scale_factor: 2.0,
            is_emoji: false,
        };
        ink_test_glyphs(false);
        let bounds_off = backend.glyph_raster_bounds(&params).unwrap();
        assert_eq!(bounds_off.size, size(DevicePixels(0), DevicePixels(0)));

        ink_test_glyphs(true);
        let bounds_on = backend.glyph_raster_bounds(&params).unwrap();
        assert_eq!(bounds_on.size, size(DevicePixels(32), DevicePixels(32)));
        let (_, pixels) = backend.rasterize_glyph(&params, bounds_on).unwrap();
        assert_eq!(pixels.len(), 32 * 32);
        assert!(pixels.iter().all(|&b| b == 255));
        ink_test_glyphs(false);
    }

    #[test]
    fn line_wrapper_truncate_and_wrap_and_line_layout_positions() {
        let backend = Arc::new(NoopTextBackend::new());
        let ts = Arc::new(TextSystem::new(backend));

        // 1. LineWrapper::truncate_line and LineWrapper::wrap_line
        let mut wrapper = ts.line_wrapper(font("Menlo"), px(10.0));
        // NoopTextBackend advance=600, upem=1000 => char_width = 6.0px.
        let mut runs = vec![
            TextRun {
                len: 4,
                font: font("Menlo"),
                color: crate::geometry::black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            },
            TextRun {
                len: 4,
                font: font("Menlo"),
                color: crate::geometry::black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            },
        ];

        // Within width: unchanged.
        let unchanged = wrapper.truncate_line("abcdefgh".into(), px(48.0), "…", &mut runs);
        assert_eq!(unchanged, "abcdefgh");
        assert_eq!(runs.len(), 2);

        // Narrower width (30px => 5 chars max, 1 suffix char => keep 4 chars + "…").
        let truncated = wrapper.truncate_line("abcdefgh".into(), px(30.0), "…", &mut runs);
        assert_eq!(truncated, "abcd…");
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].len, 4);
        assert_eq!(runs[1].len, "…".len());

        // wrap_line: empty, single line, multi-wrap UTF-8.
        assert_eq!(wrapper.wrap_line("", px(24.0)), vec![0..0]);
        assert_eq!(wrapper.wrap_line("abc", px(24.0)), vec![0..3]);
        assert_eq!(
            wrapper.wrap_line("abcdefg", px(18.0)),
            vec![0..3, 3..6, 6..7]
        );
        // Drop wrapper back into pool and re-acquire.
        drop(wrapper);
        let _reused = ts.line_wrapper(font("Menlo"), px(10.0));

        // 2. TextSystem::shape_line empty-runs fallback & LineLayout::{x_for_index, index_for_x}.
        let shaped = ts.shape_line("abc".into(), px(10.0), &[], None);
        assert_eq!(shaped.runs.len(), 1);
        assert_eq!(shaped.runs[0].glyphs.len(), 3);
        assert_eq!(shaped.len(), 3);
        assert_eq!(shaped.width, px(18.0));

        assert_eq!(shaped.x_for_index(0), px(0.0));
        assert_eq!(shaped.x_for_index(1), px(6.0));
        assert_eq!(shaped.x_for_index(2), px(12.0));
        assert_eq!(shaped.x_for_index(99), px(18.0));

        assert_eq!(shaped.index_for_x(px(-1.0)), Some(0));
        assert_eq!(shaped.index_for_x(px(0.0)), Some(0));
        assert_eq!(shaped.index_for_x(px(5.0)), Some(1));
        assert_eq!(shaped.index_for_x(px(12.0)), Some(2));
        assert_eq!(shaped.index_for_x(px(50.0)), Some(3));

        // 3. TextSystem::add_fonts clears font resolution cache.
        let before = ts.resolve_font(&font("CustomFont"));
        assert!(before.is_valid());
        assert!(!ts.font_ids_by_font.read().is_empty());
        ts.add_fonts(Vec::new()).unwrap();
        assert!(ts.font_ids_by_font.read().is_empty());
    }

    #[test]
    fn key_text_scope_depth_exit_to_and_reset() {
        let mut scope = KeyTextScope::default();
        assert_eq!(scope.depth(), 0);

        scope.enter();
        scope.arm(Some("a".to_owned()));
        assert_eq!(scope.depth(), 1);

        scope.enter();
        scope.enter();
        assert_eq!(scope.depth(), 3);

        // Exit nested orphan frames back to depth 1, preserving outer armed scope.
        scope.exit_to(1);
        assert_eq!(scope.depth(), 1);
        assert!(scope.is_fallback("a", false));

        // Reset clears all scopes; exit_to larger than current length is a safe no-op.
        scope.reset();
        assert_eq!(scope.depth(), 0);
        scope.exit_to(2);
        assert_eq!(scope.depth(), 0);
        assert!(!scope.is_fallback("a", false));
    }
}
