//! `sprite-ctl panes …` and `sprite-ctl config …`: the Pane Control client.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Write;
#[cfg(unix)]
use std::io::{BufReader, Read};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cli::{ConfigPrintArgs, UsageError};
use crate::local_socket::runtime_directory;
#[cfg(unix)]
use crate::local_socket::{SocketKey, next_line};
#[cfg(unix)]
use crate::timeouts::CLIENT_TIMEOUT;

pub const PROTOCOL: &str = "sprite-pane-control/2";
pub const PANE_VARIABLE: &str = "SPRITE_PANE";
pub const MAX_PANES: usize = 128;
pub const MAX_REQUEST_BYTES: usize = 8192;
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub protocol: String,
    pub id: String,
    pub window: String,
    pub operation: Operation,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_open: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    List,
    Read {
        pane: String,
        #[serde(default)]
        lines: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        surface: Option<u64>,
    },
    Watch {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        panes: Option<Vec<String>>,
    },
    Create {
        #[serde(default)]
        beside: Option<String>,
        #[serde(default)]
        side: Option<Side>,
    },
    Rename {
        pane: String,
        label: Option<String>,
    },
    Move {
        pane: String,
        #[serde(default)]
        beside: Option<String>,
        #[serde(default)]
        side: Option<Side>,
    },
    Focus {
        pane: String,
    },
    Resize {
        pane: String,
        side: Side,
        pixels: u32,
    },
    Close {
        pane: String,
    },
    Input {
        pane: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        key: Option<String>,
    },
    ConfigReload,
    ConfigPrint,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Left,
    Right,
    Up,
    Down,
}

impl Operation {
    pub fn pane(&self) -> Option<&str> {
        match self {
            Self::List
            | Self::Create { .. }
            | Self::Watch { .. }
            | Self::ConfigReload
            | Self::ConfigPrint => None,
            Self::Read { pane, .. }
            | Self::Rename { pane, .. }
            | Self::Move { pane, .. }
            | Self::Focus { pane }
            | Self::Resize { pane, .. }
            | Self::Close { pane }
            | Self::Input { pane, .. } => Some(pane),
        }
    }

    pub fn valid(&self) -> bool {
        match self {
            Self::Rename { label, .. } => label
                .as_ref()
                .is_none_or(|s| s.len() <= 256 && !s.chars().any(char::is_control)),
            Self::Resize { .. } => true,
            Self::Create { beside, side } | Self::Move { beside, side, .. } => {
                beside.is_some() == side.is_some()
            }
            Self::Input { text, key, .. } => match (text, key) {
                (Some(text), None) => !text.is_empty() && text.len() <= 4096,
                (None, Some(key)) => matches!(
                    key.as_str(),
                    "enter"
                        | "tab"
                        | "escape"
                        | "backspace"
                        | "up"
                        | "down"
                        | "left"
                        | "right"
                        | "ctrl-c"
                        | "ctrl-d"
                ),
                _ => false,
            },
            Self::Watch { panes } => panes
                .as_ref()
                .is_none_or(|panes| !panes.is_empty() && panes.len() <= MAX_PANES),
            Self::List
            | Self::Read { .. }
            | Self::Focus { .. }
            | Self::Close { .. }
            | Self::ConfigReload
            | Self::ConfigPrint => true,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Args {
    pub window: Option<String>,
    pub operation: Operation,
}

pub fn response(id: &str, outcome: &str, result: Value) -> Value {
    json!({"protocol": PROTOCOL, "id": id, "outcome": outcome, "result": result})
}

pub fn failure(id: &str, outcome: &str) -> Value {
    response(id, outcome, Value::Null)
}

pub fn socket_path(directory: &Path, window: &str) -> PathBuf {
    directory.join(format!("window-{window}.sock"))
}

pub fn window_of(file_name: &str) -> Option<&str> {
    file_name
        .strip_prefix("window-")?
        .strip_suffix(".sock")
        .filter(|id| !id.is_empty())
}

pub fn parse(verb: &str, arguments: impl Iterator<Item = OsString>) -> Result<Args, UsageError> {
    let mut words = arguments;
    let mut options = HashMap::new();
    while let Some(word) = words.next() {
        let flag = word
            .into_string()
            .map_err(|_| UsageError("arguments must be valid text".into()))?;
        let value = if flag == "--clear" {
            String::new()
        } else {
            words
                .next()
                .and_then(|s| s.into_string().ok())
                .ok_or_else(|| UsageError(format!("{flag} needs a value")))?
        };
        if options.insert(flag.clone(), value).is_some() {
            return Err(UsageError(format!("{flag} given twice")));
        }
    }
    let allowed: &[&str] = match verb {
        "list" => &[],
        "read" => &["--pane", "--lines", "--surface"],
        "watch" => &["--window", "--panes"],
        "create" => &["--window", "--beside", "--side"],
        "rename" => &["--pane", "--label", "--clear"],
        "move" => &["--pane", "--beside", "--side"],
        "focus" | "close" => &["--pane"],
        "resize" => &["--pane", "--side", "--pixels"],
        "input" => &["--pane", "--text", "--key"],
        _ => return Err(UsageError(format!("unknown panes command: {verb}"))),
    };
    if let Some(flag) = options
        .keys()
        .find(|flag| !allowed.contains(&flag.as_str()))
    {
        return Err(UsageError(format!("unknown option: {flag}")));
    }
    let required = |flag: &str| {
        options
            .get(flag)
            .cloned()
            .ok_or_else(|| UsageError(format!("{verb} needs {flag}")))
    };
    let side = options
        .get("--side")
        .map(|s| match s.as_str() {
            "left" => Ok(Side::Left),
            "right" => Ok(Side::Right),
            "up" => Ok(Side::Up),
            "down" => Ok(Side::Down),
            _ => Err(UsageError("--side takes left, right, up or down".into())),
        })
        .transpose()?;
    let operation = match verb {
        "list" => Operation::List,
        "read" => Operation::Read {
            pane: required("--pane")?,
            lines: options
                .get("--lines")
                .map(|s| {
                    s.parse()
                        .map_err(|_| UsageError("--lines needs a number".into()))
                })
                .transpose()?,
            surface: options
                .get("--surface")
                .map(|s| {
                    s.parse()
                        .map_err(|_| UsageError("--surface needs a Surface id".into()))
                })
                .transpose()?,
        },
        "watch" => Operation::Watch {
            panes: options
                .get("--panes")
                .map(|panes| panes.split(',').map(str::to_owned).collect()),
        },
        "create" => Operation::Create {
            beside: options.get("--beside").cloned(),
            side,
        },
        "rename" => {
            if options.contains_key("--label") == options.contains_key("--clear") {
                return Err(UsageError("choose --label TEXT or --clear".into()));
            }
            Operation::Rename {
                pane: required("--pane")?,
                label: options.get("--label").cloned(),
            }
        }
        "move" => Operation::Move {
            pane: required("--pane")?,
            beside: options.get("--beside").cloned(),
            side,
        },
        "focus" => Operation::Focus {
            pane: required("--pane")?,
        },
        "resize" => Operation::Resize {
            pane: required("--pane")?,
            side: side.ok_or_else(|| UsageError("resize needs --side".into()))?,
            pixels: required("--pixels")?
                .parse()
                .map_err(|_| UsageError("--pixels needs a finite nonnegative number".into()))?,
        },
        "close" => Operation::Close {
            pane: required("--pane")?,
        },
        "input" => Operation::Input {
            pane: required("--pane")?,
            text: options.get("--text").cloned(),
            key: options.get("--key").cloned(),
        },
        _ => return Err(UsageError(format!("unknown panes command: {verb}"))),
    };
    if !operation.valid() {
        return Err(UsageError(
            "invalid operation, side, label or input payload".into(),
        ));
    }
    let watched = if let Operation::Watch { panes } = &operation {
        panes.as_deref().unwrap_or_default()
    } else {
        &[]
    };
    if let Some(pane) = operation
        .pane()
        .into_iter()
        .chain(watched.iter().map(String::as_str))
        .find(|pane| pane.split_once(':').is_none())
    {
        return Err(UsageError(format!(
            "{pane} is not a pane address; addresses look like <window>:<pane>"
        )));
    }
    if let [first, rest @ ..] = watched
        && rest.iter().any(|pane| {
            pane.split_once(':').map(|(window, _)| window)
                != first.split_once(':').map(|(window, _)| window)
        })
    {
        return Err(UsageError(
            "watch takes panes of one window; watch each window separately".into(),
        ));
    }
    Ok(Args {
        window: options.get("--window").cloned(),
        operation,
    })
}

#[derive(Debug)]
pub enum ExchangeError {
    NotRunning(String),
    NotSent(String),
    Invalid(String),
    OutcomeUnknown(String),
}

impl std::fmt::Display for ExchangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::NotRunning(message)
        | Self::NotSent(message)
        | Self::Invalid(message)
        | Self::OutcomeUnknown(message)) = self;
        f.write_str(message)
    }
}

impl std::error::Error for ExchangeError {}

pub fn run(args: &Args, out: &mut dyn Write, errors: &mut dyn Write) -> u8 {
    if let Operation::Watch { panes } = &args.operation {
        return run_watch(args.window.as_deref(), panes.as_deref(), out, errors);
    }
    match execute(args) {
        Ok(answer) => {
            let ok = answer.get("outcome").and_then(Value::as_str) == Some("ok");
            if writeln!(out, "{answer}").is_err() {
                return 4;
            }
            if ok { 0 } else { 5 }
        }
        Err(why) => {
            writeln!(errors, "sprite-ctl: {why}").ok();
            4
        }
    }
}

fn execute(args: &Args) -> Result<Value, String> {
    let directory = directory()?;
    if args.operation == Operation::List {
        return Ok(list(&directory));
    }
    let window = match (&args.operation, args.operation.pane()) {
        (_, Some(pane)) => window_of_address(pane)?.to_owned(),
        (
            Operation::Create {
                beside: Some(beside),
                ..
            },
            None,
        ) => window_of_address(beside)?.to_owned(),
        _ => choose_window(&directory, args.window.as_deref())?,
    };
    ask(&directory, &window, args.operation.clone()).map_err(|error| error.to_string())
}

#[cfg(not(unix))]
fn run_watch(
    _window: Option<&str>,
    _panes: Option<&[String]>,
    _out: &mut dyn Write,
    errors: &mut dyn Write,
) -> u8 {
    writeln!(
        errors,
        "sprite-ctl: local socket transport is only available on Unix; use `sprite` on Windows"
    )
    .ok();
    4
}

#[cfg(unix)]
fn run_watch(
    window: Option<&str>,
    panes: Option<&[String]>,
    out: &mut dyn Write,
    errors: &mut dyn Write,
) -> u8 {
    let opened = directory().and_then(|directory| {
        let window = match panes.and_then(<[String]>::first) {
            Some(pane) => window_of_address(pane)?.to_owned(),
            None => choose_window(&directory, window)?,
        };
        let operation = Operation::Watch {
            panes: panes.map(<[String]>::to_vec),
        };
        request(&window, operation)
            .and_then(|(_, line)| send(&socket_path(&directory, &window), &line, CLIENT_TIMEOUT))
            .map_err(|error| named(error, &window).to_string())
    });
    let stream = match opened {
        Ok(stream) => stream,
        Err(why) => {
            writeln!(errors, "sprite-ctl: {why}").ok();
            return 4;
        }
    };
    let mut lines = BufReader::new(stream);
    let mut first = true;
    loop {
        let line = match next_line(&mut lines, MAX_RESPONSE_BYTES, CLIENT_TIMEOUT) {
            Ok(Some(line)) => line,
            Ok(None) => return if first { 5 } else { 0 },
            Err(error) => {
                writeln!(errors, "sprite-ctl: the watch ended: {error}").ok();
                return 5;
            }
        };
        if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
            return 0;
        }
        if std::mem::take(&mut first)
            && serde_json::from_str::<Value>(&line).map_or(true, |answer| answer["outcome"] != "ok")
        {
            return 5;
        }
    }
}

fn list(directory: &Path) -> Value {
    let mut windows = Vec::new();
    let mut panes = Vec::new();
    let mut features: Option<Vec<Value>> = None;
    for window in socket_windows(directory) {
        let Ok(answer) = ask(directory, &window, Operation::List) else {
            continue;
        };
        if answer["outcome"] != "ok" {
            continue;
        }
        if let Some(found) = answer["result"]["panes"].as_array() {
            panes.extend(found.iter().cloned());
        }
        let supported = answer["result"]["features"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        features = Some(match features {
            None => supported,
            Some(common) => common
                .into_iter()
                .filter(|feature| supported.contains(feature))
                .collect(),
        });
        windows.push(window);
    }
    response(
        "list",
        "ok",
        json!({"windows": windows, "panes": panes, "features": features.unwrap_or_default()}),
    )
}

fn window_of_address(address: &str) -> Result<&str, String> {
    address
        .split_once(':')
        .map(|(window, _)| window)
        .filter(|window| !window.is_empty())
        .ok_or_else(|| format!("{address} is not a pane address"))
}

#[cfg(not(unix))]
fn choose_window(_directory: &Path, _asked: Option<&str>) -> Result<String, String> {
    Err("local socket transport is only available on Unix; use `sprite` on Windows".into())
}

#[cfg(unix)]
fn choose_window(directory: &Path, asked: Option<&str>) -> Result<String, String> {
    if let Some(window) = asked {
        return Ok(window.to_owned());
    }
    if let Some(window) = std::env::var(PANE_VARIABLE)
        .ok()
        .and_then(|pane| pane.split_once(':').map(|(window, _)| window.to_owned()))
        .filter(|window| !window.is_empty())
    {
        return Ok(window);
    }
    let mut running: Vec<String> = socket_windows(directory)
        .into_iter()
        .filter(|window| UnixStream::connect(socket_path(directory, window)).is_ok())
        .collect();
    match running.len() {
        0 => Err("no Sprite window is running".into()),
        1 => Ok(running.remove(0)),
        _ => Err(format!(
            "{} Sprite windows are running; choose one with --window <id> ({})",
            running.len(),
            running.join(", ")
        )),
    }
}

fn directory() -> Result<PathBuf, String> {
    runtime_directory().map_err(|error| error.to_string())
}

fn socket_windows(directory: &Path) -> Vec<String> {
    let mut windows: Vec<String> = std::fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            window_of(&name).map(str::to_owned)
        })
        .collect();
    windows.sort();
    windows
}

#[cfg(unix)]
pub fn request(window: &str, operation: Operation) -> Result<(String, String), ExchangeError> {
    let id = SocketKey::generate()
        .map_err(|e| ExchangeError::NotSent(e.to_string()))?
        .to_hex();
    let request = Request {
        protocol: PROTOCOL.into(),
        id: id.clone(),
        window: window.to_owned(),
        operation,
        keep_open: false,
    };
    Ok((id, json!(request).to_string()))
}

fn named(error: ExchangeError, window: &str) -> ExchangeError {
    match error {
        ExchangeError::NotRunning(_) => {
            ExchangeError::NotRunning(format!("window {window} is not running"))
        }
        other @ (ExchangeError::NotSent(_)
        | ExchangeError::Invalid(_)
        | ExchangeError::OutcomeUnknown(_)) => other,
    }
}

#[cfg(not(unix))]
pub fn ask(
    _directory: &Path,
    _window: &str,
    _operation: Operation,
) -> Result<Value, ExchangeError> {
    Err(ExchangeError::NotSent(
        "local socket transport is only available on Unix; use `sprite` on Windows".into(),
    ))
}

#[cfg(unix)]
pub fn ask(directory: &Path, window: &str, operation: Operation) -> Result<Value, ExchangeError> {
    let (id, line) = request(window, operation)?;
    let answer = exchange(&socket_path(directory, window), &line, CLIENT_TIMEOUT)
        .map_err(|error| named(error, window));
    let answer = match answer {
        Ok(answer) => answer,
        Err(ExchangeError::Invalid(_)) => failure(&id, "invalid_request"),
        Err(ExchangeError::OutcomeUnknown(_)) => failure(&id, "outcome_unknown"),
        Err(error) => return Err(error),
    };
    if answer["protocol"] != PROTOCOL || answer["id"] != id.as_str() {
        return Ok(failure(&id, "outcome_unknown"));
    }
    Ok(answer)
}

#[cfg(unix)]
fn send(socket: &Path, line: &str, timeout: Duration) -> Result<UnixStream, ExchangeError> {
    if line.len() + 1 > MAX_REQUEST_BYTES || line.contains('\n') {
        return Err(ExchangeError::Invalid(
            "request exceeds 8 KiB or contains an unencoded newline".into(),
        ));
    }
    let mut stream = UnixStream::connect(socket).map_err(|e| {
        if matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
        ) {
            ExchangeError::NotRunning(e.to_string())
        } else {
            ExchangeError::NotSent(e.to_string())
        }
    })?;
    stream
        .set_read_timeout(Some(timeout))
        .and_then(|()| stream.set_write_timeout(Some(timeout)))
        .map_err(|e| ExchangeError::NotSent(e.to_string()))?;
    writeln!(stream, "{line}").map_err(|e| ExchangeError::OutcomeUnknown(e.to_string()))?;
    Ok(stream)
}

#[cfg(unix)]
pub fn exchange(socket: &Path, line: &str, timeout: Duration) -> Result<Value, ExchangeError> {
    let stream = send(socket, line, timeout)?;
    let mut answer = Vec::new();
    stream
        .take((MAX_RESPONSE_BYTES + 1) as u64)
        .read_to_end(&mut answer)
        .map_err(|e| ExchangeError::OutcomeUnknown(e.to_string()))?;
    if answer.len() > MAX_RESPONSE_BYTES {
        return Err(ExchangeError::OutcomeUnknown(
            "response exceeds 16 MiB".into(),
        ));
    }
    serde_json::from_slice(&answer)
        .map_err(|_| ExchangeError::OutcomeUnknown("invalid protocol response".into()))
}

/// Runs `sprite-ctl config reload`.
pub fn run_config_reload(window: Option<&str>, out: &mut dyn Write, errors: &mut dyn Write) -> u8 {
    let answer = directory().and_then(|directory| {
        let window = choose_window(&directory, window)?;
        ask(&directory, &window, Operation::ConfigReload).map_err(|error| error.to_string())
    });
    match answer {
        Ok(answer) if answer["outcome"] == "ok" => {
            let message = answer["result"]["message"].as_str().unwrap_or_default();
            if answer["result"]["applied"] == true {
                writeln!(out, "{message}").ok();
                0
            } else {
                writeln!(errors, "sprite-ctl: {message}").ok();
                5
            }
        }
        Ok(answer) => {
            writeln!(
                errors,
                "sprite-ctl: the window did not reload: {}",
                answer["outcome"].as_str().unwrap_or("no answer")
            )
            .ok();
            5
        }
        Err(why) => {
            writeln!(
                errors,
                "sprite-ctl: could not ask a window to reload: {why}"
            )
            .ok();
            4
        }
    }
}

/// Runs `sprite-ctl config print`.
pub fn run_config_print(args: &ConfigPrintArgs, out: &mut dyn Write, errors: &mut dyn Write) -> u8 {
    if let Some(path) = &args.path {
        return match std::fs::read_to_string(path) {
            Ok(contents) => {
                writeln!(out, "# {}", path.display()).ok();
                write!(out, "{contents}").ok();
                if !contents.is_empty() && !contents.ends_with('\n') {
                    writeln!(out).ok();
                }
                0
            }
            Err(error) => {
                writeln!(
                    errors,
                    "sprite-ctl: {} could not be read: {error}",
                    path.display()
                )
                .ok();
                4
            }
        };
    }
    let chosen = directory().and_then(|directory| {
        choose_window(&directory, args.window.as_deref()).map(|window| (directory, window))
    });
    let (directory, window) = match chosen {
        Ok(chosen) => chosen,
        Err(_) if args.window.is_none() && no_window_running() => {
            return print_discovered(out, errors);
        }
        Err(why) => {
            writeln!(errors, "sprite-ctl: {why}").ok();
            return 4;
        }
    };
    let answer = match ask(&directory, &window, Operation::ConfigPrint) {
        Ok(answer) if answer["outcome"] == "ok" => answer,
        Ok(answer) => {
            writeln!(
                errors,
                "sprite-ctl: the window did not answer: {}",
                answer["outcome"].as_str().unwrap_or("no answer")
            )
            .ok();
            return 5;
        }
        Err(error) => {
            writeln!(errors, "sprite-ctl: could not ask window {window}: {error}").ok();
            return 4;
        }
    };
    let Some(text) = answer["result"]["settings"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
    else {
        writeln!(errors, "sprite-ctl: invalid configuration response").ok();
        return 5;
    };
    writeln!(out, "# in effect in window {window}").ok();
    write!(out, "{}", text.trim_end()).ok();
    writeln!(out).ok();
    0
}

#[cfg(not(unix))]
fn no_window_running() -> bool {
    true
}

#[cfg(unix)]
fn no_window_running() -> bool {
    std::env::var(PANE_VARIABLE).is_err()
        && directory().is_ok_and(|directory| {
            socket_windows(&directory)
                .into_iter()
                .all(|window| UnixStream::connect(socket_path(&directory, &window)).is_err())
        })
}

fn configuration_path() -> Option<PathBuf> {
    if let Some(base) = std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(base).join("sprite/config.toml"));
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(base) = std::env::var_os("APPDATA").filter(|value| !value.is_empty()) {
            return Some(PathBuf::from(base).join("sprite").join("config.toml"));
        }
        let home = std::env::var_os("USERPROFILE").filter(|value| !value.is_empty())?;
        return Some(
            PathBuf::from(home)
                .join(".config")
                .join("sprite")
                .join("config.toml"),
        );
    }
    #[cfg(not(target_os = "windows"))]
    {
        let home = std::env::var_os("HOME").filter(|value| !value.is_empty())?;
        Some(PathBuf::from(home).join(".config/sprite/config.toml"))
    }
}

fn print_discovered(out: &mut dyn Write, errors: &mut dyn Write) -> u8 {
    let Some(path) = configuration_path() else {
        writeln!(out, "# no configuration file found; defaults in effect").ok();
        return 0;
    };
    match std::fs::read_to_string(&path) {
        Ok(contents) => {
            writeln!(out, "# {} (no window is running)", path.display()).ok();
            write!(out, "{contents}").ok();
            if !contents.is_empty() && !contents.ends_with('\n') {
                writeln!(out).ok();
            }
            0
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            writeln!(out, "# no configuration file found; defaults in effect").ok();
            0
        }
        Err(error) => {
            writeln!(
                errors,
                "sprite-ctl: {} could not be read: {error}",
                path.display()
            )
            .ok();
            4
        }
    }
}
