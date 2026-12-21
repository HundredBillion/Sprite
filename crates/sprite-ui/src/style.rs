//! Declarative flexbox/grid/visual styling, text styles, refinement, and Tailwind-like utilities.

use crate::geometry::{
    AbsoluteLength, Background, BorderStyle, Bounds, Corners, DefiniteLength, Edges, Fill,
    GridLocation, GridPlacement, Hsla, Length, Pixels, Point, SharedString, Size, px, rems,
};
use crate::platform::{
    CursorStyle, Font, FontFallbacks, FontFeatures, FontStyle, FontWeight, StrikethroughStyle,
    TextRun, UnderlineStyle,
};

/// A trait for types that can be refined by a sparse override struct.
pub trait Refineable {
    /// Sparse refinement payload with `Option` fields.
    type Refinement: Default + Clone;

    /// Applies `refinement` onto `self`, overwriting only fields that are `Some`.
    fn refine(&mut self, refinement: &Self::Refinement);

    /// Returns a copy of `self` with `refinement` applied.
    fn refined(mut self, refinement: Self::Refinement) -> Self
    where
        Self: Sized,
    {
        self.refine(&refinement);
        self
    }
}

/// Conditional builder helpers implemented for all sized types (notably elements and styles).
pub trait FluentBuilder: Sized {
    /// Applies `then` to `self` when `condition` is `true`.
    fn when(self, condition: bool, then: impl FnOnce(Self) -> Self) -> Self {
        if condition { then(self) } else { self }
    }

    /// Applies `then` when `condition` is `true`, otherwise applies `else_fn`.
    fn when_else(
        self,
        condition: bool,
        then: impl FnOnce(Self) -> Self,
        else_fn: impl FnOnce(Self) -> Self,
    ) -> Self {
        if condition { then(self) } else { else_fn(self) }
    }

    /// Applies `then` with the unwrapped value when `option` is `Some`.
    fn when_some<T>(self, option: Option<T>, then: impl FnOnce(Self, T) -> Self) -> Self {
        match option {
            Some(value) => then(self, value),
            None => self,
        }
    }

    /// Applies `then` when `option` is `None`.
    fn when_none<T>(self, option: &Option<T>, then: impl FnOnce(Self) -> Self) -> Self {
        match option {
            Some(_) => self,
            None => then(self),
        }
    }

    /// Transforms `self` unconditionally via `f`.
    fn map<U>(self, f: impl FnOnce(Self) -> U) -> U {
        f(self)
    }
}

impl<T: crate::element::IntoElement> FluentBuilder for T {}

/// Box display mode for layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Display {
    /// Flexbox container.
    #[default]
    Flex,
    /// CSS Grid container.
    Grid,
    /// Block container.
    Block,
    /// Excluded from layout and painting.
    None,
}

impl From<Display> for taffy::Display {
    fn from(value: Display) -> Self {
        match value {
            Display::Flex => Self::Flex,
            Display::Grid => Self::Grid,
            Display::Block => Self::Block,
            Display::None => Self::None,
        }
    }
}

/// Positioning scheme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Position {
    /// Flow-positioned, offset by `inset`.
    #[default]
    Relative,
    /// Removed from flow, positioned relative to containing block.
    Absolute,
}

impl From<Position> for taffy::Position {
    fn from(value: Position) -> Self {
        match value {
            Position::Relative => Self::Relative,
            Position::Absolute => Self::Absolute,
        }
    }
}

/// Flex main-axis direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FlexDirection {
    /// Left-to-right row.
    #[default]
    Row,
    /// Top-to-bottom column.
    Column,
    /// Right-to-left row.
    RowReverse,
    /// Bottom-to-top column.
    ColumnReverse,
}

impl From<FlexDirection> for taffy::FlexDirection {
    fn from(value: FlexDirection) -> Self {
        match value {
            FlexDirection::Row => Self::Row,
            FlexDirection::Column => Self::Column,
            FlexDirection::RowReverse => Self::RowReverse,
            FlexDirection::ColumnReverse => Self::ColumnReverse,
        }
    }
}

/// Flex line wrapping behavior.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FlexWrap {
    /// Single line.
    #[default]
    NoWrap,
    /// Wrap forward.
    Wrap,
    /// Wrap in reverse.
    WrapReverse,
}

impl From<FlexWrap> for taffy::FlexWrap {
    fn from(value: FlexWrap) -> Self {
        match value {
            FlexWrap::NoWrap => Self::NoWrap,
            FlexWrap::Wrap => Self::Wrap,
            FlexWrap::WrapReverse => Self::WrapReverse,
        }
    }
}

/// Cross-axis alignment of children.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AlignItems {
    /// Align to start.
    Start,
    /// Align to end.
    End,
    /// Align to flex-start.
    FlexStart,
    /// Align to flex-end.
    FlexEnd,
    /// Center along cross axis.
    Center,
    /// Align baselines.
    Baseline,
    /// Stretch to fill cross axis.
    Stretch,
}

impl From<AlignItems> for taffy::AlignItems {
    fn from(value: AlignItems) -> Self {
        match value {
            AlignItems::Start => Self::Start,
            AlignItems::End => Self::End,
            AlignItems::FlexStart => Self::FlexStart,
            AlignItems::FlexEnd => Self::FlexEnd,
            AlignItems::Center => Self::Center,
            AlignItems::Baseline => Self::Baseline,
            AlignItems::Stretch => Self::Stretch,
        }
    }
}

/// Cross-axis self alignment override.
pub type AlignSelf = AlignItems;

/// Multi-line cross-axis content distribution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AlignContent {
    /// Pack to start.
    Start,
    /// Pack to end.
    End,
    /// Pack to flex-start.
    FlexStart,
    /// Pack to flex-end.
    FlexEnd,
    /// Center lines.
    Center,
    /// Stretch lines.
    Stretch,
    /// Equal space between lines.
    SpaceBetween,
    /// Equal space around lines.
    SpaceEvenly,
    /// Half-space at ends, full space between.
    SpaceAround,
}

impl From<AlignContent> for taffy::AlignContent {
    fn from(value: AlignContent) -> Self {
        match value {
            AlignContent::Start => Self::Start,
            AlignContent::End => Self::End,
            AlignContent::FlexStart => Self::FlexStart,
            AlignContent::FlexEnd => Self::FlexEnd,
            AlignContent::Center => Self::Center,
            AlignContent::Stretch => Self::Stretch,
            AlignContent::SpaceBetween => Self::SpaceBetween,
            AlignContent::SpaceEvenly => Self::SpaceEvenly,
            AlignContent::SpaceAround => Self::SpaceAround,
        }
    }
}

/// Main-axis child justification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum JustifyContent {
    /// Pack to start.
    Start,
    /// Pack to end.
    End,
    /// Pack to flex-start.
    FlexStart,
    /// Pack to flex-end.
    FlexEnd,
    /// Center children.
    Center,
    /// Stretch children.
    Stretch,
    /// Equal space between items.
    SpaceBetween,
    /// Equal space between and around items.
    SpaceEvenly,
    /// Half-space on outer edges.
    SpaceAround,
}

impl From<JustifyContent> for taffy::JustifyContent {
    fn from(value: JustifyContent) -> Self {
        match value {
            JustifyContent::Start => Self::Start,
            JustifyContent::End => Self::End,
            JustifyContent::FlexStart => Self::FlexStart,
            JustifyContent::FlexEnd => Self::FlexEnd,
            JustifyContent::Center => Self::Center,
            JustifyContent::Stretch => Self::Stretch,
            JustifyContent::SpaceBetween => Self::SpaceBetween,
            JustifyContent::SpaceEvenly => Self::SpaceEvenly,
            JustifyContent::SpaceAround => Self::SpaceAround,
        }
    }
}

/// Content overflow behavior along an axis.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Overflow {
    /// Overflowing content renders outside bounds.
    #[default]
    Visible,
    /// Overflowing content is clipped to padding box without creating a scroll container.
    Clip,
    /// Overflowing content is clipped and participates as a scroll container in layout.
    Hidden,
    /// Overflowing content scrolls interactively.
    Scroll,
}

impl From<Overflow> for taffy::Overflow {
    fn from(value: Overflow) -> Self {
        match value {
            Overflow::Visible => Self::Visible,
            Overflow::Clip => Self::Clip,
            Overflow::Hidden => Self::Hidden,
            Overflow::Scroll => Self::Scroll,
        }
    }
}

/// Element visibility (invisible elements still occupy layout space).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Visibility {
    /// Painted normally.
    #[default]
    Visible,
    /// Takes layout space but skips painting.
    Hidden,
}

/// Text wrapping policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WhiteSpace {
    /// Wrap lines at container width.
    #[default]
    Normal,
    /// Never wrap lines.
    Nowrap,
}

/// Text overflow truncation indicator.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TextOverflow {
    /// Truncate overflowing text with the given suffix (e.g. `"…"`).
    Truncate(SharedString),
}

/// Horizontal text alignment within its bounds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextAlign {
    /// Left-aligned.
    #[default]
    Left,
    /// Centered.
    Center,
    /// Right-aligned.
    Right,
}

/// Drop shadow specification.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BoxShadow {
    /// Shadow color.
    pub color: Hsla,
    /// Offset from the element origin.
    pub offset: Point<Pixels>,
    /// Gaussian blur radius.
    pub blur_radius: Pixels,
    /// Expansion/contraction radius.
    pub spread_radius: Pixels,
}

/// Sparse text styling applied to a sub-range in [`crate::widgets::StyledText`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HighlightStyle {
    /// Text color override.
    pub color: Option<Hsla>,
    /// Font weight override.
    pub font_weight: Option<FontWeight>,
    /// Font style override.
    pub font_style: Option<FontStyle>,
    /// Background highlight color.
    pub background_color: Option<Hsla>,
    /// Underline override.
    pub underline: Option<UnderlineStyle>,
    /// Strikethrough override.
    pub strikethrough: Option<StrikethroughStyle>,
    /// Fade-out factor applied to text color.
    pub fade_out: Option<f32>,
}

impl From<Hsla> for HighlightStyle {
    fn from(color: Hsla) -> Self {
        Self {
            color: Some(color),
            ..Self::default()
        }
    }
}

impl From<crate::geometry::Rgba> for HighlightStyle {
    fn from(color: crate::geometry::Rgba) -> Self {
        Self {
            color: Some(color.into()),
            ..Self::default()
        }
    }
}

/// Resolved text styling inherited down the element tree.
#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    /// Foreground text color.
    pub color: Hsla,
    /// Optional background highlight color.
    pub background_color: Option<Hsla>,
    /// Font family name.
    pub font_family: SharedString,
    /// OpenType font features.
    pub font_features: FontFeatures,
    /// Fallback font list.
    pub font_fallbacks: Option<FontFallbacks>,
    /// Font size.
    pub font_size: AbsoluteLength,
    /// Line height.
    pub line_height: DefiniteLength,
    /// Font weight.
    pub font_weight: FontWeight,
    /// Font slant style.
    pub font_style: FontStyle,
    /// Optional underline style.
    pub underline: Option<UnderlineStyle>,
    /// Optional strikethrough style.
    pub strikethrough: Option<StrikethroughStyle>,
    /// Line wrapping mode.
    pub white_space: WhiteSpace,
    /// Overflow truncation behavior.
    pub text_overflow: Option<TextOverflow>,
    /// Optional line clamp count.
    pub line_clamp: Option<usize>,
    /// Horizontal text alignment.
    pub text_align: TextAlign,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            color: crate::geometry::black(),
            background_color: None,
            font_family: SharedString::new_static(".SystemUIFont"),
            font_features: FontFeatures::default(),
            font_fallbacks: None,
            font_size: AbsoluteLength::Rems(rems(1.0)),
            line_height: DefiniteLength::Fraction(1.25),
            font_weight: FontWeight::NORMAL,
            font_style: FontStyle::Normal,
            underline: None,
            strikethrough: None,
            white_space: WhiteSpace::Normal,
            text_overflow: None,
            line_clamp: None,
            text_align: TextAlign::Left,
        }
    }
}

impl TextStyle {
    /// Builds a [`Font`] descriptor from this style's font fields.
    pub fn font(&self) -> Font {
        Font {
            family: self.font_family.clone(),
            features: self.font_features.clone(),
            fallbacks: self.font_fallbacks.clone(),
            weight: self.font_weight,
            style: self.font_style,
        }
    }

    /// Computes line height in logical [`Pixels`] given `rem_size`.
    pub fn line_height_in_pixels(&self, rem_size: Pixels) -> Pixels {
        self.line_height.to_pixels(self.font_size, rem_size)
    }

    /// Builds a [`TextRun`] of byte length `len`.
    pub fn to_run(&self, len: usize) -> TextRun {
        TextRun {
            len,
            font: self.font(),
            color: self.color,
            background_color: self.background_color,
            underline: self.underline,
            strikethrough: self.strikethrough,
        }
    }

    /// Applies a [`HighlightStyle`] in place and returns `self`.
    pub fn highlight(mut self, highlight: HighlightStyle) -> Self {
        if let Some(color) = highlight.color {
            self.color = color;
        }
        if let Some(weight) = highlight.font_weight {
            self.font_weight = weight;
        }
        if let Some(style) = highlight.font_style {
            self.font_style = style;
        }
        if let Some(bg) = highlight.background_color {
            self.background_color = Some(bg);
        }
        if let Some(underline) = highlight.underline {
            self.underline = Some(underline);
        }
        if let Some(strike) = highlight.strikethrough {
            self.strikethrough = Some(strike);
        }
        if let Some(fade) = highlight.fade_out {
            self.color.fade_out(fade);
        }
        self
    }

    /// Converts this text style into a [`TextStyleRefinement`] setting every field.
    pub fn to_refinement(&self) -> TextStyleRefinement {
        TextStyleRefinement {
            color: Some(self.color),
            background_color: self.background_color,
            font_family: Some(self.font_family.clone()),
            font_features: Some(self.font_features.clone()),
            font_fallbacks: self.font_fallbacks.clone(),
            font_size: Some(self.font_size),
            line_height: Some(self.line_height),
            font_weight: Some(self.font_weight),
            font_style: Some(self.font_style),
            underline: self.underline,
            strikethrough: self.strikethrough,
            white_space: Some(self.white_space),
            text_overflow: self.text_overflow.clone(),
            line_clamp: self.line_clamp,
            text_align: Some(self.text_align),
        }
    }
}

/// Sparse text style overrides merged into an inherited [`TextStyle`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextStyleRefinement {
    /// Foreground text color override.
    pub color: Option<Hsla>,
    /// Background highlight color override.
    pub background_color: Option<Hsla>,
    /// Font family override.
    pub font_family: Option<SharedString>,
    /// Font features override.
    pub font_features: Option<FontFeatures>,
    /// Font fallbacks override.
    pub font_fallbacks: Option<FontFallbacks>,
    /// Font size override.
    pub font_size: Option<AbsoluteLength>,
    /// Line height override.
    pub line_height: Option<DefiniteLength>,
    /// Font weight override.
    pub font_weight: Option<FontWeight>,
    /// Font style override.
    pub font_style: Option<FontStyle>,
    /// Underline override.
    pub underline: Option<UnderlineStyle>,
    /// Strikethrough override.
    pub strikethrough: Option<StrikethroughStyle>,
    /// White-space policy override.
    pub white_space: Option<WhiteSpace>,
    /// Text overflow policy override.
    pub text_overflow: Option<TextOverflow>,
    /// Line clamp override.
    pub line_clamp: Option<usize>,
    /// Text alignment override.
    pub text_align: Option<TextAlign>,
}

impl Refineable for TextStyle {
    type Refinement = TextStyleRefinement;

    fn refine(&mut self, refinement: &Self::Refinement) {
        if let Some(color) = refinement.color {
            self.color = color;
        }
        if let Some(bg) = refinement.background_color {
            self.background_color = Some(bg);
        }
        if let Some(family) = &refinement.font_family {
            self.font_family = family.clone();
        }
        if let Some(features) = &refinement.font_features {
            self.font_features = features.clone();
        }
        if let Some(fallbacks) = &refinement.font_fallbacks {
            self.font_fallbacks = Some(fallbacks.clone());
        }
        if let Some(size) = refinement.font_size {
            self.font_size = size;
        }
        if let Some(lh) = refinement.line_height {
            self.line_height = lh;
        }
        if let Some(weight) = refinement.font_weight {
            self.font_weight = weight;
        }
        if let Some(style) = refinement.font_style {
            self.font_style = style;
        }
        if let Some(underline) = refinement.underline {
            self.underline = Some(underline);
        }
        if let Some(strike) = refinement.strikethrough {
            self.strikethrough = Some(strike);
        }
        if let Some(ws) = refinement.white_space {
            self.white_space = ws;
        }
        if let Some(overflow) = &refinement.text_overflow {
            self.text_overflow = Some(overflow.clone());
        }
        if let Some(clamp) = refinement.line_clamp {
            self.line_clamp = Some(clamp);
        }
        if let Some(align) = refinement.text_align {
            self.text_align = align;
        }
    }
}

impl Refineable for TextStyleRefinement {
    type Refinement = TextStyleRefinement;

    fn refine(&mut self, refinement: &Self::Refinement) {
        if refinement.color.is_some() {
            self.color = refinement.color;
        }
        if refinement.background_color.is_some() {
            self.background_color = refinement.background_color;
        }
        if refinement.font_family.is_some() {
            self.font_family = refinement.font_family.clone();
        }
        if refinement.font_features.is_some() {
            self.font_features = refinement.font_features.clone();
        }
        if refinement.font_fallbacks.is_some() {
            self.font_fallbacks = refinement.font_fallbacks.clone();
        }
        if refinement.font_size.is_some() {
            self.font_size = refinement.font_size;
        }
        if refinement.line_height.is_some() {
            self.line_height = refinement.line_height;
        }
        if refinement.font_weight.is_some() {
            self.font_weight = refinement.font_weight;
        }
        if refinement.font_style.is_some() {
            self.font_style = refinement.font_style;
        }
        if refinement.underline.is_some() {
            self.underline = refinement.underline;
        }
        if refinement.strikethrough.is_some() {
            self.strikethrough = refinement.strikethrough;
        }
        if refinement.white_space.is_some() {
            self.white_space = refinement.white_space;
        }
        if refinement.text_overflow.is_some() {
            self.text_overflow = refinement.text_overflow.clone();
        }
        if refinement.line_clamp.is_some() {
            self.line_clamp = refinement.line_clamp;
        }
        if refinement.text_align.is_some() {
            self.text_align = refinement.text_align;
        }
    }
}

/// Complete resolved layout and visual style for an element.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    /// Layout display mode.
    pub display: Display,
    /// Visibility.
    pub visibility: Visibility,
    /// Horizontal and vertical overflow policy.
    pub overflow: Point<Overflow>,
    /// Reserved scrollbar gutter thickness.
    pub scrollbar_width: AbsoluteLength,
    /// Positioning mode.
    pub position: Position,
    /// Insets for relative/absolute positioning.
    pub inset: Edges<Length>,
    /// Outer margin.
    pub margin: Edges<Length>,
    /// Inner padding.
    pub padding: Edges<DefiniteLength>,
    /// Border thicknesses.
    pub border_widths: Edges<AbsoluteLength>,
    /// Preferred box size.
    pub size: Size<Length>,
    /// Minimum box size.
    pub min_size: Size<Length>,
    /// Maximum box size.
    pub max_size: Size<Length>,
    /// Preferred aspect ratio (`width / height`).
    pub aspect_ratio: Option<f32>,
    /// Gap between flex/grid children.
    pub gap: Size<DefiniteLength>,
    /// Cross-axis alignment of children.
    pub align_items: Option<AlignItems>,
    /// Cross-axis self alignment.
    pub align_self: Option<AlignSelf>,
    /// Multi-line cross-axis alignment.
    pub align_content: Option<AlignContent>,
    /// Main-axis alignment.
    pub justify_content: Option<JustifyContent>,
    /// Flex main-axis direction.
    pub flex_direction: FlexDirection,
    /// Flex wrapping.
    pub flex_wrap: FlexWrap,
    /// Flex initial size.
    pub flex_basis: Length,
    /// Flex grow factor.
    pub flex_grow: f32,
    /// Flex shrink factor.
    pub flex_shrink: f32,
    /// Evenly sized grid column track count.
    pub grid_cols: Option<u16>,
    /// Evenly sized grid row track count.
    pub grid_rows: Option<u16>,
    /// Grid child column/row placement.
    pub grid_location: Option<GridLocation>,
    /// Background fill.
    pub background: Option<Fill>,
    /// Border color.
    pub border_color: Option<Hsla>,
    /// Border style.
    pub border_style: BorderStyle,
    /// Corner radii.
    pub corner_radii: Corners<AbsoluteLength>,
    /// Drop shadows.
    pub box_shadow: Vec<BoxShadow>,
    /// Inherited text style overrides.
    pub text: TextStyleRefinement,
    /// Element opacity (`0.0..=1.0`).
    pub opacity: Option<f32>,
    /// Cursor style when hovered.
    pub mouse_cursor: Option<CursorStyle>,
    /// Optional debug selector label.
    pub debug: bool,
    /// Whether this box limits scroll on overflow.
    pub restrict_scroll_to_axis: bool,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            display: Display::Block,
            visibility: Visibility::Visible,
            overflow: Point {
                x: Overflow::Visible,
                y: Overflow::Visible,
            },
            scrollbar_width: AbsoluteLength::Pixels(Pixels::ZERO),
            position: Position::Relative,
            inset: Edges::auto(),
            margin: Edges::<Length>::zero(),
            padding: Edges::<DefiniteLength>::zero(),
            border_widths: Edges::<AbsoluteLength>::zero(),
            size: Size::auto(),
            min_size: Size::auto(),
            max_size: Size::auto(),
            aspect_ratio: None,
            gap: Size {
                width: DefiniteLength::default(),
                height: DefiniteLength::default(),
            },
            align_items: None,
            align_self: None,
            align_content: None,
            justify_content: None,
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::NoWrap,
            flex_basis: Length::Auto,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            grid_cols: None,
            grid_rows: None,
            grid_location: None,
            background: None,
            border_color: None,
            border_style: BorderStyle::Solid,
            corner_radii: Corners::all(AbsoluteLength::Pixels(Pixels::ZERO)),
            box_shadow: Vec::new(),
            text: TextStyleRefinement::default(),
            opacity: None,
            mouse_cursor: None,
            debug: false,
            restrict_scroll_to_axis: false,
        }
    }
}

/// Sparse style refinement applied via [`Styled`] methods and [`AnyView::cached`](crate::view::AnyView::cached).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StyleRefinement {
    /// Layout display mode override.
    pub display: Option<Display>,
    /// Visibility override.
    pub visibility: Option<Visibility>,
    /// Overflow overrides.
    pub overflow: Point<Option<Overflow>>,
    /// Scrollbar width override.
    pub scrollbar_width: Option<AbsoluteLength>,
    /// Position override.
    pub position: Option<Position>,
    /// Inset overrides.
    pub inset: Edges<Option<Length>>,
    /// Margin overrides.
    pub margin: Edges<Option<Length>>,
    /// Padding overrides.
    pub padding: Edges<Option<DefiniteLength>>,
    /// Border width overrides.
    pub border_widths: Edges<Option<AbsoluteLength>>,
    /// Size overrides.
    pub size: Size<Option<Length>>,
    /// Min-size overrides.
    pub min_size: Size<Option<Length>>,
    /// Max-size overrides.
    pub max_size: Size<Option<Length>>,
    /// Aspect ratio override.
    pub aspect_ratio: Option<f32>,
    /// Gap overrides.
    pub gap: Size<Option<DefiniteLength>>,
    /// `align-items` override.
    pub align_items: Option<AlignItems>,
    /// `align-self` override.
    pub align_self: Option<AlignSelf>,
    /// `align-content` override.
    pub align_content: Option<AlignContent>,
    /// `justify-content` override.
    pub justify_content: Option<JustifyContent>,
    /// `flex-direction` override.
    pub flex_direction: Option<FlexDirection>,
    /// `flex-wrap` override.
    pub flex_wrap: Option<FlexWrap>,
    /// `flex-basis` override.
    pub flex_basis: Option<Length>,
    /// `flex-grow` override.
    pub flex_grow: Option<f32>,
    /// `flex-shrink` override.
    pub flex_shrink: Option<f32>,
    /// Grid column count override.
    pub grid_cols: Option<u16>,
    /// Grid row count override.
    pub grid_rows: Option<u16>,
    /// Grid child location override.
    pub grid_location: Option<GridLocation>,
    /// Background fill override.
    pub background: Option<Fill>,
    /// Border color override.
    pub border_color: Option<Hsla>,
    /// Border style override.
    pub border_style: Option<BorderStyle>,
    /// Corner radius overrides.
    pub corner_radii: Corners<Option<AbsoluteLength>>,
    /// Box shadows override.
    pub box_shadow: Option<Vec<BoxShadow>>,
    /// Sparse text style overrides (public for direct access by consumers).
    pub text: Option<TextStyleRefinement>,
    /// Opacity override.
    pub opacity: Option<f32>,
    /// Cursor style override.
    pub mouse_cursor: Option<CursorStyle>,
    /// Debug flag override.
    pub debug: Option<bool>,
    /// Axis-restricted scroll flag override.
    pub restrict_scroll_to_axis: Option<bool>,
}

fn refine_edges<T: Clone>(target: &mut Edges<T>, src: &Edges<Option<T>>) {
    if let Some(v) = &src.top {
        target.top = v.clone();
    }
    if let Some(v) = &src.right {
        target.right = v.clone();
    }
    if let Some(v) = &src.bottom {
        target.bottom = v.clone();
    }
    if let Some(v) = &src.left {
        target.left = v.clone();
    }
}

fn refine_opt_edges<T: Clone>(target: &mut Edges<Option<T>>, src: &Edges<Option<T>>) {
    if src.top.is_some() {
        target.top = src.top.clone();
    }
    if src.right.is_some() {
        target.right = src.right.clone();
    }
    if src.bottom.is_some() {
        target.bottom = src.bottom.clone();
    }
    if src.left.is_some() {
        target.left = src.left.clone();
    }
}

fn refine_corners<T: Clone>(target: &mut Corners<T>, src: &Corners<Option<T>>) {
    if let Some(v) = &src.top_left {
        target.top_left = v.clone();
    }
    if let Some(v) = &src.top_right {
        target.top_right = v.clone();
    }
    if let Some(v) = &src.bottom_right {
        target.bottom_right = v.clone();
    }
    if let Some(v) = &src.bottom_left {
        target.bottom_left = v.clone();
    }
}

fn refine_opt_corners<T: Clone>(target: &mut Corners<Option<T>>, src: &Corners<Option<T>>) {
    if src.top_left.is_some() {
        target.top_left = src.top_left.clone();
    }
    if src.top_right.is_some() {
        target.top_right = src.top_right.clone();
    }
    if src.bottom_right.is_some() {
        target.bottom_right = src.bottom_right.clone();
    }
    if src.bottom_left.is_some() {
        target.bottom_left = src.bottom_left.clone();
    }
}

impl Refineable for Style {
    type Refinement = StyleRefinement;

    fn refine(&mut self, r: &Self::Refinement) {
        if let Some(v) = r.display {
            self.display = v;
        }
        if let Some(v) = r.visibility {
            self.visibility = v;
        }
        if let Some(v) = r.overflow.x {
            self.overflow.x = v;
        }
        if let Some(v) = r.overflow.y {
            self.overflow.y = v;
        }
        if let Some(v) = r.scrollbar_width {
            self.scrollbar_width = v;
        }
        if let Some(v) = r.position {
            self.position = v;
        }
        refine_edges(&mut self.inset, &r.inset);
        refine_edges(&mut self.margin, &r.margin);
        refine_edges(&mut self.padding, &r.padding);
        refine_edges(&mut self.border_widths, &r.border_widths);
        if let Some(v) = r.size.width {
            self.size.width = v;
        }
        if let Some(v) = r.size.height {
            self.size.height = v;
        }
        if let Some(v) = r.min_size.width {
            self.min_size.width = v;
        }
        if let Some(v) = r.min_size.height {
            self.min_size.height = v;
        }
        if let Some(v) = r.max_size.width {
            self.max_size.width = v;
        }
        if let Some(v) = r.max_size.height {
            self.max_size.height = v;
        }
        if let Some(v) = r.aspect_ratio {
            self.aspect_ratio = Some(v);
        }
        if let Some(v) = r.gap.width {
            self.gap.width = v;
        }
        if let Some(v) = r.gap.height {
            self.gap.height = v;
        }
        if r.align_items.is_some() {
            self.align_items = r.align_items;
        }
        if r.align_self.is_some() {
            self.align_self = r.align_self;
        }
        if r.align_content.is_some() {
            self.align_content = r.align_content;
        }
        if r.justify_content.is_some() {
            self.justify_content = r.justify_content;
        }
        if let Some(v) = r.flex_direction {
            self.flex_direction = v;
        }
        if let Some(v) = r.flex_wrap {
            self.flex_wrap = v;
        }
        if let Some(v) = r.flex_basis {
            self.flex_basis = v;
        }
        if let Some(v) = r.flex_grow {
            self.flex_grow = v;
        }
        if let Some(v) = r.flex_shrink {
            self.flex_shrink = v;
        }
        if r.grid_cols.is_some() {
            self.grid_cols = r.grid_cols;
        }
        if r.grid_rows.is_some() {
            self.grid_rows = r.grid_rows;
        }
        if let Some(loc) = &r.grid_location {
            self.grid_location = Some(loc.clone());
        }
        if let Some(bg) = &r.background {
            self.background = Some(bg.clone());
        }
        if let Some(bc) = r.border_color {
            self.border_color = Some(bc);
        }
        if let Some(bs) = r.border_style {
            self.border_style = bs;
        }
        refine_corners(&mut self.corner_radii, &r.corner_radii);
        if let Some(shadows) = &r.box_shadow {
            self.box_shadow.clone_from(shadows);
        }
        if let Some(text) = &r.text {
            self.text.refine(text);
        }
        if r.opacity.is_some() {
            self.opacity = r.opacity;
        }
        if r.mouse_cursor.is_some() {
            self.mouse_cursor = r.mouse_cursor;
        }
        if let Some(d) = r.debug {
            self.debug = d;
        }
        if let Some(rs) = r.restrict_scroll_to_axis {
            self.restrict_scroll_to_axis = rs;
        }
    }
}

impl Refineable for StyleRefinement {
    type Refinement = StyleRefinement;

    fn refine(&mut self, r: &Self::Refinement) {
        if r.display.is_some() {
            self.display = r.display;
        }
        if r.visibility.is_some() {
            self.visibility = r.visibility;
        }
        if r.overflow.x.is_some() {
            self.overflow.x = r.overflow.x;
        }
        if r.overflow.y.is_some() {
            self.overflow.y = r.overflow.y;
        }
        if r.scrollbar_width.is_some() {
            self.scrollbar_width = r.scrollbar_width;
        }
        if r.position.is_some() {
            self.position = r.position;
        }
        refine_opt_edges(&mut self.inset, &r.inset);
        refine_opt_edges(&mut self.margin, &r.margin);
        refine_opt_edges(&mut self.padding, &r.padding);
        refine_opt_edges(&mut self.border_widths, &r.border_widths);
        if r.size.width.is_some() {
            self.size.width = r.size.width;
        }
        if r.size.height.is_some() {
            self.size.height = r.size.height;
        }
        if r.min_size.width.is_some() {
            self.min_size.width = r.min_size.width;
        }
        if r.min_size.height.is_some() {
            self.min_size.height = r.min_size.height;
        }
        if r.max_size.width.is_some() {
            self.max_size.width = r.max_size.width;
        }
        if r.max_size.height.is_some() {
            self.max_size.height = r.max_size.height;
        }
        if r.aspect_ratio.is_some() {
            self.aspect_ratio = r.aspect_ratio;
        }
        if r.gap.width.is_some() {
            self.gap.width = r.gap.width;
        }
        if r.gap.height.is_some() {
            self.gap.height = r.gap.height;
        }
        if r.align_items.is_some() {
            self.align_items = r.align_items;
        }
        if r.align_self.is_some() {
            self.align_self = r.align_self;
        }
        if r.align_content.is_some() {
            self.align_content = r.align_content;
        }
        if r.justify_content.is_some() {
            self.justify_content = r.justify_content;
        }
        if r.flex_direction.is_some() {
            self.flex_direction = r.flex_direction;
        }
        if r.flex_wrap.is_some() {
            self.flex_wrap = r.flex_wrap;
        }
        if r.flex_basis.is_some() {
            self.flex_basis = r.flex_basis;
        }
        if r.flex_grow.is_some() {
            self.flex_grow = r.flex_grow;
        }
        if r.flex_shrink.is_some() {
            self.flex_shrink = r.flex_shrink;
        }
        if r.grid_cols.is_some() {
            self.grid_cols = r.grid_cols;
        }
        if r.grid_rows.is_some() {
            self.grid_rows = r.grid_rows;
        }
        if r.grid_location.is_some() {
            self.grid_location = r.grid_location.clone();
        }
        if r.background.is_some() {
            self.background = r.background.clone();
        }
        if r.border_color.is_some() {
            self.border_color = r.border_color;
        }
        if r.border_style.is_some() {
            self.border_style = r.border_style;
        }
        refine_opt_corners(&mut self.corner_radii, &r.corner_radii);
        if r.box_shadow.is_some() {
            self.box_shadow = r.box_shadow.clone();
        }
        if let Some(src_text) = &r.text {
            self.text_style().refine(src_text);
        }
        if r.opacity.is_some() {
            self.opacity = r.opacity;
        }
        if r.mouse_cursor.is_some() {
            self.mouse_cursor = r.mouse_cursor;
        }
        if r.debug.is_some() {
            self.debug = r.debug;
        }
        if r.restrict_scroll_to_axis.is_some() {
            self.restrict_scroll_to_axis = r.restrict_scroll_to_axis;
        }
    }
}

impl StyleRefinement {
    /// Applies `then` to `self` when `condition` is `true`.
    pub fn when(self, condition: bool, then: impl FnOnce(Self) -> Self) -> Self {
        if condition { then(self) } else { self }
    }

    /// Applies `then` when `condition` is `true`, otherwise applies `else_fn`.
    pub fn when_else(
        self,
        condition: bool,
        then: impl FnOnce(Self) -> Self,
        else_fn: impl FnOnce(Self) -> Self,
    ) -> Self {
        if condition { then(self) } else { else_fn(self) }
    }

    /// Applies `then` with the unwrapped value when `option` is `Some`.
    pub fn when_some<T>(self, option: Option<T>, then: impl FnOnce(Self, T) -> Self) -> Self {
        match option {
            Some(value) => then(self, value),
            None => self,
        }
    }

    /// Applies `then` when `option` is `None`.
    pub fn when_none<T>(self, option: &Option<T>, then: impl FnOnce(Self) -> Self) -> Self {
        match option {
            Some(_) => self,
            None => then(self),
        }
    }
}

impl StyleRefinement {
    /// Returns a mutable reference to `self.text`, initializing it if `None`.
    pub fn text_style(&mut self) -> &mut TextStyleRefinement {
        self.text.get_or_insert_with(TextStyleRefinement::default)
    }
}

impl Style {
    /// Returns `true` if `self.visibility == Visibility::Visible` and `self.display != Display::None`.
    pub fn is_visible(&self) -> bool {
        self.visibility == Visibility::Visible && self.display != Display::None
    }

    /// Returns resolved background [`Background`], if any.
    pub fn background_color(&self) -> Option<Background> {
        self.background.as_ref().and_then(Fill::color)
    }

    /// Resolves `self` into a `taffy::Style` scaled by `scale_factor`.
    pub fn to_taffy(&self, rem_size: Pixels, scale_factor: f32) -> taffy::Style {
        use taffy::prelude::TaffyAuto as _;
        let abs_to_lp = |len: AbsoluteLength| {
            taffy::LengthPercentage::length(len.to_pixels(rem_size).0 * scale_factor)
        };
        let def_to_lp = |len: DefiniteLength| match len {
            DefiniteLength::Absolute(abs) => abs_to_lp(abs),
            DefiniteLength::Fraction(frac) => taffy::LengthPercentage::percent(frac),
        };
        let len_to_lpa = |len: Length| match len {
            Length::Auto => taffy::LengthPercentageAuto::AUTO,
            Length::Definite(DefiniteLength::Absolute(abs)) => {
                taffy::LengthPercentageAuto::length(abs.to_pixels(rem_size).0 * scale_factor)
            }
            Length::Definite(DefiniteLength::Fraction(frac)) => {
                taffy::LengthPercentageAuto::percent(frac)
            }
        };
        let len_to_dim = |len: Length| match len {
            Length::Auto => taffy::Dimension::AUTO,
            Length::Definite(DefiniteLength::Absolute(abs)) => {
                taffy::Dimension::length(abs.to_pixels(rem_size).0 * scale_factor)
            }
            Length::Definite(DefiniteLength::Fraction(frac)) => taffy::Dimension::percent(frac),
        };

        let mut style = taffy::Style {
            display: self.display.into(),
            overflow: taffy::Point {
                x: self.overflow.x.into(),
                y: self.overflow.y.into(),
            },
            scrollbar_width: self.scrollbar_width.to_pixels(rem_size).0 * scale_factor,
            position: self.position.into(),
            inset: taffy::Rect {
                left: len_to_lpa(self.inset.left),
                right: len_to_lpa(self.inset.right),
                top: len_to_lpa(self.inset.top),
                bottom: len_to_lpa(self.inset.bottom),
            },
            margin: taffy::Rect {
                left: len_to_lpa(self.margin.left),
                right: len_to_lpa(self.margin.right),
                top: len_to_lpa(self.margin.top),
                bottom: len_to_lpa(self.margin.bottom),
            },
            padding: taffy::Rect {
                left: def_to_lp(self.padding.left),
                right: def_to_lp(self.padding.right),
                top: def_to_lp(self.padding.top),
                bottom: def_to_lp(self.padding.bottom),
            },
            border: taffy::Rect {
                left: abs_to_lp(self.border_widths.left),
                right: abs_to_lp(self.border_widths.right),
                top: abs_to_lp(self.border_widths.top),
                bottom: abs_to_lp(self.border_widths.bottom),
            },
            size: taffy::Size {
                width: len_to_dim(self.size.width),
                height: len_to_dim(self.size.height),
            },
            min_size: taffy::Size {
                width: len_to_dim(self.min_size.width),
                height: len_to_dim(self.min_size.height),
            },
            max_size: taffy::Size {
                width: len_to_dim(self.max_size.width),
                height: len_to_dim(self.max_size.height),
            },
            aspect_ratio: self.aspect_ratio,
            gap: taffy::Size {
                width: def_to_lp(self.gap.width),
                height: def_to_lp(self.gap.height),
            },
            align_items: self.align_items.map(Into::into),
            align_self: self.align_self.map(Into::into),
            align_content: self.align_content.map(Into::into),
            justify_content: self.justify_content.map(Into::into),
            flex_direction: self.flex_direction.into(),
            flex_wrap: self.flex_wrap.into(),
            flex_basis: len_to_dim(self.flex_basis),
            flex_grow: self.flex_grow,
            flex_shrink: self.flex_shrink,
            ..taffy::Style::DEFAULT
        };

        if let Some(cols) = self.grid_cols {
            style.grid_template_columns = taffy::style_helpers::evenly_sized_tracks(cols);
        }
        if let Some(rows) = self.grid_rows {
            style.grid_template_rows = taffy::style_helpers::evenly_sized_tracks(rows);
        }
        if let Some(loc) = &self.grid_location {
            style.grid_row = taffy::Line {
                start: loc.row.start.into(),
                end: loc.row.end.into(),
            };
            style.grid_column = taffy::Line {
                start: loc.column.start.into(),
                end: loc.column.end.into(),
            };
        }

        style
    }

    /// Paints this element's shadows, background fill, and borders within `bounds`.
    pub fn paint(
        &self,
        bounds: Bounds<Pixels>,
        window: &mut crate::window::Window,
        cx: &mut crate::app::App,
        paint_children: impl FnOnce(&mut crate::window::Window, &mut crate::app::App),
    ) {
        let rem_size = window.rem_size();
        let corner_radii = self
            .corner_radii
            .to_pixels(rem_size)
            .clamp_radii_for_quad_size(bounds.size);
        let border_widths = self.border_widths.to_pixels(rem_size);

        window.with_element_opacity(self.opacity, |window| {
            let effective_opacity = window.element_opacity();
            if self.is_visible() && effective_opacity > 0.0 {
                if !self.box_shadow.is_empty() {
                    window.paint_shadows(bounds, corner_radii, &self.box_shadow);
                }
                let bg = self
                    .background
                    .as_ref()
                    .and_then(Fill::color)
                    .unwrap_or_else(|| crate::geometry::transparent_black().into());
                let border_color = self
                    .border_color
                    .unwrap_or_else(crate::geometry::transparent_black);
                let has_border = border_widths.any(|w| w.0 > 0.0) && !border_color.is_transparent();
                if !bg.is_transparent() || has_border {
                    window.paint_quad(crate::geometry::quad(
                        bounds,
                        corner_radii,
                        bg,
                        border_widths,
                        border_color,
                        self.border_style,
                    ));
                }
            }

            let clip_content = matches!(
                self.overflow.x,
                Overflow::Clip | Overflow::Hidden | Overflow::Scroll
            ) || matches!(
                self.overflow.y,
                Overflow::Clip | Overflow::Hidden | Overflow::Scroll
            );

            let text_refinement = self.text.clone();
            window.with_text_style(Some(text_refinement), |window| {
                if clip_content {
                    let clip_bounds = bounds.inset(border_widths);
                    window.with_content_mask(
                        Some(crate::geometry::ContentMask {
                            bounds: clip_bounds,
                        }),
                        |window| paint_children(window, cx),
                    );
                } else {
                    paint_children(window, cx);
                }
            });
        });
    }
}

macro_rules! spaced_style_methods {
    ($setter:ident, [$(($fn_name:ident, $quarters:expr)),* $(,)?]) => {
        $(
            #[doc = concat!("Sets `", stringify!($setter), "` to `", stringify!($quarters), "/4 rem`.")]
            fn $fn_name(self) -> Self {
                self.$setter(rems($quarters / 4.0))
            }
        )*
    };
}

macro_rules! border_width_methods {
    ($setter:ident, [$(($fn_name:ident, $px_val:expr)),* $(,)?]) => {
        $(
            #[doc = concat!("Sets `", stringify!($setter), "` width to `", stringify!($px_val), "px`.")]
            fn $fn_name(self) -> Self {
                self.$setter(px($px_val))
            }
        )*
    };
}

/// Trait implemented by elements whose visual and layout style can be mutated via Tailwind-like methods.
pub trait Styled: Sized {
    /// Returns a mutable reference to the element's [`StyleRefinement`].
    fn style(&mut self) -> &mut StyleRefinement;

    /// Merges another [`StyleRefinement`] into `self`.
    fn refine_style(mut self, style: &StyleRefinement) -> Self {
        self.style().refine(style);
        self
    }

    // --- Display & Positioning ---

    /// Sets `display: flex`.
    fn flex(mut self) -> Self {
        self.style().display = Some(Display::Flex);
        self
    }

    /// Sets `display: block`.
    fn block(mut self) -> Self {
        self.style().display = Some(Display::Block);
        self
    }

    /// Sets `display: grid`.
    fn grid(mut self) -> Self {
        self.style().display = Some(Display::Grid);
        self
    }

    /// Sets `display: none`.
    fn hidden(mut self) -> Self {
        self.style().display = Some(Display::None);
        self
    }

    /// Sets `visibility: visible`.
    fn visible(mut self) -> Self {
        self.style().visibility = Some(Visibility::Visible);
        self
    }

    /// Sets `visibility: hidden`.
    fn invisible(mut self) -> Self {
        self.style().visibility = Some(Visibility::Hidden);
        self
    }

    /// Sets `position: relative`.
    fn relative(mut self) -> Self {
        self.style().position = Some(Position::Relative);
        self
    }

    /// Sets `position: absolute`.
    fn absolute(mut self) -> Self {
        self.style().position = Some(Position::Absolute);
        self
    }

    /// Sets `flex-direction: column`.
    fn flex_col(mut self) -> Self {
        self.style().flex_direction = Some(FlexDirection::Column);
        self
    }

    /// Sets `flex-direction: column-reverse`.
    fn flex_col_reverse(mut self) -> Self {
        self.style().flex_direction = Some(FlexDirection::ColumnReverse);
        self
    }

    /// Sets `flex-direction: row`.
    fn flex_row(mut self) -> Self {
        self.style().flex_direction = Some(FlexDirection::Row);
        self
    }

    /// Sets `flex-direction: row-reverse`.
    fn flex_row_reverse(mut self) -> Self {
        self.style().flex_direction = Some(FlexDirection::RowReverse);
        self
    }

    /// Sets `flex: 1 1 0%`.
    fn flex_1(mut self) -> Self {
        let s = self.style();
        s.flex_grow = Some(1.0);
        s.flex_shrink = Some(1.0);
        s.flex_basis = Some(Length::Definite(DefiniteLength::Absolute(
            AbsoluteLength::Pixels(Pixels::ZERO),
        )));
        self
    }

    /// Sets `flex: 1 1 auto`.
    fn flex_auto(mut self) -> Self {
        let s = self.style();
        s.flex_grow = Some(1.0);
        s.flex_shrink = Some(1.0);
        s.flex_basis = Some(Length::Auto);
        self
    }

    /// Sets `flex: 0 1 auto`.
    fn flex_initial(mut self) -> Self {
        let s = self.style();
        s.flex_grow = Some(0.0);
        s.flex_shrink = Some(1.0);
        s.flex_basis = Some(Length::Auto);
        self
    }

    /// Sets `flex: none` (`0 0 auto`).
    fn flex_none(mut self) -> Self {
        let s = self.style();
        s.flex_grow = Some(0.0);
        s.flex_shrink = Some(0.0);
        s.flex_basis = Some(Length::Auto);
        self
    }

    /// Sets `flex-grow: 1`.
    fn flex_grow(mut self) -> Self {
        self.style().flex_grow = Some(1.0);
        self
    }

    /// Sets `flex-grow: 0`.
    fn flex_grow_0(mut self) -> Self {
        self.style().flex_grow = Some(0.0);
        self
    }

    /// Sets `flex-shrink: 1`.
    fn flex_shrink(mut self) -> Self {
        self.style().flex_shrink = Some(1.0);
        self
    }

    /// Sets `flex-shrink: 0`.
    fn flex_shrink_0(mut self) -> Self {
        self.style().flex_shrink = Some(0.0);
        self
    }

    /// Sets `flex-basis`.
    fn flex_basis(mut self, basis: impl Into<Length>) -> Self {
        self.style().flex_basis = Some(basis.into());
        self
    }

    /// Sets `flex-wrap: wrap`.
    fn flex_wrap(mut self) -> Self {
        self.style().flex_wrap = Some(FlexWrap::Wrap);
        self
    }

    /// Sets `flex-wrap: nowrap`.
    fn flex_nowrap(mut self) -> Self {
        self.style().flex_wrap = Some(FlexWrap::NoWrap);
        self
    }

    // --- Alignment ---

    /// Sets `align-items: flex-start`.
    fn items_start(mut self) -> Self {
        self.style().align_items = Some(AlignItems::FlexStart);
        self
    }

    /// Sets `align-items: center`.
    fn items_center(mut self) -> Self {
        self.style().align_items = Some(AlignItems::Center);
        self
    }

    /// Sets `align-items: flex-end`.
    fn items_end(mut self) -> Self {
        self.style().align_items = Some(AlignItems::FlexEnd);
        self
    }

    /// Sets `align-items: stretch`.
    fn items_stretch(mut self) -> Self {
        self.style().align_items = Some(AlignItems::Stretch);
        self
    }

    /// Sets `align-items: baseline`.
    fn items_baseline(mut self) -> Self {
        self.style().align_items = Some(AlignItems::Baseline);
        self
    }

    /// Sets `align-self: auto` (clears override).
    fn self_auto(mut self) -> Self {
        self.style().align_self = None;
        self
    }

    /// Sets `align-self: flex-start`.
    fn self_start(mut self) -> Self {
        self.style().align_self = Some(AlignSelf::FlexStart);
        self
    }

    /// Sets `align-self: center`.
    fn self_center(mut self) -> Self {
        self.style().align_self = Some(AlignSelf::Center);
        self
    }

    /// Sets `align-self: flex-end`.
    fn self_end(mut self) -> Self {
        self.style().align_self = Some(AlignSelf::FlexEnd);
        self
    }

    /// Sets `align-self: stretch`.
    fn self_stretch(mut self) -> Self {
        self.style().align_self = Some(AlignSelf::Stretch);
        self
    }

    /// Sets `justify-content: flex-start`.
    fn justify_start(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::FlexStart);
        self
    }

    /// Sets `justify-content: center`.
    fn justify_center(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::Center);
        self
    }

    /// Sets `justify-content: flex-end`.
    fn justify_end(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::FlexEnd);
        self
    }

    /// Sets `justify-content: space-between`.
    fn justify_between(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::SpaceBetween);
        self
    }

    /// Sets `justify-content: space-around`.
    fn justify_around(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::SpaceAround);
        self
    }

    /// Sets `justify-content: space-evenly`.
    fn justify_evenly(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::SpaceEvenly);
        self
    }

    /// Sets `align-content: flex-start`.
    fn content_start(mut self) -> Self {
        self.style().align_content = Some(AlignContent::FlexStart);
        self
    }

    /// Sets `align-content: center`.
    fn content_center(mut self) -> Self {
        self.style().align_content = Some(AlignContent::Center);
        self
    }

    /// Sets `align-content: flex-end`.
    fn content_end(mut self) -> Self {
        self.style().align_content = Some(AlignContent::FlexEnd);
        self
    }

    /// Sets `align-content: space-between`.
    fn content_between(mut self) -> Self {
        self.style().align_content = Some(AlignContent::SpaceBetween);
        self
    }

    /// Sets `align-content: space-around`.
    fn content_around(mut self) -> Self {
        self.style().align_content = Some(AlignContent::SpaceAround);
        self
    }

    /// Sets `align-content: stretch`.
    fn content_stretch(mut self) -> Self {
        self.style().align_content = Some(AlignContent::Stretch);
        self
    }

    // --- Overflow ---

    /// Sets `overflow: hidden` on both axes.
    fn overflow_hidden(mut self) -> Self {
        let s = self.style();
        s.overflow.x = Some(Overflow::Hidden);
        s.overflow.y = Some(Overflow::Hidden);
        self
    }

    /// Sets `overflow-x: hidden`.
    fn overflow_x_hidden(mut self) -> Self {
        self.style().overflow.x = Some(Overflow::Hidden);
        self
    }

    /// Sets `overflow-y: hidden`.
    fn overflow_y_hidden(mut self) -> Self {
        self.style().overflow.y = Some(Overflow::Hidden);
        self
    }

    /// Sets `overflow: scroll` on both axes.
    fn overflow_scroll(mut self) -> Self {
        let s = self.style();
        s.overflow.x = Some(Overflow::Scroll);
        s.overflow.y = Some(Overflow::Scroll);
        self
    }

    /// Sets `overflow-x: scroll`.
    fn overflow_x_scroll(mut self) -> Self {
        self.style().overflow.x = Some(Overflow::Scroll);
        self
    }

    /// Sets `overflow-y: scroll`.
    fn overflow_y_scroll(mut self) -> Self {
        self.style().overflow.y = Some(Overflow::Scroll);
        self
    }

    /// Sets `overflow: visible` on both axes.
    fn overflow_visible(mut self) -> Self {
        let s = self.style();
        s.overflow.x = Some(Overflow::Visible);
        s.overflow.y = Some(Overflow::Visible);
        self
    }

    /// Sets `overflow: clip` on both axes.
    fn overflow_clip(mut self) -> Self {
        let s = self.style();
        s.overflow.x = Some(Overflow::Clip);
        s.overflow.y = Some(Overflow::Clip);
        self
    }

    /// Sets `overflow-x: clip`.
    fn overflow_x_clip(mut self) -> Self {
        self.style().overflow.x = Some(Overflow::Clip);
        self
    }

    /// Sets `overflow-y: clip`.
    fn overflow_y_clip(mut self) -> Self {
        self.style().overflow.y = Some(Overflow::Clip);
        self
    }

    // --- Inset / Position Offsets ---

    /// Sets `left`.
    fn left(mut self, left: impl Into<Length>) -> Self {
        self.style().inset.left = Some(left.into());
        self
    }

    /// Sets `right`.
    fn right(mut self, right: impl Into<Length>) -> Self {
        self.style().inset.right = Some(right.into());
        self
    }

    /// Sets `top`.
    fn top(mut self, top: impl Into<Length>) -> Self {
        self.style().inset.top = Some(top.into());
        self
    }

    /// Sets `bottom`.
    fn bottom(mut self, bottom: impl Into<Length>) -> Self {
        self.style().inset.bottom = Some(bottom.into());
        self
    }

    /// Sets all four inset edges to `inset`.
    fn inset(mut self, inset: impl Into<Length>) -> Self {
        let len = inset.into();
        let s = self.style();
        s.inset.top = Some(len);
        s.inset.right = Some(len);
        s.inset.bottom = Some(len);
        s.inset.left = Some(len);
        self
    }

    /// Sets `inset: 0px`.
    fn inset_0(self) -> Self {
        self.inset(Pixels::ZERO)
    }

    /// Sets `left: 0px`.
    fn left_0(self) -> Self {
        self.left(Pixels::ZERO)
    }

    /// Sets `right: 0px`.
    fn right_0(self) -> Self {
        self.right(Pixels::ZERO)
    }

    /// Sets `top: 0px`.
    fn top_0(self) -> Self {
        self.top(Pixels::ZERO)
    }

    /// Sets `bottom: 0px`.
    fn bottom_0(self) -> Self {
        self.bottom(Pixels::ZERO)
    }

    // --- Sizing ---

    /// Sets width.
    fn w(mut self, width: impl Into<Length>) -> Self {
        self.style().size.width = Some(width.into());
        self
    }

    /// Sets height.
    fn h(mut self, height: impl Into<Length>) -> Self {
        self.style().size.height = Some(height.into());
        self
    }

    /// Sets both width and height.
    fn size(mut self, length: impl Into<Length>) -> Self {
        let len = length.into();
        let s = self.style();
        s.size.width = Some(len);
        s.size.height = Some(len);
        self
    }

    /// Sets `width: 100%`.
    fn w_full(self) -> Self {
        self.w(crate::geometry::relative(1.0))
    }

    /// Sets `height: 100%`.
    fn h_full(self) -> Self {
        self.h(crate::geometry::relative(1.0))
    }

    /// Sets `width: 100%; height: 100%`.
    fn size_full(self) -> Self {
        self.size(crate::geometry::relative(1.0))
    }

    /// Sets `width: auto`.
    fn w_auto(self) -> Self {
        self.w(Length::Auto)
    }

    /// Sets `height: auto`.
    fn h_auto(self) -> Self {
        self.h(Length::Auto)
    }

    /// Sets minimum width.
    fn min_w(mut self, width: impl Into<Length>) -> Self {
        self.style().min_size.width = Some(width.into());
        self
    }

    /// Sets minimum height.
    fn min_h(mut self, height: impl Into<Length>) -> Self {
        self.style().min_size.height = Some(height.into());
        self
    }

    /// Sets `min-width: 0px`.
    fn min_w_0(self) -> Self {
        self.min_w(Pixels::ZERO)
    }

    /// Sets `min-height: 0px`.
    fn min_h_0(self) -> Self {
        self.min_h(Pixels::ZERO)
    }

    /// Sets `min-width: 100%`.
    fn min_w_full(self) -> Self {
        self.min_w(crate::geometry::relative(1.0))
    }

    /// Sets `min-height: 100%`.
    fn min_h_full(self) -> Self {
        self.min_h(crate::geometry::relative(1.0))
    }

    /// Sets maximum width.
    fn max_w(mut self, width: impl Into<Length>) -> Self {
        self.style().max_size.width = Some(width.into());
        self
    }

    /// Sets maximum height.
    fn max_h(mut self, height: impl Into<Length>) -> Self {
        self.style().max_size.height = Some(height.into());
        self
    }

    /// Sets `max-width: 100%`.
    fn max_w_full(self) -> Self {
        self.max_w(crate::geometry::relative(1.0))
    }

    /// Sets `max-height: 100%`.
    fn max_h_full(self) -> Self {
        self.max_h(crate::geometry::relative(1.0))
    }

    /// Sets preferred aspect ratio (`width / height`).
    fn aspect_ratio(mut self, ratio: f32) -> Self {
        self.style().aspect_ratio = Some(ratio);
        self
    }

    // --- Padding & Margin & Gap ---

    /// Sets padding on all four sides.
    fn p(mut self, padding: impl Into<DefiniteLength>) -> Self {
        let len = padding.into();
        let s = self.style();
        s.padding.top = Some(len);
        s.padding.right = Some(len);
        s.padding.bottom = Some(len);
        s.padding.left = Some(len);
        self
    }

    /// Sets horizontal padding (`left` and `right`).
    fn px(mut self, padding: impl Into<DefiniteLength>) -> Self {
        let len = padding.into();
        let s = self.style();
        s.padding.left = Some(len);
        s.padding.right = Some(len);
        self
    }

    /// Sets vertical padding (`top` and `bottom`).
    fn py(mut self, padding: impl Into<DefiniteLength>) -> Self {
        let len = padding.into();
        let s = self.style();
        s.padding.top = Some(len);
        s.padding.bottom = Some(len);
        self
    }

    /// Sets top padding.
    fn pt(mut self, padding: impl Into<DefiniteLength>) -> Self {
        self.style().padding.top = Some(padding.into());
        self
    }

    /// Sets bottom padding.
    fn pb(mut self, padding: impl Into<DefiniteLength>) -> Self {
        self.style().padding.bottom = Some(padding.into());
        self
    }

    /// Sets left padding.
    fn pl(mut self, padding: impl Into<DefiniteLength>) -> Self {
        self.style().padding.left = Some(padding.into());
        self
    }

    /// Sets right padding.
    fn pr(mut self, padding: impl Into<DefiniteLength>) -> Self {
        self.style().padding.right = Some(padding.into());
        self
    }

    /// Sets margin on all four sides.
    fn m(mut self, margin: impl Into<Length>) -> Self {
        let len = margin.into();
        let s = self.style();
        s.margin.top = Some(len);
        s.margin.right = Some(len);
        s.margin.bottom = Some(len);
        s.margin.left = Some(len);
        self
    }

    /// Sets horizontal margin (`left` and `right`).
    fn mx(mut self, margin: impl Into<Length>) -> Self {
        let len = margin.into();
        let s = self.style();
        s.margin.left = Some(len);
        s.margin.right = Some(len);
        self
    }

    /// Sets vertical margin (`top` and `bottom`).
    fn my(mut self, margin: impl Into<Length>) -> Self {
        let len = margin.into();
        let s = self.style();
        s.margin.top = Some(len);
        s.margin.bottom = Some(len);
        self
    }

    /// Sets top margin.
    fn mt(mut self, margin: impl Into<Length>) -> Self {
        self.style().margin.top = Some(margin.into());
        self
    }

    /// Sets bottom margin.
    fn mb(mut self, margin: impl Into<Length>) -> Self {
        self.style().margin.bottom = Some(margin.into());
        self
    }

    /// Sets left margin.
    fn ml(mut self, margin: impl Into<Length>) -> Self {
        self.style().margin.left = Some(margin.into());
        self
    }

    /// Sets right margin.
    fn mr(mut self, margin: impl Into<Length>) -> Self {
        self.style().margin.right = Some(margin.into());
        self
    }

    /// Sets both row and column gaps.
    fn gap(mut self, gap: impl Into<DefiniteLength>) -> Self {
        let len = gap.into();
        let s = self.style();
        s.gap.width = Some(len);
        s.gap.height = Some(len);
        self
    }

    /// Sets horizontal (column) gap.
    fn gap_x(mut self, gap: impl Into<DefiniteLength>) -> Self {
        self.style().gap.width = Some(gap.into());
        self
    }

    /// Sets vertical (row) gap.
    fn gap_y(mut self, gap: impl Into<DefiniteLength>) -> Self {
        self.style().gap.height = Some(gap.into());
        self
    }

    /// Sets `margin: auto` on all four sides.
    fn m_auto(self) -> Self {
        self.m(Length::Auto)
    }

    /// Sets horizontal margin (`left` and `right`) to `auto`.
    fn mx_auto(self) -> Self {
        self.mx(Length::Auto)
    }

    /// Sets vertical margin (`top` and `bottom`) to `auto`.
    fn my_auto(self) -> Self {
        self.my(Length::Auto)
    }

    /// Sets `margin-top: auto`.
    fn mt_auto(self) -> Self {
        self.mt(Length::Auto)
    }

    /// Sets `margin-bottom: auto`.
    fn mb_auto(self) -> Self {
        self.mb(Length::Auto)
    }

    /// Sets `margin-left: auto`.
    fn ml_auto(self) -> Self {
        self.ml(Length::Auto)
    }

    /// Sets `margin-right: auto`.
    fn mr_auto(self) -> Self {
        self.mr(Length::Auto)
    }

    spaced_style_methods!(
        p,
        [
            (p_0, 0.0),
            (p_0p5, 0.5),
            (p_1, 1.0),
            (p_1p5, 1.5),
            (p_2, 2.0),
            (p_2p5, 2.5),
            (p_3, 3.0),
            (p_3p5, 3.5),
            (p_4, 4.0),
            (p_5, 5.0),
            (p_6, 6.0),
            (p_8, 8.0),
            (p_10, 10.0),
            (p_12, 12.0),
            (p_16, 16.0),
            (p_20, 20.0),
            (p_24, 24.0),
            (p_32, 32.0),
            (p_40, 40.0),
            (p_48, 48.0),
            (p_64, 64.0),
            (p_72, 72.0),
            (p_80, 80.0),
            (p_96, 96.0),
        ]
    );
    spaced_style_methods!(
        px,
        [
            (px_0, 0.0),
            (px_0p5, 0.5),
            (px_1, 1.0),
            (px_1p5, 1.5),
            (px_2, 2.0),
            (px_2p5, 2.5),
            (px_3, 3.0),
            (px_3p5, 3.5),
            (px_4, 4.0),
            (px_5, 5.0),
            (px_6, 6.0),
            (px_8, 8.0),
            (px_10, 10.0),
            (px_12, 12.0),
            (px_16, 16.0),
            (px_20, 20.0),
            (px_24, 24.0),
            (px_32, 32.0),
            (px_40, 40.0),
            (px_48, 48.0),
            (px_64, 64.0),
            (px_72, 72.0),
            (px_80, 80.0),
            (px_96, 96.0),
        ]
    );
    spaced_style_methods!(
        py,
        [
            (py_0, 0.0),
            (py_0p5, 0.5),
            (py_1, 1.0),
            (py_1p5, 1.5),
            (py_2, 2.0),
            (py_2p5, 2.5),
            (py_3, 3.0),
            (py_3p5, 3.5),
            (py_4, 4.0),
            (py_5, 5.0),
            (py_6, 6.0),
            (py_8, 8.0),
            (py_10, 10.0),
            (py_12, 12.0),
            (py_16, 16.0),
            (py_20, 20.0),
            (py_24, 24.0),
            (py_32, 32.0),
            (py_40, 40.0),
            (py_48, 48.0),
            (py_64, 64.0),
            (py_72, 72.0),
            (py_80, 80.0),
            (py_96, 96.0),
        ]
    );
    spaced_style_methods!(
        pt,
        [
            (pt_0, 0.0),
            (pt_0p5, 0.5),
            (pt_1, 1.0),
            (pt_1p5, 1.5),
            (pt_2, 2.0),
            (pt_2p5, 2.5),
            (pt_3, 3.0),
            (pt_3p5, 3.5),
            (pt_4, 4.0),
            (pt_5, 5.0),
            (pt_6, 6.0),
            (pt_8, 8.0),
            (pt_10, 10.0),
            (pt_12, 12.0),
            (pt_16, 16.0),
            (pt_20, 20.0),
            (pt_24, 24.0),
            (pt_32, 32.0),
            (pt_40, 40.0),
            (pt_48, 48.0),
            (pt_64, 64.0),
            (pt_72, 72.0),
            (pt_80, 80.0),
            (pt_96, 96.0),
        ]
    );
    spaced_style_methods!(
        pb,
        [
            (pb_0, 0.0),
            (pb_0p5, 0.5),
            (pb_1, 1.0),
            (pb_1p5, 1.5),
            (pb_2, 2.0),
            (pb_2p5, 2.5),
            (pb_3, 3.0),
            (pb_3p5, 3.5),
            (pb_4, 4.0),
            (pb_5, 5.0),
            (pb_6, 6.0),
            (pb_8, 8.0),
            (pb_10, 10.0),
            (pb_12, 12.0),
            (pb_16, 16.0),
            (pb_20, 20.0),
            (pb_24, 24.0),
            (pb_32, 32.0),
            (pb_40, 40.0),
            (pb_48, 48.0),
            (pb_64, 64.0),
            (pb_72, 72.0),
            (pb_80, 80.0),
            (pb_96, 96.0),
        ]
    );
    spaced_style_methods!(
        pl,
        [
            (pl_0, 0.0),
            (pl_0p5, 0.5),
            (pl_1, 1.0),
            (pl_1p5, 1.5),
            (pl_2, 2.0),
            (pl_2p5, 2.5),
            (pl_3, 3.0),
            (pl_3p5, 3.5),
            (pl_4, 4.0),
            (pl_5, 5.0),
            (pl_6, 6.0),
            (pl_8, 8.0),
            (pl_10, 10.0),
            (pl_12, 12.0),
            (pl_16, 16.0),
            (pl_20, 20.0),
            (pl_24, 24.0),
            (pl_32, 32.0),
            (pl_40, 40.0),
            (pl_48, 48.0),
            (pl_64, 64.0),
            (pl_72, 72.0),
            (pl_80, 80.0),
            (pl_96, 96.0),
        ]
    );
    spaced_style_methods!(
        pr,
        [
            (pr_0, 0.0),
            (pr_0p5, 0.5),
            (pr_1, 1.0),
            (pr_1p5, 1.5),
            (pr_2, 2.0),
            (pr_2p5, 2.5),
            (pr_3, 3.0),
            (pr_3p5, 3.5),
            (pr_4, 4.0),
            (pr_5, 5.0),
            (pr_6, 6.0),
            (pr_8, 8.0),
            (pr_10, 10.0),
            (pr_12, 12.0),
            (pr_16, 16.0),
            (pr_20, 20.0),
            (pr_24, 24.0),
            (pr_32, 32.0),
            (pr_40, 40.0),
            (pr_48, 48.0),
            (pr_64, 64.0),
            (pr_72, 72.0),
            (pr_80, 80.0),
            (pr_96, 96.0),
        ]
    );
    spaced_style_methods!(
        m,
        [
            (m_0, 0.0),
            (m_0p5, 0.5),
            (m_1, 1.0),
            (m_1p5, 1.5),
            (m_2, 2.0),
            (m_2p5, 2.5),
            (m_3, 3.0),
            (m_3p5, 3.5),
            (m_4, 4.0),
            (m_5, 5.0),
            (m_6, 6.0),
            (m_8, 8.0),
            (m_10, 10.0),
            (m_12, 12.0),
            (m_16, 16.0),
            (m_20, 20.0),
            (m_24, 24.0),
            (m_32, 32.0),
            (m_40, 40.0),
            (m_48, 48.0),
            (m_64, 64.0),
            (m_72, 72.0),
            (m_80, 80.0),
            (m_96, 96.0),
        ]
    );
    spaced_style_methods!(
        mx,
        [
            (mx_0, 0.0),
            (mx_0p5, 0.5),
            (mx_1, 1.0),
            (mx_1p5, 1.5),
            (mx_2, 2.0),
            (mx_2p5, 2.5),
            (mx_3, 3.0),
            (mx_3p5, 3.5),
            (mx_4, 4.0),
            (mx_5, 5.0),
            (mx_6, 6.0),
            (mx_8, 8.0),
            (mx_10, 10.0),
            (mx_12, 12.0),
            (mx_16, 16.0),
            (mx_20, 20.0),
            (mx_24, 24.0),
            (mx_32, 32.0),
            (mx_40, 40.0),
            (mx_48, 48.0),
            (mx_64, 64.0),
            (mx_72, 72.0),
            (mx_80, 80.0),
            (mx_96, 96.0),
        ]
    );
    spaced_style_methods!(
        my,
        [
            (my_0, 0.0),
            (my_0p5, 0.5),
            (my_1, 1.0),
            (my_1p5, 1.5),
            (my_2, 2.0),
            (my_2p5, 2.5),
            (my_3, 3.0),
            (my_3p5, 3.5),
            (my_4, 4.0),
            (my_5, 5.0),
            (my_6, 6.0),
            (my_8, 8.0),
            (my_10, 10.0),
            (my_12, 12.0),
            (my_16, 16.0),
            (my_20, 20.0),
            (my_24, 24.0),
            (my_32, 32.0),
            (my_40, 40.0),
            (my_48, 48.0),
            (my_64, 64.0),
            (my_72, 72.0),
            (my_80, 80.0),
            (my_96, 96.0),
        ]
    );
    spaced_style_methods!(
        mt,
        [
            (mt_0, 0.0),
            (mt_0p5, 0.5),
            (mt_1, 1.0),
            (mt_1p5, 1.5),
            (mt_2, 2.0),
            (mt_2p5, 2.5),
            (mt_3, 3.0),
            (mt_3p5, 3.5),
            (mt_4, 4.0),
            (mt_5, 5.0),
            (mt_6, 6.0),
            (mt_8, 8.0),
            (mt_10, 10.0),
            (mt_12, 12.0),
            (mt_16, 16.0),
            (mt_20, 20.0),
            (mt_24, 24.0),
            (mt_32, 32.0),
            (mt_40, 40.0),
            (mt_48, 48.0),
            (mt_64, 64.0),
            (mt_72, 72.0),
            (mt_80, 80.0),
            (mt_96, 96.0),
        ]
    );
    spaced_style_methods!(
        mb,
        [
            (mb_0, 0.0),
            (mb_0p5, 0.5),
            (mb_1, 1.0),
            (mb_1p5, 1.5),
            (mb_2, 2.0),
            (mb_2p5, 2.5),
            (mb_3, 3.0),
            (mb_3p5, 3.5),
            (mb_4, 4.0),
            (mb_5, 5.0),
            (mb_6, 6.0),
            (mb_8, 8.0),
            (mb_10, 10.0),
            (mb_12, 12.0),
            (mb_16, 16.0),
            (mb_20, 20.0),
            (mb_24, 24.0),
            (mb_32, 32.0),
            (mb_40, 40.0),
            (mb_48, 48.0),
            (mb_64, 64.0),
            (mb_72, 72.0),
            (mb_80, 80.0),
            (mb_96, 96.0),
        ]
    );
    spaced_style_methods!(
        ml,
        [
            (ml_0, 0.0),
            (ml_0p5, 0.5),
            (ml_1, 1.0),
            (ml_1p5, 1.5),
            (ml_2, 2.0),
            (ml_2p5, 2.5),
            (ml_3, 3.0),
            (ml_3p5, 3.5),
            (ml_4, 4.0),
            (ml_5, 5.0),
            (ml_6, 6.0),
            (ml_8, 8.0),
            (ml_10, 10.0),
            (ml_12, 12.0),
            (ml_16, 16.0),
            (ml_20, 20.0),
            (ml_24, 24.0),
            (ml_32, 32.0),
            (ml_40, 40.0),
            (ml_48, 48.0),
            (ml_64, 64.0),
            (ml_72, 72.0),
            (ml_80, 80.0),
            (ml_96, 96.0),
        ]
    );
    spaced_style_methods!(
        mr,
        [
            (mr_0, 0.0),
            (mr_0p5, 0.5),
            (mr_1, 1.0),
            (mr_1p5, 1.5),
            (mr_2, 2.0),
            (mr_2p5, 2.5),
            (mr_3, 3.0),
            (mr_3p5, 3.5),
            (mr_4, 4.0),
            (mr_5, 5.0),
            (mr_6, 6.0),
            (mr_8, 8.0),
            (mr_10, 10.0),
            (mr_12, 12.0),
            (mr_16, 16.0),
            (mr_20, 20.0),
            (mr_24, 24.0),
            (mr_32, 32.0),
            (mr_40, 40.0),
            (mr_48, 48.0),
            (mr_64, 64.0),
            (mr_72, 72.0),
            (mr_80, 80.0),
            (mr_96, 96.0),
        ]
    );
    spaced_style_methods!(
        gap,
        [
            (gap_0, 0.0),
            (gap_0p5, 0.5),
            (gap_1, 1.0),
            (gap_1p5, 1.5),
            (gap_2, 2.0),
            (gap_2p5, 2.5),
            (gap_3, 3.0),
            (gap_3p5, 3.5),
            (gap_4, 4.0),
            (gap_5, 5.0),
            (gap_6, 6.0),
            (gap_8, 8.0),
            (gap_10, 10.0),
            (gap_12, 12.0),
            (gap_16, 16.0),
            (gap_20, 20.0),
            (gap_24, 24.0),
            (gap_32, 32.0),
            (gap_40, 40.0),
            (gap_48, 48.0),
            (gap_64, 64.0),
            (gap_72, 72.0),
            (gap_80, 80.0),
            (gap_96, 96.0),
        ]
    );
    spaced_style_methods!(
        gap_x,
        [
            (gap_x_0, 0.0),
            (gap_x_0p5, 0.5),
            (gap_x_1, 1.0),
            (gap_x_1p5, 1.5),
            (gap_x_2, 2.0),
            (gap_x_2p5, 2.5),
            (gap_x_3, 3.0),
            (gap_x_3p5, 3.5),
            (gap_x_4, 4.0),
            (gap_x_5, 5.0),
            (gap_x_6, 6.0),
            (gap_x_8, 8.0),
            (gap_x_10, 10.0),
            (gap_x_12, 12.0),
            (gap_x_16, 16.0),
            (gap_x_20, 20.0),
            (gap_x_24, 24.0),
            (gap_x_32, 32.0),
            (gap_x_40, 40.0),
            (gap_x_48, 48.0),
            (gap_x_64, 64.0),
            (gap_x_72, 72.0),
            (gap_x_80, 80.0),
            (gap_x_96, 96.0),
        ]
    );
    spaced_style_methods!(
        gap_y,
        [
            (gap_y_0, 0.0),
            (gap_y_0p5, 0.5),
            (gap_y_1, 1.0),
            (gap_y_1p5, 1.5),
            (gap_y_2, 2.0),
            (gap_y_2p5, 2.5),
            (gap_y_3, 3.0),
            (gap_y_3p5, 3.5),
            (gap_y_4, 4.0),
            (gap_y_5, 5.0),
            (gap_y_6, 6.0),
            (gap_y_8, 8.0),
            (gap_y_10, 10.0),
            (gap_y_12, 12.0),
            (gap_y_16, 16.0),
            (gap_y_20, 20.0),
            (gap_y_24, 24.0),
            (gap_y_32, 32.0),
            (gap_y_40, 40.0),
            (gap_y_48, 48.0),
            (gap_y_64, 64.0),
            (gap_y_72, 72.0),
            (gap_y_80, 80.0),
            (gap_y_96, 96.0),
        ]
    );
    spaced_style_methods!(
        w,
        [
            (w_0, 0.0),
            (w_0p5, 0.5),
            (w_1, 1.0),
            (w_1p5, 1.5),
            (w_2, 2.0),
            (w_2p5, 2.5),
            (w_3, 3.0),
            (w_3p5, 3.5),
            (w_4, 4.0),
            (w_5, 5.0),
            (w_6, 6.0),
            (w_8, 8.0),
            (w_10, 10.0),
            (w_12, 12.0),
            (w_16, 16.0),
            (w_20, 20.0),
            (w_24, 24.0),
            (w_32, 32.0),
            (w_40, 40.0),
            (w_48, 48.0),
            (w_64, 64.0),
            (w_72, 72.0),
            (w_80, 80.0),
            (w_96, 96.0),
        ]
    );
    spaced_style_methods!(
        h,
        [
            (h_0, 0.0),
            (h_0p5, 0.5),
            (h_1, 1.0),
            (h_1p5, 1.5),
            (h_2, 2.0),
            (h_2p5, 2.5),
            (h_3, 3.0),
            (h_3p5, 3.5),
            (h_4, 4.0),
            (h_5, 5.0),
            (h_6, 6.0),
            (h_8, 8.0),
            (h_10, 10.0),
            (h_12, 12.0),
            (h_16, 16.0),
            (h_20, 20.0),
            (h_24, 24.0),
            (h_32, 32.0),
            (h_40, 40.0),
            (h_48, 48.0),
            (h_64, 64.0),
            (h_72, 72.0),
            (h_80, 80.0),
            (h_96, 96.0),
        ]
    );
    spaced_style_methods!(
        size,
        [
            (size_0, 0.0),
            (size_0p5, 0.5),
            (size_1, 1.0),
            (size_1p5, 1.5),
            (size_2, 2.0),
            (size_2p5, 2.5),
            (size_3, 3.0),
            (size_3p5, 3.5),
            (size_4, 4.0),
            (size_5, 5.0),
            (size_6, 6.0),
            (size_8, 8.0),
            (size_10, 10.0),
            (size_12, 12.0),
            (size_16, 16.0),
            (size_20, 20.0),
            (size_24, 24.0),
            (size_32, 32.0),
            (size_40, 40.0),
            (size_48, 48.0),
            (size_64, 64.0),
            (size_72, 72.0),
            (size_80, 80.0),
            (size_96, 96.0),
        ]
    );
    spaced_style_methods!(
        min_w,
        [
            (min_w_0p5, 0.5),
            (min_w_1, 1.0),
            (min_w_1p5, 1.5),
            (min_w_2, 2.0),
            (min_w_2p5, 2.5),
            (min_w_3, 3.0),
            (min_w_3p5, 3.5),
            (min_w_4, 4.0),
            (min_w_5, 5.0),
            (min_w_6, 6.0),
            (min_w_8, 8.0),
            (min_w_10, 10.0),
            (min_w_12, 12.0),
            (min_w_16, 16.0),
            (min_w_20, 20.0),
            (min_w_24, 24.0),
            (min_w_32, 32.0),
            (min_w_40, 40.0),
            (min_w_48, 48.0),
            (min_w_64, 64.0),
            (min_w_72, 72.0),
            (min_w_80, 80.0),
            (min_w_96, 96.0),
        ]
    );
    spaced_style_methods!(
        min_h,
        [
            (min_h_0p5, 0.5),
            (min_h_1, 1.0),
            (min_h_1p5, 1.5),
            (min_h_2, 2.0),
            (min_h_2p5, 2.5),
            (min_h_3, 3.0),
            (min_h_3p5, 3.5),
            (min_h_4, 4.0),
            (min_h_5, 5.0),
            (min_h_6, 6.0),
            (min_h_8, 8.0),
            (min_h_10, 10.0),
            (min_h_12, 12.0),
            (min_h_16, 16.0),
            (min_h_20, 20.0),
            (min_h_24, 24.0),
            (min_h_32, 32.0),
            (min_h_40, 40.0),
            (min_h_48, 48.0),
            (min_h_64, 64.0),
            (min_h_72, 72.0),
            (min_h_80, 80.0),
            (min_h_96, 96.0),
        ]
    );
    spaced_style_methods!(
        max_w,
        [
            (max_w_0, 0.0),
            (max_w_0p5, 0.5),
            (max_w_1, 1.0),
            (max_w_1p5, 1.5),
            (max_w_2, 2.0),
            (max_w_2p5, 2.5),
            (max_w_3, 3.0),
            (max_w_3p5, 3.5),
            (max_w_4, 4.0),
            (max_w_5, 5.0),
            (max_w_6, 6.0),
            (max_w_8, 8.0),
            (max_w_10, 10.0),
            (max_w_12, 12.0),
            (max_w_16, 16.0),
            (max_w_20, 20.0),
            (max_w_24, 24.0),
            (max_w_32, 32.0),
            (max_w_40, 40.0),
            (max_w_48, 48.0),
            (max_w_64, 64.0),
            (max_w_72, 72.0),
            (max_w_80, 80.0),
            (max_w_96, 96.0),
        ]
    );
    spaced_style_methods!(
        max_h,
        [
            (max_h_0, 0.0),
            (max_h_0p5, 0.5),
            (max_h_1, 1.0),
            (max_h_1p5, 1.5),
            (max_h_2, 2.0),
            (max_h_2p5, 2.5),
            (max_h_3, 3.0),
            (max_h_3p5, 3.5),
            (max_h_4, 4.0),
            (max_h_5, 5.0),
            (max_h_6, 6.0),
            (max_h_8, 8.0),
            (max_h_10, 10.0),
            (max_h_12, 12.0),
            (max_h_16, 16.0),
            (max_h_20, 20.0),
            (max_h_24, 24.0),
            (max_h_32, 32.0),
            (max_h_40, 40.0),
            (max_h_48, 48.0),
            (max_h_64, 64.0),
            (max_h_72, 72.0),
            (max_h_80, 80.0),
            (max_h_96, 96.0),
        ]
    );

    // --- Grid ---

    /// Sets evenly sized column tracks.
    fn grid_cols(mut self, cols: u16) -> Self {
        self.style().grid_cols = Some(cols);
        self
    }

    /// Sets evenly sized row tracks.
    fn grid_rows(mut self, rows: u16) -> Self {
        self.style().grid_rows = Some(rows);
        self
    }

    /// Sets `grid-column: span <n>`.
    fn col_span(mut self, span: u16) -> Self {
        let loc = self
            .style()
            .grid_location
            .get_or_insert_with(GridLocation::default);
        loc.column = GridPlacement::Span(span)..GridPlacement::Auto;
        self
    }

    /// Sets `grid-column: 1 / -1`.
    fn col_span_full(mut self) -> Self {
        let loc = self
            .style()
            .grid_location
            .get_or_insert_with(GridLocation::default);
        loc.column = GridPlacement::Line(1)..GridPlacement::Line(-1);
        self
    }

    /// Sets `grid-row: span <n>`.
    fn row_span(mut self, span: u16) -> Self {
        let loc = self
            .style()
            .grid_location
            .get_or_insert_with(GridLocation::default);
        loc.row = GridPlacement::Span(span)..GridPlacement::Auto;
        self
    }

    /// Sets `grid-column-start`.
    fn col_start(mut self, start: i16) -> Self {
        let loc = self
            .style()
            .grid_location
            .get_or_insert_with(GridLocation::default);
        loc.column.start = GridPlacement::Line(start);
        self
    }

    /// Sets `grid-column-end`.
    fn col_end(mut self, end: i16) -> Self {
        let loc = self
            .style()
            .grid_location
            .get_or_insert_with(GridLocation::default);
        loc.column.end = GridPlacement::Line(end);
        self
    }

    /// Sets `grid-row-start`.
    fn row_start(mut self, start: i16) -> Self {
        let loc = self
            .style()
            .grid_location
            .get_or_insert_with(GridLocation::default);
        loc.row.start = GridPlacement::Line(start);
        self
    }

    /// Sets `grid-row-end`.
    fn row_end(mut self, end: i16) -> Self {
        let loc = self
            .style()
            .grid_location
            .get_or_insert_with(GridLocation::default);
        loc.row.end = GridPlacement::Line(end);
        self
    }

    // --- Background, Borders, Radii, Shadows, Opacity, Cursor ---

    /// Sets background fill.
    fn bg(mut self, fill: impl Into<Fill>) -> Self {
        self.style().background = Some(fill.into());
        self
    }

    /// Sets border color.
    fn border_color(mut self, color: impl Into<Hsla>) -> Self {
        self.style().border_color = Some(color.into());
        self
    }

    /// Sets `border-style: dashed`.
    fn border_dashed(mut self) -> Self {
        self.style().border_style = Some(BorderStyle::Dashed);
        self
    }

    /// Sets `border-style: solid`.
    fn border_solid(mut self) -> Self {
        self.style().border_style = Some(BorderStyle::Solid);
        self
    }

    /// Sets border width on all four sides.
    fn border(mut self, width: impl Into<AbsoluteLength>) -> Self {
        let w = width.into();
        let s = self.style();
        s.border_widths.top = Some(w);
        s.border_widths.right = Some(w);
        s.border_widths.bottom = Some(w);
        s.border_widths.left = Some(w);
        self
    }

    /// Sets horizontal border widths (`left` and `right`).
    fn border_x(mut self, width: impl Into<AbsoluteLength>) -> Self {
        let w = width.into();
        let s = self.style();
        s.border_widths.left = Some(w);
        s.border_widths.right = Some(w);
        self
    }

    /// Sets vertical border widths (`top` and `bottom`).
    fn border_y(mut self, width: impl Into<AbsoluteLength>) -> Self {
        let w = width.into();
        let s = self.style();
        s.border_widths.top = Some(w);
        s.border_widths.bottom = Some(w);
        self
    }

    /// Sets top border width.
    fn border_t(mut self, width: impl Into<AbsoluteLength>) -> Self {
        self.style().border_widths.top = Some(width.into());
        self
    }

    /// Sets bottom border width.
    fn border_b(mut self, width: impl Into<AbsoluteLength>) -> Self {
        self.style().border_widths.bottom = Some(width.into());
        self
    }

    /// Sets left border width.
    fn border_l(mut self, width: impl Into<AbsoluteLength>) -> Self {
        self.style().border_widths.left = Some(width.into());
        self
    }

    /// Sets right border width.
    fn border_r(mut self, width: impl Into<AbsoluteLength>) -> Self {
        self.style().border_widths.right = Some(width.into());
        self
    }

    border_width_methods!(
        border,
        [
            (border_0, 0.0),
            (border_1, 1.0),
            (border_2, 2.0),
            (border_4, 4.0),
            (border_8, 8.0),
        ]
    );
    border_width_methods!(
        border_x,
        [
            (border_x_0, 0.0),
            (border_x_1, 1.0),
            (border_x_2, 2.0),
            (border_x_4, 4.0),
            (border_x_8, 8.0),
        ]
    );
    border_width_methods!(
        border_y,
        [
            (border_y_0, 0.0),
            (border_y_1, 1.0),
            (border_y_2, 2.0),
            (border_y_4, 4.0),
            (border_y_8, 8.0),
        ]
    );
    border_width_methods!(
        border_t,
        [
            (border_t_0, 0.0),
            (border_t_1, 1.0),
            (border_t_2, 2.0),
            (border_t_4, 4.0),
            (border_t_8, 8.0),
        ]
    );
    border_width_methods!(
        border_b,
        [
            (border_b_0, 0.0),
            (border_b_1, 1.0),
            (border_b_2, 2.0),
            (border_b_4, 4.0),
            (border_b_8, 8.0),
        ]
    );
    border_width_methods!(
        border_l,
        [
            (border_l_0, 0.0),
            (border_l_1, 1.0),
            (border_l_2, 2.0),
            (border_l_4, 4.0),
            (border_l_8, 8.0),
        ]
    );
    border_width_methods!(
        border_r,
        [
            (border_r_0, 0.0),
            (border_r_1, 1.0),
            (border_r_2, 2.0),
            (border_r_4, 4.0),
            (border_r_8, 8.0),
        ]
    );

    /// Sets corner radius on all four corners.
    fn rounded(mut self, radius: impl Into<AbsoluteLength>) -> Self {
        let r = radius.into();
        let s = self.style();
        s.corner_radii.top_left = Some(r);
        s.corner_radii.top_right = Some(r);
        s.corner_radii.bottom_right = Some(r);
        s.corner_radii.bottom_left = Some(r);
        self
    }

    /// Sets corner radii to `0px`.
    fn rounded_none(self) -> Self {
        self.rounded(Pixels::ZERO)
    }

    /// Sets small corner radii (`2px`).
    fn rounded_sm(self) -> Self {
        self.rounded(px(2.0))
    }

    /// Sets medium corner radii (`6px`).
    fn rounded_md(self) -> Self {
        self.rounded(px(6.0))
    }

    /// Sets large corner radii (`8px`).
    fn rounded_lg(self) -> Self {
        self.rounded(px(8.0))
    }

    /// Sets extra-large corner radii (`12px`).
    fn rounded_xl(self) -> Self {
        self.rounded(px(12.0))
    }

    /// Sets 2xl corner radii (`16px`).
    fn rounded_2xl(self) -> Self {
        self.rounded(px(16.0))
    }

    /// Sets 3xl corner radii (`24px`).
    fn rounded_3xl(self) -> Self {
        self.rounded(px(24.0))
    }

    /// Sets pill/circle corner radii (`9999px`).
    fn rounded_full(self) -> Self {
        self.rounded(px(9999.0))
    }

    /// Sets top corner radii.
    fn rounded_t(mut self, radius: impl Into<AbsoluteLength>) -> Self {
        let r = radius.into();
        let s = self.style();
        s.corner_radii.top_left = Some(r);
        s.corner_radii.top_right = Some(r);
        self
    }

    /// Sets bottom corner radii.
    fn rounded_b(mut self, radius: impl Into<AbsoluteLength>) -> Self {
        let r = radius.into();
        let s = self.style();
        s.corner_radii.bottom_left = Some(r);
        s.corner_radii.bottom_right = Some(r);
        self
    }

    /// Sets left corner radii.
    fn rounded_l(mut self, radius: impl Into<AbsoluteLength>) -> Self {
        let r = radius.into();
        let s = self.style();
        s.corner_radii.top_left = Some(r);
        s.corner_radii.bottom_left = Some(r);
        self
    }

    /// Sets right corner radii.
    fn rounded_r(mut self, radius: impl Into<AbsoluteLength>) -> Self {
        let r = radius.into();
        let s = self.style();
        s.corner_radii.top_right = Some(r);
        s.corner_radii.bottom_right = Some(r);
        self
    }

    /// Sets top-left corner radius.
    fn rounded_tl(mut self, radius: impl Into<AbsoluteLength>) -> Self {
        self.style().corner_radii.top_left = Some(radius.into());
        self
    }

    /// Sets top-right corner radius.
    fn rounded_tr(mut self, radius: impl Into<AbsoluteLength>) -> Self {
        self.style().corner_radii.top_right = Some(radius.into());
        self
    }

    /// Sets bottom-left corner radius.
    fn rounded_bl(mut self, radius: impl Into<AbsoluteLength>) -> Self {
        self.style().corner_radii.bottom_left = Some(radius.into());
        self
    }

    /// Sets bottom-right corner radius.
    fn rounded_br(mut self, radius: impl Into<AbsoluteLength>) -> Self {
        self.style().corner_radii.bottom_right = Some(radius.into());
        self
    }

    /// Sets explicit box shadows.
    fn shadow(mut self, shadows: Vec<BoxShadow>) -> Self {
        self.style().box_shadow = Some(shadows);
        self
    }

    /// Clears box shadows.
    fn shadow_none(self) -> Self {
        self.shadow(Vec::new())
    }

    /// Sets a small drop shadow.
    fn shadow_sm(self) -> Self {
        self.shadow(vec![BoxShadow {
            color: crate::geometry::hsla(0.0, 0.0, 0.0, 0.08),
            offset: crate::geometry::point(px(0.0), px(1.0)),
            blur_radius: px(2.0),
            spread_radius: px(0.0),
        }])
    }

    /// Sets a medium drop shadow.
    fn shadow_md(self) -> Self {
        self.shadow(vec![BoxShadow {
            color: crate::geometry::hsla(0.0, 0.0, 0.0, 0.12),
            offset: crate::geometry::point(px(0.0), px(4.0)),
            blur_radius: px(6.0),
            spread_radius: px(-1.0),
        }])
    }

    /// Sets a large drop shadow.
    fn shadow_lg(self) -> Self {
        self.shadow(vec![BoxShadow {
            color: crate::geometry::hsla(0.0, 0.0, 0.0, 0.16),
            offset: crate::geometry::point(px(0.0), px(10.0)),
            blur_radius: px(15.0),
            spread_radius: px(-3.0),
        }])
    }

    /// Sets an extra-large drop shadow.
    fn shadow_xl(self) -> Self {
        self.shadow(vec![BoxShadow {
            color: crate::geometry::hsla(0.0, 0.0, 0.0, 0.2),
            offset: crate::geometry::point(px(0.0), px(20.0)),
            blur_radius: px(25.0),
            spread_radius: px(-5.0),
        }])
    }

    /// Sets opacity in `0.0..=1.0`.
    fn opacity(mut self, opacity: f32) -> Self {
        self.style().opacity = Some(opacity.clamp(0.0, 1.0));
        self
    }

    /// Sets mouse cursor style.
    fn cursor(mut self, cursor: CursorStyle) -> Self {
        self.style().mouse_cursor = Some(cursor);
        self
    }

    /// Sets `cursor: default` (arrow).
    fn cursor_default(self) -> Self {
        self.cursor(CursorStyle::Arrow)
    }

    /// Sets `cursor: pointer`.
    fn cursor_pointer(self) -> Self {
        self.cursor(CursorStyle::PointingHand)
    }

    /// Sets `cursor: text`.
    fn cursor_text(self) -> Self {
        self.cursor(CursorStyle::IBeam)
    }

    /// Sets `cursor: grab`.
    fn cursor_grab(self) -> Self {
        self.cursor(CursorStyle::OpenHand)
    }

    /// Sets `cursor: grabbing`.
    fn cursor_grabbing(self) -> Self {
        self.cursor(CursorStyle::ClosedHand)
    }

    /// Sets `cursor: col-resize`.
    fn cursor_col_resize(self) -> Self {
        self.cursor(CursorStyle::ResizeColumn)
    }

    /// Sets `cursor: row-resize`.
    fn cursor_row_resize(self) -> Self {
        self.cursor(CursorStyle::ResizeRow)
    }

    /// Sets `cursor: not-allowed`.
    fn cursor_not_allowed(self) -> Self {
        self.cursor(CursorStyle::OperationNotAllowed)
    }

    // --- Typography ---

    /// Sets text foreground color.
    fn text_color(mut self, color: impl Into<Hsla>) -> Self {
        self.style().text_style().color = Some(color.into());
        self
    }

    /// Sets text font size.
    fn text_size(mut self, size: impl Into<AbsoluteLength>) -> Self {
        self.style().text_style().font_size = Some(size.into());
        self
    }

    /// Sets `font-size: 0.75rem; line-height: 1rem`.
    fn text_xs(mut self) -> Self {
        let t = self.style().text_style();
        t.font_size = Some(rems(0.75).into());
        t.line_height = Some(rems(1.0).into());
        self
    }

    /// Sets `font-size: 0.875rem; line-height: 1.25rem`.
    fn text_sm(mut self) -> Self {
        let t = self.style().text_style();
        t.font_size = Some(rems(0.875).into());
        t.line_height = Some(rems(1.25).into());
        self
    }

    /// Sets `font-size: 1rem; line-height: 1.5rem`.
    fn text_base(mut self) -> Self {
        let t = self.style().text_style();
        t.font_size = Some(rems(1.0).into());
        t.line_height = Some(rems(1.5).into());
        self
    }

    /// Sets `font-size: 1.125rem; line-height: 1.75rem`.
    fn text_lg(mut self) -> Self {
        let t = self.style().text_style();
        t.font_size = Some(rems(1.125).into());
        t.line_height = Some(rems(1.75).into());
        self
    }

    /// Sets `font-size: 1.25rem; line-height: 1.75rem`.
    fn text_xl(mut self) -> Self {
        let t = self.style().text_style();
        t.font_size = Some(rems(1.25).into());
        t.line_height = Some(rems(1.75).into());
        self
    }

    /// Sets `font-size: 1.5rem; line-height: 2rem`.
    fn text_2xl(mut self) -> Self {
        let t = self.style().text_style();
        t.font_size = Some(rems(1.5).into());
        t.line_height = Some(rems(2.0).into());
        self
    }

    /// Sets `font-size: 1.875rem; line-height: 2.25rem`.
    fn text_3xl(mut self) -> Self {
        let t = self.style().text_style();
        t.font_size = Some(rems(1.875).into());
        t.line_height = Some(rems(2.25).into());
        self
    }

    /// Sets line height.
    fn line_height(mut self, line_height: impl Into<DefiniteLength>) -> Self {
        self.style().text_style().line_height = Some(line_height.into());
        self
    }

    /// Sets font family.
    fn font_family(mut self, family: impl Into<SharedString>) -> Self {
        self.style().text_style().font_family = Some(family.into());
        self
    }

    /// Sets OpenType font features.
    fn font_features(mut self, features: FontFeatures) -> Self {
        self.style().text_style().font_features = Some(features);
        self
    }

    /// Sets fallback font list.
    fn font_fallbacks(mut self, fallbacks: FontFallbacks) -> Self {
        self.style().text_style().font_fallbacks = Some(fallbacks);
        self
    }

    /// Sets explicit font weight.
    fn font_weight(mut self, weight: FontWeight) -> Self {
        self.style().text_style().font_weight = Some(weight);
        self
    }

    /// Sets `font-weight: 400`.
    fn font_normal(self) -> Self {
        self.font_weight(FontWeight::NORMAL)
    }

    /// Sets `font-weight: 500`.
    fn font_medium(self) -> Self {
        self.font_weight(FontWeight::MEDIUM)
    }

    /// Sets `font-weight: 600`.
    fn font_semibold(self) -> Self {
        self.font_weight(FontWeight::SEMIBOLD)
    }

    /// Sets `font-weight: 700`.
    fn font_bold(self) -> Self {
        self.font_weight(FontWeight::BOLD)
    }

    /// Sets `font-style: italic`.
    fn italic(mut self) -> Self {
        self.style().text_style().font_style = Some(FontStyle::Italic);
        self
    }

    /// Sets `font-style: normal`.
    fn not_italic(mut self) -> Self {
        self.style().text_style().font_style = Some(FontStyle::Normal);
        self
    }

    /// Enables a 1px solid underline.
    fn underline(mut self) -> Self {
        self.style().text_style().underline = Some(UnderlineStyle {
            thickness: px(1.0),
            color: None,
            wavy: false,
        });
        self
    }

    /// Enables a 1px strikethrough.
    fn line_through(mut self) -> Self {
        self.style().text_style().strikethrough = Some(StrikethroughStyle {
            thickness: px(1.0),
            color: None,
        });
        self
    }

    /// Alias of [`Self::line_through`].
    fn strikethrough(self) -> Self {
        self.line_through()
    }

    /// Sets `white-space: normal`.
    fn whitespace_normal(mut self) -> Self {
        self.style().text_style().white_space = Some(WhiteSpace::Normal);
        self
    }

    /// Sets `white-space: nowrap`.
    fn whitespace_nowrap(mut self) -> Self {
        self.style().text_style().white_space = Some(WhiteSpace::Nowrap);
        self
    }

    /// Enables single-line ellipsis truncation (`overflow: hidden; white-space: nowrap; text-overflow: ellipsis`).
    fn truncate(mut self) -> Self {
        let s = self.style();
        s.overflow.x = Some(Overflow::Hidden);
        s.overflow.y = Some(Overflow::Hidden);
        let t = s.text_style();
        t.white_space = Some(WhiteSpace::Nowrap);
        t.text_overflow = Some(TextOverflow::Truncate(SharedString::new_static("…")));
        self
    }

    /// Enables ellipsis truncation without forcing `nowrap`.
    fn text_ellipsis(mut self) -> Self {
        let s = self.style();
        s.overflow.x = Some(Overflow::Hidden);
        s.overflow.y = Some(Overflow::Hidden);
        s.text_style().text_overflow = Some(TextOverflow::Truncate(SharedString::new_static("…")));
        self
    }

    /// Clamps wrapped text to at most `lines` lines.
    fn line_clamp(mut self, lines: usize) -> Self {
        let s = self.style();
        s.overflow.x = Some(Overflow::Hidden);
        s.overflow.y = Some(Overflow::Hidden);
        let t = s.text_style();
        t.line_clamp = Some(lines);
        t.text_overflow = Some(TextOverflow::Truncate(SharedString::new_static("…")));
        self
    }

    /// Sets horizontal text alignment.
    fn text_align(mut self, align: TextAlign) -> Self {
        self.style().text_style().text_align = Some(align);
        self
    }

    /// Sets `text-align: left`.
    fn text_left(self) -> Self {
        self.text_align(TextAlign::Left)
    }

    /// Sets `text-align: center`.
    fn text_center(self) -> Self {
        self.text_align(TextAlign::Center)
    }

    /// Sets `text-align: right`.
    fn text_right(self) -> Self {
        self.text_align(TextAlign::Right)
    }

    /// Enables debug layout bounds recording on this element.
    fn debug(mut self) -> Self {
        self.style().debug = Some(true);
        self
    }
}

impl Styled for StyleRefinement {
    fn style(&mut self) -> &mut StyleRefinement {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::element::InteractiveElement as _;
    use crate::geometry::{relative, rgb};
    use crate::widgets::{canvas, div, img, uniform_list};

    #[test]
    fn style_covers_all_41_fixed_and_24_spaced_utilities() {
        let mut s = StyleRefinement::default()
            .flex()
            .flex_col()
            .flex_row()
            .flex_1()
            .flex_none()
            .flex_wrap()
            .items_start()
            .items_center()
            .items_end()
            .justify_start()
            .justify_center()
            .justify_end()
            .justify_between()
            .relative()
            .absolute()
            .overflow_hidden()
            .truncate()
            .w_full()
            .h_full()
            .size_full()
            .w_auto()
            .h_auto()
            .text_xs()
            .text_sm()
            .text_base()
            .text_lg()
            .text_xl()
            .text_2xl()
            .font_medium()
            .font_bold()
            .italic()
            .underline()
            .rounded_sm()
            .rounded_md()
            .rounded_lg()
            .rounded_xl()
            .border_1()
            .border_2()
            .border_t_1()
            .border_b_1()
            .cursor_pointer()
            .p(px(4.0))
            .px(px(5.0))
            .py(px(6.0))
            .pt(px(7.0))
            .pb(px(8.0))
            .pl(px(9.0))
            .pr(px(10.0))
            .m(px(1.0))
            .mx(px(2.0))
            .my(px(3.0))
            .mt(px(4.0))
            .mb(px(5.0))
            .ml(px(6.0))
            .mr(px(7.0))
            .gap(px(8.0))
            .gap_x(px(9.0))
            .gap_y(px(10.0))
            .w(px(100.0))
            .h(px(200.0))
            .size(px(50.0))
            .min_w(px(10.0))
            .min_h(px(20.0))
            .max_w(relative(1.0))
            .max_h(relative(0.5));

        assert_eq!(s.style().display, Some(Display::Flex));
        assert_eq!(s.position, Some(Position::Absolute));
        assert_eq!(s.mouse_cursor, Some(CursorStyle::PointingHand));
        assert_eq!(
            s.text.as_ref().and_then(|t| t.font_weight),
            Some(FontWeight::BOLD)
        );
        assert_eq!(
            s.text.as_ref().and_then(|t| t.font_style),
            Some(FontStyle::Italic)
        );
        assert!(s.text.as_ref().and_then(|t| t.underline).is_some());
        assert_eq!(s.gap.width, Some(px(9.0).into()));
        assert_eq!(s.gap.height, Some(px(10.0).into()));
        assert_eq!(s.padding.left, Some(px(9.0).into()));
        assert_eq!(s.margin.right, Some(px(7.0).into()));
    }

    #[test]
    fn style_extras_refineable_fluent_builder_and_element_style_contracts() {
        let mut d = div().font_weight(FontWeight::SEMIBOLD);
        assert_eq!(
            d.style().text.as_ref().and_then(|t| t.font_weight),
            Some(FontWeight::SEMIBOLD)
        );

        let mut sd = div().id("stateful").font_bold();
        assert_eq!(
            sd.style().text.as_ref().and_then(|t| t.font_weight),
            Some(FontWeight::BOLD)
        );

        let mut c = canvas(|_, _, _| (), |_, (), _, _| {}).bg(rgb(0x112233));
        assert!(c.style().background.is_some());

        let mut list =
            uniform_list("u", 10, |_, _, _| Vec::<crate::element::Empty>::new()).h_full();
        assert_eq!(list.style().size.height, Some(relative(1.0).into()));

        let mut image_el = img(Vec::<u8>::new()).w(px(32.0));
        assert_eq!(image_el.style().size.width, Some(px(32.0).into()));

        let base = StyleRefinement::default()
            .bg(rgb(0x101010))
            .border_color(rgb(0x202020))
            .border_l_1()
            .border_r_1()
            .border_dashed()
            .rounded(px(4.0))
            .rounded_full()
            .shadow_lg()
            .text_color(rgb(0xffffff))
            .text_size(px(14.0))
            .text_align(TextAlign::Center)
            .line_height(px(20.0))
            .font_family("JetBrains Mono")
            .opacity(0.75)
            .inset_0()
            .min_w_0()
            .max_w_full()
            .flex_shrink_0()
            .overflow_x_scroll()
            .overflow_y_scroll()
            .invisible()
            .visible()
            .strikethrough()
            .line_clamp(2)
            .when(true, |s| s.opacity(0.5))
            .when_else(false, |s| s.opacity(0.1), |s| s.opacity(0.8))
            .when_some(Some(px(12.0)), |s, w| s.w(w))
            .when_none(&None::<()>, |s| s.h(px(24.0)));

        let mut resolved = Style::default();
        resolved.refine(&base);
        assert_eq!(resolved.opacity, Some(0.8));
        assert_eq!(resolved.size.width, px(12.0).into());
        assert_eq!(resolved.size.height, px(24.0).into());
        assert_eq!(resolved.text.text_align, Some(TextAlign::Center));
        assert_eq!(resolved.text.line_clamp, Some(2));
        assert!(resolved.text.strikethrough.is_some());
    }

    #[test]
    fn spaced_tailwind_utilities_and_border_widths_set_expected_style_refinements() {
        let s = StyleRefinement::default()
            .p_4()
            .p_0p5()
            .px_2()
            .py_1p5()
            .pt_3()
            .pb_3p5()
            .pl_5()
            .pr_6()
            .m_8()
            .mx_auto()
            .my_10()
            .mt_12()
            .mb_0()
            .ml_16()
            .mr_20()
            .gap_24()
            .gap_x_4()
            .gap_y_32()
            .w_40()
            .h_48()
            .size_64()
            .min_w_72()
            .min_h_80()
            .max_w_0()
            .max_h_96()
            .border_l_2()
            .border_t_4()
            .border_r_8()
            .border_b_0();

        assert_eq!(s.padding.top, Some(rems(0.75).into()));
        assert_eq!(s.padding.bottom, Some(rems(0.875).into()));
        assert_eq!(s.padding.left, Some(rems(1.25).into()));
        assert_eq!(s.padding.right, Some(rems(1.5).into()));
        assert_eq!(s.margin.left, Some(rems(4.0).into()));
        assert_eq!(s.margin.right, Some(rems(5.0).into()));
        assert_eq!(s.margin.top, Some(rems(3.0).into()));
        assert_eq!(s.margin.bottom, Some(rems(0.0).into()));
        assert_eq!(s.gap.width, Some(rems(1.0).into()));
        assert_eq!(s.gap.height, Some(rems(8.0).into()));
        assert_eq!(s.size.width, Some(rems(16.0).into()));
        assert_eq!(s.size.height, Some(rems(16.0).into()));
        assert_eq!(s.min_size.width, Some(rems(18.0).into()));
        assert_eq!(s.min_size.height, Some(rems(20.0).into()));
        assert_eq!(s.max_size.width, Some(rems(0.0).into()));
        assert_eq!(s.max_size.height, Some(rems(24.0).into()));
        assert_eq!(s.border_widths.left, Some(px(2.0).into()));
        assert_eq!(s.border_widths.top, Some(px(4.0).into()));
        assert_eq!(s.border_widths.right, Some(px(8.0).into()));
        assert_eq!(s.border_widths.bottom, Some(px(0.0).into()));

        // Verify .p_4() and .p_0p5() and .mx_auto() individually without later overrides.
        let p4 = StyleRefinement::default().p_4();
        assert_eq!(p4.padding.top, Some(rems(1.0).into()));
        assert_eq!(p4.padding.left, Some(rems(1.0).into()));

        let p0p5 = StyleRefinement::default().p_0p5();
        assert_eq!(p0p5.padding.top, Some(rems(0.125).into()));
        assert_eq!(p0p5.padding.right, Some(rems(0.125).into()));

        let mx_auto = StyleRefinement::default().mx_auto();
        assert_eq!(mx_auto.margin.left, Some(Length::Auto));
        assert_eq!(mx_auto.margin.right, Some(Length::Auto));

        let zero_sizes = StyleRefinement::default().w_0().h_0().size_0().border_0();
        assert_eq!(zero_sizes.size.width, Some(rems(0.0).into()));
        assert_eq!(zero_sizes.size.height, Some(rems(0.0).into()));
        assert_eq!(zero_sizes.border_widths.top, Some(px(0.0).into()));
    }

    #[test]
    fn style_paint_applies_opacity_once_not_squared() {
        use std::rc::Rc;

        use crate::app::{App, AppContext as _, Context};
        use crate::element::ParentElement as _;
        use crate::geometry::{Bounds, DevicePixels, ScaledPixels, Size, point, size};
        use crate::gpu::{
            AtlasTextureKind, DrawnKind, GlyphPrimitive, GpuBackend, GpuError, GridCellInstance,
            GridDecorationInstance, MAX_TEXTURE_DIMENSION, PathPrimitive, QuadPrimitive,
            SpritePrimitive, TexturePlacementRef, UnderlinePrimitive,
        };
        use crate::id::TextureId;
        use crate::platform::{HeadlessPlatform, WindowBounds, WindowOptions};
        use crate::view::Render;
        use crate::window::Window;

        #[derive(Default)]
        struct CaptureGpu {
            quads: Vec<QuadPrimitive>,
        }
        impl GpuBackend for CaptureGpu {
            fn begin_frame(&mut self, _: Size<DevicePixels>, _: f32) {
                self.quads.clear();
            }
            fn draw_quad(&mut self, quad: &QuadPrimitive) {
                self.quads.push(quad.clone());
            }
            fn draw_glyph(&mut self, _: &GlyphPrimitive) {}
            fn draw_sprite(&mut self, _: &SpritePrimitive) {}
            fn draw_path(&mut self, _: &PathPrimitive) {}
            fn draw_underline(&mut self, _: &UnderlinePrimitive) {}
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
            fn end_frame(&mut self) {}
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
        }

        struct OpacityProbe;
        impl Render for OpacityProbe {
            fn render(
                &mut self,
                _: &mut Window,
                _: &mut Context<Self>,
            ) -> impl crate::element::IntoElement {
                div()
                    .flex()
                    .flex_col()
                    .child(div().w(px(20.0)).h(px(20.0)).opacity(0.5).bg(rgb(0xff0000)))
                    .child(
                        div()
                            .w(px(20.0))
                            .h(px(20.0))
                            .opacity(0.5)
                            .border_1()
                            .border_color(rgb(0x00ff00)),
                    )
                    .child(
                        div()
                            .opacity(0.5)
                            .child(div().w(px(10.0)).h(px(10.0)).opacity(0.5).bg(rgb(0x0000ff))),
                    )
                    .child(div().w(px(10.0)).h(px(10.0)).opacity(0.0).bg(rgb(0xff00ff)))
            }
        }

        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
        let mut app_guard = app_cell.borrow_mut();
        let app: &mut App = &mut app_guard;
        let win = app
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(200.0), px(200.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| OpacityProbe),
            )
            .expect("open window");

        let mut gpu = CaptureGpu::default();
        let prims = win
            .into_any()
            .update(app, |_, window, cx| {
                window.draw(cx);
                window.present(&mut gpu);
                window.drawn_primitives()
            })
            .expect("draw");

        let quad_prims: Vec<_> = prims
            .into_iter()
            .filter(|p| p.kind == DrawnKind::Quad)
            .collect();
        assert_eq!(quad_prims.len(), 3);
        assert_eq!(gpu.quads.len(), 3);

        // Single opacity(0.5).bg(...) paints with alpha 0.5 (not 0.25).
        assert!((gpu.quads[0].background.solid.a - 0.5).abs() < 1e-5);
        // Single opacity(0.5).border_color(...) paints border with alpha 0.5 (not 0.25).
        assert!((gpu.quads[1].border_color.a - 0.5).abs() < 1e-5);
        // Nested opacity(0.5) * opacity(0.5) paints with alpha 0.25.
        assert!((gpu.quads[2].background.solid.a - 0.25).abs() < 1e-5);
    }

    #[test]
    fn style_default_display_is_block_while_display_default_is_flex() {
        assert_eq!(Display::default(), Display::Flex);
        assert_eq!(Style::default().display, Display::Block);
    }
}
