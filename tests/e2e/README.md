# Sprite GPUI Opaque-Box E2E Test Suite

Standalone, pure-Python-3.9+ standard-library end-to-end test infrastructure and runner for `sprite-ui` and migrated `sprite-app` / `sprite-pane`.

## Design Principles

- **Zero external Python dependencies**: Uses Python 3.9.6+ stdlib only (`from __future__ import annotations`, `typing` generics, no `tomllib`, no `pytest`).
- **Workspace write-isolation**: All E2E harness and suite files live strictly under `tests/e2e/`. `Cargo.toml`, `Cargo.lock`, `crates/**`, `vendor/**`, `patches/**`, and `scripts/**` are never modified.
- **Opaque-box testing**: Exercises `sprite-ui` public APIs via temporary standalone external consumer crates (`lib/probe.py`), workspace `cargo` commands (`lib/cargo.py`), isolated `sprite` CLI/IPC/PTY execution (`lib/env.py`, `lib/ipc.py`), and release/benchmark gates.

## Runner Usage

Run from `/Users/davidlee/Projects/Sprite-gpui` (or any working directory):

```bash
# List all discovered E2E cases
python3 tests/e2e/run.py --list

# Progressive milestone run (skips/blocks unready phases or sandbox-blocked Metal tools)
python3 tests/e2e/run.py --phase m0 --available --json /tmp/e2e-m0.json

# Filter by tier (1..4) or feature (F1..F13)
python3 tests/e2e/run.py --tier 1 --feature F1 --available -v

# Strict final verification gate (requires M4 complete + host Metal toolchain)
python3 tests/e2e/run.py --strict
```

### CLI Flags

| Flag | Description |
|---|---|
| `--tier 1\|2\|3\|4\|all` | Filter by test tier (`1`=core/happy, `2`=boundary/negative, `3`=pairwise, `4`=real-world scenarios). |
| `--feature F1..F13` | Filter by feature ID (`F1`..`F13`). |
| `--phase m0..m5` | Workspace target phase (`m0`..`m5`). Cases with `min_phase > phase` are marked `skipped`. |
| `--available` | Default for `m0`..`m4`. Exit `0` when `failed == 0` (allows `skipped`/`blocked` or empty suites). |
| `--strict` | Default for `m5`. Exit `0` only when `total > 0` and `failed == skipped == blocked == 0`. |
| `--json <path>` | Emit Schema-v1 JSON report to `<path>`. |
| `--timeout <secs>` | Per-case timeout in seconds (must be finite and `> 0`; default: `120.0`). Applies via `SIGALRM` and sets `CargoRunner.default_timeout` and `ProbeRunner.default_timeout`; use `>= 300` for cold full-workspace Cargo builds. |
| `--list` | List matching cases and exit `0`. |
| `-v`, `--verbose` | Show passing cases in text report output. |
| `--suites-dir <path>` | Override suite discovery directory (default: `tests/e2e/suites`). |
| `--repo-root <path>` | Override path to the `Sprite-gpui` repository root (default: two levels above `tests/e2e/run.py`). |

### Exit Codes

- `0`: All selected checks passed (and under `--strict`: `total > 0`, `skipped == 0`, `blocked == 0`).
- `1`: One or more failures (or `skipped` / `blocked` / empty under `--strict`).
- `2`: Invalid CLI arguments or malformed/duplicate test registry.

## Tier & Feature Matrix

- **Features `F1`–`F13`**:
  - `F1`–`F7`: `sprite-ui` scaffolding, generational IDs, reactive core/async, focus/IME, layout/elements, retained primitives (`RetainedGrid`, `MutableTexture`), headless test harness (`#[sprite_ui::test]`, `TestApp`, `VisualTestWindow`).
  - `F8`–`F11`: `GpuBackend`, `RetirementRing`, LRU atlases, native `.metal` shaders (`MTL_DEBUG_LAYER=1 MTL_SHADER_VALIDATION=1`), `MacPlatform`, CoreText/CoreGraphics `TextBackend`.
  - `F12`–`F13`: `sprite-pane` & `sprite-app` surfaces/grid, `TerminalView`, `Workspace`, CLI, security, and performance gates.
- **Tiers `1`–`4`**:
  - **Tier 1**: Core functional & positive contract checks.
  - **Tier 2**: Boundary values, overflow/error/security negative checks, compile-fail contracts.
  - **Tier 3**: Pairwise feature-interaction combinations.
  - **Tier 4**: End-to-end real-world application & benchmark scenarios.

## Environment & Platform Notes

- **macOS `MAX_SOCKET_PATH = 103`**: `IsolatedEnv` allocates `/tmp/sp-<pid>-<seq>-...` directly as `TMPDIR` (`len <= 59` bytes), keeping both `<TMPDIR>/sprite/window-<24hex>.sock` (`44`-byte suffix) and `<TMPDIR>/sprite/<16hex>.surface.sock` (`37`-byte suffix) under the 103-byte `sun_path` limit.
- **Metal toolchain (`cryptexd`) in sandboxed runs**: Sandboxed environments may block `xcrun -sdk macosx -f metallib` or `metal` (`cryptexd` `Operation not permitted`), or expose only a partial toolchain. `CapabilityProbe.check_metal_toolchain()` explicitly probes both `metallib` and `metal` (requiring both binaries to exist on disk) so GPU shader tests report `blocked` under `--available` and fail cleanly under `--strict`.
- **Rust toolchain (`rust-toolchain.toml`)**: Host environments without a global default rustup toolchain require `RUSTUP_TOOLCHAIN` (`1.98.1` from `rust-toolchain.toml`) when running temporary external consumer crates outside the workspace. `ProbeRunner` sets this automatically and invokes `cargo ... --offline` without `--locked` alongside a copied `Cargo.lock` and `[workspace]`.
- **Interactive GUI verification**: Live interactive macOS GUI checks (display switching, interactive IME composition, visual gamma inspection, quit toast interaction, Activity Monitor idle inspection) are intentionally deferred to manual post-run verification.

## Self-Test

```bash
python3 -m unittest tests/e2e/test_infra_selftest.py -v
```
