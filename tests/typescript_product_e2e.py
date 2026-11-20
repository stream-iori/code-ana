#!/usr/bin/env python3
"""Actual native product semantics, history and conservative unit updates."""
import argparse
import hashlib
import json
import pathlib
import sqlite3
import unittest
from typescript_product_support import TypeScriptHarness
from graph_product_support import canonical_graph
from backend_test_support import run_cases, select_cases


class TypeScriptProduct(TypeScriptHarness):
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
        self.assertIn('BATCH_WORLD_REQUIRED', self.cli('query-batch', plan, '--format', 'json', code=1, raw=True))
        for constraint in (dict(module='app'), dict(world=app_world)):
            plan.write_text(json.dumps(dict(payload, **constraint)))
            result = json.loads(self.cli('query-batch', plan, '--format', 'json', raw=True))
            self.assertEqual(result['world'], app_world)
            records = result['branches'][0]['records']
            self.assertTrue(records)
            self.assertEqual({record['owner']['world'] for record in records}, {app_world})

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
            source, result = self.cli('source', ids[selector], '--revision', first)
            self.assertEqual(result['code'], 'OK')
            self.assertTrue(result['evidence']['enumeration'])
            self.assertEqual(len(source), 1)
        self.assertEqual(source[0]['text'], tail)
        self.assertEqual(source[0]['range'], {
            'begin_line': 4, 'begin_column': 1, 'end_line': 4,
            'end_column': len(tail.encode('utf-16-le')) // 2 + 1,
        })

        digest = hashlib.sha256(recorded).hexdigest()
        checkpoints = self.home / 'revisions' / first / 'source-positions.db'
        with sqlite3.connect(checkpoints) as db:
            db.execute("UPDATE checkpoints SET body=x'fe' WHERE hash=?", (digest,))
        rows, result = self.cli('source', ids['tail'], '--revision', first)
        self.assertEqual(rows, [])
        self.assertEqual(result['code'], 'COMPUTATION_LIMIT')
        self.assertFalse(result['evidence']['enumeration'])

        (self.home / 'blobs' / digest).write_bytes(bytes(len(recorded)))
        plan = self.root / 'batch.json'
        plan.write_text(json.dumps(dict(revision=first, branches=[
            dict(name='source', operation='source', selector=ids['tail']),
            dict(name='resolve', operation='resolve', selector=ids['tail']),
        ])))
        batch = json.loads(self.cli('query-batch', plan, '--format', 'json', raw=True))
        self.assertTrue(batch['partial'])
        self.assertEqual(batch['branches'][0]['result']['code'], 'BLOB_HASH_MISMATCH')
        self.assertEqual(batch['branches'][1]['result']['code'], 'OK')
        self.assertEqual(len(batch['branches'][1]['records']), 1)

    def test_source_reuses_legacy_scan_and_checks_the_selected_origin(self):
        tail = 'export function tail() { return "😀"; }'
        body = ('export function greet() { return 1; }\r\n'
                + ' ' * 74000 + '\r\n' + tail + '\r\n')
        self.a.write_bytes(body.encode())
        revision = self.index('--prepare', '--full')[1]['revision']
        record = self.cli('resolve', 'tail', '--revision', revision)[0][0]
        self.assertIsNone(record['span'])
        (self.home / 'revisions' / revision / 'source-positions.db').unlink()
        rows, result = self.cli('source', record['id'], '--revision', revision)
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
        rows, _ = self.cli('source', record['id'], '--revision', revision)
        self.assertEqual(rows[0]['text'], tail)

    def test_nested_program_cross_tag_calls_source_comments_and_history(self):
        first = self.index('--prepare','--full')[1]['revision']
        self.assertEqual(len(self.catalog()['units']),1)
        ownership = self.ownership(first)['units']
        self.assertEqual(len(ownership),1)
        self.assertEqual(set(ownership[0]['source_languages']),{'javascript','typescript'})
        declarations = self.cli('search-code','greet')[0]
        target = next(d for d in declarations if d['name']=='greet' and d['source']=='nested/a.ts')
        source = self.cli('source',target['id'],'--revision',first)[0]
        self.assertTrue(source)
        self.assertIn('nested/a.ts',json.dumps(source))
        self.assertTrue(self.cli('calls',target['id'],'--direction','in')[0])
        self.assertTrue(self.cli('calls','exercise','--direction','out')[0])
        self.assertTrue(self.cli('call-sites','exercise')[0])
        with self.db(first) as db:
            self.assertEqual(db.execute("SELECT count(*) FROM call_site_targets WHERE target_id=?",(target['id'],)).fetchone()[0],2)
            self.assertEqual({row[0] for row in db.execute("SELECT DISTINCT source_file FROM nodes WHERE source_file IS NOT NULL")},{'nested/a.ts','nested/b.js'})
        comments = self.cli('search-comments','库存','--max-records','1')
        self.assertEqual(len(comments[0]),1)
        self.assertTrue(comments[1]['cursor'])
        original = canonical_graph(self,first)
        archived = self.cli('snapshot','before','--kind','analysis')[1]['revision']
        retained = self.cli('overview')[1]['revision']
        self.a.write_text('/** 更新库存文档 */\nexport function greet(value: number) { return value + 2; }\n')
        self.index(code=1)
        self.assertEqual(self.cli('overview')[1]['revision'],retained)
        changed = self.index('--prepare')[1]['revision']
        self.assertEqual(next(d for d in self.cli('search-code','greet')[0] if d['name']=='greet' and d['source']=='nested/a.ts')['id'],target['id'])
        self.cli('snapshot','after','--kind','analysis')
        self.assertTrue(self.cli('diff','--base','before','--target','after')[0])
        remaining = self.cli('search-comments','--cursor',comments[1]['cursor'],'--max-records','100')[0]
        self.assertTrue(remaining)
        self.assertEqual(canonical_graph(self,archived),original)
        self.assert_reclaimed(first)
        self.a.unlink()
        self.assertTrue(self.cli('source',target['id'],'--revision','snapshot:before')[0])
        self.assertTrue(self.cli('search-comments','库存文档','--revision','snapshot:before')[0])
        self.assertNotEqual(changed,first)

    def test_reprepare_and_ordinary_input_reuse_equal_full_and_delete_to_zero(self):
        first = self.index('--prepare','--full')[1]['revision']
        expected = canonical_graph(self,first)
        self.cli('snapshot','before','--kind','analysis')
        repeated = self.index('--prepare')[1]
        self.assertEqual(canonical_graph(self,repeated['revision']),expected)
        unit = self.catalog()['units'][0]
        self.config = 'schema_version=1\nkind="project"\n'+(self.project/unit['config']['path']).read_text()
        self.write_config()
        (self.project/'.code-ana/inputs.json').unlink()
        ordinary = self.index()[1]['revision']
        self.assertEqual(canonical_graph(self,ordinary),expected)
        with sqlite3.connect(self.home/'catalog.db') as db:
            events = '\n'.join(row[0] for row in db.execute('SELECT body FROM events'))
        self.assertIn('unit_result '+unit['id']+' reuse',events)
        full = self.index('--full')[1]['revision']
        self.assertEqual(canonical_graph(self,full),expected)
        self.config = 'schema_version=1\nkind="project"\n'
        self.write_config()
        empty = self.index()[1]['revision']
        self.assertFalse(self.cli('search-code','greet')[0])
        self.assertFalse(self.cli('search-comments','库存')[0])
        self.assertTrue(self.cli('search-code','greet','--revision','snapshot:before')[0])
        self.assertTrue(all(not u['sources'] for u in self.ownership(empty)['units']))

    def test_strict_failure_retains_head_and_reports_known_account(self):
        old = self.index('--prepare','--full')[1]['revision']
        _, failed = self.index('--full','--strict',code=3)
        self.assertEqual(failed['publication'],'retained')
        self.assertEqual(self.cli('overview')[1]['revision'],old)
        report = self.cli('report',failed['report'])[0][0]
        coordinator = report['analysis_resources']['coordinator']
        self.assertTrue(coordinator['complete'])
        self.assertEqual([s['allocation']['language'] for s in coordinator['languages']],['typescript'])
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
