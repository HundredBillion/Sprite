//! O(visible) virtualized list widgets (`uniform_list` / `virtual_list`),
//! `UniformListScrollHandle`, and `VirtualListScrollHandle`.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use crate::app::App;
use crate::element::{
    AnyElement, Element, ElementId, GlobalElementId, Hitbox, InspectorElementId,
    InteractiveElement, Interactivity, IntoElement, StatefulInteractiveElement,
};
use crate::geometry::{Bounds, ContentMask, Pixels, Point, Size, point, px, size};
use crate::layout::{AvailableSpace, LayoutId};
use crate::style::{Overflow, Style, StyleRefinement, Styled};
use crate::widgets::scroll::{ScrollHandle, ScrollStrategy};
use crate::window::Window;

/// Vertical sizing behavior for [`UniformList`] / [`VirtualList`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ListSizingBehavior {
    /// Calculate container height from item count when unconstrained.
    Infer,
    /// Size container strictly from parent/explicit layout constraints.
    #[default]
    Auto,
}

/// Horizontal sizing behavior for [`UniformList`] / [`VirtualList`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ListHorizontalSizingBehavior {
    /// Allow items to size horizontally unconstrained or to container width.
    #[default]
    Unconstrained,
    /// Fit list width to the measured sample item width.
    FitList,
}

/// Pending item-scroll request queued on [`UniformListScrollHandle`].
#[derive(Clone, Copy, Debug)]
pub struct DeferredScrollToItem {
    /// Target item index.
    pub item_index: usize,
    /// Placement strategy inside the viewport.
    pub strategy: ScrollStrategy,
    /// Item-count inset offset from the viewport edge.
    pub offset: usize,
    /// Whether to scroll even if the item is already visible.
    pub scroll_strict: bool,
}

/// Measured dimensions of the sample item and full virtualized content.
#[derive(Copy, Clone, Debug, Default)]
pub struct ItemSize {
    /// Measured size of a single item.
    pub item: Size<Pixels>,
    /// Full content size across all items.
    pub contents: Size<Pixels>,
}

/// Shared inner state backing [`UniformListScrollHandle`].
#[derive(Clone, Debug, Default)]
pub struct UniformListScrollState {
    /// Underlying pixel scroll handle.
    pub base_handle: ScrollHandle,
    /// Deferred item scroll request applied during prepaint.
    pub deferred_scroll_to_item: Option<DeferredScrollToItem>,
    /// Measured item and total content sizes from the last layout pass.
    pub last_item_size: Option<ItemSize>,
    /// Whether the list lays out items from bottom to top.
    pub y_flipped: bool,
}

/// Scroll handle controlling a [`UniformList`] or [`VirtualList`].
#[derive(Clone, Debug, Default)]
pub struct UniformListScrollHandle(pub Rc<RefCell<UniformListScrollState>>);

/// Alias for [`UniformListScrollHandle`] used by [`virtual_list`].
pub type VirtualListScrollHandle = UniformListScrollHandle;

impl UniformListScrollHandle {
    /// Creates a new [`UniformListScrollHandle`].
    pub fn new() -> Self {
        Self(Rc::new(RefCell::new(UniformListScrollState::default())))
    }

    /// Returns the current scroll offset (negative-down convention).
    pub fn offset(&self) -> Point<Pixels> {
        self.0.borrow().base_handle.offset()
    }

    /// Sets the scroll offset directly.
    pub fn set_offset(&self, offset: Point<Pixels>) {
        let base = {
            let mut inner = self.0.borrow_mut();
            inner.deferred_scroll_to_item = None;
            inner.base_handle.set_offset_without_notify(offset);
            inner.base_handle.clone()
        };
        base.mark_dirty();
    }

    /// Returns the most recently laid-out viewport bounds.
    pub fn bounds(&self) -> Bounds<Pixels> {
        self.0.borrow().base_handle.bounds()
    }

    /// Queues a non-strict scroll to `ix` using `strategy`.
    pub fn scroll_to_item(&self, ix: usize, strategy: ScrollStrategy) {
        let base = {
            let mut inner = self.0.borrow_mut();
            inner.deferred_scroll_to_item = Some(DeferredScrollToItem {
                item_index: ix,
                strategy,
                offset: 0,
                scroll_strict: false,
            });
            inner.base_handle.clone()
        };
        base.mark_dirty();
    }

    /// Queues a strict scroll to `ix` using `strategy`.
    pub fn scroll_to_item_strict(&self, ix: usize, strategy: ScrollStrategy) {
        let base = {
            let mut inner = self.0.borrow_mut();
            inner.deferred_scroll_to_item = Some(DeferredScrollToItem {
                item_index: ix,
                strategy,
                offset: 0,
                scroll_strict: true,
            });
            inner.base_handle.clone()
        };
        base.mark_dirty();
    }

    /// Queues a non-strict scroll to `ix` with an edge `offset` in number of items.
    pub fn scroll_to_item_with_offset(&self, ix: usize, strategy: ScrollStrategy, offset: usize) {
        let base = {
            let mut inner = self.0.borrow_mut();
            inner.deferred_scroll_to_item = Some(DeferredScrollToItem {
                item_index: ix,
                strategy,
                offset,
                scroll_strict: false,
            });
            inner.base_handle.clone()
        };
        base.mark_dirty();
    }

    /// Queues a strict scroll to `ix` with an edge `offset` in number of items.
    pub fn scroll_to_item_strict_with_offset(
        &self,
        ix: usize,
        strategy: ScrollStrategy,
        offset: usize,
    ) {
        let base = {
            let mut inner = self.0.borrow_mut();
            inner.deferred_scroll_to_item = Some(DeferredScrollToItem {
                item_index: ix,
                strategy,
                offset,
                scroll_strict: true,
            });
            inner.base_handle.clone()
        };
        base.mark_dirty();
    }

    /// Returns whether the list is vertically flipped.
    pub fn y_flipped(&self) -> bool {
        self.0.borrow().y_flipped
    }

    /// Returns the topmost visible item index.
    pub fn logical_scroll_top_index(&self) -> usize {
        let state = self.0.borrow();
        if let Some(deferred) = &state.deferred_scroll_to_item {
            return deferred.item_index;
        }
        let item_h = state.last_item_size.map_or(0.0, |sz| sz.item.height.0);
        if item_h <= 0.0 {
            return 0;
        }
        ((-state.base_handle.offset().y.0) / item_h)
            .floor()
            .max(0.0) as usize
    }

    /// Returns `true` if total content height exceeds viewport height.
    pub fn is_scrollable(&self) -> bool {
        let state = self.0.borrow();
        if let Some(sz) = state.last_item_size {
            sz.contents.height > state.base_handle.bounds().size.height
        } else {
            false
        }
    }
}

type RenderItemsFn = Box<dyn Fn(Range<usize>, &mut Window, &mut App) -> Vec<AnyElement>>;

/// Constructs an O(visible) virtualized uniform-height list element.
#[track_caller]
pub fn uniform_list<R>(
    id: impl Into<ElementId>,
    item_count: usize,
    f: impl 'static + Fn(Range<usize>, &mut Window, &mut App) -> Vec<R>,
) -> UniformList
where
    R: IntoElement,
{
    let id = id.into();
    let mut base_style = StyleRefinement::default();
    base_style.overflow.y = Some(Overflow::Scroll);

    let render_items: RenderItemsFn = Box::new(move |range, window, cx| {
        f(range, window, cx)
            .into_iter()
            .map(IntoElement::into_any_element)
            .collect()
    });

    let mut interactivity = Interactivity::new();
    interactivity.element_id = Some(id);
    interactivity.base_style = base_style;

    UniformList {
        item_count,
        item_to_measure_index: 0,
        render_items,
        interactivity,
        scroll_handle: None,
        sizing_behavior: ListSizingBehavior::default(),
        horizontal_sizing_behavior: ListHorizontalSizingBehavior::default(),
        y_flipped: false,
    }
}

/// Constructs an O(visible) virtualized list element (alias of [`uniform_list`]).
#[track_caller]
pub fn virtual_list<R>(
    id: impl Into<ElementId>,
    item_count: usize,
    f: impl 'static + Fn(Range<usize>, &mut Window, &mut App) -> Vec<R>,
) -> VirtualList
where
    R: IntoElement,
{
    uniform_list(id, item_count, f)
}

/// Alias for [`UniformList`] used by [`virtual_list`].
pub type VirtualList = UniformList;

/// O(visible) virtualized list element rendering only items intersecting the scroll viewport.
pub struct UniformList {
    item_count: usize,
    item_to_measure_index: usize,
    render_items: RenderItemsFn,
    interactivity: Interactivity,
    scroll_handle: Option<UniformListScrollHandle>,
    sizing_behavior: ListSizingBehavior,
    horizontal_sizing_behavior: ListHorizontalSizingBehavior,
    y_flipped: bool,
}

impl UniformList {
    /// Binds a [`UniformListScrollHandle`] / [`VirtualListScrollHandle`] to this list.
    pub fn track_scroll(mut self, handle: UniformListScrollHandle) -> Self {
        let base = handle.0.borrow().base_handle.clone();
        self.interactivity.scroll_handle = Some(base);
        self.scroll_handle = Some(handle);
        self
    }

    /// Sets vertical sizing behavior.
    pub fn with_sizing_behavior(mut self, behavior: ListSizingBehavior) -> Self {
        self.sizing_behavior = behavior;
        self
    }

    /// Sets horizontal sizing behavior.
    pub fn with_horizontal_sizing_behavior(
        mut self,
        behavior: ListHorizontalSizingBehavior,
    ) -> Self {
        self.horizontal_sizing_behavior = behavior;
        self
    }

    /// Sets which item index is measured as the uniform row template.
    pub fn with_item_to_measure_index(mut self, index: usize) -> Self {
        self.item_to_measure_index = index;
        self
    }

    /// Flips list item ordering bottom-to-top.
    pub fn y_flipped(mut self) -> Self {
        self.y_flipped = true;
        self
    }
}

impl Styled for UniformList {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl InteractiveElement for UniformList {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl StatefulInteractiveElement for UniformList {}

/// Layout state carried across [`UniformList`] phases.
pub struct UniformListFrameState {
    style: Style,
    item_size: Size<Pixels>,
    items: Vec<AnyElement>,
}

impl Element for UniformList {
    type RequestLayoutState = UniformListFrameState;
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        self.interactivity.element_id.clone()
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = self.interactivity.compute_style(global_id, window, cx);
        let mut sample_size = Size::default();

        if self.item_count > 0 {
            let measure_idx = self.item_to_measure_index.min(self.item_count - 1);
            let mut sample = (self.render_items)(measure_idx..measure_idx + 1, window, cx);
            if let Some(first) = sample.first_mut() {
                sample_size = first.layout_as_root(
                    Size {
                        width: AvailableSpace::MaxContent,
                        height: AvailableSpace::MaxContent,
                    },
                    window,
                    cx,
                );
            }
        }

        let total_height = px(sample_size.height.0 * self.item_count as f32);
        let sizing_behavior = self.sizing_behavior;
        let horizontal_behavior = self.horizontal_sizing_behavior;
        let layout_id = window.request_measured_layout(
            style.clone(),
            move |known_dims, available, _window, _cx| {
                let width = known_dims.width.unwrap_or(match available.width {
                    AvailableSpace::Definite(w) => match horizontal_behavior {
                        ListHorizontalSizingBehavior::Unconstrained => w,
                        ListHorizontalSizingBehavior::FitList => sample_size.width.min(w),
                    },
                    AvailableSpace::MinContent | AvailableSpace::MaxContent => sample_size.width,
                });
                let height = known_dims.height.unwrap_or(match sizing_behavior {
                    ListSizingBehavior::Infer => match available.height {
                        AvailableSpace::Definite(h) => total_height.min(h),
                        AvailableSpace::MinContent | AvailableSpace::MaxContent => total_height,
                    },
                    ListSizingBehavior::Auto => match available.height {
                        AvailableSpace::Definite(h) => h,
                        AvailableSpace::MinContent | AvailableSpace::MaxContent => total_height,
                    },
                });
                size(width, height)
            },
        );

        (
            layout_id,
            UniformListFrameState {
                style,
                item_size: sample_size,
                items: Vec::new(),
            },
        )
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let item_h = state.item_size.height.0;
        let total_h = item_h * self.item_count as f32;
        let content_size = size(
            px(state.item_size.width.0.max(bounds.size.width.0)),
            px(total_h),
        );

        if let Some(handle) = &self.scroll_handle {
            let max_y = (total_h - bounds.size.height.0).max(0.0);
            let max_x = (content_size.width.0 - bounds.size.width.0).max(0.0);
            let base = {
                let mut inner = handle.0.borrow_mut();
                inner.y_flipped = self.y_flipped;
                inner.last_item_size = Some(ItemSize {
                    item: state.item_size,
                    contents: content_size,
                });
                inner.base_handle.attach_invalidator(&window.invalidator);
                inner.base_handle.set_bounds(bounds);
                inner.base_handle.set_max_offset(size(px(max_x), px(max_y)));
                let deferred = inner.deferred_scroll_to_item.take();
                if let Some(req) = deferred
                    && item_h > 0.0
                    && self.item_count > 0
                {
                    let idx = req.item_index.min(self.item_count - 1);
                    let item_top = idx as f32 * item_h;
                    let item_bottom = item_top + item_h;
                    let viewport_h = bounds.size.height.0;
                    let cur_y = -inner.base_handle.offset().y.0;
                    let offset_px = req.offset as f32 * item_h;
                    let visible = item_top >= cur_y + offset_px
                        && item_bottom <= cur_y + viewport_h - offset_px;
                    if req.scroll_strict || !visible {
                        let target = match req.strategy {
                            ScrollStrategy::Top => item_top - offset_px,
                            ScrollStrategy::Center => item_top - (viewport_h - item_h) * 0.5,
                            ScrollStrategy::Bottom => item_bottom - viewport_h + offset_px,
                        };
                        let cur_x = inner.base_handle.offset().x;
                        inner
                            .base_handle
                            .set_offset_without_notify(point(cur_x, px(-target.clamp(0.0, max_y))));
                    }
                }
                inner.base_handle.clone()
            };
            self.interactivity.scroll_handle = Some(base);
        }

        let visible_range = if self.item_count == 0 || item_h <= 0.0 || bounds.size.height.0 <= 0.0
        {
            0..0
        } else {
            let scroll_y = self
                .interactivity
                .scroll_handle
                .as_ref()
                .map_or(0.0, |h| -h.offset().y.0)
                .max(0.0);
            let start = ((scroll_y / item_h).floor().max(0.0) as usize).min(self.item_count);
            let end = (((scroll_y + bounds.size.height.0) / item_h).ceil().max(0.0) as usize)
                .min(self.item_count);
            start..end.max(start)
        };

        let mut visible_items = if visible_range.is_empty() {
            Vec::new()
        } else {
            (self.render_items)(visible_range.clone(), window, cx)
        };

        let style_ref = &state.style;
        let y_flipped = self.y_flipped;
        let (hitbox, ()) = self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            content_size,
            style_ref,
            window,
            cx,
            |window, cx, scroll_offset| {
                let avail = Size {
                    width: AvailableSpace::Definite(bounds.size.width),
                    height: AvailableSpace::Definite(px(item_h)),
                };
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    for (rel_i, item_el) in visible_items.iter_mut().enumerate() {
                        let abs_idx = visible_range.start + rel_i;
                        let y = if y_flipped {
                            bounds.bottom().0 - (abs_idx as f32 + 1.0) * item_h - scroll_offset.y.0
                        } else {
                            bounds.origin.y.0 + abs_idx as f32 * item_h + scroll_offset.y.0
                        };
                        let origin = point(px(bounds.origin.x.0 + scroll_offset.x.0), px(y));
                        let _ = item_el.layout_as_root(avail, window, cx);
                        item_el.prepaint_at(origin, window, cx);
                    }
                });
            },
        );

        state.items = visible_items;
        hitbox
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let style = state.style.clone();
        let items = &mut state.items;
        self.interactivity.paint(
            global_id,
            inspector_id,
            bounds,
            &style,
            hitbox.as_ref(),
            window,
            cx,
            |window, cx| {
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    for item in items {
                        item.paint(window, cx);
                    }
                });
            },
        );
    }
}

impl IntoElement for UniformList {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::app::AppContext as _;
    use crate::element::ParentElement as _;
    use crate::geometry::rgb;
    use crate::platform::{HeadlessPlatform, WindowBounds, WindowOptions};
    use crate::view::Render;
    use crate::widgets::div;

    #[test]
    fn virtual_list_100k_items_renders_strictly_visible_slice_and_scrolls() {
        let built_indices: Rc<RefCell<Vec<usize>>> = Rc::new(RefCell::new(Vec::new()));
        let handle = VirtualListScrollHandle::new();

        struct ListView {
            handle: VirtualListScrollHandle,
            built: Rc<RefCell<Vec<usize>>>,
        }

        impl Render for ListView {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut crate::app::Context<Self>,
            ) -> impl IntoElement {
                let built = Rc::clone(&self.built);
                virtual_list("big-list", 100_000, move |range, _, _| {
                    let mut out = Vec::with_capacity(range.len());
                    for idx in range {
                        built.borrow_mut().push(idx);
                        out.push(div().w_full().h(px(20.0)).bg(rgb(0x123456)));
                    }
                    out
                })
                .track_scroll(self.handle.clone())
                .size_full()
            }
        }

        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app_guard = app_cell.borrow_mut();
        let app: &mut App = &mut app_guard;
        let h_clone = handle.clone();
        let b_clone = Rc::clone(&built_indices);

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
                    cx.new(|_| ListView {
                        handle: h_clone,
                        built: b_clone,
                    })
                },
            )
            .expect("open");

        win.into_any()
            .update(app, |_, window, cx| window.draw(cx))
            .expect("draw");
        {
            let indices = built_indices.borrow();
            // 1 sample measure (0) + 10 visible items (0..10) = 11 calls, nowhere near 100,000.
            assert!(
                indices.len() <= 15,
                "built {} items for 200px viewport",
                indices.len()
            );
            assert!(indices.contains(&0));
            assert!(indices.contains(&9));
        }

        // Scroll directly via VirtualListScrollHandle::set_offset
        built_indices.borrow_mut().clear();
        handle.set_offset(point(px(0.0), px(-2000.0)));
        assert_eq!(handle.offset().y, px(-2000.0));
        win.into_any()
            .update(app, |_, window, cx| window.draw(cx))
            .expect("draw");
        {
            let indices = built_indices.borrow();
            assert!(indices.len() <= 15);
            assert!(indices.contains(&100));
            assert!(indices.contains(&109));
            assert_eq!(handle.logical_scroll_top_index(), 100);
        }

        // Verify UniformListScrollHandle::0.borrow().base_handle.offset() compatibility
        assert_eq!(handle.0.borrow().base_handle.offset().y, px(-2000.0));

        // Scroll to item 50_000
        built_indices.borrow_mut().clear();
        handle.scroll_to_item(50_000, ScrollStrategy::Top);
        win.into_any()
            .update(app, |_, window, cx| window.draw(cx))
            .expect("draw");
        assert_eq!(handle.logical_scroll_top_index(), 50_000);
        assert!(built_indices.borrow().contains(&50_000));
    }

    #[test]
    fn uniform_list_infer_sizing_and_empty_list() {
        struct InferView;
        impl Render for InferView {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut crate::app::Context<Self>,
            ) -> impl IntoElement {
                div()
                    .size_full()
                    .child(
                        uniform_list("inferred", 4, |range, _, _| {
                            range
                                .map(|_| div().w(px(80.0)).h(px(25.0)).bg(rgb(0x444444)))
                                .collect()
                        })
                        .with_sizing_behavior(ListSizingBehavior::Infer)
                        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::FitList),
                    )
                    .child(uniform_list("empty", 0, |_, _, _| {
                        Vec::<crate::element::Empty>::new()
                    }))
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
                        size(px(400.0), px(400.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| InferView),
            )
            .expect("open");

        let prims = win
            .into_any()
            .update(app, |_, window, cx| {
                window.draw(cx);
                window.drawn_primitives()
            })
            .expect("draw");
        assert_eq!(prims.len(), 4);
        assert_eq!(prims[3].bounds.origin.y.0, 75.0);
    }
}
