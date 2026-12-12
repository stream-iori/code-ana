#!/usr/bin/env python3
"""All language pairs and one three-language comment publication use the same planner."""
import unittest
from python_product_support import PythonHarness
from support import rust
from product_support import ProductHarness, ROOT, FIX


def rust_comments(project):
    source=project/'core/src/api.rs'
    fixture=FIX/'rust/comment-indexing/comments.rs'
    if not fixture.exists(): fixture=ROOT/'fixtures/rust/comment-indexing/comments.rs'
    source.write_bytes(source.read_bytes()+b'\n'+fixture.read_bytes().replace(b'//!',b'//',1))


def java_comments(project):
    source=project/'src/p/CommentInventory.java'
    source.write_text('package p;\n/** 混合库存文档 */\nclass CommentInventory {\n/** 混合库存方法 */\nvoid reserve() { // 混合库存检查\n}\n}\n')


def assert_languages(test,expected):
    rows,terminal=test.cli('search', 'comments','库存','--limit','100','--max-bytes','1048576','--strict')
    test.assertTrue(terminal['evidence']['semantic'],terminal['evidence'])
    test.assertEqual({r['comment']['language'] for r in rows},set(expected))
    for row in rows:
        test.assertTrue(row['comment']['source_hash'])
        test.assertNotIn('source', row)
        for link in row['links']:
            test.assertEqual(link['comment'],row['comment']['id'])


class PythonMixedComments(PythonHarness):
    prepare=PythonHarness.prepare_comment_fixture

    def test_python_rust_comments(self):
        self.prepare(); self.add_rust(); rust_comments(self.project); self.export()
        self.cli('index', 'build','--full',timeout=180)
        assert_languages(self,{'python','rust'})

    def test_python_java_then_three_languages(self):
        self.prepare(); self.add_java(); java_comments(self.project)
        config=self.project/'.code-ana/config.toml'
        config.write_text(config.read_text()+'\n[resources.index]\n')
        self.export(); self.cli('index', 'build','--full',timeout=180)
        assert_languages(self,{'python','java'})
        self.add_rust();rust_comments(self.project);self.export()
        first=self.cli('index', 'build','--full',timeout=180)[1]['revision']
        assert_languages(self,{'python','java','rust'})
        before=self.cli('search', 'comments','库存','--limit','100','--max-bytes','1048576')[0]
    def test_java_rust_comments(self):
        config=self.project/'.code-ana/config.toml'
        config.write_text('schema_version=1\nkind="project"\n[resources.index]\n')
        self.add_java()
        self.add_rust()
        java_comments(self.project)
        rust_comments(self.project)
        rust.exporter.export(self.project,self.project/'.code-ana/rust-inputs.json')
        self.cli('index', 'build','--full',timeout=180)
        assert_languages(self,{'java','rust'})

if __name__=='__main__':
    unittest.main()
