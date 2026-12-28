#!/usr/bin/env python3
"""Actual native product semantics, history and conservative unit updates."""
from product_support import BIN, active_graph
import subprocess
import argparse
import hashlib
import json
import pathlib
import contextlib
import sqlite3
import unittest
from typescript_product_support import TypeScriptHarness
from graph_product_support import read_graph_snapshot
from backend_test_support import run_cases, select_cases


class TypeScriptProduct(TypeScriptHarness):
    def test_reference_roles(self):
        with self.a.open('a') as source:
            source.write('export type Counter = number; export let count: Counter = 0; '
                         'count += 1; count++; count--; count = 2;\n')
        with self.b.open('a') as source:
            source.write('let total = 0; total += 1; total++; total--; total = 2;\n')
        self.index('--prepare')
        def refs(name, group):
            return self.cli('references', name, '--relation', group)[0]
        self.assertEqual([r['relation'] for r in refs('Counter', 'type')], ['uses_type'])
        for variable in ('count', 'total'):
            reads = refs(variable, 'reads')
            writes = refs(variable, 'writes')
            combined = refs(variable, 'reads,writes')
            self.assertEqual([r['relation'] for r in reads], ['reads_writes'] * 3)
            self.assertEqual(len(writes), 4)
            self.assertEqual(len(combined), 4)
            self.assertEqual({r['id'] for r in combined}, {r['id'] for r in reads + writes})

    def test_source_origins_and_scoped_reads(self):
        padding = [f'  // 中文😀 {i}\r\n' for i in range(304)]
        long_call = '  greet(\r\n    1);\r\n'
        body = ''.join(padding[:152]) + long_call + ''.join(padding[152:])
        self.b.write_text(self.b.read_text().replace(
            'greet(1); greet(2);', '\r\n' + body + '  greet(2); greet(3); second(); missing();\r\n'))
        with self.b.open('a') as f:
            f.write('\nfunction second() { return 2; }\n')
        self.index('--prepare')
        sites = self.cli('call-sites','exercise')[0]
        self.assertEqual(len(sites),5)
        site = next(s['id'] for s in sites if s['attributes']['site_range']['begin_line'] != s['attributes']['site_range']['end_line'])
        def read(*options):
            rows, result = self.cli('source', site, *options, '--limit', '1')
            while result.get('cursor'):
                more, result = self.cli('source', '--cursor', result['cursor'])
                rows.extend(more)
            return ''.join(r['text'] for r in rows)
        owner = read('--owner')
        self.assertIn('function exercise', owner)
        self.assertIn(body, owner)
        window = read('--before', '100', '--after', '100')
        self.assertEqual(window, ''.join(padding[52:152]) + long_call + ''.join(padding[152:252]))
        plan = self.root/'pipeline.txt'
        plan.write_text('call-sites exercise\ndispatch\nsource --from target\n')
        rendered = self.cli('query', 'pipeline', plan, raw=True, text=True)
        self.assertEqual(rendered.count('origin ['), 5)
        self.assertEqual(rendered.count('fragment '), 2)
        self.assertIn('next: refine the selector', rendered)
        rows, result = self.cli('query','pipeline',plan,'--limit','1')
        while result.get('cursor'):
            more,result=self.cli('query','pipeline','--cursor',result['cursor'])
            rows.extend(more)
        bodies = [r for r in rows if 'text' in r]
        links = [r for r in rows if 'input_rows' in r]
        self.assertEqual(len(bodies),2,rows)
        self.assertEqual({r['call_site'] for r in links},{s['id'] for s in sites})
        self.assertEqual(sum(bool(r.get('reason')) for r in links),1)
        for row in links:
            self.assertEqual(row['site_evidence']['enumeration'], 'partial' if row['reason'] else 'complete')
        self.assertTrue(all(r['site_evidence']['enumeration']=='not_requested' for r in sites))
        self.assertEqual({r['fragment'] for r in links if r.get('fragment')},{r['fragment'] for r in bodies})
        plan.write_text(json.dumps({'branches':[
            {'name':'site','operation':'source','selector':site,'before':1},
            {'name':'callee','operation':'dispatch','selector':site},
            {'name':'refs','operation':'references','selector':'greet','relation':'all'}]}))
        batch = json.loads(self.cli('query','batch',plan,'--json',raw=True))
        self.assertEqual([b['name'] for b in batch['data']['branches']],['site','callee','refs'])
        self.assertTrue(batch['data']['partial'])
        for branch in batch['data']['branches']:
            self.assertIsNone(branch['error'])
            self.assertTrue(branch['data']['records'])
            self.assertEqual(branch['delivery']['state'], 'complete')
        with self.a.open('a') as source:
            source.write('// changed')
        plan.write_text('call-sites exercise\ndispatch\nsource --from target\n')
        partial = self.cli('query', 'pipeline', plan)[0]
        self.assertEqual(sum('text' in r for r in partial), 1)
        self.assertEqual(sum(r.get('reason') == 'SOURCE_HASH_MISMATCH' for r in partial), 3, partial)

    def test_installed_worker_checks_abi_input_bounds(self):
        sdk = BIN.parent / 'lib/typescript/current'
        probe = subprocess.run([BIN / 'codeana-typescript-worker', '--sdk', sdk, '--abi-check'],
                               text=True, capture_output=True, timeout=45, check=True)
        report = json.loads(probe.stdout)
        self.assertEqual(report['status'], 'passed')
        self.assertIn('TYPESCRIPT_ABI_CHUNK_BOUND', report['case_ids'])
        self.assertIn('TYPESCRIPT_ABI_IDENTITY_CANARY', report['case_ids'])

    def test_declaration_visibility_filters(self):
        with self.a.open('a') as source:
            source.write('\nexport namespace Zone { function insideZone() {} }\n')
        with self.b.open('a') as source:
            source.write('\nfunction moduleOnly() { function nestedOnly() {} nestedOnly(); }\n')
        self.index('--prepare', '--full')
        for label, value in [('moduleOnly', 'module'), ('insideZone', 'namespace'), ('nestedOnly', 'local')]:
            expected, _ = self.cli('search', 'code', label)
            filtered, _ = self.cli('search', 'code', label, '--visibility', value)
            # The qualified name of nestedOnly also matches the enclosing moduleOnly.
            exact = [row for row in expected if row['name'] == label]
            self.assertTrue(exact)
            self.assertEqual(filtered, exact)
            self.assertTrue(all(row['attributes']['visibility'] == value for row in filtered))
            self.assertEqual(self.cli('search', 'code', label, '--visibility', 'crate')[0], [])

    def test_package_declaration_is_bound_without_archiving_its_body(self):
        package = self.script/'node_modules'/'sample'
        package.mkdir(parents=True)
        (package/'package.json').write_text('{"name":"sample","version":"1.0.0","types":"index.d.ts"}')
        declaration = package/'index.d.ts'
        declaration.write_text('export declare function fetch(value: number): number;\n')
        self.a.write_text('import {fetch} from "sample";\nexport function exercise() { return fetch(1); }\nexport function greet(x: number) { return x; }\n')
        self.b.write_text('')
        index, result = self.index('--prepare', '--full')
        digest = hashlib.sha256(declaration.read_bytes()).hexdigest()
        self.assertGreater(index[0]['source_archive']['omitted_instances'], 0)
        self.assertFalse(any((self.home/'blobs').glob(digest+'*')))
        call = self.cli_record('calls', 'exercise', '--revision', result['revision'])
        self.assertTrue(call['to'].startswith('external:'))
        self.assertEqual(call['target_kind'], 'function')
        self.assertEqual(call['target_origin'], dict(kind='js_package', identity='sample', sha256=digest))
        _, text = self.cli('search', 'text', 'fetch', '--path', '**/*.d.ts', '--source-mode', 'archive', '--revision', result['revision'])
        self.assertFalse(text['evidence']['enumeration'])
        self.assertIn('body_not_archived', text['evidence']['reasons'])

    def test_batch_binds_one_of_multiple_real_analysis_worlds(self):
        other = self.project / 'other'
        other.mkdir()
        (other / 'a.ts').write_text('export function greet() { return 17; }\n')
        (other / 'tsconfig.json').write_bytes((self.script / 'tsconfig.json').read_bytes())
        self.config += '''
[[inputs.entries]]
id="other"
language="typescript"
root="other"
manifest="tsconfig.json"
[[modules]]
id="other"
language="typescript"
root="other"
'''
        self.write_config()
        revision = self.index('--prepare', '--full')[1]['revision']
        units = self.ownership(revision)['units']
        self.assertEqual(len({world for unit in units for world in unit['worlds']}), 2)
        app_world = next(unit['worlds'][0] for unit in units if 'app' in unit['modules'])
        plan = self.root / 'worlds.json'
        payload = dict(revision=revision, branches=[
            dict(name='symbol', operation='resolve', selector='greet'),
        ])
        plan.write_text(json.dumps(payload))
        self.assertIn('BATCH_WORLD_REQUIRED', self.cli('query', 'batch', plan, '--json', code=1, raw=True))
        for constraint in (dict(module='app'), dict(world=app_world)):
            plan.write_text(json.dumps(dict(payload, **constraint)))
            result = json.loads(self.cli('query', 'batch', plan, '--json', raw=True))
            self.assertEqual(result['context']['world'], app_world)
            records = result['data']['branches'][0]['data']['records']
            self.assertTrue(records)
            self.assertEqual({record['world'] for record in records}, {app_world})

    def test_frozen_large_source_uses_checkpoints_and_detects_corruption(self):
        tail = 'export function tail() { return "😀"; }'
        self.a.write_bytes(('export function greet(value: number) { return value + 1; }\r\n'
                            '// 😀\r\n' + ' ' * 170000 + '\r\n' + tail + '\r\n').encode())
        first = self.index('--prepare', '--full')[1]['revision']
        recorded = self.a.read_bytes()
        self.a.write_text('export function tail() { return "changed"; }\n')
        ids = {}
        for selector in ('greet', 'tail'):
            matches, _ = self.cli('resolve', selector, '--revision', first)
            ids[selector] = next(record['id'] for record in matches if record['source'] == 'nested/a.ts')
            source, result = self.cli('source', ids[selector], '--source-mode', 'archive', '--revision', first)
            self.assertEqual(result['code'], 'OK')
            self.assertTrue(result['evidence']['enumeration'])
            self.assertEqual(len(source), 1)
        self.assertEqual(source[0]['text'], tail)
        self.assertEqual(source[0]['range'], {
            'begin_line': 4, 'begin_column': 1, 'end_line': 4,
            'end_column': len(tail.encode('utf-16-le')) // 2 + 1,
        })

        digest = hashlib.sha256(recorded).hexdigest()
        checkpoints = active_graph(self.home, first)
        with contextlib.closing(sqlite3.connect(checkpoints)) as db, db:
            db.execute("UPDATE checkpoints SET body=x'fe' WHERE hash=?", (digest,))
        rows, result = self.cli('source', ids['tail'], '--source-mode', 'archive', '--revision', first)
        self.assertEqual(rows, [])
        self.assertEqual(result['code'], 'COMPUTATION_LIMIT')
        self.assertFalse(result['evidence']['enumeration'])

        blob = self.home / 'blobs' / (digest+'.zst')
        self.assertTrue(blob.is_file())
        corrupted = blob.with_suffix('.test-corrupt')
        corrupted.write_bytes(bytes(len(recorded)))
        corrupted.replace(blob)
        plan = self.root / 'batch.json'
        plan.write_text(json.dumps(dict(revision=first, branches=[
            dict(name='worktree', operation='source', selector=ids['tail']),
            dict(name='archive', operation='source', selector=ids['tail'], source_mode='archive'),
            dict(name='resolve', operation='resolve', selector=ids['tail']),
        ])))
        batch = json.loads(self.cli('query', 'batch', plan, '--json', raw=True))
        self.assertTrue(batch['data']['partial'])
        worktree, archive, resolved = batch['data']['branches']
        self.assertEqual(worktree['error']['code'], 'SOURCE_HASH_MISMATCH')
        self.assertEqual(archive['error']['code'], 'BLOB_HASH_MISMATCH')
        self.assertIsNone(resolved['error'])
        self.assertEqual(len(resolved['data']['records']), 1)

    def test_source_reuses_legacy_scan_and_checks_the_selected_origin(self):
        tail = 'export function tail() { return "😀"; }'
        body = ('export function greet() { return 1; }\r\n'
                + ' ' * 74000 + '\r\n' + tail + '\r\n')
        self.a.write_bytes(body.encode())
        revision = self.index('--prepare', '--full')[1]['revision']
        record = self.cli('resolve', 'tail', '--revision', revision)[0][0]
        self.assertNotIn('span', record)
        self.assertEqual(record['attributes']['declaration_range']['begin_line'], 3)
        with contextlib.closing(sqlite3.connect(active_graph(self.home, revision))) as db, db:
            db.execute('DELETE FROM checkpoints')
        rows, result = self.cli('source', record['id'], '--source-mode', 'archive', '--revision', revision)
        self.assertTrue(result['evidence']['enumeration'])
        self.assertEqual(rows[0]['text'], tail)
        self.assertEqual(rows[0]['range']['begin_line'], 3)

        rows, result = self.cli('source', record['id'])
        self.assertEqual(result['code'], 'OK')
        self.assertEqual(rows[0]['text'], tail)
        self.a.write_bytes(body.replace('return 1;', 'return 2;').encode())
        _, result = self.cli('source', record['id'], code=1)
        self.assertEqual(result['code'], 'SOURCE_HASH_MISMATCH')
        outside = self.root / 'outside.ts'
        outside.write_bytes(body.encode())
        self.a.unlink()
        self.a.symlink_to(outside)
        _, result = self.cli('source', record['id'], code=1)
        self.assertEqual(result['code'], 'SOURCE_ESCAPE')
        rows, _ = self.cli('source', record['id'], '--source-mode', 'archive', '--revision', revision)
        self.assertEqual(rows[0]['text'], tail)

    def test_nested_program_cross_tag_calls_source_comments_and_history(self):
        first = self.index('--prepare','--full')[1]['revision']
        self.assertEqual(len(self.catalog()['units']),1)
        ownership = self.ownership(first)['units']
        self.assertEqual(len(ownership),1)
        self.assertEqual(set(ownership[0]['source_languages']),{'javascript','typescript'})
        declarations = self.cli('search', 'code','greet')[0]
        target = next(d for d in declarations if d['name']=='greet' and d['source']=='nested/a.ts')
        source = self.cli('source',target['id'],'--source-mode', 'archive', '--revision',first)[0]
        self.assertTrue(source)
        self.assertIn('nested/a.ts',json.dumps(source))
        self.assertTrue(self.cli('calls',target['id'],'--direction','in')[0])
        self.assertTrue(self.cli('calls','exercise','--direction','out')[0])
        self.assertTrue(self.cli('call-sites','exercise')[0])
        with self.db(first) as db:
            self.assertEqual(db.execute("SELECT count(*) FROM call_site_targets WHERE target_id=?",(target['id'],)).fetchone()[0],2)
            self.assertEqual({row[0] for row in db.execute("SELECT DISTINCT source_file FROM nodes WHERE source_file IS NOT NULL")},{'nested/a.ts','nested/b.js'})
        comments = self.cli('search', 'comments','库存','--limit','1')
        self.assertEqual(len(comments[0]),1)
        self.assertTrue(comments[1]['cursor'])
        retained = self.cli('overview')[1]['revision']
        self.a.write_text('/** 更新库存文档 */\nexport function greet(value: number) { return value + 2; }\n')
        self.index(code=1)
        self.assertEqual(self.cli('overview')[1]['revision'],retained)
        changed = self.index('--prepare')[1]['revision']
        self.assertEqual(next(d for d in self.cli('search', 'code','greet')[0] if d['name']=='greet' and d['source']=='nested/a.ts')['id'],target['id'])
        remaining = self.cli('search', 'comments','--cursor',comments[1]['cursor'],'--limit','100')[0]
        self.assertTrue(remaining)
        self.assert_reclaimed(first)
        self.assertNotEqual(changed,first)

    def test_reprepare_and_ordinary_input_reuse_equal_full_and_delete_to_zero(self):
        first = self.index('--prepare','--full')[1]['revision']
        expected = read_graph_snapshot(self.home, first)
        repeated = self.index('--prepare')[1]
        self.assertEqual(read_graph_snapshot(self.home, repeated['revision']),expected)
        unit = self.catalog()['units'][0]
        self.config = 'schema_version=1\nkind="project"\n'+(self.project/unit['config']['path']).read_text()
        self.write_config()
        (self.project/'.code-ana/inputs.json').unlink()
        ordinary = self.index()[1]['revision']
        self.assertEqual(read_graph_snapshot(self.home, ordinary),expected)
        with contextlib.closing(sqlite3.connect(self.home/'catalog.db')) as db, db:
            events = '\n'.join(row[0] for row in db.execute('SELECT body FROM events'))
        self.assertIn('unit_result '+unit['id']+' reuse',events)
        full = self.index('--full')[1]['revision']
        self.assertEqual(read_graph_snapshot(self.home, full),expected)
        self.config = 'schema_version=1\nkind="project"\n'
        self.write_config()
        empty = self.index()[1]['revision']
        self.assertFalse(self.cli('search', 'code','greet')[0])
        self.assertFalse(self.cli('search', 'comments','库存')[0])
        self.assertTrue(all(not u['sources'] for u in self.ownership(empty)['units']))

    def test_strict_failure_retains_head(self):
        old = self.index('--prepare','--full')[1]['revision']
        _, failed = self.index('--full','--strict',code=3)
        self.assertEqual(failed['publication'],'retained')
        self.assertEqual(self.cli('overview')[1]['revision'],old)
        self.assertTrue(self.cli('doctor')[0][0]['typescript_worker']['binary_present'])


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--evidence',type=pathlib.Path)
    args=parser.parse_args()
    suite=unittest.defaultTestLoader.loadTestsFromTestCase(TypeScriptProduct)
    tests,excluded=select_cases(list(suite),['typescript'])
    return run_cases(tests,['typescript'],excluded,args.evidence)

if __name__=='__main__':
    raise SystemExit(main())
