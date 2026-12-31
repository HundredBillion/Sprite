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
