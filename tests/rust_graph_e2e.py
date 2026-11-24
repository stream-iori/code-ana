#!/usr/bin/env python3
"""JDK-free product checks for the typed Anatomist graph contract."""
import contextlib,hashlib,json,os,sqlite3,subprocess,time,unittest
from product_support import BIN,FIX
import product_support
from graph_product_support import canonical_graph

class GraphProduct(product_support.MockProductHarness):
    canonical=canonical_graph
    def test_typed_graph_delta_history_and_pagination(self):
        first=self.cli('index')[1]['revision'];before=self.canonical(first)
        with contextlib.closing(sqlite3.connect(self.home/'revisions'/first/'facts.db')) as db:
            self.assertEqual(db.execute('SELECT count(*) FROM call_sites').fetchone()[0],2)
            self.assertEqual(db.execute('SELECT count(*) FROM call_site_targets').fetchone()[0],2)
        self.assertTrue(self.cli('structure','app')[0]);self.assertTrue(self.cli('annotations','app')[0])
        archived=self.cli('snapshot','before','--kind','analysis')[1]['revision']
        self.state('edited');delta=self.cli('index')[1]['revision'];changed=self.canonical(delta)
        full=self.cli('index','--full')[1]['revision'];self.assertEqual(changed,self.canonical(full));self.assertEqual(before,self.canonical(archived))
        self.cli('snapshot','after','--kind','analysis');self.assertTrue(self.cli('diff','--base','before','--target','after')[0])
        self.assertTrue(self.cli('calls','main')[0])
    def test_business_annotations_are_removed(self):
        self.assertNotIn('annotate', self.cli('--help', raw=True).split())
        self.cli('annotate', code=2, raw=True)
        self.cli('index', '--text', 'obsolete note', code=2, raw=True)
        revision = self.cli('index')[1]['revision']
        self.assertFalse((self.home / 'annotations.db').exists())
        with sqlite3.connect(self.home / 'revisions' / revision / 'facts.db') as db:
            self.assertEqual(db.execute('PRAGMA user_version').fetchone()[0], 18)
            self.assertEqual(db.execute("SELECT name FROM sqlite_schema WHERE name LIKE '%semantic_annotations%'").fetchall(), [])
        self.assertTrue(self.cli('annotations', 'app')[0])

    def test_worker_errors_cancel_and_idempotency(self):
        good = self.cli('index')[1]['revision']
        for state in ['crash', 'wrong-sequence', 'bad-checksum', 'missing-end', 'oversize']:
            with self.subTest(state=state):
                self.state(state)
                self.cli('index', code=1)
                self.assertEqual(self.cli('overview')[1]['revision'], good)
        self.state('hang')
        self.cli('index', '--deadline-seconds', '1', code=124)
        task_id = self.cli_record('index', '--background')['task']
        self.wait_task(task_id)
        self.cli('task', 'cancel', task_id, raw=True)
        self.cli('task', 'watch', task_id, code=130)
        self.state('partial')
        self.cli('index', '--strict', code=3)
        self.assertEqual(self.cli('overview')[1]['revision'], good)
        self.state('advice')
        advice = self.cli('index', code=1, raw=True)
        self.assertIn('BUILD_INPUT_REQUIRED', advice)
        self.assertEqual(self.cli('overview')[1]['revision'], good)
        self.state('replan')
        self.assertEqual(self.cli('index')[0][0]['mode'], 'full')
        self.state('base')
        first = self.cli('index', '--request-id', 'repeat')[1]
        second = self.cli('index', '--request-id', 'repeat')[1]
        self.assertEqual(first['revision'], second['revision'])
        self.cli('index', '--request-id', 'repeat', '--full', code=1)

    def test_unit_scope_failure_preserves_the_published_head_and_history(self):
        revision = self.cli('index')[1]['revision']
        expected = self.canonical(revision)
        for state in ['foreign-owner', 'foreign-row']:
            with self.subTest(state=state):
                self.state(state)
                _, failure = self.cli('index', code=1)
                self.assertEqual(failure['code'], 'ANALYSIS_UNIT_SCOPE')
                self.assertEqual(self.cli('overview')[1]['revision'], revision)
                self.assertEqual(self.canonical(revision), expected)
        self.state('base')
        self.assertTrue(self.cli('index')[1]['revision'])

    def test_historical_text_search_is_independent_of_active_workspace(self):
        revision = self.cli('index')[1]['revision']
        snapshot_revision = self.cli('snapshot', 'before', '--kind', 'analysis')[1]['revision']
        args = ['search-text', 'hello', '--path', 'src/App.java']
        frozen, terminal = self.cli(*args, '--revision', revision)
        self.assertTrue(frozen)
        self.assertEqual(terminal['revision'], revision)
        config = self.project / '.code-ana/config.toml'
        original_config = config.read_bytes()
        config.write_text('[invalid TOML\n')
        (self.project / 'src/App.java').write_text('active workspace changed\n')
        self.cli(*args, '--revision', revision, code=1)
        historical, terminal = self.cli(*args, '--revision', 'snapshot:before')
        self.assertEqual(historical, frozen)
        self.assertEqual(terminal['revision'], snapshot_revision)
        config.unlink()  # missing current configuration uses user/default execution limits
        for selector, expected_revision in ((revision, revision), ('snapshot:before', snapshot_revision)):
            rows, terminal = self.cli(*args, '--revision', selector)
            self.assertEqual(rows, frozen)
            self.assertEqual(terminal['revision'], expected_revision)
        self.cli(*args, code=1)
        config.write_bytes(original_config)
        rows, _ = self.cli('search-text', 'active workspace changed', '--path', 'src/App.java')
        self.assertEqual([row['text'] for row in rows], ['active workspace changed'])

    def test_text_discovery_shares_budget_and_stops_before_source_reads(self):
        config = self.project / '.code-ana/config.toml'
        config.write_text(config.read_text() + '\n[resources.query]\nmax_work=1\n')
        rows, terminal = self.cli('search-text', 'hello')
        self.assertEqual(rows, [])
        self.assertEqual(terminal['code'], 'COMPUTATION_LIMIT')
        self.assertFalse(terminal['evidence']['enumeration'])
        self.assertEqual(terminal['evidence']['resource_usage']['work'], 1)
        self.assertEqual(terminal['evidence']['resource_usage']['payload_bytes'], 0)
        self.cli('search-text', 'hello', '--strict', code=3)

    def test_query_budget_hot_reload_and_strict_results_do_not_reindex(self):
        revision = self.cli('index')[1]['revision']
        config = self.project / '.code-ana/config.toml'
        original = config.read_text()
        config.write_text(original + '\n[resources.query]\nmax_work=1\n')
        for strict, code in [(False, 0), (True, 3)]:
            args = ['search-code', 'Service'] + (['--strict'] if strict else [])
            _, terminal = self.cli(*args, code=code)
            self.assertEqual(terminal['code'], 'COMPUTATION_LIMIT')
            self.assertFalse(terminal['evidence']['enumeration'])
            self.assertIn('resource_usage', terminal['evidence'])
            self.assertEqual(terminal['evidence']['resource_usage']['work'], 1)
        config.write_text(original + '\n[resources.query]\nmax_work=4294967296\n')
        _, terminal = self.cli('search-code', 'Service')
        self.assertEqual(terminal['revision'], revision)
        self.assertNotIn('resource_usage', terminal['evidence'])

    def test_old_schema_requires_full_rebuild(self):
        first=self.cli('index')[1]['revision'];path=self.home/'revisions'/first/'facts.db'
        with sqlite3.connect(path) as db:db.execute('PRAGMA user_version=5')
        self.assertIn('GRAPH_SCHEMA_REBUILD_REQUIRED',self.cli('overview','--revision',first,code=1)[1]['message'])
        self.assertIn('GRAPH_SCHEMA_REBUILD_REQUIRED',self.cli('index',code=1)[1]['message'])
        second=self.cli('index','--full')[1]['revision'];self.assertNotEqual(first,second);self.canonical(second)

    def test_regex_case_path_context_and_frozen_pages(self):
        source = self.project / 'src/Case.java'
        original = 'before\r\nHello 中文😀\r\nafter\r\nHELLO second\r\nend\r\n'.encode()
        source.write_bytes(original)
        other = self.project / 'other/Case.java'
        other.parent.mkdir()
        other.write_text('Hello outside the selected path\n')
        argv = ['search-text', r'hello\b', '--regex', '--ignore-case', '--context', '1',
                '--path', 'src/Case.java', '--max-records', '1']
        records, terminal = self.cli(*argv)
        self.assertEqual(len(records), 1)
        self.assertTrue(terminal['cursor'])
        source.write_text('active bytes changed after the first page\n')
        while terminal['cursor']:
            page, terminal = self.cli(argv[0], '--cursor', terminal['cursor'])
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
        literal, _ = self.cli('search-text', 'hello', '--path', 'src/Case.java')
        self.assertEqual(literal, [])
        folded, _ = self.cli('search-text', 'hello', '--ignore-case', '--path', 'src/Case.java')
        self.assertEqual([r['line'] for r in folded], [2, 4])
        _, invalid = self.cli('search-text', '[', '--regex', code=2)
        self.assertIn('TEXT_REGEX_INVALID', invalid['message'])
        _, rejected = self.cli('search-text', 'hello', '--context', '101', code=2)
        self.assertIn('TEXT_CONTEXT_BUDGET', rejected['message'])


    def test_queued_refresh_captures_when_admitted_and_auth_is_checked(self):
        self.cli('index')
        self.state('hang')
        blocking = self.cli_record('index', '--background')['task']
        self.wait_task(blocking)
        self.state('base')
        queued = self.cli_record('index', '--background')['task']
        self.state('edited')
        self.cli('task', 'cancel', blocking, raw=True)
        published = self.cli('task', 'watch', queued)[1]
        self.assertEqual(published['publication'], 'published')
        self.assertIn('你好', self.cli('source', 'greet', '--revision', published['revision'])[0][0]['text'])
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
        interrupted = self.cli_record('index', '--background')['task']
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
                tasks.append(self.cli_record('index', '--background',
                                                 '--request-id', f'queue-{i}')['task'])
            self.wait_task(tasks[0])
            self.assertIn('QUEUE_BUDGET', self.cli('index', '--background',
                                                    '--request-id', 'queue-overflow', code=1, raw=True))
        finally:
            for task_id in tasks:
                self.cli('task', 'cancel', task_id, raw=True)


    def test_watch_reconnect_after_client_disconnect(self):
        self.state('hang')
        task_id = self.cli_record('index', '--background')['task']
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
        self.require_debug_faults()
        old = self.cli('index')[1]['revision']
        self.stop()
        self.state('edited')
        self.start('pause:' + point)
        argv = ['index', '--background'] + (['--deadline-seconds', '4'] if timeout else [])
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

    def test_cancel_before_commit_retains_head(self):
        self.assert_cancel_publication('candidate_synced', False)

    def test_timeout_before_commit_retains_head(self):
        self.assert_cancel_publication('candidate_synced', False, timeout=True)

    def test_cancel_during_commit_reports_publication(self):
        self.assert_cancel_publication('before_catalog_commit', True)

    def test_cancel_after_commit_reports_publication(self):
        self.assert_cancel_publication('catalog_committed', True)

    def test_duplicate_can_cancel_a_capture_before_first_submit_returns(self):
        self.require_debug_faults()
        old = self.cli('index')[1]['revision']
        self.stop()
        self.state('edited')
        self.start('pause:before_capture')
        process = subprocess.Popen([str(BIN / 'codeana-cli'), '--home', str(self.home), '--project', str(self.project),
                                    'index', '--background', '--request-id', 'capturing', '--format', 'json', '--detail'], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            until = time.monotonic() + 8
            while not (self.home / 'test-fault-reached').exists():
                self.assertLess(time.monotonic(), until, self.daemon_log())
                time.sleep(.02)
            duplicate = self.cli_record('index', '--background', '--request-id', 'capturing')['task']
            self.cli('task', 'cancel', duplicate, raw=True)
            (self.home / 'test-fault-release').write_text('release')
            out, err = process.communicate(timeout=10)
            self.assertEqual(process.returncode, 0, err)
            self.assertEqual(json.loads(out)['records'][0]['task'], duplicate)
            self.assertEqual(self.wait_task(duplicate, 'terminal')['terminal']['code'], 'CANCELLED')
            self.assertEqual(self.cli('overview')[1]['revision'], old)
        finally:
            if process.poll() is None:
                process.kill(); process.communicate()

    def test_concurrent_idempotent_submit_registers_once(self):
        from concurrent.futures import ThreadPoolExecutor
        self.state('hang')
        def submit(_):
            return self.cli_record('index', '--background', '--request-id', 'concurrent-repeat')['task']
        with ThreadPoolExecutor(max_workers=6) as pool:
            tasks = list(pool.map(submit, range(6)))
        self.assertEqual(len(set(tasks)), 1)
        with sqlite3.connect(self.home / 'catalog.db') as db:
            self.assertEqual(db.execute("SELECT count(*) FROM tasks WHERE request_id='concurrent-repeat'").fetchone()[0], 1)
        self.cli('task', 'cancel', tasks[0], raw=True)
        self.wait_task(tasks[0], 'terminal')
        self.state('base')
        self.assertEqual(self.cli('index')[1]['publication'], 'published')

    def test_analysis_saturation_preserves_query_and_idempotency(self):
        old = self.cli('index')[1]['revision']
        self.stop()
        (self.home / 'config.toml').write_text('schema_version=1\nkind="user"\n[limits]\nmax_workers=1\nmax_query_tasks=1\n')
        self.start()
        self.state('hang')
        tasks = []
        try:
            for i in range(8):
                tasks.append(self.cli_record('index', '--background', '--request-id', f'saturated-{i}')['task'])
            self.wait_task(tasks[0])
            retry = self.cli_record('index', '--background', '--request-id', 'saturated-0')['task']
            self.assertEqual(retry, tasks[0])
            conflict = self.cli('index', '--background', '--request-id', 'saturated-0', '--full', code=1, raw=True)
            self.assertIn('REQUEST_ID_CONFLICT', conflict)
            self.assertEqual(self.cli('overview', '--revision', old, '--deadline-seconds', '2')[1]['revision'], old)
            self.assertIn('QUEUE_BUDGET', self.cli('index', '--background', '--request-id', 'rejected', code=1, raw=True))
            with sqlite3.connect(self.home / 'catalog.db') as db:
                self.assertEqual(db.execute("SELECT count(*) FROM tasks WHERE request_id='rejected'").fetchone()[0], 0)
        finally:
            for task in tasks:
                self.cli('task', 'cancel', task, raw=True)

    def test_candidate_sync_crash(self):
        self.assert_crash_boundary('candidate_synced', False)


    def test_revision_rename_crash(self):
        self.assert_crash_boundary('revision_renamed', False)


    def test_catalog_commit_crash(self):
        self.assert_crash_boundary('catalog_committed', True)


    def test_report_write_failure_after_publication(self):
        self.require_debug_faults()
        old = self.cli('index')[1]['revision']
        self.stop()
        self.state('edited')
        self.start('error:report_write')
        _, terminal = self.cli('index', code=1)
        self.assertEqual((terminal['publication'], terminal['code'], terminal['report']),
                         ('published', 'REPORT_WRITE_FAILED', 'pending'))
        self.assertNotEqual(terminal['revision'], old)
        self.assertEqual(self.cli('overview')[1]['revision'], terminal['revision'])
        self.assertRegex(terminal['manifest'], r'^[0-9a-f]{64}$')

    def test_post_commit_error_recovers_capture_identity(self):
        self.require_debug_faults()
        baseline = self.cli('index')[1]
        self.stop()
        self.state('edited')
        self.start('error:catalog_committed')
        records, terminal = self.cli('index', '--full', code=1)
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
