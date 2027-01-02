#!/usr/bin/env python3
"""Pack one build of the fork into its two archives, each with its checksum.

The stage folder has the program under the name of the cargo package, `herdr-core`, and the files that go beside it.
`circus-core-<target>` has the program `circus-core` and is for people and for the installers. `herdr-core-<target>`
is for the cores that look for the former name in an update.
"""

import hashlib
import pathlib
import sys
import tarfile
import zipfile

OWN = 'circus-core'
FORMER = 'herdr-core'  # fork-rename: keep
ENDINGS = {'windows-x86_64': 'zip', 'linux-x86_64': 'tar.gz', 'macos-aarch64': 'tar.gz', 'macos-x86_64': 'tar.gz'}


def named(relative, name):
    """The path of a file of the stage in the archive of this name."""
    renamed = {f'{FORMER}.exe': f'{name}.exe', FORMER: name, f'THIRD-PARTY-NOTICES/{FORMER}.txt': f'THIRD-PARTY-NOTICES/{name}.txt'}
    return renamed.get(relative, relative)


def pack(stage, target, out):
    stage, out = pathlib.Path(stage), pathlib.Path(out)
    ending = ENDINGS[target]
    files = sorted((path.relative_to(stage).as_posix(), path) for path in stage.rglob('*') if path.is_file())
    program = FORMER + ('.exe' if ending == 'zip' else '')
    if program not in (relative for relative, _ in files):
        raise ValueError(f'The stage has no {program}')
    out.mkdir(parents=True, exist_ok=True)
    for name in (OWN, FORMER):
        archive = out / f'{name}-{target}.{ending}'
        if ending == 'zip':
            with zipfile.ZipFile(archive, 'w', zipfile.ZIP_DEFLATED) as packed:
                for relative, path in files:
                    packed.write(path, named(relative, name))
        else:
            with tarfile.open(archive, 'w:gz') as packed:
                for relative, path in files:
                    packed.add(path, named(relative, name))
        checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
        archive.with_name(archive.name + '.sha256').write_text(f'{checksum}  {archive.name}\n', encoding='ascii')


if __name__ == '__main__':
    pack(*sys.argv[1:])
