#!/usr/bin/env python3
"""Opt-in Native Java stability exercises using repository-owned inputs."""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import time

from acceptance_support import atomic_json, sha256
from gate_shards import read_json, require
from gates.runtime import STAGE_JOURNAL, require_inactive_runtime, sdk_files, stable_path_lock
from product_support import BIN, JavaProductHarness


DURATIONS = {'stability': 135, 'stress': 300, 'soak': 7200}
REFRESH_INTERVAL = 41
BINARIES = ('codeana-cli', 'codeana-daemon', 'codeana-java-worker')


def runtime_hashes():
    sdk = BIN.resolve().parent/'lib/java'
    files = sdk_files(sdk/'native')
    hashes = {str(path.relative_to(sdk)): sha256(path) for path in files}
    require(all(hashes[name] == digest for name, digest in read_json(files[0])['files'].items()),
            'installed Java SDK differs from manifest')
    return dict(binaries={name: sha256(BIN/name) for name in BINARIES}, sdk=hashes)


def file_descriptors(pid):
    proc = Path('/proc')/str(pid)/'fd'
    if proc.exists():
        return len(list(proc.iterdir()))
    result = subprocess.check_output(['lsof', '-nP', '-p', str(pid), '-Ff'], text=True, timeout=10)
    return sum(row.startswith('f') and row[1:].isdigit() for row in result.splitlines())


def exercise(harness, summary):
    cli = harness.cli
    old = cli('overview')[1]['revision']
    task = harness.cli_record('index', 'build', '--full', '--background')['task']
    if summary['iterations'] % 5 == 3:
        cli('task', 'cancel', task)
        cli('task', 'watch', task, code=130, timeout=40)
        harness.assertEqual(old, cli('overview')[1]['revision'])
        summary['cancellations'] += 1
    else:
        published = cli('task', 'watch', task, timeout=120)[1]['revision']
        harness.assertEqual(published, cli('overview')[1]['revision'])
    cli('search', 'text', 'class', '--source-mode', 'archive')
    gc = harness.cli_record('storage', 'gc', '--apply')
    harness.assertFalse(gc['blob_gc_skipped'])


def check_databases(home):
    graphs = list(home.glob('projects/*/facts.db'))
    require(graphs, 'missing graph after shutdown')
    catalog = home/'catalog.db'
    for path in [catalog, *graphs]:
        with closing(sqlite3.connect(path.as_uri() + '?mode=ro', uri=True)) as db:
            require(db.execute('PRAGMA quick_check').fetchall() == [('ok',)], f'corrupt database: {path}')
            if path == catalog:
                require(not db.execute('SELECT 1 FROM tasks WHERE finished IS NULL LIMIT 1').fetchone(),
                        'unfinished tasks after shutdown')


def sample(harness, output, summary):
    user = harness.home/'config.toml'
    user.write_text(user.read_text().replace('max_workers=1',
        'max_workers=1\nmax_worker_processes=2\nmax_task_rss_bytes=4294967296') +
        '\n[[daemon.index_refresh]]\nproject=' + json.dumps(str(harness.project)) +
        f'\ninterval_seconds={REFRESH_INTERVAL}\n')
    harness.select_java_toolchain(17)  # Restart with the new settings. Fixture target stays Java 8.
    refresh = time.monotonic() + REFRESH_INTERVAL
    harness.cli('index', 'build', timeout=120)
    previous = harness.java_worker_pid()
    started = time.monotonic()
    deadline = started + summary['duration_seconds']
    initial = file_descriptors(harness.daemon.pid)
    summary.update(initial_fd=initial, peak_fd=initial)
    with (output/'samples.jsonl').open('x') as log:
        while (tick := time.monotonic()) < deadline:
            # Leave the periodic refresh an idle window even during continuous full builds.
            if summary['mode'] == 'stress' and tick >= refresh - 3:
                time.sleep(max(0, min(deadline, refresh + 2) - tick))
                refresh += REFRESH_INTERVAL
                continue
            exercise(harness, summary)
            pid = harness.java_worker_pid()
            if pid and pid == previous:
                summary['reuse'] += 1
            previous = pid
            fd = file_descriptors(harness.daemon.pid)
            summary.update(iterations=summary['iterations'] + 1, elapsed=round(time.monotonic()-started, 2),
                           last_fd=fd, peak_fd=max(fd, summary['peak_fd']), worker_pid=pid)
            print(json.dumps(summary), file=log, flush=True)
            time.sleep(max(0, min(deadline, tick + summary['interval_seconds']) - time.monotonic()))
    summary['elapsed'] = round(time.monotonic() - started, 2)
    harness.stop()
    check_databases(harness.home)
    for path in (harness.home/'logs').glob('daemon*.jsonl'):
        with path.open() as log:
            summary['refreshes'] += sum('"index_refresh_submitted"' in row for row in log)
    if summary['duration_seconds'] >= 120:
        for key in ['refreshes', 'reuse', 'cancellations']:
            require(summary[key] > 0, f'no {key} observed')
        harness.assertLessEqual(summary['last_fd'], initial + 8)


def run(output, seconds, mode='custom'):
    output.mkdir(parents=True, exist_ok=False)
    harness = JavaProductHarness()
    summary = dict(status='running', mode=mode, duration_seconds=seconds,
                   interval_seconds=1 if mode == 'stress' else 12,
                   iterations=0, cancellations=0, reuse=0, refreshes=0)
    started = time.monotonic()
    try:
        with stable_path_lock():
            require(not STAGE_JOURNAL.exists(), 'development binaries are staged')
            require_inactive_runtime()
            require(os.environ.get('CODEANA_JAVA_BACKEND', 'native') == 'native', 'Native Java required')
            before = runtime_hashes()
            summary.update(before)
            try:
                harness.setUp()
                sample(harness, output, summary)
            finally:
                try:
                    if hasattr(harness, 'home') and (harness.home/'logs').exists():
                        shutil.copytree(harness.home/'logs', output/'logs')
                finally:
                    harness.doCleanups()
            require(runtime_hashes() == before, 'runtime or Java SDK changed during stability test')
        summary['status'] = 'passed'
    except BaseException as error:
        summary.update(status='failed', failure=str(error))
        raise
    finally:
        summary['seconds'] = round(time.monotonic() - started, 2)
        atomic_json(output/'receipt.json', summary)


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('output', type=Path)
    options = parser.add_mutually_exclusive_group()
    options.add_argument('--mode', choices=DURATIONS, default='soak')
    options.add_argument('--seconds', type=int)
    args = parser.parse_args()
    if args.seconds is not None and args.seconds < 1:
        parser.error('duration must be positive')
    run(args.output, args.seconds or DURATIONS[args.mode], 'custom' if args.seconds else args.mode)
