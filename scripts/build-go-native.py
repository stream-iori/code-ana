#!/usr/bin/env python3
"""Build an immutable macOS Go analyzer SDK, including the offline metadata tool."""
import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import tempfile
from pathlib import Path
from sdk_manifest import VERSION, validate_manifest

ROOT = Path(__file__).resolve().parents[1]
ADAPTER = ROOT / 'lang-go-adaptor'
LOCK = json.loads((ADAPTER/'toolchain.lock.json').read_text())


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def build(home, destination):
    home = home.resolve()
    destination = destination.absolute()
    system, arch = platform.system(), platform.machine()
    if (system, arch) != ('Darwin', 'arm64'):
        raise ValueError('GO_SDK_PLATFORM')
    for name, digest in LOCK['tools_sha256'].items():
        if sha(home/name) != digest:
            raise ValueError('GO_TOOLCHAIN_DIGEST')
    env = dict(os.environ, GOTOOLCHAIN='local', GOROOT=str(home), GOENV='off',
               GOFLAGS='', GOWORK='off', PATH=str(home/'bin')+os.pathsep+os.environ['PATH'])
    if subprocess.check_output([home/'bin/go','version'],env=env,text=True).strip()!=LOCK['version']:
        raise ValueError('GO_TOOLCHAIN_VERSION')
    model = (ROOT/'crates/model/src/lib.rs').read_text()
    def version(key):
        return int(re.search(r'pub const '+key+r': u32 = (\d+)',model)[1])
    destination.parent.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination.parent) as temp:
        sdk = Path(temp)/'sdk'
        sdk.mkdir()
        for target, name, cgo in [('prepare','codeana-go-prepare','0'),('native','libcodeana_go.dylib','1')]:
            command=[home/'bin/go','build','-mod=readonly','-trimpath','-buildvcs=false']
            if target=='native':
                command.append('-buildmode=c-shared')
            subprocess.run([*command,'-o',sdk/name,'./cmd/'+target],env=dict(env,CGO_ENABLED=cgo),
                           cwd=ADAPTER,check=True)
        for path in ['LICENSE','VERSION','go.env','bin/go','src','pkg/include']:
            source=home/path
            output=sdk/'toolchain'/path
            output.parent.mkdir(parents=True, exist_ok=True)
            if source.is_dir():
                shutil.copytree(source,output)
            else:
                shutil.copyfile(source,output)
                shutil.copymode(source,output)
        shutil.copyfile(ADAPTER/'toolchain.lock.json',sdk/'toolchain.lock.json')
        sources = {p.relative_to(sdk/'toolchain/src').as_posix(): sha(p)
                   for p in sorted((sdk/'toolchain/src').rglob('*.go')) if p.is_file()}
        (sdk/'stdlib.json').write_text(json.dumps(sources,sort_keys=True,separators=(',',':')))
        files={name:sha(sdk/name) for name in ['codeana-go-prepare','libcodeana_go.dylib','libcodeana_go.h','toolchain/bin/go','toolchain/go.env','toolchain/VERSION','toolchain.lock.json','stdlib.json']}
        body=dict(version=VERSION,worker_protocol=version('WORKER_PROTOCOL_VERSION'),
                  graph_schema=version('GRAPH_SCHEMA_VERSION'),graph_model_version=version('GRAPH_MODEL_VERSION'),
                  adapter='go-types-v1',graph_encoding='GRA1-protobuf-row-v1',os=system,arch=arch,
                  files=files,backend=dict(kind='go',abi=1,analysis_request=1,go_version=LOCK['distribution']['version'],
                  analysis_proto_sha256=sha(ROOT/'proto/codeana/go/v1/analysis.proto')))
        validate_manifest(body)
        manifest=sdk/'manifest.json'
        manifest.write_text(json.dumps(body,sort_keys=True,indent=2)+'\n')
        if destination.name=='current':
            versions=destination.parent/'versions'
            versions.mkdir(exist_ok=True)
            installed=versions/sha(manifest)
            if not installed.exists():
                sdk.rename(installed)
            elif sha(installed/'manifest.json')!=sha(manifest) or any(sha(installed/k)!=v for k,v in files.items()):
                raise ValueError('GO_SDK_INSTALL_CORRUPT')
            link=Path(temp)/'current'
            link.symlink_to(installed.relative_to(destination.parent))
            link.replace(destination)
        else:
            if destination.exists():
                raise FileExistsError(destination)
            sdk.rename(destination)
    print(destination)


if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument('--go-home',type=Path,default=Path(os.getenv('CODEANA_TEST_GO_HOME',ROOT/'target/ts-facts-tools/go')))
    parser.add_argument('--output',type=Path,default=ROOT/'target/lib/go/current')
    args=parser.parse_args()
    build(args.go_home,args.output)
