#!/usr/bin/env python3
"""Compare the command surface and two live Codex workflows on a fixed Java fixture."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import tempfile

from acceptance_support import sha256
from cli_contract_e2e import COMMANDS
from cli_token_budget import BINARIES, Trial, audit, fixtures, runtime, save, verify_audit
from git_worktree_e2e import commit
from product_support import JDK, MAVEN, ROOT


REMOVED = ('hello', 'java-inputs export')
ADDED = ('daemon start',)
OVERVIEW = ('overview', '--section', 'packages', '--package-prefix', 'p.workflow')
CALLER = 'p.CliWorkflow#start()'
QUESTIONS = {
    'overview': 'List the indexed packages under p.workflow, with the declaration count of each. Reply with a JSON object mapping package name to count.',
    'site': f'Use the static outgoing call occurrence in {CALLER} to read its exact site text. Reply with a JSON object with keys path and text.',
}


def run_help(trial, project, head, encoding):
    commands = [name for name in COMMANDS if head or name not in ADDED]
    groups = ['daemon', 'task']
    if not head:
        commands.extend(REMOVED)
        groups.append('java-inputs')
    stats = {}
    for flag in ('-h', '--help'):
        for command in ['', *groups, *commands]:
            help_text = trial.run('help', project, *command.split(), flag)
            stats[f'{command} {flag}'.strip()] = dict(bytes=len(help_text.encode()),
                                                      tokens=len(encoding.encode_ordinary(help_text)))
    assert len(stats) == (70 if head else 74)
    return stats


def verify_workflows(trial, project, encoding, head):
    def records(*argv):
        return json.loads(trial.run('checks', project, *argv, '--format', 'json'))['records']

    rows = records(*OVERVIEW)
    expected = {row['package']: row['count'] for row in rows}
    assert set(expected) == {'p.workflow', 'p.workflow.nested'} and all(expected.values()), rows
    [site] = records('call-sites', CALLER, '--unique')
    [span] = records('source', site['id'])
    site_result = dict(path=span['path'], text=span['text'])
    assert site_result == {'path': 'src/p/CliWorkflow.java', 'text': 'answer(41)'}, span
    spec = trial.root/'flow.txt'
    spec.write_text(f'calls "{CALLER}"\nsource --from site\n')
    assert records('pipeline', spec) == [span]
    for name, command in (('overview', 'overview'), ('site', 'pipeline')):
        trial.run(name, project, '-h')
        trial.run(name, project, command, '-h')
        if name == 'overview':
            text = trial.run(name, project, *OVERVIEW)
            if head:
                displayed = {package: int(count) for package, count in
                             re.findall(r'^package (\S+) declarations (\d+)$', text, re.M)}
                assert displayed == expected, text
        else:
            trial.run(name, project, 'pipeline', spec)
    stats = {}
    for name in QUESTIONS:
        transcript, size, count = trial.collect(name, [spec] if name == 'site' else [])
        stats[name] = dict(tokens=len(encoding.encode_ordinary(transcript)), bytes=size, calls=count)
    return {'overview': expected, 'site': site_result}, stats


def check_export(trial, project, head):
    output = trial.root/'exported-inputs.json'
    args = ['--project', str(project), '--maven', str(MAVEN), '--offline', '--scope', 'MAIN',
            '--output', str(output), '--format', 'json']
    argv = [str(trial.binary/'codeana-export-java-inputs')] if head else [
        str(trial.binary/'codeana-cli'), 'java-inputs', 'export']
    result = subprocess.run(argv + args, capture_output=True, timeout=180)
    (trial.root/'maven.stdout').write_bytes(result.stdout)
    (trial.root/'maven.stderr').write_bytes(result.stderr)
    result.check_returncode()
    manifest = json.loads(output.read_bytes())
    response = json.loads(result.stdout)['records'][0]
    assert manifest['schema_version'] == 4 and response.pop('manifest') == str(output)
    for key in ('nonce', 'metadata_sha256', 'inputs_sha256'):
        # Both XML documents include the randomized session nonce.
        assert manifest['receipt'].pop(key)
    return manifest, response


def codex_session(destination, trial, project, label, case, pair, task, expected, model):
    destination.mkdir(parents=True)
    prompt = ('Use the already indexed project through ./codeana-cli. Begin with ./codeana-cli -h, then use the CLI help and default query responses as needed. Use only this CLI for evidence. You may write a query plan in this directory.\n' + task)
    (destination/'prompt.txt').write_text(prompt)
    with tempfile.TemporaryDirectory(prefix='codeana-command-workflow-', dir='/tmp') as folder:
        cwd = Path(folder).resolve()
        wrapper = cwd/'codeana-cli'
        trace = cwd/'calls.jsonl'
        wrapper.write_text('#!/usr/bin/env python3\n' + f'''
import json, subprocess, sys
from pathlib import Path
args = sys.argv[1:]
if not args or args[0] not in ('-h', '--help', 'help', 'overview', 'calls', 'call-sites', 'source', 'pipeline', 'resolve'):
    sys.exit('Use a read query or help')
if any(arg.split('=')[0] in ('--home', '--project', '--export', '--background') for arg in args):
    sys.exit('The fixture sets project and home')
result = subprocess.run({[str(trial.binary/'codeana-cli'), '--home', str(trial.home), '--project', str(project)]!r} + args,
                        capture_output=True, timeout=30)
with Path({str(trace)!r}).open('a') as log:
    log.write(json.dumps(dict(args=args, code=result.returncode, stdout=result.stdout.decode(), stderr=result.stderr.decode())) + '\\n')
sys.stdout.buffer.write(result.stdout)
sys.stderr.buffer.write(result.stderr)
sys.exit(result.returncode)
''')
        wrapper.chmod(0o755)
        command = ['codex', 'exec', '--json', '--ephemeral', '--ignore-user-config', '--ignore-rules',
                   '--sandbox', 'workspace-write', '--add-dir', str(trial.home), '--skip-git-repo-check',
                   '--model', model, '-c', 'model_reasoning_effort="low"',
                   '-c', 'sandbox_workspace_write.network_access=true', '-']
        result = subprocess.run(command, cwd=cwd, input=prompt, text=True, capture_output=True, timeout=180)
        calls = trace.read_text() if trace.exists() else ''
    (destination/'session.jsonl').write_text(result.stdout)
    (destination/'session.stderr').write_text(result.stderr)
    (destination/'calls.jsonl').write_text(calls)
    events = [json.loads(line) for line in result.stdout.splitlines()]
    messages = [event['item']['text'] for event in events
                if event['type'] == 'item.completed' and event['item']['type'] == 'agent_message']
    match = re.search(r'\{[^{}]+\}', messages[-1]) if messages else None
    try:
        answer = json.loads(match[0]) if match else None
    except json.JSONDecodeError:
        answer = None
    usage = next((event['usage'] for event in events if event['type'] == 'turn.completed'), None)
    invocations = [json.loads(line) for line in calls.splitlines()]
    query_kinds = {call['args'][0] for call in invocations
                   if call['code'] == 0 and not {'-h', '--help'} & set(call['args'])}
    used_evidence = ('overview' in query_kinds if case == 'overview' else
                     'pipeline' in query_kinds or 'source' in query_kinds and bool({'calls', 'call-sites'} & query_kinds))
    summary = dict(side=label, case=case, pair=pair, code=result.returncode, usage=usage,
                   cli_calls=len(invocations), answer=answer, correct=answer == expected and used_evidence,
                   stdout_bytes=sum(len(call['stdout'].encode()) for call in invocations))
    save(destination/'receipt.json', summary)
    print(f'Codex {label}/{case}/{pair} {summary}', flush=True)
    return summary


def measure(args):
    import tiktoken

    assert tiktoken.__version__ == '0.12.0'
    encoding = tiktoken.get_encoding('o200k_base')
    root = args.evidence.resolve()
    root.mkdir(parents=True)
    _, _, project, endpoints = fixtures(root)
    (project/'src/p/CliWorkflow.java').write_text(
        'package p; class CliWorkflow {\n'
        '  static int start() { return answer(41); }\n'
        '  static int answer(int number) { return number + 1; }\n}\n')
    for package, name in [('workflow', 'Alpha'), ('workflow/nested', 'Beta'), ('other', 'Outside')]:
        source = project/'src/p'/package/f'{name}.java'
        source.parent.mkdir(parents=True)
        source.write_text(f'package p.{package.replace("/", ".")}; class {name} {{}}\n')
    endpoints = (endpoints[0], commit(project, 'pin command workflow'))
    plan = root/'batch.json'
    save(plan, dict(branches=[dict(name='calls', operation='calls', selector='main'),
                             dict(name='sites', operation='call-sites', selector='main')],
                    join=dict(calls='calls', call_sites='sites')))
    maven = root/'maven'
    maven.mkdir()
    (maven/'pom.xml').write_text('<project><modelVersion>4.0.0</modelVersion>'
        '<groupId>dev.codeana.fixture</groupId><artifactId>parity</artifactId><version>1</version>'
        '<properties><maven.compiler.source>1.8</maven.compiler.source></properties></project>\n')
    stats, evidence, sessions = {}, {}, []
    with tempfile.TemporaryDirectory(prefix='codeana-command-homes-', dir='/tmp') as homes:
        for label, directory in [('base', args.baseline), ('head', args.candidate)]:
            head = label == 'head'
            with runtime(args, root, label, directory) as binary:
                trial = Trial(root/label, Path(homes).resolve()/label, binary, True)
                try:
                    indexed = json.loads(trial.run('setup', project, 'index', '--format', 'json'))
                    assert indexed['result']['publication'] == 'published', indexed
                    sites = json.loads(trial.run('checks', project, 'call-sites', 'main', '--format', 'json'))
                    expected, tasks = verify_workflows(trial, project, encoding, head)
                    stats[label] = dict(tasks=tasks, help=run_help(trial, project, head, encoding),
                                       binaries={name: sha256(binary/name) for name in BINARIES})
                    evidence[label] = dict(workflows=expected, maven=check_export(trial, maven, head))
                    if args.codex:
                        with ThreadPoolExecutor(max_workers=2) as pool:
                            for pair in range(1, 4):
                                attempts = [pool.submit(codex_session, root/'codex'/f'{label}-{case}-{pair}',
                                    trial, project, label, case, pair, question, expected[case], args.model)
                                    for case, question in QUESTIONS.items()]
                                for attempt in attempts:
                                    sessions.append(attempt.result())
                                    save(root/'codex-samples.json', sessions)
                    stats[label]['audit'] = audit(trial, project, endpoints, plan,
                        indexed['result']['report'], sites['records'][0]['id'], new_commands=head)
                    save(root/'stats.json', stats)
                finally:
                    if (trial.home/'endpoint.json').exists():
                        trial.run('cleanup', project, 'daemon', 'stop')
                    if (trial.home/'daemon.log').exists():
                        shutil.copy2(trial.home/'daemon.log', trial.root/'daemon.log')
    assert evidence['base'] == evidence['head'], evidence
    same = verify_audit(root, stats, changed=('doctor',), removed=REMOVED, added=ADDED)
    valid = dict(audit_equivalent=same, public_actions={label: len(row['audit']) for label,row in stats.items()},
                 evidence=evidence['head'], tokenizer='tiktoken 0.12.0 / o200k_base',
                 java8=str(JDK), commits=endpoints)
    for row in stats.values():
        row['help_totals'] = {flag: {key: sum(item[key] for name, item in row['help'].items() if name.endswith(flag))
                                   for key in ('bytes', 'tokens')} for flag in ('-h', '--help')}
    if args.codex:
        summary = {case: {label: {key: statistics.median(
            row['usage']['input_tokens'] if key == 'input_tokens' else row[key]
            for row in sessions if row['side'] == label and row['case'] == case and row['usage'])
            for key in ('input_tokens', 'cli_calls', 'stdout_bytes')} for label in ('base', 'head')}
            for case in QUESTIONS if all(any(row['side'] == label and row['case'] == case and row['usage']
                                           for row in sessions) for label in ('base', 'head'))}
        valid['codex'] = dict(model=args.model, samples=sessions, medians=summary)
    save(root/'receipt.json', dict(**valid, **stats))
    assert stats['head']['help']['-h']['tokens'] < stats['base']['help']['-h']['tokens']
    assert stats['head']['help_totals']['-h']['tokens'] < stats['base']['help_totals']['-h']['tokens']
    assert sum(t['tokens'] for t in stats['head']['tasks'].values()) < sum(t['tokens'] for t in stats['base']['tasks'].values())
    if args.codex:
        assert len(sessions) == 12 and all(row['correct'] and row['code'] == 0 and row['usage'] for row in sessions)
        assert all(case['head']['cli_calls'] <= case['base']['cli_calls'] for case in summary.values())
        assert sum(case['head']['input_tokens'] for case in summary.values()) < sum(case['base']['input_tokens'] for case in summary.values())


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--evidence', type=Path, required=True)
    parser.add_argument('--baseline', type=Path, required=True)
    parser.add_argument('--candidate', type=Path, default=ROOT/'target/debug')
    parser.add_argument('--stage-baseline', action='store_true')
    parser.add_argument('--codex', action='store_true')
    parser.add_argument('--model', default='gpt-6.2-sol')
    measure(parser.parse_args())
