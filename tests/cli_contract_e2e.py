#!/usr/bin/env python3
"""Agent CLI contract: real processes, explicit codecs, delivery and durable effects."""
import fcntl
import hashlib
import json
import os
import pathlib
import re
import socket
import contextlib
import sqlite3
import subprocess
import tempfile
import time
import unittest
from unittest.mock import patch
from product_support import debug_fault_test, MockProductHarness, BIN, ROOT

from support.cli_commands import COMMANDS


class LocalCli(unittest.TestCase):
    """Parser and help checks must work with neither an application home nor a daemon."""
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = self.project = pathlib.Path(folder.name)
        self.home = self.root / 'unused-home'
        self.addCleanup(lambda: self.assertFalse(self.home.exists()))

    def invoke(self, *args, project=True, cwd=None, timeout=30, stdin=None):
        command = [str(BIN / 'codeana-cli'), '--home', str(self.home)]
        if project:
            command += ['--project', str(self.project)]
        return subprocess.run(command + list(map(str, args)), capture_output=True, cwd=cwd, timeout=timeout, input=stdin)

    def test_help_surface_and_streams(self):
        helps = {}
        for command in ['', 'daemon', 'task', *COMMANDS]:
            for flag in ('-h', '--help'):
                with self.subTest(command=command, flag=flag):
                    result = self.invoke(*command.split(), flag, project=False)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    helps[(command, flag)] = result.stdout
                    help_text = b' '.join(result.stdout.split())
                    self.assertIn(b'Usage:', help_text)
                    self.assertEqual(result.stderr, b'')
                    self.assertNotIn(b'git status --short', help_text)
                    self.assertEqual(b'--json' in help_text, flag == '--help' and command in COMMANDS)
        groups = [
            (b'Find and read:', b'search resolve structure source overview annotations'),
            (b'Calls and relations:', b'calls call-sites dispatch trace references relations'),
            (b'Index and compare:', b'index compare report'),
            (b'Compose queries:', b'query'),
            (b'Diagnostics and maintenance:', b'doctor daemon task storage'),
        ]
        for flag in ('-h', '--help'):
            root = helps[('', flag)]
            menu = root.split(b'\n\n', 2)[2].split(b'\n\nOptions:\n', 1)[0]
            actual_groups = []
            top_level = []
            for section in menu.split(b'\n\n'):
                heading, *rows = section.splitlines()
                names = [row.split(maxsplit=1)[0] for row in rows]
                actual_groups.append((heading, b' '.join(names)))
                top_level.extend(names)
            self.assertEqual(actual_groups, groups)
            self.assertCountEqual(top_level, {name.split()[0].encode() for name in COMMANDS})
            self.assertNotIn(b'hello', menu)
            self.assertIn(b'--home <DIR>', root)
            self.assertIn(b'--project <DIR>', root)
            self.assertIn(b'Use codeana-cli <command> --help for details.', root)
        self.assertIn(b'code-ana skill', helps[('', '--help')])
        for command, fragments in {
            'dispatch': (b'dispatch SITE_ID', b'call-sites'),
            'relations runtime': (b'Java', b'TYPE'),
            'source': (b'--path FILE --lines START:END', b'--revision'),
            'query batch': (b'PLAN.json', b'--strict', b'partial'),
            'compare': (b'--verify REQUEST.json', b'--verify-ref REF'),
            'query pipeline': (b'calls main', b'source --from site'),
        }.items():
            for fragment in fragments:
                self.assertIn(fragment, helps[(command, '--help')])
        for option in (b'--scope', b'--world', b'--module'):
            self.assertNotIn(option, helps[('index build', '--help')])
        for flag in ('-h', '--help'):
            for command in [name for name in COMMANDS if name.startswith(('daemon ', 'task '))]:
                self.assertEqual(b'--after-seq' in helps[(command, flag)], command == 'task watch')
                self.assertEqual(b'--timeout' in helps[(command, flag)],
                                 command in ('daemon stop', 'daemon restart'))
                self.assertNotIn(b'--project', helps[(command, flag)])
            self.assertNotIn(b'--compact', helps[('compare', flag)])
            self.assertNotIn(b'--compact', helps[('call-sites', flag)])
            self.assertNotIn(b'SELECTOR', helps[('overview', flag)])
        for command in ('overview', 'query pipeline', 'source', 'calls', 'search text'):
            self.assertLess(len(helps[(command, '-h')]), len(helps[(command, '--help')]))
        unused_home = self.home
        for args, expected_help in [(('-h',), helps[('', '-h')]),
                                    (('--help',), helps[('', '--help')]),
                                    (('help',), helps[('', '--help')]),
                                    (('help', 'calls'), helps[('calls', '--help')])]:
            with self.subTest(args=args):
                result = subprocess.run([str(BIN / 'codeana-cli'), '--home', str(unused_home), *args],
                                        capture_output=True, timeout=5)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, expected_help)
                self.assertEqual(result.stderr, b'')
                self.assertFalse(unused_home.exists())
        result = subprocess.run([str(BIN / 'codeana-cli')],
                                capture_output=True, timeout=5,
                                env=dict(os.environ, HOME=str(unused_home)))
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stderr, helps[('', '-h')])
        self.assertEqual(result.stdout, b'')
        self.assertFalse(unused_home.exists())

    def test_index_scope_is_rejected_before_preparation(self):
        for option, value in [('--scope', 'ALL'), ('--module', 'app'), ('--world', 'unknown')]:
            for action,*extra in [('build',), ('build','--prepare'), ('prepare',), ('build','--background')]:
                with self.subTest(option=option, extra=extra):
                    result = self.invoke('index', action, option, value, *extra)
                    self.assertEqual((result.returncode, result.stdout), (2, b''))
                    self.assertIn(b'.code-ana/config.toml', result.stderr)
                    self.assertFalse((self.project/'.code-ana').exists())

    def test_plan_file_errors_and_query_diagnostics(self):
        for command in [('query', 'batch',), ('compare', 'HEAD~1', 'HEAD', '--verify')]:
            path = self.root / (command[0]+'.json')
            missing = self.invoke(*command, path)
            self.assertEqual(missing.returncode, 1, missing.stderr)
            self.assertIn(bytes(path), missing.stderr)
            path.write_text('{broken')
            invalid = self.invoke(*command, path)
            self.assertEqual(invalid.returncode, 2, invalid.stderr)
            self.assertIn(bytes(path), invalid.stderr)
        for args, hint in [(('resolve', 'main', '--scope', 'main'), b'MAIN'),
                           (('references', 'main', '--relation', 'read'), b'reads'),
                           (('references', 'main', '--relation', 'calls'), b'REFERENCE_RELATION_INVALID')]:
            result = self.invoke(*args)
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertIn(hint, result.stderr)

    def test_local_rejection_before_home(self):
        unused_home = self.home
        for args in [
            ('diff', '--name', 'files'), ('snapshot', 'before', '--name', 'analysis'),
            ('report', 'show',), ('report', 'show', 'missing', '--markdown'),
            ('search', 'text', '[', '--regex'), ('search', 'text',), ('search', 'text', ''),
            ('search', 'comments',), ('search', 'comments', '!!!___'),
            ('search', 'code',), ('search', 'code', '--limit', '1'),
            ('search', 'code', '--scope', 'ALL'),
            ('search', 'code', '--path', 'src/App.java', '--in', 'comments'),
            ('search', 'code', '--in', 'names,comments'),
            ('source', '--path', 'src/App.java', '--lines', '0:3'),
            ('source', '--path', '../outside', '--lines', '1:1'),
            ('source', '--path', '/outside', '--lines', '1:1'),
            ('source', '--path', 'a', '--path', 'b', '--lines', '1:1'),
            ('source', 'main', '--path', 'a', '--lines', '1:1'),
            ('source', '--path', 'a', '--lines', '1:1', '--revision', 'rev_1'),
            ('source', '--path', 'a', '--lines', '1:1', '--scope', 'ALL'),
            ('source', '--path', 'a', '--lines', '1:1', '--source-mode', 'archive'),
            ('source', '--path', 'a', '--lines', '1:1', '--background'),
            ('task', 'status', 'missing', '--after-seq', '1'),
            ('daemon', 'status', '--timeout', '1'), ('doctor', '--background'),
            ('query', 'pipeline',),
            ('overview', 'App'), ('overview', '--section', 'packages', 'App'),
            ('overview', '--package', 'p'), ('overview', '--section', 'project', '--package-prefix', 'p'),
            ('overview', '--section', 'modules', '--package-depth', '0'),
            ('overview', '--section', 'packages', '--direction', 'out'),
            ('overview', '--section', 'project', '--relation', 'calls'),
            ('relations', 'type', 'p.App', '--depth', '1'),
            ('relations', 'callable', 'main', '--depth', '1'),
            ('compare', '--compact', 'HEAD~1', 'HEAD'), ('java-inputs', 'export'),
        ]:
            with self.subTest(args=args):
                result = subprocess.run([str(BIN/'codeana-cli'), '--home', str(unused_home),
                                         '--project', str(self.project), *map(str, args)],
                                        capture_output=True, timeout=5)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertEqual(result.stdout, b'')
                self.assertFalse(unused_home.exists())

    def test_pipeline_diagnostics_include_stage_and_line(self):
        unused_home = self.home
        command = [str(BIN / 'codeana-cli'), '--home', str(unused_home),
                   '--project', str(self.project), 'query', 'pipeline']
        spec = self.root / 'invalid-pipeline.txt'
        for contents, diagnostics in [
            (b'resolve main --revision rev_1\n', (b'line 1 (resolve)', b'--revision', b'outer')),
            (b'resolve main\n\ncalls --limit=1\n', (b'line 3 (calls)', b'--limit', b'outer')),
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
            (b'resolve main --from entity\n', (b'line 1 (resolve)', b'preceding stage')),
            (b'resolve main\n\nsearch-text hi --from entity\n', (b'line 3 (search-text)', b'first stage')),
            (b'overview App\n', (b'line 1 (overview)', b'selector')),
            (b'search-comments !!!\n', (b'line 1 (search-comments)', b'COMMENT_QUERY_EMPTY')),
            (b'search-code\n', (b'line 1 (search-code)', b'pattern or a declaration filter')),
            (b'type-relations App --depth 1\n', (b'line 1 (type-relations)', b'--transitive')),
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
        self.assertFalse(unused_home.exists(), 'local rejection must leave the home absent')


def short_ref(entity):
    return '@' + hashlib.sha256(entity.encode()).hexdigest()[:8]


class CliContract(MockProductHarness):
    def invoke(self, *args, project=True, cwd=None, timeout=30, stdin=None):
        command = [str(BIN / 'codeana-cli'), '--home', str(self.home)]
        if project:
            command += ['--project', str(self.project)]
        return subprocess.run(command + list(map(str, args)), capture_output=True, cwd=cwd, timeout=timeout, input=stdin)

    def test_compact_inputs(self):
        self.cli('index', 'build')
        def run(*args, **kw):
            proc = self.invoke(*args, '--json', **kw)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            return json.loads(proc.stdout)['data']

        a = run('query', 'resolve greet --unique | source')
        b = run('query', 'pipeline', '-', stdin=b'resolve greet --unique\nsource\n')
        self.assertEqual(a, b)
        self.assertIn('hello', a['records'][0]['text'])
        plan = dict(selector='main', branches=[dict(name='sites', operation='call-sites'),
                                               dict(name='single', operation='resolve', selector='greet')])
        batch = run('query', 'batch', '-', stdin=json.dumps(plan).encode())
        sites, resolved = batch['branches']
        self.assertEqual(len(sites['data']['records']), 2)
        self.assertEqual(resolved['data']['records'][0]['id'], 'greet')
        expected = run('search', 'code', '--path', 'src/App.java')['records']
        count = run('search', 'code', '--path', 'src/App.java', '--count', '--limit', '1')['records']
        self.assertEqual(count[0]['count'], len(expected))
        ids = run('search', 'code', '--path', 'src/App.java', '--ids')['records']
        self.assertEqual(ids, [dict(id=r['id']) for r in expected])
        self.assertEqual(self.invoke('search', 'code', '--ids', '--count').returncode, 2)
        self.assertEqual(self.invoke('source', 'greet', '--count').returncode, 2)
        self.assertIn('diagnostics', run('resolve', 'greet', '--debug')['records'][0])
        self.assertNotIn('diagnostics', run('resolve', 'greet', '--detail')['records'][0])
        for op, name in [('resolve', 'greet'), ('call-sites', 'main'), ('structure', 'main')]:
            with self.subTest(op=op):
                records = run(op, name)['records']
                self.assertEqual([r['id'] for r in records], [r['id'] for r in run(op, name, '--ids')['records']])
                self.assertEqual(run(op, name, '--count')['records'][0]['count'], len(records))
                self.assertIn('count:', self.invoke(op, name, '--count').stdout.decode())
                for record in records:
                    self.assertIn(short_ref(record['id']), self.invoke(op, name, '--ids').stdout.decode())
        pattern = ('search', 'code', '--path', 'src/App.java', '--ids')
        raw = self.invoke(*pattern, '--limit', '1').stdout.decode()
        self.assertIn(short_ref(expected[0]['id']), raw)
        cursor = re.search(r'^cursor: (\S+)', raw, re.M)[1]
        page = self.invoke('search', 'code', '--cursor', cursor)
        self.assertEqual(page.returncode, 0, page.stderr)
        more = page.stdout.decode()
        self.assertIn(short_ref(expected[1]['id']), more)
        self.assertNotIn('src/App.java', more)
        self.assertIn('count:', self.invoke('search', 'code', 'greet', '--count').stdout.decode())
        self.assertEqual(self.invoke('query', 'batch', '-', stdin=b'x' * 131073).returncode, 1)
        self.assertEqual(self.invoke('query', 'pipeline', '-', stdin=b'x' * 1048577).returncode, 2)
        self.assertEqual(self.invoke('query', 'resolve main || source').returncode, 2)

    def test_search_code_filters_without_a_pattern(self):
        self.cli('index', 'build')
        path = 'src/App.java'
        all_rows, _ = self.cli('search', 'code', '--path', path)
        self.assertGreater(len(all_rows), 1)
        self.assertTrue(all(row['source'] == path for row in all_rows))
        expected = next(row for row in all_rows if row['name'] == 'greet')
        selected, _ = self.cli('search', 'code', '--path', path, '--signature', expected['signature'])
        self.assertEqual([row['id'] for row in selected], [expected['id']])
        self.assertEqual(self.cli('search', 'code', '--path', 'missing.java')[0], [])

        args = ('search', 'code', '--json', '--limit', '1')
        page = json.loads(self.invoke(*args, '--path', path).stdout)
        paged_ids = [row['id'] for row in page['data']['records']]
        while cursor := page['delivery']['cursor']:
            page = json.loads(self.invoke(*args, '--cursor', cursor).stdout)
            paged_ids.extend(row['id'] for row in page['data']['records'])
        self.assertEqual(paged_ids, [row['id'] for row in all_rows])

        plan = self.root / 'filter.plan'
        plan.write_text('search-code\n')
        _, baseline = self.cli('search', 'code', '--path', path)
        help_text = self.invoke('search', 'code', '--help').stdout
        for value in ('crate', 'restricted', 'module', 'namespace', 'local'):
            self.assertIn(value.encode(), help_text)
            for args in [('search', 'code',), ('query', 'pipeline', plan)]:
                empty, result = self.cli(*args, '--visibility', value, '--path', path)
                self.assertEqual(empty, [])
                self.assertEqual(result['evidence']['semantic'], baseline['evidence']['semantic'])
                self.assertEqual(result['evidence']['enumeration'], baseline['evidence']['enumeration'])
        pipeline, _ = self.cli('query', 'pipeline', plan, '--path', path)
        self.assertCountEqual([row['id'] for row in pipeline], paged_ids)

    def test_empty_relationships_and_strict_rejections_keep_their_evidence(self):
        clean = self.cli('index', 'build')[1]['revision']
        complete = self.invoke('calls', 'greet', '--strict')
        self.assertEqual(complete.returncode, 0, complete.stderr)
        self.assertIn(b'No relations in the current index.', complete.stdout)
        page = self.invoke('call-sites', 'main', '--strict', '--limit', '1')
        self.assertEqual(page.returncode, 0, page.stderr)
        self.assertIn(b'cursor: ', page.stdout)

        self.state('partial')
        _, rejected = self.cli('index', 'build', '--strict', code=3)
        self.assertEqual(rejected['code'], 'QUALITY_GATE_REJECTED')
        self.assertEqual(rejected['publication'], 'retained')
        self.assertEqual(rejected['execution'], 'completed')
        self.assertEqual(self.cli('overview')[1]['revision'], clean)
        partial = self.cli('index', 'build')[1]['revision']
        self.assertNotEqual(partial, clean)
        _, rejected = self.cli('index', 'build', '--strict', code=3)
        self.assertEqual(rejected['code'], 'QUALITY_GATE_REJECTED')
        self.assertEqual(self.cli('overview')[1]['revision'], partial)

        scoped = ('calls', 'greet', '--revision', partial)
        incomplete = self.invoke(*scoped)
        self.assertEqual(incomplete.returncode, 0, incomplete.stderr)
        self.assertIn(b'No relations returned (evidence incomplete).', incomplete.stdout)
        strict = self.invoke(*scoped, '--strict')
        self.assertEqual(strict.returncode, 3, strict.stderr)
        self.assertEqual(strict.stdout.count(b'gate: rejected\n'), 1)
        self.assertIn(b'semantic: partial', strict.stdout)
        self.assertNotIn(b'error:', strict.stdout)
        missing = self.invoke('calls', 'noSuchSymbol', '--strict')
        self.assertEqual(missing.returncode, 1, missing.stderr)
        self.assertIn(b'SYMBOL_NOT_FOUND', missing.stdout)

    def test_text_source_grouping_closure_and_explicit_json(self):
        indexed = self.invoke('index', 'build')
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
        rows = self.cli('search', 'code', 'greet')[0]
        source = self.invoke('source', rows[0]['id'])
        self.assertEqual(source.returncode, 0, source.stderr)
        text = source.stdout.decode()
        self.assertIn('```java\n', text)
        self.assertNotIn(' | ', text)
        self.assertTrue(text.endswith('end\n'))
        rendered = self.invoke('search', 'code', 'greet').stdout.decode()
        self.assertTrue(rendered.startswith(f'revision: {revision}\n'))
        self.assertEqual(rendered.count('revision: '), 1)
        self.assertNotIn('stale:', rendered)
        self.assertEqual(rendered.count('src/App.java'), 1)
        self.assertNotIn('display_name', rendered)
        self.assertNotIn('package: \"\"', rendered)
        resolved = self.invoke('resolve', 'greet', '--unique').stdout.decode()
        id_lines = re.findall(r'@[a-f0-9]{8,64}\b', resolved)
        self.assertEqual(id_lines, [short_ref(rows[0]['id'])])
        self.assertEqual(self.invoke('source', id_lines[0]).stdout, source.stdout)
        sites = self.invoke('call-sites', 'main').stdout.decode()
        self.assertIn('target: ' + short_ref('greet'), sites)
        self.assertNotIn('stable_hash:', sites)
        self.assertEqual(len(re.findall(r'^  call_site ', sites, re.M)), 2)
        structured = json.loads(self.invoke('source', rows[0]['id'], '--json').stdout)
        self.assertEqual(len(structured['data']['records']), 1)
        self.assertEqual(structured['delivery']['state'], 'complete')
        self.assertIn('hello', structured['data']['records'][0]['text'])

    def test_checked_source_modes_match_across_query_entries(self):
        revision = self.cli('index', 'build')[1]['revision']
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
        live = self.invoke('search', 'text', 'new_worktree_marker', *guarded)
        self.assertEqual(live.returncode, 0, live.stderr)
        self.assertIn(b'source: worktree capture', live.stdout)
        self.assertIn(b'// new_worktree_marker', live.stdout)
        stale = self.invoke('search', 'text', 'new_worktree_marker', '--revision', 'rev_wrong')
        self.assertIn(b'REVISION_CHANGED', stale.stdout)
        self.assertNotIn(b'// new_worktree_marker', stale.stdout)

        selection = self.root / 'source.plan'
        selection.write_text('source src/App.java --source-mode archive\n')
        pipeline = self.invoke('query', 'pipeline', selection, *guarded, '--json')
        single = self.invoke('source', 'src/App.java', *guarded, '--source-mode', 'archive', '--json')
        self.assertEqual(json.loads(pipeline.stdout)['data']['records'], json.loads(single.stdout)['data']['records'])
        batch = self.root / 'batch.plan'
        batch.write_text(json.dumps(dict(revision=revision, branches=[
            dict(name=mode, operation='source', selector='src/App.java', source_mode=mode)
            for mode in ('archive', 'worktree')])))
        result = self.invoke('query', 'batch', batch, '--json')
        self.assertEqual(result.returncode, 0, result.stderr)
        archive, worktree = json.loads(result.stdout)['data']['branches']
        self.assertEqual(archive['data']['records'], json.loads(single.stdout)['data']['records'])
        self.assertEqual(archive['evidence']['basis']['source_mode'], 'archive')
        self.assertEqual(worktree['error']['code'], 'SOURCE_HASH_MISMATCH')

    def test_worktree_search_and_source_ranges_need_no_graph_or_config(self):
        config = self.project / '.code-ana/config.toml'
        config.unlink()
        subprocess.run(['git', 'init', '--quiet'], cwd=self.project, check=True, capture_output=True)
        (self.project / '.gitignore').write_text('ignored.txt\n')
        (self.project / 'ignored.txt').write_bytes(b'fallback ignored\r\n')
        new_file = self.project / 'new.txt'
        new_file.write_bytes('first\r\nfallback 😀\r\nlast'.encode())

        search, _ = self.cli('search', 'text', 'fallback')
        self.assertEqual([(row['path'], row['line']) for row in search], [('new.txt', 2)])
        selection = ('source', '--path', 'new.txt', '--lines', '2:99')
        result = json.loads(self.invoke(*selection, '--json').stdout)
        records = result['data']['records']
        self.assertEqual(''.join(row['text'] for row in records), 'fallback 😀\r\nlast')
        self.assertEqual(records[0]['range']['begin_line'], 2)
        self.assertEqual(records[-1]['range']['end_column'], 5)
        self.assertEqual(result['context']['revision'], '')
        self.assertEqual(result['evidence']['basis']['source_mode'], 'worktree')
        self.assertTrue(result['evidence']['basis']['capture'].startswith('worktree_file_'))
        self.assertIn(b'source: worktree capture', self.invoke(*selection).stdout)
        self.assertEqual(self.cli_record('source', '--path', 'ignored.txt', '--lines', '1:1')['text'],
                         'fallback ignored\r\n')
        self.assertEqual(self.cli('source', 'new.txt', code=1)[1]['code'], 'NO_INDEX')
        self.assertEqual(self.cli('source', '--path', 'new.txt', '--lines', '4:4', code=1)[1]['code'],
                         'SOURCE_RANGE_LINE')

        outside = self.root / 'outside.txt'
        outside.write_text('outside worktree\n')
        (self.project / 'link.txt').symlink_to(outside)
        (self.project / 'local-link.txt').symlink_to(new_file)
        for path in ('link.txt', 'local-link.txt', 'src'):
            rows, _ = self.cli('source', '--path', path, '--lines', '1:1', code=1)
            self.assertEqual(rows, [])
        (self.project / 'binary.txt').write_bytes(b'\xff')
        _, encoded = self.cli('source', '--path', 'binary.txt', '--lines', '1:1', code=1)
        self.assertEqual(encoded['code'], 'SOURCE_UNAVAILABLE')

        # A broken control is an error for scans. Explicit range reads still work.
        config.write_text('[broken')
        self.cli('search', 'text', 'fallback', code=1)
        self.assertEqual(self.cli_record(*selection)['text'], 'fallback 😀\r\nlast')

    def test_worktree_source_ranges_freeze_bytes_and_obey_budgets(self):
        path = self.project / 'large.txt'
        raw = '前😀\r\n' + 'a' * 5000
        path.write_bytes(raw.encode())
        options = ('--json', '--max-bytes', '2048')
        page = self.invoke('source', '--path', path.name, '--lines', '1:2', *options)
        self.assertEqual(page.returncode, 0, page.stdout + page.stderr)
        data = json.loads(page.stdout)
        self.assertTrue(data['delivery']['cursor'])
        self.assertLessEqual(len(page.stdout), 2048)
        capture = data['evidence']['basis']['capture']
        records = list(data['data']['records'])
        path.write_text('edited since first page\n')
        while cursor := data['delivery']['cursor']:
            page = self.invoke('source', '--cursor', cursor)
            self.assertEqual(page.returncode, 0, page.stderr)
            self.assertLessEqual(len(page.stdout), 2048)
            data = json.loads(page.stdout)
            self.assertEqual(data['evidence']['basis']['capture'], capture)
            records.extend(data['data']['records'])
        self.assertEqual(''.join(row['text'] for row in records), raw)

        path.write_text('a' * 120_000)
        limited_page = json.loads(self.invoke('source', '--path', path.name, '--lines', '1:1',
                                             '--json').stdout)
        self.assertEqual(limited_page['error']['code'], 'COMPUTATION_LIMIT')
        self.assertEqual(limited_page['evidence']['basis']['source_mode'], 'worktree')
        self.assertFalse(limited_page['evidence']['enumeration'])

        self.stop()
        (self.home / 'config.toml').write_text('schema_version=1\nkind="user"\n[resources.query]\nmax_work=1\n')
        self.start()
        rows, limited = self.cli('source', '--path', path.name, '--lines', '1:1')
        self.assertEqual(rows, [])
        self.assertEqual(limited['code'], 'COMPUTATION_LIMIT')
        self.assertFalse(limited['evidence']['enumeration'])

    def test_compact_call_sites_keep_occurrence_ids_locations_and_frozen_pages(self):
        self.cli('index', 'build')
        args = ('call-sites', 'main', '--direction', 'out')
        legacy = self.invoke(*args, '--json')
        records = json.loads(legacy.stdout)['data']['records']
        self.assertGreater(len(records), 1)
        full = self.invoke(*args)
        self.assertEqual(full.returncode, 0, full.stderr)
        self.assertEqual(full.stdout.count(b'caller:'), 1)
        self.assertEqual(self.invoke(*args, '--compact').returncode, 2)
        self.assertGreater(len(self.invoke(*args, '--detail').stdout), len(full.stdout))
        for record in records:
            self.assertIn(short_ref(record['id']).encode(), full.stdout)
            at = record['range']
            position = f"@{at[0]}:{at[1]}–{at[2]}:{at[3]}"
            self.assertIn(position.encode(), full.stdout)
            for target in record.get('call_targets', []):
                self.assertIn(short_ref(target['target']).encode(), full.stdout)

        first = self.invoke(*args, '--limit', '1')
        cursor = re.search(rb'^cursor: (\S+)', first.stdout, re.M).group(1).decode()
        mismatch = self.invoke('call-sites', '--cursor', cursor, '--json')
        self.assertNotEqual(mismatch.returncode, 0)
        self.assertIn(b'CURSOR_OPTIONS_MISMATCH', mismatch.stderr)
        export = self.root / 'call-sites.txt'
        rest = self.invoke('call-sites', '--cursor', cursor, '--export', export)
        self.assertEqual(rest.returncode, 0, rest.stderr)
        self.assertIn(b'exported:', rest.stdout)
        next_page = export.read_text()
        self.assertTrue(next_page.endswith('end\n'))
        self.assertNotIn(short_ref(records[0]['id']), next_page)
        self.assertTrue(all(short_ref(record['id']) in next_page for record in records[1:]))

        for flags in (('--detail',), ('--background',), ('--json',)):
            invalid = self.invoke(*args, '--compact', *flags)
            self.assertEqual(invalid.returncode, 2)
            self.assertFalse(invalid.stdout)
        # Reuse the public identity rather than selecting an ambiguous short name.

    def test_direct_query_bypasses_the_catalog_writer_and_background_is_replayable(self):
        revision = self.cli('index', 'build')[1]['revision']
        rejected = self.cli('index', 'resume', code=1, raw=True)
        self.assertIn('index resume requires real analysis units', rejected)
        (self.project / 'bounded.txt').write_text('one bounded hit\n')
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db, db:
            counts = lambda: tuple(db.execute(f'SELECT count(*) FROM {table}').fetchone()[0]
                                   for table in ('tasks', 'events'))
            before = counts()
            db.execute('BEGIN IMMEDIATE')
            records = []
            for args in (('resolve', 'greet'), ('search', 'code', 'greet'),
                         ('search', 'text', 'bounded hit', '--path', 'bounded.txt')):
                result = self.invoke(*args, '--json', timeout=3)
                self.assertEqual(result.returncode, 0, result.stderr)
                response = json.loads(result.stdout)
                self.assertTrue(response['data']['records'])
                self.assertEqual(response['delivery']['cursor'], '')
                records.append(response['data']['records'])
            self.assertEqual(counts(), before)
            self.assertEqual(db.execute("SELECT count(*) FROM objects WHERE kind='page'").fetchone()[0], 0)
            db.rollback()
        task = self.cli_record('resolve', 'greet', '--revision', revision, '--background')['task']
        self.wait_task(task, 'terminal')
        self.stop()
        self.start()
        replay = json.loads(self.invoke('task', 'watch', task, '--json', project=False).stdout)
        self.assertEqual(replay['context']['revision'], revision)
        self.assertEqual([event['record'] for event in replay['data']['events'] if 'record' in event], records[0])

    @debug_fault_test
    def test_direct_query_and_worker_finish_with_diagnostic_writer_paused(self):
        self.cli('index', 'build')
        self.stop()
        self.start('pause:diagnostic_writer')
        try:
            reached = self.home / 'test-fault-reached'
            until = time.monotonic() + 3
            while not reached.exists():
                self.assertLess(time.monotonic(), until)
                time.sleep(.02)
            self.assertEqual(self.invoke('resolve', 'greet', timeout=3).returncode, 0)
            self.assertEqual(self.cli('index', 'build', '--full', timeout=10)[1]['publication'], 'published')
            self.state('hang')
            task = self.cli_record('index', 'build', '--full', '--background')['task']
            self.wait_task(task)
            self.cli('task', 'cancel', task)
            self.assertEqual(self.wait_task(task, 'terminal')['terminal']['code'], 'CANCELLED')
        finally:
            (self.home / 'test-fault-release').write_text('release')

    def test_query_trace_links_direct_execution_and_worker_reports_without_selector(self):
        self.stop()
        with patch.dict(os.environ, CODEANA_PERFORMANCE_TIMINGS_DIR=str(self.root / 'timings')):
            self.start()
            revision = self.cli('index', 'build')[1]['revision']
            reply = self.invoke('resolve', 'greet', '--revision', revision, '--json')
            repeated = self.invoke('resolve', 'greet', '--revision', revision, '--json')
        self.assertEqual(reply.returncode, 0, reply.stderr)
        self.assertEqual(repeated.returncode, 0, repeated.stderr)
        result = json.loads(reply.stdout)
        self.assertIsNone(result['error'])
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
        self.assertEqual(result['data']['records'], json.loads(repeated.stdout)['data']['records'])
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

    @debug_fault_test
    def test_worker_can_publish_after_the_diagnostic_receiver_disconnects(self):
        self.stop()
        self.start('error:worker_diagnostic_receiver')
        result = self.cli('index', 'build', timeout=10)[1]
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
        first = json.loads(self.invoke('search', 'text', 'hit', '--path', 'page.txt', '--limit', '1', '--json').stdout)
        cursor = first['delivery']['cursor']
        self.assertTrue(cursor)
        self.assertTrue(first['evidence']['enumeration'])
        source.write_text('new workspace\n')
        remaining = self.invoke('search', 'text', '--cursor', cursor, '--limit', '100', project=False, cwd=self.root)
        self.assertEqual(remaining.returncode, 0, remaining.stderr)
        page = json.loads(remaining.stdout)
        self.assertEqual([r['text'] for r in page['data']['records']], ['hit two', 'hit three'])
        switched = self.invoke('search', 'text', 'new', '--cursor', cursor)
        self.assertEqual(switched.returncode, 2)
        # Incompatible old projection is refused, never silently re-executed.
        page_id = cursor.rsplit(':', 1)[0]
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db, db:
            body = json.loads(db.execute("SELECT body FROM objects WHERE kind='page' AND id=?", (page_id,)).fetchone()[0])
            body.pop('projection_version')
            db.execute("UPDATE objects SET body=? WHERE kind='page' AND id=?", (json.dumps(body), page_id))
        old = self.invoke('search', 'text', '--cursor', cursor)
        self.assertNotEqual(old.returncode, 0)
        self.assertIn(b'INVALID_CURSOR', old.stderr)

    def test_export_is_no_clobber_and_does_not_repeat_a_write_task(self):
        target = self.root / 'result.txt'
        first = self.invoke('index', 'build', '--export', target, '--request-id', 'export-once')
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertIn(b'exported:', first.stdout)
        self.assertTrue(target.read_bytes().endswith(b'end\n'))
        before = target.read_bytes()
        second = self.invoke('index', 'build', '--export', target, '--request-id', 'different-write')
        self.assertNotEqual(second.returncode, 0)
        self.assertEqual(target.read_bytes(), before)
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db, db:
            self.assertEqual(db.execute('SELECT count(*) FROM tasks').fetchone()[0], 1)
        markdown = self.root / 'report.md'
        report = self.cli('index', 'build')[1]['report']
        result = self.invoke('report', 'show', report, '--markdown', '--export', markdown)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(markdown.read_text().startswith('#'))
        comparison = self.cli_record('report', 'compare', report, report)
        self.assertEqual((comparison['base'], comparison['target']), (report, report))
        self.assertTrue(comparison['comparable'])
        self.assertTrue(all(delta == 0 for delta in comparison['delta'].values()))

    def test_asset_and_readiness_commands_keep_preview_reference_and_execution_distinct(self):
        revision = self.cli('index', 'build')[1]['revision']
        status = json.loads(self.invoke('daemon', 'status', '--json', project=False).stdout)
        self.assertEqual(set(status), {'version', 'operation', 'context', 'status', 'data',
                                       'delivery', 'evidence', 'error'})
        self.assertEqual((status['version'], status['operation']), (14, 'daemon-status'))
        self.assertEqual(status['status']['exit_code'], 0)
        self.assertIsNone(status['error'])
        self.assertIn('records', status['data'])
        readiness = self.invoke('doctor')
        self.assertEqual(readiness.returncode, 0, readiness.stderr)
        self.assertIn(b'mock_fixture_only', readiness.stdout)
        self.assertNotIn(b'effective:', readiness.stdout)
        self.assertTrue(readiness.stdout.endswith(b'end\n'))
        runtime = self.cli_record('doctor')['runtime']
        self.assertEqual(runtime['state'], 'running')
        self.assertEqual(runtime['pid'], self.daemon.pid)
        self.assertEqual(pathlib.Path(runtime['executable']), (BIN/'codeana-daemon').resolve())
        endpoint = self.home/'endpoint.json'
        original = endpoint.read_bytes()
        try:
            endpoint.write_text(json.dumps(dict(json.loads(original), token='wrong-token')))
            unavailable = self.cli_record('doctor')['runtime']
            self.assertEqual(unavailable['state'], 'authentication_failed')
            self.assertIn('AUTH_REQUIRED', unavailable['error'])
            self.assertIsNone(unavailable['generation'])
        finally:
            endpoint.write_bytes(original)
        with contextlib.closing(sqlite3.connect(self.home/'catalog.db')) as db, db:
            self.assertEqual(db.execute('SELECT count(*) FROM tasks').fetchone()[0], 1)
        packages, _ = self.cli('overview', '--section', 'packages', '--package-depth', '1')
        self.assertEqual({row['package'] for row in packages}, {''})
        text = self.invoke('overview', '--section', 'packages')
        self.assertEqual(text.returncode, 0, text.stderr)
        self.assertIn(f'package "" declarations {packages[0]["count"]}\n'.encode(), text.stdout)
        self.assertEqual(self.cli('overview', '--section', 'modules', '--package', 'missing')[0], [])
        self.assertTrue(self.cli('search', 'text', ' ')[0])
        offline = self.root/'offline-doctor-home'
        result = subprocess.run([str(BIN/'codeana-cli'), '--home', str(offline),
                                 '--project', str(self.project), 'doctor'],
                                capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(b'daemon: stopped', result.stdout)
        self.assertFalse(offline.exists())
        preview = self.cli_record('storage', 'gc')
        self.assertFalse(preview['execute'])
        self.assertIn(revision, preview['protected'])
        executed = self.cli_record('storage', 'gc', '--apply')
        self.assertTrue(executed['execute'])
        self.assertEqual(self.cli('overview')[1]['revision'], revision)
        self.assertFalse(self.cli_record('storage', 'recover')['execute'])
        self.assertTrue(self.cli_record('storage', 'recover', '--apply')['execute'])
        self.assertEqual(self.cli('overview')[1]['revision'], revision)

    def test_watch_has_events_once_and_observation_boundary(self):
        task = self.cli_record('index', 'build', '--background')['task']
        watched = self.invoke('task', 'watch', task, '--json', '--max-bytes', '2048', project=False)
        self.assertEqual(watched.returncode, 0, watched.stderr)
        value = json.loads(watched.stdout)
        self.assertNotIn('records', value)
        self.assertLessEqual(len(watched.stdout), 2048)
        self.assertEqual(value['status']['publication'], 'published')
        seqs = [event['seq'] for event in value['data']['events']]
        self.assertEqual(seqs, sorted(set(seqs)))
        resumed = self.invoke('task', 'watch', task, '--after-seq', '1', project=False)
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertIn(b'delivery: partial\n', resumed.stdout)
        self.assertTrue(resumed.stdout.endswith(b'end\n'))
        cancelled = self.invoke('task', 'cancel', task, project=False)
        self.assertIn(b'disposition: not_active', cancelled.stdout)
        self.assertIn(b'publication: published', cancelled.stdout)

    def test_source_chunks_preserve_bytes_at_the_minimum_json_budget(self):
        body = ('````\r\nend\n\\"\t中😀' * 25).encode()
        (self.project / 'raw.txt').write_bytes(body)
        revision = self.cli('index', 'build', '--full')[1]['revision']
        first = self.invoke('source', 'raw.txt', '--source-mode', 'archive', '--revision', revision, '--json', '--max-bytes', '2048')
        self.assertEqual(first.returncode, 0, first.stderr)
        text = ''
        current = first
        while True:
            self.assertLessEqual(len(current.stdout), 2048)
            value = json.loads(current.stdout)
            text += ''.join(record['text'] for record in value['data']['records'])
            cursor = value['delivery']['cursor']
            if not cursor:
                break
            current = self.invoke('source', '--cursor', cursor)
            self.assertEqual(current.returncode, 0, current.stderr)
        self.assertEqual(text.encode(), body)

    def test_text_pipeline_can_trace_with_an_explicit_shared_target(self):
        revision = self.cli('index', 'build')[1]['revision']
        path = self.root / 'trace.txt'
        path.write_text('resolve main\ntrace --from entity --target greet\n')
        rows, _ = self.cli('query', 'pipeline', path)
        self.assertEqual(rows[0]['nodes'], ['main', 'greet'])
        path.write_text('trace greet --target main\nsource --from callee\n')
        rows, terminal = self.cli('query', 'pipeline', path, '--revision', revision)
        self.assertEqual(rows, [])
        stages = terminal['evidence']['stages']
        skipped = stages[-1]
        self.assertEqual((skipped['stage'], skipped['operation']), (2, 'source'))
        self.assertTrue(skipped['skipped'])
        self.assertEqual(skipped['reasons'], ['no_input'])
        self.assertNotIn('basis', terminal['evidence'])
        path.write_text('trace main --target greet\nsource --from callee\n')
        source, _ = self.cli('query', 'pipeline', path, '--revision', revision)
        self.assertIn('greet', source[0]['text'])
        path.write_text('resolve main --unique\nsource --from entity\n')
        source, _ = self.cli('query', 'pipeline', path, '--revision', revision)
        self.assertIn('greet', source[0]['text'])
        path.write_text('resolve main --unique\ncall-sites --from entity\n')
        args = ('query', 'pipeline', path, '--revision', revision, '--json')
        complete = self.invoke(*args)
        self.assertEqual(complete.returncode, 0, complete.stderr)
        expected = json.loads(complete.stdout)
        first = self.invoke(*args, '--limit', '1')
        self.assertEqual(first.returncode, 0, first.stderr)
        page = json.loads(first.stdout)
        self.assertEqual(page['delivery']['state'], 'page')
        self.assertEqual(page['delivery']['total'], len(expected['data']['records']))
        self.assertTrue(page['evidence']['enumeration'])
        path.unlink()
        self.state('edited')
        self.assertNotEqual(self.cli('index', 'build')[1]['revision'], revision)
        records = list(page['data']['records'])
        while cursor := page['delivery']['cursor']:
            resumed = self.invoke('query', 'pipeline', '--cursor', cursor, project=False, cwd=self.root)
            self.assertEqual(resumed.returncode, 0, resumed.stderr)
            page = json.loads(resumed.stdout)
            self.assertEqual(page['context']['revision'], revision)
            self.assertEqual(page['evidence'], expected['evidence'])
            records += page['data']['records']
        self.assertEqual(records, expected['data']['records'])

    def test_removed_history_commands_are_rejected_locally(self):
        self.stop()
        for command in ('snapshot', 'snapshot-list', 'snapshot-remove', 'diff'):
            response = self.invoke(command)
            self.assertEqual(response.returncode, 2, response.stdout)
        self.assertIsNone(self.daemon)

    def test_event_gaps_are_not_mistaken_for_a_complete_task_body(self):
        task = self.cli_record('index', 'build', '--background')['task']
        self.invoke('task', 'watch', task, project=False)
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db, db:
            records = [(seq, body) for seq, body in db.execute('SELECT seq,body FROM events WHERE task=?', (task,)).fetchall() if 'Record' in json.loads(body)]
            self.assertTrue(records)
            db.execute('DELETE FROM events WHERE task=? AND seq=?', (task, records[0][0]))
        broken = self.invoke('task', 'watch', task, project=False)
        self.assertEqual(broken.returncode, 1)
        self.assertFalse(broken.stdout.endswith(b'end\n'))
        self.assertIn(b'EVENT_ORDER_INVALID', broken.stderr)
        self.assertEqual(self.task(task)['terminal']['publication'], 'published')

    def test_limited_computation_does_not_publish_an_invented_total(self):
        self.cli('index', 'build')
        config = self.project / '.code-ana/config.toml'
        config.write_text(config.read_text() + '\n[resources.query]\nmax_work=1\n')
        spec = self.root / 'text-query.txt'
        spec.write_text('search-text hello\n')
        for args in [('search', 'text', 'hello'), ('query', 'pipeline', spec)]:
            with self.subTest(operation=args[0]):
                result = self.invoke(*args, '--json')
                self.assertEqual(result.returncode, 0, result.stderr)
                value = json.loads(result.stdout)
                self.assertFalse(value['evidence']['enumeration'])
                self.assertIsNone(value['delivery']['total'])

    def pause_before_publish(self):
        self.cli('index', 'build')
        self.stop()
        self.state('edited')
        self.start('pause:before_publish')

    def wait_publication_pause(self):
        deadline = time.monotonic() + 10
        while not (self.home / 'test-fault-reached').exists():
            self.assertLess(time.monotonic(), deadline, self.daemon_log())
            time.sleep(.02)

    @debug_fault_test
    def test_stop_timeout_does_not_claim_exit(self):
        self.pause_before_publish()
        self.cli_record('index', 'build', '--background')
        try:
            self.wait_publication_pause()
            stopped = self.invoke('daemon', 'stop', '--timeout', '0', project=False)
            self.assertEqual(stopped.returncode, 124, stopped.stdout + stopped.stderr)
            self.assertNotIn(b'daemon: stopped', stopped.stdout)
            self.assertIn(b'TIMEOUT', stopped.stdout)
            self.assertIsNone(self.daemon.poll())
            starting = self.invoke('daemon', 'start', project=False)
            self.assertEqual(starting.returncode, 1, starting.stdout + starting.stderr)
            self.assertIn(b'DAEMON_DRAINING', starting.stderr)
        finally:
            (self.home / 'test-fault-release').write_text('release')
            self.daemon.wait(timeout=15)

    @debug_fault_test
    def test_export_race_keeps_the_actual_publication(self):
        self.pause_before_publish()
        path = self.root / 'contended.txt'
        process = subprocess.Popen([str(BIN / 'codeana-cli'), '--home', str(self.home),
                                   '--project', str(self.project), 'index', 'build', '--export', str(path),
                                   '--json'], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            self.wait_publication_pause()
            path.write_text('other writer')
        finally:
            (self.home / 'test-fault-release').write_text('release')
        stdout, stderr = process.communicate(timeout=20)
        self.assertEqual(process.returncode, 1, stderr)
        value = json.loads(stdout)
        self.assertEqual(value['status']['publication'], 'published')
        self.assertEqual(value['status']['execution'], 'completed')
        self.assertEqual(value['delivery']['state'], 'failed')
        self.assertEqual(value['error']['code'], 'EXPORT_WRITE_FAILED')
        self.assertEqual(path.read_text(), 'other writer')
        self.assertEqual(self.cli('overview')[1]['revision'], value['context']['revision'])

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
    def setUp(self):
        workspace = tempfile.TemporaryDirectory(prefix='codeana-cli-service-')
        self.addCleanup(workspace.cleanup)
        self.home = pathlib.Path(workspace.name) / 'home'
        self.command = [str(BIN/'codeana-cli'), '--home', str(self.home)]

    def invoke(self, *args, code=0):
        result = subprocess.run([*self.command, *args], capture_output=True, timeout=20)
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
        return result

    def test_probe_distinguishes_stopped_starting_and_unreachable_without_writes(self):
        self.assertIn(b'state: stopped', self.invoke('daemon', 'status').stdout)
        self.assertIn(b'daemon: stopped', self.invoke('daemon', 'stop').stdout)
        self.assertIn(b'DAEMON_UNAVAILABLE', self.invoke('daemon', 'drain', code=1).stderr)
        self.assertIn(b'DAEMON_UNAVAILABLE', self.invoke('task', 'status', 'missing', code=1).stderr)
        self.assertFalse(self.home.exists())
        self.home.mkdir(mode=0o755)
        with (self.home/'daemon.lock').open('w') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.assertIn(b'state: starting', self.invoke('daemon', 'status').stdout)
            self.assertIn(b'DAEMON_STARTING', self.invoke('daemon', 'stop', code=1).stderr)
        self.assertEqual(self.home.stat().st_mode & 0o777, 0o755)
        self.assertEqual([path.name for path in self.home.iterdir()], ['daemon.lock'])
        endpoint = self.home/'endpoint.json'
        endpoint.write_text('malformed')
        self.assertIn(b'INVALID_LOCAL_ENDPOINT', self.invoke('daemon', 'status', code=1).stderr)
        with socket.socket() as listener:
            listener.bind(('127.0.0.1', 0))
            value = dict(address=f'http://127.0.0.1:{listener.getsockname()[1]}',
                         token='test-private-token', generation='g', mock=False)
            endpoint.write_text(json.dumps(value))
            unreachable = self.invoke('daemon', 'status', code=1)
            self.assertIn(b'DAEMON_UNAVAILABLE', unreachable.stderr)
            self.assertNotIn(b'test-private-token', unreachable.stderr)
            value.update(pid=os.getpid(), process_started='incorrect')
            endpoint.write_text(json.dumps(value))
            self.assertIn(b'STALE_ENDPOINT', self.invoke('daemon', 'status', code=1).stderr)
            self.assertFalse((self.home/'catalog.db').exists())

    def test_drain_then_stop_confirms_exit_during_cleanup(self):
        for command in ['stop', 'restart']:
            with self.subTest(command=command):
                self.invoke('daemon', 'start')
                endpoint = self.home/'endpoint.json'
                original = json.loads(endpoint.read_text())
                self.invoke('daemon', 'drain')
                self.invoke('daemon', command)
                if command == 'restart':
                    self.assertNotEqual(original['generation'], json.loads(endpoint.read_text())['generation'])
                    self.invoke('daemon', 'stop')
                self.assertFalse(endpoint.exists())

    def test_restart_confirms_a_different_instance(self):
        endpoint = self.home/'endpoint.json'
        try:
            started = self.invoke('daemon', 'restart')
            self.assertIn(b'daemon: started', started.stdout)
            before = json.loads(endpoint.read_text())
            smoke = subprocess.run([*self.command, 'hello'], capture_output=True, timeout=10,
                                   env=dict(os.environ, CODEANA_PORT=before['address'].rsplit(':', 1)[1]))
            self.assertEqual(smoke.returncode, 0, smoke.stderr)
            self.assertEqual(smoke.stdout, b'hello: "Hello, world!"\nend\n')
            self.assertIn(b'state: running', self.invoke('daemon', 'start').stdout)
            self.assertEqual(json.loads(endpoint.read_text())['generation'], before['generation'])
            version = self.invoke('--version').stdout
            self.assertRegex(version, rb'commit ([0-9a-f]{40,64}|unknown) / \w+ / daemon protocol \d+')
            details = self.invoke('daemon', 'status', '--detail', '--json')
            record = json.loads(details.stdout)['data']['records'][0]
            self.assertEqual(record['generation'], before['generation'])
            self.assertEqual(record['pid'], before['pid'])
            self.assertEqual(pathlib.Path(record['executable']), (BIN/'codeana-daemon').resolve())
            self.assertIn(record['build_commit'].encode(), version)
            self.assertIn(record['build_profile'].encode(), version)
            original = endpoint.read_bytes()
            try:
                endpoint.write_text(json.dumps(dict(before, token='wrong-token')))
                self.assertIn(b'AUTH_REQUIRED', self.invoke('daemon', 'status', code=1).stderr)
                old_format = {k: v for k, v in before.items() if k != 'build'}
                endpoint.write_text(json.dumps(old_format))
                old = self.invoke('daemon', 'status', '--detail')
                self.assertIn(b'build_commit: unknown', old.stdout)
            finally:
                endpoint.write_bytes(original)
            restarted = self.invoke('daemon', 'restart')
            after = json.loads(endpoint.read_text())
            self.assertNotEqual(before['generation'], after['generation'])
            self.assertIn(b'daemon: restarted', restarted.stdout)
        finally:
            self.invoke('daemon', 'stop')


if __name__ == '__main__':
    unittest.main(verbosity=2)
