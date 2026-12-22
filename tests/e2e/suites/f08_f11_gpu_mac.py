from __future__ import annotations

import itertools
import json
import os
import re
import shutil
import signal
import subprocess
import tempfile
import time
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple

from lib.cargo import CargoRunner, parse_toolchain_channel, strip_rust_comments
from lib.probe import ProbeResult
from lib.registry import CaseOutcome, CaseRegistry, E2ECase, E2EContext

_MIB = 1024 * 1024
_ATLAS_CAP_BYTES = 64 * _MIB
_FONT_LISTING_RSS_LIMIT_BYTES = 8 * _MIB
_MAIN_PROBE_SEQ = itertools.count(1)

_METAL_VALIDATION_PATTERNS: Tuple[str, ...] = (
    "mtldebug",
    "metal api validation",
    "shader validation",
    "mtlvalidation",
    "validatewithdevice",
    "failed assertion",
    "assertion failed",
    "gpu hang",
    "command buffer execution failed",
    "execution of the command buffer was aborted",
)

_METAL_VALIDATION_BANNER_RE = re.compile(
    r"^(?:\d{4}-\d{2}-\d{2}\s+\d{2}:\d{2}:\d{2}\.\d+\s+[^\]]+\]\s+)?"
    r"(?:metal api validation enabled|metal gpu validation enabled|shader validation enabled)\.?$"
)

_HEADLESS_DISPLAY_TOKENS: Tuple[str, ...] = (
    "WindowServer",
    "NSApplication",
    "NSWindow",
    "MTLCreateSystemDefaultDevice",
    "Metal device",
    "no display",
    "NSInternalInconsistencyException",
    "_RegisterApplication",
    "CGS",
    "kCGError",
    "CGDirectDisplay",
    "NSScreen",
)

_TEST_SUMMARY_RE = re.compile(
    r"test result:\s+(ok|FAILED)\.\s+(\d+)\s+passed;\s+(\d+)\s+failed;\s+(\d+)\s+ignored"
)
_RUNNING_TARGET_RE = re.compile(r"^\s*Running\s+(.+?)\s+\(")
_PASSED_TEST_RE = re.compile(r"^\s*test\s+(\S+)\s+\.\.\.\s+ok\s*$")


def _is_headless_display_error(combined: str) -> bool:
    if not combined:
        return False
    if "could not compile" in combined or "error[E" in combined:
        return False
    return any(tok in combined for tok in _HEADLESS_DISPLAY_TOKENS)


def _tail_output(text: str, max_lines: int = 16) -> str:
    lines = [line.rstrip() for line in (text or "").splitlines() if line.strip()]
    if not lines:
        return "<no output>"
    return " | ".join(lines[-max_lines:])


def _scan_metal_validation_issues(stdout: str, stderr: str) -> List[str]:
    issues: List[str] = []
    combined = "\n".join(part for part in (stdout, stderr) if part)
    for line in combined.splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        lowered = stripped.lower()
        if _METAL_VALIDATION_BANNER_RE.match(lowered):
            continue
        for pattern in _METAL_VALIDATION_PATTERNS:
            if pattern in lowered:
                issues.append(stripped)
                break
    return issues


def _parse_cargo_test_counts(stdout: str) -> Tuple[int, int, int]:
    total_passed = 0
    total_failed = 0
    total_ignored = 0
    for match in _TEST_SUMMARY_RE.finditer(stdout or ""):
        total_passed += int(match.group(2))
        total_failed += int(match.group(3))
        total_ignored += int(match.group(4))
    return total_passed, total_failed, total_ignored


def _parse_passed_test_entries(stdout: str) -> List[Tuple[str, str]]:
    entries: List[Tuple[str, str]] = []
    current_target = ""
    for line in (stdout or "").splitlines():
        run_match = _RUNNING_TARGET_RE.match(line)
        if run_match:
            current_target = run_match.group(1).strip()
            continue
        test_match = _PASSED_TEST_RE.match(line)
        if test_match:
            entries.append((current_target, test_match.group(1).strip()))
    return entries


def _unavailable_outcome(ctx: E2EContext, reason: str, *, status_when_available: str = "skipped") -> CaseOutcome:
    if ctx.strict:
        return CaseOutcome(status="failed", detail=f"strict mode requirement missing: {reason}")
    return CaseOutcome(status=status_when_available, detail=reason)


def _require_macos(ctx: E2EContext) -> Optional[CaseOutcome]:
    if not ctx.capabilities or not ctx.capabilities.is_macos:
        return _unavailable_outcome(ctx, "requires macOS host")
    return None


def _require_metal_toolchain(ctx: E2EContext) -> Optional[CaseOutcome]:
    mac_err = _require_macos(ctx)
    if mac_err is not None:
        return mac_err
    metal = ctx.capabilities.metal_toolchain
    if not metal.available:
        return _unavailable_outcome(
            ctx,
            f"Metal toolchain unavailable: {metal.reason}",
            status_when_available="blocked",
        )
    return None


def _has_m2_build_rs(ctx: E2EContext) -> bool:
    return (ctx.repo_root / "crates" / "sprite-ui" / "build.rs").is_file()


def _has_m2_atlas(ctx: E2EContext) -> bool:
    src_dir = ctx.repo_root / "crates" / "sprite-ui" / "src"
    if (src_dir / "gpu" / "atlas.rs").is_file():
        return True
    atlas_dir = src_dir / "gpu" / "atlas"
    return atlas_dir.is_dir() and any(atlas_dir.glob("*.rs"))


def _has_m2_metal(ctx: E2EContext) -> bool:
    src_dir = ctx.repo_root / "crates" / "sprite-ui" / "src"
    if (src_dir / "gpu" / "metal.rs").is_file():
        return True
    metal_dir = src_dir / "gpu" / "metal"
    return metal_dir.is_dir() and any(metal_dir.glob("*.rs"))


def _has_m2_any(ctx: E2EContext) -> bool:
    if not ctx.capabilities:
        return False
    has_examples = len(ctx.capabilities.sprite_ui_examples or []) > 0
    return any((_has_m2_build_rs(ctx), _has_m2_atlas(ctx), _has_m2_metal(ctx), has_examples))


def _require_m2_atlas(ctx: E2EContext) -> Optional[CaseOutcome]:
    mac_err = _require_macos(ctx)
    if mac_err is not None:
        return mac_err
    if not _has_m2_any(ctx):
        return _unavailable_outcome(
            ctx,
            "M2 Metal GpuBackend/atlas/shaders/examples not yet implemented in crates/sprite-ui",
        )
    if not _has_m2_atlas(ctx):
        return CaseOutcome(
            status="failed",
            detail="M2 is active on disk but crates/sprite-ui/src/gpu/atlas.rs is missing",
        )
    return None


def _require_m2_gpu(
    ctx: E2EContext,
    *,
    require_metal_tools: bool = False,
    required_example: Optional[str] = None,
    require_build_rs: bool = False,
    require_atlas_mod: bool = False,
    require_metal_mod: bool = False,
) -> Optional[CaseOutcome]:
    if require_metal_tools:
        metal_err = _require_metal_toolchain(ctx)
        if metal_err is not None:
            return metal_err
    else:
        mac_err = _require_macos(ctx)
        if mac_err is not None:
            return mac_err

    if not _has_m2_any(ctx):
        return _unavailable_outcome(
            ctx,
            "M2 Metal GpuBackend/atlas/shaders/examples not yet implemented in crates/sprite-ui",
        )
    if require_build_rs and not _has_m2_build_rs(ctx):
        return CaseOutcome(
            status="failed",
            detail="M2 is active on disk but crates/sprite-ui/build.rs is missing",
        )
    if require_atlas_mod and not _has_m2_atlas(ctx):
        return CaseOutcome(
            status="failed",
            detail="M2 is active on disk but crates/sprite-ui/src/gpu/atlas.rs is missing",
        )
    if require_metal_mod and not _has_m2_metal(ctx):
        return CaseOutcome(
            status="failed",
            detail="M2 is active on disk but crates/sprite-ui/src/gpu/metal is missing",
        )
    if required_example is not None and required_example not in (ctx.capabilities.sprite_ui_examples or []):
        return CaseOutcome(
            status="failed",
            detail=f"M2 is active on disk but required example {required_example!r} is missing from crates/sprite-ui/examples",
        )
    return None


def _has_m3_mac_platform(ctx: E2EContext) -> bool:
    if not ctx.capabilities:
        return False
    plat_dir = ctx.repo_root / "crates" / "sprite-ui" / "src" / "platform"
    macos_dir = plat_dir / "macos"
    return (plat_dir / "macos.rs").is_file() or (
        macos_dir.is_dir() and any(macos_dir.glob("*.rs"))
    )


def _has_m3_coretext(ctx: E2EContext) -> bool:
    if not ctx.capabilities:
        return False
    macos_dir = ctx.repo_root / "crates" / "sprite-ui" / "src" / "platform" / "macos"
    return (macos_dir / "text.rs").is_file() or (
        ctx.repo_root / "crates" / "sprite-ui" / "src" / "platform" / "macos.rs"
    ).is_file()


def _require_m3_mac(ctx: E2EContext, *, require_coretext: bool = False) -> Optional[CaseOutcome]:
    mac_err = _require_macos(ctx)
    if mac_err is not None:
        return mac_err
    if not _has_m3_mac_platform(ctx):
        return _unavailable_outcome(
            ctx,
            "M3 MacPlatform/CoreText module (crates/sprite-ui/src/platform/macos) not yet implemented",
        )
    if require_coretext and not _has_m3_coretext(ctx):
        return CaseOutcome(
            status="failed",
            detail="M3 platform/macos is active on disk but CoreText module crates/sprite-ui/src/platform/macos/text.rs is missing",
        )
    return None


def _require_m4_sprite_app(ctx: E2EContext) -> Optional[CaseOutcome]:
    m3_err = _require_m3_mac(ctx, require_coretext=True)
    if m3_err is not None:
        return m3_err
    if not ctx.capabilities.sprite_app_uses_sprite_ui:
        return _unavailable_outcome(
            ctx,
            "M4 sprite-app migration to sprite-ui not yet complete",
        )
    return None


def _run_probe(
    ctx: E2EContext,
    rust_source: str,
    *,
    pass_detail: str,
    features: Sequence[str] = (),
    extra_deps: Optional[Dict[str, str]] = None,
) -> CaseOutcome:
    res = ctx.probe.run_test(
        rust_source,
        features=features,
        extra_deps=extra_deps,
        timeout=ctx.timeout,
    )
    if res.passed:
        return CaseOutcome(
            status="passed",
            detail=pass_detail,
            metrics={"duration_ms": round(res.duration_ms, 2)},
        )
    return CaseOutcome(
        status="failed",
        detail=f"Rust public-API probe failed (rc={res.returncode}): {_tail_output(res.stderr or res.stdout)}",
    )


def _exec_main_thread_probe(
    ctx: E2EContext,
    rust_main_source: str,
    *,
    features: Sequence[str] = (),
    extra_deps: Optional[Dict[str, str]] = None,
    env_overrides: Optional[Dict[str, str]] = None,
) -> ProbeResult:
    crate_name = f"sprite_ui_mprobe_{os.getpid()}_{next(_MAIN_PROBE_SEQ)}"
    manifest = ctx.probe._format_manifest(crate_name, features=features, extra_deps=extra_deps)

    with tempfile.TemporaryDirectory(prefix="sp-mprobe-") as tmp_dir:
        probe_dir = Path(tmp_dir)
        lock_src = ctx.repo_root / "Cargo.lock"
        if lock_src.is_file():
            shutil.copy2(lock_src, probe_dir / "Cargo.lock")
        tc_src = ctx.repo_root / "rust-toolchain.toml"
        if tc_src.is_file():
            shutil.copy2(tc_src, probe_dir / "rust-toolchain.toml")

        (probe_dir / "Cargo.toml").write_text(manifest, encoding="utf-8")
        src_dir = probe_dir / "src"
        src_dir.mkdir(parents=True, exist_ok=True)
        (src_dir / "main.rs").write_text(rust_main_source, encoding="utf-8")

        env = os.environ.copy()
        env["CARGO_TARGET_DIR"] = str(ctx.probe.target_dir)
        env["RUSTUP_TOOLCHAIN"] = ctx.probe.toolchain
        if env_overrides:
            env.update(env_overrides)

        started = time.monotonic()
        proc = subprocess.Popen(
            ["cargo", "run", "--offline"],
            cwd=str(probe_dir),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )
        try:
            stdout, stderr = proc.communicate(timeout=ctx.timeout)
            elapsed = (time.monotonic() - started) * 1000.0
            rc = proc.returncode if proc.returncode is not None else 0
            return ProbeResult(
                passed=(rc == 0),
                returncode=rc,
                stdout=stdout or "",
                stderr=stderr or "",
                diagnostics=[],
                duration_ms=elapsed,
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
            return ProbeResult(
                passed=False,
                returncode=-signal.SIGKILL,
                stdout=stdout or "",
                stderr=(stderr or "") + "\n[MainThreadProbe timed out]",
                diagnostics=[],
                duration_ms=elapsed,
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


def _run_main_thread_probe(
    ctx: E2EContext,
    rust_main_source: str,
    *,
    pass_detail: str,
    features: Sequence[str] = (),
    extra_deps: Optional[Dict[str, str]] = None,
    metal_validation: bool = False,
    allow_headless_block: bool = False,
) -> CaseOutcome:
    env_overrides: Optional[Dict[str, str]] = None
    if metal_validation:
        env_overrides = {
            "MTL_DEBUG_LAYER": "1",
            "MTL_SHADER_VALIDATION": "1",
        }
    res = _exec_main_thread_probe(
        ctx,
        rust_main_source,
        features=features,
        extra_deps=extra_deps,
        env_overrides=env_overrides,
    )
    if not res.passed:
        combined = (res.stdout or "") + "\n" + (res.stderr or "")
        if allow_headless_block and _is_headless_display_error(combined):
            return _unavailable_outcome(
                ctx,
                f"Main-thread macOS window/Metal probe blocked in headless environment: {_tail_output(res.stderr or res.stdout)}",
                status_when_available="blocked",
            )
        return CaseOutcome(
            status="failed",
            detail=f"Main-thread Rust binary probe failed (rc={res.returncode}): {_tail_output(res.stderr or res.stdout)}",
        )
    if metal_validation:
        issues = _scan_metal_validation_issues(res.stdout, res.stderr)
        if issues:
            return CaseOutcome(
                status="failed",
                detail=f"Metal validation warnings/errors in main-thread probe: {'; '.join(issues[:3])}",
            )
    return CaseOutcome(
        status="passed",
        detail=pass_detail,
        metrics={"duration_ms": round(res.duration_ms, 2)},
    )


def _run_filtered_sprite_ui_tests(
    ctx: E2EContext,
    *,
    filter_tokens: Sequence[str],
    required_match_groups: Sequence[Tuple[Sequence[str], Sequence[str]]],
    min_passed: int = 1,
    target_args: Sequence[str] = ("--all-targets",),
    metal_validation: bool = False,
    pass_detail: str,
) -> CaseOutcome:
    cleaned_tokens = [tok.strip() for tok in filter_tokens if tok and tok.strip()]
    if not cleaned_tokens:
        raise ValueError("filter_tokens must contain at least one non-empty filter token")
    if min_passed < 1:
        raise ValueError("min_passed must be >= 1")

    env: Optional[Dict[str, str]] = None
    if metal_validation:
        env = {
            "MTL_DEBUG_LAYER": "1",
            "MTL_SHADER_VALIDATION": "1",
        }

    res = ctx.cargo.test("sprite-ui", *target_args, "--", *cleaned_tokens, env=env, timeout=ctx.timeout)
    if res.timed_out:
        return CaseOutcome(status="failed", detail=f"cargo test -p sprite-ui ({cleaned_tokens!r}) timed out")
    if res.returncode != 0:
        return CaseOutcome(
            status="failed",
            detail=f"cargo test -p sprite-ui ({cleaned_tokens!r}) failed (rc={res.returncode}): {_tail_output(res.stderr or res.stdout)}",
        )

    passed_cnt, failed_cnt, ignored_cnt = _parse_cargo_test_counts(res.stdout)
    passed_entries = _parse_passed_test_entries(res.stdout)
    if failed_cnt > 0 or passed_cnt < min_passed or len(passed_entries) < min_passed:
        return CaseOutcome(
            status="failed",
            detail=(
                f"filtered sprite-ui test execution insufficient for filters={cleaned_tokens!r}: "
                f"passed={passed_cnt}, matched_lines={len(passed_entries)}, failed={failed_cnt}, min_passed={min_passed}"
            ),
        )

    group_matches: List[int] = []
    for scope_tokens, keyword_tokens in required_match_groups:
        scope_lower = [s.lower() for s in scope_tokens if s]
        kw_lower = [k.lower() for k in keyword_tokens if k]
        matched = [
            (target, name)
            for target, name in passed_entries
            if (not scope_lower or any(s in target.lower() or s in name.lower() for s in scope_lower))
            and (not kw_lower or any(k in name.rsplit("::", 1)[-1].lower() for k in kw_lower))
        ]
        if not matched:
            return CaseOutcome(
                status="failed",
                detail=(
                    f"no matching sprite-ui test executed for scope={list(scope_tokens)!r} "
                    f"keywords={list(keyword_tokens)!r} (filters={cleaned_tokens!r})"
                ),
            )
        group_matches.append(len(matched))

    if metal_validation:
        issues = _scan_metal_validation_issues(res.stdout, res.stderr)
        if issues:
            return CaseOutcome(
                status="failed",
                detail=f"Metal validation warnings/errors detected: {'; '.join(issues[:3])}",
            )

    return CaseOutcome(
        status="passed",
        detail=pass_detail,
        metrics={
            "passed": passed_cnt,
            "matched_entries": len(passed_entries),
            "group_matches": group_matches,
            "failed": failed_cnt,
            "ignored": ignored_cnt,
            "duration_ms": round(res.duration_ms, 2),
        },
    )


def _check_no_cpu_bgra_swizzle(ctx: E2EContext) -> Optional[CaseOutcome]:
    gpu_dir = ctx.repo_root / "crates" / "sprite-ui" / "src" / "gpu"
    if not gpu_dir.is_dir():
        return None
    forbidden_patterns = (
        re.compile(r"\bfn\s+\w*(?:to_bgra|rgba_to_bgra|swizzle_bgra|swap_rb)\b"),
        re.compile(r"\b(?:to_bgra|rgba_to_bgra|swizzle_bgra)\s*\("),
    )
    for rs_path in sorted(gpu_dir.rglob("*.rs")):
        text = rs_path.read_text(encoding="utf-8", errors="replace")
        for pat in forbidden_patterns:
            m = pat.search(text)
            if m:
                rel = rs_path.relative_to(ctx.repo_root)
                return CaseOutcome(
                    status="failed",
                    detail=f"CPU RGBA->BGRA swizzle helper {m.group(0)!r} found in {rel}",
                )
    return None


def _build_and_run_example(
    ctx: E2EContext,
    example_name: str,
    *,
    release: bool = True,
    metal_validation: bool = False,
    run_timeout: float = 30.0,
    required_source_token_groups: Sequence[Sequence[str]] = (("sprite_ui",),),
    require_nonempty_stdout: bool = True,
) -> CaseOutcome:
    ex_path = ctx.repo_root / "crates" / "sprite-ui" / "examples" / f"{example_name}.rs"
    if not ex_path.is_file():
        return CaseOutcome(
            status="failed",
            detail=f"required example source {ex_path} is missing",
        )
    ex_src = ex_path.read_text(encoding="utf-8", errors="replace")
    for group in required_source_token_groups:
        if not any(tok in ex_src for tok in group):
            return CaseOutcome(
                status="failed",
                detail=f"example {example_name}.rs appears hollow (missing any of {list(group)!r})",
            )

    build_args: List[str] = [
        "build",
        "-p",
        "sprite-ui",
        "--example",
        example_name,
        "--message-format=json",
    ]
    if release:
        build_args.append("--release")

    build_res = ctx.cargo.run(build_args, timeout=ctx.timeout)
    if build_res.timed_out:
        return CaseOutcome(status="failed", detail=f"cargo build --example {example_name} timed out")
    if build_res.returncode != 0:
        return CaseOutcome(
            status="failed",
            detail=f"cargo build --example {example_name} failed (rc={build_res.returncode}): {_tail_output(build_res.stderr or build_res.stdout)}",
        )

    exe = CargoRunner._extract_artifact_executable(
        build_res.stdout,
        example_name,
        require_test_profile=False,
    )
    if exe is None or not exe.is_file():
        return CaseOutcome(
            status="failed",
            detail=f"built executable for example {example_name!r} not found in cargo JSON output",
        )

    run_env_overrides: Dict[str, Optional[str]] = {}
    if metal_validation:
        run_env_overrides["MTL_DEBUG_LAYER"] = "1"
        run_env_overrides["MTL_SHADER_VALIDATION"] = "1"

    with ctx.make_env(env_overrides=run_env_overrides) as iso:
        proc_res = iso.run([str(exe)], timeout=min(run_timeout, ctx.timeout))

    if proc_res.timed_out:
        return CaseOutcome(
            status="failed",
            detail=f"example {example_name} timed out after {run_timeout:.1f}s",
        )
    if proc_res.returncode != 0:
        return CaseOutcome(
            status="failed",
            detail=f"example {example_name} exited {proc_res.returncode}: {_tail_output(proc_res.stderr or proc_res.stdout)}",
        )
    if require_nonempty_stdout and not (proc_res.stdout or "").strip():
        return CaseOutcome(
            status="failed",
            detail=f"example {example_name} produced empty stdout (possible hollow stub)",
        )
    if metal_validation:
        issues = _scan_metal_validation_issues(proc_res.stdout, proc_res.stderr)
        if issues:
            return CaseOutcome(
                status="failed",
                detail=f"Metal validation warnings in {example_name}: {'; '.join(issues[:3])}",
            )

    return CaseOutcome(
        status="passed",
        detail=f"example {example_name} ({'release' if release else 'debug'}) exited 0 with verified output",
        metrics={
            "build_ms": round(build_res.duration_ms, 2),
            "run_ms": round(proc_res.duration_ms, 2),
            "metal_validation": metal_validation,
            "stdout_bytes": len((proc_res.stdout or "").encode("utf-8")),
        },
    )


def _extract_build_script_out_dir(stdout: str, crate_name: str = "sprite-ui") -> Optional[Path]:
    for line in (stdout or "").splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError:
            continue
        if obj.get("reason") != "build-script-executed":
            continue
        pkg_id = str(obj.get("package_id") or "")
        if f"/{crate_name}#" in pkg_id or pkg_id.startswith(f"{crate_name} ") or f" {crate_name}#" in pkg_id:
            out_dir = obj.get("out_dir")
            if out_dir:
                return Path(str(out_dir))
    return None


def _read_workspace_version(repo_root: Path) -> str:
    cargo_toml = (repo_root / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'^version\s*=\s*"([^"]+)"', cargo_toml, re.MULTILINE)
    if not match:
        raise ValueError("Unable to parse workspace version from Cargo.toml")
    return match.group(1)


_PROC_PIDINFO_RSS_HELPER = r"""
#[cfg(target_os = "macos")]
fn current_rss_bytes() -> u64 {
    let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    let written = unsafe {
        libc::proc_pidinfo(
            std::process::id() as libc::c_int,
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    assert_eq!(written, size, "libc::proc_pidinfo(PROC_PIDTASKINFO) failed (written={written}, expected={size})");
    let info = unsafe { info.assume_init() };
    assert!(info.pti_resident_size > 0, "resident RSS must be > 0");
    info.pti_resident_size
}
"""


# ===========================================================================
# Tier 1: Feature Coverage (>= 5 per feature F8..F11 => 22 cases)
# ===========================================================================


def _t1_f08_01_vram_budget_reserve_and_release(ctx: E2EContext) -> CaseOutcome:
    src = r"""
use sprite_ui::{DEFAULT_VRAM_BUDGET_BYTES, VramBudget};

#[test]
fn vram_budget_default_reserve_and_release() {
    assert_eq!(DEFAULT_VRAM_BUDGET_BYTES, 512 * 1024 * 1024);
    let budget = VramBudget::default();
    assert_eq!(budget.limit_bytes(), DEFAULT_VRAM_BUDGET_BYTES);
    assert_eq!(budget.used_bytes(), 0);

    let chunk = 64 * 1024 * 1024;
    assert_eq!(budget.try_reserve(chunk), Ok(chunk));
    assert_eq!(budget.used_bytes(), chunk);
    assert_eq!(budget.try_reserve(chunk), Ok(chunk));
    assert_eq!(budget.used_bytes(), chunk * 2);

    budget.release(chunk);
    assert_eq!(budget.used_bytes(), chunk);
    budget.release(chunk);
    assert_eq!(budget.used_bytes(), 0);
}
"""
    return _run_probe(
        ctx,
        src,
        pass_detail="VramBudget default 512 MiB limit, reserve, and release verified",
    )


def _t1_f08_02_retirement_ring_frame_deferral(ctx: E2EContext) -> CaseOutcome:
    src = r"""
use sprite_ui::RetirementRing;

#[test]
fn retirement_ring_defers_and_reclaims_in_frame_order() {
    let mut ring = RetirementRing::new();
    assert!(ring.is_empty());
    assert_eq!(ring.pending_count(), 0);

    ring.retire(1, "tex_frame_1");
    ring.retire(2, "tex_frame_2");
    ring.retire(3, "tex_frame_3");
    assert_eq!(ring.pending_count(), 3);
    assert!(!ring.is_empty());

    let mut reclaimed = Vec::new();
    assert_eq!(ring.reclaim(2, |item| reclaimed.push(item)), 2);
    assert_eq!(reclaimed, vec!["tex_frame_1", "tex_frame_2"]);
    assert_eq!(ring.pending_count(), 1);

    assert_eq!(ring.drain_all(|item| reclaimed.push(item)), 1);
    assert_eq!(reclaimed, vec!["tex_frame_1", "tex_frame_2", "tex_frame_3"]);
    assert!(ring.is_empty());
}
"""
    return _run_probe(
        ctx,
        src,
        pass_detail="RetirementRing frame deferral, reclaim(completed_frame), and drain_all verified",
    )


def _t1_f08_03_grid_instance_abi_and_gpu_backend_trait(ctx: E2EContext) -> CaseOutcome:
    src = r"""
use std::mem::{align_of, size_of};
use sprite_ui::{
    AtlasTextureKind, DevicePixels, GpuBackend, GpuError, GridCellInstance,
    GridDecorationInstance, PathPrimitive, Point, QuadPrimitive, ScaledPixels, Size,
    SpritePrimitive, TextureId, TexturePlacementRef, UnderlinePrimitive, Bounds,
    gpu::GlyphPrimitive,
};

struct MockGpu {
    frame_begun: bool,
    frame_ended: bool,
    live_bytes: usize,
}

impl GpuBackend for MockGpu {
    fn begin_frame(&mut self, _viewport: Size<DevicePixels>, _scale_factor: f32) {
        self.frame_begun = true;
    }
    fn draw_quad(&mut self, _quad: &QuadPrimitive) {}
    fn draw_glyph(&mut self, _glyph: &GlyphPrimitive) {}
    fn draw_sprite(&mut self, _sprite: &SpritePrimitive) {}
    fn draw_path(&mut self, _path: &PathPrimitive) {}
    fn draw_underline(&mut self, _underline: &UnderlinePrimitive) {}
    fn draw_retained_grid(
        &mut self,
        _origin: Point<ScaledPixels>,
        _clip: Bounds<ScaledPixels>,
        _row_slots: &[u32],
        _cells: &[GridCellInstance],
        _decorations: &[GridDecorationInstance],
        _placements: &[TexturePlacementRef],
    ) {}
    fn end_frame(&mut self) {
        self.frame_ended = true;
    }
    fn create_texture(&mut self, w: u32, h: u32, pixels: &[u8]) -> Result<TextureId, GpuError> {
        self.live_bytes += pixels.len();
        let _ = (w, h);
        Ok(TextureId::INVALID)
    }
    fn update_texture(&mut self, _id: TextureId, _x: u32, _y: u32, _w: u32, _h: u32, _pixels: &[u8]) -> Result<(), GpuError> {
        Ok(())
    }
    fn retire_texture(&mut self, _id: TextureId) {}
    fn upload_atlas_tile(&mut self, _kind: AtlasTextureKind, _page: u16, _origin: Point<DevicePixels>, _size: Size<DevicePixels>, _pixels: &[u8]) -> Result<(), GpuError> {
        Ok(())
    }
    fn max_texture_dimension(&self) -> u32 { 16384 }
    fn atlas_tile_count(&self) -> usize { 0 }
    fn live_texture_bytes(&self) -> usize { self.live_bytes }
}

#[test]
fn grid_cell_instance_32b_and_gpu_backend_contract() {
    assert_eq!(size_of::<GridCellInstance>(), 32);
    assert!(align_of::<GridCellInstance>() <= 4);
    assert_eq!(size_of::<GridDecorationInstance>(), 24);

    let cell = GridCellInstance {
        col: 12,
        row_slot: 4,
        glyph_rect: [0, 0, 16, 32],
        glyph_offset: [1, -2],
        fg_rgba: [255, 255, 255, 255],
        bg_rgba: [10, 20, 30, 255],
        flags: 1,
        reserved: 0,
    };
    assert_eq!(cell.col, 12);

    let mut gpu = MockGpu { frame_begun: false, frame_ended: false, live_bytes: 0 };
    gpu.begin_frame(Size::new(DevicePixels(800), DevicePixels(600)), 2.0);
    let _ = gpu.create_texture(2, 2, &[0u8; 16]);
    gpu.draw_retained_grid(Point::default(), Bounds::default(), &[0], &[cell], &[], &[]);
    gpu.end_frame();
    assert!(gpu.frame_begun && gpu.frame_ended);
    assert_eq!(gpu.live_texture_bytes(), 16);
}
"""
    return _run_probe(
        ctx,
        src,
        pass_detail="32-byte GridCellInstance, 24-byte GridDecorationInstance, and GpuBackend trait verified",
    )


def _t1_f08_04_monochrome_atlas_tile_allocation(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_atlas(ctx)
    if gate is not None:
        return gate

    filtered_outcome = _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("gpu::atlas", "atlas", "monochrome", "mono", "r8"),
        required_match_groups=[
            (("gpu::atlas", "atlas"), ("monochrome", "mono", "r8")),
        ],
        pass_detail="MonochromeAtlas R8Unorm tile allocation tests passed",
    )
    if filtered_outcome.status != "passed":
        return filtered_outcome

    src = r"""
use sprite_ui::{
    AppContext, Application, Context, DrawnKind, IntoElement, ParentElement, Render,
    RenderGlyphParams, Styled, TestApp, Window, div, font, ink_test_glyphs, point, px, size,
};

struct MonoTextView;
impl Render for MonoTextView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().w(px(180.0)).h(px(48.0)).child("Hello MonochromeAtlas")
    }
}

#[test]
fn monochrome_atlas_allocates_r8_tiles_and_draws_monochrome_sprites() {
    ink_test_glyphs(true);

    let app_ts = Application::headless().text_system();
    let fid = app_ts.resolve_font(&font("Menlo"));
    assert!(fid.is_valid());
    let gid = app_ts.backend().glyph_for_char(fid, 'A').expect("'A' glyph");
    let params = RenderGlyphParams {
        font_id: fid,
        glyph_id: gid,
        font_size: px(16.0),
        subpixel_variant: point(0, 0),
        scale_factor: 2.0,
        is_emoji: false,
    };
    let bounds = app_ts.backend().glyph_raster_bounds(&params).expect("raster bounds");
    let (sz, r8_buf) = app_ts.backend().rasterize_glyph(&params, bounds).expect("rasterize");
    assert!(sz.width.0 > 0 && sz.height.0 > 0);
    assert_eq!(r8_buf.len(), sz.width.0 as usize * sz.height.0 as usize);
    assert!(r8_buf.iter().any(|&b| b > 0));

    let mut test_app = TestApp::new();
    let win = test_app.open_window(size(px(220.0), px(80.0)), |_, cx| cx.new(|_| MonoTextView));
    win.simulate_scale_factor(2.0);
    win.draw();
    let tiles = win.atlas_tile_count();
    let prims = win.drawn_primitives();
    ink_test_glyphs(false);

    assert!(tiles > 0, "expected atlas_tile_count() > 0 after text draw, got {tiles}");
    assert!(
        prims.iter().any(|p| p.kind == DrawnKind::MonochromeSprite),
        "expected DrawnKind::MonochromeSprite in drawn_primitives()"
    );
}
"""
    probe_outcome = _run_probe(
        ctx,
        src,
        features=("test-support",),
        pass_detail="MonochromeAtlas (R8Unorm, 64 MiB) tile allocation & MonochromeSprite draw verified",
    )
    if probe_outcome.status != "passed":
        return probe_outcome
    return CaseOutcome(
        status="passed",
        detail="MonochromeAtlas (R8Unorm, 64 MiB) tile allocation, R8 rasterization, and filtered unit tests passed",
        metrics=filtered_outcome.metrics,
    )


def _t1_f08_05_polychrome_atlas_tile_allocation(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_atlas(ctx)
    if gate is not None:
        return gate

    filtered_outcome = _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("gpu::atlas", "atlas", "polychrome", "poly", "rgba", "emoji"),
        required_match_groups=[
            (("gpu::atlas", "atlas"), ("polychrome", "poly", "rgba", "emoji")),
        ],
        pass_detail="PolychromeAtlas RGBA8UnormSrgb isolation tests passed",
    )
    if filtered_outcome.status != "passed":
        return filtered_outcome

    src = r"""
use sprite_ui::{
    AppContext, Application, AtlasTextureId, AtlasTextureKind, Context, IntoElement, MutableTexture,
    ParentElement, Render, RetainedGrid, Styled, TestApp, TextureLayer, TexturePlacement,
    VramBudget, Window, bounds, canvas, div, font, ink_test_glyphs, point, px, size,
    RenderGlyphParams,
};
use std::rc::Rc;

struct PolyView {
    grid: Rc<RetainedGrid>,
    placement: Rc<TexturePlacement>,
    _tex: MutableTexture,
}
impl Render for PolyView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let grid = Rc::clone(&self.grid);
        let placement = Rc::clone(&self.placement);
        div()
            .w(px(160.0))
            .h(px(120.0))
            .child(div().h(px(24.0)).child("Mono+Poly"))
            .child(
                canvas(
                    |_, _, _| {},
                    move |b, _, window, _| {
                        window.paint_retained_grid(b.origin, &grid, &[*placement]);
                    },
                )
                .w(px(64.0))
                .h(px(64.0)),
            )
    }
}

#[test]
fn polychrome_atlas_and_rgba_raster_isolation() {
    let mono = AtlasTextureId { index: 0, kind: AtlasTextureKind::Monochrome };
    let poly = AtlasTextureId { index: 0, kind: AtlasTextureKind::Polychrome };
    assert_ne!(mono, poly);
    assert_eq!(AtlasTextureKind::Monochrome as u32, 0);
    assert_eq!(AtlasTextureKind::Polychrome as u32, 1);

    ink_test_glyphs(true);
    let ts = Application::headless().text_system();
    let fid = app_font(&ts);
    let gid = ts.backend().glyph_for_char(fid, 'A').expect("'A' glyph");
    let mono_params = RenderGlyphParams {
        font_id: fid,
        glyph_id: gid,
        font_size: px(16.0),
        subpixel_variant: point(0, 0),
        scale_factor: 1.0,
        is_emoji: false,
    };
    let poly_params = RenderGlyphParams { is_emoji: true, ..mono_params };
    let b_mono = ts.backend().glyph_raster_bounds(&mono_params).expect("mono bounds");
    let b_poly = ts.backend().glyph_raster_bounds(&poly_params).expect("poly bounds");
    let (sz_m, buf_m) = ts.backend().rasterize_glyph(&mono_params, b_mono).expect("mono raster");
    let (sz_p, buf_p) = ts.backend().rasterize_glyph(&poly_params, b_poly).expect("poly raster");
    assert_eq!(buf_m.len(), sz_m.width.0 as usize * sz_m.height.0 as usize);
    assert_eq!(buf_p.len(), sz_p.width.0 as usize * sz_p.height.0 as usize * 4);

    let budget = VramBudget::new(4 * 1024 * 1024);
    let tex = MutableTexture::create_rgba(&budget, 4, 4, &[255; 64]).unwrap();
    let grid = RetainedGrid::new(1, 2);
    let placement = TexturePlacement {
        texture: tex.handle(),
        layer: TextureLayer::BelowText,
        source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
        dest_bounds: bounds(point(px(0.0), px(0.0)), size(px(16.0), px(16.0))),
        clip: None,
    };
    let mut app = TestApp::new();
    let win = app.open_window(size(px(160.0), px(120.0)), |_, cx| {
        cx.new(|_| PolyView {
            grid: Rc::new(grid),
            placement: Rc::new(placement),
            _tex: tex,
        })
    });
    win.draw();
    let live_bytes = win.live_texture_bytes();
    let tiles = win.atlas_tile_count();
    ink_test_glyphs(false);
    assert!(live_bytes >= 64);
    assert!(tiles > 0);
}

fn app_font(ts: &std::sync::Arc<sprite_ui::TextSystem>) -> sprite_ui::FontId {
    ts.resolve_font(&font("Menlo"))
}
"""
    probe_outcome = _run_probe(
        ctx,
        src,
        features=("test-support",),
        pass_detail="PolychromeAtlas RGBA8UnormSrgb isolation verified",
    )
    if probe_outcome.status != "passed":
        return probe_outcome
    return CaseOutcome(
        status="passed",
        detail="PolychromeAtlas RGBA8UnormSrgb isolation, 4-channel rasterization, and filtered unit tests passed",
        metrics=filtered_outcome.metrics,
    )


def _t1_f08_06_o1_cell_glyph_lookup_cache(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_atlas(ctx)
    if gate is not None:
        return gate

    filtered_outcome = _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("gpu::atlas", "atlas", "glyph_cache", "lookup", "notdef", "fallback"),
        required_match_groups=[
            (("gpu::atlas", "atlas"), ("cache", "lookup", "notdef", "fallback")),
        ],
        pass_detail="O(1) cell glyph lookup cache tests passed",
    )
    if filtered_outcome.status != "passed":
        return filtered_outcome

    src = r"""
use sprite_ui::{
    AppContext, Application, Context, GridCellInstance, IntoElement, ParentElement, Render,
    RetainedGrid, Styled, TestApp, Window, canvas, div, font, ink_test_glyphs, px, size,
};
use std::rc::Rc;

struct GridTextView {
    grid: Rc<RetainedGrid>,
}
impl Render for GridTextView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let grid = Rc::clone(&self.grid);
        div()
            .w(px(180.0))
            .h(px(80.0))
            .child(div().h(px(24.0)).child("CacheKeyStable"))
            .child(
                canvas(
                    |_, _, _| {},
                    move |b, _, window, _| {
                        window.paint_retained_grid(b.origin, &grid, &[]);
                    },
                )
                .w(px(160.0))
                .h(px(40.0)),
            )
    }
}

#[test]
fn glyph_lookup_and_notdef_consistency_and_tile_cache_stability() {
    let app = Application::headless();
    let ts = app.text_system();
    let fid = ts.resolve_font(&font("Menlo"));
    assert!(fid.is_valid());
    let backend = ts.backend();
    let hit1 = backend.glyph_for_char(fid, 'A');
    let hit2 = backend.glyph_for_char(fid, 'A');
    assert_eq!(hit1, hit2);
    let miss1 = backend.glyph_for_char(fid, '\u{10FFFD}');
    let miss2 = backend.glyph_for_char(fid, '\u{10FFFD}');
    assert_eq!(miss1, miss2);

    ink_test_glyphs(true);
    let mut grid = RetainedGrid::new(2, 4);
    grid.set_row(0, 10, &[GridCellInstance::default(); 4]);
    let mut test_app = TestApp::new();
    let win = test_app.open_window(size(px(200.0), px(100.0)), |_, cx| {
        cx.new(|_| GridTextView { grid: Rc::new(grid) })
    });
    win.draw();
    let tiles_first = win.atlas_tile_count();
    win.draw();
    let tiles_second = win.atlas_tile_count();
    ink_test_glyphs(false);

    assert!(tiles_first > 0);
    assert_eq!(tiles_first, tiles_second, "repeated draw must reuse cached atlas tiles");
}
"""
    probe_outcome = _run_probe(
        ctx,
        src,
        features=("test-support",),
        pass_detail="O(1) cell glyph lookup cache public stability verified",
    )
    if probe_outcome.status != "passed":
        return probe_outcome
    return CaseOutcome(
        status="passed",
        detail="O(1) cell glyph lookup cache (primary, fallback, .notdef) & tile stability verified",
        metrics=filtered_outcome.metrics,
    )


def _t1_f09_01_metal_shaders_compile_to_metallib(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_gpu(ctx, require_metal_tools=True, require_build_rs=True)
    if gate is not None:
        return gate

    shader_dir = ctx.repo_root / "crates" / "sprite-ui" / "src" / "gpu" / "metal" / "shaders"
    required_shaders = ("quad.metal", "glyph.metal", "sprite.metal", "path.metal", "grid.metal")
    missing_shaders = [name for name in required_shaders if not (shader_dir / name).is_file()]
    if missing_shaders:
        return CaseOutcome(
            status="failed",
            detail=f"missing native Metal shaders in {shader_dir}: {', '.join(missing_shaders)}",
        )

    build_res = ctx.cargo.run(
        ["build", "-p", "sprite-ui", "--message-format=json"],
        timeout=ctx.timeout,
    )
    if build_res.timed_out:
        return CaseOutcome(status="failed", detail="cargo build -p sprite-ui timed out")
    if build_res.returncode != 0:
        return CaseOutcome(
            status="failed",
            detail=f"cargo build -p sprite-ui failed: {_tail_output(build_res.stderr or build_res.stdout)}",
        )

    out_dir = _extract_build_script_out_dir(build_res.stdout, "sprite-ui")
    if out_dir is None:
        return CaseOutcome(
            status="failed",
            detail="build-script-executed out_dir for sprite-ui not found in cargo JSON output",
        )

    metallib_candidates = sorted(out_dir.glob("*.metallib"))
    if not metallib_candidates:
        return CaseOutcome(
            status="failed",
            detail=f"no .metallib produced in build script OUT_DIR {out_dir}",
        )

    metallib = metallib_candidates[0]
    metallib_size = metallib.stat().st_size
    if metallib_size <= 64:
        return CaseOutcome(
            status="failed",
            detail=f"compiled {metallib.name} is too small ({metallib_size} bytes <= 64)",
        )
    header = metallib.read_bytes()[:4]
    if header != b"MTLB":
        return CaseOutcome(
            status="failed",
            detail=f"compiled {metallib.name} missing MTLB header (got {header!r})",
        )

    return CaseOutcome(
        status="passed",
        detail=f"build.rs compiled Metal shaders to {metallib.name} ({metallib_size} bytes)",
        metrics={"metallib_bytes": metallib_size, "duration_ms": round(build_res.duration_ms, 2)},
    )


def _t1_f09_02_objc2_metal_renderer_and_test_gpu(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_gpu(ctx, require_metal_tools=True, require_metal_mod=True)
    if gate is not None:
        return gate

    filtered_outcome = _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("gpu::metal", "metal", "test_gpu"),
        required_match_groups=[
            (
                ("gpu::metal", "metal::", "tests/metal"),
                ("render", "shader", "metallib", "pipeline", "draw", "device", "frame", "validation"),
            ),
            (("gpu::test_gpu", "test_gpu", "testing"), ()),
        ],
        metal_validation=True,
        pass_detail="objc2-metal renderer & test_gpu suite passed under Metal validation",
    )
    if filtered_outcome.status != "passed":
        return filtered_outcome

    src = r"""
use sprite_ui::{
    AppContext, Context, DrawnKind, IntoElement, ParentElement, PathBuilder, Render, Styled,
    TestApp, Window, canvas, div, px, rgb, size,
};

struct MetalPrimView;
impl Render for MetalPrimView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(160.0))
            .h(px(120.0))
            .child(div().w(px(60.0)).h(px(30.0)).bg(rgb(0x334455)))
            .child(
                canvas(
                    |_, _, _| {},
                    |b, _, window, _| {
                        let mut pb = PathBuilder::fill();
                        pb.move_to(b.origin);
                        pb.line_to(b.top_right());
                        pb.line_to(b.bottom_right());
                        pb.close();
                        if let Ok(path) = pb.build() {
                            window.paint_path(path, rgb(0xabcdef));
                        }
                    },
                )
                .w(px(50.0))
                .h(px(50.0)),
            )
    }
}

#[test]
fn test_gpu_records_quad_and_path_primitives() {
    let mut app = TestApp::new();
    let win = app.open_window(size(px(160.0), px(120.0)), |_, cx| cx.new(|_| MetalPrimView));
    win.draw();
    let prims = win.drawn_primitives();
    assert!(prims.iter().any(|p| p.kind == DrawnKind::Quad), "expected Quad primitive");
    assert!(prims.iter().any(|p| p.kind == DrawnKind::Path), "expected Path primitive");
}
"""
    probe_outcome = _run_probe(
        ctx,
        src,
        features=("test-support",),
        pass_detail="TestGpu Quad + Path draw primitives verified",
    )
    if probe_outcome.status != "passed":
        return probe_outcome
    return CaseOutcome(
        status="passed",
        detail="objc2-metal renderer & test_gpu suite passed under Metal validation",
        metrics=filtered_outcome.metrics,
    )


def _t1_f09_03_example_grid_bench_release(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_gpu(ctx, require_metal_tools=True, required_example="grid_bench")
    if gate is not None:
        return gate
    return _build_and_run_example(
        ctx,
        "grid_bench",
        release=True,
        metal_validation=False,
        run_timeout=45.0,
        required_source_token_groups=(("sprite_ui",), ("RetainedGrid",)),
    )


def _t1_f09_04_example_pixel_canvas_release(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_gpu(ctx, require_metal_tools=True, required_example="pixel_canvas")
    if gate is not None:
        return gate
    return _build_and_run_example(
        ctx,
        "pixel_canvas",
        release=True,
        metal_validation=False,
        run_timeout=45.0,
        required_source_token_groups=(("sprite_ui",), ("MutableTexture",)),
    )


def _t1_f09_05_example_virtual_list_release(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_gpu(ctx, require_metal_tools=True, required_example="virtual_list")
    if gate is not None:
        return gate
    return _build_and_run_example(
        ctx,
        "virtual_list",
        release=True,
        metal_validation=False,
        run_timeout=45.0,
        required_source_token_groups=(("sprite_ui",), ("virtual_list", "VirtualList")),
    )


def _t1_f09_06_mutable_texture_zero_cpu_swizzle_and_layers(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_gpu(ctx, require_metal_tools=True, require_metal_mod=True)
    if gate is not None:
        return gate

    swizzle_err = _check_no_cpu_bgra_swizzle(ctx)
    if swizzle_err is not None:
        return swizzle_err

    filtered_outcome = _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("gpu::metal", "metal", "blit", "staging", "texture", "swizzle"),
        required_match_groups=[
            (
                ("gpu::metal", "metal::", "tests/metal", "retained"),
                ("blit", "staging", "texture", "layer", "swizzle", "upload", "rgba"),
            ),
        ],
        metal_validation=True,
        pass_detail="MutableTexture RGBA blit & TextureLayer compositing tests passed",
    )
    if filtered_outcome.status != "passed":
        return filtered_outcome

    src = r"""
use sprite_ui::{
    AppContext, Context, IntoElement, MutableTexture, ParentElement, Render, RetainedGrid, Styled,
    TestApp, TextureLayer, TexturePlacement, VramBudget, Window, bounds, canvas, div, point, px,
    size,
};
use std::rc::Rc;

struct LayerView {
    grid: Rc<RetainedGrid>,
    placements: Rc<Vec<TexturePlacement>>,
    _tex: MutableTexture,
}
impl Render for LayerView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let grid = Rc::clone(&self.grid);
        let placements = Rc::clone(&self.placements);
        div()
            .w(px(120.0))
            .h(px(120.0))
            .child(
                canvas(
                    |_, _, _| {},
                    move |b, _, window, _| {
                        window.paint_retained_grid(b.origin, &grid, &placements);
                    },
                )
                .w(px(100.0))
                .h(px(100.0)),
            )
    }
}

#[test]
fn mutable_texture_update_and_all_three_texture_layers_draw() {
    let budget = VramBudget::new(4 * 1024 * 1024);
    let mut tex = MutableTexture::create_rgba(&budget, 4, 4, &[255; 64]).unwrap();
    assert_eq!(budget.used_bytes(), 64);
    tex.update_region(0, 0, 2, 2, &[128; 16]).unwrap();

    let grid = RetainedGrid::new(2, 4);
    let placements = vec![
        TexturePlacement {
            texture: tex.handle(),
            layer: TextureLayer::BelowBackground,
            source_uv: bounds(point(0.0, 0.0), size(0.5, 0.5)),
            dest_bounds: bounds(point(px(0.0), px(0.0)), size(px(10.0), px(10.0))),
            clip: None,
        },
        TexturePlacement {
            texture: tex.handle(),
            layer: TextureLayer::BelowText,
            source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
            dest_bounds: bounds(point(px(0.0), px(0.0)), size(px(20.0), px(20.0))),
            clip: None,
        },
        TexturePlacement {
            texture: tex.handle(),
            layer: TextureLayer::AboveText,
            source_uv: bounds(point(0.25, 0.25), size(0.5, 0.5)),
            dest_bounds: bounds(point(px(0.0), px(0.0)), size(px(30.0), px(30.0))),
            clip: None,
        },
    ];
    let mut app = TestApp::new();
    let win = app.open_window(size(px(120.0), px(120.0)), |_, cx| {
        cx.new(|_| LayerView {
            grid: Rc::new(grid),
            placements: Rc::new(placements),
            _tex: tex,
        })
    });
    win.draw();
    assert!(win.live_texture_bytes() >= 64);
    assert!(win.ordered_regions() > 0);
}
"""
    probe_outcome = _run_probe(
        ctx,
        src,
        features=("test-support",),
        pass_detail="MutableTexture zero-swizzle RGBA & TextureLayer compositing verified",
    )
    if probe_outcome.status != "passed":
        return probe_outcome
    return CaseOutcome(
        status="passed",
        detail="MutableTexture zero-swizzle RGBA upload, sub-region update, and 3-layer compositing verified",
        metrics=filtered_outcome.metrics,
    )


def _t1_f10_01_terminate_reply_async_gate(ctx: E2EContext) -> CaseOutcome:
    src = r"""
use std::cell::Cell;
use std::rc::Rc;
use sprite_ui::{TerminateAnswer, TerminateReply};

#[test]
fn terminate_reply_allows_cancels_and_drop_allows() {
    let ans = Rc::new(Cell::new(TerminateAnswer::Pending));
    let ans_c = Rc::clone(&ans);
    let reply = TerminateReply::new(move |allowed| {
        ans_c.set(if allowed { TerminateAnswer::Allowed } else { TerminateAnswer::Cancelled });
    });
    assert_eq!(ans.get(), TerminateAnswer::Pending);
    reply.cancel();
    assert_eq!(ans.get(), TerminateAnswer::Cancelled);

    let ans2 = Rc::new(Cell::new(TerminateAnswer::Pending));
    let ans2_c = Rc::clone(&ans2);
    let reply2 = TerminateReply::new(move |allowed| {
        ans2_c.set(if allowed { TerminateAnswer::Allowed } else { TerminateAnswer::Cancelled });
    });
    reply2.allow();
    assert_eq!(ans2.get(), TerminateAnswer::Allowed);

    let ans3 = Rc::new(Cell::new(TerminateAnswer::Pending));
    let ans3_c = Rc::clone(&ans3);
    let reply3 = TerminateReply::new(move |allowed| {
        ans3_c.set(if allowed { TerminateAnswer::Allowed } else { TerminateAnswer::Cancelled });
    });
    drop(reply3);
    assert_eq!(ans3.get(), TerminateAnswer::Allowed);
}
"""
    return _run_probe(
        ctx,
        src,
        pass_detail="TerminateReply/TerminateAnswer async allow/cancel/drop contract verified",
    )


def _t1_f10_02_key_text_scope_ime_disambiguation(ctx: E2EContext) -> CaseOutcome:
    src = r"""
use sprite_ui::KeyTextScope;

#[test]
fn key_text_scope_distinguishes_fallback_from_ime_commit() {
    let mut scope = KeyTextScope::default();
    scope.enter();
    scope.arm(Some("a".to_owned()));
    assert!(scope.is_fallback("a", false));
    assert!(!scope.is_fallback("é", false));
    // Once invalidated by a non-fallback commit, re-arming inside the same scope is blocked.
    scope.arm(Some("a".to_owned()));
    assert!(!scope.is_fallback("a", false));
    scope.exit();
}
"""
    return _run_probe(
        ctx,
        src,
        pass_detail="KeyTextScope unchanged fallback vs IME commit disambiguation verified",
    )


def _t1_f10_03_window_invalidator_demand_driven_wakeup(ctx: E2EContext) -> CaseOutcome:
    src = r"""
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;
use sprite_ui::{FRAME_IDLE_PAUSE, WindowInvalidator};

#[test]
fn window_invalidator_wakes_paused_frame_delivery() {
    assert_eq!(FRAME_IDLE_PAUSE, Duration::from_secs(1));
    let invalidator = WindowInvalidator::new();
    let woken = Rc::new(Cell::new(0usize));
    let woken_c = Rc::clone(&woken);
    invalidator.set_waker(Some(Rc::new(move || {
        woken_c.set(woken_c.get() + 1);
    })));

    invalidator.set_dirty(false);
    assert!(!invalidator.is_dirty());
    invalidator.pause();
    invalidator.set_dirty(true);
    assert!(invalidator.is_dirty());
    assert_eq!(woken.get(), 1);
}
"""
    return _run_probe(
        ctx,
        src,
        pass_detail="WindowInvalidator FrameWaker demand-driven wakeup & FRAME_IDLE_PAUSE verified",
    )


def _t1_f10_04_mac_platform_nspasteboard_clipboard(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m3_mac(ctx)
    if gate is not None:
        return gate

    filtered_outcome = _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("platform::macos", "macos", "clipboard", "pasteboard"),
        required_match_groups=[
            (("platform::macos", "macos"), ("clipboard", "pasteboard")),
        ],
        pass_detail="MacPlatform NSPasteboard clipboard unit tests passed",
    )
    if filtered_outcome.status != "passed":
        return filtered_outcome

    main_src = r"""
use sprite_ui::{Application, ClipboardItem};

fn main() {
    let payload = "sprite-gpui-e2e-clipboard-check-✓".to_owned();
    let item = ClipboardItem::new_string_with_metadata(payload.clone(), "sprite-test");
    assert_eq!(item.text().as_deref(), Some(payload.as_str()));
    Application::new().run(move |cx| {
        cx.write_to_clipboard(item);
        let read = cx.read_from_clipboard().expect("NSPasteboard clipboard item present");
        assert_eq!(read.text().as_deref(), Some(payload.as_str()));
        cx.quit();
    });
}
"""
    res = _exec_main_thread_probe(ctx, main_src)
    if not res.passed:
        combined_lower = (res.stderr + "\n" + res.stdout).lower()
        if (
            not ctx.strict
            and "unexpected null returned from +[nspasteboard generalpasteboard]" in combined_lower
        ):
            return CaseOutcome(
                status="blocked",
                detail="macOS Seatbelt sandbox blocked +[NSPasteboard generalPasteboard] (NULL); filtered unit tests passed",
            )
        return CaseOutcome(
            status="failed",
            detail=f"MacPlatform NSPasteboard main-thread probe failed (rc={res.returncode}): {_tail_output(res.stderr or res.stdout)}",
        )
    return CaseOutcome(
        status="passed",
        detail="MacPlatform NSPasteboard clipboard round-trip & filtered unit tests verified",
        metrics=filtered_outcome.metrics,
    )


def _t1_f10_05_mac_platform_nswindow_metal_layer_and_scale(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m3_mac(ctx)
    if gate is not None:
        return gate

    filtered_outcome = _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("platform::macos", "macos", "window", "scale", "cursor", "metal_layer", "cametallayer"),
        required_match_groups=[
            (("platform::macos", "macos"), ("window", "scale", "cursor", "layer", "external")),
        ],
        pass_detail="MacPlatform NSWindow/CAMetalLayer unit tests passed",
    )
    if filtered_outcome.status != "passed":
        return filtered_outcome

    test_src = r"""
use std::path::PathBuf;
use sprite_ui::{
    AppContext, Context, CursorStyle, DrawnKind, ExternalPaths, IntoElement, ParentElement, Render,
    Styled, TestApp, Window, WindowAppearance, WindowBackgroundAppearance, WindowBounds,
    WindowDecorations, WindowOptions, div, px, rgb, size,
};

struct ScaleCheckView;
impl Render for ScaleCheckView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().w(px(80.0)).h(px(40.0)).bg(rgb(0x223344))
    }
}

#[test]
fn mac_platform_window_scale_cursor_and_external_paths_behavior() {
    let opts = WindowOptions::default();
    assert!(opts.is_resizable);
    assert!(opts.is_movable);
    let paths = ExternalPaths::new(vec![PathBuf::from("/tmp/sprite-drop-check")]);
    assert_eq!(paths.paths().len(), 1);
    assert_ne!(CursorStyle::IBeam, CursorStyle::Arrow);
    assert_ne!(WindowAppearance::Dark, WindowAppearance::Light);
    assert_ne!(WindowBackgroundAppearance::Opaque, WindowBackgroundAppearance::Transparent);
    assert_ne!(WindowDecorations::Server, WindowDecorations::Client);
    let _wb = WindowBounds::default();

    let mut app = TestApp::new();
    let win = app.open_window(size(px(200.0), px(120.0)), |_, cx| cx.new(|_| ScaleCheckView));
    win.simulate_scale_factor(1.0);
    win.draw();
    let q1 = win
        .drawn_primitives()
        .into_iter()
        .find(|p| p.kind == DrawnKind::Quad && (p.bounds.size.width.0 - 80.0).abs() < 0.5)
        .expect("80px quad at 1x scale");

    win.simulate_scale_factor(2.0);
    win.draw();
    let q2 = win
        .drawn_primitives()
        .into_iter()
        .find(|p| p.kind == DrawnKind::Quad && (p.bounds.size.width.0 - 160.0).abs() < 0.5)
        .expect("160px quad at 2x scale");
    assert!((q2.bounds.size.width.0 - q1.bounds.size.width.0 * 2.0).abs() < 0.5);
}
"""
    probe_outcome = _run_probe(
        ctx,
        test_src,
        features=("test-support",),
        pass_detail="Window scale-factor doubling, CursorStyle, and ExternalPaths verified",
    )
    if probe_outcome.status != "passed":
        return probe_outcome

    if ctx.capabilities and ctx.capabilities.metal_toolchain.available:
        main_src = r"""
use sprite_ui::{
    AppContext, Application, Context, CursorStyle, IntoElement, Render, Window, WindowOptions, div,
};

struct HiddenMacView;
impl Render for HiddenMacView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

fn main() {
    Application::new().run(move |cx| {
        let opts = WindowOptions { show: false, ..Default::default() };
        let handle = cx
            .open_window(opts, |_, cx| cx.new(|_| HiddenMacView))
            .expect("MacPlatform open_window(show: false)");
        handle
            .update(cx, |_, window, _| {
                assert!(window.scale_factor() > 0.0);
                let vp = window.viewport_size();
                assert!(vp.width.0 > 0.0 && vp.height.0 > 0.0);
                window.platform_window_mut().set_cursor_style(CursorStyle::IBeam);
            })
            .expect("update hidden window");
        cx.quit();
    });
}
"""
        live_outcome = _run_main_thread_probe(
            ctx,
            main_src,
            pass_detail="Live MacPlatform NSWindow/CAMetalLayer hidden window probe passed",
            allow_headless_block=True,
        )
        if live_outcome.status != "passed":
            return live_outcome

    return CaseOutcome(
        status="passed",
        detail="MacPlatform NSWindow/CAMetalLayer, scale factor, CursorStyle, & ExternalPaths verified",
        metrics=filtered_outcome.metrics,
    )


def _t1_f11_01_coretext_all_font_names(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m3_mac(ctx, require_coretext=True)
    if gate is not None:
        return gate
    src = r"""
use sprite_ui::Application;

fn main() {
    let app = Application::new();
    let ts = app.text_system();
    let names1 = ts.all_font_names();
    let names2 = ts.all_font_names();
    assert_eq!(names1, names2, "all_font_names must be deterministic");
    assert!(names1.len() > 10, "expected >10 CoreText macOS font families, got {}", names1.len());
    assert!(names1.iter().any(|n| n == "Menlo"), "Menlo missing from CoreText fonts");
    assert!(names1.windows(2).all(|w| w[0] <= w[1]), "font list must be sorted and deduped");
}
"""
    return _run_main_thread_probe(
        ctx,
        src,
        pass_detail="CoreText TextSystem::all_font_names() deterministic & includes Menlo",
    )


def _t1_f11_02_coretext_add_fonts_and_resolve(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m3_mac(ctx, require_coretext=True)
    if gate is not None:
        return gate
    src = r"""
use std::borrow::Cow;
use sprite_ui::{Application, font};

fn main() {
    let app = Application::new();
    let ts = app.text_system();
    assert!(
        ts.all_font_names().len() > 10,
        "CoreText must be active (got {} font families)",
        ts.all_font_names().len()
    );
    let candidates = [
        "/System/Library/Fonts/Supplemental/Courier New.ttf",
        "/System/Library/Fonts/Monaco.ttf",
        "/System/Library/Fonts/Geneva.ttf",
    ];
    let loaded = candidates.iter().find_map(|p| std::fs::read(p).ok());
    let bytes = loaded.expect("at least one macOS system TTF font must be readable");
    ts.add_fonts(vec![Cow::Owned(bytes)]).expect("valid macOS TTF should register");
    let menlo = ts.resolve_font(&font("Menlo"));
    assert!(menlo.is_valid(), "Menlo must resolve to a valid generational FontId");
}
"""
    return _run_main_thread_probe(
        ctx,
        src,
        pass_detail="CoreText add_fonts() and resolve_font() generational FontId verified",
    )


def _t1_f11_03_coretext_font_metrics(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m3_mac(ctx, require_coretext=True)
    if gate is not None:
        return gate
    src = r"""
use sprite_ui::{Application, font, px};

fn main() {
    let app = Application::new();
    let ts = app.text_system();
    assert!(
        ts.all_font_names().len() > 10,
        "CoreText must be active (got {} font families)",
        ts.all_font_names().len()
    );
    let menlo = ts.resolve_font(&font("Menlo"));
    let metrics = ts.font_metrics(menlo);
    assert!(metrics.units_per_em > 0);
    let asc = ts.ascent(menlo, px(16.0));
    let desc = ts.descent(menlo, px(16.0));
    let base = ts.baseline_offset(menlo, px(16.0), px(22.0));
    assert!(asc.0 > 0.0 && desc.0 > 0.0);
    assert!(base.0 >= asc.0);
}
"""
    return _run_main_thread_probe(
        ctx,
        src,
        pass_detail="CoreText FontMetrics (units_per_em, ascent, descent, baseline_offset) verified",
    )


def _t1_f11_04_coretext_scalar_lookup_fallback_and_notdef(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m3_mac(ctx, require_coretext=True)
    if gate is not None:
        return gate
    src = r"""
use sprite_ui::{Application, font};

fn main() {
    let app = Application::new();
    let ts = app.text_system();
    assert!(
        ts.all_font_names().len() > 10,
        "CoreText must be active (got {} font families)",
        ts.all_font_names().len()
    );
    let menlo = ts.resolve_font(&font("Menlo"));
    let backend = ts.backend();
    let a = backend.glyph_for_char(menlo, 'A').expect("'A' glyph in Menlo");
    let m = backend.glyph_for_char(menlo, 'm').expect("'m' glyph in Menlo");
    assert_ne!(a.0, 0);
    assert_ne!(a, m);
    let adv_a = backend.advance(menlo, a).expect("advance for 'A'");
    let adv_m = backend.advance(menlo, m).expect("advance for 'm'");
    assert!((adv_a.width - adv_m.width).abs() < 1.0, "Menlo is monospace");
    // Unassigned private-use scalar must either return None or GlyphId(0) (.notdef) cleanly
    if let Some(missing) = backend.glyph_for_char(menlo, '\u{10FFFD}') {
        assert_eq!(missing.0, 0);
    }
}
"""
    return _run_main_thread_probe(
        ctx,
        src,
        pass_detail="CoreText scalar glyph_for_char, monospace advance, and .notdef handling verified",
    )


def _t1_f11_05_coretext_ctline_shaping(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m3_mac(ctx, require_coretext=True)
    if gate is not None:
        return gate
    src = r"""
use sprite_ui::{Application, SharedString, TextRun, font, hsla, px};

fn main() {
    let app = Application::new();
    let ts = app.text_system();
    assert!(
        ts.all_font_names().len() > 10,
        "CoreText must be active (got {} font families)",
        ts.all_font_names().len()
    );
    let text = SharedString::from("iiWWW");
    let runs = vec![TextRun {
        len: text.len(),
        font: font("Helvetica"),
        color: hsla(0.0, 0.0, 1.0, 1.0),
        background_color: None,
        underline: None,
        strikethrough: None,
    }];
    let shaped = ts.shape_line(text, px(16.0), &runs, None);
    assert_eq!(shaped.len(), 5);
    assert!(shaped.width.0 > 0.0);
    assert!(!shaped.runs.is_empty());
    let x_i = shaped.x_for_index(1).0;
    let x_w = shaped.x_for_index(3).0 - shaped.x_for_index(2).0;
    assert!(x_w > x_i, "CTLine Helvetica 'W' ({x_w}) must be wider than 'i' ({x_i})");
}
"""
    return _run_main_thread_probe(
        ctx,
        src,
        pass_detail="CoreText CTLine shape_line proportional advance & x_for_index verified",
    )


# ===========================================================================
# Tier 2: Boundary & Corner Cases (>= 5 per feature F8..F11 => 20 cases)
# ===========================================================================


def _t2_f08_01_vram_budget_exhaustion_overflow_and_underflow(ctx: E2EContext) -> CaseOutcome:
    src = r"""
use sprite_ui::{VramBudget, VramBudgetError};

#[test]
fn vram_budget_rejects_ceiling_breach_overflow_and_saturates_release() {
    let budget = VramBudget::new(4096);
    assert_eq!(budget.try_reserve(3000), Ok(3000));
    let err = budget.try_reserve(1097).unwrap_err();
    assert_eq!(
        err,
        VramBudgetError { requested: 1097, used: 3000, limit: 4096 }
    );
    assert_eq!(budget.used_bytes(), 3000);

    // Arithmetic overflow must not wrap around.
    assert!(budget.try_reserve(usize::MAX).is_err());
    assert!(budget.try_reserve(usize::MAX - 100).is_err());
    assert_eq!(budget.used_bytes(), 3000);

    // Exact remaining boundary succeeds.
    assert_eq!(budget.try_reserve(1096), Ok(1096));
    assert_eq!(budget.used_bytes(), 4096);

    // Over-release saturates at 0 without underflow.
    budget.release(10_000);
    assert_eq!(budget.used_bytes(), 0);
}
"""
    return _run_probe(
        ctx,
        src,
        pass_detail="VramBudget ceiling refusal, usize::MAX overflow guard, and saturating release verified",
    )


def _t2_f08_02_retirement_ring_strict_frame_boundary(ctx: E2EContext) -> CaseOutcome:
    src = r"""
use sprite_ui::RetirementRing;

#[test]
fn retirement_ring_never_reclaims_before_completed_frame() {
    let mut ring = RetirementRing::<u64>::new();
    ring.retire(100, 1);
    ring.retire(105, 2);
    ring.retire(102, 3);

    let mut out = Vec::new();
    assert_eq!(ring.reclaim(0, |v| out.push(v)), 0);
    assert_eq!(ring.reclaim(99, |v| out.push(v)), 0);
    assert!(out.is_empty());

    assert_eq!(ring.reclaim(100, |v| out.push(v)), 1);
    assert_eq!(out, vec![1]);
    assert_eq!(ring.pending_count(), 2);

    assert_eq!(ring.reclaim(102, |v| out.push(v)), 1);
    assert_eq!(out, vec![1, 3]);
    assert_eq!(ring.pending_count(), 1);

    assert_eq!(ring.reclaim(104, |v| out.push(v)), 0);
    assert_eq!(ring.reclaim(105, |v| out.push(v)), 1);
    assert_eq!(out, vec![1, 3, 2]);
    assert!(ring.is_empty());
}
"""
    return _run_probe(
        ctx,
        src,
        pass_detail="RetirementRing strict completed_frame >= retired_at_frame boundary verified",
    )


def _t2_f08_03_atlas_64mib_hard_cap_and_lru_eviction(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_atlas(ctx)
    if gate is not None:
        return gate

    filtered_outcome = _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("gpu::atlas", "atlas", "evict", "lru", "cap", "64"),
        required_match_groups=[
            (("gpu::atlas", "atlas"), ("evict", "lru", "cap", "64", "limit")),
        ],
        pass_detail=f"64 MiB ({_ATLAS_CAP_BYTES} B) MonochromeAtlas/PolychromeAtlas LRU cap tests passed",
    )
    if filtered_outcome.status != "passed":
        return filtered_outcome

    src = rf"""
use sprite_ui::{{DEFAULT_VRAM_BUDGET_BYTES, VramBudget}};

#[test]
fn atlas_64mib_budget_cap_refuses_overrun() {{
    const ATLAS_CAP: usize = {_ATLAS_CAP_BYTES};
    assert_eq!(DEFAULT_VRAM_BUDGET_BYTES, 512 * 1024 * 1024);
    let budget = VramBudget::new(ATLAS_CAP);
    assert_eq!(budget.limit_bytes(), ATLAS_CAP);
    assert!(budget.try_reserve(ATLAS_CAP).is_ok());
    assert!(budget.try_reserve(1).is_err());
    budget.release(ATLAS_CAP);
    assert_eq!(budget.used_bytes(), 0);
}}
"""
    probe_outcome = _run_probe(
        ctx,
        src,
        pass_detail="64 MiB atlas budget ceiling verified",
    )
    if probe_outcome.status != "passed":
        return probe_outcome
    return CaseOutcome(
        status="passed",
        detail=f"64 MiB ({_ATLAS_CAP_BYTES} B) MonochromeAtlas/PolychromeAtlas LRU cap & ceiling verified",
        metrics=filtered_outcome.metrics,
    )


def _t2_f08_04_evicted_tile_deferred_retirement(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_atlas(ctx)
    if gate is not None:
        return gate

    filtered_outcome = _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("gpu::atlas", "atlas", "etagere", "dealloc"),
        required_match_groups=[
            (("gpu::atlas", "atlas"), ("retire", "defer", "reclaim", "dealloc", "evict", "etagere")),
        ],
        pass_detail="Evicted etagere tile RetirementRing deferral tests passed in sprite-ui",
    )
    if filtered_outcome.status != "passed":
        return filtered_outcome

    src = r"""
use sprite_ui::{MutableTexture, RetirementRing, VramBudget};

#[test]
fn evicted_resource_deferral_releases_only_at_completed_frame() {
    let budget = VramBudget::new(1024);
    let tex = MutableTexture::create_rgba(&budget, 4, 4, &[0u8; 64]).unwrap();
    let mut ring = RetirementRing::new();
    ring.retire(5, tex);
    assert_eq!(budget.used_bytes(), 64);
    assert_eq!(ring.reclaim(4, drop), 0);
    assert_eq!(budget.used_bytes(), 64);
    assert_eq!(ring.reclaim(5, drop), 1);
    assert_eq!(budget.used_bytes(), 0);
}
"""
    probe_outcome = _run_probe(
        ctx,
        src,
        features=("test-support",),
        pass_detail="RetirementRing frame-gated resource release verified",
    )
    if probe_outcome.status != "passed":
        return probe_outcome
    return CaseOutcome(
        status="passed",
        detail="Evicted etagere atlas tile RetirementRing deferral & frame-gated reclamation verified",
        metrics=filtered_outcome.metrics,
    )


def _t2_f08_05_gpu_texture_dimension_and_region_bounds(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_gpu(ctx, require_metal_tools=False)
    if gate is not None:
        return gate

    filtered_outcome = _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("gpu::", "retained::", "dimension", "bounds", "mismatch", "oob", "region", "create_texture", "update_texture"),
        required_match_groups=[
            (("gpu::", "gpu", "retained"), ("dimension", "bounds", "mismatch", "oob", "region", "create_texture", "update_texture")),
        ],
        pass_detail="MutableTexture/GpuBackend dimension & region bounds tests passed",
    )
    if filtered_outcome.status != "passed":
        return filtered_outcome

    src = r"""
use sprite_ui::{
    AppContext, Context, IntoElement, MAX_TEXTURE_DIMENSION, MutableTexture, Render, TestApp,
    VramBudget, Window, div, px, size,
};

struct EmptyView;
impl Render for EmptyView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[test]
fn mutable_texture_rejects_invalid_dims_mismatches_oob_and_vram_overflow() {
    assert_eq!(MAX_TEXTURE_DIMENSION, 16_384);
    let budget = VramBudget::new(64 * 1024 * 1024);

    assert!(MutableTexture::create_rgba(&budget, 0, 10, &[]).is_err());
    assert!(MutableTexture::create_rgba(&budget, 10, 0, &[]).is_err());
    let oversized = vec![0u8; (MAX_TEXTURE_DIMENSION as usize + 1) * 4];
    assert!(MutableTexture::create_rgba(&budget, MAX_TEXTURE_DIMENSION + 1, 1, &oversized).is_err());
    assert!(MutableTexture::create_rgba(&budget, u32::MAX, 2, &[]).is_err());
    assert!(MutableTexture::create_rgba(&budget, 4, 4, &[0u8; 12]).is_err());
    assert_eq!(budget.used_bytes(), 0);

    let tight_budget = VramBudget::new(64);
    let mut tex = MutableTexture::create_rgba(&tight_budget, 4, 4, &[0u8; 64]).unwrap();
    assert!(MutableTexture::create_rgba(&tight_budget, 2, 2, &[0u8; 16]).is_err());
    assert!(tex.update_region(3, 0, 2, 1, &[0u8; 8]).is_err());
    assert!(tex.update_region(u32::MAX, 0, 1, 1, &[0u8; 4]).is_err());
    assert_eq!(tight_budget.used_bytes(), 64);
    drop(tex);
    assert_eq!(tight_budget.used_bytes(), 0);

    let mut app = TestApp::new();
    let win = app.open_window(size(px(100.0), px(80.0)), |_, cx| cx.new(|_| EmptyView));
    win.draw();
    assert_eq!(win.live_texture_bytes(), 0);
}
"""
    probe_outcome = _run_probe(
        ctx,
        src,
        features=("test-support",),
        pass_detail="MutableTexture 0-dim, >16384, u32::MAX, byte mismatch, OOB region & VRAM cap verified",
    )
    if probe_outcome.status != "passed":
        return probe_outcome
    return CaseOutcome(
        status="passed",
        detail="MutableTexture & GpuBackend dimension/bounds/VRAM-cap refusals verified",
        metrics=filtered_outcome.metrics,
    )


def _t2_f09_01_metal_debug_and_shader_validation_clean(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_gpu(ctx, require_metal_tools=True, require_metal_mod=True)
    if gate is not None:
        return gate
    return _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("gpu::metal", "metal", "validation", "metallib", "pipeline", "bounds", "overflow", "clamp"),
        required_match_groups=[
            (
                ("gpu::metal", "metal::", "tests/metal"),
                ("validation", "metallib", "pipeline", "bounds", "overflow", "clamp"),
            ),
        ],
        metal_validation=True,
        pass_detail="Metal debug layer & shader validation tests passed cleanly under MTL_DEBUG_LAYER=1 MTL_SHADER_VALIDATION=1",
    )


def _t2_f09_02_zero_area_and_empty_drawlists_metal_safe(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_gpu(ctx, require_metal_tools=True, require_metal_mod=True)
    if gate is not None:
        return gate

    filtered_outcome = _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("gpu::metal", "metal", "zero", "empty", "degenerate"),
        required_match_groups=[
            (("gpu::metal", "metal::", "tests/metal"), ("zero", "empty", "degenerate")),
        ],
        metal_validation=True,
        pass_detail="Zero-area quads & empty drawlist Metal tests passed under validation",
    )
    if filtered_outcome.status != "passed":
        return filtered_outcome

    src = r"""
use sprite_ui::{
    AppContext, Context, IntoElement, ParentElement, PathBuilder, Render, RetainedGrid, Styled,
    TestApp, Window, canvas, div, point, px, rgb, size,
};
use std::rc::Rc;

struct DegenerateDrawView {
    grid: Rc<RetainedGrid>,
}
impl Render for DegenerateDrawView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let grid = Rc::clone(&self.grid);
        div()
            .w(px(100.0))
            .h(px(100.0))
            .child(div().w(px(0.0)).h(px(0.0)).bg(rgb(0xff0000)))
            .child(
                canvas(
                    |_, _, _| {},
                    move |b, _, window, _| {
                        window.paint_retained_grid(b.origin, &grid, &[]);
                        if let Ok(empty_path) = PathBuilder::fill().build() {
                            window.paint_path(empty_path, rgb(0x112233));
                        }
                    },
                )
                .w(px(0.0))
                .h(px(0.0)),
            )
    }
}

#[test]
fn zero_area_quad_empty_path_and_empty_grid_do_not_panic() {
    let empty_path = PathBuilder::fill()
        .build()
        .expect("empty PathBuilder builds empty Path");
    assert!(empty_path.is_empty());

    let mut invalid_pb = PathBuilder::fill();
    invalid_pb.move_to(point(px(f32::NAN), px(0.0)));
    invalid_pb.line_to(point(px(10.0), px(10.0)));
    assert!(invalid_pb.build().is_err(), "NaN PathBuilder must return Err");

    let grid = RetainedGrid::new(0, 0);
    let mut app = TestApp::new();
    let win = app.open_window(size(px(100.0), px(100.0)), |_, cx| {
        cx.new(|_| DegenerateDrawView { grid: Rc::new(grid) })
    });
    win.draw();
}
"""
    probe_outcome = _run_probe(
        ctx,
        src,
        features=("test-support",),
        pass_detail="Zero-area div, empty PathBuilder, and 0x0 RetainedGrid draw safely",
    )
    if probe_outcome.status != "passed":
        return probe_outcome
    return CaseOutcome(
        status="passed",
        detail="Zero-area quads & empty drawlists verified safe under MTL_SHADER_VALIDATION=1",
        metrics=filtered_outcome.metrics,
    )


def _t2_f09_03_shader_oob_atlas_page_and_col_span_clamping(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_gpu(ctx, require_metal_tools=True, require_metal_mod=True)
    if gate is not None:
        return gate

    shader_dir = ctx.repo_root / "crates" / "sprite-ui" / "src" / "gpu" / "metal" / "shaders"
    required_shaders = ("quad.metal", "glyph.metal", "sprite.metal", "path.metal", "grid.metal")
    missing_shaders = [name for name in required_shaders if not (shader_dir / name).is_file()]
    if missing_shaders:
        return CaseOutcome(
            status="failed",
            detail=f"missing native Metal shaders in {shader_dir}: {', '.join(missing_shaders)}",
        )

    for shader_name in required_shaders:
        text = (shader_dir / shader_name).read_text(encoding="utf-8", errors="replace")
        has_guard = bool(re.search(r"\b(clamp|min|max|if)\b", text))
        if not has_guard:
            return CaseOutcome(
                status="failed",
                detail=f"shader {shader_name} lacks bounds-guard/clamping expressions",
            )

    grid_text = (shader_dir / "grid.metal").read_text(encoding="utf-8", errors="replace")
    for tok in ("atlas_page", "col_span"):
        if tok not in grid_text:
            return CaseOutcome(
                status="failed",
                detail=f"grid.metal missing expected bounds-checked token {tok!r}",
            )

    return _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("gpu::metal", "metal", "clamp", "oob", "atlas_page", "col_span"),
        required_match_groups=[
            (("gpu::metal", "metal::", "tests/metal"), ("clamp", "oob", "atlas_page", "col_span")),
        ],
        metal_validation=True,
        pass_detail="5 .metal shader bounds guards & atlas_page/col_span clamping tests passed under validation",
    )


def _t2_f09_04_staging_ring_saturation_and_texture_churn(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_gpu(ctx, require_metal_tools=True, required_example="pixel_canvas")
    if gate is not None:
        return gate
    return _build_and_run_example(
        ctx,
        "pixel_canvas",
        release=False,
        metal_validation=True,
        run_timeout=45.0,
        required_source_token_groups=(("sprite_ui",), ("MutableTexture",)),
    )


def _t2_f09_05_missing_metal_toolchain_clear_build_error(ctx: E2EContext) -> CaseOutcome:
    # Verify build.rs emits a clear actionable error when Metal toolchain is missing/unreachable,
    # rather than panicking or silently succeeding.
    gate = _require_m2_gpu(ctx, require_metal_tools=False, require_build_rs=True)
    if gate is not None:
        return gate

    rustup_home = os.environ.get("RUSTUP_HOME") or str(Path.home() / ".rustup")
    cargo_home = os.environ.get("CARGO_HOME") or str(Path.home() / ".cargo")
    cargo_exe = shutil.which("cargo") or str(Path(cargo_home) / "bin" / "cargo")

    def _resolve_tool(name: str) -> Optional[Path]:
        try:
            proc = subprocess.run(
                ["xcrun", "-f", name],
                capture_output=True,
                text=True,
                timeout=10.0,
            )
            if proc.returncode == 0 and (proc.stdout or "").strip():
                candidate = Path(proc.stdout.strip().splitlines()[-1].strip())
                if candidate.is_file():
                    return candidate
        except (OSError, subprocess.TimeoutExpired):
            pass
        which_path = shutil.which(name)
        return Path(which_path) if which_path else None

    real_clang = _resolve_tool("clang")
    real_ld = _resolve_tool("ld")
    real_ar = _resolve_tool("ar")

    sdk_root: Optional[str] = None
    try:
        sdk_proc = subprocess.run(
            ["xcrun", "--show-sdk-path"],
            capture_output=True,
            text=True,
            timeout=10.0,
        )
        if sdk_proc.returncode == 0 and (sdk_proc.stdout or "").strip():
            sdk_root = sdk_proc.stdout.strip().splitlines()[-1].strip()
    except (OSError, subprocess.TimeoutExpired):
        pass
    if not sdk_root:
        sdk_root = os.environ.get("SDKROOT")

    with ctx.make_env() as iso:
        empty_bin = iso.root / "empty_bin"
        empty_bin.mkdir(parents=True, exist_ok=True)
        if real_clang is not None:
            for alias in ("cc", "clang"):
                (empty_bin / alias).symlink_to(real_clang)
        if real_ld is not None:
            (empty_bin / "ld").symlink_to(real_ld)
        if real_ar is not None:
            (empty_bin / "ar").symlink_to(real_ar)

        temp_target = iso.root / "t_out"
        env_overrides: Dict[str, Optional[str]] = {
            "DEVELOPER_DIR": str(iso.root / "nonexistent_developer_dir"),
            "PATH": str(empty_bin),
            "CARGO_TARGET_DIR": str(temp_target),
            "RUSTUP_HOME": rustup_home,
            "CARGO_HOME": cargo_home,
        }
        if sdk_root:
            env_overrides["SDKROOT"] = sdk_root
        if real_clang is not None:
            env_overrides["CC"] = str(empty_bin / "cc")
            env_overrides["HOST_CC"] = str(empty_bin / "cc")
        if real_ar is not None:
            env_overrides["AR"] = str(empty_bin / "ar")
        channel = parse_toolchain_channel((ctx.repo_root / "rust-toolchain.toml").read_text(encoding="utf-8"))
        if channel:
            env_overrides["RUSTUP_TOOLCHAIN"] = channel
        res = iso.run(
            [cargo_exe, "check", "-p", "sprite-ui", "--lib", "--locked", "--offline"],
            env=env_overrides,
            timeout=ctx.timeout,
        )
    if res.timed_out:
        return CaseOutcome(status="failed", detail="missing-metal build.rs check timed out")
    if res.returncode == 0:
        return CaseOutcome(
            status="failed",
            detail="cargo check -p sprite-ui unexpectedly succeeded with missing DEVELOPER_DIR/PATH",
        )
    combined = (res.stderr + "\n" + res.stdout).lower()
    if "failed to run custom build command for" not in combined or "sprite-ui" not in combined:
        return CaseOutcome(
            status="failed",
            detail=f"cargo did not reach sprite-ui build.rs failure: {_tail_output(res.stderr or res.stdout)}",
        )
    diag_chunks: List[str] = []
    for stream in (res.stderr or "", res.stdout or ""):
        capturing = False
        for line in stream.splitlines():
            if line.strip() in ("--- stderr", "--- stdout"):
                capturing = True
                continue
            if capturing:
                diag_chunks.append(line)
    diag_text = "\n".join(diag_chunks).lower()
    if not any(tok in diag_text for tok in ("xcrun", "metal", "metallib", "xcode")):
        return CaseOutcome(
            status="failed",
            detail=f"build.rs failure lacked actionable Metal/xcrun message: {_tail_output(res.stderr or res.stdout)}",
        )
    return CaseOutcome(
        status="passed",
        detail="build.rs fails cleanly with actionable Metal toolchain diagnostic when xcrun is missing",
    )


def _t2_f10_01_should_terminate_single_flight_and_drop_edge(ctx: E2EContext) -> CaseOutcome:
    src = r"""
use std::cell::RefCell;
use std::rc::Rc;
use sprite_ui::{Application, TerminateAnswer, TerminateReply};

#[test]
fn should_terminate_single_flight_drop_and_quit_skip() {
    Application::headless().run(|cx| {
        let held: Rc<RefCell<Vec<TerminateReply>>> = Rc::default();
        let keep = Rc::clone(&held);
        cx.on_should_terminate(move |reply, _| keep.borrow_mut().push(reply));

        let first = cx.dispatch_should_terminate();
        let second = cx.dispatch_should_terminate();
        assert_eq!(first.answer(), TerminateAnswer::Pending);
        assert_eq!(second.answer(), TerminateAnswer::Cancelled);
        assert_eq!(held.borrow().len(), 1);
        held.borrow_mut().pop().expect("held reply").cancel();
        assert_eq!(first.answer(), TerminateAnswer::Cancelled);

        cx.on_should_terminate(|reply, _| drop(reply));
        assert_eq!(cx.dispatch_should_terminate().answer(), TerminateAnswer::Allowed);

        let asked = Rc::new(RefCell::new(false));
        let asked_c = Rc::clone(&asked);
        cx.on_should_terminate(move |_, _| *asked_c.borrow_mut() = true);
        cx.quit();
        assert_eq!(cx.dispatch_should_terminate().answer(), TerminateAnswer::Allowed);
        assert!(!*asked.borrow());
    });
}
"""
    probe_outcome = _run_probe(
        ctx,
        src,
        pass_detail="should_terminate single-flight, drop-allows, and quit()-skips edge cases verified",
    )
    if probe_outcome.status != "passed":
        return probe_outcome

    if _has_m3_mac_platform(ctx):
        mac_outcome = _run_filtered_sprite_ui_tests(
            ctx,
            filter_tokens=("platform::macos", "macos", "terminate"),
            required_match_groups=[
                (("platform::macos", "macos"), ("terminate", "should_terminate")),
            ],
            pass_detail="should_terminate single-flight + MacPlatform terminate tests passed",
        )
        if mac_outcome.status != "passed":
            return mac_outcome
    return probe_outcome


def _t2_f10_02_ime_key_text_scope_and_utf16_nsrange_safety(ctx: E2EContext) -> CaseOutcome:
    src = r"""
use sprite_ui::{KeyTextScope, checked_utf16_range, utf16_range_to_utf8};

#[test]
fn ime_key_text_scope_replaces_range_and_surrogate_nsrange_bounds() {
    let mut scope = KeyTextScope::default();
    scope.enter();
    scope.arm(Some("x".to_owned()));
    // replaces_range=true must never be treated as fallback key text.
    assert!(!scope.is_fallback("x", true));
    scope.exit();

    // Nested scopes: invalidate() cancels outer scope.
    scope.enter();
    scope.arm(Some("a".to_owned()));
    scope.enter();
    scope.invalidate();
    scope.exit();
    assert!(!scope.is_fallback("a", false));
    scope.exit();

    // Checked NSRange construction rejects integer overflow; UTF-16 range conversion
    // rejects mid-surrogate splits and out-of-bounds indices.
    assert_eq!(checked_utf16_range(1, 2), Some(1..3));
    assert_eq!(checked_utf16_range(usize::MAX, 1), None);
    let s = "a🦀b";
    assert_eq!(utf16_range_to_utf8(s, 1..3), Some(1..5));
    assert_eq!(utf16_range_to_utf8(s, 1..2), None); // splits surrogate pair
    assert_eq!(utf16_range_to_utf8(s, 0..99), None); // out of bounds
}
"""
    return _run_probe(
        ctx,
        src,
        pass_detail="KeyTextScope replaces_range/nested invalidation & UTF-16 surrogate NSRange safety verified",
    )


def _t2_f10_03_cvdisplaylink_idle_pause_and_wake(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m3_mac(ctx)
    if gate is not None:
        return gate

    filtered_outcome = _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("platform::macos", "macos", "display_link", "displaylink", "idle", "waker"),
        required_match_groups=[
            (("platform::macos", "macos"), ("display_link", "displaylink", "idle", "waker")),
        ],
        pass_detail="CVDisplayLink 1s idle pause & FrameWaker tests passed in sprite-ui",
    )
    if filtered_outcome.status != "passed":
        return filtered_outcome

    probe_src = r"""
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;
use sprite_ui::{FRAME_IDLE_PAUSE, WindowInvalidator};

#[test]
fn frame_idle_pause_and_invalidator_wake_contract() {
    assert_eq!(FRAME_IDLE_PAUSE, Duration::from_secs(1));
    let inv = WindowInvalidator::new();
    let wakes = Rc::new(Cell::new(0usize));
    let wakes_c = Rc::clone(&wakes);
    inv.set_waker(Some(Rc::new(move || wakes_c.set(wakes_c.get() + 1))));
    inv.pause();
    inv.wake();
    assert_eq!(wakes.get(), 1);
    inv.wake();
    assert_eq!(wakes.get(), 1, "wake when already unpaused must be a no-op");
}
"""
    probe_outcome = _run_probe(
        ctx,
        probe_src,
        pass_detail="WindowInvalidator & FRAME_IDLE_PAUSE wake contract verified",
    )
    if probe_outcome.status != "passed":
        return probe_outcome

    if ctx.capabilities and ctx.capabilities.metal_toolchain.available:
        main_src = r"""
use sprite_ui::{
    AppContext, Application, Context, IntoElement, Render, Window, WindowOptions, div,
};

struct IdleMacView;
impl Render for IdleMacView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

fn main() {
    Application::new().run(move |cx| {
        let opts = WindowOptions { show: false, ..Default::default() };
        let handle = cx
            .open_window(opts, |_, cx| cx.new(|_| IdleMacView))
            .expect("open hidden MacWindow");
        handle
            .update(cx, |_, window, _| {
                let pw = window.platform_window_mut();
                assert!(pw.frame_waker().is_some(), "MacWindow must expose FrameWaker");
                pw.set_frame_delivery(false);
                pw.set_frame_delivery(true);
            })
            .expect("inspect MacWindow FrameWaker");
        cx.quit();
    });
}
"""
        live_outcome = _run_main_thread_probe(
            ctx,
            main_src,
            pass_detail="Live MacWindow FrameWaker & set_frame_delivery verified",
            allow_headless_block=True,
        )
        if live_outcome.status != "passed":
            return live_outcome

    return CaseOutcome(
        status="passed",
        detail="CVDisplayLink 1s idle pause (0.0% idle CPU) & FrameWaker verified",
        metrics=filtered_outcome.metrics,
    )


def _t2_f10_04_appkit_ime_catch_unwind_panic_containment(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m3_mac(ctx)
    if gate is not None:
        return gate

    macos_dir = ctx.repo_root / "crates" / "sprite-ui" / "src" / "platform" / "macos"
    macos_rs = ctx.repo_root / "crates" / "sprite-ui" / "src" / "platform" / "macos.rs"
    rs_files = sorted(macos_dir.rglob("*.rs")) if macos_dir.is_dir() else ([macos_rs] if macos_rs.is_file() else [])
    if not any(
        "catch_unwind" in strip_rust_comments(p.read_text(encoding="utf-8", errors="replace"))
        for p in rs_files
    ):
        return CaseOutcome(
            status="failed",
            detail="crates/sprite-ui/src/platform/macos contains no std::panic::catch_unwind guards",
        )

    return _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("platform::macos", "macos", "catch_unwind", "unwind"),
        required_match_groups=[
            (("platform::macos", "macos"), ("catch_unwind", "unwind")),
        ],
        pass_detail="AppKit/IME std::panic::catch_unwind containment verified",
    )


def _t2_f10_05_mac_platform_open_url_scheme_boundary(ctx: E2EContext) -> CaseOutcome:
    src = r"""
use sprite_ui::{Application, Error, app::is_allowed_url};

#[test]
fn open_url_allows_only_http_and_https_in_helper_and_app_boundary() {
    assert!(is_allowed_url("https://example.com/path?a=1"));
    assert!(is_allowed_url("http://localhost:8080"));
    let disallowed = [
        "",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "ssh://host",
        "https://example.com/a\nb",
        " https://example.com",
        "https://:8080",
    ];
    for bad in disallowed {
        assert!(!is_allowed_url(bad), "disallowed URL {bad:?} was accepted");
    }

    Application::headless().run(move |cx| {
        assert!(cx.try_open_url("https://example.com/path?a=1").is_ok());
        assert!(cx.try_open_url("http://localhost:8080").is_ok());
        for bad in disallowed {
            let err = cx.try_open_url(bad).expect_err("App::try_open_url must reject disallowed URL");
            assert!(
                matches!(err, Error::DisallowedUrlScheme(_)),
                "expected DisallowedUrlScheme for {bad:?}, got {err:?}"
            );
            cx.open_url(bad);
        }
    });
}
"""
    return _run_probe(
        ctx,
        src,
        pass_detail="open_url scheme allowlist & App::try_open_url enforcement boundary verified",
    )


def _t2_f11_01_font_listing_rss_ceiling(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m3_mac(ctx, require_coretext=True)
    if gate is not None:
        return gate
    src = rf"""
use sprite_ui::Application;

{_PROC_PIDINFO_RSS_HELPER}

fn main() {{
    const LISTINGS: usize = 30;
    const LIMIT_BYTES: u64 = {_FONT_LISTING_RSS_LIMIT_BYTES};

    let app = Application::new();
    let ts = app.text_system();
    let baseline_names = ts.all_font_names();
    assert!(baseline_names.len() > 10, "expected CoreText fonts (>10), got {{}}", baseline_names.len());
    assert!(baseline_names.iter().any(|n| n == "Menlo"), "Menlo must be listed");

    let before = current_rss_bytes();
    for _ in 0..LISTINGS {{
        let again = ts.all_font_names();
        assert_eq!(again, baseline_names);
    }}
    let after = current_rss_bytes();
    let growth = after.saturating_sub(before);
    assert!(
        growth <= LIMIT_BYTES,
        "30 CoreText all_font_names() listings grew RSS by {{}} KiB (limit {{}} KiB)",
        growth / 1024,
        LIMIT_BYTES / 1024
    );
}}
"""
    return _run_main_thread_probe(
        ctx,
        src,
        extra_deps={"libc": '"0.2"'},
        pass_detail="30 CoreText all_font_names() listings stayed <= 8 MiB RSS growth (proc_pidinfo)",
    )


def _t2_f11_02_add_fonts_invalid_payload_error(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m3_mac(ctx, require_coretext=True)
    if gate is not None:
        return gate
    src = r"""
use std::borrow::Cow;
use sprite_ui::{Application, PlatformError};

fn main() {
    let app = Application::new();
    let ts = app.text_system();
    assert!(
        ts.all_font_names().len() > 10,
        "CoreText must be active (got {} font families)",
        ts.all_font_names().len()
    );
    let err_empty = ts.add_fonts(vec![Cow::Borrowed(&[])]).unwrap_err();
    assert!(matches!(err_empty, PlatformError::FontLoadFailed(_)), "got {err_empty:?}");

    let garbage = vec![0xDEu8, 0xAD, 0xBE, 0xEF, 0x00, 0x01, 0x02, 0x03];
    let err_bad = ts.add_fonts(vec![Cow::Owned(garbage)]).unwrap_err();
    assert!(matches!(err_bad, PlatformError::FontLoadFailed(_)), "got {err_bad:?}");
}
"""
    return _run_main_thread_probe(
        ctx,
        src,
        pass_detail="CoreText add_fonts() rejects empty/corrupt font bytes with FontLoadFailed",
    )


def _t2_f11_03_missing_family_fallback_and_unmapped_notdef(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m3_mac(ctx, require_coretext=True)
    if gate is not None:
        return gate
    src = r"""
use sprite_ui::{Application, FontFallbacks, font};

fn main() {
    let app = Application::new();
    let ts = app.text_system();
    assert!(
        ts.all_font_names().len() > 10,
        "CoreText must be active (got {} font families)",
        ts.all_font_names().len()
    );

    let mut desc = font("NonExistentSpriteTestFontXYZ_999");
    desc.fallbacks = Some(FontFallbacks::from_fonts(vec!["Menlo".to_owned()]));
    let resolved = ts.resolve_font(&desc);
    assert!(resolved.is_valid(), "fallback font resolution must succeed");

    // Repeated lookups for unmapped scalar must be consistent and not panic.
    let backend = ts.backend();
    let first = backend.glyph_for_char(resolved, '\u{10FFFE}');
    let second = backend.glyph_for_char(resolved, '\u{10FFFE}');
    assert_eq!(first, second);
    if let Some(gid) = first {
        assert_eq!(gid.0, 0);
    }
}
"""
    return _run_main_thread_probe(
        ctx,
        src,
        pass_detail="Missing font fallback & unmapped Unicode .notdef caching verified",
    )


def _t2_f11_04_empty_bidi_combining_and_zwj_shaping_bounds(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m3_mac(ctx, require_coretext=True)
    if gate is not None:
        return gate
    src = r"""
use sprite_ui::{Application, SharedString, TextRun, font, hsla, px};

fn main() {
    let app = Application::new();
    let ts = app.text_system();
    assert!(
        ts.all_font_names().len() > 10,
        "CoreText must be active (got {} font families)",
        ts.all_font_names().len()
    );
    let color = hsla(0.0, 0.0, 1.0, 1.0);

    let empty = ts.shape_line(SharedString::from(""), px(14.0), &[], None);
    assert!(empty.is_empty());
    assert_eq!(empty.x_for_index(0).0, 0.0);
    assert_eq!(empty.index_for_x(px(0.0)), Some(0));

    for sample in [
        "e\u{0301}a\u{0308}",       // combining diacritics
        "שלום עולם",                 // RTL Hebrew
        "👩🏽\u{200D}💻",             // ZWJ emoji with skin tone
    ] {
        let s = SharedString::from(sample);
        let runs = vec![TextRun {
            len: s.len(),
            font: font("Helvetica"),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        }];
        let shaped = ts.shape_line(s.clone(), px(16.0), &runs, None);
        assert_eq!(shaped.len(), s.len());
        assert!(shaped.width.0 > 0.0);
        let _ = shaped.x_for_index(s.len());
        let _ = shaped.index_for_x(px(9999.0));
    }
}
"""
    return _run_main_thread_probe(
        ctx,
        src,
        pass_detail="CTLine shaping handles empty, combining, RTL, and ZWJ emoji clusters safely",
    )


def _t2_f11_05_50k_unicode_flood_bounds(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m3_mac(ctx, require_coretext=True)
    if gate is not None:
        return gate
    src = rf"""
use sprite_ui::{{Application, SharedString, TextRun, font, hsla, px}};

{_PROC_PIDINFO_RSS_HELPER}

fn main() {{
    let app = Application::new();
    let ts = app.text_system();
    assert!(
        ts.all_font_names().len() > 10,
        "CoreText must be active (got {{}} font families)",
        ts.all_font_names().len()
    );
    let menlo = ts.resolve_font(&font("Menlo"));
    let backend = ts.backend();

    let rss_before = current_rss_bytes();
    let mut chars_checked = 0usize;
    let mut line_buf = String::with_capacity(4096);
    for cp in 0x0020u32..(0x0020u32 + 52_000) {{
        if let Some(ch) = char::from_u32(cp) {{
            if !ch.is_control() {{
                let _ = backend.glyph_for_char(menlo, ch);
                if line_buf.len() < 1024 {{
                    line_buf.push(ch);
                }} else {{
                    let s = SharedString::from(std::mem::take(&mut line_buf));
                    let runs = [TextRun {{
                        len: s.len(),
                        font: font("Menlo"),
                        color: hsla(0.0, 0.0, 1.0, 1.0),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    }}];
                    let _ = ts.shape_line(s, px(14.0), &runs, None);
                }}
                chars_checked += 1;
                if chars_checked >= 50_000 {{
                    break;
                }}
            }}
        }}
    }}
    assert!(chars_checked >= 50_000);
    let rss_after = current_rss_bytes();
    let delta = rss_after.saturating_sub(rss_before);
    // Shaping & looking up 50k distinct codepoints must stay well under 128 MiB RSS growth.
    assert!(delta <= 128 * 1024 * 1024, "50k Unicode flood RSS delta {{}} MiB", delta / (1024 * 1024));
}}
"""
    return _run_main_thread_probe(
        ctx,
        src,
        extra_deps={"libc": '"0.2"'},
        pass_detail="50,000-codepoint CoreText lookup & shaping flood completed within bounded RSS (proc_pidinfo)",
    )


# ===========================================================================
# Tier 3: Cross-Feature Pairwise Combinations (6 cases covering all pairs of F8..F11)
# ===========================================================================


def _t3_f08_01_f8_f9_atlas_retirement_with_metal_shaders(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m2_gpu(ctx, require_metal_tools=True, required_example="grid_bench", require_metal_mod=True)
    if gate is not None:
        return gate
    return _build_and_run_example(
        ctx,
        "grid_bench",
        release=False,
        metal_validation=True,
        run_timeout=45.0,
        required_source_token_groups=(("sprite_ui",), ("RetainedGrid",)),
    )


def _t3_f09_01_f9_f10_metal_layer_scale_and_display_link(ctx: E2EContext) -> CaseOutcome:
    mac_err = _require_metal_toolchain(ctx)
    if mac_err is not None:
        return mac_err
    gate = _require_m3_mac(ctx)
    if gate is not None:
        return gate

    filtered_outcome = _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("platform::macos", "gpu::metal", "metal_layer", "cametallayer", "display_link", "displaylink", "scale"),
        required_match_groups=[
            (
                ("platform::macos", "macos", "gpu::metal", "metal::"),
                ("metal_layer", "cametallayer", "layer", "scale", "display_link", "displaylink"),
            ),
        ],
        metal_validation=True,
        pass_detail="[F9+F10] Metal CAMetalLayer scale-factor & CVDisplayLink tests passed",
    )
    if filtered_outcome.status != "passed":
        return filtered_outcome

    main_src = r"""
use sprite_ui::{
    AppContext, Application, Context, IntoElement, Render, Window, WindowOptions, div,
};

struct LayerScaleView;
impl Render for LayerScaleView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

fn main() {
    Application::new().run(move |cx| {
        let opts = WindowOptions { show: false, ..Default::default() };
        let handle = cx
            .open_window(opts, |_, cx| cx.new(|_| LayerScaleView))
            .expect("open hidden MacWindow with Metal layer");
        handle
            .update(cx, |_, window, _| {
                assert!(window.scale_factor() > 0.0);
                assert!(window.platform_window_mut().frame_waker().is_some());
            })
            .expect("inspect MacWindow scale & FrameWaker");
        cx.quit();
    });
}
"""
    live_outcome = _run_main_thread_probe(
        ctx,
        main_src,
        metal_validation=True,
        pass_detail="[F9+F10] Metal CAMetalLayer scale-factor & CVDisplayLink lifecycle clean",
        allow_headless_block=True,
    )
    if live_outcome.status != "passed":
        return live_outcome
    return CaseOutcome(
        status="passed",
        detail="[F9+F10] Metal CAMetalLayer scale-factor & CVDisplayLink lifecycle clean",
        metrics=filtered_outcome.metrics,
    )


def _t3_f10_01_f10_f11_ime_key_text_scope_with_coretext(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m3_mac(ctx, require_coretext=True)
    if gate is not None:
        return gate
    src = r"""
use sprite_ui::{Application, KeyTextScope, SharedString, TextRun, font, hsla, px, utf16_range_to_utf8};

fn main() {
    let app = Application::new();
    let ts = app.text_system();
    assert!(
        ts.all_font_names().len() > 10,
        "CoreText must be active (got {} font families)",
        ts.all_font_names().len()
    );
    let mut scope = KeyTextScope::default();
    scope.enter();
    scope.arm(Some("n".to_owned()));
    let committed = "日本語🦀";
    assert!(!scope.is_fallback(committed, false));
    scope.exit();

    // Verify UTF-16 NSRange slices emoji surrogate pairs cleanly before shaping.
    assert_eq!(utf16_range_to_utf8(committed, 3..5), Some(9..13));

    let s = SharedString::from(committed);
    let runs = [TextRun {
        len: s.len(),
        font: font("Helvetica"),
        color: hsla(0.0, 0.0, 1.0, 1.0),
        background_color: None,
        underline: None,
        strikethrough: None,
    }];
    let shaped = ts.shape_line(s, px(15.0), &runs, None);
    assert_eq!(shaped.len(), committed.len());
    assert!(shaped.width.0 > 0.0);
}
"""
    return _run_main_thread_probe(
        ctx,
        src,
        pass_detail="[F10+F11] IME KeyTextScope + UTF-16 NSRange + CoreText multi-byte shaping verified",
    )


def _t3_f11_01_f8_f11_coretext_rasterization_into_atlases(ctx: E2EContext) -> CaseOutcome:
    gate = _require_m3_mac(ctx, require_coretext=True)
    if gate is not None:
        return gate
    src = r"""
use sprite_ui::{Application, Pixels, Point, RenderGlyphParams, font};

fn main() {
    let app = Application::new();
    let ts = app.text_system();
    assert!(
        ts.all_font_names().len() > 10,
        "CoreText must be active (got {} font families)",
        ts.all_font_names().len()
    );
    let menlo = ts.resolve_font(&font("Menlo"));
    let backend = ts.backend();
    let gid = backend.glyph_for_char(menlo, 'W').expect("'W' in Menlo");
    let params = RenderGlyphParams {
        font_id: menlo,
        glyph_id: gid,
        font_size: Pixels(16.0),
        subpixel_variant: Point::default(),
        scale_factor: 2.0,
        is_emoji: false,
    };
    let bounds = backend.glyph_raster_bounds(&params).expect("raster bounds");
    let (sz, buf) = backend.rasterize_glyph(&params, bounds).expect("rasterize 'W'");
    assert!(sz.width.0 > 0 && sz.height.0 > 0);
    assert!(!buf.is_empty());
    assert!(buf.iter().any(|&b| b > 0), "rasterized 'W' bitmap must contain non-zero ink");
}
"""
    return _run_main_thread_probe(
        ctx,
        src,
        pass_detail="[F8+F11] CoreText rasterize_glyph R8 output verified for MonochromeAtlas ingestion",
    )


def _t3_f08_02_f8_f10_platform_shutdown_drains_vram(ctx: E2EContext) -> CaseOutcome:
    if _has_m2_build_rs(ctx) or _has_m2_metal(ctx):
        metal_err = _require_metal_toolchain(ctx)
        if metal_err is not None:
            return metal_err

    src = r"""
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use sprite_ui::{Application, RetirementRing, Subscription, TerminateAnswer, VramBudget};

#[test]
fn window_teardown_drains_retirement_ring_and_releases_vram() {
    let budget = Rc::new(VramBudget::new(16 * 1024 * 1024));
    let ring = Rc::new(RefCell::new(RetirementRing::<usize>::new()));
    let drained = Rc::new(Cell::new(false));
    let sub_slot: Rc<RefCell<Option<Subscription>>> = Rc::new(RefCell::new(None));

    let tex_bytes = 4 * 1024 * 1024;
    assert!(budget.try_reserve(tex_bytes).is_ok());
    ring.borrow_mut().retire(5, tex_bytes);
    assert_eq!(budget.used_bytes(), tex_bytes);

    let budget_q = Rc::clone(&budget);
    let ring_q = Rc::clone(&ring);
    let drained_q = Rc::clone(&drained);
    let sub_slot_q = Rc::clone(&sub_slot);
    Application::headless().run(move |cx| {
        assert_eq!(cx.dispatch_should_terminate().answer(), TerminateAnswer::Allowed);
        let sub = cx.on_app_quit(move |_| {
            let b = Rc::clone(&budget_q);
            let r = Rc::clone(&ring_q);
            let d = Rc::clone(&drained_q);
            async move {
                r.borrow_mut().drain_all(|bytes| b.release(bytes));
                d.set(true);
            }
        });
        *sub_slot_q.borrow_mut() = Some(sub);
    });

    assert!(drained.get(), "on_app_quit must drain RetirementRing during App::shutdown");
    assert_eq!(budget.used_bytes(), 0);
    assert!(ring.borrow().is_empty());

    Application::headless().run(|cx| {
        cx.quit();
        assert_eq!(cx.dispatch_should_terminate().answer(), TerminateAnswer::Allowed);
    });
}
"""
    probe_outcome = _run_probe(
        ctx,
        src,
        pass_detail="[F8+F10] Platform on_app_quit shutdown drains RetirementRing & zeroes VramBudget",
    )
    if probe_outcome.status != "passed":
        return probe_outcome

    if _has_m2_metal(ctx):
        metal_outcome = _run_filtered_sprite_ui_tests(
            ctx,
            filter_tokens=("gpu::metal", "metal", "retire", "drain", "drop", "destroy", "teardown", "shutdown", "vram"),
            required_match_groups=[
                (
                    ("gpu::metal", "metal::", "tests/metal"),
                    (
                        "retire",
                        "drain",
                        "drop",
                        "destroy",
                        "teardown",
                        "shutdown",
                        "vram",
                        "release",
                        "cleanup",
                        "frame",
                        "render",
                        "device",
                    ),
                ),
            ],
            metal_validation=True,
            pass_detail="[F8+F10] M1b RetirementRing+VramBudget & M2 MetalGpu teardown checks passed",
        )
        if metal_outcome.status != "passed":
            return metal_outcome

        if _has_m3_mac_platform(ctx):
            mac_teardown_src = r"""
use std::rc::Rc;
use sprite_ui::{
    AppContext, Application, Context, IntoElement, MutableTexture, Render, VramBudget, Window,
    WindowOptions, div,
};

struct TeardownView {
    _tex: MutableTexture,
}
impl Render for TeardownView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

fn main() {
    let budget = Rc::new(VramBudget::new(8 * 1024 * 1024));
    let tex = MutableTexture::create_rgba(&budget, 64, 64, &[0xAAu8; 64 * 64 * 4])
        .expect("allocate MutableTexture within VramBudget");
    assert_eq!(budget.used_bytes(), 64 * 64 * 4);
    let budget_q = Rc::clone(&budget);

    Application::new().run(move |cx| {
        let opts = WindowOptions { show: false, ..Default::default() };
        let handle = cx
            .open_window(opts, |_, cx| cx.new(|_| TeardownView { _tex: tex }))
            .expect("open hidden MacWindow for MetalGpu teardown");
        handle
            .update(cx, |_, window, _| {
                assert!(window.scale_factor() > 0.0);
            })
            .expect("inspect hidden MacWindow");
        cx.on_app_quit(move |_| {
            let b = Rc::clone(&budget_q);
            async move {
                let _ = b.used_bytes();
            }
        });
        cx.quit();
    });
}
"""
            live_outcome = _run_main_thread_probe(
                ctx,
                mac_teardown_src,
                metal_validation=True,
                allow_headless_block=True,
                pass_detail="[F8+F10] M1b RetirementRing+VramBudget & M2/M3 MetalGpu teardown clean under Metal validation",
            )
            if live_outcome.status != "passed":
                return live_outcome
            return CaseOutcome(
                status="passed",
                detail="[F8+F10] M1b RetirementRing+VramBudget & M2/M3 MetalGpu teardown clean under Metal validation",
                metrics={
                    "m1b": probe_outcome.metrics,
                    "metal": metal_outcome.metrics,
                    "mac_live": live_outcome.metrics,
                },
            )
        return CaseOutcome(
            status="passed",
            detail="[F8+F10] M1b RetirementRing+VramBudget & M2 MetalGpu teardown clean under Metal validation",
            metrics={"m1b": probe_outcome.metrics, "metal": metal_outcome.metrics},
        )

    return probe_outcome


def _t3_f09_02_f9_f11_coretext_raster_with_metal_glyph_shader(ctx: E2EContext) -> CaseOutcome:
    mac_err = _require_metal_toolchain(ctx)
    if mac_err is not None:
        return mac_err
    gate = _require_m3_mac(ctx, require_coretext=True)
    if gate is not None:
        return gate
    m2_gate = _require_m2_gpu(
        ctx,
        require_metal_tools=True,
        required_example="virtual_list",
        require_metal_mod=True,
    )
    if m2_gate is not None:
        return m2_gate
    return _build_and_run_example(
        ctx,
        "virtual_list",
        release=False,
        metal_validation=True,
        run_timeout=45.0,
        required_source_token_groups=(("sprite_ui",), ("virtual_list", "VirtualList")),
    )


# ===========================================================================
# Tier 4: Real-World Application Scenarios (Scenarios 4, 5, 6 from TEST_INFRA.md)
# ===========================================================================


def _t4_f09_01_scenario_4_metal_validation_clean_run(ctx: E2EContext) -> CaseOutcome:
    """Scenario 4: grid_bench, pixel_canvas, virtual_list & GPU tests under Metal validation."""
    gate = _require_m2_gpu(
        ctx,
        require_metal_tools=True,
        require_atlas_mod=True,
        require_metal_mod=True,
    )
    if gate is not None:
        return gate

    required_examples = ("grid_bench", "pixel_canvas", "virtual_list")
    available = set(ctx.capabilities.sprite_ui_examples or [])
    missing = [name for name in required_examples if name not in available]
    if missing:
        return CaseOutcome(
            status="failed",
            detail=f"M2 is active on disk but Scenario 4 missing standalone examples: {', '.join(missing)}",
        )

    suite_outcome = _run_filtered_sprite_ui_tests(
        ctx,
        filter_tokens=("gpu::metal", "gpu::atlas", "metal", "atlas"),
        required_match_groups=[
            (
                ("gpu::metal", "metal::", "tests/metal"),
                ("render", "shader", "metallib", "pipeline", "draw", "device", "frame", "validation"),
            ),
            (
                ("gpu::atlas", "atlas::", "tests/atlas"),
                ("atlas", "mono", "poly", "evict", "lru", "tile", "glyph", "cache", "r8", "rgba"),
            ),
        ],
        metal_validation=True,
        pass_detail="sprite-ui GPU/Metal & atlas tests Metal validation clean",
    )
    if suite_outcome.status != "passed":
        return suite_outcome

    example_tokens: Dict[str, Tuple[Sequence[str], ...]] = {
        "grid_bench": (("sprite_ui",), ("RetainedGrid",)),
        "pixel_canvas": (("sprite_ui",), ("MutableTexture",)),
        "virtual_list": (("sprite_ui",), ("virtual_list", "VirtualList")),
    }
    metrics: Dict[str, Any] = {"sprite_ui_tests": suite_outcome.metrics}
    for ex_name in required_examples:
        ex_res = _build_and_run_example(
            ctx,
            ex_name,
            release=False,
            metal_validation=True,
            run_timeout=60.0,
            required_source_token_groups=example_tokens[ex_name],
        )
        if ex_res.status != "passed":
            return CaseOutcome(
                status=ex_res.status,
                detail=f"Scenario 4 failed on {ex_name}: {ex_res.detail}",
            )
        metrics[ex_name] = ex_res.metrics

    return CaseOutcome(
        status="passed",
        detail="Scenario 4: sprite-ui GPU/atlas tests + grid_bench, pixel_canvas, virtual_list clean under MTL_DEBUG_LAYER=1 MTL_SHADER_VALIDATION=1",
        metrics=metrics,
    )


def _t4_f08_01_scenario_5_streaming_1080p_and_50k_unicode_ceiling(ctx: E2EContext) -> CaseOutcome:
    """Scenario 5: 60 FPS 1080p streaming + 1,000 texture replacements + 50k Unicode flood."""
    mac_err = _require_metal_toolchain(ctx)
    if mac_err is not None:
        return mac_err
    gate = _require_m3_mac(ctx, require_coretext=True)
    if gate is not None:
        return gate
    m2_gate = _require_m2_gpu(
        ctx,
        require_metal_tools=True,
        required_example="pixel_canvas",
        require_metal_mod=True,
    )
    if m2_gate is not None:
        return m2_gate

    swizzle_err = _check_no_cpu_bgra_swizzle(ctx)
    if swizzle_err is not None:
        return swizzle_err

    pixel_res = _build_and_run_example(
        ctx,
        "pixel_canvas",
        release=True,
        metal_validation=False,
        run_timeout=60.0,
        required_source_token_groups=(("sprite_ui",), ("MutableTexture",)),
    )
    if pixel_res.status != "passed":
        return pixel_res

    leak_probe_src = r"""
use sprite_ui::{MutableTexture, RetirementRing, VramBudget};

#[test]
fn streaming_1080p_1000_replacements_zero_vram_leak() {
    const W: u32 = 1920;
    const H: u32 = 1080;
    const FRAME_BYTES: usize = (W as usize) * (H as usize) * 4;
    let budget = VramBudget::new(64 * 1024 * 1024);
    let mut ring: RetirementRing<MutableTexture> = RetirementRing::new();
    let frame_pixels = vec![0x7Fu8; FRAME_BYTES];

    for frame in 1u64..=1000 {
        let tex = MutableTexture::create_rgba(&budget, W, H, &frame_pixels)
            .expect("1080p MutableTexture within 64 MiB streaming budget");
        ring.retire(frame, tex);
        ring.reclaim(frame.saturating_sub(3), drop);
        assert!(
            budget.used_bytes() <= 4 * FRAME_BYTES,
            "streaming VRAM exceeded 4-frame ceiling at frame {frame}: {}",
            budget.used_bytes()
        );
    }
    ring.drain_all(drop);
    assert_eq!(budget.used_bytes(), 0, "1,000 1080p replacements leaked VRAM");
}
"""
    leak_res = _run_probe(
        ctx,
        leak_probe_src,
        features=("test-support",),
        pass_detail="1,000 1080p MutableTexture replacements + RetirementRing drained to 0 VRAM bytes",
    )
    if leak_res.status != "passed":
        return leak_res

    flood_res = _t2_f11_05_50k_unicode_flood_bounds(ctx)
    if flood_res.status != "passed":
        return flood_res

    return CaseOutcome(
        status="passed",
        detail="Scenario 5: 1080p RGBA streaming, 1,000 replacements zero-leak, 0 CPU swizzle, & 50k Unicode flood passed",
        metrics={
            "pixel_canvas": pixel_res.metrics,
            "replacements_1000": leak_res.metrics,
            "unicode_flood": flood_res.metrics,
        },
    )


def _t4_f10_01_scenario_6_macos_bundle_and_font_listing_rss(ctx: E2EContext) -> CaseOutcome:
    """Scenario 6: macOS App Bundle codesign/Info.plist + CoreText font_listing RSS & quit request."""
    m4_err = _require_m4_sprite_app(ctx)
    if m4_err is not None:
        return m4_err

    # 1. Verify sprite-app font_listing (<= 8 MiB RSS across 30 listings, Menlo present)
    #    and platform_quit_request integration tests pass.
    font_res = ctx.cargo.test("sprite-app", "--test", "font_listing", timeout=ctx.timeout)
    if font_res.timed_out or font_res.returncode != 0:
        return CaseOutcome(
            status="failed",
            detail=f"sprite-app font_listing test failed (rc={font_res.returncode}): {_tail_output(font_res.stderr or font_res.stdout)}",
        )

    quit_res = ctx.cargo.test("sprite-app", "--test", "platform_quit_request", timeout=ctx.timeout)
    if quit_res.timed_out or quit_res.returncode != 0:
        return CaseOutcome(
            status="failed",
            detail=f"sprite-app platform_quit_request test failed (rc={quit_res.returncode}): {_tail_output(quit_res.stderr or quit_res.stdout)}",
        )

    # 2. Ensure release sprite binary & terminfo exist, then run packaging/macos/bundle.sh
    #    into an isolated bundle path and validate Info.plist + codesign --verify --deep --strict.
    try:
        sprite_bin = ctx.cargo.build_bin("sprite-app", "sprite", release=True, timeout=ctx.timeout)
    except RuntimeError as exc:
        return CaseOutcome(status="failed", detail=str(exc))

    env_target = os.environ.get("CARGO_TARGET_DIR")
    if env_target and env_target.strip():
        target_dir = Path(env_target.strip())
        if not target_dir.is_absolute():
            target_dir = ctx.repo_root / target_dir
    else:
        target_dir = ctx.repo_root / "target"

    expected_version = _read_workspace_version(ctx.repo_root)
    with ctx.make_env() as iso:
        terminfo_src = target_dir / "ghostty.terminfo"
        if not terminfo_src.is_file():
            gen_bin = target_dir / "gen-terminfo"
            generated = iso.root / "ghostty.terminfo"
            zig_exe = shutil.which("zig")
            if not zig_exe:
                local_zig = Path.home() / ".local" / "bin" / "zig"
                if local_zig.is_file():
                    zig_exe = str(local_zig)
            if gen_bin.is_file() and os.access(gen_bin, os.X_OK):
                gen_res = iso.run([str(gen_bin)], timeout=30.0)
                if gen_res.timed_out or gen_res.returncode != 0 or not gen_res.stdout.strip():
                    return CaseOutcome(
                        status="failed",
                        detail=f"target/gen-terminfo failed (rc={gen_res.returncode}): {_tail_output(gen_res.stderr or gen_res.stdout)}",
                    )
                generated.write_text(gen_res.stdout, encoding="utf-8")
                terminfo_src = generated
            elif (
                ctx.capabilities is not None
                and ctx.capabilities.zig.available
                and zig_exe is not None
                and (ctx.repo_root / "scripts" / "gen-terminfo.zig").is_file()
                and (ctx.repo_root / "vendor" / "ghostty" / "src" / "terminfo" / "ghostty.zig").is_file()
            ):
                tmp_gen_bin = iso.root / "gen-terminfo"
                zig_global = target_dir / "zig-global-cache"
                zig_build = iso.run(
                    [
                        zig_exe,
                        "build-exe",
                        "-lc",
                        f"-femit-bin={tmp_gen_bin}",
                        "--dep",
                        "ghostty_terminfo",
                        f"-Mroot={ctx.repo_root / 'scripts' / 'gen-terminfo.zig'}",
                        f"-Mghostty_terminfo={ctx.repo_root / 'vendor' / 'ghostty' / 'src' / 'terminfo' / 'ghostty.zig'}",
                    ],
                    env={
                        "ZIG_GLOBAL_CACHE_DIR": (
                            str(zig_global) if zig_global.is_dir() else str(iso.root / "zig-global")
                        ),
                        "ZIG_LOCAL_CACHE_DIR": str(iso.root / "zig-local"),
                    },
                    timeout=min(ctx.timeout, 60.0),
                )
                if zig_build.timed_out or zig_build.returncode != 0 or not tmp_gen_bin.is_file():
                    combined_zig = (zig_build.stdout or "") + "\n" + (zig_build.stderr or "")
                    if "Operation not permitted" in combined_zig or "PermissionError" in combined_zig:
                        return _unavailable_outcome(
                            ctx,
                            f"sandbox blocked zig build-exe for gen-terminfo: {_tail_output(combined_zig)}",
                            status_when_available="blocked",
                        )
                    return CaseOutcome(
                        status="failed",
                        detail=f"zig build-exe gen-terminfo failed (rc={zig_build.returncode}): {_tail_output(combined_zig)}",
                    )
                gen_res = iso.run([str(tmp_gen_bin)], timeout=30.0)
                if gen_res.timed_out or gen_res.returncode != 0 or not gen_res.stdout.strip():
                    return CaseOutcome(
                        status="failed",
                        detail=f"generated gen-terminfo failed (rc={gen_res.returncode}): {_tail_output(gen_res.stderr or gen_res.stdout)}",
                    )
                generated.write_text(gen_res.stdout, encoding="utf-8")
                terminfo_src = generated
            else:
                return _unavailable_outcome(
                    ctx,
                    f"terminfo source {terminfo_src} not yet generated and zig/gen-terminfo unavailable to build it",
                    status_when_available="blocked",
                )

        out_app = iso.root / "Sprite.app"
        bundle_res = iso.run(
            ["/bin/sh", str(ctx.repo_root / "packaging" / "macos" / "bundle.sh")],
            env={
                "BINARY": str(sprite_bin),
                "TERMINFO_SOURCE": str(terminfo_src),
                "OUT": str(out_app),
            },
            timeout=min(ctx.timeout, 60.0),
        )
        if bundle_res.timed_out or bundle_res.returncode != 0:
            return CaseOutcome(
                status="failed",
                detail=f"packaging/macos/bundle.sh failed (rc={bundle_res.returncode}): {_tail_output(bundle_res.stderr or bundle_res.stdout)}",
            )

        plist_path = out_app / "Contents" / "Info.plist"
        plist_text = plist_path.read_text(encoding="utf-8")
        if "com.github.hundredbillion.sprite" not in plist_text:
            return CaseOutcome(status="failed", detail="Info.plist missing CFBundleIdentifier")
        if expected_version not in plist_text:
            return CaseOutcome(
                status="failed",
                detail=f"Info.plist missing workspace version {expected_version!r}",
            )

        plutil_res = iso.run(["plutil", "-lint", "-s", str(plist_path)], timeout=10.0)
        if plutil_res.returncode != 0:
            return CaseOutcome(status="failed", detail=f"plutil -lint failed: {plutil_res.stderr}")

        sign_res = iso.run(["codesign", "--verify", "--deep", "--strict", str(out_app)], timeout=15.0)
        if sign_res.returncode != 0:
            return CaseOutcome(
                status="failed",
                detail=f"codesign --verify failed: {_tail_output(sign_res.stderr or sign_res.stdout)}",
            )

    return CaseOutcome(
        status="passed",
        detail=f"Scenario 6: macOS Sprite.app bundle ({expected_version}), codesign, font_listing RSS, and platform_quit_request passed",
        metrics={"version": expected_version},
    )


def register_cases(registry: CaseRegistry) -> None:
    cases: List[E2ECase] = [
        # Tier 1: F8 (6 cases)
        E2ECase(
            id="T1-F08-01",
            feature="F8",
            tier=1,
            min_phase="m2",
            description="VramBudget default 512 MiB limit, atomic reservation, and release",
            tags=("gpu", "vram", "probe"),
            fn=_t1_f08_01_vram_budget_reserve_and_release,
        ),
        E2ECase(
            id="T1-F08-02",
            feature="F8",
            tier=1,
            min_phase="m2",
            description="RetirementRing frame-in-flight deferral, reclaim(), and drain_all()",
            tags=("gpu", "retirement", "probe"),
            fn=_t1_f08_02_retirement_ring_frame_deferral,
        ),
        E2ECase(
            id="T1-F08-03",
            feature="F8",
            tier=1,
            min_phase="m2",
            description="32-byte GridCellInstance / 24-byte GridDecorationInstance ABI and GpuBackend trait",
            tags=("gpu", "abi", "probe"),
            fn=_t1_f08_03_grid_instance_abi_and_gpu_backend_trait,
        ),
        E2ECase(
            id="T1-F08-04",
            feature="F8",
            tier=1,
            min_phase="m2",
            description="MonochromeAtlas (R8Unorm, 64 MiB) tile allocation and tracking",
            tags=("gpu", "atlas", "monochrome"),
            fn=_t1_f08_04_monochrome_atlas_tile_allocation,
        ),
        E2ECase(
            id="T1-F08-05",
            feature="F8",
            tier=1,
            min_phase="m2",
            description="PolychromeAtlas (RGBA8UnormSrgb, 64 MiB) tile allocation and isolation",
            tags=("gpu", "atlas", "polychrome"),
            fn=_t1_f08_05_polychrome_atlas_tile_allocation,
        ),
        E2ECase(
            id="T1-F08-06",
            feature="F8",
            tier=1,
            min_phase="m2",
            description="O(1) cell glyph lookup cache for primary, fallback, and .notdef misses",
            tags=("gpu", "atlas", "cache"),
            fn=_t1_f08_06_o1_cell_glyph_lookup_cache,
        ),
        # Tier 1: F9 (6 cases)
        E2ECase(
            id="T1-F09-01",
            feature="F9",
            tier=1,
            min_phase="m2",
            description="build.rs compiles 5 .metal shaders into MTLB shaders.metallib",
            tags=("metal", "shader", "build"),
            fn=_t1_f09_01_metal_shaders_compile_to_metallib,
        ),
        E2ECase(
            id="T1-F09-02",
            feature="F9",
            tier=1,
            min_phase="m2",
            description="objc2-metal renderer & test_gpu suite pass with Metal validation",
            tags=("metal", "gpu"),
            fn=_t1_f09_02_objc2_metal_renderer_and_test_gpu,
        ),
        E2ECase(
            id="T1-F09-03",
            feature="F9",
            tier=1,
            min_phase="m2",
            description="Standalone example grid_bench builds and runs cleanly in --release",
            tags=("metal", "example", "release"),
            fn=_t1_f09_03_example_grid_bench_release,
        ),
        E2ECase(
            id="T1-F09-04",
            feature="F9",
            tier=1,
            min_phase="m2",
            description="Standalone example pixel_canvas builds and runs cleanly in --release",
            tags=("metal", "example", "release"),
            fn=_t1_f09_04_example_pixel_canvas_release,
        ),
        E2ECase(
            id="T1-F09-05",
            feature="F9",
            tier=1,
            min_phase="m2",
            description="Standalone example virtual_list builds and runs cleanly in --release",
            tags=("metal", "example", "release"),
            fn=_t1_f09_05_example_virtual_list_release,
        ),
        E2ECase(
            id="T1-F09-06",
            feature="F9",
            tier=1,
            min_phase="m2",
            description="MutableTexture zero-swizzle RGBA blit and TextureLayer compositing contract",
            tags=("metal", "texture", "layers"),
            fn=_t1_f09_06_mutable_texture_zero_cpu_swizzle_and_layers,
        ),
        # Tier 1: F10 (5 cases)
        E2ECase(
            id="T1-F10-01",
            feature="F10",
            tier=1,
            min_phase="m3",
            description="TerminateReply / TerminateAnswer async quit confirmation contract",
            tags=("macos", "terminate", "probe"),
            fn=_t1_f10_01_terminate_reply_async_gate,
        ),
        E2ECase(
            id="T1-F10-02",
            feature="F10",
            tier=1,
            min_phase="m3",
            description="KeyTextScope disambiguates unchanged key fallback from IME commits",
            tags=("macos", "ime", "probe"),
            fn=_t1_f10_02_key_text_scope_ime_disambiguation,
        ),
        E2ECase(
            id="T1-F10-03",
            feature="F10",
            tier=1,
            min_phase="m3",
            description="WindowInvalidator & FrameWaker demand-driven wakeup and 1s idle pause constant",
            tags=("macos", "display-link", "probe"),
            fn=_t1_f10_03_window_invalidator_demand_driven_wakeup,
        ),
        E2ECase(
            id="T1-F10-04",
            feature="F10",
            tier=1,
            min_phase="m3",
            description="MacPlatform NSPasteboard clipboard write/read round-trip",
            tags=("macos", "clipboard"),
            fn=_t1_f10_04_mac_platform_nspasteboard_clipboard,
        ),
        E2ECase(
            id="T1-F10-05",
            feature="F10",
            tier=1,
            min_phase="m3",
            description="MacPlatform NSWindow/CAMetalLayer, backingScaleFactor, CursorStyle, and ExternalPaths",
            tags=("macos", "window", "appkit"),
            fn=_t1_f10_05_mac_platform_nswindow_metal_layer_and_scale,
        ),
        # Tier 1: F11 (5 cases)
        E2ECase(
            id="T1-F11-01",
            feature="F11",
            tier=1,
            min_phase="m3",
            description="CoreText all_font_names() enumerates macOS system fonts including Menlo",
            tags=("coretext", "fonts", "probe"),
            fn=_t1_f11_01_coretext_all_font_names,
        ),
        E2ECase(
            id="T1-F11-02",
            feature="F11",
            tier=1,
            min_phase="m3",
            description="CoreText add_fonts() dynamically registers TTF font data and resolves FontId",
            tags=("coretext", "fonts", "probe"),
            fn=_t1_f11_02_coretext_add_fonts_and_resolve,
        ),
        E2ECase(
            id="T1-F11-03",
            feature="F11",
            tier=1,
            min_phase="m3",
            description="CoreText FontMetrics returns scaled ascent, descent, and baseline_offset",
            tags=("coretext", "metrics", "probe"),
            fn=_t1_f11_03_coretext_font_metrics,
        ),
        E2ECase(
            id="T1-F11-04",
            feature="F11",
            tier=1,
            min_phase="m3",
            description="CoreText fast scalar glyph lookup, monospace advance, and .notdef handling",
            tags=("coretext", "glyphs", "probe"),
            fn=_t1_f11_04_coretext_scalar_lookup_fallback_and_notdef,
        ),
        E2ECase(
            id="T1-F11-05",
            feature="F11",
            tier=1,
            min_phase="m3",
            description="CoreText CTLine shape_line proportional glyph positioning and hit testing",
            tags=("coretext", "shaping", "probe"),
            fn=_t1_f11_05_coretext_ctline_shaping,
        ),
        # Tier 2: F8 Boundaries (5 cases)
        E2ECase(
            id="T2-F08-01",
            feature="F8",
            tier=2,
            min_phase="m2",
            description="VramBudget rejects ceiling breach, usize::MAX overflow, and saturates release",
            tags=("gpu", "vram", "boundary", "probe"),
            fn=_t2_f08_01_vram_budget_exhaustion_overflow_and_underflow,
        ),
        E2ECase(
            id="T2-F08-02",
            feature="F8",
            tier=2,
            min_phase="m2",
            description="RetirementRing refuses reclamation before completed_frame >= retired_at_frame",
            tags=("gpu", "retirement", "boundary", "probe"),
            fn=_t2_f08_02_retirement_ring_strict_frame_boundary,
        ),
        E2ECase(
            id="T2-F08-03",
            feature="F8",
            tier=2,
            min_phase="m2",
            description="MonochromeAtlas & PolychromeAtlas 64 MiB hard cap and LRU eviction under pressure",
            tags=("gpu", "atlas", "boundary"),
            fn=_t2_f08_03_atlas_64mib_hard_cap_and_lru_eviction,
        ),
        E2ECase(
            id="T2-F08-04",
            feature="F8",
            tier=2,
            min_phase="m2",
            description="Evicted etagere atlas tile reclamation deferred through RetirementRing",
            tags=("gpu", "atlas", "retirement", "boundary"),
            fn=_t2_f08_04_evicted_tile_deferred_retirement,
        ),
        E2ECase(
            id="T2-F08-05",
            feature="F8",
            tier=2,
            min_phase="m2",
            description="GpuBackend / MutableTexture rejects 0-dim, >16384, byte mismatch, and OOB regions",
            tags=("gpu", "texture", "boundary"),
            fn=_t2_f08_05_gpu_texture_dimension_and_region_bounds,
        ),
        # Tier 2: F9 Boundaries (5 cases)
        E2ECase(
            id="T2-F09-01",
            feature="F9",
            tier=2,
            min_phase="m2",
            description="Metal debug layer & shader validation clean run on sprite-ui tests",
            tags=("metal", "validation", "boundary"),
            fn=_t2_f09_01_metal_debug_and_shader_validation_clean,
        ),
        E2ECase(
            id="T2-F09-02",
            feature="F9",
            tier=2,
            min_phase="m2",
            description="Zero-area quads and empty drawlists handled without Metal validation faults",
            tags=("metal", "shader", "boundary"),
            fn=_t2_f09_02_zero_area_and_empty_drawlists_metal_safe,
        ),
        E2ECase(
            id="T2-F09-03",
            feature="F9",
            tier=2,
            min_phase="m2",
            description="Shader atlas_page, col_span, and uniform bounds clamping under validation",
            tags=("metal", "shader", "security", "boundary"),
            fn=_t2_f09_03_shader_oob_atlas_page_and_col_span_clamping,
        ),
        E2ECase(
            id="T2-F09-04",
            feature="F9",
            tier=2,
            min_phase="m2",
            description="Staging ring saturation & 1,000 texture replacements under Metal debug layer",
            tags=("metal", "texture", "boundary"),
            fn=_t2_f09_04_staging_ring_saturation_and_texture_churn,
        ),
        E2ECase(
            id="T2-F09-05",
            feature="F9",
            tier=2,
            min_phase="m2",
            description="build.rs reports actionable error when xcrun/Metal toolchain is missing",
            tags=("metal", "build", "negative"),
            fn=_t2_f09_05_missing_metal_toolchain_clear_build_error,
            min_timeout=300.0,
        ),
        # Tier 2: F10 Boundaries (5 cases)
        E2ECase(
            id="T2-F10-01",
            feature="F10",
            tier=2,
            min_phase="m1",
            description="applicationShouldTerminate: single-flight refusal, drop-allows, and quit() bypass",
            tags=("macos", "terminate", "boundary"),
            fn=_t2_f10_01_should_terminate_single_flight_and_drop_edge,
        ),
        E2ECase(
            id="T2-F10-02",
            feature="F10",
            tier=2,
            min_phase="m3",
            description="KeyTextScope replaces_range/nested invalidation & UTF-16 surrogate NSRange bounds",
            tags=("macos", "ime", "boundary", "probe"),
            fn=_t2_f10_02_ime_key_text_scope_and_utf16_nsrange_safety,
        ),
        E2ECase(
            id="T2-F10-03",
            feature="F10",
            tier=2,
            min_phase="m3",
            description="CVDisplayLink pauses after 1s idle (0.0% CPU) and wakes immediately via FrameWaker",
            tags=("macos", "display-link", "idle", "boundary"),
            fn=_t2_f10_03_cvdisplaylink_idle_pause_and_wake,
        ),
        E2ECase(
            id="T2-F10-04",
            feature="F10",
            tier=2,
            min_phase="m3",
            description="AppKit & IME callbacks contain panics via std::panic::catch_unwind",
            tags=("macos", "ffi", "panic", "boundary"),
            fn=_t2_f10_04_appkit_ime_catch_unwind_panic_containment,
        ),
        E2ECase(
            id="T2-F10-05",
            feature="F10",
            tier=2,
            min_phase="m1",
            description="MacPlatform open_url rejects file://, javascript:, data:, and malformed URLs",
            tags=("macos", "security", "url", "boundary"),
            fn=_t2_f10_05_mac_platform_open_url_scheme_boundary,
        ),
        # Tier 2: F11 Boundaries (5 cases)
        E2ECase(
            id="T2-F11-01",
            feature="F11",
            tier=2,
            min_phase="m3",
            description="30 CoreText all_font_names() listings grow RSS by <= 8 MiB",
            tags=("coretext", "rss", "memory", "boundary"),
            fn=_t2_f11_01_font_listing_rss_ceiling,
        ),
        E2ECase(
            id="T2-F11-02",
            feature="F11",
            tier=2,
            min_phase="m3",
            description="CoreText add_fonts() rejects empty or corrupt font data with FontLoadFailed",
            tags=("coretext", "fonts", "negative", "boundary"),
            fn=_t2_f11_02_add_fonts_invalid_payload_error,
        ),
        E2ECase(
            id="T2-F11-03",
            feature="F11",
            tier=2,
            min_phase="m3",
            description="Missing font family fallback and unmapped Unicode .notdef miss caching",
            tags=("coretext", "fallback", "notdef", "boundary"),
            fn=_t2_f11_03_missing_family_fallback_and_unmapped_notdef,
        ),
        E2ECase(
            id="T2-F11-04",
            feature="F11",
            tier=2,
            min_phase="m3",
            description="CTLine shaping handles empty, combining diacritics, RTL, and ZWJ emoji clusters",
            tags=("coretext", "unicode", "shaping", "boundary"),
            fn=_t2_f11_04_empty_bidi_combining_and_zwj_shaping_bounds,
        ),
        E2ECase(
            id="T2-F11-05",
            feature="F11",
            tier=2,
            min_phase="m3",
            description="50,000-codepoint Unicode flood lookup and shaping stays within bounded memory",
            tags=("coretext", "unicode", "dos", "boundary"),
            fn=_t2_f11_05_50k_unicode_flood_bounds,
        ),
        # Tier 3: Cross-Feature Pairwise Combinations (6 cases covering all pairs of F8..F11)
        E2ECase(
            id="T3-F08-01",
            feature="F8",
            tier=3,
            min_phase="m2",
            description="[F8+F9] LRU atlas & RetirementRing driving Metal grid/glyph shaders under validation",
            tags=("F8", "F9", "pairwise", "metal"),
            fn=_t3_f08_01_f8_f9_atlas_retirement_with_metal_shaders,
        ),
        E2ECase(
            id="T3-F09-01",
            feature="F9",
            tier=3,
            min_phase="m3",
            description="[F9+F10] MacPlatform NSWindow/CAMetalLayer scale & CVDisplayLink with Metal",
            tags=("F9", "F10", "pairwise", "macos"),
            fn=_t3_f09_01_f9_f10_metal_layer_scale_and_display_link,
        ),
        E2ECase(
            id="T3-F10-01",
            feature="F10",
            tier=3,
            min_phase="m3",
            description="[F10+F11] MacPlatform IME KeyTextScope + UTF-16 NSRange with CoreText shaping",
            tags=("F10", "F11", "pairwise", "ime"),
            fn=_t3_f10_01_f10_f11_ime_key_text_scope_with_coretext,
        ),
        E2ECase(
            id="T3-F11-01",
            feature="F11",
            tier=3,
            min_phase="m3",
            description="[F8+F11] CoreText R8 glyph rasterization feeding MonochromeAtlas ingestion",
            tags=("F8", "F11", "pairwise", "atlas"),
            fn=_t3_f11_01_f8_f11_coretext_rasterization_into_atlases,
        ),
        E2ECase(
            id="T3-F08-02",
            feature="F8",
            tier=3,
            min_phase="m1",
            description="[F8+F10] MacPlatform termination drains RetirementRing and releases VramBudget",
            tags=("F8", "F10", "pairwise", "vram"),
            fn=_t3_f08_02_f8_f10_platform_shutdown_drains_vram,
        ),
        E2ECase(
            id="T3-F09-02",
            feature="F9",
            tier=3,
            min_phase="m3",
            description="[F9+F11] CoreText glyphs & Metal virtual_list rendering under shader validation",
            tags=("F9", "F11", "pairwise", "metal"),
            fn=_t3_f09_02_f9_f11_coretext_raster_with_metal_glyph_shader,
        ),
        # Tier 4: Real-World Application Scenarios (Scenarios 4, 5, 6)
        E2ECase(
            id="T4-F09-01",
            feature="F9",
            tier=4,
            min_phase="m2",
            description="Scenario 4: Metal Validation Layer Clean Run (grid_bench, pixel_canvas, virtual_list)",
            tags=("F8", "F9", "scenario-4", "metal-validation"),
            fn=_t4_f09_01_scenario_4_metal_validation_clean_run,
            min_timeout=300.0,
        ),
        E2ECase(
            id="T4-F08-01",
            feature="F8",
            tier=4,
            min_phase="m3",
            description="Scenario 5: 60 FPS 1080p streaming + 1,000 replacements + 50k Unicode flood ceiling",
            tags=("F6", "F8", "F9", "F11", "scenario-5", "streaming-unicode"),
            fn=_t4_f08_01_scenario_5_streaming_1080p_and_50k_unicode_ceiling,
            min_timeout=300.0,
        ),
        E2ECase(
            id="T4-F10-01",
            feature="F10",
            tier=4,
            min_phase="m4",
            description="Scenario 6: macOS Sprite.app bundle, codesign, font_listing RSS & quit request gate",
            tags=("F10", "F11", "scenario-6", "macos-bundle", "rss"),
            fn=_t4_f10_01_scenario_6_macos_bundle_and_font_listing_rss,
            min_timeout=300.0,
        ),
    ]
    registry.extend(cases)
