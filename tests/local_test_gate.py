#!/usr/bin/env python3
"""Run local functional and coverage gates against fixed development paths."""

import argparse
from collections import Counter
from contextlib import contextmanager, nullcontext
import fcntl
import hashlib
import importlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest

from acceptance_support import atomic_json, identities, read_surefire, sha256, iter_tests
from backend_test_support import select_cases
from coverage_support import (JAVA_MODULES, ROOT, changes, coverage_summary,
                              read_go, read_jacoco, read_lcov, source_scope)
from gate_processes import Command, process_table
from product_plan import freeze, verify_stage
from gate_shards import (PRODUCT_LANES, GateFailure, GateInterrupted, attempt_dir, plan_for, previous_attempts, product_jobs,
                         read_json, recover_attempts, require, run_shards, verify_evidence)
from java_release import JAVA_BINARIES, atomic_binary_copy
from scenario_support import (BACKENDS, PLATFORM, TS_COMPONENT_GROUPS, group_cases,
                              registered_cases, scenarios, verify_required)


FAST_MODULES = (
    'rust_graph_e2e', 'cli_contract_e2e', 'query_batch_e2e', 'live_index_e2e', 'branch_compare_e2e',
    'diagnostics_profile_tests', 'rust_language_e2e', 'rust_comment_e2e', 'rust_dogfood_tests',
    'sdkman_java_tests', 'java_bundle_manifest_tests', 'sdk_manifest_tests', 'java_package_tests',
    'java_reference_tests', 'java_compact_single_tests', 'rust_upstream_text_search',
)
FULL_MODULES = (
    'java_native_lifecycle', 'java_graph_storage', 'comment_search_e2e', 'java17_e2e', 'java25_e2e',
    'comment_lifecycle_e2e', 'comment_ownership_e2e', 'java_native_environment', 'java_maven_alignment',
    'python_language_e2e', 'python_comment_e2e', 'python_inputs_test', 'comment_mixed_e2e',
    'prepared_inputs_e2e', 'multilang_analysis_e2e', 'index_checkpoint_e2e', 'typescript_product_e2e',
    'typescript_resources_e2e', 'typescript_faults_e2e', 'go_product_e2e',
)
CARGO = ['cargo', 'test', '--workspace', '--locked']
TARGET = ROOT/'target'
RUST_COVERAGE = TARGET/'coverage-build/rust'
RUNTIME_NAMES = tuple(f'codeana-{name}' for name in
                      ('cli', 'daemon', 'mock-worker', 'go-worker', 'java-worker', 'rust-worker', 'typescript-worker',
                       'export-java-inputs'))
JAVA_FIXTURE_JOBS = 2
STAGE_JOURNAL = TARGET/'.local-gate-staged.json'
CLI_CONTRACT_PATHS = {
    'crates/application/src/presentation.rs',
    'crates/cli/src/command_contract.rs',
}
BACKEND_PATHS = {
    'go': ('lang-go-adaptor/', 'crates/go-worker/', 'tests/go_', 'fixtures/go/', 'proto/codeana/go/',
           'scripts/build-go-native.py', 'scripts/package-go.py', 'scripts/test-go'),
    'java': ('lang-java-adaptor/', 'crates/java-worker/', 'tests/java_', 'tests/java17_', 'tests/java25_'),
    'rust': ('lang-rust-adaptor/', 'crates/rust-worker/', 'tests/rust_language_', 'tests/rust_comment_'),
    'python': ('lang-python-adaptor/', 'scripts/export-python-inputs.py', 'tests/python_'),
    'typescript': ('lang-typescript-adaptor/', 'crates/typescript-worker/', 'tests/typescript_'),
}
def docs_only(paths):
    return all(path == 'README.md' or (path.startswith('docs/') and path.endswith('.md'))
               for path in paths)


def backend_scope_for_path(path):
    if docs_only([path]):
        return set(), 'documentation'
    if path in CLI_CONTRACT_PATHS:
        return set(), 'CLI contract covered by the fast suite'
    if path.startswith('crates/mock-worker/'):
        return set(), 'mock worker covered by the fast suite'
    if path not in {'tests/java_jvm_product_gate.py', 'tests/java_product_runtime.py'}:
        native = {group for group, prefixes in BACKEND_PATHS.items() if path.startswith(prefixes)}
        if native:
            return native, 'language-specific change'
    return BACKENDS, 'shared or unclassified change'


def needs_checkpoint_tests(paths):
    checkpoint_paths = {
        'crates/storage/src/index_checkpoint.rs', 'crates/application/src/indexing.rs',
        'crates/application/src/task_runner.rs',
        'proto/codeana/v1/worker.proto', 'crates/worker-runtime/src/checkpoint.rs',
        'lang-rust-adaptor/src/extract.rs', 'lang-python-adaptor/src/frozen.rs',
        'lang-typescript-adaptor/overlay/engine/checkpoint.go',
    }
    return any(path in checkpoint_paths or path.startswith(('crates/application/src/indexing/', 'crates/application/src/task_runner/', 'crates/application/src/worker/'))
               for path in paths)


def backend_scope(paths):
    return {backend for path in paths for backend in backend_scope_for_path(path)[0]}


def source_inputs():
    files = subprocess.check_output(['git', 'ls-files', '-co', '--exclude-standard', '-z'], cwd=ROOT)
    return [ROOT/os.fsdecode(name) for name in files.split(b'\0') if name]


def expand_attempt(value, directory):
    return str(value).replace('{attempt}', str(directory))


def output_files(paths):
    files = []
    for path in paths:
        if path.is_dir():
            children = sorted(child for child in path.rglob('*') if child.is_file())
            require(children, f'empty test output: {path}')
            files.extend(children)
        else:
            require(path.is_file(), f'missing test output: {path}')
            files.append(path)
    return files


def run_rust_units(directory):
    # Old object files can map coverage onto earlier versions of the source.
    subprocess.run(['cargo', 'llvm-cov', 'clean', '--workspace', '--locked'], check=True)
    subprocess.run(['cargo', 'llvm-cov', '--workspace', '--locked', '--tests', '--no-report'],
                   check=True)
    archive_profiles(RUST_COVERAGE/'llvm-cov-target', directory)


def archive_profiles(target, directory):
    raw = directory/'profiles'
    raw.mkdir()
    for path in sorted(target.glob('*.profraw')):
        path.rename(raw/path.name)


def configure_profile_counters(environment):
    """Pair the linker settings with the LLVM profile filename modifier."""
    if PLATFORM != 'darwin-arm64':
        return ''
    # Fault and cancellation cases kill instrumented children. Darwin continuously
    # maps their counters to disk when all three profile sections are page aligned.
    flags = [f'-Clink-arg=-Wl,-sectalign,__DATA,__llvm_prf_{section},0x4000'
             for section in ('cnts', 'bits', 'data')]
    key = 'CARGO_ENCODED_RUSTFLAGS' if 'CARGO_ENCODED_RUSTFLAGS' in environment else 'RUSTFLAGS'
    separator = '\x1f' if key == 'CARGO_ENCODED_RUSTFLAGS' else ' '
    environment[key] = separator.join(filter(None, [environment.get(key), *flags]))
    return '%c'


def run_python_coverage(directory):
    manifest = ROOT/'lang-python-adaptor/Cargo.toml'
    subprocess.run(['cargo', 'llvm-cov', 'clean', '--workspace', '--locked',
                    '--manifest-path', manifest], check=True)
    command = ['cargo', 'llvm-cov', '--workspace', '--locked', '--tests', '--no-report',
               '--manifest-path', manifest, '--']
    probe = 'ambient_environment_and_live_files_are_not_inputs'
    # Run the ambient-input case in a fresh Cargo test process with its own env.
    subprocess.run([*command, '--skip', probe], check=True)
    with tempfile.TemporaryDirectory(prefix='frozen-python-probe-') as home:
        environment = dict(os.environ, CODEANA_FROZEN_PROBE_DIRECTORY=home,
                           PYTHONPATH=home, VIRTUAL_ENV=home)
        subprocess.run([*command, '--exact', probe], check=True, env=environment)
    subprocess.run(['cargo', 'llvm-cov', 'report', '--manifest-path', manifest,
                    '-p', 'codeana-python-adaptor', '-p', 'codeana-python-worker',
                    '--lcov', '--output-path', directory/'python.lcov'], check=True)
    archive_profiles(Path(os.environ['CARGO_TARGET_DIR'])/'llvm-cov-target', directory)


def run_java_fixtures(directory, jobs):
    execution = directory/('java-${surefire.forkNumber}.exec' if jobs == 2 else 'java.exec')
    profiles = 'codeana-coverage,codeana-parallel-fixtures' if jobs == 2 else 'codeana-coverage'
    command = ['./scripts/test-java.sh', f'-P{profiles}', f'-Dcodeana.coverage.exec={execution}']
    if jobs == 2:
        command.append(f'-Dcodeana.fixture.home={directory}/homes')
        for fork in (1, 2):
            (directory/'homes'/f'fork-{fork}').mkdir(parents=True)
    subprocess.run(command, check=True, env=dict(os.environ, ANATOMIST_HOME=str(directory/'java-home')))
    evidence = directory/'fixtures'
    for module in JAVA_MODULES:
        target = ROOT/'lang-java-adaptor'/module/'target'
        if (target/'surefire-reports').is_dir():
            reports = evidence/'surefire'/module
            reports.mkdir(parents=True)
            for report in (target/'surefire-reports').glob('TEST-*.xml'):
                shutil.copy2(report, reports/report.name)
        classes = target/'classes'
        for compiled in classes.rglob('*.class'):
            # Embedded Java bridge jars are outside the JVM coverage source roots.
            copied = evidence/'classes'/module/compiled.relative_to(classes)
            copied.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(compiled, copied)
    samples = evidence/'profiles'
    samples.mkdir()
    for profile in directory.glob('java*.exec'):
        if profile.stat().st_size:
            profile.rename(samples/profile.name)


def export_rust_coverage(manifest, report):
    sources = read_json(manifest)
    folder = RUST_COVERAGE/'llvm-cov-target'
    require(sources, 'missing Rust coverage samples')
    prescribed = {folder/f'code-ana-gate-{n:05d}.profraw': Path(path)
                  for n, path in enumerate(sources)}
    existing = set(folder.glob('*.profraw'))
    for path in sorted(existing):
        source = prescribed.get(path)
        # A previous interrupted export may have left these exact links behind.
        require(source is not None and path.samefile(source),
                f'unexpected Rust coverage data in report target: {path}')
        path.unlink()
    try:
        for destination, source in prescribed.items():
            os.link(source, destination)
        subprocess.run(['cargo', 'llvm-cov', 'report', '--lcov', '--output-path', report], check=True)
    finally:
        for path in prescribed:
            path.unlink(missing_ok=True)


@contextmanager
def stable_path_lock():
    TARGET.mkdir(exist_ok=True)
    with (TARGET/'.local-test-gate.lock').open('a') as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise GateFailure('another local gate holds the development binary paths') from error
        yield


def require_inactive_runtime():
    prefixes = tuple(str(TARGET/profile) + '/codeana-' for profile in ('debug', 'release'))
    listing = subprocess.check_output(['ps', '-axo', 'pid=,comm='], text=True)
    active = [pid for pid, command in (line.strip().split(None, 1) for line in listing.splitlines())
              if command.startswith(prefixes)]
    require(not active, 'stop runtimes using the development binaries before the gate: ' + ','.join(active))


def sdk_files(directory):
    manifest = directory/'manifest.json'
    require(manifest.is_file(), f'missing SDK manifest {manifest}')
    files = [manifest]
    data = read_json(manifest)
    parent = directory.parent if data['backend']['kind'] == 'java' else directory
    for key in data['files']:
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


def selected_suite(group, backends):
    rows, excluded = group_cases(scenarios(), {group}, backends)
    require(rows or group == 'checkpoints', f'empty scenario selection for {group}')
    expected = registered_cases(rows)
    modules = {'fast': FAST_MODULES, 'full': FULL_MODULES, 'smoke': (), 'checkpoints': ('index_checkpoint_e2e',)}[group]
    discovered = []
    for name in modules:
        loader = unittest.TestLoader()
        module = importlib.import_module(name)
        discovered.extend(iter_tests(loader.loadTestsFromModule(module)))
        require(not loader.errors, f'{name}: {loader.errors}')
    tests, outside = select_cases(discovered, backends)
    excluded.update(outside)
    ids = {test.id() for test in tests}
    if group != 'fast':
        tests.extend(case for case in expected if case.id() not in ids)
    expected_ids = [case.id() for case in tests]
    require(expected_ids, f'empty {group} test suite')
    require(not any(count > 1 for count in Counter(expected_ids).values()), f'duplicate {group} case')
    return tests, rows, excluded


def run_python_suite(output, group, backends, *, jobs, durations, env, plan=None):
    if group == 'smoke':
        jobs = 1
    tests, rows, excluded = selected_suite(group, backends)
    if plan:
        require([t.id() for t in tests] == plan['expected'], f'{group} changed after preflight')
        tests = [case for case in tests if case.id() in plan['execute']]
    groups = plan_for(tests, {row.selector for row in rows if row.exclusive}, lanes=PRODUCT_LANES)
    if groups:
        receipt = run_shards(output, groups, jobs=jobs, durations=durations, env=env, cwd=ROOT,
                             balanced=jobs > 1)
    else:
        output.mkdir(parents=True, exist_ok=True)
        receipt = dict(status='passed', executed_count=0, cases=[], shards={}, seconds=0)
    if plan:
        receipt.update(verify_stage(output.parent, output.name, plan, receipt['cases'],
                                    instrumented=bool(env.get('LLVM_PROFILE_FILE'))))
    logical = receipt['cases'] + receipt.get('references', [])
    if rows:
        receipt['required'] = verify_required(rows, logical)
    else:
        receipt['required'] = dict(status='passed', expected=[test.id() for test in tests])
    receipt['excluded'] = excluded
    receipt['backends'] = sorted(backends)
    if receipt['required']['status'] != 'passed':
        receipt['status'] = 'failed'
    atomic_json(output/'receipt.json', receipt)
    print(f"{group}: {receipt['status']}, {receipt['executed_count']} cases, see {output/'receipt.json'}")
    require(receipt['status'] == 'passed', f'{group}: incomplete suite evidence')
    return receipt


class LocalGate:
    def __init__(self, args, *, resume=False):
        self.args = args
        self.output = args.evidence.resolve()
        require(self.output.is_relative_to(ROOT/'target'), 'evidence must be a new directory under target/')
        self.output.mkdir(parents=True, exist_ok=resume)
        self.resume = resume
        self.jobs = args.jobs if hasattr(args, 'jobs') else product_jobs()
        self.steps = {}
        self.result = {'profile': args.profile, 'platform': PLATFORM, 'status': 'running',
                       'steps': self.steps}
        self.rows = scenarios()
        self.env = dict(os.environ, PYTHONDONTWRITEBYTECODE='1', CARGO_TERM_COLOR='never')
        for key in ('CODEANA_TEST_BIN', 'CODEANA_TEST_FIXTURES', 'RUST_TEST_THREADS',
                    'CODEANA_TEST_FAULT', 'CODEANA_TEST_REAL_JAVA', 'LLVM_PROFILE_FILE', 'CARGO_TARGET_DIR'):
            self.env.pop(key, None)
        self.go_sdk = Path(self.env.get('CODEANA_GO_SDK', ROOT/'target/lib/go/current')).resolve()
        self.env['CODEANA_GO_SDK'] = str(self.go_sdk)
        self.ts_sdk = Path(self.env.get('CODEANA_TYPESCRIPT_SDK', ROOT/'target/lib/typescript/current')).resolve()
        self.env['CODEANA_TYPESCRIPT_SDK'] = str(self.ts_sdk)
        self.env['CODEANA_JAVA_BACKEND'] = 'native'
        self.java_sdk = ROOT/'target/lib/java/native'
        self.files = {}
        self.raw_profiles = []
        self.product_profile = None
        self.pr = None
        self.doc_pr = False
        self.timings_path = TARGET/'.local-gate-case-times.json'
        self.durations = {}

    def plan(self, scopes, backends, *, verify=False):
        files = source_inputs()
        tool_names = ['python3', 'git', 'just']
        if not self.doc_pr:
            tool_names += ['cargo', 'rustc']
        if scopes & {'rust', 'python'}:
            tool_names.append('cargo-llvm-cov')
            llvm = self.coverage_tools(scopes & {'rust', 'python'})
            files.extend(llvm/name for name in ('llvm-cov', 'llvm-profdata'))
        if 'java' in backends or 'java' in scopes:
            tool_names += ['mvn']
            files.extend(sdk_files(self.java_sdk))
            files.append(Path(self.env['CODEANA_TEST_MAVEN_WORKER']))
            for major in (8, 17, 25):
                home = Path(self.env[f'CODEANA_JAVA{major}_HOME'])
                files.extend(home/name for name in ('release', 'bin/java', 'bin/javac'))
                libraries = ('jre/lib/rt.jar', 'lib/tools.jar') if major == 8 else ('lib/modules',)
                files.extend(home/name for name in libraries)
            build_java = Path(self.env.get('CODEANA_BUILD_JAVA_HOME', self.env['CODEANA_JAVA25_HOME']))
            files.extend(build_java/name for name in ('release', 'bin/java', 'bin/javac', 'lib/modules'))
            if (self.args.profile in ('full', 'verify', 'release')
                    or (self.args.profile == 'suite' and self.args.group == 'full')):
                lifecycle = Path(self.env.get('CODEANA_TEST_JAVA_BUNDLE',
                                              ROOT/'lang-java-adaptor/target/native'))
                files.extend(sdk_files(lifecycle))
        if 'go' in backends:
            files.extend(sdk_files(self.go_sdk))
        if 'typescript' in backends:
            files.extend(sdk_files(self.ts_sdk))
        if self.args.profile in ('full', 'verify'):
            fixture = Path(self.env.get('CODEANA_TEST_TS_FIXTURE_SDK',
                                        TARGET/'typescript-c-abi/analysis4/fixture-sdk')).resolve()
            files.extend(sdk_files(fixture))
        if 'golang' in scopes:
            home = Path(self.env.setdefault('CODEANA_TEST_GO_HOME', str(ROOT/'target/ts-facts-tools/go')))
            files.extend(home/name for name in read_json(ROOT/'lang-go-adaptor/toolchain.lock.json')['tools_sha256'])
        if 'go' in scopes:
            self.coverage_tools({'go'})
            lock = read_json(ROOT/'lang-typescript-adaptor/upstream.lock.json')
            files.extend(Path(self.env['CODEANA_TEST_GO_HOME'])/name for name in lock['go']['tools_sha256'])
            files.append(Path(self.env['CODEANA_TEST_PROTOC']))
            source = Path(self.env['CODEANA_TEST_TS_SOURCE'])
            files.extend(source/os.fsdecode(name) for name in subprocess.check_output(
                ['git', '-C', str(source), 'ls-files', '-co', '--exclude-standard', '-z'],
            ).split(b'\0') if name)
        for name in tool_names:
            resolved = shutil.which(name)
            require(resolved, f'missing test tool: {name}')
            files.append(Path(resolved).resolve())
        if not self.doc_pr:
            sysroot = Path(subprocess.check_output(['rustc', '--print', 'sysroot'], text=True).strip())
            files.extend(sysroot/'bin'/name for name in ('rustc', 'cargo'))
            files.append(Path(sys.executable).resolve())
        arguments = {'profile': self.args.profile, 'jobs': self.jobs}
        if self.pr is not None:
            arguments['base'] = self.pr[0]
        if self.args.profile == 'suite':
            arguments.update(group=self.args.group, backends=sorted(backends))
        if self.args.profile == 'release':
            for name in ('rust_package', 'python_package', 'ts_package', 'java_sdk'):
                path = getattr(self.args, name).resolve()
                arguments[name] = str(path)
                files.extend(path for path in path.rglob('*') if path.is_file())
        settings = {k: v for k, v in self.env.items()
                    if (k.startswith(('CODEANA_', 'ANATOMIST_', 'CARGO_', 'RUST', 'JAVA_', 'MAVEN_',
                                      'GO', 'PYTHON', 'SDKMAN', 'GIT_', 'LC_', 'DYLD_', 'LD_'))
                        or k in ('PATH', 'LANG', 'CC', 'CXX', 'CFLAGS', 'LDFLAGS', 'SDKROOT'))
                    and k != 'CODEANA_TEST_JOBS'}
        # Keep environment values, including any credential-bearing settings, out of evidence.
        digest = hashlib.sha256(json.dumps(settings, sort_keys=True).encode()).hexdigest()
        manifest = dict(version=1, args=arguments, platform=PLATFORM,
                        inputs=identities(sorted(set(files))), settings_sha256=digest)
        path = self.output/'plan.json'
        if self.resume or verify:
            require(read_json(path) == manifest, 'gate inputs changed, start a new evidence directory')
        else:
            atomic_json(path, manifest)
        if not verify:
            self.durations = read_json(self.timings_path) if self.timings_path.exists() else {}

    def step(self, name, command, *, env=None, timeout=900, outputs=()):
        require(name not in self.steps, f'duplicate gate step {name}')
        attempts = self.output/'attempts'/name
        for previous, result in previous_attempts(attempts):
            require(result.get('primary_status', result['status']) != 'failed',
                    f'failed gate step: {previous}')
            if result['status'] == 'passed':
                invoked = [expand_attempt(value, previous.parent) for value in command]
                require(result['command'] == invoked, f'gate command changed: {previous}')
                verify_evidence(result['evidence'])
                result = dict(result, reused=True)
                self.steps[name] = result
                self.save()
                print(f'{name}: reused ({result["seconds"]:.1f}s)', flush=True)
                return Path(result['log'])
        folder = attempt_dir(attempts)
        environment = {key: expand_attempt(value, folder) for key, value in
                       (self.env if env is None else env).items()}
        running = Command([expand_attempt(value, folder) for value in command],
                          folder, timeout, cwd=ROOT, env=environment)
        try:
            while not running.finished():
                running.ownership.observe(process_table())
                time.sleep(.25)
        except KeyboardInterrupt:
            result = running.finish(interrupt=True)
            atomic_json(folder/'result.json', result)
            self.steps[name] = result
            raise
        result = running.finish()
        if result['status'] == 'passed':
            try:
                sealed = output_files(Path(expand_attempt(path, folder)) for path in outputs)
                sealed.extend(sorted(folder.glob('*.profraw')))
                result['evidence'] = identities([Path(result['log']), *sealed])
            except GateFailure as error:
                result.update(status='failed', primary_status='failed', error=str(error))
        atomic_json(folder/'result.json', result)
        self.steps[name] = result
        self.save()
        print(f"{name}: {result['status']} ({result['seconds']:.1f}s)", flush=True)
        if result['primary_status'] == 'interrupted':
            raise GateInterrupted(f'{name}: {result["error"]}, see {result["log"]}')
        require(result['status'] == 'passed', f'{name}: see {result["log"]}')
        return Path(result['log'])

    def save(self):
        atomic_json(self.output/'receipt.json', self.result)

    def python(self, name, script, *args, **options):
        return self.step(name, [sys.executable, script, *args], **options)

    def python_evidence(self, name, script, *args, artifacts=('receipt.json',), **options):
        log = self.python(name, script, *args, '--evidence', '{attempt}/evidence',
                          outputs=tuple(f'{{attempt}}/evidence/{item}' for item in artifacts),
                          **options)
        return log.parent/'evidence'

    def suites(self, group, backends, *, name=None, plan=None):
        name = name or group
        path = self.output/name
        environment = dict(self.env)
        if self.product_profile:
            environment['LLVM_PROFILE_FILE'] = self.product_profile
        try:
            receipt = run_python_suite(path, group, backends, jobs=self.jobs,
                                       durations=self.durations, env=environment, plan=plan)
        finally:
            report = path/'receipt.json'
            if report.is_file():
                self.result.setdefault('products', {})[name] = str(report)
                self.save()
        for result in receipt['shards'].values():
            self.raw_profiles.extend(result.get('profiles', {}))
        self.durations.update({case['id']: case['elapsed_ms'] for case in receipt['cases']
                               if 'elapsed_ms' in case})
        atomic_json(self.timings_path, self.durations)
        return receipt

    def record_rust(self, group, log):
        required, excluded = group_cases(self.rows, {group}, BACKENDS)
        result = verify_required(required, cargo_cases(log))
        result['excluded'] = excluded
        self.result[group + '_scenarios'] = result
        require(result['status'] == 'passed', f'missing or unsuccessful {group} scenario')

    def java_tools(self):
        for major in (8, 17, 25):
            key = f'CODEANA_JAVA{major}_HOME'
            default = {8: '8.0.492-zulu', 17: '17.0.21.0+9-tem', 25: '25.3.4+1.r25-graal'}[major]
            candidate = Path.home()/'.sdkman/candidates/java'/default
            if key not in self.env and (candidate/'bin/javac').is_file():
                self.env[key] = str(candidate)
            home = subprocess.check_output([sys.executable, 'scripts/resolve-sdkman-java.py', str(major)],
                                           cwd=ROOT, env=self.env, text=True).strip()
            self.env[key] = home
            self.env[f'ANATOMIST_TEST_JDK_{major}'] = home

    def runtime_inputs(self, backends):
        names = RUNTIME_NAMES + (('codeana-python-worker',) if 'python' in backends else ())
        files = [TARGET/'debug'/name for name in names]
        require(all(path.is_file() for path in files), 'missing development binaries')
        if 'java' in backends:
            files.extend(sdk_files(self.java_sdk))
            files.append(Path(self.env['CODEANA_TEST_MAVEN_WORKER']))
        if 'go' in backends:
            files.extend(sdk_files(self.go_sdk))
        if 'typescript' in backends:
            files.extend(sdk_files(self.ts_sdk))
        return files

    @contextmanager
    def product_runtime(self, backends):
        paths = self.runtime_inputs(backends)
        manifest = self.output/'runtime-inputs.json'
        before = identities(paths)
        if manifest.exists():
            require(read_json(manifest) == before, 'product binary or SDK changed since first attempt')
        else:
            atomic_json(manifest, before)
        self.result['runtime_inputs'] = str(manifest)
        primary = None
        try:
            yield
        except BaseException as error:
            primary = error
            raise
        finally:
            after = identities(paths)
            self.result['artifact_drift'] = sorted(key for key in before if before[key] != after[key])
            if primary is None:
                require(not self.result['artifact_drift'], 'runtime or SDK changed during product tests')

    def restore_staged_paths(self):
        if not STAGE_JOURNAL.exists():
            return
        state = read_json(STAGE_JOURNAL)
        require(state['evidence'] == str(self.output),
                f'finish restoring the stable paths with test-resume {state["evidence"]}')
        require_inactive_runtime()
        if state.get('typescript_package'):
            from typescript_release_e2e import restore_development
            attempts = self.output/'attempts/typescript-package'
            for saved in sorted(attempts.glob('*/evidence/development-paths')):
                restore_development(saved)
        for record in state['backups']:
            original, backup = Path(record['path']), Path(record['backup'])
            allowed = {TARGET/'debug'/name for name in RUNTIME_NAMES} | {
                self.java_sdk/name for name in ('manifest.json', 'libcodeana_java.dylib')}
            require(original in allowed and backup.is_relative_to(self.output/'stage-backups'),
                    f'invalid staging path: {original} / {backup}')
            require(sha256(backup) == record['sha256'], f'damaged backup: {backup}')
            if not original.is_file() or sha256(original) != record['sha256']:
                atomic_binary_copy(backup, original)
            require(sha256(original) == record['sha256'], f'failed to restore {original}')
        STAGE_JOURNAL.unlink()

    @contextmanager
    def staged_paths(self, paths, *, typescript_package=False):
        require_inactive_runtime()
        folder = attempt_dir(self.output/'stage-backups')
        backups = []
        for path in paths:
            backup = folder/path.name
            shutil.copy2(path, backup)
            backups.append(dict(path=str(path), backup=str(backup), sha256=sha256(backup)))
        atomic_json(STAGE_JOURNAL, dict(evidence=str(self.output), backups=backups,
                                       typescript_package=typescript_package))
        primary = None
        try:
            yield
        except BaseException as error:
            primary = error
            raise
        finally:
            try:
                self.restore_staged_paths()
                shutil.rmtree(folder)
            except (OSError, ValueError) as error:
                self.result['restore_failure'] = str(error)
                if primary is None:
                    raise

    @contextmanager
    def instrumented_products(self, directory, profile):
        """Run instrumented bytes at the normal paths and restore the built binaries."""
        paths = [TARGET/'debug'/name for name in RUNTIME_NAMES]
        staged = {path: directory/'debug'/path.name for path in paths}
        with self.staged_paths(paths):
            for path, compiled in staged.items():
                atomic_binary_copy(compiled, path)
            self.product_profile = profile
            try:
                yield
            finally:
                self.product_profile = None

    def product_stages(self, backends):
        before, after = {'fast': ('fast', {'rust'})}, {}
        pr_backends = backend_scope(self.pr[1]) if self.pr else set()
        if pr_backends:
            before['smoke'] = ('smoke', pr_backends)
            if needs_checkpoint_tests(self.pr[1]):
                before['pr-index-checkpoints'] = ('checkpoints', pr_backends)
        if self.args.profile in ('full', 'verify'):
            if pr_backends != backends:
                after['smoke-full-rest' if pr_backends else 'smoke'] = ('smoke', backends)
            after['full'] = ('full', backends)
        return before, after

    def run_products(self, backends, coverage):
        with self.product_runtime(backends):
            before, after = self.product_stages(backends)
            # The gate plan seals sources, fixture contents, tools and environment.
            # Runtime inputs include the instrumented executables and installed SDKs.
            context = hashlib.sha256(json.dumps([
                sha256(self.output/'plan.json'), sha256(self.output/'runtime-inputs.json'),
                self.product_profile]).encode()).hexdigest()
            stages = {}
            for name, (group, scope) in (before | after).items():
                tests, rows, _ = selected_suite(group, scope)
                stages[name] = (tests, {r.selector for r in rows if r.exclusive}, context)
            plan = freeze(self.output, stages)
            totals = self.result['product_counts'] = dict(logical=0, physical=0, reused=0)

            def execute(name, group, scope):
                receipt = self.suites(group, scope, name=name, plan=plan[name])
                totals['logical'] += receipt['logical_count']
                totals['physical'] += receipt['physical_count']
                totals['reused'] += len(receipt['references'])
                if group == 'smoke':
                    self.result['smoke_scenarios'] = receipt['required']
                self.save()

            for name, (group, scope) in before.items():
                execute(name, group, scope)
            if self.pr is not None:
                if {'crates/cli/src/bin/codeana-export-java-inputs.rs',
                    'crates/application/src/maven_inputs.rs'} & set(self.pr[1]):
                    environment = dict(self.env)
                    if self.product_profile:
                        environment['LLVM_PROFILE_FILE'] = '{attempt}/profiles/maven-%p-%m.profraw'
                    artifacts = ('{attempt}/profiles',) if self.product_profile else ()
                    log = self.python('pr-java-maven-export', 'tests/java_maven_export.py',
                                      env=environment, outputs=artifacts)
                    if self.product_profile:
                        self.raw_profiles.extend(str(path) for path in (log.parent/'profiles').glob('*.profraw'))
                self.check_pr_coverage(coverage)
            for name, (group, scope) in after.items():
                if group == 'full':
                    self.collect_coverage({'python', 'go', 'golang'})
                execute(name, group, scope)

    def rust_coverage_environment(self):
        environment = dict(self.env, CARGO_TARGET_DIR=str(RUST_COVERAGE))
        log = self.python('rust-coverage-tests', __file__, 'rust-units', '{attempt}',
                          env=environment, timeout=1800, outputs=('{attempt}/profiles',))
        self.raw_profiles.extend(str(path) for path in sorted((log.parent/'profiles').glob('*.profraw')))
        build_dir = RUST_COVERAGE/'llvm-cov-target'
        build_environment = dict(environment, CARGO_TARGET_DIR=str(build_dir))
        variables = self.step('rust-coverage-settings', ['cargo', 'llvm-cov', 'show-env', '--sh'],
                              env=build_environment)
        for line in variables.read_text().split('\n'):
            if line.startswith('export '):
                name, value = shlex.split(line[7:])[0].split('=', 1)
                build_environment[name] = value
        profile = build_environment['LLVM_PROFILE_FILE']
        profile_modifier = configure_profile_counters(build_environment)
        # Build scripts may execute instrumented code before the product suite starts.
        build_environment['LLVM_PROFILE_FILE'] = '{attempt}/build-%p-%m.profraw'
        self.step('rust-coverage-binaries', ['cargo', 'build', '--workspace', '--locked'],
                  env=build_environment, timeout=1800,
                  outputs=tuple(build_dir/'debug'/name for name in RUNTIME_NAMES))
        self.raw_profiles.extend(path for path in self.steps['rust-coverage-binaries']['evidence']
                                 if path.endswith('.profraw'))
        if profile_modifier:
            profile = profile.removesuffix('.profraw') + profile_modifier + '.profraw'
        return log, environment, build_dir, profile

    def preflight(self):
        self.step('check-docs', ['just', 'check-docs'])
        self.step('check-architecture', ['just', 'check-architecture'])
        self.python('gate-self-tests', 'tests/local_test_gate_tests.py')
        if self.args.profile in ('full', 'verify'):
            self.python('java-source-ledger', 'scripts/check-java-migration.py')
        self.python('check-ddl', 'scripts/generate-compact-schema.py', '--check')
        self.step('format', ['cargo', 'fmt', '--all', '--', '--check'])

    def fast(self, backends, coverage_runtime=False):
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
        self.step('build-debug', ['cargo', 'build', '--workspace', '--locked'],
                  outputs=tuple(TARGET/'debug'/name for name in RUNTIME_NAMES))
        if 'python' in backends:
            self.step('build-python-debug', ['./scripts/build-python.sh'],
                      outputs=(TARGET/'debug/codeana-python-worker',))
        if not coverage_runtime:
            self.run_products(backends, None)
            return
        with self.instrumented_products(build_dir, raw_profile):
            self.run_products(backends, environment)
        if self.args.profile in ('full', 'verify'):
            self.report_rust_coverage(environment)

    def report_rust_coverage(self, environment, *, pr=False):
        name = 'pr-rust' if pr else 'rust'
        directory = self.output/'coverage'
        directory.mkdir(exist_ok=True)
        report = directory/f'{name}.lcov'
        manifest = directory/f'{name}-profiles.json'
        profiles = sorted(set(self.raw_profiles))
        if manifest.exists():
            require(read_json(manifest) == profiles, f'coverage samples changed: {manifest}')
        else:
            atomic_json(manifest, profiles)
        self.python('coverage-'+name, __file__, 'export-rust-coverage', manifest, report,
                    env=environment, outputs=(report, manifest), timeout=1800)
        self.files.update(read_lcov(report, 'rust'))

    def full(self):
        self.java_coverage()
        manifest = ROOT/'lang-python-adaptor/Cargo.toml'
        self.step('python-format', ['cargo', 'fmt', '--manifest-path', manifest, '--all', '--', '--check'])
        self.step('python-clippy', ['cargo', 'clippy', '--manifest-path', manifest, '--workspace',
                                    '--all-targets', '--locked', '--', '-D', 'warnings'])
        self.fast(BACKENDS, coverage_runtime=True)
        self.full_component_checks()

    def full_component_checks(self):
        backends = BACKENDS
        self.repeat_process_scenarios()
        self.python('java-maven-export', 'tests/java_maven_export.py')
        g1, _ = group_cases(self.rows, {'g1'}, backends)
        require(len(g1) == 1, 'G1 requires macOS ARM64 and the Native SDK')
        library = next(path for path in sdk_files(self.java_sdk) if path.suffix=='.dylib')
        with self.staged_paths((TARGET/'debug/codeana-java-worker',)):
            log = self.step('g1-isolate', ['cargo', 'test', '-p', 'codeana-java-worker', '--locked',
                                         g1[0].selector, '--', '--ignored', '--exact'],
                            env=dict(self.env, CODEANA_TEST_G1_LIBRARY=str(library)))
        self.record_rust('g1', log)
        self.typescript_components()
        native, _ = group_cases(self.rows, {'native-crash'}, backends)
        require(len(native)==1 and native[0].exclusive, 'Native crash test requires the exclusive SDK lane')
        require_inactive_runtime()
        with self.staged_paths(self.java_sdk/name for name in ('manifest.json', 'libcodeana_java.dylib')):
            before = identities(sdk_files(self.java_sdk))
            self.python('java-native-crash', native[0].selector)
            require(before == identities(sdk_files(self.java_sdk)), 'Native crash fixture did not restore the SDK')
        self.result['native_crash_scenario'] = native[0].id
        self.collect_coverage({'rust', 'python', 'go', 'golang', 'java'})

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
            log_name = 'captured-handoff.log' if name == 'ts-handoff' else 'public-capture.log'
            artifacts = ('receipt.json', log_name) if name in TS_COMPONENT_GROUPS else ('receipt.json',)
            if name == 'ts-handoff':
                with self.staged_paths((TARGET/'debug/codeana-typescript-worker',)):
                    directory = self.python_evidence(name, f'tests/{script}', '--sdk', self.ts_sdk, *args,
                                                     artifacts=artifacts, timeout=650)
            else:
                directory = self.python_evidence(name, f'tests/{script}', '--sdk', self.ts_sdk, *args,
                                                 artifacts=artifacts, timeout=650)
            if name in TS_COMPONENT_GROUPS:
                self.record_rust(name, directory/log_name)
        graph, _ = group_cases(self.rows, {'ts-graph'}, BACKENDS)
        require(len(graph)==1, 'missing real TS archive scenario')
        log = self.step('ts-graph', ['cargo', 'test', '-p', 'codeana-application', '--test', 'typescript_graph',
                                     '--locked', graph[0].selector,
                                     '--', '--ignored', '--exact', '--nocapture'],
                        env=dict(self.env, CODEANA_TYPESCRIPT_GRAPH_EVIDENCE='{attempt}/evidence'),
                        outputs=('{attempt}/evidence/worker/receipt.json',))
        self.record_rust('ts-graph', log)

    def java_coverage(self):
        if any(source_scope(name)[0] == 'java' for name in self.files):
            return
        directory = self.output/'coverage'
        directory.mkdir(exist_ok=True)
        log = self.python('java-fixtures-coverage', __file__, 'java-fixtures', '{attempt}', JAVA_FIXTURE_JOBS,
                          timeout=1800, outputs=('{attempt}/fixtures',))
        fixtures = log.parent/'fixtures'
        cases = read_surefire(sorted((fixtures/'surefire').glob('*/TEST-*.xml')))
        names = Counter(case['id'] for case in cases)
        require(cases and len(names) == len(cases) and all(case['status'] == 'passed' for case in cases),
                f'missing, duplicate or failed Java fixtures: {fixtures}')
        timing = directory/'java-cases.json'
        atomic_json(timing, dict(count=len(cases), cases=cases, slowest=sorted(
            cases, key=lambda case: case['elapsed_ms'], reverse=True)[:15]))
        self.result['java_fixtures'] = str(timing)
        self.report_java_coverage(fixtures, directory)

    def report_java_coverage(self, fixtures, directory):
        samples = sorted((fixtures/'profiles').glob('*.exec'))
        require(samples, 'missing JaCoCo execution data')
        repository = Path(self.env.get('CODEANA_TEST_MAVEN_REPOSITORY', Path.home()/'.m2/repository'))
        cli = repository/'org/jacoco/org.jacoco.cli/0.8.14/org.jacoco.cli-0.8.14-nodeps.jar'
        if not cli.is_file():
            log = self.step('resolve-jacoco', ['mvn', '-q', 'dependency:copy',
                            '-Dartifact=org.jacoco:org.jacoco.cli:0.8.14:jar:nodeps',
                            '-DoutputDirectory={attempt}'], outputs=(f'{{attempt}}/{cli.name}',))
            cli = log.parent/cli.name
        java = Path(self.env.get('CODEANA_BUILD_JAVA_HOME',
                                 Path.home()/'.sdkman/candidates/java/25.3.4+1.r25-graal'))/'bin/java'
        execution = samples[0]
        if len(samples) > 1:
            execution = directory/'java.exec'
            self.step('merge-jacoco', [java, '-jar', cli, 'merge', *samples, '--destfile', execution],
                      outputs=(execution,))
        for module in JAVA_MODULES:
            project = ROOT/'lang-java-adaptor'/module
            xml = directory/f'{module}.xml'
            self.step('jacoco-'+module, [java, '-jar', cli, 'report', execution,
                                       '--classfiles', fixtures/'classes'/module,
                                       '--sourcefiles', project/'src/main/java', '--xml', xml], outputs=(xml,))
            self.files.update(read_jacoco(xml, module))

    def coverage_tools(self, scopes):
        llvm = None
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
        return llvm

    def collect_coverage(self, scopes):
        self.coverage_tools(scopes)
        directory = self.output/'coverage'
        directory.mkdir(exist_ok=True)
        for scope in sorted(scopes & {'rust', 'python'}):
            if any(source_scope(name)[0]==scope for name in self.files):
                continue
            environment = dict(self.env, CARGO_TARGET_DIR=str(ROOT/'target/coverage-build'/scope))
            if scope == 'python':
                log = self.python('coverage-python', __file__, 'python-coverage', '{attempt}',
                                  env=environment, timeout=1800,
                                  outputs=('{attempt}/python.lcov', '{attempt}/profiles'))
                python_files = read_lcov(log.parent/'python.lcov', scope)
                modules = {source_scope(path)[1] for path in python_files}
                require({'python-adaptor', 'python-worker'} <= modules,
                        'Python coverage must include the adaptor and the worker')
                self.files.update(python_files)
                continue
            manifest = ROOT/'Cargo.toml'
            report = directory/f'{scope}.lcov'
            # Separate from product artifacts and reusable across local runs.
            self.step('clean-'+scope+'-coverage-data',
                      ['cargo', 'llvm-cov', 'clean', '--workspace', '--locked', '--manifest-path', manifest],
                      env=environment)
            self.step('coverage-'+scope, ['cargo', 'llvm-cov', '--workspace', '--locked', '--tests',
                                         '--manifest-path', manifest, '--lcov', '--output-path', report],
                      env=environment, timeout=1800, outputs=(report,))
            self.files.update(read_lcov(report, scope))
        if 'golang' in scopes and not any(source_scope(name)[0] == 'golang' for name in self.files):
            report = directory/'go-adaptor.out'
            self.python('coverage-go-adaptor', 'scripts/test-go.py', 'semantics', '--coverage', report,
                        outputs=(report,))
            parsed = read_go(report)
            require(parsed, 'Go adaptor coverage missing')
            self.files.update(parsed)
        if 'go' in scopes and not any(source_scope(name)[0] == 'go' for name in self.files):
            environment = dict(self.env, PATH=str(Path(self.env['CODEANA_TEST_PROTOC']).parent)
                               + os.pathsep + self.env['PATH'])
            go = self.python_evidence('coverage-go', 'scripts/build-typescript-native.py',
                                      '--prepare-only', '--coverage',
                                      '--source', Path(self.env['CODEANA_TEST_TS_SOURCE']).resolve(),
                                      '--go-home', Path(self.env['CODEANA_TEST_GO_HOME']).resolve(),
                                      '--output', directory/'unused-sdk', env=environment, timeout=900,
                                      artifacts=('receipt.json', 'go-tests.log', 'go-coverage.out'))
            required, _ = group_cases(self.rows, {'ts-engine'}, BACKENDS)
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

    def check_pr_coverage(self, rust_environment=None):
        _, _, changed = self.pr
        scopes = {source_scope(path)[0] for path, lines in changed.items() if lines}
        if 'rust' in scopes:
            self.report_rust_coverage(rust_environment, pr=True)
        self.collect_coverage(scopes)
        result = coverage_summary(self.files, changed)
        self.result['changed_coverage'] = result
        atomic_json(self.output/'coverage/changed.json', result)
        require(not result['unmapped_files'], f'missing coverage: {result["unmapped_files"]}')
        require(not result['below_threshold'], f'changed coverage below 90%: {result["below_threshold"]}')

    def release(self):
        java_sdk = self.args.java_sdk.resolve()
        self.result['release_java_sdk'] = identities(sdk_files(self.java_sdk))
        required = tuple(name for name in RUNTIME_NAMES if name != 'codeana-mock-worker')
        self.step('build-release', ['cargo', 'build', '--release', '--workspace', '--locked'],
                  timeout=1800, outputs=tuple(TARGET/'release'/name for name in required))
        self.step('build-python-release', ['./scripts/build-python.sh', '--release'], timeout=1800,
                  outputs=(TARGET/'release/codeana-python-worker',))
        for package in (self.args.rust_package, self.args.python_package, self.args.ts_package):
            for exe in sorted((package/'bin').glob('codeana-*')):
                current = ROOT/'target/release'/exe.name
                if current.is_file():
                    require(sha256(exe)==sha256(current), f'package uses different release bytes: {exe}')
        for kind, path in (('rust', self.args.rust_package), ('python', self.args.python_package)):
            directory = self.output/f'{kind}-package'
            self.python(f'{kind}-package', 'tests/release_fixture_gate.py', '--kind', kind,
                        '--package', path.resolve(), '--evidence', directory, '--jobs', self.jobs, '--resume',
                        outputs=(directory/'receipt.json',), timeout=1800)
            for shard in read_json(directory/'receipt.json')['shards'].values():
                verify_evidence(shard['evidence'])
        go_package = self.output/'go-package'
        self.python('go-package', 'scripts/package-go.py', '--output', go_package,
                    outputs=(go_package/'manifest.json', go_package/'SHA256SUMS'))
        self.python('go-package-product', 'scripts/test-go.py','release', '--package',go_package,
                    timeout=900)
        with self.staged_paths((), typescript_package=True):
            self.python_evidence('typescript-package', 'tests/typescript_release_e2e.py', '--package',
                                 self.args.ts_package.resolve())
        self.python_evidence('typescript-package-matrix', 'tests/typescript_package_matrix.py',
                             '--package', self.args.ts_package.resolve(), '--java-sdk', java_sdk,
                             timeout=1500)
        with self.staged_paths(TARGET/'debug'/name for name in JAVA_BINARIES):
            self.python_evidence('java-package', 'tests/java_release.py', '--bin-root', TARGET/'debug',
                                 '--stage-release', timeout=1500)

    def configure(self):
        profile = self.args.profile
        backends, scopes = set(), set()
        if profile in ('pr', 'verify'):
            self.pr = changes(ROOT, self.args.base)
            base, paths, changed = self.pr
            reasons = {}
            for path in paths:
                selected, reason = backend_scope_for_path(path)
                backends.update(selected)
                reasons[path] = {'backends': sorted(selected), 'reason': reason}
            self.result.update(base=base, changed_paths=paths, pr_backends=sorted(backends),
                               pr_selection=reasons)
            self.doc_pr = profile == 'pr' and docs_only(paths)
            scopes = {source_scope(path)[0] for path, lines in changed.items() if lines}
        if profile in ('full', 'verify'):
            scopes = {'rust', 'python', 'java', 'go', 'golang'}
        if profile in ('full', 'verify', 'release'):
            backends = BACKENDS
        elif profile == 'suite':
            backends = set(self.args.backends)
        if 'java' in backends or 'java' in scopes:
            self.java_tools()
            self.env.setdefault('CODEANA_TEST_MAVEN_WORKER', str(self.java_sdk.parent/'maven-input-worker.jar'))
        self.result['jobs'] = self.jobs
        return scopes, backends

    def run(self):
        started = time.monotonic()
        try:
            scopes, backends = self.configure()
            with nullcontext() if self.doc_pr else stable_path_lock():
                if self.resume and not self.doc_pr:
                    recover_attempts(self.output)
                    self.restore_staged_paths()
                if not self.doc_pr:
                    require(not STAGE_JOURNAL.exists(), 'another test gate has staged runtime files')
                    require_inactive_runtime()
                self.plan(scopes, backends)
                self.save()
                if not self.doc_pr and self.args.profile in ('pr','fast','full','verify'):
                    self.preflight()
                if self.doc_pr:
                    self.step('check-docs', ['just', 'check-docs'])
                    self.check_pr_coverage()
                elif self.args.profile in ('full', 'verify'):
                    self.full()
                elif self.args.profile == 'release':
                    self.release()
                elif self.args.profile == 'suite':
                    with self.product_runtime(backends):
                        self.suites(self.args.group, backends)
                else:
                    self.fast(backends, coverage_runtime='rust' in scopes)
                self.plan(scopes, backends, verify=True)
            self.result['status'] = 'passed'
        except (KeyboardInterrupt, GateInterrupted) as error:
            self.result.update(status='interrupted', failure=str(error) or 'INTERRUPTED')
            print(f'gate interrupted; resume with just test-resume {self.output}', file=sys.stderr)
        except (GateFailure, OSError, ValueError, subprocess.SubprocessError) as error:
            self.result.update(status='failed', failure=str(error))
            print(f'gate failed: {error}', file=sys.stderr)
        finally:
            self.result['seconds'] = time.monotonic()-started
            self.save()
        return self.result['status']=='passed'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest='profile', required=True)
    for profile in ('fast', 'pr', 'full', 'verify', 'release'):
        command = sub.add_parser(profile)
        if profile in ('pr', 'verify'):
            command.add_argument('base')
        command.add_argument('evidence', type=Path)
        if profile=='release':
            for name in ('rust_package', 'python_package', 'ts_package', 'java_sdk'):
                command.add_argument(name, type=Path)
    suite = sub.add_parser('suite')
    suite.add_argument('evidence', type=Path)
    suite.add_argument('group', choices=('fast', 'smoke', 'full'))
    suite.add_argument('backends', nargs='+', choices=sorted(BACKENDS))
    sub.add_parser('resume').add_argument('evidence', type=Path)
    sub.add_parser('rust-units').add_argument('directory', type=Path)
    sub.add_parser('python-coverage').add_argument('directory', type=Path)
    java = sub.add_parser('java-fixtures')
    java.add_argument('directory', type=Path)
    java.add_argument('jobs', type=int, choices=(1, 2))
    export = sub.add_parser('export-rust-coverage')
    export.add_argument('manifest', type=Path)
    export.add_argument('report', type=Path)
    args = parser.parse_args()
    try:
        if args.profile == 'rust-units':
            run_rust_units(args.directory)
            return 0
        if args.profile == 'python-coverage':
            run_python_coverage(args.directory)
            return 0
        if args.profile == 'java-fixtures':
            run_java_fixtures(args.directory, args.jobs)
            return 0
        if args.profile == 'export-rust-coverage':
            export_rust_coverage(args.manifest, args.report)
            return 0
        resume = args.profile == 'resume'
        if resume:
            frozen = read_json(args.evidence/'plan.json')['args']
            require(os.environ.get('CODEANA_TEST_JOBS', str(frozen['jobs'])) == str(frozen['jobs']),
                    'CODEANA_TEST_JOBS changed since first attempt')
            args = argparse.Namespace(evidence=args.evidence, **frozen)
            if args.profile == 'release':
                for name in ('rust_package', 'python_package', 'ts_package', 'java_sdk'):
                    setattr(args, name, Path(getattr(args, name)))
        signal.signal(signal.SIGTERM, lambda *_: signal.raise_signal(signal.SIGINT))
        return not LocalGate(args, resume=resume).run()
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(error, file=sys.stderr)
        return 1


if __name__=='__main__':
    raise SystemExit(main())
