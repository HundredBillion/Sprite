//! The pictures that draw calls refer to: glyph atlases and textures.

use rustc_hash::FxHashMap;

use super::damage::PixelRect;
use crate::gpu::atlas::ATLAS_BYTE_CAP;
use crate::gpu::{AtlasTextureKind, GpuError, MAX_TEXTURE_DIMENSION};
use crate::id::TextureId;
use crate::retained::{
    TextureDirtyRect, is_mutable_texture_live, snapshot_mutable_texture_if_stale,
};

/// Copies tightly packed rows of `bytes` into `target`.
fn copy_rows(target: &mut [u8], stride: usize, start: usize, bytes: &[u8], row: usize) {
    for (line, source) in bytes.chunks_exact(row).enumerate() {
        target[start + line * stride..][..row].copy_from_slice(source);
    }
}

pub(super) struct Atlases {
    /// The width and height of a page.
    side: u32,
    mono: Vec<Page>,
    color: Vec<Page>,
}

struct Page {
    pixels: Vec<u8>,
    /// The areas uploaded so far, none of which overlap.
    written: Vec<PixelRect>,
    /// Changes when a glyph replaces another, because then something that is
    /// drawn from the same place looks different.
    revision: u64,
}

const fn channels(kind: AtlasTextureKind) -> usize {
    match kind {
        AtlasTextureKind::Monochrome => 1,
        AtlasTextureKind::Polychrome => 4,
    }
}

impl Atlases {
    pub fn new(side: u32) -> Self {
        Self {
            side: side.clamp(16, MAX_TEXTURE_DIMENSION),
            mono: Vec::new(),
            color: Vec::new(),
        }
    }

    pub const fn side(&self) -> usize {
        self.side as usize
    }

    const fn pages(&self, kind: AtlasTextureKind) -> &Vec<Page> {
        match kind {
            AtlasTextureKind::Monochrome => &self.mono,
            AtlasTextureKind::Polychrome => &self.color,
        }
    }

    /// Returns a page's pixels: one byte each, or four for color.
    pub fn page(&self, kind: AtlasTextureKind, page: usize) -> Option<&[u8]> {
        Some(&self.pages(kind).get(page)?.pixels)
    }

    pub fn revision(&self, kind: AtlasTextureKind, page: usize) -> Option<u64> {
        Some(self.pages(kind).get(page)?.revision)
    }

    pub fn upload(
        &mut self,
        kind: AtlasTextureKind,
        page: usize,
        area: TextureDirtyRect,
        pixels: &[u8],
    ) -> Result<(), GpuError> {
        let (max, channels) = (self.side, channels(kind));
        let (width, height) = (area.width, area.height);
        if width == 0 || height == 0 || width > max || height > max {
            return Err(GpuError::InvalidDimensions { width, height, max });
        }
        check_pixels(width as usize * height as usize * channels, pixels)?;
        let page_bytes = self.side() * self.side() * channels;
        if area.x > max - width || area.y > max - height || page >= ATLAS_BYTE_CAP / page_bytes {
            return Err(GpuError::OutOfBoundsRegion);
        }
        let pages = match kind {
            AtlasTextureKind::Monochrome => &mut self.mono,
            AtlasTextureKind::Polychrome => &mut self.color,
        };
        while pages.len() <= page {
            pages.push(Page {
                pixels: vec![0; page_bytes],
                written: Vec::new(),
                revision: 0,
            });
        }
        let page = &mut pages[page];
        let written = PixelRect {
            left: area.x as i32,
            top: area.y as i32,
            right: (area.x + width) as i32,
            bottom: (area.y + height) as i32,
        };
        let before = page.written.len();
        page.written
            .retain(|other| other.intersect(written).is_empty());
        if page.written.len() < before {
            page.revision += 1;
        }
        page.written.push(written);
        let stride = max as usize * channels;
        let start = area.y as usize * stride + area.x as usize * channels;
        copy_rows(
            &mut page.pixels,
            stride,
            start,
            pixels,
            width as usize * channels,
        );
        Ok(())
    }
}

pub(super) struct Image {
    pub width: u32,
    pub height: u32,
    /// Straight sRGB, four bytes each.
    pub pixels: Vec<u8>,
    /// Different for any two pictures and any two states of one.
    pub revision: u64,
    /// Bytes reserved for a texture made by `create_texture`, or `None` for a
    /// copy of a [`MutableTexture`](crate::retained::MutableTexture).
    pub reserved: Option<usize>,
    /// The state of the `MutableTexture` that was copied.
    generation: u64,
}

#[derive(Default)]
pub(super) struct Images {
    images: FxHashMap<TextureId, Image>,
    last_revision: u64,
}

impl Images {
    pub fn get(&self, id: TextureId) -> Option<&Image> {
        self.images.get(&id)
    }

    pub fn insert(&mut self, id: TextureId, width: u32, height: u32, pixels: &[u8]) {
        self.last_revision += 1;
        let image = Image {
            width,
            height,
            pixels: pixels.to_vec(),
            revision: self.last_revision,
            reserved: Some(pixels.len()),
            generation: 0,
        };
        self.images.insert(id, image);
    }

    pub fn update(
        &mut self,
        id: TextureId,
        area: TextureDirtyRect,
        pixels: &[u8],
    ) -> Result<(), GpuError> {
        let image = match self.images.get_mut(&id) {
            Some(image) if image.reserved.is_some() => image,
            Some(_) | None => return Err(GpuError::InvalidTexture(id)),
        };
        if !fits(area, image.width, image.height) {
            return Err(GpuError::OutOfBoundsRegion);
        }
        let row = area.width as usize * 4;
        check_pixels(row * area.height as usize, pixels)?;
        if !pixels.is_empty() {
            let stride = image.width as usize * 4;
            let start = area.y as usize * stride + area.x as usize * 4;
            copy_rows(&mut image.pixels, stride, start, pixels, row);
            self.last_revision += 1;
            image.revision = self.last_revision;
        }
        Ok(())
    }

    pub fn remove(&mut self, id: TextureId) -> Option<Image> {
        self.images.remove(&id)
    }

    /// Removes copies of `MutableTexture`s that no longer exist.
    pub fn remove_dead(&mut self) {
        self.images
            .retain(|id, image| image.reserved.is_some() || is_mutable_texture_live(*id));
    }

    pub fn drain(&mut self) -> impl Iterator<Item = (TextureId, Image)> + '_ {
        self.images.drain()
    }

    /// Copies what changed in a [`MutableTexture`](crate::retained::MutableTexture)
    /// and returns how many bytes that was.
    pub fn sync(&mut self, id: TextureId) -> usize {
        let known = self.images.get(&id);
        if known.is_some_and(|image| image.reserved.is_some()) {
            return 0;
        }
        let generation = known.map_or(0, |image| image.generation);
        let Some(changed) = snapshot_mutable_texture_if_stale(id, generation) else {
            return 0;
        };
        let (width, height) = (changed.width, changed.height);
        let stride = width as usize * 4;
        if width == 0 || height == 0 || changed.pixels.len() != stride * height as usize {
            return 0;
        }
        self.last_revision += 1;
        let revision = self.last_revision;
        if let Some(areas) = changed.dirty_rects
            && let Some(image) = self.images.get_mut(&id)
            && (image.width, image.height) == (width, height)
        {
            image.generation = changed.generation;
            image.revision = revision;
            let mut bytes = 0;
            for area in areas {
                if !fits(area, width, height) {
                    continue;
                }
                let row = area.width as usize * 4;
                for y in area.y..area.y + area.height {
                    let start = y as usize * stride + area.x as usize * 4;
                    let line = start..start + row;
                    image.pixels[line.clone()].copy_from_slice(&changed.pixels[line]);
                }
                bytes += row * area.height as usize;
            }
            return bytes;
        }
        let image = Image {
            width,
            height,
            pixels: changed.pixels.to_vec(),
            revision,
            reserved: None,
            generation: changed.generation,
        };
        self.images.insert(id, image);
        changed.pixels.len()
    }
}

fn fits(area: TextureDirtyRect, width: u32, height: u32) -> bool {
    let inside = |start: u32, length: u32, limit: u32| {
        start.checked_add(length).is_some_and(|end| end <= limit)
    };
    inside(area.x, area.width, width) && inside(area.y, area.height, height)
}

pub(super) const fn check_pixels(expected: usize, pixels: &[u8]) -> Result<(), GpuError> {
    if pixels.len() == expected {
        Ok(())
    } else {
        Err(GpuError::PixelBufferMismatch {
            expected,
            actual: pixels.len(),
        })
    }
}
