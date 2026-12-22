from __future__ import annotations

import fcntl
import itertools
import json
import os
import pty
import re
import select
import signal
import socket
import struct
import subprocess
import termios
import time
from pathlib import Path
from typing import Any, Dict, Mapping, Optional, Pattern, Sequence, Union

PANE_CONTROL_PROTOCOL = "sprite-pane-control/2"
MAX_REQUEST_BYTES = 8192
MAX_REQUEST_ID_BYTES = 64
DEFAULT_SURFACE_TIMEOUT = 5.0
_REQ_SEQ = itertools.count(1)


class IpcError(Exception):
    """Base error for Sprite E2E IPC clients."""


class IpcProtocolError(IpcError, ValueError):
    """Raised when an IPC message violates pre-send protocol bounds."""


class SurfaceError(IpcError):
    """Raised for Surface Channel configuration or protocol errors."""


class SurfaceRefusedError(SurfaceError):
    """Raised when the Surface Channel server responds with `type == "refused"`."""

    def __init__(self, event: Dict[str, Any]) -> None:
        self.event = event
        super().__init__(f"Surface request refused: {event!r}")


class _LineSocketBase:
    """Line-delimited Unix domain socket client without buffered `makefile()` quirks."""

    def __init__(self, socket_path: Path, *, timeout: float = 5.0) -> None:
        self.socket_path = Path(socket_path)
        self.timeout = timeout
        self._sock: Optional[socket.socket] = None
        self._buf = bytearray()

    def attach_socket(self, sock: socket.socket) -> None:
        self.close()
        sock.settimeout(self.timeout)
        self._sock = sock
        self._buf.clear()

    def connect(self, timeout: Optional[float] = None) -> None:
        self.close()
        eff_timeout = self.timeout if timeout is None else timeout
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(eff_timeout)
        try:
            sock.connect(str(self.socket_path))
        except Exception:
            sock.close()
            raise
        self._sock = sock
        self._buf.clear()

    def close(self) -> None:
        if self._sock is not None:
            try:
                self._sock.close()
            except OSError:
                pass
            self._sock = None
        self._buf.clear()

    def __enter__(self) -> Any:
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()

    def _require_sock(self) -> socket.socket:
        if self._sock is None:
            raise IpcError("Socket is not connected")
        return self._sock

    def _write_all(self, data: bytes, timeout: Optional[float] = None) -> None:
        sock = self._require_sock()
        eff_timeout = self.timeout if timeout is None else timeout
        sock.settimeout(eff_timeout)
        try:
            sock.sendall(data)
        except (socket.timeout, TimeoutError) as exc:
            raise TimeoutError(f"Timed out writing to {self.socket_path}") from exc

    def _read_line(self, timeout: Optional[float] = None) -> Optional[str]:
        sock = self._require_sock()
        eff_timeout = self.timeout if timeout is None else timeout
        deadline = None if eff_timeout is None else (time.monotonic() + eff_timeout)

        while True:
            nl = self._buf.find(b"\n")
            if nl != -1:
                raw = bytes(self._buf[:nl])
                del self._buf[: nl + 1]
                return raw.decode("utf-8", errors="replace")

            if deadline is not None:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError(f"Timed out reading line from {self.socket_path}")
                sock.settimeout(remaining)
            else:
                sock.settimeout(None)

            try:
                chunk = sock.recv(65536)
            except (socket.timeout, TimeoutError) as exc:
                raise TimeoutError(f"Timed out reading line from {self.socket_path}") from exc

            if not chunk:
                if self._buf:
                    raw = bytes(self._buf)
                    self._buf.clear()
                    return raw.decode("utf-8", errors="replace")
                return None
            self._buf.extend(chunk)


class PaneControlClient(_LineSocketBase):
    """Client for `sprite-pane-control/2` window control Unix sockets."""

    def __init__(
        self,
        socket_path: Path,
        window: str,
        *,
        timeout: float = 5.0,
    ) -> None:
        super().__init__(socket_path, timeout=timeout)
        self.window = window

    @staticmethod
    def socket_path_for(runtime_dir: Path, window: str) -> Path:
        return Path(runtime_dir) / f"window-{window}.sock"

    @staticmethod
    def _encode_request(
        payload: Dict[str, Any],
        req_id: str,
        *,
        validate_envelope: bool = True,
    ) -> bytes:
        if validate_envelope:
            req_id_bytes = len(req_id.encode("utf-8"))
            if req_id_bytes > MAX_REQUEST_ID_BYTES:
                raise IpcProtocolError(
                    f"PaneControl request id exceeds {MAX_REQUEST_ID_BYTES} UTF-8 bytes "
                    f"(got {req_id_bytes})"
                )
        body = json.dumps(payload)
        if validate_envelope and "\n" in body:
            raise IpcProtocolError("PaneControl request contains an unencoded newline")
        line = (body + "\n").encode("utf-8")
        if validate_envelope and len(line) > MAX_REQUEST_BYTES:
            raise IpcProtocolError(
                f"PaneControl request exceeds {MAX_REQUEST_BYTES} bytes (got {len(line)})"
            )
        return line

    def request(
        self,
        operation: Dict[str, Any],
        *,
        request_id: Optional[str] = None,
        keep_open: bool = False,
        timeout: Optional[float] = None,
        validate_envelope: bool = True,
    ) -> Dict[str, Any]:
        req_id = f"req-{next(_REQ_SEQ)}" if request_id is None else request_id
        payload: Dict[str, Any] = {
            "protocol": PANE_CONTROL_PROTOCOL,
            "id": req_id,
            "window": self.window,
            "operation": operation,
        }
        if keep_open:
            payload["keep_open"] = True
        line = self._encode_request(payload, req_id, validate_envelope=validate_envelope)
        if self._sock is None:
            self.connect(timeout=timeout)
        self._write_all(line, timeout=timeout)
        reply = self._read_line(timeout=timeout)
        if reply is None:
            self.close()
            raise EOFError(f"EOF waiting for PaneControl reply on {self.socket_path}")
        if not keep_open:
            self.close()
        return json.loads(reply)

    def watch(
        self,
        panes: Optional[Sequence[str]] = None,
        *,
        request_id: Optional[str] = None,
        timeout: Optional[float] = None,
        validate_envelope: bool = True,
    ) -> Dict[str, Any]:
        op: Dict[str, Any] = {"op": "watch"}
        if panes is not None:
            op["panes"] = list(panes)
        req_id = f"watch-{next(_REQ_SEQ)}" if request_id is None else request_id
        payload = {
            "protocol": PANE_CONTROL_PROTOCOL,
            "id": req_id,
            "window": self.window,
            "operation": op,
        }
        line = self._encode_request(payload, req_id, validate_envelope=validate_envelope)
        if self._sock is None:
            self.connect(timeout=timeout)
        self._write_all(line, timeout=timeout)
        ack = self._read_line(timeout=timeout)
        if ack is None:
            self.close()
            raise EOFError(f"EOF waiting for watch ack on {self.socket_path}")
        return json.loads(ack)

    def read_event(self, timeout: Optional[float] = None) -> Optional[Dict[str, Any]]:
        line = self._read_line(timeout=timeout)
        if line is None:
            return None
        return json.loads(line)

    def send_raw(
        self,
        payload: Union[str, bytes],
        *,
        append_newline: bool = True,
        read_reply: bool = True,
        timeout: Optional[float] = None,
    ) -> Optional[str]:
        if self._sock is None:
            self.connect(timeout=timeout)
        data = payload.encode("utf-8") if isinstance(payload, str) else payload
        if append_newline and not data.endswith(b"\n"):
            data = data + b"\n"
        self._write_all(data, timeout=timeout)
        if not read_reply:
            return None
        return self._read_line(timeout=timeout)


class SurfaceClient(_LineSocketBase):
    """Client for Surface Channel v1 (`<64-hex> <json>\\n` auth + NDJSON stream)."""

    def __init__(
        self,
        socket_path: Path,
        key_hex: str,
        pane: Optional[str] = None,
        *,
        timeout: float = DEFAULT_SURFACE_TIMEOUT,
    ) -> None:
        super().__init__(socket_path, timeout=timeout)
        self.key_hex = key_hex
        self.pane = pane

    @classmethod
    def from_env(
        cls,
        env: Optional[Mapping[str, str]] = None,
        *,
        timeout: float = DEFAULT_SURFACE_TIMEOUT,
    ) -> "SurfaceClient":
        source = os.environ if env is None else env
        socket_raw = source.get("SPRITE_SURFACE_SOCKET", "")
        key_hex = source.get("SPRITE_SURFACE_KEY", "")
        pane = source.get("SPRITE_PANE", "")
        missing = []
        if not socket_raw or not socket_raw.strip():
            missing.append("SPRITE_SURFACE_SOCKET")
        if not key_hex or not key_hex.strip():
            missing.append("SPRITE_SURFACE_KEY")
        if not pane or not pane.strip():
            missing.append("SPRITE_PANE")
        if missing:
            raise SurfaceError(
                f"Missing or empty Surface environment variable(s): {', '.join(missing)}"
            )
        return cls(Path(socket_raw), key_hex, pane=pane, timeout=timeout)

    @staticmethod
    def _encode_handshake(key_hex: str, message: Dict[str, Any]) -> bytes:
        if not key_hex or "\n" in key_hex or "\r" in key_hex or any(ch.isspace() for ch in key_hex):
            raise IpcProtocolError(
                "Surface key_hex must be non-empty and contain no newlines or whitespace"
            )
        return f"{key_hex} {json.dumps(message)}\n".encode("utf-8")

    def connect_and_send(
        self,
        first_message: Dict[str, Any],
        *,
        timeout: Optional[float] = None,
    ) -> Dict[str, Any]:
        msg = dict(first_message)
        if self.pane is not None and "pane" not in msg:
            msg["pane"] = self.pane
        auth_line = self._encode_handshake(self.key_hex, msg)
        if self._sock is None:
            self.connect(timeout=timeout)
        self._write_all(auth_line, timeout=timeout)
        reply = self._read_line(timeout=timeout)
        if reply is None:
            self.close()
            raise EOFError(f"EOF waiting for Surface handshake reply on {self.socket_path}")
        return json.loads(reply)

    def send(self, message: Dict[str, Any], *, timeout: Optional[float] = None) -> None:
        payload = (json.dumps(message) + "\n").encode("utf-8")
        self._write_all(payload, timeout=timeout)

    def read_event(self, timeout: Optional[float] = None) -> Optional[Dict[str, Any]]:
        line = self._read_line(timeout=timeout)
        if line is None:
            return None
        return json.loads(line)

    def expect_event(
        self,
        kind: str,
        *,
        operation: Optional[str] = None,
        timeout: Optional[float] = None,
        fail_on_refused: bool = True,
    ) -> Dict[str, Any]:
        eff_timeout = self.timeout if timeout is None else timeout
        deadline = None if eff_timeout is None else (time.monotonic() + eff_timeout)
        while True:
            if deadline is None:
                remaining: Optional[float] = None
            else:
                raw_remaining = deadline - time.monotonic()
                if raw_remaining <= 0.0 and b"\n" not in self._buf:
                    raise TimeoutError(f"Timed out waiting for surface event {kind!r}")
                remaining = max(0.0, raw_remaining)
            event = self.read_event(timeout=remaining)
            if event is None:
                raise EOFError(f"EOF waiting for surface event {kind!r}")
            ev_type = event.get("type")
            if ev_type == kind and (operation is None or event.get("operation") == operation):
                return event
            if fail_on_refused and ev_type == "refused":
                raise SurfaceRefusedError(event)

    def close_surface(self, *, timeout: Optional[float] = None) -> Dict[str, Any]:
        self.send({"type": "close"}, timeout=timeout)
        closed = self.expect_event("closed", timeout=timeout)
        self.close()
        return closed

    def send_raw(
        self,
        payload: Union[str, bytes],
        *,
        append_newline: bool = True,
        read_reply: bool = True,
        timeout: Optional[float] = None,
    ) -> Optional[str]:
        if self._sock is None:
            self.connect(timeout=timeout)
        data = payload.encode("utf-8") if isinstance(payload, str) else payload
        if append_newline and not data.endswith(b"\n"):
            data = data + b"\n"
        self._write_all(data, timeout=timeout)
        if not read_reply:
            return None
        return self._read_line(timeout=timeout)


class PtyHelper:
    """Non-blocking PTY process driver for VT/escape/OSC E2E testing."""

    def __init__(self) -> None:
        self._master_fd: Optional[int] = None
        self._proc: Optional[subprocess.Popen] = None
        self._buf = bytearray()

    @property
    def master_fd(self) -> int:
        if self._master_fd is None:
            raise IpcError("PTY is not open")
        return self._master_fd

    @property
    def pid(self) -> Optional[int]:
        return self._proc.pid if self._proc is not None else None

    def spawn(
        self,
        cmd: Sequence[str],
        *,
        env: Optional[Dict[str, str]] = None,
        cwd: Optional[Path] = None,
        rows: int = 24,
        cols: int = 80,
    ) -> None:
        self.close()
        master_fd, slave_fd = pty.openpty()
        try:
            fcntl.ioctl(slave_fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

            def _attach_ctty() -> None:
                fcntl.ioctl(0, termios.TIOCSCTTY, 0)

            self._proc = subprocess.Popen(
                list(cmd),
                cwd=str(cwd) if cwd is not None else None,
                env=env,
                stdin=slave_fd,
                stdout=slave_fd,
                stderr=slave_fd,
                start_new_session=True,
                preexec_fn=_attach_ctty,
                close_fds=True,
            )
            os.set_blocking(master_fd, False)
            self._master_fd = master_fd
            self._buf.clear()
        except Exception:
            os.close(master_fd)
            raise
        finally:
            try:
                os.close(slave_fd)
            except OSError:
                pass

    def resize(self, rows: int, cols: int) -> None:
        fd = self.master_fd
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    def write(self, data: Union[str, bytes], *, timeout: float = 2.0) -> int:
        fd = self.master_fd
        payload = data.encode("utf-8") if isinstance(data, str) else data
        written_total = 0
        deadline = time.monotonic() + timeout
        view = memoryview(payload)
        while written_total < len(payload):
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("Timed out writing to PTY")
            _, writable, _ = select.select([], [fd], [], remaining)
            if not writable:
                raise TimeoutError("Timed out waiting for PTY writable")
            try:
                n = os.write(fd, view[written_total:])
            except BlockingIOError:
                continue
            written_total += n
        return written_total

    def _read_chunk(self, timeout: float, max_bytes: int = 65536) -> Optional[bytes]:
        fd = self.master_fd
        if timeout > 0:
            readable, _, _ = select.select([fd], [], [], timeout)
            if not readable:
                return b""
        else:
            readable, _, _ = select.select([fd], [], [], 0.0)
            if not readable:
                return b""
        try:
            data = os.read(fd, max_bytes)
            if not data:
                return None
            return data
        except BlockingIOError:
            return b""
        except OSError:
            return None

    def read(self, timeout: float = 1.0, max_bytes: int = 65536) -> bytes:
        if self._buf:
            if len(self._buf) <= max_bytes:
                out = bytes(self._buf)
                self._buf.clear()
                return out
            out = bytes(self._buf[:max_bytes])
            del self._buf[:max_bytes]
            return out

        deadline = time.monotonic() + max(0.0, timeout)
        while True:
            remaining = max(0.0, deadline - time.monotonic())
            chunk = self._read_chunk(remaining, max_bytes=max_bytes)
            if chunk is None:
                return b""
            if chunk:
                return chunk
            if time.monotonic() >= deadline:
                return b""

    def read_until(
        self,
        pattern: Union[bytes, str, Pattern[bytes]],
        timeout: float = 5.0,
    ) -> bytes:
        if isinstance(pattern, str):
            needle: Union[bytes, Pattern[bytes]] = pattern.encode("utf-8")
        else:
            needle = pattern

        deadline = time.monotonic() + timeout
        while True:
            if isinstance(needle, bytes):
                idx = self._buf.find(needle)
                if idx != -1:
                    end = idx + len(needle)
                    out = bytes(self._buf[:end])
                    del self._buf[:end]
                    return out
            else:
                match = needle.search(bytes(self._buf))
                if match is not None:
                    end = match.end()
                    out = bytes(self._buf[:end])
                    del self._buf[:end]
                    return out

            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(
                    f"Timed out waiting for PTY pattern {pattern!r}; buffered={bytes(self._buf)!r}"
                )
            chunk = self._read_chunk(remaining)
            if chunk is None:
                raise EOFError(
                    f"PTY reached EOF before matching {pattern!r}; buffered={bytes(self._buf)!r}"
                )
            if chunk:
                self._buf.extend(chunk)

    def drain(self, quiet_secs: float = 0.1, max_secs: float = 2.0) -> bytes:
        collected = bytearray(self._buf)
        self._buf.clear()
        hard_deadline = time.monotonic() + max_secs
        quiet_deadline = min(hard_deadline, time.monotonic() + quiet_secs)
        while True:
            now = time.monotonic()
            if now >= hard_deadline or now >= quiet_deadline:
                break
            wait = min(quiet_deadline - now, hard_deadline - now)
            chunk = self._read_chunk(wait)
            if chunk is None:
                break
            if chunk:
                collected.extend(chunk)
                quiet_deadline = min(hard_deadline, time.monotonic() + quiet_secs)
        return bytes(collected)

    def wait(self, timeout: Optional[float] = None) -> int:
        if self._proc is None:
            raise IpcError("No PTY child process")
        return self._proc.wait(timeout=timeout)

    def close(self) -> None:
        if self._master_fd is not None:
            try:
                os.close(self._master_fd)
            except OSError:
                pass
            self._master_fd = None
        if self._proc is not None:
            proc = self._proc
            self._proc = None
            if proc.poll() is None:
                try:
                    os.killpg(proc.pid, signal.SIGTERM)
                except OSError:
                    pass
                deadline = time.monotonic() + 0.5
                while time.monotonic() < deadline:
                    if proc.poll() is not None:
                        break
                    time.sleep(0.02)
                if proc.poll() is None:
                    try:
                        os.killpg(proc.pid, signal.SIGKILL)
                    except OSError:
                        pass
            try:
                proc.wait(timeout=2.0)
            except subprocess.TimeoutExpired:
                pass
        self._buf.clear()

    def __enter__(self) -> "PtyHelper":
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()
