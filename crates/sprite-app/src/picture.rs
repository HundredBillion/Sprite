//! A picture Sprite draws, and the GPU `MutableTexture` that goes with it.
//!
//! Each `Picture` owns a [`sprite_ui::MutableTexture`] backed by a
//! [`sprite_ui::VramBudget`] and binds its generational [`sprite_ui::TextureId`]
//! onto the [`sprite_ui::RenderImage`] passed to `img()` / `paint_texture()`.
//! When the last `Picture` handle drops on a drawing thread, both the
//! `RenderImage` and its `MutableTexture` are deferred into a
//! [`sprite_ui::RetirementRing`] and reclaimed on the next frame via
//! [`release_dropped`], ensuring in-flight GPU commands never reference a
//! freed texture while VRAM budget reservations are released promptly.

use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

use sprite_ui::{
    App, DEFAULT_VRAM_BUDGET_BYTES, MutableTexture, RenderImage, RetirementRing, TextureId,
    VramBudget, Window,
};

static DEFAULT_VRAM_BUDGET: OnceLock<VramBudget> = OnceLock::new();

pub(crate) fn init_vram_budget(limit_bytes: usize) {
    // Only the first startup call sets the process-wide pool ceiling; later
    // calls (such as `config reload`) cannot shrink an already-created pool.
    let _initialized = DEFAULT_VRAM_BUDGET
        .set(VramBudget::new(limit_bytes))
        .is_ok();
}

pub(crate) fn default_vram_budget() -> &'static VramBudget {
    DEFAULT_VRAM_BUDGET.get_or_init(|| VramBudget::new(DEFAULT_VRAM_BUDGET_BYTES))
}

/// One decoded RGBA8 image backed by a GPU [`MutableTexture`], drawn through
/// `image()` or `texture_id()`.
#[derive(Debug)]
pub(crate) struct Picture {
    image: Arc<RenderImage>,
}

impl Picture {
    #[cfg_attr(
        not(any(feature = "svg-surfaces", feature = "native-markdown")),
        allow(dead_code)
    )]
    pub(crate) fn new(pixels: image::RgbaImage) -> Option<Arc<Self>> {
        let width = pixels.width();
        let height = pixels.height();
        Self::from_rgba(width, height, pixels.into_raw())
    }

    pub(crate) fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Option<Arc<Self>> {
        Self::from_rgba_with_budget(default_vram_budget(), width, height, rgba)
    }

    pub(crate) fn from_rgba_with_budget(
        budget: &VramBudget,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> Option<Arc<Self>> {
        let texture = Arc::new(MutableTexture::create_rgba(budget, width, height, &rgba).ok()?);
        drop(rgba);
        let image = RenderImage::from_mutable_texture(texture);
        Some(Arc::new(Self {
            image: Arc::new(image),
        }))
    }

    /// What an `img` element draws. Hold the `Picture`, not this, between
    /// frames: only the `Picture` releases the GPU copy.
    pub(crate) fn image(&self) -> Arc<RenderImage> {
        Arc::clone(&self.image)
    }

    /// Generational GPU texture handle for [`sprite_ui::TexturePlacement`].
    pub(crate) fn texture_id(&self) -> TextureId {
        self.image.texture_id().unwrap_or(TextureId::INVALID)
    }
}

impl Deref for Picture {
    type Target = RenderImage;

    fn deref(&self) -> &RenderImage {
        &self.image
    }
}

struct RetiredPicture {
    image: Arc<RenderImage>,
}

thread_local! {
    /// Pictures whose last handle has gone, waiting in a `RetirementRing`
    /// until the next frame reclaims them. Thread-local, like the Surface
    /// image ledger, so parallel tests never share one.
    static RETIREMENT: RefCell<RetirementRing<RetiredPicture>> =
        const { RefCell::new(RetirementRing::new()) };
    /// Monotonic frame counter for `RETIREMENT` deferral on this thread.
    static DRAW_FRAME: Cell<u64> = const { Cell::new(0) };
    /// Whether this thread draws windows. Only a drawing thread has GPU
    /// copies to release; a picture let go anywhere else (a decode whose
    /// result nobody wanted) never had one, and holding its pixels in a queue
    /// nobody empties would leak them.
    static DRAWS: Cell<bool> = const { Cell::new(false) };
}

impl Drop for Picture {
    fn drop(&mut self) {
        // `try_with`: a picture can be dropped while its thread is exiting,
        // after these locals are gone.
        let draws = DRAWS.try_with(Cell::get).unwrap_or(false);
        if draws {
            let frame = DRAW_FRAME.try_with(Cell::get).unwrap_or(0);
            let retired = RetiredPicture {
                image: Arc::clone(&self.image),
            };
            RETIREMENT
                .try_with(|ring| ring.borrow_mut().retire(frame, retired))
                .ok();
        }
    }
}

/// Reclaims the GPU copy and [`MutableTexture`] of every picture retired on or
/// before the current completed frame. Called at the start of each window's
/// render, so a copy is released when the window next renders; every way
/// Sprite lets go of a picture also asks for a redraw.
pub(crate) fn release_dropped(_window: &mut Window, cx: &mut App) {
    DRAWS.with(|draws| draws.set(true));
    let completed = DRAW_FRAME.with(|frame| {
        let current = frame.get();
        frame.set(current.wrapping_add(1));
        current
    });
    let mut reclaimed = Vec::new();
    RETIREMENT.with(|ring| {
        ring.borrow_mut()
            .reclaim(completed, |retired| reclaimed.push(retired));
    });
    for retired in reclaimed {
        cx.drop_image(retired.image);
    }
}

#[cfg(test)]
pub(crate) fn queued() -> usize {
    RETIREMENT.with(|ring| ring.borrow().pending_count())
}

/// How many pictures `run` let go of, counted as a drawing thread would.
#[cfg(test)]
pub(crate) fn released_by(run: impl FnOnce()) -> usize {
    DRAWS.with(|draws| draws.set(true));
    RETIREMENT.with(|ring| {
        ring.borrow_mut().drain_all(drop);
    });
    run();
    RETIREMENT.with(|ring| ring.borrow_mut().drain_all(drop))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sprite_ui::{Context, DrawnKind, IntoElement, ParentElement, Render, Styled, div, img, px};

    /// A window that draws at most one picture, releasing as Sprite's does.
    struct Shows(Option<Arc<Picture>>);

    impl Render for Shows {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            release_dropped(window, cx);
            div().size_full().children(
                self.0
                    .as_ref()
                    .map(|picture| img(picture.image()).size(px(4.0))),
            )
        }
    }

    fn square() -> Arc<Picture> {
        Picture::new(image::RgbaImage::new(4, 4)).unwrap()
    }

    fn draw(cx: &mut sprite_ui::VisualTestContext) {
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx);
        });
    }

    #[sprite_ui::test]
    fn a_picture_let_go_leaves_the_atlas_before_the_next_frame(cx: &mut sprite_ui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| Shows(Some(square())));
        draw(cx);
        assert_eq!(
            cx.drawn_primitives()
                .iter()
                .filter(|p| p.kind == DrawnKind::PolychromeSprite)
                .count(),
            1,
            "drawing paints the picture"
        );
        view.update(cx, |view, _| view.0 = None);
        draw(cx);
        assert_eq!(
            cx.drawn_primitives()
                .iter()
                .filter(|p| p.kind == DrawnKind::PolychromeSprite)
                .count(),
            0
        );
        assert_eq!(queued(), 0, "release_dropped drained the released image");
    }

    #[sprite_ui::test]
    fn a_picture_still_held_keeps_its_gpu_copy(cx: &mut sprite_ui::TestAppContext) {
        let held = square();
        let (view, cx) = cx.add_window_view({
            let held = Arc::clone(&held);
            move |_, _| Shows(Some(held))
        });
        draw(cx);
        view.update(cx, |view, _| view.0 = None);
        draw(cx);
        assert_eq!(queued(), 0, "another holder still has it");
        assert_eq!(
            cx.drawn_primitives()
                .iter()
                .filter(|p| p.kind == DrawnKind::PolychromeSprite)
                .count(),
            0
        );
        drop(held);
        assert_eq!(
            queued(),
            1,
            "dropping the last holder queues it for release"
        );
        draw(cx);
        assert_eq!(queued(), 0, "drawing releases the queued image");
    }

    #[sprite_ui::test]
    fn dropping_an_image_already_dropped_is_harmless(cx: &mut sprite_ui::TestAppContext) {
        let first = square();
        let image = first.image();
        let (view, cx) = cx.add_window_view(move |_, _| Shows(Some(first)));
        draw(cx);
        cx.update(|_, cx| {
            cx.drop_image(image.clone());
            cx.drop_image(image);
        });
        view.update(cx, |view, _| view.0 = Some(square()));
        draw(cx);
        assert_eq!(
            cx.drawn_primitives()
                .iter()
                .filter(|p| p.kind == DrawnKind::PolychromeSprite)
                .count(),
            1,
            "only the new picture"
        );
    }

    #[test]
    fn a_picture_let_go_on_a_thread_that_never_draws_is_not_kept() {
        std::thread::spawn(|| {
            drop(square());
            assert_eq!(queued(), 0, "nothing to release, so its pixels go now");
        })
        .join()
        .unwrap();
    }

    #[test]
    fn only_a_picture_makes_a_render_image() {
        let mut offenders = Vec::new();
        let mut stack = vec![std::path::PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src"
        ))];
        while let Some(path) = stack.pop() {
            if path.is_dir() {
                for entry in std::fs::read_dir(&path).unwrap() {
                    stack.push(entry.unwrap().path());
                }
            } else if path.extension().is_some_and(|extension| extension == "rs")
                && !path.ends_with("picture.rs")
                && std::fs::read_to_string(&path)
                    .unwrap()
                    .contains("RenderImage::from_rgba(")
            {
                offenders.push(path);
            }
        }
        assert!(
            offenders.is_empty(),
            "{offenders:?} make a RenderImage whose GPU copy nothing releases; use Picture::new"
        );
    }

    #[test]
    fn default_vram_budget_is_512_mib_and_explicit_lock_can_cap_it() {
        assert_eq!(DEFAULT_VRAM_BUDGET_BYTES, 512 * 1024 * 1024);
        assert_eq!(
            default_vram_budget().limit_bytes(),
            DEFAULT_VRAM_BUDGET_BYTES
        );
        let lock = OnceLock::new();
        assert!(lock.set(VramBudget::new(64 * 1024 * 1024)).is_ok());
        assert_eq!(
            lock.get_or_init(|| VramBudget::new(DEFAULT_VRAM_BUDGET_BYTES))
                .limit_bytes(),
            64 * 1024 * 1024
        );
    }

    #[test]
    fn picture_backs_mutable_texture_with_vram_budget_and_retirement_ring() {
        let budget = VramBudget::new(64);
        let first = Picture::from_rgba_with_budget(&budget, 4, 4, vec![0xaa; 64])
            .expect("4x4 fits 64-byte budget");
        assert!(first.texture_id().is_valid());
        assert_eq!(first.image().texture_id(), Some(first.texture_id()));
        assert_eq!(budget.used_bytes(), 64);

        // Budget exhausted: second allocation is refused without touching live reservation.
        assert!(Picture::from_rgba_with_budget(&budget, 1, 1, vec![0xff; 4]).is_none());
        assert_eq!(budget.used_bytes(), 64);

        // On a drawing thread, dropping defers MutableTexture release in RetirementRing
        // until reclaimed, keeping VRAM reserved while in flight.
        DRAWS.with(|draws| draws.set(true));
        RETIREMENT.with(|ring| {
            ring.borrow_mut().drain_all(drop);
        });
        drop(first);
        assert_eq!(queued(), 1);
        assert_eq!(budget.used_bytes(), 64);

        // Reclaiming drops the MutableTexture and releases its VRAM budget.
        let reclaimed = RETIREMENT.with(|ring| ring.borrow_mut().drain_all(drop));
        assert_eq!(reclaimed, 1);
        assert_eq!(queued(), 0);
        assert_eq!(budget.used_bytes(), 0);
    }
}
