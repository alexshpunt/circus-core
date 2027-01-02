#!/usr/bin/env python3
"""Sign the Windows files of a release. action.yml describes the variables SIGN_*.

Jsign signs, because it runs on Linux, where Circus is packed, and also signs PowerShell scripts. The key never leaves
the cloud of Certum: Jsign sends only the hash of each file. It logs in with a one-time password that it makes itself.
"""

import hashlib
import os
import pathlib
import re
import secrets
import ssl
import struct
import subprocess
import sys
import tempfile
import time
import urllib.request

JSIGN = 'https://github.com/ebourg/jsign/releases/download/7.7/jsign-7.7.jar'
JSIGN_SHA256 = '61045bff112a523422fc0a8aa90b45c3606666608ad07b180809adc25dea4db1'
# The second one is for a night when the first does not answer.
TIMESTAMPS = 'http://timestamp.digicert.com,http://time.certum.pl'
# Certum takes a one-time password only once, and a new one comes every 30 seconds. The release of the other repository
# can log in at the same time. More tries could lock the account when the login is wrong.
LOGIN_FAILED = 'Certum authentication failed'
LOGINS = 2
LOGIN_WAIT = 40
PROGRAMS = {'.exe', '.dll'}
SCRIPTS = {'.ps1', '.psm1', '.psd1'}
CERTIFICATE = re.compile('-----BEGIN CERTIFICATE-----.+?-----END CERTIFICATE-----', re.DOTALL)


def is_signed(path):
    """Whether the file has a signature. The check on Windows finds out if it is good."""
    data = path.read_bytes()
    if path.suffix.lower() in SCRIPTS:
        return b'# SIG # Begin signature block' in data
    header = struct.unpack_from('<I', data, 0x3C)[0]
    if data[:2] != b'MZ' or data[header:header + 4] != b'PE\0\0':
        raise ValueError(f'{path} is no program of Windows')
    # The fifth entry of the directories holds the signature. They begin later in a 64-bit file.
    optional = header + 24
    directories = optional + (112 if struct.unpack_from('<H', data, optional)[0] == 0x20B else 96)
    return struct.unpack_from('<I', data, directories + 4 * 8 + 4)[0] > 0


def find_unsigned(places):
    files = []
    for place in map(pathlib.Path, places):
        if not place.exists():
            raise FileNotFoundError(place)
        files += sorted(place.rglob('*')) if place.is_dir() else [place]
    return [file for file in files if file.is_file() and file.suffix.lower() in PROGRAMS | SCRIPTS and not is_signed(file)]


def download_jsign(folder):
    with urllib.request.urlopen(JSIGN, timeout=60) as response:
        data = response.read()
    if hashlib.sha256(data).hexdigest() != JSIGN_SHA256:
        raise ValueError('The download of Jsign has another checksum')
    jar = folder / 'jsign.jar'
    jar.write_bytes(data)
    return jar


def certum_identity(folder):
    """The options of Jsign, its password and the certificate."""
    given = {name: os.environ.get(f'SIGN_{name}', '').strip() for name in ('CERTIFICATES', 'LOGIN', 'SEED')}
    missing = [name.lower() for name, value in given.items() if not value]
    if missing:
        raise ValueError(f"The real certificate needs: {', '.join(missing)}")
    certificates = CERTIFICATE.findall(given['CERTIFICATES'])
    if not certificates:
        raise ValueError('certificates has no certificate in PEM')
    if not re.fullmatch('[A-Za-z2-7]+=*', given['SEED']):
        raise ValueError('seed is not in Base32. It is only the part `secret` of the link otpauth://')
    chain = folder / 'chain.pem'
    chain.write_text('\n'.join(certificates) + '\n', encoding='ascii')
    fingerprint = hashlib.sha1(ssl.PEM_cert_to_DER_cert(certificates[0])).hexdigest()
    options = ['--storetype', 'CERTUMCLOUD', '--alias', fingerprint, '--certfile', str(chain)]
    card = os.environ.get('SIGN_CARD', '').strip()
    if card:
        options += ['--keystore', card]
    return options, f"{given['LOGIN']}|{given['SEED']}", certificates[0]


def test_identity(folder):
    key, certificate, store = folder / 'key.pem', folder / 'certificate.pem', folder / 'store.p12'
    password = secrets.token_hex(16)
    subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:3072', '-nodes', '-days', '2', '-subj', '/CN=Circus signing test',
                    '-addext', 'basicConstraints=critical,CA:FALSE', '-addext', 'keyUsage=critical,digitalSignature', '-addext', 'extendedKeyUsage=critical,codeSigning',
                    '-keyout', str(key), '-out', str(certificate)], check=True, stderr=subprocess.DEVNULL)
    subprocess.run(['openssl', 'pkcs12', '-export', '-inkey', str(key), '-in', str(certificate), '-out', str(store),
                    '-passout', 'env:PASSWORD'], check=True, env={**os.environ, 'PASSWORD': password})
    return ['--storetype', 'PKCS12', '--keystore', str(store)], password, certificate.read_text(encoding='ascii')


IDENTITIES = {'certum': certum_identity, 'test': test_identity}


def sign(files, options, password, jar):
    # Without a timestamp, a signature ends with the certificate. Jsign fails when no server gives one.
    command = ['java', '-jar', str(jar), *options, '--storepass', 'env:SIGN_PASSWORD', '--alg', 'SHA-256',
               '--tsmode', 'RFC3161', '--tsaurl', os.environ.get('SIGN_TIMESTAMPS', TIMESTAMPS), '--tsretries', '3', '--tsretrywait', '10']
    for attempt in range(1, LOGINS + 1):
        run = subprocess.run([*command, *map(str, files)], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                             env={**os.environ, 'SIGN_PASSWORD': password})
        print(run.stdout, end='', flush=True)
        if run.returncode == 0:
            return
        if LOGIN_FAILED not in run.stdout or attempt == LOGINS:
            raise ValueError('Jsign failed')
        print('Certum refused the login. The next try has a new one-time password.', flush=True)
        time.sleep(float(os.environ.get('SIGN_LOGIN_WAIT', LOGIN_WAIT)))
        files = [file for file in files if not is_signed(file)]


def main():
    files = find_unsigned(line.strip() for line in os.environ['SIGN_FILES'].splitlines() if line.strip())
    if not files:
        raise ValueError('There is nothing to sign')
    with tempfile.TemporaryDirectory() as work:
        work = pathlib.Path(work)
        options, password, certificate = IDENTITIES[os.environ['SIGN_IDENTITY']](work)
        sign(files, options, password, download_jsign(work))
    with open(os.environ['GITHUB_OUTPUT'], 'a', encoding='utf-8') as output:
        output.write(f'certificate<<END_OF_PEM\n{certificate.strip()}\nEND_OF_PEM\n')
    print(f'Signed {len(files)} files.')


if __name__ == '__main__':
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f'Nothing may be published: {error}')
