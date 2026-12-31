# Linux GPU Library Check Technical Spec

> **For agentic workers:** REQUIRED SUB-SKILL: Use dmi-superpowers:subagent-driven-development (recommended) or dmi-superpowers:executing-plans to implement this TSP task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Measure whether `wgpu` is light and fast enough to draw Sprite on Linux, before anything depends on it.

**Architecture:** One small program draws the same terminal-like grid through `wgpu` or through the `blade-graphics` version v0.9.1 uses, chosen at build time. A Python script runs both, and the installed Sprite v0.9.1, one at a time, and compares them with the PRD's limits. The program stays on its own branch; only the results are kept with the project.

**Tech Stack:** Rust 1.98.1, `wgpu` 31.0.1, `blade-graphics` 0.7.1, `winit` 0.30.13 (this program only), Python 3, Hyprland.

PRD: [Run Sprite on Linux with `sprite-ui`](../PRDs/12-29-2026-linux-desktop-backend.md), step 0. Decision: [ADR 0041](../adr/0041-give-linux-its-own-sprite-ui-backend.md).

## Global Constraints

- Idle CPU, steady cursor: no higher than v0.9.1, and no periodic frame callbacks.
- Resident memory: at most 20% more. GPU memory (`drm-total-system0`): no higher.
- Time to draw a busy screen: at most 10% slower. Stripped release binary: at most 10 MB larger.
- Memory and size are the cost `wgpu` adds over the equivalent `blade` program, applied to v0.9.1's figures.
- Both programs draw on the Intel GPU (PCI device `9a60`) at the same window size and scale.
- If a limit is missed, the owner sees the numbers before the plan moves to `blade`.
- The program is outside the Cargo workspace and is never merged. Do not change `crates/`, or replace the installed `/usr/bin/sprite`.
- Stop only processes this work started. The owner's Sprite windows must stay open.
- Put the pinned toolchain first: `export PATH=$HOME/.rustup/toolchains/1.98.1-x86_64-unknown-linux-gnu/bin:$PATH`, and check that `rustc -V` prints 1.98.1. On this laptop plain `cargo`, and `rustup run 1.98.1 cargo`, are Arch's newer Rust. The recorded run was built that way by mistake.

`winit` is used only because both programs need the same simple window. It says nothing about Sprite, which adapts v0.9.1's Wayland code.

What this does not measure: real fonts, images, the retained grid's partial uploads, or a complete Sprite. The PRD repeats the limits on the whole application after step 5.

## File Structure

On branch `probe/192-gpu-check`, in the worktree `.worktrees/gpu-check`:

| File | Responsibility |
| --- | --- |
| `probes/linux-gpu-check/Cargo.toml`, `Cargo.lock` | Exact versions; one feature per library |
| `probes/linux-gpu-check/src/scene.rs` | The picture: cells, atlas and sizes |
| `probes/linux-gpu-check/src/cells.wgsl` | Shader body both libraries share |
| `probes/linux-gpu-check/src/gpu_wgpu.rs` | Draws the scene with `wgpu` |
| `probes/linux-gpu-check/src/gpu_blade.rs` | Draws the scene with `blade-graphics` |
| `probes/linux-gpu-check/src/main.rs` | The window, and the `idle` and `busy` modes |
| `probes/linux-gpu-check/check.py`, `test_check.py` | Measures, and applies the limits |

On branch `docs/192-linux-backend-prd`:

| File | Responsibility |
| --- | --- |
| `docs/performance/linux-gpu-check/results.json`, `README.md` | The numbers and what they mean |
| `docs/adr/0041-give-linux-its-own-sprite-ui-backend.md` | The final GPU decision |

---

### Task 1: Draw the same grid with both libraries

**Files:**
- Create: `probes/linux-gpu-check/Cargo.toml`, `.gitignore`, `src/scene.rs`, `src/cells.wgsl`, `src/gpu_wgpu.rs`, `src/gpu_blade.rs`, `src/main.rs`
- Test: `probes/linux-gpu-check/src/scene.rs`

**Interfaces:**
- Consumes: nothing.
- Produces: a program `linux-gpu-check <pci-device-id> idle|busy`. It prints `library NAME` and `gpu NAME`, then `drew N` for each frame drawn on request. `busy` also prints `size WxH`, `median_ms X` and `p95_ms X`, then exits.
- Inside the program, both `Gpu` types provide `LIBRARY: &str`, `new(Arc<Window>, device_id: u32, max_cells: usize)`, `name() -> &str`, `resize(width: u32, height: u32)` and `draw(&[Cell])`. `draw` returns after the GPU has finished the frame.

- [ ] **Step 1: Create the branch and the package**

```sh
cd /home/hundredbillion/Projects/Sprite
git worktree add -b probe/192-gpu-check .worktrees/gpu-check docs/192-linux-backend-prd
cd .worktrees/gpu-check
mkdir -p probes/linux-gpu-check/src
cd probes/linux-gpu-check
printf 'target/\ntarget-*/\n__pycache__/\n' > .gitignore
```

`Cargo.toml`. The empty `[workspace]` keeps it out of Sprite's workspace, and the release profile matches Sprite's.

```toml
[package]
name = "linux-gpu-check"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]

[features]
use-wgpu = ["dep:wgpu", "dep:pollster"]
use-blade = ["dep:blade-graphics", "dep:blade-macros"]

[dependencies]
blade-graphics = { version = "=0.7.1", optional = true }
blade-macros = { version = "=0.3.0", optional = true }
bytemuck = { version = "=1.25.0", features = ["derive"] }
pollster = { version = "=0.4.0", optional = true }
wgpu = { version = "=31.0.1", optional = true, default-features = false, features = ["std", "vulkan", "wgsl"] }
winit = { version = "=0.30.13", default-features = false, features = ["rwh_06", "wayland", "wayland-dlopen"] }

[profile.release]
lto = "fat"
codegen-units = 1
strip = "symbols"
```

- [ ] **Step 2: Write the scene tests**

Create `src/scene.rs` with only its tests, and `src/main.rs` containing `mod scene;` and `fn main() {}`:

```rust
#[cfg(test)]
mod tests {
    use super::{ATLAS, CELL, GLYPHS, atlas, fill, grid};

    #[test]
    fn a_frame_fills_the_window_and_changes_every_cell() {
        let (mut first, mut second) = (Vec::new(), Vec::new());
        fill(&mut first, 1700, 1020, 1);
        fill(&mut second, 1700, 1020, 2);
        assert_eq!(grid(1700, 1020), [100, 30]);
        assert_eq!(first.len(), 3000);
        assert!(first.iter().zip(&second).all(|(a, b)| a != b));
    }

    #[test]
    fn every_glyph_tile_is_inside_the_atlas() {
        assert!(32 * CELL[0] <= ATLAS);
        assert!(GLYPHS / 32 * CELL[1] <= ATLAS);
        assert_eq!(atlas().len(), (ATLAS * ATLAS) as usize);
    }
}
```

- [ ] **Step 3: Run them and see them fail**

Run: `cargo test --features use-wgpu`

Expected: FAIL, unresolved imports `super::ATLAS`, `super::fill` and the rest.

- [ ] **Step 4: Write the scene**

Put this above the tests in `src/scene.rs`:

```rust
//! The same terminal-like picture for both renderers.

use bytemuck::{Pod, Zeroable};

/// Pixel size of one cell: a 14 px terminal font at scale 2.
pub const CELL: [u32; 2] = [17, 34];
/// Width and height of the glyph atlas, the size Sprite's atlas pages use.
pub const ATLAS: u32 = 1024;
/// Glyph tiles in the atlas, 32 to a row.
pub const GLYPHS: u32 = 256;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct Cell {
    pub glyph: u32,
    pub fg: u32,
    pub bg: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Globals {
    pub viewport: [f32; 2],
    pub cell: [f32; 2],
    pub cols: u32,
    pub pad: [u32; 3],
}

pub fn grid(width: u32, height: u32) -> [u32; 2] {
    [(width / CELL[0]).max(1), (height / CELL[1]).max(1)]
}

pub fn globals(width: u32, height: u32) -> Globals {
    Globals {
        viewport: [width as f32, height as f32],
        cell: [CELL[0] as f32, CELL[1] as f32],
        cols: grid(width, height)[0],
        pad: [0; 3],
    }
}

/// Every cell differs from the frame before, as in a fast scroll.
pub fn fill(cells: &mut Vec<Cell>, width: u32, height: u32, frame: u32) {
    let [cols, rows] = grid(width, height);
    cells.clear();
    cells.extend((0..cols * rows).map(|index| {
        let mixed = (index + frame).wrapping_mul(2_654_435_761);
        Cell {
            glyph: (mixed >> 8) % GLYPHS,
            fg: 0xff00_0000 | (mixed & 0x00ff_ffff) | 0x0080_8080,
            bg: 0xff00_0000 | ((mixed >> 3) & 0x003f_3f3f),
            pad: 0,
        }
    }));
}

/// One coverage byte per pixel, with a different pattern in every glyph tile.
pub fn atlas() -> Vec<u8> {
    (0..ATLAS * ATLAS)
        .map(|index| {
            let (x, y) = (index % ATLAS, index / ATLAS);
            let glyph = y / CELL[1] * 32 + x / CELL[0];
            if (x * 7 + y * 3 + glyph * 11) % 5 < 2 {
                230
            } else {
                0
            }
        })
        .collect()
}
```

- [ ] **Step 5: Write the shader**

`src/cells.wgsl`. It has no bindings, because `wgpu` needs them numbered and `blade` matches them by name. Each renderer adds its own.

```wgsl
struct Globals {
    viewport: vec2<f32>,
    cell: vec2<f32>,
    cols: u32,
    pad0: u32,
    pad1: u32,
    pad2: u32,
}

struct Cell {
    glyph: u32,
    fg: u32,
    bg: u32,
    pad: u32,
}

struct Varying {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) color: vec4<f32>,
    @location(1) texel: vec2<f32>,
}

fn corner(vertex: u32) -> vec2<f32> {
    return vec2<f32>(f32(vertex & 1u), f32(vertex >> 1u));
}

fn place(instance: u32, unit: vec2<f32>) -> vec4<f32> {
    let at = vec2<f32>(f32(instance % globals.cols), f32(instance / globals.cols));
    let pixel = (at + unit) * globals.cell;
    return vec4<f32>(pixel / globals.viewport * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
}

@vertex
fn vs_background(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> Varying {
    var out: Varying;
    out.position = place(instance, corner(vertex));
    out.color = unpack4x8unorm(b_cells[instance].bg);
    out.texel = vec2<f32>(0.0);
    return out;
}

@fragment
fn fs_background(in: Varying) -> @location(0) vec4<f32> {
    return in.color;
}

@vertex
fn vs_glyph(@builtin(vertex_index) vertex: u32, @builtin(instance_index) instance: u32) -> Varying {
    let cell = b_cells[instance];
    let unit = corner(vertex);
    let tile = vec2<f32>(f32(cell.glyph % 32u), f32(cell.glyph / 32u));
    var out: Varying;
    out.position = place(instance, unit);
    out.color = unpack4x8unorm(cell.fg);
    out.texel = (tile + unit) * globals.cell;
    return out;
}

@fragment
fn fs_glyph(in: Varying) -> @location(0) vec4<f32> {
    let coverage = textureLoad(t_atlas, vec2<i32>(in.texel), 0).r;
    return vec4<f32>(in.color.rgb * coverage, coverage);
}
```

- [ ] **Step 6: Write the `wgpu` renderer**

`src/gpu_wgpu.rs`:

```rust
//! Draws the scene with `wgpu` on Vulkan.

use std::sync::Arc;

use winit::window::Window;

use crate::scene::{ATLAS, Cell, Globals, atlas, globals};

const SHADER: &str = concat!(
    "@group(0) @binding(0) var<uniform> globals: Globals;\n",
    "@group(0) @binding(1) var<storage, read> b_cells: array<Cell>;\n",
    "@group(0) @binding(2) var t_atlas: texture_2d<f32>;\n",
    include_str!("cells.wgsl"),
);

pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    background: wgpu::RenderPipeline,
    glyphs: wgpu::RenderPipeline,
    globals: wgpu::Buffer,
    cells: wgpu::Buffer,
    bindings: wgpu::BindGroup,
    name: String,
}

impl Gpu {
    pub const LIBRARY: &'static str = "wgpu";

    pub fn new(window: Arc<Window>, device_id: u32, max_cells: usize) -> Self {
        let size = window.inner_size();
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::VULKAN;
        let instance = wgpu::Instance::new(descriptor);
        let surface = instance.create_surface(window).expect("create the surface");
        let adapter = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN))
            .into_iter()
            .find(|adapter| adapter.get_info().device == device_id)
            .expect("find the requested GPU");
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .expect("open the GPU");

        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .expect("the GPU can draw to this window");
        config.format = config.format.remove_srgb_suffix();
        config.present_mode = wgpu::PresentMode::Mailbox;
        surface.configure(&device, &config);

        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let cells = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: (max_cells * size_of::<Cell>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let extent = wgpu::Extent3d {
            width: ATLAS,
            height: ATLAS,
            depth_or_array_layers: 1,
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        queue.write_texture(
            texture.as_image_copy(),
            &atlas(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ATLAS),
                rows_per_image: None,
            },
            extent,
        );

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let entry = |binding, visibility, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty,
            count: None,
        };
        let buffer = |ty| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                entry(
                    0,
                    wgpu::ShaderStages::VERTEX,
                    buffer(wgpu::BufferBindingType::Uniform),
                ),
                entry(
                    1,
                    wgpu::ShaderStages::VERTEX,
                    buffer(wgpu::BufferBindingType::Storage { read_only: true }),
                ),
                entry(
                    2,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
            ],
        });
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: globals.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: cells.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(
                        &texture.create_view(&wgpu::TextureViewDescriptor::default()),
                    ),
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |vertex, fragment, blend| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: None,
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vertex),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fragment),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: config.format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let background = pipeline("vs_background", "fs_background", None);
        let glyphs = pipeline(
            "vs_glyph",
            "fs_glyph",
            Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        );
        let name = adapter.get_info().name;
        Self {
            device,
            queue,
            surface,
            config,
            background,
            glyphs,
            globals,
            cells,
            bindings,
            name,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
    }

    /// Draws one frame and waits for the GPU to finish it.
    pub fn draw(&mut self, cells: &[Cell]) {
        let (wgpu::CurrentSurfaceTexture::Success(frame)
        | wgpu::CurrentSurfaceTexture::Suboptimal(frame)) = self.surface.get_current_texture()
        else {
            panic!("the window has no frame to draw into");
        };
        self.queue.write_buffer(
            &self.globals,
            0,
            bytemuck::bytes_of(&globals(self.config.width, self.config.height)),
        );
        self.queue
            .write_buffer(&self.cells, 0, bytemuck::cast_slice(cells));
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_bind_group(0, &self.bindings, &[]);
            for pipeline in [&self.background, &self.glyphs] {
                pass.set_pipeline(pipeline);
                pass.draw(0..4, 0..cells.len() as u32);
            }
        }
        self.queue.submit([encoder.finish()]);
        self.queue.present(frame);
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .expect("the GPU finishes the frame");
    }
}
```

- [ ] **Step 7: Write the `blade` renderer**

`src/gpu_blade.rs`:

```rust
//! Draws the scene with the `blade-graphics` version Sprite v0.9.1 uses.

use std::sync::Arc;

use blade_graphics as gpu;
use blade_graphics::ShaderData as _;
use winit::window::Window;

use crate::scene::{ATLAS, Cell, Globals, atlas, globals};

const SHADER: &str = concat!(
    "var<uniform> globals: Globals;\n",
    "var<storage, read> b_cells: array<Cell>;\n",
    "var t_atlas: texture_2d<f32>;\n",
    include_str!("cells.wgsl"),
);

#[derive(blade_macros::ShaderData)]
struct Bindings {
    globals: Globals,
    b_cells: gpu::BufferPiece,
    t_atlas: gpu::TextureView,
}

pub struct Gpu {
    context: gpu::Context,
    surface: gpu::Surface,
    config: gpu::SurfaceConfig,
    encoder: gpu::CommandEncoder,
    background: gpu::RenderPipeline,
    glyphs: gpu::RenderPipeline,
    cells: gpu::Buffer,
    atlas: gpu::TextureView,
    name: String,
    // Dropped last: the surface must not outlive its window.
    _window: Arc<Window>,
}

impl Gpu {
    pub const LIBRARY: &'static str = "blade";

    pub fn new(window: Arc<Window>, device_id: u32, max_cells: usize) -> Self {
        let size = window.inner_size();
        // SAFETY: the context is created once and used from this thread only.
        let context = unsafe {
            gpu::Context::init(gpu::ContextDesc {
                presentation: true,
                validation: false,
                device_id,
                ..Default::default()
            })
        }
        .expect("open the requested GPU");
        let config = gpu::SurfaceConfig {
            size: extent(size.width.max(1), size.height.max(1)),
            usage: gpu::TextureUsage::TARGET,
            display_sync: gpu::DisplaySync::Recent,
            color_space: gpu::ColorSpace::Srgb,
            allow_exclusive_full_screen: false,
            transparent: false,
        };
        let surface = context
            .create_surface_configured(&*window, config)
            .expect("create the surface");
        let mut encoder = context.create_command_encoder(gpu::CommandEncoderDesc {
            name: "main",
            buffer_count: 2,
        });

        let cells = context.create_buffer(gpu::BufferDesc {
            name: "cells",
            size: (max_cells * size_of::<Cell>()) as u64,
            memory: gpu::Memory::Shared,
        });
        let pixels = atlas();
        let staging = context.create_buffer(gpu::BufferDesc {
            name: "atlas upload",
            size: pixels.len() as u64,
            memory: gpu::Memory::Upload,
        });
        // SAFETY: the buffer was created with exactly this many mapped bytes.
        unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), staging.data(), pixels.len()) };
        let texture = context.create_texture(gpu::TextureDesc {
            name: "atlas",
            format: gpu::TextureFormat::R8Unorm,
            size: extent(ATLAS, ATLAS),
            array_layer_count: 1,
            mip_level_count: 1,
            sample_count: 1,
            dimension: gpu::TextureDimension::D2,
            usage: gpu::TextureUsage::COPY | gpu::TextureUsage::RESOURCE,
            external: None,
        });
        encoder.start();
        encoder.init_texture(texture);
        encoder.transfer("atlas").copy_buffer_to_texture(
            staging.into(),
            ATLAS,
            texture.into(),
            extent(ATLAS, ATLAS),
        );
        let uploaded = context.submit(&mut encoder);
        assert!(
            context.wait_for(&uploaded, 10_000),
            "the atlas upload finishes"
        );
        context.destroy_buffer(staging);
        let atlas = context.create_texture_view(
            texture,
            gpu::TextureViewDesc {
                name: "atlas",
                format: gpu::TextureFormat::R8Unorm,
                dimension: gpu::ViewDimension::D2,
                subresources: &gpu::TextureSubresources::default(),
            },
        );

        let shader = context.create_shader(gpu::ShaderDesc { source: SHADER });
        let pipeline = |name, vertex, fragment, blend| {
            context.create_render_pipeline(gpu::RenderPipelineDesc {
                name,
                data_layouts: &[&Bindings::layout()],
                vertex: shader.at(vertex),
                vertex_fetches: &[],
                primitive: gpu::PrimitiveState {
                    topology: gpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                fragment: Some(shader.at(fragment)),
                color_targets: &[gpu::ColorTargetState {
                    format: surface.info().format,
                    blend,
                    write_mask: gpu::ColorWrites::default(),
                }],
                multisample_state: gpu::MultisampleState::default(),
            })
        };
        let background = pipeline("background", "vs_background", "fs_background", None);
        let glyphs = pipeline(
            "glyphs",
            "vs_glyph",
            "fs_glyph",
            Some(gpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        );
        let name = context.device_information().device_name.clone();
        Self {
            context,
            surface,
            config,
            encoder,
            background,
            glyphs,
            cells,
            atlas,
            name,
            _window: window,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.config.size = extent(width, height);
        self.context
            .reconfigure_surface(&mut self.surface, self.config);
    }

    /// Draws one frame and waits for the GPU to finish it.
    pub fn draw(&mut self, cells: &[Cell]) {
        let bytes: &[u8] = bytemuck::cast_slice(cells);
        // SAFETY: `main` never draws more than `max_cells`, and the previous
        // frame has finished, so nothing reads the buffer during the copy.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.cells.data(), bytes.len()) };
        self.encoder.start();
        let frame = self.surface.acquire_frame();
        self.encoder.init_texture(frame.texture());
        {
            let mut pass = self.encoder.render(
                "main",
                gpu::RenderTargetSet {
                    colors: &[gpu::RenderTarget {
                        view: frame.texture_view(),
                        init_op: gpu::InitOp::Clear(gpu::TextureColor::OpaqueBlack),
                        finish_op: gpu::FinishOp::Store,
                    }],
                    depth_stencil: None,
                },
            );
            for pipeline in [&self.background, &self.glyphs] {
                let mut encoder = pass.with(pipeline);
                encoder.bind(
                    0,
                    &Bindings {
                        globals: globals(self.config.size.width, self.config.size.height),
                        b_cells: self.cells.into(),
                        t_atlas: self.atlas,
                    },
                );
                encoder.draw(0, 4, 0, cells.len() as u32);
            }
        }
        self.encoder.present(frame);
        let finished = self.context.submit(&mut self.encoder);
        assert!(
            self.context.wait_for(&finished, 10_000),
            "the GPU finishes the frame"
        );
    }
}

fn extent(width: u32, height: u32) -> gpu::Extent {
    gpu::Extent {
        width,
        height,
        depth: 1,
    }
}
```

- [ ] **Step 8: Write the window**

Replace `src/main.rs`:

```rust
//! Compares GPU libraries for Sprite's Linux renderer (issue #192). Not shipped.
//!
//! `linux-gpu-check <pci-device-id> idle` draws one frame, then waits.
//! `linux-gpu-check <pci-device-id> busy` times 600 frames, then exits.

mod scene;

#[cfg(all(feature = "use-blade", not(feature = "use-wgpu")))]
mod gpu_blade;
#[cfg(all(feature = "use-wgpu", not(feature = "use-blade")))]
mod gpu_wgpu;
#[cfg(all(feature = "use-blade", not(feature = "use-wgpu")))]
use gpu_blade::Gpu;
#[cfg(all(feature = "use-wgpu", not(feature = "use-blade")))]
use gpu_wgpu::Gpu;
#[cfg(any(
    all(feature = "use-wgpu", feature = "use-blade"),
    not(any(feature = "use-wgpu", feature = "use-blade"))
))]
compile_error!("choose exactly one of `use-wgpu` and `use-blade`");

use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

const WARM_UP: u32 = 60;
const FRAMES: u32 = 600;
/// Enough cells for a 3840x2400 window.
const MAX_CELLS: usize = 226 * 71;

struct Check {
    device_id: u32,
    busy: bool,
    started: Instant,
    window: Option<(Arc<Window>, Gpu)>,
    cells: Vec<scene::Cell>,
    frame: u32,
}

impl Check {
    fn draw(&mut self) {
        let Some((window, gpu)) = &mut self.window else {
            return;
        };
        let size = window.inner_size();
        scene::fill(&mut self.cells, size.width, size.height, self.frame);
        gpu.draw(&self.cells);
        self.frame += 1;
    }

    fn time_frames(&mut self) {
        for _ in 0..WARM_UP {
            self.draw();
        }
        let mut times: Vec<f64> = (0..FRAMES)
            .map(|_| {
                let start = Instant::now();
                self.draw();
                start.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        times.sort_by(f64::total_cmp);
        println!("median_ms {:.4}", times[times.len() / 2]);
        println!("p95_ms {:.4}", times[times.len() * 95 / 100]);
    }
}

impl ApplicationHandler for Check {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attributes = Window::default_attributes().with_title("linux-gpu-check");
        let window = Arc::new(event_loop.create_window(attributes).expect("open a window"));
        let gpu = Gpu::new(Arc::clone(&window), self.device_id, MAX_CELLS);
        println!("library {}", Gpu::LIBRARY);
        println!("gpu {}", gpu.name());
        window.request_redraw();
        self.window = Some((window, gpu));
        if self.busy {
            // Let the compositor settle on a final window size first.
            event_loop.set_control_flow(ControlFlow::WaitUntil(
                self.started + Duration::from_secs(3),
            ));
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) if size.width > 0 && size.height > 0 => {
                if let Some((window, gpu)) = &mut self.window {
                    gpu.resize(size.width, size.height);
                    window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                self.draw();
                println!("drew {}", self.frame);
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.busy && self.started.elapsed() >= Duration::from_secs(3) {
            if let Some((window, _)) = &self.window {
                let size = window.inner_size();
                println!("size {}x{}", size.width, size.height);
            }
            self.time_frames();
            event_loop.exit();
        }
    }
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [device_id, mode] = arguments.as_slice() else {
        panic!("usage: linux-gpu-check <pci-device-id in hex> idle|busy");
    };
    let mut check = Check {
        device_id: u32::from_str_radix(device_id.trim_start_matches("0x"), 16)
            .expect("the PCI device id is hexadecimal"),
        busy: mode == "busy",
        started: Instant::now(),
        window: None,
        cells: Vec::with_capacity(MAX_CELLS),
        frame: 0,
    };
    let event_loop = EventLoop::new().expect("connect to the desktop");
    event_loop.set_control_flow(ControlFlow::Wait);
    event_loop.run_app(&mut check).expect("run the window");
}
```

- [ ] **Step 9: Test and lint both, side by side**

```sh
check() {
  export CARGO_TARGET_DIR="target-$1"
  cargo clippy --features "use-$1" -- -D warnings &&
    cargo test --features "use-$1"
}
(check wgpu) & a=$!; (check blade) & b=$!
wait $a && wait $b && cargo fmt --check && echo PASS
```

Expected: `2 passed` twice, no warnings, then `PASS`.

- [ ] **Step 10: Build the release programs**

```sh
build() { CARGO_TARGET_DIR="target-$1" cargo build --release --features "use-$1"; }
(build wgpu) & a=$!; (build blade) & b=$!
wait $a && wait $b && ls -l target-wgpu/release/linux-gpu-check target-blade/release/linux-gpu-check
```

Expected: two stripped programs.

- [ ] **Step 11: Look at both windows**

This opens a window on the owner's desktop for a few seconds, twice. Tell them first.

```sh
for library in wgpu blade; do
  target-$library/release/linux-gpu-check 9a60 idle > /tmp/gpu-check-$library.log 2>&1 &
  pid=$!
  sleep 3
  area=$(hyprctl clients -j | jq -r ".[] | select(.pid == $pid) | \"\(.at[0]),\(.at[1]) \(.size[0])x\(.size[1])\"")
  grim -g "$area" /tmp/gpu-check-$library.png
  kill $pid; wait $pid 2>/dev/null
  cat /tmp/gpu-check-$library.log
done
```

Expected: both logs name `Intel(R) UHD Graphics`, and both pictures show the same grid of colored cells with a patterned glyph in each. If they differ, fix the renderer before measuring: different pictures cannot be compared.

- [ ] **Step 12: Commit**

```sh
git add .gitignore Cargo.toml Cargo.lock src
git commit -m "test: draw one grid with wgpu and blade (#192)"
```

---

### Task 2: Measure and apply the limits

**Files:**
- Create: `probes/linux-gpu-check/check.py`
- Test: `probes/linux-gpu-check/test_check.py`

**Interfaces:**
- Consumes: Task 1's program and its printed lines.
- Produces: `python3 check.py WGPU_BINARY BLADE_BINARY PCI_DEVICE_ID OUTPUT_JSON`. The JSON has `wgpu`, `blade`, `sprite` and `limits`; each entry in `limits` has `value`, `limit` and `ok`.

- [ ] **Step 1: Write the tests for the limits**

`test_check.py`:

```python
import unittest

import check


def results(**wgpu_idle):
    idle = {"ticks": 0, "frames": 0, "rss_kib": 50_000, "gpu_kib": 1_000}
    return {
        "wgpu": {"bytes": 9_000_000, "idle": idle | wgpu_idle, "busy": [{"median_ms": 2.1}]},
        "blade": {"bytes": 4_000_000, "idle": idle, "busy": [{"median_ms": 2.0}]},
        "sprite": {"bytes": 25_000_000, "idle": idle | {"rss_kib": 100_000}},
    }


class Limits(unittest.TestCase):
    def missed(self, measured):
        return [name for name, row in check.evaluate(measured).items() if not row["ok"]]

    def test_small_costs_pass(self):
        self.assertEqual(self.missed(results()), [])

    def test_memory_is_a_share_of_sprite_not_of_the_test_program(self):
        self.assertEqual(self.missed(results(rss_kib=70_000)), [])
        self.assertEqual(self.missed(results(rss_kib=70_001)), ["added memory, % of v0.9.1"])

    def test_idle_work_and_gpu_memory_have_no_allowance(self):
        measured = results(ticks=1, frames=1, gpu_kib=1_001)
        self.assertEqual(
            self.missed(measured),
            ["idle CPU ticks above blade", "idle frames drawn", "added GPU memory, KiB"],
        )

    def test_slow_drawing_and_large_programs_miss(self):
        measured = results()
        measured["wgpu"]["busy"] = [{"median_ms": 2.3}]
        measured["wgpu"]["bytes"] = 14_000_001
        self.assertEqual(
            self.missed(measured), ["draw time above blade, %", "added program size, MB"]
        )


if __name__ == "__main__":
    unittest.main()
```

- [ ] **Step 2: Run them and see them fail**

Run: `python3 -m unittest test_check`

Expected: FAIL with `ModuleNotFoundError: No module named 'check'`.

- [ ] **Step 3: Write the script**

`check.py`. The idle reading stays at 15 seconds because CPU time is counted in 10 ms steps; a shorter one could miss real work. Runs are not done in parallel, because they would slow each other and change the window size.

```python
"""Measure the wgpu and blade test programs beside Sprite v0.9.1 (issue #192).

    python3 check.py WGPU_BINARY BLADE_BINARY PCI_DEVICE_ID OUTPUT_JSON

Runs one window at a time, for about a minute and a half. Leave the laptop
alone until it finishes. It stops only the programs it started.
"""

import json
import os
import pathlib
import statistics
import subprocess
import sys
import tempfile
import time

SPRITE = "/usr/bin/sprite"
IDLE_SECONDS = 15
BUSY_RUNS = 3
MB = 1_000_000


def sample(pid):
    root = pathlib.Path(f"/proc/{pid}")
    stat = (root / "stat").read_text().rsplit(") ", 1)[1].split()
    status = (root / "status").read_text().splitlines()
    clients = {}
    for path in (root / "fdinfo").iterdir():
        try:
            lines = path.read_text().splitlines()
        except OSError:
            continue
        fields = dict(line.split(":", 1) for line in lines if ":" in line)
        if "drm-client-id" in fields and "drm-total-system0" in fields:
            clients[fields["drm-client-id"]] = int(fields["drm-total-system0"].split()[0])
    return {
        "ticks": int(stat[11]) + int(stat[12]),
        "rss_kib": int(next(x for x in status if x.startswith("VmRSS:")).split()[1]),
        "gpu_kib": sum(clients.values()),
    }


def window_size(pid):
    clients = json.loads(subprocess.check_output(["hyprctl", "clients", "-j"]))
    return next((c["size"] for c in clients if c["pid"] == pid), None)


def idle(command, log_path):
    """Start a program, let it settle, and watch it do nothing."""
    with log_path.open("wb") as log:
        process = subprocess.Popen(command, stdout=log, stderr=log)
        try:
            time.sleep(4)
            if process.poll() is not None:
                raise RuntimeError(f"{command[0]} exited early:\n{log_path.read_text()}")
            before, drawn = sample(process.pid), log_path.read_text().count("drew ")
            time.sleep(IDLE_SECONDS)
            after = sample(process.pid)
            return {
                "ticks": after["ticks"] - before["ticks"],
                "frames": log_path.read_text().count("drew ") - drawn,
                "rss_kib": after["rss_kib"],
                "gpu_kib": after["gpu_kib"],
                "window": window_size(process.pid),
                "log": log_path.read_text().splitlines()[:3],
            }
        finally:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def busy(binary, device):
    text = subprocess.run(
        [binary, device, "busy"], check=True, capture_output=True, text=True, timeout=60
    ).stdout
    values = dict(line.split(" ", 1) for line in text.splitlines())
    return {
        "median_ms": float(values["median_ms"]),
        "p95_ms": float(values["p95_ms"]),
        "size": values["size"],
        "gpu": values["gpu"],
    }


def evaluate(results):
    """Apply the PRD limits. Memory is what wgpu adds, as a share of Sprite's."""
    wgpu, blade, sprite = (results[name] for name in ("wgpu", "blade", "sprite"))
    draw = [statistics.median(r["median_ms"] for r in x["busy"]) for x in (wgpu, blade)]
    added = wgpu["idle"]["rss_kib"] - blade["idle"]["rss_kib"]
    rows = {
        "idle CPU ticks above blade": (wgpu["idle"]["ticks"] - blade["idle"]["ticks"], 0),
        "idle frames drawn": (wgpu["idle"]["frames"], 0),
        "added memory, % of v0.9.1": (100 * added / sprite["idle"]["rss_kib"], 20),
        "added GPU memory, KiB": (wgpu["idle"]["gpu_kib"] - blade["idle"]["gpu_kib"], 0),
        "draw time above blade, %": (100 * (draw[0] / draw[1] - 1), 10),
        "added program size, MB": ((wgpu["bytes"] - blade["bytes"]) / MB, 10),
    }
    return {
        name: {"value": round(value, 3), "limit": limit, "ok": value <= limit}
        for name, (value, limit) in rows.items()
    }


def main():
    wgpu, blade, device, output = sys.argv[1:]
    binaries = {"wgpu": os.path.abspath(wgpu), "blade": os.path.abspath(blade)}
    with tempfile.TemporaryDirectory(prefix="linux-gpu-check-") as folder:
        folder = pathlib.Path(folder)
        config = folder / "config.toml"
        config.write_text(
            '[cursor]\nblink = false\n[shell]\nprogram = "/usr/bin/sleep"\nargs = ["600"]\n'
        )
        results = {
            name: {
                "bytes": os.path.getsize(path),
                "idle": idle([path, device, "idle"], folder / f"{name}.log"),
                "busy": [],
            }
            for name, path in binaries.items()
        }
        results["sprite"] = {
            "bytes": os.path.getsize(SPRITE),
            "idle": idle([SPRITE, "--config", str(config)], folder / "sprite.log"),
        }
    for _ in range(BUSY_RUNS):
        for name, path in binaries.items():
            results[name]["busy"].append(busy(path, device))

    sizes = {str(results[name]["idle"]["window"]) for name in results}
    sizes_drawn = {run["size"] for name in binaries for run in results[name]["busy"]}
    if len(sizes) != 1 or len(sizes_drawn) != 1:
        raise SystemExit(f"window sizes differ, run again: {sizes} {sizes_drawn}")
    results["limits"] = evaluate(results)
    pathlib.Path(output).write_text(json.dumps(results, indent=2) + "\n")
    for name, row in results["limits"].items():
        print(f"{'ok  ' if row['ok'] else 'MISS'} {name}: {row['value']} (limit {row['limit']})")


if __name__ == "__main__":
    main()
```

- [ ] **Step 4: Run the tests**

Run: `python3 -m unittest test_check`

Expected: `Ran 4 tests`, `OK`.

- [ ] **Step 5: Commit**

```sh
git add check.py test_check.py
git commit -m "test: compare wgpu and blade with the PRD limits (#192)"
```

---

### Task 3: Run the check and record the decision

**Files:**
- Create: `docs/performance/linux-gpu-check/results.json`, `docs/performance/linux-gpu-check/README.md`
- Modify: `docs/adr/0041-give-linux-its-own-sprite-ui-backend.md`

**Interfaces:**
- Consumes: Task 1's release programs and Task 2's `check.py`.
- Produces: the GPU library that PRD step 2 builds on.

- [ ] **Step 1: Prepare the laptop**

Ask the owner to plug in the laptop, switch to an empty workspace and leave it alone for about two minutes. Confirm the baseline: `pacman -Q sprite` prints `sprite 0.9.1-1`.

- [ ] **Step 2: Measure**

From `.worktrees/gpu-check/probes/linux-gpu-check`:

```sh
results=/home/hundredbillion/Projects/Sprite/.worktrees/linux-192/docs/performance/linux-gpu-check
mkdir -p "$results"
python3 check.py target-wgpu/release/linux-gpu-check target-blade/release/linux-gpu-check 9a60 "$results/results.json"
```

Expected: six lines, each starting `ok` or `MISS`. If it says the window sizes differ, run it again on an empty workspace. In `results.json`, confirm that both `gpu` values name the Intel GPU and all `gpu_kib` values are above zero; a zero means the counter was not found, not that no memory was used.

- [ ] **Step 3: Repeat once**

Run the same command with `"$results/repeat.json"`. If any limit changes between `ok` and `MISS`, the result is not settled: tell the owner which one and show both numbers.

- [ ] **Step 4: Write the results page**

From `.worktrees/linux-192`:

```sh
python3 - <<'PY'
import json, pathlib
folder = pathlib.Path("docs/performance/linux-gpu-check")
runs = [json.loads((folder / name).read_text()) for name in ("results.json", "repeat.json")]
rows = "\n".join(
    f"| {name} | {row['limit']} | {row['value']} | {runs[1]['limits'][name]['value']} |"
    for name, row in runs[0]["limits"].items()
)
(folder / "README.md").write_text(f"""# Linux GPU library check

Step 0 of [the Linux backend PRD](../../PRDs/12-29-2026-linux-desktop-backend.md),
issue #192. `wgpu` 31.0.1 is compared with the `blade-graphics` 0.7.1 that
Sprite v0.9.1 uses, drawing the same grid on {runs[0]['wgpu']['busy'][0]['gpu']}
at {runs[0]['wgpu']['busy'][0]['size']} pixels.

| Measure | Limit | First run | Second run |
| --- | ---: | ---: | ---: |
{rows}

Memory is what `wgpu` adds over `blade`, as a share of an idle v0.9.1. The test
program has no real fonts, images or partial grid uploads, so the PRD's limits
are checked again on the complete application.

The program is on the branch `probe/192-gpu-check`, in `probes/linux-gpu-check`.
""")
PY
```

- [ ] **Step 5: Show the owner and get the decision**

Show both runs in plain words. If every limit is met, recommend `wgpu`. If any is missed, say by how much and ask whether to accept it, try to reduce it, or use `blade`. Do not choose for them.

- [ ] **Step 6: Record it**

In ADR 0041, replace the sentence starting "The GPU choice is provisional" with the library chosen, the date and a link to `../performance/linux-gpu-check/README.md`. If `blade` was chosen, change the `wgpu` bullet, and the GPU row in the PRD's decision table, to match.

- [ ] **Step 7: Commit**

```sh
git add docs/performance/linux-gpu-check docs/adr/0041-give-linux-its-own-sprite-ui-backend.md docs/PRDs/12-29-2026-linux-desktop-backend.md
git commit -m "docs: record the Linux GPU library check (#192)"
```

Keep the `probe/192-gpu-check` branch, so the numbers can be reproduced. Nothing is pushed unless the owner asks.
