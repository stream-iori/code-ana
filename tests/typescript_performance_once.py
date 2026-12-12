#!/usr/bin/env python3
"""One fixed JS/TS fixture, empty application state, one index and one query."""
import argparse
import json
from pathlib import Path
import re
import subprocess
import time
from worker_performance_support import measure
ROOT=Path(__file__).resolve().parents[1]


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--package',type=Path,required=True)
    parser.add_argument('--evidence',type=Path,required=True)
    args=parser.parse_args();package=args.package.resolve();output=args.evidence.resolve()
    # A repository-wide sentinel prevents accidental retries or picking a best run.
    manifest=json.loads((package/'manifest.json').read_text())
    analysis = int(re.search(r'pub const ANALYSIS_VERSION: u32 = (\d+)',
                             (ROOT/'crates/model/src/typescript.rs').read_text())[1])
    if manifest['typescript']['runtime']['analysis_request'] != analysis:
        parser.error(f'analysis {analysis} package required')
    sentinel = ROOT/f'target/typescript-c-abi/performance-once-analysis{analysis}.json'
    with sentinel.open('x') as stream:json.dump({'evidence':str(output),'started_utc':time.time()},stream)
    output.mkdir(parents=True,exist_ok=False);project=output/'project';project.mkdir();home=output/'home';home.mkdir(mode=0o700)
    subprocess.run(['git','init','--quiet'],cwd=project,check=True)
    (project/'.code-ana').mkdir()
    (project/'a.ts').write_text(''.join(f'/** 固定库存函数 {i} */\nexport function stock_{i}(value: number): number {{ return value + {i}; }}\n' for i in range(500)))
    (project/'b.js').write_text('import * as stock from "./a";\nexport function exercise() {\n'+''.join(f' stock.stock_{i}(1); stock.stock_{i}(2);\n' for i in range(500))+'}\nexercise();\n')
    (project/'tsconfig.json').write_text(json.dumps({'compilerOptions':{'allowJs':True,'checkJs':True,'module':'ESNext','moduleResolution':'bundler','types':[]},'include':['a.ts','b.js']}))
    (project/'.code-ana/config.toml').write_text('schema_version=1\nkind="project"\n[languages.javascript]\nenabled=true\n[languages.typescript]\nenabled=true\n[inputs]\n[[inputs.entries]]\nid="fixture"\nlanguage="typescript"\nroot="."\n[[modules]]\nid="app"\nlanguage="typescript"\nroot="."\n')
    (home/'config.toml').write_text('schema_version=1\nkind="user"\n[limits]\n')
    measure(package, output, '500 typed functions, 1000 JS-to-TS calls plus exercise entry',
            'analysis-index-*/u*/engine/facts.rows', b'TSF1')


if __name__=='__main__':main()
