//! Core declarative UI traits (`Element`, `IntoElement`, `ParentElement`), `AnyElement`,
//! hitboxes, and `Interactivity` / `Stateful<E>` event wiring.

use std::alloc::{self, Layout};
use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Arc;

use crate::app::{AnyDrag, App};
use crate::entity::Entity;
use crate::focus::FocusHandle;
use crate::geometry::{Bounds, ContentMask, Pixels, Point, SharedString, Size, point};
use crate::input::{
    ClickEvent, DispatchPhase, DragMoveEvent, KeyDownEvent, KeyUpEvent, ModifiersChangedEvent,
    MouseButton, MouseClickEvent, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ScrollWheelEvent,
};
use crate::layout::{AvailableSpace, LayoutId};
use crate::style::{Overflow, Style, StyleRefinement};
use crate::view::{AnyView, Render};
use crate::widgets::scroll::ScrollHandle;
use crate::widgets::tooltip::{TooltipBuilder, set_tooltip_on_window};
use crate::window::{
    AnyMouseListener, KeyDownListener, KeyUpListener, ModifiersChangedListener, Window,
};

/// Identifier for an element within its parent's children, used to preserve state across frames.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ElementId {
    /// Static or shared string name.
    Name(SharedString),
    /// Numeric index.
    Integer(usize),
    /// Name paired with an integer key.
    NamedInteger(SharedString, usize),
    /// Scoped child name under a parent [`ElementId`].
    NamedChild(Arc<ElementId>, SharedString),
    /// Scoped child name and integer under a parent [`ElementId`].
    NamedChildInteger(Arc<ElementId>, SharedString, usize),
    /// View entity identifier.
    View(crate::id::EntityId),
    /// Focus node identifier.
    FocusId(crate::id::FocusId),
}

impl ElementId {
    /// Creates a child [`ElementId`] scoped under `self`.
    pub fn named_child(&self, name: impl Into<SharedString>) -> Self {
        Self::NamedChild(Arc::new(self.clone()), name.into())
    }
}

impl From<&'static str> for ElementId {
    fn from(name: &'static str) -> Self {
        Self::Name(SharedString::new_static(name))
    }
}

impl From<String> for ElementId {
    fn from(name: String) -> Self {
        Self::Name(SharedString::new(name))
    }
}

impl From<SharedString> for ElementId {
    fn from(name: SharedString) -> Self {
        Self::Name(name)
    }
}

impl From<usize> for ElementId {
    fn from(idx: usize) -> Self {
        Self::Integer(idx)
    }
}

impl From<(&'static str, usize)> for ElementId {
    fn from((name, idx): (&'static str, usize)) -> Self {
        Self::NamedInteger(SharedString::new_static(name), idx)
    }
}

impl From<(SharedString, usize)> for ElementId {
    fn from((name, idx): (SharedString, usize)) -> Self {
        Self::NamedInteger(name, idx)
    }
}

impl From<(&'static str, u32)> for ElementId {
    fn from((name, idx): (&'static str, u32)) -> Self {
        Self::NamedInteger(SharedString::new_static(name), idx as usize)
    }
}

impl From<(SharedString, u32)> for ElementId {
    fn from((name, idx): (SharedString, u32)) -> Self {
        Self::NamedInteger(name, idx as usize)
    }
}

impl From<(&'static str, u64)> for ElementId {
    fn from((name, idx): (&'static str, u64)) -> Self {
        Self::NamedInteger(SharedString::new_static(name), idx as usize)
    }
}

impl From<(SharedString, u64)> for ElementId {
    fn from((name, idx): (SharedString, u64)) -> Self {
        Self::NamedInteger(name, idx as usize)
    }
}

impl From<crate::id::EntityId> for ElementId {
    fn from(id: crate::id::EntityId) -> Self {
        Self::View(id)
    }
}

impl From<crate::id::FocusId> for ElementId {
    fn from(id: crate::id::FocusId) -> Self {
        Self::FocusId(id)
    }
}

/// Full path of [`ElementId`]s from the window root to a specific element instance.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct GlobalElementId(pub Vec<ElementId>);

/// Element identifier exposed to UI inspector tooling.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct InspectorElementId {
    /// Element path.
    pub path: GlobalElementId,
}

/// Core UI building block participating in layout, prepaint, and paint phases.
pub trait Element: 'static + IntoElement {
    /// State produced in [`Self::request_layout`] and passed into [`Self::prepaint`] / [`Self::paint`].
    type RequestLayoutState: 'static;
    /// State produced in [`Self::prepaint`] and passed into [`Self::paint`].
    type PrepaintState: 'static;

    /// Optional stable identifier used for persistent element state and interactive tracking.
    fn id(&self) -> Option<ElementId>;

    /// Optional source location for debugging/inspection.
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    /// Requests a [`LayoutId`] and builds child layouts.
    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState);

    /// Performs post-layout work (hitbox insertion, scroll clamping, focus/dispatch registration).
    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState;

    /// Emits scene primitives and registers input listeners.
    #[allow(clippy::too_many_arguments)]
    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    );
}

/// Conversion into a concrete [`Element`].
pub trait IntoElement: Sized {
    /// Concrete [`Element`] type.
    type Element: Element;

    /// Converts `self` into [`Self::Element`].
    fn into_element(self) -> Self::Element;

    /// Type-erases `self` into an [`AnyElement`].
    fn into_any_element(self) -> AnyElement {
        AnyElement::new(self.into_element())
    }
}

trait ElementObject {
    fn inner_element_id(&self) -> Option<ElementId>;
    fn request_layout(&mut self, window: &mut Window, cx: &mut App) -> LayoutId;
    fn prepaint(&mut self, window: &mut Window, cx: &mut App);
    fn prepaint_at(&mut self, origin: Point<Pixels>, window: &mut Window, cx: &mut App);
    fn paint(&mut self, window: &mut Window, cx: &mut App);
}

struct Drawable<E: Element> {
    element: E,
    phase: DrawablePhase<E::RequestLayoutState, E::PrepaintState>,
}

enum DrawablePhase<R, P> {
    Initial,
    LayoutRequested {
        global_id: Option<GlobalElementId>,
        inspector_id: Option<InspectorElementId>,
        layout_id: LayoutId,
        state: R,
    },
    Prepainted {
        global_id: Option<GlobalElementId>,
        inspector_id: Option<InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout_state: R,
        prepaint_state: P,
    },
    Painted,
}

impl<E: Element> ElementObject for Drawable<E> {
    fn inner_element_id(&self) -> Option<ElementId> {
        self.element.id()
    }

    fn request_layout(&mut self, window: &mut Window, cx: &mut App) -> LayoutId {
        let local_id = self.element.id();
        let (layout_id, state, global_id, inspector_id) =
            window.with_element_id(local_id, |global_id, window| {
                let inspector_id = global_id
                    .as_ref()
                    .map(|path| InspectorElementId { path: path.clone() });
                let (layout_id, state) = self.element.request_layout(
                    global_id.as_ref(),
                    inspector_id.as_ref(),
                    window,
                    cx,
                );
                (layout_id, state, global_id, inspector_id)
            });

        self.phase = DrawablePhase::LayoutRequested {
            global_id,
            inspector_id,
            layout_id,
            state,
        };
        layout_id
    }

    fn prepaint(&mut self, window: &mut Window, cx: &mut App) {
        let offset = window.element_offset();
        self.prepaint_at(offset, window, cx);
    }

    fn prepaint_at(&mut self, origin: Point<Pixels>, window: &mut Window, cx: &mut App) {
        let prev = std::mem::replace(&mut self.phase, DrawablePhase::Painted);
        let DrawablePhase::LayoutRequested {
            global_id,
            inspector_id,
            layout_id,
            mut state,
        } = prev
        else {
            self.phase = prev;
            return;
        };

        let mut bounds = window.layout_bounds(layout_id);
        bounds.origin += origin;
        let cur_offset = window.element_offset();
        let delta = origin - cur_offset;
        let prepaint_state = window.with_element_offset(delta, |window| {
            self.element.prepaint(
                global_id.as_ref(),
                inspector_id.as_ref(),
                bounds,
                &mut state,
                window,
                cx,
            )
        });
        self.phase = DrawablePhase::Prepainted {
            global_id,
            inspector_id,
            bounds,
            layout_state: state,
            prepaint_state,
        };
    }

    fn paint(&mut self, window: &mut Window, cx: &mut App) {
        let prev = std::mem::replace(&mut self.phase, DrawablePhase::Painted);
        let DrawablePhase::Prepainted {
            global_id,
            inspector_id,
            bounds,
            mut layout_state,
            mut prepaint_state,
        } = prev
        else {
            return;
        };

        self.element.paint(
            global_id.as_ref(),
            inspector_id.as_ref(),
            bounds,
            &mut layout_state,
            &mut prepaint_state,
            window,
            cx,
        );
    }
}

const ELEMENT_ARENA_CHUNK_BYTES: usize = 64 * 1024;
const ELEMENT_ARENA_ALIGN: usize = 16;

struct ArenaChunk {
    start: NonNull<u8>,
    len: usize,
    offset: usize,
}

impl ArenaChunk {
    fn new(len: usize) -> Option<Self> {
        let layout = Layout::from_size_align(len, ELEMENT_ARENA_ALIGN).ok()?;
        // SAFETY: `len > 0` and `ELEMENT_ARENA_ALIGN` is a non-zero power of two.
        let raw = unsafe { alloc::alloc(layout) };
        let start = NonNull::new(raw)?;
        Some(Self {
            start,
            len,
            offset: 0,
        })
    }

    fn allocate(&mut self, layout: Layout) -> Option<NonNull<u8>> {
        if layout.align() > ELEMENT_ARENA_ALIGN || layout.size() > self.len {
            return None;
        }
        let base = self.start.as_ptr() as usize;
        let cur = base.checked_add(self.offset)?;
        let mask = layout.align() - 1;
        let aligned = cur.checked_add(mask)? & !mask;
        let aligned_offset = aligned - base;
        let next_offset = aligned_offset.checked_add(layout.size())?;
        if next_offset <= self.len {
            self.offset = next_offset;
            // SAFETY: `aligned_offset < self.len` (or `size == 0 && aligned_offset <= self.len`)
            // so the returned pointer lies within `[self.start, self.start + self.len]`.
            let ptr = unsafe { self.start.as_ptr().add(aligned_offset) };
            NonNull::new(ptr)
        } else {
            None
        }
    }

    fn reset(&mut self) {
        self.offset = 0;
    }
}

impl Drop for ArenaChunk {
    fn drop(&mut self) {
        if let Ok(layout) = Layout::from_size_align(self.len, ELEMENT_ARENA_ALIGN) {
            // SAFETY: `self.start` was allocated with this exact `layout` in `ArenaChunk::new`.
            unsafe { alloc::dealloc(self.start.as_ptr(), layout) };
        }
    }
}

struct ElementArena {
    chunks: Vec<ArenaChunk>,
    current_chunk: usize,
    live_count: usize,
}

impl ElementArena {
    fn new() -> Self {
        Self {
            chunks: Vec::new(),
            current_chunk: 0,
            live_count: 0,
        }
    }

    fn alloc_raw(&mut self, layout: Layout) -> Option<NonNull<u8>> {
        if layout.size() > ELEMENT_ARENA_CHUNK_BYTES || layout.align() > ELEMENT_ARENA_ALIGN {
            return None;
        }
        if self.chunks.is_empty() {
            let chunk = ArenaChunk::new(ELEMENT_ARENA_CHUNK_BYTES)?;
            self.chunks.push(chunk);
            self.current_chunk = 0;
        }
        if let Some(chunk) = self.chunks.get_mut(self.current_chunk)
            && let Some(ptr) = chunk.allocate(layout)
        {
            self.live_count += 1;
            return Some(ptr);
        }
        self.current_chunk += 1;
        if self.current_chunk >= self.chunks.len() {
            let chunk = ArenaChunk::new(ELEMENT_ARENA_CHUNK_BYTES)?;
            self.chunks.push(chunk);
        }
        let chunk = self.chunks.get_mut(self.current_chunk)?;
        chunk.reset();
        let ptr = chunk.allocate(layout)?;
        self.live_count += 1;
        Some(ptr)
    }

    fn release_one(&mut self) {
        self.live_count = self.live_count.saturating_sub(1);
        if self.live_count == 0 {
            let end = (self.current_chunk + 1).min(self.chunks.len());
            for chunk in &mut self.chunks[..end] {
                chunk.reset();
            }
            self.current_chunk = 0;
        }
    }
}

thread_local! {
    static ELEMENT_ARENA: Rc<RefCell<ElementArena>> = Rc::new(RefCell::new(ElementArena::new()));
}

enum ElementStorage {
    Arena {
        ptr: NonNull<dyn ElementObject>,
        arena: Rc<RefCell<ElementArena>>,
    },
    Heap(Box<dyn ElementObject>),
}

impl ElementStorage {
    #[inline]
    fn as_ref(&self) -> &dyn ElementObject {
        match self {
            // SAFETY: `ptr` points to a live initialized `Drawable<E>` for the lifetime of `self`.
            Self::Arena { ptr, .. } => unsafe { ptr.as_ref() },
            Self::Heap(boxed) => boxed.as_ref(),
        }
    }

    #[inline]
    fn as_mut(&mut self) -> &mut dyn ElementObject {
        match self {
            // SAFETY: `ptr` points to a live initialized `Drawable<E>` and `&mut self` grants unique access.
            Self::Arena { ptr, .. } => unsafe { ptr.as_mut() },
            Self::Heap(boxed) => boxed.as_mut(),
        }
    }
}

impl Drop for ElementStorage {
    fn drop(&mut self) {
        match self {
            Self::Arena { ptr, arena } => {
                // SAFETY: `ptr` was written once in `AnyElement::new` and has not been dropped yet.
                unsafe { std::ptr::drop_in_place(ptr.as_ptr()) };
                arena.borrow_mut().release_one();
            }
            Self::Heap(_) => {}
        }
    }
}

/// Type-erased [`Element`] wrapper used across heterogeneous children and views.
pub struct AnyElement {
    inner: ElementStorage,
}

impl AnyElement {
    /// Wraps any [`Element`] into an [`AnyElement`].
    pub fn new<E: Element>(element: E) -> Self {
        let drawable = Drawable {
            element,
            phase: DrawablePhase::Initial,
        };
        let arena_handle = ELEMENT_ARENA.with(Rc::clone);
        let allocated = {
            let mut arena = arena_handle.borrow_mut();
            arena.alloc_raw(Layout::new::<Drawable<E>>())
        };
        if let Some(raw) = allocated {
            let typed: NonNull<Drawable<E>> = raw.cast();
            // SAFETY: `raw` is non-null, properly aligned, and sized for `Drawable<E>`.
            unsafe { typed.as_ptr().write(drawable) };
            let ptr: NonNull<dyn ElementObject> = typed;
            return Self {
                inner: ElementStorage::Arena {
                    ptr,
                    arena: arena_handle,
                },
            };
        }
        Self {
            inner: ElementStorage::Heap(Box::new(drawable)),
        }
    }

    /// Runs [`Element::request_layout`] for this element, returning its [`LayoutId`].
    pub fn request_layout(&mut self, window: &mut Window, cx: &mut App) -> LayoutId {
        self.inner.as_mut().request_layout(window, cx)
    }

    /// Computes layout treating this element as a standalone layout root within `available_space`.
    pub fn layout_as_root(
        &mut self,
        available_space: Size<AvailableSpace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Size<Pixels> {
        let layout_id = self.inner.as_mut().request_layout(window, cx);
        window.compute_layout(layout_id, available_space, cx);
        window.layout_bounds(layout_id).size
    }

    /// Runs [`Element::prepaint`] using the window's current element offset.
    pub fn prepaint(&mut self, window: &mut Window, cx: &mut App) {
        self.inner.as_mut().prepaint(window, cx);
    }

    /// Runs [`Element::prepaint`] positioned at `origin`.
    pub fn prepaint_at(&mut self, origin: Point<Pixels>, window: &mut Window, cx: &mut App) {
        self.inner.as_mut().prepaint_at(origin, window, cx);
    }

    /// Runs [`Element::prepaint`] as a standalone root at `origin` after computing layout.
    pub fn prepaint_as_root(
        &mut self,
        origin: Point<Pixels>,
        available_space: Size<AvailableSpace>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let _ = self.layout_as_root(available_space, window, cx);
        self.inner.as_mut().prepaint_at(origin, window, cx);
    }

    /// Runs [`Element::paint`].
    pub fn paint(&mut self, window: &mut Window, cx: &mut App) {
        self.inner.as_mut().paint(window, cx);
    }

    /// Performs full layout, prepaint, and paint as a standalone root.
    pub fn draw(
        &mut self,
        origin: Point<Pixels>,
        available_space: Size<AvailableSpace>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.prepaint_as_root(origin, available_space, window, cx);
        self.paint(window, cx);
    }
}

impl Element for AnyElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        self.inner.as_ref().inner_element_id()
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.inner.as_mut().request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.inner.as_mut().prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.inner.as_mut().paint(window, cx);
    }
}

impl IntoElement for AnyElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }

    fn into_any_element(self) -> AnyElement {
        self
    }
}

/// Trait implemented by container elements that accept child elements.
pub trait ParentElement {
    /// Appends an iterator of already type-erased [`AnyElement`]s.
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>);

    /// Appends a single child element.
    fn child(mut self, child: impl IntoElement) -> Self
    where
        Self: Sized,
    {
        self.extend(std::iter::once(child.into_any_element()));
        self
    }

    /// Appends multiple child elements (accepting `Option<E>`, `Vec<E>`, iterators, etc.).
    fn children(mut self, children: impl IntoIterator<Item = impl IntoElement>) -> Self
    where
        Self: Sized,
    {
        self.extend(children.into_iter().map(IntoElement::into_any_element));
        self
    }
}

/// Zero-sized empty element occupying zero layout space and painting nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Empty;

impl Element for Empty {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (window.request_layout(Style::default(), &[]), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

impl IntoElement for Empty {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// Unique identifier for a [`Hitbox`] within a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HitboxId(pub u64);

/// Pointer occlusion policy for a [`Hitbox`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HitboxBehavior {
    /// Allow pointer events to pass through to hitboxes beneath this one.
    #[default]
    Normal,
    /// Block all pointer events (hover, clicks, moves, scroll) from reaching underlying hitboxes.
    BlockMouse,
    /// Block pointer events except scroll wheel events from reaching underlying hitboxes.
    BlockMouseExceptScroll,
}

/// Interactive region recorded during prepaint for hit-testing and occlusion.
#[derive(Clone, Debug, PartialEq)]
pub struct Hitbox {
    /// Unique hitbox identifier.
    pub id: HitboxId,
    /// Window-relative logical bounds.
    pub bounds: Bounds<Pixels>,
    /// Effective clip mask at insertion time.
    pub content_mask: ContentMask<Pixels>,
    /// Occlusion policy.
    pub behavior: HitboxBehavior,
}

impl Hitbox {
    /// Returns `true` if `point` lies inside both `bounds` and `content_mask.bounds`.
    pub fn contains(&self, point: &Point<Pixels>) -> bool {
        self.bounds.contains(point) && self.content_mask.bounds.contains(point)
    }

    /// Returns `true` if this hitbox is currently hovered in `window`.
    pub fn is_hovered(&self, window: &Window) -> bool {
        window.is_hitbox_hovered(self.id)
    }

    /// Returns `true` if scroll wheel events at the current cursor should reach this hitbox.
    pub fn should_handle_scroll(&self, window: &Window) -> bool {
        window.should_hitbox_handle_scroll(self.id)
    }
}

type MouseDownHandler = Rc<dyn Fn(&MouseDownEvent, &mut Window, &mut App)>;
type MouseUpHandler = Rc<dyn Fn(&MouseUpEvent, &mut Window, &mut App)>;
type MouseMoveHandler = Rc<dyn Fn(&MouseMoveEvent, &mut Window, &mut App)>;
type ScrollWheelHandler = Rc<dyn Fn(&ScrollWheelEvent, &mut Window, &mut App)>;
type HoverHandler = Rc<dyn Fn(&bool, &mut Window, &mut App)>;
type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type DragConstructor = Rc<dyn Fn(&Point<Pixels>, &mut Window, &mut App) -> AnyDrag>;
type DragMoveHandler = (
    TypeId,
    Rc<dyn Fn(&MouseMoveEvent, Bounds<Pixels>, &mut Window, &mut App)>,
);
type DropHandler = (TypeId, Rc<dyn Fn(&dyn Any, &mut Window, &mut App)>);
type CanDropPredicate = Rc<dyn Fn(&dyn Any, &mut Window, &mut App) -> bool>;
type KeyDownHandler = Rc<dyn Fn(&KeyDownEvent, &mut Window, &mut App)>;
type KeyUpHandler = Rc<dyn Fn(&KeyUpEvent, &mut Window, &mut App)>;
type ModifiersChangedHandler = Rc<dyn Fn(&ModifiersChangedEvent, &mut Window, &mut App)>;
type FocusCallback = Rc<dyn Fn(&mut Window, &mut App)>;
type DragOverStyleApplier = (
    TypeId,
    Rc<dyn Fn(StyleRefinement, &dyn Any, &mut Window, &mut App) -> StyleRefinement>,
);

#[derive(Default, Clone)]
pub(crate) struct InteractiveElementState {
    pub(crate) prev_hitbox_id: Option<HitboxId>,
    pub(crate) pressed_mouse_down: Option<MouseButton>,
    pub(crate) pending_click: bool,
    pub(crate) implicit_scroll: Option<ScrollHandle>,
}

/// Shared interactivity configuration used by `Div`, `Canvas`, `Image`, and `UniformList`.
pub struct Interactivity {
    /// Optional element identifier.
    pub element_id: Option<ElementId>,
    /// Base style refinement.
    pub base_style: StyleRefinement,
    /// Style applied when hovered.
    pub hover_style: Option<Box<StyleRefinement>>,
    /// Style applied when actively pressed.
    pub active_style: Option<Box<StyleRefinement>>,
    /// Style applied when focused.
    pub focus_style: Option<Box<StyleRefinement>>,
    /// Group name exported when hovered.
    pub group: Option<SharedString>,
    /// Style applied when the named group is hovered.
    pub group_hover_style: Option<(SharedString, Box<StyleRefinement>)>,
    /// Drag-over style appliers keyed by dragged payload [`TypeId`].
    pub drag_over_styles: Vec<DragOverStyleApplier>,
    /// Optional tracked focus handle.
    pub focus_handle: Option<FocusHandle>,
    /// Optional tracked scroll handle.
    pub scroll_handle: Option<ScrollHandle>,
    /// Hitbox occlusion behavior.
    pub hitbox_behavior: HitboxBehavior,
    /// Optional debug bounds selector label.
    pub debug_selector: Option<String>,
    /// Tooltip factory when hovered.
    pub tooltip_builder: Option<TooltipBuilder>,
    mouse_down_listeners: Vec<(Option<MouseButton>, MouseDownHandler)>,
    capture_mouse_down_listeners: Vec<(Option<MouseButton>, MouseDownHandler)>,
    mouse_up_listeners: Vec<(Option<MouseButton>, MouseUpHandler)>,
    mouse_down_out_listeners: Vec<MouseDownHandler>,
    mouse_up_out_listeners: Vec<(Option<MouseButton>, MouseUpHandler)>,
    mouse_move_listeners: Vec<MouseMoveHandler>,
    scroll_wheel_listeners: Vec<ScrollWheelHandler>,
    hover_listeners: Vec<HoverHandler>,
    click_listeners: Vec<ClickHandler>,
    drag_constructor: Option<DragConstructor>,
    drag_move_listeners: Vec<DragMoveHandler>,
    drop_listeners: Vec<DropHandler>,
    can_drop_predicates: Vec<CanDropPredicate>,
    key_down_listeners: Vec<KeyDownHandler>,
    capture_key_down_listeners: Vec<KeyDownHandler>,
    key_up_listeners: Vec<KeyUpHandler>,
    capture_key_up_listeners: Vec<KeyUpHandler>,
    modifiers_changed_listeners: Vec<ModifiersChangedHandler>,
    on_focus_listeners: Vec<FocusCallback>,
    on_blur_listeners: Vec<FocusCallback>,
}

impl Default for Interactivity {
    fn default() -> Self {
        Self::new()
    }
}

impl Interactivity {
    /// Creates an empty [`Interactivity`] configuration.
    pub fn new() -> Self {
        Self {
            element_id: None,
            base_style: StyleRefinement::default(),
            hover_style: None,
            active_style: None,
            focus_style: None,
            group: None,
            group_hover_style: None,
            drag_over_styles: Vec::new(),
            focus_handle: None,
            scroll_handle: None,
            hitbox_behavior: HitboxBehavior::Normal,
            debug_selector: None,
            tooltip_builder: None,
            mouse_down_listeners: Vec::new(),
            capture_mouse_down_listeners: Vec::new(),
            mouse_up_listeners: Vec::new(),
            mouse_down_out_listeners: Vec::new(),
            mouse_up_out_listeners: Vec::new(),
            mouse_move_listeners: Vec::new(),
            scroll_wheel_listeners: Vec::new(),
            hover_listeners: Vec::new(),
            click_listeners: Vec::new(),
            drag_constructor: None,
            drag_move_listeners: Vec::new(),
            drop_listeners: Vec::new(),
            can_drop_predicates: Vec::new(),
            key_down_listeners: Vec::new(),
            capture_key_down_listeners: Vec::new(),
            key_up_listeners: Vec::new(),
            capture_key_up_listeners: Vec::new(),
            modifiers_changed_listeners: Vec::new(),
            on_focus_listeners: Vec::new(),
            on_blur_listeners: Vec::new(),
        }
    }

    /// Resolves the [`Style`] for this element using base, hover, active, focus, and group styles.
    pub fn compute_style(
        &self,
        global_id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> Style {
        use crate::style::Refineable as _;

        let mut refinement = self.base_style.clone();

        let prev_state = global_id.map(|gid| {
            window.with_element_state::<InteractiveElementState, _>(gid, |state, _| {
                let s = state.unwrap_or_default();
                (s.clone(), s)
            })
        });

        let was_hovered = prev_state
            .as_ref()
            .and_then(|s| s.prev_hitbox_id)
            .is_some_and(|hid| window.was_hitbox_hovered_last_frame(hid));
        let is_active = prev_state
            .as_ref()
            .is_some_and(|s| s.pressed_mouse_down.is_some());

        if was_hovered && let Some(hover) = &self.hover_style {
            refinement.refine(hover);
        }
        if is_active && let Some(active) = &self.active_style {
            refinement.refine(active);
        }
        if let Some(fh) = &self.focus_handle
            && fh.is_focused(window)
            && let Some(focus) = &self.focus_style
        {
            refinement.refine(focus);
        }
        if let Some((group_name, group_style)) = &self.group_hover_style
            && window.was_group_hovered_last_frame(group_name)
        {
            refinement.refine(group_style);
        }
        if was_hovered && !self.drag_over_styles.is_empty() {
            let drag_payload = cx.active_drag().map(|d| Arc::clone(&d.value));
            if let Some(payload) = drag_payload {
                for (ty, applier) in &self.drag_over_styles {
                    if (*payload).type_id() == *ty {
                        refinement = applier(refinement, payload.as_ref(), window, cx);
                    }
                }
            }
        }

        let mut style = Style::default();
        style.refine(&refinement);
        style
    }

    /// Requests layout for a leaf or container with `children`.
    pub fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
        build_children: impl FnOnce(Style, &mut Window, &mut App) -> LayoutId,
    ) -> (LayoutId, Style) {
        let style = self.compute_style(global_id, window, cx);
        let layout_id = build_children(style.clone(), window, cx);
        (layout_id, style)
    }

    pub(crate) fn ensure_scroll_handle(
        &mut self,
        global_id: Option<&GlobalElementId>,
        style: &Style,
        window: &mut Window,
    ) {
        if self.scroll_handle.is_none()
            && (style.overflow.x == Overflow::Scroll || style.overflow.y == Overflow::Scroll)
            && let Some(gid) = global_id
        {
            let handle =
                window.with_element_state::<InteractiveElementState, _>(gid, |state, _| {
                    let mut s = state.unwrap_or_default();
                    let handle = s
                        .implicit_scroll
                        .get_or_insert_with(ScrollHandle::new)
                        .clone();
                    (handle, s)
                });
            self.scroll_handle = Some(handle);
        }
    }

    /// Prepaint hook inserting hitboxes, focus nodes, scroll bounds, and debug selectors.
    #[allow(clippy::too_many_arguments)]
    pub fn prepaint<R>(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        content_size: Size<Pixels>,
        style: &Style,
        window: &mut Window,
        cx: &mut App,
        prepaint_children: impl FnOnce(&mut Window, &mut App, Point<Pixels>) -> R,
    ) -> (Option<Hitbox>, R) {
        self.ensure_scroll_handle(global_id, style, window);
        if let Some(selector) = &self.debug_selector {
            window.record_debug_bounds(selector.clone(), bounds);
        }

        let needs_hitbox = self.element_id.is_some()
            || self.hitbox_behavior != HitboxBehavior::Normal
            || style.mouse_cursor.is_some()
            || self.group.is_some()
            || self.tooltip_builder.is_some()
            || self.scroll_handle.is_some()
            || !self.mouse_down_listeners.is_empty()
            || !self.capture_mouse_down_listeners.is_empty()
            || !self.mouse_up_listeners.is_empty()
            || !self.mouse_down_out_listeners.is_empty()
            || !self.mouse_up_out_listeners.is_empty()
            || !self.mouse_move_listeners.is_empty()
            || !self.scroll_wheel_listeners.is_empty()
            || !self.hover_listeners.is_empty()
            || !self.click_listeners.is_empty()
            || self.drag_constructor.is_some()
            || !self.drag_move_listeners.is_empty()
            || !self.drop_listeners.is_empty();

        let hitbox = if needs_hitbox {
            Some(window.insert_hitbox(bounds, self.hitbox_behavior))
        } else {
            None
        };

        if let (Some(gid), Some(hb)) = (global_id, &hitbox) {
            let hb_id = hb.id;
            window.with_element_state::<InteractiveElementState, _>(gid, |state, _| {
                let mut s = state.unwrap_or_default();
                s.prev_hitbox_id = Some(hb_id);
                ((), s)
            });
        }

        if let (Some(group_name), Some(hb)) = (&self.group, &hitbox)
            && hb.is_hovered(window)
        {
            window.mark_group_hovered(group_name.clone());
        }

        if let Some(fh) = &self.focus_handle {
            window.push_focus_node(fh);
        }

        let scroll_offset = if let Some(handle) = &self.scroll_handle {
            handle.attach_invalidator(&window.invalidator);
            handle.set_bounds(bounds);
            let max_x = Pixels((content_size.width.0 - bounds.size.width.0).max(0.0));
            let max_y = Pixels((content_size.height.0 - bounds.size.height.0).max(0.0));
            handle.set_max_offset(Size::new(max_x, max_y));
            handle.offset()
        } else {
            point(Pixels::ZERO, Pixels::ZERO)
        };

        let child_result = prepaint_children(window, cx, scroll_offset);

        if self.focus_handle.is_some() {
            window.pop_focus_node();
        }

        (hitbox, child_result)
    }

    /// Paint hook registering mouse, key, focus, scroll, drag, and tooltip handlers around `paint_inner`.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        style: &Style,
        hitbox: Option<&Hitbox>,
        window: &mut Window,
        cx: &mut App,
        paint_inner: impl FnOnce(&mut Window, &mut App),
    ) {
        if let Some(hb) = hitbox {
            if let Some(cursor) = style.mouse_cursor
                && hb.is_hovered(window)
            {
                window.set_cursor_style(cursor);
            }

            if let Some(builder) = &self.tooltip_builder
                && hb.is_hovered(window)
            {
                set_tooltip_on_window(bounds, builder.clone(), window, cx);
            }

            self.register_pointer_handlers(global_id, hb, bounds, style, window);
        }

        self.register_key_and_focus_handlers(window);

        if let Some(fh) = &self.focus_handle {
            window.push_focus_node(fh);
        }
        let scroll_offset = self
            .scroll_handle
            .as_ref()
            .map_or(point(Pixels::ZERO, Pixels::ZERO), ScrollHandle::offset);
        let has_scroll = scroll_offset != point(Pixels::ZERO, Pixels::ZERO);

        style.paint(bounds, window, cx, |window, cx| {
            if has_scroll {
                window.with_element_offset(scroll_offset, |window| paint_inner(window, cx));
            } else {
                paint_inner(window, cx);
            }
        });

        if self.focus_handle.is_some() {
            window.pop_focus_node();
        }
    }

    fn register_pointer_handlers(
        &self,
        global_id: Option<&GlobalElementId>,
        hitbox: &Hitbox,
        bounds: Bounds<Pixels>,
        style: &Style,
        window: &mut Window,
    ) {
        let hitbox_clone = hitbox.clone();

        for (button_filter, handler) in &self.capture_mouse_down_listeners {
            let hb = hitbox_clone.clone();
            let filter = *button_filter;
            let handler = Rc::clone(handler);
            window.register_mouse_listener(
                hb.id,
                AnyMouseListener::Down(Rc::new(RefCell::new(
                    move |ev: &MouseDownEvent,
                          phase: DispatchPhase,
                          window: &mut Window,
                          cx: &mut App| {
                        if phase == DispatchPhase::Capture
                            && filter.is_none_or(|b| b == ev.button)
                            && hb.contains(&ev.position)
                        {
                            handler(ev, window, cx);
                        }
                    },
                ))),
            );
        }

        for (button_filter, handler) in &self.mouse_down_listeners {
            let hb = hitbox_clone.clone();
            let filter = *button_filter;
            let handler = Rc::clone(handler);
            window.register_mouse_listener(
                hb.id,
                AnyMouseListener::Down(Rc::new(RefCell::new(
                    move |ev: &MouseDownEvent,
                          phase: DispatchPhase,
                          window: &mut Window,
                          cx: &mut App| {
                        if phase == DispatchPhase::Bubble
                            && filter.is_none_or(|b| b == ev.button)
                            && hb.contains(&ev.position)
                        {
                            handler(ev, window, cx);
                        }
                    },
                ))),
            );
        }

        for (button_filter, handler) in &self.mouse_up_listeners {
            let hb = hitbox_clone.clone();
            let filter = *button_filter;
            let handler = Rc::clone(handler);
            window.register_mouse_listener(
                hb.id,
                AnyMouseListener::Up(Rc::new(RefCell::new(
                    move |ev: &MouseUpEvent,
                          phase: DispatchPhase,
                          window: &mut Window,
                          cx: &mut App| {
                        if phase == DispatchPhase::Bubble
                            && filter.is_none_or(|b| b == ev.button)
                            && hb.contains(&ev.position)
                        {
                            handler(ev, window, cx);
                        }
                    },
                ))),
            );
        }

        for handler in &self.mouse_down_out_listeners {
            let hb = hitbox_clone.clone();
            let handler = Rc::clone(handler);
            window.register_mouse_listener(
                hb.id,
                AnyMouseListener::DownOut(Rc::new(RefCell::new(
                    move |ev: &MouseDownEvent,
                          phase: DispatchPhase,
                          window: &mut Window,
                          cx: &mut App| {
                        if phase == DispatchPhase::Capture && !hb.contains(&ev.position) {
                            handler(ev, window, cx);
                        }
                    },
                ))),
            );
        }

        for (button_filter, handler) in &self.mouse_up_out_listeners {
            let hb = hitbox_clone.clone();
            let filter = *button_filter;
            let handler = Rc::clone(handler);
            window.register_mouse_listener(
                hb.id,
                AnyMouseListener::UpOut(Rc::new(RefCell::new(
                    move |ev: &MouseUpEvent,
                          phase: DispatchPhase,
                          window: &mut Window,
                          cx: &mut App| {
                        if phase == DispatchPhase::Capture
                            && filter.is_none_or(|b| b == ev.button)
                            && !hb.contains(&ev.position)
                        {
                            handler(ev, window, cx);
                        }
                    },
                ))),
            );
        }

        for handler in &self.mouse_move_listeners {
            let hb = hitbox_clone.clone();
            let handler = Rc::clone(handler);
            window.register_mouse_listener(
                hb.id,
                AnyMouseListener::Move(Rc::new(RefCell::new(
                    move |ev: &MouseMoveEvent,
                          phase: DispatchPhase,
                          window: &mut Window,
                          cx: &mut App| {
                        if phase == DispatchPhase::Bubble && hb.contains(&ev.position) {
                            handler(ev, window, cx);
                        }
                    },
                ))),
            );
        }

        for handler in &self.scroll_wheel_listeners {
            let hb = hitbox_clone.clone();
            let handler = Rc::clone(handler);
            window.register_mouse_listener(
                hb.id,
                AnyMouseListener::Scroll(Rc::new(RefCell::new(
                    move |ev: &ScrollWheelEvent,
                          phase: DispatchPhase,
                          window: &mut Window,
                          cx: &mut App| {
                        if phase == DispatchPhase::Bubble && hb.contains(&ev.position) {
                            handler(ev, window, cx);
                        }
                    },
                ))),
            );
        }

        if let Some(scroll_handle) = &self.scroll_handle
            && (style.overflow.x == Overflow::Scroll
                || style.overflow.y == Overflow::Scroll
                || style.overflow.x == Overflow::Hidden
                || style.overflow.y == Overflow::Hidden)
        {
            let hb = hitbox_clone.clone();
            let handle = scroll_handle.clone();
            let allow_x = style.overflow.x == Overflow::Scroll;
            let allow_y = style.overflow.y == Overflow::Scroll;
            window.register_mouse_listener(
                hb.id,
                AnyMouseListener::Scroll(Rc::new(RefCell::new(
                    move |ev: &ScrollWheelEvent,
                          phase: DispatchPhase,
                          window: &mut Window,
                          cx: &mut App| {
                        if phase == DispatchPhase::Bubble
                            && (allow_x || allow_y)
                            && hb.contains(&ev.position)
                            && hb.should_handle_scroll(window)
                        {
                            let line_height = window.rem_size() * 1.25;
                            let delta = ev.delta.pixel_delta(line_height);
                            let cur = handle.offset();
                            let next = point(
                                if allow_x { cur.x + delta.x } else { cur.x },
                                if allow_y { cur.y + delta.y } else { cur.y },
                            );
                            if next != cur {
                                handle.set_offset(next);
                                window.refresh();
                                cx.stop_propagation();
                            }
                        }
                    },
                ))),
            );
        }

        for handler in &self.hover_listeners {
            let handler = Rc::clone(handler);
            window.register_hover_listener(
                hitbox_clone.id,
                Rc::new(RefCell::new(
                    move |hovered: bool, window: &mut Window, cx: &mut App| {
                        handler(&hovered, window, cx);
                    },
                )),
            );
        }

        if self.hover_style.is_some() || self.group.is_some() || self.tooltip_builder.is_some() {
            window.register_hover_listener(
                hitbox_clone.id,
                Rc::new(RefCell::new(
                    move |_hovered: bool, window: &mut Window, _cx: &mut App| {
                        window.refresh();
                    },
                )),
            );
        }

        if !self.click_listeners.is_empty() || self.active_style.is_some() {
            let hb_down = hitbox_clone.clone();
            let gid_down = global_id.cloned();
            window.register_mouse_listener(
                hb_down.id,
                AnyMouseListener::Down(Rc::new(RefCell::new(
                    move |ev: &MouseDownEvent,
                          phase: DispatchPhase,
                          window: &mut Window,
                          _cx: &mut App| {
                        if phase == DispatchPhase::Bubble
                            && ev.button == MouseButton::Left
                            && hb_down.contains(&ev.position)
                            && let Some(gid) = &gid_down
                        {
                            window.with_element_state::<InteractiveElementState, _>(
                                gid,
                                |state, _| {
                                    let mut s = state.unwrap_or_default();
                                    s.pressed_mouse_down = Some(ev.button);
                                    s.pending_click = true;
                                    ((), s)
                                },
                            );
                            window.refresh();
                        }
                    },
                ))),
            );

            let hb_up = hitbox_clone.clone();
            let gid_up = global_id.cloned();
            let click_listeners = self.click_listeners.clone();
            window.register_mouse_listener(
                hb_up.id,
                AnyMouseListener::Up(Rc::new(RefCell::new(
                    move |ev: &MouseUpEvent,
                          phase: DispatchPhase,
                          window: &mut Window,
                          cx: &mut App| {
                        if phase == DispatchPhase::Bubble && ev.button == MouseButton::Left {
                            let was_pending = if let Some(gid) = &gid_up {
                                window.with_element_state::<InteractiveElementState, _>(
                                    gid,
                                    |state, _| {
                                        let mut s = state.unwrap_or_default();
                                        let pending = s.pending_click;
                                        s.pressed_mouse_down = None;
                                        s.pending_click = false;
                                        (pending, s)
                                    },
                                )
                            } else {
                                true
                            };
                            if was_pending && hb_up.contains(&ev.position) {
                                let click = ClickEvent::Mouse(MouseClickEvent {
                                    button: ev.button,
                                    position: ev.position,
                                    modifiers: ev.modifiers,
                                    click_count: ev.click_count,
                                    first_mouse: false,
                                });
                                for listener in &click_listeners {
                                    listener(&click, window, cx);
                                }
                            }
                            window.refresh();
                        }
                    },
                ))),
            );

            if let Some(gid_up_out) = global_id.cloned() {
                let hb_up_out = hitbox_clone.clone();
                window.register_mouse_listener(
                    hb_up_out.id,
                    AnyMouseListener::UpOut(Rc::new(RefCell::new(
                        move |ev: &MouseUpEvent,
                              phase: DispatchPhase,
                              window: &mut Window,
                              _cx: &mut App| {
                            if phase == DispatchPhase::Capture
                                && ev.button == MouseButton::Left
                                && !hb_up_out.contains(&ev.position)
                            {
                                window.with_element_state::<InteractiveElementState, _>(
                                    &gid_up_out,
                                    |state, _| {
                                        let mut s = state.unwrap_or_default();
                                        s.pressed_mouse_down = None;
                                        s.pending_click = false;
                                        ((), s)
                                    },
                                );
                                window.refresh();
                            }
                        },
                    ))),
                );
            }
        }

        if let Some(constructor) = &self.drag_constructor {
            let hb = hitbox_clone.clone();
            let ctor = Rc::clone(constructor);
            window.register_mouse_listener(
                hb.id,
                AnyMouseListener::Down(Rc::new(RefCell::new(
                    move |ev: &MouseDownEvent,
                          phase: DispatchPhase,
                          window: &mut Window,
                          _cx: &mut App| {
                        if phase == DispatchPhase::Bubble
                            && ev.button == MouseButton::Left
                            && hb.contains(&ev.position)
                        {
                            window.set_pending_drag(ev.position, Rc::clone(&ctor));
                        }
                    },
                ))),
            );
        }

        for (ty, listener) in &self.drag_move_listeners {
            let hb = hitbox_clone.clone();
            let ty = *ty;
            let listener = Rc::clone(listener);
            let can_drop = self.can_drop_predicates.clone();
            window.register_mouse_listener(
                hb.id,
                AnyMouseListener::Move(Rc::new(RefCell::new(
                    move |ev: &MouseMoveEvent,
                          phase: DispatchPhase,
                          window: &mut Window,
                          cx: &mut App| {
                        if phase == DispatchPhase::Bubble
                            && hb.contains(&ev.position)
                            && let Some(payload) = cx
                                .active_drag()
                                .filter(|drag| (*drag.value).type_id() == ty)
                                .map(|drag| Arc::clone(&drag.value))
                            && can_drop
                                .iter()
                                .all(|pred| pred(payload.as_ref(), window, cx))
                        {
                            listener(ev, bounds, window, cx);
                        }
                    },
                ))),
            );
        }

        for (ty, listener) in &self.drop_listeners {
            let hb = hitbox_clone.clone();
            let ty = *ty;
            let listener = Rc::clone(listener);
            let can_drop = self.can_drop_predicates.clone();
            window.register_mouse_listener(
                hb.id,
                AnyMouseListener::Drop(Rc::new(RefCell::new(
                    move |ev: &MouseUpEvent,
                          phase: DispatchPhase,
                          window: &mut Window,
                          cx: &mut App| {
                        if phase == DispatchPhase::Bubble && hb.contains(&ev.position) {
                            let matched = cx
                                .active_drag()
                                .filter(|drag| (*drag.value).type_id() == ty)
                                .map(|drag| Arc::clone(&drag.value));
                            if let Some(payload) = matched
                                && can_drop
                                    .iter()
                                    .all(|pred| pred(payload.as_ref(), window, cx))
                            {
                                listener(payload.as_ref(), window, cx);
                                cx.stop_active_drag();
                            }
                        }
                    },
                ))),
            );
        }
    }

    fn register_key_and_focus_handlers(&self, window: &mut Window) {
        let focus_id = self.focus_handle.as_ref().map(FocusHandle::focus_id);
        for handler in &self.capture_key_down_listeners {
            let h = Rc::clone(handler);
            let listener: KeyDownListener = Rc::new(RefCell::new(
                move |ev: &KeyDownEvent,
                      phase: DispatchPhase,
                      window: &mut Window,
                      cx: &mut App| {
                    if phase == DispatchPhase::Capture {
                        h(ev, window, cx);
                    }
                },
            ));
            window.register_key_down_listener(focus_id, listener);
        }
        for handler in &self.key_down_listeners {
            let h = Rc::clone(handler);
            let listener: KeyDownListener = Rc::new(RefCell::new(
                move |ev: &KeyDownEvent,
                      phase: DispatchPhase,
                      window: &mut Window,
                      cx: &mut App| {
                    if phase == DispatchPhase::Bubble {
                        h(ev, window, cx);
                    }
                },
            ));
            window.register_key_down_listener(focus_id, listener);
        }
        for handler in &self.capture_key_up_listeners {
            let h = Rc::clone(handler);
            let listener: KeyUpListener = Rc::new(RefCell::new(
                move |ev: &KeyUpEvent, phase: DispatchPhase, window: &mut Window, cx: &mut App| {
                    if phase == DispatchPhase::Capture {
                        h(ev, window, cx);
                    }
                },
            ));
            window.register_key_up_listener(focus_id, listener);
        }
        for handler in &self.key_up_listeners {
            let h = Rc::clone(handler);
            let listener: KeyUpListener = Rc::new(RefCell::new(
                move |ev: &KeyUpEvent, phase: DispatchPhase, window: &mut Window, cx: &mut App| {
                    if phase == DispatchPhase::Bubble {
                        h(ev, window, cx);
                    }
                },
            ));
            window.register_key_up_listener(focus_id, listener);
        }
        for handler in &self.modifiers_changed_listeners {
            let h = Rc::clone(handler);
            let listener: ModifiersChangedListener = Rc::new(RefCell::new(
                move |ev: &ModifiersChangedEvent,
                      _phase: DispatchPhase,
                      window: &mut Window,
                      cx: &mut App| {
                    h(ev, window, cx);
                },
            ));
            window.register_modifiers_changed_listener(focus_id, listener);
        }
        if let Some(fh) = &self.focus_handle {
            for cb in &self.on_focus_listeners {
                let cb = Rc::clone(cb);
                window.register_frame_focus_listener(
                    fh.focus_id(),
                    true,
                    Rc::new(RefCell::new(move |window: &mut Window, cx: &mut App| {
                        cb(window, cx);
                    })),
                );
            }
            for cb in &self.on_blur_listeners {
                let cb = Rc::clone(cb);
                window.register_frame_focus_listener(
                    fh.focus_id(),
                    false,
                    Rc::new(RefCell::new(move |window: &mut Window, cx: &mut App| {
                        cb(window, cx);
                    })),
                );
            }
        }
    }
}

/// Wrapper produced by [`InteractiveElement::id`] enabling stateful interactions such as `on_click`.
pub struct Stateful<E> {
    pub(crate) element: E,
}

impl<E: crate::style::Styled> crate::style::Styled for Stateful<E> {
    fn style(&mut self) -> &mut StyleRefinement {
        self.element.style()
    }
}

impl<E: ParentElement> ParentElement for Stateful<E> {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.element.extend(elements);
    }
}

impl<E: Element> Element for Stateful<E> {
    type RequestLayoutState = E::RequestLayoutState;
    type PrepaintState = E::PrepaintState;

    fn id(&self) -> Option<ElementId> {
        self.element.id()
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        self.element.source_location()
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.element.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.element
            .prepaint(id, inspector_id, bounds, request_layout, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.element.paint(
            id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        );
    }
}

impl<E: Element> IntoElement for Stateful<E> {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// Trait implemented by elements supporting stateless and focus-based interactions.
pub trait InteractiveElement: Sized {
    /// Returns mutable access to this element's [`Interactivity`] state.
    fn interactivity(&mut self) -> &mut Interactivity;

    /// Assigns a stable [`ElementId`], promoting this element to [`Stateful<Self>`].
    fn id(mut self, id: impl Into<ElementId>) -> Stateful<Self> {
        self.interactivity().element_id = Some(id.into());
        Stateful { element: self }
    }

    /// Assigns a group name broadcast while hovered.
    fn group(mut self, group: impl Into<SharedString>) -> Self {
        self.interactivity().group = Some(group.into());
        self
    }

    /// Styles this element when the named group is hovered.
    fn group_hover(
        mut self,
        group: impl Into<SharedString>,
        f: impl FnOnce(StyleRefinement) -> StyleRefinement,
    ) -> Self {
        let style = f(StyleRefinement::default());
        self.interactivity().group_hover_style = Some((group.into(), Box::new(style)));
        self
    }

    /// Styles this element when focused.
    fn focus(mut self, f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Self {
        let style = f(StyleRefinement::default());
        self.interactivity().focus_style = Some(Box::new(style));
        self
    }

    /// Styles this element when hovered (requires `id` or stateful promotion for persistent tracking).
    fn hover(mut self, f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Self {
        let style = f(StyleRefinement::default());
        self.interactivity().hover_style = Some(Box::new(style));
        self
    }

    /// Associates a [`FocusHandle`] with this element for focus tree, tab stops, and key events.
    fn track_focus(mut self, focus_handle: &FocusHandle) -> Self {
        self.interactivity().focus_handle = Some(focus_handle.clone());
        self
    }

    /// Blocks underlying elements from receiving mouse events inside this hitbox.
    fn occlude(mut self) -> Self {
        self.interactivity().hitbox_behavior = HitboxBehavior::BlockMouse;
        self
    }

    /// Blocks underlying mouse events except scroll wheel events.
    fn block_mouse_except_scroll(mut self) -> Self {
        self.interactivity().hitbox_behavior = HitboxBehavior::BlockMouseExceptScroll;
        self
    }

    /// Registers a mouse-down handler for `button`.
    fn on_mouse_down(
        mut self,
        button: MouseButton,
        listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity()
            .mouse_down_listeners
            .push((Some(button), Rc::new(listener)));
        self
    }

    /// Registers a mouse-down handler for any mouse button.
    fn on_any_mouse_down(
        mut self,
        listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity()
            .mouse_down_listeners
            .push((None, Rc::new(listener)));
        self
    }

    /// Registers a capture-phase mouse-down handler for `button`.
    fn capture_mouse_down(
        mut self,
        button: MouseButton,
        listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity()
            .capture_mouse_down_listeners
            .push((Some(button), Rc::new(listener)));
        self
    }

    /// Registers a capture-phase mouse-down handler for any mouse button.
    fn capture_any_mouse_down(
        mut self,
        listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity()
            .capture_mouse_down_listeners
            .push((None, Rc::new(listener)));
        self
    }

    /// Registers a mouse-up handler for `button`.
    fn on_mouse_up(
        mut self,
        button: MouseButton,
        listener: impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity()
            .mouse_up_listeners
            .push((Some(button), Rc::new(listener)));
        self
    }

    /// Registers a mouse-up handler for any mouse button.
    fn on_any_mouse_up(
        mut self,
        listener: impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity()
            .mouse_up_listeners
            .push((None, Rc::new(listener)));
        self
    }

    /// Registers a mouse-down handler triggered when clicking outside this hitbox.
    fn on_mouse_down_out(
        mut self,
        listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity()
            .mouse_down_out_listeners
            .push(Rc::new(listener));
        self
    }

    /// Registers a mouse-up handler triggered when releasing `button` outside this hitbox.
    fn on_mouse_up_out(
        mut self,
        button: MouseButton,
        listener: impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity()
            .mouse_up_out_listeners
            .push((Some(button), Rc::new(listener)));
        self
    }

    /// Registers a mouse-move handler within this hitbox.
    fn on_mouse_move(
        mut self,
        listener: impl Fn(&MouseMoveEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity()
            .mouse_move_listeners
            .push(Rc::new(listener));
        self
    }

    /// Registers a scroll-wheel handler within this hitbox.
    fn on_scroll_wheel(
        mut self,
        listener: impl Fn(&ScrollWheelEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity()
            .scroll_wheel_listeners
            .push(Rc::new(listener));
        self
    }

    /// Registers a drag-move handler for active drags of type `T`.
    fn on_drag_move<T: 'static>(
        mut self,
        listener: impl Fn(&DragMoveEvent<T>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().drag_move_listeners.push((
            TypeId::of::<T>(),
            Rc::new(move |ev, bounds, window, cx| {
                let Some(drag) = cx.active_drag() else {
                    return;
                };
                let drag_event =
                    DragMoveEvent::<T>::new(ev.clone(), bounds, Arc::clone(&drag.value));
                listener(&drag_event, window, cx);
            }),
        ));
        self
    }

    /// Registers a drop-acceptance predicate checked before drag-move and drop handlers fire.
    fn can_drop(
        mut self,
        predicate: impl Fn(&dyn Any, &mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        self.interactivity()
            .can_drop_predicates
            .push(Rc::new(predicate));
        self
    }

    /// Registers a drop handler for active drags of type `T`.
    fn on_drop<T: 'static>(
        mut self,
        listener: impl Fn(&T, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().drop_listeners.push((
            TypeId::of::<T>(),
            Rc::new(move |any, window, cx| {
                if let Some(payload) = any.downcast_ref::<T>() {
                    listener(payload, window, cx);
                }
            }),
        ));
        self
    }

    /// Styles this element when an active drag of type `T` hovers over it.
    fn drag_over<T: 'static>(
        mut self,
        f: impl Fn(StyleRefinement, &T, &mut Window, &mut App) -> StyleRefinement + 'static,
    ) -> Self {
        self.interactivity().drag_over_styles.push((
            TypeId::of::<T>(),
            Rc::new(move |style, any, window, cx| {
                if let Some(payload) = any.downcast_ref::<T>() {
                    f(style, payload, window, cx)
                } else {
                    style
                }
            }),
        ));
        self
    }

    /// Registers a capture-phase key-down handler when this element (or its focus handle) is in the focus path.
    fn capture_key_down(
        mut self,
        listener: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity()
            .capture_key_down_listeners
            .push(Rc::new(listener));
        self
    }

    /// Registers a key-down handler when this element (or its focus handle) is in the focus path.
    fn on_key_down(
        mut self,
        listener: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity()
            .key_down_listeners
            .push(Rc::new(listener));
        self
    }

    /// Registers a capture-phase key-up handler when this element (or its focus handle) is in the focus path.
    fn capture_key_up(
        mut self,
        listener: impl Fn(&KeyUpEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity()
            .capture_key_up_listeners
            .push(Rc::new(listener));
        self
    }

    /// Registers a key-up handler when this element (or its focus handle) is in the focus path.
    fn on_key_up(
        mut self,
        listener: impl Fn(&KeyUpEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity()
            .key_up_listeners
            .push(Rc::new(listener));
        self
    }

    /// Registers a modifier-key change handler.
    fn on_modifiers_changed(
        mut self,
        listener: impl Fn(&ModifiersChangedEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity()
            .modifiers_changed_listeners
            .push(Rc::new(listener));
        self
    }

    /// Registers a callback fired when this element's tracked focus handle gains focus.
    fn on_focus(mut self, listener: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.interactivity()
            .on_focus_listeners
            .push(Rc::new(listener));
        self
    }

    /// Registers a callback fired when this element's tracked focus handle loses focus.
    fn on_blur(mut self, listener: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.interactivity()
            .on_blur_listeners
            .push(Rc::new(listener));
        self
    }

    /// Records bounds under `selector()` for [`Window::debug_bounds`].
    fn debug_selector(mut self, selector: impl FnOnce() -> String) -> Self {
        self.interactivity().debug_selector = Some(selector());
        self
    }
}

/// Extension trait for elements with an [`ElementId`] supporting stateful interactions.
pub trait StatefulInteractiveElement: InteractiveElement {
    /// Applies `f` to style when the element is actively pressed.
    fn active(mut self, f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Self {
        let style = f(StyleRefinement::default());
        self.interactivity().active_style = Some(Box::new(style));
        self
    }

    /// Registers a hover-transition callback (`true` on enter, `false` on leave).
    fn on_hover(mut self, listener: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.interactivity().hover_listeners.push(Rc::new(listener));
        self
    }

    /// Registers a click handler triggered on primary press-and-release inside the hitbox.
    fn on_click(mut self, listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.interactivity().click_listeners.push(Rc::new(listener));
        self
    }

    /// Starts a drag-and-drop operation with payload `value` and preview view from `constructor`.
    fn on_drag<T, W>(
        mut self,
        value: T,
        constructor: impl Fn(&T, &Point<Pixels>, &mut Window, &mut App) -> Entity<W> + 'static,
    ) -> Self
    where
        T: 'static,
        W: Render,
    {
        let value = Arc::new(value);
        self.interactivity().drag_constructor = Some(Rc::new(move |offset, window, cx| {
            let preview = constructor(&value, offset, window, cx);
            AnyDrag {
                value: Arc::clone(&value) as Arc<dyn Any>,
                view: preview.into(),
                cursor_offset: *offset,
                cursor_style: None,
            }
        }));
        self
    }

    /// Binds a [`ScrollHandle`] to track bounds, max offset, and wheel scrolling.
    fn track_scroll(mut self, scroll_handle: &ScrollHandle) -> Self {
        self.interactivity().scroll_handle = Some(scroll_handle.clone());
        self
    }

    /// Registers a tooltip view factory shown when hovering this element.
    fn tooltip(
        mut self,
        build_tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
    ) -> Self {
        self.interactivity().tooltip_builder = Some(TooltipBuilder {
            build: Rc::new(build_tooltip),
            hoverable: false,
        });
        self
    }

    /// Registers a hoverable tooltip view factory shown when hovering this element.
    fn hoverable_tooltip(
        mut self,
        build_tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
    ) -> Self {
        self.interactivity().tooltip_builder = Some(TooltipBuilder {
            build: Rc::new(build_tooltip),
            hoverable: true,
        });
        self
    }
}

impl<E: InteractiveElement> InteractiveElement for Stateful<E> {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.element.interactivity()
    }
}

impl<E: InteractiveElement> StatefulInteractiveElement for Stateful<E> {}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use super::*;
    use crate::app::{App, AppContext as _, Context};
    use crate::geometry::{point, px, rgb, size};
    use crate::input::{
        Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
    };
    use crate::platform::{HeadlessPlatform, WindowBounds, WindowOptions};
    use crate::style::Styled as _;
    use crate::view::Render;
    use crate::widgets::div;

    #[derive(Clone, Debug, PartialEq)]
    struct DragPayload(usize);

    #[test]
    fn interactivity_hover_active_drag_drop_and_can_drop() {
        let clicked = Rc::new(Cell::new(0_usize));
        let hovered_events = Rc::new(RefCell::new(Vec::new()));
        let dropped_val = Rc::new(Cell::new(None));

        struct DragProbe {
            clicked: Rc<Cell<usize>>,
            hovered_events: Rc<RefCell<Vec<bool>>>,
            dropped_val: Rc<Cell<Option<usize>>>,
        }

        impl Render for DragProbe {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let c = Rc::clone(&self.clicked);
                let h = Rc::clone(&self.hovered_events);
                let d = Rc::clone(&self.dropped_val);
                div()
                    .size_full()
                    .flex()
                    .flex_row()
                    .child(
                        div()
                            .id("drag-src")
                            .w(px(100.0))
                            .h(px(100.0))
                            .bg(rgb(0x111111))
                            .hover(|s| s.bg(rgb(0x222222)))
                            .active(|s| s.bg(rgb(0x333333)))
                            .on_hover(move |val, _, _| h.borrow_mut().push(*val))
                            .on_click(move |_, _, _| c.set(c.get() + 1))
                            .on_drag(DragPayload(7), |_, _, _, cx| {
                                cx.new(|_| crate::view::EmptyView)
                            }),
                    )
                    .child(
                        div()
                            .id("drop-dst")
                            .w(px(100.0))
                            .h(px(100.0))
                            .can_drop(|any, _, _| {
                                any.downcast_ref::<DragPayload>().is_some_and(|p| p.0 == 7)
                            })
                            .on_drop::<DragPayload>(move |payload, _, _| {
                                d.set(Some(payload.0));
                            }),
                    )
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
                        size(px(300.0), px(100.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| {
                    cx.new(|_| DragProbe {
                        clicked: Rc::clone(&clicked),
                        hovered_events: Rc::clone(&hovered_events),
                        dropped_val: Rc::clone(&dropped_val),
                    })
                },
            )
            .expect("open");

        win.into_any()
            .update(app, |_, window, cx| {
                window.draw(cx);
                // Move outside first since initial mouse_position is (0, 0) inside drag-src.
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(px(250.0), px(50.0)),
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
                hovered_events.borrow_mut().clear();

                // Click sequence on drag-src
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(px(20.0), px(20.0)),
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
                assert_eq!(*hovered_events.borrow(), vec![true]);

                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position: point(px(20.0), px(20.0)),
                        modifiers: Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position: point(px(20.0), px(20.0)),
                        modifiers: Modifiers::default(),
                        click_count: 1,
                    }),
                    cx,
                );
                assert_eq!(clicked.get(), 1);

                // Drag from drag-src -> drop-dst
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position: point(px(20.0), px(20.0)),
                        modifiers: Modifiers::default(),
                        click_count: 1,
                        first_mouse: false,
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(px(150.0), px(20.0)),
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
                assert!(cx.has_active_drag());
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position: point(px(150.0), px(20.0)),
                        modifiers: Modifiers::default(),
                        click_count: 1,
                    }),
                    cx,
                );
                assert_eq!(dropped_val.get(), Some(7));
                assert!(!cx.has_active_drag());
            })
            .expect("update window");
    }
}
