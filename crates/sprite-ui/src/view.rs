//! Declarative view traits (`Render`, `RenderOnce`), `Component`, `AnyView`, `AnyWeakView`,
//! and context-keyed `AnyView::cached` layout/prepaint/paint memoization.

use std::any::TypeId;
use std::fmt;
use std::rc::Rc;

use rustc_hash::FxHashSet;

use crate::app::{App, Context};
use crate::element::{
    AnyElement, Element, ElementId, Empty, GlobalElementId, InspectorElementId, IntoElement,
};
use crate::entity::{AnyEntity, AnyWeakEntity, Entity, WeakEntity};
use crate::geometry::{Bounds, ContentMask, Pixels};
use crate::id::EntityId;
use crate::layout::LayoutId;
use crate::scene::PaintRecording;
use crate::style::{Refineable as _, Style, StyleRefinement, TextStyle};
use crate::window::{PrepaintRange, Window};

/// Trait implemented by stateful entity views rendered into a [`Window`].
pub trait Render: 'static + Sized {
    /// Builds the element tree representing this view for the current frame.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement;
}

/// Trait implemented by stateless one-shot UI components.
pub trait RenderOnce: 'static {
    /// Consumes `self` to build its element tree.
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement;
}

/// Element adapter wrapping any [`RenderOnce`] component.
pub struct Component<R: RenderOnce> {
    inner: Option<R>,
}

impl<R: RenderOnce> Component<R> {
    /// Wraps `component` into an [`Element`].
    pub fn new(component: R) -> Self {
        Self {
            inner: Some(component),
        }
    }
}

/// Wraps a [`RenderOnce`] value into a [`Component<R>`] element.
pub fn component<R: RenderOnce>(value: R) -> Component<R> {
    Component::new(value)
}

impl<R: RenderOnce> Element for Component<R> {
    type RequestLayoutState = Option<AnyElement>;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        if let Some(comp) = self.inner.take() {
            let mut el = comp.render(window, cx).into_any_element();
            let layout_id = el.request_layout(window, cx);
            (layout_id, Some(el))
        } else {
            (window.request_layout(Style::default(), &[]), None)
        }
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        if let Some(el) = state.as_mut() {
            el.prepaint(window, cx);
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(el) = state.as_mut() {
            el.paint(window, cx);
        }
    }
}

impl<R: RenderOnce> IntoElement for Component<R> {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// Minimal view rendering [`Empty`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EmptyView;

impl Render for EmptyView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl<V: Render> Element for Entity<V> {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::View(self.entity_id()))
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let entity_id = self.entity_id();
        window.with_rendered_view(entity_id, cx, |window, cx| {
            let mut element =
                self.update(cx, |view, cx| view.render(window, cx).into_any_element());
            let layout_id = element.request_layout(window, cx);
            (layout_id, element)
        })
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        element: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let entity_id = self.entity_id();
        window.with_rendered_view(entity_id, cx, |window, cx| {
            element.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        element: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let entity_id = self.entity_id();
        window.with_rendered_view(entity_id, cx, |window, cx| {
            element.paint(window, cx);
        });
    }
}

impl<V: Render> IntoElement for Entity<V> {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct ViewCacheKey {
    entity_gen: u64,
    bounds: Bounds<Pixels>,
    content_mask: ContentMask<Pixels>,
    scale_bits: u32,
    opacity_bits: u32,
    theme_gen: u64,
    text_style: TextStyle,
}

#[derive(Default)]
struct AnyViewState {
    cache_key: ViewCacheKey,
    accessed_entities: Vec<(EntityId, u64)>,
    prepaint_range: PrepaintRange,
    paint_recording: PaintRecording,
}

fn render_any_view<V: Render>(view: &AnyView, window: &mut Window, cx: &mut App) -> AnyElement {
    let Ok(entity) = view.clone().downcast::<V>() else {
        return Empty.into_any_element();
    };
    entity.update(cx, |v, cx| v.render(window, cx).into_any_element())
}

/// Type-erased handle to a renderable view entity, optionally memoized via [`Self::cached`].
#[derive(Clone)]
pub struct AnyView {
    entity: AnyEntity,
    render_fn: fn(&AnyView, &mut Window, &mut App) -> AnyElement,
    cached_style: Option<Rc<StyleRefinement>>,
}

impl fmt::Debug for AnyView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnyView")
            .field("entity", &self.entity)
            .field("cached", &self.cached_style.is_some())
            .finish()
    }
}

impl PartialEq for AnyView {
    fn eq(&self, other: &Self) -> bool {
        self.entity == other.entity
    }
}

impl Eq for AnyView {}

impl AnyView {
    /// Returns the underlying view's [`EntityId`].
    pub fn entity_id(&self) -> EntityId {
        self.entity.entity_id()
    }

    /// Returns the concrete [`TypeId`] of the underlying view.
    pub fn entity_type(&self) -> TypeId {
        self.entity.entity_type()
    }

    /// Attempts to downcast to a typed [`Entity<T>`].
    pub fn downcast<T: 'static>(self) -> std::result::Result<Entity<T>, Self> {
        let render_fn = self.render_fn;
        let cached_style = self.cached_style;
        match self.entity.downcast::<T>() {
            Ok(entity) => Ok(entity),
            Err(entity) => Err(Self {
                entity,
                render_fn,
                cached_style,
            }),
        }
    }

    /// Downgrades to an [`AnyWeakView`].
    pub fn downgrade(&self) -> AnyWeakView {
        AnyWeakView {
            entity: self.entity.downgrade(),
            render_fn: self.render_fn,
        }
    }

    /// Marks this view as layout/paint-cached under `style`.
    pub fn cached(mut self, style: StyleRefinement) -> Self {
        self.cached_style = Some(Rc::new(style));
        self
    }

    /// Returns `true` if [`Self::cached`] was applied.
    pub fn is_cached(&self) -> bool {
        self.cached_style.is_some()
    }

    /// Returns the cached [`StyleRefinement`], if any.
    pub fn cached_style(&self) -> Option<&StyleRefinement> {
        self.cached_style.as_deref()
    }
}

impl<V: Render> From<Entity<V>> for AnyView {
    fn from(entity: Entity<V>) -> Self {
        Self {
            entity: entity.into_any(),
            render_fn: render_any_view::<V>,
            cached_style: None,
        }
    }
}

impl Element for AnyView {
    type RequestLayoutState = Option<AnyElement>;
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::View(self.entity_id()))
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let entity_id = self.entity_id();
        window.with_rendered_view(entity_id, cx, |window, cx| {
            if let Some(style_refinement) = &self.cached_style {
                let mut root_style = Style::default();
                root_style.refine(style_refinement);
                let layout_id = window.request_layout(root_style, &[]);
                (layout_id, None)
            } else {
                let mut element = (self.render_fn)(self, window, cx);
                let layout_id = element.request_layout(window, cx);
                (layout_id, Some(element))
            }
        })
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        element: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let entity_id = self.entity_id();
        window.with_rendered_view(entity_id, cx, |window, cx| {
            if let Some(mut el) = element.take() {
                el.prepaint(window, cx);
                return Some(el);
            }

            let fallback_id;
            let gid = match global_id {
                Some(id) => id,
                None => {
                    fallback_id = GlobalElementId(vec![ElementId::View(entity_id)]);
                    &fallback_id
                }
            };

            window.with_element_state::<AnyViewState, _>(gid, |prev_state, window| {
                let mut key = ViewCacheKey {
                    entity_gen: cx.state_generation(entity_id),
                    bounds,
                    content_mask: window.content_mask(),
                    scale_bits: window.scale_factor().to_bits(),
                    opacity_bits: window.element_opacity().to_bits(),
                    theme_gen: window.theme_generation(),
                    text_style: window.text_style(),
                };

                if let Some(prev) = prev_state {
                    let accessed_valid = prev.accessed_entities.iter().all(|(id, state_gen)| {
                        *state_gen != 0 && cx.state_generation(*id) == *state_gen
                    });
                    if !window.refreshing
                        && !window.is_view_dirty(entity_id)
                        && prev.cache_key == key
                        && accessed_valid
                    {
                        let accessed_set: FxHashSet<EntityId> =
                            prev.accessed_entities.iter().map(|(id, _)| *id).collect();
                        cx.extend_accessed(&accessed_set);
                        let prepaint_range = window.reuse_prepaint(&prev.prepaint_range);
                        return (
                            None,
                            AnyViewState {
                                cache_key: key,
                                accessed_entities: prev.accessed_entities,
                                prepaint_range,
                                paint_recording: prev.paint_recording,
                            },
                        );
                    }
                }

                let prev_refreshing = std::mem::replace(&mut window.refreshing, true);
                let prepaint_start = window.prepaint_index();
                let (mut rendered, accessed) = cx.detect_accessed_entities(|cx| {
                    let mut el = (self.render_fn)(self, window, cx);
                    el.layout_as_root(bounds.size.into(), window, cx);
                    el.prepaint_at(bounds.origin, window, cx);
                    el
                });
                let prepaint_end = window.prepaint_index();
                window.refreshing = prev_refreshing;
                key.entity_gen = cx.state_generation(entity_id);

                let _ = &mut rendered;
                let accessed_entities: Vec<(EntityId, u64)> = accessed
                    .into_iter()
                    .map(|id| (id, cx.state_generation(id)))
                    .collect();

                (
                    Some(rendered),
                    AnyViewState {
                        cache_key: key,
                        accessed_entities,
                        prepaint_range: prepaint_start.range_to(prepaint_end),
                        paint_recording: PaintRecording::default(),
                    },
                )
            })
        })
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        element: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let entity_id = self.entity_id();
        window.with_rendered_view(entity_id, cx, |window, cx| {
            if self.cached_style.is_some() {
                let fallback_id;
                let gid = match global_id {
                    Some(id) => id,
                    None => {
                        fallback_id = GlobalElementId(vec![ElementId::View(entity_id)]);
                        &fallback_id
                    }
                };
                window.with_element_state::<AnyViewState, _>(gid, |prev_state, window| {
                    let mut state = prev_state.unwrap_or_default();
                    if let Some(el) = element.as_mut() {
                        let prev_refreshing = std::mem::replace(&mut window.refreshing, true);
                        let paint_start = window.scene_paint_index();
                        let listeners_start = window.prepaint_index();
                        el.paint(window, cx);
                        let listeners_end = window.prepaint_index();
                        let paint_end = window.scene_paint_index();
                        window.refreshing = prev_refreshing;
                        state
                            .prepaint_range
                            .merge_paint_listeners(listeners_start.range_to(listeners_end));
                        state.paint_recording =
                            window.capture_paint_recording(paint_start..paint_end);
                    } else {
                        let _replayed = window.replay_paint(&state.paint_recording);
                    }
                    ((), state)
                });
            } else if let Some(el) = element.as_mut() {
                el.paint(window, cx);
            }
        });
    }
}

impl IntoElement for AnyView {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// Weak handle to an [`AnyView`].
#[derive(Clone)]
pub struct AnyWeakView {
    entity: AnyWeakEntity,
    render_fn: fn(&AnyView, &mut Window, &mut App) -> AnyElement,
}

impl fmt::Debug for AnyWeakView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnyWeakView")
            .field("entity", &self.entity)
            .finish()
    }
}

impl PartialEq for AnyWeakView {
    fn eq(&self, other: &Self) -> bool {
        self.entity == other.entity
    }
}

impl Eq for AnyWeakView {}

impl AnyWeakView {
    /// Returns the underlying [`EntityId`].
    pub fn entity_id(&self) -> EntityId {
        self.entity.entity_id()
    }

    /// Attempts to upgrade to a strong [`AnyView`].
    pub fn upgrade(&self) -> Option<AnyView> {
        Some(AnyView {
            entity: self.entity.upgrade()?,
            render_fn: self.render_fn,
            cached_style: None,
        })
    }
}

impl<V: Render> From<WeakEntity<V>> for AnyWeakView {
    fn from(entity: WeakEntity<V>) -> Self {
        Self {
            entity: entity.any_entity,
            render_fn: render_any_view::<V>,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::app::{App, AppContext as _, Context};
    use crate::element::ParentElement as _;
    use crate::geometry::{point, px, rgb, size};
    use crate::platform::{HeadlessPlatform, WindowAppearance, WindowBounds, WindowOptions};
    use crate::style::Styled as _;
    use crate::widgets::div;

    struct Model {
        val: i32,
    }

    struct LeafView {
        renders: Rc<Cell<usize>>,
        model: Option<Entity<Model>>,
        color: u32,
    }

    impl Render for LeafView {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            let extra = self.model.as_ref().map_or(0, |m| m.read(cx).val);
            let _ = extra;
            div().size_full().bg(rgb(self.color))
        }
    }

    struct PaneView {
        row: Entity<LeafView>,
        renders: Rc<Cell<usize>>,
    }

    impl Render for PaneView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            div().size_full().child(
                AnyView::from(self.row.clone()).cached(StyleRefinement::default().size_full()),
            )
        }
    }

    struct RootSplitView {
        pane: Entity<PaneView>,
        sibling: Entity<LeafView>,
    }

    impl Render for RootSplitView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .flex_row()
                .child(
                    AnyView::from(self.pane.clone())
                        .cached(StyleRefinement::default().flex_1().h_full()),
                )
                .child(
                    AnyView::from(self.sibling.clone())
                        .cached(StyleRefinement::default().flex_1().h_full()),
                )
        }
    }

    #[test]
    fn any_view_cached_keys_sibling_isolation_and_ancestor_propagation() {
        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app_guard = app_cell.borrow_mut();
        let app: &mut App = &mut app_guard;

        let model = app.new(|_| Model { val: 1 });
        let row_renders = Rc::new(Cell::new(0_usize));
        let pane_renders = Rc::new(Cell::new(0_usize));
        let sibling_renders = Rc::new(Cell::new(0_usize));

        let r_row = Rc::clone(&row_renders);
        let r_pane = Rc::clone(&pane_renders);
        let r_sib = Rc::clone(&sibling_renders);
        let m_clone = model.clone();

        let row = app.new(|_| LeafView {
            renders: r_row,
            model: Some(m_clone),
            color: 0x111111,
        });
        let pane = app.new(|_| PaneView {
            row: row.clone(),
            renders: r_pane,
        });
        let sibling = app.new(|_| LeafView {
            renders: r_sib,
            model: None,
            color: 0x222222,
        });

        let pane_clone = pane.clone();
        let sib_clone = sibling.clone();
        let win = app
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(400.0), px(200.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| {
                    cx.new(|_| RootSplitView {
                        pane: pane_clone,
                        sibling: sib_clone,
                    })
                },
            )
            .expect("open window");

        // Initial draw renders everything.
        win.into_any()
            .update(app, |_, window, cx| window.draw(cx))
            .expect("draw");
        assert_eq!(
            (pane_renders.get(), row_renders.get(), sibling_renders.get()),
            (1, 1, 1)
        );

        // Unchanged frame hits all caches.
        pane_renders.set(0);
        row_renders.set(0);
        sibling_renders.set(0);
        win.into_any()
            .update(app, |_, window, cx| window.draw(cx))
            .expect("draw");
        assert_eq!(
            (pane_renders.get(), row_renders.get(), sibling_renders.get()),
            (0, 0, 0)
        );

        // Descendant `row.notify()` invalidates `row` and ancestor `pane`, NOT `sibling`.
        row.update(app, |_, cx| cx.notify());
        win.into_any()
            .update(app, |_, window, cx| window.draw(cx))
            .expect("draw");
        assert_eq!(
            (pane_renders.get(), row_renders.get(), sibling_renders.get()),
            (1, 1, 0)
        );

        // Ancestor `pane.notify()` propagates `refreshing` into nested cached `row`.
        pane_renders.set(0);
        row_renders.set(0);
        sibling_renders.set(0);
        pane.update(app, |_, cx| cx.notify());
        win.into_any()
            .update(app, |_, window, cx| window.draw(cx))
            .expect("draw");
        assert_eq!(
            (pane_renders.get(), row_renders.get(), sibling_renders.get()),
            (1, 1, 0)
        );

        // Accessed data model `model.notify()` invalidates dependent cached `row` & `pane`.
        pane_renders.set(0);
        row_renders.set(0);
        sibling_renders.set(0);
        model.update(app, |m, cx| {
            m.val = 2;
            cx.notify();
        });
        win.into_any()
            .update(app, |_, window, cx| window.draw(cx))
            .expect("draw");
        assert_eq!(
            (pane_renders.get(), row_renders.get(), sibling_renders.get()),
            (1, 1, 0)
        );

        // Theme generation change invalidates all cached views.
        pane_renders.set(0);
        row_renders.set(0);
        sibling_renders.set(0);
        win.into_any()
            .update(app, |_, window, cx| {
                window.set_appearance(WindowAppearance::Dark, cx);
                window.draw(cx);
            })
            .expect("draw");
        assert_eq!(
            (pane_renders.get(), row_renders.get(), sibling_renders.get()),
            (1, 1, 1)
        );

        // Viewport / scale change invalidates cached bounds & scale.
        pane_renders.set(0);
        row_renders.set(0);
        sibling_renders.set(0);
        win.into_any()
            .update(app, |_, window, cx| {
                window.set_viewport_and_scale(size(px(600.0), px(200.0)), 2.0, cx);
                window.draw(cx);
            })
            .expect("draw");
        assert_eq!(
            (pane_renders.get(), row_renders.get(), sibling_renders.get()),
            (1, 1, 1)
        );
    }

    #[test]
    fn render_once_component_renders() {
        struct Pill(u32);
        impl RenderOnce for Pill {
            fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
                div().w(px(40.0)).h(px(20.0)).bg(rgb(self.0))
            }
        }
        struct Host;
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(component(Pill(0x00ff00)))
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
                        size(px(100.0), px(100.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| Host),
            )
            .expect("open");
        let prims = win
            .into_any()
            .update(app, |_, window, cx| {
                window.draw(cx);
                window.drawn_primitives()
            })
            .expect("draw");
        assert_eq!(prims.len(), 1);
    }
}
