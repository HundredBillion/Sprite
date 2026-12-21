//! Paint scene graph, `BoundsTree` draw-order batching, paint recordings, and GPU submission.

use std::ops::Range;

#[cfg(any(test, feature = "test-support"))]
use crate::geometry::Rgba;
use crate::geometry::{
    Background, BackgroundTag, BorderStyle, Bounds, ContentMask, Corners, DevicePixels, Edges,
    Hsla, Pixels, Point, ScaledPixels, Size, point, px, size,
};
use crate::gpu::{
    AtlasTile, GlyphPrimitive, GpuBackend, GridCellInstance, GridDecorationInstance, PathPrimitive,
    PathVertex as GpuPathVertex, QuadPrimitive, SpritePrimitive, TexturePlacementRef,
    UnderlinePrimitive,
};
#[cfg(any(test, feature = "test-support"))]
use crate::gpu::{DrawnKind, DrawnPrimitive, TextureLayer};
use crate::id::TextureId;
use crate::platform::AnyWindowHandle;

/// Draw-order tag assigned to primitives and non-contained layers.
pub type DrawOrder = u32;

#[derive(Debug, Clone)]
enum BoundsNode<U> {
    Leaf {
        bounds: Bounds<U>,
        order: DrawOrder,
    },
    Internal {
        bounds: Bounds<U>,
        max_order: DrawOrder,
        left: usize,
        right: usize,
    },
}

impl<U> BoundsNode<U> {
    fn bounds(&self) -> &Bounds<U> {
        match self {
            Self::Leaf { bounds, .. } | Self::Internal { bounds, .. } => bounds,
        }
    }

    fn max_order(&self) -> DrawOrder {
        match self {
            Self::Leaf { order, .. } => *order,
            Self::Internal { max_order, .. } => *max_order,
        }
    }
}

/// Pure-Rust R-tree tracking non-overlapping vs. overlapping bounding regions for draw ordering.
#[derive(Debug, Clone)]
pub struct BoundsTree<U> {
    root: Option<usize>,
    nodes: Vec<BoundsNode<U>>,
    leaf_count: usize,
    stack: Vec<usize>,
}

impl<U> Default for BoundsTree<U> {
    fn default() -> Self {
        Self {
            root: None,
            nodes: Vec::new(),
            leaf_count: 0,
            stack: Vec::new(),
        }
    }
}

impl<U> BoundsTree<U>
where
    U: Copy
        + Ord
        + std::fmt::Debug
        + Default
        + std::ops::Add<Output = U>
        + std::ops::Sub<Output = U>
        + crate::geometry::Half,
{
    /// Clears all regions from the tree.
    pub fn clear(&mut self) {
        self.root = None;
        self.nodes.clear();
        self.leaf_count = 0;
        self.stack.clear();
    }

    /// Returns the number of inserted distinct bounding regions.
    pub fn len(&self) -> usize {
        self.leaf_count
    }

    /// Returns `true` if no regions have been inserted.
    pub fn is_empty(&self) -> bool {
        self.leaf_count == 0
    }

    /// Inserts `new_bounds`, returning a [`DrawOrder`] strictly greater than every
    /// intersecting prior region.
    pub fn insert(&mut self, new_bounds: Bounds<U>) -> DrawOrder {
        let Some(mut index) = self.root else {
            let leaf = self.push_leaf(new_bounds, 1);
            self.root = Some(leaf);
            return 1;
        };

        let mut max_intersecting_order: DrawOrder = 0;
        self.stack.clear();

        while let Some(BoundsNode::Internal {
            bounds,
            left,
            right,
            ..
        }) = self.nodes.get_mut(index)
        {
            *bounds = bounds.union(&new_bounds);
            let (left, right) = (*left, *right);

            self.stack.push(index);
            let left_cost = self.nodes.get(left).map_or(U::default(), |n| {
                new_bounds.union(n.bounds()).half_perimeter()
            });
            let right_cost = self.nodes.get(right).map_or(U::default(), |n| {
                new_bounds.union(n.bounds()).half_perimeter()
            });

            if left_cost < right_cost {
                max_intersecting_order =
                    self.find_max_ordering(right, &new_bounds, max_intersecting_order);
                index = left;
            } else {
                max_intersecting_order =
                    self.find_max_ordering(left, &new_bounds, max_intersecting_order);
                index = right;
            }
        }

        let sibling = index;
        if let Some(BoundsNode::Leaf { bounds, order }) = self.nodes.get(sibling)
            && bounds.intersects(&new_bounds)
        {
            max_intersecting_order = max_intersecting_order.max(*order);
        }

        let order = max_intersecting_order.saturating_add(1);
        let new_leaf = self.push_leaf(new_bounds, order);
        let new_parent = self.push_internal(sibling, new_leaf);

        if let Some(&old_parent) = self.stack.last() {
            if let Some(BoundsNode::Internal { left, right, .. }) = self.nodes.get_mut(old_parent) {
                if *left == sibling {
                    *left = new_parent;
                } else {
                    *right = new_parent;
                }
            }
        } else {
            self.root = Some(new_parent);
        }

        while let Some(node_idx) = self.stack.pop() {
            let max_child = match self.nodes.get(node_idx) {
                Some(BoundsNode::Internal { left, right, .. }) => {
                    let lo = self.nodes.get(*left).map_or(0, BoundsNode::max_order);
                    let ro = self.nodes.get(*right).map_or(0, BoundsNode::max_order);
                    lo.max(ro)
                }
                _ => continue,
            };
            if let Some(BoundsNode::Internal { max_order, .. }) = self.nodes.get_mut(node_idx) {
                *max_order = (*max_order).max(max_child);
            }
        }

        order
    }

    fn find_max_ordering(
        &self,
        start_index: usize,
        query: &Bounds<U>,
        mut max_order: DrawOrder,
    ) -> DrawOrder {
        let mut search = vec![start_index];
        while let Some(idx) = search.pop() {
            let Some(node) = self.nodes.get(idx) else {
                continue;
            };
            if node.max_order() <= max_order || !node.bounds().intersects(query) {
                continue;
            }
            match node {
                BoundsNode::Leaf { order, .. } => {
                    max_order = max_order.max(*order);
                }
                BoundsNode::Internal { left, right, .. } => {
                    search.push(*left);
                    search.push(*right);
                }
            }
        }
        max_order
    }

    fn push_leaf(&mut self, bounds: Bounds<U>, order: DrawOrder) -> usize {
        let idx = self.nodes.len();
        self.nodes.push(BoundsNode::Leaf { bounds, order });
        self.leaf_count += 1;
        idx
    }

    fn push_internal(&mut self, left: usize, right: usize) -> usize {
        let idx = self.nodes.len();
        let (bounds, max_order) = match (self.nodes.get(left), self.nodes.get(right)) {
            (Some(l), Some(r)) => (
                l.bounds().union(r.bounds()),
                l.max_order().max(r.max_order()),
            ),
            (Some(l), None) => (*l.bounds(), l.max_order()),
            (None, Some(r)) => (*r.bounds(), r.max_order()),
            (None, None) => (Bounds::default(), 0),
        };
        self.nodes.push(BoundsNode::Internal {
            bounds,
            max_order,
            left,
            right,
        });
        idx
    }
}

/// Shadow primitive stored in [`Scene`].
#[derive(Clone, Debug, PartialEq)]
pub struct Shadow {
    /// Draw order assigned by [`Scene`].
    pub order: DrawOrder,
    /// Bounding rectangle in scaled device pixels.
    pub bounds: Bounds<ScaledPixels>,
    /// Corner radii in scaled device pixels.
    pub corner_radii: Corners<ScaledPixels>,
    /// Clip mask.
    pub content_mask: ContentMask<ScaledPixels>,
    /// Shadow color.
    pub color: Hsla,
    /// Blur radius in scaled device pixels.
    pub blur_radius: ScaledPixels,
}

/// Solid, gradient, or bordered quad stored in [`Scene`].
#[derive(Clone, Debug, PartialEq)]
pub struct Quad {
    /// Draw order assigned by [`Scene`].
    pub order: DrawOrder,
    /// Bounding rectangle in scaled device pixels.
    pub bounds: Bounds<ScaledPixels>,
    /// Clip mask.
    pub content_mask: ContentMask<ScaledPixels>,
    /// Corner radii in scaled device pixels.
    pub corner_radii: Corners<ScaledPixels>,
    /// Border widths in scaled device pixels.
    pub border_widths: Edges<ScaledPixels>,
    /// Background fill.
    pub background: Background,
    /// Border color.
    pub border_color: Hsla,
    /// Border style.
    pub border_style: BorderStyle,
}

/// Text underline or strikethrough primitive stored in [`Scene`].
#[derive(Clone, Debug, PartialEq)]
pub struct Underline {
    /// Draw order assigned by [`Scene`].
    pub order: DrawOrder,
    /// Bounding rectangle in scaled device pixels.
    pub bounds: Bounds<ScaledPixels>,
    /// Clip mask.
    pub content_mask: ContentMask<ScaledPixels>,
    /// Stroke color.
    pub color: Hsla,
    /// Line thickness in scaled device pixels.
    pub thickness: ScaledPixels,
    /// Whether the underline is wavy.
    pub wavy: bool,
}

/// Monochrome glyph/mask sprite stored in [`Scene`].
#[derive(Clone, Debug, PartialEq)]
pub struct MonochromeSprite {
    /// Draw order assigned by [`Scene`].
    pub order: DrawOrder,
    /// Destination bounds in scaled device pixels.
    pub bounds: Bounds<ScaledPixels>,
    /// Clip mask.
    pub content_mask: ContentMask<ScaledPixels>,
    /// Tint color.
    pub color: Hsla,
    /// Atlas tile source.
    pub tile: AtlasTile,
}

/// Backing source for a [`PolychromeSprite`].
#[derive(Clone, Debug, PartialEq)]
pub enum PolychromeSource {
    /// Polychrome atlas tile (e.g. color emoji).
    Atlas(AtlasTile),
    /// Standalone RGBA texture handle with normalized UV rectangle.
    Texture {
        /// Texture identifier.
        texture: TextureId,
        /// Normalized source UV rectangle.
        source_uv: Bounds<f32>,
        /// Opacity multiplier in `0.0..=1.0`.
        opacity: f32,
    },
}

/// Polychrome image/emoji sprite stored in [`Scene`].
#[derive(Clone, Debug, PartialEq)]
pub struct PolychromeSprite {
    /// Draw order assigned by [`Scene`].
    pub order: DrawOrder,
    /// Destination bounds in scaled device pixels.
    pub bounds: Bounds<ScaledPixels>,
    /// Clip mask.
    pub content_mask: ContentMask<ScaledPixels>,
    /// Corner radii.
    pub corner_radii: Corners<ScaledPixels>,
    /// Pixel source.
    pub source: PolychromeSource,
    /// Whether to render desaturated.
    pub grayscale: bool,
}

/// Retained terminal grid surface draw record stored in [`Scene`].
#[derive(Clone, Debug, PartialEq)]
pub struct PaintSurface {
    /// Draw order assigned by [`Scene`].
    pub order: DrawOrder,
    /// Bounding box in scaled device pixels.
    pub bounds: Bounds<ScaledPixels>,
    /// Clip mask.
    pub content_mask: ContentMask<ScaledPixels>,
    /// Cell dimensions in scaled device pixels.
    pub cell_size: Size<ScaledPixels>,
    /// Row indirection slots.
    pub row_slots: Vec<u32>,
    /// Cell instances.
    pub cells: Vec<GridCellInstance>,
    /// Overflow glyph cluster instances.
    pub overflow_glyphs: Vec<crate::retained::OverflowGlyph>,
    /// Decoration instances.
    pub decorations: Vec<GridDecorationInstance>,
    /// Inline texture placements.
    pub placements: Vec<TexturePlacementRef>,
}

/// A triangle vertex inside a tessellated [`ScenePath`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScenePathVertex<P> {
    /// Vertex position in coordinate unit `P`.
    pub xy_position: Point<P>,
    /// Loop-Blinn / UV coordinates for optional shader anti-aliasing.
    pub st_position: Point<f32>,
}

/// A tessellated vector path ready for scene insertion and GPU submission.
#[derive(Clone, Debug, PartialEq)]
pub struct ScenePath<P> {
    /// Draw order assigned by [`Scene`].
    pub order: DrawOrder,
    /// Bounding rectangle.
    pub bounds: Bounds<P>,
    /// Clip mask.
    pub content_mask: ContentMask<P>,
    /// Triangulated vertices (triples form triangles).
    pub vertices: Vec<ScenePathVertex<P>>,
    /// Fill/stroke background.
    pub color: Background,
    /// Subpath anchor point for fan triangulation.
    start_point: Point<P>,
    /// Current pen point while building directly.
    current_point: Point<P>,
}

impl<P: Default + Copy> ScenePath<P> {
    /// Creates an empty [`ScenePath`] bounded by `bounds`.
    pub fn new(bounds: Bounds<P>) -> Self {
        Self {
            order: 0,
            bounds,
            content_mask: ContentMask { bounds },
            vertices: Vec::new(),
            color: crate::geometry::black().into(),
            start_point: bounds.origin,
            current_point: bounds.origin,
        }
    }

    /// Moves the path cursor and contour fan anchor to `to`.
    pub fn move_to(&mut self, to: Point<P>) {
        self.start_point = to;
        self.current_point = to;
    }
}

impl ScenePath<Pixels> {
    /// Creates an empty [`ScenePath<Pixels>`] starting at `start`.
    pub fn from_start(start: Point<Pixels>) -> Self {
        let bounds = Bounds::new(start, Size::default());
        Self {
            order: 0,
            bounds,
            content_mask: ContentMask { bounds },
            vertices: Vec::new(),
            color: crate::geometry::black().into(),
            start_point: start,
            current_point: start,
        }
    }

    fn expand_bounds(&mut self, pt: Point<Pixels>) {
        let min_x = self.bounds.origin.x.0.min(pt.x.0);
        let min_y = self.bounds.origin.y.0.min(pt.y.0);
        let max_x = self.bounds.right().0.max(pt.x.0);
        let max_y = self.bounds.bottom().0.max(pt.y.0);
        self.bounds = Bounds::new(
            point(px(min_x), px(min_y)),
            size(px((max_x - min_x).max(0.0)), px((max_y - min_y).max(0.0))),
        );
    }

    /// Appends a straight segment from `current_point` to `to`, fanning from `start_point`.
    pub fn line_to(&mut self, to: Point<Pixels>) {
        self.expand_bounds(self.start_point);
        self.expand_bounds(self.current_point);
        self.expand_bounds(to);
        if self.current_point != self.start_point
            && to != self.start_point
            && to != self.current_point
        {
            self.push_triangle(
                (self.start_point, self.current_point, to),
                (point(0.0, 1.0), point(0.0, 1.0), point(0.0, 1.0)),
            );
        }
        self.current_point = to;
    }

    /// Appends a flattened quadratic Bézier curve from `current_point` to `to` via `ctrl`.
    pub fn curve_to(&mut self, to: Point<Pixels>, ctrl: Point<Pixels>) {
        let p0 = self.current_point;
        self.expand_bounds(ctrl);
        let mut pts = Vec::new();
        flatten_quad_segment(p0, ctrl, to, 0.25, 0, &mut pts);
        for pt in pts {
            self.line_to(pt);
        }
    }

    /// Pushes an explicit triangle with optional Loop-Blinn coordinates.
    pub fn push_triangle(
        &mut self,
        xy: (Point<Pixels>, Point<Pixels>, Point<Pixels>),
        st: (Point<f32>, Point<f32>, Point<f32>),
    ) {
        self.expand_bounds(xy.0);
        self.expand_bounds(xy.1);
        self.expand_bounds(xy.2);
        self.vertices.push(ScenePathVertex {
            xy_position: xy.0,
            st_position: st.0,
        });
        self.vertices.push(ScenePathVertex {
            xy_position: xy.1,
            st_position: st.1,
        });
        self.vertices.push(ScenePathVertex {
            xy_position: xy.2,
            st_position: st.2,
        });
    }

    /// Scales all coordinates and bounds by `factor` into [`ScenePath<ScaledPixels>`].
    pub fn scale(&self, factor: f32) -> ScenePath<ScaledPixels> {
        ScenePath {
            order: self.order,
            bounds: self.bounds.scale(factor),
            content_mask: self.content_mask.scale(factor),
            vertices: self
                .vertices
                .iter()
                .map(|v| ScenePathVertex {
                    xy_position: v.xy_position.scale(factor),
                    st_position: v.st_position,
                })
                .collect(),
            color: self.color,
            start_point: self.start_point.scale(factor),
            current_point: self.current_point.scale(factor),
        }
    }
}

fn flatten_quad_segment(
    p0: Point<Pixels>,
    p1: Point<Pixels>,
    p2: Point<Pixels>,
    tolerance: f32,
    depth: u8,
    out: &mut Vec<Point<Pixels>>,
) {
    let mid_x = (p0.x.0 + p2.x.0) * 0.5;
    let mid_y = (p0.y.0 + p2.y.0) * 0.5;
    let dx = p1.x.0 - mid_x;
    let dy = p1.y.0 - mid_y;
    if (dx * dx + dy * dy).sqrt() <= tolerance || depth >= 8 {
        out.push(p2);
        return;
    }
    let lerp = |a: Point<Pixels>, b: Point<Pixels>| {
        point(px((a.x.0 + b.x.0) * 0.5), px((a.y.0 + b.y.0) * 0.5))
    };
    let q0 = lerp(p0, p1);
    let q1 = lerp(p1, p2);
    let r = lerp(q0, q1);
    flatten_quad_segment(p0, q0, r, tolerance, depth + 1, out);
    flatten_quad_segment(r, q1, p2, tolerance, depth + 1, out);
}

impl ScenePath<ScaledPixels> {
    /// Returns the intersection of `bounds` and `content_mask.bounds`.
    pub fn clipped_bounds(&self) -> Bounds<ScaledPixels> {
        self.bounds.intersect(&self.content_mask.bounds)
    }
}

/// Type-erased paint primitive stored in [`Scene`] and [`PaintRecording`].
#[derive(Clone, Debug, PartialEq)]
pub enum Primitive {
    /// Drop shadow.
    Shadow(Shadow),
    /// Solid, gradient, or bordered quad.
    Quad(Quad),
    /// Vector path.
    Path(ScenePath<ScaledPixels>),
    /// Text underline or strikethrough.
    Underline(Underline),
    /// Monochrome glyph mask.
    MonochromeSprite(MonochromeSprite),
    /// Polychrome image/emoji sprite.
    PolychromeSprite(PolychromeSprite),
    /// Retained terminal grid surface.
    Surface(PaintSurface),
}

impl Primitive {
    /// Returns the primitive's unclipped bounds.
    pub fn bounds(&self) -> &Bounds<ScaledPixels> {
        match self {
            Self::Shadow(p) => &p.bounds,
            Self::Quad(p) => &p.bounds,
            Self::Path(p) => &p.bounds,
            Self::Underline(p) => &p.bounds,
            Self::MonochromeSprite(p) => &p.bounds,
            Self::PolychromeSprite(p) => &p.bounds,
            Self::Surface(p) => &p.bounds,
        }
    }

    /// Returns the primitive's clip mask.
    pub fn content_mask(&self) -> &ContentMask<ScaledPixels> {
        match self {
            Self::Shadow(p) => &p.content_mask,
            Self::Quad(p) => &p.content_mask,
            Self::Path(p) => &p.content_mask,
            Self::Underline(p) => &p.content_mask,
            Self::MonochromeSprite(p) => &p.content_mask,
            Self::PolychromeSprite(p) => &p.content_mask,
            Self::Surface(p) => &p.content_mask,
        }
    }

    /// Returns the primitive's assigned [`DrawOrder`].
    pub fn order(&self) -> DrawOrder {
        match self {
            Self::Shadow(p) => p.order,
            Self::Quad(p) => p.order,
            Self::Path(p) => p.order,
            Self::Underline(p) => p.order,
            Self::MonochromeSprite(p) => p.order,
            Self::PolychromeSprite(p) => p.order,
            Self::Surface(p) => p.order,
        }
    }
}

impl From<Shadow> for Primitive {
    fn from(p: Shadow) -> Self {
        Self::Shadow(p)
    }
}

impl From<Quad> for Primitive {
    fn from(p: Quad) -> Self {
        Self::Quad(p)
    }
}

impl From<ScenePath<ScaledPixels>> for Primitive {
    fn from(p: ScenePath<ScaledPixels>) -> Self {
        Self::Path(p)
    }
}

impl From<Underline> for Primitive {
    fn from(p: Underline) -> Self {
        Self::Underline(p)
    }
}

impl From<MonochromeSprite> for Primitive {
    fn from(p: MonochromeSprite) -> Self {
        Self::MonochromeSprite(p)
    }
}

impl From<PolychromeSprite> for Primitive {
    fn from(p: PolychromeSprite) -> Self {
        Self::PolychromeSprite(p)
    }
}

impl From<PaintSurface> for Primitive {
    fn from(p: PaintSurface) -> Self {
        Self::Surface(p)
    }
}

/// Recorded paint command emitted during a frame (used for [`AnyView::cached`](crate::view::AnyView::cached) replay).
#[derive(Clone, Debug, PartialEq)]
pub enum PaintOperation {
    /// Emit a visual primitive.
    Primitive(Primitive),
    /// Begin a clipping/ordering layer.
    StartLayer(Bounds<ScaledPixels>),
    /// End the current layer.
    EndLayer,
}

/// Slice of recorded [`PaintOperation`]s captured for view caching and `Window::record_paint`.
#[derive(Clone, Debug, PartialEq)]
pub struct PaintRecording {
    /// Captured paint operations in emission order.
    pub operations: Vec<PaintOperation>,
    /// Window handle that recorded these operations.
    pub window: Option<AnyWindowHandle>,
    /// Element opacity active when recorded.
    pub opacity: f32,
}

impl Default for PaintRecording {
    fn default() -> Self {
        Self {
            operations: Vec::new(),
            window: None,
            opacity: 1.0,
        }
    }
}

/// Ordered scene graph accumulated during a window paint pass.
#[derive(Default)]
pub struct Scene {
    pub(crate) paint_operations: Vec<PaintOperation>,
    primitive_bounds: BoundsTree<ScaledPixels>,
    layer_stack: Vec<(DrawOrder, Bounds<ScaledPixels>)>,
    pub(crate) shadows: Vec<Shadow>,
    pub(crate) quads: Vec<Quad>,
    pub(crate) paths: Vec<ScenePath<ScaledPixels>>,
    pub(crate) underlines: Vec<Underline>,
    pub(crate) monochrome_sprites: Vec<MonochromeSprite>,
    pub(crate) polychrome_sprites: Vec<PolychromeSprite>,
    pub(crate) surfaces: Vec<PaintSurface>,
}

impl Scene {
    /// Creates an empty [`Scene`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears all primitives, layers, and bounding regions.
    pub fn clear(&mut self) {
        self.paint_operations.clear();
        self.primitive_bounds.clear();
        self.layer_stack.clear();
        self.shadows.clear();
        self.quads.clear();
        self.paths.clear();
        self.underlines.clear();
        self.monochrome_sprites.clear();
        self.polychrome_sprites.clear();
        self.surfaces.clear();
    }

    /// Returns the number of recorded paint operations.
    pub fn len(&self) -> usize {
        self.paint_operations.len()
    }

    /// Returns `true` if no paint operations have been recorded.
    pub fn is_empty(&self) -> bool {
        self.paint_operations.is_empty()
    }

    /// Returns the number of distinct ordering regions inserted into the [`BoundsTree`].
    pub fn ordered_regions(&self) -> usize {
        self.primitive_bounds.len()
    }

    /// Pushes a new paint layer, reusing the enclosing layer's [`DrawOrder`] when `bounds`
    /// lies completely within it.
    pub fn push_layer(&mut self, bounds: Bounds<ScaledPixels>) {
        let order = match self.layer_stack.last() {
            Some((order, outer)) if bounds.is_contained_within(outer) => *order,
            _ => self.primitive_bounds.insert(bounds),
        };
        self.layer_stack.push((order, bounds));
        self.paint_operations
            .push(PaintOperation::StartLayer(bounds));
    }

    /// Pops the current paint layer.
    pub fn pop_layer(&mut self) {
        self.layer_stack.pop();
        self.paint_operations.push(PaintOperation::EndLayer);
    }

    /// Inserts a primitive into the scene, assigning its [`DrawOrder`] from the active layer or [`BoundsTree`].
    pub fn insert_primitive(&mut self, primitive: impl Into<Primitive>) {
        let mut primitive = primitive.into();
        let clipped_bounds = primitive
            .bounds()
            .intersect(&primitive.content_mask().bounds);
        if clipped_bounds.is_empty() {
            return;
        }

        let order = self
            .layer_stack
            .last()
            .map(|(order, _)| *order)
            .unwrap_or_else(|| self.primitive_bounds.insert(clipped_bounds));

        match &mut primitive {
            Primitive::Shadow(shadow) => {
                shadow.order = order;
                self.shadows.push(shadow.clone());
            }
            Primitive::Quad(quad) => {
                quad.order = order;
                self.quads.push(quad.clone());
            }
            Primitive::Path(path) => {
                path.order = order;
                self.paths.push(path.clone());
            }
            Primitive::Underline(underline) => {
                underline.order = order;
                self.underlines.push(underline.clone());
            }
            Primitive::MonochromeSprite(sprite) => {
                sprite.order = order;
                self.monochrome_sprites.push(sprite.clone());
            }
            Primitive::PolychromeSprite(sprite) => {
                sprite.order = order;
                self.polychrome_sprites.push(sprite.clone());
            }
            Primitive::Surface(surface) => {
                surface.order = order;
                self.surfaces.push(surface.clone());
            }
        }

        self.paint_operations
            .push(PaintOperation::Primitive(primitive));
    }

    /// Captures a [`PaintRecording`] covering `range` of `self.paint_operations`.
    pub fn recording_slice(&self, range: Range<usize>) -> PaintRecording {
        let end = range.end.min(self.paint_operations.len());
        let start = range.start.min(end);
        PaintRecording {
            operations: self.paint_operations[start..end].to_vec(),
            window: None,
            opacity: 1.0,
        }
    }

    /// Replays a previously captured [`PaintRecording`] into `self`.
    pub fn replay_recording(&mut self, recording: &PaintRecording) {
        self.replay_operations(&recording.operations);
    }

    /// Replays raw [`PaintOperation`]s into `self`, assigning fresh [`DrawOrder`]s against the active state.
    pub fn replay_operations(&mut self, operations: &[PaintOperation]) {
        for op in operations {
            match op {
                PaintOperation::Primitive(primitive) => self.insert_primitive(primitive.clone()),
                PaintOperation::StartLayer(bounds) => self.push_layer(*bounds),
                PaintOperation::EndLayer => self.pop_layer(),
            }
        }
    }

    /// Sorts all per-kind primitive vectors by their assigned [`DrawOrder`].
    pub fn finish(&mut self) {
        self.shadows.sort_by_key(|p| p.order);
        self.quads.sort_by_key(|p| p.order);
        self.paths.sort_by_key(|p| p.order);
        self.underlines.sort_by_key(|p| p.order);
        self.monochrome_sprites
            .sort_by_key(|p| (p.order, p.tile.tile_id));
        self.polychrome_sprites.sort_by_key(|p| p.order);
        self.surfaces.sort_by_key(|p| p.order);
    }

    /// Returns all drawn primitives in ascending `(order, emission)` order for test verification.
    #[cfg(any(test, feature = "test-support"))]
    pub fn drawn_primitives(&self) -> Vec<DrawnPrimitive> {
        let mut ordered: Vec<(DrawOrder, usize, &Primitive)> = Vec::new();
        let mut seq = 0_usize;
        for op in &self.paint_operations {
            let PaintOperation::Primitive(prim) = op else {
                continue;
            };
            ordered.push((prim.order(), seq, prim));
            seq += 1;
        }
        ordered.sort_by_key(|(order, seq, _)| (*order, *seq));

        let mut out = Vec::with_capacity(ordered.len());
        for (_, _, prim) in ordered {
            match prim {
                Primitive::Shadow(s) => out.push(DrawnPrimitive {
                    kind: DrawnKind::Shadow,
                    bounds: s.bounds,
                    background: Some(Background::from(s.color)),
                    clip: s.content_mask.bounds,
                }),
                Primitive::Quad(q) => out.push(DrawnPrimitive {
                    kind: DrawnKind::Quad,
                    bounds: q.bounds,
                    background: Some(q.background),
                    clip: q.content_mask.bounds,
                }),
                Primitive::Path(p) => out.push(DrawnPrimitive {
                    kind: DrawnKind::Path,
                    bounds: p.bounds,
                    background: Some(p.color),
                    clip: p.content_mask.bounds,
                }),
                Primitive::Underline(u) => out.push(DrawnPrimitive {
                    kind: DrawnKind::Underline,
                    bounds: u.bounds,
                    background: Some(Background::from(u.color)),
                    clip: u.content_mask.bounds,
                }),
                Primitive::MonochromeSprite(m) => out.push(DrawnPrimitive {
                    kind: DrawnKind::MonochromeSprite,
                    bounds: m.bounds,
                    background: Some(Background::from(m.color)),
                    clip: m.content_mask.bounds,
                }),
                Primitive::PolychromeSprite(p) => out.push(DrawnPrimitive {
                    kind: DrawnKind::PolychromeSprite,
                    bounds: p.bounds,
                    background: None,
                    clip: p.content_mask.bounds,
                }),
                Primitive::Surface(s) => {
                    for p in &s.placements {
                        if p.layer == TextureLayer::BelowBackground {
                            out.push(DrawnPrimitive {
                                kind: DrawnKind::PolychromeSprite,
                                bounds: p.dest_bounds,
                                background: None,
                                clip: p.clip,
                            });
                        }
                    }
                    out.push(DrawnPrimitive {
                        kind: DrawnKind::Surface,
                        bounds: s.bounds,
                        background: None,
                        clip: s.content_mask.bounds,
                    });
                    for p in &s.placements {
                        if p.layer == TextureLayer::BelowText {
                            out.push(DrawnPrimitive {
                                kind: DrawnKind::PolychromeSprite,
                                bounds: p.dest_bounds,
                                background: None,
                                clip: p.clip,
                            });
                        }
                    }
                    for deco in &s.decorations {
                        let color = Hsla::from(Rgba {
                            r: f32::from(deco.color_rgba[0]) / 255.0,
                            g: f32::from(deco.color_rgba[1]) / 255.0,
                            b: f32::from(deco.color_rgba[2]) / 255.0,
                            a: f32::from(deco.color_rgba[3]) / 255.0,
                        });
                        out.push(DrawnPrimitive {
                            kind: DrawnKind::Underline,
                            bounds: Bounds::new(
                                point(ScaledPixels(deco.bounds[0]), ScaledPixels(deco.bounds[1])),
                                size(ScaledPixels(deco.bounds[2]), ScaledPixels(deco.bounds[3])),
                            ),
                            background: Some(Background::from(color)),
                            clip: s.content_mask.bounds,
                        });
                    }
                    for p in &s.placements {
                        if p.layer == TextureLayer::AboveText {
                            out.push(DrawnPrimitive {
                                kind: DrawnKind::PolychromeSprite,
                                bounds: p.dest_bounds,
                                background: None,
                                clip: p.clip,
                            });
                        }
                    }
                }
            }
        }
        out
    }

    /// Submits the finished scene primitives to `gpu` in draw order.
    pub fn submit_to_gpu(
        &self,
        gpu: &mut dyn GpuBackend,
        viewport: Size<DevicePixels>,
        scale_factor: f32,
    ) {
        gpu.begin_frame(viewport, scale_factor);

        let mut ordered: Vec<(DrawOrder, usize, &Primitive)> = Vec::new();
        let mut seq = 0_usize;
        for op in &self.paint_operations {
            if let PaintOperation::Primitive(prim) = op {
                ordered.push((prim.order(), seq, prim));
                seq += 1;
            }
        }
        ordered.sort_by_key(|(order, seq, _)| (*order, *seq));

        for (_, _, prim) in ordered {
            match prim {
                Primitive::Shadow(s) => {
                    gpu.draw_quad(&QuadPrimitive {
                        bounds: s.bounds,
                        clip: s.content_mask.bounds,
                        corner_radii: s.corner_radii,
                        border_widths: Edges::all(ScaledPixels::ZERO),
                        background: Background::from(s.color),
                        border_color: crate::geometry::transparent_black(),
                        border_style: BorderStyle::Solid,
                    });
                }
                Primitive::Quad(q) => {
                    gpu.draw_quad(&QuadPrimitive {
                        bounds: q.bounds,
                        clip: q.content_mask.bounds,
                        corner_radii: q.corner_radii,
                        border_widths: q.border_widths,
                        background: q.background,
                        border_color: q.border_color,
                        border_style: q.border_style,
                    });
                }
                Primitive::Path(p) => {
                    let color = match p.color.tag {
                        BackgroundTag::Solid | BackgroundTag::PatternSlash => p.color.solid,
                        BackgroundTag::LinearGradient => p.color.colors[0].color,
                    };
                    gpu.draw_path(&PathPrimitive {
                        bounds: p.bounds,
                        clip: p.content_mask.bounds,
                        vertices: p
                            .vertices
                            .iter()
                            .map(|v| GpuPathVertex {
                                position: v.xy_position,
                            })
                            .collect(),
                        color,
                    });
                }
                Primitive::Underline(u) => {
                    gpu.draw_underline(&UnderlinePrimitive {
                        bounds: u.bounds,
                        clip: u.content_mask.bounds,
                        color: u.color,
                        thickness: u.thickness,
                        wavy: u.wavy,
                    });
                }
                Primitive::MonochromeSprite(m) => {
                    gpu.draw_glyph(&GlyphPrimitive {
                        bounds: m.bounds,
                        clip: m.content_mask.bounds,
                        tile: m.tile,
                        color: m.color,
                    });
                }
                Primitive::PolychromeSprite(p) => match &p.source {
                    PolychromeSource::Atlas(tile) => {
                        gpu.draw_glyph(&GlyphPrimitive {
                            bounds: p.bounds,
                            clip: p.content_mask.bounds,
                            tile: *tile,
                            color: crate::geometry::white(),
                        });
                    }
                    PolychromeSource::Texture {
                        texture,
                        source_uv,
                        opacity,
                    } => {
                        gpu.draw_sprite(&SpritePrimitive {
                            bounds: p.bounds,
                            clip: p.content_mask.bounds,
                            texture: *texture,
                            source_uv: *source_uv,
                            opacity: *opacity,
                        });
                    }
                },
                Primitive::Surface(s) => {
                    gpu.draw_retained_grid_surface(
                        s.bounds,
                        s.content_mask.bounds,
                        s.cell_size,
                        &s.row_slots,
                        &s.cells,
                        &s.overflow_glyphs,
                        &s.decorations,
                        &s.placements,
                    );
                }
            }
        }

        gpu.end_frame();
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;
    use crate::app::{App, AppContext as _};
    use crate::element::ParentElement as _;
    use crate::geometry::{SharedString, black, fill, green, px, red, rgb, size};
    use crate::gpu::{
        AtlasTextureId, AtlasTextureKind, AtlasTile, DrawnKind, DrawnPrimitive, GpuError,
        MAX_TEXTURE_DIMENSION,
    };
    use crate::platform::{HeadlessPlatform, WindowBounds, WindowOptions, ink_test_glyphs};
    use crate::style::Styled as _;
    use crate::view::{EmptyView, Render};
    use crate::widgets::{canvas, div};
    use crate::window::Window;

    fn sp_bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<ScaledPixels> {
        Bounds::new(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(w), ScaledPixels(h)),
        )
    }

    #[test]
    fn bounds_tree_and_nested_contained_layer_reuse() {
        let mut tree = BoundsTree::default();
        let o1 = tree.insert(sp_bounds(0.0, 0.0, 50.0, 50.0));
        let o2 = tree.insert(sp_bounds(100.0, 0.0, 50.0, 50.0));
        let o3 = tree.insert(sp_bounds(25.0, 25.0, 50.0, 50.0));
        assert_eq!(o1, 1);
        assert_eq!(o2, 1);
        assert!(o3 > o1);
        assert_eq!(tree.len(), 3);

        let mut scene = Scene::new();
        let outer = sp_bounds(0.0, 0.0, 400.0, 300.0);
        scene.push_layer(outer);
        let initial_regions = scene.ordered_regions();
        for i in 0..40 {
            let inner = sp_bounds((i as f32) * 8.0, 0.0, 8.0, 16.0);
            scene.push_layer(inner);
            scene.insert_primitive(MonochromeSprite {
                order: 0,
                bounds: inner,
                content_mask: ContentMask { bounds: outer },
                color: black(),
                tile: AtlasTile {
                    texture_id: AtlasTextureId {
                        index: 0,
                        kind: AtlasTextureKind::Monochrome,
                    },
                    tile_id: i,
                    padding: 0,
                    bounds: Bounds::default(),
                },
            });
            scene.pop_layer();
        }
        scene.pop_layer();
        assert_eq!(scene.ordered_regions(), initial_regions);

        // Non-contained layer allocates a new ordering region.
        scene.push_layer(outer);
        let before = scene.ordered_regions();
        scene.push_layer(sp_bounds(350.0, 0.0, 100.0, 50.0));
        assert_eq!(scene.ordered_regions(), before + 1);
        scene.pop_layer();
        scene.pop_layer();
    }

    #[test]
    fn drawn_primitives_record_clip_and_submit_to_gpu() {
        #[derive(Default)]
        struct MockGpu {
            drawn: Vec<DrawnPrimitive>,
            ended: bool,
        }
        impl GpuBackend for MockGpu {
            fn begin_frame(&mut self, _: Size<DevicePixels>, _: f32) {
                self.drawn.clear();
                self.ended = false;
            }
            fn draw_quad(&mut self, p: &QuadPrimitive) {
                self.drawn.push(DrawnPrimitive {
                    kind: DrawnKind::Quad,
                    bounds: p.bounds,
                    background: Some(p.background),
                    clip: p.clip,
                });
            }
            fn draw_glyph(&mut self, p: &GlyphPrimitive) {
                self.drawn.push(DrawnPrimitive {
                    kind: DrawnKind::MonochromeSprite,
                    bounds: p.bounds,
                    background: Some(p.color.into()),
                    clip: p.clip,
                });
            }
            fn draw_sprite(&mut self, p: &SpritePrimitive) {
                self.drawn.push(DrawnPrimitive {
                    kind: DrawnKind::PolychromeSprite,
                    bounds: p.bounds,
                    background: None,
                    clip: p.clip,
                });
            }
            fn draw_path(&mut self, p: &PathPrimitive) {
                self.drawn.push(DrawnPrimitive {
                    kind: DrawnKind::Path,
                    bounds: p.bounds,
                    background: Some(p.color.into()),
                    clip: p.clip,
                });
            }
            fn draw_underline(&mut self, p: &UnderlinePrimitive) {
                self.drawn.push(DrawnPrimitive {
                    kind: DrawnKind::Underline,
                    bounds: p.bounds,
                    background: Some(p.color.into()),
                    clip: p.clip,
                });
            }
            fn draw_retained_grid(
                &mut self,
                _: Point<ScaledPixels>,
                _: Bounds<ScaledPixels>,
                _: &[u32],
                _: &[GridCellInstance],
                _: &[GridDecorationInstance],
                _: &[TexturePlacementRef],
            ) {
            }
            fn end_frame(&mut self) {
                self.ended = true;
            }
            fn create_texture(&mut self, _: u32, _: u32, _: &[u8]) -> Result<TextureId, GpuError> {
                Ok(TextureId::INVALID)
            }
            fn update_texture(
                &mut self,
                _: TextureId,
                _: u32,
                _: u32,
                _: u32,
                _: u32,
                _: &[u8],
            ) -> Result<(), GpuError> {
                Ok(())
            }
            fn retire_texture(&mut self, _: TextureId) {}
            fn upload_atlas_tile(
                &mut self,
                _: AtlasTextureKind,
                _: u16,
                _: Point<DevicePixels>,
                _: Size<DevicePixels>,
                _: &[u8],
            ) -> Result<(), GpuError> {
                Ok(())
            }
            fn max_texture_dimension(&self) -> u32 {
                MAX_TEXTURE_DIMENSION
            }
            fn atlas_tile_count(&self) -> usize {
                0
            }
            fn live_texture_bytes(&self) -> usize {
                0
            }
            fn drawn_primitives(&self) -> &[DrawnPrimitive] {
                &self.drawn
            }
        }

        let mut scene = Scene::new();
        let clip = sp_bounds(10.0, 10.0, 50.0, 50.0);
        scene.insert_primitive(Quad {
            order: 0,
            bounds: sp_bounds(0.0, 0.0, 100.0, 100.0),
            content_mask: ContentMask { bounds: clip },
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
            background: Background::from(red()),
            border_color: black(),
            border_style: BorderStyle::Solid,
        });
        scene.finish();
        let prims = scene.drawn_primitives();
        assert_eq!(prims.len(), 1);
        assert_eq!(prims[0].clip, clip);

        let mut gpu = MockGpu::default();
        scene.submit_to_gpu(&mut gpu, size(DevicePixels(100), DevicePixels(100)), 1.0);
        assert!(gpu.ended);
        assert_eq!(gpu.drawn.len(), 1);
        assert_eq!(gpu.drawn[0].clip, clip);
    }

    #[test]
    fn record_paint_and_replay_paint_gate_on_window_and_opacity() {
        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app_guard = app_cell.borrow_mut();
        let app: &mut App = &mut app_guard;
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.0), px(0.0)),
                size(px(200.0), px(200.0)),
            ))),
            ..WindowOptions::default()
        };
        let w1 = app
            .open_window(opts.clone(), |_, cx| cx.new(|_| EmptyView))
            .expect("w1");
        let w2 = app
            .open_window(opts, |_, cx| cx.new(|_| EmptyView))
            .expect("w2");

        let rec = w1
            .into_any()
            .update(app, |_, window, _| {
                let (val, rec) = window.record_paint(|window| {
                    window.paint_quad(fill(
                        Bounds::new(point(px(0.0), px(0.0)), size(px(10.0), px(10.0))),
                        rgb(0xff0000),
                    ));
                    42
                });
                assert_eq!(val, 42);
                assert!(window.replay_paint(&rec));
                let rejected_opacity =
                    window.with_element_opacity(Some(0.5), |window| window.replay_paint(&rec));
                assert!(!rejected_opacity);
                rec
            })
            .expect("w1 update");

        let replayed_on_w2 = w2
            .into_any()
            .update(app, |_, window, _| window.replay_paint(&rec))
            .expect("w2 update");
        assert!(!replayed_on_w2);
    }

    #[test]
    fn shaped_line_paint_keeps_ordered_regions_constant_across_glyph_counts() {
        struct LineProbe {
            columns: usize,
        }
        impl Render for LineProbe {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut crate::app::Context<Self>,
            ) -> impl crate::element::IntoElement {
                let cols = self.columns;
                div().size_full().child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, (), window, cx| {
                            let text = SharedString::new("x".repeat(cols));
                            let run = window.text_style().to_run(text.len());
                            let shaped =
                                window
                                    .text_system()
                                    .shape_line(text, px(14.0), &[run], None);
                            window.paint_layer(bounds, |window| {
                                shaped
                                    .paint(bounds.origin, px(16.0), window, cx)
                                    .expect("paint shaped line");
                            });
                            window.paint_quad(fill(
                                Bounds::new(bounds.origin, size(px(4.0), px(4.0))),
                                green(),
                            ));
                        },
                    )
                    .size_full(),
                )
            }
        }

        ink_test_glyphs(true);
        let mut counts = Vec::new();
        for cols in [1_usize, 40_usize] {
            let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
            let mut app_guard = app_cell.borrow_mut();
            let app: &mut App = &mut app_guard;
            let win = app
                .open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.0), px(0.0)),
                            size(px(800.0), px(100.0)),
                        ))),
                        ..WindowOptions::default()
                    },
                    |_, cx| cx.new(|_| LineProbe { columns: cols }),
                )
                .expect("open");
            let regions = win
                .into_any()
                .update(app, |_, window, cx| {
                    window.refresh();
                    window.draw(cx);
                    let glyphs = window
                        .drawn_primitives()
                        .into_iter()
                        .filter(|p| p.kind == DrawnKind::MonochromeSprite)
                        .count();
                    assert_eq!(glyphs, cols);
                    window.ordered_regions()
                })
                .expect("draw");
            counts.push(regions);
        }
        ink_test_glyphs(false);
        assert_eq!(counts[0], counts[1]);
    }
}
