"""Measure rendered text, gRPC response bodies and physical frozen pages."""
from collections import Counter
import json
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile

from acceptance_support import sha256
from product_support import ROOT

from .support import BINARIES, MAIN, Trial, audit, fixtures, runtime, save, verify_audit


LIMITS = {'dispatch': .50, 'trace': .15, 'batch': .10, 'sites': .10, 'text': .08}
SCOPE = 'java-core::app::MAIN::p.'
QUESTIONS = {
    'dispatch': ('How many possible candidates and resolved-only candidates are shown? '
                 'Use keys possible and resolved.', dict(possible=12, resolved=1)),
    'trace': ('Give the ordered method names, without parentheses or class names, '
              'for the path from start to leaf. Use key methods.',
              dict(methods=['start', 'hop1', 'hop2', 'leaf'])),
    'batch': ('How many call relations and call sites are delivered, and how many '
              'links are printed? Use keys relations, sites and links.',
              dict(relations=4, sites=5, links=5)),
    'sites': ('Give the total call sites and the sorted starting line:column '
              'strings bound to p.Service#greet. Use keys total and greet.',
              dict(total=5, greet=['12:9', '13:9'])),
    'text': ('Give the total number of matching lines across both pages. '
             'Use key matches.', dict(matches=150)),
}
PROBE = '''
const fs = require('node:fs');
const h2 = require('node:http2');
const endpoint = JSON.parse(fs.readFileSync(process.argv[1], 'utf8'));
const message = fs.readFileSync(0);
const prefix = Buffer.alloc(5);
prefix.writeUInt32BE(message.length, 1);
const session = h2.connect(endpoint.address);
const request = session.request({
  ':method': 'POST', ':path': '/codeana.v1.TaskService/Query',
  authorization: endpoint.token, 'content-type': 'application/grpc', te: 'trailers',
});
let status;
request.on('response', headers => status = headers['grpc-status']);
request.on('trailers', headers => status = headers['grpc-status']);
request.on('data', chunk => process.stdout.write(chunk));
request.on('end', () => {
  session.close();
  if (status !== '0') {
    process.stderr.write('gRPC status ' + status);
    process.exitCode = 1;
  }
});
request.end(Buffer.concat([prefix, message]));
'''


def query_message(project, operation, selector, options):
    # Encode through the same schema as the product. No numeric field table.
    read = dict(selector=selector, scope="ALL", direction="out", **options)
    payload = ' '.join(f'{key}: {json.dumps(value)}' for key, value in read.items())
    command = operation.replace('-', '_')
    presentation = 'output_format: "compact_text"' if operation == 'call-sites' else ''
    message = (
        f'query {{ request_id: "space-acceptance" project: {json.dumps(str(project.resolve()))} '
        f'max_records: 100 max_output_bytes: 32768 deadline_seconds: 120 {presentation} '
        f'{command} {{ {payload} }} }}')
    return subprocess.run(
        ['protoc', '--encode=codeana.v1.QueryInput', 'codeana/v1/task.proto'],
        cwd=ROOT/'proto', input=message.encode(), capture_output=True, check=True).stdout


def grpc_body(trial, project, operation, selector, options):
    request = query_message(project, operation, selector, options)
    body = subprocess.run(
        ['node', '-e', PROBE, str(trial.home/'endpoint.json')],
        input=request, capture_output=True, timeout=120, check=True).stdout
    (trial.root/f'{operation}.grpc').write_bytes(body)
    frames, position = [], 0
    while position < len(body):
        flag, length = struct.unpack_from('>BI', body, position)
        assert flag == 0 and 0 < length <= len(body) - position - 5
        frames.append(body[position + 5])
        position += 5 + length
    assert frames and frames[-1] == 0x22, frames
    expected = 0x1a
    assert frames[:-1] and set(frames[:-1]) == {expected}, frames
    return dict(bytes=len(body), frames=len(frames))


def make_fixtures(root):
    _, _, java, endpoints = fixtures(root)
    (java/'src/p/Space.java').write_text(
        'package p; class Space { int start(){return hop1();} int hop1(){return hop2();}'
        'int hop2(){return leaf();} int leaf(){return 1;} }\n'
        'interface Runner { void work(); } class RunnerUse { void invoke(Runner r){r.work();}}\n'
        + ''.join(f'class R{n:02} implements Runner {{public void work(){{}}}}\n'
                  for n in range(12)))
    text = root/'text'
    conf = text/'.code-ana'
    conf.mkdir(parents=True)
    (conf/'config.toml').write_text('schema_version=1\nkind="project"\n')
    (text/'repeated.txt').write_text(''.join(
        f'needle row {n:03} with one ordinary source line and a marker.\n' for n in range(150)))
    return java, endpoints, text


def trace_lines(text):
    nodes = dict(re.findall(r'^  (\d+) (\S+)$', text, re.M))
    return [re.sub(r'(?<!\S)(?:@(\d+)|\[(\d+)\])(?=\s|$)', lambda m: nodes[m[1] or m[2]], line)
            if ' → ' in line else line
            for line in text.splitlines() if not line.startswith('revision: ')]


def dispatch_rows(text):
    rows, references = [], {}
    for line in text.splitlines():
        if line.startswith('call: '):
            metadata, references = [line], {}
        elif match := re.fullmatch(r'  (@p\d+): (\S+)', line):
            references[match[1]] = match[2]
        elif line.startswith(('  algorithm: ', '  analysis: ', '  world: ')):
            metadata.append(line)
        elif line.startswith('  candidate: '):
            rows.append([*metadata, line])
        elif match := re.fullmatch(r'\s+(?:type-)?proof: (\S+)', line):
            if match[1] != '[]':
                rows[-1].append('proof: ' + references.get(match[1], match[1]))
        elif line.startswith(('  ', '    ')):
            rows[-1].append(line.strip())
    return rows


def site_rows(text):
    rows, shared = [], []
    collecting = False
    for line in text.splitlines():
        if line.startswith(('world: ', 'file: ', 'caller: ')):
            shared, collecting = [], False
        elif line == '  site-fields:':
            shared, collecting = [], True
        elif line == '  site-fields: {}':
            shared, collecting = [], False
        elif re.match(r'^  (?:\[\d+\] )?call_site ', line):
            collecting = False
            rows.append((line, shared.copy()))
        elif line.startswith('    '):
            (shared if collecting else rows[-1][1]).append(line)
    return [(header, sorted(fields)) for header, fields in rows]


def batch_rows(text):
    calls, sites = text.split('branch sites (call-sites):', 1)
    definitions = dict(re.findall(r'^  \[(\d+)\] call_site .* (call-site:[a-f0-9]+|@[0-9a-f]{8,64})$',
                                  sites, re.M))
    links = re.findall(r'^link: (.+)$', sites, re.M)
    calls = re.sub(r'sites\[(\d+)\]', lambda match: definitions[match[1]], calls)
    calls = re.sub(r'^revision: .*\n', '', calls, flags=re.M)
    return calls, site_rows(sites), links


def pages(trial, project, args, task, structured=False):
    opts = ('--json') if structured else ()
    response = trial.run(task, project, *args, *opts)
    texts, records, page_bytes = [], [], 0
    while True:
        if structured:
            value = json.loads(response)
            records.extend(value['data']['records'])
            cursor = value['delivery']['cursor']
        else:
            match = re.search(r'^cursor: (\S+)', response, re.M)
            cursor = match[1] if match else ''
            texts.append(response)
            if cursor and not page_bytes:
                page_bytes = (trial.home/'pages'/f'{cursor.rsplit(":", 1)[0]}.db').stat().st_size
        if not cursor:
            break
        response = trial.run(task, project, 'search', 'text', '--cursor', cursor)
    return records if structured else (texts, page_bytes)


def expand_hits(texts):
    def intervals(match):
        positions = []
        for item in match[1].split(','):
            first, sep, last = item.partition('-')
            positions.extend(range(int(first), int(last) + 1) if sep else (int(first),))
        return ' matches:' + ','.join(map(str, positions))
    return [re.sub(r'^cursor: \S+', 'cursor: <page>', re.sub(
        r' matches:([0-9,-]+)', intervals, text), flags=re.M) for text in texts]


def measure_trial(trial, java, endpoints, text, plan, encoding):
    indexed = json.loads(trial.run('setup', java, 'index', 'build', '--json'))
    query = lambda project, *argv: json.loads(trial.run(
        'typed', project, *argv, '--json', project=argv[:2] == ('query','batch')))
    anchor = query(java, 'call-sites', 'invoke')['data']['records'][0]['id']
    dispatch_args = ('dispatch', anchor, '--algorithm', 'cha', '--analysis-world', 'workspace-closed')
    trace_args = ('trace', 'start', '--target', 'leaf', '--depth', '4')
    text_args = ('search', 'text', 'needle', '--path', 'repeated.txt', '--context', '3', '--limit', '100')
    for name, command in [('dispatch', 'dispatch'), ('trace', 'trace'), ('batch', 'query batch'),
                          ('sites', 'call-sites'), ('text', 'search text')]:
        trial.run(name, java, *command.split(), '--help')
    dispatch = trial.run('dispatch', java, *dispatch_args)
    trace = trial.run('trace', java, *trace_args)
    batch = trial.run('batch', java, 'query', 'batch', plan, project=True)
    sites = trial.run('sites', java, 'call-sites', *MAIN)
    searched, page_bytes = pages(trial, text, text_args, 'text')
    proofs = query(java, *dispatch_args)['data']['records']
    assert Counter(record['candidate'] for record in proofs) == {'possible': 12, 'resolved': 1}
    trace_records = query(java, *trace_args)['data']['records']
    assert trace_records[0]['nodes'] == [SCOPE + 'Space#' + node + '()'
                                        for node in ('start', 'hop1', 'hop2', 'leaf')]
    site_records = query(java, 'call-sites', *MAIN)['data']['records']
    batch_records = query(java, 'query', 'batch', plan)
    found = pages(trial, text, text_args, 'typed', structured=True)
    assert len(found) == 150 and [record['line'] for record in found] == list(range(1, 151))
    outputs = dict(dispatch=[dispatch], trace=[trace], batch=[batch], sites=[sites], text=searched)
    stats = {name: sha256(trial.binary/name) for name in BINARIES}
    stats['tasks'] = {}
    for name, values in outputs.items():
        transcript, size, calls = trial.collect(name, [plan] if name == 'batch' else [])
        stats['tasks'][name] = dict(tokens=len(encoding.encode_ordinary(transcript)),
                                    stdout_tokens=sum(len(encoding.encode_ordinary(value)) for value in values),
                                    stdout_bytes=size, calls=calls)
    stats['grpc'] = {
        'search-text': grpc_body(trial, text, 'search-text', 'needle', {'paths': 'repeated.txt', 'text_context': 3}),
        'call-sites': grpc_body(trial, java, 'call-sites', 'main', {}),
        'resolve': grpc_body(trial, java, 'resolve', 'main', {}),
    }
    stats['frozen_page_bytes'] = page_bytes
    stats['audit'] = audit(trial, java, endpoints, plan, indexed['status']['report'], site_records[0]['id'])
    typed = [proofs, trace_records, site_records, found,
             [branch['data']['records'] for branch in batch_records['data']['branches']], batch_records['data']['links']]
    observed = [dispatch_rows(dispatch), trace_lines(trace), batch_rows(batch),
                site_rows(sites), expand_hits(searched)]
    return stats, typed, observed


def measure(args):
    import tiktoken

    assert tiktoken.__version__ == '0.12.0'
    encoding = tiktoken.get_encoding('o200k_base')
    root = args.evidence.resolve()
    root.mkdir(parents=True)
    java, endpoints, text_fixture = make_fixtures(root)
    plan = root/'batch.json'
    save(plan, dict(branches=[dict(name=name, operation=operation, selector='main', direction='out')
                              for name, operation in [('calls', 'calls'), ('sites', 'call-sites')]],
                    join={'calls': 'calls', 'call_sites': 'sites'}, request_id='cli-space-fixture'))
    stats, typed, observed = {}, {}, {}
    with tempfile.TemporaryDirectory(prefix='codeana-space-', dir='/tmp') as homes:
        text = Path(homes)/'text'
        shutil.copytree(text_fixture, text)
        for label, binary in [('base', args.baseline), ('head', args.candidate)]:
            with runtime(args, root, label, binary) as executable:
                trial = Trial(root/label, Path(homes)/label, executable, compact=True)
                try:
                    stats[label], typed[label], observed[label] = measure_trial(
                        trial, java, endpoints, text, plan, encoding)
                    save(trial.root/'typed-evidence.json', typed[label])
                    save(trial.root/'expanded-evidence.json', observed[label])
                finally:
                    if (trial.home/'endpoint.json').exists():
                        trial.run('cleanup', java, 'daemon', 'stop')
                    if (trial.home/'logs').exists():
                        shutil.copytree(trial.home/'logs', trial.root/'logs')
    base, head = stats['base'], stats['head']
    reductions = {name: 1 - head['tasks'][name]['stdout_tokens']/base['tasks'][name]['stdout_tokens']
                  for name in LIMITS}
    totals = [sum(task['tokens'] for task in side['tasks'].values()) for side in (base, head)]
    grpc = {name: 1 - head['grpc'][name]['bytes']/baseline['bytes']
            for name, baseline in base['grpc'].items()}
    frozen = 1 - head['frozen_page_bytes']/base['frozen_page_bytes']
    receipt = dict(**stats, stdout_reductions=reductions, transcript_token_totals=totals,
                   grpc_reductions=grpc, frozen_reduction=frozen,
                   typed_equal=typed['base'] == typed['head'],
                   expanded_equal=observed['base'] == observed['head'])
    save(root/'receipt.json', receipt)
    assert receipt['typed_equal']
    assert receipt['expanded_equal']
    changes = {
        'dispatch': dispatch_rows,
        'trace': trace_lines,
        'query-batch': batch_rows,
        'search-text': lambda data: expand_hits([data]),
    }
    for action, expand in changes.items():
        outputs = [(root/label/(stats[label]['audit'][action]['file'] + '.stdout')).read_text()
                   for label in ('base', 'head')]
        assert expand(outputs[0]) == expand(outputs[1]), action
    receipt['unchanged_default_actions'] = verify_audit(root, stats, changes)
    save(root/'receipt.json', receipt)
    for name, minimum in LIMITS.items():
        assert reductions[name] >= minimum, (name, reductions[name])
        assert head['tasks'][name]['calls'] <= base['tasks'][name]['calls']
    assert 1 - totals[1]/totals[0] >= .15, totals
    assert grpc['search', 'text'] >= .70 and grpc['call-sites'] >= .50, grpc
    assert frozen >= .75, frozen
    print(json.dumps(dict(stdout=reductions, totals=totals, grpc=grpc, frozen=frozen), indent=2))
