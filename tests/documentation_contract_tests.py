"""Current implementation claims must track storage. Historical notes keep their version."""
from pathlib import Path
import runpy
import unittest

check_schema_mentions = runpy.run_path(str(Path(__file__).resolve().parents[1] /
                                          'scripts/check-docs.py'))['check_schema_mentions']


class VersionChecks(unittest.TestCase):
    def test_stale_module_claims_only(self):
        text = '物理 schema 19\n历史版本中，物理 schema 17 记录了归属。\n当前物理 schema 20'
        self.assertEqual(list(check_schema_mentions(text, '20')),
                         ['1: stale physical schema 19, expected 20'])


if __name__ == '__main__':
    unittest.main()
