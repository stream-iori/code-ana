"""Small standard-library gate helpers; no product parser or normalizer oracle."""
import collections
from functools import partial
import hashlib
import json
import os
import pathlib
import re
import signal
import subprocess
import time
import unittest
import xml.etree.ElementTree as ET


def sha256(path):
    digest = hashlib.sha256()
    with pathlib.Path(path).open('rb') as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b''):
            digest.update(chunk)
    return digest.hexdigest()


def identities(paths):
    return {str(path): sha256(path) if pathlib.Path(path).is_file() else None for path in paths}


def summarize(expected, cases, before, after):
    expected = list(expected)
    counts = collections.Counter(case['id'] for case in cases)
    expected_duplicate = sorted(key for key,count in collections.Counter(expected).items() if count != 1)
    missing = sorted(set(expected) - counts.keys())
    duplicate = sorted(key for key, count in counts.items() if count != 1)
    unexpected = sorted(counts.keys() - set(expected))
    drift = sorted(key for key in before.keys() | after.keys() if before.get(key) != after.get(key))
    passed = bool(expected) and not (expected_duplicate or missing or duplicate or unexpected or drift)
    passed = passed and all(case['status'] == 'passed' for case in cases)
    return dict(status='passed' if passed else 'failed', expected_count=len(expected),
                executed_count=len(cases), missing=missing, duplicate=duplicate,
                unexpected=unexpected, expected_duplicate=expected_duplicate, artifact_drift=drift, cases=cases)


def read_surefire(paths):
    cases = []
    for path in paths:
        for node in ET.parse(path).getroot().iter('testcase'):
            status = 'passed'
            if node.find('failure') is not None or node.find('error') is not None:
                status = 'failed'
            elif node.find('skipped') is not None:
                status = 'skipped'
            reported_id = node.attrib['classname'] + '#' + node.attrib['name']
            # JUnit adds injected argument types (e.g. @TempDir Path) to @Test names.
            # Invocation suffixes remain distinct; duplicates still fail the gate.
            name = re.sub(r'\([\w\s.,?<>\[\]]*\)$', '', node.attrib['name'])
            cases.append(dict(id=node.attrib['classname'] + '#' + name, reported_id=reported_id,
                              status=status, report=str(path),
                              elapsed_ms=round(float(node.get('time', 0)) * 1000, 3)))
    return cases


def run_command(command, log, timeout, *, cwd=None, env=None):
    log = pathlib.Path(log)
    log.parent.mkdir(parents=True, exist_ok=True)
    started = time.monotonic()
    result = dict(command=list(map(str, command)), status='failed', exit_code=None)
    with log.open('wb') as output:
        try:
            process = subprocess.Popen(command, cwd=cwd, env=env, stdout=output,
                                       stderr=subprocess.STDOUT, start_new_session=True)
        except OSError as error:
            result.update(status='blocked', error=str(error))
        else:
            try:
                result['exit_code'] = process.wait(timeout=timeout)
                result['status'] = 'passed' if result['exit_code'] == 0 else 'failed'
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                result.update(exit_code=process.wait(), error='TIMEOUT')
    result.update(seconds=time.monotonic() - started, log=str(log), log_sha256=sha256(log))
    return result


def atomic_bytes(path, body):
    path = pathlib.Path(path)
    if path.is_symlink():
        raise ValueError('ACCEPTANCE_SYMLINK: ' + str(path))
    temporary = path.with_name(path.name + '.tmp-' + str(os.getpid()))
    descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(descriptor, 'wb') as stream:
            stream.write(body)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
        descriptor = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)
    finally:
        temporary.unlink(missing_ok=True)


def atomic_json(path, value):
    atomic_bytes(path, (json.dumps(value, ensure_ascii=False, indent=2) + '\n').encode())


class ReceiptResult(unittest.TextTestResult):
    def __init__(self, *args, progress_path, **kwargs):
        super().__init__(*args, **kwargs)
        self.progress_path = progress_path
        self.cases = []
        self.current = None

    def write_progress(self):
        if self.progress_path is not None:
            atomic_json(self.progress_path, dict(status='running', current=self.current, cases=self.cases))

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


def iter_tests(suite):
    for test in suite:
        if isinstance(test, unittest.TestSuite):
            yield from iter_tests(test)
        else:
            yield test


def run_with_receipt(suite, *, stream=None, progress_path=None):
    result_factory = partial(ReceiptResult, progress_path=progress_path)
    return unittest.TextTestRunner(stream=stream, verbosity=2, resultclass=result_factory).run(suite)
