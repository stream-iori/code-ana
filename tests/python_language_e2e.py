#!/usr/bin/env python3
"""Real Pyrefly worker, frozen inputs, publication and query regressions."""
from product_support import active_graph, revision_metadata
import contextlib
import hashlib
import json
import pathlib
import os
import signal
import sys
import shutil
import sqlite3
import subprocess
import tempfile
import time
import unittest
from python_product_audit import audit_calls
from product_support import ProductHarness, ROOT, BIN, FIX, JDK


from python_product_support import PythonHarness
from backend_test_support import requires_backends


class PythonLanguage(PythonHarness):
    def test_analysis_only_stub_has_binding_evidence_and_no_live_blob(self):
        dependency = self.root/'dependency'
        dependency.mkdir()
        stub = dependency/'dep_api.pyi'
        stub.write_text('def fetch(value: int) -> int: ...\n')
        source = self.project/'main.py'
        source.write_text(source.read_text()+'\nfrom dep_api import fetch\ndef use_stub(): return fetch(1)\n')
        script = BIN/'codeana-export-python-inputs'
        if not script.exists() and 'CODEANA_TEST_BIN' not in os.environ:
            script = ROOT/'scripts/export-python-inputs.py'
        subprocess.run(['python3', str(script), '--project', str(self.project), '--source-root', '.',
                        '--python-version', '3.12', '--platform', 'darwin', '--dependency-root',
                        str(dependency)], check=True, capture_output=True)
        rows, result = self.cli('index', 'build', '--full', timeout=90)
        digest = hashlib.sha256(stub.read_bytes()).hexdigest()
        self.assertGreaterEqual(rows[0]['source_archive']['omitted_instances'], 1)
        self.assertFalse(any((self.home/'blobs').glob(digest+'*')))
        call = next(c for c in self.cli('calls', 'use_stub', '--revision', result['revision'])[0]
                    if c['to'] == 'external:dep_api.fetch')
        self.assertEqual(call['target_kind'], 'function')
        self.assertEqual(call['target_origin'], dict(kind='python_stub', identity='dep_api', sha256=digest))
        revision = revision_metadata(self.home, result['revision'])
        path = next(f['path'] for f in revision['manifest']['files'] if f['hash'] == digest)
        _, unavailable = self.cli('source', path, '--source-mode', 'archive', '--revision', result['revision'], code=1)
        self.assertEqual(unavailable['code'], 'SOURCE_UNAVAILABLE')
        self.assertIn('body not archived', unavailable['message'])
        _, text = self.cli('search', 'text', 'fetch', '--path', '**/*.pyi', '--source-mode', 'archive', '--revision', result['revision'])
        self.assertFalse(text['evidence']['enumeration'])
        self.assertIn('body_not_archived', text['evidence']['reasons'])

    def test_inference_queries_reuse_strict_and_stale_inputs(self):
        _, terminal = self.cli('index', 'build', timeout=90)
        first = terminal['revision']
        with self.db(first) as db:
            self.assertGreater(db.execute("SELECT count(*) FROM nodes WHERE language='python'").fetchone()[0], 5)
            self.assertGreater(db.execute("SELECT count(*) FROM call_sites WHERE language='python'").fetchone()[0], 5)
            self.assertEqual(db.execute("SELECT count(*) FROM call_sites WHERE language='java'").fetchone()[0], 0)
        self.assertTrue(self.cli('resolve', 'factory')[0])
        self.assertTrue(self.cli('calls', 'exercise')[0])
        before = self.canonical(first)
        rows, reused = self.cli('index', 'build', timeout=90)
        self.assertEqual(reused['publication'], 'unchanged')
        self.assertEqual(reused['revision'], first)
        self.assertEqual(terminal['manifest'], reused['manifest'])
        self.assertEqual(before, self.canonical(reused['revision']))
        first = reused['revision']
        self.cli('index', 'build', '--strict', code=3, timeout=90)
        self.assertEqual(self.cli('overview')[1]['revision'], first)
        source = self.project/'main.py'
        source.write_text(source.read_text()+'\ndef added():\n    return factory().run()\n')
        probe = 'value = "😀"\r\ndef helper(): return value\rdef newline_probe():\n    return helper()\n'
        (self.project/'coordinates.py').write_bytes(probe.encode())
        self.cli('index', 'build', code=1)
        self.assertEqual(self.cli('overview')[1]['revision'], first)
        self.export()
        rows, changed = self.cli('index', 'build', timeout=90)
        self.assertEqual(rows[0]['mode'], 'full')
        delta_graph = self.canonical(changed['revision'])
        self.assertNotEqual(before['nodes'], delta_graph['nodes'])
        full = self.cli('index', 'build', '--full', timeout=90)[1]['revision']
        self.assertEqual(delta_graph, self.canonical(full))
        declaration = self.cli_record('resolve', 'newline_probe', '--unique', '--revision', full)
        found = self.cli_record('source', declaration['id'], '--source-mode', 'archive', '--revision', full)
        self.assertEqual(declaration['attributes']['name_range'],
                         dict(begin_line=3, begin_column=5, end_line=3, end_column=18))
        self.assertEqual(found['range'], dict(begin_line=3, begin_column=1, end_line=4, end_column=20))
        self.assertEqual(found['text'], 'def newline_probe():\n    return helper()')


    def test_nine_frozen_probes_and_python_dispatch(self):
        first = self.cli('index', 'build', timeout=90)[1]['revision']
        cases = json.loads((self.project/'probe-expected.json').read_text())
        results = audit_calls(active_graph(self.home, first), cases)
        self.assertEqual(len(results), 9)
        self.assertTrue(all(r['passed'] for r in results), results)
        direct = next(r for r in results if r['id'] == 'direct')
        candidates = self.cli('dispatch', direct['call_site'])[0]
        self.assertTrue(candidates)
        self.assertTrue(all(r.get('algorithm') == 'pyrefly-static' for r in candidates))
        self.cli('dispatch', direct['call_site'], '--algorithm', 'cha', code=1)


    def test_optional_pyproject_controls_and_current_inventory(self):
        pyproject = self.project/'pyproject.toml'
        fixture = FIX/'python/metadata/pyproject.toml'
        if not fixture.exists() and 'CODEANA_TEST_FIXTURES' not in os.environ:
            fixture = ROOT/'fixtures/python/metadata/pyproject.toml'
        pyproject.write_bytes(fixture.read_bytes())
        script = BIN/'codeana-export-python-inputs'
        if not script.exists() and 'CODEANA_TEST_BIN' not in os.environ:
            script = ROOT/'scripts/export-python-inputs.py'
        def metadata_export():
            subprocess.run(['python3', str(script), '--project', str(self.project), '--source-root', '.',
                            '--python-version', '3.12', '--platform', 'darwin', '--pyproject', 'pyproject.toml',
                            '--extra', 'dev'], check=True, capture_output=True)
        metadata_export()
        first = self.cli('index', 'build', timeout=90)[1]['revision']
        doctor = self.cli('doctor')[0][0]['python_worker']
        self.assertEqual(doctor['project_metadata']['selected_extras'], ['dev'])
        pyproject.write_text(pyproject.read_text()+'\n# metadata changed\n')
        self.cli('index', 'build', code=1)
        self.assertEqual(self.cli('overview')[1]['revision'], first)
        metadata_export()
        self.assertEqual(self.cli('index', 'build', timeout=90)[0][0]['mode'], 'full')
        self.export()
        path = self.project/'.code-ana/python-inputs.json'
        self.assertEqual(json.loads(path.read_text())['schema_version'], 3)
        self.cli('index', 'build', timeout=90)
        unchanged = self.cli('index', 'build', timeout=90)[1]
        self.assertEqual(unchanged['publication'], 'unchanged')

    @requires_backends('rust', 'python')
    def test_rust_and_python_publish_together(self):
        self.add_rust()
        self.export()
        first = self.cli('index', 'build', timeout=90)[1]['revision']
        with self.db(first) as db:
            languages = {row[0] for row in db.execute('SELECT DISTINCT language FROM nodes')}
            self.assertTrue({'rust', 'python'} <= languages)

    def test_deleted_empty_and_missing_import_recovery(self):
        source = self.project/'main.py'
        source.write_text('from missing import make\ndef invoke():\n    return make().run()\n')
        self.export()
        first = self.cli('index', 'build', timeout=90)[1]
        self.assertFalse(first['evidence']['semantic'])
        report = self.cli('report', 'show', first['report'])[0][0]
        self.assertEqual(report['schema_version'], 7)
        self.assertEqual({c['details']['backend'] for c in report['contexts']}, {'python'})
        with self.db(first['revision']) as db:
            groups = dict(db.execute('SELECT code,sum(occurrence_count) FROM index_diagnostics GROUP BY code'))
        self.assertEqual(report['summary']['diagnostics']['groups'], groups)
        self.assertGreater(groups.get('missing-import', 0), 0)
        markdown = self.markdown(first['report'])
        self.assertIn('missing-import', markdown)
        self.assertIn('Coverage:', markdown)
        (self.project/'missing.py').write_text('class Service:\n    def run(self):\n        return 1\ndef make():\n    return Service()\n')
        self.export()
        recovered = self.cli('index', 'build', timeout=90)[1]['revision']
        self.assertTrue(self.cli('resolve', 'Service')[0])
        with self.db(recovered) as db:
            self.assertEqual(db.execute("SELECT count(*) FROM index_diagnostics WHERE code='missing-import'").fetchone()[0], 0)
        (self.project/'missing.py').unlink()
        source.write_text('')
        (self.project/'probe.py').unlink()
        self.export()
        deleted = self.cli('index', 'build', timeout=90)[1]['revision']
        with self.db(deleted) as db:
            self.assertEqual(db.execute('SELECT count(*) FROM call_sites').fetchone()[0], 0)
            self.assertEqual(db.execute("SELECT count(*) FROM nodes WHERE source_file='missing.py'").fetchone()[0], 0)
        deleted_graph = self.canonical(deleted)
        full = self.cli('index', 'build', '--full', timeout=90)[1]['revision']
        self.assertEqual(deleted_graph, self.canonical(full))
        source.unlink()
        self.export()
        empty = self.cli('index', 'build', timeout=90)[1]['revision']
        with self.db(empty) as db:
            self.assertEqual(db.execute('SELECT count(*) FROM nodes').fetchone()[0], 0)
            self.assertEqual(db.execute('SELECT count(*) FROM call_sites').fetchone()[0], 0)

    def test_cancel_crash_and_recovery_preserve_head(self):
        good = self.cli('index', 'build', timeout=90)[1]['revision']
        source = self.project/'main.py'
        source.write_text(source.read_text()+'\n'+''.join(f'def generated_{i}():\n    return factory().run()\n' for i in range(2500)))
        self.export()
        for action in ('cancel', 'crash'):
            with self.subTest(action=action):
                task = self.cli_record('index', 'build', '--full', '--background')['task']
                until = time.monotonic()+20
                worker = None
                while time.monotonic() < until:
                    rows = subprocess.check_output(['ps', '-axo', 'pid=,ppid=,comm='], text=True)
                    workers = [int(f[0]) for line in rows.splitlines() if len(f := line.split(None, 2)) == 3 and int(f[1]) == self.daemon.pid and 'codeana-python-worker' in f[2]]
                    if workers:
                        worker = workers[0]
                        break
                    time.sleep(.02)
                self.assertIsNotNone(worker, self.daemon_log())
                # A private candidate is created only after the validated Begin.
                until = time.monotonic()+20
                while time.monotonic() < until and not list((self.home/'candidates').glob('*/stage.db')):
                    time.sleep(.02)
                self.assertTrue(list((self.home/'candidates').glob('*/stage.db')), 'Begin was not observed')
                if action == 'cancel':
                    self.cli('task', 'cancel', task, raw=True)
                else:
                    os.kill(worker, signal.SIGKILL)
                self.cli('task', 'watch', task, code=130 if action == 'cancel' else 1, timeout=30)
                self.assertEqual(self.cli('overview')[1]['revision'], good)
                until = time.monotonic()+5
                while time.monotonic() < until:
                    try:
                        os.kill(worker, 0)
                    except ProcessLookupError:
                        break
                    time.sleep(.05)
                else:
                    self.fail('Python worker leaked after '+action)
        source.write_text('def recovered():\n    return 1\n')
        self.export()
        self.cli('index', 'build', timeout=90)
        self.assertTrue(self.cli('resolve', 'recovered')[0])


class PythonJava(PythonHarness):
    """Native Java combinations run separately after the Java fixture gate."""
    @requires_backends('java', 'rust', 'python')
    def test_java_python_and_three_language_publication(self):
        self.add_java()
        self.export()
        first = self.cli('index', 'build', timeout=180)[1]['revision']
        with self.db(first) as db:
            self.assertTrue({'java', 'python'} <= {r[0] for r in db.execute('SELECT DISTINCT language FROM nodes')})
        self.add_rust()
        self.export()
        published = self.cli('index', 'build', timeout=180)[1]
        combined = published['revision']
        with self.db(combined) as db:
            self.assertTrue({'java', 'rust', 'python'} <= {r[0] for r in db.execute('SELECT DISTINCT language FROM nodes')})
        before = self.canonical(combined)
        reused = self.cli('index', 'build', timeout=180)[1]
        self.assertEqual(reused['publication'], 'unchanged')
        self.assertEqual(reused['revision'], combined)
        self.assertEqual(reused['manifest'], published['manifest'])
        self.assertEqual(before, self.canonical(reused['revision']))


if __name__ == '__main__':
    # The default Rust/Python package intentionally has no Java SDK.
    if len(sys.argv) == 1:
        unittest.main(defaultTest='PythonLanguage')
    else:
        unittest.main()
