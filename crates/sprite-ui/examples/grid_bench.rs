//! Headless Metal benchmark exercising `RetainedGrid` row indirection, O(1) cell glyph caching,
//! `MonochromeAtlas` tile uploads, wide characters (`col_span = 2`), overflow clusters,
//! and overlay decorations.

use std::process::ExitCode;

#[cfg(target_os = "macos")]
mod macos {
    use std::num::NonZeroU32;
    use std::time::Instant;

    use sprite_ui::gpu::atlas::AtlasGlyphKey;
    use sprite_ui::{
        Bounds, DevicePixels, FontId, GpuBackend, GridCellInstance, GridDecorationInstance,
        MetalGpu, OverflowGlyph, Point, RetainedGrid, ScaledPixels, Size, px, size,
    };

    fn build_sample_row(cols: usize, tag: u8, glyph_rect: [u16; 4]) -> Vec<GridCellInstance> {
        (0..cols)
            .map(|col| {
                let is_wide = col % 16 == 0 && col + 1 < cols;
                let span_flags = if is_wide { 2_u32 << 8 } else { 1_u32 << 8 };
                GridCellInstance {
                    col: col as u16,
                    row_slot: 0,
                    glyph_rect,
                    glyph_offset: [0, 0],
                    fg_rgba: [220, 235, 250, 255],
                    bg_rgba: [18, 22, tag.wrapping_mul(17).max(24), 255],
                    flags: span_flags,
                    reserved: 0,
                }
            })
            .collect()
    }

    pub fn run() -> Result<(), String> {
        const ROWS: usize = 60;
        const COLS: usize = 200;
        const VIEW_W: u32 = 1920;
        const VIEW_H: u32 = 1080;

        let mut gpu = MetalGpu::new_offscreen(VIEW_W, VIEW_H, 2.0)
            .map_err(|err| format!("MetalGpu::new_offscreen failed: {err}"))?;

        let tile_sz = size(DevicePixels(8), DevicePixels(16));
        let mut glyph_bitmap = vec![0_u8; 8 * 16];
        for (idx, px_val) in glyph_bitmap.iter_mut().enumerate() {
            *px_val = if (idx / 8) % 2 == 0 { 220 } else { 140 };
        }
        let tile = gpu
            .atlases_mut()
            .monochrome
            .inner_mut()
            .insert_with_pixels(
                AtlasGlyphKey::new(
                    FontId::from_parts(1, NonZeroU32::MIN),
                    sprite_ui::GlyphId(65),
                    [0, 0],
                    14.0,
                    2.0,
                ),
                1,
                tile_sz,
                &glyph_bitmap,
            )
            .map_err(|err| format!("MonochromeAtlas tile insert failed: {err}"))?;

        let glyph_rect = [
            tile.bounds.origin.x.0 as u16,
            tile.bounds.origin.y.0 as u16,
            tile.bounds.size.width.0 as u16,
            tile.bounds.size.height.0 as u16,
        ];

        let mut grid = RetainedGrid::new(ROWS, COLS);
        grid.set_cell_size(size(px(8.0), px(16.0)));
        for r in 0..ROWS {
            let row_cells = build_sample_row(COLS, (r & 0xFF) as u8, glyph_rect);
            grid.set_row(r, (r + 1) as u64, &row_cells);
        }
        grid.push_overflow_glyph(
            0,
            OverflowGlyph {
                row_slot: 0,
                col: 4,
                glyph_rect,
                glyph_offset: [0, -1],
                fg_rgba: [255, 210, 120, 255],
                flags: 1_u32 << 8,
                reserved: 0,
            },
        );
        grid.push_decoration(GridDecorationInstance {
            bounds: [16.0, 28.0, 240.0, 2.0],
            color_rgba: [120, 200, 255, 255],
            kind: 2,
        });
        grid.clear_dirty();

        let clip = Bounds::new(
            Point::new(ScaledPixels(0.0), ScaledPixels(0.0)),
            Size::new(ScaledPixels(VIEW_W as f32), ScaledPixels(VIEW_H as f32)),
        );
        let bounds = Bounds::new(
            Point::new(ScaledPixels(0.0), ScaledPixels(0.0)),
            Size::new(
                ScaledPixels((COLS as f32) * 8.0),
                ScaledPixels((ROWS as f32) * 16.0),
            ),
        );
        let cell_size = Size::new(ScaledPixels(8.0), ScaledPixels(16.0));
        let viewport = Size::new(DevicePixels(VIEW_W as i32), DevicePixels(VIEW_H as i32));

        let frame_count = if cfg!(debug_assertions) {
            40_u64
        } else {
            240_u64
        };
        let start = Instant::now();
        let mut total_dirty_rows = 0_usize;
        let mut total_upload_bytes = 0_usize;
        let row_bytes = COLS * std::mem::size_of::<GridCellInstance>();

        for frame in 0..frame_count {
            if frame % 2 == 0 {
                // (a) Single-row dirty update.
                let target_row = (frame as usize) % ROWS;
                let row_cells = build_sample_row(COLS, ((frame + 7) & 0xFF) as u8, glyph_rect);
                grid.set_row(target_row, 1000 + frame, &row_cells);
            } else {
                // (b) 1-line scroll via O(rows) row-slot rotation.
                grid.scroll_up(1);
                let bottom_cells = build_sample_row(COLS, ((frame + 13) & 0xFF) as u8, glyph_rect);
                grid.set_row(ROWS - 1, 2000 + frame, &bottom_cells);
            }

            let dirty = grid.dirty_row_count();
            total_dirty_rows += dirty;
            total_upload_bytes += dirty * row_bytes + ROWS * std::mem::size_of::<u32>();

            let overflow = grid.overflow_glyphs();
            gpu.begin_frame(viewport, 2.0);
            gpu.draw_retained_grid_surface(
                bounds,
                clip,
                cell_size,
                grid.row_slots(),
                grid.cells(),
                &overflow,
                grid.decorations(),
                &[],
            );
            gpu.end_frame();
            grid.clear_dirty();
        }
        gpu.wait_idle();

        let elapsed = start.elapsed();
        let ms_per_frame = (elapsed.as_secs_f64() * 1000.0) / (frame_count as f64);
        println!(
            "grid_bench: frames={frame_count} grid={}x{} dirty_rows_total={total_dirty_rows} \
         upload_bytes={total_upload_bytes} elapsed_ms={:.2} ms_per_frame={ms_per_frame:.3} \
         atlas_tiles={}",
            COLS,
            ROWS,
            elapsed.as_secs_f64() * 1000.0,
            gpu.atlas_tile_count(),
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
