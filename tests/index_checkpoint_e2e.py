#!/usr/bin/env python3
"""Interrupt a four-backend build at the durable unit and graph boundaries."""
import contextlib
import hashlib
import json
import os
import shutil
import sqlite3
import subprocess
import time
import unittest

from support.mixed import PreparedMixedHarness
from backend_test_support import requires_backends
from diagnostic_log import daemon_records
from graph_product_support import read_graph_snapshot
from prepared_product_support import PreparedHarness
from product_support import BIN, JDK, ProductHarness, active_revisions


class CheckpointHarness(PreparedHarness):
    copy_fixture = False

    def daemon_log(self):
        log = self.root / 'checkpoint-daemon.log'
        return log.read_text(errors='replace')[-12000:] if log.exists() else super().daemon_log()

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


class IndexCheckpoint(CheckpointHarness):
    required_backends = frozenset({'java', 'rust', 'python', 'typescript'})

    def prepare_fixture(self):
        PreparedMixedHarness.prepare_fixture(self)
        java = self.project / 'java'
        pom = java / 'pom.xml'
        pom.write_text(pom.read_text().replace('</project>', '<packaging>pom</packaging>'
                      '<modules><module>api</module><module>app</module></modules></project>'))
        for module in ('api', 'app'):
            path = java / module
            (path / 'src/main/java').mkdir(parents=True)
            (path / 'pom.xml').write_text('<project><modelVersion>4.0.0</modelVersion>'
                '<parent><groupId>fixture</groupId><artifactId>stock</artifactId><version>1</version></parent>'
                f'<artifactId>{module}</artifactId></project>')
        (java / 'src/main/java/Stock.java').rename(java / 'app/src/main/java/Stock.java')
        (java / 'api/src/main/java/Inventory.java').write_text('public class Inventory {}\n')

    def assert_restored_units(self, result, expected_hits):
        task = result['report']
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
            progress = [item for item, in db.execute(
                "SELECT json_extract(body, '$.Progress') FROM events "
                "WHERE task=? AND json_extract(body, '$.Progress') LIKE '%checkpoint_%'", (task,),
            )]
        hits = [item.removeprefix('unit_checkpoint_hit ') for item in progress
                if item.startswith('unit_checkpoint_hit ')]
        saved = [item.removeprefix('unit_checkpoint_saved ') for item in progress
                 if item.startswith('unit_checkpoint_saved ')]
        self.assertEqual(len(hits), expected_hits, progress)
        self.assertEqual(len(saved), 4 - expected_hits, progress)
        self.assertEqual(len(set(hits + saved)), 4, progress)

        def acknowledgements():
            return [row['data']['unit'] for row in daemon_records(self.home)
                    if row.get('task_id') == task and row['event'] == 'unit_acknowledged']

        self.wait_until(lambda: len(acknowledgements()) >= len(saved), 'worker acknowledgements')
        self.assertCountEqual(acknowledgements(), saved)
        return progress

    def test_toolchain_drift_never_publishes_or_acknowledges(self):
        # Only mutate a private copy. The same Java installation serves other tests.
        private = self.root / 'jdk'
        shutil.copytree(JDK, private, symlinks=True)
        release = private / 'release'
        self.assertFalse(release.is_symlink())
        original = release.read_bytes()
        config = self.home / 'config.toml'
        self.assertIn(str(JDK), config.read_text())
        config.write_text(config.read_text().replace(str(JDK), str(private)))
        PreparedMixedHarness.prepare_fixture(self)
        first = self.cli('index', '--prepare', '--full', timeout=180)[1]['revision']
        expected = read_graph_snapshot(self.home, first)

        def reject_drift(task, paused=False):
            try:
                release.write_bytes(original + b'\n# fixture-drift\n')
                if paused:
                    (self.home / 'test-fault-release').touch()
                output = self.cli('task', 'watch', task, code=1, raw=True, timeout=180)
                self.assertIn('TOOLCHAIN_INPUT_DRIFT', output)
                self.assertEqual(self.cli('overview')[1]['revision'], first)
                self.assertFalse(any(row.get('task_id') == task and row['event'] == 'unit_acknowledged'
                                     for row in daemon_records(self.home)))
            finally:
                release.write_bytes(original)

        def drift_after(event, *args):
            task = self.cli_record('index', *args, '--background', timeout=90)['task']
            with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
                self.wait_until(lambda: db.execute(
                    'SELECT 1 FROM events WHERE task=? AND body LIKE ?', (task, f'%{event}%'),
                ).fetchone(), event, timeout=90)
            reject_drift(task)

        drift_after('unit_update java reuse')
        drift_after('unit_update java full', '--full', '--resume')
        self.assertFalse([p for p in (self.home / 'index-checkpoints').glob('*/*/complete.json')
                          if not p.parent.name.startswith(('.', 'batch-'))])

        def java_checks(task):
            return [row['data'] for row in daemon_records(self.home)
                    if row.get('task_id') == task and row['event'] == 'toolchain_verified']

        task = self.pause_at('checkpoint_unit_committed')
        reject_drift(task, paused=True)
        self.assertEqual([r['phase'] for r in java_checks(task)], ['checkpoint'])
        drift_after('unit_checkpoint_hit java', '--full', '--resume')
        result = self.cli('index', '--full', '--resume', timeout=180)[1]
        self.assertEqual(result['publication'], 'published')
        self.assertEqual(read_graph_snapshot(self.home, result['revision']), expected)
        checks = java_checks(result['report'])
        self.assertEqual([r['phase'] for r in checks], ['publication'])
        self.assertGreater(checks[0]['bytes'], 0)
        # The failed publication had already sealed all four units.
        self.assert_restored_units(result, 4)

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
        prepared = self.cli_record('index', '--prepare-only', timeout=180)
        self.assertEqual(len(prepared['units']), 4)
        first = self.cli('index', '--full', '--resume', timeout=180)[1]['revision']
        original_home = self.home
        reference_home = self.root / 'reference-home'
        reference_home.mkdir(mode=0o700)
        (reference_home / 'config.toml').write_bytes((self.home / 'config.toml').read_bytes())
        self.home = reference_home
        try:
            reference = self.cli('index', '--full', timeout=180)[1]['revision']
            expected = read_graph_snapshot(self.home, reference)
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
                units = [item for item in units if not item.parent.name.startswith(('.', 'batch-'))]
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
                self.assertEqual(read_graph_snapshot(self.home, result['revision']), expected)
                self.assertFalse(list((self.home / 'index-checkpoints').iterdir()))
                if committed:
                    self.assertEqual(result['revision'], before)
                    self.assertEqual(set(active_revisions(self.home)), history)
                else:
                    progress = self.assert_restored_units(result, len(units))
                    if point == 'checkpoint_before_rename':
                        self.assertEqual(sum('batch_checkpoint_hit ' in body for body in progress), 2, progress)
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
        self.assertEqual(read_graph_snapshot(self.home, result['revision']), expected)
        self.assertTrue(directory.is_file())
        replacement = self.cli('index', '--full', timeout=180)[1]
        self.assertEqual(replacement['publication'], 'published')
        self.assertEqual(read_graph_snapshot(self.home, replacement['revision']), expected)
        self.assertTrue(directory.is_file())
        directory.unlink()
        backup.rename(directory)
        self.assertEqual(self.cli('index', '--full', timeout=180)[1]['publication'], 'published')
        self.assertFalse(list((self.home / 'index-checkpoints').iterdir()))


class JavaBatchCheckpoint(CheckpointHarness):
    required_backends = frozenset({'java'})

    def make_reactor(self):
        self.config = '''schema_version=1
kind="project"
[scan]
scopes=["MAIN", "TEST"]
include=["api/**", "app/**", "pom.xml"]
exclude=["app/src/main/java/Excluded.java"]
[languages.java]
enabled=true
[languages.java.analysis]
source_version="8"
toolchain="java8"
[languages.java.extensions.spring]
enabled=true
xml=true
[[inputs.entries]]
id="reactor"
language="java"
root="."
[inputs.entries.java]
offline=true
'''
        self.write_config()
        def write(path, text):
            file = self.project / path
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text(text)

        version = '<modelVersion>4.0.0</modelVersion>'
        coordinates = '<groupId>fixture</groupId><artifactId>reactor</artifactId><version>1</version>'
        write('pom.xml', f'<project>{version}{coordinates}<packaging>pom</packaging>'
              '<modules><module>api</module><module>app</module></modules>'
              '<properties><maven.compiler.source>8</maven.compiler.source>'
              '<maven.compiler.target>8</maven.compiler.target></properties></project>')
        parent = f'<parent>{coordinates}</parent>'
        write('api/pom.xml', f'<project>{version}{parent}<artifactId>api</artifactId></project>')
        write('app/pom.xml', f'<project>{version}{parent}<artifactId>app</artifactId>'
              '<dependencies><dependency><groupId>fixture</groupId><artifactId>api</artifactId>'
              '<version>1</version></dependency></dependencies></project>')
        write('api/src/main/java/API.java', 'public class API { public int f() { return 42; } }')
        write('app/src/main/java/App.java', 'public class App { int g() { return new API().f(); } }')
        write('app/src/main/java/Excluded.java', 'public class Excluded {}')
        write('app/src/test/java/AppTest.java', 'class AppTest { int g() { return new App().g(); } }')
        write('app/src/main/resources/beans.xml', '<beans xmlns="http://www.springframework.org/schema/beans">'
              '<bean id="api" class="API"/></beans>')

    def test_resumes_one_reactor(self):
        self.make_reactor()
        self.assertEqual(len(self.cli_record('index', '--prepare-only', timeout=120)['units']), 1)
        self.assertFalse((self.home / 'endpoint.json').exists())
        manifest = self.project / '.code-ana/inputs.json'
        frozen = manifest.read_bytes()
        config = self.config
        self.config += '\n[scan]\n'
        self.write_config()
        self.cli('index', '--prepare-only', code=1)
        self.assertEqual(manifest.read_bytes(), frozen)
        self.config = config
        self.write_config()
        first = self.cli('index', '--full', timeout=180)[1]['revision']
        expected = read_graph_snapshot(self.home, first)
        self.assertFalse(self.cli('resolve', 'Excluded', code=1)[0])
        for point in ('checkpoint_batch_before_rename', 'checkpoint_batch_committed'):
            with self.subTest(point=point):
                self.pause_at(point)
                ProductHarness.stop(self, kill=True)
                self.spawn_daemon()
                self.assertEqual(self.cli('overview')[1]['revision'], first)
                saved = list((self.home / 'index-checkpoints').glob('*/batch-*/result.bin'))
                committed = point == 'checkpoint_batch_committed'
                self.assertEqual(len(saved), int(committed))
                if committed:
                    original = saved[0].read_bytes()
                    saved[0].write_bytes(original[:-1])
                    rejected = self.cli('index', '--full', '--resume', code=1, raw=True, timeout=120)
                    self.assertIn('INDEX_CHECKPOINT_MISMATCH', rejected)
                    saved[0].write_bytes(original)
                result = self.cli('index', '--full', '--resume', timeout=180)[1]
                self.assertEqual(result['publication'], 'published')
                self.assertEqual(read_graph_snapshot(self.home, result['revision']), expected)
                with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
                    progress = [body for body, in db.execute('SELECT body FROM events WHERE task=?', (result['report'],))]
                self.assertEqual(sum('batch_checkpoint_hit ' in body for body in progress), int(committed), progress)
                self.assertEqual(sum('batch_checkpoint_saved ' in body for body in progress), 3 - int(committed), progress)
                first = result['revision']


class BackendBatchCheckpoint(CheckpointHarness):
    def write(self, name, contents):
        file = self.project / name
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(contents)

    def configure(self, backend, extra):
        self.config = f'schema_version=1\nkind="project"\n[languages.{backend}]\nenabled=true\n' + extra
        self.write_config()

    @requires_backends('python')
    def test_python_worlds(self):
        self.write('one/stub.pyi', 'def convert(x: int) -> int: ...\n')
        self.write('one/main.py', 'from stub import convert\nfrom sibling import value\ndef run(): return convert(value())\n')
        self.write('one/sibling.py', 'from typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    from main import run\ndef value(): return 42\n')
        self.write('two/main.py', 'def other(): return 3\n')
        root = self.project / '.code-ana/python-inputs.json'
        from product_support import ROOT
        subprocess.run(['python3', ROOT / 'scripts/export-python-inputs.py', '--project', self.project,
                        '--output', root, '--source-root', 'one', '--source-root', 'two',
                        '--python-version', '3.12', '--platform', 'darwin'],
                       check=True, capture_output=True)
        inputs = json.loads(root.read_text())
        context = inputs['contexts'][0]
        inputs['contexts'] = [dict(context, id=f'world-{i}', roots=[r['id']])
                              for i, r in enumerate(inputs['roots'])]
        root.write_text(json.dumps(inputs))
        self.configure('python', '[languages.python.discovery]\ninputs_manifest=".code-ana/python-inputs.json"\n')
        self.verify(2)

    @requires_backends('rust')
    def test_rust_crate_worlds(self):
        self.write('Cargo.toml', '[workspace]\nresolver="2"\nmembers=["api","app"]\n')
        for name in ('api', 'app'):
            deps = '[dependencies]\napi={path="../api"}\n' if name == 'app' else ''
            self.write(f'{name}/Cargo.toml', f'[package]\nname="{name}"\nversion="0.1.0"\nedition="2021"\n'+deps)
        self.write('api/src/lib.rs', '#![no_std]\npub trait Value { fn value(&self) -> i32; }\n')
        self.write('app/src/lib.rs', '#![no_std]\nuse api::Value; pub struct Item; impl Value for Item {'
                   'fn value(&self) -> i32 { 42 }} pub fn run() -> i32 { Item.value() + missing() }\n'
                   '#[cfg(test)] mod tests { pub fn probe() { let _ = super::run(); } }\n')
        subprocess.run(['cargo', 'generate-lockfile', '--offline'], cwd=self.project, check=True, capture_output=True)
        extra = '[scan]\nscopes=["MAIN","TEST"]\n[inputs]\n[[inputs.entries]]\nid="repo"\nlanguage="rust"\nroot="."\n'
        self.configure('rust', extra)
        self.cli_record('index', '--prepare-only', timeout=120)
        self.verify(check_payload=True)
        self.write('app/src/lib.rs', (self.project / 'app/src/lib.rs').read_text() + 'pub fn missing() -> i32 { 0 }\n')
        delta = self.cli('index', timeout=120)[1]['revision']
        expected = read_graph_snapshot(self.home, delta)
        full = self.cli('index', '--full', timeout=120)[1]['revision']
        self.assertEqual(read_graph_snapshot(self.home, full), expected)

    @requires_backends('go')
    def test_go_unit(self):
        for name in ['stock','store']:
            self.write(name+'/go.mod', f'module example.org/{name}\ngo 1.23\n')
            self.write(name+'/stock.go', f'package {name}\nfunc Stock() int {{ return 42 }}\n')
        self.configure('go', ''.join(f'[[inputs.entries]]\nid="{n}"\nlanguage="go"\nroot="{n}"\n'
                                     for n in ('stock','store')))
        first = self.cli('index', '--prepare', timeout=90)[1]['revision']
        expected = read_graph_snapshot(self.home, first)
        self.pause_at('checkpoint_unit_committed')
        children = subprocess.check_output(['ps','-axo','pid=,ppid=,comm='], text=True)
        workers = {int(pid) for pid,parent,cmd in (line.split(None,2) for line in children.splitlines())
                   if int(parent) == self.daemon.pid and cmd.endswith('codeana-go-worker')}
        self.assertTrue(workers)
        ProductHarness.stop(self, kill=True)
        def exited():
            processes = subprocess.check_output(['ps','-axo','pid='], text=True)
            return not workers.intersection(map(int, processes.split()))
        self.wait_until(exited, 'Go workers exit when the daemon closes its sockets')
        self.spawn_daemon()
        self.assertEqual(self.cli('overview')[1]['revision'], first)
        resumed = self.cli('index', '--full', '--resume', timeout=90)[1]['revision']
        self.assertEqual(read_graph_snapshot(self.home, resumed), expected)
        self.assertFalse(list((self.home / 'index-checkpoints').iterdir()))

    @requires_backends('typescript')
    def test_typescript_program(self):
        self.write('tsconfig.json', json.dumps({'compilerOptions': {'noLib': True, 'allowJs': True,
                   'module': 'ESNext', 'moduleResolution': 'bundler'}, 'include': ['*.ts', '*.js']}))
        self.write('a.ts', 'export interface Thing { v: number }; export interface Thing { s?: string };'
                   'export function read(value: Thing) { return value.v; }')
        self.write('b.d.ts', 'export declare function convert(value: number): number;')
        self.write('c.ts', 'export { read as value } from "./a"; export { convert } from "./b";')
        self.write('d.js', 'import { value, convert } from "./c"; /** 😀 result */ export const result = convert(value({v: 42}));')
        self.configure('typescript', '[languages.javascript]\nenabled=true\n[inputs]\n[[inputs.entries]]\nid="prog"\nlanguage="typescript"\nroot="."\n')
        self.cli_record('index', '--prepare-only', timeout=120)
        self.verify(2)

    def verify(self, planned=None, *, check_payload=False):
        first = self.cli('index', '--full', timeout=120)[1]['revision']
        expected = read_graph_snapshot(self.home, first)
        for point in ('checkpoint_batch_before_rename', 'checkpoint_batch_committed'):
            with self.subTest(point=point):
                self.pause_at(point)
                ProductHarness.stop(self, kill=True)
                self.spawn_daemon()
                self.assertEqual(self.cli('overview')[1]['revision'], first)
                committed = point == 'checkpoint_batch_committed'
                saved = list((self.home / 'index-checkpoints').glob('*/batch-*/result.bin'))
                self.assertEqual(len(saved), int(committed))
                if committed:
                    original = saved[0].read_bytes()
                    saved[0].write_bytes(original[:-1])
                    rejected = self.cli('index', '--full', '--resume', code=1, raw=True, timeout=120)
                    self.assertIn('INDEX_CHECKPOINT_MISMATCH', rejected)
                    saved[0].write_bytes(original)
                    if check_payload:
                        receipt = saved[0].with_name('complete.json')
                        stored_receipt = receipt.read_bytes()
                        malformed = b'{invalid Rust batch}'
                        updated = dict(json.loads(stored_receipt), bytes=len(malformed),
                                       sha256=hashlib.sha256(malformed).hexdigest())
                        saved[0].write_bytes(malformed)
                        receipt.write_text(json.dumps(updated))
                        rejected = self.cli('index', '--full', '--resume', code=1, raw=True, timeout=120)
                        self.assertIn('INDEX_CHECKPOINT_MISMATCH', rejected)
                        self.assertIn('invalid Rust batch', rejected)
                        self.assertEqual(self.cli('overview')[1]['revision'], first)
                        saved[0].write_bytes(original)
                        receipt.write_bytes(stored_receipt)
                previous = set(active_revisions(self.home))
                result = self.cli('index', '--full', '--resume', timeout=120)[1]
                self.assertEqual(set(active_revisions(self.home)) - previous, {result['revision']})
                self.assertEqual(read_graph_snapshot(self.home, result['revision']), expected)
                self.assertFalse(list((self.home / 'index-checkpoints').iterdir()))
                with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
                    events = [body for body, in db.execute('SELECT body FROM events WHERE task=?', (result['report'],))]
                hits = sum('batch_checkpoint_hit ' in event for event in events)
                recomputed = sum('batch_checkpoint_saved ' in event for event in events)
                self.assertEqual(hits, int(committed), events)
                self.assertGreater(recomputed, 0, events)
                if planned:
                    self.assertEqual(hits + recomputed, planned, events)
                first = result['revision']


if __name__ == '__main__':
    unittest.main()
