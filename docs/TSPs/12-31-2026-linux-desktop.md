# Linux Desktop Features Technical Spec

> **For agentic workers:** REQUIRED SUB-SKILL: Use dmi-superpowers:subagent-driven-development (recommended) or dmi-superpowers:executing-plans to implement this TSP task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Sprite can replace v0.9.1 on the owner's laptop: copy and paste, file drop, links, pointer shapes and input methods.

**Architecture:** Each feature has its own file beside `client.rs`, which passes it the compositor's events. `Clipboard` holds what Sprite copied and what other programs offer. `TextInput` speaks `text-input-v3`. Shared code only learns to say which pointer shape a window wants.

**Tech Stack:** Rust 1.98.1, `wayland-client` 0.31.15, `wayland-protocols` 0.32.13, `rustix` 1.1.6, and `wayland-server` 0.31.14 in tests. Links need `xdg-open`.

PRD: [Run Sprite on Linux with `sprite-ui`](../PRDs/12-29-2026-linux-desktop-backend.md), step 5. Decision: [ADR 0041](../adr/0041-give-linux-its-own-sprite-ui-backend.md).

## Global Constraints

- No new dependencies.
- macOS behavior does not change.
- Never hold a borrow of the client or a window while a callback runs.
- Files with adapted code stay Apache-2.0, name Zed Industries and say they were changed.
- Never open a test window on the owner's desktop. Do not install this build.
- Compared with v0.9.1, also in full screen: idle CPU and GPU memory no higher, memory at most 20% more, drawing a busy screen at most 10% slower, the program at most 10 MB larger.
- Use the pinned toolchain: `export PATH=$HOME/.rustup/toolchains/1.98.1-x86_64-unknown-linux-gnu/bin:$PATH`.
- Work on the branch `feat/192-linux-desktop`. Push nothing unless the owner asks.

## Decisions

- **Only text is pasted**, as in v0.9.1. A paste carries at most 1 MiB, the existing limit.
- **Pointer shapes come from the compositor** (`cursor-shape-v1`). Without it the pointer keeps its shape.
- **Still left out:** middle-click paste, a title bar on GNOME, X11.

## File Structure

| File | Responsibility |
| --- | --- |
| `crates/sprite-ui/src/platform/linux/wayland/clipboard.rs` | Copying, pasting and dropped files |
| `crates/sprite-ui/src/platform/linux/wayland/links.rs` | Starting `xdg-open` |
| `crates/sprite-ui/src/platform/linux/wayland/text_input.rs` | Input methods |
| `crates/sprite-ui/src/platform/linux/wayland/client.rs`, `mod.rs`, `window.rs` | Passing events and requests on |
| `crates/sprite-ui/src/window.rs`, `element.rs`, `platform/mod.rs` | Which pointer shape a window wants |
| `crates/sprite-ui/src/gpu/wgpu/shaders/quad.wgsl` | Plain rectangles |
| `crates/sprite-ui/src/platform/linux/wayland/tests.rs`, `tests/compositor.rs` | Tests, and the compositor they run against |

---

### Task 1: Copy and paste with other programs

**Files:**
- Modify: `crates/sprite-ui/src/platform/linux/wayland/client.rs`
- Create: `crates/sprite-ui/src/platform/linux/wayland/clipboard.rs`
- Modify: `crates/sprite-ui/src/platform/linux/wayland/mod.rs`
- Test: `crates/sprite-ui/src/platform/linux/wayland/tests.rs`
- Test: `crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs`

**Interfaces:**
- Consumes: `WaylandPlatform::write_to_clipboard` and `read_from_clipboard` from step 4.
- Produces: `Clipboard::new`, `write`, `read`; `Client::copy`, `paste`, `clipboard()`; `Offer::read`.

v0.9.1 waits forever for a program that does not answer. This gives up after 1 second without data. Copied text is sent from its own thread, so a slow reader cannot hold up the window. While Sprite waits, a key release goes unread; repeating the key first would paste twice, so the loop repeats a key only when no events are waiting.

- [x] **Step 1: Write the failing tests**

`crates/sprite-ui/src/platform/linux/wayland/tests.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/tests.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/tests.rs
@@ -10,8 +10,9 @@
 use std::time::Duration;
 
 use wayland_client::Connection;
-
-use self::compositor::{Compositor, Offers};
+use wayland_server::protocol::wl_keyboard::KeyState;
+
+use self::compositor::{Compositor, Offered, Offers};
 use super::WaylandPlatform;
 use crate::app::{App, AppContext as _, Application, Context};
 use crate::element::{IntoElement, ParentElement as _};
@@ -19,7 +20,7 @@
 use crate::geometry::{Bounds, Pixels, Point, px, size};
 use crate::input::{EntityInputHandler, UTF16Selection};
 use crate::platform::linux::Keyboard;
-use crate::platform::{ClipboardItem, Platform as _, TitlebarOptions, WindowBounds, WindowOptions};
+use crate::platform::{ClipboardItem, TitlebarOptions, WindowBounds, WindowOptions};
 use crate::view::Render;
 use crate::window::Window;
 use crate::{Styled as _, canvas, div};
@@ -95,6 +96,14 @@
     ) {
         self.marked = None;
         self.note(format!("text {text}"));
+        match text {
+            "c" => cx.write_to_clipboard(ClipboardItem::new_string("copied".to_owned())),
+            "v" => {
+                let pasted = cx.read_from_clipboard().and_then(|item| item.text());
+                self.note(format!("pasted {pasted:?}"));
+            }
+            _ => {}
+        }
         cx.notify();
     }
 
@@ -309,13 +318,72 @@
     assert!(none.contains("needs a Wayland session"), "{none}");
 }
 
-#[test]
-fn copying_works_within_sprite() {
-    let (ours, theirs) = UnixStream::pair().expect("socket");
-    let _compositor = Compositor::start(theirs, Offers::default());
-    let connection = Connection::from_socket(ours).expect("connection");
-    let platform = WaylandPlatform::with_connection(connection).expect("platform");
-    platform.write_to_clipboard(ClipboardItem::new_string("a".to_owned()));
-    let copied = platform.read_from_clipboard().and_then(|item| item.text());
-    assert_eq!(copied.as_deref(), Some("a"));
-}
+/// Opens the window and gives it the keyboard.
+fn ready(compositor: &Compositor, log: &Log) {
+    compositor.configure(0, 0);
+    wait_for_line(log, "size 640x480 at 1");
+    compositor.focus_keyboard();
+}
+
+fn text_offer(data: Option<&str>) -> Offered {
+    Offered {
+        types: vec!["text/html", "text/plain;charset=utf-8"],
+        data: data.map(str::to_owned),
+    }
+}
+
+#[test]
+fn copied_text_reaches_other_programs_and_sprite_itself() {
+    run(Offers::default(), |compositor, log| {
+        ready(compositor, log);
+        compositor.type_key(compositor::C);
+        compositor.wait("the copy", |window| window.copied_types.len() == 4);
+        assert_eq!(compositor.read_copied(), "copied");
+        compositor.type_key(compositor::V);
+        wait_for_line(log, "pasted Some(\"copied\")");
+        compositor.close();
+    });
+}
+
+#[test]
+fn text_from_another_program_replaces_a_copy() {
+    run(Offers::default(), |compositor, log| {
+        ready(compositor, log);
+        compositor.type_key(compositor::C);
+        compositor.wait("the copy", |window| window.copied_types.len() == 4);
+        compositor.offer(text_offer(Some("one\r\ntwo é")));
+        compositor.type_key(compositor::V);
+        wait_for_line(log, "pasted Some(\"one\\ntwo é\")");
+        compositor.close();
+    });
+}
+
+#[test]
+fn pasting_gives_up_on_a_silent_program() {
+    run(Offers::default(), |compositor, log| {
+        ready(compositor, log);
+        compositor.offer(text_offer(None));
+        compositor.type_key(compositor::V);
+        wait_for_line(log, "pasted None");
+        compositor.type_key(compositor::A);
+        wait_for_line(log, "text a");
+        compositor.close();
+    });
+}
+
+#[test]
+fn a_key_released_during_a_long_wait_does_not_repeat() {
+    let log = run(Offers::default(), |compositor, log| {
+        ready(compositor, log);
+        compositor.offer(text_offer(None));
+        compositor.key(compositor::V, KeyState::Pressed);
+        // Sprite is now waiting for the paste, for longer than the repeat delay.
+        std::thread::sleep(std::time::Duration::from_millis(200));
+        compositor.key(compositor::V, KeyState::Released);
+        compositor.type_key(compositor::A);
+        wait_for_line(log, "text a");
+        compositor.close();
+    });
+    let pastes = log.iter().filter(|line| *line == "pasted None").count();
+    assert_eq!(pastes, 1, "{log:?}");
+}
```

`crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs
@@ -5,8 +5,8 @@
     reason = "events that belong together are sent under one lock"
 )]
 
-use std::io::Write as _;
-use std::os::fd::AsFd as _;
+use std::io::{Read as _, Write as _};
+use std::os::fd::{AsFd as _, OwnedFd};
 use std::os::unix::net::UnixStream;
 use std::sync::atomic::{AtomicBool, Ordering};
 use std::sync::{Arc, Mutex, MutexGuard};
@@ -25,6 +25,10 @@
 use wayland_server::backend::ClientData;
 use wayland_server::protocol::wl_callback::WlCallback;
 use wayland_server::protocol::wl_compositor::{self, WlCompositor};
+use wayland_server::protocol::wl_data_device::{self, WlDataDevice};
+use wayland_server::protocol::wl_data_device_manager::{self, WlDataDeviceManager};
+use wayland_server::protocol::wl_data_offer::{self, WlDataOffer};
+use wayland_server::protocol::wl_data_source::{self, WlDataSource};
 use wayland_server::protocol::wl_keyboard::{self, WlKeyboard};
 use wayland_server::protocol::wl_output::{self, WlOutput};
 use wayland_server::protocol::wl_pointer::{self, WlPointer};
@@ -39,6 +43,8 @@
 // Key positions, named after what a US keyboard types there.
 pub const E: u32 = 18;
 pub const A: u32 = 30;
+pub const C: u32 = 46;
+pub const V: u32 = 47;
 pub const APOSTROPHE: u32 = 40;
 
 const LEFT_BUTTON: u32 = 0x110;
@@ -78,6 +84,16 @@
     pub buffer_scale: Option<i32>,
     /// How many frames the application asked for.
     pub frames: usize,
+    /// The forms in which the application offers what it copied.
+    pub copied_types: Vec<String>,
+}
+
+/// What another program offers.
+#[derive(Clone, Default)]
+pub struct Offered {
+    pub types: Vec<&'static str>,
+    /// `None` if the program never answers.
+    pub data: Option<String>,
 }
 
 #[derive(Default)]
@@ -90,6 +106,11 @@
     output: Option<WlOutput>,
     keyboard: Option<WlKeyboard>,
     pointer: Option<WlPointer>,
+    data_device: Option<WlDataDevice>,
+    data_source: Option<WlDataSource>,
+    offered: Offered,
+    /// Pipes that the silent program keeps open.
+    unanswered: Vec<OwnedFd>,
     /// Frames asked for since the last commit, and those that are due.
     asked: Vec<WlCallback>,
     due: Vec<WlCallback>,
@@ -119,6 +140,7 @@
         handle.create_global::<State, WlSeat, ()>(5, ());
         handle.create_global::<State, WlOutput, ()>(4, ());
         handle.create_global::<State, WpViewporter, ()>(1, ());
+        handle.create_global::<State, WlDataDeviceManager, ()>(3, ());
         if offers.fractional_scale {
             handle.create_global::<State, WpFractionalScaleManagerV1, ()>(1, ());
         }
@@ -214,10 +236,37 @@
     }
 
     pub fn type_key(&self, key: u32) {
+        self.key(key, wl_keyboard::KeyState::Pressed);
+        self.key(key, wl_keyboard::KeyState::Released);
+    }
+
+    pub fn key(&self, key: u32, state: wl_keyboard::KeyState) {
         let server = self.server();
         let keyboard = server.state.keyboard.as_ref().expect("keyboard");
-        keyboard.key(1, 0, key, wl_keyboard::KeyState::Pressed);
-        keyboard.key(1, 0, key, wl_keyboard::KeyState::Released);
+        keyboard.key(1, 0, key, state);
+    }
+
+    /// Copies something in another program.
+    pub fn offer(&self, offered: Offered) {
+        let mut server = self.server();
+        let offer = server.introduce(offered);
+        let device = server.state.data_device.as_ref().expect("device");
+        device.selection(Some(&offer));
+    }
+
+    /// Asks the application for what it copied.
+    pub fn read_copied(&self) -> String {
+        let (mut reader, writer) = std::io::pipe().expect("pipe");
+        {
+            let mut server = self.server();
+            let source = server.state.data_source.as_ref().expect("copied");
+            source.send("UTF8_STRING".to_owned(), writer.as_fd());
+            server.display.flush_clients().expect("flush");
+        }
+        drop(writer);
+        let mut text = String::new();
+        reader.read_to_string(&mut text).expect("text");
+        text
     }
 
     pub fn click(&self, x: f64, y: f64) {
@@ -255,6 +304,21 @@
 }
 
 impl Server {
+    /// Tells the application about data from another program.
+    fn introduce(&mut self, offered: Offered) -> WlDataOffer {
+        let device = self.state.data_device.as_ref().expect("device");
+        let client = device.client().expect("client");
+        let offer = client
+            .create_resource::<WlDataOffer, _, State>(&self.display.handle(), 3, ())
+            .expect("offer");
+        device.data_offer(&offer);
+        for name in &offered.types {
+            offer.offer((*name).to_owned());
+        }
+        self.state.offered = offered;
+        offer
+    }
+
     fn turn(&mut self) {
         self.display
             .dispatch_clients(&mut self.state)
@@ -308,6 +372,7 @@
 global!(XdgWmBase);
 global!(WpViewporter);
 global!(WpFractionalScaleManagerV1);
+global!(WlDataDeviceManager);
 
 impl GlobalDispatch<WlSeat, ()> for State {
     fn bind(
@@ -405,6 +470,42 @@
 requests!(WpViewport, |state, request, _init| {
     if let wp_viewport::Request::SetDestination { width, height } = request {
         state.window.shown_size = (width, height);
+    }
+});
+
+requests!(WlDataDeviceManager, |state, request, init| match request {
+    wl_data_device_manager::Request::CreateDataSource { id } => {
+        init.init(id, ());
+        state.window.copied_types.clear();
+    }
+    wl_data_device_manager::Request::GetDataDevice { id, .. } => {
+        state.data_device = Some(init.init(id, ()));
+    }
+    _ => {}
+});
+
+requests!(WlDataSource, |state, request, _init| {
+    if let wl_data_source::Request::Offer { mime_type } = request {
+        state.window.copied_types.push(mime_type);
+    }
+});
+
+requests!(WlDataDevice, |state, request, _init| {
+    if let wl_data_device::Request::SetSelection { source, .. } = request
+        && let Some(earlier) = std::mem::replace(&mut state.data_source, source)
+    {
+        earlier.cancelled();
+    }
+});
+
+requests!(WlDataOffer, |state, request, _init| {
+    if let wl_data_offer::Request::Receive { fd, .. } = request {
+        match &state.offered.data {
+            Some(data) => std::fs::File::from(fd)
+                .write_all(data.as_bytes())
+                .expect("send"),
+            None => state.unanswered.push(fd),
+        }
     }
 });
```

- [x] **Step 2: Watch them fail**

Run: `cargo test -p sprite-ui --locked wayland::`

Expected: the new tests fail.

- [x] **Step 3: Write the code**

`crates/sprite-ui/src/platform/linux/wayland/client.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/client.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/client.rs
@@ -44,6 +44,7 @@
 use wayland_protocols::xdg::shell::client::xdg_toplevel::{self, XdgToplevel};
 use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};
 
+use super::clipboard::Clipboard;
 use super::window::{WaylandWindow, WindowInner};
 use crate::geometry::{Bounds, Pixels, Point, Size, point, px, size};
 use crate::input::{
@@ -52,7 +53,7 @@
 };
 use crate::platform::linux::Keyboard;
 use crate::platform::{
-    AnyWindowHandle, DisplayId, PlatformDisplay, PlatformError, Result, WindowParams,
+    AnyWindowHandle, ClipboardItem, DisplayId, PlatformDisplay, PlatformError, Result, WindowParams,
 };
 
 /// How far one notch of a mouse wheel scrolls.
@@ -232,6 +233,7 @@
     windows: RefCell<HashMap<ObjectId, Rc<WindowInner>>>,
     outputs: RefCell<HashMap<ObjectId, Output>>,
     seat: RefCell<Seat>,
+    clipboard: RefCell<Clipboard>,
     /// Tests have no compositor that can show frames.
     #[cfg(test)]
     draws: Cell<bool>,
@@ -243,9 +245,11 @@
         globals: &GlobalList,
         queue: &QueueHandle<Self>,
     ) -> Result<Self> {
+        let bound = Rc::new(Globals::bind(globals, queue)?);
+        let clipboard = Clipboard::new(globals, &bound.seat, queue);
         let this = Self(Rc::new(Shared {
             connection: connection.clone(),
-            globals: Rc::new(Globals::bind(globals, queue)?),
+            globals: bound,
             quitting: Cell::new(false),
             windows: RefCell::default(),
             outputs: RefCell::default(),
@@ -259,6 +263,7 @@
                 just_entered: false,
                 serial: 0,
             }),
+            clipboard: RefCell::new(clipboard),
             #[cfg(test)]
             draws: Cell::new(true),
         }));
@@ -339,7 +344,7 @@
         }
     }
 
-    fn window(&self, surface: &ObjectId) -> Option<Rc<WindowInner>> {
+    pub fn window(&self, surface: &ObjectId) -> Option<Rc<WindowInner>> {
         self.0.windows.borrow().get(surface).cloned()
     }
 
@@ -358,6 +363,21 @@
 
     pub fn capslock(&self) -> Capslock {
         self.0.seat.borrow().capslock
+    }
+
+    pub fn clipboard(&self) -> &RefCell<Clipboard> {
+        &self.0.clipboard
+    }
+
+    pub fn copy(&self, item: ClipboardItem) {
+        let serial = self.0.seat.borrow().serial;
+        let mut clipboard = self.0.clipboard.borrow_mut();
+        clipboard.write(item, serial, &self.0.globals.queue);
+    }
+
+    /// Waits for the program that has the text, but not for long.
+    pub fn paste(&self) -> Option<ClipboardItem> {
+        self.0.clipboard.borrow().read(&self.0.connection)
     }
 
     /// Asks the compositor to bring a window to the front. It may only mark
```

Create `crates/sprite-ui/src/platform/linux/wayland/clipboard.rs`:

```rust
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
```

`crates/sprite-ui/src/platform/linux/wayland/mod.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/mod.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/mod.rs
@@ -10,6 +10,7 @@
 )]
 
 mod client;
+mod clipboard;
 mod window;
 
 #[cfg(test)]
@@ -47,8 +48,6 @@
     /// Readable when a task waits for the main thread.
     wake: Arc<OwnedFd>,
     on_quit: RefCell<Option<Box<dyn FnMut()>>>,
-    /// Copies within Sprite only.
-    clipboard: RefCell<Option<ClipboardItem>>,
 }
 
 impl WaylandPlatform {
@@ -87,7 +86,6 @@
             client,
             wake,
             on_quit: RefCell::new(None),
-            clipboard: RefCell::new(None),
         })
     }
 
@@ -97,7 +95,6 @@
         self.queue
             .borrow_mut()
             .dispatch_pending(&mut self.client.clone())?;
-        self.client.repeat_key(Instant::now());
         if self.client.is_quitting() {
             return Ok(());
         }
@@ -142,6 +139,9 @@
                 Err(WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                 Err(error) => return Err(error.into()),
             }
+        } else {
+            // Only now is it certain that the key was not released meanwhile.
+            self.client.repeat_key(Instant::now());
         }
         Ok(())
     }
@@ -227,11 +227,11 @@
     fn set_cursor_style(&self, _style: CursorStyle) {}
 
     fn write_to_clipboard(&self, item: ClipboardItem) {
-        *self.clipboard.borrow_mut() = Some(item);
+        self.client.copy(item);
     }
 
     fn read_from_clipboard(&self) -> Option<ClipboardItem> {
-        self.clipboard.borrow().clone()
+        self.client.paste()
     }
 
     fn on_keyboard_layout_change(&self, _callback: Box<dyn FnMut()>) {}
```

- [x] **Step 4: Run the tests**

Run: `cargo test -p sprite-ui --locked `

Expected: all pass.

- [x] **Step 5: Commit**

```sh
git add crates
git commit -m "feat: copy and paste with other programs on Linux (#192)"
```

### Task 2: Drop files on the window

**Files:**
- Modify: `crates/sprite-ui/src/platform/linux/wayland/clipboard.rs`
- Test: `crates/sprite-ui/src/platform/linux/wayland/tests.rs`
- Test: `crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs`

**Interfaces:**
- Consumes: `Offer`, `Clipboard`, `Client::clipboard()` from Task 1; `FileDropEvent` from `sprite-ui`.
- Produces: `Drag`, `Clipboard::drop_files`, `local_path`.

The list is read when the files are dropped, so passing over the window costs nothing. Only `file://` addresses on this computer count.

- [x] **Step 1: Write the failing tests**

`crates/sprite-ui/src/platform/linux/wayland/tests.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/tests.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/tests.rs
@@ -15,10 +15,10 @@
 use self::compositor::{Compositor, Offered, Offers};
 use super::WaylandPlatform;
 use crate::app::{App, AppContext as _, Application, Context};
-use crate::element::{IntoElement, ParentElement as _};
+use crate::element::{InteractiveElement as _, IntoElement, ParentElement as _};
 use crate::focus::FocusHandle;
 use crate::geometry::{Bounds, Pixels, Point, px, size};
-use crate::input::{EntityInputHandler, UTF16Selection};
+use crate::input::{EntityInputHandler, ExternalPaths, UTF16Selection};
 use crate::platform::linux::Keyboard;
 use crate::platform::{ClipboardItem, TitlebarOptions, WindowBounds, WindowOptions};
 use crate::view::Render;
@@ -50,7 +50,10 @@
         }
         let editor = cx.entity();
         let focus = self.focus.clone();
-        div().size_full().child(
+        let files = cx.listener(|editor, paths: &ExternalPaths, _, _| {
+            editor.note(format!("files {:?}", paths.paths()));
+        });
+        div().size_full().on_drop(files).child(
             canvas(
                 |_, _, _| {},
                 move |bounds, (), window, cx| {
@@ -387,3 +390,24 @@
     let pastes = log.iter().filter(|line| *line == "pasted None").count();
     assert_eq!(pastes, 1, "{log:?}");
 }
+
+#[test]
+fn dropped_files_reach_the_window_and_other_things_do_not() {
+    let log = run(Offers::default(), |compositor, log| {
+        ready(compositor, log);
+        compositor.drop_at(200.0, 50.0, text_offer(Some("file:///not/a/file")));
+        let files = "file:///a%20b\r\nhttps://example.com/\r\nfile:///c\r\n";
+        compositor.drop_at(
+            200.0,
+            50.0,
+            Offered {
+                types: vec!["text/plain", "text/uri-list"],
+                data: Some(files.to_owned()),
+            },
+        );
+        wait_for_line(log, "files [\"/a b\", \"/c\"]");
+        compositor.wait("the end of the drop", |window| window.drop_finished);
+        compositor.close();
+    });
+    assert_eq!(log.len(), 2, "{log:?}");
+}
```

`crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs
@@ -26,7 +26,7 @@
 use wayland_server::protocol::wl_callback::WlCallback;
 use wayland_server::protocol::wl_compositor::{self, WlCompositor};
 use wayland_server::protocol::wl_data_device::{self, WlDataDevice};
-use wayland_server::protocol::wl_data_device_manager::{self, WlDataDeviceManager};
+use wayland_server::protocol::wl_data_device_manager::{self, DndAction, WlDataDeviceManager};
 use wayland_server::protocol::wl_data_offer::{self, WlDataOffer};
 use wayland_server::protocol::wl_data_source::{self, WlDataSource};
 use wayland_server::protocol::wl_keyboard::{self, WlKeyboard};
@@ -86,6 +86,8 @@
     pub frames: usize,
     /// The forms in which the application offers what it copied.
     pub copied_types: Vec<String>,
+    /// Whether the application finished taking dropped files.
+    pub drop_finished: bool,
 }
 
 /// What another program offers.
@@ -269,6 +271,19 @@
         text
     }
 
+    /// Drags something over the window and drops it at this place.
+    pub fn drop_at(&self, x: f64, y: f64, offered: Offered) {
+        let mut server = self.server();
+        let offer = server.introduce(offered);
+        let state = &server.state;
+        let device = state.data_device.as_ref().expect("device");
+        let surface = state.surface.as_ref().expect("window");
+        device.enter(1, surface, 0.0, 0.0, Some(&offer));
+        offer.action(DndAction::Copy);
+        device.motion(0, x, y);
+        device.drop();
+    }
+
     pub fn click(&self, x: f64, y: f64) {
         wait_until("a pointer", || self.server().state.pointer.is_some());
         let server = self.server();
@@ -498,15 +513,15 @@
     }
 });
 
-requests!(WlDataOffer, |state, request, _init| {
-    if let wl_data_offer::Request::Receive { fd, .. } = request {
-        match &state.offered.data {
-            Some(data) => std::fs::File::from(fd)
-                .write_all(data.as_bytes())
-                .expect("send"),
-            None => state.unanswered.push(fd),
-        }
-    }
+requests!(WlDataOffer, |state, request, _init| match request {
+    wl_data_offer::Request::Receive { fd, .. } => match &state.offered.data {
+        Some(data) => std::fs::File::from(fd)
+            .write_all(data.as_bytes())
+            .expect("send"),
+        None => state.unanswered.push(fd),
+    },
+    wl_data_offer::Request::Finish => state.window.drop_finished = true,
+    _ => {}
 });
 
 requests!(WpFractionalScaleManagerV1, |state, request, init| {
```

- [x] **Step 2: Watch them fail**

Run: `cargo test -p sprite-ui --locked wayland::`

Expected: the new tests fail.

- [x] **Step 3: Write the code**

`crates/sprite-ui/src/platform/linux/wayland/clipboard.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/clipboard.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/clipboard.rs
@@ -3,30 +3,39 @@
 // Adapted for Sprite from GPUI 0.2.2, `src/platform/linux/wayland/clipboard.rs`
 // and `client.rs`, with Sprite's changes from v0.9.1:
 // https://github.com/zed-industries/zed.
-// Changed to give up on programs that do not answer, and to send copied text
-// from its own thread.
-
-//! Copying and pasting between programs.
-
+// Changed to give up on programs that do not answer, to send copied text from
+// its own thread, and to read dropped files when they are dropped.
+
+//! Copying and pasting between programs, and dropping files on a window.
+
+use std::ffi::OsString;
 use std::io::{PipeReader, Read as _, Write as _};
 use std::os::fd::{AsFd as _, OwnedFd};
+use std::os::unix::ffi::OsStringExt as _;
+use std::path::PathBuf;
 use std::time::{Duration, Instant};
 
 use rustix::event::{PollFd, PollFlags, Timespec, poll};
 use rustix::io::Errno;
+use wayland_client::backend::ObjectId;
 use wayland_client::globals::GlobalList;
 use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
-use wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager;
+use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
 use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
 use wayland_client::protocol::wl_data_source::{self, WlDataSource};
 use wayland_client::protocol::wl_seat::WlSeat;
-use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop, event_created_child};
+use wayland_client::{
+    Connection, Dispatch, Proxy as _, QueueHandle, WEnum, delegate_noop, event_created_child,
+};
 
 use super::client::Client;
+use crate::geometry::{Pixels, Point, point, px};
+use crate::input::{ExternalPaths, FileDropEvent, PlatformInput};
 use crate::platform::ClipboardItem;
 
 /// The names of plain text, the best first.
 const TEXT_TYPES: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
+const FILES_TYPE: &str = "text/uri-list";
 /// How long another program may stay silent while the window waits for it.
 const PATIENCE: Duration = Duration::from_secs(1);
 
@@ -34,6 +43,8 @@
 struct Offer {
     offer: WlDataOffer,
     types: Vec<String>,
+    /// Whether both programs agreed on what a drop does.
+    agreed: bool,
 }
 
 impl Offer {
@@ -95,6 +106,13 @@
     }
 }
 
+/// Files held over a window.
+struct Drag {
+    offer: Offer,
+    surface: ObjectId,
+    position: Point<Pixels>,
+}
+
 pub(super) struct Clipboard {
     /// `None` if the compositor cannot share data between programs.
     device: Option<(WlDataDeviceManager, WlDataDevice)>,
@@ -107,6 +125,7 @@
     offers: Vec<Offer>,
     /// The compositor sends this only to the window with the keyboard.
     selection: Option<Offer>,
+    drag: Option<Drag>,
 }
 
 impl Clipboard {
@@ -122,6 +141,7 @@
             source: None,
             offers: Vec::new(),
             selection: None,
+            drag: None,
         }
     }
 
@@ -155,8 +175,55 @@
     }
 
     fn offer_mut(&mut self, offer: &WlDataOffer) -> Option<&mut Offer> {
-        self.offers.iter_mut().find(|have| have.offer == *offer)
-    }
+        self.offers
+            .iter_mut()
+            .chain(self.drag.as_mut().map(|drag| &mut drag.offer))
+            .find(|have| have.offer == *offer)
+    }
+
+    /// Accepts files, and nothing else.
+    fn enter(&mut self, serial: u32, surface: ObjectId, position: Point<Pixels>, offer: Offer) {
+        if offer.has(FILES_TYPE) {
+            offer.offer.accept(serial, Some(FILES_TYPE.to_owned()));
+            offer.offer.set_actions(DndAction::Copy, DndAction::Copy);
+            self.drag = Some(Drag {
+                offer,
+                surface,
+                position,
+            });
+        }
+    }
+
+    /// Ends the drag and returns the dropped files.
+    fn drop_files(&mut self, connection: &Connection) -> Option<(Drag, Vec<PathBuf>)> {
+        let drag = self.drag.take()?;
+        let list = drag.offer.read(connection, FILES_TYPE);
+        if drag.offer.agreed {
+            drag.offer.offer.finish();
+        }
+        let paths: Vec<_> = list?.lines().filter_map(local_path).collect();
+        (!paths.is_empty()).then_some((drag, paths))
+    }
+}
+
+/// The file that a line of a file list names, if it is on this computer.
+fn local_path(line: &str) -> Option<PathBuf> {
+    let rest = line.trim_end().strip_prefix("file://")?;
+    let path = rest.strip_prefix("localhost").unwrap_or(rest);
+    if !path.starts_with('/') {
+        return None;
+    }
+    let mut bytes = Vec::with_capacity(path.len());
+    let mut rest = path.bytes();
+    while let Some(byte) = rest.next() {
+        bytes.push(if byte == b'%' {
+            let mut digit = || char::from(rest.next()?).to_digit(16);
+            u8::try_from(digit()? * 16 + digit()?).ok()?
+        } else {
+            byte
+        });
+    }
+    (!bytes.contains(&0)).then(|| OsString::from_vec(bytes).into())
 }
 
 /// Sends copied text to the program that pastes it, which may read slowly.
@@ -181,7 +248,7 @@
         _: &WlDataDevice,
         event: wl_data_device::Event,
         _: &(),
-        _: &Connection,
+        connection: &Connection,
         _: &QueueHandle<Self>,
     ) {
         let mut clipboard = this.clipboard().borrow_mut();
@@ -189,9 +256,43 @@
             wl_data_device::Event::DataOffer { id } => clipboard.offers.push(Offer {
                 offer: id,
                 types: Vec::new(),
+                agreed: false,
             }),
             wl_data_device::Event::Selection { id } => {
                 clipboard.selection = id.and_then(|id| clipboard.take_offer(&id));
+            }
+            wl_data_device::Event::Enter {
+                serial,
+                surface,
+                x,
+                y,
+                id,
+            } => {
+                if let Some(offer) = id.and_then(|id| clipboard.take_offer(&id)) {
+                    let position = point(px(x as f32), px(y as f32));
+                    clipboard.enter(serial, surface.id(), position, offer);
+                }
+            }
+            wl_data_device::Event::Motion { x, y, .. } => {
+                if let Some(drag) = &mut clipboard.drag {
+                    drag.position = point(px(x as f32), px(y as f32));
+                }
+            }
+            wl_data_device::Event::Leave => clipboard.drag = None,
+            wl_data_device::Event::Drop => {
+                let dropped = clipboard.drop_files(connection);
+                drop(clipboard);
+                if let Some((drag, paths)) = dropped
+                    && let Some(window) = this.window(&drag.surface)
+                {
+                    let position = drag.position;
+                    let paths = ExternalPaths::new(paths);
+                    window.input(PlatformInput::FileDrop(FileDropEvent::Entered {
+                        position,
+                        paths,
+                    }));
+                    window.input(PlatformInput::FileDrop(FileDropEvent::Submit { position }));
+                }
             }
             _ => {}
         }
@@ -215,8 +316,12 @@
         let Some(offer) = clipboard.offer_mut(offer) else {
             return;
         };
-        if let wl_data_offer::Event::Offer { mime_type } = event {
-            offer.types.push(mime_type);
+        match event {
+            wl_data_offer::Event::Offer { mime_type } => offer.types.push(mime_type),
+            wl_data_offer::Event::Action { dnd_action } => {
+                offer.agreed = dnd_action == WEnum::Value(DndAction::Copy);
+            }
+            _ => {}
         }
     }
 }
@@ -256,6 +361,21 @@
     use super::*;
 
     #[test]
+    fn only_local_files_have_paths() {
+        let path = |line| local_path(line).map(|path| path.to_string_lossy().into_owned());
+        assert_eq!(path("file:///a/b.txt\r").as_deref(), Some("/a/b.txt"));
+        assert_eq!(
+            path("file://localhost/a%20b/%C3%A9").as_deref(),
+            Some("/a b/é")
+        );
+        assert_eq!(path("file://elsewhere/a"), None);
+        assert_eq!(path("https://example.com/a"), None);
+        assert_eq!(path("# a comment"), None);
+        assert_eq!(path("file:///a%2"), None, "cut short");
+        assert_eq!(path("file:///a%00b"), None, "no file has this name");
+    }
+
+    #[test]
     fn a_silent_program_does_not_hold_up_the_window() {
         let (reader, mut writer) = std::io::pipe().expect("pipe");
         writer.write_all(b"unfinished").expect("write");
```

- [x] **Step 4: Run the tests**

Run: `cargo test -p sprite-ui --locked `

Expected: all pass.

- [x] **Step 5: Commit**

```sh
git add crates
git commit -m "feat: drop files on a Linux window (#192)"
```

### Task 3: Open links

**Files:**
- Modify: `crates/sprite-ui/src/platform/linux/wayland/client.rs`
- Create: `crates/sprite-ui/src/platform/linux/wayland/links.rs`
- Modify: `crates/sprite-ui/src/platform/linux/wayland/mod.rs`
- Test: `crates/sprite-ui/src/platform/linux/wayland/tests.rs`
- Test: `crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs`

**Interfaces:**
- Consumes: `Globals::activation` from step 4.
- Produces: `links::open`, `Client::open_url`, `Token`.

A browser can come to the front only with a token from the compositor. Tests record links and start no browser.

- [x] **Step 1: Write the failing tests**

`crates/sprite-ui/src/platform/linux/wayland/tests.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/tests.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/tests.rs
@@ -13,7 +13,7 @@
 use wayland_server::protocol::wl_keyboard::KeyState;
 
 use self::compositor::{Compositor, Offered, Offers};
-use super::WaylandPlatform;
+use super::{WaylandPlatform, links};
 use crate::app::{App, AppContext as _, Application, Context};
 use crate::element::{InteractiveElement as _, IntoElement, ParentElement as _};
 use crate::focus::FocusHandle;
@@ -100,6 +100,7 @@
         self.marked = None;
         self.note(format!("text {text}"));
         match text {
+            "o" => cx.open_url("https://example.com/"),
             "c" => cx.write_to_clipboard(ClipboardItem::new_string("copied".to_owned())),
             "v" => {
                 let pasted = cx.read_from_clipboard().and_then(|item| item.text());
@@ -411,3 +412,19 @@
     });
     assert_eq!(log.len(), 2, "{log:?}");
 }
+
+#[test]
+fn a_link_opens_with_a_token_for_the_browser() {
+    run(Offers::default(), |compositor, log| {
+        ready(compositor, log);
+        compositor.type_key(compositor::O);
+        let expected = (
+            "https://example.com/".to_owned(),
+            Some("a token".to_owned()),
+        );
+        compositor::wait_until("the link", || {
+            links::OPENED.lock().expect("links").contains(&expected)
+        });
+        compositor.close();
+    });
+}
```

`crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs
@@ -19,6 +19,10 @@
 use wayland_protocols::wp::fractional_scale::v1::server::wp_fractional_scale_v1::WpFractionalScaleV1;
 use wayland_protocols::wp::viewporter::server::wp_viewport::{self, WpViewport};
 use wayland_protocols::wp::viewporter::server::wp_viewporter::{self, WpViewporter};
+use wayland_protocols::xdg::activation::v1::server::xdg_activation_token_v1::{
+    self, XdgActivationTokenV1,
+};
+use wayland_protocols::xdg::activation::v1::server::xdg_activation_v1::{self, XdgActivationV1};
 use wayland_protocols::xdg::shell::server::xdg_surface::{self, XdgSurface};
 use wayland_protocols::xdg::shell::server::xdg_toplevel::{self, XdgToplevel};
 use wayland_protocols::xdg::shell::server::xdg_wm_base::{self, XdgWmBase};
@@ -42,6 +46,7 @@
 
 // Key positions, named after what a US keyboard types there.
 pub const E: u32 = 18;
+pub const O: u32 = 24;
 pub const A: u32 = 30;
 pub const C: u32 = 46;
 pub const V: u32 = 47;
@@ -143,6 +148,7 @@
         handle.create_global::<State, WlOutput, ()>(4, ());
         handle.create_global::<State, WpViewporter, ()>(1, ());
         handle.create_global::<State, WlDataDeviceManager, ()>(3, ());
+        handle.create_global::<State, XdgActivationV1, ()>(1, ());
         if offers.fractional_scale {
             handle.create_global::<State, WpFractionalScaleManagerV1, ()>(1, ());
         }
@@ -388,6 +394,7 @@
 global!(WpViewporter);
 global!(WpFractionalScaleManagerV1);
 global!(WlDataDeviceManager);
+global!(XdgActivationV1);
 
 impl GlobalDispatch<WlSeat, ()> for State {
     fn bind(
@@ -523,6 +530,28 @@
     wl_data_offer::Request::Finish => state.window.drop_finished = true,
     _ => {}
 });
+
+requests!(XdgActivationV1, |_state, request, init| {
+    if let xdg_activation_v1::Request::GetActivationToken { id } = request {
+        init.init(id, ());
+    }
+});
+
+impl Dispatch<XdgActivationTokenV1, ()> for State {
+    fn request(
+        _: &mut Self,
+        _: &Client,
+        token: &XdgActivationTokenV1,
+        request: xdg_activation_token_v1::Request,
+        (): &(),
+        _: &DisplayHandle,
+        _: &mut DataInit<'_, Self>,
+    ) {
+        if matches!(request, xdg_activation_token_v1::Request::Commit) {
+            token.done("a token".to_owned());
+        }
+    }
+}
 
 requests!(WpFractionalScaleManagerV1, |state, request, init| {
     if let wp_fractional_scale_manager_v1::Request::GetFractionalScale { id, .. } = request {
```

- [x] **Step 2: Watch them fail**

Run: `cargo test -p sprite-ui --locked wayland::`

Expected: the new tests fail.

- [x] **Step 3: Write the code**

`crates/sprite-ui/src/platform/linux/wayland/client.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/client.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/client.rs
@@ -45,6 +45,7 @@
 use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};
 
 use super::clipboard::Clipboard;
+use super::links;
 use super::window::{WaylandWindow, WindowInner};
 use crate::geometry::{Bounds, Pixels, Point, Size, point, px, size};
 use crate::input::{
@@ -203,6 +204,13 @@
     pressed: Option<MouseButton>,
     clicks: Clicks,
     scroll: Scroll,
+}
+
+/// What a token from the compositor is for.
+enum Token {
+    /// Bringing this window to the front.
+    Activate(WlSurface),
+    OpenUrl(String),
 }
 
 struct Seat {
@@ -380,6 +388,26 @@
         self.0.clipboard.borrow().read(&self.0.connection)
     }
 
+    /// Opens a link, after asking for a token that lets the browser come to
+    /// the front.
+    pub fn open_url(&self, url: &str) {
+        let globals = &self.0.globals;
+        let seat = self.0.seat.borrow();
+        let Some((activation, window)) = globals.activation.as_ref().zip(
+            seat.keyboard_window
+                .as_ref()
+                .or(seat.pointer.window.as_ref()),
+        ) else {
+            links::open(url, None);
+            return;
+        };
+        let purpose = Token::OpenUrl(url.to_owned());
+        let token = activation.get_activation_token(&globals.queue, purpose);
+        token.set_serial(seat.serial, &globals.seat);
+        token.set_surface(window.surface());
+        token.commit();
+    }
+
     /// Asks the compositor to bring a window to the front. It may only mark
     /// the window as wanting attention, for which it needs the `app_id`.
     pub fn activate(&self, surface: &WlSurface, app_id: Option<&str>) {
@@ -387,7 +415,8 @@
         let Some(activation) = &globals.activation else {
             return;
         };
-        let token = activation.get_activation_token(&globals.queue, surface.clone());
+        let token =
+            activation.get_activation_token(&globals.queue, Token::Activate(surface.clone()));
         if let Some(app_id) = app_id {
             token.set_app_id(app_id.to_owned());
         }
@@ -711,22 +740,28 @@
     }
 }
 
-impl Dispatch<XdgActivationTokenV1, WlSurface> for Client {
+impl Dispatch<XdgActivationTokenV1, Token> for Client {
     fn event(
         this: &mut Self,
         token: &XdgActivationTokenV1,
         event: xdg_activation_token_v1::Event,
-        surface: &WlSurface,
+        purpose: &Token,
         _: &Connection,
         _: &QueueHandle<Self>,
     ) {
-        if let xdg_activation_token_v1::Event::Done { token: granted } = event {
-            token.destroy();
-            if let Some(activation) = &this.0.globals.activation
-                && this.window(&surface.id()).is_some()
-            {
-                activation.activate(granted, surface);
-            }
+        let xdg_activation_token_v1::Event::Done { token: granted } = event else {
+            return;
+        };
+        token.destroy();
+        match purpose {
+            Token::Activate(surface) => {
+                if let Some(activation) = &this.0.globals.activation
+                    && this.window(&surface.id()).is_some()
+                {
+                    activation.activate(granted, surface);
+                }
+            }
+            Token::OpenUrl(url) => links::open(url, Some(&granted)),
         }
     }
 }
```

Create `crates/sprite-ui/src/platform/linux/wayland/links.rs`:

```rust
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
```

`crates/sprite-ui/src/platform/linux/wayland/mod.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/mod.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/mod.rs
@@ -11,6 +11,7 @@
 
 mod client;
 mod clipboard;
+mod links;
 mod window;
 
 #[cfg(test)]
@@ -212,7 +213,9 @@
         Ok(Box::new(self.client.open_window(handle, &params)?))
     }
 
-    fn open_url(&self, _url: &str) {}
+    fn open_url(&self, url: &str) {
+        self.client.open_url(url);
+    }
 
     fn on_open_urls(&self, _callback: Box<dyn FnMut(Vec<String>)>) {}
```

- [x] **Step 4: Run the tests**

Run: `cargo test -p sprite-ui --locked `

Expected: all pass.

- [x] **Step 5: Commit**

```sh
git add crates
git commit -m "feat: open links from a Linux window (#192)"
```

### Task 4: Change the pointer over links and dividers

**Files:**
- Modify: `crates/sprite-ui/src/element.rs`
- Modify: `crates/sprite-ui/src/platform/linux/wayland/client.rs`
- Modify: `crates/sprite-ui/src/platform/linux/wayland/mod.rs`
- Test: `crates/sprite-ui/src/platform/linux/wayland/tests.rs`
- Test: `crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs`
- Modify: `crates/sprite-ui/src/platform/linux/wayland/window.rs`
- Modify: `crates/sprite-ui/src/platform/mod.rs`
- Modify: `crates/sprite-ui/src/window.rs`

**Interfaces:**
- Consumes: `Pointer`, `HitboxId`.
- Produces: `PlatformWindow::wanted_cursor_style`, `Window::set_hitbox_cursor_style`, `Client::set_cursor_style`.

The shared code never asks for the arrow again, and it asks for other shapes only while drawing. Panes are cached, so resetting the shape after each frame would flicker. Each frame now records its shapes with their hitboxes, cached views replay them, and pointer moves look them up. The new method does nothing by default, so macOS behaves as before.

- [x] **Step 1: Write the failing tests**

`crates/sprite-ui/src/platform/linux/wayland/tests.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/tests.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/tests.rs
@@ -53,7 +53,9 @@
         let files = cx.listener(|editor, paths: &ExternalPaths, _, _| {
             editor.note(format!("files {:?}", paths.paths()));
         });
-        div().size_full().on_drop(files).child(
+        // The pointer is a hand over a strip at the left.
+        let strip = div().absolute().w(px(100.0)).h_full().cursor_pointer();
+        div().size_full().on_drop(files).child(strip).child(
             canvas(
                 |_, _, _| {},
                 move |bounds, (), window, cx| {
@@ -428,3 +430,21 @@
         compositor.close();
     });
 }
+
+#[test]
+fn the_pointer_changes_over_links_and_back() {
+    use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::Shape;
+    let is = |shape: Shape| {
+        move |window: &compositor::WindowState| window.pointer_shape == Some(shape.into())
+    };
+    run(Offers::default(), move |compositor, log| {
+        ready(compositor, log);
+        compositor.move_pointer(300.0, 50.0);
+        compositor.wait("an arrow", is(Shape::Default));
+        compositor.move_pointer(50.0, 50.0);
+        compositor.wait("a hand", is(Shape::Pointer));
+        compositor.move_pointer(300.0, 50.0);
+        compositor.wait("an arrow again", is(Shape::Default));
+        compositor.close();
+    });
+}
```

`crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs
@@ -13,6 +13,12 @@
 use std::thread::JoinHandle;
 use std::time::{Duration, Instant};
 
+use wayland_protocols::wp::cursor_shape::v1::server::wp_cursor_shape_device_v1::{
+    self, WpCursorShapeDeviceV1,
+};
+use wayland_protocols::wp::cursor_shape::v1::server::wp_cursor_shape_manager_v1::{
+    self, WpCursorShapeManagerV1,
+};
 use wayland_protocols::wp::fractional_scale::v1::server::wp_fractional_scale_manager_v1::{
     self, WpFractionalScaleManagerV1,
 };
@@ -89,6 +95,8 @@
     pub buffer_scale: Option<i32>,
     /// How many frames the application asked for.
     pub frames: usize,
+    /// The shape of the pointer, as its number in the protocol.
+    pub pointer_shape: Option<u32>,
     /// The forms in which the application offers what it copied.
     pub copied_types: Vec<String>,
     /// Whether the application finished taking dropped files.
@@ -148,6 +156,7 @@
         handle.create_global::<State, WlOutput, ()>(4, ());
         handle.create_global::<State, WpViewporter, ()>(1, ());
         handle.create_global::<State, WlDataDeviceManager, ()>(3, ());
+        handle.create_global::<State, WpCursorShapeManagerV1, ()>(1, ());
         handle.create_global::<State, XdgActivationV1, ()>(1, ());
         if offers.fractional_scale {
             handle.create_global::<State, WpFractionalScaleManagerV1, ()>(1, ());
@@ -290,6 +299,16 @@
         device.drop();
     }
 
+    pub fn move_pointer(&self, x: f64, y: f64) {
+        wait_until("a pointer", || self.server().state.pointer.is_some());
+        let server = self.server();
+        let surface = server.state.surface.as_ref().expect("window");
+        let pointer = server.state.pointer.as_ref().expect("pointer");
+        pointer.enter(1, surface, x, y);
+        pointer.motion(0, x, y);
+        pointer.frame();
+    }
+
     pub fn click(&self, x: f64, y: f64) {
         wait_until("a pointer", || self.server().state.pointer.is_some());
         let server = self.server();
@@ -394,6 +413,7 @@
 global!(WpViewporter);
 global!(WpFractionalScaleManagerV1);
 global!(WlDataDeviceManager);
+global!(WpCursorShapeManagerV1);
 global!(XdgActivationV1);
 
 impl GlobalDispatch<WlSeat, ()> for State {
@@ -529,6 +549,22 @@
     },
     wl_data_offer::Request::Finish => state.window.drop_finished = true,
     _ => {}
+});
+
+requests!(WpCursorShapeManagerV1, |_state, request, init| {
+    if let wp_cursor_shape_manager_v1::Request::GetPointer {
+        cursor_shape_device,
+        ..
+    } = request
+    {
+        init.init(cursor_shape_device, ());
+    }
+});
+
+requests!(WpCursorShapeDeviceV1, |state, request, _init| {
+    if let wp_cursor_shape_device_v1::Request::SetShape { shape, .. } = request {
+        state.window.pointer_shape = Some(shape.into());
+    }
 });
 
 requests!(XdgActivationV1, |_state, request, init| {
```

- [x] **Step 2: Watch them fail**

Run: `cargo test -p sprite-ui --locked wayland::`

Expected: the new tests fail.

- [x] **Step 3: Write the code**

`crates/sprite-ui/src/element.rs`:

```diff
--- a/crates/sprite-ui/src/element.rs
+++ b/crates/sprite-ui/src/element.rs
@@ -1069,10 +1069,8 @@
         paint_inner: impl FnOnce(&mut Window, &mut App),
     ) {
         if let Some(hb) = hitbox {
-            if let Some(cursor) = style.mouse_cursor
-                && hb.is_hovered(window)
-            {
-                window.set_cursor_style(cursor);
+            if let Some(cursor) = style.mouse_cursor {
+                window.set_hitbox_cursor_style(hb.id, cursor);
             }
 
             if let Some(builder) = &self.tooltip_builder
```

`crates/sprite-ui/src/platform/linux/wayland/client.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/client.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/client.rs
@@ -25,7 +25,7 @@
 use wayland_client::protocol::wl_surface::{self, WlSurface};
 use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
 use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{
-    self, WpCursorShapeDeviceV1,
+    Shape, WpCursorShapeDeviceV1,
 };
 use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
 use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
@@ -54,7 +54,8 @@
 };
 use crate::platform::linux::Keyboard;
 use crate::platform::{
-    AnyWindowHandle, ClipboardItem, DisplayId, PlatformDisplay, PlatformError, Result, WindowParams,
+    AnyWindowHandle, ClipboardItem, CursorStyle, DisplayId, PlatformDisplay, PlatformError, Result,
+    WindowParams,
 };
 
 /// How far one notch of a mouse wheel scrolls.
@@ -199,11 +200,55 @@
 struct Pointer {
     device: Option<WlPointer>,
     cursor: Option<WpCursorShapeDeviceV1>,
+    style: CursorStyle,
+    /// When the pointer entered the window, which allows changing its shape.
+    entered: u32,
     window: Option<Rc<WindowInner>>,
     position: Point<Pixels>,
     pressed: Option<MouseButton>,
     clicks: Clicks,
     scroll: Scroll,
+}
+
+impl Pointer {
+    /// Tells the compositor which shape the pointer has.
+    fn show_style(&self) {
+        if let Some(shape) = shape(self.style) {
+            if let Some(cursor) = &self.cursor {
+                cursor.set_shape(self.entered, shape);
+            }
+        } else if let Some(device) = &self.device {
+            device.set_cursor(self.entered, None, 0, 0);
+        }
+    }
+}
+
+/// The compositor's name for a style, or nothing for a hidden pointer.
+const fn shape(style: CursorStyle) -> Option<Shape> {
+    Some(match style {
+        CursorStyle::Arrow => Shape::Default,
+        CursorStyle::IBeam => Shape::Text,
+        CursorStyle::Crosshair => Shape::Crosshair,
+        CursorStyle::ClosedHand => Shape::Grabbing,
+        CursorStyle::OpenHand => Shape::Grab,
+        CursorStyle::PointingHand => Shape::Pointer,
+        CursorStyle::ResizeLeft => Shape::WResize,
+        CursorStyle::ResizeRight => Shape::EResize,
+        CursorStyle::ResizeLeftRight => Shape::EwResize,
+        CursorStyle::ResizeUp => Shape::NResize,
+        CursorStyle::ResizeDown => Shape::SResize,
+        CursorStyle::ResizeUpDown => Shape::NsResize,
+        CursorStyle::ResizeUpLeftDownRight => Shape::NwseResize,
+        CursorStyle::ResizeUpRightDownLeft => Shape::NeswResize,
+        CursorStyle::ResizeColumn => Shape::ColResize,
+        CursorStyle::ResizeRow => Shape::RowResize,
+        CursorStyle::IBeamCursorForVerticalLayout => Shape::VerticalText,
+        CursorStyle::OperationNotAllowed => Shape::NotAllowed,
+        CursorStyle::DragLink => Shape::Alias,
+        CursorStyle::DragCopy => Shape::Copy,
+        CursorStyle::ContextualMenu => Shape::ContextMenu,
+        CursorStyle::None => return None,
+    })
 }
 
 /// What a token from the compositor is for.
@@ -388,6 +433,18 @@
         self.0.clipboard.borrow().read(&self.0.connection)
     }
 
+    /// Changes the pointer while it is over the window.
+    pub fn set_cursor_style(&self, surface: &ObjectId, style: CursorStyle) {
+        let mut seat = self.0.seat.borrow_mut();
+        let pointer = &mut seat.pointer;
+        let is_over = |window: &Rc<WindowInner>| window.surface().id() == *surface;
+        if pointer.style == style || !pointer.window.as_ref().is_some_and(is_over) {
+            return;
+        }
+        pointer.style = style;
+        pointer.show_style();
+    }
+
     /// Opens a link, after asking for a token that lets the browser come to
     /// the front.
     pub fn open_url(&self, url: &str) {
@@ -932,9 +989,9 @@
                     pointer.pressed = None;
                     pointer.window.clone_from(&window);
                     // The pointer keeps its last shape until someone sets one.
-                    if let Some(cursor) = &pointer.cursor {
-                        cursor.set_shape(serial, wp_cursor_shape_device_v1::Shape::Default);
-                    }
+                    pointer.entered = serial;
+                    pointer.style = CursorStyle::default();
+                    pointer.show_style();
                 }
                 if let Some(window) = window {
                     window.set_hovered(true);
```

`crates/sprite-ui/src/platform/linux/wayland/mod.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/mod.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/mod.rs
@@ -227,6 +227,7 @@
 
     fn on_should_terminate(&self, _callback: Box<dyn FnMut(TerminateReply)>) {}
 
+    /// Each window asks for its own, with every frame.
     fn set_cursor_style(&self, _style: CursorStyle) {}
 
     fn write_to_clipboard(&self, item: ClipboardItem) {
```

`crates/sprite-ui/src/platform/linux/wayland/window.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/window.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/window.rs
@@ -642,7 +642,10 @@
         self.window.state.borrow().fullscreen
     }
 
-    fn set_cursor_style(&self, _style: CursorStyle) {}
+    fn wanted_cursor_style(&self, style: CursorStyle) {
+        self.client
+            .set_cursor_style(&self.window.surface.id(), style);
+    }
 
     fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
         self.window.callbacks.borrow_mut().request_frame = Some(callback);
```

`crates/sprite-ui/src/platform/mod.rs`:

```diff
--- a/crates/sprite-ui/src/platform/mod.rs
+++ b/crates/sprite-ui/src/platform/mod.rs
@@ -1761,6 +1761,11 @@
     /// Sets the cursor style for this window.
     fn set_cursor_style(&self, _style: CursorStyle) {}
 
+    /// Says which cursor style the window wants now, after each frame and each
+    /// pointer move: the arrow if nothing under the pointer wants another. For
+    /// platforms that keep the last style until told otherwise.
+    fn wanted_cursor_style(&self, _style: CursorStyle) {}
+
     /// Registers the frame callback.
     fn on_request_frame(&self, _callback: Box<dyn FnMut(RequestFrameOptions)>) {}
```

`crates/sprite-ui/src/window.rs`:

```diff
--- a/crates/sprite-ui/src/window.rs
+++ b/crates/sprite-ui/src/window.rs
@@ -169,6 +169,7 @@
     modifiers_listeners: Range<usize>,
     frame_focus_listeners: Range<usize>,
     input_handlers: Range<usize>,
+    cursor_styles: Range<usize>,
     tab_ops: Range<usize>,
     debug_bounds: Range<usize>,
     focus_nodes: Range<usize>,
@@ -200,6 +201,9 @@
         }
         if self.input_handlers.is_empty() {
             self.input_handlers = paint_range.input_handlers;
+        }
+        if self.cursor_styles.is_empty() {
+            self.cursor_styles = paint_range.cursor_styles;
         }
     }
 }
@@ -216,6 +220,7 @@
     modifiers_listeners: usize,
     frame_focus_listeners: usize,
     input_handlers: usize,
+    cursor_styles: usize,
     tab_ops: usize,
     debug_bounds: usize,
     focus_nodes: usize,
@@ -234,6 +239,7 @@
             modifiers_listeners: self.modifiers_listeners..end.modifiers_listeners,
             frame_focus_listeners: self.frame_focus_listeners..end.frame_focus_listeners,
             input_handlers: self.input_handlers..end.input_handlers,
+            cursor_styles: self.cursor_styles..end.cursor_styles,
             tab_ops: self.tab_ops..end.tab_ops,
             debug_bounds: self.debug_bounds..end.debug_bounds,
             focus_nodes: self.focus_nodes..end.focus_nodes,
@@ -293,7 +299,9 @@
     recorded_focus_ops: Vec<Option<FocusId>>,
     recorded_view_ops: Vec<Option<EntityId>>,
     active_tooltip: Option<ActiveTooltip>,
-    cursor_style: CursorStyle,
+    /// Pointer shapes asked for, the topmost last. A shape without a hitbox
+    /// applies everywhere.
+    cursor_styles: Vec<(Option<HitboxId>, CursorStyle)>,
 }
 
 impl Frame {
@@ -317,7 +325,7 @@
         self.recorded_focus_ops.clear();
         self.recorded_view_ops.clear();
         self.active_tooltip = None;
-        self.cursor_style = CursorStyle::Arrow;
+        self.cursor_styles.clear();
     }
 }
 
@@ -980,8 +988,26 @@
 
     /// Sets the cursor style for the current frame.
     pub fn set_cursor_style(&mut self, style: CursorStyle) {
-        self.next_frame.cursor_style = style;
+        self.next_frame.cursor_styles.push((None, style));
         self.platform_window.set_cursor_style(style);
+    }
+
+    /// Sets the cursor style while the pointer is over `hitbox`.
+    pub(crate) fn set_hitbox_cursor_style(&mut self, hitbox: HitboxId, style: CursorStyle) {
+        self.next_frame.cursor_styles.push((Some(hitbox), style));
+        if self.is_hitbox_hovered(hitbox) {
+            self.platform_window.set_cursor_style(style);
+        }
+    }
+
+    /// The cursor style that the last drawn frame asks for at the pointer.
+    fn wanted_cursor_style(&self) -> CursorStyle {
+        self.rendered_frame
+            .cursor_styles
+            .iter()
+            .rev()
+            .find(|(hitbox, _)| hitbox.is_none_or(|hitbox| self.is_hitbox_hovered(hitbox)))
+            .map_or_else(CursorStyle::default, |(_, style)| *style)
     }
 
     /// Sets the OS window title.
@@ -1259,6 +1285,7 @@
             modifiers_listeners: self.next_frame.modifiers_listeners.len(),
             frame_focus_listeners: self.next_frame.frame_focus_listeners.len(),
             input_handlers: self.next_frame.input_handlers.len(),
+            cursor_styles: self.next_frame.cursor_styles.len(),
             tab_ops: self.next_frame.tab_stops.paint_index(),
             debug_bounds: self.next_frame.debug_bounds_log.len(),
             focus_nodes: self.next_frame.recorded_focus_ops.len(),
@@ -1340,6 +1367,17 @@
                     hitbox_id: mapped,
                     listener: entry.listener.clone(),
                 });
+            }
+        }
+
+        if let Some(slice) = self
+            .rendered_frame
+            .cursor_styles
+            .get(range.cursor_styles.clone())
+        {
+            for (hitbox, style) in slice {
+                let mapped = hitbox.map(|id| hitbox_remap.get(&id).copied().unwrap_or(id));
+                self.next_frame.cursor_styles.push((mapped, *style));
             }
         }
 
@@ -2348,6 +2386,8 @@
             .hit_test_hitboxes(self.mouse_position, false)
             .into_iter()
             .collect();
+        self.platform_window
+            .wanted_cursor_style(self.wanted_cursor_style());
 
         let mut registered_ids: Vec<EntityId> =
             self.rendered_frame.dispatch_tree.view_ids().collect();
@@ -2668,6 +2708,8 @@
             &mut self.rendered_frame.hovered_hitboxes,
             new_hovered.clone(),
         );
+        self.platform_window
+            .wanted_cursor_style(self.wanted_cursor_style());
 
         let hover_entries = self.rendered_frame.hover_listeners.clone();
         for entry in &hover_entries {
@@ -2714,6 +2756,8 @@
 
     fn dispatch_mouse_exit(&mut self, ev: &MouseExitEvent, cx: &mut App) {
         let prev_hovered = std::mem::take(&mut self.rendered_frame.hovered_hitboxes);
+        self.platform_window
+            .wanted_cursor_style(self.wanted_cursor_style());
         let hover_entries = self.rendered_frame.hover_listeners.clone();
         for entry in &hover_entries {
             if prev_hovered.contains(&entry.hitbox_id) {
@@ -3815,6 +3859,67 @@
     }
 
     #[test]
+    fn a_cached_view_keeps_its_cursor_style_and_moving_away_ends_it() {
+        use crate::element::ParentElement as _;
+        use crate::style::{StyleRefinement, Styled as _};
+        use crate::view::Render;
+        use crate::widgets::div;
+
+        struct Link;
+        impl Render for Link {
+            fn render(
+                &mut self,
+                _: &mut Window,
+                _: &mut Context<Self>,
+            ) -> impl crate::element::IntoElement {
+                div().w(px(80.0)).h(px(40.0)).cursor_pointer()
+            }
+        }
+        struct Host(AnyView);
+        impl Render for Host {
+            fn render(
+                &mut self,
+                _: &mut Window,
+                _: &mut Context<Self>,
+            ) -> impl crate::element::IntoElement {
+                div().size_full().child(self.0.clone())
+            }
+        }
+
+        let app_cell = App::new_for_test(Rc::new(HeadlessPlatform::new()));
+        let mut app = app_cell.borrow_mut();
+        let window = app
+            .open_window(WindowOptions::default(), |_, cx| {
+                let link = AnyView::from(cx.new(|_| Link))
+                    .cached(StyleRefinement::default().w(px(80.0)).h(px(40.0)));
+                cx.new(|_| Host(link))
+            })
+            .expect("open");
+        window
+            .into_any()
+            .update(&mut *app, |_, window, cx| {
+                window.draw(cx);
+                let event = |x| {
+                    PlatformInput::MouseMove(MouseMoveEvent {
+                        position: point(px(x), px(20.0)),
+                        pressed_button: None,
+                        modifiers: Modifiers::default(),
+                    })
+                };
+                window.dispatch_event(event(200.0), cx);
+                assert_eq!(window.wanted_cursor_style(), CursorStyle::Arrow);
+                window.dispatch_event(event(20.0), cx);
+                assert_eq!(window.wanted_cursor_style(), CursorStyle::PointingHand);
+                // The second frame reuses the link from the first.
+                window.draw(cx);
+                assert_eq!(window.wanted_cursor_style(), CursorStyle::PointingHand);
+                window.dispatch_event(event(200.0), cx);
+                assert_eq!(window.wanted_cursor_style(), CursorStyle::Arrow);
+            })
+            .expect("update");
+    }
+
+    #[test]
     fn cached_view_hit_preserves_input_handlers_and_global_mouse_listeners() {
         use crate::input::{InputHandler, UTF16Selection};
         use crate::style::StyleRefinement;
```

- [x] **Step 4: Run the tests**

Run: `cargo test -p sprite-ui --locked `

Expected: all pass.

- [x] **Step 5: Commit**

```sh
git add crates
git commit -m "feat: change the pointer over links and dividers on Linux (#192)"
```

### Task 5: Type with an input method

**Files:**
- Modify: `crates/sprite-ui/src/platform/linux/keyboard.rs`
- Modify: `crates/sprite-ui/src/platform/linux/mod.rs`
- Modify: `crates/sprite-ui/src/platform/linux/wayland/client.rs`
- Modify: `crates/sprite-ui/src/platform/linux/wayland/mod.rs`
- Test: `crates/sprite-ui/src/platform/linux/wayland/tests.rs`
- Test: `crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs`
- Create: `crates/sprite-ui/src/platform/linux/wayland/text_input.rs`
- Modify: `crates/sprite-ui/src/platform/linux/wayland/window.rs`

**Interfaces:**
- Consumes: `WindowInner::with_input_handler`, `normalize_keystroke`.
- Produces: `TextInput`, `Client::follow_cursor`, `Client::stop_composing`, `WindowInner::cursor_area`, `typed_key`.

Committed text arrives once. One plain character counts as a key press, so programs such as `vim` keep working. A click or losing the keyboard ends unfinished text.

- [x] **Step 1: Write the failing tests**

`crates/sprite-ui/src/platform/linux/wayland/tests.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/tests.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/tests.rs
@@ -17,7 +17,7 @@
 use crate::app::{App, AppContext as _, Application, Context};
 use crate::element::{InteractiveElement as _, IntoElement, ParentElement as _};
 use crate::focus::FocusHandle;
-use crate::geometry::{Bounds, Pixels, Point, px, size};
+use crate::geometry::{Bounds, Pixels, Point, point, px, size};
 use crate::input::{EntityInputHandler, ExternalPaths, UTF16Selection};
 use crate::platform::linux::Keyboard;
 use crate::platform::{ClipboardItem, TitlebarOptions, WindowBounds, WindowOptions};
@@ -32,6 +32,8 @@
     focus: FocusHandle,
     log: Log,
     marked: Option<Range<usize>>,
+    /// How many times text arrived. Each moves the cursor.
+    typed: usize,
     seen: Option<(f32, f32, f32)>,
 }
 
@@ -100,6 +102,7 @@
         cx: &mut Context<Self>,
     ) {
         self.marked = None;
+        self.typed += 1;
         self.note(format!("text {text}"));
         match text {
             "o" => cx.open_url("https://example.com/"),
@@ -137,7 +140,8 @@
         _: &mut Window,
         _: &mut Context<Self>,
     ) -> Option<Bounds<Pixels>> {
-        None
+        let left = px(self.typed as f32 * 10.0);
+        Some(Bounds::new(point(left, px(5.0)), size(px(10.0), px(20.0))))
     }
 
     fn character_index_for_point(
@@ -195,6 +199,7 @@
             focus,
             log,
             marked: None,
+            typed: 0,
             seen: None,
         })
     })
@@ -448,3 +453,58 @@
         compositor.close();
     });
 }
+
+#[test]
+fn an_input_method_types_each_text_once() {
+    let log = run(Offers::default(), |compositor, log| {
+        ready(compositor, log);
+        compositor.focus_text_input();
+        compositor.wait("the cursor", |window| {
+            window.text_cursor == Some((0, 5, 10, 20))
+        });
+        compositor.compose(None, Some("ni"));
+        compositor.compose(None, Some("nih"));
+        // Finishing a word can start the next one.
+        compositor.compose(Some("你"), Some("h"));
+        compositor.compose(Some("好"), None);
+        // An ordinary key that the input method sends as text.
+        compositor.compose(Some("a"), None);
+        wait_for_line(log, "text a");
+        compositor.wait("the cursor to move", |window| {
+            window.text_cursor == Some((30, 5, 10, 20))
+        });
+        compositor.close();
+    });
+    assert_eq!(
+        log[1..],
+        [
+            "marked ni",
+            "marked nih",
+            "text 你",
+            "marked h",
+            "text 好",
+            "text a"
+        ]
+    );
+}
+
+#[test]
+fn unfinished_text_goes_away_with_a_click_or_the_keyboard() {
+    let log = run(Offers::default(), |compositor, log| {
+        ready(compositor, log);
+        compositor.focus_text_input();
+        compositor.compose(None, Some("ni"));
+        wait_for_line(log, "marked ni");
+        compositor.click(300.0, 10.0);
+        compositor.wait("a fresh start", |window| window.text_enabled == 2);
+        compositor.compose(None, Some("hao"));
+        compositor.leave_text_input();
+        compositor.type_key(compositor::A);
+        wait_for_line(log, "text a");
+        compositor.close();
+    });
+    assert_eq!(
+        log[1..],
+        ["marked ni", "text ", "marked hao", "text ", "text a"]
+    );
+}
```

`crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/tests/compositor.rs
@@ -23,6 +23,10 @@
     self, WpFractionalScaleManagerV1,
 };
 use wayland_protocols::wp::fractional_scale::v1::server::wp_fractional_scale_v1::WpFractionalScaleV1;
+use wayland_protocols::wp::text_input::zv3::server::zwp_text_input_manager_v3::{
+    self, ZwpTextInputManagerV3,
+};
+use wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{self, ZwpTextInputV3};
 use wayland_protocols::wp::viewporter::server::wp_viewport::{self, WpViewport};
 use wayland_protocols::wp::viewporter::server::wp_viewporter::{self, WpViewporter};
 use wayland_protocols::xdg::activation::v1::server::xdg_activation_token_v1::{
@@ -99,6 +103,10 @@
     pub pointer_shape: Option<u32>,
     /// The forms in which the application offers what it copied.
     pub copied_types: Vec<String>,
+    /// The text cursor's place that the input method was told last, and how
+    /// often input methods were turned on.
+    pub text_cursor: Option<(i32, i32, i32, i32)>,
+    pub text_enabled: usize,
     /// Whether the application finished taking dropped files.
     pub drop_finished: bool,
 }
@@ -123,6 +131,7 @@
     pointer: Option<WlPointer>,
     data_device: Option<WlDataDevice>,
     data_source: Option<WlDataSource>,
+    text_input: Option<ZwpTextInputV3>,
     offered: Offered,
     /// Pipes that the silent program keeps open.
     unanswered: Vec<OwnedFd>,
@@ -158,6 +167,7 @@
         handle.create_global::<State, WlDataDeviceManager, ()>(3, ());
         handle.create_global::<State, WpCursorShapeManagerV1, ()>(1, ());
         handle.create_global::<State, XdgActivationV1, ()>(1, ());
+        handle.create_global::<State, ZwpTextInputManagerV3, ()>(1, ());
         if offers.fractional_scale {
             handle.create_global::<State, WpFractionalScaleManagerV1, ()>(1, ());
         }
@@ -299,6 +309,33 @@
         device.drop();
     }
 
+    pub fn focus_text_input(&self) {
+        let server = self.server();
+        let surface = server.state.surface.as_ref().expect("window");
+        let input = server.state.text_input.as_ref().expect("text input");
+        input.enter(surface);
+    }
+
+    pub fn leave_text_input(&self) {
+        let server = self.server();
+        let surface = server.state.surface.as_ref().expect("window");
+        let input = server.state.text_input.as_ref().expect("text input");
+        input.leave(surface);
+    }
+
+    /// Sends what an input method makes of some keys.
+    pub fn compose(&self, finished: Option<&str>, unfinished: Option<&str>) {
+        let server = self.server();
+        let input = server.state.text_input.as_ref().expect("text input");
+        if let Some(text) = unfinished {
+            input.preedit_string(Some(text.to_owned()), 0, 0);
+        }
+        if let Some(text) = finished {
+            input.commit_string(Some(text.to_owned()));
+        }
+        input.done(1);
+    }
+
     pub fn move_pointer(&self, x: f64, y: f64) {
         wait_until("a pointer", || self.server().state.pointer.is_some());
         let server = self.server();
@@ -415,6 +452,7 @@
 global!(WlDataDeviceManager);
 global!(WpCursorShapeManagerV1);
 global!(XdgActivationV1);
+global!(ZwpTextInputManagerV3);
 
 impl GlobalDispatch<WlSeat, ()> for State {
     fn bind(
@@ -588,6 +626,23 @@
         }
     }
 }
+
+requests!(ZwpTextInputManagerV3, |state, request, init| {
+    if let zwp_text_input_manager_v3::Request::GetTextInput { id, .. } = request {
+        state.text_input = Some(init.init(id, ()));
+    }
+});
+
+requests!(ZwpTextInputV3, |state, request, _init| match request {
+    zwp_text_input_v3::Request::Enable => state.window.text_enabled += 1,
+    zwp_text_input_v3::Request::SetCursorRectangle {
+        x,
+        y,
+        width,
+        height,
+    } => state.window.text_cursor = Some((x, y, width, height)),
+    _ => {}
+});
 
 requests!(WpFractionalScaleManagerV1, |state, request, init| {
     if let wp_fractional_scale_manager_v1::Request::GetFractionalScale { id, .. } = request {
```

- [x] **Step 2: Watch them fail**

Run: `cargo test -p sprite-ui --locked wayland::`

Expected: the new tests fail.

- [x] **Step 3: Write the code**

`crates/sprite-ui/src/platform/linux/keyboard.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/keyboard.rs
+++ b/crates/sprite-ui/src/platform/linux/keyboard.rs
@@ -318,6 +318,29 @@
             .as_ref()
             .map(|keymap| keymap.keystroke(code, self.modifiers))
     }
+}
+
+/// The key that types `text`, if that is one plain character.
+pub(super) fn typed_key(text: &str) -> Option<KeyDownEvent> {
+    let character = text.chars().next().filter(|_| text.len() == 1)?;
+    if character != ' ' && !character.is_ascii_graphic() {
+        return None;
+    }
+    let keystroke = normalize_keystroke(RawKeyInput {
+        modifiers: Modifiers {
+            shift: character.is_ascii_uppercase(),
+            ..Modifiers::default()
+        },
+        named_key: (character == ' ').then_some("space"),
+        unmodified: text,
+        with_shift: text,
+        characters: text,
+        printable: Some(text),
+    });
+    Some(KeyDownEvent {
+        keystroke,
+        is_held: false,
+    })
 }
 
 /// The accent that a dead key adds. Pressing a dead key twice types it.
```

`crates/sprite-ui/src/platform/linux/mod.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/mod.rs
+++ b/crates/sprite-ui/src/platform/linux/mod.rs
@@ -4,6 +4,7 @@
 mod text;
 mod wayland;
 
+use keyboard::typed_key;
 pub use keyboard::{KeyOutput, Keyboard};
 pub use text::CosmicTextBackend;
 pub use wayland::WaylandPlatform;
```

`crates/sprite-ui/src/platform/linux/wayland/client.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/client.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/client.rs
@@ -46,6 +46,7 @@
 
 use super::clipboard::Clipboard;
 use super::links;
+use super::text_input::TextInput;
 use super::window::{WaylandWindow, WindowInner};
 use crate::geometry::{Bounds, Pixels, Point, Size, point, px, size};
 use crate::input::{
@@ -287,6 +288,7 @@
     outputs: RefCell<HashMap<ObjectId, Output>>,
     seat: RefCell<Seat>,
     clipboard: RefCell<Clipboard>,
+    text_input: RefCell<TextInput>,
     /// Tests have no compositor that can show frames.
     #[cfg(test)]
     draws: Cell<bool>,
@@ -300,6 +302,7 @@
     ) -> Result<Self> {
         let bound = Rc::new(Globals::bind(globals, queue)?);
         let clipboard = Clipboard::new(globals, &bound.seat, queue);
+        let text_input = TextInput::new(globals, &bound.seat, queue);
         let this = Self(Rc::new(Shared {
             connection: connection.clone(),
             globals: bound,
@@ -317,6 +320,7 @@
                 serial: 0,
             }),
             clipboard: RefCell::new(clipboard),
+            text_input: RefCell::new(text_input),
             #[cfg(test)]
             draws: Cell::new(true),
         }));
@@ -422,6 +426,10 @@
         &self.0.clipboard
     }
 
+    pub fn text_input(&self) -> &RefCell<TextInput> {
+        &self.0.text_input
+    }
+
     pub fn copy(&self, item: ClipboardItem) {
         let serial = self.0.seat.borrow().serial;
         let mut clipboard = self.0.clipboard.borrow_mut();
@@ -588,6 +596,7 @@
         if let Some((window, unfinished)) = keyboard_window.zip(unfinished) {
             window.key(unfinished);
         }
+        self.stop_composing();
         let (window, event) = {
             let mut seat = self.0.seat.borrow_mut();
             let first_mouse = std::mem::take(&mut seat.just_entered);
@@ -714,6 +723,7 @@
             && let Some(window) = this.window(surface)
         {
             window.frame();
+            this.follow_cursor(&window);
         }
     }
 }
```

`crates/sprite-ui/src/platform/linux/wayland/mod.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/mod.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/mod.rs
@@ -12,6 +12,7 @@
 mod client;
 mod clipboard;
 mod links;
+mod text_input;
 mod window;
 
 #[cfg(test)]
```

Create `crates/sprite-ui/src/platform/linux/wayland/text_input.rs`:

```rust
// SPDX-License-Identifier: Apache-2.0
// Copyright Zed Industries, Inc.
// Adapted for Sprite from GPUI 0.2.2, `src/platform/linux/wayland/client.rs`,
// with Sprite's changes from v0.9.1: https://github.com/zed-industries/zed.
// Changed to apply finished and unfinished text together, as the protocol
// asks, and to follow the cursor whenever a frame moves it.

//! Input methods, such as `fcitx5` for Chinese or Japanese.

use wayland_client::backend::ObjectId;
use wayland_client::globals::GlobalList;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, Proxy as _, QueueHandle, delegate_noop};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
    self, ContentHint, ContentPurpose, ZwpTextInputV3,
};

use super::client::Client;
use super::window::WindowInner;
use crate::platform::linux::{KeyOutput, typed_key};

/// What the input method says, until it says that this is all.
#[derive(Default)]
struct Pending {
    unfinished: Option<String>,
    finished: Option<String>,
}

#[derive(Default)]
pub(super) struct TextInput {
    /// `None` if the compositor has no input methods.
    device: Option<ZwpTextInputV3>,
    /// The window that gets the text.
    surface: Option<ObjectId>,
    pending: Pending,
    /// Whether unfinished text is showing.
    composing: bool,
    /// The cursor's place as the input method knows it.
    cursor: Option<[i32; 4]>,
}

impl TextInput {
    pub fn new(globals: &GlobalList, seat: &WlSeat, queue: &QueueHandle<Client>) -> Self {
        let manager: Option<ZwpTextInputManagerV3> = globals.bind(queue, 1..=1, ()).ok();
        Self {
            device: manager.map(|manager| manager.get_text_input(seat, queue, ())),
            ..Self::default()
        }
    }

    /// Turns input methods on, which also makes them start afresh.
    fn enable(&mut self, cursor: Option<[i32; 4]>) {
        self.pending = Pending::default();
        self.composing = false;
        self.cursor = cursor;
        if let Some(device) = &self.device {
            device.enable();
            device.set_content_type(ContentHint::None, ContentPurpose::Normal);
            if let Some([x, y, width, height]) = cursor {
                device.set_cursor_rectangle(x, y, width, height);
            }
            device.commit();
        }
    }

    fn disable(&self) {
        if let Some(device) = &self.device {
            device.disable();
            device.commit();
        }
    }
}

impl Client {
    fn text_window(&self) -> Option<std::rc::Rc<WindowInner>> {
        let surface = self.text_input().borrow().surface.clone();
        surface.and_then(|surface| self.window(&surface))
    }

    /// Keeps the list of suggestions at the cursor, which `window` may have
    /// moved with the frame it just drew.
    pub(super) fn follow_cursor(&self, window: &WindowInner) {
        let is_current = {
            let input = self.text_input().borrow();
            input.device.is_some() && input.surface.as_ref() == Some(&window.surface().id())
        };
        if !is_current {
            return;
        }
        let cursor = window.cursor_area();
        let mut input = self.text_input().borrow_mut();
        if let Some([x, y, width, height]) = cursor
            && input.cursor != cursor
            && let Some(device) = &input.device
        {
            device.set_cursor_rectangle(x, y, width, height);
            device.commit();
            input.cursor = cursor;
        }
    }

    /// Drops unfinished text, because a mouse button was pressed.
    pub(super) fn stop_composing(&self) {
        if !self.text_input().borrow().composing {
            return;
        }
        let Some(window) = self.text_window() else {
            return;
        };
        let cursor = window.cursor_area();
        {
            let mut input = self.text_input().borrow_mut();
            // The protocol has no other way to make it forget the text.
            input.disable();
            input.enable(cursor);
        }
        window.key(KeyOutput::Preedit(String::new()));
    }

    fn leave_text_input(&self) {
        let window = self.text_window();
        let was_composing = {
            let mut input = self.text_input().borrow_mut();
            input.disable();
            input.surface = None;
            input.pending = Pending::default();
            std::mem::take(&mut input.composing)
        };
        if was_composing && let Some(window) = window {
            window.key(KeyOutput::Preedit(String::new()));
        }
    }

    /// Applies everything the input method said since the last time.
    fn apply_text(&self) {
        let (unfinished, finished, was_composing) = {
            let mut input = self.text_input().borrow_mut();
            let Pending {
                unfinished,
                finished,
            } = std::mem::take(&mut input.pending);
            let unfinished = unfinished.filter(|text| !text.is_empty());
            let finished = finished.filter(|text| !text.is_empty());
            let was = std::mem::replace(&mut input.composing, unfinished.is_some());
            (unfinished, finished, was)
        };
        let Some(window) = self.text_window() else {
            return;
        };
        if let Some(text) = finished {
            // Some input methods also send ordinary keys as text. Programs
            // such as `vim` need them as keys.
            match typed_key(&text).filter(|_| !was_composing) {
                Some(key) => window.key_down(key),
                None => window.key(KeyOutput::Commit(text)),
            }
        } else if was_composing && unfinished.is_none() {
            window.key(KeyOutput::Preedit(String::new()));
        }
        if let Some(text) = unfinished {
            window.key(KeyOutput::Preedit(text));
        }
    }
}

delegate_noop!(Client: ignore ZwpTextInputManagerV3);

impl Dispatch<ZwpTextInputV3, ()> for Client {
    fn event(
        this: &mut Self,
        _: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { surface } => {
                let window = this.window(&surface.id());
                let cursor = window.and_then(|window| window.cursor_area());
                let mut input = this.text_input().borrow_mut();
                input.surface = Some(surface.id());
                input.enable(cursor);
            }
            zwp_text_input_v3::Event::Leave { .. } => this.leave_text_input(),
            zwp_text_input_v3::Event::PreeditString { text, .. } => {
                this.text_input().borrow_mut().pending.unfinished = text;
            }
            zwp_text_input_v3::Event::CommitString { text } => {
                this.text_input().borrow_mut().pending.finished = text;
            }
            zwp_text_input_v3::Event::Done { .. } => this.apply_text(),
            _ => {}
        }
    }
}
```

`crates/sprite-ui/src/platform/linux/wayland/window.rs`:

```diff
--- a/crates/sprite-ui/src/platform/linux/wayland/window.rs
+++ b/crates/sprite-ui/src/platform/linux/wayland/window.rs
@@ -155,6 +155,21 @@
             run(&mut handler);
             self.state.borrow_mut().input_handler.get_or_insert(handler);
         }
+    }
+
+    /// Where the text cursor is: its left, top, width and height.
+    pub(super) fn cursor_area(&self) -> Option<[i32; 4]> {
+        let mut area = None;
+        self.with_input_handler(|handler| area = handler.bounds_for_range(0..0));
+        area.map(|area| {
+            let edges = [
+                area.origin.x,
+                area.origin.y,
+                area.size.width,
+                area.size.height,
+            ];
+            edges.map(|edge| edge.0.round() as i32)
+        })
     }
 
     /// Asks the compositor to say when the next frame should be drawn. This
```

- [x] **Step 4: Run the tests**

Run: `cargo test -p sprite-ui --locked `

Expected: all pass.

- [x] **Step 5: Commit**

```sh
git add crates
git commit -m "feat: type with an input method on Linux (#192)"
```

### Task 6: Draw plain rectangles faster

**Files:**
- Modify: `crates/sprite-ui/src/gpu/wgpu/shaders/quad.wgsl`

**Interfaces:**
- Consumes: `quad.wgsl` from step 2.
- Produces: no new names.

At 3840x2400, four plain backgrounds took 16 of 21 ms per frame, because every pixel loaded the 160-byte description of its rectangle. The vertex shader now marks rectangles with one color, square corners and no border. The renderer tests already compare the pixels.

- [x] **Step 1: Write the code**

`crates/sprite-ui/src/gpu/wgpu/shaders/quad.wgsl`:

```diff
--- a/crates/sprite-ui/src/gpu/wgpu/shaders/quad.wgsl
+++ b/crates/sprite-ui/src/gpu/wgpu/shaders/quad.wgsl
@@ -30,6 +30,9 @@
     @location(2) @interpolate(flat) border: vec4<f32>,
     @location(3) @interpolate(flat) stop0: vec4<f32>,
     @location(4) @interpolate(flat) stop1: vec4<f32>,
+    @location(5) @interpolate(flat) clip: vec4<f32>,
+    // One color, with square corners and no border.
+    @location(6) @interpolate(flat) plain: u32,
 }
 
 @vertex
@@ -46,6 +49,11 @@
         out.stop0 = srgb_to_oklab(out.stop0);
         out.stop1 = srgb_to_oklab(out.stop1);
     }
+    out.clip = quad.clip;
+    let square = all(quad.corner_radii <= vec4<f32>(0.0));
+    let borderless = all(quad.border_widths <= vec4<f32>(0.0));
+    let one_color = quad.background != GRADIENT && quad.background != STRIPES;
+    out.plain = select(0u, 1u, square && borderless && one_color);
     return out;
 }
 
@@ -108,10 +116,15 @@
 
 @fragment
 fn fragment(in: Varying) -> @location(0) vec4<f32> {
-    let quad = quads[in.index];
-    if !inside(in.position.xy, quad.clip) {
+    if !inside(in.position.xy, in.clip) {
         return vec4<f32>(0.0);
     }
+    // Backgrounds cover the whole window, and loading the quad for each of
+    // their pixels takes most of the frame.
+    if in.plain != 0u {
+        return in.solid;
+    }
+    let quad = quads[in.index];
     let from_origin = in.position.xy - quad.bounds.xy;
     let half_size = quad.bounds.zw * 0.5;
     let from_center = from_origin - half_size;
```

- [x] **Step 2: Run the tests**

Run: `cargo test -p sprite-ui --locked gpu::`

Expected: all pass.

- [x] **Step 3: Commit**

```sh
git add crates
git commit -m "perf: draw plain backgrounds without loading their description (#192)"
```

### Task 7: Records

**Files:**
- Modify: `packaging/third-party-notices.py`, `THIRD-PARTY-NOTICES.md`
- Create: `docs/performance/linux-desktop/README.md`

**Interfaces:**
- Consumes: the finished program.
- Produces: nothing for other tasks.

- [x] **Step 1: Name the two new adapted files** in `packaging/third-party-notices.py`, then run `python3 packaging/third-party-notices.py > THIRD-PARTY-NOTICES.md`.
- [x] **Step 2: Compare with v0.9.1** and record it in [the comparison](../performance/linux-desktop/README.md).
- [x] **Step 3: Run every check**

```sh
CARGO_TARGET_DIR=target/lint cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all --check
python3 scripts/check_sprite_ui_boundary.py
python3 scripts/check_findings.py
python3 scripts/check_capabilities.py --base origin/master
python3 -m unittest scripts.test_ci_policy scripts.test_packaging_automation scripts.test_release_automation scripts.test_sprite_ui_boundary
env -u SPRITE_PANE SPRITE_TEST_WATCHDOG_SECS=20 cargo test --workspace --locked --no-fail-fast
```

### Task 8: The real desktop, then the notes for Linux users

**Files:**
- Modify: `README.md`, `docs/technical-reference.md`, `packaging/README.md`

- [x] **Step 1: With the owner, beside v0.9.1:** typing, `fcitx5`, copy and paste, file drop, links, Kitty graphics, SVG and Markdown images, sleep and wake, maximize, and scales 1, 1.25, 1.5 and 2.
- [x] **Step 2: Remove the notes that send Linux users to v0.9.1.** Keep one mention of the current package file name in the README, because `scripts/prepare_release.py` requires it.

## Checked in a hidden `sway` session

- Copying a selection to `wl-paste`, and pasting it back; pasting 1 MB from `wl-copy`.
- Pasting from a program that had stopped: Sprite was usable again after 1 second. This found the repeated paste, which the tests had missed.
- Dropping two files from a GTK program, with a space and an accent in their names.
- A link reaching a stand-in for `xdg-open`, with its token.
- The arrow, the divider's shape, and the arrow again.
- `fcitx5` with Pinyin: 你好 and 中国 arrived once, with the suggestions at the cursor. Plain keys and Ctrl+D still worked.

## Not in this step

- Middle-click paste, pasting images, a title bar on GNOME, and X11.
- **macOS may keep a pointer shape until something redraws.** The shared code had this fault. Only Linux uses the new method, because nobody has checked on a Mac.
