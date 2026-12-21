//! A picture Sprite draws, and the GPU copy that goes with it.
//!
//! `sprite-ui` tracks an image by an identity every `RenderImage::from_rgba`
//! mints afresh. A cache that replaces or forgets a picture would leave that
//! copy behind for the life of the window. A `Picture` releases its own: when
//! the last handle goes, its image is queued, and the window drops everything
//! queued before it draws again. That covers every way a cache lets go of a
//! picture, including caches not yet written.

use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::sync::Arc;

use sprite_ui::{App, RenderImage, Window};

/// One decoded image, drawn through `image()`.
#[derive(Debug)]
pub(crate) struct Picture(Arc<RenderImage>);

impl Picture {
    pub(crate) fn new(pixels: image::RgbaImage) -> Option<Arc<Self>> {
        let width = pixels.width();
        let height = pixels.height();
        let image = RenderImage::from_rgba(width, height, pixels.into_raw()).ok()?;
        Some(Arc::new(Self(Arc::new(image))))
    }

    /// What an `img` element draws. Hold the `Picture`, not this, between
    /// frames: only the `Picture` releases the GPU copy.
    pub(crate) fn image(&self) -> Arc<RenderImage> {
        Arc::clone(&self.0)
    }
}

impl Deref for Picture {
    type Target = RenderImage;

    fn deref(&self) -> &RenderImage {
        &self.0
    }
}

thread_local! {
    /// Images whose last `Picture` has gone, waiting for the next window
    /// render. Thread-local, like the Surface image ledger, so parallel tests
    /// never share one.
    static RELEASED: RefCell<Vec<Arc<RenderImage>>> = const { RefCell::new(Vec::new()) };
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
            RELEASED
                .try_with(|released| released.borrow_mut().push(Arc::clone(&self.0)))
                .ok();
        }
    }
}

/// Drops the GPU copy of every picture let go of since the last call, from
/// every window. Called at the start of each window's render, so a copy is
/// released when the window next renders; every way Sprite lets go of a
/// picture also asks for a redraw.
pub(crate) fn release_dropped(_window: &mut Window, cx: &mut App) {
    DRAWS.with(|draws| draws.set(true));
    let released = RELEASED.with(|released| std::mem::take(&mut *released.borrow_mut()));
    for image in released {
        cx.drop_image(image);
    }
}

#[cfg(test)]
pub(crate) fn queued() -> usize {
    RELEASED.with(|released| released.borrow().len())
}

/// How many pictures `run` let go of, counted as a drawing thread would.
#[cfg(test)]
pub(crate) fn released_by(run: impl FnOnce()) -> usize {
    DRAWS.with(|draws| draws.set(true));
    RELEASED.with(|released| released.borrow_mut().clear());
    run();
    RELEASED.with(|released| std::mem::take(&mut *released.borrow_mut()).len())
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
}
