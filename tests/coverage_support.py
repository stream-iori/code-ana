"""Read native coverage reports and enforce coverage of changed production code."""

from collections import defaultdict
from dataclasses import dataclass, field
from difflib import SequenceMatcher
from pathlib import Path
import re
import subprocess
import xml.etree.ElementTree as ET


ROOT = Path(__file__).resolve().parents[1]
RUST_CRATES = frozenset({
    'application', 'cli', 'config', 'contracts', 'derived-cache', 'graph-io', 'input-io',
    'go-worker', 'java-worker', 'model', 'query', 'rust-worker', 'storage', 'typescript-worker',
    'worker-runtime', 'comment-search', 'syntax',
})
JAVA_MODULES = ('analysis-core', 'framework-lombok', 'framework-spring', 'framework-sofa',
                'java-bridge', 'jvm-runner')
GO_OVERLAY = 'lang-typescript-adaptor/overlay/'
RUST_LITERAL = re.compile(r'//[^\n]*|/\*.*?\*/|r(?P<hash>\#*)".*?"(?P=hash)|"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\\n])\'', re.S)
RUST_TEST_ATTRIBUTE = re.compile(r'^\s*#\[(?:cfg\(test\)|test|tokio::test(?:\([^\]]*\))?)\]')
RUST_DECLARATION = re.compile(
    r'(?:pub )?mod \w+;|pub use [\w: ,{}]+;|pub const \w+: &str = "[\w.-]+";'
)


def source_scope(path):
    """Return the report and module owning a production source file."""
    parts = Path(path).parts
    if len(parts) < 3:
        return None
    if Path(path).suffix == '.rs':
        if 'tests' in parts or parts[-1] == 'tests.rs' or path.endswith('_tests.rs'):
            return None
        if parts[0] == 'crates' and parts[2] == 'src' and parts[1] in RUST_CRATES:
            return 'rust', parts[1]
        if parts[:2] == ('lang-rust-adaptor', 'src'):
            return 'rust', 'rust-adaptor'
        if parts[:2] == ('lang-python-adaptor', 'src'):
            return 'python', 'python-adaptor'
        if parts[:3] == ('lang-python-adaptor', 'worker', 'src'):
            return 'python', 'python-worker'
    if (parts[0] == 'lang-java-adaptor' and parts[1] in JAVA_MODULES
            and parts[2:5] == ('src', 'main', 'java') and path.endswith('.java')):
        return 'java', parts[1]
    if path.startswith('lang-go-adaptor/') and path.endswith('.go') and not path.endswith(('_test.go', '.pb.go')):
        return 'golang', 'go-adaptor'
    if path.startswith(GO_OVERLAY) and path.endswith('.go') and not path.endswith(('_test.go', '.pb.go')):
        return 'go', Path(path).parent.as_posix().removeprefix(GO_OVERLAY)
    return None


def git(root, *args):
    return subprocess.check_output(['git', '-C', str(root), *args])


def changes(root, base):
    """Resolve renamed paths and count current lines in non-deleted source hunks."""
    base = git(root, 'rev-parse', '--verify', '--end-of-options', f'{base}^{{commit}}').decode().strip()
    entries = iter(git(root, 'diff', '--name-status', '-z', '--find-renames',
                       base, '--').decode().rstrip('\0').split('\0'))
    changed = {}
    for status in entries:
        if not status:
            continue
        previous = next(entries)
        current = next(entries) if status[0] in 'RC' else previous
        changed[current] = (status[0], previous)
    for name in git(root, 'ls-files', '--others', '--exclude-standard', '-z').decode().split('\0'):
        if name:
            changed[name] = ('A', name)
    lines = {}
    for name, (status, previous) in changed.items():
        if status == 'D' or not source_scope(name):
            continue
        current_text = (root/name).read_text().splitlines()
        base_text = [] if status == 'A' else git(root, 'show', f'{base}:{previous}').decode().splitlines()
        hunks = SequenceMatcher(None, base_text, current_text, autojunk=False).get_opcodes()
        lines[name] = {line for kind, _, _, start, end in hunks if kind != 'equal'
                       for line in range(start + 1, end + 1)}
    paths = set(changed)
    paths.update(previous for status, previous in changed.values() if status in ('R', 'C'))
    return base, sorted(paths), lines


def rust_test_lines(source):
    """Find test-only item spans in formatted source, ignoring braces in literals."""
    masked = RUST_LITERAL.sub(lambda match: re.sub(r'[^\n]', ' ', match[0]), source)
    lines = masked.splitlines()
    result = set()
    position = 0
    while position < len(lines):
        if not RUST_TEST_ATTRIBUTE.match(lines[position]):
            position += 1
            continue
        start = position
        depth = 0
        opened = False
        position += 1
        while position < len(lines):
            line = lines[position]
            position += 1
            if not opened and line.lstrip().startswith('#['):
                continue
            depth += line.count('{') - line.count('}')
            opened = opened or '{' in line
            if (opened and depth == 0) or (not opened and line.rstrip().endswith(';')):
                break
        result.update(range(start + 1, position + 1))
    return result


@dataclass
class FileCoverage:
    lines: dict = field(default_factory=dict)
    branches: tuple = (0, 0)
    blocks: dict = field(default_factory=dict)

    def totals(self, selected=None):
        if self.blocks:
            blocks = ((weight, hit) for (start, end, _, end_col), (weight, hit) in self.blocks.items()
                      if selected is None or any(start <= line <= end - (end_col == 1) for line in selected))
            covered = total = 0
            for weight, hit in blocks:
                total += weight
                covered += weight if hit else 0
            return covered, total
        values = self.lines.values() if selected is None else (
            self.lines[line] for line in selected if line in self.lines)
        values = list(values)
        return sum(values), len(values)


def read_lcov(path, scope, root=ROOT):
    result = {}
    current = None
    for line in path.read_text().splitlines():
        if line.startswith('SF:'):
            file = Path(line[3:])
            if file.is_absolute():
                if not file.is_relative_to(root):
                    current = None
                    continue
                file = file.relative_to(root)
            name = file.as_posix()
            owner = source_scope(name)
            current = result.setdefault(name, FileCoverage()) if owner and owner[0] == scope else None
        elif line.startswith('DA:') and current is not None:
            number, hits, *_ = line[3:].split(',')
            number = int(number)
            current.lines[number] = current.lines.get(number, False) or int(hits) > 0
        elif line == 'end_of_record':
            current = None
    for name, coverage in result.items():
        source = root/name
        if source.is_file():
            for line in rust_test_lines(source.read_text()):
                coverage.lines.pop(line, None)
    return result


def read_jacoco(path, module):
    result = {}
    for package in ET.parse(path).getroot().findall('package'):
        for file in package.findall('sourcefile'):
            name = f"lang-java-adaptor/{module}/src/main/java/{package.attrib['name']}/{file.attrib['name']}"
            lines = file.findall('line')
            branches = tuple(sum(int(line.attrib[key]) for line in lines) for key in ('cb','mb'))
            result[name] = FileCoverage(
                {int(line.attrib['nr']): int(line.attrib['ci']) > 0 for line in lines
                 if int(line.attrib['ci']) + int(line.attrib['mi']) > 0}, branches)
    return result


def read_go(path):
    result = {}
    with path.open() as report:
        if not report.readline().startswith('mode: '):
            raise ValueError('invalid Go coverage header')
        for line in report:
            match = re.fullmatch(r'(.+):(\d+)\.(\d+),(\d+)\.(\d+) (\d+) (\d+)\n?', line)
            if match is None:
                raise ValueError(f'invalid Go coverage row: {line}')
            source, start, start_col, end, end_col, weight, count = match.groups()
            _, separator, relative = source.partition('/codeana/')
            name = GO_OVERLAY + relative
            if source.startswith('codeana.local/go-adaptor/'):
                separator = '/'
                name = 'lang-go-adaptor/' + source.removeprefix('codeana.local/go-adaptor/')
            if separator and source_scope(name):
                file = result.setdefault(name, FileCoverage())
                # Each block is distinct even when its line interval is shared.
                key = (int(start), int(end), int(start_col), int(end_col))
                old_weight, old_hit = file.blocks.get(key, (int(weight), False))
                if old_weight != int(weight):
                    raise ValueError(f'inconsistent Go block weights: {name}')
                file.blocks[key] = int(weight), old_hit or int(count) > 0
    return result


def declaration_only_rust(path):
    if not path.is_file():
        return False
    lines = (line.strip() for line in path.read_text().splitlines())
    items = [line for line in lines if line and not line.startswith('//')]
    return bool(items) and all(RUST_DECLARATION.fullmatch(item) for item in items)


def coverage_summary(files, changed=None, root=ROOT):
    """Aggregate each scope independently so a large module cannot hide a regression."""
    groups = defaultdict(dict)
    missing = []
    uncovered = {}
    candidates = files.keys() if changed is None else changed.keys()
    for name in sorted(candidates):
        if changed is not None and not changed[name]:
            continue
        scope, module = source_scope(name)
        module_name = f'{scope}/{module}'
        file = files.get(name)
        if file is None:
            if scope in ('rust', 'python') and declaration_only_rust(root/name):
                file = FileCoverage()
            else:
                missing.append(name)
                continue
        entry = groups.setdefault(module_name, {
            'unit': 'statements' if scope in {'go', 'golang'} else 'lines',
            'covered': 0, 'total': 0, 'branches_covered': 0, 'branches_total': 0,
        })
        covered, total = file.totals(None if changed is None else changed[name])
        entry['covered'] += covered
        entry['total'] += total
        if changed is not None and covered < total:
            uncovered[name] = sorted(line for line in changed[name]
                                     if (hits := file.totals({line}))[0] < hits[1])
        if changed is None:
            covered, missed = file.branches
            entry['branches_covered'] += covered
            entry['branches_total'] += covered + missed
    for entry in groups.values():
        covered, total = entry['covered'], entry['total']
        entry['percent'] = round(100 * covered / total, 2) if total else None
    below = [name for name, group in groups.items()
             if changed is not None and group['covered'] * 100 < group['total'] * 90]
    return {'modules': dict(groups), 'unmapped_files': missing, 'below_threshold': below,
            'uncovered_changed_lines': uncovered}
