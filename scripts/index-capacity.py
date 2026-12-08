#!/usr/bin/env python3
"""Measure one real index on generated, dependency-free capacity fixtures."""

import argparse
from contextlib import contextmanager, closing
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import time

from active_graph import active_graph, revision_metadata
from cli_response import decode_response
from diagnostic_log import daemon_records

ROOT = Path(__file__).resolve().parents[1]
CASES = ('rust', 'python-single', 'python-worlds', 'typescript-single', 'typescript-references')


def load(name):
    spec = importlib.util.spec_from_file_location(name, ROOT / 'scripts' / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def write(path, content):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding='utf-8')


def json_file(path, value):
    write(path, json.dumps(value, indent=2, sort_keys=True) + '\n')


def run(command, **options):
    return subprocess.run(command, check=True, text=True, capture_output=True, timeout=300, **options).stdout


def entry(name, backend, root):
    return f'\n[[inputs.entries]]\nid="{name}"\nlanguage="{backend}"\nroot="{root}"\n'


def fixture(project, case, scale):
    project.mkdir()
    run(['git', 'init', '--quiet', str(project)])
    backend = case.split('-')[0]
    config = f'schema_version=1\nkind="project"\n[languages.{backend}]\nenabled=true\n'
    if backend == 'rust':
        config += '[scan]\nscopes=["MAIN", "TEST"]\n[inputs]\n' + entry('rust', 'rust', '.')
        rust_fixture(project, scale)
    elif backend == 'python':
        config += '[languages.python.discovery]\ninputs_manifest=".code-ana/python-inputs.json"\n'
        python_fixture(project, case, scale)
    else:
        config += '[languages.javascript]\nenabled=true\n[inputs]\n'
        config += typescript_fixture(project, case, scale)
    write(project / '.code-ana/config.toml', config)


def rust_fixture(project, scale):
    members = [f'crate{i}' for i in range(8)]
    write(project / 'Cargo.toml', '[workspace]\nresolver="2"\nmembers=' + json.dumps(members) + '\n')
    for i, member in enumerate(members):
        directory = project / member
        manifest = f'[package]\nname="{member}"\nversion="0.1.0"\nedition="2021"\n'
        if i:
            manifest += '[dependencies]\ncrate0={path="../crate0"}\n'
        write(directory / 'Cargo.toml', manifest)
        declarations = '#![no_std]\n'
        if not i:
            declarations += 'pub trait Metric { fn metric(&self) -> usize; }\n'
        declarations += ''.join(f'pub mod m{j};\n' for j in range(scale))
        if i == 1:
            declarations += '/// Representative trait-backed calculation.\npub fn rust_capacity_probe() -> usize { m0::calculate() }\n'
        declarations += '#[cfg(test)]\nmod tests { #[test] fn basic() { let _ = super::m0::calculate(); } }\n'
        write(directory / 'src/lib.rs', declarations)
        for j in range(scale):
            trait = 'crate::Metric' if not i else 'crate0::Metric'
            predecessor = f'crate::m{j-1}::calculate()' if j else '0'
            source = f'use {trait};\npub struct Item;\nimpl Metric for Item {{ fn metric(&self) -> usize {{ {j} }} }}\n'
            source += f'pub fn calculate() -> usize {{ Item.metric() + {predecessor} }}\n'
            source += ''.join(f'pub fn route{k}() -> usize {{ Item.metric() + calculate() }}\n' for k in range(8))
            write(directory / f'src/m{j}.rs', source)
    run(['cargo', 'generate-lockfile', '--offline'], cwd=project)


def python_fixture(project, case, scale):
    roots = [f'group{i}' for i in range(4)]
    for i, root in enumerate(roots):
        directory = project / root
        write(directory / f'stub{i}.pyi', 'def convert(x: int) -> int: ...\n')
        for j in range(scale * 2):
            name = f'p{i}_{j}'
            if j:
                source = f'from p{i}_{j-1} import calculate as previous\n'
                argument = 'previous()'
            else:
                source = f'from typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    from p{i}_1 import calculate\n'
                argument = '1'
            source += f'from stub{i} import convert\ndef calculate() -> int:\n    return convert({argument})\n'
            source += ''.join(f'def route{k}() -> int:\n    return calculate()\n' for k in range(8))
            if i == j == 0:
                source += 'def py_capacity_probe() -> int:\n    """Invoke the fixture calculation."""\n    return calculate()\n'
            write(directory / (name + '.py'), source)
    manifest = load('export-python-inputs').export(project, roots, [])
    if case == 'python-worlds':
        template = manifest['contexts'][0]
        manifest['contexts'] = [
            dict(template, id=f'world-{index}', roots=[root['id']])
            for index, root in enumerate(manifest['roots'])
        ]
    json_file(project / '.code-ana/python-inputs.json', manifest)


def typescript_fixture(project, case, scale):
    options = dict(noLib=True, types=[], module='ESNext', moduleResolution='bundler', allowJs=True)
    groups = [f'group{i}' for i in range(4)]
    for i, group in enumerate(groups):
        for j in range(scale):
            ts = 'export interface Item { value: number }\nexport interface Item { tag?: string }\n'
            ts += 'export function calculate(item: Item): number { return item.value; }\n'
            ts += ''.join(f'export function route{k}(): number {{ return calculate({{value:{k}}}); }}\n' for k in range(8))
            write(project / group / f'src/source{j}.ts', ts)
            js = f'import {{calculate}} from "./source{j}";\n'
            js += f'export function feature{j}() {{ return calculate({{value:{j}}}); }}\n'
            if i == j == 0:
                js += '/** Invoke the fixture calculation. */\nexport function tsCapacityProbe() { return feature0(); }\n'
            write(project / group / f'src/use{j}.js', js)
        write(project / group / 'src/exports.ts', 'export { calculate } from "./source0";\n')
    if case == 'typescript-single':
        json_file(project / 'tsconfig.json', dict(compilerOptions=options, include=['group*/src/*']))
        return entry('ts', 'typescript', '.')
    for i, group in enumerate(groups):
        config = dict(compilerOptions=dict(options, composite=True, declaration=True, rootDir='src', outDir='dist'),
                      include=['src/*'])
        if i:
            config['references'] = [dict(path='../group0')]
            write(project / group / 'src/shared.ts',
                  'import { calculate } from "../../group0/src/source0";\nexport const witness = calculate({value: 1});\n')
        json_file(project / group / 'tsconfig.json', config)
    write(project / 'group0/dist/source0.d.ts',
          'export interface Item { value: number; tag?: string; }\nexport declare function calculate(item: Item): number;\n')
    return ''.join(entry(group, 'typescript', group) for group in groups)


@contextmanager
def daemon(binaries, home, env, log):
    home.mkdir(mode=0o700)
    write(home / 'config.toml', 'schema_version=1\nkind="user"\n[limits]\nmax_workers=1\n')
    with log.open('wb') as stream:
        process = subprocess.Popen([binaries / 'codeana-daemon', '--home', home],
                                   env=env, stdout=stream, stderr=stream, start_new_session=True)
        try:
            endpoint = home / 'endpoint.json'
            until = time.monotonic() + 30
            while not endpoint.is_file():
                if process.poll() is not None or time.monotonic() >= until:
                    raise RuntimeError(f'daemon did not start, see {log}')
                time.sleep(.025)
            yield process.pid
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()


def index_command(binaries, project, home, *args):
    return [binaries / 'codeana-cli', '--home', home, '--project', project,
            'index', '--full', '--format', 'json', '--detail', '--deadline-seconds', '300', *args]


def index_result(stdout, code):
    _, result = decode_response(stdout)
    if code or result['publication'] != 'published':
        raise RuntimeError(f'index failed ({code}): {result}')
    return result


def monotonic_ns():
    # CPython's monotonic_ns uses mach_absolute_time on macOS. Worker and
    # daemon diagnostics use CLOCK_MONOTONIC, which has a different epoch.
    return time.clock_gettime_ns(time.CLOCK_MONOTONIC)


def collect(command, cwd, env, pid, home, evidence):
    monitor = load('java-performance-monitor-single-v2')
    intervals = {'candidate', 'graph_commit', 'request_end'}
    log_path = home / 'logs/daemon.jsonl'
    log_identity = None
    offset = 0
    with (evidence / 'index.json').open('w') as out, (evidence / 'index.stderr').open('w') as err, \
            (evidence / 'samples.ndjson').open('w') as journal:
        child = subprocess.Popen(command, cwd=cwd, env=env, stdout=out, stderr=err)
        started = monotonic_ns()
        next_rss = started
        next_disk = started
        try:
            while True:
                now = monotonic_ns()
                done = child.poll() is not None
                new = []
                if log_path.is_file():
                    with log_path.open('rb') as stream:
                        stat = os.fstat(stream.fileno())
                        identity = (stat.st_dev, stat.st_ino)
                        if identity != log_identity:
                            log_identity, offset = identity, 0
                        stream.seek(offset)
                        for line in stream:
                            if not line.endswith(b'\n'):
                                break
                            offset += len(line)
                            event = json.loads(line)
                            name = event.get('phase') or event['event']
                            end = event.get('end_ns') or 0
                            if name in intervals and end >= started:
                                new.append((name, end))
                sample = {}
                if now >= next_rss or done:
                    processes = monitor.processes()
                    rows = monitor.owned_processes(processes, pid)
                    roles = {'daemon': 0, 'worker': 0, 'cli': 0}
                    sample['worker_rss'] = {}
                    for row in rows:
                        if row['pid'] == pid:
                            roles['daemon'] += row['rss_bytes']
                        else:
                            roles['worker'] += row['rss_bytes']
                            sample['worker_rss'][row['pid']] = row['rss_bytes']
                    roles['cli'] = next((row['rss_bytes'] for row in processes if row['pid'] == child.pid), 0)
                    sample['rss'] = roles
                    next_rss = now + 500_000_000
                if now >= next_disk or new or done:
                    sample['disk'] = monitor.disk_usage([home])
                    if new:
                        sample['boundaries_observed'] = new
                    next_disk = now + 1_000_000_000
                if sample:
                    sample['monotonic_ns'] = now
                    journal.write(json.dumps(sample) + '\n')
                    journal.flush()
                if done:
                    return started, now, child.returncode
                if now - started > 315_000_000_000:
                    raise TimeoutError('index command exceeded its protection deadline')
                time.sleep(.05)
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()


def validate(home, result, case):
    path = active_graph(home, result['revision'])
    units = revision_metadata(home, result['revision'])['unit_ownership']['units']
    expected_units = 4 if case == 'typescript-references' else 1
    expected_worlds = 4 if case == 'python-worlds' else 1
    if len(units) != expected_units:
        raise ValueError(f'unexpected unit count: {len(units)}, expected {expected_units}')
    graph = load('java-graph-storage-acceptance').graph(path)
    with closing(sqlite3.connect(path.resolve().as_uri() + '?mode=ro', uri=True)) as db:
        if db.execute('PRAGMA integrity_check').fetchone() != ('ok',) or db.execute('PRAGMA foreign_key_check').fetchone():
            raise ValueError('graph integrity check failed')
        probe = {'rust': 'rust_capacity_probe', 'python': 'py_capacity_probe',
                 'typescript': 'tsCapacityProbe'}[case.split('-')[0]]
        sites = db.execute('SELECT COUNT(*) FROM call_sites c JOIN call_site_owners o USING(owner_pk) '
                           'JOIN call_site_targets t ON c.site_pk=t.call_site_pk JOIN nodes n ON n.id=o.caller_id '
                           'WHERE n.label=? AND t.target_id IS NOT NULL', (probe,)).fetchone()[0]
        if not sites:
            raise ValueError(f'missing internal call from {probe}')
        worlds = db.execute('SELECT DISTINCT world FROM nodes WHERE label LIKE ?',
                            ('calculate',)).fetchall()
        scopes = [scope for scope, in db.execute('SELECT DISTINCT scope FROM nodes ORDER BY scope')]
        if case == 'rust' and 'TEST' not in scopes:
            raise ValueError(f'missing TEST graph scope: {scopes}')
        if case.startswith('python') and len(worlds) != expected_worlds:
            raise ValueError(f'unexpected Python worlds: {worlds}')
        for table in ('comments', 'comment_links', 'rust_source_states', 'rust_analysis_dependencies'):
            rows = [list(row) for row in db.execute(f'SELECT * FROM {table}')]
            normalized = sorted(json.dumps(row, sort_keys=True, default=encode_graph_blob) for row in rows)
            graph[table] = dict(count=len(rows), sha256=hashlib.sha256('\n'.join(normalized).encode()).hexdigest())
    return dict(units=len(units), scopes=scopes, populated_worlds=sorted(world for world, in worlds),
                probe_targets=sites, graph_bytes=path.stat().st_size,
                graph=graph)


def encode_graph_blob(value):
    if isinstance(value, bytes):
        return {'hex': value.hex()}
    raise TypeError(f'unsupported graph value: {type(value)}')


def identities(paths):
    return {str(path): hashlib.sha256(path.read_bytes()).hexdigest() for path in sorted(paths)}


def summarize(home, evidence, started, finished):
    samples = [json.loads(line) for line in (evidence / 'samples.ndjson').read_text().splitlines()]
    rss = [sample for sample in samples if 'rss' in sample]
    disk = [sample['disk'] for sample in samples if 'disk' in sample]
    peak = max(rss, key=lambda sample: sum(sample['rss'].values()))
    until = time.monotonic() + .5
    while True:
        diagnostics = list(daemon_records(home))
        terminals = [event for event in diagnostics if event['event'] == 'request_end'
                     and event.get('operation') == 'index' and event.get('end_ns') is not None]
        clock_aligned = any(started <= event['end_ns'] <= finished for event in terminals)
        if clock_aligned or time.monotonic() >= until:
            break
        time.sleep(.025)
    phases = [event for event in diagnostics if event.get('phase')
              and event.get('start_ns') is not None and event.get('end_ns') is not None]
    phases_at_peak = sorted({event['phase'] for event in phases
                             if event['start_ns'] <= peak['monotonic_ns'] <= event['end_ns']})
    attempts = {event['data']['attempt']: event for event in diagnostics
                if event['event'] == 'worker_attempt' and event.get('data', {}).get('attempt')}
    workers = []
    for path in sorted((evidence / 'timings').glob('worker-*.json')):
        diagnostics = json.loads(path.read_text())
        checkpoints = sorted(diagnostics.get('checkpoints', []), key=lambda point: point['monotonic_ns'])
        attempt = next((item for name, item in attempts.items() if f'-{name}-' in path.name), {})
        pid = str(attempt.get('data', {}).get('process_group'))
        worker_peak = max((sample for sample in rss
                           if pid in sample['worker_rss'] and attempt['start_ns'] <= sample['monotonic_ns'] <= attempt['end_ns']),
                          key=lambda sample: sample['worker_rss'][pid], default=None)
        markers = [point['name'] for point in checkpoints
                   if worker_peak and point['monotonic_ns'] <= worker_peak['monotonic_ns']]
        workers.append(dict(file=path.name, unit=attempt.get('data', {}).get('unit'),
                            metrics={name: value['measured_ns'] for name, value in diagnostics['metrics'].items() if value['calls']},
                            checkpoints=checkpoints, sampled_peak=worker_peak, last_marker_at_peak=markers[-1] if markers else None))
    return dict(clock_aligned=clock_aligned, process_tree_peak=peak, phases_at_peak=phases_at_peak,
                worker_peak=max(sample['rss']['worker'] for sample in rss),
                disk_sample_peak={key: max(sample[key] for sample in disk)
                                  for key in ('logical_bytes', 'allocated_bytes')},
                boundary_snapshots=[sample for sample in samples if 'boundaries_observed' in sample],
                worker_reports=workers)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--case', choices=CASES, required=True)
    parser.add_argument('--evidence', type=Path, required=True)
    parser.add_argument('--fixture', type=Path, help='Reuse an already prepared fixture at its original path.')
    parser.add_argument('--probe', action='store_true', help='Use the small functional fixture.')
    args = parser.parse_args()
    evidence = args.evidence.resolve()
    evidence.mkdir(parents=True, exist_ok=False)
    project = args.fixture.resolve(strict=True) if args.fixture else evidence / 'project'
    binaries = ROOT / 'target/release'
    backend = args.case.split('-')[0]
    sdk = Path(os.environ.get('CODEANA_TYPESCRIPT_SDK', ROOT / 'target/lib/typescript/current'))
    env = dict(os.environ, CODEANA_PERFORMANCE_TIMINGS_DIR=str(evidence / 'timings'),
               CODEANA_TYPESCRIPT_SDK=str(sdk.resolve()))
    receipt = dict(case=args.case, probe=args.probe, status='failed', fixture=str(project))
    try:
        artifacts = [binaries / f'codeana-{item}' for item in ('cli', 'daemon', f'{backend}-worker')]
        if backend == 'typescript':
            artifacts.extend(path for path in sdk.resolve().iterdir() if path.is_file())
        receipt['artifacts'] = identities(artifacts)
        receipt['toolchain'] = run(['rustc', '-vV']).strip()
        if not args.fixture:
            fixture(project, args.case, 2 if args.probe else 128)
            if backend != 'python':
                setup = evidence / 'setup-home'
                with daemon(binaries, setup, env | {'CODEANA_PERFORMANCE_TIMINGS_DIR': str(evidence / 'setup-timings')},
                            evidence / 'setup-daemon.log'):
                    prepared = subprocess.run(index_command(binaries, project, setup, '--prepare'), cwd=project,
                                              env=env, capture_output=True, text=True, timeout=315)
                    write(evidence / 'prepare.json', prepared.stdout)
                    write(evidence / 'prepare.stderr', prepared.stderr)
                    result = index_result(prepared.stdout, prepared.returncode)
                    receipt['setup_validation'] = validate(setup, result, args.case)
        inputs = sorted(path.relative_to(project).as_posix() for path in project.rglob('*')
                        if path.is_file() and '.git' not in path.relative_to(project).parts)
        receipt['inputs'] = {name: hashlib.sha256((project / name).read_bytes()).hexdigest() for name in inputs}
        receipt['configuration'] = (project / '.code-ana/config.toml').read_text()
        home = evidence / 'home'
        with daemon(binaries, home, env, evidence / 'daemon.log') as pid:
            command = index_command(binaries, project, home)
            receipt['command'] = list(map(str, command))
            started, finished, code = collect(command, project, env, pid, home, evidence)
            receipt['elapsed_seconds'] = (finished - started) / 1e9
            receipt.update(summarize(home, evidence, started, finished))
            result = index_result((evidence / 'index.json').read_text(), code)
            if not receipt['clock_aligned']:
                raise ValueError('index terminal could not be aligned with the sampling clock')
            receipt['terminal'] = result
            receipt['validation'] = validate(home, result, args.case)
            if 'setup_validation' in receipt and receipt['validation']['graph'] != receipt['setup_validation']['graph']:
                raise ValueError('prepared graph differs from independent full graph')
        receipt['status'] = 'passed'
    except Exception as error:
        receipt['error'] = str(error)
        raise
    finally:
        json_file(evidence / 'receipt.json', receipt)


if __name__ == '__main__':
    main()
