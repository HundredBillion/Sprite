# Packaging Sprite

`install.sh` owns the installation layout, so distribution packages and manual
installs place files consistently. Preparation generates the terminfo source
from the pinned Ghostty checkout before installation.

| File | What it is |
|---|---|
| `install.sh` | Installs an already-built Sprite into a prefix. Builds nothing. |
| `sprite.desktop` | The desktop entry. Passes `desktop-file-validate`. |
| `sprite.svg` | The icon, scalable, for `hicolor/scalable/apps`. |
| `PKGBUILD` | The Arch recipe, building from a clean checkout. |
| `PKGBUILD.local` | Packages the existing release binary with the workspace version. Its preparation generates terminfo. |
| `prepare.sh` | Generates `target/ghostty.terminfo` with Zig from the pinned Ghostty source. |
| `third-party-notices.py` | Regenerates `THIRD-PARTY-NOTICES.md` from Cargo's resolution. |
| `macos/bundle.sh`, `macos/Info.plist` | Wrap a built Sprite as `Sprite.app`. Build nothing. |
| `macos/install.sh` | Stage and replace a bundle while retaining the old app on ordinary failures. |
| `macos/update.sh` | Build, generate terminfo, bundle, install to `/Applications`, link the command. |
| `windows/sprite.rc`, `windows/sprite.ico`, `windows/make-icon.sh` | Embed the application icon into `sprite.exe` (`gpui` owns `RT_MANIFEST`). |
| `windows/sprite-shim.rs` | `std`-only console shim (`sprite.com`) forwarding CLI calls to `sprite.exe`. |
| `windows/fetch-conpty.ps1` | Download, verify and extract Microsoft's ConPTY (`conpty.dll`, `OpenConsole.exe`). |
| `windows/test-conpty.ps1` | Check that a binary uses the ConPTY beside it, and works without it. |
| `windows/update.ps1` | Build release binary and `sprite.com`, install to `%LOCALAPPDATA%\Programs\Sprite`, update user `Path` and Start Menu. |

## What ends up where

~~~
/usr/bin/sprite
/usr/share/applications/sprite.desktop
/usr/share/icons/hicolor/scalable/apps/sprite.svg
/usr/share/licenses/sprite/LICENSE-MIT
/usr/share/licenses/sprite/LICENSE-APACHE
/usr/share/licenses/sprite/THIRD-PARTY-NOTICES.md
/usr/share/sprite/terminfo/x/xterm-ghostty
/usr/share/sprite/terminfo/g/ghostty
~~~

## Terminfo, and why there is no environment variable in it

Sprite tells its children `TERM=xterm-ghostty`. During development the compiled
database lives in `target/terminfo` and `SPRITE_TERMINFO_DIR` points at it —
that variable is set by `.cargo/config.toml`, for `cargo run`, and by nothing
else.

**A packaged Sprite must not need it**, and does not. The database goes beside
Sprite, at `share/sprite/terminfo`, and a packaged Sprite adds that directory to
its children's search with `TERMINFO_DIRS`.

**Not into `/usr/share/terminfo`**, which was the first attempt and was wrong: on
Arch, `ncurses` owns `g/ghostty` there and `ghostty-terminfo` owns
`x/xterm-ghostty`, so installing over either is a file conflict pacman refuses —
correctly. Sprite adds to the search rather than replacing anything.

`TERMINFO_DIRS` rather than `TERMINFO`, and with a trailing empty element, which
ncurses reads as "then the usual places": Sprite's own entry is preferred, and
every other terminal's entry still resolves for whatever the child goes on to
run. `TERMINFO` would put one directory in front of the whole system database
and break `ssh` into a machine expecting `xterm`.

The directory is found relative to the executable, so `/usr`, `/usr/local` and
`/opt/sprite` all work without a build-time prefix. The recipe deliberately
builds without `SPRITE_TERMINFO_DIR` set, so a build that had quietly come to
depend on it would fail here rather than in somebody's package.

The entry is compiled from the pinned Ghostty source at package time rather than
from a copy kept in this repository, so it cannot drift from the engine that
produces the sequences it describes.

## macOS

The updater delegates replacement to `macos/install.sh source.app destination.app`.
It copies with `ditto` into a private sibling staging directory before moving the
old bundle. A failed replacement rename restores the old bundle; if restoration
also fails, the installer retains the old bundle and prints its recovery path.
The existing CLI link keeps pointing into the one installed bundle. This handles
ordinary command failures; it does not promise recovery from power loss or
concurrent installers.

The same binary and the same terminfo, in a bundle:

~~~
/Applications/Sprite.app/Contents/MacOS/sprite
/Applications/Sprite.app/Contents/Resources/sprite.icns
/Applications/Sprite.app/Contents/Resources/terminfo/78/xterm-ghostty
/Applications/Sprite.app/Contents/Resources/terminfo/67/ghostty
/Applications/Sprite.app/Contents/Resources/LICENSE-MIT
/Applications/Sprite.app/Contents/Resources/LICENSE-APACHE
/Applications/Sprite.app/Contents/Resources/THIRD-PARTY-NOTICES.md
/usr/local/bin/sprite -> /Applications/Sprite.app/Contents/MacOS/sprite
~~~

The database is at `Contents/Resources/terminfo` because that is where a bundle
keeps files that are not code and where `codesign` seals them. Sprite finds it
the same way it finds `share/sprite/terminfo`: relative to the executable —
after resolving symlinks, because on macOS a process started through
`/usr/local/bin/sprite` is told that path, not the bundle's.

The icon is rendered from `sprite.svg` with `sips` and `iconutil` at bundle
time. The signature is ad-hoc: enough for an app built on the machine that runs
it, which is the only install path there is. A Developer ID and notarization
protect a download, and there is no download yet.

## Windows

`windows/update.ps1` builds the release binary (`sprite.exe`) and the small
`std`-only console shim (`sprite.com`), installs them side by side into
`%LOCALAPPDATA%\Programs\Sprite`, adds that directory to the user `Path`, and
writes a Start Menu shortcut:

~~~
%LOCALAPPDATA%\Programs\Sprite\sprite.exe
%LOCALAPPDATA%\Programs\Sprite\sprite.com
%LOCALAPPDATA%\Programs\Sprite\conpty.dll
%LOCALAPPDATA%\Programs\Sprite\OpenConsole.exe
%LOCALAPPDATA%\Programs\Sprite\LICENSE-MIT
%LOCALAPPDATA%\Programs\Sprite\LICENSE-APACHE
%LOCALAPPDATA%\Programs\Sprite\THIRD-PARTY-NOTICES.md
%APPDATA%\Microsoft\Windows\Start Menu\Programs\Sprite.lnk
~~~

`conpty.dll` and `OpenConsole.exe` are Microsoft's current ConPTY, which
`portable-pty` prefers over the one built into Windows when it is beside the
executable. It shows typed text sooner and passes Kitty graphics through, which
the built-in one drops. `fetch-conpty.ps1` pins the NuGet package by version and
SHA-256, checks both files' signatures, and caches the package in
`target\conpty`. If the two files are missing, Sprite uses the built-in one.

Release builds of `sprite.exe` use `windows_subsystem = "windows"`, so Start
Menu and Explorer launches do not flash a console window. Because Windows
`%PATHEXT%` resolves `.COM` ahead of `.EXE`, running `sprite` from a terminal
invokes `sprite.com`, which spawns the sibling `sprite.exe` synchronously with
inherited stdin, stdout, stderr, and exit status so `sprite panes ...`,
`sprite surface ...`, and `sprite --version` behave identically to Unix.

`crates/sprite-app/build.rs` embeds `packaging/windows/sprite.rc` (`1 ICON
"sprite.ico"` only, linked exclusively into the `sprite` binary). `vendor/gpui`
already embeds `1 RT_MANIFEST` via the `windows-manifest` feature (`PerMonitorV2`
DPI awareness and Common Controls v6), so adding a second manifest in Sprite
would fail the resource linker (`CVT1100`). Because Windows builds have no
`sips` or SVG rasterizer, `windows/sprite.ico` is generated on macOS with
`windows/make-icon.sh` and committed directly.

No terminfo database is bundled on Windows: native Windows shells (`pwsh.exe`,
`powershell.exe`, `cmd.exe`) communicate through ConPTY rather than ncurses
terminfo, and `vendor/ghostty` skips terminfo emission on Windows targets.

## Building it

> **Linux: use v0.9.1 for now.** v0.10.0 and later can't open a window on Linux
> until [#192](https://github.com/HundredBillion/Sprite/issues/192) is done.
> Installing from a newer checkout replaces a working Sprite with one that
> doesn't open. Run `git checkout v0.9.1` first.

~~~bash
cd packaging
makepkg -si
~~~

`packaging/update.sh` uses `PKGBUILD.local` after building the release binary.
The local recipe requires Zig, ncurses and Python; its version comes from
`Cargo.toml`, and its `prepare()` generates terminfo even in a fresh checkout.

Two deviations from the distribution recipe's usual makepkg shape, both deliberate:

- The Ghostty VT engine is a git submodule, initialised in `prepare()`. It is
  not a second `source` entry because the submodule commit is already pinned by
  the checkout, and a second pin could disagree with the first.
- The Ghostty build resolves its own Zig package cache, which needs the network.
  That happens in `prepare()`, where makepkg expects network access; `build()`
  then runs `cargo build --locked --offline` against a populated cache.

## Installing by hand

~~~bash
# from the workspace root, after a release build
packaging/prepare.sh
sudo PREFIX=/usr packaging/install.sh
~~~

`DESTDIR` stages it somewhere else instead, which is how the recipe uses it and
how the layout above was checked.
