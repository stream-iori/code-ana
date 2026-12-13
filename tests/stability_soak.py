#!/usr/bin/env python3
"""Opt-in Native Java stability exercise. Only uses repository-owned fixture inputs."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import sqlite3
import subprocess
import time
from product_support import BIN, JavaProductHarness


def file_descriptors(pid):
    proc = Path('/proc')/str(pid)/'fd'
    if proc.exists():
        return len(list(proc.iterdir()))
    result = subprocess.check_output(['lsof','-nP','-p',str(pid),'-Ff'],text=True,timeout=10)
    return sum(row.startswith('f') and row[1:].isdigit() for row in result.splitlines())


def run(output, seconds):
    output.mkdir(parents=True,exist_ok=False)
    hashes = {binary:hashlib.sha256((BIN/binary).read_bytes()).hexdigest()
              for binary in ('codeana-cli','codeana-daemon','codeana-java-worker')}
    harness = JavaProductHarness()
    summary = dict(status='running',duration_seconds=seconds,binaries=hashes,iterations=0,
                   cancellations=0,reuse=0,refreshes=0)
    start = time.monotonic()
    try:
        harness.setUp()
        user = harness.home/'config.toml'
        user.write_text(user.read_text().replace('max_workers=1',
            'max_workers=1\nmax_worker_processes=2\nmax_task_rss_bytes=4294967296')+
            '\n[[daemon.index_refresh]]\nproject='+json.dumps(str(harness.project))+'\ninterval_seconds=41\n')
        harness.select_java_toolchain(17)  # Reload user settings. The fixture still targets Java 8.
        cli = harness.cli
        cli('index','build',timeout=120)
        previous = harness.java_worker_pid()
        start = time.monotonic()
        initial_fd = file_descriptors(harness.daemon.pid)
        peak_fd = initial_fd
        while time.monotonic()-start < seconds:
            tick = time.monotonic()
            cancel = summary['iterations']%5 == 3
            old = cli('overview')[1]['revision']
            task = harness.cli_record('index','build','--full','--background')['task']
            if cancel:
                cli('task','cancel',task)
                cli('task','watch',task,code=130,timeout=40)
                harness.assertEqual(old,cli('overview')[1]['revision'])
                summary['cancellations'] += 1
            else:
                published = cli('task','watch',task,timeout=120)[1]['revision']
                harness.assertEqual(published,cli('overview')[1]['revision'])
            cli('search','text','class','--source-mode','archive')
            gc = harness.cli_record('storage','gc','--apply')
            harness.assertFalse(gc['blob_gc_skipped'])
            pid = harness.java_worker_pid()
            if pid and pid == previous:
                summary['reuse'] += 1
            previous = pid
            fd = file_descriptors(harness.daemon.pid)
            peak_fd = max(fd,peak_fd)
            summary.update(iterations=summary['iterations']+1,elapsed=round(time.monotonic()-start,2),
                           initial_fd=initial_fd,last_fd=fd,peak_fd=peak_fd,worker_pid=pid)
            with (output/'samples.jsonl').open('a') as log:
                print(json.dumps(summary),file=log)
            time.sleep(max(0,min(12-(time.monotonic()-tick),seconds-(time.monotonic()-start))))
        harness.stop()
        with sqlite3.connect(harness.home/'catalog.db') as db:
            harness.assertEqual(db.execute('PRAGMA quick_check').fetchone(),('ok',))
            harness.assertEqual(db.execute('SELECT count(*) FROM tasks WHERE finished IS NULL').fetchone(),(0,))
        for graph in harness.home.glob('projects/*/facts.db'):
            with sqlite3.connect(graph) as db:
                harness.assertEqual(db.execute('PRAGMA quick_check').fetchone(),('ok',))
        summary['refreshes'] = sum('"index_refresh_submitted"' in row
            for log in (harness.home/'logs').glob('daemon*.jsonl') for row in log.open())
        if seconds >= 120:
            for key in ['refreshes','reuse','cancellations']:
                harness.assertGreater(summary[key],0)
            harness.assertLessEqual(summary['last_fd'],initial_fd+8)
        summary.update(status='passed',elapsed=round(time.monotonic()-start,2))
    except BaseException as error:
        summary.update(status='failed',failure=str(error),elapsed=round(time.monotonic()-start,2))
        raise
    finally:
        (output/'receipt.json').write_text(json.dumps(summary,indent=2)+'\n')
        try:
            if hasattr(harness,'home') and (harness.home/'logs').exists():
                shutil.copytree(harness.home/'logs',output/'logs')
        finally:
            harness.doCleanups()


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('output',type=Path)
    parser.add_argument('--seconds',type=int,default=7200)
    args = parser.parse_args()
    if args.seconds < 1:
        parser.error('duration must be positive')
    run(args.output,args.seconds)
