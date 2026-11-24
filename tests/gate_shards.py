"""Plan, execute and seal independent Python test shards."""

from collections import defaultdict
import json
import os
from pathlib import Path
import sys
import time
import unittest

from acceptance_support import atomic_json, identities, summarize
from backend_test_support import required_backends
from gate_processes import Command, Ownership, process_table
import java_jvm_product_gate as evidence
from scenario_support import one_case


PARALLEL_MODULES = {
    'comment_lifecycle_e2e', 'comment_mixed_e2e', 'comment_ownership_e2e',
    'comment_search_e2e', 'java17_e2e', 'java_graph_storage', 'multilang_analysis_e2e',
    'prepared_inputs_e2e', 'python_comment_e2e', 'python_inputs_test',
    'python_language_e2e', 'rust_comment_e2e', 'rust_graph_e2e', 'rust_language_e2e',
    'typescript_product_e2e',
}
HEAVY_MODULES = {
    'comment_lifecycle_e2e', 'comment_mixed_e2e', 'comment_ownership_e2e',
    'comment_search_e2e', 'java17_e2e', 'java_graph_storage',
}
EXCLUSIVE_CASES = (
    'budget', 'cancel', 'crash', 'deadline', 'exhaustion', 'limit', 'maven',
    'quota', 'reaps', 'timeout', 'two_cargo_workspaces',
)
LANES = ('normal', 'paired-heavy', 'heavy', 'exclusive')
SHARD_LIMIT = 8
SHARD_TIMEOUT = 900


class GateFailure(ValueError):
    pass


class GateInterrupted(GateFailure):
    pass


def require(condition, message):
    if not condition:
        raise GateFailure(message)


def product_jobs():
    value = os.environ.get('CODEANA_TEST_JOBS', '2')
    require(value in ('1', '2'), 'CODEANA_TEST_JOBS must be 1 or 2')
    return int(value)


def read_json(path):
    return json.loads(path.read_text())


def attempt_dir(parent):
    parent.mkdir(parents=True, exist_ok=True)
    number = max((int(path.name) for path in parent.iterdir()
                  if path.is_dir() and path.name.isdecimal()), default=0) + 1
    path = parent/f'{number:04d}'
    path.mkdir()
    return path


def runtime_class(case, exclusive, lanes):
    if case.id() in exclusive:
        return 'exclusive'
    if case.id() in lanes:
        return lanes[case.id()]
    module = case.id().split('.', 1)[0]
    if (module not in PARALLEL_MODULES
            or any(part in case._testMethodName for part in EXCLUSIVE_CASES)):
        return 'exclusive'
    backends = required_backends(case)
    return 'heavy' if module in HEAVY_MODULES or 'java' in backends or len(backends) > 1 else 'normal'


def fixture_groups(cases, exclusive, lanes):
    groups = {}
    for case in cases:
        cls = type(case)
        module = sys.modules[cls.__module__]
        if getattr(module, 'setUpModule', None) or getattr(module, 'tearDownModule', None):
            key = module
        elif (cls.setUpClass.__func__ != unittest.TestCase.setUpClass.__func__
              or cls.tearDownClass.__func__ != unittest.TestCase.tearDownClass.__func__):
            key = cls
        else:
            key = case.id()
        group = groups.setdefault(key, ([], []))
        group[0].append(case.id())
        group[1].append(runtime_class(case, exclusive, lanes))
    for ids, classes in groups.values():
        yield ids, max(classes, key=LANES.index)


def shard_plan(groups, durations):
    shards = []
    for cases, lane in groups:
        if (not shards or shards[-1]['lane'] != lane
                or len(shards[-1]['cases']) + len(cases) > SHARD_LIMIT):
            shards.append(dict(id=f'{len(shards)+1:03d}', lane=lane, cases=[], weight=0))
        shards[-1]['cases'].extend(cases)
        shards[-1]['weight'] += sum(durations.get(case, 1000) for case in cases)
    return shards


def balanced_shard_plan(groups, durations, jobs):
    by_lane = defaultdict(list)
    for ids, lane in groups:
        by_lane[lane].append((ids, sum(durations.get(case, 1000) for case in ids)))
    shards = []
    for lane, weighted in by_lane.items():
        if lane == 'exclusive':
            shards.extend(shard_plan([(ids, lane) for ids, _ in weighted], durations))
            continue
        count = min(jobs, len(weighted))
        bins = [dict(lane=lane, cases=[], weight=0) for _ in range(count)]
        for ids, weight in sorted(weighted, key=lambda group: -group[1]):
            fits = [b for b in bins if not b['cases'] or len(b['cases']) + len(ids) <= SHARD_LIMIT]
            if not fits:
                bins.append(dict(lane=lane, cases=[], weight=0))
                fits = bins[-1:]
            target = min(fits, key=lambda b: (b['weight'], len(b['cases'])))
            target['cases'].extend(ids)
            target['weight'] += weight
        shards.extend(b for b in bins if b['cases'])
    for index, shard in enumerate(shards, start=1):
        shard['id'] = f'{index:03d}'
    return shards


def plan_for(cases, exclusive, *, lanes=None):
    return list(fixture_groups(cases, exclusive, lanes or {}))


def available_shard(pending, active, jobs):
    if jobs == 1:
        return pending[0] if not active and pending else None
    if len(active) >= jobs or any(s['lane'] == 'exclusive' for s in active):
        return None
    heavy = {shard['lane'] for shard in active if shard['lane'] != 'normal'}
    eligible = [s for s in pending if s['lane'] != 'exclusive'
                and (s['lane'] == 'normal' or not heavy
                     or (s['lane'] == 'paired-heavy' and heavy == {'paired-heavy'}))]
    if eligible:
        return max(eligible, key=lambda s: s['weight'])
    return next((s for s in pending if s['lane'] == 'exclusive'), None) if not active else None


def recover_attempts(output):
    pending = {path.parent for path in output.rglob('processes.json')
               if read_json(path).get('processes') or not (path.parent/'result.json').is_file()}
    for directory in sorted(pending, key=lambda path: -len(path.parts)):
        ownership = Ownership(directory)
        survivors = ownership.cleanup()
        require(not survivors, f'{directory}: test processes still running {survivors}')
        ownership.finish_workspace(keep=True)


def verify_evidence(files):
    require(all(digest and Path(path).is_file() for path, digest in files.items())
            and files == identities(files), 'sealed test evidence changed or is missing')


def previous_attempts(parent):
    for path in sorted(parent.glob('*/result.json')):
        yield path, read_json(path)


def reusable_shard(directory, expected):
    passed = None
    for attempt in sorted(directory.glob('[0-9]*')):
        old = attempt/'result.json'
        if old.exists():
            result = read_json(old)
            product = result.get('product')
            if result['status'] == 'passed':
                require(passed is None, f'duplicate passed shard {directory}')
                verify_evidence(result['evidence'])
                require(product and product['expected'] == expected and product['status'] == 'passed',
                        f'shard evidence differs from plan: {directory}')
                passed = result
            elif result.get('primary_status', result['status']) == 'failed':
                raise GateFailure(f'shard assertion or cleanup failed: {attempt}')
        # An interrupted process may already have reported an assertion.
        progress = attempt/'progress.json'
        if progress.exists():
            require(all(item['status'] == 'passed' for item in read_json(progress)['cases']),
                    f'failed case in interrupted shard: {progress}')
    return passed


def finish_shard(shard, path, command, interrupt=False):
    result = command.finish(interrupt)
    receipt = path/'cases.json'
    if receipt.exists():
        result['product'] = read_json(receipt)
    if result['status'] == 'passed':
        product = result.get('product')
        if product and product['expected'] == shard['cases'] and product['status'] == 'passed':
            result['profiles'] = identities(sorted((path/'profiles').glob('*.profraw')))
            result['evidence'] = dict(identities((receipt, Path(result['log']))), **result['profiles'])
        else:
            result.update(status='failed', primary_status='failed', error=f'bad case receipt: {receipt}')
    atomic_json(path/'result.json', result)
    return result


def run_shards(output, groups, *, jobs, durations, env, cwd, timeout=SHARD_TIMEOUT, balanced=False):
    output.mkdir(parents=True, exist_ok=True)
    plan_file = output/'plan.json'
    expected = [case for group, _ in groups for case in group]
    if plan_file.exists():
        frozen = read_json(plan_file)
        require(frozen['groups'] == [[ids, lane] for ids, lane in groups]
                and frozen['expected'] == expected and frozen['jobs'] == jobs
                and frozen.get('balanced', False) == balanced,
                f'case selection, isolation or concurrency changed: {plan_file}')
        shards = frozen['shards']
    else:
        shards = balanced_shard_plan(groups, durations, jobs) if balanced else shard_plan(groups, durations)
        atomic_json(plan_file, dict(jobs=jobs, expected=expected, groups=groups, shards=shards,
                                    balanced=balanced))
    atomic_json(output/'expected-cases.json', expected)
    require(shards and sorted(case for shard in shards for case in shard['cases']) == sorted(expected),
            f'missing or unexpected shards: {plan_file}')
    pending, active, results = [], {}, {}
    reused = []
    started = time.monotonic()
    peak_rss_kib = 0
    peak_active = peak_heavy = 0
    for shard in shards:
        prior = reusable_shard(output/'shards'/shard['id'], shard['cases'])
        if prior:
            results[shard['id']] = prior
            reused.append(shard['id'])
        else:
            pending.append(shard)
    try:
        observed = 0
        while pending or active:
            while (shard := available_shard(pending, [entry[0] for entry in active.values()], jobs)):
                pending.remove(shard)
                path = attempt_dir(output/'shards'/shard['id'])
                atomic_json(path/'selectors.json', shard['cases'])
                child_env = dict(env, CODEANA_TEST_SHARD=shard['id'], CODEANA_TEST_ATTEMPT=path.name)
                if env.get('LLVM_PROFILE_FILE'):
                    profiles = path/'profiles'
                    profiles.mkdir()
                    child_env['LLVM_PROFILE_FILE'] = str(profiles/Path(env['LLVM_PROFILE_FILE']).name)
                command = Command([sys.executable, __file__, path], path, timeout, cwd=cwd, env=child_env)
                active[shard['id']] = (shard, path, command)
            peak_active = max(peak_active, len(active))
            peak_heavy = max(peak_heavy, sum(s['lane'] in ('heavy', 'paired-heavy')
                                            for s, _, _ in active.values()))
            if time.monotonic() >= observed:
                table = process_table()
                owned = set().union(*(command.ownership.observe(table)
                                      for _, _, command in active.values()))
                peak_rss_kib = max(peak_rss_kib, sum(table[pid].rss for pid in owned))
                observed = time.monotonic() + .5
            for key, (shard, path, command) in list(active.items()):
                if command.finished():
                    del active[key]
                    result = finish_shard(shard, path, command)
                    results[key] = result
                    count = len(result.get('product', {}).get('cases', []))
                    print(f'{output.name} shard {key}: {result["status"]}, {count} cases '
                          f'({result["seconds"]:.1f}s)', flush=True)
                    if result['status'] != 'passed':
                        error = result['error'] or result['status']
                        failure = GateInterrupted if result['primary_status'] == 'interrupted' else GateFailure
                        raise failure(f'{output.name} shard {key}: {error}, see {result["log"]}')
            if active:
                time.sleep(.05)
    finally:
        for key, (shard, path, command) in active.items():
            results[key] = finish_shard(shard, path, command, interrupt=True)
        cases = []
        for shard in shards:
            result = results.get(shard['id'], {})
            if result.get('product'):
                cases.extend(result['product']['cases'])
        report = summarize(expected, cases, {}, {})
        if any(result['status'] != 'passed' for result in results.values()):
            report['status'] = 'failed'
        report.update(seconds=round(time.monotonic() - started, 3), jobs=jobs,
                      reused_shards=reused, peak_rss_kib=peak_rss_kib,
                      peak_active_shards=peak_active, peak_heavy_shards=peak_heavy,
                      shards={key: {k: v for k, v in result.items() if k != 'product'}
                              for key, result in results.items()},
                      slowest=sorted(cases, key=lambda item: item.get('elapsed_ms', 0), reverse=True)[:15])
        atomic_json(output/'receipt.json', report)
    require(report['status'] == 'passed', f'case verification failed: {output}')
    return report


def run_cases(directory):
    expected = read_json(directory/'selectors.json')
    tests = [one_case(name) for name in expected]
    evidence.PROGRESS_FILE = directory/'progress.json'
    os.environ['CODEANA_TEST_FAILURE_EVIDENCE'] = str(directory/'failures')
    runner = unittest.TextTestRunner(stream=sys.stdout, verbosity=2, resultclass=evidence.ReceiptResult)
    result = runner.run(unittest.TestSuite(tests))
    for case in result.cases:
        case.update(shard=os.environ['CODEANA_TEST_SHARD'],
                    attempt=int(os.environ['CODEANA_TEST_ATTEMPT']), log=str(directory/'command.log'))
    report = summarize(expected, result.cases, {}, {})
    report['expected'] = expected
    atomic_json(directory/'cases.json', report)
    atomic_json(evidence.PROGRESS_FILE, dict(status=report['status'], cases=result.cases))
    return 0 if report['status'] == 'passed' and result.wasSuccessful() else 1


if __name__ == '__main__':
    raise SystemExit(run_cases(Path(sys.argv[1])))
