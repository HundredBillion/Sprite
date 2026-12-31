# Phase 1 Dependency Ledger

Every direct Rust dependency must earn its place by replacing a correctness-hard
subsystem or providing clear cross-platform leverage. The manifest change and
ledger entry land together.

Each entry records:

- the capability Sprite receives;
- why the Rust standard library and existing dependencies are insufficient;
- enabled features and disabled defaults;
- license and source;
- pin and update policy.

CI prints duplicate versions and the resolved feature tree with locked, offline
`cargo tree` commands on Linux. It also runs formatting, Clippy, tests, builds,
and source-level forbidden-state checks. It does not currently run an unused
dependency, vulnerability, or license audit, or enforce a feature-tree baseline.
There is no arbitrary numerical cap: review asks how much maintained complexity
the dependency removes from Sprite.

## Current direct dependencies

Eighteen direct external runtime crates: seventeen exact version requirements and
`resvg` with a compatible `0.45.1` requirement. All resolved versions are locked
in `Cargo.lock`. Test-only dependencies `flate2 =1.1.9` (`sprite-term`),
`proptest =1.10.0` (`sprite-app`) and `wayland-server =0.31.14` (`sprite-ui`, Linux
only) are separate from the runtime count.

### `toml` `=0.8.23`

**Capability.** Reading the user's configuration file and escaping printed
configuration strings and named tables.

**Not provided.** The PRD requires "a maintained Rust TOML parser rather than
creating a custom configuration language", and says comments and ordinary TOML
editing are part of the user-facing contract — which rules out reading the one
key Sprite needs today with a hand-rolled line parser that would then have to
grow into a second configuration language.

**Why not std.** The standard library has no TOML.

**Adds nothing to the supply chain.** Already in `Cargo.lock` as a transitive
dependency; declaring it directly changed the lock file by exactly one line, an
edge from `sprite-app`.

**Features.** Defaults off; `parse` and `display`. Serde derives the raw section
shapes. A tolerant field wrapper deserializes each field independently, so bad
fields or sections cannot discard valid siblings. Unknown fields are ignored
with diagnostics. `display` supplies TOML string and table serialization,
including key escaping; section order and unset-value comments stay explicit.
The serialization feature enables existing `toml_edit`/`toml_write` packages,
without adding a package or changing a resolved version.

**Scope today.** Fonts, colors, highlights, cursor, grid padding, shell launch,
scrollback and graphics budgets, read at window startup and
on explicit `sprite config reload`. Whole-file reload errors preserve active
settings; field-level complaints retain defaults or clamp values while the
rest apply. No schema version, configurable keybinding table, or filesystem
watcher is implemented.

**License and source.** MIT OR Apache-2.0, crates.io.

**Pin and updates.** Exact pin, updated deliberately.

### `serde` `=1.0.229`

**Capability.** Typed raw configuration sections with independent field recovery.
The raw model is distinct from validated drawable settings; deriving the file
schema does not expose internal settings through observation JSON.

**Why not std.** The standard library has no typed TOML deserialization protocol.
Serde is the protocol supported by the existing TOML parser, replacing a large
manual Value walker while preserving per-field defaults and diagnostics.

**Features.** Defaults (`std`) plus `derive`. Serde, serde_core and serde_derive
already resolve to 1.0.229 in the lockfile and are compiled transitively.
The direct declaration adds only Sprite's dependency edge.

**License and source.** MIT OR Apache-2.0; crates.io,
<https://docs.rs/serde/1.0.229/serde/trait.Deserialize.html>.

**Pin and updates.** Exact pin, changed deliberately with config recovery and
round-trip tests.

### `proptest` `=1.10.0` (test only)

**Capability.** Generated whole-settings round trips, numeric invariants through
font adjustments, and malformed-field/section recovery, with automatic shrinking
and persisted replay seeds.

**Why not std.** Handwritten pseudo-random loops do not supply shrinking or replay.
The generated domain includes Unicode, control characters, quotes, backslashes,
empty names/arguments, duplicate map keys and nonfinite numeric representations.

**Features.** Defaults off; `std` only. Forking, process timeouts, bit-set support
and attribute macros stay disabled. Tests use 128 cases, a fixed default seed
(overridable with `PROPTEST_RNG_SEED`), and at most 4096 shrink iterations.
Bounded collections cap per-case work. Persisted failures run before new cases.

**Supply-chain change.** Adds proptest 1.10.0, rand_xorshift 0.4.0 and unarray
0.1.4. The remaining dependencies reuse locked versions, including rand 0.9.5.
Its Rust 1.84 minimum is below Sprite's pinned Rust 1.98.1.

**License and source.** MIT OR Apache-2.0; crates.io,
<https://docs.rs/proptest/1.10.0/proptest/test_runner/struct.Config.html>.

**Pin and updates.** Exact pin, test-only in sprite-app. Updates must retain
shrinking/replay behavior and the generated contract partitions.

### `image` `=0.25.10`

**Capability.** The pixel buffer type GPUI takes a texture from.

**Not provided.** `RenderImage::new` accepts `image::Frame`, so handing GPUI a
decoded picture means constructing one. GPUI does not re-export the crate, and
the type must be the identical version or it is a different type.

**Why not std.** The standard library has no image buffers.

**Adds nothing to the supply chain.** Already in `Cargo.lock` as a dependency of
GPUI, and there is exactly one version of it there; declaring it directly
changed the lock by one line.

**Features.** Defaults off; `gif`, `jpeg`, `png` and `webp` only, for the
Markdown preview's local images. GPUI's own dependency on this crate is
patched to the same four, because Cargo unifies features and GPUI's defaults
otherwise compiled in every other decoder (EXR, TIFF, BMP and more) and an AV1
encoder. Kitty images a child prints are decoded through `png`, not here.
`native_markdown`'s format test fails if a TIFF or BMP file is decoded again.

**License and source.** MIT OR Apache-2.0, crates.io.

**Pin and updates.** Exact pin, and it must stay equal to whatever version GPUI
resolves to; a mismatch is a type error rather than a runtime surprise.

### `resvg` `0.45.1` (compatible requirement)

**Capability.** Rasterizing SVG Surface elements, including text, into image
buffers that Sprite hands to GPUI. Its re-exported font database also supports
the reference-font inspection tools.

**Why not std.** The standard library has no SVG parser, rasterizer, font
discovery, or text shaping. GPUI's image buffer interface does not render the
SVG descriptions supplied through the Surface Channel.

**Features.** Defaults off; `text`, `system-fonts`, and `memmap-fonts` are enabled
for shaping and loading fonts. `raster-images` stays off, so the optional GIF,
WebP, and JPEG decoders are not enabled by Sprite's declaration. Sprite loads
system fonts and bundled Adwaita Sans fonts for SVG text.

**License and source.** Apache-2.0 OR MIT.
<https://github.com/linebender/resvg>.

**Pin and updates.** The manifest uses `version = "0.45.1"`, which permits
compatible `0.45.x` releases; `Cargo.lock` currently resolves `0.45.1`.
This is the exception to the exact-pin policy. Version or feature changes need
SVG rendering and font validation; locked CI does not automatically update it.

### `cosmic-text` `=0.19.0` (Linux only)

**Capability.** Font discovery, text shaping with fallback fonts, and glyph
rasterization for `sprite-ui` on Linux.

**Not provided.** `resvg` draws text inside SVG images only. macOS uses CoreText.

**Why not std.** The standard library has no font support.

**Features.** Defaults off; `std`, `swash` (rasterization) and `fontconfig`
(font folders from the user's Fontconfig settings) are enabled. Its `fontconfig`
feature does not choose `monospace` as Fontconfig does, so Sprite runs `fc-match`
for that.

**License and source.** MIT OR Apache-2.0.
<https://github.com/pop-os/cosmic-text>.

**Pin and updates.** Exact pin. Updates can move or reshape glyphs, so they need
the `platform::linux::text` tests and a look at real text on Linux.

### `unicode-script` `=0.5.8` (Linux only)

**Capability.** The `Script` type in `cosmic-text`'s `Fallback` trait, which
Sprite implements to try color emoji before fonts with black and white ones.

**Why not std.** `cosmic-text` does not re-export the type.

**License and source.** MIT OR Apache-2.0.
<https://github.com/unicode-rs/unicode-script>.

**Pin and updates.** Exact pin, equal to the version `cosmic-text` resolves.

### `wgpu` `=31.0.1` (Linux only)

**Capability.** Drawing on Linux: `sprite-ui`'s renderer reaches Vulkan through
it. macOS uses Metal directly.

**Why not std.** The standard library has no GPU access. Calling Vulkan directly
would leave Sprite to own its memory, synchronization and validation code.

**Features.** Defaults off; `std`, `vulkan` and `wgsl` (the shader language) are
enabled. OpenGL, which it could fall back to, is off.

**License and source.** MIT OR Apache-2.0.
<https://github.com/gfx-rs/wgpu>.

**Pin and updates.** Exact pin. Major versions change the API often. Updates need
the `gpu::wgpu` tests on a real GPU and on Mesa's software driver.

### `xkbcommon` `=0.9.0` (Linux only)

**Capability.** Reading the keyboard layout a Wayland compositor sends, and the
user's dead key and Compose sequences.

**Why not std.** The standard library has no keyboard support. Layouts and
Compose files have formats of their own, and every Wayland compositor and
toolkit reads them with this C library.

**Features.** Defaults off. `wayland` would only map the layout's file into
memory, and Sprite reads it instead. `x11` waits for the X11 decision.

**License and source.** MIT. <https://github.com/rust-x-bindings/xkbcommon-rs>.
It links the system's `libxkbcommon`, which the Arch package already requires.

**Pin and updates.** Exact pin. Updates need the `platform::linux::keyboard`
tests.

### `wayland-client` `=0.31.15` and `wayland-protocols` `=0.32.13` (Linux only)

**Capability.** Talking to the Wayland compositor: windows, displays, the
keyboard and the pointer. `wayland-protocols` adds the parts that are not in the
core protocol, such as title bars and fractional scales.

**Why not std.** The standard library has no windowing. Wayland is a binary
protocol whose code is generated from published descriptions.

**Features.** `system` in `wayland-client` uses the system's `libwayland-client`,
because the Vulkan driver needs its handles to show a window. `client`, `staging`
and `unstable` in `wayland-protocols` include the protocols Sprite uses.

**License and source.** MIT. <https://github.com/Smithay/wayland-rs>. The Arch
package already requires `libwayland-client`.

**Pin and updates.** Exact pins. Update both together, with `wayland-server`,
which the tests use as a small compositor. Updates need the
`platform::linux::wayland` tests and a run in a real session.

### `rustix` `=1.1.6` (Linux only)

**Capability.** Waiting for the compositor, a key repeat and other threads at
once, with `poll` and `eventfd`.

**Why not std.** The standard library cannot wait for more than one file.
`libc` can, but only through `unsafe` calls. An event loop library such as
`calloop` would add a second scheduler beside Sprite's own.

**Features.** Defaults off; `std` and `event`.

**License and source.** Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT.
<https://github.com/bytecodealliance/rustix>.

**Pin and updates.** Exact pin. 1.1.7 needs a newer `libc` than `sprite-app`
pins, so update them together.

### `png` `=0.18.1`

**Capability.** Decoding PNG images transmitted through the Kitty graphics
protocol.

**Not provided in the form Sprite needs.** `libghostty-vt` accepts a decoder
through `set_png_decoder`, and its own, behind the `png` feature, has no
per-pane limit — see its entry. Sprite therefore implements `DecodePng` itself,
and needs a PNG decoder to do it. Writing one is out of the question: PNG is a container format with
filtering, interlacing, palettes, and multiple bit depths, decoded from bytes an
arbitrary program printed.

**Why not std.** The standard library has no image decoding.

**Adds nothing to the supply chain.** Already in `Cargo.lock`; declaring it
directly changed the lock by exactly one line, an edge from `sprite-term`.

**Features.** Defaults off. No `benchmarks`, no unstable APIs.

**How it is bounded.** Sprite's decoder checks the declared output size against
the pane's storage limit **before** allocating, because the size a PNG declares
is attacker-controlled and a decoder that allocates first can be asked for a
gigabyte. Every failure returns `None`; nothing panics, because this runs on the
thread that owns the terminal and a panic there would end the pane.

**License and source.** MIT OR Apache-2.0, crates.io.

**Pin and updates.** Exact pin. Updated deliberately, with the malformed-input
tests re-run.

### `serde_json` `=1.0.151`

**Capability.** Encoding the pane read response: the versioned terminal JSON
that `sprite panes read` returns.

**Not provided.** Correct JSON encoding is mostly correct *escaping*, and the
data being encoded is arbitrary terminal output chosen by arbitrary programs —
quotes, backslashes, control bytes, lone surrogates, right-to-left overrides.
Hand-rolled escaping is a well-known source of injection bugs, and this is the
one place where untrusted content crosses a machine-readable boundary. A test
feeds hostile text through the encoder and asserts it round-trips as data
without inventing a field.

**Why not std.** The standard library has no JSON.

**Adds nothing to the supply chain.** `serde_json` and `serde` were already in
`Cargo.lock` and already compiled into the binary as transitive dependencies of
`gpui`. Declaring it directly changed the lock file by exactly one line — an
edge from `sprite-app` — with no new crates and no version changes.

**Features.** Defaults (`std`) plus explicitly enabled `preserve_order`, because
Surface Channel events promise the `"type"` field first and retain construction
order. No `arbitrary_precision` or `unbounded_depth`.

**Derive is deliberately not used.** The schema is built by writing every field
out by hand rather than deriving `Serialize` on Sprite's own types. A derive
serialises whatever a type happens to hold, so a field added to a snapshot for
the renderer's benefit would silently appear on the wire. The PRD's exclusion
list is enforced by construction instead: those things cannot leak because no
line writes them. Configuration parsing separately enables `serde` derive; snapshot encoding
continues to build its explicitly selected JSON fields by hand.

**License and source.** MIT OR Apache-2.0, crates.io.

**Pin and updates.** Exact pin. Updated deliberately, with the encoder's
escaping behaviour re-checked against the hostile-content test.

### `gpui` `=0.2.2`

**Capability.** The cross-platform application shell: window and event loop,
GPU-accelerated rendering, and input.

**Not provided.** GPUI 0.2.2 has no accessibility surface at all — no AccessKit,
no AT-SPI, no NSAccessibility, no public API. An earlier version of this entry
claimed it supplied "the accessibility tree Sprite exposes in later
checkpoints"; that was copied from the PRD and never verified, and it is wrong.
Upstream `main` has since added AccessKit integration, so this is a gap in the
pinned release rather than in the framework. See ADR 0012.

**Why not std.** The standard library has no windowing, GPU, input, or
accessibility surface. The alternative is per-platform integration against
Wayland, X11, and AppKit plus a renderer, which is the single largest block of
correctness-hard code Sprite would otherwise own.

**Features.** `default-features = false`, which drops `font-kit` and
`windows-manifest`. Linux re-enables `wayland` and `x11`; each transitively
enables `blade-graphics`, `blade-macros`, `blade-util`, `bytemuck`,
`cosmic-text`, `font-kit`, `xkbcommon`, `open`, and its own protocol crates.
macOS explicitly enables `font-kit` so GPUI selects its real text system rather
than the no-op backend. Sprite's development dependency also enables
`test-support` for headless GUI tests.

**License and source.** Apache-2.0. <https://github.com/zed-industries/zed>.

**Local patches.** The exact published 0.2.2 archive is retained in
`vendor/gpui`, with its Apache license, a narrow recorded native-commit/key-
fallback patch, a macOS should-terminate hook (ADR 0032), a test-platform
scale-factor simulation, and a lost-wake-up fix in the test executor.
`scripts/check_gpui_patch.py` verifies the complete source against the
SHA256-pinned archive plus, in order,
`patches/gpui-0.2.2-native-text.patch`,
`patches/gpui-0.2.2-should-terminate.patch`,
`patches/gpui-0.2.2-test-scale-factor.patch` and
`patches/gpui-0.2.2-test-block-wakeup.patch`;
CI runs this and its tamper-negative/source trace tests. Cargo.lock changes only
GPUI's registry source/checksum removal for the local path. Existing versions
and features remain unchanged. See ADR0027 and `vendor/gpui.provenance.md` for
caller coverage, default-client compatibility, and native execution limits.

**Pin policy.** Exact `=0.2.2`. GPUI is pre-1.0 and publishes breaking changes
between patch releases; updates require a deliberate review of window, input,
and accessibility behavior on both platforms.

### `libghostty-vt` 0.2.1, from upstream at an exact commit

**Capability.** Terminal semantics: VT parsing, screen and scrollback state,
styling, and key encoding, matching Ghostty's own behavior.

**Why not std.** A correct VT implementation is the highest-risk subsystem in a
terminal. Reimplementing parsing, wide-character and grapheme handling, and
mode/state machines against std alone would duplicate years of Ghostty work and
guarantee divergence from the emulator Sprite is measured against.

**Features.** `default-features = false` plus `kitty-graphics`, enabled in
Checkpoint 4 so a pane can show images. Turning it on required no lock-file
change at all. `log`, `tracing`, `allocator_api`, and `link-dynamic` stay off.

**`png` stays off deliberately**, even though it sounds like the feature a
terminal decoding PNGs would want. It provides `RustPngDecoder`. At the fork's
revision that decoder could not be used: the struct had a private field and
neither a constructor nor a `Default` implementation, and its `decode_png`
reserved buffer *capacity* without setting the buffer's length, so it would
have decoded nothing. Upstream has since replaced it with a constructible,
working decoder. Sprite still installs its own through `set_png_decoder`, which
is not gated on that feature, because libghostty has one decoder for the whole
process and Sprite's limit is per pane: the registered decoder routes each PNG
to the decoder of the pane that received it, which refuses anything larger
than that pane's storage limit before allocating for it.

**The decoder is process-wide.** At the pinned commit the binding
keeps one decoder for the process rather than one per thread, serializes
decodes behind a lock, and marks `set_png_decoder` unsafe because libghostty
does not synchronize the registration. Sprite registers once, before the first
terminal is created, and never clears it; a registration that fails is tried
again by the next pane rather than remembered. Two panes decoding PNGs at the
same moment therefore take turns, so Sprite decodes straight into libghostty's
buffer to keep each turn short, and a pane's per-image limit bounds it.

The hook is told neither which terminal a PNG arrived on nor anything that
identifies one, so Sprite finds the pane's decoder by thread. That is correct
only while each terminal is written on a thread of its own (ADR 0008); a
terminal written anywhere else refuses PNGs.

**A fourth, found while testing the memory limits.** When a Kitty transmission
exceeds either bound — the image storage limit or the APC byte cap — the parser
abandons the escape sequence and prints the remainder as ordinary text, so a
refused image sprays thousands of characters of base64 across the screen. A
refusal should be swallowed. Sprite cannot intervene, since the parsing is
libghostty's; the mitigation is that the default limits are generous enough that
ordinary images never reach them.

**A third defect in the same area, since fixed upstream.** At the fork's
revision `set_kitty_image_from_temp_file_allowed` took a `bool`, but the option
it wrote expects a string — the permitted directory — so the Zig side
`@alignCast` a one-byte pointer to an eight-byte-aligned type and **aborted the
process**; Sprite never called it. The binding now offers
`set_kitty_image_temp_file_dir`, and Sprite passes `None` to deny the medium
explicitly. `tests/graphics_policy.rs` still asserts all three filesystem
mediums by behaviour rather than trusting any setter or default.

**License and source.** MIT OR Apache-2.0. Upstream is
<https://github.com/uzaaft/libghostty-rs>, and Sprite builds it directly, at
commit `483ea3d5247b214060da58ef6037a95f30ae89fb` of `master` (2026-11-14). The
HundredBillion fork that carried the Zig 0.17 bindings is no longer used. No
crates.io release is built against a Ghostty that accepts Zig 0.17 yet; the
newest, 0.2.2, predates that work.

**Pin policy.** A git dependency at an exact revision, built against the exact
Ghostty source commit below through `GHOSTTY_SOURCE_DIR`. The binding's
generated bindings and the pinned source are the same Ghostty commit,
libghostty-vt 1.0.1. The compatibility suite guards this pairing; changes to
either pin go through ADR 0003 review. Sprite returns to a crates.io release
once one is built against a Ghostty that supports Zig 0.17 (ADR 0009, amended).

**Scrollback is measured in bytes.** Ghostty's header once documented
`GhosttyTerminalOptions.max_scrollback` as "Maximum number of lines to keep in
scrollback history" while `src/terminal/Screen.zig` treated the value as bytes
rounded up to a page. Checkpoint 1 believed the header and set 10,000 intending
lines; it meant ten kilobytes. Sprite's field is named `scrollback_bytes` for
that reason. At the pinned source the option is gone: there are separate
byte and line limits with names that say which they are, and Sprite sets the
byte one.

Retention is also coarsely quantized. Measured against 3,000 lines of output:
budgets of 4 KiB, 64 KiB, and 1 MiB each retained 661 rows, while 16 MiB
retained all 2,977. Any budget is therefore a lower bound on intent, not a row
count, and Sprite must not present it to users as one.

### `portable-pty` `=0.9.0`

**Capability.** PTY allocation, child spawn, and window-size control across
Linux and macOS, hidden behind the Terminal Core seam.

**Why not std.** `std::process` cannot allocate a controlling terminal, so a
shell launched through it never reaches interactive mode. The remaining option
is direct `openpty`/`ioctl`/`setsid` work per platform.

**Features.** `default-features = false`; the crate's only optional feature,
`serde_support`, stays off.

**License and source.** MIT. <https://github.com/wezterm/wezterm>.

**Pin policy.** Exact `=0.9.0`. The public seam hides this crate, so a
replacement is an internal change, but version moves still require the full PTY
lifecycle and reaping suite.

### `nix` `=0.28.0`

**Capability.** An interruptible PTY-read wait (`poll` on the PTY plus a
cancellation socket), bounded process-group shutdown (`signal`, `process`),
and safe descriptor duplication and flags (`fs`).

**Why not std.** `std` offers no way to wake a blocking read on another
descriptor and no process-group signalling. Without it the PTY reader is
unjoinable whenever a descendant holds the PTY open, and the only alternatives
are periodic polling, a detached thread, or an async runtime — all rejected by
ADR 0011 and the Phase 1 threading model.

**Features.** Sprite directly declares `default-features = false` with `fs`,
`poll`, `process`, and `signal`, on Unix targets only. `portable-pty` already
resolves this same package and requests `default`, `term`, and `fs`, so Cargo's resolved
union is `default`, `fs`, `poll`, `process`, `signal`, and `term`. The direct
declaration therefore adds audited OS operations rather than another package.

**License and source.** MIT. <https://github.com/nix-rust/nix>.

**Pin policy.** Exact `=0.28.0`, matching the version `portable-pty` already
resolves so the tree holds one copy. Moving `nix` ahead of `portable-pty` would
duplicate it and is not allowed without a ledger note.

### `async-channel` `=2.5.0`

**Capability.** Bounded lifecycle-event and latest-snapshot delivery from
Terminal Core to GPUI: lossless producer backpressure for lifecycle events and
awaitable consumption on the GUI side.

**Why not std.** `std::sync::mpsc` cannot be awaited, so a GPUI consumer would
need a polling loop or an extra bridge thread. Sprite keeps the ordered internal
command/output queue on `std::sync::mpsc::sync_channel` and uses
`async-channel` only at the GUI boundary, per ADR 0010.

Checkpoint 5 added the same boundary in the other direction: an observation
endpoint thread hands a `config reload` to the GPUI thread, which is the only
one that may touch a view. The reply travels back on a `std::sync::mpsc`
channel, because the waiting side is a plain thread that needs a *timeout*
rather than an await.

**Features.** Default features (`std`) only; `portable-atomic` stays off.

**License and source.** Apache-2.0 OR MIT.
<https://github.com/smol-rs/async-channel>.

**Pin policy.** Exact `=2.5.0`. GPUI already resolves this version
transitively, but Sprite declares and audits it because Sprite uses its
interface directly.

## Pinned source and build tools

These are not runtime Rust dependencies.

- **Ghostty source**, submodule `vendor/ghostty` pinned to
  `108cacb17ed8990840cd14abfce43d8ed8503ca1`, the commit tagged `vt-1.0.1`
  (libghostty-vt 1.0.1) on ghostty-org/ghostty `main`, and the commit the
  binding's own build script pins. The submodule is fetched from
  <https://github.com/ghostty-org/ghostty>; the HundredBillion mirror of the
  Zig 0.17 pull request is no longer used. `.cargo/config.toml` forces
  `GHOSTTY_SOURCE_DIR` to the submodule so the pin in this ledger is what
  actually compiles. Ghostty v1.3.1 lacks the terminal/render C interface the
  binding uses. `gpui-ghostty` and `tty7` remain references only.
- **Zig 0.17.0**, exactly, downloaded from ziglang.org and checked against the
  SHA-256 digests in `.github/workflows/ci.yml`. Required by
  `libghostty-vt-sys`'s build script to compile libghostty-vt, and by the
  terminfo generator. Ghostty's build accepts exactly one minor version of Zig. Not invoked by a running
  Sprite terminal session.
- **ncurses `tic`/`infocmp`** with extended-capability support (`tic -x`),
  verified at 6.6. Build and packaging tools only. The bootstrap generates
  `xterm-ghostty` terminfo from the exact pinned Ghostty source; neither tool is
  invoked at runtime.
- **Zig package pre-fetch.** `zig build --fetch=all -Demit-lib-vt=true
  -Demit-xcframework=false -Dapp-runtime=none` inside the submodule populates
  the Zig cache, including lazily-resolved packages such as `aro`. Plain
  `zig build --fetch` does not, and the Cargo build script then attempts a
  network fetch during an otherwise offline `cargo check`.

### Microsoft ConPTY `1.25.261109001` (Windows installs only)

**Capability.** The pseudoconsole host (`conpty.dll`, `OpenConsole.exe`) that
`portable-pty` loads from beside `sprite.exe` in preference to the one built
into Windows.

**Why the built-in one is insufficient.** It is slow to deliver typed text to an
idle terminal, and it drops Kitty graphics. `sprite-term-bench` on Windows
Server 2025 (10.0.26100), two runs of 40 samples each:

| `input_to_snapshot_idle` | Built in | This package |
|---|---:|---:|
| median | 22.3 and 23.4 ms | 17.3 and 15.3 ms |
| p95 | 32.4 and 34.5 ms | 19.8 and 16.3 ms |

The reports are in `docs/performance/windows-conpty`. What remains is mostly
OpenConsole's own pacing.

**License and source.** MIT, Microsoft Corporation, built from
<https://github.com/microsoft/terminal>. The prebuilt, Microsoft-signed files
come from the `Microsoft.Windows.Console.ConPTY` package on nuget.org and are
not committed here.

**Pin and updates.** `packaging/windows/fetch-conpty.ps1` pins the version and
the package's SHA-256,
`3d77f535df848e44225c2a8912ac844fecb23f3057732b639f3034b587496f09`, and checks
both signatures. To update, compare the new package with the hash nuget.org
publishes, change both values, run `packaging/windows/test-conpty.ps1`, and
measure again. Sprite still runs without the files.

## Duplicate versions

`cargo tree --locked --offline --duplicates` prints the current duplicated
package versions; the total depends on the target and resolved graph. For
example, GPUI brings in `async-channel 1.9.0` via
`async-std`, alongside `async-channel 2.5.0` via `smol` and `zbus`. Sprite's own
direct `async-channel` declaration matches GPUI's resolved version. Existing
GPUI/platform-integration duplicates are accepted rather than enumerated
individually; a duplicate introduced by a Sprite direct dependency is a review
finding and needs its own entry here. CI reports the graph for review rather
than enforcing a duplicate-count threshold.

Croft, Neovim, tmux, Omarchy, AI providers, `gpui-ghostty`, and `tty7` are not
runtime dependencies. GPUI resolves `async-std`, `smol`, and `tokio`
transitively; Sprite declares no async runtime and uses none directly.
