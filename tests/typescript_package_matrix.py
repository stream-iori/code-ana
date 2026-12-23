#!/usr/bin/env python3
"""Run actual packaged hosts with a separately installed Java SDK."""
import argparse
import json
import os
from pathlib import Path
import sys
from acceptance_support import identities,sha256
from typescript_release_layout import release_layout, stage_files, stage_sdk_link
ROOT=Path(__file__).resolve().parents[1]


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--package',type=Path,required=True)
    parser.add_argument('--go-package',type=Path)
    parser.add_argument('--java-sdk',type=Path,required=True)
    parser.add_argument('--evidence',type=Path,required=True)
    args=parser.parse_args();package=args.package.resolve();output=args.evidence.resolve();output.mkdir(parents=True,exist_ok=False)
    prefix = Path(os.environ.get('CODEANA_TEST_TS_RELEASE_MATRIX_RUNTIME',
                                ROOT/'target/typescript-release-runtime/matrix')).resolve()
    if args.go_package:
        prefix = prefix/'five-backends'
    with release_layout(prefix):
        return run_matrix(package, args.java_sdk.resolve(), output, prefix, args.go_package)


def run_matrix(package, java_sdk, output, prefix, go_package=None):
    sources = [package, java_sdk] + ([go_package.resolve()] if go_package else [])
    def inventory():
        return identities(p for source in sources for p in source.rglob('*') if p.is_file())
    before=inventory()
    import shutil
    import tempfile
    if go_package:
        go_package = go_package.resolve()
        for name in ('codeana-cli', 'codeana-daemon'):
            if sha256(package/'bin'/name) != sha256(go_package/'bin'/name):
                raise ValueError('MIXED_HOST_VERSION')
        with tempfile.TemporaryDirectory(dir=output) as temp:
            combined = Path(temp)/'bin'
            shutil.copytree(package/'bin',combined)
            shutil.copy2(go_package/'bin/codeana-go-worker',combined)
            stage_files(combined,prefix/'bin')
        if sha256(prefix/'bin/codeana-go-worker') != sha256(go_package/'bin/codeana-go-worker'):
            raise ValueError('MIXED_GO_WORKER')
        stage_sdk_link(prefix/'lib/go',go_package/'lib/go')
        os.environ['CODEANA_GO_SDK']=str(prefix/'lib/go/current')
    else:
        stage_files(package/'bin',prefix/'bin')
    stage_sdk_link(prefix/'lib/java', java_sdk)
    stage_sdk_link(prefix/'lib/typescript', package/'lib/typescript')
    for source in (package/'bin').iterdir():assert sha256(source)==sha256(prefix/'bin'/source.name)
    os.environ.update(CODEANA_TEST_BIN=str(prefix/'bin'),CODEANA_TEST_FIXTURES=str(package/'fixtures'),
                      CODEANA_TYPESCRIPT_SDK=str(prefix/'lib/typescript/current'),CODEANA_JAVA_BACKEND='native',CODEANA_TEST_REAL_JAVA='1')
    # Import fixtures only after binding every executable and fixture directory.
    from typescript_resources_e2e import TypeScriptResources
    from typescript_faults_e2e import TypeScriptFaults
    from backend_test_support import run_cases
    from scenario_support import group_cases, registered_cases, scenarios
    import unittest
    backends = ['java','rust','python','typescript']
    required, excluded = group_cases(scenarios(), {'release-ts'}, backends)
    if go_package:
        backends.append('go')
        selected = {'go-prepared-matrix','compare-backend-declarations','compare-java-per-endpoint'}
        cases = [row for row in scenarios() if row.id in selected]
        if len(cases) != len(selected):
            raise ValueError('RELEASE_SCENARIO_INVENTORY')
        required = [*required, *cases]
    tests = registered_cases(required)
    tests+=list(unittest.defaultTestLoader.loadTestsFromTestCase(TypeScriptResources))
    tests+=list(unittest.defaultTestLoader.loadTestsFromTestCase(TypeScriptFaults))
    status=run_cases(tests,backends,excluded,output/'gate')
    after=inventory()
    drift=[p for p in before.keys()|after.keys() if before.get(p)!=after.get(p)]
    receipt={'status':'passed' if status==0 and not drift else 'failed','package':str(package),
             'go_package':str(go_package) if go_package else None, 'backends':backends,'package_files':before,'artifact_drift':drift,'executed_count':len(tests),'separate_java_sdk':str(java_sdk),
             'runtime_directory':str(prefix),
             'gate':'gate/receipt.json','formal_native_acceptance':False,'performance_acceptance':False}
    (output/'receipt.json').write_text(json.dumps(receipt,indent=2)+'\n')
    return 0 if receipt['status']=='passed' else 1

if __name__=='__main__':raise SystemExit(main())
