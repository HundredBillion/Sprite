from __future__ import annotations

import json
import os
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from typing import Any, Dict, List
from unittest import mock

_E2E_ROOT = Path(__file__).resolve().parent
_REPO_ROOT = _E2E_ROOT.parent.parent
if str(_E2E_ROOT) not in sys.path:
    sys.path.insert(0, str(_E2E_ROOT))

from lib.cargo import (
    CapabilityProbe,
    CargoRunner,
    parse_dependency_names,
    parse_workspace_members,
    strip_rust_comments,
)
from lib.env import (
    MAX_TMPDIR_FOR_SURFACE_SOCK,
    MAX_TMPDIR_FOR_WINDOW_SOCK,
    IsolatedEnv,
)
from lib.ipc import (
    MAX_REQUEST_BYTES,
    MAX_REQUEST_ID_BYTES,
    IpcError,
    IpcProtocolError,
    PaneControlClient,
    PtyHelper,
    SurfaceClient,
    SurfaceError,
    SurfaceRefusedError,
)
from lib.probe import ProbeRunner
from lib.registry import (
    VALID_FEATURES,
    CaseOutcome,
    CaseRegistry,
    E2ECase,
    E2EContext,
    RegistryError,
    discover_suites,
)
from lib.report import CaseResult, build_report, format_text_report, write_json_report
from suites.f12_f13_sprite import _verify_boundary_scripts_and_ci


def _dummy_fn(_ctx: E2EContext) -> CaseOutcome:
    return CaseOutcome(status="passed", detail="ok")


class RegistryTests(unittest.TestCase):
    def test_valid_case_and_filtering(self) -> None:
        reg = CaseRegistry()
        c1 = E2ECase(
            id="T1-F01-01",
            feature="F1",
            tier=1,
            min_phase="m0",
            description="Check workspace",
            tags=("fast", "boundary"),
            fn=_dummy_fn,
        )
        c2 = E2ECase(
            id="T2-F08-01",
            feature="F8",
            tier=2,
            min_phase="m2",
            description="Check atlas",
            tags=("gpu",),
            fn=_dummy_fn,
        )
        reg.register(c1)
        reg.register(c2)

        self.assertEqual(len(reg), 2)
        self.assertEqual(len(VALID_FEATURES), 13)
        self.assertEqual([c.id for c in reg.filter(tier=1)], ["T1-F01-01"])
        self.assertEqual([c.id for c in reg.filter(feature="F8")], ["T2-F08-01"])
        self.assertEqual([c.id for c in reg.filter(phase="m0")], ["T1-F01-01"])
        self.assertEqual([c.id for c in reg.filter(tags=("fast",))], ["T1-F01-01"])

    def test_duplicate_and_invalid_rejected(self) -> None:
        reg = CaseRegistry()
        reg.register(
            E2ECase(
                id="DUP-1",
                feature="F1",
                tier=1,
                min_phase="m0",
                description="first",
                fn=_dummy_fn,
            )
        )
        with self.assertRaises(RegistryError):
            reg.register(
                E2ECase(
                    id="DUP-1",
                    feature="F1",
                    tier=1,
                    min_phase="m0",
                    description="second",
                    fn=_dummy_fn,
                )
            )
        with self.assertRaises(RegistryError):
            CaseOutcome(status="unknown")
        with self.assertRaises(RegistryError):
            E2ECase(
                id="BAD-FEAT",
                feature="F99",
                tier=1,
                min_phase="m0",
                description="bad",
                fn=_dummy_fn,
            )
        with self.assertRaises(RegistryError):
            E2ECase(
                id="BAD-TIER",
                feature="F1",
                tier=5,
                min_phase="m0",
                description="bad",
                fn=_dummy_fn,
            )
        ok_mt = E2ECase(
            id="OK-MT",
            feature="F1",
            tier=1,
            min_phase="m0",
            description="valid min_timeout",
            fn=_dummy_fn,
            min_timeout=300,
        )
        self.assertEqual(ok_mt.min_timeout, 300.0)
        for bad_mt in (0, 0.0, -5.0, float("nan"), float("inf"), True):
            with self.assertRaises(RegistryError):
                E2ECase(
                    id="BAD-MT",
                    feature="F1",
                    tier=1,
                    min_phase="m0",
                    description="bad min_timeout",
                    fn=_dummy_fn,
                    min_timeout=bad_mt,  # type: ignore[arg-type]
                )

    def test_discover_suites_register_and_cases_list(self) -> None:
        with tempfile.TemporaryDirectory(prefix="sp-reg-", dir="/tmp") as tmp:
            suites_dir = Path(tmp)
            (suites_dir / "__init__.py").write_text("", encoding="utf-8")
            (suites_dir / "s1.py").write_text(
                "from __future__ import annotations\n"
                "from lib.registry import CaseOutcome, E2ECase\n"
                "def register_cases(registry):\n"
                "    registry.register(E2ECase('S1-1', 'F1', 1, 'm0', 'via register', fn=lambda c: CaseOutcome('passed')))\n",
                encoding="utf-8",
            )
            (suites_dir / "s2.py").write_text(
                "from __future__ import annotations\n"
                "from lib.registry import CaseOutcome, E2ECase\n"
                "CASES = [E2ECase('S2-1', 'F2', 2, 'm1', 'via CASES', fn=lambda c: CaseOutcome('passed'))]\n",
                encoding="utf-8",
            )
            reg = discover_suites(suites_dir)
            self.assertEqual([c.id for c in reg.all_cases()], ["S1-1", "S2-1"])

            (suites_dir / "s3_bad.py").write_text("X = 1\n", encoding="utf-8")
            with self.assertRaises(RegistryError):
                discover_suites(suites_dir)


class EnvTests(unittest.TestCase):
    def test_tmpdir_length_and_sprite_scrub_and_exception_cleanup(self) -> None:
        old_pane = os.environ.get("SPRITE_PANE")
        os.environ["SPRITE_PANE"] = "should-be-scrubbed"
        os.environ["SPRITE_CUSTOM_KEEP"] = "keep-me"
        captured_root: Path
        try:
            with self.assertRaises(RuntimeError):
                with IsolatedEnv(
                    _REPO_ROOT,
                    keep_sprite_vars=("SPRITE_CUSTOM_KEEP",),
                    env_overrides={"SPRITE_LOG": "sprite_app=debug"},
                ) as env:
                    captured_root = env.root
                    self.assertTrue(captured_root.is_dir())
                    self.assertLessEqual(
                        len(str(env.tmpdir).encode("utf-8")),
                        MAX_TMPDIR_FOR_WINDOW_SOCK,
                    )
                    self.assertLessEqual(
                        len(str(env.tmpdir).encode("utf-8")),
                        MAX_TMPDIR_FOR_SURFACE_SOCK,
                    )
                    built = env.build_env()
                    self.assertNotIn("SPRITE_PANE", built)
                    self.assertEqual(built["SPRITE_CUSTOM_KEEP"], "keep-me")
                    self.assertEqual(built["SPRITE_LOG"], "sprite_app=debug")
                    self.assertEqual(built["TMPDIR"], str(env.tmpdir))
                    self.assertEqual(built["HOME"], str(env.home))
                    self.assertEqual(built["XDG_CONFIG_HOME"], str(env.xdg_config_home))
                    self.assertEqual(built["XDG_STATE_HOME"], str(env.xdg_state_home))
                    self.assertEqual(built["XDG_RUNTIME_DIR"], str(env.xdg_runtime_dir))
                    cfg = env.write_config("[window]\nwidth = 800\n")
                    self.assertTrue(cfg.is_file())
                    raise RuntimeError("boom")
            self.assertFalse(captured_root.exists())
        finally:
            if old_pane is None:
                os.environ.pop("SPRITE_PANE", None)
            else:
                os.environ["SPRITE_PANE"] = old_pane
            os.environ.pop("SPRITE_CUSTOM_KEEP", None)

    def test_process_group_cleanup_kills_grandchild(self) -> None:
        grandchild_pid_file: Path
        with IsolatedEnv(_REPO_ROOT, sigterm_grace_secs=0.2) as env:
            grandchild_pid_file = env.tmpdir / "gc.pid"
            proc = env.popen(
                [
                    "/bin/sh",
                    "-c",
                    f"sleep 30 & echo $! > {grandchild_pid_file}; wait",
                ]
            )
            deadline = time.monotonic() + 3.0
            while not grandchild_pid_file.exists() or not grandchild_pid_file.read_text().strip():
                if time.monotonic() > deadline:
                    self.fail("Timed out waiting for grandchild PID file")
                time.sleep(0.02)
            parent_pid = proc.pid
            grandchild_pid = int(grandchild_pid_file.read_text().strip())

        time.sleep(0.1)
        for pid in (parent_pid, grandchild_pid):
            with self.assertRaises(ProcessLookupError):
                os.kill(pid, 0)

    def test_run_timeout(self) -> None:
        with IsolatedEnv(_REPO_ROOT) as env:
            res = env.run(["/bin/sh", "-c", "sleep 5"], timeout=0.2)
            self.assertTrue(res.timed_out)
            self.assertNotEqual(res.returncode, 0)

            fake_proc = mock.MagicMock()
            fake_proc.pid = 999999
            fake_proc.stdin = mock.MagicMock()
            fake_proc.stdout = mock.MagicMock()
            fake_proc.stderr = mock.MagicMock()
            fake_proc.communicate.side_effect = [
                subprocess.TimeoutExpired(cmd=["sleep"], timeout=0.1),
                RuntimeError("communicate fallback failed"),
            ]
            with mock.patch.object(env, "popen", return_value=fake_proc):
                fallback_res = env.run(["/bin/sh", "-c", "sleep 5"], timeout=0.1)
            self.assertTrue(fallback_res.timed_out)
            fake_proc.stdin.close.assert_called_once()
            fake_proc.stdout.close.assert_called_once()
            fake_proc.stderr.close.assert_called_once()

    def test_run_sigalrm_base_exception_kills_pgid(self) -> None:
        class _AlarmAbort(BaseException):
            pass

        def _on_alarm(_signum: int, _frame: Any) -> None:
            raise _AlarmAbort("alarm")

        with IsolatedEnv(_REPO_ROOT) as env:
            gc_pid_file = env.tmpdir / "env_gc.pid"
            prev = signal.getsignal(signal.SIGALRM)
            signal.signal(signal.SIGALRM, _on_alarm)
            signal.setitimer(signal.ITIMER_REAL, 0.25)
            try:
                with self.assertRaises(_AlarmAbort):
                    env.run(
                        [
                            "/bin/sh",
                            "-c",
                            f"trap '' TERM; sleep 30 & echo $! > {gc_pid_file}; wait",
                        ],
                        timeout=10.0,
                    )
            finally:
                signal.setitimer(signal.ITIMER_REAL, 0.0)
                signal.signal(signal.SIGALRM, prev)

            self.assertTrue(gc_pid_file.is_file())
            gc_pid = int(gc_pid_file.read_text(encoding="utf-8").strip())
            time.sleep(0.05)
            with self.assertRaises(ProcessLookupError):
                os.kill(gc_pid, 0)

    def test_orphan_sigterm_ignoring_grandchild_killed_on_early_parent_exit(self) -> None:
        popen_gc_pid: int
        with IsolatedEnv(_REPO_ROOT, sigterm_grace_secs=0.1) as env:
            proc = env.popen(
                [
                    "/bin/sh",
                    "-c",
                    "trap '' TERM; sleep 30 </dev/null >/dev/null 2>&1 & echo $!",
                ]
            )
            stdout, _ = proc.communicate(timeout=3.0)
            self.assertEqual(proc.returncode, 0)
            popen_gc_pid = int(stdout.strip())
            # Grandchild is still alive after direct child exited cleanly.
            os.kill(popen_gc_pid, 0)

        with self.assertRaises(ProcessLookupError):
            os.kill(popen_gc_pid, 0)
        self.assertEqual(env._procs, [])
        self.assertEqual(env._pgids, [])

        with IsolatedEnv(_REPO_ROOT, sigterm_grace_secs=0.1) as env:
            gc_pid_file = env.tmpdir / "run_gc.pid"
            res = env.run(
                [
                    "/bin/sh",
                    "-c",
                    f"trap '' TERM; sleep 30 </dev/null >/dev/null 2>&1 & echo $! > {gc_pid_file}",
                ],
                timeout=5.0,
            )
            self.assertEqual(res.returncode, 0)
            self.assertFalse(res.timed_out)
            run_gc_pid = int(gc_pid_file.read_text(encoding="utf-8").strip())
            with self.assertRaises(ProcessLookupError):
                os.kill(run_gc_pid, 0)
            self.assertEqual(env._procs, [])
            self.assertEqual(env._pgids, [])

    def test_build_env_terminfo_honors_cargo_target_dir(self) -> None:
        with tempfile.TemporaryDirectory(prefix="sp-ti-env-", dir="/tmp") as tmp:
            fake_repo = Path(tmp)
            default_ti = fake_repo / "target" / "terminfo" / "x" / "xterm-ghostty"
            default_ti.parent.mkdir(parents=True, exist_ok=True)
            default_ti.write_text("default", encoding="utf-8")

            rel_ti = fake_repo / "rel-target" / "terminfo" / "x" / "xterm-ghostty"
            rel_ti.parent.mkdir(parents=True, exist_ok=True)
            rel_ti.write_text("rel", encoding="utf-8")

            abs_target = fake_repo / "abs-target"
            abs_ti = abs_target / "terminfo" / "x" / "xterm-ghostty"
            abs_ti.parent.mkdir(parents=True, exist_ok=True)
            abs_ti.write_text("abs", encoding="utf-8")

            with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": "rel-target"}):
                with IsolatedEnv(fake_repo) as env:
                    self.assertEqual(
                        env.build_env()["SPRITE_TERMINFO_DIR"],
                        str(fake_repo / "rel-target" / "terminfo"),
                    )
                    self.assertEqual(
                        env.build_env({"CARGO_TARGET_DIR": str(abs_target)})["SPRITE_TERMINFO_DIR"],
                        str(abs_target / "terminfo"),
                    )
                    self.assertEqual(
                        env.build_env({"CARGO_TARGET_DIR": None})["SPRITE_TERMINFO_DIR"],
                        str(fake_repo / "target" / "terminfo"),
                    )


class CargoTests(unittest.TestCase):
    def test_flag_placement_and_toml_parsers(self) -> None:
        cargo = CargoRunner(_REPO_ROOT)
        cmd = cargo.build_command(["test", "-p", "sprite-ui", "--", "--nocapture"])
        sep = cmd.index("--")
        self.assertLess(cmd.index("--locked"), sep)
        self.assertLess(cmd.index("--offline"), sep)

        self.assertIn("crates/sprite-ui", cargo.workspace_members())
        self.assertEqual(cargo.toolchain_channel(), "1.98.1")
        self.assertIsInstance(cargo.has_vendor_gpui(), bool)
        self.assertIsInstance(cargo.has_gpui_patch(), bool)
        ui_deps = cargo.crate_dependencies("sprite-ui")
        self.assertIn("taffy", ui_deps)
        self.assertNotIn("sprite-app", ui_deps)

        sample = (
            "[workspace]\n"
            'members = ["crates/a", "crates/b"] # comment\n'
            "[dependencies]\n"
            'foo = { package = "bar-crate", version = "1" }\n'
            "[target.'cfg(unix)'.dev-dependencies]\n"
            'baz = "0.1"\n'
        )
        self.assertEqual(parse_workspace_members(sample), ["crates/a", "crates/b"])
        self.assertEqual(parse_dependency_names(sample), {"foo", "bar-crate", "baz"})

    def test_dotted_keys_dotted_target_cfg_and_linux_terminfo(self) -> None:
        sample = (
            "[workspace.dependencies]\n"
            'ignored-ws = "1.0"\n'
            "[dependencies]\n"
            "dotted-dep.workspace = true\n"
            'aliased.package = "real-crate"\n'
            "[target.'cfg(target_feature = \"sse4.2\")'.dependencies]\n"
            'sse-crate = "1.0"\n'
            '[target."cfg(target_feature = \\"avx2\\")".dev-dependencies]\n'
            'avx-crate = { version = "0.2" }\n'
            "[target.'cfg(target_os = \"macos\")'.build-dependencies.mac-build]\n"
            'version = "1"\n'
        )
        self.assertEqual(
            parse_dependency_names(sample),
            {"dotted-dep", "aliased", "real-crate", "sse-crate", "avx-crate", "mac-build"},
        )

        with tempfile.TemporaryDirectory(prefix="sp-ti-", dir="/tmp") as tmp:
            fake_repo = Path(tmp)
            (fake_repo / "Cargo.toml").write_text("[workspace]\nmembers = []\n", encoding="utf-8")
            linux_ti = fake_repo / "target" / "terminfo" / "x" / "xterm-ghostty"
            linux_ti.parent.mkdir(parents=True, exist_ok=True)
            linux_ti.write_text("terminfo", encoding="utf-8")
            caps = CapabilityProbe(CargoRunner(fake_repo)).probe()
            self.assertTrue(caps.terminfo_ready)

            custom_target = fake_repo / "custom-target"
            custom_ti = custom_target / "terminfo" / "x" / "xterm-ghostty"
            custom_ti.parent.mkdir(parents=True, exist_ok=True)
            custom_ti.write_text("terminfo", encoding="utf-8")
            custom_bin = custom_target / "debug" / "sprite"
            custom_bin.parent.mkdir(parents=True, exist_ok=True)
            custom_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            os.chmod(custom_bin, 0o755)
            with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": "custom-target"}):
                custom_caps = CapabilityProbe(CargoRunner(fake_repo)).probe()
            self.assertTrue(custom_caps.terminfo_ready)
            self.assertEqual(custom_caps.bins["debug/sprite"], custom_bin)

    def test_cargo_runner_sigalrm_and_run_py_timeout_kill_child_pgid(self) -> None:
        class _SimTimeout(BaseException):
            pass

        def _on_alarm(_signum: int, _frame: Any) -> None:
            raise _SimTimeout("simulated SIGALRM")

        with tempfile.TemporaryDirectory(prefix="sp-cg-", dir="/tmp") as tmp:
            tmp_path = Path(tmp)
            bin_dir = tmp_path / "bin"
            bin_dir.mkdir()
            fake_cargo = bin_dir / "cargo"
            fake_cargo.write_text(
                "#!/bin/sh\n"
                "trap '' TERM\n"
                "sleep 30 &\n"
                'echo $! > "$GC_PID_FILE"\n'
                "wait\n",
                encoding="utf-8",
            )
            os.chmod(fake_cargo, 0o755)

            gc_pid_file = tmp_path / "cargo_gc.pid"
            runner = CargoRunner(tmp_path)
            shim_path = f"{bin_dir}:{os.environ.get('PATH', '')}"

            prev = signal.getsignal(signal.SIGALRM)
            signal.signal(signal.SIGALRM, _on_alarm)
            signal.setitimer(signal.ITIMER_REAL, 0.3)
            try:
                with self.assertRaises(_SimTimeout):
                    runner.run(
                        ["--version"],
                        env={"PATH": shim_path, "GC_PID_FILE": str(gc_pid_file)},
                        timeout=10.0,
                    )
            finally:
                signal.setitimer(signal.ITIMER_REAL, 0.0)
                signal.signal(signal.SIGALRM, prev)

            self.assertTrue(gc_pid_file.is_file(), "fake cargo did not spawn grandchild")
            gc_pid = int(gc_pid_file.read_text(encoding="utf-8").strip())
            time.sleep(0.05)
            with self.assertRaises(ProcessLookupError):
                os.kill(gc_pid, 0)

            # End-to-end verification through run.py's real SIGALRM watchdog
            suites_dir = tmp_path / "suites"
            suites_dir.mkdir()
            gc_pid_file2 = tmp_path / "cargo_gc2.pid"
            (suites_dir / "s_timeout.py").write_text(
                "from __future__ import annotations\n"
                "import os\n"
                "from lib.registry import CaseOutcome, E2ECase\n"
                "def _run(ctx):\n"
                f"    ctx.cargo.run(['--version'], env={{'PATH': {shim_path!r}, 'GC_PID_FILE': {str(gc_pid_file2)!r}}}, timeout=30.0)\n"
                "    return CaseOutcome('passed', 'unexpected')\n"
                "def _run_swallow(ctx):\n"
                "    import time\n"
                "    try:\n"
                "        time.sleep(30)\n"
                "    except Exception:\n"
                "        return CaseOutcome('passed', 'swallowed')\n"
                "    return CaseOutcome('passed', 'unexpected')\n"
                "CASES = [\n"
                "    E2ECase('HANG-CARGO', 'F1', 1, 'm0', 'hangs', fn=_run),\n"
                "    E2ECase('HANG-SWALLOW', 'F1', 1, 'm0', 'tries to swallow timeout', fn=_run_swallow),\n"
                "]\n",
                encoding="utf-8",
            )
            res = subprocess.run(
                [
                    sys.executable,
                    str(_E2E_ROOT / "run.py"),
                    "--suites-dir",
                    str(suites_dir),
                    "--repo-root",
                    str(_REPO_ROOT),
                    "--timeout",
                    "0.4",
                    "--available",
                ],
                cwd=str(_REPO_ROOT),
                capture_output=True,
                text=True,
                timeout=15.0,
            )
            self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
            self.assertIn("exceeded timeout", res.stdout)
            self.assertIn("[FAILED] HANG-CARGO", res.stdout)
            self.assertIn("[FAILED] HANG-SWALLOW", res.stdout)
            self.assertTrue(gc_pid_file2.is_file())
            gc_pid2 = int(gc_pid_file2.read_text(encoding="utf-8").strip())
            time.sleep(0.05)
            with self.assertRaises(ProcessLookupError):
                os.kill(gc_pid2, 0)

    def test_pre_and_post_m4_fixture_transition(self) -> None:
        with tempfile.TemporaryDirectory(prefix="sp-m4-fix-", dir="/tmp") as tmp:
            pre_repo = Path(tmp) / "pre_m4"
            (pre_repo / "vendor" / "gpui").mkdir(parents=True)
            (pre_repo / "crates" / "sprite-pane").mkdir(parents=True)
            (pre_repo / "crates" / "sprite-app").mkdir(parents=True)
            (pre_repo / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/sprite-pane", "crates/sprite-app"]\n'
                '[patch.crates-io]\ngpui = { path = "vendor/gpui" }\n',
                encoding="utf-8",
            )
            (pre_repo / "crates" / "sprite-pane" / "Cargo.toml").write_text(
                '[package]\nname = "sprite-pane"\n[dependencies]\ngpui = { workspace = true }\n',
                encoding="utf-8",
            )
            (pre_repo / "crates" / "sprite-app" / "Cargo.toml").write_text(
                '[package]\nname = "sprite-app"\n[dependencies]\ngpui = { workspace = true }\n',
                encoding="utf-8",
            )
            pre_cargo = CargoRunner(pre_repo)
            self.assertTrue(pre_cargo.has_vendor_gpui())
            self.assertTrue(pre_cargo.has_gpui_patch())
            pre_caps = CapabilityProbe(pre_cargo).probe()
            self.assertTrue(pre_caps.vendor_gpui_present)
            self.assertTrue(pre_caps.gpui_patch_present)
            self.assertFalse(pre_caps.sprite_pane_uses_sprite_ui)
            self.assertFalse(pre_caps.sprite_app_uses_sprite_ui)

            post_repo = Path(tmp) / "post_m4"
            (post_repo / "crates" / "sprite-pane").mkdir(parents=True)
            (post_repo / "crates" / "sprite-app").mkdir(parents=True)
            (post_repo / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/sprite-pane", "crates/sprite-app"]\n',
                encoding="utf-8",
            )
            (post_repo / "crates" / "sprite-pane" / "Cargo.toml").write_text(
                '[package]\nname = "sprite-pane"\n[dependencies]\nsprite-ui = { path = "../sprite-ui" }\n',
                encoding="utf-8",
            )
            (post_repo / "crates" / "sprite-app" / "Cargo.toml").write_text(
                '[package]\nname = "sprite-app"\n[dependencies]\nsprite-ui = { path = "../sprite-ui" }\n',
                encoding="utf-8",
            )
            post_cargo = CargoRunner(post_repo)
            self.assertFalse(post_cargo.has_vendor_gpui())
            self.assertFalse(post_cargo.has_gpui_patch())
            post_caps = CapabilityProbe(post_cargo).probe()
            self.assertFalse(post_caps.vendor_gpui_present)
            self.assertFalse(post_caps.gpui_patch_present)
            self.assertTrue(post_caps.sprite_pane_uses_sprite_ui)
            self.assertTrue(post_caps.sprite_app_uses_sprite_ui)

    def test_strip_rust_comments(self) -> None:
        src = (
            "// use gpui::prelude::*;\n"
            "/* outer /* inner catch_unwind gpui:: */ still comment\n"
            "   gpui::Timer */\n"
            'let url = "https://example.com // keep";\n'
            'let raw = r#"/* keep */ gpui::"#;\n'
            "let quote = '\"'; // gpui::comment_after_char_literal\n"
            "use sprite_ui::prelude::*;\n"
        )
        stripped = strip_rust_comments(src)
        self.assertNotIn("use gpui::prelude", stripped)
        self.assertNotIn("catch_unwind", stripped)
        self.assertNotIn("gpui::Timer", stripped)
        self.assertNotIn("comment_after_char_literal", stripped)
        self.assertIn("https://example.com // keep", stripped)
        self.assertIn('r#"/* keep */ gpui::"#', stripped)
        self.assertIn("use sprite_ui::prelude::*;", stripped)

    def test_capability_probe_against_repo(self) -> None:
        cargo = CargoRunner(_REPO_ROOT)
        probe = CapabilityProbe(cargo)
        caps = probe.probe()
        self.assertEqual(caps.toolchain_channel, "1.98.1")
        self.assertIsNotNone(caps.cargo_version)
        self.assertIn("lib_rs", caps.sprite_ui_modules)
        self.assertTrue(caps.sprite_ui_modules["lib_rs"])
        self.assertIsInstance(caps.sprite_pane_uses_sprite_ui, bool)
        self.assertIsInstance(caps.sprite_app_uses_sprite_ui, bool)
        self.assertIsInstance(caps.metal_toolchain.available, bool)
        self.assertIsInstance(caps.zig.available, bool)

        with mock.patch("lib.cargo.platform.system", return_value="Darwin"), mock.patch(
            "lib.cargo.Path.exists", return_value=True
        ):
            with mock.patch(
                "lib.cargo.subprocess.run",
                side_effect=[
                    subprocess.CompletedProcess([], 1, "", "metallib not found in default sdk\n"),
                    subprocess.CompletedProcess([], 0, "/Library/Metal/metallib\n", ""),
                    subprocess.CompletedProcess([], 0, "/Library/Metal/metal\n", ""),
                ],
            ) as run_mock:
                metal_ok = probe.check_metal_toolchain()
            self.assertTrue(metal_ok.available)
            self.assertIn("/Library/Metal/metallib", metal_ok.reason)
            self.assertIn("/Library/Metal/metal", metal_ok.reason)
            self.assertEqual(run_mock.call_count, 3)
            self.assertIn("com.apple.dt.toolchain.Metal", run_mock.call_args_list[1][0][0])
            self.assertIn("metal", run_mock.call_args_list[2][0][0])

            with mock.patch(
                "lib.cargo.subprocess.run",
                side_effect=[
                    subprocess.CompletedProcess([], 0, "/Library/Metal/metallib\n", ""),
                    subprocess.CompletedProcess([], 1, "", "metal not found in default sdk\n"),
                    subprocess.CompletedProcess([], 1, "", "metal not found in Metal toolchain\n"),
                ],
            ) as run_partial_mock:
                metal_partial = probe.check_metal_toolchain()
            self.assertFalse(metal_partial.available)
            self.assertIn("partial Metal toolchain", metal_partial.reason)
            self.assertIn("missing metal", metal_partial.reason)
            self.assertEqual(run_partial_mock.call_count, 3)

            with mock.patch(
                "lib.cargo.subprocess.run",
                side_effect=[
                    subprocess.CompletedProcess(
                        [], 1, "", "cryptexd error: Operation not permitted\n"
                    ),
                ],
            ) as run_blocked_mock:
                metal_blocked = probe.check_metal_toolchain()
            self.assertFalse(metal_blocked.available)
            self.assertIn("sandbox blocked metallib", metal_blocked.reason)
            self.assertEqual(run_blocked_mock.call_count, 1)

        with mock.patch("lib.cargo.shutil.which", return_value="/tmp/zig-first"), mock.patch(
            "lib.cargo.Path.home", return_value=Path("/tmp/fake-home")
        ), mock.patch("lib.cargo.Path.exists", return_value=True):
            with mock.patch(
                "lib.cargo.subprocess.run",
                side_effect=[
                    PermissionError("denied first"),
                    subprocess.CompletedProcess([], 0, "0.13.0\n", ""),
                ],
            ):
                zig_ok = probe.check_zig()
            self.assertTrue(zig_ok.available)
            self.assertIn("0.13.0", zig_ok.reason)

            with mock.patch(
                "lib.cargo.subprocess.run",
                side_effect=[
                    PermissionError("denied first"),
                    subprocess.CompletedProcess([], 1, "", "broken second\n"),
                ],
            ):
                zig_fail = probe.check_zig()
            self.assertFalse(zig_fail.available)
            self.assertIn("denied first", zig_fail.reason)
            self.assertIn("broken second", zig_fail.reason)


class ProbeRunnerTests(unittest.TestCase):
    def test_real_offline_probe_and_compile_fail_and_clean_git_status(self) -> None:
        before_status = subprocess.run(
            ["git", "status", "--short"],
            cwd=str(_REPO_ROOT),
            capture_output=True,
            text=True,
            check=True,
        ).stdout

        runner = ProbeRunner(_REPO_ROOT)
        ok_res = runner.run_test(
            "#[sprite_ui::test]\n"
            "fn external_probe_works() {\n"
            "    assert_eq!(2 + 2, 4);\n"
            "}\n",
            timeout=120.0,
        )
        self.assertTrue(
            ok_res.passed,
            f"ProbeRunner positive test failed:\nstdout:\n{ok_res.stdout}\nstderr:\n{ok_res.stderr}",
        )

        cf_macro = runner.check_compile_fail(
            "#[sprite_ui::test(unexpected_arg)]\n"
            "fn bad_macro_args() {}\n",
            expected_substrings=["attribute argument"],
            timeout=120.0,
        )
        self.assertTrue(
            cf_macro.passed,
            f"ProbeRunner macro compile-fail failed:\nstdout:\n{cf_macro.stdout}\nstderr:\n{cf_macro.stderr}",
        )

        cf_type = runner.check_compile_fail(
            "#[sprite_ui::test]\n"
            "fn bad_type() {\n"
            "    let _x: u32 = \"not_a_number\";\n"
            "}\n",
            expected_codes=["E0308"],
            timeout=120.0,
        )
        self.assertTrue(
            cf_type.passed,
            f"ProbeRunner E0308 compile-fail failed:\nstdout:\n{cf_type.stdout}\nstderr:\n{cf_type.stderr}",
        )

        # Ensure import error guard catches broken imports and unresolved paths/types
        cf_bad_import = runner.check_compile_fail(
            "use sprite_ui::nonexistent_symbol_xyz;\n",
            forbid_import_errors=True,
            timeout=120.0,
        )
        self.assertFalse(cf_bad_import.passed)

        cf_unresolved_fn = runner.check_compile_fail(
            "pub fn bad_fn_call() { sprite_ui::nonexistent_fn_xyz(); }\n",
            forbid_import_errors=True,
            timeout=120.0,
        )
        self.assertFalse(cf_unresolved_fn.passed)
        self.assertIn("E0425", {d.code for d in cf_unresolved_fn.diagnostics})

        cf_unresolved_ty = runner.check_compile_fail(
            "pub fn bad_ty_ref(_x: NonexistentTypeXyz) {}\n",
            forbid_import_errors=True,
            timeout=120.0,
        )
        self.assertFalse(cf_unresolved_ty.passed)
        # rustc 1.98.1 retired E0412 and emits E0425 for missing types; accept either.
        self.assertTrue(
            {"E0412", "E0425"} & {d.code for d in cf_unresolved_ty.diagnostics},
            f"Expected E0412 or E0425, got {[d.code for d in cf_unresolved_ty.diagnostics]}",
        )

        cf_unresolved_qual_ty = runner.check_compile_fail(
            "pub fn bad_qual_ty_ref(_x: sprite_ui::NonexistentTypeXyz) {}\n",
            forbid_import_errors=True,
            timeout=120.0,
        )
        self.assertFalse(cf_unresolved_qual_ty.passed)
        self.assertIn("E0425", {d.code for d in cf_unresolved_qual_ty.diagnostics})

        cf_unresolved_trait = runner.check_compile_fail(
            "pub fn bad_trait<T: NonexistentTraitXyz>(_x: T) {}\n",
            forbid_import_errors=True,
            timeout=120.0,
        )
        self.assertFalse(cf_unresolved_trait.passed)
        self.assertIn("E0405", {d.code for d in cf_unresolved_trait.diagnostics})

        after_status = subprocess.run(
            ["git", "status", "--short"],
            cwd=str(_REPO_ROOT),
            capture_output=True,
            text=True,
            check=True,
        ).stdout
        self.assertEqual(before_status, after_status)

    def test_probe_runner_sigalrm_kills_child_pgid(self) -> None:
        class _ProbeAlarm(BaseException):
            pass

        def _on_alarm(_signum: int, _frame: Any) -> None:
            raise _ProbeAlarm("probe alarm")

        with tempfile.TemporaryDirectory(prefix="sp-prb-", dir="/tmp") as tmp:
            tmp_path = Path(tmp)
            bin_dir = tmp_path / "bin"
            bin_dir.mkdir()
            gc_pid_file = tmp_path / "probe_gc.pid"
            fake_cargo = bin_dir / "cargo"
            fake_cargo.write_text(
                "#!/bin/sh\n"
                "trap '' TERM\n"
                "sleep 30 &\n"
                f"echo $! > {str(gc_pid_file)!r}\n"
                "wait\n",
                encoding="utf-8",
            )
            os.chmod(fake_cargo, 0o755)

            probe_runner = ProbeRunner(_REPO_ROOT)
            old_path = os.environ.get("PATH", "")
            os.environ["PATH"] = f"{bin_dir}:{old_path}"
            prev = signal.getsignal(signal.SIGALRM)
            signal.signal(signal.SIGALRM, _on_alarm)
            signal.setitimer(signal.ITIMER_REAL, 0.3)
            try:
                with self.assertRaises(_ProbeAlarm):
                    probe_runner.run_test("fn dummy() {}", timeout=10.0)
            finally:
                signal.setitimer(signal.ITIMER_REAL, 0.0)
                signal.signal(signal.SIGALRM, prev)
                os.environ["PATH"] = old_path

            self.assertTrue(gc_pid_file.is_file())
            gc_pid = int(gc_pid_file.read_text(encoding="utf-8").strip())
            time.sleep(0.05)
            with self.assertRaises(ProcessLookupError):
                os.kill(gc_pid, 0)

            custom_runner = ProbeRunner(_REPO_ROOT, default_timeout=45.0)
            with mock.patch.object(
                ProbeRunner, "_exec_cargo", return_value=(0, "", "", 1.0)
            ) as exec_mock:
                custom_runner.run_test("fn dummy() {}")
                self.assertEqual(exec_mock.call_args.kwargs["timeout"], 45.0)
                custom_runner.check_compile_fail("fn dummy() {}")
                self.assertEqual(exec_mock.call_args.kwargs["timeout"], 45.0)

    def test_probe_runner_honors_cargo_target_dir(self) -> None:
        with mock.patch.dict(os.environ, {}, clear=True):
            default_runner = ProbeRunner(_REPO_ROOT)
            self.assertEqual(default_runner.target_dir, _REPO_ROOT / "target")

        with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": "custom-rel"}):
            rel_runner = ProbeRunner(_REPO_ROOT)
            self.assertEqual(rel_runner.target_dir, _REPO_ROOT / "custom-rel")
            explicit_runner = ProbeRunner(_REPO_ROOT, target_dir=Path("/tmp/explicit-target"))
            self.assertEqual(explicit_runner.target_dir, Path("/tmp/explicit-target"))

        with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": "/tmp/custom-abs"}):
            abs_runner = ProbeRunner(_REPO_ROOT)
            self.assertEqual(abs_runner.target_dir, Path("/tmp/custom-abs"))


class IpcTests(unittest.TestCase):
    @staticmethod
    def _can_connect_unix_path(sock_path: Path) -> bool:
        probe_srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        probe_cli = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            probe_srv.bind(str(sock_path))
            probe_srv.listen(1)
            probe_cli.connect(str(sock_path))
            return True
        except PermissionError:
            return False
        finally:
            probe_cli.close()
            probe_srv.close()
            if sock_path.exists():
                sock_path.unlink()

    def test_pane_control_client_keep_open_watch_raw_timeout(self) -> None:
        with IsolatedEnv(_REPO_ROOT) as env:
            sock_path = env.tmpdir / "window-win1.sock"
            use_path_connect = self._can_connect_unix_path(env.tmpdir / "probe.sock")
            raw_seen: List[str] = []

            def _handle_conn(conn: socket.socket) -> None:
                with conn:
                    f = conn.makefile("rwb", buffering=0)
                    while True:
                        line = f.readline()
                        if not line:
                            break
                        text = line.decode("utf-8").strip()
                        if not text.startswith("{"):
                            raw_seen.append(text)
                            f.write(b'{"outcome":"invalid_request"}\n')
                            break
                        req = json.loads(text)
                        op = req["operation"]["op"]
                        if op == "slow":
                            time.sleep(0.5)
                            break
                        if op == "watch":
                            ack = {
                                "protocol": "sprite-pane-control/2",
                                "id": req["id"],
                                "outcome": "ok",
                                "result": {"window": "win1", "watching": "all"},
                            }
                            f.write((json.dumps(ack) + "\n").encode("utf-8"))
                            evt = {
                                "protocol": "sprite-pane-control/2",
                                "event": "changed",
                                "pane": "win1:1",
                                "changed": ["terminal"],
                            }
                            f.write((json.dumps(evt) + "\n").encode("utf-8"))
                            break
                        reply = {
                            "protocol": "sprite-pane-control/2",
                            "id": req["id"],
                            "outcome": "ok",
                            "result": {"op": op},
                        }
                        f.write((json.dumps(reply) + "\n").encode("utf-8"))
                        if not req.get("keep_open"):
                            break

            threads: List[threading.Thread] = []
            server: Optional[socket.socket] = None
            if use_path_connect:
                server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                server.bind(str(sock_path))
                server.listen(8)

                def _accept_loop() -> None:
                    assert server is not None
                    while True:
                        try:
                            conn, _ = server.accept()
                        except OSError:
                            break
                        _handle_conn(conn)

                t = threading.Thread(target=_accept_loop, daemon=True)
                t.start()
                threads.append(t)

            def _attach_pair_if_sandboxed(client: PaneControlClient) -> None:
                if not use_path_connect:
                    c_sock, s_sock = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
                    t = threading.Thread(target=_handle_conn, args=(s_sock,), daemon=True)
                    t.start()
                    threads.append(t)
                    client.attach_socket(c_sock)

            try:
                client = PaneControlClient(sock_path, "win1", timeout=2.0)
                with client:
                    _attach_pair_if_sandboxed(client)
                    r1 = client.request({"op": "list"}, keep_open=True)
                    r2 = client.request({"op": "focus", "pane": "win1:1"}, keep_open=False)
                    self.assertEqual(r1["outcome"], "ok")
                    self.assertEqual(r2["result"]["op"], "focus")

                    _attach_pair_if_sandboxed(client)
                    ack = client.watch()
                    self.assertEqual(ack["outcome"], "ok")
                    ev = client.read_event()
                    self.assertIsNotNone(ev)
                    assert ev is not None
                    self.assertEqual(ev["event"], "changed")
                    client.close()

                    _attach_pair_if_sandboxed(client)
                    raw_reply = client.send_raw("NOT_JSON")
                    self.assertIsNotNone(raw_reply)
                    self.assertIn("invalid_request", raw_reply or "")
                    self.assertEqual(raw_seen, ["NOT_JSON"])
                    client.close()

                    _attach_pair_if_sandboxed(client)
                    with self.assertRaises(TimeoutError):
                        client.request({"op": "slow"}, timeout=0.1)
            finally:
                if server is not None:
                    server.close()
                for t in threads:
                    t.join(timeout=1.0)

    def test_surface_client_auth_stream_refused_close(self) -> None:
        key_hex = "a" * 64
        with IsolatedEnv(_REPO_ROOT) as env:
            sock_path = env.tmpdir / "0123456789abcdef.surface.sock"
            use_path_connect = self._can_connect_unix_path(env.tmpdir / "probe.sock")
            auth_headers: List[str] = []

            def _handle_conn(conn: socket.socket) -> None:
                with conn:
                    f = conn.makefile("rwb", buffering=0)
                    first = f.readline().decode("utf-8").rstrip("\n")
                    parts = first.split(" ", 1)
                    auth_headers.append(parts[0])
                    if len(parts) != 2 or parts[0] != key_hex:
                        f.write(b'{"type":"refused","reason":"unauthorized"}\n')
                        return
                    first_msg = json.loads(parts[1])
                    if first_msg.get("type") == "open":
                        f.write(b'{"type":"opened","surface":1}\n')
                        while True:
                            nxt = f.readline()
                            if not nxt:
                                break
                            msg = json.loads(nxt.decode("utf-8"))
                            if msg.get("type") == "list_state" and msg.get("revision") == 2:
                                f.write(b'{"type":"refused","reason":"stale"}\n')
                            elif msg.get("type") == "close":
                                f.write(b'{"type":"closed"}\n')
                                break
                            else:
                                f.write(
                                    (
                                        json.dumps(
                                            {
                                                "type": "applied",
                                                "operation": msg.get("type"),
                                            }
                                        )
                                        + "\n"
                                    ).encode("utf-8")
                                )

            threads: List[threading.Thread] = []
            server: Optional[socket.socket] = None
            if use_path_connect:
                server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                server.bind(str(sock_path))
                server.listen(8)

                def _accept_loop() -> None:
                    assert server is not None
                    while True:
                        try:
                            conn, _ = server.accept()
                        except OSError:
                            break
                        _handle_conn(conn)

                t = threading.Thread(target=_accept_loop, daemon=True)
                t.start()
                threads.append(t)

            def _attach_pair_if_sandboxed(client: SurfaceClient) -> None:
                if not use_path_connect:
                    c_sock, s_sock = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
                    t = threading.Thread(target=_handle_conn, args=(s_sock,), daemon=True)
                    t.start()
                    threads.append(t)
                    client.attach_socket(c_sock)

            try:
                client = SurfaceClient(sock_path, key_hex, pane="win1:1", timeout=2.0)
                with client:
                    _attach_pair_if_sandboxed(client)
                    opened = client.connect_and_send({"type": "open", "version": 1})
                    self.assertEqual(opened["type"], "opened")
                    self.assertEqual(auth_headers[0], key_hex)

                    client.send({"type": "assets", "entries": {}})
                    applied = client.expect_event("applied", operation="assets")
                    self.assertEqual(applied["operation"], "assets")

                    client.send({"type": "list_state", "revision": 2})
                    with self.assertRaises(SurfaceRefusedError):
                        client.expect_event("applied", operation="list_state")

                    closed = client.close_surface()
                    self.assertEqual(closed["type"], "closed")

                    _attach_pair_if_sandboxed(client)
                    raw = client.send_raw("badkey {}")
                    self.assertIn("unauthorized", raw or "")
            finally:
                if server is not None:
                    server.close()
                for t in threads:
                    t.join(timeout=1.0)

    def test_pty_helper_spawn_resize_read_until_drain_close(self) -> None:
        with PtyHelper() as pty_helper:
            pty_helper.spawn(["/bin/sh"], rows=25, cols=90)
            pty_helper.write("printf 'SZ1=%s\\n' \"$(stty size)\"\n")
            out = pty_helper.read_until(b"SZ1=25 90", timeout=3.0)
            self.assertIn(b"SZ1=25 90", out)

            pty_helper.resize(30, 100)
            pty_helper.write("printf 'SZ2=%s\\n' \"$(stty size)\"\n")
            out2 = pty_helper.read_until(b"SZ2=30 100", timeout=3.0)
            self.assertIn(b"SZ2=30 100", out2)
            pty_helper.write("exit 0\n")
            _ = pty_helper.drain(quiet_secs=0.1, max_secs=1.0)
            rc = pty_helper.wait(timeout=2.0)
            self.assertEqual(rc, 0)

    def test_pane_control_pre_send_protocol_bounds(self) -> None:
        c_sock, s_sock = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        s_sock.setblocking(False)
        client = PaneControlClient(Path("/tmp/fake.sock"), "win1", timeout=0.5)
        try:
            client.attach_socket(c_sock)

            # > 64B request_id (ASCII and multi-byte UTF-8) rejected before sending
            for bad_id in ("x" * (MAX_REQUEST_ID_BYTES + 1), "é" * 33):
                with self.assertRaises(IpcProtocolError) as ctx:
                    client.request({"op": "list"}, request_id=bad_id)
                self.assertIsInstance(ctx.exception, IpcError)
                self.assertIsInstance(ctx.exception, ValueError)

                with self.assertRaises(IpcProtocolError):
                    client.watch(request_id=bad_id)

            # > 8192B serialized line (including trailing \n) rejected before sending
            with self.assertRaises(IpcProtocolError):
                client.request({"op": "input", "pane": "win1:1", "text": "A" * MAX_REQUEST_BYTES})

            with self.assertRaises(IpcProtocolError):
                client.watch(panes=[f"win1:{i}" for i in range(1500)])

            # Verify zero bytes reached the peer socket across all rejected calls
            with self.assertRaises(BlockingIOError):
                s_sock.recv(1024)

            # Exact 64B request_id succeeds when server replies
            def _reply_once() -> None:
                s_sock.setblocking(True)
                raw = s_sock.recv(16384)
                req = json.loads(raw.decode("utf-8"))
                s_sock.sendall(
                    (
                        json.dumps(
                            {
                                "protocol": "sprite-pane-control/2",
                                "id": req["id"],
                                "outcome": "ok",
                            }
                        )
                        + "\n"
                    ).encode("utf-8")
                )

            t = threading.Thread(target=_reply_once, daemon=True)
            t.start()
            ok = client.request({"op": "list"}, request_id="k" * MAX_REQUEST_ID_BYTES)
            self.assertEqual(ok["outcome"], "ok")
            t.join(timeout=1.0)
        finally:
            client.close()
            s_sock.close()

    def test_surface_client_from_env_and_buffered_zero_timeout(self) -> None:
        # Explicit mapping
        sc = SurfaceClient.from_env(
            env={
                "SPRITE_SURFACE_SOCKET": "/tmp/s.sock",
                "SPRITE_SURFACE_KEY": "b" * 64,
                "SPRITE_PANE": "12",
            },
            timeout=2.5,
        )
        self.assertEqual(sc.socket_path, Path("/tmp/s.sock"))
        self.assertEqual(sc.key_hex, "b" * 64)
        self.assertEqual(sc.pane, "12")
        self.assertEqual(sc.timeout, 2.5)

        # Missing/empty checks against explicit mapping & os.environ default
        for bad_env in (
            {"SPRITE_SURFACE_KEY": "b" * 64, "SPRITE_PANE": "12"},
            {"SPRITE_SURFACE_SOCKET": "", "SPRITE_SURFACE_KEY": "b" * 64, "SPRITE_PANE": "12"},
            {"SPRITE_SURFACE_SOCKET": "/tmp/s.sock", "SPRITE_SURFACE_KEY": "   ", "SPRITE_PANE": "12"},
            {"SPRITE_SURFACE_SOCKET": "/tmp/s.sock", "SPRITE_SURFACE_KEY": "b" * 64},
        ):
            with self.assertRaises(SurfaceError) as ctx:
                SurfaceClient.from_env(env=bad_env)
            self.assertIsInstance(ctx.exception, IpcError)

        saved = {
            k: os.environ.get(k)
            for k in ("SPRITE_SURFACE_SOCKET", "SPRITE_SURFACE_KEY", "SPRITE_PANE")
        }
        try:
            os.environ["SPRITE_SURFACE_SOCKET"] = "/tmp/env.sock"
            os.environ["SPRITE_SURFACE_KEY"] = "c" * 64
            os.environ["SPRITE_PANE"] = "9"
            from_os = SurfaceClient.from_env()
            self.assertEqual(from_os.socket_path, Path("/tmp/env.sock"))
            self.assertEqual(from_os.pane, "9")

            os.environ.pop("SPRITE_SURFACE_KEY", None)
            with self.assertRaises(SurfaceError):
                SurfaceClient.from_env()
        finally:
            for k, v in saved.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v

        # expect_event(..., timeout=0.0) with already-buffered lines
        c_sock, s_sock = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        client = SurfaceClient(Path("/tmp/buf.sock"), "d" * 64, pane="1", timeout=2.0)
        try:
            client.attach_socket(c_sock)
            s_sock.sendall(
                b'{"type":"opened","surface":1}\n'
                b'{"type":"ping"}\n'
                b'{"type":"applied","operation":"assets"}\n'
            )
            first = client.read_event(timeout=1.0)
            self.assertIsNotNone(first)
            assert first is not None
            self.assertEqual(first["type"], "opened")

            # Remaining two lines are already in client._buf; timeout=0.0 must drain them
            applied = client.expect_event("applied", operation="assets", timeout=0.0)
            self.assertEqual(applied["operation"], "assets")

            # Empty buffer with timeout=0.0 must raise TimeoutError
            with self.assertRaises(TimeoutError):
                client.expect_event("closed", timeout=0.0)
        finally:
            client.close()
            s_sock.close()

    def test_surface_client_key_hex_framing_validation(self) -> None:
        c_sock, s_sock = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        s_sock.setblocking(False)
        try:
            for bad_key in (
                "a" * 32 + "\n" + "b" * 31,
                "a" * 32 + "\r" + "b" * 31,
                "a" * 32 + " " + "b" * 31,
                "a" * 32 + "\t" + "b" * 31,
                "",
            ):
                bad_client = SurfaceClient(Path("/tmp/bad.sock"), bad_key, pane="1", timeout=0.5)
                bad_client.attach_socket(c_sock)
                with self.assertRaises(IpcProtocolError) as ctx:
                    bad_client.connect_and_send({"type": "open", "version": 1})
                self.assertIsInstance(ctx.exception, IpcError)
                self.assertIsInstance(ctx.exception, ValueError)
                # Detach without closing c_sock so we can verify zero bytes sent and reuse pair.
                bad_client._sock = None
                with self.assertRaises(BlockingIOError):
                    s_sock.recv(1024)

            # send_raw() must remain unchecked for intentional malformed-frame tests.
            raw_client = SurfaceClient(Path("/tmp/bad.sock"), "bad\nkey", pane="1", timeout=0.5)
            raw_client.attach_socket(c_sock)
            raw_client.send_raw("badkey\nsecondline", append_newline=True, read_reply=False)
            s_sock.setblocking(True)
            received = s_sock.recv(1024)
            self.assertEqual(received, b"badkey\nsecondline\n")
            raw_client.close()
        finally:
            try:
                c_sock.close()
            except OSError:
                pass
            s_sock.close()


class ReportTests(unittest.TestCase):
    def test_schema_v1_and_formatting(self) -> None:
        results = [
            CaseResult(
                id="T1-F01-01",
                feature="F1",
                tier=1,
                min_phase="m0",
                description="pass case",
                status="passed",
                detail="ok",
                duration_ms=12.345,
                tags=["fast"],
                metrics={"count": 1},
            ),
            CaseResult(
                id="T2-F08-01",
                feature="F8",
                tier=2,
                min_phase="m2",
                description="blocked case",
                status="blocked",
                detail="no metallib",
                duration_ms=1.5,
                tags=[],
            ),
        ]
        rep = build_report(results, phase="m2", strict=False, duration_ms=15.0)
        self.assertEqual(rep["schema"], 1)
        self.assertEqual(rep["phase"], "m2")
        self.assertFalse(rep["strict"])
        self.assertEqual(
            rep["summary"],
            {"total": 2, "passed": 1, "failed": 0, "skipped": 0, "blocked": 1},
        )
        self.assertEqual(rep["tier_counts"]["1"]["passed"], 1)
        self.assertEqual(rep["feature_counts"]["F8"]["blocked"], 1)
        self.assertEqual(len(rep["cases"]), 2)

        text_brief = format_text_report(rep, verbose=False)
        self.assertNotIn("T1-F01-01", text_brief)
        self.assertIn("T2-F08-01", text_brief)
        text_verbose = format_text_report(rep, verbose=True)
        self.assertIn("T1-F01-01", text_verbose)

        with tempfile.TemporaryDirectory(prefix="sp-rep-", dir="/tmp") as tmp:
            out_file = Path(tmp) / "nested" / "report.json"
            write_json_report(rep, out_file)
            loaded = json.loads(out_file.read_text(encoding="utf-8"))
            self.assertEqual(loaded["schema"], 1)
            self.assertEqual(loaded["summary"]["total"], 2)


class RunnerCliTests(unittest.TestCase):
    def _run_cli(self, *args: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, str(_E2E_ROOT / "run.py"), *args],
            cwd=str(_REPO_ROOT),
            capture_output=True,
            text=True,
            timeout=30.0,
        )

    def test_cli_exit_codes_0_1_2(self) -> None:
        with tempfile.TemporaryDirectory(prefix="sp-cli-", dir="/tmp") as tmp:
            tmp_path = Path(tmp)
            pass_dir = tmp_path / "pass_suites"
            pass_dir.mkdir()
            (pass_dir / "suite_ok.py").write_text(
                "from __future__ import annotations\n"
                "from lib.registry import CaseOutcome, E2ECase\n"
                "CASES = [\n"
                "    E2ECase('OK-1', 'F1', 1, 'm0', 'passes', fn=lambda c: CaseOutcome('passed', 'ok')),\n"
                "    E2ECase('OK-2', 'F2', 2, 'm2', 'phase m2', fn=lambda c: CaseOutcome('passed', 'ok')),\n"
                "]\n",
                encoding="utf-8",
            )

            # Exit 0: strict on all-pass m5
            json_out = tmp_path / "out.json"
            res = self._run_cli(
                "--suites-dir",
                str(pass_dir),
                "--strict",
                "--json",
                str(json_out),
                "-v",
            )
            self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
            report_data = json.loads(json_out.read_text(encoding="utf-8"))
            self.assertEqual(report_data["summary"]["passed"], 2)

            # Exit 0: --available with phase m0 (OK-2 skipped cleanly)
            res_avail = self._run_cli("--suites-dir", str(pass_dir), "--phase", "m0", "--available")
            self.assertEqual(res_avail.returncode, 0, res_avail.stderr + res_avail.stdout)

            # Exit 1: --strict with phase m0 (OK-2 skipped -> strict failure)
            res_strict_skip = self._run_cli(
                "--suites-dir", str(pass_dir), "--phase", "m0", "--strict"
            )
            self.assertEqual(res_strict_skip.returncode, 1)

            # Exit 0: --list
            res_list = self._run_cli("--suites-dir", str(pass_dir), "--list")
            self.assertEqual(res_list.returncode, 0)
            self.assertIn("OK-1", res_list.stdout)

            # Failing suite -> Exit 1
            fail_dir = tmp_path / "fail_suites"
            fail_dir.mkdir()
            (fail_dir / "suite_fail.py").write_text(
                "from __future__ import annotations\n"
                "from lib.registry import CaseOutcome, E2ECase\n"
                "CASES = [E2ECase('FAIL-1', 'F1', 1, 'm0', 'fails', fn=lambda c: CaseOutcome('failed', 'nope'))]\n",
                encoding="utf-8",
            )
            res_fail = self._run_cli("--suites-dir", str(fail_dir), "--available")
            self.assertEqual(res_fail.returncode, 1)

            # Empty suite under --strict -> Exit 1; under --available -> Exit 0
            empty_dir = tmp_path / "empty_suites"
            empty_dir.mkdir()
            self.assertEqual(self._run_cli("--suites-dir", str(empty_dir), "--strict").returncode, 1)
            self.assertEqual(self._run_cli("--suites-dir", str(empty_dir), "--available").returncode, 0)

            # Invalid CLI arg -> Exit 2
            self.assertEqual(self._run_cli("--tier", "99").returncode, 2)
            self.assertEqual(self._run_cli("--timeout", "0").returncode, 2)
            self.assertEqual(self._run_cli("--timeout", "-1").returncode, 2)
            self.assertEqual(self._run_cli("--timeout", "nan").returncode, 2)
            self.assertEqual(self._run_cli("--timeout", "inf").returncode, 2)
            self.assertEqual(self._run_cli("--timeout", "-inf").returncode, 2)

            # Malformed suite -> Exit 2
            bad_dir = tmp_path / "bad_suites"
            bad_dir.mkdir()
            (bad_dir / "bad.py").write_text("NO_REGISTER_OR_CASES = 1\n", encoding="utf-8")
            self.assertEqual(self._run_cli("--suites-dir", str(bad_dir)).returncode, 2)

    def test_min_timeout_effective_timeout_for_alarm_and_context(self) -> None:
        with tempfile.TemporaryDirectory(prefix="sp-mt-", dir="/tmp") as tmp:
            tmp_path = Path(tmp)
            suites_dir = tmp_path / "suites"
            suites_dir.mkdir()
            (suites_dir / "s_min_timeout.py").write_text(
                "from __future__ import annotations\n"
                "import time\n"
                "from lib.registry import CaseOutcome, E2ECase\n"
                "def _slow_with_floor(ctx):\n"
                "    time.sleep(0.55)\n"
                "    return CaseOutcome(\n"
                "        'passed',\n"
                "        'done',\n"
                "        metrics={\n"
                "            'ctx_timeout': ctx.timeout,\n"
                "            'cargo_timeout': ctx.cargo.default_timeout,\n"
                "            'probe_timeout': ctx.probe.default_timeout,\n"
                "        },\n"
                "    )\n"
                "def _fast_with_floor(ctx):\n"
                "    return CaseOutcome(\n"
                "        'passed',\n"
                "        'done',\n"
                "        metrics={\n"
                "            'ctx_timeout': ctx.timeout,\n"
                "            'cargo_timeout': ctx.cargo.default_timeout,\n"
                "            'probe_timeout': ctx.probe.default_timeout,\n"
                "        },\n"
                "    )\n"
                "def _no_floor_fast(ctx):\n"
                "    return CaseOutcome(\n"
                "        'passed',\n"
                "        'done',\n"
                "        metrics={\n"
                "            'ctx_timeout': ctx.timeout,\n"
                "            'cargo_timeout': ctx.cargo.default_timeout,\n"
                "            'probe_timeout': ctx.probe.default_timeout,\n"
                "        },\n"
                "    )\n"
                "def _slow_no_floor(ctx):\n"
                "    time.sleep(2.0)\n"
                "    return CaseOutcome('passed', 'unexpected')\n"
                "CASES = [\n"
                "    E2ECase('MT-FLOOR', 'F1', 1, 'm0', 'honors min_timeout floor', fn=_slow_with_floor, min_timeout=1.5),\n"
                "    E2ECase('MT-AFTER', 'F1', 1, 'm0', 'prior floor does not leak to next case', fn=_no_floor_fast),\n"
                "    E2ECase('MT-SMALL', 'F1', 1, 'm0', 'cli timeout overrides smaller floor', fn=_fast_with_floor, min_timeout=0.5),\n"
                "    E2ECase('MT-NONE', 'F1', 1, 'm0', 'uses cli timeout when min_timeout is None', fn=_slow_no_floor),\n"
                "]\n",
                encoding="utf-8",
            )

            json_out = tmp_path / "mt.json"
            res = self._run_cli(
                "--suites-dir",
                str(suites_dir),
                "--timeout",
                "0.25",
                "--json",
                str(json_out),
                "--available",
                "-v",
            )
            self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
            report = json.loads(json_out.read_text(encoding="utf-8"))
            by_id = {c["id"]: c for c in report["cases"]}
            self.assertEqual(by_id["MT-FLOOR"]["status"], "passed")
            self.assertEqual(by_id["MT-FLOOR"]["metrics"]["ctx_timeout"], 1.5)
            self.assertEqual(by_id["MT-FLOOR"]["metrics"]["cargo_timeout"], 1.5)
            self.assertEqual(by_id["MT-FLOOR"]["metrics"]["probe_timeout"], 1.5)
            self.assertEqual(by_id["MT-AFTER"]["status"], "passed")
            self.assertEqual(by_id["MT-AFTER"]["metrics"]["ctx_timeout"], 0.25)
            self.assertEqual(by_id["MT-AFTER"]["metrics"]["cargo_timeout"], 0.25)
            self.assertEqual(by_id["MT-AFTER"]["metrics"]["probe_timeout"], 0.25)
            self.assertEqual(by_id["MT-SMALL"]["status"], "passed")
            self.assertEqual(by_id["MT-SMALL"]["metrics"]["ctx_timeout"], 0.5)
            self.assertEqual(by_id["MT-SMALL"]["metrics"]["cargo_timeout"], 0.5)
            self.assertEqual(by_id["MT-SMALL"]["metrics"]["probe_timeout"], 0.5)
            self.assertEqual(by_id["MT-NONE"]["status"], "failed")
            self.assertIn("exceeded timeout (0.2s)", by_id["MT-NONE"]["detail"])

            json_out2 = tmp_path / "mt2.json"
            (suites_dir / "s_min_timeout.py").write_text(
                "from __future__ import annotations\n"
                "from lib.registry import CaseOutcome, E2ECase\n"
                "def _ok(ctx):\n"
                "    return CaseOutcome(\n"
                "        'passed',\n"
                "        'done',\n"
                "        metrics={\n"
                "            'ctx_timeout': ctx.timeout,\n"
                "            'cargo_timeout': ctx.cargo.default_timeout,\n"
                "            'probe_timeout': ctx.probe.default_timeout,\n"
                "        },\n"
                "    )\n"
                "CASES = [\n"
                "    E2ECase('MT-CLI-WIN', 'F1', 1, 'm0', 'cli timeout larger than min_timeout', fn=_ok, min_timeout=0.5),\n"
                "]\n",
                encoding="utf-8",
            )
            res2 = self._run_cli(
                "--suites-dir",
                str(suites_dir),
                "--timeout",
                "2.0",
                "--json",
                str(json_out2),
                "--available",
            )
            self.assertEqual(res2.returncode, 0, res2.stdout + res2.stderr)
            report2 = json.loads(json_out2.read_text(encoding="utf-8"))
            self.assertEqual(report2["cases"][0]["metrics"]["ctx_timeout"], 2.0)
            self.assertEqual(report2["cases"][0]["metrics"]["cargo_timeout"], 2.0)
            self.assertEqual(report2["cases"][0]["metrics"]["probe_timeout"], 2.0)

    def test_verify_boundary_scripts_and_ci_rejects_unwired_and_zero_test_scripts(self) -> None:
        with tempfile.TemporaryDirectory(prefix="sp-bnd-", dir="/tmp") as tmp:
            fake_repo = Path(tmp)
            scripts_dir = fake_repo / "scripts"
            scripts_dir.mkdir(parents=True)
            (scripts_dir / "__init__.py").write_text("", encoding="utf-8")
            ci_yml = fake_repo / ".github" / "workflows" / "ci.yml"
            ci_yml.parent.mkdir(parents=True)

            ctx = E2EContext(
                repo_root=fake_repo,
                cargo=CargoRunner(fake_repo),
                capabilities=None,
                probe=ProbeRunner(fake_repo),
            )

            # 1. Unwired boundary script (not referenced in ci.yml, even if mentioned in comment) must fail.
            boundary_py = scripts_dir / "check_workspace_boundary.py"
            boundary_py.write_text("import sys\nsys.exit(0)\n", encoding="utf-8")
            ci_yml.write_text(
                "name: ci\njobs:\n  test:\n    steps:\n"
                "      # python3 scripts/check_workspace_boundary.py\n"
                "      - run: cargo test --workspace\n",
                encoding="utf-8",
            )
            unwired_res = _verify_boundary_scripts_and_ci(ctx)
            self.assertIsNotNone(unwired_res)
            assert unwired_res is not None
            self.assertEqual(unwired_res.status, "failed")
            self.assertIn("not referenced in .github/workflows/ci.yml", unwired_res.detail)

            # 2. Wired boundary script passes.
            ci_yml.write_text(
                "name: ci\njobs:\n  test:\n    steps:\n"
                "      - run: python3 scripts/check_workspace_boundary.py\n",
                encoding="utf-8",
            )
            self.assertIsNone(_verify_boundary_scripts_and_ci(ctx))

            # 3. Wired test_*.py boundary script with 0 tests ("Ran 0 tests") must fail.
            boundary_py.unlink()
            test_boundary_py = scripts_dir / "test_workspace_boundary.py"
            test_boundary_py.write_text(
                "import unittest\n\nclass EmptyBoundaryTest(unittest.TestCase):\n    pass\n",
                encoding="utf-8",
            )
            ci_yml.write_text(
                "name: ci\njobs:\n  test:\n    steps:\n"
                "      - run: python3 -m unittest scripts.test_workspace_boundary -v\n",
                encoding="utf-8",
            )
            zero_res = _verify_boundary_scripts_and_ci(ctx)
            self.assertIsNotNone(zero_res)
            assert zero_res is not None
            self.assertEqual(zero_res.status, "failed")
            self.assertIn("insufficient tests", zero_res.detail)

            # 4. Wired test_*.py boundary script with >= 1 test ("Ran 1 test") passes.
            test_boundary_py.write_text(
                "import unittest\n\n"
                "class RealBoundaryTest(unittest.TestCase):\n"
                "    def test_ok(self) -> None:\n"
                "        self.assertEqual(1 + 1, 2)\n",
                encoding="utf-8",
            )
            self.assertIsNone(_verify_boundary_scripts_and_ci(ctx))

            # 5. Legacy script presence still fails.
            legacy_py = scripts_dir / "check_gpui_patch.py"
            legacy_py.write_text("print('legacy')\n", encoding="utf-8")
            legacy_res = _verify_boundary_scripts_and_ci(ctx)
            self.assertIsNotNone(legacy_res)
            assert legacy_res is not None
            self.assertEqual(legacy_res.status, "failed")
            self.assertIn("check_gpui_patch.py", legacy_res.detail)


if __name__ == "__main__":
    unittest.main()
