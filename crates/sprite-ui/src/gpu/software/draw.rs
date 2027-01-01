//! Turns draw calls into pixels. Each shape follows the shader of the same name
//! in `../wgpu/shaders/`; change both together.

use std::f32::consts::{PI, SQRT_2};
use std::hash::Hasher as _;
use std::sync::Arc;

use rustc_hash::FxHasher;

use super::color::{
    Color, TABLES, Tables, TextColors, hsla_to_premultiplied, hsla_to_srgb, oklab_to_linear,
    premultiplied, scaled, srgb_to_oklab,
};
use super::damage::{Damage, PixelRect};
use super::images::{Atlases, Image, Images};
use crate::geometry::{Background, BackgroundTag, BorderStyle, ColorSpace};
use crate::gpu::shading::{finite_or, rect, source_rect};
use crate::gpu::{
    AtlasTextureKind, GlyphPrimitive, GridCellInstance, GridDecorationInstance, PathPrimitive,
    QuadPrimitive, ShadowPrimitive, SpritePrimitive, UnderlinePrimitive,
};
use crate::id::TextureId;
use crate::retained::OverflowGlyph;

/// One recorded draw call and the pixels it can change.
pub(super) struct Command {
    visible: PixelRect,
    shape: Shape,
}

enum Shape {
    Fill(Color),
    Quad(Quad),
    Shadow(Shadow),
    Glyph(Glyph),
    Sprite(Sprite),
    Path {
        vertices: Vec<[f32; 2]>,
        color: Color,
    },
    /// A straight line is a [`Shape::Fill`].
    Wave {
        bounds: [f32; 4],
        thickness: f32,
        color: Color,
    },
    Decoration(Decoration),
    GridBackgrounds(Arc<Grid>),
    GridGlyphs(Arc<Grid>),
}

struct Quad {
    bounds: [f32; 4],
    /// Top left, top right, bottom right, bottom left.
    radii: [f32; 4],
    /// Top, right, bottom, left.
    widths: [f32; 4],
    fill: Fill,
    border: Color,
    dashed: bool,
}

enum Fill {
    Solid(Color),
    Gradient(Gradient),
    Stripes { color: Color, encoded: f32 },
}

struct Gradient {
    oklab: bool,
    direction: [f32; 2],
    colors: [Color; 2],
    stops: [f32; 2],
}

struct Shadow {
    bounds: [f32; 4],
    radii: [f32; 4],
    color: Color,
    blur: f32,
}

struct Glyph {
    bounds: [f32; 4],
    tile: Tile,
    /// Straight sRGB.
    color: Color,
}

/// Where a glyph is in its atlas.
#[derive(Clone, Copy)]
struct Tile {
    kind: AtlasTextureKind,
    page: usize,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

struct Sprite {
    bounds: [f32; 4],
    texture: TextureId,
    source: [f32; 4],
    opacity: f32,
}

struct Decoration {
    bounds: [f32; 4],
    kind: u32,
    color: Color,
}

pub(super) struct Grid {
    pub origin: [f32; 2],
    pub cell: [f32; 2],
    pub clip: PixelRect,
    pub cols: usize,
    pub row_slots: Arc<[u32]>,
    pub cells: Arc<[GridCellInstance]>,
    /// Glyphs beyond the first of a cell, each with the row it is in.
    pub overflow: Vec<(usize, OverflowGlyph)>,
    /// The most any glyph extends above and below its cell, in pixels.
    pub reach: [i32; 2],
}

/// A digest of what a draw call looks like, apart from what the images hold.
#[derive(Default)]
struct Digest(FxHasher);

impl Digest {
    fn of(kind: u32) -> Self {
        let mut digest = Self::default();
        digest.0.write_u32(kind);
        digest
    }

    fn floats(mut self, values: &[f32]) -> Self {
        for value in values {
            self.0.write_u32(value.to_bits());
        }
        self
    }

    fn numbers(mut self, values: &[u64]) -> Self {
        for value in values {
            self.0.write_u64(*value);
        }
        self
    }

    /// Clipping changes the pixels of a tile without changing the shape.
    fn clip(self, clip: PixelRect) -> Self {
        let pair = |a: i32, b: i32| u64::from(a as u32) << 32 | u64::from(b as u32);
        self.numbers(&[pair(clip.left, clip.top), pair(clip.right, clip.bottom)])
    }

    fn finish(self) -> u64 {
        self.0.finish()
    }
}

/// The frame being recorded.
#[derive(Default)]
pub(super) struct Scene(Vec<Command>);

impl Scene {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    fn push(&mut self, damage: &mut Damage, visible: PixelRect, digest: Digest, shape: Shape) {
        let visible = visible.intersect(damage.viewport());
        if !visible.is_empty() {
            damage.add(visible, digest.clip(visible).finish());
            self.0.push(Command { visible, shape });
        }
    }

    pub fn quad(&mut self, damage: &mut Damage, quad: &QuadPrimitive) {
        let (Some(bounds), Some(clip)) = (rect(quad.bounds), rect(quad.clip)) else {
            return;
        };
        let visible = PixelRect::covered_by(bounds).intersect(PixelRect::covered_by(clip));
        let most = bounds[2].min(bounds[3]) * 0.5;
        let radii = [
            quad.corner_radii.top_left,
            quad.corner_radii.top_right,
            quad.corner_radii.bottom_right,
            quad.corner_radii.bottom_left,
        ]
        .map(|radius| finite_or(radius.0, 0.0).max(0.0).min(most));
        let widths = [
            quad.border_widths.top,
            quad.border_widths.right,
            quad.border_widths.bottom,
            quad.border_widths.left,
        ]
        .map(|width| finite_or(width.0, 0.0).max(0.0));
        let border = hsla_to_premultiplied(quad.border_color);
        let dashed = quad.border_style == BorderStyle::Dashed;
        let (fill, digest) = Fill::new(&quad.background, bounds);
        let digest = digest
            .floats(&bounds)
            .floats(&radii)
            .floats(&widths)
            .floats(&border)
            .numbers(&[dashed.into()]);
        let shape = match fill {
            Fill::Solid(color) if radii == [0.0; 4] && widths == [0.0; 4] => Shape::Fill(color),
            fill @ (Fill::Solid(_) | Fill::Gradient(_) | Fill::Stripes { .. }) => {
                Shape::Quad(Quad {
                    bounds,
                    radii,
                    widths,
                    fill,
                    border,
                    dashed,
                })
            }
        };
        self.push(damage, visible, digest, shape);
    }

    pub fn shadow(&mut self, damage: &mut Damage, shadow: &ShadowPrimitive) {
        let (Some(bounds), Some(clip)) = (rect(shadow.bounds), rect(shadow.clip)) else {
            return;
        };
        let most = bounds[2].min(bounds[3]) * 0.5;
        let radii = [
            shadow.corner_radii.top_left,
            shadow.corner_radii.top_right,
            shadow.corner_radii.bottom_right,
            shadow.corner_radii.bottom_left,
        ]
        .map(|radius| finite_or(radius.0, 0.0).max(0.0).min(most));
        let blur = finite_or(shadow.blur_radius.0, 0.0).max(0.0);
        let margin = 3.0 * blur;
        let [left, top, width, height] = bounds;
        let spread = [
            left - margin,
            top - margin,
            width + 2.0 * margin,
            height + 2.0 * margin,
        ];
        let visible = PixelRect::covered_by(spread).intersect(PixelRect::covered_by(clip));
        let color = hsla_to_premultiplied(shadow.color);
        let digest = Digest::of(3)
            .floats(&bounds)
            .floats(&radii)
            .floats(&color)
            .floats(&[blur]);
        let shape = Shape::Shadow(Shadow {
            bounds,
            radii,
            color,
            blur,
        });
        self.push(damage, visible, digest, shape);
    }

    pub fn glyph(&mut self, damage: &mut Damage, atlases: &Atlases, glyph: &GlyphPrimitive) {
        let (Some(bounds), Some(clip)) = (rect(glyph.bounds), rect(glyph.clip)) else {
            return;
        };
        let tile = Tile {
            kind: glyph.tile.texture_id.kind,
            page: glyph.tile.texture_id.index as usize,
            left: glyph.tile.bounds.origin.x.0,
            top: glyph.tile.bounds.origin.y.0,
            width: glyph.tile.bounds.size.width.0,
            height: glyph.tile.bounds.size.height.0,
        };
        let Some(revision) = atlases.revision(tile.kind, tile.page) else {
            return;
        };
        if tile.width <= 0 || tile.height <= 0 {
            return;
        }
        let visible = PixelRect::covered_by(bounds).intersect(PixelRect::covered_by(clip));
        let color = hsla_to_srgb(glyph.color);
        let digest = Digest::of(4).floats(&bounds).floats(&color).numbers(&[
            tile.kind as u64,
            tile.page as u64,
            revision,
            u64::from(tile.left as u32) << 32 | u64::from(tile.top as u32),
            u64::from(tile.width as u32) << 32 | u64::from(tile.height as u32),
        ]);
        let shape = Shape::Glyph(Glyph {
            bounds,
            tile,
            color,
        });
        self.push(damage, visible, digest, shape);
    }

    pub fn sprite(&mut self, damage: &mut Damage, image: &Image, sprite: &SpritePrimitive) {
        let (Some(bounds), Some(clip)) = (rect(sprite.bounds), rect(sprite.clip)) else {
            return;
        };
        let source = source_rect(sprite.source_uv);
        let opacity = finite_or(sprite.opacity, 0.0).clamp(0.0, 1.0);
        let visible = PixelRect::covered_by(bounds).intersect(PixelRect::covered_by(clip));
        let digest = Digest::of(5)
            .floats(&bounds)
            .floats(&source)
            .floats(&[opacity])
            .numbers(&[image.revision]);
        let shape = Shape::Sprite(Sprite {
            bounds,
            texture: sprite.texture,
            source,
            opacity,
        });
        self.push(damage, visible, digest, shape);
    }

    pub fn path(&mut self, damage: &mut Damage, path: &PathPrimitive) {
        let Some(clip) = rect(path.clip) else {
            return;
        };
        let vertices: Vec<[f32; 2]> = path
            .vertices
            .iter()
            .map(|vertex| [vertex.position.x.0, vertex.position.y.0])
            .collect();
        let Some([first, ..]) = vertices.first_chunk::<3>() else {
            return;
        };
        if !vertices.iter().flatten().all(|side| side.is_finite()) {
            return;
        }
        let (mut low, mut high) = (*first, *first);
        let mut digest = Digest::of(6);
        for vertex in &vertices {
            for axis in 0..2 {
                low[axis] = low[axis].min(vertex[axis]);
                high[axis] = high[axis].max(vertex[axis]);
            }
            digest = digest.floats(vertex);
        }
        let covered = PixelRect::covered_by([low[0], low[1], high[0] - low[0], high[1] - low[1]]);
        // Vertices are rounded to a fraction of a pixel, which can add an edge.
        let covered = PixelRect {
            left: covered.left.saturating_sub(1),
            top: covered.top.saturating_sub(1),
            right: covered.right.saturating_add(1),
            bottom: covered.bottom.saturating_add(1),
        };
        let color = hsla_to_premultiplied(path.color);
        self.push(
            damage,
            covered.intersect(PixelRect::covered_by(clip)),
            digest.floats(&color),
            Shape::Path { vertices, color },
        );
    }

    pub fn underline(&mut self, damage: &mut Damage, underline: &UnderlinePrimitive) {
        let (Some(bounds), Some(clip)) = (rect(underline.bounds), rect(underline.clip)) else {
            return;
        };
        let visible = PixelRect::covered_by(bounds).intersect(PixelRect::covered_by(clip));
        let color = hsla_to_premultiplied(underline.color);
        let digest = Digest::of(7).floats(&bounds).floats(&color);
        if underline.wavy {
            let thickness = finite_or(underline.thickness.0, 1.0).max(0.5);
            let shape = Shape::Wave {
                bounds,
                thickness,
                color,
            };
            self.push(damage, visible, digest.floats(&[thickness]), shape);
        } else {
            self.push(damage, visible, digest, Shape::Fill(color));
        }
    }

    pub fn decoration(
        &mut self,
        damage: &mut Damage,
        clip: PixelRect,
        line: &GridDecorationInstance,
    ) {
        let bounds = line.bounds;
        if !bounds.iter().all(|side| side.is_finite()) || bounds[2] <= 0.0 || bounds[3] <= 0.0 {
            return;
        }
        let color = premultiplied(line.color_rgba.map(|channel| f32::from(channel) / 255.0));
        let digest = Digest::of(8)
            .floats(&bounds)
            .floats(&color)
            .numbers(&[line.kind.into()]);
        let visible = PixelRect::covered_by(bounds).intersect(clip);
        let shape = match line.kind {
            DOUBLE | CURLY | DOTTED | DASHED | HOLLOW => Shape::Decoration(Decoration {
                bounds,
                kind: line.kind,
                color,
            }),
            _ => Shape::Fill(color),
        };
        self.push(damage, visible, digest, shape);
    }

    pub fn grid_backgrounds(&mut self, grid: &Arc<Grid>) {
        self.0.push(Command {
            visible: grid.clip,
            shape: Shape::GridBackgrounds(Arc::clone(grid)),
        });
    }

    pub fn grid_glyphs(&mut self, grid: &Arc<Grid>) {
        self.0.push(Command {
            visible: grid.clip,
            shape: Shape::GridGlyphs(Arc::clone(grid)),
        });
    }
}

impl Fill {
    fn new(background: &Background, bounds: [f32; 4]) -> (Self, Digest) {
        match background.tag {
            BackgroundTag::Solid => {
                let color = hsla_to_premultiplied(background.solid);
                (Self::Solid(color), Digest::of(0).floats(&color))
            }
            BackgroundTag::PatternSlash => {
                let color = hsla_to_premultiplied(background.solid);
                let encoded = finite_or(background.gradient_angle_or_pattern_height, 1.0).max(1.0);
                let digest = Digest::of(1).floats(&color).floats(&[encoded]);
                (Self::Stripes { color, encoded }, digest)
            }
            BackgroundTag::LinearGradient => {
                let oklab = background.color_space == ColorSpace::Oklab;
                let colors = [0, 1].map(|stop| {
                    let color = hsla_to_srgb(background.colors[stop].color);
                    if oklab { srgb_to_oklab(color) } else { color }
                });
                let stops = [0, 1].map(|stop| background.colors[stop].percentage);
                let degrees = finite_or(background.gradient_angle_or_pattern_height, 0.0);
                let angle = (degrees % 360.0 - 90.0).to_radians();
                let mut direction = [angle.cos(), angle.sin()];
                let [_, _, width, height] = bounds;
                if width > height {
                    direction[1] *= height / width;
                } else {
                    direction[0] *= width / height;
                }
                let digest = Digest::of(2)
                    .floats(&colors[0])
                    .floats(&colors[1])
                    .floats(&stops)
                    .floats(&direction)
                    .numbers(&[oklab.into()]);
                let gradient = Gradient {
                    oklab,
                    direction,
                    colors,
                    stops,
                };
                (Self::Gradient(gradient), digest)
            }
        }
    }

    fn at(&self, from_origin: [f32; 2], size: [f32; 2]) -> Color {
        match self {
            Self::Solid(color) => *color,
            Self::Stripes { color, encoded } => scaled(*color, stripes(*encoded, from_origin)),
            Self::Gradient(gradient) => gradient.at(from_origin, size),
        }
    }
}

impl Gradient {
    fn at(&self, from_origin: [f32; 2], [width, height]: [f32; 2]) -> Color {
        let [dx, dy] = self.direction;
        let from_center = [from_origin[0] - width * 0.5, from_origin[1] - height * 0.5];
        let along = (from_center[0] * dx + from_center[1] * dy) / dx.hypot(dy).max(1e-5);
        let mut t = along / if dx.abs() > dy.abs() { width } else { height } + 0.5;
        let span = self.stops[1] - self.stops[0];
        if span.abs() > 1e-5 {
            t = (t - self.stops[0]) / span;
        }
        let t = t.clamp(0.0, 1.0);
        let mixed = std::array::from_fn(|channel| {
            self.colors[0][channel] * (1.0 - t) + self.colors[1][channel] * t
        });
        if self.oklab {
            let [red, green, blue, alpha] = oklab_to_linear(mixed);
            [red * alpha, green * alpha, blue * alpha, alpha]
        } else {
            premultiplied(mixed)
        }
    }
}

fn stripes(encoded: f32, [x, y]: [f32; 2]) -> f32 {
    let width = (encoded / 65535.0 / 255.0).max(1.0);
    let height = width + (encoded % 65535.0 / 255.0).max(1.0);
    let diagonal = (PI * 0.25).sin();
    let period = (height * diagonal).max(1e-4);
    let offset = (diagonal * (x - y)).abs() % period;
    let distance = offset.min(period - offset) - period * (width / height) * 0.5;
    (0.5 - distance).clamp(0.0, 1.0)
}

/// How much of a pixel at `distance` from an edge is inside it.
fn inside(distance: f32) -> f32 {
    (0.5 - distance).clamp(0.0, 1.0)
}

fn wave_alpha([x, y]: [f32; 2], height: f32, thickness: f32) -> f32 {
    let frequency = PI * 2.0 * thickness / height;
    let amplitude = thickness * 0.8 / height;
    let phase = x / height * frequency;
    let slope = phase.cos() * amplitude * frequency;
    let distance =
        (y / height - 0.5 - phase.sin() * amplitude) / (1.0 + slope * slope).sqrt() * height;
    inside(distance.abs() - thickness * 0.5)
}

fn pick_corner([x, y]: [f32; 2], radii: [f32; 4]) -> f32 {
    match (x < 0.0, y < 0.0) {
        (true, true) => radii[0],
        (false, true) => radii[1],
        (false, false) => radii[2],
        (true, false) => radii[3],
    }
}

fn rounded_distance([x, y]: [f32; 2], radius: f32) -> f32 {
    let outside = x.max(y);
    if radius <= 0.0 {
        return outside;
    }
    x.max(0.0).hypot(y.max(0.0)) + outside.min(0.0) - radius
}

fn inner_distance(
    corner_to_point: [f32; 2],
    from_corner_center: [f32; 2],
    border: [f32; 2],
    radius: f32,
    outer: f32,
) -> f32 {
    let straight = [
        corner_to_point[0] + border[0],
        corner_to_point[1] + border[1],
    ];
    if from_corner_center[0] <= 0.0 || from_corner_center[1] <= 0.0 {
        return -straight[0].max(straight[1]);
    }
    if straight[0] > 0.0 || straight[1] > 0.0 {
        return -1.0;
    }
    if border[0] == border[1] {
        return -(outer + border[0]);
    }
    let radii = border.map(|width| (radius - width).max(0.0));
    if radii[0] <= 0.0 || radii[1] <= 0.0 {
        return -from_corner_center[0].max(from_corner_center[1]);
    }
    let scaled = (from_corner_center[0] / radii[0].max(1e-4))
        .hypot(from_corner_center[1] / radii[1].max(1e-4));
    -(scaled - 1.0) * radii[0].min(radii[1])
}

impl Quad {
    fn at(&self, x: f32, y: f32) -> Color {
        let [left, top, width, height] = self.bounds;
        let from_origin = [x - left, y - top];
        let half = [width * 0.5, height * 0.5];
        let from_center = [from_origin[0] - half[0], from_origin[1] - half[1]];
        let color = self.fill.at(from_origin, [width, height]);

        let radius = pick_corner(from_center, self.radii);
        let border = [
            self.widths[if from_center[0] < 0.0 { 3 } else { 1 }],
            self.widths[if from_center[1] < 0.0 { 0 } else { 2 }],
        ];
        // A missing side is pushed out by half a pixel so it leaves no seam.
        let reduced = border.map(|width| if width == 0.0 { -0.5 } else { width });
        let corner_to_point = [
            from_center[0].abs() - half[0],
            from_center[1].abs() - half[1],
        ];
        let from_corner_center = corner_to_point.map(|side| side + radius);
        let outer = rounded_distance(from_corner_center, radius);
        let inner = inner_distance(corner_to_point, from_corner_center, reduced, radius, outer);
        let border_distance = inner.max(outer);

        let mut drawn = color;
        if border_distance < 0.5 {
            let width = border[0].max(border[1]).max(1.0);
            let gap = self.dashed && (x + y) % (width * 3.0) > width * 2.0;
            if !gap {
                let line = scaled(self.border, inside(border_distance));
                drawn =
                    std::array::from_fn(|channel| line[channel] + color[channel] * (1.0 - line[3]));
            }
        }
        scaled(drawn, inside(outer))
    }

    /// How far from its edges the quad stops being a plain fill.
    fn inset(&self) -> i32 {
        let most = self.radii.iter().chain(&self.widths).copied();
        most.fold(0.0, f32::max).ceil() as i32 + 2
    }
}

fn erf(x: f32) -> f32 {
    let a = x.abs();
    let t = 1.0 + (0.278_393 + (0.230_389 + 0.078_108 * (a * a)) * a) * a;
    let t2 = t * t;
    (1.0 - 1.0 / (t2 * t2)).copysign(x)
}

const SHADOW_SAMPLES: usize = 12;

impl Shadow {
    /// Writes the shadow's strength at `y` for the pixels from `left` on.
    fn row(&self, y: f32, left: i32, strength: &mut [f32]) {
        let half = [self.bounds[2] * 0.5, self.bounds[3] * 0.5];
        let center = [self.bounds[0] + half[0], self.bounds[1] + half[1]];
        let from_center_y = y - center[1];
        let sigma = self.blur;
        if sigma <= 0.5 {
            for (x, strength) in (left..).zip(strength) {
                let at = [x as f32 + 0.5 - center[0], from_center_y];
                let radius = pick_corner(at, self.radii);
                let from_corner_center = [
                    at[0].abs() - half[0] + radius,
                    at[1].abs() - half[1] + radius,
                ];
                *strength = inside(rounded_distance(from_corner_center, radius));
            }
            return;
        }
        let low = (from_center_y - 3.0 * sigma).max(-half[1]);
        let high = (from_center_y + 3.0 * sigma).min(half[1]);
        if low >= high {
            strength.fill(0.0);
            return;
        }
        // The weight and the half width of each sampled line, for both sides.
        let step = (high - low) / SHADOW_SAMPLES as f32;
        let samples = [-1.0, 1.0].map(|side| {
            let radius = pick_corner([side, from_center_y], self.radii);
            std::array::from_fn::<_, SHADOW_SAMPLES, _>(|sample| {
                let line = low + (sample as f32 + 0.5) * step;
                let dy = from_center_y - line;
                let weight =
                    (-dy * dy * 0.5 / (sigma * sigma)).exp() / ((2.0 * PI).sqrt() * sigma) * step;
                let delta = (half[1] - radius - line.abs()).min(0.0);
                let curved = half[0] - radius + (radius * radius - delta * delta).max(0.0).sqrt();
                (weight * 0.5, curved)
            })
        });
        let scale = 1.0 / (SQRT_2 * sigma);
        let at = |x: f32| {
            let sum: f32 = samples[usize::from(x >= 0.0)]
                .iter()
                .map(|(weight, curved)| {
                    weight * (erf((x + curved) * scale) - erf((x - curved) * scale))
                })
                .sum();
            sum.clamp(0.0, 1.0)
        };
        // Far from both sides, every pixel of the row is the same.
        let far = half[0] - self.reach();
        let mut middle = None;
        for (x, strength) in (left..).zip(strength) {
            let x = x as f32 + 0.5 - center[0];
            *strength = if x.abs() < far {
                *middle.get_or_insert_with(|| at(x))
            } else {
                at(x)
            };
        }
    }

    /// How far from its edges the shadow stops changing.
    fn reach(&self) -> f32 {
        self.radii.iter().copied().fold(0.0, f32::max) + 4.0 * self.blur + 1.0
    }
}

const DOUBLE: u32 = 1;
const CURLY: u32 = 2;
const DOTTED: u32 = 3;
const DASHED: u32 = 4;
const HOLLOW: u32 = 7;

impl Decoration {
    fn alpha(&self, at: [f32; 2]) -> f32 {
        let width = self.bounds[2].max(1.0);
        let height = self.bounds[3].max(1.0);
        let band = (height * 0.25).max(1.0);
        let hidden = match self.kind {
            DOUBLE => at[1] > band && at[1] < height - band,
            CURLY => return wave_alpha(at, height, band),
            DOTTED => {
                let period = (height * 2.0).max(2.0);
                at[0] % period > period * 0.5
            }
            DASHED => {
                let period = (height * 4.0).max(4.0);
                at[0] % period > period * 0.65
            }
            HOLLOW => {
                let edge = (width.min(height) * 0.2).clamp(1.0, 2.0);
                at[0] >= edge && at[0] <= width - edge && at[1] >= edge && at[1] <= height - edge
            }
            _ => false,
        };
        if hidden { 0.0 } else { 1.0 }
    }
}

const POLYCHROME: u32 = 1 << 10;

/// Where a terminal glyph goes: its image, its corner, and the columns of
/// pixels it may cover.
struct Placed {
    tile: Tile,
    corner: [i32; 2],
    visible: PixelRect,
}

impl Grid {
    pub fn rows(&self) -> usize {
        self.row_slots.len()
    }

    pub fn row(&self, row: usize) -> &[GridCellInstance] {
        let slot = (self.row_slots[row] as usize).min(self.rows() - 1);
        &self.cells[slot * self.cols..][..self.cols]
    }

    fn cell_origin(&self, row: usize, col: usize) -> [f32; 2] {
        [
            self.origin[0] + col as f32 * self.cell[0],
            self.origin[1] + row as f32 * self.cell[1],
        ]
    }

    /// Cells beside each other share an edge, so no pixel is between them.
    fn cell_pixels(&self, row: usize, col: usize) -> PixelRect {
        let [left, top] = self.cell_origin(row, col);
        let [right, bottom] = self.cell_origin(row + 1, col + 1);
        PixelRect::between([left, top], [right, bottom])
    }

    fn place(
        &self,
        row: usize,
        col: usize,
        glyph_rect: [u16; 4],
        glyph_offset: [i16; 2],
        flags: u32,
    ) -> Option<Placed> {
        let [left, top, width, height] = glyph_rect.map(i32::from);
        if width == 0 || height == 0 {
            return None;
        }
        let kind = if flags & POLYCHROME == 0 {
            AtlasTextureKind::Monochrome
        } else {
            AtlasTextureKind::Polychrome
        };
        let origin = self.cell_origin(row, col);
        // Between pixels, a glyph would be blurred and show its neighbors in the atlas.
        let corner = [0, 1].map(|axis| {
            ((origin[axis] + 0.5).floor() as i32).saturating_add(glyph_offset[axis].into())
        });
        let columns = (flags >> 8 & 3).max(1);
        let span = PixelRect::covered_by([origin[0], 0.0, columns as f32 * self.cell[0], 1.0]);
        Some(Placed {
            tile: Tile {
                kind,
                page: (flags & 0xff) as usize,
                left,
                top,
                width,
                height,
            },
            corner,
            visible: PixelRect {
                left: corner[0].max(span.left),
                top: corner[1],
                right: corner[0].saturating_add(width).min(span.right),
                bottom: corner[1].saturating_add(height),
            },
        })
    }

    /// The rows and columns whose cells may touch `area`, given how far above
    /// and below its cell a glyph may extend.
    fn cells_near(
        &self,
        area: PixelRect,
        [above, below]: [i32; 2],
    ) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
        let index = |pixel: i32, axis: usize| {
            ((pixel as f32 - self.origin[axis]) / self.cell[axis]).max(0.0) as usize
        };
        // One more on each side allows for rounding.
        let last_row = index(area.bottom.saturating_add(above), 1).saturating_add(2);
        let last_col = index(area.right, 0).saturating_add(2);
        let (last_row, last_col) = (last_row.min(self.rows()), last_col.min(self.cols));
        let first_row = index(area.top.saturating_sub(below), 1).saturating_sub(1);
        // A glyph can span three columns.
        let first_col = index(area.left, 0).saturating_sub(3);
        (
            first_row.min(last_row)..last_row,
            first_col.min(last_col)..last_col,
        )
    }

    /// Adds every cell to the tiles it touches and finds `reach`.
    pub fn add_damage(&mut self, atlases: &Atlases, damage: &mut Damage) {
        let mut reach = [0; 2];
        for row in 0..self.rows() {
            for (col, cell) in self.row(row).iter().enumerate() {
                let background = u32::from_le_bytes(cell.bg_rgba);
                let has_background = cell.bg_rgba[3] != 0;
                let glyph = self.place(row, col, cell.glyph_rect, cell.glyph_offset, cell.flags);
                if glyph.is_none() && !has_background {
                    continue;
                }
                let pixels = self.cell_pixels(row, col);
                let mut covered = pixels;
                let mut digest = Digest::of(9).floats(&self.cell_origin(row, col));
                if has_background {
                    digest = digest.numbers(&[background.into()]);
                }
                if let Some(glyph) = glyph {
                    digest = digest.numbers(&glyph_digest(
                        atlases,
                        &glyph,
                        cell.glyph_rect,
                        cell.fg_rgba,
                    ));
                    covered = extend(covered, &glyph, &mut reach);
                }
                damage.add(
                    covered.intersect(self.clip),
                    digest.clip(self.clip).finish(),
                );
            }
        }
        for (row, glyph) in &self.overflow {
            let (row, col) = (*row, glyph.col.into());
            let Some(placed) =
                self.place(row, col, glyph.glyph_rect, glyph.glyph_offset, glyph.flags)
            else {
                continue;
            };
            let digest = Digest::of(10)
                .floats(&self.cell_origin(row, col))
                .numbers(&glyph_digest(
                    atlases,
                    &placed,
                    glyph.glyph_rect,
                    glyph.fg_rgba,
                ));
            let covered = extend(self.cell_pixels(row, col), &placed, &mut reach);
            damage.add(
                covered.intersect(self.clip),
                digest.clip(self.clip).finish(),
            );
        }
        self.reach = reach;
    }
}

fn glyph_digest(
    atlases: &Atlases,
    glyph: &Placed,
    [left, top, width, height]: [u16; 4],
    color: [u8; 4],
) -> [u64; 3] {
    let tile = [left, top, width, height]
        .into_iter()
        .fold(0, |packed, side| packed << 16 | u64::from(side));
    let revision = atlases.revision(glyph.tile.kind, glyph.tile.page);
    [
        tile,
        u64::from(u32::from_le_bytes(color)) << 32
            | (glyph.tile.kind as u64) << 8
            | glyph.tile.page as u64,
        // The corner is included because the offset is not.
        revision.unwrap_or(u64::MAX)
            ^ (u64::from(glyph.corner[0] as u32) << 32 | u64::from(glyph.corner[1] as u32))
                .rotate_left(17),
    ]
}

/// Adds a glyph to the pixels of its cell, and to how far glyphs extend.
fn extend(cell: PixelRect, glyph: &Placed, reach: &mut [i32; 2]) -> PixelRect {
    if glyph.visible.is_empty() {
        return cell;
    }
    reach[0] = reach[0].max(cell.top.saturating_sub(glyph.visible.top));
    reach[1] = reach[1].max(glyph.visible.bottom.saturating_sub(cell.bottom));
    cell.union(glyph.visible)
}

/// What the commands of a frame draw from.
#[derive(Clone, Copy)]
pub(super) struct Sources<'a> {
    pub atlases: &'a Atlases,
    pub images: &'a Images,
}

/// Draws into a run of whole rows of the image.
pub(super) struct Painter<'a> {
    pixels: &'a mut [u32],
    width: usize,
    /// The first row of `pixels`.
    top: i32,
    /// What may be drawn on now.
    area: PixelRect,
    sources: Sources<'a>,
    text: TextColors,
    tables: &'static Tables,
}

impl<'a> Painter<'a> {
    pub fn new(pixels: &'a mut [u32], width: usize, top: i32, sources: Sources<'a>) -> Self {
        Self {
            pixels,
            width,
            top,
            area: PixelRect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            sources,
            text: TextColors::default(),
            tables: &TABLES,
        }
    }

    /// Draws the part of `scene` inside `damaged` from nothing.
    pub fn paint(&mut self, scene: &Scene, damaged: PixelRect) {
        let rows = (self.pixels.len() / self.width) as i32;
        self.area = damaged.intersect(PixelRect {
            left: 0,
            top: self.top,
            right: self.width as i32,
            bottom: self.top + rows,
        });
        if self.area.is_empty() {
            return;
        }
        // Nothing below a fill that hides the whole area can be seen.
        let hides = |command: &Command| {
            matches!(command.shape, Shape::Fill([_, _, _, 1.0]))
                && command.visible.contains(self.area)
        };
        let first = scene.0.iter().rposition(hides);
        if first.is_none() {
            for y in self.area.top..self.area.bottom {
                self.row(y, self.area.left, self.area.right).fill(0);
            }
        }
        for command in &scene.0[first.unwrap_or(0)..] {
            let visible = command.visible.intersect(self.area);
            if !visible.is_empty() {
                self.draw(&command.shape, visible);
            }
        }
    }

    fn row(&mut self, y: i32, left: i32, right: i32) -> &mut [u32] {
        let start = (y - self.top) as usize * self.width;
        &mut self.pixels[start + left as usize..start + right as usize]
    }

    fn fill(&mut self, area: PixelRect, color: Color) {
        if area.is_empty() || color[3] <= 0.0 {
            return;
        }
        let tables = self.tables;
        let packed = tables.pack(color);
        for y in area.top..area.bottom {
            let row = self.row(y, area.left, area.right);
            if color[3] >= 1.0 {
                row.fill(packed);
                continue;
            }
            // Neighbors usually have the same color below.
            let mut last = (row[0], tables.over(row[0], color));
            for pixel in row {
                if *pixel != last.0 {
                    last = (*pixel, tables.over(*pixel, color));
                }
                *pixel = last.1;
            }
        }
    }

    /// Draws the color that `shade` returns for the center of each pixel.
    fn shade(&mut self, area: PixelRect, shade: impl Fn(f32, f32) -> Color) {
        if area.is_empty() {
            return;
        }
        let tables = self.tables;
        for y in area.top..area.bottom {
            for (x, pixel) in (area.left..).zip(self.row(y, area.left, area.right)) {
                let color = shade(x as f32 + 0.5, y as f32 + 0.5);
                if color[3] > 0.0 {
                    *pixel = tables.over(*pixel, color);
                }
            }
        }
    }

    fn draw(&mut self, shape: &Shape, visible: PixelRect) {
        match shape {
            Shape::Fill(color) => self.fill(visible, *color),
            Shape::Quad(quad) => self.quad(quad, visible),
            Shape::Shadow(shadow) => self.shadow(shadow, visible),
            Shape::Glyph(glyph) => self.glyph(glyph, visible),
            Shape::Sprite(sprite) => self.sprite(sprite, visible),
            Shape::Path { vertices, color } => {
                for triangle in vertices.as_chunks::<3>().0 {
                    self.triangle(triangle, *color, visible);
                }
            }
            Shape::Wave {
                bounds: [left, top, _, height],
                thickness,
                color,
            } => self.shade(visible, |x, y| {
                let alpha = wave_alpha([x - left, y - top], height.max(1.0), *thickness);
                scaled(*color, alpha)
            }),
            Shape::Decoration(line) => self.shade(visible, |x, y| {
                let alpha = line.alpha([x - line.bounds[0], y - line.bounds[1]]);
                scaled(line.color, alpha)
            }),
            Shape::GridBackgrounds(grid) => self.grid_backgrounds(grid, visible),
            Shape::GridGlyphs(grid) => self.grid_glyphs(grid, visible),
        }
    }

    fn quad(&mut self, quad: &Quad, visible: PixelRect) {
        let Fill::Solid(color) = quad.fill else {
            self.shade(visible, |x, y| quad.at(x, y));
            return;
        };
        // Away from the edges a solid quad is a plain fill.
        let bounds = PixelRect::covered_by(quad.bounds);
        let inset = quad.inset();
        let middle = PixelRect {
            left: bounds.left.saturating_add(inset),
            top: bounds.top.saturating_add(inset),
            right: bounds.right.saturating_sub(inset),
            bottom: bounds.bottom.saturating_sub(inset),
        };
        if middle.is_empty() {
            self.shade(visible, |x, y| quad.at(x, y));
            return;
        }
        for y in visible.top..visible.bottom {
            let row = PixelRect {
                top: y,
                bottom: y + 1,
                ..visible
            };
            let left = PixelRect {
                right: middle.left,
                ..row
            };
            let right = PixelRect {
                left: middle.right,
                ..row
            };
            let center = row.intersect(PixelRect {
                top: y,
                bottom: y + 1,
                ..middle
            });
            self.shade(row.intersect(left), |x, y| quad.at(x, y));
            if y >= middle.top && y < middle.bottom {
                self.fill(center, color);
            } else if quad.dashed {
                self.shade(center, |x, y| quad.at(x, y));
            } else {
                // The edge has the same color all along the row.
                let at = quad.at(middle.left as f32 + 0.5, y as f32 + 0.5);
                self.fill(center, at);
            }
            self.shade(row.intersect(right), |x, y| quad.at(x, y));
        }
    }

    fn shadow(&mut self, shadow: &Shadow, visible: PixelRect) {
        let tables = self.tables;
        let mut strength = vec![0.0; (visible.right - visible.left) as usize];
        let half = shadow.bounds[3] * 0.5;
        let is_middle = |y: f32| (y - shadow.bounds[1] - half).abs() < half - shadow.reach();
        let mut has_middle = false;
        for y in visible.top..visible.bottom {
            let center = y as f32 + 0.5;
            // Far from the top and the bottom, every row is the same.
            let middle = is_middle(center);
            if !(middle && has_middle) {
                shadow.row(center, visible.left, &mut strength);
            }
            has_middle = middle;
            let row = self.row(y, visible.left, visible.right);
            for (pixel, strength) in row.iter_mut().zip(&strength) {
                if *strength > 0.0 {
                    *pixel = tables.over(*pixel, scaled(shadow.color, *strength));
                }
            }
        }
    }

    fn glyph(&mut self, glyph: &Glyph, visible: PixelRect) {
        let [left, top, width, height] = glyph.bounds;
        let tile = glyph.tile;
        let exact = left.fract() == 0.0
            && top.fract() == 0.0
            && width == tile.width as f32
            && height == tile.height as f32;
        if exact {
            self.texels(tile, [left as i32, top as i32], glyph.color, visible);
            return;
        }
        let step = [tile.width as f32 / width, tile.height as f32 / height];
        let texel = |x: f32, y: f32| {
            [
                tile.left as f32 + (x - left) * step[0],
                tile.top as f32 + (y - top) * step[1],
            ]
        };
        let tables = self.tables;
        let atlases = self.sources.atlases;
        let Some(page) = atlases.page(tile.kind, tile.page) else {
            return;
        };
        let side = [atlases.side(); 2];
        match tile.kind {
            AtlasTextureKind::Monochrome => {
                let text = self.text.get(glyph.color);
                self.shade(visible, |x, y| {
                    let [coverage] = sample(texel(x, y), side, |at| [f32::from(page[at]) / 255.0]);
                    text.between(coverage)
                });
            }
            AtlasTextureKind::Polychrome => {
                let pixels = page.as_chunks::<4>().0;
                self.shade(visible, |x, y| {
                    sample(texel(x, y), side, |at| tables.decode_rgba(pixels[at]))
                });
            }
        }
    }

    /// Copies a glyph whose pixels match the image's, with its corner at `corner`.
    fn texels(&mut self, tile: Tile, corner: [i32; 2], color: Color, visible: PixelRect) {
        let tables = self.tables;
        let atlases = self.sources.atlases;
        let Some(page) = atlases.page(tile.kind, tile.page) else {
            return;
        };
        let side = atlases.side() as i32;
        if tile.left < 0
            || tile.top < 0
            || tile.left.saturating_add(tile.width) > side
            || tile.top.saturating_add(tile.height) > side
        {
            return;
        }
        let text = (tile.kind == AtlasTextureKind::Monochrome).then(|| self.text.get(color));
        let columns = (visible.right - visible.left) as usize;
        for y in visible.top..visible.bottom {
            let from = (tile.top + y - corner[1]) * side + tile.left + visible.left - corner[0];
            let from = from as usize;
            let row = self.row(y, visible.left, visible.right);
            if let Some(text) = &text {
                for (pixel, coverage) in row.iter_mut().zip(&page[from..from + columns]) {
                    if *coverage != 0 {
                        *pixel = tables.over(*pixel, text.at(*coverage));
                    }
                }
            } else {
                let texels = &page.as_chunks::<4>().0[from..from + columns];
                for (pixel, texel) in row.iter_mut().zip(texels) {
                    if texel[3] != 0 {
                        *pixel = tables.over(*pixel, tables.decode_rgba(*texel));
                    }
                }
            }
        }
    }

    fn sprite(&mut self, sprite: &Sprite, visible: PixelRect) {
        let Some(image) = self.sources.images.get(sprite.texture) else {
            return;
        };
        let tables = self.tables;
        let pixels = image.pixels.as_chunks::<4>().0;
        let side = [image.width as usize, image.height as usize];
        let [left, top, width, height] = sprite.bounds;
        let [from_x, from_y, across, down] = sprite.source;
        let start = [from_x * side[0] as f32, from_y * side[1] as f32];
        let step = [
            across * side[0] as f32 / width,
            down * side[1] as f32 / height,
        ];
        let texel = |x: f32, y: f32| {
            [
                start[0] + (x - left) * step[0],
                start[1] + (y - top) * step[1],
            ]
        };
        let half = [width * 0.5, height * 0.5];
        let finish = |x: f32, y: f32, [red, green, blue, alpha]: Color| {
            let edge =
                ((x - left - half[0]).abs() - half[0]).max((y - top - half[1]).abs() - half[1]);
            let alpha = alpha * sprite.opacity * inside(edge);
            [red * alpha, green * alpha, blue * alpha, alpha]
        };
        // An image at its own size needs no filtering.
        let first = texel(visible.left as f32 + 0.5, visible.top as f32 + 0.5);
        let exact = (0..2).all(|axis| {
            (step[axis] - 1.0).abs() < 1e-5 && (first[axis].fract() - 0.5).abs() < 0.01
        });
        if exact {
            self.shade(visible, |x, y| {
                let [u, v] = texel(x, y).map(|at| at.max(0.0) as usize);
                let at = v.min(side[1] - 1) * side[0] + u.min(side[0] - 1);
                finish(x, y, tables.decode_rgba(pixels[at]))
            });
        } else {
            self.shade(visible, |x, y| {
                let color = sample(texel(x, y), side, |at| tables.decode_rgba(pixels[at]));
                finish(x, y, color)
            });
        }
    }

    /// Fills the pixels whose centers are inside a triangle. A center exactly on
    /// an edge shared by two triangles belongs to one of them, as on a GPU.
    fn triangle(&mut self, triangle: &[[f32; 2]; 3], color: Color, visible: PixelRect) {
        const PIXEL: i64 = 256;
        let fixed = |at: f32| (at.clamp(-1e6, 1e6) * PIXEL as f32).round_ties_even() as i64;
        let [a, mut b, mut c] = triangle.map(|vertex| vertex.map(fixed));
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if area == 0 {
            return;
        }
        if area < 0 {
            std::mem::swap(&mut b, &mut c);
        }
        let top = a[1].min(b[1]).min(c[1]).div_euclid(PIXEL) as i32;
        let bottom = a[1].max(b[1]).max(c[1]).div_euclid(PIXEL) as i32 + 1;
        for y in top.max(visible.top)..bottom.min(visible.bottom) {
            let center_y = i64::from(y) * PIXEL + PIXEL / 2;
            let (mut left, mut right) = (i64::from(visible.left), i64::from(visible.right));
            for (from, to) in [(a, b), (b, c), (c, a)] {
                let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
                let owns_edge = dy < 0 || (dy == 0 && dx > 0);
                // Pixel x is inside if `at_zero - dy * PIXEL * x >= 0`.
                let at_zero =
                    dx * (center_y - from[1]) - dy * (PIXEL / 2 - from[0]) - i64::from(!owns_edge);
                let per_pixel = dy * PIXEL;
                if per_pixel > 0 {
                    right = right.min(at_zero.div_euclid(per_pixel) + 1);
                } else if per_pixel < 0 {
                    left = left.max(-at_zero.div_euclid(-per_pixel));
                } else if at_zero < 0 {
                    right = left;
                }
            }
            if left < right {
                let span = PixelRect {
                    left: left as i32,
                    top: y,
                    right: right as i32,
                    bottom: y + 1,
                };
                self.fill(span, color);
            }
        }
    }

    fn grid_backgrounds(&mut self, grid: &Grid, visible: PixelRect) {
        let (rows, cols) = grid.cells_near(visible, [0; 2]);
        for row in rows {
            let cells = grid.row(row);
            let mut col = cols.start;
            while col < cols.end {
                let color = cells[col].bg_rgba;
                let first = grid.cell_pixels(row, col);
                let mut run = first;
                col += 1;
                // Equal neighbors fill as one.
                while col < cols.end && cells[col].bg_rgba == color {
                    run.right = grid.cell_pixels(row, col).right;
                    col += 1;
                }
                if color[3] != 0 {
                    let srgb = color.map(|channel| f32::from(channel) / 255.0);
                    self.fill(run.intersect(visible), premultiplied(srgb));
                }
            }
        }
    }

    fn grid_glyphs(&mut self, grid: &Grid, visible: PixelRect) {
        let (rows, cols) = grid.cells_near(visible, grid.reach);
        for row in rows {
            for (col, cell) in cols.clone().zip(&grid.row(row)[cols.clone()]) {
                let glyph = grid.place(row, col, cell.glyph_rect, cell.glyph_offset, cell.flags);
                self.placed(glyph, cell.fg_rgba, visible);
            }
        }
        for (row, glyph) in &grid.overflow {
            let placed = grid.place(
                *row,
                glyph.col.into(),
                glyph.glyph_rect,
                glyph.glyph_offset,
                glyph.flags,
            );
            self.placed(placed, glyph.fg_rgba, visible);
        }
    }

    fn placed(&mut self, glyph: Option<Placed>, color: [u8; 4], visible: PixelRect) {
        if let Some(glyph) = glyph {
            let visible = glyph.visible.intersect(visible);
            if !visible.is_empty() {
                let color = color.map(|channel| f32::from(channel) / 255.0);
                self.texels(glyph.tile, glyph.corner, color, visible);
            }
        }
    }
}

/// Blends the four texels around `texel`, repeating those at the edges.
fn sample<const N: usize>(
    texel: [f32; 2],
    side: [usize; 2],
    fetch: impl Fn(usize) -> [f32; N],
) -> [f32; N] {
    let [(x0, x1, right), (y0, y1, down)] = [0, 1].map(|axis| {
        let at = texel[axis] - 0.5;
        let last = side[axis] as i32 - 1;
        let first = at.floor() as i32;
        (
            first.clamp(0, last) as usize,
            first.saturating_add(1).clamp(0, last) as usize,
            at - at.floor(),
        )
    });
    let corners = [
        (fetch(y0 * side[0] + x0), (1.0 - right) * (1.0 - down)),
        (fetch(y0 * side[0] + x1), right * (1.0 - down)),
        (fetch(y1 * side[0] + x0), (1.0 - right) * down),
        (fetch(y1 * side[0] + x1), right * down),
    ];
    std::array::from_fn(|channel| {
        corners
            .iter()
            .map(|(color, weight)| color[channel] * weight)
            .sum()
    })
}
