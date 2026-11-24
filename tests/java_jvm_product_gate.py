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

from acceptance_support import atomic_json, identities, summarize

ROOT = pathlib.Path(__file__).resolve().parents[1]
PROGRESS_FILE = None
REFERENCE_FILES = []


class ReceiptResult(unittest.TextTestResult):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.cases = []
        self.current = None

    def write_progress(self):
        if PROGRESS_FILE is not None:
            atomic_json(PROGRESS_FILE, dict(status='running', current=self.current, cases=self.cases))

    def startTest(self, test):
        super().startTest(test)
        self.started = time.monotonic_ns()
        self.first_case = len(self.cases)
        self.current = dict(id=test.id(), started_at_ms=time.time_ns() // 1_000_000)
        self.write_progress()

    def stopTest(self, test):
        super().stopTest(test)
        elapsed = round((time.monotonic_ns() - self.started) / 1_000_000, 3)
        phases = getattr(test, 'timings', {})
        for case in self.cases[self.first_case:]:
            case.update(started_at_ms=self.current['started_at_ms'], elapsed_ms=elapsed)
            if phases:
                case['timings_ms'] = {name: round(value, 3) for name, value in phases.items()}
        self.current = None
        self.write_progress()

    def addSuccess(self, test):
        super().addSuccess(test)
        self.cases.append(dict(id=test.id(), status='passed'))

    def addFailure(self, test, err):
        super().addFailure(test, err)
        self.cases.append(dict(id=test.id(), status='failed', error=self._exc_info_to_string(err, test)))
        self.preserve_failure(test)
        self.stream.writeln(self.cases[-1]['error'])
        self.stream.flush()
        self.write_progress()

    def addError(self, test, err):
        super().addError(test, err)
        self.cases.append(dict(id=test.id(), status='failed', error=self._exc_info_to_string(err, test)))
        self.preserve_failure(test)
        self.stream.writeln(self.cases[-1]['error'])
        self.stream.flush()
        self.write_progress()

    def addSubTest(self, test, subtest, err):
        super().addSubTest(test, subtest, err)
        if err is not None and len(self.cases) == self.first_case:
            self.cases.append(dict(id=test.id(), status='failed', error=self._exc_info_to_string(err, test)))
            self.preserve_failure(test)
            self.write_progress()

    def addSkip(self, test, reason):
        super().addSkip(test, reason)
        self.cases.append(dict(id=test.id(), status='skipped', reason=reason))

    def addExpectedFailure(self, test, err):
        super().addExpectedFailure(test, err)
        self.cases.append(dict(id=test.id(), status='known_issue'))

    def addUnexpectedSuccess(self, test):
        super().addUnexpectedSuccess(test)
        self.cases.append(dict(id=test.id(), status='failed', error='unexpected_success'))

    def preserve_failure(self, test):
        output = os.environ.get('CODEANA_TEST_FAILURE_EVIDENCE')
        if output and hasattr(test, 'preserve_failure'):
            case_dir = pathlib.Path(output) / test.id().replace('/', '_')
            try:
                test.preserve_failure(case_dir)
                self.cases[-1]['evidence'] = str(case_dir)
            except Exception as error:
                self.cases[-1]['evidence_error'] = str(error)


def flatten(suite):
    for test in suite:
        if isinstance(test, unittest.TestSuite):
            yield from flatten(test)
        else:
            yield test


def artifact_paths(output):
    return ([p for p in (output / 'runtime').rglob('*') if p.is_file()]
            + [p for p in (ROOT / 'tests').rglob('*') if p.is_file() and '__pycache__' not in p.parts]
            + REFERENCE_FILES)


def main():
    global PROGRESS_FILE, REFERENCE_FILES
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
    PROGRESS_FILE = output / 'progress.json'
    os.environ['CODEANA_JAVA_BACKEND'] = args.backend
    REFERENCE_FILES = []
    from java_product_runtime import prepare
    runtime = prepare(ROOT, output / 'runtime', args.backend,
                      stable_paths=True)
    os.environ['CODEANA_TEST_BIN'] = runtime['binary_directory']
    os.environ['CODEANA_TEST_JAVA_BUNDLE'] = str(output / 'runtime/target/lib/java' / args.backend)
    REFERENCE_FILES += [pathlib.Path(name) for name in runtime.get('application_files', {})]
    REFERENCE_FILES += [pathlib.Path(name) for name in runtime.get('installed_files', {})]
    module = importlib.import_module(dict(graph='java_graph_storage', lifecycle='java_native_lifecycle')[args.group])
    suite = unittest.defaultTestLoader.loadTestsFromModule(module)
    if args.group == 'graph':
        resources = importlib.import_module('java_resource_limits')
        comments = importlib.import_module('comment_search_e2e')
        comment_lifecycle = importlib.import_module('comment_lifecycle_e2e')
        comment_ownership = importlib.import_module('comment_ownership_e2e')
        suite = unittest.TestSuite([suite, unittest.defaultTestLoader.loadTestsFromModule(resources), unittest.defaultTestLoader.loadTestsFromModule(comments), unittest.defaultTestLoader.loadTestsFromModule(comment_lifecycle), unittest.defaultTestLoader.loadTestsFromModule(comment_ownership)])
    all_tests = list(flatten(suite))
    if args.case:
        selected = [test for test in all_tests if any(test.id().endswith('.' + name) for name in args.case)]
        if len(selected) != len(set(args.case)):
            raise ValueError('UNKNOWN_OR_DUPLICATE_CASE_SELECTION')
        suite = unittest.TestSuite(selected)
    expected = [test.id() for test in flatten(suite)]
    (output / 'expected-cases.json').write_text(json.dumps(expected, indent=2) + '\n')
    before = identities(artifact_paths(output))
    started = time.monotonic()
    with (output / 'tests.log').open('w') as log:
        result = unittest.TextTestRunner(stream=log, verbosity=2, resultclass=ReceiptResult).run(suite)
    receipt = summarize(expected, result.cases, before, identities(artifact_paths(output)))
    receipt.update(backend=args.backend, seconds=time.monotonic() - started, sources_and_artifacts=before,
                   native_accepted=False, group=args.group,
                   complete_group_suite=not args.case,
                   complete_group_gate=not args.case and receipt['status']=='passed',
                   complete_fixture_gate=False,
                   total_group_cases=len(all_tests))
    (output / 'receipt.json').write_text(json.dumps(receipt, indent=2) + '\n')
    PROGRESS_FILE.write_text(json.dumps(dict(status=receipt['status'], cases=result.cases), indent=2) + '\n')
    print(json.dumps({k: receipt[k] for k in ['status', 'expected_count', 'executed_count', 'missing', 'duplicate', 'artifact_drift']}))
    return 0 if receipt['status'] == 'passed' else 1


if __name__ == '__main__':
    sys.exit(main())
