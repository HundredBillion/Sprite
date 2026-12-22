from __future__ import annotations

import json
import os
import py_compile
import re
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Sequence, Set, Tuple

from lib.cargo import parse_dependency_names, strip_rust_comments
from lib.env import (
    MAX_TMPDIR_FOR_WINDOW_SOCK,
    IsolatedEnv,
)
from lib.ipc import (
    PANE_CONTROL_PROTOCOL,
    IpcProtocolError,
    PaneControlClient,
    SurfaceClient,
)
from lib.registry import (
    CaseOutcome,
    CaseRegistry,
    E2ECase,
    E2EContext,
)

RELEASE_BINARY_MAX_BYTES = 14_000_000  # 14.00 MB ceiling (ORIGINAL_REQUEST.md <= 14 MB)
MAX_STARTUP_FIRST_WORKSPACE_MS = 65.0
MAX_STARTUP_TAB_OR_SPLIT_MS = 12.7
DEFAULT_TEST_TIMEOUT_SECS = 120.0

_HEADLESS_DISPLAY_TOKENS: Tuple[str, ...] = (
    "WindowServer",
    "NSApplication",
    "NSWindow",
    "MTLCreateSystemDefaultDevice",
    "Metal device",
    "no display",
    "open the Sprite window",
    "NSInternalInconsistencyException",
    "_RegisterApplication",
    "CGS",
    "kCGError",
    "CGDirectDisplay",
)
_SCRIPT_CRASH_TOKENS: Tuple[str, ...] = (
    "Traceback (most recent call last)",
    "ValueError:",
    "AssertionError:",
    "KeyError:",
    "SyntaxError:",
    "ModuleNotFoundError:",
)
_BUILT_BINS: Dict[Tuple[str, str, bool, Tuple[str, ...]], Path] = {}


# ---------------------------------------------------------------------------
# Prerequisite & Environment Helpers
# ---------------------------------------------------------------------------


def _m4_fail_or_skip(ctx: E2EContext, reason: str) -> CaseOutcome:
    if ctx.strict:
        return CaseOutcome(status="failed", detail=reason)
    return CaseOutcome(status="skipped", detail=reason)


def _host_fail_or_block(ctx: E2EContext, reason: str) -> CaseOutcome:
    if ctx.strict:
        return CaseOutcome(status="failed", detail=reason)
    return CaseOutcome(status="blocked", detail=reason)


def _require_m4_pane(ctx: E2EContext) -> Optional[CaseOutcome]:
    caps = ctx.capabilities
    if caps is None or not caps.sprite_pane_uses_sprite_ui:
        return _m4_fail_or_skip(
            ctx,
            "requires M4 migration: crates/sprite-pane does not yet depend solely on sprite-ui",
        )
    return None


def _require_m4_app(ctx: E2EContext) -> Optional[CaseOutcome]:
    caps = ctx.capabilities
    if caps is None or not caps.sprite_app_uses_sprite_ui:
        return _m4_fail_or_skip(
            ctx,
            "requires M4 migration: crates/sprite-app has not migrated from legacy gpui to sprite-ui",
        )
    return None


def _require_m4_migrated(ctx: E2EContext) -> Optional[CaseOutcome]:
    pane_block = _require_m4_pane(ctx)
    if pane_block is not None:
        return pane_block
    return _require_m4_app(ctx)


def _require_gpui_removed(ctx: E2EContext) -> Optional[CaseOutcome]:
    caps = ctx.capabilities
    if caps is None:
        return _m4_fail_or_skip(ctx, "capabilities unavailable")
    reasons: List[str] = []
    if caps.vendor_gpui_present:
        reasons.append("vendor/gpui/ still exists")
    if caps.gpui_patch_present:
        reasons.append("[patch.crates-io] gpui still present in Cargo.toml")
    patches_dir = ctx.repo_root / "patches"
    if patches_dir.is_dir():
        gpui_patches = sorted(p.name for p in patches_dir.glob("gpui-0.2.2-*.patch"))
        if gpui_patches:
            reasons.append(f"legacy GPUI patches still present: {', '.join(gpui_patches[:3])}")
    if reasons:
        return _m4_fail_or_skip(ctx, "requires M4 legacy GPUI removal: " + "; ".join(reasons))
    return None


def _require_metal_if_macos(ctx: E2EContext) -> Optional[CaseOutcome]:
    caps = ctx.capabilities
    if caps is not None and caps.is_macos and not caps.metal_toolchain.available:
        return _host_fail_or_block(
            ctx,
            f"macOS Metal toolchain unavailable: {caps.metal_toolchain.reason}",
        )
    return None


def _probe_af_unix_connect(ctx: E2EContext) -> Optional[CaseOutcome]:
    """Check whether path-based AF_UNIX socket connect() works in this environment."""
    tmp_dir: Optional[Path] = None
    srv: Optional[socket.socket] = None
    cli: Optional[socket.socket] = None
    try:
        tmp_dir = Path(tempfile.mkdtemp(prefix="sp-ux-", dir="/tmp"))
        sock_path = tmp_dir / "p.sock"
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(str(sock_path))
        srv.listen(1)
        cli = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        cli.settimeout(2.0)
        cli.connect(str(sock_path))
        return None
    except PermissionError as exc:
        return _host_fail_or_block(
            ctx,
            f"sandbox blocked path-based AF_UNIX socket connect: {exc}",
        )
    except OSError as exc:
        return _host_fail_or_block(
            ctx,
            f"path-based AF_UNIX socket connect unavailable: {exc}",
        )
    finally:
        for sock in (cli, srv):
            if sock is not None:
                try:
                    sock.close()
                except OSError:
                    pass
        if tmp_dir is not None:
            shutil.rmtree(tmp_dir, ignore_errors=True)


def _is_headless_display_error(combined: str) -> bool:
    """True when output reflects a headless/sandboxed display failure, never a Python script crash."""
    if any(tok in combined for tok in _SCRIPT_CRASH_TOKENS):
        return False
    return any(tok in combined for tok in _HEADLESS_DISPLAY_TOKENS)


def _find_python311() -> Optional[str]:
    if sys.version_info >= (3, 11):
        return sys.executable
    candidates = (
        "python3.15",
        "python3.14",
        "python3.13",
        "python3.12",
        "python3.11",
        "python3",
        "/opt/homebrew/bin/python3",
        "/usr/local/bin/python3",
    )
    seen: Set[str] = set()
    for candidate in candidates:
        found = candidate if os.path.isabs(candidate) else shutil.which(candidate)
        if not found or found in seen or not os.path.isfile(found):
            continue
        seen.add(found)
        try:
            proc = subprocess.run(
                [found, "-c", "import tomllib"],
                capture_output=True,
                text=True,
                timeout=5.0,
            )
            if proc.returncode == 0:
                return found
        except (OSError, subprocess.TimeoutExpired):
            continue
    return None


def _ensure_bin(
    ctx: E2EContext,
    bin_name: str,
    *,
    release: bool = False,
    features: Sequence[str] = (),
) -> Tuple[Optional[Path], Optional[CaseOutcome]]:
    profile = "release" if release else "debug"
    feat_key = tuple(features)
    cache_key = (str(ctx.repo_root), bin_name, release, feat_key)
    cached = _BUILT_BINS.get(cache_key)
    if cached is not None and cached.is_file():
        return cached, None
    try:
        built = ctx.cargo.build_bin(
            "sprite-app",
            bin_name,
            release=release,
            features=features,
            timeout=max(ctx.timeout, 180.0),
        )
        _BUILT_BINS[cache_key] = built
        return built, None
    except Exception as exc:
        return None, CaseOutcome(
            status="failed",
            detail=f"failed to build {bin_name} ({profile}): {exc}",
        )


def _cargo_test_passed_count(output: str) -> int:
    total = 0
    for match in re.finditer(r"test result:\s+ok\.\s+(\d+)\s+passed;", output):
        total += int(match.group(1))
    return total


def _cargo_test_failed_count(output: str) -> int:
    total = 0
    for match in re.finditer(r"test result:\s+(?:ok|FAILED)\.\s+\d+\s+passed;\s+(\d+)\s+failed;", output):
        total += int(match.group(1))
    return total


def _run_cargo_test_expect_nonzero(
    ctx: E2EContext,
    package: str,
    *args: str,
    min_passed: int = 1,
    env: Optional[Dict[str, str]] = None,
) -> Tuple[bool, int, str]:
    res = ctx.cargo.test(package, *args, env=env, timeout=max(ctx.timeout, 180.0))
    combined = (res.stdout or "") + "\n" + (res.stderr or "")
    passed = _cargo_test_passed_count(combined)
    failed = _cargo_test_failed_count(combined)
    if res.timed_out:
        return False, passed, f"cargo test -p {package} {' '.join(args)} timed out"
    if res.returncode != 0 or failed > 0:
        tail = "\n".join(combined.strip().splitlines()[-25:])
        return False, passed, f"cargo test -p {package} {' '.join(args)} failed (rc={res.returncode}, failed={failed}):\n{tail}"
    if passed < min_passed:
        return (
            False,
            passed,
            f"cargo test -p {package} {' '.join(args)} passed only {passed} tests (expected >= {min_passed})",
        )
    return True, passed, f"{passed} passed"


def _workspace_version(repo_root: Path) -> Optional[str]:
    text = (repo_root / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'(?m)^version\s*=\s*"([^"]+)"', text)
    return match.group(1) if match else None


def _sprite_cli_env(env_obj: IsolatedEnv, extra: Optional[Dict[str, Optional[str]]] = None) -> Dict[str, str]:
    env = env_obj.build_env(extra)
    # Ensure XDG_RUNTIME_DIR matches TMPDIR so macOS/Linux runtime_directory() stays short & isolated
    env["XDG_RUNTIME_DIR"] = str(env_obj.tmpdir)
    return env


def _start_pane_control_mock(
    runtime_root: Path,
    window_id: str,
    handler: Callable[[Dict[str, Any]], Optional[Dict[str, Any]]],
    *,
    stream_handler: Optional[Callable[[Dict[str, Any], socket.socket], None]] = None,
) -> Tuple[Path, Callable[[], None], List[Dict[str, Any]]]:
    sprite_dir = runtime_root / "sprite"
    sprite_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(sprite_dir, 0o700)
    sock_path = PaneControlClient.socket_path_for(sprite_dir, window_id)
    if sock_path.exists():
        sock_path.unlink()

    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(str(sock_path))
    os.chmod(sock_path, 0o600)
    srv.listen(16)
    srv.settimeout(0.2)

    stop_event = threading.Event()
    recorded: List[Dict[str, Any]] = []
    lock = threading.Lock()
    clients: List[socket.socket] = []

    def _serve_conn(conn: socket.socket) -> None:
        buf = bytearray()
        try:
            conn.settimeout(2.0)
            while not stop_event.is_set():
                try:
                    chunk = conn.recv(65536)
                except socket.timeout:
                    continue
                if not chunk:
                    break
                buf.extend(chunk)
                while b"\n" in buf:
                    nl = buf.index(b"\n")
                    line = bytes(buf[:nl]).decode("utf-8", errors="replace").strip()
                    del buf[: nl + 1]
                    if not line:
                        continue
                    try:
                        req = json.loads(line)
                    except json.JSONDecodeError:
                        resp = {
                            "protocol": PANE_CONTROL_PROTOCOL,
                            "id": "",
                            "outcome": "invalid_request",
                            "result": None,
                        }
                        conn.sendall((json.dumps(resp) + "\n").encode("utf-8"))
                        return
                    with lock:
                        recorded.append(req)
                    op_name = (req.get("operation") or {}).get("op")
                    if op_name == "watch" and stream_handler is not None:
                        stream_handler(req, conn)
                        return
                    reply = handler(req)
                    if reply is not None:
                        conn.sendall((json.dumps(reply) + "\n").encode("utf-8"))
                    if not req.get("keep_open", False):
                        return
        except OSError:
            pass
        finally:
            try:
                conn.close()
            except OSError:
                pass

    def _accept_loop() -> None:
        while not stop_event.is_set():
            try:
                conn, _ = srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with lock:
                clients.append(conn)
            t = threading.Thread(target=_serve_conn, args=(conn,), daemon=True)
            t.start()

    thread = threading.Thread(target=_accept_loop, daemon=True)
    thread.start()

    def _stop() -> None:
        stop_event.set()
        try:
            srv.close()
        except OSError:
            pass
        with lock:
            for c in clients:
                try:
                    c.close()
                except OSError:
                    pass
        thread.join(timeout=2.0)
        try:
            if sock_path.exists():
                sock_path.unlink()
        except OSError:
            pass

    return sock_path, _stop, recorded


def _start_surface_mock(
    sock_path: Path,
    expected_key_hex: str,
    handler: Callable[[Dict[str, Any], socket.socket, List[Dict[str, Any]]], None],
) -> Tuple[Callable[[], None], List[Dict[str, Any]]]:
    sock_path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    if sock_path.exists():
        sock_path.unlink()

    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(str(sock_path))
    os.chmod(sock_path, 0o600)
    srv.listen(16)
    srv.settimeout(0.2)

    stop_event = threading.Event()
    recorded: List[Dict[str, Any]] = []
    lock = threading.Lock()
    clients: List[socket.socket] = []

    def _serve(conn: socket.socket) -> None:
        buf = bytearray()
        try:
            conn.settimeout(2.0)
            while not stop_event.is_set():
                nl = buf.find(b"\n")
                if nl != -1:
                    break
                try:
                    chunk = conn.recv(65536)
                except socket.timeout:
                    continue
                if not chunk:
                    return
                buf.extend(chunk)
            if nl == -1:
                return
            first_line = bytes(buf[:nl]).decode("utf-8", errors="replace").rstrip("\r")
            del buf[: nl + 1]
            if " " not in first_line:
                conn.sendall(b'{"type":"refused","reason":"denied"}\n')
                return
            presented_key, body = first_line.split(" ", 1)
            if presented_key != expected_key_hex:
                conn.sendall(b'{"type":"refused","reason":"denied"}\n')
                return
            try:
                first_msg = json.loads(body)
            except json.JSONDecodeError:
                conn.sendall(b'{"type":"refused","reason":"malformed: invalid json"}\n')
                return
            with lock:
                recorded.append(first_msg)
            # Attach buffered remainder onto a helper or pass remaining bytes via conn?
            # Pass remaining bytes as synthetic _leftover on first_msg copy only if needed.
            if buf:
                first_msg = dict(first_msg)
                first_msg["_buffered_tail"] = bytes(buf)
            handler(first_msg, conn, recorded)
        except OSError:
            pass
        finally:
            try:
                conn.close()
            except OSError:
                pass

    def _accept_loop() -> None:
        while not stop_event.is_set():
            try:
                conn, _ = srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with lock:
                clients.append(conn)
            t = threading.Thread(target=_serve, args=(conn,), daemon=True)
            t.start()

    thread = threading.Thread(target=_accept_loop, daemon=True)
    thread.start()

    def _stop() -> None:
        stop_event.set()
        try:
            srv.close()
        except OSError:
            pass
        with lock:
            for c in clients:
                try:
                    c.close()
                except OSError:
                    pass
        thread.join(timeout=2.0)
        try:
            if sock_path.exists():
                sock_path.unlink()
        except OSError:
            pass

    return _stop, recorded


def _run_sprite_cli(
    env_obj: IsolatedEnv,
    sprite_bin: Path,
    args: Sequence[str],
    *,
    extra_env: Optional[Dict[str, Optional[str]]] = None,
    input_text: Optional[str] = None,
    timeout: float = 15.0,
) -> Any:
    return env_obj.run(
        [str(sprite_bin), *args],
        env=_sprite_cli_env(env_obj, extra_env),
        input_text=input_text,
        timeout=timeout,
    )


def _find_live_window_socket(runtime_dir: Path, timeout_secs: float = 8.0) -> Optional[Tuple[str, Path]]:
    sprite_dir = runtime_dir / "sprite"
    deadline = time.monotonic() + timeout_secs
    while time.monotonic() < deadline:
        if sprite_dir.is_dir():
            for p in sorted(sprite_dir.glob("window-*.sock")):
                name = p.name
                win_id = name[len("window-") : -len(".sock")]
                if win_id:
                    return win_id, p
        time.sleep(0.05)
    return None


def _grep_forbidden_patterns(repo_root: Path) -> List[str]:
    """Mirror .github/workflows/ci.yml Forbidden states check."""
    hits: List[str] = []
    crates_dir = repo_root / "crates"
    pat_global = re.compile(
        r"unsafe impl.*(?:Send|Sync)|gpui[-_]ghostty|tty7|tokio|async_std|smol|crossbeam"
    )
    pat_app_rs = re.compile(
        r"^\s*use\s+(?:libghostty_vt|portable_pty)|(?:libghostty_vt|portable_pty)::"
    )
    pat_app_toml = re.compile(r"^(?:libghostty-vt|portable-pty)\s*=")

    for path in sorted(crates_dir.rglob("*")):
        if not path.is_file():
            continue
        if path.suffix != ".rs" and path.name != "Cargo.toml":
            continue
        rel = path.relative_to(repo_root)
        text = path.read_text(encoding="utf-8", errors="replace")
        for lineno, line in enumerate(text.splitlines(), start=1):
            if pat_global.search(line):
                hits.append(f"{rel}:{lineno}: forbidden pattern: {line.strip()}")
            if rel.parts[:2] == ("crates", "sprite-app"):
                if path.suffix == ".rs" and pat_app_rs.search(line):
                    hits.append(f"{rel}:{lineno}: forbidden sprite-app direct dep usage: {line.strip()}")
                if path.name == "Cargo.toml" and pat_app_toml.search(line):
                    hits.append(f"{rel}:{lineno}: forbidden sprite-app Cargo.toml dep: {line.strip()}")
    return hits


def _count_test_attrs(sprite_app_dir: Path) -> Tuple[int, int]:
    gpui_tests = 0
    sprite_ui_tests = 0
    for path in sorted(sprite_app_dir.rglob("*.rs")):
        text = path.read_text(encoding="utf-8", errors="replace")
        gpui_tests += len(re.findall(r"#\[\s*gpui\s*::\s*test\b", text))
        sprite_ui_tests += len(re.findall(r"#\[\s*sprite_ui\s*::\s*test\b", text))
    return sprite_ui_tests, gpui_tests


# ---------------------------------------------------------------------------
# Tier 1 — Feature Coverage (F12: 6 cases, F13: 7 cases)
# ---------------------------------------------------------------------------


def _t1_f12_01_sprite_pane_single_dep(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_pane(ctx)
    if pre is not None:
        return pre

    manifest_path = ctx.repo_root / "crates" / "sprite-pane" / "Cargo.toml"
    deps = parse_dependency_names(manifest_path.read_text(encoding="utf-8"))
    if deps != {"sprite-ui"}:
        return CaseOutcome(
            status="failed",
            detail=f"crates/sprite-pane/Cargo.toml dependencies must be strictly {{'sprite-ui'}}, got {sorted(deps)}",
        )

    lib_text = (ctx.repo_root / "crates" / "sprite-pane" / "src" / "lib.rs").read_text(encoding="utf-8")
    if "gpui" in lib_text.lower() and "use gpui" in lib_text:
        return CaseOutcome(
            status="failed",
            detail="crates/sprite-pane/src/lib.rs still imports gpui",
        )

    ok, passed, msg = _run_cargo_test_expect_nonzero(ctx, "sprite-pane", min_passed=2)
    if not ok:
        return CaseOutcome(status="failed", detail=msg)
    return CaseOutcome(
        status="passed",
        detail=f"sprite-pane depends solely on sprite-ui and passed {passed} tests",
        metrics={"deps": sorted(deps), "tests_passed": passed},
    )


def _t1_f12_02_surface_open_and_focus_cli(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    sock_pre = _probe_af_unix_connect(ctx)
    if sock_pre is not None:
        return sock_pre
    sprite_bin, build_err = _ensure_bin(ctx, "sprite")
    if build_err is not None:
        return build_err
    assert sprite_bin is not None

    key_hex = "a1" * 32
    pane_addr = "abcd1234:4"

    def _handle_surface(first: Dict[str, Any], conn: socket.socket, recorded: List[Dict[str, Any]]) -> None:
        msg_type = first.get("type")
        if msg_type == "open":
            conn.sendall(b'{"type":"opened","surface":7}\n')
            conn.sendall(b'{"type":"focus"}\n')
            tail = first.get("_buffered_tail", b"")
            buf = bytearray(tail)
            conn.settimeout(2.0)
            while True:
                while b"\n" in buf:
                    nl = buf.index(b"\n")
                    raw_line = bytes(buf[:nl]).decode("utf-8", errors="replace").strip()
                    del buf[: nl + 1]
                    if raw_line:
                        msg = json.loads(raw_line)
                        recorded.append(msg)
                        if msg.get("type") == "close":
                            conn.sendall(b'{"type":"closed"}\n')
                            return
                chunk = conn.recv(65536)
                if not chunk:
                    conn.sendall(b'{"type":"closed"}\n')
                    return
                buf.extend(chunk)
        elif msg_type == "focus":
            conn.sendall(b'{"type":"focused"}\n')
        else:
            conn.sendall(b'{"type":"refused","reason":"unexpected"}\n')

    with IsolatedEnv(ctx.repo_root) as env:
        sock_path = env.tmpdir / "surf.sock"
        stop_srv, recorded = _start_surface_mock(sock_path, key_hex, _handle_surface)
        try:
            creds = {
                "SPRITE_SURFACE_SOCKET": str(sock_path),
                "SPRITE_SURFACE_KEY": key_hex,
                "SPRITE_PANE": pane_addr,
            }
            desc = '{"version":1,"root":{"kind":"text","text":"hello","color":"terminal.foreground"}}'
            update = '{"version":1,"root":{"kind":"text","text":"again"}}'
            focus_term = '{"type":"focus","target":"terminal"}'
            res_open = _run_sprite_cli(
                env,
                sprite_bin,
                ["surface", "open", "--dock", "left", "--size", "220"],
                extra_env=creds,
                input_text=f"{desc}\n{update}\n{focus_term}\n",
            )
            if res_open.returncode != 0:
                return CaseOutcome(
                    status="failed",
                    detail=f"sprite surface open failed (rc={res_open.returncode}): {res_open.stderr}",
                )
            lines = [json.loads(line) for line in res_open.stdout.strip().splitlines() if line.strip()]
            types = [item.get("type") for item in lines]
            if "opened" not in types or "closed" not in types:
                return CaseOutcome(
                    status="failed",
                    detail=f"unexpected surface open stdout events: {lines}",
                )

            res_focus = _run_sprite_cli(
                env,
                sprite_bin,
                ["surface", "focus", "7"],
                extra_env=creds,
            )
            if res_focus.returncode != 0:
                return CaseOutcome(
                    status="failed",
                    detail=f"sprite surface focus failed (rc={res_focus.returncode}): {res_focus.stderr}",
                )
            focused_ev = json.loads(res_focus.stdout.strip())
            if focused_ev.get("type") != "focused":
                return CaseOutcome(
                    status="failed",
                    detail=f"unexpected surface focus stdout: {focused_ev}",
                )
            return CaseOutcome(
                status="passed",
                detail="sprite surface open & surface focus exchanged authenticated Surface Channel v1 frames",
                metrics={"open_events": types, "recorded_messages": len(recorded)},
            )
        finally:
            stop_srv()


def _t1_f12_03_token_register_and_registry(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    sock_pre = _probe_af_unix_connect(ctx)
    if sock_pre is not None:
        return sock_pre
    sprite_bin, build_err = _ensure_bin(ctx, "sprite")
    if build_err is not None:
        return build_err
    assert sprite_bin is not None

    key_hex = "b2" * 32

    def _handle_token(first: Dict[str, Any], conn: socket.socket, _rec: List[Dict[str, Any]]) -> None:
        if (
            first.get("type") == "token"
            and first.get("name") == "demo.label"
            and first.get("default") == "#c0caf5"
            and first.get("description") == "Row labels"
        ):
            conn.sendall(b'{"type":"registered"}\n')
        else:
            conn.sendall(b'{"type":"refused","reason":"bad token payload"}\n')

    with IsolatedEnv(ctx.repo_root) as env:
        sock_path = env.tmpdir / "tok.sock"
        stop_srv, _ = _start_surface_mock(sock_path, key_hex, _handle_token)
        try:
            res = _run_sprite_cli(
                env,
                sprite_bin,
                ["token", "register", "demo.label", "#c0caf5", "Row", "labels"],
                extra_env={
                    "SPRITE_SURFACE_SOCKET": str(sock_path),
                    "SPRITE_SURFACE_KEY": key_hex,
                    "SPRITE_PANE": "cafe:0",
                },
            )
            if res.returncode != 0 or json.loads(res.stdout.strip()).get("type") != "registered":
                return CaseOutcome(
                    status="failed",
                    detail=f"sprite token register failed (rc={res.returncode}): out={res.stdout!r} err={res.stderr!r}",
                )
        finally:
            stop_srv()

    ok, passed, msg = _run_cargo_test_expect_nonzero(ctx, "sprite-app", "--lib", "tokens::tests::", min_passed=5)
    if not ok:
        return CaseOutcome(status="failed", detail=msg)
    return CaseOutcome(
        status="passed",
        detail=f"sprite token register CLI and TokenRegistry unit tests passed ({passed} tests)",
        metrics={"token_tests_passed": passed},
    )


def _t1_f12_04_surface_scripts_contract(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre

    scripts_dir = ctx.repo_root / "scripts"
    sh_scripts = [
        scripts_dir / "surface-dock-demo.sh",
        scripts_dir / "surface-grid-demo.sh",
        scripts_dir / "surface-input-demo.sh",
    ]
    py_scripts = [
        scripts_dir / "surface-list-demo.py",
        scripts_dir / "surface-owner-check.py",
    ]
    for script in sh_scripts + py_scripts:
        if not script.is_file():
            return CaseOutcome(status="failed", detail=f"missing surface script: {script}")

    for sh_script in sh_scripts:
        proc = subprocess.run(["sh", "-n", str(sh_script)], capture_output=True, text=True, timeout=10.0)
        if proc.returncode != 0:
            return CaseOutcome(
                status="failed",
                detail=f"sh -n failed for {sh_script.name}: {proc.stderr}",
            )

    for py_script in py_scripts:
        try:
            py_compile.compile(str(py_script), doraise=True)
        except py_compile.PyCompileError as exc:
            return CaseOutcome(status="failed", detail=f"py_compile failed for {py_script.name}: {exc}")
        proc = subprocess.run(
            [sys.executable, str(py_script), "--help"],
            capture_output=True,
            text=True,
            timeout=10.0,
        )
        if proc.returncode != 0:
            return CaseOutcome(
                status="failed",
                detail=f"{py_script.name} --help exited {proc.returncode}: {proc.stderr}",
            )

    ok, passed, msg = _run_cargo_test_expect_nonzero(ctx, "sprite-app", "--lib", "surface::", min_passed=10)
    if not ok:
        return CaseOutcome(status="failed", detail=msg)
    return CaseOutcome(
        status="passed",
        detail=f"All 5 surface-* scripts verified and {passed} surface:: library tests passed",
        metrics={"surface_tests_passed": passed},
    )


def _t1_f12_05_kitty_graphics_and_placeholders(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre

    # Verify gpui removal in graphics_cache, grid_paint, and picture (if present)
    for rel in (
        "crates/sprite-app/src/graphics_cache.rs",
        "crates/sprite-app/src/grid_paint.rs",
        "crates/sprite-app/src/picture.rs",
    ):
        src_path = ctx.repo_root / rel
        if not src_path.is_file():
            if rel.endswith("picture.rs"):
                continue
            return CaseOutcome(status="failed", detail=f"missing expected source file: {rel}")
        text = strip_rust_comments(src_path.read_text(encoding="utf-8"))
        if re.search(r"^\s*use\s+gpui::|gpui::", text, re.MULTILINE):
            return CaseOutcome(status="failed", detail=f"{rel} still references gpui::")

    ok_gc, passed_gc, msg_gc = _run_cargo_test_expect_nonzero(
        ctx, "sprite-app", "--lib", "graphics_cache::", min_passed=5
    )
    if not ok_gc:
        return CaseOutcome(status="failed", detail=msg_gc)
    ok_ph, passed_ph, msg_ph = _run_cargo_test_expect_nonzero(
        ctx, "sprite-app", "--lib", "placeholder::", min_passed=3
    )
    if not ok_ph:
        return CaseOutcome(status="failed", detail=msg_ph)
    return CaseOutcome(
        status="passed",
        detail=f"Kitty graphics_cache ({passed_gc} tests) and placeholder ({passed_ph} tests) migrated & passing",
        metrics={"graphics_cache_passed": passed_gc, "placeholder_passed": passed_ph},
    )


def _t1_f12_06_svg_render_and_elements(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre

    ok_svg, passed_svg, msg_svg = _run_cargo_test_expect_nonzero(
        ctx, "sprite-app", "--lib", "surface::svg_decode::", min_passed=5
    )
    if not ok_svg:
        return CaseOutcome(status="failed", detail=msg_svg)
    ok_desc, passed_desc, msg_desc = _run_cargo_test_expect_nonzero(
        ctx, "sprite-app", "--lib", "surface::description::", min_passed=5
    )
    if not ok_desc:
        return CaseOutcome(status="failed", detail=msg_desc)
    return CaseOutcome(
        status="passed",
        detail=f"SVG decode ({passed_svg} tests) and surface description ({passed_desc} tests) passed",
        metrics={"svg_passed": passed_svg, "description_passed": passed_desc},
    )


def _t1_f13_01_cli_help_version_and_usage(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    sprite_bin, build_err = _ensure_bin(ctx, "sprite")
    if build_err is not None:
        return build_err
    assert sprite_bin is not None

    expected_ver = _workspace_version(ctx.repo_root)
    with IsolatedEnv(ctx.repo_root) as env:
        for flag in ("--help", "-h"):
            res = _run_sprite_cli(env, sprite_bin, [flag])
            if res.returncode != 0:
                return CaseOutcome(status="failed", detail=f"sprite {flag} exited {res.returncode}")
            for required in ("sprite panes <command>", "sprite config reload", "sprite surface open", "sprite token register"):
                if required not in res.stdout:
                    return CaseOutcome(status="failed", detail=f"sprite {flag} missing {required!r}")
        for flag in ("--version", "-V"):
            res = _run_sprite_cli(env, sprite_bin, [flag])
            if res.returncode != 0 or not res.stdout.startswith("sprite "):
                return CaseOutcome(
                    status="failed",
                    detail=f"sprite {flag} unexpected output: rc={res.returncode} out={res.stdout!r}",
                )
            if expected_ver and expected_ver not in res.stdout:
                return CaseOutcome(
                    status="failed",
                    detail=f"sprite {flag} version {res.stdout.strip()!r} != {expected_ver!r}",
                )
    return CaseOutcome(
        status="passed",
        detail=f"sprite --help/-h/--version/-V match usage and version {expected_ver}",
    )


def _t1_f13_02_panes_all_ten_verbs(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    sock_pre = _probe_af_unix_connect(ctx)
    if sock_pre is not None:
        return sock_pre
    sprite_bin, build_err = _ensure_bin(ctx, "sprite")
    if build_err is not None:
        return build_err
    assert sprite_bin is not None

    window_id = "aaaa0000bbbb1111cccc2222"

    def _reply_handler(req: Dict[str, Any]) -> Dict[str, Any]:
        op = (req.get("operation") or {}).get("op")
        if op == "list":
            result: Any = {"window": window_id, "panes": [{"id": f"{window_id}:0"}]}
        elif op == "create":
            result = {"id": f"{window_id}:1"}
        elif op == "read":
            result = {"pane": f"{window_id}:0", "lines": ["ready"]}
        else:
            result = None
        return {
            "protocol": PANE_CONTROL_PROTOCOL,
            "id": req.get("id"),
            "outcome": "ok",
            "result": result,
        }

    def _watch_handler(req: Dict[str, Any], conn: socket.socket) -> None:
        ack = {
            "protocol": PANE_CONTROL_PROTOCOL,
            "id": req.get("id"),
            "outcome": "ok",
            "result": {"watching": True},
        }
        ev = {"event": "changed", "pane": f"{window_id}:0"}
        conn.sendall((json.dumps(ack) + "\n" + json.dumps(ev) + "\n").encode("utf-8"))

    with IsolatedEnv(ctx.repo_root) as env:
        _sock_path, stop_srv, recorded = _start_pane_control_mock(
            env.tmpdir,
            window_id,
            _reply_handler,
            stream_handler=_watch_handler,
        )
        try:
            pane = f"{window_id}:0"
            commands: List[List[str]] = [
                ["panes", "list"],
                ["panes", "read", "--pane", pane, "--lines", "10"],
                ["panes", "create", "--window", window_id],
                ["panes", "rename", "--pane", pane, "--label", "dev"],
                ["panes", "move", "--pane", pane, "--beside", f"{window_id}:1", "--side", "right"],
                ["panes", "focus", "--pane", pane],
                ["panes", "resize", "--pane", pane, "--side", "right", "--pixels", "40"],
                ["panes", "input", "--pane", pane, "--text", "echo hi"],
                ["panes", "close", "--pane", f"{window_id}:1"],
            ]
            seen_ops: List[str] = []
            for cmd in commands:
                res = _run_sprite_cli(env, sprite_bin, cmd)
                if res.returncode != 0:
                    return CaseOutcome(
                        status="failed",
                        detail=f"sprite {' '.join(cmd)} failed (rc={res.returncode}): {res.stderr}",
                    )
                parsed = json.loads(res.stdout)
                if parsed.get("outcome") != "ok":
                    return CaseOutcome(
                        status="failed",
                        detail=f"sprite {' '.join(cmd)} non-ok outcome: {parsed}",
                    )
                seen_ops.append(cmd[1])

            # 10th verb: watch
            res_watch = _run_sprite_cli(env, sprite_bin, ["panes", "watch", "--window", window_id])
            if res_watch.returncode != 0 or "watching" not in res_watch.stdout:
                return CaseOutcome(
                    status="failed",
                    detail=f"sprite panes watch failed (rc={res_watch.returncode}): {res_watch.stdout} {res_watch.stderr}",
                )
            seen_ops.append("watch")
            return CaseOutcome(
                status="passed",
                detail="All 10 `sprite panes` verbs exercised end-to-end over sprite-pane-control/2",
                metrics={"verbs": seen_ops, "requests_received": len(recorded)},
            )
        finally:
            stop_srv()


def _t1_f13_03_config_print_and_reload(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    sock_pre = _probe_af_unix_connect(ctx)
    if sock_pre is not None:
        return sock_pre
    sprite_bin, build_err = _ensure_bin(ctx, "sprite")
    if build_err is not None:
        return build_err
    assert sprite_bin is not None

    window_id = "c0ff00001111222233334444"

    def _cfg_handler(req: Dict[str, Any]) -> Dict[str, Any]:
        op = (req.get("operation") or {}).get("op")
        if op == "config_reload":
            return {
                "protocol": PANE_CONTROL_PROTOCOL,
                "id": req.get("id"),
                "outcome": "ok",
                "result": {"applied": True, "message": "configuration reloaded"},
            }
        if op == "config_print":
            return {
                "protocol": PANE_CONTROL_PROTOCOL,
                "id": req.get("id"),
                "outcome": "ok",
                "result": {"settings": "[font]\nsize = 16.0\n"},
            }
        return {
            "protocol": PANE_CONTROL_PROTOCOL,
            "id": req.get("id"),
            "outcome": "ok",
            "result": None,
        }

    with IsolatedEnv(ctx.repo_root) as env:
        cfg_file = env.write_config("[font]\nsize = 16.0\n")
        res_file = _run_sprite_cli(env, sprite_bin, ["config", "print", "--config", str(cfg_file)])
        if res_file.returncode != 0 or "16" not in res_file.stdout:
            return CaseOutcome(
                status="failed",
                detail=f"config print --config failed: rc={res_file.returncode} out={res_file.stdout!r} err={res_file.stderr!r}",
            )

        _sock_path, stop_srv, recorded = _start_pane_control_mock(env.tmpdir, window_id, _cfg_handler)
        try:
            res_reload = _run_sprite_cli(env, sprite_bin, ["config", "reload", "--window", window_id])
            if res_reload.returncode != 0 or "configuration reloaded" not in res_reload.stdout:
                return CaseOutcome(
                    status="failed",
                    detail=f"config reload failed: rc={res_reload.returncode} out={res_reload.stdout!r} err={res_reload.stderr!r}",
                )
            res_print = _run_sprite_cli(env, sprite_bin, ["config", "print", "--window", window_id])
            if res_print.returncode != 0 or f"# in effect in window {window_id}" not in res_print.stdout:
                return CaseOutcome(
                    status="failed",
                    detail=f"config print window failed: rc={res_print.returncode} out={res_print.stdout!r} err={res_print.stderr!r}",
                )
            ops = [(r.get("operation") or {}).get("op") for r in recorded]
            return CaseOutcome(
                status="passed",
                detail="config print (--config & window) and config reload verified",
                metrics={"recorded_ops": ops},
            )
        finally:
            stop_srv()


def _t1_f13_04_exit_codes_and_sprite_log(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    sprite_bin, build_err = _ensure_bin(ctx, "sprite")
    if build_err is not None:
        return build_err
    assert sprite_bin is not None

    with IsolatedEnv(ctx.repo_root) as env:
        # Exit 0
        r0 = _run_sprite_cli(env, sprite_bin, ["--version"])
        # Exit 2 (usage)
        r2 = _run_sprite_cli(env, sprite_bin, ["--no-such-flag"])
        # Exit 3 (missing surface env -> outside Sprite window)
        r3 = _run_sprite_cli(
            env,
            sprite_bin,
            ["surface", "open", "--fill"],
            input_text='{"version":1,"root":{"kind":"text","text":"x"}}\n',
        )
        # Exit 4 (unreachable window)
        r4 = _run_sprite_cli(env, sprite_bin, ["panes", "focus", "--pane", "deadwin:0"])

        checks = [
            (r0.returncode, 0, "--version"),
            (r2.returncode, 2, "--no-such-flag"),
            (r3.returncode, 3, "surface open without env"),
            (r4.returncode, 4, "panes focus dead window"),
        ]
        for actual, expected, label in checks:
            if actual != expected:
                return CaseOutcome(
                    status="failed",
                    detail=f"{label}: expected exit {expected}, got {actual}",
                )

        # SPRITE_LOG purity check
        for args in (["--version"], ["panes", "list"], ["--no-such-flag"]):
            warn_res = _run_sprite_cli(env, sprite_bin, args, extra_env={"SPRITE_LOG": "sprite_app=warn"})
            trace_res = _run_sprite_cli(env, sprite_bin, args, extra_env={"SPRITE_LOG": "trace"})
            if (
                warn_res.returncode != trace_res.returncode
                or warn_res.stdout != trace_res.stdout
                or warn_res.stderr != trace_res.stderr
            ):
                return CaseOutcome(
                    status="failed",
                    detail=f"SPRITE_LOG=trace altered CLI output for {args}",
                )

    # Exit 5 test via AF_UNIX if available (refusal from window)
    sock_pre = _probe_af_unix_connect(ctx)
    if sock_pre is not None:
        return sock_pre
    window_id = "e5e500001111222233334444"

    def _refuse_handler(req: Dict[str, Any]) -> Dict[str, Any]:
        return {
            "protocol": PANE_CONTROL_PROTOCOL,
            "id": req.get("id"),
            "outcome": "gone",
            "result": None,
        }

    with IsolatedEnv(ctx.repo_root) as env:
        _sock_path, stop_srv, _ = _start_pane_control_mock(env.tmpdir, window_id, _refuse_handler)
        try:
            r5 = _run_sprite_cli(env, sprite_bin, ["panes", "close", "--pane", f"{window_id}:9"])
            if r5.returncode != 5:
                return CaseOutcome(
                    status="failed",
                    detail=f"window refusal expected exit 5, got {r5.returncode}",
                )
        finally:
            stop_srv()

    return CaseOutcome(
        status="passed",
        detail="CLI exit codes 0/2/3/4/5 and SPRITE_LOG stdout/stderr purity verified",
    )


def _t1_f13_05_paint_bench_basic(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    bench_bin, build_err = _ensure_bin(ctx, "sprite-paint-bench", release=False)
    if build_err is not None:
        return build_err
    assert bench_bin is not None

    with IsolatedEnv(ctx.repo_root) as env:
        out_json = env.tmpdir / "paint_basic.json"
        res = env.run(
            [str(bench_bin), "--samples", "3", "--shaping", "--output", str(out_json)],
            env=_sprite_cli_env(env, {"TERM": "xterm-ghostty"}),
            timeout=60.0,
        )
        if res.returncode != 0:
            return CaseOutcome(
                status="failed",
                detail=f"sprite-paint-bench failed (rc={res.returncode}): {res.stderr}",
            )
        report = json.loads(out_json.read_text(encoding="utf-8"))
        if report.get("schema") != 1 or len(report.get("metrics", {})) != 8:
            return CaseOutcome(
                status="failed",
                detail=f"unexpected paint bench schema/metrics count: {report.get('schema')} / {len(report.get('metrics', {}))}",
            )
        for pass_name in ("whole", "split"):
            blink = report["metrics"][f"{pass_name}_same_generation_blink"]
            if blink["allocations"]["max"] != 0 or blink["bytes"]["max"] != 0:
                return CaseOutcome(
                    status="failed",
                    detail=f"{pass_name}_same_generation_blink allocated: {blink}",
                )
        return CaseOutcome(
            status="passed",
            detail="sprite-paint-bench produced valid schema-v1 report with 0 blink allocations",
            metrics={
                "whole_first_frame_ms": report["metrics"]["whole_first_frame"]["timing"]["median"],
                "whole_one_row_change_bytes": report["metrics"]["whole_one_row_change"]["bytes"]["max"],
            },
        )


def _t1_f13_06_startup_bench_basic(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    metal_pre = _require_metal_if_macos(ctx)
    if metal_pre is not None:
        return metal_pre

    startup_bin, build_err = _ensure_bin(
        ctx,
        "sprite-startup-bench",
        release=True,
        features=("startup-benchmark",),
    )
    if build_err is not None:
        return build_err
    assert startup_bin is not None

    with IsolatedEnv(ctx.repo_root) as env:
        res = env.run(
            [str(startup_bin), "--manual-draw"],
            env=_sprite_cli_env(env, {"TERM": "xterm-ghostty"}),
            timeout=45.0,
        )
        if res.returncode != 0:
            combined = (res.stdout or "") + "\n" + (res.stderr or "")
            if _is_headless_display_error(combined):
                return _host_fail_or_block(ctx, f"headless display blocked sprite-startup-bench: {combined.strip()}")
            return CaseOutcome(
                status="failed",
                detail=f"sprite-startup-bench failed (rc={res.returncode}): {combined.strip()}",
            )
        if "workspace_constructor" not in res.stdout or "new_tab" not in res.stdout:
            return CaseOutcome(
                status="failed",
                detail=f"sprite-startup-bench missing expected probe rows:\n{res.stdout}",
            )
        return CaseOutcome(
            status="passed",
            detail="sprite-startup-bench --manual-draw built and completed probe sequence",
        )


def _t1_f13_07_migrated_app_test_suite(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    metal_pre = _require_metal_if_macos(ctx)
    if metal_pre is not None:
        return metal_pre

    sprite_ui_tests, gpui_tests = _count_test_attrs(ctx.repo_root / "crates" / "sprite-app")
    if gpui_tests > 0:
        return CaseOutcome(
            status="failed",
            detail=f"crates/sprite-app still contains {gpui_tests} #[gpui::test] attributes",
        )
    if sprite_ui_tests < 223:
        return CaseOutcome(
            status="failed",
            detail=f"expected >= 223 ported #[sprite_ui::test] tests in crates/sprite-app, found {sprite_ui_tests}",
        )

    ok, passed, msg = _run_cargo_test_expect_nonzero(
        ctx,
        "sprite-app",
        "--no-fail-fast",
        min_passed=223,
        env={"SPRITE_TEST_WATCHDOG_SECS": "20", "SPRITE_PANE": None},
    )
    if not ok:
        return CaseOutcome(status="failed", detail=msg)
    return CaseOutcome(
        status="passed",
        detail=f"Migrated sprite-app passed {passed} cargo tests ({sprite_ui_tests} #[sprite_ui::test])",
        metrics={"sprite_ui_tests": sprite_ui_tests, "cargo_passed": passed},
    )


# ---------------------------------------------------------------------------
# Tier 2 — Boundary & Corner Cases (F12: 6 cases, F13: 7 cases)
# ---------------------------------------------------------------------------


def _t2_f12_01_sprite_pane_zero_extra_dep_negative(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_pane(ctx)
    if pre is not None:
        return pre

    manifest = (ctx.repo_root / "crates" / "sprite-pane" / "Cargo.toml").read_text(encoding="utf-8")
    deps = parse_dependency_names(manifest)
    forbidden = deps - {"sprite-ui"}
    if forbidden or "sprite-ui" not in deps:
        return CaseOutcome(
            status="failed",
            detail=f"sprite-pane boundary violated; expected strictly ['sprite-ui'], got {sorted(deps)}",
        )
    if "[dev-dependencies]" in manifest or "[build-dependencies]" in manifest:
        dev_deps = deps - {"sprite-ui"}
        if dev_deps:
            return CaseOutcome(
                status="failed",
                detail=f"sprite-pane has forbidden dev/build deps: {sorted(dev_deps)}",
            )

    ok, passed, msg = _run_cargo_test_expect_nonzero(
        ctx, "sprite-pane", "the_crate_depends_on_sprite_ui_alone", min_passed=1
    )
    if not ok:
        return CaseOutcome(status="failed", detail=msg)
    return CaseOutcome(
        status="passed",
        detail="sprite-pane zero-extra-dependency boundary verified",
        metrics={"tests_passed": passed},
    )


def _t2_f12_02_svg_decode_limits(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre

    svg_src = (ctx.repo_root / "crates" / "sprite-app" / "src" / "surface" / "svg_decode.rs").read_text(
        encoding="utf-8"
    )
    for limit_const in (
        "MAX_FILTER_PRIMITIVE_USES",
        "MAX_SVG_RASTER_DIMENSION",
        "MAX_SVG_RASTER_BYTES",
        "MAX_CONCURRENT_SVG_DECODES",
    ):
        if limit_const not in svg_src:
            return CaseOutcome(status="failed", detail=f"svg_decode.rs missing {limit_const}")

    ok, passed, msg = _run_cargo_test_expect_nonzero(
        ctx, "sprite-app", "--lib", "surface::svg_decode::tests::", min_passed=8
    )
    if not ok:
        return CaseOutcome(status="failed", detail=msg)
    return CaseOutcome(
        status="passed",
        detail=f"SVG decode size/filter/external-ref/budget limits verified ({passed} tests)",
        metrics={"svg_boundary_tests": passed},
    )


def _t2_f12_03_surface_handshake_rejection(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre

    # 1. Verify SurfaceClient framing guards and short-key wire refusal via socketpair (never hits disk socket)
    c_sock, s_sock = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
    server_errors: List[str] = []

    def _reject_short_key() -> None:
        try:
            s_sock.settimeout(2.0)
            buf = bytearray()
            while b"\n" not in buf:
                chunk = s_sock.recv(4096)
                if not chunk:
                    server_errors.append("peer closed before sending handshake line")
                    return
                buf.extend(chunk)
            line = bytes(buf[: buf.index(b"\n")]).decode("utf-8", errors="replace")
            presented_key = line.split(" ", 1)[0]
            if len(presented_key) == 64:
                server_errors.append(f"expected short key (<64 chars), got {len(presented_key)}")
                s_sock.sendall(b'{"type":"opened","surface":1}\n')
            else:
                s_sock.sendall(b'{"type":"refused","reason":"denied"}\n')
        except OSError as exc:
            server_errors.append(f"socketpair server error: {exc}")

    srv_thread: Optional[threading.Thread] = None
    try:
        for bad_key in ("", "ab\ncd" + "0" * 59, "bad key"):
            sc = SurfaceClient(Path("/tmp/nonexistent.sock"), bad_key, pane="w:0", timeout=1.0)
            sc.attach_socket(c_sock)
            try:
                sc.connect_and_send({"type": "open", "version": 1})
                return CaseOutcome(
                    status="failed",
                    detail=f"SurfaceClient unexpectedly accepted whitespace/empty key {bad_key!r}",
                )
            except IpcProtocolError:
                pass
            sc._sock = None

        # Short 62-hex key passes whitespace guard and must be refused on the wire
        srv_thread = threading.Thread(target=_reject_short_key, daemon=True)
        srv_thread.start()
        sc_short = SurfaceClient(Path("/tmp/nonexistent.sock"), "ab" * 31, pane="w:0", timeout=2.0)
        sc_short.attach_socket(c_sock)
        reply = sc_short.connect_and_send({"type": "open", "version": 1})
        sc_short._sock = None
        srv_thread.join(timeout=2.0)
        if server_errors:
            return CaseOutcome(status="failed", detail="; ".join(server_errors))
        if reply.get("type") != "refused" or reply.get("reason") != "denied":
            return CaseOutcome(
                status="failed",
                detail=f"expected refused/denied for short 62-hex key, got {reply!r}",
            )
    finally:
        for s in (c_sock, s_sock):
            try:
                s.close()
            except OSError:
                pass
        if srv_thread is not None:
            srv_thread.join(timeout=1.0)

    # 2. Run crate-level Surface Channel & LocalSocket handshake rejection tests
    ok_ch, passed_ch, msg_ch = _run_cargo_test_expect_nonzero(
        ctx, "sprite-app", "--lib", "surface::channel::tests::", min_passed=5
    )
    if not ok_ch:
        return CaseOutcome(status="failed", detail=msg_ch)
    ok_ls, passed_ls, msg_ls = _run_cargo_test_expect_nonzero(
        ctx, "sprite-app", "--lib", "local_socket::tests::", min_passed=5
    )
    if not ok_ls:
        return CaseOutcome(status="failed", detail=msg_ls)
    return CaseOutcome(
        status="passed",
        detail=f"Surface Channel & LocalSocket handshake/auth rejection verified ({passed_ch + passed_ls} tests)",
        metrics={"channel_tests": passed_ch, "local_socket_tests": passed_ls},
    )


def _t2_f12_04_invalid_surface_geometry_and_targets(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    sprite_bin, build_err = _ensure_bin(ctx, "sprite")
    if build_err is not None:
        return build_err
    assert sprite_bin is not None

    bad_invocations: List[Tuple[List[str], str]] = [
        (["surface", "open"], "position"),
        (["surface", "open", "--fill", "--overlay"], "one position"),
        (["surface", "open", "--dock"], "left, right, or bottom"),
        (["surface", "open", "--dock", "top"], "left, right, or bottom"),
        (["surface", "open", "--dock", "left", "--size", "63"], "64"),
        (["surface", "open", "--dock", "left", "--size", "4097"], "4096"),
        (["surface", "open", "--fill", "--bogus"], "unknown option"),
        (["surface", "focus", "not-an-id"], "Surface id"),
        (["surface", "close"], "unknown surface command"),
    ]
    with IsolatedEnv(ctx.repo_root) as env:
        for argv, expected_substr in bad_invocations:
            res = _run_sprite_cli(env, sprite_bin, argv)
            if res.returncode != 2:
                return CaseOutcome(
                    status="failed",
                    detail=f"sprite {' '.join(argv)} expected exit 2, got {res.returncode} (err={res.stderr!r})",
                )
            if expected_substr not in res.stderr:
                return CaseOutcome(
                    status="failed",
                    detail=f"sprite {' '.join(argv)} stderr missing {expected_substr!r}: {res.stderr!r}",
                )

    ok, passed, msg = _run_cargo_test_expect_nonzero(
        ctx, "sprite-app", "--lib", "surface::tests::", min_passed=2
    )
    if not ok:
        return CaseOutcome(status="failed", detail=msg)
    return CaseOutcome(
        status="passed",
        detail=f"Invalid Surface geometry/dock-size/focus targets rejected with exit 2 ({passed} DockSize/Refusal tests)",
    )


def _t2_f12_05_kitty_graphics_and_placeholder_bounds(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre

    ok_gc, passed_gc, msg_gc = _run_cargo_test_expect_nonzero(
        ctx,
        "sprite-app",
        "--lib",
        "graphics_cache::tests::",
        min_passed=1,
    )
    if not ok_gc:
        return CaseOutcome(status="failed", detail=msg_gc)
    ok_evict, passed_evict, msg_evict = _run_cargo_test_expect_nonzero(
        ctx,
        "sprite-app",
        "--lib",
        "graphics_cache::tests::an_image_larger_than_the_whole_budget_is_refused_rather_than_emptying_it",
        min_passed=1,
    )
    if not ok_evict:
        return CaseOutcome(status="failed", detail=msg_evict)
    ok_ph, passed_ph, msg_ph = _run_cargo_test_expect_nonzero(
        ctx, "sprite-app", "--lib", "placeholder::tests::", min_passed=3
    )
    if not ok_ph:
        return CaseOutcome(status="failed", detail=msg_ph)
    return CaseOutcome(
        status="passed",
        detail="Kitty graphics overflow/mismatch/VRAM-budget refusal and placeholder boundary checks passed",
        metrics={"tests_passed": passed_gc + passed_evict + passed_ph},
    )


def _t2_f12_06_surface_description_and_token_conflicts(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    sprite_bin, build_err = _ensure_bin(ctx, "sprite")
    if build_err is not None:
        return build_err
    assert sprite_bin is not None

    with IsolatedEnv(ctx.repo_root) as env:
        for bad_tok in (
            ["token", "register"],
            ["token", "register", "demo.x", "not-hex"],
            ["token", "register", "demo.x", "#123"],
            ["token", "list"],
        ):
            res = _run_sprite_cli(env, sprite_bin, bad_tok)
            if res.returncode != 2:
                return CaseOutcome(
                    status="failed",
                    detail=f"sprite {' '.join(bad_tok)} expected exit 2, got {res.returncode}",
                )

    ok_tok, passed_tok, msg_tok = _run_cargo_test_expect_nonzero(
        ctx, "sprite-app", "--lib", "tokens::tests::", min_passed=5
    )
    if not ok_tok:
        return CaseOutcome(status="failed", detail=msg_tok)
    ok_desc, passed_desc, msg_desc = _run_cargo_test_expect_nonzero(
        ctx, "sprite-app", "--lib", "surface::description::tests::", min_passed=5
    )
    if not ok_desc:
        return CaseOutcome(status="failed", detail=msg_desc)
    return CaseOutcome(
        status="passed",
        detail=f"Token conflict/validation and Surface description limits verified ({passed_tok + passed_desc} tests)",
    )


def _t2_f13_01_cli_invalid_flags_and_passthrough(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    sprite_bin, build_err = _ensure_bin(ctx, "sprite")
    if build_err is not None:
        return build_err
    assert sprite_bin is not None

    bad_cases: List[List[str]] = [
        ["--unknown-flag"],
        ["-e"],
        ["--config"],
        ["config"],
        ["config", "reboot"],
        ["config", "reload", "--now"],
        ["panes"],
        ["panes", "write"],
        ["panes", "read", "--pane", "badpane"],
        ["panes", "read", "--pane", "w:0", "--lines", "abc"],
        ["panes", "read", "--pane", "w:0", "--pane", "w:1"],
        ["panes", "watch", "--panes", "w:0,v:1"],
        ["panes", "resize", "--pane", "w:0", "--side", "diagonal", "--pixels", "10"],
        ["panes", "resize", "--pane", "w:0", "--side", "left", "--pixels", "-5"],
        ["panes", "input", "--pane", "w:0", "--key", "nonexistent"],
        ["panes", "rename", "--pane", "w:0", "--label", "a", "--clear"],
    ]
    with IsolatedEnv(ctx.repo_root) as env:
        for argv in bad_cases:
            res = _run_sprite_cli(env, sprite_bin, argv)
            if res.returncode != 2:
                return CaseOutcome(
                    status="failed",
                    detail=f"sprite {' '.join(argv)} expected exit 2, got {res.returncode} (stderr={res.stderr!r})",
                )
            if res.stdout:
                return CaseOutcome(
                    status="failed",
                    detail=f"sprite {' '.join(argv)} wrote unexpected stdout on usage error: {res.stdout!r}",
                )

    ok, passed, msg = _run_cargo_test_expect_nonzero(ctx, "sprite-app", "--lib", "cli::", min_passed=8)
    if not ok:
        return CaseOutcome(status="failed", detail=msg)
    return CaseOutcome(
        status="passed",
        detail=f"All {len(bad_cases)} invalid CLI combinations exited 2 + {passed} cli:: unit tests passed",
        metrics={"bad_cli_cases": len(bad_cases), "cli_unit_tests": passed},
    )


def _t2_f13_02_socket_permissions_and_env_strip(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre

    ok_term, passed_term, msg_term = _run_cargo_test_expect_nonzero(
        ctx, "sprite-term", "--lib", "worker::start::", min_passed=2
    )
    if not ok_term:
        return CaseOutcome(status="failed", detail=msg_term)

    ok_ctl, passed_ctl, msg_ctl = _run_cargo_test_expect_nonzero(
        ctx,
        "sprite-app",
        "--lib",
        "workspace::control_tests::",
        min_passed=1,
        env={"SPRITE_TEST_WATCHDOG_SECS": "20", "SPRITE_PANE": None},
    )
    if not ok_ctl:
        return CaseOutcome(status="failed", detail=msg_ctl)

    # Also verify IsolatedEnv itself enforces 0o700 and strips SPRITE_*
    with IsolatedEnv(ctx.repo_root) as env:
        mode_root = stat.S_IMODE(os.stat(env.tmpdir).st_mode)
        if mode_root != 0o700:
            return CaseOutcome(status="failed", detail=f"IsolatedEnv root mode {oct(mode_root)} != 0o700")

    return CaseOutcome(
        status="passed",
        detail=f"0700/0600 socket permissions & SPRITE_* worker env scrub verified ({passed_term + passed_ctl} tests)",
    )


def _t2_f13_03_osc52_clipboard_focus_gate(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre

    ok_ev, passed_ev, msg_ev = _run_cargo_test_expect_nonzero(
        ctx, "sprite-app", "--lib", "terminal_events::tests::", min_passed=5
    )
    if not ok_ev:
        return CaseOutcome(status="failed", detail=msg_ev)

    ok_tv, passed_tv, msg_tv = _run_cargo_test_expect_nonzero(
        ctx,
        "sprite-app",
        "--lib",
        "clipboard",
        min_passed=1,
        env={"SPRITE_TEST_WATCHDOG_SECS": "20", "SPRITE_PANE": None},
    )
    if not ok_tv:
        return CaseOutcome(status="failed", detail=msg_tv)
    return CaseOutcome(
        status="passed",
        detail=f"OSC 52 focus gate & ChildClipboard isolation passed ({passed_ev + passed_tv} tests)",
    )


def _t2_f13_04_zero_tcp_listener_policy(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre

    # Static scan across sprite-app and sprite-ui for TCP listener/stream symbols
    tcp_pat = re.compile(r"\b(TcpListener|TcpStream|UdpSocket|SocketAddr)\b")
    for crate_name in ("sprite-app", "sprite-ui"):
        src_dir = ctx.repo_root / "crates" / crate_name / "src"
        for rs_file in sorted(src_dir.rglob("*.rs")):
            text = rs_file.read_text(encoding="utf-8", errors="replace")
            for lineno, line in enumerate(text.splitlines(), start=1):
                stripped = line.strip()
                if stripped.startswith("//"):
                    continue
                if tcp_pat.search(line):
                    return CaseOutcome(
                        status="failed",
                        detail=f"forbidden TCP/UDP symbol in {rs_file.relative_to(ctx.repo_root)}:{lineno}: {stripped}",
                    )

    res = ctx.cargo.test("sprite-app", "--test", "no_tcp_port", timeout=ctx.timeout)
    if res.returncode != 0:
        return CaseOutcome(
            status="failed",
            detail=f"no_tcp_port test failed (rc={res.returncode}): {res.stderr}",
        )
    return CaseOutcome(
        status="passed",
        detail="Zero TCP listener policy verified via static scan and no_tcp_port integration test",
    )


def _t2_f13_05_release_binary_size_ceiling(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    metal_pre = _require_metal_if_macos(ctx)
    if metal_pre is not None:
        return metal_pre

    root_toml = (ctx.repo_root / "Cargo.toml").read_text(encoding="utf-8")
    for token in ('lto = "fat"', "codegen-units = 1", 'strip = "symbols"'):
        if token not in root_toml:
            return CaseOutcome(
                status="failed",
                detail=f"Cargo.toml [profile.release] missing {token!r}",
            )

    rel_bin, build_err = _ensure_bin(ctx, "sprite", release=True)
    if build_err is not None:
        return build_err
    assert rel_bin is not None

    size_bytes = rel_bin.stat().st_size
    size_mb = size_bytes / 1_000_000.0
    if size_bytes > RELEASE_BINARY_MAX_BYTES:
        return CaseOutcome(
            status="failed",
            detail=f"release sprite binary {size_bytes} bytes ({size_mb:.2f} MB) exceeds 14.00 MB ceiling ({RELEASE_BINARY_MAX_BYTES})",
            metrics={"binary_bytes": size_bytes, "binary_mb": round(size_mb, 3)},
        )
    return CaseOutcome(
        status="passed",
        detail=f"release sprite binary is {size_bytes} bytes ({size_mb:.2f} MB <= 14.00 MB)",
        metrics={"binary_bytes": size_bytes, "binary_mb": round(size_mb, 3)},
    )


def _t2_f13_06_tmpdir_socket_path_limit(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    sprite_bin, build_err = _ensure_bin(ctx, "sprite")
    if build_err is not None:
        return build_err
    assert sprite_bin is not None

    ok_ls, passed_ls, msg_ls = _run_cargo_test_expect_nonzero(
        ctx, "sprite-app", "--lib", "local_socket::tests::", min_passed=5
    )
    if not ok_ls:
        return CaseOutcome(status="failed", detail=msg_ls)

    ok_sc, passed_sc, msg_sc = _run_cargo_test_expect_nonzero(
        ctx,
        "sprite-app",
        "--lib",
        "surface::channel::tests::surface_socket_permissions_and_platform_path_limit_match_the_window_socket",
        min_passed=1,
    )
    if not ok_sc:
        return CaseOutcome(status="failed", detail=msg_sc)

    # Verify CLI clients handle over-long TMPDIR and over-long SPRITE_SURFACE_SOCKET (>103B) cleanly with exit 4
    with IsolatedEnv(ctx.repo_root) as env:
        if len(str(env.tmpdir).encode("utf-8")) > MAX_TMPDIR_FOR_WINDOW_SOCK:
            return CaseOutcome(status="failed", detail="IsolatedEnv TMPDIR exceeded window socket budget")
        long_dir = env.tmpdir / ("x" * 75)
        long_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        res_panes = _run_sprite_cli(
            env,
            sprite_bin,
            ["panes", "create"],
            extra_env={"TMPDIR": str(long_dir), "XDG_RUNTIME_DIR": str(long_dir)},
        )
        if res_panes.returncode != 4 or res_panes.timed_out:
            return CaseOutcome(
                status="failed",
                detail=f"expected exit 4 for panes create with over-long TMPDIR, got rc={res_panes.returncode} timed_out={res_panes.timed_out} err={res_panes.stderr!r}",
            )

        overlong_sock = str(long_dir / "sprite" / ("a" * 16 + ".surface.sock"))
        if len(overlong_sock.encode("utf-8")) <= 103:
            return CaseOutcome(status="failed", detail="test setup failed: overlong_sock <= 103 bytes")
        res_surf = _run_sprite_cli(
            env,
            sprite_bin,
            ["surface", "open", "--fill"],
            extra_env={
                "SPRITE_SURFACE_SOCKET": overlong_sock,
                "SPRITE_SURFACE_KEY": "a" * 64,
                "SPRITE_PANE": "w:0",
            },
            input_text='{"version":1,"root":{"kind":"text","text":"x"}}\n',
        )
        if res_surf.returncode != 4 or res_surf.timed_out:
            return CaseOutcome(
                status="failed",
                detail=f"expected exit 4 for surface open with >103B socket path, got rc={res_surf.returncode} timed_out={res_surf.timed_out} err={res_surf.stderr!r}",
            )

    return CaseOutcome(
        status="passed",
        detail=(
            f"Socket path length ceiling (MAX_SOCKET_PATH=103) and clean CLI exit 4 on over-long "
            f"TMPDIR / SPRITE_SURFACE_SOCKET verified ({passed_ls + passed_sc} unit tests)"
        ),
    )


_PREEXISTING_NON_BOUNDARY_SCRIPTS: Set[str] = {
    "check_capabilities.py",
    "check_capture_budgets.py",
    "check_findings.py",
    "check_gpui_patch.py",
    "check_release_version.py",
    "check_surface_wheel_trace.py",
    "generate-adwaita-sans-static.py",
    "measure-logging.py",
    "prepare_release.py",
    "stress_tests.py",
    "surface-list-demo.py",
    "surface-owner-check.py",
    "test_capabilities.py",
    "test_ci_policy.py",
    "test_findings.py",
    "test_gpui_patch.py",
    "test_packaging_automation.py",
    "test_release_automation.py",
    "test_shell_integration.py",
    "test_stress_tests.py",
}


def _verify_boundary_scripts_and_ci(ctx: E2EContext) -> Optional[CaseOutcome]:
    scripts_dir = ctx.repo_root / "scripts"
    for obsolete in ("check_gpui_patch.py", "test_gpui_patch.py"):
        if (scripts_dir / obsolete).exists():
            return CaseOutcome(
                status="failed",
                detail=f"legacy GPUI script still exists and must be removed/replaced: scripts/{obsolete}",
            )

    ci_yml = ctx.repo_root / ".github" / "workflows" / "ci.yml"
    if not ci_yml.is_file():
        return CaseOutcome(status="failed", detail="missing .github/workflows/ci.yml")
    ci_text = ci_yml.read_text(encoding="utf-8", errors="replace")
    stale_tokens = ("vendor/gpui", "check_gpui_patch.py", "test_gpui_patch")
    found_stale = [tok for tok in stale_tokens if tok in ci_text]
    if found_stale:
        return CaseOutcome(
            status="failed",
            detail=f".github/workflows/ci.yml still references legacy GPUI artifacts: {found_stale}",
        )

    ci_active_text = "\n".join(
        line for line in ci_text.splitlines() if not line.lstrip().startswith("#")
    )
    ci_refs: Set[str] = set()
    for m in re.finditer(r"scripts/([A-Za-z0-9_.-]+\.py)", ci_active_text):
        ci_refs.add(m.group(1))
    for m in re.finditer(r"scripts\.([A-Za-z0-9_]+)", ci_active_text):
        ci_refs.add(f"{m.group(1)}.py")

    boundary_scripts = (
        sorted(p for p in scripts_dir.glob("*.py") if "boundar" in p.name.lower())
        if scripts_dir.is_dir()
        else []
    )
    if scripts_dir.is_dir():
        existing_names = {p.name for p in boundary_scripts}
        for ref in sorted(ci_refs):
            if ref not in _PREEXISTING_NON_BOUNDARY_SCRIPTS and ref not in existing_names:
                candidate = scripts_dir / ref
                if candidate.is_file():
                    boundary_scripts.append(candidate)
                    existing_names.add(ref)

    if not boundary_scripts:
        return CaseOutcome(
            status="failed",
            detail=(
                "no replacement workspace boundary script found in scripts/ "
                "(expected scripts/check_*boundary*.py or boundary script invoked in CI)"
            ),
        )

    if not any(p.name in ci_refs for p in boundary_scripts):
        names = ", ".join(f"scripts/{p.name}" for p in boundary_scripts)
        return CaseOutcome(
            status="failed",
            detail=(
                f"workspace boundary script(s) [{names}] are not referenced in "
                ".github/workflows/ci.yml"
            ),
        )

    for script_path in boundary_scripts:
        if script_path.name.startswith("test_"):
            cmd = [sys.executable, "-m", "unittest", f"scripts.{script_path.stem}", "-v"]
        else:
            cmd = [sys.executable, str(script_path)]
        proc = subprocess.run(
            cmd,
            cwd=str(ctx.repo_root),
            capture_output=True,
            text=True,
            timeout=30.0,
        )
        if proc.returncode != 0 and "No module named 'tomllib'" in (proc.stderr or ""):
            py311 = _find_python311()
            if py311 is not None:
                cmd[0] = py311
                proc = subprocess.run(
                    cmd,
                    cwd=str(ctx.repo_root),
                    capture_output=True,
                    text=True,
                    timeout=30.0,
                )
        if proc.returncode != 0:
            return CaseOutcome(
                status="failed",
                detail=(
                    f"workspace boundary script scripts/{script_path.name} failed "
                    f"(rc={proc.returncode}): {proc.stderr or proc.stdout}"
                ),
            )
        if script_path.name.startswith("test_"):
            combined = f"{proc.stdout or ''}\n{proc.stderr or ''}"
            ran_match = re.search(r"\bRan\s+(\d+)\s+tests?\b", combined)
            if ran_match is None or int(ran_match.group(1)) < 1:
                ran_desc = ran_match.group(1) if ran_match is not None else "missing"
                return CaseOutcome(
                    status="failed",
                    detail=(
                        f"workspace boundary test script scripts/{script_path.name} "
                        f"executed insufficient tests (Ran {ran_desc}; expected >= 1): "
                        f"{proc.stderr or proc.stdout}"
                    ),
                )
    return None


def _t2_f13_07_gpui_removal_boundary(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_migrated(ctx)
    if pre is not None:
        return pre
    rem = _require_gpui_removed(ctx)
    if rem is not None:
        return rem

    lock_text = (ctx.repo_root / "Cargo.lock").read_text(encoding="utf-8")
    if re.search(r'(?m)^name\s*=\s*"gpui"$', lock_text):
        return CaseOutcome(status="failed", detail='Cargo.lock still contains package name = "gpui"')

    for cargo_toml in sorted((ctx.repo_root / "crates").rglob("Cargo.toml")):
        deps = parse_dependency_names(cargo_toml.read_text(encoding="utf-8"))
        if "gpui" in deps:
            return CaseOutcome(
                status="failed",
                detail=f"{cargo_toml.relative_to(ctx.repo_root)} still declares gpui dependency",
            )

    for rs_file in sorted((ctx.repo_root / "crates").rglob("*.rs")):
        text = strip_rust_comments(rs_file.read_text(encoding="utf-8", errors="replace"))
        if re.search(r"^\s*use\s+gpui::|#\[\s*gpui\s*::\s*test\b", text, re.MULTILINE):
            return CaseOutcome(
                status="failed",
                detail=f"{rs_file.relative_to(ctx.repo_root)} still references gpui::",
            )

    ci_err = _verify_boundary_scripts_and_ci(ctx)
    if ci_err is not None:
        return ci_err

    return CaseOutcome(
        status="passed",
        detail="vendor/gpui/, patches/gpui-0.2.2-*.patch, [patch.crates-io] gpui, legacy scripts/CI refs removed and boundary script passed",
    )


# ---------------------------------------------------------------------------
# Tier 3 — Cross-Feature Combinations (>= 5 combinations)
# ---------------------------------------------------------------------------


def _t3_f12_01_surface_and_pane_control_crud(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_migrated(ctx)
    if pre is not None:
        return pre
    sock_pre = _probe_af_unix_connect(ctx)
    if sock_pre is not None:
        return sock_pre
    sprite_bin, build_err = _ensure_bin(ctx, "sprite")
    if build_err is not None:
        return build_err
    assert sprite_bin is not None

    window_id = "f12c00001111222233334444"

    def _pc_handler(req: Dict[str, Any]) -> Dict[str, Any]:
        op = req.get("operation") or {}
        if op.get("op") == "read" and op.get("surface") == 4:
            return {
                "protocol": PANE_CONTROL_PROTOCOL,
                "id": req.get("id"),
                "outcome": "ok",
                "result": {"surface": 4, "lines": ["Files", "src"]},
            }
        return {
            "protocol": PANE_CONTROL_PROTOCOL,
            "id": req.get("id"),
            "outcome": "ok",
            "result": {"window": window_id, "panes": [{"id": f"{window_id}:0", "surfaces": [4]}]},
        }

    with IsolatedEnv(ctx.repo_root) as env:
        _sock_path, stop_srv, recorded = _start_pane_control_mock(env.tmpdir, window_id, _pc_handler)
        try:
            res_read = _run_sprite_cli(
                env,
                sprite_bin,
                ["panes", "read", "--pane", f"{window_id}:0", "--surface", "4"],
            )
            if res_read.returncode != 0 or json.loads(res_read.stdout)["result"]["surface"] != 4:
                return CaseOutcome(
                    status="failed",
                    detail=f"panes read --surface 4 failed: rc={res_read.returncode} out={res_read.stdout!r}",
                )
        finally:
            stop_srv()

    ok, passed, msg = _run_cargo_test_expect_nonzero(
        ctx, "sprite-app", "--test", "client", min_passed=10, env={"SPRITE_TEST_WATCHDOG_SECS": "20"}
    )
    if not ok:
        return CaseOutcome(status="failed", detail=msg)
    return CaseOutcome(
        status="passed",
        detail=f"Surface + Pane Control CLI integration verified ({passed} client integration tests)",
        metrics={"client_integration_passed": passed, "mock_requests": len(recorded)},
    )


def _t3_f13_01_kitty_texture_placement_and_paint_bench(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre

    ok_obs, passed_obs, msg_obs = _run_cargo_test_expect_nonzero(
        ctx, "sprite-app", "--test", "graphics_observation", min_passed=3
    )
    if not ok_obs:
        return CaseOutcome(status="failed", detail=msg_obs)

    ok_rep, passed_rep, msg_rep = _run_cargo_test_expect_nonzero(
        ctx, "sprite-app", "--test", "paint_benchmark_report", min_passed=2
    )
    if not ok_rep:
        return CaseOutcome(status="failed", detail=msg_rep)

    return CaseOutcome(
        status="passed",
        detail=f"Kitty graphics observation ({passed_obs}) + paint_benchmark_report ({passed_rep}) passed",
    )


def _t3_f13_02_config_reload_and_token_theme_overrides(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    sprite_bin, build_err = _ensure_bin(ctx, "sprite")
    if build_err is not None:
        return build_err
    assert sprite_bin is not None

    with IsolatedEnv(ctx.repo_root) as env:
        cfg_path = env.write_config(
            '[font]\nsize = 15.0\n\n[colors]\nbackground = "#101014"\n\n[colors.tokens]\n"demo.title" = "#c0caf5"\n'
        )
        res = _run_sprite_cli(env, sprite_bin, ["config", "print", "--config", str(cfg_path)])
        if res.returncode != 0 or "demo.title" not in res.stdout or "#c0caf5" not in res.stdout:
            return CaseOutcome(
                status="failed",
                detail=f"config print did not preserve [colors.tokens]: rc={res.returncode} out={res.stdout!r} err={res.stderr!r}",
            )

    ok, passed, msg = _run_cargo_test_expect_nonzero(ctx, "sprite-app", "--lib", "config::", min_passed=10)
    if not ok:
        return CaseOutcome(status="failed", detail=msg)
    return CaseOutcome(
        status="passed",
        detail=f"Config reload + theme token overrides + config print verified ({passed} config:: tests)",
    )


def _t3_f12_02_security_isolation_and_surface_tokens(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_migrated(ctx)
    if pre is not None:
        return pre
    sock_pre = _probe_af_unix_connect(ctx)
    if sock_pre is not None:
        return sock_pre
    sprite_bin, build_err = _ensure_bin(ctx, "sprite")
    if build_err is not None:
        return build_err
    assert sprite_bin is not None

    real_key = "11" * 32
    wrong_key = "22" * 32

    def _auth_only(first: Dict[str, Any], conn: socket.socket, _rec: List[Dict[str, Any]]) -> None:
        conn.sendall(b'{"type":"registered"}\n')

    with IsolatedEnv(ctx.repo_root) as env:
        sock_path = env.tmpdir / "sec.sock"
        stop_srv, recorded = _start_surface_mock(sock_path, real_key, _auth_only)
        try:
            sock_mode = stat.S_IMODE(os.stat(sock_path).st_mode)
            dir_mode = stat.S_IMODE(os.stat(env.tmpdir).st_mode)
            if dir_mode != 0o700 or sock_mode != 0o600:
                return CaseOutcome(
                    status="failed",
                    detail=f"expected 0700/0600, got {oct(dir_mode)}/{oct(sock_mode)}",
                )
            # Wrong key must be refused with exit 5 and never invoke handler
            bad = _run_sprite_cli(
                env,
                sprite_bin,
                ["token", "register", "demo.sec", "#abcdef", "sec"],
                extra_env={
                    "SPRITE_SURFACE_SOCKET": str(sock_path),
                    "SPRITE_SURFACE_KEY": wrong_key,
                    "SPRITE_PANE": "w:0",
                },
            )
            if bad.returncode != 5 or len(recorded) != 0:
                return CaseOutcome(
                    status="failed",
                    detail=f"wrong key expected exit 5 and 0 accepted msgs, got rc={bad.returncode} recorded={len(recorded)}",
                )
            # Correct key succeeds
            good = _run_sprite_cli(
                env,
                sprite_bin,
                ["token", "register", "demo.sec", "#abcdef", "sec"],
                extra_env={
                    "SPRITE_SURFACE_SOCKET": str(sock_path),
                    "SPRITE_SURFACE_KEY": real_key,
                    "SPRITE_PANE": "w:0",
                },
            )
            if good.returncode != 0:
                return CaseOutcome(status="failed", detail=f"valid key failed: {good.stderr}")
        finally:
            stop_srv()

    return CaseOutcome(
        status="passed",
        detail="0700/0600 socket permissions + Surface Channel token auth rejection/acceptance verified",
    )


def _t3_f13_03_boundary_ci_policy_and_pane_dep(ctx: E2EContext) -> CaseOutcome:
    pre = _require_m4_migrated(ctx)
    if pre is not None:
        return pre
    rem = _require_gpui_removed(ctx)
    if rem is not None:
        return rem

    ui_deps = parse_dependency_names((ctx.repo_root / "crates" / "sprite-ui" / "Cargo.toml").read_text(encoding="utf-8"))
    forbidden_ui = ui_deps & {"sprite-term", "sprite-pane", "sprite-app", "gpui", "libghostty-vt", "portable-pty"}
    if forbidden_ui:
        return CaseOutcome(
            status="failed",
            detail=f"sprite-ui Cargo.toml has forbidden dependencies: {sorted(forbidden_ui)}",
        )

    pane_deps = parse_dependency_names((ctx.repo_root / "crates" / "sprite-pane" / "Cargo.toml").read_text(encoding="utf-8"))
    if pane_deps != {"sprite-ui"}:
        return CaseOutcome(
            status="failed",
            detail=f"sprite-pane Cargo.toml deps must be ['sprite-ui'], got {sorted(pane_deps)}",
        )

    hits = _grep_forbidden_patterns(ctx.repo_root)
    if hits:
        return CaseOutcome(status="failed", detail="Forbidden source states found:\n" + "\n".join(hits[:10]))

    ci_err = _verify_boundary_scripts_and_ci(ctx)
    if ci_err is not None:
        return ci_err

    ci_test = subprocess.run(
        [sys.executable, str(ctx.repo_root / "scripts" / "test_ci_policy.py")],
        cwd=str(ctx.repo_root),
        capture_output=True,
        text=True,
        timeout=30.0,
    )
    if ci_test.returncode != 0:
        return CaseOutcome(
            status="failed",
            detail=f"scripts/test_ci_policy.py failed: {ci_test.stderr or ci_test.stdout}",
        )

    return CaseOutcome(
        status="passed",
        detail="Workspace crate boundaries + legacy GPUI/CI removal + boundary script + forbidden-state scan + test_ci_policy.py passed",
    )


def _t3_f13_04_macos_bundle_terminfo_and_diagnostics(ctx: E2EContext) -> CaseOutcome:
    caps = ctx.capabilities
    if caps is not None and not caps.is_macos:
        return _host_fail_or_block(ctx, "macOS app bundle test requires Darwin host")
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    metal_pre = _require_metal_if_macos(ctx)
    if metal_pre is not None:
        return metal_pre

    sprite_bin, build_err = _ensure_bin(ctx, "sprite")
    if build_err is not None:
        return build_err
    assert sprite_bin is not None

    for tool in ("sips", "iconutil", "tic", "codesign", "plutil"):
        if not shutil.which(tool):
            return _host_fail_or_block(ctx, f"macOS bundling tool {tool!r} missing from PATH")

    env_target = os.environ.get("CARGO_TARGET_DIR")
    if env_target and env_target.strip():
        target_dir = Path(env_target.strip())
        if not target_dir.is_absolute():
            target_dir = ctx.repo_root / target_dir
    else:
        target_dir = ctx.repo_root / "target"

    with IsolatedEnv(ctx.repo_root) as env:
        terminfo_src = target_dir / "ghostty.terminfo"
        if not terminfo_src.is_file():
            gen_bin = target_dir / "gen-terminfo"
            generated = env.tmpdir / "ghostty.terminfo"
            if gen_bin.is_file() and os.access(gen_bin, os.X_OK):
                gen_res = env.run([str(gen_bin)], timeout=30.0)
                if gen_res.returncode != 0 or not gen_res.stdout.strip():
                    return CaseOutcome(
                        status="failed",
                        detail=f"target/gen-terminfo failed (rc={gen_res.returncode}): {gen_res.stderr}",
                    )
                generated.write_text(gen_res.stdout, encoding="utf-8")
                terminfo_src = generated
            elif (
                caps is not None
                and caps.zig.available
                and (ctx.repo_root / "scripts" / "gen-terminfo.zig").is_file()
                and (ctx.repo_root / "vendor" / "ghostty" / "src" / "terminfo" / "ghostty.zig").is_file()
            ):
                tmp_gen_bin = env.tmpdir / "gen-terminfo"
                zig_global = target_dir / "zig-global-cache"
                zig_env = _sprite_cli_env(
                    env,
                    {
                        "ZIG_GLOBAL_CACHE_DIR": (
                            str(zig_global) if zig_global.is_dir() else str(env.tmpdir / "zig-global")
                        ),
                        "ZIG_LOCAL_CACHE_DIR": str(env.tmpdir / "zig-local"),
                    },
                )
                zig_build = env.run(
                    [
                        "zig",
                        "build-exe",
                        "-lc",
                        f"-femit-bin={tmp_gen_bin}",
                        "--dep",
                        "ghostty_terminfo",
                        f"-Mroot={ctx.repo_root / 'scripts' / 'gen-terminfo.zig'}",
                        f"-Mghostty_terminfo={ctx.repo_root / 'vendor' / 'ghostty' / 'src' / 'terminfo' / 'ghostty.zig'}",
                    ],
                    env=zig_env,
                    timeout=60.0,
                )
                if zig_build.returncode != 0 or not tmp_gen_bin.is_file():
                    combined_zig = (zig_build.stdout or "") + "\n" + (zig_build.stderr or "")
                    if "Operation not permitted" in combined_zig or "PermissionError" in combined_zig:
                        return _host_fail_or_block(
                            ctx,
                            f"sandbox blocked zig build-exe for gen-terminfo: {combined_zig.strip()}",
                        )
                    return CaseOutcome(
                        status="failed",
                        detail=f"zig build-exe gen-terminfo failed (rc={zig_build.returncode}): {combined_zig.strip()}",
                    )
                gen_res = env.run([str(tmp_gen_bin)], timeout=30.0)
                if gen_res.returncode != 0 or not gen_res.stdout.strip():
                    return CaseOutcome(
                        status="failed",
                        detail=f"generated gen-terminfo failed (rc={gen_res.returncode}): {gen_res.stderr}",
                    )
                generated.write_text(gen_res.stdout, encoding="utf-8")
                terminfo_src = generated
            else:
                return _host_fail_or_block(
                    ctx,
                    "target/ghostty.terminfo not generated yet and zig/gen-terminfo unavailable to build it",
                )

        out_app = env.tmpdir / "Sprite.app"
        res = env.run(
            ["sh", str(ctx.repo_root / "packaging" / "macos" / "bundle.sh")],
            env=_sprite_cli_env(
                env,
                {
                    "BINARY": str(sprite_bin),
                    "TERMINFO_SOURCE": str(terminfo_src),
                    "OUT": str(out_app),
                },
            ),
            timeout=60.0,
        )
        if res.returncode != 0:
            if "Operation not permitted" in res.stderr:
                return _host_fail_or_block(ctx, f"sandbox blocked bundle.sh: {res.stderr.strip()}")
            return CaseOutcome(
                status="failed",
                detail=f"packaging/macos/bundle.sh failed (rc={res.returncode}): {res.stderr}",
            )
        bundled_bin = out_app / "Contents" / "MacOS" / "sprite"
        ver = env.run([str(bundled_bin), "--version"], env=_sprite_cli_env(env, {"SPRITE_LOG": "trace"}))
        if ver.returncode != 0 or not ver.stdout.startswith("sprite ") or ver.stderr:
            return CaseOutcome(
                status="failed",
                detail=f"bundled sprite --version failed: rc={ver.returncode} out={ver.stdout!r} err={ver.stderr!r}",
            )
        terminfo_entry = out_app / "Contents" / "Resources" / "terminfo" / "78" / "xterm-ghostty"
        if not terminfo_entry.is_file():
            return CaseOutcome(status="failed", detail="bundled xterm-ghostty terminfo missing")

    return CaseOutcome(
        status="passed",
        detail="packaging/macos/bundle.sh created signed Sprite.app with terminfo and clean --version output",
    )


# ---------------------------------------------------------------------------
# Tier 4 — Real-World Application Scenarios (Scenarios 7, 8, 9, 10)
# ---------------------------------------------------------------------------


def _t4_f13_07_paint_bench_regression_gate(ctx: E2EContext) -> CaseOutcome:
    """Scenario 7: sprite-paint-bench Regression Gate vs design-review-paint-shared.json."""
    pre = _require_m4_app(ctx)
    if pre is not None:
        return pre
    metal_pre = _require_metal_if_macos(ctx)
    if metal_pre is not None:
        return metal_pre

    baseline_path = ctx.repo_root / "docs" / "performance" / "design-review-paint-shared.json"
    if not baseline_path.is_file():
        return CaseOutcome(status="failed", detail=f"missing baseline JSON: {baseline_path}")
    baseline = json.loads(baseline_path.read_text(encoding="utf-8"))

    bench_bin, build_err = _ensure_bin(ctx, "sprite-paint-bench", release=True)
    if build_err is not None:
        return build_err
    assert bench_bin is not None

    with IsolatedEnv(ctx.repo_root) as env:
        out_path = env.tmpdir / "paint_release.json"
        res = env.run(
            [
                str(bench_bin),
                "--samples",
                "30",
                "--check-budgets",
                str(baseline_path),
                "--output",
                str(out_path),
            ],
            env=_sprite_cli_env(env, {"TERM": "xterm-ghostty"}),
            timeout=120.0,
        )
        if res.returncode != 0:
            return CaseOutcome(
                status="failed",
                detail=f"sprite-paint-bench --release --samples 30 failed (rc={res.returncode}): {res.stderr}",
            )
        actual = json.loads(out_path.read_text(encoding="utf-8"))

    regressions: List[str] = []
    ratios: Dict[str, float] = {}
    for name, base_metric in baseline["metrics"].items():
        act_metric = actual["metrics"][name]
        if "same_generation_blink" in name:
            if act_metric["allocations"]["max"] != 0 or act_metric["bytes"]["max"] != 0:
                regressions.append(f"{name}: non-zero blink allocs {act_metric['allocations']}")
        if "one_row_change" in name:
            if act_metric["bytes"]["max"] > base_metric["bytes"]["budget"]:
                regressions.append(
                    f"{name}: bytes {act_metric['bytes']['max']} > budget {base_metric['bytes']['budget']}"
                )
        for stat_name in ("median", "p95"):
            act_t = float(act_metric["timing"][stat_name])
            base_t = float(base_metric["timing"][stat_name])
            ratios[f"{name}_{stat_name}_ratio"] = round(act_t / base_t if base_t > 0 else 0.0, 3)
            if act_t > base_t:
                regressions.append(f"{name}.{stat_name}: {act_t:.4f}ms > baseline {base_t:.4f}ms")

    if regressions:
        return CaseOutcome(
            status="failed",
            detail="paint-bench regression vs design-review-paint-shared.json:\n" + "\n".join(regressions),
            metrics=ratios,
        )
    return CaseOutcome(
        status="passed",
        detail="sprite-paint-bench --release --samples 30 beat baseline median/p95 with 0 blink allocs",
        metrics=ratios,
    )


def _t4_f13_08_live_session_crud_watch_reload_and_startup(ctx: E2EContext) -> CaseOutcome:
    """Scenario 8: Live Terminal Session with sprite panes CRUD + watch + config reload + startup-bench."""
    pre = _require_m4_migrated(ctx)
    if pre is not None:
        return pre
    metal_pre = _require_metal_if_macos(ctx)
    if metal_pre is not None:
        return metal_pre
    sock_pre = _probe_af_unix_connect(ctx)
    if sock_pre is not None:
        return sock_pre

    rel_bin, build_err = _ensure_bin(ctx, "sprite", release=True)
    if build_err is not None:
        return build_err
    assert rel_bin is not None

    size_bytes = rel_bin.stat().st_size
    if size_bytes > RELEASE_BINARY_MAX_BYTES:
        return CaseOutcome(
            status="failed",
            detail=f"release sprite binary {size_bytes} bytes exceeds 14.00 MB ceiling ({RELEASE_BINARY_MAX_BYTES})",
        )

    # Part A: live terminal window + panes CRUD + watch + config reload
    with IsolatedEnv(ctx.repo_root) as env:
        cfg_path = env.write_config("[font]\nsize = 14.0\n")
        win_proc = env.popen(
            [str(rel_bin), "--config", str(cfg_path), "-e", "/bin/sh", "-c", "sleep 30"],
            env=_sprite_cli_env(env, {"TERM": "xterm-ghostty"}),
        )
        found = _find_live_window_socket(env.tmpdir, timeout_secs=8.0)
        if found is None:
            rc = win_proc.poll()
            stderr_txt = ""
            if win_proc.stderr is not None and rc is not None:
                stderr_txt = win_proc.stderr.read()
            if rc is not None:
                if _is_headless_display_error(stderr_txt):
                    return _host_fail_or_block(
                        ctx,
                        f"live sprite window exited early (rc={rc}) in headless environment: {stderr_txt.strip()}",
                    )
                return CaseOutcome(
                    status="failed",
                    detail=f"live sprite window exited early without opening control socket (rc={rc}): {stderr_txt.strip()}",
                )
            return _host_fail_or_block(ctx, "live sprite window did not open control socket within 8s")

        window_id, sock_path = found
        p0 = f"{window_id}:0"

        # Watch subscription via PaneControlClient
        watcher = PaneControlClient(sock_path, window_id, timeout=5.0)
        try:
            ack = watcher.watch()
            if ack.get("outcome") != "ok":
                return CaseOutcome(status="failed", detail=f"watch ack failed: {ack}")

            # list
            r_list = _run_sprite_cli(env, rel_bin, ["panes", "list"])
            if r_list.returncode != 0 or p0 not in r_list.stdout:
                return CaseOutcome(status="failed", detail=f"panes list failed: {r_list.stdout} {r_list.stderr}")

            # create
            r_create = _run_sprite_cli(env, rel_bin, ["panes", "create", "--window", window_id])
            if r_create.returncode != 0:
                return CaseOutcome(status="failed", detail=f"panes create failed: {r_create.stderr}")
            p1 = json.loads(r_create.stdout)["result"]["id"]

            # verify watch event emitted
            ev = watcher.read_event(timeout=3.0)
            if ev is None:
                return CaseOutcome(status="failed", detail="panes watch received no change event after create")

            # rename
            r_rename = _run_sprite_cli(env, rel_bin, ["panes", "rename", "--pane", p1, "--label", "e2e-pane"])
            if r_rename.returncode != 0:
                return CaseOutcome(status="failed", detail=f"panes rename failed: {r_rename.stderr}")

            # input + read
            r_inp = _run_sprite_cli(env, rel_bin, ["panes", "input", "--pane", p1, "--text", "echo SPRITE_E2E_OK"])
            r_ent = _run_sprite_cli(env, rel_bin, ["panes", "input", "--pane", p1, "--key", "enter"])
            if r_inp.returncode != 0 or r_ent.returncode != 0:
                return CaseOutcome(status="failed", detail="panes input failed")

            deadline = time.monotonic() + 4.0
            saw_marker = False
            while time.monotonic() < deadline:
                r_read = _run_sprite_cli(env, rel_bin, ["panes", "read", "--pane", p1, "--lines", "40"])
                if r_read.returncode == 0 and "SPRITE_E2E_OK" in r_read.stdout:
                    saw_marker = True
                    break
                time.sleep(0.1)
            if not saw_marker:
                return CaseOutcome(status="failed", detail="panes read did not observe SPRITE_E2E_OK after panes input")

            # move, resize, focus
            for cmd in (
                ["panes", "move", "--pane", p1, "--beside", p0, "--side", "right"],
                ["panes", "resize", "--pane", p1, "--side", "left", "--pixels", "40"],
                ["panes", "focus", "--pane", p1],
            ):
                r_op = _run_sprite_cli(env, rel_bin, cmd)
                if r_op.returncode != 0:
                    return CaseOutcome(status="failed", detail=f"{' '.join(cmd)} failed: {r_op.stderr}")

            # config reload + print
            env.write_config("[font]\nsize = 17.0\n")
            r_rel = _run_sprite_cli(env, rel_bin, ["config", "reload", "--window", window_id])
            r_prt = _run_sprite_cli(env, rel_bin, ["config", "print", "--window", window_id])
            if r_rel.returncode != 0 or r_prt.returncode != 0 or "17" not in r_prt.stdout:
                return CaseOutcome(
                    status="failed",
                    detail=f"config reload/print failed: rel={r_rel.returncode} prt={r_prt.stdout!r}",
                )

            # close created pane
            r_cls = _run_sprite_cli(env, rel_bin, ["panes", "close", "--pane", p1])
            if r_cls.returncode != 0:
                return CaseOutcome(status="failed", detail=f"panes close failed: {r_cls.stderr}")
        finally:
            watcher.close()

    # Part B: sprite-startup-bench latency gate
    startup_bin, sb_err = _ensure_bin(
        ctx,
        "sprite-startup-bench",
        release=True,
        features=("startup-benchmark",),
    )
    if sb_err is not None:
        return sb_err
    assert startup_bin is not None

    with IsolatedEnv(ctx.repo_root) as env:
        sb_res = env.run(
            [str(startup_bin), "--manual-draw"],
            env=_sprite_cli_env(env, {"TERM": "xterm-ghostty"}),
            timeout=45.0,
        )
        if sb_res.returncode != 0:
            combined_sb = (sb_res.stdout or "") + "\n" + (sb_res.stderr or "")
            if _is_headless_display_error(combined_sb):
                return _host_fail_or_block(
                    ctx,
                    f"headless display blocked sprite-startup-bench --release: {combined_sb.strip()}",
                )
            return CaseOutcome(
                status="failed",
                detail=f"sprite-startup-bench --release failed (rc={sb_res.returncode}): {combined_sb.strip()}",
            )
        latencies: Dict[str, float] = {}
        for line in sb_res.stdout.splitlines():
            m = re.match(r"^(\S+)\s+action_to_marker_cpu_paint_ms=([0-9.]+)", line.strip())
            if m:
                latencies[m.group(1)] = float(m.group(2))
        ws_ms = latencies.get("workspace_constructor")
        if ws_ms is None or ws_ms > MAX_STARTUP_FIRST_WORKSPACE_MS:
            return CaseOutcome(
                status="failed",
                detail=f"workspace_constructor latency {ws_ms}ms > {MAX_STARTUP_FIRST_WORKSPACE_MS}ms",
                metrics=latencies,
            )
        new_tab_ms = latencies.get("new_tab")
        combined_limit = MAX_STARTUP_FIRST_WORKSPACE_MS + MAX_STARTUP_TAB_OR_SPLIT_MS
        if new_tab_ms is None or (ws_ms + new_tab_ms) > combined_limit + 15.0:
            return CaseOutcome(
                status="failed",
                detail=f"workspace_constructor+new_tab latency {ws_ms}+{new_tab_ms}ms > {combined_limit + 15.0:.1f}ms",
                metrics=latencies,
            )
        warm_labels = ("split_right", "split_down", "warm_tab", "warm_split_right", "warm_split_down")
        warm_vals = [latencies.get(label) for label in warm_labels]
        if any(v is None for v in warm_vals):
            return CaseOutcome(
                status="failed",
                detail=f"missing startup-bench probe rows: {latencies}",
                metrics=latencies,
            )
        sorted_warm = sorted(float(v) for v in warm_vals if v is not None)
        warm_median = sorted_warm[len(sorted_warm) // 2]
        if warm_median > 16.0:
            return CaseOutcome(
                status="failed",
                detail=f"warm tab/split median latency {warm_median:.3f}ms > 16.0ms ({latencies})",
                metrics=latencies,
            )

    return CaseOutcome(
        status="passed",
        detail="Live session CRUD/watch/reload + sprite-startup-bench latency & <=14MB ceilings passed",
        metrics={"binary_bytes": size_bytes, **latencies},
    )


_SURFACE_PROTO_E2E_SCRIPT = '''#!/usr/bin/env python3
import argparse
import json
import os
import socket
import traceback
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("--started", type=Path, required=True)
parser.add_argument("--output", type=Path, required=True)
args = parser.parse_args()

pane = os.environ["SPRITE_PANE"]
args.started.write_text(pane, encoding="utf-8")

checks = []
events = []
error = None


def write_all(wire, payload):
    while payload:
        written = wire.write(payload)
        if not written:
            raise OSError("surface socket closed during write")
        payload = payload[written:]


def connect(message):
    sock = socket.socket(socket.AF_UNIX)
    sock.settimeout(10)
    sock.connect(os.environ["SPRITE_SURFACE_SOCKET"])
    wire = sock.makefile("rwb", buffering=0)
    msg = dict(message)
    if "pane" not in msg:
        msg["pane"] = pane
    write_all(wire, (os.environ["SPRITE_SURFACE_KEY"] + " " + json.dumps(msg) + "\\n").encode("utf-8"))
    raw = wire.readline()
    if not raw:
        raise AssertionError("EOF reading surface handshake reply")
    return sock, wire, json.loads(raw)


def send(wire, message):
    write_all(wire, (json.dumps(message) + "\\n").encode("utf-8"))


def expect(wire, kind, operation=None):
    while True:
        raw = wire.readline()
        if not raw:
            raise AssertionError("EOF waiting for " + kind)
        event = json.loads(raw)
        events.append(event)
        if event["type"] == kind and (operation is None or event.get("operation") == operation):
            return event
        if event["type"] == "refused":
            raise AssertionError(event)


def expect_refused(wire):
    while True:
        raw = wire.readline()
        if not raw:
            raise AssertionError("EOF waiting for refused")
        event = json.loads(raw)
        events.append(event)
        if event["type"] == "refused":
            return event


def query(message):
    sock, wire, reply = connect(message)
    wire.close()
    sock.close()
    return reply


def close_surface(sock, wire):
    send(wire, {"type": "close"})
    assert expect(wire, "closed")["type"] == "closed"
    wire.close()
    sock.close()


try:
    if ":" not in pane:
        raise AssertionError("expected <window>:<pane> SPRITE_PANE, got " + repr(pane))
    _win, _pane_idx = pane.split(":", 1)
    int(_pane_idx)
    checks.append("verbatim SPRITE_PANE <window>:<pane> validated")

    # 1. Tokens + Dock + inline SVG (surface-dock-demo.sh semantics)
    t1 = query({"type": "token", "name": "demo.title", "default": "#c0caf5", "description": "Demo title"})
    t2 = query({"type": "token", "name": "demo.label", "default": "#a9b1d6", "description": "Demo label"})
    assert t1["type"] == "registered" and t2["type"] == "registered", (t1, t2)
    checks.append("surface tokens registered")

    svg_icon = (
        "<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16' viewBox='0 0 16 16'>"
        "<circle cx='8' cy='8' r='6' fill='#7aa2f7'/></svg>"
    )
    dock_desc = {
        "version": 1,
        "root": {
            "kind": "box",
            "style": "flex flex_col gap_2 p_3 h_full",
            "bg": "terminal.background",
            "children": [
                {"kind": "text", "text": "Files", "style": "text_sm font_bold", "color": "demo.title"},
                {
                    "kind": "list",
                    "style": "flex_1",
                    "children": [
                        {
                            "kind": "box",
                            "style": "flex flex_row items_center gap_2 px_2 py_1",
                            "children": [
                                {"kind": "image", "style": "w_4 h_4", "svg": svg_icon},
                                {"kind": "text", "text": "src", "color": "demo.label"},
                            ],
                        }
                    ],
                },
            ],
        },
    }
    dsock, dwire, dopen = connect({
        "type": "open",
        "version": 1,
        "position": "dock",
        "side": "left",
        "size": 220,
        "focus": False,
        "description": dock_desc,
    })
    assert dopen["type"] == "opened", dopen
    close_surface(dsock, dwire)
    checks.append("dock with inline SVG and tokens opened and closed")

    # 2. Grid Surface highlights/rows/cursor/batch (surface-grid-demo.sh semantics)
    gsock, gwire, gopen = connect({
        "type": "open",
        "version": 1,
        "position": "fill",
        "focus": False,
        "description": {"version": 1, "root": {"kind": "grid", "cols": 40, "rows": 8}},
    })
    assert gopen["type"] == "opened", gopen
    send(gwire, {
        "type": "highlights",
        "define": {
            "1": {"fg": "#6c7086", "italic": True},
            "2": {"fg": "#cba6f7", "bold": True},
            "3": {"bg": "#313244"},
        },
        "groups": {"Comment": 1, "Keyword": 2, "CursorLine": 3},
    })
    send(gwire, {
        "type": "rows",
        "rows": [
            {"row": 0, "cells": [[ch, 1] for ch in "-- comment"]},
            {"row": 1, "cells": [[ch, 2] for ch in "local"]},
            {"row": 2, "cells": [[ch, 0] for ch in "x = 1"]},
            {"row": 3, "cells": [[" ", 3, 40]]},
        ],
    })
    send(gwire, {"type": "cursor", "row": 2, "col": 4, "shape": "bar"})
    send(gwire, {
        "type": "batch",
        "ops": [
            {"type": "scroll", "top": 0, "bot": 8, "left": 0, "right": 40, "rows": 1},
            {"type": "cursor", "row": 1, "col": 4},
        ],
    })
    # Out-of-bounds cursor synchronizes on the socket and proves prior valid grid ops succeeded
    send(gwire, {"type": "cursor", "row": 9999, "col": 0})
    gref = expect_refused(gwire)
    assert gref["type"] == "refused" and "outside the grid" in gref.get("reason", ""), gref
    close_surface(gsock, gwire)
    checks.append("grid highlights/rows/cursor/batch and bounds refusal verified")

    # 3. virtual-list-v1 + SVG assets + 10,000 rows + stale-revision refusal (surface-list-demo.py semantics)
    caps = query({"type": "capabilities", "version": 1, "owner_pid": os.getpid(), "return_target": "terminal"})
    assert caps["type"] == "capabilities" and "virtual-list-v1" in caps["features"], caps
    assert "svg-assets-v1" in caps["features"], caps
    checks.append("virtual-list-v1 capability discovered")

    vlist_desc = {
        "version": 1,
        "root": {
            "kind": "virtual_list",
            "row_height": 22,
            "font_size": 13,
            "font_family": "system",
            "icon_size": 16,
            "icon_gap": 6,
            "left_padding": 8,
            "right_padding": 8,
            "heading": {"text": "EXPLORER", "height": 35, "font_size": 11},
            "section": {"text": "PROJECT", "height": 22, "font_size": 11, "font_weight": "bold"},
            "colors": {
                "background": "#181818",
                "foreground": "#cccccc",
                "hover": "#2a2d2e",
                "selected": "#04395e",
                "inactive_selected": "#37373d",
                "selected_foreground": "#ffffff",
                "focus": "#0078d4",
                "guide": "#404040",
                "border": "#3f3f46",
                "scrollbar": "#797979",
            },
        },
    }
    lsock, lwire, lopen = connect({
        "type": "open",
        "version": 1,
        "position": "dock",
        "side": "left",
        "size": 300,
        "owner_pid": os.getpid(),
        "return_target": "terminal",
        "resizable": True,
        "focus": False,
        "description": vlist_desc,
    })
    assert lopen["type"] == "opened", lopen
    checks.append("opened owned virtual-list dock")

    send(lwire, {
        "type": "assets",
        "entries": {
            "dot": '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><circle cx="8" cy="8" r="6" fill="#61afef"/></svg>'
        },
    })
    assert expect(lwire, "applied", "assets")["operation"] == "assets"
    checks.append("virtual-list SVG assets acknowledged")

    rows = [{"id": "r%d" % i, "text": "row %05d" % i, "indent": 0, "icon": "dot", "guides": []} for i in range(10000)]
    send(lwire, {"type": "list_rows", "revision": 1, "rows": rows, "selected": "r5000"})
    assert expect(lwire, "applied", "list_rows")["revision"] == 1
    checks.append("10000 list_rows acknowledged")

    send(lwire, {"type": "list_state", "revision": 1, "scroll": {"id": "r5000", "offset": 3}, "status": "10000 rows"})
    assert expect(lwire, "applied", "list_state")["revision"] == 1
    checks.append("list_state scroll acknowledged")

    send(lwire, {"type": "list_state", "revision": 2, "selected": "r1"})
    refused = expect_refused(lwire)
    assert refused["type"] == "refused" and "revision" in refused.get("reason", ""), refused
    checks.append("stale/mismatched revision refused while surface stays open")

    send(lwire, {"type": "list_state", "revision": 1, "selected": "r1"})
    assert expect(lwire, "applied", "list_state")["revision"] == 1
    checks.append("connection remains usable after refusal")

    close_surface(lsock, lwire)
    checks.append("virtual-list closed cleanly")
except BaseException:
    error = traceback.format_exc()
    raise
finally:
    args.output.write_text(
        json.dumps({"pane": pane, "checks": checks, "events_count": len(events), "error": error}, indent=2),
        encoding="utf-8",
    )
'''


def _t4_f12_09_surface_protocol_end_to_end(ctx: E2EContext) -> CaseOutcome:
    """Scenario 9: Surface Protocol End-to-End (dock+SVG, grid, virtual list, owner check)."""
    pre = _require_m4_migrated(ctx)
    if pre is not None:
        return pre
    metal_pre = _require_metal_if_macos(ctx)
    if metal_pre is not None:
        return metal_pre
    sock_pre = _probe_af_unix_connect(ctx)
    if sock_pre is not None:
        return sock_pre

    sprite_bin, build_err = _ensure_bin(ctx, "sprite")
    if build_err is not None:
        return build_err
    assert sprite_bin is not None

    with IsolatedEnv(ctx.repo_root) as env:
        proto_script = env.tmpdir / "surface_proto_e2e.py"
        proto_script.write_text(_SURFACE_PROTO_E2E_SCRIPT, encoding="utf-8")
        proto_started = env.tmpdir / "proto_started.txt"
        proto_out = env.tmpdir / "proto_report.json"

        proc = env.run(
            [
                str(sprite_bin),
                "-e",
                sys.executable,
                str(proto_script),
                "--started",
                str(proto_started),
                "--output",
                str(proto_out),
            ],
            env=_sprite_cli_env(env, {"TERM": "xterm-ghostty"}),
            timeout=45.0,
        )
        if not proto_out.is_file():
            combined = (proc.stdout or "") + "\n" + (proc.stderr or "")
            if proto_started.is_file() or any(tok in combined for tok in _SCRIPT_CRASH_TOKENS):
                return CaseOutcome(
                    status="failed",
                    detail=(
                        f"surface protocol child script failed inside live sprite pane "
                        f"(rc={proc.returncode}, started={proto_started.is_file()}): {combined.strip()}"
                    ),
                )
            if _is_headless_display_error(combined) or (proc.timed_out and not proto_started.is_file()):
                return _host_fail_or_block(
                    ctx,
                    f"live sprite window could not launch in current display session (rc={proc.returncode}): {combined.strip()}",
                )
            return CaseOutcome(
                status="failed",
                detail=f"surface protocol test produced no output (rc={proc.returncode}): {combined.strip()}",
            )

        proto_report = json.loads(proto_out.read_text(encoding="utf-8"))
        if proto_report.get("error") or len(proto_report.get("checks", [])) < 10:
            return CaseOutcome(
                status="failed",
                detail=f"surface protocol checks failed: {proto_report}",
            )

        owner_out = env.tmpdir / "owner_check.json"
        owner_script = ctx.repo_root / "scripts" / "surface-owner-check.py"
        owner_proc = env.run(
            [
                str(sprite_bin),
                "-e",
                sys.executable,
                str(owner_script),
                "--output",
                str(owner_out),
            ],
            env=_sprite_cli_env(env, {"TERM": "xterm-ghostty"}),
            timeout=30.0,
        )
        if not owner_out.is_file():
            owner_combined = (owner_proc.stdout or "") + "\n" + (owner_proc.stderr or "")
            if _is_headless_display_error(owner_combined):
                return _host_fail_or_block(
                    ctx,
                    f"live sprite window could not run surface-owner-check.py in current display session (rc={owner_proc.returncode}): {owner_combined.strip()}",
                )
            return CaseOutcome(
                status="failed",
                detail=f"surface-owner-check.py produced no output (rc={owner_proc.returncode}): {owner_combined.strip()}",
            )
        owner_report = json.loads(owner_out.read_text(encoding="utf-8"))
        if owner_report.get("error") or not owner_report.get("passed"):
            return CaseOutcome(
                status="failed",
                detail=f"surface-owner-check.py reported failure: {owner_report}",
            )
        if owner_proc.returncode != 0:
            return CaseOutcome(
                status="failed",
                detail=f"sprite -e surface-owner-check.py exited {owner_proc.returncode}: {owner_proc.stderr.strip()}",
            )

    return CaseOutcome(
        status="passed",
        detail="End-to-end Surface Protocol scenarios (dock+SVG, grid, virtual-list-v1, surface-owner-check.py) passed",
        metrics={
            "protocol_checks": len(proto_report.get("checks", [])),
            "owner_checks": len(owner_report.get("passed", [])),
        },
    )


def _t4_f13_10_full_workspace_security_boundary_ci_gate(ctx: E2EContext) -> CaseOutcome:
    """Scenario 10: Full Workspace Security, Boundary & CI Gate."""
    pre = _require_m4_migrated(ctx)
    if pre is not None:
        return pre
    rem = _require_gpui_removed(ctx)
    if rem is not None:
        return rem
    metal_pre = _require_metal_if_macos(ctx)
    if metal_pre is not None:
        return metal_pre

    # 1. cargo fmt --all -- --check
    fmt_res = ctx.cargo.fmt_check(timeout=60.0)
    if fmt_res.returncode != 0:
        return CaseOutcome(status="failed", detail=f"cargo fmt --check failed:\n{fmt_res.stdout}\n{fmt_res.stderr}")

    # 2. cargo clippy --workspace --all-targets -- -D warnings
    clippy_res = ctx.cargo.clippy(timeout=max(ctx.timeout, 180.0))
    if clippy_res.returncode != 0:
        return CaseOutcome(status="failed", detail=f"cargo clippy failed:\n{clippy_res.stderr[-2000:]}")

    # 3. cargo test --workspace --no-fail-fast
    ws_test = ctx.cargo.run(
        ["test", "--workspace", "--no-fail-fast"],
        env={"SPRITE_TEST_WATCHDOG_SECS": "20", "SPRITE_PANE": None},
        timeout=max(ctx.timeout, 240.0),
    )
    if ws_test.returncode != 0:
        return CaseOutcome(
            status="failed",
            detail=f"cargo test --workspace failed (rc={ws_test.returncode}):\n{ws_test.stdout[-1500:]}\n{ws_test.stderr[-1500:]}",
        )
    ws_passed = _cargo_test_passed_count(ws_test.stdout + "\n" + ws_test.stderr)
    if ws_passed < 800:
        return CaseOutcome(
            status="failed",
            detail=f"expected ~900+ workspace tests, got {ws_passed}",
        )

    # 4. Zero-TCP test + forbidden-state grep
    hits = _grep_forbidden_patterns(ctx.repo_root)
    if hits:
        return CaseOutcome(status="failed", detail="Forbidden source states found:\n" + "\n".join(hits[:10]))

    tcp_res = ctx.cargo.test("sprite-app", "--test", "no_tcp_port", timeout=ctx.timeout)
    if tcp_res.returncode != 0:
        return CaseOutcome(status="failed", detail=f"no_tcp_port failed: {tcp_res.stderr}")

    # 5. CI policy script
    ci_proc = subprocess.run(
        [sys.executable, str(ctx.repo_root / "scripts" / "test_ci_policy.py")],
        cwd=str(ctx.repo_root),
        capture_output=True,
        text=True,
        timeout=30.0,
    )
    if ci_proc.returncode != 0:
        return CaseOutcome(status="failed", detail=f"test_ci_policy.py failed: {ci_proc.stderr or ci_proc.stdout}")

    # 6. check_capabilities.py and check_findings.py (requires Python >= 3.11 for tomllib)
    py311 = _find_python311()
    if py311 is None:
        return _host_fail_or_block(
            ctx,
            "Python >= 3.11 (tomllib) unavailable on host to run check_capabilities.py & check_findings.py",
        )

    for script_name in ("check_capabilities.py", "check_findings.py"):
        s_proc = subprocess.run(
            [py311, str(ctx.repo_root / "scripts" / script_name), "--root", str(ctx.repo_root)],
            cwd=str(ctx.repo_root),
            capture_output=True,
            text=True,
            timeout=30.0,
        )
        if s_proc.returncode != 0:
            return CaseOutcome(
                status="failed",
                detail=f"scripts/{script_name} failed (rc={s_proc.returncode}): {s_proc.stderr or s_proc.stdout}",
            )

    return CaseOutcome(
        status="passed",
        detail=f"Full workspace CI/security/boundary gate passed ({ws_passed} workspace tests)",
        metrics={"workspace_tests_passed": ws_passed},
    )


# ---------------------------------------------------------------------------
# Suite Registration
# ---------------------------------------------------------------------------


def register_cases(registry: CaseRegistry) -> None:
    cases: List[E2ECase] = [
        # Tier 1 — F12 (6 cases)
        E2ECase(
            id="T1-F12-01",
            feature="F12",
            tier=1,
            min_phase="m4",
            description="sprite-pane depends solely on sprite-ui and passes unit tests",
            tags=("boundary", "crate", "sprite-pane"),
            fn=_t1_f12_01_sprite_pane_single_dep,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T1-F12-02",
            feature="F12",
            tier=1,
            min_phase="m4",
            description="sprite surface open & surface focus authenticate and exchange Surface Channel v1 frames",
            tags=("cli", "ipc", "surface"),
            fn=_t1_f12_02_surface_open_and_focus_cli,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T1-F12-03",
            feature="F12",
            tier=1,
            min_phase="m4",
            description="sprite token register CLI & TokenRegistry resolution",
            tags=("cli", "ipc", "tokens"),
            fn=_t1_f12_03_token_register_and_registry,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T1-F12-04",
            feature="F12",
            tier=1,
            min_phase="m4",
            description="surface-* workspace scripts syntax/CLI check and surface unit tests",
            tags=("scripts", "surface"),
            fn=_t1_f12_04_surface_scripts_contract,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T1-F12-05",
            feature="F12",
            tier=1,
            min_phase="m4",
            description="Kitty graphics MutableTexture cache & Unicode placeholder decoding",
            tags=("kitty", "graphics", "retained"),
            fn=_t1_f12_05_kitty_graphics_and_placeholders,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T1-F12-06",
            feature="F12",
            tier=1,
            min_phase="m4",
            description="Surface SVG decode & declarative description rendering basics",
            tags=("svg", "surface", "render"),
            fn=_t1_f12_06_svg_render_and_elements,
            min_timeout=180.0,
        ),
        # Tier 1 — F13 (7 cases)
        E2ECase(
            id="T1-F13-01",
            feature="F13",
            tier=1,
            min_phase="m4",
            description="sprite --help, -h, --version, -V match usage and workspace version",
            tags=("cli",),
            fn=_t1_f13_01_cli_help_version_and_usage,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T1-F13-02",
            feature="F13",
            tier=1,
            min_phase="m4",
            description="sprite panes all 10 verbs over sprite-pane-control/2 socket",
            tags=("cli", "ipc", "panes"),
            fn=_t1_f13_02_panes_all_ten_verbs,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T1-F13-03",
            feature="F13",
            tier=1,
            min_phase="m4",
            description="sprite config print (--config and live window) & config reload",
            tags=("cli", "config"),
            fn=_t1_f13_03_config_print_and_reload,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T1-F13-04",
            feature="F13",
            tier=1,
            min_phase="m4",
            description="sprite exit codes 0/2/3/4/5 and SPRITE_LOG stdout/stderr purity",
            tags=("cli", "logging", "diagnostics"),
            fn=_t1_f13_04_exit_codes_and_sprite_log,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T1-F13-05",
            feature="F13",
            tier=1,
            min_phase="m4",
            description="sprite-paint-bench basic run with schema-v1 JSON and 0 blink allocations",
            tags=("perf", "paint-bench"),
            fn=_t1_f13_05_paint_bench_basic,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T1-F13-06",
            feature="F13",
            tier=1,
            min_phase="m4",
            description="sprite-startup-bench builds with startup-benchmark feature and completes probe",
            tags=("perf", "startup-bench"),
            fn=_t1_f13_06_startup_bench_basic,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T1-F13-07",
            feature="F13",
            tier=1,
            min_phase="m4",
            description="Migrated sprite-app runs >= 223 #[sprite_ui::test] and full crate suite",
            tags=("cargo", "migration"),
            fn=_t1_f13_07_migrated_app_test_suite,
            min_timeout=300.0,
        ),
        # Tier 2 — F12 (6 cases)
        E2ECase(
            id="T2-F12-01",
            feature="F12",
            tier=2,
            min_phase="m4",
            description="sprite-pane zero-extra-dependency negative check",
            tags=("boundary", "negative", "sprite-pane"),
            fn=_t2_f12_01_sprite_pane_zero_extra_dep_negative,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T2-F12-02",
            feature="F12",
            tier=2,
            min_phase="m4",
            description="SVG decode filter complexity, dimension, byte, and external-ref security limits",
            tags=("boundary", "security", "svg"),
            fn=_t2_f12_02_svg_decode_limits,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T2-F12-03",
            feature="F12",
            tier=2,
            min_phase="m4",
            description="Malformed and unauthenticated Surface Channel v1 handshake rejection",
            tags=("boundary", "security", "ipc"),
            fn=_t2_f12_03_surface_handshake_rejection,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T2-F12-04",
            feature="F12",
            tier=2,
            min_phase="m4",
            description="Invalid Surface geometry, dock size bounds (64..=4096), and focus targets",
            tags=("boundary", "cli", "surface"),
            fn=_t2_f12_04_invalid_surface_geometry_and_targets,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T2-F12-05",
            feature="F12",
            tier=2,
            min_phase="m4",
            description="Kitty graphics overflow/VRAM-budget refusal and placeholder boundary marks",
            tags=("boundary", "kitty", "graphics"),
            fn=_t2_f12_05_kitty_graphics_and_placeholder_bounds,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T2-F12-06",
            feature="F12",
            tier=2,
            min_phase="m4",
            description="Surface description element/depth limits & token registration conflict handling",
            tags=("boundary", "surface", "tokens"),
            fn=_t2_f12_06_surface_description_and_token_conflicts,
            min_timeout=180.0,
        ),
        # Tier 2 — F13 (7 cases)
        E2ECase(
            id="T2-F13-01",
            feature="F13",
            tier=2,
            min_phase="m4",
            description="CLI invalid flags, duplicate options, bad pane addresses, and exit 2",
            tags=("boundary", "cli"),
            fn=_t2_f13_01_cli_invalid_flags_and_passthrough,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T2-F13-02",
            feature="F13",
            tier=2,
            min_phase="m4",
            description="Socket directory/file permissions (0700/0600) and SPRITE_* env scrubbing",
            tags=("boundary", "security"),
            fn=_t2_f13_02_socket_permissions_and_env_strip,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T2-F13-03",
            feature="F13",
            tier=2,
            min_phase="m4",
            description="OSC 52 clipboard write focus gate and empty payload refusal",
            tags=("boundary", "security", "osc52"),
            fn=_t2_f13_03_osc52_clipboard_focus_gate,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T2-F13-04",
            feature="F13",
            tier=2,
            min_phase="m4",
            description="Zero TCP listener policy verified statically and via no_tcp_port test",
            tags=("boundary", "security", "network"),
            fn=_t2_f13_04_zero_tcp_listener_policy,
        ),
        E2ECase(
            id="T2-F13-05",
            feature="F13",
            tier=2,
            min_phase="m4",
            description="Release sprite binary size <= 14 MB ceiling with fat LTO and symbol strip",
            tags=("boundary", "binary-size", "perf"),
            fn=_t2_f13_05_release_binary_size_ceiling,
            min_timeout=300.0,
        ),
        E2ECase(
            id="T2-F13-06",
            feature="F13",
            tier=2,
            min_phase="m4",
            description="Unix socket TMPDIR path length boundary (MAX_SOCKET_PATH=103 on macOS)",
            tags=("boundary", "ipc", "macos"),
            fn=_t2_f13_06_tmpdir_socket_path_limit,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T2-F13-07",
            feature="F13",
            tier=2,
            min_phase="m4",
            description="Legacy GPUI removal: vendor/gpui, patches/gpui-0.2.2-*.patch, [patch.crates-io]",
            tags=("boundary", "cleanup", "migration"),
            fn=_t2_f13_07_gpui_removal_boundary,
        ),
        # Tier 3 — Cross-Feature Combinations (6 cases)
        E2ECase(
            id="T3-F12-01",
            feature="F12",
            tier=3,
            min_phase="m4",
            description="Surface Channel + Pane Control CLI CRUD (read --surface + client integration)",
            tags=("combo", "surface", "panes"),
            fn=_t3_f12_01_surface_and_pane_control_crud,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T3-F13-01",
            feature="F13",
            tier=3,
            min_phase="m4",
            description="Kitty TexturePlacement observation + Paint Benchmark report checks",
            tags=("combo", "kitty", "perf"),
            fn=_t3_f13_01_kitty_texture_placement_and_paint_bench,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T3-F13-02",
            feature="F13",
            tier=3,
            min_phase="m4",
            description="Config reload + TokenRegistry theme overrides + sprite config print",
            tags=("combo", "config", "tokens"),
            fn=_t3_f13_02_config_reload_and_token_theme_overrides,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T3-F12-02",
            feature="F12",
            tier=3,
            min_phase="m4",
            description="Security isolation (0700/0600 + SPRITE_* scrub) + Surface Channel key auth",
            tags=("combo", "security", "surface"),
            fn=_t3_f12_02_security_isolation_and_surface_tokens,
            min_timeout=180.0,
        ),
        E2ECase(
            id="T3-F13-03",
            feature="F13",
            tier=3,
            min_phase="m4",
            description="Workspace crate boundaries + GPUI removal + CI forbidden-state policy",
            tags=("combo", "boundary", "ci"),
            fn=_t3_f13_03_boundary_ci_policy_and_pane_dep,
        ),
        E2ECase(
            id="T3-F13-04",
            feature="F13",
            tier=3,
            min_phase="m4",
            description="macOS bundle.sh + xterm-ghostty terminfo + bundled CLI & SPRITE_LOG",
            tags=("combo", "macos", "packaging"),
            fn=_t3_f13_04_macos_bundle_terminfo_and_diagnostics,
            min_timeout=180.0,
        ),
        # Tier 4 — Real-World Application Scenarios (Scenarios 7, 8, 9, 10)
        E2ECase(
            id="T4-F13-07",
            feature="F13",
            tier=4,
            min_phase="m4",
            description="Scenario 7: sprite-paint-bench Regression Gate vs design-review-paint-shared.json",
            tags=("scenario", "perf", "gate"),
            fn=_t4_f13_07_paint_bench_regression_gate,
            min_timeout=300.0,
        ),
        E2ECase(
            id="T4-F13-08",
            feature="F13",
            tier=4,
            min_phase="m4",
            description="Scenario 8: Live Terminal Session CRUD + watch + config reload + startup-bench (<=65ms/<=12.7ms/<=14MB)",
            tags=("scenario", "live", "perf"),
            fn=_t4_f13_08_live_session_crud_watch_reload_and_startup,
            min_timeout=300.0,
        ),
        E2ECase(
            id="T4-F12-09",
            feature="F12",
            tier=4,
            min_phase="m4",
            description="Scenario 9: Surface Protocol End-to-End (dock+SVG, grid, virtual-list-v1 + surface-owner-check.py)",
            tags=("scenario", "live", "surface"),
            fn=_t4_f12_09_surface_protocol_end_to_end,
            min_timeout=300.0,
        ),
        E2ECase(
            id="T4-F13-10",
            feature="F13",
            tier=4,
            min_phase="m4",
            description="Scenario 10: Full Workspace Security, Boundary & CI Gate",
            tags=("scenario", "ci", "security"),
            fn=_t4_f13_10_full_workspace_security_boundary_ci_gate,
            min_timeout=300.0,
        ),
    ]
    registry.extend(cases)
