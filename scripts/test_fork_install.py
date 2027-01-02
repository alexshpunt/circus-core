import hashlib
import json
import os
import pathlib
import platform
import subprocess
import tarfile
import tempfile
import unittest

INSTALLER = pathlib.Path(__file__).parent.parent / 'distribution/fork-install.sh'
TARGET = {
    ('Linux', 'x86_64'): 'linux-x86_64',
    ('Darwin', 'arm64'): 'macos-aarch64',
    ('Darwin', 'x86_64'): 'macos-x86_64',
}.get((platform.system(), platform.machine()))
VERSION = '0.1.21-fork.18.2'
# A core that tells its version and keeps the arguments of an update.
CORE = '''#!/bin/sh
case "$1" in
  --version) echo 'circus {version}' ;;
  update) echo "$@" > "$(dirname "$0")/update-call" ;;
esac
'''


@unittest.skipUnless(TARGET, 'The installer has no build for this computer')
class ForkInstallTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = pathlib.Path(tmp.name)
        self.bin = self.root / 'home/.local/bin'
        self.core = self.bin / 'circus-core'
        self.former = self.bin / 'herdr-core'
        self.staged = self.bin / '.circus-core.staged'
        self.release = self.root / 'release'
        self.release.mkdir()
        program = self.root / 'herdr-core'
        program.write_text(CORE.format(version=VERSION))
        program.chmod(0o755)
        self.archive = self.release / f'herdr-core-{TARGET}.tar.gz'
        with tarfile.open(self.archive, 'w:gz') as tar:
            tar.add(program, 'herdr-core')
        self.publish(hashlib.sha256(self.archive.read_bytes()).hexdigest())

    def publish(self, checksum):
        targets = {
            'windows-x86_64': {'url': 'https://example.com/core.zip', 'sha256': '00'},
            TARGET: {'url': self.archive.as_uri(), 'sha256': checksum},
        }
        manifest = {'version': VERSION, 'generation': 1, 'targets': targets}
        (self.release / 'manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')

    def install(self):
        env = {'PATH': '/usr/bin:/bin', 'HOME': str(self.root / 'home'), 'HC_FORK_RELEASE_BASE': self.release.as_uri()}
        return subprocess.run(['sh', str(INSTALLER)], env=env, capture_output=True, text=True)

    def test_first_install_puts_the_core_and_its_short_name_in_place(self):
        done = self.install()
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn(f'circus {VERSION} installed', done.stdout)
        self.assertIn('to your PATH', done.stdout)
        self.assertEqual(subprocess.check_output([self.bin / 'circus', '--version'], text=True), f'circus {VERSION}\n')
        self.assertEqual(sorted(os.listdir(self.bin)), ['circus', 'circus-core'])

    def test_installed_core_updates_itself_from_the_download(self):
        self.bin.mkdir(parents=True)
        self.core.write_text(CORE.format(version='0.1.21-fork.17.1'))
        self.core.chmod(0o755)
        done = self.install()
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual((self.bin / 'update-call').read_text(), f'update --from {self.staged}\n')
        self.assertIn('fork.17.1', self.core.read_text())

    def test_core_from_before_the_name_updates_in_its_file(self):
        self.bin.mkdir(parents=True)
        self.former.write_text(CORE.format(version='0.1.21-fork.17.1'))
        self.former.chmod(0o755)
        done = self.install()
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual((self.bin / 'update-call').read_text(), f'update --from {self.staged}\n')
        self.assertFalse(self.core.exists())

    def test_herdr_core_stays_as_it_is(self):
        self.bin.mkdir(parents=True)
        theirs = '#!/bin/sh\n[ "$1" = --version ] && echo "hc 0.1.24"\n'  # fork-rename: keep
        self.former.write_text(theirs)
        self.former.chmod(0o755)
        done = self.install()
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(self.former.read_text(), theirs)
        self.assertEqual(subprocess.check_output([self.bin / 'circus', '--version'], text=True), f'circus {VERSION}\n')

    def test_release_with_the_program_under_its_own_name_installs(self):
        with tarfile.open(self.archive, 'w:gz') as tar:
            tar.add(self.root / 'herdr-core', 'circus-core')
        self.publish(hashlib.sha256(self.archive.read_bytes()).hexdigest())
        done = self.install()
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(sorted(os.listdir(self.bin)), ['circus', 'circus-core'])

    def test_damaged_download_installs_nothing(self):
        self.publish('0' * 64)
        done = self.install()
        self.assertEqual(done.returncode, 1)
        self.assertIn('checksum mismatch', done.stderr)
        self.assertFalse(self.core.exists())


if __name__ == '__main__':
    unittest.main()
