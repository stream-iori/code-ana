"""Mutate one fact at a time in the production SQLite schema."""
import sqlite3
import tempfile
import unittest
from pathlib import Path

from graph_product_support import read_graph_snapshot
from product_support import ROOT


class GraphSnapshot(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name)
        path = self.home / 'projects/demo/facts.db'
        path.parent.mkdir(parents=True)
        self.db = sqlite3.connect(path, isolation_level=None)
        self.addCleanup(self.db.close)
        self.db.executescript('PRAGMA page_size=4096; PRAGMA foreign_keys=ON;')
        for name in ('compact-schema.sql', 'live-index.sql'):
            self.db.executescript((ROOT / 'crates/storage/src' / name).read_text())
        self.db.executescript("""
          PRAGMA user_version=22;
          INSERT INTO project_meta(key,value) VALUES ('schema_version','38');
          INSERT INTO live_index VALUES(1,'sample','{}','{}','{}');
          INSERT INTO source_files VALUES(1,'Foo.java');
          INSERT INTO worlds VALUES(1,'main'),(2,'other');
          INSERT INTO graph_comments VALUES(1,'id',1,'hash','app','MAIN',1,'java','java-core',
              'fixture','line',0,6,1,1,1,7,'text','[]','v1','text');
          INSERT INTO graph_comment_links VALUES(1,1,'documents',NULL,7,12,2,1,2,6,'language_rule','v1');
          INSERT INTO graph_nodes(node_pk,id,symbol_id,label,kind,qualified_name,source_file,module,scope)
              VALUES(1,'caller','symbol','foo','method','Foo.foo',1,'app','MAIN');
          INSERT INTO graph_call_site_owners(owner_pk,caller_id,source_file,world) VALUES(1,1,1,1);
          INSERT INTO graph_call_sites(site_pk,stable_hash,owner_pk,begin_line,begin_column,end_line,
              end_column,origin,resolution_status,producer_id) VALUES(1,zeroblob(32),1,1,1,1,2,'user','exact','fixture');
          INSERT INTO external_evidence_values VALUES(1,'first');
          INSERT INTO external_targets(external_pk,external_target_fqn,evidence_pk) VALUES(1,'lib.run',1);
          INSERT INTO graph_call_site_targets VALUES(1,1,NULL,'exact',NULL,'fixture');
        """)

    def snapshot(self):
        return read_graph_snapshot(self.home, 'sample')

    def test_comment_and_link_are_independent(self):
        initial = self.snapshot()
        self.db.execute('DELETE FROM graph_comment_links')
        without_link = self.snapshot()
        self.assertNotEqual(initial, without_link)
        self.db.execute('DELETE FROM graph_comments')
        self.assertNotEqual(without_link, self.snapshot())

    def test_preserves_identity_world_evidence_duplicates_and_null(self):
        for statement in (
            "UPDATE graph_comments SET id='other'",
            "UPDATE graph_call_site_owners SET world=2",
            "UPDATE external_evidence_values SET value='other'",
            "INSERT INTO graph_call_site_targets SELECT * FROM graph_call_site_targets",
            "UPDATE graph_call_site_targets SET confidence=''",
        ):
            with self.subTest(statement=statement):
                before = self.snapshot()
                self.db.execute(statement)
                self.assertNotEqual(before, self.snapshot())

    def test_json_looking_comment_text_keeps_original_bytes(self):
        self.db.execute("""UPDATE graph_comments SET body='{"a":1}'""")
        initial = self.snapshot()
        self.db.execute("""UPDATE graph_comments SET body='{"a": 1}'""")
        self.assertNotEqual(initial, self.snapshot())
