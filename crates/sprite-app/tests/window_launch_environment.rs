use gpui::TestAppContext;
use sprite_app::{Settings, Workspace};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

#[path = "../src/test_blocking_wait.rs"]
mod test_blocking_wait;

const SPRITE: &str = env!("CARGO_BIN_EXE_sprite");
const CHILD: &str = "SPRITE_WINDOW_LAUNCH_TEST_CHILD";

fn quote(value: &Path) -> String {
    format!("'{}'", value.to_str().unwrap().replace('\'', "'\\''"))
}

fn wait(cx: &mut TestAppContext, path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !path.exists() {
        cx.run_until_parked();
        assert!(Instant::now() < deadline, "timed out: {}", path.display());
        test_blocking_wait::pause(Duration::from_millis(5));
    }
    cx.run_until_parked();
}

fn environment(path: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter_map(|line| {
            line.split_once('=')
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
        })
        .collect()
}

#[gpui::test]
fn nested_window_launch_scopes_automatic_credentials(cx: &mut TestAppContext) {
    // Runtime and inherited credentials belong to an isolated process, avoiding test races.
    if std::env::var_os(CHILD).is_none() {
        let directory = std::env::temp_dir().join(format!("sp-launch-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let stdout = directory.join("test.stdout");
        let stderr = directory.join("test.stderr");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "nested_window_launch_scopes_automatic_credentials",
                "--nocapture",
            ])
            .env(CHILD, &directory)
            .env("XDG_RUNTIME_DIR", &directory)
            .env("TMPDIR", &directory)
            .stdout(std::fs::File::create(&stdout).unwrap())
            .stderr(std::fs::File::create(&stderr).unwrap())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!(
                    "window launch subprocess exceeded 60 seconds; logs: {}",
                    directory.display()
                );
            }
            test_blocking_wait::pause(Duration::from_millis(5));
        };
        let log = std::fs::read_to_string(&stdout).unwrap();
        let errors = std::fs::read_to_string(&stderr).unwrap();
        std::fs::remove_dir_all(directory).unwrap();
        println!("{log}");
        assert!(status.success(), "{log}\n{errors}");
        assert!(
            log.contains("1 passed"),
            "exact subprocess filter must run the test"
        );
        return;
    }
    let directory = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
    let mut workspaces = Vec::new();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let parent_env = directory.join("parent-env");
        let shell = format!(
            "env > {temporary} && mv {temporary} {published}; printf 'PARENT_WINDOW_SENTINEL\\n'; sleep 30",
            temporary = quote(&directory.join("parent-env.tmp")),
            published = quote(&parent_env)
        );
        let (_parent, _) = cx.add_window_view(|window, cx| {
            Workspace::new(
                Some(vec!["/bin/sh".into(), "-c".into(), shell.into()]),
                Settings::default(),
                None,
                window,
                cx,
            )
        });
        workspaces.push(_parent);
        wait(cx, &parent_env);
        let inherited = environment(&parent_env);
        for (name, value) in &inherited {
            if name.starts_with("SPRITE_") {
                unsafe {
                    std::env::set_var(name, value);
                }
            }
        }
        let mut failures = Vec::new();
        for (case, observation, inaccessible) in [
            ("disabled", false, false),
            ("enabled", true, false),
            ("listeners_failed", true, true),
        ] {
            if inaccessible {
                let blocked = directory.join("blocked");
                std::fs::write(&blocked, "regular file").unwrap();
                unsafe {
                    std::env::set_var("XDG_RUNTIME_DIR", &blocked);
                    std::env::set_var("TMPDIR", &blocked);
                }
            }
            let env = directory.join(format!("{case}.env"));
            let out = directory.join(format!("{case}.out"));
            let err = directory.join(format!("{case}.err"));
            let status = directory.join(format!("{case}.status"));
            let surface = directory.join(format!("{case}.surface"));
            let surface_out = directory.join(format!("{case}.surface-out"));
            let surface_err = directory.join(format!("{case}.surface-err"));
            let caps = directory.join(format!("{case}.caps"));
            let done = directory.join(format!("{case}.done"));
            let shell = format!(
                "env > {env_tmp} && mv {env_tmp} {env}; printf 'NESTED_{case}_SENTINEL\\n'; {bin} panes snapshot --window > {out} 2> {err}; echo $? > {status}; {bin} surface focus > {surface_out} 2> {surface_err}; echo $? > {surface}; SPRITE_CAPS_RESULT={caps} {probe} --exact surface_capability_probe --nocapture > /dev/null 2>&1; touch {done}; sleep 30",
                env_tmp = quote(&directory.join(format!("{case}.env.tmp"))),
                env = quote(&env),
                bin = quote(Path::new(SPRITE)),
                out = quote(&out),
                err = quote(&err),
                status = quote(&status),
                surface_out = quote(&surface_out),
                surface_err = quote(&surface_err),
                surface = quote(&surface),
                caps = quote(&caps),
                probe = quote(&std::env::current_exe().unwrap()),
                done = quote(&done)
            );
            let mut settings = Settings::default();
            settings.pane_observation.enabled = observation;
            let (_nested, _) = cx.add_window_view(|window, cx| {
                Workspace::new(
                    Some(vec!["/bin/sh".into(), "-c".into(), shell.into()]),
                    settings,
                    None,
                    window,
                    cx,
                )
            });
            workspaces.push(_nested);
            wait(cx, &done);
            let response = std::fs::read_to_string(&out).unwrap();
            let exit = std::fs::read_to_string(&status).unwrap();
            let surface_exit = std::fs::read_to_string(&surface).unwrap();
            let caps_response = std::fs::read_to_string(&caps).unwrap();
            println!(
                "CASE {case}: observation_exit={} parent={} nested={} surface_exit={} capabilities={caps_response}",
                exit.trim(),
                response.contains("PARENT_WINDOW_SENTINEL"),
                response.contains(&format!("NESTED_{case}_SENTINEL")),
                surface_exit.trim()
            );
            if observation && !inaccessible {
                assert_eq!(exit.trim(), "0");
                assert!(
                    response.contains(&format!("NESTED_{case}_SENTINEL")),
                    "{response}"
                );
                assert!(!response.contains("PARENT_WINDOW_SENTINEL"));
            } else if exit.trim() != "3" || !response.is_empty() {
                failures.push(format!(
                    "{case}: expected NoWindow exit3/empty stdout; got {} {response}",
                    exit.trim()
                ));
            } else {
                assert!(
                    std::fs::read_to_string(&err)
                        .unwrap()
                        .contains("not running inside a Sprite window")
                );
            }
            let launched = environment(&env);
            for name in [
                "TERM",
                "TERM_PROGRAM",
                "TERM_PROGRAM_VERSION",
                "COLORTERM",
                "TERMINFO",
                "TERMINFO_DIRS",
            ] {
                assert_eq!(launched.get(name), inherited.get(name), "{case}: {name}");
            }
            assert_eq!(launched.get("TERM_PROGRAM").unwrap(), "Sprite");
            assert_eq!(launched.get("COLORTERM").unwrap(), "truecolor");
            if inaccessible {
                if surface_exit.trim() != "3" || caps_response != "NoWindow" {
                    failures.push(format!(
                        "{case}: expected no Surface endpoint; got {} {caps_response}",
                        surface_exit.trim()
                    ));
                }
                for name in [
                    "SPRITE_OBSERVATION_SOCKET",
                    "SPRITE_OBSERVATION_KEY",
                    "SPRITE_SURFACE_SOCKET",
                    "SPRITE_SURFACE_KEY",
                    "SPRITE_TAB",
                    "SPRITE_PANE",
                ] {
                    if launched.get(name).map(String::as_str) != Some("") {
                        failures.push(format!("{case}: {name} retained parent value"));
                    }
                }
            } else {
                assert_eq!(surface_exit.trim(), "0");
                let caps: serde_json::Value = serde_json::from_str(&caps_response).unwrap();
                assert_eq!(caps["type"], "capabilities");
                assert_eq!(caps["eligible"], true);
                for name in ["SPRITE_SURFACE_SOCKET", "SPRITE_SURFACE_KEY"] {
                    assert_ne!(launched.get(name), inherited.get(name), "{case}: {name}");
                    assert!(!launched.get(name).unwrap().is_empty());
                }
                for name in ["SPRITE_TAB", "SPRITE_PANE"] {
                    assert!(launched.get(name).unwrap().parse::<u64>().is_ok());
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }));
    let cleanups: Vec<_> = workspaces
        .iter()
        .flat_map(|workspace| workspace.update(cx, |workspace, cx| workspace.begin_shutdown(cx)))
        .collect();
    let executor = cx.executor();
    executor.allow_parking();
    executor.block_test(async move {
        for cleanup in cleanups {
            cleanup.await;
        }
    });
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[test]
fn surface_capability_probe() {
    let Some(path) = std::env::var_os("SPRITE_CAPS_RESULT") else {
        return;
    };
    use std::io::{BufRead, BufReader, Write};
    let socket = std::env::var("SPRITE_SURFACE_SOCKET").unwrap_or_default();
    let key = std::env::var("SPRITE_SURFACE_KEY").unwrap_or_default();
    if socket.is_empty() || key.is_empty() {
        std::fs::write(path, "NoWindow").unwrap();
        return;
    }
    let mut stream = std::os::unix::net::UnixStream::connect(socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let message = serde_json::json!({"type":"capabilities", "version":1, "pane":std::env::var("SPRITE_PANE").unwrap().parse::<u64>().unwrap(), "owner_pid":std::process::id(), "return_target":"terminal"});
    writeln!(stream, "{key} {message}").unwrap();
    let mut response = String::new();
    BufReader::new(stream).read_line(&mut response).unwrap();
    std::fs::write(path, response).unwrap();
}
