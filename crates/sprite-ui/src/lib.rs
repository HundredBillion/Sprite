//! Standalone GPU UI framework for Sprite.

extern crate self as sprite_ui;

pub mod app;
pub mod element;
pub mod entity;
pub mod executor;
pub mod focus;
pub mod geometry;
pub mod gpu;
pub mod id;
pub mod input;
pub mod layout;
pub mod platform;
pub mod retained;
pub mod scene;
pub mod style;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
pub mod view;
pub mod widgets;
pub mod window;

pub use sprite_ui_macros::test;

pub use app::{
    App, AppCell, AppContext, AppRef, AppRefMut, Application, AsyncApp, AsyncWindowContext,
    BorrowAppContext, Context, SHUTDOWN_TIMEOUT, ViewContext, VisualContext,
};
pub use element::{
    AnyElement, Element, ElementId, Empty, GlobalElementId, Hitbox, HitboxBehavior, HitboxId,
    InspectorElementId, InteractiveElement, Interactivity, IntoElement, ParentElement, Stateful,
    StatefulInteractiveElement,
};
pub use entity::{
    AnyEntity, AnyWeakEntity, Entity, EntityMap, Error, EventEmitter, Flatten, Global, ReadGlobal,
    Reservation, Result, Subscription, UpdateGlobal, WeakEntity,
};
pub use executor::{
    BackgroundExecutor, ForegroundExecutor, PlatformDispatcher, ProdDispatcher, Task, TaskLabel,
    Timer,
};
#[cfg(any(test, feature = "test-support"))]
pub use executor::{SplitMix64, TestDispatcher, TestExecutor};
pub use focus::{FocusHandle, FocusOutEvent, Focusable, WeakFocusHandle};
pub use geometry::{
    AbsoluteLength, Along, Axis, Background, BackgroundTag, BorderStyle, Bounds, ColorSpace,
    ContentMask, Corner, Corners, DefiniteLength, DevicePixels, Edges, Fill, GridLocation,
    GridPlacement, Half, Hsla, IsZero, Length, LinearColorStop, Negate, PaintQuad,
    ParseGeometryError, Percentage, Pixels, Point, Radians, Rems, Rgba, ScaledPixels, SharedString,
    Size, auto, black, blue, bounds, fill, green, hsla, linear_color_stop, linear_gradient,
    opaque_grey, outline, pattern_slash, percentage, phi, point, px, quad, radians, red, relative,
    rems, rgb, rgba, size, snap_to_device_pixel, snapped_span, solid_background, transparent_black,
    transparent_white, white, yellow,
};
#[cfg(target_os = "macos")]
pub use gpu::MetalGpu;
pub use gpu::{
    AtlasTextureId, AtlasTextureKind, AtlasTile, DEFAULT_VRAM_BUDGET_BYTES, GpuBackend, GpuError,
    GridCellInstance, GridDecorationInstance, MAX_TEXTURE_DIMENSION, PathPrimitive, PathVertex,
    QuadPrimitive, RetiredEntry, RetirementRing, ShadowPrimitive, SpritePrimitive, TextureLayer,
    TexturePlacementRef, UnderlinePrimitive, VramBudget, VramBudgetError,
};
#[cfg(any(test, feature = "test-support"))]
pub use gpu::{DrawnKind, DrawnPrimitive, TestGpu};
pub use id::{
    EntityId, FocusId, FontId, GridId, HandleAllocError, HandleId, HandleTable, SlotAllocator,
    TextureId, WindowId,
};
pub use input::{
    AsKeystroke, Capslock, ClickEvent, DispatchEventResult, DispatchPhase, DragMoveEvent,
    ElementInputHandler, EntityInputHandler, ExternalPaths, FileDropEvent, InputEvent,
    InputHandler, InvalidKeystrokeError, KeyDownEvent, KeyEvent, KeyTextScope, KeyUpEvent,
    KeybindingKeystroke, KeyboardButton, KeyboardClickEvent, Keystroke, Modifiers,
    ModifiersChangedEvent, MouseButton, MouseClickEvent, MouseDownEvent, MouseEvent,
    MouseExitEvent, MouseMoveEvent, MouseUpEvent, NavigationDirection, PlatformInput,
    PlatformInputHandler, ScrollDelta, ScrollWheelEvent, TouchPhase, UTF16Selection,
    checked_utf16_range, utf8_offset_to_utf16, utf8_range_to_utf16, utf16_len,
    utf16_offset_to_utf8, utf16_range_to_utf8, utf16_range_to_utf8_clamped,
};
pub use layout::{AvailableSpace, LayoutId, TaffyLayoutEngine};
pub use platform::{
    AnyWindowHandle, ClipboardEntry, ClipboardItem, ClipboardString, CursorStyle, DecorationRun,
    DisplayId, FRAME_IDLE_PAUSE, Font, FontFallbacks, FontFeatures, FontMetrics, FontRun,
    FontStyle, FontWeight, FrameWaker, GlyphId, LineLayout, LineWrapper, LineWrapperHandle,
    Platform, PlatformDisplay, PlatformError, PlatformWindow, RenderGlyphParams,
    RequestFrameOptions, ResizeEdge, ShapedGlyph, ShapedLine, ShapedRun, StrikethroughStyle,
    TerminateAnswer, TerminateReply, TestTerminateRequest, TextBackend, TextRun, TextSystem,
    TitlebarOptions, UnderlineStyle, WindowAppearance, WindowBackgroundAppearance, WindowBounds,
    WindowDecorations, WindowHandle, WindowInvalidator, WindowKind, WindowOptions, WindowParams,
    WindowTextSystem, font,
};
#[cfg(any(test, feature = "test-support"))]
pub use platform::{
    ink_test_glyphs, layout_line_calls_for_test, reset_layout_line_calls_for_test,
    test_glyphs_inked,
};
pub use retained::{
    CachedCellGlyph, CellGlyphCache, GlyphCacheKey, MutableTexture, OverflowGlyph, RetainedGrid,
    TexturePlacement,
};
pub use scene::{
    BoundsTree, DrawOrder, MonochromeSprite, PaintOperation, PaintRecording, PaintSurface,
    PolychromeSource, PolychromeSprite, Primitive, Quad, Scene, ScenePath, ScenePathVertex, Shadow,
    Underline,
};
pub use style::{
    AlignContent, AlignItems, AlignSelf, BoxShadow, Display, FlexDirection, FlexWrap,
    FluentBuilder, HighlightStyle, JustifyContent, Overflow, Position, Refineable, Style,
    StyleRefinement, Styled, TextAlign, TextOverflow, TextStyle, TextStyleRefinement, Visibility,
    WhiteSpace,
};
#[cfg(any(test, feature = "test-support"))]
pub use testing::{
    TestApp, TestAppContext, TestPlatform, TestWindow, VisualTestContext, VisualTestWindow,
};
pub use view::{AnyView, AnyWeakView, Component, EmptyView, Render, RenderOnce, component};
pub use widgets::{
    ActiveTooltip, AnyTooltip, Canvas, CustomImageLoader, DeferredScrollToItem, Div,
    DivLayoutState, Image, ImageCacheError, ImageLayoutState, ImageSource, ImageStyle, ItemSize,
    ListHorizontalSizingBehavior, ListSizingBehavior, ObjectFit, Path, PathBuildError, PathBuilder,
    PathStyle, RenderImage, ScrollHandle, ScrollStrategy, StyledImage, StyledText, TextLayout,
    Tooltip, TooltipBuilder, TooltipId, UniformList, UniformListFrameState,
    UniformListScrollHandle, UniformListScrollState, VirtualList, VirtualListScrollHandle,
    WrapBoundary, WrappedLine, WrappedLineLayout, canvas, div, img, uniform_list, virtual_list,
};
pub use window::{PrepaintIndex, PrepaintRange, RasterizedGlyph, Window};

/// Commonly used traits and core types for convenient glob imports.
pub mod prelude {
    pub use crate::app::{
        App, AppContext as _, BorrowAppContext as _, Context, ViewContext, VisualContext as _,
    };
    pub use crate::element::{
        AnyElement, Element, ElementId, Empty, InteractiveElement as _, IntoElement,
        ParentElement as _, Stateful, StatefulInteractiveElement as _,
    };
    pub use crate::entity::{
        Entity, EventEmitter, Flatten as _, Global, ReadGlobal as _, Subscription,
        UpdateGlobal as _, WeakEntity,
    };
    pub use crate::focus::{FocusHandle, Focusable, WeakFocusHandle};
    pub use crate::geometry::{
        Along as _, Half as _, IsZero as _, Negate as _, Pixels, SharedString, px, relative, rems,
    };
    pub use crate::input::{KeyEvent, MouseEvent};
    pub use crate::style::{FluentBuilder as _, Refineable as _, StyleRefinement, Styled as _};
    pub use crate::view::{AnyView, AnyWeakView, Render, RenderOnce};
    pub use crate::widgets::{
        Div, ImageSource, ObjectFit, PathBuilder, RenderImage, ScrollHandle, ScrollStrategy,
        StyledImage as _, StyledText, TextLayout, UniformListScrollHandle, VirtualListScrollHandle,
        canvas, div, img, uniform_list, virtual_list,
    };
    pub use crate::window::Window;
}

#[cfg(test)]
mod tests {
    const FORBIDDEN_CRATES: &[&str] = &[
        "sprite_term",
        "sprite_pane",
        "sprite_app",
        "gpui",
        "libghostty_vt",
        "portable_pty",
    ];

    fn normalize_crate_name(name: &str) -> String {
        name.trim().to_ascii_lowercase().replace('-', "_")
    }

    fn is_forbidden_name(name: &str) -> bool {
        let normalized = normalize_crate_name(name);
        FORBIDDEN_CRATES.contains(&normalized.as_str())
    }

    fn is_forbidden_path(path: &str) -> bool {
        path.split(['/', '\\'])
            .filter(|segment| !segment.is_empty() && *segment != "." && *segment != "..")
            .any(is_forbidden_name)
    }

    fn collect_forbidden_from_dep_table(
        section_name: &str,
        table: &toml::map::Map<String, toml::Value>,
        violations: &mut Vec<String>,
    ) {
        for (dep_key, dep_spec) in table {
            if is_forbidden_name(dep_key) {
                violations.push(format!("{section_name}.{dep_key}"));
            }

            if let toml::Value::Table(spec_table) = dep_spec {
                if let Some(toml::Value::String(pkg)) = spec_table.get("package")
                    && is_forbidden_name(pkg)
                {
                    violations.push(format!("{section_name}.{dep_key} (package = {pkg:?})"));
                }
                if let Some(toml::Value::String(path)) = spec_table.get("path")
                    && is_forbidden_path(path)
                {
                    violations.push(format!("{section_name}.{dep_key} (path = {path:?})"));
                }
            }
        }
    }

    fn find_forbidden_dependencies(manifest_toml: &str) -> Result<Vec<String>, toml::de::Error> {
        let root: toml::Value = toml::from_str(manifest_toml)?;
        let mut violations = Vec::new();

        let toml::Value::Table(root_table) = root else {
            return Ok(violations);
        };

        for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
            if let Some(toml::Value::Table(dep_table)) = root_table.get(section) {
                collect_forbidden_from_dep_table(section, dep_table, &mut violations);
            }
        }

        if let Some(toml::Value::Table(targets)) = root_table.get("target") {
            for (target_cfg, target_val) in targets {
                if let toml::Value::Table(target_table) = target_val {
                    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
                        if let Some(toml::Value::Table(dep_table)) = target_table.get(section) {
                            let full_section = format!("target.{target_cfg}.{section}");
                            collect_forbidden_from_dep_table(
                                &full_section,
                                dep_table,
                                &mut violations,
                            );
                        }
                    }
                }
            }
        }

        Ok(violations)
    }

    #[test]
    fn the_crate_depends_on_no_sprite_crates() {
        let manifest = include_str!("../Cargo.toml");
        let violations = find_forbidden_dependencies(manifest)
            .expect("crates/sprite-ui/Cargo.toml must parse as valid TOML");
        assert!(
            violations.is_empty(),
            "sprite-ui must not depend on forbidden crates: {violations:?}"
        );
    }

    #[test]
    fn synthetic_manifests_reject_all_forbidden_dependency_forms() {
        let bad_manifests = [
            "[dependencies]\nsprite-app = { workspace = true }\n",
            "[dependencies]\nsprite_pane = { path = \"../sprite-pane\" }\n",
            "[dependencies]\nalias = { package = \"sprite-term\", version = \"0.1\" }\n",
            "[dependencies]\nlocal = { path = \"../sprite-app\" }\n",
            "[dependencies.sprite-term]\nworkspace = true\n",
            "[dev-dependencies]\ngpui = { workspace = true }\n",
            "[build-dependencies]\nlibghostty-vt = { workspace = true }\n",
            "[target.'cfg(target_os = \"macos\")'.dependencies]\nportable-pty = \"0.9\"\n",
            "[target.'cfg(unix)'.dev-dependencies]\nalias = { package = \"sprite-pane\" }\n",
            "[target.'cfg(windows)'.build-dependencies]\nsprite-app = \"0.1\"\n",
        ];

        for manifest in bad_manifests {
            let violations = find_forbidden_dependencies(manifest).expect("valid synthetic TOML");
            assert!(
                !violations.is_empty(),
                "expected manifest to be rejected:\n{manifest}"
            );
        }
    }

    #[test]
    fn synthetic_clean_manifest_passes_dependency_check() {
        let clean = r#"
[package]
name = "sprite-ui"
version = "0.1.0"

[dependencies]
taffy = "0.9.0"

[target.'cfg(target_os = "macos")'.dependencies]
objc2 = "0.6.4"

[dev-dependencies]
toml = "0.8.23"
"#;
        let violations = find_forbidden_dependencies(clean).expect("valid synthetic TOML");
        assert!(
            violations.is_empty(),
            "unexpected violations: {violations:?}"
        );
    }

    #[crate::test]
    fn sprite_ui_test_macro_executes_test_function() {
        assert_eq!(3 * 7, 21);
    }
}
