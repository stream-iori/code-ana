#!/usr/bin/env python3
"""Comment scope/world removal and language disable use the existing index planner."""
from product_support import active_graph, active_revisions
import contextlib
import json
import sqlite3
import subprocess
import unittest
from support.java_comments import JavaCommentsHarness
from python_product_support import PythonHarness
from support import rust
from product_support import JavaProductHarness


class JavaWorldRemoval(JavaCommentsHarness):

    def test_scopes_modules_world_filters_and_removed_source_world(self):
        self.prepare_comments()
        config = self.project / '.code-ana/config.toml'
        base = config.read_text().replace('scopes = ["MAIN"]', 'scopes = ["MAIN", "TEST"]')
        config.write_text(base + '\n[[modules.source_roots]]\npath="testsrc"\nscope="TEST"\n')
        path = self.project / 'testsrc/p/TestScope.java'
        path.parent.mkdir(parents=True)
        path.write_text('package p;\n/** 测试世界文档 */\nclass TestScope {}\n')
        _, first = self.cli('index', 'build', '--full', timeout=180)
        revision = first['revision']
        test = self.cli('search', 'comments', '测试世界文档', '--scope', 'TEST')[0]
        self.assertEqual(len(test), 1)
        world = test[0]['comment']['world']
        self.assertFalse(self.cli('search', 'comments', '测试世界文档', '--scope', 'MAIN')[0])
        self.assertEqual(len(self.cli('search', 'comments', '测试世界文档', '--world', world)[0]), 1)
        self.assertFalse(self.cli('search', 'comments', '库存', '--world', world)[0])
        self.assertFalse(self.cli('search', 'comments', '测试世界文档', '--module', 'absent')[0])
        config.write_text(base)
        _, removed = self.cli('index', 'build', timeout=180)
        self.assertNotEqual(removed['revision'], revision)
        self.assertFalse(self.cli('search', 'comments', '测试世界文档')[0])
        remaining, evidence = self.cli('search', 'comments', '库存')
        self.assertTrue(remaining)
        self.assertTrue(evidence['evidence']['semantic'], evidence['evidence'])
        with contextlib.closing(sqlite3.connect(active_graph(self.home, removed['revision']))) as db:
            self.assertFalse(db.execute('SELECT 1 FROM comments WHERE world=?', (world,)).fetchall())
            self.assertFalse(db.execute('PRAGMA foreign_key_check').fetchall())


class DisabledJava(rust.RustHarness):
    def test_disabled_java_removes_comments_while_rust_remains_and_can_restore(self):
        user = self.home / 'config.toml'
        if not user.exists():
            user.write_text('schema_version=1\nkind="user"\n[limits]\n')
        # Explicit Rust inputs bypass ignore discovery; isolate the newly added Java sources too.
        subprocess.run(['git', 'init', '--quiet'], cwd=self.project, check=True, capture_output=True)
        PythonHarness.add_java(self)
        (self.project/'src/p/CommentOwner.java').write_text('package p;\n/** 语言停用文档 */\nclass CommentOwner {}\n')
        config = self.project / '.code-ana/config.toml'
        config.write_text(config.read_text() + '\n[resources.index]\n')
        rust.exporter.export(self.project, self.project/'.code-ana/rust-inputs.json')
        _, first = self.cli('index', 'build', '--full', timeout=180)
        self.assertEqual(len(self.cli('search', 'comments', '语言停用文档')[0]), 1)
        config = self.project / '.code-ana/config.toml'
        original = config.read_text()
        disabled = original.replace('[languages.java]\nenabled = true', '[languages.java]\nenabled = false')
        self.assertNotEqual(disabled, original)
        config.write_text(disabled)
        _, rejected = self.cli('index', 'build', code=1, timeout=180)
        self.assertIn('MODULE_LANGUAGE_NOT_ENABLED', rejected['code'])
        self.assertIn(first['revision'], active_revisions(self.home))
        # Existing strict configuration requires disabled languages' explicit modules to be removed.
        config.write_text(disabled.split('\n[[modules]]', 1)[0] + '\n[resources.index]\n')
        _, current = self.cli('index', 'build', timeout=180)
        self.assertFalse(self.cli('search', 'comments', '语言停用文档')[0])
        with self.db(current['revision']) as db:
            self.assertGreater(db.execute("SELECT count(*) FROM nodes WHERE language='rust'").fetchone()[0], 0)
            self.assertEqual(db.execute("SELECT count(*) FROM comments WHERE language='java'").fetchone()[0], 0)
        config.write_text(original)
        self.cli('index', 'build', timeout=180)
        self.assertEqual(len(self.cli('search', 'comments', '语言停用文档')[0]), 1)


if __name__ == '__main__':
    unittest.main()
