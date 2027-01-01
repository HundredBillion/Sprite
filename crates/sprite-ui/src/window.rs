//! Window state, layout/prepaint/paint lifecycle, input dispatch, focus, tooltips, and scene presentation.

use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::app::{AnyDrag, App, AppContext as _, AsyncWindowContext, Context};
use crate::element::{
    ElementId, GlobalElementId, Hitbox, HitboxBehavior, HitboxId, InteractiveElementState,
    IntoElement as _,
};
use crate::entity::{Entity, SubscriberSet, Subscription};
use crate::focus::{FocusHandle, FocusTree, TabStopMap, TabStopOperation, WindowFocusEvent};
use crate::geometry::{
    Background, Bounds, ContentMask, Corners, DevicePixels, Hsla, Pixels, Point, ScaledPixels,
    SharedString, Size, bounds, point, px, size,
};
#[cfg(any(test, feature = "test-support"))]
use crate::gpu::DrawnPrimitive;
use crate::gpu::atlas::BoundedAtlas;
use crate::gpu::{
    AtlasTextureKind, AtlasTile, GpuBackend, GridCellInstance, GridDecorationInstance,
    TexturePlacementRef,
};
use crate::id::{EntityId, FocusId, FontId, TextureId};
use crate::input::{
    DispatchEventResult, DispatchPhase, FileDropEvent, KeyDownEvent, KeyEvent, KeyUpEvent,
    Keystroke, Modifiers, ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseEvent,
    MouseExitEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, PlatformInputHandler,
    ScrollWheelEvent,
};
use crate::layout::{AvailableSpace, LayoutId, TaffyLayoutEngine};
use crate::platform::{
    AnyWindowHandle, CursorStyle, GlyphId, PlatformWindow, RenderGlyphParams, TextSystem,
    WindowAppearance, WindowInvalidator,
};
use crate::scene::{
    MonochromeSprite, PaintRecording, PaintSurface, PolychromeSource, PolychromeSprite, Quad,
    Scene, Shadow, Underline,
};
use crate::style::{BoxShadow, Refineable as _, Style, TextStyle, TextStyleRefinement};
use crate::view::AnyView;
use crate::widgets::tooltip::{ActiveTooltip, TooltipId};

type WindowCallback = Box<dyn FnMut(&mut Window, &mut App) -> bool>;
type FocusListener = Box<dyn FnMut(&WindowFocusEvent, &mut Window, &mut App) -> bool>;
type FocusLostListener = Box<dyn FnMut(&mut Window, &mut App) -> bool>;
type NextFrameCallback = Box<dyn FnOnce(&mut Window, &mut App)>;
type ShouldCloseCallback = Rc<RefCell<dyn FnMut(&mut Window, &mut App) -> bool>>;
type DragCtor = Rc<dyn Fn(&Point<Pixels>, &mut Window, &mut App) -> AnyDrag>;

pub(crate) type MouseDownListenerFn =
    Rc<RefCell<dyn FnMut(&MouseDownEvent, DispatchPhase, &mut Window, &mut App)>>;
pub(crate) type MouseUpListenerFn =
    Rc<RefCell<dyn FnMut(&MouseUpEvent, DispatchPhase, &mut Window, &mut App)>>;
pub(crate) type MouseMoveListenerFn =
    Rc<RefCell<dyn FnMut(&MouseMoveEvent, DispatchPhase, &mut Window, &mut App)>>;
pub(crate) type MouseExitListenerFn =
    Rc<RefCell<dyn FnMut(&MouseExitEvent, DispatchPhase, &mut Window, &mut App)>>;
pub(crate) type ScrollWheelListenerFn =
    Rc<RefCell<dyn FnMut(&ScrollWheelEvent, DispatchPhase, &mut Window, &mut App)>>;
pub(crate) type FileDropListenerFn =
    Rc<RefCell<dyn FnMut(&FileDropEvent, DispatchPhase, &mut Window, &mut App)>>;
pub(crate) type HoverListenerFn = Rc<RefCell<dyn FnMut(bool, &mut Window, &mut App)>>;
pub(crate) type KeyDownListener =
    Rc<RefCell<dyn FnMut(&KeyDownEvent, DispatchPhase, &mut Window, &mut App)>>;
pub(crate) type KeyUpListener =
    Rc<RefCell<dyn FnMut(&KeyUpEvent, DispatchPhase, &mut Window, &mut App)>>;
pub(crate) type ModifiersChangedListener =
    Rc<RefCell<dyn FnMut(&ModifiersChangedEvent, DispatchPhase, &mut Window, &mut App)>>;
pub(crate) type FrameFocusCallback = Rc<RefCell<dyn FnMut(&mut Window, &mut App)>>;

/// A glyph rasterized directly into a [`Window`]'s GPU glyph atlas, along with its
/// device-pixel bearing offset relative to the line's `(0, 0)` origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RasterizedGlyph {
    /// Atlas tile allocated in the window's monochrome or polychrome glyph atlas.
    pub tile: AtlasTile,
    /// Glyph origin in device pixels relative to the line's `(0, 0)` origin.
    pub device_offset: Point<f32>,
    /// `true` if rasterized into the polychrome (color emoji) atlas.
    pub polychrome: bool,
}

/// Type-erased pointer listener registered for a hitbox or window.
#[derive(Clone)]
pub(crate) enum AnyMouseListener {
    Down(MouseDownListenerFn),
    Up(MouseUpListenerFn),
    DownOut(MouseDownListenerFn),
    UpOut(MouseUpListenerFn),
    Move(MouseMoveListenerFn),
    Exit(MouseExitListenerFn),
    Scroll(ScrollWheelListenerFn),
    Drop(MouseUpListenerFn),
    FileDrop(FileDropListenerFn),
}

/// View containment hierarchy recorded during prepaint so descendant `notify()` marks ancestors dirty.
#[derive(Clone, Debug, Default)]
pub(crate) struct DispatchTree {
    nodes: Vec<DispatchNode>,
    stack: Vec<usize>,
    by_view: FxHashMap<EntityId, usize>,
}

#[derive(Clone, Debug)]
struct DispatchNode {
    view_id: EntityId,
    parent: Option<usize>,
}

impl DispatchTree {
    pub(crate) fn clear(&mut self) {
        self.nodes.clear();
        self.stack.clear();
        self.by_view.clear();
    }

    pub(crate) fn push_view(&mut self, view_id: EntityId) {
        let parent = self.stack.last().copied();
        let idx = self.nodes.len();
        self.nodes.push(DispatchNode { view_id, parent });
        self.stack.push(idx);
        self.by_view.insert(view_id, idx);
    }

    pub(crate) fn pop_view(&mut self) {
        self.stack.pop();
    }

    /// Returns `[root, ..., view_id]` if `view_id` was rendered in this tree.
    pub(crate) fn view_path(&self, view_id: EntityId) -> Vec<EntityId> {
        let Some(&idx) = self.by_view.get(&view_id) else {
            return Vec::new();
        };
        let mut path = Vec::new();
        let mut cur = Some(idx);
        while let Some(node_idx) = cur {
            let Some(node) = self.nodes.get(node_idx) else {
                break;
            };
            path.push(node.view_id);
            cur = node.parent;
        }
        path.reverse();
        path
    }

    pub(crate) fn view_ids(&self) -> impl Iterator<Item = EntityId> + '_ {
        self.by_view.keys().copied()
    }
}

/// Snapshot offsets inside a [`Frame`] used by `AnyView::cached` to replay prepaint state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrepaintRange {
    hitboxes: Range<usize>,
    hitbox_listeners: Range<usize>,
    global_mouse_listeners: Range<usize>,
    hover_listeners: Range<usize>,
    key_down_listeners: Range<usize>,
    key_up_listeners: Range<usize>,
    modifiers_listeners: Range<usize>,
    frame_focus_listeners: Range<usize>,
    input_handlers: Range<usize>,
    cursor_styles: Range<usize>,
    tab_ops: Range<usize>,
    debug_bounds: Range<usize>,
    focus_nodes: Range<usize>,
    view_nodes: Range<usize>,
}

impl PrepaintRange {
    pub(crate) fn merge_paint_listeners(&mut self, paint_range: Self) {
        if self.hitbox_listeners.is_empty() {
            self.hitbox_listeners = paint_range.hitbox_listeners;
        }
        if self.global_mouse_listeners.is_empty() {
            self.global_mouse_listeners = paint_range.global_mouse_listeners;
        }
        if self.hover_listeners.is_empty() {
            self.hover_listeners = paint_range.hover_listeners;
        }
        if self.key_down_listeners.is_empty() {
            self.key_down_listeners = paint_range.key_down_listeners;
        }
        if self.key_up_listeners.is_empty() {
            self.key_up_listeners = paint_range.key_up_listeners;
        }
        if self.modifiers_listeners.is_empty() {
            self.modifiers_listeners = paint_range.modifiers_listeners;
        }
        if self.frame_focus_listeners.is_empty() {
            self.frame_focus_listeners = paint_range.frame_focus_listeners;
        }
        if self.input_handlers.is_empty() {
            self.input_handlers = paint_range.input_handlers;
        }
        if self.cursor_styles.is_empty() {
            self.cursor_styles = paint_range.cursor_styles;
        }
    }
}

/// Index snapshot returned by [`Window::prepaint_index`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrepaintIndex {
    hitboxes: usize,
    hitbox_listeners: usize,
    global_mouse_listeners: usize,
    hover_listeners: usize,
    key_down_listeners: usize,
    key_up_listeners: usize,
    modifiers_listeners: usize,
    frame_focus_listeners: usize,
    input_handlers: usize,
    cursor_styles: usize,
    tab_ops: usize,
    debug_bounds: usize,
    focus_nodes: usize,
    view_nodes: usize,
}

impl PrepaintIndex {
    pub(crate) fn range_to(self, end: Self) -> PrepaintRange {
        PrepaintRange {
            hitboxes: self.hitboxes..end.hitboxes,
            hitbox_listeners: self.hitbox_listeners..end.hitbox_listeners,
            global_mouse_listeners: self.global_mouse_listeners..end.global_mouse_listeners,
            hover_listeners: self.hover_listeners..end.hover_listeners,
            key_down_listeners: self.key_down_listeners..end.key_down_listeners,
            key_up_listeners: self.key_up_listeners..end.key_up_listeners,
            modifiers_listeners: self.modifiers_listeners..end.modifiers_listeners,
            frame_focus_listeners: self.frame_focus_listeners..end.frame_focus_listeners,
            input_handlers: self.input_handlers..end.input_handlers,
            cursor_styles: self.cursor_styles..end.cursor_styles,
            tab_ops: self.tab_ops..end.tab_ops,
            debug_bounds: self.debug_bounds..end.debug_bounds,
            focus_nodes: self.focus_nodes..end.focus_nodes,
            view_nodes: self.view_nodes..end.view_nodes,
        }
    }
}

#[derive(Clone)]
struct HitboxListenerEntry {
    hitbox_id: HitboxId,
    listener: AnyMouseListener,
}

#[derive(Clone)]
struct HoverListenerEntry {
    hitbox_id: HitboxId,
    listener: HoverListenerFn,
}

#[derive(Clone)]
struct KeyDownListenerEntry {
    focus_id: Option<FocusId>,
    listener: KeyDownListener,
}

#[derive(Clone)]
struct KeyUpListenerEntry {
    focus_id: Option<FocusId>,
    listener: KeyUpListener,
}

#[derive(Clone)]
struct ModifiersListenerEntry {
    focus_id: Option<FocusId>,
    listener: ModifiersChangedListener,
}

#[derive(Default)]
struct Frame {
    scene: Scene,
    hitboxes: Vec<Hitbox>,
    hitbox_listeners: Vec<HitboxListenerEntry>,
    global_mouse_listeners: Vec<AnyMouseListener>,
    hover_listeners: Vec<HoverListenerEntry>,
    hovered_hitboxes: FxHashSet<HitboxId>,
    hovered_groups: FxHashSet<SharedString>,
    key_down_listeners: Vec<KeyDownListenerEntry>,
    key_up_listeners: Vec<KeyUpListenerEntry>,
    modifiers_listeners: Vec<ModifiersListenerEntry>,
    frame_focus_listeners: Vec<(FocusId, bool, FrameFocusCallback)>,
    input_handlers: Vec<(FocusId, PlatformInputHandler)>,
    tab_stops: TabStopMap,
    dispatch_tree: DispatchTree,
    debug_bounds_log: Vec<(String, Bounds<Pixels>)>,
    debug_bounds_map: FxHashMap<String, Bounds<Pixels>>,
    recorded_focus_ops: Vec<Option<FocusId>>,
    recorded_view_ops: Vec<Option<EntityId>>,
    active_tooltip: Option<ActiveTooltip>,
    /// Pointer shapes asked for, the topmost last. A shape without a hitbox
    /// applies everywhere.
    cursor_styles: Vec<(Option<HitboxId>, CursorStyle)>,
}

impl Frame {
    fn clear(&mut self) {
        self.scene.clear();
        self.hitboxes.clear();
        self.hitbox_listeners.clear();
        self.global_mouse_listeners.clear();
        self.hover_listeners.clear();
        self.hovered_hitboxes.clear();
        self.hovered_groups.clear();
        self.key_down_listeners.clear();
        self.key_up_listeners.clear();
        self.modifiers_listeners.clear();
        self.frame_focus_listeners.clear();
        self.input_handlers.clear();
        self.tab_stops.clear();
        self.dispatch_tree.clear();
        self.debug_bounds_log.clear();
        self.debug_bounds_map.clear();
        self.recorded_focus_ops.clear();
        self.recorded_view_ops.clear();
        self.active_tooltip = None;
        self.cursor_styles.clear();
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct WindowGlyphKey {
    font_id: FontId,
    glyph_id: GlyphId,
    font_size_bits: u32,
    scale_bits: u32,
    subpixel_x: u8,
    subpixel_y: u8,
    is_emoji: bool,
}

impl WindowGlyphKey {
    fn from_params(params: &RenderGlyphParams) -> Self {
        Self {
            font_id: params.font_id,
            glyph_id: params.glyph_id,
            font_size_bits: params.font_size.0.to_bits(),
            scale_bits: params.scale_factor.to_bits(),
            subpixel_x: params.subpixel_variant.x,
            subpixel_y: params.subpixel_variant.y,
            is_emoji: params.is_emoji,
        }
    }

    const fn params(self) -> RenderGlyphParams {
        RenderGlyphParams {
            font_id: self.font_id,
            glyph_id: self.glyph_id,
            font_size: px(f32::from_bits(self.font_size_bits)),
            subpixel_variant: point(self.subpixel_x, self.subpixel_y),
            scale_factor: f32::from_bits(self.scale_bits),
            is_emoji: self.is_emoji,
        }
    }
}

/// Complete window runtime holding layout engine, scene graph, hitboxes, focus tree,
/// element state, tooltip overlay, and platform window handle.
pub struct Window {
    pub(crate) handle: AnyWindowHandle,
    pub(crate) root: Option<AnyView>,
    focus: Option<FocusId>,
    focus_enabled: bool,
    pub(crate) focus_tree: FocusTree,
    input_handlers: Vec<Option<PlatformInputHandler>>,
    active: bool,
    viewport_size: Size<Pixels>,
    scale_factor: f32,
    modifiers: Modifiers,
    mouse_position: Point<Pixels>,
    appearance: WindowAppearance,
    rem_size: Pixels,
    theme_gen: u64,
    pub(crate) dirty: bool,
    pub(crate) removed: bool,
    pub(crate) refreshing: bool,
    pub(crate) dirty_views: FxHashSet<EntityId>,
    pub(crate) invalidator: Rc<WindowInvalidator>,
    layout_engine: TaffyLayoutEngine,
    rendered_frame: Frame,
    next_frame: Frame,
    element_states: FxHashMap<(GlobalElementId, TypeId), Box<dyn Any>>,
    element_id_stack: Vec<ElementId>,
    content_mask_stack: Vec<ContentMask<Pixels>>,
    text_style_stack: Vec<TextStyle>,
    element_offset_stack: Vec<Point<Pixels>>,
    element_opacity_stack: Vec<f32>,
    next_hitbox_id: u64,
    next_tooltip_id: u64,
    use_state_counter: usize,
    pending_drag: Option<(Point<Pixels>, DragCtor)>,
    last_rendered_focus_path: Vec<FocusId>,
    should_close_callbacks: Vec<ShouldCloseCallback>,
    pub(crate) focus_listeners: SubscriberSet<FocusId, FocusListener>,
    pub(crate) focus_lost_listeners: SubscriberSet<(), FocusLostListener>,
    pub(crate) bounds_observers: SubscriberSet<(), WindowCallback>,
    pub(crate) activation_observers: SubscriberSet<(), WindowCallback>,
    pub(crate) appearance_observers: SubscriberSet<(), WindowCallback>,
    pending_focus_transitions: VecDeque<(Vec<FocusId>, Vec<FocusId>)>,
    dispatching_focus_transitions: Rc<Cell<bool>>,
    pending_bounds_notifications: usize,
    dispatching_bounds: Rc<Cell<bool>>,
    pending_activation_notifications: usize,
    dispatching_activation: Rc<Cell<bool>>,
    pending_appearance_notifications: usize,
    dispatching_appearance: Rc<Cell<bool>>,
    next_frame_callbacks: Vec<NextFrameCallback>,
    platform_window: Box<dyn PlatformWindow>,
    text_system: Arc<TextSystem>,
    glyph_atlas_mono: BoundedAtlas<WindowGlyphKey>,
    glyph_atlas_poly: BoundedAtlas<WindowGlyphKey>,
    glyph_raster_bounds: FxHashMap<WindowGlyphKey, Bounds<DevicePixels>>,
    glyph_frame_index: u64,
    render_image_textures: FxHashMap<u64, TextureId>,
}

impl Window {
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn new(
        handle: AnyWindowHandle,
        platform_window: Box<dyn PlatformWindow>,
        text_system: Arc<TextSystem>,
        invalidator: Rc<WindowInvalidator>,
    ) -> Self {
        Self::new_with_limits(handle, platform_window, text_system, invalidator, None)
    }

    pub(crate) fn new_with_limits(
        handle: AnyWindowHandle,
        platform_window: Box<dyn PlatformWindow>,
        text_system: Arc<TextSystem>,
        invalidator: Rc<WindowInvalidator>,
        atlas_page_size: Option<u32>,
    ) -> Self {
        let page_size = atlas_page_size.unwrap_or(crate::gpu::atlas::DEFAULT_ATLAS_PAGE_SIZE);
        let viewport_size = platform_window.content_size();
        let scale_factor = platform_window.scale_factor();
        let active = platform_window.is_active();
        let appearance = platform_window.appearance();
        let modifiers = platform_window.modifiers();
        let mouse_position = platform_window.mouse_position();

        Self {
            handle,
            root: None,
            focus: None,
            focus_enabled: true,
            focus_tree: FocusTree::default(),
            input_handlers: Vec::new(),
            active,
            viewport_size,
            scale_factor,
            modifiers,
            mouse_position,
            appearance,
            rem_size: px(16.0),
            theme_gen: 1,
            dirty: true,
            removed: false,
            refreshing: false,
            dirty_views: FxHashSet::default(),
            invalidator,
            layout_engine: TaffyLayoutEngine::new(),
            rendered_frame: Frame::default(),
            next_frame: Frame::default(),
            element_states: FxHashMap::default(),
            element_id_stack: Vec::new(),
            content_mask_stack: vec![ContentMask {
                bounds: Bounds::new(Point::default(), viewport_size),
            }],
            text_style_stack: vec![TextStyle::default()],
            element_offset_stack: vec![Point::default()],
            element_opacity_stack: vec![1.0],
            next_hitbox_id: 1,
            next_tooltip_id: 1,
            use_state_counter: 0,
            pending_drag: None,
            last_rendered_focus_path: Vec::new(),
            should_close_callbacks: Vec::new(),
            focus_listeners: SubscriberSet::new(),
            focus_lost_listeners: SubscriberSet::new(),
            bounds_observers: SubscriberSet::new(),
            activation_observers: SubscriberSet::new(),
            appearance_observers: SubscriberSet::new(),
            pending_focus_transitions: VecDeque::new(),
            dispatching_focus_transitions: Rc::new(Cell::new(false)),
            pending_bounds_notifications: 0,
            dispatching_bounds: Rc::new(Cell::new(false)),
            pending_activation_notifications: 0,
            dispatching_activation: Rc::new(Cell::new(false)),
            pending_appearance_notifications: 0,
            dispatching_appearance: Rc::new(Cell::new(false)),
            next_frame_callbacks: Vec::new(),
            platform_window,
            text_system,
            glyph_atlas_mono: BoundedAtlas::with_page_size_and_cap(
                AtlasTextureKind::Monochrome,
                page_size,
                crate::gpu::atlas::ATLAS_BYTE_CAP,
            ),
            glyph_atlas_poly: BoundedAtlas::with_page_size_and_cap(
                AtlasTextureKind::Polychrome,
                page_size,
                crate::gpu::atlas::ATLAS_BYTE_CAP,
            ),
            glyph_raster_bounds: FxHashMap::default(),
            glyph_frame_index: 1,
            render_image_textures: FxHashMap::default(),
        }
    }

    /// Returns the window's [`AnyWindowHandle`].
    pub fn window_handle(&self) -> AnyWindowHandle {
        self.handle
    }

    /// Returns the shared [`TextSystem`].
    pub fn text_system(&self) -> &Arc<TextSystem> {
        &self.text_system
    }

    /// Returns the root `rem` font size (default `16px`).
    pub fn rem_size(&self) -> Pixels {
        self.rem_size
    }

    /// Sets the root `rem` font size.
    pub fn set_rem_size(&mut self, rem_size: Pixels) {
        self.rem_size = rem_size;
        self.dirty = true;
        self.invalidator.set_dirty(true);
    }

    /// Returns the current theme/appearance generation counter used for view cache keys.
    pub fn theme_generation(&self) -> u64 {
        self.theme_gen
    }

    /// Creates an [`AsyncWindowContext`] bound to this window.
    pub fn to_async(&self, app: &App) -> AsyncWindowContext {
        AsyncWindowContext {
            app: app.to_async(),
            window: self.handle,
        }
    }

    /// Replaces the root view and marks the window dirty.
    pub fn replace_root(&mut self, root: AnyView) {
        self.root = Some(root);
        self.dirty = true;
        self.invalidator.set_dirty(true);
    }

    /// Returns `true` if the OS window is currently active/key.
    pub fn is_window_active(&self) -> bool {
        self.active
    }

    /// Updates the active state and fires activation/focus notifications when changed.
    pub fn set_window_active(&mut self, active: bool, cx: &mut App) {
        if self.active == active {
            return;
        }
        let prev_path = self.current_focus_path();
        self.active = active;
        self.dirty = true;
        self.invalidator.set_dirty(true);
        let next_path = self.current_focus_path();
        self.last_rendered_focus_path = next_path.clone();
        self.dispatch_focus_transition(prev_path, next_path, cx);
        self.dispatch_activation_observers(cx);
    }

    /// Returns the currently focused [`FocusId`], regardless of window active status.
    pub fn focused_id(&self) -> Option<FocusId> {
        self.focus
    }

    /// Returns the currently focused [`FocusHandle`] when focus is enabled.
    pub fn focused(&self, cx: &App) -> Option<FocusHandle> {
        if self.focus_enabled {
            self.focus
                .and_then(|id| FocusHandle::for_id(id, &cx.focus_handles))
        } else {
            None
        }
    }

    /// Moves focus to `handle` when focus is enabled.
    pub fn focus(&mut self, handle: &FocusHandle) {
        if !self.focus_enabled {
            return;
        }
        let prev = self.focus;
        let next = Some(handle.focus_id());
        if prev != next {
            self.focus = next;
            self.dirty = true;
            self.invalidator.set_dirty(true);
        }
    }

    /// Moves focus to `handle` and immediately dispatches focus-in/focus-out events.
    pub fn focus_with_events(&mut self, handle: &FocusHandle, cx: &mut App) {
        if !self.focus_enabled {
            return;
        }
        let prev_path = self.current_focus_path();
        self.focus = Some(handle.focus_id());
        self.dirty = true;
        self.invalidator.set_dirty(true);
        let next_path = self.current_focus_path();
        self.last_rendered_focus_path = next_path.clone();
        self.dispatch_focus_transition(prev_path, next_path, cx);
    }

    /// Clears focus in this window.
    pub fn blur(&mut self) {
        if self.focus.take().is_some() {
            self.dirty = true;
            self.invalidator.set_dirty(true);
        }
    }

    /// Clears focus and immediately dispatches focus-out/focus-lost events.
    pub fn blur_with_events(&mut self, cx: &mut App) {
        let prev_path = self.current_focus_path();
        self.focus = None;
        self.dirty = true;
        self.invalidator.set_dirty(true);
        let next_path = self.current_focus_path();
        self.last_rendered_focus_path = next_path.clone();
        self.dispatch_focus_transition(prev_path, next_path, cx);
    }

    /// Advances focus to the next tab stop.
    pub fn focus_next(&mut self) {
        if let Some(next) = self.rendered_frame.tab_stops.next(self.focus.as_ref()) {
            self.focus(&next);
        }
    }

    /// Moves focus to the previous tab stop.
    pub fn focus_prev(&mut self) {
        if let Some(prev) = self.rendered_frame.tab_stops.prev(self.focus.as_ref()) {
            self.focus(&prev);
        }
    }

    /// Disables focus handling for this window and clears current focus.
    pub fn disable_focus(&mut self) {
        self.focus_enabled = false;
        self.focus = None;
    }

    pub(crate) fn focus_tree_contains(&self, parent: FocusId, child: FocusId) -> bool {
        self.focus_tree.focus_contains(parent, child)
    }

    fn current_focus_path(&self) -> Vec<FocusId> {
        if !self.active || !self.focus_enabled {
            return Vec::new();
        }
        match self.focus {
            Some(id) => self.focus_tree.focus_path(id),
            None => Vec::new(),
        }
    }

    fn dispatch_focus_transition(
        &mut self,
        previous_focus_path: Vec<FocusId>,
        current_focus_path: Vec<FocusId>,
        cx: &mut App,
    ) {
        if previous_focus_path == current_focus_path {
            return;
        }
        self.pending_focus_transitions
            .push_back((previous_focus_path, current_focus_path));
        if self.dispatching_focus_transitions.get() {
            return;
        }
        let _guard = ReentrancyGuard::enter(&self.dispatching_focus_transitions);
        while let Some((previous_focus_path, current_focus_path)) =
            self.pending_focus_transitions.pop_front()
        {
            if previous_focus_path == current_focus_path {
                continue;
            }
            let event = WindowFocusEvent {
                previous_focus_path: previous_focus_path.clone(),
                current_focus_path: current_focus_path.clone(),
            };
            let focus_listeners = self.focus_listeners.clone();
            for &id in &previous_focus_path {
                if !current_focus_path.contains(&id) {
                    focus_listeners.retain(&id, |cb| cb(&event, self, cx));
                    let frame_cbs = self.rendered_frame.frame_focus_listeners.clone();
                    for (fid, is_focus, cb) in frame_cbs {
                        if fid == id && !is_focus {
                            cb.borrow_mut()(self, cx);
                        }
                    }
                }
            }
            for &id in &current_focus_path {
                if !previous_focus_path.contains(&id) {
                    focus_listeners.retain(&id, |cb| cb(&event, self, cx));
                    let frame_cbs = self.rendered_frame.frame_focus_listeners.clone();
                    for (fid, is_focus, cb) in frame_cbs {
                        if fid == id && is_focus {
                            cb.borrow_mut()(self, cx);
                        }
                    }
                }
            }
            if !previous_focus_path.is_empty() && current_focus_path.is_empty() {
                let focus_lost_listeners = self.focus_lost_listeners.clone();
                focus_lost_listeners.retain(&(), |cb| cb(self, cx));
            }
        }
    }

    pub(crate) fn dispatch_bounds_observers(&mut self, cx: &mut App) {
        self.pending_bounds_notifications += 1;
        if self.dispatching_bounds.get() {
            return;
        }
        let _guard = ReentrancyGuard::enter(&self.dispatching_bounds);
        while self.pending_bounds_notifications > 0 {
            self.pending_bounds_notifications -= 1;
            let bounds_observers = self.bounds_observers.clone();
            bounds_observers.retain(&(), |cb| cb(self, cx));
        }
    }

    fn dispatch_activation_observers(&mut self, cx: &mut App) {
        self.pending_activation_notifications += 1;
        if self.dispatching_activation.get() {
            return;
        }
        let _guard = ReentrancyGuard::enter(&self.dispatching_activation);
        while self.pending_activation_notifications > 0 {
            self.pending_activation_notifications -= 1;
            let observers = self.activation_observers.clone();
            observers.retain(&(), |cb| cb(self, cx));
        }
    }

    fn dispatch_appearance_observers(&mut self, cx: &mut App) {
        self.pending_appearance_notifications += 1;
        if self.dispatching_appearance.get() {
            return;
        }
        let _guard = ReentrancyGuard::enter(&self.dispatching_appearance);
        while self.pending_appearance_notifications > 0 {
            self.pending_appearance_notifications -= 1;
            let appearance_observers = self.appearance_observers.clone();
            appearance_observers.retain(&(), |cb| cb(self, cx));
        }
    }

    pub(crate) fn on_focus_in(
        &mut self,
        id: FocusId,
        mut listener: impl FnMut(&WindowFocusEvent, &mut Window, &mut App) -> bool + 'static,
    ) -> Subscription {
        let (sub, activate) = self.focus_listeners.insert(
            id,
            Box::new(move |ev, window, cx| {
                if ev.is_focus_in(id) {
                    listener(ev, window, cx)
                } else {
                    true
                }
            }),
        );
        activate();
        sub
    }

    pub(crate) fn on_focus_out(
        &mut self,
        id: FocusId,
        mut listener: impl FnMut(&WindowFocusEvent, &mut Window, &mut App) -> bool + 'static,
    ) -> Subscription {
        let (sub, activate) = self.focus_listeners.insert(
            id,
            Box::new(move |ev, window, cx| {
                if ev.is_focus_out(id) {
                    listener(ev, window, cx)
                } else {
                    true
                }
            }),
        );
        activate();
        sub
    }

    pub(crate) fn on_focus_lost(
        &mut self,
        listener: impl FnMut(&mut Window, &mut App) -> bool + 'static,
    ) -> Subscription {
        let (sub, activate) = self.focus_lost_listeners.insert((), Box::new(listener));
        activate();
        sub
    }

    /// Registers a callback invoked when the user/OS attempts to close this window.
    /// Returning `false` vetoes closing.
    pub fn on_window_should_close(
        &mut self,
        _cx: &App,
        callback: impl FnMut(&mut Window, &mut App) -> bool + 'static,
    ) {
        self.should_close_callbacks
            .push(Rc::new(RefCell::new(callback)));
    }

    /// Evaluates registered `on_window_should_close` callbacks.
    pub fn should_close(&mut self, cx: &mut App) -> bool {
        let callbacks = self.should_close_callbacks.clone();
        for cb in callbacks {
            if !cb.borrow_mut()(self, cx) {
                return false;
            }
        }
        true
    }

    /// Registers an IME [`InputHandler`] active when `focus_handle` is focused.
    pub fn handle_input(
        &mut self,
        focus_handle: &FocusHandle,
        input_handler: impl crate::input::InputHandler,
        cx: &App,
    ) {
        if self.focused(cx).as_ref().map(FocusHandle::focus_id) == Some(focus_handle.focus_id()) {
            let platform_handler =
                PlatformInputHandler::new(self.to_async(cx), Box::new(input_handler));
            self.next_frame
                .input_handlers
                .push((focus_handle.focus_id(), platform_handler.clone()));
            self.input_handlers.push(Some(platform_handler));
        }
    }

    /// Returns the most recently installed [`PlatformInputHandler`].
    pub fn take_last_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.input_handlers.pop().flatten()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn push_input_handler(&mut self, handler: PlatformInputHandler) {
        self.input_handlers.push(Some(handler));
    }

    /// Schedules a callback on the next frame.
    pub fn on_next_frame(&mut self, callback: impl FnOnce(&mut Window, &mut App) + 'static) {
        self.next_frame_callbacks.push(Box::new(callback));
        self.invalidator.wake();
    }

    pub(crate) fn has_next_frame_callbacks(&self) -> bool {
        !self.next_frame_callbacks.is_empty()
    }

    /// Runs queued next-frame callbacks.
    pub fn flush_next_frame_callbacks(&mut self, cx: &mut App) {
        let callbacks = std::mem::take(&mut self.next_frame_callbacks);
        for cb in callbacks {
            cb(self, cx);
        }
    }

    /// Defers `callback` onto `cx` with access to this window.
    pub fn defer(&self, cx: &mut App, callback: impl FnOnce(&mut Window, &mut App) + 'static) {
        let handle = self.handle;
        cx.defer(move |cx| {
            if handle
                .update(cx, |_, window, cx| callback(window, cx))
                .is_err()
            {}
        });
    }

    /// Spawns an async task scoped to this window.
    #[track_caller]
    pub fn spawn<AsyncFn, R>(&self, cx: &App, f: AsyncFn) -> crate::executor::Task<R>
    where
        AsyncFn: AsyncFnOnce(&mut AsyncWindowContext) -> R + 'static,
        R: 'static,
    {
        let mut win_cx = self.to_async(cx);
        cx.foreground_executor()
            .spawn(async move { f(&mut win_cx).await })
    }

    /// Marks the window dirty for redraw and resets view-cache hits for the next frame.
    pub fn refresh(&mut self) {
        self.dirty = true;
        self.refreshing = true;
        self.invalidator.set_dirty(true);
    }

    /// Marks this window for removal at the end of `update_window`.
    pub fn remove_window(&mut self) {
        self.removed = true;
    }

    /// Returns the window viewport size in logical pixels.
    pub fn viewport_size(&self) -> Size<Pixels> {
        self.viewport_size
    }

    /// Updates viewport size and scale factor, notifying bounds observers if changed.
    pub fn set_viewport_and_scale(&mut self, size: Size<Pixels>, scale: f32, cx: &mut App) {
        let changed =
            self.viewport_size != size || (self.scale_factor - scale).abs() > f32::EPSILON;
        self.viewport_size = size;
        self.scale_factor = scale;
        if changed {
            self.dirty = true;
            self.invalidator.set_dirty(true);
            self.dispatch_bounds_observers(cx);
        }
    }

    /// Returns the backing scale factor.
    pub fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    /// Returns the current window appearance.
    pub fn appearance(&self) -> WindowAppearance {
        self.appearance
    }

    /// Updates window appearance, bumps `theme_gen`, and notifies appearance observers if changed.
    pub fn set_appearance(&mut self, appearance: WindowAppearance, cx: &mut App) {
        if self.appearance != appearance {
            self.appearance = appearance;
            self.theme_gen = self.theme_gen.wrapping_add(1);
            self.dirty = true;
            self.invalidator.set_dirty(true);
            self.dispatch_appearance_observers(cx);
        }
    }

    /// Returns current keyboard modifiers.
    pub fn modifiers(&self) -> Modifiers {
        self.modifiers
    }

    /// Returns the last pointer position in window logical pixels.
    pub fn mouse_position(&self) -> Point<Pixels> {
        self.mouse_position
    }

    /// Sets the cursor style for the current frame.
    pub fn set_cursor_style(&mut self, style: CursorStyle) {
        self.next_frame.cursor_styles.push((None, style));
        self.platform_window.set_cursor_style(style);
    }

    /// Sets the cursor style while the pointer is over `hitbox`.
    pub(crate) fn set_hitbox_cursor_style(&mut self, hitbox: HitboxId, style: CursorStyle) {
        self.next_frame.cursor_styles.push((Some(hitbox), style));
        if self.is_hitbox_hovered(hitbox) {
            self.platform_window.set_cursor_style(style);
        }
    }

    /// The cursor style that the last drawn frame asks for at the pointer.
    fn wanted_cursor_style(&self) -> CursorStyle {
        self.rendered_frame
            .cursor_styles
            .iter()
            .rev()
            .find(|(hitbox, _)| hitbox.is_none_or(|hitbox| self.is_hitbox_hovered(hitbox)))
            .map_or_else(CursorStyle::default, |(_, style)| *style)
    }

    /// Sets the OS window title.
    pub fn set_window_title(&mut self, title: &str) {
        self.platform_window.set_title(title);
    }

    /// Activates the OS window.
    pub fn activate_window(&self) {
        self.platform_window.activate();
    }

    /// Returns a mutable reference to the underlying [`PlatformWindow`].
    pub fn platform_window_mut(&mut self) -> &mut dyn PlatformWindow {
        self.platform_window.as_mut()
    }

    // -----------------------------------------------------------------------
    // M1b Element / Layout / Context Stack / Paint API
    // -----------------------------------------------------------------------

    /// Allocates a layout node in the window's [`TaffyLayoutEngine`].
    pub fn request_layout(&mut self, style: Style, children: &[LayoutId]) -> LayoutId {
        self.layout_engine
            .request_layout(style, self.rem_size, self.scale_factor, children)
    }

    /// Allocates a dynamically measured layout leaf node.
    pub fn request_measured_layout(
        &mut self,
        style: Style,
        measure: impl FnMut(
            Size<Option<Pixels>>,
            Size<AvailableSpace>,
            &mut Window,
            &mut App,
        ) -> Size<Pixels>
        + 'static,
    ) -> LayoutId {
        self.layout_engine
            .request_measured_layout(style, self.rem_size, self.scale_factor, measure)
    }

    /// Runs taffy layout computation rooted at `id`.
    pub fn compute_layout(
        &mut self,
        id: LayoutId,
        available_space: Size<AvailableSpace>,
        cx: &mut App,
    ) {
        let mut engine = std::mem::take(&mut self.layout_engine);
        engine.compute_layout(id, available_space, self, cx);
        self.layout_engine = engine;
    }

    /// Returns absolute logical bounds for a computed [`LayoutId`].
    pub fn layout_bounds(&mut self, id: LayoutId) -> Bounds<Pixels> {
        self.layout_engine.layout_bounds(id, self.scale_factor)
    }

    /// Returns resolved content size for a computed [`LayoutId`].
    pub fn layout_content_size(&self, id: LayoutId) -> Size<Pixels> {
        self.layout_engine.content_size(id, self.scale_factor)
    }

    /// Runs `f` with `element_id` pushed onto the [`GlobalElementId`] stack.
    pub fn with_element_id<R>(
        &mut self,
        element_id: Option<ElementId>,
        f: impl FnOnce(Option<GlobalElementId>, &mut Self) -> R,
    ) -> R {
        if let Some(id) = element_id {
            self.element_id_stack.push(id);
            let global = Some(GlobalElementId(self.element_id_stack.clone()));
            let result = f(global, self);
            self.element_id_stack.pop();
            result
        } else {
            f(None, self)
        }
    }

    /// Accesses or initializes persistent state of type `T` keyed by `global_id`.
    pub fn with_element_state<T: 'static, R>(
        &mut self,
        global_id: &GlobalElementId,
        f: impl FnOnce(Option<T>, &mut Self) -> (R, T),
    ) -> R {
        let key = (global_id.clone(), TypeId::of::<T>());
        let prev = self
            .element_states
            .remove(&key)
            .and_then(|b| b.downcast::<T>().ok())
            .map(|b| *b);
        let (result, next) = f(prev, self);
        self.element_states.insert(key, Box::new(next));
        result
    }

    /// Creates or retrieves a persistent entity state `Entity<T>` keyed by `key`.
    pub fn use_keyed_state<T: 'static>(
        &mut self,
        key: impl Into<ElementId>,
        cx: &mut App,
        init: impl FnOnce(&mut Self, &mut Context<T>) -> T,
    ) -> Entity<T> {
        self.element_id_stack.push(key.into());
        let gid = GlobalElementId(self.element_id_stack.clone());
        let entity = self.with_element_state::<Entity<T>, _>(&gid, |existing, window| {
            let e = match existing {
                Some(e) => e,
                None => cx.new(|cx| init(window, cx)),
            };
            (e.clone(), e)
        });
        self.element_id_stack.pop();
        entity
    }

    /// Creates or retrieves a persistent entity state `Entity<T>` scoped to the current element path.
    pub fn use_state<T: 'static>(
        &mut self,
        cx: &mut App,
        init: impl FnOnce(&mut Self, &mut Context<T>) -> T,
    ) -> Entity<T> {
        let idx = self.use_state_counter;
        self.use_state_counter += 1;
        self.use_keyed_state(ElementId::Integer(idx), cx, init)
    }

    /// Returns the active [`ContentMask<Pixels>`].
    pub fn content_mask(&self) -> ContentMask<Pixels> {
        self.content_mask_stack
            .last()
            .copied()
            .unwrap_or(ContentMask {
                bounds: Bounds::new(Point::default(), self.viewport_size),
            })
    }

    /// Runs `f` with `mask` intersected into the active [`ContentMask<Pixels>`].
    pub fn with_content_mask<R>(
        &mut self,
        mask: Option<ContentMask<Pixels>>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        if let Some(m) = mask {
            let intersected = self.content_mask().intersect(&m);
            self.content_mask_stack.push(intersected);
            let result = f(self);
            self.content_mask_stack.pop();
            result
        } else {
            f(self)
        }
    }

    /// Returns the currently inherited [`TextStyle`].
    pub fn text_style(&self) -> TextStyle {
        self.text_style_stack.last().cloned().unwrap_or_default()
    }

    /// Runs `f` with `refinement` merged onto the inherited [`TextStyle`].
    pub fn with_text_style<R>(
        &mut self,
        refinement: Option<TextStyleRefinement>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        if let Some(refinement) = refinement {
            let mut next = self.text_style();
            next.refine(&refinement);
            self.text_style_stack.push(next);
            let result = f(self);
            self.text_style_stack.pop();
            result
        } else {
            f(self)
        }
    }

    /// Returns the active layout/paint element offset.
    pub fn element_offset(&self) -> Point<Pixels> {
        self.element_offset_stack
            .last()
            .copied()
            .unwrap_or_default()
    }

    /// Runs `f` with `offset` added to the active element offset.
    pub fn with_element_offset<R>(
        &mut self,
        offset: Point<Pixels>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let next = self.element_offset() + offset;
        self.element_offset_stack.push(next);
        let result = f(self);
        self.element_offset_stack.pop();
        result
    }

    /// Returns the active cumulative element opacity (`0.0..=1.0`).
    pub fn element_opacity(&self) -> f32 {
        self.element_opacity_stack.last().copied().unwrap_or(1.0)
    }

    /// Runs `f` with `opacity` multiplied into the active element opacity.
    pub fn with_element_opacity<R>(
        &mut self,
        opacity: Option<f32>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        if let Some(op) = opacity {
            let next = (self.element_opacity() * op).clamp(0.0, 1.0);
            self.element_opacity_stack.push(next);
            let result = f(self);
            self.element_opacity_stack.pop();
            result
        } else {
            f(self)
        }
    }

    /// Runs `f` while tracking `view_id` as the currently rendering view in `DispatchTree`.
    pub(crate) fn with_rendered_view<R>(
        &mut self,
        view_id: EntityId,
        cx: &mut App,
        f: impl FnOnce(&mut Self, &mut App) -> R,
    ) -> R {
        self.next_frame.dispatch_tree.push_view(view_id);
        self.next_frame.recorded_view_ops.push(Some(view_id));
        let result = f(self, cx);
        self.next_frame.dispatch_tree.pop_view();
        self.next_frame.recorded_view_ops.push(None);
        result
    }

    pub(crate) fn is_view_dirty(&self, view_id: EntityId) -> bool {
        self.dirty_views.contains(&view_id)
    }

    pub(crate) fn push_focus_node(&mut self, handle: &FocusHandle) {
        self.focus_tree.push_node();
        self.focus_tree.set_focus_id(handle.focus_id());
        self.next_frame
            .recorded_focus_ops
            .push(Some(handle.focus_id()));
        self.next_frame.tab_stops.insert(handle);
    }

    pub(crate) fn pop_focus_node(&mut self) {
        self.focus_tree.pop_node();
        self.next_frame.recorded_focus_ops.push(None);
    }

    /// Begins a [`TabStopMap`] group with `tab_index`.
    pub fn begin_tab_group(&mut self, tab_index: isize) {
        self.next_frame.tab_stops.begin_group(tab_index);
    }

    /// Ends the current [`TabStopMap`] group.
    pub fn end_tab_group(&mut self) {
        self.next_frame.tab_stops.end_group();
    }

    pub(crate) fn prepaint_index(&self) -> PrepaintIndex {
        PrepaintIndex {
            hitboxes: self.next_frame.hitboxes.len(),
            hitbox_listeners: self.next_frame.hitbox_listeners.len(),
            global_mouse_listeners: self.next_frame.global_mouse_listeners.len(),
            hover_listeners: self.next_frame.hover_listeners.len(),
            key_down_listeners: self.next_frame.key_down_listeners.len(),
            key_up_listeners: self.next_frame.key_up_listeners.len(),
            modifiers_listeners: self.next_frame.modifiers_listeners.len(),
            frame_focus_listeners: self.next_frame.frame_focus_listeners.len(),
            input_handlers: self.next_frame.input_handlers.len(),
            cursor_styles: self.next_frame.cursor_styles.len(),
            tab_ops: self.next_frame.tab_stops.paint_index(),
            debug_bounds: self.next_frame.debug_bounds_log.len(),
            focus_nodes: self.next_frame.recorded_focus_ops.len(),
            view_nodes: self.next_frame.recorded_view_ops.len(),
        }
    }

    pub(crate) fn reuse_prepaint(&mut self, range: &PrepaintRange) -> PrepaintRange {
        let start = self.prepaint_index();
        let mut hitbox_remap: FxHashMap<HitboxId, HitboxId> = FxHashMap::default();

        if let Some(slice) = self.rendered_frame.hitboxes.get(range.hitboxes.clone()) {
            let mut existing_ids: FxHashSet<HitboxId> =
                self.next_frame.hitboxes.iter().map(|h| h.id).collect();
            for hb in slice {
                let mut cloned = hb.clone();
                if existing_ids.contains(&hb.id) {
                    let new_id = HitboxId(self.next_hitbox_id);
                    self.next_hitbox_id += 1;
                    hitbox_remap.insert(hb.id, new_id);
                    cloned.id = new_id;
                } else {
                    self.next_hitbox_id = self.next_hitbox_id.max(hb.id.0 + 1);
                }
                existing_ids.insert(cloned.id);
                self.next_frame.hitboxes.push(cloned);
            }
        }

        if !hitbox_remap.is_empty() {
            for state in self.element_states.values_mut() {
                if let Some(interactive) = state.downcast_mut::<InteractiveElementState>()
                    && let Some(prev_id) = interactive.prev_hitbox_id
                    && let Some(&mapped) = hitbox_remap.get(&prev_id)
                {
                    interactive.prev_hitbox_id = Some(mapped);
                }
            }
        }

        if let Some(slice) = self
            .rendered_frame
            .hitbox_listeners
            .get(range.hitbox_listeners.clone())
        {
            for entry in slice {
                let mapped = hitbox_remap
                    .get(&entry.hitbox_id)
                    .copied()
                    .unwrap_or(entry.hitbox_id);
                self.next_frame.hitbox_listeners.push(HitboxListenerEntry {
                    hitbox_id: mapped,
                    listener: entry.listener.clone(),
                });
            }
        }

        if let Some(slice) = self
            .rendered_frame
            .global_mouse_listeners
            .get(range.global_mouse_listeners.clone())
        {
            self.next_frame
                .global_mouse_listeners
                .extend_from_slice(slice);
        }

        if let Some(slice) = self
            .rendered_frame
            .hover_listeners
            .get(range.hover_listeners.clone())
        {
            for entry in slice {
                let mapped = hitbox_remap
                    .get(&entry.hitbox_id)
                    .copied()
                    .unwrap_or(entry.hitbox_id);
                self.next_frame.hover_listeners.push(HoverListenerEntry {
                    hitbox_id: mapped,
                    listener: entry.listener.clone(),
                });
            }
        }

        if let Some(slice) = self
            .rendered_frame
            .cursor_styles
            .get(range.cursor_styles.clone())
        {
            for (hitbox, style) in slice {
                let mapped = hitbox.map(|id| hitbox_remap.get(&id).copied().unwrap_or(id));
                self.next_frame.cursor_styles.push((mapped, *style));
            }
        }

        if let Some(slice) = self
            .rendered_frame
            .key_down_listeners
            .get(range.key_down_listeners.clone())
        {
            self.next_frame.key_down_listeners.extend_from_slice(slice);
        }
        if let Some(slice) = self
            .rendered_frame
            .key_up_listeners
            .get(range.key_up_listeners.clone())
        {
            self.next_frame.key_up_listeners.extend_from_slice(slice);
        }
        if let Some(slice) = self
            .rendered_frame
            .modifiers_listeners
            .get(range.modifiers_listeners.clone())
        {
            self.next_frame.modifiers_listeners.extend_from_slice(slice);
        }
        if let Some(slice) = self
            .rendered_frame
            .frame_focus_listeners
            .get(range.frame_focus_listeners.clone())
        {
            self.next_frame
                .frame_focus_listeners
                .extend_from_slice(slice);
        }
        if let Some(slice) = self
            .rendered_frame
            .input_handlers
            .get(range.input_handlers.clone())
        {
            for (focus_id, handler) in slice {
                if self.focus_enabled && self.focus == Some(*focus_id) {
                    self.next_frame
                        .input_handlers
                        .push((*focus_id, handler.clone()));
                    self.input_handlers.push(Some(handler.clone()));
                }
            }
        }

        if let Some(ops) = self
            .rendered_frame
            .tab_stops
            .insertion_history
            .get(range.tab_ops.clone())
        {
            let ops_owned: Vec<TabStopOperation> = ops.to_vec();
            self.next_frame.tab_stops.replay(&ops_owned);
        }

        if let Some(bounds_slice) = self
            .rendered_frame
            .debug_bounds_log
            .get(range.debug_bounds.clone())
        {
            for (sel, b) in bounds_slice {
                self.next_frame.debug_bounds_log.push((sel.clone(), *b));
                self.next_frame.debug_bounds_map.insert(sel.clone(), *b);
            }
        }

        if let Some(focus_slice) = self
            .rendered_frame
            .recorded_focus_ops
            .get(range.focus_nodes.clone())
        {
            for &op in focus_slice {
                match op {
                    Some(fid) => {
                        self.focus_tree.push_node();
                        self.focus_tree.set_focus_id(fid);
                    }
                    None => {
                        self.focus_tree.pop_node();
                    }
                }
                self.next_frame.recorded_focus_ops.push(op);
            }
        }

        if let Some(view_slice) = self
            .rendered_frame
            .recorded_view_ops
            .get(range.view_nodes.clone())
        {
            for &op in view_slice {
                match op {
                    Some(vid) => self.next_frame.dispatch_tree.push_view(vid),
                    None => self.next_frame.dispatch_tree.pop_view(),
                }
                self.next_frame.recorded_view_ops.push(op);
            }
        }

        let end = self.prepaint_index();
        start.range_to(end)
    }

    pub(crate) fn scene_paint_index(&self) -> usize {
        self.next_frame.scene.len()
    }

    pub(crate) fn capture_paint_recording(&self, range: Range<usize>) -> PaintRecording {
        let mut recording = self.next_frame.scene.recording_slice(range);
        recording.window = Some(self.handle);
        recording.opacity = self.element_opacity();
        recording
    }

    /// Captures all primitives painted during `f` as a reusable [`PaintRecording`]
    /// bound to this window handle and current element opacity.
    pub fn record_paint<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> (R, PaintRecording) {
        let start = self.scene_paint_index();
        let result = f(self);
        let end = self.scene_paint_index();
        (result, self.capture_paint_recording(start..end))
    }

    /// Replays a previously captured [`PaintRecording`] if it was recorded in this
    /// window at the same [`Self::element_opacity`], returning `true` when replayed.
    pub fn replay_paint(&mut self, recording: &PaintRecording) -> bool {
        if recording.window != Some(self.handle)
            || (recording.opacity - self.element_opacity()).abs() > f32::EPSILON
        {
            return false;
        }
        self.next_frame.scene.replay_recording(recording);
        true
    }

    /// Inserts an interactive [`Hitbox`] clipped to the current [`ContentMask`].
    pub fn insert_hitbox(&mut self, bounds: Bounds<Pixels>, behavior: HitboxBehavior) -> Hitbox {
        let id = HitboxId(self.next_hitbox_id);
        self.next_hitbox_id += 1;
        let hitbox = Hitbox {
            id,
            bounds,
            content_mask: self.content_mask(),
            behavior,
        };
        self.next_frame.hitboxes.push(hitbox.clone());
        hitbox
    }

    pub(crate) fn is_hitbox_hovered(&self, id: HitboxId) -> bool {
        if !self.next_frame.hitboxes.is_empty() {
            for hb in self.next_frame.hitboxes.iter().rev() {
                if !hb.contains(&self.mouse_position) {
                    continue;
                }
                if hb.id == id {
                    return true;
                }
                if matches!(
                    hb.behavior,
                    HitboxBehavior::BlockMouse | HitboxBehavior::BlockMouseExceptScroll
                ) {
                    return false;
                }
            }
            return false;
        }
        self.rendered_frame.hovered_hitboxes.contains(&id)
    }

    pub(crate) fn was_hitbox_hovered_last_frame(&self, id: HitboxId) -> bool {
        self.rendered_frame.hovered_hitboxes.contains(&id)
    }

    pub(crate) fn mark_group_hovered(&mut self, group: SharedString) {
        self.next_frame.hovered_groups.insert(group);
    }

    pub(crate) fn was_group_hovered_last_frame(&self, group: &SharedString) -> bool {
        self.rendered_frame.hovered_groups.contains(group)
    }

    pub(crate) fn should_hitbox_handle_scroll(&self, target_id: HitboxId) -> bool {
        for hb in self.rendered_frame.hitboxes.iter().rev() {
            if !hb.contains(&self.mouse_position) {
                continue;
            }
            if hb.id == target_id {
                return true;
            }
            if hb.behavior == HitboxBehavior::BlockMouse {
                return false;
            }
        }
        // During first frame before swap, check next_frame too.
        for hb in self.next_frame.hitboxes.iter().rev() {
            if !hb.contains(&self.mouse_position) {
                continue;
            }
            if hb.id == target_id {
                return true;
            }
            if hb.behavior == HitboxBehavior::BlockMouse {
                return false;
            }
        }
        false
    }

    pub(crate) fn record_debug_bounds(&mut self, selector: String, bounds: Bounds<Pixels>) {
        self.next_frame
            .debug_bounds_log
            .push((selector.clone(), bounds));
        self.next_frame.debug_bounds_map.insert(selector, bounds);
    }

    /// Returns recorded bounds for `selector`, if any.
    pub fn debug_bounds(&self, selector: &str) -> Option<Bounds<Pixels>> {
        self.rendered_frame.debug_bounds_map.get(selector).copied()
    }

    pub(crate) fn next_tooltip_id(&mut self) -> TooltipId {
        let id = TooltipId(self.next_tooltip_id);
        self.next_tooltip_id += 1;
        id
    }

    pub(crate) fn set_active_tooltip(&mut self, tooltip: Option<ActiveTooltip>) {
        self.next_frame.active_tooltip = tooltip;
    }

    pub(crate) fn register_mouse_listener(
        &mut self,
        hitbox_id: HitboxId,
        listener: AnyMouseListener,
    ) {
        self.next_frame.hitbox_listeners.push(HitboxListenerEntry {
            hitbox_id,
            listener,
        });
    }

    pub(crate) fn register_hover_listener(
        &mut self,
        hitbox_id: HitboxId,
        listener: HoverListenerFn,
    ) {
        self.next_frame.hover_listeners.push(HoverListenerEntry {
            hitbox_id,
            listener,
        });
    }

    pub(crate) fn register_key_down_listener(
        &mut self,
        focus_id: Option<FocusId>,
        listener: KeyDownListener,
    ) {
        self.next_frame
            .key_down_listeners
            .push(KeyDownListenerEntry { focus_id, listener });
    }

    pub(crate) fn register_key_up_listener(
        &mut self,
        focus_id: Option<FocusId>,
        listener: KeyUpListener,
    ) {
        self.next_frame
            .key_up_listeners
            .push(KeyUpListenerEntry { focus_id, listener });
    }

    pub(crate) fn register_modifiers_changed_listener(
        &mut self,
        focus_id: Option<FocusId>,
        listener: ModifiersChangedListener,
    ) {
        self.next_frame
            .modifiers_listeners
            .push(ModifiersListenerEntry { focus_id, listener });
    }

    pub(crate) fn register_frame_focus_listener(
        &mut self,
        focus_id: FocusId,
        is_focus: bool,
        callback: FrameFocusCallback,
    ) {
        self.next_frame
            .frame_focus_listeners
            .push((focus_id, is_focus, callback));
    }

    pub(crate) fn set_pending_drag(&mut self, start_pos: Point<Pixels>, ctor: DragCtor) {
        self.pending_drag = Some((start_pos, ctor));
    }

    /// Registers a window-wide mouse event listener for the current frame.
    pub fn on_mouse_event<E: MouseEvent + 'static>(
        &mut self,
        mut callback: impl FnMut(&E, DispatchPhase, &mut Window, &mut App) + 'static,
    ) {
        let tid = TypeId::of::<E>();
        if tid == TypeId::of::<MouseDownEvent>() {
            let listener: MouseDownListenerFn = Rc::new(RefCell::new(
                move |ev: &MouseDownEvent, phase: DispatchPhase, w: &mut Window, cx: &mut App| {
                    let any: &dyn Any = ev;
                    if let Some(typed) = any.downcast_ref::<E>() {
                        callback(typed, phase, w, cx);
                    }
                },
            ));
            self.next_frame
                .global_mouse_listeners
                .push(AnyMouseListener::Down(listener));
        } else if tid == TypeId::of::<MouseUpEvent>() {
            let listener: MouseUpListenerFn = Rc::new(RefCell::new(
                move |ev: &MouseUpEvent, phase: DispatchPhase, w: &mut Window, cx: &mut App| {
                    let any: &dyn Any = ev;
                    if let Some(typed) = any.downcast_ref::<E>() {
                        callback(typed, phase, w, cx);
                    }
                },
            ));
            self.next_frame
                .global_mouse_listeners
                .push(AnyMouseListener::Up(listener));
        } else if tid == TypeId::of::<MouseMoveEvent>() {
            let listener: MouseMoveListenerFn = Rc::new(RefCell::new(
                move |ev: &MouseMoveEvent, phase: DispatchPhase, w: &mut Window, cx: &mut App| {
                    let any: &dyn Any = ev;
                    if let Some(typed) = any.downcast_ref::<E>() {
                        callback(typed, phase, w, cx);
                    }
                },
            ));
            self.next_frame
                .global_mouse_listeners
                .push(AnyMouseListener::Move(listener));
        } else if tid == TypeId::of::<MouseExitEvent>() {
            let listener: MouseExitListenerFn = Rc::new(RefCell::new(
                move |ev: &MouseExitEvent, phase: DispatchPhase, w: &mut Window, cx: &mut App| {
                    let any: &dyn Any = ev;
                    if let Some(typed) = any.downcast_ref::<E>() {
                        callback(typed, phase, w, cx);
                    }
                },
            ));
            self.next_frame
                .global_mouse_listeners
                .push(AnyMouseListener::Exit(listener));
        } else if tid == TypeId::of::<ScrollWheelEvent>() {
            let listener: ScrollWheelListenerFn = Rc::new(RefCell::new(
                move |ev: &ScrollWheelEvent, phase: DispatchPhase, w: &mut Window, cx: &mut App| {
                    let any: &dyn Any = ev;
                    if let Some(typed) = any.downcast_ref::<E>() {
                        callback(typed, phase, w, cx);
                    }
                },
            ));
            self.next_frame
                .global_mouse_listeners
                .push(AnyMouseListener::Scroll(listener));
        } else if tid == TypeId::of::<FileDropEvent>() {
            let listener: FileDropListenerFn = Rc::new(RefCell::new(
                move |ev: &FileDropEvent, phase: DispatchPhase, w: &mut Window, cx: &mut App| {
                    let any: &dyn Any = ev;
                    if let Some(typed) = any.downcast_ref::<E>() {
                        callback(typed, phase, w, cx);
                    }
                },
            ));
            self.next_frame
                .global_mouse_listeners
                .push(AnyMouseListener::FileDrop(listener));
        }
    }

    /// Registers a window-wide key event listener for the current frame.
    pub fn on_key_event<E: KeyEvent + 'static>(
        &mut self,
        mut callback: impl FnMut(&E, DispatchPhase, &mut Window, &mut App) + 'static,
    ) {
        let tid = TypeId::of::<E>();
        if tid == TypeId::of::<KeyDownEvent>() {
            let listener: KeyDownListener = Rc::new(RefCell::new(
                move |ev: &KeyDownEvent, phase: DispatchPhase, w: &mut Window, cx: &mut App| {
                    let any: &dyn Any = ev;
                    if let Some(typed) = any.downcast_ref::<E>() {
                        callback(typed, phase, w, cx);
                    }
                },
            ));
            self.next_frame
                .key_down_listeners
                .push(KeyDownListenerEntry {
                    focus_id: None,
                    listener,
                });
        } else if tid == TypeId::of::<KeyUpEvent>() {
            let listener: KeyUpListener = Rc::new(RefCell::new(
                move |ev: &KeyUpEvent, phase: DispatchPhase, w: &mut Window, cx: &mut App| {
                    let any: &dyn Any = ev;
                    if let Some(typed) = any.downcast_ref::<E>() {
                        callback(typed, phase, w, cx);
                    }
                },
            ));
            self.next_frame.key_up_listeners.push(KeyUpListenerEntry {
                focus_id: None,
                listener,
            });
        } else if tid == TypeId::of::<ModifiersChangedEvent>() {
            let listener: ModifiersChangedListener = Rc::new(RefCell::new(
                move |ev: &ModifiersChangedEvent,
                      phase: DispatchPhase,
                      w: &mut Window,
                      cx: &mut App| {
                    let any: &dyn Any = ev;
                    if let Some(typed) = any.downcast_ref::<E>() {
                        callback(typed, phase, w, cx);
                    }
                },
            ));
            self.next_frame
                .modifiers_listeners
                .push(ModifiersListenerEntry {
                    focus_id: None,
                    listener,
                });
        }
    }

    // -----------------------------------------------------------------------
    // Painting Primitives
    // -----------------------------------------------------------------------

    /// Opens a paint layer for `bounds` (reusing enclosing layer's `DrawOrder` if contained).
    pub fn paint_layer<R>(&mut self, bounds: Bounds<Pixels>, f: impl FnOnce(&mut Self) -> R) -> R {
        let scaled = bounds.scale(self.scale_factor);
        self.next_frame.scene.push_layer(scaled);
        let result = f(self);
        self.next_frame.scene.pop_layer();
        result
    }

    /// Paints a [`PaintQuad`](crate::geometry::PaintQuad).
    pub fn paint_quad(&mut self, quad: crate::geometry::PaintQuad) {
        let scale = self.scale_factor;
        let opacity = self.element_opacity();
        let snapped = quad.bounds.snap(scale);
        let clamped_radii = quad.corner_radii.clamp_radii_for_quad_size(snapped.size);
        let mask = self.content_mask().scale(scale);
        self.next_frame.scene.insert_primitive(Quad {
            order: 0,
            bounds: snapped.scale(scale),
            content_mask: mask,
            corner_radii: clamped_radii.scale(scale),
            border_widths: quad.border_widths.scale(scale),
            background: quad.background.opacity(opacity),
            border_color: quad.border_color.opacity(opacity),
            border_style: quad.border_style,
        });
    }

    /// Paints drop shadows around `bounds`.
    pub fn paint_shadows(
        &mut self,
        bounds: Bounds<Pixels>,
        corner_radii: Corners<Pixels>,
        shadows: &[BoxShadow],
    ) {
        let scale = self.scale_factor;
        let opacity = self.element_opacity();
        let mask = self.content_mask().scale(scale);
        for shadow in shadows {
            let spread = shadow.spread_radius;
            let expanded = Bounds {
                origin: point(
                    bounds.origin.x + shadow.offset.x - spread,
                    bounds.origin.y + shadow.offset.y - spread,
                ),
                size: size(
                    px((bounds.size.width.0 + spread.0 * 2.0).max(0.0)),
                    px((bounds.size.height.0 + spread.0 * 2.0).max(0.0)),
                ),
            };
            self.next_frame.scene.insert_primitive(Shadow {
                order: 0,
                bounds: expanded.scale(scale),
                corner_radii: corner_radii.scale(scale),
                content_mask: mask,
                color: shadow.color.opacity(opacity),
                blur_radius: shadow.blur_radius.scale(scale),
            });
        }
    }

    /// Paints a tessellated vector [`crate::widgets::path::Path<Pixels>`].
    pub fn paint_path(
        &mut self,
        path: crate::widgets::path::Path<Pixels>,
        color: impl Into<Background>,
    ) {
        let scale = self.scale_factor;
        let opacity = self.element_opacity();
        let bg: Background = color.into();
        let mut scaled = path.into_scene_path().scale(scale);
        scaled.content_mask = self.content_mask().scale(scale);
        scaled.color = bg.opacity(opacity);
        self.next_frame.scene.insert_primitive(scaled);
    }

    /// Paints a text underline.
    pub fn paint_underline(
        &mut self,
        origin: Point<Pixels>,
        width: Pixels,
        style: &crate::platform::UnderlineStyle,
    ) {
        if width.0 <= 0.0 || style.thickness.0 <= 0.0 {
            return;
        }
        let scale = self.scale_factor;
        let opacity = self.element_opacity();
        let color = style
            .color
            .unwrap_or_else(|| self.text_style().color)
            .opacity(opacity);
        let bounds = Bounds::new(origin, size(width, style.thickness));
        self.next_frame.scene.insert_primitive(Underline {
            order: 0,
            bounds: bounds.scale(scale),
            content_mask: self.content_mask().scale(scale),
            color,
            thickness: style.thickness.scale(scale),
            wavy: style.wavy,
        });
    }

    /// Paints a text strikethrough.
    pub fn paint_strikethrough(
        &mut self,
        origin: Point<Pixels>,
        width: Pixels,
        style: &crate::platform::StrikethroughStyle,
    ) {
        if width.0 <= 0.0 || style.thickness.0 <= 0.0 {
            return;
        }
        let scale = self.scale_factor;
        let opacity = self.element_opacity();
        let color = style
            .color
            .unwrap_or_else(|| self.text_style().color)
            .opacity(opacity);
        let bounds = Bounds::new(origin, size(width, style.thickness));
        self.next_frame.scene.insert_primitive(Underline {
            order: 0,
            bounds: bounds.scale(scale),
            content_mask: self.content_mask().scale(scale),
            color,
            thickness: style.thickness.scale(scale),
            wavy: false,
        });
    }

    /// Returns `true` if this window is backed by a live GPU renderer.
    pub(crate) fn has_gpu_backend(&mut self) -> bool {
        self.platform_window.gpu_backend_mut().is_some()
    }

    /// Looks up or rasterizes and uploads a glyph tile into this window's GPU atlas.
    pub(crate) fn get_or_rasterize_glyph(
        &mut self,
        params: &RenderGlyphParams,
    ) -> Option<(AtlasTile, Bounds<DevicePixels>)> {
        let key = WindowGlyphKey::from_params(params);
        let raster_bounds = if let Some(&cached) = self.glyph_raster_bounds.get(&key) {
            cached
        } else {
            let computed = self
                .text_system
                .backend()
                .glyph_raster_bounds(params)
                .unwrap_or_default();
            self.glyph_raster_bounds.insert(key, computed);
            computed
        };
        if raster_bounds.size.width.0 <= 0 || raster_bounds.size.height.0 <= 0 {
            return None;
        }

        let frame = self.glyph_frame_index;
        let atlas = if params.is_emoji {
            &mut self.glyph_atlas_poly
        } else {
            &mut self.glyph_atlas_mono
        };
        if let Some(tile) = atlas.get(&key, frame) {
            return Some((tile, raster_bounds));
        }

        let Ok((actual_size, pixels)) = self
            .text_system
            .backend()
            .rasterize_glyph(params, raster_bounds)
        else {
            return None;
        };
        if actual_size.width.0 <= 0 || actual_size.height.0 <= 0 || pixels.is_empty() {
            return None;
        }

        let atlas = if params.is_emoji {
            &mut self.glyph_atlas_poly
        } else {
            &mut self.glyph_atlas_mono
        };
        let Ok(tile) = atlas.insert_with_pixels(key, frame, actual_size, &pixels) else {
            return None;
        };
        let uploads = atlas.take_pending_uploads();
        if !uploads.is_empty()
            && let Some(gpu) = self.platform_window.gpu_backend_mut()
        {
            for upload in uploads {
                let _upload_res = gpu.upload_atlas_tile(
                    upload.kind,
                    upload.page,
                    upload.origin,
                    upload.size,
                    &upload.pixels,
                );
            }
        }
        Some((tile, raster_bounds))
    }

    /// Rasterizes every visible glyph in `line` directly into this window's GPU glyph
    /// atlas without inserting any scene primitives, returning each glyph's [`AtlasTile`]
    /// and device-pixel offset relative to the line's `(0, 0)` origin.
    pub fn rasterize_shaped_line_glyphs(
        &mut self,
        line: &crate::platform::ShapedLine,
        line_height: Pixels,
    ) -> Vec<RasterizedGlyph> {
        let layout = &line.layout;
        let scale = self.scale_factor();
        let padding_top = ((line_height.0 - layout.ascent.0 - layout.descent.0) * 0.5).max(0.0);
        let mut out = Vec::new();
        for run in &layout.runs {
            for glyph in &run.glyphs {
                let params = RenderGlyphParams {
                    font_id: run.font_id,
                    glyph_id: glyph.id,
                    font_size: layout.font_size,
                    subpixel_variant: point(0, 0),
                    scale_factor: scale,
                    is_emoji: glyph.is_emoji,
                };
                if let Some((tile, raster_bounds)) = self.get_or_rasterize_glyph(&params) {
                    let baseline_y = padding_top + layout.ascent.0 + glyph.position.y.0;
                    let dev_x =
                        (glyph.position.x.0 * scale).round() + raster_bounds.origin.x.0 as f32;
                    let dev_y = (baseline_y * scale).round() + raster_bounds.origin.y.0 as f32;
                    out.push(RasterizedGlyph {
                        tile,
                        device_offset: point(dev_x, dev_y),
                        polychrome: glyph.is_emoji,
                    });
                }
            }
        }
        out
    }

    /// Rasterizes a single glyph directly into this window's GPU glyph atlas without
    /// invoking line shaping, matching [`Self::rasterize_shaped_line_glyphs`] metrics.
    pub fn rasterize_glyph_direct(
        &mut self,
        font_id: FontId,
        glyph_id: GlyphId,
        font_size: Pixels,
        line_height: Pixels,
        is_emoji: bool,
    ) -> Option<RasterizedGlyph> {
        let scale = self.scale_factor();
        let ascent = self.text_system.ascent(font_id, font_size);
        let descent = self.text_system.descent(font_id, font_size);
        let padding_top = ((line_height.0 - ascent.0 - descent.0) * 0.5).max(0.0);
        let baseline_y = padding_top + ascent.0;
        let params = RenderGlyphParams {
            font_id,
            glyph_id,
            font_size,
            subpixel_variant: point(0, 0),
            scale_factor: scale,
            is_emoji,
        };
        let (tile, raster_bounds) = self.get_or_rasterize_glyph(&params)?;
        let dev_x = raster_bounds.origin.x.0 as f32;
        let dev_y = (baseline_y * scale).round() + raster_bounds.origin.y.0 as f32;
        Some(RasterizedGlyph {
            tile,
            device_offset: point(dev_x, dev_y),
            polychrome: is_emoji,
        })
    }

    /// Paints a monochrome glyph tile tinted by `color`.
    pub fn paint_glyph(&mut self, bounds: Bounds<Pixels>, tile: AtlasTile, color: Hsla) {
        let scale = self.scale_factor;
        let opacity = self.element_opacity();
        self.next_frame.scene.insert_primitive(MonochromeSprite {
            order: 0,
            bounds: bounds.scale(scale),
            content_mask: self.content_mask().scale(scale),
            color: color.opacity(opacity),
            tile,
        });
    }

    /// Paints a polychrome emoji glyph tile.
    pub fn paint_emoji(&mut self, bounds: Bounds<Pixels>, tile: AtlasTile) {
        let scale = self.scale_factor;
        self.next_frame.scene.insert_primitive(PolychromeSprite {
            order: 0,
            bounds: bounds.scale(scale),
            content_mask: self.content_mask().scale(scale),
            corner_radii: Corners::all(ScaledPixels::ZERO),
            source: PolychromeSource::Atlas(tile),
            grayscale: false,
        });
    }

    /// Paints an RGBA texture sprite.
    pub fn paint_texture(
        &mut self,
        bounds: Bounds<Pixels>,
        texture: TextureId,
        source_uv: Bounds<f32>,
        corner_radii: Corners<Pixels>,
        grayscale: bool,
    ) {
        let scale = self.scale_factor;
        let opacity = self.element_opacity();
        self.next_frame.scene.insert_primitive(PolychromeSprite {
            order: 0,
            bounds: bounds.scale(scale),
            content_mask: self.content_mask().scale(scale),
            corner_radii: corner_radii.scale(scale),
            source: PolychromeSource::Texture {
                texture,
                source_uv,
                opacity,
            },
            grayscale,
        });
    }

    /// Retires any GPU texture lazily uploaded for `image_id`.
    pub(crate) fn retire_render_image(&mut self, image_id: u64) {
        if let Some(tex_id) = self.render_image_textures.remove(&image_id)
            && let Some(gpu) = self.platform_window.gpu_backend_mut()
        {
            gpu.retire_texture(tex_id);
        }
    }

    /// Paints an image texture or [`crate::widgets::image::RenderImage`] onto the scene.
    pub fn paint_image(
        &mut self,
        bounds: Bounds<Pixels>,
        corner_radii: Corners<Pixels>,
        image: &crate::widgets::image::RenderImage,
        grayscale: bool,
    ) {
        let tex_id = if let Some(id) = image.texture_id() {
            id
        } else if let Some(&cached) = self.render_image_textures.get(&image.id()) {
            cached
        } else if let Some(gpu) = self.platform_window.gpu_backend_mut() {
            match gpu.create_texture(image.width(), image.height(), image.pixels()) {
                Ok(id) => {
                    self.render_image_textures.insert(image.id(), id);
                    id
                }
                Err(_) => TextureId::INVALID,
            }
        } else {
            TextureId::INVALID
        };
        let source_uv = Bounds::new(point(0.0, 0.0), size(1.0, 1.0));
        self.paint_texture(bounds, tex_id, source_uv, corner_radii, grayscale);
    }

    /// Paints a retained terminal grid surface into the scene.
    pub fn paint_surface(
        &mut self,
        bounds: Bounds<Pixels>,
        row_slots: Vec<u32>,
        cells: Vec<GridCellInstance>,
        decorations: Vec<GridDecorationInstance>,
        placements: Vec<TexturePlacementRef>,
    ) {
        self.paint_surface_with_details(
            crate::id::GridId::INVALID,
            bounds,
            size(px(8.0), px(16.0)),
            Arc::from(row_slots),
            Arc::from(cells),
            Arc::from([]),
            Arc::from([]),
            Arc::from(decorations),
            placements,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_surface_with_details(
        &mut self,
        grid_id: crate::id::GridId,
        bounds: Bounds<Pixels>,
        cell_size: Size<Pixels>,
        row_slots: Arc<[u32]>,
        cells: Arc<[GridCellInstance]>,
        slot_generations: Arc<[u64]>,
        overflow_glyphs: Arc<[crate::retained::OverflowGlyph]>,
        decorations: Arc<[GridDecorationInstance]>,
        placements: Vec<TexturePlacementRef>,
    ) {
        let scale = self.scale_factor;
        self.next_frame.scene.insert_primitive(PaintSurface {
            order: 0,
            grid_id,
            bounds: bounds.scale(scale),
            content_mask: self.content_mask().scale(scale),
            cell_size: cell_size.scale(scale),
            row_slots,
            cells,
            slot_generations,
            overflow_glyphs,
            decorations,
            placements,
        });
    }

    /// Paints a [`RetainedGrid`](crate::retained::RetainedGrid) and attached
    /// [`TexturePlacement`](crate::retained::TexturePlacement)s at `origin`.
    pub fn paint_retained_grid(
        &mut self,
        origin: Point<Pixels>,
        grid: &crate::retained::RetainedGrid,
        placements: &[crate::retained::TexturePlacement],
    ) {
        let scale = self.scale_factor;
        let active_mask = self.content_mask().scale(scale).bounds;
        let placement_refs: Vec<TexturePlacementRef> = if placements.is_empty() {
            Vec::new()
        } else {
            placements
                .iter()
                .map(|placement| placement.to_ref(scale, active_mask))
                .collect()
        };

        let mut surface_bounds = grid.pixel_bounds(origin);
        for placement in placements {
            if !placement.dest_bounds.is_empty() {
                if surface_bounds.is_empty() {
                    surface_bounds = placement.dest_bounds;
                } else {
                    surface_bounds = surface_bounds.union(&placement.dest_bounds);
                }
            }
        }
        let has_content =
            !grid.cells().is_empty() || !grid.decorations().is_empty() || !placements.is_empty();
        if has_content && surface_bounds.is_empty() {
            surface_bounds = Bounds::new(
                origin,
                size(
                    px(surface_bounds.size.width.0.max(1.0)),
                    px(surface_bounds.size.height.0.max(1.0)),
                ),
            );
        }

        self.paint_surface_with_details(
            grid.id(),
            surface_bounds,
            grid.cell_size(),
            grid.row_slots_arc(),
            grid.cells_arc(),
            grid.slot_generations_arc(),
            grid.overflow_glyphs_arc(),
            grid.decorations_arc(),
            placement_refs,
        );
    }

    // -----------------------------------------------------------------------
    // Frame Draw, Input Dispatch, and GPU Presentation
    // -----------------------------------------------------------------------

    /// Resets transient draw-time stacks and staging frame buffers after a caught panic
    /// inside `App::update_window` while leaving `rendered_frame` and `focus_tree` intact.
    pub(crate) fn reset_transient_draw_state(&mut self) {
        self.next_frame.clear();
        self.layout_engine.clear();
        self.input_handlers.clear();
        self.element_id_stack.clear();
        self.content_mask_stack.clear();
        self.content_mask_stack.push(ContentMask {
            bounds: Bounds::new(Point::default(), self.viewport_size),
        });
        self.text_style_stack.clear();
        self.text_style_stack.push(TextStyle::default());
        self.element_offset_stack.clear();
        self.element_offset_stack.push(Point::default());
        self.element_opacity_stack.clear();
        self.element_opacity_stack.push(1.0);
        self.use_state_counter = 0;
        self.dirty_views.clear();
        self.refreshing = false;
        self.invalidator.set_in_draw(false);
    }

    /// Runs a full frame cycle (dirty view expansion, layout, prepaint, paint, tooltip overlay)
    /// and swaps `next_frame` into `rendered_frame`.
    pub fn draw(&mut self, cx: &mut App) {
        self.dirty_views.clear();
        let invalidated = self.invalidator.take_invalidated_entities();
        for entity_id in invalidated {
            self.dirty_views.insert(entity_id);
            let ancestors = self.rendered_frame.dispatch_tree.view_path(entity_id);
            for ancestor in ancestors {
                self.dirty_views.insert(ancestor);
            }
        }

        self.dirty = false;
        self.invalidator.set_dirty(false);
        self.invalidator.set_in_draw(true);

        self.next_frame.clear();
        self.layout_engine.clear();
        self.focus_tree.clear();
        self.input_handlers.clear();
        self.element_id_stack.clear();
        self.content_mask_stack.clear();
        self.content_mask_stack.push(ContentMask {
            bounds: Bounds::new(Point::default(), self.viewport_size),
        });
        self.text_style_stack.clear();
        self.text_style_stack.push(TextStyle::default());
        self.element_offset_stack.clear();
        self.element_offset_stack.push(Point::default());
        self.element_opacity_stack.clear();
        self.element_opacity_stack.push(1.0);
        self.use_state_counter = 0;

        self.flush_next_frame_callbacks(cx);

        let root_opt = self.root.clone();
        let ((), accessed_entities) = cx.detect_accessed_entities(|cx| {
            if let Some(root) = root_opt {
                let mut any_el = root.into_any_element();
                any_el.draw(Point::default(), self.viewport_size.into(), self, cx);
            }

            if let Some(tooltip) = self.next_frame.active_tooltip.clone() {
                let mut tooltip_el = tooltip.view.into_any_element();
                let measured = tooltip_el.layout_as_root(
                    Size {
                        width: AvailableSpace::MaxContent,
                        height: AvailableSpace::MaxContent,
                    },
                    self,
                    cx,
                );
                let margin = px(8.0);
                let max_x = (self.viewport_size.width.0 - measured.width.0 - margin.0).max(0.0);
                let max_y = (self.viewport_size.height.0 - measured.height.0 - margin.0).max(0.0);
                let origin = point(
                    px((tooltip.mouse_position.x.0 + 12.0).clamp(0.0, max_x)),
                    px((tooltip.mouse_position.y.0 + 16.0).clamp(0.0, max_y)),
                );
                let overlay_bounds = bounds(origin, measured);
                self.paint_layer(overlay_bounds, |window| {
                    tooltip_el.prepaint_at(origin, window, cx);
                    tooltip_el.paint(window, cx);
                });
            }
        });

        self.next_frame.scene.finish();
        std::mem::swap(&mut self.rendered_frame, &mut self.next_frame);
        self.next_frame.clear();
        self.rendered_frame.hovered_hitboxes = self
            .hit_test_hitboxes(self.mouse_position, false)
            .into_iter()
            .collect();
        self.platform_window
            .wanted_cursor_style(self.wanted_cursor_style());

        let mut registered_ids: Vec<EntityId> =
            self.rendered_frame.dispatch_tree.view_ids().collect();
        registered_ids.extend(accessed_entities);
        cx.register_window_views(self.handle.id, &registered_ids, &self.invalidator);

        let next_focus_path = self.current_focus_path();
        if next_focus_path != self.last_rendered_focus_path {
            let prev =
                std::mem::replace(&mut self.last_rendered_focus_path, next_focus_path.clone());
            self.dispatch_focus_transition(prev, next_focus_path, cx);
        }

        self.dirty_views.clear();
        self.refreshing = false;
        self.invalidator.set_in_draw(false);
        if !self.next_frame_callbacks.is_empty() {
            self.invalidator.wake();
        }
    }

    /// Submits the last rendered scene to `gpu`.
    pub fn present(&self, gpu: &mut dyn GpuBackend) {
        let viewport_dev = self.viewport_size.to_surface_pixels(self.scale_factor);
        self.rendered_frame
            .scene
            .submit_to_gpu(gpu, viewport_dev, self.scale_factor);
    }

    /// Submits the last rendered scene to the platform window's GPU backend, if present.
    pub fn present_to_platform(&mut self) {
        let viewport_dev = self.viewport_size.to_surface_pixels(self.scale_factor);
        let completed = if let Some(gpu) = self.platform_window.gpu_backend_mut() {
            self.rendered_frame
                .scene
                .submit_to_gpu(gpu, viewport_dev, self.scale_factor);
            gpu.completed_frame()
        } else {
            self.glyph_frame_index
        };
        self.platform_window.completed_frame();
        self.glyph_frame_index = self.glyph_frame_index.wrapping_add(1);
        let _reclaimed_mono = self.glyph_atlas_mono.reclaim_retired(completed);
        let _reclaimed_poly = self.glyph_atlas_poly.reclaim_retired(completed);
        if let Some(gpu) = self.platform_window.gpu_backend_mut()
            && gpu.recover_lost_device()
        {
            self.restore_glyphs();
            // The next draw uploads these again.
            self.render_image_textures.clear();
            self.refresh();
        }
    }

    /// Uploads every cached glyph again after the GPU was lost, each to the
    /// place it had, because terminal grids remember those places.
    fn restore_glyphs(&mut self) {
        let Some(gpu) = self.platform_window.gpu_backend_mut() else {
            return;
        };
        let backend = self.text_system.backend();
        for (key, tile) in self
            .glyph_atlas_mono
            .tiles()
            .chain(self.glyph_atlas_poly.tiles())
        {
            let params = key.params();
            let raster_bounds = self
                .glyph_raster_bounds
                .get(&key)
                .copied()
                .unwrap_or_default();
            let Ok((size, pixels)) = backend.rasterize_glyph(&params, raster_bounds) else {
                continue;
            };
            let Ok(page) = u16::try_from(tile.texture_id.index) else {
                continue;
            };
            if size == tile.bounds.size {
                let _uploaded = gpu
                    .upload_atlas_tile(
                        tile.texture_id.kind,
                        page,
                        tile.bounds.origin,
                        size,
                        &pixels,
                    )
                    .is_ok();
            }
        }
    }

    /// Returns the number of distinct ordering regions in the last rendered scene.
    pub fn ordered_regions(&self) -> usize {
        self.rendered_frame.scene.ordered_regions()
    }

    /// Returns all drawn primitives from the last rendered scene for test verification.
    #[cfg(any(test, feature = "test-support"))]
    pub fn drawn_primitives(&self) -> Vec<DrawnPrimitive> {
        self.rendered_frame.scene.drawn_primitives()
    }

    /// Dispatches a platform input event through capture and bubble phases.
    pub fn dispatch_event(&mut self, input: PlatformInput, cx: &mut App) -> DispatchEventResult {
        cx.reset_propagation();
        let mut default_prevented = false;

        match &input {
            PlatformInput::MouseDown(ev) => {
                self.mouse_position = ev.position;
                self.modifiers = ev.modifiers;
                self.dispatch_mouse_down(ev, cx);
            }
            PlatformInput::MouseUp(ev) => {
                self.mouse_position = ev.position;
                self.modifiers = ev.modifiers;
                self.pending_drag = None;
                self.dispatch_mouse_up(ev, cx);
                cx.stop_active_drag();
            }
            PlatformInput::MouseMove(ev) => {
                self.mouse_position = ev.position;
                self.modifiers = ev.modifiers;
                self.dispatch_mouse_move(ev, cx);
            }
            PlatformInput::MouseExited(ev) => {
                self.mouse_position = ev.position;
                self.modifiers = ev.modifiers;
                self.dispatch_mouse_exit(ev, cx);
            }
            PlatformInput::ScrollWheel(ev) => {
                self.mouse_position = ev.position;
                self.modifiers = ev.modifiers;
                self.dispatch_scroll_wheel(ev, cx);
            }
            PlatformInput::FileDrop(ev) => {
                self.dispatch_file_drop(ev, cx);
            }
            PlatformInput::KeyDown(ev) => {
                self.modifiers = ev.keystroke.modifiers;
                self.dispatch_key_down(ev, cx);
                default_prevented = !cx.propagate();
            }
            PlatformInput::KeyUp(ev) => {
                self.modifiers = ev.keystroke.modifiers;
                self.dispatch_key_up(ev, cx);
            }
            PlatformInput::ModifiersChanged(ev) => {
                self.modifiers = ev.modifiers;
                self.dispatch_modifiers_changed(ev, cx);
            }
        }

        DispatchEventResult {
            propagate: cx.propagate(),
            default_prevented,
        }
    }

    /// Synthesizes and dispatches a `KeyDownEvent` for `keystroke`.
    pub fn dispatch_keystroke(
        &mut self,
        keystroke: Keystroke,
        cx: &mut App,
    ) -> DispatchEventResult {
        let ev = KeyDownEvent {
            keystroke,
            is_held: false,
        };
        self.dispatch_event(PlatformInput::KeyDown(ev), cx)
    }

    fn hit_test_hitboxes(&self, position: Point<Pixels>, is_scroll: bool) -> Vec<HitboxId> {
        let mut hit = Vec::new();
        for hb in self.rendered_frame.hitboxes.iter().rev() {
            if !hb.contains(&position) {
                continue;
            }
            hit.push(hb.id);
            match hb.behavior {
                HitboxBehavior::Normal => {}
                HitboxBehavior::BlockMouse => break,
                HitboxBehavior::BlockMouseExceptScroll => {
                    if !is_scroll {
                        break;
                    }
                }
            }
        }
        hit
    }

    fn dispatch_mouse_down(&mut self, ev: &MouseDownEvent, cx: &mut App) {
        let hit_ids = self.hit_test_hitboxes(ev.position, false);
        let hit_set: FxHashSet<HitboxId> = hit_ids.iter().copied().collect();

        let globals = self.rendered_frame.global_mouse_listeners.clone();
        for listener in &globals {
            if let AnyMouseListener::Down(cb) = listener {
                cb.borrow_mut()(ev, DispatchPhase::Capture, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }

        let entries = self.rendered_frame.hitbox_listeners.clone();
        for &hid in hit_ids.iter().rev() {
            for entry in &entries {
                if entry.hitbox_id == hid
                    && let AnyMouseListener::Down(cb) = &entry.listener
                {
                    cb.borrow_mut()(ev, DispatchPhase::Capture, self, cx);
                    if !cx.propagate() {
                        return;
                    }
                }
            }
        }

        for entry in &entries {
            if let AnyMouseListener::DownOut(cb) = &entry.listener
                && !hit_set.contains(&entry.hitbox_id)
            {
                cb.borrow_mut()(ev, DispatchPhase::Capture, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }

        for hid in hit_ids {
            for entry in entries.iter().rev() {
                if entry.hitbox_id == hid
                    && let AnyMouseListener::Down(cb) = &entry.listener
                {
                    cb.borrow_mut()(ev, DispatchPhase::Bubble, self, cx);
                    if !cx.propagate() {
                        return;
                    }
                }
            }
        }

        for listener in &globals {
            if let AnyMouseListener::Down(cb) = listener {
                cb.borrow_mut()(ev, DispatchPhase::Bubble, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }
    }

    fn dispatch_mouse_up(&mut self, ev: &MouseUpEvent, cx: &mut App) {
        let hit_ids = self.hit_test_hitboxes(ev.position, false);
        let hit_set: FxHashSet<HitboxId> = hit_ids.iter().copied().collect();

        let globals = self.rendered_frame.global_mouse_listeners.clone();
        for listener in &globals {
            if let AnyMouseListener::Up(cb) = listener {
                cb.borrow_mut()(ev, DispatchPhase::Capture, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }

        let entries = self.rendered_frame.hitbox_listeners.clone();
        for entry in &entries {
            if let AnyMouseListener::UpOut(cb) = &entry.listener
                && !hit_set.contains(&entry.hitbox_id)
            {
                cb.borrow_mut()(ev, DispatchPhase::Capture, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }

        for hid in hit_ids {
            for entry in entries.iter().rev() {
                if entry.hitbox_id == hid
                    && let AnyMouseListener::Up(cb) | AnyMouseListener::Drop(cb) = &entry.listener
                {
                    cb.borrow_mut()(ev, DispatchPhase::Bubble, self, cx);
                    if !cx.propagate() {
                        return;
                    }
                }
            }
        }

        for listener in &globals {
            if let AnyMouseListener::Up(cb) = listener {
                cb.borrow_mut()(ev, DispatchPhase::Bubble, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }
    }

    fn dispatch_mouse_move(&mut self, ev: &MouseMoveEvent, cx: &mut App) {
        if ev.pressed_button == Some(MouseButton::Left)
            && !cx.has_active_drag()
            && let Some((start_pos, ctor)) = self.pending_drag.take()
        {
            let offset = ev.position - start_pos;
            let drag = ctor(&offset, self, cx);
            cx.start_drag(drag);
        }

        let hit_ids = self.hit_test_hitboxes(ev.position, false);
        let new_hovered: FxHashSet<HitboxId> = hit_ids.iter().copied().collect();
        let prev_hovered = std::mem::replace(
            &mut self.rendered_frame.hovered_hitboxes,
            new_hovered.clone(),
        );
        self.platform_window
            .wanted_cursor_style(self.wanted_cursor_style());

        let hover_entries = self.rendered_frame.hover_listeners.clone();
        for entry in &hover_entries {
            let was = prev_hovered.contains(&entry.hitbox_id);
            let now = new_hovered.contains(&entry.hitbox_id);
            if was != now {
                entry.listener.borrow_mut()(now, self, cx);
            }
        }

        let globals = self.rendered_frame.global_mouse_listeners.clone();
        for listener in &globals {
            if let AnyMouseListener::Move(cb) = listener {
                cb.borrow_mut()(ev, DispatchPhase::Capture, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }

        let entries = self.rendered_frame.hitbox_listeners.clone();
        for hid in hit_ids {
            for entry in entries.iter().rev() {
                if entry.hitbox_id == hid
                    && let AnyMouseListener::Move(cb) = &entry.listener
                {
                    cb.borrow_mut()(ev, DispatchPhase::Bubble, self, cx);
                    if !cx.propagate() {
                        return;
                    }
                }
            }
        }

        for listener in &globals {
            if let AnyMouseListener::Move(cb) = listener {
                cb.borrow_mut()(ev, DispatchPhase::Bubble, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }
    }

    fn dispatch_mouse_exit(&mut self, ev: &MouseExitEvent, cx: &mut App) {
        let prev_hovered = std::mem::take(&mut self.rendered_frame.hovered_hitboxes);
        self.platform_window
            .wanted_cursor_style(self.wanted_cursor_style());
        let hover_entries = self.rendered_frame.hover_listeners.clone();
        for entry in &hover_entries {
            if prev_hovered.contains(&entry.hitbox_id) {
                entry.listener.borrow_mut()(false, self, cx);
            }
        }
        let globals = self.rendered_frame.global_mouse_listeners.clone();
        for listener in &globals {
            if let AnyMouseListener::Exit(cb) = listener {
                cb.borrow_mut()(ev, DispatchPhase::Bubble, self, cx);
            }
        }
    }

    fn dispatch_scroll_wheel(&mut self, ev: &ScrollWheelEvent, cx: &mut App) {
        let hit_ids = self.hit_test_hitboxes(ev.position, true);

        let globals = self.rendered_frame.global_mouse_listeners.clone();
        for listener in &globals {
            if let AnyMouseListener::Scroll(cb) = listener {
                cb.borrow_mut()(ev, DispatchPhase::Capture, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }

        let entries = self.rendered_frame.hitbox_listeners.clone();
        for hid in hit_ids {
            for entry in entries.iter().rev() {
                if entry.hitbox_id == hid
                    && let AnyMouseListener::Scroll(cb) = &entry.listener
                {
                    cb.borrow_mut()(ev, DispatchPhase::Bubble, self, cx);
                    if !cx.propagate() {
                        return;
                    }
                }
            }
        }

        for listener in &globals {
            if let AnyMouseListener::Scroll(cb) = listener {
                cb.borrow_mut()(ev, DispatchPhase::Bubble, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }
    }

    fn dispatch_file_drop(&mut self, ev: &FileDropEvent, cx: &mut App) {
        let clear_drag_on_panic = matches!(
            ev,
            FileDropEvent::Entered { .. } | FileDropEvent::Submit { .. }
        );
        let self_ref = &mut *self;
        let cx_ref = &mut *cx;
        let call_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self_ref.dispatch_file_drop_inner(ev, cx_ref);
        }));
        if call_result.is_err() && clear_drag_on_panic {
            cx.stop_active_drag();
        }
        if let Err(payload) = call_result {
            std::panic::resume_unwind(payload);
        }
    }

    fn dispatch_file_drop_inner(&mut self, ev: &FileDropEvent, cx: &mut App) {
        match ev {
            FileDropEvent::Entered { position, paths } => {
                self.mouse_position = *position;
                let view: AnyView = cx.new(|_| paths.clone()).into();
                cx.start_drag(AnyDrag {
                    value: Arc::new(paths.clone()),
                    view,
                    cursor_offset: Point::default(),
                    cursor_style: None,
                });
            }
            FileDropEvent::Pending { position } => {
                self.mouse_position = *position;
                let move_ev = MouseMoveEvent {
                    position: *position,
                    pressed_button: None,
                    modifiers: self.modifiers,
                };
                self.dispatch_mouse_move(&move_ev, cx);
                cx.reset_propagation();
            }
            FileDropEvent::Submit { position } => {
                self.mouse_position = *position;
                let hit_ids = self.hit_test_hitboxes(*position, false);
                let entries = self.rendered_frame.hitbox_listeners.clone();
                let synthetic_up = MouseUpEvent {
                    button: MouseButton::Left,
                    position: *position,
                    modifiers: self.modifiers,
                    click_count: 1,
                };
                'outer: for hid in hit_ids {
                    for entry in entries.iter().rev() {
                        if entry.hitbox_id == hid
                            && let AnyMouseListener::Drop(cb) = &entry.listener
                        {
                            cb.borrow_mut()(&synthetic_up, DispatchPhase::Bubble, self, cx);
                            if !cx.propagate() {
                                break 'outer;
                            }
                        }
                    }
                }
                cx.stop_active_drag();
            }
            FileDropEvent::Exited => {
                cx.stop_active_drag();
            }
        }

        let globals = self.rendered_frame.global_mouse_listeners.clone();
        for listener in &globals {
            if let AnyMouseListener::FileDrop(cb) = listener {
                cb.borrow_mut()(ev, DispatchPhase::Capture, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }
        for listener in &globals {
            if let AnyMouseListener::FileDrop(cb) = listener {
                cb.borrow_mut()(ev, DispatchPhase::Bubble, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }
    }

    fn dispatch_key_down(&mut self, ev: &KeyDownEvent, cx: &mut App) {
        let focus_path = self.current_focus_path();
        let entries = self.rendered_frame.key_down_listeners.clone();

        for entry in &entries {
            if entry.focus_id.is_none() {
                entry.listener.borrow_mut()(ev, DispatchPhase::Capture, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }
        for &fid in &focus_path {
            for entry in &entries {
                if entry.focus_id == Some(fid) {
                    entry.listener.borrow_mut()(ev, DispatchPhase::Capture, self, cx);
                    if !cx.propagate() {
                        return;
                    }
                }
            }
        }
        for &fid in focus_path.iter().rev() {
            for entry in entries.iter().rev() {
                if entry.focus_id == Some(fid) {
                    entry.listener.borrow_mut()(ev, DispatchPhase::Bubble, self, cx);
                    if !cx.propagate() {
                        return;
                    }
                }
            }
        }
        for entry in &entries {
            if entry.focus_id.is_none() {
                entry.listener.borrow_mut()(ev, DispatchPhase::Bubble, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }
    }

    fn dispatch_key_up(&mut self, ev: &KeyUpEvent, cx: &mut App) {
        let focus_path = self.current_focus_path();
        let entries = self.rendered_frame.key_up_listeners.clone();

        for entry in &entries {
            if entry.focus_id.is_none() {
                entry.listener.borrow_mut()(ev, DispatchPhase::Capture, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }
        for &fid in &focus_path {
            for entry in &entries {
                if entry.focus_id == Some(fid) {
                    entry.listener.borrow_mut()(ev, DispatchPhase::Capture, self, cx);
                    if !cx.propagate() {
                        return;
                    }
                }
            }
        }
        for &fid in focus_path.iter().rev() {
            for entry in entries.iter().rev() {
                if entry.focus_id == Some(fid) {
                    entry.listener.borrow_mut()(ev, DispatchPhase::Bubble, self, cx);
                    if !cx.propagate() {
                        return;
                    }
                }
            }
        }
        for entry in &entries {
            if entry.focus_id.is_none() {
                entry.listener.borrow_mut()(ev, DispatchPhase::Bubble, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }
    }

    fn dispatch_modifiers_changed(&mut self, ev: &ModifiersChangedEvent, cx: &mut App) {
        let focus_path = self.current_focus_path();
        let entries = self.rendered_frame.modifiers_listeners.clone();

        for &fid in focus_path.iter().rev() {
            for entry in entries.iter().rev() {
                if entry.focus_id == Some(fid) {
                    entry.listener.borrow_mut()(ev, DispatchPhase::Bubble, self, cx);
                    if !cx.propagate() {
                        return;
                    }
                }
            }
        }
        for entry in &entries {
            if entry.focus_id.is_none() {
                entry.listener.borrow_mut()(ev, DispatchPhase::Bubble, self, cx);
                if !cx.propagate() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;
    use std::rc::Rc;

    use super::*;
    use crate::app::{App, Context};
    use crate::element::{InteractiveElement as _, ParentElement as _};
    use crate::geometry::{px, rgb, size};
    use crate::input::{
        ElementInputHandler, EntityInputHandler, ExternalPaths, InputHandler, Keystroke, Modifiers,
        MouseButton, MouseDownEvent, MouseUpEvent, UTF16Selection,
    };
    use crate::platform::{HeadlessPlatform, WindowBounds, WindowOptions};
    use crate::style::Styled as _;
    use crate::view::Render;
    use crate::widgets::div;

    #[test]
    fn window_capture_bubble_occlude_debug_bounds_and_file_drop() {
        let log: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
        let dropped_paths: Rc<RefCell<Vec<PathBuf>>> = Rc::new(RefCell::new(Vec::new()));
        let focus_events: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));

        struct Probe {
            focus: FocusHandle,
            log: Rc<RefCell<Vec<&'static str>>>,
            dropped_paths: Rc<RefCell<Vec<PathBuf>>>,
            focus_events: Rc<RefCell<Vec<&'static str>>>,
        }

        impl Render for Probe {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut Context<Self>,
            ) -> impl crate::element::IntoElement {
                let log_cap_mouse = Rc::clone(&self.log);
                let log_bub_mouse = Rc::clone(&self.log);
                let log_cap_key = Rc::clone(&self.log);
                let log_bub_key = Rc::clone(&self.log);
                let log_under = Rc::clone(&self.log);
                let log_occ = Rc::clone(&self.log);
                let drop_store = Rc::clone(&self.dropped_paths);
                let fe_in = Rc::clone(&self.focus_events);
                let fe_out = Rc::clone(&self.focus_events);

                div()
                    .size_full()
                    .track_focus(&self.focus)
                    .on_focus(move |_, _| fe_in.borrow_mut().push("focus"))
                    .on_blur(move |_, _| fe_out.borrow_mut().push("blur"))
                    .capture_any_mouse_down(move |_, _, _| {
                        log_cap_mouse.borrow_mut().push("cap_mouse");
                    })
                    .capture_key_down(move |_, _, _| {
                        log_cap_key.borrow_mut().push("cap_key");
                    })
                    .on_key_down(move |_, _, _| {
                        log_bub_key.borrow_mut().push("bub_key");
                    })
                    .on_drop::<ExternalPaths>(move |paths, _, _| {
                        *drop_store.borrow_mut() = paths.paths().to_vec();
                    })
                    .child(
                        div()
                            .id("target")
                            .debug_selector(|| "probe.target".to_owned())
                            .w(px(100.0))
                            .h(px(100.0))
                            .bg(rgb(0x334455))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                log_bub_mouse.borrow_mut().push("bub_mouse");
                                cx.stop_propagation();
                            }),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(150.0))
                            .top(px(0.0))
                            .w(px(100.0))
                            .h(px(100.0))
                            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                log_under.borrow_mut().push("under");
                            }),
                    )
                    .child(
                        div()
                            .absolute()
                            .left(px(150.0))
                            .top(px(0.0))
                            .w(px(100.0))
                            .h(px(100.0))
                            .occlude()
                            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                                log_occ.borrow_mut().push("occluder");
                            }),
                    )
            }
        }

        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app_guard = app_cell.borrow_mut();
        let app: &mut App = &mut app_guard;
        let focus_out = app.focus_handle();
        let log_c = Rc::clone(&log);
        let drop_c = Rc::clone(&dropped_paths);
        let fe_c = Rc::clone(&focus_events);

        let win = app
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(400.0), px(200.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |window, cx| {
                    let fh = cx.focus_handle();
                    window.focus(&fh);
                    cx.new(|_| Probe {
                        focus: fh,
                        log: log_c,
                        dropped_paths: drop_c,
                        focus_events: fe_c,
                    })
                },
            )
            .expect("open");

        win.into_any()
            .update(app, |_, window, cx| {
                window.draw(cx);
                assert_eq!(
                    window.debug_bounds("probe.target"),
                    Some(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(100.0), px(100.0))
                    ))
                );

                // Capture runs before bubble on target.
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position: point(px(10.0), px(10.0)),
                        modifiers: Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                assert_eq!(*log.borrow(), vec!["cap_mouse", "bub_mouse"]);

                // BlockMouse occluder blocks underlying hitbox and behind hitboxes.
                log.borrow_mut().clear();
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position: point(px(170.0), px(20.0)),
                        modifiers: Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                assert_eq!(*log.borrow(), vec!["occluder"]);

                // Capture keystroke runs before bubble keystroke.
                log.borrow_mut().clear();
                let ks = Keystroke::parse("a").expect("keystroke");
                window.dispatch_keystroke(ks, cx);
                assert_eq!(*log.borrow(), vec!["cap_key", "bub_key"]);

                // External file drop reaches on_drop::<ExternalPaths>.
                let path = PathBuf::from("/tmp/dropped.txt");
                window.dispatch_event(
                    PlatformInput::FileDrop(FileDropEvent::Entered {
                        position: point(px(20.0), px(20.0)),
                        paths: ExternalPaths::new(vec![path.clone()]),
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::FileDrop(FileDropEvent::Submit {
                        position: point(px(20.0), px(20.0)),
                    }),
                    cx,
                );
                assert_eq!(*dropped_paths.borrow(), vec![path]);

                // Focus transition events fired on initial draw and blur.
                assert_eq!(*focus_events.borrow(), vec!["focus"]);
                window.focus_with_events(&focus_out, cx);
                assert_eq!(*focus_events.borrow(), vec!["focus", "blur"]);
            })
            .expect("update window");
    }

    #[test]
    fn window_handle_input_and_replace_text_in_range_from_key() {
        #[derive(Default)]
        struct TextState {
            buf: String,
        }
        struct MockInput {
            state: Rc<RefCell<TextState>>,
        }
        impl InputHandler for MockInput {
            fn selected_text_range(
                &mut self,
                _: bool,
                _: &mut Window,
                _: &mut App,
            ) -> Option<UTF16Selection> {
                None
            }
            fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
                None
            }
            fn unmark_text(&mut self, _: &mut Window, _: &mut App) {}
            fn replace_text_in_range(
                &mut self,
                _: Option<Range<usize>>,
                text: &str,
                _: &mut Window,
                _: &mut App,
            ) {
                self.state.borrow_mut().buf.push_str(text);
            }
            fn replace_and_mark_text_in_range(
                &mut self,
                _: Option<Range<usize>>,
                _: &str,
                _: Option<Range<usize>>,
                _: &mut Window,
                _: &mut App,
            ) {
            }
            fn text_for_range(
                &mut self,
                _: Range<usize>,
                _: &mut Option<Range<usize>>,
                _: &mut Window,
                _: &mut App,
            ) -> Option<String> {
                None
            }
            fn bounds_for_range(
                &mut self,
                _: Range<usize>,
                _: &mut Window,
                _: &mut App,
            ) -> Option<Bounds<Pixels>> {
                None
            }
            fn character_index_for_point(
                &mut self,
                _: Point<Pixels>,
                _: &mut Window,
                _: &mut App,
            ) -> Option<usize> {
                None
            }
        }

        struct ImeView {
            focus: FocusHandle,
            state: Rc<RefCell<TextState>>,
        }
        impl EntityInputHandler for ImeView {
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
                self.state.borrow_mut().buf.push_str(text);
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
        impl Render for ImeView {
            fn render(
                &mut self,
                window: &mut Window,
                cx: &mut Context<Self>,
            ) -> impl crate::element::IntoElement {
                let handler = MockInput {
                    state: Rc::clone(&self.state),
                };
                window.handle_input(&self.focus, handler, cx);
                div().size_full().track_focus(&self.focus)
            }
        }

        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let state = Rc::new(RefCell::new(TextState::default()));
        let state_c = Rc::clone(&state);
        let allow_close = Rc::new(Cell::new(false));
        let allow_c = Rc::clone(&allow_close);

        let win = {
            let mut app_guard = app_cell.borrow_mut();
            let app: &mut App = &mut app_guard;
            app.open_window(WindowOptions::default(), |window, cx| {
                let fh = cx.focus_handle();
                window.focus(&fh);
                window.on_window_should_close(cx, move |_, _| allow_c.get());
                cx.new(|_| ImeView {
                    focus: fh,
                    state: state_c,
                })
            })
            .expect("open")
        };

        let mut ih = {
            let mut app_guard = app_cell.borrow_mut();
            let app: &mut App = &mut app_guard;
            win.into_any()
                .update(app, |_, window, cx| {
                    window.draw(cx);
                    assert!(!window.should_close(cx));
                    allow_close.set(true);
                    assert!(window.should_close(cx));
                    window.take_last_input_handler().expect("input handler")
                })
                .expect("draw")
        };

        // PlatformInputHandler updates Window/App when AppCell is not already borrowed.
        ih.replace_text_in_range_from_key(None, "hi");
        assert_eq!(state.borrow().buf, "hi");

        let mut app_guard = app_cell.borrow_mut();
        let app: &mut App = &mut app_guard;
        win.into_any()
            .update(app, |_, window, cx| {
                // Also verify ElementInputHandler forwarding.
                let view_entity = window
                    .root
                    .clone()
                    .and_then(|v| v.downcast::<ImeView>().ok())
                    .expect("root");
                let mut eh = ElementInputHandler::new(
                    Bounds::new(point(px(0.0), px(0.0)), size(px(10.0), px(10.0))),
                    view_entity,
                );
                eh.replace_text_in_range_from_key(None, "!", window, cx);
                assert_eq!(state.borrow().buf, "hi!");

                // Verify synthetic MouseUp dispatches without panicking.
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position: point(px(5.0), px(5.0)),
                        modifiers: Modifiers::default(),
                        click_count: 1,
                    }),
                    cx,
                );
            })
            .expect("update window");
    }

    #[test]
    fn paint_path_accepts_rgba_hsla_and_background_with_opacity() {
        use crate::geometry::{hsla, linear_color_stop, linear_gradient, rgb};
        use crate::gpu::DrawnKind;
        use crate::widgets::path::PathBuilder;

        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app_guard = app_cell.borrow_mut();
        let app: &mut App = &mut app_guard;
        let win = app
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(200.0), px(200.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| crate::view::EmptyView),
            )
            .expect("open");

        let mut builder_a = PathBuilder::fill();
        builder_a.move_to(point(px(0.0), px(0.0)));
        builder_a.line_to(point(px(20.0), px(0.0)));
        builder_a.line_to(point(px(10.0), px(20.0)));
        builder_a.close();
        let path_a = builder_a.build().expect("path_a");
        let path_b = path_a.clone();
        let path_c = path_a.clone();

        let rgba_color = rgb(0x112233);
        let hsla_color = hsla(0.5, 0.8, 0.4, 0.8);
        let grad_bg = linear_gradient(
            90.0,
            linear_color_stop(rgb(0xff0000), 0.0),
            linear_color_stop(rgb(0x0000ff), 1.0),
        );

        let prims = win
            .into_any()
            .update(app, |_, window, cx| {
                window.draw(cx);
                window.next_frame.clear();
                window.paint_path(path_a, rgba_color);
                window.paint_path(path_b, hsla_color);
                window.with_element_opacity(Some(0.5), |window| {
                    window.paint_path(path_c, grad_bg);
                });
                window.next_frame.scene.finish();
                window.next_frame.scene.drawn_primitives()
            })
            .expect("paint paths");

        let path_prims: Vec<_> = prims
            .into_iter()
            .filter(|p| p.kind == DrawnKind::Path)
            .collect();
        assert_eq!(path_prims.len(), 3);
        assert_eq!(path_prims[0].background, Some(Background::from(rgba_color)));
        assert_eq!(path_prims[1].background, Some(Background::from(hsla_color)));
        assert_eq!(path_prims[2].background, Some(grad_bg.opacity(0.5)));
    }

    #[test]
    fn hover_style_applies_on_first_refresh_after_cached_any_view_hit() {
        use crate::element::{InteractiveElement as _, ParentElement as _};
        use crate::geometry::rgb;
        use crate::gpu::DrawnKind;
        use crate::style::{StyleRefinement, Styled as _};
        use crate::view::Render;
        use crate::widgets::div;

        struct HoverChild {
            renders: Rc<Cell<usize>>,
            bg: crate::geometry::Rgba,
            hover_bg: crate::geometry::Rgba,
            id_name: &'static str,
        }

        impl Render for HoverChild {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut Context<Self>,
            ) -> impl crate::element::IntoElement {
                self.renders.set(self.renders.get() + 1);
                div()
                    .id(self.id_name)
                    .w(px(80.0))
                    .h(px(40.0))
                    .bg(self.bg)
                    .hover(|s| s.bg(self.hover_bg))
            }
        }

        struct CachedHost {
            a: AnyView,
            b: AnyView,
        }

        impl Render for CachedHost {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut Context<Self>,
            ) -> impl crate::element::IntoElement {
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .child(self.a.clone())
                    .child(self.b.clone())
            }
        }

        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app_guard = app_cell.borrow_mut();
        let app: &mut App = &mut app_guard;

        let renders_a = Rc::new(Cell::new(0));
        let renders_b = Rc::new(Cell::new(0));
        let renders_a_c = Rc::clone(&renders_a);
        let renders_b_c = Rc::clone(&renders_b);

        let red = rgb(0xff0000);
        let green = rgb(0x00ff00);
        let blue = rgb(0x0000ff);
        let yellow = rgb(0xffff00);

        let win = app
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(200.0), px(200.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| {
                    let a_entity = cx.new(|_| HoverChild {
                        renders: renders_a_c,
                        bg: red,
                        hover_bg: green,
                        id_name: "hover-a",
                    });
                    let b_entity = cx.new(|_| HoverChild {
                        renders: renders_b_c,
                        bg: blue,
                        hover_bg: yellow,
                        id_name: "hover-b",
                    });
                    let a_cached = AnyView::from(a_entity)
                        .cached(StyleRefinement::default().w(px(80.0)).h(px(40.0)));
                    let b_cached = AnyView::from(b_entity)
                        .cached(StyleRefinement::default().w(px(80.0)).h(px(40.0)));
                    cx.new(|_| CachedHost {
                        a: a_cached,
                        b: b_cached,
                    })
                },
            )
            .expect("open");

        win.into_any()
            .update(app, |_, window, cx| {
                // Start with cursor outside both hitboxes.
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(px(180.0), px(180.0)),
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );

                // Frame 1: initial render (miss for both cached views).
                window.draw(cx);
                assert_eq!(renders_a.get(), 1);
                assert_eq!(renders_b.get(), 1);
                let frame1_quads: Vec<_> = window
                    .drawn_primitives()
                    .into_iter()
                    .filter(|p| p.kind == DrawnKind::Quad)
                    .collect();
                assert_eq!(frame1_quads[0].background, Some(Background::from(red)));
                assert_eq!(frame1_quads[1].background, Some(Background::from(blue)));

                // Frame 2: non-refreshing draw -> both views hit cache (`reuse_prepaint`).
                window.draw(cx);
                assert_eq!(renders_a.get(), 1);
                assert_eq!(renders_b.get(), 1);

                // Move pointer onto `b` (y in 40..80) after cached Frame 2.
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(px(20.0), px(55.0)),
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
                assert!(window.dirty, "hover transition should mark window dirty");

                // Frame 3: very first refresh frame after cache hit must apply `.hover(...)` on `b`!
                window.draw(cx);
                assert_eq!(renders_b.get(), 2);
                let frame3_quads: Vec<_> = window
                    .drawn_primitives()
                    .into_iter()
                    .filter(|p| p.kind == DrawnKind::Quad)
                    .collect();
                assert_eq!(frame3_quads[0].background, Some(Background::from(red)));
                assert_eq!(
                    frame3_quads[1].background,
                    Some(Background::from(yellow)),
                    "hover style must apply on the first refresh frame after a cached AnyView hit"
                );

                // Frame 4: another cache hit while staying hovered, then move outside and refresh.
                window.draw(cx);
                assert_eq!(renders_b.get(), 2);
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(px(180.0), px(180.0)),
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
                window.draw(cx);
                let frame5_quads: Vec<_> = window
                    .drawn_primitives()
                    .into_iter()
                    .filter(|p| p.kind == DrawnKind::Quad)
                    .collect();
                assert_eq!(frame5_quads[1].background, Some(Background::from(blue)));
            })
            .expect("update window");
    }

    #[test]
    fn blur_with_events_marks_invalidator_dirty() {
        use crate::element::IntoElement;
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

        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app_guard = app_cell.borrow_mut();
        let app: &mut App = &mut app_guard;
        let win = app
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(200.0), px(100.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| EmptyRoot),
            )
            .expect("open");

        win.into_any()
            .update(app, |_, window, cx| {
                let focus = cx.focus_handle();
                window.focus_with_events(&focus, cx);
                window.dirty = false;
                window.invalidator.set_dirty(false);
                assert!(!window.invalidator.is_dirty());

                window.blur_with_events(cx);
                assert!(window.dirty);
                assert!(
                    window.invalidator.is_dirty(),
                    "blur_with_events must propagate dirty state to invalidator"
                );
            })
            .expect("update window");
    }

    #[test]
    fn window_file_drop_panic_clears_active_drag() {
        use crate::element::IntoElement;
        use std::panic::{AssertUnwindSafe, catch_unwind};

        struct DropTargetView {
            panic_on_drop: Rc<Cell<bool>>,
            panic_on_global_enter: Rc<Cell<bool>>,
            dropped_count: Rc<Cell<usize>>,
        }

        impl Render for DropTargetView {
            fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                let global_panic = Rc::clone(&self.panic_on_global_enter);
                window.on_mouse_event::<FileDropEvent>(move |ev, phase, _, _| {
                    if phase == DispatchPhase::Capture
                        && matches!(ev, FileDropEvent::Entered { .. })
                        && global_panic.replace(false)
                    {
                        panic!("intentional FileDropEvent::Entered global listener panic");
                    }
                });

                let drop_panic = Rc::clone(&self.panic_on_drop);
                let dropped = Rc::clone(&self.dropped_count);
                div().size_full().on_drop::<ExternalPaths>(move |_, _, _| {
                    if drop_panic.replace(false) {
                        panic!("intentional Drop listener panic");
                    }
                    dropped.set(dropped.get() + 1);
                })
            }
        }

        let panic_on_drop = Rc::new(Cell::new(false));
        let panic_on_global_enter = Rc::new(Cell::new(true));
        let dropped_count = Rc::new(Cell::new(0_usize));

        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let win = {
            let mut app = app_cell.borrow_mut();
            let pd = Rc::clone(&panic_on_drop);
            let pg = Rc::clone(&panic_on_global_enter);
            let dc = Rc::clone(&dropped_count);
            app.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(200.0), px(100.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| {
                    cx.new(|_| DropTargetView {
                        panic_on_drop: pd,
                        panic_on_global_enter: pg,
                        dropped_count: dc,
                    })
                },
            )
            .expect("open")
        };

        {
            let mut app = app_cell.borrow_mut();
            win.into_any()
                .update(&mut *app, |_, window, cx| {
                    window.draw(cx);
                })
                .expect("draw");
        }

        // 1. Panic in global FileDrop listener during FileDropEvent::Entered must clear active_drag.
        let enter_res = catch_unwind(AssertUnwindSafe(|| {
            let mut app = app_cell.borrow_mut();
            let _res = win.into_any().update(&mut *app, |_, window, cx| {
                window.dispatch_event(
                    PlatformInput::FileDrop(FileDropEvent::Entered {
                        position: point(px(10.0), px(10.0)),
                        paths: ExternalPaths::new(vec![PathBuf::from("/tmp/a.txt")]),
                    }),
                    cx,
                );
            });
        }));
        assert!(enter_res.is_err());
        assert!(
            !app_cell.borrow().has_active_drag(),
            "active_drag must be cleared if FileDropEvent::Entered panics"
        );

        // 2. Normal Entered starts drag, then panic in Drop listener during Submit must clear active_drag.
        panic_on_drop.set(true);
        let submit_res = catch_unwind(AssertUnwindSafe(|| {
            let mut app = app_cell.borrow_mut();
            let _res = win.into_any().update(&mut *app, |_, window, cx| {
                window.dispatch_event(
                    PlatformInput::FileDrop(FileDropEvent::Entered {
                        position: point(px(10.0), px(10.0)),
                        paths: ExternalPaths::new(vec![PathBuf::from("/tmp/b.txt")]),
                    }),
                    cx,
                );
                assert!(cx.has_active_drag());
                window.dispatch_event(
                    PlatformInput::FileDrop(FileDropEvent::Submit {
                        position: point(px(10.0), px(10.0)),
                    }),
                    cx,
                );
            });
        }));
        assert!(submit_res.is_err());
        assert!(
            !app_cell.borrow().has_active_drag(),
            "active_drag must be cleared if FileDropEvent::Submit panics"
        );

        // 3. Subsequent normal drop succeeds cleanly.
        {
            let mut app = app_cell.borrow_mut();
            win.into_any()
                .update(&mut *app, |_, window, cx| {
                    window.dispatch_event(
                        PlatformInput::FileDrop(FileDropEvent::Entered {
                            position: point(px(10.0), px(10.0)),
                            paths: ExternalPaths::new(vec![PathBuf::from("/tmp/c.txt")]),
                        }),
                        cx,
                    );
                    assert!(cx.has_active_drag());
                    window.dispatch_event(
                        PlatformInput::FileDrop(FileDropEvent::Submit {
                            position: point(px(10.0), px(10.0)),
                        }),
                        cx,
                    );
                    assert!(!cx.has_active_drag());
                })
                .expect("normal drop");
        }
        assert_eq!(dropped_count.get(), 1);
    }

    #[test]
    fn a_cached_view_keeps_its_cursor_style_and_moving_away_ends_it() {
        use crate::element::ParentElement as _;
        use crate::style::{StyleRefinement, Styled as _};
        use crate::view::Render;
        use crate::widgets::div;

        struct Link;
        impl Render for Link {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut Context<Self>,
            ) -> impl crate::element::IntoElement {
                div().w(px(80.0)).h(px(40.0)).cursor_pointer()
            }
        }
        struct Host(AnyView);
        impl Render for Host {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut Context<Self>,
            ) -> impl crate::element::IntoElement {
                div().size_full().child(self.0.clone())
            }
        }

        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app = app_cell.borrow_mut();
        let window = app
            .open_window(WindowOptions::default(), |_, cx| {
                let link = AnyView::from(cx.new(|_| Link))
                    .cached(StyleRefinement::default().w(px(80.0)).h(px(40.0)));
                cx.new(|_| Host(link))
            })
            .expect("open");
        window
            .into_any()
            .update(&mut *app, |_, window, cx| {
                window.draw(cx);
                let event = |x| {
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(px(x), px(20.0)),
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    })
                };
                window.dispatch_event(event(200.0), cx);
                assert_eq!(window.wanted_cursor_style(), CursorStyle::Arrow);
                window.dispatch_event(event(20.0), cx);
                assert_eq!(window.wanted_cursor_style(), CursorStyle::PointingHand);
                // The second frame reuses the link from the first.
                window.draw(cx);
                assert_eq!(window.wanted_cursor_style(), CursorStyle::PointingHand);
                window.dispatch_event(event(200.0), cx);
                assert_eq!(window.wanted_cursor_style(), CursorStyle::Arrow);
            })
            .expect("update");
    }

    #[test]
    fn cached_view_hit_preserves_input_handlers_and_global_mouse_listeners() {
        use crate::input::{InputHandler, UTF16Selection};
        use crate::style::StyleRefinement;

        struct RecordingInput {
            committed: Rc<RefCell<String>>,
        }
        impl InputHandler for RecordingInput {
            fn selected_text_range(
                &mut self,
                _: bool,
                _: &mut Window,
                _: &mut App,
            ) -> Option<UTF16Selection> {
                None
            }
            fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
                None
            }
            fn unmark_text(&mut self, _: &mut Window, _: &mut App) {}
            fn text_for_range(
                &mut self,
                _: Range<usize>,
                _: &mut Option<Range<usize>>,
                _: &mut Window,
                _: &mut App,
            ) -> Option<String> {
                None
            }
            fn replace_text_in_range(
                &mut self,
                _: Option<Range<usize>>,
                text: &str,
                _: &mut Window,
                _: &mut App,
            ) {
                self.committed.borrow_mut().push_str(text);
            }
            fn replace_and_mark_text_in_range(
                &mut self,
                _: Option<Range<usize>>,
                _: &str,
                _: Option<Range<usize>>,
                _: &mut Window,
                _: &mut App,
            ) {
            }
            fn bounds_for_range(
                &mut self,
                _: Range<usize>,
                _: &mut Window,
                _: &mut App,
            ) -> Option<Bounds<Pixels>> {
                None
            }
            fn character_index_for_point(
                &mut self,
                _: Point<Pixels>,
                _: &mut Window,
                _: &mut App,
            ) -> Option<usize> {
                None
            }
        }

        struct CachedChild {
            focus: FocusHandle,
            render_count: Rc<Cell<usize>>,
            committed: Rc<RefCell<String>>,
            mouse_moves: Rc<Cell<usize>>,
        }
        impl Render for CachedChild {
            fn render(
                &mut self,
                window: &mut Window,
                cx: &mut Context<Self>,
            ) -> impl crate::element::IntoElement {
                self.render_count.set(self.render_count.get() + 1);
                window.handle_input(
                    &self.focus,
                    RecordingInput {
                        committed: Rc::clone(&self.committed),
                    },
                    cx,
                );
                let moves = Rc::clone(&self.mouse_moves);
                window.on_mouse_event(move |_ev: &MouseMoveEvent, phase, _, _| {
                    if phase == DispatchPhase::Bubble {
                        moves.set(moves.get() + 1);
                    }
                });
                div().size_full().track_focus(&self.focus)
            }
        }

        struct HostView {
            child: AnyView,
        }
        impl Render for HostView {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut Context<Self>,
            ) -> impl crate::element::IntoElement {
                let mut style = StyleRefinement::default();
                style.size.width = Some(crate::geometry::Length::Definite(
                    crate::geometry::DefiniteLength::Fraction(1.0),
                ));
                style.size.height = Some(crate::geometry::Length::Definite(
                    crate::geometry::DefiniteLength::Fraction(1.0),
                ));
                div().size_full().child(self.child.clone().cached(style))
            }
        }

        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let render_count = Rc::new(Cell::new(0));
        let committed = Rc::new(RefCell::new(String::new()));
        let mouse_moves = Rc::new(Cell::new(0));

        let win = {
            let mut app = app_cell.borrow_mut();
            let render_count = Rc::clone(&render_count);
            let committed = Rc::clone(&committed);
            let mouse_moves = Rc::clone(&mouse_moves);
            app.open_window(WindowOptions::default(), move |window, cx| {
                let focus = cx.focus_handle();
                window.focus(&focus);
                let child: AnyView = cx
                    .new(|_| CachedChild {
                        focus,
                        render_count,
                        committed,
                        mouse_moves,
                    })
                    .into();
                cx.new(|_| HostView { child })
            })
            .expect("open")
        };

        // Frame 1: cache miss populates input handler and global mouse listener.
        let mut ih1 = {
            let mut app = app_cell.borrow_mut();
            win.into_any()
                .update(&mut *app, |_, window, cx| {
                    window.draw(cx);
                    window
                        .take_last_input_handler()
                        .expect("input handler on initial draw")
                })
                .expect("frame 1")
        };
        assert_eq!(render_count.get(), 1);
        ih1.replace_text_in_range(None, "a");
        assert_eq!(committed.borrow().as_str(), "a");

        // Frame 2: cache hit (child is not dirty, render_count stays 1).
        let mut ih2 = {
            let mut app = app_cell.borrow_mut();
            win.into_any()
                .update(&mut *app, |_, window, cx| {
                    window.draw(cx);
                    let handler = window
                        .take_last_input_handler()
                        .expect("input handler preserved on cache hit");
                    window.dispatch_event(
                        PlatformInput::MouseMove(MouseMoveEvent {
                            position: point(px(10.0), px(10.0)),
                            pressed_button: None,
                            modifiers: Modifiers::none(),
                        }),
                        cx,
                    );
                    handler
                })
                .expect("frame 2")
        };
        assert_eq!(render_count.get(), 1, "child view must hit cache");
        assert_eq!(
            mouse_moves.get(),
            1,
            "global mouse listener must fire on cached view hit"
        );
        ih2.replace_text_in_range(None, "b");
        assert_eq!(
            committed.borrow().as_str(),
            "ab",
            "replayed IME input handler must remain functional"
        );
    }

    #[test]
    fn cached_view_matches_uncached_frame_state() {
        use crate::input::{InputHandler, UTF16Selection};
        use crate::style::StyleRefinement;

        struct NoopIme {
            committed: Rc<RefCell<String>>,
        }
        impl InputHandler for NoopIme {
            fn selected_text_range(
                &mut self,
                _: bool,
                _: &mut Window,
                _: &mut App,
            ) -> Option<UTF16Selection> {
                None
            }
            fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
                None
            }
            fn unmark_text(&mut self, _: &mut Window, _: &mut App) {}
            fn text_for_range(
                &mut self,
                _: Range<usize>,
                _: &mut Option<Range<usize>>,
                _: &mut Window,
                _: &mut App,
            ) -> Option<String> {
                None
            }
            fn replace_text_in_range(
                &mut self,
                _: Option<Range<usize>>,
                text: &str,
                _: &mut Window,
                _: &mut App,
            ) {
                self.committed.borrow_mut().push_str(text);
            }
            fn replace_and_mark_text_in_range(
                &mut self,
                _: Option<Range<usize>>,
                _: &str,
                _: Option<Range<usize>>,
                _: &mut Window,
                _: &mut App,
            ) {
            }
            fn bounds_for_range(
                &mut self,
                _: Range<usize>,
                _: &mut Window,
                _: &mut App,
            ) -> Option<Bounds<Pixels>> {
                None
            }
            fn character_index_for_point(
                &mut self,
                _: Point<Pixels>,
                _: &mut Window,
                _: &mut App,
            ) -> Option<usize> {
                None
            }
        }

        struct RichChild {
            child_focus: FocusHandle,
            render_count: Rc<Cell<usize>>,
            mouse_downs: Rc<Cell<usize>>,
            key_downs: Rc<Cell<usize>>,
            focus_events: Rc<Cell<usize>>,
            committed: Rc<RefCell<String>>,
        }
        impl Render for RichChild {
            fn render(
                &mut self,
                window: &mut Window,
                cx: &mut Context<Self>,
            ) -> impl crate::element::IntoElement {
                self.render_count.set(self.render_count.get() + 1);
                window.handle_input(
                    &self.child_focus,
                    NoopIme {
                        committed: Rc::clone(&self.committed),
                    },
                    cx,
                );
                let md = Rc::clone(&self.mouse_downs);
                let kd = Rc::clone(&self.key_downs);
                let fe = Rc::clone(&self.focus_events);
                div()
                    .id("rich-child")
                    .w(px(120.0))
                    .h(px(60.0))
                    .bg(rgb(0x224466))
                    .track_focus(&self.child_focus)
                    .on_focus(move |_, _| fe.set(fe.get() + 1))
                    .on_mouse_down(MouseButton::Left, move |_, _, _| md.set(md.get() + 1))
                    .on_key_down(move |_, _, _| kd.set(kd.get() + 1))
            }
        }

        struct Host {
            parent_focus: FocusHandle,
            child: AnyView,
            use_cache: bool,
        }
        impl Render for Host {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut Context<Self>,
            ) -> impl crate::element::IntoElement {
                let child_el = if self.use_cache {
                    self.child
                        .clone()
                        .cached(StyleRefinement::default().w(px(120.0)).h(px(60.0)))
                } else {
                    self.child.clone()
                };
                div()
                    .size_full()
                    .track_focus(&self.parent_focus)
                    .child(child_el)
            }
        }

        #[derive(Debug, PartialEq, Eq)]
        struct FrameSnapshot {
            primitive_count: usize,
            hitbox_count: usize,
            focus_contained: bool,
            input_handler_count: usize,
            has_last_input_handler: bool,
            mouse_downs: usize,
            key_downs: usize,
            committed: String,
        }

        let run_scenario = |use_cache: bool| -> (FrameSnapshot, FrameSnapshot, usize) {
            let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
            let render_count = Rc::new(Cell::new(0));
            let mouse_downs = Rc::new(Cell::new(0));
            let key_downs = Rc::new(Cell::new(0));
            let focus_events = Rc::new(Cell::new(0));
            let committed = Rc::new(RefCell::new(String::new()));

            let (win, parent_id, child_id) = {
                let mut app = app_cell.borrow_mut();
                let rc = Rc::clone(&render_count);
                let md = Rc::clone(&mouse_downs);
                let kd = Rc::clone(&key_downs);
                let fe = Rc::clone(&focus_events);
                let cm = Rc::clone(&committed);
                let mut ids = None;
                let win = app
                    .open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                                point(px(0.0), px(0.0)),
                                size(px(200.0), px(100.0)),
                            ))),
                            ..WindowOptions::default()
                        },
                        |window, cx| {
                            let parent_focus = cx.focus_handle();
                            let child_focus = cx.focus_handle();
                            ids = Some((parent_focus.focus_id(), child_focus.focus_id()));
                            window.focus(&child_focus);
                            let child: AnyView = cx
                                .new(|_| RichChild {
                                    child_focus,
                                    render_count: rc,
                                    mouse_downs: md,
                                    key_downs: kd,
                                    focus_events: fe,
                                    committed: cm,
                                })
                                .into();
                            cx.new(|_| Host {
                                parent_focus,
                                child,
                                use_cache,
                            })
                        },
                    )
                    .expect("open window");
                let (p, c) = ids.expect("focus ids");
                (win, p, c)
            };

            let snap_frame = |text: &str| -> FrameSnapshot {
                let (mut ih_opt, prim_count, hb_count, focus_ok, ih_count) = {
                    let mut app = app_cell.borrow_mut();
                    win.into_any()
                        .update(&mut *app, |_, window, cx| {
                            window.draw(cx);
                            let prim_count = window.drawn_primitives().len();
                            let hb_count = window.rendered_frame.hitboxes.len();
                            let focus_ok = window.focus_tree_contains(parent_id, child_id);
                            let ih_count = window.rendered_frame.input_handlers.len();
                            window.dispatch_event(
                                PlatformInput::MouseDown(MouseDownEvent {
                                    button: MouseButton::Left,
                                    position: point(px(20.0), px(20.0)),
                                    modifiers: Modifiers::none(),
                                    click_count: 1,
                                    first_mouse: false,
                                }),
                                cx,
                            );
                            window.dispatch_keystroke(Keystroke::parse("a").unwrap(), cx);
                            let ih = window.take_last_input_handler();
                            (ih, prim_count, hb_count, focus_ok, ih_count)
                        })
                        .expect("draw frame")
                };
                let has_last_input_handler = ih_opt.is_some();
                if let Some(ih) = ih_opt.as_mut() {
                    ih.replace_text_in_range(None, text);
                }
                FrameSnapshot {
                    primitive_count: prim_count,
                    hitbox_count: hb_count,
                    focus_contained: focus_ok,
                    input_handler_count: ih_count,
                    has_last_input_handler,
                    mouse_downs: mouse_downs.get(),
                    key_downs: key_downs.get(),
                    committed: committed.borrow().clone(),
                }
            };

            let f1 = snap_frame("x");
            let f2 = snap_frame("y");
            (f1, f2, render_count.get())
        };

        let (uncached_f1, uncached_f2, uncached_renders) = run_scenario(false);
        let (cached_f1, cached_f2, cached_renders) = run_scenario(true);

        assert_eq!(uncached_renders, 2, "uncached child renders every frame");
        assert_eq!(cached_renders, 1, "cached child must hit cache on frame 2");
        assert_eq!(cached_f1, uncached_f1, "frame 1 state must match");
        assert_eq!(cached_f2, uncached_f2, "frame 2 cached state must match");
        assert!(cached_f2.focus_contained);
        assert!(cached_f2.has_last_input_handler);
        assert!(cached_f2.primitive_count > 0);
        assert!(cached_f2.hitbox_count > 0);
        assert_eq!(cached_f2.mouse_downs, 2);
        assert_eq!(cached_f2.key_downs, 2);
        assert_eq!(cached_f2.committed, "xy");
    }

    #[cfg(target_os = "macos")]
    use crate::gpu::MetalGpu as OffscreenGpu;
    #[cfg(target_os = "linux")]
    use crate::gpu::WgpuGpu as OffscreenGpu;
    #[cfg(target_os = "linux")]
    use crate::platform::linux::CosmicTextBackend as NativeTextBackend;
    #[cfg(target_os = "macos")]
    use crate::platform::macos::CoreTextBackend as NativeTextBackend;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    struct OffscreenWindow {
        bounds: Bounds<Pixels>,
        scale_factor: f32,
        gpu: OffscreenGpu,
        input_handler: Option<PlatformInputHandler>,
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    impl PlatformWindow for OffscreenWindow {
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
            self.scale_factor
        }
        fn mouse_position(&self) -> Point<Pixels> {
            Point::default()
        }
        fn modifiers(&self) -> Modifiers {
            Modifiers::none()
        }
        fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
            self.input_handler = Some(input_handler);
        }
        fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
            self.input_handler.take()
        }
        fn activate(&self) {}
        fn is_active(&self) -> bool {
            true
        }
        fn set_title(&mut self, _: &str) {}
        fn gpu_backend_mut(&mut self) -> Option<&mut dyn GpuBackend> {
            Some(&mut self.gpu)
        }
        fn as_any_mut(&mut self) -> &mut dyn Any {
            self
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    const DEV_W: u32 = 160;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    const DEV_H: u32 = 64;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    const SCALE: f32 = 2.0;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    impl OffscreenWindow {
        fn open() -> (Window, Arc<TextSystem>) {
            use crate::id::WindowId;

            let gpu = OffscreenGpu::new_offscreen(DEV_W, DEV_H, SCALE).expect("offscreen GPU");
            let platform_window = Self {
                bounds: Bounds::new(
                    Point::default(),
                    size(px(DEV_W as f32 / SCALE), px(DEV_H as f32 / SCALE)),
                ),
                scale_factor: SCALE,
                gpu,
                input_handler: None,
            };
            let text_system = Arc::new(TextSystem::new(Arc::new(NativeTextBackend::new())));
            let window = Window::new(
                AnyWindowHandle::new(WindowId::from(1), TypeId::of::<crate::view::EmptyView>()),
                Box::new(platform_window),
                Arc::clone(&text_system),
                Rc::new(WindowInvalidator::new()),
            );
            (window, text_system)
        }

        fn of(window: &mut Window) -> &mut Self {
            window
                .platform_window
                .as_any_mut()
                .downcast_mut::<Self>()
                .expect("OffscreenWindow")
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn paint_text_and_image(
        window: &mut Window,
        text_system: &TextSystem,
        image: &crate::widgets::RenderImage,
    ) {
        use crate::platform::{TextRun, font};

        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app_guard = app_cell.borrow_mut();
        let app: &mut App = &mut app_guard;

        window.next_frame.clear();

        // 1. Shape and paint white text in the left half (logical x: 4..44, y: 4..24).
        let text = SharedString::from("Hg");
        let run = TextRun {
            len: text.len(),
            font: font("Helvetica"),
            color: crate::geometry::white(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = text_system.shape_line(text, px(16.0), &[run], None);
        shaped
            .paint(point(px(4.0), px(4.0)), px(20.0), window, app)
            .expect("ShapedLine::paint");

        // 2. Paint the image in the right half (logical x: 56..72, y: 8..24).
        window.paint_image(
            Bounds::new(point(px(56.0), px(8.0)), size(px(16.0), px(16.0))),
            Corners::all(px(0.0)),
            image,
            false,
        );

        window.next_frame.scene.finish();
        std::mem::swap(&mut window.rendered_frame, &mut window.next_frame);
        window.present_to_platform();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn live_text_and_render_image_produce_lit_pixels() {
        let (mut window, text_system) = OffscreenWindow::open();
        let red_rgba: Vec<u8> = [255_u8, 0, 0, 255].repeat(16 * 16);
        let red_image = crate::widgets::RenderImage::from_rgba(16, 16, red_rgba)
            .expect("RenderImage::from_rgba");
        paint_text_and_image(&mut window, &text_system, &red_image);
        let bgra = OffscreenWindow::of(&mut window)
            .gpu
            .readback_offscreen_bgra()
            .expect("readback_offscreen_bgra");
        assert_eq!(bgra.len(), (DEV_W * DEV_H * 4) as usize);

        // Inspect text region (device x: 4..96, y: 4..56).
        let mut lit_text_pixels = 0_usize;
        for y in 4..56_u32 {
            for x in 4..96_u32 {
                let idx = ((y * DEV_W + x) * 4) as usize;
                let (b, g, r) = (bgra[idx], bgra[idx + 1], bgra[idx + 2]);
                if r > 20 || g > 20 || b > 20 {
                    lit_text_pixels += 1;
                }
            }
        }
        assert!(
            lit_text_pixels > 0,
            "expected non-zero lit glyph pixels in text region"
        );

        // Inspect RenderImage region (device x: 114..142, y: 18..46).
        let mut red_image_pixels = 0_usize;
        for y in 18..46_u32 {
            for x in 114..142_u32 {
                let idx = ((y * DEV_W + x) * 4) as usize;
                let (b, g, r) = (bgra[idx], bgra[idx + 1], bgra[idx + 2]);
                assert!(
                    r > 200 && g < 30 && b < 30,
                    "expected red pixel at ({x},{y}), got RGBA=({r},{g},{b},{})",
                    bgra[idx + 3]
                );
                red_image_pixels += 1;
            }
        }
        assert!(red_image_pixels > 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_lost_gpu_is_replaced_and_draws_the_same_frame() {
        let (mut window, text_system) = OffscreenWindow::open();
        let image = crate::widgets::RenderImage::from_rgba(1, 1, vec![255, 0, 0, 255])
            .expect("RenderImage::from_rgba");
        let pixels = |window: &mut Window| {
            OffscreenWindow::of(window)
                .gpu
                .readback_offscreen_bgra()
                .expect("readback_offscreen_bgra")
        };
        paint_text_and_image(&mut window, &text_system, &image);
        let before = pixels(&mut window);
        let cached = window.glyph_atlas_mono.tile_count();
        assert!(cached > 0);
        window.dirty = false;

        OffscreenWindow::of(&mut window).gpu.lose_device();
        window.present_to_platform();
        assert!(window.dirty, "the window must draw again");
        assert!(window.render_image_textures.is_empty());

        // The glyphs are back in place: the old scene draws them, without the image.
        window.present_to_platform();
        let restored = pixels(&mut window);
        let text = |pixels: &[u8]| -> Vec<u8> {
            pixels
                .chunks(DEV_W as usize * 4)
                .flat_map(|row| row[..96 * 4].to_vec())
                .collect()
        };
        assert!(text(&restored).iter().any(|byte| *byte > 20));
        assert_eq!(text(&restored), text(&before));

        paint_text_and_image(&mut window, &text_system, &image);
        assert_eq!(window.glyph_atlas_mono.tile_count(), cached);
        assert_eq!(pixels(&mut window), before);
    }

    #[test]
    fn paint_retained_grid_reuses_arc_snapshots_across_unchanged_frames() {
        use crate::platform::{HeadlessPlatform, WindowBounds, WindowOptions};
        use crate::retained::RetainedGrid;
        use crate::scene::{PaintOperation, Primitive};

        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app = app_cell.borrow_mut();
        let win = app
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(320.0), px(200.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| crate::view::EmptyView),
            )
            .expect("open window");

        let mut grid = RetainedGrid::new(4, 8);
        grid.set_row(
            0,
            1,
            &[GridCellInstance {
                col: 0,
                row_slot: 0,
                glyph_rect: [0, 0, 8, 16],
                glyph_offset: [0, 0],
                fg_rgba: [255, 255, 255, 255],
                bg_rgba: [10, 20, 30, 255],
                flags: 1,
                reserved: 0,
            }; 8],
        );

        let extract_surface = |window: &mut Window| -> PaintSurface {
            window.next_frame.clear();
            window.paint_retained_grid(point(px(0.0), px(0.0)), &grid, &[]);
            window
                .next_frame
                .scene
                .paint_operations
                .iter()
                .find_map(|op| match op {
                    PaintOperation::Primitive(Primitive::Surface(s)) => Some(s.clone()),
                    PaintOperation::Primitive(_)
                    | PaintOperation::StartLayer(_)
                    | PaintOperation::EndLayer => None,
                })
                .expect("PaintSurface")
        };

        win.into_any()
            .update(&mut *app, |_, window, _| {
                let s1 = extract_surface(window);
                let s2 = extract_surface(window);
                assert!(Arc::ptr_eq(&s1.row_slots, &s2.row_slots));
                assert!(Arc::ptr_eq(&s1.cells, &s2.cells));
                assert!(Arc::ptr_eq(&s1.slot_generations, &s2.slot_generations));
                assert!(Arc::ptr_eq(&s1.overflow_glyphs, &s2.overflow_glyphs));
                assert!(Arc::ptr_eq(&s1.decorations, &s2.decorations));
                assert!(s1.placements.is_empty());
                assert!(s2.placements.is_empty());
            })
            .expect("update window");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn rasterize_glyph_direct_matches_shaped_line_metrics_and_skips_layout_line() {
        use crate::id::WindowId;
        use crate::platform::macos::CoreTextBackend;
        use crate::platform::{
            HeadlessPlatform, TextRun, font, layout_line_calls_for_test,
            reset_layout_line_calls_for_test,
        };

        struct DummyPlatformWindow(Bounds<Pixels>);
        impl PlatformWindow for DummyPlatformWindow {
            fn bounds(&self) -> Bounds<Pixels> {
                self.0
            }
            fn content_size(&self) -> Size<Pixels> {
                self.0.size
            }
            fn resize(&mut self, sz: Size<Pixels>) {
                self.0.size = sz;
            }
            fn scale_factor(&self) -> f32 {
                2.0
            }
            fn mouse_position(&self) -> Point<Pixels> {
                Point::default()
            }
            fn modifiers(&self) -> Modifiers {
                Modifiers::none()
            }
            fn set_input_handler(&mut self, _: PlatformInputHandler) {}
            fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
                None
            }
            fn activate(&self) {}
            fn is_active(&self) -> bool {
                true
            }
            fn set_title(&mut self, _: &str) {}
            fn as_any_mut(&mut self) -> &mut dyn Any {
                self
            }
        }

        let _app = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let text_system = Arc::new(TextSystem::new(Arc::new(CoreTextBackend::new())));
        let mut window = Window::new(
            AnyWindowHandle::new(WindowId::from(1), TypeId::of::<crate::view::EmptyView>()),
            Box::new(DummyPlatformWindow(Bounds::new(
                Point::default(),
                size(px(300.0), px(120.0)),
            ))),
            Arc::clone(&text_system),
            Rc::new(WindowInvalidator::new()),
        );

        let font_id = text_system.resolve_font(&font("Menlo"));
        let font_size = px(14.0);
        let line_height = px(18.0);
        let gid = text_system
            .backend()
            .glyph_for_char(font_id, 'A')
            .expect("glyph for 'A'");

        reset_layout_line_calls_for_test();
        let direct = window
            .rasterize_glyph_direct(font_id, gid, font_size, line_height, false)
            .expect("direct rasterize");
        assert_eq!(layout_line_calls_for_test(), 0);

        let text = SharedString::from("A");
        let run = TextRun {
            len: 1,
            font: font("Menlo"),
            color: crate::geometry::white(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = text_system.shape_line(text, font_size, &[run], None);
        assert_eq!(layout_line_calls_for_test(), 1);
        let shaped_glyphs = window.rasterize_shaped_line_glyphs(&shaped, line_height);
        assert_eq!(shaped_glyphs.len(), 1);
        assert_eq!(direct.tile, shaped_glyphs[0].tile);
        assert_eq!(direct.device_offset, shaped_glyphs[0].device_offset);
        assert_eq!(direct.polychrome, shaped_glyphs[0].polychrome);
    }

    #[test]
    fn window_options_atlas_page_size_wires_to_window_atlases() {
        use crate::platform::{HeadlessPlatform, WindowOptions};

        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app = app_cell.borrow_mut();

        let default_win = app
            .open_window(WindowOptions::default(), |_, cx| {
                cx.new(|_| crate::view::EmptyView)
            })
            .expect("default window");
        default_win
            .into_any()
            .update(&mut *app, |_, window, _| {
                assert_eq!(window.glyph_atlas_mono.page_size(), 1024);
                assert_eq!(window.glyph_atlas_poly.page_size(), 1024);
            })
            .expect("default update");

        let compact_win = app
            .open_window(
                WindowOptions {
                    atlas_page_size: Some(512),
                    vram_budget_bytes: Some(64 * 1024 * 1024),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| crate::view::EmptyView),
            )
            .expect("compact window");
        compact_win
            .into_any()
            .update(&mut *app, |_, window, _| {
                assert_eq!(window.glyph_atlas_mono.page_size(), 512);
                assert_eq!(window.glyph_atlas_poly.page_size(), 512);
            })
            .expect("compact update");
    }
}
