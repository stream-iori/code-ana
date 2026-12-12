#!/usr/bin/env python3
"""Target JDK 25 through the shipped Maven preparation, worker and query entry points."""
import json
import shutil
import unittest

from graph_product_support import read_graph_snapshot
from product_support import FIX, JavaProductHarness


class Java25(JavaProductHarness):
    def setUp(self):
        super().setUp()
        self.jdk = self.select_java_toolchain(25)
        shutil.rmtree(self.project/'src')
        self.source = self.project/'src/main/java/p/Modern25.java'
        self.source.parent.mkdir(parents=True)
        fixture = FIX/'java25/Modern25.java'
        if not fixture.exists():
            fixture = FIX/'java-native/java25/Modern25.java'
        shutil.copy2(fixture, self.source)
        (self.project/'pom.xml').write_text('''<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>fixture</groupId><artifactId>modern25</artifactId><version>1</version>
  <properties><maven.compiler.release>25</maven.compiler.release></properties>
</project>
''')
        self.config = self.project/'.code-ana/config.toml'
        self.config.write_text('''schema_version = 1
kind = "project"

[languages.java]
enabled = true

[languages.java.analysis]
source_version = "25"
toolchain = "java25"

[[inputs.entries]]
id = "modern25"
language = "java"
root = "."

[inputs.entries.java]
offline = true
''')

    def test_prepared_native_jdk25_navigation_and_update_equal_full(self):
        _, first = self.cli('index', 'build', '--prepare', '--full', timeout=180)
        self.assertEqual(first['publication'], 'published')
        report = self.cli_record('report', 'show', first['report'])
        details = report['contexts'][0]['details']
        self.assertEqual(details['backend'], 'java')
        self.assertEqual(details['source_version'], '25')
        self.assertEqual(details['toolchain']['home'], self.jdk)
        self.assertTrue(details['toolchain']['version'].startswith('25.'))
        run = self.cli_record('resolve', 'p.Modern25#run(java.lang.String)', '--unique')
        call_rows, _ = self.cli('calls', 'p.Modern25.Child#Child(java.lang.String)')
        self.assertIn('p.Modern25#normalize', json.dumps(call_rows))
        self.assertTrue(self.cli('calls', run['id'])[0])
        self.assertIn('getFirst()', self.cli_record('source', run['id'])['text'])
        self.assertTrue(self.cli('search', 'comments', '构造前调用说明')[0])
        _, repeated = self.cli('index', 'build', timeout=180)
        self.assertEqual((repeated['publication'], repeated['revision']),
                         ('unchanged', first['revision']))

        self.source.write_text(self.source.read_text().replace('调用说明', '调用证据'))
        _, edited = self.cli('index', 'build', timeout=180)
        self.assertEqual(edited['publication'], 'published')
        delta = read_graph_snapshot(self.home, edited['revision'])
        _, full = self.cli('index', 'build', '--full', timeout=180)
        self.assertEqual(delta, read_graph_snapshot(self.home, full['revision']))
        self.assertTrue(self.cli('search', 'comments', '构造前调用证据')[0])

        original_config = self.config.read_text()
        self.config.write_text(original_config.replace('toolchain = "java25"', 'toolchain = "java8"'))
        _, failed = self.cli('index', 'build', '--prepare', '--full', code=1, timeout=180)
        self.assertEqual(failed['publication'], 'retained')
        self.assertEqual(failed['code'], 'TARGET_JDK_REQUIRED')
        self.assertEqual(self.cli('overview')[1]['revision'], full['revision'])


if __name__ == '__main__':
    unittest.main()
