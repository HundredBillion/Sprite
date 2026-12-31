//! Runs Sprite in a Wayland session.

#![expect(
    clippy::wildcard_enum_match_arm,
    reason = "protocols gain events, and Sprite needs few of them"
)]
#![expect(
    clippy::mutable_key_type,
    reason = "an object's identity never changes"
)]

mod client;
mod clipboard;
mod links;
mod text_input;
mod window;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use rustix::event::{EventfdFlags, PollFd, PollFlags, Timespec, eventfd, poll};
use rustix::io::Errno;
use wayland_client::backend::WaylandError;
use wayland_client::globals::registry_queue_init;
use wayland_client::{ConnectError, Connection, DispatchError, EventQueue};

use self::client::Client;
use super::CosmicTextBackend;
use crate::executor::{BackgroundExecutor, ForegroundExecutor, PlatformDispatcher, ProdDispatcher};
use crate::platform::{
    AnyWindowHandle, ClipboardItem, CursorStyle, Platform, PlatformDisplay, PlatformError,
    PlatformWindow, Result, TerminateReply, TextSystem, WindowParams,
};

/// The Wayland connection, its windows and its event loop.
pub struct WaylandPlatform {
    dispatcher: Arc<ProdDispatcher>,
    background_executor: BackgroundExecutor,
    foreground_executor: ForegroundExecutor,
    text_system: Arc<TextSystem>,
    connection: Connection,
    queue: RefCell<EventQueue<Client>>,
    client: Client,
    /// Readable when a task waits for the main thread.
    wake: Arc<OwnedFd>,
    on_quit: RefCell<Option<Box<dyn FnMut()>>>,
}

impl WaylandPlatform {
    /// Connects to the compositor that the environment names.
    pub fn connect() -> Result<Self> {
        let connection = Connection::connect_to_env()
            .map_err(|error| no_display(&error, std::env::var_os("DISPLAY").is_some()))?;
        Self::with_connection(connection)
    }

    fn with_connection(connection: Connection) -> Result<Self> {
        let failed =
            |error: &dyn std::fmt::Display| PlatformError::NoDisplay(format!("Wayland: {error}"));
        let (globals, queue) =
            registry_queue_init::<Client>(&connection).map_err(|error| failed(&error))?;
        let client = Client::new(&connection, &globals, &queue.handle())?;

        let wake = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)
            .map_err(|error| failed(&error))?;
        let wake = Arc::new(wake);
        let dispatcher = Arc::new(ProdDispatcher::new());
        let signal = Arc::clone(&wake);
        dispatcher.set_main_thread_waker(Some(Arc::new(move || {
            // It can only fail if it is already set, and then the loop wakes.
            rustix::io::write(&signal, &1_u64.to_ne_bytes()).ok();
        })));
        let executor = Arc::clone(&dispatcher) as Arc<dyn PlatformDispatcher>;

        Ok(Self {
            dispatcher,
            background_executor: BackgroundExecutor::new(Arc::clone(&executor)),
            foreground_executor: ForegroundExecutor::new(executor),
            text_system: Arc::new(TextSystem::new(Arc::new(CosmicTextBackend::new()))),
            connection,
            queue: RefCell::new(queue),
            client,
            wake,
            on_quit: RefCell::new(None),
        })
    }

    /// Handles everything that is waiting, then sleeps until there is more.
    fn turn(&self) -> std::result::Result<(), DispatchError> {
        self.dispatcher.run_waiting_main_thread();
        self.queue
            .borrow_mut()
            .dispatch_pending(&mut self.client.clone())?;
        if self.client.is_quitting() {
            return Ok(());
        }

        let mut wanted = PollFlags::IN;
        match self.connection.flush() {
            Ok(()) => {}
            Err(WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {
                wanted |= PollFlags::OUT;
            }
            Err(error) => return Err(error.into()),
        }
        // `None` means that events arrived in the meantime.
        let Some(events) = self.queue.borrow().prepare_read() else {
            return Ok(());
        };
        let timeout = self.client.next_repeat().map(|due| {
            let wait = due.saturating_duration_since(Instant::now());
            Timespec {
                tv_sec: i64::try_from(wait.as_secs()).unwrap_or(i64::MAX),
                tv_nsec: i64::from(wait.subsec_nanos()),
            }
        });
        let connection = events.connection_fd();
        let mut ready = [
            PollFd::new(&connection, wanted),
            PollFd::new(&self.wake, PollFlags::IN),
        ];
        match poll(&mut ready, timeout.as_ref()) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(error) => return Err(WaylandError::Io(error.into()).into()),
        }
        let arrived = !(ready[0].revents() - PollFlags::OUT).is_empty();
        let woken = !ready[1].revents().is_empty();
        if woken {
            // Cleared before the tasks run, so none is missed.
            rustix::io::read(&self.wake, &mut [0_u8; 8]).ok();
        }
        if arrived {
            match events.read() {
                Ok(_) => {}
                Err(WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.into()),
            }
        } else {
            // Only now is it certain that the key was not released meanwhile.
            self.client.repeat_key(Instant::now());
        }
        Ok(())
    }
}

/// Says why there is no Wayland display.
fn no_display(error: &ConnectError, has_x11: bool) -> PlatformError {
    PlatformError::NoDisplay(if has_x11 {
        format!("Sprite needs Wayland, and X11 is not supported yet ({error})")
    } else {
        format!("Sprite needs a Wayland session ({error})")
    })
}

impl Platform for WaylandPlatform {
    fn background_executor(&self) -> BackgroundExecutor {
        self.background_executor.clone()
    }

    fn foreground_executor(&self) -> ForegroundExecutor {
        self.foreground_executor.clone()
    }

    fn text_system(&self) -> Arc<TextSystem> {
        Arc::clone(&self.text_system)
    }

    fn run(&self, on_finish_launching: Box<dyn FnOnce()>) {
        on_finish_launching();
        while !self.client.is_quitting() {
            if let Err(error) = self.turn() {
                eprintln!("sprite: the connection to the Wayland compositor ended: {error}");
                break;
            }
        }
        let on_quit = self.on_quit.borrow_mut().take();
        if let Some(mut on_quit) = on_quit {
            on_quit();
        }
        // Closed windows disappear now, not when the program has ended.
        self.connection.flush().ok();
    }

    fn quit(&self) {
        self.client.quit();
    }

    fn activate(&self, _ignoring_other_apps: bool) {}

    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        self.client.displays()
    }

    /// Wayland does not say which display is the main one, nor where a window is.
    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        None
    }

    fn active_window(&self) -> Option<AnyWindowHandle> {
        self.client.active_window()
    }

    fn open_window(
        &self,
        handle: AnyWindowHandle,
        params: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        Ok(Box::new(self.client.open_window(handle, &params)?))
    }

    fn open_url(&self, url: &str) {
        self.client.open_url(url);
    }

    fn on_open_urls(&self, _callback: Box<dyn FnMut(Vec<String>)>) {}

    fn on_quit(&self, callback: Box<dyn FnMut()>) {
        *self.on_quit.borrow_mut() = Some(callback);
    }

    fn on_reopen(&self, _callback: Box<dyn FnMut()>) {}

    fn on_should_terminate(&self, _callback: Box<dyn FnMut(TerminateReply)>) {}

    /// Each window asks for its own, with every frame.
    fn set_cursor_style(&self, _style: CursorStyle) {}

    fn write_to_clipboard(&self, item: ClipboardItem) {
        self.client.copy(item);
    }

    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        self.client.paste()
    }

    fn on_keyboard_layout_change(&self, _callback: Box<dyn FnMut()>) {}
}
