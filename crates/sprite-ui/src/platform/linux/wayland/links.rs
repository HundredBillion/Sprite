//! Opening links in the user's browser.

use std::os::unix::process::CommandExt as _;
use std::process::{Command, Stdio};

/// The links that tests opened, with their tokens. Tests start no browser.
#[cfg(test)]
pub(super) static OPENED: std::sync::Mutex<Vec<(String, Option<String>)>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(test)]
pub(super) fn open(url: &str, token: Option<&str>) {
    let opened = (url.to_owned(), token.map(str::to_owned));
    OPENED.lock().expect("links").push(opened);
}

/// Opens `url`. `token` lets the browser come to the front.
#[cfg(not(test))]
pub(super) fn open(url: &str, token: Option<&str>) {
    let mut command = command(url, token);
    let opened = command.spawn().and_then(|mut child| {
        // `xdg-open` can run for as long as the browser does.
        std::thread::Builder::new()
            .name("sprite-link".to_owned())
            .spawn(move || child.wait().ok())
    });
    if let Err(error) = opened {
        eprintln!("sprite: could not open a link with xdg-open: {error}");
    }
}

fn command(url: &str, token: Option<&str>) -> Command {
    let mut command = Command::new("xdg-open");
    command
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Interrupting Sprite in a terminal must not stop the browser.
        .process_group(0);
    if let Some(token) = token {
        command.env("XDG_ACTIVATION_TOKEN", token);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_browser_gets_the_link_and_the_token() {
        let command = command("https://example.com/?a=1&b=2", Some("token"));
        assert_eq!(command.get_program(), "xdg-open");
        let arguments: Vec<_> = command.get_args().collect();
        assert_eq!(arguments, ["https://example.com/?a=1&b=2"]);
        let token = command.get_envs().next().expect("token");
        assert_eq!(token.0, "XDG_ACTIVATION_TOKEN");
        assert_eq!(token.1, Some("token".as_ref()));
    }
}
