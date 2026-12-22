from __future__ import annotations

import itertools
import json
import os
import shutil
import signal
import subprocess
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Dict, List, Optional, Sequence

from .cargo import parse_toolchain_channel

IMPORT_ERROR_CODES = frozenset({"E0405", "E0412", "E0425", "E0432", "E0433", "E0463", "E0603"})
_PROBE_SEQ = itertools.count(1)


@dataclass
class DiagnosticMessage:
    level: str
    code: Optional[str]
    message: str
    rendered: str


@dataclass
class ProbeResult:
    passed: bool
    returncode: int
    stdout: str
    stderr: str
    diagnostics: List[DiagnosticMessage]
    duration_ms: float


class ProbeRunner:
    """Compiles and runs temporary external Rust consumer crates offline.

    Builds outside the workspace with an empty `[workspace]` table, `edition = "2024"`,
    a copied `Cargo.lock`, `RUSTUP_TOOLCHAIN` from `rust-toolchain.toml`, shared
    `CARGO_TARGET_DIR`, and `cargo ... --offline` (without `--locked`).
    """

    def __init__(
        self,
        repo_root: Path,
        *,
        target_dir: Optional[Path] = None,
        toolchain: Optional[str] = None,
        crate_prefix: str = "sprite_ui_probe",
        default_timeout: float = 120.0,
    ) -> None:
        self.repo_root = Path(repo_root)
        if target_dir is not None:
            self.target_dir = Path(target_dir)
        else:
            env_target = os.environ.get("CARGO_TARGET_DIR")
            if env_target and env_target.strip():
                candidate = Path(env_target.strip())
                self.target_dir = (
                    candidate if candidate.is_absolute() else (self.repo_root / candidate)
                )
            else:
                self.target_dir = self.repo_root / "target"
        self.toolchain = toolchain or self._detect_toolchain()
        self.crate_prefix = crate_prefix
        self.default_timeout = default_timeout

    def _detect_toolchain(self) -> str:
        tc_path = self.repo_root / "rust-toolchain.toml"
        if tc_path.is_file():
            channel = parse_toolchain_channel(tc_path.read_text(encoding="utf-8"))
            if channel:
                return channel
        return "1.98.1"

    def _format_manifest(
        self,
        crate_name: str,
        *,
        features: Sequence[str] = (),
        extra_deps: Optional[Dict[str, str]] = None,
    ) -> str:
        sprite_ui_path = (self.repo_root / "crates" / "sprite-ui").resolve()
        macros_path = (self.repo_root / "crates" / "sprite-ui-macros").resolve()
        if features:
            feat_items = ", ".join(json.dumps(f) for f in features)
            sprite_ui_dep = (
                f'sprite-ui = {{ path = {json.dumps(str(sprite_ui_path))}, '
                f'features = [{feat_items}] }}'
            )
        else:
            sprite_ui_dep = f'sprite-ui = {{ path = {json.dumps(str(sprite_ui_path))} }}'
        macros_dep = f'sprite-ui-macros = {{ path = {json.dumps(str(macros_path))} }}'

        lines = [
            "[workspace]",
            "",
            "[package]",
            f"name = {json.dumps(crate_name)}",
            'version = "0.1.0"',
            'edition = "2024"',
            "",
            "[dependencies]",
            sprite_ui_dep,
            macros_dep,
        ]
        if extra_deps:
            for dep_name, dep_spec in extra_deps.items():
                lines.append(f"{dep_name} = {dep_spec}")
        lines.append("")
        return "\n".join(lines)

    def _probe_env(self) -> Dict[str, str]:
        env = os.environ.copy()
        env["CARGO_TARGET_DIR"] = str(self.target_dir)
        env["RUSTUP_TOOLCHAIN"] = self.toolchain
        return env

    def _exec_cargo(
        self,
        probe_dir: Path,
        args: Sequence[str],
        *,
        timeout: float,
    ) -> tuple:
        started = time.monotonic()
        proc = subprocess.Popen(
            ["cargo", *args],
            cwd=str(probe_dir),
            env=self._probe_env(),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )
        try:
            stdout, stderr = proc.communicate(timeout=timeout)
            elapsed = (time.monotonic() - started) * 1000.0
            rc = proc.returncode if proc.returncode is not None else 0
            return rc, stdout or "", stderr or "", elapsed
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
            return -signal.SIGKILL, stdout or "", (stderr or "") + "\n[ProbeRunner timed out]", elapsed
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

    def _prepare_crate(
        self,
        probe_dir: Path,
        rust_source: str,
        *,
        features: Sequence[str] = (),
        extra_deps: Optional[Dict[str, str]] = None,
    ) -> None:
        crate_name = f"{self.crate_prefix}_{os.getpid()}_{next(_PROBE_SEQ)}"
        lock_src = self.repo_root / "Cargo.lock"
        if lock_src.is_file():
            shutil.copy2(lock_src, probe_dir / "Cargo.lock")
        tc_src = self.repo_root / "rust-toolchain.toml"
        if tc_src.is_file():
            shutil.copy2(tc_src, probe_dir / "rust-toolchain.toml")

        manifest = self._format_manifest(crate_name, features=features, extra_deps=extra_deps)
        (probe_dir / "Cargo.toml").write_text(manifest, encoding="utf-8")
        src_dir = probe_dir / "src"
        src_dir.mkdir(parents=True, exist_ok=True)
        (src_dir / "lib.rs").write_text(rust_source, encoding="utf-8")

    @staticmethod
    def _parse_diagnostics(stdout: str) -> List[DiagnosticMessage]:
        diagnostics: List[DiagnosticMessage] = []
        for line in stdout.splitlines():
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                obj = json.loads(line)
            except json.JSONDecodeError:
                continue
            if obj.get("reason") != "compiler-message":
                continue
            msg = obj.get("message") or {}
            level = msg.get("level") or ""
            if level != "error":
                continue
            code_obj = msg.get("code")
            code = code_obj.get("code") if isinstance(code_obj, dict) else None
            diagnostics.append(
                DiagnosticMessage(
                    level=level,
                    code=code,
                    message=msg.get("message") or "",
                    rendered=msg.get("rendered") or "",
                )
            )
        return diagnostics

    def run_test(
        self,
        rust_source: str,
        *,
        features: Sequence[str] = (),
        extra_deps: Optional[Dict[str, str]] = None,
        timeout: Optional[float] = None,
    ) -> ProbeResult:
        effective_timeout = self.default_timeout if timeout is None else timeout
        with tempfile.TemporaryDirectory(prefix="sp-probe-", dir="/tmp") as tmp_dir:
            probe_dir = Path(tmp_dir)
            self._prepare_crate(probe_dir, rust_source, features=features, extra_deps=extra_deps)
            rc, stdout, stderr, elapsed = self._exec_cargo(
                probe_dir,
                ["test", "--offline"],
                timeout=effective_timeout,
            )
            return ProbeResult(
                passed=(rc == 0),
                returncode=rc,
                stdout=stdout,
                stderr=stderr,
                diagnostics=[],
                duration_ms=elapsed,
            )

    def check_compile_fail(
        self,
        rust_source: str,
        *,
        expected_codes: Sequence[str] = (),
        expected_substrings: Sequence[str] = (),
        forbid_import_errors: bool = True,
        features: Sequence[str] = (),
        extra_deps: Optional[Dict[str, str]] = None,
        timeout: Optional[float] = None,
    ) -> ProbeResult:
        effective_timeout = self.default_timeout if timeout is None else timeout
        with tempfile.TemporaryDirectory(prefix="sp-probe-cf-", dir="/tmp") as tmp_dir:
            probe_dir = Path(tmp_dir)
            self._prepare_crate(probe_dir, rust_source, features=features, extra_deps=extra_deps)
            rc, stdout, stderr, elapsed = self._exec_cargo(
                probe_dir,
                ["check", "--tests", "--offline", "--message-format=json"],
                timeout=effective_timeout,
            )
            diagnostics = self._parse_diagnostics(stdout)

            if rc == 0 or not diagnostics:
                return ProbeResult(
                    passed=False,
                    returncode=rc,
                    stdout=stdout,
                    stderr=stderr,
                    diagnostics=diagnostics,
                    duration_ms=elapsed,
                )

            observed_codes = {d.code for d in diagnostics if d.code is not None}
            expected_code_set = set(expected_codes)
            if forbid_import_errors:
                unexpected_imports = (observed_codes & IMPORT_ERROR_CODES) - expected_code_set
                if unexpected_imports:
                    return ProbeResult(
                        passed=False,
                        returncode=rc,
                        stdout=stdout,
                        stderr=stderr,
                        diagnostics=diagnostics,
                        duration_ms=elapsed,
                    )

            for code in expected_codes:
                if code not in observed_codes:
                    return ProbeResult(
                        passed=False,
                        returncode=rc,
                        stdout=stdout,
                        stderr=stderr,
                        diagnostics=diagnostics,
                        duration_ms=elapsed,
                    )

            combined_text = "\n".join(f"{d.message}\n{d.rendered}" for d in diagnostics)
            for sub in expected_substrings:
                if sub not in combined_text:
                    return ProbeResult(
                        passed=False,
                        returncode=rc,
                        stdout=stdout,
                        stderr=stderr,
                        diagnostics=diagnostics,
                        duration_ms=elapsed,
                    )

            return ProbeResult(
                passed=True,
                returncode=rc,
                stdout=stdout,
                stderr=stderr,
                diagnostics=diagnostics,
                duration_ms=elapsed,
            )
