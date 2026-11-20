#!/usr/bin/env python3
"""Run local functional and coverage gates against fixed development paths."""

import argparse
from collections import Counter
from contextlib import contextmanager
import fcntl
import importlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import time
import unittest

from acceptance_support import atomic_json, identities, run_command, sha256, summarize
from backend_test_support import select_cases
from coverage_support import (JAVA_MODULES, ROOT, changes, coverage_summary,
                              read_go, read_jacoco, read_lcov, source_scope)
import java_jvm_product_gate as evidence
from java_release import atomic_binary_copy
from scenario_support import (BACKENDS, PLATFORM, TS_COMPONENT_GROUPS, group_cases,
                              registered_cases, scenarios, verify_required)


FAST_MODULES = (
    'rust_graph_e2e', 'cli_contract_e2e', 'query_batch_e2e', 'live_index_e2e',
    'diagnostics_profile_tests', 'rust_language_e2e', 'rust_comment_e2e', 'rust_dogfood_tests',
    'sdkman_java_tests', 'java_bundle_manifest_tests', 'sdk_manifest_tests', 'java_package_tests',
    'java_reference_tests', 'java_compact_single_tests', 'rust_upstream_text_search',
)
FULL_MODULES = (
    'java_native_lifecycle', 'java_graph_storage', 'comment_search_e2e', 'java17_e2e',
    'comment_lifecycle_e2e', 'comment_ownership_e2e', 'java_resource_limits',
    'java_native_environment', 'java_maven_alignment',
    'python_language_e2e', 'python_comment_e2e', 'python_inputs_test', 'comment_mixed_e2e',
    'prepared_inputs_e2e', 'multilang_analysis_e2e', 'analysis_resources_e2e',
    'analysis_resources_history_e2e', 'analysis_resources_mixed_e2e',
    'typescript_product_e2e', 'typescript_resources_e2e', 'typescript_faults_e2e',
)
CARGO = ['cargo', 'test', '--workspace', '--locked']


class GateFailure(Exception):
    pass


def require(condition, message):
    if not condition:
        raise GateFailure(message)


def backend_scope(paths):
    backend_paths = {
        'java': ('lang-java-adaptor/', 'crates/java-worker/', 'tests/java_', 'tests/java17_'),
        'rust': ('lang-rust-adaptor/', 'crates/rust-worker/', 'tests/rust_language_', 'tests/rust_comment_'),
        'python': ('lang-python-adaptor/', 'scripts/export-python-inputs.py', 'tests/python_'),
        'typescript': ('lang-typescript-adaptor/', 'crates/typescript-worker/', 'tests/typescript_'),
    }
    shared = ('crates/', 'proto/', 'tests/live_index_e2e.py', 'tests/git_history_e2e.py',
              'tests/multilang_analysis_e2e.py', 'tests/prepared_inputs_e2e.py',
              'tests/scenarios.toml', 'tests/product_support.py', 'tests/local_test_gate.py',
              'Cargo.toml', 'Cargo.lock')
    backends = set()
    for path in paths:
        native = {group for group, prefixes in backend_paths.items() if path.startswith(prefixes)}
        if native:
            backends.update(native)
        elif path.startswith(shared) and not path.startswith('crates/mock-worker/'):
            return BACKENDS
    return backends


@contextmanager
def stable_path_lock():
    with (ROOT/'target/.local-test-gate.lock').open('a') as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise GateFailure('another local gate holds the development binary paths') from error
        yield


def require_inactive_runtime():
    prefix = str(ROOT/'target/debug') + '/codeana-'
    listing = subprocess.check_output(['ps', '-axo', 'pid=,comm='], text=True)
    active = [line.strip().split(None, 1)[0] for line in listing.splitlines() if prefix in line]
    require(not active, 'stop runtimes using the development binaries before the gate: ' + ','.join(active))


def sdk_files(directory):
    manifest = directory/'manifest.json'
    require(manifest.is_file(), f'missing SDK manifest {manifest}')
    files = [manifest]
    parent = directory.parent if directory == ROOT/'target/lib/java/native' else directory
    for key in json.loads(manifest.read_text())['files']:
        file = parent/key
        require(file.is_file(), f'incomplete SDK: {file}')
        files.append(file)
    return files


def cargo_cases(path):
    return [
        dict(id=name, status={'ok': 'passed', 'FAILED': 'failed', 'ignored': 'skipped'}[status])
        for name, status in re.findall(r'^test (.+?) \.\.\. (ok|FAILED|ignored)(?:,.*)?$',
                                      path.read_text(errors='replace'), re.MULTILINE)
    ]


def run_python_suite(output, group, backends):
    rows, excluded = group_cases(scenarios(), {group}, backends)
    require(rows, f'empty scenario selection for {group}')
    expected = registered_cases(rows)
    modules = {'fast': FAST_MODULES, 'full': FULL_MODULES, 'smoke': ()}[group]
    discovered = []
    for name in modules:
        loader = unittest.TestLoader()
        module = importlib.import_module(name)
        discovered.extend(evidence.flatten(loader.loadTestsFromModule(module)))
        require(not loader.errors, f'{name}: {loader.errors}')
    tests, outside = select_cases(discovered, backends)
    excluded.update(outside)
    ids = {test.id() for test in tests}
    if group != 'fast':
        tests.extend(case for case in expected if case.id() not in ids)
    expected_ids = [case.id() for case in tests]
    require(expected_ids, f'empty {group} test suite')
    require(not any(count > 1 for count in Counter(expected_ids).values()), f'duplicate {group} case')
    output.mkdir()
    os.environ['CODEANA_TEST_FAILURE_EVIDENCE'] = str(output/'failures')
    evidence.PROGRESS_FILE = output/'progress.json'
    atomic_json(output/'expected-cases.json', expected_ids)
    with (output/'tests.log').open('w') as log:
        run = unittest.TextTestRunner(stream=log, verbosity=2, resultclass=evidence.ReceiptResult)
        result = run.run(unittest.TestSuite(tests))
    receipt = summarize(expected_ids, result.cases, {}, {})
    receipt['required'] = verify_required(rows, result.cases)
    receipt['excluded'] = excluded
    receipt['backends'] = sorted(backends)
    if receipt['required']['status'] != 'passed':
        receipt['status'] = 'failed'
    atomic_json(output/'receipt.json', receipt)
    atomic_json(evidence.PROGRESS_FILE, {'status': receipt['status'], 'cases': receipt['cases']})
    print(f"{group}: {receipt['status']}, {receipt['executed_count']} cases, see {output/'receipt.json'}")
    return receipt['status'] == 'passed'


class LocalGate:
    def __init__(self, args):
        self.args = args
        self.output = args.evidence.resolve()
        require(self.output.is_relative_to(ROOT/'target'), 'evidence must be a new directory under target/')
        self.output.mkdir(parents=True, exist_ok=False)
        self.steps = {}
        self.result = {'profile': args.profile, 'platform': PLATFORM, 'status': 'running',
                       'steps': self.steps}
        self.rows = scenarios()
        self.env = dict(os.environ, PYTHONDONTWRITEBYTECODE='1', CARGO_TERM_COLOR='never')
        self.env.pop('CODEANA_TEST_BIN', None)
        self.env.pop('CODEANA_TEST_FIXTURES', None)
        self.env.pop('RUST_TEST_THREADS', None)
        self.env.pop('CODEANA_TEST_FAULT', None)
        self.env.pop('CODEANA_TEST_REAL_JAVA', None)
        self.ts_sdk = Path(self.env.get('CODEANA_TYPESCRIPT_SDK', ROOT/'target/lib/typescript/current')).resolve()
        self.env['CODEANA_TYPESCRIPT_SDK'] = str(self.ts_sdk)
        self.env['CODEANA_JAVA_BACKEND'] = 'native'
        self.java_sdk = ROOT/'target/lib/java/native'
        self.files = {}

    def step(self, name, command, *, env=None, timeout=900):
        require(name not in self.steps, f'duplicate gate step {name}')
        result = run_command(command, self.output/f'{name}.log', timeout,
                             cwd=ROOT, env=self.env if env is None else env)
        self.steps[name] = result
        self.save()
        print(f"{name}: {result['status']} ({result['seconds']:.1f}s)", flush=True)
        require(result['status'] == 'passed', f'{name}: see {result["log"]}')
        return Path(result['log'])

    def save(self):
        atomic_json(self.output/'receipt.json', self.result)

    def python(self, name, script, *args, **options):
        return self.step(name, [sys.executable, script, *args], **options)

    def suites(self, group, backends):
        path = self.output/group
        self.python('python-'+group, __file__, 'suite', path, group, *sorted(backends),
                    timeout=1800)

    def record_rust(self, group, log):
        required, excluded = group_cases(self.rows, {group}, BACKENDS)
        result = verify_required(required, cargo_cases(log))
        result['excluded'] = excluded
        self.result[group + '_scenarios'] = result
        require(result['status'] == 'passed', f'missing or unsuccessful {group} scenario')

    def java_tools(self):
        for major in (8, 17):
            key = f'CODEANA_JAVA{major}_HOME'
            default = {8: '8.0.492-zulu', 17: '17.0.21.0+9-tem'}[major]
            candidate = Path.home()/'.sdkman/candidates/java'/default
            if key not in self.env and (candidate/'bin/javac').is_file():
                self.env[key] = str(candidate)
            home = subprocess.check_output([sys.executable, 'scripts/resolve-sdkman-java.py', str(major)],
                                           cwd=ROOT, env=self.env, text=True).strip()
            self.env[key] = home
            self.env[f'ANATOMIST_TEST_JDK_{major}'] = home

    def runtime_inputs(self, backends):
        files = sorted(path for path in (ROOT/'target/debug').glob('codeana-*')
                       if path.is_file() and not path.suffix)
        if 'java' in backends:
            files.extend(sdk_files(self.java_sdk))
        if 'typescript' in backends:
            files.extend(sdk_files(self.ts_sdk))
        inputs = subprocess.check_output(['git', 'ls-files', '-co', '--exclude-standard', '-z'], cwd=ROOT)
        files.extend(ROOT/os.fsdecode(name) for name in inputs.split(b'\0') if name)
        return files

    def run_products(self, backends, full):
        paths = self.runtime_inputs(backends)
        before = identities(paths)
        self.result['runtime_inputs'] = before
        try:
            self.suites('fast', {'rust'})
            if backends:
                self.suites('smoke', backends)
            if full:
                self.suites('full', backends)
        finally:
            after = identities(paths)
            self.result['artifact_drift'] = sorted(key for key in before if before[key] != after[key])
        require(not self.result['artifact_drift'], 'runtime or source changed during product tests')

    @contextmanager
    def instrumented_products(self, directory):
        """Run instrumented bytes at the normal paths and restore the built binaries."""
        require_inactive_runtime()
        backup = self.output/'debug-binaries-before-coverage'
        backup.mkdir()
        paths = []
        try:
            for name in ('cli', 'daemon', 'mock-worker', 'java-worker', 'rust-worker', 'typescript-worker'):
                filename = 'codeana-'+name
                existing = ROOT/'target/debug'/filename
                compiled = directory/'debug'/filename
                require(existing.is_file() and compiled.is_file(), f'missing coverage binary {filename}')
                shutil.copy2(existing, backup/filename)
                paths.append(existing)
                atomic_binary_copy(compiled, existing)
            yield
        finally:
            require_inactive_runtime()
            for existing in paths:
                original = backup/existing.name
                atomic_binary_copy(original, existing)
                require(sha256(existing)==sha256(original), f'failed to restore {existing}')
            shutil.rmtree(backup)

    def rust_coverage_environment(self):
        self.coverage_tools({'rust'})
        target = ROOT/'target/coverage-build/rust'
        environment = dict(self.env, CARGO_TARGET_DIR=str(target))
        self.step('clean-rust-coverage-data', ['cargo', 'llvm-cov', 'clean', '--profraw-only', '--locked'],
                  env=environment)
        log = self.step('rust-coverage-tests', ['cargo', 'llvm-cov', '--workspace', '--locked',
                        '--tests', '--no-report'], env=environment, timeout=1800)
        build_dir = target/'llvm-cov-target'
        build_environment = dict(self.env, CARGO_TARGET_DIR=str(build_dir))
        variables = self.step('rust-coverage-settings', ['cargo', 'llvm-cov', 'show-env', '--sh'],
                              env=build_environment)
        for line in variables.read_text().split('\n'):
            if line.startswith('export '):
                name, value = shlex.split(line[7:])[0].split('=', 1)
                build_environment[name] = value
        self.step('rust-coverage-binaries', ['cargo', 'build', '--workspace', '--locked'],
                  env=build_environment, timeout=1800)
        return log, environment, build_dir, build_environment['LLVM_PROFILE_FILE']

    def fast(self, backends, full=False, coverage_runtime=False):
        self.step('check-docs', ['just', 'check-docs'])
        self.step('check-architecture', ['just', 'check-architecture'])
        self.python('gate-self-tests', 'tests/local_test_gate_tests.py')
        self.python('check-ddl', 'scripts/generate-compact-schema.py', '--check')
        self.step('format', ['cargo', 'fmt', '--all', '--', '--check'])
        if coverage_runtime:
            log, environment, build_dir, raw_profile = self.rust_coverage_environment()
        else:
            log = self.step('rust-unit-and-integration', CARGO)
        self.record_rust('rust', log)
        ignored = {case['id'] for case in cargo_cases(log) if case['status']=='skipped'}
        allowed = {row.selector: row.group for row in self.rows if row.group in TS_COMPONENT_GROUPS | {'g1'}}
        self.result['rust_environment_exclusions'] = {name: allowed.get(name) for name in sorted(ignored)}
        allowed = set(allowed)
        require(not (ignored-allowed), f'unbound ignored Cargo tests: {sorted(ignored-allowed)}')
        self.step('clippy', ['cargo', 'clippy', '--workspace', '--all-targets', '--locked', '--', '-D', 'warnings'])
        self.step('build-debug', ['cargo', 'build', '--workspace', '--locked'])
        if 'python' in backends:
            self.step('build-python-debug', ['./scripts/build-python.sh'])
        if not coverage_runtime:
            self.run_products(backends, full)
            return
        with self.instrumented_products(build_dir):
            self.env['LLVM_PROFILE_FILE'] = raw_profile
            try:
                self.run_products(backends, full)
            finally:
                self.env.pop('LLVM_PROFILE_FILE')
        self.report_rust_coverage(environment)

    def report_rust_coverage(self, environment):
        report = self.output/'coverage/rust.lcov'
        report.parent.mkdir(exist_ok=True)
        self.step('coverage-rust', ['cargo', 'llvm-cov', 'report', '--lcov', '--output-path', report],
                  env=environment)
        self.files.update(read_lcov(report, 'rust'))

    def runtime_full(self):
        self.java_tools()
        # The coverage reactor also executes the ordinary Java fixtures.
        self.java_coverage()
        self.full_after_java()

    def full_after_java(self):
        backends = BACKENDS
        self.step('python-core', ['just', 'test-python-core'])
        self.env['CODEANA_TEST_MAVEN_WORKER'] = str(ROOT/'lang-java-adaptor/target/jvm/maven-input-worker.jar')
        self.fast(backends, full=True, coverage_runtime=True)
        self.full_component_checks()

    def full_component_checks(self):
        backends = BACKENDS
        self.repeat_process_scenarios()
        self.python('java-maven-export', 'tests/java_maven_export.py')
        g1, _ = group_cases(self.rows, {'g1'}, backends)
        require(len(g1) == 1, 'G1 requires macOS ARM64 and the Native SDK')
        library = next(path for path in sdk_files(self.java_sdk) if path.suffix=='.dylib')
        log = self.step('g1-isolate', ['cargo', 'test', '-p', 'codeana-java-worker', '--locked',
                                     g1[0].selector, '--', '--ignored', '--exact'],
                        env=dict(self.env, CODEANA_TEST_G1_LIBRARY=str(library)))
        self.record_rust('g1', log)
        self.typescript_components()
        native, _ = group_cases(self.rows, {'native-crash'}, backends)
        require(len(native)==1 and native[0].exclusive, 'Native crash test requires the exclusive SDK lane')
        require_inactive_runtime()
        before = identities(sdk_files(self.java_sdk))
        self.python('java-native-crash', native[0].selector)
        require(before == identities(sdk_files(self.java_sdk)), 'Native crash fixture did not restore the SDK')
        self.result['native_crash_scenario'] = native[0].id
        self.collect_coverage({'rust', 'python', 'go'})

    def repeat_process_scenarios(self):
        cases = [row for row in self.rows if row.id in {'process-cancellation-reaps', 'maven-timeout-after-metadata'}]
        expect = [row.selector for row in cases]
        require(len(expect)==2, 'missing process timing regressions')
        for attempt in range(1, 4):
            log = self.step(f'process-timing-{attempt}', ['cargo', 'test', '--locked', '-p',
                            'codeana-application', '--lib', '--', '--exact', *expect])
            require(verify_required(cases, cargo_cases(log))['status']=='passed',
                    f'process timing regressions missing or failed on repeat {attempt}')

    def typescript_components(self):
        fixture = Path(self.env.get('CODEANA_TEST_TS_FIXTURE_SDK',
                                    ROOT/'target/typescript-c-abi/analysis4/fixture-sdk')).resolve()
        sdk_files(fixture)
        commands = {
            'ts-abi': ('typescript_abi_e2e.py', '--fixture-sdk', fixture),
            'ts-provider': ('typescript_provider_e2e.py',),
            'ts-inputs': ('typescript_inputs_e2e.py',),
            'ts-handoff': ('typescript_inputs_e2e.py', '--handoff'),
            'ts-resolution': ('typescript_resolution_e2e.py',),
            'ts-spelling': ('typescript_spelling_e2e.py',),
        }
        for name, (script, *args) in commands.items():
            self.python(name, f'tests/{script}', '--sdk', self.ts_sdk,
                        '--evidence', self.output/name, *args, timeout=650)
            if name in TS_COMPONENT_GROUPS:
                log = 'captured-handoff.log' if name=='ts-handoff' else 'public-capture.log'
                self.record_rust(name, self.output/name/log)
        graph, _ = group_cases(self.rows, {'ts-graph'}, BACKENDS)
        require(len(graph)==1, 'missing real TS archive scenario')
        log = self.step('ts-graph', ['cargo', 'test', '-p', 'codeana-application', '--test', 'typescript_graph',
                                     '--locked', graph[0].selector,
                                     '--', '--ignored', '--exact', '--nocapture'],
                        env=dict(self.env, CODEANA_TYPESCRIPT_GRAPH_EVIDENCE=str(self.output/'ts-graph')))
        self.record_rust('ts-graph', log)

    def java_coverage(self):
        directory = self.output/'coverage'
        directory.mkdir(exist_ok=True)
        execution = directory/'java.exec'
        self.step('java-fixtures-coverage', ['./scripts/test-java.sh', '-Pcodeana-coverage',
                                             f'-Dcodeana.coverage.exec={execution}'], timeout=1800)
        self.report_java_coverage()

    def report_java_coverage(self):
        directory = self.output/'coverage'
        execution = directory/'java.exec'
        require(execution.is_file() and execution.stat().st_size > 0, 'missing JaCoCo execution data')
        repository = Path(self.env.get('CODEANA_TEST_MAVEN_REPOSITORY', Path.home()/'.m2/repository'))
        cli = repository/'org/jacoco/org.jacoco.cli/0.8.14/org.jacoco.cli-0.8.14-nodeps.jar'
        if not cli.is_file():
            self.step('resolve-jacoco', ['mvn', '-q', 'dependency:copy',
                       '-Dartifact=org.jacoco:org.jacoco.cli:0.8.14:jar:nodeps',
                       f'-DoutputDirectory={directory}'])
            cli = directory/cli.name
        java = Path(self.env.get('CODEANA_BUILD_JAVA_HOME',
                                 Path.home()/'.sdkman/candidates/java/25.3.4+1.r25-graal'))/'bin/java'
        for module in JAVA_MODULES:
            project = ROOT/'lang-java-adaptor'/module
            classes = project/'target/classes'
            report_classes = directory/'classes'/module
            # Embedded Java 8 and 17 worker jars contain class names in common.
            # Match only the reactor's production classes to its JVM receipts.
            for compiled in classes.rglob('*.class'):
                target = report_classes/compiled.relative_to(classes)
                target.parent.mkdir(parents=True, exist_ok=True)
                os.link(compiled, target)
            xml = directory/f'{module}.xml'
            self.step('jacoco-'+module, [java, '-jar', cli, 'report', execution,
                                       '--classfiles', report_classes,
                                       '--sourcefiles', project/'src/main/java', '--xml', xml])
            self.files.update(read_jacoco(xml, module))

    def coverage_tools(self, scopes):
        if scopes & {'rust', 'python'}:
            sysroot = subprocess.check_output(['rustc', '--print', 'sysroot'], cwd=ROOT, text=True).strip()
            host = subprocess.check_output(['rustc', '-vV'], cwd=ROOT, text=True).split('host: ')[1].splitlines()[0]
            llvm = Path(sysroot)/'lib/rustlib'/host/'bin'
            require(all((llvm/name).is_file() for name in ('llvm-cov', 'llvm-profdata')),
                    'install llvm-tools-preview for the active Rust toolchain')
        if 'go' in scopes:
            for name, path in (('CODEANA_TEST_TS_SOURCE', 'typescript-go'), ('CODEANA_TEST_GO_HOME', 'go')):
                self.env.setdefault(name, str(ROOT/'target/ts-facts-tools'/path))
                require(Path(self.env[name]).is_dir(), f'missing {name}')
            protoc = Path(self.env.get('CODEANA_TEST_PROTOC',
                                       ROOT/'target/ts-facts-tools/protoc/bin/protoc')).resolve()
            require(protoc.is_file(), f'missing pinned protoc: {protoc}')
            self.env['CODEANA_TEST_PROTOC'] = str(protoc)

    def collect_coverage(self, scopes):
        self.coverage_tools(scopes)
        directory = self.output/'coverage'
        directory.mkdir(exist_ok=True)
        for scope in sorted(scopes & {'rust', 'python'}):
            if any(source_scope(name)[0]==scope for name in self.files):
                continue
            manifest = ROOT/('lang-python-adaptor/Cargo.toml' if scope=='python' else 'Cargo.toml')
            report = directory/f'{scope}.lcov'
            # Separate from product artifacts and reusable across local runs.
            environment = dict(self.env, CARGO_TARGET_DIR=str(ROOT/'target/coverage-build'/scope))
            self.step('clean-'+scope+'-coverage-data',
                      ['cargo', 'llvm-cov', 'clean', '--profraw-only', '--locked', '--manifest-path', manifest],
                      env=environment)
            self.step('coverage-'+scope, ['cargo', 'llvm-cov', '--workspace', '--locked', '--tests',
                                         '--manifest-path', manifest, '--lcov', '--output-path', report],
                      env=environment, timeout=1800)
            self.files.update(read_lcov(report, scope))
        if 'go' in scopes:
            go = directory/'typescript-go'
            environment = dict(self.env, PATH=str(Path(self.env['CODEANA_TEST_PROTOC']).parent)
                               + os.pathsep + self.env['PATH'])
            self.python('coverage-go', 'scripts/build-typescript-native.py', '--prepare-only', '--coverage',
                        '--source', Path(self.env['CODEANA_TEST_TS_SOURCE']).resolve(), '--go-home',
                        Path(self.env['CODEANA_TEST_GO_HOME']).resolve(), '--output', directory/'unused-sdk',
                        '--evidence', go, env=environment, timeout=900)
            required, _ = group_cases(self.rows, {'go'}, BACKENDS)
            names = re.findall(r'^--- PASS: (Test\w+) \(', (go/'go-tests.log').read_text(), re.M)
            result = verify_required(required, [dict(id=name, status='passed') for name in names])
            self.result['go_scenarios'] = result
            require(result['status']=='passed', 'missing pinned Go cancellation scenarios')
            self.files.update(read_go(go/'go-coverage.out'))
        if 'java' in scopes:
            self.java_coverage()
        for scope in scopes:
            require(any(source_scope(name)[0]==scope for name in self.files), f'empty {scope} coverage')
        self.result['coverage'] = coverage_summary(self.files)
        atomic_json(directory/'summary.json', self.result['coverage'])

    def pull_request(self):
        base, paths, changed = changes(ROOT, self.args.base)
        self.result.update(base=base, changed_paths=paths)
        backends = backend_scope(paths)
        if 'java' in backends:
            self.java_tools()
        scopes = {source_scope(path)[0] for path, lines in changed.items() if lines}
        self.fast(backends, coverage_runtime='rust' in scopes)
        self.collect_coverage(scopes)
        result = coverage_summary(self.files, changed)
        self.result['changed_coverage'] = result
        atomic_json(self.output/'coverage/changed.json', result)
        require(not result['unmapped_files'], f'missing coverage: {result["unmapped_files"]}')
        require(not result['below_threshold'], f'changed coverage below 90%: {result["below_threshold"]}')

    def release(self):
        self.java_tools()
        require_inactive_runtime()
        java_sdk = self.args.java_sdk.resolve()
        self.result['release_java_sdk'] = identities(sdk_files(self.java_sdk))
        self.step('build-release', ['cargo', 'build', '--release', '--workspace', '--locked'], timeout=1800)
        self.step('build-python-release', ['./scripts/build-python.sh', '--release'], timeout=1800)
        for package in (self.args.rust_package, self.args.python_package, self.args.ts_package):
            for exe in sorted((package/'bin').glob('codeana-*')):
                current = ROOT/'target/release'/exe.name
                if current.is_file():
                    require(sha256(exe)==sha256(current), f'package uses different release bytes: {exe}')
        for kind, path in (('rust', self.args.rust_package), ('python', self.args.python_package)):
            self.python(f'{kind}-package', 'tests/release_fixture_gate.py', '--kind', kind,
                        '--package', path.resolve(), '--evidence', self.output/f'{kind}-package', timeout=1500)
        self.python('typescript-package', 'tests/typescript_release_e2e.py', '--package',
                    self.args.ts_package.resolve(), '--evidence', self.output/'typescript-package')
        self.python('typescript-package-matrix', 'tests/typescript_package_matrix.py', '--package',
                    self.args.ts_package.resolve(), '--java-sdk', java_sdk,
                    '--evidence', self.output/'typescript-package-matrix', timeout=1500)
        self.python('java-package', 'tests/java_release.py', '--bin-root', ROOT/'target/debug',
                    '--stage-release', '--evidence', self.output/'java-package', timeout=1500)

    def run(self):
        started = time.monotonic()
        try:
            with stable_path_lock():
                require_inactive_runtime()
                if self.args.profile=='full':
                    self.coverage_tools({'rust', 'python', 'go'})
                    self.runtime_full()
                elif self.args.profile=='pr':
                    self.pull_request()
                elif self.args.profile=='release':
                    self.release()
                else:
                    self.fast(set())
            self.result['status'] = 'passed'
        except (GateFailure, OSError, ValueError, subprocess.SubprocessError) as error:
            self.result['failure'] = str(error)
            print(f'gate failed: {error}', file=sys.stderr)
        finally:
            if self.result['status'] != 'passed':
                self.result['status'] = 'failed'
            self.result['seconds'] = time.monotonic()-started
            self.save()
        return self.result['status']=='passed'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='profile', required=True)
    for profile in ('fast', 'pr', 'full', 'release'):
        command = sub.add_parser(profile)
        if profile=='pr':
            command.add_argument('base')
        command.add_argument('evidence', type=Path)
        if profile=='release':
            for name in ('rust_package', 'python_package', 'ts_package', 'java_sdk'):
                command.add_argument(name, type=Path)
    suite = sub.add_parser('suite')
    suite.add_argument('evidence', type=Path)
    suite.add_argument('group', choices=('fast', 'smoke', 'full'))
    suite.add_argument('backends', nargs='+', choices=sorted(BACKENDS))
    args = parser.parse_args()
    try:
        if args.profile=='suite':
            return not run_python_suite(args.evidence, args.group, set(args.backends))
        return not LocalGate(args).run()
    except (GateFailure, OSError, ValueError) as error:
        print(error, file=sys.stderr)
        return 1


if __name__=='__main__':
    raise SystemExit(main())
