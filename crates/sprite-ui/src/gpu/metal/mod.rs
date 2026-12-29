//! Raw `objc2-metal` GPU backend implementing [`GpuBackend`] with triple-buffered
//! `MTLStorageModeShared` ring buffers, staging-ring `MTLBlitCommandEncoder` uploads,
//! `BGRA8Unorm_sRGB` render targets, and native precompiled `.metallib` shaders.

use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use block2::RcBlock;
use dispatch2::{DispatchData, DispatchRetained, DispatchSemaphore, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_core_foundation::CGSize;
use objc2_foundation::ns_string;
use objc2_metal::{
    MTLBlendFactor, MTLBlendOperation, MTLBlitCommandEncoder, MTLBuffer, MTLClearColor,
    MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice,
    MTLLibrary, MTLLoadAction, MTLOrigin, MTLPixelFormat, MTLRenderCommandEncoder,
    MTLRenderPassDescriptor, MTLRenderPipelineDescriptor, MTLRenderPipelineState,
    MTLResourceOptions, MTLScissorRect, MTLSize, MTLStorageMode, MTLStoreAction, MTLTexture,
    MTLTextureDescriptor, MTLTextureType, MTLTextureUsage, MTLViewport,
};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};
use rustc_hash::FxHashMap;

use crate::geometry::{
    BackgroundTag, BorderStyle, Bounds, ColorSpace, DevicePixels, Point, ScaledPixels, Size,
};
use crate::gpu::atlas::{AtlasSet, PendingAtlasUpload};
use crate::gpu::{
    AtlasTextureKind, DEFAULT_VRAM_BUDGET_BYTES, FrameToken, GlyphPrimitive, GpuBackend, GpuError,
    GridCellInstance, GridDecorationInstance, MAX_TEXTURE_DIMENSION, PathPrimitive, PathVertex,
    QuadPrimitive, RetirementRing, ShadowPrimitive, SpritePrimitive, TextureLayer,
    TexturePlacementRef, UnderlinePrimitive, VramBudget,
};
use crate::id::{GridId, TextureId};
use crate::retained::{
    OverflowGlyph, TextureDirtyRect, alloc_texture_id, free_texture_id, is_grid_live,
    is_mutable_texture_live, snapshot_mutable_texture_if_stale, take_retired_mutable_textures,
    total_live_mutable_texture_bytes,
};

/// Maximum frames simultaneously in-flight on the GPU command queue.
pub const MAX_FRAMES_IN_FLIGHT: usize = 3;

const SHADERS_METALLIB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/shaders.metallib"));
const RING_ALIGN: usize = 256;
const DEFAULT_RING_CAPACITY: usize = 64 * 1024;
const DEFAULT_STAGING_CAPACITY: usize = 256 * 1024;

// Sprite v0.9.1 macOS text gamma = 1.8 ratios and enhanced contrast defaults.
const NORM13: f32 = (65536.0_f64 / (255.0 * 255.0) * 4.0) as f32;
const NORM24: f32 = (256.0_f64 / 255.0 * 4.0) as f32;
const DEFAULT_GAMMA_RATIOS: [f32; 4] = [
    (0.1469 / 4.0) * NORM13,
    (-0.8911 / 4.0) * NORM24,
    (1.4644 / 4.0) * NORM13,
    (-0.3234 / 4.0) * NORM24,
];
const DEFAULT_GRAYSCALE_ENHANCED_CONTRAST: f32 = 1.0;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MetalFrameUniforms {
    viewport_width: f32,
    viewport_height: f32,
    mono_atlas_pages: u32,
    poly_atlas_pages: u32,
    mono_atlas_width: f32,
    mono_atlas_height: f32,
    poly_atlas_width: f32,
    poly_atlas_height: f32,
    grayscale_enhanced_contrast: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
    gamma_ratios: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MetalQuadInstance {
    bounds: [f32; 4],
    clip: [f32; 4],
    corner_radii: [f32; 4],
    border_widths: [f32; 4],
    background_tag: u32,
    color_space: u32,
    border_style: u32,
    gradient_angle: f32,
    solid_hsla: [f32; 4],
    stop0_hsla: [f32; 4],
    stop1_hsla: [f32; 4],
    stop0_pct: f32,
    stop1_pct: f32,
    border_hsla: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MetalUnderlineInstance {
    bounds: [f32; 4],
    clip: [f32; 4],
    color_hsla: [f32; 4],
    thickness: f32,
    wavy: u32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MetalShadowInstance {
    bounds: [f32; 4],
    clip: [f32; 4],
    corner_radii: [f32; 4],
    color_hsla: [f32; 4],
    blur_radius: f32,
    _pad: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MetalGlyphInstance {
    bounds: [f32; 4],
    clip: [f32; 4],
    tile_rect: [f32; 4],
    color_hsla: [f32; 4],
    atlas_page: u32,
    polychrome: u32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MetalSpriteInstance {
    bounds: [f32; 4],
    clip: [f32; 4],
    source_uv: [f32; 4],
    corner_radii: [f32; 4],
    opacity: f32,
    grayscale: u32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MetalPathUniforms {
    viewport_width: f32,
    viewport_height: f32,
    vertex_count: u32,
    _pad: u32,
    clip: [f32; 4],
    color_hsla: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MetalGridUniforms {
    origin_x: f32,
    origin_y: f32,
    cell_width: f32,
    cell_height: f32,
    viewport_width: f32,
    viewport_height: f32,
    clip: [f32; 4],
    rows: u32,
    cols: u32,
    cell_count: u32,
    mono_atlas_pages: u32,
    poly_atlas_pages: u32,
    mono_atlas_width: f32,
    mono_atlas_height: f32,
    poly_atlas_width: f32,
    poly_atlas_height: f32,
    overflow_count: u32,
    decoration_count: u32,
    grayscale_enhanced_contrast: f32,
    gamma_ratios: [f32; 4],
}

enum RetiredGpuResource {
    Buffer(Retained<ProtocolObject<dyn MTLBuffer>>),
    Texture(Retained<ProtocolObject<dyn MTLTexture>>),
    OwnedTexture {
        id: TextureId,
        texture: Retained<ProtocolObject<dyn MTLTexture>>,
        byte_len: usize,
    },
}

enum RenderTarget {
    Offscreen {
        texture: Retained<ProtocolObject<dyn MTLTexture>>,
        width: u32,
        height: u32,
    },
    Layer(Retained<CAMetalLayer>),
}

struct GpuTextureRecord {
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
    width: u32,
    height: u32,
    byte_len: usize,
    synced_generation: u64,
    owned_by_backend: bool,
    retired: bool,
}

struct AtlasGpuArray {
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
    pixel_format: MTLPixelFormat,
    page_size: u32,
    page_count: u32,
}

struct FrameSlot {
    geometry_buffer: Retained<ProtocolObject<dyn MTLBuffer>>,
    geometry_capacity: usize,
    geometry_cursor: usize,
    staging_buffer: Retained<ProtocolObject<dyn MTLBuffer>>,
    staging_capacity: usize,
    staging_cursor: usize,
}

struct PendingBlitUpload {
    staging_offset: usize,
    bytes_per_row: usize,
    width: u32,
    height: u32,
    dst_x: u32,
    dst_y: u32,
    dst_slice: u32,
    dst_texture: Retained<ProtocolObject<dyn MTLTexture>>,
}

struct PendingBufferBlit {
    staging_offset: usize,
    dst_buffer: Retained<ProtocolObject<dyn MTLBuffer>>,
    dst_offset: usize,
    size: usize,
}

struct PersistentAuxBuffer<T> {
    buffer: Retained<ProtocolObject<dyn MTLBuffer>>,
    capacity_bytes: usize,
    len: usize,
    confirmed_arc: Option<Arc<[T]>>,
}

struct PersistentGridBuffer {
    buffer: Retained<ProtocolObject<dyn MTLBuffer>>,
    capacity_cells: usize,
    cell_count: usize,
    cols: usize,
    confirmed_slot_generations: Arc<[u64]>,
    row_slots_buf: Option<PersistentAuxBuffer<u32>>,
    overflow_buf: Option<PersistentAuxBuffer<OverflowGlyph>>,
    decorations_buf: Option<PersistentAuxBuffer<GridDecorationInstance>>,
}

impl PersistentGridBuffer {
    fn retire_into(
        self,
        frame_token: FrameToken,
        retirement_ring: &mut RetirementRing<RetiredGpuResource>,
    ) {
        retirement_ring.retire(frame_token, RetiredGpuResource::Buffer(self.buffer));
        if let Some(aux) = self.row_slots_buf {
            retirement_ring.retire(frame_token, RetiredGpuResource::Buffer(aux.buffer));
        }
        if let Some(aux) = self.overflow_buf {
            retirement_ring.retire(frame_token, RetiredGpuResource::Buffer(aux.buffer));
        }
        if let Some(aux) = self.decorations_buf {
            retirement_ring.retire(frame_token, RetiredGpuResource::Buffer(aux.buffer));
        }
    }
}

enum PendingAuxCommit {
    RowSlots(GridId, Arc<[u32]>),
    Overflow(GridId, Arc<[OverflowGlyph]>),
    Decorations(GridId, Arc<[GridDecorationInstance]>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ScissorKey {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

impl ScissorKey {
    const fn to_mtl(self) -> MTLScissorRect {
        MTLScissorRect {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }
}

struct FrameUniformBinding {
    buffer: Retained<ProtocolObject<dyn MTLBuffer>>,
    offset: usize,
}

enum ActiveBatch {
    None,
    Quads {
        scissor: ScissorKey,
        instances: Vec<MetalQuadInstance>,
    },
    Underlines {
        scissor: ScissorKey,
        instances: Vec<MetalUnderlineInstance>,
    },
    Glyphs {
        scissor: ScissorKey,
        instances: Vec<MetalGlyphInstance>,
    },
    Sprites {
        scissor: ScissorKey,
        texture: TextureId,
        gpu_tex: Retained<ProtocolObject<dyn MTLTexture>>,
        instances: Vec<MetalSpriteInstance>,
    },
}

struct PendingTextureUpload {
    bytes_per_row: usize,
    width: u32,
    height: u32,
    dst_x: u32,
    dst_y: u32,
    dst_texture: Retained<ProtocolObject<dyn MTLTexture>>,
    pixels: Vec<u8>,
}

struct SemaphoreGuard {
    semaphore: DispatchRetained<DispatchSemaphore>,
    armed: bool,
}

impl SemaphoreGuard {
    fn acquire(semaphore: DispatchRetained<DispatchSemaphore>) -> Self {
        let _wait_status = semaphore.wait(DispatchTime::FOREVER);
        Self {
            semaphore,
            armed: true,
        }
    }

    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for SemaphoreGuard {
    fn drop(&mut self) {
        if self.armed {
            let _sig = self.semaphore.signal();
        }
    }
}

struct DirtyCellRun {
    dst_cell_offset: usize,
    cells: Vec<GridCellInstance>,
}

enum QueuedGridCells {
    Transient(Arc<[GridCellInstance]>),
    PersistentFull {
        grid_id: GridId,
        cols: usize,
        cells: Arc<[GridCellInstance]>,
        slot_generations: Arc<[u64]>,
    },
    PersistentDelta {
        grid_id: GridId,
        cell_count: usize,
        runs: Vec<DirtyCellRun>,
        slot_generations: Arc<[u64]>,
    },
    PersistentUnchanged {
        grid_id: GridId,
        cell_count: usize,
    },
}

impl QueuedGridCells {
    fn cell_count(&self) -> usize {
        match self {
            Self::Transient(cells) => cells.len(),
            Self::PersistentFull { cells, .. } => cells.len(),
            Self::PersistentDelta { cell_count, .. }
            | Self::PersistentUnchanged { cell_count, .. } => *cell_count,
        }
    }
}

struct QueuedGrid {
    grid_id: GridId,
    bounds: Bounds<ScaledPixels>,
    clip: Bounds<ScaledPixels>,
    cell_size: Size<ScaledPixels>,
    row_slots: Arc<[u32]>,
    cells: QueuedGridCells,
    overflow_glyphs: Arc<[OverflowGlyph]>,
    decorations: Arc<[GridDecorationInstance]>,
    placements: Vec<TexturePlacementRef>,
}

enum QueuedDraw {
    Quad(QuadPrimitive),
    Shadow(ShadowPrimitive),
    Underline(UnderlinePrimitive),
    Glyph(GlyphPrimitive),
    Sprite(SpritePrimitive),
    Path(PathPrimitive),
    Grid(QueuedGrid),
}

struct Pipelines {
    quad: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    shadow: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    underline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    glyph: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    sprite: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    path: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    grid_bg: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    grid_fg: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    grid_overflow: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    grid_decoration: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
}

/// Raw `objc2-metal` renderer implementing [`GpuBackend`].
pub struct MetalGpu {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pipelines: Pipelines,
    target: RenderTarget,
    viewport: Size<DevicePixels>,
    scale_factor: f32,
    max_texture_dim: u32,
    frame_slots: [FrameSlot; MAX_FRAMES_IN_FLIGHT],
    semaphore: DispatchRetained<DispatchSemaphore>,
    completed_frame: Arc<AtomicU64>,
    last_command_buffer: Option<Retained<ProtocolObject<dyn MTLCommandBuffer>>>,
    frame_index: u64,
    atlases: AtlasSet,
    mono_array: AtlasGpuArray,
    poly_array: AtlasGpuArray,
    textures: FxHashMap<TextureId, GpuTextureRecord>,
    grid_buffers: FxHashMap<GridId, PersistentGridBuffer>,
    vram_budget: VramBudget,
    retirement_ring: RetirementRing<RetiredGpuResource>,
    queued_draws: Vec<QueuedDraw>,
    pending_texture_uploads: Vec<PendingTextureUpload>,
    pending_blits: Vec<PendingBlitUpload>,
    pending_buffer_blits: Vec<PendingBufferBlit>,
    pending_atlas_uploads: Vec<PendingAtlasUpload>,
    last_frame_grid_upload_bytes: usize,
    last_frame_grid_buffer_allocs: usize,
    last_frame_grid_aux_upload_bytes: usize,
    last_frame_grid_aux_buffer_allocs: usize,
    last_frame_texture_upload_bytes: usize,
    last_frame_draw_calls: usize,
    #[cfg(test)]
    skip_next_drawable: bool,
}

const fn align_up(value: usize, align: usize) -> usize {
    (value + (align - 1)) & !(align - 1)
}

fn bounds_to_array(b: Bounds<ScaledPixels>) -> [f32; 4] {
    [b.origin.x.0, b.origin.y.0, b.size.width.0, b.size.height.0]
}

fn is_valid_nonempty_bounds(b: Bounds<ScaledPixels>) -> bool {
    b.origin.x.0.is_finite()
        && b.origin.y.0.is_finite()
        && b.size.width.0.is_finite()
        && b.size.height.0.is_finite()
        && b.size.width.0 > 0.0
        && b.size.height.0 > 0.0
}

fn sanitize_scale(s: f32) -> f32 {
    if s.is_finite() { s.max(1.0) } else { 1.0 }
}

fn clamp_uv_component(v: f32) -> f32 {
    if !v.is_finite() || v <= 0.0 {
        0.0
    } else {
        v.min(1.0)
    }
}

fn sanitize_uv_axis(raw_origin: f32, raw_size: f32) -> (f32, f32) {
    if !raw_origin.is_finite() || !raw_size.is_finite() || raw_size <= 0.0 {
        return (0.0, 0.0);
    }
    let u0 = clamp_uv_component(raw_origin);
    let u1 = clamp_uv_component(raw_origin + raw_size).max(u0);
    (u0, u1 - u0)
}

fn clamp_scissor_key(
    clip: Bounds<ScaledPixels>,
    target_w: u32,
    target_h: u32,
) -> Option<ScissorKey> {
    if target_w == 0 || target_h == 0 {
        return None;
    }
    let x0 = clip.origin.x.0;
    let y0 = clip.origin.y.0;
    let x1 = x0 + clip.size.width.0;
    let y1 = y0 + clip.size.height.0;
    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return None;
    }
    let tw = target_w as f32;
    let th = target_h as f32;
    let left = x0.max(0.0).min(tw).floor() as u32;
    let top = y0.max(0.0).min(th).floor() as u32;
    let right = x1.max(0.0).min(tw).ceil() as u32;
    let bottom = y1.max(0.0).min(th).ceil() as u32;
    if right <= left || bottom <= top {
        return None;
    }
    Some(ScissorKey {
        x: left as usize,
        y: top as usize,
        width: (right - left) as usize,
        height: (bottom - top) as usize,
    })
}

fn clamp_scissor_rect(
    clip: Bounds<ScaledPixels>,
    target_w: u32,
    target_h: u32,
) -> Option<MTLScissorRect> {
    clamp_scissor_key(clip, target_w, target_h).map(ScissorKey::to_mtl)
}

fn build_pipeline(
    device: &ProtocolObject<dyn MTLDevice>,
    library: &ProtocolObject<dyn MTLLibrary>,
    vertex_name: &objc2_foundation::NSString,
    fragment_name: &objc2_foundation::NSString,
) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, GpuError> {
    let vert = library
        .newFunctionWithName(vertex_name)
        .ok_or_else(|| GpuError::Backend(format!("missing Metal vertex function {vertex_name}")))?;
    let frag = library.newFunctionWithName(fragment_name).ok_or_else(|| {
        GpuError::Backend(format!("missing Metal fragment function {fragment_name}"))
    })?;

    let desc = MTLRenderPipelineDescriptor::new();
    desc.setVertexFunction(Some(&vert));
    desc.setFragmentFunction(Some(&frag));

    let color_attachments = desc.colorAttachments();
    // SAFETY: Index 0 is always present on `MTLRenderPipelineColorAttachmentDescriptorArray`.
    let attachment0 = unsafe { color_attachments.objectAtIndexedSubscript(0) };
    attachment0.setPixelFormat(MTLPixelFormat::BGRA8Unorm_sRGB);
    attachment0.setBlendingEnabled(true);
    attachment0.setSourceRGBBlendFactor(MTLBlendFactor::One);
    attachment0.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
    attachment0.setRgbBlendOperation(MTLBlendOperation::Add);
    attachment0.setSourceAlphaBlendFactor(MTLBlendFactor::One);
    attachment0.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
    attachment0.setAlphaBlendOperation(MTLBlendOperation::Add);

    device
        .newRenderPipelineStateWithDescriptor_error(&desc)
        .map_err(|err| GpuError::Backend(format!("pipeline creation failed: {err}")))
}

fn create_shared_buffer(
    device: &ProtocolObject<dyn MTLDevice>,
    bytes: usize,
) -> Result<Retained<ProtocolObject<dyn MTLBuffer>>, GpuError> {
    let len = bytes.max(RING_ALIGN);
    let options = MTLResourceOptions::StorageModeShared;
    device
        .newBufferWithLength_options(len, options)
        .ok_or_else(|| GpuError::Backend(format!("failed to allocate shared MTLBuffer ({len} B)")))
}

fn create_private_buffer(
    device: &ProtocolObject<dyn MTLDevice>,
    bytes: usize,
) -> Result<Retained<ProtocolObject<dyn MTLBuffer>>, GpuError> {
    let len = bytes.max(RING_ALIGN);
    let options = MTLResourceOptions::StorageModePrivate;
    device
        .newBufferWithLength_options(len, options)
        .ok_or_else(|| GpuError::Backend(format!("failed to allocate private MTLBuffer ({len} B)")))
}

fn create_offscreen_texture(
    device: &ProtocolObject<dyn MTLDevice>,
    width: u32,
    height: u32,
) -> Result<Retained<ProtocolObject<dyn MTLTexture>>, GpuError> {
    let w = width.max(1) as usize;
    let h = height.max(1) as usize;
    // SAFETY: `w >= 1` and `h >= 1` are valid 2D render target dimensions.
    let desc = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            MTLPixelFormat::BGRA8Unorm_sRGB,
            w,
            h,
            false,
        )
    };
    desc.setStorageMode(MTLStorageMode::Private);
    desc.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
    device
        .newTextureWithDescriptor(&desc)
        .ok_or_else(|| GpuError::Backend("failed to create offscreen Metal render target".into()))
}

fn create_private_rgba_texture(
    device: &ProtocolObject<dyn MTLDevice>,
    width: u32,
    height: u32,
) -> Result<Retained<ProtocolObject<dyn MTLTexture>>, GpuError> {
    // SAFETY: callers validate `1 <= width, height <= MAX_TEXTURE_DIMENSION`.
    let desc = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            MTLPixelFormat::RGBA8Unorm_sRGB,
            width as usize,
            height as usize,
            false,
        )
    };
    desc.setStorageMode(MTLStorageMode::Private);
    desc.setUsage(MTLTextureUsage::ShaderRead);
    device
        .newTextureWithDescriptor(&desc)
        .ok_or_else(|| GpuError::Backend("failed to create private RGBA8Unorm_sRGB texture".into()))
}

fn create_atlas_array_texture(
    device: &ProtocolObject<dyn MTLDevice>,
    pixel_format: MTLPixelFormat,
    page_size: u32,
    pages: u32,
) -> Result<Retained<ProtocolObject<dyn MTLTexture>>, GpuError> {
    let dim = page_size.max(16) as usize;
    let len = pages.max(1) as usize;
    // SAFETY: `dim >= 16` and `len >= 1` are valid 2D-array texture dimensions.
    let desc = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            pixel_format,
            dim,
            dim,
            false,
        )
    };
    desc.setTextureType(MTLTextureType::Type2DArray);
    // SAFETY: `len >= 1` is a valid non-zero array length.
    unsafe {
        desc.setArrayLength(len);
    }
    desc.setStorageMode(MTLStorageMode::Private);
    desc.setUsage(MTLTextureUsage::ShaderRead);
    device
        .newTextureWithDescriptor(&desc)
        .ok_or_else(|| GpuError::Backend("failed to create atlas 2D array texture".into()))
}

fn write_to_shared_buffer(
    buffer: &ProtocolObject<dyn MTLBuffer>,
    cursor: &mut usize,
    bytes: &[u8],
) -> Option<usize> {
    let offset = align_up(*cursor, RING_ALIGN);
    let end = offset.checked_add(bytes.len())?;
    if end > buffer.length() {
        return None;
    }
    if !bytes.is_empty() {
        let base_ptr = buffer.contents().as_ptr().cast::<u8>();
        // SAFETY: `offset + bytes.len() <= buffer.length()` and buffer is `StorageModeShared`.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), base_ptr.add(offset), bytes.len());
        }
    }
    *cursor = end;
    Some(offset)
}

impl MetalGpu {
    /// Creates a headless offscreen [`MetalGpu`] targeting a `BGRA8Unorm_sRGB` `MTLTexture`.
    pub fn new_offscreen(width: u32, height: u32, scale_factor: f32) -> Result<Self, GpuError> {
        Self::new_offscreen_with_limits(width, height, scale_factor, None, None)
    }

    /// Creates a headless offscreen [`MetalGpu`] with optional atlas page size and VRAM budget limits.
    pub fn new_offscreen_with_limits(
        width: u32,
        height: u32,
        scale_factor: f32,
        atlas_page_size: Option<u32>,
        vram_budget_bytes: Option<usize>,
    ) -> Result<Self, GpuError> {
        let w = width.clamp(1, MAX_TEXTURE_DIMENSION);
        let h = height.clamp(1, MAX_TEXTURE_DIMENSION);
        let device = MTLCreateSystemDefaultDevice()
            .ok_or_else(|| GpuError::Backend("no Metal GPU device available".into()))?;
        let target_tex = create_offscreen_texture(&device, w, h)?;
        Self::with_device_and_target_with_limits(
            device,
            RenderTarget::Offscreen {
                texture: target_tex,
                width: w,
                height: h,
            },
            Size::new(DevicePixels(w as i32), DevicePixels(h as i32)),
            scale_factor,
            atlas_page_size,
            vram_budget_bytes,
        )
    }

    /// Creates a [`MetalGpu`] presenting directly into a `CAMetalLayer` (`BGRA8Unorm_sRGB`).
    pub fn new_for_layer(
        layer: Retained<CAMetalLayer>,
        viewport: Size<DevicePixels>,
        scale_factor: f32,
    ) -> Result<Self, GpuError> {
        Self::new_for_layer_with_limits(layer, viewport, scale_factor, None, None)
    }

    /// Creates a [`MetalGpu`] presenting directly into a `CAMetalLayer` with optional
    /// atlas page size and VRAM budget limits.
    pub fn new_for_layer_with_limits(
        layer: Retained<CAMetalLayer>,
        viewport: Size<DevicePixels>,
        scale_factor: f32,
        atlas_page_size: Option<u32>,
        vram_budget_bytes: Option<usize>,
    ) -> Result<Self, GpuError> {
        let scale = sanitize_scale(scale_factor);
        let device = MTLCreateSystemDefaultDevice()
            .ok_or_else(|| GpuError::Backend("no Metal GPU device available".into()))?;
        layer.setDevice(Some(&device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm_sRGB);
        layer.setFramebufferOnly(true);
        layer.setMaximumDrawableCount(MAX_FRAMES_IN_FLIGHT);
        layer.setDisplaySyncEnabled(true);
        layer.setContentsScale(f64::from(scale));
        layer.setDrawableSize(CGSize::new(
            f64::from(viewport.width.0.max(1)),
            f64::from(viewport.height.0.max(1)),
        ));
        Self::with_device_and_target_with_limits(
            device,
            RenderTarget::Layer(layer),
            viewport,
            scale,
            atlas_page_size,
            vram_budget_bytes,
        )
    }

    fn with_device_and_target_with_limits(
        device: Retained<ProtocolObject<dyn MTLDevice>>,
        target: RenderTarget,
        viewport: Size<DevicePixels>,
        scale_factor: f32,
        atlas_page_size: Option<u32>,
        vram_budget_bytes: Option<usize>,
    ) -> Result<Self, GpuError> {
        let queue = device
            .newCommandQueue()
            .ok_or_else(|| GpuError::Backend("failed to create Metal command queue".into()))?;

        let lib_data = DispatchData::from_static_bytes(SHADERS_METALLIB);
        let library = device
            .newLibraryWithData_error(&lib_data)
            .map_err(|err| GpuError::Backend(format!("failed to load shaders.metallib: {err}")))?;

        let pipelines = Pipelines {
            quad: build_pipeline(
                &device,
                &library,
                ns_string!("quad_vertex"),
                ns_string!("quad_fragment"),
            )?,
            shadow: build_pipeline(
                &device,
                &library,
                ns_string!("shadow_vertex"),
                ns_string!("shadow_fragment"),
            )?,
            underline: build_pipeline(
                &device,
                &library,
                ns_string!("underline_vertex"),
                ns_string!("underline_fragment"),
            )?,
            glyph: build_pipeline(
                &device,
                &library,
                ns_string!("glyph_vertex"),
                ns_string!("glyph_fragment"),
            )?,
            sprite: build_pipeline(
                &device,
                &library,
                ns_string!("sprite_vertex"),
                ns_string!("sprite_fragment"),
            )?,
            path: build_pipeline(
                &device,
                &library,
                ns_string!("path_vertex"),
                ns_string!("path_fragment"),
            )?,
            grid_bg: build_pipeline(
                &device,
                &library,
                ns_string!("grid_bg_vertex"),
                ns_string!("grid_bg_fragment"),
            )?,
            grid_fg: build_pipeline(
                &device,
                &library,
                ns_string!("grid_fg_vertex"),
                ns_string!("grid_fg_fragment"),
            )?,
            grid_overflow: build_pipeline(
                &device,
                &library,
                ns_string!("grid_overflow_vertex"),
                ns_string!("grid_fg_fragment"),
            )?,
            grid_decoration: build_pipeline(
                &device,
                &library,
                ns_string!("grid_decoration_vertex"),
                ns_string!("grid_decoration_fragment"),
            )?,
        };

        let slot0 = FrameSlot {
            geometry_buffer: create_shared_buffer(&device, DEFAULT_RING_CAPACITY)?,
            geometry_capacity: DEFAULT_RING_CAPACITY,
            geometry_cursor: 0,
            staging_buffer: create_shared_buffer(&device, DEFAULT_STAGING_CAPACITY)?,
            staging_capacity: DEFAULT_STAGING_CAPACITY,
            staging_cursor: 0,
        };
        let slot1 = FrameSlot {
            geometry_buffer: create_shared_buffer(&device, DEFAULT_RING_CAPACITY)?,
            geometry_capacity: DEFAULT_RING_CAPACITY,
            geometry_cursor: 0,
            staging_buffer: create_shared_buffer(&device, DEFAULT_STAGING_CAPACITY)?,
            staging_capacity: DEFAULT_STAGING_CAPACITY,
            staging_cursor: 0,
        };
        let slot2 = FrameSlot {
            geometry_buffer: create_shared_buffer(&device, DEFAULT_RING_CAPACITY)?,
            geometry_capacity: DEFAULT_RING_CAPACITY,
            geometry_cursor: 0,
            staging_buffer: create_shared_buffer(&device, DEFAULT_STAGING_CAPACITY)?,
            staging_capacity: DEFAULT_STAGING_CAPACITY,
            staging_cursor: 0,
        };

        let completed_frame = Arc::new(AtomicU64::new(0));
        let page_size = atlas_page_size
            .unwrap_or(crate::gpu::atlas::DEFAULT_ATLAS_PAGE_SIZE)
            .max(16);
        let vram_limit = vram_budget_bytes.unwrap_or(DEFAULT_VRAM_BUDGET_BYTES);
        let mut atlases =
            AtlasSet::with_page_size_and_cap(page_size, crate::gpu::atlas::ATLAS_BYTE_CAP);
        atlases
            .monochrome
            .inner_mut()
            .set_completed_frame_source(Arc::clone(&completed_frame));
        atlases
            .polychrome
            .inner_mut()
            .set_completed_frame_source(Arc::clone(&completed_frame));
        let mono_page_sz = atlases.monochrome.inner().page_size();
        let poly_page_sz = atlases.polychrome.inner().page_size();
        let mono_tex =
            create_atlas_array_texture(&device, MTLPixelFormat::R8Unorm, mono_page_sz, 1)?;
        let poly_tex =
            create_atlas_array_texture(&device, MTLPixelFormat::RGBA8Unorm_sRGB, poly_page_sz, 1)?;

        Ok(Self {
            device,
            queue,
            pipelines,
            target,
            viewport,
            scale_factor: sanitize_scale(scale_factor),
            max_texture_dim: MAX_TEXTURE_DIMENSION,
            frame_slots: [slot0, slot1, slot2],
            semaphore: DispatchSemaphore::new(MAX_FRAMES_IN_FLIGHT as isize),
            completed_frame,
            last_command_buffer: None,
            frame_index: 0,
            atlases,
            mono_array: AtlasGpuArray {
                texture: mono_tex,
                pixel_format: MTLPixelFormat::R8Unorm,
                page_size: mono_page_sz,
                page_count: 1,
            },
            poly_array: AtlasGpuArray {
                texture: poly_tex,
                pixel_format: MTLPixelFormat::RGBA8Unorm_sRGB,
                page_size: poly_page_sz,
                page_count: 1,
            },
            textures: FxHashMap::default(),
            grid_buffers: FxHashMap::default(),
            vram_budget: VramBudget::new(vram_limit),
            retirement_ring: RetirementRing::new(),
            queued_draws: Vec::new(),
            pending_texture_uploads: Vec::new(),
            pending_blits: Vec::new(),
            pending_buffer_blits: Vec::new(),
            pending_atlas_uploads: Vec::new(),
            last_frame_grid_upload_bytes: 0,
            last_frame_grid_buffer_allocs: 0,
            last_frame_grid_aux_upload_bytes: 0,
            last_frame_grid_aux_buffer_allocs: 0,
            last_frame_texture_upload_bytes: 0,
            last_frame_draw_calls: 0,
            #[cfg(test)]
            skip_next_drawable: false,
        })
    }

    /// Returns the number of GPU frames completed so far.
    pub fn completed_frame(&self) -> u64 {
        self.completed_frame.load(Ordering::Acquire)
    }

    /// Returns the total submitted GPU frame count.
    pub const fn frame_index(&self) -> u64 {
        self.frame_index
    }

    /// Returns the number of grid cell bytes uploaded during the last submitted frame.
    pub const fn last_frame_grid_upload_bytes(&self) -> usize {
        self.last_frame_grid_upload_bytes
    }

    /// Returns the number of persistent grid cell buffers allocated during the last submitted frame.
    pub const fn last_frame_grid_buffer_allocs(&self) -> usize {
        self.last_frame_grid_buffer_allocs
    }

    /// Returns the number of persistent grid auxiliary bytes (`row_slots`, `overflow_glyphs`,
    /// `decorations`) uploaded during the last submitted frame.
    pub const fn last_frame_grid_aux_upload_bytes(&self) -> usize {
        self.last_frame_grid_aux_upload_bytes
    }

    /// Returns the number of persistent grid auxiliary buffers allocated during the last submitted frame.
    pub const fn last_frame_grid_aux_buffer_allocs(&self) -> usize {
        self.last_frame_grid_aux_buffer_allocs
    }

    /// Returns a reference to this backend's [`VramBudget`].
    pub const fn vram_budget(&self) -> &VramBudget {
        &self.vram_budget
    }

    /// Returns the number of texture bytes uploaded during the last submitted frame.
    pub const fn last_frame_texture_upload_bytes(&self) -> usize {
        self.last_frame_texture_upload_bytes
    }

    /// Returns the number of Metal `drawPrimitives` calls encoded during the last submitted frame.
    pub const fn last_frame_draw_calls(&self) -> usize {
        self.last_frame_draw_calls
    }

    /// Returns the typestate [`FrameToken`] for the current GPU frame sequence.
    pub const fn current_frame_token(&self) -> FrameToken {
        FrameToken(self.frame_index)
    }

    /// Returns the number of retired resources waiting on GPU completion.
    pub fn pending_retirement_count(&self) -> usize {
        self.retirement_ring.pending_count()
    }

    /// Returns a mutable reference to the GPU-backed [`AtlasSet`].
    pub fn atlases_mut(&mut self) -> &mut AtlasSet {
        &mut self.atlases
    }

    /// Returns an immutable reference to the GPU-backed [`AtlasSet`].
    pub const fn atlases(&self) -> &AtlasSet {
        &self.atlases
    }

    /// Returns the offscreen render target pixel dimensions if running headlessly.
    pub const fn offscreen_size(&self) -> Option<(u32, u32)> {
        match &self.target {
            RenderTarget::Offscreen { width, height, .. } => Some((*width, *height)),
            RenderTarget::Layer(_) => None,
        }
    }

    /// Resizes the offscreen render target or `CAMetalLayer` drawable size.
    pub fn resize_target(
        &mut self,
        width: u32,
        height: u32,
        scale_factor: f32,
    ) -> Result<(), GpuError> {
        let w = width.clamp(1, self.max_texture_dim);
        let h = height.clamp(1, self.max_texture_dim);
        self.viewport = Size::new(DevicePixels(w as i32), DevicePixels(h as i32));
        let new_scale = sanitize_scale(scale_factor);
        if new_scale.to_bits() != self.scale_factor.to_bits() {
            let (font_size, _) = self.atlases.cell_cache.font_size_and_scale();
            self.atlases
                .cell_cache
                .set_font_size_and_scale(font_size, new_scale);
        }
        self.scale_factor = new_scale;
        let frame_token = self.current_frame_token();
        match &mut self.target {
            RenderTarget::Offscreen {
                texture,
                width: cur_w,
                height: cur_h,
            } => {
                if *cur_w != w || *cur_h != h {
                    let new_tex = create_offscreen_texture(&self.device, w, h)?;
                    let old_tex = std::mem::replace(texture, new_tex);
                    self.retirement_ring
                        .retire(frame_token, RetiredGpuResource::Texture(old_tex));
                    *cur_w = w;
                    *cur_h = h;
                }
            }
            RenderTarget::Layer(layer) => {
                layer.setContentsScale(f64::from(self.scale_factor));
                layer.setDrawableSize(CGSize::new(f64::from(w), f64::from(h)));
            }
        }
        Ok(())
    }

    /// Reads back the offscreen `BGRA8Unorm_sRGB` render target pixels (for headless verification).
    #[cfg(any(test, feature = "test-support"))]
    pub fn readback_offscreen_bgra(&mut self) -> Result<Vec<u8>, GpuError> {
        self.wait_idle();
        let (tex, w, h) = match &self.target {
            RenderTarget::Offscreen {
                texture,
                width,
                height,
            } => (texture.clone(), *width, *height),
            RenderTarget::Layer(_) => {
                return Err(GpuError::Backend(
                    "readback_offscreen_bgra requires an offscreen Metal target".into(),
                ));
            }
        };
        let bytes_per_row = (w as usize) * 4;
        let total_bytes = bytes_per_row * (h as usize);
        let readback_buf = create_shared_buffer(&self.device, total_bytes)?;
        let Some(cmd) = self.queue.commandBuffer() else {
            return Err(GpuError::Backend(
                "failed to create readback command buffer".into(),
            ));
        };
        let Some(blit) = cmd.blitCommandEncoder() else {
            return Err(GpuError::Backend(
                "failed to create readback blit encoder".into(),
            ));
        };
        // SAFETY: `readback_buf` has `total_bytes >= bytes_per_row * h` and `tex` is `w x h`.
        unsafe {
            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage(
                &tex,
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
                MTLSize {
                    width: w as usize,
                    height: h as usize,
                    depth: 1,
                },
                &readback_buf,
                0,
                bytes_per_row,
                total_bytes,
            );
        }
        blit.endEncoding();
        cmd.commit();
        cmd.waitUntilCompleted();

        let mut out = vec![0_u8; total_bytes];
        let src_ptr = readback_buf.contents().as_ptr().cast::<u8>();
        // SAFETY: `cmd.waitUntilCompleted()` completed and `readback_buf` length >= `total_bytes`.
        unsafe {
            std::ptr::copy_nonoverlapping(src_ptr, out.as_mut_ptr(), total_bytes);
        }
        Ok(out)
    }

    /// Waits for any in-flight GPU command buffers to finish and reclaims all pending retirements.
    pub fn wait_idle(&mut self) {
        if let Some(cmd) = self.last_command_buffer.take() {
            cmd.waitUntilCompleted();
        }
        for _ in 0..MAX_FRAMES_IN_FLIGHT {
            let _wait_status = self.semaphore.wait(DispatchTime::FOREVER);
        }
        for _ in 0..MAX_FRAMES_IN_FLIGHT {
            let _sig_status = self.semaphore.signal();
        }
        let completed = self.frame_index;
        self.completed_frame.store(completed, Ordering::Release);
        let vram_budget = &self.vram_budget;
        let _reclaimed = self.retirement_ring.reclaim(completed, |item| match item {
            RetiredGpuResource::Buffer(b) => drop(b),
            RetiredGpuResource::Texture(t) => drop(t),
            RetiredGpuResource::OwnedTexture {
                id,
                texture,
                byte_len,
            } => {
                drop(texture);
                vram_budget.release(byte_len);
                free_texture_id(id);
            }
        });
        let _atlas_reclaimed = self.atlases.reclaim_retired(completed);
    }

    fn alloc_geometry(
        device: &ProtocolObject<dyn MTLDevice>,
        slot: &mut FrameSlot,
        retirement: &mut RetirementRing<RetiredGpuResource>,
        frame_token: FrameToken,
        bytes: &[u8],
    ) -> Result<(Retained<ProtocolObject<dyn MTLBuffer>>, usize), GpuError> {
        if let Some(offset) =
            write_to_shared_buffer(&slot.geometry_buffer, &mut slot.geometry_cursor, bytes)
        {
            return Ok((slot.geometry_buffer.clone(), offset));
        }

        let needed = align_up(slot.geometry_cursor, RING_ALIGN).saturating_add(bytes.len());
        let new_cap = (slot.geometry_capacity.saturating_mul(2))
            .max(needed)
            .max(RING_ALIGN);
        let new_buf = create_shared_buffer(device, new_cap)?;
        if slot.geometry_cursor > 0 {
            let copy_len = slot.geometry_cursor.min(slot.geometry_buffer.length());
            let src = slot.geometry_buffer.contents().as_ptr().cast::<u8>();
            let dst = new_buf.contents().as_ptr().cast::<u8>();
            // SAFETY: `copy_len <= old.length()` and `copy_len <= new_cap`.
            unsafe {
                std::ptr::copy_nonoverlapping(src, dst, copy_len);
            }
        }
        let old_buf = std::mem::replace(&mut slot.geometry_buffer, new_buf);
        slot.geometry_capacity = new_cap;
        retirement.retire(frame_token, RetiredGpuResource::Buffer(old_buf));

        let offset =
            write_to_shared_buffer(&slot.geometry_buffer, &mut slot.geometry_cursor, bytes)
                .ok_or_else(|| {
                    GpuError::Backend("geometry ring buffer growth insufficient".into())
                })?;
        Ok((slot.geometry_buffer.clone(), offset))
    }

    fn alloc_staging(
        device: &ProtocolObject<dyn MTLDevice>,
        slot: &mut FrameSlot,
        retirement: &mut RetirementRing<RetiredGpuResource>,
        frame_token: FrameToken,
        bytes: &[u8],
    ) -> Result<usize, GpuError> {
        if let Some(offset) =
            write_to_shared_buffer(&slot.staging_buffer, &mut slot.staging_cursor, bytes)
        {
            return Ok(offset);
        }

        let needed = align_up(slot.staging_cursor, RING_ALIGN).saturating_add(bytes.len());
        let new_cap = (slot.staging_capacity.saturating_mul(2))
            .max(needed)
            .max(RING_ALIGN);
        let new_buf = create_shared_buffer(device, new_cap)?;
        if slot.staging_cursor > 0 {
            let copy_len = slot.staging_cursor.min(slot.staging_buffer.length());
            let src = slot.staging_buffer.contents().as_ptr().cast::<u8>();
            let dst = new_buf.contents().as_ptr().cast::<u8>();
            // SAFETY: `copy_len <= old.length()` and `copy_len <= new_cap`.
            unsafe {
                std::ptr::copy_nonoverlapping(src, dst, copy_len);
            }
        }
        let old_buf = std::mem::replace(&mut slot.staging_buffer, new_buf);
        slot.staging_capacity = new_cap;
        retirement.retire(frame_token, RetiredGpuResource::Buffer(old_buf));

        write_to_shared_buffer(&slot.staging_buffer, &mut slot.staging_cursor, bytes)
            .ok_or_else(|| GpuError::Backend("staging ring buffer growth insufficient".into()))
    }

    #[allow(clippy::too_many_arguments)]
    fn alloc_staging_rect(
        device: &ProtocolObject<dyn MTLDevice>,
        slot: &mut FrameSlot,
        retirement: &mut RetirementRing<RetiredGpuResource>,
        frame_token: FrameToken,
        src_pixels: &[u8],
        src_stride: usize,
        rect: TextureDirtyRect,
    ) -> Result<usize, GpuError> {
        let row_bytes = (rect.width as usize) * 4;
        let total_bytes = row_bytes.saturating_mul(rect.height as usize);
        let offset = align_up(slot.staging_cursor, RING_ALIGN);
        let Some(end) = offset.checked_add(total_bytes) else {
            return Err(GpuError::Backend("staging rect size overflow".into()));
        };
        if end > slot.staging_buffer.length() {
            let new_cap = (slot.staging_capacity.saturating_mul(2))
                .max(end)
                .max(RING_ALIGN);
            let new_buf = create_shared_buffer(device, new_cap)?;
            if slot.staging_cursor > 0 {
                let copy_len = slot.staging_cursor.min(slot.staging_buffer.length());
                let src = slot.staging_buffer.contents().as_ptr().cast::<u8>();
                let dst = new_buf.contents().as_ptr().cast::<u8>();
                // SAFETY: `copy_len <= old.length()` and `copy_len <= new_cap`.
                unsafe {
                    std::ptr::copy_nonoverlapping(src, dst, copy_len);
                }
            }
            let old_buf = std::mem::replace(&mut slot.staging_buffer, new_buf);
            slot.staging_capacity = new_cap;
            retirement.retire(frame_token, RetiredGpuResource::Buffer(old_buf));
        }

        if total_bytes > 0 {
            let x_byte_off = (rect.x as usize) * 4;
            let dst_base = slot.staging_buffer.contents().as_ptr().cast::<u8>();
            for row in 0..(rect.height as usize) {
                let src_start = (rect.y as usize + row) * src_stride + x_byte_off;
                let dst_start = offset + row * row_bytes;
                let Some(src_row) = src_pixels.get(src_start..src_start + row_bytes) else {
                    return Err(GpuError::OutOfBoundsRegion);
                };
                // SAFETY: `dst_start + row_bytes <= end <= slot.staging_buffer.length()` and buffer is `StorageModeShared`.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        src_row.as_ptr(),
                        dst_base.add(dst_start),
                        row_bytes,
                    );
                }
            }
        }
        slot.staging_cursor = end;
        Ok(offset)
    }

    fn sync_mutable_texture(&mut self, id: TextureId, slot_idx: usize) -> Result<(), GpuError> {
        if !id.is_valid() {
            return Ok(());
        }
        if self
            .textures
            .get(&id)
            .is_some_and(|rec| rec.owned_by_backend)
        {
            return Ok(());
        }
        let synced_gen = self
            .textures
            .get(&id)
            .map_or(0, |rec| rec.synced_generation);
        let Some(snap) = snapshot_mutable_texture_if_stale(id, synced_gen) else {
            return Ok(());
        };
        if snap.width == 0
            || snap.height == 0
            || snap.width > self.max_texture_dim
            || snap.height > self.max_texture_dim
        {
            return Ok(());
        }

        let needs_new = match self.textures.get(&id) {
            Some(rec) => rec.width != snap.width || rec.height != snap.height,
            None => true,
        };
        let retire_token = self.current_frame_token();
        let dst_texture = if needs_new {
            let new_tex = create_private_rgba_texture(&self.device, snap.width, snap.height)?;
            if let Some(old_rec) = self.textures.insert(
                id,
                GpuTextureRecord {
                    texture: new_tex.clone(),
                    width: snap.width,
                    height: snap.height,
                    byte_len: snap.byte_len,
                    synced_generation: 0,
                    owned_by_backend: false,
                    retired: false,
                },
            ) {
                if old_rec.owned_by_backend {
                    self.retirement_ring.retire(
                        retire_token,
                        RetiredGpuResource::OwnedTexture {
                            id,
                            texture: old_rec.texture,
                            byte_len: old_rec.byte_len,
                        },
                    );
                } else {
                    self.retirement_ring
                        .retire(retire_token, RetiredGpuResource::Texture(old_rec.texture));
                }
            }
            new_tex
        } else if let Some(rec) = self.textures.get(&id) {
            rec.texture.clone()
        } else {
            return Ok(());
        };

        if needs_new || snap.dirty_rects.is_none() {
            let staging_offset = Self::alloc_staging(
                &self.device,
                &mut self.frame_slots[slot_idx],
                &mut self.retirement_ring,
                retire_token,
                &snap.pixels,
            )?;
            self.last_frame_texture_upload_bytes = self
                .last_frame_texture_upload_bytes
                .saturating_add(snap.pixels.len());
            self.pending_blits.push(PendingBlitUpload {
                staging_offset,
                bytes_per_row: (snap.width as usize) * 4,
                width: snap.width,
                height: snap.height,
                dst_x: 0,
                dst_y: 0,
                dst_slice: 0,
                dst_texture,
            });
        } else if let Some(rects) = &snap.dirty_rects {
            let src_stride = (snap.width as usize) * 4;
            for &rect in rects {
                if rect.width == 0
                    || rect.height == 0
                    || rect.x.saturating_add(rect.width) > snap.width
                    || rect.y.saturating_add(rect.height) > snap.height
                {
                    continue;
                }
                let staging_offset = Self::alloc_staging_rect(
                    &self.device,
                    &mut self.frame_slots[slot_idx],
                    &mut self.retirement_ring,
                    retire_token,
                    &snap.pixels,
                    src_stride,
                    rect,
                )?;
                let row_bytes = (rect.width as usize) * 4;
                let rect_bytes = row_bytes.saturating_mul(rect.height as usize);
                self.last_frame_texture_upload_bytes = self
                    .last_frame_texture_upload_bytes
                    .saturating_add(rect_bytes);
                self.pending_blits.push(PendingBlitUpload {
                    staging_offset,
                    bytes_per_row: row_bytes,
                    width: rect.width,
                    height: rect.height,
                    dst_x: rect.x,
                    dst_y: rect.y,
                    dst_slice: 0,
                    dst_texture: dst_texture.clone(),
                });
            }
        }
        if let Some(rec) = self.textures.get_mut(&id) {
            rec.synced_generation = snap.generation;
        }
        Ok(())
    }

    fn stage_pending_texture_uploads(&mut self, slot_idx: usize) -> Result<(), GpuError> {
        if self.pending_texture_uploads.is_empty() {
            return Ok(());
        }
        let pending = std::mem::take(&mut self.pending_texture_uploads);
        let mut staged = Vec::with_capacity(pending.len());
        let frame_token = self.current_frame_token();
        for upload in &pending {
            let staging_offset = match Self::alloc_staging(
                &self.device,
                &mut self.frame_slots[slot_idx],
                &mut self.retirement_ring,
                frame_token,
                &upload.pixels,
            ) {
                Ok(off) => off,
                Err(err) => {
                    self.pending_texture_uploads = pending;
                    return Err(err);
                }
            };
            self.last_frame_texture_upload_bytes = self
                .last_frame_texture_upload_bytes
                .saturating_add(upload.pixels.len());
            staged.push(PendingBlitUpload {
                staging_offset,
                bytes_per_row: upload.bytes_per_row,
                width: upload.width,
                height: upload.height,
                dst_x: upload.dst_x,
                dst_y: upload.dst_y,
                dst_slice: 0,
                dst_texture: upload.dst_texture.clone(),
            });
        }
        self.pending_blits.extend(staged);
        Ok(())
    }

    fn encode_blits(
        encoder: &ProtocolObject<dyn MTLBlitCommandEncoder>,
        staging_buf: &ProtocolObject<dyn MTLBuffer>,
        blits: &[PendingBlitUpload],
    ) {
        for blit in blits {
            let total_image_bytes = blit.bytes_per_row * (blit.height as usize);
            // SAFETY: staging_offset + total_image_bytes <= staging_buf.length(), and dst bounds checked.
            unsafe {
                encoder
                    .copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                        staging_buf,
                        blit.staging_offset,
                        blit.bytes_per_row,
                        total_image_bytes,
                        MTLSize {
                            width: blit.width as usize,
                            height: blit.height as usize,
                            depth: 1,
                        },
                        &blit.dst_texture,
                        blit.dst_slice as usize,
                        0,
                        MTLOrigin {
                            x: blit.dst_x as usize,
                            y: blit.dst_y as usize,
                            z: 0,
                        },
                    );
            }
        }
    }

    fn encode_buffer_blits(
        encoder: &ProtocolObject<dyn MTLBlitCommandEncoder>,
        staging_buf: &ProtocolObject<dyn MTLBuffer>,
        blits: &[PendingBufferBlit],
    ) {
        for blit in blits {
            if blit.size == 0 {
                continue;
            }
            // SAFETY: staging_offset + size <= staging_buf.length(), and dst_offset + size <= dst_buffer.length().
            unsafe {
                encoder.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(
                    staging_buf,
                    blit.staging_offset,
                    &blit.dst_buffer,
                    blit.dst_offset,
                    blit.size,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_aux_buffer<T: bytemuck::Pod + PartialEq>(
        device: &ProtocolObject<dyn MTLDevice>,
        frame_slot: &mut FrameSlot,
        retirement_ring: &mut RetirementRing<RetiredGpuResource>,
        frame_token: FrameToken,
        aux_slot: &mut Option<PersistentAuxBuffer<T>>,
        data: &Arc<[T]>,
        upload_bytes: &mut usize,
        buffer_allocs: &mut usize,
        pending_blits: &mut Vec<PendingBufferBlit>,
    ) -> Result<bool, GpuError> {
        if data.is_empty() {
            return Ok(false);
        }
        if let Some(aux) = aux_slot.as_ref()
            && aux.len == data.len()
            && aux.confirmed_arc.as_ref().is_some_and(|prev| {
                prev.len() == data.len() && (Arc::ptr_eq(prev, data) || **prev == **data)
            })
        {
            return Ok(false);
        }
        let bytes = bytemuck::cast_slice::<T, u8>(data);
        if bytes.is_empty() {
            return Ok(false);
        }
        let dst_buffer = if let Some(aux) = aux_slot.as_mut()
            && aux.capacity_bytes >= bytes.len()
        {
            aux.len = data.len();
            aux.confirmed_arc = None;
            aux.buffer.clone()
        } else {
            let new_buf = create_private_buffer(device, bytes.len())?;
            *buffer_allocs = buffer_allocs.saturating_add(1);
            let new_cap = new_buf.length();
            if let Some(old_aux) = aux_slot.replace(PersistentAuxBuffer {
                buffer: new_buf.clone(),
                capacity_bytes: new_cap,
                len: data.len(),
                confirmed_arc: None,
            }) {
                retirement_ring.retire(frame_token, RetiredGpuResource::Buffer(old_aux.buffer));
            }
            new_buf
        };
        let staging_offset =
            Self::alloc_staging(device, frame_slot, retirement_ring, frame_token, bytes)?;
        *upload_bytes = upload_bytes.saturating_add(bytes.len());
        pending_blits.push(PendingBufferBlit {
            staging_offset,
            dst_buffer,
            dst_offset: 0,
            size: bytes.len(),
        });
        Ok(true)
    }

    fn prepare_persistent_grid_buffer(
        &mut self,
        slot_idx: usize,
        g: &QueuedGrid,
        pending_gen_commits: &mut Vec<(GridId, Arc<[u64]>)>,
        pending_aux_commits: &mut Vec<PendingAuxCommit>,
    ) -> Result<(), GpuError> {
        let frame_token = self.current_frame_token();
        match &g.cells {
            QueuedGridCells::Transient(_) => return Ok(()),
            QueuedGridCells::PersistentUnchanged { .. } => {}
            QueuedGridCells::PersistentFull {
                grid_id,
                cols,
                cells,
                slot_generations,
            } => {
                if cells.is_empty() || !is_grid_live(*grid_id) {
                    return Ok(());
                }
                let cell_count = cells.len();
                let bytes = bytemuck::cast_slice::<GridCellInstance, u8>(cells);
                let needs_alloc = match self.grid_buffers.get(grid_id) {
                    Some(rec) => rec.capacity_cells < cell_count,
                    None => true,
                };
                let dst_buffer = if needs_alloc {
                    let new_buf = create_private_buffer(&self.device, bytes.len())?;
                    self.last_frame_grid_buffer_allocs =
                        self.last_frame_grid_buffer_allocs.saturating_add(1);
                    if let Some(rec) = self.grid_buffers.get_mut(grid_id) {
                        let old_buf = std::mem::replace(&mut rec.buffer, new_buf.clone());
                        self.retirement_ring
                            .retire(frame_token, RetiredGpuResource::Buffer(old_buf));
                        rec.capacity_cells = cell_count;
                        rec.cell_count = cell_count;
                        rec.cols = *cols;
                        rec.confirmed_slot_generations = Arc::from([]);
                    } else {
                        self.grid_buffers.insert(
                            *grid_id,
                            PersistentGridBuffer {
                                buffer: new_buf.clone(),
                                capacity_cells: cell_count,
                                cell_count,
                                cols: *cols,
                                confirmed_slot_generations: Arc::from([]),
                                row_slots_buf: None,
                                overflow_buf: None,
                                decorations_buf: None,
                            },
                        );
                    }
                    new_buf
                } else if let Some(rec) = self.grid_buffers.get_mut(grid_id) {
                    rec.cell_count = cell_count;
                    rec.cols = *cols;
                    rec.confirmed_slot_generations = Arc::from([]);
                    rec.buffer.clone()
                } else {
                    return Ok(());
                };
                let staging_offset = Self::alloc_staging(
                    &self.device,
                    &mut self.frame_slots[slot_idx],
                    &mut self.retirement_ring,
                    frame_token,
                    bytes,
                )?;
                self.last_frame_grid_upload_bytes = self
                    .last_frame_grid_upload_bytes
                    .saturating_add(bytes.len());
                self.pending_buffer_blits.push(PendingBufferBlit {
                    staging_offset,
                    dst_buffer,
                    dst_offset: 0,
                    size: bytes.len(),
                });
                pending_gen_commits.push((*grid_id, Arc::clone(slot_generations)));
            }
            QueuedGridCells::PersistentDelta {
                grid_id,
                runs,
                slot_generations,
                ..
            } => {
                if !is_grid_live(*grid_id) {
                    return Ok(());
                }
                if !runs.is_empty()
                    && let Some(rec) = self.grid_buffers.get(grid_id)
                {
                    let dst_buffer = rec.buffer.clone();
                    let stride = std::mem::size_of::<GridCellInstance>();
                    for run in runs {
                        let run_bytes = bytemuck::cast_slice::<GridCellInstance, u8>(&run.cells);
                        if run_bytes.is_empty() {
                            continue;
                        }
                        let dst_offset = run.dst_cell_offset.saturating_mul(stride);
                        if dst_offset.saturating_add(run_bytes.len()) > dst_buffer.length() {
                            continue;
                        }
                        let staging_offset = Self::alloc_staging(
                            &self.device,
                            &mut self.frame_slots[slot_idx],
                            &mut self.retirement_ring,
                            frame_token,
                            run_bytes,
                        )?;
                        self.last_frame_grid_upload_bytes = self
                            .last_frame_grid_upload_bytes
                            .saturating_add(run_bytes.len());
                        self.pending_buffer_blits.push(PendingBufferBlit {
                            staging_offset,
                            dst_buffer: dst_buffer.clone(),
                            dst_offset,
                            size: run_bytes.len(),
                        });
                    }
                    pending_gen_commits.push((*grid_id, Arc::clone(slot_generations)));
                }
            }
        }

        if g.grid_id.is_valid()
            && is_grid_live(g.grid_id)
            && let Some(rec) = self.grid_buffers.get_mut(&g.grid_id)
        {
            if Self::sync_aux_buffer(
                &self.device,
                &mut self.frame_slots[slot_idx],
                &mut self.retirement_ring,
                frame_token,
                &mut rec.row_slots_buf,
                &g.row_slots,
                &mut self.last_frame_grid_aux_upload_bytes,
                &mut self.last_frame_grid_aux_buffer_allocs,
                &mut self.pending_buffer_blits,
            )? {
                pending_aux_commits.push(PendingAuxCommit::RowSlots(
                    g.grid_id,
                    Arc::clone(&g.row_slots),
                ));
            }
            if Self::sync_aux_buffer(
                &self.device,
                &mut self.frame_slots[slot_idx],
                &mut self.retirement_ring,
                frame_token,
                &mut rec.overflow_buf,
                &g.overflow_glyphs,
                &mut self.last_frame_grid_aux_upload_bytes,
                &mut self.last_frame_grid_aux_buffer_allocs,
                &mut self.pending_buffer_blits,
            )? {
                pending_aux_commits.push(PendingAuxCommit::Overflow(
                    g.grid_id,
                    Arc::clone(&g.overflow_glyphs),
                ));
            }
            let all_decorations_valid = g.decorations.iter().all(|d| {
                d.bounds.iter().all(|v| v.is_finite()) && d.bounds[2] > 0.0 && d.bounds[3] > 0.0
            });
            if all_decorations_valid
                && Self::sync_aux_buffer(
                    &self.device,
                    &mut self.frame_slots[slot_idx],
                    &mut self.retirement_ring,
                    frame_token,
                    &mut rec.decorations_buf,
                    &g.decorations,
                    &mut self.last_frame_grid_aux_upload_bytes,
                    &mut self.last_frame_grid_aux_buffer_allocs,
                    &mut self.pending_buffer_blits,
                )?
            {
                pending_aux_commits.push(PendingAuxCommit::Decorations(
                    g.grid_id,
                    Arc::clone(&g.decorations),
                ));
            }
        }
        Ok(())
    }

    fn commit_with_completion(
        &mut self,
        frame_token: FrameToken,
        cmd_buf: Retained<ProtocolObject<dyn MTLCommandBuffer>>,
        drawable_opt: Option<Retained<ProtocolObject<dyn CAMetalDrawable>>>,
        sem_guard: SemaphoreGuard,
    ) {
        if let Some(drawable) = drawable_opt {
            cmd_buf.presentDrawable(ProtocolObject::from_ref(&*drawable));
        }
        let seq = frame_token.get();
        let sem = self.semaphore.clone();
        let completed_atomic = Arc::clone(&self.completed_frame);
        let handler = RcBlock::new(move |_cmd: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
            completed_atomic.fetch_max(seq, Ordering::AcqRel);
            let _sig = sem.signal();
        });
        // SAFETY: `handler` is copied/retained by Metal until command buffer completion.
        unsafe {
            cmd_buf.addCompletedHandler(RcBlock::as_ptr(&handler));
        }
        sem_guard.disarm();
        self.last_command_buffer = Some(cmd_buf.clone());
        cmd_buf.commit();
    }

    fn sync_atlas_arrays(
        &mut self,
        slot_idx: usize,
        blit_encoder: &mut Option<Retained<ProtocolObject<dyn MTLBlitCommandEncoder>>>,
        cmd_buf: &ProtocolObject<dyn MTLCommandBuffer>,
    ) -> Result<(), GpuError> {
        let mut uploads = self.atlases.monochrome.inner_mut().take_pending_uploads();
        uploads.extend(self.atlases.polychrome.inner_mut().take_pending_uploads());
        uploads.extend(std::mem::take(&mut self.pending_atlas_uploads));

        let max_mono_page = uploads
            .iter()
            .filter(|u| u.kind == AtlasTextureKind::Monochrome)
            .map(|u| u.page as u32 + 1)
            .max()
            .unwrap_or(0)
            .max(self.atlases.monochrome.inner().page_count() as u32)
            .max(1);
        if max_mono_page > self.mono_array.page_count {
            let new_tex = match create_atlas_array_texture(
                &self.device,
                self.mono_array.pixel_format,
                self.mono_array.page_size,
                max_mono_page,
            ) {
                Ok(t) => t,
                Err(err) => {
                    self.pending_atlas_uploads = uploads;
                    return Err(err);
                }
            };
            let encoder = match blit_encoder {
                Some(enc) => enc,
                None => match cmd_buf.blitCommandEncoder() {
                    Some(created) => blit_encoder.insert(created),
                    None => {
                        self.pending_atlas_uploads = uploads;
                        return Err(GpuError::Backend(
                            "failed to create blit encoder for atlas growth".into(),
                        ));
                    }
                },
            };
            let old_pages = self.mono_array.page_count;
            let old_tex = std::mem::replace(&mut self.mono_array.texture, new_tex);
            let copy_sz = MTLSize {
                width: self.mono_array.page_size as usize,
                height: self.mono_array.page_size as usize,
                depth: 1,
            };
            for slice in 0..old_pages {
                // SAFETY: `old_tex` and `new_tex` share dimensions/format and `slice < old_pages`.
                unsafe {
                    encoder
                        .copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                            &old_tex,
                            slice as usize,
                            0,
                            MTLOrigin { x: 0, y: 0, z: 0 },
                            copy_sz,
                            &self.mono_array.texture,
                            slice as usize,
                            0,
                            MTLOrigin { x: 0, y: 0, z: 0 },
                        );
                }
            }
            self.mono_array.page_count = max_mono_page;
            self.retirement_ring.retire(
                self.current_frame_token(),
                RetiredGpuResource::Texture(old_tex),
            );
        }

        let max_poly_page = uploads
            .iter()
            .filter(|u| u.kind == AtlasTextureKind::Polychrome)
            .map(|u| u.page as u32 + 1)
            .max()
            .unwrap_or(0)
            .max(self.atlases.polychrome.inner().page_count() as u32)
            .max(1);
        if max_poly_page > self.poly_array.page_count {
            let new_tex = match create_atlas_array_texture(
                &self.device,
                self.poly_array.pixel_format,
                self.poly_array.page_size,
                max_poly_page,
            ) {
                Ok(t) => t,
                Err(err) => {
                    self.pending_atlas_uploads = uploads;
                    return Err(err);
                }
            };
            let encoder = match blit_encoder {
                Some(enc) => enc,
                None => match cmd_buf.blitCommandEncoder() {
                    Some(created) => blit_encoder.insert(created),
                    None => {
                        self.pending_atlas_uploads = uploads;
                        return Err(GpuError::Backend(
                            "failed to create blit encoder for atlas growth".into(),
                        ));
                    }
                },
            };
            let old_pages = self.poly_array.page_count;
            let old_tex = std::mem::replace(&mut self.poly_array.texture, new_tex);
            let copy_sz = MTLSize {
                width: self.poly_array.page_size as usize,
                height: self.poly_array.page_size as usize,
                depth: 1,
            };
            for slice in 0..old_pages {
                // SAFETY: `old_tex` and `new_tex` share dimensions/format and `slice < old_pages`.
                unsafe {
                    encoder
                        .copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                            &old_tex,
                            slice as usize,
                            0,
                            MTLOrigin { x: 0, y: 0, z: 0 },
                            copy_sz,
                            &self.poly_array.texture,
                            slice as usize,
                            0,
                            MTLOrigin { x: 0, y: 0, z: 0 },
                        );
                }
            }
            self.poly_array.page_count = max_poly_page;
            self.retirement_ring.retire(
                self.current_frame_token(),
                RetiredGpuResource::Texture(old_tex),
            );
        }

        let mut staged_blits = Vec::with_capacity(uploads.len());
        for upload in &uploads {
            let w = u32::try_from(upload.size.width.0).unwrap_or(0);
            let h = u32::try_from(upload.size.height.0).unwrap_or(0);
            let ox = u32::try_from(upload.origin.x.0).unwrap_or(0);
            let oy = u32::try_from(upload.origin.y.0).unwrap_or(0);
            if w == 0 || h == 0 {
                continue;
            }
            let (array, channels) = match upload.kind {
                AtlasTextureKind::Monochrome => (&self.mono_array, 1_usize),
                AtlasTextureKind::Polychrome => (&self.poly_array, 4_usize),
            };
            if u32::from(upload.page) >= array.page_count
                || ox.saturating_add(w) > array.page_size
                || oy.saturating_add(h) > array.page_size
            {
                continue;
            }
            let dst_texture = array.texture.clone();
            let frame_token = self.current_frame_token();
            let staging_offset = match Self::alloc_staging(
                &self.device,
                &mut self.frame_slots[slot_idx],
                &mut self.retirement_ring,
                frame_token,
                &upload.pixels,
            ) {
                Ok(off) => off,
                Err(err) => {
                    self.pending_atlas_uploads = uploads;
                    return Err(err);
                }
            };
            staged_blits.push(PendingBlitUpload {
                staging_offset,
                bytes_per_row: (w as usize) * channels,
                width: w,
                height: h,
                dst_x: ox,
                dst_y: oy,
                dst_slice: u32::from(upload.page),
                dst_texture,
            });
        }
        self.pending_blits.extend(staged_blits);
        Ok(())
    }

    fn flush_pending_uploads_only(&mut self) -> Result<(), GpuError> {
        let mut uploads = self.atlases.monochrome.inner_mut().take_pending_uploads();
        uploads.extend(self.atlases.polychrome.inner_mut().take_pending_uploads());
        if self.pending_texture_uploads.is_empty()
            && self.pending_blits.is_empty()
            && uploads.is_empty()
            && self.pending_atlas_uploads.is_empty()
        {
            return Ok(());
        }
        self.pending_atlas_uploads.extend(uploads);
        let slot_idx = (self.frame_index as usize) % MAX_FRAMES_IN_FLIGHT;
        let sem_guard = SemaphoreGuard::acquire(self.semaphore.clone());
        self.frame_index = self.frame_index.saturating_add(1);
        let frame_token = self.current_frame_token();
        self.frame_slots[slot_idx].staging_cursor = 0;

        self.stage_pending_texture_uploads(slot_idx)?;

        let Some(cmd_buf) = self.queue.commandBuffer() else {
            return Err(GpuError::Backend(
                "failed to create Metal command buffer".into(),
            ));
        };
        let mut blit_encoder: Option<Retained<ProtocolObject<dyn MTLBlitCommandEncoder>>> = None;
        let blit_res: Result<(), GpuError> = (|| {
            self.sync_atlas_arrays(slot_idx, &mut blit_encoder, &cmd_buf)?;
            let blits = std::mem::take(&mut self.pending_blits);
            if !blits.is_empty() {
                let encoder = match &mut blit_encoder {
                    Some(enc) => enc,
                    None => match cmd_buf.blitCommandEncoder() {
                        Some(enc) => blit_encoder.insert(enc),
                        None => {
                            return Err(GpuError::Backend("failed to create blit encoder".into()));
                        }
                    },
                };
                Self::encode_blits(encoder, &self.frame_slots[slot_idx].staging_buffer, &blits);
            }
            Ok(())
        })();
        if let Some(enc) = blit_encoder {
            enc.endEncoding();
        }
        blit_res?;

        self.commit_with_completion(frame_token, cmd_buf, None, sem_guard);
        Ok(())
    }

    fn submit_frame_internal(&mut self) -> Result<(), GpuError> {
        let retired_ids = take_retired_mutable_textures();
        for id in retired_ids {
            if let Some(rec) = self.textures.get(&id)
                && !rec.owned_by_backend
                && let Some(rec) = self.textures.remove(&id)
            {
                self.retirement_ring.retire(
                    self.current_frame_token(),
                    RetiredGpuResource::Texture(rec.texture),
                );
            }
        }
        let stale_mutable_ids: Vec<TextureId> = self
            .textures
            .iter()
            .filter_map(|(&id, rec)| {
                (!rec.owned_by_backend && !is_mutable_texture_live(id)).then_some(id)
            })
            .collect();
        for id in stale_mutable_ids {
            if let Some(rec) = self.textures.remove(&id) {
                self.retirement_ring.retire(
                    self.current_frame_token(),
                    RetiredGpuResource::Texture(rec.texture),
                );
            }
        }
        let stale_grid_ids: Vec<GridId> = self
            .grid_buffers
            .keys()
            .copied()
            .filter(|&id| !is_grid_live(id))
            .collect();
        for grid_id in stale_grid_ids {
            if let Some(rec) = self.grid_buffers.remove(&grid_id) {
                rec.retire_into(self.current_frame_token(), &mut self.retirement_ring);
            }
        }

        let slot_idx = (self.frame_index as usize) % MAX_FRAMES_IN_FLIGHT;
        let sem_guard = SemaphoreGuard::acquire(self.semaphore.clone());

        let completed_now = self.completed_frame.load(Ordering::Acquire);
        let vram_budget = &self.vram_budget;
        let _reclaimed = self
            .retirement_ring
            .reclaim(completed_now, |item| match item {
                RetiredGpuResource::Buffer(b) => drop(b),
                RetiredGpuResource::Texture(t) => drop(t),
                RetiredGpuResource::OwnedTexture {
                    id,
                    texture,
                    byte_len,
                } => {
                    drop(texture);
                    vram_budget.release(byte_len);
                    free_texture_id(id);
                }
            });
        let _atlas_reclaimed = self.atlases.reclaim_retired(completed_now);

        self.frame_slots[slot_idx].geometry_cursor = 0;
        self.frame_slots[slot_idx].staging_cursor = 0;

        // Acquire target/drawable BEFORE incrementing frame_index or draining queued_draws,
        // pending_texture_uploads, sync_mutable_texture, or sync_atlas_arrays so
        // `nextDrawable() == None` never loses uploads or advances the frame sequence.
        #[cfg(test)]
        if std::mem::take(&mut self.skip_next_drawable) {
            self.queued_draws.clear();
            return Ok(());
        }
        let (target_tex, drawable_opt, target_w, target_h) = match &self.target {
            RenderTarget::Offscreen {
                texture,
                width,
                height,
            } => (texture.clone(), None, *width, *height),
            RenderTarget::Layer(layer) => {
                let Some(drawable) = layer.nextDrawable() else {
                    self.queued_draws.clear();
                    return Ok(());
                };
                let tex = drawable.texture();
                let w = (tex.width() as u32).max(1);
                let h = (tex.height() as u32).max(1);
                (tex, Some(drawable), w, h)
            }
        };

        // Advance frame sequence at the START of encoding so every mid-frame retirement
        // uses `self.current_frame_token()` with zero off-by-one arithmetic.
        self.frame_index = self.frame_index.saturating_add(1);
        let frame_token = self.current_frame_token();
        self.last_frame_grid_upload_bytes = 0;
        self.last_frame_grid_buffer_allocs = 0;
        self.last_frame_grid_aux_upload_bytes = 0;
        self.last_frame_grid_aux_buffer_allocs = 0;
        self.last_frame_texture_upload_bytes = 0;
        self.last_frame_draw_calls = 0;

        let draws = std::mem::take(&mut self.queued_draws);
        let mut referenced_textures: Vec<TextureId> = Vec::new();
        for draw in &draws {
            match draw {
                QueuedDraw::Sprite(s) => referenced_textures.push(s.texture),
                QueuedDraw::Grid(g) => {
                    for p in &g.placements {
                        referenced_textures.push(p.texture);
                    }
                }
                QueuedDraw::Quad(_)
                | QueuedDraw::Shadow(_)
                | QueuedDraw::Underline(_)
                | QueuedDraw::Glyph(_)
                | QueuedDraw::Path(_) => {}
            }
        }
        for tex_id in referenced_textures {
            self.sync_mutable_texture(tex_id, slot_idx)?;
        }
        self.stage_pending_texture_uploads(slot_idx)?;
        let mut pending_gen_commits: Vec<(GridId, Arc<[u64]>)> = Vec::new();
        let mut pending_aux_commits: Vec<PendingAuxCommit> = Vec::new();
        for draw in &draws {
            if let QueuedDraw::Grid(g) = draw {
                self.prepare_persistent_grid_buffer(
                    slot_idx,
                    g,
                    &mut pending_gen_commits,
                    &mut pending_aux_commits,
                )?;
            }
        }

        let Some(cmd_buf) = self.queue.commandBuffer() else {
            return Err(GpuError::Backend(
                "failed to create Metal command buffer".into(),
            ));
        };

        let mut blit_encoder: Option<Retained<ProtocolObject<dyn MTLBlitCommandEncoder>>> = None;
        let blit_res: Result<(), GpuError> = (|| {
            self.sync_atlas_arrays(slot_idx, &mut blit_encoder, &cmd_buf)?;
            let blits = std::mem::take(&mut self.pending_blits);
            let buffer_blits = std::mem::take(&mut self.pending_buffer_blits);
            if !blits.is_empty() || !buffer_blits.is_empty() {
                let encoder = match &mut blit_encoder {
                    Some(enc) => enc,
                    None => match cmd_buf.blitCommandEncoder() {
                        Some(enc) => blit_encoder.insert(enc),
                        None => {
                            return Err(GpuError::Backend("failed to create blit encoder".into()));
                        }
                    },
                };
                if !blits.is_empty() {
                    Self::encode_blits(encoder, &self.frame_slots[slot_idx].staging_buffer, &blits);
                }
                if !buffer_blits.is_empty() {
                    Self::encode_buffer_blits(
                        encoder,
                        &self.frame_slots[slot_idx].staging_buffer,
                        &buffer_blits,
                    );
                }
            }
            Ok(())
        })();
        if let Some(enc) = blit_encoder {
            enc.endEncoding();
        }
        blit_res?;
        for (grid_id, slot_generations) in pending_gen_commits {
            if let Some(rec) = self.grid_buffers.get_mut(&grid_id) {
                rec.confirmed_slot_generations = slot_generations;
            }
        }
        for commit in pending_aux_commits {
            match commit {
                PendingAuxCommit::RowSlots(grid_id, arc) => {
                    if let Some(rec) = self.grid_buffers.get_mut(&grid_id)
                        && let Some(aux) = rec.row_slots_buf.as_mut()
                        && aux.len == arc.len()
                    {
                        aux.confirmed_arc = Some(arc);
                    }
                }
                PendingAuxCommit::Overflow(grid_id, arc) => {
                    if let Some(rec) = self.grid_buffers.get_mut(&grid_id)
                        && let Some(aux) = rec.overflow_buf.as_mut()
                        && aux.len == arc.len()
                    {
                        aux.confirmed_arc = Some(arc);
                    }
                }
                PendingAuxCommit::Decorations(grid_id, arc) => {
                    if let Some(rec) = self.grid_buffers.get_mut(&grid_id)
                        && let Some(aux) = rec.decorations_buf.as_mut()
                        && aux.len == arc.len()
                    {
                        aux.confirmed_arc = Some(arc);
                    }
                }
            }
        }

        let vp_w = f32::from(target_w as u16).max(target_w as f32).max(1.0);
        let vp_h = f32::from(target_h as u16).max(target_h as f32).max(1.0);

        // Upload once-per-frame uniforms shared by quad, underline, shadow, glyph, and sprite shaders.
        let frame_uniforms = MetalFrameUniforms {
            viewport_width: vp_w,
            viewport_height: vp_h,
            mono_atlas_pages: self.mono_array.page_count,
            poly_atlas_pages: self.poly_array.page_count,
            mono_atlas_width: self.mono_array.page_size as f32,
            mono_atlas_height: self.mono_array.page_size as f32,
            poly_atlas_width: self.poly_array.page_size as f32,
            poly_atlas_height: self.poly_array.page_size as f32,
            grayscale_enhanced_contrast: DEFAULT_GRAYSCALE_ENHANCED_CONTRAST,
            _pad0: 0.0,
            _pad1: 0.0,
            _pad2: 0.0,
            gamma_ratios: DEFAULT_GAMMA_RATIOS,
        };
        let (frame_uni_buf, frame_uni_off) = Self::alloc_geometry(
            &self.device,
            &mut self.frame_slots[slot_idx],
            &mut self.retirement_ring,
            frame_token,
            bytemuck::bytes_of(&frame_uniforms),
        )?;
        let frame_uni = FrameUniformBinding {
            buffer: frame_uni_buf,
            offset: frame_uni_off,
        };

        let pass_desc = MTLRenderPassDescriptor::renderPassDescriptor();
        let color_attachments = pass_desc.colorAttachments();
        // SAFETY: attachment 0 always exists on `MTLRenderPassDescriptor`.
        let att0 = unsafe { color_attachments.objectAtIndexedSubscript(0) };
        att0.setTexture(Some(&target_tex));
        att0.setLoadAction(MTLLoadAction::Clear);
        att0.setClearColor(MTLClearColor {
            red: 0.0,
            green: 0.0,
            blue: 0.0,
            alpha: 0.0,
        });
        att0.setStoreAction(MTLStoreAction::Store);

        let Some(encoder) = cmd_buf.renderCommandEncoderWithDescriptor(&pass_desc) else {
            return Err(GpuError::Backend("failed to create render encoder".into()));
        };

        encoder.setViewport(MTLViewport {
            originX: 0.0,
            originY: 0.0,
            width: f64::from(target_w),
            height: f64::from(target_h),
            znear: 0.0,
            zfar: 1.0,
        });

        let mut active_batch = ActiveBatch::None;
        let mut encode_res: Result<(), GpuError> = Ok(());
        for draw in draws {
            let step: Result<(), GpuError> = match draw {
                QueuedDraw::Quad(q) => {
                    if let Some((scissor, inst)) = Self::build_quad_instance(target_w, target_h, &q)
                    {
                        if let ActiveBatch::Quads {
                            scissor: cur_scissor,
                            instances,
                        } = &mut active_batch
                            && *cur_scissor == scissor
                        {
                            instances.push(inst);
                            Ok(())
                        } else {
                            match self.flush_batch(
                                &encoder,
                                slot_idx,
                                &frame_uni,
                                &mut active_batch,
                            ) {
                                Ok(()) => {
                                    active_batch = ActiveBatch::Quads {
                                        scissor,
                                        instances: vec![inst],
                                    };
                                    Ok(())
                                }
                                Err(err) => Err(err),
                            }
                        }
                    } else {
                        Ok(())
                    }
                }
                QueuedDraw::Underline(u) => {
                    if let Some((scissor, inst)) =
                        Self::build_underline_instance(target_w, target_h, &u)
                    {
                        if let ActiveBatch::Underlines {
                            scissor: cur_scissor,
                            instances,
                        } = &mut active_batch
                            && *cur_scissor == scissor
                        {
                            instances.push(inst);
                            Ok(())
                        } else {
                            match self.flush_batch(
                                &encoder,
                                slot_idx,
                                &frame_uni,
                                &mut active_batch,
                            ) {
                                Ok(()) => {
                                    active_batch = ActiveBatch::Underlines {
                                        scissor,
                                        instances: vec![inst],
                                    };
                                    Ok(())
                                }
                                Err(err) => Err(err),
                            }
                        }
                    } else {
                        Ok(())
                    }
                }
                QueuedDraw::Glyph(g) => {
                    if let Some((scissor, inst)) =
                        Self::build_glyph_instance(target_w, target_h, &g)
                    {
                        if let ActiveBatch::Glyphs {
                            scissor: cur_scissor,
                            instances,
                        } = &mut active_batch
                            && *cur_scissor == scissor
                        {
                            instances.push(inst);
                            Ok(())
                        } else {
                            match self.flush_batch(
                                &encoder,
                                slot_idx,
                                &frame_uni,
                                &mut active_batch,
                            ) {
                                Ok(()) => {
                                    active_batch = ActiveBatch::Glyphs {
                                        scissor,
                                        instances: vec![inst],
                                    };
                                    Ok(())
                                }
                                Err(err) => Err(err),
                            }
                        }
                    } else {
                        Ok(())
                    }
                }
                QueuedDraw::Sprite(s) => {
                    if let Some((scissor, gpu_tex, inst)) =
                        self.build_sprite_instance(target_w, target_h, &s)
                    {
                        if let ActiveBatch::Sprites {
                            scissor: cur_scissor,
                            texture: cur_tex,
                            instances,
                            ..
                        } = &mut active_batch
                            && *cur_scissor == scissor
                            && *cur_tex == s.texture
                        {
                            instances.push(inst);
                            Ok(())
                        } else {
                            match self.flush_batch(
                                &encoder,
                                slot_idx,
                                &frame_uni,
                                &mut active_batch,
                            ) {
                                Ok(()) => {
                                    active_batch = ActiveBatch::Sprites {
                                        scissor,
                                        texture: s.texture,
                                        gpu_tex,
                                        instances: vec![inst],
                                    };
                                    Ok(())
                                }
                                Err(err) => Err(err),
                            }
                        }
                    } else {
                        Ok(())
                    }
                }
                QueuedDraw::Shadow(s) => {
                    match self.flush_batch(&encoder, slot_idx, &frame_uni, &mut active_batch) {
                        Ok(()) => self
                            .encode_shadow(&encoder, slot_idx, target_w, target_h, &frame_uni, &s),
                        Err(err) => Err(err),
                    }
                }
                QueuedDraw::Path(p) => {
                    match self.flush_batch(&encoder, slot_idx, &frame_uni, &mut active_batch) {
                        Ok(()) => {
                            self.encode_path(&encoder, slot_idx, target_w, target_h, vp_w, vp_h, &p)
                        }
                        Err(err) => Err(err),
                    }
                }
                QueuedDraw::Grid(g) => {
                    match self.flush_batch(&encoder, slot_idx, &frame_uni, &mut active_batch) {
                        Ok(()) => self.encode_retained_grid(
                            &encoder, slot_idx, target_w, target_h, vp_w, vp_h, &frame_uni, &g,
                        ),
                        Err(err) => Err(err),
                    }
                }
            };
            if let Err(err) = step {
                encode_res = Err(err);
                break;
            }
        }
        if encode_res.is_ok() {
            encode_res = self.flush_batch(&encoder, slot_idx, &frame_uni, &mut active_batch);
        }

        encoder.endEncoding();
        encode_res?;

        self.commit_with_completion(frame_token, cmd_buf, drawable_opt, sem_guard);
        Ok(())
    }

    fn build_quad_instance(
        target_w: u32,
        target_h: u32,
        q: &QuadPrimitive,
    ) -> Option<(ScissorKey, MetalQuadInstance)> {
        let scissor = clamp_scissor_key(q.clip, target_w, target_h)?;
        if !is_valid_nonempty_bounds(q.bounds) {
            return None;
        }
        let bg_tag = match q.background.tag {
            BackgroundTag::Solid => 0_u32,
            BackgroundTag::LinearGradient => 1_u32,
            BackgroundTag::PatternSlash => 2_u32,
        };
        let color_space = match q.background.color_space {
            ColorSpace::Srgb => 0_u32,
            ColorSpace::Oklab => 1_u32,
        };
        let border_style = match q.border_style {
            BorderStyle::Solid => 0_u32,
            BorderStyle::Dashed => 1_u32,
        };
        Some((
            scissor,
            MetalQuadInstance {
                bounds: bounds_to_array(q.bounds),
                clip: bounds_to_array(q.clip),
                corner_radii: [
                    q.corner_radii.top_left.0,
                    q.corner_radii.top_right.0,
                    q.corner_radii.bottom_right.0,
                    q.corner_radii.bottom_left.0,
                ],
                border_widths: [
                    q.border_widths.top.0,
                    q.border_widths.right.0,
                    q.border_widths.bottom.0,
                    q.border_widths.left.0,
                ],
                background_tag: bg_tag,
                color_space,
                border_style,
                gradient_angle: q.background.gradient_angle_or_pattern_height,
                solid_hsla: [
                    q.background.solid.h,
                    q.background.solid.s,
                    q.background.solid.l,
                    q.background.solid.a,
                ],
                stop0_hsla: [
                    q.background.colors[0].color.h,
                    q.background.colors[0].color.s,
                    q.background.colors[0].color.l,
                    q.background.colors[0].color.a,
                ],
                stop1_hsla: [
                    q.background.colors[1].color.h,
                    q.background.colors[1].color.s,
                    q.background.colors[1].color.l,
                    q.background.colors[1].color.a,
                ],
                stop0_pct: q.background.colors[0].percentage,
                stop1_pct: q.background.colors[1].percentage,
                border_hsla: [
                    q.border_color.h,
                    q.border_color.s,
                    q.border_color.l,
                    q.border_color.a,
                ],
            },
        ))
    }

    fn build_underline_instance(
        target_w: u32,
        target_h: u32,
        u: &UnderlinePrimitive,
    ) -> Option<(ScissorKey, MetalUnderlineInstance)> {
        let scissor = clamp_scissor_key(u.clip, target_w, target_h)?;
        if !is_valid_nonempty_bounds(u.bounds) {
            return None;
        }
        Some((
            scissor,
            MetalUnderlineInstance {
                bounds: bounds_to_array(u.bounds),
                clip: bounds_to_array(u.clip),
                color_hsla: [u.color.h, u.color.s, u.color.l, u.color.a],
                thickness: if u.thickness.0.is_finite() {
                    u.thickness.0.max(0.0)
                } else {
                    1.0
                },
                wavy: u32::from(u.wavy),
            },
        ))
    }

    fn build_glyph_instance(
        target_w: u32,
        target_h: u32,
        g: &GlyphPrimitive,
    ) -> Option<(ScissorKey, MetalGlyphInstance)> {
        let scissor = clamp_scissor_key(g.clip, target_w, target_h)?;
        if !is_valid_nonempty_bounds(g.bounds)
            || g.tile.bounds.size.width.0 <= 0
            || g.tile.bounds.size.height.0 <= 0
        {
            return None;
        }
        let is_poly = matches!(g.tile.texture_id.kind, AtlasTextureKind::Polychrome);
        Some((
            scissor,
            MetalGlyphInstance {
                bounds: bounds_to_array(g.bounds),
                clip: bounds_to_array(g.clip),
                tile_rect: [
                    g.tile.bounds.origin.x.0 as f32,
                    g.tile.bounds.origin.y.0 as f32,
                    g.tile.bounds.size.width.0 as f32,
                    g.tile.bounds.size.height.0 as f32,
                ],
                color_hsla: [g.color.h, g.color.s, g.color.l, g.color.a],
                atlas_page: g.tile.texture_id.index,
                polychrome: u32::from(is_poly),
            },
        ))
    }

    #[allow(clippy::type_complexity)]
    fn build_sprite_instance(
        &self,
        target_w: u32,
        target_h: u32,
        s: &SpritePrimitive,
    ) -> Option<(
        ScissorKey,
        Retained<ProtocolObject<dyn MTLTexture>>,
        MetalSpriteInstance,
    )> {
        let scissor = clamp_scissor_key(s.clip, target_w, target_h)?;
        if !is_valid_nonempty_bounds(s.bounds) {
            return None;
        }
        let tex_rec = self.textures.get(&s.texture)?;
        if tex_rec.retired {
            return None;
        }
        let (u0, uw) = sanitize_uv_axis(s.source_uv.origin.x, s.source_uv.size.width);
        let (v0, vh) = sanitize_uv_axis(s.source_uv.origin.y, s.source_uv.size.height);
        let safe_opacity = if s.opacity.is_finite() {
            s.opacity.clamp(0.0, 1.0)
        } else {
            0.0
        };
        Some((
            scissor,
            tex_rec.texture.clone(),
            MetalSpriteInstance {
                bounds: bounds_to_array(s.bounds),
                clip: bounds_to_array(s.clip),
                source_uv: [u0, v0, uw, vh],
                corner_radii: [0.0; 4],
                opacity: safe_opacity,
                grayscale: 0,
            },
        ))
    }

    fn flush_batch(
        &mut self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot_idx: usize,
        frame_uni: &FrameUniformBinding,
        active_batch: &mut ActiveBatch,
    ) -> Result<(), GpuError> {
        let batch = std::mem::replace(active_batch, ActiveBatch::None);
        let frame_token = self.current_frame_token();
        match batch {
            ActiveBatch::None => Ok(()),
            ActiveBatch::Quads { scissor, instances } => {
                if instances.is_empty() {
                    return Ok(());
                }
                let (inst_buf, inst_off) = Self::alloc_geometry(
                    &self.device,
                    &mut self.frame_slots[slot_idx],
                    &mut self.retirement_ring,
                    frame_token,
                    bytemuck::cast_slice(&instances),
                )?;
                encoder.setRenderPipelineState(&self.pipelines.quad);
                encoder.setScissorRect(scissor.to_mtl());
                // SAFETY: offsets and buffers remain live through command buffer completion.
                unsafe {
                    encoder.setVertexBuffer_offset_atIndex(Some(&inst_buf), inst_off, 0);
                    encoder.setVertexBuffer_offset_atIndex(
                        Some(&frame_uni.buffer),
                        frame_uni.offset,
                        1,
                    );
                    encoder.setFragmentBuffer_offset_atIndex(Some(&inst_buf), inst_off, 0);
                    encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                        objc2_metal::MTLPrimitiveType::Triangle,
                        0,
                        6,
                        instances.len(),
                    );
                }
                self.last_frame_draw_calls = self.last_frame_draw_calls.saturating_add(1);
                Ok(())
            }
            ActiveBatch::Underlines { scissor, instances } => {
                if instances.is_empty() {
                    return Ok(());
                }
                let (inst_buf, inst_off) = Self::alloc_geometry(
                    &self.device,
                    &mut self.frame_slots[slot_idx],
                    &mut self.retirement_ring,
                    frame_token,
                    bytemuck::cast_slice(&instances),
                )?;
                encoder.setRenderPipelineState(&self.pipelines.underline);
                encoder.setScissorRect(scissor.to_mtl());
                // SAFETY: offsets and buffers remain live through command buffer completion.
                unsafe {
                    encoder.setVertexBuffer_offset_atIndex(Some(&inst_buf), inst_off, 0);
                    encoder.setVertexBuffer_offset_atIndex(
                        Some(&frame_uni.buffer),
                        frame_uni.offset,
                        1,
                    );
                    encoder.setFragmentBuffer_offset_atIndex(Some(&inst_buf), inst_off, 0);
                    encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                        objc2_metal::MTLPrimitiveType::Triangle,
                        0,
                        6,
                        instances.len(),
                    );
                }
                self.last_frame_draw_calls = self.last_frame_draw_calls.saturating_add(1);
                Ok(())
            }
            ActiveBatch::Glyphs { scissor, instances } => {
                if instances.is_empty() {
                    return Ok(());
                }
                let (inst_buf, inst_off) = Self::alloc_geometry(
                    &self.device,
                    &mut self.frame_slots[slot_idx],
                    &mut self.retirement_ring,
                    frame_token,
                    bytemuck::cast_slice(&instances),
                )?;
                encoder.setRenderPipelineState(&self.pipelines.glyph);
                encoder.setScissorRect(scissor.to_mtl());
                // SAFETY: buffers and atlas 2D array textures are valid for the frame.
                unsafe {
                    encoder.setVertexBuffer_offset_atIndex(Some(&inst_buf), inst_off, 0);
                    encoder.setVertexBuffer_offset_atIndex(
                        Some(&frame_uni.buffer),
                        frame_uni.offset,
                        1,
                    );
                    encoder.setFragmentBuffer_offset_atIndex(
                        Some(&frame_uni.buffer),
                        frame_uni.offset,
                        1,
                    );
                    encoder.setFragmentTexture_atIndex(Some(&self.mono_array.texture), 0);
                    encoder.setFragmentTexture_atIndex(Some(&self.poly_array.texture), 1);
                    encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                        objc2_metal::MTLPrimitiveType::Triangle,
                        0,
                        6,
                        instances.len(),
                    );
                }
                self.last_frame_draw_calls = self.last_frame_draw_calls.saturating_add(1);
                Ok(())
            }
            ActiveBatch::Sprites {
                scissor,
                gpu_tex,
                instances,
                ..
            } => {
                if instances.is_empty() {
                    return Ok(());
                }
                let (inst_buf, inst_off) = Self::alloc_geometry(
                    &self.device,
                    &mut self.frame_slots[slot_idx],
                    &mut self.retirement_ring,
                    frame_token,
                    bytemuck::cast_slice(&instances),
                )?;
                encoder.setRenderPipelineState(&self.pipelines.sprite);
                encoder.setScissorRect(scissor.to_mtl());
                // SAFETY: `gpu_tex` stays alive at least until retired through `RetirementRing`.
                unsafe {
                    encoder.setVertexBuffer_offset_atIndex(Some(&inst_buf), inst_off, 0);
                    encoder.setVertexBuffer_offset_atIndex(
                        Some(&frame_uni.buffer),
                        frame_uni.offset,
                        1,
                    );
                    encoder.setFragmentBuffer_offset_atIndex(Some(&inst_buf), inst_off, 0);
                    encoder.setFragmentTexture_atIndex(Some(&gpu_tex), 0);
                    encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                        objc2_metal::MTLPrimitiveType::Triangle,
                        0,
                        6,
                        instances.len(),
                    );
                }
                self.last_frame_draw_calls = self.last_frame_draw_calls.saturating_add(1);
                Ok(())
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_shadow(
        &mut self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot_idx: usize,
        target_w: u32,
        target_h: u32,
        frame_uni: &FrameUniformBinding,
        s: &ShadowPrimitive,
    ) -> Result<(), GpuError> {
        let Some(scissor) = clamp_scissor_rect(s.clip, target_w, target_h) else {
            return Ok(());
        };
        if !is_valid_nonempty_bounds(s.bounds) {
            return Ok(());
        }
        let inst = MetalShadowInstance {
            bounds: bounds_to_array(s.bounds),
            clip: bounds_to_array(s.clip),
            corner_radii: [
                s.corner_radii.top_left.0,
                s.corner_radii.top_right.0,
                s.corner_radii.bottom_right.0,
                s.corner_radii.bottom_left.0,
            ],
            color_hsla: [s.color.h, s.color.s, s.color.l, s.color.a],
            blur_radius: if s.blur_radius.0.is_finite() {
                s.blur_radius.0.max(0.0)
            } else {
                0.0
            },
            _pad: [0.0; 3],
        };
        let frame_token = self.current_frame_token();
        let (inst_buf, inst_off) = Self::alloc_geometry(
            &self.device,
            &mut self.frame_slots[slot_idx],
            &mut self.retirement_ring,
            frame_token,
            bytemuck::bytes_of(&inst),
        )?;

        encoder.setRenderPipelineState(&self.pipelines.shadow);
        encoder.setScissorRect(scissor);
        // SAFETY: offsets and buffers remain live through command buffer completion.
        unsafe {
            encoder.setVertexBuffer_offset_atIndex(Some(&inst_buf), inst_off, 0);
            encoder.setVertexBuffer_offset_atIndex(Some(&frame_uni.buffer), frame_uni.offset, 1);
            encoder.setFragmentBuffer_offset_atIndex(Some(&inst_buf), inst_off, 0);
            encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                objc2_metal::MTLPrimitiveType::Triangle,
                0,
                6,
                1,
            );
        }
        self.last_frame_draw_calls = self.last_frame_draw_calls.saturating_add(1);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_sprite_raw(
        &mut self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot_idx: usize,
        target_w: u32,
        target_h: u32,
        frame_uni: &FrameUniformBinding,
        texture: TextureId,
        bounds: Bounds<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        source_uv: Bounds<f32>,
        opacity: f32,
    ) -> Result<(), GpuError> {
        let Some(scissor) = clamp_scissor_rect(clip, target_w, target_h) else {
            return Ok(());
        };
        if !is_valid_nonempty_bounds(bounds) {
            return Ok(());
        }
        let Some(tex_rec) = self.textures.get(&texture) else {
            return Ok(());
        };
        if tex_rec.retired {
            return Ok(());
        }
        let gpu_tex = tex_rec.texture.clone();

        let (u0, uw) = sanitize_uv_axis(source_uv.origin.x, source_uv.size.width);
        let (v0, vh) = sanitize_uv_axis(source_uv.origin.y, source_uv.size.height);
        let safe_opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let inst = MetalSpriteInstance {
            bounds: bounds_to_array(bounds),
            clip: bounds_to_array(clip),
            source_uv: [u0, v0, uw, vh],
            corner_radii: [0.0; 4],
            opacity: safe_opacity,
            grayscale: 0,
        };
        let frame_token = self.current_frame_token();
        let (inst_buf, inst_off) = Self::alloc_geometry(
            &self.device,
            &mut self.frame_slots[slot_idx],
            &mut self.retirement_ring,
            frame_token,
            bytemuck::bytes_of(&inst),
        )?;

        encoder.setRenderPipelineState(&self.pipelines.sprite);
        encoder.setScissorRect(scissor);
        // SAFETY: `gpu_tex` stays alive at least until retired through `RetirementRing`.
        unsafe {
            encoder.setVertexBuffer_offset_atIndex(Some(&inst_buf), inst_off, 0);
            encoder.setVertexBuffer_offset_atIndex(Some(&frame_uni.buffer), frame_uni.offset, 1);
            encoder.setFragmentBuffer_offset_atIndex(Some(&inst_buf), inst_off, 0);
            encoder.setFragmentTexture_atIndex(Some(&gpu_tex), 0);
            encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                objc2_metal::MTLPrimitiveType::Triangle,
                0,
                6,
                1,
            );
        }
        self.last_frame_draw_calls = self.last_frame_draw_calls.saturating_add(1);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_path(
        &mut self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot_idx: usize,
        target_w: u32,
        target_h: u32,
        vp_w: f32,
        vp_h: f32,
        p: &PathPrimitive,
    ) -> Result<(), GpuError> {
        let Some(scissor) = clamp_scissor_rect(p.clip, target_w, target_h) else {
            return Ok(());
        };
        if p.vertices.len() < 3
            || !p
                .vertices
                .iter()
                .all(|v| v.position.x.0.is_finite() && v.position.y.0.is_finite())
        {
            return Ok(());
        }
        let uniforms = MetalPathUniforms {
            viewport_width: vp_w,
            viewport_height: vp_h,
            vertex_count: p.vertices.len() as u32,
            _pad: 0,
            clip: bounds_to_array(p.clip),
            color_hsla: [p.color.h, p.color.s, p.color.l, p.color.a],
        };
        let vertex_bytes: &[u8] = bytemuck::cast_slice::<PathVertex, u8>(&p.vertices);
        let frame_token = self.current_frame_token();
        let (vert_buf, vert_off) = Self::alloc_geometry(
            &self.device,
            &mut self.frame_slots[slot_idx],
            &mut self.retirement_ring,
            frame_token,
            vertex_bytes,
        )?;
        let (uni_buf, uni_off) = Self::alloc_geometry(
            &self.device,
            &mut self.frame_slots[slot_idx],
            &mut self.retirement_ring,
            frame_token,
            bytemuck::bytes_of(&uniforms),
        )?;

        encoder.setRenderPipelineState(&self.pipelines.path);
        encoder.setScissorRect(scissor);
        // SAFETY: vertex and uniform buffers are valid for the frame.
        unsafe {
            encoder.setVertexBuffer_offset_atIndex(Some(&vert_buf), vert_off, 0);
            encoder.setVertexBuffer_offset_atIndex(Some(&uni_buf), uni_off, 1);
            encoder.drawPrimitives_vertexStart_vertexCount(
                objc2_metal::MTLPrimitiveType::Triangle,
                0,
                p.vertices.len(),
            );
        }
        self.last_frame_draw_calls = self.last_frame_draw_calls.saturating_add(1);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_retained_grid(
        &mut self,
        encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        slot_idx: usize,
        target_w: u32,
        target_h: u32,
        vp_w: f32,
        vp_h: f32,
        frame_uni: &FrameUniformBinding,
        g: &QueuedGrid,
    ) -> Result<(), GpuError> {
        // Stage 1: BelowBackground texture placements.
        for p in &g.placements {
            if p.layer == TextureLayer::BelowBackground {
                self.encode_sprite_raw(
                    encoder,
                    slot_idx,
                    target_w,
                    target_h,
                    frame_uni,
                    p.texture,
                    p.dest_bounds,
                    p.clip,
                    p.source_uv,
                    1.0,
                )?;
            }
        }

        let grid_scissor = clamp_scissor_rect(g.clip, target_w, target_h);
        let grid_valid = g.bounds.origin.x.0.is_finite()
            && g.bounds.origin.y.0.is_finite()
            && g.cell_size.width.0.is_finite()
            && g.cell_size.height.0.is_finite()
            && g.cell_size.width.0 > 0.0
            && g.cell_size.height.0 > 0.0;
        let valid_decorations: std::borrow::Cow<'_, [GridDecorationInstance]> =
            if g.decorations.iter().all(|d| {
                d.bounds.iter().all(|v| v.is_finite()) && d.bounds[2] > 0.0 && d.bounds[3] > 0.0
            }) {
                std::borrow::Cow::Borrowed(&g.decorations)
            } else {
                std::borrow::Cow::Owned(
                    g.decorations
                        .iter()
                        .copied()
                        .filter(|d| {
                            d.bounds.iter().all(|v| v.is_finite())
                                && d.bounds[2] > 0.0
                                && d.bounds[3] > 0.0
                        })
                        .collect(),
                )
            };

        let total_cells = g.cells.cell_count();
        let rows = if grid_valid {
            g.row_slots.len() as u32
        } else {
            0
        };
        let cols = if rows > 0 && total_cells > 0 {
            (total_cells as u32) / rows
        } else {
            0
        };
        let cell_count = rows.saturating_mul(cols).min(total_cells as u32);
        let (origin_x, origin_y, cell_w, cell_h) = if grid_valid {
            (
                g.bounds.origin.x.0,
                g.bounds.origin.y.0,
                g.cell_size.width.0.max(1.0),
                g.cell_size.height.0.max(1.0),
            )
        } else {
            (0.0, 0.0, 8.0, 16.0)
        };

        let frame_token = self.current_frame_token();
        let uni_buf_opt = if let Some(scissor) = grid_scissor
            && (grid_valid || !valid_decorations.is_empty())
        {
            let uniforms = MetalGridUniforms {
                origin_x,
                origin_y,
                cell_width: cell_w,
                cell_height: cell_h,
                viewport_width: vp_w,
                viewport_height: vp_h,
                clip: bounds_to_array(g.clip),
                rows,
                cols,
                cell_count,
                mono_atlas_pages: self.mono_array.page_count,
                poly_atlas_pages: self.poly_array.page_count,
                mono_atlas_width: self.mono_array.page_size as f32,
                mono_atlas_height: self.mono_array.page_size as f32,
                poly_atlas_width: self.poly_array.page_size as f32,
                poly_atlas_height: self.poly_array.page_size as f32,
                overflow_count: g.overflow_glyphs.len() as u32,
                decoration_count: valid_decorations.len() as u32,
                grayscale_enhanced_contrast: DEFAULT_GRAYSCALE_ENHANCED_CONTRAST,
                gamma_ratios: DEFAULT_GAMMA_RATIOS,
            };
            let (ub, uo) = Self::alloc_geometry(
                &self.device,
                &mut self.frame_slots[slot_idx],
                &mut self.retirement_ring,
                frame_token,
                bytemuck::bytes_of(&uniforms),
            )?;
            Some((scissor, ub, uo))
        } else {
            None
        };

        let allow_persistent_aux =
            !matches!(g.cells, QueuedGridCells::Transient(_)) && grid_valid && cell_count > 0;
        let cell_buf_opt =
            if uni_buf_opt.is_some() && grid_valid && cell_count > 0 && !g.row_slots.is_empty() {
                let cell_buf = match &g.cells {
                    QueuedGridCells::Transient(cells) => {
                        let cells_bytes = bytemuck::cast_slice::<GridCellInstance, u8>(cells);
                        self.last_frame_grid_upload_bytes = self
                            .last_frame_grid_upload_bytes
                            .saturating_add(cells_bytes.len());
                        Some(Self::alloc_geometry(
                            &self.device,
                            &mut self.frame_slots[slot_idx],
                            &mut self.retirement_ring,
                            frame_token,
                            cells_bytes,
                        )?)
                    }
                    QueuedGridCells::PersistentFull { grid_id, cells, .. } => {
                        if let Some(rec) = self.grid_buffers.get(grid_id) {
                            Some((rec.buffer.clone(), 0_usize))
                        } else {
                            let cells_bytes = bytemuck::cast_slice::<GridCellInstance, u8>(cells);
                            self.last_frame_grid_upload_bytes = self
                                .last_frame_grid_upload_bytes
                                .saturating_add(cells_bytes.len());
                            Some(Self::alloc_geometry(
                                &self.device,
                                &mut self.frame_slots[slot_idx],
                                &mut self.retirement_ring,
                                frame_token,
                                cells_bytes,
                            )?)
                        }
                    }
                    QueuedGridCells::PersistentDelta { grid_id, .. }
                    | QueuedGridCells::PersistentUnchanged { grid_id, .. } => self
                        .grid_buffers
                        .get(grid_id)
                        .map(|rec| (rec.buffer.clone(), 0_usize)),
                };
                if let Some((cb, co)) = cell_buf {
                    let persistent_slots = if allow_persistent_aux {
                        self.grid_buffers
                            .get(&g.grid_id)
                            .and_then(|rec| rec.row_slots_buf.as_ref())
                            .filter(|aux| aux.len == g.row_slots.len())
                            .map(|aux| (aux.buffer.clone(), 0_usize))
                    } else {
                        None
                    };
                    let (sb, so) = match persistent_slots {
                        Some(pair) => pair,
                        None => {
                            let slots_bytes = bytemuck::cast_slice::<u32, u8>(&g.row_slots);
                            Self::alloc_geometry(
                                &self.device,
                                &mut self.frame_slots[slot_idx],
                                &mut self.retirement_ring,
                                frame_token,
                                slots_bytes,
                            )?
                        }
                    };
                    Some((cb, co, sb, so))
                } else {
                    None
                }
            } else {
                None
            };

        // Stage 2: RetainedGrid cell backgrounds.
        if let (Some((scissor, uni_buf, uni_off)), Some((cb, co, sb, so))) =
            (&uni_buf_opt, &cell_buf_opt)
        {
            encoder.setRenderPipelineState(&self.pipelines.grid_bg);
            encoder.setScissorRect(*scissor);
            // SAFETY: cell, row_slot, and uniform buffers are valid for the frame.
            unsafe {
                encoder.setVertexBuffer_offset_atIndex(Some(cb), *co, 0);
                encoder.setVertexBuffer_offset_atIndex(Some(sb), *so, 1);
                encoder.setVertexBuffer_offset_atIndex(Some(uni_buf), *uni_off, 2);
                encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                    objc2_metal::MTLPrimitiveType::Triangle,
                    0,
                    6,
                    cell_count as usize,
                );
            }
            self.last_frame_draw_calls = self.last_frame_draw_calls.saturating_add(1);
        }

        // Stage 3: BelowText texture placements.
        for p in &g.placements {
            if p.layer == TextureLayer::BelowText {
                self.encode_sprite_raw(
                    encoder,
                    slot_idx,
                    target_w,
                    target_h,
                    frame_uni,
                    p.texture,
                    p.dest_bounds,
                    p.clip,
                    p.source_uv,
                    1.0,
                )?;
            }
        }

        // Stage 4: RetainedGrid foreground glyphs, overflow clusters, and decorations.
        if let Some((scissor, uni_buf, uni_off)) = &uni_buf_opt {
            if let Some((cb, co, sb, so)) = &cell_buf_opt {
                encoder.setRenderPipelineState(&self.pipelines.grid_fg);
                encoder.setScissorRect(*scissor);
                // SAFETY: buffers and atlas array textures are valid for the frame.
                unsafe {
                    encoder.setVertexBuffer_offset_atIndex(Some(cb), *co, 0);
                    encoder.setVertexBuffer_offset_atIndex(Some(sb), *so, 1);
                    encoder.setVertexBuffer_offset_atIndex(Some(uni_buf), *uni_off, 2);
                    encoder.setFragmentBuffer_offset_atIndex(Some(uni_buf), *uni_off, 2);
                    encoder.setFragmentTexture_atIndex(Some(&self.mono_array.texture), 0);
                    encoder.setFragmentTexture_atIndex(Some(&self.poly_array.texture), 1);
                    encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                        objc2_metal::MTLPrimitiveType::Triangle,
                        0,
                        6,
                        cell_count as usize,
                    );
                }
                self.last_frame_draw_calls = self.last_frame_draw_calls.saturating_add(1);

                if !g.overflow_glyphs.is_empty() {
                    let persistent_ov = if allow_persistent_aux {
                        self.grid_buffers
                            .get(&g.grid_id)
                            .and_then(|rec| rec.overflow_buf.as_ref())
                            .filter(|aux| aux.len == g.overflow_glyphs.len())
                            .map(|aux| (aux.buffer.clone(), 0_usize))
                    } else {
                        None
                    };
                    let (ov_buf, ov_off) = match persistent_ov {
                        Some(pair) => pair,
                        None => {
                            let ov_bytes =
                                bytemuck::cast_slice::<OverflowGlyph, u8>(&g.overflow_glyphs);
                            Self::alloc_geometry(
                                &self.device,
                                &mut self.frame_slots[slot_idx],
                                &mut self.retirement_ring,
                                frame_token,
                                ov_bytes,
                            )?
                        }
                    };
                    encoder.setRenderPipelineState(&self.pipelines.grid_overflow);
                    encoder.setScissorRect(*scissor);
                    // SAFETY: overflow, row_slot, uniform, and atlas textures are valid for frame.
                    unsafe {
                        encoder.setVertexBuffer_offset_atIndex(Some(&ov_buf), ov_off, 0);
                        encoder.setVertexBuffer_offset_atIndex(Some(sb), *so, 1);
                        encoder.setVertexBuffer_offset_atIndex(Some(uni_buf), *uni_off, 2);
                        encoder.setFragmentBuffer_offset_atIndex(Some(uni_buf), *uni_off, 2);
                        encoder.setFragmentTexture_atIndex(Some(&self.mono_array.texture), 0);
                        encoder.setFragmentTexture_atIndex(Some(&self.poly_array.texture), 1);
                        encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                            objc2_metal::MTLPrimitiveType::Triangle,
                            0,
                            6,
                            g.overflow_glyphs.len(),
                        );
                    }
                    self.last_frame_draw_calls = self.last_frame_draw_calls.saturating_add(1);
                }
            }

            if !valid_decorations.is_empty() {
                let persistent_deco = if allow_persistent_aux
                    && matches!(valid_decorations, std::borrow::Cow::Borrowed(_))
                {
                    self.grid_buffers
                        .get(&g.grid_id)
                        .and_then(|rec| rec.decorations_buf.as_ref())
                        .filter(|aux| aux.len == valid_decorations.len())
                        .map(|aux| (aux.buffer.clone(), 0_usize))
                } else {
                    None
                };
                let (deco_buf, deco_off) = match persistent_deco {
                    Some(pair) => pair,
                    None => {
                        let deco_bytes =
                            bytemuck::cast_slice::<GridDecorationInstance, u8>(&valid_decorations);
                        Self::alloc_geometry(
                            &self.device,
                            &mut self.frame_slots[slot_idx],
                            &mut self.retirement_ring,
                            frame_token,
                            deco_bytes,
                        )?
                    }
                };
                encoder.setRenderPipelineState(&self.pipelines.grid_decoration);
                encoder.setScissorRect(*scissor);
                // SAFETY: decoration and uniform buffers are valid for frame.
                unsafe {
                    encoder.setVertexBuffer_offset_atIndex(Some(&deco_buf), deco_off, 0);
                    encoder.setVertexBuffer_offset_atIndex(Some(uni_buf), *uni_off, 2);
                    encoder.setFragmentBuffer_offset_atIndex(Some(&deco_buf), deco_off, 0);
                    encoder.setFragmentBuffer_offset_atIndex(Some(uni_buf), *uni_off, 2);
                    encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                        objc2_metal::MTLPrimitiveType::Triangle,
                        0,
                        6,
                        valid_decorations.len(),
                    );
                }
                self.last_frame_draw_calls = self.last_frame_draw_calls.saturating_add(1);
            }
        }

        // Stage 5: AboveText texture placements.
        for p in &g.placements {
            if p.layer == TextureLayer::AboveText {
                self.encode_sprite_raw(
                    encoder,
                    slot_idx,
                    target_w,
                    target_h,
                    frame_uni,
                    p.texture,
                    p.dest_bounds,
                    p.clip,
                    p.source_uv,
                    1.0,
                )?;
            }
        }
        Ok(())
    }
}

impl Drop for MetalGpu {
    fn drop(&mut self) {
        self.wait_idle();
        let vram_budget = &self.vram_budget;
        let _drained = self.retirement_ring.drain_all(|item| match item {
            RetiredGpuResource::Buffer(b) => drop(b),
            RetiredGpuResource::Texture(t) => drop(t),
            RetiredGpuResource::OwnedTexture {
                id,
                texture,
                byte_len,
            } => {
                drop(texture);
                vram_budget.release(byte_len);
                free_texture_id(id);
            }
        });
        for (id, rec) in self.textures.drain() {
            if rec.owned_by_backend {
                self.vram_budget.release(rec.byte_len);
                free_texture_id(id);
            }
        }
        self.grid_buffers.clear();
        let _mono_drained = self.atlases.monochrome.inner_mut().drain_retired();
        let _poly_drained = self.atlases.polychrome.inner_mut().drain_retired();
    }
}

impl GpuBackend for MetalGpu {
    fn begin_frame(&mut self, viewport: Size<DevicePixels>, scale_factor: f32) {
        self.queued_draws.clear();
        let _resize_ok = self.resize_target(
            viewport.width.0.max(1) as u32,
            viewport.height.0.max(1) as u32,
            scale_factor,
        );
    }

    fn draw_quad(&mut self, quad: &QuadPrimitive) {
        self.queued_draws.push(QueuedDraw::Quad(quad.clone()));
    }

    fn draw_shadow(&mut self, shadow: &ShadowPrimitive) {
        self.queued_draws.push(QueuedDraw::Shadow(shadow.clone()));
    }

    fn draw_glyph(&mut self, glyph: &GlyphPrimitive) {
        self.queued_draws.push(QueuedDraw::Glyph(glyph.clone()));
    }

    fn draw_sprite(&mut self, sprite: &SpritePrimitive) {
        self.queued_draws.push(QueuedDraw::Sprite(sprite.clone()));
    }

    fn draw_path(&mut self, path: &PathPrimitive) {
        self.queued_draws.push(QueuedDraw::Path(path.clone()));
    }

    fn draw_underline(&mut self, underline: &UnderlinePrimitive) {
        self.queued_draws
            .push(QueuedDraw::Underline(underline.clone()));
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
        let scale = sanitize_scale(self.scale_factor);
        let cell_size = Size::new(ScaledPixels(8.0 * scale), ScaledPixels(16.0 * scale));
        let rows = row_slots.len();
        let cols = if rows > 0 && !cells.is_empty() {
            cells.len() / rows
        } else {
            0
        };
        let bounds = Bounds::new(
            origin,
            Size::new(
                ScaledPixels((cols as f32) * cell_size.width.0),
                ScaledPixels((rows as f32) * cell_size.height.0),
            ),
        );
        self.draw_retained_grid_surface(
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

    fn draw_retained_grid_in_bounds(
        &mut self,
        bounds: Bounds<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        row_slots: &[u32],
        cells: &[GridCellInstance],
        decorations: &[GridDecorationInstance],
        placements: &[TexturePlacementRef],
    ) {
        let scale = sanitize_scale(self.scale_factor);
        let cell_size = Size::new(ScaledPixels(8.0 * scale), ScaledPixels(16.0 * scale));
        self.draw_retained_grid_surface(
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
        self.queued_draws.push(QueuedDraw::Grid(QueuedGrid {
            grid_id: GridId::INVALID,
            bounds,
            clip,
            cell_size,
            row_slots: Arc::from(row_slots),
            cells: QueuedGridCells::Transient(Arc::from(cells)),
            overflow_glyphs: Arc::from(overflow_glyphs),
            decorations: Arc::from(decorations),
            placements: if placements.is_empty() {
                Vec::new()
            } else {
                placements.to_vec()
            },
        }));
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
        self.draw_retained_grid_shared(
            grid_id,
            bounds,
            clip,
            cell_size,
            Arc::from(row_slots),
            Arc::from(cells),
            Arc::from(slot_generations),
            Arc::from(overflow_glyphs),
            Arc::from(decorations),
            placements,
        );
    }

    fn draw_retained_grid_shared(
        &mut self,
        grid_id: GridId,
        bounds: Bounds<ScaledPixels>,
        clip: Bounds<ScaledPixels>,
        cell_size: Size<ScaledPixels>,
        row_slots: Arc<[u32]>,
        cells: Arc<[GridCellInstance]>,
        slot_generations: Arc<[u64]>,
        overflow_glyphs: Arc<[OverflowGlyph]>,
        decorations: Arc<[GridDecorationInstance]>,
        placements: &[TexturePlacementRef],
    ) {
        let rows = row_slots.len();
        let cols = if rows > 0 && !cells.is_empty() {
            cells.len() / rows
        } else {
            0
        };
        let queued_cells = if grid_id.is_valid()
            && rows > 0
            && cols > 0
            && rows.checked_mul(cols) == Some(cells.len())
            && slot_generations.len() == rows
        {
            if let Some(rec) = self.grid_buffers.get(&grid_id)
                && rec.cell_count == cells.len()
                && rec.cols == cols
                && rec.confirmed_slot_generations.len() == rows
            {
                if Arc::ptr_eq(&rec.confirmed_slot_generations, &slot_generations)
                    || *rec.confirmed_slot_generations == *slot_generations
                {
                    QueuedGridCells::PersistentUnchanged {
                        grid_id,
                        cell_count: cells.len(),
                    }
                } else {
                    let mut runs: Vec<DirtyCellRun> = Vec::new();
                    let mut slot_idx = 0_usize;
                    while slot_idx < rows {
                        if slot_generations[slot_idx] == rec.confirmed_slot_generations[slot_idx] {
                            slot_idx += 1;
                            continue;
                        }
                        let start_slot = slot_idx;
                        slot_idx += 1;
                        while slot_idx < rows
                            && slot_generations[slot_idx]
                                != rec.confirmed_slot_generations[slot_idx]
                        {
                            slot_idx += 1;
                        }
                        let start_cell = start_slot * cols;
                        let end_cell = slot_idx * cols;
                        runs.push(DirtyCellRun {
                            dst_cell_offset: start_cell,
                            cells: cells[start_cell..end_cell].to_vec(),
                        });
                    }

                    QueuedGridCells::PersistentDelta {
                        grid_id,
                        cell_count: cells.len(),
                        runs,
                        slot_generations,
                    }
                }
            } else {
                QueuedGridCells::PersistentFull {
                    grid_id,
                    cols,
                    cells,
                    slot_generations,
                }
            }
        } else {
            QueuedGridCells::Transient(cells)
        };

        self.queued_draws.push(QueuedDraw::Grid(QueuedGrid {
            grid_id,
            bounds,
            clip,
            cell_size,
            row_slots,
            cells: queued_cells,
            overflow_glyphs,
            decorations,
            placements: if placements.is_empty() {
                Vec::new()
            } else {
                placements.to_vec()
            },
        }));
    }

    fn end_frame(&mut self) {
        let _submit = self.submit_frame_internal();
    }

    fn create_texture(
        &mut self,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Result<TextureId, GpuError> {
        if width == 0
            || height == 0
            || width > self.max_texture_dim
            || height > self.max_texture_dim
        {
            return Err(GpuError::InvalidDimensions {
                width,
                height,
                max: self.max_texture_dim,
            });
        }
        let Some(expected) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
        else {
            return Err(GpuError::PixelBufferMismatch {
                expected: usize::MAX,
                actual: pixels.len(),
            });
        };
        if pixels.len() != expected {
            return Err(GpuError::PixelBufferMismatch {
                expected,
                actual: pixels.len(),
            });
        }

        self.vram_budget
            .try_reserve(expected)
            .map_err(GpuError::VramBudgetExceeded)?;

        let tex = match create_private_rgba_texture(&self.device, width, height) {
            Ok(t) => t,
            Err(err) => {
                self.vram_budget.release(expected);
                return Err(err);
            }
        };

        let id = alloc_texture_id();
        self.pending_texture_uploads.push(PendingTextureUpload {
            bytes_per_row: (width as usize) * 4,
            width,
            height,
            dst_x: 0,
            dst_y: 0,
            dst_texture: tex.clone(),
            pixels: pixels.to_vec(),
        });
        self.textures.insert(
            id,
            GpuTextureRecord {
                texture: tex,
                width,
                height,
                byte_len: expected,
                synced_generation: 1,
                owned_by_backend: true,
                retired: false,
            },
        );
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
        let Some(rec) = self.textures.get(&id) else {
            return Err(GpuError::InvalidTexture(id));
        };
        if rec.retired || !rec.owned_by_backend {
            return Err(GpuError::InvalidTexture(id));
        }
        let Some(end_x) = x.checked_add(width) else {
            return Err(GpuError::OutOfBoundsRegion);
        };
        let Some(end_y) = y.checked_add(height) else {
            return Err(GpuError::OutOfBoundsRegion);
        };
        if end_x > rec.width || end_y > rec.height {
            return Err(GpuError::OutOfBoundsRegion);
        }
        let Some(expected) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
        else {
            return Err(GpuError::OutOfBoundsRegion);
        };
        if pixels.len() != expected {
            return Err(GpuError::PixelBufferMismatch {
                expected,
                actual: pixels.len(),
            });
        }
        if width == 0 || height == 0 {
            return Ok(());
        }
        let dst_texture = rec.texture.clone();
        self.pending_texture_uploads.push(PendingTextureUpload {
            bytes_per_row: (width as usize) * 4,
            width,
            height,
            dst_x: x,
            dst_y: y,
            dst_texture,
            pixels: pixels.to_vec(),
        });
        Ok(())
    }

    fn retire_texture(&mut self, id: TextureId) {
        let Some(mut rec) = self.textures.remove(&id) else {
            return;
        };
        if rec.retired {
            return;
        }
        rec.retired = true;
        if rec.owned_by_backend {
            self.retirement_ring.retire(
                self.current_frame_token(),
                RetiredGpuResource::OwnedTexture {
                    id,
                    texture: rec.texture,
                    byte_len: rec.byte_len,
                },
            );
        } else {
            self.retirement_ring.retire(
                self.current_frame_token(),
                RetiredGpuResource::Texture(rec.texture),
            );
        }
    }

    fn upload_atlas_tile(
        &mut self,
        kind: AtlasTextureKind,
        page: u16,
        origin: Point<DevicePixels>,
        tile_size: Size<DevicePixels>,
        pixels: &[u8],
    ) -> Result<(), GpuError> {
        let w = u32::try_from(tile_size.width.0).unwrap_or(0);
        let h = u32::try_from(tile_size.height.0).unwrap_or(0);
        if w == 0 || h == 0 || origin.x.0 < 0 || origin.y.0 < 0 {
            return Err(GpuError::InvalidDimensions {
                width: w,
                height: h,
                max: self.max_texture_dim,
            });
        }
        let channels = match kind {
            AtlasTextureKind::Monochrome => 1_usize,
            AtlasTextureKind::Polychrome => 4_usize,
        };
        let Some(expected) = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(channels))
        else {
            return Err(GpuError::PixelBufferMismatch {
                expected: usize::MAX,
                actual: pixels.len(),
            });
        };
        if pixels.len() != expected {
            return Err(GpuError::PixelBufferMismatch {
                expected,
                actual: pixels.len(),
            });
        }
        self.pending_atlas_uploads.push(PendingAtlasUpload {
            kind,
            page,
            origin,
            size: tile_size,
            pixels: pixels.to_vec(),
        });
        self.flush_pending_uploads_only()
    }

    fn max_texture_dimension(&self) -> u32 {
        self.max_texture_dim
    }

    fn atlas_tile_count(&self) -> usize {
        self.atlases.total_tile_count()
    }

    fn live_texture_bytes(&self) -> usize {
        self.vram_budget.used_bytes() + total_live_mutable_texture_bytes()
    }

    fn completed_frame(&self) -> u64 {
        self.completed_frame.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{
        Background, ContentMask, Corners, Edges, Hsla, bounds, point, px, rgb, size,
    };
    use crate::gpu::{AtlasTextureId, AtlasTile};
    use crate::retained::{MutableTexture, RetainedGrid, TexturePlacement};

    fn sp_bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<ScaledPixels> {
        bounds(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(w), ScaledPixels(h)),
        )
    }

    #[test]
    fn metal_metallib_pipeline_render_draw_validation_frame() {
        assert!(SHADERS_METALLIB.len() > 64);
        assert_eq!(&SHADERS_METALLIB[..4], b"MTLB");

        let mut gpu = MetalGpu::new_offscreen(128, 96, 2.0).expect("offscreen MetalGpu");
        let clip = sp_bounds(0.0, 0.0, 128.0, 96.0);

        // Populate a glyph tile in MonochromeAtlas so glyph + grid draws sample real R8 data.
        let tile = gpu
            .atlases_mut()
            .monochrome
            .inner_mut()
            .insert_with_pixels(
                crate::gpu::atlas::AtlasGlyphKey::new(
                    crate::id::FontId::INVALID,
                    crate::platform::GlyphId(1),
                    [0, 0],
                    14.0,
                    2.0,
                ),
                1,
                size(DevicePixels(8), DevicePixels(16)),
                &[0xFF; 8 * 16],
            )
            .expect("mono tile");

        gpu.begin_frame(size(DevicePixels(128), DevicePixels(96)), 2.0);
        gpu.draw_quad(&QuadPrimitive {
            bounds: sp_bounds(4.0, 4.0, 60.0, 30.0),
            clip,
            corner_radii: Corners::all(ScaledPixels(4.0)),
            border_widths: Edges::all(ScaledPixels(1.0)),
            background: Background::from(rgb(0x224466)),
            border_color: Hsla::from(rgb(0x88aacc)),
            border_style: BorderStyle::Solid,
        });
        gpu.draw_underline(&UnderlinePrimitive {
            bounds: sp_bounds(4.0, 36.0, 40.0, 4.0),
            clip,
            color: Hsla::from(rgb(0xffaa00)),
            thickness: ScaledPixels(1.5),
            wavy: true,
        });
        gpu.draw_glyph(&GlyphPrimitive {
            bounds: sp_bounds(8.0, 8.0, 8.0, 16.0),
            clip,
            tile,
            color: Hsla::from(rgb(0xffffff)),
        });
        gpu.draw_path(&PathPrimitive {
            bounds: sp_bounds(70.0, 10.0, 20.0, 20.0),
            clip,
            vertices: vec![
                PathVertex {
                    position: point(ScaledPixels(70.0), ScaledPixels(10.0)),
                },
                PathVertex {
                    position: point(ScaledPixels(90.0), ScaledPixels(10.0)),
                },
                PathVertex {
                    position: point(ScaledPixels(80.0), ScaledPixels(30.0)),
                },
            ],
            color: Hsla::from(rgb(0x44cc88)),
        });
        gpu.end_frame();
        gpu.wait_idle();

        assert_eq!(gpu.frame_index(), 1);
        assert!(gpu.completed_frame() >= 1);
        let pixels = gpu.readback_offscreen_bgra().expect("readback");
        assert_eq!(pixels.len(), 128 * 96 * 4);
        assert!(pixels.iter().any(|&b| b != 0));
    }

    #[test]
    fn metal_staging_blit_rgba_texture_and_three_layer_upload() {
        let mut gpu = MetalGpu::new_offscreen(160, 120, 1.0).expect("offscreen MetalGpu");
        let budget = VramBudget::new(4 * 1024 * 1024);
        let mut tex = MutableTexture::create_rgba(&budget, 8, 8, &[0xCC_u8; 8 * 8 * 4])
            .expect("create MutableTexture");
        tex.update_region(2, 2, 4, 4, &[0xFF_u8; 4 * 4 * 4])
            .expect("update_region");

        let mut grid = RetainedGrid::new(2, 4);
        let cell = GridCellInstance {
            col: 0,
            row_slot: 0,
            glyph_rect: [0, 0, 0, 0],
            glyph_offset: [0, 0],
            fg_rgba: [255, 255, 255, 255],
            bg_rgba: [20, 40, 80, 255],
            flags: 1,
            reserved: 0,
        };
        grid.set_row(0, 1, &[cell; 4]);
        let clip = sp_bounds(0.0, 0.0, 160.0, 120.0);
        let placements = [
            TexturePlacement {
                texture: tex.handle(),
                layer: TextureLayer::BelowBackground,
                source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
                dest_bounds: bounds(point(px(0.0), px(0.0)), size(px(20.0), px(20.0))),
                clip: None,
            }
            .to_ref(1.0, clip),
            TexturePlacement {
                texture: tex.handle(),
                layer: TextureLayer::BelowText,
                source_uv: bounds(point(0.0, 0.0), size(0.5, 0.5)),
                dest_bounds: bounds(point(px(24.0), px(0.0)), size(px(20.0), px(20.0))),
                clip: None,
            }
            .to_ref(1.0, clip),
            TexturePlacement {
                texture: tex.handle(),
                layer: TextureLayer::AboveText,
                source_uv: bounds(point(0.25, 0.25), size(0.75, 0.75)),
                dest_bounds: bounds(point(px(48.0), px(0.0)), size(px(20.0), px(20.0))),
                clip: None,
            }
            .to_ref(1.0, clip),
        ];

        gpu.begin_frame(size(DevicePixels(160), DevicePixels(120)), 1.0);
        gpu.draw_retained_grid_surface(
            sp_bounds(0.0, 0.0, 32.0, 32.0),
            clip,
            size(ScaledPixels(8.0), ScaledPixels(16.0)),
            grid.row_slots(),
            grid.cells(),
            &grid.overflow_glyphs(),
            grid.decorations(),
            &placements,
        );
        gpu.end_frame();
        gpu.wait_idle();

        assert!(gpu.live_texture_bytes() >= 8 * 8 * 4);
        let pixels = gpu.readback_offscreen_bgra().expect("readback");
        assert!(pixels.iter().any(|&b| b != 0));
    }

    #[test]
    fn metal_texture_rejects_invalid_dimension_bounds_mismatch_oob_region() {
        let mut gpu = MetalGpu::new_offscreen(64, 64, 1.0).expect("offscreen MetalGpu");
        let max_dim = gpu.max_texture_dimension();
        assert_eq!(max_dim, MAX_TEXTURE_DIMENSION);

        assert!(gpu.create_texture(0, 4, &[]).is_err());
        assert!(gpu.create_texture(4, 0, &[]).is_err());
        assert!(gpu.create_texture(max_dim + 1, 1, &[]).is_err());
        assert!(gpu.create_texture(u32::MAX, 2, &[]).is_err());
        assert!(gpu.create_texture(4, 4, &[0_u8; 12]).is_err());

        let id = gpu
            .create_texture(4, 4, &[0x55_u8; 64])
            .expect("valid 4x4 texture");
        assert!(gpu.update_texture(id, 3, 0, 2, 1, &[0_u8; 8]).is_err());
        assert!(
            gpu.update_texture(id, u32::MAX, 0, 1, 1, &[0_u8; 4])
                .is_err()
        );
        assert!(gpu.update_texture(id, 0, 0, 2, 2, &[0_u8; 8]).is_err());
        assert!(gpu.update_texture(id, 1, 1, 2, 2, &[0x99_u8; 16]).is_ok());
    }

    #[test]
    fn metal_zero_area_quads_and_empty_degenerate_drawlists_safe() {
        let mut gpu = MetalGpu::new_offscreen(64, 64, 1.0).expect("offscreen MetalGpu");
        let zero_clip = sp_bounds(0.0, 0.0, 0.0, 0.0);
        let valid_clip = sp_bounds(0.0, 0.0, 64.0, 64.0);

        gpu.begin_frame(size(DevicePixels(64), DevicePixels(64)), 1.0);
        gpu.draw_quad(&QuadPrimitive {
            bounds: sp_bounds(10.0, 10.0, 0.0, 0.0),
            clip: valid_clip,
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
            background: Background::from(rgb(0xff0000)),
            border_color: Hsla::default(),
            border_style: BorderStyle::Solid,
        });
        gpu.draw_quad(&QuadPrimitive {
            bounds: sp_bounds(10.0, 10.0, 20.0, 20.0),
            clip: zero_clip,
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
            background: Background::from(rgb(0x00ff00)),
            border_color: Hsla::default(),
            border_style: BorderStyle::Solid,
        });
        gpu.draw_path(&PathPrimitive {
            bounds: sp_bounds(0.0, 0.0, 0.0, 0.0),
            clip: valid_clip,
            vertices: Vec::new(),
            color: Hsla::default(),
        });
        gpu.draw_retained_grid_surface(
            sp_bounds(0.0, 0.0, 0.0, 0.0),
            valid_clip,
            size(ScaledPixels(8.0), ScaledPixels(16.0)),
            &[],
            &[],
            &[],
            &[],
            &[],
        );
        gpu.end_frame();
        gpu.wait_idle();
        assert_eq!(gpu.frame_index(), 1);
    }

    #[test]
    fn metal_shader_oob_atlas_page_and_col_span_clamp_validation() {
        let mut gpu = MetalGpu::new_offscreen(96, 48, 1.0).expect("offscreen MetalGpu");
        let clip = sp_bounds(0.0, 0.0, 96.0, 48.0);

        // Row with an out-of-bounds atlas_page (250) and col_span = 3 (clamped cleanly in shader),
        // plus an out-of-bounds glyph tile reference.
        let oob_cell = GridCellInstance {
            col: 0,
            row_slot: 0,
            glyph_rect: [0, 0, 8, 16],
            glyph_offset: [0, 0],
            fg_rgba: [255, 255, 255, 255],
            bg_rgba: [30, 30, 30, 255],
            flags: 250_u32 | (3_u32 << 8),
            reserved: 0,
        };
        let wide_cell = GridCellInstance {
            col: 1,
            row_slot: 0,
            glyph_rect: [0, 0, 12, 16],
            glyph_offset: [0, 0],
            fg_rgba: [200, 220, 255, 255],
            bg_rgba: [10, 20, 30, 255],
            flags: 2_u32 << 8,
            reserved: 0,
        };
        let overflow = OverflowGlyph {
            row_slot: 0,
            col: 0,
            glyph_rect: [0, 0, 8, 16],
            glyph_offset: [0, 0],
            fg_rgba: [255, 200, 100, 255],
            flags: 251_u32 | (3_u32 << 8),
            reserved: 0,
        };
        let deco = GridDecorationInstance {
            bounds: [0.0, 14.0, 16.0, 2.0],
            color_rgba: [255, 120, 80, 255],
            kind: 2,
        };

        gpu.begin_frame(size(DevicePixels(96), DevicePixels(48)), 1.0);
        gpu.draw_glyph(&GlyphPrimitive {
            bounds: sp_bounds(0.0, 0.0, 12.0, 16.0),
            clip,
            tile: AtlasTile {
                texture_id: AtlasTextureId {
                    index: 99,
                    kind: AtlasTextureKind::Monochrome,
                },
                tile_id: 1,
                padding: 0,
                bounds: Bounds::new(
                    point(DevicePixels(0), DevicePixels(0)),
                    size(DevicePixels(8), DevicePixels(16)),
                ),
            },
            color: Hsla::from(rgb(0xffffff)),
        });
        gpu.draw_retained_grid_surface(
            sp_bounds(0.0, 0.0, 16.0, 16.0),
            clip,
            size(ScaledPixels(8.0), ScaledPixels(16.0)),
            &[0],
            &[oob_cell, wide_cell],
            &[overflow],
            &[deco],
            &[],
        );
        gpu.end_frame();
        gpu.wait_idle();

        // Also assert that all 5 shader sources carry explicit bounds-check constructs.
        let shaders = [
            include_str!("shaders/quad.metal"),
            include_str!("shaders/glyph.metal"),
            include_str!("shaders/sprite.metal"),
            include_str!("shaders/path.metal"),
            include_str!("shaders/grid.metal"),
        ];
        for src in shaders {
            assert!(src.contains("if (") || src.contains("clamp(") || src.contains("min("));
        }
        assert!(shaders[4].contains("atlas_page"));
        assert!(shaders[4].contains("col_span"));
        let _unused = ContentMask { bounds: clip };
    }

    #[test]
    fn metal_teardown_retire_drain_releases_vram_cleanly() {
        let mut gpu = MetalGpu::new_offscreen(64, 64, 1.0).expect("offscreen MetalGpu");
        let id = gpu
            .create_texture(16, 16, &[0xAB_u8; 16 * 16 * 4])
            .expect("create 16x16 texture");
        let expected_bytes = 16 * 16 * 4;
        assert!(gpu.live_texture_bytes() >= expected_bytes);

        gpu.retire_texture(id);
        assert_eq!(gpu.pending_retirement_count(), 1);
        assert!(gpu.live_texture_bytes() >= expected_bytes);

        gpu.begin_frame(size(DevicePixels(64), DevicePixels(64)), 1.0);
        gpu.end_frame();
        gpu.wait_idle();

        assert_eq!(gpu.pending_retirement_count(), 0);
        drop(gpu);
    }

    #[test]
    fn metal_multi_instance_retires_dropped_mutable_textures() {
        let mut gpu_a = MetalGpu::new_offscreen(64, 64, 1.0).expect("offscreen MetalGpu A");
        let mut gpu_b = MetalGpu::new_offscreen(64, 64, 1.0).expect("offscreen MetalGpu B");
        let budget = VramBudget::new(4 * 1024 * 1024);

        let tex_a = MutableTexture::create_rgba(&budget, 4, 4, &[0x11_u8; 4 * 4 * 4])
            .expect("create tex_a");
        let tex_b = MutableTexture::create_rgba(&budget, 4, 4, &[0x22_u8; 4 * 4 * 4])
            .expect("create tex_b");
        let tex_shared = MutableTexture::create_rgba(&budget, 4, 4, &[0x33_u8; 4 * 4 * 4])
            .expect("create tex_shared");

        let tex_a_id = tex_a.handle();
        let tex_b_id = tex_b.handle();
        let tex_shared_id = tex_shared.handle();
        let owned_b_id = gpu_b
            .create_texture(4, 4, &[0x44_u8; 4 * 4 * 4])
            .expect("owned texture on gpu_b");

        let clip = sp_bounds(0.0, 0.0, 64.0, 64.0);
        let sprite_bounds = sp_bounds(0.0, 0.0, 16.0, 16.0);
        let uv = bounds(point(0.0, 0.0), size(1.0, 1.0));

        // Frame 1 on both GPUs: gpu_a caches tex_a + tex_shared, gpu_b caches tex_b + tex_shared.
        gpu_a.begin_frame(size(DevicePixels(64), DevicePixels(64)), 1.0);
        gpu_a.draw_sprite(&SpritePrimitive {
            bounds: sprite_bounds,
            clip,
            texture: tex_a_id,
            source_uv: uv,
            opacity: 1.0,
        });
        gpu_a.draw_sprite(&SpritePrimitive {
            bounds: sprite_bounds,
            clip,
            texture: tex_shared_id,
            source_uv: uv,
            opacity: 1.0,
        });
        gpu_a.end_frame();
        gpu_a.wait_idle();

        gpu_b.begin_frame(size(DevicePixels(64), DevicePixels(64)), 1.0);
        gpu_b.draw_sprite(&SpritePrimitive {
            bounds: sprite_bounds,
            clip,
            texture: tex_b_id,
            source_uv: uv,
            opacity: 1.0,
        });
        gpu_b.draw_sprite(&SpritePrimitive {
            bounds: sprite_bounds,
            clip,
            texture: tex_shared_id,
            source_uv: uv,
            opacity: 1.0,
        });
        gpu_b.end_frame();
        gpu_b.wait_idle();

        assert!(gpu_a.textures.contains_key(&tex_a_id));
        assert!(gpu_a.textures.contains_key(&tex_shared_id));
        assert!(gpu_b.textures.contains_key(&tex_b_id));
        assert!(gpu_b.textures.contains_key(&tex_shared_id));
        assert!(gpu_b.textures.contains_key(&owned_b_id));

        // Drop tex_a and tex_shared; gpu_b submits first and drains RETIRED_MUTABLE_TEXTURES.
        drop(tex_a);
        drop(tex_shared);

        gpu_b.begin_frame(size(DevicePixels(64), DevicePixels(64)), 1.0);
        gpu_b.end_frame();
        gpu_b.wait_idle();

        assert!(gpu_b.textures.contains_key(&tex_b_id));
        assert!(gpu_b.textures.contains_key(&owned_b_id));
        assert!(!gpu_b.textures.contains_key(&tex_shared_id));

        // Now gpu_a submits when RETIRED_MUTABLE_TEXTURES is already empty:
        // non-destructive liveness check must still retire tex_a and tex_shared.
        gpu_a.begin_frame(size(DevicePixels(64), DevicePixels(64)), 1.0);
        gpu_a.end_frame();
        gpu_a.wait_idle();

        assert!(!gpu_a.textures.contains_key(&tex_a_id));
        assert!(!gpu_a.textures.contains_key(&tex_shared_id));
        assert_eq!(gpu_a.pending_retirement_count(), 0);
        assert!(is_mutable_texture_live(tex_b_id));
        drop(tex_b);
    }

    #[test]
    fn metal_create_update_texture_plus_atlas_and_mutable_same_frame_preserves_pixels() {
        let mut gpu = MetalGpu::new_offscreen(32, 16, 1.0).expect("offscreen MetalGpu");
        let budget = VramBudget::new(4 * 1024 * 1024);

        let mut red_rgba = Vec::with_capacity(16 * 16 * 4);
        for _ in 0..(16 * 16) {
            red_rgba.extend_from_slice(&[255, 0, 0, 255]);
        }
        let mut green_rgba = Vec::with_capacity(8 * 16 * 4);
        for _ in 0..(8 * 16) {
            green_rgba.extend_from_slice(&[0, 255, 0, 255]);
        }
        let mut blue_rgba = Vec::with_capacity(16 * 16 * 4);
        for _ in 0..(16 * 16) {
            blue_rgba.extend_from_slice(&[0, 0, 255, 255]);
        }

        let tex_b = gpu
            .create_texture(16, 16, &red_rgba)
            .expect("create red tex");
        let mut tex_m =
            MutableTexture::create_rgba(&budget, 16, 16, &blue_rgba).expect("create blue mutable");

        let clip = sp_bounds(0.0, 0.0, 32.0, 16.0);
        let uv = bounds(point(0.0, 0.0), size(1.0, 1.0));

        // Submit > MAX_FRAMES_IN_FLIGHT (6 frames) without wait_idle() between frames,
        // combining create_texture / update_texture, atlas upload, and MutableTexture in each frame.
        for frame in 1_u64..=6 {
            gpu.update_texture(tex_b, 8, 0, 8, 16, &green_rgba)
                .expect("update green half");
            tex_m
                .update_region(0, 0, 16, 16, &blue_rgba)
                .expect("update mutable blue");
            gpu.atlases_mut()
                .monochrome
                .inner_mut()
                .insert_with_pixels(
                    crate::gpu::atlas::AtlasGlyphKey::new(
                        crate::id::FontId::INVALID,
                        crate::platform::GlyphId(frame as u32),
                        [0, 0],
                        14.0,
                        1.0,
                    ),
                    frame,
                    size(DevicePixels(8), DevicePixels(8)),
                    &[0x00; 8 * 8],
                )
                .expect("atlas upload in same frame");

            gpu.begin_frame(size(DevicePixels(32), DevicePixels(16)), 1.0);
            gpu.draw_sprite(&SpritePrimitive {
                bounds: sp_bounds(0.0, 0.0, 16.0, 16.0),
                clip,
                texture: tex_b,
                source_uv: uv,
                opacity: 1.0,
            });
            gpu.draw_sprite(&SpritePrimitive {
                bounds: sp_bounds(16.0, 0.0, 16.0, 16.0),
                clip,
                texture: tex_m.handle(),
                source_uv: uv,
                opacity: 1.0,
            });
            gpu.end_frame();
        }

        let bgra = gpu.readback_offscreen_bgra().expect("readback");
        let px_at = |x: usize, y: usize| -> [u8; 4] {
            let idx = (y * 32 + x) * 4;
            [bgra[idx], bgra[idx + 1], bgra[idx + 2], bgra[idx + 3]]
        };
        assert_eq!(px_at(3, 8), [0, 0, 255, 255]); // Red in BGRA
        assert_eq!(px_at(12, 8), [0, 255, 0, 255]); // Green in BGRA
        assert_eq!(px_at(24, 8), [255, 0, 0, 255]); // Blue in BGRA
    }

    #[test]
    fn metal_texture_id_never_collides_with_mutable_texture() {
        let mut gpu = MetalGpu::new_offscreen(32, 16, 1.0).expect("offscreen MetalGpu");
        let mut gpu2 = MetalGpu::new_offscreen(16, 16, 1.0).expect("offscreen MetalGpu 2");
        let budget = VramBudget::new(4 * 1024 * 1024);

        let mut red_rgba = Vec::with_capacity(4 * 4 * 4);
        let mut blue_rgba = Vec::with_capacity(4 * 4 * 4);
        for _ in 0..(4 * 4) {
            red_rgba.extend_from_slice(&[255, 0, 0, 255]);
            blue_rgba.extend_from_slice(&[0, 0, 255, 255]);
        }

        let mut tex_m = MutableTexture::create_rgba(&budget, 4, 4, &red_rgba).expect("mutable red");
        let tex_b = gpu.create_texture(4, 4, &blue_rgba).expect("backend blue");
        let tex_b2 = gpu2
            .create_texture(4, 4, &[0x33; 4 * 4 * 4])
            .expect("backend 2");

        assert_ne!(tex_m.handle(), tex_b);
        assert_ne!(tex_b, tex_b2);
        assert_ne!(tex_m.handle(), tex_b2);
        assert!(
            gpu.update_texture(tex_m.handle(), 0, 0, 4, 4, &blue_rgba)
                .is_err()
        );

        let clip = sp_bounds(0.0, 0.0, 32.0, 16.0);
        let uv = bounds(point(0.0, 0.0), size(1.0, 1.0));
        gpu.begin_frame(size(DevicePixels(32), DevicePixels(16)), 1.0);
        gpu.draw_sprite(&SpritePrimitive {
            bounds: sp_bounds(0.0, 0.0, 16.0, 16.0),
            clip,
            texture: tex_m.handle(),
            source_uv: uv,
            opacity: 1.0,
        });
        gpu.draw_sprite(&SpritePrimitive {
            bounds: sp_bounds(16.0, 0.0, 16.0, 16.0),
            clip,
            texture: tex_b,
            source_uv: uv,
            opacity: 1.0,
        });
        gpu.end_frame();

        // Update both independently and reject MutableTexture IDs in update_texture.
        assert!(
            gpu.update_texture(tex_m.handle(), 0, 0, 4, 4, &blue_rgba)
                .is_err()
        );
        tex_m
            .update_region(0, 0, 4, 4, &red_rgba)
            .expect("mutable update_region");
        gpu.update_texture(tex_b, 0, 0, 4, 4, &blue_rgba)
            .expect("backend update_texture");

        let bgra = gpu.readback_offscreen_bgra().expect("readback");
        let px_at = |x: usize, y: usize| -> [u8; 4] {
            let idx = (y * 32 + x) * 4;
            [bgra[idx], bgra[idx + 1], bgra[idx + 2], bgra[idx + 3]]
        };
        assert_eq!(px_at(8, 8), [0, 0, 255, 255]); // tex_m = Red
        assert_eq!(px_at(24, 8), [255, 0, 0, 255]); // tex_b = Blue

        // Dropping tex_m must not affect tex_b.
        drop(tex_m);
        gpu.begin_frame(size(DevicePixels(32), DevicePixels(16)), 1.0);
        gpu.draw_sprite(&SpritePrimitive {
            bounds: sp_bounds(16.0, 0.0, 16.0, 16.0),
            clip,
            texture: tex_b,
            source_uv: uv,
            opacity: 1.0,
        });
        gpu.end_frame();
        assert!(gpu.textures.contains_key(&tex_b));
        let bgra2 = gpu.readback_offscreen_bgra().expect("readback 2");
        let idx = (8 * 32 + 24) * 4;
        assert_eq!(
            [bgra2[idx], bgra2[idx + 1], bgra2[idx + 2], bgra2[idx + 3]],
            [255, 0, 0, 255]
        );
    }

    #[test]
    fn metal_nan_and_inf_primitives_safely_ignored_without_validation_errors() {
        let mut gpu = MetalGpu::new_offscreen(64, 64, f32::NAN).expect("offscreen MetalGpu");
        gpu.resize_target(64, 64, f32::INFINITY)
            .expect("resize with inf scale");
        let tex_id = gpu
            .create_texture(4, 4, &[0xFF; 4 * 4 * 4])
            .expect("create tex");
        let clip = sp_bounds(0.0, 0.0, 64.0, 64.0);

        gpu.begin_frame(size(DevicePixels(64), DevicePixels(64)), f32::NAN);
        gpu.draw_quad(&QuadPrimitive {
            bounds: sp_bounds(f32::NAN, 0.0, 10.0, 10.0),
            clip,
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
            background: Background::from(rgb(0xff0000)),
            border_color: Hsla::default(),
            border_style: BorderStyle::Solid,
        });
        gpu.draw_quad(&QuadPrimitive {
            bounds: sp_bounds(0.0, 0.0, f32::INFINITY, 10.0),
            clip,
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
            background: Background::from(rgb(0x00ff00)),
            border_color: Hsla::default(),
            border_style: BorderStyle::Solid,
        });
        gpu.draw_underline(&UnderlinePrimitive {
            bounds: sp_bounds(0.0, 0.0, 20.0, f32::NAN),
            clip,
            color: Hsla::from(rgb(0xffffff)),
            thickness: ScaledPixels(f32::NAN),
            wavy: false,
        });
        gpu.draw_glyph(&GlyphPrimitive {
            bounds: sp_bounds(f32::INFINITY, 0.0, 8.0, 16.0),
            clip,
            tile: AtlasTile {
                texture_id: AtlasTextureId {
                    index: 0,
                    kind: AtlasTextureKind::Monochrome,
                },
                tile_id: 1,
                padding: 0,
                bounds: Bounds::new(
                    point(DevicePixels(0), DevicePixels(0)),
                    size(DevicePixels(8), DevicePixels(16)),
                ),
            },
            color: Hsla::from(rgb(0xffffff)),
        });
        gpu.draw_sprite(&SpritePrimitive {
            bounds: sp_bounds(0.0, 0.0, 16.0, 16.0),
            clip,
            texture: tex_id,
            source_uv: bounds(point(f32::NAN, 0.0), size(f32::INFINITY, 1.0)),
            opacity: f32::NAN,
        });
        gpu.draw_sprite(&SpritePrimitive {
            bounds: sp_bounds(f32::NAN, 0.0, 16.0, 16.0),
            clip,
            texture: tex_id,
            source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
            opacity: 1.0,
        });
        gpu.draw_path(&PathPrimitive {
            bounds: clip,
            clip,
            vertices: vec![
                PathVertex {
                    position: point(ScaledPixels(0.0), ScaledPixels(0.0)),
                },
                PathVertex {
                    position: point(ScaledPixels(f32::NAN), ScaledPixels(10.0)),
                },
                PathVertex {
                    position: point(ScaledPixels(10.0), ScaledPixels(10.0)),
                },
            ],
            color: Hsla::from(rgb(0x00ff00)),
        });
        gpu.draw_retained_grid_surface(
            sp_bounds(f32::NAN, 0.0, 16.0, 16.0),
            clip,
            size(ScaledPixels(f32::INFINITY), ScaledPixels(16.0)),
            &[0],
            &[GridCellInstance::default()],
            &[],
            &[
                GridDecorationInstance {
                    bounds: [f32::NAN, 0.0, 8.0, 2.0],
                    color_rgba: [255, 255, 255, 255],
                    kind: 0,
                },
                GridDecorationInstance {
                    bounds: [0.0, 4.0, 8.0, 2.0],
                    color_rgba: [255, 0, 0, 255],
                    kind: 0,
                },
            ],
            &[],
        );
        gpu.end_frame();
        gpu.wait_idle();
        let bgra = gpu.readback_offscreen_bgra().expect("readback");
        assert_eq!(bgra.len(), 64 * 64 * 4);
    }

    #[test]
    fn metal_submit_frame_layer_without_drawable_preserves_pending_uploads() {
        let layer = CAMetalLayer::new();
        let mut gpu =
            MetalGpu::new_for_layer(layer.clone(), size(DevicePixels(16), DevicePixels(16)), 1.0)
                .expect("layer MetalGpu");
        let tex_id = gpu
            .create_texture(4, 4, &[0xAA; 4 * 4 * 4])
            .expect("create_texture");
        let budget = VramBudget::new(4096);
        let mutable =
            MutableTexture::create_rgba(&budget, 4, 4, &[0xBB; 4 * 4 * 4]).expect("mutable");
        gpu.atlases_mut()
            .monochrome
            .inner_mut()
            .insert_with_pixels(
                crate::gpu::atlas::AtlasGlyphKey::new(
                    crate::id::FontId::INVALID,
                    crate::platform::GlyphId(7),
                    [0, 0],
                    14.0,
                    1.0,
                ),
                1,
                size(DevicePixels(4), DevicePixels(4)),
                &[0xCC; 16],
            )
            .expect("atlas tile");

        gpu.begin_frame(size(DevicePixels(16), DevicePixels(16)), 1.0);
        gpu.draw_sprite(&SpritePrimitive {
            bounds: sp_bounds(0.0, 0.0, 4.0, 4.0),
            clip: sp_bounds(0.0, 0.0, 16.0, 16.0),
            texture: mutable.handle(),
            source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
            opacity: 1.0,
        });
        // Force CAMetalLayer::nextDrawable() to return None (e.g., transient unattached/no-device state).
        layer.setDevice(None);
        assert!(layer.nextDrawable().is_none());
        gpu.end_frame();

        // Pending uploads and mutable texture synced_generation must be preserved, and semaphore not leaked.
        assert_eq!(gpu.frame_index(), 0);
        assert_eq!(gpu.pending_texture_uploads.len(), 1);
        assert!(!gpu.textures.contains_key(&mutable.handle()));
        gpu.wait_idle();

        // Restoring device and flushing/submitting preserves and uploads both pending textures and atlas tiles,
        // and a subsequent frame syncs the MutableTexture cleanly without semaphore deadlock.
        layer.setDevice(Some(&gpu.device));
        gpu.flush_pending_uploads_only()
            .expect("flush preserved uploads");
        gpu.wait_idle();
        assert_eq!(gpu.frame_index(), 1);
        assert!(gpu.pending_texture_uploads.is_empty());
        assert!(gpu.textures.contains_key(&tex_id));

        gpu.begin_frame(size(DevicePixels(16), DevicePixels(16)), 1.0);
        gpu.draw_sprite(&SpritePrimitive {
            bounds: sp_bounds(0.0, 0.0, 4.0, 4.0),
            clip: sp_bounds(0.0, 0.0, 16.0, 16.0),
            texture: mutable.handle(),
            source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
            opacity: 1.0,
        });
        gpu.end_frame();
        gpu.wait_idle();
        assert_eq!(gpu.frame_index(), 2);
        assert!(gpu.textures.contains_key(&mutable.handle()));
    }

    #[test]
    fn metal_srgb_colors_round_trip_accurately_without_double_gamma() {
        let mut gpu = MetalGpu::new_offscreen(64, 32, 1.0).expect("offscreen MetalGpu");
        let clip = sp_bounds(0.0, 0.0, 64.0, 32.0);

        // Draw opaque sRGB quad (0x40, 0x80, 0xC0) on left, path (0x80, 0x40, 0x20) in middle,
        // and grid cell bg (0x30, 0x70, 0xB0) on right.
        let mut grid = RetainedGrid::new(1, 1);
        let cell = GridCellInstance {
            col: 0,
            row_slot: 0,
            glyph_rect: [0, 0, 0, 0],
            glyph_offset: [0, 0],
            fg_rgba: [255, 255, 255, 255],
            bg_rgba: [0x30, 0x70, 0xB0, 0xFF],
            flags: 0,
            reserved: 0,
        };
        grid.set_row(0, 1, &[cell]);

        gpu.begin_frame(size(DevicePixels(64), DevicePixels(32)), 1.0);
        gpu.draw_quad(&QuadPrimitive {
            bounds: sp_bounds(0.0, 0.0, 16.0, 32.0),
            clip,
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
            background: Background::from(rgb(0x4080C0)),
            border_color: Hsla::default(),
            border_style: BorderStyle::Solid,
        });
        gpu.draw_path(&PathPrimitive {
            bounds: sp_bounds(16.0, 0.0, 16.0, 32.0),
            clip,
            vertices: vec![
                PathVertex {
                    position: point(ScaledPixels(16.0), ScaledPixels(0.0)),
                },
                PathVertex {
                    position: point(ScaledPixels(32.0), ScaledPixels(0.0)),
                },
                PathVertex {
                    position: point(ScaledPixels(32.0), ScaledPixels(32.0)),
                },
                PathVertex {
                    position: point(ScaledPixels(16.0), ScaledPixels(0.0)),
                },
                PathVertex {
                    position: point(ScaledPixels(32.0), ScaledPixels(32.0)),
                },
                PathVertex {
                    position: point(ScaledPixels(16.0), ScaledPixels(32.0)),
                },
            ],
            color: Hsla::from(rgb(0x804020)),
        });
        gpu.draw_retained_grid_surface(
            sp_bounds(32.0, 0.0, 16.0, 32.0),
            clip,
            size(ScaledPixels(16.0), ScaledPixels(32.0)),
            grid.row_slots(),
            grid.cells(),
            &[],
            &[],
            &[],
        );
        gpu.end_frame();
        gpu.wait_idle();

        let bgra = gpu.readback_offscreen_bgra().expect("readback");
        let px_at = |x: usize, y: usize| -> [u8; 4] {
            let idx = (y * 64 + x) * 4;
            [bgra[idx], bgra[idx + 1], bgra[idx + 2], bgra[idx + 3]]
        };
        let assert_bgra_near = |actual: [u8; 4], expected_rgb: [u8; 3]| {
            let expected_bgra = [expected_rgb[2], expected_rgb[1], expected_rgb[0], 255];
            for ch in 0..4 {
                assert!(
                    actual[ch].abs_diff(expected_bgra[ch]) <= 1,
                    "channel {ch}: got {:?}, expected {:?}",
                    actual,
                    expected_bgra
                );
            }
        };
        assert_bgra_near(px_at(8, 16), [0x40, 0x80, 0xC0]);
        assert_bgra_near(px_at(24, 16), [0x80, 0x40, 0x20]);
        assert_bgra_near(px_at(40, 16), [0x30, 0x70, 0xB0]);
    }

    #[test]
    fn metal_premultiplied_alpha_blending_and_completed_frame_trait() {
        let mut gpu = MetalGpu::new_offscreen(48, 16, 1.0).expect("offscreen MetalGpu");
        let clip = sp_bounds(0.0, 0.0, 48.0, 16.0);

        // Straight-alpha 50% red sprite texture.
        let mut red_half = Vec::with_capacity(4 * 4 * 4);
        for _ in 0..(4 * 4) {
            red_half.extend_from_slice(&[255, 0, 0, 128]);
        }
        let sprite_tex = gpu
            .create_texture(4, 4, &red_half)
            .expect("create 50% alpha red sprite");

        // Premultiplied polychrome emoji tile (CoreGraphics premul: 50% red = (188, 0, 0, 128) in sRGB).
        let mut poly_pixels = Vec::with_capacity(8 * 8 * 4);
        for _ in 0..(8 * 8) {
            poly_pixels.extend_from_slice(&[188, 0, 0, 128]);
        }
        let poly_tile = gpu
            .atlases_mut()
            .polychrome
            .inner_mut()
            .insert_with_pixels(
                crate::gpu::atlas::AtlasGlyphKey::new(
                    crate::id::FontId::INVALID,
                    crate::platform::GlyphId(42),
                    [0, 0],
                    14.0,
                    1.0,
                ),
                1,
                size(DevicePixels(8), DevicePixels(8)),
                &poly_pixels,
            )
            .expect("poly tile");

        gpu.begin_frame(size(DevicePixels(48), DevicePixels(16)), 1.0);
        // Opaque blue backdrop across entire target.
        gpu.draw_quad(&QuadPrimitive {
            bounds: clip,
            clip,
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
            background: Background::from(rgb(0x0000FF)),
            border_color: Hsla::default(),
            border_style: BorderStyle::Solid,
        });
        // Left: 50% alpha red quad over blue.
        let mut red_50 = Hsla::from(rgb(0xFF0000));
        red_50.a = 0.5;
        gpu.draw_quad(&QuadPrimitive {
            bounds: sp_bounds(0.0, 0.0, 16.0, 16.0),
            clip,
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
            background: Background::from(red_50),
            border_color: Hsla::default(),
            border_style: BorderStyle::Solid,
        });
        // Middle: 50% alpha straight-alpha red sprite over blue.
        gpu.draw_sprite(&SpritePrimitive {
            bounds: sp_bounds(16.0, 0.0, 16.0, 16.0),
            clip,
            texture: sprite_tex,
            source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
            opacity: 1.0,
        });
        // Right: premultiplied polychrome glyph tile over blue.
        gpu.draw_glyph(&GlyphPrimitive {
            bounds: sp_bounds(32.0, 0.0, 16.0, 16.0),
            clip,
            tile: poly_tile,
            color: Hsla::from(rgb(0xFFFFFF)),
        });
        gpu.end_frame();
        gpu.wait_idle();

        // Verify GpuBackend::completed_frame trait method reflects real GPU completion.
        let backend: &dyn GpuBackend = &gpu;
        assert!(backend.completed_frame() >= 1);

        let bgra = gpu.readback_offscreen_bgra().expect("readback");
        let px_at = |x: usize, y: usize| -> [u8; 4] {
            let idx = (y * 48 + x) * 4;
            [bgra[idx], bgra[idx + 1], bgra[idx + 2], bgra[idx + 3]]
        };
        // In linear space, 0.5 * 1.0 = 0.5 -> sRGB ~188 for both R and B channels.
        let left = px_at(8, 8);
        assert!(left[2].abs_diff(188) <= 3, "left R={}", left[2]);
        assert!(left[0].abs_diff(188) <= 3, "left B={}", left[0]);
        assert_eq!(left[3], 255);

        let mid = px_at(24, 8);
        assert!(mid[2].abs_diff(188) <= 3, "mid R={}", mid[2]);
        assert!(mid[0].abs_diff(188) <= 3, "mid B={}", mid[0]);
        assert_eq!(mid[3], 255);

        let right = px_at(40, 8);
        assert!(right[2].abs_diff(188) <= 3, "right R={}", right[2]);
        assert!(right[0].abs_diff(188) <= 3, "right B={}", right[0]);
        assert_eq!(right[3], 255);
    }

    #[test]
    fn shadow_renders_soft_gaussian_falloff() {
        let mut gpu = MetalGpu::new_offscreen(64, 64, 1.0).expect("MetalGpu::new_offscreen");
        let clip = sp_bounds(0.0, 0.0, 64.0, 64.0);

        gpu.begin_frame(Size::new(DevicePixels(64), DevicePixels(64)), 1.0);
        gpu.draw_shadow(&ShadowPrimitive {
            bounds: sp_bounds(20.0, 20.0, 24.0, 24.0),
            clip,
            corner_radii: Corners::all(ScaledPixels(4.0)),
            color: Hsla::from(rgb(0x000000)),
            blur_radius: ScaledPixels(4.0),
        });
        gpu.end_frame();
        gpu.wait_idle();

        let bgra = gpu.readback_offscreen_bgra().expect("readback");
        let alpha_at = |x: usize, y: usize| -> u8 { bgra[(y * 64 + x) * 4 + 3] };

        let center = alpha_at(32, 32);
        let edge = alpha_at(44, 32);
        let halo = alpha_at(47, 32);
        let far = alpha_at(62, 32);

        assert!(
            center >= 245,
            "center alpha should be near-opaque: {center}"
        );
        assert!(
            edge > 80 && edge < 180,
            "edge alpha should be ~50% Gaussian falloff: {edge}"
        );
        assert!(
            halo > 10 && halo < edge,
            "halo outside box should decay smoothly: halo={halo}, edge={edge}"
        );
        assert_eq!(far, 0, "far pixel outside 3*sigma must be transparent");
    }

    #[test]
    fn metal_uniform_and_instance_struct_sizes_match_shaders() {
        assert_eq!(std::mem::size_of::<MetalFrameUniforms>(), 64);
        assert_eq!(std::mem::size_of::<MetalQuadInstance>(), 152);
        assert_eq!(std::mem::size_of::<MetalUnderlineInstance>(), 56);
        assert_eq!(std::mem::size_of::<MetalShadowInstance>(), 80);
        assert_eq!(std::mem::size_of::<MetalGlyphInstance>(), 72);
        assert_eq!(std::mem::size_of::<MetalSpriteInstance>(), 72);
    }

    #[test]
    fn metal_retained_grid_persistent_buffer_dirty_row_uploads_and_scroll() {
        let rows = 8_usize;
        let cols = 10_usize;
        let cell_w = 8.0_f32;
        let cell_h = 8.0_f32;
        let width = (cols as u32) * 8;
        let height = (rows as u32) * 8;
        let mut gpu = MetalGpu::new_offscreen(width, height, 1.0).expect("offscreen MetalGpu");
        let clip = sp_bounds(0.0, 0.0, width as f32, height as f32);
        let grid_bounds = clip;
        let cell_size = size(ScaledPixels(cell_w), ScaledPixels(cell_h));

        let make_solid_row = |bg_rgba: [u8; 4]| -> Vec<GridCellInstance> {
            (0..cols)
                .map(|c| GridCellInstance {
                    col: c as u16,
                    row_slot: 0,
                    glyph_rect: [0, 0, 0, 0],
                    glyph_offset: [0, 0],
                    fg_rgba: [255, 255, 255, 255],
                    bg_rgba,
                    flags: 0,
                    reserved: 0,
                })
                .collect()
        };

        let mut grid = RetainedGrid::new(rows, cols);
        for r in 0..rows {
            // Distinct blue shade per initial row.
            grid.set_row(r, (r as u64) + 1, &make_solid_row([0, 0, 200, 255]));
        }

        let full_bytes = rows * cols * std::mem::size_of::<GridCellInstance>();
        let one_row_bytes = cols * std::mem::size_of::<GridCellInstance>();

        // Frame 1: initial full upload + 1 persistent buffer allocation.
        gpu.begin_frame(
            size(DevicePixels(width as i32), DevicePixels(height as i32)),
            1.0,
        );
        gpu.draw_retained_grid_retained(
            grid.id(),
            grid_bounds,
            clip,
            cell_size,
            grid.row_slots(),
            grid.cells(),
            grid.slot_generations(),
            &[],
            &[],
            &[],
        );
        gpu.end_frame();
        gpu.wait_idle();
        assert_eq!(gpu.last_frame_grid_upload_bytes(), full_bytes);
        assert_eq!(gpu.last_frame_grid_buffer_allocs(), 1);

        // Frame 2: 1-row edit uploads O(1 row) bytes and 0 buffer allocations.
        grid.clear_dirty();
        grid.set_row(2, 100, &make_solid_row([255, 0, 0, 255]));
        assert_eq!(grid.dirty_row_indices(), vec![2]);
        gpu.begin_frame(
            size(DevicePixels(width as i32), DevicePixels(height as i32)),
            1.0,
        );
        gpu.draw_retained_grid_retained(
            grid.id(),
            grid_bounds,
            clip,
            cell_size,
            grid.row_slots(),
            grid.cells(),
            grid.slot_generations(),
            &[],
            &[],
            &[],
        );
        gpu.end_frame();
        gpu.wait_idle();
        assert_eq!(gpu.last_frame_grid_upload_bytes(), one_row_bytes);
        assert!(gpu.last_frame_grid_upload_bytes() < full_bytes);
        assert_eq!(gpu.last_frame_grid_buffer_allocs(), 0);

        let bgra2 = gpu.readback_offscreen_bgra().expect("readback frame 2");
        let px_at = |buf: &[u8], x: usize, y: usize| -> [u8; 4] {
            let idx = (y * (width as usize) + x) * 4;
            [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
        };
        // Row 2 (y=20) should be red (BGRA = [0, 0, 255, 255]), row 0 (y=4) still blue.
        assert_eq!(px_at(&bgra2, 4, 20), [0, 0, 255, 255]);
        assert!(px_at(&bgra2, 4, 4)[0] >= 195);
        assert_eq!(px_at(&bgra2, 4, 4)[2], 0);

        // Frame 3: 1-line scroll up + populate new bottom row -> uploads only 1 row.
        grid.clear_dirty();
        grid.scroll_up(1);
        grid.set_row(rows - 1, 200, &make_solid_row([0, 255, 0, 255]));
        assert_eq!(grid.dirty_row_indices(), vec![rows - 1]);
        gpu.begin_frame(
            size(DevicePixels(width as i32), DevicePixels(height as i32)),
            1.0,
        );
        gpu.draw_retained_grid_retained(
            grid.id(),
            grid_bounds,
            clip,
            cell_size,
            grid.row_slots(),
            grid.cells(),
            grid.slot_generations(),
            &[],
            &[],
            &[],
        );
        gpu.end_frame();
        gpu.wait_idle();
        assert_eq!(gpu.last_frame_grid_upload_bytes(), one_row_bytes);
        assert_eq!(gpu.last_frame_grid_buffer_allocs(), 0);

        let bgra3 = gpu.readback_offscreen_bgra().expect("readback frame 3");
        // Previously row 2 (red) scrolled up to row 1 (y=12), bottom row 7 (y=60) is green.
        assert_eq!(px_at(&bgra3, 4, 12), [0, 0, 255, 255]);
        assert_eq!(px_at(&bgra3, 4, 60), [0, 255, 0, 255]);

        // Frame 4: same-generation repaint (no dirty rows) uploads 0 bytes and 0 buffer allocs.
        grid.clear_dirty();
        assert!(grid.dirty_row_indices().is_empty());
        gpu.begin_frame(
            size(DevicePixels(width as i32), DevicePixels(height as i32)),
            1.0,
        );
        gpu.draw_retained_grid_retained(
            grid.id(),
            grid_bounds,
            clip,
            cell_size,
            grid.row_slots(),
            grid.cells(),
            grid.slot_generations(),
            &[],
            &[],
            &[],
        );
        gpu.end_frame();
        gpu.wait_idle();
        assert_eq!(gpu.last_frame_grid_upload_bytes(), 0);
        assert_eq!(gpu.last_frame_grid_buffer_allocs(), 0);

        let bgra4 = gpu.readback_offscreen_bgra().expect("readback frame 4");
        assert_eq!(bgra4, bgra3);
    }

    #[test]
    fn metal_retained_grid_skipped_drawable_preserves_pending_row_uploads() {
        let rows = 6_usize;
        let cols = 8_usize;
        let width = (cols as u32) * 8;
        let height = (rows as u32) * 8;
        let mut gpu = MetalGpu::new_offscreen(width, height, 1.0).expect("offscreen MetalGpu");
        let clip = sp_bounds(0.0, 0.0, width as f32, height as f32);
        let cell_size = size(ScaledPixels(8.0), ScaledPixels(8.0));

        let make_solid_row = |bg_rgba: [u8; 4]| -> Vec<GridCellInstance> {
            (0..cols)
                .map(|c| GridCellInstance {
                    col: c as u16,
                    row_slot: 0,
                    glyph_rect: [0, 0, 0, 0],
                    glyph_offset: [0, 0],
                    fg_rgba: [255, 255, 255, 255],
                    bg_rgba,
                    flags: 0,
                    reserved: 0,
                })
                .collect()
        };

        let mut grid = RetainedGrid::new(rows, cols);
        for r in 0..rows {
            grid.set_row(r, (r as u64) + 1, &make_solid_row([0, 0, 200, 255]));
        }

        let one_row_bytes = cols * std::mem::size_of::<GridCellInstance>();

        // Frame 1: initial full upload.
        gpu.begin_frame(
            size(DevicePixels(width as i32), DevicePixels(height as i32)),
            1.0,
        );
        gpu.draw_retained_grid_retained(
            grid.id(),
            clip,
            clip,
            cell_size,
            grid.row_slots(),
            grid.cells(),
            grid.slot_generations(),
            &[],
            &[],
            &[],
        );
        gpu.end_frame();
        gpu.wait_idle();

        // Frame 2: edit row 2 to red, clear CPU dirty bits, and simulate a skipped drawable.
        grid.set_row(2, 100, &make_solid_row([255, 0, 0, 255]));
        grid.clear_dirty();
        gpu.skip_next_drawable = true;
        gpu.begin_frame(
            size(DevicePixels(width as i32), DevicePixels(height as i32)),
            1.0,
        );
        gpu.draw_retained_grid_retained(
            grid.id(),
            clip,
            clip,
            cell_size,
            grid.row_slots(),
            grid.cells(),
            grid.slot_generations(),
            &[],
            &[],
            &[],
        );
        gpu.end_frame();

        // Frame 3: NO new edits (CPU dirty_rows is empty). GPU must still detect the
        // unconfirmed slot generation for row 2 and upload it.
        assert!(grid.dirty_row_indices().is_empty());
        gpu.begin_frame(
            size(DevicePixels(width as i32), DevicePixels(height as i32)),
            1.0,
        );
        gpu.draw_retained_grid_retained(
            grid.id(),
            clip,
            clip,
            cell_size,
            grid.row_slots(),
            grid.cells(),
            grid.slot_generations(),
            &[],
            &[],
            &[],
        );
        gpu.end_frame();
        gpu.wait_idle();
        assert_eq!(gpu.last_frame_grid_upload_bytes(), one_row_bytes);
        assert_eq!(gpu.last_frame_grid_buffer_allocs(), 0);

        let bgra = gpu.readback_offscreen_bgra().expect("readback after skip");
        let px_at = |x: usize, y: usize| -> [u8; 4] {
            let idx = (y * (width as usize) + x) * 4;
            [bgra[idx], bgra[idx + 1], bgra[idx + 2], bgra[idx + 3]]
        };
        assert_eq!(px_at(4, 20), [0, 0, 255, 255]); // Row 2 is red in BGRA

        // Frame 4: clean repaint uploads 0 bytes.
        gpu.begin_frame(
            size(DevicePixels(width as i32), DevicePixels(height as i32)),
            1.0,
        );
        gpu.draw_retained_grid_retained(
            grid.id(),
            clip,
            clip,
            cell_size,
            grid.row_slots(),
            grid.cells(),
            grid.slot_generations(),
            &[],
            &[],
            &[],
        );
        gpu.end_frame();
        gpu.wait_idle();
        assert_eq!(gpu.last_frame_grid_upload_bytes(), 0);
        assert_eq!(gpu.last_frame_grid_buffer_allocs(), 0);
    }

    #[test]
    fn metal_retired_or_ephemeral_grid_does_not_leak_persistent_buffer() {
        let mut gpu = MetalGpu::new_offscreen(32, 32, 1.0).expect("offscreen MetalGpu");
        let clip = sp_bounds(0.0, 0.0, 32.0, 32.0);
        let cell_size = size(ScaledPixels(8.0), ScaledPixels(8.0));
        let row = vec![
            GridCellInstance {
                col: 0,
                row_slot: 0,
                glyph_rect: [0, 0, 0, 0],
                glyph_offset: [0, 0],
                fg_rgba: [255, 255, 255, 255],
                bg_rgba: [0, 255, 0, 255],
                flags: 0,
                reserved: 0,
            };
            4
        ];

        // Case 1: Temporary RetainedGrid created, queued, and dropped BEFORE end_frame().
        gpu.begin_frame(size(DevicePixels(32), DevicePixels(32)), 1.0);
        {
            let mut temp = RetainedGrid::new(2, 4);
            temp.set_row(0, 1, &row);
            temp.set_row(1, 2, &row);
            gpu.draw_retained_grid_retained(
                temp.id(),
                clip,
                clip,
                cell_size,
                temp.row_slots(),
                temp.cells(),
                temp.slot_generations(),
                &[],
                &[],
                &[],
            );
        }
        gpu.end_frame();
        gpu.wait_idle();
        assert_eq!(gpu.grid_buffers.len(), 0);
        assert_eq!(gpu.last_frame_grid_buffer_allocs(), 0);

        let bgra = gpu.readback_offscreen_bgra().expect("readback temp grid");
        assert_eq!(&bgra[0..4], &[0, 255, 0, 255]);

        // Case 2: Ephemeral grid with GridId::INVALID never inserts into grid_buffers.
        gpu.begin_frame(size(DevicePixels(32), DevicePixels(32)), 1.0);
        let mut ephemeral = RetainedGrid::new_ephemeral(2, 4);
        ephemeral.set_row(0, 1, &row);
        gpu.draw_retained_grid_retained(
            ephemeral.id(),
            clip,
            clip,
            cell_size,
            ephemeral.row_slots(),
            ephemeral.cells(),
            ephemeral.slot_generations(),
            &[],
            &[],
            &[],
        );
        gpu.end_frame();
        gpu.wait_idle();
        assert_eq!(gpu.grid_buffers.len(), 0);
        assert_eq!(gpu.last_frame_grid_buffer_allocs(), 0);
    }

    #[test]
    fn metal_multi_instance_retires_dropped_retained_grids() {
        let mut gpu_a = MetalGpu::new_offscreen(32, 32, 1.0).expect("offscreen MetalGpu A");
        let mut gpu_b = MetalGpu::new_offscreen(32, 32, 1.0).expect("offscreen MetalGpu B");
        let clip = sp_bounds(0.0, 0.0, 32.0, 32.0);
        let cell_size = size(ScaledPixels(8.0), ScaledPixels(8.0));
        let row = vec![
            GridCellInstance {
                col: 0,
                row_slot: 0,
                glyph_rect: [0, 0, 0, 0],
                glyph_offset: [0, 0],
                fg_rgba: [255, 255, 255, 255],
                bg_rgba: [0, 200, 100, 255],
                flags: 0,
                reserved: 0,
            };
            4
        ];

        let mut grid_b = RetainedGrid::new(2, 4);
        grid_b.set_row(0, 1, &row);
        grid_b.set_row(1, 2, &row);
        gpu_b.begin_frame(size(DevicePixels(32), DevicePixels(32)), 1.0);
        gpu_b.draw_retained_grid_retained(
            grid_b.id(),
            clip,
            clip,
            cell_size,
            grid_b.row_slots(),
            grid_b.cells(),
            grid_b.slot_generations(),
            &[],
            &[],
            &[],
        );
        gpu_b.end_frame();
        gpu_b.wait_idle();
        assert_eq!(gpu_b.grid_buffers.len(), 1);

        // Drop grid_b, then let a completely separate MetalGpu instance (gpu_a) submit a frame first.
        // Because grid liveness is tracked via LIVE_GRIDS instead of a destructive global queue,
        // gpu_a's frame must NOT swallow the retirement notice for gpu_b.
        drop(grid_b);
        gpu_a.begin_frame(size(DevicePixels(32), DevicePixels(32)), 1.0);
        gpu_a.end_frame();
        gpu_a.wait_idle();

        gpu_b.begin_frame(size(DevicePixels(32), DevicePixels(32)), 1.0);
        gpu_b.end_frame();
        gpu_b.wait_idle();
        assert_eq!(gpu_b.grid_buffers.len(), 0);
    }

    #[test]
    fn metal_mutable_texture_dirty_subrect_upload_and_readback() {
        let mut gpu = MetalGpu::new_offscreen(32, 32, 1.0).expect("offscreen MetalGpu");
        let budget = VramBudget::new(1024 * 1024);
        let mut blue_pixels = Vec::with_capacity(32 * 32 * 4);
        for _ in 0..(32 * 32) {
            blue_pixels.extend_from_slice(&[0, 0, 255, 255]);
        }
        let mut tex =
            MutableTexture::create_rgba(&budget, 32, 32, &blue_pixels).expect("create 32x32");
        let clip = sp_bounds(0.0, 0.0, 32.0, 32.0);
        let uv = bounds(point(0.0, 0.0), size(1.0, 1.0));

        // Frame 1: initial full texture upload (32 * 32 * 4 = 4096 bytes).
        gpu.begin_frame(size(DevicePixels(32), DevicePixels(32)), 1.0);
        gpu.draw_sprite(&SpritePrimitive {
            bounds: clip,
            clip,
            texture: tex.handle(),
            source_uv: uv,
            opacity: 1.0,
        });
        gpu.end_frame();
        gpu.wait_idle();
        assert_eq!(gpu.last_frame_texture_upload_bytes(), 32 * 32 * 4);

        // Update a 4x4 sub-rectangle at (8, 8) to opaque red.
        let mut red_patch = Vec::with_capacity(4 * 4 * 4);
        for _ in 0..(4 * 4) {
            red_patch.extend_from_slice(&[255, 0, 0, 255]);
        }
        tex.update_region(8, 8, 4, 4, &red_patch)
            .expect("update 4x4 region");

        // Frame 2: uploads ONLY the 4x4 dirty sub-rect (64 bytes, strictly less than 4096).
        gpu.begin_frame(size(DevicePixels(32), DevicePixels(32)), 1.0);
        gpu.draw_sprite(&SpritePrimitive {
            bounds: clip,
            clip,
            texture: tex.handle(),
            source_uv: uv,
            opacity: 1.0,
        });
        gpu.end_frame();
        gpu.wait_idle();
        assert_eq!(gpu.last_frame_texture_upload_bytes(), 4 * 4 * 4);

        let bgra = gpu.readback_offscreen_bgra().expect("readback subrect");
        let px_at = |x: usize, y: usize| -> [u8; 4] {
            let idx = (y * 32 + x) * 4;
            [bgra[idx], bgra[idx + 1], bgra[idx + 2], bgra[idx + 3]]
        };
        // Inside updated 4x4 patch at (10, 10) -> red (BGRA = [0, 0, 255, 255]).
        assert_eq!(px_at(10, 10), [0, 0, 255, 255]);
        // Outside patch at (2, 2) -> blue (BGRA = [255, 0, 0, 255]).
        assert_eq!(px_at(2, 2), [255, 0, 0, 255]);

        // Frame 3: no changes -> 0 texture bytes uploaded.
        gpu.begin_frame(size(DevicePixels(32), DevicePixels(32)), 1.0);
        gpu.draw_sprite(&SpritePrimitive {
            bounds: clip,
            clip,
            texture: tex.handle(),
            source_uv: uv,
            opacity: 1.0,
        });
        gpu.end_frame();
        gpu.wait_idle();
        assert_eq!(gpu.last_frame_texture_upload_bytes(), 0);
    }

    #[test]
    fn metal_batched_immediate_primitives_reduce_draw_calls_and_preserve_clip_and_texture() {
        let mut gpu = MetalGpu::new_offscreen(128, 64, 1.0).expect("offscreen MetalGpu");
        let clip_a = sp_bounds(0.0, 0.0, 128.0, 64.0);
        let clip_b = sp_bounds(64.0, 32.0, 64.0, 32.0);
        let uv = bounds(point(0.0, 0.0), size(1.0, 1.0));

        let tile = gpu
            .atlases_mut()
            .monochrome
            .inner_mut()
            .insert_with_pixels(
                crate::gpu::atlas::AtlasGlyphKey::new(
                    crate::id::FontId::INVALID,
                    crate::platform::GlyphId(99),
                    [0, 0],
                    14.0,
                    1.0,
                ),
                1,
                size(DevicePixels(8), DevicePixels(8)),
                &[0xFF; 8 * 8],
            )
            .expect("mono tile");

        let mut red_tex_px = Vec::with_capacity(4 * 4 * 4);
        let mut green_tex_px = Vec::with_capacity(4 * 4 * 4);
        for _ in 0..(4 * 4) {
            red_tex_px.extend_from_slice(&[255, 0, 0, 255]);
            green_tex_px.extend_from_slice(&[0, 255, 0, 255]);
        }
        let tex_a = gpu.create_texture(4, 4, &red_tex_px).expect("tex_a");
        let tex_b = gpu.create_texture(4, 4, &green_tex_px).expect("tex_b");

        gpu.begin_frame(size(DevicePixels(128), DevicePixels(64)), 1.0);

        // Batch 1: 8 contiguous quads sharing clip_a -> 1 draw call.
        for i in 0..8 {
            gpu.draw_quad(&QuadPrimitive {
                bounds: sp_bounds((i as f32) * 8.0, 0.0, 8.0, 8.0),
                clip: clip_a,
                corner_radii: Corners::default(),
                border_widths: Edges::default(),
                background: Background::from(rgb(0x0000FF)),
                border_color: Hsla::default(),
                border_style: BorderStyle::Solid,
            });
        }

        // Batch 2: 2 contiguous quads with clip_b (clip change splits same-pipeline batch) -> 1 draw call.
        for i in 0..2 {
            gpu.draw_quad(&QuadPrimitive {
                bounds: sp_bounds(60.0 + (i as f32) * 16.0, 32.0, 16.0, 16.0),
                clip: clip_b,
                corner_radii: Corners::default(),
                border_widths: Edges::default(),
                background: Background::from(rgb(0xFF00FF)),
                border_color: Hsla::default(),
                border_style: BorderStyle::Solid,
            });
        }

        // Batch 3: 6 contiguous glyphs sharing clip_a -> 1 draw call.
        for i in 0..6 {
            gpu.draw_glyph(&GlyphPrimitive {
                bounds: sp_bounds((i as f32) * 8.0, 8.0, 8.0, 8.0),
                clip: clip_a,
                tile,
                color: Hsla::from(rgb(0xFFFFFF)),
            });
        }

        // Batch 4: 4 contiguous underlines sharing clip_a -> 1 draw call.
        for i in 0..4 {
            gpu.draw_underline(&UnderlinePrimitive {
                bounds: sp_bounds((i as f32) * 16.0, 18.0, 14.0, 4.0),
                clip: clip_a,
                color: Hsla::from(rgb(0xFFFF00)),
                thickness: ScaledPixels(2.0),
                wavy: false,
            });
        }

        // Batch 5: 4 contiguous sprites sharing clip_a & tex_a -> 1 draw call.
        for i in 0..4 {
            gpu.draw_sprite(&SpritePrimitive {
                bounds: sp_bounds((i as f32) * 8.0, 24.0, 8.0, 8.0),
                clip: clip_a,
                texture: tex_a,
                source_uv: uv,
                opacity: 1.0,
            });
        }

        // Batch 6: 3 contiguous sprites sharing clip_a & tex_b (texture change splits batch) -> 1 draw call.
        for i in 0..3 {
            gpu.draw_sprite(&SpritePrimitive {
                bounds: sp_bounds(32.0 + (i as f32) * 8.0, 24.0, 8.0, 8.0),
                clip: clip_a,
                texture: tex_b,
                source_uv: uv,
                opacity: 1.0,
            });
        }

        gpu.end_frame();
        gpu.wait_idle();

        // 27 primitives batched into exactly 6 draw calls.
        assert_eq!(gpu.last_frame_draw_calls(), 6);

        let bgra = gpu.readback_offscreen_bgra().expect("readback batched");
        let px_at = |x: usize, y: usize| -> [u8; 4] {
            let idx = (y * 128 + x) * 4;
            [bgra[idx], bgra[idx + 1], bgra[idx + 2], bgra[idx + 3]]
        };
        // Quad batch 1 at (4, 4) -> blue.
        assert_eq!(px_at(4, 4), [255, 0, 0, 255]);
        // Glyph batch 2 at (4, 12) -> white.
        assert_eq!(px_at(4, 12), [255, 255, 255, 255]);
        // Underline batch 3 at (4, 20) -> yellow (BGRA = [0, 255, 255, 255]).
        assert_eq!(px_at(4, 20), [0, 255, 255, 255]);
        // Sprite batch 4 (tex_a) at (4, 28) -> red.
        assert_eq!(px_at(4, 28), [0, 0, 255, 255]);
        // Sprite batch 5 (tex_b) at (36, 28) -> green.
        assert_eq!(px_at(36, 28), [0, 255, 0, 255]);
        // Quad batch 6: (62, 40) is outside clip_b (x < 64) -> transparent; (70, 40) is inside -> magenta.
        assert_eq!(px_at(62, 40), [0, 0, 0, 0]);
        assert_eq!(px_at(70, 40), [255, 0, 255, 255]);
    }

    #[test]
    fn metal_retained_grid_shared_unchanged_frame_uploads_zero_bytes_and_zero_buffers() {
        let rows = 4_usize;
        let cols = 6_usize;
        let width = (cols as u32) * 8;
        let height = (rows as u32) * 16;
        let mut gpu = MetalGpu::new_offscreen(width, height, 1.0).expect("offscreen MetalGpu");
        let clip = sp_bounds(0.0, 0.0, width as f32, height as f32);
        let cell_size = size(ScaledPixels(8.0), ScaledPixels(16.0));

        let mut grid = RetainedGrid::new(rows, cols);
        let row = vec![
            GridCellInstance {
                col: 0,
                row_slot: 0,
                glyph_rect: [0, 0, 0, 0],
                glyph_offset: [0, 0],
                fg_rgba: [255, 255, 255, 255],
                bg_rgba: [10, 40, 90, 255],
                flags: 0,
                reserved: 0,
            };
            cols
        ];
        for r in 0..rows {
            grid.set_row(r, (r as u64) + 1, &row);
        }
        grid.push_overflow_glyph(
            0,
            OverflowGlyph {
                col: 1,
                glyph_rect: [0, 0, 8, 16],
                fg_rgba: [255, 255, 255, 255],
                ..OverflowGlyph::default()
            },
        );
        grid.push_decoration(GridDecorationInstance {
            bounds: [0.0, 14.0, 8.0, 2.0],
            color_rgba: [255, 200, 0, 255],
            kind: 1,
        });
        grid.clear_dirty();

        let full_bytes = rows * cols * std::mem::size_of::<GridCellInstance>();
        let expected_aux_bytes = rows * std::mem::size_of::<u32>()
            + std::mem::size_of::<OverflowGlyph>()
            + std::mem::size_of::<GridDecorationInstance>();

        // Frame 1: uploads full grid + aux buffers.
        gpu.begin_frame(
            size(DevicePixels(width as i32), DevicePixels(height as i32)),
            1.0,
        );
        gpu.draw_retained_grid_shared(
            grid.id(),
            clip,
            clip,
            cell_size,
            grid.row_slots_arc(),
            grid.cells_arc(),
            grid.slot_generations_arc(),
            grid.overflow_glyphs_arc(),
            grid.decorations_arc(),
            &[],
        );
        gpu.end_frame();
        gpu.wait_idle();
        assert_eq!(gpu.last_frame_grid_upload_bytes(), full_bytes);
        assert_eq!(gpu.last_frame_grid_buffer_allocs(), 1);
        assert_eq!(gpu.last_frame_grid_aux_upload_bytes(), expected_aux_bytes);
        assert_eq!(gpu.last_frame_grid_aux_buffer_allocs(), 3);

        // Frame 2: unchanged frame via PersistentUnchanged uploads 0 bytes and allocates 0 buffers.
        gpu.begin_frame(
            size(DevicePixels(width as i32), DevicePixels(height as i32)),
            1.0,
        );
        gpu.draw_retained_grid_shared(
            grid.id(),
            clip,
            clip,
            cell_size,
            grid.row_slots_arc(),
            grid.cells_arc(),
            grid.slot_generations_arc(),
            grid.overflow_glyphs_arc(),
            grid.decorations_arc(),
            &[],
        );
        gpu.end_frame();
        gpu.wait_idle();
        assert_eq!(gpu.last_frame_grid_upload_bytes(), 0);
        assert_eq!(gpu.last_frame_grid_buffer_allocs(), 0);
        assert_eq!(gpu.last_frame_grid_aux_upload_bytes(), 0);
        assert_eq!(gpu.last_frame_grid_aux_buffer_allocs(), 0);

        // Frame 3: edit 1 row -> uploads 1 row of cells and 0 aux bytes/allocs.
        let new_row = vec![
            GridCellInstance {
                col: 0,
                row_slot: 0,
                glyph_rect: [0, 0, 0, 0],
                glyph_offset: [0, 0],
                fg_rgba: [255, 255, 255, 255],
                bg_rgba: [200, 20, 20, 255],
                flags: 0,
                reserved: 0,
            };
            cols
        ];
        grid.set_row(1, 99, &new_row);
        gpu.begin_frame(
            size(DevicePixels(width as i32), DevicePixels(height as i32)),
            1.0,
        );
        gpu.draw_retained_grid_shared(
            grid.id(),
            clip,
            clip,
            cell_size,
            grid.row_slots_arc(),
            grid.cells_arc(),
            grid.slot_generations_arc(),
            grid.overflow_glyphs_arc(),
            grid.decorations_arc(),
            &[],
        );
        gpu.end_frame();
        gpu.wait_idle();
        assert_eq!(
            gpu.last_frame_grid_upload_bytes(),
            cols * std::mem::size_of::<GridCellInstance>()
        );
        assert_eq!(gpu.last_frame_grid_buffer_allocs(), 0);
        assert_eq!(gpu.last_frame_grid_aux_upload_bytes(), 0);
        assert_eq!(gpu.last_frame_grid_aux_buffer_allocs(), 0);
    }

    #[test]
    fn metal_gpu_limits_configure_512_atlas_page_and_custom_vram_budget() {
        let default_gpu = MetalGpu::new_offscreen(64, 64, 1.0).expect("default MetalGpu");
        assert_eq!(default_gpu.atlases().monochrome.inner().page_size(), 1024);
        assert_eq!(default_gpu.atlases().polychrome.inner().page_size(), 1024);
        assert_eq!(
            default_gpu.vram_budget().limit_bytes(),
            DEFAULT_VRAM_BUDGET_BYTES
        );

        let compact_budget = 64 * 1024 * 1024;
        let compact_gpu =
            MetalGpu::new_offscreen_with_limits(64, 64, 1.0, Some(512), Some(compact_budget))
                .expect("compact MetalGpu");
        assert_eq!(compact_gpu.atlases().monochrome.inner().page_size(), 512);
        assert_eq!(compact_gpu.atlases().polychrome.inner().page_size(), 512);
        assert_eq!(compact_gpu.vram_budget().limit_bytes(), compact_budget);
    }
}
