#!/usr/bin/env python3
"""Production typed Anatomist graph regressions; uses the existing executable paths."""
import contextlib, json, os, sqlite3, unittest, subprocess, zipfile, sys
from product_support import JavaProductHarness, ROOT, BIN, JDK, MAVEN

sys.path.insert(0, str(ROOT / 'scripts'))
from sdk_manifest import java

from graph_product_support import TABLES, canonical_graph

class GraphStorage(JavaProductHarness):
    def test_maven_fallback_transitions_preserve_source_and_strict_head(self):
        repo=self.root/'repository';repo.mkdir()
        settings=self.root/'settings.xml'
        settings.write_text('<settings><localRepository>'+str(repo)+'</localRepository></settings>')
        dependency=self.root/'External.java'
        dependency.write_text('package dep; public class External {public static void work(){}}')
        classes=self.root/'classes';classes.mkdir()
        subprocess.run([str(JDK/'bin/javac'),'-d',str(classes),str(dependency)],check=True,capture_output=True)
        artifact=repo/'fixture/external/1';artifact.mkdir(parents=True)
        (artifact/'external-1.pom').write_text('<project><modelVersion>4.0.0</modelVersion><groupId>fixture</groupId><artifactId>external</artifactId><version>1</version></project>')
        jar=artifact/'external-1.jar'
        with zipfile.ZipFile(jar,'w') as out:out.write(classes/'dep/External.class','dep/External.class')
        original=jar.read_bytes()
        (self.project/'pom.xml').write_text('''<project><modelVersion>4.0.0</modelVersion><groupId>fixture</groupId><artifactId>parent</artifactId><version>1</version><packaging>pom</packaging><properties><maven.compiler.source>1.8</maven.compiler.source><maven.compiler.target>1.8</maven.compiler.target></properties><modules><module>lib</module><module>app</module></modules></project>''')
        parent='<parent><groupId>fixture</groupId><artifactId>parent</artifactId><version>1</version></parent>'
        for module in ('lib','app'):
            base=self.project/module;(base/'src/main/java'/module).mkdir(parents=True)
            deps='' if module=='lib' else '<dependencies><dependency><groupId>fixture</groupId><artifactId>lib</artifactId><version>1</version></dependency><dependency><groupId>fixture</groupId><artifactId>external</artifactId><version>1</version></dependency></dependencies>'
            (base/'pom.xml').write_text('<project><modelVersion>4.0.0</modelVersion>'+parent+'<artifactId>'+module+'</artifactId>'+deps+'</project>')
        library=self.project/'lib/src/main/java/lib/Library.java'
        library.write_text('package lib; public class Library {public static void work(){}}')
        caller=self.project/'app/src/main/java/app/App.java'
        caller.write_text('package app; class App {void run(){lib.Library.work();dep.External.work();"ok".trim();}}')
        (self.project/'.code-ana/config.toml').write_text('''schema_version=1
kind="project"
[scan]
scopes=["MAIN"]
[languages.java]
enabled=true
[languages.java.discovery]
build_system="maven"
inputs_manifest=".code-ana/inputs.json"
[languages.java.analysis]
source_version="8"
toolchain="java8"
[languages.java.extensions.spring]
enabled=false
[languages.java.extensions.sofa]
enabled=false
''')
        def export(selected=False):
            output=self.project/'.code-ana/next-inputs.json'
            self.assertTrue(MAVEN.is_file(), 'Maven fixture tool required; set CODEANA_TEST_MAVEN')
            args=[str(BIN/'codeana-cli'),'--project',str(self.project),'java-inputs','export','--maven',str(MAVEN),'--output',str(output),'--settings',str(settings),'--offline','--scope','MAIN']
            if bundle:=os.environ.get('CODEANA_TEST_JAVA_BUNDLE'):
                # JVM's descriptor names its bundle directory; Native's names native/.
                extension=os.path.join(bundle,'..' if os.environ.get('CODEANA_JAVA_BACKEND')=='native' else '.', 'maven-input-worker.jar')
                self.assertTrue(os.path.isfile(extension),'sealed Maven extension missing: '+extension)
                args+=['--extension',extension]
            if selected:args+=['--module','app']
            process=subprocess.run(args,capture_output=True,text=True,timeout=90)
            self.assertEqual(process.returncode,0,process.stdout+process.stderr)
            manifest=json.loads(output.read_text())
            output.replace(self.project/'.code-ana/inputs.json')
            return manifest
        def targets(revision):
            with contextlib.closing(sqlite3.connect(self.home/'revisions'/revision/'facts.db')) as db:
                return {r[0] for r in db.execute('SELECT coalesce(n.symbol_id,t.external_target_symbol) FROM call_site_targets t LEFT JOIN nodes n ON n.id=t.target_id')}
        export();_,first=self.cli('index','--full',timeout=180)
        self.assertIn('dep.External#work()',targets(first['revision']))
        jar.rename(jar.with_suffix('.unavailable'))
        manifest=export()
        self.assertEqual(manifest['dependency_mode'],'source_only_fallback')
        records,degraded=self.cli('index',timeout=180)
        self.assertEqual(records[0]['mode'],'full')
        self.assertEqual(records[0]['analysis_mode'],'source_only')
        self.assertFalse(degraded['evidence']['semantic'])
        self.assertIn('CLASSPATH_UNAVAILABLE',degraded['evidence']['reasons'])
        report=self.cli('report',degraded['report'])[0][0]
        self.assertEqual(report['summary']['analysis_mode'],'source_only')
        self.assertEqual(report['summary']['classpath_status'],'unavailable')
        self.assertIn('lib.Library#work()',targets(degraded['revision']))
        self.assertNotIn('dep.External#work()',targets(degraded['revision']))
        with contextlib.closing(sqlite3.connect(self.home/'revisions'/degraded['revision']/'facts.db')) as db:
            self.assertGreater(db.execute("SELECT count(*) FROM index_diagnostics WHERE code='CLASSPATH_UNAVAILABLE'").fetchone()[0],0)
        methods,_=self.cli('resolve','app.App#run()')
        self.assertTrue(methods)
        self.assertTrue(self.cli('source',methods[0]['id'])[0])
        self.assertTrue(self.cli('search-code','Library')[0])
        _,strict=self.cli('index','--strict',code=3,timeout=180)
        self.assertEqual(strict['publication'],'retained')
        self.assertEqual(self.cli('overview')[1]['revision'],degraded['revision'])
        # Delta and no-change paths retain exactly the same global warning counts.
        caller.write_text(caller.read_text().replace('"ok"','"changed"'))
        _,delta=self.cli('index',timeout=180)
        delta_graph=self.canonical(delta['revision'])
        _,fresh=self.cli('index','--full',timeout=180)
        self.assertEqual(delta_graph,self.canonical(fresh['revision']))
        records,unchanged=self.cli('index',timeout=180)
        self.assertEqual(self.canonical(fresh['revision']),self.canonical(unchanged['revision']))
        self.assertEqual(unchanged['revision'],fresh['revision'])
        self.assertEqual(unchanged['publication'],'unchanged')
        self.assertEqual(unchanged['manifest'], fresh['manifest'])
        self.assertFalse(unchanged['evidence']['semantic'])
        jar.write_bytes(original);export()
        records,recovered=self.cli('index',timeout=180)
        self.assertEqual(records[0]['mode'],'full')
        self.assertIn('dep.External#work()',targets(recovered['revision']))
        old_report=self.cli('report',degraded['report'])[0][0]
        self.assertEqual(old_report['summary']['analysis_mode'],'source_only')
        self.assertFalse(old_report['summary']['evidence']['semantic'])
        recovered_graph=self.canonical(recovered['revision'])
        _,fresh=self.cli('index','--full',timeout=180)
        self.assertEqual(recovered_graph,self.canonical(fresh['revision']))
        # Selected=false prerequisites remain semantic inputs in source-only mode.
        jar.rename(jar.with_suffix('.missing'));export(selected=True)
        _,selected=self.cli('index',timeout=180)
        self.assertIn('lib.Library#work()',targets(selected['revision']))
        with contextlib.closing(sqlite3.connect(self.home/'revisions'/selected['revision']/'facts.db')) as db:
            self.assertEqual(db.execute("SELECT count(*) FROM nodes WHERE source_file LIKE 'lib/%'").fetchone()[0],0)
        # Missing unused dependencies still fail the strict quality gate.
        caller.write_text('package app; class App {void run(){lib.Library.work();}}')
        self.cli('index','--strict',code=3,timeout=180)

    # Shared fixture helpers never contain legacy acceptance cases.
    def test_mixed_java_rust_delta_full_and_strict_preserve_both_languages(self):
        (self.project/'Cargo.toml').write_text('[package]\nname="mixed_fixture"\nversion="0.1.0"\nedition="2021"\n[lib]\npath="rustsrc/lib.rs"\n')
        (self.project/'rustsrc').mkdir()
        source=self.project/'rustsrc/lib.rs'
        source.write_text('pub fn rust_answer() -> i32 { 1 }\n')
        config=self.project/'.code-ana/config.toml'
        config.write_text(config.read_text().replace('[[modules]]', '[languages.rust]\nenabled=true\n[resources.index]\nworker_memory_bytes=1073741824\njava_native_heap_bytes=134217728\njava_compiler_heap_bytes=67108864\njava_parallelism=1\n[[modules]]', 1))
        subprocess.run(['cargo','generate-lockfile','--offline'],cwd=self.project,check=True,capture_output=True)
        subprocess.run([sys.executable,str(ROOT/'scripts/export-rust-inputs.py'),'--project',str(self.project),'--worker',str(BIN/'codeana-rust-worker')],check=True,capture_output=True,text=True)
        first=self.cli('index','--full',timeout=180)[1]['revision']
        def languages(revision):
            with sqlite3.connect(self.home/'revisions'/revision/'facts.db') as db:
                return dict(db.execute('SELECT language,count(*) FROM nodes GROUP BY language'))
        self.assertGreater(languages(first).get('java',0),0)
        self.assertGreater(languages(first).get('rust',0),0)
        self.assertTrue(self.cli('resolve','rust_answer')[0])
        def worker_children():
            return {parts[0] for line in subprocess.check_output(['ps','-axo','pid=,ppid=,command='],text=True).splitlines()
                    if len(parts:=line.strip().split(None,2))==3 and parts[1]==str(self.daemon.pid)
                    and any(name in parts[2] for name in ('codeana-rust-worker','codeana-java-worker'))}
        # Stable backend order prepares Java first. Its invalid toolchain must
        # leave Rust unstarted and preserve an unrelated previously healthy pool.
        previous_children=worker_children()
        original_config=config.read_text()
        config.write_text(original_config.replace('toolchain = "java8"','toolchain = "missing-toolchain-fixture"'))
        _,failed=self.cli('index',code=1,timeout=180)
        self.assertEqual(failed['code'],'TARGET_JDK_REQUIRED')
        self.assertEqual(self.cli('overview')[1]['revision'],first)
        report=self.cli('report',failed['report'])[0][0]
        rust=next(slot for slot in report['analysis_resources']['coordinator']['languages'] if slot['allocation']['language']=='rust')
        self.assertTrue(all(worker['state']=='reserved' for worker in rust['workers']), rust)
        self.assertEqual(worker_children(),previous_children)
        # Now fail Rust preparation after a real Java Discover. Cleanup must
        # reap that task-owned process before releasing its frozen input guard.
        limited=original_config.replace('java_parallelism=1\n','java_parallelism=1\nrust_result_bytes=1\n')
        self.assertNotEqual(limited,original_config)
        config.write_text(limited)
        _,failed=self.cli('index',code=1,timeout=180)
        self.assertIn('RUST_OUTPUT_LIMIT_RANGE',failed['message'])
        self.assertEqual(self.cli('overview')[1]['revision'],first)
        report=self.cli('report',failed['report'])[0][0]
        java=next(slot for slot in report['analysis_resources']['coordinator']['languages'] if slot['allocation']['language']=='java')
        self.assertTrue(any(worker.get('phase')=='discover' and worker['usage']['work']>0 for worker in java['workers']), java)
        self.assertFalse(worker_children())
        config.write_text(original_config)
        first_languages=languages(first)
        source.write_text('pub fn rust_answer() -> i32 { 2 }\npub fn added() -> i32 { rust_answer() }\n')
        delta=self.cli('index',timeout=180)[1]['revision']
        delta_graph=self.canonical(delta)
        with contextlib.closing(sqlite3.connect(self.home/'revisions'/delta/'facts.db')) as db:
            self.assertGreater(db.execute('SELECT count(*) FROM rust_source_states').fetchone()[0],0)
        full=self.cli('index','--full',timeout=180)[1]['revision']
        self.assertEqual(delta_graph,self.canonical(full))
        self.assertEqual(first_languages.get('java'),languages(full).get('java'))
        with contextlib.closing(sqlite3.connect(self.home/'revisions'/full/'facts.db')) as db:
            self.assertGreater(db.execute('SELECT count(*) FROM rust_source_states').fetchone()[0],0)
        self.cli('index','--strict',code=3,timeout=180)
        self.assertEqual(self.cli('overview')[1]['revision'],full)

    canonical = canonical_graph

    def test_graph_full_delta_delete_and_old_revision(self):
        (self.project/'src/p/Extra.java').write_text('package p; @Deprecated class Extra { String read(Service s){return s.greet("汉字🧪");} }')
        _,first=self.cli('index','--full',timeout=180)
        before=self.canonical(first['revision'])
        worker=self.java_worker_pid();self.assertIsNotNone(worker)
        self.assertTrue(before['nodes']);self.assertTrue(before['call_sites']);self.assertTrue(before['annotations'])
        rows,_=self.cli('resolve','p.Service');self.assertTrue(rows)
        path=self.project/'src/p/Extra.java'
        path.write_text(path.read_text().replace('s.greet("汉字🧪")','s.identity("汉字🧪")'))
        _,delta=self.cli('index',timeout=180)
        changed=self.canonical(delta['revision'])
        self.assertEqual(self.java_worker_pid(),worker)
        _,full=self.cli('index','--full',timeout=180)
        self.assertEqual(changed,self.canonical(full['revision']))
        self.assertEqual(self.java_worker_pid(),worker)
        self.assert_reclaimed(first['revision'])
        path.unlink()
        _,delta=self.cli('index',timeout=180)
        removed=self.canonical(delta['revision'])
        _,full=self.cli('index','--full',timeout=180)
        self.assertEqual(removed,self.canonical(full['revision']))
        self.assertFalse(any(r[12]=='src/p/Extra.java' for r in removed['nodes']))
        # The legacy-version guard must reject reads while allowing an explicit
        # full rebuild to replace the head without trying to read its graph.
        with contextlib.closing(sqlite3.connect(self.home/'revisions'/full['revision']/'facts.db')) as db:
            db.execute('PRAGMA user_version=6');db.commit()
        _,rejected=self.cli('overview','--revision',full['revision'],code=1)
        self.assertIn('GRAPH_SCHEMA_REBUILD_REQUIRED',rejected['message'])
        _,rebuilt=self.cli('index','--full',timeout=180)
        self.assertEqual(removed,self.canonical(rebuilt['revision']))

    def test_search_calls_source_and_external_resolution(self):
        _,publication=self.cli('index','--full',timeout=180)
        rows,_=self.cli('resolve','p.Service#greet(java.lang.String)')
        self.assertEqual(len(rows),1);method=rows[0]['id']
        calls,_=self.cli('calls',method);self.assertTrue(calls)
        sites = self.cli('call-sites', method)[0]
        self.assertTrue(sites)
        for site in sites:
            candidates = self.cli('dispatch', site['id'])[0]
            self.assertTrue(candidates)
            self.assertTrue(all(row.get('algorithm') in (None, 'exact', 'CHA') for row in candidates))
        self.cli('runtime-implementations', 'p.Service')
        source,_=self.cli('source',method);self.assertTrue(source)
        external,_=self.cli('resolve','java.lang.String#trim()');self.assertTrue(external)
        self.assertEqual(external[0]['kind'],'external_symbol')
        found,_=self.cli('resolve','p.Service');self.assertTrue(found)
        searched,_=self.cli('search-code','Service');self.assertTrue(searched)
        revision = publication['revision']
        (main,) = self.cli('resolve', 'main', '--unique', '--revision', revision)[0]
        args = ('calls', main['id'], '--revision', revision)
        expected = self.cli(*args, '--format', 'json')[0]
        self.assertGreater(len(expected), 1)
        rendered = self.cli(*args, '--format', 'text', raw=True)
        self.assertEqual(rendered.count('src/p/App.java'), 1)
        self.assertIn('  file: src/p/App.java\n', rendered)
        spec = self.root / 'calls.txt'
        spec.write_text('resolve main --unique\ncalls --from entity\n')
        pipeline = ('pipeline', spec, '--revision', revision)
        self.assertEqual(self.cli(*pipeline, '--format', 'json')[0], expected)
        self.assertEqual(self.cli(*pipeline, '--format', 'text', raw=True), rendered)
        page = self.cli(*args, '--format', 'text', '--max-records', '1',
                        '--max-output-bytes', '2048', raw=True)
        for i, relation in enumerate(expected):
            self.assertTrue(page.startswith(f'revision: {revision}\n{main["id"]}\n  file: src/p/App.java\n'))
            self.assertIn(relation['to'], page)
            for location in relation['locations']:
                coordinates = location['range']
                self.assertIn(f"@{coordinates['begin_line']}:{coordinates['begin_column']}–"
                              f"{coordinates['end_line']}:{coordinates['end_column']} {location['id']}", page)
            self.assertLessEqual(len(page.encode()), 2048)
            self.assertTrue(page.endswith('end\n'))
            cursor = next((line.removeprefix('cursor: ') for line in page.splitlines()
                           if line.startswith('cursor: ')), None)
            if i + 1 < len(expected):
                self.assertIsNotNone(cursor)
                page = self.cli('calls', '--cursor', cursor, '--format', 'text', raw=True)
            else:
                self.assertIsNone(cursor)
        with contextlib.closing(sqlite3.connect(self.home/'revisions'/publication['revision']/'facts.db')) as db:
            self.assertTrue(db.execute("SELECT rowid FROM node_names WHERE node_names MATCH ?",('\"Service\"*',)).fetchall())

    def test_xml_resource_identity_and_incremental_equivalence(self):
        config=self.project/'.code-ana/config.toml'
        config.write_text(config.read_text().replace('[languages.java.extensions.spring]\nenabled = false','[languages.java.extensions.spring]\nenabled = true\nxml = true'))
        (self.project/'src/p/XmlChild.java').write_text('package p; class XmlBase { public void setName(String x){} } class XmlChild extends XmlBase {}')
        xml=self.project/'beans.xml';xml.write_text('<beans><bean id="service" class="p.XmlChild"><property name="name" value="one"/></bean></beans>')
        _,first=self.cli('index','--full',timeout=180)
        original=self.canonical(first['revision'])
        with contextlib.closing(sqlite3.connect(self.home/'revisions'/first['revision']/'facts.db')) as db:
            resources=db.execute("SELECT module,scope FROM nodes WHERE source_file='beans.xml'").fetchall()
            self.assertTrue(resources);self.assertEqual(set(resources),{('app','MAIN')})
        xml.write_text('<beans><bean id="other" class="p.XmlChild"><property name="name" value="two"/></bean></beans>')
        _,delta=self.cli('index',timeout=180);changed=self.canonical(delta['revision'])
        _,full=self.cli('index','--full',timeout=180)
        self.assertEqual(changed,self.canonical(full['revision']))
        self.assertTrue(original['nodes'])
        self.assert_reclaimed(first['revision'])

    def test_unchanged_index_preserves_graph_and_fts(self):
        _,first=self.cli('index','--full',timeout=180);before=self.canonical(first['revision'])
        worker=self.java_worker_pid();self.assertIsNotNone(worker)
        for _ in range(2):
            _,next=self.cli('index',timeout=180)
            self.assertEqual(before,self.canonical(next['revision']))
            self.assertEqual(worker,self.java_worker_pid())
        rows,_=self.cli('resolve','p.Service');self.assertTrue(rows)

    def test_native_heap_exhaustion_preserves_head_and_restarts_worker(self):
        source=self.project/'src/p/App.java'
        original=source.read_text()
        _,first=self.cli('index','--full',timeout=180)
        graph=self.canonical(first['revision'])
        config=self.project/'.code-ana/config.toml'
        previous=config.read_text()
        # The explicit Serial backend rounds an 8 MiB request up to 16 MiB.
        # Exercise exhaustion after the heap identity guard, keeping the G1 fixture unchanged.
        manifest = json.loads((BIN / '../lib/java/native/manifest.json').read_text())
        heap_bytes = 16777216 if java(manifest, 'native')['runtime']['gc'] == 'serial' else 8388608
        config.write_text(previous+f'\n[resources.index]\njava_native_heap_bytes={heap_bytes}\n')
        source.write_text('package p; class App {' + ''.join(
            'int m%d(){return %d;}'%(i,i) for i in range(5000)) + '}')
        _,failure=self.cli('index','--full',code=1,timeout=180)
        self.assertIn('NATIVE_HEAP_EXHAUSTED',failure['message'])
        self.assertEqual(self.cli('overview')[1]['revision'],first['revision'])
        config.write_text(previous)
        source.write_text(original)
        _,recovered=self.cli('index','--full',timeout=180)
        self.assertEqual(graph,self.canonical(recovered['revision']))
        self.assert_reclaimed(first['revision'])

    def test_worker_cancel_crash_and_restart_preserves_graph(self):
        source=self.project/'src/p/App.java'
        original=source.read_text()
        # Existing regression observes real javac children before cancellation/crash.
        self.assert_cancel_and_crash_preserve_head()
        before=self.cli('overview')[1]['revision']
        graph=self.canonical(before)
        self.assertIsNone(self.java_worker_pid())
        source.write_text(original)
        _,recovered=self.cli('index','--full',timeout=180)
        self.assertIsNotNone(self.java_worker_pid())
        self.assertEqual(graph,self.canonical(recovered['revision']))
        self.assert_reclaimed(before)
        worker=self.java_worker_pid()
        _,next=self.cli('index','--full',timeout=180)
        self.assertEqual(worker,self.java_worker_pid())
        self.assertEqual(graph,self.canonical(next['revision']))

# Explicit suite avoids inheriting the legacy capability matrix.
def load_tests(loader,tests,pattern):
    names = [
        'test_maven_fallback_transitions_preserve_source_and_strict_head',
        'test_mixed_java_rust_delta_full_and_strict_preserve_both_languages',
        'test_graph_full_delta_delete_and_old_revision',
        'test_search_calls_source_and_external_resolution',
        'test_xml_resource_identity_and_incremental_equivalence',
        'test_unchanged_index_preserves_graph_and_fts',
        'test_worker_cancel_crash_and_restart_preserves_graph']
    if os.environ.get('CODEANA_JAVA_BACKEND', 'native') == 'native':
        names.append('test_native_heap_exhaustion_preserves_head_and_restarts_worker')
    return unittest.TestSuite(GraphStorage(name) for name in names)

if __name__=='__main__': unittest.main()
