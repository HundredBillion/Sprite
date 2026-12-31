// SPDX-License-Identifier: Apache-2.0
// Copyright Zed Industries, Inc.
// Adapted for Sprite from GPUI 0.2.2, `src/platform/linux/wayland/clipboard.rs`
// and `client.rs`, with Sprite's changes from v0.9.1:
// https://github.com/zed-industries/zed.
// Changed to give up on programs that do not answer, and to send copied text
// from its own thread.

//! Copying and pasting between programs.

use std::io::{PipeReader, Read as _, Write as _};
use std::os::fd::{AsFd as _, OwnedFd};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use wayland_client::globals::GlobalList;
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager;
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop, event_created_child};

use super::client::Client;
use crate::platform::ClipboardItem;

/// The names of plain text, the best first.
const TEXT_TYPES: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
/// How long another program may stay silent while the window waits for it.
const PATIENCE: Duration = Duration::from_secs(1);

/// What another program offers, and in which forms.
struct Offer {
    offer: WlDataOffer,
    types: Vec<String>,
}

impl Offer {
    fn has(&self, name: &str) -> bool {
        self.types.iter().any(|have| have == name)
    }

    /// Asks the other program for its data and waits for all of it.
    fn read(&self, connection: &Connection, name: &str) -> Option<String> {
        let (reader, writer) = std::io::pipe().ok()?;
        self.offer.receive(name.to_owned(), writer.as_fd());
        // The data ends when the last writer is closed.
        drop(writer);
        connection.flush().ok()?;
        String::from_utf8(read_all(reader, PATIENCE)?).ok()
    }

    fn read_text(&self, connection: &Connection) -> Option<ClipboardItem> {
        let name = TEXT_TYPES.into_iter().find(|name| self.has(name))?;
        let text = self.read(connection, name)?;
        // Browsers send Windows line endings, which would paste blank lines.
        Some(ClipboardItem::new_string(text.replace("\r\n", "\n")))
    }
}

impl Drop for Offer {
    fn drop(&mut self) {
        self.offer.destroy();
    }
}

/// Reads until the end, or returns nothing if the writer is silent for longer
/// than `patience`.
fn read_all(mut reader: PipeReader, patience: Duration) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    let mut chunk = vec![0; 64 * 1024];
    let mut deadline = Instant::now() + patience;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let timeout = Timespec {
            tv_sec: i64::try_from(left.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(left.subsec_nanos()),
        };
        match poll(&mut [PollFd::new(&reader, PollFlags::IN)], Some(&timeout)) {
            Ok(0) => return None,
            Ok(_) => {}
            Err(Errno::INTR) => continue,
            Err(_) => return None,
        }
        match reader.read(&mut chunk) {
            Ok(0) => return Some(data),
            Ok(read) => {
                data.extend_from_slice(&chunk[..read]);
                deadline = Instant::now() + patience;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

pub(super) struct Clipboard {
    /// `None` if the compositor cannot share data between programs.
    device: Option<(WlDataDeviceManager, WlDataDevice)>,
    /// Marks Sprite's own copies, so that it does not ask itself for them.
    mark: String,
    copied: Option<ClipboardItem>,
    /// What tells other programs about `copied`.
    source: Option<WlDataSource>,
    /// Offers whose purpose the compositor has not said yet.
    offers: Vec<Offer>,
    /// The compositor sends this only to the window with the keyboard.
    selection: Option<Offer>,
}

impl Clipboard {
    pub fn new(globals: &GlobalList, seat: &WlSeat, queue: &QueueHandle<Client>) -> Self {
        let manager: Option<WlDataDeviceManager> = globals.bind(queue, 3..=3, ()).ok();
        Self {
            device: manager.map(|manager| {
                let device = manager.get_data_device(seat, queue, ());
                (manager, device)
            }),
            mark: format!("pid/{}", std::process::id()),
            copied: None,
            source: None,
            offers: Vec::new(),
            selection: None,
        }
    }

    /// Copies `item`. `serial` shows the compositor that the user asked for it.
    pub fn write(&mut self, item: ClipboardItem, serial: u32, queue: &QueueHandle<Client>) {
        if item.text().is_some()
            && let Some((manager, device)) = &self.device
        {
            let source = manager.create_data_source(queue, ());
            for name in TEXT_TYPES {
                source.offer(name.to_owned());
            }
            source.offer(self.mark.clone());
            device.set_selection(Some(&source), serial);
            // The compositor cancels the earlier source, which destroys it.
            self.source = Some(source);
        }
        self.copied = Some(item);
    }

    pub fn read(&self, connection: &Connection) -> Option<ClipboardItem> {
        match &self.selection {
            Some(offer) if !offer.has(&self.mark) => offer.read_text(connection),
            _ => self.copied.clone(),
        }
    }

    fn take_offer(&mut self, offer: &WlDataOffer) -> Option<Offer> {
        let index = self.offers.iter().position(|have| have.offer == *offer)?;
        Some(self.offers.remove(index))
    }

    fn offer_mut(&mut self, offer: &WlDataOffer) -> Option<&mut Offer> {
        self.offers.iter_mut().find(|have| have.offer == *offer)
    }
}

/// Sends copied text to the program that pastes it, which may read slowly.
fn send(text: String, fd: OwnedFd) {
    // The other program may have made the pipe refuse to wait.
    rustix::io::ioctl_fionbio(&fd, false).ok();
    let mut pipe = std::fs::File::from(fd);
    let sent = std::thread::Builder::new()
        .name("sprite-copy".to_owned())
        // The other program may close the pipe early.
        .spawn(move || pipe.write_all(text.as_bytes()).ok());
    if let Err(error) = sent {
        eprintln!("sprite: could not send the copied text: {error}");
    }
}

delegate_noop!(Client: ignore WlDataDeviceManager);

impl Dispatch<WlDataDevice, ()> for Client {
    fn event(
        this: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut clipboard = this.clipboard().borrow_mut();
        match event {
            wl_data_device::Event::DataOffer { id } => clipboard.offers.push(Offer {
                offer: id,
                types: Vec::new(),
            }),
            wl_data_device::Event::Selection { id } => {
                clipboard.selection = id.and_then(|id| clipboard.take_offer(&id));
            }
            _ => {}
        }
    }

    event_created_child!(Client, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<WlDataOffer, ()> for Client {
    fn event(
        this: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut clipboard = this.clipboard().borrow_mut();
        let Some(offer) = clipboard.offer_mut(offer) else {
            return;
        };
        if let wl_data_offer::Event::Offer { mime_type } = event {
            offer.types.push(mime_type);
        }
    }
}

impl Dispatch<WlDataSource, ()> for Client {
    fn event(
        this: &mut Self,
        source: &WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut clipboard = this.clipboard().borrow_mut();
        let current = clipboard.source.as_ref() == Some(source);
        match event {
            wl_data_source::Event::Send { fd, .. } => {
                if current && let Some(text) = clipboard.copied.as_ref().and_then(|it| it.text()) {
                    send(text, fd);
                }
            }
            // Another program copied something, or Sprite copied again.
            wl_data_source::Event::Cancelled => {
                source.destroy();
                if current {
                    clipboard.source = None;
                    clipboard.copied = None;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_program_does_not_hold_up_the_window() {
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        writer.write_all(b"unfinished").expect("write");
        assert_eq!(read_all(reader, Duration::from_millis(50)), None);
    }

    #[test]
    fn a_long_copy_reaches_a_slow_reader_whole() {
        let (reader, writer) = std::io::pipe().expect("pipe");
        rustix::io::ioctl_fionbio(&writer, true).expect("pipe");
        let text = "0123456789".repeat(100_000);
        send(text.clone(), writer.into());
        std::thread::sleep(Duration::from_millis(50));
        let read = read_all(reader, Duration::from_secs(10)).expect("text");
        assert!(read == text.as_bytes(), "{} bytes", read.len());
    }
}
