#!/usr/bin/env python3
"""Production typed Anatomist graph regressions; uses the existing executable paths."""
from itertools import product
from product_support import active_graph
import contextlib, hashlib, json, os, sqlite3, unittest, subprocess, zipfile, sys
from product_support import JavaProductHarness, ROOT, BIN, JDK, MAVEN

sys.path.insert(0, str(ROOT / 'scripts'))
from sdk_manifest import java

from graph_product_support import read_graph_snapshot
from support.cli_commands import short_ref

class GraphStorage(JavaProductHarness):
    def test_wiring_occurrences(self):
        config = self.project/'.code-ana/config.toml'
        config.write_text(config.read_text().replace('enabled = false', 'enabled = true'))
        annotation = self.project/'src/org/springframework/beans/factory/annotation'
        annotation.mkdir(parents=True, exist_ok=True)
        for name, body in [('Autowired', ''), ('Qualifier', 'String value();')]:
            (annotation/(name+'.java')).write_text('package org.springframework.beans.factory.annotation; public @interface '+name+' {'+body+'}')
        component = self.project/'src/org/springframework/stereotype/Component.java'
        component.parent.mkdir(parents=True, exist_ok=True)
        component.write_text('package org.springframework.stereotype; public @interface Component { String value(); }')
        service = self.project/'src/com/alipay/sofa/runtime/api/annotation/SofaService.java'
        service.parent.mkdir(parents=True)
        service.write_text('package com.alipay.sofa.runtime.api.annotation; public @interface SofaService {'
                           ' Class<?> interfaceType() default void.class; String uniqueId() default "";'
                           ' String version() default ""; }')
        path = self.project/'src/p/Consumer.java'
        path.write_text("""package p;
import org.springframework.beans.factory.annotation.*;
interface Port { void run(); }
@com.alipay.sofa.runtime.api.annotation.SofaService
@org.springframework.stereotype.Component("left") class Left implements Port { public void run() {} }
@org.springframework.stereotype.Component("right") class Right implements Port { public void run() {} }
class Consumer {
    @Autowired @Qualifier("left") Port a; @Autowired Port b;
    @Autowired void init(Port c, Port d) {}
    void execute() { a.run(); b.run(); }
}
""")
        def verify(*args):
            rev = self.cli('index', 'build', *args, timeout=180)[1]['revision']
            with contextlib.closing(sqlite3.connect(active_graph(self.home, rev))) as db:
                rows = db.execute("SELECT relation,metadata FROM edges WHERE relation IN ('INJECTS','WIRES') AND source_file LIKE '%Consumer.java'").fetchall()
                self.assertEqual([sum(r == k for r, _ in rows) for k in ('INJECTS','WIRES')], [4,8], rows)
            results = self.cli('references','p.Consumer','--direction','out','--relation','config','--max-bytes','1048576')[0]
            wires = [r for r in results if r['relation']=='wires_possible']
            self.assertEqual(len({r['id'] for r in wires}), 8)
            site = next(r for r in self.cli('call-sites', 'execute')[0] if r['name'] == 'a.run')
            candidates = [r for r in self.cli('dispatch', site['id'])[0] if r.get('executable')]
            self.assertEqual(len(candidates), 2)
            expected = 'Left' if '@Qualifier("left")' in path.read_text() else 'Right'
            for candidate in candidates:
                self.assertEqual(len(candidate.get('wiring', [])), 1, candidate)
                support = candidate['wiring'][0]
                self.assertEqual(support['injection_point'], 'p.Consumer#a')
                self.assertIn(support['wire'], {r['id'] for r in wires})
                self.assertEqual(bool(support['matching_bean']), expected in candidate['target'], candidate)
            return sorted((r['id'], r['target']) for r in wires)
        original = verify('--full')
        fresh = self.cli_record('doctor', '--verify-content', '--verify-inventory')['verification']
        self.assertEqual(fresh['state'], 'verified', fresh)
        site = next(r for r in self.cli('call-sites', 'execute')[0] if r['name'] == 'a.run')
        rendered = self.cli('dispatch', site['id'], raw=True, text=True)
        self.assertIn('injection p.Consumer#a via', rendered)
        self.assertIn('matching bean', rendered)
        path.write_text(path.read_text().replace('"left"', '"right"'))
        changed = verify()
        self.assertNotEqual(original, changed)
        self.assertEqual(changed, verify('--full'))
        combined = config.read_text()
        for enabled in ('spring', 'sofa', 'both'):
            text = combined
            if enabled != 'both':
                other = 'sofa' if enabled == 'spring' else 'spring'
                section = f'[languages.java.extensions.{other}]'
                text = text.replace(section+'\nenabled = true', section+'\nenabled = false')
            config.write_text(text)
            rev = self.cli('index', 'build', '--full', timeout=180)[1]['revision']
            with contextlib.closing(sqlite3.connect(active_graph(self.home, rev))) as db:
                wires, = db.execute("SELECT count(*) FROM edges WHERE relation='WIRES' AND source_file LIKE '%Consumer.java'").fetchone()
                sofa, = db.execute("SELECT count(*) FROM nodes WHERE producer_id='sofa-annotations'").fetchone()
            self.assertEqual(wires, 0 if enabled == 'sofa' else 8)
            self.assertEqual(sofa > 0, enabled != 'spring', enabled)

    def test_javac_constants_and_invocation_evidence(self):
        (self.project/'src/p/Evidence.java').write_text('''package p;
class Base {
    Base(String x) {} Base(int x) {}
    static final int COUNT = 40 + 2;
    static final long DYNAMIC = System.nanoTime();
}
class Evidence {
    Object create(){ return new Base("x") { @Override public String toString() { return "anon"; } }; }
    void unavailable(){ noSuchCall(); }
}
''')
        self.cli('index', 'build', '--full', timeout=180)
        count = self.cli_record('resolve', 'p.Base#COUNT')['attributes']
        self.assertEqual((count['constant_type'], count['constant_value']), ('int', '42'))
        dynamic = self.cli_record('resolve', 'p.Base#DYNAMIC')['attributes']
        self.assertNotIn('constant_value', dynamic)
        method = self.cli_record('resolve', 'p.Evidence#create()')
        sites = self.cli('call-sites', method['id'])[0]
        self.assertEqual(len(sites), 1)
        site = sites[0]['id']
        self.assertIn('Object create()', self.cli('source', site, '--owner',raw=True))
        self.assertIn('void unavailable()', self.cli('source', site, '--after','1',raw=True))
        self.assertTrue(sites[0]['attributes']['anonymous_implementation'])
        self.assertEqual(len(sites[0]['attributes']['anonymous_overrides']), 1)
        override = sites[0]['attributes']['anonymous_overrides'][0]
        self.assertIn('return "anon"', self.cli_record('source', override)['text'])
        self.assertEqual(sites[0]['attributes']['delegated_constructor'],
                         'p.Base#<init>(Ljava/lang/String;)V')
        missing = self.cli_record('resolve', 'p.Evidence#unavailable()')
        gap = self.cli_record('call-sites', missing['id'])['attributes']
        self.assertIs(gap['bindingResolved'], False)
        self.assertIs(gap['evidenceComplete'], False)
        self.assertTrue(gap['compiler_reason'])

    def test_native_visibility_alias_and_frozen_no_match_evidence(self):
        path = 'src/p/VisibilityProbe.java'
        source = self.project / path
        source.write_text('package p; class VisibilityProbe { int first() { return 1; } '
                          'int second() { return 2; } private int secret() { return 0; } }\n')
        revision = self.cli('index', 'build', '--full', timeout=180)[1]['revision']

        def query(value, *args):
            return self.cli('search', 'code', '--visibility', value, '--path', path, *args)

        package, terminal = query('package')
        alias, other = query('package-private')
        self.assertEqual(package, alias)
        self.assertEqual(terminal['evidence'], other['evidence'])
        self.assertTrue({'first', 'second'}.issubset({r['name'] for r in package}))
        self.assertEqual([r['name'] for r in query('private')[0]], ['secret'])
        for visibility in ('crate', 'restricted', 'module', 'namespace', 'local'):
            empty, response = query(visibility)
            self.assertEqual(empty, [])
            self.assertEqual(response['evidence'], terminal['evidence'])
        page, response = query('package-private', '--limit', '1')
        self.assertTrue(response['cursor'])
        source.unlink()
        self.cli('index', 'build', '--full', timeout=180)
        while response['cursor']:
            extra, response = self.cli('search', 'code', '--cursor', response['cursor'], '--limit', '2')
            self.assertEqual(revision, response['revision'])
            page.extend(extra)
        self.assertEqual(page, package)

    def test_blob_compression_switch_preserves_active_archives_and_refresh(self):
        path = 'src/p/CompressionProbe.java'
        source = self.project / path
        original = ('package p;\r\n/*\r\n' + 'archive probe UTF-8 源😀\r\n' * 300
                    + '*/\r\nclass CompressionProbe { int value() { return 1; } }\r\n').encode()
        blobs = self.home / 'blobs'

        def digest(body):
            return hashlib.sha256(body).hexdigest()

        source.write_bytes(original)
        initial = self.cli('index', 'build', '--full', timeout=180)[1]['revision']
        self.assertTrue((blobs / f'{digest(original)}.zst').is_file())

        saved, _ = self.cli('source', path, '--source-mode', 'archive', '--revision', initial, '--max-bytes', '131072')
        self.assertEqual(''.join(row['text'] for row in saved).encode(), original)
        user = self.home / 'config.toml'
        user.write_text(user.read_text() + '\n[storage]\nblob_compression="off"\n')
        before_restart = original.replace(b'return 1', b'return 2')
        source.write_bytes(before_restart)
        _, old = self.cli('index', 'build', timeout=180)
        self.assertTrue((blobs / f'{digest(before_restart)}.zst').is_file())

        self.cli('daemon', 'restart', '--timeout', '30', timeout=45)
        self.addCleanup(self.cli, 'daemon', 'stop', '--timeout', '30', timeout=45)
        _, unchanged = self.cli('index', 'build', timeout=180)
        self.assertEqual((unchanged['publication'], unchanged['revision']), ('unchanged', old['revision']))
        overview = json.loads(self.cli('overview', raw=True))
        self.assertNotIn('stale', overview['context'])

        current = original.replace(b'return 1', b'return 3')
        source.write_bytes(current)
        rows, indexed = self.cli('index', 'build', timeout=180)
        self.assertEqual(rows[0]['mode'], 'delta')
        self.assertEqual(indexed['publication'], 'published')
        self.assertEqual((blobs / digest(current)).read_bytes(), current)
        self.assertFalse((blobs / f'{digest(current)}.zst').exists())

        saved, _ = self.cli('source', path, '--source-mode', 'archive', '--revision', indexed['revision'], '--max-bytes', '131072')
        self.assertEqual(''.join(row['text'] for row in saved).encode(), current)
        matches, _ = self.cli('search', 'text', 'return 3', '--source-mode', 'archive', '--revision', indexed['revision'], '--path', path)
        self.assertEqual([(row['path'], row['hash']) for row in matches], [(path, digest(current))])
        self.assertEqual(self.cli('source', path, '--source-mode', 'archive', '--revision', initial, code=1)[1]['code'], 'REVISION_CHANGED')
        self.cli('storage', 'gc', '--apply')
        self.assertFalse((blobs / f'{digest(original)}.zst').exists())
        self.assertFalse((blobs / f'{digest(before_restart)}.zst').exists())
        self.assertFalse((blobs / digest(original)).exists())

    def test_maven_fallback_transitions_preserve_source_and_strict_head(self):
        repo=self.root/'repository';repo.mkdir()
        settings=self.root/'settings.xml'
        settings.write_text('<settings><localRepository>'+str(repo)+'</localRepository></settings>')
        dependency=self.root/'External.java'
        dependency.write_text('package dep; public class External {public static void work(){} public static int VALUE; public interface Api {}}')
        classes=self.root/'classes';classes.mkdir()
        subprocess.run([str(JDK/'bin/javac'),'-d',str(classes),str(dependency)],check=True,capture_output=True)
        artifact=repo/'fixture/external/1';artifact.mkdir(parents=True)
        (artifact/'external-1.pom').write_text('<project><modelVersion>4.0.0</modelVersion><groupId>fixture</groupId><artifactId>external</artifactId><version>1</version></project>')
        jar=artifact/'external-1.jar'
        with zipfile.ZipFile(jar,'w') as out:
            for path in sorted(classes.rglob('*.class')):
                out.write(path,path.relative_to(classes))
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
        caller.write_text('package app; class App implements dep.External.Api {void run(){lib.Library.work();dep.External.work();"ok".trim();int v=dep.External.VALUE;}}')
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
            args=[str(BIN/'codeana-export-java-inputs'),'--project',str(self.project),'--maven',str(MAVEN),'--output',str(output),'--settings',str(settings),'--offline','--scope','MAIN']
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
            with contextlib.closing(sqlite3.connect(active_graph(self.home, revision))) as db:
                return {r[0] for r in db.execute('SELECT coalesce(n.symbol_id,t.external_target_symbol) FROM call_site_targets t LEFT JOIN nodes n ON n.id=t.target_id')}
        manifest=export();records,first=self.cli('index', 'build','--full',timeout=180)
        self.assertIn('dep.External#work()',targets(first['revision']))
        digest=hashlib.sha256(original).hexdigest()
        coordinate=next(a['coordinate'] for module in manifest['modules']
                        for jars in module['classpath'].values() for a in jars if a['sha256']==digest)
        external=self.cli_record('resolve','external:dep.External#work()','--revision',first['revision'])
        self.assertEqual(external['target_kind'],'method')
        self.assertEqual(external['target_origin'],dict(kind='jar',identity=coordinate,sha256=digest))
        scoped=self.cli_record('resolve','external:dep.External#work()','--module','app','--revision',first['revision'])
        self.assertEqual(scoped['target_origin'],external['target_origin'])
        self.cli('resolve','external:dep.External#work()','--module','lib','--revision',first['revision'],code=1)
        for target, kind in [('dep.External#VALUE','field'),('dep.External$Api','interface')]:
            found=self.cli_record('resolve','external:'+target,'--revision',first['revision'])
            self.assertEqual(found['target_kind'],kind)
            self.assertEqual(found['target_origin'],external['target_origin'])
        jdk=self.cli_record('resolve','external:java.lang.String#trim()','--revision',first['revision'])
        self.assertEqual(jdk['target_origin'],dict(kind='jdk',identity='8'))
        self.assertEqual(records[0]['source_archive']['omitted_instances'],1)
        self.assertEqual(records[0]['source_archive']['omitted_input_bytes'],len(original))
        self.assertFalse(any((self.home/'blobs').glob(digest+'*')))
        _,frozen=self.cli('search', 'text','dep','--path','.code-ana/inputs/*.jar','--source-mode', 'archive', '--revision',first['revision'])
        self.assertFalse(frozen['evidence']['enumeration'])
        self.assertIn('body_not_archived',frozen['evidence']['reasons'])
        pom=self.project/'app/pom.xml'
        complete=pom.read_text()
        pom.write_text(complete.replace('</dependencies>',
            '<dependency><groupId>fixture</groupId><artifactId>missing</artifactId><version>1</version></dependency></dependencies>'))
        partial=export()
        self.assertEqual(partial['dependency_mode'],'partial')
        rows,warning=self.cli('index', 'build',timeout=180)
        self.assertEqual(rows[0]['classpath_status'],'partial')
        self.assertIn('CLASSPATH_PARTIAL',warning['evidence']['reasons'])
        self.assertIn('dep.External#work()',targets(warning['revision']))
        self.cli('index','build','--strict',code=3,timeout=180)
        self.assertEqual(self.cli('overview')[1]['revision'],warning['revision'])
        pom.write_text(complete)
        jar.rename(jar.with_suffix('.unavailable'))
        manifest=export()
        self.assertEqual(manifest['dependency_mode'],'source_only_fallback')
        self.assertEqual(next(m for m in manifest['modules'] if m['id']=='app')['classpath_status']['MAIN'],
                         'unavailable')
        records,degraded=self.cli('index', 'build',timeout=180)
        self.assertEqual(records[0]['mode'],'full')
        self.assertEqual(records[0]['analysis_mode'],'source_only')
        self.assertFalse(degraded['evidence']['semantic'])
        self.assertIn('CLASSPATH_UNAVAILABLE',degraded['evidence']['reasons'])
        report=self.cli('report', 'show',degraded['report'])[0][0]
        self.assertEqual(report['summary']['analysis_mode'],'source_only')
        self.assertEqual(report['summary']['classpath_status'],'unavailable')
        self.assertIn('lib.Library#work()',targets(degraded['revision']))
        self.assertNotIn('dep.External#work()',targets(degraded['revision']))
        with contextlib.closing(sqlite3.connect(active_graph(self.home, degraded['revision']))) as db:
            self.assertGreater(db.execute("SELECT count(*) FROM index_diagnostics WHERE code='CLASSPATH_UNAVAILABLE'").fetchone()[0],0)
        methods,_=self.cli('resolve','app.App#run()')
        self.assertTrue(methods)
        self.assertTrue(self.cli('source',methods[0]['id'])[0])
        self.assertTrue(self.cli('search', 'code','Library')[0])
        _,strict=self.cli('index', 'build','--strict',code=3,timeout=180)
        self.assertEqual(strict['publication'],'retained')
        self.assertEqual(self.cli('overview')[1]['revision'],degraded['revision'])
        # Delta and no-change paths retain exactly the same global warning counts.
        caller.write_text(caller.read_text().replace('"ok"','"changed"'))
        _,delta=self.cli('index', 'build',timeout=180)
        delta_graph=self.canonical(delta['revision'])
        _,fresh=self.cli('index', 'build','--full',timeout=180)
        before = self.canonical(fresh['revision'])
        self.assertEqual(delta_graph, before)
        records, unchanged = self.cli('index', 'build', timeout=180)
        self.assertEqual(before, self.canonical(unchanged['revision']))
        self.assertEqual(unchanged['revision'],fresh['revision'])
        self.assertEqual(unchanged['publication'],'unchanged')
        self.assertEqual(unchanged['manifest'], fresh['manifest'])
        self.assertFalse(unchanged['evidence']['semantic'])
        jar.write_bytes(original);export()
        records,recovered=self.cli('index', 'build',timeout=180)
        self.assertEqual(records[0]['mode'],'full')
        self.assertIn('dep.External#work()',targets(recovered['revision']))
        old_report=self.cli('report', 'show',degraded['report'])[0][0]
        self.assertEqual(old_report['summary']['analysis_mode'],'source_only')
        self.assertFalse(old_report['summary']['evidence']['semantic'])
        recovered_graph=self.canonical(recovered['revision'])
        _,fresh=self.cli('index', 'build','--full',timeout=180)
        self.assertEqual(recovered_graph,self.canonical(fresh['revision']))
        # Selected=false prerequisites remain semantic inputs in source-only mode.
        jar.rename(jar.with_suffix('.missing'));export(selected=True)
        _,selected=self.cli('index', 'build',timeout=180)
        self.assertIn('lib.Library#work()',targets(selected['revision']))
        with contextlib.closing(sqlite3.connect(active_graph(self.home, selected['revision']))) as db:
            self.assertEqual(db.execute("SELECT count(*) FROM nodes WHERE source_file LIKE 'lib/%'").fetchone()[0],0)
        # Missing unused dependencies still fail the strict quality gate.
        caller.write_text('package app; class App {void run(){lib.Library.work();}}')
        self.cli('index', 'build','--strict',code=3,timeout=180)

    # Shared fixture helpers never contain legacy acceptance cases.
    def test_mixed_java_rust_delta_full_and_strict_preserve_both_languages(self):
        (self.project/'Cargo.toml').write_text('[package]\nname="mixed_fixture"\nversion="0.1.0"\nedition="2021"\n[lib]\npath="rustsrc/lib.rs"\n')
        (self.project/'rustsrc').mkdir()
        source=self.project/'rustsrc/lib.rs'
        source.write_text('pub fn rust_answer() -> i32 { 1 }\n')
        config=self.project/'.code-ana/config.toml'
        config.write_text(config.read_text().replace('[[modules]]', '[languages.rust]\nenabled=true\n[resources.index]\njava_native_heap_bytes=134217728\njava_compiler_heap_bytes=67108864\njava_parallelism=1\n[[modules]]', 1))
        subprocess.run(['cargo','generate-lockfile','--offline'],cwd=self.project,check=True,capture_output=True)
        subprocess.run([sys.executable,str(ROOT/'scripts/export-rust-inputs.py'),'--project',str(self.project),'--worker',str(BIN/'codeana-rust-worker')],check=True,capture_output=True,text=True)
        first=self.cli('index', 'build','--full',timeout=180)[1]['revision']
        def languages(revision):
            with contextlib.closing(sqlite3.connect(active_graph(self.home, revision))) as db, db:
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
        _,failed=self.cli('index', 'build',code=1,timeout=180)
        self.assertEqual(failed['code'],'TARGET_JDK_REQUIRED')
        self.assertEqual(self.cli('overview')[1]['revision'],first)
        self.assertEqual(worker_children(),previous_children)
        config.write_text(original_config)
        first_languages=languages(first)
        source.write_text('pub fn rust_answer() -> i32 { 2 }\npub fn added() -> i32 { rust_answer() }\n')
        delta=self.cli('index', 'build',timeout=180)[1]['revision']
        delta_graph=self.canonical(delta)
        with contextlib.closing(sqlite3.connect(active_graph(self.home, delta))) as db:
            self.assertGreater(db.execute('SELECT count(*) FROM rust_source_states').fetchone()[0],0)
        full=self.cli('index', 'build','--full',timeout=180)[1]['revision']
        self.assertEqual(delta_graph,self.canonical(full))
        self.assertEqual(first_languages.get('java'),languages(full).get('java'))
        with contextlib.closing(sqlite3.connect(active_graph(self.home, full))) as db:
            self.assertGreater(db.execute('SELECT count(*) FROM rust_source_states').fetchone()[0],0)
        self.cli('index', 'build','--strict',code=3,timeout=180)
        self.assertEqual(self.cli('overview')[1]['revision'],full)

    def canonical(self, revision):
        return read_graph_snapshot(self.home, revision)

    def test_graph_full_delta_delete_and_rebuild_in_place(self):
        control=self.project/'lombok.config'
        control.write_text('config.stopBubbling = true\n')
        config=self.project/'.code-ana/config.toml'
        config.write_text(config.read_text()+'\n[languages.java.lombok]\nmode="model"\n')
        (self.project/'src/p/Extra.java').write_text('package p; @Deprecated class Extra { String read(Service s){return s.greet("汉字🧪");} }')
        _,first=self.cli('index', 'build','--full',timeout=180)
        live = active_graph(self.home, first['revision'])
        identity = (live.stat().st_dev, live.stat().st_ino)
        frozen=self.cli_record('source','lombok.config','--source-mode', 'archive', '--revision',first['revision'])
        self.assertEqual(frozen['text'],control.read_text())
        before=self.canonical(first['revision'])
        worker=self.java_worker_pid();self.assertIsNotNone(worker)
        self.assertTrue(before['nodes']);self.assertTrue(before['call_sites']);self.assertTrue(before['annotations'])
        rows,_=self.cli('resolve','p.Service');self.assertTrue(rows)
        path=self.project/'src/p/Extra.java'
        path.write_text(path.read_text().replace('s.greet("汉字🧪")','s.identity("汉字🧪")'))
        rows,delta=self.cli('index', 'build',timeout=180)
        self.assertEqual(rows[0]['mode'],'delta')
        changed=self.canonical(delta['revision'])
        self.assertEqual(self.java_worker_pid(),worker)
        _,full=self.cli('index', 'build','--full',timeout=180)
        self.assertEqual(changed,self.canonical(full['revision']))
        self.assertEqual(self.java_worker_pid(),worker)
        self.assert_reclaimed(first['revision'])
        path.unlink()
        _,delta=self.cli('index', 'build',timeout=180)
        removed=self.canonical(delta['revision'])
        _,full=self.cli('index', 'build','--full',timeout=180)
        self.assertEqual(removed,self.canonical(full['revision']))
        self.assertFalse(any(r[12]=='src/p/Extra.java' for r in removed['nodes']))
        self.assertEqual(active_graph(self.home, full['revision']), live)
        self.assertEqual((live.stat().st_dev, live.stat().st_ino), identity)

    def test_search_calls_source_and_external_resolution(self):
        _,publication=self.cli('index', 'build','--full',timeout=180)
        rows,_=self.cli('resolve','p.Service#greet(java.lang.String)')
        self.assertEqual(len(rows),1);method=rows[0]['id']
        calls,_=self.cli('calls',method);self.assertTrue(calls)
        sites = self.cli('call-sites', method)[0]
        self.assertTrue(sites)
        for site in sites:
            candidates = self.cli('dispatch', site['id'])[0]
            self.assertTrue(candidates)
            self.assertTrue(all(row.get('algorithm') in (None, 'exact', 'CHA') for row in candidates))
        self.cli('relations', 'runtime', 'p.Service')
        source,_=self.cli('source',method);self.assertTrue(source)
        external,_=self.cli('resolve','java.lang.String#trim()');self.assertTrue(external)
        self.assertEqual(external[0]['kind'],'external_symbol')
        found,_=self.cli('resolve','p.Service');self.assertTrue(found)
        searched,_=self.cli('search', 'code','Service');self.assertTrue(searched)
        revision = publication['revision']
        (main,) = self.cli('resolve', 'main', '--unique', '--revision', revision)[0]
        args = ('calls', main['id'], '--revision', revision)
        expected = self.cli(*args, '--json')[0]
        self.assertGreater(len(expected), 1)
        rendered = self.cli(*args, text=True, raw=True)
        self.assertEqual(rendered.count('src/p/App.java'), 1)
        self.assertIn('  file: src/p/App.java\n', rendered)
        spec = self.root / 'calls.txt'
        spec.write_text('resolve main --unique\ncalls --from entity\n')
        pipeline = ('query', 'pipeline', spec, '--revision', revision)
        self.assertEqual(self.cli(*pipeline, '--json')[0], expected)
        self.assertEqual(self.cli(*pipeline, text=True, raw=True), rendered)
        page = self.cli(*args, '--limit', '1',
                        '--max-bytes', '2048', text=True, raw=True)
        for i, relation in enumerate(expected):
            self.assertTrue(page.startswith(f'revision: {revision}\nmain {short_ref(main["id"])}\n  file: src/p/App.java\n'))
            self.assertIn(short_ref(relation['to']), page)
            for location in relation['locations']:
                coordinates = location['range']
                self.assertIn(f"@{coordinates['begin_line']}:{coordinates['begin_column']}–"
                              f"{coordinates['end_line']}:{coordinates['end_column']} {short_ref(location['id'])}", page)
            self.assertLessEqual(len(page.encode()), 2048)
            self.assertTrue(page.endswith('end\n'))
            cursor = next((line.removeprefix('cursor: ') for line in page.splitlines()
                           if line.startswith('cursor: ')), None)
            if i + 1 < len(expected):
                self.assertIsNotNone(cursor)
                page = self.cli('calls', '--cursor', cursor, text=True, raw=True)
            else:
                self.assertIsNone(cursor)
        with contextlib.closing(sqlite3.connect(active_graph(self.home, publication['revision']))) as db:
            self.assertTrue(db.execute("SELECT rowid FROM node_names WHERE node_names MATCH ?",('\"Service\"*',)).fetchall())

    def test_xml_resource_identity_and_incremental_equivalence(self):
        config=self.project/'.code-ana/config.toml'
        config.write_text(config.read_text().replace('[languages.java.extensions.spring]\nenabled = false','[languages.java.extensions.spring]\nenabled = true\nxml = true'))
        (self.project/'src/p/XmlChild.java').write_text('package p; class XmlBase { public void setName(String x){} public void setPeer(XmlChild x){} } class XmlChild extends XmlBase {}')
        xml=self.project/'beans.xml';xml.write_text('<beans><bean id="service" class="p.XmlChild"><property name="name" value="one"/></bean></beans>')
        prop = '<property name="peer"\r\n ref="service"/>'
        client = self.project/'clients.xml'
        client.write_bytes(('<beans><!-- 中文😀 --><bean id="client" class="p.XmlChild">'+prop+'</bean></beans>').encode())
        _,first=self.cli('index', 'build','--full',timeout=180)
        original=self.canonical(first['revision'])
        with contextlib.closing(sqlite3.connect(active_graph(self.home, first['revision']))) as db:
            resources=db.execute("SELECT module,scope FROM nodes WHERE source_file='beans.xml'").fetchall()
            self.assertTrue(resources);self.assertEqual(set(resources),{('app','MAIN')})
            self.assertTrue(db.execute("""
                SELECT 1 FROM edges e JOIN nodes n ON e.target_id=n.id
                WHERE e.source_file='clients.xml' AND e.relation='WIRES'
                  AND n.source_file='src/p/XmlChild.java'
            """).fetchone(), 'the client XML wiring must be retained in the public graph')
        wires = self.cli('references', 'p.XmlChild', '--direction', 'out', '--relation', 'config')[0]
        wire = next(r for r in wires if r['relation']=='wires_possible' and r['source']=='clients.xml')
        self.assertEqual(self.cli_record('source', wire['id'])['text'], prop)
        original_client = client.read_bytes()
        client.write_bytes(original_client+b'\n')
        self.assertIn('SOURCE_HASH_MISMATCH', self.cli('source', wire['id'], code=1, raw=True))
        client.write_bytes(original_client)
        xml.write_text('<beans><bean id="other" class="p.XmlChild"><property name="name" value="two"/></bean></beans>')
        _,delta=self.cli('index', 'build',timeout=180);changed=self.canonical(delta['revision'])
        _,full=self.cli('index', 'build','--full',timeout=180)
        self.assertEqual(changed,self.canonical(full['revision']))
        self.assertTrue(original['nodes'])
        self.assert_reclaimed(first['revision'])

    def test_retained_unchanged_evidence(self):
        first = self.cli('index', 'build', '--full', timeout=180)[1]['revision']
        graph = active_graph(self.home, first)
        for semantic, enumeration, strict in product((False, True), repeat=3):
            with self.subTest(semantic=semantic, enumeration=enumeration, strict=strict):
                # Isolated fixture: real indexes record complete enumeration, synthesize
                # both values in the retained snapshot to exercise the unchanged path.
                with contextlib.closing(sqlite3.connect(graph)) as db:
                    evidence = json.loads(db.execute('SELECT evidence FROM live_index').fetchone()[0])
                    evidence.update(semantic=semantic, enumeration=enumeration)
                    db.execute('UPDATE live_index SET evidence=?', (json.dumps(evidence),))
                    db.commit()
                rejected = strict and not (semantic and enumeration)
                args = ('--strict',) if strict else ()
                _, result = self.cli('index', 'build', *args, code=3 if rejected else 0, timeout=180)
                self.assertEqual(result['publication'], 'retained' if rejected else 'unchanged')
                self.assertEqual(result['revision'], first)
                for field in ('semantic', 'enumeration'):
                    self.assertEqual(result['evidence'][field], evidence[field])

    def test_unchanged_index_preserves_graph_and_fts(self):
        _,first=self.cli('index', 'build','--full',timeout=180);before=self.canonical(first['revision'])
        worker=self.java_worker_pid();self.assertIsNotNone(worker)
        for _ in range(2):
            _,next=self.cli('index', 'build',timeout=180)
            self.assertEqual(before,self.canonical(next['revision']))
            self.assertEqual(worker,self.java_worker_pid())
        rows,_=self.cli('resolve','p.Service');self.assertTrue(rows)

    def test_native_heap_exhaustion_preserves_head_and_restarts_worker(self):
        source=self.project/'src/p/App.java'
        original=source.read_text()
        _,first=self.cli('index', 'build','--full',timeout=180)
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
        _,failure=self.cli('index', 'build','--full',code=1,timeout=180)
        self.assertIn('NATIVE_HEAP_EXHAUSTED',failure['message'])
        self.assertEqual(self.cli('overview')[1]['revision'],first['revision'])
        config.write_text(previous)
        source.write_text(original)
        _,recovered=self.cli('index', 'build','--full',timeout=180)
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
        _,recovered=self.cli('index', 'build','--full',timeout=180)
        self.assertIsNotNone(self.java_worker_pid())
        self.assertEqual(graph,self.canonical(recovered['revision']))
        self.assert_reclaimed(before)
        worker=self.java_worker_pid()
        _,next=self.cli('index', 'build','--full',timeout=180)
        self.assertEqual(worker,self.java_worker_pid())
        self.assertEqual(graph,self.canonical(next['revision']))

# Explicit suite avoids inheriting the legacy capability matrix.
def load_tests(loader,tests,pattern):
    names = [
        'test_wiring_occurrences',
        'test_javac_constants_and_invocation_evidence',
        'test_native_visibility_alias_and_frozen_no_match_evidence',
        'test_blob_compression_switch_preserves_active_archives_and_refresh',
        'test_maven_fallback_transitions_preserve_source_and_strict_head',
        'test_mixed_java_rust_delta_full_and_strict_preserve_both_languages',
        'test_graph_full_delta_delete_and_rebuild_in_place',
        'test_search_calls_source_and_external_resolution',
        'test_xml_resource_identity_and_incremental_equivalence',
        'test_retained_unchanged_evidence',
        'test_unchanged_index_preserves_graph_and_fts',
        'test_worker_cancel_crash_and_restart_preserves_graph']
    if os.environ.get('CODEANA_JAVA_BACKEND', 'native') == 'native':
        names.append('test_native_heap_exhaustion_preserves_head_and_restarts_worker')
    return unittest.TestSuite(GraphStorage(name) for name in names)

if __name__=='__main__': unittest.main()
