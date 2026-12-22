//! Flexbox, grid, and measured layout engine wrapping `taffy` 0.9.0.

use rustc_hash::{FxHashMap, FxHashSet};
use taffy::TaffyTree;

use crate::app::App;
use crate::geometry::{Bounds, Pixels, Size, point, px, size};
use crate::style::Style;
use crate::window::Window;

/// Opaque handle to a layout node inside [`TaffyLayoutEngine`].
#[derive(Copy, Clone, Eq, PartialEq, Debug, Hash)]
pub struct LayoutId(pub(crate) taffy::NodeId);

impl From<LayoutId> for taffy::NodeId {
    fn from(id: LayoutId) -> Self {
        id.0
    }
}

impl From<taffy::NodeId> for LayoutId {
    fn from(id: taffy::NodeId) -> Self {
        Self(id)
    }
}

impl From<LayoutId> for u64 {
    fn from(id: LayoutId) -> Self {
        u64::from(id.0)
    }
}

/// Space available along a layout axis during constraint solving.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub enum AvailableSpace {
    /// Exact pixel budget.
    Definite(Pixels),
    /// Shrink-wrap to minimum intrinsic content size.
    #[default]
    MinContent,
    /// Expand to maximum intrinsic content size.
    MaxContent,
}

impl From<Pixels> for AvailableSpace {
    fn from(value: Pixels) -> Self {
        Self::Definite(value)
    }
}

impl From<Size<Pixels>> for Size<AvailableSpace> {
    fn from(value: Size<Pixels>) -> Self {
        Self {
            width: AvailableSpace::Definite(value.width),
            height: AvailableSpace::Definite(value.height),
        }
    }
}

impl From<AvailableSpace> for taffy::AvailableSpace {
    fn from(value: AvailableSpace) -> Self {
        match value {
            AvailableSpace::Definite(px_val) => Self::Definite(px_val.0),
            AvailableSpace::MinContent => Self::MinContent,
            AvailableSpace::MaxContent => Self::MaxContent,
        }
    }
}

impl From<taffy::AvailableSpace> for AvailableSpace {
    fn from(value: taffy::AvailableSpace) -> Self {
        match value {
            taffy::AvailableSpace::Definite(v) => Self::Definite(px(v)),
            taffy::AvailableSpace::MinContent => Self::MinContent,
            taffy::AvailableSpace::MaxContent => Self::MaxContent,
        }
    }
}

impl From<Size<AvailableSpace>> for taffy::Size<taffy::AvailableSpace> {
    fn from(value: Size<AvailableSpace>) -> Self {
        Self {
            width: value.width.into(),
            height: value.height.into(),
        }
    }
}

impl From<taffy::Size<taffy::AvailableSpace>> for Size<AvailableSpace> {
    fn from(value: taffy::Size<taffy::AvailableSpace>) -> Self {
        Self {
            width: value.width.into(),
            height: value.height.into(),
        }
    }
}

type NodeMeasureFn = Box<
    dyn FnMut(Size<Option<Pixels>>, Size<AvailableSpace>, &mut Window, &mut App) -> Size<Pixels>,
>;

struct NodeContext {
    measure: NodeMeasureFn,
}

/// Safe wrapper around `taffy::TaffyTree` supporting Retina `scale_factor` rounding and
/// custom element measurement callbacks.
pub struct TaffyLayoutEngine {
    taffy: TaffyTree<NodeContext>,
    parents: FxHashMap<LayoutId, LayoutId>,
    absolute_layout_bounds: FxHashMap<LayoutId, Bounds<Pixels>>,
    computed_layouts: FxHashSet<LayoutId>,
    child_nodes_scratch: Vec<taffy::NodeId>,
}

impl Default for TaffyLayoutEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TaffyLayoutEngine {
    /// Creates an empty [`TaffyLayoutEngine`] with physical-pixel rounding enabled.
    pub fn new() -> Self {
        let mut taffy = TaffyTree::new();
        taffy.enable_rounding();
        Self {
            taffy,
            parents: FxHashMap::default(),
            absolute_layout_bounds: FxHashMap::default(),
            computed_layouts: FxHashSet::default(),
            child_nodes_scratch: Vec::new(),
        }
    }

    /// Resets all nodes and cached bounds for the next frame.
    pub fn clear(&mut self) {
        self.taffy.clear();
        self.parents.clear();
        self.absolute_layout_bounds.clear();
        self.computed_layouts.clear();
        self.child_nodes_scratch.clear();
    }

    /// Allocates a layout node with `style` and `children`.
    pub fn request_layout(
        &mut self,
        style: Style,
        rem_size: Pixels,
        scale_factor: f32,
        children: &[LayoutId],
    ) -> LayoutId {
        let safe_scale = normalize_scale_factor(scale_factor);
        let taffy_style = style.to_taffy(rem_size, safe_scale);

        let node_id = if children.is_empty() {
            match self.taffy.new_leaf(taffy_style) {
                Ok(id) => id,
                Err(_) => return LayoutId(taffy::NodeId::new(0)),
            }
        } else {
            self.child_nodes_scratch.clear();
            self.child_nodes_scratch
                .extend(children.iter().map(|c| c.0));
            match self
                .taffy
                .new_with_children(taffy_style, &self.child_nodes_scratch)
            {
                Ok(id) => id,
                Err(_) => return LayoutId(taffy::NodeId::new(0)),
            }
        };

        let parent_id = LayoutId(node_id);
        for &child in children {
            self.parents.insert(child, parent_id);
        }
        parent_id
    }

    /// Allocates a leaf layout node whose intrinsic size is determined dynamically by `measure`.
    pub fn request_measured_layout(
        &mut self,
        style: Style,
        rem_size: Pixels,
        scale_factor: f32,
        measure: impl FnMut(
            Size<Option<Pixels>>,
            Size<AvailableSpace>,
            &mut Window,
            &mut App,
        ) -> Size<Pixels>
        + 'static,
    ) -> LayoutId {
        let safe_scale = normalize_scale_factor(scale_factor);
        let taffy_style = style.to_taffy(rem_size, safe_scale);

        match self.taffy.new_leaf_with_context(
            taffy_style,
            NodeContext {
                measure: Box::new(measure),
            },
        ) {
            Ok(id) => LayoutId(id),
            Err(_) => LayoutId(taffy::NodeId::new(0)),
        }
    }

    /// Computes layout for the tree rooted at `id` within `available_space`.
    pub fn compute_layout(
        &mut self,
        id: LayoutId,
        available_space: Size<AvailableSpace>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if !self.computed_layouts.insert(id) {
            let mut stack = vec![id];
            while let Some(node_id) = stack.pop() {
                self.absolute_layout_bounds.remove(&node_id);
                if let Ok(children) = self.taffy.children(node_id.0) {
                    stack.extend(children.into_iter().map(LayoutId));
                }
            }
        }

        let scale_factor = normalize_scale_factor(window.scale_factor());
        let scaled_space = size(
            scale_available(available_space.width, scale_factor),
            scale_available(available_space.height, scale_factor),
        );

        if let Err(_err) = self.taffy.compute_layout_with_measure(
            id.0,
            scaled_space.into(),
            |known_dimensions, avail, _node_id, node_context, _style| {
                let Some(node_context) = node_context else {
                    return taffy::Size::ZERO;
                };

                let known_px = Size {
                    width: known_dimensions.width.map(|w| px(w / scale_factor)),
                    height: known_dimensions.height.map(|h| px(h / scale_factor)),
                };
                let avail_px = Size {
                    width: unscale_available(avail.width.into(), scale_factor),
                    height: unscale_available(avail.height.into(), scale_factor),
                };

                let measured = (node_context.measure)(known_px, avail_px, window, cx);
                taffy::Size {
                    width: measured.width.0 * scale_factor,
                    height: measured.height.0 * scale_factor,
                }
            },
        ) {}
    }

    /// Returns the computed absolute logical bounds for `id` in window coordinates.
    pub fn layout_bounds(&mut self, id: LayoutId, scale_factor: f32) -> Bounds<Pixels> {
        if let Some(&cached) = self.absolute_layout_bounds.get(&id) {
            return cached;
        }
        let safe_scale = normalize_scale_factor(scale_factor);
        let Ok(layout) = self.taffy.layout(id.0) else {
            return Bounds::default();
        };
        let mut bounds = Bounds {
            origin: point(
                px(layout.location.x / safe_scale),
                px(layout.location.y / safe_scale),
            ),
            size: size(
                px(layout.size.width / safe_scale),
                px(layout.size.height / safe_scale),
            ),
        };
        if let Some(&parent_id) = self.parents.get(&id) {
            let parent_bounds = self.layout_bounds(parent_id, safe_scale);
            bounds.origin += parent_bounds.origin;
        }
        self.absolute_layout_bounds.insert(id, bounds);
        bounds
    }

    /// Returns the resolved content size of `id` in logical pixels (for scrollable containers).
    pub fn content_size(&self, id: LayoutId, scale_factor: f32) -> Size<Pixels> {
        let safe_scale = normalize_scale_factor(scale_factor);
        let Ok(layout) = self.taffy.layout(id.0) else {
            return Size::default();
        };
        size(
            px(layout.content_size.width / safe_scale),
            px(layout.content_size.height / safe_scale),
        )
    }
}

#[inline]
fn normalize_scale_factor(scale_factor: f32) -> f32 {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    }
}

#[inline]
fn scale_available(space: AvailableSpace, scale_factor: f32) -> AvailableSpace {
    match space {
        AvailableSpace::Definite(pixels) => AvailableSpace::Definite(px(pixels.0 * scale_factor)),
        AvailableSpace::MinContent => AvailableSpace::MinContent,
        AvailableSpace::MaxContent => AvailableSpace::MaxContent,
    }
}

#[inline]
fn unscale_available(space: AvailableSpace, scale_factor: f32) -> AvailableSpace {
    match space {
        AvailableSpace::Definite(pixels) => AvailableSpace::Definite(px(pixels.0 / scale_factor)),
        AvailableSpace::MinContent => AvailableSpace::MinContent,
        AvailableSpace::MaxContent => AvailableSpace::MaxContent,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;
    use crate::app::{App, AppContext as _};
    use crate::platform::{HeadlessPlatform, WindowBounds, WindowOptions};
    use crate::style::{Refineable as _, StyleRefinement, Styled as _};
    use crate::view::EmptyView;

    #[test]
    fn taffy_layout_flex_absolute_measure_scale_and_grid() {
        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app_guard = app_cell.borrow_mut();
        let app: &mut App = &mut app_guard;
        let win_handle = app
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(400.0), px(300.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| EmptyView),
            )
            .expect("open headless window");

        win_handle
            .into_any()
            .update(app, |_, window, cx| {
                window.set_viewport_and_scale(size(px(400.0), px(300.0)), 2.0, cx);

                let measured_calls = Rc::new(Cell::new(0_usize));
                let calls_clone = Rc::clone(&measured_calls);

                let mut engine = TaffyLayoutEngine::new();
                let mut c1_style = Style::default();
                c1_style.refine(&StyleRefinement::default().w(px(100.0)).h(px(40.0)));
                let c1 = engine.request_layout(c1_style, px(16.0), 2.0, &[]);

                let mut c2_style = Style::default();
                c2_style.refine(&StyleRefinement::default().flex_1().h(px(40.0)));
                let c2 = engine.request_measured_layout(
                    c2_style,
                    px(16.0),
                    2.0,
                    move |known, _, _, _| {
                        calls_clone.set(calls_clone.get() + 1);
                        size(known.width.unwrap_or(px(50.0)), px(40.0))
                    },
                );

                let mut abs_style = Style::default();
                abs_style.refine(
                    &StyleRefinement::default()
                        .absolute()
                        .left(px(12.5))
                        .top(px(20.0))
                        .w(px(30.0))
                        .h(px(10.0)),
                );
                let abs = engine.request_layout(abs_style, px(16.0), 2.0, &[]);

                let mut root_style = Style::default();
                root_style.refine(
                    &StyleRefinement::default()
                        .flex()
                        .flex_row()
                        .w(px(300.0))
                        .h(px(100.0)),
                );
                let root = engine.request_layout(root_style, px(16.0), 2.0, &[c1, c2, abs]);

                engine.compute_layout(root, size(px(300.0), px(100.0)).into(), window, cx);

                let b_root = engine.layout_bounds(root, 2.0);
                let b_c1 = engine.layout_bounds(c1, 2.0);
                let b_c2 = engine.layout_bounds(c2, 2.0);
                let b_abs = engine.layout_bounds(abs, 2.0);

                assert_eq!(b_root.size, size(px(300.0), px(100.0)));
                assert_eq!(
                    b_c1,
                    Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(40.0)))
                );
                assert_eq!(
                    b_c2,
                    Bounds::new(point(px(100.0), px(0.0)), size(px(200.0), px(40.0)))
                );
                assert_eq!(
                    b_abs,
                    Bounds::new(point(px(12.5), px(20.0)), size(px(30.0), px(10.0)))
                );
                assert!(measured_calls.get() >= 1);

                // Grid 2x2 layout
                engine.clear();
                let mut g_item = Style::default();
                g_item.refine(&StyleRefinement::default().col_span(2).h(px(25.0)));
                let g1 = engine.request_layout(g_item, px(16.0), 2.0, &[]);
                let mut g_item2 = Style::default();
                g_item2.refine(&StyleRefinement::default().h(px(25.0)));
                let g2 = engine.request_layout(g_item2.clone(), px(16.0), 2.0, &[]);
                let g3 = engine.request_layout(g_item2, px(16.0), 2.0, &[]);

                let mut grid_style = Style::default();
                grid_style.refine(
                    &StyleRefinement::default()
                        .grid()
                        .grid_cols(2)
                        .grid_rows(2)
                        .w(px(200.0))
                        .h(px(50.0)),
                );
                let grid_root = engine.request_layout(grid_style, px(16.0), 2.0, &[g1, g2, g3]);
                engine.compute_layout(grid_root, size(px(200.0), px(50.0)).into(), window, cx);
                assert_eq!(engine.layout_bounds(g1, 2.0).size.width, px(200.0));
                assert_eq!(engine.layout_bounds(g2, 2.0).size.width, px(100.0));
                assert_eq!(engine.layout_bounds(g3, 2.0).origin.x, px(100.0));
                assert_eq!(engine.layout_bounds(g3, 2.0).origin.y, px(25.0));
            })
            .expect("update window");
    }
}
