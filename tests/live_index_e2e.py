#!/usr/bin/env python3
"""Worktree replacement, archived Git comparisons and periodic refresh."""
from product_support import active_revisions
import json
import contextlib
import sqlite3
import shutil
import subprocess
import sys
import time
import unittest

from product_support import BIN, ROOT, MockProductHarness
from rust_language_e2e import RustHarness

sys.path.insert(0, str(ROOT / 'scripts'))
from diagnostic_log import daemon_records


class WorktreeIndex(MockProductHarness):
    def git(self, *args):
        return subprocess.check_output(
            ['git', '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.test', *args],
            cwd=self.project, text=True).strip()

    def test_retention_windows_and_quota_keep_committed_graphs_readable(self):
        request = ('index', '--background', '--request-id', 'retained-request')
        task = self.cli_record(*request)['task']
        terminal = self.wait_task(task, 'terminal')['terminal']
        now = int(time.time())
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db, db:
            db.execute('UPDATE tasks SET finished=? WHERE id=?', (now - 2 * 86400, task))
        self.assertEqual(self.task(task)['state'], 'expired')
        self.assertIn('TASK_EVENTS_EXPIRED', self.cli('task', 'watch', task, code=1, raw=True))
        self.assertEqual(self.cli_record(*request)['task'], task)
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db, db:
            db.execute('UPDATE tasks SET finished=? WHERE id=?', (now - 31 * 86400, task))
        self.assertIn('TASK_NOT_FOUND', self.cli('task', 'status', task, code=1, raw=True))
        self.assertEqual(self.cli('resolve', 'greet')[1]['revision'], terminal['revision'])
        fresh = self.cli_record(*request)['task']
        self.assertNotEqual(fresh, task)
        updated = self.wait_task(fresh, 'terminal')['terminal']
        self.assertEqual(updated['manifest'], terminal['manifest'])
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db, db:
            db.execute("UPDATE retention_usage SET bytes=? WHERE kind='task'", (512 << 20,))
            db.execute("UPDATE retention_usage SET bytes=? WHERE kind='page'", (1 << 30,))
        self.assertIn('TASK_RETENTION_BUDGET', self.cli('index', code=1, raw=True))
        _, rejected_page = self.cli('call-sites', 'greet', '--direction', 'in', '--max-records', '1', code=1)
        self.assertEqual((rejected_page['code'], rejected_page['cursor']), ('PAGE_RETENTION_BUDGET', ''))
        self.assertEqual(self.cli('resolve', 'greet')[1]['revision'], updated['revision'])

    def test_replay_over_quota_saves_a_compact_receipt(self):
        self.require_debug_faults()
        for index in range(450):
            path = self.project / 'src' / f'Extra{index}.java'
            path.write_text(f'class Extra{index} {{}} // replaymarker ' + 'evidence ' * 140 + '\n')
        self.stop()
        self.start('pause:before_capture')
        command = [str(BIN / 'codeana-cli'), '--home', str(self.home),
                   '--project', str(self.project), 'search-text', 'replaymarker', '--max-records', '1000',
                   '--background', '--format', 'json', '--max-output-bytes', '1048576']
        with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as process:
            try:
                self.wait_until((self.home / 'test-fault-reached').exists, 'text query registered before capture')
                with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db, db:
                    db.execute("UPDATE retention_usage SET bytes=? WHERE kind='task'", (512 << 20,))
            finally:
                (self.home / 'test-fault-release').touch()
                stdout, stderr = process.communicate(timeout=30)
            self.assertEqual(process.returncode, 0, (stdout, stderr))
        task = json.loads(stdout)['records'][0]['task']
        terminal = self.wait_task(task, 'terminal')['terminal']
        self.assertEqual(terminal['code'], 'TASK_REPLAY_BUDGET')
        self.assertIn('TASK_REPLAY_BUDGET', self.cli('task', 'watch', task, code=1, raw=True))

    def test_failed_refresh_reports_stale_across_restart_and_batch(self):
        self.require_debug_faults()
        stale_line = 'stale: Workspace changes confirmed. Change scope is unknown.'
        old = self.cli('index')[1]['revision']
        self.stop()
        self.start('error:before_publish')
        app = self.project / 'src/App.java'
        base_source = app.read_bytes()
        self.state('edited')
        self.assertNotEqual(app.read_bytes(), base_source)
        guarded = ('resolve', 'greet', '--revision', old)
        pending = json.loads(self.cli(*guarded, raw=True))
        self.assertEqual(pending['result']['revision'], old)
        self.assertNotIn('stale', pending['delivery']['context'])
        self.assertNotIn('stale:', self.cli(*guarded, '--format', 'text', raw=True))

        self.cli('index', '--full', code=1)
        self.assertEqual(self.cli('overview')[1]['revision'], old)
        config = self.project / '.code-ana/config.toml'
        original = config.read_text()
        config.write_text(original + '\n[resources.query]\nmax_work=1\n')
        guarded_text = ('search-text', 'greet', '--revision', old)
        background = self.cli_record(*guarded_text, '--background')['task']
        for args in (guarded_text, ('task', 'watch', background)):
            page = json.loads(self.cli(*args, raw=True))
            self.assertEqual(page['result']['code'], 'COMPUTATION_LIMIT')
            self.assertEqual(page['result']['revision'], old)
            self.assertTrue(page['delivery']['context']['stale'])
        config.write_text(original)
        empty = ('search-code', 'absolutelyMissing')
        empty_json = self.cli(*empty, raw=True)
        self.assertTrue(json.loads(empty_json)['delivery']['context']['stale'])
        self.assertEqual(empty_json.count('"stale"'), 1)
        empty_text = self.cli(*empty, '--format', 'text', raw=True)
        self.assertEqual(empty_text.splitlines()[:2], [f'revision: {old}', stale_line])
        self.assertEqual(empty_text.count('stale:'), 1)
        self.assertIn('No matches in the current index.', empty_text)
        live_empty = self.cli('search-text', 'absolutelyMissing', '--revision', old,
                              '--format', 'text', raw=True)
        self.assertIn(stale_line, live_empty)
        self.assertIn('No matches in the worktree capture.', live_empty)
        self.assertNotIn('No matches in the current index.', live_empty)
        archived_empty = self.cli('search-text', 'absolutelyMissing', '--revision', old,
                                  '--source-mode', 'archive', '--format', 'text', raw=True)
        self.assertIn('No matches in the archived source.', archived_empty)
        config = self.project / '.code-ana/config.toml'
        original = config.read_text()
        config.write_text(original + '\n[resources.query]\nmax_work=1\n')
        try:
            limited = json.loads(self.cli('search-code', 'greet', raw=True))
            self.assertEqual(limited['result']['code'], 'COMPUTATION_LIMIT')
            self.assertEqual(limited['result']['revision'], old)
            self.assertTrue(limited['delivery']['context']['stale'])
            self.assertEqual(limited['records'], [])
            limited_text = self.cli('search-code', 'greet', '--format', 'text', raw=True)
            self.assertEqual(limited_text.splitlines()[:2], [f'revision: {old}', stale_line])
            self.assertNotIn('No matches', limited_text)

            config.write_text(original + '\n[resources.query]\nmax_payload_bytes=1\n')
            unbound = json.loads(self.cli('search-code', 'greet', '--revision', old, raw=True))
            self.assertEqual(unbound['result']['code'], 'COMPUTATION_LIMIT')
            self.assertEqual(unbound['result']['revision'], '')
            self.assertNotIn('stale', unbound['delivery']['context'])
            self.assertEqual(unbound['records'], [])
            self.assertNotIn('stale:', self.cli('search-code', 'greet', '--revision', old,
                                               '--format', 'text', raw=True))
        finally:
            config.write_text(original)
        plan = self.root / 'batch.json'
        plan.write_text(json.dumps({'branches': [
            {'name': 'lookup', 'operation': 'resolve', 'selector': 'greet'}
        ]}))
        batch = json.loads(subprocess.check_output(
            [str(BIN / 'codeana-cli'), '--home', str(self.home), '--project', str(self.project),
             'query-batch', str(plan), '--format', 'json']))
        self.assertTrue(batch['stale'])
        self.assertEqual(json.dumps(batch).count('"stale"'), 1)
        batch_text = subprocess.check_output(
            [str(BIN / 'codeana-cli'), '--home', str(self.home), '--project', str(self.project),
             'query-batch', str(plan)])
        self.assertEqual(batch_text.count(b'stale:'), 1)
        self.assertIn(b'branch lookup (resolve):', batch_text)
        page = json.loads(self.cli('call-sites', 'greet', '--direction', 'in',
                                   '--max-records', '1', raw=True))
        cursor = page['delivery']['cursor']
        self.assertTrue(cursor)
        self.stop()
        self.start()
        self.assertTrue(json.loads(self.cli('resolve', 'greet', raw=True))['delivery']['context']['stale'])

        published = self.cli('index', '--full')[1]
        self.assertEqual(published['publication'], 'published')
        current = published['revision']
        self.assertNotEqual(current, old)
        current_result = json.loads(self.cli('resolve', 'greet', '--revision', current, raw=True))
        self.assertEqual(current_result['result']['revision'], current)
        self.assertNotIn('stale', current_result['delivery']['context'])
        moved = json.loads(self.cli(*guarded, code=1, raw=True))
        self.assertEqual(moved['result']['code'], 'REVISION_CHANGED')
        self.assertEqual(moved['result']['revision_change'], {'expected': old, 'current': current})
        self.assertEqual(moved['records'], [])
        self.assertNotIn('stale', moved['delivery']['context'])
        self.assert_reclaimed(old)
        saved_page = json.loads(self.cli('call-sites', '--cursor', cursor, raw=True))
        self.assertTrue(saved_page['delivery']['context']['stale'])
        self.assertEqual(saved_page['result']['revision'], old)

    def test_manual_index_captures_its_own_inputs_after_a_periodic_capture(self):
        self.require_debug_faults()
        baseline = self.cli('index')[1]
        self.stop()
        (self.home / 'config.toml').write_text(
            'schema_version=1\nkind="user"\n[[daemon.index_refresh]]\n'
            f'project={json.dumps(str(self.project))}\ninterval_seconds=4\n')
        self.state('edited')
        self.start('pause:before_publish')
        try:
            self.wait_until((self.home / 'test-fault-reached').exists, 'periodic capture reached publication')
            with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
                [(periodic,)] = db.execute("SELECT id FROM tasks WHERE request_id LIKE 'periodic-index_%'").fetchall()
            response = json.loads(self.cli('call-sites', 'greet', '--direction', 'in', raw=True))
            self.assertEqual(response['result']['revision'], baseline['revision'])
            self.assertTrue(response['delivery']['context']['stale'])
            self.assertEqual(len(response['records']), 2)

            self.state('base')
            manual = self.cli_record('index', '--background', '--request-id', 'manual-after-periodic')['task']
            self.assertEqual(self.task(manual)['state'], 'queued')
        finally:
            (self.home / 'test-fault-release').touch()

        observed = self.wait_task(periodic, 'terminal')['terminal']
        requested = self.wait_task(manual, 'terminal')['terminal']
        self.assertEqual(observed['publication'], 'published')
        self.assertNotEqual(observed['manifest'], baseline['manifest'])
        self.assertEqual(requested['publication'], 'published')
        self.assertNotEqual(requested['revision'], observed['revision'])
        self.assertEqual(requested['manifest'], baseline['manifest'])
        rows, terminal = self.cli('source', 'greet', '--source-mode', 'archive', '--revision', requested['revision'])
        self.assertEqual(terminal['revision'], requested['revision'])
        self.assertIn('hello', rows[0]['text'])

    def test_cancelled_transfer_keeps_owner_across_restart(self):
        self.require_debug_faults()
        self.git('init')
        self.git('add', '-A', '-f')
        self.git('-c', 'commit.gpgsign=false', 'commit', '-m', 'first')
        sha = self.git('rev-parse', 'HEAD')
        root = self.project
        other = self.root/'other'
        self.git('worktree', 'add', '--detach', str(other), sha)
        first = self.cli('index')[1]['revision']
        graph, = self.home.glob('projects/*/facts.db')
        inode = graph.stat().st_ino
        self.project = other
        self.cli('index', code=1)
        self.assertTrue(self.cli('search-text', 'hello')[0])
        self.stop()
        self.start('error:before_graph_commit')
        self.cli('index', '--activate', code=1)
        self.project = root
        self.assertEqual(self.cli('overview')[1]['revision'], first)
        self.stop()
        self.start('pause:before_graph_commit')
        self.project = other
        task = self.cli_record('index', '--activate', '--background')['task']
        try:
            self.wait_until((self.home/'test-fault-reached').exists, 'owner transfer before commit')
            rows, _ = self.cli('compare', sha, sha)
            self.assertEqual(rows[0]['graph']['reason'], 'index_updating')
            self.project = root
            _, pending = self.cli('overview', code=1)
            self.assertEqual(pending['code'], 'INDEX_UPDATING')
            self.cli('task', 'cancel', task)
        finally:
            (self.home/'test-fault-release').touch()
        terminal = self.wait_task(task, 'terminal')['terminal']
        self.assertEqual(terminal['code'], 'CANCELLED')
        self.stop()
        self.start()
        self.project = root
        self.assertEqual(self.cli('overview')[1]['revision'], first)
        self.project = other
        _, denied = self.cli('overview', code=1)
        self.assertEqual(denied['code'], 'INACTIVE_CHECKOUT')
        self.cli('index', '--activate', '--expected-revision', 'incorrect', code=1)
        published = self.cli('index', '--activate', '--expected-revision', first)[1]
        self.assertEqual(published['publication'], 'published')
        self.assertEqual(self.cli('overview')[1]['revision'], published['revision'])
        self.assertEqual(list(self.home.glob('projects/*/facts.db')), [graph])
        self.assertEqual(graph.stat().st_ino, inode)
        self.project = root
        self.cli('overview', code=1)
        self.stop()
        (self.home/'config.toml').write_text(
            'schema_version=1\nkind="user"\n' +
            ''.join('[[daemon.index_refresh]]\nproject=' + json.dumps(str(path)) +
                    '\ninterval_seconds=2\n' for path in (root, other))
        )
        self.start()
        self.wait_until(lambda: self.refresh_skipped('inactive_checkout'), 'old checkout timer skipped')
        def timer_projects():
            with contextlib.closing(sqlite3.connect(self.home/'catalog.db')) as db:
                return {json.loads(body)['project'] for (body,) in db.execute(
                    "SELECT request FROM tasks WHERE request_id LIKE 'periodic-index_%'"
                )}
        self.wait_until(lambda: bool(timer_projects()), 'active checkout refreshed')
        self.assertEqual(timer_projects(), {str(other.resolve())})


    def test_timer_schedules_two_worktrees_and_keeps_daemon_resident(self):
        another = self.root / 'another'
        shutil.copytree(self.project, another)
        first = self.project
        self.cli('index')
        self.stop()
        (self.home / 'config.toml').write_text(
            'schema_version=1\nkind="user"\n[daemon]\nidle_timeout_seconds=1\n' +
            ''.join('[[daemon.index_refresh]]\nproject=' + json.dumps(str(path)) +
                    '\ninterval_seconds=2\n' for path in (first, another))
        )
        self.start('pause:before_publish')

        def jobs():
            with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
                return [json.loads(row[0]) for row in db.execute(
                    "SELECT request FROM tasks WHERE request_id LIKE 'periodic-index_%'"
                )]

        paused = self.home / 'test-fault-reached'
        # Hold a manual refresh while the timer checks both worktrees.
        self.cli('index', '--full', '--background')
        try:
            self.wait_until(paused.exists, 'manual refresh ready to publish')
            for reason in ('refresh_in_progress', 'unindexed'):
                self.wait_until(lambda: self.refresh_skipped(reason), reason)
            self.assertIsNone(self.daemon.poll())
            self.assertEqual(jobs(), [])
        finally:
            (self.home / 'test-fault-release').write_text('release')
        self.project = another
        self.cli('index')
        def submitted_worktrees():
            return {e['data']['worktree'] for e in daemon_records(self.home)
                    if e['event'] == 'index_refresh_submitted'}
        self.wait_until(lambda: len(submitted_worktrees()) == 2, 'both refresh timers submitted', timeout=12)
        self.cli('daemon', 'stop')
        self.daemon.wait(timeout=10)
        self.stop()
        self.start()
        self.cli('overview')

class PeriodicIndex(RustHarness):
    def periodic(self):
        self.stop()
        (self.home / 'config.toml').write_text(
            'schema_version=1\nkind="user"\n[daemon]\nidle_timeout_seconds=0\n'
            '[[daemon.index_refresh]]\nproject=' + json.dumps(str(self.project)) +
            '\ninterval_seconds=1\n')
        self.log = open(self.root / 'daemon.log', 'a')
        self.daemon = subprocess.Popen([str(BIN / 'codeana-daemon'), '--home', str(self.home)],
                                       stdout=self.log, stderr=self.log)

    def await_index(self, predicate):
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
                task = db.execute("""SELECT result FROM tasks WHERE request_id LIKE 'periodic-index_%'
                                     AND state='terminal' AND result IS NOT NULL ORDER BY rowid DESC LIMIT 1""").fetchone()
            if task and predicate(json.loads(task[0])):
                return json.loads(task[0])
            time.sleep(0.08)
        self.fail(self.daemon_log())

    def test_periodic_noop_and_uncommitted_edit(self):
        first = self.cli('index', timeout=90)[1]
        self.periodic()
        def summary():
            with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
                return db.execute("SELECT revision,manifest,unchanged_count FROM periodic_refresh").fetchone()
        self.wait_until(lambda: (summary() or ('','',0))[2] >= 3, 'three coalesced refreshes', timeout=25)
        self.assertEqual(summary()[:2], (first['revision'], first['manifest']))
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
            self.assertEqual(db.execute(
                "SELECT count(*) FROM tasks WHERE request_id LIKE 'periodic-index_%' AND finished IS NOT NULL"
            ).fetchone()[0], 0)
            self.assertEqual(db.execute("SELECT count(*) FROM objects WHERE kind='report'").fetchone()[0], 1)
        source = self.project / 'app/src/main.rs'
        source.write_text(source.read_text() + '\nfn newly_indexed() {}\n')
        changed = self.await_index(lambda result: result['publication'] == 'published')
        self.assertNotEqual(changed['revision'], first['revision'])
        self.assertNotEqual(changed['manifest'], first['manifest'])
        self.assertTrue(self.cli('resolve', 'newly_indexed')[0])
        self.cli('gc', '--execute')
        self.assertEqual(set(active_revisions(self.home)), {changed['revision']})


if __name__ == '__main__':
    unittest.main()
