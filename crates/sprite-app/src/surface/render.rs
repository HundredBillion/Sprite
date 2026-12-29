//! Draws a Surface Description: one GPUI element per described element,
//! built fresh on every frame the way GPUI's own views are. Decoded SVGs are
//! kept by their SVG text, so updates that keep an SVG reuse its decode, and
//! an update releases the ones it no longer draws. A frame only asks for a
//! decode; it runs on the background executor, and until it is ready the
//! image draws nothing. Redraws find each decode by its place in the tree,
//! without touching the text.

#[cfg(test)]
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
#[cfg(test)]
#[cfg(feature = "svg-surfaces")]
use std::rc::Rc;
use std::sync::Arc;

use sprite_term::Rgb;
use sprite_ui::{
    AnyElement, Context, ElementId, Entity, InteractiveElement, IntoElement, ParentElement, Pixels,
    SharedString, Size, StatefulInteractiveElement, Styled, div, img, px, rgb,
};

use crate::config::Highlights;
use crate::grid_paint::{GridPaint, GridPaintSpec, pack};
use crate::picture::Picture;
use crate::surface::SurfaceId;
use crate::surface::channel::{SurfaceConnection, event_click};
use crate::surface::description::{Description, Element};
use crate::surface::grid::GridSurface;
use crate::surface::style;
use crate::surface::svg_decode::{SvgDecodes, SvgState};
use crate::terminal_view::TerminalView;
use crate::tokens::{Role, TokenRegistry};

/// The decoded images of one element Surface, kept across frames and across
/// updates for as long as its description draws them.
///
/// Keyed by the SVG text itself: the map hashes it to find an entry and then
/// compares the stored text, so two different SVGs can never share a
/// picture. Elements that draw the same SVG share one decode, and an update
/// that keeps an SVG keeps its decode wherever in the tree it moved.
///
/// The text is looked up once per description, and an image whose decode was
/// still pending once more after any decode finishes. A description may
/// carry megabytes of SVG, so in between, each image's state is kept by its
/// tree-order index and every frame finds it there.
#[derive(Default)]
pub(crate) struct ElementImageCache {
    decodes: SvgDecodes<Arc<str>>,
    /// What each image of the current description had come to when it was
    /// last looked up, by its index in tree order. `None` until that image is
    /// drawn. Emptied by `retain_drawn_by`, which `ElementBody::replace`
    /// calls with every new description. Whenever a decode has settled since
    /// `placed_at`, the images that were pending are forgotten, so the next
    /// frame finds what their decode came to; ready and refused images keep
    /// their place, since neither changes while the description draws them.
    placed: Vec<Option<SvgState>>,
    placed_at: u64,
    #[cfg(test)]
    text_lookups: usize,
}

impl ElementImageCache {
    /// The picture for the image at tree-order `index`, drawing `svg`. `None`
    /// while its decode is pending or once it was refused.
    fn picture(&mut self, index: u64, svg: &str) -> Option<Arc<Picture>> {
        let settled = self.decodes.settled();
        if self.placed_at != settled {
            // Only a pending decode can have changed: a ready picture or a
            // refusal stays as it is until the next description. Forgetting
            // those too would hash every image's text again each time one
            // decode lands.
            for slot in &mut self.placed {
                if matches!(slot, Some(SvgState::Pending)) {
                    *slot = None;
                }
            }
            self.placed_at = settled;
        }
        let index = index as usize;
        if let Some(Some(state)) = self.placed.get(index) {
            return state.picture();
        }
        let state = self.lookup(svg);
        if self.placed.len() <= index {
            self.placed.resize(index + 1, None);
        }
        let picture = state.picture();
        self.placed[index] = Some(state);
        picture
    }

    /// What one SVG has come to. Its decode is queued the first time any
    /// frame or description draws it.
    fn lookup(&mut self, svg: &str) -> SvgState {
        #[cfg(test)]
        {
            self.text_lookups += 1;
        }
        self.decodes.want(svg, || {
            let text: Arc<str> = Arc::from(svg);
            (Arc::clone(&text), text)
        })
    }

    /// Starts the decodes the frames so far asked for. `cx` is the view that
    /// draws this cache; it is told to draw again as each one finishes.
    pub(crate) fn start_decodes<T: 'static>(&self, cx: &mut Context<T>) {
        self.decodes.start(cx);
    }

    /// Keeps the decodes `description` still draws and releases the rest, so
    /// the budget counts only images on screen. A decode refused for lack of
    /// budget is forgotten too, and the next frame tries it again against
    /// whatever the update freed. A document that does not parse, or has too
    /// many filters, stays refused while the description draws it.
    fn retain_drawn_by(&mut self, description: &Description) {
        self.placed.clear();
        let mut drawn = HashSet::new();
        drawn_images(&description.root, &mut drawn);
        self.decodes.retain(|svg| drawn.contains(&**svg));
    }
}

/// The SVG text of every image a description's tree draws.
fn drawn_images<'a>(node: &'a Element, drawn: &mut HashSet<&'a str>) {
    match node {
        Element::Image { svg, .. } => {
            drawn.insert(svg.as_str());
        }
        Element::Box { children, .. } | Element::List { children, .. } => {
            for child in children {
                drawn_images(child, drawn);
            }
        }
        Element::Text { .. }
        | Element::Button { .. }
        | Element::Grid { .. }
        | Element::VirtualList { .. } => {}
    }
}

#[cfg(test)]
#[cfg(feature = "svg-surfaces")]
impl ElementImageCache {
    pub(crate) fn image_for(&self, svg: &str) -> Option<Arc<Picture>> {
        self.decodes.state(svg).and_then(|state| state.picture())
    }

    pub(crate) fn state_for(&self, svg: &str) -> Option<SvgState> {
        self.decodes.state(svg)
    }

    /// The SVG texts the cache holds entries for, sorted.
    pub(crate) fn cached_texts(&self) -> Vec<String> {
        let mut texts: Vec<String> = self
            .decodes
            .keys()
            .iter()
            .map(|svg| svg.to_string())
            .collect();
        texts.sort_unstable();
        texts
    }

    /// How many decodes this cache has started.
    pub(crate) fn decodes(&self) -> usize {
        self.decodes.started().len()
    }

    pub(crate) fn text_lookups(&self) -> usize {
        self.text_lookups
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.decodes.retained_bytes()
    }

    pub(crate) fn queue(&self) -> &SvgDecodes<Arc<str>> {
        &self.decodes
    }
}

/// An element Surface's description, with what it derives from the tree: the
/// decodes it draws and its clickable elements' ids. Both are kept by place in
/// the tree, so they only change with the description: `replace` is the one way
/// to give the body a new one.
pub(crate) struct ElementBody {
    surface: SurfaceId,
    description: Description,
    clicks: Vec<ElementId>,
    images: ElementImageCache,
}

impl ElementBody {
    pub(crate) fn new(surface: SurfaceId, description: Description) -> Self {
        Self {
            surface,
            clicks: click_ids(&description.root, surface),
            description,
            images: ElementImageCache::default(),
        }
    }

    /// Draws `description` from now on. Images it still draws keep their
    /// decode; the rest are released, so the budget counts only what is on
    /// screen.
    pub(crate) fn replace(&mut self, description: Description) {
        self.clicks = click_ids(&description.root, self.surface);
        self.description = description;
        self.images.retain_drawn_by(&self.description);
    }

    pub(crate) fn render(
        &mut self,
        registry: &TokenRegistry,
        connection: &SurfaceConnection,
        host: Option<Entity<TerminalView>>,
    ) -> AnyElement {
        render(
            &self.description,
            &self.clicks,
            self.surface,
            registry,
            connection,
            host,
            &mut self.images,
        )
    }

    /// Starts the decodes the last `render` asked for, on the background
    /// executor. `cx` is the view that draws this body; it is told to draw
    /// again as each one finishes.
    pub(crate) fn start_decodes<T: 'static>(&self, cx: &mut Context<T>) {
        self.images.start_decodes(cx);
    }
}

impl ElementBody {
    /// What this body draws.
    pub(crate) fn description(&self) -> &Description {
        &self.description
    }
}

#[cfg(test)]
#[cfg(feature = "svg-surfaces")]
impl ElementBody {
    pub(crate) fn images(&self) -> &ElementImageCache {
        &self.images
    }
}

/// `clicks` holds the id of each clickable element in `description`, in tree
/// order, as `click_ids` builds them.
fn render(
    description: &Description,
    clicks: &[ElementId],
    surface: SurfaceId,
    registry: &TokenRegistry,
    connection: &SurfaceConnection,
    host: Option<Entity<TerminalView>>,
    images: &mut ElementImageCache,
) -> AnyElement {
    element(
        &description.root,
        surface,
        registry,
        connection,
        &host,
        &mut Walk {
            next: 0,
            clicks: clicks.iter(),
        },
        images,
    )
}

/// What one walk of a description numbers as it goes.
struct Walk<'a> {
    /// The next element's place in tree order, by which an image finds its
    /// decode.
    next: u64,
    /// The ids of the clickable elements not yet reached, in tree order.
    clicks: std::slice::Iter<'a, ElementId>,
}

/// The GPUI id of each clickable element under `root`, in tree order.
///
/// Identified by the event it sends, not by its place in the tree. A press
/// and its release are matched by id, so an update between them that moves
/// another element under the pointer must not hand that element the press.
/// Elements sending the same event are told apart by their order among
/// themselves; mistaking one for another sends the same event either way.
fn click_ids(root: &Element, surface: SurfaceId) -> Vec<ElementId> {
    let mut ids = Vec::new();
    let mut sent: HashMap<&str, usize> = HashMap::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        let (on_click, children) = match node {
            Element::Box {
                on_click, children, ..
            }
            | Element::List {
                on_click, children, ..
            } => (on_click, children.as_slice()),
            Element::Text { on_click, .. } | Element::Button { on_click, .. } => {
                (on_click, &[][..])
            }
            Element::Image { .. } | Element::Grid { .. } | Element::VirtualList { .. } => {
                continue;
            }
        };
        if let Some(name) = on_click {
            #[cfg(test)]
            CLICK_IDS_BUILT.with(|built| built.set(built.get() + 1));
            let occurrence = sent.entry(name.as_str()).or_default();
            ids.push(ElementId::NamedInteger(
                SharedString::from(format!("surface-{}-{name}", surface.0)),
                *occurrence,
            ));
            *occurrence += 1;
        }
        // Reversed onto the stack so the first child is visited first.
        pending.extend(children.iter().rev());
    }
    ids
}

#[cfg(test)]
thread_local! {
    /// How many clickable-element ids this thread has built, counted where
    /// the id's name is formatted, so a test can see what a frame cost.
    static CLICK_IDS_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };

    /// The event name and id of each clickable element this thread has drawn,
    /// in drawing order, so a test can see which id each element was handed.
    static CLICKS_DRAWN: RefCell<Vec<(String, ElementId)>> = const { RefCell::new(Vec::new()) };
}

/// What a grid borrows from the pane it lives in, so it is drawn with the same
/// font, cell, colours, and blink phase as the terminal beside it.
#[derive(Clone)]
pub(crate) struct GridMetrics {
    pub cells: crate::terminal_view::CellMetrics,
    /// The pane's default foreground and background, for a grid that set none.
    pub defaults: (Rgb, Rgb),
    pub blink_on: bool,
    /// Whether the pane has Pane Focus. A grid's cursor follows the terminal's
    /// rule: outlined and steady without it.
    pub focused: bool,
}

/// How many whole cells of this metric fit in a box of this size.
///
/// A part-cell of slack is not a column: the program is told what it can draw
/// in full, and the remainder shows the wrapper's background. A pane not yet
/// measured has no room at all rather than a column of nothing.
pub(crate) fn cells_that_fit(size: Size<Pixels>, metrics: &GridMetrics) -> (u16, u16) {
    let fit = |length: Pixels, cell: Pixels| -> u16 {
        let cell = f32::from(cell);
        if cell <= 0.0 {
            return 0;
        }
        let count = (f32::from(length) / cell).floor();
        if count <= 0.0 {
            0
        } else {
            count.min(f32::from(u16::MAX)) as u16
        }
    };
    (
        fit(size.width, metrics.cells.width()),
        fit(size.height, metrics.cells.height()),
    )
}

/// The grid cell under a window position, as `(row, col)`, clamped to the
/// grid so a position outside the box still addresses its nearest edge cell —
/// which is what the slack around the cells does for a click, and what the
/// release that ends a drag outside the box reports. `None` only when the
/// metric has no cell to measure with.
pub(crate) fn grid_cell_under(
    position: sprite_ui::Point<Pixels>,
    origin: sprite_ui::Point<Pixels>,
    metrics: &GridMetrics,
    cols: u16,
    rows: u16,
) -> Option<(u16, u16)> {
    let size = sprite_term::TerminalSize {
        rows,
        cols,
        cell_width_px: 0,
        cell_height_px: 0,
    };
    crate::grid::cell_at(
        position,
        origin,
        metrics.cells.width(),
        metrics.cells.height(),
        size,
    )
    .map(|cell| (cell.row, cell.column))
}

/// Whole rows from a wheel accumulator as a direction and a count: negative
/// rows are the wheel turning toward the start, which the accumulator spells
/// as toward history. `None` for no whole row yet.
pub(crate) fn wheel_turns(
    rows: i32,
    toward_start: &'static str,
    toward_end: &'static str,
) -> Option<(&'static str, u32)> {
    match rows.signum() {
        -1 => Some((toward_start, rows.unsigned_abs())),
        1 => Some((toward_end, rows.unsigned_abs())),
        _ => None,
    }
}

/// A grid Surface as an element: the terminal's own painter over the grid's
/// rows, inside a box exactly the grid's size so the painter, which fills its
/// parent, lands cell-for-cell.
pub(crate) fn render_grid(
    grid: &mut GridSurface,
    highlights: &Highlights,
    metrics: &GridMetrics,
) -> AnyElement {
    let (default_fg, default_bg) = grid.default_colors(metrics.defaults);
    // A blinking cursor is absent for half of each blink, exactly as the
    // terminal's is; a steady one ignores the phase. The phase is the pane's,
    // and the pane keeps one whenever a hosted grid's cursor blinks, so this
    // holds even for a fill grid with no terminal cursor showing behind it.
    let cursor = Some(grid.cursor_snapshot()).filter(|cursor| metrics.blink_on || !cursor.blinking);
    let rows = grid.positioned_rows(highlights);
    let paint = GridPaint::new(GridPaintSpec {
        rows,
        cursor,
        cursor_color: None,
        default_fg,
        default_bg,
        palette: None,
        cell_width: metrics.cells.width(),
        cell_height: metrics.cells.height(),
        stroke_height: metrics.cells.natural_height(),
        font_family: metrics.cells.family().clone(),
        font_size: metrics.cells.font_size(),
        row_paints: None,
        focused: metrics.focused,
    });
    let width = px(f32::from(metrics.cells.width()) * f32::from(grid.cols()));
    let height = px(f32::from(metrics.cells.height()) * f32::from(grid.rows()));
    div()
        .w(width)
        .h(height)
        .bg(rgb(pack(default_bg)))
        .child(paint)
        .into_any_element()
}

/// A described element's style tokens and colours, put on whatever GPUI
/// element stands for it.
///
/// A grid's wrapper takes this same path, so `style` and `bg` on a grid root
/// mean there what they mean on any other root: there is one styler, not one
/// per body.
pub(crate) fn apply_described_style<E: Styled>(
    mut target: E,
    node: &Element,
    registry: &TokenRegistry,
) -> E {
    let (color, background, border) = match node {
        Element::Box { style, .. }
        | Element::List { style, .. }
        | Element::Text { style, .. }
        | Element::Button { style, .. }
        | Element::Image { style, .. } => {
            target = style::apply_all(target, &style.utilities);
            (&style.color, &style.background, &style.border)
        }
        Element::Grid {
            color, background, ..
        } => (color, background, &None),
        Element::VirtualList { .. } => return target,
    };
    if let Some(color) = color {
        target = target.text_color(rgb(pack(color.resolve(registry, Role::Text))));
    }
    if let Some(background) = background {
        target = target.bg(rgb(pack(background.resolve(registry, Role::Fill))));
    }
    if let Some(border) = border {
        target = target.border_color(rgb(pack(border.resolve(registry, Role::Fill))));
    }
    target
}

fn element(
    node: &Element,
    surface: SurfaceId,
    registry: &TokenRegistry,
    connection: &SurfaceConnection,
    host: &Option<Entity<TerminalView>>,
    walk: &mut Walk<'_>,
    images: &mut ElementImageCache,
) -> AnyElement {
    let index = walk.next;
    walk.next += 1;

    let (mut boxed, text, on_click, children) = match node {
        Element::Image { style, svg } => {
            return match images.picture(index, svg) {
                Some(picture) => {
                    style::apply_all(img(picture.image()), &style.utilities).into_any_element()
                }
                None => div().into_any_element(),
            };
        }
        Element::Box {
            text,
            on_click,
            children,
            ..
        } => (div(), text.as_deref(), on_click, children.as_slice()),
        Element::List {
            text,
            on_click,
            children,
            ..
        } => (
            div().flex().flex_col(),
            text.as_deref(),
            on_click,
            children.as_slice(),
        ),
        Element::Text { text, on_click, .. } => (div(), Some(text.as_str()), on_click, &[][..]),
        Element::Button { text, on_click, .. } => (
            div().cursor_pointer(),
            Some(text.as_str()),
            on_click,
            &[][..],
        ),
        Element::Grid { .. } | Element::VirtualList { .. } => return div().into_any_element(),
    };
    // Taken before the children, which come after this element in tree order.
    // Both walks visit the tree in the same order, so every clickable element
    // finds its id; were one ever missing, the element would draw without its
    // click rather than take down the window.
    let click = on_click
        .as_ref()
        .and_then(|name| walk.clicks.next().map(|id| (name, id.clone())));
    #[cfg(test)]
    if let Some((name, id)) = &click {
        CLICKS_DRAWN.with(|drawn| drawn.borrow_mut().push(((*name).clone(), id.clone())));
    }
    boxed = apply_described_style(boxed, node, registry);
    if let Some(text) = text {
        boxed = boxed.child(SharedString::from(text.to_owned()));
    }
    boxed = boxed.children(
        children
            .iter()
            .map(|child| element(child, surface, registry, connection, host, walk, images)),
    );

    match click {
        None => boxed.into_any_element(),
        Some((name, id)) => {
            let name = name.clone();
            let connection = host.is_none().then(|| connection.clone());
            let host = host.clone();
            boxed
                .id(id)
                .on_click(move |_event, window, cx| {
                    let event = event_click(&name);
                    match &host {
                        Some(host) => host.update(cx, |view, cx| {
                            view.dispatch_surface_event(surface, &event, window, cx);
                        }),
                        None => {
                            if let Some(connection) = &connection {
                                connection.send(&event);
                            }
                        }
                    }
                })
                .into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_socket::LocalStream;

    use serde_json::json;

    use crate::config::Colors;
    use crate::surface::description;
    #[cfg(feature = "svg-surfaces")]
    use crate::surface::svg_decode::{
        self, MAX_CONCURRENT_SVG_DECODES, MAX_FILTER_PRIMITIVE_USES, RefusalKind, SvgState,
        merged_floods, render_svg,
    };
    #[cfg(feature = "svg-surfaces")]
    use sprite_ui::AppContext as _;

    /// Stands in for the view that draws a Surface: a finished decode tells
    /// this entity to draw again.
    #[cfg(feature = "svg-surfaces")]
    struct Owner;

    /// One frame of `description`, as a view draws it: builds the elements,
    /// then starts the decodes that frame asked for.
    #[cfg(feature = "svg-surfaces")]
    fn draw_frame(
        cx: &mut sprite_ui::TestAppContext,
        owner: &Entity<Owner>,
        cache: &mut ElementImageCache,
        description: &Description,
        registry: &TokenRegistry,
        connection: &SurfaceConnection,
    ) {
        owner.update(cx, |_, cx| {
            let _ = render(
                description,
                &[],
                SurfaceId(1),
                registry,
                connection,
                None,
                cache,
            );
            cache.start_decodes(cx);
        });
    }

    #[cfg(feature = "svg-surfaces")]
    #[test]
    fn svg_raster_refuses_oversized_dimensions_and_bytes() {
        let mut accepted = Vec::new();
        for (width, height, target) in [(4097, 1, None), (1, 300, Some(16.0)), (2049, 2048, None)] {
            let svg = format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='{width}' height='{height}'/>"
            );
            if render_svg(&svg, target).is_some() {
                accepted.push((width, height, target));
            }
        }
        assert!(
            accepted.is_empty(),
            "oversized rasters accepted: {accepted:?}"
        );
    }

    #[cfg(feature = "svg-surfaces")]
    #[test]
    fn svg_raster_requires_positive_finite_target_width() {
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='2' height='3'/>";
        for target in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(render_svg(svg, Some(target)).is_none());
        }
        let image = render_svg(svg, Some(3.0)).unwrap();
        assert_eq!(image.pixels().len(), 3 * 5 * 4);
    }

    #[cfg(feature = "svg-surfaces")]
    #[sprite_ui::test]
    fn element_image_cache_bounds_retained_pixels_and_resets(cx: &mut sprite_ui::TestAppContext) {
        let (ours, _peer) = LocalStream::pair().unwrap();
        let connection = SurfaceConnection::new(&ours).unwrap();
        let registry = TokenRegistry::new(&Colors::default());
        // Distinct texts: identical SVGs would share a single decode.
        let svg = |n: usize| {
            format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='2048' height='2048'><desc>{n}</desc></svg>"
            )
        };
        let nodes = (0..5)
            .map(|n| json!({"kind":"image","svg":svg(n)}))
            .collect::<Vec<_>>();
        let document = description::parse(
            &json!({"version":1,"root":{"kind":"box","children":nodes}}),
            &registry,
        )
        .unwrap()
        .description;
        let owner = cx.new(|_| Owner);
        let mut cache = ElementImageCache::default();
        draw_frame(cx, &owner, &mut cache, &document, &registry, &connection);
        cx.run_until_parked();
        let retained: usize = (0..5)
            .filter_map(|n| cache.image_for(&svg(n)))
            .map(|image| image.pixels().len())
            .sum();
        assert_eq!(retained, 64 * 1024 * 1024);
        assert_eq!(cache.retained_bytes(), 64 * 1024 * 1024);
        // Two decodes run at once and either may finish first, so which of
        // the five misses out is not fixed; that exactly one does is.
        let refused: Vec<usize> = (0..5)
            .filter(|n| {
                matches!(
                    cache.state_for(&svg(*n)),
                    Some(SvgState::Refused(RefusalKind::OverBudget))
                )
            })
            .collect();
        assert_eq!(refused.len(), 1, "exactly one image is over the budget");
        let kept = (0..5).find(|n| !refused.contains(n)).unwrap();
        let first = cache.image_for(&svg(kept)).unwrap().id();
        draw_frame(cx, &owner, &mut cache, &document, &registry, &connection);
        cx.run_until_parked();
        assert_eq!(cache.image_for(&svg(kept)).unwrap().id(), first);
        assert!(
            cache.image_for(&svg(refused[0])).is_none(),
            "redrawing the same description does not retry it"
        );
        cache = ElementImageCache::default();
        let fresh = description::parse(
            &json!({"version":1,"root":{"kind":"image","svg":svg(4)}}),
            &registry,
        )
        .unwrap()
        .description;
        draw_frame(cx, &owner, &mut cache, &fresh, &registry, &connection);
        cx.run_until_parked();
        assert!(cache.image_for(&svg(4)).is_some());
    }

    #[cfg(feature = "svg-surfaces")]
    #[sprite_ui::test]
    fn retaining_a_new_description_releases_what_it_does_not_draw_and_retries_what_did_not_fit(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        let (ours, _peer) = LocalStream::pair().unwrap();
        let connection = SurfaceConnection::new(&ours).unwrap();
        let registry = TokenRegistry::new(&Colors::default());
        // Each one is a distinct 16 MiB raster: four fill the 64 MiB budget.
        let svg = |n: usize| {
            format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='2048' height='2048'><desc>{n}</desc></svg>"
            )
        };
        let document = |numbers: &[usize]| {
            description::parse(
                &json!({"version":1,"root":{"kind":"box","children":numbers
                    .iter()
                    .map(|n| json!({"kind":"image","svg":svg(*n)}))
                    .collect::<Vec<_>>()}}),
                &registry,
            )
            .unwrap()
            .description
        };
        let owner = cx.new(|_| Owner);
        let mut cache = ElementImageCache::default();
        draw_frame(
            cx,
            &owner,
            &mut cache,
            &document(&[0, 1, 2, 3, 4]),
            &registry,
            &connection,
        );
        cx.run_until_parked();
        let refused = (0..5)
            .find(|n| cache.image_for(&svg(*n)).is_none())
            .expect("one image is over the budget");
        let kept_number = (0..5).find(|n| *n != refused).unwrap();
        let kept = cache.image_for(&svg(kept_number)).unwrap();
        let decodes = cache.decodes();

        let next = document(&[kept_number, refused]);
        cache.retain_drawn_by(&next);
        assert_eq!(cache.retained_bytes(), 16 * 1024 * 1024);
        assert!(
            cache.state_for(&svg(refused)).is_none(),
            "a refusal for lack of budget is forgotten with the old description"
        );
        draw_frame(cx, &owner, &mut cache, &next, &registry, &connection);
        cx.run_until_parked();
        // Entries hold the full SVG text and a lookup compares it, so the
        // cache holds exactly the two texts drawn, each under its own text.
        let mut drawn = vec![svg(kept_number), svg(refused)];
        drawn.sort_unstable();
        assert_eq!(cache.cached_texts(), drawn);
        assert!(Arc::ptr_eq(
            &kept,
            &cache.image_for(&svg(kept_number)).unwrap()
        ));
        assert!(
            cache.image_for(&svg(refused)).is_some(),
            "the update freed room for it"
        );
        assert_eq!(cache.decodes(), decodes + 1);
        assert_eq!(cache.retained_bytes(), 32 * 1024 * 1024);
    }

    /// A description may carry megabytes of SVG text. It is looked up by that
    /// text once per description, and an image still waiting for its decode
    /// once more after a decode finishes; every other frame finds each image
    /// by its place in the tree, so a repaint never hashes or compares the
    /// text.
    #[cfg(feature = "svg-surfaces")]
    #[sprite_ui::test]
    fn an_unchanged_description_never_looks_its_svg_text_up_again(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        let (ours, _peer) = LocalStream::pair().unwrap();
        let connection = SurfaceConnection::new(&ours).unwrap();
        let registry = TokenRegistry::new(&Colors::default());
        let svg = |n: usize| {
            format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='4' height='4'><desc>{n}</desc></svg>"
            )
        };
        let document = |numbers: &[usize]| {
            description::parse(
                &json!({"version":1,"root":{"kind":"box","children":numbers
                    .iter()
                    .map(|n| json!({"kind":"box","children":[{"kind":"image","svg":svg(*n)}]}))
                    .collect::<Vec<_>>()}}),
                &registry,
            )
            .unwrap()
            .description
        };
        let owner = cx.new(|_| Owner);
        let mut cache = ElementImageCache::default();
        let first = document(&[0, 1, 0]);
        draw_frame(cx, &owner, &mut cache, &first, &registry, &connection);
        assert_eq!(cache.text_lookups(), 3, "the first frame finds each image");
        assert_eq!(cache.decodes(), 2, "the repeated SVG shares one decode");
        cx.run_until_parked();
        draw_frame(cx, &owner, &mut cache, &first, &registry, &connection);
        assert_eq!(
            cache.text_lookups(),
            6,
            "the frame after the decodes finished finds each image once more"
        );
        let shown = cache.image_for(&svg(1)).unwrap();
        for _ in 0..5 {
            draw_frame(cx, &owner, &mut cache, &first, &registry, &connection);
        }
        assert_eq!(
            cache.text_lookups(),
            6,
            "later frames find every picture by position"
        );
        assert!(Arc::ptr_eq(&shown, &cache.image_for(&svg(1)).unwrap()));

        // An update is looked up afresh, once, and keeps the decodes it still
        // draws wherever they moved in the tree.
        let moved = document(&[1, 2]);
        cache.retain_drawn_by(&moved);
        draw_frame(cx, &owner, &mut cache, &moved, &registry, &connection);
        assert_eq!(cache.text_lookups(), 8);
        cx.run_until_parked();
        draw_frame(cx, &owner, &mut cache, &moved, &registry, &connection);
        draw_frame(cx, &owner, &mut cache, &moved, &registry, &connection);
        assert_eq!(
            cache.text_lookups(),
            9,
            "only the image that was still pending is found again once its decode settles; \
             the one already drawn keeps its place"
        );
        assert_eq!(cache.decodes(), 3, "only the new SVG is decoded");
        assert!(Arc::ptr_eq(&shown, &cache.image_for(&svg(1)).unwrap()));
    }

    /// A clickable element's id names the event it sends, so building it
    /// formats a string. That is done once per description, not per frame.
    #[test]
    fn an_unchanged_description_builds_its_click_ids_once() {
        let (ours, _peer) = LocalStream::pair().unwrap();
        let connection = SurfaceConnection::new(&ours).unwrap();
        let registry = TokenRegistry::new(&Colors::default());
        let document = |names: &[&str]| {
            description::parse(
                &json!({"version":1,"root":{"kind":"box","children":names
                    .iter()
                    .map(|name| json!({"kind":"button","text":name,"on_click":name}))
                    .collect::<Vec<_>>()}}),
                &registry,
            )
            .unwrap()
            .description
        };
        let built = || CLICK_IDS_BUILT.with(|built| built.get());
        let start = built();
        let mut body = ElementBody::new(SurfaceId(1), document(&["a", "b", "a"]));
        for _ in 0..6 {
            let _ = body.render(&registry, &connection, None);
        }
        assert_eq!(
            built() - start,
            3,
            "one id per clickable, built once for all six frames"
        );

        body.replace(document(&["b"]));
        for _ in 0..3 {
            let _ = body.render(&registry, &connection, None);
        }
        assert_eq!(built() - start, 4, "an update builds its own ids, once");
    }

    #[test]
    fn click_ids_and_element_walk_the_tree_in_the_same_order() {
        let (ours, _peer) = LocalStream::pair().unwrap();
        let connection = SurfaceConnection::new(&ours).unwrap();
        let registry = TokenRegistry::new(&Colors::default());
        let document = description::parse(
            &json!({"version":1,"root":{"kind":"box","on_click":"outer","children":[
                {"kind":"button","text":"a","on_click":"a"},
                {"kind":"list","on_click":"inner","children":[
                    {"kind":"text","text":"plain"},
                    {"kind":"box","children":[{"kind":"text","text":"b","on_click":"b"}]},
                ]},
                {"kind":"button","text":"c","on_click":"c"},
            ]}}),
            &registry,
        )
        .unwrap()
        .description;
        let clicks = click_ids(&document.root, SurfaceId(1));
        CLICKS_DRAWN.with(|drawn| drawn.borrow_mut().clear());
        let _ = render(
            &document,
            &clicks,
            SurfaceId(1),
            &registry,
            &connection,
            None,
            &mut ElementImageCache::default(),
        );
        let drawn = CLICKS_DRAWN.with(|drawn| drawn.take());
        assert_eq!(drawn.len(), clicks.len(), "every clickable drew with an id");
        for (name, id) in &drawn {
            assert_eq!(
                id,
                &ElementId::NamedInteger(SharedString::from(format!("surface-1-{name}")), 0),
                "the element sending {name} was handed its own id"
            );
        }
        let names: Vec<&str> = drawn.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["outer", "a", "inner", "b", "c"]);
    }

    #[cfg(feature = "svg-surfaces")]
    #[test]
    fn text_only_svg_renders_visible_pixels() {
        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='200' height='40'><text x='4' y='29' font-family='sans-serif' font-size='28' fill='white'>Sprite</text></svg>";
        let image = render_svg(svg, None).expect("SVG decodes");
        assert!(
            image
                .pixels()
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] > 0)
        );
    }

    #[cfg(feature = "svg-surfaces")]
    #[sprite_ui::test]
    fn legacy_image_redraw_reuses_decode_and_new_cache_decodes_changed_svg(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        let (ours, _theirs) = LocalStream::pair().unwrap();
        let connection = SurfaceConnection::new(&ours).unwrap();
        let registry = TokenRegistry::new(&Colors::default());
        let svg = |color: &str| {
            format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='4' height='4'><rect width='4' height='4' fill='{color}'/></svg>"
            )
        };
        let document = |color: &str| {
            description::parse(
                &json!({"version":1,"root":{"kind":"image","style":"w_4 h_4","svg":svg(color)}}),
                &registry,
            )
            .unwrap()
            .description
        };
        let owner = cx.new(|_| Owner);
        let blue = document("blue");
        let mut cache = ElementImageCache::default();
        draw_frame(cx, &owner, &mut cache, &blue, &registry, &connection);
        cx.run_until_parked();
        let first = cache.image_for(&svg("blue")).unwrap();
        draw_frame(cx, &owner, &mut cache, &blue, &registry, &connection);
        cx.run_until_parked();
        assert!(Arc::ptr_eq(&first, &cache.image_for(&svg("blue")).unwrap()));
        let first_id = first.id();
        drop(first);
        let red = document("red");
        cache = ElementImageCache::default();
        draw_frame(cx, &owner, &mut cache, &red, &registry, &connection);
        cx.run_until_parked();
        let second = cache.image_for(&svg("red")).unwrap();
        assert_eq!(&second.pixels()[..4], &[255, 0, 0, 255]);
        assert_ne!(second.id(), first_id);
    }

    #[test]
    fn every_kind_becomes_an_element_without_a_window() {
        let (ours, _theirs) = LocalStream::pair().expect("socket pair");
        let connection = SurfaceConnection::new(&ours).expect("connection");
        let registry = TokenRegistry::new(&Colors::default());
        let parsed = description::parse(
            &json!({
                "version": 1,
                "root": { "kind": "box", "style": "flex flex_col gap_2 p_3", "bg": "terminal.background",
                    "children": [
                        { "kind": "text", "text": "Files", "style": "text_sm font_bold", "color": "#c0caf5" },
                        { "kind": "list", "children": [
                            { "kind": "box", "style": "flex flex_row items_center gap_2", "on_click": "row-1", "children": [
                                { "kind": "image", "style": "w_4 h_4",
                                  "svg": "<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'><circle cx='8' cy='8' r='6' fill='#7aa2f7'/></svg>" },
                                { "kind": "text", "text": "src", "color": "ansi.4" }
                            ] }
                        ] },
                        { "kind": "button", "text": "Refresh", "on_click": "refresh", "border": "ansi.4", "style": "border_1 rounded_sm px_2" }
                    ] }
            }),
            &registry,
        )
        .expect("a valid description");

        // Building the element tree needs no window; that is the property
        // this test locks down, since every frame rebuilds it.
        let _element =
            ElementBody::new(SurfaceId(1), parsed.description).render(&registry, &connection, None);
    }

    #[test]
    fn a_grid_roots_colours_dress_its_wrapper_exactly_as_a_box_roots_do() {
        let registry = TokenRegistry::new(&Colors::default());
        let style_of = |root: serde_json::Value| {
            let parsed = description::parse(&json!({ "version": 1, "root": root }), &registry)
                .expect("a valid description");
            let mut dressed = apply_described_style(div(), &parsed.description.root, &registry);
            dressed.style().clone()
        };

        // No `style` here: a grid root refuses utility tokens, because the
        // pane sizes and places its wrapper. Its colours are all it dresses
        // the wrapper with, and those go through the same styler a box uses.
        let dress = |kind: serde_json::Value| {
            let mut root = kind;
            let object = root.as_object_mut().expect("an object");
            object.insert("bg".into(), json!("terminal.background"));
            object.insert("color".into(), json!("#c0caf5"));
            root
        };
        let grid = style_of(dress(json!({ "kind": "grid", "cols": 8, "rows": 2 })));
        assert_eq!(
            grid,
            style_of(dress(json!({ "kind": "box" }))),
            "there is one styler, so a grid root is dressed like a box root"
        );
        assert!(
            grid.background.is_some(),
            "the bg reached the wrapper, where it shows in the slack \
             between the cell box and the edge"
        );

        // A grid root that asks for nothing still leaves the wrapper bare.
        let mut bare = div();
        assert_eq!(
            style_of(json!({ "kind": "grid", "cols": 8, "rows": 2 })),
            bare.style().clone()
        );
    }

    #[test]
    fn a_box_holds_the_whole_cells_that_fit_it_and_no_part_of_one() {
        use sprite_ui::size;

        let metrics = GridMetrics {
            cells: crate::terminal_view::CellMetrics::fixture(8.0, 16.0),
            defaults: (
                crate::tokens::unpack(0xd8d8e0),
                crate::tokens::unpack(0x101014),
            ),
            blink_on: true,
            focused: true,
        };

        assert_eq!(
            cells_that_fit(size(px(800.0), px(640.0)), &metrics),
            (100, 40),
            "exact multiples"
        );
        assert_eq!(
            cells_that_fit(size(px(804.0), px(647.0)), &metrics),
            (100, 40),
            "a part-cell of slack is not a column or a row"
        );
        assert_eq!(cells_that_fit(size(px(0.0), px(0.0)), &metrics), (0, 0));
        assert_eq!(
            cells_that_fit(size(px(4.0), px(8.0)), &metrics),
            (0, 0),
            "smaller than one cell holds none"
        );
        assert_eq!(
            cells_that_fit(size(px(-10.0), px(640.0)), &metrics),
            (0, 40),
            "a negative length is no room, not a wrapped count"
        );

        // A grid whose metrics have not been measured yet has no room at all.
        let unmeasured = GridMetrics {
            cells: crate::terminal_view::CellMetrics::fixture(0.0, 0.0),
            ..metrics
        };
        assert_eq!(
            cells_that_fit(size(px(800.0), px(640.0)), &unmeasured),
            (0, 0)
        );
    }

    #[test]
    fn a_grid_becomes_an_element_without_a_window() {
        use crate::surface::grid::{GridSurface, parse_ops};

        let mut grid = GridSurface::new(4, 2);
        grid.apply_all(
            parse_ops(&json!({ "type": "batch", "ops": [
                { "type": "highlights", "define": { "1": { "bold": true } }, "groups": { "Keyword": 1 } },
                { "type": "rows", "rows": [{ "row": 0, "cells": [["l", 1], ["e"], ["t"], [" ", 0]] }] },
                { "type": "cursor", "row": 0, "col": 3 }
            ] }))
            .expect("ops"),
        )
        .expect("apply");
        let metrics = GridMetrics {
            cells: crate::terminal_view::CellMetrics::fixture(8.0, 16.0),
            defaults: (
                crate::tokens::unpack(0xd8d8e0),
                crate::tokens::unpack(0x101014),
            ),
            blink_on: true,
            focused: true,
        };
        // As for element Surfaces: the tree is rebuilt every frame and needs no
        // window to build; only painting does.
        let _element = render_grid(&mut grid, &crate::config::Highlights::default(), &metrics);
    }

    fn metrics(cell_width: f32, cell_height: f32) -> GridMetrics {
        GridMetrics {
            cells: crate::terminal_view::CellMetrics::fixture(cell_width, cell_height),
            defaults: (
                Rgb { r: 0, g: 0, b: 0 },
                Rgb {
                    r: 255,
                    g: 255,
                    b: 255,
                },
            ),
            blink_on: true,
            focused: true,
        }
    }

    #[test]
    fn a_pointer_inside_the_grid_lands_in_its_cell() {
        let origin = sprite_ui::point(px(100.0), px(50.0));
        let position = sprite_ui::point(px(100.0 + 8.0 * 5.0 + 3.0), px(50.0 + 16.0 * 2.0 + 1.0));
        assert_eq!(
            grid_cell_under(position, origin, &metrics(8.0, 16.0), 80, 24),
            Some((2, 5))
        );
    }

    #[test]
    fn a_pointer_outside_the_grid_is_clamped_to_its_edge() {
        let origin = sprite_ui::point(px(0.0), px(0.0));
        let far = sprite_ui::point(px(10_000.0), px(-40.0));
        assert_eq!(
            grid_cell_under(far, origin, &metrics(8.0, 16.0), 80, 24),
            Some((0, 79))
        );
    }

    #[test]
    fn a_grid_with_no_cell_size_has_no_cell_under_the_pointer() {
        let origin = sprite_ui::point(px(0.0), px(0.0));
        assert_eq!(
            grid_cell_under(origin, origin, &metrics(0.0, 16.0), 80, 24),
            None
        );
    }

    #[test]
    fn wheel_turns_name_a_direction_and_a_count() {
        assert_eq!(wheel_turns(-3, "up", "down"), Some(("up", 3)));
        assert_eq!(wheel_turns(2, "up", "down"), Some(("down", 2)));
        assert_eq!(wheel_turns(0, "up", "down"), None);
    }

    #[cfg(feature = "svg-surfaces")]
    #[sprite_ui::test]
    fn a_pending_image_draws_nothing_and_nothing_is_rasterised_until_the_executor_runs(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        let (ours, _peer) = LocalStream::pair().unwrap();
        let connection = SurfaceConnection::new(&ours).unwrap();
        let registry = TokenRegistry::new(&Colors::default());
        let svg = merged_floods(4, 64);
        let document = description::parse(
            &json!({"version":1,"root":{"kind":"image","svg":svg}}),
            &registry,
        )
        .unwrap()
        .description;
        let owner = cx.new(|_| Owner);
        let notified = Rc::new(std::cell::Cell::new(0usize));
        let counter = Rc::clone(&notified);
        let _observer =
            cx.update(|cx| cx.observe(&owner, move |_, _| counter.set(counter.get() + 1)));
        let rasterised = svg_decode::rasterised();
        let mut cache = ElementImageCache::default();

        draw_frame(cx, &owner, &mut cache, &document, &registry, &connection);
        assert!(matches!(cache.state_for(&svg), Some(SvgState::Pending)));
        assert!(
            cache.image_for(&svg).is_none(),
            "a pending image draws nothing"
        );
        assert_eq!(cache.queue().in_flight(), 1);
        assert_eq!(
            svg_decode::rasterised(),
            rasterised,
            "the frame rasterised nothing"
        );

        cx.run_until_parked();
        assert!(matches!(cache.state_for(&svg), Some(SvgState::Ready(_))));
        assert_eq!(svg_decode::rasterised(), rasterised + 1);
        assert!(
            notified.get() > 0,
            "the view that drew the image was told it is ready"
        );
    }

    #[cfg(feature = "svg-surfaces")]
    #[sprite_ui::test]
    fn a_document_over_the_filter_cap_is_refused_never_rasterised_and_not_tried_again(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        let (ours, _peer) = LocalStream::pair().unwrap();
        let connection = SurfaceConnection::new(&ours).unwrap();
        let registry = TokenRegistry::new(&Colors::default());
        // That many flood results plus the merge: one use past the cap.
        let svg = merged_floods(MAX_FILTER_PRIMITIVE_USES, 64);
        let document = description::parse(
            &json!({"version":1,"root":{"kind":"image","svg":svg}}),
            &registry,
        )
        .unwrap()
        .description;
        let owner = cx.new(|_| Owner);
        let rasterised = svg_decode::rasterised();
        let mut cache = ElementImageCache::default();

        draw_frame(cx, &owner, &mut cache, &document, &registry, &connection);
        cx.run_until_parked();
        assert!(matches!(
            cache.state_for(&svg),
            Some(SvgState::Refused(RefusalKind::TooComplex))
        ));
        assert_eq!(
            svg_decode::rasterised(),
            rasterised,
            "the refused document was never rasterised"
        );

        // An update that still draws it keeps the refusal instead of
        // decoding it again.
        cache.retain_drawn_by(&document);
        draw_frame(cx, &owner, &mut cache, &document, &registry, &connection);
        cx.run_until_parked();
        assert!(matches!(
            cache.state_for(&svg),
            Some(SvgState::Refused(RefusalKind::TooComplex))
        ));
        assert_eq!(cache.decodes(), 1, "a refused document is decoded once");
    }

    #[cfg(feature = "svg-surfaces")]
    #[sprite_ui::test]
    fn a_cache_decodes_at_most_two_images_at_a_time_in_the_order_they_were_drawn(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        let (ours, _peer) = LocalStream::pair().unwrap();
        let connection = SurfaceConnection::new(&ours).unwrap();
        let registry = TokenRegistry::new(&Colors::default());
        let svg = |n: usize| {
            format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='4' height='4'><desc>{n}</desc></svg>"
            )
        };
        let document = description::parse(
            &json!({"version":1,"root":{"kind":"box","children":(0..5)
                .map(|n| json!({"kind":"image","svg":svg(n)}))
                .collect::<Vec<_>>()}}),
            &registry,
        )
        .unwrap()
        .description;
        let in_order = |count: usize| {
            (0..count)
                .map(|n| Arc::<str>::from(svg(n)))
                .collect::<Vec<_>>()
        };
        let owner = cx.new(|_| Owner);
        let mut cache = ElementImageCache::default();

        draw_frame(cx, &owner, &mut cache, &document, &registry, &connection);
        assert_eq!(cache.queue().in_flight(), MAX_CONCURRENT_SVG_DECODES);
        assert_eq!(
            cache.queue().started(),
            in_order(2),
            "the first two drawn start first"
        );
        assert!((0..5).all(|n| matches!(cache.state_for(&svg(n)), Some(SvgState::Pending))));

        cx.run_until_parked();
        assert_eq!(
            cache.queue().started(),
            in_order(5),
            "the rest started oldest first"
        );
        assert_eq!(cache.queue().peak_in_flight(), MAX_CONCURRENT_SVG_DECODES);
        assert_eq!(cache.queue().in_flight(), 0);
        assert!((0..5).all(|n| cache.image_for(&svg(n)).is_some()));
    }

    #[cfg(feature = "svg-surfaces")]
    #[sprite_ui::test]
    fn a_decode_that_finishes_after_its_image_left_the_description_is_discarded(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        let (ours, _peer) = LocalStream::pair().unwrap();
        let connection = SurfaceConnection::new(&ours).unwrap();
        let registry = TokenRegistry::new(&Colors::default());
        let svg = |n: usize| {
            format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='4' height='4'><desc>{n}</desc></svg>"
            )
        };
        let document = |n: usize| {
            description::parse(
                &json!({"version":1,"root":{"kind":"image","svg":svg(n)}}),
                &registry,
            )
            .unwrap()
            .description
        };
        let owner = cx.new(|_| Owner);
        let mut cache = ElementImageCache::default();

        draw_frame(cx, &owner, &mut cache, &document(0), &registry, &connection);
        assert_eq!(cache.queue().in_flight(), 1);
        let next = document(1);
        cache.retain_drawn_by(&next);
        cx.run_until_parked();
        assert!(
            cache.state_for(&svg(0)).is_none(),
            "the finished decode of an image no longer drawn was discarded"
        );
        assert_eq!(cache.retained_bytes(), 0, "and charged nothing");

        draw_frame(cx, &owner, &mut cache, &next, &registry, &connection);
        cx.run_until_parked();
        assert!(cache.image_for(&svg(1)).is_some());
        assert_eq!(cache.retained_bytes(), 4 * 4 * 4);
    }

    #[cfg(feature = "svg-surfaces")]
    #[sprite_ui::test]
    fn a_decode_refused_for_a_budget_an_update_has_since_freed_is_tried_again(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        let (ours, _peer) = LocalStream::pair().unwrap();
        let connection = SurfaceConnection::new(&ours).unwrap();
        let registry = TokenRegistry::new(&Colors::default());
        // Each one is a distinct 16 MiB raster: four fill the 64 MiB budget.
        let svg = |n: usize| {
            format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='2048' height='2048'><desc>{n}</desc></svg>"
            )
        };
        let document = |numbers: &[usize]| {
            description::parse(
                &json!({"version":1,"root":{"kind":"box","children":numbers
                    .iter()
                    .map(|n| json!({"kind":"image","svg":svg(*n)}))
                    .collect::<Vec<_>>()}}),
                &registry,
            )
            .unwrap()
            .description
        };
        let owner = cx.new(|_| Owner);
        let mut cache = ElementImageCache::default();
        let full = document(&[0, 1, 2, 3]);
        draw_frame(cx, &owner, &mut cache, &full, &registry, &connection);
        cx.run_until_parked();
        assert_eq!(cache.retained_bytes(), 64 * 1024 * 1024);

        // The fifth image starts with no budget left...
        let crowded = document(&[0, 1, 2, 3, 4]);
        cache.retain_drawn_by(&crowded);
        draw_frame(cx, &owner, &mut cache, &crowded, &registry, &connection);
        assert_eq!(cache.queue().in_flight(), 1);
        // ...and an update frees the whole budget before it finishes.
        cache.retain_drawn_by(&document(&[4]));
        assert_eq!(cache.retained_bytes(), 0);
        cx.run_until_parked();
        assert!(
            matches!(cache.state_for(&svg(4)), Some(SvgState::Ready(_))),
            "the refusal came from a budget that is no longer the one left: {:?}",
            cache.state_for(&svg(4))
        );
        assert_eq!(cache.retained_bytes(), 16 * 1024 * 1024);
    }

    #[cfg(feature = "svg-surfaces")]
    #[sprite_ui::test]
    fn a_decode_for_an_image_dropped_and_drawn_again_is_installed_once(
        cx: &mut sprite_ui::TestAppContext,
    ) {
        let (ours, _peer) = LocalStream::pair().unwrap();
        let connection = SurfaceConnection::new(&ours).unwrap();
        let registry = TokenRegistry::new(&Colors::default());
        let svg = |n: usize| {
            format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='4' height='4'><desc>{n}</desc></svg>"
            )
        };
        let document = |n: usize| {
            description::parse(
                &json!({"version":1,"root":{"kind":"image","svg":svg(n)}}),
                &registry,
            )
            .unwrap()
            .description
        };
        let owner = cx.new(|_| Owner);
        let mut cache = ElementImageCache::default();
        let drawn = document(0);

        draw_frame(cx, &owner, &mut cache, &drawn, &registry, &connection);
        cache.retain_drawn_by(&document(1));
        cache.retain_drawn_by(&drawn);
        draw_frame(cx, &owner, &mut cache, &drawn, &registry, &connection);
        assert_eq!(
            cache.queue().in_flight(),
            2,
            "the dropped decode and the new one both run"
        );
        cx.run_until_parked();
        assert!(cache.image_for(&svg(0)).is_some());
        assert_eq!(
            cache.retained_bytes(),
            4 * 4 * 4,
            "only the decode the entry is waiting for was installed"
        );
    }
}
