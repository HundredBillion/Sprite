//! Tooltip state, builder, overlay layout/paint, and default text tooltip view.

use std::rc::Rc;

use crate::app::{App, AppContext as _, Context};
use crate::element::{IntoElement, ParentElement as _};
use crate::geometry::{Bounds, Pixels, Point, SharedString, black, hsla, px, white};
use crate::style::{FluentBuilder as _, Styled as _};
use crate::view::{AnyView, Render};
use crate::widgets::div;
use crate::window::Window;

/// Unique identifier for an active tooltip instance within a window frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TooltipId(pub u64);

/// Builder closure signature producing an [`AnyView`] for a hovered element's tooltip.
pub type TooltipBuildFn = Rc<dyn Fn(&mut Window, &mut App) -> AnyView>;

/// Factory closure producing an [`AnyView`] for a hovered element's tooltip.
#[derive(Clone)]
pub struct TooltipBuilder {
    /// Builder invoked to instantiate the tooltip view.
    pub build: TooltipBuildFn,
    /// Whether the pointer may move onto the tooltip without dismissing it.
    pub hoverable: bool,
}

impl std::fmt::Debug for TooltipBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TooltipBuilder")
            .field("hoverable", &self.hoverable)
            .finish()
    }
}

/// Trait object wrapper for custom tooltip views.
pub trait AnyTooltip: 'static {
    /// Returns the tooltip view handle.
    fn view(&self) -> AnyView;
}

impl AnyTooltip for AnyView {
    fn view(&self) -> AnyView {
        self.clone()
    }
}

/// Active tooltip overlay tracked by [`Window`].
#[derive(Clone, Debug)]
pub struct ActiveTooltip {
    /// Tooltip identifier for this frame.
    pub id: TooltipId,
    /// Instantiated tooltip view.
    pub view: AnyView,
    /// Cursor position when the tooltip was triggered.
    pub mouse_position: Point<Pixels>,
    /// Bounds of the hovered anchor element.
    pub hitbox_bounds: Bounds<Pixels>,
    /// Builder used to instantiate/refresh the tooltip.
    pub builder: TooltipBuilder,
}

/// Default styled text tooltip view.
#[derive(Clone, Debug)]
pub struct Tooltip {
    text: SharedString,
}

impl Tooltip {
    /// Creates a simple text [`Tooltip`] view.
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self { text: text.into() }
    }

    /// Returns a constructor closure suitable for `InteractiveElement::tooltip`.
    pub fn text(
        text: impl Into<SharedString>,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        let text = text.into();
        move |_, cx| {
            let label = text.clone();
            cx.new(|_| Self { text: label }).into()
        }
    }
}

impl Render for Tooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.0))
            .py(px(4.0))
            .rounded_md()
            .bg(hsla(0.0, 0.0, 0.12, 0.96))
            .border_1()
            .border_color(hsla(0.0, 0.0, 1.0, 0.15))
            .text_xs()
            .text_color(white())
            .shadow_md()
            .when(!self.text.is_empty(), |d| d.child(self.text.clone()))
            .when(self.text.is_empty(), |d| d.text_color(black()))
    }
}

/// Registers an active tooltip on `window` for `hitbox_bounds` when hovered.
pub fn set_tooltip_on_window(
    hitbox_bounds: Bounds<Pixels>,
    builder: TooltipBuilder,
    window: &mut Window,
    cx: &mut App,
) {
    let mouse_pos = window.mouse_position();
    if hitbox_bounds.contains(&mouse_pos) {
        let view = (builder.build)(window, cx);
        let id = window.next_tooltip_id();
        window.set_active_tooltip(Some(ActiveTooltip {
            id,
            view,
            mouse_position: mouse_pos,
            hitbox_bounds,
            builder,
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::element::{InteractiveElement as _, StatefulInteractiveElement as _};
    use crate::geometry::size;
    use crate::input::{Modifiers, MouseMoveEvent, PlatformInput};
    use crate::platform::{HeadlessPlatform, WindowBounds, WindowOptions, ink_test_glyphs};

    #[test]
    fn tooltip_overlay_appears_on_hover_and_disappears_on_leave() {
        struct TipHost;
        impl Render for TipHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(
                    div()
                        .id("btn")
                        .w(px(60.0))
                        .h(px(30.0))
                        .tooltip(Tooltip::text("Help text")),
                )
            }
        }

        ink_test_glyphs(true);
        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app_guard = app_cell.borrow_mut();
        let app: &mut App = &mut app_guard;
        let win = app
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        crate::geometry::point(px(0.0), px(0.0)),
                        size(px(200.0), px(100.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| TipHost),
            )
            .expect("open");

        win.into_any()
            .update(app, |_, window, cx| {
                // Initially mouse is at (0, 0) which is inside (0..60, 0..30), move outside first.
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: crate::geometry::point(px(150.0), px(80.0)),
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
                window.draw(cx);
                assert!(window.drawn_primitives().is_empty());

                // Move inside button -> refresh -> draw paints tooltip overlay.
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: crate::geometry::point(px(15.0), px(15.0)),
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
                window.draw(cx);
                assert!(!window.drawn_primitives().is_empty());

                // Move outside -> tooltip disappears.
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: crate::geometry::point(px(180.0), px(90.0)),
                        pressed_button: None,
                        modifiers: Modifiers::default(),
                    }),
                    cx,
                );
                window.draw(cx);
                assert!(window.drawn_primitives().is_empty());
            })
            .expect("update window");
        ink_test_glyphs(false);
    }
}
