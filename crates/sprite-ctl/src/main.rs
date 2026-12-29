//! Standalone `sprite-ctl` command-line client for Sprite.

#[cfg(not(unix))]
compile_error!("sprite-ctl requires Unix");

mod cli;
mod local_socket;
mod panes;
mod surface;
mod timeouts;

#[cfg(test)]
mod tests;

use std::process::ExitCode;

use cli::{Invocation, USAGE, parse_arguments};
use panes::{run as run_panes, run_config_print, run_config_reload};
use surface::{run_surface_focus, run_surface_open, run_token_register};

fn main() -> ExitCode {
    match parse_arguments(std::env::args_os().skip(1)) {
        Ok(Invocation::NoArgs) => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
        Ok(Invocation::PaneControl(args)) => ExitCode::from(run_panes(
            &args,
            &mut std::io::stdout().lock(),
            &mut std::io::stderr().lock(),
        )),
        Ok(Invocation::ConfigReload(window)) => ExitCode::from(run_config_reload(
            window.as_deref(),
            &mut std::io::stdout().lock(),
            &mut std::io::stderr().lock(),
        )),
        Ok(Invocation::ConfigPrint(args)) => ExitCode::from(run_config_print(
            &args,
            &mut std::io::stdout().lock(),
            &mut std::io::stderr().lock(),
        )),
        Ok(Invocation::SurfaceOpen(args)) => ExitCode::from(run_surface_open(
            &args,
            std::io::stdin(),
            std::io::stdout(),
            &mut std::io::stderr().lock(),
        ) as u8),
        Ok(Invocation::SurfaceFocus(target)) => ExitCode::from(run_surface_focus(
            target,
            &mut std::io::stdout().lock(),
            &mut std::io::stderr().lock(),
        ) as u8),
        Ok(Invocation::TokenRegister(args)) => ExitCode::from(run_token_register(
            &args,
            &mut std::io::stdout().lock(),
            &mut std::io::stderr().lock(),
        ) as u8),
        Ok(Invocation::Help) => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(Invocation::Version) => {
            println!("sprite-ctl {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("sprite-ctl: {error}");
            eprintln!("\n{USAGE}");
            ExitCode::from(2)
        }
    }
}
