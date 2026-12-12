"""Process fixtures shared by the current typed-graph product regressions.

Helpers have no test cases and never read the retired Fact JSON tables.
"""
import hashlib
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
BIN = pathlib.Path(os.environ.get('CODEANA_TEST_BIN', ROOT / 'target/debug'))
FIX = pathlib.Path(os.environ.get('CODEANA_TEST_FIXTURES', ROOT / 'tests/fixtures'))
JDK = pathlib.Path(os.environ.get('CODEANA_JAVA8_HOME',
    pathlib.Path.home() / '.sdkman/candidates/java/8.0.492-zulu')).resolve()
MAVEN = pathlib.Path(os.environ.get('CODEANA_TEST_MAVEN',
    shutil.which('mvn') or pathlib.Path.home() / '.sdkman/candidates/maven/current/bin/mvn')).resolve()


sys.path.insert(0, str(ROOT / 'scripts'))
from cli_response import decode_response
from active_graph import active_graph, active_revisions, revision_metadata


def debug_fault_test(method):
    """Declare the fault hook dependency for both discovery and direct runs."""
    enabled = BIN.resolve() == (ROOT / 'target/debug').resolve()
    test = unittest.skipUnless(enabled, 'fault points exist only in debug mock binary')(method)
    test.requires_debug_faults = True
    return test


class ProductHarness(unittest.TestCase):
    def record_time(self, phase, start):
        timings = getattr(self, 'timings', None)
        if timings is None:
            timings = self.timings = {}
        timings[phase] = timings.get(phase, 0) + (time.monotonic_ns() - start) / 1_000_000

    def preserve_failure(self, case_dir):
        case_dir.mkdir(parents=True, exist_ok=True)
        home = getattr(self, 'home', None)
        token = None
        if home is not None:
            try:
                token = json.loads((home/'endpoint.json').read_text()).get('token')
            except (OSError, ValueError):
                pass

        def redacted(value):
            text = value.decode(errors='replace') if isinstance(value, bytes) else value
            if token:
                text = text.replace(token, '<redacted>')
            text = re.sub(r'(?i)\bBearer [\w.+/=~-]+', 'Bearer <redacted>', text)
            return re.sub(r'(https?://)[^/@\s]+:[^/@\s]+@', r'\1<redacted>@', text)

        (case_dir/'cli.json').write_text(redacted(json.dumps(getattr(self, '_cli_evidence', []), indent=2)))
        if home is None:
            return
        for log in [self.root/'daemon.log', home/'daemon.log', *sorted((home/'logs').glob('daemon.jsonl*'))]:
            if log.is_file():
                name = f'{log.parent.name}-{log.name}'
                (case_dir/name).write_text(redacted(log.read_bytes()))
        logs = sorted(case_dir.glob('logs-daemon.jsonl*'))
        if logs:
            with (case_dir/'profile.json').open('w') as stream:
                subprocess.run([sys.executable, str(ROOT/'scripts/summarize-diagnostics.py'), *map(str, logs)],
                               stdout=stream, stderr=subprocess.DEVNULL, timeout=15, check=False)

    def cleanup(self):
        start = time.monotonic_ns()
        try:
            self.stop()
            removed = time.monotonic_ns()
            self.temp.cleanup()
            self.record_time('directory_cleanup', removed)
        finally:
            self.record_time('cleanup', start)


    def stop(self, kill=False):
        if self.daemon is not None:
            waiting = time.monotonic_ns()
            if self.daemon.poll() is None:
                self.daemon.kill() if kill else self.daemon.terminate()
            try:
                self.daemon.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.daemon.kill()
                self.daemon.wait(timeout=5)
            self.record_time('daemon_wait', waiting)
            self.daemon = None
        if self.log is not None:
            self.log.close()
            self.log = None


    def daemon_log(self):
        path = self.root / 'daemon.log'
        return path.read_text() if path.exists() else ''


    def cli(self, *args, code=0, raw=False, timeout=30, text=False):
        args = list(map(str, args))
        if not text and not any(flag in args for flag in ('--help', '-h', '--version', '-V', '--json', '--markdown')):
            at = args.index('--') if '--' in args else len(args)
            layout = ['--json']
            if args[0] != 'compare':
                layout.append('--detail')
            args[at:at] = layout
        project_args = [] if args[:2] == ['storage', 'recover'] or args[0] in ('task', 'daemon', 'hello') else ['--project', str(self.project)]
        command = [str(BIN / 'codeana-cli'), '--home', str(self.home), *project_args, *args]
        start = time.monotonic_ns()
        try:
            p = subprocess.run(command, capture_output=True, text=True, timeout=timeout)
        finally:
            self.record_time('index' if args[0] == 'index' else 'cli', start)
        if os.environ.get('CODEANA_TEST_FAILURE_EVIDENCE'):
            evidence = getattr(self, '_cli_evidence', [])[-19:]
            evidence.append(dict(argv=command, exit_code=p.returncode,
                                 stdout=p.stdout[-65536:], stderr=p.stderr[-65536:]))
            self._cli_evidence = evidence
        self.assertEqual(p.returncode, code,
                         f'args={args}\nstdout={p.stdout}\nstderr={p.stderr}\n{self.daemon_log()}')
        if raw:
            return p.stdout if code == 0 else p.stdout + p.stderr
        try:
            return decode_response(p.stdout)
        except json.JSONDecodeError:
            if code != 0:
                return [], {'message': p.stderr, 'code': p.returncode}
            self.fail(p.stdout + p.stderr)
    def cli_record(self, *args, **kwargs):
        records, _ = self.cli(*args, **kwargs)
        self.assertEqual(len(records), 1)
        return records[0]

    def assert_reclaimed(self, revision):
        self.cli('storage', 'gc', '--apply')
        self.assertNotIn(revision, active_revisions(self.home))


    def markdown(self, report):
        path = self.root / ('report-' + str(time.monotonic_ns()) + '.md')
        self.cli('report', 'show', report, '--markdown', '--export', path, raw=True)
        return path.read_text()


    def task(self, task_id):
        return self.cli_record('task', 'status', task_id)


    def wait_task(self, task_id, state='running'):
        until = time.monotonic() + 10
        while time.monotonic() < until:
            status = self.task(task_id)
            if status['state'] == state:
                return status
            time.sleep(.03)
        self.fail(f'task {task_id} did not reach {state}: {self.task(task_id)}')

    def wait_until(self, predicate, description, timeout=8):
        deadline = time.monotonic() + timeout
        while not predicate():
            if time.monotonic() >= deadline:
                reason = description() if callable(description) else description
                self.fail(f'{reason}\n{self.daemon_log()}')
            time.sleep(.03)

    def refresh_skipped(self, reason):
        log = self.home/'logs/daemon.jsonl'
        if not log.exists():
            return False
        for line in log.read_bytes().splitlines(keepends=True):
            if line.endswith(b'\n'):
                event = json.loads(line)
                if event['event'] == 'index_refresh_skipped' and event['data']['reason'] == reason:
                    return True
        return False



class MockProductHarness(ProductHarness):
    def setUp(self):
        start = time.monotonic_ns()
        self.temp = tempfile.TemporaryDirectory(prefix='codeana-e2e-')
        self.root = pathlib.Path(self.temp.name)
        self.home = self.root / 'home'
        self.project = self.root / 'project'
        shutil.copytree(FIX / 'java/base', self.project)
        self.daemon = None
        self.log = None
        self.addCleanup(self.cleanup)
        self.start()
        self.record_time('setup', start)


    def start(self, fault=None):
        if fault and not getattr(getattr(self, self._testMethodName), 'requires_debug_faults', False):
            self.fail('declare fault injection with @debug_fault_test')
        self.log = open(self.root / 'daemon.log', 'a')
        env = os.environ.copy()
        env.pop('CODEANA_TEST_FAULT', None)
        if fault:
            env['CODEANA_TEST_FAULT'] = fault
        self.daemon = subprocess.Popen(
            [str(BIN / 'codeana-daemon'), '--home', str(self.home),
             '--dev-mock-fixtures', str(FIX / 'mock.json')],
            stdout=self.log, stderr=self.log, env=env)
        until = time.monotonic() + 10
        while time.monotonic() < until:
            if self.daemon.poll() is not None:
                raise RuntimeError(self.daemon_log())
            if (self.home / 'endpoint.json').exists():
                p = subprocess.run(
                    [str(BIN / 'codeana-cli'), '--home', str(self.home), 'daemon', 'status'],
                    capture_output=True, timeout=3)
                if p.returncode == 0:
                    return
            time.sleep(.03)
        raise RuntimeError('daemon start timeout\n' + self.daemon_log())


    def state(self, name):
        origin = FIX / 'java' / name
        for p in origin.rglob('*'):
            if p.is_file():
                dest = self.project / p.relative_to(origin)
                dest.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(p, dest)


    def assert_crash_boundary(self, point, committed, kill=False):
        old = self.cli('index', 'build')[1]['revision']
        self.stop()
        self.state('edited')
        self.start(f'{"pause" if kill else "crash"}:{point}')
        task_id = self.cli_record('index', 'build', '--background')['task']
        if kill:
            self.wait_until((self.home/'test-fault-reached').exists, 'SQLite transaction reached kill point')
            self.assertTrue(active_graph(self.home).with_name('facts.db-journal').is_file())
            self.daemon.kill()
        self.assertEqual(self.daemon.wait(timeout=10), -9 if kill else 75, self.daemon_log())
        self.stop()
        self.start()
        head = self.cli('overview')[1]['revision']
        status = self.task(task_id)
        if committed:
            self.assertNotEqual(head, old)
            self.assertEqual(status['terminal']['publication'], 'published')
            self.assertEqual(status['terminal']['revision'], head)
            self.assertRegex(status['terminal']['manifest'], r'^[0-9a-f]{64}$')
            self.assertEqual(status['terminal']['execution'], 'failed')
            self.assertEqual(status['terminal']['assessment'], 'unknown')
            self.assertEqual(status['terminal']['gate'], 'unknown')
        else:
            self.assertEqual(head, old)
            self.assertEqual(status['terminal']['code'], 'DAEMON_RESTARTED')
            self.assertIsNone(status['terminal'].get('manifest'))
        self.assertFalse(list((self.home / 'candidates').iterdir()))
        self.assertFalse(list(self.home.glob('codeana-capture-*')))
        self.assertFalse(list(self.home.glob('analysis-index-*')))
        self.assertEqual(len(active_revisions(self.home)), 1)



class JavaProductHarness(ProductHarness):
    def setUp(self):
        start = time.monotonic_ns()
        self.temp=tempfile.TemporaryDirectory(prefix='codeana-java-e2e-')
        self.root=pathlib.Path(self.temp.name);self.home=self.root/'home';self.project=self.root/'project'
        self.daemon=None;self.log=None
        self.home.mkdir(mode=0o700)
        (self.home/'config.toml').write_text('schema_version=1\nkind="user"\n[limits]\nmax_workers=1\n[toolchains.java8]\nlanguage="java"\nhome='+json.dumps(str(JDK))+'\n')
        shutil.copytree(ROOT/'tests/fixtures/java-native/base',self.project)
        self.addCleanup(self.cleanup)
        self.log=open(self.root/'daemon.log','a')
        self.daemon=subprocess.Popen([str(BIN/'codeana-daemon'),'--home',str(self.home)],stdout=self.log,stderr=self.log)
        until=time.monotonic()+10
        while time.monotonic()<until:
            if self.daemon.poll() is not None:raise RuntimeError(self.daemon_log())
            if (self.home/'endpoint.json').exists():
                self.record_time('setup', start)
                return
            time.sleep(.03)
        raise RuntimeError('daemon start timeout')

    def select_java_toolchain(self, release):
        jdk = subprocess.check_output(
            [sys.executable, str(ROOT/'scripts/resolve-sdkman-java.py'), str(release)],
            text=True,
        ).strip()
        user = self.home/'config.toml'
        user.write_text(user.read_text() +
                        f'\n[toolchains.java{release}]\nlanguage="java"\nhome={json.dumps(jdk)}\n')
        # The daemon freezes user toolchains at startup.
        self.stop()
        self.log = open(self.root/'daemon.log', 'a')
        self.daemon = subprocess.Popen(
            [str(BIN/'codeana-daemon'), '--home', str(self.home)], stdout=self.log, stderr=self.log,
        )
        until = time.monotonic() + 10
        while time.monotonic() < until:
            probe = subprocess.run([str(BIN/'codeana-cli'), '--home', str(self.home), 'daemon', 'status'],
                                   capture_output=True)
            if probe.returncode == 0:
                return jdk
            time.sleep(.03)
        raise RuntimeError(self.daemon_log())

    def java_worker_pid(self):
        rows=subprocess.check_output(['ps','-axo','pid=,ppid=,comm='],text=True)
        workers=[int(fields[0]) for line in rows.splitlines() if (fields:=line.split(None,2)) and len(fields)==3 and int(fields[1])==self.daemon.pid and 'codeana-java-worker' in fields[2]]
        self.assertLessEqual(len(workers),1)
        return workers[0] if workers else None

    def assert_cancel_and_crash_preserve_head(self):
        import signal
        good=self.cli('index', 'build',timeout=150)[1]['revision']
        # Long enough to observe the real javac child, with no product fault hooks.
        source=self.project/'src/p/App.java'
        source.write_text('package p; class App {' + ''.join('int m%d(){return %d;}'%(i,i) for i in range(5000)) + '}')
        def processes():
            rows=subprocess.check_output(['ps','-axo','pid=,ppid=,stat=,comm='],text=True)
            return [line.split(None,3) for line in rows.splitlines() if line.strip()]
        for action in ('cancel','cancel_again','crash'):
            with self.subTest(action=action):
                task=self.cli_record('index', 'build','--full','--background')['task']
                until=time.monotonic()+90
                owned=[]
                while time.monotonic()<until:
                    rows=processes()
                    workers=[int(pid) for pid,ppid,stat,comm in rows if int(ppid)==self.daemon.pid and 'codeana-java-worker' in comm]
                    children=[int(pid) for pid,ppid,stat,comm in rows if int(ppid) in workers and comm.endswith('/java')]
                    if workers and children:
                        owned=workers+children
                        break
                    time.sleep(.02)
                self.assertTrue(owned,'javac child was not observed: '+self.daemon_log())
                if action.startswith('cancel'):
                    self.cli('task','cancel',task,raw=True)
                else:
                    os.kill(workers[0],signal.SIGKILL)
                self.cli('task','watch',task,code=130 if action.startswith('cancel') else 1,timeout=30)
                self.assertEqual(self.cli('overview')[1]['revision'],good)
                until=time.monotonic()+5
                while time.monotonic()<until:
                    alive=[int(pid) for pid,ppid,stat,comm in processes() if int(pid) in owned and not stat.startswith('Z')]
                    if not alive:break
                    time.sleep(.05)
                self.assertFalse(alive,'owned processes leaked')
