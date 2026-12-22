#!/usr/bin/env python3
"""Verify sprite-ui crate boundaries and ensure legacy GPUI never returns."""

from __future__ import annotations

import argparse
from pathlib import Path
import re
import sys
from typing import Any

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover - Python < 3.11 fallback
    tomllib = None

ROOT = Path(__file__).resolve().parents[1]

FORBIDDEN_UI_DEPS = frozenset({"sprite-term", "sprite-pane", "sprite-app", "gpui"})
FORBIDDEN_MACRO_DEPS = FORBIDDEN_UI_DEPS | frozenset({"sprite-ui"})


def _strip_toml_comment(line: str) -> str:
    in_single = False
    in_double = False
    escaped = False
    for idx, ch in enumerate(line):
        if escaped:
            escaped = False
            continue
        if ch == "\\" and in_double:
            escaped = True
            continue
        if ch == "'" and not in_double:
            in_single = not in_single
        elif ch == '"' and not in_single:
            in_double = not in_double
        elif ch == "#" and not in_single and not in_double:
            return line[:idx]
    return line


def _parse_toml_fallback(text: str) -> dict[str, Any]:
    """Minimal TOML parser for dependency/patch checks when tomllib is absent."""
    data: dict[str, Any] = {}
    current: dict[str, Any] = data
    lines = text.splitlines()
    idx = 0
    while idx < len(lines):
        raw = _strip_toml_comment(lines[idx]).strip()
        idx += 1
        if not raw:
            continue
        if raw.startswith("[") and raw.endswith("]"):
            header = raw[1:-1].strip()
            parts = _split_dotted_key(header)
            target = data
            for part in parts:
                target = target.setdefault(part, {})
            current = target
            continue
        if "=" not in raw:
            continue
        key_part, val_part = raw.split("=", 1)
        val_part = val_part.strip()
        while _unclosed_delimiters(val_part) > 0 and idx < len(lines):
            val_part += " " + _strip_toml_comment(lines[idx]).strip()
            idx += 1
        keys = _split_dotted_key(key_part.strip())
        target = current
        for part in keys[:-1]:
            target = target.setdefault(part, {})
        target[keys[-1]] = _parse_value(val_part)
    return data


def _split_dotted_key(expr: str) -> list[str]:
    parts: list[str] = []
    buf: list[str] = []
    quote: str | None = None
    for ch in expr:
        if quote:
            if ch == quote:
                quote = None
            else:
                buf.append(ch)
        elif ch in ('"', "'"):
            quote = ch
        elif ch == ".":
            part = "".join(buf).strip()
            if part:
                parts.append(part)
            buf = []
        else:
            buf.append(ch)
    tail = "".join(buf).strip()
    if tail:
        parts.append(tail)
    return parts


def _unclosed_delimiters(expr: str) -> int:
    depth = 0
    quote: str | None = None
    escaped = False
    for ch in expr:
        if escaped:
            escaped = False
            continue
        if ch == "\\" and quote == '"':
            escaped = True
            continue
        if quote:
            if ch == quote:
                quote = None
        elif ch in ('"', "'"):
            quote = ch
        elif ch in ("[", "{"):
            depth += 1
        elif ch in ("]", "}"):
            depth -= 1
    return depth


def _split_top_level(expr: str, sep: str = ",") -> list[str]:
    items: list[str] = []
    buf: list[str] = []
    depth = 0
    quote: str | None = None
    escaped = False
    for ch in expr:
        if escaped:
            buf.append(ch)
            escaped = False
            continue
        if ch == "\\" and quote == '"':
            buf.append(ch)
            escaped = True
            continue
        if quote:
            buf.append(ch)
            if ch == quote:
                quote = None
            continue
        if ch in ('"', "'"):
            quote = ch
            buf.append(ch)
        elif ch in ("[", "{"):
            depth += 1
            buf.append(ch)
        elif ch in ("]", "}"):
            depth -= 1
            buf.append(ch)
        elif ch == sep and depth == 0:
            item = "".join(buf).strip()
            if item:
                items.append(item)
            buf = []
        else:
            buf.append(ch)
    tail = "".join(buf).strip()
    if tail:
        items.append(tail)
    return items


def _parse_value(expr: str) -> Any:
    expr = expr.strip()
    if (expr.startswith('"') and expr.endswith('"')) or (
        expr.startswith("'") and expr.endswith("'")
    ):
        return expr[1:-1]
    if expr == "true":
        return True
    if expr == "false":
        return False
    if expr.startswith("[") and expr.endswith("]"):
        inner = expr[1:-1].strip()
        return [_parse_value(item) for item in _split_top_level(inner)] if inner else []
    if expr.startswith("{") and expr.endswith("}"):
        inner = expr[1:-1].strip()
        result: dict[str, Any] = {}
        if not inner:
            return result
        for entry in _split_top_level(inner):
            if "=" not in entry:
                continue
            k, v = entry.split("=", 1)
            keys = _split_dotted_key(k.strip())
            target = result
            for part in keys[:-1]:
                target = target.setdefault(part, {})
            target[keys[-1]] = _parse_value(v.strip())
        return result
    return expr


def load_toml(path: Path) -> dict[str, Any]:
    raw = path.read_text(encoding="utf-8")
    if tomllib is not None:
        return tomllib.loads(raw)
    return _parse_toml_fallback(raw)


def _iter_dep_tables(manifest: dict[str, Any]) -> list[tuple[str, dict[str, Any]]]:
    tables: list[tuple[str, dict[str, Any]]] = []
    for section in ("dependencies", "dev-dependencies", "build-dependencies"):
        table = manifest.get(section)
        if isinstance(table, dict):
            tables.append((section, table))
    target = manifest.get("target")
    if isinstance(target, dict):
        for cfg_name, cfg_table in target.items():
            if not isinstance(cfg_table, dict):
                continue
            for section in ("dependencies", "dev-dependencies", "build-dependencies"):
                table = cfg_table.get(section)
                if isinstance(table, dict):
                    tables.append((f"target.{cfg_name}.{section}", table))
    return tables


def _dep_package_name(key: str, spec: Any) -> str:
    if isinstance(spec, dict) and isinstance(spec.get("package"), str):
        return spec["package"]
    return key


def _is_vendor_gpui_path(value: Any) -> bool:
    if not isinstance(value, str):
        return False
    normalized = value.replace("\\", "/")
    return normalized == "vendor/gpui" or normalized.endswith("/vendor/gpui")


def check_boundary(root: Path) -> list[str]:
    violations: list[str] = []

    if (root / "vendor" / "gpui").exists():
        violations.append("legacy directory vendor/gpui still exists")

    patches_dir = root / "patches"
    if patches_dir.is_dir():
        legacy_patches = sorted(p.name for p in patches_dir.glob("gpui-0.2.2-*.patch"))
        if legacy_patches:
            violations.append(
                f"legacy GPUI patches still exist in patches/: {', '.join(legacy_patches)}"
            )

    root_manifest_path = root / "Cargo.toml"
    if not root_manifest_path.is_file():
        return violations + ["missing workspace Cargo.toml"]

    root_manifest = load_toml(root_manifest_path)
    workspace = root_manifest.get("workspace")
    if isinstance(workspace, dict):
        exclude = workspace.get("exclude")
        if isinstance(exclude, list):
            for entry in exclude:
                if _is_vendor_gpui_path(entry):
                    violations.append(
                        f"Cargo.toml [workspace].exclude still references {entry!r}"
                    )
        ws_deps = workspace.get("dependencies")
        if isinstance(ws_deps, dict):
            for key, spec in ws_deps.items():
                pkg = _dep_package_name(key, spec)
                if pkg == "gpui" or key == "gpui":
                    violations.append(
                        f"Cargo.toml [workspace.dependencies] declares forbidden gpui dependency ({key})"
                    )
                if isinstance(spec, dict) and _is_vendor_gpui_path(spec.get("path")):
                    violations.append(
                        f"Cargo.toml [workspace.dependencies].{key} points to vendor/gpui"
                    )

    patch_table = root_manifest.get("patch")
    if isinstance(patch_table, dict):
        for source_name, entries in patch_table.items():
            if not isinstance(entries, dict):
                continue
            for key, spec in entries.items():
                pkg = _dep_package_name(key, spec)
                if pkg == "gpui" or key == "gpui":
                    violations.append(
                        f"Cargo.toml [patch.{source_name}] declares forbidden gpui patch ({key})"
                    )
                if isinstance(spec, dict) and _is_vendor_gpui_path(spec.get("path")):
                    violations.append(
                        f"Cargo.toml [patch.{source_name}].{key} points to vendor/gpui"
                    )

    crates_dir = root / "crates"
    if crates_dir.is_dir():
        for manifest_path in sorted(crates_dir.glob("*/Cargo.toml")):
            rel = manifest_path.relative_to(root).as_posix()
            manifest = load_toml(manifest_path)
            crate_name = manifest.get("package", {}).get("name") or manifest_path.parent.name

            if crate_name == "sprite-ui":
                forbidden = FORBIDDEN_UI_DEPS
            elif crate_name == "sprite-ui-macros":
                forbidden = FORBIDDEN_MACRO_DEPS
            else:
                forbidden = frozenset({"gpui"})

            for section, deps in _iter_dep_tables(manifest):
                for key, spec in deps.items():
                    pkg = _dep_package_name(key, spec)
                    if pkg in forbidden or key in forbidden:
                        violations.append(
                            f"{rel} [{section}] declares forbidden dependency {pkg!r} (key {key!r})"
                        )
                    if isinstance(spec, dict) and _is_vendor_gpui_path(spec.get("path")):
                        violations.append(
                            f"{rel} [{section}].{key} points to vendor/gpui"
                        )

            crate_patch = manifest.get("patch")
            if isinstance(crate_patch, dict):
                for source_name, entries in crate_patch.items():
                    if not isinstance(entries, dict):
                        continue
                    for key, spec in entries.items():
                        pkg = _dep_package_name(key, spec)
                        if pkg == "gpui" or key == "gpui":
                            violations.append(
                                f"{rel} [patch.{source_name}] declares forbidden gpui patch ({key})"
                            )
                        if isinstance(spec, dict) and _is_vendor_gpui_path(spec.get("path")):
                            violations.append(
                                f"{rel} [patch.{source_name}].{key} points to vendor/gpui"
                            )

    return violations


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=ROOT)
    args = parser.parse_args()
    violations = check_boundary(args.root)
    if violations:
        for violation in violations:
            print(f"BOUNDARY VIOLATION: {violation}", file=sys.stderr)
        return 1
    print("sprite-ui boundary and GPUI-removal checks passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
