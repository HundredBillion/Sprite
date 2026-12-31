//! Draws offscreen and checks the pixels that come back.
//!
//! Each renderer that is not Metal includes this file, so that all of them must
//! draw the same. A renderer's own `tests` module says how to open it.

use super::tests::{Gpu, open};
use super::*;
use crate::geometry::{
    Background, BorderStyle, Corners, Edges, Hsla, bounds, linear_color_stop, linear_gradient,
    point, rgb, size,
};
use crate::gpu::{AtlasTextureId, AtlasTile, PathVertex as PathPoint};
use crate::retained::RetainedGrid;

pub(super) const WHITE: [u8; 4] = [255; 4];
pub(super) const RED: [u8; 4] = [255, 0, 0, 255];
pub(super) const GREEN: [u8; 4] = [0, 255, 0, 255];
pub(super) const BLUE: [u8; 4] = [0, 0, 255, 255];
pub(super) const NONE: [u8; 4] = [0; 4];

pub(super) fn area(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
    bounds(
        point(ScaledPixels(x), ScaledPixels(y)),
        size(ScaledPixels(width), ScaledPixels(height)),
    )
}

/// A 64 by 64 image to draw into.
pub(super) struct Canvas(pub Gpu);

pub(super) const SIDE: u32 = 64;

impl Canvas {
    pub fn new() -> Self {
        Self(open(SIDE))
    }

    pub fn draw(&mut self, draw: impl FnOnce(&mut Gpu)) -> Pixels {
        let side = DevicePixels(SIDE as i32);
        self.0.begin_frame(size(side, side), 1.0);
        draw(&mut self.0);
        self.0.end_frame();
        Pixels(self.0.readback_offscreen_bgra().expect("readback"))
    }
}

#[derive(PartialEq, Eq, Debug)]
pub(super) struct Pixels(Vec<u8>);

impl Pixels {
    /// The RGBA color at `(x, y)`.
    pub fn at(&self, x: usize, y: usize) -> [u8; 4] {
        let start = (y * SIDE as usize + x) * 4;
        [
            self.0[start + 2],
            self.0[start + 1],
            self.0[start],
            self.0[start + 3],
        ]
    }

    #[track_caller]
    fn assert_near(&self, x: usize, y: usize, expected: [u8; 4], tolerance: u8) {
        let actual = self.at(x, y);
        let near = actual
            .iter()
            .zip(&expected)
            .all(|(a, b)| a.abs_diff(*b) <= tolerance);
        assert!(near, "({x}, {y}) is {actual:?}, expected {expected:?}");
    }
}

pub(super) fn everywhere() -> Bounds<ScaledPixels> {
    area(0.0, 0.0, SIDE as f32, SIDE as f32)
}

pub(super) fn quad(
    bounds: Bounds<ScaledPixels>,
    background: impl Into<Background>,
) -> QuadPrimitive {
    QuadPrimitive {
        bounds,
        clip: everywhere(),
        corner_radii: Corners::default(),
        border_widths: Edges::default(),
        background: background.into(),
        border_color: Hsla::default(),
        border_style: BorderStyle::Solid,
    }
}

pub(super) fn whole_image() -> Bounds<f32> {
    bounds(point(0.0, 0.0), size(1.0, 1.0))
}

pub(super) fn sprite(texture: TextureId, bounds: Bounds<ScaledPixels>) -> SpritePrimitive {
    SpritePrimitive {
        bounds,
        clip: everywhere(),
        texture,
        source_uv: whole_image(),
        opacity: 1.0,
    }
}

fn triangle(corners: [(f32, f32); 3], color: u32) -> PathPrimitive {
    PathPrimitive {
        bounds: everywhere(),
        clip: everywhere(),
        vertices: corners
            .into_iter()
            .map(|(x, y)| PathPoint {
                position: point(ScaledPixels(x), ScaledPixels(y)),
            })
            .collect(),
        color: rgb(color).into(),
    }
}

/// Uploads an 8 by 8 tile of one value and returns it.
pub(super) fn tile(
    gpu: &mut Gpu,
    kind: AtlasTextureKind,
    page: u16,
    x: i32,
    pixel: &[u8],
) -> AtlasTile {
    let origin = point(DevicePixels(x), DevicePixels(0));
    let side = size(DevicePixels(8), DevicePixels(8));
    gpu.upload_atlas_tile(kind, page, origin, side, &pixel.repeat(64))
        .expect("upload");
    let texture_id = AtlasTextureId {
        index: page.into(),
        kind,
    };
    AtlasTile::new(texture_id, 1, 0, bounds(origin, side))
}

pub(super) fn glyph(tile: AtlasTile, bounds: Bounds<ScaledPixels>, color: u32) -> GlyphPrimitive {
    GlyphPrimitive {
        bounds,
        clip: everywhere(),
        tile,
        color: rgb(color).into(),
    }
}

pub(super) fn cell(background: [u8; 4]) -> GridCellInstance {
    GridCellInstance {
        fg_rgba: WHITE,
        bg_rgba: background,
        ..Default::default()
    }
}

pub(super) const MONO: AtlasTextureKind = AtlasTextureKind::Monochrome;
const COLOR: AtlasTextureKind = AtlasTextureKind::Polychrome;
const POLYCHROME_FLAG: u32 = 1 << 10;

pub(super) fn cell_size() -> Size<ScaledPixels> {
    size(ScaledPixels(8.0), ScaledPixels(8.0))
}

pub(super) fn draw_live_grid(gpu: &mut Gpu, grid: &RetainedGrid) {
    gpu.draw_retained_grid_retained(
        grid.id(),
        everywhere(),
        everywhere(),
        cell_size(),
        grid.row_slots(),
        grid.cells(),
        grid.slot_generations(),
        &grid.overflow_glyphs(),
        grid.decorations(),
        &[],
    );
}

#[test]
fn srgb_colors_come_back_unchanged() {
    let pixels = Canvas::new().draw(|gpu| {
        gpu.draw_quad(&quad(area(0.0, 0.0, 16.0, 64.0), rgb(0x4080c0)));
        gpu.draw_path(&triangle(
            [(16.0, 0.0), (48.0, 0.0), (16.0, 64.0)],
            0x804020,
        ));
        gpu.draw_retained_grid_surface(
            area(48.0, 0.0, 8.0, 8.0),
            everywhere(),
            cell_size(),
            &[0],
            &[cell([0x30, 0x70, 0xb0, 0xff])],
            &[],
            &[],
            &[],
        );
    });
    pixels.assert_near(8, 8, [0x40, 0x80, 0xc0, 255], 1);
    pixels.assert_near(20, 8, [0x80, 0x40, 0x20, 255], 1);
    pixels.assert_near(52, 4, [0x30, 0x70, 0xb0, 255], 1);
    assert_eq!(pixels.at(60, 60), NONE);
}

#[test]
fn half_transparent_colors_blend_in_linear_light() {
    let mut canvas = Canvas::new();
    let straight = canvas
        .0
        .create_texture(1, 1, &[255, 0, 0, 128])
        .expect("texture");
    // Color glyphs are premultiplied, and half of full red is 188 in sRGB.
    let premultiplied = tile(&mut canvas.0, COLOR, 0, 0, &[188, 0, 0, 128]);
    let pixels = canvas.draw(|gpu| {
        gpu.draw_quad(&quad(everywhere(), rgb(0x0000ff)));
        let mut red = Hsla::from(rgb(0xff0000));
        red.a = 0.5;
        gpu.draw_quad(&quad(area(0.0, 0.0, 16.0, 16.0), red));
        gpu.draw_sprite(&sprite(straight, area(16.0, 0.0, 16.0, 16.0)));
        gpu.draw_glyph(&glyph(premultiplied, area(32.0, 0.0, 8.0, 8.0), 0xffffff));
    });
    for x in [8, 24, 36] {
        pixels.assert_near(x, 4, [188, 0, 188, 255], 2);
    }
}

#[test]
fn quads_have_rounded_corners_and_borders() {
    let pixels = Canvas::new().draw(|gpu| {
        gpu.draw_quad(&QuadPrimitive {
            corner_radii: Corners::all(ScaledPixels(12.0)),
            border_widths: Edges::all(ScaledPixels(4.0)),
            border_color: rgb(0xff0000).into(),
            ..quad(area(8.0, 8.0, 48.0, 48.0), rgb(0x0000ff))
        });
    });
    assert_eq!(pixels.at(9, 9), NONE);
    pixels.assert_near(32, 10, RED, 1);
    pixels.assert_near(54, 32, RED, 1);
    pixels.assert_near(32, 32, BLUE, 1);
}

#[test]
fn a_dashed_border_has_gaps_that_show_the_background() {
    let pixels = Canvas::new().draw(|gpu| {
        gpu.draw_quad(&QuadPrimitive {
            border_widths: Edges::all(ScaledPixels(2.0)),
            border_color: rgb(0xff0000).into(),
            border_style: BorderStyle::Dashed,
            ..quad(everywhere(), rgb(0x0000ff))
        });
    });
    let edge: Vec<_> = (8..56).map(|x| pixels.at(x, 0)).collect();
    assert!(edge.contains(&RED));
    assert!(edge.contains(&BLUE));
}

#[test]
fn a_gradient_runs_from_the_first_color_to_the_second() {
    let pixels = Canvas::new().draw(|gpu| {
        let gradient = linear_gradient(
            90.0,
            linear_color_stop(rgb(0xff0000), 0.0),
            linear_color_stop(rgb(0x0000ff), 1.0),
        );
        gpu.draw_quad(&quad(everywhere(), gradient));
    });
    pixels.assert_near(0, 32, RED, 4);
    pixels.assert_near(63, 32, BLUE, 4);
    pixels.assert_near(32, 32, [127, 0, 128, 255], 4);
}

#[test]
fn a_shadow_fades_out() {
    let pixels = Canvas::new().draw(|gpu| {
        gpu.draw_shadow(&ShadowPrimitive {
            bounds: area(20.0, 20.0, 24.0, 24.0),
            clip: everywhere(),
            corner_radii: Corners::all(ScaledPixels(4.0)),
            color: rgb(0x000000).into(),
            blur_radius: ScaledPixels(4.0),
        });
    });
    let alpha = |x| pixels.at(x, 32)[3];
    assert!(alpha(32) >= 245, "center {}", alpha(32));
    assert!((80..180).contains(&alpha(44)), "edge {}", alpha(44));
    assert!((10..alpha(44)).contains(&alpha(47)), "halo {}", alpha(47));
    assert_eq!(alpha(62), 0);
}

#[test]
fn underlines_are_straight_or_wavy() {
    let underline = |y, wavy| UnderlinePrimitive {
        bounds: area(0.0, y, 64.0, 8.0),
        clip: everywhere(),
        color: rgb(0xff0000).into(),
        thickness: ScaledPixels(2.0),
        wavy,
    };
    let pixels = Canvas::new().draw(|gpu| {
        gpu.draw_underline(&underline(0.0, false));
        gpu.draw_underline(&underline(16.0, true));
    });
    assert_eq!(pixels.at(32, 0), RED);
    assert_eq!(pixels.at(32, 7), RED);
    let wave: usize = (16..24)
        .flat_map(|y| (0..64).map(move |x| (x, y)))
        .filter(|(x, y)| pixels.at(*x, *y)[3] > 128)
        .count();
    assert!((64..256).contains(&wave), "{wave} of 512 pixels are lit");
}

#[test]
fn everything_is_clipped() {
    let clip = area(16.0, 16.0, 16.0, 16.0);
    let mut canvas = Canvas::new();
    let letter = tile(&mut canvas.0, MONO, 0, 0, &[255]);
    let image = canvas.0.create_texture(1, 1, &WHITE).expect("texture");
    let draws: [&dyn Fn(&mut Gpu); 6] = [
        &|gpu| {
            gpu.draw_quad(&QuadPrimitive {
                clip,
                ..quad(everywhere(), rgb(0xffffff))
            });
        },
        &|gpu| {
            gpu.draw_glyph(&GlyphPrimitive {
                clip,
                ..glyph(letter, everywhere(), 0xffffff)
            });
        },
        &|gpu| {
            gpu.draw_sprite(&SpritePrimitive {
                clip,
                ..sprite(image, everywhere())
            });
        },
        &|gpu| {
            gpu.draw_path(&PathPrimitive {
                clip,
                ..triangle([(0.0, 0.0), (128.0, 0.0), (0.0, 128.0)], 0xffffff)
            });
        },
        &|gpu| {
            gpu.draw_underline(&UnderlinePrimitive {
                bounds: everywhere(),
                clip,
                color: rgb(0xffffff).into(),
                thickness: ScaledPixels(64.0),
                wavy: false,
            });
        },
        &|gpu| {
            gpu.draw_retained_grid_surface(
                everywhere(),
                clip,
                size(ScaledPixels(64.0), ScaledPixels(64.0)),
                &[0],
                &[cell(WHITE)],
                &[],
                &[],
                &[],
            );
        },
    ];
    for (index, draw) in draws.iter().enumerate() {
        let pixels = canvas.draw(draw);
        for (x, y) in [(16, 16), (31, 31)] {
            assert_eq!(pixels.at(x, y), WHITE, "draw {index} at ({x}, {y})");
        }
        for (x, y) in [(15, 16), (16, 15), (32, 31), (31, 32)] {
            assert_eq!(pixels.at(x, y), NONE, "draw {index} at ({x}, {y})");
        }
    }
}

#[test]
fn later_draws_cover_earlier_ones_of_another_kind() {
    let mut canvas = Canvas::new();
    let image = canvas.0.create_texture(1, 1, &GREEN).expect("texture");
    let pixels = canvas.draw(|gpu| {
        gpu.draw_quad(&quad(everywhere(), rgb(0xff0000)));
        gpu.draw_sprite(&sprite(image, area(0.0, 0.0, 32.0, 32.0)));
        gpu.draw_quad(&quad(area(0.0, 0.0, 16.0, 16.0), rgb(0x0000ff)));
    });
    assert_eq!(pixels.at(8, 8), BLUE);
    assert_eq!(pixels.at(24, 24), GREEN);
    assert_eq!(pixels.at(48, 48), RED);
}

#[test]
fn the_atlas_keeps_its_glyphs_when_it_grows() {
    let mut canvas = Canvas::new();
    let first = tile(&mut canvas.0, MONO, 0, 0, &[255]);
    let later = tile(&mut canvas.0, MONO, 2, 8, &[255]);
    let beside = tile(&mut canvas.0, MONO, 0, 8, &[255]);
    let pixels = canvas.draw(|gpu| {
        for (index, tile) in [first, later, beside].into_iter().enumerate() {
            let place = area(index as f32 * 8.0, 0.0, 8.0, 8.0);
            gpu.draw_glyph(&glyph(tile, place, 0xffffff));
        }
    });
    for x in [4, 12, 20] {
        assert_eq!(pixels.at(x, 4), WHITE);
    }
    let side = size(DevicePixels(8), DevicePixels(8));
    for (kind, page, bytes) in [(MONO, 64, 64), (COLOR, 16, 256)] {
        let refused =
            canvas
                .0
                .upload_atlas_tile(kind, page, Point::default(), side, &vec![0; bytes]);
        assert_eq!(refused, Err(GpuError::OutOfBoundsRegion));
    }
}

#[test]
fn a_grid_draws_images_backgrounds_glyphs_and_lines_in_order() {
    let mut canvas = Canvas::new();
    let letter = tile(&mut canvas.0, MONO, 0, 0, &[255]);
    let emoji = tile(&mut canvas.0, COLOR, 0, 0, &GREEN);
    let image = canvas.0.create_texture(1, 1, &BLUE).expect("texture");
    let glyph_cell = |tile: AtlasTile, flags| GridCellInstance {
        glyph_rect: [tile.bounds.origin.x.0 as u16, 0, 8, 4],
        flags,
        ..cell(NONE)
    };
    // Row 0 is stored in slot 1 and row 1 in slot 0.
    let cells = [
        cell(NONE),
        cell(NONE),
        cell(NONE),
        glyph_cell(letter, 0),
        glyph_cell(emoji, POLYCHROME_FLAG),
        cell(RED),
    ];
    let over = OverflowGlyph {
        row_slot: 0,
        col: 2,
        glyph_rect: [0, 0, 8, 8],
        glyph_offset: [-4, 0],
        fg_rgba: RED,
        flags: 0,
        reserved: 0,
    };
    let line = GridDecorationInstance {
        bounds: [0.0, 6.0, 24.0, 2.0],
        color_rgba: BLUE,
        kind: 0,
    };
    let placement = |layer, x, y| TexturePlacementRef {
        texture: image,
        layer,
        source_uv: whole_image(),
        dest_bounds: area(x, y, 4.0, 4.0),
        clip: everywhere(),
    };
    let pixels = canvas.draw(|gpu| {
        gpu.draw_retained_grid_surface(
            area(0.0, 0.0, 24.0, 16.0),
            everywhere(),
            cell_size(),
            &[1, 0],
            &cells,
            &[over],
            &[line],
            &[
                placement(TextureLayer::BelowBackground, 16.0, 0.0),
                placement(TextureLayer::BelowText, 0.0, 0.0),
                placement(TextureLayer::BelowText, 20.0, 0.0),
                placement(TextureLayer::AboveText, 8.0, 0.0),
            ],
        );
    });
    assert_eq!(pixels.at(2, 2), WHITE, "text covers an image below text");
    assert_eq!(pixels.at(10, 2), BLUE, "an image above text covers it");
    assert_eq!(pixels.at(14, 2), GREEN, "color glyphs keep their color");
    assert_eq!(pixels.at(18, 2), RED, "a background covers an image below");
    assert_eq!(pixels.at(22, 2), BLUE, "an image below text covers it");
    assert_eq!(pixels.at(4, 7), BLUE, "lines are drawn");
    assert_eq!(pixels.at(14, 12), NONE, "a glyph stays in its cell");
    assert_eq!(pixels.at(18, 12), RED, "overflow glyphs follow their row");
}

#[test]
fn glyphs_stay_sharp_in_cells_that_start_between_pixels() {
    let mut canvas = Canvas::new();
    tile(&mut canvas.0, MONO, 0, 0, &[255]);
    let blank = tile(&mut canvas.0, MONO, 0, 8, &[0]);
    tile(&mut canvas.0, MONO, 0, 16, &[255]);
    let blank = GridCellInstance {
        glyph_rect: [blank.bounds.origin.x.0 as u16, 0, 8, 8],
        ..cell(NONE)
    };
    let pixels = canvas.draw(|gpu| {
        gpu.draw_retained_grid_surface(
            everywhere(),
            everywhere(),
            size(ScaledPixels(8.4), ScaledPixels(8.4)),
            &[0],
            &[blank; 5],
            &[],
            &[],
            &[],
        );
    });
    for x in 0..42 {
        assert_eq!(
            pixels.at(x, 4),
            NONE,
            "a neighbor in the atlas shows at {x}"
        );
    }
}

#[test]
fn grid_lines_have_the_shape_of_their_kind() {
    let line = |kind: u32| GridDecorationInstance {
        bounds: [0.0, kind as f32 * 8.0, 64.0, 8.0],
        color_rgba: WHITE,
        kind,
    };
    let lines: Vec<_> = (0..8).map(line).collect();
    let pixels = Canvas::new().draw(|gpu| {
        gpu.draw_retained_grid_surface(
            everywhere(),
            everywhere(),
            cell_size(),
            &[],
            &[],
            &[],
            &lines,
            &[],
        );
    });
    let lit = |kind: usize| {
        (kind * 8..kind * 8 + 8)
            .flat_map(|y| (0..64).map(move |x| (x, y)))
            .filter(|(x, y)| pixels.at(*x, *y)[3] > 128)
            .count()
    };
    for solid in [0, 5, 6] {
        assert_eq!(lit(solid), 512, "kind {solid}");
    }
    // Two 2-pixel bands, a wave, half of each period, 65% of it, and an outline.
    assert_eq!(pixels.at(32, 12), NONE);
    assert_eq!(pixels.at(32, 60), NONE);
    assert_eq!(pixels.at(0, 60), WHITE);
    for (kind, expected) in [(1, 250..330), (2, 64..200), (3, 230..280), (4, 300..370)] {
        assert!(expected.contains(&lit(kind)), "kind {kind}: {}", lit(kind));
    }
    // The 1.6 pixel outline covers two pixels on each side.
    assert_eq!(lit(7), 512 - 60 * 4);
}

#[test]
fn textures_are_checked_and_counted() {
    let mut canvas = Canvas::new();
    let gpu = &mut canvas.0;
    let max = gpu.max_texture_dimension();
    assert!(matches!(
        gpu.create_texture(max + 1, 1, &[]),
        Err(GpuError::InvalidDimensions { .. })
    ));
    assert!(matches!(
        gpu.create_texture(2, 2, &[0; 15]),
        Err(GpuError::PixelBufferMismatch { .. })
    ));
    let id = gpu.create_texture(2, 2, &RED.repeat(4)).expect("texture");
    assert_eq!(gpu.vram_budget.used_bytes(), 16);
    assert_eq!(
        gpu.update_texture(id, 1, 0, 2, 1, &[0; 8]),
        Err(GpuError::OutOfBoundsRegion)
    );
    gpu.update_texture(id, 1, 0, 1, 2, &GREEN.repeat(2))
        .expect("update");
    let pixels = canvas.draw(|gpu| gpu.draw_sprite(&sprite(id, everywhere())));
    assert_eq!(pixels.at(2, 32), RED);
    assert_eq!(pixels.at(61, 32), GREEN);
    let gpu = &mut canvas.0;
    gpu.retire_texture(id);
    assert_eq!(gpu.vram_budget.used_bytes(), 0);
    assert_eq!(
        gpu.update_texture(id, 0, 0, 1, 1, &RED),
        Err(GpuError::InvalidTexture(id))
    );
    canvas.draw(|gpu| gpu.draw_sprite(&sprite(id, everywhere())));
}

#[test]
fn unusable_numbers_draw_nothing() {
    let pixels = Canvas::new().draw(|gpu| {
        for bad in [f32::NAN, f32::INFINITY, 0.0, -4.0] {
            gpu.draw_quad(&quad(area(0.0, 0.0, bad, 8.0), rgb(0xffffff)));
            gpu.draw_path(&triangle([(bad, bad), (bad, 9.0), (bad, 0.0)], 0xffffff));
            gpu.draw_retained_grid_surface(
                everywhere(),
                everywhere(),
                size(ScaledPixels(bad), ScaledPixels(8.0)),
                &[0],
                &[cell(WHITE)],
                &[],
                &[],
                &[],
            );
        }
        // A slot and an atlas page that do not exist.
        gpu.draw_retained_grid_surface(
            everywhere(),
            everywhere(),
            cell_size(),
            &[u32::MAX],
            &[GridCellInstance {
                glyph_rect: [0, 0, 8, 8],
                flags: 0xff,
                ..cell(NONE)
            }],
            &[],
            &[],
            &[],
        );
    });
    assert!(pixels.0.iter().all(|byte| *byte == 0));
}
