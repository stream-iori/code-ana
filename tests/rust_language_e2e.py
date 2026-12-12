#!/usr/bin/env python3
"""Real rust-analyzer -> isolated worker -> shared graph store -> CLI regression."""
from product_support import active_graph, revision_metadata
import contextlib
import hashlib
import importlib.machinery
import importlib.util
import os
import sys
import json
import pathlib
import shutil
import sqlite3
import subprocess
import tempfile
import time
import unittest
from product_support import ProductHarness, ROOT, BIN, FIX

export_path = BIN/'codeana-export-rust-inputs'
if not export_path.exists():
    export_path = ROOT/'scripts/export-rust-inputs.py'
spec = importlib.util.spec_from_loader(
    'rust_export', importlib.machinery.SourceFileLoader('rust_export', str(export_path)))
exporter = importlib.util.module_from_spec(spec)
# The exporter can live in an immutable release package: importing it must not
# add unlisted bytecode files to that package. Restore the caller's policy.
previous_bytecode_policy = sys.dont_write_bytecode
try:
    sys.dont_write_bytecode = True
    spec.loader.exec_module(exporter)
finally:
    sys.dont_write_bytecode = previous_bytecode_policy

class RustExport(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='rust-export-',
                                               dir=os.environ.get('CODEANA_TEST_TEMP_ROOT', ROOT/'target'))
        self.addCleanup(self.temp.cleanup)
        self.project = pathlib.Path(self.temp.name)/'project'
        fixture = FIX/'rust/workspace'
        shutil.copytree(fixture if fixture.exists() else ROOT/'fixtures/rust/workspace', self.project)
        (self.project/'.code-ana').mkdir()
        subprocess.run(['cargo', 'generate-lockfile', '--offline'], cwd=self.project,
                       check=True, capture_output=True)

    def export(self, extra='', **kwargs):
        (self.project/'.code-ana/config.toml').write_text(
            'schema_version=1\nkind="project"\n[languages.rust]\nenabled=true\n' + extra)
        return exporter.export(self.project, self.project/'.code-ana/rust-inputs.json', **kwargs)

    def test_feature_worlds_keep_distinct_crate_instances_and_dependencies(self):
        inputs = self.export('''
[[modules]]
id="core"
language="rust"
root="core"
[[modules.worlds]]
id="default"
[[modules.worlds]]
id="extra"
features=["fixture-core/extra"]
''')
        published = [c for c in inputs['crates'] if c['publish'] and c['scope']=='MAIN']
        self.assertEqual(len(published), 2)
        self.assertEqual(len({c['world'] for c in published}), 2)
        self.assertEqual(sum('feature="extra"' in c['cfg'] for c in published), 1)
        ids = {c['id'] for c in inputs['crates']}
        self.assertTrue(all(set(c['dependencies'].values()) <= ids for c in inputs['crates']))

    def test_unsupported_toolchain_and_reserved_cfg_are_rejected(self):
        with self.assertRaisesRegex(ValueError, 'unknown field `toolchain`'):
            self.export('[languages.rust.analysis]\ntoolchain="unregistered"\n')
        with self.assertRaisesRegex(ValueError, 'RUST_RESERVED_CFG'):
            self.export('''
[[modules]]
id="core"
language="rust"
root="core"
[[modules.worlds]]
id="invalid"
cfg=['target_os="invented"']
''')

    def test_filtered_roots_invalid_globs_and_test_only_scopes(self):
        with self.assertRaisesRegex(ValueError, 'RUST_NO_PROJECT_SOURCE'):
            self.export('[scan]\nexclude=["**"]\n')
        with self.assertRaisesRegex(ValueError, 'RUST_INPUT_POLICY_INVALID'):
            self.export('[scan]\ninclude=["["]\n')
        inputs = self.export('[scan]\nscopes=["TEST"]\n')
        self.assertTrue(all(c['scope']=='TEST' for c in inputs['crates'] if c['publish']))
        self.assertTrue(all(c['root'] in inputs['dependency_sources'][c['id']]
                            for c in inputs['crates'] if not c['publish']))

class RustHarness(ProductHarness):
    fixture_name = "workspace"
    capture_timings = False

    def setUp(self):
        start = time.monotonic_ns()
        self.temp = tempfile.TemporaryDirectory(prefix='rust-language-',
                                                dir=os.environ.get('CODEANA_TEST_TEMP_ROOT', ROOT/'target'))
        self.root = pathlib.Path(self.temp.name)
        self.home = self.root/'home'
        self.project = self.root/'project'
        fixture = FIX/'rust'/self.fixture_name
        if not fixture.exists():
            fixture = ROOT/'fixtures/rust'/self.fixture_name
        shutil.copytree(fixture, self.project)
        (self.project/'.code-ana').mkdir()
        (self.project/'.code-ana/config.toml').write_text('schema_version=1\nkind="project"\n[languages.rust]\nenabled=true\nmode="semantic"\n[scan]\nscopes=["MAIN","TEST"]\n')
        # This script would fail the test if the exporter/indexer ever compiled it.
        (self.project/'app/build.rs').write_text('fn main() { panic!("BUILD_SCRIPT_MUST_NOT_RUN"); }\n')
        subprocess.run(['cargo','generate-lockfile','--offline'],cwd=self.project,check=True,capture_output=True)
        exporter.export(self.project,self.project/'.code-ana/rust-inputs.json')
        self.daemon = None
        self.log = None
        self.addCleanup(self.cleanup)
        self.log = open(self.root/'daemon.log','a')
        daemon_env = dict(os.environ)
        if self.capture_timings:
            daemon_env['CODEANA_PERFORMANCE_TIMINGS_DIR'] = str(self.root/'timings')
        self.daemon = subprocess.Popen([str(BIN/'codeana-daemon'),'--home',str(self.home)],
                                       stdout=self.log, stderr=self.log, env=daemon_env)
        until=time.monotonic()+10
        while not (self.home/'endpoint.json').exists():
            if self.daemon.poll() is not None or time.monotonic()>until:
                raise RuntimeError(self.daemon_log())
            time.sleep(.05)
        self.record_time('setup', start)

    def db(self, revision):
        return contextlib.closing(sqlite3.connect(active_graph(self.home, revision)))

    def canonical(self, revision):
        with self.db(revision) as db:
            result={}
            for table in ('nodes','edges','analysis_coverage','index_diagnostics','rust_source_states','rust_analysis_dependencies'):
                columns=[r[1] for r in db.execute('PRAGMA table_info('+table+')') if not (r[1]=='id' and table!='nodes')]
                result[table]=sorted(db.execute('SELECT '+','.join(columns)+' FROM '+table).fetchall(),key=repr)
            result['calls']=sorted(db.execute('SELECT hex(c.stable_hash),o.caller_id,o.source_file,c.resolution_status,t.target_id,t.external_target_fqn FROM call_sites c JOIN call_site_owners o USING(owner_pk) LEFT JOIN call_site_targets t ON t.call_site_pk=c.site_pk').fetchall(),key=repr)
            return result

class RustLanguage(RustHarness):
    capture_timings = True

    def test_borrowed_crate_binds_one_hop_without_archiving_its_sources(self):
        config = self.project/'.code-ana/config.toml'
        config.write_text(config.read_text().replace('["MAIN","TEST"]','["MAIN"]')
                          +'\n[[modules]]\nid="app"\nlanguage="rust"\nroot="app"\n')
        dependency = self.project/'core/src/api.rs'
        dependency.write_text(dependency.read_text()
                              +'\npub type Count = u32;\npub enum State { Ready }\npub const LIMIT: Count = 4;\n')
        caller = self.project/'app/src/main.rs'
        caller.write_text(caller.read_text()
                          +'\nfn read_dep() { let _: renamed::api::Count = renamed::api::LIMIT;'
                          +' let _: renamed::api::State = renamed::api::State::Ready; }\n')
        inputs = exporter.export(self.project,self.project/'.code-ana/rust-inputs.json')
        self.assertTrue(any(c['name']=='fixture_core' and not c['publish'] for c in inputs['crates']))
        rows, result = self.cli('index', '--full', timeout=90)
        digest = hashlib.sha256((self.project/'core/src/api.rs').read_bytes()).hexdigest()
        self.assertGreater(rows[0]['source_archive']['omitted_instances'],0)
        self.assertFalse(any((self.home/'blobs').glob(digest+'*')))
        bindings = self.cli('calls', 'main', '--revision', result['revision'])[0]
        bound = next(row for row in bindings if row['to']=='external:api::answer')
        self.assertEqual(bound['target_kind'],'function')
        self.assertEqual(bound['target_origin'],dict(kind='crate',identity='fixture_core'))
        with self.db(result['revision']) as db:
            kinds = {kind for (kind,) in db.execute(
                "SELECT json_extract(external_evidence,'$.target_kind') FROM edges "
                "WHERE json_extract(external_evidence,'$.target_origin.identity')='fixture_core'")}
        self.assertTrue({'type', 'enum', 'field', 'variable'} <= kinds, kinds)
        _, text = self.cli('search-text','answer','--path','core/src/**','--source-mode', 'archive', '--revision',result['revision'])
        self.assertFalse(text['evidence']['enumeration'])
        self.assertIn('body_not_archived', text['evidence']['reasons'])

    def test_declaration_visibility_filters(self):
        source = self.project/'app/src/main.rs'
        with source.open('a') as output:
            output.write('\npub(crate) fn crate_visible() {}\nmod inner { pub(super) fn restricted_visible() {} }\n')
        self.cli('index', '--full', timeout=90)
        for value, label, other in [('crate', 'crate_visible', 'restricted'),
                                    ('restricted', 'restricted_visible', 'crate')]:
            expected, _ = self.cli('search-code', label)
            filtered, _ = self.cli('search-code', label, '--visibility', value)
            self.assertTrue(expected)
            self.assertEqual(filtered, expected)
            self.assertEqual(self.cli('search-code', label, '--visibility', other)[0], [])

    def test_real_parser_worlds_queries_incremental_and_strict(self):
        rows,terminal=self.cli('index',timeout=90)
        first=terminal['revision']
        before = self.canonical(first)
        for option, value in [('--scope', 'TEST'), ('--module', 'fixture-app'), ('--world', 'unknown')]:
            with self.subTest(option=option):
                diagnostic = self.cli('index', '--full', option, value, raw=True, code=2)
                self.assertIn('.code-ana/config.toml', diagnostic)
                self.assertEqual(self.cli('overview')[1]['revision'], first)
        self.assertEqual(before, self.canonical(first))
        self.assertFalse(terminal['evidence']['semantic'])
        with self.db(first) as db:
            self.assertGreater(db.execute("SELECT count(*) FROM nodes WHERE language='rust'").fetchone()[0],12)
            self.assertEqual(db.execute("SELECT count(DISTINCT world) FROM nodes WHERE label='answer'").fetchone()[0],2)
            self.assertGreater(db.execute("SELECT count(*) FROM call_sites WHERE resolution_status='unresolved'").fetchone()[0],0)
            self.assertGreater(db.execute("SELECT count(*) FROM rust_analysis_dependencies WHERE kind='lookup' AND target_key='missing'").fetchone()[0],0)
        # Unchanged input preserves the current graph without publishing another revision.
        _, unchanged=self.cli('index',timeout=90)
        self.assertEqual(first, unchanged['revision'])
        self.assertEqual(unchanged['publication'], 'unchanged')
        with contextlib.closing(sqlite3.connect(self.home/'catalog.db')) as catalog, catalog:
            self.assertGreater(catalog.execute("SELECT count(*) FROM events WHERE body LIKE '%unit_update rust reuse%'").fetchone()[0],0)
        first=unchanged['revision']
        with self.db(first) as db:
            self.assertEqual(db.execute('PRAGMA user_version').fetchone()[0], 21)
            self.assertEqual(db.execute("SELECT count(*) FROM rust_source_states WHERE json_type(state,'$.dependencies') IS NOT NULL").fetchone()[0],0)
            self.assertGreater(db.execute('SELECT count(*) FROM graph_rust_analysis_dependencies').fetchone()[0],0)
        with self.db(first) as db:
            world=db.execute("SELECT world FROM nodes WHERE label='answer' AND scope='MAIN'").fetchone()[0]
        self.assertEqual(len(self.cli('resolve','answer','--world',world)[0]),1)
        self.assertTrue(self.cli('resolve','answer')[0])
        self.assertTrue(self.cli('structure','Counter')[0])
        self.assertTrue(self.cli('structure','api')[0])
        self.assertTrue(self.cli('calls','main')[0])
        sites = self.cli('call-sites', 'main')[0]
        self.assertTrue(sites)
        candidates = [candidate for site in sites for candidate in self.cli('dispatch', site['id'])[0]]
        self.assertTrue(candidates)
        self.assertTrue(all(row.get('algorithm') == 'rust-analyzer-static' for row in candidates))
        _, unsupported = self.cli('dispatch', sites[0]['id'], '--algorithm', 'cha', code=1)
        self.assertIn('RUST_CHA_UNSUPPORTED', str(unsupported))
        _, unsupported = self.cli('runtime-implementations', 'Counter', code=1)
        self.assertIn('RUST_RUNTIME_IMPLEMENTATIONS_UNSUPPORTED', str(unsupported))
        self.cli('index','--strict',code=3,timeout=90)
        self.assertEqual(self.cli('overview')[1]['revision'],first)
        source=self.project/'app/src/main.rs'
        prefix = source.read_bytes() + b'\nfn missing() {}\n'
        probe = 'fn newline_probe() {\r    let _ = "😀";\r\n    missing();\n}'
        source.write_bytes(prefix + probe.encode() + b'\n')
        rows,terminal=self.cli('index',timeout=90);delta=terminal['revision']
        self.assertEqual(rows[0]['mode'],'delta')
        changed=self.canonical(delta)
        full=self.cli('index','--full',timeout=90)[1]['revision']
        self.assertEqual(changed,self.canonical(full))
        declarations, _ = self.cli('resolve', 'newline_probe', '--revision', full)
        self.assertTrue(declarations)
        found = self.cli_record('source', declarations[0]['id'], '--source-mode', 'archive', '--revision', full)
        self.assertEqual(found['range']['begin_line'], prefix.count(b'\n') + 1)
        self.assertEqual(found['range']['end_line'], prefix.count(b'\n') + 4)
        self.assertEqual(found['text'], probe)
        # A captured build control changed: require an explicit export, retain the head.
        manifest=self.project/'app/Cargo.toml';manifest.write_text(manifest.read_text()+'\n# changed\n')
        self.cli('index',code=1)
        self.assertEqual(self.cli('overview')[1]['revision'],full)
        self.assert_index_timings()

    def assert_index_timings(self):
        log = self.home/'logs/daemon.jsonl'
        events = [json.loads(line) for line in log.read_bytes().splitlines(keepends=True)
                  if line.endswith(b'\n')]
        result = next(e for e in events if e['event'] == 'worker_report'
                      and e['data']['stage'] == 'RESULT' and e['data']['backend'] == 'rust')
        unit = result['data']['unit']
        prepared = [e for e in events if e['event'] == 'index_unit_prepare'
                    and e['task_id'] == result['task_id'] and e['data']['unit'] == unit]
        self.assertEqual(len(prepared), 1)
        self.assertEqual(prepared[0]['data']['backend'], 'rust')
        self.assertLessEqual(prepared[0]['end_ns'], result['end_ns'])
        attempt = result['data']['attempt']
        reports = list((self.root/'timings').glob(f'worker-rust-{attempt}-*.json'))
        self.assertEqual(len(reports), 1)
        metrics = json.loads(reports[0].read_text())['metrics']
        self.assertGreater(metrics['rust_source_read']['calls'], 0)
        self.assertEqual(metrics['rust_source_read']['calls'], metrics['rust_source_verify']['calls'])
        self.assertEqual(metrics['rust_ast_preflight']['calls'], 0)

class RustDependencies(RustHarness):
    fixture_name = 'dependency-depth'

    def test_direct_dependencies_filter_and_reject_stale_copies(self):
        config = self.project/'.code-ana/config.toml'
        config.write_text('schema_version=1\nkind="project"\n[languages.rust]\nenabled=true\n[scan]\nscopes=["MAIN"]\nexclude=["app/src/hidden/**","app/build.rs"]\n')
        initial = exporter.export(self.project, self.project/'.code-ana/rust-inputs.json')
        self.assertEqual({c['name'] for c in initial['crates']}, {'depth_app', 'depth_a'})
        self.assertEqual(initial['schema_version'], 2)
        self.assertTrue(initial['omitted_dependencies'])
        aux = next(c for c in initial['crates'] if not c['publish'])
        old = next(p for p in initial['dependency_sources'][aux['id']] if 'ignored' in p)
        self.assertTrue((self.project/old).exists())
        config.write_text(config.read_text()+'\n[languages.rust.dependencies]\ninclude=["src/**"]\nexclude=["src/ignored/**"]\n')
        inputs = exporter.export(self.project, self.project/'.code-ana/rust-inputs.json')
        self.assertTrue((self.project/old).exists())  # stale copied file is deliberately retained
        self.assertTrue(all('/ignored/' not in p and '/tests/' not in p
                            for paths in inputs['dependency_sources'].values() for p in paths))
        rows, terminal = self.cli('index', timeout=90)
        first = terminal['revision']
        with self.db(first) as db:
            self.assertEqual(db.execute("SELECT count(*) FROM nodes WHERE label IN ('excluded_project_marker','excluded_dependency_marker','transitive','deep')").fetchone()[0], 0)
            self.assertGreater(db.execute("SELECT count(*) FROM call_site_targets WHERE external_target_fqn LIKE '%direct'").fetchone()[0], 0)
        revision = revision_metadata(self.home, first)
        sources = [f['path'] for f in revision['manifest']['files'] if f['language']=='rust']
        self.assertFalse(any('ignored/' in p or 'hidden/' in p or '/tests/' in p for p in sources))
        self.assertEqual(len(sources), 2)
        config.write_text(config.read_text().replace('src/ignored/**', 'src/**'))
        self.cli('index', code=1)
        self.assertEqual(self.cli('overview')[1]['revision'], first)

if __name__=='__main__':
    unittest.main()
