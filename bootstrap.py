#!/usr/bin/env python3
"""Set up this personal cache policy from a home-directory checkout."""
import argparse
import hashlib
import io
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import urllib.request

SCCACHE_VERSION = 'v0.18.0'
SCCACHE_SHA256 = '45f1447fbe231e3037bde351ef70677dd212216c8d62ae7ca409fecc4d6acc89'
SCCACHE_URL = ('https://github.com/mozilla/sccache/releases/download/'
               f'{SCCACHE_VERSION}/sccache-{SCCACHE_VERSION}-x86_64-unknown-linux-musl.tar.gz')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.parse_args()
    repo = Path(__file__).resolve().parent
    home = Path.home()
    runtime = home / '.local/share/build-cache'
    if runtime.exists() or runtime.is_symlink():
        if runtime.resolve() != repo:
            raise SystemExit(f'{runtime} already points elsewhere; preserve it and resolve the conflict first')
    else:
        runtime.parent.mkdir(parents=True, exist_ok=True)
        runtime.symlink_to(repo, target_is_directory=True)

    config_file = home / '.config/build-cache/config.json'
    if not config_file.exists():
        data = json.loads((repo / 'config.example.json').read_text())

        def rebase(value):
            if isinstance(value, str):
                return value.replace('/home/watabegg/', str(home) + '/')
            if isinstance(value, dict):
                return {k: rebase(v) for k, v in value.items()}
            if isinstance(value, list):
                return [rebase(v) for v in value]
            return value

        data = rebase(data)
        # uv's installed version can differ from the example. Avoid a launcher
        # here: native cleanup is invoked while holding its exclusive lock.
        import os
        search_path = os.pathsep.join(p for p in os.environ.get('PATH', '').split(os.pathsep)
                                      if Path(p or '.').resolve() != (runtime / 'wrappers').resolve())
        uv = shutil.which('uv', path=search_path)
        if uv is None:
            raise SystemExit('Install uv before bootstrapping this policy')
        data['real_uv'] = str(Path(uv).resolve())
        config_file.parent.mkdir(parents=True, exist_ok=True)
        config_file.write_text(json.dumps(data, indent=2) + '\n')
    config = json.loads(config_file.read_text())
    for entry in config['entries']:
        (Path(config['root']) / entry['relative']).mkdir(parents=True, exist_ok=True)
    for directory in (config['bin_dir'], config['state_dir']):
        Path(directory).mkdir(parents=True, exist_ok=True)

    binary = Path(config['real_sccache'])
    if not binary.exists():
        import platform
        if platform.system() != 'Linux' or platform.machine() != 'x86_64':
            raise SystemExit('This bootstrap bundles an x86_64 Linux sccache download only')
        archive = urllib.request.urlopen(SCCACHE_URL, timeout=60).read()
        if hashlib.sha256(archive).hexdigest() != SCCACHE_SHA256:
            raise SystemExit('sccache archive checksum mismatch')
        with tarfile.open(fileobj=io.BytesIO(archive), mode='r:gz') as package:
            member = next(m for m in package.getmembers() if m.isfile() and m.name.endswith('/sccache'))
            binary.parent.mkdir(parents=True, exist_ok=True)
            binary.write_bytes(package.extractfile(member).read())
            binary.chmod(0o755)
    subprocess.run([sys.executable, str(repo / 'install.py')], check=True)


if __name__ == '__main__':
    main()
