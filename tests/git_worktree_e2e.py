#!/usr/bin/env python3
"""Project graph transfers, pinned Git comparison, and periodic preparation."""
import argparse
import json
import sqlite3
import subprocess
import time
import unittest
from contextlib import closing, contextmanager

import java17_e2e
import multilang_analysis_e2e
import python_product_support
import rust_language_e2e
import typescript_product_support
from product_support import BIN, JavaProductHarness, active_graph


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


class Worktree:
    prepare_flags = ()

    @contextmanager
    def detached(self, label, commit_sha):
        original = self.project
        checkout = self.root / label
        git(original, 'worktree', 'add', '--detach', checkout, commit_sha)
        self.project = checkout
        try:
            self.assertEqual(git(checkout, 'rev-parse', 'HEAD'), commit_sha)
            yield checkout
        finally:
            self.project = original
            git(original, 'worktree', 'remove', '--force', checkout)

    def compare_versions(self, path, first, second, unpublished, marker='history_new'):
        git(self.project, 'init')
        relative = path.relative_to(self.project)
        path.write_text(first)
        a = commit(self.project, 'before')
        path.write_text(second)
        b = commit(self.project, 'after')
        path.write_text(second + unpublished)
        self.assertIn(marker, git(self.project, 'diff', a, b, '--', relative))
        graph = inode = None
        for label, sha in [('before', a), ('after', b)]:
            with self.detached(label, sha):
                if isinstance(self, rust_language_e2e.RustHarness):
                    rust_language_e2e.exporter.export(self.project, self.project/'.code-ana/rust-inputs.json')
                if graph is not None:
                    _, rejected = self.cli('index', '--full', code=1)
                    self.assertEqual(rejected['code'], 'INACTIVE_CHECKOUT')
                flags = ('--activate',) if graph is not None else ('--full',)
                _, result = self.cli('index', *flags, *self.prepare_flags, timeout=150)
                revision = result['revision']
                self.assertEqual(result['publication'], 'published')
                self.assertEqual(self.cli('overview')[1]['revision'], revision)
                current = active_graph(self.home, revision)
                if graph is not None:
                    self.assertEqual(current, graph)
                    self.assertEqual(current.stat().st_ino, inode)
                graph, inode = current, current.stat().st_ino
                rows, _ = self.cli('compare', a, b)
                self.assertEqual(rows[0]['commits'], {'before': a, 'after': b})
                self.assertEqual(rows[0]['file_count'], 1)
                self.assertEqual(rows[1]['before_path'], str(relative))
                self.assertEqual(rows[1]['status'], 'M')
                self.assertIn(marker, json.dumps(rows[1]['declarations']))
                self.assertEqual(list(self.home.glob('projects/*/facts.db')), [graph])
                with closing(sqlite3.connect(graph)) as db:
                    self.assertEqual(db.execute('PRAGMA integrity_check').fetchone()[0], 'ok')
                    source = json.loads(db.execute('SELECT source FROM live_index').fetchone()[0])
                    self.assertEqual(source['git_commit'], sha)
                    names = ' '.join(str(value) for row in db.execute(
                        'SELECT label,qualified_name,symbol_id FROM nodes'
                    ) for value in row)
                    self.assertEqual(marker in names, label == 'after')
                    self.assertNotIn('history_dirty', names)
                rows, _ = self.cli('source', str(relative), '--source-mode', 'archive', '--revision', revision)
                self.assertEqual(marker in ''.join(row['text'] for row in rows), label == 'after')
                if label == 'after' and getattr(self, 'verify_pair', False):
                    def at(text, occurrence):
                        offset = text.rindex(occurrence)
                        return {'path': str(relative), 'line': text.count('\n', 0, offset)+1,
                                'column': offset-text.rfind('\n', 0, offset)}

                    left, right = at(first, 'history_old()'), at(second, 'history_new()')
                    with closing(sqlite3.connect(graph)) as db:
                        capture = json.loads(db.execute('SELECT body FROM live_index').fetchone()[0])
                    source = next(item for item in capture['manifest']['files']
                                  if item['path'] == str(relative) and item['language']
                                  and item['scope'] != 'TEST')
                    left.update(module=source['module'])
                    if source['language'] == 'rust':
                        native = json.loads(git(self.project, 'show', a+':.code-ana/rust-inputs.json'))
                        before_world = next(c['world'] for c in native['crates']
                                            if c['root'] == str(relative) and c['scope'] == 'MAIN')
                        left['world'] = before_world
                    right.update(world=source['world'], module=source['module'])
                    verify = self.root/'verify.json'
                    verify.write_text(json.dumps({'before': left, 'after': right}))
                    evidence = self.cli('compare', a, b, '--verify', verify, timeout=100)[0][1]
                    if source['language'] == 'rust':
                        self.assertEqual(evidence['outcome'], 'unknown', evidence)
                        self.assertEqual(evidence['before']['reason'], 'partial_coverage', evidence)
                        self.assertEqual(evidence['after']['reason'], 'partial_coverage', evidence)
                    else:
                        self.assertEqual(evidence['outcome'], 'target_changed', evidence)
        self.cli('overview', code=1)
        self.assertTrue(path.read_text().endswith(unpublished))


class JavaWorktree(Worktree, JavaProductHarness):
    def test_pair(self):
        file = self.project/'src/p/History.java'
        first = 'package p; class History { static int history_old(){return 1;}'
        self.compare_versions(
            file, first + 'static int caller(){return history_old();}}',
            first + 'static int history_new(){return 2;} static int caller(){return history_new();}}',
            'class Dirty { int history_dirty(){return 3;}}',
        )


class Java17Worktree(Worktree, java17_e2e.Java17):
    def test_pair(self):
        file = self.source.with_name('History.java')
        first = 'package fixture.modern; class History { record Value(int n){}'
        self.compare_versions(
            file, first + 'static int caller(){return new Value(1).n();}}',
            first + 'static int history_new(){return new Value(2).n();} static int caller(){return history_new();}}',
            'class Dirty {int history_dirty(){return 3;}}',
        )


class RustWorktree(Worktree, rust_language_e2e.RustHarness):
    verify_pair = True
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


class PythonWorktree(Worktree, Periodic, python_product_support.PythonHarness):
    verify_pair = True
    prepare_flags = ('--prepare',)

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
        prefix = 'def history_old():\n    return 1\n'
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


class TypeScriptWorktree(Worktree, Periodic, typescript_product_support.TypeScriptHarness):
    verify_pair = True
    prepare_flags = ('--prepare',)

    def test_pair(self):
        config = self.script/'tsconfig.json'
        options = json.loads(config.read_text())
        del options['compilerOptions']['noLib']
        options['compilerOptions']['noEmit'] = True
        config.write_text(json.dumps(options))
        prefix = self.a.read_text() + '\nexport function history_old() { return 1; }'
        self.compare_versions(
            self.a, prefix + '\nexport function history_caller() { return history_old(); }',
            prefix + '\nexport function history_new() { return 2; }\nexport function history_caller() { return history_new(); }',
            '\nexport function history_dirty() { return 3; }',
        )

    def test_edit_refresh(self):
        self.assert_periodic(self.a, self.a.read_text() + '\nexport function periodic_added() {}\n',
                             'periodic_added')


class MixedWorktree(Worktree, multilang_analysis_e2e.PreparedTypeScriptMatrix):
    def test_mixed_units_rebuild_in_detached_checkout(self):
        js = self.prepare_fixture()
        self.config = self.config.replace('[languages.java.analysis]',
                                          '[languages.java.discovery]\nbuild_system="plain"\n'
                                          '[languages.java.analysis]')
        self.config += ('[[modules]]\nid="java"\nlanguage="java"\nroot="java"\n'
                        'source_roots=[{path="src/main/java",scope="MAIN"}]\n')
        self.write_config()
        git(self.project, 'init')
        before = commit(self.project, 'before script edit')
        active = self.cli('index', '--prepare', '--full', timeout=150)[1]['revision']
        js.write_text('import {stock} from "./a"; export function checkoutNew() { return stock(3); }\n')
        git(self.project, 'add', '-f', str(js.relative_to(self.project)))
        git(self.project, 'commit', '-m', 'updated script')
        after = git(self.project, 'rev-parse', 'HEAD')
        graph = active_graph(self.home, active)
        inode = graph.stat().st_ino
        with self.detached('after', after):
            self.cli('overview', code=1)
            rows, _ = self.cli('compare', before, after)
            self.assertEqual(rows[0]['file_count'], 1)
            _, result = self.cli('index', '--prepare', '--activate', timeout=150)
            with self.db(result['revision']) as db:
                languages = {row[0] for row in db.execute('SELECT DISTINCT language FROM nodes')}
                self.assertTrue({'java', 'rust', 'python', 'javascript', 'typescript'} <= languages)
                names = {row[0] for row in db.execute('SELECT label FROM nodes')}
                self.assertIn('checkoutNew', names)
            self.assertEqual(active_graph(self.home, result['revision']).stat().st_ino, inode)
        _, rejected = self.cli('overview', code=1)
        self.assertEqual(rejected['code'], 'INACTIVE_CHECKOUT')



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
    rows = [row for row in scenarios() if row.selector.startswith(('git_worktree_e2e.', 'branch_compare_e2e.'))]
    chosen, excluded = group_cases(rows, {'fast', 'smoke', 'full'}, backends)
    raise SystemExit(run_cases(registered_cases(chosen), backends, excluded, args.evidence))
