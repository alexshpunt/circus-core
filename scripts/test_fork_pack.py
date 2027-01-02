import hashlib
import pathlib
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile

SCRIPT = pathlib.Path(__file__).with_name('fork_pack.py')


class ForkPackTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = pathlib.Path(tmp.name)
        self.stage = self.root / 'stage'
        self.out = self.root / 'dist'

    def put(self, *names):
        for name in names:
            file = self.stage / name
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text(name)

    def pack(self, target):
        subprocess.run([sys.executable, str(SCRIPT), str(self.stage), target, str(self.out)], check=True)

    def check_checksum(self, archive):
        digest, name = (self.out / f'{archive}.sha256').read_text().split()
        self.assertEqual((digest, name), (hashlib.sha256((self.out / archive).read_bytes()).hexdigest(), archive))

    def test_windows_archives_have_the_program_under_their_own_name(self):
        self.put('herdr-core.exe', 'conpty/x64/OpenConsole.exe', 'THIRD-PARTY-NOTICES/herdr-core.txt')
        self.pack('windows-x86_64')
        for name in ('circus-core', 'herdr-core'):
            archive = f'{name}-windows-x86_64.zip'
            with zipfile.ZipFile(self.out / archive) as packed:
                self.assertEqual(sorted(packed.namelist()), sorted(
                    [f'{name}.exe', 'conpty/x64/OpenConsole.exe', f'THIRD-PARTY-NOTICES/{name}.txt']))
            self.check_checksum(archive)

    def test_linux_archives_keep_the_program_executable(self):
        self.put('herdr-core', 'LICENSE')
        (self.stage / 'herdr-core').chmod(0o755)
        self.pack('linux-x86_64')
        for name in ('circus-core', 'herdr-core'):
            archive = f'{name}-linux-x86_64.tar.gz'
            with tarfile.open(self.out / archive) as packed:
                self.assertEqual(sorted(packed.getnames()), sorted([name, 'LICENSE']))
                if sys.platform != 'win32':
                    self.assertEqual(packed.getmember(name).mode & 0o777, 0o755)
            self.check_checksum(archive)


if __name__ == '__main__':
    unittest.main()
