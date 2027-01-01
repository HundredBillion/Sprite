//! What only this renderer does. `pixel_tests` checks what it draws.

use super::pixel_tests::*;
use super::*;
use crate::geometry::{rgb, size};
use crate::retained::{MutableTexture, RetainedGrid};

pub(super) use super::WgpuGpu as Gpu;

pub(super) fn open(side: u32) -> Gpu {
    Gpu::new_offscreen(side, side, 1.0).expect("a Vulkan GPU")
}

#[test]
fn neighbors_of_one_kind_share_a_draw_call() {
    let mut canvas = Canvas::new();
    canvas.draw(|gpu| {
        for x in 0..32 {
            gpu.draw_quad(&QuadPrimitive {
                clip: area(x as f32, 0.0, 8.0, 8.0),
                ..quad(area(x as f32, 0.0, 1.0, 1.0), rgb(0xffffff))
            });
        }
    });
    assert_eq!(canvas.0.last_frame().draw_calls, 1);
    let image = canvas.0.create_texture(1, 1, &GREEN).expect("texture");
    canvas.draw(|gpu| {
        gpu.draw_quad(&quad(everywhere(), rgb(0xff0000)));
        gpu.draw_sprite(&sprite(image, everywhere()));
        gpu.draw_quad(&quad(everywhere(), rgb(0x0000ff)));
    });
    assert_eq!(canvas.0.last_frame().draw_calls, 3);
}

#[test]
fn a_live_grid_uploads_only_the_rows_that_changed() {
    const ROWS: usize = 8;
    const COLS: usize = 8;
    let row_bytes = COLS * size_of::<GridCellInstance>();
    let mut canvas = Canvas::new();
    let mut grid = RetainedGrid::new(ROWS, COLS);
    for row in 0..ROWS {
        grid.set_row(row, row as u64 + 1, &[cell(BLUE); COLS]);
    }
    canvas.draw(|gpu| draw_live_grid(gpu, &grid));
    let cost = canvas.0.last_frame();
    assert_eq!((cost.grid_bytes, cost.grid_buffers), (ROWS * row_bytes, 1));

    grid.clear_dirty();
    grid.set_row(2, 100, &[cell(RED); COLS]);
    let edited = canvas.draw(|gpu| draw_live_grid(gpu, &grid));
    let cost = canvas.0.last_frame();
    assert_eq!((cost.grid_bytes, cost.grid_buffers), (row_bytes, 0));
    assert_eq!(edited.at(4, 20), RED);
    assert_eq!(edited.at(4, 12), BLUE);

    grid.clear_dirty();
    grid.scroll_up(1);
    grid.set_row(ROWS - 1, 200, &[cell(GREEN); COLS]);
    let scrolled = canvas.draw(|gpu| draw_live_grid(gpu, &grid));
    assert_eq!(canvas.0.last_frame().grid_bytes, row_bytes);
    assert_eq!(scrolled.at(4, 12), RED);
    assert_eq!(scrolled.at(4, 60), GREEN);

    let unchanged = canvas.draw(|gpu| draw_live_grid(gpu, &grid));
    assert_eq!(canvas.0.last_frame().grid_bytes, 0);
    assert_eq!(unchanged, scrolled);

    drop(grid);
    canvas.draw(|_| {});
    assert!(canvas.0.gpu.grids.is_empty());
}

#[test]
fn a_changed_image_uploads_only_its_changed_area() {
    let mut canvas = Canvas::new();
    let budget = VramBudget::default();
    let mut image =
        MutableTexture::create_rgba(&budget, 8, 8, &RED.repeat(64)).expect("mutable texture");
    let show = sprite(image.handle(), area(0.0, 0.0, 8.0, 8.0));
    canvas.draw(|gpu| gpu.draw_sprite(&show));
    assert_eq!(canvas.0.last_frame().texture_bytes, 256);
    image
        .update_region(4, 4, 2, 2, &GREEN.repeat(4))
        .expect("update");
    let pixels = canvas.draw(|gpu| gpu.draw_sprite(&show));
    assert_eq!(canvas.0.last_frame().texture_bytes, 16);
    assert_eq!(pixels.at(1, 1), RED);
    assert_eq!(pixels.at(4, 4), GREEN);
    assert_eq!(pixels.at(6, 6), RED);
    drop(image);
    canvas.draw(|_| {});
    assert!(canvas.0.gpu.textures.is_empty());
}

#[test]
fn frames_are_counted_when_the_gpu_finishes_them() {
    let mut canvas = Canvas::new();
    assert_eq!(canvas.0.completed_frame(), 0);
    for frame in 1..=3 {
        canvas.draw(|gpu| gpu.draw_quad(&quad(everywhere(), rgb(0xffffff))));
        assert_eq!(canvas.0.completed_frame(), frame);
        assert!(canvas.0.last_frame().shown);
    }
}

#[test]
fn a_lost_gpu_is_replaced() {
    let mut canvas = Canvas::new();
    let mut grid = RetainedGrid::new(1, 1);
    grid.set_row(0, 1, &[cell(RED)]);
    let before = canvas.draw(|gpu| draw_live_grid(gpu, &grid));
    canvas.0.create_texture(1, 1, &RED).expect("texture");
    assert!(!canvas.0.recover_lost_device());

    canvas.0.lose_device();
    let side = size(DevicePixels(8), DevicePixels(8));
    assert!(canvas.0.create_texture(1, 1, &RED).is_err());
    assert!(
        canvas
            .0
            .upload_atlas_tile(MONO, 0, Point::default(), side, &[0; 64])
            .is_err()
    );
    canvas
        .0
        .begin_frame(size(DevicePixels(64), DevicePixels(64)), 1.0);
    draw_live_grid(&mut canvas.0, &grid);
    canvas.0.end_frame();

    assert!(canvas.0.recover_lost_device());
    assert!(!canvas.0.recover_lost_device());
    assert_eq!(canvas.0.vram_budget.used_bytes(), 0);
    assert_eq!(canvas.0.completed_frame(), 1);
    let after = canvas.draw(|gpu| draw_live_grid(gpu, &grid));
    assert_eq!(after, before);
    assert_eq!(canvas.0.completed_frame(), 2);
}
