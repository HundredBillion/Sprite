//! Pure-Rust vector path builder (`Path<Pixels>`, `PathBuilder`) with De Casteljau Bézier
//! flattening, SVG elliptical arcs, ear-clipping fill triangulation, and dashed stroke extrusion.

use std::fmt::{self, Display, Formatter};

use crate::geometry::{Bounds, Pixels, Point, ScaledPixels, point, px, size};
use crate::scene::{ScenePath, ScenePathVertex};

/// Error returned by [`PathBuilder::build`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathBuildError {
    /// Non-finite (`NaN` or `Inf`) vertex coordinates were encountered.
    InvalidGeometry,
}

impl Display for PathBuildError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidGeometry => f.write_str("path contains non-finite coordinates"),
        }
    }
}

impl std::error::Error for PathBuildError {}

/// Fill or stroke tessellation mode for [`PathBuilder`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathStyle {
    /// Triangulate interior via ear-clipping.
    Fill,
    /// Extrude stroke quads with the given pixel width.
    Stroke(Pixels),
}

/// Tessellated vector path ready to paint via `Window::paint_path`.
#[derive(Clone, Debug, PartialEq)]
pub struct Path<P> {
    scene_path: ScenePath<P>,
}

impl<P: Default + Copy> Default for Path<P> {
    fn default() -> Self {
        Self::with_bounds(Bounds::default())
    }
}

impl<P: Default + Copy> Path<P> {
    /// Creates an empty [`Path`] bounded by `bounds`.
    pub fn with_bounds(bounds: Bounds<P>) -> Self {
        Self {
            scene_path: ScenePath::new(bounds),
        }
    }

    /// Moves the direct path cursor to `to`.
    pub fn move_to(&mut self, to: Point<P>) {
        self.scene_path.move_to(to);
    }

    /// Returns the path bounding box.
    pub fn bounds(&self) -> Bounds<P> {
        self.scene_path.bounds
    }

    /// Returns the tessellated triangle vertices.
    pub fn vertices(&self) -> &[ScenePathVertex<P>] {
        &self.scene_path.vertices
    }

    /// Returns `true` if no triangles have been generated.
    pub fn is_empty(&self) -> bool {
        self.scene_path.vertices.is_empty()
    }

    /// Consumes `self` into the underlying [`ScenePath<P>`].
    pub fn into_scene_path(self) -> ScenePath<P> {
        self.scene_path
    }
}

impl Path<Pixels> {
    /// Creates a new [`Path<Pixels>`] starting at `start`.
    pub fn new(start: Point<Pixels>) -> Self {
        Self {
            scene_path: ScenePath::from_start(start),
        }
    }

    /// Records a line segment endpoint.
    pub fn line_to(&mut self, to: Point<Pixels>) {
        self.scene_path.line_to(to);
    }

    /// Records a quadratic curve endpoint.
    pub fn curve_to(&mut self, to: Point<Pixels>, ctrl: Point<Pixels>) {
        self.scene_path.curve_to(to, ctrl);
    }

    /// Appends a triangle directly to the path mesh.
    pub fn push_triangle(
        &mut self,
        xy: (Point<Pixels>, Point<Pixels>, Point<Pixels>),
        st: (Point<f32>, Point<f32>, Point<f32>),
    ) {
        self.scene_path.push_triangle(xy, st);
    }

    /// Scales all coordinates and bounds by `factor` into a [`Path<ScaledPixels>`].
    pub fn scale(&self, factor: f32) -> Path<ScaledPixels> {
        Path {
            scene_path: self.scene_path.scale(factor),
        }
    }
}

#[derive(Clone, Debug)]
struct Contour {
    points: Vec<Point<Pixels>>,
    closed: bool,
}

#[derive(Clone, Copy, Debug)]
struct Affine2D {
    scale: f32,
    angle_rad: f32,
    translate: Point<Pixels>,
}

impl Default for Affine2D {
    fn default() -> Self {
        Self {
            scale: 1.0,
            angle_rad: 0.0,
            translate: point(Pixels::ZERO, Pixels::ZERO),
        }
    }
}

impl Affine2D {
    fn apply(&self, p: Point<Pixels>) -> Point<Pixels> {
        let sx = p.x.0 * self.scale;
        let sy = p.y.0 * self.scale;
        let (sin, cos) = self.angle_rad.sin_cos();
        let rx = sx * cos - sy * sin;
        let ry = sx * sin + sy * cos;
        point(px(rx + self.translate.x.0), px(ry + self.translate.y.0))
    }
}

/// Fluent pure-Rust vector path builder supporting lines, quadratic/cubic Béziers, arcs,
/// polygons, fills, and dashed strokes.
pub struct PathBuilder {
    contours: Vec<Contour>,
    current_point: Point<Pixels>,
    style: PathStyle,
    dash_array: Option<Vec<Pixels>>,
    transform: Affine2D,
}

impl Default for PathBuilder {
    fn default() -> Self {
        Self {
            contours: Vec::new(),
            current_point: point(Pixels::ZERO, Pixels::ZERO),
            style: PathStyle::Fill,
            dash_array: None,
            transform: Affine2D::default(),
        }
    }
}

impl PathBuilder {
    /// Creates a [`PathBuilder`] configured for interior fill triangulation.
    pub fn fill() -> Self {
        Self {
            style: PathStyle::Fill,
            ..Self::default()
        }
    }

    /// Creates a [`PathBuilder`] configured for stroked geometry of `width`.
    pub fn stroke(width: Pixels) -> Self {
        Self {
            style: PathStyle::Stroke(width),
            ..Self::default()
        }
    }

    /// Sets the stroke dash pattern (odd-length patterns are doubled per SVG semantics).
    pub fn dash_array(mut self, dash_array: &[Pixels]) -> Self {
        if dash_array.is_empty() {
            self.dash_array = None;
            return self;
        }
        let mut array = dash_array.to_vec();
        if array.len() % 2 == 1 {
            array.extend_from_slice(dash_array);
        }
        self.dash_array = Some(array);
        self
    }

    /// Begins a new sub-path at `to`.
    pub fn move_to(&mut self, to: Point<Pixels>) {
        self.current_point = to;
        self.contours.push(Contour {
            points: vec![to],
            closed: false,
        });
    }

    /// Appends a straight line segment to `to`.
    pub fn line_to(&mut self, to: Point<Pixels>) {
        self.ensure_contour().points.push(to);
        self.current_point = to;
    }

    /// Appends a quadratic Bézier curve from `current_point` to `to` with control point `ctrl`.
    pub fn curve_to(&mut self, to: Point<Pixels>, ctrl: Point<Pixels>) {
        let p0 = self.current_point;
        let contour = self.ensure_contour();
        flatten_quadratic(p0, ctrl, to, 0.25, &mut contour.points);
        self.current_point = to;
    }

    /// Appends a cubic Bézier curve from `current_point` to `to` with control points
    /// `control_a` and `control_b`.
    pub fn cubic_bezier_to(
        &mut self,
        to: Point<Pixels>,
        control_a: Point<Pixels>,
        control_b: Point<Pixels>,
    ) {
        let p0 = self.current_point;
        let contour = self.ensure_contour();
        flatten_cubic(p0, control_a, control_b, to, 0.25, &mut contour.points);
        self.current_point = to;
    }

    /// Appends an SVG-style elliptical arc from `current_point` to `to`.
    pub fn arc_to(
        &mut self,
        radii: Point<Pixels>,
        x_rotation_deg: Pixels,
        large_arc: bool,
        sweep: bool,
        to: Point<Pixels>,
    ) {
        let p0 = self.current_point;
        let contour = self.ensure_contour();
        flatten_arc(
            p0,
            radii,
            x_rotation_deg.0,
            large_arc,
            sweep,
            to,
            &mut contour.points,
        );
        self.current_point = to;
    }

    /// Equivalent to [`Self::arc_to`] using a relative offset `delta` from the current point.
    pub fn relative_arc_to(
        &mut self,
        radii: Point<Pixels>,
        x_rotation_deg: Pixels,
        large_arc: bool,
        sweep: bool,
        delta: Point<Pixels>,
    ) {
        let to = self.current_point + delta;
        self.arc_to(radii, x_rotation_deg, large_arc, sweep, to);
    }

    /// Appends a polygon contour from `points`.
    pub fn add_polygon(&mut self, points: &[Point<Pixels>], closed: bool) {
        if let Some(&first) = points.first() {
            self.contours.push(Contour {
                points: points.to_vec(),
                closed,
            });
            self.current_point = if closed {
                first
            } else {
                points.last().copied().unwrap_or(first)
            };
        }
    }

    /// Closes the current sub-path.
    pub fn close(&mut self) {
        if let Some(contour) = self.contours.last_mut() {
            contour.closed = true;
            if let Some(&first) = contour.points.first() {
                self.current_point = first;
            }
        }
    }

    /// Translates subsequent build output by `to`.
    pub fn translate(&mut self, to: Point<Pixels>) {
        self.transform.translate += to;
    }

    /// Uniformly scales subsequent build output by `scale`.
    pub fn scale(&mut self, scale: f32) {
        self.transform.scale *= scale;
    }

    /// Rotates subsequent build output clockwise by `angle_deg` degrees.
    pub fn rotate(&mut self, angle_deg: f32) {
        self.transform.angle_rad += angle_deg.to_radians();
    }

    /// Tessellates the recorded path into a [`Path<Pixels>`].
    pub fn build(self) -> std::result::Result<Path<Pixels>, PathBuildError> {
        let mut vertices: Vec<ScenePathVertex<Pixels>> = Vec::new();
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        let mut push_tri = |a: Point<Pixels>, b: Point<Pixels>, c: Point<Pixels>| {
            for p in [a, b, c] {
                min_x = min_x.min(p.x.0);
                min_y = min_y.min(p.y.0);
                max_x = max_x.max(p.x.0);
                max_y = max_y.max(p.y.0);
                vertices.push(ScenePathVertex {
                    xy_position: p,
                    st_position: point(0.0, 1.0),
                });
            }
        };

        for mut contour in self.contours {
            for p in &mut contour.points {
                *p = self.transform.apply(*p);
                if !p.x.0.is_finite() || !p.y.0.is_finite() {
                    return Err(PathBuildError::InvalidGeometry);
                }
            }

            let pts = dedup_consecutive(&contour.points, contour.closed);
            match self.style {
                PathStyle::Fill => {
                    triangulate_polygon(&pts, &mut push_tri);
                }
                PathStyle::Stroke(width) => {
                    let half_w = (width.0 * 0.5).max(0.0);
                    if half_w > 0.0 {
                        let segments =
                            build_stroke_segments(&pts, contour.closed, self.dash_array.as_deref());
                        for (a, b) in segments {
                            extrude_segment(a, b, half_w, &mut push_tri);
                        }
                    }
                }
            }
        }

        let bounds = if vertices.is_empty() {
            Bounds::default()
        } else {
            Bounds::new(
                point(px(min_x), px(min_y)),
                size(px((max_x - min_x).max(0.0)), px((max_y - min_y).max(0.0))),
            )
        };

        let mut scene_path = ScenePath::new(bounds);
        scene_path.vertices = vertices;
        Ok(Path { scene_path })
    }

    fn ensure_contour(&mut self) -> &mut Contour {
        if self.contours.is_empty() {
            self.contours.push(Contour {
                points: vec![self.current_point],
                closed: false,
            });
        }
        // Safe: we just ensured `self.contours` is non-empty.
        let last_idx = self.contours.len() - 1;
        &mut self.contours[last_idx]
    }
}

fn flatten_quadratic(
    p0: Point<Pixels>,
    p1: Point<Pixels>,
    p2: Point<Pixels>,
    tolerance: f32,
    out: &mut Vec<Point<Pixels>>,
) {
    flatten_quadratic_rec(p0, p1, p2, tolerance, 0, out);
}

fn flatten_quadratic_rec(
    p0: Point<Pixels>,
    p1: Point<Pixels>,
    p2: Point<Pixels>,
    tolerance: f32,
    depth: u8,
    out: &mut Vec<Point<Pixels>>,
) {
    let mid_chord_x = (p0.x.0 + p2.x.0) * 0.5;
    let mid_chord_y = (p0.y.0 + p2.y.0) * 0.5;
    let dx = p1.x.0 - mid_chord_x;
    let dy = p1.y.0 - mid_chord_y;
    let err = (dx * dx + dy * dy).sqrt();

    if err <= tolerance || depth >= 8 {
        out.push(p2);
        return;
    }

    let q0 = lerp_point(p0, p1, 0.5);
    let q1 = lerp_point(p1, p2, 0.5);
    let r = lerp_point(q0, q1, 0.5);
    flatten_quadratic_rec(p0, q0, r, tolerance, depth + 1, out);
    flatten_quadratic_rec(r, q1, p2, tolerance, depth + 1, out);
}

fn flatten_cubic(
    p0: Point<Pixels>,
    p1: Point<Pixels>,
    p2: Point<Pixels>,
    p3: Point<Pixels>,
    tolerance: f32,
    out: &mut Vec<Point<Pixels>>,
) {
    flatten_cubic_rec(p0, p1, p2, p3, tolerance, 0, out);
}

fn flatten_cubic_rec(
    p0: Point<Pixels>,
    p1: Point<Pixels>,
    p2: Point<Pixels>,
    p3: Point<Pixels>,
    tolerance: f32,
    depth: u8,
    out: &mut Vec<Point<Pixels>>,
) {
    let d1 = point_to_line_dist(p1, p0, p3);
    let d2 = point_to_line_dist(p2, p0, p3);
    if d1.max(d2) <= tolerance || depth >= 8 {
        out.push(p3);
        return;
    }

    let q0 = lerp_point(p0, p1, 0.5);
    let q1 = lerp_point(p1, p2, 0.5);
    let q2 = lerp_point(p2, p3, 0.5);
    let r0 = lerp_point(q0, q1, 0.5);
    let r1 = lerp_point(q1, q2, 0.5);
    let s = lerp_point(r0, r1, 0.5);

    flatten_cubic_rec(p0, q0, r0, s, tolerance, depth + 1, out);
    flatten_cubic_rec(s, r1, q2, p3, tolerance, depth + 1, out);
}

#[allow(clippy::too_many_arguments)]
fn flatten_arc(
    p0: Point<Pixels>,
    radii: Point<Pixels>,
    x_rot_deg: f32,
    large_arc: bool,
    sweep: bool,
    p1: Point<Pixels>,
    out: &mut Vec<Point<Pixels>>,
) {
    let mut rx = radii.x.0.abs();
    let mut ry = radii.y.0.abs();
    if (p0.x.0 - p1.x.0).abs() < 1e-6 && (p0.y.0 - p1.y.0).abs() < 1e-6 {
        return;
    }
    if rx < 1e-6 || ry < 1e-6 {
        out.push(p1);
        return;
    }

    let phi = x_rot_deg.to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();
    let dx2 = (p0.x.0 - p1.x.0) * 0.5;
    let dy2 = (p0.y.0 - p1.y.0) * 0.5;
    let x1p = cos_phi * dx2 + sin_phi * dy2;
    let y1p = -sin_phi * dx2 + cos_phi * dy2;

    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }

    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let x1p2 = x1p * x1p;
    let y1p2 = y1p * y1p;
    let denom = rx2 * y1p2 + ry2 * x1p2;
    if denom <= 1e-12 {
        out.push(p1);
        return;
    }
    let num = (rx2 * ry2 - denom).max(0.0);
    let factor = (num / denom).sqrt() * if large_arc == sweep { -1.0 } else { 1.0 };

    let cxp = factor * (rx * y1p / ry);
    let cyp = factor * (-ry * x1p / rx);
    let cx = cos_phi * cxp - sin_phi * cyp + (p0.x.0 + p1.x.0) * 0.5;
    let cy = sin_phi * cxp + cos_phi * cyp + (p0.y.0 + p1.y.0) * 0.5;

    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;

    let theta1 = vec_angle(1.0, 0.0, ux, uy);
    let mut dtheta = vec_angle(ux, uy, vx, vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= std::f32::consts::TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += std::f32::consts::TAU;
    }

    let segments = ((dtheta.abs() / (std::f32::consts::PI / 12.0)).ceil() as usize).clamp(1, 64);
    for i in 1..=segments {
        let t = i as f32 / segments as f32;
        let angle = theta1 + dtheta * t;
        let (sin_a, cos_a) = angle.sin_cos();
        let px_local = rx * cos_a;
        let py_local = ry * sin_a;
        let x = cos_phi * px_local - sin_phi * py_local + cx;
        let y = sin_phi * px_local + cos_phi * py_local + cy;
        out.push(point(px(x), px(y)));
    }
}

fn vec_angle(ux: f32, uy: f32, vx: f32, vy: f32) -> f32 {
    let dot = ux * vx + uy * vy;
    let len = ((ux * ux + uy * uy) * (vx * vx + vy * vy)).sqrt();
    if len <= 1e-12 {
        return 0.0;
    }
    let cos_val = (dot / len).clamp(-1.0, 1.0);
    let angle = cos_val.acos();
    if ux * vy - uy * vx < 0.0 {
        -angle
    } else {
        angle
    }
}

#[inline]
fn lerp_point(a: Point<Pixels>, b: Point<Pixels>, t: f32) -> Point<Pixels> {
    point(
        px(a.x.0 + (b.x.0 - a.x.0) * t),
        px(a.y.0 + (b.y.0 - a.y.0) * t),
    )
}

fn point_to_line_dist(p: Point<Pixels>, a: Point<Pixels>, b: Point<Pixels>) -> f32 {
    let dx = b.x.0 - a.x.0;
    let dy = b.y.0 - a.y.0;
    let len = (dx * dx + dy * dy).sqrt();
    if len <= 1e-6 {
        let px_d = p.x.0 - a.x.0;
        let py_d = p.y.0 - a.y.0;
        return (px_d * px_d + py_d * py_d).sqrt();
    }
    ((p.x.0 - a.x.0) * dy - (p.y.0 - a.y.0) * dx).abs() / len
}

fn dedup_consecutive(points: &[Point<Pixels>], closed: bool) -> Vec<Point<Pixels>> {
    let mut out: Vec<Point<Pixels>> = Vec::with_capacity(points.len());
    for &p in points {
        if let Some(&last) = out.last()
            && (last.x.0 - p.x.0).abs() < 1e-4
            && (last.y.0 - p.y.0).abs() < 1e-4
        {
            continue;
        }
        out.push(p);
    }
    if closed
        && out.len() > 1
        && let (Some(&first), Some(&last)) = (out.first(), out.last())
        && (first.x.0 - last.x.0).abs() < 1e-4
        && (first.y.0 - last.y.0).abs() < 1e-4
    {
        out.pop();
    }
    out
}

fn polygon_signed_area(pts: &[Point<Pixels>]) -> f32 {
    let mut area = 0.0_f32;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        area += a.x.0 * b.y.0 - b.x.0 * a.y.0;
    }
    area * 0.5
}

fn cross_2d(a: Point<Pixels>, b: Point<Pixels>, c: Point<Pixels>) -> f32 {
    (b.x.0 - a.x.0) * (c.y.0 - a.y.0) - (b.y.0 - a.y.0) * (c.x.0 - a.x.0)
}

fn point_in_triangle(
    p: Point<Pixels>,
    a: Point<Pixels>,
    b: Point<Pixels>,
    c: Point<Pixels>,
) -> bool {
    let c1 = cross_2d(a, b, p);
    let c2 = cross_2d(b, c, p);
    let c3 = cross_2d(c, a, p);
    c1 >= -1e-5 && c2 >= -1e-5 && c3 >= -1e-5
}

/// Pure-Rust ear-clipping triangulation on simple polygons (CCW normalized).
fn triangulate_polygon(
    pts: &[Point<Pixels>],
    push_tri: &mut impl FnMut(Point<Pixels>, Point<Pixels>, Point<Pixels>),
) {
    if pts.len() < 3 {
        return;
    }
    let mut poly = pts.to_vec();
    if polygon_signed_area(&poly) < 0.0 {
        poly.reverse();
    }

    let mut guard = poly.len().saturating_mul(poly.len());
    while poly.len() > 3 && guard > 0 {
        guard -= 1;
        let n = poly.len();
        let mut ear_found = false;

        for i in 0..n {
            let prev = poly[(i + n - 1) % n];
            let curr = poly[i];
            let next = poly[(i + 1) % n];
            if cross_2d(prev, curr, next) <= 1e-6 {
                continue;
            }
            let mut contains_other = false;
            for (j, &candidate) in poly.iter().enumerate() {
                if j == i || j == (i + n - 1) % n || j == (i + 1) % n {
                    continue;
                }
                if point_in_triangle(candidate, prev, curr, next) {
                    contains_other = true;
                    break;
                }
            }
            if !contains_other {
                push_tri(prev, curr, next);
                poly.remove(i);
                ear_found = true;
                break;
            }
        }

        if !ear_found {
            break;
        }
    }

    if poly.len() == 3 {
        push_tri(poly[0], poly[1], poly[2]);
    } else if poly.len() > 3 {
        let anchor = poly[0];
        for i in 1..(poly.len() - 1) {
            push_tri(anchor, poly[i], poly[i + 1]);
        }
    }
}

fn build_stroke_segments(
    pts: &[Point<Pixels>],
    closed: bool,
    dash_array: Option<&[Pixels]>,
) -> Vec<(Point<Pixels>, Point<Pixels>)> {
    if pts.len() < 2 {
        return Vec::new();
    }
    let mut raw_segments = Vec::with_capacity(pts.len());
    for i in 0..(pts.len() - 1) {
        raw_segments.push((pts[i], pts[i + 1]));
    }
    if closed && let (Some(&last), Some(&first)) = (pts.last(), pts.first()) {
        raw_segments.push((last, first));
    }

    let Some(dashes) = dash_array else {
        return raw_segments;
    };
    if dashes.is_empty() {
        return raw_segments;
    }

    let mut dashed = Vec::new();
    let mut dash_idx = 0_usize;
    let mut dash_remaining = dashes[0].0.max(0.0);
    let mut drawing = true;

    for (a, b) in raw_segments {
        let dx = b.x.0 - a.x.0;
        let dy = b.y.0 - a.y.0;
        let seg_len = (dx * dx + dy * dy).sqrt();
        if seg_len <= 1e-6 {
            continue;
        }
        let mut t = 0.0_f32;
        while t < 1.0 - 1e-6 {
            if dash_remaining <= 1e-6 {
                dash_idx = (dash_idx + 1) % dashes.len();
                dash_remaining = dashes[dash_idx].0.max(0.0);
                drawing = dash_idx.is_multiple_of(2);
                if dash_remaining <= 1e-6 {
                    break;
                }
            }
            let remaining_seg = (1.0 - t) * seg_len;
            let step = remaining_seg.min(dash_remaining);
            let next_t = t + step / seg_len;
            if drawing {
                dashed.push((lerp_point(a, b, t), lerp_point(a, b, next_t)));
            }
            t = next_t;
            dash_remaining -= step;
        }
    }

    dashed
}

fn extrude_segment(
    a: Point<Pixels>,
    b: Point<Pixels>,
    half_width: f32,
    push_tri: &mut impl FnMut(Point<Pixels>, Point<Pixels>, Point<Pixels>),
) {
    let dx = b.x.0 - a.x.0;
    let dy = b.y.0 - a.y.0;
    let len = (dx * dx + dy * dy).sqrt();
    if len <= 1e-6 {
        return;
    }
    let nx = -dy / len * half_width;
    let ny = dx / len * half_width;

    let a0 = point(px(a.x.0 + nx), px(a.y.0 + ny));
    let a1 = point(px(a.x.0 - nx), px(a.y.0 - ny));
    let b0 = point(px(b.x.0 + nx), px(b.y.0 + ny));
    let b1 = point(px(b.x.0 - nx), px(b.y.0 - ny));

    push_tri(a0, b0, b1);
    push_tri(a0, b1, a1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_path_new_line_and_curve_generates_triangles_and_bounds() {
        let mut path = Path::new(point(px(0.0), px(0.0)));
        path.line_to(point(px(20.0), px(0.0)));
        path.line_to(point(px(20.0), px(20.0)));
        path.curve_to(point(px(0.0), px(20.0)), point(px(10.0), px(30.0)));
        assert!(!path.is_empty());
        assert_eq!(path.vertices().len() % 3, 0);
        assert!(path.bounds().size.width >= px(20.0));
        assert!(path.bounds().size.height >= px(20.0));

        let scaled = path.scale(2.0);
        assert_eq!(scaled.vertices().len(), path.vertices().len());
        assert_eq!(scaled.bounds().size.width, ScaledPixels(40.0));
    }

    #[test]
    fn path_builder_fill_stroke_dash_and_nan_rejection() {
        let mut fill_b = PathBuilder::fill();
        fill_b.move_to(point(px(0.0), px(0.0)));
        fill_b.line_to(point(px(100.0), px(0.0)));
        fill_b.cubic_bezier_to(
            point(px(100.0), px(100.0)),
            point(px(120.0), px(30.0)),
            point(px(120.0), px(70.0)),
        );
        fill_b.arc_to(
            point(px(25.0), px(25.0)),
            px(0.0),
            false,
            true,
            point(px(0.0), px(100.0)),
        );
        fill_b.close();
        let filled = fill_b.build().expect("valid fill path");
        assert!(!filled.is_empty());
        assert_eq!(filled.vertices().len() % 3, 0);

        let mut stroke_b = PathBuilder::stroke(px(4.0)).dash_array(&[px(10.0), px(5.0)]);
        stroke_b.add_polygon(
            &[
                point(px(0.0), px(0.0)),
                point(px(50.0), px(0.0)),
                point(px(50.0), px(50.0)),
            ],
            true,
        );
        let stroked = stroke_b.build().expect("valid stroked path");
        assert!(!stroked.is_empty());

        let mut bad = PathBuilder::fill();
        bad.move_to(point(px(f32::NAN), px(0.0)));
        bad.line_to(point(px(10.0), px(10.0)));
        bad.line_to(point(px(0.0), px(10.0)));
        assert_eq!(bad.build().unwrap_err(), PathBuildError::InvalidGeometry);
    }
}
