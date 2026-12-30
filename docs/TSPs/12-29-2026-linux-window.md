# Linux Window Technical Spec

> **For agentic workers:** REQUIRED SUB-SKILL: Use dmi-superpowers:subagent-driven-development (recommended) or dmi-superpowers:executing-plans to implement this TSP task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Open Sprite in a Wayland window that can be typed in, resized, scaled and closed.

**Architecture:** `WaylandPlatform` owns the connection and one event loop, which sleeps until the compositor, a key repeat or another thread needs it. `Client` receives the compositor's events and passes them to the right `WindowInner`, which runs Sprite's callbacks. `WaylandWindow` is the box Sprite holds; it owns the `WgpuGpu` and drops it before the window.

**Tech Stack:** Rust 1.98.1, `wayland-client` 0.31.15, `wayland-protocols` 0.32.13, `rustix` 1.1.6, and `wayland-server` 0.31.14 in tests.

PRD: [Run Sprite on Linux with `sprite-ui`](../PRDs/12-29-2026-linux-desktop-backend.md), step 4. Decision: [ADR 0041](../adr/0041-give-linux-its-own-sprite-ui-backend.md).

## Global Constraints

- Closing asks `on_should_close` first. The Wayland application name comes from `app_id`.
- Request server decorations. Where there are none, as on GNOME, draw no title bar or resize edges.
- Draw only when something changed. Pause frame callbacks when idle and wake on input, terminal output or resize.
- With no Wayland display or no usable GPU, print the reason and exit with an error. If X11 is available, say it is not supported yet.
- If the connection is lost, end the Terminal Sessions through the existing cleanup, then exit.
- Never hold a borrow of the client or a window while a callback runs. In `if let`, a borrow in the condition lasts for the whole body.
- Files with adapted code stay Apache-2.0, name Zed Industries and say they were changed.
- New dependencies have permissive licenses, exact version pins and an entry in `DEPENDENCIES.md`.
- macOS behavior does not change.
- Never open a test window on the owner's desktop. Use the tests' own compositor or the hidden session in Task 5.
- The owner's laptop stays on v0.9.1. Do not run `packaging/update.sh` or install this build.
- Put the pinned toolchain first: `export PATH=$HOME/.rustup/toolchains/1.98.1-x86_64-unknown-linux-gnu/bin:$PATH`, and check that `rustc -V` prints 1.98.1.
- Work on the branch `feat/192-linux-window`, which starts from `feat/192-linux-keyboard`. Push nothing unless the owner asks.

## Decisions

- **Sprite's own event loop, not `calloop`.** Three things can wake it, and `sprite-ui` already has a scheduler. `poll` covers that in about 60 lines.
- **A busy pane cannot hold up the window.** Each turn runs only the tasks that were waiting when it began, then handles input.
- **An undrawn frame still commits.** `sprite-ui` skips drawing when nothing changed. Without a commit the compositor never answers the request for the next frame, and the window would freeze.
- **Pixels are rounded, not rounded up.** A 960-point window at 1.6 is 1536 pixels, but 32-bit arithmetic and rounding up give 1537, which blurs all text. The count goes through Wayland's 120ths.
- **Fractional scales need a viewport.** Without both protocols the window uses whole scales: the compositor's preferred one, else that of its displays.
- **`KeyTextScope` stays macOS-only.** It tells one shared text callback which text came from a key. `Keyboard` already reports the two separately. The PRD is corrected.
- **`Application::new` can fail.** Its two callers are in `sprite-app`. `Default` goes, because it cannot fail.
- **Copy and paste stay inside Sprite until step 5**, as do the other desktop features listed at the end.

## File Structure

| File | Responsibility |
| --- | --- |
| `crates/sprite-ui/src/platform/linux/wayland/mod.rs` | `WaylandPlatform`: event loop and `Platform` |
| `crates/sprite-ui/src/platform/linux/wayland/client.rs` | The connection: protocols, displays, keyboard, pointer |
| `crates/sprite-ui/src/platform/linux/wayland/window.rs` | One window: size, scale, frames, and `PlatformWindow` |
| `crates/sprite-ui/src/platform/linux/wayland/tests.rs`, `crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs` | Tests, and the small compositor they run against |
| `crates/sprite-ui/src/gpu/wgpu/` | Sharp terminal letters, and the compact preset's limits |
| `crates/sprite-ui/src/geometry.rs`, `crates/sprite-ui/src/window.rs` | Pixel rounding |
| `crates/sprite-ui/src/platform/mod.rs`, `crates/sprite-ui/src/app.rs` | `app_id`, `NoDisplay`, choosing the platform |
| `crates/sprite-ui/src/executor.rs` | Running only the waiting tasks |
| `crates/sprite-ui/src/platform/linux/keyboard.rs` | `finish`, for a click during a dead key |
| `crates/sprite-app/src/main.rs` | Saying why Sprite cannot start |
| `DEPENDENCIES.md`, `THIRD-PARTY-NOTICES.md`, `packaging/third-party-notices.py` | Dependency and license records |

---

### Task 1: Draw terminal letters on whole pixels

**Files:**
- Modify: `crates/sprite-ui/src/gpu/wgpu/shaders/grid_glyph.wgsl`
- Test: `crates/sprite-ui/src/gpu/wgpu/tests.rs`

**Interfaces:**
- Consumes: nothing.
- Produces: no new names.

A terminal column is 8.4 pixels wide at scale 1, so most letters start between two pixels. They are blurred, and thin slivers of other letters show beside them, because letters touch in the atlas. Only a real window showed this. Interface text is already rounded.

- [x] **Step 1: Prepare the worktree**

```sh
cd /home/hundredbillion/Projects/Sprite/.worktrees/linux-window
git submodule update --init
```

- [x] **Step 2: Write the failing test**

```diff
diff --git a/crates/sprite-ui/src/gpu/wgpu/tests.rs b/crates/sprite-ui/src/gpu/wgpu/tests.rs
index c0265cf..ff29c13 100644
--- a/crates/sprite-ui/src/gpu/wgpu/tests.rs
+++ b/crates/sprite-ui/src/gpu/wgpu/tests.rs
@@ -482,6 +482,37 @@ fn a_grid_draws_images_backgrounds_glyphs_and_lines_in_order() {
     assert_eq!(pixels.at(18, 12), RED, "overflow glyphs follow their row");
 }
 
+#[test]
+fn glyphs_stay_sharp_in_cells_that_start_between_pixels() {
+    let mut canvas = Canvas::new();
+    tile(&mut canvas.0, MONO, 0, 0, &[255]);
+    let blank = tile(&mut canvas.0, MONO, 0, 8, &[0]);
+    tile(&mut canvas.0, MONO, 0, 16, &[255]);
+    let blank = GridCellInstance {
+        glyph_rect: [blank.bounds.origin.x.0 as u16, 0, 8, 8],
+        ..cell(NONE)
+    };
+    let pixels = canvas.draw(|gpu| {
+        gpu.draw_retained_grid_surface(
+            everywhere(),
+            everywhere(),
+            size(ScaledPixels(8.4), ScaledPixels(8.4)),
+            &[0],
+            &[blank; 5],
+            &[],
+            &[],
+            &[],
+        );
+    });
+    for x in 0..42 {
+        assert_eq!(
+            pixels.at(x, 4),
+            NONE,
+            "a neighbor in the atlas shows at {x}"
+        );
+    }
+}
+
 #[test]
 fn grid_lines_have_the_shape_of_their_kind() {
     let line = |kind: u32| GridDecorationInstance {
```

- [x] **Step 3: Run it and see it fail**

Run: `cargo test -p sprite-ui --lib gpu::wgpu::tests::glyphs_stay_sharp`

Expected: FAIL, `a neighbor in the atlas shows at 8`.

- [x] **Step 4: Round the start of each letter**

```diff
diff --git a/crates/sprite-ui/src/gpu/wgpu/shaders/grid_glyph.wgsl b/crates/sprite-ui/src/gpu/wgpu/shaders/grid_glyph.wgsl
index 4217ee5..46ae6bd 100644
--- a/crates/sprite-ui/src/gpu/wgpu/shaders/grid_glyph.wgsl
+++ b/crates/sprite-ui/src/gpu/wgpu/shaders/grid_glyph.wgsl
@@ -32,7 +32,9 @@ fn place(
     let origin = cell_origin(row, col);
     let unit = unit_corner(corner);
     let columns = max((flags >> 8u) & 3u, 1u);
-    out.position = to_clip_space(origin + unpack_i16(glyph_offset) + unit * size);
+    // Between pixels, a glyph would be blurred and show its neighbors in the atlas.
+    let start = floor(origin + 0.5) + unpack_i16(glyph_offset);
+    out.position = to_clip_space(start + unit * size);
     out.color = unpack4x8unorm(foreground);
     out.span = vec2<f32>(origin.x, origin.x + f32(columns) * grid.cell.x);
     out.flags = flags;
```

- [x] **Step 5: Run the renderer tests**

Run: `cargo test -p sprite-ui --lib gpu::wgpu`

Expected: 22 passed.

- [x] **Step 6: Commit**

```sh
git add crates/sprite-ui
git commit -m "fix(sprite-ui): draw terminal glyphs on whole pixels on Linux (#192)"
```

### Task 2: Prepare what the window needs

**Files:**
- Modify: `crates/sprite-ui/src/geometry.rs`, `crates/sprite-ui/src/window.rs`, `crates/sprite-ui/src/platform/mod.rs`, `crates/sprite-ui/src/platform/macos/window.rs` (a test), `crates/sprite-ui/src/app.rs`, `crates/sprite-ui/src/gpu/wgpu/mod.rs`, `crates/sprite-ui/src/gpu/wgpu/device.rs`, `crates/sprite-ui/src/platform/linux/keyboard.rs`

**Interfaces:**
- Consumes: `WgpuGpu`, `Keyboard`.
- Produces:
  - `Size<Pixels>::to_surface_pixels(self, scale: f32) -> Size<DevicePixels>`
  - `WindowParams::app_id: Option<String>`
  - `PlatformError::NoDisplay(String)`
  - `WgpuGpu::new_for_window(window, viewport, scale_factor, atlas_page_size: Option<u32>, vram_budget_bytes: Option<usize>)`
  - `Keyboard::finish(&mut self) -> Option<KeyOutput>`

- [x] **Step 1: Make the changes and add the tests**

```diff
diff --git a/crates/sprite-ui/src/app.rs b/crates/sprite-ui/src/app.rs
index dfe4730..d96defc 100644
--- a/crates/sprite-ui/src/app.rs
+++ b/crates/sprite-ui/src/app.rs
@@ -1210,6 +1210,7 @@ impl App {
             });
 
         let params = WindowParams {
+            app_id: options.app_id.clone(),
             bounds,
             titlebar: options.titlebar.clone(),
             kind: options.kind,
diff --git a/crates/sprite-ui/src/geometry.rs b/crates/sprite-ui/src/geometry.rs
index f909ed5..fa61c35 100644
--- a/crates/sprite-ui/src/geometry.rs
+++ b/crates/sprite-ui/src/geometry.rs
@@ -1513,6 +1513,20 @@ impl Size<Pixels> {
         }
     }
 
+    /// The pixels a window of this size has at `scale`, rounded as Wayland
+    /// compositors do. One pixel more or less would blur the whole window.
+    pub fn to_surface_pixels(self, scale: f32) -> Size<DevicePixels> {
+        let side = |side: Pixels| {
+            // Through the 120ths that Wayland sends, because 1.6 is not exact.
+            let scale = (f64::from(scale) * 120.0).round();
+            DevicePixels((f64::from(side.0) * scale / 120.0).round() as i32)
+        };
+        Size {
+            width: side(self.width),
+            height: side(self.height),
+        }
+    }
+
     /// Converts to [`Size<DevicePixels>`] via ceiling at `scale`.
     pub fn to_device_pixels(self, scale: f32) -> Size<DevicePixels> {
         Size {
@@ -3345,6 +3359,18 @@ pub fn outline(
 mod tests {
     use super::*;
 
+    #[test]
+    fn surface_pixels_round_as_compositors_do() {
+        let pixels = |width, scale| {
+            let size = size(px(width), px(0.0)).to_surface_pixels(scale);
+            size.width.0
+        };
+        assert_eq!(pixels(960.0, 1.6), 1536);
+        assert_eq!(pixels(1001.0, 1.25), 1251);
+        assert_eq!(pixels(1002.0, 1.25), 1253);
+        assert_eq!(pixels(1003.0, 2.0), 2006);
+    }
+
     #[test]
     fn shared_string_semantics() {
         let s_static = SharedString::new_static("hello");
diff --git a/crates/sprite-ui/src/gpu/wgpu/device.rs b/crates/sprite-ui/src/gpu/wgpu/device.rs
index cbf30f1..fff38bc 100644
--- a/crates/sprite-ui/src/gpu/wgpu/device.rs
+++ b/crates/sprite-ui/src/gpu/wgpu/device.rs
@@ -154,7 +154,7 @@ pub(super) fn create_surface(
 ) -> Result<wgpu::Surface<'static>, GpuError> {
     instance
         .create_surface(Arc::clone(window))
-        .map_err(|error| GpuError::Backend(format!("cannot draw to the window: {error}")))
+        .map_err(|error| GpuError::Backend(format!("the window needs a Vulkan driver: {error}")))
 }
 
 /// Chooses how frames reach the window.
diff --git a/crates/sprite-ui/src/gpu/wgpu/mod.rs b/crates/sprite-ui/src/gpu/wgpu/mod.rs
index 1f960c1..129f323 100644
--- a/crates/sprite-ui/src/gpu/wgpu/mod.rs
+++ b/crates/sprite-ui/src/gpu/wgpu/mod.rs
@@ -99,6 +99,8 @@ struct InstanceBuffer {
 
 struct Atlas {
     kind: AtlasTextureKind,
+    /// The width and height of a page.
+    side: u32,
     texture: wgpu::Texture,
     /// Pages in use. The texture always has at least one.
     pages: u32,
@@ -392,9 +394,10 @@ fn write_texture_rows(
 
 impl Atlas {
     /// Starts with one pixel, because many sessions never show an emoji.
-    fn new(device: &wgpu::Device, kind: AtlasTextureKind) -> Self {
+    fn new(device: &wgpu::Device, kind: AtlasTextureKind, side: u32) -> Self {
         Self {
             kind,
+            side: side.clamp(16, device.limits().max_texture_dimension_2d),
             texture: new_texture(device, "empty atlas", Self::format(kind), 1, 1, 1),
             pages: 0,
         }
@@ -415,13 +418,13 @@ impl Atlas {
     }
 
     fn page_limit(&self) -> u32 {
-        let side = DEFAULT_ATLAS_PAGE_SIZE as usize;
+        let side = self.side as usize;
         (ATLAS_BYTE_CAP / (side * side * Self::channels(self.kind))) as u32
     }
 
     /// Makes room for `pages` pages, keeping the glyphs already there.
     fn grow(&mut self, device: &Device, pages: u32) {
-        let side = DEFAULT_ATLAS_PAGE_SIZE;
+        let side = self.side;
         let format = Self::format(self.kind);
         let grown = new_texture(&device.device, "atlas", format, side, side, pages);
         if self.pages > 0 {
@@ -453,7 +456,12 @@ impl Atlas {
 }
 
 impl Gpu {
-    fn new(device: Device, format: wgpu::TextureFormat, completed_frame: u64) -> Self {
+    fn new(
+        device: Device,
+        format: wgpu::TextureFormat,
+        completed_frame: u64,
+        atlas_page_size: u32,
+    ) -> Self {
         let raw = &device.device;
         let layouts = Layouts::new(raw);
         let sampler = raw.create_sampler(&wgpu::SamplerDescriptor {
@@ -463,8 +471,8 @@ impl Gpu {
         });
         let frame_uniforms = new_buffer(raw, "frame", 0, wgpu::BufferUsages::UNIFORM);
         let instances = || InstanceBuffer::new(raw, &layouts.instances, &frame_uniforms);
-        let mono_atlas = Atlas::new(raw, AtlasTextureKind::Monochrome);
-        let color_atlas = Atlas::new(raw, AtlasTextureKind::Polychrome);
+        let mono_atlas = Atlas::new(raw, AtlasTextureKind::Monochrome, atlas_page_size);
+        let color_atlas = Atlas::new(raw, AtlasTextureKind::Polychrome, atlas_page_size);
         Self {
             pipelines: Pipelines::new(raw, &layouts, format),
             quads: instances(),
@@ -780,14 +788,24 @@ impl WgpuGpu {
         let (device, _) = Device::open(&instance, None)?;
         let limit = device.max_texture_dimension;
         let target = device::image_target(&device, width.clamp(1, limit), height.clamp(1, limit));
-        Ok(Self::with_target(instance, device, target, scale_factor))
+        Ok(Self::with_target(
+            instance,
+            device,
+            target,
+            scale_factor,
+            DEFAULT_ATLAS_PAGE_SIZE,
+            VramBudget::default(),
+        ))
     }
 
-    /// Draws into `window`.
+    /// Draws into `window`. `atlas_page_size` must match the window's glyph
+    /// atlases, whose positions this draws from.
     pub fn new_for_window(
         window: Arc<dyn wgpu::DisplayAndWindowHandle>,
         viewport: Size<DevicePixels>,
         scale_factor: f32,
+        atlas_page_size: Option<u32>,
+        vram_budget_bytes: Option<usize>,
     ) -> Result<Self, GpuError> {
         let instance = device::new_instance();
         let surface = device::create_surface(&instance, &window)?;
@@ -800,7 +818,14 @@ impl WgpuGpu {
             surface,
             config,
         };
-        Ok(Self::with_target(instance, device, target, scale_factor))
+        Ok(Self::with_target(
+            instance,
+            device,
+            target,
+            scale_factor,
+            atlas_page_size.unwrap_or(DEFAULT_ATLAS_PAGE_SIZE),
+            vram_budget_bytes.map_or_else(VramBudget::default, VramBudget::new),
+        ))
     }
 
     fn with_target(
@@ -808,15 +833,17 @@ impl WgpuGpu {
         device: Device,
         target: Target,
         scale_factor: f32,
+        atlas_page_size: u32,
+        vram_budget: VramBudget,
     ) -> Self {
         Self {
-            gpu: Gpu::new(device, target.format(), 0),
+            gpu: Gpu::new(device, target.format(), 0, atlas_page_size),
             instance,
             target,
             scene: Scene::default(),
             scale_factor,
             frame_index: 0,
-            vram_budget: VramBudget::default(),
+            vram_budget,
             stats: FrameStats::default(),
         }
     }
@@ -1317,7 +1344,7 @@ impl GpuBackend for WgpuGpu {
         ) else {
             return Err(GpuError::OutOfBoundsRegion);
         };
-        let max = DEFAULT_ATLAS_PAGE_SIZE;
+        let max = self.gpu.mono_atlas.side;
         if width == 0 || height == 0 || width > max || height > max {
             return Err(GpuError::InvalidDimensions { width, height, max });
         }
@@ -1403,7 +1430,12 @@ impl GpuBackend for WgpuGpu {
         }
         self.release_textures();
         // Frames of the lost GPU will never use anything again.
-        self.gpu = Gpu::new(device, self.target.format(), self.frame_index);
+        self.gpu = Gpu::new(
+            device,
+            self.target.format(),
+            self.frame_index,
+            self.gpu.mono_atlas.side,
+        );
         true
     }
 }
diff --git a/crates/sprite-ui/src/platform/linux/keyboard.rs b/crates/sprite-ui/src/platform/linux/keyboard.rs
index a790939..6d9fde7 100644
--- a/crates/sprite-ui/src/platform/linux/keyboard.rs
+++ b/crates/sprite-ui/src/platform/linux/keyboard.rs
@@ -259,6 +259,15 @@ impl Keyboard {
         self.show_preedit(String::new())
     }
 
+    /// Ends an unfinished sequence and keeps what was typed, because a mouse
+    /// button was pressed.
+    pub fn finish(&mut self) -> Option<KeyOutput> {
+        if let Some(compose) = &mut self.compose {
+            compose.reset();
+        }
+        (!self.preedit.is_empty()).then(|| KeyOutput::Commit(std::mem::take(&mut self.preedit)))
+    }
+
     fn show_preedit(&mut self, text: String) -> Option<KeyOutput> {
         if self.preedit == text {
             return None;
@@ -449,6 +458,7 @@ mod tests {
     const LEFT_CONTROL: u32 = 29;
     const A: u32 = 30;
     const SEMICOLON: u32 = 39;
+    const APOSTROPHE: u32 = 40;
     const LEFT_SHIFT: u32 = 42;
     const C: u32 = 46;
     const COMMA: u32 = 51;
@@ -694,6 +704,16 @@ mod tests {
         assert_eq!(typed(&mut keyboard, Q, 0).0, "q");
     }
 
+    #[test]
+    fn finishing_keeps_an_unfinished_accent() {
+        let mut keyboard = keyboard("us(intl)");
+        assert_eq!(keyboard.finish(), None);
+        assert_eq!(tap(&mut keyboard, APOSTROPHE, 0), [preedit("´")]);
+        assert_eq!(keyboard.finish(), Some(commit("´")));
+        assert_eq!(keyboard.finish(), None);
+        assert_eq!(typed(&mut keyboard, E, 0), ("e".into(), Some("e".into())));
+    }
+
     #[test]
     fn a_release_is_reported_only_after_its_press() {
         let mut keyboard = keyboard("de");
diff --git a/crates/sprite-ui/src/platform/macos/window.rs b/crates/sprite-ui/src/platform/macos/window.rs
index 5a14b29..1921a74 100644
--- a/crates/sprite-ui/src/platform/macos/window.rs
+++ b/crates/sprite-ui/src/platform/macos/window.rs
@@ -1869,6 +1869,7 @@ mod tests {
             let win = MacWindow::open(
                 AnyWindowHandle::new(win_id, std::any::TypeId::of::<()>()),
                 WindowParams {
+                    app_id: None,
                     bounds: Bounds::new(point(px(20.0), px(20.0)), size(px(320.0), px(240.0))),
                     titlebar: None,
                     kind: crate::platform::WindowKind::Normal,
diff --git a/crates/sprite-ui/src/platform/mod.rs b/crates/sprite-ui/src/platform/mod.rs
index 921576c..0637683 100644
--- a/crates/sprite-ui/src/platform/mod.rs
+++ b/crates/sprite-ui/src/platform/mod.rs
@@ -33,6 +33,8 @@ pub mod macos;
 /// Errors produced by [`Platform`], [`PlatformWindow`], and [`TextBackend`] operations.
 #[derive(Clone, Debug, PartialEq, Eq)]
 pub enum PlatformError {
+    /// No display server to open windows on.
+    NoDisplay(String),
     /// Window creation failed.
     WindowCreationFailed(String),
     /// Operation is unsupported on this platform or headless backend.
@@ -50,6 +52,7 @@ pub enum PlatformError {
 impl Display for PlatformError {
     fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
         match self {
+            Self::NoDisplay(msg) => f.write_str(msg),
             Self::WindowCreationFailed(msg) => write!(f, "window creation failed: {msg}"),
             Self::Unsupported(msg) => write!(f, "unsupported platform operation: {msg}"),
             Self::FontLoadFailed(msg) => write!(f, "font load failed: {msg}"),
@@ -616,6 +619,8 @@ impl Default for WindowOptions {
 /// Resolved parameters passed to [`Platform::open_window`].
 #[derive(Clone, Debug)]
 pub struct WindowParams {
+    /// Application name that compositor rules match (Linux).
+    pub app_id: Option<String>,
     /// Initial content bounds.
     pub bounds: Bounds<Pixels>,
     /// Titlebar options.
diff --git a/crates/sprite-ui/src/window.rs b/crates/sprite-ui/src/window.rs
index e43c9d2..b9a8b0d 100644
--- a/crates/sprite-ui/src/window.rs
+++ b/crates/sprite-ui/src/window.rs
@@ -2371,7 +2371,7 @@ impl Window {
 
     /// Submits the last rendered scene to `gpu`.
     pub fn present(&self, gpu: &mut dyn GpuBackend) {
-        let viewport_dev = self.viewport_size.to_device_pixels(self.scale_factor);
+        let viewport_dev = self.viewport_size.to_surface_pixels(self.scale_factor);
         self.rendered_frame
             .scene
             .submit_to_gpu(gpu, viewport_dev, self.scale_factor);
@@ -2379,7 +2379,7 @@ impl Window {
 
     /// Submits the last rendered scene to the platform window's GPU backend, if present.
     pub fn present_to_platform(&mut self) {
-        let viewport_dev = self.viewport_size.to_device_pixels(self.scale_factor);
+        let viewport_dev = self.viewport_size.to_surface_pixels(self.scale_factor);
         let completed = if let Some(gpu) = self.platform_window.gpu_backend_mut() {
             self.rendered_frame
                 .scene
```

- [x] **Step 2: Test and lint**

```sh
cargo test -p sprite-ui --lib -- surface_pixels finishing gpu::wgpu
CARGO_TARGET_DIR=target/lint cargo clippy -p sprite-ui --all-targets -- -D warnings
```

Expected: the tests pass and there are no warnings.

- [x] **Step 3: Commit**

```sh
git add crates/sprite-ui
git commit -m "feat(sprite-ui): prepare window parameters for Linux (#192)"
```

### Task 3: Open windows on Wayland

**Files:**
- Create: `crates/sprite-ui/src/platform/linux/wayland/mod.rs`, `client.rs`, `window.rs`, `tests.rs`, `tests/compositor.rs`
- Modify: `crates/sprite-ui/src/platform/linux/mod.rs`, `crates/sprite-ui/src/executor.rs`, `Cargo.toml`, `crates/sprite-ui/Cargo.toml`, `Cargo.lock`

**Interfaces:**
- Consumes: everything from Task 2; `Keyboard`, `KeyOutput`, `CosmicTextBackend`.
- Produces: `WaylandPlatform::connect() -> Result<WaylandPlatform>`, which implements `Platform`.

The tests run a real `Application` against a compositor on another thread. Their windows have no GPU, so they need neither a display nor a driver.

- [x] **Step 1: Add the dependencies and the module**

```diff
diff --git a/Cargo.toml b/Cargo.toml
index e0cd475..c984ee9 100644
--- a/Cargo.toml
+++ b/Cargo.toml
@@ -25,6 +25,10 @@ significant_drop_tightening = "deny"
 [workspace.dependencies]
 unicode-script = "=0.5.8"
 wgpu = { version = "=31.0.1", default-features = false, features = ["std", "vulkan", "wgsl"] }
+rustix = { version = "=1.1.6", default-features = false, features = ["std", "event"] }
+wayland-client = { version = "=0.31.15", features = ["system"] }
+wayland-protocols = { version = "=0.32.13", features = ["client", "staging", "unstable"] }
+wayland-server = "=0.31.14"
 xkbcommon = { version = "=0.9.0", default-features = false }
 cosmic-text = { version = "=0.19.0", default-features = false, features = ["std", "swash", "fontconfig"] }
 serde = { version = "=1.0.229", features = ["derive"] }
diff --git a/crates/sprite-ui/Cargo.toml b/crates/sprite-ui/Cargo.toml
index e4ab38e..a2560b8 100644
--- a/crates/sprite-ui/Cargo.toml
+++ b/crates/sprite-ui/Cargo.toml
@@ -43,8 +43,15 @@ objc2-quartz-core = { workspace = true }
 cosmic-text = { workspace = true }
 unicode-script = { workspace = true }
 wgpu = { workspace = true }
+rustix = { workspace = true }
+wayland-client = { workspace = true }
+wayland-protocols = { workspace = true }
 xkbcommon = { workspace = true }
 
+[target.'cfg(target_os = "linux")'.dev-dependencies]
+wayland-protocols = { workspace = true, features = ["server"] }
+wayland-server = { workspace = true }
+
 [dev-dependencies]
 proptest = { workspace = true }
 toml = { workspace = true }
diff --git a/crates/sprite-ui/src/platform/linux/mod.rs b/crates/sprite-ui/src/platform/linux/mod.rs
index 2f361b6..c395081 100644
--- a/crates/sprite-ui/src/platform/linux/mod.rs
+++ b/crates/sprite-ui/src/platform/linux/mod.rs
@@ -2,6 +2,8 @@
 
 mod keyboard;
 mod text;
+mod wayland;
 
 pub use keyboard::{KeyOutput, Keyboard};
 pub use text::CosmicTextBackend;
+pub use wayland::WaylandPlatform;
```

`rustix` 1.1.7 needs a newer `libc` than `sprite-app` pins.

The first build without `--locked` adds 13 packages to `Cargo.lock`. It must change nothing else there.

- [x] **Step 2: Write the compositor for the tests**

Create `crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs`:

```rust
//! As much of a Wayland compositor as the tests need, for one window.

#![expect(
    clippy::significant_drop_tightening,
    reason = "events that belong together are sent under one lock"
)]

use std::io::Write as _;
use std::os::fd::AsFd as _;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use wayland_protocols::wp::fractional_scale::v1::server::wp_fractional_scale_manager_v1::{
    self, WpFractionalScaleManagerV1,
};
use wayland_protocols::wp::fractional_scale::v1::server::wp_fractional_scale_v1::WpFractionalScaleV1;
use wayland_protocols::wp::viewporter::server::wp_viewport::{self, WpViewport};
use wayland_protocols::wp::viewporter::server::wp_viewporter::{self, WpViewporter};
use wayland_protocols::xdg::shell::server::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::server::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::server::xdg_wm_base::{self, XdgWmBase};
use wayland_server::backend::ClientData;
use wayland_server::protocol::wl_callback::WlCallback;
use wayland_server::protocol::wl_compositor::{self, WlCompositor};
use wayland_server::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_server::protocol::wl_output::{self, WlOutput};
use wayland_server::protocol::wl_pointer::{self, WlPointer};
use wayland_server::protocol::wl_region::WlRegion;
use wayland_server::protocol::wl_seat::{self, WlSeat};
use wayland_server::protocol::wl_surface::{self, WlSurface};
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, New, Resource,
};
use xkbcommon::xkb;

// Key positions, named after what a US keyboard types there.
pub const E: u32 = 18;
pub const A: u32 = 30;
pub const APOSTROPHE: u32 = 40;

const LEFT_BUTTON: u32 = 0x110;

/// Long enough for a busy computer.
const DEADLINE: Duration = Duration::from_secs(10);

pub fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < DEADLINE, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// What the compositor supports besides the basics.
#[derive(Clone, Copy)]
pub struct Offers {
    pub fractional_scale: bool,
}

impl Default for Offers {
    fn default() -> Self {
        Self {
            fractional_scale: true,
        }
    }
}

/// The window as the application described it.
#[derive(Clone, Debug, Default)]
pub struct WindowState {
    pub app_id: String,
    pub title: String,
    /// The size stated through the viewport.
    pub shown_size: (i32, i32),
    pub buffer_scale: Option<i32>,
    /// How many frames the application asked for.
    pub frames: usize,
}

#[derive(Default)]
struct State {
    window: WindowState,
    surface: Option<WlSurface>,
    xdg_surface: Option<XdgSurface>,
    toplevel: Option<XdgToplevel>,
    fractional_scale: Option<WpFractionalScaleV1>,
    output: Option<WlOutput>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    /// Frames asked for since the last commit, and those that are due.
    asked: Vec<WlCallback>,
    due: Vec<WlCallback>,
    last_frame: Option<Instant>,
}

struct Server {
    display: Display<State>,
    state: State,
}

pub struct Compositor {
    server: Arc<Mutex<Server>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

struct Peer;
impl ClientData for Peer {}

impl Compositor {
    pub fn start(socket: UnixStream, offers: Offers) -> Self {
        let display = Display::<State>::new().expect("display");
        let mut handle = display.handle();
        handle.create_global::<State, WlCompositor, ()>(4, ());
        handle.create_global::<State, XdgWmBase, ()>(5, ());
        handle.create_global::<State, WlSeat, ()>(5, ());
        handle.create_global::<State, WlOutput, ()>(4, ());
        handle.create_global::<State, WpViewporter, ()>(1, ());
        if offers.fractional_scale {
            handle.create_global::<State, WpFractionalScaleManagerV1, ()>(1, ());
        }
        handle
            .insert_client(socket, Arc::new(Peer))
            .expect("client");

        let server = Arc::new(Mutex::new(Server {
            display,
            state: State::default(),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let (for_thread, stopped) = (Arc::clone(&server), Arc::clone(&stop));
        let thread = std::thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                for_thread.lock().expect("server").turn();
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        Self {
            server,
            stop,
            thread: Some(thread),
        }
    }

    fn server(&self) -> MutexGuard<'_, Server> {
        self.server.lock().expect("server")
    }

    pub fn window(&self) -> WindowState {
        self.server().state.window.clone()
    }

    pub fn wait(&self, what: &str, done: impl Fn(&WindowState) -> bool) {
        wait_until(what, || done(&self.server().state.window));
    }

    /// Waits until the application stops asking for frames.
    pub fn wait_for_rest(&self) {
        wait_until("frames to stop", || {
            let server = self.server();
            let last = server.state.last_frame;
            last.is_some_and(|last| last.elapsed() > Duration::from_millis(200))
        });
    }

    /// Gives the window a size, or lets it choose if both are 0.
    pub fn configure(&self, width: i32, height: i32) {
        self.configure_as(width, height, &[]);
    }

    pub fn fill_screen(&self, width: i32, height: i32) {
        self.configure_as(width, height, &[xdg_toplevel::State::Fullscreen]);
    }

    fn configure_as(&self, width: i32, height: i32, states: &[xdg_toplevel::State]) {
        wait_until("a window", || self.server().state.toplevel.is_some());
        let server = self.server();
        let state = &server.state;
        let toplevel = state.toplevel.as_ref().expect("window");
        let states = states
            .iter()
            .flat_map(|state| (*state as u32).to_ne_bytes());
        toplevel.configure(width, height, states.collect());
        state.xdg_surface.as_ref().expect("window").configure(1);
    }

    pub fn scale(&self, scale: f64) {
        let server = self.server();
        let scales = server.state.fractional_scale.as_ref();
        scales
            .expect("a fractional scale")
            .preferred_scale((scale * 120.0) as u32);
    }

    /// Puts the window on a display with this scale.
    pub fn enter_output(&self, scale: i32) {
        let server = self.server();
        let output = server.state.output.as_ref().expect("display");
        output.scale(scale);
        output.done();
        server.state.surface.as_ref().expect("window").enter(output);
    }

    pub fn focus_keyboard(&self) {
        wait_until("a keyboard", || self.server().state.keyboard.is_some());
        let server = self.server();
        let surface = server.state.surface.as_ref().expect("window");
        let keyboard = server.state.keyboard.as_ref().expect("keyboard");
        keyboard.enter(1, surface, Vec::new());
        keyboard.modifiers(1, 0, 0, 0, 0);
    }

    pub fn type_key(&self, key: u32) {
        let server = self.server();
        let keyboard = server.state.keyboard.as_ref().expect("keyboard");
        keyboard.key(1, 0, key, wl_keyboard::KeyState::Pressed);
        keyboard.key(1, 0, key, wl_keyboard::KeyState::Released);
    }

    pub fn click(&self, x: f64, y: f64) {
        wait_until("a pointer", || self.server().state.pointer.is_some());
        let server = self.server();
        let surface = server.state.surface.as_ref().expect("window");
        let pointer = server.state.pointer.as_ref().expect("pointer");
        pointer.enter(1, surface, x, y);
        pointer.button(1, 0, LEFT_BUTTON, wl_pointer::ButtonState::Pressed);
        pointer.button(1, 0, LEFT_BUTTON, wl_pointer::ButtonState::Released);
        pointer.frame();
    }

    pub fn close(&self) {
        self.server()
            .state
            .toplevel
            .as_ref()
            .expect("window")
            .close();
        // Dropping the compositor would end the application as well.
        wait_until("the window to close", || {
            self.server().state.toplevel.is_none()
        });
    }
}

impl Drop for Compositor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

impl Server {
    fn turn(&mut self) {
        self.display
            .dispatch_clients(&mut self.state)
            .expect("requests");
        for frame in self.state.due.drain(..) {
            frame.done(0);
        }
        // The application may have ended.
        self.display.flush_clients().ok();
    }
}

/// Accepts a global whose requests need no answer when it is bound.
macro_rules! global {
    ($interface:ty) => {
        impl GlobalDispatch<$interface, ()> for State {
            fn bind(
                _: &mut Self,
                _: &DisplayHandle,
                _: &Client,
                new: New<$interface>,
                (): &(),
                init: &mut DataInit<'_, Self>,
            ) {
                init.init(new, ());
            }
        }
    };
}

/// Handles the requests of an interface.
macro_rules! requests {
    ($interface:ty, |$state:ident, $request:ident, $init:ident| $body:expr) => {
        impl Dispatch<$interface, ()> for State {
            fn request(
                $state: &mut Self,
                _: &Client,
                _: &$interface,
                $request: <$interface as Resource>::Request,
                (): &(),
                _: &DisplayHandle,
                $init: &mut DataInit<'_, Self>,
            ) {
                $body
            }
        }
    };
}

global!(WlCompositor);
global!(XdgWmBase);
global!(WpViewporter);
global!(WpFractionalScaleManagerV1);

impl GlobalDispatch<WlSeat, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<WlSeat>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let seat = init.init(new, ());
        seat.capabilities(wl_seat::Capability::Keyboard | wl_seat::Capability::Pointer);
    }
}

impl GlobalDispatch<WlOutput, ()> for State {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<WlOutput>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let output = init.init(new, ());
        output.mode(wl_output::Mode::Current, 1920, 1200, 60_000);
        output.done();
        state.output = Some(output);
    }
}

requests!(WlOutput, |_state, _request, _init| {});
requests!(WlRegion, |_state, _request, _init| {});
requests!(WlKeyboard, |_state, _request, _init| {});
requests!(WlPointer, |_state, _request, _init| {});
requests!(WpFractionalScaleV1, |_state, _request, _init| {});
requests!(WlCallback, |_state, _request, _init| {});

requests!(WlCompositor, |state, request, init| match request {
    wl_compositor::Request::CreateSurface { id } => state.surface = Some(init.init(id, ())),
    wl_compositor::Request::CreateRegion { id } => {
        init.init(id, ());
    }
    _ => {}
});

requests!(WlSurface, |state, request, init| match request {
    wl_surface::Request::Frame { callback } => {
        state.window.frames += 1;
        state.last_frame = Some(Instant::now());
        state.asked.push(init.init(callback, ()));
    }
    // Requests for frames count only from the commit that follows them.
    wl_surface::Request::Commit => state.due.append(&mut state.asked),
    wl_surface::Request::SetBufferScale { scale } => state.window.buffer_scale = Some(scale),
    _ => {}
});

requests!(WlSeat, |state, request, init| match request {
    wl_seat::Request::GetKeyboard { id } => {
        let keyboard = init.init(id, ());
        let (keymap, size) = keymap();
        keyboard.keymap(wl_keyboard::KeymapFormat::XkbV1, keymap.as_fd(), size);
        state.keyboard = Some(keyboard);
    }
    wl_seat::Request::GetPointer { id } => state.pointer = Some(init.init(id, ())),
    _ => {}
});

requests!(XdgWmBase, |state, request, init| {
    if let xdg_wm_base::Request::GetXdgSurface { id, .. } = request {
        state.xdg_surface = Some(init.init(id, ()));
    }
});

requests!(XdgSurface, |state, request, init| {
    if let xdg_surface::Request::GetToplevel { id } = request {
        state.toplevel = Some(init.init(id, ()));
    }
});

requests!(XdgToplevel, |state, request, _init| match request {
    xdg_toplevel::Request::SetTitle { title } => state.window.title = title,
    xdg_toplevel::Request::SetAppId { app_id } => state.window.app_id = app_id,
    xdg_toplevel::Request::Destroy => state.toplevel = None,
    _ => {}
});

requests!(WpViewporter, |_state, request, init| {
    if let wp_viewporter::Request::GetViewport { id, .. } = request {
        init.init(id, ());
    }
});

requests!(WpViewport, |state, request, _init| {
    if let wp_viewport::Request::SetDestination { width, height } = request {
        state.window.shown_size = (width, height);
    }
});

requests!(WpFractionalScaleManagerV1, |state, request, init| {
    if let wp_fractional_scale_manager_v1::Request::GetFractionalScale { id, .. } = request {
        state.fractional_scale = Some(init.init(id, ()));
    }
});

/// A US keyboard with accents, as a file to share, and its size.
fn keymap() -> (std::fs::File, u32) {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let flags = xkb::KEYMAP_COMPILE_NO_FLAGS;
    let keymap =
        xkb::Keymap::new_from_names(&context, "evdev", "pc105", "us(intl)", "", None, flags)
            .expect("keymap")
            .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
    let (reader, mut writer) = {
        let path = std::env::temp_dir().join(format!(
            "sprite-keymap-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let writer = std::fs::File::create(&path).expect("keymap file");
        let reader = std::fs::File::open(&path).expect("keymap file");
        std::fs::remove_file(&path).expect("keymap file");
        (reader, writer)
    };
    writer.write_all(keymap.as_bytes()).expect("keymap file");
    let size = u32::try_from(keymap.len()).expect("size");
    (reader, size)
}
```

- [x] **Step 3: Write the tests**

Create `crates/sprite-ui/src/platform/linux/wayland/tests.rs`:

```rust
//! Runs an application against a small compositor on another thread. Its
//! windows draw nothing, so these tests need neither a display nor a GPU.

mod compositor;

use std::ops::Range;
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use wayland_client::Connection;

use self::compositor::{Compositor, Offers};
use super::WaylandPlatform;
use crate::app::{App, AppContext as _, Application, Context};
use crate::element::{IntoElement, ParentElement as _};
use crate::focus::FocusHandle;
use crate::geometry::{Bounds, Pixels, Point, px, size};
use crate::input::{EntityInputHandler, UTF16Selection};
use crate::platform::linux::Keyboard;
use crate::platform::{ClipboardItem, Platform as _, TitlebarOptions, WindowBounds, WindowOptions};
use crate::view::Render;
use crate::window::Window;
use crate::{Styled as _, canvas, div};

/// What happened in the window, for the test to read from its own thread.
type Log = Arc<Mutex<Vec<String>>>;

struct Editor {
    focus: FocusHandle,
    log: Log,
    marked: Option<Range<usize>>,
    seen: Option<(f32, f32, f32)>,
}

impl Editor {
    fn note(&self, line: String) {
        self.log.lock().expect("log").push(line);
    }
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let now = (viewport.width.0, viewport.height.0, window.scale_factor());
        if self.seen.replace(now) != Some(now) {
            self.note(format!("size {}x{} at {}", now.0, now.1, now.2));
        }
        let editor = cx.entity();
        let focus = self.focus.clone();
        div().size_full().child(
            canvas(
                |_, _, _| {},
                move |bounds, (), window, cx| {
                    let handler = crate::input::ElementInputHandler::new(bounds, editor);
                    window.handle_input(&focus, handler, cx);
                },
            )
            .size_full(),
        )
    }
}

impl EntityInputHandler for Editor {
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        None
    }

    fn marked_text_range(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.clone()
    }

    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = None;
        self.note(format!("text {text}"));
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = Some(0..text.encode_utf16().count());
        self.note(format!("marked {text}"));
        cx.notify();
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked = None;
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        None
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

/// Opens one window in an application, runs `script` beside it, and returns
/// what the window noted once the application has ended.
fn run(offers: Offers, script: impl FnOnce(&Compositor, &Log) + Send + 'static) -> Vec<String> {
    let (ours, theirs) = UnixStream::pair().expect("socket");
    let compositor = Compositor::start(theirs, offers);
    let connection = Connection::from_socket(ours).expect("connection");
    let platform = WaylandPlatform::with_connection(connection).expect("platform");
    platform.client.draw_nothing();
    platform.client.use_keyboard(Keyboard::for_test(
        "us(intl)",
        "<dead_acute> <dead_acute> : \"´\" acute\n<dead_acute> <e> : \"é\" eacute\n",
    ));

    let log = Log::default();
    let for_script = Arc::clone(&log);
    // If the script fails, dropping the compositor ends the application.
    let script = std::thread::spawn(move || script(&compositor, &for_script));
    let for_window = Arc::clone(&log);
    Application::with_platform(Rc::new(platform)).run(move |cx| open(cx, for_window));
    if let Err(panic) = script.join() {
        std::panic::resume_unwind(panic);
    }
    log.lock().expect("log").clone()
}

fn open(cx: &mut App, log: Log) {
    let options = WindowOptions {
        app_id: Some("sprite-test".to_owned()),
        titlebar: Some(TitlebarOptions {
            title: Some("A title".into()),
            ..Default::default()
        }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Point::default(),
            size(px(640.0), px(480.0)),
        ))),
        ..Default::default()
    };
    cx.open_window(options, |window, cx| {
        let focus = cx.focus_handle();
        window.focus(&focus);
        cx.new(|_| Editor {
            focus,
            log,
            marked: None,
            seen: None,
        })
    })
    .expect("window");
}

fn wait_for_line(log: &Log, line: &str) {
    compositor::wait_until(&format!("{line:?} in {log:?}"), || {
        log.lock().expect("log").iter().any(|have| have == line)
    });
}

#[test]
fn a_window_names_itself_and_ends_the_application_when_closed() {
    let log = run(Offers::default(), |compositor, log| {
        compositor.configure(0, 0);
        wait_for_line(log, "size 640x480 at 1");
        let window = compositor.window();
        assert_eq!(window.app_id, "sprite-test");
        assert_eq!(window.title, "A title");
        compositor.close();
    });
    assert_eq!(log, ["size 640x480 at 1"]);
}

#[test]
fn a_fractional_scale_leaves_the_window_its_size() {
    run(Offers::default(), |compositor, log| {
        compositor.configure(960, 600);
        compositor.scale(1.6);
        wait_for_line(log, "size 960x600 at 1.6");
        assert_eq!(compositor.window().shown_size, (960, 600));
        assert_eq!(compositor.window().buffer_scale, None);
        compositor.close();
    });
}

#[test]
fn a_compositor_without_fractional_scales_sets_a_whole_one() {
    let offers = Offers {
        fractional_scale: false,
    };
    run(offers, |compositor, log| {
        compositor.configure(960, 600);
        compositor.enter_output(2);
        wait_for_line(log, "size 960x600 at 2");
        compositor.wait("the buffer scale", |window| window.buffer_scale == Some(2));
        compositor.close();
    });
}

#[test]
fn leaving_full_screen_goes_back_to_the_earlier_size() {
    run(Offers::default(), |compositor, log| {
        compositor.configure(800, 500);
        wait_for_line(log, "size 800x500 at 1");
        compositor.fill_screen(1920, 1200);
        wait_for_line(log, "size 1920x1200 at 1");
        log.lock().expect("log").clear();
        compositor.configure(0, 0);
        wait_for_line(log, "size 800x500 at 1");
        compositor.close();
    });
}

#[test]
fn frames_stop_when_nothing_changes_and_start_again() {
    run(Offers::default(), |compositor, log| {
        compositor.configure(0, 0);
        wait_for_line(log, "size 640x480 at 1");
        compositor.wait_for_rest();
        let frames = compositor.window().frames;
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(compositor.window().frames, frames, "frames while idle");

        compositor.focus_keyboard();
        compositor.type_key(compositor::A);
        wait_for_line(log, "text a");
        compositor.wait("a new frame", |window| window.frames > frames);
        compositor.wait_for_rest();
        compositor.close();
    });
}

#[test]
fn keys_type_text_and_a_click_keeps_an_unfinished_accent() {
    let log = run(Offers::default(), |compositor, log| {
        compositor.configure(0, 0);
        wait_for_line(log, "size 640x480 at 1");
        compositor.focus_keyboard();
        compositor.type_key(compositor::A);
        compositor.type_key(compositor::APOSTROPHE);
        compositor.type_key(compositor::E);
        wait_for_line(log, "text é");
        compositor.type_key(compositor::APOSTROPHE);
        compositor.click(10.0, 10.0);
        wait_for_line(log, "text ´");
        compositor.close();
    });
    assert_eq!(
        log,
        [
            "size 640x480 at 1",
            "text a",
            "marked ´",
            "text é",
            "marked ´",
            "text ´",
        ]
    );
}

#[test]
fn a_lost_connection_ends_the_application() {
    run(Offers::default(), |compositor, log| {
        compositor.configure(0, 0);
        wait_for_line(log, "size 640x480 at 1");
    });
}

#[test]
fn a_failed_connection_says_what_sprite_needs() {
    let error = wayland_client::ConnectError::NoCompositor;
    let x11 = super::no_display(&error, true).to_string();
    assert!(x11.contains("X11 is not supported yet"), "{x11}");
    let none = super::no_display(&error, false).to_string();
    assert!(none.contains("needs a Wayland session"), "{none}");
}

#[test]
fn copying_works_within_sprite() {
    let (ours, theirs) = UnixStream::pair().expect("socket");
    let _compositor = Compositor::start(theirs, Offers::default());
    let connection = Connection::from_socket(ours).expect("connection");
    let platform = WaylandPlatform::with_connection(connection).expect("platform");
    platform.write_to_clipboard(ClipboardItem::new_string("a".to_owned()));
    let copied = platform.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("a"));
}
```

- [x] **Step 4: Run them and see them fail**

Run: `cargo test -p sprite-ui --lib wayland`

Expected: FAIL to compile, no `wayland` module.

- [x] **Step 5: Let the loop run only the waiting tasks**

```diff
diff --git a/crates/sprite-ui/src/executor.rs b/crates/sprite-ui/src/executor.rs
index 80b833c..2bbf604 100644
--- a/crates/sprite-ui/src/executor.rs
+++ b/crates/sprite-ui/src/executor.rs
@@ -1136,6 +1136,17 @@ impl ProdDispatcher {
         *self.fg_waker.lock() = waker;
     }
 
+    /// Runs the main-thread runnables that are waiting now. Those they add
+    /// wait for the next call, so a busy pane cannot hold up the window.
+    #[cfg(target_os = "linux")]
+    pub(crate) fn run_waiting_main_thread(&self) {
+        for _ in 0..self.fg_rx.len() {
+            if let Ok(runnable) = self.fg_rx.try_recv() {
+                runnable.run();
+            }
+        }
+    }
+
     /// Drains and runs all queued main-thread runnables on the current thread.
     pub fn drain_main_thread(&self) -> usize {
         struct ResignalOnUnwind<'a> {
```

- [x] **Step 6: Write the platform and its event loop**

Create `crates/sprite-ui/src/platform/linux/wayland/mod.rs`:

```rust
//! Runs Sprite in a Wayland session.

#![expect(
    clippy::wildcard_enum_match_arm,
    reason = "protocols gain events, and Sprite needs few of them"
)]
#![expect(
    clippy::mutable_key_type,
    reason = "an object's identity never changes"
)]

mod client;
mod window;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use rustix::event::{EventfdFlags, PollFd, PollFlags, Timespec, eventfd, poll};
use rustix::io::Errno;
use wayland_client::backend::WaylandError;
use wayland_client::globals::registry_queue_init;
use wayland_client::{ConnectError, Connection, DispatchError, EventQueue};

use self::client::Client;
use super::CosmicTextBackend;
use crate::executor::{BackgroundExecutor, ForegroundExecutor, PlatformDispatcher, ProdDispatcher};
use crate::platform::{
    AnyWindowHandle, ClipboardItem, CursorStyle, Platform, PlatformDisplay, PlatformError,
    PlatformWindow, Result, TerminateReply, TextSystem, WindowParams,
};

/// The Wayland connection, its windows and its event loop.
pub struct WaylandPlatform {
    dispatcher: Arc<ProdDispatcher>,
    background_executor: BackgroundExecutor,
    foreground_executor: ForegroundExecutor,
    text_system: Arc<TextSystem>,
    connection: Connection,
    queue: RefCell<EventQueue<Client>>,
    client: Client,
    /// Readable when a task waits for the main thread.
    wake: Arc<OwnedFd>,
    on_quit: RefCell<Option<Box<dyn FnMut()>>>,
    /// Copies within Sprite only.
    clipboard: RefCell<Option<ClipboardItem>>,
}

impl WaylandPlatform {
    /// Connects to the compositor that the environment names.
    pub fn connect() -> Result<Self> {
        let connection = Connection::connect_to_env()
            .map_err(|error| no_display(&error, std::env::var_os("DISPLAY").is_some()))?;
        Self::with_connection(connection)
    }

    fn with_connection(connection: Connection) -> Result<Self> {
        let failed =
            |error: &dyn std::fmt::Display| PlatformError::NoDisplay(format!("Wayland: {error}"));
        let (globals, queue) =
            registry_queue_init::<Client>(&connection).map_err(|error| failed(&error))?;
        let client = Client::new(&connection, &globals, &queue.handle())?;

        let wake = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)
            .map_err(|error| failed(&error))?;
        let wake = Arc::new(wake);
        let dispatcher = Arc::new(ProdDispatcher::new());
        let signal = Arc::clone(&wake);
        dispatcher.set_main_thread_waker(Some(Arc::new(move || {
            // It can only fail if it is already set, and then the loop wakes.
            rustix::io::write(&signal, &1_u64.to_ne_bytes()).ok();
        })));
        let executor = Arc::clone(&dispatcher) as Arc<dyn PlatformDispatcher>;

        Ok(Self {
            dispatcher,
            background_executor: BackgroundExecutor::new(Arc::clone(&executor)),
            foreground_executor: ForegroundExecutor::new(executor),
            text_system: Arc::new(TextSystem::new(Arc::new(CosmicTextBackend::new()))),
            connection,
            queue: RefCell::new(queue),
            client,
            wake,
            on_quit: RefCell::new(None),
            clipboard: RefCell::new(None),
        })
    }

    /// Handles everything that is waiting, then sleeps until there is more.
    fn turn(&self) -> std::result::Result<(), DispatchError> {
        self.dispatcher.run_waiting_main_thread();
        self.queue
            .borrow_mut()
            .dispatch_pending(&mut self.client.clone())?;
        self.client.repeat_key(Instant::now());
        if self.client.is_quitting() {
            return Ok(());
        }

        let mut wanted = PollFlags::IN;
        match self.connection.flush() {
            Ok(()) => {}
            Err(WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                wanted |= PollFlags::OUT;
            }
            Err(error) => return Err(error.into()),
        }
        // `None` means that events arrived in the meantime.
        let Some(events) = self.queue.borrow().prepare_read() else {
            return Ok(());
        };
        let timeout = self.client.next_repeat().map(|due| {
            let wait = due.saturating_duration_since(Instant::now());
            Timespec {
                tv_sec: i64::try_from(wait.as_secs()).unwrap_or(i64::MAX),
                tv_nsec: i64::from(wait.subsec_nanos()),
            }
        });
        let connection = events.connection_fd();
        let mut ready = [
            PollFd::new(&connection, wanted),
            PollFd::new(&self.wake, PollFlags::IN),
        ];
        match poll(&mut ready, timeout.as_ref()) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(error) => return Err(WaylandError::Io(error.into()).into()),
        }
        let arrived = !(ready[0].revents() - PollFlags::OUT).is_empty();
        let woken = !ready[1].revents().is_empty();
        if woken {
            // Cleared before the tasks run, so none is missed.
            rustix::io::read(&self.wake, &mut [0_u8; 8]).ok();
        }
        if arrived {
            match events.read() {
                Ok(_) => {}
                Err(WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

/// Says why there is no Wayland display.
fn no_display(error: &ConnectError, has_x11: bool) -> PlatformError {
    PlatformError::NoDisplay(if has_x11 {
        format!("Sprite needs Wayland, and X11 is not supported yet ({error})")
    } else {
        format!("Sprite needs a Wayland session ({error})")
    })
}

impl Platform for WaylandPlatform {
    fn background_executor(&self) -> BackgroundExecutor {
        self.background_executor.clone()
    }

    fn foreground_executor(&self) -> ForegroundExecutor {
        self.foreground_executor.clone()
    }

    fn text_system(&self) -> Arc<TextSystem> {
        Arc::clone(&self.text_system)
    }

    fn run(&self, on_finish_launching: Box<dyn FnOnce()>) {
        on_finish_launching();
        while !self.client.is_quitting() {
            if let Err(error) = self.turn() {
                eprintln!("sprite: the connection to the Wayland compositor ended: {error}");
                break;
            }
        }
        let on_quit = self.on_quit.borrow_mut().take();
        if let Some(mut on_quit) = on_quit {
            on_quit();
        }
        // Closed windows disappear now, not when the program has ended.
        self.connection.flush().ok();
    }

    fn quit(&self) {
        self.client.quit();
    }

    fn activate(&self, _ignoring_other_apps: bool) {}

    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        self.client.displays()
    }

    /// Wayland does not say which display is the main one, nor where a window is.
    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        None
    }

    fn active_window(&self) -> Option<AnyWindowHandle> {
        self.client.active_window()
    }

    fn open_window(
        &self,
        handle: AnyWindowHandle,
        params: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        Ok(Box::new(self.client.open_window(handle, &params)?))
    }

    fn open_url(&self, _url: &str) {}

    fn on_open_urls(&self, _callback: Box<dyn FnMut(Vec<String>)>) {}

    fn on_quit(&self, callback: Box<dyn FnMut()>) {
        *self.on_quit.borrow_mut() = Some(callback);
    }

    fn on_reopen(&self, _callback: Box<dyn FnMut()>) {}

    fn on_should_terminate(&self, _callback: Box<dyn FnMut(TerminateReply)>) {}

    fn set_cursor_style(&self, _style: CursorStyle) {}

    fn write_to_clipboard(&self, item: ClipboardItem) {
        *self.clipboard.borrow_mut() = Some(item);
    }

    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        self.clipboard.borrow().clone()
    }

    fn on_keyboard_layout_change(&self, _callback: Box<dyn FnMut()>) {}
}
```

- [x] **Step 7: Write the connection**

Create `crates/sprite-ui/src/platform/linux/wayland/client.rs`:

```rust
// SPDX-License-Identifier: Apache-2.0
// Copyright Zed Industries, Inc.
// Adapted for Sprite from GPUI 0.2.2, `src/platform/linux/wayland/client.rs`,
// with Sprite's changes from v0.9.1: https://github.com/zed-industries/zed.
// Changed to use `Keyboard` and Sprite's own event loop, to report missing
// protocols instead of panicking, and to follow displays that come and go.

//! The connection to the Wayland compositor, and the events it sends.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use wayland_client::backend::ObjectId;
use wayland_client::globals::{GlobalList, GlobalListContents};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
    self, WpCursorShapeDeviceV1,
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::{
    self, WpFractionalScaleV1,
};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::activation::v1::client::xdg_activation_token_v1::{
    self, XdgActivationTokenV1,
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1;
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

use super::window::{WaylandWindow, WindowInner};
use crate::geometry::{Bounds, Pixels, Point, Size, point, px, size};
use crate::input::{
    Capslock, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    NavigationDirection, PlatformInput, ScrollDelta, ScrollWheelEvent, TouchPhase,
};
use crate::platform::linux::Keyboard;
use crate::platform::{
    AnyWindowHandle, DisplayId, PlatformDisplay, PlatformError, Result, WindowParams,
};

/// How far one notch of a mouse wheel scrolls.
const SCROLL_LINES: f32 = 3.0;
/// How much further than the fingers a touchpad scrolls.
const TOUCHPAD_SPEED: f32 = 3.0;
// These are GTK's defaults.
const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(400);
const DOUBLE_CLICK_DISTANCE: f32 = 5.0;

/// What the compositor offers.
pub(super) struct Globals {
    pub queue: QueueHandle<Client>,
    pub compositor: WlCompositor,
    pub wm_base: XdgWmBase,
    seat: WlSeat,
    pub viewporter: Option<WpViewporter>,
    pub fractional_scale: Option<WpFractionalScaleManagerV1>,
    pub decorations: Option<ZxdgDecorationManagerV1>,
    activation: Option<XdgActivationV1>,
    cursor_shapes: Option<WpCursorShapeManagerV1>,
}

impl Globals {
    fn bind(globals: &GlobalList, queue: &QueueHandle<Client>) -> Result<Self> {
        fn needed<T, E: std::fmt::Display>(
            name: &str,
            global: std::result::Result<T, E>,
        ) -> Result<T> {
            global.map_err(|error| {
                PlatformError::NoDisplay(format!(
                    "the Wayland compositor lacks what Sprite needs: {name}: {error}"
                ))
            })
        }
        Ok(Self {
            queue: queue.clone(),
            compositor: needed("wl_compositor", globals.bind(queue, 3..=6, ()))?,
            wm_base: needed("xdg_wm_base", globals.bind(queue, 2..=5, ()))?,
            // Version 5 marks where a group of pointer events ends.
            seat: needed("wl_seat", globals.bind(queue, 5..=9, ()))?,
            viewporter: globals.bind(queue, 1..=1, ()).ok(),
            fractional_scale: globals.bind(queue, 1..=1, ()).ok(),
            decorations: globals.bind(queue, 1..=1, ()).ok(),
            activation: globals.bind(queue, 1..=1, ()).ok(),
            cursor_shapes: globals.bind(queue, 1..=1, ()).ok(),
        })
    }
}

/// A display, as far as the compositor has described it.
struct Output {
    /// The name of the global, by which the compositor removes it.
    global: u32,
    output: WlOutput,
    position: Point<Pixels>,
    pixels: Size<Pixels>,
    scale: i32,
}

#[derive(Debug)]
struct WaylandDisplay {
    id: DisplayId,
    bounds: Bounds<Pixels>,
}

impl PlatformDisplay for WaylandDisplay {
    fn id(&self) -> DisplayId {
        self.id
    }

    fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }
}

impl Output {
    fn display(&self) -> Rc<dyn PlatformDisplay> {
        let scale = self.scale.max(1) as f32;
        Rc::new(WaylandDisplay {
            id: DisplayId(self.output.id().protocol_id()),
            bounds: Bounds::new(
                self.position,
                size(
                    px(self.pixels.width.0 / scale),
                    px(self.pixels.height.0 / scale),
                ),
            ),
        })
    }
}

/// Counts clicks that belong together.
#[derive(Default)]
struct Clicks {
    last: Option<(MouseButton, Instant, Point<Pixels>)>,
    count: usize,
}

impl Clicks {
    fn press(&mut self, button: MouseButton, now: Instant, position: Point<Pixels>) -> usize {
        let again = self.last.is_some_and(|(last_button, at, place)| {
            last_button == button
                && now.duration_since(at) < DOUBLE_CLICK_INTERVAL
                && (position.x.0 - place.x.0).abs() <= DOUBLE_CLICK_DISTANCE
                && (position.y.0 - place.y.0).abs() <= DOUBLE_CLICK_DISTANCE
        });
        self.count = if again { self.count + 1 } else { 1 };
        self.last = Some((button, now, position));
        self.count
    }
}

/// Scrolling since the last pointer frame. A wheel reports both kinds, and
/// its lines are the ones to use.
#[derive(Default)]
struct Scroll {
    lines: Option<Point<f32>>,
    pixels: Option<Point<f32>>,
}

impl Scroll {
    /// Adds `amount`, which Wayland counts downwards and Sprite upwards.
    fn add(total: &mut Option<Point<f32>>, axis: wl_pointer::Axis, shift: bool, amount: f32) {
        let total = total.get_or_insert_default();
        if shift || axis == wl_pointer::Axis::HorizontalScroll {
            total.x -= amount;
        } else {
            total.y -= amount;
        }
    }

    fn take(&mut self) -> Option<ScrollDelta> {
        let Self { lines, pixels } = std::mem::take(self);
        lines
            .map(ScrollDelta::Lines)
            .or_else(|| pixels.map(|by| ScrollDelta::Pixels(point(px(by.x), px(by.y)))))
    }
}

#[derive(Default)]
struct Pointer {
    device: Option<WlPointer>,
    cursor: Option<WpCursorShapeDeviceV1>,
    window: Option<Rc<WindowInner>>,
    position: Point<Pixels>,
    pressed: Option<MouseButton>,
    clicks: Clicks,
    scroll: Scroll,
}

struct Seat {
    keyboard_device: Option<WlKeyboard>,
    keyboard: Keyboard,
    keyboard_window: Option<Rc<WindowInner>>,
    modifiers: Modifiers,
    capslock: Capslock,
    pointer: Pointer,
    /// Whether the window was given the keyboard and not used since, so that
    /// the click that did it can be told apart.
    just_entered: bool,
    /// The user's last action, which shows that a request comes from them.
    serial: u32,
}

/// The connection. Every copy is the same one.
///
/// Nothing in it stays borrowed while a window runs a callback, because
/// callbacks open and close windows.
#[derive(Clone)]
pub(super) struct Client(Rc<Shared>);

struct Shared {
    connection: Connection,
    globals: Rc<Globals>,
    quitting: Cell<bool>,
    windows: RefCell<HashMap<ObjectId, Rc<WindowInner>>>,
    outputs: RefCell<HashMap<ObjectId, Output>>,
    seat: RefCell<Seat>,
    /// Tests have no compositor that can show frames.
    #[cfg(test)]
    draws: Cell<bool>,
}

impl Client {
    pub fn new(
        connection: &Connection,
        globals: &GlobalList,
        queue: &QueueHandle<Self>,
    ) -> Result<Self> {
        let this = Self(Rc::new(Shared {
            connection: connection.clone(),
            globals: Rc::new(Globals::bind(globals, queue)?),
            quitting: Cell::new(false),
            windows: RefCell::default(),
            outputs: RefCell::default(),
            seat: RefCell::new(Seat {
                keyboard_device: None,
                keyboard: Keyboard::new(),
                keyboard_window: None,
                modifiers: Modifiers::default(),
                capslock: Capslock::default(),
                pointer: Pointer::default(),
                just_entered: false,
                serial: 0,
            }),
            #[cfg(test)]
            draws: Cell::new(true),
        }));
        for global in globals.contents().clone_list() {
            if global.interface == WlOutput::interface().name {
                this.add_output(globals.registry(), global.name, global.version, queue);
            }
        }
        Ok(this)
    }

    #[cfg(test)]
    pub fn draw_nothing(&self) {
        self.0.draws.set(false);
    }

    #[cfg(test)]
    pub fn use_keyboard(&self, keyboard: Keyboard) {
        self.0.seat.borrow_mut().keyboard = keyboard;
    }

    #[cfg(test)]
    fn draws(&self) -> bool {
        self.0.draws.get()
    }

    #[cfg(not(test))]
    const fn draws(&self) -> bool {
        true
    }

    pub fn is_quitting(&self) -> bool {
        self.0.quitting.get()
    }

    pub fn quit(&self) {
        self.0.quitting.set(true);
    }

    pub fn open_window(
        &self,
        handle: AnyWindowHandle,
        params: &WindowParams,
    ) -> Result<WaylandWindow> {
        let window = WaylandWindow::open(
            self,
            &self.0.connection,
            &self.0.globals,
            handle,
            params,
            self.draws(),
        )?;
        let inner = Rc::clone(window.inner());
        self.0
            .windows
            .borrow_mut()
            .insert(inner.surface().id(), inner);
        Ok(window)
    }

    /// Sprite ends with its last window.
    pub fn forget_window(&self, surface: &ObjectId) {
        let is_it = |window: &mut Rc<WindowInner>| window.surface().id() == *surface;
        {
            let mut seat = self.0.seat.borrow_mut();
            // Dropped later: a window must not be freed while this is borrowed.
            let keyboard = seat.keyboard_window.take_if(is_it);
            let pointer = seat.pointer.window.take_if(is_it);
            drop(seat);
            drop((keyboard, pointer));
        }
        let (window, last) = {
            let mut windows = self.0.windows.borrow_mut();
            (windows.remove(surface), windows.is_empty())
        };
        if window.is_some() && last {
            self.quit();
        }
    }

    fn window(&self, surface: &ObjectId) -> Option<Rc<WindowInner>> {
        self.0.windows.borrow().get(surface).cloned()
    }

    pub fn active_window(&self) -> Option<AnyWindowHandle> {
        let seat = self.0.seat.borrow();
        seat.keyboard_window.as_ref().map(|window| window.handle())
    }

    pub fn mouse_position(&self) -> Point<Pixels> {
        self.0.seat.borrow().pointer.position
    }

    pub fn modifiers(&self) -> Modifiers {
        self.0.seat.borrow().modifiers
    }

    pub fn capslock(&self) -> Capslock {
        self.0.seat.borrow().capslock
    }

    /// Asks the compositor to bring a window to the front. It may only mark
    /// the window as wanting attention, for which it needs the `app_id`.
    pub fn activate(&self, surface: &WlSurface, app_id: Option<&str>) {
        let globals = &self.0.globals;
        let Some(activation) = &globals.activation else {
            return;
        };
        let token = activation.get_activation_token(&globals.queue, surface.clone());
        if let Some(app_id) = app_id {
            token.set_app_id(app_id.to_owned());
        }
        token.set_serial(self.0.seat.borrow().serial, &globals.seat);
        token.set_surface(surface);
        token.commit();
    }

    pub fn next_repeat(&self) -> Option<Instant> {
        self.0.seat.borrow().keyboard.next_repeat()
    }

    pub fn repeat_key(&self, now: Instant) {
        let repeated = {
            let mut seat = self.0.seat.borrow_mut();
            seat.keyboard.repeat(now).zip(seat.keyboard_window.clone())
        };
        if let Some((event, window)) = repeated {
            window.key_down(event);
        }
    }

    fn add_output(
        &self,
        registry: &WlRegistry,
        name: u32,
        version: u32,
        queue: &QueueHandle<Self>,
    ) {
        // Version 2 says when the description is complete.
        if version < 2 {
            return;
        }
        let output = registry.bind::<WlOutput, _, _>(name, version.min(4), queue, ());
        self.0.outputs.borrow_mut().insert(
            output.id(),
            Output {
                global: name,
                output,
                position: Point::default(),
                pixels: Size::default(),
                scale: 1,
            },
        );
    }

    pub fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        let outputs = self.0.outputs.borrow();
        outputs.values().map(Output::display).collect()
    }

    /// The sharpest of `outputs`.
    pub fn display_of(&self, outputs: &HashSet<ObjectId>) -> Option<Rc<dyn PlatformDisplay>> {
        let known = self.0.outputs.borrow();
        outputs
            .iter()
            .filter_map(|id| known.get(id))
            .max_by_key(|output| output.scale)
            .map(Output::display)
    }

    pub fn largest_scale(&self, outputs: &HashSet<ObjectId>) -> Option<i32> {
        let known = self.0.outputs.borrow();
        outputs
            .iter()
            .filter_map(|id| known.get(id))
            .map(|output| output.scale)
            .max()
    }

    fn update_output_scales(&self) {
        let windows: Vec<_> = self.0.windows.borrow().values().cloned().collect();
        for window in windows {
            window.use_output_scale(self);
        }
    }

    /// Gives the keyboard to a window, or to none.
    fn focus(&self, window: Option<Rc<WindowInner>>) {
        let (previous, unfinished) = {
            let mut seat = self.0.seat.borrow_mut();
            let unfinished = seat.keyboard.leave();
            seat.just_entered = window.is_some();
            (
                std::mem::replace(&mut seat.keyboard_window, window.clone()),
                unfinished,
            )
        };
        if let Some(previous) = previous {
            if let Some(unfinished) = unfinished {
                previous.key(unfinished);
            }
            if !window
                .as_ref()
                .is_some_and(|window| Rc::ptr_eq(window, &previous))
            {
                previous.set_active(false);
            }
        }
        if let Some(window) = window {
            window.set_active(true);
        }
    }

    fn press_button(&self, button: MouseButton, serial: u32) {
        let now = Instant::now();
        let (keyboard_window, unfinished) = {
            let mut seat = self.0.seat.borrow_mut();
            seat.serial = serial;
            (seat.keyboard_window.clone(), seat.keyboard.finish())
        };
        if let Some((window, unfinished)) = keyboard_window.zip(unfinished) {
            window.key(unfinished);
        }
        let (window, event) = {
            let mut seat = self.0.seat.borrow_mut();
            let first_mouse = std::mem::take(&mut seat.just_entered);
            let modifiers = seat.modifiers;
            let pointer = &mut seat.pointer;
            pointer.pressed = Some(button);
            let event = MouseDownEvent {
                button,
                position: pointer.position,
                modifiers,
                click_count: pointer.clicks.press(button, now, pointer.position),
                first_mouse,
            };
            (pointer.window.clone(), event)
        };
        if let Some(window) = window {
            window.input(PlatformInput::MouseDown(event));
        }
    }

    /// Builds an event for the window under the pointer and sends it there.
    fn pointer_input(&self, input: impl FnOnce(&mut Seat) -> Option<PlatformInput>) {
        let (window, input) = {
            let mut seat = self.0.seat.borrow_mut();
            let input = input(&mut seat);
            (seat.pointer.window.clone(), input)
        };
        if let Some((window, input)) = window.zip(input) {
            window.input(input);
        }
    }
}

// Needed objects that send nothing Sprite uses.
delegate_noop!(Client: ignore WlCompositor);
delegate_noop!(Client: ignore WlRegion);
delegate_noop!(Client: ignore WpViewporter);
delegate_noop!(Client: ignore WpViewport);
delegate_noop!(Client: ignore WpFractionalScaleManagerV1);
delegate_noop!(Client: ignore ZxdgDecorationManagerV1);
delegate_noop!(Client: ignore ZxdgToplevelDecorationV1);
delegate_noop!(Client: ignore XdgActivationV1);
delegate_noop!(Client: ignore WpCursorShapeManagerV1);
delegate_noop!(Client: ignore WpCursorShapeDeviceV1);

impl Dispatch<WlRegistry, GlobalListContents> for Client {
    fn event(
        this: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == WlOutput::interface().name => {
                this.add_output(registry, name, version, queue);
            }
            wl_registry::Event::GlobalRemove { name } => {
                let mut outputs = this.0.outputs.borrow_mut();
                outputs.retain(|_, output| {
                    let stays = output.global != name;
                    if !stays && output.output.version() >= wl_output::REQ_RELEASE_SINCE {
                        output.output.release();
                    }
                    stays
                });
                drop(outputs);
                this.update_output_scales();
            }
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, ()> for Client {
    fn event(
        this: &mut Self,
        output: &WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let done = matches!(event, wl_output::Event::Done);
        if let Some(output) = this.0.outputs.borrow_mut().get_mut(&output.id()) {
            match event {
                wl_output::Event::Geometry { x, y, .. } => {
                    output.position = point(px(x as f32), px(y as f32));
                }
                wl_output::Event::Mode {
                    flags: WEnum::Value(flags),
                    width,
                    height,
                    ..
                } if flags.contains(wl_output::Mode::Current) => {
                    output.pixels = size(px(width as f32), px(height as f32));
                }
                wl_output::Event::Scale { factor } => output.scale = factor,
                _ => {}
            }
        }
        if done {
            this.update_output_scales();
        }
    }
}

/// The compositor is ready for a window's next frame.
impl Dispatch<WlCallback, ObjectId> for Client {
    fn event(
        this: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        surface: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. })
            && let Some(window) = this.window(surface)
        {
            window.frame();
        }
    }
}

impl Dispatch<WlSurface, ()> for Client {
    fn event(
        this: &mut Self,
        surface: &WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(window) = this.window(&surface.id()) {
            window.surface_event(event, this);
        }
    }
}

impl Dispatch<XdgWmBase, ()> for Client {
    fn event(
        _: &mut Self,
        wm_base: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ObjectId> for Client {
    fn event(
        this: &mut Self,
        _: &XdgSurface,
        event: xdg_surface::Event,
        surface: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event
            && let Some(window) = this.window(surface)
        {
            window.configure(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ObjectId> for Client {
    fn event(
        this: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        surface: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(window) = this.window(surface) {
            window.toplevel_event(event);
        }
    }
}

impl Dispatch<WpFractionalScaleV1, ObjectId> for Client {
    fn event(
        this: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        surface: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && let Some(window) = this.window(surface)
        {
            window.set_scale(scale as f32 / 120.0);
        }
    }
}

impl Dispatch<XdgActivationTokenV1, WlSurface> for Client {
    fn event(
        this: &mut Self,
        token: &XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        surface: &WlSurface,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token: granted } = event {
            token.destroy();
            if let Some(activation) = &this.0.globals.activation
                && this.window(&surface.id()).is_some()
            {
                activation.activate(granted, surface);
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for Client {
    fn event(
        this: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        else {
            return;
        };
        let has_keyboard = capabilities.contains(wl_seat::Capability::Keyboard);
        let has_pointer = capabilities.contains(wl_seat::Capability::Pointer);
        let mut state = this.0.seat.borrow_mut();
        if has_keyboard && state.keyboard_device.is_none() {
            state.keyboard_device = Some(seat.get_keyboard(queue, ()));
        }
        if has_pointer && state.pointer.device.is_none() {
            let device = seat.get_pointer(queue, ());
            state.pointer.cursor = (this.0.globals.cursor_shapes.as_ref())
                .map(|shapes| shapes.get_pointer(&device, queue, ()));
            state.pointer.device = Some(device);
        }
        if !has_pointer && let Some(device) = state.pointer.device.take() {
            if let Some(cursor) = state.pointer.cursor.take() {
                cursor.destroy();
            }
            device.release();
        }
        let keyboard = state.keyboard_device.take_if(|_| !has_keyboard);
        drop(state);
        if let Some(keyboard) = keyboard {
            keyboard.release();
            this.focus(None);
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Client {
    fn event(
        this: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                let mut seat = this.0.seat.borrow_mut();
                if let Err(error) = seat.keyboard.set_keymap(&fd.into(), size) {
                    eprintln!("sprite: {error}");
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                this.0.seat.borrow_mut().keyboard.set_repeat(rate, delay);
            }
            wl_keyboard::Event::Enter {
                serial, surface, ..
            } => {
                this.0.seat.borrow_mut().serial = serial;
                this.focus(this.window(&surface.id()));
            }
            wl_keyboard::Event::Leave { .. } => this.focus(None),
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                let (window, event) = {
                    let mut seat = this.0.seat.borrow_mut();
                    let event = seat.keyboard.set_modifiers(
                        mods_depressed,
                        mods_latched,
                        mods_locked,
                        group,
                    );
                    seat.modifiers = event.modifiers;
                    seat.capslock = event.capslock;
                    (seat.keyboard_window.clone(), event)
                };
                if let Some(window) = window {
                    window.input(PlatformInput::ModifiersChanged(event));
                }
            }
            wl_keyboard::Event::Key {
                serial,
                key,
                state: WEnum::Value(state),
                ..
            } => {
                let mut seat = this.0.seat.borrow_mut();
                let Some(window) = seat.keyboard_window.clone() else {
                    return;
                };
                match state {
                    wl_keyboard::KeyState::Pressed => {
                        seat.serial = serial;
                        let outputs = seat.keyboard.press(key, Instant::now());
                        drop(seat);
                        for output in outputs {
                            window.key(output);
                        }
                    }
                    wl_keyboard::KeyState::Released => {
                        let released = seat.keyboard.release(key);
                        drop(seat);
                        if let Some(event) = released {
                            window.input(PlatformInput::KeyUp(event));
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// Names a button from `<linux/input-event-codes.h>`.
const fn mouse_button(code: u32) -> Option<MouseButton> {
    Some(match code {
        0x110 => MouseButton::Left,
        0x111 => MouseButton::Right,
        0x112 => MouseButton::Middle,
        // The side and back buttons, then the extra and forward ones.
        0x113 | 0x116 => MouseButton::Navigate(NavigationDirection::Back),
        0x114 | 0x115 => MouseButton::Navigate(NavigationDirection::Forward),
        _ => return None,
    })
}

impl Dispatch<WlPointer, ()> for Client {
    fn event(
        this: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                let window = this.window(&surface.id());
                {
                    let mut seat = this.0.seat.borrow_mut();
                    let pointer = &mut seat.pointer;
                    pointer.position = point(px(surface_x as f32), px(surface_y as f32));
                    pointer.pressed = None;
                    pointer.window.clone_from(&window);
                    // The pointer keeps its last shape until someone sets one.
                    if let Some(cursor) = &pointer.cursor {
                        cursor.set_shape(serial, wp_cursor_shape_device_v1::Shape::Default);
                    }
                }
                if let Some(window) = window {
                    window.set_hovered(true);
                }
            }
            wl_pointer::Event::Leave { .. } => {
                let window = {
                    let mut seat = this.0.seat.borrow_mut();
                    seat.pointer.pressed = None;
                    seat.pointer.window.take()
                };
                if let Some(window) = window {
                    window.set_hovered(false);
                }
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => this.pointer_input(|seat| {
                let position = point(px(surface_x as f32), px(surface_y as f32));
                seat.pointer.position = position;
                seat.just_entered = false;
                Some(PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    pressed_button: seat.pointer.pressed,
                    modifiers: seat.modifiers,
                }))
            }),
            wl_pointer::Event::Button {
                serial,
                button,
                state: WEnum::Value(state),
                ..
            } => {
                let Some(button) = mouse_button(button) else {
                    return;
                };
                if state == wl_pointer::ButtonState::Pressed {
                    this.press_button(button, serial);
                } else {
                    this.pointer_input(|seat| {
                        seat.pointer.pressed = None;
                        Some(PlatformInput::MouseUp(MouseUpEvent {
                            button,
                            position: seat.pointer.position,
                            modifiers: seat.modifiers,
                            click_count: seat.pointer.clicks.count,
                        }))
                    });
                }
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => this.scroll(
                |scroll| &mut scroll.pixels,
                axis,
                value as f32 * TOUCHPAD_SPEED,
            ),
            wl_pointer::Event::AxisDiscrete {
                axis: WEnum::Value(axis),
                discrete,
            } => this.scroll(
                |scroll| &mut scroll.lines,
                axis,
                discrete as f32 * SCROLL_LINES,
            ),
            // Replaces `AxisDiscrete` from version 8.
            wl_pointer::Event::AxisValue120 {
                axis: WEnum::Value(axis),
                value120,
            } => this.scroll(
                |scroll| &mut scroll.lines,
                axis,
                value120 as f32 / 120.0 * SCROLL_LINES,
            ),
            wl_pointer::Event::Frame => this.pointer_input(|seat| {
                let delta = seat.pointer.scroll.take()?;
                Some(PlatformInput::ScrollWheel(ScrollWheelEvent {
                    position: seat.pointer.position,
                    delta,
                    modifiers: seat.modifiers,
                    touch_phase: TouchPhase::Moved,
                }))
            }),
            _ => {}
        }
    }
}

impl Client {
    fn scroll(
        &self,
        total: fn(&mut Scroll) -> &mut Option<Point<f32>>,
        axis: wl_pointer::Axis,
        amount: f32,
    ) {
        let mut seat = self.0.seat.borrow_mut();
        let shift = seat.modifiers.shift;
        Scroll::add(total(&mut seat.pointer.scroll), axis, shift, amount);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_clicks_in_one_place_count_together() {
        let start = Instant::now();
        let later = |ms| start + Duration::from_millis(ms);
        let at = |x| point(px(x), px(0.0));
        let (left, right) = (MouseButton::Left, MouseButton::Right);
        let mut clicks = Clicks::default();
        assert_eq!(clicks.press(left, start, at(0.0)), 1);
        assert_eq!(clicks.press(left, later(300), at(5.0)), 2);
        assert_eq!(clicks.press(left, later(600), at(5.0)), 3);
        assert_eq!(clicks.press(left, later(1100), at(5.0)), 1, "too late");
        assert_eq!(clicks.press(left, later(1200), at(11.0)), 1, "too far");
        assert_eq!(
            clicks.press(right, later(1300), at(11.0)),
            1,
            "another button"
        );
    }

    #[test]
    fn a_wheel_scrolls_by_lines_and_a_touchpad_by_pixels() {
        let (up_down, sideways) = (
            wl_pointer::Axis::VerticalScroll,
            wl_pointer::Axis::HorizontalScroll,
        );
        let mut scroll = Scroll::default();
        assert!(scroll.take().is_none());
        Scroll::add(&mut scroll.pixels, up_down, false, 15.0);
        Scroll::add(&mut scroll.pixels, sideways, false, -2.0);
        let Some(ScrollDelta::Pixels(by)) = scroll.take() else {
            panic!("a touchpad scrolls by pixels");
        };
        assert_eq!((by.x.0, by.y.0), (2.0, -15.0));

        Scroll::add(&mut scroll.pixels, up_down, true, 15.0);
        Scroll::add(&mut scroll.lines, up_down, true, SCROLL_LINES);
        let Some(ScrollDelta::Lines(by)) = scroll.take() else {
            panic!("a wheel scrolls by lines");
        };
        assert_eq!((by.x, by.y), (-3.0, 0.0), "Shift scrolls sideways");
        assert!(scroll.take().is_none());
    }

    #[test]
    fn extra_mouse_buttons_go_back_and_forward() {
        let back = MouseButton::Navigate(NavigationDirection::Back);
        assert_eq!(mouse_button(0x113), Some(back));
        assert_eq!(mouse_button(0x120), None);
    }
}
```

- [x] **Step 8: Write the window**

Create `crates/sprite-ui/src/platform/linux/wayland/window.rs`:

```rust
// SPDX-License-Identifier: Apache-2.0
// Copyright Zed Industries, Inc.
// Adapted for Sprite from GPUI 0.2.2, `src/platform/linux/wayland/window.rs`,
// with Sprite's changes from v0.9.1: https://github.com/zed-industries/zed.
// Changed to draw with `wgpu`, to use no client-side decorations, and to keep
// frames coming when Sprite has nothing to draw.

//! One Wayland window.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Arc;

use wayland_client::backend::ObjectId;
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Proxy as _};
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::WpFractionalScaleV1;
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::{
    self, ZxdgToplevelDecorationV1,
};
use wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface;
use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
use wgpu::rwh;

use super::client::{Client, Globals};
use crate::geometry::{Bounds, Pixels, Point, Size, px, size};
use crate::gpu::GpuBackend;
use crate::gpu::wgpu::WgpuGpu;
use crate::input::{
    Capslock, DispatchEventResult, KeyDownEvent, Modifiers, PlatformInput, PlatformInputHandler,
};
use crate::platform::linux::KeyOutput;
use crate::platform::{
    AnyWindowHandle, CursorStyle, FrameWaker, PlatformDisplay, PlatformError, PlatformWindow,
    RequestFrameOptions, Result, WindowBackgroundAppearance, WindowBounds, WindowParams,
};

type ResizeCallback = Box<dyn FnMut(Size<Pixels>, f32)>;

#[derive(Default)]
struct Callbacks {
    request_frame: Option<Box<dyn FnMut(RequestFrameOptions)>>,
    input: Option<Box<dyn FnMut(PlatformInput) -> DispatchEventResult>>,
    active_status_change: Option<Box<dyn FnMut(bool)>>,
    hover_status_change: Option<Box<dyn FnMut(bool)>>,
    resize: Option<ResizeCallback>,
    should_close: Option<Box<dyn FnMut() -> bool>>,
    close: Option<Box<dyn FnOnce()>>,
}

/// What the compositor asks for, until it says that this is all.
#[derive(Clone, Copy, Default)]
struct Configure {
    size: Option<Size<Pixels>>,
    fullscreen: bool,
    maximized: bool,
    resizing: bool,
}

struct State {
    configured: bool,
    frame_delivery: bool,
    frame_pending: bool,
    /// Whether the frame being drawn reached the compositor.
    presented: bool,
    force_render: bool,
    /// Limits interactive resizing to one size for each frame.
    resize_throttle: bool,
    pending: Configure,
    size: Size<Pixels>,
    /// The size to go back to after full screen.
    floating_size: Size<Pixels>,
    scale: f32,
    fullscreen: bool,
    maximized: bool,
    active: bool,
    hovered: bool,
    opaque: bool,
    outputs: HashSet<ObjectId>,
    title: String,
    input_handler: Option<PlatformInputHandler>,
}

/// The window as the connection sees it.
pub(super) struct WindowInner {
    handle: AnyWindowHandle,
    app_id: Option<String>,
    globals: Rc<Globals>,
    surface: WlSurface,
    xdg_surface: XdgSurface,
    toplevel: XdgToplevel,
    decoration: Option<ZxdgToplevelDecorationV1>,
    viewport: Option<WpViewport>,
    fractional_scale: Option<WpFractionalScaleV1>,
    state: RefCell<State>,
    callbacks: RefCell<Callbacks>,
}

/// Lets `wgpu` draw into the window. It keeps the connection and the surface
/// alive for as long as the GPU uses them.
struct DrawTarget {
    connection: Connection,
    surface: WlSurface,
}

impl rwh::HasWindowHandle for DrawTarget {
    fn window_handle(&self) -> std::result::Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        let surface =
            NonNull::new(self.surface.id().as_ptr().cast()).ok_or(rwh::HandleError::Unavailable)?;
        let handle = rwh::WaylandWindowHandle::new(surface);
        // SAFETY: `WaylandWindow` destroys the surface only after its GPU,
        // which holds this target.
        Ok(unsafe { rwh::WindowHandle::borrow_raw(handle.into()) })
    }
}

impl rwh::HasDisplayHandle for DrawTarget {
    fn display_handle(&self) -> std::result::Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        let display = NonNull::new(self.connection.backend().display_ptr().cast())
            .ok_or(rwh::HandleError::Unavailable)?;
        let handle = rwh::WaylandDisplayHandle::new(display);
        // SAFETY: `self.connection` keeps the display open.
        Ok(unsafe { rwh::DisplayHandle::borrow_raw(handle.into()) })
    }
}

impl WindowInner {
    pub(super) fn surface(&self) -> &WlSurface {
        &self.surface
    }

    pub(super) const fn handle(&self) -> AnyWindowHandle {
        self.handle
    }

    /// Runs a callback. Nothing is borrowed meanwhile, because callbacks call
    /// back into the window.
    fn call<T, R>(
        &self,
        slot: fn(&mut Callbacks) -> &mut Option<T>,
        run: impl FnOnce(&mut T) -> R,
    ) -> Option<R> {
        let mut callback = slot(&mut self.callbacks.borrow_mut()).take()?;
        let result = run(&mut callback);
        slot(&mut self.callbacks.borrow_mut()).get_or_insert(callback);
        Some(result)
    }

    fn with_input_handler(&self, run: impl FnOnce(&mut PlatformInputHandler)) {
        let handler = self.state.borrow_mut().input_handler.take();
        if let Some(mut handler) = handler {
            run(&mut handler);
            self.state.borrow_mut().input_handler.get_or_insert(handler);
        }
    }

    /// Asks the compositor to say when the next frame should be drawn. This
    /// takes effect with the next commit.
    fn request_frame(&self, state: &mut State) {
        self.surface.frame(&self.globals.queue, self.surface.id());
        state.frame_pending = true;
    }

    fn set_frame_delivery(&self, active: bool) {
        let mut state = self.state.borrow_mut();
        state.frame_delivery = active;
        // Drawing before the compositor gives a size is a protocol error.
        if active && state.configured && !state.frame_pending {
            self.request_frame(&mut state);
            self.surface.commit();
        }
    }

    /// Draws a frame, if there is anything new.
    pub(super) fn frame(&self) {
        let options = {
            let mut state = self.state.borrow_mut();
            state.frame_pending = false;
            state.resize_throttle = false;
            if !state.frame_delivery {
                return;
            }
            self.request_frame(&mut state);
            state.presented = false;
            RequestFrameOptions {
                force_render: std::mem::take(&mut state.force_render),
                ..Default::default()
            }
        };
        self.call(
            |callbacks| &mut callbacks.request_frame,
            |draw| draw(options),
        );
        // Drawing commits the surface. Without a commit the compositor would
        // never answer the request for the next frame.
        if !self.state.borrow().presented {
            self.surface.commit();
        }
    }

    pub(super) fn toplevel_event(&self, event: xdg_toplevel::Event) {
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                let mut pending = Configure {
                    size: (width > 0 && height > 0)
                        .then(|| size(px(width as f32), px(height as f32))),
                    ..Default::default()
                };
                for state in states.as_chunks().0 {
                    let state = u32::from_ne_bytes(*state);
                    pending.fullscreen |= state == xdg_toplevel::State::Fullscreen as u32;
                    pending.maximized |= state == xdg_toplevel::State::Maximized as u32;
                    pending.resizing |= state == xdg_toplevel::State::Resizing as u32;
                }
                self.state.borrow_mut().pending = pending;
            }
            xdg_toplevel::Event::Close => {
                let close = self.call(|callbacks| &mut callbacks.should_close, |ask| ask());
                if close.unwrap_or(true) {
                    let close = self.callbacks.borrow_mut().close.take();
                    if let Some(close) = close {
                        close();
                    }
                }
            }
            _ => {}
        }
    }

    /// The compositor described the whole of the next state.
    pub(super) fn configure(&self, serial: u32) {
        let (size, first) = {
            let mut state = self.state.borrow_mut();
            let pending = state.pending;
            let filled = pending.fullscreen || pending.maximized;
            let was_filled = state.fullscreen || state.maximized;
            state.fullscreen = pending.fullscreen;
            state.maximized = pending.maximized;
            if pending.resizing && state.resize_throttle {
                return;
            }
            let size = pending.size.unwrap_or(if was_filled && !filled {
                state.floating_size
            } else {
                state.size
            });
            if !filled {
                state.floating_size = size;
            }
            // The same size draws no frame, which would lift the limit.
            state.resize_throttle = pending.resizing && size != state.size;
            (size, !std::mem::replace(&mut state.configured, true))
        };
        self.xdg_surface.ack_configure(serial);
        self.set_size_and_scale(Some(size), None);
        if first {
            self.frame();
        }
    }

    pub(super) fn set_scale(&self, scale: f32) {
        self.set_size_and_scale(None, Some(scale));
    }

    fn set_size_and_scale(&self, size: Option<Size<Pixels>>, scale: Option<f32>) {
        let (size, scale) = {
            let mut state = self.state.borrow_mut();
            let next = (size.unwrap_or(state.size), scale.unwrap_or(state.scale));
            if next == (state.size, state.scale) {
                return;
            }
            (state.size, state.scale) = next;
            next
        };
        self.update_surface();
        self.call(
            |callbacks| &mut callbacks.resize,
            |resize| resize(size, scale),
        );
    }

    /// Tells the compositor the size of the window and which part hides what
    /// is behind it.
    fn update_surface(&self) {
        let state = self.state.borrow();
        let (width, height) = (state.size.width.0 as i32, state.size.height.0 as i32);
        if let Some(viewport) = &self.viewport {
            viewport.set_destination(width.max(1), height.max(1));
        }
        if state.opaque {
            let region = self
                .globals
                .compositor
                .create_region(&self.globals.queue, ());
            region.add(0, 0, width, height);
            self.surface.set_opaque_region(Some(&region));
            region.destroy();
        } else {
            self.surface.set_opaque_region(None);
        }
    }

    pub(super) fn surface_event(&self, event: wl_surface::Event, client: &Client) {
        match event {
            wl_surface::Event::Enter { output } => {
                self.state.borrow_mut().outputs.insert(output.id());
                self.use_output_scale(client);
            }
            wl_surface::Event::Leave { output } => {
                self.state.borrow_mut().outputs.remove(&output.id());
                self.use_output_scale(client);
            }
            wl_surface::Event::PreferredBufferScale { factor }
                if self.fractional_scale.is_none() =>
            {
                self.surface.set_buffer_scale(factor);
                self.set_scale(factor as f32);
            }
            _ => {}
        }
    }

    /// Follows the displays the window is on, for compositors that do not say
    /// which scale they prefer.
    pub(super) fn use_output_scale(&self, client: &Client) {
        if self.fractional_scale.is_some()
            || self.surface.version() >= wl_surface::EVT_PREFERRED_BUFFER_SCALE_SINCE
        {
            return;
        }
        let scale = client.largest_scale(&self.state.borrow().outputs);
        if let Some(scale) = scale {
            self.surface.set_buffer_scale(scale);
            self.set_scale(scale as f32);
        }
    }

    pub(super) fn input(&self, input: PlatformInput) -> DispatchEventResult {
        self.call(|callbacks| &mut callbacks.input, |handle| handle(input))
            .unwrap_or_default()
    }

    pub(super) fn key(&self, output: KeyOutput) {
        match output {
            KeyOutput::Key(event) => self.key_down(event),
            KeyOutput::Preedit(text) => self.with_input_handler(|handler| {
                if !text.is_empty() {
                    handler.replace_and_mark_text_in_range(None, &text, None);
                } else if let Some(marked) = handler.marked_text_range() {
                    handler.replace_text_in_range(Some(marked), "");
                }
            }),
            KeyOutput::Commit(text) => {
                self.with_input_handler(|handler| handler.replace_text_in_range(None, &text));
            }
        }
    }

    /// Offers a key to Sprite, then types it if nothing used it.
    pub(super) fn key_down(&self, event: KeyDownEvent) {
        let text = event
            .keystroke
            .key_char
            .clone()
            .filter(|_| event.keystroke.modifiers.is_subset_of(&Modifiers::shift()));
        let result = self.input(PlatformInput::KeyDown(event));
        if result.propagate
            && !result.default_prevented
            && let Some(text) = text
        {
            self.with_input_handler(|handler| {
                handler.replace_text_in_range_from_key(None, &text);
            });
        }
    }

    pub(super) fn set_active(&self, active: bool) {
        if std::mem::replace(&mut self.state.borrow_mut().active, active) != active {
            self.call(
                |callbacks| &mut callbacks.active_status_change,
                |changed| changed(active),
            );
        }
    }

    pub(super) fn set_hovered(&self, hovered: bool) {
        if std::mem::replace(&mut self.state.borrow_mut().hovered, hovered) != hovered {
            self.call(
                |callbacks| &mut callbacks.hover_status_change,
                |changed| changed(hovered),
            );
        }
    }
}

/// The window as Sprite sees it.
pub struct WaylandWindow {
    /// `None` only in tests without a compositor that can show frames.
    gpu: Option<WgpuGpu>,
    window: Rc<WindowInner>,
    client: Client,
}

impl WaylandWindow {
    pub(super) fn open(
        client: &Client,
        connection: &Connection,
        globals: &Rc<Globals>,
        handle: AnyWindowHandle,
        params: &WindowParams,
        draws: bool,
    ) -> Result<Self> {
        let queue = &globals.queue;
        let surface = globals.compositor.create_surface(queue, ());
        let id = surface.id();
        let xdg_surface = globals.wm_base.get_xdg_surface(&surface, queue, id.clone());
        let toplevel = xdg_surface.get_toplevel(queue, id.clone());
        let title = params
            .titlebar
            .as_ref()
            .and_then(|titlebar| titlebar.title.as_ref())
            .map(ToString::to_string)
            .unwrap_or_default();
        toplevel.set_title(title.clone());
        if let Some(app_id) = &params.app_id {
            toplevel.set_app_id(app_id.clone());
        }
        if let Some(least) = params.window_min_size {
            toplevel.set_min_size(least.width.0 as i32, least.height.0 as i32);
        }
        // Where a compositor offers none, as on GNOME, the window has no title bar.
        let decoration = globals.decorations.as_ref().map(|decorations| {
            let decoration = decorations.get_toplevel_decoration(&toplevel, queue, ());
            decoration.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
            decoration
        });
        let viewport = globals
            .viewporter
            .as_ref()
            .map(|viewporter| viewporter.get_viewport(&surface, queue, ()));
        // A fractional scale needs a viewport to state the size of the window.
        let fractional_scale = globals
            .fractional_scale
            .as_ref()
            .filter(|_| viewport.is_some())
            .map(|scales| scales.get_fractional_scale(&surface, queue, id));

        let mut this = Self {
            gpu: None,
            window: Rc::new(WindowInner {
                handle,
                app_id: params.app_id.clone(),
                globals: Rc::clone(globals),
                surface: surface.clone(),
                xdg_surface,
                toplevel,
                decoration,
                viewport,
                fractional_scale,
                state: RefCell::new(State {
                    configured: false,
                    frame_delivery: true,
                    frame_pending: false,
                    presented: false,
                    force_render: false,
                    resize_throttle: false,
                    pending: Configure::default(),
                    size: params.bounds.size,
                    floating_size: params.bounds.size,
                    scale: 1.0,
                    fullscreen: false,
                    maximized: false,
                    active: false,
                    hovered: false,
                    opaque: true,
                    outputs: HashSet::new(),
                    title,
                    input_handler: None,
                }),
                callbacks: RefCell::default(),
            }),
            client: client.clone(),
        };
        if draws {
            let target = DrawTarget {
                connection: connection.clone(),
                surface: surface.clone(),
            };
            let gpu = WgpuGpu::new_for_window(
                Arc::new(target),
                params.bounds.size.to_surface_pixels(1.0),
                1.0,
                params.atlas_page_size,
                params.vram_budget_bytes,
            )
            .map_err(|error| PlatformError::WindowCreationFailed(error.to_string()))?;
            this.gpu = Some(gpu);
        }
        this.window.update_surface();
        surface.commit();
        Ok(this)
    }

    pub(super) const fn inner(&self) -> &Rc<WindowInner> {
        &self.window
    }
}

impl Drop for WaylandWindow {
    fn drop(&mut self) {
        // The GPU draws into the surface, so it goes first.
        self.gpu = None;
        let window = &self.window;
        self.client.forget_window(&window.surface.id());
        if let Some(fractional_scale) = &window.fractional_scale {
            fractional_scale.destroy();
        }
        if let Some(viewport) = &window.viewport {
            viewport.destroy();
        }
        if let Some(decoration) = &window.decoration {
            decoration.destroy();
        }
        window.toplevel.destroy();
        window.xdg_surface.destroy();
        window.surface.destroy();
    }
}

impl PlatformWindow for WaylandWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        Bounds::new(Point::default(), self.content_size())
    }

    fn is_maximized(&self) -> bool {
        self.window.state.borrow().maximized
    }

    fn window_bounds(&self) -> WindowBounds {
        let state = self.window.state.borrow();
        let floating = Bounds::new(Point::default(), state.floating_size);
        if state.fullscreen {
            WindowBounds::Fullscreen(floating)
        } else if state.maximized {
            WindowBounds::Maximized(floating)
        } else {
            WindowBounds::Windowed(Bounds::new(Point::default(), state.size))
        }
    }

    fn content_size(&self) -> Size<Pixels> {
        self.window.state.borrow().size
    }

    fn resize(&mut self, size: Size<Pixels>) {
        self.window.set_size_and_scale(Some(size), None);
    }

    fn scale_factor(&self) -> f32 {
        self.window.state.borrow().scale
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        self.client.display_of(&self.window.state.borrow().outputs)
    }

    fn mouse_position(&self) -> Point<Pixels> {
        self.client.mouse_position()
    }

    fn modifiers(&self) -> Modifiers {
        self.client.modifiers()
    }

    fn capslock(&self) -> Capslock {
        self.client.capslock()
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.window.state.borrow_mut().input_handler = Some(input_handler);
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.window.state.borrow_mut().input_handler.take()
    }

    fn activate(&self) {
        self.client
            .activate(&self.window.surface, self.window.app_id.as_deref());
    }

    fn is_active(&self) -> bool {
        self.window.state.borrow().active
    }

    fn is_hovered(&self) -> bool {
        self.window.state.borrow().hovered
    }

    fn set_title(&mut self, title: &str) {
        title.clone_into(&mut self.window.state.borrow_mut().title);
        self.window.toplevel.set_title(title.to_owned());
    }

    fn get_title(&self) -> String {
        self.window.state.borrow().title.clone()
    }

    fn set_background_appearance(&self, background: WindowBackgroundAppearance) {
        self.window.state.borrow_mut().opaque = background == WindowBackgroundAppearance::Opaque;
        self.window.update_surface();
    }

    fn minimize(&self) {
        self.window.toplevel.set_minimized();
    }

    fn zoom(&self) {
        if self.is_maximized() {
            self.window.toplevel.unset_maximized();
        } else {
            self.window.toplevel.set_maximized();
        }
    }

    fn toggle_fullscreen(&self) {
        if self.is_fullscreen() {
            self.window.toplevel.unset_fullscreen();
        } else {
            self.window.toplevel.set_fullscreen(None);
        }
    }

    fn is_fullscreen(&self) -> bool {
        self.window.state.borrow().fullscreen
    }

    fn set_cursor_style(&self, _style: CursorStyle) {}

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.window.callbacks.borrow_mut().request_frame = Some(callback);
    }

    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        self.window.callbacks.borrow_mut().input = Some(callback);
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.window.callbacks.borrow_mut().active_status_change = Some(callback);
    }

    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.window.callbacks.borrow_mut().hover_status_change = Some(callback);
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.window.callbacks.borrow_mut().resize = Some(callback);
    }

    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.window.callbacks.borrow_mut().should_close = Some(callback);
    }

    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.window.callbacks.borrow_mut().close = Some(callback);
    }

    fn set_frame_delivery(&self, active: bool) {
        self.window.set_frame_delivery(active);
    }

    fn frame_waker(&self) -> Option<FrameWaker> {
        let window = Rc::downgrade(&self.window);
        Some(Rc::new(move || {
            if let Some(window) = window.upgrade() {
                window.set_frame_delivery(true);
            }
        }))
    }

    fn completed_frame(&self) {
        let shown = self.gpu.as_ref().is_some_and(|gpu| gpu.last_frame().shown);
        let mut state = self.window.state.borrow_mut();
        state.presented = shown;
        // Try again with the next frame.
        state.force_render |= self.gpu.is_some() && !shown;
    }

    fn gpu_backend_mut(&mut self) -> Option<&mut dyn GpuBackend> {
        self.gpu.as_mut().map(|gpu| gpu as &mut dyn GpuBackend)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
```

- [x] **Step 9: Test and lint**

```sh
cargo test -p sprite-ui --lib linux::
CARGO_TARGET_DIR=target/lint cargo clippy -p sprite-ui --all-targets -- -D warnings
```

Expected: 39 passed, no warnings.

- [x] **Step 10: Commit**

```sh
git add Cargo.toml Cargo.lock crates/sprite-ui
git commit -m "feat(sprite-ui): open windows on Wayland (#192)"
```

### Task 4: Start Sprite in the window

**Files:**
- Modify: `crates/sprite-ui/src/app.rs`, `crates/sprite-app/src/main.rs`, `crates/sprite-app/src/startup_benchmark.rs`, `docs/PRDs/12-29-2026-linux-desktop-backend.md`

**Interfaces:**
- Consumes: `WaylandPlatform::connect`, `PlatformError::NoDisplay`.
- Produces: `Application::new() -> platform::Result<Application>`.

- [x] **Step 1: Choose the platform, and report what is missing**

```diff
diff --git a/crates/sprite-app/src/main.rs b/crates/sprite-app/src/main.rs
index 600990a..098d7a4 100644
--- a/crates/sprite-app/src/main.rs
+++ b/crates/sprite-app/src/main.rs
@@ -7,7 +7,9 @@
 
 #![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
 
+use std::cell::Cell;
 use std::process::ExitCode;
+use std::rc::Rc;
 
 mod reference_fonts;
 
@@ -26,8 +28,7 @@ fn main() -> ExitCode {
             let started = std::time::Instant::now();
             let logging = sprite_app::diagnostics::init();
             tracing::info!(target: "sprite_app::startup", "window starting");
-            open_window(args, started, logging);
-            ExitCode::SUCCESS
+            open_window(args, started, logging)
         }
         Ok(Invocation::PaneControl(args)) => ExitCode::from(sprite_app::control::client::run(
             &args,
@@ -86,7 +87,7 @@ fn open_window(
     args: WindowArgs,
     started: std::time::Instant,
     mut logging: Option<sprite_app::diagnostics::Guard>,
-) {
+) -> ExitCode {
     let startup = std::time::Instant::now();
     // Read before the window exists, so a session never starts under one set of
     // settings and is then told about another.
@@ -116,7 +117,13 @@ fn open_window(
     };
     tracing::debug!(target: "sprite_app::startup", elapsed_ms = startup.elapsed().as_millis() as u64, "configuration read");
 
-    Application::new().run(move |cx: &mut App| {
+    let application = match Application::new() {
+        Ok(application) => application,
+        Err(error) => return cannot_start(&error),
+    };
+    let outcome = Rc::new(Cell::new(ExitCode::SUCCESS));
+    let result = Rc::clone(&outcome);
+    application.run(move |cx: &mut App| {
         tracing::debug!(target: "sprite_app::startup", elapsed_ms = startup.elapsed().as_millis() as u64, "platform ready");
         // On macOS the process ends inside the quit, so `run` never returns:
         // this is the last moment to say so and to write what is queued.
@@ -163,8 +170,15 @@ fn open_window(
                     window.focus(&view.focus_handle(cx));
                     view
                 },
-            )
-            .expect("open the Sprite window");
+            );
+        let window = match window {
+            Ok(window) => window,
+            Err(error) => {
+                result.set(cannot_start(&error));
+                cx.quit();
+                return;
+            }
+        };
         tracing::debug!(target: "sprite_app::startup", elapsed_ms = startup.elapsed().as_millis() as u64, "window opened");
 
         window
@@ -180,4 +194,12 @@ fn open_window(
         cx.activate(true);
         tracing::debug!(target: "sprite_app::startup", elapsed_ms = startup.elapsed().as_millis() as u64, "window activated");
     });
+    outcome.get()
+}
+
+/// Says why Sprite has no window.
+fn cannot_start(error: &dyn std::fmt::Display) -> ExitCode {
+    tracing::error!(target: "sprite_app::startup", %error, "no window");
+    eprintln!("sprite: {error}");
+    ExitCode::FAILURE
 }
diff --git a/crates/sprite-app/src/startup_benchmark.rs b/crates/sprite-app/src/startup_benchmark.rs
index fe90f49..66332ad 100644
--- a/crates/sprite-app/src/startup_benchmark.rs
+++ b/crates/sprite-app/src/startup_benchmark.rs
@@ -229,7 +229,7 @@ fn native(root: std::path::PathBuf, args: &[String]) {
         root.clone().into_os_string(),
     ];
     command.extend(args.iter().map(std::ffi::OsString::from));
-    Application::new().run(move |cx| {
+    Application::new().expect("open the display").run(move |cx| {
         let bounds = Bounds::centered(None, size(px(960.0), px(640.0)), cx);
         let window = cx.open_window(WindowOptions {
             window_bounds: Some(WindowBounds::Windowed(bounds)),
diff --git a/crates/sprite-ui/src/app.rs b/crates/sprite-ui/src/app.rs
index d96defc..73a8660 100644
--- a/crates/sprite-ui/src/app.rs
+++ b/crates/sprite-ui/src/app.rs
@@ -281,15 +281,16 @@ pub struct Application {
 
 impl Application {
     /// Creates a desktop application backed by the native platform runtime.
-    pub fn new() -> Self {
+    ///
+    /// Fails on Linux if there is no Wayland compositor to connect to.
+    pub fn new() -> crate::platform::Result<Self> {
         #[cfg(target_os = "macos")]
-        {
-            Self::with_platform(Rc::new(crate::platform::macos::MacPlatform::new()))
-        }
-        #[cfg(not(target_os = "macos"))]
-        {
-            Self::with_platform(Rc::new(HeadlessPlatform::new()))
-        }
+        let platform = crate::platform::macos::MacPlatform::new();
+        #[cfg(target_os = "linux")]
+        let platform = crate::platform::linux::WaylandPlatform::connect()?;
+        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
+        let platform = HeadlessPlatform::new();
+        Ok(Self::with_platform(Rc::new(platform)))
     }
 
     /// Creates a headless application suitable for tests and CLI tooling.
@@ -357,12 +358,6 @@ impl Application {
     }
 }
 
-impl Default for Application {
-    fn default() -> Self {
-        Self::new()
-    }
-}
-
 /// Core context trait shared by [`App`], [`Context<T>`], [`AsyncApp`], and [`AsyncWindowContext`].
 pub trait AppContext {
     /// Result wrapper (`T` for synchronous contexts, `Result<T>` for async contexts).
diff --git a/docs/PRDs/12-29-2026-linux-desktop-backend.md b/docs/PRDs/12-29-2026-linux-desktop-backend.md
index 968a754..c5fb29e 100644
--- a/docs/PRDs/12-29-2026-linux-desktop-backend.md
+++ b/docs/PRDs/12-29-2026-linux-desktop-backend.md
@@ -175,8 +175,10 @@ A configured family that is missing still produces today's notice.
 - Support fractional scaling and moving between displays with different scales.
 - Draw only when something changed. Pause frame callbacks when idle and wake on
   input, terminal output or resize.
-- Send ordinary keys to `terminal_view` through `KeyTextScope`, so typing works
-  at the end of this step.
+- Send ordinary keys to `terminal_view`, then as text if nothing used them, so
+  typing works at the end of this step. `KeyTextScope` is not needed: it tells
+  macOS's one text callback which text came from a key, and `Keyboard` already
+  reports keys and composed text separately.
 
 At the end of this step Sprite opens and can be typed in.
```

- [x] **Step 2: Start it without a display**

```sh
cargo build -p sprite-app --bin sprite
for display in "" ":0"; do
  env -u WAYLAND_DISPLAY -u DISPLAY -u SPRITE_PANE XDG_RUNTIME_DIR=/nonexistent \
    ${display:+DISPLAY=$display} target/debug/sprite; echo "exit $?"
done
```

Expected: `sprite: Sprite needs a Wayland session (…)`, then `sprite: Sprite needs Wayland, and X11 is not supported yet (…)`, each with `exit 1`.

- [x] **Step 3: Commit**

```sh
git add crates docs
git commit -m "feat: open Sprite in a Wayland window (#192)"
```

### Task 5: Try it in a hidden session

**Files:** none.

- [x] **Step 1: Build it optimized**

Run: `cargo build --release -p sprite-app --bin sprite` (about 5 minutes). An unoptimized build shows only about 1,000 lines of output a second, which looks like a freeze.

- [x] **Step 2: Run it in `sway` without a screen**

Save as `/tmp/sprite-window-check.sh` and run it with `bash` from the worktree. It uses its own runtime folder, so nothing appears on the desktop. `renderD129` is the integrated GPU; check with `cat /sys/class/drm/renderD129/device/vendor`, which prints `0x8086`.

```sh
work=$(mktemp -d); export XDG_RUNTIME_DIR=$work
unset WAYLAND_DISPLAY DISPLAY SWAYSOCK HYPRLAND_INSTANCE_SIGNATURE SPRITE_PANE
printf 'output HEADLESS-1 resolution 1280x800 scale 1\ndefault_border none\nxwayland disable\n' > "$work/sway.conf"
WLR_BACKENDS=headless WLR_RENDERER=gles2 WLR_LIBINPUT_NO_DEVICES=1 \
  WLR_RENDER_DRM_DEVICE=/dev/dri/renderD129 sway -c "$work/sway.conf" > "$work/sway.log" 2>&1 & sway=$!
sleep 2
export SWAYSOCK=$(ls "$work"/sway-ipc.*) WAYLAND_DISPLAY=wayland-1
XDG_CONFIG_HOME=$work XDG_STATE_HOME=$work target/release/sprite -e bash --norc --noprofile & sprite=$!
sleep 2; wtype -s 30000 & keyboard=$!; sleep 0.5
ticks() { awk '{print $14 + $15}' "/proc/$sprite/stat"; }

wtype 'echo Hello "World" 123'; wtype -k Return; sleep 0.6; grim "$work/1.png"
swaymsg -q output HEADLESS-1 scale 1.6; sleep 0.6; grim "$work/2.png"
sleep 1.5; before=$(ticks); sleep 5; echo "idle ticks: $(($(ticks) - before))"

wtype 'seq 1 3000000'; wtype -k Return; swaymsg -q '[app_id=sprite] floating enable'
for width in 300 420 380 500 350 460; do swaymsg -q "[app_id=sprite] resize set $width 300"; sleep 0.1; done
sleep 4; wtype 'echo after'; wtype -k Return; sleep 0.5; grim "$work/3.png"

swaymsg -q '[app_id=sprite] kill'; sleep 0.4; swaymsg -q '[app_id=sprite] kill'
wait $sprite; echo "closed: $?"
kill $keyboard $sway; echo "screenshots in $work"
```

Expected: `idle ticks: 0` or 1, `closed: 0`, and three screenshots: sharp text at scale 1 and at 1.6, and `after` on the last lines once 3 million lines have passed during the resizing.

`wtype` attaches a keyboard and removes it again, so the script keeps one attached; otherwise the first key of each call is lost.

- [x] **Step 3: Take away the GPU and the compositor**

Run `sprite` in the same session with `VK_DRIVER_FILES=/nonexistent.json`. Expected: `the window needs a Vulkan driver`, exit 1.

Then start `sleep 987 &` in Sprite and stop `sway`. Expected: Sprite says the connection ended and exits, and `pgrep -f 'sleep 987'` finds nothing.

### Task 6: Records and all checks

**Files:**
- Modify: `DEPENDENCIES.md`, `packaging/third-party-notices.py`, `THIRD-PARTY-NOTICES.md`

- [x] **Step 1: Record the dependencies and the adapted files**

```diff
diff --git a/DEPENDENCIES.md b/DEPENDENCIES.md
index f43e677..4adacef 100644
--- a/DEPENDENCIES.md
+++ b/DEPENDENCIES.md
@@ -21,10 +21,11 @@ the dependency removes from Sprite.
 
 ## Current direct dependencies
 
-Fifteen direct external runtime crates: fourteen exact version requirements and
+Eighteen direct external runtime crates: seventeen exact version requirements and
 `resvg` with a compatible `0.45.1` requirement. All resolved versions are locked
-in `Cargo.lock`. Test-only dependencies `flate2 =1.1.9` (`sprite-term`) and
-`proptest =1.10.0` (`sprite-app`) are separate from the runtime count.
+in `Cargo.lock`. Test-only dependencies `flate2 =1.1.9` (`sprite-term`),
+`proptest =1.10.0` (`sprite-app`) and `wayland-server =0.31.14` (`sprite-ui`, Linux
+only) are separate from the runtime count.
 
 ### `toml` `=0.8.23`
 
@@ -223,6 +224,43 @@ It links the system's `libxkbcommon`, which the Arch package already requires.
 **Pin and updates.** Exact pin. Updates need the `platform::linux::keyboard`
 tests.
 
+### `wayland-client` `=0.31.15` and `wayland-protocols` `=0.32.13` (Linux only)
+
+**Capability.** Talking to the Wayland compositor: windows, displays, the
+keyboard and the pointer. `wayland-protocols` adds the parts that are not in the
+core protocol, such as title bars and fractional scales.
+
+**Why not std.** The standard library has no windowing. Wayland is a binary
+protocol whose code is generated from published descriptions.
+
+**Features.** `system` in `wayland-client` uses the system's `libwayland-client`,
+because the Vulkan driver needs its handles to show a window. `client`, `staging`
+and `unstable` in `wayland-protocols` include the protocols Sprite uses.
+
+**License and source.** MIT. <https://github.com/Smithay/wayland-rs>. The Arch
+package already requires `libwayland-client`.
+
+**Pin and updates.** Exact pins. Update both together, with `wayland-server`,
+which the tests use as a small compositor. Updates need the
+`platform::linux::wayland` tests and a run in a real session.
+
+### `rustix` `=1.1.6` (Linux only)
+
+**Capability.** Waiting for the compositor, a key repeat and other threads at
+once, with `poll` and `eventfd`.
+
+**Why not std.** The standard library cannot wait for more than one file.
+`libc` can, but only through `unsafe` calls. An event loop library such as
+`calloop` would add a second scheduler beside Sprite's own.
+
+**Features.** Defaults off; `std` and `event`.
+
+**License and source.** Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT.
+<https://github.com/bytecodealliance/rustix>.
+
+**Pin and updates.** Exact pin. 1.1.7 needs a newer `libc` than `sprite-app`
+pins, so update them together.
+
 ### `png` `=0.18.1`
 
 **Capability.** Decoding PNG images transmitted through the Kitty graphics
diff --git a/packaging/third-party-notices.py b/packaging/third-party-notices.py
index 2b5c650..0a4cf01 100644
--- a/packaging/third-party-notices.py
+++ b/packaging/third-party-notices.py
@@ -105,8 +105,8 @@ def main():
 
     out.write("## Code adapted from GPUI\n\n")
     out.write(
-        "`text.rs` and `keyboard.rs` in `crates/sprite-ui/src/platform/linux/` are\n"
-        "adapted from GPUI 0.2.2,\n"
+        "`text.rs`, `keyboard.rs`, `wayland/client.rs` and `wayland/window.rs` in\n"
+        "`crates/sprite-ui/src/platform/linux/` are adapted from GPUI 0.2.2,\n"
         "copyright Zed Industries, Inc., https://github.com/zed-industries/zed,\n"
         "under Apache-2.0 only. The full text is in `LICENSE-APACHE`.\n\n"
     )
```

- [x] **Step 2: Regenerate the notices**

Run: `python3 packaging/third-party-notices.py > THIRD-PARTY-NOTICES.md`, then read `git diff THIRD-PARTY-NOTICES.md`.

Expected: 13 packages added, and three Sprite crates move from 0.10.1 to 0.10.2.

- [x] **Step 3: Run every check**

```sh
(CARGO_TARGET_DIR=target/lint cargo clippy --workspace --all-targets --locked -- -D warnings) & lint=$!
(python3 scripts/check_sprite_ui_boundary.py && python3 scripts/check_findings.py &&
  python3 scripts/check_capabilities.py --base origin/master &&
  python3 -m unittest scripts.test_ci_policy scripts.test_packaging_automation scripts.test_release_automation scripts.test_sprite_ui_boundary) & scripts=$!
wait $lint && wait $scripts && cargo fmt --all --check &&
  env -u SPRITE_PANE SPRITE_TEST_WATCHDOG_SECS=20 cargo test --workspace --locked --no-fail-fast && echo PASS
```

Expected: `PASS`, with 1,536 tests.

- [x] **Step 4: Commit**

```sh
git add DEPENDENCIES.md THIRD-PARTY-NOTICES.md packaging
git commit -m "chore: records for the Linux window (#192)"
```

## Checked while planning

The code above ran in a throwaway copy, in the tests and in a hidden `sway` session: typing, scales 1, 1.6 and 2, resizing during 3 million lines of output, closing, no display, no GPU, and a compositor that disappears. The tests found two faults that `sway` did not: a crash on displays with whole scales only, and a closed window that stayed until the program had ended.

The optimized program is 20.8 MB, used 143 MB of memory after starting and no processor time in 10 idle seconds. The comparison with v0.9.1 comes after step 5, as the PRD says.

## Not in this step

- Copying to and from other programs, file drop, opening links, cursor shapes other than the arrow, and input methods such as `fcitx5` are PRD step 5.
- **Interface text wraps inside words**, as in "Hold Super+W or pre / ss twice to quit". The shared `LineWrapper::wrap_line` counts every character as wide as an "m" and ignores spaces, on macOS too. It needs an issue of its own.
- **macOS draws letters between pixels as well**: `grid.metal` places them as the Linux shader did. Nobody has checked on a Mac whether it shows.
- Real displays, GNOME and KDE have not been tried. The owner can start the built program beside v0.9.1 without installing it.
