//! Geometry, unit, color, paint quad, and immutable string primitives.

use std::borrow::{Borrow, Cow};
use std::cmp::Ordering;
use std::fmt::{self, Display, Formatter};
use std::hash::{Hash, Hasher};
use std::ops::{
    Add, AddAssign, Deref, Div, DivAssign, Mul, MulAssign, Neg, Range, Rem, RemAssign, Sub,
    SubAssign,
};
use std::sync::Arc;

/// Error returned when parsing a CSS-like unit or hex color string fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseGeometryError {
    message: String,
}

impl ParseGeometryError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl Display for ParseGeometryError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ParseGeometryError {}

/// An immutable string that wraps either a `&'static str` or a shared `Arc<str>`.
#[derive(Clone)]
pub struct SharedString(SharedStringInner);

#[derive(Clone)]
enum SharedStringInner {
    Static(&'static str),
    Owned(Arc<str>),
}

impl SharedString {
    /// Creates a [`SharedString`] from a static string slice with zero allocation.
    #[inline]
    pub const fn new_static(str: &'static str) -> Self {
        Self(SharedStringInner::Static(str))
    }

    /// Creates a [`SharedString`] from anything convertible into `Arc<str>`.
    #[inline]
    pub fn new(str: impl Into<Arc<str>>) -> Self {
        Self(SharedStringInner::Owned(str.into()))
    }

    /// Returns the underlying string slice.
    #[inline]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            SharedStringInner::Static(s) => s,
            SharedStringInner::Owned(s) => s.as_ref(),
        }
    }
}

impl Default for SharedString {
    fn default() -> Self {
        Self::new_static("")
    }
}

impl Deref for SharedString {
    type Target = str;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_str()
    }
}

impl AsRef<str> for SharedString {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Borrow<str> for SharedString {
    #[inline]
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Debug for SharedString {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl Display for SharedString {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl PartialEq for SharedString {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for SharedString {}

impl Hash for SharedString {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl PartialOrd for SharedString {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SharedString {
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl PartialEq<str> for SharedString {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for SharedString {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for SharedString {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

impl PartialEq<SharedString> for String {
    fn eq(&self, other: &SharedString) -> bool {
        self.as_str() == other.as_str()
    }
}

impl From<&'static str> for SharedString {
    fn from(value: &'static str) -> Self {
        Self::new_static(value)
    }
}

impl From<String> for SharedString {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<Arc<str>> for SharedString {
    fn from(value: Arc<str>) -> Self {
        Self::new(value)
    }
}

impl From<&SharedString> for SharedString {
    fn from(value: &SharedString) -> Self {
        value.clone()
    }
}

impl From<Cow<'static, str>> for SharedString {
    fn from(value: Cow<'static, str>) -> Self {
        match value {
            Cow::Borrowed(s) => Self::new_static(s),
            Cow::Owned(s) => Self::new(s),
        }
    }
}

impl From<SharedString> for String {
    fn from(value: SharedString) -> Self {
        value.as_str().to_owned()
    }
}

impl From<SharedString> for Arc<str> {
    fn from(value: SharedString) -> Self {
        match value.0 {
            SharedStringInner::Static(s) => Arc::from(s),
            SharedStringInner::Owned(s) => s,
        }
    }
}

/// An axis in 2D space.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Axis {
    /// The vertical axis.
    Vertical,
    /// The horizontal axis.
    Horizontal,
}

impl Axis {
    /// Returns the orthogonal axis.
    pub const fn invert(self) -> Self {
        match self {
            Self::Vertical => Self::Horizontal,
            Self::Horizontal => Self::Vertical,
        }
    }
}

/// Trait for types that have components indexed along an [`Axis`].
pub trait Along {
    /// Component type along each axis.
    type Unit;

    /// Returns the component along `axis`.
    fn along(&self, axis: Axis) -> Self::Unit;

    /// Returns a copy with the component along `axis` updated.
    fn apply_along(&self, axis: Axis, f: impl FnOnce(Self::Unit) -> Self::Unit) -> Self;
}

/// Trait for types that can calculate half of their value.
pub trait Half {
    /// Returns half of `self`.
    fn half(&self) -> Self;
}

impl Half for i32 {
    fn half(&self) -> Self {
        self / 2
    }
}

impl Half for f32 {
    fn half(&self) -> Self {
        self / 2.0
    }
}

/// Trait for types whose sign can be negated.
pub trait Negate {
    /// Returns `-self`.
    fn negate(self) -> Self;
}

impl Negate for i32 {
    fn negate(self) -> Self {
        -self
    }
}

impl Negate for f32 {
    fn negate(self) -> Self {
        -self
    }
}

/// Trait for types that can report whether they are zero.
pub trait IsZero {
    /// Returns `true` if `self` is zero.
    fn is_zero(&self) -> bool;
}

impl IsZero for f32 {
    fn is_zero(&self) -> bool {
        *self == 0.0
    }
}

impl IsZero for i32 {
    fn is_zero(&self) -> bool {
        *self == 0
    }
}

/// Corner of a rectangle.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum Corner {
    /// Top-left corner.
    TopLeft,
    /// Top-right corner.
    TopRight,
    /// Bottom-left corner.
    BottomLeft,
    /// Bottom-right corner.
    BottomRight,
}

impl Corner {
    /// Returns the diagonally opposite corner.
    pub const fn opposite_corner(self) -> Self {
        match self {
            Self::TopLeft => Self::BottomRight,
            Self::TopRight => Self::BottomLeft,
            Self::BottomLeft => Self::TopRight,
            Self::BottomRight => Self::TopLeft,
        }
    }

    /// Returns the adjacent corner along `axis`.
    pub const fn other_side_corner_along(self, axis: Axis) -> Self {
        match (self, axis) {
            (Self::TopLeft, Axis::Vertical) => Self::BottomLeft,
            (Self::TopLeft, Axis::Horizontal) => Self::TopRight,
            (Self::TopRight, Axis::Vertical) => Self::BottomRight,
            (Self::TopRight, Axis::Horizontal) => Self::TopLeft,
            (Self::BottomLeft, Axis::Vertical) => Self::TopLeft,
            (Self::BottomLeft, Axis::Horizontal) => Self::BottomRight,
            (Self::BottomRight, Axis::Vertical) => Self::TopRight,
            (Self::BottomRight, Axis::Horizontal) => Self::BottomLeft,
        }
    }
}

/// Logical pixels (device-independent points).
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(transparent)]
pub struct Pixels(pub f32);

/// Constructs a [`Pixels`] value.
#[inline]
pub const fn px(pixels: f32) -> Pixels {
    Pixels(pixels)
}

impl Pixels {
    /// Zero pixels.
    pub const ZERO: Pixels = Pixels(0.0);
    /// Maximum finite pixel value.
    pub const MAX: Pixels = Pixels(f32::MAX);
    /// Minimum finite pixel value.
    pub const MIN: Pixels = Pixels(f32::MIN);

    /// Floors to the nearest integer pixel.
    pub fn floor(self) -> Self {
        Self(self.0.floor())
    }

    /// Rounds to the nearest integer pixel.
    pub fn round(self) -> Self {
        Self(self.0.round())
    }

    /// Ceils to the nearest integer pixel.
    pub fn ceil(self) -> Self {
        Self(self.0.ceil())
    }

    /// Scales into [`ScaledPixels`] by `factor`.
    pub fn scale(self, factor: f32) -> ScaledPixels {
        ScaledPixels(self.0 * factor)
    }

    /// Raises the inner value to `exponent`.
    pub fn pow(self, exponent: f32) -> Self {
        Self(self.0.powf(exponent))
    }

    /// Absolute value.
    pub fn abs(self) -> Self {
        Self(self.0.abs())
    }

    /// Signum of the inner value.
    pub fn signum(self) -> f32 {
        self.0.signum()
    }

    /// Converts to `f64`.
    pub fn to_f64(self) -> f64 {
        f64::from(self.0)
    }

    /// Snaps this coordinate to the nearest physical device pixel at `scale`.
    pub fn snap(self, scale: f32) -> Self {
        snap_to_device_pixel(self, scale)
    }
}

impl fmt::Debug for Pixels {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}px", self.0)
    }
}

impl Display for Pixels {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}px", self.0)
    }
}

#[inline]
fn canonicalize_f32(value: f32) -> f32 {
    if value == 0.0 {
        0.0
    } else if value.is_nan() {
        f32::NAN
    } else {
        value
    }
}

impl PartialEq for Pixels {
    fn eq(&self, other: &Self) -> bool {
        canonicalize_f32(self.0)
            .total_cmp(&canonicalize_f32(other.0))
            .is_eq()
    }
}

impl Eq for Pixels {}

impl PartialOrd for Pixels {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Pixels {
    fn cmp(&self, other: &Self) -> Ordering {
        canonicalize_f32(self.0).total_cmp(&canonicalize_f32(other.0))
    }
}

impl Hash for Pixels {
    fn hash<H: Hasher>(&self, state: &mut H) {
        canonicalize_f32(self.0).to_bits().hash(state);
    }
}

impl Half for Pixels {
    fn half(&self) -> Self {
        Self(self.0 / 2.0)
    }
}

impl Negate for Pixels {
    fn negate(self) -> Self {
        Self(-self.0)
    }
}

impl IsZero for Pixels {
    fn is_zero(&self) -> bool {
        self.0 == 0.0
    }
}

impl Add for Pixels {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self(self.0 + rhs.0)
    }
}

impl AddAssign for Pixels {
    fn add_assign(&mut self, rhs: Self) {
        self.0 += rhs.0;
    }
}

impl Sub for Pixels {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self(self.0 - rhs.0)
    }
}

impl SubAssign for Pixels {
    fn sub_assign(&mut self, rhs: Self) {
        self.0 -= rhs.0;
    }
}

impl Neg for Pixels {
    type Output = Self;
    fn neg(self) -> Self {
        Self(-self.0)
    }
}

impl Mul<f32> for Pixels {
    type Output = Self;
    fn mul(self, rhs: f32) -> Self {
        Self(self.0 * rhs)
    }
}

impl Mul<Pixels> for f32 {
    type Output = Pixels;
    fn mul(self, rhs: Pixels) -> Pixels {
        Pixels(self * rhs.0)
    }
}

impl Mul<usize> for Pixels {
    type Output = Self;
    fn mul(self, rhs: usize) -> Self {
        Self(self.0 * (rhs as f32))
    }
}

impl Mul<Pixels> for usize {
    type Output = Pixels;
    fn mul(self, rhs: Pixels) -> Pixels {
        Pixels((self as f32) * rhs.0)
    }
}

impl MulAssign<f32> for Pixels {
    fn mul_assign(&mut self, rhs: f32) {
        self.0 *= rhs;
    }
}

impl Div for Pixels {
    type Output = f32;
    fn div(self, rhs: Self) -> f32 {
        self.0 / rhs.0
    }
}

impl Div<f32> for Pixels {
    type Output = Self;
    fn div(self, rhs: f32) -> Self {
        Self(self.0 / rhs)
    }
}

impl DivAssign<f32> for Pixels {
    fn div_assign(&mut self, rhs: f32) {
        self.0 /= rhs;
    }
}

impl DivAssign<Pixels> for Pixels {
    fn div_assign(&mut self, rhs: Self) {
        self.0 /= rhs.0;
    }
}

impl Rem for Pixels {
    type Output = Self;
    fn rem(self, rhs: Self) -> Self {
        Self(self.0 % rhs.0)
    }
}

impl RemAssign for Pixels {
    fn rem_assign(&mut self, rhs: Self) {
        self.0 %= rhs.0;
    }
}

impl From<f32> for Pixels {
    fn from(v: f32) -> Self {
        Self(v)
    }
}

impl From<f64> for Pixels {
    fn from(v: f64) -> Self {
        Self(v as f32)
    }
}

impl From<u32> for Pixels {
    fn from(v: u32) -> Self {
        Self(v as f32)
    }
}

impl From<usize> for Pixels {
    fn from(v: usize) -> Self {
        Self(v as f32)
    }
}

impl From<Pixels> for f32 {
    fn from(v: Pixels) -> Self {
        v.0
    }
}

impl From<&Pixels> for f32 {
    fn from(v: &Pixels) -> Self {
        v.0
    }
}

impl From<Pixels> for f64 {
    fn from(v: Pixels) -> Self {
        f64::from(v.0)
    }
}

impl From<Pixels> for u32 {
    fn from(v: Pixels) -> Self {
        v.0 as u32
    }
}

impl From<&Pixels> for u32 {
    fn from(v: &Pixels) -> Self {
        v.0 as u32
    }
}

impl From<Pixels> for usize {
    fn from(v: Pixels) -> Self {
        v.0 as usize
    }
}

impl TryFrom<&str> for Pixels {
    type Error = ParseGeometryError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let trimmed = value.trim();
        let num = trimmed
            .strip_suffix("px")
            .ok_or_else(|| ParseGeometryError::new(format!("expected 'px' suffix: {value:?}")))?;
        let parsed: f32 = num
            .trim()
            .parse()
            .map_err(|e| ParseGeometryError::new(format!("invalid pixel value {value:?}: {e}")))?;
        Ok(Pixels(parsed))
    }
}

/// Physical pixels represented as an integer.
#[derive(
    Clone,
    Copy,
    Default,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    bytemuck::Pod,
    bytemuck::Zeroable,
)]
#[repr(transparent)]
pub struct DevicePixels(pub i32);

impl DevicePixels {
    /// Zero device pixels.
    pub const ZERO: DevicePixels = DevicePixels(0);

    /// Returns the number of bytes needed for `bytes_per_pixel` per pixel.
    pub fn to_bytes(self, bytes_per_pixel: u8) -> u32 {
        (self.0.max(0) as u32).saturating_mul(u32::from(bytes_per_pixel))
    }
}

impl Display for DevicePixels {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}px", self.0)
    }
}

impl Half for DevicePixels {
    fn half(&self) -> Self {
        Self(self.0 / 2)
    }
}

impl Negate for DevicePixels {
    fn negate(self) -> Self {
        Self(-self.0)
    }
}

impl IsZero for DevicePixels {
    fn is_zero(&self) -> bool {
        self.0 == 0
    }
}

impl Add for DevicePixels {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self(self.0 + rhs.0)
    }
}

impl AddAssign for DevicePixels {
    fn add_assign(&mut self, rhs: Self) {
        self.0 += rhs.0;
    }
}

impl Sub for DevicePixels {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self(self.0 - rhs.0)
    }
}

impl SubAssign for DevicePixels {
    fn sub_assign(&mut self, rhs: Self) {
        self.0 -= rhs.0;
    }
}

impl Neg for DevicePixels {
    type Output = Self;
    fn neg(self) -> Self {
        Self(-self.0)
    }
}

impl Mul<i32> for DevicePixels {
    type Output = Self;
    fn mul(self, rhs: i32) -> Self {
        Self(self.0 * rhs)
    }
}

impl Div<i32> for DevicePixels {
    type Output = Self;
    fn div(self, rhs: i32) -> Self {
        Self(self.0 / rhs)
    }
}

impl From<i32> for DevicePixels {
    fn from(v: i32) -> Self {
        Self(v)
    }
}

impl From<u32> for DevicePixels {
    fn from(v: u32) -> Self {
        Self(v as i32)
    }
}

impl From<u64> for DevicePixels {
    fn from(v: u64) -> Self {
        Self(v as i32)
    }
}

impl From<usize> for DevicePixels {
    fn from(v: usize) -> Self {
        Self(v as i32)
    }
}

impl From<DevicePixels> for i32 {
    fn from(v: DevicePixels) -> Self {
        v.0
    }
}

impl From<DevicePixels> for u32 {
    fn from(v: DevicePixels) -> Self {
        v.0.max(0) as u32
    }
}

impl From<DevicePixels> for u64 {
    fn from(v: DevicePixels) -> Self {
        v.0.max(0) as u64
    }
}

impl From<DevicePixels> for usize {
    fn from(v: DevicePixels) -> Self {
        v.0.max(0) as usize
    }
}

/// Physical pixels represented as an `f32`.
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(transparent)]
pub struct ScaledPixels(pub f32);

impl ScaledPixels {
    /// Zero scaled pixels.
    pub const ZERO: ScaledPixels = ScaledPixels(0.0);

    /// Floors to the nearest integer.
    pub fn floor(self) -> Self {
        Self(self.0.floor())
    }

    /// Rounds to the nearest integer.
    pub fn round(self) -> Self {
        Self(self.0.round())
    }

    /// Ceils to the nearest integer.
    pub fn ceil(self) -> Self {
        Self(self.0.ceil())
    }

    /// Absolute value.
    pub fn abs(self) -> Self {
        Self(self.0.abs())
    }
}

impl fmt::Debug for ScaledPixels {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}px (scaled)", self.0)
    }
}

impl Display for ScaledPixels {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}px", self.0)
    }
}

impl PartialEq for ScaledPixels {
    fn eq(&self, other: &Self) -> bool {
        canonicalize_f32(self.0)
            .total_cmp(&canonicalize_f32(other.0))
            .is_eq()
    }
}

impl Eq for ScaledPixels {}

impl PartialOrd for ScaledPixels {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ScaledPixels {
    fn cmp(&self, other: &Self) -> Ordering {
        canonicalize_f32(self.0).total_cmp(&canonicalize_f32(other.0))
    }
}

impl Hash for ScaledPixels {
    fn hash<H: Hasher>(&self, state: &mut H) {
        canonicalize_f32(self.0).to_bits().hash(state);
    }
}

impl Half for ScaledPixels {
    fn half(&self) -> Self {
        Self(self.0 / 2.0)
    }
}

impl Negate for ScaledPixels {
    fn negate(self) -> Self {
        Self(-self.0)
    }
}

impl IsZero for ScaledPixels {
    fn is_zero(&self) -> bool {
        self.0 == 0.0
    }
}

impl Add for ScaledPixels {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self(self.0 + rhs.0)
    }
}

impl AddAssign for ScaledPixels {
    fn add_assign(&mut self, rhs: Self) {
        self.0 += rhs.0;
    }
}

impl Sub for ScaledPixels {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self(self.0 - rhs.0)
    }
}

impl SubAssign for ScaledPixels {
    fn sub_assign(&mut self, rhs: Self) {
        self.0 -= rhs.0;
    }
}

impl Neg for ScaledPixels {
    type Output = Self;
    fn neg(self) -> Self {
        Self(-self.0)
    }
}

impl Mul<f32> for ScaledPixels {
    type Output = Self;
    fn mul(self, rhs: f32) -> Self {
        Self(self.0 * rhs)
    }
}

impl MulAssign<f32> for ScaledPixels {
    fn mul_assign(&mut self, rhs: f32) {
        self.0 *= rhs;
    }
}

impl Div for ScaledPixels {
    type Output = f32;
    fn div(self, rhs: Self) -> f32 {
        self.0 / rhs.0
    }
}

impl Div<f32> for ScaledPixels {
    type Output = Self;
    fn div(self, rhs: f32) -> Self {
        Self(self.0 / rhs)
    }
}

impl DivAssign<f32> for ScaledPixels {
    fn div_assign(&mut self, rhs: f32) {
        self.0 /= rhs;
    }
}

impl Rem for ScaledPixels {
    type Output = Self;
    fn rem(self, rhs: Self) -> Self {
        Self(self.0 % rhs.0)
    }
}

impl From<f32> for ScaledPixels {
    fn from(v: f32) -> Self {
        Self(v)
    }
}

impl From<DevicePixels> for ScaledPixels {
    fn from(v: DevicePixels) -> Self {
        Self(v.0 as f32)
    }
}

impl From<ScaledPixels> for f32 {
    fn from(v: ScaledPixels) -> Self {
        v.0
    }
}

impl From<ScaledPixels> for f64 {
    fn from(v: ScaledPixels) -> Self {
        f64::from(v.0)
    }
}

impl From<ScaledPixels> for u32 {
    fn from(v: ScaledPixels) -> Self {
        v.0 as u32
    }
}

impl From<ScaledPixels> for DevicePixels {
    fn from(v: ScaledPixels) -> Self {
        DevicePixels(v.0.ceil() as i32)
    }
}

/// Root-em length relative to `rem_size`.
#[derive(Clone, Copy, Default, Debug, PartialEq, PartialOrd, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(transparent)]
pub struct Rems(pub f32);

/// Constructs a [`Rems`] value.
#[inline]
pub const fn rems(rems: f32) -> Rems {
    Rems(rems)
}

impl Rems {
    /// Converts to [`Pixels`] given `rem_size`.
    pub fn to_pixels(self, rem_size: Pixels) -> Pixels {
        Pixels(self.0 * rem_size.0)
    }
}

impl Display for Rems {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}rem", self.0)
    }
}

impl Half for Rems {
    fn half(&self) -> Self {
        Self(self.0 / 2.0)
    }
}

impl Negate for Rems {
    fn negate(self) -> Self {
        Self(-self.0)
    }
}

impl IsZero for Rems {
    fn is_zero(&self) -> bool {
        self.0 == 0.0
    }
}

impl Add for Rems {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self(self.0 + rhs.0)
    }
}

impl Sub for Rems {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self(self.0 - rhs.0)
    }
}

impl Mul<f32> for Rems {
    type Output = Self;
    fn mul(self, rhs: f32) -> Self {
        Self(self.0 * rhs)
    }
}

impl Mul<Pixels> for Rems {
    type Output = Pixels;
    fn mul(self, rhs: Pixels) -> Pixels {
        self.to_pixels(rhs)
    }
}

impl Div<f32> for Rems {
    type Output = Self;
    fn div(self, rhs: f32) -> Self {
        Self(self.0 / rhs)
    }
}

impl Neg for Rems {
    type Output = Self;
    fn neg(self) -> Self {
        Self(-self.0)
    }
}

impl TryFrom<&str> for Rems {
    type Error = ParseGeometryError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let trimmed = value.trim();
        let num = trimmed
            .strip_suffix("rem")
            .ok_or_else(|| ParseGeometryError::new(format!("expected 'rem' suffix: {value:?}")))?;
        let parsed: f32 = num
            .trim()
            .parse()
            .map_err(|e| ParseGeometryError::new(format!("invalid rem value {value:?}: {e}")))?;
        Ok(Rems(parsed))
    }
}

/// Angle in radians.
#[derive(Clone, Copy, Default, Debug, PartialEq, PartialOrd, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(transparent)]
pub struct Radians(pub f32);

/// Constructs a [`Radians`] value.
#[inline]
pub const fn radians(value: f32) -> Radians {
    Radians(value)
}

/// Percentage in `0.0..=1.0`.
#[derive(Clone, Copy, Default, Debug, PartialEq, PartialOrd, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(transparent)]
pub struct Percentage(pub f32);

/// Constructs a [`Percentage`] value.
#[inline]
pub const fn percentage(value: f32) -> Percentage {
    Percentage(value)
}

impl From<Percentage> for Radians {
    fn from(value: Percentage) -> Self {
        Radians(value.0 * std::f32::consts::TAU)
    }
}

/// Snaps a logical pixel coordinate to the nearest physical device pixel.
#[inline]
pub fn snap_to_device_pixel(value: Pixels, scale: f32) -> Pixels {
    if !scale.is_finite() || scale <= 0.0 {
        return value;
    }
    px((value.0 * scale).round() / scale)
}

/// Snaps a `[start, end]` span to physical device pixels, ensuring positive spans
/// remain at least one device pixel wide.
#[inline]
pub fn snapped_span(start: Pixels, end: Pixels, scale: f32) -> (Pixels, Pixels) {
    let left = snap_to_device_pixel(start, scale);
    let mut right = snap_to_device_pixel(end, scale);
    if end > start && right <= left {
        let min_step = if scale.is_finite() && scale > 0.0 {
            1.0 / scale
        } else {
            1.0
        };
        right = px(left.0 + min_step);
    }
    (left, right)
}

/// A 2D point.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash, bytemuck::Zeroable)]
#[repr(C)]
pub struct Point<T> {
    /// Horizontal coordinate.
    pub x: T,
    /// Vertical coordinate.
    pub y: T,
}

// SAFETY: `Point<T>` is `#[repr(C)]` with two homogeneous `T` fields, so it contains
// no padding bytes whenever `T: Pod`.
unsafe impl<T: bytemuck::Pod> bytemuck::Pod for Point<T> {}

/// Constructs a [`Point`].
#[inline]
pub const fn point<T>(x: T, y: T) -> Point<T> {
    Point { x, y }
}

impl<T> Point<T> {
    /// Creates a new point.
    pub const fn new(x: T, y: T) -> Self {
        Self { x, y }
    }

    /// Applies `f` to both coordinates.
    pub fn map<U>(self, mut f: impl FnMut(T) -> U) -> Point<U> {
        Point {
            x: f(self.x),
            y: f(self.y),
        }
    }
}

impl<T: Copy> Along for Point<T> {
    type Unit = T;

    fn along(&self, axis: Axis) -> T {
        match axis {
            Axis::Horizontal => self.x,
            Axis::Vertical => self.y,
        }
    }

    fn apply_along(&self, axis: Axis, f: impl FnOnce(T) -> T) -> Self {
        match axis {
            Axis::Horizontal => Self {
                x: f(self.x),
                y: self.y,
            },
            Axis::Vertical => Self {
                x: self.x,
                y: f(self.y),
            },
        }
    }
}

impl<T: Copy + Sub<Output = T>> Point<T> {
    /// Expresses `self` relative to `origin`.
    pub fn relative_to(self, origin: &Self) -> Self {
        Self {
            x: self.x - origin.x,
            y: self.y - origin.y,
        }
    }
}

impl<T: Copy + Ord> Point<T> {
    /// Component-wise maximum.
    pub fn max(self, other: Self) -> Self {
        Self {
            x: self.x.max(other.x),
            y: self.y.max(other.y),
        }
    }

    /// Component-wise minimum.
    pub fn min(self, other: Self) -> Self {
        Self {
            x: self.x.min(other.x),
            y: self.y.min(other.y),
        }
    }

    /// Clamps component-wise to `[min, max]`.
    pub fn clamp(self, min: Self, max: Self) -> Self {
        self.max(min).min(max)
    }
}

impl<T: Negate> Negate for Point<T> {
    fn negate(self) -> Self {
        Self {
            x: self.x.negate(),
            y: self.y.negate(),
        }
    }
}

impl<T: IsZero> IsZero for Point<T> {
    fn is_zero(&self) -> bool {
        self.x.is_zero() && self.y.is_zero()
    }
}

impl<T: Add<Output = T>> Add for Point<T> {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self {
            x: self.x + rhs.x,
            y: self.y + rhs.y,
        }
    }
}

impl<T: AddAssign> AddAssign for Point<T> {
    fn add_assign(&mut self, rhs: Self) {
        self.x += rhs.x;
        self.y += rhs.y;
    }
}

impl<T: Sub<Output = T>> Sub for Point<T> {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self {
            x: self.x - rhs.x,
            y: self.y - rhs.y,
        }
    }
}

impl<T: SubAssign> SubAssign for Point<T> {
    fn sub_assign(&mut self, rhs: Self) {
        self.x -= rhs.x;
        self.y -= rhs.y;
    }
}

impl<T: Mul<S, Output = U>, S: Copy, U> Mul<S> for Point<T> {
    type Output = Point<U>;
    fn mul(self, rhs: S) -> Point<U> {
        Point {
            x: self.x * rhs,
            y: self.y * rhs,
        }
    }
}

impl<T: MulAssign<S>, S: Copy> MulAssign<S> for Point<T> {
    fn mul_assign(&mut self, rhs: S) {
        self.x *= rhs;
        self.y *= rhs;
    }
}

impl<T: Div<S, Output = U>, S: Copy, U> Div<S> for Point<T> {
    type Output = Point<U>;
    fn div(self, rhs: S) -> Point<U> {
        Point {
            x: self.x / rhs,
            y: self.y / rhs,
        }
    }
}

impl<T: Display> Display for Point<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "({}, {})", self.x, self.y)
    }
}

impl Point<Pixels> {
    /// Scales by `factor` into [`Point<ScaledPixels>`].
    pub fn scale(self, factor: f32) -> Point<ScaledPixels> {
        Point {
            x: self.x.scale(factor),
            y: self.y.scale(factor),
        }
    }

    /// Snaps both coordinates to physical device pixels.
    pub fn snap(self, scale: f32) -> Self {
        Self {
            x: snap_to_device_pixel(self.x, scale),
            y: snap_to_device_pixel(self.y, scale),
        }
    }

    /// Euclidean magnitude in pixels.
    pub fn magnitude(self) -> f64 {
        let x = f64::from(self.x.0);
        let y = f64::from(self.y.0);
        (x * x + y * y).sqrt()
    }
}

/// A 2D size.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash, bytemuck::Zeroable)]
#[repr(C)]
pub struct Size<T> {
    /// Width.
    pub width: T,
    /// Height.
    pub height: T,
}

// SAFETY: `Size<T>` is `#[repr(C)]` with two homogeneous `T` fields, so it contains
// no padding bytes whenever `T: Pod`.
unsafe impl<T: bytemuck::Pod> bytemuck::Pod for Size<T> {}

/// Constructs a [`Size`].
#[inline]
pub const fn size<T>(width: T, height: T) -> Size<T> {
    Size { width, height }
}

impl<T> Size<T> {
    /// Creates a new size.
    pub const fn new(width: T, height: T) -> Self {
        Self { width, height }
    }

    /// Applies `f` to width and height.
    pub fn map<U>(self, mut f: impl FnMut(T) -> U) -> Size<U> {
        Size {
            width: f(self.width),
            height: f(self.height),
        }
    }
}

impl<T: Half> Size<T> {
    /// Returns the center point relative to `(0, 0)`.
    pub fn center(&self) -> Point<T> {
        Point {
            x: self.width.half(),
            y: self.height.half(),
        }
    }
}

impl<T: Copy> Along for Size<T> {
    type Unit = T;

    fn along(&self, axis: Axis) -> T {
        match axis {
            Axis::Horizontal => self.width,
            Axis::Vertical => self.height,
        }
    }

    fn apply_along(&self, axis: Axis, f: impl FnOnce(T) -> T) -> Self {
        match axis {
            Axis::Horizontal => Self {
                width: f(self.width),
                height: self.height,
            },
            Axis::Vertical => Self {
                width: self.width,
                height: f(self.height),
            },
        }
    }
}

impl<T: Copy + Ord> Size<T> {
    /// Component-wise maximum.
    pub fn max(self, other: Self) -> Self {
        Self {
            width: self.width.max(other.width),
            height: self.height.max(other.height),
        }
    }

    /// Component-wise minimum.
    pub fn min(self, other: Self) -> Self {
        Self {
            width: self.width.min(other.width),
            height: self.height.min(other.height),
        }
    }
}

impl<T: IsZero> IsZero for Size<T> {
    fn is_zero(&self) -> bool {
        self.width.is_zero() && self.height.is_zero()
    }
}

impl<T: Add<Output = T>> Add for Size<T> {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self {
            width: self.width + rhs.width,
            height: self.height + rhs.height,
        }
    }
}

impl<T: Sub<Output = T>> Sub for Size<T> {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self {
            width: self.width - rhs.width,
            height: self.height - rhs.height,
        }
    }
}

impl<T: Mul<S, Output = U>, S: Copy, U> Mul<S> for Size<T> {
    type Output = Size<U>;
    fn mul(self, rhs: S) -> Size<U> {
        Size {
            width: self.width * rhs,
            height: self.height * rhs,
        }
    }
}

impl<T: MulAssign<S>, S: Copy> MulAssign<S> for Size<T> {
    fn mul_assign(&mut self, rhs: S) {
        self.width *= rhs;
        self.height *= rhs;
    }
}

impl<T: Div<S, Output = U>, S: Copy, U> Div<S> for Size<T> {
    type Output = Size<U>;
    fn div(self, rhs: S) -> Size<U> {
        Size {
            width: self.width / rhs,
            height: self.height / rhs,
        }
    }
}

impl<T> From<Point<T>> for Size<T> {
    fn from(p: Point<T>) -> Self {
        Self {
            width: p.x,
            height: p.y,
        }
    }
}

impl<T> From<Size<T>> for Point<T> {
    fn from(s: Size<T>) -> Self {
        Self {
            x: s.width,
            y: s.height,
        }
    }
}

impl<T: Display> Display for Size<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.width, self.height)
    }
}

impl Size<Pixels> {
    /// Scales by `factor` into [`Size<ScaledPixels>`].
    pub fn scale(self, factor: f32) -> Size<ScaledPixels> {
        Size {
            width: self.width.scale(factor),
            height: self.height.scale(factor),
        }
    }

    /// The pixels a window of this size has at `scale`, rounded as Wayland
    /// compositors do. One pixel more or less would blur the whole window.
    pub fn to_surface_pixels(self, scale: f32) -> Size<DevicePixels> {
        let side = |side: Pixels| {
            // Through the 120ths that Wayland sends, because 1.6 is not exact.
            let scale = (f64::from(scale) * 120.0).round();
            DevicePixels((f64::from(side.0) * scale / 120.0).round() as i32)
        };
        Size {
            width: side(self.width),
            height: side(self.height),
        }
    }

    /// Converts to [`Size<DevicePixels>`] via ceiling at `scale`.
    pub fn to_device_pixels(self, scale: f32) -> Size<DevicePixels> {
        Size {
            width: DevicePixels((self.width.0 * scale).ceil() as i32),
            height: DevicePixels((self.height.0 * scale).ceil() as i32),
        }
    }
}

impl Size<DevicePixels> {
    /// Converts from physical device pixels back to logical pixels at `scale`.
    pub fn to_pixels(self, scale: f32) -> Size<Pixels> {
        Size {
            width: px((self.width.0 as f32) / scale),
            height: px((self.height.0 as f32) / scale),
        }
    }
}

impl Size<Length> {
    /// `100%` width and `100%` height.
    pub fn full() -> Self {
        Self {
            width: relative(1.0).into(),
            height: relative(1.0).into(),
        }
    }

    /// `auto` width and `auto` height.
    pub const fn auto() -> Self {
        Self {
            width: Length::Auto,
            height: Length::Auto,
        }
    }
}

/// An axis-aligned rectangle defined by an origin and a size.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash, bytemuck::Zeroable)]
#[repr(C)]
pub struct Bounds<T> {
    /// Top-left origin.
    pub origin: Point<T>,
    /// Extent.
    pub size: Size<T>,
}

// SAFETY: `Bounds<T>` is `#[repr(C)]` over `Point<T>` and `Size<T>`, equivalent to `[T; 4]`
// with zero padding whenever `T: Pod`.
unsafe impl<T: bytemuck::Pod> bytemuck::Pod for Bounds<T> {}

/// Constructs a [`Bounds`].
#[inline]
pub const fn bounds<T>(origin: Point<T>, size: Size<T>) -> Bounds<T> {
    Bounds { origin, size }
}

impl<T> Bounds<T> {
    /// Creates a new [`Bounds`].
    pub const fn new(origin: Point<T>, size: Size<T>) -> Self {
        Self { origin, size }
    }

    /// Maps all coordinates with `f`.
    pub fn map<U>(self, mut f: impl FnMut(T) -> U) -> Bounds<U> {
        Bounds {
            origin: self.origin.map(&mut f),
            size: self.size.map(&mut f),
        }
    }

    /// Maps only the origin.
    pub fn map_origin<U: Clone>(self, f: impl FnMut(T) -> U) -> Bounds<T>
    where
        Point<T>: From<Point<U>>,
    {
        Bounds {
            origin: self.origin.map(f).into(),
            size: self.size,
        }
    }

    /// Maps only the size.
    pub fn map_size<U>(self, f: impl FnMut(T) -> U) -> Bounds<T>
    where
        Size<T>: From<Size<U>>,
    {
        Bounds {
            origin: self.origin,
            size: self.size.map(f).into(),
        }
    }
}

impl<T: Copy + Sub<Output = T>> Bounds<T> {
    /// Constructs bounds from opposite corners `top_left` and `bottom_right`.
    pub fn from_corners(top_left: Point<T>, bottom_right: Point<T>) -> Self {
        Self {
            origin: top_left,
            size: Size {
                width: bottom_right.x - top_left.x,
                height: bottom_right.y - top_left.y,
            },
        }
    }

    /// Constructs bounds from a specific `corner` position and `size`.
    pub fn from_corner_and_size(corner: Corner, point: Point<T>, size: Size<T>) -> Self {
        let origin = match corner {
            Corner::TopLeft => point,
            Corner::TopRight => Point {
                x: point.x - size.width,
                y: point.y,
            },
            Corner::BottomLeft => Point {
                x: point.x,
                y: point.y - size.height,
            },
            Corner::BottomRight => Point {
                x: point.x - size.width,
                y: point.y - size.height,
            },
        };
        Self { origin, size }
    }
}

impl<T: Copy + Half + Sub<Output = T>> Bounds<T> {
    /// Returns bounds of `size` centered at `center`.
    pub fn centered_at(center: Point<T>, size: Size<T>) -> Self {
        Self {
            origin: Point {
                x: center.x - size.width.half(),
                y: center.y - size.height.half(),
            },
            size,
        }
    }
}

impl<T: Copy + Half + Add<Output = T> + Sub<Output = T>> Bounds<T> {
    /// Returns bounds of `size` centered inside `container`.
    pub fn centered_in(size: Size<T>, container: Self) -> Self {
        Self::centered_at(container.center(), size)
    }
}

impl<T: Copy> Bounds<T> {
    /// Returns the left edge coordinate.
    pub fn left(&self) -> T {
        self.origin.x
    }

    /// Returns the top edge coordinate.
    pub fn top(&self) -> T {
        self.origin.y
    }
}

impl<T: Copy + Add<Output = T>> Bounds<T> {
    /// Returns the right edge coordinate.
    pub fn right(&self) -> T {
        self.origin.x + self.size.width
    }

    /// Returns the bottom edge coordinate.
    pub fn bottom(&self) -> T {
        self.origin.y + self.size.height
    }

    /// Returns the top-right corner.
    pub fn top_right(&self) -> Point<T> {
        Point {
            x: self.right(),
            y: self.origin.y,
        }
    }

    /// Returns the bottom-right corner.
    pub fn bottom_right(&self) -> Point<T> {
        Point {
            x: self.right(),
            y: self.bottom(),
        }
    }

    /// Returns the bottom-left corner.
    pub fn bottom_left(&self) -> Point<T> {
        Point {
            x: self.origin.x,
            y: self.bottom(),
        }
    }

    /// Returns the requested [`Corner`].
    pub fn corner(&self, corner: Corner) -> Point<T> {
        match corner {
            Corner::TopLeft => self.origin,
            Corner::TopRight => self.top_right(),
            Corner::BottomLeft => self.bottom_left(),
            Corner::BottomRight => self.bottom_right(),
        }
    }
}

impl<T: Copy + Half + Add<Output = T>> Bounds<T> {
    /// Returns the center point of the bounds.
    pub fn center(&self) -> Point<T> {
        Point {
            x: self.origin.x + self.size.width.half(),
            y: self.origin.y + self.size.height.half(),
        }
    }
}

impl<T: Copy + Add<Output = T>> Bounds<T> {
    /// Returns the half-perimeter (`width + height`).
    pub fn half_perimeter(&self) -> T {
        self.size.width + self.size.height
    }
}

impl<T: Copy + Add<Output = T> + Sub<Output = T>> Bounds<T> {
    /// Expands all sides outward by `amount`.
    pub fn dilate(&self, amount: T) -> Self {
        Self {
            origin: Point {
                x: self.origin.x - amount,
                y: self.origin.y - amount,
            },
            size: Size {
                width: self.size.width + amount + amount,
                height: self.size.height + amount + amount,
            },
        }
    }

    /// Extends each edge outward by `edges`.
    pub fn extend(&self, edges: Edges<T>) -> Self {
        Self {
            origin: Point {
                x: self.origin.x - edges.left,
                y: self.origin.y - edges.top,
            },
            size: Size {
                width: self.size.width + edges.left + edges.right,
                height: self.size.height + edges.top + edges.bottom,
            },
        }
    }

    /// Shrinks each edge inward by `edges`.
    pub fn inset(&self, edges: Edges<T>) -> Self {
        Self {
            origin: Point {
                x: self.origin.x + edges.left,
                y: self.origin.y + edges.top,
            },
            size: Size {
                width: self.size.width - edges.left - edges.right,
                height: self.size.height - edges.top - edges.bottom,
            },
        }
    }

    /// Translates `point` into local coordinates relative to `self.origin`.
    pub fn localize(&self, point: &Point<T>) -> Option<Point<T>>
    where
        T: PartialOrd,
    {
        if self.contains(point) {
            Some(point.relative_to(&self.origin))
        } else {
            None
        }
    }
}

impl<T: Copy + PartialOrd + Add<Output = T>> Bounds<T> {
    /// Returns `true` if `point` lies inside `[left, right) x [top, bottom)`.
    pub fn contains(&self, point: &Point<T>) -> bool {
        point.x >= self.origin.x
            && point.x < self.right()
            && point.y >= self.origin.y
            && point.y < self.bottom()
    }

    /// Returns `true` if `self` is completely contained within `other`.
    pub fn is_contained_within(&self, other: &Self) -> bool {
        self.origin.x >= other.origin.x
            && self.origin.y >= other.origin.y
            && self.right() <= other.right()
            && self.bottom() <= other.bottom()
    }

    /// Returns `true` if `self` and `other` share any non-empty area.
    pub fn intersects(&self, other: &Self) -> bool {
        let my_lower_right = self.bottom_right();
        let their_lower_right = other.bottom_right();

        self.origin.x < their_lower_right.x
            && my_lower_right.x > other.origin.x
            && self.origin.y < their_lower_right.y
            && my_lower_right.y > other.origin.y
    }
}

impl<T: Copy + Ord + Add<Output = T> + Sub<Output = T> + Default> Bounds<T> {
    /// Returns the intersection of `self` and `other`, clamping negative extents to zero.
    pub fn intersect(&self, other: &Self) -> Self {
        let top_left = self.origin.max(other.origin);
        let bottom_right = self.bottom_right().min(other.bottom_right());
        let width = if bottom_right.x > top_left.x {
            bottom_right.x - top_left.x
        } else {
            T::default()
        };
        let height = if bottom_right.y > top_left.y {
            bottom_right.y - top_left.y
        } else {
            T::default()
        };
        Self {
            origin: top_left,
            size: Size { width, height },
        }
    }

    /// Returns the smallest bounding box containing both `self` and `other`.
    pub fn union(&self, other: &Self) -> Self {
        let top_left = self.origin.min(other.origin);
        let bottom_right = self.bottom_right().max(other.bottom_right());
        Self::from_corners(top_left, bottom_right)
    }
}

impl<T: Copy + PartialOrd + Default> Bounds<T> {
    /// Returns `true` if width or height is `<= 0`.
    pub fn is_empty(&self) -> bool {
        self.size.width <= T::default() || self.size.height <= T::default()
    }
}

impl<T: Copy + Add<Output = T>> Add<Point<T>> for Bounds<T> {
    type Output = Self;
    fn add(self, rhs: Point<T>) -> Self {
        Self {
            origin: self.origin + rhs,
            size: self.size,
        }
    }
}

impl<T: Copy + Sub<Output = T>> Sub<Point<T>> for Bounds<T> {
    type Output = Self;
    fn sub(self, rhs: Point<T>) -> Self {
        Self {
            origin: self.origin - rhs,
            size: self.size,
        }
    }
}

impl<T: Mul<S, Output = U>, S: Copy, U> Mul<S> for Bounds<T> {
    type Output = Bounds<U>;
    fn mul(self, rhs: S) -> Bounds<U> {
        Bounds {
            origin: self.origin * rhs,
            size: self.size * rhs,
        }
    }
}

impl<T: MulAssign<S>, S: Copy> MulAssign<S> for Bounds<T> {
    fn mul_assign(&mut self, rhs: S) {
        self.origin *= rhs;
        self.size *= rhs;
    }
}

impl<T: Div<S, Output = U>, S: Copy, U> Div<S> for Bounds<T> {
    type Output = Bounds<U>;
    fn div(self, rhs: S) -> Bounds<U> {
        Bounds {
            origin: self.origin / rhs,
            size: self.size / rhs,
        }
    }
}

impl Bounds<Pixels> {
    /// Scales by `factor` into [`Bounds<ScaledPixels>`].
    pub fn scale(self, factor: f32) -> Bounds<ScaledPixels> {
        Bounds {
            origin: self.origin.scale(factor),
            size: self.size.scale(factor),
        }
    }

    /// Converts to [`Bounds<DevicePixels>`] at `scale`.
    pub fn to_device_pixels(self, scale: f32) -> Bounds<DevicePixels> {
        Bounds {
            origin: Point {
                x: DevicePixels((self.origin.x.0 * scale).floor() as i32),
                y: DevicePixels((self.origin.y.0 * scale).floor() as i32),
            },
            size: self.size.to_device_pixels(scale),
        }
    }

    /// Snaps origin and bottom-right corner to physical device pixels so adjacent
    /// rectangles share exact boundary floats.
    pub fn snap(self, scale: f32) -> Self {
        let (left, right) = snapped_span(self.origin.x, self.right(), scale);
        let (top, bottom) = snapped_span(self.origin.y, self.bottom(), scale);
        Self::from_corners(point(left, top), point(right, bottom))
    }
}

impl Bounds<DevicePixels> {
    /// Converts from physical device pixels to logical pixels at `scale`.
    pub fn to_pixels(self, scale: f32) -> Bounds<Pixels> {
        Bounds {
            origin: Point {
                x: px((self.origin.x.0 as f32) / scale),
                y: px((self.origin.y.0 as f32) / scale),
            },
            size: self.size.to_pixels(scale),
        }
    }
}

/// Edge values (top, right, bottom, left).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash, bytemuck::Zeroable)]
#[repr(C)]
pub struct Edges<T> {
    /// Top edge.
    pub top: T,
    /// Right edge.
    pub right: T,
    /// Bottom edge.
    pub bottom: T,
    /// Left edge.
    pub left: T,
}

// SAFETY: `Edges<T>` is `#[repr(C)]` with four homogeneous `T` fields and zero padding when `T: Pod`.
unsafe impl<T: bytemuck::Pod> bytemuck::Pod for Edges<T> {}

impl<T: Clone> Edges<T> {
    /// Creates [`Edges`] with the same value on all four sides.
    pub fn all(value: T) -> Self {
        Self {
            top: value.clone(),
            right: value.clone(),
            bottom: value.clone(),
            left: value,
        }
    }
}

impl<T> Edges<T> {
    /// Maps each edge with `f`.
    pub fn map<U>(self, mut f: impl FnMut(T) -> U) -> Edges<U> {
        Edges {
            top: f(self.top),
            right: f(self.right),
            bottom: f(self.bottom),
            left: f(self.left),
        }
    }

    /// Returns `true` if `predicate` holds for any edge.
    pub fn any(&self, mut predicate: impl FnMut(&T) -> bool) -> bool {
        predicate(&self.top)
            || predicate(&self.right)
            || predicate(&self.bottom)
            || predicate(&self.left)
    }
}

impl<T: Mul<S, Output = U>, S: Copy, U> Mul<S> for Edges<T> {
    type Output = Edges<U>;
    fn mul(self, rhs: S) -> Edges<U> {
        Edges {
            top: self.top * rhs,
            right: self.right * rhs,
            bottom: self.bottom * rhs,
            left: self.left * rhs,
        }
    }
}

impl<T: MulAssign<S>, S: Copy> MulAssign<S> for Edges<T> {
    fn mul_assign(&mut self, rhs: S) {
        self.top *= rhs;
        self.right *= rhs;
        self.bottom *= rhs;
        self.left *= rhs;
    }
}

impl Edges<Length> {
    /// All edges set to `auto`.
    pub const fn auto() -> Self {
        Self {
            top: Length::Auto,
            right: Length::Auto,
            bottom: Length::Auto,
            left: Length::Auto,
        }
    }

    /// All edges set to `0px`.
    pub const fn zero() -> Self {
        Self {
            top: Length::Definite(DefiniteLength::Absolute(AbsoluteLength::Pixels(
                Pixels::ZERO,
            ))),
            right: Length::Definite(DefiniteLength::Absolute(AbsoluteLength::Pixels(
                Pixels::ZERO,
            ))),
            bottom: Length::Definite(DefiniteLength::Absolute(AbsoluteLength::Pixels(
                Pixels::ZERO,
            ))),
            left: Length::Definite(DefiniteLength::Absolute(AbsoluteLength::Pixels(
                Pixels::ZERO,
            ))),
        }
    }
}

impl Edges<DefiniteLength> {
    /// All edges set to `0px`.
    pub const fn zero() -> Self {
        Self {
            top: DefiniteLength::Absolute(AbsoluteLength::Pixels(Pixels::ZERO)),
            right: DefiniteLength::Absolute(AbsoluteLength::Pixels(Pixels::ZERO)),
            bottom: DefiniteLength::Absolute(AbsoluteLength::Pixels(Pixels::ZERO)),
            left: DefiniteLength::Absolute(AbsoluteLength::Pixels(Pixels::ZERO)),
        }
    }

    /// Resolves edges into pixels given `base_size` and `rem_size`.
    pub fn to_pixels(self, base_size: Size<Pixels>, rem_size: Pixels) -> Edges<Pixels> {
        Edges {
            top: self.top.to_pixels(base_size.height.into(), rem_size),
            right: self.right.to_pixels(base_size.width.into(), rem_size),
            bottom: self.bottom.to_pixels(base_size.height.into(), rem_size),
            left: self.left.to_pixels(base_size.width.into(), rem_size),
        }
    }
}

impl Edges<AbsoluteLength> {
    /// All edges set to `0px`.
    pub const fn zero() -> Self {
        Self {
            top: AbsoluteLength::Pixels(Pixels::ZERO),
            right: AbsoluteLength::Pixels(Pixels::ZERO),
            bottom: AbsoluteLength::Pixels(Pixels::ZERO),
            left: AbsoluteLength::Pixels(Pixels::ZERO),
        }
    }

    /// Converts all edges into [`Pixels`].
    pub fn to_pixels(self, rem_size: Pixels) -> Edges<Pixels> {
        self.map(|edge| edge.to_pixels(rem_size))
    }
}

impl Edges<Pixels> {
    /// Scales by `factor`.
    pub fn scale(self, factor: f32) -> Edges<ScaledPixels> {
        self.map(|p| p.scale(factor))
    }

    /// Returns the maximum edge value.
    pub fn max(&self) -> Pixels {
        self.top.max(self.right).max(self.bottom).max(self.left)
    }
}

impl From<f32> for Edges<Pixels> {
    fn from(value: f32) -> Self {
        Self::all(Pixels(value))
    }
}

impl From<Pixels> for Edges<Pixels> {
    fn from(value: Pixels) -> Self {
        Self::all(value)
    }
}

/// Corner values (top-left, top-right, bottom-right, bottom-left).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash, bytemuck::Zeroable)]
#[repr(C)]
pub struct Corners<T> {
    /// Top-left corner.
    pub top_left: T,
    /// Top-right corner.
    pub top_right: T,
    /// Bottom-right corner.
    pub bottom_right: T,
    /// Bottom-left corner.
    pub bottom_left: T,
}

// SAFETY: `Corners<T>` is `#[repr(C)]` with four homogeneous `T` fields and zero padding when `T: Pod`.
unsafe impl<T: bytemuck::Pod> bytemuck::Pod for Corners<T> {}

impl<T: Clone> Corners<T> {
    /// Creates [`Corners`] with the same value on all four corners.
    pub fn all(value: T) -> Self {
        Self {
            top_left: value.clone(),
            top_right: value.clone(),
            bottom_right: value.clone(),
            bottom_left: value,
        }
    }
}

impl<T> Corners<T> {
    /// Maps each corner with `f`.
    pub fn map<U>(self, mut f: impl FnMut(T) -> U) -> Corners<U> {
        Corners {
            top_left: f(self.top_left),
            top_right: f(self.top_right),
            bottom_right: f(self.bottom_right),
            bottom_left: f(self.bottom_left),
        }
    }
}

impl<T: Copy> Corners<T> {
    /// Returns the value for `corner`.
    pub fn corner(&self, corner: Corner) -> T {
        match corner {
            Corner::TopLeft => self.top_left,
            Corner::TopRight => self.top_right,
            Corner::BottomRight => self.bottom_right,
            Corner::BottomLeft => self.bottom_left,
        }
    }
}

impl<T: Mul<S, Output = U>, S: Copy, U> Mul<S> for Corners<T> {
    type Output = Corners<U>;
    fn mul(self, rhs: S) -> Corners<U> {
        Corners {
            top_left: self.top_left * rhs,
            top_right: self.top_right * rhs,
            bottom_right: self.bottom_right * rhs,
            bottom_left: self.bottom_left * rhs,
        }
    }
}

impl<T: MulAssign<S>, S: Copy> MulAssign<S> for Corners<T> {
    fn mul_assign(&mut self, rhs: S) {
        self.top_left *= rhs;
        self.top_right *= rhs;
        self.bottom_right *= rhs;
        self.bottom_left *= rhs;
    }
}

impl Corners<AbsoluteLength> {
    /// Converts corner radii into pixels relative to `rem_size`.
    pub fn to_pixels(self, rem_size: Pixels) -> Corners<Pixels> {
        self.map(|c| c.to_pixels(rem_size))
    }
}

impl Corners<Pixels> {
    /// Scales by `factor`.
    pub fn scale(self, factor: f32) -> Corners<ScaledPixels> {
        self.map(|p| p.scale(factor))
    }

    /// Returns the largest corner radius.
    pub fn max(&self) -> Pixels {
        self.top_left
            .max(self.top_right)
            .max(self.bottom_right)
            .max(self.bottom_left)
    }

    /// Clamps corner radii so opposing corners never overlap inside `quad_size`.
    ///
    /// Any `NaN` or non-positive radius is clamped to `0.0`.
    pub fn clamp_radii_for_quad_size(self, quad_size: Size<Pixels>) -> Self {
        let max_r = (quad_size.width.0.min(quad_size.height.0) * 0.5).max(0.0);
        let clamp_radius = |r: Pixels| {
            if r.0.is_nan() || r.0 <= 0.0 {
                px(0.0)
            } else {
                px(r.0.min(max_r))
            }
        };
        Self {
            top_left: clamp_radius(self.top_left),
            top_right: clamp_radius(self.top_right),
            bottom_right: clamp_radius(self.bottom_right),
            bottom_left: clamp_radius(self.bottom_left),
        }
    }
}

impl From<f32> for Corners<Pixels> {
    fn from(value: f32) -> Self {
        Self::all(Pixels(value))
    }
}

impl From<Pixels> for Corners<Pixels> {
    fn from(value: Pixels) -> Self {
        Self::all(value)
    }
}

/// A rectangular clip mask applied to drawn primitives.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash, bytemuck::Zeroable)]
#[repr(transparent)]
pub struct ContentMask<T> {
    /// Clipped bounds.
    pub bounds: Bounds<T>,
}

// SAFETY: `ContentMask<T>` is `#[repr(transparent)]` wrapping `Bounds<T>`.
unsafe impl<T: bytemuck::Pod> bytemuck::Pod for ContentMask<T> {}

impl ContentMask<Pixels> {
    /// Scales the mask bounds into scaled pixels.
    pub fn scale(&self, factor: f32) -> ContentMask<ScaledPixels> {
        ContentMask {
            bounds: self.bounds.scale(factor),
        }
    }

    /// Intersects `self` with `other`.
    pub fn intersect(&self, other: &Self) -> Self {
        Self {
            bounds: self.bounds.intersect(&other.bounds),
        }
    }
}

/// An absolute length in logical pixels or rems.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AbsoluteLength {
    /// Length in logical pixels.
    Pixels(Pixels),
    /// Length in root-em units.
    Rems(Rems),
}

impl Default for AbsoluteLength {
    fn default() -> Self {
        Self::Pixels(Pixels::ZERO)
    }
}

impl AbsoluteLength {
    /// Returns `true` if the length is zero.
    pub fn is_zero(&self) -> bool {
        match self {
            Self::Pixels(px) => px.is_zero(),
            Self::Rems(rems) => rems.is_zero(),
        }
    }

    /// Converts to [`Pixels`] using `rem_size`.
    pub fn to_pixels(self, rem_size: Pixels) -> Pixels {
        match self {
            Self::Pixels(px) => px,
            Self::Rems(rems) => rems.to_pixels(rem_size),
        }
    }

    /// Converts to [`Rems`] using `rem_size`.
    pub fn to_rems(self, rem_size: Pixels) -> Rems {
        match self {
            Self::Pixels(px) => Rems(px.0 / rem_size.0),
            Self::Rems(rems) => rems,
        }
    }
}

impl Neg for AbsoluteLength {
    type Output = Self;
    fn neg(self) -> Self {
        match self {
            Self::Pixels(px) => Self::Pixels(-px),
            Self::Rems(rems) => Self::Rems(-rems),
        }
    }
}

impl Display for AbsoluteLength {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pixels(px) => Display::fmt(px, f),
            Self::Rems(rems) => Display::fmt(rems, f),
        }
    }
}

impl From<Pixels> for AbsoluteLength {
    fn from(value: Pixels) -> Self {
        Self::Pixels(value)
    }
}

impl From<Rems> for AbsoluteLength {
    fn from(value: Rems) -> Self {
        Self::Rems(value)
    }
}

impl TryFrom<&str> for AbsoluteLength {
    type Error = ParseGeometryError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        if let Ok(px) = Pixels::try_from(value) {
            return Ok(Self::Pixels(px));
        }
        if let Ok(rems) = Rems::try_from(value) {
            return Ok(Self::Rems(rems));
        }
        Err(ParseGeometryError::new(format!(
            "invalid absolute length {value:?}"
        )))
    }
}

/// A definite (non-auto) length.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DefiniteLength {
    /// Absolute length in pixels or rems.
    Absolute(AbsoluteLength),
    /// Fraction of the parent extent (`0.0..=1.0`).
    Fraction(f32),
}

impl Default for DefiniteLength {
    fn default() -> Self {
        Self::Absolute(AbsoluteLength::default())
    }
}

impl DefiniteLength {
    /// Resolves this length into pixels against `base_size` and `rem_size`.
    pub fn to_pixels(self, base_size: AbsoluteLength, rem_size: Pixels) -> Pixels {
        match self {
            Self::Absolute(abs) => abs.to_pixels(rem_size),
            Self::Fraction(fraction) => px(base_size.to_pixels(rem_size).0 * fraction),
        }
    }
}

impl Neg for DefiniteLength {
    type Output = Self;
    fn neg(self) -> Self {
        match self {
            Self::Absolute(abs) => Self::Absolute(-abs),
            Self::Fraction(f) => Self::Fraction(-f),
        }
    }
}

impl Display for DefiniteLength {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absolute(abs) => Display::fmt(abs, f),
            Self::Fraction(frac) => write!(f, "{}%", frac * 100.0),
        }
    }
}

impl From<Pixels> for DefiniteLength {
    fn from(value: Pixels) -> Self {
        Self::Absolute(value.into())
    }
}

impl From<Rems> for DefiniteLength {
    fn from(value: Rems) -> Self {
        Self::Absolute(value.into())
    }
}

impl From<AbsoluteLength> for DefiniteLength {
    fn from(value: AbsoluteLength) -> Self {
        Self::Absolute(value)
    }
}

impl TryFrom<&str> for DefiniteLength {
    type Error = ParseGeometryError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let trimmed = value.trim();
        if let Some(pct) = trimmed.strip_suffix('%') {
            let parsed: f32 = pct.trim().parse().map_err(|e| {
                ParseGeometryError::new(format!("invalid percentage {value:?}: {e}"))
            })?;
            return Ok(Self::Fraction(parsed / 100.0));
        }
        AbsoluteLength::try_from(trimmed).map(Self::Absolute)
    }
}

/// A layout length (`Definite` or `Auto`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Length {
    /// A definite length.
    Definite(DefiniteLength),
    /// Automatic sizing.
    Auto,
}

impl Default for Length {
    fn default() -> Self {
        Self::Definite(DefiniteLength::default())
    }
}

impl Display for Length {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Definite(len) => Display::fmt(len, f),
            Self::Auto => f.write_str("auto"),
        }
    }
}

impl From<Pixels> for Length {
    fn from(value: Pixels) -> Self {
        Self::Definite(value.into())
    }
}

impl From<Rems> for Length {
    fn from(value: Rems) -> Self {
        Self::Definite(value.into())
    }
}

impl From<AbsoluteLength> for Length {
    fn from(value: AbsoluteLength) -> Self {
        Self::Definite(value.into())
    }
}

impl From<DefiniteLength> for Length {
    fn from(value: DefiniteLength) -> Self {
        Self::Definite(value)
    }
}

impl From<()> for Length {
    fn from(_: ()) -> Self {
        Self::default()
    }
}

impl TryFrom<&str> for Length {
    type Error = ParseGeometryError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let trimmed = value.trim();
        if trimmed.eq_ignore_ascii_case("auto") {
            return Ok(Self::Auto);
        }
        DefiniteLength::try_from(trimmed).map(Self::Definite)
    }
}

/// Constructs a relative fractional [`DefiniteLength`].
#[inline]
pub const fn relative(fraction: f32) -> DefiniteLength {
    DefiniteLength::Fraction(fraction)
}

/// Returns the inverse golden ratio (`1 / phi ≈ 0.6180339887`) as a relative length.
#[inline]
pub fn phi() -> DefiniteLength {
    DefiniteLength::Fraction(1.0 / ((1.0 + 5.0_f32.sqrt()) * 0.5))
}

/// Constructs [`Length::Auto`].
#[inline]
pub const fn auto() -> Length {
    Length::Auto
}

/// Placement of an item within a CSS grid column or row.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum GridPlacement {
    /// Grid line index.
    Line(i16),
    /// Number of grid tracks to span.
    Span(u16),
    /// Automatic placement.
    #[default]
    Auto,
}

impl From<GridPlacement> for taffy::GridPlacement {
    fn from(placement: GridPlacement) -> Self {
        use taffy::prelude::{TaffyGridLine, TaffyGridSpan};
        match placement {
            GridPlacement::Line(index) => taffy::GridPlacement::from_line_index(index),
            GridPlacement::Span(span) => taffy::GridPlacement::from_span(span),
            GridPlacement::Auto => taffy::GridPlacement::Auto,
        }
    }
}

/// Row and column placement range in a grid layout.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct GridLocation {
    /// Row track range.
    pub row: Range<GridPlacement>,
    /// Column track range.
    pub column: Range<GridPlacement>,
}

/// Converts a `0xRRGGBB` hex integer to an opaque [`Rgba`] color.
pub fn rgb(hex: u32) -> Rgba {
    let [_, r, g, b] = hex.to_be_bytes().map(|c| f32::from(c) / 255.0);
    Rgba { r, g, b, a: 1.0 }
}

/// Converts a `0xRRGGBBAA` hex integer to an [`Rgba`] color.
pub fn rgba(hex: u32) -> Rgba {
    let [r, g, b, a] = hex.to_be_bytes().map(|c| f32::from(c) / 255.0);
    Rgba { r, g, b, a }
}

/// An RGBA color with normalized `0.0..=1.0` components.
#[derive(Clone, Copy, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct Rgba {
    /// Red component.
    pub r: f32,
    /// Green component.
    pub g: f32,
    /// Blue component.
    pub b: f32,
    /// Alpha component.
    pub a: f32,
}

impl fmt::Debug for Rgba {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "rgba({:#010x})", u32::from(*self))
    }
}

impl Rgba {
    /// Alpha-blends `other` over `self`.
    pub fn blend(&self, other: Rgba) -> Self {
        if other.a >= 1.0 {
            other
        } else if other.a <= 0.0 {
            *self
        } else {
            Rgba {
                r: (self.r * (1.0 - other.a)) + (other.r * other.a),
                g: (self.g * (1.0 - other.a)) + (other.g * other.a),
                b: (self.b * (1.0 - other.a)) + (other.b * other.a),
                a: self.a,
            }
        }
    }
}

impl From<Rgba> for u32 {
    fn from(rgba: Rgba) -> Self {
        let r = (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u32;
        let g = (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u32;
        let b = (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u32;
        let a = (rgba.a.clamp(0.0, 1.0) * 255.0).round() as u32;
        (r << 24) | (g << 16) | (b << 8) | a
    }
}

impl From<Hsla> for Rgba {
    fn from(color: Hsla) -> Self {
        let h = color.h;
        let s = color.s;
        let l = color.l;

        let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
        let x = c * (1.0 - ((h * 6.0) % 2.0 - 1.0).abs());
        let m = l - c / 2.0;
        let cm = c + m;
        let xm = x + m;

        let (r, g, b) = match (h * 6.0).floor() as i32 {
            0 | 6 => (cm, xm, m),
            1 => (xm, cm, m),
            2 => (m, cm, xm),
            3 => (m, xm, cm),
            4 => (xm, m, cm),
            _ => (cm, m, xm),
        };

        Rgba {
            r: r.clamp(0.0, 1.0),
            g: g.clamp(0.0, 1.0),
            b: b.clamp(0.0, 1.0),
            a: color.a,
        }
    }
}

impl TryFrom<&str> for Rgba {
    type Error = ParseGeometryError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let trimmed = value.trim();
        let hex = trimmed.strip_prefix('#').ok_or_else(|| {
            ParseGeometryError::new(format!(
                "invalid RGBA hex color {value:?}; expected #rgb, #rgba, #rrggbb, or #rrggbbaa"
            ))
        })?;
        if !hex.is_ascii() {
            return Err(ParseGeometryError::new(format!(
                "non-ASCII hex characters in {value:?}"
            )));
        }

        let parse_hex = |slice: Option<&str>| -> Result<u8, ParseGeometryError> {
            let s = slice.ok_or_else(|| {
                ParseGeometryError::new(format!("invalid hex slice in {value:?}"))
            })?;
            u8::from_str_radix(s, 16).map_err(|e| {
                ParseGeometryError::new(format!("invalid hex component in {value:?}: {e}"))
            })
        };

        let (r, g, b, a) = match hex.len() {
            3 | 4 => {
                let dup = |v: u8| (v << 4) | v;
                let r = dup(parse_hex(hex.get(0..1))?);
                let g = dup(parse_hex(hex.get(1..2))?);
                let b = dup(parse_hex(hex.get(2..3))?);
                let a = if hex.len() == 4 {
                    dup(parse_hex(hex.get(3..4))?)
                } else {
                    0xff
                };
                (r, g, b, a)
            }
            6 | 8 => {
                let r = parse_hex(hex.get(0..2))?;
                let g = parse_hex(hex.get(2..4))?;
                let b = parse_hex(hex.get(4..6))?;
                let a = if hex.len() == 8 {
                    parse_hex(hex.get(6..8))?
                } else {
                    0xff
                };
                (r, g, b, a)
            }
            _ => {
                return Err(ParseGeometryError::new(format!(
                    "invalid RGBA hex color {value:?}; expected #rgb, #rgba, #rrggbb, or #rrggbbaa"
                )));
            }
        };

        Ok(Rgba {
            r: f32::from(r) / 255.0,
            g: f32::from(g) / 255.0,
            b: f32::from(b) / 255.0,
            a: f32::from(a) / 255.0,
        })
    }
}

/// An HSLA color with normalized `0.0..=1.0` components.
#[derive(Default, Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct Hsla {
    /// Hue in `[0.0, 1.0]`.
    pub h: f32,
    /// Saturation in `[0.0, 1.0]`.
    pub s: f32,
    /// Lightness in `[0.0, 1.0]`.
    pub l: f32,
    /// Alpha in `[0.0, 1.0]`.
    pub a: f32,
}

impl PartialEq for Hsla {
    fn eq(&self, other: &Self) -> bool {
        self.h
            .total_cmp(&other.h)
            .then(self.s.total_cmp(&other.s))
            .then(self.l.total_cmp(&other.l))
            .then(self.a.total_cmp(&other.a))
            .is_eq()
    }
}

impl Eq for Hsla {}

impl PartialOrd for Hsla {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Hsla {
    fn cmp(&self, other: &Self) -> Ordering {
        self.h
            .total_cmp(&other.h)
            .then(self.s.total_cmp(&other.s))
            .then(self.l.total_cmp(&other.l))
            .then(self.a.total_cmp(&other.a))
    }
}

impl Hash for Hsla {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.h.to_bits().hash(state);
        self.s.to_bits().hash(state);
        self.l.to_bits().hash(state);
        self.a.to_bits().hash(state);
    }
}

impl Display for Hsla {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "hsla({:.2}, {:.2}%, {:.2}%, {:.2})",
            self.h * 360.0,
            self.s * 100.0,
            self.l * 100.0,
            self.a
        )
    }
}

/// Constructs an [`Hsla`] color, clamping each channel to `0.0..=1.0`.
pub fn hsla(h: f32, s: f32, l: f32, a: f32) -> Hsla {
    Hsla {
        h: h.clamp(0.0, 1.0),
        s: s.clamp(0.0, 1.0),
        l: l.clamp(0.0, 1.0),
        a: a.clamp(0.0, 1.0),
    }
}

/// Pure black.
pub const fn black() -> Hsla {
    Hsla {
        h: 0.0,
        s: 0.0,
        l: 0.0,
        a: 1.0,
    }
}

/// Transparent black.
pub const fn transparent_black() -> Hsla {
    Hsla {
        h: 0.0,
        s: 0.0,
        l: 0.0,
        a: 0.0,
    }
}

/// Transparent white.
pub const fn transparent_white() -> Hsla {
    Hsla {
        h: 0.0,
        s: 0.0,
        l: 1.0,
        a: 0.0,
    }
}

/// Grey with specified `lightness` and `opacity`, clamped to `0.0..=1.0`.
pub fn opaque_grey(lightness: f32, opacity: f32) -> Hsla {
    Hsla {
        h: 0.0,
        s: 0.0,
        l: lightness.clamp(0.0, 1.0),
        a: opacity.clamp(0.0, 1.0),
    }
}

/// Pure white.
pub const fn white() -> Hsla {
    Hsla {
        h: 0.0,
        s: 0.0,
        l: 1.0,
        a: 1.0,
    }
}

/// Pure red.
pub const fn red() -> Hsla {
    Hsla {
        h: 0.0,
        s: 1.0,
        l: 0.5,
        a: 1.0,
    }
}

/// Pure blue.
pub const fn blue() -> Hsla {
    Hsla {
        h: 0.666_666_7,
        s: 1.0,
        l: 0.5,
        a: 1.0,
    }
}

/// Pure green.
pub const fn green() -> Hsla {
    Hsla {
        h: 0.333_333_34,
        s: 1.0,
        l: 0.25,
        a: 1.0,
    }
}

/// Pure yellow.
pub const fn yellow() -> Hsla {
    Hsla {
        h: 0.166_666_67,
        s: 1.0,
        l: 0.5,
        a: 1.0,
    }
}

impl Hsla {
    /// Converts this HSLA color into [`Rgba`].
    pub fn to_rgb(self) -> Rgba {
        self.into()
    }

    /// Pure red.
    pub const fn red() -> Self {
        red()
    }

    /// Pure green.
    pub const fn green() -> Self {
        green()
    }

    /// Pure blue.
    pub const fn blue() -> Self {
        blue()
    }

    /// Pure black.
    pub const fn black() -> Self {
        black()
    }

    /// Pure white.
    pub const fn white() -> Self {
        white()
    }

    /// Transparent black.
    pub const fn transparent_black() -> Self {
        transparent_black()
    }

    /// Returns `true` if `self.a == 0.0`.
    pub fn is_transparent(&self) -> bool {
        self.a == 0.0
    }

    /// Returns `true` if `self.a == 1.0`.
    pub fn is_opaque(&self) -> bool {
        self.a == 1.0
    }

    /// Alpha-blends `other` on top of `self`.
    pub fn blend(self, other: Hsla) -> Hsla {
        let alpha = other.a;
        if alpha >= 1.0 {
            other
        } else if alpha <= 0.0 {
            self
        } else {
            let converted_self = Rgba::from(self);
            let converted_other = Rgba::from(other);
            Hsla::from(converted_self.blend(converted_other))
        }
    }

    /// Returns a desaturated copy of `self`.
    pub fn grayscale(&self) -> Self {
        Hsla {
            h: self.h,
            s: 0.0,
            l: self.l,
            a: self.a,
        }
    }

    /// Reduces alpha by `factor` in `0.0..=1.0`.
    pub fn fade_out(&mut self, factor: f32) {
        self.a *= 1.0 - factor.clamp(0.0, 1.0);
    }

    /// Scales alpha by `factor` in `0.0..=1.0`.
    pub fn opacity(&self, factor: f32) -> Self {
        Hsla {
            h: self.h,
            s: self.s,
            l: self.l,
            a: self.a * factor.clamp(0.0, 1.0),
        }
    }

    /// Returns a copy with alpha replaced by `a` clamped to `0.0..=1.0`.
    pub fn alpha(&self, a: f32) -> Self {
        Hsla {
            h: self.h,
            s: self.s,
            l: self.l,
            a: a.clamp(0.0, 1.0),
        }
    }
}

impl From<Rgba> for Hsla {
    fn from(color: Rgba) -> Self {
        let r = color.r;
        let g = color.g;
        let b = color.b;

        let max = r.max(g.max(b));
        let min = r.min(g.min(b));
        let delta = max - min;

        let l = (max + min) / 2.0;
        let s = if l == 0.0 || l == 1.0 {
            0.0
        } else if l < 0.5 {
            delta / (2.0 * l)
        } else {
            delta / (2.0 - 2.0 * l)
        };

        let h = if delta == 0.0 {
            0.0
        } else if max == r {
            ((g - b) / delta).rem_euclid(6.0) / 6.0
        } else if max == g {
            ((b - r) / delta + 2.0) / 6.0
        } else {
            ((r - g) / delta + 4.0) / 6.0
        };

        Hsla {
            h,
            s,
            l,
            a: color.a,
        }
    }
}

/// Tag identifying the variant of a [`Background`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub enum BackgroundTag {
    /// Solid color fill.
    Solid = 0,
    /// Two-stop linear gradient.
    LinearGradient = 1,
    /// Diagonal slash pattern.
    PatternSlash = 2,
}

/// Color interpolation space for gradients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(C)]
pub enum ColorSpace {
    /// Standard sRGB interpolation.
    #[default]
    Srgb = 0,
    /// Perceptually uniform Oklab interpolation.
    Oklab = 1,
}

impl Display for ColorSpace {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Srgb => f.write_str("sRGB"),
            Self::Oklab => f.write_str("Oklab"),
        }
    }
}

/// A color stop in a linear gradient.
#[derive(Debug, Clone, Copy, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct LinearColorStop {
    /// Stop color.
    pub color: Hsla,
    /// Stop offset in `0.0..=1.0`.
    pub percentage: f32,
}

/// Constructs a [`LinearColorStop`].
pub fn linear_color_stop(color: impl Into<Hsla>, percentage: f32) -> LinearColorStop {
    LinearColorStop {
        color: color.into(),
        percentage,
    }
}

impl LinearColorStop {
    /// Returns a copy with alpha scaled by `factor`.
    pub fn opacity(&self, factor: f32) -> Self {
        Self {
            percentage: self.percentage,
            color: self.color.opacity(factor),
        }
    }
}

/// A background fill (solid, linear gradient, or diagonal slash pattern).
#[derive(Clone, Copy, PartialEq)]
#[repr(C)]
pub struct Background {
    /// Discriminant tag.
    pub tag: BackgroundTag,
    /// Interpolation color space.
    pub color_space: ColorSpace,
    /// Solid or pattern color.
    pub solid: Hsla,
    /// Angle (in degrees) for linear gradients or packed dimensions for patterns.
    pub gradient_angle_or_pattern_height: f32,
    /// Gradient endpoints.
    pub colors: [LinearColorStop; 2],
    pad: u32,
}

impl fmt::Debug for Background {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.tag {
            BackgroundTag::Solid => write!(f, "Solid({:?})", self.solid),
            BackgroundTag::LinearGradient => write!(
                f,
                "LinearGradient({}, {:?}, {:?})",
                self.gradient_angle_or_pattern_height, self.colors[0], self.colors[1]
            ),
            BackgroundTag::PatternSlash => write!(
                f,
                "PatternSlash({:?}, {})",
                self.solid, self.gradient_angle_or_pattern_height
            ),
        }
    }
}

impl Eq for Background {}

impl Default for Background {
    fn default() -> Self {
        Self {
            tag: BackgroundTag::Solid,
            color_space: ColorSpace::default(),
            solid: Hsla::default(),
            gradient_angle_or_pattern_height: 0.0,
            colors: [LinearColorStop::default(), LinearColorStop::default()],
            pad: 0,
        }
    }
}

/// Creates a diagonal slash pattern background.
pub fn pattern_slash(color: Hsla, width: f32, interval: f32) -> Background {
    let width_scaled = (width * 255.0) as u32;
    let interval_scaled = (interval * 255.0) as u32;
    let height = ((width_scaled * 0xFFFF) + interval_scaled) as f32;

    Background {
        tag: BackgroundTag::PatternSlash,
        solid: color,
        gradient_angle_or_pattern_height: height,
        ..Default::default()
    }
}

/// Creates a solid [`Background`].
pub fn solid_background(color: impl Into<Hsla>) -> Background {
    Background {
        solid: color.into(),
        ..Default::default()
    }
}

/// Creates a linear gradient [`Background`].
pub fn linear_gradient(
    angle: f32,
    from: impl Into<LinearColorStop>,
    to: impl Into<LinearColorStop>,
) -> Background {
    Background {
        tag: BackgroundTag::LinearGradient,
        gradient_angle_or_pattern_height: angle,
        colors: [from.into(), to.into()],
        ..Default::default()
    }
}

impl Background {
    /// Sets the interpolation color space.
    pub fn color_space(mut self, color_space: ColorSpace) -> Self {
        self.color_space = color_space;
        self
    }

    /// Scales alpha across all stops by `factor`.
    pub fn opacity(&self, factor: f32) -> Self {
        let mut background = *self;
        background.solid = background.solid.opacity(factor);
        background.colors = [
            self.colors[0].opacity(factor),
            self.colors[1].opacity(factor),
        ];
        background
    }

    /// Returns `true` when the background is completely transparent.
    pub fn is_transparent(&self) -> bool {
        match self.tag {
            BackgroundTag::Solid => self.solid.is_transparent(),
            BackgroundTag::LinearGradient => self.colors.iter().all(|c| c.color.is_transparent()),
            BackgroundTag::PatternSlash => self.solid.is_transparent(),
        }
    }
}

impl From<Hsla> for Background {
    fn from(value: Hsla) -> Self {
        Self {
            tag: BackgroundTag::Solid,
            solid: value,
            ..Default::default()
        }
    }
}

impl From<Rgba> for Background {
    fn from(value: Rgba) -> Self {
        Self {
            tag: BackgroundTag::Solid,
            solid: Hsla::from(value),
            ..Default::default()
        }
    }
}

/// A fill applied to a shape or quad.
#[derive(Clone, Debug, PartialEq)]
pub enum Fill {
    /// Solid or gradient background fill.
    Color(Background),
}

impl Fill {
    /// Returns the background fill if this is a color fill.
    pub fn color(&self) -> Option<Background> {
        match self {
            Self::Color(color) => Some(*color),
        }
    }
}

impl Default for Fill {
    fn default() -> Self {
        Self::Color(Background::default())
    }
}

impl From<Hsla> for Fill {
    fn from(color: Hsla) -> Self {
        Self::Color(color.into())
    }
}

impl From<Rgba> for Fill {
    fn from(color: Rgba) -> Self {
        Self::Color(color.into())
    }
}

impl From<Background> for Fill {
    fn from(background: Background) -> Self {
        Self::Color(background)
    }
}

/// The style of a quad border.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(C)]
pub enum BorderStyle {
    /// Solid continuous border.
    #[default]
    Solid = 0,
    /// Dashed border.
    Dashed = 1,
}

/// A rectangle primitive with optional corner radii, background, and borders.
#[derive(Clone, Debug, PartialEq)]
pub struct PaintQuad {
    /// Bounding rectangle in logical pixels.
    pub bounds: Bounds<Pixels>,
    /// Corner radii.
    pub corner_radii: Corners<Pixels>,
    /// Background fill.
    pub background: Background,
    /// Border thicknesses.
    pub border_widths: Edges<Pixels>,
    /// Border color.
    pub border_color: Hsla,
    /// Border style.
    pub border_style: BorderStyle,
}

impl PaintQuad {
    /// Sets the corner radii of the quad.
    pub fn corner_radii(self, corner_radii: impl Into<Corners<Pixels>>) -> Self {
        Self {
            corner_radii: corner_radii.into(),
            ..self
        }
    }

    /// Sets the border widths of the quad.
    pub fn border_widths(self, border_widths: impl Into<Edges<Pixels>>) -> Self {
        Self {
            border_widths: border_widths.into(),
            ..self
        }
    }

    /// Sets the border color of the quad.
    pub fn border_color(self, border_color: impl Into<Hsla>) -> Self {
        Self {
            border_color: border_color.into(),
            ..self
        }
    }

    /// Sets the background color of the quad.
    pub fn background(self, background: impl Into<Background>) -> Self {
        Self {
            background: background.into(),
            ..self
        }
    }
}

/// Constructs a [`PaintQuad`] with full control over corners and borders.
pub fn quad(
    bounds: Bounds<Pixels>,
    corner_radii: impl Into<Corners<Pixels>>,
    background: impl Into<Background>,
    border_widths: impl Into<Edges<Pixels>>,
    border_color: impl Into<Hsla>,
    border_style: BorderStyle,
) -> PaintQuad {
    PaintQuad {
        bounds,
        corner_radii: corner_radii.into(),
        background: background.into(),
        border_widths: border_widths.into(),
        border_color: border_color.into(),
        border_style,
    }
}

/// Constructs a solid or gradient filled [`PaintQuad`] with zero borders.
pub fn fill(bounds: impl Into<Bounds<Pixels>>, background: impl Into<Background>) -> PaintQuad {
    PaintQuad {
        bounds: bounds.into(),
        corner_radii: Corners::all(Pixels::ZERO),
        background: background.into(),
        border_widths: Edges::all(Pixels::ZERO),
        border_color: transparent_black(),
        border_style: BorderStyle::default(),
    }
}

/// Constructs a 1px outlined [`PaintQuad`] with transparent fill.
pub fn outline(
    bounds: impl Into<Bounds<Pixels>>,
    border_color: impl Into<Hsla>,
    border_style: BorderStyle,
) -> PaintQuad {
    PaintQuad {
        bounds: bounds.into(),
        corner_radii: Corners::all(Pixels::ZERO),
        background: transparent_black().into(),
        border_widths: Edges::all(px(1.0)),
        border_color: border_color.into(),
        border_style,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_pixels_round_as_compositors_do() {
        let pixels = |width, scale| {
            let size = size(px(width), px(0.0)).to_surface_pixels(scale);
            size.width.0
        };
        assert_eq!(pixels(960.0, 1.6), 1536);
        assert_eq!(pixels(1001.0, 1.25), 1251);
        assert_eq!(pixels(1002.0, 1.25), 1253);
        assert_eq!(pixels(1003.0, 2.0), 2006);
    }

    #[test]
    fn shared_string_semantics() {
        let s_static = SharedString::new_static("hello");
        let s_owned: SharedString = String::from("hello").into();
        let s_arc: SharedString = Arc::<str>::from("world").into();
        assert_eq!(s_static, s_owned);
        assert_eq!(s_static, "hello");
        assert_eq!(s_static, *"hello");
        assert_eq!(String::from("hello"), s_static);
        assert!(s_static < s_arc);
        assert_eq!(SharedString::default(), "");
        let cow_static: SharedString = Cow::Borrowed("abc").into();
        let cow_owned: SharedString = Cow::<'static, str>::Owned(String::from("abc")).into();
        assert_eq!(cow_static, cow_owned);
    }

    #[test]
    fn device_pixel_snapping_and_adjacent_bounds() {
        assert_eq!(snap_to_device_pixel(px(10.3), 2.0), px(10.5));
        assert_eq!(snap_to_device_pixel(px(10.1), 2.0), px(10.0));
        assert_eq!(snap_to_device_pixel(px(10.1), 0.0), px(10.1));
        assert_eq!(snap_to_device_pixel(px(10.1), f32::NAN), px(10.1));

        // Positive tiny span must never collapse to zero width.
        let (left, right) = snapped_span(px(10.05), px(10.10), 2.0);
        assert!(right > left);
        assert_eq!(left, px(10.0));
        assert_eq!(right, px(10.5));

        let a = bounds(point(px(0.0), px(0.0)), size(px(10.3), px(20.0))).snap(2.0);
        let b = bounds(point(px(10.3), px(0.0)), size(px(10.0), px(20.0))).snap(2.0);
        assert_eq!(a.right(), b.left());
    }

    #[test]
    fn bounds_containment_centering_and_pod() {
        let outer = bounds(point(px(10.0), px(20.0)), size(px(100.0), px(80.0)));
        let inner = Bounds::centered_in(size(px(40.0), px(20.0)), outer);
        assert_eq!(inner.origin, point(px(40.0), px(50.0)));
        assert!(inner.is_contained_within(&outer));
        assert!(!outer.is_contained_within(&inner));

        let centered = Bounds::centered_at(point(px(50.0), px(50.0)), size(px(20.0), px(10.0)));
        assert_eq!(centered.origin, point(px(40.0), px(45.0)));

        // Pure numeric #[repr(C)] types round-trip through bytemuck::bytes_of.
        let p = point(px(1.5), px(2.5));
        let p2: Point<Pixels> = *bytemuck::from_bytes(bytemuck::bytes_of(&p));
        assert_eq!(p, p2);
        let c = rgba(0x11223344);
        let c2: Rgba = *bytemuck::from_bytes(bytemuck::bytes_of(&c));
        assert_eq!(c, c2);
        let h = hsla(0.5, 0.25, 0.75, 0.9);
        let h2: Hsla = *bytemuck::from_bytes(bytemuck::bytes_of(&h));
        assert_eq!(h, h2);
    }

    #[test]
    fn color_conversions_and_backgrounds() {
        assert_eq!(Rgba::try_from("#f09").unwrap(), rgba(0xff0099ff));
        assert_eq!(Rgba::try_from("#f09f").unwrap(), rgba(0xff0099ff));
        assert_eq!(Rgba::try_from("#ff0099").unwrap(), rgba(0xff0099ff));
        assert_eq!(Rgba::try_from(" #DeAdbEeF ").unwrap(), rgba(0xdeadbeef));
        assert!(Rgba::try_from("123456").is_err());

        let bg = linear_gradient(
            90.0,
            linear_color_stop(red(), 0.0),
            linear_color_stop(blue(), 1.0),
        )
        .color_space(ColorSpace::Oklab);
        assert!(!bg.is_transparent());
        assert!(bg.opacity(0.0).is_transparent());

        let q = fill(
            bounds(point(px(0.0), px(0.0)), size(px(10.0), px(10.0))),
            red(),
        );
        assert_eq!(q.border_widths, Edges::all(Pixels::ZERO));
        let o = outline(q.bounds, white(), BorderStyle::Dashed);
        assert_eq!(o.border_widths, Edges::all(px(1.0)));
        assert_eq!(o.border_style, BorderStyle::Dashed);
    }

    #[test]
    fn units_and_grid_placement() {
        assert_eq!(Pixels::try_from("12.5px").unwrap(), px(12.5));
        assert_eq!(Rems::try_from("1.5rem").unwrap(), rems(1.5));
        assert_eq!(DefiniteLength::try_from("50%").unwrap(), relative(0.5));
        assert_eq!(Length::try_from("auto").unwrap(), auto());
        use taffy::prelude::TaffyGridSpan;
        let gp: taffy::GridPlacement = GridPlacement::Span(3).into();
        assert_eq!(gp, taffy::GridPlacement::from_span(3));
        assert!(
            (phi()
                .to_pixels(AbsoluteLength::Pixels(px(100.0)), px(16.0))
                .0
                - 61.8034)
                .abs()
                < 1e-3
        );
    }

    #[test]
    fn device_bounds_to_pixels_preserves_negative_origins_and_clamps_corner_radii() {
        let dev_bounds = Bounds {
            origin: Point {
                x: DevicePixels(-40),
                y: DevicePixels(-24),
            },
            size: Size {
                width: DevicePixels(200),
                height: DevicePixels(100),
            },
        };
        let logical = dev_bounds.to_pixels(2.0);
        assert_eq!(logical.origin, point(px(-20.0), px(-12.0)));
        assert_eq!(logical.size, size(px(100.0), px(50.0)));

        let corners = Corners {
            top_left: px(50.0),
            top_right: px(10.0),
            bottom_right: px(-5.0),
            bottom_left: px(25.0),
        };
        let clamped = corners.clamp_radii_for_quad_size(size(px(40.0), px(30.0)));
        assert_eq!(
            clamped,
            Corners {
                top_left: px(15.0),
                top_right: px(10.0),
                bottom_right: px(0.0),
                bottom_left: px(15.0),
            }
        );

        let zero_clamped = corners.clamp_radii_for_quad_size(size(px(0.0), px(20.0)));
        assert_eq!(zero_clamped, Corners::all(px(0.0)));

        let nan_corners = Corners {
            top_left: px(f32::NAN),
            top_right: px(5.0),
            bottom_right: px(-f32::NAN),
            bottom_left: px(25.0),
        };
        let nan_clamped = nan_corners.clamp_radii_for_quad_size(size(px(20.0), px(20.0)));
        assert_eq!(
            nan_clamped,
            Corners {
                top_left: px(0.0),
                top_right: px(5.0),
                bottom_right: px(0.0),
                bottom_left: px(10.0),
            }
        );
        assert!(!nan_clamped.top_left.0.is_nan());
        assert!(!nan_clamped.bottom_right.0.is_nan());
    }

    #[test]
    fn pixels_and_scaled_pixels_eq_ord_hash_coherence() {
        use std::collections::hash_map::DefaultHasher;
        use std::collections::{BTreeSet, HashSet};

        fn hash_of<T: Hash>(value: &T) -> u64 {
            let mut h = DefaultHasher::new();
            value.hash(&mut h);
            h.finish()
        }

        let raw_samples = [
            f32::NEG_INFINITY,
            -10.0,
            -0.0,
            0.0,
            10.0,
            f32::INFINITY,
            f32::NAN,
            -f32::NAN,
            f32::from_bits(0x7fc0_0001),
            f32::from_bits(0x7f80_0001),
        ];

        let px_samples: Vec<Pixels> = raw_samples.iter().copied().map(Pixels).collect();
        for a in &px_samples {
            assert_eq!(a, a);
            assert_eq!(a.cmp(a), Ordering::Equal);
            for b in &px_samples {
                assert_eq!(a == b, a.cmp(b) == Ordering::Equal);
                assert_eq!(a.partial_cmp(b), Some(a.cmp(b)));
                if a == b {
                    assert_eq!(hash_of(a), hash_of(b));
                }
            }
        }
        assert_eq!(px(-0.0), px(0.0));
        assert_eq!(px(-0.0).cmp(&px(0.0)), Ordering::Equal);
        assert_eq!(hash_of(&px(-0.0)), hash_of(&px(0.0)));
        assert_eq!(px(f32::NAN), px(f32::from_bits(0x7fc0_0001)));
        assert_eq!(
            hash_of(&px(f32::NAN)),
            hash_of(&px(f32::from_bits(0x7fc0_0001)))
        );

        let btree: BTreeSet<Pixels> = px_samples.iter().copied().collect();
        let hashset: HashSet<Pixels> = px_samples.iter().copied().collect();
        assert_eq!(btree.len(), hashset.len());

        let scaled_samples: Vec<ScaledPixels> =
            raw_samples.iter().copied().map(ScaledPixels).collect();
        for a in &scaled_samples {
            assert_eq!(a, a);
            assert_eq!(a.cmp(a), Ordering::Equal);
            for b in &scaled_samples {
                assert_eq!(a == b, a.cmp(b) == Ordering::Equal);
                assert_eq!(a.partial_cmp(b), Some(a.cmp(b)));
                if a == b {
                    assert_eq!(hash_of(a), hash_of(b));
                }
            }
        }
        assert_eq!(ScaledPixels(-0.0), ScaledPixels(0.0));
        assert_eq!(hash_of(&ScaledPixels(-0.0)), hash_of(&ScaledPixels(0.0)));

        let s_btree: BTreeSet<ScaledPixels> = scaled_samples.iter().copied().collect();
        let s_hashset: HashSet<ScaledPixels> = scaled_samples.iter().copied().collect();
        assert_eq!(s_btree.len(), s_hashset.len());
    }
}
