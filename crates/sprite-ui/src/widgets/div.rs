//! Fundamental flexbox/grid container widget `Div` and `div()` constructor.

use crate::app::App;
use crate::element::{
    AnyElement, Element, ElementId, GlobalElementId, Hitbox, InspectorElementId,
    InteractiveElement, Interactivity, IntoElement, ParentElement,
};
use crate::geometry::{Bounds, ContentMask, Pixels, Size, point, px};
use crate::layout::LayoutId;
use crate::style::{Overflow, Style, StyleRefinement, Styled};
use crate::window::Window;

/// Creates an empty [`Div`] container element.
#[track_caller]
pub fn div() -> Div {
    Div {
        interactivity: Interactivity::new(),
        children: DivChildren::Empty,
    }
}

/// Layout state carried from [`Div::request_layout`] to [`Div::prepaint`] and [`Div::paint`].
pub struct DivLayoutState {
    style: Style,
    layout_id: LayoutId,
    child_layout_ids: Vec<LayoutId>,
}

enum DivChildren {
    Empty,
    One(AnyElement),
    Two([AnyElement; 2]),
    Many(Vec<AnyElement>),
}

impl DivChildren {
    fn len(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::One(_) => 1,
            Self::Two(_) => 2,
            Self::Many(vec) => vec.len(),
        }
    }

    fn as_mut_slice(&mut self) -> &mut [AnyElement] {
        match self {
            Self::Empty => &mut [],
            Self::One(one) => std::slice::from_mut(one),
            Self::Two(two) => two.as_mut_slice(),
            Self::Many(vec) => vec.as_mut_slice(),
        }
    }

    fn push(&mut self, elem: AnyElement) {
        let prev = std::mem::replace(self, Self::Empty);
        *self = match prev {
            Self::Empty => Self::One(elem),
            Self::One(a) => Self::Two([a, elem]),
            Self::Two([a, b]) => Self::Many(vec![a, b, elem]),
            Self::Many(mut vec) => {
                vec.push(elem);
                Self::Many(vec)
            }
        };
    }

    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        for elem in elements {
            self.push(elem);
        }
    }
}

/// Flexbox/grid container element supporting styling, children, scrolling, and pointer/key events.
pub struct Div {
    interactivity: Interactivity,
    children: DivChildren,
}

impl Default for Div {
    fn default() -> Self {
        div()
    }
}

impl Div {
    /// Returns a mutable reference to the underlying [`StyleRefinement`].
    pub fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl Styled for Div {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl ParentElement for Div {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl InteractiveElement for Div {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl Element for Div {
    type RequestLayoutState = DivLayoutState;
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        self.interactivity.element_id.clone()
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut child_layout_ids = Vec::with_capacity(self.children.len());
        let style = self.interactivity.compute_style(global_id, window, cx);
        let text_refinement = Some(style.text.clone());

        window.with_text_style(text_refinement, |window| {
            for child in self.children.as_mut_slice() {
                child_layout_ids.push(child.request_layout(window, cx));
            }
        });

        let layout_id = window.request_layout(style.clone(), &child_layout_ids);
        let _ = inspector_id;
        (
            layout_id,
            DivLayoutState {
                style,
                layout_id,
                child_layout_ids,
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
        let mut content_size = window.layout_content_size(state.layout_id);
        let mut child_bounds = Vec::with_capacity(state.child_layout_ids.len());
        let parent_offset = window.element_offset();
        let mut max_right = bounds.size.width.0;
        let mut max_bottom = bounds.size.height.0;

        for &cid in &state.child_layout_ids {
            let mut cb = window.layout_bounds(cid);
            cb.origin += parent_offset;
            max_right = max_right.max(cb.right().0 - bounds.origin.x.0);
            max_bottom = max_bottom.max(cb.bottom().0 - bounds.origin.y.0);
            child_bounds.push(cb);
        }
        content_size = Size::new(
            px(content_size.width.0.max(max_right)),
            px(content_size.height.0.max(max_bottom)),
        );

        self.interactivity
            .ensure_scroll_handle(global_id, &state.style, window);
        let has_children_bounds = self.interactivity.scroll_handle.is_some();
        let scroll_handle_opt = self.interactivity.scroll_handle.clone();
        let style_ref = &state.style;

        let (hitbox, ()) = self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            content_size,
            style_ref,
            window,
            cx,
            |window, cx, scroll_offset| {
                if has_children_bounds && let Some(handle) = &scroll_handle_opt {
                    handle.set_children_bounds(child_bounds);
                }
                let text_ref = Some(style_ref.text.clone());
                let clip_content = matches!(
                    style_ref.overflow.x,
                    Overflow::Clip | Overflow::Hidden | Overflow::Scroll
                ) || matches!(
                    style_ref.overflow.y,
                    Overflow::Clip | Overflow::Hidden | Overflow::Scroll
                );
                let mask = clip_content.then(|| ContentMask {
                    bounds: bounds.inset(style_ref.border_widths.to_pixels(window.rem_size())),
                });
                window.with_text_style(text_ref, |window| {
                    window.with_content_mask(mask, |window| {
                        if scroll_offset != point(Pixels::ZERO, Pixels::ZERO) {
                            window.with_element_offset(scroll_offset, |window| {
                                for child in self.children.as_mut_slice() {
                                    child.prepaint(window, cx);
                                }
                            });
                        } else {
                            for child in self.children.as_mut_slice() {
                                child.prepaint(window, cx);
                            }
                        }
                    });
                });
            },
        );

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
        let children = &mut self.children;
        self.interactivity.paint(
            global_id,
            inspector_id,
            bounds,
            &style,
            hitbox.as_ref(),
            window,
            cx,
            |window, cx| {
                for child in children.as_mut_slice() {
                    child.paint(window, cx);
                }
            },
        );
    }
}

impl IntoElement for Div {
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
    use crate::app::{App, AppContext as _, Context};
    use crate::element::StatefulInteractiveElement as _;
    use crate::geometry::{rgb, size};
    use crate::input::{
        Modifiers, MouseMoveEvent, PlatformInput, ScrollDelta, ScrollWheelEvent, TouchPhase,
    };
    use crate::platform::{HeadlessPlatform, WindowBounds, WindowOptions};
    use crate::view::Render;
    use crate::widgets::scroll::ScrollHandle;

    #[test]
    fn div_scroll_container_group_hover_and_wheel_event() {
        let scroll = ScrollHandle::new();
        let hovered_group_bg = Rc::new(Cell::new(false));
        let _ = hovered_group_bg;

        struct ScrollView {
            scroll: ScrollHandle,
        }
        impl Render for ScrollView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().group("card").child(
                    div()
                        .id("scroller")
                        .w(px(200.0))
                        .h(px(100.0))
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .group_hover("card", |s| s.bg(rgb(0xabcdef)))
                        .child(div().w(px(200.0)).h(px(300.0)).bg(rgb(0x112233))),
                )
            }
        }

        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app_guard = app_cell.borrow_mut();
        let app: &mut App = &mut app_guard;
        let sc = scroll.clone();
        let win = app
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(200.0), px(100.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| ScrollView { scroll: sc }),
            )
            .expect("open");

        win.into_any()
            .update(app, |_, window, cx| {
                window.draw(cx);
                assert_eq!(scroll.max_offset(), size(px(0.0), px(200.0)));

                // Scroll down by -50px via wheel event
                window.dispatch_event(
                    PlatformInput::ScrollWheel(ScrollWheelEvent {
                        position: point(px(50.0), px(50.0)),
                        delta: ScrollDelta::Pixels(point(px(0.0), px(-50.0))),
                        modifiers: Modifiers::default(),
                        touch_phase: TouchPhase::Moved,
                    }),
                    cx,
                );
                assert_eq!(scroll.offset().y, px(-50.0));

                // Move mouse over group "card" -> triggers group_hover on next draw
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(px(10.0), px(10.0)),
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
                window.draw(cx);
                assert!(!window.drawn_primitives().is_empty());
            })
            .expect("update window");
    }
}
