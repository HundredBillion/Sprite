//! What only this renderer does. `pixel_tests` checks what it draws.

use super::pixel_tests::*;
use super::*;
use crate::geometry::{Corners, rgb, size};
use crate::retained::{MutableTexture, RetainedGrid};

pub(super) use super::SoftwareGpu as Gpu;

pub(super) fn open(side: u32) -> Gpu {
    let side = DevicePixels(side as i32);
    Gpu::new(size(side, side), 1.0, None, None)
}

fn damage(canvas: &Canvas) -> Vec<[i32; 4]> {
    let list = canvas.0.damage().map(|area| {
        let (origin, size) = (area.origin, area.size);
        [origin.x.0, origin.y.0, size.width.0, size.height.0]
    });
    list.collect()
}

#[test]
fn a_frame_that_looks_the_same_draws_nothing() {
    let mut canvas = Canvas::new();
    let first = canvas.draw(|gpu| gpu.draw_quad(&quad(everywhere(), rgb(0x4080c0))));
    assert_eq!(damage(&canvas), [[0, 0, 64, 64]]);
    let second = canvas.draw(|gpu| gpu.draw_quad(&quad(everywhere(), rgb(0x4080c0))));
    assert_eq!(damage(&canvas), [[0; 4]; 0]);
    assert_eq!(canvas.0.last_frame().pixels, 0);
    assert_eq!(first, second);
    assert_eq!(canvas.0.completed_frame(), 2);
}

#[test]
fn a_changed_row_leaves_the_others_alone() {
    let mut canvas = Canvas::new();
    let mut grid = RetainedGrid::new(8, 8);
    for row in 0..8 {
        grid.set_row(row, row as u64 + 1, &[cell(BLUE); 8]);
    }
    canvas.draw(|gpu| draw_live_grid(gpu, &grid));
    grid.set_row(6, 100, &[cell(RED); 8]);
    let edited = canvas.draw(|gpu| draw_live_grid(gpu, &grid));
    assert_eq!(damage(&canvas), [[0, 32, 64, 32]]);
    assert_eq!(edited.at(4, 44), BLUE);
    assert_eq!(edited.at(4, 52), RED);
    assert_eq!(edited, Canvas::new().draw(|gpu| draw_live_grid(gpu, &grid)));
}

#[test]
fn a_changed_image_is_drawn_again() {
    let mut canvas = Canvas::new();
    let budget = VramBudget::default();
    let mut image =
        MutableTexture::create_rgba(&budget, 8, 8, &RED.repeat(64)).expect("mutable texture");
    let show = sprite(image.handle(), area(0.0, 0.0, 8.0, 8.0));
    canvas.draw(|gpu| gpu.draw_sprite(&show));
    assert_eq!(canvas.0.last_frame().texture_bytes, 256);
    image
        .update_region(4, 4, 2, 2, &GREEN.repeat(4))
        .expect("update");
    let pixels = canvas.draw(|gpu| gpu.draw_sprite(&show));
    assert_eq!(canvas.0.last_frame().texture_bytes, 16);
    assert_eq!(damage(&canvas), [[0, 0, 64, 32]]);
    assert_eq!(pixels.at(1, 1), RED);
    assert_eq!(pixels.at(4, 4), GREEN);
    drop(image);
    canvas.draw(|_| {});
    assert!(canvas.0.images.drain().next().is_none());
}

#[test]
fn a_glyph_that_replaces_another_in_the_atlas_is_drawn_again() {
    let mut canvas = Canvas::new();
    let letter = tile(&mut canvas.0, MONO, 0, 0, &[0]);
    let show = glyph(letter, area(0.0, 0.0, 8.0, 8.0), 0xffffff);
    assert_eq!(canvas.draw(|gpu| gpu.draw_glyph(&show)).at(4, 4), NONE);
    // A glyph in a free place changes nothing that is shown.
    tile(&mut canvas.0, MONO, 0, 8, &[255]);
    canvas.draw(|gpu| gpu.draw_glyph(&show));
    assert_eq!(canvas.0.last_frame().pixels, 0);
    tile(&mut canvas.0, MONO, 0, 0, &[255]);
    assert_eq!(canvas.draw(|gpu| gpu.draw_glyph(&show)).at(4, 4), WHITE);
}

#[test]
fn a_new_size_draws_everything_again() {
    let mut canvas = Canvas::new();
    let show = quad(area(0.0, 0.0, 200.0, 200.0), rgb(0xff0000));
    canvas.draw(|gpu| gpu.draw_quad(&show));
    let viewport = size(DevicePixels(100), DevicePixels(40));
    canvas.0.begin_frame(viewport, 1.0);
    canvas.0.draw_quad(&show);
    canvas.0.end_frame();
    assert_eq!(canvas.0.size(), viewport);
    assert_eq!(damage(&canvas), [[0, 0, 100, 40]]);
}

/// Draws one of everything, shifted by `shift` pixels.
fn draw_a_bit_of_everything(gpu: &mut Gpu, letter: crate::gpu::AtlasTile, shift: f32) {
    let place = |x, y, width, height| area(x + shift, y, width, height);
    let clip = area(0.0, 0.0, 1000.0, 1000.0);
    gpu.draw_quad(&QuadPrimitive {
        clip,
        ..quad(clip, rgb(0x202830))
    });
    gpu.draw_shadow(&ShadowPrimitive {
        bounds: place(100.0, 100.0, 500.0, 400.0),
        clip,
        corner_radii: Corners::all(ScaledPixels(12.0)),
        color: rgb(0x000000).into(),
        blur_radius: ScaledPixels(16.0),
    });
    gpu.draw_quad(&QuadPrimitive {
        clip,
        corner_radii: Corners::all(ScaledPixels(12.0)),
        border_widths: crate::geometry::Edges::all(ScaledPixels(2.0)),
        border_color: rgb(0x8090a0).into(),
        ..quad(place(100.0, 100.0, 500.0, 400.0), rgb(0x304050))
    });
    gpu.draw_glyph(&GlyphPrimitive {
        clip,
        ..glyph(letter, place(130.5, 130.0, 24.0, 24.0), 0xffffff)
    });
    gpu.draw_path(&PathPrimitive {
        bounds: clip,
        clip,
        vertices: [(200.0, 200.0), (420.0, 260.0), (260.0, 480.0)]
            .map(|(x, y)| crate::gpu::PathVertex {
                position: crate::geometry::point(ScaledPixels(x + shift), ScaledPixels(y)),
            })
            .to_vec(),
        color: rgb(0x40c080).into(),
    });
    gpu.draw_underline(&UnderlinePrimitive {
        bounds: place(130.0, 300.0, 300.0, 12.0),
        clip,
        color: rgb(0xff4040).into(),
        thickness: ScaledPixels(3.0),
        wavy: true,
    });
}

#[test]
fn drawing_in_parts_or_on_threads_gives_the_same_image() {
    let mut images = Vec::new();
    for (threads, frames) in [(1, vec![0.0]), (4, vec![0.0]), (4, vec![9.0, 3.5, 0.0])] {
        let mut gpu = open(1000);
        gpu.threads = threads;
        let letter = tile(&mut gpu, MONO, 0, 0, &[200]);
        for shift in frames {
            gpu.begin_frame(gpu.size(), 1.0);
            draw_a_bit_of_everything(&mut gpu, letter, shift);
            gpu.end_frame();
        }
        images.push(gpu.pixels().to_vec());
    }
    assert!(images[0] == images[1], "threads change the image");
    assert!(images[0] == images[2], "earlier frames show through");
}
