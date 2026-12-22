//! Scroll state handle and strategies using GPUI's negative-down offset convention (`[-max_offset..=0]`).

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use crate::geometry::{Bounds, Pixels, Point, Size, point, px};
use crate::platform::WindowInvalidator;

/// Placement strategy when scrolling a specific item into view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollStrategy {
    /// Align item with the top of the viewport.
    Top,
    /// Center item in the viewport when possible.
    Center,
    /// Align item with the bottom of the viewport.
    Bottom,
}

#[derive(Default)]
struct ScrollHandleInner {
    offset: Point<Pixels>,
    bounds: Bounds<Pixels>,
    max_offset: Size<Pixels>,
    has_layout: bool,
    child_bounds: Vec<Bounds<Pixels>>,
    pending_scroll_to_item: Option<(usize, bool)>,
    pending_scroll_to_bottom: bool,
    invalidator: Option<Weak<WindowInvalidator>>,
}

impl std::fmt::Debug for ScrollHandleInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScrollHandleInner")
            .field("offset", &self.offset)
            .field("bounds", &self.bounds)
            .field("max_offset", &self.max_offset)
            .field("has_layout", &self.has_layout)
            .finish_non_exhaustive()
    }
}

/// Shared handle reading and mutating the scroll offset of a scrollable container or list.
///
/// Offsets follow GPUI's negative-down convention: `0` is scrolled to the top/left and
/// `-max_offset` is scrolled to the bottom/right.
#[derive(Clone, Debug, Default)]
pub struct ScrollHandle(Rc<RefCell<ScrollHandleInner>>);

impl ScrollHandle {
    /// Creates a new [`ScrollHandle`] at offset `(0, 0)`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the current scroll offset (`<= 0` along each axis).
    pub fn offset(&self) -> Point<Pixels> {
        self.0.borrow().offset
    }

    /// Sets the scroll offset, clamping within `[ -max_offset, 0 ]` once layout bounds are known.
    pub fn set_offset(&self, offset: Point<Pixels>) {
        self.set_offset_without_notify(offset);
        self.mark_dirty();
    }

    pub(crate) fn set_offset_without_notify(&self, offset: Point<Pixels>) {
        let mut inner = self.0.borrow_mut();
        let x = offset.x.0.min(0.0);
        let y = offset.y.0.min(0.0);
        inner.offset = if inner.has_layout {
            point(
                px(x.max(-inner.max_offset.width.0.max(0.0))),
                px(y.max(-inner.max_offset.height.0.max(0.0))),
            )
        } else {
            point(px(x), px(y))
        };
        inner.pending_scroll_to_item = None;
        inner.pending_scroll_to_bottom = false;
    }

    pub(crate) fn attach_invalidator(&self, invalidator: &Rc<WindowInvalidator>) {
        self.0.borrow_mut().invalidator = Some(Rc::downgrade(invalidator));
    }

    pub(crate) fn mark_dirty(&self) {
        let inv = self.0.borrow().invalidator.as_ref().and_then(Weak::upgrade);
        if let Some(inv) = inv {
            inv.set_dirty(true);
        }
    }

    /// Returns the most recently laid-out viewport bounds.
    pub fn bounds(&self) -> Bounds<Pixels> {
        self.0.borrow().bounds
    }

    /// Updates the viewport bounds during prepaint.
    pub fn set_bounds(&self, bounds: Bounds<Pixels>) {
        self.0.borrow_mut().bounds = bounds;
    }

    /// Returns the maximum positive scroll travel along each axis.
    pub fn max_offset(&self) -> Size<Pixels> {
        self.0.borrow().max_offset
    }

    /// Updates maximum scroll travel, clamping the current offset and resolving pending scrolls.
    pub fn set_max_offset(&self, max_offset: Size<Pixels>) {
        let mut inner = self.0.borrow_mut();
        inner.max_offset = Size::new(
            px(max_offset.width.0.max(0.0)),
            px(max_offset.height.0.max(0.0)),
        );
        inner.has_layout = true;
        if inner.pending_scroll_to_bottom {
            inner.pending_scroll_to_bottom = false;
            inner.offset.y = px(-inner.max_offset.height.0);
        }
        inner.offset = point(
            px(inner.offset.x.0.clamp(-inner.max_offset.width.0, 0.0)),
            px(inner.offset.y.0.clamp(-inner.max_offset.height.0, 0.0)),
        );
    }

    /// Records the un-scrolled bounds of child items for item-index scrolling.
    pub fn set_children_bounds(&self, child_bounds: Vec<Bounds<Pixels>>) {
        let mut inner = self.0.borrow_mut();
        inner.child_bounds = child_bounds;
        if let Some((ix, align_top)) = inner.pending_scroll_to_item.take() {
            Self::apply_scroll_to_item(&mut inner, ix, align_top);
        }
    }

    /// Returns the bounds of child item `ix` if available.
    pub fn bounds_for_item(&self, ix: usize) -> Option<Bounds<Pixels>> {
        self.0.borrow().child_bounds.get(ix).copied()
    }

    /// Scrolls the minimum amount necessary so child item `ix` is visible in the viewport.
    pub fn scroll_to_item(&self, ix: usize) {
        {
            let mut inner = self.0.borrow_mut();
            if ix >= inner.child_bounds.len() {
                inner.pending_scroll_to_item = Some((ix, false));
                drop(inner);
                self.mark_dirty();
                return;
            }
            Self::apply_scroll_to_item(&mut inner, ix, false);
        }
        self.mark_dirty();
    }

    /// Scrolls so child item `ix` is aligned at the top of the viewport.
    pub fn scroll_to_top_of_item(&self, ix: usize) {
        {
            let mut inner = self.0.borrow_mut();
            if ix >= inner.child_bounds.len() {
                inner.pending_scroll_to_item = Some((ix, true));
                drop(inner);
                self.mark_dirty();
                return;
            }
            Self::apply_scroll_to_item(&mut inner, ix, true);
        }
        self.mark_dirty();
    }

    /// Scrolls to the bottom of the scrollable area.
    pub fn scroll_to_bottom(&self) {
        {
            let mut inner = self.0.borrow_mut();
            if inner.has_layout {
                inner.offset.y = px(-inner.max_offset.height.0);
                inner.pending_scroll_to_bottom = false;
            } else {
                inner.pending_scroll_to_bottom = true;
            }
        }
        self.mark_dirty();
    }

    /// Returns the index of the topmost visible child item.
    pub fn top_item(&self) -> usize {
        self.logical_scroll_top().0
    }

    /// Returns the index of the bottommost visible child item.
    pub fn bottom_item(&self) -> usize {
        let inner = self.0.borrow();
        if inner.child_bounds.is_empty() {
            return 0;
        }
        let view_bottom = -inner.offset.y.0 + inner.bounds.size.height.0;
        let mut last_visible = 0;
        for (idx, b) in inner.child_bounds.iter().enumerate() {
            let rel_top = b.top().0 - inner.bounds.origin.y.0;
            if rel_top < view_bottom {
                last_visible = idx;
            }
        }
        last_visible
    }

    /// Returns `(top_item_index, offset_into_item)` for the current scroll position.
    pub fn logical_scroll_top(&self) -> (usize, Pixels) {
        let inner = self.0.borrow();
        let scroll_top = -inner.offset.y.0;
        for (idx, b) in inner.child_bounds.iter().enumerate() {
            let rel_top = b.top().0 - inner.bounds.origin.y.0;
            let rel_bottom = b.bottom().0 - inner.bounds.origin.y.0;
            if rel_bottom > scroll_top {
                let delta = (scroll_top - rel_top).max(0.0);
                return (idx, px(delta));
            }
        }
        (0, Pixels::ZERO)
    }

    fn apply_scroll_to_item(inner: &mut ScrollHandleInner, ix: usize, align_top: bool) {
        let Some(item_bounds) = inner.child_bounds.get(ix).copied() else {
            return;
        };
        let rel_left = item_bounds.origin.x.0 - inner.bounds.origin.x.0;
        let rel_right = rel_left + item_bounds.size.width.0;
        let viewport_w = inner.bounds.size.width.0;
        let max_x = inner.max_offset.width.0.max(0.0);

        let cur_scroll_x = -inner.offset.x.0;
        let next_scroll_x = if rel_left < cur_scroll_x {
            rel_left
        } else if rel_right > cur_scroll_x + viewport_w {
            rel_right - viewport_w
        } else {
            cur_scroll_x
        };
        inner.offset.x = px(-next_scroll_x.clamp(0.0, max_x));

        let rel_top = item_bounds.origin.y.0 - inner.bounds.origin.y.0;
        let rel_bottom = rel_top + item_bounds.size.height.0;
        let viewport_h = inner.bounds.size.height.0;
        let max_y = inner.max_offset.height.0.max(0.0);

        let cur_scroll_y = -inner.offset.y.0;
        let next_scroll_y = if align_top || rel_top < cur_scroll_y {
            rel_top
        } else if rel_bottom > cur_scroll_y + viewport_h {
            rel_bottom - viewport_h
        } else {
            cur_scroll_y
        };
        inner.offset.y = px(-next_scroll_y.clamp(0.0, max_y));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::size;

    #[test]
    fn scroll_handle_clamps_negative_down_and_scrolls_to_items() {
        let handle = ScrollHandle::new();
        handle.set_bounds(Bounds::new(
            point(px(0.0), px(0.0)),
            size(px(200.0), px(100.0)),
        ));
        handle.set_max_offset(size(px(50.0), px(300.0)));
        handle.set_children_bounds(
            (0..8)
                .map(|i| {
                    Bounds::new(
                        point(px(0.0), px(i as f32 * 50.0)),
                        size(px(200.0), px(50.0)),
                    )
                })
                .collect(),
        );

        handle.set_offset(point(px(10.0), px(10.0)));
        assert_eq!(handle.offset(), point(px(0.0), px(0.0)));

        handle.set_offset(point(px(-100.0), px(-999.0)));
        assert_eq!(handle.offset(), point(px(-50.0), px(-300.0)));

        handle.set_offset(point(px(0.0), px(0.0)));
        handle.scroll_to_item(4);
        // Item 4 is 200..250, viewport 100 -> scroll_y = 150 -> offset = -150
        assert_eq!(handle.offset().y, px(-150.0));
        assert_eq!(handle.top_item(), 3);
        assert_eq!(handle.bottom_item(), 4);

        handle.scroll_to_top_of_item(2);
        assert_eq!(handle.offset().y, px(-100.0));
        assert_eq!(handle.logical_scroll_top(), (2, px(0.0)));

        handle.scroll_to_bottom();
        assert_eq!(handle.offset().y, px(-300.0));
    }
}
