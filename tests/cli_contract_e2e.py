#!/usr/bin/env python3
"""Agent CLI contract: real processes, explicit codecs, delivery and durable effects."""
import json
import os
import pathlib
import re
import sqlite3
import subprocess
import tempfile
import time
import unittest
from unittest.mock import patch
from product_support import MockProductHarness, BIN, ROOT

COMMANDS = ['hello', 'daemon status', 'daemon drain', 'daemon stop', 'daemon restart',
            'task status', 'task watch', 'task cancel', 'java-inputs export',
            'index', 'compare', 'doctor', 'resolve', 'search-code', 'search-comments', 'structure',
            'calls', 'call-sites', 'references', 'source', 'annotations', 'type-relations',
            'callable-relations', 'runtime-implementations', 'dispatch', 'trace', 'overview',
            'search-text', 'pipeline', 'query-batch', 'report', 'gc', 'recover']


class CliContract(MockProductHarness):
    def invoke(self, *args, project=True, cwd=None, timeout=30):
        command = [str(BIN / 'codeana-cli'), '--home', str(self.home)]
        if project:
            command += ['--project', str(self.project)]
        return subprocess.run(command + list(map(str, args)), capture_output=True, cwd=cwd, timeout=timeout)

    def test_all_command_help_and_local_rejection_without_task_or_daemon(self):
        guidance = {
            'calls': (b'Query:', b'Scope and version:', b'Delivery:', b'Execution:',
                      b'guard with the returned --revision', b'Stage options: --direction'),
            'source': (b'read the full declaration in the worktree',),
            'search-text': (b'Search the current worktree', b'--revision to guard the graph version'),
            'search-code': (b'read the current worktree',),
            'pipeline': (b'[FILE]', b'resolve main --unique', b'source --from entity',
                         b'Set --target on the trace stage.',
                         b'codeana-cli pipeline --cursor CURSOR'),
            'query-batch': (b'use the returned revision in the plan', b'REVISION_CHANGED'),
            'index': (b'one active checkout', b'--activate', b'terminal revision and manifest'),
            'compare': (b'--verify <REQUEST>', b'Continue with --cursor', b'--verify-ref <REF>'),
            'call-sites': (b'--compact',),
            'report': (b'--format markdown --export NEWPATH',),
        }
        for command in ['', 'daemon', 'task', 'java-inputs', *COMMANDS]:
            # Actions are positional; their shared command help describes action-specific options.
            for flag in ('-h', '--help'):
                with self.subTest(command=command, flag=flag):
                    result = self.invoke(*command.split(), flag, project=False)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    help_text = b' '.join(result.stdout.split())
                    for instruction in guidance.get(command, ()):
                        self.assertIn(instruction, help_text)
                    self.assertNotIn(b'git status --short', help_text)
                    self.assertNotRegex(result.stdout, rb'--format\s+json|(?:possible values:|default:)[^\n]*\bjson\b')
                    if command == 'pipeline':
                        self.assertNotIn(b'[SELECTOR]', help_text)
        root = self.invoke('--help', project=False).stdout
        menu = root.split(b'Commands:\n', 1)[1].split(b'Options:', 1)[0]
        top_level = set(re.findall(rb'^  ([a-z-]+)\s{2,}', menu, re.M)) - {b'help'}
        self.assertEqual(top_level, {name.split()[0].encode() for name in COMMANDS})
        root_help = b' '.join(root.split())
        self.assertIn(b'unknown scope. Omission means no confirmed signal', root_help)
        self.assertIn(b'code-ana Skill', root_help)
        for args in [('calls', 'main', '--full'), ('overview', '--activate'), ('compare', 'HEAD'), ('diff', '--name', 'files'),
                     ('diff', '--base', 'before', '--target', 'after', '--world', 'ignored'),
                     ('snapshot', 'before', '--name', 'analysis'),
                     ('index', '--background', '--export', self.root / 'bad'),
                     ('report', 'missing', '--format', 'markdown'),
                     ('snapshot', 'before', '--kind', 'files', '--full'),
                     ('search-text', '[', '--regex'),
                     ('task', 'status', 'missing', '--after-seq', '1'),
                     ('pipeline',), ('pipeline', 'a.txt', '--cursor', 'page:1')]:
            result = self.invoke(*args, project=False)
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertEqual(result.stdout, b'')
        unused_home = self.root / 'unused-home'
        command = [str(BIN / 'codeana-cli'), '--home', str(unused_home),
                   '--project', str(self.project), 'pipeline']
        spec = self.root / 'invalid-pipeline.txt'
        for contents, diagnostics in [
            (b'resolve main --revision rev_1\n', (b'line 1 (resolve)', b'--revision', b'outer')),
            (b'resolve main\n\ncalls --max-records=1\n', (b'line 3 (calls)', b'--max-records', b'outer')),
            (b'trace main\n', (b'line 1 (trace)', b'--target', b'trace stage')),
            (b'resolve main --kind method\n', (b'line 1 (resolve)', b'--kind', b'outer')),
            (b'source --meta\n', (b'line 1 (source)', b'--meta', b'this stage')),
            (b'\nsource --not-a-field\n', (b'line 2 (source)', b'--not-a-field')),
            (b'\nsource --help\n', (b'line 2 (source)', b'--help')),
            (b'resolve main\n\ncalls --depth 33\n', (b'line 3 (calls)', b'--depth')),
            (b'calls main --direction both\n', (b'line 1 (calls)', b'--direction')),
            (b'references main --relation extends\n', (b'line 1 (references)', b'--relation')),
            (b'calls main\n\nsource\n', (b'line 3 (source)', b'--from')),
            (b'resolve main\nsource --from site\n', (b'line 2 (source)', b'--from')),
            (b'overview\nsource\n', (b'line 2 (source)', b'no navigable endpoints')),
            (b'trace main --target greet\nsource --from site\n', (b'line 2 (source)', b'--from site')),
            (b'resolve main\n\ntrace\n', (b'line 3 (trace)', b'--target', b'trace stage')),
            (b'source\n', (b'line 1 (source)', b'selector')),
            (b"source 'unclosed\n", (b'line 1 (source)', b'unterminated')),
            (b'pipeline other.txt\n', (b'line 1 (pipeline)', b'non-nested')),
            (b'resolve main\n' * 17, (b'line 17 (resolve)', b'maximum 16 stages')),
            (b'\n  \n', (b'at least one stage',)),
            (b'\xff', (b'UTF-8',)),
            (b'x' * (1024 * 1024 + 1), (b'maximum 1 MiB',)),
        ]:
            with self.subTest(diagnostics=diagnostics):
                spec.write_bytes(contents)
                result = subprocess.run(command + [str(spec)], capture_output=True, timeout=5)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertEqual(result.stdout, b'')
                for fragment in diagnostics:
                    self.assertIn(fragment, result.stderr)
        spec.unlink()
        missing = subprocess.run(command + [str(spec)], capture_output=True, timeout=5)
        self.assertEqual(missing.returncode, 1, missing.stderr)
        self.assertEqual(missing.stdout, b'')
        self.assertIn(b'read pipeline file', missing.stderr)
        self.assertIn(b'invalid-pipeline.txt', missing.stderr)
        self.assertFalse((unused_home / 'endpoint.json').exists(), 'local rejection must precede daemon startup')
        self.assertFalse((unused_home / 'catalog.db').exists(), 'local rejection must leave no task catalog')
        with sqlite3.connect(self.home / 'catalog.db') as db:
            self.assertEqual(db.execute('SELECT count(*) FROM tasks').fetchone()[0], 0)

    def test_text_source_grouping_closure_and_explicit_json(self):
        indexed = self.invoke('index')
        self.assertEqual(indexed.returncode, 0, indexed.stderr)
        text = indexed.stdout.decode()
        self.assertTrue(text.endswith('end\n'))
        self.assertIn('index: published\n', text)
        revision = self.cli('overview')[1]['revision']
        self.assertEqual(text.count('revision: '), 1)
        self.assertIn(f'revision: {revision}\n', text)
        self.assertRegex(text, r'manifest: [0-9a-f]{64}\n')
        for field in ('codeana-text-v1', 'record {', 'producer:', 'profile:'):
            self.assertNotIn(field, text)
        rows = self.cli('search-code', 'greet')[0]
        source = self.invoke('source', rows[0]['id'])
        self.assertEqual(source.returncode, 0, source.stderr)
        text = source.stdout.decode()
        self.assertIn('```java\n', text)
        self.assertNotIn(' | ', text)
        self.assertTrue(text.endswith('end\n'))
        rendered = self.invoke('search-code', 'greet').stdout.decode()
        self.assertTrue(rendered.startswith(f'revision: {revision}\n'))
        self.assertEqual(rendered.count('revision: '), 1)
        self.assertNotIn('stale:', rendered)
        self.assertEqual(rendered.count('src/App.java'), 1)
        self.assertNotIn('display_name', rendered)
        self.assertNotIn('package: \"\"', rendered)
        sites = self.invoke('call-sites', 'main').stdout.decode()
        self.assertIn('target: greet', sites)
        self.assertNotIn('stable_hash:', sites)
        self.assertEqual(sites.count('call-site:'), 2)
        structured = json.loads(self.invoke('source', rows[0]['id'], '--format', 'json').stdout)
        self.assertEqual(len(structured['records']), 1)
        self.assertEqual(structured['delivery']['state'], 'complete')
        self.assertIn('hello', structured['records'][0]['text'])

    def test_checked_source_modes_match_across_query_entries(self):
        revision = self.cli('index')[1]['revision']
        source = self.project / 'src/App.java'
        original = source.read_bytes()
        source.write_bytes(original + b'\r\n// new_worktree_marker\r\n')
        guarded = ('--revision', revision)
        direct = self.invoke('source', 'src/App.java', *guarded)
        self.assertEqual(direct.returncode, 1, direct.stderr)
        self.assertIn(b'SOURCE_HASH_MISMATCH', direct.stdout)
        captured = self.invoke('source', 'src/App.java', '--source-mode', 'archive', *guarded)
        self.assertEqual(captured.returncode, 0, captured.stderr)
        self.assertIn(b'source: archive', captured.stdout)
        self.assertNotIn(b'new_worktree_marker', captured.stdout)
        live = self.invoke('search-text', 'new_worktree_marker', *guarded)
        self.assertEqual(live.returncode, 0, live.stderr)
        self.assertIn(b'source: worktree capture', live.stdout)
        self.assertIn(b'// new_worktree_marker', live.stdout)
        stale = self.invoke('search-text', 'new_worktree_marker', '--revision', 'rev_wrong')
        self.assertIn(b'REVISION_CHANGED', stale.stdout)
        self.assertNotIn(b'// new_worktree_marker', stale.stdout)

        selection = self.root / 'source.plan'
        selection.write_text('source src/App.java --source-mode archive\n')
        pipeline = self.invoke('pipeline', selection, *guarded, '--format', 'json')
        single = self.invoke('source', 'src/App.java', *guarded, '--source-mode', 'archive', '--format', 'json')
        self.assertEqual(json.loads(pipeline.stdout)['records'], json.loads(single.stdout)['records'])
        batch = self.root / 'batch.plan'
        batch.write_text(json.dumps(dict(revision=revision, branches=[
            dict(name=mode, operation='source', selector='src/App.java', source_mode=mode)
            for mode in ('archive', 'worktree')])))
        result = self.invoke('query-batch', batch, '--format', 'json')
        self.assertEqual(result.returncode, 0, result.stderr)
        archive, worktree = json.loads(result.stdout)['branches']
        self.assertEqual(archive['records'], json.loads(single.stdout)['records'])
        self.assertEqual(archive['evidence']['basis']['source_mode'], 'archive')
        self.assertEqual(worktree['result']['code'], 'SOURCE_HASH_MISMATCH')

    def test_compact_call_sites_keep_occurrence_ids_locations_and_frozen_pages(self):
        self.cli('index')
        args = ('call-sites', 'main', '--direction', 'out')
        legacy = self.invoke(*args, '--format', 'json')
        records = json.loads(legacy.stdout)['records']
        self.assertGreater(len(records), 1)
        full = self.invoke(*args, '--compact')
        self.assertEqual(full.returncode, 0, full.stderr)
        self.assertEqual(full.stdout.count(b'caller:'), 1)
        for record in records:
            self.assertIn(record['id'].encode(), full.stdout)
            at = record['range']
            position = f"@{at['begin_line']}:{at['begin_column']}–{at['end_line']}:{at['end_column']}"
            self.assertIn(position.encode(), full.stdout)
            for target in record.get('call_targets', []):
                self.assertIn(target['target'].encode(), full.stdout)

        first = self.invoke(*args, '--compact', '--max-records', '1')
        cursor = re.search(rb'^cursor: (\S+)', first.stdout, re.M).group(1).decode()
        mismatch = self.invoke('call-sites', '--cursor', cursor, '--format', 'json')
        self.assertNotEqual(mismatch.returncode, 0)
        self.assertIn(b'CURSOR_OPTIONS_MISMATCH', mismatch.stderr)
        export = self.root / 'call-sites.txt'
        rest = self.invoke('call-sites', '--cursor', cursor, '--export', export)
        self.assertEqual(rest.returncode, 0, rest.stderr)
        self.assertIn(b'exported:', rest.stdout)
        next_page = export.read_text()
        self.assertTrue(next_page.endswith('end\n'))
        self.assertNotIn(records[0]['id'], next_page)
        self.assertTrue(all(record['id'] in next_page for record in records[1:]))

        for flags in (('--detail',), ('--background',), ('--format', 'json')):
            invalid = self.invoke(*args, '--compact', *flags)
            self.assertEqual(invalid.returncode, 2)
            self.assertFalse(invalid.stdout)
        # Reuse the public identity rather than selecting an ambiguous short name.

    def test_direct_query_bypasses_the_catalog_writer_and_background_is_replayable(self):
        revision = self.cli('index')[1]['revision']
        (self.project / 'bounded.txt').write_text('one bounded hit\n')
        with sqlite3.connect(self.home / 'catalog.db') as db:
            counts = lambda: tuple(db.execute(f'SELECT count(*) FROM {table}').fetchone()[0]
                                   for table in ('tasks', 'events'))
            before = counts()
            db.execute('BEGIN IMMEDIATE')
            records = []
            for args in (('resolve', 'greet'), ('search-code', 'greet'),
                         ('search-text', 'bounded hit', '--path', 'bounded.txt')):
                result = self.invoke(*args, '--format', 'json', timeout=3)
                self.assertEqual(result.returncode, 0, result.stderr)
                response = json.loads(result.stdout)
                self.assertTrue(response['records'])
                self.assertEqual(response['delivery']['cursor'], '')
                records.append(response['records'])
            self.assertEqual(counts(), before)
            self.assertEqual(db.execute("SELECT count(*) FROM objects WHERE kind='page'").fetchone()[0], 0)
            db.rollback()
        task = self.cli_record('resolve', 'greet', '--revision', revision, '--background')['task']
        self.wait_task(task, 'terminal')
        self.stop()
        self.start()
        replay = json.loads(self.invoke('task', 'watch', task, '--format', 'json', project=False).stdout)
        self.assertEqual(replay['result']['revision'], revision)
        self.assertEqual([event['record'] for event in replay['events'] if 'record' in event], records[0])

    def test_direct_query_and_worker_finish_with_diagnostic_writer_paused(self):
        self.require_debug_faults()
        self.cli('index')
        self.stop()
        self.start('pause:diagnostic_writer')
        try:
            reached = self.home / 'test-fault-reached'
            until = time.monotonic() + 3
            while not reached.exists():
                self.assertLess(time.monotonic(), until)
                time.sleep(.02)
            self.assertEqual(self.invoke('resolve', 'greet', timeout=3).returncode, 0)
            self.assertEqual(self.cli('index', '--full', timeout=10)[1]['publication'], 'published')
            self.state('hang')
            task = self.cli_record('index', '--full', '--background')['task']
            self.wait_task(task)
            self.cli('task', 'cancel', task)
            self.assertEqual(self.wait_task(task, 'terminal')['terminal']['code'], 'CANCELLED')
        finally:
            (self.home / 'test-fault-release').write_text('release')

    def test_query_trace_links_direct_execution_and_worker_reports_without_selector(self):
        self.stop()
        with patch.dict(os.environ, CODEANA_PERFORMANCE_TIMINGS_DIR=str(self.root / 'timings')):
            self.start()
            revision = self.cli('index')[1]['revision']
            reply = self.invoke('resolve', 'greet', '--revision', revision, '--format', 'json')
            repeated = self.invoke('resolve', 'greet', '--revision', revision, '--format', 'json')
        self.assertEqual(reply.returncode, 0, reply.stderr)
        self.assertEqual(repeated.returncode, 0, repeated.stderr)
        result = json.loads(reply.stdout)
        self.assertEqual(result['result']['code'], 'OK')
        client = [json.loads(line) for line in reply.stderr.splitlines() if line.startswith(b'{')]
        trace_id = next(event['trace_id'] for event in client if event['event'] == 'client_end')
        self.assertTrue({'cli_discovery', 'cli_connect', 'cli_handshake', 'cli_query'}
                        <= {event.get('phase') for event in client})
        until = time.monotonic() + 3
        while True:
            events = self.diagnostics()
            related = [e for e in events if e.get('trace_id') == trace_id]
            terminal = next((e for e in related if e['event'] == 'request_end'), None)
            if terminal and any(e['event'] == 'worker_report' and e['data']['stage'] == 'RESULT'
                                and e.get('task_id') and e['data']['attempt'] for e in events):
                break
            self.assertLess(time.monotonic(), until, events[-12:])
            time.sleep(.02)
        self.assertEqual(terminal['revision'], revision)
        self.assertEqual(terminal['data']['code'], 'OK')
        self.assertTrue({e.get('phase') for e in related} >= {
            'queue', 'coord_wait', 'coord_hold', 'revision_metadata', 'revision_decode',
            'sqlite_open', 'sqlite_validate', 'reader_metadata', 'graph_scan', 'query_execute',
            'encode', 'delivery_encode',
        })
        self.assertNotIn('greet', json.dumps(related))
        self.assertNotIn('task_id', terminal)
        self.assertNotIn('persist_events', {e.get('phase') for e in related})
        self.assertTrue(any(e['event'] == 'graph_scan_metrics' and e['data']['vm_steps'] > 0 for e in related))
        self.assertIn('miss', {e['data']['action'] for e in related if e['event'] == 'connection_pool'})
        repeated_client = [json.loads(line) for line in repeated.stderr.splitlines() if line.startswith(b'{')]
        repeated_id = next(e['trace_id'] for e in repeated_client if e['event'] == 'client_end')
        self.assertNotEqual(trace_id, repeated_id)
        self.assertEqual(result['records'], json.loads(repeated.stdout)['records'])
        until = time.monotonic() + 3
        while True:
            warm = [event for event in self.diagnostics() if event.get('trace_id') == repeated_id]
            if any(e['event'] == 'request_end' for e in warm):
                break
            self.assertLess(time.monotonic(), until, warm)
            time.sleep(.02)
        self.assertNotIn('sqlite_open', {e.get('phase') for e in warm})
        self.assertNotIn('revision_decode', {e.get('phase') for e in warm})
        self.assertIn('hit', {e['data']['action'] for e in warm if e['event'] == 'connection_pool'})
        self.assertEqual({e['generation'] for e in warm}, {terminal['generation']})

    def test_worker_can_publish_after_the_diagnostic_receiver_disconnects(self):
        self.require_debug_faults()
        self.stop()
        self.start('error:worker_diagnostic_receiver')
        result = self.cli('index', timeout=10)[1]
        self.assertEqual(result['publication'], 'published')
        self.assertEqual(self.invoke('resolve', 'greet', timeout=3).returncode, 0)
        self.stop()
        self.assertIn('worker_diagnostic_unavailable', {e['event'] for e in self.diagnostics()})

    def diagnostics(self):
        return [json.loads(line) for line in (self.home / 'logs/daemon.jsonl').read_bytes().splitlines(keepends=True)
                if line.endswith(b'\n')]

    def test_cursor_only_restores_format_filters_and_frozen_bytes_from_another_cwd(self):
        source = self.project / 'page.txt'
        source.write_text('hit one\nhit two\nhit three\n')
        first = json.loads(self.invoke('search-text', 'hit', '--path', 'page.txt', '--max-records', '1', '--format', 'json').stdout)
        cursor = first['delivery']['cursor']
        self.assertTrue(cursor)
        self.assertTrue(first['evidence']['enumeration'])
        source.write_text('new workspace\n')
        remaining = self.invoke('search-text', '--cursor', cursor, '--max-records', '100', project=False, cwd=self.root)
        self.assertEqual(remaining.returncode, 0, remaining.stderr)
        page = json.loads(remaining.stdout)
        self.assertEqual([r['text'] for r in page['records']], ['hit two', 'hit three'])
        mismatch = self.invoke('search-text', '--cursor', cursor, '--format', 'text')
        self.assertNotEqual(mismatch.returncode, 0)
        self.assertIn(b'CURSOR_OPTIONS_MISMATCH', mismatch.stderr)
        switched = self.invoke('search-text', 'new', '--cursor', cursor)
        self.assertEqual(switched.returncode, 2)
        # Incompatible old projection is refused, never silently re-executed.
        page_id = cursor.rsplit(':', 1)[0]
        with sqlite3.connect(self.home / 'catalog.db') as db:
            body = json.loads(db.execute("SELECT body FROM objects WHERE kind='page' AND id=?", (page_id,)).fetchone()[0])
            body.pop('projection_version')
            db.execute("UPDATE objects SET body=? WHERE kind='page' AND id=?", (json.dumps(body), page_id))
        old = self.invoke('search-text', '--cursor', cursor)
        self.assertNotEqual(old.returncode, 0)
        self.assertIn(b'INVALID_CURSOR', old.stderr)

    def test_export_is_no_clobber_and_does_not_repeat_a_write_task(self):
        target = self.root / 'result.txt'
        first = self.invoke('index', '--export', target, '--request-id', 'export-once')
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertIn(b'exported:', first.stdout)
        self.assertTrue(target.read_bytes().endswith(b'end\n'))
        before = target.read_bytes()
        second = self.invoke('index', '--export', target, '--request-id', 'different-write')
        self.assertNotEqual(second.returncode, 0)
        self.assertEqual(target.read_bytes(), before)
        with sqlite3.connect(self.home / 'catalog.db') as db:
            self.assertEqual(db.execute('SELECT count(*) FROM tasks').fetchone()[0], 1)
        markdown = self.root / 'report.md'
        report = self.cli('index')[1]['report']
        result = self.invoke('report', report, '--format', 'markdown', '--export', markdown)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(markdown.read_text().startswith('#'))

    def test_asset_and_readiness_commands_keep_preview_reference_and_execution_distinct(self):
        revision = self.cli('index')[1]['revision']
        readiness = self.invoke('doctor')
        self.assertEqual(readiness.returncode, 0, readiness.stderr)
        self.assertIn(b'mock_fixture_only', readiness.stdout)
        self.assertNotIn(b'effective:', readiness.stdout)
        self.assertTrue(readiness.stdout.endswith(b'end\n'))
        preview = self.cli_record('gc')
        self.assertFalse(preview['execute'])
        self.assertIn(revision, preview['protected'])
        executed = self.cli_record('gc', '--execute')
        self.assertTrue(executed['execute'])
        self.assertEqual(self.cli('overview')[1]['revision'], revision)
        self.assertFalse(self.cli_record('recover')['execute'])
        self.assertTrue(self.cli_record('recover', '--execute')['execute'])
        self.assertEqual(self.cli('overview')[1]['revision'], revision)

    def test_watch_has_events_once_and_observation_boundary(self):
        task = self.cli_record('index', '--background')['task']
        watched = self.invoke('task', 'watch', task, '--format', 'json', '--max-output-bytes', '2048', project=False)
        self.assertEqual(watched.returncode, 0, watched.stderr)
        value = json.loads(watched.stdout)
        self.assertNotIn('records', value)
        self.assertLessEqual(len(watched.stdout), 2048)
        self.assertEqual(value['result']['publication'], 'published')
        seqs = [event['seq'] for event in value['events']]
        self.assertEqual(seqs, sorted(set(seqs)))
        resumed = self.invoke('task', 'watch', task, '--after-seq', '1', project=False)
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertIn(b'delivery: partial\n', resumed.stdout)
        self.assertTrue(resumed.stdout.endswith(b'end\n'))
        cancelled = self.invoke('task', 'cancel', task, project=False)
        self.assertIn(b'cancel: requested', cancelled.stdout)
        self.assertIn(b'publication: published', cancelled.stdout)

    def test_source_chunks_preserve_bytes_at_the_minimum_json_budget(self):
        body = ('````\r\nend\n\\"\t中😀' * 25).encode()
        (self.project / 'raw.txt').write_bytes(body)
        revision = self.cli('index', '--full')[1]['revision']
        first = self.invoke('source', 'raw.txt', '--source-mode', 'archive', '--revision', revision, '--format', 'json', '--max-output-bytes', '2048')
        self.assertEqual(first.returncode, 0, first.stderr)
        text = ''
        current = first
        while True:
            self.assertLessEqual(len(current.stdout), 2048)
            value = json.loads(current.stdout)
            text += ''.join(record['text'] for record in value['records'])
            cursor = value['delivery']['cursor']
            if not cursor:
                break
            current = self.invoke('source', '--cursor', cursor)
            self.assertEqual(current.returncode, 0, current.stderr)
        self.assertEqual(text.encode(), body)

    def test_text_pipeline_can_trace_with_an_explicit_shared_target(self):
        revision = self.cli('index')[1]['revision']
        path = self.root / 'trace.txt'
        path.write_text('resolve main\ntrace --from entity --target greet\n')
        rows, _ = self.cli('pipeline', path)
        self.assertEqual(rows[0]['nodes'], ['main', 'greet'])
        path.write_text('trace greet --target main\nsource --from callee\n')
        rows, terminal = self.cli('pipeline', path, '--revision', revision)
        self.assertEqual(rows, [])
        stages = terminal['evidence']['stages']
        skipped = stages[-1]
        self.assertEqual((skipped['stage'], skipped['operation']), (2, 'source'))
        self.assertTrue(skipped['skipped'])
        self.assertEqual(skipped['reasons'], ['no_input'])
        self.assertNotIn('basis', terminal['evidence'])
        path.write_text('trace main --target greet\nsource --from callee\n')
        source, _ = self.cli('pipeline', path, '--revision', revision)
        self.assertIn('greet', source[0]['text'])
        path.write_text('resolve main --unique\nsource --from entity\n')
        source, _ = self.cli('pipeline', path, '--revision', revision)
        self.assertIn('greet', source[0]['text'])
        path.write_text('resolve main --unique\ncall-sites --from entity\n')
        args = ('pipeline', path, '--revision', revision, '--format', 'json')
        complete = self.invoke(*args)
        self.assertEqual(complete.returncode, 0, complete.stderr)
        expected = json.loads(complete.stdout)
        first = self.invoke(*args, '--max-records', '1')
        self.assertEqual(first.returncode, 0, first.stderr)
        page = json.loads(first.stdout)
        self.assertEqual(page['delivery']['state'], 'page')
        self.assertEqual(page['delivery']['total'], len(expected['records']))
        self.assertTrue(page['evidence']['enumeration'])
        path.unlink()
        self.state('edited')
        self.assertNotEqual(self.cli('index')[1]['revision'], revision)
        records = list(page['records'])
        while cursor := page['delivery']['cursor']:
            resumed = self.invoke('pipeline', '--cursor', cursor, project=False, cwd=self.root)
            self.assertEqual(resumed.returncode, 0, resumed.stderr)
            page = json.loads(resumed.stdout)
            self.assertEqual(page['result']['revision'], revision)
            self.assertEqual(page['evidence'], expected['evidence'])
            records += page['records']
        self.assertEqual(records, expected['records'])

    def test_removed_history_commands_are_rejected_locally(self):
        self.stop()
        for command in ('snapshot', 'snapshot-list', 'snapshot-remove', 'diff'):
            response = self.invoke(command)
            self.assertEqual(response.returncode, 2, response.stdout)
        self.assertIsNone(self.daemon)

    def test_event_gaps_are_not_mistaken_for_a_complete_task_body(self):
        task = self.cli_record('index', '--background')['task']
        self.invoke('task', 'watch', task, project=False)
        with sqlite3.connect(self.home / 'catalog.db') as db:
            records = [(seq, body) for seq, body in db.execute('SELECT seq,body FROM events WHERE task=?', (task,)).fetchall() if 'Record' in json.loads(body)]
            self.assertTrue(records)
            db.execute('DELETE FROM events WHERE task=? AND seq=?', (task, records[0][0]))
        broken = self.invoke('task', 'watch', task, project=False)
        self.assertEqual(broken.returncode, 1)
        self.assertFalse(broken.stdout.endswith(b'end\n'))
        self.assertIn(b'EVENT_ORDER_INVALID', broken.stderr)
        self.assertEqual(self.task(task)['terminal']['publication'], 'published')

    def test_limited_computation_does_not_publish_an_invented_total(self):
        self.cli('index')
        config = self.project / '.code-ana/config.toml'
        config.write_text(config.read_text() + '\n[resources.query]\nmax_work=1\n')
        spec = self.root / 'text-query.txt'
        spec.write_text('search-text hello\n')
        for args in [('search-text', 'hello'), ('pipeline', spec)]:
            with self.subTest(operation=args[0]):
                result = self.invoke(*args, '--format', 'json')
                self.assertEqual(result.returncode, 0, result.stderr)
                value = json.loads(result.stdout)
                self.assertFalse(value['evidence']['enumeration'])
                self.assertIsNone(value['delivery']['total'])

    def pause_before_publish(self):
        self.require_debug_faults()
        self.cli('index')
        self.stop()
        self.state('edited')
        self.start('pause:before_publish')

    def wait_publication_pause(self):
        deadline = time.monotonic() + 10
        while not (self.home / 'test-fault-reached').exists():
            self.assertLess(time.monotonic(), deadline, self.daemon_log())
            time.sleep(.02)

    def test_stop_timeout_does_not_claim_exit(self):
        self.pause_before_publish()
        self.cli_record('index', '--background')
        try:
            self.wait_publication_pause()
            stopped = self.invoke('daemon', 'stop', '--deadline-seconds', '0', project=False)
            self.assertEqual(stopped.returncode, 124, stopped.stdout + stopped.stderr)
            self.assertNotIn(b'daemon: stopped', stopped.stdout)
            self.assertIn(b'TIMEOUT', stopped.stdout)
            self.assertIsNone(self.daemon.poll())
        finally:
            (self.home / 'test-fault-release').write_text('release')
            self.daemon.wait(timeout=15)

    def test_export_race_keeps_the_actual_publication(self):
        self.pause_before_publish()
        path = self.root / 'contended.txt'
        process = subprocess.Popen([str(BIN / 'codeana-cli'), '--home', str(self.home),
                                   '--project', str(self.project), 'index', '--export', str(path),
                                   '--format', 'json'], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            self.wait_publication_pause()
            path.write_text('other writer')
        finally:
            (self.home / 'test-fault-release').write_text('release')
        stdout, stderr = process.communicate(timeout=20)
        self.assertEqual(process.returncode, 1, stderr)
        value = json.loads(stdout)
        self.assertEqual(value['result']['publication'], 'published')
        self.assertEqual(value['result']['execution'], 'completed')
        self.assertEqual(value['delivery']['state'], 'failed')
        self.assertEqual(value['result']['code'], 'EXPORT_WRITE_FAILED')
        self.assertEqual(path.read_text(), 'other writer')
        self.assertEqual(self.cli('overview')[1]['revision'], value['result']['revision'])

    def test_stop_waits_for_the_original_process(self):
        stopped = self.invoke('daemon', 'stop', project=False)
        self.assertEqual(stopped.returncode, 0, stopped.stderr)
        self.assertIn(b'daemon: stopped', stopped.stdout)
        self.assertIsNotNone(self.daemon.poll())

    def test_idle_exit_cleans_up_the_owned_endpoint_and_records_its_reason(self):
        self.stop()
        (self.home / 'config.toml').write_text(
            'schema_version=1\nkind="user"\n[daemon]\nidle_timeout_seconds=1\n')
        self.start()
        endpoint = self.home / 'endpoint.json'
        generation = json.loads(endpoint.read_text())['generation']
        self.assertEqual(self.daemon.wait(timeout=5), 0, self.daemon_log())
        self.assertFalse(endpoint.exists())
        events = [e for e in self.diagnostics() if e['generation'] == generation]
        self.assertIn('daemon_ready', {e['event'] for e in events})
        self.assertEqual(events[-1]['event'], 'daemon_exit')
        self.assertEqual(events[-1]['data']['reason'], 'idle')


class ServiceLifecycle(unittest.TestCase):
    def test_restart_confirms_a_different_instance(self):
        with tempfile.TemporaryDirectory(prefix='codeana-cli-service-') as directory:
            home = pathlib.Path(directory) / 'home'
            command = [str(BIN / 'codeana-cli'), '--home', str(home)]
            try:
                # hello starts a normal service without analyzing a target project.
                hello = subprocess.run(command + ['hello'], capture_output=True, timeout=15)
                self.assertEqual(hello.returncode, 0, hello.stderr)
                before = json.loads((home / 'endpoint.json').read_text())
                restarted = subprocess.run(command + ['daemon', 'restart'], capture_output=True, timeout=20)
                self.assertEqual(restarted.returncode, 0, restarted.stderr)
                after = json.loads((home / 'endpoint.json').read_text())
                self.assertNotEqual(before['generation'], after['generation'])
                self.assertIn(b'daemon: restarted', restarted.stdout)
            finally:
                subprocess.run(command + ['daemon', 'stop'], capture_output=True, timeout=15)


if __name__ == '__main__':
    unittest.main(verbosity=2)
