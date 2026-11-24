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
    parser.add_argument('--java-sdk',type=Path,required=True)
    parser.add_argument('--evidence',type=Path,required=True)
    args=parser.parse_args();package=args.package.resolve();output=args.evidence.resolve();output.mkdir(parents=True,exist_ok=False)
    prefix = Path(os.environ.get('CODEANA_TEST_TS_RELEASE_MATRIX_RUNTIME',
                                ROOT/'target/typescript-release-runtime/matrix')).resolve()
    with release_layout(prefix):
        return run_matrix(package, args.java_sdk.resolve(), output, prefix)


def run_matrix(package, java_sdk, output, prefix):
    before=identities(p for p in package.rglob('*') if p.is_file())
    stage_files(package/'bin', prefix/'bin')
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
    tests = registered_cases(required)
    tests+=list(unittest.defaultTestLoader.loadTestsFromTestCase(TypeScriptResources))
    tests+=list(unittest.defaultTestLoader.loadTestsFromTestCase(TypeScriptFaults))
    status=run_cases(tests,backends,excluded,output/'gate')
    after=identities(p for p in package.rglob('*') if p.is_file())
    drift=[p for p in before.keys()|after.keys() if before.get(p)!=after.get(p)]
    receipt={'status':'passed' if status==0 and not drift else 'failed','package':str(package),
             'package_files':before,'artifact_drift':drift,'executed_count':len(tests),'separate_java_sdk':str(java_sdk),
             'runtime_directory':str(prefix),
             'gate':'gate/receipt.json','formal_native_acceptance':False,'performance_acceptance':False}
    (output/'receipt.json').write_text(json.dumps(receipt,indent=2)+'\n')
    return 0 if receipt['status']=='passed' else 1

if __name__=='__main__':raise SystemExit(main())
