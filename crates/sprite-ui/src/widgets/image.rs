//! Image widget (`img()`), pure-Rust RGBA `RenderImage`, `ImageSource`, and `ObjectFit`.

use std::fmt::{self, Display, Formatter};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::app::App;
use crate::element::{
    AnyElement, Element, ElementId, GlobalElementId, Hitbox, InspectorElementId,
    InteractiveElement, Interactivity, IntoElement, StatefulInteractiveElement,
};
use crate::geometry::{Bounds, ContentMask, DevicePixels, Pixels, Size, point, px, size};
use crate::id::TextureId;
use crate::layout::{AvailableSpace, LayoutId};
use crate::retained::MutableTexture;
use crate::style::{Style, StyleRefinement, Styled};
use crate::window::Window;

static NEXT_RENDER_IMAGE_ID: AtomicU64 = AtomicU64::new(1);

/// Error returned when constructing a [`RenderImage`] or loading a custom [`ImageSource`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageCacheError {
    /// Image dimensions are zero or exceed integer bounds.
    InvalidDimensions { width: u32, height: u32 },
    /// RGBA byte buffer length does not match `width * height * 4`.
    PixelBufferMismatch { expected: usize, actual: usize },
    /// Custom loader error message.
    Other(String),
}

impl Display for ImageCacheError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions { width, height } => {
                write!(f, "invalid image dimensions {width}x{height}")
            }
            Self::PixelBufferMismatch { expected, actual } => {
                write!(
                    f,
                    "image pixel buffer size mismatch: expected {expected} bytes, got {actual}"
                )
            }
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ImageCacheError {}

#[derive(Clone, Debug)]
enum RenderImagePixels {
    Owned(Arc<[u8]>),
    Texture(Arc<MutableTexture>),
}

impl RenderImagePixels {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Texture(tex) => tex.pixels(),
        }
    }
}

impl PartialEq for RenderImagePixels {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for RenderImagePixels {}

/// Pure-Rust RGBA8 image buffer with optional bound GPU [`TextureId`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderImage {
    id: u64,
    width: u32,
    height: u32,
    pixels: RenderImagePixels,
    texture_id: Option<TextureId>,
}

impl RenderImage {
    /// Creates a [`RenderImage`] from validated RGBA8 pixel bytes (`width * height * 4`).
    pub fn from_rgba(
        width: u32,
        height: u32,
        pixels: impl Into<Arc<[u8]>>,
    ) -> std::result::Result<Self, ImageCacheError> {
        if width == 0 || height == 0 {
            return Err(ImageCacheError::InvalidDimensions { width, height });
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px_count| px_count.checked_mul(4))
            .ok_or(ImageCacheError::InvalidDimensions { width, height })?;
        let pixels = pixels.into();
        if pixels.len() != expected {
            return Err(ImageCacheError::PixelBufferMismatch {
                expected,
                actual: pixels.len(),
            });
        }
        Ok(Self {
            id: NEXT_RENDER_IMAGE_ID.fetch_add(1, Ordering::Relaxed),
            width,
            height,
            pixels: RenderImagePixels::Owned(pixels),
            texture_id: None,
        })
    }

    /// Creates a [`RenderImage`] backed directly by a [`MutableTexture`] without duplicating pixels.
    pub fn from_mutable_texture(texture: Arc<MutableTexture>) -> Self {
        Self {
            id: NEXT_RENDER_IMAGE_ID.fetch_add(1, Ordering::Relaxed),
            width: texture.width(),
            height: texture.height(),
            texture_id: Some(texture.handle()),
            pixels: RenderImagePixels::Texture(texture),
        }
    }

    /// Associates a GPU [`TextureId`] with this [`RenderImage`].
    pub fn with_texture_id(mut self, id: TextureId) -> Self {
        self.texture_id = Some(id);
        self
    }

    /// Returns the unique image identifier.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Returns image width in pixels.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Returns image height in pixels.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Returns image extent as [`Size<DevicePixels>`].
    pub const fn size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(self.width as i32),
            height: DevicePixels(self.height as i32),
        }
    }

    /// Returns the raw RGBA8 bytes.
    pub fn pixels(&self) -> &[u8] {
        self.pixels.as_slice()
    }

    /// Returns the associated [`TextureId`], if uploaded/bound.
    pub const fn texture_id(&self) -> Option<TextureId> {
        self.texture_id
    }
}

/// How an image should fit within its layout bounds (mirrors CSS `object-fit`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ObjectFit {
    /// Stretch to fill both width and height, ignoring aspect ratio.
    Fill,
    /// Scale uniformly to fit wholly inside the container (letterboxing if needed).
    #[default]
    Contain,
    /// Scale uniformly to completely cover the container (cropping excess).
    Cover,
    /// Like `Contain`, but never scales larger than the natural image dimensions.
    ScaleDown,
    /// Render at natural size centered inside the container without scaling.
    None,
}

impl ObjectFit {
    /// Computes the destination rectangle inside `bounds` for an image of `image_size`.
    pub fn get_bounds(self, container: Bounds<Pixels>, image_size: Size<Pixels>) -> Bounds<Pixels> {
        if image_size.width.0 <= 0.0
            || image_size.height.0 <= 0.0
            || container.size.width.0 <= 0.0
            || container.size.height.0 <= 0.0
        {
            return container;
        }

        let target_size = match self {
            Self::Fill => return container,
            Self::Contain => {
                let scale = (container.size.width.0 / image_size.width.0)
                    .min(container.size.height.0 / image_size.height.0);
                size(
                    px(image_size.width.0 * scale),
                    px(image_size.height.0 * scale),
                )
            }
            Self::Cover => {
                let scale = (container.size.width.0 / image_size.width.0)
                    .max(container.size.height.0 / image_size.height.0);
                size(
                    px(image_size.width.0 * scale),
                    px(image_size.height.0 * scale),
                )
            }
            Self::ScaleDown => {
                let scale = (container.size.width.0 / image_size.width.0)
                    .min(container.size.height.0 / image_size.height.0)
                    .min(1.0);
                size(
                    px(image_size.width.0 * scale),
                    px(image_size.height.0 * scale),
                )
            }
            Self::None => image_size,
        };

        Bounds::centered_in(target_size, container)
    }
}

/// Custom image loader closure signature.
pub type CustomImageLoader = Arc<
    dyn Fn(&mut Window, &mut App) -> Option<std::result::Result<Arc<RenderImage>, ImageCacheError>>,
>;

/// Source of pixels or GPU texture rendered by [`Image`].
#[derive(Clone)]
pub enum ImageSource {
    /// Pre-uploaded GPU texture handle.
    Texture(TextureId),
    /// In-memory RGBA [`RenderImage`].
    Render(Arc<RenderImage>),
    /// Raw encoded/pixel byte slice.
    Bytes(Arc<[u8]>),
    /// Custom per-frame image resolver.
    Custom(CustomImageLoader),
}

impl From<TextureId> for ImageSource {
    fn from(id: TextureId) -> Self {
        Self::Texture(id)
    }
}

impl From<Arc<RenderImage>> for ImageSource {
    fn from(image: Arc<RenderImage>) -> Self {
        Self::Render(image)
    }
}

impl From<Arc<[u8]>> for ImageSource {
    fn from(bytes: Arc<[u8]>) -> Self {
        Self::Bytes(bytes)
    }
}

impl From<Vec<u8>> for ImageSource {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Bytes(bytes.into())
    }
}

impl<F> From<F> for ImageSource
where
    F: Fn(&mut Window, &mut App) -> Option<std::result::Result<Arc<RenderImage>, ImageCacheError>>
        + 'static,
{
    fn from(f: F) -> Self {
        Self::Custom(Arc::new(f))
    }
}

/// Visual fitting options for [`Image`].
pub struct ImageStyle {
    /// Whether to render desaturated.
    pub grayscale: bool,
    /// Object-fit policy.
    pub object_fit: ObjectFit,
    /// Placeholder builder while loading.
    pub loading: Option<Box<dyn Fn() -> AnyElement>>,
    /// Fallback builder on error.
    pub fallback: Option<Box<dyn Fn() -> AnyElement>>,
}

impl Default for ImageStyle {
    fn default() -> Self {
        Self {
            grayscale: false,
            object_fit: ObjectFit::Contain,
            loading: None,
            fallback: None,
        }
    }
}

/// Extension trait for configuring image-specific styling.
pub trait StyledImage: Sized {
    /// Returns mutable access to [`ImageStyle`].
    fn image_style(&mut self) -> &mut ImageStyle;

    /// Sets [`ObjectFit`].
    fn object_fit(mut self, fit: ObjectFit) -> Self {
        self.image_style().object_fit = fit;
        self
    }

    /// Sets grayscale rendering.
    fn grayscale(mut self, grayscale: bool) -> Self {
        self.image_style().grayscale = grayscale;
        self
    }

    /// Sets a loading placeholder element constructor.
    fn with_loading(mut self, loading: impl Fn() -> AnyElement + 'static) -> Self {
        self.image_style().loading = Some(Box::new(loading));
        self
    }

    /// Sets an error fallback element constructor.
    fn with_fallback(mut self, fallback: impl Fn() -> AnyElement + 'static) -> Self {
        self.image_style().fallback = Some(Box::new(fallback));
        self
    }
}

/// Creates an [`Image`] element from `source`.
pub fn img(source: impl Into<ImageSource>) -> Image {
    Image {
        source: source.into(),
        interactivity: Interactivity::new(),
        image_style: ImageStyle::default(),
    }
}

/// Declarative image element supporting [`Styled`], [`StyledImage`], and pointer events.
pub struct Image {
    source: ImageSource,
    interactivity: Interactivity,
    image_style: ImageStyle,
}

type ResolvedImageData = (Option<Arc<RenderImage>>, Option<TextureId>, Size<Pixels>);

impl Image {
    /// Returns the configured [`ObjectFit`].
    pub fn object_fit_mode(&self) -> ObjectFit {
        self.image_style.object_fit
    }

    /// Returns whether grayscale rendering is enabled.
    pub fn is_grayscale(&self) -> bool {
        self.image_style.grayscale
    }

    fn resolve(
        &self,
        window: &mut Window,
        cx: &mut App,
    ) -> std::result::Result<Option<ResolvedImageData>, ImageCacheError> {
        match &self.source {
            ImageSource::Texture(id) => Ok(Some((None, Some(*id), size(px(1.0), px(1.0))))),
            ImageSource::Render(img) => Ok(Some((
                Some(Arc::clone(img)),
                img.texture_id(),
                size(px(img.width() as f32), px(img.height() as f32)),
            ))),
            ImageSource::Bytes(bytes) => {
                let len = bytes.len();
                if len >= 4 && len.is_multiple_of(4) {
                    let side = (len / 4) as f32;
                    Ok(Some((None, None, size(px(side), px(1.0)))))
                } else {
                    Ok(None)
                }
            }
            ImageSource::Custom(loader) => match loader(window, cx) {
                None => Ok(None),
                Some(Ok(img)) => Ok(Some((
                    Some(Arc::clone(&img)),
                    img.texture_id(),
                    size(px(img.width() as f32), px(img.height() as f32)),
                ))),
                Some(Err(err)) => Err(err),
            },
        }
    }
}

impl Styled for Image {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl StyledImage for Image {
    fn image_style(&mut self) -> &mut ImageStyle {
        &mut self.image_style
    }
}

impl InteractiveElement for Image {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl StatefulInteractiveElement for Image {}

/// Layout state carried across [`Image`] lifecycle phases.
pub struct ImageLayoutState {
    style: Style,
    natural_size: Size<Pixels>,
    resolved_image: Option<Arc<RenderImage>>,
    resolved_texture: Option<TextureId>,
    child_placeholder: Option<AnyElement>,
}

impl Element for Image {
    type RequestLayoutState = ImageLayoutState;
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        self.interactivity.element_id.clone()
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = self.interactivity.compute_style(global_id, window, cx);
        let resolved = self.resolve(window, cx);

        match resolved {
            Ok(Some((img_opt, tex_opt, natural_size))) => {
                let layout_id = window.request_measured_layout(
                    style.clone(),
                    move |known_dims, available, _window, _cx| {
                        let aspect = if natural_size.height.0 > 0.0 {
                            natural_size.width.0 / natural_size.height.0
                        } else {
                            1.0
                        };
                        match (known_dims.width, known_dims.height) {
                            (Some(w), Some(h)) => size(w, h),
                            (Some(w), None) => size(w, px(w.0 / aspect.max(f32::EPSILON))),
                            (None, Some(h)) => size(px(h.0 * aspect), h),
                            (None, None) => {
                                let max_w = match available.width {
                                    AvailableSpace::Definite(w) => w.0,
                                    AvailableSpace::MinContent | AvailableSpace::MaxContent => {
                                        f32::INFINITY
                                    }
                                };
                                let max_h = match available.height {
                                    AvailableSpace::Definite(h) => h.0,
                                    AvailableSpace::MinContent | AvailableSpace::MaxContent => {
                                        f32::INFINITY
                                    }
                                };
                                if natural_size.width.0 <= max_w && natural_size.height.0 <= max_h {
                                    natural_size
                                } else {
                                    let scale = (max_w / natural_size.width.0.max(1.0))
                                        .min(max_h / natural_size.height.0.max(1.0))
                                        .max(0.0);
                                    size(
                                        px(natural_size.width.0 * scale),
                                        px(natural_size.height.0 * scale),
                                    )
                                }
                            }
                        }
                    },
                );
                (
                    layout_id,
                    ImageLayoutState {
                        style,
                        natural_size,
                        resolved_image: img_opt,
                        resolved_texture: tex_opt,
                        child_placeholder: None,
                    },
                )
            }
            Ok(None) => {
                if let Some(loading) = &self.image_style.loading {
                    let mut el = loading();
                    let child_id = el.request_layout(window, cx);
                    let layout_id = window.request_layout(style.clone(), &[child_id]);
                    return (
                        layout_id,
                        ImageLayoutState {
                            style,
                            natural_size: Size::default(),
                            resolved_image: None,
                            resolved_texture: None,
                            child_placeholder: Some(el),
                        },
                    );
                }
                let layout_id = window.request_layout(style.clone(), &[]);
                (
                    layout_id,
                    ImageLayoutState {
                        style,
                        natural_size: Size::default(),
                        resolved_image: None,
                        resolved_texture: None,
                        child_placeholder: None,
                    },
                )
            }
            Err(_) => {
                if let Some(fallback) = &self.image_style.fallback {
                    let mut el = fallback();
                    let child_id = el.request_layout(window, cx);
                    let layout_id = window.request_layout(style.clone(), &[child_id]);
                    return (
                        layout_id,
                        ImageLayoutState {
                            style,
                            natural_size: Size::default(),
                            resolved_image: None,
                            resolved_texture: None,
                            child_placeholder: Some(el),
                        },
                    );
                }
                let layout_id = window.request_layout(style.clone(), &[]);
                (
                    layout_id,
                    ImageLayoutState {
                        style,
                        natural_size: Size::default(),
                        resolved_image: None,
                        resolved_texture: None,
                        child_placeholder: None,
                    },
                )
            }
        }
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let placeholder = &mut state.child_placeholder;
        let (hitbox, ()) = self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            bounds.size,
            &state.style,
            window,
            cx,
            |window, cx, _| {
                if let Some(el) = placeholder.as_mut() {
                    el.prepaint(window, cx);
                }
            },
        );
        hitbox
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let style = state.style.clone();
        let rem_size = window.rem_size();
        let corner_radii = style.corner_radii.to_pixels(rem_size);
        let object_fit = self.image_style.object_fit;
        let grayscale = self.image_style.grayscale;
        let natural_size = state.natural_size;
        let resolved_image = state.resolved_image.clone();
        let resolved_texture = state.resolved_texture;
        let placeholder = &mut state.child_placeholder;

        self.interactivity.paint(
            global_id,
            inspector_id,
            bounds,
            &style,
            hitbox.as_ref(),
            window,
            cx,
            |window, cx| {
                if let Some(el) = placeholder.as_mut() {
                    el.paint(window, cx);
                    return;
                }
                let dest_bounds = object_fit.get_bounds(bounds, natural_size);
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    if let Some(img) = &resolved_image {
                        window.paint_image(dest_bounds, corner_radii, img, grayscale);
                    } else if let Some(tex_id) = resolved_texture {
                        window.paint_texture(
                            dest_bounds,
                            tex_id,
                            crate::geometry::bounds(point(0.0, 0.0), size(1.0, 1.0)),
                            corner_radii,
                            grayscale,
                        );
                    }
                });
            },
        );
    }
}

impl IntoElement for Image {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;
    use crate::app::AppContext as _;
    use crate::gpu::DrawnKind;
    use crate::platform::{HeadlessPlatform, WindowBounds, WindowOptions};
    use crate::view::Render;

    #[test]
    fn render_image_validation_and_object_fit_geometry() {
        assert_eq!(
            RenderImage::from_rgba(0, 10, vec![]).unwrap_err(),
            ImageCacheError::InvalidDimensions {
                width: 0,
                height: 10
            }
        );
        assert_eq!(
            RenderImage::from_rgba(u32::MAX, u32::MAX, vec![]).unwrap_err(),
            ImageCacheError::InvalidDimensions {
                width: u32::MAX,
                height: u32::MAX,
            }
        );
        assert_eq!(
            RenderImage::from_rgba(2, 2, vec![0; 12]).unwrap_err(),
            ImageCacheError::PixelBufferMismatch {
                expected: 16,
                actual: 12,
            }
        );
        let img_ok = RenderImage::from_rgba(2, 2, vec![255; 16]).expect("valid rgba");
        assert_eq!(img_ok.size(), size(DevicePixels(2), DevicePixels(2)));

        let container = Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(100.0)));
        let wide_img = size(px(200.0), px(100.0));
        assert_eq!(ObjectFit::Fill.get_bounds(container, wide_img), container);
        assert_eq!(
            ObjectFit::Contain.get_bounds(container, wide_img),
            Bounds::new(point(px(0.0), px(25.0)), size(px(100.0), px(50.0)))
        );
        assert_eq!(
            ObjectFit::Cover.get_bounds(container, wide_img),
            Bounds::new(point(px(-50.0), px(0.0)), size(px(200.0), px(100.0)))
        );
        let small_img = size(px(20.0), px(10.0));
        assert_eq!(
            ObjectFit::ScaleDown.get_bounds(container, small_img),
            Bounds::new(point(px(40.0), px(45.0)), size(px(20.0), px(10.0)))
        );
        assert_eq!(
            ObjectFit::None.get_bounds(container, small_img),
            Bounds::new(point(px(40.0), px(45.0)), size(px(20.0), px(10.0)))
        );
    }

    #[test]
    fn img_element_emits_polychrome_sprite_and_drop_image_works() {
        let render_img = Arc::new(
            RenderImage::from_rgba(4, 4, vec![255; 64])
                .expect("rgba")
                .with_texture_id(TextureId::from_raw(0x0001_0000_0001)),
        );

        struct ImgView {
            img: Arc<RenderImage>,
        }
        impl Render for ImgView {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut crate::app::Context<Self>,
            ) -> impl IntoElement {
                img(Arc::clone(&self.img))
                    .w(px(40.0))
                    .h(px(40.0))
                    .object_fit(ObjectFit::Contain)
                    .grayscale(true)
            }
        }

        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app_guard = app_cell.borrow_mut();
        let app: &mut App = &mut app_guard;
        let ri = Arc::clone(&render_img);
        let win = app
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(100.0), px(100.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| ImgView { img: ri }),
            )
            .expect("open");

        let prims = win
            .into_any()
            .update(app, |_, window, cx| {
                window.draw(cx);
                window.drawn_primitives()
            })
            .expect("draw");
        assert_eq!(prims.len(), 1);
        assert_eq!(prims[0].kind, DrawnKind::PolychromeSprite);
        app.drop_image(render_img);
    }
}
