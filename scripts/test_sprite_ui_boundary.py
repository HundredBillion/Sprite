"""Tests and negative controls for scripts/check_sprite_ui_boundary.py."""

from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

_ROOT = Path(__file__).resolve().parents[1]
if str(_ROOT) not in sys.path:
    sys.path.insert(0, str(_ROOT))

from scripts.check_sprite_ui_boundary import ROOT, check_boundary


def _write_clean_workspace(root: Path) -> None:
    (root / "Cargo.toml").write_text(
        '[workspace]\nmembers = ["crates/sprite-ui", "crates/sprite-ui-macros", "crates/sprite-app"]\n'
        "[workspace.dependencies]\n"
        "# Comments mentioning gpui must not trigger false positives.\n"
        'serde_json = { version = "=1.0.151", features = ["preserve_order"] }\n',
        encoding="utf-8",
    )
    for name, deps in (
        ("sprite-ui", "sprite-ui-macros = { workspace = true }\n"),
        ("sprite-ui-macros", 'proc-macro2 = "=1.0.107"\n'),
        ("sprite-app", "sprite-ui = { workspace = true }\n"),
    ):
        crate_dir = root / "crates" / name
        crate_dir.mkdir(parents=True, exist_ok=True)
        (crate_dir / "Cargo.toml").write_text(
            f'[package]\nname = "{name}"\nversion = "0.1.0"\n\n[dependencies]\n{deps}',
            encoding="utf-8",
        )


class SpriteUiBoundaryTests(unittest.TestCase):
    def test_repository_passes_boundary_check(self):
        self.assertEqual(check_boundary(ROOT), [])
        proc = subprocess.run(
            [sys.executable, str(ROOT / "scripts" / "check_sprite_ui_boundary.py")],
            cwd=ROOT,
            capture_output=True,
            text=True,
        )
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.assertIn("passed", proc.stdout)

    def test_sprite_ui_rejects_forbidden_app_term_pane_and_gpui_deps(self):
        for section in ("dependencies", "dev-dependencies", "target.'cfg(unix)'.dependencies"):
            for forbidden in ("sprite-term", "sprite-pane", "sprite-app", "gpui"):
                with self.subTest(section=section, forbidden=forbidden):
                    with tempfile.TemporaryDirectory() as tmp:
                        root = Path(tmp)
                        _write_clean_workspace(root)
                        (root / "crates" / "sprite-ui" / "Cargo.toml").write_text(
                            f'[package]\nname = "sprite-ui"\n\n[{section}]\n{forbidden} = {{ workspace = true }}\n',
                            encoding="utf-8",
                        )
                        violations = check_boundary(root)
                        self.assertTrue(violations, f"expected violation for {forbidden} in [{section}]")
                        self.assertIn(forbidden, violations[0])

    def test_sprite_ui_macros_rejects_upper_layer_and_sprite_ui_deps(self):
        for forbidden in ("sprite-term", "sprite-pane", "sprite-app", "sprite-ui", "gpui"):
            with self.subTest(forbidden=forbidden):
                with tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp)
                    _write_clean_workspace(root)
                    (root / "crates" / "sprite-ui-macros" / "Cargo.toml").write_text(
                        f'[package]\nname = "sprite-ui-macros"\n\n[dependencies]\n{forbidden} = {{ workspace = true }}\n',
                        encoding="utf-8",
                    )
                    violations = check_boundary(root)
                    self.assertTrue(violations)
                    self.assertIn(forbidden, violations[0])

    def test_rejects_gpui_workspace_dep_exclude_and_patch(self):
        cases = (
            (
                "workspace dependency",
                '[workspace]\nmembers = ["crates/sprite-ui"]\n[workspace.dependencies]\ngpui = "=0.2.2"\n',
            ),
            (
                "workspace exclude",
                '[workspace]\nmembers = ["crates/sprite-ui"]\nexclude = ["vendor/gpui"]\n',
            ),
            (
                "crates-io patch",
                '[workspace]\nmembers = ["crates/sprite-ui"]\n[patch.crates-io]\ngpui = { path = "vendor/gpui" }\n',
            ),
        )
        for label, manifest in cases:
            with self.subTest(case=label):
                with tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp)
                    _write_clean_workspace(root)
                    (root / "Cargo.toml").write_text(manifest, encoding="utf-8")
                    violations = check_boundary(root)
                    self.assertTrue(violations, f"expected violation for {label}")

    def test_rejects_renamed_gpui_crate_dep_and_legacy_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_clean_workspace(root)
            (root / "crates" / "sprite-app" / "Cargo.toml").write_text(
                '[package]\nname = "sprite-app"\n\n[dependencies]\nlegacy = { package = "gpui", version = "=0.2.2" }\n',
                encoding="utf-8",
            )
            violations = check_boundary(root)
            self.assertTrue(violations)
            self.assertIn("gpui", violations[0])

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_clean_workspace(root)
            (root / "vendor" / "gpui").mkdir(parents=True)
            (root / "patches").mkdir(parents=True)
            (root / "patches" / "gpui-0.2.2-test.patch").write_text("", encoding="utf-8")
            violations = check_boundary(root)
            self.assertEqual(len(violations), 2)


if __name__ == "__main__":
    unittest.main()
