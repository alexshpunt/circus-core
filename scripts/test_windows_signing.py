#!/usr/bin/env python3
"""Signs small files with the real Jsign. Certum is a stand-in that signs with a key of the test.

On Windows, it also lets Windows check the result. Run it there only on a computer that is deleted afterwards, such as a
runner of GitHub: it makes the computer trust certificates of the test.
"""

import base64
import hmac
import http.server
import json
import os
import pathlib
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.parse

ACTIONS = pathlib.Path(__file__).resolve().parent.parent / '.github/actions'
SCRIPT = b'Write-Output "hello"\n'
HOST = 'cloudsign.webnotarius.pl'
SEED = 'JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP'


def program():
    """A program of Windows with one section that only returns."""
    header = b'MZ' + bytes(58) + struct.pack('<I', 64)
    coff = struct.pack('<4sHHIIIHH', b'PE\0\0', 0x8664, 1, 0, 0, 0, 240, 0x22)
    optional = struct.pack('<HBBIIIIIQIIHHHHHHIIIIHHQQQQII', 0x20B, 14, 0, 512, 0, 0, 4096, 4096, 0x140000000, 4096, 512,
                           6, 0, 0, 0, 6, 0, 0, 8192, 512, 0, 3, 0, 1 << 20, 4096, 1 << 20, 4096, 0, 16) + bytes(128)
    section = struct.pack('<8sIIIIIIHHI', b'.text', 1, 4096, 512, 512, 0, 0, 0, 0, 0x60000020)
    return (header + coff + optional + section).ljust(512, b'\0') + b'\xc3'.ljust(512, b'\0')


def one_time_passwords():
    """The password of now and the one before, as RFC 6238 makes them with SHA-256."""
    passwords = []
    for step in (int(time.time()) // 30, int(time.time()) // 30 - 1):
        digest = hmac.digest(base64.b32decode(SEED), struct.pack('>Q', step), 'sha256')
        at = digest[-1] & 15
        passwords.append(f"{(struct.unpack_from('>I', digest, at)[0] & 0x7FFFFFFF) % 10 ** 6:06}")
    return passwords


class Certum(http.server.BaseHTTPRequestHandler):
    """Takes the place of the proxy and of Certum behind it, with the answers that Jsign 7.7 expects."""

    protocol_version = 'HTTP/1.1'

    def do_CONNECT(self):
        if self.path != f'{HOST}:443':
            return self.reply(403, {})
        self.send_response(200)
        self.end_headers()
        self.request = self.server.tls.wrap_socket(self.request, server_side=True)
        self.setup()
        self.close_connection = False

    def finish(self):
        super().finish()
        self.request.close()

    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def has_token(self):
        return self.headers['Authorization'] == 'Bearer certum-token'

    def do_GET(self):
        if not self.has_token() or not self.path.startswith('/scs2/cards?'):
            return self.reply(401, {'message': 'no token'})
        self.reply(200, {'result': [{'cardNo': '1234567890123456', 'status': 'ACTIVE'}]})

    def do_POST(self):
        body = self.rfile.read(int(self.headers['Content-Length'])).decode()
        if self.path == '/idp/oauth2.0/accessToken':
            self.server.logins += 1
            form = dict(urllib.parse.parse_qsl(body))
            if self.server.logins <= self.server.refuses or form['username'] != 'me@example.com' or form['password'] not in one_time_passwords():
                return self.reply(401, {'error': 'invalid_grant'})
            return self.reply(200, {'access_token': 'certum-token', 'expires_in': 900})
        if not self.has_token() or self.path != '/scs-sign/card/1234567890123456/sign':
            return self.reply(401, {'message': 'no token'})
        digest = json.loads(body)['digests'][0]
        signature = subprocess.run(['openssl', 'pkeyutl', '-sign', '-inkey', self.server.key, '-pkeyopt', 'digest:sha256'],
                                   input=bytes.fromhex(digest), capture_output=True, check=True).stdout
        self.server.signed += 1
        self.reply(200, {'result': [{digest: signature.hex()}]})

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

    def make_certificate(self, name, *options):
        key, certificate = self.root / f'{name}.key', self.root / f'{name}.pem'
        subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:3072', '-nodes', '-keyout', str(key), '-out', str(certificate), *options],
                       check=True, capture_output=True)
        return key, certificate

    def certum(self, refuses=0):
        key, certificate = self.make_certificate('certum', '-subj', '/CN=Circus Certum test', '-addext', 'basicConstraints=critical,CA:FALSE',
                                                 '-addext', 'extendedKeyUsage=critical,codeSigning')
        host_key, host = self.make_certificate('host', '-subj', f'/CN={HOST}', '-addext', f'subjectAltName=DNS:{HOST}')
        trust = self.root / 'trust.p12'
        subprocess.run(['keytool', '-importcert', '-noprompt', '-alias', 'host', '-file', str(host), '-keystore', str(trust),
                        '-storetype', 'PKCS12', '-storepass', 'password'], check=True, capture_output=True)
        server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Certum)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        server.tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        server.tls.load_cert_chain(host, host_key)
        server.key, server.signed, server.logins, server.refuses = str(key), 0, 0, refuses
        threading.Thread(target=server.serve_forever, daemon=True).start()
        # Jsign has the address of Certum built in, so Java gets a proxy. It keeps its token in the home folder.
        java = {'https.proxyHost': '127.0.0.1', 'https.proxyPort': server.server_port, 'javax.net.ssl.trustStore': trust,
                'javax.net.ssl.trustStorePassword': 'password', 'user.home': self.root}
        env = {'SIGN_CERTIFICATES': certificate.read_text(), 'SIGN_LOGIN': 'me@example.com', 'SIGN_SEED': SEED, 'SIGN_LOGIN_WAIT': '0',
               'JAVA_TOOL_OPTIONS': ' '.join(f'-D{name}={value}' for name, value in java.items()),
               'XDG_CACHE_HOME': str(self.root), 'LOCALAPPDATA': str(self.root)}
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

    def test_the_key_at_certum_signs(self):
        server, env = self.certum()
        self.assertTrue(self.sign('certum', **env), self.log)
        self.assertEqual(server.signed, 2)
        self.assertEqual(self.certificate.split(), env['SIGN_CERTIFICATES'].split())
        self.assertNotIn(SEED, self.log)
        self.assertTrue(self.verify(), self.log)

    def test_a_used_one_time_password_gets_another_try(self):
        server, env = self.certum(refuses=1)
        self.assertTrue(self.sign('certum', **env), self.log)
        self.assertEqual((server.logins, server.signed), (2, 2))

    def test_a_refused_login_stops_the_release(self):
        server, env = self.certum(refuses=99)
        self.assertFalse(self.sign('certum', **env))
        self.assertEqual(server.logins, 2, self.log)
        self.assertEqual((self.files / 'inner/tool.exe').read_bytes(), program())

    def test_the_real_identity_without_its_settings_stops_the_release(self):
        _, env = self.certum()
        for name, value in (('SIGN_CERTIFICATES', ''), ('SIGN_LOGIN', ''), ('SIGN_SEED', ''), ('SIGN_SEED', f'otpauth://totp/me?secret={SEED}')):
            with self.subTest(name, value=value):
                self.assertFalse(self.sign('certum', **{**env, name: value}))
                self.assertNotIn(SEED, self.log)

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
        _, env = self.certum()
        self.certificate = env['SIGN_CERTIFICATES']
        self.assertFalse(self.verify())

    def test_a_certificate_that_windows_does_not_trust_stops_the_release(self):
        self.assertTrue(self.sign(), self.log)
        self.assertFalse(self.verify(trust=False))


if __name__ == '__main__':
    unittest.main()
