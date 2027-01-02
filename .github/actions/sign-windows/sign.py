#!/usr/bin/env python3
"""Sign the Windows files of a release. action.yml describes the variables SIGN_*.

Jsign signs, because it runs on Linux, where Circus is packed, and also signs PowerShell scripts. The key never leaves
Azure: Jsign sends it only the hash of each file. GitHub proves to Azure which job runs, so there is no stored secret.
"""

import hashlib
import json
import os
import pathlib
import re
import secrets
import struct
import subprocess
import sys
import tempfile
import urllib.parse
import urllib.request

JSIGN = 'https://github.com/ebourg/jsign/releases/download/7.7/jsign-7.7.jar'
JSIGN_SHA256 = '61045bff112a523422fc0a8aa90b45c3606666608ad07b180809adc25dea4db1'
# The second one is for a night when the first does not answer.
TIMESTAMPS = 'http://ts.ssl.com,http://timestamp.digicert.com'
LOGIN = 'https://login.microsoftonline.com'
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


def request(url, data=None, headers=None):
    with urllib.request.urlopen(urllib.request.Request(url, data, headers or {}), timeout=60) as response:
        return response.read()


def download_jsign(folder):
    data = request(JSIGN)
    if hashlib.sha256(data).hexdigest() != JSIGN_SHA256:
        raise ValueError('The download of Jsign has another checksum')
    jar = folder / 'jsign.jar'
    jar.write_bytes(data)
    return jar


def azure_token(tenant, client):
    """A token for the vault that lives for an hour, in return for the proof of GitHub."""
    address = os.environ.get('ACTIONS_ID_TOKEN_REQUEST_URL')
    if not address:
        raise ValueError('The job needs the permission id-token: write')
    proof = json.loads(request(f'{address}&audience=api://AzureADTokenExchange',
                               headers={'Authorization': f"Bearer {os.environ['ACTIONS_ID_TOKEN_REQUEST_TOKEN']}"}))['value']
    answer = request(f"{os.environ.get('SIGN_LOGIN', LOGIN)}/{tenant}/oauth2/v2.0/token", urllib.parse.urlencode({
        'client_id': client,
        'scope': 'https://vault.azure.net/.default',
        'grant_type': 'client_credentials',
        'client_assertion_type': 'urn:ietf:params:oauth:client-assertion-type:jwt-bearer',
        'client_assertion': proof,
    }).encode())
    token = json.loads(answer)['access_token']
    print(f'::add-mask::{token}')
    return token


def azure_identity(folder):
    """The options of Jsign, its password and the certificate."""
    given = {name: os.environ.get(f'SIGN_{name}', '').strip() for name in ('CERTIFICATES', 'TENANT', 'CLIENT', 'VAULT', 'KEY')}
    missing = [name.lower() for name, value in given.items() if not value]
    if missing:
        raise ValueError(f"The real certificate needs: {', '.join(missing)}")
    certificates = CERTIFICATE.findall(given['CERTIFICATES'])
    if not certificates:
        raise ValueError('certificates has no certificate in PEM')
    chain = folder / 'chain.pem'
    chain.write_text('\n'.join(certificates) + '\n', encoding='ascii')
    options = ['--storetype', 'AZUREKEYVAULT', '--keystore', given['VAULT'], '--alias', given['KEY'], '--certfile', str(chain)]
    return options, azure_token(given['TENANT'], given['CLIENT']), certificates[0]


def test_identity(folder):
    key, certificate, store = folder / 'key.pem', folder / 'certificate.pem', folder / 'store.p12'
    password = secrets.token_hex(16)
    subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:3072', '-nodes', '-days', '2', '-subj', '/CN=Circus signing test',
                    '-addext', 'basicConstraints=critical,CA:FALSE', '-addext', 'keyUsage=critical,digitalSignature', '-addext', 'extendedKeyUsage=critical,codeSigning',
                    '-keyout', str(key), '-out', str(certificate)], check=True, stderr=subprocess.DEVNULL)
    subprocess.run(['openssl', 'pkcs12', '-export', '-inkey', str(key), '-in', str(certificate), '-out', str(store),
                    '-passout', 'env:PASSWORD'], check=True, env={**os.environ, 'PASSWORD': password})
    return ['--storetype', 'PKCS12', '--keystore', str(store)], password, certificate.read_text(encoding='ascii')


IDENTITIES = {'azure': azure_identity, 'test': test_identity}


def sign(files, options, password, jar):
    # Without a timestamp, a signature ends with the certificate. Jsign fails when no server gives one.
    subprocess.run(['java', '-jar', str(jar), *options, '--storepass', 'env:SIGN_PASSWORD', '--alg', 'SHA-256',
                    '--tsmode', 'RFC3161', '--tsaurl', os.environ.get('SIGN_TIMESTAMPS', TIMESTAMPS), '--tsretries', '3', '--tsretrywait', '10',
                    *map(str, files)], check=True, env={**os.environ, 'SIGN_PASSWORD': password})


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
