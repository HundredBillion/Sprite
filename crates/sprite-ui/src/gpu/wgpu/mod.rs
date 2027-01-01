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
#[path = "../pixel_tests.rs"]
#[allow(clippy::duplicate_mod, reason = "each renderer runs the same tests")]
mod pixel_tests;
#[cfg(test)]
mod tests;

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytemuck::Pod;
use rustc_hash::FxHashMap;

use self::device::{Device, Target};
use self::instances::{
    FrameUniforms, Glyph, GridUniforms, PathVertex, Quad, Shadow, Sprite, Underline,
};
use self::pipelines::{Layouts, Pipelines};
use crate::geometry::{Bounds, DevicePixels, Point, ScaledPixels, Size};
use crate::gpu::atlas::{ATLAS_BYTE_CAP, DEFAULT_ATLAS_PAGE_SIZE};
use crate::gpu::shading::rect;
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
    /// The width and height of a page.
    side: u32,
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
    fn new(device: &wgpu::Device, kind: AtlasTextureKind, side: u32) -> Self {
        Self {
            kind,
            side: side.clamp(16, device.limits().max_texture_dimension_2d),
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
        let side = self.side as usize;
        (ATLAS_BYTE_CAP / (side * side * Self::channels(self.kind))) as u32
    }

    /// Makes room for `pages` pages, keeping the glyphs already there.
    fn grow(&mut self, device: &Device, pages: u32) {
        let side = self.side;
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
    fn new(
        device: Device,
        format: wgpu::TextureFormat,
        completed_frame: u64,
        atlas_page_size: u32,
    ) -> Self {
        let raw = &device.device;
        let layouts = Layouts::new(raw);
        let sampler = raw.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let frame_uniforms = new_buffer(raw, "frame", 0, wgpu::BufferUsages::UNIFORM);
        let instances = || InstanceBuffer::new(raw, &layouts.instances, &frame_uniforms);
        let mono_atlas = Atlas::new(raw, AtlasTextureKind::Monochrome, atlas_page_size);
        let color_atlas = Atlas::new(raw, AtlasTextureKind::Polychrome, atlas_page_size);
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
        Ok(Self::with_target(
            instance,
            device,
            target,
            scale_factor,
            DEFAULT_ATLAS_PAGE_SIZE,
            VramBudget::default(),
        ))
    }

    /// Draws into `window`. `atlas_page_size` must match the window's glyph
    /// atlases, whose positions this draws from.
    pub fn new_for_window(
        window: Arc<dyn wgpu::DisplayAndWindowHandle>,
        viewport: Size<DevicePixels>,
        scale_factor: f32,
        atlas_page_size: Option<u32>,
        vram_budget_bytes: Option<usize>,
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
        Ok(Self::with_target(
            instance,
            device,
            target,
            scale_factor,
            atlas_page_size.unwrap_or(DEFAULT_ATLAS_PAGE_SIZE),
            vram_budget_bytes.map_or_else(VramBudget::default, VramBudget::new),
        ))
    }

    fn with_target(
        instance: wgpu::Instance,
        device: Device,
        target: Target,
        scale_factor: f32,
        atlas_page_size: u32,
        vram_budget: VramBudget,
    ) -> Self {
        Self {
            gpu: Gpu::new(device, target.format(), 0, atlas_page_size),
            instance,
            target,
            scene: Scene::default(),
            scale_factor,
            frame_index: 0,
            vram_budget,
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
        let max = self.gpu.mono_atlas.side;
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
        self.gpu = Gpu::new(
            device,
            self.target.format(),
            self.frame_index,
            self.gpu.mono_atlas.side,
        );
        true
    }
}
