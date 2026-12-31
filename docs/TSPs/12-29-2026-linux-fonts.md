# Linux Fonts Technical Spec

> **For agentic workers:** REQUIRED SUB-SKILL: Use dmi-superpowers:subagent-driven-development (recommended) or dmi-superpowers:executing-plans to implement this TSP task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give `sprite-ui` a Linux font backend that finds fonts, shapes text and draws glyphs the way macOS's does.

**Architecture:** `CosmicTextBackend` implements the existing `TextBackend` trait with `cosmic-text`, adapted from the GPUI code in v0.9.1. One new trait method reports the system's monospace family, which `sprite-app` prefers over its own list. Linux keeps `HeadlessPlatform`, so nothing visible changes until the window step.

**Tech Stack:** Rust 1.98.1, `cosmic-text` 0.19.0 (with `swash`, `skrifa` and `fontdb`), Fontconfig's `fc-match`.

PRD: [Run Sprite on Linux with `sprite-ui`](../PRDs/12-29-2026-linux-desktop-backend.md), step 1. Decision: [ADR 0041](../adr/0041-give-linux-its-own-sprite-ui-backend.md).

## Global Constraints

- Return glyph bounds, bearings and advances in the convention `CoreTextBackend` uses.
- Emit emoji as premultiplied RGBA. `swash` returns straight alpha.
- Try the color emoji font before DejaVu Sans and FreeSans, which carry black and white emoji.
- Support `add_fonts`, so `reference_fonts::install` works.
- Font choice, first match wins: configured family; `fc-match` monospace if its `i` and `W` are equally wide; `MONOSPACE_PREFERENCES`; bundled Adwaita Sans with a visible warning.
- Files with adapted code stay Apache-2.0, name Zed Industries and say they were changed.
- New dependencies have permissive licenses, exact version pins and an entry in `DEPENDENCIES.md`.
- macOS behavior does not change.
- Put the pinned toolchain first: `export PATH=$HOME/.rustup/toolchains/1.98.1-x86_64-unknown-linux-gnu/bin:$PATH`, and check that `rustc -V` prints 1.98.1. Plain `cargo`, and `rustup run 1.98.1 cargo`, are Arch's newer Rust on this laptop.
- Work on a new branch, `feat/192-linux-fonts`, from `docs/192-linux-backend-prd`. Push nothing unless the owner asks.

## File Structure

| File | Responsibility |
| --- | --- |
| `crates/sprite-ui/src/platform/linux/mod.rs` | The Linux platform module; only fonts for now |
| `crates/sprite-ui/src/platform/linux/text.rs` | `CosmicTextBackend` and its tests |
| `crates/sprite-ui/src/platform/mod.rs` | The new trait method, and Linux's fallback fonts |
| `crates/sprite-app/src/terminal_view/theme.rs` | Which family the terminal uses |
| `Cargo.toml`, `crates/sprite-ui/Cargo.toml`, `Cargo.lock` | The dependency and the package license |
| `DEPENDENCIES.md`, `THIRD-PARTY-NOTICES.md` | Dependency and license records |
| `.github/workflows/ci.yml`, `packaging/PKGBUILD` | Fonts for the tests; Fontconfig for the package |

---

### Task 1: The font backend

**Files:**
- Create: `crates/sprite-ui/src/platform/linux/mod.rs`, `crates/sprite-ui/src/platform/linux/text.rs`
- Modify: `Cargo.toml`, `crates/sprite-ui/Cargo.toml`, `crates/sprite-ui/src/platform/mod.rs`
- Test: `crates/sprite-ui/src/platform/linux/text.rs`

**Interfaces:**
- Consumes: `TextBackend`, `Font`, `FontRun`, `LineLayout` and `RenderGlyphParams` from `crate::platform`; `HandleTable` from `crate::id`.
- Produces: `sprite_ui::platform::linux::CosmicTextBackend` with `new() -> Self`; `TextBackend::system_monospace_family(&self) -> Option<String>`, `None` by default; `TextSystem::system_monospace_family(&self) -> Option<String>`.

- [x] **Step 1: Create the branch**

```sh
cd /home/hundredbillion/Projects/Sprite
git worktree add -b feat/192-linux-fonts .worktrees/linux-fonts docs/192-linux-backend-prd
cd .worktrees/linux-fonts
git submodule update --init
```

- [x] **Step 2: Add the dependency, the module and the trait method**

`system_monospace_family` has a default, so macOS and the test backends need no change. Linux's fallback list names only `.SystemUIFont`, because `all_font_names` reports every name in that list as installed: with `Menlo` there, Sprite would choose a font that Linux does not have.

```diff
diff --git c/Cargo.toml w/Cargo.toml
index 796975d..e610e10 100644
--- c/Cargo.toml
+++ w/Cargo.toml
@@ -22,6 +22,8 @@ wildcard_enum_match_arm = "deny"
 significant_drop_tightening = "deny"
 
 [workspace.dependencies]
+unicode-script = "=0.5.8"
+cosmic-text = { version = "=0.19.0", default-features = false, features = ["std", "swash", "fontconfig"] }
 serde = { version = "=1.0.229", features = ["derive"] }
 async-channel = "=2.5.0"
 # From upstream libghostty-rs at an exact commit until a crates.io release is
diff --git c/crates/sprite-ui/Cargo.toml w/crates/sprite-ui/Cargo.toml
index fc88dff..697c4af 100644
--- c/crates/sprite-ui/Cargo.toml
+++ w/crates/sprite-ui/Cargo.toml
@@ -38,6 +38,10 @@ objc2-foundation = { workspace = true }
 objc2-metal = { workspace = true }
 objc2-quartz-core = { workspace = true }
 
+[target.'cfg(target_os = "linux")'.dependencies]
+cosmic-text = { workspace = true }
+unicode-script = { workspace = true }
+
 [dev-dependencies]
 proptest = { workspace = true }
 toml = { workspace = true }
diff --git c/crates/sprite-ui/src/platform/mod.rs w/crates/sprite-ui/src/platform/mod.rs
index 239c950..530a11c 100644
--- c/crates/sprite-ui/src/platform/mod.rs
+++ w/crates/sprite-ui/src/platform/mod.rs
@@ -25,6 +25,8 @@ use crate::geometry::{
 use crate::id::{EntityId, FontId, SlotAllocator, WindowId};
 use crate::input::{Capslock, DispatchEventResult, Modifiers, PlatformInput, PlatformInputHandler};
 
+#[cfg(target_os = "linux")]
+pub mod linux;
 #[cfg(target_os = "macos")]
 pub mod macos;
 
@@ -1330,6 +1332,11 @@ pub trait TextBackend: Send + Sync + 'static {
     /// Lists all available font family names.
     fn all_font_names(&self) -> Vec<String>;
 
+    /// The family the system uses for `monospace`, if it says and is right.
+    fn system_monospace_family(&self) -> Option<String> {
+        None
+    }
+
     /// Resolves a [`Font`] descriptor into a generational [`FontId`].
     fn resolve_font(&self, descriptor: &Font) -> Result<FontId>;
 
@@ -1399,12 +1406,18 @@ impl TextSystem {
             font_ids_by_font: RwLock::default(),
             font_metrics: RwLock::default(),
             wrapper_pool: Mutex::default(),
-            fallback_font_stack: vec![
-                font("Menlo"),
-                font("Helvetica"),
-                font("Arial"),
-                font(".SystemUIFont"),
-            ],
+            // Names listed here are also reported as installed, so Linux names
+            // only the one its backend always resolves.
+            fallback_font_stack: if cfg!(target_os = "linux") {
+                vec![font(".SystemUIFont")]
+            } else {
+                vec![
+                    font("Menlo"),
+                    font("Helvetica"),
+                    font("Arial"),
+                    font(".SystemUIFont"),
+                ]
+            },
         }
     }
 
@@ -1425,6 +1438,11 @@ impl TextSystem {
         names
     }
 
+    /// The family the system uses for `monospace`, if it says and is right.
+    pub fn system_monospace_family(&self) -> Option<String> {
+        self.backend.system_monospace_family()
+    }
+
     /// Registers font file data with the backend.
     pub fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
         self.backend.add_fonts(fonts)?;
```

`crates/sprite-ui/src/platform/linux/mod.rs`:

```rust
//! Native Linux platform backend.

mod text;

pub use text::CosmicTextBackend;
```

- [x] **Step 3: Write the tests**

Create `crates/sprite-ui/src/platform/linux/text.rs` with the tests. They use the bundled Adwaita Sans where possible. Emoji, icon and monospace tests need system fonts; a missing font fails the test and does not skip it.

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{FontFallbacks, FontFeatures, font};

    const REGULAR: &[u8] =
        include_bytes!("../../../../sprite-app/assets/fonts/AdwaitaSans-Regular.ttf");
    const BOLD: &[u8] = include_bytes!("../../../../sprite-app/assets/fonts/AdwaitaSans-Bold.ttf");

    fn backend() -> CosmicTextBackend {
        let backend = CosmicTextBackend::new();
        backend
            .add_fonts(vec![Cow::Borrowed(REGULAR), Cow::Borrowed(BOLD)])
            .unwrap();
        backend
    }

    fn params(font_id: FontId, glyph_id: GlyphId, is_emoji: bool) -> RenderGlyphParams {
        RenderGlyphParams {
            font_id,
            glyph_id,
            font_size: px(16.0),
            subpixel_variant: point(0, 0),
            scale_factor: 2.0,
            is_emoji,
        }
    }

    fn line(backend: &CosmicTextBackend, font_id: FontId, text: &str) -> LineLayout {
        let runs = [FontRun {
            len: text.len(),
            font_id,
        }];
        backend.layout_line(text, px(16.0), &runs)
    }

    #[test]
    fn bad_font_data_is_an_error() {
        for bytes in [vec![], vec![0xDE, 0xAD, 0xBE, 0xEF]] {
            let error = backend().add_fonts(vec![Cow::Owned(bytes)]).unwrap_err();
            assert!(matches!(error, PlatformError::FontLoadFailed(_)));
        }
    }

    #[test]
    fn names_are_sorted_and_unique() {
        let names = backend().all_font_names();
        assert!(names.iter().any(|name| name == "Adwaita Sans"));
        assert!(names.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn a_missing_family_is_an_error_unless_a_fallback_exists() {
        let backend = backend();
        let mut missing = font("No Such Family 42");
        let error = backend.resolve_font(&missing).unwrap_err();
        assert!(matches!(error, PlatformError::FontNotFound(_)));
        missing.fallbacks = Some(FontFallbacks::from_fonts(vec!["Adwaita Sans".to_owned()]));
        assert!(backend.resolve_font(&missing).unwrap().is_valid());
        assert!(backend.resolve_font(&font(SYSTEM_UI)).unwrap().is_valid());
    }

    #[test]
    fn bold_is_a_different_wider_face() {
        let backend = backend();
        let regular = backend.resolve_font(&font("Adwaita Sans")).unwrap();
        let bold = backend.resolve_font(&font("Adwaita Sans").bold()).unwrap();
        assert_ne!(regular, bold);
        assert!(line(&backend, bold, "Sprite").width > line(&backend, regular, "Sprite").width);
    }

    #[test]
    fn metrics_and_bounds_are_in_design_units_with_y_up() {
        let backend = backend();
        let id = backend.resolve_font(&font("Adwaita Sans")).unwrap();
        let metrics = backend.font_metrics(id);
        assert!(metrics.ascent > 0.0 && metrics.descent > 0.0);
        assert!(metrics.cap_height > metrics.x_height);
        let h = backend.glyph_for_char(id, 'H').unwrap();
        let g = backend.glyph_for_char(id, 'g').unwrap();
        let tall = backend.typographic_bounds(id, h).unwrap();
        assert_eq!(tall.origin.y, 0.0);
        assert!((tall.size.height - metrics.cap_height).abs() < 2.0);
        assert!(backend.typographic_bounds(id, g).unwrap().origin.y < 0.0);
        assert!(backend.advance(id, h).unwrap().width > tall.size.width);
        assert_eq!(backend.glyph_for_char(id, '\u{10FFFE}'), None);
    }

    #[test]
    fn raster_bounds_are_top_down_from_the_baseline_and_hold_ink() {
        let backend = backend();
        let id = backend.resolve_font(&font("Adwaita Sans")).unwrap();
        let glyph = |ch| params(id, backend.glyph_for_char(id, ch).unwrap(), false);
        let tall = backend.glyph_raster_bounds(&glyph('H')).unwrap();
        assert!(tall.origin.y.0 < 0);
        assert_eq!(tall.origin.y.0 + tall.size.height.0, 0);
        let hanging = backend.glyph_raster_bounds(&glyph('g')).unwrap();
        assert!(hanging.origin.y.0 + hanging.size.height.0 > 0);
        let (size, pixels) = backend.rasterize_glyph(&glyph('H'), tall).unwrap();
        assert_eq!(size, tall.size);
        assert_eq!(pixels.len(), (size.width.0 * size.height.0) as usize);
        assert!(pixels.iter().any(|&coverage| coverage > 200));
        let space = backend.glyph_raster_bounds(&glyph(' ')).unwrap();
        assert_eq!(space, Bounds::default());
    }

    #[test]
    fn emoji_fall_back_to_a_color_font_with_premultiplied_rgba() {
        let backend = backend();
        let id = backend.resolve_font(&font("Adwaita Sans")).unwrap();
        let layout = line(&backend, id, "a😀b");
        let emoji = &layout.runs[1];
        assert!(emoji.glyphs[0].is_emoji);
        assert_eq!(emoji.glyphs[0].index, 1);
        assert_eq!(layout.runs[2].glyphs[0].index, 5);
        assert_eq!(layout.runs[0].font_id, layout.runs[2].font_id);
        let params = params(emoji.font_id, emoji.glyphs[0].id, true);
        let bounds = backend.glyph_raster_bounds(&params).unwrap();
        let (size, pixels) = backend.rasterize_glyph(&params, bounds).unwrap();
        assert_eq!(pixels.len(), (size.width.0 * size.height.0 * 4) as usize);
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[..3].iter().all(|&c| c <= p[3]))
        );
        // The face is yellow: red well above blue catches swapped channels.
        let sum = |i: usize| {
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| u32::from(p[i]))
                .sum::<u32>()
        };
        assert!(sum(0) > sum(2) * 2);
    }

    #[test]
    fn a_nerd_font_icon_has_a_glyph_and_ink() {
        let backend = backend();
        let id = backend.resolve_font(&font("Adwaita Sans")).unwrap();
        let layout = line(&backend, id, "\u{f07b}");
        let icon = layout.runs[0].glyphs[0];
        assert_ne!(icon.id, GlyphId(0), "install a Nerd Font to run this test");
        let bounds = backend
            .glyph_raster_bounds(&params(layout.runs[0].font_id, icon.id, false))
            .unwrap();
        assert!(bounds.size.width.0 > 0 && bounds.size.height.0 > 0);
    }

    #[test]
    fn layout_survives_every_kind_of_text() {
        let backend = backend();
        let id = backend.resolve_font(&font("Adwaita Sans")).unwrap();
        assert_eq!(line(&backend, id, "").width, px(0.0));
        for text in [
            "iiWWW",
            "e\u{0301}",
            "שלום עולם",
            "👩🏽\u{200D}💻",
            "日本語🦀",
        ] {
            let layout = line(&backend, id, text);
            assert_eq!(layout.len, text.len());
            assert!(layout.width.0 > 0.0 && layout.ascent.0 > 0.0, "{text}");
        }
        // A run that ends inside a character is cut back to its start.
        let runs = [3, usize::MAX].map(|len| FontRun { len, font_id: id });
        let layout = backend.layout_line("a🦀b", px(16.0), &runs);
        assert_eq!(
            layout
                .runs
                .iter()
                .map(|run| run.glyphs.len())
                .sum::<usize>(),
            3
        );
    }

    #[test]
    fn ligatures_can_be_turned_off() {
        let backend = backend();
        let on = backend.resolve_font(&font("Adwaita Sans")).unwrap();
        let mut plain = font("Adwaita Sans");
        plain.features = FontFeatures::disable_ligatures();
        let off = backend.resolve_font(&plain).unwrap();
        assert_ne!(on, off);
        let ids = |id| {
            let layout = line(&backend, id, "->");
            layout.runs[0]
                .glyphs
                .iter()
                .map(|g| g.id)
                .collect::<Vec<_>>()
        };
        let plain_ids = ['-', '>'].map(|ch| backend.glyph_for_char(off, ch).unwrap());
        assert_eq!(ids(off), plain_ids);
        assert_ne!(ids(on), plain_ids);
    }

    #[test]
    fn the_system_monospace_family_has_equal_widths() {
        let backend = backend();
        let family = backend
            .system_monospace_family()
            .expect("Fontconfig names a monospaced font");
        assert_eq!(fontconfig_family("monospace"), Some(family.clone()));
        let id = backend.resolve_font(&font(family)).unwrap();
        assert_eq!(
            line(&backend, id, "iiii").width,
            line(&backend, id, "WWWW").width
        );
    }
}
```

- [x] **Step 4: Run them and see them fail**

Run: `cargo test -p sprite-ui --lib linux::`

Expected: FAIL to compile, `CosmicTextBackend` not found.

- [x] **Step 5: Write the backend**

Put this above the tests:

```rust
// SPDX-License-Identifier: Apache-2.0
// Copyright Zed Industries, Inc.
// Adapted for Sprite from GPUI 0.2.2, `src/platform/linux/text_system.rs`:
// https://github.com/zed-industries/zed. Changed to implement `TextBackend`, to
// use cosmic-text 0.19, and to ask Fontconfig for the default families.

//! `cosmic-text` implementation of [`TextBackend`].

use std::borrow::Cow;
use std::process::Command;
use std::sync::Arc;

use cosmic_text::fontdb::{Family, ID, Query, Stretch, Style, Weight};
use cosmic_text::skrifa::instance::{LocationRef, Size as FontUnits};
use cosmic_text::skrifa::{self, MetadataProvider as _};
use cosmic_text::{
    Attrs, AttrsList, CacheKey, CacheKeyFlags, Ellipsize, Fallback, FeatureTag, FontSystem,
    Hinting, PlatformFallback, ShapeBuffer, ShapeLine, Shaping, SwashCache, SwashContent,
    SwashImage, Wrap,
};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use unicode_script::Script;

use crate::geometry::{Bounds, DevicePixels, Pixels, Size, point, px, size};
use crate::id::{FontId, HandleTable};
use crate::platform::{
    Font, FontMetrics, FontRun, FontStyle, GlyphId, LineLayout, PlatformError, RenderGlyphParams,
    Result, ShapedGlyph, ShapedRun, TextBackend,
};

const SUBPIXEL_VARIANTS: f32 = 4.0;
/// The name `sprite-ui` uses for the desktop's interface font.
const SYSTEM_UI: &str = ".SystemUIFont";

/// `cosmic-text`'s fallback fonts, with color emoji ahead of the fonts that
/// carry their own black and white emoji, such as DejaVu Sans.
struct ColorEmojiFirst;

impl Fallback for ColorEmojiFirst {
    fn common_fallback(&self) -> &[&'static str] {
        &[
            "Noto Sans",
            "Noto Sans Mono",
            "Noto Sans Symbols",
            "Noto Sans Symbols2",
            "Noto Color Emoji",
            "DejaVu Sans",
            "DejaVu Sans Mono",
            "FreeSans",
            "FreeMono",
        ]
    }

    fn forbidden_fallback(&self) -> &[&'static str] {
        PlatformFallback.forbidden_fallback()
    }

    fn script_fallback(&self, script: Script, locale: &str) -> &[&'static str] {
        PlatformFallback.script_fallback(script, locale)
    }
}

struct LoadedFont {
    font: Arc<cosmic_text::Font>,
    /// Which face of the file this is, for font collections.
    index: u32,
    family: String,
    style: Style,
    stretch: Stretch,
    weight: Weight,
    features: cosmic_text::FontFeatures,
    metrics: FontMetrics,
    is_emoji: bool,
}

struct State {
    system: FontSystem,
    swash: SwashCache,
    scratch: ShapeBuffer,
    fonts: HandleTable<FontId, LoadedFont>,
    selections: FxHashMap<Font, FontId>,
    /// Faces `cosmic-text` chose itself, for characters a run's font lacks.
    fallbacks: FxHashMap<(ID, Weight), FontId>,
    /// The last glyph drawn: its bounds are asked for just before its pixels.
    last_image: Option<(RenderGlyphParams, SwashImage)>,
}

/// Linux text shaping and rasterization backend.
pub struct CosmicTextBackend {
    state: Mutex<State>,
}

impl Default for CosmicTextBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CosmicTextBackend {
    /// Creates a backend that knows every font installed on the system.
    pub fn new() -> Self {
        let (locale, fonts) = FontSystem::new().into_locale_and_db();
        Self {
            state: Mutex::new(State {
                system: FontSystem::new_with_locale_and_db_and_fallback(
                    locale,
                    fonts,
                    ColorEmojiFirst,
                ),
                swash: SwashCache::new(),
                scratch: ShapeBuffer::default(),
                fonts: HandleTable::default(),
                selections: FxHashMap::default(),
                fallbacks: FxHashMap::default(),
                last_image: None,
            }),
        }
    }
}

/// Asks Fontconfig which family a generic name means. `fontdb` reads the same
/// settings but not their order of preference, so it answers differently.
fn fontconfig_family(generic: &str) -> Option<String> {
    let output = Command::new("fc-match")
        .args(["-f", "%{family[0]}", generic])
        .output()
        .ok()?;
    let family = String::from_utf8(output.stdout).ok()?;
    (output.status.success() && !family.is_empty()).then_some(family)
}

impl State {
    fn load(
        &mut self,
        id: ID,
        weight: Weight,
        features: cosmic_text::FontFeatures,
    ) -> Option<LoadedFont> {
        let font = self.system.get_font(id, weight)?;
        let face = self.system.db().face(id)?;
        let family = face.families.first()?.0.clone();
        let is_emoji = family.contains("Emoji")
            && [*b"CBDT", *b"COLR", *b"sbix"]
                .iter()
                .any(|tag| font.as_swash().table(u32::from_be_bytes(*tag)).is_some());
        Some(LoadedFont {
            metrics: metrics(&font),
            font,
            index: face.index,
            family,
            style: face.style,
            stretch: face.stretch,
            weight,
            features,
            is_emoji,
        })
    }

    fn select(&mut self, family: &str, descriptor: &Font) -> Option<LoadedFont> {
        let named = if family == SYSTEM_UI {
            fontconfig_family("sans-serif")?
        } else {
            family.to_owned()
        };
        let id = self.system.db().query(&Query {
            families: &[Family::Name(&named)],
            weight: Weight(descriptor.weight.0 as u16),
            stretch: Stretch::Normal,
            style: match descriptor.style {
                FontStyle::Normal => Style::Normal,
                FontStyle::Italic => Style::Italic,
                FontStyle::Oblique => Style::Oblique,
            },
        })?;
        let mut features = cosmic_text::FontFeatures::new();
        for (tag, value) in descriptor.features.tag_value_list() {
            if let Ok(tag) = <&[u8; 4]>::try_from(tag.as_bytes()) {
                features.set(FeatureTag::new(tag), *value);
            }
        }
        let weight = self.system.db().face(id)?.weight;
        self.load(id, weight, features)
    }

    /// The handle for a face `cosmic-text` drew part of a line with.
    fn fallback(&mut self, id: ID, weight: Weight) -> FontId {
        if let Some(&known) = self.fallbacks.get(&(id, weight)) {
            return known;
        }
        let font_id = self
            .load(id, weight, cosmic_text::FontFeatures::new())
            .and_then(|loaded| self.fonts.try_insert(loaded).ok())
            .unwrap_or(FontId::INVALID);
        self.fallbacks.insert((id, weight), font_id);
        font_id
    }

    fn image(&mut self, params: &RenderGlyphParams) -> Result<&SwashImage> {
        if self.last_image.as_ref().is_none_or(|(p, _)| p != params) {
            let loaded = self
                .fonts
                .get(params.font_id)
                .ok_or(PlatformError::InvalidHandle)?;
            let glyph =
                u16::try_from(params.glyph_id.0).map_err(|_| PlatformError::GlyphNotFound)?;
            let scale = if params.scale_factor.is_finite() && params.scale_factor > 0.0 {
                params.scale_factor
            } else {
                1.0
            };
            let (key, _, _) = CacheKey::new(
                loaded.font.id(),
                glyph,
                params.font_size.0 * scale,
                (
                    f32::from(params.subpixel_variant.x) / SUBPIXEL_VARIANTS,
                    0.0,
                ),
                loaded.weight,
                CacheKeyFlags::empty(),
            );
            // A glyph with no picture, such as a space, is an empty image.
            let image = self
                .swash
                .get_image_uncached(&mut self.system, key)
                .unwrap_or_default();
            self.last_image = Some((*params, image));
        }
        self.last_image
            .as_ref()
            .map(|(_, image)| image)
            .ok_or(PlatformError::GlyphNotFound)
    }
}

fn metrics(font: &cosmic_text::Font) -> FontMetrics {
    let metrics = font.metrics();
    let defaults = FontMetrics::default();
    let scale = f32::from(metrics.units_per_em) / defaults.units_per_em as f32;
    let (underline_position, underline_thickness) = metrics.underline.map_or(
        (
            defaults.underline_position * scale,
            defaults.underline_thickness * scale,
        ),
        |underline| (underline.offset, underline.thickness),
    );
    FontMetrics {
        units_per_em: u32::from(metrics.units_per_em),
        ascent: metrics.ascent,
        // `FontMetrics::descent` is a positive downward magnitude.
        descent: metrics.descent.abs(),
        line_gap: metrics.leading,
        underline_position,
        underline_thickness,
        cap_height: metrics.cap_height.unwrap_or(defaults.cap_height * scale),
        x_height: metrics.x_height.unwrap_or(defaults.x_height * scale),
        bounding_box: metrics.bounds.map_or_else(Bounds::default, bounds),
    }
}

fn bounds(rect: skrifa::metrics::BoundingBox) -> Bounds<f32> {
    Bounds::new(
        point(rect.x_min, rect.y_min),
        size(rect.x_max - rect.x_min, rect.y_max - rect.y_min),
    )
}

/// Runs `read` with a glyph's metrics in font design units.
fn glyph_units<T>(
    loaded: &LoadedFont,
    glyph: GlyphId,
    read: impl FnOnce(&skrifa::metrics::GlyphMetrics<'_>, skrifa::GlyphId) -> Option<T>,
) -> Result<T> {
    let font = skrifa::FontRef::from_index(loaded.font.data(), loaded.index)
        .map_err(|_| PlatformError::GlyphNotFound)?;
    let location = font
        .axes()
        .location([(skrifa::Tag::new(b"wght"), f32::from(loaded.weight.0))]);
    let metrics = font.glyph_metrics(FontUnits::unscaled(), LocationRef::from(&location));
    read(&metrics, skrifa::GlyphId::new(glyph.0)).ok_or(PlatformError::GlyphNotFound)
}

impl TextBackend for CosmicTextBackend {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        let mut state = self.state.lock();
        for bytes in fonts {
            let before = state.system.db().len();
            state.system.db_mut().load_font_data(bytes.into_owned());
            if state.system.db().len() == before {
                return Err(PlatformError::FontLoadFailed(
                    "empty, invalid or corrupt font data".to_owned(),
                ));
            }
        }
        state.selections.clear();
        drop(state);
        Ok(())
    }

    fn all_font_names(&self) -> Vec<String> {
        let state = self.state.lock();
        let mut names: Vec<String> = state
            .system
            .db()
            .faces()
            .filter_map(|face| face.families.first())
            .map(|(name, _)| name.clone())
            .collect();
        drop(state);
        names.sort();
        names.dedup();
        names
    }

    fn system_monospace_family(&self) -> Option<String> {
        let family = fontconfig_family("monospace")?;
        let id = self
            .resolve_font(&crate::platform::font(family.clone()))
            .ok()?;
        // Nerd Fonts do not mark themselves monospaced, so compare widths.
        let width = |ch| {
            let glyph = self.glyph_for_char(id, ch)?;
            Some(self.advance(id, glyph).ok()?.width)
        };
        (width('i')? == width('W')?).then_some(family)
    }

    fn resolve_font(&self, descriptor: &Font) -> Result<FontId> {
        let mut state = self.state.lock();
        if let Some(&known) = state.selections.get(descriptor) {
            return Ok(known);
        }
        let fallbacks = descriptor
            .fallbacks
            .iter()
            .flat_map(|list| list.fallback_list())
            .map(String::as_str);
        let loaded = std::iter::once(descriptor.family.as_str())
            .chain(fallbacks)
            .find_map(|family| state.select(family, descriptor))
            .ok_or_else(|| PlatformError::FontNotFound(descriptor.family.to_string()))?;
        let font_id = state
            .fonts
            .try_insert(loaded)
            .map_err(|_| PlatformError::InvalidHandle)?;
        state.selections.insert(descriptor.clone(), font_id);
        drop(state);
        Ok(font_id)
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        let state = self.state.lock();
        state
            .fonts
            .get(font_id)
            .map(|loaded| loaded.metrics)
            .unwrap_or_default()
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        let state = self.state.lock();
        let glyph = state.fonts.get(font_id)?.font.as_swash().charmap().map(ch);
        drop(state);
        (glyph != 0).then_some(GlyphId(u32::from(glyph)))
    }

    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        let state = self.state.lock();
        let units = state
            .fonts
            .get(font_id)
            .ok_or(PlatformError::InvalidHandle)
            .and_then(|loaded| {
                glyph_units(loaded, glyph_id, |metrics, glyph| metrics.bounds(glyph))
            });
        drop(state);
        units.map(bounds)
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        let state = self.state.lock();
        let units = state
            .fonts
            .get(font_id)
            .ok_or(PlatformError::InvalidHandle)
            .and_then(|loaded| {
                glyph_units(loaded, glyph_id, |metrics, glyph| {
                    metrics.advance_width(glyph)
                })
            });
        drop(state);
        units.map(|width| size(width, 0.0))
    }

    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        if params.font_size.0 <= 0.0 {
            return Ok(Bounds::default());
        }
        let mut state = self.state.lock();
        let placement = state.image(params)?.placement;
        drop(state);
        if placement.width == 0 || placement.height == 0 {
            return Ok(Bounds::default());
        }
        Ok(Bounds::new(
            point(DevicePixels(placement.left), DevicePixels(-placement.top)),
            size(
                DevicePixels(placement.width as i32),
                DevicePixels(placement.height as i32),
            ),
        ))
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        if raster_bounds.size.width.0 <= 0 || raster_bounds.size.height.0 <= 0 {
            return Ok((Size::default(), Vec::new()));
        }
        let mut state = self.state.lock();
        let image = state.image(params)?;
        let size = size(
            DevicePixels(image.placement.width as i32),
            DevicePixels(image.placement.height as i32),
        );
        let pixels = match (image.content, params.is_emoji) {
            (SwashContent::Color, true) => image
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(premultiply)
                .collect(),
            (SwashContent::Color, false) => {
                image.data.as_chunks::<4>().0.iter().map(|p| p[3]).collect()
            }
            (_, false) => image.data.clone(),
            (_, true) => image.data.iter().flat_map(|&a| [a; 4]).collect(),
        };
        drop(state);
        Ok((size, pixels))
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        let empty = LineLayout {
            font_size,
            len: text.len(),
            ..LineLayout::default()
        };
        if text.is_empty() || runs.is_empty() || font_size.0 <= 0.0 {
            return empty;
        }
        let mut guard = self.state.lock();
        let state = &mut *guard;

        let mut attrs = AttrsList::new(&Attrs::new());
        let (mut ascent, mut descent) = (0.0_f32, 0.0_f32);
        let mut start = 0_usize;
        for (index, run) in runs.iter().enumerate() {
            let mut end = start.saturating_add(run.len).min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            let Some(loaded) = state.fonts.get(run.font_id).filter(|_| end > start) else {
                start = end.max(start);
                continue;
            };
            ascent = ascent.max(loaded.metrics.ascent(font_size).0);
            descent = descent.max(loaded.metrics.descent(font_size).0);
            attrs.add_span(
                start..end,
                &Attrs::new()
                    .metadata(index)
                    .family(Family::Name(&loaded.family))
                    .stretch(loaded.stretch)
                    .style(loaded.style)
                    .weight(loaded.weight)
                    .font_features(loaded.features.clone()),
            );
            start = end;
        }

        let mut lines = Vec::with_capacity(1);
        ShapeLine::new(&mut state.system, text, &attrs, Shaping::Advanced, 4).layout_to_buffer(
            &mut state.scratch,
            font_size.0,
            None,
            Wrap::None,
            Ellipsize::None,
            None,
            &mut lines,
            None,
            Hinting::Disabled,
        );
        let Some(line) = lines.first() else {
            return empty;
        };

        let mut shaped: Vec<ShapedRun> = Vec::new();
        for glyph in &line.glyphs {
            let requested = runs
                .get(glyph.metadata)
                .map(|run| run.font_id)
                .filter(|&id| {
                    state
                        .fonts
                        .get(id)
                        .is_some_and(|loaded| loaded.font.id() == glyph.font_id)
                });
            let font_id = match requested {
                Some(id) => id,
                None => state.fallback(glyph.font_id, glyph.font_weight),
            };
            let positioned = ShapedGlyph {
                id: GlyphId(u32::from(glyph.glyph_id)),
                position: point(
                    px(glyph.x + glyph.x_offset * font_size.0),
                    px(glyph.y - glyph.y_offset * font_size.0),
                ),
                index: glyph.start,
                is_emoji: state
                    .fonts
                    .get(font_id)
                    .is_some_and(|loaded| loaded.is_emoji),
            };
            match shaped.last_mut() {
                Some(last) if last.font_id == font_id => last.glyphs.push(positioned),
                _ => shaped.push(ShapedRun {
                    font_id,
                    glyphs: vec![positioned],
                }),
            }
        }
        drop(guard);

        LineLayout {
            font_size,
            width: px(line.w),
            ascent: px(ascent.max(line.max_ascent)),
            descent: px(descent.max(line.max_descent)),
            runs: shaped,
            len: text.len(),
        }
    }
}

/// `swash` leaves color pixels straight; the atlas stores them premultiplied.
fn premultiply(pixel: &[u8; 4]) -> [u8; 4] {
    let alpha = u16::from(pixel[3]);
    let channel = |value: u8| ((u16::from(value) * alpha + 127) / 255) as u8;
    [
        channel(pixel[0]),
        channel(pixel[1]),
        channel(pixel[2]),
        pixel[3],
    ]
}
```

- [x] **Step 6: Test and lint side by side**

```sh
(CARGO_TARGET_DIR=target/lint cargo clippy -p sprite-ui --all-targets -- -D warnings) & lint=$!
cargo test -p sprite-ui; tests=$?
wait $lint && [ $tests -eq 0 ] && cargo fmt --all --check && echo PASS
```

Expected: the 11 tests in `platform::linux::text` pass with the rest of the crate, then `PASS`.

- [x] **Step 7: Commit**

```sh
git add Cargo.toml Cargo.lock crates/sprite-ui
git commit -m "feat(sprite-ui): find, shape and draw fonts on Linux (#192)"
```

---

### Task 2: Choose the terminal's font

**Files:**
- Modify: `crates/sprite-app/src/terminal_view/theme.rs`
- Test: the `font_catalog_tests` module in the same file

**Interfaces:**
- Consumes: `TextSystem::system_monospace_family() -> Option<String>` from Task 1.
- Produces: `chosen_family` keeps its signature. With no configured family it now returns a complaint if only the proportional last resort is available.

- [x] **Step 1: Write the failing test**

Add to `font_catalog_tests`:

```rust
    #[sprite_ui::test]
    fn a_proportional_last_resort_is_used_with_a_complaint(cx: &mut sprite_ui::TestAppContext) {
        let cases = [
            (vec!["Adwaita Sans", "Hack"], "Hack", 0),
            (vec!["Adwaita Sans", "Some Serif"], "Adwaita Sans", 1),
        ];
        for (installed, expected, complaints) in cases {
            cx.set_global(FontCatalog::default());
            cx.set_global(FontDiscoveryProbe {
                available: Some(installed.into_iter().map(Into::into).collect()),
                ..Default::default()
            });
            let (_, cx) = cx.add_window_view(|window, cx| {
                let (family, said) = chosen_family(window, None, cx);
                assert_eq!(family, expected);
                assert_eq!(said.len(), complaints);
                TerminalView::failed("last resort font test".into(), family, window, cx)
            });
            let _ = cx;
        }
    }
```

- [x] **Step 2: Run it and see it fail**

Run: `cargo test -p sprite-app --lib a_proportional_last_resort`

Expected: FAIL. The second case returns `monospace`, not `Adwaita Sans`.

- [x] **Step 3: Make the change**

The diff includes the test from step 1.

```diff
diff --git c/crates/sprite-app/src/terminal_view/theme.rs w/crates/sprite-app/src/terminal_view/theme.rs
index bd0501b..d6a047a 100644
--- c/crates/sprite-app/src/terminal_view/theme.rs
+++ w/crates/sprite-app/src/terminal_view/theme.rs
@@ -127,8 +127,13 @@ struct FontCatalog(Option<AvailableFonts>);
 struct AvailableFonts {
     names: Vec<String>,
     fallback: SharedString,
+    /// What is wrong with `fallback`, when nothing better is installed.
+    complaint: Option<String>,
 }
 
+/// Bundled on Linux. It is proportional, so it is only better than no text.
+const LAST_RESORT: &str = "Adwaita Sans";
+
 impl sprite_ui::Global for FontCatalog {}
 
 #[cfg(test)]
@@ -173,8 +178,18 @@ pub(super) fn chosen_family(
         .is_none_or(|catalog| catalog.0.is_none())
     {
         let names = enumerate_fonts(window, cx);
-        let fallback = monospace_family(&names);
-        cx.set_global(FontCatalog(Some(AvailableFonts { names, fallback })));
+        let fallback = window
+            .text_system()
+            .system_monospace_family()
+            .map_or_else(|| monospace_family(&names), Into::into);
+        let complaint = (fallback == LAST_RESORT).then(|| {
+            format!("no monospaced font is installed; {LAST_RESORT} will not line up in columns")
+        });
+        cx.set_global(FontCatalog(Some(AvailableFonts {
+            names,
+            fallback,
+            complaint,
+        })));
     }
     let Some(available) = cx.global::<FontCatalog>().0.as_ref() else {
         unreachable!("the font catalog was filled just above");
@@ -191,7 +206,10 @@ pub(super) fn chosen_family(
             )],
         );
     }
-    (available.fallback.clone(), Vec::new())
+    (
+        available.fallback.clone(),
+        available.complaint.iter().cloned().collect(),
+    )
 }
 
 /// The first genuinely monospaced family the system offers.
@@ -209,6 +227,9 @@ fn monospace_family(available: &[String]) -> SharedString {
     {
         return found.clone().into();
     }
+    if available.iter().any(|name| name == LAST_RESORT) {
+        return LAST_RESORT.into();
+    }
     "monospace".into()
 }
 
@@ -701,6 +722,28 @@ mod fallback_admission_tests {
 mod font_catalog_tests {
     use super::*;
 
+    #[sprite_ui::test]
+    fn a_proportional_last_resort_is_used_with_a_complaint(cx: &mut sprite_ui::TestAppContext) {
+        let cases = [
+            (vec!["Adwaita Sans", "Hack"], "Hack", 0),
+            (vec!["Adwaita Sans", "Some Serif"], "Adwaita Sans", 1),
+        ];
+        for (installed, expected, complaints) in cases {
+            cx.set_global(FontCatalog::default());
+            cx.set_global(FontDiscoveryProbe {
+                available: Some(installed.into_iter().map(Into::into).collect()),
+                ..Default::default()
+            });
+            let (_, cx) = cx.add_window_view(|window, cx| {
+                let (family, said) = chosen_family(window, None, cx);
+                assert_eq!(family, expected);
+                assert_eq!(said.len(), complaints);
+                TerminalView::failed("last resort font test".into(), family, window, cx)
+            });
+            let _ = cx;
+        }
+    }
+
     #[sprite_ui::test]
     fn equivalent_font_preferences_preserve_measurements(cx: &mut sprite_ui::TestAppContext) {
         cx.set_global(FontDiscoveryProbe {
```

- [x] **Step 4: Test and lint**

Run: `cargo test -p sprite-app --lib terminal_view`, then `cargo clippy --workspace --all-targets -- -D warnings`

Expected: PASS, no warnings.

- [x] **Step 5: Commit**

```sh
git add crates/sprite-app/src/terminal_view/theme.rs
git commit -m "feat(sprite-app): prefer the system's monospace font (#192)"
```

---

### Task 3: Licenses, CI and packaging

**Files:**
- Modify: `crates/sprite-ui/Cargo.toml`, `DEPENDENCIES.md`, `THIRD-PARTY-NOTICES.md`, `.github/workflows/ci.yml`, `packaging/PKGBUILD`

**Interfaces:**
- Consumes: Task 1's dependency and tests.
- Produces: a CI image and an Arch package with what the backend needs at run time.

- [x] **Step 1: State the license**

In `crates/sprite-ui/Cargo.toml`, replace `license.workspace = true` with:

```toml
# platform/linux/ holds code adapted from GPUI, which is Apache-2.0 only.
license = "(MIT OR Apache-2.0) AND Apache-2.0"
```

- [x] **Step 2: Record the dependency**

In `DEPENDENCIES.md`, change "Eleven direct external runtime crates: ten exact version requirements" to "Thirteen direct external runtime crates: twelve exact version requirements", and add this before the `png` entry:

```markdown
### `cosmic-text` `=0.19.0` (Linux only)

**Capability.** Font discovery, text shaping with fallback fonts, and glyph
rasterization for `sprite-ui` on Linux.

**Not provided.** `resvg` draws text inside SVG images only. macOS uses CoreText.

**Why not std.** The standard library has no font support.

**Features.** Defaults off; `std`, `swash` (rasterization) and `fontconfig`
(font folders from the user's Fontconfig settings) are enabled. Its `fontconfig`
feature does not choose `monospace` as Fontconfig does, so Sprite runs `fc-match`
for that.

**License and source.** MIT OR Apache-2.0.
<https://github.com/pop-os/cosmic-text>.

**Pin and updates.** Exact pin. Updates can move or reshape glyphs, so they need
the `platform::linux::text` tests and a look at real text on Linux.

### `unicode-script` `=0.5.8` (Linux only)

**Capability.** The `Script` type in `cosmic-text`'s `Fallback` trait, which
Sprite implements to try color emoji before fonts with black and white ones.

**Why not std.** `cosmic-text` does not re-export the type.

**License and source.** MIT OR Apache-2.0.
<https://github.com/unicode-rs/unicode-script>.

**Pin and updates.** Exact pin, equal to the version `cosmic-text` resolves.
```

- [x] **Step 3: Credit GPUI and regenerate the notices**

In `packaging/third-party-notices.py`, add this before `out.write(f"## Rust packages`:

```python
    out.write("## Code adapted from GPUI\n\n")
    out.write(
        "`crates/sprite-ui/src/platform/linux/text.rs` is adapted from GPUI 0.2.2,\n"
        "copyright Zed Industries, Inc., https://github.com/zed-industries/zed,\n"
        "under Apache-2.0 only. The full text is in `LICENSE-APACHE`.\n\n"
    )
```

Run: `python3 packaging/third-party-notices.py > THIRD-PARTY-NOTICES.md`, then read `git diff THIRD-PARTY-NOTICES.md`. It needs the `vendor/ghostty` submodule from Task 1.

Expected: the new section appears, and `cosmic-text`, `swash`, `skrifa` and `harfrust` are listed. `gpui` and its packages disappear, because v0.10.0 removed them without regenerating the file.

- [x] **Step 4: Give CI the fonts, and the package Fontconfig**

In `.github/workflows/ci.yml`, in the Arch job's `pacman` command, add this line after `fontconfig freetype2 openssl alsa-lib`, with a `\` at the end of that line:

```yaml
            ttf-dejavu noto-fonts-emoji ttf-nerd-fonts-symbols-mono
```

In `packaging/PKGBUILD`, add `'fontconfig'` as the first entry of `depends`. It provides `fc-match`.

- [x] **Step 5: Run every check**

```sh
(CARGO_TARGET_DIR=target/lint cargo clippy --workspace --all-targets --locked -- -D warnings) & lint=$!
(python3 scripts/check_sprite_ui_boundary.py &&
  python3 -m unittest scripts.test_ci_policy scripts.test_packaging_automation scripts.test_release_automation scripts.test_sprite_ui_boundary) & scripts=$!
env -u SPRITE_PANE SPRITE_TEST_WATCHDOG_SECS=20 cargo test --workspace --locked --no-fail-fast; tests=$?
wait $lint && wait $scripts && [ $tests -eq 0 ] && cargo fmt --all --check && echo PASS
```

`SPRITE_PANE` must be unset: inside a Sprite terminal it makes `the_cli_lists_renames_and_types_with_no_access_file` fail, with or without this work.

Expected: `PASS`. If `pty::unix::processes::tests::capture_after_leader_exit_retains_live_ordinary_jobs` alone fails, run it once more by itself and report both results; it has failed on `master` before.

- [x] **Step 6: Commit**

```sh
git add DEPENDENCIES.md THIRD-PARTY-NOTICES.md crates/sprite-ui/Cargo.toml Cargo.lock .github/workflows/ci.yml packaging
git commit -m "chore: license, test fonts and packaging for Linux text (#192)"
```

## Not in this step

Nothing uses `CosmicTextBackend` in the running application until PRD step 4, so comparing real text with v0.9.1 by eye waits until then. macOS is checked by CI once the branch is pushed.
