#!/usr/bin/env python3
"""Compare the real CLI outputs for fixed Agent tasks, then replay them in Codex."""
import argparse
from collections import Counter
from contextlib import contextmanager
import json
from pathlib import Path
import re
import shlex
import shutil
import statistics
import subprocess
import tempfile

from acceptance_support import sha256
from git_worktree_e2e import commit, git
from product_support import JDK, MAVEN, ROOT

TARGETS = {"many": 0.60, "binding": 0.15, "sites": 0.20, "batch": 0.20}
BEFORE_SYMBOL = 'java-core::app::MAIN::p.ReviewTarget#pick(java.lang.Object)'
AFTER_SYMBOL = 'java-core::app::MAIN::p.ReviewTarget#pick(java.lang.String)'
MAIN = ('main', '--direction', 'out', '--unique')
BINARIES = ('codeana-cli', 'codeana-daemon', 'codeana-java-worker')


def save(path, data):
    path.write_text(json.dumps(data, indent=2, ensure_ascii=False) + '\n')


def fixtures(root):
    many = root/'many'
    many.mkdir()
    git(many, 'init', '--quiet')
    for n in range(70):
        (many/f'Changed file {n:03}.txt').write_text('before\n')
    (many/'Old.txt').write_text('rename with literal pathspec symbols\n')
    (many/'Gone.txt').write_text('a separate deleted file\n')
    a = commit(many, 'before many files')
    for n in range(70):
        (many/f'Changed file {n:03}.txt').write_text('after\n')
    (many/'Changed file 001.txt').chmod(0o755)
    (many/'Old.txt').rename(many/'New [literal].txt')
    (many/'Gone.txt').unlink()
    (many/'Added.txt').write_text('a newly introduced document\n')
    b = commit(many, 'after many files')
    java = root/'java'
    shutil.copytree(ROOT/'tests/fixtures/java-native/base', java)
    src = java/'src/p'
    target = src/'ReviewTarget.java'
    target.write_text('package p; class ReviewTarget {static int pick(Object x){return 1;}}\n')
    (src/'ReviewCaller.java').write_text(
        'package p;\nclass ReviewCaller {int call(){return ReviewTarget.pick("x");}}\n')
    (src/'Extra.java').write_text(
        'package p; /** Fixture annotation. */ @Deprecated class Extra {}')
    git(java, 'init', '--quiet')
    before = commit(java, 'before overload')
    target.write_text(target.read_text().strip()[:-1] + ' static int pick(String x){return 2;}}\n')
    after = commit(java, 'add overload')
    return many, (a, b), java, (before, after)


class Trial:
    def __init__(self, root, home, binary, compact):
        self.root = root
        root.mkdir()
        self.binary = binary
        self.compact = compact
        self.home = home
        self.home.mkdir(mode=0o700)
        (self.home/'config.toml').write_text(
            'schema_version=1\nkind="user"\n[limits]\nmax_workers=1\n'
            '[toolchains.java8]\nlanguage="java"\nhome=' + json.dumps(str(JDK)) + '\n')
        self.calls = {}

    def run(self, task, cwd, *args, project=False):
        args = tuple(map(str, args))
        steps = self.calls.setdefault(task, [])
        base = self.root/f'{task}-{len(steps) + 1}'
        visible = ('--project', '.', *args) if project else args
        command = [str(self.binary/'codeana-cli'), '--home', str(self.home), *visible]
        result = subprocess.run(command, cwd=cwd, capture_output=True, timeout=120)
        base.with_suffix('.stdout').write_bytes(result.stdout)
        base.with_suffix('.stderr').write_bytes(result.stderr)
        steps.append(dict(visible=shlex.join(['codeana-cli', *visible]),
                          argv=command, cwd=str(cwd), code=result.returncode, file=base.name))
        save(self.root/'commands.json', self.calls)
        result.check_returncode()
        return result.stdout.decode()

    def collect(self, task, files=()):
        transcript = ''.join(f'Input file {path.name}\n{path.read_text()}\n' for path in files)
        bytes_out = 0
        for step in self.calls[task]:
            base = self.root/step['file']
            out = base.with_suffix('.stdout').read_bytes()
            err = base.with_suffix('.stderr').read_bytes()
            transcript += f"$ {step['visible']}\n{out.decode()}{err.decode()}\n"
            bytes_out += len(out)
        (self.root/f'{task}.transcript').write_text(transcript)
        return transcript, bytes_out, len(self.calls[task])


def many_files(trial, project, endpoints):
    args = ['--compact'] if trial.compact else ['--format', 'json']
    trial.run('many', project, 'compare', '--help')
    page = trial.run('many', project, 'compare', *endpoints, *args)
    files, pages = [], 0
    while True:
        pages += 1
        assert len(page.encode()) <= 32768
        if trial.compact:
            cursor = re.search(r'^cursor: (\S+)', page, re.M)
            cursor = cursor[1] if cursor else ''
            for line in page.splitlines():
                if re.match(r'^[AMDRT] ', line):
                    columns = shlex.split(line)
                    files.append((columns[0], columns[2] if columns[0] == 'R' else
                                  None if columns[0] == 'A' else columns[1],
                                  columns[4] if columns[0] == 'R' else
                                  None if columns[0] == 'D' else columns[1]))
        else:
            value = json.loads(page)
            cursor = value['delivery']['cursor']
            files.extend((row['status'], row['before_path'], row['after_path'])
                         for row in value['records'][1:])
        if not cursor:
            break
        page = trial.run('many', project, 'compare', '--cursor', cursor,
                         *([] if trial.compact else args))
    assert Counter(row[0] for row in files) == {'M': 70, 'R': 1, 'A': 1, 'D': 1}
    return files, pages


def java_tasks(trial, project, endpoints, plan, verify):
    indexed = json.loads(trial.run('setup', project, 'index', '--format', 'json'))
    args = ['--compact'] if trial.compact else ['--format', 'json']
    trial.run('binding', project, 'compare', '--help')
    compare = trial.run('binding', project, 'compare', *endpoints, *args)
    if trial.compact:
        assert 'graph: observed_current after' in compare
        assert re.search(r'after: src/p/ReviewCaller.java @2:39 world \S+', compare)
        assert BEFORE_SYMBOL not in compare or 'incoming calls resolved' in compare
        assert AFTER_SYMBOL in compare
    else:
        comparison, file = json.loads(compare)['records']
        assert comparison['graph']['matched_endpoints'] == ['after']
        assert file['current']['verify_candidate']['after']['column'] == 39
        assert any(r['target'] == AFTER_SYMBOL for r in file['current']['relations'])
    checked = trial.run('binding', project, 'compare', *endpoints, *args, '--verify', str(verify))
    if trial.compact:
        assert 'verification: call target_changed' in checked
        assert 'basis: active_graph' in checked and 'basis: historical_worker' in checked
        for symbol in (BEFORE_SYMBOL, AFTER_SYMBOL):
            assert f'target: {symbol}' in checked
    else:
        binding = json.loads(checked)['records'][1]
        assert binding['outcome'] == 'target_changed'
        assert [binding[s]['targets'][0]['id'] for s in ('before', 'after')] == [BEFORE_SYMBOL, AFTER_SYMBOL]
        assert [binding[s]['basis']['source'] for s in ('before', 'after')] == ['historical_worker', 'active_graph']

    legacy_sites = json.loads(trial.run('setup', project, 'call-sites', *MAIN,
                                       '--format', 'json'))['records']
    assert len(legacy_sites) == 5
    trial.run('sites', project, 'call-sites', '--help')
    sites = trial.run('sites', project, 'call-sites', *MAIN,
                      *(['--compact'] if trial.compact else []))
    for row in legacy_sites:
        at = row['range']
        position = f"@{at['begin_line']}:{at['begin_column']}–{at['end_line']}:{at['end_column']}"
        assert row['id'] in sites and position in sites
        assert all(target['target'] in sites for target in row['call_targets'])
    trial.run('batch', project, 'query-batch', '--help')
    batch = trial.run('batch', project, 'query-batch', str(plan), project=True)
    if trial.compact:
        assert 'branch sites (call-sites): 5 / 5 complete' in batch
        assert all(site['id'] in batch for site in legacy_sites)
        links = {(int(a), int(b)) for a, b in re.findall(r'link: calls\[(\d+)\] -> sites\[(\d+)\]', batch)}
    else:
        value = json.loads(batch)
        assert not value['partial']
        relations, sites = (branch['records'] for branch in value['branches'])
        links = {(next(i for i, row in enumerate(relations, 1)
                       if link['site_id'] in row['sites'] and
                       all(row[key] == link[key] for key in ('from', 'to', 'kind'))),
                  next(i for i, row in enumerate(sites, 1) if row['id'] == link['site_id']))
                 for link in value['links']}
    assert len(links) == 5
    return sorted(links), indexed['result']['report'], legacy_sites[0]['id']


def audit(trial, project, endpoints, plan, report, site, *, new_commands=False):
    spec = trial.root/'pipeline.txt'
    spec.write_text('resolve main --unique\nsource --from entity\n')
    background = trial.run('audit-setup', project, 'index', '--background')
    task = re.search(r'^task: (\S+)', background, re.M)[1]
    maven = trial.root/'maven'
    maven.mkdir()
    (maven/'pom.xml').write_text(
        '<project><modelVersion>4.0.0</modelVersion><groupId>dev.codeana.fixture</groupId>'
        '<artifactId>audit</artifactId><version>1</version><properties>'
        '<maven.compiler.source>1.8</maven.compiler.source></properties></project>\n')
    manifest = maven/'inputs.json'
    java_inputs = ('java-inputs', 'export', '--output', manifest, '--maven', MAVEN, '--offline')
    commands = [
        ('index',), ('task', 'watch', task), ('task', 'status', task), ('task', 'cancel', task),
        ('hello',), ('daemon', 'status'), ('compare', *endpoints), ('doctor',),
        ('resolve', 'main'), ('search-code', 'greet'), ('search-comments', 'Fixture annotation'),
        ('structure', 'p.App'), ('calls', 'main', '--direction', 'out'), ('call-sites', *MAIN),
        ('references', 'p.Service', '--direction', 'in'), ('source', 'main'),
        ('annotations', 'p.Extra'), ('type-relations', 'p.Service', '--direction', 'out'),
        ('callable-relations', 'p.Service#greet(java.lang.String)', '--direction', 'out'),
        ('runtime-implementations', 'p.Greeting', '--instantiability', 'all'),
        ('dispatch', site, '--algorithm', 'exact'),
        ('trace', 'main', '--target', 'p.Service#greet(java.lang.String)'),
        ('overview',), ('search-text', 'greet'), ('pipeline', spec), ('query-batch', plan),
        ('report', report), ('gc',), ('recover',), java_inputs,
        ('daemon', 'restart'), ('daemon', 'drain'), ('daemon', 'stop'),
    ]
    if new_commands:
        commands = [('daemon', 'start') if command == ('hello',) else command
                    for command in commands if command != java_inputs]
    result = {}
    for command in commands:
        name = ' '.join(command[:2]) if command[0] in {'daemon', 'task', 'java-inputs'} else command[0]
        cwd = maven if command == java_inputs else project
        output = trial.run('audit', cwd, *command, project=command[0] in {'query-batch', 'java-inputs'})
        if name == 'query-batch' and not trial.compact:
            assert json.loads(output)['branches']
        else:
            assert output.endswith('end\n'), name
        result[name] = dict(bytes=len(output.encode()), file=trial.calls['audit'][-1]['file'])
    if not new_commands:
        assert manifest.is_file()
    assert len(result) == (32 if new_commands else 33)
    return result


def verify_audit(root, stats, changed=("query-batch",), removed=(), added=()):
    audits = {side: stats[side]['audit'] for side in ('base', 'head')}
    assert audits['base'].keys() - audits['head'].keys() == set(removed)
    assert audits['head'].keys() - audits['base'].keys() == set(added)

    def normalized(data, side, command):
        data = data.replace(str(root/side), '<trial>')
        data = re.sub(r'\b(task|rev|query)_[0-9a-f]{32}\b', r'\1_<id>', data)
        if command == 'compare':
            data = re.sub(r'(?m)^(  verify-ref: )verify_[A-Za-z0-9_-]+$', r'\1verify_<id>', data)
        if command == 'report':
            data = re.sub(
                r'^([ ]*(?:created|[a-z_]+_ms): )\d+$',
                r'\1<runtime>', data, flags=re.M)
            data = re.sub(
                r'^    storage_phase_ms\n(?:      [a-z_]+: \d+\n)+',
                lambda block: re.sub(r'(: )\d+(?=\n)', r'\1<runtime>', block[0]),
                data, flags=re.M)
        return data

    checked = []
    for command in audits['base']:
        if command in changed or command in removed:
            continue
        for channel in ('stdout', 'stderr'):
            before, after = (normalized(
                (root/side/(audits[side][command]['file'] + '.' + channel)).read_text(),
                side, command) for side in ('base', 'head'))
            assert before == after, (command, channel)
        checked.append(command)
    return checked


@contextmanager
def runtime(args, root, label, binary):
    if label != 'base' or not args.stage_baseline:
        yield binary.resolve()
        return
    from local_test_gate import LocalGate, STAGE_JOURNAL, atomic_binary_copy, stable_path_lock

    destination = (ROOT/'target/debug').resolve()
    assert args.candidate.resolve() == destination and binary.resolve() != destination
    gate = LocalGate(argparse.Namespace(evidence=root/'stage', profile='cli-token'))
    with stable_path_lock():
        assert not STAGE_JOURNAL.exists(), 'another gate has staged the development paths'
        with gate.staged_paths(destination/name for name in BINARIES):
            for name in BINARIES:
                atomic_binary_copy(binary/name, destination/name)
            yield destination


def measure(args):
    import tiktoken

    assert tiktoken.__version__ == '0.12.0'
    encoding = tiktoken.get_encoding('o200k_base')
    root = args.evidence.resolve()
    root.mkdir(parents=True)
    many, commits, java, java_commits = fixtures(root)
    plan, verify = root/'batch.json', root/'verify.json'
    save(plan, dict(branches=[dict(name=name, operation=op, selector='main', direction='out')
                              for name, op in [('calls', 'calls'), ('sites', 'call-sites')]],
                    join={'calls': 'calls', 'call_sites': 'sites'}, request_id='cli-token-fixture'))
    save(verify, {'kind': 'call', 'after': {'path': 'src/p/ReviewCaller.java', 'line': 2, 'column': 39}})
    with tempfile.TemporaryDirectory(prefix='codeana-token-', dir='/tmp') as homes:
        stats, observed = run_trials(args, root, Path(homes), many, commits, java, java_commits,
                                     plan, verify, encoding)
    assert observed['base'] == observed['head']
    result = dict(tokenizer='tiktoken 0.12.0 / o200k_base', commits=[commits, java_commits], **stats)
    result['audit_equivalent'] = verify_audit(root, stats)
    result['reductions'] = {}
    old, new = (result[label]['tasks'] for label in ('base', 'head'))
    for task in TARGETS:
        result['reductions'][task] = 1 - new[task]['tokens']/old[task]['tokens']
    result['total_reduction'] = 1 - sum(x['tokens'] for x in new.values())/sum(x['tokens'] for x in old.values())
    save(root/'receipt.json', result)
    for task, reduction in TARGETS.items():
        assert result['reductions'][task] >= reduction, (task, result['reductions'][task])
        assert new[task]['stdout_bytes'] < old[task]['stdout_bytes']
        assert new[task]['calls'] <= old[task]['calls']
    assert result['total_reduction'] >= 0.30
    print(json.dumps(result['reductions'], indent=2))


def run_trials(args, root, homes, many, commits, java, java_commits, plan, verify, encoding):
    stats, observed = {}, {}
    for label, binary in [('base', args.baseline), ('head', args.candidate)]:
        with runtime(args, root, label, binary) as executable:
            trial = Trial(root/label, homes/label, executable, label == 'head')
            try:
                files, pages = many_files(trial, many, commits)
                assert pages == {'base': 2, 'head': 1}[label], (label, pages)
                links, report, site = java_tasks(trial, java, java_commits, plan, verify)
                observed[label] = (files, links)
                stats[label] = {name: sha256(trial.binary/name) for name in BINARIES}
                stats[label]['pages'] = pages
                stats[label]['tasks'] = {}
                for task in TARGETS:
                    transcript, size, calls = trial.collect(task, {'binding': [verify], 'batch': [plan]}.get(task, []))
                    stats[label]['tasks'][task] = dict(tokens=len(encoding.encode_ordinary(transcript)),
                                                      stdout_bytes=size, calls=calls)
                stats[label]['audit'] = audit(trial, java, java_commits, plan, report, site)
            finally:
                if (trial.home/'endpoint.json').exists():
                    trial.run('cleanup', java, 'daemon', 'stop')
                if (trial.home/'daemon.log').exists():
                    shutil.copy2(trial.home/'daemon.log', trial.root/'daemon.log')
                if (trial.home/'logs').exists():
                    shutil.copytree(trial.home/'logs', trial.root/'logs')
    return stats, observed


def sessions(args, questions=None, *, require_each=True):
    root = args.evidence.resolve()
    if questions is None:
        questions = {
            'many': ('Give the number of modified, added, deleted and renamed files. '
                     'Use the keys modified, added, deleted and renamed.',
                     dict(modified=70, added=1, deleted=1, renamed=1)),
            'sites': ('Give the total number of call sites and the sorted list of starting line:column '
                      'strings for the sites bound to p.Service#greet. Use the keys total and greet.',
                      dict(total=5, greet=['12:9', '13:9'])),
        }
    samples = {}
    for case, (question, expected) in questions.items():
        samples[case] = []
        for i in range(3):
            for label in (('base', 'head') if i % 2 == 0 else ('head', 'base')):
                path = root/f'codex-{case}-{i + 1}-{label}'
                transcript = (root/label/f'{case}.transcript').read_text()
                prompt = (f'{question}\nReply with one JSON object. Use only the complete CLI '
                          f'transcript below and do not run tools.\n\n{transcript}')
                path.with_suffix('.prompt').write_text(prompt)
                argv = ['codex', 'exec', '--json', '--ephemeral', '--ignore-user-config', '--ignore-rules',
                        '--sandbox', 'read-only', '--skip-git-repo-check', '--model', args.model,
                        '-c', 'model_reasoning_effort="low"', '-']
                proc = subprocess.run(argv, cwd=root, input=prompt, text=True, capture_output=True, timeout=180)
                path.with_suffix('.jsonl').write_text(proc.stdout)
                path.with_suffix('.stderr').write_text(proc.stderr)
                usage, answer, tool_calls = None, None, 0
                for line in proc.stdout.splitlines():
                    event = json.loads(line)
                    if event['type'] == 'turn.completed':
                        usage = event['usage']
                    if event['type'] == 'item.completed':
                        item = event['item']
                        if item['type'] == 'agent_message':
                            match = re.search(r'\{[^{}]+\}', item.get('text', ''))
                            if match:
                                answer = json.loads(match[0])
                        elif item['type'] != 'reasoning':
                            tool_calls += 1
                samples[case].append(dict(side=label, pair=i+1, usage=usage, code=proc.returncode,
                                          answer=answer, correct=answer == expected, tool_calls=tool_calls))
                save(root/'codex-samples.json', dict(model=args.model, samples=samples))
                print(f'{case} {i+1} {label} correct={answer == expected} usage={usage}', flush=True)
    summary = {}
    for case, rows in samples.items():
        assert all(row['correct'] and row['code'] == 0 and row['usage'] and row['tool_calls'] == 0
                   for row in rows), case
        summary[case] = {label: statistics.median(row['usage']['input_tokens'] for row in rows if row['side'] == label)
                         for label in ('base', 'head')}
    save(root/'codex-summary.json', summary)
    if require_each:
        assert all(case['head'] < case['base'] for case in summary.values())
    else:
        assert sum(case['head'] for case in summary.values()) < sum(case['base'] for case in summary.values())


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--evidence', type=Path, required=True)
    parser.add_argument('--baseline', type=Path)
    parser.add_argument('--candidate', type=Path, default=ROOT/'target/debug')
    parser.add_argument('--codex', action='store_true')
    parser.add_argument('--model', default='gpt-6.2-sol')
    parser.add_argument('--stage-baseline', action='store_true')
    args = parser.parse_args()
    if args.codex:
        sessions(args)
    else:
        if args.baseline is None:
            parser.error('--baseline is required for CLI measurement')
        measure(args)
