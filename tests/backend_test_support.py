"""Explicit backend requirements shared by product and distribution gates."""
def requires_backends(*backends):
    def decorate(method):
        method.required_backends = frozenset(backends)
        return method
    return decorate


def required_backends(test):
    return frozenset(getattr(getattr(test, test._testMethodName), 'required_backends',
                             getattr(test, 'required_backends', ())))


def select_cases(tests, backends):
    selected, excluded = [], {}
    for test in tests:
        missing = required_backends(test) - set(backends)
        if missing:
            excluded[test.id()] = 'backend not in declared scope: '+','.join(sorted(missing))
        else:
            selected.append(test)
    return selected, excluded


def run_cases(tests, backends, excluded, evidence_directory=None):
    import json
    import os
    import pathlib
    import subprocess
    import time
    import unittest
    from acceptance_support import atomic_json, identities, run_with_receipt, summarize
    from product_support import ROOT, BIN
    if evidence_directory is None:
        tests = list(tests)
        expected = [test.id() for test in tests]
        print(json.dumps({'required_backends':list(backends), 'declared_scope_exclusions':excluded}), flush=True)
        result = run_with_receipt(unittest.TestSuite(tests))
        return 0 if summarize(expected, result.cases, {}, {})['status']=='passed' else 1
    output = pathlib.Path(evidence_directory).resolve()
    output.mkdir(parents=True, exist_ok=False)
    progress_path = output/'progress.json'
    paths = [ROOT/name for name in subprocess.check_output(['git','ls-files','-co','--exclude-standard'],cwd=ROOT,text=True).splitlines()]
    paths += [path for path in BIN.glob('codeana-*') if path.is_file()]
    if 'java' in backends:
        paths += [path for path in (ROOT/'target/lib/java').rglob('*') if path.is_file()]
        if os.environ.get('CODEANA_TEST_JAVA_BUNDLE'):
            paths += [path for path in pathlib.Path(os.environ['CODEANA_TEST_JAVA_BUNDLE']).rglob('*') if path.is_file()]
    if 'go' in backends:
        sdk = pathlib.Path(os.environ.get('CODEANA_GO_SDK', BIN.parent/'lib/go/current')).resolve()
        paths += [path for path in sdk.rglob('*') if path.is_file()]
    if 'typescript' in backends:
        sdk = pathlib.Path(os.environ['CODEANA_TYPESCRIPT_SDK'])
        paths += [path for path in sdk.rglob('*') if path.is_file()]
    before = identities(paths)
    expected = [test.id() for test in tests]
    (output/'expected-cases.json').write_text(json.dumps(expected,indent=2)+'\n')
    started = time.monotonic()
    from unittest.mock import patch
    with (output/'tests.log').open('w') as log, patch.dict(os.environ, CODEANA_TEST_FAILURE_EVIDENCE=str(output/'failures')):
        result = run_with_receipt(unittest.TestSuite(tests), stream=log, progress_path=progress_path)
    receipt = summarize(expected,result.cases,before,identities(paths))
    receipt.update(required_backends=list(backends),declared_scope_exclusions=excluded,seconds=time.monotonic()-started,complete_plan=False,native_accepted=False,release_accepted=False,performance_accepted=False)
    (output/'receipt.json').write_text(json.dumps(receipt,indent=2)+'\n')
    atomic_json(progress_path, dict(status=receipt['status'], cases=result.cases))
    print(json.dumps({key:receipt[key] for key in ('status','expected_count','executed_count','artifact_drift')}))
    return 0 if receipt['status']=='passed' else 1
