#!/usr/bin/env python3
"""Run actual release-package CLI/daemon/native smoke without rebuilding frozen artifacts.

This certifies the packaged runtime only. All Java parity and exclusive capacity
gates remain independently required; this fixture does not sign final acceptance.
"""
import argparse
import json
import os
import pathlib
import sys
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1] / 'scripts'))
from cli_response import decode_response
import subprocess
import shutil
from java_product_runtime import sha
import tempfile
import time

import java_product_runtime as alignment
from acceptance_support import sha256
from java_product_runtime import inventory
from sdk_fixtures import JAVA_COMPILER_BRIDGES


def atomic_binary_copy(source, destination):
    with tempfile.NamedTemporaryFile(dir=destination.parent, prefix='.release-test-', delete=False) as stream:
        stage = pathlib.Path(stream.name)
    try:
        shutil.copy2(source, stage)
        os.replace(stage, destination)
    finally:
        stage.unlink(missing_ok=True)


JAVA_BINARIES = ('codeana-cli', 'codeana-daemon', 'codeana-java-worker',
                 'codeana-rust-worker', 'codeana-export-java-inputs')


def release_artifacts():
    """Freeze the actual packaging inputs, including the migrated adapter bundle."""
    root = alignment.ROOT
    files = [root / 'target/release' / name for name in JAVA_BINARIES]
    files += [root / 'lang-java-adaptor/target' / name for name in
              (*JAVA_COMPILER_BRIDGES.values(), 'maven-input-worker.jar',
               'native/libcodeana_java.dylib', 'native/manifest.json')]
    return {str(path.relative_to(root)): sha256(path) for path in files}


def packaged_fixture_smoke(package, evidence, binaries=None):
    """Exercise shipped source/config and automatic daemon start, not a generated fixture."""
    with tempfile.TemporaryDirectory(prefix='codeana-release-demo-') as folder:
        workspace=pathlib.Path(folder);project=workspace/'project';home=workspace/'home'
        shutil.copytree(package/'fixtures/base',project);home.mkdir(mode=0o700)
        jdk=pathlib.Path(os.environ.get('CODEANA_JAVA8_HOME', pathlib.Path.home()/'.sdkman/candidates/java/8.0.492-zulu'))
        (home/'config.toml').write_text('schema_version=1\nkind="user"\n[limits]\nmax_workers=1\n'
            '[toolchains.java8]\nlanguage="java"\nhome='+json.dumps(str(jdk))+'\n')
        binary_dir = binaries or package/'bin'
        command=[str(binary_dir/'codeana-cli'),'--home',str(home),'--project',str(project)]
        steps=[]
        primary_failure = None
        try:
            stopped = subprocess.run(command[:3]+['daemon', 'status'], capture_output=True, text=True, timeout=15)
            (evidence/'initial-status.stdout').write_text(stopped.stdout)
            stopped.check_returncode()
            assert 'state: stopped' in stopped.stdout and not (home/'catalog.db').exists()
            maven = workspace/'maven'
            maven.mkdir()
            (maven/'pom.xml').write_text('<project><modelVersion>4.0.0</modelVersion>'
                '<groupId>dev.codeana.fixture</groupId><artifactId>packaged-export</artifactId><version>1</version>'
                '<properties><maven.compiler.source>1.8</maven.compiler.source></properties></project>\n')
            manifest = maven/'inputs.json'
            exported = subprocess.run([binary_dir/'codeana-export-java-inputs', '--project', maven,
                                      '--output', manifest, '--offline', '--java-home', jdk],
                                      capture_output=True, text=True, timeout=180)
            (evidence/'maven.stdout').write_text(exported.stdout)
            (evidence/'maven.stderr').write_text(exported.stderr)
            exported.check_returncode()
            data = json.loads(manifest.read_text())
            assert data['schema_version'] == 5
            assert data['receipt']['extension_sha256'] == sha256(package/'lib/java/maven-input-worker.jar')
            steps.append(dict(name='maven-export', schema_version=5, exit_code=0))
            for name, argument in (('index', 'build'), ('calls', 'main'), ('source', 'main')):
                result=subprocess.run(command + [name, argument, '--json', '--detail'],
                    capture_output=True,text=True,timeout=180)
                (evidence/(name+'.stdout')).write_text(result.stdout)
                (evidence/(name+'.stderr')).write_text(result.stderr)
                if result.returncode:
                    raise ValueError('PACKAGED_FIXTURE_QUERY_FAILED: '+name+' '+result.stdout[-2000:]+' '+result.stderr[-2000:])
                records, terminal = decode_response(result.stdout)
                if terminal['execution'] != 'completed' or not records:
                    raise ValueError('PACKAGED_FIXTURE_QUERY_FAILED: '+name+' '+result.stdout[-2000:]+' '+result.stderr[-2000:])
                if name=='index' and (terminal['publication']!='published'
                    or terminal['evidence'].get('semantic') is not True or records[0].get('facts',0)<=0):
                    raise ValueError('PACKAGED_FIXTURE_EMPTY_OR_INCOMPLETE_INDEX')
                steps.append(dict(name=name,records=len(records),exit_code=result.returncode))
            running = subprocess.run(command[:3]+['daemon', 'status', '--detail', '--json'],
                                     capture_output=True, text=True, timeout=15)
            (evidence/'running-status.json').write_text(running.stdout)
            running.check_returncode()
            [state] = decode_response(running.stdout)[0]
            assert state['state'] == 'running' and state['build_profile'] == 'release'
            assert pathlib.Path(state['executable']) == (binary_dir/'codeana-daemon').resolve()
        except BaseException as error:
            primary_failure = error
            raise
        finally:
            daemon_log = home/'daemon.log'
            if daemon_log.exists():
                shutil.copy2(daemon_log, evidence/'daemon.log')
            stopped=subprocess.run(command[:3] + ['daemon','stop'],capture_output=True,text=True,timeout=30)
            (evidence/'stop.stdout').write_text(stopped.stdout)
            (evidence/'stop.stderr').write_text(stopped.stderr)
            if stopped.returncode and primary_failure is None:
                raise ValueError('PACKAGED_FIXTURE_DAEMON_STOP_FAILED')
        return steps


def main():
    parser=argparse.ArgumentParser();parser.add_argument('--evidence',type=pathlib.Path)
    parser.add_argument('--package', type=pathlib.Path, help='Use the sealed verified-jvm distribution unchanged')
    parser.add_argument('--runtime-root',type=pathlib.Path)
    parser.add_argument('--bin-root',type=pathlib.Path,
        help='Keep existing application paths; binaries and installed bundle must match the package byte-for-byte')
    parser.add_argument('--stage-release',action='store_true',
        help='Temporarily stage package binaries into --bin-root, archive and restore original bytes')
    args=parser.parse_args()
    if args.stage_release and not args.bin_root:
        parser.error('--stage-release requires --bin-root')
    if args.runtime_root:
        alignment.ROOT=args.runtime_root.resolve()
    base=(args.evidence or alignment.ROOT/'target/java-alignment/evidence'/
          ('release-package-'+time.strftime('%Y%m%d-%H%M%S')+'-'+str(os.getpid()))).resolve()
    base.mkdir(parents=True,exist_ok=False)
    frozen=alignment.input_files();artifacts=release_artifacts()
    package=base/'package';started=time.monotonic()
    report=dict(kind='release_package_real_runtime',all_ok=False,full_semantic_diff_accepted=False,
                final_capacity_accepted=False,inputs=frozen,artifacts=artifacts,gates=[])
    original_binaries={}
    try:
        if args.package:
            package = args.package.resolve()
            sdk = json.loads((package/'lib/java/native/manifest.json').read_text())
            runtime = sdk['backend']['runtime']
            if runtime['build_mode'] != 'verified-jvm' or runtime['gc'] != 'G1':
                raise ValueError('FORMAL_NATIVE_G1_REQUIRED')
            report['package'] = str(package)
        else:
            with (base/'package.log').open('wb') as log:
                subprocess.run(['./scripts/package-java.sh','--from-build','--output',str(package)],
                               cwd=alignment.ROOT,stdout=log,stderr=subprocess.STDOUT,check=True,timeout=60)
        before=inventory(package)
        entries=(package/'SHA256SUMS').read_text().splitlines()
        expected={}
        for entry in entries:
            checksum,path=entry.split('  ',1)
            target=package/path
            if not target.resolve().is_relative_to(package):raise ValueError('PACKAGE_CHECKSUM_PATH')
            if sha256(target)!=checksum:raise ValueError('PACKAGE_CHECKSUM_MISMATCH: '+path)
            if path in expected:raise ValueError('DUPLICATE_PACKAGE_CHECKSUM: '+path)
            expected[path]=checksum
        if expected!={key:value for key,value in before.items() if key!='SHA256SUMS'}:
            raise ValueError('INCOMPLETE_PACKAGE_CHECKSUMS')
        binaries = args.bin_root.resolve() if args.bin_root else package/'bin'
        if args.stage_release:
            active=subprocess.check_output(['ps','-axo','pid=,comm='],text=True)
            for line in active.splitlines():
                fields=line.strip().split(None,1)
                if len(fields)==2 and fields[1].startswith(str(binaries)+'/codeana-'):
                    raise ValueError('STOP_RUNTIME_BEFORE_RELEASE_TEST: '+fields[0])
            saved=base/'original-binaries';saved.mkdir()
            for name in JAVA_BINARIES:
                path=binaries/name
                shutil.copy2(path,saved/name)
                original_binaries[path]=saved/name
                atomic_binary_copy(package/'bin'/name,path)
            report['temporarily_staged_release']=True
        if args.bin_root:
            for name in JAVA_BINARIES:
                if sha256(binaries/name) != sha256(package/'bin'/name):
                    raise ValueError('PACKAGE_STABLE_BINARY_MISMATCH: '+name)
            for name in ('native/libcodeana_java.dylib', *JAVA_COMPILER_BRIDGES.values(), 'maven-input-worker.jar', 'native/manifest.json'):
                if sha256(binaries.parent/'lib/java'/name) != sha256(package/'lib/java'/name):
                    raise ValueError('PACKAGE_STABLE_BUNDLE_MISMATCH: '+name)
        report['execution_binary_directory']=str(binaries)
        report['package_bytes_verified_at_execution_paths']=bool(args.bin_root)
        environment=dict(os.environ,CODEANA_TEST_BIN=str(binaries),CODEANA_TEST_FIXTURES=str(package/"fixtures"),CODEANA_JAVA_BACKEND="native")
        planned_gates=[('typed_graph', 'java_graph_storage.py', None),
                                       ('comments', 'comment_search_e2e.py', None),
                                       ('java17', 'java17_e2e.py', None),
                                       ('java25', 'java25_e2e.py', None),
                                       ('comment_lifecycle', 'comment_lifecycle_e2e.py', None),
                                       ('comment_ownership', 'comment_ownership_e2e.py', None),
                                       ('wrong_jdk', 'java_native_environment.py', None)]
        shipped_gate='shipped_fixture_automatic_daemon_index_calls_source'
        report['expected_gates']=[gate[0] for gate in planned_gates]+[shipped_gate]
        for name,script,selector in planned_gates:
            command=[os.sys.executable,'-m','unittest','discover','-s','tests','-p',script,'-v']
            if selector:
                command += ['-k', selector]
            log=base/(name+'.log')
            with log.open('wb') as stream:
                result=subprocess.run(command,cwd=alignment.ROOT,env=environment,stdout=stream,
                                      stderr=subprocess.STDOUT,timeout=900)
            report['gates'].append(dict(name=name,exit_code=result.returncode,log_sha256=sha256(log)))
        demo=base/'shipped-fixture';demo.mkdir()
        report['shipped_fixture_steps']=packaged_fixture_smoke(package,demo,binaries)
        report['gates'].append(dict(name=shipped_gate,exit_code=0))
        current_package=inventory(package)
        current_inputs=alignment.input_files();current_artifacts=release_artifacts()
        report.update(package_files=before,changed_package=sorted(key for key in before.keys()|current_package.keys()
            if before.get(key)!=current_package.get(key)))
        report['changed_inputs']=sorted(key for key in frozen.keys()|current_inputs.keys()
            if frozen.get(key)!=current_inputs.get(key))
        report['changed_artifacts']=sorted(key for key in artifacts.keys()|current_artifacts.keys()
            if artifacts.get(key)!=current_artifacts.get(key))
        report['all_ok']=[gate['name'] for gate in report['gates']]==report['expected_gates'] and all(g['exit_code']==0 for g in report['gates']) and not any(
            report[key] for key in ('changed_package','changed_inputs','changed_artifacts'))
    except Exception as failure:
        report.update(failure=str(failure),failure_type=type(failure).__name__)
    finally:
        for path, saved in original_binaries.items():
            atomic_binary_copy(saved,path)
        if original_binaries:
            report['original_binaries_restored']=all(sha(path)==sha(saved) for path,saved in original_binaries.items())
            report['all_ok'] &= report['original_binaries_restored']
    report['elapsed_seconds']=round(time.monotonic()-started,3)
    (base/'receipt.json').write_text(json.dumps(report,ensure_ascii=False,indent=2)+'\n')
    print(base/'receipt.json',flush=True)
    return 0 if report['all_ok'] else 1


if __name__=='__main__':raise SystemExit(main())
