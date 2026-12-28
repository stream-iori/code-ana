"""One cross-language oracle. No fixture source is executed."""
import json
import re
import hashlib

from graph_product_support import read_graph_snapshot

SOURCES = {
    'java/src/main/java/Stock.java': '''public class Stock {
 static int value = leaf(1);
 int other = leaf(2);
 static { leaf(3); }
 { leaf(4); }
 static int leaf(int x) { return x; }
}''',
    'rust/src/lib.rs': '''const fn leaf(x: i32) -> i32 { x }
const VALUE: i32 = leaf(1);
pub fn outer() { leaf(2); let _f = || leaf(3); let _later = async { leaf(4) }; }
''',
    'python/stock.py': '''def leaf(x: int) -> int:
    return x
def outer(n: int = leaf(1)) -> int:
    # 😀
    nested = lambda: leaf(2)
    return leaf(3)
''',
    'go/stock.go': '''package stock
func leaf(x int) int { return x }
var A, B = leaf(1), leaf(2)
func init(){ leaf(3) }
func init(){ leaf(4) }
''',
    'script/b.js': '''function leaf(x){ return x; }
const value = leaf(1);
class Box { value = leaf(2); static { leaf(3); } }
export function outer() { leaf(4); return () => leaf(5); }
''',
    'script/a.ts': '''function leaf(x: number){ return x; }
export enum Mode { Default = leaf(1) }
export function outer(n = leaf(2)) { leaf(3); return () => leaf(4); }
''',
}


def prepare(case):
    case.prepare_fixture()
    for path, source in SOURCES.items():
        (case.project/path).write_bytes(source.replace('\n', '\r\n').encode())


def verify(case):
    prepare(case)
    first = case.cli('index', 'build', '--prepare', '--full', timeout=180)[1]['revision']
    with case.db(first) as db:
        rows = list(db.execute("""SELECT o.source_file, o.caller_id, n.label, n.declaration_kind
            FROM call_sites s JOIN call_site_owners o USING(owner_pk)
            JOIN nodes n ON n.id=o.caller_id
            ORDER BY o.source_file,s.begin_line,s.begin_column"""))
    for path, source in SOURCES.items():
        with case.subTest(path=path):
            callers = [(owner, label, kind) for file, owner, label, kind in rows if file == path]
            case.assertEqual(len(callers), source.count('leaf(')-1, callers)
            case.assertEqual(len(set(c[0] for c in callers)), len(callers), callers)
            if path.endswith('.go'):
                case.assertEqual([c[1] for c in callers[:2]], ['A', 'B'])
            for number, (owner, label, kind) in enumerate(callers, 1):
                site = case.cli_record('call-sites', owner, '--revision', first)
                case.assertEqual(site['caller'], owner)
                expression = case.cli_record('source', site['id'])
                case.assertEqual(expression['range'], site['attributes']['site_range'])
                case.assertEqual(expression['text'], f'leaf({number})')
                enclosing = case.cli_record('source', site['id'], '--owner')['text']
                case.assertIn(expression['text'], enclosing)
                declaration = case.cli_record('resolve', owner)
                attrs = declaration['attributes']
                case.assertIn('declaration_range', attrs)
                case.assertNotIn('parent', declaration)
                if kind in ('source_region', 'initializer'):
                    case.assertIn('lexical_parent', declaration)
                    case.assertEqual(attrs['region_range'], attrs['declaration_range'])
                    case.assertNotIn('name_range', attrs)
                if label in ('A', 'B', 'outer'):
                    case.assertIn('name_range', attrs)
                calls = case.cli('calls', owner)[0]
                case.assertEqual([s['id'] for call in calls for s in call['locations']], [site['id']])
                case.assertTrue(all(call['from'] == owner for call in calls))
                if number == 1:
                    pipeline = case.home/'regions.plan'
                    pipeline.write_text(f"call-sites {owner}\nsource\n")
                    records = case.cli('query', 'pipeline', pipeline, '--revision', first)[0]
                    case.assertEqual([r['text'] for r in records if 'text' in r], [expression['text']])
                    batch = case.home/'regions.json'
                    batch.write_text(json.dumps(dict(revision=first, world=site["owner"]["world"], branches=[
                        dict(name='site', operation='source', selector=site['id'])])))
                    answer = json.loads(case.cli('query', 'batch', batch, '--json', raw=True))
                    [fragment] = answer['data']['branches'][0]['data']['records']
                    for key in ('text', 'range', 'path'):
                        case.assertEqual(fragment[key], expression[key])
                if path.endswith('.py') and label == 'outer':
                    children = case.cli('structure', owner)[0]
                    case.assertTrue({c[0] for c in callers} <= {row['id'] for row in children})
                    case.assertIn('def outer',enclosing)
                    case.assertIn('😀',enclosing)
    text = case.cli('search', 'code', 'leaf', text=True, raw=True)
    references = re.findall(r'@([0-9a-f]{8,64})\b', text)
    case.assertEqual(len(references), 9, text)
    for ref in references:
        entity = case.cli_record('resolve', '@'+ref, '--unique', '--revision', first)
        case.assertTrue(hashlib.sha256(entity['id'].encode()).hexdigest().startswith(ref))
        case.assertNotEqual(entity.get('signature'), entity['id'])
    by_location = case.cli_record('resolve', 'python/stock.py:3:5', '--unique')
    case.assertEqual(by_location['name'], 'outer')
    case.assertEqual(case.cli_record('resolve', 'stock.outer', '--unique')['id'], by_location['id'])
    before = read_graph_snapshot(case.home, first)
    same = case.cli('index', 'build', timeout=180)[1]['revision']
    case.assertEqual(before, read_graph_snapshot(case.home, same))
    for path in SOURCES:
        if path.endswith('.rs'):
            (case.project/path).write_text('pub fn outer() {}\n')
        if path.endswith('.py'):
            (case.project/path).write_text('def outer(): pass\n')
    delta = case.cli('index', 'build', '--prepare', timeout=180)[1]['revision']
    expected = read_graph_snapshot(case.home, delta)
    with case.db(delta) as db:
        remaining = db.execute("""SELECT count(*) FROM call_site_owners
            WHERE source_file IN ('rust/src/lib.rs','python/stock.py')""").fetchone()[0]
        case.assertEqual(remaining, 0)
    full = case.cli('index', 'build', '--full', timeout=180)[1]['revision']
    case.assertEqual(expected, read_graph_snapshot(case.home,full))
