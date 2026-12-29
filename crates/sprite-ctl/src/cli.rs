//! Command-line parsing for `sprite-ctl`.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

/// An RGB colour parsed from `#rrggbb`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// Where in its pane a Surface sits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SurfacePosition {
    Fill,
    Dock,
    Overlay,
}

impl SurfacePosition {
    pub fn name(self) -> &'static str {
        match self {
            Self::Fill => "fill",
            Self::Dock => "dock",
            Self::Overlay => "overlay",
        }
    }
}

/// Which edge a dock takes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SurfaceSide {
    Left,
    Right,
    Bottom,
}

impl SurfaceSide {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "left" => Self::Left,
            "right" => Self::Right,
            "bottom" => Self::Bottom,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Bottom => "bottom",
        }
    }
}

/// Validated dock size in logical pixels (`64..=4096`, default `240`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DockSize(f32);

impl DockSize {
    pub fn pixels(self) -> f32 {
        self.0
    }
}

impl Default for DockSize {
    fn default() -> Self {
        Self(240.0)
    }
}

impl TryFrom<f32> for DockSize {
    type Error = &'static str;

    fn try_from(pixels: f32) -> Result<Self, Self::Error> {
        if (64.0..=4096.0).contains(&pixels) {
            Ok(Self(pixels))
        } else {
            Err("size is between 64 and 4096 pixels")
        }
    }
}

/// What the command line asked for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Invocation {
    /// Invoked with no arguments: print usage to stderr and exit 2.
    NoArgs,
    /// Ask a window to re-read its configuration file.
    ConfigReload(Option<String>),
    /// Pane Control client command.
    PaneControl(crate::panes::Args),
    /// Print the configuration that is actually in effect.
    ConfigPrint(ConfigPrintArgs),
    /// Open a Surface from JSON on stdin.
    SurfaceOpen(SurfaceOpenArgs),
    /// Hand the keyboard to this pane's terminal, or to the Surface named.
    SurfaceFocus(Option<u64>),
    /// Register a colour token.
    TokenRegister(TokenRegisterArgs),
    Help,
    Version,
}

/// Which configuration `config print` should describe.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ConfigPrintArgs {
    /// Read this file instead of asking the window, or of discovery.
    pub path: Option<PathBuf>,
    /// The window to ask, when the command can't tell which.
    pub window: Option<String>,
}

/// Where to open a Surface, and whether it takes the keyboard.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SurfaceOpenArgs {
    pub position: SurfacePosition,
    pub side: SurfaceSide,
    pub size: u32,
    pub focus: bool,
}

/// Arguments for `token register`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TokenRegisterArgs {
    pub name: String,
    pub default: Rgb,
    pub description: String,
}

/// Why a command line could not be acted on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageError(pub String);

impl std::fmt::Display for UsageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

pub const USAGE: &str = "\
sprite-ctl — command-line client for Sprite

    sprite-ctl panes <command>       list/read/watch/create/rename/move/focus/resize/close/input
    sprite-ctl config reload         re-read the configuration file in a window
    sprite-ctl config print          print the settings that are actually in effect
    sprite-ctl surface open …        draw native UI in this pane from a description on stdin
    sprite-ctl surface focus [ID]    hand the keyboard to this pane's terminal, or to Surface ID
    sprite-ctl token register <name> <#rrggbb> [description]
                                     add a colour token the theme can override

Options for `config reload` and `config print`:
    --window <id>                    the window to ask, when several are running
    --config <path>                  (print only) describe this file instead

Pane commands name panes by address, <window>:<pane>, as `panes list` prints
them. `panes list` covers every running window. `panes create` and the config
commands ask the window they run in, or the only one running, or --window.

Options for `surface open` (one position is required):
    --fill                           in place of the grid
    --dock left|right|bottom         in a strip beside or under the grid
    --overlay                        floating over the grid
    --size <px>                      a dock's width, or a bottom dock's height
                                     (64-4096, default 240)
    --no-focus                       open without taking the keyboard

For `surface open`, standard input carries the description as JSON, then any
number of further JSON documents: a description replaces the Surface;
{\"type\":\"focus\"} hands the keyboard back; {\"type\":\"close\"} closes it, as
does closing standard input. Events arrive on standard output, one JSON line
each.

The JSON goes to standard output and diagnostics to standard error. Exit status:
0 ok, 2 bad arguments, 3 not in a window, 4 no window could be reached, 5 the
window refused or the outcome is unknown.";

/// Reads `#rrggbb` (or `rrggbb`) into an [`Rgb`].
pub fn parse_hex(text: &str) -> Option<Rgb> {
    let digits = text.trim().strip_prefix('#').unwrap_or(text.trim());
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |from: usize| u8::from_str_radix(&digits[from..from + 2], 16).ok();
    Some(Rgb {
        r: channel(0)?,
        g: channel(2)?,
        b: channel(4)?,
    })
}

/// Reads a command line, without acting on any of it.
pub fn parse_arguments<I, S>(arguments: I) -> Result<Invocation, UsageError>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut arguments = arguments.into_iter().map(Into::into);

    let Some(first) = arguments.next() else {
        return Ok(Invocation::NoArgs);
    };

    match text(&first).as_deref() {
        Some("--help" | "-h") => Ok(Invocation::Help),
        Some("--version" | "-V") => Ok(Invocation::Version),
        Some("config") => {
            let Some(sub) = arguments.next() else {
                return Err(UsageError(
                    "config needs a command, such as: reload".to_owned(),
                ));
            };
            match text(&sub).as_deref() {
                Some("print") => config_print(arguments).map(Invocation::ConfigPrint),
                Some("reload") => config_reload(arguments).map(Invocation::ConfigReload),
                Some(other) => Err(UsageError(format!("unknown config command: {other}"))),
                None => Err(UsageError("arguments must be valid text".to_owned())),
            }
        }
        Some("panes") => {
            let Some(sub) = arguments.next() else {
                return Err(UsageError(
                    "panes needs a command, such as: list".to_owned(),
                ));
            };
            match text(&sub).as_deref() {
                Some(other) => crate::panes::parse(other, arguments).map(Invocation::PaneControl),
                None => Err(UsageError("arguments must be valid text".to_owned())),
            }
        }
        Some("surface") => match arguments.next().as_deref().and_then(text).as_deref() {
            Some("open") => Ok(Invocation::SurfaceOpen(surface_open(arguments)?)),
            Some("focus") => match arguments.next() {
                None => Ok(Invocation::SurfaceFocus(None)),
                Some(id) => match id.to_string_lossy().parse::<u64>() {
                    Ok(id) => Ok(Invocation::SurfaceFocus(Some(id))),
                    Err(_) => Err(UsageError(format!(
                        "surface focus takes a Surface id, not {}",
                        id.to_string_lossy()
                    ))),
                },
            },
            Some(other) => Err(UsageError(format!("unknown surface command: {other}"))),
            None => Err(UsageError(
                "surface needs a command, such as: open".to_owned(),
            )),
        },
        Some("token") => match arguments.next().as_deref().and_then(text).as_deref() {
            Some("register") => Ok(Invocation::TokenRegister(token_register(arguments)?)),
            Some(other) => Err(UsageError(format!("unknown token command: {other}"))),
            None => Err(UsageError(
                "token needs a command, such as: register".to_owned(),
            )),
        },
        Some(other) => Err(UsageError(format!("unknown argument: {other}"))),
        None => Err(UsageError("arguments must be valid text".to_owned())),
    }
}

fn config_print(arguments: impl Iterator<Item = OsString>) -> Result<ConfigPrintArgs, UsageError> {
    let mut parsed = ConfigPrintArgs::default();
    let mut arguments = arguments;

    while let Some(argument) = arguments.next() {
        match text(&argument).as_deref() {
            Some("--config") => {
                let path = arguments
                    .next()
                    .ok_or_else(|| UsageError("--config needs a path".to_owned()))?;
                if path.is_empty() {
                    return Err(UsageError("--config needs a path".to_owned()));
                }
                parsed.path = Some(PathBuf::from(path));
            }
            Some("--window") => parsed.window = Some(window_id(&mut arguments)?),
            Some(other) => return Err(UsageError(format!("unknown option: {other}"))),
            None => return Err(UsageError("arguments must be valid text".to_owned())),
        }
    }
    Ok(parsed)
}

fn config_reload(
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<Option<String>, UsageError> {
    let mut window = None;
    while let Some(argument) = arguments.next() {
        match text(&argument).as_deref() {
            Some("--window") => window = Some(window_id(&mut arguments)?),
            _ => {
                return Err(UsageError(format!(
                    "config reload takes only --window, but was given {}",
                    argument.to_string_lossy()
                )));
            }
        }
    }
    Ok(window)
}

fn window_id(arguments: &mut impl Iterator<Item = OsString>) -> Result<String, UsageError> {
    arguments
        .next()
        .and_then(|value| text(&value))
        .filter(|value| !value.is_empty())
        .ok_or_else(|| UsageError("--window needs a window id".to_owned()))
}

fn surface_open(
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<SurfaceOpenArgs, UsageError> {
    let mut position = None;
    let mut side = SurfaceSide::Left;
    let mut size = DockSize::default().pixels() as u32;
    let mut focus = true;
    while let Some(argument) = arguments.next() {
        match text(&argument).as_deref() {
            Some("--fill") => set_position(&mut position, SurfacePosition::Fill)?,
            Some("--overlay") => set_position(&mut position, SurfacePosition::Overlay)?,
            Some("--dock") => {
                set_position(&mut position, SurfacePosition::Dock)?;
                let name = arguments
                    .next()
                    .and_then(|value| text(&value))
                    .ok_or_else(|| {
                        UsageError("--dock needs a side: left, right, or bottom".to_owned())
                    })?;
                side = SurfaceSide::parse(&name).ok_or_else(|| {
                    UsageError(format!("--dock takes left, right, or bottom, not {name}"))
                })?;
            }
            Some("--size") => {
                let pixels = number(&mut arguments, "--size")?;
                size = DockSize::try_from(pixels as f32)
                    .map_err(|why| UsageError(format!("--{why}")))?
                    .pixels() as u32;
            }
            Some("--no-focus") => focus = false,
            _ => {
                return Err(UsageError(format!(
                    "unknown option: {}",
                    argument.to_string_lossy()
                )));
            }
        }
    }
    let position = position.ok_or_else(|| {
        UsageError(
            "surface open needs a position: --fill, --dock left|right|bottom, or --overlay"
                .to_owned(),
        )
    })?;
    Ok(SurfaceOpenArgs {
        position,
        side,
        size,
        focus,
    })
}

fn set_position(
    slot: &mut Option<SurfacePosition>,
    position: SurfacePosition,
) -> Result<(), UsageError> {
    if slot.is_some() {
        return Err(UsageError("surface open takes one position".to_owned()));
    }
    *slot = Some(position);
    Ok(())
}

fn token_register(
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<TokenRegisterArgs, UsageError> {
    let name = arguments
        .next()
        .and_then(|value| text(&value))
        .ok_or_else(|| {
            UsageError(
                "token register needs a name, a #rrggbb default, and a description".to_owned(),
            )
        })?;
    let default = arguments
        .next()
        .and_then(|value| text(&value))
        .and_then(|value| parse_hex(&value))
        .ok_or_else(|| UsageError(format!("token register {name} needs a #rrggbb default")))?;
    let description = arguments
        .filter_map(|value| text(&value))
        .collect::<Vec<String>>()
        .join(" ");
    Ok(TokenRegisterArgs {
        name,
        default,
        description,
    })
}

fn number(arguments: &mut impl Iterator<Item = OsString>, option: &str) -> Result<u64, UsageError> {
    let value = arguments
        .next()
        .ok_or_else(|| UsageError(format!("{option} needs a number")))?;
    text(&value)
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| UsageError(format!("{option} needs a number")))
}

fn text(value: &OsStr) -> Option<String> {
    value.to_str().map(str::to_owned)
}
