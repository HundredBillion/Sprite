//! Unix local socket helpers for `sprite-ctl`.

#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::io::{self, BufRead, BufReader, Read};
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
use nix::errno::Errno;
#[cfg(unix)]
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

#[cfg(unix)]
const KEY_BYTES: usize = 32;

/// How often a reader waiting for a quiet peer looks again.
#[cfg(unix)]
pub const READ_RECHECK: Duration = Duration::from_secs(1);

/// A random per-request identifier, wiped when dropped.
#[cfg(unix)]
pub struct SocketKey {
    bytes: [u8; KEY_BYTES],
}

#[cfg(unix)]
impl SocketKey {
    /// Generates a random key from `/dev/urandom`.
    pub fn generate() -> std::io::Result<Self> {
        let mut bytes = [0_u8; KEY_BYTES];
        let mut source = File::open("/dev/urandom")?;
        source.read_exact(&mut bytes)?;
        Ok(Self { bytes })
    }

    /// The key as lowercase hex.
    pub fn to_hex(&self) -> String {
        let mut hex = String::with_capacity(KEY_BYTES * 2);
        for byte in self.bytes {
            hex.push(nibble(byte >> 4));
            hex.push(nibble(byte & 0x0f));
        }
        hex
    }
}

#[cfg(unix)]
impl Drop for SocketKey {
    fn drop(&mut self) {
        self.bytes.fill(0);
        std::hint::black_box(&self.bytes);
    }
}

#[cfg(unix)]
fn nibble(value: u8) -> char {
    char::from_digit(u32::from(value), 16).unwrap_or('0')
}

/// Local socket transport is Unix-only in `sprite-ctl`.
#[cfg(not(unix))]
pub fn runtime_directory() -> std::io::Result<std::path::PathBuf> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "local socket transport is only available on Unix; use `sprite` on Windows",
    ))
}

/// The per-user runtime directory window sockets live in.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn runtime_directory() -> std::io::Result<PathBuf> {
    let base = std::env::var_os("XDG_RUNTIME_DIR").ok_or_else(|| {
        std::io::Error::other(
            "XDG_RUNTIME_DIR is not set, so there is no private directory for the \
             observation socket; observation is unavailable rather than placed \
             somewhere other users could reach",
        )
    })?;
    Ok(PathBuf::from(base).join("sprite"))
}

/// The per-user runtime directory window sockets live in on macOS.
#[cfg(target_os = "macos")]
pub fn runtime_directory() -> std::io::Result<PathBuf> {
    let base = std::env::var_os("TMPDIR").ok_or_else(|| {
        std::io::Error::other(
            "TMPDIR is not set, so there is no private directory for the \
             observation socket; observation is unavailable rather than placed \
             somewhere other users could reach",
        )
    })?;
    Ok(PathBuf::from(base).join("sprite"))
}

/// Waits up to `limit` for `stream` to have something to read: data, the
/// peer's end-of-stream, or an error.
#[cfg(unix)]
pub fn wait_readable(stream: &UnixStream, limit: Duration) -> io::Result<bool> {
    let millis = u16::try_from(limit.as_millis()).unwrap_or(u16::MAX);
    let mut descriptors = [PollFd::new(stream.as_fd(), PollFlags::POLLIN)];
    match poll(&mut descriptors, PollTimeout::from(millis)) {
        Ok(0) | Err(Errno::EINTR) => Ok(false),
        Ok(_) => Ok(true),
        Err(error) => Err(error.into()),
    }
}

#[cfg(unix)]
fn gather(bytes: &[u8], line: &mut Vec<u8>, max: usize) -> io::Result<(usize, bool)> {
    let newline = bytes.iter().position(|byte| *byte == b'\n');
    let count = newline.map_or(bytes.len(), |index| index + 1);
    if count > max - line.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    line.extend_from_slice(bytes.get(..count).unwrap_or_default());
    if newline.is_none() && line.len() == max {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((count, newline.is_some()))
}

/// Reads the next line a connection that stays open sends, without its line
/// ending. `None` when the peer closed instead.
#[cfg(unix)]
pub fn next_line(
    reader: &mut BufReader<UnixStream>,
    max: usize,
    patience: Duration,
) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    let mut deadline: Option<Instant> = None;
    loop {
        if reader.buffer().is_empty() {
            let limit = match deadline {
                None => READ_RECHECK,
                Some(deadline) => deadline
                    .checked_duration_since(Instant::now())
                    .filter(|left| !left.is_zero())
                    .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "line deadline"))?
                    .min(READ_RECHECK),
            };
            if !wait_readable(reader.get_ref(), limit)? {
                continue;
            }
            reader.get_ref().set_read_timeout(Some(READ_RECHECK)).ok();
        }
        let bytes = match reader.fill_buf() {
            Ok(bytes) => bytes,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        if bytes.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Err(io::ErrorKind::UnexpectedEof.into())
            };
        }
        deadline.get_or_insert_with(|| Instant::now() + patience);
        let (count, ended) = gather(bytes, &mut line, max)?;
        reader.consume(count);
        if ended {
            break;
        }
    }
    let line = String::from_utf8(line).map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(Some(line.trim_end_matches(['\r', '\n']).to_owned()))
}
