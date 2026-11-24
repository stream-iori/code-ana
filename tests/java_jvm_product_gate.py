#!/usr/bin/env python3
"""Run explicit Java product/probe backends with complete case and artifact identity."""
import argparse
import importlib
import json
import os
import pathlib
import subprocess
import sys
import time
import unittest

from acceptance_support import atomic_json, identities, iter_tests, run_with_receipt, summarize

ROOT = pathlib.Path(__file__).resolve().parents[1]


def artifact_paths(output, references):
    return ([p for p in (output / 'runtime').rglob('*') if p.is_file()]
            + [p for p in (ROOT / 'tests').rglob('*') if p.is_file() and '__pycache__' not in p.parts]
            + references)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--evidence', type=pathlib.Path, required=True)
    parser.add_argument('--group', choices=('graph', 'lifecycle'), required=True)
    parser.add_argument('--backend', choices=('jvm', 'native'), default='jvm')
    parser.add_argument('--case', action='append', default=[])
    args = parser.parse_args()
    if args.group == 'lifecycle' and args.backend != 'native':
        parser.error('C ABI lifecycle requires --backend native')
    output = args.evidence.resolve()
    output.mkdir(parents=True, exist_ok=False)
    progress_path = output / 'progress.json'
    os.environ['CODEANA_JAVA_BACKEND'] = args.backend
    from java_product_runtime import prepare
    runtime = prepare(ROOT, output / 'runtime', args.backend,
                      stable_paths=True)
    os.environ['CODEANA_TEST_BIN'] = runtime['binary_directory']
    os.environ['CODEANA_TEST_JAVA_BUNDLE'] = str(output / 'runtime/target/lib/java' / args.backend)
    references = [pathlib.Path(name) for key in ('application_files', 'installed_files')
                  for name in runtime.get(key, {})]
    module = importlib.import_module(dict(graph='java_graph_storage', lifecycle='java_native_lifecycle')[args.group])
    suite = unittest.defaultTestLoader.loadTestsFromModule(module)
    if args.group == 'graph':
        resources = importlib.import_module('java_resource_limits')
        comments = importlib.import_module('comment_search_e2e')
        comment_lifecycle = importlib.import_module('comment_lifecycle_e2e')
        comment_ownership = importlib.import_module('comment_ownership_e2e')
        suite = unittest.TestSuite([suite, unittest.defaultTestLoader.loadTestsFromModule(resources), unittest.defaultTestLoader.loadTestsFromModule(comments), unittest.defaultTestLoader.loadTestsFromModule(comment_lifecycle), unittest.defaultTestLoader.loadTestsFromModule(comment_ownership)])
    all_tests = list(iter_tests(suite))
    if args.case:
        selected = [test for test in all_tests if any(test.id().endswith('.' + name) for name in args.case)]
        if len(selected) != len(set(args.case)):
            raise ValueError('UNKNOWN_OR_DUPLICATE_CASE_SELECTION')
        suite = unittest.TestSuite(selected)
    expected = [test.id() for test in iter_tests(suite)]
    (output / 'expected-cases.json').write_text(json.dumps(expected, indent=2) + '\n')
    before = identities(artifact_paths(output, references))
    started = time.monotonic()
    with (output / 'tests.log').open('w') as log:
        result = run_with_receipt(suite, stream=log, progress_path=progress_path)
    receipt = summarize(expected, result.cases, before, identities(artifact_paths(output, references)))
    receipt.update(backend=args.backend, seconds=time.monotonic() - started, sources_and_artifacts=before,
                   native_accepted=False, group=args.group,
                   complete_group_suite=not args.case,
                   complete_group_gate=not args.case and receipt['status']=='passed',
                   complete_fixture_gate=False,
                   total_group_cases=len(all_tests))
    (output / 'receipt.json').write_text(json.dumps(receipt, indent=2) + '\n')
    atomic_json(progress_path, dict(status=receipt['status'], cases=result.cases))
    print(json.dumps({k: receipt[k] for k in ['status', 'expected_count', 'executed_count', 'missing', 'duplicate', 'artifact_drift']}))
    return 0 if receipt['status'] == 'passed' else 1


if __name__ == '__main__':
    sys.exit(main())
