import os
import platform
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
import tomllib

REPO = Path(__file__).resolve().parents[1]


class ReleaseSourceTests(unittest.TestCase):
    def setUp(self):
        try:
            system = platform.freedesktop_os_release()
        except OSError:
            system = {}
        if 'arch' not in (system.get('ID', '') + ' ' + system.get('ID_LIKE', '')).split():
            self.skipTest('actual makepkg retrieval requires an Arch Linux host')
        if not shutil.which('makepkg'):
            self.skipTest('actual makepkg retrieval requires makepkg')
        if os.geteuid() == 0:
            self.skipTest('makepkg refuses to run as root')
        directory = tempfile.TemporaryDirectory(prefix='sprite-release-source-')
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.upstream = self.root / 'Sprite.git'
        self.upstream.mkdir()
        self.git('init', '-q')
        self.git('config', 'user.name', 'Fixture')
        self.git('config', 'user.email', 'fixture@example.invalid')
        self.git('config', 'commit.gpgsign', 'false')
        self.git('config', 'tag.gpgsign', 'false')
        metadata = subprocess.run(
            ['bash', '-c', '. ./PKGBUILD; printf "%s" "$pkgver"'],
            cwd=REPO / 'packaging', capture_output=True, text=True, check=True, timeout=15,
        )
        self.release_version = metadata.stdout
        major, minor, patch = map(int, self.release_version.split('.'))
        self.later_version = f'{major}.{minor}.{patch + 1}'
        self.head_version = f'{major}.{minor}.{patch + 2}'
        self.manifest = self.upstream / 'Cargo.toml'
        self.manifest.write_text(f'[workspace.package]\nversion = "{self.release_version}"\n')
        self.git('add', 'Cargo.toml')
        self.git('commit', '-qm', 'released version')
        self.git('tag', f'v{self.release_version}')
        self.manifest.write_text(f'[workspace.package]\nversion = "{self.later_version}"\n')
        self.git('commit', '-qam', 'later HEAD')

    def git(self, *arguments):
        return subprocess.run(
            ['git', *arguments], cwd=self.upstream,
            capture_output=True, text=True, check=True, timeout=15,
        )

    def retrieve(self, version=None):
        packaging = self.root / 'packaging'
        packaging.mkdir()
        recipe = (REPO / 'packaging/PKGBUILD').read_text()
        recipe = recipe.replace(
            'url="https://github.com/HundredBillion/Sprite"',
            f'url="{self.upstream.with_suffix("").as_uri()}"',
        )
        if version is not None:
            recipe = recipe.replace(f'pkgver={self.release_version}\n', f'pkgver={version}\n')
        # Source selection uses the real recipe; preparation would fetch unrelated dependencies.
        recipe += '\nprepare() { :; }\nbuild() { :; }\ncheck() { :; }\npackage() { :; }\n'
        (packaging / 'PKGBUILD').write_text(recipe)
        config = self.root / 'makepkg.conf'
        shutil.copy('/etc/makepkg.conf', config)
        env = dict(os.environ, LC_ALL='C', **{
            name: str(packaging)
            for name in ('SRCDEST', 'PKGDEST', 'SRCPKGDEST', 'LOGDEST', 'BUILDDIR')
        })
        result = subprocess.run(
            ['makepkg', '--config', str(config), '--nobuild', '--nodeps',
             '--skippgpcheck', '--skipchecksums'],
            cwd=packaging, env=env, capture_output=True, text=True, timeout=30,
        )
        return packaging, result

    def test_fixed_package_label_retrieves_release_instead_of_later_head(self):
        packaging, result = self.retrieve()
        diagnostics = f'makepkg exit {result.returncode}\n{result.stdout}\n{result.stderr}'
        self.assertEqual(result.returncode, 0, diagnostics)
        metadata = subprocess.run(
            ['bash', '-c', '. ./PKGBUILD; printf "%s" "$pkgver"'],
            cwd=packaging, capture_output=True, text=True, check=True, timeout=15,
        )
        source_version = tomllib.loads((packaging / 'src/Sprite/Cargo.toml').read_text())['workspace']['package']['version']
        self.assertEqual(source_version, metadata.stdout, diagnostics)

    def test_missing_release_tag_refuses_retrieval_from_fresh_cache(self):
        self.git('tag', '-d', f'v{self.release_version}')
        _, result = self.retrieve()
        diagnostics = f'makepkg exit {result.returncode}\n{result.stdout}\n{result.stderr}'
        self.assertNotEqual(result.returncode, 0, diagnostics)
        self.assertIn(f'invalid reference: v{self.release_version}', result.stderr, diagnostics)

    def test_updated_package_label_selects_later_release_tag(self):
        self.git('tag', f'v{self.later_version}')
        self.manifest.write_text(f'[workspace.package]\nversion = "{self.head_version}"\n')
        self.git('commit', '-qam', 'HEAD after later release')
        packaging, result = self.retrieve(version=self.later_version)
        diagnostics = f'makepkg exit {result.returncode}\n{result.stdout}\n{result.stderr}'
        self.assertEqual(result.returncode, 0, diagnostics)
        source_version = tomllib.loads((packaging / 'src/Sprite/Cargo.toml').read_text())['workspace']['package']['version']
        self.assertEqual(source_version, self.later_version, diagnostics)


class LocalPackagingTests(unittest.TestCase):
    def checkout(self, root):
        (root / 'packaging').mkdir()
        shutil.copy(REPO / 'packaging/PKGBUILD.local', root / 'packaging/PKGBUILD.local')
        if (REPO / 'packaging/prepare.sh').exists():
            shutil.copy(REPO / 'packaging/prepare.sh', root / 'packaging/prepare.sh')
        (root / 'Cargo.toml').write_text('[workspace.package]\nversion = "0.2.3"\n')

    def test_local_recipe_version_follows_workspace_for_makepkg_and_update(self):
        with tempfile.TemporaryDirectory(prefix='sprite package ') as directory:
            root = Path(directory)
            self.checkout(root)
            for explicit_startdir in (False, True):
                env = dict(os.environ)
                if explicit_startdir:
                    env['startdir'] = str(root / 'packaging')
                else:
                    env.pop('startdir', None)
                result = subprocess.run(
                    ['bash', '-c', '. ./PKGBUILD.local; printf "%s" "$pkgver"'],
                    cwd=root / 'packaging', env=env, capture_output=True, text=True, check=True,
                )
                self.assertEqual(result.stdout, '0.2.3')

    def test_fresh_local_recipe_prepares_terminfo_before_packaging(self):
        with tempfile.TemporaryDirectory(prefix='sprite package ') as directory:
            root = Path(directory)
            self.checkout(root)
            tools = root / 'tools'
            tools.mkdir()
            zig = tools / 'zig'
            zig.write_text("#!/bin/sh\nset -eu\nmkdir -p target\ncat > target/gen-terminfo <<'GEN'\n#!/bin/sh\nprintf 'generated from pinned source\\n'\nGEN\nchmod +x target/gen-terminfo\n")
            zig.chmod(0o755)
            env = dict(os.environ, PATH=str(tools) + os.pathsep + os.environ['PATH'], startdir=str(root / 'packaging'))
            result = subprocess.run(['bash', '-c', '. ./PKGBUILD.local; prepare'], cwd=root / 'packaging', env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((root / 'target/ghostty.terminfo').read_text(), 'generated from pinned source\n')
            metadata = subprocess.run(['bash', '-c', '. ./PKGBUILD.local; printf "%s\\n" "${makedepends[@]}"'], cwd=root / 'packaging', env=env, capture_output=True, text=True, check=True)
            self.assertIn('zig', metadata.stdout.splitlines())


class MacosInstallTests(unittest.TestCase):
    def install(self, failure='', existing=True):
        directory = tempfile.TemporaryDirectory(prefix="sprite install ; '$ ")
        self.addCleanup(directory.cleanup)
        root = Path(directory.name)
        source = root / 'new.app'
        destination = root / 'Sprite.app'
        for app, content in ((source, 'new'), (destination, 'old')):
            (app / 'Contents/MacOS').mkdir(parents=True)
            (app / 'Contents/MacOS/sprite').write_text(content)
        link = root / 'sprite'
        link.symlink_to(destination / 'Contents/MacOS/sprite')
        if not existing:
            shutil.rmtree(destination)
        tools = root / 'tools'
        tools.mkdir()
        commands = {
            'ditto': '#!/bin/sh\nif [ "$FAILURE" = copy ]; then mkdir -p "$2"; exit 73; fi\nexec cp -R "$1" "$2"\n',
            'mv': '#!/bin/sh\ncase "$1" in */Sprite.app) [ "$FAILURE" != backup ] || exit 76;; */staged.app) [ "$FAILURE" != replace ] && [ "$FAILURE" != rollback ] || exit 74;; */previous.app) [ "$FAILURE" != rollback ] || exit 75;; esac\nexec /bin/mv "$@"\n',
        }
        for name, body in commands.items():
            tool = tools / name
            tool.write_text(body)
            tool.chmod(0o755)
        result = subprocess.run(
            ['/bin/sh', str(REPO / 'packaging/macos/install.sh'), str(source), str(destination)],
            env=dict(os.environ, PATH=str(tools) + os.pathsep + os.environ['PATH'], FAILURE=failure),
            capture_output=True, text=True,
        )
        return root, link, result

    def test_failed_staged_copy_keeps_working_bundle_and_cli(self):
        root, link, result = self.install('copy')
        self.assertEqual(result.returncode, 73, result.stderr)
        self.assertEqual(link.read_text(), 'old')
        self.assertEqual(sorted(p.name for p in root.iterdir()), ['Sprite.app', 'new.app', 'sprite', 'tools'])

    def test_failed_replacement_restores_working_bundle_and_cli(self):
        root, link, result = self.install('replace')
        self.assertEqual(result.returncode, 74, result.stderr)
        self.assertEqual(link.read_text(), 'old')
        self.assertFalse(list(root.glob('.sprite-install.*')))

    def test_failed_rollback_retains_and_reports_recoverable_old_bundle(self):
        root, link, result = self.install('rollback')
        self.assertNotEqual(result.returncode, 0)
        backups = list(root.glob('.sprite-install.*/previous.app/Contents/MacOS/sprite'))
        self.assertEqual(len(backups), 1, result.stderr)
        self.assertEqual(backups[0].read_text(), 'old')
        self.assertIn(str(backups[0].parents[2]), result.stderr)

    def test_success_replaces_bundle_and_keeps_one_cli_link(self):
        root, link, result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(link.is_symlink())
        self.assertEqual(link.read_text(), 'new')
        self.assertFalse(list(root.glob('.sprite-install.*')))

    def test_failed_backup_rename_keeps_working_bundle(self):
        root, link, result = self.install('backup')
        self.assertEqual(result.returncode, 76, result.stderr)
        self.assertEqual(link.read_text(), 'old')
        self.assertFalse(list(root.glob('.sprite-install.*')))

    def test_first_install_succeeds_without_previous_bundle(self):
        root, link, result = self.install(existing=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(link.read_text(), 'new')
        self.assertFalse(list(root.glob('.sprite-install.*')))


if __name__ == '__main__':
    unittest.main()
