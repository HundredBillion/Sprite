# GPUI 0.2.2 local patch provenance

Source is the published crates.io `gpui-0.2.2.crate`, obtained from the local
Cargo cache and verified before extraction. Cargo.lock before this patch
independently recorded SHA256
`979b45cfa6ec723b6f42330915a1b3769b930d02b2d505f9697f8ca602bee707`.
Canonical archive: https://static.crates.io/crates/gpui/gpui-0.2.2.crate .
All published files, including `LICENSE-APACHE`, Cargo manifests and source
metadata, are preserved. Exact `=0.2.2` and existing features remain unchanged.

`patches/gpui-0.2.2-native-text.patch` is the complete additive input-origin
patch. `patches/gpui-0.2.2-should-terminate.patch` follows it (see "Should-terminate
hook" below), `patches/gpui-0.2.2-test-scale-factor.patch` follows that (see
"Test window scale factor" below), and `patches/gpui-0.2.2-test-block-wakeup.patch`
follows that (see "Test executor wake-up" below), and the later sections
describe the patches after it; `PATCHES` in the checker lists them all in
application order.
`python3 scripts/check_gpui_patch.py` verifies every byte of the local
tree against the checksum-verified archive after replaying each unified hunk at its exact lines and context, without
offset/fuzz, including additions and unexpected files. The checker uses Python 3.9+
standard-library reads only, without archive extraction or system patch tools. `--fetch` obtains the exact
archive if it is not cached; CI does this before its offline gate. The Python
suite includes a copied-tree license tamper control and portable tests of the
actual Cocoa scope helper and exact Wayland production match arms, including
an old-condition negative control.

The local package is excluded from the workspace. Before formatting, a dry
`cargo fmt --all -- --check` confirmed only Sprite files were visited. Published
GPUI source is not wholesale formatted; modified files retain upstream style
and the new helper has its own rustfmt gate. Cargo.lock changes only the GPUI
source/checksum lines, because path packages cannot have registry checksums;
the integrity checker restores that source guarantee.

## Caller inventory

All `replace_text_in_range` / `dispatch_input` consumers in the pinned package
were read, including compatibility-only Windows (Sprite supports Unix only).

- `input.rs`: EntityInputHandler's new default forwards to ordinary replace;
  ElementInputHandler forwards the new callback to the Entity override.
- `platform.rs`: InputHandler default forwards to ordinary replace;
  PlatformInputHandler wraps the new callback through AsyncWindowContext.
  `dispatch_input` labels simulated/replayed key text as key fallback.
- `window.rs`: `dispatch_keystroke` and pending-keystroke replay both call
  `dispatch_input`; their propagation and key encoding behavior is unchanged.
- Linux X11 `window.rs`: ordinary printable key fallback labels `from_key`;
  IME commit and empty marked-text clearing stay native.
- Linux Wayland `window.rs`: ordinary printable fallback labels `from_key`;
  `ImeInput::InsertText` and empty clearing stay native.
- Wayland `client.rs`: CommitString captures `was_composing` before resetting
  composition. Only uncomposed one-byte commits retain synthetic KeyDown;
  composing one-byte and longer commits go to InsertText. Done retains its
  existing marking/deletion path. Tests execute the production CommitString,
  PreeditString and Done arms with bounded protocol-window adapters.
- macOS `window.rs`: held printable fallback labels `from_key`. Every native
  key call enters an unarmed synchronous scope and exits before returning.
  Only app-first printable dispatch arms expected text after its callback;
  composition/nonprinting native-first dispatch stays unarmed. Cocoa insertText
  classifies only exact unchanged text without a replacement range in that
  scope as fallback. Marked text and transformed/ranged insertions invalidate
  every enclosing scope. Invalid scopes cannot rearm even after app delivery.
- Windows `events.rs`: originally left unchanged in
  `gpui-0.2.2-native-text.patch`; updated in
  `gpui-0.2.2-windows-native-text.patch` (see "Windows native text" below) to
  distinguish `WM_CHAR` key fallback from native IME/dead-key/`VK_PACKET`
  commits.
- `key_dispatch.rs`: test-only existing input handler remains default-compatible.

## Should-terminate hook

`patches/gpui-0.2.2-should-terminate.patch` applies to the tree the native-text
patch produces; its line numbers are that tree's. It lets the application
answer macOS before a quit it did not request ends it: Quit from the Dock or
the menu bar, or the session ending at logout, restart or shutdown (ADR 0032).
It edits published files only and adds none.

- `platform.rs`: `TerminateReply`, a one-shot allow/cancel answer. It is not
  `Send`, so it is answered on the main thread. Dropped unanswered, it allows
  termination, which is the behaviour without the hook. `Platform::on_should_terminate`
  defaults to doing nothing, so Linux and Windows are unchanged.
- `app.rs`: `App::on_should_terminate` reaches the app through its weak handle,
  as `Application::on_reopen` does.
- macOS `platform.rs`: the delegate implements `applicationShouldTerminate:`.
  It answers `NSTerminateNow` when no callback is registered or when the app
  asked to quit through `Platform::quit`, `NSTerminateCancel` while a reply is
  still unanswered, and otherwise calls the callback and answers
  `NSTerminateLater`. The reply reaches `replyToApplicationShouldTerminate:`
  from the main queue, as `quit` sends `terminate:`, so termination never runs
  inside a borrow of the app state and never precedes `NSTerminateLater`.
- test `test.rs`, `platform.rs` and `test_context.rs`:
  `TestAppContext::simulate_should_terminate` makes the delegate's decision
  and returns a `TestTerminateRequest` whose `answer()` is `Pending`, `Allowed`
  or `Cancelled`. `TestPlatform::quit` records that the app asked to quit.

The delegate method runs only on a macOS desktop. Hosted macOS CI compiles it;
the manual Dock-quit check recorded in the PR evidence executes it. Tests drive
the test platform, not AppKit.

## Test window scale factor

`patches/gpui-0.2.2-test-scale-factor.patch` applies to the tree the
should-terminate patch produces; its line numbers are that tree's. It changes
the test platform only, so no shipped code path changes.

- test `window.rs`: the test window keeps its scale factor in its state,
  starting at the 2.0 it always reported, and
  `TestWindow::simulate_scale_factor` sets it and calls the resize callback
  with the unchanged content size and the new scale. That is what the macOS
  window does when its backing properties change
  (`view_did_change_backing_properties`), and GPUI answers both with
  `Window::bounds_changed`, which reads the new scale and refreshes the window.
- `test_context.rs`: `TestAppContext::simulate_window_scale_factor` and
  `VisualTestContext::simulate_scale_factor`, beside the existing resize
  simulations.

Sprite uses it to test that Kitty placeholder tiles stay on their cells when a
window moves between displays of different scale.

## Test executor wake-up

`patches/gpui-0.2.2-test-block-wakeup.patch` applies to the tree the
test-scale-factor patch produces; its line numbers are that tree's. It changes
the `test-support` `BackgroundExecutor::block_internal` only. The shipped
`block_internal` (without `test-support`) parks on its own waker and is
unchanged.

The test executor ran every queued task, found none left, registered its
unparker with the `TestDispatcher` and parked. A task woken from another
thread between that empty tick and the registration was queued by
`TestDispatcher::dispatch`, whose `unpark_last` found no unparker yet, so
nothing woke the parked thread and the task never ran. After registering, the
executor now ticks once more and parks only if that tick found nothing: a wake
before the registration is in the queue by then, and one after it reaches the
registered unparker.

Sprite's pane cleanup reports from its own thread, so a test that releases a
cleanup and then calls `block_test` hit this window under CPU load:
`completed_removed_cleanup_is_pruned_before_shutdown` parked forever with no
other thread left alive. A one-millisecond sleep placed before the
registration made 38 of 50 runs hang; with this patch and the same sleep, 200
of 200 passed.

## Releasing pictures and pausing idle frames

`patches/gpui-0.2.2-release-and-idle.patch` applies to the tree the
test-block-wakeup patch produces; its line numbers are that tree's.

Test atlas tile count: the `test-support` `TestWindow` keeps its concrete
`TestAtlas` and reports how many tiles it holds, through
`VisualTestContext::atlas_tile_count`. Sprite uses it to test that a picture it
stops using leaves the texture atlas.

Metal atlas removal: `MetalAtlas::remove` took the key out of `tiles_by_key`
only when its whole texture emptied, and never returned the tile to the
texture's allocator. A removed image's space was therefore reused only once
every other image on that texture had gone, and removing the same image twice
lowered the texture's count twice. It now always takes the key out, returns
the tile to the `etagere` allocator, and frees the texture when it empties, as
before. Replacing a 512×512 Kitty image 60 times took `IOAccelerator
(graphics)` from 11.5 to 66.7 MB before Sprite released pictures; the
measurement after this patch is recorded in the pull request.

`NSScreenNumber`: both dictionary keys were `alloc`/`init` strings that were
never released, about 30 × 32 B per session under `leaks`. They are now
autoreleased through `ns_string`.

Idle frame pause: a visible macOS window ran its `CVDisplayLink` sixty times a
second whether or not anything changed, about 85% of an idle Sprite's 0.5% of
one core. After a second in which a frame callback found nothing to draw,
nothing to present and no next-frame callbacks, `Window` calls
`PlatformWindow::set_frame_delivery(false)`, and macOS stops the existing link.
Every redraw request already passes through `WindowInvalidator`
(`invalidate_view`, `set_dirty`) or `on_next_frame`, so those call the
platform's `frame_waker`, which restarts it. `DisplayLink` start and stop
suspend and resume a dispatch source and must alternate; the window records
the pause so each added stop is matched, including when the link is replaced
or dropped. Other platforms keep the default hooks, which do nothing.

## Listing font families

`patches/gpui-0.2.2-font-family-names.patch` applies to the tree the
release-and-idle patch produces; its line numbers are that tree's.

macOS `all_font_names` listed every installed face through
`core_text::font_collection::create_for_all_families().get_descriptors()`.
core-text 21.0.0 wraps the array `CTFontCollectionCreateMatchingFontDescriptors`
returns under the get rule, but CoreText's header declares that function under
`CF_IMPLICIT_BRIDGING_ENABLED` with a *Create* name, so the array is already
owned. The extra retain kept the array and every descriptor and `TBaseFont`
in it alive: about 0.7 MB per listing, and Sprite lists the fonts again on
every configuration reload. It now asks
`core_text::font_manager::copy_available_font_family_names()`, which core-text
wraps under the create rule and which returns the same family names without
building a descriptor per face. The `lenient_font_attributes` module served
only the old listing and is removed. font-kit's own `get_descriptors` calls
are unchanged; they run once per family GPUI loads, not per listing.
`crates/sprite-app/tests/font_listing.rs` lists the fonts through a headless
GPUI application 30 times and fails if the process grows by 8 MiB; before
this patch it grew by about 74 MB.

## Image formats

`patches/gpui-0.2.2-image-formats.patch` applies to the tree the
font-family-names patch produces; its line numbers are that tree's.

GPUI took `image` with default features, and Cargo unifies features across
the build, so Sprite's own `default-features = false` list was overridden:
every decoder (AVIF, BMP, DDS, EXR, Farbfeld, HDR, ICO, PNM, QOI, TGA, TIFF),
an AV1 encoder and rayon were compiled in, and the Markdown preview, which
detects a file's format from its contents, would decode any of them. GPUI's
dependency now has defaults off and the four formats Sprite enables: GIF,
JPEG, PNG and WebP. GPUI's code still names `ImageFormat::Bmp` and
`ImageFormat::Tiff`; those variants exist without their features, and
decoding them returns an unsupported-format error. Cargo.lock loses 38
packages. `native_markdown`'s
`markdown_shows_only_the_image_formats_sprite_decodes` fails if a TIFF or BMP
image is decoded again.

## Drawn primitives in tests

`patches/gpui-0.2.2-test-drawn-primitives.patch` applies to the tree the
image-formats patch produces; its line numbers are that tree's. Everything it
adds is compiled only with `test` or `test-support`, so no shipped code path
changes.

- `scene.rs`: `DrawnPrimitive` and `DrawnKind`, and `Scene::drawn_primitives`,
  which lists every primitive in the order `Scene::batches` hands them to the
  renderer. That is the order the renderer draws in, so a primitive is drawn
  over any earlier one it overlaps. Reading the batches rather than each
  primitive's `order` keeps the test from re-deriving how GPUI breaks ties
  between kinds.
- `test_context.rs`: `VisualTestContext::drawn_primitives`, the last rendered
  frame's primitives, beside `debug_bounds`.
- `platform.rs`: `ink_test_glyphs`, a thread-local switch that makes the no-op
  text system tests use give each glyph an em-sized box. Its glyphs have none,
  and `Window::paint_glyph` skips a glyph whose box is empty, so without it no
  test frame holds a glyph at all. It is off unless a test turns it on, and
  thread-local because each GPUI test runs on its own thread, so tests that
  count atlas tiles see no glyph tiles.

Sprite uses it to test that a bar, underline or outline cursor is drawn after
the glyph it marks
(`grid_paint::tests::a_cursor_drawn_as_a_shape_is_drawn_over_the_glyph_it_marks`).

## Linux picture release and idle frames

`patches/gpui-0.2.2-linux-release-and-idle.patch` follows the drawn-primitives
patch. It preserves the existing public pause/wake interface.

- Blade `remove` retains the removed tile and deallocates its etagere allocation
  when the texture still has live keys. Removing the key first makes repeats
  harmless; the last key still destroys the texture and returns its slot.
  `scripts.test_gpui_patch` compiles the exact production removal method against
  etagere 0.2.15, pinned to Cargo.lock, with a GPU-destruction counter. It replaces
  a 512×512 allocation 60 times beside a surviving allocation, for both kinds,
  then checks repeated removal and one final destruction. This test exercises
  allocation reuse, not a graphics driver.
- Wayland stops rearming `wl_surface.frame` after GPUI pauses delivery. A pending
  callback drains without invoking GPUI, while releasing resize throttling. The
  weak frame waker schedules a resume on the foreground executor, requests a
  callback if none is pending and commits it. An outstanding callback can carry
  the wake without another callback request. The portable source trace covers
  pause, drained callbacks, repeated wake and wake with a pending callback;
  an unconditional-rearm negative control fails the same trace.
- X11 includes delivery state in its existing refresh-loop gate. Pausing removes
  the calloop timer; the weak client waker schedules its restart at the existing
  refresh rate. Map, visibility and expose events also resume delivery, so native
  presentation requests cannot be stranded by an idle pause. `Stopped` now names
  either invisibility or idle, and window destruction keeps its existing timer
  cleanup.

The native Linux before/after measurements and their limits are recorded in
`docs/performance/linux-resource-release/`. X11 was exercised through Xwayland
on Hyprland, rather than a separate native Xorg session.

## Nested layer order

`patches/gpui-0.2.2-nested-layer-order.patch` follows the Linux release-and-idle
patch.

- `scene.rs`: `Scene::push_layer` gives a layer lying wholly inside the open
  layer that layer's draw order instead of inserting it into the draw-order
  tree. The open layer is already in the tree with bounds covering the nested
  one, so anything later that overlaps either is still ordered after both.
  Without this, every `ShapedLine::paint` call opens a layer of its own
  (`text_system/line.rs`), and a terminal grid paints one line per glyph: the
  grid's own layer saved the backgrounds the search but not the glyphs, and a
  busy pane spent most of its main-thread time in `BoundsTree`. A layer that
  reaches outside the open one is inserted as before. `replay` goes through
  `push_layer`, so a cached view's frame is ordered the same way.
- What changes for drawing: primitives inside the nested layer share the outer
  layer's order, and the renderer draws one order by kind (quads, then
  underlines, then glyphs). Sprite opens a layer only in `GridPaint`, which
  draws terminal grids and grid Surfaces. The layer itself paints quads and
  paths (grounds, blocks, box drawing), and the lines nested in it hold glyphs
  only, so its drawing is unchanged; the cursor and decorations are painted
  after the layer, as before.
- `bounds_tree.rs` and `test_context.rs`, compiled only with `test` or
  `test-support`: `BoundsTree::len` and `VisualTestContext::ordered_regions`,
  how many regions the last frame put in the tree.

Sprite uses it to test that a grid's ordering work does not grow with the
glyphs it draws
(`grid_paint::tests::a_frame_orders_a_grid_once_however_many_glyphs_it_draws`).

## Clip in drawn primitives

`patches/gpui-0.2.2-test-drawn-clip.patch` follows the nested-layer-order patch.
It records the change #179 made to `scene.rs` without a patch, which left the
exact-source check failing on `master`. Compiled only with `test` or
`test-support`: `DrawnPrimitive::clip`, the content mask each listed primitive
is clipped to, in device pixels.

Sprite uses it to test that ink is clipped to its own row as drawn
(`grid_paint::tests::ink_is_clipped_to_its_own_row_as_drawn`).

## Recorded paint

`patches/gpui-0.2.2-recorded-paint.patch` follows the drawn-clip patch.

- `window.rs`: `Window::record_paint` calls a closure and returns, with its
  result, a `PaintRecording` of the scene operations it painted (primitives and
  layer boundaries). `Window::replay_paint` paints a recording in the current
  frame and returns `true`; a recording made in another window, whose atlas
  its sprites refer to, or under a different element opacity, which is in
  every recorded colour, paints nothing and returns `false`. In debug builds
  `record_paint` asserts the closure registered no mouse listener, input
  handler, cursor style or tab stop, since only scene operations are kept.
- `scene.rs`: `PaintOperation` is `Clone`, and `Scene::replay`'s loop is
  `Scene::replay_operations`, which both `replay` and `replay_paint` use.
- Why not `reuse_paint`: that replays a range of the *previous* frame's scene,
  so it is only right if the element was painted in that frame. A pane is a
  cached view, and a frame drawn for another pane replays it from the view
  cache, after which a range recorded earlier points at other primitives. A
  recording is owned, so it stays right whichever frames come between.
- What a replay draws: primitives keep the positions, content masks, colours
  and opacity they were recorded with; their draw order is decided afresh by
  `insert_primitive` and `push_layer`, exactly as for primitives painted now.
  Glyph and path atlas tiles are never evicted (only `drop_image` removes a
  tile, and only an image's), so a recorded sprite's tile stays valid.

Sprite uses it to replay unchanged grid rows (#159)
(`grid_paint::tests::a_small_update_paints_only_its_rows_and_draws_what_a_full_paint_draws`,
`grid_paint::tests::a_recording_replays_only_in_its_own_window_and_opacity`).

## Windows native text

`patches/gpui-0.2.2-windows-native-text.patch` follows the recorded-paint
patch.

- `platform/windows/window.rs` and `platform/windows/events.rs`: GPUI's Windows
  event loop calls `TranslateMessage` from `WM_KEYDOWN` when `!is_composing`
  and `!handled` (which Sprite's `TerminalView` triggers because it handles
  `KeyDownEvent` without calling `stop_propagation`), posting a `WM_CHAR` with
  the same `lParam`. Unhandled `WM_KEYDOWN` events carrying `key_char.is_some()`
  or `key == "space"` (`VK_SPACE` sets `key_char` to `None` in
  `parse_immutable`) push `lparam.0` onto a bounded `VecDeque<isize>`
  (`pending_key_char_lparams`, capped at 64 entries) before `translate_message`.
- `handle_char_msg` leaves `pending_key_char_lparams` untouched while
  `parse_char_message` is waiting on a low surrogate (`None`), and once a
  character completes, drains up to a matching `lparam.0` to route key fallback
  to `replace_text_in_range_from_key`, while unmatched `WM_CHAR`s (such as
  external commits or `VK_PACKET` emoji/voice input) stay native
  `replace_text_in_range`.
- `is_composing`, `VK_PACKET`, `WM_DEADCHAR`, and `WM_IME_COMPOSITION` clear
  `pending_key_char_lparams` so dead-key sequences, IME compositions, and
  `SendInput` Unicode packets are never misclassified as `from_key`.
- `WM_CLOSE` (`handle_close_msg` -> `should_close`, reached from both title-bar
  close and `Alt+F4`) and `WM_DPICHANGED` (`handle_dpi_changed_msg` ->
  `SetWindowPos` / `handle_size_change`) already route cleanly without edits.

## Windows picture release and idle frames

`patches/gpui-0.2.2-windows-release-and-idle.patch` follows the
windows-native-text patch.

- DirectX `DirectXAtlas::remove` (`platform/windows/directx_atlas.rs`): retains
  the removed `AtlasTile` from `tiles_by_key`, removes the redundant second
  `tiles_by_key.remove` in the unreferenced branch, and calls
  `texture.allocator.deallocate(tile.tile_id.into())` before restoring the
  still-referenced texture slot so removed image regions are immediately
  reusable by `etagere`.
- Idle `VSyncProvider` pause (`platform/windows/{platform.rs, window.rs}`):
  `WindowsPlatform` owns an `Arc<VSyncHub>` (`Mutex<VSyncWindows>` + `Condvar`
  tracking `(SafeHwnd, active)` pairs and `shutdown`). `open_window` registers
  `(hwnd, true)` and wakes the condvar; `close_one_window` unregisters it;
  `WindowsPlatform::drop` sets `shutdown = true` and calls `notify_all()`.
- `WindowsWindow` implements `PlatformWindow::set_frame_delivery` and
  `PlatformWindow::frame_waker` using only `Weak<VSyncHub>` and `SafeHwnd`
  (never borrowing `WindowsWindowInner`'s `RefCell`, avoiding re-entrant
  borrow panics). `begin_vsync_thread` parks on `Condvar::wait_while` when
  `!shutdown` and no window has `active == true`, and calls `RedrawWindow` only
  for active windows.

## Windows space key text

`patches/gpui-0.2.2-windows-space-key-char.patch` follows the
windows-release-and-idle patch.

- `parse_normal_key` (`platform/windows/events.rs`): `VK_SPACE` is named by
  `parse_immutable`, which skips `generate_key_char`, so a plain space press
  arrived as `key == "space"` with `key_char == None`. The `WM_CHAR` that
  follows is the key's own fallback and is routed to
  `replace_text_in_range_from_key`, which Sprite deliberately ignores, so the
  space was never typed. Space now carries `key_char == " "` unless `control`
  or `platform` is held, matching macOS and Linux; `ctrl-space` and
  `ctrl-shift-space` keep `key_char == None` so they still encode as chords.

## Execution limits

Linux headless Sprite tests, actual raw PTYs and Surface sockets execute here.
The portable Cocoa scope test runs Rust policy code, not AppKit. Wayland trace
adapters execute exact match-arm source, not a live compositor or IBus daemon.
Windows native-text origin tracking, `DirectXAtlas::remove`, and `VSyncHub`
pause/wake/shutdown tests execute exact production source extracted into
portable Rust harnesses rather than a live Win32 message loop, DirectX device,
or `DwmFlush` compositor.
Cocoa, live Linux IME, and interactive Windows 11 GUI/IME/HiDPI smoke testing
remain native qualification gates.
Existing macOS hosted CI compiles and runs tests on a real macOS runner when
executed; it has not been executed in this local Linux session.

Whitespace checking keeps first-party code checks intact. Two exact artifact
paths disable Git whitespace diagnostics: the unchanged published Metal shader
contains space-before-tab indentation, and the recorded unified patch contains
blank context lines with the required leading space. The initial staged
`git diff --cached --check` reported those preserved bytes. They were retained,
with narrow `.gitattributes` exceptions, rather than altering upstream content.
