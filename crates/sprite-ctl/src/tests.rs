use std::ffi::OsString;
#[cfg(unix)]
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::net::Shutdown;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;

use crate::cli::{
    ConfigPrintArgs, Invocation, Rgb, SurfaceOpenArgs, SurfacePosition, SurfaceSide,
    TokenRegisterArgs, parse_arguments, parse_hex,
};
#[cfg(unix)]
use crate::local_socket::{SocketKey, next_line};
use crate::panes::{Operation, Side, run_config_print, socket_path, window_of};
#[cfg(unix)]
use crate::panes::{PROTOCOL, Request, ask, exchange, failure, response};
use crate::surface::{
    VERSION, build_focus_message, build_open_message, build_token_message, versioned,
};
use crate::timeouts::{AFTER_CLAIM, CLIENT_TIMEOUT, REPLY_TIMEOUT};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let ordinal = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("sc-{label}-{}-{ordinal}", std::process::id()));
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.path).ok();
    }
}

fn parsed(arguments: &[&str]) -> Result<Invocation, crate::cli::UsageError> {
    parse_arguments(arguments.iter().map(OsString::from))
}

#[test]
fn cli_no_arguments_returns_no_args_variant() -> TestResult {
    let empty: [&str; 0] = [];
    assert_eq!(parsed(&empty).map_err(|e| e.0)?, Invocation::NoArgs);
    Ok(())
}

#[test]
fn cli_help_and_version_are_parsed() -> TestResult {
    assert_eq!(parsed(&["--help"]).map_err(|e| e.0)?, Invocation::Help);
    assert_eq!(parsed(&["-h"]).map_err(|e| e.0)?, Invocation::Help);
    assert_eq!(
        parsed(&["--version"]).map_err(|e| e.0)?,
        Invocation::Version
    );
    assert_eq!(parsed(&["-V"]).map_err(|e| e.0)?, Invocation::Version);
    Ok(())
}

#[test]
fn cli_rejects_desktop_window_flags_and_unknown_commands() {
    assert!(parsed(&["-e", "sh"]).is_err());
    assert!(parsed(&["--config", "/tmp/x.toml"]).is_err());
    assert!(parsed(&["--nonsense"]).is_err());
    assert!(parsed(&["panes"]).is_err());
    assert!(parsed(&["panes", "write"]).is_err());
    assert!(parsed(&["config"]).is_err());
    assert!(parsed(&["config", "reboot"]).is_err());
    assert!(parsed(&["config", "reload", "--now"]).is_err());
    assert!(parsed(&["surface"]).is_err());
    assert!(parsed(&["surface", "close"]).is_err());
    assert!(parsed(&["token"]).is_err());
    assert!(parsed(&["token", "list"]).is_err());
}

#[test]
fn cli_parses_panes_subcommands_and_validates_operands() -> TestResult {
    assert_eq!(
        parsed(&["panes", "list"]).map_err(|e| e.0)?,
        Invocation::PaneControl(crate::panes::Args {
            window: None,
            operation: Operation::List,
        })
    );
    assert_eq!(
        parsed(&[
            "panes",
            "read",
            "--pane",
            "w:1",
            "--lines",
            "50",
            "--surface",
            "3"
        ])
        .map_err(|e| e.0)?,
        Invocation::PaneControl(crate::panes::Args {
            window: None,
            operation: Operation::Read {
                pane: "w:1".to_owned(),
                lines: Some(50),
                surface: Some(3),
            },
        })
    );
    assert_eq!(
        parsed(&["panes", "watch", "--panes", "w:0,w:2"]).map_err(|e| e.0)?,
        Invocation::PaneControl(crate::panes::Args {
            window: None,
            operation: Operation::Watch {
                panes: Some(vec!["w:0".to_owned(), "w:2".to_owned()]),
            },
        })
    );
    assert_eq!(
        parsed(&[
            "panes", "create", "--window", "w", "--beside", "w:0", "--side", "right"
        ])
        .map_err(|e| e.0)?,
        Invocation::PaneControl(crate::panes::Args {
            window: Some("w".to_owned()),
            operation: Operation::Create {
                beside: Some("w:0".to_owned()),
                side: Some(Side::Right),
            },
        })
    );
    assert_eq!(
        parsed(&["panes", "rename", "--pane", "w:0", "--clear"]).map_err(|e| e.0)?,
        Invocation::PaneControl(crate::panes::Args {
            window: None,
            operation: Operation::Rename {
                pane: "w:0".to_owned(),
                label: None,
            },
        })
    );
    assert_eq!(
        parsed(&[
            "panes", "move", "--pane", "w:0", "--beside", "w:1", "--side", "down"
        ])
        .map_err(|e| e.0)?,
        Invocation::PaneControl(crate::panes::Args {
            window: None,
            operation: Operation::Move {
                pane: "w:0".to_owned(),
                beside: Some("w:1".to_owned()),
                side: Some(Side::Down),
            },
        })
    );
    assert_eq!(
        parsed(&["panes", "focus", "--pane", "w:0"]).map_err(|e| e.0)?,
        Invocation::PaneControl(crate::panes::Args {
            window: None,
            operation: Operation::Focus {
                pane: "w:0".to_owned(),
            },
        })
    );
    assert_eq!(
        parsed(&[
            "panes", "resize", "--pane", "w:0", "--side", "left", "--pixels", "120"
        ])
        .map_err(|e| e.0)?,
        Invocation::PaneControl(crate::panes::Args {
            window: None,
            operation: Operation::Resize {
                pane: "w:0".to_owned(),
                side: Side::Left,
                pixels: 120,
            },
        })
    );
    assert_eq!(
        parsed(&["panes", "close", "--pane", "w:0"]).map_err(|e| e.0)?,
        Invocation::PaneControl(crate::panes::Args {
            window: None,
            operation: Operation::Close {
                pane: "w:0".to_owned(),
            },
        })
    );
    assert_eq!(
        parsed(&["panes", "input", "--pane", "w:0", "--key", "enter"]).map_err(|e| e.0)?,
        Invocation::PaneControl(crate::panes::Args {
            window: None,
            operation: Operation::Input {
                pane: "w:0".to_owned(),
                text: None,
                key: Some("enter".to_owned()),
            },
        })
    );

    assert!(parsed(&["panes", "read", "--pane", "7"]).is_err());
    assert!(parsed(&["panes", "watch", "--panes", "w:0,v:1"]).is_err());
    assert!(
        parsed(&[
            "panes", "rename", "--pane", "w:0", "--label", "a", "--clear"
        ])
        .is_err()
    );
    assert!(parsed(&["panes", "input", "--pane", "w:0", "--key", "bogus"]).is_err());
    Ok(())
}

#[test]
fn cli_parses_config_surface_and_token_commands() -> TestResult {
    assert_eq!(
        parsed(&["config", "reload", "--window", "abc"]).map_err(|e| e.0)?,
        Invocation::ConfigReload(Some("abc".to_owned()))
    );
    assert_eq!(
        parsed(&[
            "config",
            "print",
            "--config",
            "/tmp/c.toml",
            "--window",
            "abc"
        ])
        .map_err(|e| e.0)?,
        Invocation::ConfigPrint(ConfigPrintArgs {
            path: Some(PathBuf::from("/tmp/c.toml")),
            window: Some("abc".to_owned()),
        })
    );
    assert_eq!(
        parsed(&[
            "surface",
            "open",
            "--dock",
            "bottom",
            "--size",
            "300",
            "--no-focus"
        ])
        .map_err(|e| e.0)?,
        Invocation::SurfaceOpen(SurfaceOpenArgs {
            position: SurfacePosition::Dock,
            side: SurfaceSide::Bottom,
            size: 300,
            focus: false,
        })
    );
    assert_eq!(
        parsed(&["surface", "focus", "42"]).map_err(|e| e.0)?,
        Invocation::SurfaceFocus(Some(42))
    );
    assert_eq!(
        parsed(&["surface", "focus"]).map_err(|e| e.0)?,
        Invocation::SurfaceFocus(None)
    );
    assert_eq!(
        parsed(&[
            "token",
            "register",
            "scm.added",
            "#40a02b",
            "Added",
            "lines"
        ])
        .map_err(|e| e.0)?,
        Invocation::TokenRegister(TokenRegisterArgs {
            name: "scm.added".to_owned(),
            default: Rgb {
                r: 0x40,
                g: 0xa0,
                b: 0x2b,
            },
            description: "Added lines".to_owned(),
        })
    );

    assert!(parsed(&["surface", "open"]).is_err());
    assert!(parsed(&["surface", "open", "--fill", "--overlay"]).is_err());
    assert!(parsed(&["surface", "open", "--fill", "--size", "10"]).is_err());
    assert!(parsed(&["surface", "open", "--fill", "--size", "5000"]).is_err());
    assert!(parsed(&["surface", "focus", "notnum"]).is_err());
    assert!(parsed(&["token", "register", "a", "red"]).is_err());
    assert!(parse_hex("#12345z").is_none());
    assert_eq!(
        parse_hex("#a1B2c3"),
        Some(Rgb {
            r: 0xa1,
            g: 0xb2,
            b: 0xc3
        })
    );
    Ok(())
}

#[test]
fn socket_paths_and_window_ids_match_protocol() {
    let dir = PathBuf::from("/tmp/sprite");
    assert_eq!(
        socket_path(&dir, "w123"),
        PathBuf::from("/tmp/sprite/window-w123.sock")
    );
    assert_eq!(window_of("window-w123.sock"), Some("w123"));
    assert_eq!(window_of("window-.sock"), None);
    assert_eq!(window_of("abc.surface.sock"), None);
    assert_eq!(
        CLIENT_TIMEOUT,
        REPLY_TIMEOUT + AFTER_CLAIM + Duration::from_secs(1)
    );
}

#[cfg(unix)]
#[test]
fn panes_unix_socket_round_trip_matches_wire_protocol() -> TestResult {
    let scratch = ScratchDir::new("panes")?;
    let sock = socket_path(&scratch.path, "w1");
    let listener = UnixListener::bind(&sock)?;

    let server = std::thread::spawn(move || -> Result<(), std::io::Error> {
        let (mut stream, _) = listener.accept()?;
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line)?;
        let req: Request = serde_json::from_str(&line).map_err(std::io::Error::other)?;
        assert_eq!(req.protocol, PROTOCOL);
        assert_eq!(req.window, "w1");
        assert_eq!(
            req.operation,
            Operation::Read {
                pane: "w1:0".to_owned(),
                lines: Some(25),
                surface: None,
            }
        );
        let resp = response(&req.id, "ok", json!({"pane": "w1:0"}));
        writeln!(stream, "{resp}")?;
        Ok(())
    });

    let answer = ask(
        &scratch.path,
        "w1",
        Operation::Read {
            pane: "w1:0".to_owned(),
            lines: Some(25),
            surface: None,
        },
    )?;
    assert_eq!(answer["protocol"], PROTOCOL);
    assert_eq!(answer["outcome"], "ok");
    assert_eq!(answer["result"]["pane"], "w1:0");
    server.join().map_err(|_| "server panicked")??;
    Ok(())
}

#[cfg(unix)]
#[test]
fn panes_exchange_handles_mismatched_id_and_oversized_request() -> TestResult {
    let scratch = ScratchDir::new("mismatch")?;
    let sock = socket_path(&scratch.path, "w2");
    let listener = UnixListener::bind(&sock)?;
    let server = std::thread::spawn(move || -> Result<(), std::io::Error> {
        let (mut stream, _) = listener.accept()?;
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line)?;
        writeln!(stream, "{}", failure("wrong-id", "ok"))?;
        Ok(())
    });

    let answer = ask(&scratch.path, "w2", Operation::List)?;
    assert_eq!(answer["outcome"], "outcome_unknown");
    server.join().map_err(|_| "server panicked")??;

    let too_big = "x".repeat(9000);
    assert!(exchange(&sock, &too_big, Duration::from_secs(1)).is_err());
    Ok(())
}

#[test]
fn surface_wire_messages_frame_open_focus_and_token() {
    let args = SurfaceOpenArgs {
        position: SurfacePosition::Dock,
        side: SurfaceSide::Right,
        size: 320,
        focus: false,
    };
    let open = build_open_message(
        "w1:3",
        &args,
        json!({"version": 1, "root": {"kind": "box"}}),
    );
    assert_eq!(open["type"], "open");
    assert_eq!(open["version"], VERSION);
    assert_eq!(open["pane"], "w1:3");
    assert_eq!(open["position"], "dock");
    assert_eq!(open["side"], "right");
    assert_eq!(open["size"], 320);
    assert_eq!(open["focus"], false);

    assert_eq!(
        build_focus_message("w1:3", None),
        json!({"type": "focus", "pane": "w1:3", "target": "terminal"})
    );
    assert_eq!(
        build_focus_message("w1:3", Some(9)),
        json!({"type": "focus", "pane": "w1:3", "target": 9})
    );

    let token = build_token_message(&TokenRegisterArgs {
        name: "ui.accent".to_owned(),
        default: Rgb {
            r: 0x01,
            g: 0xab,
            b: 0xff,
        },
        description: "Accent".to_owned(),
    });
    assert_eq!(
        token,
        json!({
            "type": "token",
            "name": "ui.accent",
            "default": "#01abff",
            "description": "Accent",
        })
    );
    assert_eq!(versioned(json!({"type": "close"}))["version"], VERSION);
}

#[cfg(unix)]
#[test]
fn next_line_reads_stream_lines_and_eof_via_poll() -> TestResult {
    let (ours, mut peer) = UnixStream::pair()?;
    let mut reader = BufReader::new(ours);
    peer.write_all(b"first\nsecond\n")?;
    assert_eq!(
        next_line(&mut reader, 1024, Duration::from_secs(1))?.as_deref(),
        Some("first")
    );
    assert_eq!(
        next_line(&mut reader, 1024, Duration::from_secs(1))?.as_deref(),
        Some("second")
    );
    peer.shutdown(Shutdown::Write)?;
    assert_eq!(next_line(&mut reader, 1024, Duration::from_secs(1))?, None);
    Ok(())
}

#[test]
fn config_print_explicit_file_succeeds_or_exits_four_on_missing() -> TestResult {
    let scratch = ScratchDir::new("cfg")?;
    let existing = scratch.path.join("sprite.toml");
    std::fs::write(&existing, "[font]\nsize = 15.0\n")?;

    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_config_print(
        &ConfigPrintArgs {
            path: Some(existing.clone()),
            window: None,
        },
        &mut out,
        &mut err,
    );
    assert_eq!(code, 0);
    assert!(err.is_empty());
    let stdout = String::from_utf8(out)?;
    assert_eq!(
        stdout,
        format!("# {}\n[font]\nsize = 15.0\n", existing.display())
    );

    let missing = scratch.path.join("missing.toml");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = run_config_print(
        &ConfigPrintArgs {
            path: Some(missing.clone()),
            window: None,
        },
        &mut out,
        &mut err,
    );
    assert_eq!(code, 4);
    assert!(out.is_empty());
    let stderr = String::from_utf8(err)?;
    assert!(
        stderr.starts_with(&format!(
            "sprite-ctl: {} could not be read: ",
            missing.display()
        )),
        "{stderr}"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn socket_key_generates_64_lowercase_hex_chars() -> TestResult {
    let key = SocketKey::generate()?.to_hex();
    assert_eq!(key.len(), 64);
    assert!(key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    let mut reader = BufReader::new(key.as_bytes());
    let mut buf = String::new();
    reader.read_to_string(&mut buf)?;
    assert_eq!(buf, key);
    Ok(())
}
