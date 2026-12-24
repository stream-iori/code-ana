#!/usr/bin/env python3
"""One fixed cross-package Go analysis with a clean application home."""
import argparse
import json
from pathlib import Path
import subprocess
import time

from worker_performance_support import measure

ROOT = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--package', required=True, type=Path)
    parser.add_argument('--evidence', required=True, type=Path)
    args = parser.parse_args()
    package, output = args.package.resolve(), args.evidence.resolve()
    manifest = json.loads((package/'manifest.json').read_text())['go']
    if manifest['backend']['kind'] != 'go' or manifest['backend']['analysis_request'] != 2:
        parser.error('Go analysis 2 package required')
    if output.exists():
        parser.error('new evidence directory required')
    subprocess.run(['shasum','-a','256','-c','SHA256SUMS'], cwd=package, check=True,
                   stdout=subprocess.DEVNULL)
    sentinel = ROOT/'target/go-performance-once-analysis1.json'
    with sentinel.open('x') as stream:
        json.dump({'evidence':str(output),'started_utc':time.time()},stream)
    output.mkdir(parents=True)
    home, project = output/'home', output/'project'
    home.mkdir(mode=0o700)
    (home/'config.toml').write_text('schema_version=1\nkind="user"\n[limits]\n')
    (project/'stock').mkdir(parents=True)
    subprocess.run(['git','init','--quiet'], cwd=project, check=True)
    (project/'.code-ana').mkdir()
    (project/'.code-ana/config.toml').write_text(
        'schema_version=1\nkind="project"\n[languages.go]\nenabled=true\n'
        '[[inputs.entries]]\nid="go"\nlanguage="go"\nroot="."\n'
        '[inputs.entries.go]\ngoos="darwin"\ngoarch="arm64"\n')
    (project/'go.mod').write_text('module example.org/bench\ngo 1.23\n')
    (project/'stock/stock.go').write_text('package stock\n'+''.join(
        f'// 库存函数 {i}\nfunc Stock{i}(n int) int {{return n + {i}}}\n' for i in range(500)))
    (project/'main.go').write_text('package main\nimport "example.org/bench/stock"\nfunc exercise(){\n'+
        ''.join(f'stock.Stock{i}(1); stock.Stock{i}(2)\n' for i in range(500))+'}\nfunc main(){exercise()}\n')
    measure(package, output, '500 Go functions, 1000 cross-package calls plus exercise entry',
            'analysis-index-*/u*/go.rows', b'GOF1')


if __name__ == '__main__':
    main()
