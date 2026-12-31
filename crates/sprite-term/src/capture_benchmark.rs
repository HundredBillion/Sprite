//! A synchronous production projection seam, without a PTY or worker thread.

use crate::{SessionError, SnapshotBundle, TerminalSize, ValidTerminalSize, snapshot::Projector};
use libghostty_vt::Terminal;

pub struct CaptureBenchmark {
    projector: Projector<'static>,
    terminal: Terminal<'static, 'static>,
    size: ValidTerminalSize,
}

impl CaptureBenchmark {
    pub fn new() -> Result<Self, SessionError> {
        let size = ValidTerminalSize::new(
            TerminalSize {
                rows: 100,
                cols: 100,
                cell_width_px: 8,
                cell_height_px: 16,
            },
            "benchmark",
        )?;
        let mut terminal = crate::new_terminal(size.cols(), size.rows(), 1024 * 1024)
            .map_err(|error| SessionError::new("benchmark_terminal", error))?;
        for row in 1..=100 {
            terminal.vt_write(
                format!("\x1b[{row};1HASCII é e\u{301} 界 \x1b[44m    \x1b[0m").as_bytes(),
            );
        }
        Ok(Self {
            projector: Projector::new()?,
            terminal,
            size,
        })
    }

    pub fn capture(&mut self) -> Result<SnapshotBundle, SessionError> {
        self.projector
            .capture(1, self.size, false, false, &self.terminal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libghostty_vt::{
        point::{Coordinate, Point},
        selection::Selection,
    };

    fn select(driver: &CaptureBenchmark, x: u16) {
        let cell = |x| {
            driver
                .terminal
                .grid_ref(Point::Viewport(Coordinate { x, y: 20 }))
                .unwrap()
        };
        driver
            .terminal
            .set_selection(Some(&Selection::new(cell(0), cell(x), false)))
            .unwrap();
    }

    #[test]
    fn dragging_selection_keeps_unaffected_rows_shared() {
        let mut driver = CaptureBenchmark::new().unwrap();
        select(&driver, 4);
        let before = driver
            .projector
            .capture(1, driver.size, true, true, &driver.terminal)
            .unwrap();
        select(&driver, 8);
        let (after, sample) = crate::test_allocations::measure(|| {
            driver
                .projector
                .capture(2, driver.size, true, true, &driver.terminal)
                .unwrap()
        });
        assert!(after.render.rows[20].cells[8].selected);
        assert!(!before.render.rows[20].cells[8].selected);
        assert!(
            before
                .pane
                .rows
                .iter()
                .zip(&after.pane.rows)
                .all(|(a, b)| std::sync::Arc::ptr_eq(&a.text, &b.text))
        );
        assert!(sample.allocations <= 12, "{sample:?}");
    }

    #[test]
    #[ignore = "run in release mode with --nocapture"]
    fn projection_timings() {
        let mut medians = Vec::new();
        for mode in ["idle", "drag", "redraw"] {
            let mut d = CaptureBenchmark::new().unwrap();
            let mut samples = Vec::new();
            for i in 0..111 {
                if mode == "drag" {
                    select(&d, 4 + i % 2);
                }
                if mode == "redraw" {
                    d.terminal.vt_write(if i % 2 == 0 {
                        b"\x1b[2J"
                    } else {
                        b"\x1b[44m\x1b[2J\x1b[0m"
                    });
                }
                let start = std::time::Instant::now();
                let frame = d
                    .projector
                    .capture(1, d.size, mode == "drag", mode == "drag", &d.terminal)
                    .unwrap();
                if i >= 10 {
                    samples.push(start.elapsed().as_nanos());
                }
                if mode == "drag" {
                    assert_eq!(frame.render.rows[20].cells[5].selected, i % 2 == 1);
                }
                if mode == "redraw" {
                    let expected = if i % 2 == 0 {
                        crate::SnapshotColor::Default
                    } else {
                        crate::SnapshotColor::Palette(4)
                    };
                    assert_eq!(frame.render.rows[99].cells[99].style.background, expected);
                }
                std::hint::black_box(frame);
            }
            samples.sort_unstable();
            medians.push(samples[50]);
            println!(
                "{mode} ns p10={} median={} p90={}",
                samples[10], samples[50], samples[90]
            );
        }
        let [_, drag, redraw] = medians[..] else {
            unreachable!()
        };
        assert!(
            drag * 12 < redraw,
            "selection regressed to full-grid work: {medians:?}"
        );
        // The release gate runs on Apple silicon. Allow roughly double the
        // measured times, independently, so slower redraws cannot mask a regression.
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            assert!(drag <= 15_000, "selection took {drag} ns");
            assert!(redraw <= 450_000, "full redraw took {redraw} ns");
        }
    }

    #[test]
    fn unchanged_capture_does_not_allocate_per_observation_row() {
        let mut driver = CaptureBenchmark::new().unwrap();
        std::hint::black_box(driver.capture().unwrap());
        let (_, sample) = crate::test_allocations::measure(|| {
            std::hint::black_box(driver.capture().unwrap());
        });
        assert!(sample.allocations <= 8, "{sample:?}");
        assert!(sample.bytes <= 4096, "{sample:?}");
    }
}
