from __future__ import annotations

import json
import os
import re
import shutil
import signal
import subprocess
import tempfile
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple

from lib.cargo import _strip_toml_comments
from lib.registry import CaseOutcome, CaseRegistry, E2ECase, E2EContext

# Module-level cache of compiled external probe test executables keyed by
# (repo_root, target_dir, group_key, features, extra_deps). Each cached entry is
# either a Path to the compiled test binary or an error tuple ("error", detail).
_BATCH_CACHE: Dict[
    Tuple[str, str, str, Tuple[str, ...], Tuple[Tuple[str, str], ...]], Any
] = {}


def _missing_modules(ctx: E2EContext, required: Sequence[str]) -> List[str]:
    caps = ctx.capabilities
    mods: Dict[str, bool] = getattr(caps, "sprite_ui_modules", {}) if caps is not None else {}
    return [m for m in required if not mods.get(m, False)]


def _check_required_modules(
    ctx: E2EContext,
    required: Sequence[str],
    feature_label: str,
) -> Optional[CaseOutcome]:
    missing = _missing_modules(ctx, required)
    if not missing:
        return None
    msg = (
        f"Pending M1 {feature_label} module(s) not yet present in crates/sprite-ui/src: "
        f"{', '.join(missing)}"
    )
    if ctx.strict:
        return CaseOutcome(status="failed", detail=msg)
    return CaseOutcome(status="skipped", detail=msg)


def _format_external_manifest(
    repo_root: Path,
    crate_name: str,
    *,
    features: Sequence[str] = (),
    extra_deps: Optional[Dict[str, str]] = None,
) -> str:
    sprite_ui_path = (repo_root / "crates" / "sprite-ui").resolve()
    macros_path = (repo_root / "crates" / "sprite-ui-macros").resolve()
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


def _extract_test_exe(stdout: str, crate_name: str) -> Optional[Path]:
    for line in stdout.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError:
            continue
        if obj.get("reason") != "compiler-artifact":
            continue
        exe = obj.get("executable")
        if not exe:
            continue
        target = obj.get("target") or {}
        profile = obj.get("profile") or {}
        if profile.get("test", False) and target.get("name") == crate_name:
            return Path(exe)
    return None


def _parse_error_codes(stdout: str) -> List[str]:
    codes: List[str] = []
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
        if msg.get("level") != "error":
            continue
        code_obj = msg.get("code")
        if isinstance(code_obj, dict) and code_obj.get("code"):
            codes.append(str(code_obj["code"]))
    return codes


def _build_batch_exe(
    ctx: E2EContext,
    group_key: str,
    rust_source: str,
    *,
    features: Sequence[str] = (),
    extra_deps: Optional[Dict[str, str]] = None,
) -> Tuple[Optional[Path], Optional[CaseOutcome]]:
    probe = ctx.probe
    target_dir = getattr(probe, "target_dir", ctx.repo_root / "target")
    toolchain = getattr(probe, "toolchain", "1.98.1")
    feat_key = tuple(features)
    deps_key = tuple(sorted((extra_deps or {}).items()))
    cache_key = (
        str(ctx.repo_root.resolve()),
        str(Path(target_dir).resolve()),
        group_key,
        feat_key,
        deps_key,
    )

    cached = _BATCH_CACHE.get(cache_key)
    if isinstance(cached, Path) and cached.is_file():
        return cached, None
    if isinstance(cached, tuple) and cached[0] == "error":
        _, detail = cached
        return None, CaseOutcome(status="failed", detail=detail)

    crate_name = f"sp_e2e_{group_key}"
    tmp_base = os.environ.get("TMPDIR") or "/tmp"
    if not Path(tmp_base).is_dir():
        tmp_base = "/tmp"
    with tempfile.TemporaryDirectory(prefix="sp-e2e-p-", dir=tmp_base) as tmp_dir:
        probe_dir = Path(tmp_dir)
        lock_src = ctx.repo_root / "Cargo.lock"
        if lock_src.is_file():
            shutil.copy2(lock_src, probe_dir / "Cargo.lock")
        tc_src = ctx.repo_root / "rust-toolchain.toml"
        if tc_src.is_file():
            shutil.copy2(tc_src, probe_dir / "rust-toolchain.toml")

        manifest = _format_external_manifest(
            ctx.repo_root,
            crate_name,
            features=features,
            extra_deps=extra_deps,
        )
        (probe_dir / "Cargo.toml").write_text(manifest, encoding="utf-8")
        src_dir = probe_dir / "src"
        src_dir.mkdir(parents=True, exist_ok=True)
        (src_dir / "lib.rs").write_text(rust_source, encoding="utf-8")

        env = os.environ.copy()
        env["CARGO_TARGET_DIR"] = str(target_dir)
        env["RUSTUP_TOOLCHAIN"] = toolchain

        timeout_secs = max(10.0, float(ctx.timeout) - 2.0)
        proc = subprocess.Popen(
            ["cargo", "test", "--offline", "--no-run", "--message-format=json"],
            cwd=str(probe_dir),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )
        try:
            stdout, stderr = proc.communicate(timeout=timeout_secs)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except OSError:
                pass
            try:
                proc.communicate(timeout=2.0)
            except Exception:
                pass
            detail = f"External probe build for {group_key} timed out after {timeout_secs:.1f}s"
            _BATCH_CACHE[cache_key] = ("error", detail)
            return None, CaseOutcome(status="failed", detail=detail)
        except BaseException:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except OSError:
                pass
            try:
                proc.kill()
            except OSError:
                pass
            try:
                proc.wait(timeout=2.0)
            except Exception:
                pass
            raise

        if proc.returncode != 0:
            codes = _parse_error_codes(stdout or "")
            tail = "\n".join((stderr or stdout or "").splitlines()[-25:])
            detail = f"External probe build failed for {group_key} (rc={proc.returncode}, codes={codes}):\n{tail}"
            _BATCH_CACHE[cache_key] = ("error", detail)
            return None, CaseOutcome(status="failed", detail=detail)

        exe_path = _extract_test_exe(stdout or "", crate_name)
        if exe_path is None or not exe_path.is_file():
            detail = f"Could not locate compiled test executable for {crate_name}"
            _BATCH_CACHE[cache_key] = ("error", detail)
            return None, CaseOutcome(status="failed", detail=detail)

        _BATCH_CACHE[cache_key] = exe_path
        return exe_path, None


def _run_batch_test(
    ctx: E2EContext,
    group_key: str,
    test_name: str,
    rust_source: str,
    *,
    features: Sequence[str] = (),
    extra_deps: Optional[Dict[str, str]] = None,
) -> CaseOutcome:
    # Support custom/mocked ProbeRunner in unit tests when `target_dir` is absent.
    if not hasattr(ctx.probe, "target_dir"):
        res = ctx.probe.run_test(
            rust_source,
            features=features,
            extra_deps=extra_deps,
            timeout=ctx.timeout,
        )
        if res.passed:
            return CaseOutcome(
                status="passed",
                detail=f"probe test {test_name} passed ({res.duration_ms:.1f}ms)",
                metrics={"duration_ms": round(res.duration_ms, 2)},
            )
        return CaseOutcome(status="failed", detail=res.stderr or res.stdout)

    exe_path, err_outcome = _build_batch_exe(
        ctx,
        group_key,
        rust_source,
        features=features,
        extra_deps=extra_deps,
    )
    if err_outcome is not None:
        return err_outcome

    assert exe_path is not None
    with ctx.make_env() as env:
        proc_res = env.run(
            [str(exe_path), "--exact", test_name, "--nocapture"],
            timeout=max(5.0, float(ctx.timeout) - 2.0),
        )

    if proc_res.timed_out:
        return CaseOutcome(
            status="failed",
            detail=f"Rust probe test {test_name} timed out",
        )
    if proc_res.returncode != 0:
        return CaseOutcome(
            status="failed",
            detail=(
                f"Rust probe test {test_name} failed (rc={proc_res.returncode}):\n"
                f"{proc_res.stdout}\n{proc_res.stderr}"
            ),
        )
    if "1 passed" not in proc_res.stdout or f"{test_name} ... ok" not in proc_res.stdout:
        return CaseOutcome(
            status="failed",
            detail=(
                f"Rust probe test {test_name} did not report exact 1-test pass:\n"
                f"{proc_res.stdout}"
            ),
        )
    return CaseOutcome(
        status="passed",
        detail=f"{test_name} passed in external consumer crate ({proc_res.duration_ms:.1f}ms)",
        metrics={"duration_ms": round(proc_res.duration_ms, 2)},
    )


def _run_compile_fail(
    ctx: E2EContext,
    label: str,
    rust_source: str,
    *,
    expected_codes: Sequence[str] = (),
    expected_substrings: Sequence[str] = (),
    forbid_import_errors: bool = True,
    features: Sequence[str] = (),
) -> CaseOutcome:
    res = ctx.probe.check_compile_fail(
        rust_source,
        expected_codes=expected_codes,
        expected_substrings=expected_substrings,
        forbid_import_errors=forbid_import_errors,
        features=features,
        timeout=max(10.0, float(ctx.timeout) - 2.0),
    )
    if res.passed:
        codes = sorted({d.code for d in res.diagnostics if d.code})
        return CaseOutcome(
            status="passed",
            detail=f"{label} rejected at compile time (codes={codes}, {res.duration_ms:.1f}ms)",
            metrics={"duration_ms": round(res.duration_ms, 2), "codes": codes},
        )
    rendered = "\n".join(d.rendered for d in res.diagnostics[:5])
    return CaseOutcome(
        status="failed",
        detail=(
            f"Expected compile-fail for {label} (codes={list(expected_codes)}, "
            f"substrings={list(expected_substrings)}), rc={res.returncode}:\n{rendered}\n{res.stderr}"
        ),
    )


# ---------------------------------------------------------------------------
# F1: Worktree & Crate Scaffolding (min_phase="m0")
# ---------------------------------------------------------------------------


def _t1_f01_01_worktree_branch_and_members(ctx: E2EContext) -> CaseOutcome:
    with ctx.make_env() as env:
        wt_res = env.run(["git", "rev-parse", "--is-inside-work-tree"], cwd=ctx.repo_root)
        br_res = env.run(["git", "branch", "--show-current"], cwd=ctx.repo_root)
    if wt_res.returncode != 0 or wt_res.stdout.strip() != "true":
        return CaseOutcome("failed", f"Not a valid git worktree: {wt_res.stderr}")
    branch = br_res.stdout.strip()
    if branch != "feat/sprite-gpui":
        return CaseOutcome("failed", f"Expected branch 'feat/sprite-gpui', got {branch!r}")

    members = ctx.cargo.workspace_members()
    for required in ("crates/sprite-ui", "crates/sprite-ui-macros"):
        if required not in members:
            return CaseOutcome("failed", f"Missing workspace member {required!r} in Cargo.toml")

    sibling = ctx.repo_root.parent / "Sprite"
    if sibling.is_dir():
        with ctx.make_env() as env:
            sib_br = env.run(["git", "branch", "--show-current"], cwd=sibling)
        if sib_br.returncode == 0 and sib_br.stdout.strip() != "master":
            return CaseOutcome(
                "failed",
                f"Sibling baseline repo {sibling} should stay on 'master', found {sib_br.stdout.strip()!r}",
            )

    return CaseOutcome("passed", f"worktree active on branch {branch!r} with sprite-ui members")


def _is_rust_ident_char(ch: str) -> bool:
    return ("a" <= ch <= "z") or ("A" <= ch <= "Z") or ("0" <= ch <= "9") or ch == "_"


def _strip_rust_comments(text: str) -> str:
    """Strip Rust `//` and nested `/* ... */` comments while preserving string literals."""
    out: List[str] = []
    i = 0
    n = len(text)
    block_depth = 0
    in_string = False
    while i < n:
        ch = text[i]
        if block_depth > 0:
            if ch == "/" and i + 1 < n and text[i + 1] == "*":
                block_depth += 1
                i += 2
                continue
            if ch == "*" and i + 1 < n and text[i + 1] == "/":
                block_depth -= 1
                i += 2
                continue
            if ch == "\n":
                out.append("\n")
            i += 1
            continue
        if in_string:
            out.append(ch)
            if ch == "\\" and i + 1 < n:
                out.append(text[i + 1])
                i += 2
                continue
            if ch == '"':
                in_string = False
            i += 1
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            while i < n and text[i] != "\n":
                i += 1
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "*":
            block_depth = 1
            i += 2
            continue
        if (i == 0 or not _is_rust_ident_char(text[i - 1])) and (
            ch == "r" or (ch in ("b", "c") and i + 1 < n and text[i + 1] == "r")
        ):
            prefix_len = 1 if ch == "r" else 2
            j = i + prefix_len
            hashes = 0
            while j < n and text[j] == "#":
                hashes += 1
                j += 1
            if j < n and text[j] == '"':
                out.append(text[i : j + 1])
                k = j + 1
                closing_hashes = "#" * hashes
                while k < n:
                    if (
                        text[k] == '"'
                        and k + hashes < n
                        and (hashes == 0 or text[k + 1 : k + 1 + hashes] == closing_hashes)
                    ):
                        out.append(text[k : k + 1 + hashes])
                        k += 1 + hashes
                        break
                    out.append(text[k])
                    k += 1
                i = k
                continue
        if ch == "'":
            if i + 3 < n and text[i + 1] == "\\" and text[i + 3] == "'":
                out.append(text[i : i + 4])
                i += 4
                continue
            if i + 2 < n and text[i + 1] not in ("'", "\\", "\n") and text[i + 2] == "'":
                out.append(text[i : i + 3])
                i += 3
                continue
        if ch == '"':
            in_string = True
            out.append(ch)
            i += 1
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def _t1_f01_02_license_edition_and_lints(ctx: E2EContext) -> CaseOutcome:
    root_toml = _strip_toml_comments(
        (ctx.repo_root / "Cargo.toml").read_text(encoding="utf-8")
    )
    ui_toml = _strip_toml_comments(
        (ctx.repo_root / "crates" / "sprite-ui" / "Cargo.toml").read_text(encoding="utf-8")
    )
    macros_toml = _strip_toml_comments(
        (ctx.repo_root / "crates" / "sprite-ui-macros" / "Cargo.toml").read_text(
            encoding="utf-8"
        )
    )

    required_root_patterns = [
        r'edition\s*=\s*"2024"',
        r'rust-version\s*=\s*"1\.98\.1"',
        r'license\s*=\s*"MIT OR Apache-2\.0"',
        r'unwrap_used\s*=\s*"deny"',
        r'expect_used\s*=\s*"deny"',
        r'wildcard_enum_match_arm\s*=\s*"deny"',
        r'let_underscore_must_use\s*=\s*"deny"',
        r'significant_drop_tightening\s*=\s*"deny"',
    ]
    for pat in required_root_patterns:
        if not re.search(pat, root_toml):
            return CaseOutcome("failed", f"Root Cargo.toml missing pattern: {pat}")

    for crate_label, text in (("sprite-ui", ui_toml), ("sprite-ui-macros", macros_toml)):
        if not re.search(r'license\.workspace\s*=\s*true|license\s*=\s*"MIT OR Apache-2\.0"', text):
            return CaseOutcome("failed", f"{crate_label}/Cargo.toml missing MIT OR Apache-2.0 license")
        if not re.search(r"\[lints\]\s*workspace\s*=\s*true", text):
            return CaseOutcome("failed", f"{crate_label}/Cargo.toml missing [lints] workspace = true")

    return CaseOutcome("passed", "MIT OR Apache-2.0 license, edition 2024, and workspace lints verified")


def _t1_f01_03_zero_sprite_dep_invariant(ctx: E2EContext) -> CaseOutcome:
    deps = {d.lower().replace("_", "-") for d in ctx.cargo.crate_dependencies("sprite-ui")}
    forbidden = {"sprite-term", "sprite-pane", "sprite-app", "gpui", "libghostty-vt", "portable-pty"}
    found = sorted(deps & forbidden)
    if found:
        return CaseOutcome("failed", f"crates/sprite-ui/Cargo.toml contains forbidden deps: {found}")

    res = ctx.cargo.test(
        "sprite-ui",
        "--lib",
        "the_crate_depends_on_no_sprite_crates",
        timeout=ctx.timeout,
    )
    if res.returncode != 0:
        return CaseOutcome("failed", f"sprite-ui dependency invariant test failed:\n{res.stderr}\n{res.stdout}")
    if "1 passed" not in res.stdout:
        return CaseOutcome("failed", f"Expected 1 passed test in cargo output:\n{res.stdout}")
    return CaseOutcome("passed", "sprite-ui zero-Sprite-dependency invariant and unit test passed")


def _t1_f01_04_clippy_and_fmt_clean(ctx: E2EContext) -> CaseOutcome:
    clip = ctx.cargo.clippy(
        ("-p", "sprite-ui", "-p", "sprite-ui-macros", "--all-targets"),
        "--",
        "-D",
        "warnings",
        timeout=ctx.timeout,
    )
    if clip.returncode != 0:
        return CaseOutcome("failed", f"cargo clippy failed:\n{clip.stderr}")

    fmt = ctx.cargo.run(
        ["fmt", "-p", "sprite-ui", "-p", "sprite-ui-macros", "--", "--check"],
        locked=False,
        offline=False,
        timeout=ctx.timeout,
    )
    if fmt.returncode != 0:
        return CaseOutcome("failed", f"cargo fmt --check failed:\n{fmt.stderr}\n{fmt.stdout}")

    return CaseOutcome("passed", "cargo clippy -D warnings and cargo fmt --check clean for sprite-ui crates")


def _t1_f01_05_no_tokio_naga_or_unsafe_send_sync(ctx: E2EContext) -> CaseOutcome:
    deps = {d.lower().replace("_", "-") for d in ctx.cargo.crate_dependencies("sprite-ui")}
    forbidden_runtime = {"tokio", "smol", "async-std", "crossbeam", "wgpu", "naga"}
    found = sorted(deps & forbidden_runtime)
    if found:
        return CaseOutcome("failed", f"sprite-ui pulls forbidden runtime/translator deps: {found}")

    scan_dirs = (
        ctx.repo_root / "crates" / "sprite-ui" / "src",
        ctx.repo_root / "crates" / "sprite-ui-macros" / "src",
    )
    unsafe_pat = re.compile(r"\bunsafe\s+impl\b[^{]*?\b(?:Send|Sync)\b")
    hits: List[str] = []
    for src_dir in scan_dirs:
        if not src_dir.is_dir():
            continue
        for rs_file in sorted(src_dir.rglob("*.rs")):
            content = _strip_rust_comments(rs_file.read_text(encoding="utf-8"))
            if unsafe_pat.search(content):
                hits.append(str(rs_file.relative_to(ctx.repo_root)))
    if hits:
        return CaseOutcome("failed", f"Found forbidden unsafe impl Send/Sync in: {hits}")

    return CaseOutcome("passed", "zero Tokio/wgpu/naga dependencies and zero unsafe impl Send/Sync verified")


def _t2_f01_01_clippy_toml_and_macros_isolation(ctx: E2EContext) -> CaseOutcome:
    for crate_name in ("sprite-ui", "sprite-ui-macros"):
        clippy_toml = ctx.repo_root / "crates" / crate_name / "clippy.toml"
        if not clippy_toml.is_file():
            return CaseOutcome("failed", f"Missing {clippy_toml}")
        txt = clippy_toml.read_text(encoding="utf-8")
        if "allow-unwrap-in-tests = true" not in txt or "allow-expect-in-tests = true" not in txt:
            return CaseOutcome("failed", f"{clippy_toml} missing test unwrap/expect overrides")

    macro_deps = {d.lower().replace("_", "-") for d in ctx.cargo.crate_dependencies("sprite-ui-macros")}
    forbidden = {"sprite-ui", "sprite-term", "sprite-pane", "sprite-app", "gpui", "tokio"}
    found = sorted(macro_deps & forbidden)
    if found:
        return CaseOutcome("failed", f"sprite-ui-macros depends on forbidden crates: {found}")
    return CaseOutcome("passed", "clippy.toml present in both crates and sprite-ui-macros is isolated")


def _t2_f01_02_macro_rejects_arguments_compile_fail(ctx: E2EContext) -> CaseOutcome:
    return _run_compile_fail(
        ctx,
        "sprite_ui::test with arguments",
        "#[sprite_ui::test(unexpected = 1)]\nfn bad_macro_args() {}\n",
        expected_substrings=("attribute argument",),
    )


def _t2_f01_03_macro_rejects_non_function_compile_fail(ctx: E2EContext) -> CaseOutcome:
    return _run_compile_fail(
        ctx,
        "sprite_ui::test on struct",
        "#[sprite_ui::test]\nstruct NotAFunction;\n",
        expected_substrings=("expected `fn`",),
    )


def _t2_f01_04_test_support_gated_without_feature_compile_fail(ctx: E2EContext) -> CaseOutcome:
    return _run_compile_fail(
        ctx,
        "TestDispatcher inaccessible without test-support feature",
        "pub fn should_fail() { let _ = sprite_ui::TestDispatcher::default(); }\n",
        expected_codes=("E0433",),
        forbid_import_errors=False,
        features=(),
    )


def _t2_f01_05_offline_cargo_metadata_lockfile_sync(ctx: E2EContext) -> CaseOutcome:
    res = ctx.cargo.run(["metadata", "--no-deps", "--format-version", "1"], timeout=ctx.timeout)
    if res.returncode != 0:
        return CaseOutcome("failed", f"cargo metadata --locked --offline failed:\n{res.stderr}")
    data = json.loads(res.stdout)
    pkgs = {pkg["name"]: pkg for pkg in data.get("packages", [])}
    for name in ("sprite-ui", "sprite-ui-macros"):
        if name not in pkgs:
            return CaseOutcome("failed", f"Package {name!r} missing from cargo metadata")
        if pkgs[name].get("license") != "MIT OR Apache-2.0":
            return CaseOutcome("failed", f"{name} license mismatch: {pkgs[name].get('license')!r}")
    return CaseOutcome("passed", "cargo metadata --locked --offline verified lockfile & package metadata")


# ---------------------------------------------------------------------------
# F2: Generational IDs & Primitives (min_phase="m1")
# ---------------------------------------------------------------------------

_F2_RUST_SRC = r"""
use sprite_ui::{
    AbsoluteLength, Axis, Background, BorderStyle, Bounds, ColorSpace, Corner, Corners,
    DefiniteLength, DevicePixels, Edges, EntityId, FocusId, FontId, GridId, GridLocation,
    GridPlacement, HandleId, HandleTable, Hsla, Length, Pixels, Point, Rgba, ScaledPixels,
    SharedString, SlotAllocator, TextureId, WindowId, auto, black, blue, bounds, fill, green,
    hsla, linear_color_stop, linear_gradient, outline, percentage, point, px, quad, red,
    relative, rems, rgb, rgba, size, snap_to_device_pixel, snapped_span, white,
};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU32;

#[sprite_ui::test]
fn f2_t1_handles_layout_and_pod() {
    macro_rules! check {
        ($ty:ty) => {
            assert_eq!(std::mem::size_of::<$ty>(), 8);
            assert_eq!(std::mem::align_of::<$ty>(), 8);
            let generation = NonZeroU32::new(11).unwrap();
            let id = <$ty>::from_parts(42, generation);
            assert!(id.is_valid());
            assert_eq!(id.slot(), 42);
            assert_eq!(id.generation(), Some(generation));
            assert_eq!(<$ty>::try_from_raw(id.to_raw()), Some(id));
            let rt: $ty = *bytemuck::from_bytes(bytemuck::bytes_of(&id));
            assert_eq!(rt, id);
        };
    }
    check!(WindowId);
    check!(EntityId);
    check!(GridId);
    check!(TextureId);
    check!(FontId);
    check!(FocusId);
}

#[sprite_ui::test]
fn f2_t1_handle_table_and_slot_allocator() {
    let mut table = HandleTable::<EntityId, String>::new();
    assert!(table.is_empty());
    let h1 = table.insert("one".to_owned());
    let h2 = table.insert("two".to_owned());
    assert_eq!(table.len(), 2);
    assert_eq!(table.get(h1).map(String::as_str), Some("one"));
    if let Some(v) = table.get_mut(h2) {
        v.push_str("_updated");
    }
    assert_eq!(table.get(h2).map(String::as_str), Some("two_updated"));
    assert_eq!(table.iter().count(), 2);
    assert_eq!(table.remove(h1), Some("one".to_owned()));
    let h3 = table.insert("three".to_owned());
    assert_eq!(h3.slot(), h1.slot());
    assert_ne!(h3.generation(), h1.generation());

    let mut alloc = SlotAllocator::<GridId>::new();
    let g1 = alloc.alloc();
    assert!(alloc.is_live(g1));
    assert!(alloc.free(g1));
    assert!(!alloc.is_live(g1));
}

#[sprite_ui::test]
fn f2_t1_geometry_bounds_and_snapping() {
    let outer = bounds(point(px(10.0), px(20.0)), size(px(100.0), px(80.0)));
    let inner = Bounds::centered_in(size(px(40.0), px(20.0)), outer);
    assert_eq!(inner.origin, point(px(40.0), px(50.0)));
    assert!(inner.is_contained_within(&outer));
    assert!(outer.contains(&point(px(50.0), px(50.0))));

    let other = bounds(point(px(50.0), px(60.0)), size(px(100.0), px(60.0)));
    let isect = outer.intersect(&other);
    assert_eq!(isect.origin, point(px(50.0), px(60.0)));
    assert_eq!(isect.size, size(px(60.0), px(40.0)));

    let unioned = outer.union(&other);
    assert_eq!(unioned.origin, point(px(10.0), px(20.0)));
    assert_eq!(unioned.size, size(px(140.0), px(100.0)));

    assert_eq!(snap_to_device_pixel(px(10.3), 2.0), px(10.5));
    let (l, r) = snapped_span(px(10.05), px(10.10), 2.0);
    assert!(r > l);

    let p = point(px(3.0), px(4.0));
    let p_rt: Point<Pixels> = *bytemuck::from_bytes(bytemuck::bytes_of(&p));
    assert_eq!(p, p_rt);
    let _ = (
        ScaledPixels::ZERO,
        DevicePixels(10),
        rems(1.5).to_pixels(px(16.0)),
        percentage(0.5),
        Edges::all(px(2.0)),
        Corners::all(px(4.0)).corner(Corner::TopLeft),
        Axis::Horizontal.invert(),
        GridLocation {
            row: GridPlacement::Line(1)..GridPlacement::Span(2),
            column: GridPlacement::Auto..GridPlacement::Auto,
        },
        Length::from(DefiniteLength::Absolute(AbsoluteLength::Pixels(px(10.0)))),
        auto(),
        relative(0.5),
    );
}

#[sprite_ui::test]
fn f2_t1_color_and_paint_quad() {
    let hex_c = Rgba::try_from("#336699cc").unwrap();
    let c_rt: Rgba = *bytemuck::from_bytes(bytemuck::bytes_of(&hex_c));
    assert_eq!(hex_c, c_rt);
    assert_eq!(rgb(0x112233), rgba(0x112233ff));

    let h = hsla(0.5, 0.5, 0.5, 1.0);
    let h_rt: Hsla = *bytemuck::from_bytes(bytemuck::bytes_of(&h));
    assert_eq!(h, h_rt);

    let bg: Background = linear_gradient(
        45.0,
        linear_color_stop(red(), 0.0),
        linear_color_stop(blue(), 1.0),
    )
    .color_space(ColorSpace::Srgb);
    assert!(!bg.is_transparent());

    let b = bounds(point(px(0.0), px(0.0)), size(px(20.0), px(10.0)));
    let q = quad(
        b,
        Corners::all(px(2.0)),
        green(),
        Edges::all(px(1.0)),
        white(),
        BorderStyle::Solid,
    );
    assert_eq!(q.bounds, b);
    let filled = fill(b, black());
    assert_eq!(filled.border_widths, Edges::all(Pixels::ZERO));
    let outlined = outline(b, white(), BorderStyle::Dashed);
    assert_eq!(outlined.border_style, BorderStyle::Dashed);
}

#[sprite_ui::test]
fn f2_t1_shared_string_semantics() {
    let s1 = SharedString::new_static("sprite");
    let s2: SharedString = String::from("sprite").into();
    let s3: SharedString = std::sync::Arc::<str>::from("zeta").into();
    assert_eq!(s1, s2);
    assert_eq!(s1.as_str(), "sprite");
    assert!(s1 < s3);

    let mut h1 = DefaultHasher::new();
    let mut h2 = DefaultHasher::new();
    s1.hash(&mut h1);
    s2.hash(&mut h2);
    assert_eq!(h1.finish(), h2.finish());
}

#[sprite_ui::test]
fn f2_t2_zero_gen_invalid_handle_rejection() {
    macro_rules! check_invalid {
        ($ty:ty) => {
            assert!(!<$ty>::INVALID.is_valid());
            assert_eq!(<$ty>::INVALID.as_u64(), 0);
            assert_eq!(<$ty>::INVALID.as_non_zero_u64(), None);
            assert_eq!(<$ty>::try_from_raw(0), None);
            assert_eq!(<$ty>::try_from_raw(0x0000_0000_0000_007f), None);
            assert_eq!(<$ty>::from(0x0000_0000_0000_007f), <$ty>::INVALID);
        };
    }
    check_invalid!(WindowId);
    check_invalid!(EntityId);
    check_invalid!(GridId);
    check_invalid!(TextureId);
    check_invalid!(FontId);
    check_invalid!(FocusId);
}

#[sprite_ui::test]
fn f2_t2_stale_handle_clear_and_wraparound() {
    let mut table = HandleTable::<TextureId, i32>::new();
    let h1 = table.insert(10);
    let h2 = table.insert(20);
    assert_eq!(table.remove(h1), Some(10));
    assert_eq!(table.get(h1), None);
    assert_eq!(table.get_mut(h1), None);
    assert_eq!(table.remove(h1), None);

    let reused = table.insert(30);
    assert_eq!(reused.slot(), h1.slot());
    assert_ne!(reused, h1);
    assert_eq!(table.get(h1), None);
    assert_eq!(table.get(reused), Some(&30));

    table.clear();
    assert!(table.is_empty());
    assert_eq!(table.get(h2), None);
    assert_eq!(table.get(reused), None);

    let max_id = TextureId::from_parts(7, NonZeroU32::new(u32::MAX).unwrap());
    assert!(max_id.is_valid());
    assert_eq!(max_id.generation().unwrap().get(), u32::MAX);
}

#[sprite_ui::test]
fn f2_t2_geometry_empty_disjoint_and_snapping_edges() {
    let empty = bounds(point(px(10.0), px(10.0)), size(px(0.0), px(5.0)));
    assert!(empty.is_empty());
    let neg = bounds(point(px(10.0), px(10.0)), size(px(-4.0), px(5.0)));
    assert!(neg.is_empty());

    let a = bounds(point(px(0.0), px(0.0)), size(px(10.0), px(10.0)));
    let b = bounds(point(px(20.0), px(20.0)), size(px(10.0), px(10.0)));
    assert!(a.intersect(&b).is_empty());

    let radii = Corners::all(px(100.0)).clamp_radii_for_quad_size(size(px(20.0), px(10.0)));
    assert!(radii.top_left <= px(5.0));

    assert_eq!(snap_to_device_pixel(px(10.3), 0.0), px(10.3));
    assert_eq!(snap_to_device_pixel(px(10.3), f32::NAN), px(10.3));
    let (l, r) = snapped_span(px(5.001), px(5.002), 1.25);
    assert!(r >= l);
}

#[sprite_ui::test]
fn f2_t2_color_boundaries_and_invalid_hex() {
    let transparent: Hsla = rgba(0x00000000).into();
    assert!(transparent.is_transparent());
    assert!(!transparent.is_opaque());

    let opaque: Hsla = rgba(0xff0000ff).into();
    assert!(opaque.is_opaque());
    let mut faded_full = opaque;
    faded_full.fade_out(1.0);
    assert!(faded_full.is_transparent());
    let mut faded_zero = opaque;
    faded_zero.fade_out(0.0);
    assert!(faded_zero.is_opaque());

    assert!(Rgba::try_from("").is_err());
    assert!(Rgba::try_from("#12").is_err());
    assert!(Rgba::try_from("#zzzzzz").is_err());
    assert!(Pixels::try_from("not_px").is_err());
}
"""


def _t1_f02_01(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f02_core",
        "f2_t1_handles_layout_and_pod",
        _F2_RUST_SRC,
        extra_deps={"bytemuck": '"1.25"'},
    )


def _t1_f02_02(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f02_core",
        "f2_t1_handle_table_and_slot_allocator",
        _F2_RUST_SRC,
        extra_deps={"bytemuck": '"1.25"'},
    )


def _t1_f02_03(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f02_core",
        "f2_t1_geometry_bounds_and_snapping",
        _F2_RUST_SRC,
        extra_deps={"bytemuck": '"1.25"'},
    )


def _t1_f02_04(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f02_core",
        "f2_t1_color_and_paint_quad",
        _F2_RUST_SRC,
        extra_deps={"bytemuck": '"1.25"'},
    )


def _t1_f02_05(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f02_core",
        "f2_t1_shared_string_semantics",
        _F2_RUST_SRC,
        extra_deps={"bytemuck": '"1.25"'},
    )


def _t2_f02_01(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f02_core",
        "f2_t2_zero_gen_invalid_handle_rejection",
        _F2_RUST_SRC,
        extra_deps={"bytemuck": '"1.25"'},
    )


def _t2_f02_02(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f02_core",
        "f2_t2_stale_handle_clear_and_wraparound",
        _F2_RUST_SRC,
        extra_deps={"bytemuck": '"1.25"'},
    )


def _t2_f02_03(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f02_core",
        "f2_t2_geometry_empty_disjoint_and_snapping_edges",
        _F2_RUST_SRC,
        extra_deps={"bytemuck": '"1.25"'},
    )


def _t2_f02_04(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f02_core",
        "f2_t2_color_boundaries_and_invalid_hex",
        _F2_RUST_SRC,
        extra_deps={"bytemuck": '"1.25"'},
    )


def _t2_f02_05_compile_fail_handle_type_safety(ctx: E2EContext) -> CaseOutcome:
    src = """
use sprite_ui::{EntityId, HandleTable, WindowId};
use std::num::NonZeroU32;
pub fn mismatch() {
    let table: HandleTable<EntityId, u32> = HandleTable::new();
    let wid = WindowId::from_parts(0, NonZeroU32::MIN);
    let _ = table.get(wid);
}
"""
    return _run_compile_fail(
        ctx,
        "cross-handle-type WindowId passed to HandleTable<EntityId, _>",
        src,
        expected_codes=("E0308",),
    )


# ---------------------------------------------------------------------------
# F3: Reactive Core & Async Runtime (min_phase="m1")
# ---------------------------------------------------------------------------

_F3_RUST_SRC = r"""
use sprite_ui::{
    App, AppContext, Application, BackgroundExecutor, BorrowAppContext, Context, Empty, Error,
    EventEmitter, ForegroundExecutor, Global, IntoElement, PlatformDispatcher, ReadGlobal, Render,
    SplitMix64, Subscription, Task, TaskLabel, TestDispatcher, Timer, UpdateGlobal, ViewContext,
    Window,
};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

struct Counter {
    val: i32,
}
impl Render for Counter {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ValueChanged(i32);
impl EventEmitter<ValueChanged> for Counter {}

#[derive(Default, Debug, PartialEq)]
struct AppTheme {
    accent: u32,
}
impl Global for AppTheme {}

#[sprite_ui::test]
fn f3_t1_entity_lifecycle_and_observers() {
    let observed = Rc::new(Cell::new(0_i32));
    let released = Rc::new(Cell::new(false));
    let obs_clone = Rc::clone(&observed);
    let rel_clone = Rc::clone(&released);

    Application::headless().run(move |cx| {
        let entity = cx.new(|_: &mut ViewContext<Counter>| Counter { val: 10 });
        let weak = entity.downgrade();
        assert_eq!(entity.read(cx).val, 10);

        let _sub = cx.observe(&entity, move |e, app| {
            obs_clone.set(e.read(app).val);
        });
        cx.observe_release(&entity, move |_, _| {
            rel_clone.set(true);
        })
        .detach();

        entity.update(cx, |state, cx| {
            state.val = 42;
            cx.notify();
        });
        cx.flush_effects();
        assert_eq!(observed.get(), 42);
        assert!(weak.upgrade().is_some());

        drop(entity);
        cx.flush_effects();
        assert!(weak.upgrade().is_none());
    });
    assert!(released.get());
}

#[sprite_ui::test]
fn f3_t1_event_emitter_and_subscription_raii() {
    let hits = Rc::new(Cell::new(0_i32));
    let hits_a = Rc::clone(&hits);
    let hits_b = Rc::clone(&hits);

    Application::headless().run(move |cx| {
        let e = cx.new(|_| Counter { val: 0 });
        let sub_a = cx.subscribe(&e, move |_, ev: &ValueChanged, _| {
            hits_a.set(hits_a.get() + ev.0);
        });
        let sub_b = cx.subscribe(&e, move |_, ev: &ValueChanged, _| {
            hits_b.set(hits_b.get() + ev.0 * 10);
        });
        let joined = Subscription::join(sub_a, sub_b);

        e.update(cx, |_, cx| cx.emit(ValueChanged(3)));
        cx.flush_effects();
        assert_eq!(hits.get(), 33);

        drop(joined);
        e.update(cx, |_, cx| cx.emit(ValueChanged(5)));
        cx.flush_effects();
        assert_eq!(hits.get(), 33);
    });
}

#[sprite_ui::test]
fn f3_t1_globals_and_observers() {
    let notified = Rc::new(Cell::new(0_usize));
    let n_cb = Rc::clone(&notified);

    Application::headless().run(move |cx| {
        assert!(!cx.has_global::<AppTheme>());
        cx.default_global::<AppTheme>().accent = 1;
        assert_eq!(AppTheme::global(cx).accent, 1);

        let _sub = cx.observe_global::<AppTheme>(move |_| {
            n_cb.set(n_cb.get() + 1);
        });
        cx.flush_effects();

        AppTheme::update_global(cx, |g, _| g.accent = 77);
        cx.flush_effects();
        assert_eq!(AppTheme::global(cx).accent, 77);
        assert_eq!(notified.get(), 1);
        assert_eq!(cx.remove_global::<AppTheme>(), Some(AppTheme { accent: 77 }));
        assert!(!cx.has_global::<AppTheme>());
    });
}

#[sprite_ui::test]
fn f3_t1_open_url_allows_http_and_https() {
    Application::headless().run(|cx| {
        assert!(cx.try_open_url("http://example.com").is_ok());
        assert!(cx.try_open_url("https://sprite.dev/docs?a=1#top").is_ok());
        assert!(cx.try_open_url("HTTPS://EXAMPLE.COM/path").is_ok());
        cx.open_url("https://example.org");
    });
}

#[sprite_ui::test]
fn f3_t1_executors_and_test_dispatcher() {
    let dispatcher = Arc::new(TestDispatcher::new(SplitMix64::new(9)));
    let fg = ForegroundExecutor::new(Arc::clone(&dispatcher) as Arc<dyn PlatformDispatcher>);
    let bg = BackgroundExecutor::new(dispatcher);

    assert_eq!(bg.block(Task::ready(123)), 123);

    let bg_clone = bg.clone();
    let timer_fired = Arc::new(AtomicBool::new(false));
    let tf = Arc::clone(&timer_fired);
    bg.spawn(async move {
        Timer::after(&bg_clone, Duration::from_millis(50)).await;
        tf.store(true, Ordering::SeqCst);
    })
    .detach();

    bg.advance_clock(Duration::from_millis(25));
    assert!(!timer_fired.load(Ordering::SeqCst));
    bg.advance_clock(Duration::from_millis(30));
    bg.run_until_parked();
    assert!(timer_fired.load(Ordering::SeqCst));

    let local = Rc::new(Cell::new(0_u32));
    let local_cb = Rc::clone(&local);
    let out = bg.block_test(fg.spawn(async move {
        local_cb.set(99);
        7_u32
    }));
    assert_eq!(local.get(), 99);
    assert_eq!(out, 7);
}

#[sprite_ui::test]
fn f3_t2_open_url_rejects_disallowed_schemes() {
    Application::headless().run(|cx| {
        for bad in [
            "",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<h1>x</h1>",
            "ftp://example.com/file",
            "mailto:user@example.com",
            "http://",
            "https:///no-host",
            "https://user@",
            "http://:80",
            "https://example.com/\n",
            " https://example.com",
            "https://example.com/\u{00A0}x",
            "https://example.com/\u{3000}x",
        ] {
            let err = cx.try_open_url(bad).unwrap_err();
            assert!(
                matches!(err, Error::DisallowedUrlScheme(_)),
                "unexpected error for {bad:?}: {err:?}"
            );
        }
    });
}

#[sprite_ui::test]
fn f3_t2_task_drop_cancellation_and_zero_timeout() {
    let dispatcher = Arc::new(TestDispatcher::new(SplitMix64::new(11)));
    let fg = ForegroundExecutor::new(Arc::clone(&dispatcher) as Arc<dyn PlatformDispatcher>);
    let bg = BackgroundExecutor::new(dispatcher);

    let ran = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    struct Guard(Arc<AtomicBool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let guard = Guard(Arc::clone(&dropped));
    let ran_cb = Arc::clone(&ran);
    let task = fg.spawn(async move {
        let _g = guard;
        ran_cb.store(true, Ordering::SeqCst);
    });
    drop(task);
    bg.run_until_parked();
    assert!(!ran.load(Ordering::SeqCst));
    assert!(dropped.load(Ordering::SeqCst));

    let pending = bg.timer(Duration::from_secs(5));
    assert!(bg.block_with_timeout(Duration::ZERO, pending).is_err());
}

#[sprite_ui::test]
fn f3_t2_weak_release_and_reentrant_borrow_error() {
    Application::headless().run(|cx| {
        let entity = cx.new(|_| Counter { val: 1 });
        let weak = entity.downgrade();
        let entity_inner = entity.clone();

        let inner_err = entity.update(cx, |_, cx| {
            entity_inner.try_update(cx, |_, _| {})
        });
        assert_eq!(inner_err, Err(Error::EntityAlreadyBorrowed));

        drop(entity_inner);
        drop(entity);
        cx.flush_effects();
        assert_eq!(weak.upgrade(), None);
        assert_eq!(weak.update(cx, |_, _| {}), Err(Error::EntityReleased));
    });
}

#[sprite_ui::test]
fn f3_t2_cross_thread_wakeup_and_deprioritized_label() {
    let dispatcher = Arc::new(TestDispatcher::new(SplitMix64::new(3)));
    let bg = BackgroundExecutor::new(dispatcher);
    let order = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));

    let low = TaskLabel::new();
    bg.deprioritize(low);
    let o1 = Arc::clone(&order);
    bg.spawn_labeled(low, async move {
        if let Ok(mut g) = o1.lock() {
            g.push("low");
        }
    })
    .detach();
    let o2 = Arc::clone(&order);
    bg.spawn(async move {
        if let Ok(mut g) = o2.lock() {
            g.push("normal");
        }
    })
    .detach();
    bg.run_until_parked();
    assert_eq!(&*order.lock().unwrap(), &["normal", "low"]);

    // Repeatedly verify cross-thread wakeup does not miss notifications.
    let count = Arc::new(AtomicUsize::new(0));
    for _ in 0..20 {
        let (tx, rx) = async_channel::bounded::<usize>(1);
        let c = Arc::clone(&count);
        std::thread::spawn(move || {
            let _ = tx.try_send(1);
        });
        bg.allow_parking();
        let got = bg.block_test(async move { rx.recv().await.unwrap() });
        bg.forbid_parking();
        c.fetch_add(got, Ordering::SeqCst);
    }
    assert_eq!(count.load(Ordering::SeqCst), 20);
}
"""


def _t1_f03_01(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f03_core",
        "f3_t1_entity_lifecycle_and_observers",
        _F3_RUST_SRC,
        features=("test-support",),
        extra_deps={"async-channel": '"2.5"'},
    )


def _t1_f03_02(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f03_core",
        "f3_t1_event_emitter_and_subscription_raii",
        _F3_RUST_SRC,
        features=("test-support",),
        extra_deps={"async-channel": '"2.5"'},
    )


def _t1_f03_03(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f03_core",
        "f3_t1_globals_and_observers",
        _F3_RUST_SRC,
        features=("test-support",),
        extra_deps={"async-channel": '"2.5"'},
    )


def _t1_f03_04(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f03_core",
        "f3_t1_open_url_allows_http_and_https",
        _F3_RUST_SRC,
        features=("test-support",),
        extra_deps={"async-channel": '"2.5"'},
    )


def _t1_f03_05(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f03_core",
        "f3_t1_executors_and_test_dispatcher",
        _F3_RUST_SRC,
        features=("test-support",),
        extra_deps={"async-channel": '"2.5"'},
    )


def _t2_f03_01(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f03_core",
        "f3_t2_open_url_rejects_disallowed_schemes",
        _F3_RUST_SRC,
        features=("test-support",),
        extra_deps={"async-channel": '"2.5"'},
    )


def _t2_f03_02(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f03_core",
        "f3_t2_task_drop_cancellation_and_zero_timeout",
        _F3_RUST_SRC,
        features=("test-support",),
        extra_deps={"async-channel": '"2.5"'},
    )


def _t2_f03_03(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f03_core",
        "f3_t2_weak_release_and_reentrant_borrow_error",
        _F3_RUST_SRC,
        features=("test-support",),
        extra_deps={"async-channel": '"2.5"'},
    )


def _t2_f03_04(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f03_core",
        "f3_t2_cross_thread_wakeup_and_deprioritized_label",
        _F3_RUST_SRC,
        features=("test-support",),
        extra_deps={"async-channel": '"2.5"'},
    )


def _t2_f03_05_compile_fail_event_emitter_bound(ctx: E2EContext) -> CaseOutcome:
    src = """
use sprite_ui::Context;
struct NoEvents;
struct DummyEvent;
pub fn bad_emit(cx: &mut Context<NoEvents>) {
    cx.emit(DummyEvent);
}
"""
    return _run_compile_fail(
        ctx,
        "cx.emit without EventEmitter<E>",
        src,
        expected_codes=("E0277",),
    )


# ---------------------------------------------------------------------------
# F4: Focus, Input & IME Core (min_phase="m1")
# ---------------------------------------------------------------------------

_F4_RUST_SRC = r"""
use sprite_ui::{
    App, AppContext, Application, Bounds, Context, DragMoveEvent, ElementInputHandler, Empty,
    EntityInputHandler, FocusHandle, Focusable, IntoElement, KeyTextScope, Keystroke, Modifiers,
    MouseButton, MouseMoveEvent, Pixels, Point, Render, ScrollDelta, UTF16Selection, Window,
    checked_utf16_range, point, px, utf8_offset_to_utf16, utf8_range_to_utf16, utf16_len,
    utf16_offset_to_utf8, utf16_range_to_utf8, utf16_range_to_utf8_clamped,
};
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

struct FocusView {
    focus: FocusHandle,
    buffer: String,
    marked: Option<Range<usize>>,
}

impl Render for FocusView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl Focusable for FocusView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EntityInputHandler for FocusView {
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = utf16_len(&self.buffer);
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked.clone()
    }

    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let utf8 = utf16_range_to_utf8(&self.buffer, range_utf16.clone())?;
        *adjusted_range = Some(range_utf16);
        Some(self.buffer[utf8].to_owned())
    }

    fn replace_text_in_range(
        &mut self,
        replacement_range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let range = replacement_range
            .or_else(|| self.marked.take())
            .unwrap_or_else(|| {
                let end = utf16_len(&self.buffer);
                end..end
            });
        if let Some(utf8) = utf16_range_to_utf8(&self.buffer, range) {
            self.buffer.replace_range(utf8, text);
        }
        self.marked = None;
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| {
                let end = utf16_len(&self.buffer);
                end..end
            });
        let utf8 = utf16_range_to_utf8(&self.buffer, range.clone()).unwrap();
        let start_u16 = range.start;
        self.buffer.replace_range(utf8, new_text);
        self.marked = Some(start_u16..(start_u16 + utf16_len(new_text)));
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked = None;
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(0)
    }
}

#[sprite_ui::test]
fn f4_t1_focus_transitions_and_events() {
    let events = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let ev_clone = Rc::clone(&events);

    Application::headless().run(move |cx| {
        let handle = cx
            .open_window(Default::default(), |_, cx| {
                cx.new(|cx| FocusView {
                    focus: cx.focus_handle(),
                    buffer: String::new(),
                    marked: None,
                })
            })
            .unwrap();

        let fh = handle.read_with(cx, |v, _| v.focus.clone()).unwrap();
        handle
            .update(cx, |_, window, cx| {
                let e1 = Rc::clone(&ev_clone);
                cx.on_focus(&fh, window, move |_, _, _| {
                    e1.borrow_mut().push("focus");
                })
                .detach();
                let e2 = Rc::clone(&ev_clone);
                cx.on_blur(&fh, window, move |_, _, _| {
                    e2.borrow_mut().push("blur");
                })
                .detach();
                let e3 = Rc::clone(&ev_clone);
                cx.on_focus_out(&fh, window, move |_, _, _, _| {
                    e3.borrow_mut().push("focus_out");
                })
                .detach();
            })
            .unwrap();
        handle
            .into_any()
            .update(cx, |_, window, cx| {
                window.focus_with_events(&fh, cx);
                assert!(fh.is_focused(window));
                window.blur_with_events(cx);
                assert!(!fh.is_focused(window));
            })
            .unwrap();
    });

    assert_eq!(&*events.borrow(), &["focus", "blur", "focus_out"]);
}

#[sprite_ui::test]
fn f4_t1_keystroke_parse_and_modifiers_algebra() {
    let ks = Keystroke::parse("ctrl-shift-=").unwrap();
    assert_eq!(ks.key, "=");
    assert!(ks.modifiers.control);
    assert!(ks.modifiers.shift);

    let cmd_p = Keystroke::parse("cmd-p").unwrap();
    assert!(cmd_p.modifiers.platform);
    assert_eq!(cmd_p.key, "p");

    let upper = Keystroke::parse("A").unwrap();
    assert_eq!(upper.key, "a");
    assert!(upper.modifiers.shift);

    let m1 = Modifiers::control() | Modifiers::shift();
    assert_eq!(m1.number_of_modifiers(), 2);
    assert!(Modifiers::control().is_subset_of(&m1));
    assert!((m1 & Modifiers::control()) == Modifiers::control());
    assert!((m1 ^ Modifiers::shift()) == Modifiers::control());
}

#[sprite_ui::test]
fn f4_t1_key_text_scope_fallback_vs_ime() {
    let mut scope = KeyTextScope::default();
    scope.enter();
    scope.arm(Some("a".to_owned()));
    assert!(scope.is_fallback("a", false));
    assert!(!scope.is_fallback("a", true));
    scope.exit();
    assert!(!scope.is_fallback("a", false));
}

#[sprite_ui::test]
fn f4_t1_ime_element_and_platform_input_handler() {
    let final_text = Rc::new(RefCell::new(String::new()));
    let final_ref = Rc::clone(&final_text);

    Application::headless().run(move |cx| {
        let win = cx
            .open_window(Default::default(), |_, cx| {
                cx.new(|cx| FocusView {
                    focus: cx.focus_handle(),
                    buffer: "hi".to_owned(),
                    marked: None,
                })
            })
            .unwrap();

        let view_entity = win.read_with(cx, |_, _| ()).map(|_| ()).unwrap();
        let _ = view_entity;

        let handler_holder: Rc<RefCell<Option<ElementInputHandler<FocusView>>>> =
            Rc::new(RefCell::new(None));
        let hh = Rc::clone(&handler_holder);

        let view = cx.new(|cx| FocusView {
            focus: cx.focus_handle(),
            buffer: "a😀".to_owned(),
            marked: None,
        });
        *hh.borrow_mut() = Some(ElementInputHandler::new(Bounds::default(), view.clone()));

        win.update(cx, |_, window, cx| {
            let mut h = handler_holder.borrow_mut().take().unwrap();
            use sprite_ui::InputHandler;
            h.replace_and_mark_text_in_range(None, "日", None, window, cx);
            assert_eq!(h.marked_text_range(window, cx), Some(3..4));
            let mut adj = None;
            assert_eq!(h.text_for_range(1..4, &mut adj, window, cx).as_deref(), Some("😀日"));
            h.replace_text_in_range_from_key(None, "本", window, cx);
            assert_eq!(h.marked_text_range(window, cx), None);
            h.unmark_text(window, cx);
        })
        .unwrap();

        *final_ref.borrow_mut() = view.read(cx).buffer.clone();
    });

    assert_eq!(&*final_text.borrow(), "a😀本");
}

#[sprite_ui::test]
fn f4_t1_utf16_utf8_surrogate_helpers() {
    let text = "a😀é中";
    assert_eq!(utf16_len(text), 5);
    assert_eq!(utf16_offset_to_utf8(text, 0), Some(0));
    assert_eq!(utf16_offset_to_utf8(text, 1), Some(1));
    assert_eq!(utf16_offset_to_utf8(text, 3), Some(5));
    assert_eq!(utf16_offset_to_utf8(text, 4), Some(7));
    assert_eq!(utf16_offset_to_utf8(text, 5), Some(10));

    assert_eq!(utf16_range_to_utf8(text, 1..4), Some(1..7));
    assert_eq!(utf8_offset_to_utf16(text, 5), Some(3));
    assert_eq!(utf8_range_to_utf16(text, 1..7), Some(1..4));
    assert_eq!(checked_utf16_range(2, 3), Some(2..5));
}

#[sprite_ui::test]
fn f4_t2_surrogate_splitting_and_overflow_safety() {
    let text = "a😀é";
    assert_eq!(utf16_offset_to_utf8(text, 2), None);
    assert_eq!(utf16_offset_to_utf8(text, 5), None);
    assert_eq!(utf16_range_to_utf8(text, 1..2), None);
    assert_eq!(utf16_range_to_utf8(text, 2..3), None);
    assert_eq!(utf16_range_to_utf8(text, Range { start: 3, end: 1 }), None);
    assert_eq!(utf8_offset_to_utf16(text, 2), None);
    assert_eq!(checked_utf16_range(usize::MAX, 1), None);

    let clamped = utf16_range_to_utf8_clamped(text, 2..2);
    assert!(text.is_char_boundary(clamped.start));
    assert!(text.is_char_boundary(clamped.end));
    assert_eq!(clamped, 1..5);
    assert_eq!(utf16_range_to_utf8_clamped(text, 1..999), 1..7);
}

#[sprite_ui::test]
fn f4_t2_keystroke_malformed_and_shifted_punctuation() {
    for bad in ["", "ctrl-", "a-", "--", "---", "->a", "a->b-c", "ctrl-a-b"] {
        assert!(Keystroke::parse(bad).is_err(), "expected error for {bad:?}");
    }
    let underscore = Keystroke::parse("ctrl-shift-_").unwrap();
    assert_eq!(underscore.key, "_");
    assert!(underscore.modifiers.control);
    assert!(!underscore.modifiers.shift);

    let dash = Keystroke::parse("-").unwrap();
    assert_eq!(dash.key, "-");
    let ctrl_dash = Keystroke::parse("ctrl--").unwrap();
    assert_eq!(ctrl_dash.key, "-");
    assert!(ctrl_dash.modifiers.control);
}

#[sprite_ui::test]
fn f4_t2_focus_aba_reclamation_and_window_deactivation() {
    let deactivated_blur = Rc::new(Cell::new(0_usize));
    let db_clone = Rc::clone(&deactivated_blur);

    Application::headless().run(move |cx| {
        let fh1 = cx.focus_handle();
        let weak1 = fh1.downgrade();
        let old_id = fh1.focus_id();
        assert!(weak1.upgrade().is_some());
        drop(fh1);
        assert_eq!(weak1.upgrade(), None);
        cx.flush_effects();

        let fh2 = cx.focus_handle();
        assert_eq!(fh2.focus_id().slot(), old_id.slot());
        assert_ne!(fh2.focus_id(), old_id);
        assert_eq!(weak1.upgrade(), None);

        let win = cx
            .open_window(Default::default(), |_, cx| {
                cx.new(|cx| FocusView {
                    focus: cx.focus_handle(),
                    buffer: String::new(),
                    marked: None,
                })
            })
            .unwrap();
        let focus = win.read_with(cx, |v, _| v.focus.clone()).unwrap();
        let focus_exp = focus.clone();
        win.update(cx, |_, window, cx| {
            cx.on_focus_out(&focus, window, move |_, out, _, _| {
                assert_eq!(out.blurred, focus_exp);
                db_clone.set(db_clone.get() + 1);
            })
            .detach();
            window.focus_with_events(&focus, cx);
            assert!(focus.is_focused(window));
        })
        .unwrap();
        win.into_any()
            .update(cx, |_, window, cx| {
                window.set_window_active(false, cx);
                assert!(!focus.is_focused(window));
            })
            .unwrap();
    });
    assert_eq!(deactivated_blur.get(), 1);
}

#[sprite_ui::test]
fn f4_t2_scroll_delta_and_drag_boundaries() {
    let same = ScrollDelta::Pixels(point(px(2.0), px(3.0)))
        .coalesce(ScrollDelta::Pixels(point(px(4.0), px(5.0))));
    assert_eq!(same, ScrollDelta::Pixels(point(px(6.0), px(8.0))));

    let opp = ScrollDelta::Pixels(point(px(5.0), px(3.0)))
        .coalesce(ScrollDelta::Pixels(point(px(-2.0), px(1.0))));
    assert_eq!(opp, ScrollDelta::Pixels(point(px(-2.0), px(4.0))));

    let drag_left = MouseMoveEvent {
        pressed_button: Some(MouseButton::Left),
        ..Default::default()
    };
    assert!(drag_left.dragging());
    let drag_right = MouseMoveEvent {
        pressed_button: Some(MouseButton::Right),
        ..Default::default()
    };
    assert!(!drag_right.dragging());

    let drag_ev = DragMoveEvent::<String>::new(
        drag_left,
        Bounds::default(),
        Arc::new(42_u32),
    );
    Application::headless().run(move |cx| {
        assert!(drag_ev.try_drag(cx).is_none());
    });
}

#[sprite_ui::test]
fn f4_t2_nested_key_text_scope_invalidation_and_rearm() {
    let mut scope = KeyTextScope::default();
    scope.enter();
    scope.arm(Some("a".to_owned()));
    scope.enter();
    scope.arm(Some("b".to_owned()));
    assert!(!scope.is_fallback("日本", false));
    scope.exit();
    // Outer scope was invalidated by inner IME commit.
    assert!(!scope.is_fallback("a", false));
    // Rearm inside an invalidated scope must remain blocked until exit.
    scope.arm(Some("a".to_owned()));
    assert!(!scope.is_fallback("a", false));
    scope.exit();
}
"""


def _t1_f04_01(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(ctx, "f04_core", "f4_t1_focus_transitions_and_events", _F4_RUST_SRC)


def _t1_f04_02(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(ctx, "f04_core", "f4_t1_keystroke_parse_and_modifiers_algebra", _F4_RUST_SRC)


def _t1_f04_03(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(ctx, "f04_core", "f4_t1_key_text_scope_fallback_vs_ime", _F4_RUST_SRC)


def _t1_f04_04(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(ctx, "f04_core", "f4_t1_ime_element_and_platform_input_handler", _F4_RUST_SRC)


def _t1_f04_05(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(ctx, "f04_core", "f4_t1_utf16_utf8_surrogate_helpers", _F4_RUST_SRC)


def _t2_f04_01(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(ctx, "f04_core", "f4_t2_surrogate_splitting_and_overflow_safety", _F4_RUST_SRC)


def _t2_f04_02(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(ctx, "f04_core", "f4_t2_keystroke_malformed_and_shifted_punctuation", _F4_RUST_SRC)


def _t2_f04_03(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(ctx, "f04_core", "f4_t2_focus_aba_reclamation_and_window_deactivation", _F4_RUST_SRC)


def _t2_f04_04(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(ctx, "f04_core", "f4_t2_scroll_delta_and_drag_boundaries", _F4_RUST_SRC)


def _t2_f04_05(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(ctx, "f04_core", "f4_t2_nested_key_text_scope_invalidation_and_rearm", _F4_RUST_SRC)


# ---------------------------------------------------------------------------
# F5: Layout, Styling & Elements (min_phase="m1")
# ---------------------------------------------------------------------------

_F5_MODULES = ("layout", "style", "element", "view", "widgets")

_F5_RUST_SRC = r"""
use sprite_ui::{
    App, AppContext, Context, DrawnKind, Hsla, IntoElement, ParentElement, PathBuilder, Pixels,
    Refineable, Render, StyleRefinement, Styled, TestApp, VirtualListScrollHandle, Window, canvas,
    div, ink_test_glyphs, point, px, rgb, size, virtual_list,
};
use std::cell::Cell;
use std::rc::Rc;

struct FlexRowView;
impl Render for FlexRowView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .w(px(200.0))
            .h(px(100.0))
            .child(div().w(px(60.0)).h(px(40.0)).bg(rgb(0xff0000)))
            .child(div().flex_1().h(px(40.0)).bg(rgb(0x00ff00)))
    }
}

struct StyledBoxView;
impl Render for StyledBoxView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .p_4()
            .border_1()
            .rounded_md()
            .bg(rgb(0x112233))
            .border_color(rgb(0x445566))
            .w(px(120.0))
            .h(px(60.0))
    }
}

struct TextView;
impl Render for TextView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().w(px(200.0)).h(px(60.0)).child("Hello Sprite UI")
    }
}

struct CanvasPathView;
impl Render for CanvasPathView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        canvas(
            |_bounds, _window, _cx| {},
            |bounds, _, window, _cx| {
                let mut builder = PathBuilder::fill();
                builder.move_to(bounds.origin);
                builder.line_to(bounds.top_right());
                builder.line_to(bounds.bottom_right());
                builder.close();
                if let Ok(path) = builder.build() {
                    window.paint_path(path, Hsla::from(rgb(0xabcdef)));
                }
            },
        )
        .w(px(100.0))
        .h(px(100.0))
    }
}

struct VListView {
    handle: VirtualListScrollHandle,
    rendered_range: Rc<Cell<(usize, usize)>>,
    count: usize,
}

impl Render for VListView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let rr = Rc::clone(&self.rendered_range);
        virtual_list(
            "vlist",
            self.count,
            move |range, _window, _cx| {
                rr.set((range.start, range.end));
                range
                    .map(|idx| div().h(px(20.0)).child(format!("row {idx}")))
                    .collect::<Vec<_>>()
            },
        )
        .track_scroll(self.handle.clone())
        .w(px(300.0))
        .h(px(100.0))
    }
}

struct CachedView {
    renders: Rc<Cell<usize>>,
    nonce: usize,
}
impl Render for CachedView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        div().w(px(80.0)).h(px(40.0)).bg(rgb(0x223344))
    }
}

#[sprite_ui::test]
fn f5_t1_flex_layout_non_overlapping() {
    let mut app = TestApp::new();
    let win = app.open_window(size(px(400.0), px(300.0)), |_, cx| cx.new(|_| FlexRowView));
    win.simulate_scale_factor(1.0);
    win.draw();
    let quads: Vec<_> = win
        .drawn_primitives()
        .into_iter()
        .filter(|p| p.kind == DrawnKind::Quad)
        .collect();
    let left = quads
        .iter()
        .find(|q| {
            (q.bounds.size.width.0 - 60.0).abs() < 0.5
                && (q.bounds.size.height.0 - 40.0).abs() < 0.5
        })
        .expect("expected 60x40 left flex child quad");
    let right = quads
        .iter()
        .find(|q| {
            (q.bounds.size.width.0 - 140.0).abs() < 0.5
                && (q.bounds.size.height.0 - 40.0).abs() < 0.5
        })
        .expect("expected 140x40 flex_1 right child quad");
    assert!(
        left.bounds.origin.x.0 + left.bounds.size.width.0 <= right.bounds.origin.x.0 + 0.5,
        "flex row children overlapped: left={:?}, right={:?}",
        left.bounds,
        right.bounds
    );
    assert!(
        (right.bounds.origin.x.0 - (left.bounds.origin.x.0 + 60.0)).abs() < 0.5,
        "expected right child immediately after 60px left child: left={:?}, right={:?}",
        left.bounds,
        right.bounds
    );
}

#[sprite_ui::test]
fn f5_t1_styled_spacing_border_radius_bg() {
    let mut app = TestApp::new();
    let win = app.open_window(size(px(400.0), px(300.0)), |_, cx| cx.new(|_| StyledBoxView));
    win.simulate_scale_factor(1.0);
    win.draw();
    let styled_quad = win
        .drawn_primitives()
        .into_iter()
        .find(|p| {
            p.kind == DrawnKind::Quad
                && (p.bounds.size.width.0 - 120.0).abs() < 0.5
                && (p.bounds.size.height.0 - 60.0).abs() < 0.5
                && p.background.is_some()
        });
    assert!(styled_quad.is_some(), "expected 120x60 styled box quad with background");
}

#[sprite_ui::test]
fn f5_t1_text_element_paints_in_bounds() {
    ink_test_glyphs(true);
    let mut app = TestApp::new();
    let win = app.open_window(size(px(400.0), px(300.0)), |_, cx| cx.new(|_| TextView));
    win.simulate_scale_factor(1.0);
    win.draw();
    let glyphs: Vec<_> = win
        .drawn_primitives()
        .into_iter()
        .filter(|p| {
            matches!(
                p.kind,
                DrawnKind::MonochromeSprite | DrawnKind::PolychromeSprite
            )
        })
        .collect();
    ink_test_glyphs(false);
    assert!(!glyphs.is_empty(), "expected glyph primitives for text element");
    for g in &glyphs {
        assert!(
            g.bounds.size.width.0 > 0.0 && g.bounds.size.height.0 > 0.0,
            "glyph primitive must have non-zero size: {:?}",
            g.bounds
        );
        assert!(
            g.bounds.origin.x.0 >= -0.5
                && g.bounds.origin.y.0 >= -0.5
                && g.bounds.origin.x.0 + g.bounds.size.width.0 <= 200.5
                && g.bounds.origin.y.0 + g.bounds.size.height.0 <= 60.5,
            "glyph primitive {:?} escaped (200, 60) container bounds",
            g.bounds
        );
    }
}

#[sprite_ui::test]
fn f5_t1_canvas_and_path_builder() {
    let mut app = TestApp::new();
    let win = app.open_window(size(px(400.0), px(300.0)), |_, cx| cx.new(|_| CanvasPathView));
    win.simulate_scale_factor(1.0);
    win.draw();
    let path_prim = win
        .drawn_primitives()
        .into_iter()
        .find(|p| p.kind == DrawnKind::Path)
        .expect("expected Path primitive from CanvasPathView");
    assert!(
        path_prim.bounds.size.width.0 > 0.0
            && path_prim.bounds.size.height.0 > 0.0
            && path_prim.bounds.size.width.0 <= 100.5
            && path_prim.bounds.size.height.0 <= 100.5,
        "unexpected path bounds: {:?}",
        path_prim.bounds
    );
}

#[sprite_ui::test]
fn f5_t1_virtual_list_renders_visible_slice_only() {
    let mut app = TestApp::new();
    let rr = Rc::new(Cell::new((0, 0)));
    let rr_view = Rc::clone(&rr);
    let handle = VirtualListScrollHandle::new();
    let handle_view = handle.clone();
    let win = app.open_window(size(px(400.0), px(100.0)), |_, cx| {
        cx.new(|_| VListView {
            handle: handle_view,
            rendered_range: rr_view,
            count: 10_000,
        })
    });
    win.draw();
    let (start, end) = rr.get();
    assert_eq!(start, 0);
    assert!(end > 0 && end < 50);

    handle.set_offset(point(px(0.0), px(-2000.0)));
    win.draw();
    let (start2, end2) = rr.get();
    assert!(start2 >= 90 && end2 <= 120);
}

#[sprite_ui::test]
fn f5_t2_view_cache_hit_and_invalidation() {
    let mut app = TestApp::new();
    let renders = Rc::new(Cell::new(0_usize));
    let r_view = Rc::clone(&renders);
    let win = app.open_window(size(px(300.0), px(200.0)), |_, cx| {
        cx.new(|_| CachedView {
            renders: r_view,
            nonce: 0,
        })
    });
    win.draw();
    assert_eq!(renders.get(), 1);
    win.draw();
    assert_eq!(renders.get(), 1);

    win.update_root(|v: &mut CachedView, _, cx| {
        v.nonce += 1;
        cx.notify();
    });
    win.draw();
    assert_eq!(renders.get(), 2);

    win.simulate_scale_factor(1.0);
    win.draw();
    assert_eq!(renders.get(), 3);
}

#[sprite_ui::test]
fn f5_t2_overflow_hidden_clipping_and_zero_size() {
    struct ClipView;
    impl Render for ClipView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .overflow_hidden()
                .w(px(50.0))
                .h(px(50.0))
                .child(div().w(px(200.0)).h(px(200.0)).bg(rgb(0xff00ff)))
                .child(div().w(px(0.0)).h(px(0.0)))
        }
    }
    let mut app = TestApp::new();
    let win = app.open_window(size(px(200.0), px(200.0)), |_, cx| cx.new(|_| ClipView));
    win.simulate_scale_factor(1.0);
    win.draw();
    let prims = win.drawn_primitives();
    assert!(
        prims
            .iter()
            .any(|p| p.kind == DrawnKind::Quad && (p.bounds.size.width.0 - 200.0).abs() < 0.5),
        "expected oversized 200px child quad to be clipped by overflow_hidden"
    );
    for prim in &prims {
        assert!(prim.clip.size.width.0 <= 50.0 + 0.5);
        assert!(prim.clip.size.height.0 <= 50.0 + 0.5);
    }
}

#[sprite_ui::test]
fn f5_t2_virtual_list_zero_one_and_clamped_scroll() {
    let mut app = TestApp::new();
    let rr = Rc::new(Cell::new((0, 0)));
    let handle = VirtualListScrollHandle::new();
    handle.set_offset(point(px(0.0), px(-999_999.0)));
    let win = app.open_window(size(px(300.0), px(100.0)), |_, cx| {
        cx.new(|_| VListView {
            handle: handle.clone(),
            rendered_range: Rc::clone(&rr),
            count: 0,
        })
    });
    win.draw();
    assert_eq!(rr.get(), (0, 0));

    handle.set_offset(point(px(0.0), px(50.0)));
    win.update_root(|v: &mut VListView, _, cx| {
        v.count = 1;
        cx.notify();
    });
    win.draw();
    assert_eq!(rr.get(), (0, 1));
}

#[sprite_ui::test]
fn f5_t2_style_refinement_merge_and_div_style() {
    let mut bare = div();
    let mut d = div().w(px(10.0)).h(px(20.0)).bg(rgb(0x112233));
    assert_ne!(d.style(), bare.style());
    assert_eq!(d.style().background, Some(rgb(0x112233).into()));

    let mut overlay = StyleRefinement::default();
    overlay.background = Some(rgb(0x445566).into());
    d.style().refine(&overlay);
    assert_eq!(d.style().background, Some(rgb(0x445566).into()));

    *bare.style() = d.style().clone();
    assert_eq!(bare.style(), d.style());
}

#[sprite_ui::test]
fn f5_t2_path_builder_empty_and_degenerate() {
    let empty = PathBuilder::fill();
    assert!(
        empty.build().unwrap().is_empty(),
        "empty PathBuilder::fill() must build an empty Path"
    );

    let mut invalid = PathBuilder::fill();
    invalid.move_to(point(px(f32::NAN), px(0.0)));
    invalid.line_to(point(px(10.0), px(10.0)));
    assert!(
        invalid.build().is_err(),
        "NaN coordinates in PathBuilder::fill() must fail"
    );

    let mut zero_len = PathBuilder::fill();
    zero_len.move_to(point(px(10.0), px(10.0)));
    zero_len.line_to(point(px(10.0), px(10.0)));
    zero_len.close();
    let zero_res = zero_len.build();

    let mut collinear = PathBuilder::fill();
    collinear.move_to(point(px(0.0), px(0.0)));
    collinear.line_to(point(px(10.0), px(0.0)));
    collinear.line_to(point(px(20.0), px(0.0)));
    collinear.close();
    let col_res = collinear.build();

    struct DegenerateView {
        paths: Rc<
            std::cell::RefCell<(
                Option<sprite_ui::Path<Pixels>>,
                Option<sprite_ui::Path<Pixels>>,
            )>,
        >,
    }
    impl Render for DegenerateView {
        fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let paths = Rc::clone(&self.paths);
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    let mut guard = paths.borrow_mut();
                    if let Some(p) = guard.0.take() {
                        window.paint_path(p, Hsla::from(rgb(0x112233)));
                    }
                    if let Some(p) = guard.1.take() {
                        window.paint_path(p, Hsla::from(rgb(0x445566)));
                    }
                },
            )
            .w(px(40.0))
            .h(px(40.0))
        }
    }

    let mut app = TestApp::new();
    let paths = Rc::new(std::cell::RefCell::new((zero_res.ok(), col_res.ok())));
    let win = app.open_window(size(px(100.0), px(100.0)), |_, cx| {
        cx.new(|_| DegenerateView {
            paths: Rc::clone(&paths),
        })
    });
    win.draw();
}
"""


def _f5_case(ctx: E2EContext, test_name: str) -> CaseOutcome:
    missing = _check_required_modules(ctx, _F5_MODULES, "layout/style/elements")
    if missing is not None:
        return missing
    testing_missing = _check_required_modules(ctx, ("testing",), "testing")
    if testing_missing is not None:
        return testing_missing
    return _run_batch_test(
        ctx,
        "f05_layout",
        test_name,
        _F5_RUST_SRC,
        features=("test-support",),
    )


# ---------------------------------------------------------------------------
# F6: Retained Primitives (min_phase="m1")
# ---------------------------------------------------------------------------

_F6_GPU_CORE_SRC = r"""
use sprite_ui::{
    DEFAULT_VRAM_BUDGET_BYTES, GridCellInstance, GridDecorationInstance, MAX_TEXTURE_DIMENSION,
    RetirementRing, VramBudget, VramBudgetError,
};

#[sprite_ui::test]
fn f6_t1_grid_instance_layouts_and_bytemuck() {
    assert_eq!(std::mem::size_of::<GridCellInstance>(), 32);
    assert_eq!(std::mem::size_of::<GridDecorationInstance>(), 24);
    assert_eq!(MAX_TEXTURE_DIMENSION, 16_384);
    assert_eq!(DEFAULT_VRAM_BUDGET_BYTES, 512 * 1024 * 1024);

    let cell = GridCellInstance {
        col: 12,
        row_slot: 3,
        glyph_rect: [4, 8, 10, 16],
        glyph_offset: [1, -2],
        fg_rgba: [255, 200, 100, 255],
        bg_rgba: [10, 20, 30, 255],
        flags: 0x15,
        reserved: 0,
    };
    let rt_cell: GridCellInstance = *bytemuck::from_bytes(bytemuck::bytes_of(&cell));
    assert_eq!(rt_cell, cell);

    let deco = GridDecorationInstance {
        bounds: [1.0, 2.0, 10.0, 2.0],
        color_rgba: [255, 0, 0, 255],
        kind: 2,
    };
    let rt_deco: GridDecorationInstance = *bytemuck::from_bytes(bytemuck::bytes_of(&deco));
    assert_eq!(rt_deco, deco);
}

#[sprite_ui::test]
fn f6_t1_vram_budget_and_retirement_ring() {
    let budget = VramBudget::new(4096);
    assert_eq!(budget.try_reserve(1024), Ok(1024));
    assert_eq!(budget.used_bytes(), 1024);
    budget.release(1024);
    assert_eq!(budget.used_bytes(), 0);

    let mut ring = RetirementRing::<&'static str>::new();
    ring.retire(5, "tex_a");
    ring.retire(7, "tex_b");
    ring.retire(6, "tex_c");
    let mut reclaimed = Vec::new();
    assert_eq!(ring.reclaim(4, |x| reclaimed.push(x)), 0);
    assert_eq!(ring.reclaim(6, |x| reclaimed.push(x)), 2);
    assert_eq!(reclaimed, vec!["tex_a", "tex_c"]);
    assert_eq!(ring.drain_all(|x| reclaimed.push(x)), 1);
    assert_eq!(reclaimed, vec!["tex_a", "tex_c", "tex_b"]);
    assert!(ring.is_empty());
}

#[sprite_ui::test]
fn f6_t2_vram_budget_overflow_and_ceiling_refusal() {
    let budget = VramBudget::new(1024);
    assert_eq!(budget.try_reserve(600), Ok(600));
    assert_eq!(
        budget.try_reserve(500),
        Err(VramBudgetError {
            requested: 500,
            used: 600,
            limit: 1024,
        })
    );
    assert!(budget.try_reserve(usize::MAX).is_err());
    assert_eq!(budget.used_bytes(), 600);
    budget.release(10_000);
    assert_eq!(budget.used_bytes(), 0);
}
"""

_F6_RETAINED_SRC = r"""
use sprite_ui::{
    Bounds, CachedCellGlyph, CellGlyphCache, FontId, GlyphCacheKey, GlyphId, GridCellInstance,
    GridDecorationInstance, MutableTexture, OverflowGlyph, Pixels, RetainedGrid, RetirementRing,
    SlotAllocator, TextureLayer, TexturePlacement, VramBudget, bounds, point, px, size,
};

#[sprite_ui::test]
fn f6_t1_retained_grid_row_indirection_and_dirty_bitset() {
    let mut grid = RetainedGrid::new(24, 80);
    for r in 0..24_usize {
        let mut cell = GridCellInstance::default();
        cell.flags = (r as u32) + 1;
        grid.set_row(r, 1000 + r as u64, &[cell; 80]);
    }
    assert!(grid.is_row_dirty(0));
    assert!(grid.is_row_dirty(1));
    assert_eq!(grid.dirty_row_count(), 24);
    grid.clear_dirty();
    assert!(!grid.is_row_dirty(0));
    assert!(!grid.is_row_dirty(1));
    assert_eq!(grid.dirty_row_count(), 0);

    // O(rows) 1-line scroll_up: 23 preserved slots rotate without re-upload; only 1 recycled row is dirty.
    let initial_slots = grid.row_slots().to_vec();
    assert_eq!(initial_slots, (0..24_u32).collect::<Vec<_>>());
    grid.scroll_up(1);
    assert_eq!(&grid.row_slots()[..23], &initial_slots[1..24]);
    assert_eq!(grid.row_slots()[23], initial_slots[0]);
    assert_eq!(grid.dirty_row_indices(), vec![23]);
    assert_eq!(grid.dirty_row_count(), 1);
    assert!(!grid.is_row_dirty(0));
    assert!(grid.is_row_dirty(23));
    assert_eq!(grid.row_cells(0)[0].flags, 2);

    let mut new_bottom = GridCellInstance::default();
    new_bottom.flags = 25;
    grid.set_row(23, 1024, &[new_bottom; 80]);
    grid.clear_dirty();

    // O(rows) sync_row_tokens: scrolling 1 token preserves 23 slots and marks only row 23 dirty.
    let next_tokens: Vec<u64> = (1002..=1025).collect();
    let slots_before_sync = grid.row_slots().to_vec();
    let dirty_by_sync = grid.sync_row_tokens(&next_tokens);
    assert_eq!(dirty_by_sync, vec![23]);
    assert_eq!(&grid.row_slots()[..23], &slots_before_sync[1..24]);
    assert_eq!(grid.row_slots()[23], slots_before_sync[0]);
    assert_eq!(grid.dirty_row_indices(), vec![23]);
    assert_eq!(grid.dirty_row_count(), 1);
    assert_eq!(grid.row_cells(0)[0].flags, 3);
}

#[sprite_ui::test]
fn f6_t1_mutable_texture_and_placements() {
    let budget = VramBudget::new(16 * 1024 * 1024);
    let pixels = vec![255_u8; 4 * 4 * 4];
    let mut tex = MutableTexture::create_rgba(&budget, 4, 4, &pixels).unwrap();
    assert_eq!(budget.used_bytes(), 64);
    let patch = vec![128_u8; 2 * 2 * 4];
    tex.update_region(1, 1, 2, 2, &patch).unwrap();
    let _p1 = TexturePlacement {
        texture: tex.handle(),
        layer: TextureLayer::BelowBackground,
        source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
        dest_bounds: bounds(point(px(0.0), px(0.0)), size(px(40.0), px(40.0))),
        clip: None,
    };
    let _p2 = TextureLayer::BelowText;
    let _p3 = TextureLayer::AboveText;
}

#[sprite_ui::test]
fn f6_t1_retained_grid_overflow_and_decorations() {
    let mut grid = RetainedGrid::new(4, 10);
    grid.set_row(0, 10, &[GridCellInstance::default(); 10]);
    grid.set_row(1, 20, &[GridCellInstance::default(); 10]);
    grid.clear_dirty();

    grid.push_overflow_glyph(
        0,
        OverflowGlyph {
            row_slot: 0,
            col: 2,
            glyph_rect: [4, 6, 8, 10],
            glyph_offset: [1, -1],
            fg_rgba: [255, 255, 255, 255],
            flags: 1,
            reserved: 0,
        },
    );
    grid.push_overflow_glyph(
        1,
        OverflowGlyph {
            row_slot: 0,
            col: 3,
            glyph_rect: [12, 6, 8, 10],
            glyph_offset: [0, 0],
            fg_rgba: [200, 210, 220, 255],
            flags: 2,
            reserved: 0,
        },
    );
    grid.push_overflow_glyph(
        1,
        OverflowGlyph {
            row_slot: 0,
            col: 4,
            glyph_rect: [20, 6, 8, 10],
            glyph_offset: [0, 1],
            fg_rgba: [200, 210, 220, 255],
            flags: 3,
            reserved: 0,
        },
    );

    assert_eq!(grid.overflow_for_row(0).len(), 1);
    assert_eq!(grid.overflow_for_row(0)[0].row_slot, grid.row_slots()[0] as u16);
    assert_eq!(grid.overflow_for_row(0)[0].col, 2);
    assert_eq!(grid.overflow_for_row(1).len(), 2);
    assert_eq!(grid.overflow_glyphs().len(), 3);
    assert!(grid.overflow_for_row(99).is_empty());

    // Scrolling up preserves row 1's overflow cluster on row 0 and clears the recycled row 3.
    grid.scroll_up(1);
    assert_eq!(grid.overflow_for_row(0).len(), 2);
    assert_eq!(grid.overflow_for_row(0)[0].row_slot, grid.row_slots()[0] as u16);
    assert_eq!(grid.overflow_for_row(0)[0].col, 3);
    assert_eq!(grid.overflow_for_row(0)[1].col, 4);
    assert!(grid.overflow_for_row(3).is_empty());

    grid.clear_overflow_row(0);
    assert!(grid.overflow_for_row(0).is_empty());

    grid.push_decoration(GridDecorationInstance {
        bounds: [0.0, 14.0, 8.0, 2.0],
        color_rgba: [255, 255, 0, 255],
        kind: 1,
    });
    assert_eq!(grid.decorations().len(), 1);

    let mut font_alloc = SlotAllocator::<FontId>::new();
    let primary_font = font_alloc.alloc();
    let secondary_font = font_alloc.alloc();
    let fallback_font = font_alloc.alloc();

    let cache = grid.glyph_cache_mut();
    assert!(cache.is_empty());
    assert_eq!(cache.len(), 0);

    let k_plain = GlyphCacheKey::new(primary_font, 'A', false, false);
    let k_bold = GlyphCacheKey::new(primary_font, 'A', true, false);
    let k_italic = GlyphCacheKey::new(primary_font, 'A', false, true);
    let k_bold_italic = GlyphCacheKey::new(primary_font, 'A', true, true);
    let k_other_font = GlyphCacheKey::new(secondary_font, 'A', false, false);
    let k_fallback = GlyphCacheKey::new(primary_font, '漢', false, false);
    let k_notdef = GlyphCacheKey::new(primary_font, '\u{10FFFD}', false, false);

    let make_resolved = |fid: FontId, gid: u32, is_fallback: bool| CachedCellGlyph::Resolved {
        font_id: fid,
        glyph_id: GlyphId(gid),
        glyph_rect: [gid as u16, 2, 8, 16],
        glyph_offset: [0, 0],
        atlas_page: 0,
        polychrome: false,
        is_fallback,
    };

    assert_eq!(
        cache.resolve_or_cache(k_plain, |_| make_resolved(primary_font, 11, false)),
        make_resolved(primary_font, 11, false)
    );
    assert_eq!(
        cache.resolve_or_cache(k_bold, |_| make_resolved(primary_font, 12, false)),
        make_resolved(primary_font, 12, false)
    );
    assert_eq!(
        cache.resolve_or_cache(k_italic, |_| make_resolved(primary_font, 13, false)),
        make_resolved(primary_font, 13, false)
    );
    assert_eq!(
        cache.resolve_or_cache(k_bold_italic, |_| make_resolved(primary_font, 14, false)),
        make_resolved(primary_font, 14, false)
    );
    assert_eq!(
        cache.resolve_or_cache(k_other_font, |_| make_resolved(secondary_font, 21, false)),
        make_resolved(secondary_font, 21, false)
    );
    assert_eq!(
        cache.resolve_or_cache(k_fallback, |_| make_resolved(fallback_font, 31, true)),
        make_resolved(fallback_font, 31, true)
    );
    assert_eq!(
        cache.resolve_or_cache(k_notdef, |_| CachedCellGlyph::Notdef),
        CachedCellGlyph::Notdef
    );

    assert_eq!(cache.len(), 7);
    assert_eq!(cache.misses(), 7);
    assert_eq!(cache.primary_hits(), 0);
    assert_eq!(cache.fallback_hits(), 0);
    assert_eq!(cache.notdef_hits(), 0);

    // Cached O(1) hits must preserve (FontId, char, bold, italic) distinction without re-invoking resolver.
    assert_eq!(
        cache.resolve_or_cache(k_plain, |_| panic!("primary plain must hit cache")),
        make_resolved(primary_font, 11, false)
    );
    assert_eq!(
        cache.resolve_or_cache(k_bold, |_| panic!("primary bold must hit cache")),
        make_resolved(primary_font, 12, false)
    );
    assert_eq!(
        cache.resolve_or_cache(k_italic, |_| panic!("primary italic must hit cache")),
        make_resolved(primary_font, 13, false)
    );
    assert_eq!(
        cache.resolve_or_cache(k_bold_italic, |_| panic!("primary bold+italic must hit cache")),
        make_resolved(primary_font, 14, false)
    );
    assert_eq!(
        cache.resolve_or_cache(k_other_font, |_| panic!("secondary font must hit cache")),
        make_resolved(secondary_font, 21, false)
    );
    assert_eq!(cache.primary_hits(), 5);

    assert_eq!(
        cache.resolve_or_cache(k_fallback, |_| panic!("fallback must hit cache")),
        make_resolved(fallback_font, 31, true)
    );
    assert_eq!(cache.fallback_hits(), 1);

    assert_eq!(
        cache.resolve_or_cache(k_notdef, |_| panic!(".notdef must hit negative cache")),
        CachedCellGlyph::Notdef
    );
    assert_eq!(cache.notdef_hits(), 1);
    assert_eq!(cache.misses(), 7);
    assert_eq!(cache.get(&k_notdef), Some(&CachedCellGlyph::Notdef));
    assert_eq!(grid.glyph_cache().len(), 7);

    let mut standalone_cache = CellGlyphCache::new();
    assert!(
        standalone_cache
            .insert(k_plain, make_resolved(primary_font, 11, false))
            .is_none()
    );
    assert_eq!(
        standalone_cache.get(&k_plain),
        Some(&make_resolved(primary_font, 11, false))
    );
    standalone_cache.clear();
    assert!(standalone_cache.is_empty());
    assert_eq!(standalone_cache.primary_hits(), 0);
    assert_eq!(standalone_cache.fallback_hits(), 0);
    assert_eq!(standalone_cache.notdef_hits(), 0);
    assert_eq!(standalone_cache.misses(), 0);
}

#[sprite_ui::test]
fn f6_t2_mutable_texture_dimension_and_pixel_len_refusal() {
    let budget = VramBudget::new(64 * 1024 * 1024);
    assert!(MutableTexture::create_rgba(&budget, 0, 10, &[]).is_err());
    assert!(MutableTexture::create_rgba(&budget, 10, 0, &[]).is_err());
    assert!(MutableTexture::create_rgba(&budget, 16_385, 1, &[0; 16_385 * 4]).is_err());
    assert!(MutableTexture::create_rgba(&budget, u32::MAX, 2, &[]).is_err());
    assert!(MutableTexture::create_rgba(&budget, 4, 4, &[0; 12]).is_err());
    assert_eq!(budget.used_bytes(), 0);
}

#[sprite_ui::test]
fn f6_t2_mutable_texture_region_oob_and_vram_ceiling() {
    let budget = VramBudget::new(64);
    let tex_res = MutableTexture::create_rgba(&budget, 4, 4, &[0; 64]);
    let mut tex = tex_res.unwrap();
    assert!(MutableTexture::create_rgba(&budget, 2, 2, &[0; 16]).is_err());
    assert!(tex.update_region(3, 0, 2, 1, &[0; 8]).is_err());
    assert!(tex.update_region(u32::MAX, 0, 1, 1, &[0; 4]).is_err());
}

#[sprite_ui::test]
fn f6_t2_retained_grid_empty_and_oob_safety() {
    let mut empty = RetainedGrid::new(0, 0);
    assert!(!empty.is_row_dirty(0));
    empty.set_row(0, 1, &[]);
    assert!(!empty.is_row_dirty(0));
    empty.clear_dirty();

    let mut grid = RetainedGrid::new(2, 4);
    grid.set_row(0, 10, &[GridCellInstance::default(); 4]);
    assert!(grid.is_row_dirty(0));
    assert!(!grid.is_row_dirty(1));
    grid.clear_dirty();
    assert!(!grid.is_row_dirty(0));

    grid.set_row(99, 555, &[GridCellInstance::default(); 4]);
    assert!(!grid.is_row_dirty(99));
    assert!(!grid.is_row_dirty(0));
    assert!(!grid.is_row_dirty(1));
}

#[sprite_ui::test]
fn f6_t2_mutable_texture_drop_defers_vram_via_retirement() {
    let budget = VramBudget::new(1024);
    let tex = MutableTexture::create_rgba(&budget, 4, 4, &[0; 64]).unwrap();
    assert_eq!(budget.used_bytes(), 64);

    let mut ring = RetirementRing::new();
    ring.retire(2, tex);
    assert_eq!(budget.used_bytes(), 64);
    assert_eq!(ring.reclaim(1, drop), 0);
    assert_eq!(budget.used_bytes(), 64);
    assert_eq!(ring.reclaim(2, drop), 1);
    assert_eq!(budget.used_bytes(), 0);
}
"""


def _f6_retained_case(ctx: E2EContext, test_name: str) -> CaseOutcome:
    missing = _check_required_modules(ctx, ("retained",), "retained")
    if missing is not None:
        return missing
    return _run_batch_test(
        ctx,
        "f06_retained",
        test_name,
        _F6_RETAINED_SRC,
        features=("test-support",),
    )


# ---------------------------------------------------------------------------
# F7: Headless Test Harness (min_phase="m1")
# ---------------------------------------------------------------------------

_F7_CORE_SRC = r"""
#![deny(unused_variables)]

use sprite_ui::{
    BackgroundExecutor, DevicePixels, FontId, GlyphId, PlatformDispatcher, RenderGlyphParams,
    SplitMix64, TestDispatcher, font, ink_test_glyphs, point, px, size, test_glyphs_inked,
};
use std::sync::Arc;
use std::time::Duration;

#[sprite_ui::test]
#[allow(unused_variables)]
fn f7_t1_macro_executes_and_preserves_attrs() {
    let preserved_attr_unused_binding = 6 * 7;
    assert_eq!(6 * 7, 42);
}

#[sprite_ui::test]
fn f7_t1_ink_test_glyphs_controls_raster_coverage() {
    let app = sprite_ui::Application::headless();
    let ts = app.text_system();
    let fid = ts.resolve_font(&font("Menlo"));
    assert!(fid.is_valid());

    ink_test_glyphs(false);
    assert!(!test_glyphs_inked());
    ink_test_glyphs(true);
    assert!(test_glyphs_inked());

    let params = RenderGlyphParams {
        font_id: fid,
        glyph_id: GlyphId(65),
        font_size: px(16.0),
        subpixel_variant: point(0, 0),
        scale_factor: 2.0,
        is_emoji: false,
    };
    let bounds = ts.backend().glyph_raster_bounds(&params).unwrap();
    assert_eq!(bounds.size, size(DevicePixels(32), DevicePixels(32)));
    let (_, pixels) = ts.backend().rasterize_glyph(&params, bounds).unwrap();
    assert_eq!(pixels.len(), 32 * 32);
    assert!(pixels.iter().all(|&b| b == 255));
    ink_test_glyphs(false);
    let _ = FontId::INVALID;
}

#[sprite_ui::test]
fn f7_t2_test_dispatcher_clock_and_zero_timeout_boundary() {
    let dispatcher = Arc::new(TestDispatcher::new(SplitMix64::new(17)));
    let bg = BackgroundExecutor::new(dispatcher);
    let t = bg.timer(Duration::from_millis(100));
    assert!(bg.block_with_timeout(Duration::ZERO, t).is_err());

    let seq = Arc::new(std::sync::Mutex::new(Vec::<u32>::new()));
    let s1 = Arc::clone(&seq);
    let t1 = bg.timer(Duration::from_millis(10));
    bg.spawn(async move {
        t1.await;
        s1.lock().unwrap().push(1);
    })
    .detach();
    let s2 = Arc::clone(&seq);
    let t2 = bg.timer(Duration::from_millis(30));
    bg.spawn(async move {
        t2.await;
        s2.lock().unwrap().push(2);
    })
    .detach();

    bg.advance_clock(Duration::from_millis(50));
    bg.run_until_parked();
    assert_eq!(&*seq.lock().unwrap(), &[1, 2]);
}
"""

_F7_TESTING_SRC = r"""
#![deny(unused_variables)]

use sprite_ui::{
    AppContext, Context, DrawnKind, Entity, FocusHandle, GridCellInstance, InteractiveElement,
    IntoElement, Modifiers, ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, MutableTexture, ParentElement, Render, RetainedGrid, Styled, TerminateAnswer,
    TestApp, TestAppContext, TextureLayer, TexturePlacement, VisualTestContext, VramBudget, Window,
    bounds, canvas, div, ink_test_glyphs, point, px, rgb, size,
};
use std::rc::Rc;

struct HarnessView;
impl Render for HarnessView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().w(px(80.0)).h(px(40.0)).bg(rgb(0x334455))
    }
}

struct OffsetHarnessView;
impl Render for OffsetHarnessView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            div()
                .ml(px(10.0))
                .mt(px(5.0))
                .w(px(80.0))
                .h(px(40.0))
                .bg(rgb(0x334455)),
        )
    }
}

struct AccountingView {
    grid: Rc<RetainedGrid>,
    placement: Rc<TexturePlacement>,
    _tex: MutableTexture,
}
impl Render for AccountingView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let grid = Rc::clone(&self.grid);
        let placement = Rc::clone(&self.placement);
        div()
            .flex()
            .flex_col()
            .w(px(200.0))
            .h(px(150.0))
            .bg(rgb(0x112233))
            .child(div().h(px(24.0)).child("Atlas Text"))
            .child(
                canvas(
                    |_, _, _| {},
                    move |b, _, window, _| {
                        window.paint_retained_grid(b.origin, &grid, &[*placement]);
                    },
                )
                .w(px(100.0))
                .h(px(80.0)),
            )
    }
}

#[sprite_ui::test]
#[allow(unused_variables)]
fn f7_t1_test_app_and_visual_test_window_primitives(cx: &mut TestAppContext) {
    let preserved_1arg_attr_unused = 1_usize;
    assert_eq!(
        cx.test_function_name(),
        Some("f7_t1_test_app_and_visual_test_window_primitives")
    );

    let mut app = TestApp::new();
    let win = app.open_window(size(px(320.0), px(240.0)), |_, cx| cx.new(|_| HarnessView));
    win.simulate_scale_factor(1.0);
    win.draw();
    let prims = win.drawn_primitives();
    let quad = prims
        .iter()
        .find(|p| p.kind == DrawnKind::Quad && (p.bounds.size.width.0 - 80.0).abs() < 0.5)
        .expect("expected 80x40 Quad primitive");
    assert!((quad.bounds.size.height.0 - 40.0).abs() < 0.5);
    assert!(quad.clip.size.width.0 > 0.0 && quad.clip.size.height.0 > 0.0);

    struct InteractiveHarnessView {
        focus: FocusHandle,
        mouse_downs: usize,
        mouse_moves: usize,
        mouse_ups: usize,
        modifiers_changes: usize,
        resizes: usize,
        deactivations: usize,
        last_move_shift: bool,
        last_mod_platform: bool,
    }
    impl Render for InteractiveHarnessView {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("harness-interactive")
                .debug_selector(|| "harness.interactive".to_owned())
                .track_focus(&self.focus)
                .w(px(80.0))
                .h(px(40.0))
                .bg(rgb(0x334455))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _ev: &MouseDownEvent, _, cx| {
                        this.mouse_downs += 1;
                        cx.notify();
                    }),
                )
                .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                    this.mouse_moves += 1;
                    this.last_move_shift = ev.modifiers.shift;
                    cx.notify();
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _ev: &MouseUpEvent, _, cx| {
                        this.mouse_ups += 1;
                        cx.notify();
                    }),
                )
                .on_modifiers_changed(cx.listener(|this, ev: &ModifiersChangedEvent, _, cx| {
                    this.modifiers_changes += 1;
                    this.last_mod_platform = ev.modifiers.platform;
                    cx.notify();
                }))
        }
    }

    let (view, vcx): (Entity<InteractiveHarnessView>, &mut VisualTestContext) = cx
        .add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus);
            cx.observe_window_bounds(window, |this: &mut InteractiveHarnessView, _, _| {
                this.resizes += 1;
            })
            .detach();
            cx.observe_window_activation(window, |this: &mut InteractiveHarnessView, window, _| {
                if !window.is_window_active() {
                    this.deactivations += 1;
                }
            })
            .detach();
            InteractiveHarnessView {
                focus,
                mouse_downs: 0,
                mouse_moves: 0,
                mouse_ups: 0,
                modifiers_changes: 0,
                resizes: 0,
                deactivations: 0,
                last_move_shift: false,
                last_mod_platform: false,
            }
        });

    vcx.draw();
    let dbg = vcx
        .debug_bounds("harness.interactive")
        .expect("expected debug_bounds for harness.interactive");
    assert_eq!(dbg.size, size(px(80.0), px(40.0)));

    vcx.simulate_mouse_down(point(px(10.0), px(10.0)), MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(
        point(px(20.0), px(20.0)),
        Some(MouseButton::Left),
        Modifiers::shift(),
    );
    vcx.simulate_mouse_up(point(px(20.0), px(20.0)), MouseButton::Left, Modifiers::none());
    vcx.simulate_modifiers_change(Modifiers::command());
    vcx.simulate_resize(size(px(480.0), px(360.0)));
    vcx.update(|window, app| {
        assert_eq!(window.viewport_size(), size(px(480.0), px(360.0)));
        app.open_url("https://sprite.dev/docs");
    });
    assert_eq!(vcx.opened_url().as_deref(), Some("https://sprite.dev/docs"));
    vcx.deactivate_window();
    vcx.update(|window, _| {
        assert!(!window.is_window_active());
    });

    view.read_with(vcx, |v, _| {
        assert_eq!(v.mouse_downs, 1);
        assert!(v.mouse_moves >= 1);
        assert!(v.last_move_shift);
        assert_eq!(v.mouse_ups, 1);
        assert!(v.modifiers_changes >= 1);
        assert!(v.last_mod_platform);
        assert!(v.resizes >= 1);
        assert!(v.deactivations >= 1);
    });
    assert_eq!(cx.opened_url().as_deref(), Some("https://sprite.dev/docs"));
}

#[sprite_ui::test]
fn f7_t1_simulate_scale_factor_rescales_primitives() {
    let mut app = TestApp::new();
    let win = app.open_window(size(px(200.0), px(150.0)), |_, cx| cx.new(|_| HarnessView));
    win.simulate_scale_factor(1.0);
    win.draw();
    let q1 = win
        .drawn_primitives()
        .into_iter()
        .find(|p| p.kind == DrawnKind::Quad && (p.bounds.size.width.0 - 80.0).abs() < 0.5)
        .expect("expected 80x40 quad at 1x scale");

    win.simulate_scale_factor(2.0);
    win.draw();
    let q2 = win
        .drawn_primitives()
        .into_iter()
        .find(|p| p.kind == DrawnKind::Quad && (p.bounds.size.width.0 - 160.0).abs() < 0.5)
        .expect("expected 160x80 quad at 2x scale");

    assert!((q2.bounds.size.width.0 - q1.bounds.size.width.0 * 2.0).abs() < 0.5);
    assert!((q2.bounds.size.height.0 - q1.bounds.size.height.0 * 2.0).abs() < 0.5);
}

#[sprite_ui::test]
async fn f7_t1_simulate_should_terminate_and_counters(cx: &mut TestAppContext) {
    assert_eq!(
        cx.test_function_name(),
        Some("f7_t1_simulate_should_terminate_and_counters")
    );
    let bg = cx.executor();
    let timer = bg.timer(std::time::Duration::from_millis(5));
    let task = cx.background_executor.spawn(async move {
        timer.await;
        99_usize
    });
    bg.advance_clock(std::time::Duration::from_millis(10));
    assert_eq!(task.await, 99);

    let (_, vcx): (_, &mut VisualTestContext) = cx.add_window_view(|_, _| HarnessView);
    vcx.on_should_terminate(|reply, _| reply.cancel());
    let req = vcx.simulate_should_terminate();
    assert_eq!(req.answer(), TerminateAnswer::Cancelled);
    assert_eq!(vcx.live_texture_bytes(), 0);
}

#[sprite_ui::test]
fn f7_t2_scale_factor_transitions_and_close() {
    let mut app = TestApp::new();
    let win = app.open_window(size(px(200.0), px(150.0)), |_, cx| cx.new(|_| OffsetHarnessView));
    for scale in [2.0_f32, 1.0, 3.0] {
        win.simulate_scale_factor(scale);
        win.draw();
        let quad = win
            .drawn_primitives()
            .into_iter()
            .find(|p| {
                p.kind == DrawnKind::Quad && (p.bounds.size.width.0 - 80.0 * scale).abs() < 0.5
            })
            .expect("expected scaled quad at transition");
        assert!((quad.bounds.origin.x.0 - 10.0 * scale).abs() < 0.5);
        assert!((quad.bounds.origin.y.0 - 5.0 * scale).abs() < 0.5);
        assert!((quad.bounds.size.height.0 - 40.0 * scale).abs() < 0.5);
    }

    assert!(!app.windows().is_empty());
    win.update(|window, _| {
        window.remove_window();
    });
    assert!(app.windows().is_empty());
}

#[sprite_ui::test]
fn f7_t2_test_gpu_texture_and_atlas_accounting() {
    ink_test_glyphs(true);
    let mut app = TestApp::new();
    let empty_win = app.open_window(size(px(120.0), px(80.0)), |_, cx| cx.new(|_| HarnessView));
    empty_win.draw();
    assert_eq!(empty_win.live_texture_bytes(), 0);

    let budget = VramBudget::new(4 * 1024 * 1024);
    let tex = MutableTexture::create_rgba(&budget, 8, 8, &[255; 256]).unwrap();
    let mut grid = RetainedGrid::new(2, 4);
    grid.set_row(0, 1, &[GridCellInstance::default(); 4]);
    let placement = TexturePlacement {
        texture: tex.handle(),
        layer: TextureLayer::BelowText,
        source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
        dest_bounds: bounds(point(px(0.0), px(0.0)), size(px(32.0), px(32.0))),
        clip: None,
    };

    let win = app.open_window(size(px(200.0), px(150.0)), |_, cx| {
        cx.new(|_| AccountingView {
            grid: Rc::new(grid),
            placement: Rc::new(placement),
            _tex: tex,
        })
    });
    win.draw();
    let live_bytes = win.live_texture_bytes();
    let tiles = win.atlas_tile_count();
    ink_test_glyphs(false);
    assert!(live_bytes >= 256, "expected >= 256 live texture bytes, got {live_bytes}");
    assert!(tiles > 0, "expected > 0 atlas tiles after text render, got {tiles}");
}

#[sprite_ui::test]
fn f7_t2_ordered_regions_z_order() {
    struct ZOrderView {
        grid: Rc<RetainedGrid>,
        placements: Rc<Vec<TexturePlacement>>,
        _tex: MutableTexture,
    }
    impl Render for ZOrderView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let grid = Rc::clone(&self.grid);
            let placements = Rc::clone(&self.placements);
            div()
                .w(px(200.0))
                .h(px(150.0))
                .bg(rgb(0x111111))
                .child(div().w(px(50.0)).h(px(50.0)).bg(rgb(0x222222)))
                .child(
                    canvas(
                        |_, _, _| {},
                        move |b, _, window, _| {
                            window.paint_retained_grid(b.origin, &grid, &placements);
                        },
                    )
                    .w(px(100.0))
                    .h(px(80.0)),
                )
        }
    }

    let mut app = TestApp::new();
    let budget = VramBudget::new(4 * 1024 * 1024);
    let tex = MutableTexture::create_rgba(&budget, 4, 4, &[255; 64]).unwrap();
    let mut grid = RetainedGrid::new(2, 4);
    grid.set_row(
        0,
        1,
        &[GridCellInstance {
            col: 0,
            row_slot: 0,
            glyph_rect: [0, 0, 0, 0],
            glyph_offset: [0, 0],
            fg_rgba: [255, 255, 255, 255],
            bg_rgba: [10, 20, 30, 255],
            flags: 0,
            reserved: 0,
        }; 4],
    );
    let placements = vec![
        TexturePlacement {
            texture: tex.handle(),
            layer: TextureLayer::BelowBackground,
            source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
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
            source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
            dest_bounds: bounds(point(px(0.0), px(0.0)), size(px(30.0), px(30.0))),
            clip: None,
        },
    ];
    let win = app.open_window(size(px(200.0), px(150.0)), |_, cx| {
        cx.new(|_| ZOrderView {
            grid: Rc::new(grid),
            placements: Rc::new(placements),
            _tex: tex,
        })
    });
    win.simulate_scale_factor(1.0);
    win.draw();

    let regions = win.ordered_regions();
    assert!(regions > 0, "ordered_regions() must be > 0 after draw");

    let prims = win.drawn_primitives();
    let parent_idx = prims
        .iter()
        .position(|p| p.kind == DrawnKind::Quad && (p.bounds.size.width.0 - 200.0).abs() < 0.5)
        .expect("expected parent 200x150 quad");
    let child_idx = prims
        .iter()
        .position(|p| p.kind == DrawnKind::Quad && (p.bounds.size.width.0 - 50.0).abs() < 0.5)
        .expect("expected child 50x50 quad");
    assert!(parent_idx < child_idx, "parent must precede child in draw order");

    let below_bg = prims
        .iter()
        .position(|p| (p.bounds.size.width.0 - 10.0).abs() < 0.5)
        .expect("expected BelowBackground placement");
    let below_txt = prims
        .iter()
        .position(|p| (p.bounds.size.width.0 - 20.0).abs() < 0.5)
        .expect("expected BelowText placement");
    let above_txt = prims
        .iter()
        .position(|p| (p.bounds.size.width.0 - 30.0).abs() < 0.5)
        .expect("expected AboveText placement");
    assert!(
        below_bg < below_txt && below_txt < above_txt,
        "expected BelowBackground < BelowText < AboveText, got {below_bg}, {below_txt}, {above_txt}"
    );
}
"""


def _t1_f07_01(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f07_core",
        "f7_t1_macro_executes_and_preserves_attrs",
        _F7_CORE_SRC,
        features=("test-support",),
    )


def _t1_f07_02(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f07_core",
        "f7_t1_ink_test_glyphs_controls_raster_coverage",
        _F7_CORE_SRC,
        features=("test-support",),
    )


def _t2_f07_01_macro_compile_fail(ctx: E2EContext) -> CaseOutcome:
    return _run_compile_fail(
        ctx,
        "sprite_ui::test enum target rejected",
        "#[sprite_ui::test]\nenum NotATestFn { A }\n",
        expected_substrings=("expected `fn`",),
    )


def _t2_f07_02(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "f07_core",
        "f7_t2_test_dispatcher_clock_and_zero_timeout_boundary",
        _F7_CORE_SRC,
        features=("test-support",),
    )


def _f7_testing_case(ctx: E2EContext, test_name: str) -> CaseOutcome:
    missing = _check_required_modules(ctx, (*_F5_MODULES, "retained", "testing"), "testing")
    if missing is not None:
        return missing
    return _run_batch_test(
        ctx,
        "f07_testing",
        test_name,
        _F7_TESTING_SRC,
        features=("test-support",),
    )


# ---------------------------------------------------------------------------
# Tier 3: Cross-Feature Pairwise Combinations (>= 7, covering F1..F7)
# ---------------------------------------------------------------------------

_T3_CORE_SRC = r"""
use sprite_ui::prelude::*;
use sprite_ui::{
    AppContext, Application, Bounds, ElementInputHandler, EntityId, EntityInputHandler,
    EventEmitter, FocusHandle, Focusable, Global, HandleTable, IntoElement, Keystroke, Modifiers,
    MouseButton, MouseDownEvent, Point, ScrollDelta, Size, UTF16Selection, Window, WindowId,
    bounds, point, px, size, utf16_len, utf16_range_to_utf8,
};
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;

struct CombinedView {
    focus: FocusHandle,
    text: String,
    resizes: Rc<Cell<usize>>,
}
impl Render for CombinedView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}
impl Focusable for CombinedView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}
#[derive(Debug)]
struct Committed(String);
impl EventEmitter<Committed> for CombinedView {}

impl EntityInputHandler for CombinedView {
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let len = utf16_len(&self.text);
        Some(UTF16Selection {
            range: len..len,
            reversed: false,
        })
    }
    fn marked_text_range(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        None
    }
    fn text_for_range(
        &mut self,
        r: Range<usize>,
        adj: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let u8r = utf16_range_to_utf8(&self.text, r.clone())?;
        *adj = Some(r);
        Some(self.text[u8r].to_owned())
    }
    fn replace_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        t: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = r.unwrap_or_else(|| {
            let l = utf16_len(&self.text);
            l..l
        });
        if let Some(u8r) = utf16_range_to_utf8(&self.text, range) {
            self.text.replace_range(u8r, t);
            cx.emit(Committed(self.text.clone()));
            cx.notify();
        }
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        _: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }
    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        b: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(b)
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(0)
    }
}

#[derive(Default)]
struct ThemeGlobal {
    scale: f32,
}
impl Global for ThemeGlobal {}

#[sprite_ui::test]
fn t3_f1_f2_standalone_prelude_and_handles() {
    let mut table = HandleTable::<WindowId, SharedString>::new();
    let w1 = table.insert(SharedString::new_static("main"));
    assert!(w1.is_valid());
    let b = Bounds::centered_in(
        size(px(100.0), px(50.0)),
        bounds(point(px(0.0), px(0.0)), size(px(300.0), px(200.0))),
    );
    assert_eq!(b.origin, point(px(100.0), px(75.0)));
    assert_eq!(table.get(w1).map(SharedString::as_str), Some("main"));
}

#[sprite_ui::test]
fn t3_f2_f3_generational_handles_with_entities_and_windows() {
    let released = Rc::new(Cell::new(false));
    let rel_cb = Rc::clone(&released);
    Application::headless().run(move |cx| {
        let mut table = HandleTable::<EntityId, &'static str>::new();
        let resizes = Rc::new(Cell::new(0_usize));
        let e = cx.new(|cx| CombinedView {
            focus: cx.focus_handle(),
            text: "a".to_owned(),
            resizes,
        });
        let id = e.entity_id();
        assert!(id.is_valid());
        let h = table.insert("live");
        cx.observe_release(&e, move |_, _| rel_cb.set(true)).detach();
        drop(e);
        cx.flush_effects();
        assert!(table.remove(h).is_some());
        assert_eq!(table.get(h), None);
    });
    assert!(released.get());
}

#[sprite_ui::test]
fn t3_f3_f4_reactive_focus_event_and_ime_commit() {
    let committed_log = Rc::new(RefCell::new(Vec::<String>::new()));
    let blur_count = Rc::new(Cell::new(0_usize));
    let cl = Rc::clone(&committed_log);
    let bc = Rc::clone(&blur_count);

    Application::headless().run(move |cx| {
        let resizes = Rc::new(Cell::new(0_usize));
        let win = cx
            .open_window(Default::default(), |_, cx| {
                cx.new(|cx| CombinedView {
                    focus: cx.focus_handle(),
                    text: "hi".to_owned(),
                    resizes,
                })
            })
            .unwrap();
        let view = cx.new(|cx| CombinedView {
            focus: cx.focus_handle(),
            text: "a😀".to_owned(),
            resizes: Rc::new(Cell::new(0)),
        });
        cx.subscribe(&view, move |_, ev: &Committed, _| {
            cl.borrow_mut().push(ev.0.clone());
        })
        .detach();

        let fh = view.read(cx).focus.clone();
        let mut ime = ElementInputHandler::new(Bounds::default(), view.clone());
        win.update(cx, |_, window, cx| {
            cx.on_focus_out(&fh, window, move |_, _, _, _| {
                bc.set(bc.get() + 1);
            })
            .detach();
            window.focus_with_events(&fh, cx);
            use sprite_ui::InputHandler;
            ime.replace_text_in_range_from_key(None, "!", window, cx);
        })
        .unwrap();
        win.into_any()
            .update(cx, |_, window, cx| {
                window.set_window_active(false, cx);
            })
            .unwrap();
        cx.flush_effects();
    });

    assert_eq!(&*committed_log.borrow(), &["a😀!".to_owned()]);
    assert_eq!(blur_count.get(), 1);
}

#[sprite_ui::test]
fn t3_f2_f3_f4_bounds_resize_and_input_events() {
    let resize_hits = Rc::new(Cell::new(0_usize));
    let rh = Rc::clone(&resize_hits);
    Application::headless().run(move |cx| {
        cx.set_global(ThemeGlobal { scale: 2.0 });
        let win = cx
            .open_window(Default::default(), |_, cx| {
                let rh_view = Rc::clone(&rh);
                cx.new(|cx| CombinedView {
                    focus: cx.focus_handle(),
                    text: String::new(),
                    resizes: rh_view,
                })
            })
            .unwrap();

        win.update(cx, |view, window, cx| {
            let rh_obs = Rc::clone(&view.resizes);
            cx.observe_window_bounds(window, move |_, _, _| {
                rh_obs.set(rh_obs.get() + 1);
            })
            .detach();
        })
        .unwrap();
        win.into_any()
            .update(cx, |_, window, cx| {
                let scale = cx.global::<ThemeGlobal>().scale;
                window.set_viewport_and_scale(size(px(800.0), px(600.0)), scale, cx);
                assert_eq!(window.viewport_size(), size(px(800.0), px(600.0)));
            })
            .unwrap();

        let click = MouseDownEvent {
            button: MouseButton::Left,
            position: point(px(10.0), px(20.0)),
            modifiers: Modifiers::command(),
            click_count: 1,
            first_mouse: false,
        };
        assert!(click.modifiers.secondary() || cfg!(not(target_os = "macos")));
        let _sd = ScrollDelta::Lines(point(0.0, 3.0)).pixel_delta(px(16.0));
        let _ks = Keystroke::parse("cmd-k").unwrap();
    });
    assert_eq!(resize_hits.get(), 1);
}
"""

_T3_F4_F5_SRC = r"""
use sprite_ui::{
    App, AppContext, Context, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, Styled, TestApp, Window, div, px, size,
};
use std::cell::RefCell;
use std::rc::Rc;

struct BubbleTree {
    parent_focus: FocusHandle,
    child_focus: FocusHandle,
    log: Rc<RefCell<Vec<&'static str>>>,
    stop: bool,
}
impl Render for BubbleTree {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let log_parent = Rc::clone(&self.log);
        let log_child = Rc::clone(&self.log);
        let stop = self.stop;
        div()
            .track_focus(&self.parent_focus)
            .on_key_down(cx.listener(move |_, _: &KeyDownEvent, _, _| {
                log_parent.borrow_mut().push("parent");
            }))
            .w(px(200.0))
            .h(px(100.0))
            .child(
                div()
                    .track_focus(&self.child_focus)
                    .on_key_down(cx.listener(move |_, _: &KeyDownEvent, _, cx| {
                        log_child.borrow_mut().push("child");
                        if stop {
                            cx.stop_propagation();
                        }
                    }))
                    .w(px(50.0))
                    .h(px(30.0)),
            )
    }
}

#[sprite_ui::test]
fn t3_f4_f5_focus_layout_and_propagation() {
    let mut app = TestApp::new();
    let log = Rc::new(RefCell::new(Vec::new()));
    let win = app.open_window(size(px(200.0), px(100.0)), |_, cx| {
        let l = Rc::clone(&log);
        cx.new(|cx| BubbleTree {
            parent_focus: cx.focus_handle(),
            child_focus: cx.focus_handle(),
            log: l,
            stop: true,
        })
    });
    win.draw();

    win.update_root(|v: &mut BubbleTree, window, _cx| {
        v.child_focus.focus(window);
        assert!(v.child_focus.is_focused(window));
    });
    win.simulate_keystrokes("a");
    assert_eq!(&*log.borrow(), &["child"]);

    log.borrow_mut().clear();
    win.update_root(|v: &mut BubbleTree, _, cx| {
        v.stop = false;
        cx.notify();
    });
    win.draw();
    win.simulate_keystrokes("a");
    assert_eq!(&*log.borrow(), &["child", "parent"]);
}
"""

_T3_F5_F6_SRC = r"""
use sprite_ui::{
    AppContext, Context, DrawnKind, GridCellInstance, IntoElement, MutableTexture, ParentElement,
    Render, RetainedGrid, Styled, TestApp, TextureLayer, TexturePlacement, VramBudget, Window,
    bounds, canvas, div, ink_test_glyphs, point, px, rgb, size,
};
use std::rc::Rc;

struct CompositeView {
    grid: Rc<RetainedGrid>,
    placement: Rc<TexturePlacement>,
    _tex: MutableTexture,
}
impl Render for CompositeView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let grid = Rc::clone(&self.grid);
        let placement = Rc::clone(&self.placement);
        div()
            .flex()
            .flex_col()
            .w(px(200.0))
            .h(px(100.0))
            .bg(rgb(0x102030))
            .child(div().h(px(20.0)).child("Composite"))
            .child(
                canvas(
                    |_, _, _| {},
                    move |b, _, window, _| {
                        window.paint_retained_grid(b.origin, &grid, &[*placement]);
                    },
                )
                .w(px(200.0))
                .h(px(80.0)),
            )
    }
}

#[sprite_ui::test]
fn t3_f5_f6_elements_with_retained_grid_and_texture() {
    ink_test_glyphs(true);
    let budget = VramBudget::new(4 * 1024 * 1024);
    let tex = MutableTexture::create_rgba(&budget, 4, 4, &[255; 64]).unwrap();
    let mut grid = RetainedGrid::new(4, 10);
    grid.set_row(
        0,
        1,
        &[GridCellInstance {
            col: 0,
            row_slot: 0,
            glyph_rect: [0, 0, 8, 16],
            glyph_offset: [0, 0],
            fg_rgba: [255, 255, 255, 255],
            bg_rgba: [20, 30, 40, 255],
            flags: 0,
            reserved: 0,
        }; 10],
    );
    let placement = TexturePlacement {
        texture: tex.handle(),
        layer: TextureLayer::BelowText,
        source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
        dest_bounds: bounds(point(px(0.0), px(0.0)), size(px(32.0), px(32.0))),
        clip: None,
    };
    let mut app = TestApp::new();
    let win = app.open_window(size(px(200.0), px(100.0)), |_, cx| {
        cx.new(|_| CompositeView {
            grid: Rc::new(grid),
            placement: Rc::new(placement),
            _tex: tex,
        })
    });
    win.draw();
    let prims = win.drawn_primitives();
    let live_bytes = win.live_texture_bytes();
    let tiles = win.atlas_tile_count();
    ink_test_glyphs(false);

    assert!(prims.iter().any(|p| p.kind == DrawnKind::Quad));
    assert!(
        prims
            .iter()
            .any(|p| matches!(p.kind, DrawnKind::Surface | DrawnKind::PolychromeSprite))
    );
    assert!(live_bytes >= 64, "expected >= 64 live texture bytes, got {live_bytes}");
    assert!(tiles > 0, "expected > 0 atlas tiles, got {tiles}");
}
"""

_T3_F6_F7_SRC = r"""
use sprite_ui::{
    AppContext, Context, DrawnKind, GridCellInstance, IntoElement, MutableTexture, ParentElement,
    Render, RetainedGrid, Styled, TestApp, TextureLayer, TexturePlacement, VramBudget, Window,
    bounds, canvas, div, ink_test_glyphs, point, px, size,
};
use std::rc::Rc;

struct RetainedHarnessView {
    grid: Rc<RetainedGrid>,
    placement: Rc<TexturePlacement>,
    _tex: MutableTexture,
}
impl Render for RetainedHarnessView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let grid = Rc::clone(&self.grid);
        let placement = Rc::clone(&self.placement);
        div()
            .w(px(160.0))
            .h(px(120.0))
            .child(div().h(px(20.0)).child("Grid"))
            .child(
                canvas(
                    |_, _, _| {},
                    move |b, _, window, _| {
                        window.paint_retained_grid(b.origin, &grid, &[*placement]);
                    },
                )
                .w(px(100.0))
                .h(px(80.0)),
            )
    }
}

#[sprite_ui::test]
fn t3_f6_f7_retained_rendered_via_test_harness() {
    ink_test_glyphs(true);
    let budget = VramBudget::new(4 * 1024 * 1024);
    let tex = MutableTexture::create_rgba(&budget, 8, 8, &[255; 256]).unwrap();
    let mut grid = RetainedGrid::new(4, 10);
    grid.set_row(
        0,
        1,
        &[GridCellInstance {
            col: 0,
            row_slot: 0,
            glyph_rect: [0, 0, 8, 16],
            glyph_offset: [0, 0],
            fg_rgba: [255, 255, 255, 255],
            bg_rgba: [40, 50, 60, 255],
            flags: 0,
            reserved: 0,
        }; 10],
    );
    let placement = TexturePlacement {
        texture: tex.handle(),
        layer: TextureLayer::AboveText,
        source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
        dest_bounds: bounds(point(px(0.0), px(0.0)), size(px(32.0), px(32.0))),
        clip: None,
    };
    let mut app = TestApp::new();
    let win = app.open_window(size(px(200.0), px(150.0)), |_, cx| {
        cx.new(|_| RetainedHarnessView {
            grid: Rc::new(grid),
            placement: Rc::new(placement),
            _tex: tex,
        })
    });
    win.draw();
    let prims = win.drawn_primitives();
    let tiles = win.atlas_tile_count();
    let bytes = win.live_texture_bytes();
    ink_test_glyphs(false);

    assert!(
        prims
            .iter()
            .any(|p| matches!(p.kind, DrawnKind::Surface | DrawnKind::PolychromeSprite))
    );
    assert!(bytes >= 256, "expected >= 256 live texture bytes, got {bytes}");
    assert!(tiles > 0, "expected > 0 atlas tiles, got {tiles}");
}
"""

_T3_F7_F3_SRC = r"""
use sprite_ui::{
    AppContext, Context, Global, IntoElement, Render, Styled, TerminateAnswer, TerminateReply,
    TestAppContext, Window, div, px,
};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Default)]
struct DirtyDoc {
    saved: bool,
}
impl Global for DirtyDoc {}

struct DocView;
impl Render for DocView {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().w(px(100.0)).h(px(50.0))
    }
}

#[sprite_ui::test]
async fn t3_f7_f3_async_terminate_gate_and_global_update(cx: &mut TestAppContext) {
    assert_eq!(
        cx.test_function_name(),
        Some("t3_f7_f3_async_terminate_gate_and_global_update")
    );
    cx.set_global(DirtyDoc { saved: false });
    let (_, vcx) = cx.add_window_view(|_, _| DocView);

    let held: Rc<RefCell<Option<TerminateReply>>> = Rc::new(RefCell::new(None));
    let held_cb = Rc::clone(&held);
    vcx.on_should_terminate(move |reply, _| {
        *held_cb.borrow_mut() = Some(reply);
    });

    let req = vcx.simulate_should_terminate();
    assert_eq!(req.answer(), TerminateAnswer::Pending);
    let bg = vcx.executor();
    let timer = bg.timer(std::time::Duration::from_millis(5));
    let allow_task = vcx.background_executor.spawn(async move {
        timer.await;
        true
    });
    bg.advance_clock(std::time::Duration::from_millis(10));
    assert!(allow_task.await);
    held.borrow_mut().take().unwrap().allow();
    assert_eq!(req.answer(), TerminateAnswer::Allowed);
    assert!(!cx.read_global::<DirtyDoc, _>(|doc, _| doc.saved));
}
"""


def _t3_f01_01(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "t3_core",
        "t3_f1_f2_standalone_prelude_and_handles",
        _T3_CORE_SRC,
        features=(),
    )


def _t3_f02_01(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "t3_core",
        "t3_f2_f3_generational_handles_with_entities_and_windows",
        _T3_CORE_SRC,
        features=(),
    )


def _t3_f03_01(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "t3_core",
        "t3_f3_f4_reactive_focus_event_and_ime_commit",
        _T3_CORE_SRC,
        features=(),
    )


def _t3_f03_02(ctx: E2EContext) -> CaseOutcome:
    return _run_batch_test(
        ctx,
        "t3_core",
        "t3_f2_f3_f4_bounds_resize_and_input_events",
        _T3_CORE_SRC,
        features=(),
    )


def _t3_f04_01(ctx: E2EContext) -> CaseOutcome:
    missing = _check_required_modules(ctx, (*_F5_MODULES, "testing"), "layout/elements/testing")
    if missing is not None:
        return missing
    return _run_batch_test(
        ctx,
        "t3_f4_f5",
        "t3_f4_f5_focus_layout_and_propagation",
        _T3_F4_F5_SRC,
        features=("test-support",),
    )


def _t3_f05_01(ctx: E2EContext) -> CaseOutcome:
    missing = _check_required_modules(ctx, (*_F5_MODULES, "retained", "testing"), "layout/retained/testing")
    if missing is not None:
        return missing
    return _run_batch_test(
        ctx,
        "t3_f5_f6",
        "t3_f5_f6_elements_with_retained_grid_and_texture",
        _T3_F5_F6_SRC,
        features=("test-support",),
    )


def _t3_f06_01(ctx: E2EContext) -> CaseOutcome:
    missing = _check_required_modules(ctx, (*_F5_MODULES, "retained", "testing"), "retained/testing")
    if missing is not None:
        return missing
    return _run_batch_test(
        ctx,
        "t3_f6_f7",
        "t3_f6_f7_retained_rendered_via_test_harness",
        _T3_F6_F7_SRC,
        features=("test-support",),
    )


def _t3_f07_01(ctx: E2EContext) -> CaseOutcome:
    missing = _check_required_modules(ctx, (*_F5_MODULES, "testing"), "testing")
    if missing is not None:
        return missing
    return _run_batch_test(
        ctx,
        "t3_f7_f3",
        "t3_f7_f3_async_terminate_gate_and_global_update",
        _T3_F7_F3_SRC,
        features=("test-support",),
    )


# ---------------------------------------------------------------------------
# Tier 4: Real-World Application Scenarios (Scenarios 1..3 from TEST_INFRA.md)
# ---------------------------------------------------------------------------

_T4_SCENARIO_1_SRC = r"""
use sprite_ui::prelude::*;
use sprite_ui::{
    DrawnKind, EventEmitter, Global, GridCellInstance, IntoElement, MutableTexture, ParentElement,
    RetainedGrid, Styled, TestApp, TextureLayer, TexturePlacement, VramBudget, Window, bounds,
    canvas, div, point, px, rgb, size,
};
use std::cell::Cell;
use std::rc::Rc;

#[derive(Default)]
struct Theme {
    bg: u32,
}
impl Global for Theme {}

struct StateModel {
    ticks: usize,
}
impl EventEmitter<usize> for StateModel {}

struct ConsumerAppView {
    model: Entity<StateModel>,
    grid: Rc<RetainedGrid>,
    placement: Rc<TexturePlacement>,
    _tex: MutableTexture,
}

impl Render for ConsumerAppView {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.global::<Theme>().bg;
        let ticks = self.model.read(cx).ticks;
        let grid = Rc::clone(&self.grid);
        let placement = Rc::clone(&self.placement);
        div()
            .flex()
            .flex_col()
            .w(px(640.0))
            .h(px(480.0))
            .bg(rgb(bg))
            .child(div().h(px(32.0)).child(format!("Ticks: {ticks}")))
            .child(
                canvas(
                    |_, _, _| {},
                    move |b, _, window, _| {
                        window.paint_retained_grid(b.origin, &grid, &[*placement]);
                    },
                )
                .w(px(320.0))
                .h(px(240.0)),
            )
    }
}

#[sprite_ui::test]
fn t4_scenario_1_standalone_consumer_lifecycle() {
    let mut app = TestApp::new();
    app.set_global(Theme { bg: 0x101820 });
    let budget = VramBudget::new(32 * 1024 * 1024);
    let tex = MutableTexture::create_rgba(&budget, 16, 16, &[255; 16 * 16 * 4]).unwrap();
    let observed = Rc::new(Cell::new(0_usize));
    let obs_cb = Rc::clone(&observed);

    let win = app.open_window(size(px(640.0), px(480.0)), |_, cx| {
        let model = cx.new(|_| StateModel { ticks: 1 });
        cx.subscribe(&model, move |_, ev: &usize, _| obs_cb.set(*ev)).detach();
        let mut grid = RetainedGrid::new(24, 80);
        grid.set_row(0, 1, &[GridCellInstance::default(); 80]);
        let placement = TexturePlacement {
            texture: tex.handle(),
            layer: TextureLayer::BelowText,
            source_uv: bounds(point(0.0, 0.0), size(1.0, 1.0)),
            dest_bounds: bounds(point(px(0.0), px(0.0)), size(px(64.0), px(64.0))),
            clip: None,
        };
        cx.new(|_| ConsumerAppView {
            model,
            grid: Rc::new(grid),
            placement: Rc::new(placement),
            _tex: tex,
        })
    });

    win.draw();
    assert!(win.drawn_primitives().iter().any(|p| p.kind == DrawnKind::Quad));
    assert!(win.live_texture_bytes() >= 16 * 16 * 4);
    win.update_root(|v: &mut ConsumerAppView, _, cx| {
        v.model.update(cx, |m, cx| {
            m.ticks += 1;
            cx.emit(m.ticks);
            cx.notify();
        });
    });
    win.draw();
    assert_eq!(observed.get(), 2);
}
"""

_T4_SCENARIO_2_SRC = r"""
use sprite_ui::{
    App, AppContext, Bounds, Context, ElementInputHandler, EntityInputHandler, FocusHandle,
    Focusable, InputHandler, InteractiveElement, IntoElement, KeyTextScope, ParentElement, Pixels,
    Point, Render, Styled, TestApp, UTF16Selection, Window, div, px, size, utf16_len,
    utf16_range_to_utf8, utf16_range_to_utf8_clamped,
};
use std::ops::Range;

struct EditorPane {
    focus: FocusHandle,
    buffer: String,
    marked: Option<Range<usize>>,
}
impl Render for EditorPane {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().track_focus(&self.focus).w(px(300.0)).h(px(40.0))
    }
}
impl Focusable for EditorPane {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl EntityInputHandler for EditorPane {
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let len = utf16_len(&self.buffer);
        Some(UTF16Selection {
            range: len..len,
            reversed: false,
        })
    }
    fn marked_text_range(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.clone()
    }
    fn text_for_range(
        &mut self,
        r: Range<usize>,
        adj: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let u8r = utf16_range_to_utf8(&self.buffer, r.clone())?;
        *adj = Some(r);
        Some(self.buffer[u8r].to_owned())
    }
    fn replace_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        t: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = r.or_else(|| self.marked.take()).unwrap_or_else(|| {
            let l = utf16_len(&self.buffer);
            l..l
        });
        let u8r = utf16_range_to_utf8_clamped(&self.buffer, range);
        self.buffer.replace_range(u8r, t);
        self.marked = None;
        cx.notify();
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        t: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = r.or_else(|| self.marked.clone()).unwrap_or_else(|| {
            let l = utf16_len(&self.buffer);
            l..l
        });
        let u8r = utf16_range_to_utf8_clamped(&self.buffer, range.clone());
        self.buffer.replace_range(u8r, t);
        self.marked = Some(range.start..(range.start + utf16_len(t)));
        cx.notify();
    }
    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked = None;
    }
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        b: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(b)
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(0)
    }
}

#[sprite_ui::test]
fn t4_scenario_2_input_focus_and_surrogate_ime_buffers() {
    let mut app = TestApp::new();
    let win = app.open_window(size(px(400.0), px(200.0)), |_, cx| {
        cx.new(|cx| EditorPane {
            focus: cx.focus_handle().tab_stop(true),
            buffer: "a😀".to_owned(),
            marked: None,
        })
    });
    win.draw();

    let mut scope = KeyTextScope::default();
    scope.enter();
    scope.arm(Some("n".to_owned()));
    assert!(!scope.is_fallback("に", false));
    scope.exit();

    let entity = win.root_entity::<EditorPane>();
    let mut ime = ElementInputHandler::new(Bounds::default(), entity.clone());
    win.update(|window, cx| {
        ime.replace_and_mark_text_in_range(None, "日本", None, window, cx);
        assert_eq!(ime.marked_text_range(window, cx), Some(3..5));
        ime.replace_text_in_range(None, "語é", window, cx);
        ime.unmark_text(window, cx);
    });
    assert_eq!(app.read_entity(&entity, |e, _| e.buffer.clone()), "a😀語é");
}
"""

_T4_SCENARIO_3_SRC = r"""
use sprite_ui::{
    AppContext, Context, IntoElement, ParentElement, Render, Styled, TestApp,
    VirtualListScrollHandle, Window, div, point, px, size, virtual_list,
};
use std::cell::Cell;
use std::rc::Rc;

struct BigList {
    handle: VirtualListScrollHandle,
    renders: Rc<Cell<usize>>,
    last_range: Rc<Cell<(usize, usize)>>,
    theme_rev: usize,
}

impl Render for BigList {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        let lr = Rc::clone(&self.last_range);
        virtual_list(
            "big-100k",
            100_000,
            move |range, _w, _cx| {
                lr.set((range.start, range.end));
                range
                    .map(|idx| div().h(px(24.0)).child(format!("Row #{idx}")))
                    .collect::<Vec<_>>()
            },
        )
        .track_scroll(self.handle.clone())
        .w(px(400.0))
        .h(px(240.0))
    }
}

#[sprite_ui::test]
fn t4_scenario_3_virtual_list_100k_and_view_cache() {
    let mut app = TestApp::new();
    let renders = Rc::new(Cell::new(0_usize));
    let last_range = Rc::new(Cell::new((0, 0)));
    let handle = VirtualListScrollHandle::new();

    let win = app.open_window(size(px(400.0), px(240.0)), |_, cx| {
        cx.new(|_| BigList {
            handle: handle.clone(),
            renders: Rc::clone(&renders),
            last_range: Rc::clone(&last_range),
            theme_rev: 0,
        })
    });

    win.draw();
    let (s0, e0) = last_range.get();
    assert_eq!(s0, 0);
    assert!(e0 > 0 && e0 <= 25);
    assert_eq!(renders.get(), 1);

    // Unchanged frame hits view cache.
    win.draw();
    assert_eq!(renders.get(), 1);

    // Scroll deep into 100k rows: O(visible) slice only.
    handle.set_offset(point(px(0.0), px(-24.0 * 50_000.0)));
    win.draw();
    let (s1, e1) = last_range.get();
    assert!(s1 >= 49_990 && e1 <= 50_030);
    assert!((e1 - s1) <= 25);

    // Notify invalidates view cache.
    win.update_root(|v: &mut BigList, _, cx| {
        v.theme_rev += 1;
        cx.notify();
    });
    win.draw();
    assert!(renders.get() >= 2);
}
"""


def _t4_scenario_1(ctx: E2EContext) -> CaseOutcome:
    missing = _check_required_modules(
        ctx,
        (*_F5_MODULES, "retained", "testing"),
        "Scenario 1 (layout/retained/testing)",
    )
    if missing is not None:
        return missing
    return _run_batch_test(
        ctx,
        "t4_s1",
        "t4_scenario_1_standalone_consumer_lifecycle",
        _T4_SCENARIO_1_SRC,
        features=("test-support",),
    )


def _t4_scenario_2(ctx: E2EContext) -> CaseOutcome:
    missing = _check_required_modules(
        ctx,
        (*_F5_MODULES, "testing"),
        "Scenario 2 (input/focus/layout/testing)",
    )
    if missing is not None:
        return missing
    return _run_batch_test(
        ctx,
        "t4_s2",
        "t4_scenario_2_input_focus_and_surrogate_ime_buffers",
        _T4_SCENARIO_2_SRC,
        features=("test-support",),
    )


def _t4_scenario_3(ctx: E2EContext) -> CaseOutcome:
    missing = _check_required_modules(
        ctx,
        (*_F5_MODULES, "testing"),
        "Scenario 3 (virtual_list/view-cache/testing)",
    )
    if missing is not None:
        return missing
    return _run_batch_test(
        ctx,
        "t4_s3",
        "t4_scenario_3_virtual_list_100k_and_view_cache",
        _T4_SCENARIO_3_SRC,
        features=("test-support",),
    )


# ---------------------------------------------------------------------------
# Suite Registration (>= 80 E2ECase entries across F1..F7, Tiers 1..4)
# ---------------------------------------------------------------------------


def register_cases(registry: CaseRegistry) -> None:
    cases: List[E2ECase] = [
        # --- Tier 1: F1 (m0) ---
        E2ECase(
            id="T1-F01-01",
            feature="F1",
            tier=1,
            min_phase="m0",
            description="Worktree branch feat/sprite-gpui, workspace members, and untouched master baseline",
            tags=("m0", "worktree", "scaffolding"),
            fn=_t1_f01_01_worktree_branch_and_members,
        ),
        E2ECase(
            id="T1-F01-02",
            feature="F1",
            tier=1,
            min_phase="m0",
            description="Dual license MIT OR Apache-2.0, edition 2024, rust-version 1.98.1, and workspace lints",
            tags=("m0", "license", "lints"),
            fn=_t1_f01_02_license_edition_and_lints,
        ),
        E2ECase(
            id="T1-F01-03",
            feature="F1",
            tier=1,
            min_phase="m0",
            description="Zero-Sprite-dependency invariant in Cargo.toml and sprite-ui unit test",
            tags=("m0", "boundary", "cargo"),
            fn=_t1_f01_03_zero_sprite_dep_invariant,
        ),
        E2ECase(
            id="T1-F01-04",
            feature="F1",
            tier=1,
            min_phase="m0",
            description="cargo clippy -D warnings and cargo fmt --check clean for sprite-ui and macros",
            tags=("m0", "clippy", "fmt"),
            fn=_t1_f01_04_clippy_and_fmt_clean,
        ),
        E2ECase(
            id="T1-F01-05",
            feature="F1",
            tier=1,
            min_phase="m0",
            description="No Tokio/smol/wgpu/naga dependencies and zero unsafe impl Send/Sync in sprite-ui",
            tags=("m0", "policy", "safety"),
            fn=_t1_f01_05_no_tokio_naga_or_unsafe_send_sync,
        ),
        # --- Tier 2: F1 (m0) ---
        E2ECase(
            id="T2-F01-01",
            feature="F1",
            tier=2,
            min_phase="m0",
            description="clippy.toml present in sprite-ui and sprite-ui-macros with isolated macro dependencies",
            tags=("m0", "boundary", "clippy"),
            fn=_t2_f01_01_clippy_toml_and_macros_isolation,
        ),
        E2ECase(
            id="T2-F01-02",
            feature="F1",
            tier=2,
            min_phase="m0",
            description="Compile-fail: #[sprite_ui::test(...)] rejects unexpected macro arguments",
            tags=("m0", "compile-fail", "macro"),
            fn=_t2_f01_02_macro_rejects_arguments_compile_fail,
        ),
        E2ECase(
            id="T2-F01-03",
            feature="F1",
            tier=2,
            min_phase="m0",
            description="Compile-fail: #[sprite_ui::test] rejects non-function items",
            tags=("m0", "compile-fail", "macro"),
            fn=_t2_f01_03_macro_rejects_non_function_compile_fail,
        ),
        E2ECase(
            id="T2-F01-04",
            feature="F1",
            tier=2,
            min_phase="m0",
            description="Compile-fail: test-support items inaccessible to external consumer without feature",
            tags=("m0", "compile-fail", "feature-gate"),
            fn=_t2_f01_04_test_support_gated_without_feature_compile_fail,
        ),
        E2ECase(
            id="T2-F01-05",
            feature="F1",
            tier=2,
            min_phase="m0",
            description="Offline cargo metadata --locked --offline confirms Cargo.lock sync and crate metadata",
            tags=("m0", "offline", "lockfile"),
            fn=_t2_f01_05_offline_cargo_metadata_lockfile_sync,
        ),
        # --- Tier 1: F2 (m1) ---
        E2ECase(
            id="T1-F02-01",
            feature="F2",
            tier=1,
            min_phase="m1",
            description="64-bit generational handles layout (8B, align 8) and bytemuck Pod round-trip",
            tags=("m1", "ids", "repr-c"),
            fn=_t1_f02_01,
        ),
        E2ECase(
            id="T1-F02-02",
            feature="F2",
            tier=1,
            min_phase="m1",
            description="HandleTable and SlotAllocator insert/get/mut/remove/iter/free lifecycle",
            tags=("m1", "ids", "arena"),
            fn=_t1_f02_02,
        ),
        E2ECase(
            id="T1-F02-03",
            feature="F2",
            tier=1,
            min_phase="m1",
            description="Geometry primitives centering, containment, intersection, union, and pixel snapping",
            tags=("m1", "geometry", "snapping"),
            fn=_t1_f02_03,
        ),
        E2ECase(
            id="T1-F02-04",
            feature="F2",
            tier=1,
            min_phase="m1",
            description="Color conversions (Rgba/Hsla), linear gradients, and PaintQuad helpers",
            tags=("m1", "color", "quad"),
            fn=_t1_f02_04,
        ),
        E2ECase(
            id="T1-F02-05",
            feature="F2",
            tier=1,
            min_phase="m1",
            description="SharedString static, String, Arc<str> equality, ordering, and hashing",
            tags=("m1", "shared-string"),
            fn=_t1_f02_05,
        ),
        # --- Tier 2: F2 (m1) ---
        E2ECase(
            id="T2-F02-01",
            feature="F2",
            tier=2,
            min_phase="m1",
            description="Zero-generation invalid handle rejection (0u64 and non-zero slot with gen=0)",
            tags=("m1", "ids", "boundary"),
            fn=_t2_f02_01,
        ),
        E2ECase(
            id="T2-F02-02",
            feature="F2",
            tier=2,
            min_phase="m1",
            description="Stale handle lookup/mutation/removal, clear() invalidation, and u32::MAX gen check",
            tags=("m1", "ids", "aba"),
            fn=_t2_f02_02,
        ),
        E2ECase(
            id="T2-F02-03",
            feature="F2",
            tier=2,
            min_phase="m1",
            description="Empty/negative/disjoint Bounds, corner radius clamping, and NaN/zero scale snapping",
            tags=("m1", "geometry", "boundary"),
            fn=_t2_f02_03,
        ),
        E2ECase(
            id="T2-F02-04",
            feature="F2",
            tier=2,
            min_phase="m1",
            description="Color transparency/opacity boundaries and malformed hex/pixel unit rejections",
            tags=("m1", "color", "boundary"),
            fn=_t2_f02_04,
        ),
        E2ECase(
            id="T2-F02-05",
            feature="F2",
            tier=2,
            min_phase="m1",
            description="Compile-fail: distinct 64-bit handle types cannot be mixed across HandleTables",
            tags=("m1", "compile-fail", "type-safety"),
            fn=_t2_f02_05_compile_fail_handle_type_safety,
        ),
        # --- Tier 1: F3 (m1) ---
        E2ECase(
            id="T1-F03-01",
            feature="F3",
            tier=1,
            min_phase="m1",
            description="Entity<T>/WeakEntity<T> creation, read/update, observe, and observe_release",
            tags=("m1", "entity", "reactive"),
            fn=_t1_f03_01,
        ),
        E2ECase(
            id="T1-F03-02",
            feature="F3",
            tier=1,
            min_phase="m1",
            description="EventEmitter<E>, App::subscribe, Subscription::join, and RAII drop cleanup",
            tags=("m1", "events", "subscription"),
            fn=_t1_f03_02,
        ),
        E2ECase(
            id="T1-F03-03",
            feature="F3",
            tier=1,
            min_phase="m1",
            description="Global singleton lifecycle, update_global lease, observe_global, and remove_global",
            tags=("m1", "global", "reactive"),
            fn=_t1_f03_03,
        ),
        E2ECase(
            id="T1-F03-04",
            feature="F3",
            tier=1,
            min_phase="m1",
            description="App::open_url and try_open_url permit http:// and https:// URLs",
            tags=("m1", "open_url", "security"),
            fn=_t1_f03_04,
        ),
        E2ECase(
            id="T1-F03-05",
            feature="F3",
            tier=1,
            min_phase="m1",
            description="Foreground/Background executors, Task::ready, Timer::after, and TestDispatcher clock",
            tags=("m1", "async", "executor"),
            fn=_t1_f03_05,
        ),
        # --- Tier 2: F3 (m1) ---
        E2ECase(
            id="T2-F03-01",
            feature="F3",
            tier=2,
            min_phase="m1",
            description="App::try_open_url rejects file://, javascript:, data:, ftp://, empty, and control/unicode whitespace",
            tags=("m1", "open_url", "security", "negative"),
            fn=_t2_f03_01,
        ),
        E2ECase(
            id="T2-F03-02",
            feature="F3",
            tier=2,
            min_phase="m1",
            description="Task<T> drop-cancellation prevents completion and block_with_timeout(0) returns Err",
            tags=("m1", "async", "cancellation"),
            fn=_t2_f03_02,
        ),
        E2ECase(
            id="T2-F03-03",
            feature="F3",
            tier=2,
            min_phase="m1",
            description="Released WeakEntity returns EntityReleased and re-entrant borrow returns EntityAlreadyBorrowed",
            tags=("m1", "entity", "reentrancy"),
            fn=_t2_f03_03,
        ),
        E2ECase(
            id="T2-F03-04",
            feature="F3",
            tier=2,
            min_phase="m1",
            description="TestDispatcher cross-thread wakeup (lost-wakeup regression) and deprioritized TaskLabel",
            tags=("m1", "executor", "concurrency"),
            fn=_t2_f03_04,
        ),
        E2ECase(
            id="T2-F03-05",
            feature="F3",
            tier=2,
            min_phase="m1",
            description="Compile-fail: Context::emit requires EventEmitter<E> implementation",
            tags=("m1", "compile-fail", "events"),
            fn=_t2_f03_05_compile_fail_event_emitter_bound,
        ),
        # --- Tier 1: F4 (m1) ---
        E2ECase(
            id="T1-F04-01",
            feature="F4",
            tier=1,
            min_phase="m1",
            description="FocusHandle focus_with_events, blur_with_events, on_focus, on_blur, and on_focus_out",
            tags=("m1", "focus", "events"),
            fn=_t1_f04_01,
        ),
        E2ECase(
            id="T1-F04-02",
            feature="F4",
            tier=1,
            min_phase="m1",
            description="Keystroke::parse and Modifiers bitflag algebra",
            tags=("m1", "input", "keystroke"),
            fn=_t1_f04_02,
        ),
        E2ECase(
            id="T1-F04-03",
            feature="F4",
            tier=1,
            min_phase="m1",
            description="KeyTextScope disambiguates unchanged key fallback from IME/range replacement",
            tags=("m1", "ime", "key-text-scope"),
            fn=_t1_f04_03,
        ),
        E2ECase(
            id="T1-F04-04",
            feature="F4",
            tier=1,
            min_phase="m1",
            description="ElementInputHandler IME marked text, text_for_range, replace_from_key, and unmark",
            tags=("m1", "ime", "handler"),
            fn=_t1_f04_04,
        ),
        E2ECase(
            id="T1-F04-05",
            feature="F4",
            tier=1,
            min_phase="m1",
            description="Surrogate-pair-safe UTF-16 <-> UTF-8 offset/range conversion helpers",
            tags=("m1", "ime", "utf16"),
            fn=_t1_f04_05,
        ),
        # --- Tier 2: F4 (m1) ---
        E2ECase(
            id="T2-F04-01",
            feature="F4",
            tier=2,
            min_phase="m1",
            description="Mid-surrogate UTF-16 split returns None, checked_utf16_range guards overflow, clamped snaps safely",
            tags=("m1", "utf16", "surrogate", "boundary"),
            fn=_t2_f04_01,
        ),
        E2ECase(
            id="T2-F04-02",
            feature="F4",
            tier=2,
            min_phase="m1",
            description="Malformed Keystroke strings rejected and shifted punctuation clears modifiers.shift",
            tags=("m1", "keystroke", "negative"),
            fn=_t2_f04_02,
        ),
        E2ECase(
            id="T2-F04-03",
            feature="F4",
            tier=2,
            min_phase="m1",
            description="FocusHandle ABA reclamation and window deactivation focus_out blur",
            tags=("m1", "focus", "aba"),
            fn=_t2_f04_03,
        ),
        E2ECase(
            id="T2-F04-04",
            feature="F4",
            tier=2,
            min_phase="m1",
            description="ScrollDelta::coalesce directional rules, dragging() left-button check, and try_drag mismatch",
            tags=("m1", "input", "boundary"),
            fn=_t2_f04_04,
        ),
        E2ECase(
            id="T2-F04-05",
            feature="F4",
            tier=2,
            min_phase="m1",
            description="Nested KeyTextScope invalidation prevents re-arming outer key scope until exit",
            tags=("m1", "ime", "key-text-scope", "boundary"),
            fn=_t2_f04_05,
        ),
        # --- Tier 1: F5 (m1) ---
        E2ECase(
            id="T1-F05-01",
            feature="F5",
            tier=1,
            min_phase="m1",
            description="div() and Styled flexbox layout computes accurate child quad bounds via taffy",
            tags=("m1", "layout", "taffy"),
            fn=lambda ctx: _f5_case(ctx, "f5_t1_flex_layout_non_overlapping"),
        ),
        E2ECase(
            id="T1-F05-02",
            feature="F5",
            tier=1,
            min_phase="m1",
            description="Styled padding, border, corner radius, and background utility methods",
            tags=("m1", "style", "div"),
            fn=lambda ctx: _f5_case(ctx, "f5_t1_styled_spacing_border_radius_bg"),
        ),
        E2ECase(
            id="T1-F05-03",
            feature="F5",
            tier=1,
            min_phase="m1",
            description="Text element layout and painting within container bounds",
            tags=("m1", "text", "elements"),
            fn=lambda ctx: _f5_case(ctx, "f5_t1_text_element_paints_in_bounds"),
        ),
        E2ECase(
            id="T1-F05-04",
            feature="F5",
            tier=1,
            min_phase="m1",
            description="Canvas element and PathBuilder emit PathPrimitive commands",
            tags=("m1", "canvas", "path"),
            fn=lambda ctx: _f5_case(ctx, "f5_t1_canvas_and_path_builder"),
        ),
        E2ECase(
            id="T1-F05-05",
            feature="F5",
            tier=1,
            min_phase="m1",
            description="VirtualList and VirtualListScrollHandle render visible slice only",
            tags=("m1", "virtual-list", "scroll"),
            fn=lambda ctx: _f5_case(ctx, "f5_t1_virtual_list_renders_visible_slice_only"),
        ),
        # --- Tier 2: F5 (m1) ---
        E2ECase(
            id="T2-F05-01",
            feature="F5",
            tier=2,
            min_phase="m1",
            description="Context-keyed view cache reuses unchanged render and invalidates on notify/scale",
            tags=("m1", "view-cache", "invalidation"),
            fn=lambda ctx: _f5_case(ctx, "f5_t2_view_cache_hit_and_invalidation"),
        ),
        E2ECase(
            id="T2-F05-02",
            feature="F5",
            tier=2,
            min_phase="m1",
            description="overflow_hidden clips oversized children and zero-sized elements do not panic",
            tags=("m1", "layout", "clip", "boundary"),
            fn=lambda ctx: _f5_case(ctx, "f5_t2_overflow_hidden_clipping_and_zero_size"),
        ),
        E2ECase(
            id="T2-F05-03",
            feature="F5",
            tier=2,
            min_phase="m1",
            description="VirtualList handles 0 items, 1 item, negative offset, and clamped end offset safely",
            tags=("m1", "virtual-list", "boundary"),
            fn=lambda ctx: _f5_case(ctx, "f5_t2_virtual_list_zero_one_and_clamped_scroll"),
        ),
        E2ECase(
            id="T2-F05-04",
            feature="F5",
            tier=2,
            min_phase="m1",
            description="StyleRefinement and Div::style() expose mutable style configuration",
            tags=("m1", "style", "boundary"),
            fn=lambda ctx: _f5_case(ctx, "f5_t2_style_refinement_merge_and_div_style"),
        ),
        E2ECase(
            id="T2-F05-05",
            feature="F5",
            tier=2,
            min_phase="m1",
            description="PathBuilder handles empty/degenerate paths without panicking",
            tags=("m1", "path", "boundary"),
            fn=lambda ctx: _f5_case(ctx, "f5_t2_path_builder_empty_and_degenerate"),
        ),
        # --- Tier 1: F6 (m1) ---
        E2ECase(
            id="T1-F06-01",
            feature="F6",
            tier=1,
            min_phase="m1",
            description="GridCellInstance (32B) and GridDecorationInstance (24B) Pod layouts and constants",
            tags=("m1", "retained", "repr-c"),
            fn=lambda ctx: _run_batch_test(
                ctx,
                "f06_gpu_core",
                "f6_t1_grid_instance_layouts_and_bytemuck",
                _F6_GPU_CORE_SRC,
                extra_deps={"bytemuck": '"1.25"'},
            ),
        ),
        E2ECase(
            id="T1-F06-02",
            feature="F6",
            tier=1,
            min_phase="m1",
            description="VramBudget atomic reserve/release and RetirementRing frame-deferred reclamation",
            tags=("m1", "vram-budget", "retirement"),
            fn=lambda ctx: _run_batch_test(
                ctx,
                "f06_gpu_core",
                "f6_t1_vram_budget_and_retirement_ring",
                _F6_GPU_CORE_SRC,
                extra_deps={"bytemuck": '"1.25"'},
            ),
        ),
        E2ECase(
            id="T1-F06-03",
            feature="F6",
            tier=1,
            min_phase="m1",
            description="RetainedGrid O(rows) row-indirected scroll, sync_row_tokens, and dirty-row bitset tracking",
            tags=("m1", "retained-grid", "dirty-bitset"),
            fn=lambda ctx: _f6_retained_case(ctx, "f6_t1_retained_grid_row_indirection_and_dirty_bitset"),
        ),
        E2ECase(
            id="T1-F06-04",
            feature="F6",
            tier=1,
            min_phase="m1",
            description="MutableTexture create_rgba, update_region, and TexturePlacement layer bands",
            tags=("m1", "mutable-texture", "layers"),
            fn=lambda ctx: _f6_retained_case(ctx, "f6_t1_mutable_texture_and_placements"),
        ),
        E2ECase(
            id="T1-F06-05",
            feature="F6",
            tier=1,
            min_phase="m1",
            description="RetainedGrid overflow glyph clusters, decoration overlay list, and CellGlyphCache (primary/fallback/.notdef)",
            tags=("m1", "retained-grid", "decorations", "glyph-cache"),
            fn=lambda ctx: _f6_retained_case(ctx, "f6_t1_retained_grid_overflow_and_decorations"),
        ),
        # --- Tier 2: F6 (m1) ---
        E2ECase(
            id="T2-F06-01",
            feature="F6",
            tier=2,
            min_phase="m1",
            description="VramBudget refuses ceiling breach and usize::MAX overflow without mutating usage",
            tags=("m1", "vram-budget", "overflow", "security"),
            fn=lambda ctx: _run_batch_test(
                ctx,
                "f06_gpu_core",
                "f6_t2_vram_budget_overflow_and_ceiling_refusal",
                _F6_GPU_CORE_SRC,
                extra_deps={"bytemuck": '"1.25"'},
            ),
        ),
        E2ECase(
            id="T2-F06-02",
            feature="F6",
            tier=2,
            min_phase="m1",
            description="MutableTexture rejects zero dims, >16384 dims, checked_mul overflow, and short slices",
            tags=("m1", "mutable-texture", "security", "boundary"),
            fn=lambda ctx: _f6_retained_case(ctx, "f6_t2_mutable_texture_dimension_and_pixel_len_refusal"),
        ),
        E2ECase(
            id="T2-F06-03",
            feature="F6",
            tier=2,
            min_phase="m1",
            description="MutableTexture rejects OOB sub-regions and process-wide VRAM budget exhaustion",
            tags=("m1", "mutable-texture", "vram-budget", "boundary"),
            fn=lambda ctx: _f6_retained_case(ctx, "f6_t2_mutable_texture_region_oob_and_vram_ceiling"),
        ),
        E2ECase(
            id="T2-F06-04",
            feature="F6",
            tier=2,
            min_phase="m1",
            description="RetainedGrid handles 0x0 grid and out-of-range row writes safely",
            tags=("m1", "retained-grid", "boundary"),
            fn=lambda ctx: _f6_retained_case(ctx, "f6_t2_retained_grid_empty_and_oob_safety"),
        ),
        E2ECase(
            id="T2-F06-05",
            feature="F6",
            tier=2,
            min_phase="m1",
            description="MutableTexture drop defers reclamation through RetirementRing",
            tags=("m1", "mutable-texture", "retirement"),
            fn=lambda ctx: _f6_retained_case(ctx, "f6_t2_mutable_texture_drop_defers_vram_via_retirement"),
        ),
        # --- Tier 1: F7 (m1) ---
        E2ECase(
            id="T1-F07-01",
            feature="F7",
            tier=1,
            min_phase="m1",
            description="#[sprite_ui::test] macro executes and preserves attached attributes in external consumer crate",
            tags=("m1", "harness", "macro"),
            fn=_t1_f07_01,
        ),
        E2ECase(
            id="T1-F07-02",
            feature="F7",
            tier=1,
            min_phase="m1",
            description="ink_test_glyphs toggles deterministic non-empty glyph rasterization in TextSystem",
            tags=("m1", "harness", "glyphs"),
            fn=_t1_f07_02,
        ),
        E2ECase(
            id="T1-F07-03",
            feature="F7",
            tier=1,
            min_phase="m1",
            description="TestApp and VisualTestWindow draw views and record DrawnPrimitives with clip rects",
            tags=("m1", "harness", "test-app"),
            fn=lambda ctx: _f7_testing_case(ctx, "f7_t1_test_app_and_visual_test_window_primitives"),
        ),
        E2ECase(
            id="T1-F07-04",
            feature="F7",
            tier=1,
            min_phase="m1",
            description="VisualTestWindow::simulate_scale_factor rescales drawn primitives",
            tags=("m1", "harness", "scale-factor"),
            fn=lambda ctx: _f7_testing_case(ctx, "f7_t1_simulate_scale_factor_rescales_primitives"),
        ),
        E2ECase(
            id="T1-F07-05",
            feature="F7",
            tier=1,
            min_phase="m1",
            description="VisualTestWindow::simulate_should_terminate and live_texture_bytes inspection",
            tags=("m1", "harness", "terminate"),
            fn=lambda ctx: _f7_testing_case(ctx, "f7_t1_simulate_should_terminate_and_counters"),
        ),
        # --- Tier 2: F7 (m1) ---
        E2ECase(
            id="T2-F07-01",
            feature="F7",
            tier=2,
            min_phase="m1",
            description="Compile-fail: #[sprite_ui::test] rejects enum targets",
            tags=("m1", "compile-fail", "macro"),
            fn=_t2_f07_01_macro_compile_fail,
        ),
        E2ECase(
            id="T2-F07-02",
            feature="F7",
            tier=2,
            min_phase="m1",
            description="TestDispatcher advance_clock fires ordered timers and block_with_timeout(0) fails",
            tags=("m1", "harness", "clock", "boundary"),
            fn=_t2_f07_02,
        ),
        E2ECase(
            id="T2-F07-03",
            feature="F7",
            tier=2,
            min_phase="m1",
            description="VisualTestWindow repeated scale-factor transitions (2.0 -> 1.0 -> 3.0) remain consistent",
            tags=("m1", "harness", "scale-factor", "boundary"),
            fn=lambda ctx: _f7_testing_case(ctx, "f7_t2_scale_factor_transitions_and_close"),
        ),
        E2ECase(
            id="T2-F07-04",
            feature="F7",
            tier=2,
            min_phase="m1",
            description="TestGpu tracks live_texture_bytes and atlas_tile_count cleanly across draws",
            tags=("m1", "harness", "test-gpu"),
            fn=lambda ctx: _f7_testing_case(ctx, "f7_t2_test_gpu_texture_and_atlas_accounting"),
        ),
        E2ECase(
            id="T2-F07-05",
            feature="F7",
            tier=2,
            min_phase="m1",
            description="VisualTestWindow::ordered_regions reports composited region ordering",
            tags=("m1", "harness", "z-order"),
            fn=lambda ctx: _f7_testing_case(ctx, "f7_t2_ordered_regions_z_order"),
        ),
        # --- Tier 3: Cross-Feature Combinations (>= 7, covering F1..F7) ---
        E2ECase(
            id="T3-F01-01",
            feature="F1",
            tier=3,
            min_phase="m1",
            description="F1+F2: External consumer crate (no test-support) uses prelude, HandleTable, and Bounds",
            tags=("tier3", "F1+F2", "external-consumer"),
            fn=_t3_f01_01,
        ),
        E2ECase(
            id="T3-F02-01",
            feature="F2",
            tier=3,
            min_phase="m1",
            description="F2+F3: Generational EntityId/HandleTable lifecycle integrated with App entity release",
            tags=("tier3", "F2+F3", "aba", "entity"),
            fn=_t3_f02_01,
        ),
        E2ECase(
            id="T3-F03-01",
            feature="F3",
            tier=3,
            min_phase="m1",
            description="F3+F4: Reactive Entity/EventEmitter combined with FocusHandle, IME input, and focus-out",
            tags=("tier3", "F3+F4", "ime", "reactive"),
            fn=_t3_f03_01,
        ),
        E2ECase(
            id="T3-F03-02",
            feature="F3",
            tier=3,
            min_phase="m1",
            description="F2+F3+F4: Geometry bounds, Global scale, window resize observers, and Mouse/Scroll/Key events",
            tags=("tier3", "F2+F3+F4", "window", "events"),
            fn=_t3_f03_02,
        ),
        E2ECase(
            id="T3-F04-01",
            feature="F4",
            tier=3,
            min_phase="m1",
            description="F4+F5: Focus tracking on Div layout with key-down event propagation control",
            tags=("tier3", "F4+F5", "focus", "layout"),
            fn=_t3_f04_01,
        ),
        E2ECase(
            id="T3-F05-01",
            feature="F5",
            tier=3,
            min_phase="m1",
            description="F5+F6: Declarative Div chrome paired with RetainedGrid and MutableTexture placements",
            tags=("tier3", "F5+F6", "retained", "layout"),
            fn=_t3_f05_01,
        ),
        E2ECase(
            id="T3-F06-01",
            feature="F6",
            tier=3,
            min_phase="m1",
            description="F6+F7: RetainedGrid and MutableTexture rendered and inspected via TestApp/TestGpu",
            tags=("tier3", "F6+F7", "retained", "harness"),
            fn=_t3_f06_01,
        ),
        E2ECase(
            id="T3-F07-01",
            feature="F7",
            tier=3,
            min_phase="m1",
            description="F7+F3: TestApp Global state + simulate_should_terminate async Pending->Allowed flow",
            tags=("tier3", "F7+F3", "harness", "terminate"),
            fn=_t3_f07_01,
        ),
        # --- Tier 4: Real-World Application Scenarios (Scenarios 1..3) ---
        E2ECase(
            id="T4-F01-01",
            feature="F1",
            tier=4,
            min_phase="m1",
            description="Scenario 1: Standalone external consumer app with Global, Entity, Div layout, RetainedGrid & MutableTexture",
            tags=("tier4", "scenario1", "F1", "F2", "F3", "F5", "F6", "F7"),
            fn=_t4_scenario_1,
        ),
        E2ECase(
            id="T4-F04-01",
            feature="F4",
            tier=4,
            min_phase="m1",
            description="Scenario 2: Input, Focus & Unicode IME composition with surrogate-safe UTF-16/UTF-8 buffers",
            tags=("tier4", "scenario2", "F3", "F4", "F5", "F7"),
            fn=_t4_scenario_2,
        ),
        E2ECase(
            id="T4-F05-01",
            feature="F5",
            tier=4,
            min_phase="m1",
            description="Scenario 3: VirtualList 100k-row viewport scrolling & context-keyed view-cache stability",
            tags=("tier4", "scenario3", "F3", "F5", "F7"),
            fn=_t4_scenario_3,
        ),
    ]
    registry.extend(cases)
