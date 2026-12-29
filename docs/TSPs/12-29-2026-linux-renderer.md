# Linux Renderer Technical Spec

> **For agentic workers:** REQUIRED SUB-SKILL: Use dmi-superpowers:subagent-driven-development (recommended) or dmi-superpowers:executing-plans to implement this TSP task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give `sprite-ui` a Linux renderer that draws everything the Metal renderer draws, and that recovers when the GPU is lost.

**Architecture:** `WgpuGpu` implements the existing `GpuBackend` trait with `wgpu` on Vulkan. Draw calls append to one list per kind of shape; `end_frame` uploads the lists and draws them in order. Clipping happens in the shaders, so neighbors with different clips share a draw call. The same code draws into a window or an offscreen image. Linux keeps `HeadlessPlatform`, so nothing visible changes until the window step.

**Tech Stack:** Rust 1.98.1, `wgpu` 31.0.1 on Vulkan, WGSL shaders, Mesa's software Vulkan driver in CI.

PRD: [Run Sprite on Linux with `sprite-ui`](../PRDs/12-29-2026-linux-desktop-backend.md), step 2. Decision: [ADR 0041](../adr/0041-give-linux-its-own-sprite-ui-backend.md).

## Global Constraints

- Implement all of `GpuBackend`: quads, shadows, glyphs, sprites, paths, underlines, the retained grid with overflow glyphs, decorations and texture placements.
- Upload only the grid rows that changed.
- Blend premultiplied linear colors into an sRGB target, as Metal does.
- Glyph atlases hold at most 64 MiB of monochrome and 64 MiB of color pages.
- `completed_frame` reports what the GPU has really finished.
- Prefer the integrated GPU.
- A missing GPU fails the renderer tests; it does not skip them.
- After a GPU loss, cached glyphs return to the same atlas positions, because terminal grids in `sprite-app` remember them.
- New dependencies have permissive licenses, exact version pins and an entry in `DEPENDENCIES.md`.
- macOS behavior does not change. Metal never reports a loss.
- Put the pinned toolchain first: `export PATH=$HOME/.rustup/toolchains/1.98.1-x86_64-unknown-linux-gnu/bin:$PATH`, and check that `rustc -V` prints 1.98.1. Plain `cargo`, and `rustup run 1.98.1 cargo`, are Arch's newer Rust on this laptop.
- Work on the branch `feat/192-linux-renderer`, which starts from `feat/192-linux-fonts`. Push nothing unless the owner asks.

## File Structure

| File | Responsibility |
| --- | --- |
| `crates/sprite-ui/src/gpu/wgpu/mod.rs` | `WgpuGpu`: records a frame, uploads it, draws it, recovers from loss |
| `crates/sprite-ui/src/gpu/wgpu/device.rs` | Opens the GPU; the window or image drawn into |
| `crates/sprite-ui/src/gpu/wgpu/instances.rs` | The data each shader reads, built from Sprite's primitives |
| `crates/sprite-ui/src/gpu/wgpu/pipelines.rs` | One pipeline per kind of shape |
| `crates/sprite-ui/src/gpu/wgpu/shaders/*.wgsl` | The shaders; `common.wgsl` and `atlas.wgsl` are shared |
| `crates/sprite-ui/src/gpu/wgpu/tests.rs` | Draws offscreen and checks the pixels |
| `crates/sprite-ui/src/gpu/mod.rs` | `recover_lost_device`, and the new module |
| `crates/sprite-ui/src/gpu/atlas.rs` | Lists the cached glyphs |
| `crates/sprite-ui/src/window.rs` | Restores glyphs and images after a loss |
| `Cargo.toml`, `crates/sprite-ui/Cargo.toml`, `Cargo.lock` | The dependency |
| `DEPENDENCIES.md`, `THIRD-PARTY-NOTICES.md` | Dependency and license records |
| `.github/workflows/ci.yml` | The software Vulkan driver |
| `docs/PRDs/12-29-2026-linux-desktop-backend.md` | What `Window` does after a loss |

---

### Task 1: The renderer

**Files:**
- Create: `crates/sprite-ui/src/gpu/wgpu/mod.rs`, `device.rs`, `instances.rs`, `pipelines.rs`, `tests.rs` and `shaders/*.wgsl` in the same folder
- Modify: `Cargo.toml`, `crates/sprite-ui/Cargo.toml`, `crates/sprite-ui/src/gpu/mod.rs`
- Test: `crates/sprite-ui/src/gpu/wgpu/tests.rs`, and the `tests` module in `instances.rs`

**Interfaces:**
- Consumes: `GpuBackend` and its primitives from `crate::gpu`; `RetainedGrid`, `MutableTexture` and their registries from `crate::retained`.
- Produces: `sprite_ui::gpu::WgpuGpu` with:
  - `new_offscreen(width: u32, height: u32, scale_factor: f32) -> Result<Self, GpuError>`
  - `new_for_window(window: Arc<dyn wgpu::DisplayAndWindowHandle>, viewport: Size<DevicePixels>, scale_factor: f32) -> Result<Self, GpuError>`, for the window step
  - `last_frame(&self) -> FrameStats`, `gpu_name(&self) -> &str`, `last_error(&self) -> Option<String>`, `wait_idle(&self)`
  - with `test-support`: `readback_offscreen_bgra(&self) -> Result<Vec<u8>, GpuError>`, `lose_device(&self)`
- Produces: `GpuBackend::recover_lost_device(&mut self) -> bool`, `false` by default. `true` means the GPU was opened again and everything uploaded before is gone.

- [x] **Step 1: Prepare the worktree**

```sh
cd /home/hundredbillion/Projects/Sprite/.worktrees/linux-renderer
git submodule update --init
```

- [x] **Step 2: Add the dependency, the module and the trait method**

```diff
diff --git a/Cargo.toml b/Cargo.toml
index e610e10..8574731 100644
--- a/Cargo.toml
+++ b/Cargo.toml
@@ -23,6 +23,7 @@ significant_drop_tightening = "deny"
 
 [workspace.dependencies]
 unicode-script = "=0.5.8"
+wgpu = { version = "=31.0.1", default-features = false, features = ["std", "vulkan", "wgsl"] }
 cosmic-text = { version = "=0.19.0", default-features = false, features = ["std", "swash", "fontconfig"] }
 serde = { version = "=1.0.229", features = ["derive"] }
 async-channel = "=2.5.0"
diff --git a/crates/sprite-ui/Cargo.toml b/crates/sprite-ui/Cargo.toml
index a1d6354..d37e6a7 100644
--- a/crates/sprite-ui/Cargo.toml
+++ b/crates/sprite-ui/Cargo.toml
@@ -42,6 +42,7 @@ objc2-quartz-core = { workspace = true }
 [target.'cfg(target_os = "linux")'.dependencies]
 cosmic-text = { workspace = true }
 unicode-script = { workspace = true }
+wgpu = { workspace = true }
 
 [dev-dependencies]
 proptest = { workspace = true }
diff --git a/crates/sprite-ui/src/gpu/mod.rs b/crates/sprite-ui/src/gpu/mod.rs
index e8f7110..1e88613 100644
--- a/crates/sprite-ui/src/gpu/mod.rs
+++ b/crates/sprite-ui/src/gpu/mod.rs
@@ -482,7 +482,7 @@ impl<T> RetirementRing<T> {
     }
 }
 
-/// Internal GPU backend contract implemented by `TestGpu` (M1c) and `MetalGpu` (M2).
+/// Internal GPU backend contract implemented by `TestGpu` (M1c), `MetalGpu` (M2) and `WgpuGpu`.
 pub trait GpuBackend {
     /// Begins recording commands for a frame of `viewport` size at `scale_factor`.
     fn begin_frame(&mut self, viewport: Size<DevicePixels>, scale_factor: f32);
@@ -651,6 +651,14 @@ pub trait GpuBackend {
         0
     }
 
+    /// Opens the GPU again if it was lost, and returns `true` if it did.
+    ///
+    /// Everything uploaded before is then gone: atlas tiles must be uploaded
+    /// again, and textures from [`Self::create_texture`] no longer exist.
+    fn recover_lost_device(&mut self) -> bool {
+        false
+    }
+
     /// Returns primitives recorded in the current/last frame for headless visual assertions.
     #[cfg(any(test, feature = "test-support"))]
     fn drawn_primitives(&self) -> &[DrawnPrimitive] {
@@ -662,6 +670,9 @@ pub mod atlas;
 #[cfg(target_os = "macos")]
 pub mod metal;
 
+#[cfg(target_os = "linux")]
+pub mod wgpu;
+
 #[cfg(any(test, feature = "test-support"))]
 pub mod test_gpu;
 
@@ -669,6 +680,8 @@ pub mod test_gpu;
 pub use metal::MetalGpu;
 #[cfg(any(test, feature = "test-support"))]
 pub use test_gpu::TestGpu;
+#[cfg(target_os = "linux")]
+pub use wgpu::WgpuGpu;
 
 #[cfg(test)]
 mod tests {
```

- [x] **Step 3: Write the tests**

They need a Vulkan GPU, real or software.

`crates/sprite-ui/src/gpu/wgpu/tests.rs`:

```rust
//! Draws offscreen and checks the pixels that come back.

use super::*;
use crate::geometry::{
    Background, BorderStyle, Corners, Edges, Hsla, bounds, linear_color_stop, linear_gradient,
    point, rgb, size,
};
use crate::gpu::{AtlasTextureId, AtlasTile, PathVertex as PathPoint};
use crate::retained::{MutableTexture, RetainedGrid};

const WHITE: [u8; 4] = [255; 4];
const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const NONE: [u8; 4] = [0; 4];

fn area(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
    bounds(
        point(ScaledPixels(x), ScaledPixels(y)),
        size(ScaledPixels(width), ScaledPixels(height)),
    )
}

/// A 64 by 64 image to draw into.
struct Canvas(WgpuGpu);

const SIDE: u32 = 64;

impl Canvas {
    fn new() -> Self {
        Self(WgpuGpu::new_offscreen(SIDE, SIDE, 1.0).expect("a Vulkan GPU"))
    }

    fn draw(&mut self, draw: impl FnOnce(&mut WgpuGpu)) -> Pixels {
        let side = DevicePixels(SIDE as i32);
        self.0.begin_frame(size(side, side), 1.0);
        draw(&mut self.0);
        self.0.end_frame();
        Pixels(self.0.readback_offscreen_bgra().expect("readback"))
    }
}

#[derive(PartialEq, Eq, Debug)]
struct Pixels(Vec<u8>);

impl Pixels {
    /// The RGBA color at `(x, y)`.
    fn at(&self, x: usize, y: usize) -> [u8; 4] {
        let start = (y * SIDE as usize + x) * 4;
        [
            self.0[start + 2],
            self.0[start + 1],
            self.0[start],
            self.0[start + 3],
        ]
    }

    #[track_caller]
    fn assert_near(&self, x: usize, y: usize, expected: [u8; 4], tolerance: u8) {
        let actual = self.at(x, y);
        let near = actual
            .iter()
            .zip(&expected)
            .all(|(a, b)| a.abs_diff(*b) <= tolerance);
        assert!(near, "({x}, {y}) is {actual:?}, expected {expected:?}");
    }
}

fn everywhere() -> Bounds<ScaledPixels> {
    area(0.0, 0.0, SIDE as f32, SIDE as f32)
}

fn quad(bounds: Bounds<ScaledPixels>, background: impl Into<Background>) -> QuadPrimitive {
    QuadPrimitive {
        bounds,
        clip: everywhere(),
        corner_radii: Corners::default(),
        border_widths: Edges::default(),
        background: background.into(),
        border_color: Hsla::default(),
        border_style: BorderStyle::Solid,
    }
}

fn whole_image() -> Bounds<f32> {
    bounds(point(0.0, 0.0), size(1.0, 1.0))
}

fn sprite(texture: TextureId, bounds: Bounds<ScaledPixels>) -> SpritePrimitive {
    SpritePrimitive {
        bounds,
        clip: everywhere(),
        texture,
        source_uv: whole_image(),
        opacity: 1.0,
    }
}

fn triangle(corners: [(f32, f32); 3], color: u32) -> PathPrimitive {
    PathPrimitive {
        bounds: everywhere(),
        clip: everywhere(),
        vertices: corners
            .into_iter()
            .map(|(x, y)| PathPoint {
                position: point(ScaledPixels(x), ScaledPixels(y)),
            })
            .collect(),
        color: rgb(color).into(),
    }
}

/// Uploads an 8 by 8 tile of one value and returns it.
fn tile(gpu: &mut WgpuGpu, kind: AtlasTextureKind, page: u16, x: i32, pixel: &[u8]) -> AtlasTile {
    let origin = point(DevicePixels(x), DevicePixels(0));
    let side = size(DevicePixels(8), DevicePixels(8));
    gpu.upload_atlas_tile(kind, page, origin, side, &pixel.repeat(64))
        .expect("upload");
    let texture_id = AtlasTextureId {
        index: page.into(),
        kind,
    };
    AtlasTile::new(texture_id, 1, 0, bounds(origin, side))
}

fn glyph(tile: AtlasTile, bounds: Bounds<ScaledPixels>, color: u32) -> GlyphPrimitive {
    GlyphPrimitive {
        bounds,
        clip: everywhere(),
        tile,
        color: rgb(color).into(),
    }
}

fn cell(background: [u8; 4]) -> GridCellInstance {
    GridCellInstance {
        fg_rgba: WHITE,
        bg_rgba: background,
        ..Default::default()
    }
}

const MONO: AtlasTextureKind = AtlasTextureKind::Monochrome;
const COLOR: AtlasTextureKind = AtlasTextureKind::Polychrome;
const POLYCHROME_FLAG: u32 = 1 << 10;

fn cell_size() -> Size<ScaledPixels> {
    size(ScaledPixels(8.0), ScaledPixels(8.0))
}

fn draw_live_grid(gpu: &mut WgpuGpu, grid: &RetainedGrid) {
    gpu.draw_retained_grid_retained(
        grid.id(),
        everywhere(),
        everywhere(),
        cell_size(),
        grid.row_slots(),
        grid.cells(),
        grid.slot_generations(),
        &grid.overflow_glyphs(),
        grid.decorations(),
        &[],
    );
}

#[test]
fn srgb_colors_come_back_unchanged() {
    let pixels = Canvas::new().draw(|gpu| {
        gpu.draw_quad(&quad(area(0.0, 0.0, 16.0, 64.0), rgb(0x4080c0)));
        gpu.draw_path(&triangle(
            [(16.0, 0.0), (48.0, 0.0), (16.0, 64.0)],
            0x804020,
        ));
        gpu.draw_retained_grid_surface(
            area(48.0, 0.0, 8.0, 8.0),
            everywhere(),
            cell_size(),
            &[0],
            &[cell([0x30, 0x70, 0xb0, 0xff])],
            &[],
            &[],
            &[],
        );
    });
    pixels.assert_near(8, 8, [0x40, 0x80, 0xc0, 255], 1);
    pixels.assert_near(20, 8, [0x80, 0x40, 0x20, 255], 1);
    pixels.assert_near(52, 4, [0x30, 0x70, 0xb0, 255], 1);
    assert_eq!(pixels.at(60, 60), NONE);
}

#[test]
fn half_transparent_colors_blend_in_linear_light() {
    let mut canvas = Canvas::new();
    let straight = canvas
        .0
        .create_texture(1, 1, &[255, 0, 0, 128])
        .expect("texture");
    // Color glyphs are premultiplied, and half of full red is 188 in sRGB.
    let premultiplied = tile(&mut canvas.0, COLOR, 0, 0, &[188, 0, 0, 128]);
    let pixels = canvas.draw(|gpu| {
        gpu.draw_quad(&quad(everywhere(), rgb(0x0000ff)));
        let mut red = Hsla::from(rgb(0xff0000));
        red.a = 0.5;
        gpu.draw_quad(&quad(area(0.0, 0.0, 16.0, 16.0), red));
        gpu.draw_sprite(&sprite(straight, area(16.0, 0.0, 16.0, 16.0)));
        gpu.draw_glyph(&glyph(premultiplied, area(32.0, 0.0, 8.0, 8.0), 0xffffff));
    });
    for x in [8, 24, 36] {
        pixels.assert_near(x, 4, [188, 0, 188, 255], 2);
    }
}

#[test]
fn quads_have_rounded_corners_and_borders() {
    let pixels = Canvas::new().draw(|gpu| {
        gpu.draw_quad(&QuadPrimitive {
            corner_radii: Corners::all(ScaledPixels(12.0)),
            border_widths: Edges::all(ScaledPixels(4.0)),
            border_color: rgb(0xff0000).into(),
            ..quad(area(8.0, 8.0, 48.0, 48.0), rgb(0x0000ff))
        });
    });
    assert_eq!(pixels.at(9, 9), NONE);
    pixels.assert_near(32, 10, RED, 1);
    pixels.assert_near(54, 32, RED, 1);
    pixels.assert_near(32, 32, BLUE, 1);
}

#[test]
fn a_dashed_border_has_gaps_that_show_the_background() {
    let pixels = Canvas::new().draw(|gpu| {
        gpu.draw_quad(&QuadPrimitive {
            border_widths: Edges::all(ScaledPixels(2.0)),
            border_color: rgb(0xff0000).into(),
            border_style: BorderStyle::Dashed,
            ..quad(everywhere(), rgb(0x0000ff))
        });
    });
    let edge: Vec<_> = (8..56).map(|x| pixels.at(x, 0)).collect();
    assert!(edge.contains(&RED));
    assert!(edge.contains(&BLUE));
}

#[test]
fn a_gradient_runs_from_the_first_color_to_the_second() {
    let pixels = Canvas::new().draw(|gpu| {
        let gradient = linear_gradient(
            90.0,
            linear_color_stop(rgb(0xff0000), 0.0),
            linear_color_stop(rgb(0x0000ff), 1.0),
        );
        gpu.draw_quad(&quad(everywhere(), gradient));
    });
    pixels.assert_near(0, 32, RED, 4);
    pixels.assert_near(63, 32, BLUE, 4);
    pixels.assert_near(32, 32, [127, 0, 128, 255], 4);
}

#[test]
fn a_shadow_fades_out() {
    let pixels = Canvas::new().draw(|gpu| {
        gpu.draw_shadow(&ShadowPrimitive {
            bounds: area(20.0, 20.0, 24.0, 24.0),
            clip: everywhere(),
            corner_radii: Corners::all(ScaledPixels(4.0)),
            color: rgb(0x000000).into(),
            blur_radius: ScaledPixels(4.0),
        });
    });
    let alpha = |x| pixels.at(x, 32)[3];
    assert!(alpha(32) >= 245, "center {}", alpha(32));
    assert!((80..180).contains(&alpha(44)), "edge {}", alpha(44));
    assert!((10..alpha(44)).contains(&alpha(47)), "halo {}", alpha(47));
    assert_eq!(alpha(62), 0);
}

#[test]
fn underlines_are_straight_or_wavy() {
    let underline = |y, wavy| UnderlinePrimitive {
        bounds: area(0.0, y, 64.0, 8.0),
        clip: everywhere(),
        color: rgb(0xff0000).into(),
        thickness: ScaledPixels(2.0),
        wavy,
    };
    let pixels = Canvas::new().draw(|gpu| {
        gpu.draw_underline(&underline(0.0, false));
        gpu.draw_underline(&underline(16.0, true));
    });
    assert_eq!(pixels.at(32, 0), RED);
    assert_eq!(pixels.at(32, 7), RED);
    let wave: usize = (16..24)
        .flat_map(|y| (0..64).map(move |x| (x, y)))
        .filter(|(x, y)| pixels.at(*x, *y)[3] > 128)
        .count();
    assert!((64..256).contains(&wave), "{wave} of 512 pixels are lit");
}

#[test]
fn everything_is_clipped() {
    let clip = area(16.0, 16.0, 16.0, 16.0);
    let mut canvas = Canvas::new();
    let letter = tile(&mut canvas.0, MONO, 0, 0, &[255]);
    let image = canvas.0.create_texture(1, 1, &WHITE).expect("texture");
    let draws: [&dyn Fn(&mut WgpuGpu); 6] = [
        &|gpu| {
            gpu.draw_quad(&QuadPrimitive {
                clip,
                ..quad(everywhere(), rgb(0xffffff))
            });
        },
        &|gpu| {
            gpu.draw_glyph(&GlyphPrimitive {
                clip,
                ..glyph(letter, everywhere(), 0xffffff)
            });
        },
        &|gpu| {
            gpu.draw_sprite(&SpritePrimitive {
                clip,
                ..sprite(image, everywhere())
            });
        },
        &|gpu| {
            gpu.draw_path(&PathPrimitive {
                clip,
                ..triangle([(0.0, 0.0), (128.0, 0.0), (0.0, 128.0)], 0xffffff)
            });
        },
        &|gpu| {
            gpu.draw_underline(&UnderlinePrimitive {
                bounds: everywhere(),
                clip,
                color: rgb(0xffffff).into(),
                thickness: ScaledPixels(64.0),
                wavy: false,
            });
        },
        &|gpu| {
            gpu.draw_retained_grid_surface(
                everywhere(),
                clip,
                size(ScaledPixels(64.0), ScaledPixels(64.0)),
                &[0],
                &[cell(WHITE)],
                &[],
                &[],
                &[],
            );
        },
    ];
    for (index, draw) in draws.iter().enumerate() {
        let pixels = canvas.draw(draw);
        for (x, y) in [(16, 16), (31, 31)] {
            assert_eq!(pixels.at(x, y), WHITE, "draw {index} at ({x}, {y})");
        }
        for (x, y) in [(15, 16), (16, 15), (32, 31), (31, 32)] {
            assert_eq!(pixels.at(x, y), NONE, "draw {index} at ({x}, {y})");
        }
    }
}

#[test]
fn later_draws_cover_earlier_ones_of_another_kind() {
    let mut canvas = Canvas::new();
    let image = canvas.0.create_texture(1, 1, &GREEN).expect("texture");
    let pixels = canvas.draw(|gpu| {
        gpu.draw_quad(&quad(everywhere(), rgb(0xff0000)));
        gpu.draw_sprite(&sprite(image, area(0.0, 0.0, 32.0, 32.0)));
        gpu.draw_quad(&quad(area(0.0, 0.0, 16.0, 16.0), rgb(0x0000ff)));
    });
    assert_eq!(pixels.at(8, 8), BLUE);
    assert_eq!(pixels.at(24, 24), GREEN);
    assert_eq!(pixels.at(48, 48), RED);
    assert_eq!(canvas.0.last_frame().draw_calls, 3);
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
}

#[test]
fn the_atlas_keeps_its_glyphs_when_it_grows() {
    let mut canvas = Canvas::new();
    let first = tile(&mut canvas.0, MONO, 0, 0, &[255]);
    let later = tile(&mut canvas.0, MONO, 2, 8, &[255]);
    let beside = tile(&mut canvas.0, MONO, 0, 8, &[255]);
    let pixels = canvas.draw(|gpu| {
        for (index, tile) in [first, later, beside].into_iter().enumerate() {
            let place = area(index as f32 * 8.0, 0.0, 8.0, 8.0);
            gpu.draw_glyph(&glyph(tile, place, 0xffffff));
        }
    });
    for x in [4, 12, 20] {
        assert_eq!(pixels.at(x, 4), WHITE);
    }
    let side = size(DevicePixels(8), DevicePixels(8));
    for (kind, page, bytes) in [(MONO, 64, 64), (COLOR, 16, 256)] {
        let refused =
            canvas
                .0
                .upload_atlas_tile(kind, page, Point::default(), side, &vec![0; bytes]);
        assert_eq!(refused, Err(GpuError::OutOfBoundsRegion));
    }
}

#[test]
fn a_grid_draws_images_backgrounds_glyphs_and_lines_in_order() {
    let mut canvas = Canvas::new();
    let letter = tile(&mut canvas.0, MONO, 0, 0, &[255]);
    let emoji = tile(&mut canvas.0, COLOR, 0, 0, &GREEN);
    let image = canvas.0.create_texture(1, 1, &BLUE).expect("texture");
    let glyph_cell = |tile: AtlasTile, flags| GridCellInstance {
        glyph_rect: [tile.bounds.origin.x.0 as u16, 0, 8, 4],
        flags,
        ..cell(NONE)
    };
    // Row 0 is stored in slot 1 and row 1 in slot 0.
    let cells = [
        cell(NONE),
        cell(NONE),
        cell(NONE),
        glyph_cell(letter, 0),
        glyph_cell(emoji, POLYCHROME_FLAG),
        cell(RED),
    ];
    let over = OverflowGlyph {
        row_slot: 0,
        col: 2,
        glyph_rect: [0, 0, 8, 8],
        glyph_offset: [-4, 0],
        fg_rgba: RED,
        flags: 0,
        reserved: 0,
    };
    let line = GridDecorationInstance {
        bounds: [0.0, 6.0, 24.0, 2.0],
        color_rgba: BLUE,
        kind: 0,
    };
    let placement = |layer, x, y| TexturePlacementRef {
        texture: image,
        layer,
        source_uv: whole_image(),
        dest_bounds: area(x, y, 4.0, 4.0),
        clip: everywhere(),
    };
    let pixels = canvas.draw(|gpu| {
        gpu.draw_retained_grid_surface(
            area(0.0, 0.0, 24.0, 16.0),
            everywhere(),
            cell_size(),
            &[1, 0],
            &cells,
            &[over],
            &[line],
            &[
                placement(TextureLayer::BelowBackground, 16.0, 0.0),
                placement(TextureLayer::BelowText, 0.0, 0.0),
                placement(TextureLayer::BelowText, 20.0, 0.0),
                placement(TextureLayer::AboveText, 8.0, 0.0),
            ],
        );
    });
    assert_eq!(pixels.at(2, 2), WHITE, "text covers an image below text");
    assert_eq!(pixels.at(10, 2), BLUE, "an image above text covers it");
    assert_eq!(pixels.at(14, 2), GREEN, "color glyphs keep their color");
    assert_eq!(pixels.at(18, 2), RED, "a background covers an image below");
    assert_eq!(pixels.at(22, 2), BLUE, "an image below text covers it");
    assert_eq!(pixels.at(4, 7), BLUE, "lines are drawn");
    assert_eq!(pixels.at(14, 12), NONE, "a glyph stays in its cell");
    assert_eq!(pixels.at(18, 12), RED, "overflow glyphs follow their row");
}

#[test]
fn grid_lines_have_the_shape_of_their_kind() {
    let line = |kind: u32| GridDecorationInstance {
        bounds: [0.0, kind as f32 * 8.0, 64.0, 8.0],
        color_rgba: WHITE,
        kind,
    };
    let lines: Vec<_> = (0..8).map(line).collect();
    let pixels = Canvas::new().draw(|gpu| {
        gpu.draw_retained_grid_surface(
            everywhere(),
            everywhere(),
            cell_size(),
            &[],
            &[],
            &[],
            &lines,
            &[],
        );
    });
    let lit = |kind: usize| {
        (kind * 8..kind * 8 + 8)
            .flat_map(|y| (0..64).map(move |x| (x, y)))
            .filter(|(x, y)| pixels.at(*x, *y)[3] > 128)
            .count()
    };
    for solid in [0, 5, 6] {
        assert_eq!(lit(solid), 512, "kind {solid}");
    }
    // Two 2-pixel bands, a wave, half of each period, 65% of it, and an outline.
    assert_eq!(pixels.at(32, 12), NONE);
    assert_eq!(pixels.at(32, 60), NONE);
    assert_eq!(pixels.at(0, 60), WHITE);
    for (kind, expected) in [(1, 250..330), (2, 64..200), (3, 230..280), (4, 300..370)] {
        assert!(expected.contains(&lit(kind)), "kind {kind}: {}", lit(kind));
    }
    // The 1.6 pixel outline covers two pixels on each side.
    assert_eq!(lit(7), 512 - 60 * 4);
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
fn textures_are_checked_and_counted() {
    let mut canvas = Canvas::new();
    let gpu = &mut canvas.0;
    let max = gpu.max_texture_dimension();
    assert!(matches!(
        gpu.create_texture(max + 1, 1, &[]),
        Err(GpuError::InvalidDimensions { .. })
    ));
    assert!(matches!(
        gpu.create_texture(2, 2, &[0; 15]),
        Err(GpuError::PixelBufferMismatch { .. })
    ));
    let id = gpu.create_texture(2, 2, &RED.repeat(4)).expect("texture");
    assert_eq!(gpu.vram_budget.used_bytes(), 16);
    assert_eq!(
        gpu.update_texture(id, 1, 0, 2, 1, &[0; 8]),
        Err(GpuError::OutOfBoundsRegion)
    );
    gpu.update_texture(id, 1, 0, 1, 2, &GREEN.repeat(2))
        .expect("update");
    let pixels = canvas.draw(|gpu| gpu.draw_sprite(&sprite(id, everywhere())));
    assert_eq!(pixels.at(2, 32), RED);
    assert_eq!(pixels.at(61, 32), GREEN);
    let gpu = &mut canvas.0;
    gpu.retire_texture(id);
    assert_eq!(gpu.vram_budget.used_bytes(), 0);
    assert_eq!(
        gpu.update_texture(id, 0, 0, 1, 1, &RED),
        Err(GpuError::InvalidTexture(id))
    );
    canvas.draw(|gpu| gpu.draw_sprite(&sprite(id, everywhere())));
}

#[test]
fn unusable_numbers_draw_nothing() {
    let pixels = Canvas::new().draw(|gpu| {
        for bad in [f32::NAN, f32::INFINITY, 0.0, -4.0] {
            gpu.draw_quad(&quad(area(0.0, 0.0, bad, 8.0), rgb(0xffffff)));
            gpu.draw_path(&triangle([(bad, bad), (bad, 9.0), (bad, 0.0)], 0xffffff));
            gpu.draw_retained_grid_surface(
                everywhere(),
                everywhere(),
                size(ScaledPixels(bad), ScaledPixels(8.0)),
                &[0],
                &[cell(WHITE)],
                &[],
                &[],
                &[],
            );
        }
        // A slot and an atlas page that do not exist.
        gpu.draw_retained_grid_surface(
            everywhere(),
            everywhere(),
            cell_size(),
            &[u32::MAX],
            &[GridCellInstance {
                glyph_rect: [0, 0, 8, 8],
                flags: 0xff,
                ..cell(NONE)
            }],
            &[],
            &[],
            &[],
        );
    });
    assert!(pixels.0.iter().all(|byte| *byte == 0));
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
```

- [x] **Step 4: Run them and see them fail**

Create `crates/sprite-ui/src/gpu/wgpu/mod.rs` with only these lines:

```text
#[cfg(test)]
mod tests;
```

Run: `cargo test -p sprite-ui --lib gpu::wgpu`

Expected: FAIL to compile, with `WgpuGpu` and the types it uses not found.

- [x] **Step 5: Write the shaders**

Shapes are strips of four vertices, except paths, which are triangles. The color and text math follows `gpu/metal/shaders/common.metal`.

`crates/sprite-ui/src/gpu/wgpu/shaders/common.wgsl`:

```wgsl
// Shared by every pipeline. The color and text math follows
// ../../metal/shaders/common.metal; change both together.

struct Frame {
    viewport: vec2<f32>,
    text_contrast: f32,
    pad: f32,
    text_gamma: vec4<f32>,
}

@group(0) @binding(0) var<uniform> frame: Frame;

const PI: f32 = 3.14159265;
const NOWHERE: vec4<f32> = vec4<f32>(2.0, 2.0, 0.0, 1.0);

// Corners of a triangle strip.
fn unit_corner(vertex: u32) -> vec2<f32> {
    return vec2<f32>(f32(vertex & 1u), f32(vertex >> 1u));
}

fn to_clip_space(position: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(position / frame.viewport * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
}

// `rect` is left, top, width, height.
fn inside(position: vec2<f32>, rect: vec4<f32>) -> bool {
    return all(position >= rect.xy) && all(position < rect.xy + rect.zw);
}

fn srgb_to_linear(color: vec3<f32>) -> vec3<f32> {
    let c = clamp(color, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

fn hsla_to_srgb(hsla: vec4<f32>) -> vec4<f32> {
    let h = (max(hsla.x, 0.0) % 1.0) * 6.0;
    let s = clamp(hsla.y, 0.0, 1.0);
    let l = clamp(hsla.z, 0.0, 1.0);
    let c = (1.0 - abs(2.0 * l - 1.0)) * s;
    let x = c * (1.0 - abs(h % 2.0 - 1.0));
    var rgb: vec3<f32>;
    switch u32(h) {
        case 0u: { rgb = vec3<f32>(c, x, 0.0); }
        case 1u: { rgb = vec3<f32>(x, c, 0.0); }
        case 2u: { rgb = vec3<f32>(0.0, c, x); }
        case 3u: { rgb = vec3<f32>(0.0, x, c); }
        case 4u: { rgb = vec3<f32>(x, 0.0, c); }
        default: { rgb = vec3<f32>(c, 0.0, x); }
    }
    return vec4<f32>(rgb + (l - c * 0.5), clamp(hsla.w, 0.0, 1.0));
}

fn premultiplied(srgb: vec4<f32>) -> vec4<f32> {
    return vec4<f32>(srgb_to_linear(srgb.rgb) * srgb.a, srgb.a);
}

fn hsla_to_premultiplied(hsla: vec4<f32>) -> vec4<f32> {
    return premultiplied(hsla_to_srgb(hsla));
}

fn srgb_to_oklab(color: vec4<f32>) -> vec4<f32> {
    let rgb = srgb_to_linear(color.rgb);
    let lms = pow(max(vec3<f32>(
        dot(rgb, vec3<f32>(0.4122214708, 0.5363325363, 0.0514459929)),
        dot(rgb, vec3<f32>(0.2119034982, 0.6806995451, 0.1073969566)),
        dot(rgb, vec3<f32>(0.0883024619, 0.2817188376, 0.6299787005)),
    ), vec3<f32>(0.0)), vec3<f32>(1.0 / 3.0));
    return vec4<f32>(
        dot(lms, vec3<f32>(0.2104542553, 0.7936177850, -0.0040720468)),
        dot(lms, vec3<f32>(1.9779984951, -2.4285922050, 0.4505937099)),
        dot(lms, vec3<f32>(0.0259040371, 0.7827717662, -0.8086757660)),
        color.a,
    );
}

fn oklab_to_linear(lab: vec4<f32>) -> vec4<f32> {
    let root = vec3<f32>(
        dot(lab.xyz, vec3<f32>(1.0, 0.3963377774, 0.2158037573)),
        dot(lab.xyz, vec3<f32>(1.0, -0.1055613458, -0.0638541728)),
        dot(lab.xyz, vec3<f32>(1.0, -0.0894841775, -1.2914855480)),
    );
    let lms = root * root * root;
    return vec4<f32>(max(vec3<f32>(
        dot(lms, vec3<f32>(4.0767416621, -3.3077115913, 0.2309699292)),
        dot(lms, vec3<f32>(-1.2684380046, 2.6097574011, -0.3413193965)),
        dot(lms, vec3<f32>(-0.0041960863, -0.7034186147, 1.7076147010)),
    ), vec3<f32>(0.0)), lab.a);
}

// Adjusts glyph coverage for the text color.
fn text_coverage(coverage: f32, rgb: vec3<f32>) -> f32 {
    let g = frame.text_gamma;
    let brightness = dot(rgb, vec3<f32>(0.30, 0.59, 0.11));
    let contrast = frame.text_contrast * clamp(4.0 * (0.75 - brightness), 0.0, 1.0);
    let contrasted = coverage * (contrast + 1.0) / max(coverage * contrast + 1.0, 1e-5);
    let correction = (g.x * brightness + g.y) * contrasted + (g.z * brightness + g.w);
    return clamp(contrasted + contrasted * (1.0 - contrasted) * correction, 0.0, 1.0);
}

// Distance from `position` to a wave along the middle of a `height` tall box.
fn wave_alpha(position: vec2<f32>, height: f32, thickness: f32) -> f32 {
    let st = position / height - vec2<f32>(0.0, 0.5);
    let frequency = PI * 2.0 * thickness / height;
    let amplitude = thickness * 0.8 / height;
    let wave = sin(st.x * frequency) * amplitude;
    let slope = cos(st.x * frequency) * amplitude * frequency;
    let distance = (st.y - wave) / sqrt(1.0 + slope * slope) * height;
    return clamp(0.5 - (abs(distance) - thickness * 0.5), 0.0, 1.0);
}

// `radii` is top left, top right, bottom right, bottom left.
fn pick_corner_radius(from_center: vec2<f32>, radii: vec4<f32>) -> f32 {
    if from_center.x < 0.0 {
        return select(radii.w, radii.x, from_center.y < 0.0);
    }
    return select(radii.z, radii.y, from_center.y < 0.0);
}

fn rounded_distance(from_corner_center: vec2<f32>, radius: f32) -> f32 {
    let outside = max(from_corner_center.x, from_corner_center.y);
    if radius <= 0.0 {
        return outside;
    }
    return length(max(from_corner_center, vec2<f32>(0.0))) + min(outside, 0.0) - radius;
}
```

`crates/sprite-ui/src/gpu/wgpu/shaders/quad.wgsl`:

```wgsl
struct Quad {
    bounds: vec4<f32>,
    clip: vec4<f32>,
    corner_radii: vec4<f32>,
    border_widths: vec4<f32>,
    background: u32,
    color_space: u32,
    border_style: u32,
    angle_or_pattern: f32,
    solid: vec4<f32>,
    stop0: vec4<f32>,
    stop1: vec4<f32>,
    border: vec4<f32>,
    stop0_at: f32,
    stop1_at: f32,
    pad: vec2<f32>,
}

const GRADIENT: u32 = 1u;
const STRIPES: u32 = 2u;
const OKLAB: u32 = 1u;
const DASHED: u32 = 1u;

@group(0) @binding(1) var<storage, read> quads: array<Quad>;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) index: u32,
    @location(1) @interpolate(flat) solid: vec4<f32>,
    @location(2) @interpolate(flat) border: vec4<f32>,
    @location(3) @interpolate(flat) stop0: vec4<f32>,
    @location(4) @interpolate(flat) stop1: vec4<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Varying {
    let quad = quads[index];
    var out: Varying;
    out.position = to_clip_space(quad.bounds.xy + unit_corner(corner) * quad.bounds.zw);
    out.index = index;
    out.solid = hsla_to_premultiplied(quad.solid);
    out.border = hsla_to_premultiplied(quad.border);
    out.stop0 = hsla_to_srgb(quad.stop0);
    out.stop1 = hsla_to_srgb(quad.stop1);
    if quad.color_space == OKLAB {
        out.stop0 = srgb_to_oklab(out.stop0);
        out.stop1 = srgb_to_oklab(out.stop1);
    }
    return out;
}

fn gradient(in: Varying, quad: Quad, from_center: vec2<f32>) -> vec4<f32> {
    let size = quad.bounds.zw;
    let angle = (quad.angle_or_pattern % 360.0 - 90.0) * (PI / 180.0);
    var direction = vec2<f32>(cos(angle), sin(angle));
    if size.x > size.y {
        direction.y *= size.y / size.x;
    } else {
        direction.x *= size.x / size.y;
    }
    var t = dot(from_center, direction) / max(length(direction), 1e-5);
    if abs(direction.x) > abs(direction.y) {
        t = t / size.x + 0.5;
    } else {
        t = t / size.y + 0.5;
    }
    let span = quad.stop1_at - quad.stop0_at;
    if abs(span) > 1e-5 {
        t = (t - quad.stop0_at) / span;
    }
    let mixed = mix(in.stop0, in.stop1, clamp(t, 0.0, 1.0));
    if quad.color_space == OKLAB {
        let linear = oklab_to_linear(mixed);
        return vec4<f32>(linear.rgb * linear.a, linear.a);
    }
    return premultiplied(mixed);
}

fn stripes(quad: Quad, from_origin: vec2<f32>) -> f32 {
    let encoded = max(quad.angle_or_pattern, 1.0);
    let width = max(encoded / 65535.0 / 255.0, 1.0);
    let height = width + max(encoded % 65535.0 / 255.0, 1.0);
    let diagonal = sin(PI * 0.25);
    let period = max(height * diagonal, 1e-4);
    let offset = abs(diagonal * (from_origin.x - from_origin.y)) % period;
    let distance = min(offset, period - offset) - period * (width / height) * 0.5;
    return clamp(0.5 - distance, 0.0, 1.0);
}

fn inner_distance(corner_to_point: vec2<f32>, corner_center_to_point: vec2<f32>, border: vec2<f32>, radius: f32, outer: f32) -> f32 {
    let straight = corner_to_point + border;
    if corner_center_to_point.x <= 0.0 || corner_center_to_point.y <= 0.0 {
        return -max(straight.x, straight.y);
    }
    if straight.x > 0.0 || straight.y > 0.0 {
        return -1.0;
    }
    if border.x == border.y {
        return -(outer + border.x);
    }
    let radii = max(vec2<f32>(radius) - border, vec2<f32>(0.0));
    if radii.x <= 0.0 || radii.y <= 0.0 {
        return -max(corner_center_to_point.x, corner_center_to_point.y);
    }
    let scaled = max(corner_center_to_point, vec2<f32>(0.0)) / max(radii, vec2<f32>(1e-4));
    return -(length(scaled) - 1.0) * min(radii.x, radii.y);
}

@fragment
fn fragment(in: Varying) -> @location(0) vec4<f32> {
    let quad = quads[in.index];
    if !inside(in.position.xy, quad.clip) {
        return vec4<f32>(0.0);
    }
    let from_origin = in.position.xy - quad.bounds.xy;
    let half_size = quad.bounds.zw * 0.5;
    let from_center = from_origin - half_size;

    var color = in.solid;
    if quad.background == GRADIENT {
        color = gradient(in, quad, from_center);
    } else if quad.background == STRIPES {
        color *= stripes(quad, from_origin);
    }

    let radii = clamp(quad.corner_radii, vec4<f32>(0.0), vec4<f32>(min(half_size.x, half_size.y)));
    let widths = max(quad.border_widths, vec4<f32>(0.0));
    if all(radii == vec4<f32>(0.0)) && all(widths == vec4<f32>(0.0)) {
        return color;
    }

    let radius = pick_corner_radius(from_center, radii);
    let border = vec2<f32>(
        select(widths.y, widths.w, from_center.x < 0.0),
        select(widths.z, widths.x, from_center.y < 0.0),
    );
    // A missing side is pushed out by half a pixel so it leaves no seam.
    let reduced = select(border, vec2<f32>(-0.5), border == vec2<f32>(0.0));
    let corner_to_point = abs(from_center) - half_size;
    let corner_center_to_point = corner_to_point + radius;
    let outer = rounded_distance(corner_center_to_point, radius);
    let inner = inner_distance(corner_to_point, corner_center_to_point, reduced, radius, outer);
    let border_distance = max(inner, outer);

    if border_distance < 0.5 {
        var line = in.border;
        let width = max(max(border.x, border.y), 1.0);
        if quad.border_style == DASHED && (in.position.x + in.position.y) % (width * 3.0) > width * 2.0 {
            line = vec4<f32>(0.0);
        }
        line *= clamp(0.5 - border_distance, 0.0, 1.0);
        color = line + color * (1.0 - line.a);
    }
    return color * clamp(0.5 - outer, 0.0, 1.0);
}
```

`crates/sprite-ui/src/gpu/wgpu/shaders/shadow.wgsl`:

```wgsl
struct Shadow {
    bounds: vec4<f32>,
    clip: vec4<f32>,
    corner_radii: vec4<f32>,
    color: vec4<f32>,
    blur: f32,
    pad0: f32,
    pad1: f32,
    pad2: f32,
}

const SAMPLES: i32 = 12;

@group(0) @binding(1) var<storage, read> shadows: array<Shadow>;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) index: u32,
    @location(1) @interpolate(flat) color: vec4<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Varying {
    let shadow = shadows[index];
    let margin = 3.0 * shadow.blur;
    var out: Varying;
    out.position = to_clip_space(
        shadow.bounds.xy - margin + unit_corner(corner) * (shadow.bounds.zw + 2.0 * margin));
    out.index = index;
    out.color = hsla_to_premultiplied(shadow.color);
    return out;
}

fn erf(x: vec2<f32>) -> vec2<f32> {
    let s = sign(x);
    let a = abs(x);
    let t = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    let t2 = t * t;
    return s - s / (t2 * t2);
}

fn blur_along_x(x: f32, y: f32, sigma: f32, radius: f32, half_size: vec2<f32>) -> f32 {
    let delta = min(half_size.y - radius - abs(y), 0.0);
    let curved = half_size.x - radius + sqrt(max(0.0, radius * radius - delta * delta));
    let integral = 0.5 + 0.5 * erf((x + vec2<f32>(-curved, curved)) * (sqrt(0.5) / sigma));
    return integral.y - integral.x;
}

@fragment
fn fragment(in: Varying) -> @location(0) vec4<f32> {
    let shadow = shadows[in.index];
    if !inside(in.position.xy, shadow.clip) {
        return vec4<f32>(0.0);
    }
    let half_size = shadow.bounds.zw * 0.5;
    let from_center = in.position.xy - shadow.bounds.xy - half_size;
    let radius = clamp(
        pick_corner_radius(from_center, shadow.corner_radii), 0.0, min(half_size.x, half_size.y));
    let sigma = shadow.blur;
    if sigma <= 0.5 {
        let distance = rounded_distance(abs(from_center) - half_size + radius, radius);
        return in.color * clamp(0.5 - distance, 0.0, 1.0);
    }

    let low = max(from_center.y - 3.0 * sigma, -half_size.y);
    let high = min(from_center.y + 3.0 * sigma, half_size.y);
    if low >= high {
        return vec4<f32>(0.0);
    }
    let step = (high - low) / f32(SAMPLES);
    var sum = 0.0;
    for (var i = 0; i < SAMPLES; i++) {
        let y = low + (f32(i) + 0.5) * step;
        let dy = from_center.y - y;
        let weight = exp(-dy * dy * 0.5 / (sigma * sigma)) / (sqrt(2.0 * PI) * sigma) * step;
        sum += blur_along_x(from_center.x, y, sigma, radius, half_size) * weight;
    }
    return in.color * clamp(sum, 0.0, 1.0);
}
```

`crates/sprite-ui/src/gpu/wgpu/shaders/underline.wgsl`:

```wgsl
struct Underline {
    bounds: vec4<f32>,
    clip: vec4<f32>,
    color: vec4<f32>,
    thickness: f32,
    wavy: u32,
    pad: vec2<f32>,
}

@group(0) @binding(1) var<storage, read> underlines: array<Underline>;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) index: u32,
    @location(1) @interpolate(flat) color: vec4<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Varying {
    let line = underlines[index];
    var out: Varying;
    out.position = to_clip_space(line.bounds.xy + unit_corner(corner) * line.bounds.zw);
    out.index = index;
    out.color = hsla_to_premultiplied(line.color);
    return out;
}

@fragment
fn fragment(in: Varying) -> @location(0) vec4<f32> {
    let line = underlines[in.index];
    if !inside(in.position.xy, line.clip) {
        return vec4<f32>(0.0);
    }
    if line.wavy == 0u {
        return in.color;
    }
    return in.color * wave_alpha(
        in.position.xy - line.bounds.xy, max(line.bounds.w, 1.0), max(line.thickness, 0.5));
}
```

`crates/sprite-ui/src/gpu/wgpu/shaders/path.wgsl`:

```wgsl
struct PathVertex {
    clip: vec4<f32>,
    color: vec4<f32>,
    position: vec2<f32>,
    pad: vec2<f32>,
}

@group(0) @binding(1) var<storage, read> vertices: array<PathVertex>;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) clip: vec4<f32>,
    @location(1) @interpolate(flat) color: vec4<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) index: u32) -> Varying {
    let source = vertices[index];
    return Varying(
        to_clip_space(source.position), source.clip, hsla_to_premultiplied(source.color));
}

@fragment
fn fragment(in: Varying) -> @location(0) vec4<f32> {
    return select(vec4<f32>(0.0), in.color, inside(in.position.xy, in.clip));
}
```

`crates/sprite-ui/src/gpu/wgpu/shaders/sprite.wgsl`:

```wgsl
struct Sprite {
    bounds: vec4<f32>,
    clip: vec4<f32>,
    source: vec4<f32>,
    opacity: f32,
    pad0: f32,
    pad1: f32,
    pad2: f32,
}

@group(0) @binding(1) var<storage, read> sprites: array<Sprite>;
@group(1) @binding(0) var image: texture_2d<f32>;
@group(1) @binding(1) var image_sampler: sampler;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) index: u32,
    @location(1) uv: vec2<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Varying {
    let sprite = sprites[index];
    let unit = unit_corner(corner);
    return Varying(
        to_clip_space(sprite.bounds.xy + unit * sprite.bounds.zw),
        index,
        sprite.source.xy + unit * sprite.source.zw,
    );
}

@fragment
fn fragment(in: Varying) -> @location(0) vec4<f32> {
    let color = textureSample(image, image_sampler, in.uv);
    let sprite = sprites[in.index];
    if !inside(in.position.xy, sprite.clip) {
        return vec4<f32>(0.0);
    }
    let half_size = sprite.bounds.zw * 0.5;
    let from_edge = abs(in.position.xy - sprite.bounds.xy - half_size) - half_size;
    let edge = clamp(0.5 - max(from_edge.x, from_edge.y), 0.0, 1.0);
    let alpha = color.a * sprite.opacity * edge;
    return vec4<f32>(color.rgb * alpha, alpha);
}
```

`crates/sprite-ui/src/gpu/wgpu/shaders/atlas.wgsl`:

```wgsl
@group(1) @binding(0) var mono_atlas: texture_2d_array<f32>;
@group(1) @binding(1) var color_atlas: texture_2d_array<f32>;
@group(1) @binding(2) var atlas_sampler: sampler;

// `texel` is a position in the atlas page. `tint` is straight sRGB.
fn glyph_color(texel: vec2<f32>, page: u32, polychrome: bool, tint: vec4<f32>) -> vec4<f32> {
    if polychrome {
        if page >= textureNumLayers(color_atlas) {
            return vec4<f32>(0.0);
        }
        let uv = texel / vec2<f32>(textureDimensions(color_atlas));
        return textureSampleLevel(color_atlas, atlas_sampler, uv, page, 0.0);
    }
    if page >= textureNumLayers(mono_atlas) {
        return vec4<f32>(0.0);
    }
    let uv = texel / vec2<f32>(textureDimensions(mono_atlas));
    let coverage = textureSampleLevel(mono_atlas, atlas_sampler, uv, page, 0.0).r;
    let alpha = tint.a * text_coverage(coverage, tint.rgb);
    return vec4<f32>(srgb_to_linear(tint.rgb) * alpha, alpha);
}
```

`crates/sprite-ui/src/gpu/wgpu/shaders/glyph.wgsl`:

```wgsl
struct Glyph {
    bounds: vec4<f32>,
    clip: vec4<f32>,
    tile: vec4<f32>,
    color: vec4<f32>,
    page: u32,
    polychrome: u32,
    pad: vec2<f32>,
}

@group(0) @binding(1) var<storage, read> glyphs: array<Glyph>;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) index: u32,
    @location(1) @interpolate(flat) color: vec4<f32>,
    @location(2) texel: vec2<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Varying {
    let glyph = glyphs[index];
    let unit = unit_corner(corner);
    return Varying(
        to_clip_space(glyph.bounds.xy + unit * glyph.bounds.zw),
        index,
        hsla_to_srgb(glyph.color),
        glyph.tile.xy + unit * glyph.tile.zw,
    );
}

@fragment
fn fragment(in: Varying) -> @location(0) vec4<f32> {
    let glyph = glyphs[in.index];
    if !inside(in.position.xy, glyph.clip) {
        return vec4<f32>(0.0);
    }
    return glyph_color(in.texel, glyph.page, glyph.polychrome != 0u, in.color);
}
```

`crates/sprite-ui/src/gpu/wgpu/shaders/grid.wgsl`:

```wgsl
// The structs match GridCellInstance, OverflowGlyph and GridDecorationInstance.
// Their 16-bit fields are packed in pairs, the first in the low half.

struct Grid {
    origin: vec2<f32>,
    cell: vec2<f32>,
    clip: vec4<f32>,
    rows: u32,
    cols: u32,
    // Where this grid's rows start in `row_slots`.
    first_row: u32,
    pad: u32,
}

struct Cell {
    col_and_slot: u32,
    glyph_origin: u32,
    glyph_size: u32,
    glyph_offset: u32,
    foreground: u32,
    background: u32,
    flags: u32,
    reserved: u32,
}

@group(2) @binding(0) var<uniform> grid: Grid;
@group(2) @binding(1) var<storage, read> row_slots: array<u32>;
@group(2) @binding(2) var<storage, read> cells: array<Cell>;

fn unpack_u16(packed: u32) -> vec2<f32> {
    return vec2<f32>(f32(packed & 0xffffu), f32(packed >> 16u));
}

fn unpack_i16(packed: u32) -> vec2<f32> {
    return vec2<f32>(f32(extractBits(i32(packed), 0u, 16u)), f32(extractBits(i32(packed), 16u, 16u)));
}

fn cell_origin(row: u32, col: u32) -> vec2<f32> {
    return grid.origin + vec2<f32>(f32(col), f32(row)) * grid.cell;
}

fn cell_at(row: u32, col: u32) -> Cell {
    let slot = min(row_slots[grid.first_row + row], grid.rows - 1u);
    return cells[slot * grid.cols + col];
}

struct Background {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) color: vec4<f32>,
}

@vertex
fn background_vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Background {
    let row = index / grid.cols;
    let col = index % grid.cols;
    let color = unpack4x8unorm(cell_at(row, col).background);
    if color.a == 0.0 {
        return Background(NOWHERE, color);
    }
    let position = cell_origin(row, col) + unit_corner(corner) * grid.cell;
    return Background(to_clip_space(position), premultiplied(color));
}

@fragment
fn background_fragment(in: Background) -> @location(0) vec4<f32> {
    return select(vec4<f32>(0.0), in.color, inside(in.position.xy, grid.clip));
}
```

`crates/sprite-ui/src/gpu/wgpu/shaders/grid_glyph.wgsl`:

```wgsl
struct Overflow {
    slot_and_col: u32,
    glyph_origin: u32,
    glyph_size: u32,
    glyph_offset: u32,
    foreground: u32,
    flags: u32,
    reserved: u32,
}

@group(0) @binding(1) var<storage, read> overflow: array<Overflow>;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) color: vec4<f32>,
    // Left and right edges of the cells this glyph may cover.
    @location(1) @interpolate(flat) span: vec2<f32>,
    @location(2) @interpolate(flat) flags: u32,
    @location(3) texel: vec2<f32>,
}

fn place(
    corner: u32, row: u32, col: u32,
    glyph_origin: u32, glyph_size: u32, glyph_offset: u32, foreground: u32, flags: u32,
) -> Varying {
    var out: Varying;
    let size = unpack_u16(glyph_size);
    if size.x == 0.0 || size.y == 0.0 {
        out.position = NOWHERE;
        return out;
    }
    let origin = cell_origin(row, col);
    let unit = unit_corner(corner);
    let columns = max((flags >> 8u) & 3u, 1u);
    out.position = to_clip_space(origin + unpack_i16(glyph_offset) + unit * size);
    out.color = unpack4x8unorm(foreground);
    out.span = vec2<f32>(origin.x, origin.x + f32(columns) * grid.cell.x);
    out.flags = flags;
    out.texel = unpack_u16(glyph_origin) + unit * size;
    return out;
}

@vertex
fn cell_vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Varying {
    let row = index / grid.cols;
    let col = index % grid.cols;
    let cell = cell_at(row, col);
    return place(corner, row, col, cell.glyph_origin, cell.glyph_size,
        cell.glyph_offset, cell.foreground, cell.flags);
}

@vertex
fn overflow_vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Varying {
    let glyph = overflow[index];
    let slot = glyph.slot_and_col & 0xffffu;
    let col = glyph.slot_and_col >> 16u;
    for (var row = 0u; row < grid.rows; row++) {
        if row_slots[grid.first_row + row] == slot && col < grid.cols {
            return place(corner, row, col, glyph.glyph_origin, glyph.glyph_size,
                glyph.glyph_offset, glyph.foreground, glyph.flags);
        }
    }
    var hidden: Varying;
    hidden.position = NOWHERE;
    return hidden;
}

@fragment
fn glyph_fragment(in: Varying) -> @location(0) vec4<f32> {
    if !inside(in.position.xy, grid.clip) || in.position.x < in.span.x || in.position.x >= in.span.y {
        return vec4<f32>(0.0);
    }
    return glyph_color(in.texel, in.flags & 0xffu, ((in.flags >> 10u) & 1u) != 0u, in.color);
}
```

`crates/sprite-ui/src/gpu/wgpu/shaders/decoration.wgsl`:

```wgsl
struct Decoration {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    color: u32,
    kind: u32,
}

const DOUBLE: u32 = 1u;
const CURLY: u32 = 2u;
const DOTTED: u32 = 3u;
const DASHED: u32 = 4u;
const HOLLOW: u32 = 7u;

@group(0) @binding(1) var<storage, read> decorations: array<Decoration>;

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) index: u32,
    @location(1) @interpolate(flat) color: vec4<f32>,
}

@vertex
fn vertex(@builtin(vertex_index) corner: u32, @builtin(instance_index) index: u32) -> Varying {
    let line = decorations[index];
    let position = vec2<f32>(line.x, line.y) + unit_corner(corner) * vec2<f32>(line.width, line.height);
    return Varying(to_clip_space(position), index, premultiplied(unpack4x8unorm(line.color)));
}

@fragment
fn fragment(in: Varying) -> @location(0) vec4<f32> {
    let line = decorations[in.index];
    let at = in.position.xy - vec2<f32>(line.x, line.y);
    let width = max(line.width, 1.0);
    let height = max(line.height, 1.0);
    let band = max(1.0, height * 0.25);
    var alpha = 1.0;
    switch line.kind {
        case DOUBLE: {
            alpha = select(1.0, 0.0, at.y > band && at.y < height - band);
        }
        case CURLY: {
            alpha = wave_alpha(at, height, band);
        }
        case DOTTED: {
            let period = max(2.0, height * 2.0);
            alpha = select(1.0, 0.0, at.x % period > period * 0.5);
        }
        case DASHED: {
            let period = max(4.0, height * 4.0);
            alpha = select(1.0, 0.0, at.x % period > period * 0.65);
        }
        case HOLLOW: {
            let edge = clamp(min(width, height) * 0.2, 1.0, 2.0);
            alpha = select(1.0, 0.0,
                at.x >= edge && at.x <= width - edge && at.y >= edge && at.y <= height - edge);
        }
        default: {}
    }
    return select(vec4<f32>(0.0), in.color * alpha, inside(in.position.xy, grid.clip));
}
```

- [x] **Step 6: Open the GPU and its target**

A window surface can be outdated or lost without the GPU being lost. `Target::next_frame` repairs it and tries once more; if that fails, the frame is skipped.

`crates/sprite-ui/src/gpu/wgpu/device.rs`:

```rust
//! Opening the GPU, and the window or image that frames are drawn into.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};

use parking_lot::Mutex;

use crate::gpu::{GpuError, MAX_TEXTURE_DIMENSION};

/// An open GPU, and whether it has since been lost.
pub(super) struct Device {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub max_texture_dimension: u32,
    pub name: String,
    lost: Arc<AtomicBool>,
    last_error: Arc<Mutex<Option<String>>>,
}

impl Device {
    /// Opens the GPU that uses the least power and can draw to `surface`.
    pub fn open(
        instance: &wgpu::Instance,
        surface: Option<&wgpu::Surface<'static>>,
    ) -> Result<(Self, wgpu::Adapter), GpuError> {
        let adapter = ready(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: surface,
            ..Default::default()
        }))?
        .map_err(|error| GpuError::Backend(format!("no usable Vulkan GPU: {error}")))?;
        let max_texture_dimension = adapter
            .limits()
            .max_texture_dimension_2d
            .min(MAX_TEXTURE_DIMENSION);
        let (device, queue) = ready(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: wgpu::Limits {
                max_texture_dimension_2d: max_texture_dimension,
                ..Default::default()
            },
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))?
        .map_err(|error| GpuError::Backend(format!("cannot open the GPU: {error}")))?;

        let lost = Arc::new(AtomicBool::new(false));
        let on_lost = Arc::clone(&lost);
        device.set_device_lost_callback(move |_, _| on_lost.store(true, Ordering::Release));
        let last_error = Arc::new(Mutex::new(None));
        let on_error = Arc::clone(&last_error);
        // Without a handler wgpu panics, which would end the user's sessions.
        device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            let message = error.to_string();
            let mut last = on_error.lock();
            if last.as_ref() != Some(&message) {
                eprintln!("sprite: GPU error: {message}");
                *last = Some(message);
            }
        }));
        Ok((
            Self {
                device,
                queue,
                max_texture_dimension,
                name: adapter.get_info().name,
                lost,
                last_error,
            },
            adapter,
        ))
    }

    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    /// The last error `wgpu` reported outside a call's own result.
    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().clone()
    }

    /// Runs the callbacks of finished work without waiting.
    pub fn poll(&self) {
        // A failed poll means the device is lost, which the callback records.
        let _polled = self.device.poll(wgpu::PollType::Poll).is_ok();
    }
}

/// `wgpu`'s setup calls are async for the web. On Vulkan they are done when
/// first polled.
fn ready<F: Future>(future: F) -> Result<F::Output, GpuError> {
    match std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(output) => Ok(output),
        Poll::Pending => Err(GpuError::Backend("the GPU did not answer".into())),
    }
}

pub(super) fn new_instance() -> wgpu::Instance {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::VULKAN;
    wgpu::Instance::new(descriptor)
}

/// What frames are drawn into.
pub(super) enum Target {
    Image {
        texture: wgpu::Texture,
    },
    Window {
        window: Arc<dyn wgpu::DisplayAndWindowHandle>,
        surface: wgpu::Surface<'static>,
        config: wgpu::SurfaceConfiguration,
    },
}

/// A target's texture for one frame.
pub(super) enum Frame {
    Image(wgpu::TextureView),
    Window(wgpu::TextureView, wgpu::SurfaceTexture),
}

impl Frame {
    pub const fn view(&self) -> &wgpu::TextureView {
        match self {
            Self::Image(view) | Self::Window(view, _) => view,
        }
    }
}

pub(super) fn image_target(device: &Device, width: u32, height: u32) -> Target {
    Target::Image {
        texture: device.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        }),
    }
}

pub(super) fn create_surface(
    instance: &wgpu::Instance,
    window: &Arc<dyn wgpu::DisplayAndWindowHandle>,
) -> Result<wgpu::Surface<'static>, GpuError> {
    instance
        .create_surface(Arc::clone(window))
        .map_err(|error| GpuError::Backend(format!("cannot draw to the window: {error}")))
}

/// Chooses how frames reach the window.
pub(super) fn surface_config(
    surface: &wgpu::Surface<'static>,
    adapter: &wgpu::Adapter,
    width: u32,
    height: u32,
) -> Result<wgpu::SurfaceConfiguration, GpuError> {
    let offered = surface.get_capabilities(adapter);
    let format = [
        wgpu::TextureFormat::Bgra8UnormSrgb,
        wgpu::TextureFormat::Rgba8UnormSrgb,
    ]
    .into_iter()
    .find(|format| offered.formats.contains(format))
    .ok_or_else(|| GpuError::Backend("the window offers no sRGB format".into()))?;
    let mut config = surface
        .get_default_config(adapter, width, height)
        .ok_or_else(|| GpuError::Backend("the GPU cannot draw to this window".into()))?;
    config.format = format;
    // Fifo waits for the compositor, which never takes frames of a hidden
    // window. Mailbox does not wait and does not tear.
    config.present_mode = if offered.present_modes.contains(&wgpu::PresentMode::Mailbox) {
        wgpu::PresentMode::Mailbox
    } else {
        wgpu::PresentMode::Fifo
    };
    config.alpha_mode = if offered
        .alpha_modes
        .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
    {
        wgpu::CompositeAlphaMode::PreMultiplied
    } else {
        wgpu::CompositeAlphaMode::Auto
    };
    Ok(config)
}

impl Target {
    pub const fn format(&self) -> wgpu::TextureFormat {
        match self {
            Self::Image { .. } => wgpu::TextureFormat::Bgra8UnormSrgb,
            Self::Window { config, .. } => config.format,
        }
    }

    pub fn resize(&mut self, device: &Device, width: u32, height: u32) {
        match self {
            Self::Image { texture } => {
                if (texture.width(), texture.height()) != (width, height) {
                    *self = image_target(device, width, height);
                }
            }
            Self::Window {
                surface, config, ..
            } => {
                if (config.width, config.height) != (width, height) {
                    config.width = width;
                    config.height = height;
                    surface.configure(&device.device, config);
                }
            }
        }
    }

    pub fn size(&self) -> (u32, u32) {
        match self {
            Self::Image { texture } => (texture.width(), texture.height()),
            Self::Window { config, .. } => (config.width, config.height),
        }
    }

    /// Returns the texture to draw this frame into, or `None` if the window
    /// has none to give right now.
    pub fn next_frame(&mut self, instance: &wgpu::Instance, device: &Device) -> Option<Frame> {
        let (window, surface, config) = match self {
            Self::Image { texture } => return Some(Frame::Image(default_view(texture))),
            Self::Window {
                window,
                surface,
                config,
            } => (window, surface, config),
        };
        // An outdated or lost surface is replaced and asked once more.
        for _ in 0..2 {
            match surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(texture)
                | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => {
                    return Some(Frame::Window(default_view(&texture.texture), texture));
                }
                wgpu::CurrentSurfaceTexture::Outdated => {}
                wgpu::CurrentSurfaceTexture::Lost => {
                    *surface = create_surface(instance, window).ok()?;
                }
                wgpu::CurrentSurfaceTexture::Timeout
                | wgpu::CurrentSurfaceTexture::Occluded
                | wgpu::CurrentSurfaceTexture::Validation => return None,
            }
            surface.configure(&device.device, config);
        }
        None
    }
}

fn default_view(texture: &wgpu::Texture) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}
```

- [x] **Step 7: Describe the data and the pipelines**

`crates/sprite-ui/src/gpu/wgpu/instances.rs`:

```rust
//! What the shaders read. Each struct matches the one of the same name in
//! `shaders/`, whose `vec4` fields start at multiples of 16 bytes.

use bytemuck::{Pod, Zeroable};

use crate::geometry::{
    BackgroundTag, BorderStyle, Bounds, ColorSpace, Corners, Hsla, ScaledPixels,
};
use crate::gpu::{
    AtlasTextureKind, GlyphPrimitive, PathPrimitive, QuadPrimitive, ShadowPrimitive,
    TexturePlacementRef, UnderlinePrimitive,
};

// The text gamma and contrast of the Metal renderer, which are v0.9.1's.
const NORM13: f32 = (65536.0_f64 / (255.0 * 255.0) * 4.0) as f32;
const NORM24: f32 = (256.0_f64 / 255.0 * 4.0) as f32;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct FrameUniforms {
    viewport: [f32; 2],
    text_contrast: f32,
    pad: f32,
    text_gamma: [f32; 4],
}

impl FrameUniforms {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            viewport: [width as f32, height as f32],
            text_contrast: 1.0,
            pad: 0.0,
            text_gamma: [
                (0.1469 / 4.0) * NORM13,
                (-0.8911 / 4.0) * NORM24,
                (1.4644 / 4.0) * NORM13,
                (-0.3234 / 4.0) * NORM24,
            ],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct GridUniforms {
    pub origin: [f32; 2],
    pub cell: [f32; 2],
    pub clip: [f32; 4],
    pub rows: u32,
    pub cols: u32,
    pub first_row: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Quad {
    bounds: [f32; 4],
    clip: [f32; 4],
    corner_radii: [f32; 4],
    border_widths: [f32; 4],
    background: u32,
    color_space: u32,
    border_style: u32,
    angle_or_pattern: f32,
    solid: [f32; 4],
    stop0: [f32; 4],
    stop1: [f32; 4],
    border: [f32; 4],
    stop0_at: f32,
    stop1_at: f32,
    pad: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Shadow {
    bounds: [f32; 4],
    clip: [f32; 4],
    corner_radii: [f32; 4],
    color: [f32; 4],
    blur: f32,
    pad: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Underline {
    bounds: [f32; 4],
    clip: [f32; 4],
    color: [f32; 4],
    thickness: f32,
    wavy: u32,
    pad: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Glyph {
    bounds: [f32; 4],
    clip: [f32; 4],
    tile: [f32; 4],
    color: [f32; 4],
    page: u32,
    polychrome: u32,
    pad: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Sprite {
    bounds: [f32; 4],
    clip: [f32; 4],
    source: [f32; 4],
    opacity: f32,
    pad: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct PathVertex {
    clip: [f32; 4],
    color: [f32; 4],
    position: [f32; 2],
    pad: [f32; 2],
}

/// Returns `bounds` for a shader, or `None` if it covers nothing.
pub(super) fn rect(bounds: Bounds<ScaledPixels>) -> Option<[f32; 4]> {
    let rect = [
        bounds.origin.x.0,
        bounds.origin.y.0,
        bounds.size.width.0,
        bounds.size.height.0,
    ];
    (rect.iter().all(|side| side.is_finite()) && rect[2] > 0.0 && rect[3] > 0.0).then_some(rect)
}

const fn hsla(color: Hsla) -> [f32; 4] {
    [color.h, color.s, color.l, color.a]
}

const fn corners(radii: Corners<ScaledPixels>) -> [f32; 4] {
    [
        radii.top_left.0,
        radii.top_right.0,
        radii.bottom_right.0,
        radii.bottom_left.0,
    ]
}

const fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

impl Quad {
    pub fn new(quad: &QuadPrimitive) -> Option<Self> {
        let background = &quad.background;
        Some(Self {
            bounds: rect(quad.bounds)?,
            clip: rect(quad.clip)?,
            corner_radii: corners(quad.corner_radii),
            border_widths: [
                quad.border_widths.top.0,
                quad.border_widths.right.0,
                quad.border_widths.bottom.0,
                quad.border_widths.left.0,
            ],
            background: match background.tag {
                BackgroundTag::Solid => 0,
                BackgroundTag::LinearGradient => 1,
                BackgroundTag::PatternSlash => 2,
            },
            color_space: match background.color_space {
                ColorSpace::Srgb => 0,
                ColorSpace::Oklab => 1,
            },
            border_style: match quad.border_style {
                BorderStyle::Solid => 0,
                BorderStyle::Dashed => 1,
            },
            angle_or_pattern: background.gradient_angle_or_pattern_height,
            solid: hsla(background.solid),
            stop0: hsla(background.colors[0].color),
            stop1: hsla(background.colors[1].color),
            border: hsla(quad.border_color),
            stop0_at: background.colors[0].percentage,
            stop1_at: background.colors[1].percentage,
            pad: [0.0; 2],
        })
    }
}

impl Shadow {
    pub fn new(shadow: &ShadowPrimitive) -> Option<Self> {
        Some(Self {
            bounds: rect(shadow.bounds)?,
            clip: rect(shadow.clip)?,
            corner_radii: corners(shadow.corner_radii),
            color: hsla(shadow.color),
            blur: finite_or(shadow.blur_radius.0, 0.0).max(0.0),
            pad: [0.0; 3],
        })
    }
}

impl Underline {
    pub fn new(underline: &UnderlinePrimitive) -> Option<Self> {
        Some(Self {
            bounds: rect(underline.bounds)?,
            clip: rect(underline.clip)?,
            color: hsla(underline.color),
            thickness: finite_or(underline.thickness.0, 1.0),
            wavy: underline.wavy.into(),
            pad: [0.0; 2],
        })
    }
}

impl Glyph {
    pub fn new(glyph: &GlyphPrimitive) -> Option<Self> {
        let tile = glyph.tile.bounds;
        if tile.size.width.0 <= 0 || tile.size.height.0 <= 0 {
            return None;
        }
        Some(Self {
            bounds: rect(glyph.bounds)?,
            clip: rect(glyph.clip)?,
            tile: [
                tile.origin.x.0 as f32,
                tile.origin.y.0 as f32,
                tile.size.width.0 as f32,
                tile.size.height.0 as f32,
            ],
            color: hsla(glyph.color),
            page: glyph.tile.texture_id.index,
            polychrome: (glyph.tile.texture_id.kind == AtlasTextureKind::Polychrome).into(),
            pad: [0.0; 2],
        })
    }
}

/// Clamps one axis of a source rectangle to the image: its start and length.
fn source_axis(start: f32, length: f32) -> [f32; 2] {
    if !start.is_finite() || !length.is_finite() || length <= 0.0 {
        return [0.0; 2];
    }
    let from = start.clamp(0.0, 1.0);
    [from, (start + length).clamp(from, 1.0) - from]
}

impl Sprite {
    pub fn new(
        bounds: Bounds<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        source: Bounds<f32>,
        opacity: f32,
    ) -> Option<Self> {
        let [left, width] = source_axis(source.origin.x, source.size.width);
        let [top, height] = source_axis(source.origin.y, source.size.height);
        Some(Self {
            bounds: rect(bounds)?,
            clip: rect(clip)?,
            source: [left, top, width, height],
            opacity: finite_or(opacity, 0.0).clamp(0.0, 1.0),
            pad: [0.0; 3],
        })
    }

    pub fn placed(placement: &TexturePlacementRef) -> Option<Self> {
        Self::new(
            placement.dest_bounds,
            placement.clip,
            placement.source_uv,
            1.0,
        )
    }
}

impl PathVertex {
    /// The vertices of `path`'s whole triangles.
    pub fn all(path: &PathPrimitive) -> Vec<Self> {
        let Some(clip) = rect(path.clip) else {
            return Vec::new();
        };
        let finite = path
            .vertices
            .iter()
            .all(|vertex| vertex.position.x.0.is_finite() && vertex.position.y.0.is_finite());
        if !finite {
            return Vec::new();
        }
        path.vertices
            .as_chunks::<3>()
            .0
            .iter()
            .flatten()
            .map(|vertex| Self {
                clip,
                color: hsla(path.color),
                position: [vertex.position.x.0, vertex.position.y.0],
                pad: [0.0; 2],
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instances_have_the_size_their_shaders_expect() {
        assert_eq!(size_of::<FrameUniforms>(), 32);
        assert_eq!(size_of::<GridUniforms>(), 48);
        assert_eq!(size_of::<Quad>(), 160);
        assert_eq!(size_of::<Shadow>(), 80);
        assert_eq!(size_of::<Underline>(), 64);
        assert_eq!(size_of::<Glyph>(), 80);
        assert_eq!(size_of::<Sprite>(), 64);
        assert_eq!(size_of::<PathVertex>(), 48);
    }

    #[test]
    fn a_source_rectangle_stays_inside_the_image() {
        assert_eq!(source_axis(0.25, 0.5), [0.25, 0.5]);
        assert_eq!(source_axis(-0.5, 1.0), [0.0, 0.5]);
        assert_eq!(source_axis(0.75, 1.0), [0.75, 0.25]);
        assert_eq!(source_axis(f32::NAN, 1.0), [0.0, 0.0]);
    }
}
```

`crates/sprite-ui/src/gpu/wgpu/pipelines.rs`:

```rust
//! Render pipelines, and the bind group layouts they share.

use super::instances::{FrameUniforms, GridUniforms};

const COMMON: &str = include_str!("shaders/common.wgsl");
const ATLAS: &str = include_str!("shaders/atlas.wgsl");
const GRID: &str = include_str!("shaders/grid.wgsl");

/// Bind group layouts, by group number.
pub(super) struct Layouts {
    /// Group 0: the frame's uniforms and one kind of instance.
    pub instances: wgpu::BindGroupLayout,
    /// Group 1 for glyphs: both atlases.
    pub atlases: wgpu::BindGroupLayout,
    /// Group 1 for sprites: one image.
    pub image: wgpu::BindGroupLayout,
    /// Group 2: one grid's uniforms, row order and cells.
    pub grid: wgpu::BindGroupLayout,
}

pub(super) struct Pipelines {
    pub quad: wgpu::RenderPipeline,
    pub shadow: wgpu::RenderPipeline,
    pub underline: wgpu::RenderPipeline,
    pub path: wgpu::RenderPipeline,
    pub glyph: wgpu::RenderPipeline,
    pub sprite: wgpu::RenderPipeline,
    pub grid_background: wgpu::RenderPipeline,
    pub grid_glyph: wgpu::RenderPipeline,
    pub grid_overflow: wgpu::RenderPipeline,
    pub decoration: wgpu::RenderPipeline,
}

const fn entry(binding: u32, ty: wgpu::BindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty,
        count: None,
    }
}

const fn uniform(size: usize, has_dynamic_offset: bool) -> wgpu::BindingType {
    wgpu::BindingType::Buffer {
        ty: wgpu::BufferBindingType::Uniform,
        has_dynamic_offset,
        min_binding_size: wgpu::BufferSize::new(size as u64),
    }
}

const STORAGE: wgpu::BindingType = wgpu::BindingType::Buffer {
    ty: wgpu::BufferBindingType::Storage { read_only: true },
    has_dynamic_offset: false,
    min_binding_size: None,
};

const fn texture(view_dimension: wgpu::TextureViewDimension) -> wgpu::BindingType {
    wgpu::BindingType::Texture {
        sample_type: wgpu::TextureSampleType::Float { filterable: true },
        view_dimension,
        multisampled: false,
    }
}

const SAMPLER: wgpu::BindingType = wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering);

impl Layouts {
    pub fn new(device: &wgpu::Device) -> Self {
        let layout = |label, entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries,
            })
        };
        Self {
            instances: layout(
                "instances",
                &[
                    entry(0, uniform(size_of::<FrameUniforms>(), false)),
                    entry(1, STORAGE),
                ],
            ),
            atlases: layout(
                "atlases",
                &[
                    entry(0, texture(wgpu::TextureViewDimension::D2Array)),
                    entry(1, texture(wgpu::TextureViewDimension::D2Array)),
                    entry(2, SAMPLER),
                ],
            ),
            image: layout(
                "image",
                &[
                    entry(0, texture(wgpu::TextureViewDimension::D2)),
                    entry(1, SAMPLER),
                ],
            ),
            grid: layout(
                "grid",
                &[
                    entry(0, uniform(size_of::<GridUniforms>(), true)),
                    entry(1, STORAGE),
                    entry(2, STORAGE),
                ],
            ),
        }
    }
}

impl Pipelines {
    pub fn new(device: &wgpu::Device, layouts: &Layouts, format: wgpu::TextureFormat) -> Self {
        let module = |label, parts: &[&str]| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(parts.concat().into()),
            })
        };
        let layout = |groups: &[Option<&wgpu::BindGroupLayout>]| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: groups,
                immediate_size: 0,
            })
        };
        let pipeline = |label: &str,
                        layout: &wgpu::PipelineLayout,
                        module: &wgpu::ShaderModule,
                        vertex: &str,
                        fragment: &str,
                        topology| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module,
                    entry_point: Some(vertex),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState {
                    topology,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some(fragment),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };

        let plain = layout(&[Some(&layouts.instances)]);
        let glyphs = layout(&[Some(&layouts.instances), Some(&layouts.atlases)]);
        let images = layout(&[Some(&layouts.instances), Some(&layouts.image)]);
        let cells = layout(&[Some(&layouts.instances), None, Some(&layouts.grid)]);
        let cell_glyphs = layout(&[
            Some(&layouts.instances),
            Some(&layouts.atlases),
            Some(&layouts.grid),
        ]);
        let grid = module("grid", &[COMMON, GRID]);
        let grid_glyph = module(
            "grid glyph",
            &[COMMON, ATLAS, GRID, include_str!("shaders/grid_glyph.wgsl")],
        );
        let strip = wgpu::PrimitiveTopology::TriangleStrip;
        let simple = |label, layout, parts: &[&str], topology| {
            let shader = module(label, parts);
            pipeline(label, layout, &shader, "vertex", "fragment", topology)
        };
        Self {
            quad: simple(
                "quad",
                &plain,
                &[COMMON, include_str!("shaders/quad.wgsl")],
                strip,
            ),
            shadow: simple(
                "shadow",
                &plain,
                &[COMMON, include_str!("shaders/shadow.wgsl")],
                strip,
            ),
            underline: simple(
                "underline",
                &plain,
                &[COMMON, include_str!("shaders/underline.wgsl")],
                strip,
            ),
            path: simple(
                "path",
                &plain,
                &[COMMON, include_str!("shaders/path.wgsl")],
                wgpu::PrimitiveTopology::TriangleList,
            ),
            glyph: simple(
                "glyph",
                &glyphs,
                &[COMMON, ATLAS, include_str!("shaders/glyph.wgsl")],
                strip,
            ),
            sprite: simple(
                "sprite",
                &images,
                &[COMMON, include_str!("shaders/sprite.wgsl")],
                strip,
            ),
            grid_background: pipeline(
                "grid background",
                &cells,
                &grid,
                "background_vertex",
                "background_fragment",
                strip,
            ),
            grid_glyph: pipeline(
                "grid glyph",
                &cell_glyphs,
                &grid_glyph,
                "cell_vertex",
                "glyph_fragment",
                strip,
            ),
            grid_overflow: pipeline(
                "grid overflow",
                &cell_glyphs,
                &grid_glyph,
                "overflow_vertex",
                "glyph_fragment",
                strip,
            ),
            decoration: simple(
                "decoration",
                &cells,
                &[COMMON, GRID, include_str!("shaders/decoration.wgsl")],
                strip,
            ),
        }
    }
}
```

- [x] **Step 8: Write the renderer**

Replace `mod.rs`:

`crates/sprite-ui/src/gpu/wgpu/mod.rs`:

```rust
//! Draws with `wgpu` on Vulkan, for Linux.
//!
//! Draw calls append to one list per kind of instance; [`WgpuGpu::end_frame`]
//! uploads the lists and replays the steps in order. Colors are premultiplied
//! linear and the target is sRGB, as in the Metal renderer. `wgpu` keeps a
//! dropped resource alive until the GPU has finished with it.

mod device;
mod instances;
mod pipelines;
#[cfg(test)]
mod tests;

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytemuck::Pod;
use rustc_hash::FxHashMap;

use self::device::{Device, Target};
use self::instances::{
    FrameUniforms, Glyph, GridUniforms, PathVertex, Quad, Shadow, Sprite, Underline, rect,
};
use self::pipelines::{Layouts, Pipelines};
use crate::geometry::{Bounds, DevicePixels, Point, ScaledPixels, Size};
use crate::gpu::atlas::{ATLAS_BYTE_CAP, DEFAULT_ATLAS_PAGE_SIZE};
use crate::gpu::{
    AtlasTextureKind, GlyphPrimitive, GpuBackend, GpuError, GridCellInstance,
    GridDecorationInstance, PathPrimitive, QuadPrimitive, ShadowPrimitive, SpritePrimitive,
    TextureLayer, TexturePlacementRef, UnderlinePrimitive, VramBudget,
};
use crate::id::{GridId, TextureId};
use crate::retained::{
    OverflowGlyph, TextureDirtyRect, alloc_texture_id, free_texture_id, is_grid_live,
    is_mutable_texture_live, snapshot_mutable_texture_if_stale, total_live_mutable_texture_bytes,
};

/// Uniforms chosen with a dynamic offset start at multiples of this.
const UNIFORM_STRIDE: usize = 256;
const SMALLEST_BUFFER: usize = 4096;

/// What the last frame cost, and whether it reached its target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// Bytes of terminal cells uploaded.
    pub grid_bytes: usize,
    /// Terminal cell buffers created.
    pub grid_buffers: usize,
    /// Bytes of changed [`MutableTexture`](crate::retained::MutableTexture)s uploaded.
    pub texture_bytes: usize,
    /// Draw calls made.
    pub draw_calls: usize,
    /// `false` if the window had no texture to draw into.
    pub shown: bool,
}

/// A `wgpu` renderer for one window or offscreen image.
pub struct WgpuGpu {
    instance: wgpu::Instance,
    target: Target,
    gpu: Gpu,
    scene: Scene,
    scale_factor: f32,
    frame_index: u64,
    vram_budget: VramBudget,
    stats: FrameStats,
}

/// Everything that belongs to one open GPU and is gone when it is lost.
struct Gpu {
    device: Device,
    layouts: Layouts,
    pipelines: Pipelines,
    sampler: wgpu::Sampler,
    frame_uniforms: wgpu::Buffer,
    quads: InstanceBuffer,
    shadows: InstanceBuffer,
    underlines: InstanceBuffer,
    glyphs: InstanceBuffer,
    sprites: InstanceBuffer,
    paths: InstanceBuffer,
    overflow: InstanceBuffer,
    decorations: InstanceBuffer,
    grid_uniforms: wgpu::Buffer,
    row_slots: wgpu::Buffer,
    mono_atlas: Atlas,
    color_atlas: Atlas,
    atlas_bindings: wgpu::BindGroup,
    textures: FxHashMap<TextureId, Texture>,
    grids: FxHashMap<GridId, GridCells>,
    completed_frame: Arc<AtomicU64>,
}

struct InstanceBuffer {
    buffer: wgpu::Buffer,
    bindings: wgpu::BindGroup,
}

struct Atlas {
    kind: AtlasTextureKind,
    texture: wgpu::Texture,
    /// Pages in use. The texture always has at least one.
    pages: u32,
}

struct Texture {
    texture: wgpu::Texture,
    bindings: wgpu::BindGroup,
    /// Bytes reserved for a texture made by [`GpuBackend::create_texture`], or
    /// `None` for a copy of a [`MutableTexture`](crate::retained::MutableTexture).
    reserved: Option<usize>,
    generation: u64,
}

/// A terminal grid's cells, kept between frames.
struct GridCells {
    buffer: wgpu::Buffer,
    cols: usize,
    slot_generations: Vec<u64>,
}

/// The frame being recorded.
#[derive(Default)]
struct Scene {
    steps: Vec<Step>,
    quads: Vec<Quad>,
    shadows: Vec<Shadow>,
    underlines: Vec<Underline>,
    glyphs: Vec<Glyph>,
    sprites: Vec<Sprite>,
    paths: Vec<PathVertex>,
    grids: Vec<Grid>,
    row_slots: Vec<u32>,
    overflow: Vec<OverflowGlyph>,
    decorations: Vec<GridDecorationInstance>,
}

struct Grid {
    uniforms: GridUniforms,
    /// `None` if the grid has no cells to draw.
    cells: Option<wgpu::Buffer>,
}

struct Step {
    kind: StepKind,
    range: Range<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StepKind {
    Quads,
    Shadows,
    Underlines,
    Glyphs,
    Paths,
    Sprites(TextureId),
    GridBackground(usize),
    GridGlyphs(usize),
    GridOverflow(usize),
    GridDecorations(usize),
}

impl Scene {
    fn clear(&mut self) {
        self.steps.clear();
        self.quads.clear();
        self.shadows.clear();
        self.underlines.clear();
        self.glyphs.clear();
        self.sprites.clear();
        self.paths.clear();
        self.grids.clear();
        self.row_slots.clear();
        self.overflow.clear();
        self.decorations.clear();
    }

    /// Draws `range` next, joining it to the last step if that is the same kind.
    fn step(&mut self, kind: StepKind, range: Range<usize>) {
        if range.is_empty() {
            return;
        }
        let range = range.start as u32..range.end as u32;
        match self.steps.last_mut() {
            Some(last) if last.kind == kind && last.range.end == range.start => {
                last.range.end = range.end;
            }
            Some(_) | None => self.steps.push(Step { kind, range }),
        }
    }

    fn sprite(&mut self, texture: TextureId, sprite: Option<Sprite>) {
        if let Some(sprite) = sprite {
            let start = self.sprites.len();
            self.sprites.push(sprite);
            self.step(StepKind::Sprites(texture), start..start + 1);
        }
    }

    fn placements(&mut self, placements: &[TexturePlacementRef], layer: TextureLayer) {
        for placement in placements {
            if placement.layer == layer {
                self.sprite(placement.texture, Sprite::placed(placement));
            }
        }
    }
}

fn new_buffer(
    device: &wgpu::Device,
    label: &str,
    size: usize,
    usage: wgpu::BufferUsages,
) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: size.max(SMALLEST_BUFFER) as u64,
        usage: usage | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// Writes `bytes` to the start of `buffer`, replacing it if it is too small.
fn write_growing(
    device: &Device,
    buffer: &mut wgpu::Buffer,
    label: &str,
    usage: wgpu::BufferUsages,
    bytes: &[u8],
) -> bool {
    let grows = buffer.size() < bytes.len() as u64;
    if grows {
        *buffer = new_buffer(
            &device.device,
            label,
            bytes.len().next_power_of_two(),
            usage,
        );
    }
    if !bytes.is_empty() {
        device.queue.write_buffer(buffer, 0, bytes);
    }
    grows
}

fn bind(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    resources: &[wgpu::BindingResource<'_>],
) -> wgpu::BindGroup {
    let entries: Vec<_> = (0..)
        .zip(resources)
        .map(|(binding, resource)| wgpu::BindGroupEntry {
            binding,
            resource: resource.clone(),
        })
        .collect();
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout,
        entries: &entries,
    })
}

impl InstanceBuffer {
    fn new(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        frame_uniforms: &wgpu::Buffer,
    ) -> Self {
        let buffer = new_buffer(device, "instances", 0, wgpu::BufferUsages::STORAGE);
        let bindings = Self::bindings(device, layout, frame_uniforms, &buffer);
        Self { buffer, bindings }
    }

    fn bindings(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        frame_uniforms: &wgpu::Buffer,
        buffer: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        bind(
            device,
            layout,
            &[
                frame_uniforms.as_entire_binding(),
                buffer.as_entire_binding(),
            ],
        )
    }

    fn write<T: Pod>(
        &mut self,
        device: &Device,
        layout: &wgpu::BindGroupLayout,
        frame_uniforms: &wgpu::Buffer,
        instances: &[T],
    ) {
        if write_growing(
            device,
            &mut self.buffer,
            "instances",
            wgpu::BufferUsages::STORAGE,
            bytemuck::cast_slice(instances),
        ) {
            self.bindings = Self::bindings(&device.device, layout, frame_uniforms, &self.buffer);
        }
    }
}

fn new_texture(
    device: &wgpu::Device,
    label: &str,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    layers: u32,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: layers,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

/// Writes tightly packed `pixels` into `area` of one layer.
fn write_texture(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    layer: u32,
    area: TextureDirtyRect,
    pixels: &[u8],
) {
    write_texture_rows(
        queue,
        texture,
        layer,
        area,
        pixels,
        0,
        pixels.len() as u32 / area.height.max(1),
    );
}

/// Writes `area` from pixels that start at `offset` and are `stride` bytes per row.
fn write_texture_rows(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    layer: u32,
    area: TextureDirtyRect,
    pixels: &[u8],
    offset: usize,
    stride: u32,
) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: area.x,
                y: area.y,
                z: layer,
            },
            aspect: wgpu::TextureAspect::All,
        },
        pixels,
        wgpu::TexelCopyBufferLayout {
            offset: offset as u64,
            bytes_per_row: Some(stride),
            rows_per_image: None,
        },
        wgpu::Extent3d {
            width: area.width,
            height: area.height,
            depth_or_array_layers: 1,
        },
    );
}

impl Atlas {
    /// Starts with one pixel, because many sessions never show an emoji.
    fn new(device: &wgpu::Device, kind: AtlasTextureKind) -> Self {
        Self {
            kind,
            texture: new_texture(device, "empty atlas", Self::format(kind), 1, 1, 1),
            pages: 0,
        }
    }

    const fn format(kind: AtlasTextureKind) -> wgpu::TextureFormat {
        match kind {
            AtlasTextureKind::Monochrome => wgpu::TextureFormat::R8Unorm,
            AtlasTextureKind::Polychrome => wgpu::TextureFormat::Rgba8UnormSrgb,
        }
    }

    const fn channels(kind: AtlasTextureKind) -> usize {
        match kind {
            AtlasTextureKind::Monochrome => 1,
            AtlasTextureKind::Polychrome => 4,
        }
    }

    fn page_limit(&self) -> u32 {
        let side = DEFAULT_ATLAS_PAGE_SIZE as usize;
        (ATLAS_BYTE_CAP / (side * side * Self::channels(self.kind))) as u32
    }

    /// Makes room for `pages` pages, keeping the glyphs already there.
    fn grow(&mut self, device: &Device, pages: u32) {
        let side = DEFAULT_ATLAS_PAGE_SIZE;
        let format = Self::format(self.kind);
        let grown = new_texture(&device.device, "atlas", format, side, side, pages);
        if self.pages > 0 {
            let mut encoder = device
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            encoder.copy_texture_to_texture(
                self.texture.as_image_copy(),
                grown.as_image_copy(),
                wgpu::Extent3d {
                    width: side,
                    height: side,
                    depth_or_array_layers: self.pages,
                },
            );
            // Submitted now so that it comes before the writes that follow.
            device.queue.submit([encoder.finish()]);
        }
        self.texture = grown;
        self.pages = pages;
    }

    fn view(&self) -> wgpu::TextureView {
        self.texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        })
    }
}

impl Gpu {
    fn new(device: Device, format: wgpu::TextureFormat, completed_frame: u64) -> Self {
        let raw = &device.device;
        let layouts = Layouts::new(raw);
        let sampler = raw.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let frame_uniforms = new_buffer(raw, "frame", 0, wgpu::BufferUsages::UNIFORM);
        let instances = || InstanceBuffer::new(raw, &layouts.instances, &frame_uniforms);
        let mono_atlas = Atlas::new(raw, AtlasTextureKind::Monochrome);
        let color_atlas = Atlas::new(raw, AtlasTextureKind::Polychrome);
        Self {
            pipelines: Pipelines::new(raw, &layouts, format),
            quads: instances(),
            shadows: instances(),
            underlines: instances(),
            glyphs: instances(),
            sprites: instances(),
            paths: instances(),
            overflow: instances(),
            decorations: instances(),
            grid_uniforms: new_buffer(raw, "grids", 0, wgpu::BufferUsages::UNIFORM),
            row_slots: new_buffer(raw, "row slots", 0, wgpu::BufferUsages::STORAGE),
            atlas_bindings: Self::bind_atlases(raw, &layouts, &sampler, &mono_atlas, &color_atlas),
            mono_atlas,
            color_atlas,
            textures: FxHashMap::default(),
            grids: FxHashMap::default(),
            completed_frame: Arc::new(AtomicU64::new(completed_frame)),
            frame_uniforms,
            sampler,
            layouts,
            device,
        }
    }

    fn bind_atlases(
        device: &wgpu::Device,
        layouts: &Layouts,
        sampler: &wgpu::Sampler,
        mono: &Atlas,
        color: &Atlas,
    ) -> wgpu::BindGroup {
        bind(
            device,
            &layouts.atlases,
            &[
                wgpu::BindingResource::TextureView(&mono.view()),
                wgpu::BindingResource::TextureView(&color.view()),
                wgpu::BindingResource::Sampler(sampler),
            ],
        )
    }

    fn add_texture(
        &mut self,
        id: TextureId,
        width: u32,
        height: u32,
        reserved: Option<usize>,
        generation: u64,
    ) {
        let texture = new_texture(
            &self.device.device,
            "image",
            wgpu::TextureFormat::Rgba8UnormSrgb,
            width,
            height,
            1,
        );
        let bindings = bind(
            &self.device.device,
            &self.layouts.image,
            &[
                wgpu::BindingResource::TextureView(
                    &texture.create_view(&wgpu::TextureViewDescriptor::default()),
                ),
                wgpu::BindingResource::Sampler(&self.sampler),
            ],
        );
        self.textures.insert(
            id,
            Texture {
                texture,
                bindings,
                reserved,
                generation,
            },
        );
    }

    /// Copies what changed in a [`MutableTexture`](crate::retained::MutableTexture)
    /// and returns how many bytes that was.
    fn sync_mutable_texture(&mut self, id: TextureId) -> usize {
        let known = self.textures.get(&id);
        if known.is_some_and(|texture| texture.reserved.is_some()) {
            return 0;
        }
        let generation = known.map_or(0, |texture| texture.generation);
        let Some(changed) = snapshot_mutable_texture_if_stale(id, generation) else {
            return 0;
        };
        let (width, height) = (changed.width, changed.height);
        let limit = self.device.max_texture_dimension;
        if width == 0 || height == 0 || width > limit || height > limit {
            return 0;
        }
        let whole = TextureDirtyRect {
            x: 0,
            y: 0,
            width,
            height,
        };
        let same_size = known.is_some_and(|known| {
            (known.texture.width(), known.texture.height()) == (width, height)
        });
        let areas = match changed.dirty_rects {
            Some(areas) if same_size => areas,
            Some(_) | None => vec![whole],
        };
        if !same_size {
            self.add_texture(id, width, height, None, 0);
        }
        let Some(texture) = self.textures.get_mut(&id) else {
            return 0;
        };
        texture.generation = changed.generation;
        let stride = width as usize * 4;
        let mut bytes = 0;
        for area in areas {
            let fits = area.x.saturating_add(area.width) <= width
                && area.y.saturating_add(area.height) <= height;
            if area.width == 0 || area.height == 0 || !fits {
                continue;
            }
            write_texture_rows(
                &self.device.queue,
                &texture.texture,
                0,
                area,
                &changed.pixels,
                area.y as usize * stride + area.x as usize * 4,
                stride as u32,
            );
            bytes += area.width as usize * area.height as usize * 4;
        }
        bytes
    }

    /// Brings a live grid's buffer up to date, uploading only rows that changed.
    fn sync_grid(
        &mut self,
        id: GridId,
        cols: usize,
        cells: &[GridCellInstance],
        slot_generations: &[u64],
        stats: &mut FrameStats,
    ) -> wgpu::Buffer {
        let bytes: &[u8] = bytemuck::cast_slice(cells);
        let row_bytes = cols * size_of::<GridCellInstance>();
        if !self
            .grids
            .get(&id)
            .is_some_and(|grid| grid.buffer.size() >= bytes.len() as u64)
        {
            stats.grid_buffers += 1;
            let usage = wgpu::BufferUsages::STORAGE;
            let buffer = new_buffer(&self.device.device, "cells", bytes.len(), usage);
            let grid = GridCells {
                buffer,
                cols,
                slot_generations: Vec::new(),
            };
            self.grids.insert(id, grid);
        }
        let Some(grid) = self.grids.get_mut(&id) else {
            unreachable!("the grid was just inserted");
        };
        let comparable = grid.cols == cols && grid.slot_generations.len() == slot_generations.len();
        let changed = |slot: usize| {
            !comparable || grid.slot_generations.get(slot) != slot_generations.get(slot)
        };
        let mut slot = 0;
        while slot < slot_generations.len() {
            let start = slot;
            while slot < slot_generations.len() && changed(slot) {
                slot += 1;
            }
            if slot > start {
                let range = start * row_bytes..slot * row_bytes;
                stats.grid_bytes += range.len();
                self.device
                    .queue
                    .write_buffer(&grid.buffer, range.start as u64, &bytes[range]);
            }
            slot += 1;
        }
        grid.cols = cols;
        grid.slot_generations.clear();
        grid.slot_generations.extend_from_slice(slot_generations);
        grid.buffer.clone()
    }

    /// Uploads what `scene` refers to.
    fn write_scene(&mut self, scene: &Scene, width: u32, height: u32, stats: &mut FrameStats) {
        for step in &scene.steps {
            if let StepKind::Sprites(texture) = step.kind {
                stats.texture_bytes += self.sync_mutable_texture(texture);
            }
        }
        self.device.queue.write_buffer(
            &self.frame_uniforms,
            0,
            bytemuck::bytes_of(&FrameUniforms::new(width, height)),
        );
        let device = &self.device;
        let layout = &self.layouts.instances;
        let frame = &self.frame_uniforms;
        self.quads.write(device, layout, frame, &scene.quads);
        self.shadows.write(device, layout, frame, &scene.shadows);
        self.underlines
            .write(device, layout, frame, &scene.underlines);
        self.glyphs.write(device, layout, frame, &scene.glyphs);
        self.sprites.write(device, layout, frame, &scene.sprites);
        self.paths.write(device, layout, frame, &scene.paths);
        self.overflow.write(device, layout, frame, &scene.overflow);
        self.decorations
            .write(device, layout, frame, &scene.decorations);
        write_growing(
            device,
            &mut self.row_slots,
            "row slots",
            wgpu::BufferUsages::STORAGE,
            bytemuck::cast_slice(&scene.row_slots),
        );
        let mut uniforms = vec![0_u8; scene.grids.len() * UNIFORM_STRIDE];
        for (slot, grid) in uniforms.chunks_mut(UNIFORM_STRIDE).zip(&scene.grids) {
            slot[..size_of::<GridUniforms>()].copy_from_slice(bytemuck::bytes_of(&grid.uniforms));
        }
        write_growing(
            device,
            &mut self.grid_uniforms,
            "grids",
            wgpu::BufferUsages::UNIFORM,
            &uniforms,
        );
    }

    fn bind_grid(&self, grid: &Grid) -> wgpu::BindGroup {
        bind(
            &self.device.device,
            &self.layouts.grid,
            &[
                wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &self.grid_uniforms,
                    offset: 0,
                    size: wgpu::BufferSize::new(size_of::<GridUniforms>() as u64),
                }),
                self.row_slots.as_entire_binding(),
                // Decorations can be drawn without cells but need a binding.
                grid.cells
                    .as_ref()
                    .unwrap_or(&self.row_slots)
                    .as_entire_binding(),
            ],
        )
    }

    fn draw_scene(&self, scene: &Scene, pass: &mut wgpu::RenderPass<'_>) -> usize {
        let grids: Vec<_> = scene
            .grids
            .iter()
            .map(|grid| self.bind_grid(grid))
            .collect();
        let pipelines = &self.pipelines;
        let mut draw_calls = 0;
        for step in &scene.steps {
            let (pipeline, instances) = match step.kind {
                StepKind::Quads => (&pipelines.quad, &self.quads),
                StepKind::Shadows => (&pipelines.shadow, &self.shadows),
                StepKind::Underlines => (&pipelines.underline, &self.underlines),
                StepKind::Glyphs => (&pipelines.glyph, &self.glyphs),
                StepKind::Paths => (&pipelines.path, &self.paths),
                StepKind::Sprites(_) => (&pipelines.sprite, &self.sprites),
                StepKind::GridBackground(_) => (&pipelines.grid_background, &self.quads),
                StepKind::GridGlyphs(_) => (&pipelines.grid_glyph, &self.overflow),
                StepKind::GridOverflow(_) => (&pipelines.grid_overflow, &self.overflow),
                StepKind::GridDecorations(_) => (&pipelines.decoration, &self.decorations),
            };
            match step.kind {
                StepKind::Sprites(texture) => {
                    let Some(texture) = self.textures.get(&texture) else {
                        continue;
                    };
                    pass.set_bind_group(1, &texture.bindings, &[]);
                }
                StepKind::Glyphs => pass.set_bind_group(1, &self.atlas_bindings, &[]),
                StepKind::GridBackground(grid)
                | StepKind::GridGlyphs(grid)
                | StepKind::GridOverflow(grid)
                | StepKind::GridDecorations(grid) => {
                    pass.set_bind_group(1, &self.atlas_bindings, &[]);
                    pass.set_bind_group(2, &grids[grid], &[(grid * UNIFORM_STRIDE) as u32]);
                }
                StepKind::Quads | StepKind::Shadows | StepKind::Underlines | StepKind::Paths => {}
            }
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &instances.bindings, &[]);
            if step.kind == StepKind::Paths {
                pass.draw(step.range.clone(), 0..1);
            } else {
                pass.draw(0..4, step.range.clone());
            }
            draw_calls += 1;
        }
        draw_calls
    }
}

impl WgpuGpu {
    /// Draws into an image, which [`Self::readback_offscreen_bgra`] returns.
    pub fn new_offscreen(width: u32, height: u32, scale_factor: f32) -> Result<Self, GpuError> {
        let instance = device::new_instance();
        let (device, _) = Device::open(&instance, None)?;
        let limit = device.max_texture_dimension;
        let target = device::image_target(&device, width.clamp(1, limit), height.clamp(1, limit));
        Ok(Self::with_target(instance, device, target, scale_factor))
    }

    /// Draws into `window`.
    pub fn new_for_window(
        window: Arc<dyn wgpu::DisplayAndWindowHandle>,
        viewport: Size<DevicePixels>,
        scale_factor: f32,
    ) -> Result<Self, GpuError> {
        let instance = device::new_instance();
        let surface = device::create_surface(&instance, &window)?;
        let (device, adapter) = Device::open(&instance, Some(&surface))?;
        let (width, height) = Self::clamp_viewport(&device, viewport);
        let config = device::surface_config(&surface, &adapter, width, height)?;
        surface.configure(&device.device, &config);
        let target = Target::Window {
            window,
            surface,
            config,
        };
        Ok(Self::with_target(instance, device, target, scale_factor))
    }

    fn with_target(
        instance: wgpu::Instance,
        device: Device,
        target: Target,
        scale_factor: f32,
    ) -> Self {
        Self {
            gpu: Gpu::new(device, target.format(), 0),
            instance,
            target,
            scene: Scene::default(),
            scale_factor,
            frame_index: 0,
            vram_budget: VramBudget::default(),
            stats: FrameStats::default(),
        }
    }

    fn clamp_viewport(device: &Device, viewport: Size<DevicePixels>) -> (u32, u32) {
        let clamp = |side: DevicePixels| {
            u32::try_from(side.0)
                .unwrap_or(0)
                .clamp(1, device.max_texture_dimension)
        };
        (clamp(viewport.width), clamp(viewport.height))
    }

    /// Returns what the last frame cost.
    pub const fn last_frame(&self) -> FrameStats {
        self.stats
    }

    /// Returns the name of the GPU in use.
    pub fn gpu_name(&self) -> &str {
        &self.gpu.device.name
    }

    /// Returns the last error `wgpu` reported on its own.
    pub fn last_error(&self) -> Option<String> {
        self.gpu.device.last_error()
    }

    /// Waits until the GPU has finished every submitted frame.
    pub fn wait_idle(&self) {
        // A failed wait means the device is lost, which its callback records.
        let _waited = self
            .gpu
            .device
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .is_ok();
    }

    /// Loses the GPU, as a driver reset would.
    #[cfg(any(test, feature = "test-support"))]
    pub fn lose_device(&self) {
        self.gpu.device.device.destroy();
        self.wait_idle();
    }

    /// Reads back the offscreen image as BGRA bytes.
    #[cfg(any(test, feature = "test-support"))]
    pub fn readback_offscreen_bgra(&self) -> Result<Vec<u8>, GpuError> {
        let Target::Image { texture } = &self.target else {
            return Err(GpuError::Backend("only an image can be read back".into()));
        };
        let device = &self.gpu.device;
        let row = texture.width() as usize * 4;
        let padded = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize);
        let buffer = new_buffer(
            &device.device,
            "readback",
            padded * texture.height() as usize,
            wgpu::BufferUsages::MAP_READ,
        );
        let mut encoder = device
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded as u32),
                    rows_per_image: None,
                },
            },
            texture.size(),
        );
        device.queue.submit([encoder.finish()]);
        buffer.map_async(wgpu::MapMode::Read, .., |_| {});
        self.wait_idle();
        if let Some(error) = self.last_error() {
            return Err(GpuError::Backend(error));
        }
        let mapped = buffer
            .get_mapped_range(..)
            .map_err(|error| GpuError::Backend(error.to_string()))?;
        Ok(mapped
            .chunks(padded)
            .take(texture.height() as usize)
            .flat_map(|line| line[..row].iter().copied())
            .collect())
    }

    fn check_pixels(expected: Option<usize>, pixels: &[u8]) -> Result<usize, GpuError> {
        let expected = expected.unwrap_or(usize::MAX);
        if pixels.len() == expected {
            Ok(expected)
        } else {
            Err(GpuError::PixelBufferMismatch {
                expected,
                actual: pixels.len(),
            })
        }
    }

    fn check_not_lost(&self) -> Result<(), GpuError> {
        if self.gpu.device.is_lost() {
            return Err(GpuError::Backend("the GPU was lost".into()));
        }
        Ok(())
    }

    /// The size of a cell when the caller does not give one.
    fn default_cell_size(&self) -> Size<ScaledPixels> {
        let scale = if self.scale_factor.is_finite() {
            self.scale_factor.max(1.0)
        } else {
            1.0
        };
        Size::new(ScaledPixels(8.0 * scale), ScaledPixels(16.0 * scale))
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_grid(
        &mut self,
        id: Option<(GridId, &[u64])>,
        bounds: Bounds<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        cell_size: Size<ScaledPixels>,
        row_slots: &[u32],
        cells: &[GridCellInstance],
        overflow_glyphs: &[OverflowGlyph],
        decorations: &[GridDecorationInstance],
        placements: &[TexturePlacementRef],
    ) {
        self.scene
            .placements(placements, TextureLayer::BelowBackground);

        let index = self.scene.grids.len();
        let cell = [cell_size.width.0, cell_size.height.0];
        let origin = [bounds.origin.x.0, bounds.origin.y.0];
        let placed = origin.iter().chain(&cell).all(|side| side.is_finite())
            && cell.iter().all(|side| *side > 0.0);
        let rows = if placed { row_slots.len() } else { 0 };
        let cols = cells.len().checked_div(rows).unwrap_or(0);
        let clip = rect(clip);
        let has_cells = clip.is_some() && cols > 0;
        if let Some(clip) = clip {
            let buffer = has_cells.then(|| {
                let persistent = id.filter(|(id, generations)| {
                    is_grid_live(*id) && generations.len() == rows && rows * cols == cells.len()
                });
                if let Some((id, generations)) = persistent {
                    self.gpu
                        .sync_grid(id, cols, cells, generations, &mut self.stats)
                } else {
                    let bytes = bytemuck::cast_slice(cells);
                    let device = &self.gpu.device;
                    let usage = wgpu::BufferUsages::STORAGE;
                    let buffer = new_buffer(&device.device, "cells", bytes.len(), usage);
                    device.queue.write_buffer(&buffer, 0, bytes);
                    self.stats.grid_bytes += bytes.len();
                    buffer
                }
            });
            let uniforms = GridUniforms {
                origin,
                cell: cell.map(|side| side.max(1.0)),
                clip,
                rows: rows as u32,
                cols: cols as u32,
                first_row: self.scene.row_slots.len() as u32,
                pad: 0,
            };
            self.scene.row_slots.extend_from_slice(row_slots);
            self.scene.grids.push(Grid {
                uniforms,
                cells: buffer,
            });
        }

        if has_cells {
            self.scene
                .step(StepKind::GridBackground(index), 0..rows * cols);
        }
        self.scene.placements(placements, TextureLayer::BelowText);
        if has_cells {
            self.scene.step(StepKind::GridGlyphs(index), 0..rows * cols);
            let start = self.scene.overflow.len();
            self.scene.overflow.extend_from_slice(overflow_glyphs);
            let end = self.scene.overflow.len();
            self.scene.step(StepKind::GridOverflow(index), start..end);
        }
        if clip.is_some() {
            let start = self.scene.decorations.len();
            self.scene
                .decorations
                .extend(decorations.iter().filter(|line| {
                    line.bounds.iter().all(|side| side.is_finite())
                        && line.bounds[2] > 0.0
                        && line.bounds[3] > 0.0
                }));
            let end = self.scene.decorations.len();
            self.scene
                .step(StepKind::GridDecorations(index), start..end);
        }
        self.scene.placements(placements, TextureLayer::AboveText);
    }

    fn release_textures(&mut self) {
        for (id, texture) in self.gpu.textures.drain() {
            if let Some(bytes) = texture.reserved {
                self.vram_budget.release(bytes);
                free_texture_id(id);
            }
        }
    }
}

impl Drop for WgpuGpu {
    fn drop(&mut self) {
        self.release_textures();
    }
}

impl GpuBackend for WgpuGpu {
    fn begin_frame(&mut self, viewport: Size<DevicePixels>, scale_factor: f32) {
        self.scene.clear();
        self.stats = FrameStats::default();
        self.scale_factor = scale_factor;
        if !self.gpu.device.is_lost() {
            let (width, height) = Self::clamp_viewport(&self.gpu.device, viewport);
            self.target.resize(&self.gpu.device, width, height);
        }
    }

    fn draw_quad(&mut self, quad: &QuadPrimitive) {
        if let Some(quad) = Quad::new(quad) {
            let start = self.scene.quads.len();
            self.scene.quads.push(quad);
            self.scene.step(StepKind::Quads, start..start + 1);
        }
    }

    fn draw_shadow(&mut self, shadow: &ShadowPrimitive) {
        if let Some(shadow) = Shadow::new(shadow) {
            let start = self.scene.shadows.len();
            self.scene.shadows.push(shadow);
            self.scene.step(StepKind::Shadows, start..start + 1);
        }
    }

    fn draw_glyph(&mut self, glyph: &GlyphPrimitive) {
        if let Some(glyph) = Glyph::new(glyph) {
            let start = self.scene.glyphs.len();
            self.scene.glyphs.push(glyph);
            self.scene.step(StepKind::Glyphs, start..start + 1);
        }
    }

    fn draw_sprite(&mut self, sprite: &SpritePrimitive) {
        self.scene.sprite(
            sprite.texture,
            Sprite::new(sprite.bounds, sprite.clip, sprite.source_uv, sprite.opacity),
        );
    }

    fn draw_path(&mut self, path: &PathPrimitive) {
        let start = self.scene.paths.len();
        self.scene.paths.extend(PathVertex::all(path));
        let end = self.scene.paths.len();
        self.scene.step(StepKind::Paths, start..end);
    }

    fn draw_underline(&mut self, underline: &UnderlinePrimitive) {
        if let Some(underline) = Underline::new(underline) {
            let start = self.scene.underlines.len();
            self.scene.underlines.push(underline);
            self.scene.step(StepKind::Underlines, start..start + 1);
        }
    }

    fn draw_retained_grid(
        &mut self,
        origin: Point<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        row_slots: &[u32],
        cells: &[GridCellInstance],
        decorations: &[GridDecorationInstance],
        placements: &[TexturePlacementRef],
    ) {
        let bounds = Bounds::new(origin, Size::default());
        self.draw_retained_grid_in_bounds(bounds, clip, row_slots, cells, decorations, placements);
    }

    fn draw_retained_grid_in_bounds(
        &mut self,
        bounds: Bounds<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        row_slots: &[u32],
        cells: &[GridCellInstance],
        decorations: &[GridDecorationInstance],
        placements: &[TexturePlacementRef],
    ) {
        let cell_size = self.default_cell_size();
        self.draw_grid(
            None,
            bounds,
            clip,
            cell_size,
            row_slots,
            cells,
            &[],
            decorations,
            placements,
        );
    }

    fn draw_retained_grid_surface(
        &mut self,
        bounds: Bounds<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        cell_size: Size<ScaledPixels>,
        row_slots: &[u32],
        cells: &[GridCellInstance],
        overflow_glyphs: &[OverflowGlyph],
        decorations: &[GridDecorationInstance],
        placements: &[TexturePlacementRef],
    ) {
        self.draw_grid(
            None,
            bounds,
            clip,
            cell_size,
            row_slots,
            cells,
            overflow_glyphs,
            decorations,
            placements,
        );
    }

    fn draw_retained_grid_retained(
        &mut self,
        grid_id: GridId,
        bounds: Bounds<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        cell_size: Size<ScaledPixels>,
        row_slots: &[u32],
        cells: &[GridCellInstance],
        slot_generations: &[u64],
        overflow_glyphs: &[OverflowGlyph],
        decorations: &[GridDecorationInstance],
        placements: &[TexturePlacementRef],
    ) {
        self.draw_grid(
            Some((grid_id, slot_generations)),
            bounds,
            clip,
            cell_size,
            row_slots,
            cells,
            overflow_glyphs,
            decorations,
            placements,
        );
    }

    fn end_frame(&mut self) {
        if self.gpu.device.is_lost() {
            return;
        }
        self.gpu
            .textures
            .retain(|id, texture| texture.reserved.is_some() || is_mutable_texture_live(*id));
        self.gpu.grids.retain(|id, _| is_grid_live(*id));

        let (width, height) = self.target.size();
        self.gpu
            .write_scene(&self.scene, width, height, &mut self.stats);
        let frame = self.target.next_frame(&self.instance, &self.gpu.device);
        let commands = frame.as_ref().map(|frame| {
            let mut encoder = self
                .gpu
                .device
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("window"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: frame.view(),
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                self.stats.draw_calls = self.gpu.draw_scene(&self.scene, &mut pass);
            }
            encoder.finish()
        });
        self.stats.shown = frame.is_some();

        // Uploads need a submission even when there is nothing to draw into,
        // and the window counts that frame too.
        let queue = &self.gpu.device.queue;
        queue.submit(commands);
        if let Some(device::Frame::Window(_, texture)) = frame {
            queue.present(texture);
        }
        self.frame_index += 1;
        let index = self.frame_index;
        let completed = Arc::clone(&self.gpu.completed_frame);
        queue.on_submitted_work_done(move || {
            completed.fetch_max(index, Ordering::AcqRel);
        });
    }

    fn create_texture(
        &mut self,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Result<TextureId, GpuError> {
        let max = self.gpu.device.max_texture_dimension;
        if width == 0 || height == 0 || width > max || height > max {
            return Err(GpuError::InvalidDimensions { width, height, max });
        }
        let bytes = Self::check_pixels(Some(width as usize * height as usize * 4), pixels)?;
        self.check_not_lost()?;
        self.vram_budget
            .try_reserve(bytes)
            .map_err(GpuError::VramBudgetExceeded)?;
        let id = alloc_texture_id();
        self.gpu.add_texture(id, width, height, Some(bytes), 0);
        self.update_texture(id, 0, 0, width, height, pixels)?;
        Ok(id)
    }

    fn update_texture(
        &mut self,
        id: TextureId,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Result<(), GpuError> {
        let texture = match self.gpu.textures.get(&id) {
            Some(texture) if texture.reserved.is_some() => &texture.texture,
            Some(_) | None => return Err(GpuError::InvalidTexture(id)),
        };
        let inside = |start: u32, length: u32, limit: u32| {
            start.checked_add(length).is_some_and(|end| end <= limit)
        };
        if !inside(x, width, texture.width()) || !inside(y, height, texture.height()) {
            return Err(GpuError::OutOfBoundsRegion);
        }
        Self::check_pixels(Some(width as usize * height as usize * 4), pixels)?;
        if width > 0 && height > 0 {
            let area = TextureDirtyRect {
                x,
                y,
                width,
                height,
            };
            write_texture(&self.gpu.device.queue, texture, 0, area, pixels);
        }
        Ok(())
    }

    fn retire_texture(&mut self, id: TextureId) {
        if let Some(texture) = self.gpu.textures.remove(&id)
            && let Some(bytes) = texture.reserved
        {
            self.vram_budget.release(bytes);
            free_texture_id(id);
        }
    }

    fn upload_atlas_tile(
        &mut self,
        kind: AtlasTextureKind,
        page: u16,
        origin: Point<DevicePixels>,
        size: Size<DevicePixels>,
        pixels: &[u8],
    ) -> Result<(), GpuError> {
        let side = |value: DevicePixels| u32::try_from(value.0).ok();
        let (Some(x), Some(y), Some(width), Some(height)) = (
            side(origin.x),
            side(origin.y),
            side(size.width),
            side(size.height),
        ) else {
            return Err(GpuError::OutOfBoundsRegion);
        };
        let max = DEFAULT_ATLAS_PAGE_SIZE;
        if width == 0 || height == 0 || width > max || height > max {
            return Err(GpuError::InvalidDimensions { width, height, max });
        }
        let bytes = width as usize * height as usize * Atlas::channels(kind);
        Self::check_pixels(Some(bytes), pixels)?;
        self.check_not_lost()?;

        let gpu = &mut self.gpu;
        let atlas = match kind {
            AtlasTextureKind::Monochrome => &mut gpu.mono_atlas,
            AtlasTextureKind::Polychrome => &mut gpu.color_atlas,
        };
        let pages = u32::from(page) + 1;
        if x > max - width || y > max - height || pages > atlas.page_limit() {
            return Err(GpuError::OutOfBoundsRegion);
        }
        let grows = pages > atlas.pages;
        if grows {
            atlas.grow(&gpu.device, pages);
        }
        let area = TextureDirtyRect {
            x,
            y,
            width,
            height,
        };
        write_texture(
            &gpu.device.queue,
            &atlas.texture,
            u32::from(page),
            area,
            pixels,
        );
        if grows {
            gpu.atlas_bindings = Gpu::bind_atlases(
                &gpu.device.device,
                &gpu.layouts,
                &gpu.sampler,
                &gpu.mono_atlas,
                &gpu.color_atlas,
            );
        }
        Ok(())
    }

    fn max_texture_dimension(&self) -> u32 {
        self.gpu.device.max_texture_dimension
    }

    /// Always 0: the window keeps the glyph cache, and this only stores pixels.
    fn atlas_tile_count(&self) -> usize {
        0
    }

    fn live_texture_bytes(&self) -> usize {
        self.vram_budget.used_bytes() + total_live_mutable_texture_bytes()
    }

    fn completed_frame(&self) -> u64 {
        self.gpu.device.poll();
        self.gpu.completed_frame.load(Ordering::Acquire)
    }

    fn recover_lost_device(&mut self) -> bool {
        if !self.gpu.device.is_lost() {
            return false;
        }
        let surface = match &self.target {
            Target::Image { .. } => None,
            Target::Window { surface, .. } => Some(surface),
        };
        let Ok((device, _)) = Device::open(&self.instance, surface) else {
            return false;
        };
        match &mut self.target {
            Target::Image { texture } => {
                let (width, height) = (texture.width(), texture.height());
                self.target = device::image_target(&device, width, height);
            }
            Target::Window {
                surface, config, ..
            } => surface.configure(&device.device, config),
        }
        self.release_textures();
        // Frames of the lost GPU will never use anything again.
        self.gpu = Gpu::new(device, self.target.format(), self.frame_index);
        true
    }
}
```

- [x] **Step 9: Test and lint side by side**

```sh
(CARGO_TARGET_DIR=target/lint cargo clippy -p sprite-ui --all-targets -- -D warnings) & lint=$!
cargo test -p sprite-ui; tests=$?
wait $lint && [ $tests -eq 0 ] && cargo fmt --all --check && echo PASS
```

Expected: the 21 tests in `gpu::wgpu` pass with the rest of the crate, then `PASS`.

- [x] **Step 10: Commit**

```sh
git add Cargo.toml Cargo.lock crates/sprite-ui
git commit -m "feat(sprite-ui): draw with wgpu on Linux (#192)"
```

---

### Task 2: Recover from a lost GPU

**Files:**
- Modify: `crates/sprite-ui/src/gpu/atlas.rs`, `crates/sprite-ui/src/window.rs`
- Test: the `tests` module in `window.rs`

**Interfaces:**
- Consumes: `GpuBackend::recover_lost_device() -> bool`, `WgpuGpu::new_offscreen`, `readback_offscreen_bgra` and `lose_device` from Task 1; `CosmicTextBackend` from the font step.
- Produces: `BoundedAtlas::tiles(&self) -> impl Iterator<Item = (K, AtlasTile)>`. `Window` recovers by itself after presenting a frame; callers do nothing.

- [x] **Step 1: Write the tests**

Apply the part of this diff that is inside `mod tests`. It turns the macOS test `live_text_and_render_image_produce_lit_metal_pixels` into one that runs on both systems, which #192 requires, and adds `a_lost_gpu_is_replaced_and_draws_the_same_frame`.

```diff
diff --git a/crates/sprite-ui/src/window.rs b/crates/sprite-ui/src/window.rs
index 60613fc..2a4dce6 100644
--- a/crates/sprite-ui/src/window.rs
+++ b/crates/sprite-ui/src/window.rs
@@ -359,6 +359,17 @@ impl WindowGlyphKey {
             is_emoji: params.is_emoji,
         }
     }
+
+    const fn params(self) -> RenderGlyphParams {
+        RenderGlyphParams {
+            font_id: self.font_id,
+            glyph_id: self.glyph_id,
+            font_size: px(f32::from_bits(self.font_size_bits)),
+            subpixel_variant: point(self.subpixel_x, self.subpixel_y),
+            scale_factor: f32::from_bits(self.scale_bits),
+            is_emoji: self.is_emoji,
+        }
+    }
 }
 
 /// Complete window runtime holding layout engine, scene graph, hitboxes, focus tree,
@@ -2323,6 +2334,52 @@ impl Window {
         self.glyph_frame_index = self.glyph_frame_index.wrapping_add(1);
         let _reclaimed_mono = self.glyph_atlas_mono.reclaim_retired(completed);
         let _reclaimed_poly = self.glyph_atlas_poly.reclaim_retired(completed);
+        if let Some(gpu) = self.platform_window.gpu_backend_mut()
+            && gpu.recover_lost_device()
+        {
+            self.restore_glyphs();
+            // The next draw uploads these again.
+            self.render_image_textures.clear();
+            self.refresh();
+        }
+    }
+
+    /// Uploads every cached glyph again after the GPU was lost, each to the
+    /// place it had, because terminal grids remember those places.
+    fn restore_glyphs(&mut self) {
+        let Some(gpu) = self.platform_window.gpu_backend_mut() else {
+            return;
+        };
+        let backend = self.text_system.backend();
+        for (key, tile) in self
+            .glyph_atlas_mono
+            .tiles()
+            .chain(self.glyph_atlas_poly.tiles())
+        {
+            let params = key.params();
+            let raster_bounds = self
+                .glyph_raster_bounds
+                .get(&key)
+                .copied()
+                .unwrap_or_default();
+            let Ok((size, pixels)) = backend.rasterize_glyph(&params, raster_bounds) else {
+                continue;
+            };
+            let Ok(page) = u16::try_from(tile.texture_id.index) else {
+                continue;
+            };
+            if size == tile.bounds.size {
+                let _uploaded = gpu
+                    .upload_atlas_tile(
+                        tile.texture_id.kind,
+                        page,
+                        tile.bounds.origin,
+                        size,
+                        &pixels,
+                    )
+                    .is_ok();
+            }
+        }
     }
 
     /// Returns the number of distinct ordering regions in the last rendered scene.
@@ -4148,80 +4205,106 @@ mod tests {
     }
 
     #[cfg(target_os = "macos")]
-    #[test]
-    fn live_text_and_render_image_produce_lit_metal_pixels() {
-        use crate::gpu::MetalGpu;
-        use crate::id::WindowId;
-        use crate::platform::macos::CoreTextBackend;
+    use crate::gpu::MetalGpu as OffscreenGpu;
+    #[cfg(target_os = "linux")]
+    use crate::gpu::WgpuGpu as OffscreenGpu;
+    #[cfg(target_os = "linux")]
+    use crate::platform::linux::CosmicTextBackend as NativeTextBackend;
+    #[cfg(target_os = "macos")]
+    use crate::platform::macos::CoreTextBackend as NativeTextBackend;
+
+    #[cfg(any(target_os = "linux", target_os = "macos"))]
+    struct OffscreenWindow {
+        bounds: Bounds<Pixels>,
+        scale_factor: f32,
+        gpu: OffscreenGpu,
+        input_handler: Option<PlatformInputHandler>,
+    }
+
+    #[cfg(any(target_os = "linux", target_os = "macos"))]
+    impl PlatformWindow for OffscreenWindow {
+        fn bounds(&self) -> Bounds<Pixels> {
+            self.bounds
+        }
+        fn content_size(&self) -> Size<Pixels> {
+            self.bounds.size
+        }
+        fn resize(&mut self, size: Size<Pixels>) {
+            self.bounds.size = size;
+        }
+        fn scale_factor(&self) -> f32 {
+            self.scale_factor
+        }
+        fn mouse_position(&self) -> Point<Pixels> {
+            Point::default()
+        }
+        fn modifiers(&self) -> Modifiers {
+            Modifiers::none()
+        }
+        fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
+            self.input_handler = Some(input_handler);
+        }
+        fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
+            self.input_handler.take()
+        }
+        fn activate(&self) {}
+        fn is_active(&self) -> bool {
+            true
+        }
+        fn set_title(&mut self, _: &str) {}
+        fn gpu_backend_mut(&mut self) -> Option<&mut dyn GpuBackend> {
+            Some(&mut self.gpu)
+        }
+        fn as_any_mut(&mut self) -> &mut dyn Any {
+            self
+        }
+    }
+
+    const DEV_W: u32 = 160;
+    const DEV_H: u32 = 64;
+    const SCALE: f32 = 2.0;
+
+    #[cfg(any(target_os = "linux", target_os = "macos"))]
+    impl OffscreenWindow {
+        fn open() -> (Window, Arc<TextSystem>) {
+            use crate::id::WindowId;
+
+            let gpu = OffscreenGpu::new_offscreen(DEV_W, DEV_H, SCALE).expect("offscreen GPU");
+            let platform_window = Self {
+                bounds: Bounds::new(
+                    Point::default(),
+                    size(px(DEV_W as f32 / SCALE), px(DEV_H as f32 / SCALE)),
+                ),
+                scale_factor: SCALE,
+                gpu,
+                input_handler: None,
+            };
+            let text_system = Arc::new(TextSystem::new(Arc::new(NativeTextBackend::new())));
+            let window = Window::new(
+                AnyWindowHandle::new(WindowId::from(1), TypeId::of::<crate::view::EmptyView>()),
+                Box::new(platform_window),
+                Arc::clone(&text_system),
+                Rc::new(WindowInvalidator::new()),
+            );
+            (window, text_system)
+        }
+
+        fn of(window: &mut Window) -> &mut Self {
+            window
+                .platform_window
+                .as_any_mut()
+                .downcast_mut::<Self>()
+                .expect("OffscreenWindow")
+        }
+    }
+
+    #[cfg(any(target_os = "linux", target_os = "macos"))]
+    fn paint_text_and_image(
+        window: &mut Window,
+        text_system: &TextSystem,
+        image: &crate::widgets::RenderImage,
+    ) {
         use crate::platform::{TextRun, font};
-        use crate::widgets::RenderImage;
-
-        struct OffscreenMetalWindow {
-            bounds: Bounds<Pixels>,
-            scale_factor: f32,
-            gpu: MetalGpu,
-            input_handler: Option<PlatformInputHandler>,
-        }
-
-        impl PlatformWindow for OffscreenMetalWindow {
-            fn bounds(&self) -> Bounds<Pixels> {
-                self.bounds
-            }
-            fn content_size(&self) -> Size<Pixels> {
-                self.bounds.size
-            }
-            fn resize(&mut self, size: Size<Pixels>) {
-                self.bounds.size = size;
-            }
-            fn scale_factor(&self) -> f32 {
-                self.scale_factor
-            }
-            fn mouse_position(&self) -> Point<Pixels> {
-                Point::default()
-            }
-            fn modifiers(&self) -> Modifiers {
-                Modifiers::none()
-            }
-            fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
-                self.input_handler = Some(input_handler);
-            }
-            fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
-                self.input_handler.take()
-            }
-            fn activate(&self) {}
-            fn is_active(&self) -> bool {
-                true
-            }
-            fn set_title(&mut self, _: &str) {}
-            fn gpu_backend_mut(&mut self) -> Option<&mut dyn GpuBackend> {
-                Some(&mut self.gpu)
-            }
-            fn as_any_mut(&mut self) -> &mut dyn Any {
-                self
-            }
-        }
-
-        const DEV_W: u32 = 160;
-        const DEV_H: u32 = 64;
-        const SCALE: f32 = 2.0;
-
-        let gpu = MetalGpu::new_offscreen(DEV_W, DEV_H, SCALE).expect("offscreen MetalGpu");
-        let platform_window = OffscreenMetalWindow {
-            bounds: Bounds::new(
-                Point::default(),
-                size(px(DEV_W as f32 / SCALE), px(DEV_H as f32 / SCALE)),
-            ),
-            scale_factor: SCALE,
-            gpu,
-            input_handler: None,
-        };
-        let text_system = Arc::new(TextSystem::new(Arc::new(CoreTextBackend::new())));
-        let mut window = Window::new(
-            AnyWindowHandle::new(WindowId::from(1), TypeId::of::<crate::view::EmptyView>()),
-            Box::new(platform_window),
-            Arc::clone(&text_system),
-            Rc::new(WindowInvalidator::new()),
-        );
 
         let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
         let mut app_guard = app_cell.borrow_mut();
@@ -4241,29 +4324,31 @@ mod tests {
         };
         let shaped = text_system.shape_line(text, px(16.0), &[run], None);
         shaped
-            .paint(point(px(4.0), px(4.0)), px(20.0), &mut window, app)
+            .paint(point(px(4.0), px(4.0)), px(20.0), window, app)
             .expect("ShapedLine::paint");
 
-        // 2. Paint a 16x16 solid red RenderImage in the right half (logical x: 56..72, y: 8..24).
-        let red_rgba: Vec<u8> = [255_u8, 0, 0, 255].repeat(16 * 16);
-        let red_image = RenderImage::from_rgba(16, 16, red_rgba).expect("RenderImage::from_rgba");
+        // 2. Paint the image in the right half (logical x: 56..72, y: 8..24).
         window.paint_image(
             Bounds::new(point(px(56.0), px(8.0)), size(px(16.0), px(16.0))),
             Corners::all(px(0.0)),
-            &red_image,
+            image,
             false,
         );
 
         window.next_frame.scene.finish();
         std::mem::swap(&mut window.rendered_frame, &mut window.next_frame);
         window.present_to_platform();
+    }
 
-        let pw = window
-            .platform_window
-            .as_any_mut()
-            .downcast_mut::<OffscreenMetalWindow>()
-            .expect("OffscreenMetalWindow");
-        let bgra = pw
+    #[cfg(any(target_os = "linux", target_os = "macos"))]
+    #[test]
+    fn live_text_and_render_image_produce_lit_pixels() {
+        let (mut window, text_system) = OffscreenWindow::open();
+        let red_rgba: Vec<u8> = [255_u8, 0, 0, 255].repeat(16 * 16);
+        let red_image = crate::widgets::RenderImage::from_rgba(16, 16, red_rgba)
+            .expect("RenderImage::from_rgba");
+        paint_text_and_image(&mut window, &text_system, &red_image);
+        let bgra = OffscreenWindow::of(&mut window)
             .gpu
             .readback_offscreen_bgra()
             .expect("readback_offscreen_bgra");
@@ -4301,4 +4386,44 @@ mod tests {
         }
         assert!(red_image_pixels > 0);
     }
+
+    #[cfg(target_os = "linux")]
+    #[test]
+    fn a_lost_gpu_is_replaced_and_draws_the_same_frame() {
+        let (mut window, text_system) = OffscreenWindow::open();
+        let image = crate::widgets::RenderImage::from_rgba(1, 1, vec![255, 0, 0, 255])
+            .expect("RenderImage::from_rgba");
+        let pixels = |window: &mut Window| {
+            OffscreenWindow::of(window)
+                .gpu
+                .readback_offscreen_bgra()
+                .expect("readback_offscreen_bgra")
+        };
+        paint_text_and_image(&mut window, &text_system, &image);
+        let before = pixels(&mut window);
+        let cached = window.glyph_atlas_mono.tile_count();
+        assert!(cached > 0);
+        window.dirty = false;
+
+        OffscreenWindow::of(&mut window).gpu.lose_device();
+        window.present_to_platform();
+        assert!(window.dirty, "the window must draw again");
+        assert!(window.render_image_textures.is_empty());
+
+        // The glyphs are back in place: the old scene draws them, without the image.
+        window.present_to_platform();
+        let restored = pixels(&mut window);
+        let text = |pixels: &[u8]| -> Vec<u8> {
+            pixels
+                .chunks(DEV_W as usize * 4)
+                .flat_map(|row| row[..96 * 4].to_vec())
+                .collect()
+        };
+        assert!(text(&restored).iter().any(|byte| *byte > 20));
+        assert_eq!(text(&restored), text(&before));
+
+        paint_text_and_image(&mut window, &text_system, &image);
+        assert_eq!(window.glyph_atlas_mono.tile_count(), cached);
+        assert_eq!(pixels(&mut window), before);
+    }
 }
```

- [x] **Step 2: Run them and see the second one fail**

Run: `cargo test -p sprite-ui --lib -- lit_pixels lost_gpu`

Expected: `live_text_and_render_image_produce_lit_pixels` passes. `a_lost_gpu_is_replaced_and_draws_the_same_frame` FAILS with "the window must draw again".

- [x] **Step 3: Restore glyphs and images**

Apply the rest of the diff above, and this one:

```diff
diff --git a/crates/sprite-ui/src/gpu/atlas.rs b/crates/sprite-ui/src/gpu/atlas.rs
index 0468897..4471fef 100644
--- a/crates/sprite-ui/src/gpu/atlas.rs
+++ b/crates/sprite-ui/src/gpu/atlas.rs
@@ -244,6 +244,11 @@ where
         })
     }
 
+    /// Returns every cached tile with its key.
+    pub fn tiles(&self) -> impl Iterator<Item = (K, AtlasTile)> + '_ {
+        self.entries.iter().map(|(key, entry)| (*key, entry.tile))
+    }
+
     /// Drains pending tile pixel uploads for GPU staging submission.
     pub fn take_pending_uploads(&mut self) -> Vec<PendingAtlasUpload> {
         std::mem::take(&mut self.pending_uploads)
```

- [x] **Step 4: Test and lint side by side**

```sh
(CARGO_TARGET_DIR=target/lint cargo clippy -p sprite-ui --all-targets -- -D warnings) & lint=$!
cargo test -p sprite-ui; tests=$?
wait $lint && [ $tests -eq 0 ] && cargo fmt --all --check && echo PASS
```

Expected: 177 tests pass, then `PASS`.

- [x] **Step 5: Commit**

```sh
git add crates/sprite-ui
git commit -m "feat(sprite-ui): redraw after the GPU is lost (#192)"
```

---

### Task 3: Records and CI

**Files:**
- Modify: `DEPENDENCIES.md`, `THIRD-PARTY-NOTICES.md`, `.github/workflows/ci.yml`, `docs/PRDs/12-29-2026-linux-desktop-backend.md`

**Interfaces:**
- Consumes: Task 1's dependency and tests.
- Produces: a CI image that can run the renderer tests. The Arch package already depends on `vulkan-icd-loader`.

- [x] **Step 1: Record the dependency, give CI a GPU and correct the PRD**

The PRD said `Window` clears its glyph cache after a loss. It keeps the cache and uploads the glyphs again.

```diff
diff --git a/.github/workflows/ci.yml b/.github/workflows/ci.yml
index 6a6373e..f01542e 100644
--- a/.github/workflows/ci.yml
+++ b/.github/workflows/ci.yml
@@ -77,7 +77,7 @@ jobs:
             base-devel git curl ncurses python \
             less tmux \
             wayland libxkbcommon libx11 libxcb libxkbcommon-x11 \
-            mesa vulkan-icd-loader vulkan-headers \
+            mesa vulkan-icd-loader vulkan-headers vulkan-swrast \
             fontconfig freetype2 openssl alsa-lib \
             ttf-dejavu noto-fonts-emoji ttf-nerd-fonts-symbols-mono
           tic -V
diff --git a/DEPENDENCIES.md b/DEPENDENCIES.md
index 12c9f92..778e3d0 100644
--- a/DEPENDENCIES.md
+++ b/DEPENDENCIES.md
@@ -21,7 +21,7 @@ the dependency removes from Sprite.
 
 ## Current direct dependencies
 
-Thirteen direct external runtime crates: twelve exact version requirements and
+Fourteen direct external runtime crates: thirteen exact version requirements and
 `resvg` with a compatible `0.45.1` requirement. All resolved versions are locked
 in `Cargo.lock`. Test-only dependencies `flate2 =1.1.9` (`sprite-term`) and
 `proptest =1.10.0` (`sprite-app`) are separate from the runtime count.
@@ -188,6 +188,23 @@ Sprite implements to try color emoji before fonts with black and white ones.
 
 **Pin and updates.** Exact pin, equal to the version `cosmic-text` resolves.
 
+### `wgpu` `=31.0.1` (Linux only)
+
+**Capability.** Drawing on Linux: `sprite-ui`'s renderer reaches Vulkan through
+it. macOS uses Metal directly.
+
+**Why not std.** The standard library has no GPU access. Calling Vulkan directly
+would leave Sprite to own its memory, synchronization and validation code.
+
+**Features.** Defaults off; `std`, `vulkan` and `wgsl` (the shader language) are
+enabled. OpenGL, which it could fall back to, is off.
+
+**License and source.** MIT OR Apache-2.0.
+<https://github.com/gfx-rs/wgpu>.
+
+**Pin and updates.** Exact pin. Major versions change the API often. Updates need
+the `gpu::wgpu` tests on a real GPU and on Mesa's software driver.
+
 ### `png` `=0.18.1`
 
 **Capability.** Decoding PNG images transmitted through the Kitty graphics
diff --git a/docs/PRDs/12-29-2026-linux-desktop-backend.md b/docs/PRDs/12-29-2026-linux-desktop-backend.md
index 25a5aef..968a754 100644
--- a/docs/PRDs/12-29-2026-linux-desktop-backend.md
+++ b/docs/PRDs/12-29-2026-linux-desktop-backend.md
@@ -73,9 +73,10 @@ Linux needs:
   field. Without it, compositor rules that match the class `sprite` stop
   working. `WindowParams` gains `app_id`; macOS ignores it.
 - **Lost GPU.** `GpuBackend` has no way to report that the device was lost, or
-  that atlas tiles and textures it held are gone. It gains one, and `Window`
-  responds by clearing its glyph and texture caches and drawing everything
-  again. Metal never reports a loss.
+  that atlas tiles and textures it held are gone. It gains one. `Window`
+  responds by uploading its cached glyphs again to the same atlas positions,
+  because terminal grids remember those, and by clearing its image cache and
+  drawing again. Metal never reports a loss.
 
 | Unit | Location in `sprite-ui/src` | Implements | Depends on |
 | --- | --- | --- | --- |
```

- [x] **Step 2: Regenerate the notices**

Run: `python3 packaging/third-party-notices.py > THIRD-PARTY-NOTICES.md`, then read `git diff THIRD-PARTY-NOTICES.md`. It needs the `vendor/ghostty` submodule from Task 1.

Expected: `wgpu`, `naga`, `ash` and what they use are added, all under permissive licenses. Windows, macOS and web packages are listed too, because the file covers every system.

- [x] **Step 3: Run every check**

```sh
(CARGO_TARGET_DIR=target/lint cargo clippy --workspace --all-targets --locked -- -D warnings) & lint=$!
(python3 scripts/check_sprite_ui_boundary.py &&
  python3 -m unittest scripts.test_ci_policy scripts.test_packaging_automation scripts.test_release_automation scripts.test_sprite_ui_boundary) & scripts=$!
env -u SPRITE_PANE SPRITE_TEST_WATCHDOG_SECS=20 cargo test --workspace --locked --no-fail-fast; tests=$?
wait $lint && wait $scripts && [ $tests -eq 0 ] && cargo fmt --all --check && echo PASS
```

`SPRITE_PANE` must be unset, as in the font step.

Expected: `PASS`. Three `sprite-app` tests can fail at random. If only they fail, run the suite again by itself and report both results:

- `only_the_displayed_url_opens_once_for_each_intentional_click` runs out of its 20 seconds. Under load it failed in 3 of 7 runs here and in 1 of 7 on `feat/192-linux-fonts`, so it is older than this step.
- `a_closed_peer_stops_further_sends` and `a_failed_write_leaves_later_batches_unconsumed` in `surface::channel::tests` fail when another test starts a program at the wrong moment, because that program briefly holds a copy of their socket. This was found and fixed in the [keyboard step](12-29-2026-linux-keyboard.md).

- [x] **Step 4: Run the renderer tests on the software driver**

CI has no GPU. This repeats its conditions without installing anything:

```sh
dir=$(mktemp -d)
curl -sSfL -o "$dir/swrast.tar.zst" "$(pacman -Sp --print-format %l vulkan-swrast | grep vulkan-swrast)"
tar -xf "$dir/swrast.tar.zst" -C "$dir"
sed "s#\"library_path\": \"[^\"]*\"#\"library_path\": \"$dir/usr/lib/libvulkan_lvp.so\"#" "$dir"/usr/share/vulkan/icd.d/lvp_icd*.json > "$dir/lvp.json"
VK_DRIVER_FILES=$dir/lvp.json cargo test -p sprite-ui --lib -- gpu::wgpu lit_pixels lost_gpu
```

Expected: 23 tests pass.

- [x] **Step 5: Commit**

```sh
git add DEPENDENCIES.md THIRD-PARTY-NOTICES.md .github/workflows/ci.yml docs
git commit -m "chore: records and software Vulkan in CI for the Linux renderer (#192)"
```

## Checked while planning

The code above ran in a throwaway copy. The renderer tests passed on this laptop's Intel GPU and on the software driver. `new_for_window` was tried in a real Wayland window under an invisible `sway`: a screenshot had the exact colors drawn, and drawing continued after a resize and a simulated GPU loss.

## Found by CI

Task 2's diff leaves `DEV_W`, `DEV_H` and `SCALE` unused on Windows, which lint rejects. The branch limits them to Linux and macOS, like the code that uses them.

## Not in this step

- Nothing uses `WgpuGpu` in the running application until PRD step 4. The limits on processor use, memory, drawing time and binary size are measured after that.
- `WgpuGpu` always uses 1024-pixel atlas pages and the default GPU memory budget. v0.10.2 added `atlas_page_size` and `vram_budget_bytes` to `WindowParams` for the compact preset, so PRD step 4 must pass both to `WgpuGpu`, as `MetalGpu::new_for_layer_with_limits` does.
- The window step must request another frame when one is skipped (`FrameStats::shown` is `false`), and must notice a GPU lost while Sprite is idle. Until something draws, neither is repaired.
- Text may look lighter or heavier than in v0.9.1, whose Linux renderer may have blended it differently. This follows macOS. The two are compared side by side in the window step.
- macOS is checked by CI once the branch is pushed. Task 2 changes a macOS test that cannot be compiled on Linux.
