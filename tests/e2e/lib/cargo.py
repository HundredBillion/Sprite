from __future__ import annotations

import json
import os
import platform
import re
import shutil
import signal
import subprocess
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Set, Tuple


def strip_rust_comments(text: str) -> str:
    """Remove Rust `//` and nested `/* ... */` comments while preserving newlines and string/char literals."""
    out: List[str] = []
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]

        # Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
        if ch == "r" and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")):
            j = i + 1
            while j < n and text[j] == "#":
                j += 1
            if j < n and text[j] == '"':
                hashes = j - (i + 1)
                close_seq = '"' + ("#" * hashes)
                end = text.find(close_seq, j + 1)
                if end == -1:
                    out.append(text[i:])
                    break
                end += len(close_seq)
                out.append(text[i:end])
                i = end
                continue
        if (
            ch in ("b", "c")
            and i + 1 < n
            and text[i + 1] == "r"
            and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_"))
        ):
            j = i + 2
            while j < n and text[j] == "#":
                j += 1
            if j < n and text[j] == '"':
                hashes = j - (i + 2)
                close_seq = '"' + ("#" * hashes)
                end = text.find(close_seq, j + 1)
                if end == -1:
                    out.append(text[i:])
                    break
                end += len(close_seq)
                out.append(text[i:end])
                i = end
                continue

        # Standard or byte/c string literal
        if ch == '"':
            out.append(ch)
            i += 1
            while i < n:
                c = text[i]
                out.append(c)
                if c == "\\" and i + 1 < n:
                    out.append(text[i + 1])
                    i += 2
                    continue
                i += 1
                if c == '"':
                    break
            continue

        # Char literal vs lifetime ('x', '\'', '\u{...}' vs 'static)
        if ch == "'" and i + 1 < n:
            nxt = text[i + 1]
            if nxt == "\\":
                k = i + 2
                if k < n:
                    k += 1
                while k < n and text[k] not in ("'", "\n"):
                    k += 1
                if k < n and text[k] == "'":
                    out.append(text[i : k + 1])
                    i = k + 1
                    continue
            elif nxt != "'" and nxt != "\n" and i + 2 < n and text[i + 2] == "'":
                out.append(text[i : i + 3])
                i += 3
                continue

        # Line comment
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            i += 2
            while i < n and text[i] != "\n":
                i += 1
            continue

        # Nested block comment (preserve newlines)
        if ch == "/" and i + 1 < n and text[i + 1] == "*":
            depth = 1
            i += 2
            while i < n and depth > 0:
                if text[i] == "/" and i + 1 < n and text[i + 1] == "*":
                    depth += 1
                    i += 2
                elif text[i] == "*" and i + 1 < n and text[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    if text[i] == "\n":
                        out.append("\n")
                    i += 1
            continue

        out.append(ch)
        i += 1
    return "".join(out)


def _strip_toml_comments(text: str) -> str:
    """Remove TOML `#` comments while respecting quoted strings."""
    out: List[str] = []
    i = 0
    n = len(text)
    in_basic = False
    in_literal = False
    while i < n:
        ch = text[i]
        if in_basic:
            out.append(ch)
            if ch == "\\" and i + 1 < n:
                out.append(text[i + 1])
                i += 2
                continue
            if ch == '"':
                in_basic = False
        elif in_literal:
            out.append(ch)
            if ch == "'":
                in_literal = False
        else:
            if ch == '"':
                in_basic = True
                out.append(ch)
            elif ch == "'":
                in_literal = True
                out.append(ch)
            elif ch == "#":
                while i < n and text[i] != "\n":
                    i += 1
                continue
            else:
                out.append(ch)
        i += 1
    return "".join(out)


def _split_toml_sections(text: str) -> Dict[str, str]:
    """Split stripped TOML text into mapping of section header -> section body."""
    cleaned = _strip_toml_comments(text)
    sections: Dict[str, List[str]] = {"": []}
    current = ""
    for line in cleaned.splitlines():
        stripped = line.strip()
        if stripped.startswith("[") and stripped.endswith("]") and not stripped.startswith("[["):
            current = stripped[1:-1].strip()
            sections.setdefault(current, [])
        elif stripped.startswith("[[") and stripped.endswith("]]"):
            current = stripped[2:-2].strip()
            sections.setdefault(current, [])
        else:
            sections.setdefault(current, []).append(line)
    return {name: "\n".join(lines) for name, lines in sections.items()}


def parse_workspace_members(cargo_toml_text: str) -> List[str]:
    sections = _split_toml_sections(cargo_toml_text)
    ws_body = sections.get("workspace", "")
    match = re.search(r"\bmembers\s*=\s*\[(.*?)\]", ws_body, re.DOTALL)
    if not match:
        return []
    return re.findall(r'"([^"]+)"|\'([^\']+)\'', match.group(1)) and [
        a or b for a, b in re.findall(r'"([^"]+)"|\'([^\']+)\'', match.group(1))
    ]


def parse_toolchain_channel(toolchain_toml_text: str) -> Optional[str]:
    cleaned = _strip_toml_comments(toolchain_toml_text)
    match = re.search(r'^\s*channel\s*=\s*["\']([^"\']+)["\']', cleaned, re.MULTILINE)
    return match.group(1) if match else None


def parse_dependency_names(cargo_toml_text: str) -> Set[str]:
    """Extract normalized dependency crate names from Cargo.toml without tomllib."""
    sections = _split_toml_sections(cargo_toml_text)
    deps: Set[str] = set()
    dep_table = (
        r"(?:dependencies|dev-dependencies|build-dependencies|"
        r"target\s*\.\s*(?:'[^']*'|\"[^\"\\]*(?:\\.[^\"\\]*)*\"|[^.\s]+)\s*\.\s*"
        r"(?:dependencies|dev-dependencies|build-dependencies))"
    )
    dep_section_re = re.compile(rf"^{dep_table}$")
    subtable_re = re.compile(rf"^{dep_table}\s*\.\s*([A-Za-z0-9_-]+)$")
    key_eq_re = re.compile(r"^\s*([A-Za-z0-9_-]+)(?:\s*\.\s*[A-Za-z0-9_-]+)*\s*=")
    pkg_re = re.compile(r'\bpackage\s*=\s*["\']([^"\']+)["\']')

    for header, body in sections.items():
        norm_header = header.strip()
        sub_match = subtable_re.match(norm_header)
        if sub_match:
            deps.add(sub_match.group(1))
            pkg_match = pkg_re.search(body)
            if pkg_match:
                deps.add(pkg_match.group(1))
            continue

        if not dep_section_re.match(norm_header):
            continue

        # Handle multi-line inline tables by collapsing balanced braces
        buf = ""
        brace_depth = 0
        for raw_line in body.splitlines():
            line = raw_line.strip()
            if not line:
                continue
            buf = f"{buf} {line}".strip() if buf else line
            brace_depth += line.count("{") - line.count("}")
            if brace_depth <= 0:
                brace_depth = 0
                m = key_eq_re.match(buf)
                if m:
                    deps.add(m.group(1))
                    pkg_match = pkg_re.search(buf)
                    if pkg_match:
                        deps.add(pkg_match.group(1))
                buf = ""
        if buf:
            m = key_eq_re.match(buf)
            if m:
                deps.add(m.group(1))
                pkg_match = pkg_re.search(buf)
                if pkg_match:
                    deps.add(pkg_match.group(1))

    return deps


def has_gpui_patch_section(cargo_toml_text: str) -> bool:
    sections = _split_toml_sections(cargo_toml_text)
    for header, body in sections.items():
        normalized = header.replace(" ", "")
        if normalized in ("patch.crates-io", "patch.'crates-io'", 'patch."crates-io"'):
            if re.search(r"^\s*gpui\s*=", body, re.MULTILINE):
                return True
    return False


@dataclass
class CargoCommandResult:
    cmd: List[str]
    returncode: int
    stdout: str
    stderr: str
    duration_ms: float
    timed_out: bool = False


class CargoRunner:
    """Subprocess wrapper around `cargo` with `--locked --offline` defaults."""

    def __init__(
        self,
        repo_root: Path,
        *,
        locked: bool = True,
        offline: bool = True,
        default_timeout: float = 300.0,
    ) -> None:
        self.repo_root = Path(repo_root)
        self.locked = locked
        self.offline = offline
        self.default_timeout = default_timeout

    def build_command(
        self,
        args: Sequence[str],
        *,
        locked: Optional[bool] = None,
        offline: Optional[bool] = None,
    ) -> List[str]:
        use_locked = self.locked if locked is None else locked
        use_offline = self.offline if offline is None else offline

        arg_list = list(args)
        if "--" in arg_list:
            sep_idx = arg_list.index("--")
            cargo_args = arg_list[:sep_idx]
            tail_args = arg_list[sep_idx:]
        else:
            cargo_args = arg_list
            tail_args = []

        if use_locked and "--locked" not in cargo_args:
            cargo_args.append("--locked")
        if use_offline and "--offline" not in cargo_args:
            cargo_args.append("--offline")

        return ["cargo"] + cargo_args + tail_args

    def _base_env(self, overrides: Optional[Dict[str, Optional[str]]] = None) -> Dict[str, str]:
        env = os.environ.copy()
        channel = self.toolchain_channel()
        if channel and "RUSTUP_TOOLCHAIN" not in env:
            env["RUSTUP_TOOLCHAIN"] = channel
        if overrides:
            for k, v in overrides.items():
                if v is None:
                    env.pop(k, None)
                else:
                    env[k] = v
        return env

    def run(
        self,
        args: Sequence[str],
        *,
        env: Optional[Dict[str, str]] = None,
        timeout: Optional[float] = None,
        locked: Optional[bool] = None,
        offline: Optional[bool] = None,
    ) -> CargoCommandResult:
        cmd = self.build_command(args, locked=locked, offline=offline)
        effective_timeout = self.default_timeout if timeout is None else timeout
        proc_env = self._base_env(env)
        started = time.monotonic()
        proc = subprocess.Popen(
            cmd,
            cwd=str(self.repo_root),
            env=proc_env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )
        try:
            stdout, stderr = proc.communicate(timeout=effective_timeout)
            elapsed = (time.monotonic() - started) * 1000.0
            return CargoCommandResult(
                cmd=cmd,
                returncode=proc.returncode if proc.returncode is not None else 0,
                stdout=stdout or "",
                stderr=stderr or "",
                duration_ms=elapsed,
                timed_out=False,
            )
        except subprocess.TimeoutExpired:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except OSError:
                pass
            try:
                stdout, stderr = proc.communicate(timeout=2.0)
            except Exception:
                stdout, stderr = "", ""
                try:
                    proc.kill()
                except OSError:
                    pass
                for pipe in (proc.stdout, proc.stderr):
                    if pipe is not None:
                        try:
                            pipe.close()
                        except OSError:
                            pass
                try:
                    proc.wait(timeout=1.0)
                except Exception:
                    pass
            elapsed = (time.monotonic() - started) * 1000.0
            return CargoCommandResult(
                cmd=cmd,
                returncode=-signal.SIGKILL,
                stdout=stdout or "",
                stderr=stderr or "",
                duration_ms=elapsed,
                timed_out=True,
            )
        except BaseException:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except OSError:
                pass
            try:
                proc.kill()
            except OSError:
                pass
            for pipe in (proc.stdout, proc.stderr):
                if pipe is not None:
                    try:
                        pipe.close()
                    except OSError:
                        pass
            try:
                proc.wait(timeout=2.0)
            except Exception:
                pass
            raise

    def test(
        self,
        package: str,
        *extra_args: str,
        env: Optional[Dict[str, str]] = None,
        timeout: Optional[float] = None,
    ) -> CargoCommandResult:
        return self.run(["test", "-p", package, *extra_args], env=env, timeout=timeout)

    def clippy(
        self,
        target_args: Sequence[str] = ("--workspace", "--all-targets"),
        *extra_args: str,
        timeout: Optional[float] = None,
    ) -> CargoCommandResult:
        args: List[str] = ["clippy", *target_args]
        if extra_args:
            args.extend(extra_args)
        else:
            args.extend(["--", "-D", "warnings"])
        return self.run(args, timeout=timeout)

    def fmt_check(self, timeout: Optional[float] = None) -> CargoCommandResult:
        return self.run(["fmt", "--all", "--", "--check"], locked=False, offline=False, timeout=timeout)

    @staticmethod
    def _extract_artifact_executable(
        stdout: str,
        target_name: str,
        *,
        require_test_profile: bool = False,
    ) -> Optional[Path]:
        for line in stdout.splitlines():
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                continue
            if msg.get("reason") != "compiler-artifact":
                continue
            executable = msg.get("executable")
            if not executable:
                continue
            target = msg.get("target") or {}
            profile = msg.get("profile") or {}
            if require_test_profile and not profile.get("test", False):
                continue
            if target.get("name") == target_name:
                return Path(executable)
        return None

    def build_bin(
        self,
        package: str,
        bin_name: str,
        *,
        release: bool = False,
        features: Sequence[str] = (),
        timeout: Optional[float] = None,
    ) -> Path:
        args: List[str] = ["build", "-p", package, "--bin", bin_name, "--message-format=json"]
        if release:
            args.append("--release")
        if features:
            args.extend(["--features", ",".join(features)])
        res = self.run(args, timeout=timeout)
        if res.returncode != 0:
            raise RuntimeError(
                f"cargo build failed for {package}/{bin_name} (rc={res.returncode}): {res.stderr.strip()}"
            )
        exe = self._extract_artifact_executable(res.stdout, bin_name, require_test_profile=False)
        if exe is None:
            raise RuntimeError(f"No executable artifact found for {package}/{bin_name}")
        return exe

    def build_test_exe(
        self,
        package: str,
        target_args: Sequence[str],
        target_name: str,
        *,
        features: Sequence[str] = (),
        timeout: Optional[float] = None,
    ) -> Path:
        args: List[str] = [
            "test",
            "-p",
            package,
            *target_args,
            "--no-run",
            "--message-format=json",
        ]
        if features:
            args.extend(["--features", ",".join(features)])
        res = self.run(args, timeout=timeout)
        if res.returncode != 0:
            raise RuntimeError(
                f"cargo test --no-run failed for {package}/{target_name} (rc={res.returncode}): "
                f"{res.stderr.strip()}"
            )
        exe = self._extract_artifact_executable(res.stdout, target_name, require_test_profile=True)
        if exe is None:
            raise RuntimeError(f"No test executable artifact found for {package}/{target_name}")
        return exe

    def _read_root_manifest(self) -> str:
        return (self.repo_root / "Cargo.toml").read_text(encoding="utf-8")

    def workspace_members(self) -> List[str]:
        return parse_workspace_members(self._read_root_manifest())

    def has_gpui_patch(self) -> bool:
        return has_gpui_patch_section(self._read_root_manifest())

    def has_vendor_gpui(self) -> bool:
        return (self.repo_root / "vendor" / "gpui").is_dir()

    def crate_dependencies(self, crate_name: str) -> Set[str]:
        manifest = self.repo_root / "crates" / crate_name / "Cargo.toml"
        if not manifest.is_file():
            return set()
        return parse_dependency_names(manifest.read_text(encoding="utf-8"))

    def sprite_ui_examples(self) -> List[str]:
        examples_dir = self.repo_root / "crates" / "sprite-ui" / "examples"
        if not examples_dir.is_dir():
            return []
        return sorted(path.stem for path in examples_dir.glob("*.rs") if path.is_file())

    def toolchain_channel(self) -> Optional[str]:
        tc_path = self.repo_root / "rust-toolchain.toml"
        if not tc_path.is_file():
            return None
        return parse_toolchain_channel(tc_path.read_text(encoding="utf-8"))


@dataclass(frozen=True)
class CapabilityStatus:
    available: bool
    reason: str


@dataclass
class Capabilities:
    is_macos: bool
    is_linux: bool
    cargo_version: Optional[str]
    toolchain_channel: Optional[str]
    metal_toolchain: CapabilityStatus
    zig: CapabilityStatus
    terminfo_ready: bool
    vendor_gpui_present: bool
    gpui_patch_present: bool
    sprite_ui_modules: Dict[str, bool]
    sprite_ui_examples: List[str]
    sprite_pane_uses_sprite_ui: bool
    sprite_app_uses_sprite_ui: bool
    bins: Dict[str, Optional[Path]]


class CapabilityProbe:
    """Probes host toolchain, Metal availability, and progressive workspace state."""

    def __init__(self, cargo: CargoRunner) -> None:
        self._cargo = cargo
        self._cached: Optional[Capabilities] = None

    def _probe_xcrun_tool(self, tool: str) -> Tuple[Optional[str], Optional[CapabilityStatus]]:
        cmds: List[List[str]] = [
            ["xcrun", "-sdk", "macosx", "-f", tool],
            ["xcrun", "--toolchain", "com.apple.dt.toolchain.Metal", "-sdk", "macosx", "-f", tool],
        ]
        last_failure: Optional[CapabilityStatus] = None
        for cmd in cmds:
            try:
                proc = subprocess.run(
                    cmd,
                    capture_output=True,
                    text=True,
                    timeout=15.0,
                )
            except FileNotFoundError:
                return None, CapabilityStatus(False, "xcrun not found")
            except subprocess.TimeoutExpired:
                last_failure = CapabilityStatus(False, f"{' '.join(cmd)} timed out")
                continue
            except OSError as exc:
                last_failure = CapabilityStatus(False, f"xcrun failed: {exc}")
                continue

            stdout = (proc.stdout or "").strip()
            stderr = (proc.stderr or "").strip()
            if proc.returncode == 0 and stdout:
                candidate = stdout.splitlines()[-1].strip()
                if Path(candidate).exists():
                    return candidate, None

            combined = "\n".join(part for part in (stderr, stdout) if part).strip()
            if "cryptexd" in combined or "Operation not permitted" in combined:
                first_line = combined.splitlines()[0].strip()
                return None, CapabilityStatus(False, f"sandbox blocked {tool}: {first_line}")
            if combined:
                last_failure = CapabilityStatus(False, combined.splitlines()[0].strip())
            else:
                last_failure = CapabilityStatus(False, f"xcrun {tool} exited with {proc.returncode}")

        return None, (last_failure or CapabilityStatus(False, f"xcrun {tool} unavailable"))

    def check_metal_toolchain(self) -> CapabilityStatus:
        if platform.system() != "Darwin":
            return CapabilityStatus(False, "not macOS")
        metallib_path, metallib_err = self._probe_xcrun_tool("metallib")
        if metallib_err is not None:
            return metallib_err
        metal_path, metal_err = self._probe_xcrun_tool("metal")
        if metal_err is not None:
            if "sandbox blocked" in metal_err.reason or "xcrun not found" in metal_err.reason:
                return metal_err
            return CapabilityStatus(
                False,
                f"partial Metal toolchain (metallib={metallib_path}, missing metal): {metal_err.reason}",
            )
        return CapabilityStatus(True, f"metal={metal_path}; metallib={metallib_path}")

    def check_zig(self) -> CapabilityStatus:
        candidates: List[Path] = []
        which_zig = shutil.which("zig")
        if which_zig:
            candidates.append(Path(which_zig))
        local_zig = Path.home() / ".local" / "bin" / "zig"
        if local_zig not in candidates:
            candidates.append(local_zig)

        errors: List[str] = []
        for candidate in candidates:
            try:
                if not candidate.exists():
                    continue
                proc = subprocess.run(
                    [str(candidate), "version"],
                    capture_output=True,
                    text=True,
                    timeout=5.0,
                )
                if proc.returncode == 0:
                    ver = (proc.stdout or "").strip() or "available"
                    return CapabilityStatus(True, f"{candidate} ({ver})")
                err = (proc.stderr or proc.stdout or "").strip()
                errors.append(err or f"{candidate} exited {proc.returncode}")
            except PermissionError as exc:
                errors.append(f"permission denied: {exc}")
            except (OSError, subprocess.TimeoutExpired) as exc:
                errors.append(str(exc))

        if errors:
            return CapabilityStatus(False, "; ".join(errors))
        return CapabilityStatus(False, "zig not found")

    def _check_cargo_version(self) -> Optional[str]:
        try:
            env = os.environ.copy()
            channel = self._cargo.toolchain_channel()
            if channel and "RUSTUP_TOOLCHAIN" not in env:
                env["RUSTUP_TOOLCHAIN"] = channel
            proc = subprocess.run(
                ["cargo", "--version"],
                cwd=str(self._cargo.repo_root),
                env=env,
                capture_output=True,
                text=True,
                timeout=10.0,
            )
            if proc.returncode == 0:
                return (proc.stdout or "").strip() or None
        except (OSError, subprocess.TimeoutExpired):
            pass
        return None

    def _probe_sprite_ui_modules(self) -> Dict[str, bool]:
        crate_dir = self._cargo.repo_root / "crates" / "sprite-ui"
        src_dir = crate_dir / "src"
        modules: Dict[str, bool] = {
            "lib_rs": (src_dir / "lib.rs").is_file(),
            "build_rs": (crate_dir / "build.rs").is_file(),
            "examples_dir": (crate_dir / "examples").is_dir(),
        }
        if src_dir.is_dir():
            for entry in sorted(src_dir.iterdir()):
                if entry.name == "lib.rs":
                    continue
                if entry.is_dir():
                    modules[entry.name] = True
                elif entry.is_file() and entry.suffix == ".rs":
                    modules[entry.stem] = True
        return modules

    def _target_dir(self) -> Path:
        env_target = os.environ.get("CARGO_TARGET_DIR")
        if env_target and env_target.strip():
            path = Path(env_target.strip())
            if not path.is_absolute():
                path = self._cargo.repo_root / path
            return path
        return self._cargo.repo_root / "target"

    def _probe_bins(self) -> Dict[str, Optional[Path]]:
        target_dir = self._target_dir()
        bins: Dict[str, Optional[Path]] = {}
        for profile in ("debug", "release"):
            for name in ("sprite", "sprite-paint-bench", "sprite-startup-bench"):
                key = f"{profile}/{name}"
                candidate = target_dir / profile / name
                bins[key] = candidate if candidate.is_file() and os.access(candidate, os.X_OK) else None
        return bins

    def probe(self, refresh: bool = False) -> Capabilities:
        if self._cached is not None and not refresh:
            return self._cached

        sys_name = platform.system()
        pane_deps = self._cargo.crate_dependencies("sprite-pane")
        app_deps = self._cargo.crate_dependencies("sprite-app")

        terminfo_dir = self._target_dir() / "terminfo"
        caps = Capabilities(
            is_macos=(sys_name == "Darwin"),
            is_linux=(sys_name == "Linux"),
            cargo_version=self._check_cargo_version(),
            toolchain_channel=self._cargo.toolchain_channel(),
            metal_toolchain=self.check_metal_toolchain(),
            zig=self.check_zig(),
            terminfo_ready=(
                (terminfo_dir / "78" / "xterm-ghostty").is_file()
                or (terminfo_dir / "x" / "xterm-ghostty").is_file()
            ),
            vendor_gpui_present=self._cargo.has_vendor_gpui(),
            gpui_patch_present=self._cargo.has_gpui_patch(),
            sprite_ui_modules=self._probe_sprite_ui_modules(),
            sprite_ui_examples=self._cargo.sprite_ui_examples(),
            sprite_pane_uses_sprite_ui=("sprite-ui" in pane_deps and "gpui" not in pane_deps),
            sprite_app_uses_sprite_ui=("sprite-ui" in app_deps and "gpui" not in app_deps),
            bins=self._probe_bins(),
        )
        self._cached = caps
        return caps
