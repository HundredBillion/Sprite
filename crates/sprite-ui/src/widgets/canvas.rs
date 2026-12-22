//! Custom-paint `Canvas` element and `canvas(prepaint, paint)` constructor.

use crate::app::App;
use crate::element::{Element, ElementId, GlobalElementId, InspectorElementId, IntoElement};
use crate::geometry::Bounds;
use crate::geometry::Pixels;
use crate::layout::LayoutId;
use crate::style::{Refineable as _, Style, StyleRefinement, Styled};
use crate::window::Window;

type PrepaintFn<T> = Box<dyn FnOnce(Bounds<Pixels>, &mut Window, &mut App) -> T>;
type PaintFn<T> = Box<dyn FnOnce(Bounds<Pixels>, T, &mut Window, &mut App)>;

/// Creates a custom [`Canvas<T>`] element with explicit `prepaint` and `paint` closures.
pub fn canvas<T: 'static>(
    prepaint: impl 'static + FnOnce(Bounds<Pixels>, &mut Window, &mut App) -> T,
    paint: impl 'static + FnOnce(Bounds<Pixels>, T, &mut Window, &mut App),
) -> Canvas<T> {
    Canvas {
        prepaint: Some(Box::new(prepaint)),
        paint: Some(Box::new(paint)),
        style: StyleRefinement::default(),
    }
}

/// Custom-painted leaf element supporting [`Styled`] layout and background styling.
pub struct Canvas<T: 'static> {
    prepaint: Option<PrepaintFn<T>>,
    paint: Option<PaintFn<T>>,
    style: StyleRefinement,
}

impl<T: 'static> Styled for Canvas<T> {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl<T: 'static> Element for Canvas<T> {
    type RequestLayoutState = Style;
    type PrepaintState = Option<T>;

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
        let mut style = Style::default();
        style.refine(&self.style);
        let layout_id = window.request_layout(style.clone(), &[]);
        (layout_id, style)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _style: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.prepaint
            .take()
            .map(|prepaint| prepaint(bounds, window, cx))
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        style: &mut Self::RequestLayoutState,
        prepaint_state: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let paint_fn = self.paint.take();
        let state_val = prepaint_state.take();
        style.paint(bounds, window, cx, |window, cx| {
            if let (Some(paint), Some(val)) = (paint_fn, state_val) {
                paint(bounds, val, window, cx);
            }
        });
    }
}

impl<T: 'static> IntoElement for Canvas<T> {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;
    use crate::app::{App, AppContext as _};
    use crate::element::ParentElement as _;
    use crate::geometry::{fill, point, px, rgb, size};
    use crate::platform::{HeadlessPlatform, WindowBounds, WindowOptions};
    use crate::view::Render;
    use crate::widgets::div;

    #[test]
    fn canvas_forwards_bounds_and_prepaint_state_to_paint() {
        let seen_val = Rc::new(Cell::new(0_usize));
        let seen_bounds = Rc::new(Cell::new(Bounds::default()));
        let sv = Rc::clone(&seen_val);
        let sb = Rc::clone(&seen_bounds);

        struct CanvasHost {
            sv: Rc<Cell<usize>>,
            sb: Rc<Cell<Bounds<Pixels>>>,
        }
        impl Render for CanvasHost {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut crate::app::Context<Self>,
            ) -> impl IntoElement {
                let sv = Rc::clone(&self.sv);
                let sb = Rc::clone(&self.sb);
                div().size_full().p(px(10.0)).child(
                    canvas(
                        |bounds, _, _| (bounds, 99_usize),
                        move |bounds, (pre_bounds, val), window, _| {
                            assert_eq!(bounds, pre_bounds);
                            sv.set(val);
                            sb.set(bounds);
                            window.paint_quad(fill(bounds, rgb(0xabcdef)));
                        },
                    )
                    .size_full(),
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
                        size(px(120.0), px(80.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| CanvasHost { sv, sb }),
            )
            .expect("open");

        let prims = win
            .into_any()
            .update(app, |_, window, cx| {
                window.draw(cx);
                window.drawn_primitives()
            })
            .expect("draw");
        assert_eq!(seen_val.get(), 99);
        assert_eq!(
            seen_bounds.get(),
            Bounds::new(point(px(10.0), px(10.0)), size(px(100.0), px(60.0)))
        );
        assert_eq!(prims.len(), 1);
    }
}
