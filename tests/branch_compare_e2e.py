"""Git-only comparison, immutable pages and verified Java bindings."""
import json
import os
import re
import shutil
import signal
import sqlite3
import subprocess
import tempfile
import time
import unittest
from contextlib import closing
from pathlib import Path

from support.git import commit, git
from backend_test_support import requires_backends
from product_support import BIN, JDK, JavaProductHarness, active_graph


class BackendCompare(unittest.TestCase):
    required_backends = frozenset({'java'})

    def test_java_parser_is_pinned_to_each_commit(self):
        with tempfile.TemporaryDirectory(prefix='codeana-javac-versions-') as scratch:
            project = Path(scratch)/'repo'
            home = Path(scratch)/'app'
            config = project/'.code-ana/config.toml'
            config.parent.mkdir(parents=True)
            git(project, 'init')
            commits = []
            for version in (8, 25):
                config.write_text(f'schema_version=1\nkind="project"\n[languages.java.analysis]\n'
                                  f'source_version="{version}"\n')
                (project/'App.java').write_bytes(
                    f'package p;\r\n// 😀\r\nclass App {{ void f(int a{version}) {{}} }}'.encode())
                commits.append(commit(project, str(version)))
            config.write_text('invalid dirty workspace')
            command = [str(BIN/'codeana-cli'), '--home', str(home), '--project', str(project),
                       'compare', *commits, '--path', 'App.java', '--json']
            def compare():
                output = subprocess.check_output(command, text=True, timeout=30)
                return json.loads(output)['data']['records'][1]['declarations']
            missing = compare()
            self.assertEqual((missing['reason'], missing['endpoint']), ('jdk_missing', 'before'))
            self.assertNotIn('changes', missing)
            home.mkdir()
            (home/'config.toml').write_text('schema_version=1\nkind="user"\n[toolchains.java8]\n'
                                            f'language="java"\nhome={json.dumps(str(JDK))}\n')
            delta = compare()
            self.assertEqual((delta['before_parser'], delta['after_parser']), ('javac 8', 'javac 25'))
            self.assertEqual(delta['changes'][0]['change'], 'header_changed')
            self.assertEqual(delta['changes'][0]['after']['line'], 3)
            invalid = commit(project, 'invalid parser config')
            (project/'App.java').write_text('class App {}')
            unsupported = commit(project, 'cannot parse settings')
            command[command.index(commits[0])] = invalid
            command[command.index(commits[1])] = unsupported
            self.assertEqual(compare()['reason'], 'parser_config_unavailable')

    @requires_backends('java', 'rust', 'python', 'typescript', 'go')
    def test_mixed_declarations_isolate_each_blob(self):
        sources = {
            'App.java': 'package p; record App(int a) { void f(int ARG) {} void f() {} }',
            'lib.rs': 'struct T; impl T { pub fn f(ARG: i32) {} }',
            'm.pyi': 'class C:\n    @staticmethod\n    def f(ARG: str = "a b"): ...',
            'main.go': 'package p\ntype T[X any] struct { A, B X }\nfunc (t T[X]) f(ARG int) {}',
            'main.js': 'export const f = ARG => 1',
            'main.ts': 'export function f(ARG: number) {return 1}',
        }
        with tempfile.TemporaryDirectory(prefix='codeana-declarations-') as scratch:
            root = Path(scratch)
            project, home = root/'repo', root/'absent'
            project.mkdir()
            git(project, 'init')
            for name, source in sources.items():
                (project/name).write_text(source.replace('ARG', 'old')+'\n')
            (project/'Bad.java').write_text('class Bad { void f() {} }')
            (project/'Move.java').write_text('class Move {}')
            (project/'body.tsx').write_text('export const C = () => <p>old</p>')
            (project/'change.js').write_text('function hi() {}')
            (project/'gone.py').write_text('def gone(): pass')
            (project/'untyped.txt').write_text('function unsupported() {}')
            before = commit(project, 'before')
            for name, source in sources.items():
                (project/name).write_text('\n'+source.replace('ARG', 'next')+'\n')
            (project/'Move.java').rename(project/'Moved.java')
            (project/'change.js').rename(project/'change.ts')
            (project/'Bad.java').write_text('class Bad { void f( }')
            (project/'body.tsx').write_text('// body only\nexport const C=()=> <p>new</p>')
            (project/'gone.py').unlink()
            (project/'untyped.txt').rename(project/'untyped.js')
            (project/'added.rs').write_text('pub fn added() {}')
            (project/'large.rs').write_text(' ' * (512*1024+1))
            (project/'limited.py').write_text(''.join(f'def f{i}(): pass\n' for i in range(26)))
            after = commit(project, 'after')
            (project/'lib.rs').write_text('fn wrong() {}')
            command = [str(BIN/'codeana-cli'), '--home', str(home), '--project', str(project),
                       'compare', before, after]
            result = subprocess.run([*command, '--json'], text=True, capture_output=True, timeout=45)
            self.assertEqual(result.returncode, 0, result.stderr)
            rows = json.loads(result.stdout)['data']['records'][1:]
            deltas = {r['after_path'] or r['before_path']: r['declarations'] for r in rows}
            for name in sources:
                delta = deltas[name]
                self.assertEqual(delta['state'], 'checked', (name, delta))
                self.assertEqual(delta['before_parser'], delta['after_parser'])
                self.assertEqual([c['change'] for c in delta['changes']], ['header_changed'], name)
                change = delta['changes'][0]
                self.assertIn('old', change['before']['header'])
                self.assertIn('next', change['after']['header'])
                self.assertGreater(change['after']['line'], change['before']['line'])
            self.assertEqual(deltas['Bad.java']['reason'], 'syntax_error')
            self.assertEqual(deltas['Bad.java']['endpoint'], 'after')
            self.assertNotIn('changes', deltas['Bad.java'])
            self.assertEqual(deltas['Moved.java']['state'], 'unchanged_source')
            self.assertEqual(deltas['body.tsx']['state'], 'checked')
            self.assertNotIn('changes', deltas['body.tsx'])
            self.assertEqual([c['change'] for c in deltas['change.ts']['changes']], ['removed', 'added'])
            self.assertEqual(deltas['gone.py']['changes'][0]['change'], 'removed')
            self.assertEqual(deltas['added.rs']['changes'][0]['change'], 'added')
            self.assertEqual(deltas['untyped.js']['reason'], 'unsupported_endpoint')
            self.assertEqual(deltas['large.rs']['state'], 'limited')
            self.assertEqual(deltas['limited.py']['state'], 'limited')
            self.assertEqual(len(deltas['limited.py']['changes']), 24)
            compact = subprocess.check_output(command, text=True, timeout=45)
            for marker in ('  + ', '  - ', '  ~ ', 'declarations limited', 'declarations unavailable',
                           '= declarations unchanged'):
                self.assertIn(marker, compact)
            bad_sdk = root/'wrong-sdk'
            bad_sdk.mkdir()
            (bad_sdk/'manifest.json').write_text('{"version": 5}')
            partial = subprocess.run([*command, '--json', '--patch'], capture_output=True, text=True,
                                     env={**os.environ, 'CODEANA_TYPESCRIPT_SDK': str(bad_sdk),
                                          'CODEANA_GO_SDK': str(root/'missing')}, timeout=45, check=True)
            rows = json.loads(partial.stdout)['data']['records'][1:]
            files = {r['after_path'] or r['before_path']: r for r in rows}
            self.assertEqual(files['main.ts']['declarations']['reason'], 'sdk_incompatible')
            self.assertEqual(files['main.go']['declarations']['reason'], 'sdk_missing')
            self.assertIn('next', files['main.ts']['patch'])
            self.assertEqual(files['lib.rs']['declarations']['state'], 'checked')
            self.assertFalse(home.exists())


class GitCompare(unittest.TestCase):
    def test_pinned_source_pages_without_daemon(self):
        with tempfile.TemporaryDirectory(prefix='codeana-compare-') as scratch:
            root = Path(scratch)
            project, home = root/'project', root/'unused-home'
            project.mkdir()
            git(project, 'init')
            for n in range(100):
                (project/f'file-{n:03}.txt').write_text('old\n')
            (project/'Old Name.txt').write_text('exact rename\n')
            (project/'Deleted.txt').write_text('removed\n')
            (project/'Check.java').write_text('class Check { void f() {int local = 1;} }\n')
            (project/'main.go').write_text('package stock\nfunc Stock() {}\n')
            (project/'main.py').write_text('def f(x):\n    return x\n')
            (project/'main.rs').write_text('fn f(x: u8) -> u8 { x }\n')
            (project/'main.ts').write_text('export function f(x: number): number {return x}\n')
            (project/'main.js').write_text('export function f(x) {return x}\n')
            before = commit(project, 'before')
            git(project, 'branch', 'compare-before', before)
            for n in range(100):
                (project/f'file-{n:03}.txt').write_text('new\n')
            (project/'Old Name.txt').rename(project/'New Name.txt')
            (project/'Deleted.txt').unlink()
            (project/'Added.txt').write_text('created\n')
            (project/'Check.java').write_text('class Check { void f() {int local = 2;} }\n')
            for name, value in [
                ('main.go', 'package stock\nfunc Stock(v int) {}\n'),
                ('main.py', 'def f(x, second=1):\n    return x\n'),
                ('main.rs', 'fn f(x: u16) -> u16 { x }\n'),
                ('main.ts', 'export function f(x: string): string {return x}\n'),
                ('main.js', 'export function f(x, second) {return x}\n'),
            ]:
                (project/name).write_text(value)
            after = commit(project, 'after')
            git(project, 'branch', 'compare-after', after)
            expected = git(project, 'diff', '--name-status', '-M', before, after)
            cli = root/'codeana-cli'
            shutil.copy2(BIN/'codeana-cli', cli)
            command = [str(cli), '--home', str(home), '--project', str(project),
                       'compare', '--json', '--limit', '13']

            def run(*args):
                p = subprocess.run([*command, *args], capture_output=True, timeout=20, text=True)
                self.assertEqual(p.returncode, 0, p.stderr)
                return json.loads(p.stdout)

            page = run('compare-before', 'compare-after', '--patch')
            git(project, 'branch', '-f', 'compare-after', before)
            files = []
            while True:
                summary, *batch = page['data']['records']
                self.assertEqual(summary['commits'], {'before': before, 'after': after})
                self.assertEqual(summary['file_count'], 109)
                self.assertEqual(summary['graph']['state'], 'unknown')
                self.assertTrue(batch)
                files.extend(batch)
                cursor = page['delivery']['cursor']
                if not cursor:
                    break
                page = run('--cursor', cursor)
            self.assertFalse(home.exists())
            observed = []
            for file in files:
                status = file['status']
                if status == 'R':
                    observed.append(f"R{file['similarity']:03}\t{file['before_path']}\t{file['after_path']}")
                else:
                    observed.append(status+'\t'+(file['after_path'] or file['before_path']))
            self.assertEqual(observed, expected.splitlines())
            by_path = {(f['after_path'] or f['before_path']): f for f in files}
            for name in ('Check.java', 'main.go', 'main.py', 'main.rs', 'main.ts', 'main.js'):
                delta = by_path[name]['declarations']
                self.assertEqual(delta['state'], 'syntax_unavailable')
                self.assertEqual(delta['reason'], 'worker_missing')
                self.assertNotIn('changes', delta)
            self.assertIn('+new', by_path['file-000.txt']['patch'])
            self.assertEqual(by_path['New Name.txt']['git_diff'][-2:], ['Old Name.txt', 'New Name.txt'])

    def test_project_prefix_and_invalid_ref(self):
        with tempfile.TemporaryDirectory(prefix='codeana-compare-prefix-') as scratch:
            root = Path(scratch)
            project = root/'nested project'
            project.mkdir()
            git(root, 'init')
            (project/'src.ts').write_text('function f() {}\n')
            (root/'other.rs').write_text('fn unrelated() {}\n')
            before = commit(root, 'before')
            (project/'src.ts').write_text('function f(x: string) {}\n')
            (root/'other.rs').unlink()
            after = commit(root, 'after')
            command = [str(BIN/'codeana-cli'), '--home', str(root/'home'), '--project', str(project),
                       'compare', '--json']
            p = subprocess.run([*command, before, after], capture_output=True, timeout=15)
            self.assertEqual(p.returncode, 0, p.stderr)
            summary, file = json.loads(p.stdout)['data']['records']
            self.assertEqual(summary['file_count'], 1)
            self.assertEqual(file['after_path'], 'src.ts')
            self.assertEqual(file['git_diff'][-1], 'nested project/src.ts')
            p = subprocess.run([*command, before, 'absent-commit'], capture_output=True, timeout=15)
            self.assertNotEqual(p.returncode, 0)
            self.assertIn(b'GIT_REF_UNAVAILABLE', p.stderr)

    def test_compact_git_paths_pagination_and_missing_patch(self):
        with tempfile.TemporaryDirectory(prefix='codeana-compact-compare-') as scratch:
            root = Path(scratch)
            project = root/'nested project'
            project.mkdir()
            git(root, 'init')
            old, new = 'Old [file].java', 'New [file].java'
            (project/old).write_text('class Other { }\n')
            source = project/'Large.java'
            source.write_text('class Large { String value() { return "' + 'a'*3000 + '"; } }\n')
            before = commit(root, 'before')
            (project/old).rename(project/new)
            source.write_text(source.read_text().replace('a'*3000, 'b'*3000))
            source.chmod(0o755)
            after = commit(root, 'after')
            argv = [str(BIN/'codeana-cli'), '--home', str(root/'unused'), '--project', str(project), 'compare']

            def read(*args, code=0):
                result = subprocess.run([*argv, *args], capture_output=True, text=True, timeout=15)
                self.assertEqual(result.returncode, code, (result.stdout, result.stderr))
                return result.stdout if code == 0 else result.stdout + result.stderr

            legacy = json.loads(read(before, after, '--json'))
            first = read(before, after, '--limit', '2')
            cursor = re.search(r'^cursor: (compare3:\S+)', first, re.M).group(1)
            second = read('--cursor', cursor)
            self.assertNotIn('cursor:', second)
            self.assertIn('CURSOR_OPTIONS_MISMATCH', read('--cursor', cursor, '--json', code=2))
            self.assertEqual((first + second).count('patch-argv:'), 2)
            changed = [row for row in legacy['data']['records'] if row['kind'] == 'file']
            renamed = next(row for row in changed if row['status'] == 'R')
            text = first + second
            self.assertIn('R 100% "Old [file].java" -> "New [file].java"', text)
            self.assertIn('M Large.java [mode 100644 -> 100755]', text)
            prefix = json.loads(re.search(r'^git-prefix: (.*)$', first, re.M).group(1))
            template = re.search(r'^patch-argv: (.*)$', first, re.M).group(1).split()
            arguments = [before if arg == 'BEFORE' else after if arg == 'AFTER' else arg
                         for arg in template] + [prefix + old, prefix + new]
            self.assertEqual(arguments, renamed['git_diff'])
            for path in (old, new):
                targeted = read(before, after, '--path', path)
                self.assertIn('files: 1', targeted)
                self.assertIn('R 100%', targeted)
                self.assertNotIn('Large.java', targeted)
            self.assertIn('matches 0 changed files',
                          read(before, after, '--path', 'Other.java', code=1))
            bounded = read(before, after, '--path', 'Large.java',
                           '--patch', '--max-bytes', '2048')
            self.assertLessEqual(len(bounded.encode()), 2048)
            self.assertIn('file-evidence-omitted: 1', bounded)
            self.assertIn('evidence-omitted: patch (response_byte_limit)', bounded)
            self.assertRegex(bounded, r'declarations (unchanged|unavailable)')
            self.assertIn('patch: use patch-argv', bounded)
            self.assertNotIn('cursor:', bounded)
            self.assertTrue(bounded.endswith('end\n'))
            legacy_bounded = json.loads(read(before, after, '--json', '--path', 'Large.java',
                                             '--patch', '--max-bytes', '2048'))
            file = legacy_bounded['data']['records'][1]
            self.assertEqual(file['evidence_limit'], 'response_byte_limit')
            self.assertEqual(file['patch_state'], 'use_git_diff')
            self.assertNotIn('declarations', file)
            self.assertFalse((root/'unused').exists())


    def test_cancellation_and_git_only_verification_evidence(self):
        with tempfile.TemporaryDirectory(prefix='codeana-compare-cancel-') as scratch:
            root = Path(scratch)
            project = root/'project'
            project.mkdir()
            git(project, 'init')
            (project/'src.py').write_text('def call(): return target()\n')
            sha = commit(project, 'starting point')
            home = root/'home'
            command = [str(BIN/'codeana-cli'), '--home', str(home), '--project', str(project),
                       'compare', sha, sha, '--json']
            simulated = root/'bin'
            simulated.mkdir()
            git_path = simulated/'git'
            git_path.write_text(
                '#!/bin/sh\n'
                'for arg; do\n'
                '  if [ "$arg" = --show-toplevel ]; then\n'
                '    printf "%s" "$$" > "$COMPARE_GIT_STARTED"\n'
                '    exec /bin/sleep 20\n'
                '  fi\n'
                'done\n'
                'exec "$COMPARE_REAL_GIT" "$@"\n'
            )
            git_path.chmod(0o700)
            started = root/'git-started'
            env = dict(os.environ, PATH=str(simulated)+os.pathsep+os.environ['PATH'],
                       COMPARE_GIT_STARTED=str(started), COMPARE_REAL_GIT=shutil.which('git'))
            for interruption in (None, signal.SIGINT, signal.SIGTERM):
                started.unlink(missing_ok=True)
                args = [*command, '--timeout', '3' if interruption is None else '10']
                with subprocess.Popen(args, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as process:
                    try:
                        limit = time.monotonic()+5
                        while not started.is_file() and time.monotonic() < limit and process.poll() is None:
                            time.sleep(.02)
                        if not started.is_file():
                            if process.poll() is None:
                                process.kill()
                            stdout, stderr = process.communicate(timeout=8)
                            self.fail(f'Git never started: exit={process.returncode}, {stdout!r}, {stderr!r}')
                        if interruption is not None:
                            process.send_signal(interruption)
                        stdout, stderr = process.communicate(timeout=8)
                        self.assertEqual(process.returncode, 124 if interruption is None else 130, stderr)
                        self.assertFalse(stdout)
                        with self.assertRaises(ProcessLookupError):
                            os.kill(int(started.read_text()), 0)
                    finally:
                        if process.poll() is None:
                            process.kill()
                            process.wait()
            self.assertFalse(home.exists())
            home.write_text('no usable daemon home')
            verification = root/'verify.json'
            verification.write_text('{"after":{"path":"src.py","line":1,"column":20}}')
            proc = subprocess.run([*command, '--verify', str(verification)], capture_output=True, timeout=15)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            result = json.loads(proc.stdout)['data']['records'][1]
            self.assertEqual(result['before']['reason'], 'daemon_unavailable')
            self.assertEqual(result['correspondence'], 'identical_git_blob')
            self.assertEqual(result['outcome'], 'unknown')
            verification.write_text(json.dumps({'after': {
                'path': 'src.py', 'line': 1, 'column': 20, 'world': 'fixture-world', 'module': 'fixture',
            }}))
            text = subprocess.run([*command[:-1], '--verify', str(verification)],
                                  capture_output=True, timeout=15, check=True).stdout
            self.assertIn(b'verification: call unknown', text)
            self.assertIn(b'before-binding: unknown daemon_unavailable', text)
            self.assertIn(b'anchor: src.py @1:20 world fixture-world module fixture', text)
            verification.write_text('{"after":{"path":"../relative.py","line":0,"column":1}}')
            proc = subprocess.run([*command, '--verify', str(verification)], capture_output=True, timeout=15)
            self.assertEqual(proc.returncode, 2)
            self.assertIn(b'positive UTF-16 line and column', proc.stderr)



class JavaCompare(JavaProductHarness):
    required_backends = frozenset({'java'})

    def test_graph_budget_is_frozen_by_the_daemon(self):
        project_config = self.project/'.code-ana/config.toml'
        budget_settings = '\n[resources.query]\nmax_payload_bytes=1\n'
        project_config.write_text(project_config.read_text() + budget_settings)
        git(self.project, 'init')
        before = commit(self.project, 'before')
        source = self.project/'src/p/App.java'
        source.write_text(source.read_text().replace('"two"', '"updated"'))
        (self.project/'note.txt').write_text('second changed file\n')
        after = commit(self.project, 'after')
        revision = self.cli('index', 'build', timeout=90)[1]['revision']

        user_config = self.home/'config.toml'
        user_config.write_text(user_config.read_text() + budget_settings)
        _, resolve = self.cli('resolve', 'greet')
        self.assertIn('COMPUTATION_LIMIT', resolve['evidence']['reasons'])
        rows, _ = self.cli('compare', before, after)
        self.assertEqual(rows[0]['graph']['revision'], revision)
        current = next(row['current'] for row in rows[1:] if row['after_path'] == 'src/p/App.java')
        self.assertTrue(current['relations'])
        _, pinned = self.cli('compare', before, after, '--limit', '2')

        self.stop()
        self.log = open(self.root/'daemon.log', 'a')
        self.daemon = subprocess.Popen(
            [str(BIN/'codeana-daemon'), '--home', str(self.home)],
            stdout=self.log, stderr=self.log,
        )
        self.wait_until((self.home/'endpoint.json').exists, 'daemon restarts with new budget')
        first, receipt = self.cli('compare', before, after, '--limit', '2')
        self.assertEqual(first[0]['graph']['state'], 'unknown')
        self.assertEqual(first[0]['graph']['reason'], 'computation_limit')
        self.assertEqual(first[0]['file_count'], 2)
        self.assertEqual(receipt['code'], 'COMPUTATION_LIMIT')
        self.assertEqual(receipt['evidence']['resource_usage']['limits']['max_payload_bytes'], 1)
        self.assertIn('COMPUTATION_LIMIT', receipt['evidence']['reasons'])
        rest, _ = self.cli('compare', '--cursor', receipt['cursor'])
        self.assertEqual(rest[0]['commits'], first[0]['commits'])
        self.assertEqual({first[1]['after_path'], rest[1]['after_path']}, {'note.txt', 'src/p/App.java'})
        self.assertNotIn('current', rest[1])

        before_text = git(self.project, 'show', f'{before}:src/p/App.java')
        line, column = next(
            (number, text.index('greet') + 1)
            for number, text in enumerate(before_text.splitlines(), 1)
            if 'service.greet("one")' in text
        )
        anchor = {'path': 'src/p/App.java', 'line': line, 'column': column}
        request = self.root/'verify.json'
        request.write_text(json.dumps({'before': anchor, 'after': anchor}))
        rows, receipt = self.cli('compare', before, after, '--verify', request)
        self.assertIn('COMPUTATION_LIMIT', receipt['evidence']['reasons'])
        self.assertEqual(rows[1]['outcome'], 'unknown')
        for side in ('before', 'after'):
            self.assertEqual(rows[1][side]['reason'], 'computation_limit')

        source.write_text(source.read_text().replace('"updated"', '"later"'))
        commit(self.project, 'move active graph')
        newer = self.cli('index', 'build', timeout=90)[1]['revision']
        self.assertNotEqual(newer, revision)
        rows, _ = self.cli('compare', '--cursor', pinned['cursor'])
        self.assertEqual(rows[0]['graph']['reason'], 'revision_changed')
        self.assertEqual(rows[0]['commits'], first[0]['commits'])

    def test_unchanged_caller_rebinds_and_history_matches_full_index(self):
        source = self.project/'src/p'
        target = source/'ReviewTarget.java'
        caller = source/'ReviewCaller.java'
        target.write_text('package p; class ReviewTarget {static int pick(Object x){return 1;}}\n')
        line = 'class ReviewCaller {int call(){return ReviewTarget.pick("x");}}'
        caller.write_text('package p;\n'+line+'\n')
        git(self.project, 'init')
        before = commit(self.project, 'before overload')
        target.write_text('package p; class ReviewTarget {static int pick(Object x){return 1;}'
                          ' static int pick(String x){return 2;}}\n')
        after = commit(self.project, 'add overload')
        rev = self.cli('index', 'build', timeout=90)[1]['revision']
        graph = active_graph(self.home, rev)
        inode = graph.stat().st_ino

        def stored():
            with closing(sqlite3.connect(self.home/'catalog.db')) as db:
                tasks = db.execute('SELECT count(*) FROM tasks').fetchone()[0]
            return tasks, list(self.home.glob('projects/*/facts.db')), graph.stat().st_ino

        state = stored()
        rows, _ = self.cli('compare', before, after)
        self.assertEqual(rows[0]['graph']['state'], 'observed_current', rows[0])
        self.assertEqual(rows[0]['graph']['matched_endpoints'], ['after'])
        self.assertEqual(rows[0]['graph']['revision'], rev)
        candidate = rows[1]['current']['verify_candidate']
        self.assertEqual(candidate['after']['path'], 'src/p/ReviewCaller.java')
        self.assertTrue(any('String' in f['target'] for f in rows[1]['current']['relations']
                            if f['path'].endswith('ReviewCaller.java')))
        request = self.root/'verify.json'
        request.write_text(json.dumps(candidate))
        verified, _ = self.cli('compare', before, after, '--verify', request, timeout=90)
        status = verified[1]
        self.assertEqual(status['correspondence'], 'identical_git_blob')
        self.assertEqual(status['outcome'], 'target_changed', status)
        self.assertEqual(status['after']['basis']['source'], 'active_graph')
        self.assertEqual(status['before']['basis']['source'], 'historical_worker')
        self.assertIn('Object', status['before']['targets'][0]['id'])
        self.assertIn('String', status['after']['targets'][0]['id'])
        def compact(*args):
            result = subprocess.run(
                [str(BIN/'codeana-cli'), '--home', str(self.home), '--project', str(self.project),
                 'compare', before, after, *map(str, args)],
                capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            return result.stdout

        text = compact()
        self.assertIn('graph: observed_current after', text)
        self.assertIn(f'revision: {rev}', text)
        self.assertIn('src/p/ReviewCaller.java @2:39', text)
        self.assertIn('verify-candidate: call', text)
        ref = re.search(r'^  verify-ref: (verify_\S+)$', text, re.M).group(1)
        referred, _ = self.cli('compare', '--verify-ref', ref, timeout=90)
        self.assertEqual(referred[1], status)
        kept = re.search(r'^  verify-ref: (verify_\S+)$', compact(), re.M).group(1)
        with closing(sqlite3.connect(self.home/'catalog.db')) as db, db:
            saved_bytes = db.execute("SELECT bytes FROM retention_usage WHERE kind='page'").fetchone()[0]
            db.execute("UPDATE retention_usage SET bytes=? WHERE kind='page'", [1 << 30])
        try:
            fallback = compact()
            self.assertIn('verify-ref: unavailable', fallback)
            self.assertIn('src/p/ReviewCaller.java @2:39', fallback)
        finally:
            with closing(sqlite3.connect(self.home/'catalog.db')) as db, db:
                db.execute("UPDATE retention_usage SET bytes=? WHERE kind='page'", [saved_bytes])
        unrelated = self.root/'unrelated'
        unrelated.mkdir()
        git(unrelated, 'init')
        failed = subprocess.run(
            [str(BIN/'codeana-cli'), '--home', str(self.home), '--project', str(unrelated),
             'compare', '--verify-ref', ref], capture_output=True, timeout=30)
        self.assertEqual(failed.returncode, 1, failed.stderr)
        self.assertIn(b'VERIFY_REF_WRONG_PROJECT', failed.stdout)
        with closing(sqlite3.connect(self.home/'catalog.db')) as db:
            db.execute("UPDATE objects SET expires=0 WHERE kind='verification' AND id=?", [ref])
            db.commit()
        _, expired = self.cli('compare', '--verify-ref', ref, code=1)
        self.assertEqual(expired['code'], 'VERIFY_REF_EXPIRED')
        checked = compact('--verify', request)
        self.assertIn('verification: call target_changed', checked)
        self.assertEqual(checked.count(f'revision: {rev}'), 1)
        self.assertEqual(checked.count(f"profile: {status['after']['basis']['profile']}"), 1)
        self.assertIn(status['before']['basis']['profile'], checked)
        for side in ('before', 'after'):
            self.assertIn(f'{side}-binding: verified', checked)
            self.assertIn(status[side]['targets'][0]['id'], checked)
            self.assertIn(status[side]['basis']['source'], checked)
        moved = compact('--path', 'src/p/ReviewTarget.java', '--revision', 'rev_other')
        self.assertIn('graph: unknown revision_changed', moved)
        self.assertIn('M src/p/ReviewTarget.java', moved)
        same = self.cli('compare', after, after, '--verify', request, timeout=90)[0][1]
        self.assertEqual(same['outcome'], 'same_target')
        self.assertEqual(stored(), state)
        self.assertFalse(list(self.home.glob('compare-verify-*')))
        # Independently publish both commits, in the same graph, as the binding oracle.
        for sha, side in [(before, 'before'), (after, 'after')]:
            git(self.project, 'checkout', '--detach', sha)
            revision = self.cli('index', 'build', '--full', timeout=90)[1]['revision']
            oracle = active_graph(self.home, revision)
            self.assertEqual(oracle.stat().st_ino, inode)
            with closing(sqlite3.connect(oracle)) as db:
                actual = db.execute(
                    'SELECT t.target_id FROM call_site_targets t JOIN call_sites c ON c.site_pk=t.call_site_pk '
                    'JOIN call_site_owners o USING(owner_pk) WHERE o.source_file=? AND c.begin_line=2',
                    ('src/p/ReviewCaller.java',),
                ).fetchall()
            self.assertEqual(actual, [(status[side]['targets'][0]['id'],)])
        target.write_text(target.read_text().replace('String x', 'CharSequence x'))
        dirty = self.cli('index', 'build', timeout=90)[1]['revision']
        self.assertNotEqual(dirty, rev)
        moved_revision = self.cli('compare', '--verify-ref', kept, code=1)[1]
        self.assertEqual(moved_revision['code'], 'REVISION_CHANGED')
        summary = self.cli('compare', before, after)[0][0]
        self.assertEqual(summary['graph']['reason'], 'compare_commit_unverified')
        self.assertEqual(graph.stat().st_ino, inode)

    def test_reference_and_unavailable_correspondence(self):
        source = self.project/'src/p/ReviewField.java'
        prefix = 'package p; class OldBox {static int value;} class NewBox {static int value;}\n'
        before_line = 'class ReviewField {int read(){return OldBox.value;}}'
        after_line = before_line.replace('OldBox', 'NewBox')
        source.write_text(prefix+before_line+'\n')
        git(self.project, 'init')
        config = self.project/'.code-ana/config.toml'
        original = config.read_bytes()
        config.unlink()
        no_config = commit(self.project, 'unconfigured')
        config.write_bytes(original)
        before = commit(self.project, 'old field')
        source.write_text(prefix+after_line+'\n')
        after = commit(self.project, 'new field')
        self.cli('index', 'build', timeout=90)
        path = str(source.relative_to(self.project))
        column = before_line.index('OldBox.')+1
        anchor = {'path': path, 'line': 2, 'column': column}
        request = self.root/'verify.json'
        request.write_text(json.dumps({'kind': 'reference', 'after': anchor}))
        one = self.cli('compare', before, after, '--verify', request, timeout=90)[0][1]
        self.assertEqual(one['outcome'], 'unknown')
        self.assertEqual(one['before']['reason'], 'anchor_correspondence_unconfirmed')
        self.assertEqual(one['after']['state'], 'verified', one)
        request.write_text(json.dumps({'kind': 'reference', 'before': anchor, 'after': anchor}))
        both = self.cli('compare', before, after, '--verify', request, timeout=90)[0][1]
        self.assertEqual(both['outcome'], 'target_changed', both)
        self.assertIn('OldBox', both['before']['targets'][0]['id'])
        self.assertIn('NewBox', both['after']['targets'][0]['id'])
        unavailable = self.cli('compare', no_config, after, '--verify', request, timeout=90)[0][1]
        self.assertEqual(unavailable['before']['reason'], 'historical_config_missing')
        self.assertEqual(unavailable['after']['state'], 'verified')
        self.assertEqual(unavailable['outcome'], 'unknown')
        self.assertEqual(len(list(self.home.glob('projects/*/facts.db'))), 1)



if __name__ == '__main__':
    unittest.main()
