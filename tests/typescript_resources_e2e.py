#!/usr/bin/env python3
"""TypeScript source and record size validation, with head preservation."""
import argparse
import pathlib
import unittest
from typescript_product_support import TypeScriptHarness
from backend_test_support import run_cases


class TypeScriptResources(TypeScriptHarness):
    language = 'typescript'

    def setUp(self):
        super().setUp()
        self.a.write_text(self.a.read_text()+''.join(f'export function generated_{i}() {{ return {i}; }}\n' for i in range(600)))
        self.prepared_config=self.config
        self.index('--prepare','--full')
        self.use_ordinary_inputs()
    def test_captured_source_file_budget_retains_head(self):
        old=self.cli('overview')[1]['revision']
        self.a.write_text('/*'+'x'*(8 << 20)+'*/\nexport const giant = 1;\n')
        self.config=self.prepared_config
        self.write_config()
        _,failed=self.index('--prepare','--full',code=1)
        self.assertEqual(failed['code'],'CAPTURE_FILE_BUDGET',failed)
        self.assertEqual(self.cli('overview')[1]['revision'],old)

    def test_single_graph_row_limit_is_independent_of_total_archive_limit(self):
        old=self.cli('overview')[1]['revision']
        self.a.write_text('/*'+'x'*((8 << 20)-128)+'*/\nexport const giant = 1;\n')
        self.config=self.prepared_config
        self.write_config()
        _,failed=self.index('--prepare','--full',code=1)
        self.assertIn(failed['code'], {'TYPESCRIPT_OUTPUT_LIMIT', 'TYPESCRIPT_INVALID_REQUEST'}, failed)
        self.assertEqual(self.cli('overview')[1]['revision'],old)



def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--evidence',type=pathlib.Path)
    args=parser.parse_args()
    cases=list(unittest.defaultTestLoader.loadTestsFromTestCase(TypeScriptResources))
    return run_cases(cases,['typescript'],{},args.evidence)

if __name__=='__main__':
    raise SystemExit(main())
