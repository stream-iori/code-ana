"""Measure all four CLI delivery modes against the mixed execution-region fixture."""
import hashlib
import json
import sys
from pathlib import Path

from multilang_analysis_e2e import PreparedGoMatrix
from product_support import BIN
from support.execution_regions import prepare


def measure(root):
    root.mkdir(parents=True)
    case = PreparedGoMatrix('test_execution_regions')
    results = {}
    try:
        case.setUp()
        prepare(case)
        revision = case.cli('index', 'build', '--prepare', '--full', timeout=180)[1]['revision']
        with case.db(revision) as db:
            owner = db.execute("SELECT caller_id FROM call_site_owners WHERE source_file='python/stock.py' LIMIT 1").fetchone()[0]
        commands = [('search', 'code', 'leaf'), ('search', 'text', 'leaf'),
                    *((op, owner) for op in ('resolve', 'structure', 'calls', 'call-sites', 'source'))]
        for command in commands:
            name = '-'.join(command[:2]) if command[0] == 'search' else command[0]
            results[name] = {}
            for mode, flags in [('text', []), ('detail', ['--detail']), ('json', ['--json']),
                                ('full', ['--json', '--detail'])]:
                args = [*command, *flags, '--max-bytes', '1048576']
                raw = case.cli(*args, text=True, raw=True).encode()
                (root/f'{name}.{mode}').write_bytes(raw)
                results[name][mode] = len(raw)
                if '--json' in flags:
                    response = json.loads(raw)
                    if name != 'search-text':
                        case.assertEqual(response['context']['revision'], revision)
                    if name == 'search-code':
                        case.assertEqual(len(response['data']['records']), 9)
        print(json.dumps(results, indent=2))
        binaries = {p.name: hashlib.sha256(p.read_bytes()).hexdigest()
                    for p in BIN.glob('codeana-*') if p.is_file() and not p.suffix}
        (root/'receipt.json').write_text(json.dumps(dict(bytes=results, binaries=binaries, commands=commands)))
    finally:
        case.doCleanups()


if __name__ == '__main__':
    measure(Path(sys.argv[1]))
