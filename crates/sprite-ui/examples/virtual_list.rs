//! Headless Metal example rendering a 100,000-item `VirtualList` across multiple scroll
//! positions and presenting via `MetalGpu::new_offscreen` with O(visible) element counts.

use std::process::ExitCode;

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Instant;

    use sprite_ui::{
        AppContext, Application, Context, IntoElement, MetalGpu, ParentElement, Render,
        ScrollStrategy, Styled, VirtualList, VirtualListScrollHandle, Window, WindowBounds,
        WindowOptions, bounds, div, point, px, rgb, size, virtual_list,
    };

    struct VirtualListDemo {
        scroll_handle: VirtualListScrollHandle,
        total_items: usize,
        last_rendered_items: Rc<Cell<usize>>,
    }

    impl Render for VirtualListDemo {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let counter = Rc::clone(&self.last_rendered_items);
            let list: VirtualList = virtual_list(
                "demo-virtual-list",
                self.total_items,
                move |range, _window, _cx| {
                    counter.set(range.len());
                    range
                        .map(|ix| {
                            let color = if ix % 2 == 0 { 0x1d2330 } else { 0x252d3d };
                            div()
                                .h(px(24.0))
                                .w(px(640.0))
                                .bg(rgb(color))
                                .child(format!("Row #{ix}"))
                        })
                        .collect()
                },
            )
            .track_scroll(self.scroll_handle.clone())
            .w(px(640.0))
            .h(px(480.0));

            div().w(px(640.0)).h(px(480.0)).child(list)
        }
    }

    pub fn run() -> Result<(), String> {
        const TOTAL_ITEMS: usize = 100_000;
        const WIDTH: u32 = 640;
        const HEIGHT: u32 = 480;

        let mut metal_gpu = MetalGpu::new_offscreen(WIDTH, HEIGHT, 2.0)
            .map_err(|err| format!("MetalGpu::new_offscreen failed: {err}"))?;
        let outcome: Rc<Cell<Option<(usize, usize, f64)>>> = Rc::new(Cell::new(None));
        let outcome_out = Rc::clone(&outcome);
        let err_slot: Rc<std::cell::RefCell<Option<String>>> = Rc::default();
        let err_out = Rc::clone(&err_slot);

        Application::headless().run(move |cx| {
            let scroll_handle = VirtualListScrollHandle::new();
            let last_rendered = Rc::new(Cell::new(0_usize));
            let opts = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds(
                    point(px(0.0), px(0.0)),
                    size(px(WIDTH as f32), px(HEIGHT as f32)),
                ))),
                show: false,
                ..Default::default()
            };

            let scroll_for_view = scroll_handle.clone();
            let rendered_for_view = Rc::clone(&last_rendered);
            let win = match cx.open_window(opts, |_, cx| {
                cx.new(|_| VirtualListDemo {
                    scroll_handle: scroll_for_view,
                    total_items: TOTAL_ITEMS,
                    last_rendered_items: rendered_for_view,
                })
            }) {
                Ok(w) => w,
                Err(err) => {
                    *err_out.borrow_mut() = Some(format!("open_window failed: {err}"));
                    return;
                }
            };

            let start = Instant::now();
            let mut max_visible = 0_usize;
            let targets = [0_usize, 1_500, 50_000, 99_980];

            for target in targets {
                scroll_handle.scroll_to_item(target, ScrollStrategy::Top);
                if let Err(err) = win.into_any().update(cx, |_, window, cx| {
                    window.draw(cx);
                    window.present(&mut metal_gpu);
                }) {
                    *err_out.borrow_mut() = Some(format!("window update failed: {err}"));
                    return;
                }
                max_visible = max_visible.max(last_rendered.get());
            }

            metal_gpu.wait_idle();
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            outcome_out.set(Some((TOTAL_ITEMS, max_visible, elapsed_ms)));
            cx.quit();
        });

        if let Some(err) = err_slot.borrow().as_ref() {
            return Err(err.clone());
        }
        let Some((total, visible, elapsed_ms)) = outcome.get() else {
            return Err("headless VirtualList loop did not produce metrics".to_owned());
        };
        if visible == 0 || visible >= 256 {
            return Err(format!(
                "expected O(visible) rendered count in 1..256, got {visible}"
            ));
        }

        println!(
            "virtual_list: total_items={total} max_visible_rendered={visible} \
         scroll_passes=4 elapsed_ms={elapsed_ms:.2}"
        );
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    match macos::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn main() -> ExitCode {
    ExitCode::SUCCESS
}
