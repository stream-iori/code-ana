#!/usr/bin/env python3
"""Worktree replacement, archived Git comparisons and periodic refresh."""
import json
import contextlib
import sqlite3
import shutil
import subprocess
import time
import unittest

from product_support import BIN, MockProductHarness
from rust_language_e2e import RustHarness


class WorktreeIndex(MockProductHarness):
    def git(self, *args):
        return subprocess.check_output(
            ['git', '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.test', *args],
            cwd=self.project, text=True).strip()

    def test_named_git_snapshots_stay_independent_of_the_worktree_head(self):
        self.git('init', '-b', 'main')
        self.git('add', '-A')
        self.git('commit', '-m', 'base')
        base = self.git('rev-parse', 'HEAD')
        live = self.cli('index')[1]['revision']
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
            source = json.loads(db.execute(
                'SELECT body FROM revision_sources WHERE revision=?', (live,)).fetchone()[0])
        self.assertEqual(source['git_ref'], 'main')
        self.assertEqual(source['git_commit'], base)
        self.assertTrue(source['capture_policy'])
        self.git('branch', 'before')
        self.state('edited')
        self.git('add', '-A')
        self.git('commit', '-m', 'edited')
        other = self.git('rev-parse', 'HEAD')
        for label, ref in [('A', 'before'), ('B', other)]:
            self.cli('snapshot', label, '--target', ref, '--kind', 'analysis')
            self.assertEqual(self.cli('overview')[1]['revision'], live)
        self.assertEqual(self.cli('snapshot-list')[0][0]['selector'], base)
        self.git('branch', '-f', 'before', other)
        current = self.cli('index', '--full')[1]['revision']
        self.assertNotEqual(live, current)
        self.cli('gc', '--execute')
        self.assertFalse((self.home / 'revisions' / live).exists())
        self.assertEqual(len(list((self.home / 'revisions').iterdir())), 3)
        self.cli('overview', '--revision', live, code=1)
        self.assertTrue(self.cli('diff', '--base', 'A', '--target', 'B', '--section', 'files')[0])
        self.cli('diff', '--base', 'A', '--target', 'B', '--section', 'relations')
        self.cli('snapshot-remove', 'A')
        self.cli('snapshot-remove', 'B')
        self.cli('gc', '--execute')
        self.assertEqual([p.name for p in (self.home / 'revisions').iterdir()], [current])

    def test_equal_snapshot_names_are_scoped_by_project_and_gc(self):
        first = self.project
        other = self.root / 'other'
        shutil.copytree(first, other)
        original = self.cli('snapshot', 'before', '--kind', 'analysis')[1]['revision']
        self.project = other
        second = self.cli('snapshot', 'before', '--kind', 'analysis')[1]['revision']
        self.project = first
        self.assertEqual(self.cli('overview', '--revision', 'snapshot:before')[1]['revision'], original)

        self.stop()
        self.start('error:before_catalog_commit')
        self.cli('snapshot', 'before', '--kind', 'analysis', code=1)
        self.assertEqual(self.cli('overview', '--revision', 'snapshot:before')[1]['revision'], original)
        self.stop()
        self.start()

        replacement = self.cli('snapshot', 'before', '--kind', 'analysis')[1]['revision']
        self.assertNotEqual(original, replacement)
        self.assert_reclaimed(original)
        self.cli('snapshot-remove', 'before')
        self.assert_reclaimed(replacement)
        self.project = other
        self.assertEqual(self.cli('overview', '--revision', 'snapshot:before')[1]['revision'], second)

    def test_diff_keeps_both_graphs_until_its_reader_finishes(self):
        self.require_debug_faults()
        before = self.cli('snapshot', 'before', '--kind', 'analysis')[1]['revision']
        self.state('edited')
        after = self.cli('snapshot', 'after', '--kind', 'analysis')[1]['revision']
        args = ('diff', '--base', 'before', '--target', 'after', '--section', 'declarations')
        expected = json.loads(self.cli(*args, raw=True))['records']
        self.assertTrue(expected)
        self.stop()
        self.start('pause:diff_bound')
        argv = [str(BIN/'codeana-cli'), '--home', str(self.home), '--project', str(self.project),
                *args, '--format', 'json', '--detail']
        with subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            release = self.home/'test-fault-release'
            try:
                self.wait_until(lambda: (self.home/'test-fault-reached').exists(), 'diff endpoints pinned')
                self.cli('snapshot', 'before', '--kind', 'analysis')
                self.cli('snapshot-remove', 'after')
                self.cli('gc', '--execute')
                for revision in (before, after):
                    self.assertTrue((self.home/'revisions'/revision/'facts.db').is_file())
            finally:
                release.touch()
                stdout, stderr = proc.communicate(timeout=10)
            self.assertEqual(proc.returncode, 0, (stdout, stderr))
            self.assertEqual(json.loads(stdout)['records'], expected)
        self.assertEqual(self.cli(*args, code=1)[1]['code'], 'OBJECT_NOT_FOUND_OR_EXPIRED')
        for revision in (before, after):
            self.assert_reclaimed(revision)

    def test_git_subproject_snapshot_with_large_excluded_blob(self):
        repository = self.project
        files = list(repository.iterdir())
        nested = repository / 'nested'
        nested.mkdir()
        for file in files:
            file.rename(nested / file.name)
        (nested / 'target').mkdir()
        with (nested / 'target/asset.bin').open('wb') as asset:
            asset.truncate(65 * 1024 * 1024)
        (repository / 'sibling.txt').write_text('not in the selected project')
        self.git('init', '-b', 'main')
        self.git('add', '-A', '-f')
        self.git('commit', '-m', 'nested project')
        sha = self.git('rev-parse', 'HEAD')
        self.project = nested
        for kind in ('analysis', 'files'):
            rows, _ = self.cli('snapshot', kind, '--kind', kind, '--target', sha)
            selected = {file['path'] for file in rows[0]['manifest']['files']}
            self.assertTrue(any(path.startswith('src/') for path in selected))
            self.assertNotIn('target/asset.bin', selected)
            self.assertNotIn('sibling.txt', selected)

    def test_failed_refresh_reports_stale_across_restart_and_batch(self):
        self.require_debug_faults()
        old = self.cli('index')[1]['revision']
        self.cli('snapshot', 'before', '--kind', 'analysis')
        self.stop()
        self.start('error:before_publish')
        self.state('edited')
        self.cli('index', '--full', code=1)
        self.assertEqual(self.cli('overview')[1]['revision'], old)
        resolve = json.loads(self.cli('search-code', 'absolutelyMissing', raw=True))
        self.assertTrue(resolve['delivery']['context']['stale'])
        self.assertIn('No matches in the current index.',
                      self.cli('search-code', 'absolutelyMissing', '--format', 'text', raw=True))
        saved = json.loads(self.cli('resolve', 'greet', '--revision', 'snapshot:before', raw=True))
        self.assertNotIn('stale', saved['delivery']['context'])

        config = self.project / '.code-ana/config.toml'
        original = config.read_text()
        config.write_text(original + '\n[resources.query]\nmax_work=1\n')
        try:
            limited = json.loads(self.cli('search-code', 'greet', raw=True))
            self.assertEqual(limited['result']['code'], 'COMPUTATION_LIMIT')
            self.assertEqual(limited['result']['revision'], old)
            self.assertTrue(limited['delivery']['context']['stale'])
            self.assertEqual(limited['records'], [])

            config.write_text(original + '\n[resources.query]\nmax_payload_bytes=1\n')
            for at in (old, 'snapshot:before'):
                with self.subTest(at=at):
                    unbound = json.loads(self.cli('search-code', 'greet', '--revision', at, raw=True))
                    self.assertEqual(unbound['result']['code'], 'COMPUTATION_LIMIT')
                    self.assertEqual(unbound['result']['revision'], '')
                    self.assertNotIn('stale', unbound['delivery']['context'])
                    self.assertEqual(unbound['records'], [])
        finally:
            config.write_text(original)
        plan = self.root / 'batch.json'
        plan.write_text(json.dumps({'branches': [
            {'name': 'lookup', 'operation': 'resolve', 'selector': 'greet'}
        ]}))
        batch = json.loads(subprocess.check_output(
            [str(BIN / 'codeana-cli'), '--home', str(self.home), '--project', str(self.project),
             'query-batch', str(plan)]))
        self.assertTrue(batch['stale'])
        self.assertEqual(json.dumps(batch).count('"stale"'), 1)
        page = json.loads(self.cli('call-sites', 'greet', '--direction', 'in',
                                   '--max-records', '1', raw=True))
        cursor = page['delivery']['cursor']
        self.assertTrue(cursor)
        self.stop()
        self.start()
        self.assertTrue(json.loads(self.cli('resolve', 'greet', raw=True))['delivery']['context']['stale'])
        self.cli('index', '--full')
        self.assertNotIn('stale', json.loads(self.cli('resolve', 'greet', raw=True))['delivery']['context'])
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
        rows, terminal = self.cli('source', 'greet', '--revision', requested['revision'])
        self.assertEqual(terminal['revision'], requested['revision'])
        self.assertIn('hello', rows[0]['text'])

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
        deadline = time.monotonic() + 10
        while len({job['project'] for job in jobs()}) < 2:
            self.assertLess(time.monotonic(), deadline, self.daemon_log())
            time.sleep(.05)
        self.cli('daemon', 'stop')
        self.daemon.wait(timeout=10)
        self.stop()
        self.start()
        self.cli('overview')

    def test_refresh_waits_for_retired_query_lease(self):
        old = self.cli('index')[1]['revision']
        self.stop()
        (self.home/'config.toml').write_text(
            'schema_version=1\nkind="user"\n[[daemon.index_refresh]]\n'
            f'project={json.dumps(str(self.project))}\ninterval_seconds=2\n')
        self.start('pause:query_batch_bound')
        plan = self.root/'batch.json'
        plan.write_text(json.dumps({'branches': [
            {'name': 'read', 'operation': 'resolve', 'selector': 'greet'},
        ]}))
        argv = [str(BIN/'codeana-cli'), '--home', str(self.home), '--project', str(self.project),
                'query-batch', str(plan)]
        with subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            try:
                self.wait_until((self.home/'test-fault-reached').exists, 'batch acquired its lease')
                self.state('edited')
                active = self.cli('index', '--full')[1]['revision']
                self.assertNotEqual(active, old)
                self.wait_until(lambda: self.refresh_skipped('retired_pending'), 'refresh skips the pinned generation')
                self.assertTrue((self.home/'revisions'/old/'facts.db').is_file())
            finally:
                (self.home/'test-fault-release').touch()
                stdout, stderr = proc.communicate(timeout=10)
            self.assertEqual(proc.returncode, 0, stderr)
            self.assertEqual(json.loads(stdout)['revision'], old)
        self.assert_reclaimed(old)

        observed = []

        def refreshed():
            with contextlib.closing(sqlite3.connect(self.home/'catalog.db')) as db:
                tasks = db.execute("SELECT result FROM tasks WHERE state='terminal' AND request_id LIKE 'periodic-index_%'")
                observed[:] = [json.loads(body) for (body,) in tasks if body]
                return any(result['publication'] in ('published', 'unchanged') for result in observed)

        self.wait_until(refreshed, lambda: f'timer resumes after lease release: {observed}')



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
        same = self.await_index(lambda result: result['publication'] == 'unchanged')
        self.assertEqual(same['revision'], first['revision'])
        self.assertEqual(same['manifest'], first['manifest'])
        source = self.project / 'app/src/main.rs'
        source.write_text(source.read_text() + '\nfn newly_indexed() {}\n')
        changed = self.await_index(lambda result: result['publication'] == 'published')
        self.assertNotEqual(changed['revision'], first['revision'])
        self.assertNotEqual(changed['manifest'], first['manifest'])
        self.assertTrue(self.cli('resolve', 'newly_indexed')[0])
        self.cli('gc', '--execute')
        self.assertEqual([p.name for p in (self.home / 'revisions').iterdir()], [changed['revision']])


if __name__ == '__main__':
    unittest.main()
