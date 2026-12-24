#!/usr/bin/env python3
"""Regression tests for gate selection, process ownership and reusable evidence."""

import os
from argparse import Namespace
from pathlib import Path
import subprocess
import sys
import tempfile
from tempfile import TemporaryDirectory
import time
import unittest
from unittest.mock import patch

import stability_soak
from acceptance_support import atomic_json
from coverage_support import (ROOT, changes, coverage_summary, read_go, read_jacoco, read_lcov,
                              rust_test_lines, source_scope)
from e2e.cli_model import offline_tests
from contract.graph_snapshot_tests import GraphSnapshot
from product_plan import check_inventory, freeze, plan_stages, verify_stage
from gates import local
from gates.preflight import check_products, check_registration
from gate_processes import Command, Ownership, Process, process_table
from gate_shards import (GateFailure, available_shard, balanced_shard_plan, plan_for, product_jobs,
                         read_json, recover_attempts, run_shards, shard_plan)
from local_test_gate import (BACKENDS, CLI_CONTRACT_PATHS, PRODUCT_LANES, LocalGate, backend_scope,
                             backend_scope_for_path, configure_profile_counters, docs_only,
                             run_python_suite, selected_suite, needs_checkpoint_tests, needs_maven_export_tests)
from scenario_support import Scenario, group_cases, one_case, scenarios, verify_required


CASES = """
import os
from pathlib import Path
import time
import unittest

class Cases(unittest.TestCase):
    def test_pass(self):
        pass

    def test_timed(self):
        marker = Path(os.environ['GATE_TEST_MARKER'])
        if not marker.exists():
            marker.touch()
            time.sleep(60)

    def test_fail(self):
        with self.subTest(value=3):
            self.fail('original assertion')

    def rendezvous(self, own, peer):
        root = Path(os.environ['GATE_TEST_MARKER']).parent
        (root / own).touch()
        end = time.monotonic() + 3
        while not (root / peer).exists():
            self.assertLess(time.monotonic(), end, 'other shard did not run concurrently')
            time.sleep(.01)

    def test_pair_a(self):
        self.rendezvous('a', 'b')

    def test_pair_b(self):
        self.rendezvous('b', 'a')

    def test_parallel_fail(self):
        self.rendezvous('a', 'b')
        self.fail('parallel assertion')

    def test_parallel_wait(self):
        self.rendezvous('b', 'a')
        time.sleep(60)
"""


class SelectionTests(unittest.TestCase):
    def test_local_selection_merges_modules_and_broadens_unmapped_changes(self):
        paths = ['crates/application/src/worker_service/session.rs',
                 'crates/application/src/worker_capacity.rs', 'crates/storage/src/graph_recovery.rs']
        chosen = local.select(paths + ['docs/delivery.md'])
        self.assertFalse(chosen['expanded_to_pr'])
        self.assertIn('worker_capacity::', chosen['filters'])
        self.assertIn('tests::recovery_', chosen['filters'])
        self.assertEqual(len(chosen['products']), 5)
        for path in ['crates/storage/src/lib.rs', 'proto/worker.proto', 'lang-java-adaptor/X.java',
                     'crates/storage/src/worker.rs', 'crates/application/src/worker_unknown.rs']:
            self.assertTrue(local.select(paths + [path])['expanded_to_pr'])
        self.assertEqual(local.focus_for('crates/cli/src/commands.rs'), 'cli')
        self.assertEqual(local.focus_for('docs/delivery.md'), 'docs')
        for name, focus in local.FOCUS.items():
            for module in focus.modules:
                self.assertEqual(local.focus_for('crates/' + module + '.rs'), name)

    def test_unmapped_local_change_preserves_pr_coverage_and_backend_scope(self):
        paths = ['crates/storage/src/lib.rs', 'crates/application/src/worker_service.rs']
        with (TemporaryDirectory(dir=ROOT/'target') as directory,
              patch('local_test_gate.changes', return_value=('base', paths, {paths[0]: {42}})),
              patch.object(LocalGate, 'java_tools')):
            args = Namespace(profile='local', base='HEAD', evidence=Path(directory)/'evidence')
            gate = LocalGate(args)
            self.assertEqual(gate.configure(), ({'rust'}, BACKENDS))
            self.assertFalse(gate.targeted)
            self.assertEqual(gate.result['selection']['reasons'][paths[0]], 'pr')
            before, _ = gate.product_stages(BACKENDS)
            self.assertEqual(before['smoke'], ('smoke', BACKENDS))

    def test_preflight_rejects_conflicting_isolation(self):
        case = next(row.selector for row in scenarios() if row.group == 'fast' and row.exclusive)
        with patch.dict(PRODUCT_LANES, {case: 'normal'}), self.assertRaisesRegex(GateFailure, 'exclusive'):
            check_products()

    def test_no_empty_or_invalid_local_result(self):
        with self.assertRaisesRegex(GateFailure, 'BASE'):
            local.select([])
        with self.assertRaises(GateFailure):
            local.check_products(['wrong.selector'])
        case = dict(id='tasks::foo', status='passed')
        local.check_filters(['tasks::'], [case])
        for cases in [[], [case, case], [dict(case, status='skipped')], [dict(case, id='other_tasks::foo')]]:
            with self.assertRaises(GateFailure):
                local.check_filters(['tasks::'], cases)

    def test_rust_registration_requires_exactly_one_current_name(self):
        rows = [Scenario('fifo', 'rust', 'unit', 'capacity::fifo')]
        entry = 'capacity::fifo: test\n'
        other = ''.join(value + 'case: test\n' for focus in local.FOCUS.values() for value in focus.filters)
        self.assertEqual(check_registration(rows, other + entry), {'fifo': 'capacity::fifo'})
        for listing in ['', 'session::fifo: test', entry * 2, 'capacity::fifo: benchmark']:
            with self.subTest(listing=listing), self.assertRaisesRegex(GateFailure, 'capacity::fifo'):
                check_registration(rows, other + listing)
        with self.assertRaisesRegex(GateFailure, 'no Rust test'):
            check_registration(rows, entry)

    def test_release_retains_database_failures_and_excludes_debug_faults(self):
        from release_fixture_gate import select_release_cases
        from rust_graph_e2e import GraphProduct
        lost_ack = GraphProduct('test_terminal_commit_lost_ack_is_idempotent')
        transient = GraphProduct('test_terminal_persistence_retries_without_reexecuting')
        selected, excluded = select_release_cases([lost_ack, transient])
        self.assertEqual(selected, [transient])
        self.assertEqual(set(excluded), {lost_ack.id()})

    def test_index_delivery_changes_run_checkpoint_cases(self):
        self.assertTrue(needs_checkpoint_tests(['lang-rust-adaptor/src/extract/batch.rs']))
        self.assertTrue(needs_checkpoint_tests(['crates/worker-runtime/src/session.rs']))
        self.assertTrue(needs_maven_export_tests(['crates/application/src/maven_inputs/process.rs']))
        self.assertFalse(needs_maven_export_tests(['crates/query/src/lib.rs']))
        self.assertTrue(needs_checkpoint_tests(['crates/application/src/indexing/execution/delivery.rs']))
        for path in ['task_runner.rs', 'task_runner/terminal.rs', 'worker/analysis.rs']:
            self.assertTrue(needs_checkpoint_tests(['crates/application/src/' + path]))
        self.assertFalse(needs_checkpoint_tests(['crates/query/src/lib.rs']))

    def test_product_shards_default_to_two_jobs_with_serial_override(self):
        with patch.dict(os.environ, {}, clear=True):
            self.assertEqual(product_jobs(), 2)
        with patch.dict(os.environ, CODEANA_TEST_JOBS='1'):
            self.assertEqual(product_jobs(), 1)

    def test_git_worktree_smoke_runs_serial_even_with_two_jobs_requested(self):
        def passed_cases(_output, groups, **_options):
            cases = [dict(id=case, status='passed') for group, _lane in groups for case in group]
            return {'status': 'passed', 'cases': cases, 'executed_count': len(cases)}

        for group, backends, jobs in [('smoke', BACKENDS, 1), ('fast', {'rust'}, 2), ('full', BACKENDS, 2)]:
            with self.subTest(group=group), TemporaryDirectory() as directory:
                with patch('local_test_gate.run_shards', side_effect=passed_cases) as run:
                    run_python_suite(Path(directory), group, backends, jobs=2, durations={}, env={})
                self.assertEqual(run.call_args.kwargs['jobs'], jobs)
                self.assertEqual(run.call_args.kwargs['balanced'], jobs == 2)

    def test_route_docs_explicit_backends_and_unknown_inputs(self):
        self.assertTrue(docs_only(['README.md', 'docs/modules/runtime.md']))
        self.assertFalse(docs_only(['docs/test-matrix.toml']))
        self.assertFalse(docs_only(['lang-java-adaptor/README.md']))
        self.assertEqual(backend_scope(['crates/java-worker/src/lib.rs']), {'java'})
        self.assertEqual(backend_scope(['crates/typescript-worker/src/lib.rs',
                                        'lang-python-adaptor/worker/src/main.rs']), {'typescript', 'python'})
        self.assertEqual(backend_scope(['crates/application/src/new.rs']), BACKENDS)
        self.assertEqual(backend_scope(['scripts/new_backend_helper.py']), BACKENDS)
        self.assertEqual(backend_scope([*CLI_CONTRACT_PATHS, 'docs/contracts.md']), set())
        self.assertEqual(backend_scope([*CLI_CONTRACT_PATHS, 'crates/storage/src/lib.rs']), BACKENDS)
        self.assertEqual(backend_scope([*CLI_CONTRACT_PATHS, 'crates/java-worker/src/lib.rs']), {'java'})
        self.assertEqual(backend_scope_for_path('README.md'), (set(), 'documentation'))
        self.assertEqual(source_scope('crates/cli/src/command_contract.rs'), ('rust', 'cli'))

    def test_scope_routes_both_ends_of_git_rename(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)

            def git(*args):
                subprocess.run(['git', '-C', root, *args], check=True, capture_output=True)

            git('init')
            old = 'crates/java-worker/src/fixture.rs'
            new = 'crates/typescript-worker/src/fixture.rs'
            for name in (old, new):
                (root/name).parent.mkdir(parents=True)
            (root/old).write_text('fn example() {}\n')
            git('add', old)
            git('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
                '-c', 'commit.gpgsign=false', 'commit', '-m', 'base')
            git('mv', old, new)
            _, paths, changed = changes(root, 'HEAD')
            self.assertEqual(set(paths), {old, new})
            self.assertEqual(backend_scope(paths), {'java', 'typescript'})
            self.assertEqual(local.select(paths)['reasons'], {old: 'pr', new: 'pr'})
            self.assertEqual(changed, {new: set()})
            (root/'untracked.py').write_text('pass\n')
            _, paths, _ = changes(root, 'HEAD')
            self.assertIn('untracked.py', paths)
            self.assertEqual(backend_scope(paths), BACKENDS)

    def test_inventory_catches_missing_and_duplicate_cases(self):
        for group, scope in [('fast', {'rust'}), ('smoke', BACKENDS), ('full', BACKENDS)]:
            tests, rows, _ = selected_suite(group, scope)
            check_inventory(group, tests)
            ids = {test.id() for test in tests}
            self.assertFalse({row.selector for row in rows} - ids)
            self.assertFalse(ids - PRODUCT_LANES.keys())
            for invalid in (tests[1:], tests + tests[:1]):
                with self.assertRaises(GateFailure):
                    check_inventory(group, invalid)

    def test_checkpoint_pr_uses_backend_dependencies(self):
        for backend in BACKENDS:
            with self.subTest(backend=backend):
                tests, _, exclusions = selected_suite('checkpoints', {backend})
                self.assertEqual({t._testMethodName for t in tests}, {
                    {'java': 'test_resumes_one_reactor', 'rust': 'test_rust_crate_worlds',
                     'python': 'test_python_worlds', 'typescript': 'test_typescript_program', 'go': 'test_go_unit'}[backend]})
                self.assertTrue(all(exclusions.values()))
        tests, _, excluded = selected_suite('checkpoints', BACKENDS)
        self.assertFalse(excluded)
        self.assertIn('test_resumes_at_durable_boundaries', [t._testMethodName for t in tests])

    def test_partial_smoke_and_checkpoint_evidence_are_reused_once(self):
        stages = {}
        for group in ('fast', 'smoke', 'checkpoints', 'full'):
            tests, rows, _ = selected_suite(group, {'rust'} if group == 'fast' else BACKENDS)
            stages[group] = (tests, {r.selector for r in rows if r.exclusive}, 'same')
        plan = plan_stages(stages)
        physical = [i for stage in plan.values() for i in stage['execute']]
        logical = {i for stage in plan.values() for i in stage['expected']}
        self.assertCountEqual(physical, logical)
        key = 'index_checkpoint_e2e.IndexCheckpoint.test_resumes_at_durable_boundaries'
        for group in ('full', 'checkpoints'):
            self.assertEqual(plan[group]['reuse'][key], 'smoke')
        with TemporaryDirectory() as folder:
            freeze(Path(folder), stages)
            stages['full'] = (*stages['full'][:2], 'different profile')
            self.assertFalse(plan_stages(stages)['full']['reuse'])
            with self.assertRaises(GateFailure):
                freeze(Path(folder), stages)

    def test_scheduler_never_overlaps_exclusive_or_two_heavy_shards(self):
        groups = [(['h1'], 'heavy'), (['n'], 'normal'), (['h2'], 'heavy'), (['e'], 'exclusive')]
        h1, normal, h2, exclusive = shard_plan(groups, {'h2': 4000})
        self.assertEqual(available_shard([h1, normal, h2, exclusive], [], 2), h2)
        self.assertEqual(available_shard([h1, normal, exclusive], [h2], 2), normal)
        self.assertIsNone(available_shard([h1, exclusive], [h2], 2))
        self.assertIsNone(available_shard([normal], [exclusive], 2))
        self.assertEqual(available_shard([exclusive], [], 2), exclusive)
        self.assertEqual(available_shard([h1, h2], [], 1), h1)

    def test_two_heavy_shards_overlap_only_when_both_are_audited(self):
        first, ordinary, second, exclusive = shard_plan([
            (['first'], 'paired-heavy'), (['ordinary'], 'heavy'),
            (['second'], 'paired-heavy'), (['exclusive'], 'exclusive'),
        ], {})
        self.assertEqual(available_shard([ordinary, second, exclusive], [first], 2), second)
        self.assertIsNone(available_shard([first, second, exclusive], [ordinary], 2))
        self.assertIsNone(available_shard([ordinary, exclusive], [first], 2))

    def test_shards_keep_shared_fixture_together(self):
        shared = [f'shared{i}' for i in range(10)]
        groups = [([f'test{i}'], 'normal') for i in range(9)] + [(shared, 'heavy')]
        plan = shard_plan(groups, {})
        self.assertEqual([len(shard['cases']) for shard in plan], [8, 1, 10])
        self.assertEqual(plan[-1]['cases'], shared)

    def test_balanced_shards_keep_shared_fixtures_and_protect_exclusive_cases(self):
        class Fixture(unittest.TestCase):
            @classmethod
            def setUpClass(cls):
                pass

            def test_first(self):
                pass

            def test_second(self):
                pass

        ids = [Fixture(name).id() for name in ('test_first', 'test_second')]
        groups = plan_for([Fixture('test_first'), Fixture('test_second')], {ids[1]},
                          lanes=dict.fromkeys(ids, 'paired-heavy'))
        self.assertEqual(groups, [(ids, 'exclusive')])
        work = [(['long'], 'normal'), (['short', 'shared'], 'normal'), (['other'], 'normal')]
        plan = balanced_shard_plan(groups + work, {'long': 3000}, 2)
        self.assertEqual([(s['cases'], s['weight']) for s in plan], [
            (ids, 2000), (['long'], 3000), (['short', 'shared', 'other'], 3000),
        ])


class StabilityTests(unittest.TestCase):
    def test_modes_use_the_same_checks_and_detect_runtime_replacement(self):
        self.assertEqual(stability_soak.DURATIONS, {'stability': 135, 'stress': 300, 'soak': 7200})
        for mode, seconds in stability_soak.DURATIONS.items():
            with (self.subTest(mode=mode), TemporaryDirectory() as directory,
                  patch('stability_soak.stable_path_lock'),
                  patch('stability_soak.require_inactive_runtime'),
                  patch('stability_soak.JavaProductHarness', spec_set=True),
                  patch('stability_soak.sample') as sample,
                  patch('stability_soak.runtime_hashes', side_effect=[{'sdk': 'old'}, {'sdk': 'new'}]),
                  patch.dict(os.environ, CODEANA_JAVA_BACKEND='native')):
                output = Path(directory)/'attempt'
                with self.assertRaisesRegex(GateFailure, 'SDK changed'):
                    stability_soak.run(output, seconds, mode)
                sample.assert_called_once()
                result = read_json(output/'receipt.json')
                self.assertEqual(result['status'], 'failed')
                self.assertEqual(result['mode'], mode)
                self.assertEqual(result['interval_seconds'], 1 if mode == 'stress' else 12)

    def test_shutdown_rejects_missing_graph_and_unfinished_tasks(self):
        import sqlite3
        from contextlib import closing
        with TemporaryDirectory() as directory:
            home = Path(directory)
            with self.assertRaisesRegex(GateFailure, 'missing graph'):
                stability_soak.check_databases(home)
            graph = home/'projects'/'example'/'facts.db'
            graph.parent.mkdir(parents=True)
            with closing(sqlite3.connect(graph)) as db:
                db.execute('CREATE TABLE facts (id INTEGER)')
            with closing(sqlite3.connect(home/'catalog.db')) as db:
                db.execute('CREATE TABLE tasks (finished INTEGER)')
                db.execute('INSERT INTO tasks VALUES (NULL)')
                db.commit()
                with self.assertRaisesRegex(GateFailure, 'unfinished tasks'):
                    stability_soak.check_databases(home)
                db.execute('UPDATE tasks SET finished=1')
                db.commit()
            stability_soak.check_databases(home)


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='codeana-gate-tests-')
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.output = self.root/'report'
        (self.root/'gate_fixture.py').write_text(CASES)
        self.env = dict(os.environ, PYTHONPATH=str(self.root), PYTHONDONTWRITEBYTECODE='1',
                        GATE_TEST_MARKER=str(self.root/'interrupted'))

    def test_reuse_checks_sealed_case_profiles_and_context(self):
        receipt = self.run_suite([('test_pass','normal')])
        receipt['context'] = 'sealed'
        atomic_json(self.output/'receipt.json',receipt)
        case = receipt['cases'][0]
        stage = dict(expected=[case['id']], reuse={case['id']: 'report'}, repeat={}, context='sealed')
        def validate(profile=False):
            return verify_stage(self.root, 'full', stage, [], instrumented=profile)
        self.assertEqual(validate()['logical_count'], 1)
        with self.assertRaises(GateFailure):
            validate(True)
        stage['context'] = 'changed'
        with self.assertRaises(GateFailure):
            validate()
        stage['context'] = 'sealed'
        Path(case['log']).write_text('tampered')
        with self.assertRaises(GateFailure):
            validate()

    def run_suite(self, methods, timeout=3):
        groups = [([f'gate_fixture.Cases.{method}'], lane) for method, lane in methods]
        return run_shards(self.output, groups, jobs=1, durations={}, env=self.env, cwd=ROOT,
                          timeout=timeout)

    def test_independent_heavy_shards_run_in_two_processes(self):
        groups = [([f'gate_fixture.Cases.test_pair_{suffix}'], 'paired-heavy') for suffix in 'ab']
        report = run_shards(self.output, groups, jobs=2, durations={}, env=self.env, cwd=ROOT,
                            timeout=8, balanced=True)
        self.assertEqual(report['status'], 'passed')
        self.assertEqual(report['peak_active_shards'], 2)
        self.assertEqual(report['peak_heavy_shards'], 2)
        with self.assertRaisesRegex(GateFailure, 'concurrency changed'):
            run_shards(self.output, groups, jobs=1, durations={}, env=self.env, cwd=ROOT)

    def test_parallel_failure_cleans_up_the_other_shard(self):
        groups = [([f'gate_fixture.Cases.test_parallel_{name}'], 'normal') for name in ('fail', 'wait')]
        with self.assertRaisesRegex(GateFailure, 'shard 001: failed'):
            run_shards(self.output, groups, jobs=2, durations={}, env=self.env, cwd=ROOT,
                       timeout=8, balanced=True)
        report = read_json(self.output/'receipt.json')
        self.assertEqual(report['shards']['001']['status'], 'failed')
        self.assertEqual(report['shards']['002']['status'], 'interrupted')
        self.assertEqual(report['shards']['002']['surviving_processes'], [])
        self.assertIn('parallel assertion', Path(report['shards']['001']['log']).read_text())

    def test_timeout_uses_new_attempt_and_reuses_sealed_shard(self):
        methods = [('test_pass', 'normal'), ('test_timed', 'exclusive')]
        with self.assertRaisesRegex(GateFailure, 'TIMEOUT'):
            self.run_suite(methods, timeout=1)
        first = self.output/'shards/001/0001'
        passed = read_json(first/'result.json')
        interrupted = self.output/'shards/002/0001'
        self.assertEqual(read_json(interrupted/'result.json')['status'], 'interrupted')
        self.assertEqual(read_json(interrupted/'progress.json')['current']['id'],
                         'gate_fixture.Cases.test_timed')
        recover_attempts(self.output)
        resumed = self.run_suite(methods)
        self.assertEqual(resumed['reused_shards'], ['001'])
        self.assertEqual([case['attempt'] for case in resumed['cases']], [1, 2])
        self.assertEqual(read_json(first/'result.json'), passed)
        self.assertTrue(all(case['elapsed_ms'] >= 0 for case in resumed['cases']))
        (first/'command.log').write_text('replaced evidence')
        with self.assertRaisesRegex(GateFailure, 'sealed test evidence changed'):
            self.run_suite(methods)

    def test_preserve_original_assertion_and_disallow_resume(self):
        methods = [('test_fail', 'normal')]
        with self.assertRaises(GateFailure):
            self.run_suite(methods)
        result = read_json(self.output/'shards/001/0001/result.json')
        self.assertIn('original assertion', result['product']['cases'][0]['error'])
        with self.assertRaisesRegex(GateFailure, 'hard assertion'):
            self.run_suite(methods)

    def test_cleanup_detached_descendant_leaves_unrelated_process(self):
        directory = self.root/'attempt'
        directory.mkdir()
        program = '''
import pathlib, subprocess, sys, time
child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'], start_new_session=True)
pathlib.Path(sys.argv[1]).write_text(str(child.pid))
time.sleep(60)
'''
        unrelated = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'])
        self.addCleanup(unrelated.wait, 5)
        self.addCleanup(unrelated.terminate)
        pid_file = directory/'child.pid'
        command = Command([sys.executable, '-c', program, pid_file], directory, 2, cwd=ROOT, env=self.env)
        try:
            while not command.finished():
                command.ownership.observe(process_table())
                time.sleep(.05)
        finally:
            result = command.finish()
        self.assertEqual(result['error'], 'TIMEOUT')
        self.assertEqual(result['surviving_processes'], [])
        self.assertNotIn(int(pid_file.read_text()), process_table())
        self.assertIsNone(unrelated.poll())

    def test_process_identity_does_not_follow_reused_pid(self):
        atomic_json(self.root/'processes.json', dict(leader=42, processes={'42': 'old'}))
        guard = Ownership(self.root)
        table = {
            42: Process(42, 1, 42, 1, 'new', 'other'),
            99: Process(99, 1, 99, 1, 'now', f'/gate/codeana-daemon --home {guard.work}/test/home'),
            100: Process(100, 99, 100, 1, 'now', 'worker'),
        }
        self.assertEqual(guard.observe(table), {99, 100})

    def test_release_restores_hidden_paths_after_process_death(self):
        import typescript_release_e2e as release

        binary = self.root/'target/debug/codeana-cli'
        binary.parent.mkdir(parents=True)
        binary.write_bytes(b'original debug bytes')
        source = self.root/'lang-typescript-adaptor/source.go'
        source.parent.mkdir()
        source.write_text('package fixture\n')
        self.output.mkdir()
        marker = self.output/'hidden'
        program = '''
from pathlib import Path
import sys
import time
import typescript_release_e2e as release
release.ROOT, output = map(Path, sys.argv[1:3])
with release.hide_development(output, {}):
    (output/'hidden').touch()
    time.sleep(60)
'''
        process = subprocess.Popen([sys.executable, '-c', program, self.root, self.output],
                                   env=dict(self.env, PYTHONPATH=str(ROOT/'tests')))
        try:
            until = time.monotonic() + 5
            while not marker.exists() and process.poll() is None and time.monotonic() < until:
                time.sleep(.05)
            self.assertTrue(marker.exists())
            self.assertFalse(binary.exists())
            self.assertFalse(source.exists())
        finally:
            if process.poll() is None:
                process.kill()
            process.wait(timeout=5)
        saved = self.output/'development-paths'
        self.assertTrue((saved/'moves.json').is_file())
        binary.write_bytes(b'recreated path')
        with patch.object(release, 'ROOT', self.root):
            with self.assertRaisesRegex(ValueError, 'original path was recreated'):
                release.restore_development(saved)
            self.assertEqual(binary.read_bytes(), b'recreated path')
            binary.unlink()
            release.restore_development(saved)
        self.assertEqual(binary.read_bytes(), b'original debug bytes')
        self.assertEqual(source.read_text(), 'package fixture\n')
        self.assertFalse((saved/'moves.json').exists())


class GateTests(unittest.TestCase):
    def test_continuous_product_profiles_keep_existing_rust_flags(self):
        for key, separator in [('RUSTFLAGS', ' '), ('CARGO_ENCODED_RUSTFLAGS', '\x1f')]:
            with self.subTest(key=key), patch('local_test_gate.PLATFORM', 'darwin-arm64'):
                env = {key: '-Cdebuginfo=1'}
                self.assertEqual(configure_profile_counters(env), '%c')
                self.assertEqual(env[key].split(separator), [
                    '-Cdebuginfo=1',
                    '-Clink-arg=-Wl,-sectalign,__DATA,__llvm_prf_cnts,0x4000',
                    '-Clink-arg=-Wl,-sectalign,__DATA,__llvm_prf_bits,0x4000',
                    '-Clink-arg=-Wl,-sectalign,__DATA,__llvm_prf_data,0x4000',
                ])
        with patch('local_test_gate.PLATFORM', 'linux-x86_64'):
            env = {}
            self.assertEqual(configure_profile_counters(env), '')
            self.assertEqual(env, {})

    def test_registered_python_scenarios_load_exactly_once(self):
        rows = [row for row in scenarios() if row.group in ('fast','full','smoke','release-ts')]
        self.assertEqual([one_case(row.selector).id() for row in rows], [row.selector for row in rows])

    def test_missing_duplicate_and_skipped_requirements_fail(self):
        rows = [Scenario('first', 'fast', 'integration', 'suite.Test.test_first')]
        passed = dict(id=rows[0].selector, status='passed')
        self.assertEqual(verify_required(rows, [passed])['status'], 'passed')
        for actual in ([], [passed, passed], [dict(passed, status='skipped')]):
            self.assertEqual(verify_required(rows, actual)['status'], 'failed')

    def test_shared_changes_require_all_real_backends(self):
        self.assertEqual(backend_scope(['crates/storage/src/lib.rs']), BACKENDS)
        self.assertEqual(backend_scope(['crates/typescript-worker/src/lib.rs']), {'typescript'})
        self.assertEqual(backend_scope(['lang-python-adaptor/worker/src/main.rs']), {'python'})
        self.assertEqual(backend_scope(['docs/delivery.md']), set())
        cases, excluded = group_cases(scenarios(), {'smoke'}, {'typescript'})
        self.assertEqual([case.id for case in cases], ['backend-js-ts', 'typescript-abi-input-bounds', 'archive-typescript-package',
                                                         'typescript-scoped-source', 'typescript-reference-roles'])
        self.assertIn('backend-mixed-worktree', excluded)

    def test_coverage_counts_exact_boundaries_per_module(self):
        with TemporaryDirectory() as directory:
            base = Path(directory)
            lcov = base/'rust.lcov'
            source = 'crates/application/src/fixture.rs'
            lcov.write_text(f'SF:{source}\n' +
                            '\n'.join(f'DA:{number},{int(number > 1)}' for number in range(1, 13)) +
                            f'\nend_of_record\nSF:{source}\nDA:2,0\nend_of_record\n')
            reports = read_lcov(lcov, 'rust')
            passing = coverage_summary(reports, {source:set(range(1, 11))})
            self.assertEqual(passing['modules']['rust/application']['percent'], 90)
            self.assertEqual(passing['below_threshold'], [])
            failing = coverage_summary(reports, {source:set(range(1, 10))})
            self.assertEqual(failing['below_threshold'], ['rust/application'])
            missing = 'crates/storage/src/fixture.rs'
            self.assertEqual(coverage_summary(reports, {missing:{3}})['unmapped_files'], [missing])

    def test_go_blocks_and_java_branch_counts(self):
        with TemporaryDirectory() as directory:
            base = Path(directory)
            out = base/'go.out'
            name = 'github.com/microsoft/typescript-go/codeana/engine/fixture.go'
            out.write_text(f'mode: atomic\n{name}:1.1,3.1 1 4\n{name}:3.1,4.2 2 0\n'
                           f'{name}:1.1,3.1 1 0\n')
            reports = read_go(out)
            go = next(iter(reports))
            self.assertEqual(coverage_summary(reports, {go:{3}})['below_threshold'], ['go/engine'])
            self.assertEqual(coverage_summary(reports, {go:{2}})['below_threshold'], [])
            xml = base/'coverage.xml'
            xml.write_text('<report><package name="fixture"><sourcefile name="Sample.java">'
                           '<line nr="2" ci="1" mi="0" cb="1" mb="2"/>'
                           '</sourcefile></package></report>')
            groups = coverage_summary(read_jacoco(xml, 'analysis-core'))['modules']
            java = groups['java/analysis-core']
            self.assertEqual((java['branches_covered'], java['branches_total']), (1, 3))

    def test_declaration_only_rust_needs_no_mapping_but_missing_executable_code_fails(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            source = 'lang-rust-adaptor/src/lib.rs'
            file = root/source
            file.parent.mkdir(parents=True)
            declarations = (
                '//! Rust producer\npub const ADAPTER_VERSION: &str = "adapter-v6";\n'
                'mod producer;\npub use producer::{analyze, Analysis};\n'
            )
            file.write_text(declarations)
            summary = coverage_summary({}, {source:{2}}, root=root)
            self.assertEqual(summary['unmapped_files'], [])
            self.assertEqual(summary['modules']['rust/rust-adaptor']['total'], 0)
            file.write_text(declarations + 'fn analyze() { produce(); }\n')
            summary = coverage_summary({}, {source:{2, 5}}, root=root)
            self.assertEqual(summary['unmapped_files'], [source])

    def test_rust_coverage_excludes_test_only_items_and_keeps_adjacent_code(self):
        fixture = '\n'.join(['#[cfg(test)]', 'mod tests {', '    #[test]', '    fn test() {',
                             '        let sample = r#"', '}', '"#;', '    }', '}',
                             'fn production() { helper(); }', '#[cfg(test)]', 'mod tests_from_file;',
                             'fn followed() { helper(); }'])
        self.assertEqual(rust_test_lines(fixture), set(range(1, 10)) | {11, 12})

    def test_diff_includes_worktree_and_untracked_lines_and_routes_deleted_paths(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            def git(*args):
                subprocess.run(['git', '-C', str(root), '-c', 'user.name=Fixture',
                                '-c', 'user.email=fixture@example.test', '-c', 'commit.gpgsign=false',
                                *args], check=True, capture_output=True)
            git('init')
            src = root/'crates/application/src'
            src.mkdir(parents=True)
            (src/'lib.rs').write_text('first\nsecond\nthird\n')
            (src/'gone.rs').write_text('gone\n')
            git('add', '.')
            git('commit', '-m', 'baseline')
            (src/'lib.rs').write_text('first\nsecond changed\n')
            (src/'new.rs').write_text('inserted\n')
            (src/'gone.rs').unlink()
            _, paths, diff = changes(root, 'HEAD')
            self.assertIn('crates/application/src/gone.rs', paths)
            self.assertEqual(local.select(paths)['reasons']['crates/application/src/gone.rs'], 'pr')
            self.assertEqual(diff, {'crates/application/src/lib.rs':{2},
                                    'crates/application/src/new.rs':{1}})



def load_tests(loader, tests, pattern):
    tests.addTests(loader.loadTestsFromModule(offline_tests))
    return tests


if __name__ == '__main__':
    unittest.main(verbosity=2)
