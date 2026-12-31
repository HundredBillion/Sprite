//! Draws the same picture with `wgpu` and with the CPU and compares them.

use super::software::SoftwareGpu;
use super::wgpu::WgpuGpu;
use super::*;
use crate::geometry::{
    Hsla, bounds, linear_color_stop, linear_gradient, pattern_slash, point, rgb, size,
};
use crate::retained::OverflowGlyph;

const SIDE: i32 = 320;

fn area(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
    bounds(
        point(ScaledPixels(x), ScaledPixels(y)),
        size(ScaledPixels(width), ScaledPixels(height)),
    )
}

/// A color with some transparency.
fn faint(color: u32) -> Hsla {
    let mut color = Hsla::from(rgb(color));
    color.a = 0.6;
    color
}

#[expect(
    clippy::expect_used,
    reason = "a test helper, which clippy does not recognize behind this `cfg`"
)]
fn draw(gpu: &mut dyn GpuBackend) {
    let clip = area(3.0, 2.0, 314.0, 315.0);
    let tile = |gpu: &mut dyn GpuBackend, kind, x, channels: usize| {
        let origin = point(DevicePixels(x), DevicePixels(5));
        let side = size(DevicePixels(12), DevicePixels(20));
        let pixels: Vec<u8> = (0..12 * 20)
            .flat_map(|at| {
                let value = (at * 7 % 256) as u8;
                // Premultiplied, as color glyphs are.
                [value, value / 2, 20.min(value), value][4 - channels..].to_vec()
            })
            .collect();
        gpu.upload_atlas_tile(kind, 0, origin, side, &pixels)
            .expect("upload");
        AtlasTile::new(
            AtlasTextureId { index: 0, kind },
            1,
            0,
            bounds(origin, side),
        )
    };
    let letter = tile(gpu, AtlasTextureKind::Monochrome, 16, 1);
    let emoji = tile(gpu, AtlasTextureKind::Polychrome, 40, 4);
    let photo: Vec<u8> = (0..24 * 24)
        .flat_map(|at: usize| [(at * 5) as u8, (at / 3) as u8, 90, 255 - (at / 4) as u8])
        .collect();
    let photo = gpu.create_texture(24, 24, &photo).expect("texture");

    gpu.begin_frame(size(DevicePixels(SIDE), DevicePixels(SIDE)), 1.0);
    let plain = QuadPrimitive {
        bounds: area(0.0, 0.0, 320.0, 320.0),
        clip,
        corner_radii: Corners::default(),
        border_widths: Edges::default(),
        background: rgb(0x1e2430).into(),
        border_color: rgb(0xd08040).into(),
        border_style: BorderStyle::Solid,
    };
    gpu.draw_quad(&plain);
    gpu.draw_shadow(&ShadowPrimitive {
        bounds: area(30.0, 30.0, 180.0, 120.0),
        clip,
        corner_radii: Corners::all(ScaledPixels(10.0)),
        color: faint(0x000000),
        blur_radius: ScaledPixels(9.0),
    });
    let corners = Corners {
        top_left: ScaledPixels(0.0),
        top_right: ScaledPixels(20.0),
        bottom_right: ScaledPixels(6.0),
        bottom_left: ScaledPixels(11.5),
    };
    let widths = Edges {
        top: ScaledPixels(1.0),
        right: ScaledPixels(4.0),
        bottom: ScaledPixels(0.0),
        left: ScaledPixels(2.5),
    };
    gpu.draw_quad(&QuadPrimitive {
        bounds: area(30.0, 30.0, 180.0, 120.0),
        corner_radii: corners,
        border_widths: widths,
        background: faint(0x304860).into(),
        ..plain.clone()
    });
    gpu.draw_quad(&QuadPrimitive {
        bounds: area(220.4, 30.7, 80.0, 60.0),
        corner_radii: Corners::all(ScaledPixels(8.0)),
        border_widths: Edges::all(ScaledPixels(2.0)),
        border_style: BorderStyle::Dashed,
        ..plain.clone()
    });
    let stops = (
        linear_color_stop(rgb(0xff2010), 0.1),
        linear_color_stop(rgb(0x1030ff), 0.8),
    );
    let gradient = linear_gradient(30.0, stops.0, stops.1);
    gpu.draw_quad(&QuadPrimitive {
        bounds: area(220.0, 100.0, 80.0, 30.0),
        background: gradient,
        ..plain.clone()
    });
    gpu.draw_quad(&QuadPrimitive {
        bounds: area(220.0, 135.0, 80.0, 30.0),
        background: gradient.color_space(crate::geometry::ColorSpace::Oklab),
        ..plain.clone()
    });
    gpu.draw_quad(&QuadPrimitive {
        bounds: area(220.0, 170.0, 80.0, 30.0),
        // Wider stripes are rounded when packed, which each renderer unpacks
        // slightly differently.
        background: pattern_slash(rgb(0x60ff90).into(), 1.0, 2.0),
        ..plain
    });
    for (tile, bounds) in [
        (letter, area(40.0, 40.0, 12.0, 20.0)),
        (letter, area(60.3, 40.6, 12.0, 20.0)),
        (letter, area(80.0, 40.0, 30.0, 44.0)),
        (emoji, area(120.0, 40.0, 12.0, 20.0)),
        (emoji, area(140.2, 40.0, 25.0, 35.0)),
    ] {
        gpu.draw_glyph(&GlyphPrimitive {
            bounds,
            clip,
            tile,
            color: faint(0xf0e0a0),
        });
    }
    for (bounds, source_uv, opacity) in [
        (area(40.0, 100.0, 24.0, 24.0), area(0.0, 0.0, 1.0, 1.0), 1.0),
        (area(70.0, 95.0, 50.0, 41.0), area(0.0, 0.0, 1.0, 1.0), 0.7),
        (area(130.5, 95.2, 30.0, 30.0), area(0.2, 0.1, 0.5, 0.6), 1.0),
    ] {
        gpu.draw_sprite(&SpritePrimitive {
            bounds,
            clip,
            texture: photo,
            source_uv: Bounds {
                origin: point(source_uv.origin.x.0, source_uv.origin.y.0),
                size: size(source_uv.size.width.0, source_uv.size.height.0),
            },
            opacity,
        });
    }
    let fan = [
        (250.0, 210.0),
        (300.3, 240.7),
        (270.0, 300.0),
        (215.5, 262.0),
    ];
    gpu.draw_path(&PathPrimitive {
        bounds: clip,
        clip,
        vertices: [fan[0], fan[1], fan[2], fan[2], fan[0], fan[3]]
            .map(|(x, y)| PathVertex {
                position: point(ScaledPixels(x), ScaledPixels(y)),
            })
            .to_vec(),
        color: faint(0x70d0ff),
    });
    for (y, wavy) in [(160.0, false), (166.0, true)] {
        gpu.draw_underline(&UnderlinePrimitive {
            bounds: area(30.0, y, 170.0, 6.0),
            clip,
            color: faint(0xff5050),
            thickness: ScaledPixels(2.0),
            wavy,
        });
    }

    let cell = |index: u32| GridCellInstance {
        glyph_rect: if index.is_multiple_of(3) {
            [0; 4]
        } else {
            [16, 5, 12, 20]
        },
        glyph_offset: [(index % 5) as i16 - 2, (index % 7) as i16 - 3],
        fg_rgba: [220, (index * 40) as u8, 120, 255],
        bg_rgba: [(index * 9) as u8, 40, 70, [0, 255, 130][index as usize % 3]],
        flags: (index % 3) << 8,
        ..Default::default()
    };
    let cells: Vec<_> = (0..60).map(cell).collect();
    let over = OverflowGlyph {
        row_slot: 2,
        col: 4,
        glyph_rect: [40, 5, 12, 20],
        glyph_offset: [1, -6],
        fg_rgba: [255; 4],
        flags: 1 << 10 | 2 << 8,
        reserved: 0,
    };
    let lines: Vec<_> = (0..8)
        .map(|kind| GridDecorationInstance {
            bounds: [20.0 + kind as f32 * 22.0, 292.0, 20.0, 9.0],
            color_rgba: [90, 230, 140, 200],
            kind,
        })
        .collect();
    gpu.draw_retained_grid_surface(
        area(20.3, 185.6, 160.0, 100.0),
        area(20.0, 180.0, 185.0, 130.0),
        size(ScaledPixels(12.7), ScaledPixels(21.4)),
        &[3, 1, 0, 2],
        &cells,
        &[over],
        &lines,
        &[],
    );
    gpu.end_frame();
}

#[test]
fn the_cpu_draws_what_wgpu_draws() {
    let mut software = SoftwareGpu::new(
        size(DevicePixels(SIDE), DevicePixels(SIDE)),
        1.0,
        None,
        None,
    );
    let mut wgpu = WgpuGpu::new_offscreen(SIDE as u32, SIDE as u32, 1.0).expect("a GPU");
    draw(&mut software);
    draw(&mut wgpu);
    let actual = software.readback_offscreen_bgra().expect("readback");
    let expected = wgpu.readback_offscreen_bgra().expect("readback");
    let far: Vec<_> = actual
        .chunks(4)
        .zip(expected.chunks(4))
        .enumerate()
        .filter(|(_, (a, b))| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > 3))
        .map(|(at, (a, b))| (at as i32 % SIDE, at as i32 / SIDE, a, b))
        .collect();
    // An edge that passes through the center of a pixel may round either way.
    assert!(
        far.len() < 20,
        "{} pixels differ, such as (x, y, CPU, wgpu) {:?}",
        far.len(),
        &far[..far.len().min(40)]
    );
}
