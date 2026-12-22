//! Headless Metal streaming example exercising 1080p `MutableTexture` RGBA uploads,
//! `update_region` partial updates, 3-layer `TexturePlacement` compositing, and 1,000
//! texture replacements drained cleanly through `RetirementRing` with zero VRAM leaks.

use std::process::ExitCode;

#[cfg(target_os = "macos")]
mod macos {
    use std::time::Instant;

    use sprite_ui::{
        Bounds, DevicePixels, GpuBackend, GridCellInstance, MetalGpu, MutableTexture, RetainedGrid,
        RetirementRing, ScaledPixels, Size, TextureLayer, TexturePlacement, VramBudget, bounds,
        point, px, size,
    };

    pub fn run() -> Result<(), String> {
        const STREAM_W: u32 = 1920;
        const STREAM_H: u32 = 1080;
        const FRAME_BYTES: usize = (STREAM_W as usize) * (STREAM_H as usize) * 4;

        let budget = VramBudget::new(128 * 1024 * 1024);
        let mut gpu = MetalGpu::new_offscreen(STREAM_W, STREAM_H, 1.0)
            .map_err(|err| format!("MetalGpu::new_offscreen failed: {err}"))?;

        let frame_pixels = vec![0x6A_u8; FRAME_BYTES];
        let patch_pixels = vec![0xEE_u8; 64 * 64 * 4];

        let mut ring: RetirementRing<MutableTexture> = RetirementRing::new();
        let render_frames = if cfg!(debug_assertions) {
            12_u64
        } else {
            60_u64
        };
        let total_replacements = 1_000_u64;

        let grid = RetainedGrid::new(4, 16);
        let clip = Bounds::new(
            point(ScaledPixels(0.0), ScaledPixels(0.0)),
            Size::new(ScaledPixels(STREAM_W as f32), ScaledPixels(STREAM_H as f32)),
        );
        let surface_bounds = clip;
        let cell_size = Size::new(ScaledPixels(8.0), ScaledPixels(16.0));
        let viewport = Size::new(DevicePixels(STREAM_W as i32), DevicePixels(STREAM_H as i32));

        let start = Instant::now();
        let mut uploaded_bytes = 0_usize;

        // Part 1: Stream 1080p RGBA frames + sub-rect update_region + 3-layer Metal compositing.
        for frame_idx in 1..=render_frames {
            let mut tex =
                MutableTexture::create_rgba(&budget, STREAM_W, STREAM_H, &frame_pixels)
                    .map_err(|err| format!("create_rgba failed at frame {frame_idx}: {err}"))?;
            tex.update_region(32, 32, 64, 64, &patch_pixels)
                .map_err(|err| format!("update_region failed at frame {frame_idx}: {err}"))?;
            uploaded_bytes += FRAME_BYTES + patch_pixels.len();

            let placements = [
                TexturePlacement {
                    texture: tex.handle(),
                    layer: TextureLayer::BelowBackground,
                    source_uv: bounds(point(0.0, 0.0), size(0.5, 0.5)),
                    dest_bounds: bounds(point(px(0.0), px(0.0)), size(px(480.0), px(270.0))),
                    clip: None,
                }
                .to_ref(1.0, clip),
                TexturePlacement {
                    texture: tex.handle(),
                    layer: TextureLayer::BelowText,
                    source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
                    dest_bounds: bounds(point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0))),
                    clip: None,
                }
                .to_ref(1.0, clip),
                TexturePlacement {
                    texture: tex.handle(),
                    layer: TextureLayer::AboveText,
                    source_uv: bounds(point(0.25, 0.25), size(0.5, 0.5)),
                    dest_bounds: bounds(point(px(960.0), px(540.0)), size(px(320.0), px(180.0))),
                    clip: None,
                }
                .to_ref(1.0, clip),
            ];

            let cell = GridCellInstance {
                col: 0,
                row_slot: 0,
                glyph_rect: [0, 0, 0, 0],
                glyph_offset: [0, 0],
                fg_rgba: [255, 255, 255, 255],
                bg_rgba: [15, 20, 28, 200],
                flags: 1_u32 << 8,
                reserved: 0,
            };
            let row = vec![cell; 16];
            gpu.begin_frame(viewport, 1.0);
            gpu.draw_retained_grid_surface(
                surface_bounds,
                clip,
                cell_size,
                grid.row_slots(),
                &row,
                &[],
                grid.decorations(),
                &placements,
            );
            gpu.end_frame();

            ring.retire(frame_idx, tex);
            let _reclaimed = ring.reclaim(frame_idx.saturating_sub(3), drop);
        }
        gpu.wait_idle();

        // Part 2: Exercise 1,000 1080p MutableTexture replacements gated by RetirementRing.
        for step in (render_frames + 1)..=(render_frames + total_replacements) {
            let tex = MutableTexture::create_rgba(&budget, STREAM_W, STREAM_H, &frame_pixels)
                .map_err(|err| format!("replacement {step} failed: {err}"))?;
            ring.retire(step, tex);
            let _reclaimed = ring.reclaim(step.saturating_sub(3), drop);
        }
        let _drained = ring.drain_all(drop);
        if budget.used_bytes() != 0 {
            return Err(format!(
                "expected 0 leaked VRAM bytes, found {}",
                budget.used_bytes()
            ));
        }

        let elapsed = start.elapsed();
        let gib_per_sec =
            (uploaded_bytes as f64) / (1024.0 * 1024.0 * 1024.0) / elapsed.as_secs_f64().max(1e-6);
        println!(
            "pixel_canvas: render_frames={render_frames} replacements={total_replacements} \
         uploaded_mib={:.2} throughput_gib_s={gib_per_sec:.2} elapsed_ms={:.2} vram_leaked=0",
            (uploaded_bytes as f64) / (1024.0 * 1024.0),
            elapsed.as_secs_f64() * 1000.0,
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
