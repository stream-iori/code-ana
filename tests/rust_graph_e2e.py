#!/usr/bin/env python3
"""JDK-free product checks for the typed Anatomist graph contract."""
from itertools import product
from product_support import debug_fault_test, active_graph
import contextlib,hashlib,json,os,sqlite3,subprocess,time,unittest
from product_support import BIN,FIX
import product_support
from graph_product_support import read_graph_snapshot

class GraphProduct(product_support.MockProductHarness):
    def canonical(self, revision):
        return read_graph_snapshot(self.home, revision)
    def test_typed_graph_delta_and_full_update_the_same_file(self):
        first = self.cli('index', 'build')[1]['revision']
        before = self.canonical(first)
        graph = active_graph(self.home, first)
        inode = graph.stat().st_ino
        with contextlib.closing(sqlite3.connect(graph)) as db:
            self.assertEqual(db.execute('SELECT count(*) FROM call_sites').fetchone()[0], 2)
            self.assertEqual(db.execute('SELECT count(*) FROM call_site_targets').fetchone()[0], 2)
            self.assertEqual(db.execute('PRAGMA journal_mode').fetchone()[0], 'delete')
            self.assertEqual(db.execute('PRAGMA auto_vacuum').fetchone()[0], 2)
        self.assertTrue(self.cli('structure', 'app')[0])
        self.assertTrue(self.cli('annotations', 'app')[0])
        self.state('edited')
        delta = self.cli('index', 'build')[1]['revision']
        changed = self.canonical(delta)
        self.assertNotEqual(changed, before)
        full = self.cli('index', 'build', '--full')[1]['revision']
        self.assertEqual(changed, self.canonical(full))
        self.assertEqual(active_graph(self.home, full), graph)
        self.assertEqual(graph.stat().st_ino, inode)
        self.assertEqual(list(self.home.glob('projects/*/facts.db')), [graph])
        self.assertFalse(graph.with_name('facts.db-journal').exists())
        self.assertTrue(self.cli('calls', 'main')[0])

    def test_business_annotations_are_removed(self):
        self.assertNotIn('annotate', self.cli('--help', raw=True).split())
        self.cli('annotate', code=2, raw=True)
        self.cli('index', 'build', '--text', 'obsolete note', code=2, raw=True)
        revision = self.cli('index', 'build')[1]['revision']
        self.assertFalse((self.home / 'annotations.db').exists())
        with contextlib.closing(sqlite3.connect(active_graph(self.home, revision))) as db, db:
            self.assertEqual(db.execute('PRAGMA user_version').fetchone()[0], 22)
            self.assertEqual(db.execute("SELECT name FROM sqlite_schema WHERE name LIKE '%semantic_annotations%'").fetchall(), [])
        self.assertTrue(self.cli('annotations', 'app')[0])

    def test_strict_commit_accepts_only_complete_evidence(self):
        current = self.cli('index', 'build')[1]['revision']
        for semantic, strict in product((False, True), repeat=2):
            with self.subTest(semantic=semantic, strict=strict):
                self.state('base' if semantic else 'partial')
                rejected = strict and not semantic
                args = ('--strict',) if strict else ()
                _, result = self.cli('index', 'build', '--full', *args, code=3 if rejected else 0)
                self.assertEqual(result['publication'], 'retained' if rejected else 'published')
                self.assertEqual(result['evidence']['semantic'], semantic)
                self.assertTrue(result['evidence']['enumeration'])
                after = self.cli('overview')[1]['revision']
                self.assertEqual(after == current, rejected)
                current = after

    def test_worker_errors_cancel_and_idempotency(self):
        good = self.cli('index', 'build')[1]['revision']
        for state in ['crash', 'wrong-sequence', 'bad-checksum', 'missing-end', 'oversize']:
            with self.subTest(state=state):
                self.state(state)
                self.cli('index', 'build', code=1)
                self.assertEqual(self.cli('overview')[1]['revision'], good)
        self.state('hang')
        self.cli('index', 'build', '--timeout', '1', code=124)
        task_id = self.cli_record('index', 'build', '--background')['task']
        self.wait_task(task_id)
        self.cli('task', 'cancel', task_id, raw=True)
        self.cli('task', 'watch', task_id, code=130)
        self.state('partial')
        self.cli('index', 'build', '--strict', code=3)
        self.assertEqual(self.cli('overview')[1]['revision'], good)
        self.state('advice')
        advice = self.cli('index', 'build', code=1, raw=True)
        self.assertIn('BUILD_INPUT_REQUIRED', advice)
        self.assertEqual(self.cli('overview')[1]['revision'], good)
        self.state('replan')
        self.assertEqual(self.cli('index', 'build')[0][0]['mode'], 'full')
        self.state('base')
        first = self.cli('index', 'build', '--request-id', 'repeat')[1]
        second = self.cli('index', 'build', '--request-id', 'repeat')[1]
        self.assertEqual(first['revision'], second['revision'])
        self.cli('index', 'build', '--request-id', 'repeat', '--full', code=1)

    def test_unit_scope_failure_preserves_the_published_head_and_history(self):
        revision = self.cli('index', 'build')[1]['revision']
        expected = self.canonical(revision)
        for state in ['foreign-owner', 'foreign-row']:
            with self.subTest(state=state):
                self.state(state)
                _, failure = self.cli('index', 'build', code=1)
                self.assertEqual(failure['code'], 'ANALYSIS_UNIT_SCOPE')
                self.assertEqual(self.cli('overview')[1]['revision'], revision)
                self.assertEqual(self.canonical(revision), expected)
        self.state('base')
        self.assertTrue(self.cli('index', 'build')[1]['revision'])

    def test_active_revision_text_search_reads_archived_bytes(self):
        revision = self.cli('index', 'build')[1]['revision']
        args = ['search', 'text', 'hello', '--path', 'src/App.java']
        archive = [*args, '--source-mode', 'archive', '--revision', revision]
        frozen, terminal = self.cli(*archive)
        self.assertTrue(frozen)
        self.assertEqual(terminal['revision'], revision)
        config = self.project / '.code-ana/config.toml'
        original_config = config.read_bytes()
        config.write_text('[invalid TOML\n')
        (self.project / 'src/App.java').write_text('active workspace changed\n')
        self.cli(*archive, code=1)
        self.cli(*args, code=1)
        config.unlink()  # missing current configuration uses user/default execution limits
        rows, terminal = self.cli(*archive)
        self.assertEqual(rows, frozen)
        self.assertEqual(terminal['revision'], revision)
        rows, _ = self.cli('search', 'text', 'active workspace changed', '--path', 'src/App.java')
        self.assertEqual([row['text'] for row in rows], ['active workspace changed'])
        config.write_bytes(original_config)
        rows, _ = self.cli('search', 'text', 'active workspace changed', '--path', 'src/App.java')
        self.assertEqual([row['text'] for row in rows], ['active workspace changed'])

    def test_text_discovery_shares_budget_and_stops_before_source_reads(self):
        config = self.project / '.code-ana/config.toml'
        config.write_text(config.read_text() + '\n[resources.query]\nmax_work=1\n')
        rows, terminal = self.cli('search', 'text', 'hello')
        self.assertEqual(rows, [])
        self.assertEqual(terminal['code'], 'COMPUTATION_LIMIT')
        self.assertFalse(terminal['evidence']['enumeration'])
        self.assertEqual(terminal['evidence']['resource_usage']['work'], 1)
        self.assertEqual(terminal['evidence']['resource_usage']['payload_bytes'], 0)
        self.cli('search', 'text', 'hello', '--strict', code=3)

    def test_query_budget_hot_reload_and_strict_results_do_not_reindex(self):
        revision = self.cli('index', 'build')[1]['revision']
        config = self.project / '.code-ana/config.toml'
        original = config.read_text()
        config.write_text(original + '\n[resources.query]\nmax_work=1\n')
        for strict, code in [(False, 0), (True, 3)]:
            args = ['search', 'code', 'Service'] + (['--strict'] if strict else [])
            _, terminal = self.cli(*args, code=code)
            self.assertEqual(terminal['code'], 'COMPUTATION_LIMIT')
            self.assertFalse(terminal['evidence']['enumeration'])
            self.assertIn('resource_usage', terminal['evidence'])
            self.assertEqual(terminal['evidence']['resource_usage']['work'], 1)
        config.write_text(original + '\n[resources.query]\nmax_work=4294967296\n')
        _, terminal = self.cli('search', 'code', 'Service')
        self.assertEqual(terminal['revision'], revision)
        self.assertNotIn('resource_usage', terminal['evidence'])

    def test_worktree_revision_guard_precedes_capture_budget_in_both_transports(self):
        stage = self.root / 'text.pipeline'
        stage.write_text('search-text greet\n')
        for entry in [('search', 'text', 'greet'), ('query', 'pipeline', stage)]:
            args = (*entry, '--revision', 'missing')
            task = self.cli_record(*args, '--background')['task']
            for call in [args, ('task', 'watch', task)]:
                self.assertEqual(self.cli(*call, code=1)[1]['code'], 'NO_INDEX')
        first = self.cli('index', 'build')[1]['revision']
        self.state('edited')
        current = self.cli('index', 'build')[1]['revision']
        config = self.project / '.code-ana/config.toml'
        for limited in (False, True):
            if limited:
                config.write_text(config.read_text() + '\n[resources.query]\nmax_work=1\n')
            for op in [('search', 'text', 'greet'), ('query', 'pipeline', stage)]:
                args = (*op, '--revision', first)
                task = self.cli_record(*args, '--background')['task']
                for entry in [args, ('task', 'watch', task)]:
                    records, terminal = self.cli(*entry, code=1)
                    self.assertEqual(records, [])
                    self.assertEqual(terminal['code'], 'REVISION_CHANGED')
                    self.assertEqual(terminal['revision_change'], dict(expected=first, current=current))
                if limited:
                    args = (*op, '--revision', current, '--strict')
                    task = self.cli_record(*args, '--background')['task']
                    for entry in [args, ('task', 'watch', task)]:
                        _, terminal = self.cli(*entry, code=3)
                        self.assertEqual((terminal['code'], terminal['revision']), ('COMPUTATION_LIMIT', current))

    def test_workspace_queries_read_only_live_user_query_settings(self):
        revision = self.cli('index', 'build')[1]['revision']
        config = self.home / 'config.toml'
        settings = 'schema_version=1\nkind="user"\n[limits]\nmax_workers=0\n'
        config.write_text(settings)
        self.assertEqual(self.cli('overview')[1]['revision'], revision)
        self.assertTrue(self.cli('search', 'text', 'greet')[0])
        config.write_text(settings + '[resources.query]\nmax_work=1\n')
        self.assertEqual(self.cli('search', 'text', 'greet')[1]['code'], 'COMPUTATION_LIMIT')
        config.write_text(settings + '[resources.query]\nmax_work=0\n')
        self.assertIn('INVALID_QUERY_RESOURCE_LIMIT', self.cli('overview', raw=True, code=1))
        self.stop()
        with self.assertRaisesRegex(RuntimeError, 'INVALID_WORKER_LIMIT'):
            config.write_text(settings)
            self.start()

    def test_terminal_persistence_retries_without_reexecuting(self):
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
            db.execute("""CREATE TRIGGER fail_terminal BEFORE UPDATE OF state ON tasks
                          WHEN NEW.state='terminal' BEGIN SELECT RAISE(ABORT,'transient'); END""")
            task = self.cli_record('index', 'build', '--background')['task']
            self.wait_until(lambda: 'task persistence failed' in self.daemon_log(), 'terminal write attempted')
            self.assertEqual(self.task(task)['state'], 'running')
            revision = self.cli('overview')[1]['revision']
            db.execute('DROP TRIGGER fail_terminal')
            status = self.wait_task(task, 'terminal')['terminal']
            _, watched = self.cli('task', 'watch', task)
            self.assertEqual(status['revision'], revision)
            self.assertEqual(watched['revision'], revision)
            events = [json.loads(body) for body, in db.execute('SELECT body FROM events WHERE task=?', (task,))]
            self.assertEqual(sum('Result' in event for event in events), 1)

    @debug_fault_test
    def test_terminal_commit_lost_ack_is_idempotent(self):
        self.stop()
        self.start('error:terminal_committed')
        task = self.cli_record('index', 'build', '--background')['task']
        _, watched = self.cli('task', 'watch', task)
        self.wait_until(lambda: 'task persistence failed' in self.daemon_log(), 'lost acknowledgement')
        self.assertEqual(self.task(task)['terminal']['revision'], watched['revision'])
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
            bodies = [json.loads(body) for body, in db.execute('SELECT body FROM events WHERE task=?', (task,))]
            self.assertEqual(sum('Result' in body for body in bodies), 1)
        with contextlib.closing(sqlite3.connect(active_graph(self.home, watched['revision']))) as db:
            self.assertEqual(db.execute('SELECT COUNT(*) FROM index_commits WHERE task=?', (task,)).fetchone(), (1,))

    def test_full_build_repairs_archived_body(self):
        self.cli('index','build')
        archive = next(path for path in (self.home/'blobs').iterdir() if path.suffix != '.zst')
        data = archive.read_bytes()
        archive.unlink()
        archive.write_bytes(b'!' + data[1:])
        self.assertNotEqual(archive.read_bytes(), data)
        self.cli('storage','recover','--apply')
        self.assertNotEqual(archive.read_bytes(),data)
        damaged = self.cli('search','text','class','--source-mode','archive',raw=True,code=1)
        self.assertIn('CORRUPT_BLOB', damaged)
        self.assertIn(archive.name,damaged)
        self.assertIn('index build --full',damaged)
        self.cli('index','build','--full')
        self.assertEqual(archive.read_bytes(), data)

    def test_git_executable_optional_inside_parent_worktree(self):
        from unittest.mock import patch
        self.stop()
        subprocess.run(['git','init','--quiet',str(self.root)],check=True)
        with patch.dict(os.environ,PATH=''):
            self.start()
        self.assertTrue(self.cli('search','text','class')[0])

    def test_git_deadline_returns_capture_slot(self):
        import shutil
        from unittest.mock import patch
        self.stop()
        git = self.root / 'git'
        marker = self.root / 'git-entered'
        git.write_text(f"""#!/bin/sh
case "$*" in
 *"/project --no-pager"*"ls-files"*) echo $$ > "{marker}"; /bin/sleep 30 ;;
esac
exec "{shutil.which('git')}" "$@"
""")
        git.chmod(0o700)
        with patch.dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ['PATH']):
            # Check the newly written executable before starting the one-second product clock.
            self.assertEqual(shutil.which('git'), str(git))
            subprocess.run(['git', '--version'], check=True, capture_output=True, timeout=10)
            self.start()
        start = time.monotonic()
        self.cli('index', 'build', '--timeout', '1', code=124, timeout=4)
        self.assertTrue(marker.exists())
        self.assertLess(time.monotonic()-start, 3)
        with self.assertRaises(ProcessLookupError):
            os.kill(int(marker.read_text()), 0)
        first = self.project
        self.project = shutil.copytree(first, self.root / 'other')
        self.cli('search', 'text', 'greet', '--timeout', '1')
        self.project = first
        marker.unlink()
        for action in ('cancel','stop'):
            request = ['index','build','--background','--request-id',f'blocked-{action}']
            with subprocess.Popen([BIN/'codeana-cli','--home',self.home,'--project',first,*request,'--json','--detail'],
                                  stdout=subprocess.PIPE,stderr=subprocess.STDOUT) as client:
                self.wait_until(marker.exists, 'Git capture')
                if action == 'cancel':
                    task = self.cli_record(*request)['task']
                    self.cli('task', 'cancel', task)
                    self.assertEqual(self.wait_task(task, 'terminal')['terminal']['exit_code'], 130)
                else:
                    self.daemon.terminate()
                    self.daemon.wait(timeout=6)
                client.communicate(timeout=5)
            marker.unlink()

    def test_foreground_terminal_failure_with_watcher(self):
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
            db.execute("""CREATE TRIGGER fail_terminal BEFORE UPDATE OF state ON tasks
                          WHEN NEW.state='terminal' BEGIN SELECT RAISE(ABORT,'persistent'); END""")
            cmd = [BIN/'codeana-cli','--home',self.home]
            with subprocess.Popen([*cmd,'--project',self.project,'index','build','--json'],
                                  stdout=subprocess.PIPE,stderr=subprocess.STDOUT) as foreground:
                self.wait_until(lambda: 'task persistence failed' in self.daemon_log(), 'terminal retry')
                task, = db.execute("SELECT id FROM tasks WHERE state='running'").fetchone()
                with subprocess.Popen([*cmd,'task','watch',task,'--json'],
                                      stdout=subprocess.PIPE,stderr=subprocess.STDOUT) as watch:
                    time.sleep(0.35)
                    self.assertIsNone(watch.poll())
                    self.daemon.terminate()
                    self.daemon.wait(timeout=8)
                    for process in [foreground,watch]:
                        output = process.communicate(timeout=3)[0]
                        self.assertIn(b'TASK_TERMINAL_UNAVAILABLE',output)
                        self.assertIn(task.encode(),output)
            db.execute('DROP TRIGGER fail_terminal')
        self.stop()
        self.start()
        self.assertEqual(self.task(task)['terminal']['publication'],'published')

    def test_persistent_terminal_failure_can_stop_and_recover(self):
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
            db.execute("""CREATE TRIGGER fail_terminal BEFORE UPDATE OF state ON tasks
                          WHEN NEW.state='terminal' BEGIN SELECT RAISE(ABORT,'persistent'); END""")
            task = self.cli_record('index', 'build', '--background')['task']
            self.wait_until(lambda: 'task persistence failed' in self.daemon_log(), 'terminal write attempted')
            revision = self.cli('overview')[1]['revision']
            self.daemon.terminate()
            self.daemon.wait(timeout=8)
            db.execute('DROP TRIGGER fail_terminal')
        self.stop()
        self.start()
        recovered = self.task(task)['terminal']
        self.assertEqual((recovered['publication'], recovered['revision']), ('published', revision))

    @debug_fault_test
    def test_missing_graph_preserves_commit_and_blobs(self):
        self.stop()
        self.start('crash:graph_committed')
        request = ('index', 'build', '--background', '--request-id', 'recover-me')
        task = self.cli_record(*request)['task']
        self.assertEqual(self.daemon.wait(timeout=12), 75)
        self.stop()
        graph, = self.home.glob('projects/*/facts.db')
        with contextlib.closing(sqlite3.connect(graph)) as db:
            revision, manifest = db.execute('SELECT revision,manifest FROM index_commits WHERE task=?', (task,)).fetchone()
        saved = graph.rename(self.root / 'saved')
        blobs = list((self.home / 'blobs').iterdir())
        self.assertTrue(blobs)
        self.start()
        self.assertEqual(self.task(task)['state'], 'recovery_pending')
        self.assertEqual(self.cli_record(*request)['task'], task)
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
            self.assertEqual(db.execute('SELECT result,finished FROM tasks WHERE id=?', (task,)).fetchone(), (None,None))
        unavailable = self.cli('overview', code=1, raw=True)
        self.assertIn('GRAPH_UNAVAILABLE', unavailable)
        self.assertIn('storage recover --apply', unavailable)
        result = self.cli_record('storage', 'gc', '--apply')
        self.assertTrue(result['blob_gc_skipped'])
        issue = result['graph_issues'][0]
        self.assertEqual(set(issue), {'target', 'state', 'reason', 'action'})
        self.assertEqual(issue['state'], 'missing')
        self.assertIn('storage recover --apply', issue['action'])
        self.assertTrue(all(path.exists() for path in blobs))
        saved.rename(graph)
        self.assertTrue(self.cli_record('storage', 'recover')['graph_issues'])
        self.assertFalse(self.cli_record('storage', 'recover', '--apply')['graph_issues'])
        self.cli('storage', 'recover', '--apply')
        terminal = self.task(task)['terminal']
        self.assertEqual((terminal['publication'],terminal['revision'],terminal['manifest']), ('published',revision,manifest))
        self.assertEqual(self.cli('overview')[1]['revision'], revision)
        self.assertFalse(self.cli_record('storage', 'gc', '--apply')['blob_gc_skipped'])

    @debug_fault_test
    def test_confirmation_failure_preserves_success_and_blocks_new_writers(self):
        self.stop()
        self.start('error:before_catalog_confirmation')
        revision = self.cli('index','build')[1]['revision']
        self.assertIn('GRAPH_UNAVAILABLE',self.cli('index','build','--full',code=1,raw=True))
        self.assertTrue(self.cli_record('storage','gc','--apply')['blob_gc_skipped'])
        self.cli('storage','recover','--apply')
        self.assertEqual(self.cli('overview')[1]['revision'],revision)

    def test_corrupt_graph_isolated(self):
        import shutil
        first = self.cli('index', 'build')[1]['revision']
        a = self.project
        self.project = shutil.copytree(a, self.root / 'other')
        second = self.cli('index', 'build')[1]['revision']
        self.stop()
        graph = active_graph(self.home, first)
        original = graph.read_bytes()
        graph.write_bytes(b'broken' * 100)
        self.start()
        self.assertIn('corrupt', self.cli('doctor', raw=True))
        self.assertEqual(self.cli('overview')[1]['revision'], second)
        self.assertTrue(self.cli_record('storage', 'gc', '--apply')['blob_gc_skipped'])
        self.cli('index', 'build', '--full')
        self.project = a
        self.assertIn('GRAPH_UNAVAILABLE', self.cli('index', 'build', '--full', code=1, raw=True))
        graph.write_bytes(original)
        self.cli('storage', 'recover', '--apply')
        self.assertEqual(self.cli('overview')[1]['revision'], first)

    @debug_fault_test
    def test_online_commit_lookup_failure_defers_terminal(self):
        self.stop()
        self.start('pause_then_error:graph_committed')
        task = self.cli_record('index','build','--background')['task']
        self.wait_until((self.home/'test-fault-reached').exists,'commit before postprocessing')
        graph, = self.home.glob('projects/*/facts.db')
        saved = graph.rename(self.root/'held.db')
        # Fail postprocessing only once the committed graph is unavailable for receipt lookup.
        (self.home/'test-fault-release').touch()
        self.wait_until(lambda:self.task(task)['state']=='recovery_pending','uncertain receipt',timeout=16)
        self.assertIn('TASK_TERMINAL_UNAVAILABLE',self.cli('task','watch',task,code=1,raw=True))
        self.assertTrue(self.cli_record('storage','gc','--apply')['blob_gc_skipped'])
        saved.rename(graph)
        self.cli('storage','recover','--apply')
        terminal = self.task(task)['terminal']
        self.assertEqual(terminal['publication'],'published')
        self.assertEqual(terminal['revision'], self.cli('overview')[1]['revision'])

    def test_old_catalog_requires_new_home(self):
        self.cli('index', 'build')
        self.stop()
        with contextlib.closing(sqlite3.connect(self.home/'catalog.db')) as db, db:
            db.execute('PRAGMA user_version=6')
        with self.assertRaisesRegex(RuntimeError, 'UNSUPPORTED_CATALOG_SCHEMA'):
            self.start()

    def test_rss_limit_keeps_previous_graph(self):
        first = self.cli('index','build')[1]['revision']
        self.stop()
        (self.home/'config.toml').write_text('schema_version=1\nkind="user"\n[limits]\nmax_worker_processes=1\nmax_task_rss_bytes=1\n')
        self.start()
        self.state('hang')
        _, failure = self.cli('index','build','--full','--timeout','10',code=1,timeout=12)
        self.assertIn('TASK_RSS_LIMIT', str(failure))
        self.assertIn('peak_bytes=', failure['message'])
        self.assertEqual(self.cli('overview')[1]['revision'],first)
        self.stop()
        (self.home/'config.toml').unlink()
        self.start()
        self.state('base')
        self.cli('index','build','--full')

    def test_regex_case_path_context_and_frozen_pages(self):
        source = self.project / 'src/Case.java'
        original = 'before\r\nHello 中文😀\r\nafter\r\nHELLO second\r\nend\r\n'.encode()
        source.write_bytes(original)
        other = self.project / 'other/Case.java'
        other.parent.mkdir()
        other.write_text('Hello outside the selected path\n')
        argv = ['search', 'text', r'hello\b', '--regex', '--ignore-case', '--context', '1',
                '--path', 'src/Case.java', '--limit', '1']
        records, terminal = self.cli(*argv)
        self.assertEqual(len(records), 1)
        self.assertTrue(terminal['cursor'])
        source.write_text('active bytes changed after the first page\n')
        while terminal['cursor']:
            page, terminal = self.cli(*argv[:2], '--cursor', terminal['cursor'])
            records.extend(page)
        self.assertEqual([r['line'] for r in records], [2, 4])
        self.assertEqual([r['text'] for r in records], ['Hello 中文😀', 'HELLO second'])
        self.assertEqual({r['path'] for r in records}, {'src/Case.java'})
        self.assertEqual({r['hash'] for r in records}, {hashlib.sha256(original).hexdigest()})
        self.assertEqual(records[0]['context_before'], [{'line': 1, 'text': 'before'}])
        self.assertEqual(records[0]['context_after'], [{'line': 3, 'text': 'after'}])
        self.assertEqual(records[1]['context_before'], [{'line': 3, 'text': 'after'}])
        self.assertEqual(records[1]['context_after'], [{'line': 5, 'text': 'end'}])
        source.write_bytes(original)
        literal, _ = self.cli('search', 'text', 'hello', '--path', 'src/Case.java')
        self.assertEqual(literal, [])
        folded, _ = self.cli('search', 'text', 'hello', '--ignore-case', '--path', 'src/Case.java')
        self.assertEqual([r['line'] for r in folded], [2, 4])
        _, invalid = self.cli('search', 'text', '[', '--regex', code=2)
        self.assertIn('TEXT_REGEX_INVALID', invalid['message'])
        _, rejected = self.cli('search', 'text', 'hello', '--context', '101', code=2)
        self.assertIn('TEXT_CONTEXT_BUDGET', rejected['message'])


    def test_queued_refresh_captures_when_admitted_and_auth_is_checked(self):
        self.cli('index', 'build')
        self.state('hang')
        blocking = self.cli_record('index', 'build', '--background')['task']
        self.wait_task(blocking)
        self.state('base')
        queued = self.cli_record('index', 'build', '--background')['task']
        self.state('edited')
        self.cli('task', 'cancel', blocking, raw=True)
        published = self.cli('task', 'watch', queued)[1]
        self.assertEqual(published['publication'], 'published')
        self.assertIn('你好', self.cli('source', 'greet', '--source-mode', 'archive', '--revision', published['revision'])[0][0]['text'])
        endpoint = self.home / 'endpoint.json'
        saved = endpoint.read_bytes()
        bad = json.loads(saved)
        bad['token'] = 'invalid'
        endpoint.write_text(json.dumps(bad))
        try:
            self.cli('daemon', 'status', code=1, raw=True)
        finally:
            endpoint.write_bytes(saved)
        second = subprocess.run([str(BIN / 'codeana-daemon'), '--home', str(self.home),
                                 '--dev-mock-fixtures', str(FIX / 'mock.json')],
                                capture_output=True, text=True, timeout=5)
        self.assertIn('DAEMON_ALREADY_RUNNING', second.stderr)
        self.state('hang')
        interrupted = self.cli_record('index', 'build', '--background')['task']
        self.wait_task(interrupted)
        self.stop(kill=True)
        self.start()
        self.assertEqual(self.task(interrupted)['terminal']['code'], 'DAEMON_RESTARTED')
        self.assertEqual(self.cli('overview')[1]['revision'], published['revision'])


    def test_queue_limit(self):
        self.state('hang')
        tasks = []
        try:
            for i in range(8):
                tasks.append(self.cli_record('index', 'build', '--background',
                                                 '--request-id', f'queue-{i}')['task'])
            self.wait_task(tasks[0])
            self.assertIn('QUEUE_BUDGET', self.cli('index', 'build', '--background',
                                                    '--request-id', 'queue-overflow', code=1, raw=True))
        finally:
            for task_id in tasks:
                self.cli('task', 'cancel', task_id, raw=True)


    def test_watch_reconnect_after_client_disconnect(self):
        self.state('hang')
        task_id = self.cli_record('index', 'build', '--background')['task']
        self.wait_task(task_id)
        watcher = subprocess.Popen([str(BIN / 'codeana-cli'), '--home', str(self.home),
                                    'task', 'watch', task_id],
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            self.assertIsNone(watcher.poll())
            resume_after = self.task(task_id)['last_seq']
        finally:
            watcher.terminate()
            watcher.communicate(timeout=5)
        self.cli('task', 'cancel', task_id, raw=True)
        _, terminal = self.cli('task', 'watch', task_id, '--after-seq', resume_after, code=130)
        self.assertEqual(terminal['code'], 'CANCELLED')
        self.assertEqual(self.task(task_id)['state'], 'terminal')
        self.assertIn('EVENT_CURSOR_AHEAD', self.cli('task', 'watch', task_id,
                         '--after-seq', self.task(task_id)['last_seq'] + 1, code=1, raw=True))


    def assert_cancel_publication(self, point, published, timeout=False):
        old = self.cli('index', 'build')[1]['revision']
        self.stop()
        self.state('edited')
        self.start('pause:' + point)
        argv = ['index', 'build', '--background'] + (['--timeout', '4'] if timeout else [])
        task = self.cli_record(*argv)['task']
        until = time.monotonic() + 8
        while not (self.home / 'test-fault-reached').exists():
            self.assertLess(time.monotonic(), until, self.daemon_log())
            time.sleep(.02)
        if timeout:
            log = self.home / 'logs/daemon.jsonl'

            def expired():
                return any(b'"event":"task_deadline"' in line and task.encode() in line
                           for line in log.read_bytes().splitlines())

            self.wait_until(expired, 'index deadline fired while storage was paused')
        else:
            self.cli('task', 'cancel', task, raw=True)
        # An active storage operation cannot outlive its saved task terminal.
        self.assertNotEqual(self.task(task)['state'], 'terminal')
        (self.home / 'test-fault-release').write_text('release')
        status = self.wait_task(task, 'terminal')['terminal']
        head = self.cli('overview')[1]['revision']
        if published:
            self.assertNotEqual(head, old)
            self.assertEqual((status['publication'], status['revision']), ('published', head))
            self.assertRegex(status['manifest'], r'^[0-9a-f]{64}$')
        else:
            self.assertEqual(head, old)
            self.assertEqual(status['code'], 'TIMEOUT' if timeout else 'CANCELLED')
            self.assertIsNone(status.get('manifest'))
        self.stop()
        self.start()
        self.assertEqual(self.task(task)['terminal'], status)
        self.assertEqual(self.cli('overview')[1]['revision'], head)

    @debug_fault_test
    def test_cancel_before_commit_retains_head(self):
        self.assert_cancel_publication('before_graph_commit', False)

    @debug_fault_test
    def test_timeout_before_commit_retains_head(self):
        self.assert_cancel_publication('before_apply', False, timeout=True)

    @debug_fault_test
    def test_cancel_during_commit_reports_publication(self):
        self.assert_cancel_publication('graph_commit_admitted', True)

    @debug_fault_test
    def test_cancel_after_commit_reports_publication(self):
        self.assert_cancel_publication('graph_committed', True)

    @debug_fault_test
    def test_duplicate_can_cancel_a_capture_before_first_submit_returns(self):
        old = self.cli('index', 'build')[1]['revision']
        self.stop()
        self.state('edited')
        self.start('pause:before_capture')
        process = subprocess.Popen([str(BIN / 'codeana-cli'), '--home', str(self.home), '--project', str(self.project),
                                    'index', 'build', '--background', '--request-id', 'capturing', '--json', '--detail'], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            until = time.monotonic() + 8
            while not (self.home / 'test-fault-reached').exists():
                self.assertLess(time.monotonic(), until, self.daemon_log())
                time.sleep(.02)
            duplicate = self.cli_record('index', 'build', '--background', '--request-id', 'capturing')['task']
            self.cli('task', 'cancel', duplicate, raw=True)
            (self.home / 'test-fault-release').write_text('release')
            out, err = process.communicate(timeout=10)
            self.assertEqual(process.returncode, 0, err)
            self.assertEqual(json.loads(out)['data']['records'][0]['task'], duplicate)
            self.assertEqual(self.wait_task(duplicate, 'terminal')['terminal']['code'], 'CANCELLED')
            self.assertEqual(self.cli('overview')[1]['revision'], old)
        finally:
            if process.poll() is None:
                process.kill(); process.communicate()

    def test_cancel_without_catalog(self):
        self.state('hang')
        task = self.cli_record('index', 'build', '--background')['task']
        self.wait_task(task)
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
            db.execute('PRAGMA locking_mode=EXCLUSIVE')
            db.execute('BEGIN EXCLUSIVE')
            # Keep the catalog locked until the RPC returns. No status read is possible.
            receipt = self.cli_record('task', 'cancel', task, timeout=4)
            self.assertEqual(receipt, {'task_id': task, 'disposition': 'signal_sent'})
        self.assertEqual(self.wait_task(task, 'terminal')['terminal']['code'], 'CANCELLED')
        repeat = self.cli_record('task', 'cancel', task)
        self.assertEqual(repeat['disposition'], 'not_active')
        self.assertEqual(repeat['status']['state'], 'terminal')
        for action in ('status', 'cancel'):
            response = subprocess.run([BIN/'codeana-cli', '--home', self.home, 'task', action, task],
                                      capture_output=True, text=True, check=True, timeout=5)
            self.assertIn('task-error: CANCELLED', response.stdout)
        self.assertIn('TASK_NOT_FOUND', self.cli('task', 'cancel', 'missing', code=1, raw=True))

    def test_retry_before_git(self):
        import shutil
        from unittest.mock import patch
        self.stop()
        subprocess.run(['git', 'init', '--quiet', self.project], check=True)
        reject = self.root / 'reject'
        marker = self.root / 'identity'
        git = self.root / 'git'
        git.write_text(f"""#!/bin/sh
case "$*" in
 *--git-common-dir*) if [ -e "{reject}" ]; then touch "{marker}"; exit 1; fi ;;
esac
exec "{shutil.which('git')}" "$@"
""")
        git.chmod(0o700)
        with patch.dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ['PATH']):
            self.start()
        request = ['index', 'build', '--background', '--request-id', 'retry-before-git']
        task = self.cli_record(*request)['task']
        self.wait_task(task, 'terminal')
        reject.touch()
        self.assertEqual(self.cli_record(*request)['task'], task)
        self.assertIn('REQUEST_ID_CONFLICT', self.cli(*request, '--full', raw=True, code=1))
        self.assertFalse(marker.exists())
        self.assertIn('GIT_IDENTITY_FAILED', self.cli('index', 'build', raw=True, code=1))
        self.assertTrue(marker.exists())
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db:
            self.assertEqual(db.execute('SELECT count(*) FROM tasks').fetchone(), (1,))

    def test_concurrent_idempotent_submit_registers_once(self):
        from concurrent.futures import ThreadPoolExecutor
        self.state('hang')
        def submit(_):
            return self.cli_record('index', 'build', '--background', '--request-id', 'concurrent-repeat')['task']
        with ThreadPoolExecutor(max_workers=6) as pool:
            tasks = list(pool.map(submit, range(6)))
        self.assertEqual(len(set(tasks)), 1)
        with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db, db:
            self.assertEqual(db.execute("SELECT count(*) FROM tasks WHERE request_id='concurrent-repeat'").fetchone()[0], 1)
        self.cli('task', 'cancel', tasks[0], raw=True)
        self.wait_task(tasks[0], 'terminal')
        self.state('base')
        self.assertEqual(self.cli('index', 'build')[1]['publication'], 'published')

    def test_analysis_saturation_preserves_query_and_idempotency(self):
        old = self.cli('index', 'build')[1]['revision']
        self.stop()
        (self.home / 'config.toml').write_text('schema_version=1\nkind="user"\n[limits]\nmax_workers=1\nmax_query_tasks=1\n')
        self.start()
        self.state('hang')
        tasks = []
        try:
            for i in range(8):
                tasks.append(self.cli_record('index', 'build', '--background', '--request-id', f'saturated-{i}')['task'])
            self.wait_task(tasks[0])
            retry = self.cli_record('index', 'build', '--background', '--request-id', 'saturated-0')['task']
            self.assertEqual(retry, tasks[0])
            conflict = self.cli('index', 'build', '--background', '--request-id', 'saturated-0', '--full', code=1, raw=True)
            self.assertIn('REQUEST_ID_CONFLICT', conflict)
            self.assertEqual(self.cli('overview', '--revision', old, '--timeout', '2')[1]['revision'], old)
            self.assertIn('QUEUE_BUDGET', self.cli('index', 'build', '--background', '--request-id', 'rejected', code=1, raw=True))
            with contextlib.closing(sqlite3.connect(self.home / 'catalog.db')) as db, db:
                self.assertEqual(db.execute("SELECT count(*) FROM tasks WHERE request_id='rejected'").fetchone()[0], 0)
        finally:
            for task in tasks:
                self.cli('task', 'cancel', task, raw=True)

    @debug_fault_test
    def test_staging_crash(self):
        self.assert_crash_boundary('before_apply', False)


    @debug_fault_test
    def test_graph_transaction_crash(self):
        self.assert_crash_boundary('before_graph_commit', False, kill=True)


    @debug_fault_test
    def test_commit_intent_crash(self):
        self.assert_crash_boundary('before_catalog_confirmation', True)

    @debug_fault_test
    def test_graph_commit_crash(self):
        self.assert_crash_boundary('graph_committed', True)


    @debug_fault_test
    def test_report_write_failure_after_publication(self):
        old = self.cli('index', 'build')[1]['revision']
        self.stop()
        self.state('edited')
        self.start('error:report_write')
        _, terminal = self.cli('index', 'build', code=1)
        self.assertEqual((terminal['publication'], terminal['code'], terminal['report']),
                         ('published', 'REPORT_WRITE_FAILED', 'pending'))
        self.assertNotEqual(terminal['revision'], old)
        self.assertEqual(self.cli('overview')[1]['revision'], terminal['revision'])
        self.assertRegex(terminal['manifest'], r'^[0-9a-f]{64}$')

    @debug_fault_test
    def test_post_commit_error_recovers_capture_identity(self):
        baseline = self.cli('index', 'build')[1]
        self.stop()
        self.state('edited')
        self.start('error:graph_committed')
        records, terminal = self.cli('index', 'build', '--full', code=1)
        self.assertFalse(records)
        self.assertEqual(terminal['publication'], 'published')
        self.assertEqual(terminal['code'], 'POST_PUBLICATION_INTERRUPTED')
        self.assertEqual(terminal['execution'], 'failed')
        self.assertEqual({terminal[field] for field in ('assessment', 'gate', 'report')}, {'unknown'})
        self.assertNotEqual(terminal['revision'], baseline['revision'])
        self.assertNotEqual(terminal['manifest'], baseline['manifest'])
        self.assertRegex(terminal['manifest'], r'^[0-9a-f]{64}$')
        self.assertIn('post_publication_interruption', terminal['evidence']['reasons'])
        self.assertEqual(self.cli('overview', '--revision', terminal['revision'])[1]['revision'],
                         terminal['revision'])



def load_tests(loader, tests, pattern):
    return unittest.TestSuite(GraphProduct(name) for name in loader.getTestCaseNames(GraphProduct))

if __name__=='__main__':unittest.main()
