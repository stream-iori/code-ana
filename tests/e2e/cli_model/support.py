"""Shared fixtures, CLI process management and evidence comparison."""
import argparse
from contextlib import contextmanager
import json
import re
import shlex
import shutil
import subprocess

from support.git import commit, git
from product_support import JDK, MAVEN, ROOT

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


def audit(trial, project, endpoints, plan, report, site, *, new_commands=False):
    spec = trial.root/'pipeline.txt'
    spec.write_text('resolve main --unique\nsource --from entity\n')
    background = trial.run('audit-setup', project, 'index', 'build', '--background')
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
        ('index', 'build',), ('task', 'watch', task), ('task', 'status', task), ('task', 'cancel', task),
        ('hello',), ('daemon', 'status'), ('compare', *endpoints), ('doctor',),
        ('resolve', 'main'), ('search', 'code', 'greet'), ('search', 'comments', 'Fixture annotation'),
        ('structure', 'p.App'), ('calls', 'main', '--direction', 'out'), ('call-sites', *MAIN),
        ('references', 'p.Service', '--direction', 'in'), ('source', 'main'),
        ('annotations', 'p.Extra'), ('relations', 'type', 'p.Service', '--direction', 'out'),
        ('relations', 'callable', 'p.Service#greet(java.lang.String)', '--direction', 'out'),
        ('relations', 'runtime', 'p.Greeting', '--instantiability', 'all'),
        ('dispatch', site, '--algorithm', 'exact'),
        ('trace', 'main', '--target', 'p.Service#greet(java.lang.String)'),
        ('overview',), ('search', 'text', 'greet'), ('query', 'pipeline', spec), ('query', 'batch', plan),
        ('report', 'show', report), ('storage', 'gc',), ('storage', 'recover',), java_inputs,
        ('daemon', 'restart'), ('daemon', 'drain'), ('daemon', 'stop'),
    ]
    if new_commands:
        commands = [('daemon', 'start') if command == ('hello',) else command
                    for command in commands if command != java_inputs]
    result = {}
    for command in commands:
        name = ' '.join(command[:2]) if command[0] in {'daemon', 'task', 'java-inputs', 'query', 'search', 'relations', 'report','storage','index'} else command[0]
        cwd = maven if command == java_inputs else project
        output = trial.run('audit', cwd, *command, project=command[0] in {'query', 'java-inputs'})
        if name == 'query batch' and not trial.compact:
            assert json.loads(output)['data']['branches']
        else:
            assert output.endswith('end\n'), name
        result[name] = dict(bytes=len(output.encode()), file=trial.calls['audit'][-1]['file'])
    if not new_commands:
        assert manifest.is_file()
    assert len(result) == (32 if new_commands else 33)
    return result


def verify_audit(root, stats, changed=("query", "batch",), removed=(), added=()):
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
def runtime(args, root, label, binary, *, names=BINARIES):
    if label != 'base' or not args.stage_baseline:
        yield binary.resolve()
        return
    from local_test_gate import LocalGate, STAGE_JOURNAL, atomic_binary_copy, stable_path_lock

    destination = (ROOT/'target/debug').resolve()
    assert args.candidate.resolve() == destination and binary.resolve() != destination
    gate = LocalGate(argparse.Namespace(evidence=root/'stage', profile='cli-token'))
    with stable_path_lock():
        assert not STAGE_JOURNAL.exists(), 'another gate has staged the development paths'
        with gate.staged_paths(destination/name for name in names):
            for name in names:
                atomic_binary_copy(binary/name, destination/name)
            yield destination
