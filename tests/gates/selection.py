"""Select installed backends and discover each product case exactly once."""
from collections import Counter
import importlib
import unittest

from acceptance_support import iter_tests
from backend_test_support import select_cases
from gate_shards import require
from scenario_support import BACKENDS, group_cases, registered_cases, scenarios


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

CLI_CONTRACT_PATHS = {
    'crates/application/src/presentation.rs',
    'crates/cli/src/command_contract.rs', 'crates/cli/src/commands.rs',
    'tests/support/cli_commands.py',
}
BACKEND_PATHS = {
    'go': ('lang-go-adaptor/', 'crates/go-worker/', 'tests/go_', 'fixtures/go/', 'proto/codeana/go/',
           'scripts/build-go-native.py', 'scripts/package-go.py', 'scripts/test-go'),
    'java': ('lang-java-adaptor/', 'crates/java-worker/', 'tests/java_', 'tests/java17_', 'tests/java25_', 'tests/support/java'),
    'rust': ('lang-rust-adaptor/', 'crates/rust-worker/', 'tests/rust_language_', 'tests/rust_comment_', 'tests/support/rust.py'),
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


def needs_maven_export_tests(paths):
    return any(path == 'crates/cli/src/bin/codeana-export-java-inputs.rs'
               or path == 'crates/application/src/maven_inputs.rs'
               or path.startswith('crates/application/src/maven_inputs/') for path in paths)


def needs_checkpoint_tests(paths):
    checkpoint_paths = {
        'crates/storage/src/index_checkpoint.rs', 'crates/application/src/indexing.rs',
        'crates/application/src/task_runner.rs',
        'proto/codeana/v1/worker.proto', 'crates/worker-runtime/src/checkpoint.rs',
        'lang-rust-adaptor/src/extract.rs', 'lang-python-adaptor/src/frozen.rs',
        'lang-typescript-adaptor/overlay/engine/checkpoint.go',
    }
    checkpoint_modules = (
        'crates/application/src/indexing/', 'crates/application/src/task_runner/',
        'crates/application/src/worker/', 'lang-rust-adaptor/src/extract/batch.rs',
        'crates/worker-runtime/src/session.rs',
    )
    return any(path in checkpoint_paths or path.startswith(checkpoint_modules) for path in paths)


def backend_scope(paths):
    return {backend for path in paths for backend in backend_scope_for_path(path)[0]}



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
