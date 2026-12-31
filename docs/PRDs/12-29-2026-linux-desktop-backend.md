# Run Sprite on Linux with `sprite-ui`

Status: design approved by the owner on 2026-12-29; written PRD awaiting review.

Issue: https://github.com/HundredBillion/Sprite/issues/192

Base: `5bf0094` (`master`, v0.10.1).

## Outcome

Sprite opens a window on Linux again. Since v0.10.0, `sprite-ui` replaces GPUI
and only macOS has a desktop backend. On Linux, `Application::new()` uses
`HeadlessPlatform`, which opens no window, so Linux users must stay on v0.9.1.

This work adds a native Wayland backend. It is done when the owner can replace
v0.9.1 with it on their Omarchy laptop and lose nothing they use today.

## Scope

In scope: fonts, GPU rendering, keyboard input, Wayland windows, clipboard,
links, cursors, file drop and input methods, inside `crates/sprite-ui`.

Out of scope:

- **X11.** The owner decides on it after Wayland works. Phase 1 currently
  requires native X11, so until that decision #192 stays open and the
  requirement stands. Running through XWayland is not X11 support.
- **Windows (#193).** The renderer should not prevent later reuse there, but
  nothing is built or tested for Windows here.
- **macOS changes.** AppKit, Metal and CoreText stay as they are.
- **Primary selection (middle-click paste).** v0.9.1 does not have it, so
  leaving it out loses nothing. It can be its own issue.
- **A title bar drawn by Sprite.** GNOME users would need it, and it should be
  settled before Sprite is promoted to Linux users in general.
- Accessibility, and other new user-facing features.

## Decisions

| Topic | Decision | Reason |
| --- | --- | --- |
| Display system | Wayland first | It is what the owner runs, and GNOME and KDE are moving to it |
| Windowing | Adapt v0.9.1's GPUI Wayland code | It already runs Sprite daily; `winit` lacks Wayland file drop in stable 0.30 |
| GPU | `wgpu` on Vulkan | It validates usage and avoids most unsafe Vulkan code, and it met every step 0 limit |
| Fonts | Adapt v0.9.1's `cosmic-text` code | Closest to today's text for the least work |

Two of these differ from the wording of #192. It names FreeType, and this uses
`cosmic-text`, which rasterizes with `swash`. It names native Vulkan or WGSL
through `naga`, and this reaches both through `wgpu`. The required results do
not change.

Source for adapted code is the `v0.9.1` tag, under `vendor/gpui/src/platform/`:
`linux/wayland/` (about 3,900 lines), `linux/text_system.rs` (581 lines) and
`blade/shaders.wgsl` (1,296 lines). It includes Sprite's own Linux changes:
`8688f06` (pause idle frames) and `d271b54` (tell text commits from key
fallback). Only the needed parts move. GPUI itself does not return.

### Licensing

The adapted code is Apache-2.0 only; Sprite is `MIT OR Apache-2.0` (ADR 0007).
Files containing adapted code keep Apache-2.0, name Zed Industries and say they
were changed. The `sprite-ui` package license and `THIRD-PARTY-NOTICES.md` must
state this. New dependencies must have permissive licenses, use exact version
pins and be recorded in `DEPENDENCIES.md`, as that file requires.

## Design

Everything sits behind the existing interfaces, so `sprite-app` should need
little change. Two interfaces must grow, because neither can express something
Linux needs:

- **Application name.** `WindowOptions::app_id` exists and `sprite-app` sets it
  to `sprite`, but `App::open_window` drops it: `WindowParams` has no such
  field. Without it, compositor rules that match the class `sprite` stop
  working. `WindowParams` gains `app_id`; macOS ignores it.
- **Lost GPU.** `GpuBackend` has no way to report that the device was lost, or
  that atlas tiles and textures it held are gone. It gains one. `Window`
  responds by uploading its cached glyphs again to the same atlas positions,
  because terminal grids remember those, and by clearing its image cache and
  drawing again. Metal never reports a loss.

| Unit | Location in `sprite-ui/src` | Implements | Depends on |
| --- | --- | --- | --- |
| Fonts | `platform/linux/text.rs` | `TextBackend` | `cosmic-text`, Fontconfig lookup |
| Renderer | `gpu/wgpu/` | `GpuBackend` | `wgpu` |
| Keyboard | `platform/linux/keyboard.rs` | mapping to `RawKeyInput` | `xkbcommon` |
| Window | `platform/linux/wayland/` | `Platform`, `PlatformWindow`, `PlatformDisplay` | the three above, Wayland crates |

Fonts, renderer and keyboard do not depend on each other. Linux keeps
`HeadlessPlatform` until the window step, so earlier steps can merge safely.
Tests keep a headless platform after that.

### Step 0: check `wgpu`

A throwaway program outside the workspace draws a full terminal grid in a
Wayland window and pauses when nothing changes. It is not merged; its results
are recorded under `docs/performance/`. It and v0.9.1 run the same workload on
the owner's laptop, on the Intel GPU, at the same window size and scale.

| Measure | Limit compared with v0.9.1 |
| --- | --- |
| Idle CPU, steady cursor | No higher, and no periodic frame callbacks |
| Resident memory | At most 20% more |
| GPU memory (`drm-total-system0`) | No higher |
| Time to draw a busy screen | At most 10% slower |
| Stripped release binary size | At most 10 MB larger |

A prototype contains less than Sprite does. So memory and size are compared as
the cost `wgpu` adds over an equivalent `blade` program, applied to v0.9.1's
figures. The method in `docs/performance/linux-resource-release/` supplies the
idle, memory and GPU counters. Its fixed Wayland build recorded 0 CPU ticks and
0 callbacks in 15 seconds.

If a limit is missed, the owner sees the numbers before the plan moves to
`blade`. The limits are checked again on the complete application after step 5,
including in a full-screen window.

Result, 2026-12-29: `wgpu` met every limit in both runs. The test windows covered
about a quarter of the screen. See
[the measurements](../performance/linux-gpu-check/README.md).

### Step 1: fonts

- Adapt the v0.9.1 text system to `TextBackend` and a current `cosmic-text`.
- Return glyph bounds, bearings and advances in the convention
  `CoreTextBackend` uses. Replace v0.9.1's approximate typographic bounds.
- Emit emoji as premultiplied RGBA. `swash` returns straight alpha, and v0.9.1's
  swap to BGRA is not carried over.
- Support `add_fonts`, so `reference_fonts::install` works.
- Font discovery must not make startup slower than v0.9.1.

Font choice on Linux, first match wins:

1. The configured `font.family`, if installed.
2. The family `fc-match` returns for `monospace`, if its `i` and `W` are equally
   wide. JetBrainsMono Nerd Font does not mark itself monospaced, so its own flag
   cannot be used. `fontdb` reads Fontconfig's files but gives a different answer
   (FreeMono instead of JetBrainsMono Nerd Font on the owner's laptop).
3. The existing `MONOSPACE_PREFERENCES` list.
4. Bundled Adwaita Sans, with a visible warning. It is proportional, so columns
   will look uneven; this keeps Sprite usable on a system with no monospaced
   font.

A configured family that is missing still produces today's notice.

### Step 2: renderer

- Implement all of `GpuBackend`: quads, shadows, glyphs, sprites, paths,
  underlines and the retained grid, including its overflow glyphs, decorations
  and texture placements.
- Upload only changed grid rows, as Metal does since #191.
- Write shaders in WGSL. v0.9.1's shaders help with quads, shadows and
  underlines; the grid shaders are new and follow `grid.metal`.
- Blend premultiplied linear color into an sRGB target.
- Keep the shared atlas limits: 64 MiB mono and 64 MiB color.
- Report `completed_frame` from real GPU completion.
- Render to a window or to an offscreen image through the same code.
- On the owner's laptop, prefer the integrated GPU by default.

### Step 3: keyboard

- Turn `xkbcommon` key symbols into `RawKeyInput::named_key` and feed
  `normalize_keystroke`.
- `Mod4` (Super) becomes `platform`. Named keys are lowercase. `Ctrl+Shift`
  with punctuation matches regardless of case.
- Support key repeat, Caps Lock, layout changes, and dead and Compose keys.

### Step 4: window

- Open, resize, maximize, fullscreen, activate and close windows. Closing asks
  `on_should_close` first.
- Set the Wayland application name from `app_id`.
- Request server decorations. Where the compositor does not offer them, as on
  GNOME, Sprite draws no title bar or resize edges, matching v0.9.1. Compositor
  shortcuts still move, resize and close the window.
- Support fractional scaling and moving between displays with different scales.
- Draw only when something changed. Pause frame callbacks when idle and wake on
  input, terminal output or resize.
- Send ordinary keys to `terminal_view`, then as text if nothing used them, so
  typing works at the end of this step. `KeyTextScope` is not needed: it tells
  macOS's one text callback which text came from a key, and `Keyboard` already
  reports keys and composed text separately.

At the end of this step Sprite opens and can be typed in.

### Step 5: desktop features

- Clipboard, including images and file lists where Sprite already accepts them.
- File drop through `ExternalPaths`, `open_url` through `xdg-open`, and cursor
  styles.
- `text-input-v3`: committed text reaches `replace_text_in_range` once; ordinary
  keys reach `replace_text_in_range_from_key`. Nothing is typed twice. The
  candidate window appears at the cursor.

At the end of this step Sprite can replace v0.9.1 on the owner's laptop.

## When something goes wrong

- **No Wayland display:** Sprite prints a clear reason and exits with an error.
  If X11 is available, it says X11 is not supported yet.
- **No usable GPU:** Sprite prints the reason and exits with an error.
- **GPU device or surface lost:** Sprite rebuilds the device, surface and atlas,
  uploads live textures again and redraws. Terminal Sessions keep running.
- **Wayland connection lost:** Sprite ends its Terminal Sessions through the
  existing bounded cleanup, then exits. The window cannot be recovered.
- **A glyph cannot be drawn:** that glyph is skipped or shown as missing. It
  does not stop the frame.

## Tests

In CI on Arch Linux, with Mesa's software Vulkan driver (`vulkan-swrast`) added
to the image:

- **Fonts:** bounds, bearings, advances and pixels for letters, a Nerd Font
  style icon and color emoji, using fonts the test controls.
- **Renderer:** offscreen readback for each primitive, the sRGB round trip, and
  a retained grid before and after one row changes. The test required by #192
  draws `ShapedLine::paint` and `RenderImage::from_rgba` through `Window`.
- **Keyboard:** `xkbcommon` to `normalize_keystroke` to `workspace_action` and
  `gpui_key_event`, as #192 requires.
- **GPU loss:** a simulated loss redraws the same pixels from fresh caches.
- **Window:** the application name reaches the window, and idle pause and
  resume work, continuing v0.9.1's
  `tests/wayland_frame_delivery.rs`.
- **Input methods:** one commit produces one insertion.
- `cargo test --workspace` and
  `cargo clippy --workspace --all-targets -- -D warnings` pass. macOS stays
  green.

A missing GPU fails the renderer tests; it does not skip them.

By hand on the owner's laptop: typing, `fcitx5`, clipboard, file drop, links, Kitty graphics, SVG and Markdown images, sleep and wake, and
scales of 1, 1.25, 1.5 and 2. Text is compared side by side with v0.9.1.

## Delivery

Each step has its own TSP, branch and pull request. The laptop stays on v0.9.1
until step 5 passes; new builds run beside it.

No Linux package of v0.10 or later is offered until step 5 passes. The README,
technical reference and packaging guide send Linux users to v0.9.1 until then.
`packaging/PKGBUILD` still follows each release and does not refuse to build.
Step 5 removes those notes, and keeps one mention of the current package file
name in the README because `scripts/prepare_release.py` requires it.

## Risks

- **Owning Wayland code.** Compositor bugs become Sprite's to fix. Keeping the
  adapted code close to its source makes later upstream fixes easier to apply.
- **`wgpu` overhead.** Step 0 found about 14 MiB more memory, near the limit, and
  did not test a full-screen window. Step 5 checks both on the real application.
- **`cosmic-text` changes.** v0.9.1 used 0.14.2 and 0.19.0 is current. The side
  by side comparison covers this.
- **Tested on one desktop.** Hyprland is the only compositor on the laptop.
  GNOME and KDE behave differently, especially for decorations, so support
  there is not claimed until someone tests it.
