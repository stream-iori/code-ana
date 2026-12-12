#!/usr/bin/env python3
"""Compare the command surface and four live Codex workflows on a fixed Java fixture."""
import argparse
import codex_verification as verification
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


OVERVIEW = ('overview', '--section', 'packages', '--package-prefix', 'p.workflow')
CALLER = 'p.CliWorkflow#start()'
REVIEW = dict(max_records=1, branches=[
    dict(name='places', operation='call-sites', selector='main'),
    dict(name='body', operation='source', selector=CALLER)])
WORKTREE_FILE = 'src/Current.java'
WORKTREE_LINE = '    int revision = 73;'
QUESTIONS = {
    'overview': 'List the indexed packages under p.workflow, with the declaration count of each. Reply with a JSON object mapping package name to count.',
    'site': f'For the static call in {CALLER}, read its exact source and inspect dispatch evidence. '
            'Return exactly the keys "path", "text", "method". Use the bare resolved method name.',
    'worktree': 'The project has no index. In the freshly edited src/Current.java, find the line containing '
                'revision and independently read that line from the file to verify it. '
                'Return only "line" (1-based) and "text" (trimmed source).',
    'partial': 'Run the independent query plan review.json in the current directory as given. '
               'The plan is outside the project. Is the result complete? '
               'Give complete (boolean), the name of the incomplete branch (branch), '
               'and the number of rows it returned (returned).',
}


def run_help(trial, project, encoding):
    commands = COMMANDS
    groups = ['daemon', 'task']
    stats = {}
    for flag in ('-h', '--help'):
        for command in ['', *groups, *commands]:
            help_text = trial.run('help', project, *command.split(), flag)
            stats[f'{command} {flag}'.strip()] = dict(bytes=len(help_text.encode()),
                                                      tokens=len(encoding.encode_ordinary(help_text)))
    assert len(stats) == 2 * (1 + len(groups) + len(commands))
    return stats


def verify_workflows(trial, project, encoding, worktree, endpoints):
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
    assert records('calls', 'p.CliWorkflow#answer(int)', '--direction', 'in')
    dispatch = records('dispatch', site['id'])
    assert dispatch and 'answer' in json.dumps(dispatch), dispatch
    site_result['method'] = 'answer'
    work = json.loads(trial.run('worktree', worktree, 'search-text', 'revision', '--format', 'json'))
    assert len(work['records']) == 1 and WORKTREE_FILE in json.dumps(work['records']), work
    lines = trial.run('worktree', worktree, 'source', '--path', WORKTREE_FILE, '--lines', '2:2')
    assert WORKTREE_LINE.strip() in lines
    review = trial.root/'review.json'
    save(review, REVIEW)
    partial = json.loads(trial.run('partial', project, 'query-batch', review, '--format', 'json'))
    assert partial['partial'] and len(partial['branches'][0]['records']) == 1
    assert partial['branches'][1]['delivery']['state'] == 'complete', partial
    assert records('resolve', CALLER, '--revision', partial['revision'])
    diff = trial.run('checks', project, 'compare', *endpoints)
    anchor = re.search(r'^    after: (src/p/ReviewCaller\.java) @(\d+):(\d+) world (\S+)(?: module (\S+))?$', diff, re.M)
    assert anchor, diff
    location = dict(path=anchor[1], line=int(anchor[2]), column=int(anchor[3]), world=anchor[4])
    if anchor[5]:
        location['module'] = anchor[5]
    manual = trial.root/'verify.json'
    save(manual, dict(kind='call', after=location))
    assert 'target_changed' in trial.run('checks', project, 'compare', *endpoints, '--verify', manual)
    for name, command in (('overview', 'overview'), ('site', 'pipeline')):
        trial.run(name, project, '-h')
        trial.run(name, project, command, '-h')
        if name == 'overview':
            text = trial.run(name, project, *OVERVIEW)
            displayed = {package: int(count) for package, count in
                             re.findall(r'^package (\S+) declarations (\d+)$', text, re.M)}
            assert displayed == expected, text
        else:
            trial.run(name, project, 'pipeline', spec)
    stats = {}
    for name in QUESTIONS:
        transcript, size, count = trial.collect(name, [spec] if name == 'site' else [])
        stats[name] = dict(tokens=len(encoding.encode_ordinary(transcript)), bytes=size, calls=count)
    return dict(overview=expected, site=site_result,
                worktree=dict(line=2, text=WORKTREE_LINE.strip()),
                partial=dict(complete=False, branch='places', returned=1)), stats


def check_export(trial, project):
    output = trial.root/'exported-inputs.json'
    args = ['--project', str(project), '--maven', str(MAVEN), '--offline', '--scope', 'MAIN',
            '--output', str(output), '--format', 'json']
    argv = [str(trial.binary/'codeana-export-java-inputs')]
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
    prompt = ('Use only ./codeana-cli to inspect this project. Its help is available. '
              'You may write a query plan in this directory. Reply with one JSON object.\n' + task)
    (destination/'prompt.txt').write_text(prompt)
    with tempfile.TemporaryDirectory(prefix='codeana-command-workflow-', dir='/tmp') as folder:
        cwd = Path(folder).resolve()
        wrapper = cwd/'codeana-cli'
        trace = cwd/'calls.jsonl'
        if case == 'partial':
            save(cwd/'review.json', REVIEW)
        wrapper.write_text('#!/usr/bin/env python3\n' + f'''
import json, subprocess, sys
from pathlib import Path
args = sys.argv[1:]
if not args or args[0] not in ('-h', '--help', 'help', 'overview', 'calls', 'call-sites', 'source', 'pipeline', 'resolve', 'search-text', 'search-code', 'query-batch', 'dispatch'):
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
        result = verification.run(model, prompt, cwd, destination/'session', home=trial.home)
        calls = trace.read_text() if trace.exists() else ''
    (destination/'calls.jsonl').write_text(calls)
    events = [json.loads(line) for line in result.stdout.splitlines()]
    messages = [event['item']['text'] for event in events
                if event['type'] == 'item.completed' and event['item']['type'] == 'agent_message']
    answer = verification.parse_answer(messages[-1]) if messages else None
    usage = next((event['usage'] for event in events if event['type'] == 'turn.completed'), None)
    invocations = [json.loads(line) for line in calls.splitlines()]
    query_kinds = {call['args'][0] for call in invocations
                   if call['code'] == 0 and not {'-h', '--help'} & set(call['args'])}
    required = {'site': {'dispatch', 'source'}, 'overview': {'overview'},
                'worktree': {'source'}, 'partial': {'query-batch'}}[case]
    used_evidence = required <= query_kinds or (case == 'site' and 'pipeline' in query_kinds
                                               and 'dispatch' in query_kinds)
    queries = [c for c in invocations if c['args'][0] != 'help' and not {'-h','--help'} & set(c['args'])]
    valid = next((i for i, c in enumerate(queries, 1) if c['code'] == 0), None)
    summary = dict(side=label, case=case, pair=pair, model=model, effort=verification.EFFORT,
                   code=result.returncode, usage=usage, cli_calls=len(invocations),
                   first_valid=valid, retries=sum(c['code'] != 0 for c in invocations),
                   false_complete=case == 'partial' and isinstance(answer, dict) and answer.get('complete') is True,
                   answer=answer, answer_matches=answer == expected, used_evidence=used_evidence,
                   correct=answer == expected and used_evidence,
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
    worktree = root/'worktree'
    (worktree/'src').mkdir(parents=True)
    subprocess.run(['git','init','--quiet'], cwd=worktree, check=True)
    (worktree/WORKTREE_FILE).write_text('class Current {\n'+WORKTREE_LINE+'\n}\n')
    maven = root/'maven'
    maven.mkdir()
    (maven/'pom.xml').write_text('<project><modelVersion>4.0.0</modelVersion>'
        '<groupId>dev.codeana.fixture</groupId><artifactId>parity</artifactId><version>1</version>'
        '<properties><maven.compiler.source>1.8</maven.compiler.source></properties></project>\n')
    stats, evidence, sessions = {}, {}, []
    with tempfile.TemporaryDirectory(prefix='codeana-command-homes-', dir='/tmp') as homes:
        for label, directory in [('base', args.baseline), ('head', args.candidate)]:
            with runtime(args, root, label, directory) as binary:
                trial = Trial(root/label, Path(homes).resolve()/label, binary, True)
                try:
                    indexed = json.loads(trial.run('setup', project, 'index', '--format', 'json'))
                    assert indexed['result']['publication'] == 'published', indexed
                    sites = json.loads(trial.run('checks', project, 'call-sites', 'main', '--format', 'json'))
                    expected, tasks = verify_workflows(trial, project, encoding, worktree, endpoints)
                    stats[label] = dict(tasks=tasks, help=run_help(trial, project, encoding),
                                       binaries={name: sha256(binary/name) for name in BINARIES})
                    evidence[label] = dict(workflows=expected, maven=check_export(trial, maven))
                    stats[label]['audit'] = audit(trial, project, endpoints, plan,
                        indexed['result']['report'], sites['records'][0]['id'], new_commands=True)
                    save(root/'stats.json', stats)
                finally:
                    if (trial.home/'endpoint.json').exists():
                        trial.run('cleanup', project, 'daemon', 'stop')
                    if (trial.home/'daemon.log').exists():
                        shutil.copy2(trial.home/'daemon.log', trial.root/'daemon.log')
    assert evidence['base'] == evidence['head'], evidence
    same = verify_audit(root, stats, changed=('doctor',))
    valid = dict(audit_equivalent=same, public_actions={label: len(row['audit']) for label,row in stats.items()},
                 evidence=evidence['head'], tokenizer='tiktoken 0.12.0 / o200k_base',
                 java8=str(JDK), commits=endpoints)
    for row in stats.values():
        row['help_totals'] = {flag: {key: sum(item[key] for name, item in row['help'].items() if name.endswith(flag))
                                   for key in ('bytes', 'tokens')} for flag in ('-h', '--help')}
    save(root/'receipt.json', dict(**valid, **stats))
    if not args.codex:
        return
    verification.preflight()
    # Both deterministic sides have passed. Never show the baseline answer to a session.
    for label, directory in [('base', args.baseline), ('head', args.candidate)]:
        with runtime(args, root/'live', label, directory) as binary:
            assert stats[label]['binaries'] == {name: sha256(binary/name) for name in BINARIES}
            with ThreadPoolExecutor(max_workers=2) as pool:
                for pair, model in enumerate(verification.SAMPLES, 1):
                    futures = [pool.submit(isolated_session, root/'codex'/f'{label}-{case}-{pair}',
                                binary, worktree if case == 'worktree' else project, label, case,
                                pair, task, expected[case], model) for case, task in QUESTIONS.items()]
                    for future in futures:
                        sessions.append(future.result())
                        save(root/'codex-samples.json', sessions)
    summary = session_summary(sessions)
    valid['codex'] = dict(samples=sessions, models=summary)
    save(root/'receipt.json', dict(**valid, **stats))
    assert len(sessions) == 2 * len(QUESTIONS) * len(verification.SAMPLES)
    assert all(row['code'] == 0 and row['usage'] for row in sessions)
    assert all(row['correct'] and not row['false_complete'] for row in sessions if row['side']=='head')
    assert all(metrics['first_valid_ok'] and metrics['cli_calls_ok'] for metrics in summary.values()), summary


def isolated_session(destination, binary, project, label, case, pair, task, expected, model):
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='codeana-agent-', dir='/tmp') as tmp:
        trial = Trial(destination.with_suffix('.setup'), Path(tmp)/'home', binary, True)
        try:
            # The sandbox can query an existing service. Start the empty service in
            # the harness too, without indexing or altering the worktree.
            if case == 'worktree':
                trial.run('setup', project, 'daemon', 'start')
            else:
                indexed = json.loads(trial.run('setup', project, 'index', '--format', 'json'))
                assert indexed['result']['publication'] == 'published'
            return codex_session(destination, trial, project, label, case, pair, task, expected, model)
        finally:
            if (trial.home/'endpoint.json').exists():
                trial.run('cleanup', project, 'daemon', 'stop')
            if (trial.home/'daemon.log').is_file():
                shutil.copy2(trial.home/'daemon.log', trial.root/'daemon.log')


def session_summary(sessions):
    result = {}
    for model in verification.MODELS:
        samples = [row for row in sessions if row['model'] == model]
        medians, first = {}, {}
        for side in ('base','head'):
            rows = [row for row in samples if row['side'] == side]
            first[side] = sum(row['first_valid'] == 1 for row in rows)
            medians[side] = {}
            for case in QUESTIONS:
                values = [r for r in rows if r['case'] == case]
                medians[side][case] = {
                    k: statistics.median(r[k] for r in values) for k in ('cli_calls','retries','stdout_bytes')}
                tokens = [r['usage']['input_tokens'] for r in values if r['usage']]
                medians[side][case]['input_tokens'] = statistics.median(tokens) if tokens else None
        totals = {side: sum(case['input_tokens'] for case in cases.values())
                  for side, cases in medians.items() if all(case['input_tokens'] is not None for case in cases.values())}
        result[model] = dict(medians=medians, input_token_medians_sum=totals, first_valid=first,
                             first_valid_ok=first['head'] >= first['base'],
                             cli_calls_ok=all(medians['head'][c]['cli_calls'] <= medians['base'][c]['cli_calls']
                                              for c in QUESTIONS))
    return result


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--evidence', type=Path, required=True)
    parser.add_argument('--baseline', type=Path, required=True)
    parser.add_argument('--candidate', type=Path, default=ROOT/'target/debug')
    parser.add_argument('--stage-baseline', action='store_true')
    parser.add_argument('--codex', action='store_true')
    measure(parser.parse_args())
