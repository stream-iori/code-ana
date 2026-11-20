#!/usr/bin/env python3
"""Worktree replacement, archived Git comparisons and periodic refresh."""
import json
import contextlib
import sqlite3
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
        first = self.cli('index', timeout=90)[1]['revision']
        self.periodic()
        same = self.await_index(lambda result: result['publication'] == 'retained')
        self.assertEqual(same['revision'], first)
        source = self.project / 'app/src/main.rs'
        source.write_text(source.read_text() + '\nfn newly_indexed() {}\n')
        changed = self.await_index(lambda result: result['publication'] == 'published')
        self.assertNotEqual(changed['revision'], first)
        self.assertTrue(self.cli('resolve', 'newly_indexed')[0])
        self.cli('gc', '--execute')
        self.assertEqual([p.name for p in (self.home / 'revisions').iterdir()], [changed['revision']])


if __name__ == '__main__':
    unittest.main()
