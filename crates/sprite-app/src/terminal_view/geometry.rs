//! Where the grid sits in its pane: how many cells fit, where the first one
//! goes, and how docks narrow and shorten the room. A child of `terminal_view` because it
//! reads and writes the view's own size fields; the pure functions here take
//! sizes rather than the view, and are the ones with tests.

use super::*;

use sprite_term::{TerminalCommand, TerminalSize, ValidTerminalSize};
use sprite_ui::{Pixels, Size, Window, px};

use crate::grid::{content_area, grid_origin};
use crate::surface::channel::Side;

/// The strips the docks take from a pane, in pixels. The side docks keep the
/// pane's full height; the bottom dock sits under the grid only, between them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct DockStrips {
    pub(super) left: f32,
    pub(super) right: f32,
    pub(super) bottom: f32,
}

/// The grid's room once docks have taken their strips, and how far right the
/// grid moves to clear the left one. The room starts at the pane's top, so a
/// bottom dock shortens it without moving it.
pub(super) fn grid_room(allocated: Size<Pixels>, docks: DockStrips) -> (Size<Pixels>, Pixels) {
    let room = |extent: Pixels, taken: f32| {
        let left = extent - px(taken);
        if left < px(0.0) { px(0.0) } else { left }
    };
    (
        Size {
            width: room(allocated.width, docks.left + docks.right),
            height: room(allocated.height, docks.bottom),
        },
        px(docks.left),
    )
}

/// Valid subpixel cells occupy one device pixel; invalid measurements stay invalid.
pub(super) fn physical(logical: Pixels, scale_factor: f32) -> u32 {
    let logical = f32::from(logical);
    let pixels = (logical * scale_factor).round();
    if logical.is_finite()
        && logical > 0.0
        && scale_factor.is_finite()
        && scale_factor > 0.0
        && pixels.is_finite()
        && pixels < u32::MAX as f32
    {
        pixels.max(1.0) as u32
    } else {
        0
    }
}

/// The grid that fits `content`, and the physical cell metrics that describe it.
///
/// Rows and columns come from logical measurements only; the scale factor
/// applies to the per-cell pixel metrics alone, because the child is told how
/// big a cell is in device pixels but the layout is in logical pixels.
pub(crate) fn grid_size(
    content: Size<Pixels>,
    cell_width: Pixels,
    cell_height: Pixels,
    scale_factor: f32,
) -> Option<ValidTerminalSize> {
    let width = f32::from(content.width);
    let height = f32::from(content.height);
    let cell_width_logical = f32::from(cell_width);
    let cell_height_logical = f32::from(cell_height);

    let valid = [
        width,
        height,
        cell_width_logical,
        cell_height_logical,
        scale_factor,
    ]
    .iter()
    .all(|value| value.is_finite() && *value > 0.0);
    if !valid {
        return None;
    }

    let columns = (width / cell_width_logical).floor();
    let rows = (height / cell_height_logical).floor();
    if rows < 1.0 || columns < 1.0 {
        return None;
    }

    if rows > f32::from(u16::MAX) || columns > f32::from(u16::MAX) {
        return None;
    }
    let columns = columns as u16;
    let rows = rows as u16;

    ValidTerminalSize::new(
        TerminalSize {
            rows,
            cols: columns,
            cell_width_px: physical(cell_width, scale_factor),
            cell_height_px: physical(cell_height, scale_factor),
        },
        "resize",
    )
    .ok()
}

impl TerminalView {
    /// Tells this pane how much room it has. The workspace knows; the pane does
    /// not, because a pane cannot see its siblings.
    pub fn set_allocated(&mut self, allocated: Size<Pixels>) {
        self.allocated = Some(allocated);
    }

    /// Recomputes the grid for the current layout and sends a resize only when
    /// it actually changed.
    pub(super) fn synchronise_size(&mut self, window: &Window) {
        let allocated = self.allocated.unwrap_or_else(|| window.viewport_size());
        // Docks take their strips first; the grid gets what is left, and the
        // PTY learns the narrower or shorter size exactly as it would on a
        // window resize.
        let (available, shift) = grid_room(allocated, self.dock_strips(allocated));
        let Some(size) = grid_size(
            content_area(available, self.padding),
            self.metrics.width(),
            self.metrics.height(),
            window.scale_factor(),
        ) else {
            return;
        };

        // Recomputed before the grid is compared, because a pane can be resized
        // by less than a cell: the grid is then unchanged but the gap around it
        // is not.
        self.origin = grid_origin(
            available,
            size,
            self.metrics.width(),
            self.metrics.height(),
            self.padding,
        );
        self.origin.x += shift;

        if self.size == Some(size) {
            self.pending.resize = None;
            return;
        }
        self.admit_resize(size);
    }

    pub(super) fn admit_resize(&mut self, size: ValidTerminalSize) {
        match self.admit(TerminalCommand::Resize(size)) {
            Ok(sprite_term::Admitted::Accepted) => {
                self.size = Some(size);
                self.pending.resize = None;
            }
            Ok(sprite_term::Admitted::Saturated(_)) => self.pending.resize = Some(size),
            Ok(sprite_term::Admitted::Closed(_)) | Err(_) => self.pending.resize = None,
        }
    }

    /// The docks' strips at this pane size: what each asked for, but never
    /// more than `dock_limit` allows. The limit is applied here and never
    /// stored, so a pane that grows again gives a dock back what it asked for.
    pub(super) fn dock_strips(&self, allocated: Size<Pixels>) -> DockStrips {
        let strip = |side| {
            self.surfaces.dock(side).map_or(0.0, |surface| {
                surface.size().min(dock_limit(side, allocated))
            })
        };
        DockStrips {
            left: strip(Side::Left),
            right: strip(Side::Right),
            bottom: strip(Side::Bottom),
        }
    }
}

/// The most a dock on `side` may take of a pane this size: half its width for
/// a side dock and half its height for the bottom one, so docks always leave
/// a grid between and above them. Laying a dock out and dragging its edge
/// both stop here.
pub(super) fn dock_limit(side: Side, allocated: Size<Pixels>) -> f32 {
    match side {
        Side::Left | Side::Right => f32::from(allocated.width) / 2.0,
        Side::Bottom => f32::from(allocated.height) / 2.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sprite_ui::size;

    fn content(width: f32, height: f32) -> Size<Pixels> {
        size(px(width), px(height))
    }

    fn sides(left: f32, right: f32) -> DockStrips {
        DockStrips {
            left,
            right,
            bottom: 0.0,
        }
    }

    #[sprite_ui::test]
    fn absent_or_unusable_initial_allocation_keeps_a_valid_spawn_grid(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        for allocated in [None, Some(content(0.0, 0.0)), Some(content(1.0, 1.0))] {
            let (view, cx) = cx.add_window_view(|window, cx| {
                let (sender, _receiver) = async_channel::unbounded();
                TerminalView::new_allocated(
                    Some(crate::test_event_pressure::child_command(&[
                        "--noecho",
                        "--wait-line",
                    ])),
                    crate::config::Settings::default(),
                    Vec::new(),
                    None,
                    PaneExit {
                        sender,
                        identity: (crate::tabs::TabId(1), crate::pane_tree::PaneId(1)),
                    },
                    allocated,
                    window,
                    cx,
                )
            });
            view.update(cx, |view, _| {
                let size = view.spawn_size.expect("valid fallback starts a session");
                assert_eq!((size.rows(), size.cols()), (24, 80));
                assert!(size.cell_width_px() > 0 && size.cell_height_px() > 0);
                view.begin_shutdown().unwrap().wait().unwrap();
            });
        }
    }

    #[test]
    fn the_grid_divides_logical_bounds_and_rounds_down() {
        // 800/8 = 100 columns exactly; 604/16 = 37.75 rows, truncated to 37.
        let grid = grid_size(content(800.0, 604.0), px(8.0), px(16.0), 1.0).expect("a valid grid");

        assert_eq!(grid.cols(), 100);
        assert_eq!(grid.rows(), 37);
        assert_eq!(grid.cell_width_px(), 8);
        assert_eq!(grid.cell_height_px(), 16);
    }

    /// Scale changes the cell's device-pixel metrics, never the row or column
    /// count, which is measured in logical pixels.
    #[test]
    fn scale_applies_only_to_cell_metrics() {
        let logical = grid_size(content(800.0, 640.0), px(8.0), px(16.0), 1.0).expect("grid");

        for (scale, expected_width, expected_height) in [(1.25, 10, 20), (2.0, 16, 32)] {
            let scaled = grid_size(content(800.0, 640.0), px(8.0), px(16.0), scale).expect("grid");

            assert_eq!(scaled.rows(), logical.rows(), "rows are scale-independent");
            assert_eq!(
                scaled.cols(),
                logical.cols(),
                "columns are scale-independent"
            );
            assert_eq!(scaled.cell_width_px(), expected_width);
            assert_eq!(scaled.cell_height_px(), expected_height);
        }
    }

    #[test]
    fn fractional_cell_metrics_round_to_the_nearest_device_pixel() {
        // A measured 8.4 logical pixels at 1.25 scale is 10.5 device pixels.
        let grid = grid_size(content(840.0, 640.0), px(8.4), px(16.0), 1.25).expect("grid");
        assert_eq!(grid.cell_width_px(), 11);
        assert_eq!(grid.cols(), 100);
    }

    #[test]
    fn a_cell_is_never_smaller_than_one_device_pixel() {
        let grid = grid_size(content(800.0, 640.0), px(8.0), px(16.0), 0.01).expect("grid");
        assert_eq!(grid.cell_width_px(), 1);
        assert_eq!(grid.cell_height_px(), 1);
    }

    #[test]
    fn invalid_inputs_produce_no_size() {
        assert!(grid_size(content(0.0, 640.0), px(8.0), px(16.0), 1.0).is_none());
        assert!(grid_size(content(800.0, 0.0), px(8.0), px(16.0), 1.0).is_none());
        assert!(grid_size(content(800.0, 640.0), px(0.0), px(16.0), 1.0).is_none());
        assert!(grid_size(content(800.0, 640.0), px(8.0), px(0.0), 1.0).is_none());
        assert!(grid_size(content(800.0, 640.0), px(8.0), px(16.0), 0.0).is_none());
        assert!(grid_size(content(800.0, 640.0), px(8.0), px(16.0), -1.0).is_none());
        assert!(grid_size(content(f32::NAN, 640.0), px(8.0), px(16.0), 1.0).is_none());
        // Smaller than a single cell in either direction.
        assert!(grid_size(content(4.0, 640.0), px(8.0), px(16.0), 1.0).is_none());
        assert!(grid_size(content(800.0, 8.0), px(8.0), px(16.0), 1.0).is_none());
    }

    #[test]
    fn overflowing_physical_metrics_are_refused_instead_of_clamped() {
        assert!(grid_size(content(800.0, 640.0), px(8.0), px(16.0), f32::MAX).is_none());
        assert!(grid_size(content(f32::MAX, 640.0), px(f32::MAX), px(16.0), 2.0).is_none());
    }

    #[test]
    fn the_cell_cap_is_respected() {
        assert!(grid_size(content(100_000.0, 100_000.0), px(1.0), px(1.0), 1.0).is_none());
        assert!(grid_size(content(1001.0, 1000.0), px(1.0), px(1.0), 1.0).is_none());
        let grid = grid_size(content(1000.0, 1000.0), px(1.0), px(1.0), 1.0).unwrap();
        assert_eq!((grid.cols(), grid.rows()), (1000, 1000));
    }

    #[test]
    fn an_unchanged_layout_produces_an_identical_size() {
        // Duplicate suppression in `synchronise_size` relies on this equality.
        let first = grid_size(content(960.0, 640.0), px(8.0), px(16.0), 2.0).expect("grid");
        let second = grid_size(content(960.0, 640.0), px(8.0), px(16.0), 2.0).expect("grid");
        assert_eq!(first, second);
    }

    #[test]
    fn docks_take_their_strips_and_the_grid_moves_right() {
        let (room, shift) = grid_room(sprite_ui::size(px(800.0), px(600.0)), sides(240.0, 0.0));
        assert_eq!(room, sprite_ui::size(px(560.0), px(600.0)));
        assert_eq!(shift, px(240.0));

        let (room, shift) = grid_room(sprite_ui::size(px(800.0), px(600.0)), sides(100.0, 300.0));
        assert_eq!(room, sprite_ui::size(px(400.0), px(600.0)));
        assert_eq!(shift, px(100.0));

        // Two absurd docks cannot push the grid below nothing.
        let (room, _) = grid_room(sprite_ui::size(px(800.0), px(600.0)), sides(500.0, 500.0));
        assert_eq!(room.width, px(0.0));
    }

    #[test]
    fn a_narrow_pane_does_not_replace_a_docks_requested_width() {
        use crate::surface::channel::{Position, Side};
        use crate::surface::host::SurfaceHost;

        let mut docks = SurfaceHost::default();
        docks.place(Position::Dock, Side::Left, 300.0_f32).unwrap();
        let allocated = |pane_width: f32| {
            let limit = dock_limit(Side::Left, content(pane_width, 600.0));
            docks.dock(Side::Left).map(|preferred| preferred.min(limit))
        };
        assert_eq!(allocated(800.0), Some(300.0));
        assert_eq!(allocated(400.0), Some(200.0));
        assert_eq!(allocated(800.0), Some(300.0));
    }

    #[test]
    fn a_bottom_dock_shortens_the_grid_without_moving_it() {
        let docks = DockStrips {
            left: 0.0,
            right: 0.0,
            bottom: 120.0,
        };
        let (room, shift) = grid_room(content(800.0, 600.0), docks);
        assert_eq!(room, content(800.0, 480.0));
        assert_eq!(shift, px(0.0));
        // 600/16 = 37 rows without the dock; 480/16 = 30 with it.
        assert_eq!(grid_size(room, px(8.0), px(16.0), 1.0).unwrap().rows(), 30);

        // With side docks too, it takes height only: the width is theirs.
        let docks = DockStrips {
            left: 300.0,
            right: 190.0,
            bottom: 120.0,
        };
        let (room, shift) = grid_room(content(940.0, 600.0), docks);
        assert_eq!(room, content(450.0, 480.0));
        assert_eq!(shift, px(300.0));

        // An absurd one cannot push the grid below nothing.
        let docks = DockStrips {
            left: 0.0,
            right: 0.0,
            bottom: 900.0,
        };
        assert_eq!(grid_room(content(800.0, 600.0), docks).0.height, px(0.0));
    }

    #[test]
    fn a_short_pane_does_not_replace_a_bottom_docks_requested_height() {
        use crate::surface::channel::{Position, Side};
        use crate::surface::host::SurfaceHost;

        let mut docks = SurfaceHost::default();
        docks
            .place(Position::Dock, Side::Bottom, 200.0_f32)
            .unwrap();
        let allocated = |pane_height: f32| {
            let limit = dock_limit(Side::Bottom, content(800.0, pane_height));
            docks
                .dock(Side::Bottom)
                .map(|preferred| preferred.min(limit))
        };
        assert_eq!(allocated(600.0), Some(200.0));
        assert_eq!(allocated(300.0), Some(150.0));
        assert_eq!(allocated(600.0), Some(200.0));
    }

    #[test]
    fn a_fill_grid_uses_the_center_between_two_docks() {
        let (room, shift) = grid_room(content(940.0, 600.0), sides(300.0, 190.0));
        assert_eq!(shift, px(300.0));
        assert_eq!(room, content(450.0, 600.0));
        assert_eq!(grid_size(room, px(8.0), px(16.0), 1.0).unwrap().cols(), 56);
    }
}
