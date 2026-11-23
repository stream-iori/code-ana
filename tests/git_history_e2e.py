#!/usr/bin/env python3
"""Fixed Git endpoints and automatic preparation with the installed workers."""
import argparse
import json
import sqlite3
import subprocess
import time
import unittest
from contextlib import closing

import java17_e2e
import multilang_analysis_e2e
import python_product_support
import rust_language_e2e
import typescript_product_support
from product_support import BIN, JavaProductHarness


def git(root, *args):
    return subprocess.check_output(
        ['git', '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.test',
         '-c', 'commit.gpgsign=false', *args], cwd=root, text=True,
        stderr=subprocess.STDOUT,
    ).strip()


def commit(root, message):
    git(root, 'add', '--all', '--force')
    git(root, 'commit', '-m', message)
    return git(root, 'rev-parse', 'HEAD')


class History:
    def compare_versions(self, path, first, second, unpublished, marker='history_new'):
        git(self.project, 'init')
        path.write_text(first)
        a = commit(self.project, 'before')
        git(self.project, 'branch', 'baseline')
        path.write_text(second)
        b = commit(self.project, 'after')
        path.write_text(second + unpublished)
        roots = {}
        for name, ref, sha in [('before', 'baseline', a), ('after', b, b), ('again', b, b)]:
            rows, result = self.cli('snapshot', name, '--target', ref, '--kind', 'analysis', timeout=120)
            self.assertEqual(rows[0]['selector'], sha)
            self.assertEqual(result['publication'], 'published')
            roots[name] = result['revision']
            with closing(sqlite3.connect(self.home/'revisions'/roots[name]/'facts.db')) as db:
                self.assertEqual(db.execute('PRAGMA integrity_check').fetchone()[0], 'ok')
                values = ' '.join(str(value) for row in db.execute(
                    'SELECT label,qualified_name,symbol_id FROM nodes'
                ) for value in row)
                self.assertEqual(marker in values, name != 'before')
                self.assertNotIn('history_dirty', values)
        self.assertEqual(len(set(roots.values())), 3)
        git(self.project, 'branch', '-f', 'baseline', b)
        self.cli('overview', code=1)
        self.cli('gc', '--execute')
        for section in ('files', 'declarations', 'relations', 'impact'):
            rows, _ = self.cli('diff', '--base', 'before', '--target', 'after', '--section', section)
            self.assertTrue(rows, section)
        for section in ('files', 'declarations', 'relations'):
            rows, terminal = self.cli('diff', '--base', 'after', '--target', 'again', '--section', section)
            self.assertEqual(rows, [], section)
            self.assertNotIn('semantic_profile_changed', terminal['evidence']['reasons'])
        rows, _ = self.cli('source', str(path.relative_to(self.project)), '--revision', 'snapshot:after')
        self.assertIn(marker, ''.join(row['text'] for row in rows))


class JavaHistory(History, JavaProductHarness):
    def test_pair(self):
        file = self.project/'src/p/History.java'
        first = 'package p; class History { static int history_old(){return 1;}'
        self.compare_versions(
            file, first + 'static int caller(){return history_old();}}',
            first + 'static int history_new(){return 2;} static int caller(){return history_new();}}',
            'class Dirty { int history_dirty(){return 3;}}',
        )


class Java17History(History, java17_e2e.Java17):
    def test_pair(self):
        file = self.source.with_name('History.java')
        first = 'package fixture.modern; class History { record Value(int n){}'
        self.compare_versions(
            file, first + 'static int caller(){return new Value(1).n();}}',
            first + 'static int history_new(){return new Value(2).n();} static int caller(){return history_new();}}',
            'class Dirty {int history_dirty(){return 3;}}',
        )


class RustHistory(History, rust_language_e2e.RustHarness):
    def test_pair(self):
        file = self.project/'app/src/main.rs'
        prefix = file.read_text() + '\nfn history_old() -> i32 {1}\n'
        self.compare_versions(
            file, prefix + 'fn history_caller() -> i32 {history_old()}\n',
            prefix + 'fn history_new() -> i32 {2}\nfn history_caller() -> i32 {history_new()}\n',
            'fn history_dirty() -> i32 {3}\n',
        )


class Periodic:
    def enable_periodic(self):
        self.stop()
        config = self.home/'config.toml'
        config.write_text(config.read_text() + '\n[daemon]\nidle_timeout_seconds=1\n'
                          '[[daemon.index_refresh]]\nproject=' + json.dumps(str(self.project)) +
                          '\ninterval_seconds=2\n')
        self.start_periodic()

    def start_periodic(self):
        self.log = (self.root/'timer.log').open('a')
        self.daemon = subprocess.Popen([str(BIN/'codeana-daemon'), '--home', str(self.home)],
                                       stdout=self.log, stderr=self.log)
        until = time.monotonic() + 10
        while not (self.home/'endpoint.json').exists():
            self.assertIsNone(self.daemon.poll())
            self.assertLess(time.monotonic(), until)
            time.sleep(.03)

    def wait_refresh(self, predicate):
        until = time.monotonic() + 35
        while time.monotonic() < until:
            with closing(sqlite3.connect(self.home/'catalog.db')) as db:
                results = db.execute("""SELECT result FROM tasks
                    WHERE request_id LIKE 'periodic-index_%' AND state='terminal'
                    AND result IS NOT NULL ORDER BY rowid DESC""").fetchall()
                summary = db.execute("SELECT revision,manifest FROM periodic_refresh ORDER BY checked DESC LIMIT 1").fetchone()
            observed = [json.loads(row) for (row,) in results]
            if summary:
                observed.append({'publication': 'unchanged', 'revision': summary[0], 'manifest': summary[1],
                                 'execution': 'completed', 'code': 'OK'})
            for result in observed:
                if predicate(result):
                    self.assertIsNone(self.daemon.poll())
                    return result
            time.sleep(.05)
        self.fail(results[:4])

    def assert_periodic(self, file, contents, selector):
        active = self.cli('index', '--prepare', timeout=90)[1]['revision']
        manifest = self.project/'.code-ana/inputs.json'
        before = manifest.read_bytes()
        self.enable_periodic()
        file.write_text(contents)
        published = self.wait_refresh(lambda result: result['publication'] == 'published')
        self.assertNotEqual(published['revision'], active)
        rows, _ = self.cli('resolve', selector)
        self.assertTrue(rows, selector)
        self.assertEqual(manifest.read_bytes(), before)
        unchanged = self.wait_refresh(lambda result: result['publication'] == 'unchanged'
                                      and result['revision'] == published['revision'])
        self.assertEqual(unchanged['manifest'], published['manifest'])
        response = json.loads(self.cli('overview', raw=True))
        self.assertNotIn('stale', response['delivery']['context'])
        return published['revision']


class PythonHistory(History, Periodic, python_product_support.PythonHarness):
    def declarative(self):
        config = self.project/'.code-ana/config.toml'
        config.write_text('schema_version=1\nkind="project"\n[languages.python]\nenabled=true\n'
                          '[inputs]\n[[inputs.entries]]\nid="app"\nlanguage="python"\n'
                          'root="."\nmanifest="pyproject.toml"\n'
                          '[[modules]]\nid="app"\nlanguage="python"\nroot="."\n'
                          'source_roots=[{path=".",scope="MAIN"}]\n')
        (self.project/'.code-ana/python-inputs.json').unlink()

    def test_pair(self):
        self.declarative()
        file = self.project/'main.py'
        prefix = file.read_text() + '\n\ndef history_old():\n    return 1\n'
        self.compare_versions(
            file, prefix + '\ndef history_caller():\n    return history_old()\n',
            prefix + '\ndef history_new():\n    return 2\n\ndef history_caller():\n    return history_new()\n',
            '\ndef history_dirty():\n    return 3\n',
        )

    def test_addition_refresh(self):
        self.declarative()
        file = self.project/'periodic_add.py'
        added = self.assert_periodic(file, 'def periodic_added():\n    return 1\n', 'periodic_added')
        file.unlink()
        self.wait_refresh(lambda result: result['publication'] == 'published'
                          and result['revision'] != added
                          and result['revision'] == self.cli('overview')[1]['revision'])
        self.assertFalse(self.cli('search-code', 'periodic_added')[0])

    def test_failed_static_preparation_retries_after_restart(self):
        self.declarative()
        old = self.cli('index', '--prepare', timeout=90)[1]['revision']
        control = self.project/'pyproject.toml'
        initial = control.read_text()
        control.write_text('[malformed')
        self.enable_periodic()
        self.wait_refresh(lambda result: result['execution'] == 'failed'
                          and result['code'] == 'BUILD_INPUT_REQUIRED')
        value = json.loads(self.cli('overview', raw=True))
        self.assertEqual(value['result']['revision'], old)
        self.assertTrue(value['delivery']['context']['stale'])
        self.stop()
        self.start_periodic()
        value = json.loads(self.cli('overview', raw=True))
        self.assertTrue(value['delivery']['context']['stale'])
        control.write_text(initial)
        self.wait_refresh(lambda result: result['publication'] == 'unchanged'
                          and result['revision'] == old)
        restored = json.loads(self.cli('overview', raw=True))
        self.assertEqual(restored['result']['revision'], old)
        self.assertNotIn('stale', restored['delivery']['context'])
        file = self.project/'main.py'
        file.write_text(file.read_text() + '\ndef after_recovery():\n    return 1\n')
        self.wait_refresh(lambda result: result['publication'] == 'published')
        self.assertTrue(self.cli('resolve', 'after_recovery')[0])
        value = json.loads(self.cli('overview', raw=True))
        self.assertNotIn('stale', value['delivery']['context'])

    def test_stale_standalone_manifest(self):
        old = self.cli('index', timeout=90)[1]['revision']
        file = self.project/'main.py'
        file.write_text(file.read_text() + '\n# edit standalone inputs\n')
        self.enable_periodic()
        self.wait_refresh(lambda result: result['execution'] == 'failed'
                          and result['code'] == 'BUILD_INPUT_REQUIRED')
        value = json.loads(self.cli('overview', raw=True))
        self.assertEqual(value['result']['revision'], old)
        self.assertTrue(value['delivery']['context']['stale'])


class TypeScriptHistory(History, Periodic, typescript_product_support.TypeScriptHarness):
    def test_pair(self):
        prefix = self.a.read_text() + '\nexport function history_old() { return 1; }'
        self.compare_versions(
            self.a, prefix + '\nexport function history_caller() { return history_old(); }',
            prefix + '\nexport function history_new() { return 2; }\nexport function history_caller() { return history_new(); }',
            '\nexport function history_dirty() { return 3; }',
        )

    def test_edit_refresh(self):
        self.assert_periodic(self.a, self.a.read_text() + '\nexport function periodic_added() {}\n',
                             'periodic_added')


class MixedHistory(multilang_analysis_e2e.PreparedTypeScriptMatrix):
    def test_prepared_external_and_static_backends_share_each_snapshot(self):
        js = self.prepare_fixture()
        self.config = self.config.replace('[languages.java.analysis]',
                                          '[languages.java.discovery]\nbuild_system="plain"\n'
                                          '[languages.java.analysis]')
        self.config += ('[[modules]]\nid="java"\nlanguage="java"\nroot="java"\n'
                        'source_roots=[{path="src/main/java",scope="MAIN"}]\n')
        self.write_config()
        missing = commit(self.project, 'without build inputs')
        _, failure = self.cli('snapshot', 'before', '--kind', 'analysis', '--target', missing, code=1)
        self.assertEqual(failure['code'], 'BUILD_INPUT_REQUIRED')
        self.assertIn(missing, failure['message'])
        self.assertIn('rust', failure['message'])

        active = self.cli('index', '--prepare', '--full', timeout=150)[1]['revision']
        before = commit(self.project, 'with frozen Rust inputs')
        js.write_text('import {stock} from "./a"; export function history_new() { return stock(3); }\n')
        after = commit(self.project, 'updated script')
        for label, endpoint in [('before', before), ('after', after)]:
            _, result = self.cli('snapshot', label, '--kind', 'analysis', '--target', endpoint, timeout=150)
            with self.db(result['revision']) as db:
                languages = {row[0] for row in db.execute('SELECT DISTINCT language FROM nodes')}
                self.assertTrue({'java', 'rust', 'python', 'javascript', 'typescript'} <= languages)
            self.assertEqual(self.cli('overview')[1]['revision'], active)
        rows, _ = self.cli('diff', '--base', 'before', '--target', 'after', '--section', 'relations')
        self.assertTrue(rows)


if __name__ == '__main__':
    from backend_test_support import run_cases
    from scenario_support import BACKENDS, group_cases, registered_cases, scenarios

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--backends', default='java,rust,python,typescript')
    parser.add_argument('--evidence')
    args = parser.parse_args()
    backends = args.backends.split(',')
    if set(backends) - BACKENDS or len(set(backends)) != len(backends):
        parser.error('declare distinct supported backends')
    rows = [row for row in scenarios() if row.selector.startswith('git_history_e2e.')]
    chosen, excluded = group_cases(rows, {'smoke', 'full'}, backends)
    raise SystemExit(run_cases(registered_cases(chosen), backends, excluded, args.evidence))
