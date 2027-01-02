#!/usr/bin/env python3
"""Signs small files with the real Jsign. Key Vault and the login are stand-ins that sign with a key of the test.

On Windows, it also lets Windows check the result. Run it there only on a computer that is deleted afterwards, such as a
runner of GitHub: it makes the computer trust certificates of the test.
"""

import base64
import http.server
import json
import os
import pathlib
import struct
import subprocess
import sys
import tempfile
import threading
import unittest

ACTIONS = pathlib.Path(__file__).resolve().parent.parent / '.github/actions'
SCRIPT = b'Write-Output "hello"\n'


def program():
    """A program of Windows with one section that only returns."""
    header = b'MZ' + bytes(58) + struct.pack('<I', 64)
    coff = struct.pack('<4sHHIIIHH', b'PE\0\0', 0x8664, 1, 0, 0, 0, 240, 0x22)
    optional = struct.pack('<HBBIIIIIQIIHHHHHHIIIIHHQQQQII', 0x20B, 14, 0, 512, 0, 0, 4096, 4096, 0x140000000, 4096, 512,
                           6, 0, 0, 0, 6, 0, 0, 8192, 512, 0, 3, 0, 1 << 20, 4096, 1 << 20, 4096, 0, 16) + bytes(128)
    section = struct.pack('<8sIIIIIIHHI', b'.text', 1, 4096, 512, 512, 0, 0, 0, 0, 0x60000020)
    return (header + coff + optional + section).ljust(512, b'\0') + b'\xc3'.ljust(512, b'\0')


class Azure(http.server.BaseHTTPRequestHandler):
    """The answers of GitHub, of the login and of Key Vault, as their documentation shows them."""

    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path.startswith('/github'):
            return self.reply(200, {'value': 'proof'} if 'audience=api://AzureADTokenExchange' in self.path else {})
        if self.headers['Authorization'] != 'Bearer vault-token':
            return self.reply(401, {'error': {'code': 'Unauthorized', 'message': 'no token'}})
        self.reply(200, {'kid': f'{self.server.address}/keys/release/1', 'cer': self.server.der,
                         'policy': {'key_props': {'kty': 'RSA-HSM'}}})

    def do_POST(self):
        body = self.rfile.read(int(self.headers['Content-Length']))
        if self.path.startswith('/login'):
            if self.server.refuses or b'client_assertion=proof' not in body:
                return self.reply(401, {'error': 'invalid_client'})
            return self.reply(200, {'access_token': 'vault-token'})
        digest = base64.b64decode(json.loads(body)['value'])
        signature = subprocess.run(['openssl', 'pkeyutl', '-sign', '-inkey', self.server.key, '-pkeyopt', 'digest:sha256'],
                                   input=digest, capture_output=True, check=True).stdout
        self.server.signed += 1
        self.reply(200, {'kid': 'release', 'value': base64.urlsafe_b64encode(signature).decode().rstrip('=')})

    def log_message(self, *_):
        pass


class SigningTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = pathlib.Path(tmp.name)
        self.files = self.root / 'files'
        (self.files / 'inner').mkdir(parents=True)
        (self.files / 'inner/tool.exe').write_bytes(program())
        (self.files / 'install.ps1').write_bytes(SCRIPT)
        (self.files / 'readme.txt').write_bytes(b'text')

    def sign(self, identity='test', **env):
        output = self.root / 'output'
        output.write_text('')
        run = subprocess.run([sys.executable, str(ACTIONS / 'sign-windows/sign.py')], capture_output=True, text=True, env={
            **os.environ, 'SIGN_FILES': f'{self.files}\n', 'SIGN_IDENTITY': identity, 'GITHUB_OUTPUT': str(output), **env})
        self.log = run.stdout + run.stderr
        self.certificate = output.read_text().partition('\n')[2].rpartition('END_OF_PEM')[0]
        return run.returncode == 0

    def verify(self, trust=True):
        """What Windows says. Another system has no answer, so there the test ends here."""
        if sys.platform != 'win32':
            self.skipTest('only Windows checks signatures')
        run = subprocess.run(['pwsh', '-NoProfile', '-File', str(ACTIONS / 'verify-windows/verify.ps1')], capture_output=True, text=True, env={
            **os.environ, 'VERIFY_FILES': str(self.files), 'VERIFY_CERTIFICATE': self.certificate, 'VERIFY_TRUST': str(trust).lower()})
        self.log = run.stdout + run.stderr
        return run.returncode == 0

    def azure(self, **state):
        key, certificate = self.root / 'vault.key', self.root / 'vault.pem'
        subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:3072', '-nodes', '-subj', '/CN=Circus vault test', '-keyout', str(key),
                        '-addext', 'basicConstraints=critical,CA:FALSE', '-addext', 'extendedKeyUsage=critical,codeSigning', '-out', str(certificate)], check=True, capture_output=True)
        server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Azure)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        server.address = f'http://127.0.0.1:{server.server_port}'
        server.key, server.signed, server.refuses = str(key), 0, state.get('refuses', False)
        pem = certificate.read_text()
        server.der = ''.join(pem.split('-----')[2].split())
        threading.Thread(target=server.serve_forever, daemon=True).start()
        env = {'SIGN_CERTIFICATES': pem, 'SIGN_TENANT': 'tenant', 'SIGN_CLIENT': 'client', 'SIGN_VAULT': server.address, 'SIGN_KEY': 'release',
               'SIGN_LOGIN': f'{server.address}/login', 'ACTIONS_ID_TOKEN_REQUEST_URL': f'{server.address}/github?x=1', 'ACTIONS_ID_TOKEN_REQUEST_TOKEN': 'runner'}
        return server, env

    def test_programs_and_scripts_get_a_signature_and_other_files_stay(self):
        self.assertTrue(self.sign(), self.log)
        self.assertNotEqual((self.files / 'inner/tool.exe').read_bytes(), program())
        self.assertIn(b'# SIG # Begin', (self.files / 'install.ps1').read_bytes())
        self.assertEqual((self.files / 'readme.txt').read_bytes(), b'text')
        self.assertTrue(self.verify(), self.log)

    def test_a_signature_of_another_publisher_stays(self):
        self.assertTrue(self.sign(), self.log)
        before = (self.files / 'inner/tool.exe').read_bytes()
        (self.files / 'new.ps1').write_bytes(SCRIPT)
        self.assertTrue(self.sign(), self.log)
        self.assertEqual((self.files / 'inner/tool.exe').read_bytes(), before)

    def test_the_key_in_the_vault_signs(self):
        server, env = self.azure()
        self.assertTrue(self.sign('azure', **env), self.log)
        self.assertEqual(server.signed, 2)
        self.assertEqual(self.certificate.split(), env['SIGN_CERTIFICATES'].split())
        self.assertTrue(self.verify(), self.log)

    def test_a_refused_login_stops_the_release(self):
        _, env = self.azure(refuses=True)
        self.assertFalse(self.sign('azure', **env))
        self.assertEqual((self.files / 'inner/tool.exe').read_bytes(), program())

    def test_the_real_identity_without_its_settings_stops_the_release(self):
        self.assertFalse(self.sign('azure'))

    def test_a_signature_without_a_timestamp_stops_the_release(self):
        # Nothing listens on the port of discard.
        self.assertFalse(self.sign(SIGN_TIMESTAMPS='http://127.0.0.1:9/'))

    def test_nothing_to_sign_stops_the_release(self):
        self.assertTrue(self.sign(), self.log)
        self.assertFalse(self.sign())

    def test_a_file_that_changed_after_the_signature_stops_the_release(self):
        for name, position in (('inner/tool.exe', 513), ('install.ps1', 3)):
            with self.subTest(name):
                self.setUp()
                self.assertTrue(self.sign(), self.log)
                file = self.files / name
                data = bytearray(file.read_bytes())
                data[position] ^= 1
                file.write_bytes(data)
                self.assertFalse(self.verify())
                self.assertIn(file.name, self.log)

    def test_a_file_without_a_signature_stops_the_release(self):
        self.assertTrue(self.sign(), self.log)
        (self.files / 'late.ps1').write_bytes(SCRIPT)
        self.assertFalse(self.verify())
        self.assertIn('late.ps1', self.log)

    def test_another_publisher_stops_the_release(self):
        self.assertTrue(self.sign(), self.log)
        self.assertTrue(self.verify(), self.log)
        _, env = self.azure()
        self.certificate = env['SIGN_CERTIFICATES']
        self.assertFalse(self.verify())

    def test_a_certificate_that_windows_does_not_trust_stops_the_release(self):
        self.assertTrue(self.sign(), self.log)
        self.assertFalse(self.verify(trust=False))


if __name__ == '__main__':
    unittest.main()
