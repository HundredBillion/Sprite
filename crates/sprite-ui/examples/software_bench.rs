//! Times the CPU renderer on a terminal that fills the window.
//!
//!   cargo run --release -p sprite-ui --example software_bench -- 3024 1964

#[cfg(not(windows))]
fn main() {
    println!("the CPU renderer is for Windows");
}

#[cfg(windows)]
fn main() -> Result<(), String> {
    use sprite_ui::gpu::{AtlasTextureKind, SoftwareGpu};
    use sprite_ui::{
        Bounds, DevicePixels, GpuBackend, GridCellInstance, Point, RetainedGrid, ScaledPixels,
        Size, point, px, size,
    };
    use std::time::Instant;

    const CELL: (usize, usize) = (17, 32);
    const ROUNDS: usize = 200;

    let mut args = std::env::args()
        .skip(1)
        .filter_map(|arg| arg.parse::<i32>().ok());
    let (width, height) = (args.next().unwrap_or(3024), args.next().unwrap_or(1964));
    let (cols, rows) = (width as usize / CELL.0, height as usize / CELL.1);
    let viewport = Size::new(DevicePixels(width), DevicePixels(height));
    let mut gpu = SoftwareGpu::new(viewport, 2.0, None, None);
    println!("{width}x{height}, {cols}x{rows} cells");

    // Strokes with soft edges, covering about as much of a cell as a letter.
    let letter: Vec<u8> = (0..CELL.0 * CELL.1)
        .map(|at| {
            let (x, y) = (at % CELL.0, at / CELL.0);
            let stroke = [90, 255, 255, 90, 0, 0, 0, 0][x % 8];
            if (8..26).contains(&y) { stroke } else { 0 }
        })
        .collect();
    gpu.upload_atlas_tile(
        AtlasTextureKind::Monochrome,
        0,
        point(DevicePixels(0), DevicePixels(0)),
        size(DevicePixels(CELL.0 as i32), DevicePixels(CELL.1 as i32)),
        &letter,
    )
    .map_err(|error| error.to_string())?;

    let text = |seed: usize| -> Vec<GridCellInstance> {
        (0..cols)
            .map(|col| GridCellInstance {
                glyph_rect: if (col + seed).is_multiple_of(5) {
                    [0; 4]
                } else {
                    [0, 0, CELL.0 as u16, CELL.1 as u16]
                },
                fg_rgba: [[220, 235, 250, 255], [240, 160, 90, 255]][(col / 6 + seed) % 2],
                bg_rgba: [18, 22, 30, 255],
                flags: 1 << 8,
                ..Default::default()
            })
            .collect()
    };
    let whole = Bounds::new(
        Point::new(ScaledPixels(0.0), ScaledPixels(0.0)),
        Size::new(ScaledPixels(width as f32), ScaledPixels(height as f32)),
    );
    let cell = Size::new(ScaledPixels(CELL.0 as f32), ScaledPixels(CELL.1 as f32));

    let mut grid = RetainedGrid::new(rows, cols);
    grid.set_cell_size(size(px(CELL.0 as f32), px(CELL.1 as f32)));
    for (name, changed) in [("nothing", 0), ("one row", 1), ("every row", rows)] {
        let mut times = Vec::new();
        for round in 0..ROUNDS {
            for row in 0..changed {
                let row = (rows / 2 + row) % rows;
                grid.set_row(row, (round * rows + row) as u64 + 1, &text(round + row));
            }
            let start = Instant::now();
            gpu.begin_frame(viewport, 2.0);
            gpu.draw_retained_grid_surface(
                whole,
                whole,
                cell,
                grid.row_slots(),
                grid.cells(),
                &grid.overflow_glyphs(),
                grid.decorations(),
                &[],
            );
            gpu.end_frame();
            times.push(start.elapsed().as_secs_f64() * 1e3);
        }
        times.sort_by(f64::total_cmp);
        println!(
            "{name} changes: median {:.2} ms, p95 {:.2} ms, {} pixels drawn",
            times[ROUNDS / 2],
            times[ROUNDS * 95 / 100],
            gpu.last_frame().pixels,
        );
    }
    Ok(())
}
