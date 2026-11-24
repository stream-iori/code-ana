"""Track processes owned by a gate attempt through timeout and restoration."""

from dataclasses import dataclass
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import time

from acceptance_support import atomic_json, sha256


RETRY_EXIT = 75
TEMP_ROOT = Path('/tmp').resolve()


@dataclass
class Process:
    pid: int
    parent: int
    group: int
    rss: int
    started: str
    command: str


def process_table():
    table = {}
    output = subprocess.check_output(
        ['/bin/ps', '-axww', '-o', 'pid=,ppid=,pgid=,rss=,stat=,lstart=,command='],
        text=True, errors='replace', env=dict(os.environ, LC_ALL='C'),
    )
    for line in output.splitlines():
        fields = line.split(None, 10)
        if len(fields) == 11 and not fields[4].startswith('Z'):
            pid, parent, group, rss = map(int, fields[:4])
            table[pid] = Process(pid, parent, group, rss, ' '.join(fields[5:10]), fields[10])
    return table


class Ownership:
    def __init__(self, directory):
        self.directory = directory
        self.journal = directory/'processes.json'
        saved = json.loads(self.journal.read_text()) if self.journal.exists() else {}
        self.work = Path(saved.get('work', directory/'work')).resolve()
        self.tracked = {int(pid): started for pid, started in saved.get('processes', {}).items()}
        self.leader = saved.get('leader')
        self.peak_rss_kib = saved.get('peak_rss_kib', 0)

    def prepare_workspace(self):
        # Indexing and Cargo fixtures need a location outside the repository.
        self.work = Path(tempfile.mkdtemp(prefix='codeana-gate-', dir=TEMP_ROOT))
        (self.work/'.gate-owner').write_text(str(self.directory.resolve()))
        self.save()

    def owns_workspace(self):
        marker = self.work/'.gate-owner'
        return (self.work.parent == TEMP_ROOT and self.work.name.startswith('codeana-gate-')
                and marker.is_file() and marker.read_text() == str(self.directory.resolve()))

    def finish_workspace(self, keep):
        if not self.owns_workspace():
            return
        if keep:
            shutil.move(self.work, self.directory/'work')
        else:
            shutil.rmtree(self.work)

    def observe(self, table):
        owned = {pid for pid, started in self.tracked.items()
                 if pid in table and table[pid].started == started}
        # A CLI-launched daemon has its own process group. Its exact test home
        # retains ownership even after the CLI or suite leader has exited.
        for row in table.values():
            executable, separator, home = row.command.partition(' --home ')
            if (separator and Path(executable).name == 'codeana-daemon'
                    and home.startswith(str(self.work) + '/')):
                owned.add(row.pid)
        while True:
            descendants = {row.pid for row in table.values()
                           if row.parent in owned or row.group in owned}
            if descendants <= owned:
                break
            owned.update(descendants)
        tracked = {pid: table[pid].started for pid in sorted(owned)}
        self.peak_rss_kib = max(self.peak_rss_kib, sum(table[pid].rss for pid in owned))
        if tracked != self.tracked:
            self.tracked = tracked
            self.save()
        return owned

    def save(self):
        atomic_json(self.journal, dict(leader=self.leader, processes=self.tracked,
                                       peak_rss_kib=self.peak_rss_kib, work=str(self.work)))

    def cleanup(self):
        survivors = self.observe(process_table())
        if survivors:
            for signum, grace in ((signal.SIGTERM, 3), (signal.SIGKILL, 2)):
                table = process_table()
                for pid in self.observe(table):
                    try:
                        os.kill(pid, signum)
                    except ProcessLookupError:
                        pass
                    except PermissionError:
                        # Report a still-live process to the owner of the stable paths.
                        continue
                until = time.monotonic() + grace
                while (survivors := self.observe(process_table())) and time.monotonic() < until:
                    time.sleep(.05)
                if not survivors:
                    break
        self.save()
        return sorted(survivors)


class Command:
    def __init__(self, args, directory, timeout, *, cwd, env):
        self.args = list(map(str, args))
        self.output = directory/'command.log'
        self.ownership = Ownership(directory)
        self.ownership.prepare_workspace()
        self.started = time.monotonic()
        self.deadline = self.started + timeout
        env = dict(env, TMPDIR=str(self.ownership.work),
                   CODEANA_TEST_TEMP_ROOT=str(self.ownership.work))
        env.pop('CODEANA_PORT', None)
        self.process = None
        self.error = None
        with self.output.open('wb') as stream:
            try:
                self.process = subprocess.Popen(self.args, cwd=cwd, env=env, stdout=stream,
                                                stderr=subprocess.STDOUT, start_new_session=True)
            except OSError as error:
                self.error = str(error)
        if self.process is not None:
            self.ownership.leader = self.process.pid
            table = process_table()
            root = table.get(self.process.pid)
            if root:
                self.ownership.tracked[root.pid] = root.started
            self.ownership.observe(table)
            self.ownership.save()

    def finished(self):
        return (self.process is None or self.process.poll() is not None
                or time.monotonic() >= self.deadline)

    def finish(self, interrupt=False):
        cause = self.error
        exit_code = None
        status = 'blocked' if cause else 'interrupted'
        if self.process is not None:
            exit_code = self.process.poll()
            if interrupt:
                cause = 'INTERRUPTED'
            elif exit_code is None:
                cause = 'TIMEOUT'
            elif exit_code == 0:
                status = 'passed'
            elif exit_code < 0:
                cause = 'SIGNAL'
            elif exit_code == RETRY_EXIT:
                cause = 'CHILD_INTERRUPTED'
            else:
                status = 'failed'
        if status == 'passed':
            # Allow a helper which is concurrently closing to disappear first.
            until = time.monotonic() + .5
            while self.ownership.observe(process_table()) and time.monotonic() < until:
                time.sleep(.05)
            if self.ownership.tracked:
                cause, status = 'LEAKED_TEST_PROCESSES', 'failed'
        survivors = self.ownership.cleanup()
        if self.process is not None:
            if self.process.poll() is None and self.process.pid not in survivors:
                self.process.kill()
            exit_code = self.process.poll() if survivors else self.process.wait()
        cleanup_error = None
        if not survivors:
            try:
                self.ownership.finish_workspace(keep=status != 'passed')
            except OSError as error:
                cleanup_error = str(error)
        result = dict(command=self.args, status=status if not survivors else 'blocked',
                      primary_status=status,
                      exit_code=exit_code, error=cause, surviving_processes=survivors,
                      seconds=round(time.monotonic() - self.started, 3),
                      peak_rss_kib=self.ownership.peak_rss_kib,
                      log=str(self.output), log_sha256=sha256(self.output))
        if cleanup_error:
            result.update(status='blocked', cleanup_error=cleanup_error)
        return result
