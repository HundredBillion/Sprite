//! Client socket timeout constants and helpers.
#![cfg_attr(not(unix), allow(dead_code))]

use std::time::Duration;

#[cfg(unix)]
use std::os::unix::net::UnixStream;

/// How long a connection waits for the window to answer a request.
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// How much longer an asker waits once the window has claimed its request.
pub const AFTER_CLAIM: Duration = Duration::from_secs(10);

/// A client's patience for one exchange: the window's reply wait, its
/// after-claim wait, and a second for the socket.
pub const CLIENT_TIMEOUT: Duration = REPLY_TIMEOUT
    .saturating_add(AFTER_CLAIM)
    .saturating_add(Duration::from_secs(1));

/// Gives a one-exchange client socket `CLIENT_TIMEOUT` on every read and write.
#[cfg(unix)]
pub fn bound_client(stream: &UnixStream) -> std::io::Result<()> {
    stream.set_read_timeout(Some(CLIENT_TIMEOUT))?;
    stream.set_write_timeout(Some(CLIENT_TIMEOUT))
}
