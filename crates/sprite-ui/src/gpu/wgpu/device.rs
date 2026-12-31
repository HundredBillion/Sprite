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
        .map_err(|error| GpuError::Backend(format!("the window needs a Vulkan driver: {error}")))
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
