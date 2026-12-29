//! End-to-end CLI tests for the standalone `sprite-ctl` binary.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

const SPRITE_CTL: &str = env!("CARGO_BIN_EXE_sprite-ctl");

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Outcome {
    status: i32,
    out: String,
    errors: String,
}

fn run(arguments: &[&str], environment: &[(&str, &str)]) -> Result<Outcome, std::io::Error> {
    let mut command = Command::new(SPRITE_CTL);
    command
        .args(arguments)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, value) in environment {
        command.env(name, value);
    }
    let output = command.output()?;
    Ok(Outcome {
        status: output.status.code().unwrap_or(-1),
        out: String::from_utf8_lossy(&output.stdout).into_owned(),
        errors: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn run_with_input(
    arguments: &[&str],
    environment: &[(&str, &str)],
    input: &str,
) -> Result<Outcome, Box<dyn std::error::Error>> {
    let mut child = Command::new(SPRITE_CTL)
        .args(arguments)
        .env_clear()
        .envs(environment.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take()
        && let Err(error) = stdin.write_all(input.as_bytes())
        && error.kind() != std::io::ErrorKind::BrokenPipe
    {
        return Err(error.into());
    }
    let output = child.wait_with_output()?;
    Ok(Outcome {
        status: output.status.code().unwrap_or(-1),
        out: String::from_utf8_lossy(&output.stdout).into_owned(),
        errors: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

struct Runtime {
    root: PathBuf,
}

impl Runtime {
    fn new() -> Result<Self, std::io::Error> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let ordinal = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("sc-e2e-{}-{ordinal}", std::process::id()));
        let sprite_dir = root.join("sprite");
        std::fs::create_dir_all(&sprite_dir)?;
        std::fs::set_permissions(&sprite_dir, std::fs::Permissions::from_mode(0o700))?;
        Ok(Self { root })
    }

    fn environment(&self) -> Vec<(String, String)> {
        let root = self.root.to_string_lossy().into_owned();
        vec![
            ("TMPDIR".to_owned(), root.clone()),
            ("XDG_RUNTIME_DIR".to_owned(), root),
        ]
    }

    fn socket(&self, window: &str) -> PathBuf {
        self.root
            .join("sprite")
            .join(format!("window-{window}.sock"))
    }

    fn window(
        &self,
        id: &str,
        answer: impl Fn(&Value) -> Value + Send + 'static,
    ) -> Result<Arc<Mutex<Vec<String>>>, std::io::Error> {
        let listener = UnixListener::bind(self.socket(id))?;
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let recorder = Arc::clone(&seen);
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_err() || line.is_empty() {
                    continue;
                }
                if let Ok(mut guard) = recorder.lock() {
                    guard.push(line.clone());
                }
                let request: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                writeln!(stream, "{}", answer(&request)).ok();
            }
        });
        Ok(seen)
    }

    fn dead_window(&self, id: &str) -> Result<(), std::io::Error> {
        drop(UnixListener::bind(self.socket(id))?);
        Ok(())
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).ok();
    }
}

fn borrowed(pairs: &[(String, String)]) -> Vec<(&str, &str)> {
    pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect()
}

fn reply(request: &Value, outcome: &str, result: Value) -> Value {
    json!({
        "protocol": "sprite-pane-control/2",
        "id": request["id"],
        "outcome": outcome,
        "result": result,
    })
}

fn one_pane_window(runtime: &Runtime, id: &'static str) -> Result<(), std::io::Error> {
    drop(runtime.window(
        id,
        move |request| match request["operation"]["op"].as_str() {
            Some("list") => reply(
                request,
                "ok",
                json!({"window": id, "panes": [{"id": format!("{id}:0")}]}),
            ),
            Some("create") => reply(request, "ok", json!({"id": format!("{id}:1")})),
            _ => reply(request, "ok", Value::Null),
        },
    )?);
    Ok(())
}

fn surface_server(
    dir: &Path,
    expected_key: &'static str,
    handler: impl FnOnce(std::os::unix::net::UnixStream, String) + Send + 'static,
) -> Result<(PathBuf, std::thread::JoinHandle<()>), std::io::Error> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let ordinal = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let sock = dir.join(format!("surface-{ordinal}.sock"));
    let listener = UnixListener::bind(&sock)?;
    let handle = std::thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept()
            && let Ok(cloned) = stream.try_clone()
        {
            let mut reader = BufReader::new(cloned);
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok()
                && let Some((key, body)) = line.trim_end().split_once(' ')
                && key == expected_key
            {
                handler(stream, body.to_owned());
            }
        }
    });
    Ok((sock, handle))
}

#[test]
fn no_args_prints_usage_to_stderr_and_exits_two() -> TestResult {
    let outcome = run(&[], &[])?;
    assert_eq!(outcome.status, 2);
    assert!(outcome.out.is_empty());
    assert!(outcome.errors.contains("sprite-ctl panes <command>"));
    Ok(())
}

#[test]
fn help_and_version_exit_zero() -> TestResult {
    let help = run(&["--help"], &[])?;
    assert_eq!(help.status, 0);
    assert!(help.out.contains("sprite-ctl panes <command>"));

    let version = run(&["--version"], &[])?;
    assert_eq!(version.status, 0);
    assert!(version.out.starts_with("sprite-ctl "));
    Ok(())
}

#[test]
fn panes_list_watch_close_and_unreachable_exit_codes() -> TestResult {
    let runtime = Runtime::new()?;
    one_pane_window(&runtime, "aaaa")?;
    one_pane_window(&runtime, "bbbb")?;
    runtime.dead_window("cccc")?;

    let list = run(&["panes", "list"], &borrowed(&runtime.environment()))?;
    assert_eq!(list.status, 0, "{}", list.errors);
    let parsed: Value = serde_json::from_str(&list.out)?;
    assert_eq!(parsed["result"]["windows"], json!(["aaaa", "bbbb"]));
    assert_eq!(
        parsed["result"]["panes"],
        json!([{"id": "aaaa:0"}, {"id": "bbbb:0"}])
    );

    let missing = run(
        &["panes", "focus", "--pane", "cccc:0"],
        &borrowed(&runtime.environment()),
    )?;
    assert_eq!(missing.status, 4);
    assert!(missing.errors.contains("is not running"));

    let refuse_runtime = Runtime::new()?;
    drop(refuse_runtime.window("aaaa", |req| reply(req, "gone", Value::Null))?);
    let refused = run(
        &["panes", "close", "--pane", "aaaa:3"],
        &borrowed(&refuse_runtime.environment()),
    )?;
    assert_eq!(refused.status, 5);
    let refused_json: Value = serde_json::from_str(&refused.out)?;
    assert_eq!(refused_json["outcome"], "gone");

    let watch_runtime = Runtime::new()?;
    let watch_listener = UnixListener::bind(watch_runtime.socket("wwww"))?;
    let watch_server = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = watch_listener.accept() {
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).is_ok()
                && let Ok(req) = serde_json::from_str::<Value>(&line)
            {
                let id = req["id"].as_str().unwrap_or("");
                let ack = json!({"protocol": "sprite-pane-control/2", "id": id, "outcome": "ok", "result": {"watching": "all"}});
                writeln!(stream, "{ack}").ok();
                writeln!(stream, "{}", json!({"type": "changed", "pane": "wwww:0"})).ok();
            }
        }
    });
    let watched = run(
        &["panes", "watch", "--window", "wwww"],
        &borrowed(&watch_runtime.environment()),
    )?;
    watch_server.join().map_err(|_| "watch server panicked")?;
    assert_eq!(watched.status, 0, "{}", watched.errors);
    let lines: Vec<&str> = watched.out.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[1].contains("changed"));
    Ok(())
}

#[test]
fn config_reload_and_print_cover_running_explicit_and_discovered_paths() -> TestResult {
    // 1. Running window config print (valid and invalid)
    let runtime = Runtime::new()?;
    drop(runtime.window("aaaa", |req| {
        reply(req, "ok", json!({"settings": "[font]\nsize = 16.0\n"}))
    })?);
    let ok = run(&["config", "print"], &borrowed(&runtime.environment()))?;
    assert_eq!(ok.status, 0, "{}", ok.errors);
    assert!(ok.out.starts_with("# in effect in window aaaa\n"));
    assert!(ok.out.contains("size = 16.0"));

    for bad_settings in [json!(""), json!("   "), json!(42), Value::Null] {
        let bad_rt = Runtime::new()?;
        drop(bad_rt.window("aaaa", move |req| {
            reply(req, "ok", json!({"settings": bad_settings}))
        })?);
        let bad = run(&["config", "print"], &borrowed(&bad_rt.environment()))?;
        assert_eq!(bad.status, 5, "expected exit 5 for invalid settings");
        assert!(bad.out.is_empty());
    }

    // 2. Config reload ok (0) and not applied (5) and no window (4)
    for (applied, expected) in [(true, 0), (false, 5)] {
        let reload_rt = Runtime::new()?;
        drop(reload_rt.window("aaaa", move |req| {
            reply(
                req,
                "ok",
                json!({"applied": applied, "message": "reloaded"}),
            )
        })?);
        let res = run(&["config", "reload"], &borrowed(&reload_rt.environment()))?;
        assert_eq!(res.status, expected);
    }
    let empty_rt = Runtime::new()?;
    let no_win = run(&["config", "reload"], &borrowed(&empty_rt.environment()))?;
    assert_eq!(no_win.status, 4);

    // 3. Explicit --config readable (0) vs missing (4)
    let cfg_path = empty_rt.root.join("custom.toml");
    std::fs::write(&cfg_path, "[scrollback]\nbytes = 1048576\n")?;
    let explicit_ok = run(
        &["config", "print", "--config", &cfg_path.to_string_lossy()],
        &[],
    )?;
    assert_eq!(explicit_ok.status, 0);
    assert_eq!(
        explicit_ok.out,
        format!("# {}\n[scrollback]\nbytes = 1048576\n", cfg_path.display())
    );

    let missing_cfg = empty_rt.root.join("missing.toml");
    let explicit_missing = run(
        &[
            "config",
            "print",
            "--config",
            &missing_cfg.to_string_lossy(),
        ],
        &[],
    )?;
    assert_eq!(explicit_missing.status, 4);
    assert!(explicit_missing.out.is_empty());
    assert!(
        explicit_missing.errors.contains(&format!(
            "sprite-ctl: {} could not be read: ",
            missing_cfg.display()
        )),
        "{}",
        explicit_missing.errors
    );

    // 4. Discovered config when no window running vs no config file
    let mut env_no_cfg = empty_rt.environment();
    env_no_cfg.push((
        "HOME".to_owned(),
        empty_rt.root.to_string_lossy().into_owned(),
    ));
    let no_cfg = run(&["config", "print"], &borrowed(&env_no_cfg))?;
    assert_eq!(no_cfg.status, 0, "{}", no_cfg.errors);
    assert_eq!(
        no_cfg.out.trim(),
        "# no configuration file found; defaults in effect"
    );

    let xdg_dir = empty_rt.root.join("xdg");
    std::fs::create_dir_all(xdg_dir.join("sprite"))?;
    let xdg_file = xdg_dir.join("sprite").join("config.toml");
    std::fs::write(&xdg_file, "profile = \"compact\"\n")?;
    let mut env_xdg = empty_rt.environment();
    env_xdg.push((
        "XDG_CONFIG_HOME".to_owned(),
        xdg_dir.to_string_lossy().into_owned(),
    ));
    let found_cfg = run(&["config", "print"], &borrowed(&env_xdg))?;
    assert_eq!(found_cfg.status, 0, "{}", found_cfg.errors);
    assert!(
        found_cfg
            .out
            .contains(&format!("# {} (no window is running)", xdg_file.display()))
    );
    assert!(found_cfg.out.contains("profile = \"compact\""));
    Ok(())
}

#[test]
fn surface_open_focus_and_token_register_exit_codes() -> TestResult {
    // Exit 3 when not inside a Sprite window
    let outside = run_with_input(&["surface", "open", "--fill"], &[], r#"{"version":1}"#)?;
    assert_eq!(outside.status, 3);
    assert!(outside.errors.contains("SPRITE_SURFACE_SOCKET"));

    // Exit 4 when socket unreachable
    let runtime = Runtime::new()?;
    let bad_env = [
        (
            "SPRITE_SURFACE_SOCKET",
            "/tmp/nonexistent-sprite-surface.sock",
        ),
        ("SPRITE_SURFACE_KEY", "00".repeat(32).leak()),
        ("SPRITE_PANE", "f00d:1"),
    ];
    let unreachable = run_with_input(&["surface", "open", "--fill"], &bad_env, r#"{"version":1}"#)?;
    assert_eq!(unreachable.status, 4);

    // Exit 0 for surface open with streamed events + update + close on stdin EOF
    let key = "abcd1234";
    let (sock, handle) = surface_server(&runtime.root, key, |mut stream, body| {
        let open: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        if open["type"] == "open" && open["pane"] == "f00d:4" {
            writeln!(stream, "{}", json!({"type": "opened", "surface": 7})).ok();
            writeln!(stream, "{}", json!({"type": "focus"})).ok();
            stream.flush().ok();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                line.clear();
            }
        }
    })?;
    let creds = [
        ("SPRITE_SURFACE_SOCKET", sock.to_string_lossy().into_owned()),
        ("SPRITE_SURFACE_KEY", key.to_owned()),
        ("SPRITE_PANE", "f00d:4".to_owned()),
    ];
    let creds_ref: Vec<(&str, &str)> = creds.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let input = "{\"version\":1,\"root\":{\"kind\":\"text\",\"text\":\"hi\"}}\n{\"version\":1,\"root\":{\"kind\":\"text\",\"text\":\"bye\"}}\n";
    let opened = run_with_input(
        &["surface", "open", "--dock", "left", "--size", "220"],
        &creds_ref,
        input,
    )?;
    handle.join().map_err(|_| "surface server panicked")?;
    assert_eq!(opened.status, 0, "{}", opened.errors);
    assert!(opened.out.contains(r#""type":"opened""#));
    assert!(opened.out.contains(r#""type":"focus""#));

    // Exit 5 on refusal for surface focus
    let (focus_sock, focus_handle) = surface_server(&runtime.root, key, |mut stream, body| {
        let msg: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        if msg["type"] == "focus" {
            writeln!(
                stream,
                "{}",
                json!({"type": "refused", "reason": "unknown pane"})
            )
            .ok();
        }
    })?;
    let focus_sock_str = focus_sock.to_string_lossy();
    let focus_creds = [
        ("SPRITE_SURFACE_SOCKET", focus_sock_str.as_ref()),
        ("SPRITE_SURFACE_KEY", key),
        ("SPRITE_PANE", "f00d:99"),
    ];
    let focus_refused = run(&["surface", "focus"], &focus_creds)?;
    focus_handle.join().map_err(|_| "focus server panicked")?;
    assert_eq!(focus_refused.status, 5);
    assert!(focus_refused.errors.contains("unknown pane"));

    // Exit 0 on token register
    let (tok_sock, tok_handle) = surface_server(&runtime.root, key, |mut stream, body| {
        let msg: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        if msg["type"] == "token" && msg["name"] == "demo.label" && msg["default"] == "#c0caf5" {
            writeln!(stream, "{}", json!({"type": "registered"})).ok();
        }
    })?;
    let tok_sock_str = tok_sock.to_string_lossy();
    let tok_creds = [
        ("SPRITE_SURFACE_SOCKET", tok_sock_str.as_ref()),
        ("SPRITE_SURFACE_KEY", key),
        ("SPRITE_PANE", "f00d:4"),
    ];
    let tok_ok = run(
        &[
            "token",
            "register",
            "demo.label",
            "#c0caf5",
            "Row",
            "labels",
        ],
        &tok_creds,
    )?;
    tok_handle.join().map_err(|_| "token server panicked")?;
    assert_eq!(tok_ok.status, 0, "{}", tok_ok.errors);
    assert_eq!(tok_ok.out.trim(), r#"{"type":"registered"}"#);
    Ok(())
}
