#![cfg(target_os = "linux")]

use nix::sys::{
    signal::{Signal, kill},
    wait::{WaitPidFlag, WaitStatus, waitpid},
};
use nix::unistd::Pid;
use sprite_term::{SessionConfig, TerminalEvent, TerminalSession};
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn failed_waiter_start_reaps_the_launched_child() {
    run_isolated(true);
}

#[test]
fn successful_waiter_start_reaps_the_launched_child() {
    run_isolated(false);
}

fn run_isolated(fault: bool) {
    let directory =
        std::env::temp_dir().join(format!("sprite-startup-{}-{fault}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let library = directory.join("waiter_fault.so");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/startup");
    assert!(
        Command::new("cc")
            .args(["-shared", "-fPIC", "-Wall", "-Werror"])
            .arg(fixture.join("waiter_fault.c"))
            .args(["-o"])
            .arg(&library)
            .args(["-ldl", "-pthread"])
            .status()
            .unwrap()
            .success()
    );
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "isolated_startup_probe", "--nocapture"])
        .env("LD_PRELOAD", &library)
        .env("SPRITE_C05_PID", directory.join("child.pid"))
        .env("SPRITE_C05_INJECTED", directory.join("injected"))
        .env("SPRITE_C05_PROBE", if fault { "fault" } else { "control" });
    if fault {
        command.env("SPRITE_C05_FAULT", "1");
    } else {
        command.env_remove("SPRITE_C05_FAULT");
    }
    let mut child = command.spawn().unwrap();
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > Duration::from_secs(20) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!(
                "isolated startup probe exceeded its watchdog; fixture self-exits after ten seconds"
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    std::fs::remove_dir_all(directory).unwrap();
    assert!(status.success(), "isolated startup probe failed: {status}");
}

struct OwnedFixture(Pid);
impl Drop for OwnedFixture {
    fn drop(&mut self) {
        // waitpid confirms this subprocess still owns an unreaped child before any cleanup signal.
        if matches!(
            waitpid(self.0, Some(WaitPidFlag::WNOHANG)),
            Ok(WaitStatus::StillAlive)
        ) {
            let _ = kill(self.0, Signal::SIGKILL);
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if !matches!(
                    waitpid(self.0, Some(WaitPidFlag::WNOHANG)),
                    Ok(WaitStatus::StillAlive)
                ) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[test]
fn isolated_startup_probe() {
    let Ok(mode) = std::env::var("SPRITE_C05_PROBE") else {
        return;
    };
    let fault = mode == "fault";
    let pid_path = std::env::var("SPRITE_C05_PID").unwrap();
    let started = Instant::now();
    let mut spawned = TerminalSession::spawn(SessionConfig::command(
        "/usr/bin/python3",
        vec![OsString::from(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/startup/child.py"),
        )],
    ))
    .unwrap();
    while !Path::new(&pid_path).exists() {
        assert!(started.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(10));
    }
    let fixture = OwnedFixture(Pid::from_raw(
        std::fs::read_to_string(&pid_path).unwrap().parse().unwrap(),
    ));
    let event = spawned.events.next_blocking().unwrap();
    if fault {
        assert!(Path::new(&std::env::var("SPRITE_C05_INJECTED").unwrap()).exists());
        assert!(
            matches!(event, TerminalEvent::Error(ref error) if error.operation == "spawn_child_waiter"),
            "{event:?}"
        );
    } else {
        assert!(matches!(event, TerminalEvent::Ready), "{event:?}");
    }
    spawned
        .session
        .begin_shutdown()
        .unwrap()
        .unwrap()
        .wait()
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "startup and shutdown exceeded their bounded budget"
    );
    assert!(
        !Path::new(&format!("/proc/{}", fixture.0)).exists(),
        "launched child survived failed startup or was not reaped"
    );
    assert_eq!(
        waitpid(fixture.0, Some(WaitPidFlag::WNOHANG)),
        Err(nix::errno::Errno::ECHILD),
        "session did not reap its direct child"
    );
}
