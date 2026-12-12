"""Checked-in requirements and independent case verification for local gates."""

from collections import Counter
from dataclasses import dataclass
from pathlib import Path
import platform
import re
import tomllib
import unittest

from acceptance_support import summarize
from acceptance_support import iter_tests


BACKENDS = frozenset({'java', 'rust', 'python', 'typescript', 'go'})
PLATFORM = f'{platform.system().lower()}-{platform.machine()}'
TS_COMPONENT_GROUPS = frozenset({'ts-inputs', 'ts-handoff', 'ts-resolution', 'ts-spelling', 'ts-graph'})
GROUPS = frozenset({'rust', 'fast', 'smoke', 'full', 'g1', 'native-crash', 'release-ts', 'ts-engine'}) | TS_COMPONENT_GROUPS


@dataclass(frozen=True)
class Scenario:
    id: str
    group: str
    level: str
    selector: str
    backends: tuple = ()
    platform: str | None = None
    exclusive: bool = False

    def exclude_reason(self, backends):
        if self.platform and self.platform != PLATFORM:
            return f'requires {self.platform}'
        missing = set(self.backends) - set(backends)
        return 'backend outside scope: ' + ','.join(sorted(missing)) if missing else None


def scenarios():
    path = Path(__file__).with_name('scenarios.toml')
    with path.open('rb') as stream:
        rows = [Scenario(**row) for row in tomllib.load(stream)['scenario']]
    for property in ('id', 'selector'):
        counts = Counter((row.group if property == 'selector' else '', getattr(row, property)) for row in rows)
        if any(count != 1 for count in counts.values()):
            raise ValueError(f'duplicate scenario {property}')
    if set(row.group for row in rows) != GROUPS:
        raise ValueError('missing or unknown scenario group')
    for row in rows:
        if (not re.fullmatch(r'[a-z0-9-]+', row.id) or not row.selector
                or row.level not in ('unit', 'integration', 'e2e')
                or len(set(row.backends)) != len(row.backends)
                or set(row.backends) - BACKENDS
                or type(row.exclusive) is not bool):
            raise ValueError(f'invalid scenario {row.id}')
    return rows


def group_cases(rows, groups, backends):
    chosen, excluded = [], {}
    for row in rows:
        if row.group not in groups:
            continue
        reason = row.exclude_reason(backends)
        if reason:
            excluded[row.id] = reason
        else:
            chosen.append(row)
    return chosen, excluded


def registered_cases(rows):
    tests = []
    for row in rows:
        try:
            tests.append(one_case(row.selector))
        except ValueError as exc:
            raise ValueError(f'{row.id}: {exc}') from exc
    return tests


def one_case(selector):
    loader = unittest.TestLoader()
    tests = list(iter_tests(loader.loadTestsFromName(selector)))
    if loader.errors or len(tests) != 1 or tests[0].id() != selector:
        raise ValueError(f'expected one runnable test for {selector}')
    return tests[0]


def verify_required(rows, actual):
    expected = [row.selector for row in rows]
    names = set(expected)
    result = summarize(expected, [case for case in actual if case['id'] in names], {}, {})
    result['by_scenario'] = {row.id: row.selector for row in rows}
    return result
