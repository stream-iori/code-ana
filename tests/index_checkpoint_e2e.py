#!/usr/bin/env python3
"""Interrupt a four-backend build at the durable unit and graph boundaries."""
import contextlib
import json
import os
import sqlite3
import subprocess
import time
import unittest

import multilang_analysis_e2e
from graph_product_support import canonical_graph
from prepared_product_support import PreparedHarness
from product_support import BIN, ProductHarness, active_revisions


class IndexCheckpoint(PreparedHarness):
    copy_fixture = False
    required_backends = frozenset({'java', 'rust', 'python', 'typescript'})
    prepare_fixture = multilang_analysis_e2e.PreparedTypeScriptMatrix.prepare_fixture

    def spawn_daemon(self, point=None):
        env = dict(os.environ)
        env.pop('CODEANA_TEST_FAULT', None)
        if point:
            env['CODEANA_TEST_FAULT'] = f'pause:{point}'
        self.log = (self.root / 'checkpoint-daemon.log').open('a')
        self.daemon = subprocess.Popen(
            [str(BIN / 'codeana-daemon'), '--home', str(self.home)],
            env=env, stdout=self.log, stderr=self.log,
        )
        deadline = time.monotonic() + 15
        endpoint = self.home / 'endpoint.json'
        while not endpoint.exists() or json.loads(endpoint.read_text()).get('pid') != self.daemon.pid:
            self.assertIsNone(self.daemon.poll(), self.daemon_log())
            self.assertLess(time.monotonic(), deadline, self.daemon_log())
            time.sleep(.02)

    def pause_at(self, point):
        if self.daemon is None:
            self.cli('daemon', 'stop')
        else:
            ProductHarness.stop(self)
        (self.home / 'index-checkpoint-test').write_text('index-checkpoint-v1')
        marker = self.home / 'test-fault-reached'
        marker.unlink(missing_ok=True)
        self.spawn_daemon(point)
        task = self.cli_record('index', '--full', '--resume', '--background', timeout=90)['task']
        deadline = time.monotonic() + 90
        while not marker.is_file():
            self.assertIsNone(self.daemon.poll())
            self.assertLess(time.monotonic(), deadline, self.daemon_log())
            time.sleep(.02)
        self.assertEqual(marker.read_text(), point)
        return task

    def test_resumes_at_durable_boundaries(self):
        self.config = '''schema_version=1
kind="project"
[languages.java]
enabled=true
[languages.java.analysis]
source_version="8"
toolchain="java8"
classpath="existing"
vm_classpath=true
[[modules]]
id="solo"
language="java"
root="."
source_roots=[{path=".",scope="MAIN"}]
'''
        self.write_config()
        solo = self.project / 'Solo.java'
        solo.write_text('public class Solo {}\n')
        rejected = self.cli('index', '--full', '--resume', code=1, raw=True)
        self.assertIn('requires at least two ready analysis units', rejected)
        solo.unlink()
        self.prepare_fixture()
        first = self.cli('index', '--full', '--prepare', timeout=180)[1]['revision']
        original_home = self.home
        reference_home = self.root / 'reference-home'
        reference_home.mkdir(mode=0o700)
        (reference_home / 'config.toml').write_bytes((self.home / 'config.toml').read_bytes())
        self.home = reference_home
        try:
            reference = self.cli('index', '--full', timeout=180)[1]['revision']
            expected = canonical_graph(self, reference)
        finally:
            self.cli('daemon', 'stop')
            self.home = original_home

        for point in ('checkpoint_before_rename', 'checkpoint_unit_committed', 'graph_committed',
                      'checkpoint_before_task_receipt'):
            with self.subTest(point=point):
                committed = point in ('graph_committed', 'checkpoint_before_task_receipt')
                self.pause_at(point)
                ProductHarness.stop(self, kill=True)
                self.spawn_daemon()
                before = self.cli('overview')[1]['revision']
                units = sorted((self.home / 'index-checkpoints').glob('*/*/complete.json'))
                units = [item for item in units if not item.parent.name.startswith('.')]
                if committed:
                    self.assertNotEqual(before, first)
                else:
                    self.assertEqual(before, first)
                self.assertEqual(len(units), {
                    'checkpoint_before_rename': 0,
                    'checkpoint_unit_committed': 1,
                    'graph_committed': 4,
                    'checkpoint_before_task_receipt': 4,
                }[point])
                if point == 'checkpoint_unit_committed':
                    metadata = units[0].read_bytes()
                    changed = json.loads(metadata)
                    changed['header']['profile'] = 'changed-profile'
                    units[0].write_text(json.dumps(changed))
                    rejected = self.cli('index', '--full', '--resume', code=1, raw=True, timeout=180)
                    self.assertIn('INDEX_CHECKPOINT_MISMATCH', rejected)
                    self.assertIn('stored unit header changed', rejected)
                    self.assertEqual(self.cli('overview')[1]['revision'], first)
                    units[0].write_bytes(metadata)
                    archive = units[0].parent / 'graph.rows'
                    original = archive.read_bytes()
                    archive.write_bytes(original[:-1])
                    self.cli('index', '--full', '--resume', code=1, timeout=180)
                    self.assertEqual(self.cli('overview')[1]['revision'], first)
                    archive.write_bytes(original)
                history = set(active_revisions(self.home))
                result = self.cli('index', '--full', '--resume', timeout=180)[1]
                self.assertEqual(result['publication'], 'published')
                self.assertEqual(canonical_graph(self, result['revision']), expected)
                self.assertFalse(list((self.home / 'index-checkpoints').iterdir()))
                if committed:
                    self.assertEqual(result['revision'], before)
                    self.assertEqual(set(active_revisions(self.home)), history)
                else:
                    with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
                        progress = [body for body, in db.execute(
                            'SELECT body FROM events WHERE task=?', (result['report'],),
                        )]
                    resumed = [item for item in progress if 'unit_checkpoint_hit ' in item]
                    saved = [item for item in progress if 'unit_checkpoint_saved ' in item]
                    self.assertEqual(len(resumed), len(units), progress)
                    self.assertEqual(len(saved), 4 - len(units), progress)
                first = result['revision']

        task = self.pause_at('checkpoint_before_task_receipt')
        directory, = (self.home / 'index-checkpoints').iterdir()
        backup = self.root / 'checkpoint-backup'
        directory.rename(backup)
        directory.touch()
        (self.home / 'test-fault-release').touch()
        result = self.cli('task', 'watch', task, timeout=180)[1]
        self.assertEqual(result['publication'], 'published')
        self.assertNotEqual(result['revision'], first)
        self.assertEqual(canonical_graph(self, result['revision']), expected)
        self.assertTrue(directory.is_file())
        replacement = self.cli('index', '--full', timeout=180)[1]
        self.assertEqual(replacement['publication'], 'published')
        self.assertEqual(canonical_graph(self, replacement['revision']), expected)
        self.assertTrue(directory.is_file())
        directory.unlink()
        backup.rename(directory)
        self.assertEqual(self.cli('index', '--full', timeout=180)[1]['publication'], 'published')
        self.assertFalse(list((self.home / 'index-checkpoints').iterdir()))


if __name__ == '__main__':
    unittest.main(defaultTest='IndexCheckpoint.test_resumes_at_durable_boundaries')
