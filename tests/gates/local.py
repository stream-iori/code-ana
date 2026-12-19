"""Conservative path selection for local feedback. Only mock products run here."""
from collections import Counter
from dataclasses import dataclass

from gate_shards import INVENTORY, require
from gates.selection import CLI_CONTRACT_PATHS, docs_only
from scenario_support import one_case


@dataclass(frozen=True)
class Focus:
    modules: tuple[str, ...]
    filters: tuple[str, ...]
    products: tuple[str, ...]


GRAPH = 'rust_graph_e2e.GraphProduct.'
BATCH = 'query_batch_e2e.QueryBatch.'
CLI = 'cli_contract_e2e.LocalCli.'
FOCUS = {
    'worker': Focus(
        ('application/src/worker', 'application/src/worker_capacity', 'application/src/worker_service',
         'application/src/worker_budget', 'application/src/worker_diagnostics'),
        ('worker::', 'worker_capacity::', 'worker_service::', 'worker_budget::', 'worker_diagnostics::'),
        (GRAPH+'test_worker_errors_cancel_and_idempotency', GRAPH+'test_rss_limit_keeps_previous_graph')),
    'scheduler': Focus(
        ('application/src/scheduler',), ('scheduler::',),
        (GRAPH+'test_analysis_saturation_preserves_query_and_idempotency',
         BATCH+'test_short_reads_survive_batch_admission_and_execution_saturation')),
    'tasks': Focus(
        ('application/src/task_runner', 'storage/src/tasks'), ('task_runner::', 'tasks::'),
        (GRAPH+'test_cancel_without_catalog', GRAPH+'test_retry_before_git',
         GRAPH+'test_terminal_commit_lost_ack_is_idempotent',
         GRAPH+'test_persistent_terminal_failure_can_stop_and_recover',
         GRAPH+'test_cancel_before_commit_retains_head', GRAPH+'test_cancel_after_commit_reports_publication')),
    'blobs': Focus(
        ('storage/src/blobs',), ('blobs::',), (GRAPH+'test_full_build_repairs_archived_body',)),
    'recovery': Focus(
        ('storage/src/graph_recovery', 'storage/src/staged'),
        ('tests::missing_graph_blocks_background_cleanup_until_verified', 'tests::recovery_'),
        (GRAPH+'test_missing_graph_preserves_commit_and_blobs', GRAPH+'test_corrupt_graph_isolated',
         GRAPH+'test_online_commit_lookup_failure_defers_terminal')),
    'batch': Focus(
        ('application/src/query_batch',), ('query_batch::',),
        (BATCH+'test_batch_orders_branches_joins_sites_and_leaves_no_tasks_or_pages',
         BATCH+'test_expired_batch_records_timeout_for_each_unstarted_branch')),
    'cli': Focus(
        ('application/src/presentation',), (),
        (CLI+'test_help_surface_and_streams', CLI+'test_local_rejection_before_home',
         CLI+'test_plan_file_errors_and_query_diagnostics',
         'cli_contract_e2e.CliContract.test_text_source_grouping_closure_and_explicit_json')),
}


def focus_for(path):
    if docs_only([path]):
        return 'docs'
    if path in CLI_CONTRACT_PATHS:
        return 'cli'
    if path.startswith('crates/') and path.endswith('.rs'):
        module = path.removeprefix('crates/').removesuffix('.rs')
        for name, focus in FOCUS.items():
            if any(module == root or module.startswith(root + '/') for root in focus.modules):
                return name
    return 'pr'


def select(paths):
    require(paths, 'no changes found, specify BASE to include committed changes')
    reasons = {path: focus_for(path) for path in paths}
    groups = set(reasons.values())
    chosen = [focus for name, focus in FOCUS.items() if name in groups]
    return dict(reasons=reasons, expanded_to_pr='pr' in groups,
                filters=sorted({f for item in chosen for f in item.filters}),
                products=sorted({p for item in chosen for p in item.products}))


def check_products(names):
    require(names, 'empty local product selection')
    for name in names:
        require('fast' in INVENTORY.get(name, {}).get('groups', ()), f'unregistered local product: {name}')
        one_case(name)


def check_mapping(names):
    for focus in FOCUS.values():
        check_products(focus.products)
        check_names(focus.filters, names)


def check_names(filters, names):
    for value in filters:
        require(any(name.startswith(value) for name in names), f'no Rust test for {value}')


def check_filters(filters, cases):
    names = Counter(case['id'] for case in cases if case['status'] == 'passed')
    check_names(filters, names)
    require(len(names) == len(cases), 'skipped or duplicate local Rust tests')
