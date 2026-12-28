#!/usr/bin/env python3
"""Read-only batch behavior through the normal CLI and authenticated gRPC service."""
from product_support import debug_fault_test, active_graph
from support.cli_commands import short_ref
import json
import os
import re
import shutil
import contextlib
import sqlite3
import subprocess
import time
import unittest
from unittest.mock import patch

from product_support import BIN, FIX, MockProductHarness


class QueryBatch(MockProductHarness):
    def request(self, plan, filename='batch.json'):
        path = self.root / filename
        path.write_text(json.dumps(plan))
        return [str(BIN / 'codeana-cli'), '--home', str(self.home), '--project', str(self.project),
                'query', 'batch', str(path), '--json']

    def batch(self, plan, code=0):
        process = subprocess.run(self.request(plan), capture_output=True, timeout=15)
        self.assertEqual(process.returncode, code, (process.stderr, self.daemon_log()))
        return json.loads(process.stdout) if process.stdout else process.stderr.decode()

    def resolve_plan(self, **options):
        return dict(branches=[
            dict(name='first', operation='resolve', selector='greet'),
            dict(name='second', operation='source', selector='greet'),
        ], **options)

    def test_default_text_binds_client_checkout_and_links_only_visible_rows(self):
        revision = self.cli('index', 'build')[1]['revision']
        plan = dict(revision=revision, branches=[
            dict(name='related', operation='calls', selector='main', direction='out'),
            dict(name='places', operation='call-sites', selector='main', direction='out'),
        ], join=dict(calls='related', call_sites='places'))
        legacy = self.batch(plan)
        self.assertEqual(len(legacy['data']['links']), 2)

        def read(value, code=0):
            # The daemon inherited the test runner cwd. The relative project
            # belongs to this invocation, including when supplied in the plan.
            argv = self.request(value)
            result = subprocess.run(argv[:3] + argv[5:-1], cwd=self.project,
                                    capture_output=True, text=True, timeout=15)
            self.assertEqual(result.returncode, code, result.stderr)
            self.assertEqual(result.stderr, '')
            self.assertTrue(result.stdout.endswith('end\n'))
            return result.stdout

        text = read(plan)
        self.assertEqual(text.count('revision: ' + revision), 1)
        self.assertIn('branch related (calls): 1 / 1 complete', text)
        self.assertIn('[1] resolved_call', text)
        self.assertIn('branch places (call-sites): 2 / 2 complete', text)
        self.assertIn('[2] call_site', text)
        calls, sites = text.split('branch places (call-sites):', 1)
        underlying = [short_ref(row['id']) for row in legacy['data']['branches'][1]['data']['records']]
        for number, site in enumerate(underlying, 1):
            self.assertRegex(calls, rf'@[^\n]+ places\[{number}\]\n')
            self.assertIn(site, sites)
            self.assertNotIn(site, calls)
        self.assertEqual({line for line in text.splitlines() if line.startswith('link:')},
                         {'link: related[1] -> places[1]', 'link: related[1] -> places[2]'})
        self.assertIn('branch related (calls):', read(dict(plan, project='.')))

        limited = dict(plan, max_records=1)
        bounded = read(limited)
        self.assertIn('branch places (call-sites): 1 / 2 partial', bounded)
        self.assertIn('delivery-limit: records', bounded)
        self.assertIn('link: related[1] -> places[1]', bounded)
        self.assertNotIn('places[2]', bounded)
        bounded_calls = bounded.split('branch places (call-sites):', 1)[0]
        self.assertIn(underlying[1], bounded_calls)

        broad = dict(plan, max_output_bytes=2048, branches=[
            *plan['branches'],
            *[dict(name=f'extra-{n}', operation='call-sites', selector='main') for n in range(6)],
        ])
        bounded = read(broad)
        self.assertLessEqual(len(bounded.encode()), 2048)
        self.assertIn('delivery-limit: bytes', bounded)
        counts = {name: int(count) for name, count in
                  re.findall(r'^branch (\S+) \([^)]*\): (\d+)', bounded, re.M)}
        for left, a, right, b in re.findall(r'^link: (\w+)\[(\d+)\] -> (\w+)\[(\d+)\]', bounded, re.M):
            self.assertLessEqual(int(a), counts[left])
            self.assertLessEqual(int(b), counts[right])

        failed = read(dict(plan, revision='rev_old'), code=1)
        self.assertIn('error: REVISION_CHANGED', failed)
        self.assertIn(f'current-revision: {revision}', failed)
        self.assertNotIn('branch ', failed)

    def batch_in_progress(self, plan):
        self.stop()
        self.start('pause:query_batch_bound')
        process = subprocess.Popen(self.request(plan), stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.addCleanup(self.close_process, process)
        reached = self.home / 'test-fault-reached'
        until = time.monotonic() + 5
        while not reached.exists():
            self.assertIsNone(process.poll())
            self.assertLess(time.monotonic(), until, self.daemon_log())
            time.sleep(.02)
        self.assertEqual(reached.read_text(), 'query_batch_bound')
        return process

    def close_process(self, process):
        if process.poll() is None:
            (self.home / 'test-fault-release').write_text('release')
            process.kill()
            process.communicate(timeout=10)

    def diagnostic_events(self):
        path = self.home / 'logs/daemon.jsonl'
        if not path.is_file():
            return []
        return [json.loads(line) for line in path.read_bytes().splitlines(keepends=True)
                if line.endswith(b'\n')]

    @debug_fault_test
    def test_short_reads_survive_batch_admission_and_execution_saturation(self):
        revision = self.cli('index', 'build')[1]['revision']
        for point, slots, running in [('query_batch_bound', 2, 0),
                                      ('query_batch_branch', 2, 1),
                                      ('query_batch_branch', 3, 2)]:
            with self.subTest(point=point, slots=slots):
                self.stop()
                (self.home / 'test-fault-release').unlink(missing_ok=True)
                (self.home / 'test-fault-reached').unlink(missing_ok=True)
                (self.home / 'config.toml').write_text(
                    f'schema_version=1\nkind="user"\n[limits]\nmax_query_tasks={slots}\n')
                with patch.dict(os.environ, CODEANA_PERFORMANCE_TIMINGS_DIR=str(self.root / 'timings')):
                    self.start(f'pause:{point}')
                children = []
                prefix = f'saturation-{point}-{slots}-'
                try:
                    for n in range(4):
                        plan = self.resolve_plan(revision=revision, request_id=f'{prefix}{n}')
                        children.append(subprocess.Popen(self.request(plan, f'hold-{n}.json'),
                                                         stdout=subprocess.PIPE, stderr=subprocess.PIPE))

                    def events():
                        return [e for e in self.diagnostic_events()
                                if (e.get('request_id') or '').startswith(prefix)]

                    self.wait_until(lambda: sum(e['event'] == 'request_start' for e in events()) == 4,
                                    'four admitted batches')
                    self.wait_until((self.home / 'test-fault-reached').exists, 'batch reached its barrier')
                    if running:
                        self.wait_until(lambda: sum(e.get('phase') == 'branch_queue' for e in events()) >= running,
                                        'branches acquired their execution slots')
                    self.assertIn('QUEUE_BUDGET', self.batch(self.resolve_plan(), code=1))
                    self.assertEqual(self.cli('resolve', 'greet', '--timeout', '2')[1]['revision'], revision)
                    self.assertEqual(sum(e.get('phase') == 'branch_queue' for e in events()), running)
                    self.assertFalse(any(e['event'] == 'branch_end' for e in events()))
                finally:
                    (self.home / 'test-fault-release').touch()
                    for child in children:
                        stdout, stderr = child.communicate(timeout=12)
                        self.assertEqual(child.returncode, 0, stderr)
                        self.assertEqual(json.loads(stdout)['context']['revision'], revision)

    @debug_fault_test
    def test_index_deadline_includes_reader_drain(self):
        old = self.cli('index', 'build')[1]['revision']
        process = self.batch_in_progress(self.resolve_plan(revision=old))
        self.state('edited')
        task = self.cli_record('index', 'build', '--full', '--background', '--timeout', '2')['task']
        try:
            _, terminal = self.cli('task', 'watch', task, code=124)
            self.assertEqual((terminal['code'], terminal['publication']), ('TIMEOUT', 'retained'))
        finally:
            (self.home / 'test-fault-release').touch()
        _, stderr = process.communicate(timeout=10)
        self.assertEqual(process.returncode, 0, stderr)
        self.assertEqual(self.cli('overview')[1]['revision'], old)
        self.assertNotEqual(self.cli('index', 'build', '--full')[1]['revision'], old)

    def test_batch_orders_branches_joins_sites_and_leaves_no_tasks_or_pages(self):
        first = self.cli('index', 'build')[1]['revision']
        plan = dict(revision=first, branches=[
            dict(name='relations', operation='calls', selector='main', direction='out'),
            dict(name='occurrences', operation='call-sites', selector='main', direction='out'),
        ], join=dict(calls='relations', call_sites='occurrences'), request_id='join-fixture')
        result = self.batch(plan)
        self.assertEqual(result, self.batch(plan))
        self.assertEqual(result['context']['revision'], first)
        self.assertEqual([b['name'] for b in result['data']['branches']], ['relations', 'occurrences'])
        for branch in result['data']['branches']:
            self.assertEqual(branch['context']['revision'], first)
            self.assertTrue(branch['evidence']['enumeration'])
        relation, sites = [b['data']['records'] for b in result['data']['branches']]
        self.assertEqual(len(relation), 1)
        self.assertEqual({link['site_id'] for link in result['data']['links']}, set(relation[0]['sites']))
        self.assertEqual(len(result['data']['links']), len(sites))
        self.assertGreater(len(sites), 0)
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db, db:
            self.assertEqual(db.execute('SELECT count(*) FROM tasks').fetchone()[0], 1)
            self.assertEqual(db.execute("SELECT count(*) FROM objects WHERE kind='page'").fetchone()[0], 0)
        plan['max_records'] = 1
        limited = self.batch(plan)
        self.assertTrue(limited['data']['partial'])
        self.assertEqual(limited['data']['branches'][1]['delivery']['state'], 'partial')
        self.assertEqual(limited['data']['branches'][1]['delivery_limit'], 'records')
        self.assertEqual(len(limited['data']['links']), 1)
        plan.pop('max_records')
        plan['max_output_bytes'] = 2450
        limited = self.batch(plan)
        self.assertTrue(limited['data']['partial'])
        self.assertIn('bytes', {branch.get('delivery_limit') for branch in limited['data']['branches']})
        delivered = {site['id'] for site in limited['data']['branches'][1]['data']['records']}
        self.assertTrue(all(link['site_id'] in delivered for link in limited['data']['links']))
        plan['branches'][1]['name'] = 'relations'
        self.assertIn('BATCH_INVALID_PLAN', self.batch(plan, code=2))

    def test_revision_guard_rejects_a_moved_head_through_all_query_entries(self):
        first = self.cli('index', 'build')[1]['revision']
        self.state('edited')
        current = self.cli('index', 'build', '--full')[1]['revision']
        changed = {'expected': first, 'current': current}
        self.assertNotEqual(first, current)

        query = ('resolve', 'greet', '--revision', first)
        records, direct = self.cli(*query, code=1)
        self.assertEqual(records, [])
        task = self.cli_record(*query, '--background')['task']
        records, watched = self.cli('task', 'watch', task, code=1)
        self.assertEqual(records, [])
        batch = self.batch(self.resolve_plan(revision=first, request_id='guarded-batch'), code=1)
        self.assertEqual((batch['data']['branches'], batch['data']['links'], batch['context']['revision']), ([], [], ''))
        for terminal in (direct, watched, self.task(task)['terminal'], {**batch['status'], **batch['context'], **batch['error']}):
            self.assertEqual(terminal['code'], 'REVISION_CHANGED')
            self.assertEqual(terminal['revision_change'], changed)
            self.assertEqual(terminal['exit_code'], 1)
            self.assertEqual(terminal['revision'], '')

        text = self.cli(*query, text=True, raw=True, code=1)
        self.assertIn(f'expected-revision: {first}\n', text)
        self.assertIn(f'current-revision: {current}\n', text)
        self.assertEqual(self.batch(self.resolve_plan(revision=current))['context']['revision'], current)

        events = []
        log = self.home / 'logs/daemon.jsonl'

        def batch_finished():
            if log.is_file():
                events[:] = [json.loads(line) for line in log.read_bytes().splitlines(keepends=True)
                             if line.endswith(b'\n') and b'"guarded-batch"' in line]
            return any(event['event'] == 'request_end' for event in events)

        self.wait_until(batch_finished, 'revision guard trace')
        self.assertEqual([event['data'] for event in events if event['event'] == 'revision_changed'], [changed])
        self.assertFalse(any(event['event'] == 'branch_end' for event in events))

    @debug_fault_test
    def test_first_index_exposes_no_graph_until_publication(self):
        first_query = self.batch(self.resolve_plan(), code=1)
        self.assertEqual(first_query['error']['code'], 'NO_INDEX')
        self.assertFalse(first_query['data']['branches'])
        self.stop()
        self.start('pause:before_publish')
        task = self.cli_record('index', 'build', '--full', '--background')['task']
        try:
            self.wait_until((self.home / 'test-fault-reached').exists, 'first index ready to publish')
            self.assertEqual(self.cli('resolve', 'greet', code=1)[1]['code'], 'NO_INDEX')
            pending = self.batch(self.resolve_plan(), code=1)
            self.assertEqual(pending['error']['code'], 'NO_INDEX')
            self.assertFalse(pending['data']['branches'])
            self.assertTrue(self.cli('search', 'text', 'hello')[0])
        finally:
            (self.home / 'test-fault-release').touch()
        receipt = self.wait_task(task, 'terminal')['terminal']
        self.assertEqual(receipt['publication'], 'published')
        self.assertTrue(receipt['manifest'])
        self.assertEqual(self.batch(self.resolve_plan())['context']['revision'], receipt['revision'])

    def test_diagnostics_records_batch_branches_and_background_windows(self):
        self.stop()
        with patch.dict(os.environ, CODEANA_PERFORMANCE_TIMINGS_DIR=str(self.root / 'timings')):
            self.start()
            revision = self.cli('index', 'build')[1]['revision']
            self.batch(self.resolve_plan(revision=revision, request_id='batch-trace'))
            self.cli('storage', 'gc', '--apply')
        path = self.home / 'logs/daemon.jsonl'
        until = time.monotonic() + 3
        while True:
            events = [json.loads(line) for line in path.read_text().splitlines()]
            batch = [e for e in events if e.get('request_id') == 'batch-trace']
            if any(e['event'] == 'request_end' for e in batch) and any(
                e['event'] == 'gc' and e.get('operation') == 'gc' for e in events
            ):
                break
            self.assertLess(time.monotonic(), until, events[-12:])
            time.sleep(.02)
        branches = [e for e in batch if e['event'] == 'branch_end']
        self.assertEqual({e['branch'] for e in branches}, {'first', 'second'})
        self.assertEqual({e['revision'] for e in branches}, {revision})
        self.assertTrue(all(e['start_ns'] <= e['end_ns'] for e in branches))
        publication = next(e for e in events if e['event'] == 'publication' and e['revision'] == revision)
        self.assertTrue(publication['data']['published'])
        self.assertLessEqual(publication['data']['acquired_ns'], publication['data']['commit_ns'])
        self.assertIn('capture', {e.get('phase') for e in events})
        self.assertNotIn('greet', json.dumps(batch))

    @debug_fault_test
    def test_writer_waits_for_pinned_batch_and_rejects_new_graph_queries(self):
        old = self.cli('index', 'build')[1]['revision']
        plan = self.resolve_plan()
        plan['branches'][1]['source_mode'] = 'archive'
        process = self.batch_in_progress(plan)
        self.state('edited')
        task = self.cli_record('index', 'build', '--full', '--background')['task']
        try:
            def updating():
                attempt = subprocess.run(
                    [str(BIN/'codeana-cli'), '--home', str(self.home), '--project', str(self.project),
                     'resolve', 'greet', '--json'], capture_output=True, text=True, timeout=4)
                result = json.loads(attempt.stdout)
                if result['error'] and result['error']['code'] == 'INDEX_UPDATING':
                    self.assertFalse(result['data']['records'])
                    return True
                self.assertEqual(result['context']['revision'], old, result)
                return False
            self.wait_until(updating, 'writer waits with graph admission closed')
            pending = self.batch(self.resolve_plan(), code=1)
            self.assertEqual(pending['error']['code'], 'INDEX_UPDATING')
            self.assertTrue(self.cli('search', 'text', 'class App')[0])
        finally:
            (self.home / 'test-fault-release').touch()
        stdout, stderr = process.communicate(timeout=12)
        self.assertEqual(process.returncode, 0, stderr)
        result = json.loads(stdout)
        self.assertEqual(result['context']['revision'], old)
        self.assertTrue(all(branch['context']['revision'] == old for branch in result['data']['branches']))
        self.assertIn('hello', result['data']['branches'][1]['data']['records'][0]['text'])
        terminal = self.wait_task(task, 'terminal')['terminal']
        self.assertEqual(terminal['publication'], 'published')
        self.assertNotEqual(terminal['revision'], old)
        self.assertEqual(self.batch(self.resolve_plan())['context']['revision'], terminal['revision'])

    @debug_fault_test
    def test_expired_batch_records_timeout_for_each_unstarted_branch(self):
        old = self.cli('index', 'build')[1]['revision']
        process = self.batch_in_progress(self.resolve_plan(revision=old, deadline_seconds=1,
                                                           request_id='batch-timeout'))
        time.sleep(1.05)
        (self.home / 'test-fault-release').write_text('release')
        stdout, stderr = process.communicate(timeout=10)
        self.assertEqual(process.returncode, 0, stderr)
        result = json.loads(stdout)
        self.assertTrue(result['data']['partial'])
        self.assertEqual([b['error']['code'] for b in result['data']['branches']], ['TIMEOUT', 'TIMEOUT'])
        self.stop()
        events = [json.loads(line) for line in (self.home / 'logs/daemon.jsonl').read_text().splitlines()]
        terminal = next(e for e in events if e['event'] == 'request_end' and e.get('request_id') == 'batch-timeout')
        self.assertEqual(terminal['data']['outcome'], 'timeout')
        self.assertEqual(terminal['data']['result']['failed_branches'], 2)

    @debug_fault_test
    def test_caller_disconnect_releases_batch_without_persisting_events(self):
        old = self.cli('index', 'build')[1]['revision']
        process = self.batch_in_progress(self.resolve_plan(revision=old))
        process.terminate()
        process.communicate(timeout=10)
        (self.home / 'test-fault-release').write_text('release')
        until = time.monotonic() + 5
        while self.cli_record('daemon', 'status')['active_tasks']:
            self.assertLess(time.monotonic(), until, self.daemon_log())
        self.assertEqual(self.batch(self.resolve_plan())['context']['revision'], old)
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db, db:
            self.assertEqual(db.execute('SELECT count(*) FROM tasks').fetchone()[0], 1)

    def test_strict_uses_final_delivery_and_keeps_branch_evidence(self):
        revision = self.cli('index', 'build')[1]['revision']
        full = self.resolve_plan(revision=revision)
        limited = dict(branches=[dict(name='sites', operation='call-sites', selector='main')], max_records=1)
        failed = self.resolve_plan()
        failed['branches'][1]['selector'] = 'does_not_exist'
        for plan, expected in [(full, 0), (limited, 3), (failed, 3), (dict(full, revision='missing'), 1)]:
            for fmt in ('text', 'json'):
                with self.subTest(plan=plan, fmt=fmt):
                    args = self.request(plan)
                    if fmt == 'text':
                        args.pop()
                    result = subprocess.run([*args, '--strict'], capture_output=True, timeout=15)
                    self.assertEqual(result.returncode, expected, result.stdout)
                    self.assertEqual(result.stderr, b'')
                    if fmt == 'json' and expected != 1:
                        receipt = json.loads(result.stdout)
                        self.assertEqual(receipt['data']['partial'], expected == 3)
                        self.assertTrue(receipt['data']['branches'][0]['data']['records'])
                    elif fmt == 'text':
                        self.assertTrue(result.stdout)
        self.assertIn('BATCH_INVALID_PLAN', self.batch(dict(full, strict=True), code=2))
        self.assertIn('MAIN', self.batch(dict(full, scope='main'), code=2))

    def test_limited_branch_keeps_the_other_branches_and_evidence(self):
        revision = self.cli('index', 'build')[1]['revision']
        with (self.project / '.code-ana/config.toml').open('a') as config:
            config.write('\n[resources.query]\nmax_work=160\n')
        plan = self.resolve_plan(revision=revision, request_id='branch-budget')
        plan['branches'][1]['selector'] = 'src/App.java'
        result = self.batch(plan)
        first, second = result['data']['branches']
        self.assertIsNone(first['error'])
        self.assertEqual(len(first['data']['records']), 1)
        self.assertEqual(second['error']['code'], 'COMPUTATION_LIMIT')
        self.assertFalse(second['evidence']['enumeration'])
        self.assertIsNone(second['delivery']['total'])
        self.assertLessEqual(second['evidence']['resource_usage']['limits']['max_work'], 80)
        text = subprocess.run(self.request(plan)[:-1], capture_output=True, text=True, timeout=15)
        self.assertEqual(text.returncode, 0, text.stderr)
        self.assertIn('branch first (resolve): 1 / 1 complete', text.stdout)
        self.assertIn('enumeration: limited', text.stdout)
        self.assertIn('next: refine this branch at the returned revision', text.stdout)
        strict = subprocess.run([*self.request(plan), '--strict'], capture_output=True, timeout=15)
        self.assertEqual(strict.returncode, 3, strict.stderr)
        self.assertEqual(json.loads(strict.stdout)['data']['branches'][0]['data']['records'], first['data']['records'])
        self.assertEqual(second['next'], 'refine_branch')
        self.assertIn('resource-usage', text.stdout)
        self.assertIn('COMPUTATION_LIMIT', text.stdout)

    def test_default_index_slot_is_shared_by_projects_and_batch_reads_remain_available(self):
        revision = self.cli('index', 'build')[1]['revision']
        second = self.root / 'another-project'
        shutil.copytree(FIX / 'java/base', second)
        self.state('hang')
        first = self.cli_record('index', 'build', '--background')['task']
        try:
            self.wait_task(first)
            started = subprocess.run([
                str(BIN / 'codeana-cli'), '--home', str(self.home), '--project', str(second),
                'index', 'build', '--background', '--json',
            ], capture_output=True, timeout=8)
            self.assertEqual(started.returncode, 0, started.stderr)
            queued = json.loads(started.stdout)['data']['records'][0]['task']
            self.assertEqual(self.task(queued)['state'], 'queued')
            self.assertEqual(self.batch(self.resolve_plan(revision=revision))['context']['revision'], revision)
        finally:
            self.cli('task', 'cancel', first)
        self.assertEqual(self.wait_task(queued, 'terminal')['terminal']['publication'], 'published')


if __name__ == '__main__':
    unittest.main()
