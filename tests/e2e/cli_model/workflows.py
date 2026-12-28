"""Real CLI comparison against the pre-v14 binary, without launching a model."""
import argparse
import json
import re
import tempfile
from pathlib import Path

import tiktoken
from e2e.cli_model.support import MAIN, Trial, audit, fixtures, runtime, save
from product_support import BIN
from support.cli_commands import COMMANDS


def workflows(trial, java, endpoints, enc):
    def run(task, *args):
        return trial.run(task, java, *args)

    indexed = json.loads(run('setup', 'index', 'build', '--json'))
    rev = indexed['context']['revision']
    full_sites = json.loads(run('setup', 'call-sites', *MAIN, '--json'))['data']['records']
    assert len(full_sites) == 5
    plan = trial.root/'batch.json'
    save(plan, dict(branches=[dict(name=name, operation=op, selector='main', direction='out')
                              for name, op in [('calls', 'calls'), ('sites', 'call-sites')]],
                    join={'calls': 'calls', 'call_sites': 'sites'}))
    result = dict(tasks={}, help={})
    for command in COMMANDS:
        for flag in ('-h', '--help'):
            body = run('help', *command.split(), flag)
            assert 'Usage:' in body
            result['help'][command+' '+flag] = len(enc.encode_ordinary(body))
    evidence = {}
    for task, first, last, expected in (
            ('definition', ('resolve','main','--unique'), 'source', 'public static void main'),
            ('members', ('resolve','p.App','--unique'), 'structure', 'main('),
            ('sites', ('call-sites','main'), 'source', 'service.greet("one")')):
        if trial.compact:
            output = run(task, 'query', ' '.join(first)+' | '+last, '--revision', rev)
        else:
            # One selector can fan out to multiple call sites. Use each returned ID exactly once.
            response = json.loads(run(task, *first, '--json', '--revision', rev))
            ids = [r['id'] for r in response['data']['records']]
            assert ids and not response['delivery']['cursor']
            output = ''.join(run(task, last, ref, '--revision', rev) for ref in ids)
        assert expected in output, output
        if task == 'sites':
            assert 'service.greet("two")' in output
        if last == 'source':
            fragments = re.findall(r'^`{3,}[^\n]*\n(.*?)\n`{3,}$', output, re.M | re.S)
            assert fragments
            evidence[task] = sorted(fragments)
        else:
            evidence[task] = sorted(re.findall(r'@(\d+:\d+)', output))
        transcript, size, calls = trial.collect(task)
        result['tasks'][task] = dict(tokens=len(enc.encode_ordinary(transcript)), bytes=size, calls=calls)
    result['audit'] = audit(trial, java, endpoints, plan, indexed['status']['report'], full_sites[0]['id'])
    return result, evidence


def measure(args):
    assert tiktoken.__version__ == '0.12.0'
    enc = tiktoken.get_encoding('o200k_base')
    root = args.evidence.resolve()
    root.mkdir(parents=True)
    _, _, java, endpoints = fixtures(root)
    results, evidence = {}, {}
    with tempfile.TemporaryDirectory(prefix='cli-v14-', dir='/tmp') as homes:
        for label, binary in [('base', args.baseline), ('head', args.candidate)]:
            with runtime(args, root, label, binary) as folder:
                trial = Trial(root/label, Path(homes)/label, folder, label == 'head')
                try:
                    results[label], evidence[label] = workflows(trial, java, endpoints, enc)
                finally:
                    if (trial.home/'endpoint.json').exists():
                        trial.run('cleanup', java, 'daemon', 'stop')
    save(root/'receipt.json', dict(results=results, evidence=evidence))
    assert evidence['base'] == evidence['head'], evidence
    assert results['base']['audit'].keys() == results['head']['audit'].keys()
    for name in results['base']['tasks']:
        assert results['head']['tasks'][name]['calls'] < results['base']['tasks'][name]['calls']
    print({s:r['tasks'] for s,r in results.items()})


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--evidence', type=Path, required=True)
    parser.add_argument('--baseline', type=Path, required=True)
    parser.add_argument('--candidate', type=Path, default=BIN)
    parser.add_argument('--stage-baseline', action='store_true')
    measure(parser.parse_args())
