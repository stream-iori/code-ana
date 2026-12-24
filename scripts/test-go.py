#!/usr/bin/env python3
"""Run Go fixture checks with the pinned toolchain or an isolated binary distribution."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
ADAPTOR = ROOT/'lang-go-adaptor'
CASES = {
    'inputs': ['go_product_e2e.GoProduct.test_inventory_and_replacement',
               'go_product_e2e.GoProduct.test_reject_unsupported_inputs'],
    'graph': ['go_product_e2e.GoProduct.test_go_program', 'go_product_e2e.GoProduct.test_reference_roles'],
    'faults': ['go_product_e2e.GoProduct.test_cancel_worker_preserves_head',
               'go_product_e2e.GoProduct.test_strict_and_corrupt_graph_preserve_revision',
               'index_checkpoint_e2e.BackendBatchCheckpoint.test_go_unit'],
    'product': ['go_product_e2e'],
    'multilang': ['multilang_analysis_e2e.PreparedGoMatrix'],
    'release': ['go_product_e2e'],
}


def semantics(report):
    home = Path(os.environ.get('CODEANA_TEST_GO_HOME', ROOT/'target/ts-facts-tools/go')).resolve()
    lock = json.loads((ADAPTOR/'toolchain.lock.json').read_text())
    for tool, digest in lock['tools_sha256'].items():
        if hashlib.sha256((home/tool).read_bytes()).hexdigest() != digest:
            raise ValueError('GO_TOOLCHAIN_DIGEST')
    env = dict(os.environ, GOROOT=str(home), GOENV='off', GOWORK='off', GOFLAGS='',
               GOTOOLCHAIN='local', GOPROXY='off', CGO_ENABLED='1')
    go = home/'bin/go'
    protoc = Path(os.environ.get('CODEANA_TEST_PROTOC', ROOT/'target/ts-facts-tools/protoc/bin/protoc')).resolve()
    with tempfile.TemporaryDirectory() as temp:
        plugin = Path(temp)/'protoc-gen-go'
        subprocess.run([go,'build','-mod=readonly','-o',plugin,'google.golang.org/protobuf/cmd/protoc-gen-go'],
                       check=True, cwd=ADAPTOR, env=env)
        subprocess.run([protoc, '-I', ROOT/'proto', '--plugin=protoc-gen-go='+str(plugin), '--go_out='+temp,
                        '--go_opt=module=codeana.local/go-adaptor','codeana/go/v1/analysis.proto'], check=True)
        binding = 'internal/wire/analysis.pb.go'
        if (ADAPTOR/binding).read_bytes() != (Path(temp)/binding).read_bytes():
            raise ValueError('GO_PROTO_BINDING_STALE')
    unformatted = subprocess.check_output([home/'bin/gofmt','-l','cmd','internal'], cwd=ADAPTOR, text=True)
    if unformatted:
        raise ValueError('GO_FORMAT: '+unformatted)
    options = ['-coverprofile='+str(report.resolve())] if report else []
    subprocess.run([go,'test','-mod=readonly','-count=1',*options,'./cmd/...','./internal/engine','./internal/inputs'],
                   check=True, cwd=ADAPTOR, env=env)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('suite', choices=['semantics', *CASES])
    parser.add_argument('--coverage', type=Path)
    parser.add_argument('--package', type=Path)
    args = parser.parse_args()
    if args.suite == 'semantics':
        return semantics(args.coverage)
    env = dict(os.environ)
    if args.suite == 'release':
        if not args.package:
            parser.error('--package required')
        package = args.package.resolve()
        subprocess.run(['shasum','-a','256','-c','SHA256SUMS'], check=True, cwd=package, stdout=subprocess.DEVNULL)
        env = {k:v for k,v in env.items() if not k.startswith(('CODEANA_', 'GO'))}
        env.update(CODEANA_TEST_BIN=str(package/'bin'), CODEANA_TEST_FIXTURES=str(package/'fixtures'),
                   PATH='/usr/bin:/bin')
    subprocess.run([sys.executable,'-m','unittest','-v',*CASES[args.suite]], cwd=ROOT/'tests', env=env, check=True)


if __name__ == '__main__':
    main()
