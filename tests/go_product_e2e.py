"""Exercise the installed Go SDK through the public CLI and isolated daemon."""
import json
import os
import subprocess
from pathlib import Path
import shutil
import unittest

from prepared_product_support import PreparedHarness
from product_support import ROOT, active_revisions


class GoProduct(PreparedHarness):
    required_backends = frozenset({'go'})
    copy_fixture = False

    def setUp(self):
        super().setUp()
        fixtures = Path(os.environ.get('CODEANA_TEST_FIXTURES', ROOT/'fixtures'))
        shutil.copytree(fixtures/'go', self.project, dirs_exist_ok=True)
        self.config = '''schema_version=1
kind="project"
[languages.go]
enabled=true
[[inputs.entries]]
id="backend"
language="go"
root="."
[inputs.entries.go]
goos="linux"
goarch="amd64"
tags=["internal_tag"]
'''
        self.write_config()

    def test_reference_roles(self):
        (self.project/'client/roles.go').write_text("""package client
type Counter int
var Total Counter
func Bump() { Total += 2; Total++; Total = 0 }
""")
        self.cli('index', 'build', '--prepare', timeout=90)
        def refs(name, group):
            return self.cli('references', name, '--relation', group)[0]
        with self.subTest('type'):
            self.assertTrue(refs('Counter', 'type'))
        for group, expected in [('reads', 2), ('writes', 3), ('reads,writes', 3), ('all', 3)]:
            with self.subTest(group):
                self.assertEqual(len(refs('Total', group)), expected)

    def test_read_only_verification(self):
        revision = self.cli('index', 'build', '--prepare', timeout=90)[1]['revision']
        def verify(*options):
            return self.cli_record('doctor', *options)['verification']
        both = ('--verify-inventory', '--verify-content')
        initial = verify(*both)
        self.assertEqual(initial['state'], 'verified', initial)
        self.assertEqual(initial['revision'], revision)
        file = self.project/'client/client.go'
        file.write_text(file.read_text() + '// changed')
        content = verify('--verify-content')
        self.assertNotIn('inventory', content)
        self.assertEqual(content['content']['changed']['paths'], ['client/client.go'])
        edited = file.read_bytes()
        file.unlink()
        deleted = verify('--verify-content')
        self.assertEqual(deleted['content']['changed']['paths'], ['client/client.go'])
        file.write_bytes(edited)
        inventory = verify('--verify-inventory')
        self.assertEqual(inventory['state'], 'unverified', inventory)
        (self.project/'lib/added.go').write_text('package lib')
        self.assertEqual(verify('--verify-inventory')['state'], 'stale')
        report = verify(*both)
        self.assertEqual(report['state'], 'stale')
        self.assertEqual(report['inventory']['changed']['paths'], ['lib'])
        self.assertGreater(report['inventory']['unverified']['count'], 0)
        self.assertEqual(set(active_revisions(self.home)), {revision})
        self.stop()
        for _ in range(2):
            stopped = verify(*both)
            self.assertEqual(stopped['state'], 'unverified')
            self.assertEqual(stopped['reason'], 'stopped')

    def test_go_program(self):
        self.config += '[scan]\nscopes=["MAIN","TEST"]\n'
        self.write_config()
        file = self.project/'client/client.go'
        file.write_bytes(file.read_text().replace('func Run', '// 索引示例😀\nfunc Run').replace('\n','\r\n').encode())
        self.cli('index', 'prepare', timeout=90)
        first = self.cli('index', 'build', timeout=90)[1]['revision']
        self.assertEqual(self.cli('index', 'build', timeout=90)[1]['revision'], first)
        self.assertEqual([u['backend'] for u in self.catalog()['units']], ['go'])
        for name in ('Run', 'Tagged', 'TestInner', 'TestOuter'):
            self.assertEqual(len(self.cli('resolve', name)[0]), 1, name)
        self.assertIn('os_linux.go', self.cli('resolve', 'Platform', raw=True))
        self.assertEqual(self.cli('references', 'Run')[0], [])
        self.assertIn('client/client.go', self.cli('references', 'Run', '--direction', 'out', '--relation', 'type', raw=True))
        self.assertIn('client/client.go', self.cli('search', 'comments', '索引示例', raw=True))
        sites = [r['attributes'] for r in self.cli('call-sites', 'Run')[0]]
        self.assertEqual(len(sites), 7)
        concrete = [s for s in sites if s['syntax_target'] == 'q.Send()']
        self.assertEqual({s['syntax_kind'] for s in concrete}, {'call','go','defer'})
        self.assertTrue(all(s['selection_path']=='[0 0]' and s['resolution_status']=='exact' for s in concrete))
        self.assertIn((6, 14), [(s['site_range']['begin_line'],s['site_range']['begin_column']) for s in concrete])
        by_name = {s['syntax_target']:s for s in sites}
        self.assertEqual(by_name['l.Identity[int](1)']['type_arguments'], 'int')
        self.assertTrue(by_name['s.Send()']['selected_declaration'])
        for name, reason in [('s.Send()', 'interface_dispatch'), ('f()', 'function_value')]:
            self.assertEqual(by_name[name]['binding_reason'], reason)
            self.assertNotEqual(by_name[name]['resolution_status'], 'exact')
            self.assertNotEqual(by_name[name]['dispatch'], 'STATIC')
        self.assertIn('func fmt.Sprint', self.cli('call-sites', 'Name', raw=True))
        with self.db(first) as db:
            self.assertTrue(db.execute("select external_evidence from call_site_targets where external_target_fqn like '%Sprint%'").fetchone()[0])
        self.assertEqual(set(active_revisions(self.home)), {first})

    def test_inventory_and_replacement(self):
        first = self.cli('index', 'build', '--prepare', timeout=90)[1]['revision']
        extra = self.project/'lib/added.go'
        extra.write_text('package lib\nfunc Added() {}\n')
        for operation in ('add','edit','delete'):
            if operation == 'edit':
                extra.write_text('package lib\nfunc Renamed() {}\n')
            if operation == 'delete':
                extra.unlink()
            self.cli('index', 'build', code=1)
            self.assertEqual(self.cli('overview')[1]['revision'], first)
            first = self.cli('index', 'build', '--prepare', timeout=90)[1]['revision']
            for name, present in [('Added',operation=='add'), ('Renamed',operation=='edit')]:
                self.cli('resolve', name, code=0 if present else 1)
        with self.db(first) as db:
            self.assertEqual(db.execute("select count(*) from nodes where scope='TEST'").fetchone()[0],0)

    def test_strict_and_corrupt_graph_preserve_revision(self):
        first = self.cli('index', 'build', '--prepare', timeout=90)[1]['revision']
        file = self.project/'lib/a.go'
        file.write_text(file.read_text()+'\nfunc Broken() { Missing() }\n')
        self.cli('index', 'build', '--prepare', '--strict', code=3, timeout=90)
        self.assertEqual(self.cli('overview')[1]['revision'], first)
        partial = self.cli('index', 'build', '--prepare', timeout=90)[1]
        self.assertNotEqual(first, partial['revision'])
        with self.db(partial['revision']) as db:
            self.assertIn(('GO_TYPE',), list(db.execute('select code from index_diagnostics')))
        for path in (self.project/'.code-ana').rglob('raw.json'):
            path.write_text('{}')
        self.cli('index', 'build', code=1)
        self.assertEqual(self.cli('overview')[1]['revision'],partial['revision'])

    def test_cancel_worker_preserves_head(self):
        original = self.cli('index', 'build', '--prepare', timeout=90)[1]['revision']
        (self.project/'lib/large.go').write_text('package lib\n'+''.join(
            f'func Process{i}(v int) int {{ return Identity(v) }}\n' for i in range(5000)))
        self.cli('index', 'prepare', timeout=90)
        daemon = json.loads((self.home/'endpoint.json').read_text())['pid']

        def workers():
            rows = subprocess.check_output(['ps','-axo','pid=,ppid=,comm='], text=True)
            return {int(pid) for pid,parent,cmd in (s.split(None,2) for s in rows.splitlines())
                    if int(parent)==daemon and cmd.endswith('codeana-go-worker')}

        task = self.cli_record('index', 'build','--full','--background')['task']
        self.wait_until(workers, 'Go worker did not start', timeout=30)
        self.cli('task','cancel',task,raw=True)
        result = self.cli('task','watch',task,code=130,timeout=30)[1]
        self.assertEqual(result['code'],'CANCELLED')
        self.wait_until(lambda: not workers(), 'Go worker survived cancellation')
        self.assertEqual(self.cli('overview')[1]['revision'], original)

    def test_reject_unsupported_inputs(self):
        self.config += 'cgo_enabled=true\n'
        self.write_config()
        self.cli('index', 'build', '--prepare', code=1)
        self.config = self.config.replace('cgo_enabled=true','')
        self.write_config()
        for path, text in [('go.work','go 1.23\nuse .\n'), ('vendor/modules.txt','')]:
            entry = self.project/path
            entry.parent.mkdir(exist_ok=True)
            entry.write_text(text)
            self.cli('index', 'build', '--prepare', code=1)
            entry.unlink()
        module = self.project/'go.mod'
        module.write_text(module.read_text()+'\nreplace example.org/pkg => ../external\n')
        self.cli('index', 'build', '--prepare', code=1)


if __name__ == '__main__':
    unittest.main()
