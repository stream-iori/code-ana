#!/usr/bin/env python3
"""Verify shipped bytes and execute the supported Rust/Python release scopes."""
import argparse
import importlib
import json
import os
import pathlib
import time
import sys
import unittest
from acceptance_support import atomic_json, identities
from backend_test_support import select_cases
from gate_processes import RETRY_EXIT
from gate_shards import GateInterrupted, plan_for, product_jobs, read_json, require, run_shards
import java_jvm_product_gate as evidence
from scenario_support import scenarios

ROOT = pathlib.Path(__file__).resolve().parents[1]

DEBUG_ONLY={
 'test_cancel_before_commit_retains_head','test_timeout_before_commit_retains_head',
 'test_cancel_during_commit_reports_publication','test_cancel_after_commit_reports_publication',
 'test_duplicate_can_cancel_a_capture_before_first_submit_returns','test_candidate_sync_crash',
 'test_revision_rename_crash','test_catalog_commit_crash','test_report_write_failure_after_publication',
 'test_post_commit_error_recovers_capture_identity'}

def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--package',type=pathlib.Path,required=True)
    parser.add_argument('--kind',choices=['rust','python'],required=True)
    parser.add_argument('--evidence',type=pathlib.Path,required=True)
    parser.add_argument('--jobs', type=int, choices=(1, 2))
    parser.add_argument('--resume', action='store_true', help=argparse.SUPPRESS)
    args=parser.parse_args();package=args.package.resolve();output=args.evidence.resolve()
    if args.jobs is None:
        args.jobs = product_jobs()
    sys.dont_write_bytecode=True
    os.environ['PYTHONDONTWRITEBYTECODE']='1'
    output.mkdir(parents=True, exist_ok=args.resume)
    expected_files={}
    for line in (package/'SHA256SUMS').read_text().splitlines():
        digest,name=line.split('  ',1);path=package/name
        if str(path) in expected_files or not path.resolve().is_relative_to(package):raise ValueError('PACKAGE_CHECKSUM_PATH')
        expected_files[str(path)]=digest
    actual=identities(path for path in package.rglob('*') if path.is_file() and path.name!='SHA256SUMS')
    if actual!=expected_files:raise ValueError('PACKAGE_CHECKSUMS_INCOMPLETE_OR_CHANGED')
    os.environ['CODEANA_TEST_BIN']=str(package/'bin')
    os.environ['CODEANA_TEST_FIXTURES']=str(package/'fixtures')
    tests=[];exclusions={}
    if args.kind=='rust':
        module=importlib.import_module('rust_graph_e2e')
        for test in evidence.flatten(unittest.defaultTestLoader.loadTestsFromModule(module)):
            if test._testMethodName in DEBUG_ONLY:exclusions[test.id()]='debug fault hook; covered by debug product gate'
            else:tests.append(test)
        tests.extend(evidence.flatten(unittest.defaultTestLoader.loadTestsFromModule(importlib.import_module('rust_language_e2e'))))
        batch = importlib.import_module('query_batch_e2e')
        tests.append(batch.QueryBatch('test_revision_guard_rejects_a_moved_head_through_all_query_entries'))
    else:
        module=importlib.import_module('python_language_e2e')
        tests.extend(evidence.flatten(unittest.defaultTestLoader.loadTestsFromTestCase(module.PythonLanguage)))
        module=importlib.import_module('prepared_inputs_e2e')
        for test in evidence.flatten(unittest.defaultTestLoader.loadTestsFromTestCase(module.PreparedInputs)):
            selected, excluded = select_cases([test], {'rust','python'})
            tests.extend(selected);exclusions.update(excluded)
    matrix=importlib.import_module('multilang_analysis_e2e')
    selected,excluded=matrix.cases({'rust'} if args.kind=='rust' else {'rust','python'})
    tests.extend(selected);exclusions.update(excluded)
    for name in (['rust_comment_e2e'] if args.kind=='rust' else ['rust_comment_e2e','python_comment_e2e']):
        tests.extend(evidence.flatten(unittest.defaultTestLoader.loadTestsFromModule(importlib.import_module(name))))
    resources=importlib.import_module('analysis_resources_e2e')
    # Honor the resource module's explicit gate; inherited legacy test methods
    # are outside this matrix and can otherwise pull in an unbundled Java SDK.
    for test in evidence.flatten(unittest.defaultTestLoader.loadTestsFromModule(resources)):
        if isinstance(test,resources.JavaBudget):continue
        if args.kind=='rust' and not isinstance(test,(resources.RustBudget,resources.PreparedRustBudget)):continue
        tests.append(test)
    expected=[test.id() for test in tests]
    (output/'expected-cases.json').write_text(json.dumps(expected,indent=2)+'\n')
    before=identities(path for path in package.rglob('*') if path.is_file())
    execution_files={key:value for key,value in before.items() if pathlib.Path(key).name!='SHA256SUMS'}
    if execution_files!=expected_files:raise ValueError('PACKAGE_CHANGED_DURING_GATE_SETUP')
    manifest = output/'package-inputs.json'
    inputs = dict(kind=args.kind, package=str(package), files=before, jobs=args.jobs, cases=expected)
    if manifest.exists():
        require(read_json(manifest) == inputs, 'package inputs changed since first attempt')
    else:
        atomic_json(manifest, inputs)
    catalog = {row.selector for row in scenarios() if row.exclusive}
    timing_file = ROOT/'target/.local-gate-case-times.json'
    durations = read_json(timing_file) if timing_file.is_file() else {}
    started=time.monotonic()
    report = output/'product/receipt.json'
    try:
        run_shards(output/'product', plan_for(tests, catalog), jobs=args.jobs,
                   durations=durations, env=os.environ, cwd=ROOT)
    finally:
        if report.is_file():
            receipt = read_json(report)
            after = identities(path for path in package.rglob('*') if path.is_file())
            drift = sorted(path for path in before.keys() | after.keys() if before.get(path) != after.get(path))
            receipt.update(kind=args.kind, seconds=time.monotonic()-started, package=str(package),
                           package_files=before, artifact_drift=drift, declared_scope_exclusions=exclusions,
                           complete_plan=False, native_accepted=False, performance_accepted=False)
            if drift:
                receipt['status'] = 'failed'
            atomic_json(output/'receipt.json', receipt)
    print(json.dumps({key:receipt[key] for key in ['status','expected_count','executed_count','artifact_drift']}))
    return 0 if receipt['status']=='passed' else 1

if __name__=='__main__':
    try:
        raise SystemExit(main())
    except (KeyboardInterrupt, GateInterrupted) as error:
        print(error, file=sys.stderr)
        raise SystemExit(RETRY_EXIT) from error
