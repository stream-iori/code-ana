#!/usr/bin/env python3
"""Check cross-query evidence, input tokens, and all default CLI actions."""
import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

from acceptance_support import sha256
from cli_token_budget import BINARIES, MAIN, Trial, audit, fixtures, runtime, save, sessions, verify_audit
from product_support import ROOT


QUESTIONS = {
    'verify': (
        'Did the call change targets? Give keys outcome, before and after. For each target '
        'give only the parameter type, including its package.',
        dict(outcome='target_changed', before='java.lang.Object', after='java.lang.String'),
    ),
    'flow': (
        'What integer does the leaf method at the end of the selected trace return? '
        'Give the key value.', dict(value=7),
    ),
}


def trial_run(trial, candidate, java, endpoints, flow, plan, encoding):
    indexed = json.loads(trial.run('setup', java, 'index', '--format', 'json'))
    trial.run('setup', flow, 'index', '--format', 'json')
    compare_args = ('compare', *endpoints)
    diff = trial.run('verify', java, *compare_args, *([] if candidate else ['--compact']))
    anchors = re.search(r'^    after: (\S+) @(\d+):(\d+) world (\S+)(?: module (\S+))?$', diff, re.M)
    assert anchors, diff
    anchor = dict(path=anchors[1], line=int(anchors[2]), column=int(anchors[3]), world=anchors[4])
    if anchors[5]:
        anchor['module'] = anchors[5]
    request_file = trial.root/'verify.json'
    data = dict(kind='call', after=anchor)
    if candidate:
        line = re.search(r'^  verify-ref: (verify_\S+)$', diff, re.M)
        assert line, diff
        verified_args = ('compare', '--verify-ref', line[1])
        handoff_addition = line[0] + '\n'
        files = []
    else:
        save(request_file, data)
        verified_args = (*compare_args, '--compact', '--verify', request_file)
        handoff_addition = request_file.read_text()
        files = [request_file]
    verified = trial.run('verify', java, *verified_args)
    assert 'verification: call target_changed' in verified, verified
    assert 'basis: active_graph' in verified and 'basis: historical_worker' in verified
    for symbol in ('java.lang.Object', 'java.lang.String'):
        assert symbol in verified
    facts = json.loads(trial.run(
        'check', java, *[arg for arg in verified_args if arg != '--compact'], '--format', 'json'))['records'][1]
    handoff = handoff_addition + trial.calls['verify'][-1]['visible']

    pipeline = trial.root/'trace.txt'
    pipeline.write_text(
        'trace start --depth 4' + (' --target leaf' if candidate else '')
        + '\nsource --from callee\n')
    args = ('pipeline', pipeline, *([] if candidate else ['--target', 'leaf']))
    text = trial.run('flow', flow, *args)
    assert 'int leaf(){return 7;}' in text, text
    if candidate:
        assert 'source: worktree' in text
        limited = trial.root/'limited.txt'
        limited.write_text('trace start --depth 1 --target leaf\nsource --from callee\n')
        receipt = trial.run('check', flow, 'pipeline', limited)
        assert 'stage 1 trace: limited depth' in receipt and 'stage 2 source: skipped' in receipt, receipt
    flow_records = json.loads(trial.run('check', flow, *args, '--format', 'json'))['records']
    places = json.loads(trial.run('check', java, 'call-sites', *MAIN, '--format', 'json'))['records']
    stats = {name: sha256(trial.binary/name) for name in BINARIES}
    stats['handoff_tokens'] = len(encoding.encode_ordinary(handoff))
    stats['tasks'] = {}
    for task, inputs in (('verify', files), ('flow', [pipeline])):
        transcript, size, calls = trial.collect(task, inputs)
        stdout = ''.join((trial.root/(step['file']+'.stdout')).read_text()
                         for step in trial.calls[task])
        stats['tasks'][task] = dict(tokens=len(encoding.encode_ordinary(transcript)),
                                   stdout_tokens=len(encoding.encode_ordinary(stdout)),
                                   bytes=size, calls=calls)
    stats['audit'] = audit(trial, java, endpoints, plan, indexed['result']['report'], places[0]['id'])
    # Both editions independently allocate a revision for the same Java inputs.
    for endpoint in ('before', 'after'):
        basis = facts.get(endpoint, {}).get('basis')
        if basis and basis.get('revision'):
            assert basis['revision'] == indexed['result']['revision'], basis
            basis['revision'] = '<active-fixture-revision>'
    return stats, (facts, flow_records)


def measure(args):
    import tiktoken

    assert tiktoken.__version__ == '0.12.0'
    encoding = tiktoken.get_encoding('o200k_base')
    root = args.evidence.resolve()
    root.mkdir(parents=True)
    _, _, java, endpoints = fixtures(root)
    flow = root/'flow'
    shutil.copytree(ROOT/'tests/fixtures/java-native/base', flow)
    (flow/'src/p/Space.java').write_text(
        'package p; class Space {\n int start(){return hop1();}\n'
        ' int hop1(){return hop2();}\n int hop2(){return leaf();}\n int leaf(){return 7;}\n}\n')
    # Keep the captured Java worktree independent of the outer repo's ignore rules.
    subprocess.run(['git', 'init', '-q', str(flow)], check=True)
    plan = root/'batch.json'
    save(plan, dict(request_id='information-audit', branches=[
        dict(name='calls', operation='calls', selector='main'),
        dict(name='sites', operation='call-sites', selector='main'),
    ], join=dict(calls='calls', call_sites='sites')))
    stats, observed = {}, {}
    with tempfile.TemporaryDirectory(prefix='codeana-information-', dir='/tmp') as homes:
        for label, binary in [('base', args.baseline), ('head', args.candidate)]:
            with runtime(args, root, label, binary) as executable:
                trial = Trial(root/label, Path(homes)/label, executable, compact=True)
                try:
                    stats[label], observed[label] = trial_run(
                        trial, label == 'head', java, endpoints, flow, plan, encoding)
                    save(trial.root/'evidence.json', observed[label])
                finally:
                    if (trial.home/'endpoint.json').exists():
                        trial.run('cleanup', java, 'daemon', 'stop')
                    if (trial.home/'logs').exists():
                        shutil.copytree(trial.home/'logs', trial.root/'logs')
    before, after = stats['base'], stats['head']
    totals = [sum(item['tokens'] for item in stats[side]['tasks'].values()) for side in ('base', 'head')]
    stdout_bytes = [sum(item['bytes'] for item in stats[side]['tasks'].values())
                    for side in ('base', 'head')]
    result = dict(**stats, totals=totals, stdout_bytes=stdout_bytes,
                  evidence_equal=observed['base'] == observed['head'])
    save(root/'receipt.json', result)
    assert result['evidence_equal']
    differences = ('compare', 'search-text', 'source', 'pipeline')
    result['equal_default_actions'] = verify_audit(root, stats, differences)
    result['changed_default_actions'] = differences
    save(root/'receipt.json', result)
    assert 4 * after['handoff_tokens'] <= 3 * before['handoff_tokens']
    assert totals[1] < totals[0], totals
    assert stdout_bytes[1] < stdout_bytes[0], stdout_bytes
    assert all(after['tasks'][name]['calls'] <= before['tasks'][name]['calls'] for name in QUESTIONS)
    print(json.dumps(dict(handoff=[before['handoff_tokens'], after['handoff_tokens']], totals=totals)))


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
        sessions(args, QUESTIONS, require_each=False)
    elif args.baseline is None:
        parser.error('--baseline is required for measurement')
    else:
        measure(args)
