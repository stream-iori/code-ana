#!/usr/bin/env python3
"""Compare the public TypeScript graph produced by paired worker/SDK builds."""

import argparse
import json
from pathlib import Path

from graph_product_support import read_graph_snapshot, graph_json
from typescript_product_support import TypeScriptHarness


class GraphParity(TypeScriptHarness):
    def capture(self):
        self.b.write_text(self.b.read_text().replace(
            'exercise();', '// Unicode line break\u2028exercise();\u2029'))
        prepared = self.index('--prepare', '--full')[1]['revision']
        first = self.snapshot(prepared)
        self.use_ordinary_inputs()
        ordinary = self.index('--full')[1]['revision']
        self.assertEqual(self.snapshot(ordinary), first)
        return first

    def snapshot(self, revision):
        graph = read_graph_snapshot(self.home, revision)
        # The provider's profile hash includes the SDK and private protocol identity.
        with self.db(revision) as db:
            columns = [row[1] for row in db.execute('PRAGMA table_info(index_providers)')]
            profile = columns.index('profile_hash')
        graph['index_providers'] = [
            row[:profile] + row[profile + 1:] for row in graph['index_providers']
        ]
        return {
            'graph': graph,
            'declarations': self.cli('search', 'code', 'greet', '--revision', revision)[0],
            'calls': self.cli('call-sites', 'exercise', '--revision', revision)[0],
            'comments': self.cli('search', 'comments', '库存', '--revision', revision)[0],
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--baseline', type=Path)
    args = parser.parse_args()
    case = GraphParity()
    try:
        case.setUp()
        graph = case.capture()
        normalized = graph_json(graph, ensure_ascii=False, sort_keys=True, indent=2)
        with args.output.open('x') as stream:
            stream.write(normalized + '\n')
        if args.baseline is not None:
            expected = json.loads(args.baseline.read_text())
            actual = json.loads(normalized)
            case.assertEqual(actual.keys(), expected.keys())
            for key in actual['graph']:
                case.assertEqual(actual['graph'][key], expected['graph'][key], key)
            for key in ('declarations', 'calls', 'comments'):
                case.assertEqual(actual[key], expected[key], key)
    finally:
        case.doCleanups()


if __name__ == '__main__':
    main()
