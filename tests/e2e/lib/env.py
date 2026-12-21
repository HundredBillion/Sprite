from __future__ import annotations

import itertools
import os
import shutil
import signal
import subprocess
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence

MACOS_MAX_SOCKET_PATH = 103
WINDOW_SOCKET_SUFFIX_LEN = len("/sprite/window-") + 24 + len(".sock")  # 44 bytes
SURFACE_SOCKET_SUFFIX_LEN = len("/sprite/") + 16 + len(".surface.sock")  # 37 bytes
MAX_TMPDIR_FOR_WINDOW_SOCK = MACOS_MAX_SOCKET_PATH - WINDOW_SOCKET_SUFFIX_LEN  # 59 bytes
MAX_TMPDIR_FOR_SURFACE_SOCK = MACOS_MAX_SOCKET_PATH - SURFACE_SOCKET_SUFFIX_LEN  # 66 bytes

_ENV_SEQ = itertools.count(1)


@dataclass
class ProcessResult:
    returncode: int
    stdout: str
    stderr: str
    timed_out: bool = False
    duration_ms: float = 0.0


class IsolatedEnv:
    """Isolated runtime environment for opaque-box E2E tests.

    Allocates a short root directory under `/tmp` (`<= 59` bytes) so macOS Unix
    domain sockets (`window-<24hex>.sock` and `<16hex>.surface.sock`) stay under
    `MAX_SOCKET_PATH = 103`. Scrubs all `SPRITE_*` variables by default and kills
    all tracked subprocess groups (`SIGTERM` -> grace -> `SIGKILL`) on exit.
    """

    def __init__(
        self,
        repo_root: Path,
        *,
        base_tmp: Path = Path("/tmp"),
        env_overrides: Optional[Dict[str, Optional[str]]] = None,
        keep_sprite_vars: Sequence[str] = (),
        include_terminfo: bool = True,
        watchdog_secs: Optional[int] = 20,
        sigterm_grace_secs: float = 0.5,
    ) -> None:
        self._repo_root = Path(repo_root)
        self._base_tmp = Path(base_tmp)
        self._env_overrides: Dict[str, Optional[str]] = dict(env_overrides or {})
        self._keep_sprite_vars = set(keep_sprite_vars)
        self._include_terminfo = include_terminfo
        self._watchdog_secs = watchdog_secs
        self._sigterm_grace_secs = sigterm_grace_secs

        self._root: Optional[Path] = None
        self._home: Optional[Path] = None
        self._xdg_config_home: Optional[Path] = None
        self._xdg_state_home: Optional[Path] = None
        self._procs: List[subprocess.Popen] = []
        self._pgids: List[int] = []
        self._cleaned = False

    def setup(self) -> "IsolatedEnv":
        if self._root is not None:
            return self
        seq = next(_ENV_SEQ)
        prefix = f"sp-{os.getpid()}-{seq}-"
        root_str = tempfile.mkdtemp(prefix=prefix, dir=str(self._base_tmp))
        root_bytes = len(root_str.encode("utf-8"))
        if root_bytes > MAX_TMPDIR_FOR_WINDOW_SOCK:
            shutil.rmtree(root_str, ignore_errors=True)
            raise ValueError(
                f"Isolated TMPDIR {root_str!r} is {root_bytes} bytes, exceeding "
                f"MAX_TMPDIR_FOR_WINDOW_SOCK={MAX_TMPDIR_FOR_WINDOW_SOCK}"
            )
        root = Path(root_str)
        os.chmod(root, 0o700)
        home = root / "h"
        xdg_config = root / "c"
        xdg_state = root / "s"
        home.mkdir(mode=0o700, parents=True, exist_ok=True)
        xdg_config.mkdir(mode=0o700, parents=True, exist_ok=True)
        xdg_state.mkdir(mode=0o700, parents=True, exist_ok=True)
        (xdg_config / "sprite").mkdir(mode=0o700, parents=True, exist_ok=True)

        self._root = root
        self._home = home
        self._xdg_config_home = xdg_config
        self._xdg_state_home = xdg_state
        self._cleaned = False
        return self

    def __enter__(self) -> "IsolatedEnv":
        return self.setup()

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.cleanup()

    def _require_root(self) -> Path:
        if self._root is None:
            raise RuntimeError("IsolatedEnv has not been entered/setup yet")
        return self._root

    @property
    def root(self) -> Path:
        return self._require_root()

    @property
    def tmpdir(self) -> Path:
        return self._require_root()

    @property
    def home(self) -> Path:
        self._require_root()
        assert self._home is not None
        return self._home

    @property
    def xdg_config_home(self) -> Path:
        self._require_root()
        assert self._xdg_config_home is not None
        return self._xdg_config_home

    @property
    def xdg_state_home(self) -> Path:
        self._require_root()
        assert self._xdg_state_home is not None
        return self._xdg_state_home

    @property
    def xdg_runtime_dir(self) -> Path:
        return self._require_root()

    @property
    def sprite_config_dir(self) -> Path:
        return self.xdg_config_home / "sprite"

    def build_env(self, extra: Optional[Dict[str, Optional[str]]] = None) -> Dict[str, str]:
        self._require_root()
        env = os.environ.copy()

        for key in list(env.keys()):
            if key.startswith("SPRITE_") and key not in self._keep_sprite_vars:
                del env[key]
        env.pop("NO_COLOR", None)

        env["TMPDIR"] = str(self.tmpdir)
        env["HOME"] = str(self.home)
        env["XDG_CONFIG_HOME"] = str(self.xdg_config_home)
        env["XDG_STATE_HOME"] = str(self.xdg_state_home)
        env["XDG_RUNTIME_DIR"] = str(self.xdg_runtime_dir)
        env["TMUX_TMPDIR"] = str(self.tmpdir)

        if self._include_terminfo:
            env_target: Optional[str] = None
            for src in (extra, self._env_overrides):
                if src and "CARGO_TARGET_DIR" in src:
                    env_target = src["CARGO_TARGET_DIR"]
                    break
            else:
                env_target = os.environ.get("CARGO_TARGET_DIR")
            if env_target and env_target.strip():
                target_path = Path(env_target.strip())
                if not target_path.is_absolute():
                    target_path = self._repo_root / target_path
            else:
                target_path = self._repo_root / "target"
            terminfo_dir = target_path / "terminfo"
            if terminfo_dir.is_dir():
                env["SPRITE_TERMINFO_DIR"] = str(terminfo_dir)

        if self._watchdog_secs is not None:
            env["SPRITE_TEST_WATCHDOG_SECS"] = str(self._watchdog_secs)

        for overlay in (self._env_overrides, extra):
            if not overlay:
                continue
            for key, value in overlay.items():
                if value is None:
                    env.pop(key, None)
                else:
                    env[key] = str(value)

        return env

    def write_config(self, toml_text: str, filename: str = "config.toml") -> Path:
        cfg_dir = self.sprite_config_dir
        cfg_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
        target = cfg_dir / filename
        target.write_text(toml_text, encoding="utf-8")
        return target

    def popen(
        self,
        cmd: Sequence[str],
        *,
        cwd: Optional[Path] = None,
        env: Optional[Dict[str, Optional[str]]] = None,
        stdin: Any = None,
        stdout: Any = subprocess.PIPE,
        stderr: Any = subprocess.PIPE,
        text: bool = True,
    ) -> subprocess.Popen:
        self._require_root()
        proc_env = self.build_env(env)
        proc = subprocess.Popen(
            list(cmd),
            cwd=str(cwd) if cwd is not None else str(self._repo_root),
            env=proc_env,
            stdin=stdin,
            stdout=stdout,
            stderr=stderr,
            text=text,
            start_new_session=True,
        )
        self._procs.append(proc)
        if isinstance(proc.pid, int) and proc.pid > 0 and proc.pid not in self._pgids:
            self._pgids.append(proc.pid)
        return proc

    def run(
        self,
        cmd: Sequence[str],
        *,
        cwd: Optional[Path] = None,
        env: Optional[Dict[str, Optional[str]]] = None,
        input_text: Optional[str] = None,
        timeout: float = 30.0,
    ) -> ProcessResult:
        started = time.monotonic()
        proc = self.popen(
            cmd,
            cwd=cwd,
            env=env,
            stdin=subprocess.PIPE if input_text is not None else None,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        pgid = proc.pid if isinstance(proc.pid, int) and proc.pid > 0 else None
        try:
            stdout, stderr = proc.communicate(input=input_text, timeout=timeout)
            elapsed = (time.monotonic() - started) * 1000.0
            return ProcessResult(
                returncode=proc.returncode if proc.returncode is not None else 0,
                stdout=stdout or "",
                stderr=stderr or "",
                timed_out=False,
                duration_ms=elapsed,
            )
        except subprocess.TimeoutExpired:
            if pgid is not None:
                self._kill_pgid(pgid, signal.SIGKILL)
            try:
                stdout, stderr = proc.communicate(timeout=2.0)
            except Exception:
                stdout, stderr = "", ""
                try:
                    proc.kill()
                except OSError:
                    pass
                self._close_proc_pipes(proc)
                try:
                    proc.wait(timeout=1.0)
                except Exception:
                    pass
            elapsed = (time.monotonic() - started) * 1000.0
            return ProcessResult(
                returncode=-signal.SIGKILL,
                stdout=stdout or "",
                stderr=stderr or "",
                timed_out=True,
                duration_ms=elapsed,
            )
        except BaseException:
            if pgid is not None:
                self._kill_pgid(pgid, signal.SIGKILL)
            try:
                proc.kill()
            except OSError:
                pass
            self._close_proc_pipes(proc)
            try:
                proc.wait(timeout=2.0)
            except Exception:
                pass
            raise
        finally:
            if proc.poll() is not None and proc in self._procs:
                self._procs.remove(proc)
            if pgid is not None:
                if self._pgid_exists(pgid):
                    self._terminate_pgids([pgid])
                if not self._pgid_exists(pgid) and pgid in self._pgids:
                    self._pgids.remove(pgid)

    @staticmethod
    def _pgid_exists(pgid: int) -> bool:
        if pgid <= 0:
            return False
        try:
            os.killpg(pgid, 0)
            return True
        except (ProcessLookupError, PermissionError, OSError):
            return False

    @staticmethod
    def _kill_pgid(pid: int, sig: int) -> None:
        try:
            os.killpg(pid, sig)
        except (ProcessLookupError, PermissionError, OSError):
            pass

    @staticmethod
    def _close_proc_pipes(proc: subprocess.Popen) -> None:
        for pipe in (proc.stdin, proc.stdout, proc.stderr):
            if pipe is not None:
                try:
                    pipe.close()
                except OSError:
                    pass

    def _reap_finished_procs(self) -> None:
        remaining: List[subprocess.Popen] = []
        for proc in self._procs:
            if proc.poll() is None:
                remaining.append(proc)
            else:
                self._close_proc_pipes(proc)
        self._procs = remaining

    def _terminate_pgids(self, pgids: Sequence[int]) -> None:
        live_pgids = [pgid for pgid in pgids if self._pgid_exists(pgid)]
        if not live_pgids:
            return

        for pgid in live_pgids:
            self._kill_pgid(pgid, signal.SIGTERM)

        deadline = time.monotonic() + max(0.0, self._sigterm_grace_secs)
        while time.monotonic() < deadline:
            self._reap_finished_procs()
            live_pgids = [pgid for pgid in live_pgids if self._pgid_exists(pgid)]
            if not live_pgids:
                return
            time.sleep(0.02)

        self._reap_finished_procs()
        live_pgids = [pgid for pgid in live_pgids if self._pgid_exists(pgid)]
        for pgid in live_pgids:
            self._kill_pgid(pgid, signal.SIGKILL)

        if live_pgids:
            kill_deadline = time.monotonic() + 0.5
            while time.monotonic() < kill_deadline:
                self._reap_finished_procs()
                live_pgids = [pgid for pgid in live_pgids if self._pgid_exists(pgid)]
                if not live_pgids:
                    break
                time.sleep(0.01)

    def terminate_all(self) -> None:
        self._reap_finished_procs()
        if self._pgids:
            self._terminate_pgids(self._pgids)

        for proc in list(self._procs):
            if proc.poll() is None:
                self._kill_pgid(proc.pid, signal.SIGKILL)
                try:
                    proc.kill()
                except OSError:
                    pass
            try:
                proc.wait(timeout=2.0)
            except subprocess.TimeoutExpired:
                pass
            self._close_proc_pipes(proc)

        self._procs = [proc for proc in self._procs if proc.poll() is None]
        self._pgids = [pgid for pgid in self._pgids if self._pgid_exists(pgid)]

    def cleanup(self) -> None:
        if self._cleaned:
            return
        self._cleaned = True
        try:
            self.terminate_all()
        finally:
            if self._root is not None:
                shutil.rmtree(self._root, ignore_errors=True)
