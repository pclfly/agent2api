"""Offline unit + mock package-install checks; no server, SDK build, account DB or network."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).absolute().parents[1]
spec = importlib.util.spec_from_file_location('stage_sdk', ROOT / 'stage_sdk.py')
s = importlib.util.module_from_spec(spec)
spec.loader.exec_module(s)
FEED = ROOT / 'feed/agent2api'
ERROR = (s.Invalid, OSError)


def sha(b):
    return hashlib.sha256(b).hexdigest()


def elf(arch='aarch64', segment=1):
    # Non-runnable, structural header fixture only. There is deliberately no version string.
    data = bytearray(192)
    data[:7] = b'\x7fELF\x02\x01\x01'
    struct.pack_into('<HHIQQ', data, 16, 2, s.ARCH[arch], 1, 0x400080, 64)
    struct.pack_into('<HHH', data, 52, 64, 56, 1)
    struct.pack_into('<IIQQQQQQ', data, 64, segment, 5, 0, 0x400000, 0, len(data), len(data), 0x1000)
    return bytes(data)


def dirlink(link, other):
    # A harmless empty sibling inside the disposable fixture. No write is made through it.
    if os.name == 'nt':
        p = subprocess.run(['cmd.exe', '/d', '/c', 'mklink', '/J', str(link), str(other)], capture_output=True)
        if p.returncode:
            raise unittest.SkipTest('junction creation unavailable')
    else:
        link.symlink_to(other, target_is_directory=True)


class Packaging(unittest.TestCase):
    def setUp(self):
        # Extended-length prefix stays inside this test's local workbench directory.
        temp_parent = ('\\\\?\\' + str(ROOT)) if os.name == 'nt' and not str(ROOT).startswith('\\\\') else ROOT
        t = tempfile.TemporaryDirectory(dir=temp_parent, prefix='.check-')
        self.addCleanup(t.cleanup)
        self.root = Path(t.name)
        self.sdk = self.root / 'SDK'
        (self.sdk / 'package').mkdir(parents=True)
        (self.sdk / 'rules.mk').write_text('# mock\n')
        (self.sdk / '.config').write_text('CONFIG_ARCH="aarch64"\n')
        self.elf = self.root / 'server'
        self.elf.write_bytes(elf())
        self.record = self.root / 'record.json'
        self.release = dict(name='agent2api-server', version=s.VERSION, arch='aarch64', source_commit=s.SOURCE, sha256=sha(elf()))
        self.record.write_text(json.dumps(self.release))
        self.ui = self.root / 'ui'
        (self.ui / 'islands').mkdir(parents=True)
        self.web = {'index.html': b'<html>fixture</html>', 'login.html': b'<html>login</html>', 'islands/ui.js': b'/* UI fixture */'}
        self.lock = {}
        for k, v in self.web.items():
            (self.ui / k).write_bytes(v)
            self.lock[k] = (len(v), sha(v))
        # Keep the fixture's absolute path short on Windows; production SDK paths
        # are still checked by assembly_dest against the normal build_dir layout.
        self.build = self.sdk / 'build_dir/target-aarch64' / f'agent2api-{s.VERSION}'
        self.build.mkdir(parents=True)
        (self.build / '.pkgdir').mkdir()
        self.dest = self.build / '.pkgdir/agent2api'

    def stage(self):
        # Only the UI lock is substituted with 3 synthetic assets. A separate test
        # checks the unmodified production lock and optional exact UI acceptance.
        with mock.patch.object(s, 'load_ui_lock', return_value=self.lock):
            return s.prepare(self.sdk, self.elf, self.ui, self.record)

    def install(self, bundle):
        with mock.patch.object(s, 'load_ui_lock', return_value=self.lock):
            s.assemble(self.sdk, self.dest, s.VERSION, bundle)

    def test_production_ui_lock(self):
        entries = s.load_ui_lock(FEED)
        self.assertEqual(len(entries), 169)
        self.assertEqual(sum(size for size, _ in entries.values()), 14361877)

    def test_no_arch_independent_package(self):
        mk = (FEED / 'Makefile').read_text()
        self.assertIn('PKGARCH:=$(ARCH)', mk)
        self.assertNotRegex(mk, r'(?m)^\s*PKGARCH\s*[:?]?=\s*all')
        self.assertIn('USERID:=agent2api=65532:agent2api=65532', mk)
        self.assertIn('PKG_VERSION:=3.6.1', mk)

    def test_release_record_is_version_arch_and_commit_bound(self):
        for key in ('version', 'source_commit', 'arch', 'name', 'sha256'):
            with self.subTest(key=key):
                self.record.write_text(json.dumps(dict(self.release, **{key: 'wrong'})))
                with self.assertRaises(s.Invalid):
                    s.trusted_release(self.record, 'aarch64')

    def test_duplicate_record_key_rejected(self):
        self.record.write_text(self.record.read_text()[:-1] + ',"version":"3.6.1"}')
        with self.assertRaises(s.Invalid):
            s.trusted_release(self.record, 'aarch64')

    def test_hash_mismatch_no_staged_output(self):
        self.elf.write_bytes(elf() + s.VERSION.encode())
        with self.assertRaises(s.Invalid):
            self.stage()
        self.assertEqual(list((self.sdk / 'package').iterdir()), [])

    def test_elf_structures_for_both_arches(self):
        for arch in s.ARCH:
            b = elf(arch)
            s.validate_server(b, dict(arch=arch, sha256=sha(b)))

    def test_wrong_elf_machine_rejected_despite_matching_hash(self):
        b = elf('x86_64')
        with self.assertRaises(s.Invalid):
            s.validate_server(b, dict(arch='aarch64', sha256=sha(b)))

    def test_unacceptable_elf_type_or_incomplete_structure(self):
        for b in (b'test-input', elf(segment=2), elf(segment=3), elf(segment=0), elf()[:90]):
            with self.subTest(size=len(b)), self.assertRaises(s.Invalid):
                s.validate_server(b, dict(arch='aarch64', sha256=sha(b)))

    def test_missing_sdk_config_or_unsupported_arch(self):
        for cfg in ('', 'CONFIG_ARCH="arm"\n', 'CONFIG_ARCH="x86_64"\nCONFIG_ARCH="aarch64"\n'):
            (self.sdk / '.config').write_text(cfg)
            with self.assertRaises(s.Invalid):
                s.sdk_arch(self.sdk)

    def test_ui_missing_modified_and_extra_files(self):
        item = self.ui / 'index.html'
        for action in ('missing', 'changed', 'other'):
            item.write_bytes(self.web['index.html'])
            if action == 'missing':
                item.unlink()
            elif action == 'changed':
                item.write_bytes(b'x' * len(self.web['index.html']))
            else:
                (self.ui / 'other.js').write_bytes(b'fixture')
            with self.subTest(action=action), self.assertRaises(s.Invalid):
                s.verified_ui(self.ui, self.lock)

    def test_template_only_explicit_files(self):
        target = self.root / 'copy/feed/agent2api'
        shutil.copytree(FEED, target)
        (target / 'unexpected.fixture').write_text('not selected')
        with mock.patch.object(s, 'HERE', target.parents[1]), self.assertRaises(s.Invalid):
            self.stage()
        self.assertEqual(list((self.sdk / 'package').iterdir()), [])

    def test_staged_package_is_independent(self):
        b = self.stage()
        expected = set(s.TEMPLATES) | {'stage_sdk.py', 'prebuilt/agent2api-server', 'prebuilt/release.json'} | {'prebuilt/ui/' + p for p in self.web}
        actual = {p.relative_to(b).as_posix() for p in b.rglob('*') if p.is_file()}
        self.assertEqual(actual, expected)
        self.assertEqual((b / 'stage_sdk.py').read_bytes(), (ROOT / 'stage_sdk.py').read_bytes())
        self.assertEqual(json.loads((b / 'prebuilt/release.json').read_bytes()), self.release)
        self.assertIn(('AGENT2API_SERVER_SHA256:=' + self.release['sha256']).encode(), (b / 'Makefile').read_bytes())

    def test_refuse_existing_feed(self):
        (self.sdk / 'package/agent2api').mkdir()
        with self.assertRaises(FileExistsError):
            self.stage()
        self.assertFalse(any((self.sdk / 'package/agent2api').iterdir()))

    def test_package_install_layout_and_modes(self):
        b = self.stage()
        self.install(b)
        expected = {'usr/sbin/agent2api-server', 'etc/init.d/agent2api', 'etc/config/agent2api'} | {'usr/share/agent2api/ui/' + p for p in self.web}
        self.assertEqual({p.relative_to(self.dest).as_posix() for p in self.dest.rglob('*') if p.is_file()}, expected)
        self.assertEqual((self.dest / 'usr/sbin/agent2api-server').read_bytes(), elf())
        self.assertEqual((self.dest / 'etc/config/agent2api').read_bytes(), (FEED / s.CONFIG).read_bytes().replace(b'\r\n', b'\n'))
        if os.name == 'posix':
            for p in expected:
                mode = 0o600 if p.startswith('etc/config/') else 0o755 if p.startswith(('usr/sbin/', 'etc/init.d/')) else 0o644
                self.assertEqual(stat.S_IMODE((self.dest / p).stat().st_mode), mode)

    def test_repeat_install_refuses_overwrite(self):
        b = self.stage()
        self.install(b)
        with self.assertRaises(s.Invalid):
            self.install(b)
        self.assertEqual((self.dest / 'usr/sbin/agent2api-server').read_bytes(), elf())

    def test_assembly_rechecks_staged_elf(self):
        b = self.stage()
        (b / 'prebuilt/agent2api-server').write_bytes(elf() + b'x')
        with self.assertRaises(s.Invalid):
            self.install(b)
        self.assertFalse(self.dest.exists())

    def test_assembly_rechecks_staged_web(self):
        b = self.stage()
        (b / 'prebuilt/ui/login.html').write_bytes(b'changed')
        with self.assertRaises(s.Invalid):
            self.install(b)
        self.assertFalse(self.dest.exists())

    def test_no_foreign_file_in_constructed_package(self):
        self.dest.mkdir(parents=True)
        existing = self.dest / 'other'
        existing.write_text('preserve')
        with self.assertRaises(s.Invalid):
            s.assembly_dest(self.sdk, self.dest, 'aarch64')
        self.assertEqual(existing.read_text(), 'preserve')

    def test_dest_only_matching_build_dir(self):
        for dest in (self.root, self.sdk, self.sdk / 'bin/agent2api', self.build / '.pkgdir/another', self.dest / '..', self.root / 'unrelated'):
            with self.subTest(dest=dest.name), self.assertRaises(s.Invalid):
                s.assembly_dest(self.sdk, dest, 'aarch64')

    def test_reject_non_pkgdir_install_targets(self):
        for parent in ('ipkg-install', 'ipkg-aarch64_test', 'apk-aarch64_test'):
            target = self.build / parent / 'agent2api'
            target.parent.mkdir()
            with self.subTest(parent=parent), self.assertRaises(s.Invalid):
                s.assembly_dest(self.sdk, target, 'aarch64')

    def test_expected_pkgdir_install_target(self):
        self.assertEqual(s.assembly_dest(self.sdk, self.dest, 'aarch64'), self.dest)

    def test_source_directory_link_rejected(self):
        link = self.root / 'web-view'
        dirlink(link, self.ui)
        with self.assertRaises(s.Invalid):
            s.verified_ui(link, self.lock)

    def test_destination_directory_link_rejected(self):
        other = self.root / 'empty'; other.mkdir()
        # setUp creates the normal .pkgdir directory for most tests; remove it
        # first so Windows can create the junction at the exact path.
        shutil.rmtree(self.build / '.pkgdir')
        dirlink(self.build / '.pkgdir', other)
        with self.assertRaises(s.Invalid):
            s.assembly_dest(self.sdk, self.dest, 'aarch64')
        self.assertFalse(any(other.iterdir()))

    def test_existing_control_data_refused(self):
        d = self.dest / 'CONTROL'; d.mkdir(parents=True)
        (d / 'keep').write_text('fixture')
        with self.assertRaises(s.Invalid):
            s.assembly_dest(self.sdk, self.dest, 'aarch64')

    def test_genuine_cli_has_no_implicit_inputs(self):
        p = subprocess.run([sys.executable, '-I', '-B', str(ROOT / 'stage_sdk.py'), 'stage'], capture_output=True)
        self.assertNotEqual(p.returncode, 0)
        self.assertIn(b'--trusted-release', p.stderr)


class Init(unittest.TestCase):
    def run_case(self, case):
        sh = shutil.which('sh')
        if not sh:
            self.skipTest('POSIX sh required')
        with tempfile.TemporaryDirectory(dir=ROOT, prefix='.shell-') as work:
            p = subprocess.run([sh, (ROOT / 'tests/check-init.sh').as_posix(), (FEED / s.INIT).as_posix(), case],
                               cwd=work, capture_output=True, timeout=15)
            self.assertEqual(p.returncode, 0, (p.stdout + p.stderr).decode(errors='replace'))

    def test_shell_syntax(self):
        sh = shutil.which('sh')
        if not sh:
            self.skipTest('POSIX sh required')
        subprocess.run([sh, '-n', str(FEED / s.INIT)], check=True)

    def test_procd_loopback_defaults(self): self.run_case('loopback')
    def test_disabled_does_not_launch(self): self.run_case('disabled')
    def test_mock_nonroot_owner_and_mode(self): self.run_case('owner-good')
    def test_mock_wrong_owner_refused(self): self.run_case('owner-bad')
    def test_mock_exposed_directory_refused(self): self.run_case('mode-bad')
    def test_mock_root_identity_refused(self): self.run_case('root-id')
    def test_mock_nonloopback_requires_admin(self): self.run_case('remote-absent')
    def test_mock_insecure_secret_file_refused(self): self.run_case('secret-mode')
    def test_mock_literal_secret_and_panel_port(self): self.run_case('remote-ok')
    def test_mock_missing_mount_no_registration(self): self.run_case('mount-missing')


if __name__ == '__main__':
    unittest.main(verbosity=2)
