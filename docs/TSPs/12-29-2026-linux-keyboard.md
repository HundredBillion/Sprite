# Linux Keyboard Technical Spec

> **For agentic workers:** REQUIRED SUB-SKILL: Use dmi-superpowers:subagent-driven-development (recommended) or dmi-superpowers:executing-plans to implement this TSP task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Turn the keys a Wayland compositor reports into the keystrokes and text Sprite already understands.

**Architecture:** `Keyboard` is a state machine with no event loop: it takes key codes, modifier masks and times, and returns what happened. It feeds `normalize_keystroke`, which macOS uses too. Ordinary keys and composed text come out as different results, so the window step can send each to the right place and nothing is typed twice.

**Tech Stack:** Rust 1.98.1, `xkbcommon` 0.9.0 over the system's `libxkbcommon`.

PRD: [Run Sprite on Linux with `sprite-ui`](../PRDs/12-29-2026-linux-desktop-backend.md), step 3. Decision: [ADR 0041](../adr/0041-give-linux-its-own-sprite-ui-backend.md).

## Global Constraints

- Feed `normalize_keystroke`. `Mod4` (Super) becomes `platform`. Named keys are lowercase.
- `Ctrl+Shift` with punctuation matches regardless of case.
- Support key repeat, Caps Lock, layout changes, and dead and Compose keys.
- Shortcuts keep working in layouts without Latin letters, as in v0.9.1.
- Files with adapted code stay Apache-2.0, name Zed Industries and say they were changed.
- New dependencies have permissive licenses, exact version pins and an entry in `DEPENDENCIES.md`.
- macOS behavior does not change.
- Put the pinned toolchain first: `export PATH=$HOME/.rustup/toolchains/1.98.1-x86_64-unknown-linux-gnu/bin:$PATH`, and check that `rustc -V` prints 1.98.1. Plain `cargo`, and `rustup run 1.98.1 cargo`, are Arch's newer Rust on this laptop.
- Work on the branch `feat/192-linux-keyboard`, which starts from `feat/192-linux-renderer`. Push nothing unless the owner asks.

## Differences from v0.9.1

- **Keys are named as on macOS.** Shift+1 is the key `1` with Shift, typing `!`. v0.9.1 called it `!` without Shift. `ö` is `ö`; v0.9.1 called it `;`. The US position is used only for shortcuts.
- **Keys inside a dead key or Compose sequence are not reported as key presses.** v0.9.1 also sent them as keys without text.
- **Ctrl or Super ends an unfinished sequence** and works as a shortcut.
- **Ctrl+Shift+`,` and `.`** no longer swap `<` and `>` in layouts without Latin letters.
- **Ctrl with the keypad's plus** now makes the text larger, because the key is named `+`. v0.9.1 called it `add`.

## File Structure

| File | Responsibility |
| --- | --- |
| `crates/sprite-ui/src/platform/linux/keyboard.rs` | `Keyboard` and its tests |
| `crates/sprite-ui/src/platform/linux/mod.rs` | Exports it |
| `crates/sprite-app/src/workspace/keymap.rs` | The test from a real layout to Sprite's actions |
| `crates/sprite-app/src/surface/channel.rs` | Three existing tests that fail at random |
| `Cargo.toml`, `crates/sprite-ui/Cargo.toml`, `Cargo.lock` | The dependency |
| `DEPENDENCIES.md`, `THIRD-PARTY-NOTICES.md`, `packaging/third-party-notices.py` | Dependency and license records |

---

### Task 1: Stop three existing tests from failing at random

**Files:**
- Modify: `crates/sprite-app/src/surface/channel.rs` (tests only)

**Interfaces:**
- Consumes: nothing.
- Produces: a test suite whose failures mean something.

The tests close one end of a socket and expect the next write to fail. While another test starts a program, that program briefly holds a copy of the socket, so the write succeeds and the writer waits for good. In a trial with programs starting all the time, 304 of 500 attempts got stuck; with none starting, 0 did. Sprite itself is not affected: its next write notices. `shutdown` closes the socket for every copy, and then 0 of 282,961 attempts got stuck.

- [ ] **Step 1: Prepare the worktree**

```sh
cd /home/hundredbillion/Projects/Sprite/.worktrees/linux-keyboard
git submodule update --init
```

- [ ] **Step 2: Shut the socket down**

```diff
diff --git a/crates/sprite-app/src/surface/channel.rs b/crates/sprite-app/src/surface/channel.rs
index 81157d9..a57c23b 100644
--- a/crates/sprite-app/src/surface/channel.rs
+++ b/crates/sprite-app/src/surface/channel.rs
@@ -1215,7 +1215,7 @@ mod tests {
                 let connection = SurfaceConnection::new(&stream).unwrap();
                 let writer = connection.writer();
                 assert!(connection.establish(SurfaceId(1)));
-                drop(peer);
+                close(peer);
                 let _ = connection.send("{}");
                 assert!(writer.finished_within(WRITE_TIMEOUT * 10));
             });
@@ -1309,13 +1309,20 @@ mod tests {
         assert!(warning.contains("surface=5"), "{warning}");
     }
 
+    /// Closes `peer` even if a program another test is starting still holds a
+    /// copy of it.
+    fn close(peer: LocalStream) {
+        peer.shutdown(std::net::Shutdown::Both).unwrap();
+        drop(peer);
+    }
+
     #[test]
     fn a_failed_write_leaves_later_batches_unconsumed() {
         let (stream, peer) = LocalStream::pair().unwrap();
         let connection = SurfaceConnection::new(&stream).unwrap();
         let writer = connection.writer();
         assert!(connection.establish(SurfaceId(1)));
-        drop(peer);
+        close(peer);
         // Whether the writer meets the closed peer on `opened` or on this
         // line, its write fails and the connection dies.
         let _ = connection.send("{}");
@@ -1629,7 +1636,7 @@ mod tests {
         let writer = connection.writer();
         assert!(connection.establish(SurfaceId(1)));
         assert!(connection.send_batch(["one", "two"]));
-        drop(peer);
+        close(peer);
         let _ = connection.send_batch(["gone"]);
         assert!(writer.finished_within(WRITE_TIMEOUT * 10));
         assert!(connection.is_dead());
```

- [ ] **Step 3: Run the tests**

Run: `cargo test -p sprite-app --lib surface::channel`

Expected: 48 tests pass.

- [ ] **Step 4: Commit**

```sh
git add crates/sprite-app/src/surface/channel.rs
git commit -m "test(sprite-app): close test sockets that a starting program may hold (#192)"
```

---

### Task 2: The keyboard

**Files:**
- Create: `crates/sprite-ui/src/platform/linux/keyboard.rs`
- Modify: `Cargo.toml`, `crates/sprite-ui/Cargo.toml`, `crates/sprite-ui/src/platform/linux/mod.rs`
- Test: `crates/sprite-ui/src/platform/linux/keyboard.rs`, and the `tests` module in `crates/sprite-app/src/workspace/keymap.rs`

**Interfaces:**
- Consumes: `normalize_keystroke`, `RawKeyInput` and the key events from `crate::input`.
- Produces: `sprite_ui::platform::linux::KeyOutput`, which is `Key(KeyDownEvent)`, `Preedit(String)` or `Commit(String)`, and `sprite_ui::platform::linux::Keyboard` with:
  - `new() -> Self`
  - `set_keymap(&mut self, file: &File, size: u32) -> Result<()>`
  - `set_repeat(&mut self, rate: i32, delay: i32)`
  - `set_modifiers(&mut self, depressed: u32, latched: u32, locked: u32, layout: u32) -> ModifiersChangedEvent`
  - `press(&mut self, key: u32, now: Instant) -> Vec<KeyOutput>`
  - `release(&mut self, key: u32) -> Option<KeyUpEvent>`
  - `next_repeat(&self) -> Option<Instant>` and `repeat(&mut self, now: Instant) -> Option<KeyDownEvent>`
  - `leave(&mut self) -> Option<KeyOutput>`
  - with `test-support`: `for_test(layouts: &str, compose: &str) -> Self`

- [ ] **Step 1: Add the dependency and the module**

```diff
diff --git a/Cargo.toml b/Cargo.toml
index 8574731..e8dab6d 100644
--- a/Cargo.toml
+++ b/Cargo.toml
@@ -24,6 +24,7 @@ significant_drop_tightening = "deny"
 [workspace.dependencies]
 unicode-script = "=0.5.8"
 wgpu = { version = "=31.0.1", default-features = false, features = ["std", "vulkan", "wgsl"] }
+xkbcommon = { version = "=0.9.0", default-features = false }
 cosmic-text = { version = "=0.19.0", default-features = false, features = ["std", "swash", "fontconfig"] }
 serde = { version = "=1.0.229", features = ["derive"] }
 async-channel = "=2.5.0"
diff --git a/crates/sprite-ui/Cargo.toml b/crates/sprite-ui/Cargo.toml
index d37e6a7..e4ab38e 100644
--- a/crates/sprite-ui/Cargo.toml
+++ b/crates/sprite-ui/Cargo.toml
@@ -43,6 +43,7 @@ objc2-quartz-core = { workspace = true }
 cosmic-text = { workspace = true }
 unicode-script = { workspace = true }
 wgpu = { workspace = true }
+xkbcommon = { workspace = true }
 
 [dev-dependencies]
 proptest = { workspace = true }
diff --git a/crates/sprite-ui/src/platform/linux/mod.rs b/crates/sprite-ui/src/platform/linux/mod.rs
index 9f4cd68..2f361b6 100644
--- a/crates/sprite-ui/src/platform/linux/mod.rs
+++ b/crates/sprite-ui/src/platform/linux/mod.rs
@@ -1,5 +1,7 @@
 //! Native Linux platform backend.
 
+mod keyboard;
 mod text;
 
+pub use keyboard::{KeyOutput, Keyboard};
 pub use text::CosmicTextBackend;
```

- [ ] **Step 2: Write the tests**

Create `crates/sprite-ui/src/platform/linux/keyboard.rs` with the tests. They use the layouts installed with `libxkbcommon`; a missing layout fails the test and does not skip it.

```rust
#[cfg(test)]
mod tests {
    use super::*;

    const SHIFT: u32 = 1;
    const CAPS: u32 = 1 << 1;
    const CONTROL: u32 = 1 << 2;
    const ALT: u32 = 1 << 3;
    const NUM: u32 = 1 << 4;
    const SUPER: u32 = 1 << 6;
    const ALTGR: u32 = 1 << 7;

    // Key positions, named after what a US keyboard types there.
    const ESCAPE: u32 = 1;
    const ONE: u32 = 2;
    const EIGHT: u32 = 9;
    const ZERO: u32 = 11;
    const MINUS: u32 = 12;
    const EQUAL: u32 = 13;
    const Q: u32 = 16;
    const E: u32 = 18;
    const T: u32 = 20;
    const LEFT_BRACKET: u32 = 26;
    const LEFT_CONTROL: u32 = 29;
    const A: u32 = 30;
    const SEMICOLON: u32 = 39;
    const LEFT_SHIFT: u32 = 42;
    const C: u32 = 46;
    const COMMA: u32 = 51;
    const DOT: u32 = 52;
    const SPACE: u32 = 57;
    const KEYPAD_7: u32 = 71;
    const KEYPAD_PLUS: u32 = 78;
    const COMPOSE: u32 = 127;

    const SEQUENCES: &str = r#"
<dead_acute> <dead_acute> : "´" acute
<dead_acute> <e> : "é" eacute
<dead_circumflex> <dead_circumflex> : "^" asciicircum
<dead_circumflex> <a> : "â" acircumflex
<Multi_key> <e> <q> : "≠ no"
"#;

    fn keyboard(layouts: &str) -> Keyboard {
        Keyboard::for_test(layouts, SEQUENCES)
    }

    fn keymap_file(text: &[u8]) -> (File, u32) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("sprite-keymap-{}-{number}", std::process::id());
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, [text, b"\0"].concat()).unwrap();
        let file = File::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        (file, text.len() as u32 + 1)
    }

    /// Presses and releases `key` with `modifiers` held.
    fn tap(keyboard: &mut Keyboard, key: u32, modifiers: u32) -> Vec<KeyOutput> {
        keyboard.set_modifiers(modifiers, 0, 0, 0);
        let output = keyboard.press(key, Instant::now());
        keyboard.release(key);
        output
    }

    /// Describes one ordinary key as its shortcut and its text.
    #[track_caller]
    fn typed(keyboard: &mut Keyboard, key: u32, modifiers: u32) -> (String, Option<String>) {
        let output = tap(keyboard, key, modifiers);
        let [KeyOutput::Key(event)] = output.as_slice() else {
            panic!("expected one key, not {output:?}");
        };
        assert!(!event.is_held);
        let keystroke = &event.keystroke;
        (keystroke.unparse(), keystroke.key_char.clone())
    }

    #[track_caller]
    fn check(layout: &str, cases: &[(u32, u32, &str, Option<&str>)]) {
        let mut keyboard = keyboard(layout);
        for (key, modifiers, shortcut, text) in cases {
            assert_eq!(
                typed(&mut keyboard, *key, *modifiers),
                ((*shortcut).to_owned(), text.map(str::to_owned)),
                "{layout} key {key} with modifiers {modifiers}"
            );
        }
    }

    fn commit(text: &str) -> KeyOutput {
        KeyOutput::Commit(text.into())
    }

    fn preedit(text: &str) -> KeyOutput {
        KeyOutput::Preedit(text.into())
    }

    #[test]
    fn letters_and_punctuation_are_named_and_typed() {
        check(
            "us",
            &[
                (A, 0, "a", Some("a")),
                (A, SHIFT, "shift-a", Some("A")),
                (ONE, SHIFT, "shift-1", Some("!")),
                (SPACE, 0, "space", Some(" ")),
                (A, CONTROL, "ctrl-a", None),
                (A, ALT, "alt-a", Some("a")),
                (LEFT_BRACKET, SUPER, "super-[", None),
                (T, CONTROL | SHIFT, "ctrl-shift-t", None),
                (MINUS, CONTROL | SHIFT, "ctrl-_", None),
                (EQUAL, CONTROL | SHIFT, "ctrl-+", None),
                (ZERO, CONTROL | SHIFT, "ctrl-)", None),
                (SPACE, CONTROL | SHIFT, "ctrl-shift-space", None),
            ],
        );
    }

    #[test]
    fn keys_without_text_have_lowercase_names() {
        for (key, name) in [
            (ESCAPE, "escape"),
            (14, "backspace"),
            (15, "tab"),
            (28, "enter"),
            (59, "f1"),
            (88, "f12"),
            (96, "enter"),
            (102, "home"),
            (103, "up"),
            (104, "pageup"),
            (105, "left"),
            (106, "right"),
            (107, "end"),
            (108, "down"),
            (109, "pagedown"),
            (110, "insert"),
            (111, "delete"),
        ] {
            check(
                "us",
                &[
                    (key, 0, name, None),
                    (key, CONTROL, &format!("ctrl-{name}"), None),
                    (key, SHIFT, &format!("shift-{name}"), None),
                ],
            );
        }
    }

    #[test]
    fn num_lock_chooses_what_the_keypad_types() {
        check(
            "us",
            &[
                (KEYPAD_7, 0, "home", None),
                (KEYPAD_7, NUM, "7", Some("7")),
                (KEYPAD_PLUS, 0, "+", Some("+")),
            ],
        );
    }

    #[test]
    fn caps_lock_types_capitals_without_shift() {
        let mut keyboard = keyboard("us");
        let changed = keyboard.set_modifiers(0, 0, CAPS, 0);
        assert!(changed.capslock.on);
        assert_eq!(changed.modifiers, Modifiers::default());
        let output = keyboard.press(A, Instant::now());
        let [KeyOutput::Key(event)] = output.as_slice() else {
            panic!("expected one key, not {output:?}");
        };
        assert_eq!(event.keystroke.unparse(), "a");
        assert_eq!(event.keystroke.key_char.as_deref(), Some("A"));
    }

    #[test]
    fn altgr_types_the_third_character_and_forms_shortcuts_with_it() {
        check(
            "de",
            &[
                (EIGHT, ALTGR, "8", Some("[")),
                (EIGHT, ALTGR | SUPER, "super-[", None),
                (EIGHT, ALTGR | CONTROL, "ctrl-[", None),
                (SEMICOLON, 0, "ö", Some("ö")),
                (SEMICOLON, SHIFT, "shift-ö", Some("Ö")),
            ],
        );
    }

    #[test]
    fn shortcuts_work_in_layouts_without_latin_letters() {
        check(
            "ru",
            &[
                (C, 0, "с", Some("с")),
                (C, CONTROL, "ctrl-c", None),
                (C, CONTROL | SHIFT, "ctrl-shift-c", None),
                (LEFT_BRACKET, SUPER, "super-[", None),
                (COMMA, CONTROL | SHIFT, "ctrl-<", None),
                (DOT, CONTROL | SHIFT, "ctrl->", None),
            ],
        );
    }

    #[test]
    fn the_layout_can_change_between_keys() {
        let mut keyboard = keyboard("us,ru");
        assert_eq!(typed(&mut keyboard, C, 0).0, "c");
        keyboard.set_modifiers(0, 0, 0, 1);
        let output = keyboard.press(C, Instant::now());
        assert!(
            matches!(&output[..], [KeyOutput::Key(event)] if event.keystroke.key == "с"),
            "{output:?}"
        );
    }

    #[test]
    fn a_dead_key_and_a_letter_commit_one_text() {
        let mut keyboard = keyboard("de");
        assert_eq!(tap(&mut keyboard, EQUAL, 0), [preedit("´")]);
        assert_eq!(tap(&mut keyboard, E, 0), [commit("é")]);
        assert_eq!(typed(&mut keyboard, E, 0).1.as_deref(), Some("e"));
        // Twice types the accent itself.
        assert_eq!(tap(&mut keyboard, EQUAL, 0), [preedit("´")]);
        assert_eq!(tap(&mut keyboard, EQUAL, 0), [commit("´")]);
    }

    #[test]
    fn a_letter_the_accent_does_not_fit_keeps_both() {
        let mut keyboard = keyboard("de");
        tap(&mut keyboard, EQUAL, 0);
        let output = tap(&mut keyboard, Q, 0);
        assert_eq!(output.len(), 2, "{output:?}");
        assert_eq!(output[0], commit("´"));
        assert!(matches!(&output[1], KeyOutput::Key(event) if event.keystroke.key == "q"));

        // Another dead key starts over with its own accent.
        const CIRCUMFLEX: u32 = 41;
        tap(&mut keyboard, EQUAL, 0);
        assert_eq!(
            tap(&mut keyboard, CIRCUMFLEX, 0),
            [commit("´"), preedit("^")]
        );
        assert_eq!(tap(&mut keyboard, A, 0), [commit("â")]);
    }

    #[test]
    fn a_shortcut_drops_unfinished_text() {
        let mut keyboard = keyboard("de");
        tap(&mut keyboard, EQUAL, 0);
        let output = tap(&mut keyboard, C, CONTROL);
        assert_eq!(output[0], preedit(""));
        assert!(
            matches!(&output[1..], [KeyOutput::Key(event)] if event.keystroke.unparse() == "ctrl-c")
        );
        assert_eq!(typed(&mut keyboard, E, 0).1.as_deref(), Some("e"));
    }

    #[test]
    fn a_compose_sequence_commits_its_text() {
        let mut keyboard = keyboard("us");
        assert_eq!(tap(&mut keyboard, COMPOSE, 0), []);
        assert_eq!(keyboard.press(LEFT_SHIFT, Instant::now()), []);
        assert_eq!(tap(&mut keyboard, E, 0), []);
        assert_eq!(tap(&mut keyboard, Q, 0), [commit("≠ no")]);
        assert_eq!(typed(&mut keyboard, Q, 0).0, "q");
    }

    #[test]
    fn a_release_is_reported_only_after_its_press() {
        let mut keyboard = keyboard("de");
        let now = Instant::now();
        assert_eq!(
            keyboard.release(A),
            None,
            "held before the window had focus"
        );
        keyboard.press(A, now);
        assert_eq!(keyboard.release(A).unwrap().keystroke.key, "a");
        assert_eq!(keyboard.release(A), None);
        keyboard.press(EQUAL, now);
        assert_eq!(
            keyboard.release(EQUAL),
            None,
            "a dead key is not a key press"
        );
        assert_eq!(keyboard.press(LEFT_CONTROL, now), []);
        assert_eq!(keyboard.release(LEFT_CONTROL), None);
    }

    #[test]
    fn a_held_key_repeats_until_it_is_released() {
        let mut keyboard = keyboard("us");
        keyboard.set_repeat(50, 200);
        let start = Instant::now();
        let after = |milliseconds| start + Duration::from_millis(milliseconds);
        keyboard.press(A, start);
        assert_eq!(keyboard.next_repeat(), Some(after(200)));
        assert_eq!(keyboard.repeat(after(199)), None);
        let event = keyboard.repeat(after(200)).unwrap();
        assert!(event.is_held);
        assert_eq!(event.keystroke.key_char.as_deref(), Some("a"));
        assert_eq!(keyboard.next_repeat(), Some(after(220)));
        // A late call repeats once.
        assert!(keyboard.repeat(after(900)).is_some());
        assert_eq!(keyboard.next_repeat(), Some(after(920)));
        // Shift changes the text and does not stop the repeat.
        keyboard.press(LEFT_SHIFT, after(910));
        keyboard.set_modifiers(SHIFT, 0, 0, 0);
        let event = keyboard.repeat(after(920)).unwrap();
        assert_eq!(event.keystroke.key_char.as_deref(), Some("A"));

        keyboard.press(E, after(930));
        keyboard.release(A);
        assert_eq!(keyboard.next_repeat(), Some(after(1130)));
        keyboard.release(E);
        assert_eq!(keyboard.next_repeat(), None);

        keyboard.press(A, after(1200));
        assert_eq!(keyboard.leave(), None);
        assert_eq!(keyboard.next_repeat(), None);
        assert_eq!(keyboard.release(A), None);

        keyboard.set_repeat(0, 200);
        keyboard.press(A, after(1300));
        assert_eq!(keyboard.next_repeat(), None);
    }

    #[test]
    fn dead_keys_do_not_repeat_and_losing_focus_drops_them() {
        let mut keyboard = keyboard("de");
        keyboard.press(EQUAL, Instant::now());
        assert_eq!(keyboard.next_repeat(), None);
        assert_eq!(keyboard.leave(), Some(preedit("")));
        assert_eq!(typed(&mut keyboard, E, 0).1.as_deref(), Some("e"));
    }

    #[test]
    fn a_keymap_comes_from_the_compositors_file() {
        let source = keyboard("fr");
        let text = source
            .keymap
            .as_ref()
            .unwrap()
            .keymap
            .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
        let (file, size) = keymap_file(text.as_bytes());
        let mut keyboard = Keyboard::new();
        assert_eq!(keyboard.press(Q, Instant::now()), [], "no keymap yet");
        keyboard.set_keymap(&file, size).unwrap();
        assert_eq!(typed(&mut keyboard, Q, 0).0, "a");

        assert!(keyboard.set_keymap(&file, size + 100).is_err());
        let (broken, size) = keymap_file(b"not a keymap");
        assert!(keyboard.set_keymap(&broken, size).is_err());
        assert_eq!(typed(&mut keyboard, Q, 0).0, "a", "the old keymap stays");
    }
}
```

Add the test that #192 requires, from a key on a real layout to Sprite's actions and the terminal:

```diff
diff --git a/crates/sprite-app/src/workspace/keymap.rs b/crates/sprite-app/src/workspace/keymap.rs
index 8bc76ae..1ecbd0a 100644
--- a/crates/sprite-app/src/workspace/keymap.rs
+++ b/crates/sprite-app/src/workspace/keymap.rs
@@ -1016,4 +1016,76 @@ mod tests {
             Some(WorkspaceAction::Focus(Direction::Left))
         );
     }
+
+    /// From a key on a real layout, through `xkbcommon`, to what Sprite does.
+    #[cfg(target_os = "linux")]
+    #[test]
+    fn linux_keys_reach_shortcuts_and_the_terminal() {
+        use crate::input::gpui_key_event;
+        use sprite_term::KeyAction;
+        use sprite_ui::platform::linux::{KeyOutput, Keyboard};
+
+        const SHIFT: u32 = 1;
+        const CONTROL: u32 = 1 << 2;
+        const ALT: u32 = 1 << 3;
+        const SUPER: u32 = 1 << 6;
+        const ALTGR: u32 = 1 << 7;
+
+        let press = |layout: &str, key: u32, modifiers: u32| {
+            let mut keyboard = Keyboard::for_test(layout, "");
+            keyboard.set_modifiers(modifiers, 0, 0, 0);
+            let output = keyboard.press(key, std::time::Instant::now());
+            let [KeyOutput::Key(event)] = output.as_slice() else {
+                panic!("expected one key, not {output:?}");
+            };
+            event.keystroke.clone()
+        };
+
+        use WorkspaceAction as Action;
+        for (layout, key, modifiers, action) in [
+            ("us", 26, SUPER, Action::Focus(Direction::Left)),
+            ("us", 27, SUPER, Action::Focus(Direction::Right)),
+            ("de", 9, SUPER | ALTGR, Action::Focus(Direction::Left)),
+            ("us", 17, SUPER, Action::Quit),
+            ("us", 20, CONTROL | SHIFT, Action::NewTab),
+            ("ru", 20, CONTROL | SHIFT, Action::NewTab),
+            ("us", 32, CONTROL | SHIFT, Action::SplitRight),
+            ("us", 13, CONTROL | SHIFT, Action::FontLarger),
+            ("us", 12, CONTROL | SHIFT, Action::FontSmaller),
+            ("us", 11, CONTROL | SHIFT, Action::FontReset),
+            ("us", 57, CONTROL | SHIFT, Action::CycleFocus),
+            ("us", 109, CONTROL | SHIFT, Action::NextTab),
+            (
+                "us",
+                105,
+                CONTROL | SHIFT | ALT,
+                Action::Resize(Direction::Left),
+            ),
+        ] {
+            assert_eq!(
+                workspace_action(&press(layout, key, modifiers)),
+                Some(action),
+                "{layout} key {key} with modifiers {modifiers}"
+            );
+        }
+
+        for (layout, key, modifiers, name, text) in [
+            ("us", 30, 0, "a", Some("a")),
+            ("us", 30, SHIFT, "a", Some("A")),
+            ("us", 46, CONTROL, "c", None),
+            ("ru", 46, CONTROL, "c", None),
+            ("ru", 46, 0, "с", Some("с")),
+            ("de", 9, ALTGR, "8", Some("[")),
+            ("us", 28, 0, "enter", None),
+            ("us", 103, 0, "up", None),
+            ("us", 63, 0, "f5", None),
+        ] {
+            let keystroke = press(layout, key, modifiers);
+            assert_eq!(workspace_action(&keystroke), None);
+            let event = gpui_key_event(&keystroke, KeyAction::Press);
+            assert_eq!(event.logical_key, name);
+            assert_eq!(event.text.as_deref(), text, "{layout} {name}");
+            assert_eq!(event.modifiers.control, modifiers & CONTROL != 0);
+        }
+    }
 }
```

- [ ] **Step 3: Run them and see them fail**

Run: `cargo test -p sprite-ui --lib linux::keyboard`

Expected: FAIL to compile, `Keyboard` and `KeyOutput` not found.

- [ ] **Step 4: Write the keyboard**

Put this above the tests in `keyboard.rs`:

```rust
// SPDX-License-Identifier: Apache-2.0
// Copyright Zed Industries, Inc.
// Adapted for Sprite from GPUI 0.2.2, `src/platform/linux/platform.rs` and
// `src/platform/linux/wayland/client.rs`: https://github.com/zed-industries/zed.
// Changed to feed `normalize_keystroke`, to keep composed text apart from
// ordinary keys, and to work without an event loop.

//! Turns Wayland key codes into keystrokes and composed text.

use std::collections::HashSet;
use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::time::{Duration, Instant};

use xkbcommon::xkb::{self, Keycode, Keysym};

use crate::input::{
    Capslock, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, ModifiersChangedEvent, RawKeyInput,
    normalize_keystroke,
};
use crate::platform::{PlatformError, Result};

/// Wayland sends evdev codes, and `xkb` counts from 8.
const EVDEV_OFFSET: u32 = 8;
/// The level that AltGr selects. Shift alone selects the one below it.
const ALTGR_LEVEL: u32 = 2;

/// What a key press leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyOutput {
    /// An ordinary key.
    Key(KeyDownEvent),
    /// Replaces the unfinished text of a dead key or Compose sequence. Empty
    /// text removes it.
    Preedit(String),
    /// Finished text, which ends any unfinished text.
    Commit(String),
}

/// One seat's keyboard.
pub struct Keyboard {
    context: xkb::Context,
    compose: Option<xkb::compose::State>,
    /// The unfinished text shown to the user.
    preedit: String,
    keymap: Option<Keymap>,
    modifiers: Modifiers,
    /// Keys whose press was reported, so their release is reported too.
    reported: HashSet<Keycode>,
    repeat_delay: Duration,
    /// `None` if the user turned key repeat off.
    repeat_interval: Option<Duration>,
    repeating: Option<(Keycode, Instant)>,
}

struct Keymap {
    keymap: xkb::Keymap,
    state: xkb::State,
}

impl Default for Keyboard {
    fn default() -> Self {
        Self::new()
    }
}

impl Keyboard {
    /// Reads the user's Compose sequences. Keys do nothing until a keymap is set.
    pub fn new() -> Self {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .filter_map(std::env::var_os)
            .find(|locale| !locale.is_empty())
            .unwrap_or_else(|| "C".into());
        let table =
            xkb::compose::Table::new_from_locale(&context, &locale, xkb::compose::COMPILE_NO_FLAGS);
        Self::with_compose(context, table.ok())
    }

    fn with_compose(context: xkb::Context, table: Option<xkb::compose::Table>) -> Self {
        Self {
            context,
            compose: table
                .map(|table| xkb::compose::State::new(&table, xkb::compose::STATE_NO_FLAGS)),
            preedit: String::new(),
            keymap: None,
            modifiers: Modifiers::default(),
            reported: HashSet::new(),
            repeat_delay: Duration::from_millis(600),
            repeat_interval: Some(Duration::from_millis(40)),
            repeating: None,
        }
    }

    /// A keyboard with the named `xkb` layouts, such as `us` or `us,ru`, with
    /// Menu as its Compose key, and with the Compose sequences in `compose`
    /// instead of the user's.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(layouts: &str, compose: &str) -> Self {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let table = xkb::compose::Table::new_from_buffer(
            &context,
            compose,
            "en_US.UTF-8",
            xkb::compose::FORMAT_TEXT_V1,
            xkb::compose::COMPILE_NO_FLAGS,
        );
        let mut keyboard = Self::with_compose(context, table.ok());
        keyboard.keymap = xkb::Keymap::new_from_names(
            &keyboard.context,
            "evdev",
            "pc105",
            layouts,
            "",
            Some("compose:menu".to_owned()),
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .map(Keymap::new);
        assert!(keyboard.keymap.is_some(), "no keymap for {layouts}");
        keyboard
    }

    /// Uses the keymap in the first `size` bytes of `file`, which the
    /// compositor sends.
    pub fn set_keymap(&mut self, file: &File, size: u32) -> Result<()> {
        let unreadable =
            |reason: &str| PlatformError::Unsupported(format!("the keyboard layout {reason}"));
        let mut text = vec![0; size as usize];
        file.read_exact_at(&mut text, 0)
            .map_err(|error| unreadable(&format!("could not be read: {error}")))?;
        let end = text.iter().position(|byte| *byte == 0);
        text.truncate(end.unwrap_or(text.len()));
        let text = String::from_utf8(text).map_err(|_| unreadable("is not text"))?;
        let keymap = xkb::Keymap::new_from_string(
            &self.context,
            text,
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .ok_or_else(|| unreadable("could not be understood"))?;
        self.keymap = Some(Keymap::new(keymap));
        self.modifiers = Modifiers::default();
        self.repeating = None;
        Ok(())
    }

    /// Sets how long a key is held before it repeats, in milliseconds, and how
    /// often it repeats each second. A rate of 0 turns repeat off.
    pub fn set_repeat(&mut self, rate: i32, delay: i32) {
        let rate = u32::try_from(rate).unwrap_or(0);
        self.repeat_interval = (rate > 0).then(|| Duration::from_secs(1) / rate);
        self.repeat_delay = Duration::from_millis(u64::try_from(delay).unwrap_or(0));
        if rate == 0 {
            self.repeating = None;
        }
    }

    /// Takes the modifier masks and the layout that the compositor reports.
    pub fn set_modifiers(
        &mut self,
        depressed: u32,
        latched: u32,
        locked: u32,
        layout: u32,
    ) -> ModifiersChangedEvent {
        let mut capslock = Capslock::default();
        if let Some(Keymap { state, .. }) = &mut self.keymap {
            state.update_mask(depressed, latched, locked, 0, 0, layout);
            let active = |name| state.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE);
            self.modifiers = Modifiers {
                control: active(xkb::MOD_NAME_CTRL),
                alt: active(xkb::MOD_NAME_ALT),
                shift: active(xkb::MOD_NAME_SHIFT),
                platform: active(xkb::MOD_NAME_LOGO),
                function: false,
            };
            capslock.on = active(xkb::MOD_NAME_CAPS);
        }
        ModifiersChangedEvent {
            modifiers: self.modifiers,
            capslock,
        }
    }

    /// Takes a pressed key. Handle the results in order.
    pub fn press(&mut self, key: u32, now: Instant) -> Vec<KeyOutput> {
        let mut output = Vec::new();
        let code = Keycode::new(key + EVDEV_OFFSET);
        let Some(keymap) = &self.keymap else {
            return output;
        };
        let symbol = keymap.state.key_get_one_sym(code);
        if symbol.is_modifier_key() {
            return output;
        }
        let repeats = keymap.keymap.key_repeats(code);
        self.repeating = None;
        if self.compose(symbol, &mut output) {
            return output;
        }
        if let Some(keystroke) = self.keystroke(code) {
            self.reported.insert(code);
            if repeats && self.repeat_interval.is_some() {
                self.repeating = Some((code, now + self.repeat_delay));
            }
            output.push(KeyOutput::Key(KeyDownEvent {
                keystroke,
                is_held: false,
            }));
        }
        output
    }

    /// Takes a released key. Returns nothing if its press was not reported as
    /// an ordinary key.
    pub fn release(&mut self, key: u32) -> Option<KeyUpEvent> {
        let code = Keycode::new(key + EVDEV_OFFSET);
        if self
            .repeating
            .is_some_and(|(repeating, _)| repeating == code)
        {
            self.repeating = None;
        }
        if !self.reported.remove(&code) {
            return None;
        }
        self.keystroke(code)
            .map(|keystroke| KeyUpEvent { keystroke })
    }

    /// When [`Self::repeat`] is due.
    pub fn next_repeat(&self) -> Option<Instant> {
        self.repeating.map(|(_, due)| due)
    }

    /// Repeats the held key if it is due. A late call repeats it once, so a
    /// busy moment does not cause a burst.
    pub fn repeat(&mut self, now: Instant) -> Option<KeyDownEvent> {
        let (code, due) = self.repeating?;
        if now < due {
            return None;
        }
        self.repeating = self.repeat_interval.map(|interval| (code, now + interval));
        self.keystroke(code).map(|keystroke| KeyDownEvent {
            keystroke,
            is_held: true,
        })
    }

    /// Forgets held keys and unfinished text, because the window lost the
    /// keyboard.
    pub fn leave(&mut self) -> Option<KeyOutput> {
        self.repeating = None;
        self.reported.clear();
        if let Some(compose) = &mut self.compose {
            compose.reset();
        }
        self.show_preedit(String::new())
    }

    fn show_preedit(&mut self, text: String) -> Option<KeyOutput> {
        if self.preedit == text {
            return None;
        }
        self.preedit.clone_from(&text);
        Some(KeyOutput::Preedit(text))
    }

    /// Offers a key to the Compose sequences. Returns `true` if they used it.
    fn compose(&mut self, symbol: Keysym, output: &mut Vec<KeyOutput>) -> bool {
        let Some(compose) = &mut self.compose else {
            return false;
        };
        // A shortcut is never part of a sequence.
        if self.modifiers.control || self.modifiers.platform {
            compose.reset();
            output.extend(self.show_preedit(String::new()));
            return false;
        }
        compose.feed(symbol);
        if compose.status() == xkb::Status::Cancelled {
            // Keep what was typed, and let this key start a new sequence.
            if !self.preedit.is_empty() {
                output.push(KeyOutput::Commit(std::mem::take(&mut self.preedit)));
            }
            compose.reset();
            compose.feed(symbol);
        }
        match compose.status() {
            xkb::Status::Composing => {
                let text = compose.utf8().or_else(|| accent(compose, symbol));
                output.extend(self.show_preedit(text.unwrap_or_default()));
                true
            }
            xkb::Status::Composed => {
                let text = compose.utf8().unwrap_or_default();
                compose.reset();
                self.preedit.clear();
                output.push(KeyOutput::Commit(text));
                true
            }
            xkb::Status::Nothing | xkb::Status::Cancelled => false,
        }
    }

    fn keystroke(&self, code: Keycode) -> Option<Keystroke> {
        self.keymap
            .as_ref()
            .map(|keymap| keymap.keystroke(code, self.modifiers))
    }
}

/// The accent that a dead key adds. Pressing a dead key twice types it.
fn accent(compose: &xkb::compose::State, dead_key: Keysym) -> Option<String> {
    let mut twice =
        xkb::compose::State::new(&compose.compose_table(), xkb::compose::STATE_NO_FLAGS);
    twice.feed(dead_key);
    twice.feed(dead_key);
    (twice.status() == xkb::Status::Composed)
        .then(|| twice.utf8())
        .flatten()
}

impl Keymap {
    fn new(keymap: xkb::Keymap) -> Self {
        Self {
            state: xkb::State::new(&keymap),
            keymap,
        }
    }

    /// What `code` types in the current layout with only Shift held or nothing.
    fn text(&self, code: Keycode, shift: bool) -> String {
        let mut state = xkb::State::new(&self.keymap);
        let shift = if shift {
            1 << self.keymap.mod_get_index(xkb::MOD_NAME_SHIFT)
        } else {
            0
        };
        state.update_mask(shift, 0, 0, 0, 0, self.state.key_get_layout(code));
        symbol_text(state.key_get_one_sym(code))
    }

    fn keystroke(&self, code: Keycode, modifiers: Modifiers) -> Keystroke {
        let symbol = self.state.key_get_one_sym(code);
        let typed = symbol_text(symbol);
        let mut unmodified = self.text(code, false);
        let mut with_shift = self.text(code, true);
        let shortcut = modifiers.control || modifiers.platform || modifiers.alt;
        let level = self
            .state
            .key_get_level(code, self.state.key_get_layout(code));
        if symbol.is_keypad_key() || (shortcut && level >= ALTGR_LEVEL && !typed.is_empty()) {
            // Num Lock and AltGr choose the character, so it names the key.
            unmodified.clone_from(&typed);
            with_shift.clone_from(&typed);
        } else if shortcut
            && !unmodified.is_ascii()
            && let Some((plain, shifted)) = us_characters(code)
        {
            // Shortcuts name Latin keys, which this layout does not have here.
            unmodified = plain.to_string();
            with_shift = shifted.to_string();
        }
        normalize_keystroke(RawKeyInput {
            modifiers,
            named_key: named_key(symbol),
            unmodified: &unmodified,
            with_shift: &with_shift,
            // Keys without a character are known by their symbol, such as `f1`.
            characters: &xkb::keysym_get_name(symbol).to_lowercase(),
            printable: Some(&typed),
        })
    }
}

/// The character of `symbol`, or nothing for keys such as Escape.
fn symbol_text(symbol: Keysym) -> String {
    let mut text = xkb::keysym_to_utf8(symbol);
    text.retain(|character| !character.is_control());
    text
}

/// Names that differ from the symbol's own name, or that must win over its
/// character.
fn named_key(symbol: Keysym) -> Option<&'static str> {
    Some(match symbol {
        Keysym::space | Keysym::KP_Space => "space",
        Keysym::Return | Keysym::KP_Enter => "enter",
        Keysym::Tab | Keysym::ISO_Left_Tab | Keysym::KP_Tab => "tab",
        Keysym::Prior | Keysym::KP_Prior => "pageup",
        Keysym::Next | Keysym::KP_Next => "pagedown",
        Keysym::KP_Home => "home",
        Keysym::KP_End => "end",
        Keysym::KP_Left => "left",
        Keysym::KP_Right => "right",
        Keysym::KP_Up => "up",
        Keysym::KP_Down => "down",
        Keysym::KP_Insert => "insert",
        Keysym::KP_Delete => "delete",
        Keysym::XF86_Back => "back",
        Keysym::XF86_Forward => "forward",
        Keysym::XF86_Cut => "cut",
        Keysym::XF86_Copy => "copy",
        Keysym::XF86_Paste => "paste",
        _ => return None,
    })
}

/// What a US keyboard types with the key at this position, without and with Shift.
fn us_characters(code: Keycode) -> Option<(char, char)> {
    const ROWS: [(u32, &str, &str); 5] = [
        (10, "1234567890-=", "!@#$%^&*()_+"),
        (24, "qwertyuiop[]", "QWERTYUIOP{}"),
        (38, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
        (51, "\\", "|"),
        (52, "zxcvbnm,./", "ZXCVBNM<>?"),
    ];
    ROWS.iter().find_map(|(first, plain, shifted)| {
        let index = code.raw().checked_sub(*first)? as usize;
        Some((plain.chars().nth(index)?, shifted.chars().nth(index)?))
    })
}
```

- [ ] **Step 5: Test and lint side by side**

```sh
(CARGO_TARGET_DIR=target/lint cargo clippy --workspace --all-targets -- -D warnings) & lint=$!
cargo test -p sprite-ui && cargo test -p sprite-app --lib linux_keys; tests=$?
wait $lint && [ $tests -eq 0 ] && cargo fmt --all --check && echo PASS
```

Expected: the 15 tests in `platform::linux::keyboard` pass with the rest of the crate, `linux_keys_reach_shortcuts_and_the_terminal` passes, then `PASS`. `xkbcommon` prints two errors about the broken keymap that one test gives it.

- [ ] **Step 6: Commit**

```sh
git add Cargo.toml Cargo.lock crates
git commit -m "feat(sprite-ui): read the Linux keyboard (#192)"
```

---

### Task 3: Records

**Files:**
- Modify: `DEPENDENCIES.md`, `THIRD-PARTY-NOTICES.md`, `packaging/third-party-notices.py`

**Interfaces:**
- Consumes: Task 2's dependency and adapted file.
- Produces: complete license records. CI and the Arch package already install `libxkbcommon`.

- [ ] **Step 1: Record the dependency and credit GPUI**

```diff
diff --git a/DEPENDENCIES.md b/DEPENDENCIES.md
index 778e3d0..f43e677 100644
--- a/DEPENDENCIES.md
+++ b/DEPENDENCIES.md
@@ -21,7 +21,7 @@ the dependency removes from Sprite.
 
 ## Current direct dependencies
 
-Fourteen direct external runtime crates: thirteen exact version requirements and
+Fifteen direct external runtime crates: fourteen exact version requirements and
 `resvg` with a compatible `0.45.1` requirement. All resolved versions are locked
 in `Cargo.lock`. Test-only dependencies `flate2 =1.1.9` (`sprite-term`) and
 `proptest =1.10.0` (`sprite-app`) are separate from the runtime count.
@@ -205,6 +205,24 @@ enabled. OpenGL, which it could fall back to, is off.
 **Pin and updates.** Exact pin. Major versions change the API often. Updates need
 the `gpu::wgpu` tests on a real GPU and on Mesa's software driver.
 
+### `xkbcommon` `=0.9.0` (Linux only)
+
+**Capability.** Reading the keyboard layout a Wayland compositor sends, and the
+user's dead key and Compose sequences.
+
+**Why not std.** The standard library has no keyboard support. Layouts and
+Compose files have formats of their own, and every Wayland compositor and
+toolkit reads them with this C library.
+
+**Features.** Defaults off. `wayland` would only map the layout's file into
+memory, and Sprite reads it instead. `x11` waits for the X11 decision.
+
+**License and source.** MIT. <https://github.com/rust-x-bindings/xkbcommon-rs>.
+It links the system's `libxkbcommon`, which the Arch package already requires.
+
+**Pin and updates.** Exact pin. Updates need the `platform::linux::keyboard`
+tests.
+
 ### `png` `=0.18.1`
 
 **Capability.** Decoding PNG images transmitted through the Kitty graphics
diff --git a/packaging/third-party-notices.py b/packaging/third-party-notices.py
index a6e8ae3..2b5c650 100644
--- a/packaging/third-party-notices.py
+++ b/packaging/third-party-notices.py
@@ -105,7 +105,8 @@ def main():
 
     out.write("## Code adapted from GPUI\n\n")
     out.write(
-        "`crates/sprite-ui/src/platform/linux/text.rs` is adapted from GPUI 0.2.2,\n"
+        "`text.rs` and `keyboard.rs` in `crates/sprite-ui/src/platform/linux/` are\n"
+        "adapted from GPUI 0.2.2,\n"
         "copyright Zed Industries, Inc., https://github.com/zed-industries/zed,\n"
         "under Apache-2.0 only. The full text is in `LICENSE-APACHE`.\n\n"
     )
```

- [ ] **Step 2: Regenerate the notices**

Run: `python3 packaging/third-party-notices.py > THIRD-PARTY-NOTICES.md`, then read `git diff THIRD-PARTY-NOTICES.md`.

Expected: `keyboard.rs` is credited to GPUI, and `xkbcommon` and `xkeysym` are added.

- [ ] **Step 3: Run every check**

```sh
(CARGO_TARGET_DIR=target/lint cargo clippy --workspace --all-targets --locked -- -D warnings) & lint=$!
(python3 scripts/check_sprite_ui_boundary.py &&
  python3 -m unittest scripts.test_ci_policy scripts.test_packaging_automation scripts.test_release_automation scripts.test_sprite_ui_boundary) & scripts=$!
wait $lint && wait $scripts && cargo fmt --all --check &&
  env -u SPRITE_PANE SPRITE_TEST_WATCHDOG_SECS=20 cargo test --workspace --locked --no-fail-fast && echo PASS
```

`SPRITE_PANE` must be unset, as in the font step. The tests run after the lints, because `only_the_displayed_url_opens_once_for_each_intentional_click` can run out of its 20 seconds on a busy computer.

Expected: `PASS`.

- [ ] **Step 4: Commit**

```sh
git add DEPENDENCIES.md THIRD-PARTY-NOTICES.md packaging
git commit -m "chore: records for the Linux keyboard (#192)"
```

## Checked while planning

The code above ran in a throwaway copy. The system's own Compose table gave the right preview for 13 accents, and Compose `m` `s` gave 😄. Reading that table takes about 3 ms when Sprite starts, and a key press takes about 3 µs.

## Not in this step

- Nothing uses `Keyboard` in the running application until PRD step 4, which connects it to Wayland and runs the repeat timer. `Key` then goes through `KeyTextScope`; `Preedit` and `Commit` go to the input handler.
- A mouse click in the middle of a dead key sequence is handled with the window.
- Input methods such as `fcitx5` come in PRD step 5.
