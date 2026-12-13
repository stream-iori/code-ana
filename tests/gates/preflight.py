"""Check test registrations before running fixtures or collecting coverage."""
from collections import Counter

from gate_shards import require
from gates import local
from gates.selection import selected_suite
from product_plan import check_inventory
from scenario_support import BACKENDS, group_cases


RUST_LIBRARIES = ('application', 'storage', 'config', 'model')


def rust_list_command():
    packages = [arg for name in RUST_LIBRARIES for arg in ('-p', 'codeana-' + name)]
    return ['cargo', 'test', '--locked', '--lib', *packages, '--', '--list']


def check_rust_names(rows, listing):
    required, _ = group_cases(rows, {'rust'}, BACKENDS)
    counts = Counter(line.removesuffix(': test') for line in listing.splitlines()
                     if line.endswith(': test'))
    mismatches = {row.selector: counts[row.selector] for row in required
                  if counts[row.selector] != 1}
    require(required and not mismatches, f'expected one Rust test per selector: {mismatches}')
    local.check_mapping(counts)
    return {row.id: row.selector for row in required}


def check_products():
    counts = {}
    for group, scope in [('fast', {'rust'}), ('smoke', BACKENDS), ('full', BACKENDS)]:
        tests, rows, _ = selected_suite(group, scope)
        check_inventory(group, tests)
        ids = {test.id() for test in tests}
        missing = {row.selector for row in rows} - ids
        require(not missing, f'{group} required cases outside suite: {missing}')
        counts[group] = len(ids)
    return counts
