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
