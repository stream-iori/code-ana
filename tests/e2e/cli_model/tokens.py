"""Compare the real CLI outputs for fixed Agent tasks, then replay them in Codex."""
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import shlex
import shutil
import tempfile

from acceptance_support import sha256

from .support import BINARIES, MAIN, Trial, audit, fixtures, runtime, save, verify_audit

TARGETS = {"many": 0.60, "binding": 0.15, "sites": 0.20, "batch": 0.20}
BEFORE_SYMBOL = 'java-core::app::MAIN::p.ReviewTarget#pick(java.lang.Object)'
AFTER_SYMBOL = 'java-core::app::MAIN::p.ReviewTarget#pick(java.lang.String)'
QUESTIONS = {
    'many': ('Give the number of modified, added, deleted and renamed files. '
             'Use the keys modified, added, deleted and renamed.',
             dict(modified=70, added=1, deleted=1, renamed=1)),
    'sites': ('Give the total number of call sites and the sorted list of starting line:column '
              'strings for the sites bound to p.Service#greet. Use the keys total and greet.',
              dict(total=5, greet=['12:9', '13:9'])),
}


def many_files(trial, project, endpoints):
    args = [] if trial.compact else ['--json']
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
                         for row in value['data']['records'][1:])
        if not cursor:
            break
        page = trial.run('many', project, 'compare', '--cursor', cursor,
                         *([] if trial.compact else args))
    assert Counter(row[0] for row in files) == {'M': 70, 'R': 1, 'A': 1, 'D': 1}
    return files, pages


def java_tasks(trial, project, endpoints, plan, verify):
    indexed = json.loads(trial.run('setup', project, 'index', 'build', '--json'))
    args = [] if trial.compact else ['--json']
    trial.run('binding', project, 'compare', '--help')
    compare = trial.run('binding', project, 'compare', *endpoints, *args)
    if trial.compact:
        assert 'graph: observed_current after' in compare
        assert re.search(r'after: src/p/ReviewCaller.java @2:39 world \S+', compare)
        assert BEFORE_SYMBOL not in compare or 'incoming calls resolved' in compare
        assert AFTER_SYMBOL in compare
    else:
        comparison, file = json.loads(compare)['data']['records']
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
        binding = json.loads(checked)['data']['records'][1]
        assert binding['outcome'] == 'target_changed'
        assert [binding[s]['targets'][0]['id'] for s in ('before', 'after')] == [BEFORE_SYMBOL, AFTER_SYMBOL]
        assert [binding[s]['basis']['source'] for s in ('before', 'after')] == ['historical_worker', 'active_graph']

    legacy_sites = json.loads(trial.run('setup', project, 'call-sites', *MAIN,
                                       '--json'))['data']['records']
    assert len(legacy_sites) == 5
    trial.run('sites', project, 'call-sites', '--help')
    sites = trial.run('sites', project, 'call-sites', *MAIN,
                      *([] if trial.compact else []))
    def visible(identity, body):
        if identity in body:
            return True
        digest = hashlib.sha256(identity.encode()).hexdigest()
        return any(digest.startswith(ref) for ref in re.findall(r'@([0-9a-f]{8,64})\b', body))

    for row in legacy_sites:
        at = row['range']
        if isinstance(at, dict):
            at = [at[key] for key in ('begin_line', 'begin_column', 'end_line', 'end_column')]
        position = f"@{at[0]}:{at[1]}–{at[2]}:{at[3]}"
        assert visible(row['id'], sites) and position in sites
        assert all(visible(target['target'], sites) for target in row['call_targets'])
    trial.run('batch', project, 'query', 'batch', '--help')
    batch = trial.run('batch', project, 'query', 'batch', str(plan), *args, project=True)
    if trial.compact:
        assert 'branch sites (call-sites): 5 / 5 complete' in batch
        assert all(visible(site['id'], batch) for site in legacy_sites)
        links = {(int(a), int(b)) for a, b in re.findall(r'link: calls\[(\d+)\] -> sites\[(\d+)\]', batch)}
    else:
        value = json.loads(batch)
        assert not value['data']['partial']
        relations, sites = (branch['data']['records'] for branch in value['data']['branches'])
        links = {(next(i for i, row in enumerate(relations, 1)
                       if link['site_id'] in row['sites'] and
                       all(row[key] == link[key] for key in ('from', 'to', 'kind'))),
                  next(i for i, row in enumerate(sites, 1) if row['id'] == link['site_id']))
                 for link in value['data']['links']}
    assert len(links) == 5
    return sorted(links), indexed['status']['report'], legacy_sites[0]['id']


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
