#!/usr/bin/env python3
"""Stage the Go-only release in a fresh directory with a verified SDK."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import tempfile
from sdk_manifest import load_manifest

ROOT = Path(__file__).resolve().parents[1]


def sha(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def package(output):
    if not output.is_absolute() or output.exists() or output.is_symlink():
        raise ValueError('NEW_ABSOLUTE_PACKAGE_PATH_REQUIRED')
    sdk = Path(os.environ.get('CODEANA_GO_SDK', ROOT/'target/lib/go/current')).resolve()
    manifest = load_manifest(sdk/'manifest.json')
    if manifest['backend']['kind'] != 'go':
        raise ValueError('GO_SDK_REQUIRED')
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        stage = Path(temp)/'package'
        (stage/'bin').mkdir(parents=True)
        for binary in ('codeana-cli','codeana-daemon','codeana-go-worker'):
            shutil.copy2(ROOT/'target/release'/binary, stage/'bin'/binary)
        installed = stage/'lib/go/current'
        shutil.copytree(sdk, installed)
        for root, files in [(installed, manifest['files']),
                            (installed/'toolchain/src', json.loads((installed/'stdlib.json').read_text()))]:
            for name, digest in files.items():
                if not (root/name).resolve().is_relative_to(root) or sha(root/name) != digest:
                    raise ValueError('GO_SDK_FILE: '+name)
        shutil.copytree(ROOT/'fixtures/go', stage/'fixtures/go')
        shutil.copyfile(ROOT/'docs/modules/go-worker.md',stage/'README.md')
        for path in ['Cargo.lock','lang-go-adaptor/go.mod','lang-go-adaptor/go.sum']:
            shutil.copy2(ROOT/path,stage)
        (stage/'manifest.json').write_text(json.dumps(dict(go=manifest, binaries={
            p.name:sha(p) for p in (stage/'bin').iterdir()}), indent=2, sort_keys=True)+'\n')
        with (stage/'SHA256SUMS').open('x') as sums:
            for path in sorted(stage.rglob('*')):
                if path.is_file() and path != stage/'SHA256SUMS':
                    sums.write(f'{sha(path)}  {path.relative_to(stage)}\n')
        stage.rename(output)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', required=True, type=Path)
    package(parser.parse_args().output)
