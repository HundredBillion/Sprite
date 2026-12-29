//! `sprite-ctl surface` and `sprite-ctl token`: the Surface Channel client.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

#[cfg(unix)]
use std::io::{self, BufRead, BufReader};
use std::io::{Read, Write};
#[cfg(unix)]
use std::net::Shutdown;
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[cfg(unix)]
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use serde_json::{Value, json};

use crate::cli::{SurfaceOpenArgs, TokenRegisterArgs};
use crate::panes::PANE_VARIABLE;
#[cfg(unix)]
use crate::timeouts::bound_client;

pub const SOCKET_VARIABLE: &str = "SPRITE_SURFACE_SOCKET";
pub const KEY_VARIABLE: &str = "SPRITE_SURFACE_KEY";
pub const VERSION: u64 = 1;

#[cfg(unix)]
const RECEIVE_BUFFER: usize = 1024 * 1024;

/// What the command should exit with.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Exit {
    Ok = 0,
    Usage = 2,
    /// Not running inside a Sprite window, so there is nothing to ask.
    NoWindow = 3,
    /// The window's socket could not be reached or did not answer.
    Unreachable = 4,
    /// The window answered, but refused.
    Refused = 5,
}

#[cfg(unix)]
struct SocketReader(UnixStream);

#[cfg(unix)]
fn widen_receive_buffer(stream: &UnixStream) {
    let size = RECEIVE_BUFFER as nix::libc::c_int;
    // SAFETY: `stream` owns an open descriptor for the length of this call,
    // and `size` is a valid `c_int` that outlives it.
    unsafe {
        nix::libc::setsockopt(
            stream.as_raw_fd(),
            nix::libc::SOL_SOCKET,
            nix::libc::SO_RCVBUF,
            std::ptr::from_ref(&size).cast(),
            size_of::<nix::libc::c_int>() as nix::libc::socklen_t,
        );
    }
}

#[cfg(unix)]
impl Read for SocketReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        #[cfg(target_os = "macos")]
        {
            use nix::errno::Errno;

            // Darwin can leave a blocking recv asleep after the peer half-closes.
            // Poll readiness first; the finite wait rechecks without expiring an idle Surface.
            loop {
                let mut descriptors = [PollFd::new(self.0.as_fd(), PollFlags::POLLIN)];
                match poll(&mut descriptors, 1000_u16) {
                    Ok(0) | Err(Errno::EINTR) => continue,
                    Ok(_) => break,
                    Err(error) => return Err(error.into()),
                }
            }
        }
        self.0.read(buffer)
    }
}

#[cfg(unix)]
fn send_line(stream: &UnixStream, line: &str) -> bool {
    let mut writer = stream;
    writeln!(writer, "{line}")
        .and_then(|()| writer.flush())
        .is_ok()
}

pub fn versioned(mut message: Value) -> Value {
    if let Some(object) = message.as_object_mut() {
        object.entry("version").or_insert(Value::from(VERSION));
    }
    message
}

struct Credentials {
    socket: String,
    key: String,
    pane: String,
}

fn credentials(errors: &mut dyn Write) -> Result<Credentials, Exit> {
    let environment = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let (Some(socket), Some(key)) = (environment(SOCKET_VARIABLE), environment(KEY_VARIABLE))
    else {
        writeln!(
            errors,
            "sprite-ctl: not running inside a Sprite window, so there is no pane to draw in\n\
             (this command reads {SOCKET_VARIABLE} and {KEY_VARIABLE}, which a Sprite window \
             sets for the sessions it starts)"
        )
        .ok();
        return Err(Exit::NoWindow);
    };
    let Some(pane) = environment(PANE_VARIABLE) else {
        writeln!(
            errors,
            "sprite-ctl: {PANE_VARIABLE} is not set, so there is no pane to draw in"
        )
        .ok();
        return Err(Exit::NoWindow);
    };
    Ok(Credentials { socket, key, pane })
}

#[cfg(unix)]
fn connect(socket: &str, errors: &mut dyn Write) -> Result<UnixStream, Exit> {
    UnixStream::connect(std::path::Path::new(socket)).map_err(|error| {
        writeln!(
            errors,
            "sprite-ctl: could not reach this window's surface channel: {error}"
        )
        .ok();
        Exit::Unreachable
    })
}

#[cfg(unix)]
fn open_exchange(socket: &str, errors: &mut dyn Write) -> Result<UnixStream, Exit> {
    let stream = connect(socket, errors)?;
    bound_client(&stream).ok();
    Ok(stream)
}

#[cfg(unix)]
fn first_line(reader: &mut impl BufRead, errors: &mut dyn Write) -> Result<Value, Exit> {
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
        writeln!(
            errors,
            "sprite-ctl: the window closed the connection without answering"
        )
        .ok();
        return Err(Exit::Unreachable);
    }
    Ok(serde_json::from_str(line.trim()).unwrap_or_else(|_| Value::String(line.trim().to_owned())))
}

fn refused(verdict: &Value, errors: &mut dyn Write) -> Exit {
    let reason = verdict
        .get("reason")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| verdict.to_string());
    writeln!(errors, "sprite-ctl: {reason}").ok();
    Exit::Refused
}

#[cfg(unix)]
struct CancellableInput<Fd> {
    input: Fd,
    cancellation: UnixStream,
    canceled: Arc<AtomicBool>,
}

#[cfg(unix)]
impl<Fd: AsFd> Read for CancellableInput<Fd> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        loop {
            let mut descriptors = [
                PollFd::new(self.cancellation.as_fd(), PollFlags::POLLIN),
                PollFd::new(self.input.as_fd(), PollFlags::POLLIN),
            ];
            match poll(&mut descriptors, PollTimeout::NONE) {
                Err(nix::errno::Errno::EINTR) => continue,
                Err(error) => return Err(error.into()),
                Ok(_) => {}
            }
            if self.canceled.load(Ordering::Acquire)
                || descriptors[0]
                    .revents()
                    .is_some_and(|flags| !flags.is_empty())
            {
                self.canceled.store(true, Ordering::Release);
                return Err(io::Error::other("surface channel closed"));
            }
            if descriptors[1]
                .revents()
                .is_some_and(|flags| !flags.is_empty())
            {
                return nix::unistd::read(self.input.as_fd().as_raw_fd(), buffer)
                    .map_err(io::Error::from);
            }
        }
    }
}

#[cfg(not(unix))]
pub fn run_surface_open(
    _args: &SurfaceOpenArgs,
    _input: impl Read,
    _out: impl Write + Send + 'static,
    errors: &mut dyn Write,
) -> Exit {
    writeln!(
        errors,
        "sprite-ctl: surface channel is only available on Unix; use `sprite` on Windows"
    )
    .ok();
    Exit::Unreachable
}

#[cfg(unix)]
pub fn run_surface_open(
    args: &SurfaceOpenArgs,
    input: impl AsFd,
    out: impl Write + Send + 'static,
    errors: &mut dyn Write,
) -> Exit {
    let (cancellation, cancel_events) = match UnixStream::pair() {
        Ok(pair) => pair,
        Err(error) => {
            writeln!(
                errors,
                "sprite-ctl: could not monitor standard input: {error}"
            )
            .ok();
            return Exit::Unreachable;
        }
    };
    let canceled = Arc::new(AtomicBool::new(false));
    let input = CancellableInput {
        input,
        cancellation,
        canceled: Arc::clone(&canceled),
    };
    run_surface_open_reader(
        args,
        input,
        canceled,
        Box::new(move || drop(cancel_events)),
        out,
        errors,
    )
}

#[cfg(unix)]
fn run_surface_open_reader(
    args: &SurfaceOpenArgs,
    input: impl Read,
    canceled: Arc<AtomicBool>,
    cancel_input: Box<dyn FnOnce() + Send>,
    mut out: impl Write + Send + 'static,
    errors: &mut dyn Write,
) -> Exit {
    let credentials = match credentials(errors) {
        Ok(credentials) => credentials,
        Err(exit) => return exit,
    };
    let mut documents =
        serde_json::Deserializer::from_reader(BufReader::new(input)).into_iter::<Value>();
    let description = match documents.next() {
        Some(Ok(description)) => description,
        Some(Err(error)) => {
            writeln!(
                errors,
                "sprite-ctl: the description on standard input is not JSON: {error}"
            )
            .ok();
            return Exit::Usage;
        }
        None => {
            writeln!(
                errors,
                "sprite-ctl: nothing arrived on standard input; a surface needs a description"
            )
            .ok();
            return Exit::Usage;
        }
    };
    let open = build_open_message(&credentials.pane, args, description);

    let stream = match connect(&credentials.socket, errors) {
        Ok(stream) => stream,
        Err(exit) => return exit,
    };
    widen_receive_buffer(&stream);
    let Ok(mut reader) = stream
        .try_clone()
        .map(|socket| BufReader::new(SocketReader(socket)))
    else {
        writeln!(
            errors,
            "sprite-ctl: could not read from the surface channel"
        )
        .ok();
        return Exit::Unreachable;
    };
    if !send_line(&stream, &format!("{} {open}", credentials.key)) {
        writeln!(
            errors,
            "sprite-ctl: the window closed the connection before the surface opened"
        )
        .ok();
        return Exit::Unreachable;
    }
    let verdict = match first_line(&mut reader, errors) {
        Ok(verdict) => verdict,
        Err(exit) => return exit,
    };
    if verdict.get("type").and_then(Value::as_str) != Some("opened") {
        return refused(&verdict, errors);
    }
    if writeln!(out, "{verdict}")
        .and_then(|()| out.flush())
        .is_err()
    {
        stream.shutdown(Shutdown::Both).ok();
        return Exit::Ok;
    }

    let event_canceled = Arc::clone(&canceled);
    let events = std::thread::spawn(move || {
        for line in reader.by_ref().lines() {
            let Ok(line) = line else { break };
            if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
                break;
            }
        }
        reader.get_ref().0.shutdown(Shutdown::Both).ok();
        event_canceled.store(true, Ordering::Release);
        cancel_input();
    });
    let mut bad_input = false;
    for document in documents {
        if canceled.load(Ordering::Acquire) {
            break;
        }
        let message = match document {
            Ok(value) if value.get("type").is_some() => value,
            Ok(value) => json!({ "type": "update", "description": value }),
            Err(error) => {
                writeln!(errors, "sprite-ctl: standard input is not JSON: {error}").ok();
                bad_input = true;
                break;
            }
        };
        if !send_line(&stream, &versioned(message).to_string()) {
            stream.shutdown(Shutdown::Both).ok();
            break;
        }
    }
    stream.shutdown(Shutdown::Write).ok();
    events.join().ok();
    if bad_input { Exit::Usage } else { Exit::Ok }
}

pub fn build_open_message(pane: &str, args: &SurfaceOpenArgs, description: Value) -> Value {
    json!({
        "type": "open",
        "version": VERSION,
        "pane": pane,
        "position": args.position.name(),
        "side": args.side.name(),
        "size": args.size,
        "focus": args.focus,
        "description": description,
    })
}

pub fn build_focus_message(pane: &str, target: Option<u64>) -> Value {
    let target = match target {
        Some(id) => json!(id),
        None => json!("terminal"),
    };
    json!({ "type": "focus", "pane": pane, "target": target })
}

pub fn build_token_message(args: &TokenRegisterArgs) -> Value {
    json!({
        "type": "token",
        "name": args.name,
        "default": format!("#{:02x}{:02x}{:02x}", args.default.r, args.default.g, args.default.b),
        "description": args.description,
    })
}

#[cfg(not(unix))]
pub fn run_surface_focus(
    _target: Option<u64>,
    _out: &mut dyn Write,
    errors: &mut dyn Write,
) -> Exit {
    writeln!(
        errors,
        "sprite-ctl: surface channel is only available on Unix; use `sprite` on Windows"
    )
    .ok();
    Exit::Unreachable
}

#[cfg(unix)]
pub fn run_surface_focus(target: Option<u64>, out: &mut dyn Write, errors: &mut dyn Write) -> Exit {
    let credentials = match credentials(errors) {
        Ok(credentials) => credentials,
        Err(exit) => return exit,
    };
    let message = build_focus_message(&credentials.pane, target);
    one_exchange(&credentials, &message, "focused", out, errors)
}

#[cfg(not(unix))]
pub fn run_token_register(
    _args: &TokenRegisterArgs,
    _out: &mut dyn Write,
    errors: &mut dyn Write,
) -> Exit {
    writeln!(
        errors,
        "sprite-ctl: surface channel is only available on Unix; use `sprite` on Windows"
    )
    .ok();
    Exit::Unreachable
}

#[cfg(unix)]
pub fn run_token_register(
    args: &TokenRegisterArgs,
    out: &mut dyn Write,
    errors: &mut dyn Write,
) -> Exit {
    let credentials = match credentials(errors) {
        Ok(credentials) => credentials,
        Err(exit) => return exit,
    };
    let message = build_token_message(args);
    one_exchange(&credentials, &message, "registered", out, errors)
}

#[cfg(unix)]
fn one_exchange(
    credentials: &Credentials,
    message: &Value,
    expected: &str,
    out: &mut dyn Write,
    errors: &mut dyn Write,
) -> Exit {
    let stream = match open_exchange(&credentials.socket, errors) {
        Ok(stream) => stream,
        Err(exit) => return exit,
    };
    let Ok(mut reader) = stream.try_clone().map(BufReader::new) else {
        writeln!(
            errors,
            "sprite-ctl: could not read from the surface channel"
        )
        .ok();
        return Exit::Unreachable;
    };
    if !send_line(
        &stream,
        &format!("{} {}", credentials.key, versioned(message.clone())),
    ) {
        writeln!(
            errors,
            "sprite-ctl: the window closed the connection without answering"
        )
        .ok();
        return Exit::Unreachable;
    }
    stream.shutdown(Shutdown::Write).ok();
    let verdict = match first_line(&mut reader, errors) {
        Ok(verdict) => verdict,
        Err(exit) => return exit,
    };
    if verdict.get("type").and_then(Value::as_str) != Some(expected) {
        return refused(&verdict, errors);
    }
    writeln!(out, "{verdict}").ok();
    Exit::Ok
}
