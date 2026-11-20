"""Gate rules are tested without requiring a language SDK."""

from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest

from coverage_support import changes, coverage_summary, read_go, read_jacoco, read_lcov, rust_test_lines
from local_test_gate import BACKENDS, backend_scope
from scenario_support import Scenario, group_cases, one_case, scenarios, verify_required


class GateTests(unittest.TestCase):
    def test_registered_python_scenarios_load_exactly_once(self):
        rows = [row for row in scenarios() if row.group in ('fast','full','smoke','release-ts')]
        self.assertEqual([one_case(row.selector).id() for row in rows], [row.selector for row in rows])

    def test_missing_duplicate_and_skipped_requirements_fail(self):
        rows = [Scenario('first', 'fast', 'integration', 'suite.Test.test_first')]
        passed = dict(id=rows[0].selector, status='passed')
        self.assertEqual(verify_required(rows, [passed])['status'], 'passed')
        for actual in ([], [passed, passed], [dict(passed, status='skipped')]):
            self.assertEqual(verify_required(rows, actual)['status'], 'failed')

    def test_shared_changes_require_all_real_backends(self):
        self.assertEqual(backend_scope(['crates/storage/src/lib.rs']), BACKENDS)
        self.assertEqual(backend_scope(['crates/typescript-worker/src/lib.rs']), {'typescript'})
        self.assertEqual(backend_scope(['lang-python-adaptor/worker/src/main.rs']), {'python'})
        self.assertEqual(backend_scope(['docs/delivery.md']), set())
        cases, excluded = group_cases(scenarios(), {'smoke'}, {'typescript'})
        self.assertEqual([case.id for case in cases], ['backend-js-ts'])
        self.assertIn('backend-mixed-history', excluded)

    def test_coverage_counts_exact_boundaries_per_module(self):
        with TemporaryDirectory() as directory:
            base = Path(directory)
            lcov = base/'rust.lcov'
            source = 'crates/application/src/fixture.rs'
            lcov.write_text(f'SF:{source}\n' +
                            '\n'.join(f'DA:{number},{int(number > 1)}' for number in range(1, 13)) +
                            f'\nend_of_record\nSF:{source}\nDA:2,0\nend_of_record\n')
            reports = read_lcov(lcov, 'rust')
            passing = coverage_summary(reports, {source:set(range(1, 11))})
            self.assertEqual(passing['modules']['rust/application']['percent'], 90)
            self.assertEqual(passing['below_threshold'], [])
            failing = coverage_summary(reports, {source:set(range(1, 10))})
            self.assertEqual(failing['below_threshold'], ['rust/application'])
            missing = 'crates/storage/src/fixture.rs'
            self.assertEqual(coverage_summary(reports, {missing:{3}})['unmapped_files'], [missing])

    def test_go_blocks_and_java_branch_counts(self):
        with TemporaryDirectory() as directory:
            base = Path(directory)
            out = base/'go.out'
            name = 'github.com/microsoft/typescript-go/codeana/engine/fixture.go'
            out.write_text(f'mode: atomic\n{name}:1.1,3.1 1 4\n{name}:3.1,4.2 2 0\n'
                           f'{name}:1.1,3.1 1 0\n')
            reports = read_go(out)
            go = next(iter(reports))
            self.assertEqual(coverage_summary(reports, {go:{3}})['below_threshold'], ['go/engine'])
            self.assertEqual(coverage_summary(reports, {go:{2}})['below_threshold'], [])
            xml = base/'coverage.xml'
            xml.write_text('<report><package name="fixture"><sourcefile name="Sample.java">'
                           '<line nr="2" ci="1" mi="0" cb="1" mb="2"/>'
                           '</sourcefile></package></report>')
            groups = coverage_summary(read_jacoco(xml, 'analysis-core'))['modules']
            java = groups['java/analysis-core']
            self.assertEqual((java['branches_covered'], java['branches_total']), (1, 3))

    def test_rust_coverage_excludes_test_only_items_and_keeps_adjacent_code(self):
        fixture = '\n'.join(['#[cfg(test)]', 'mod tests {', '    #[test]', '    fn test() {',
                             '        let sample = r#"', '}', '"#;', '    }', '}',
                             'fn production() { helper(); }', '#[cfg(test)]', 'mod tests_from_file;',
                             'fn followed() { helper(); }'])
        self.assertEqual(rust_test_lines(fixture), set(range(1, 10)) | {11, 12})

    def test_diff_includes_worktree_and_untracked_lines_and_routes_deleted_paths(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            def git(*args):
                subprocess.run(['git', '-C', str(root), '-c', 'user.name=Fixture',
                                '-c', 'user.email=fixture@example.test', '-c', 'commit.gpgsign=false',
                                *args], check=True, capture_output=True)
            git('init')
            src = root/'crates/application/src'
            src.mkdir(parents=True)
            (src/'lib.rs').write_text('first\nsecond\nthird\n')
            (src/'gone.rs').write_text('gone\n')
            git('add', '.')
            git('commit', '-m', 'baseline')
            (src/'lib.rs').write_text('first\nsecond changed\n')
            (src/'new.rs').write_text('inserted\n')
            (src/'gone.rs').unlink()
            _, paths, diff = changes(root, 'HEAD')
            self.assertIn('crates/application/src/gone.rs', paths)
            self.assertEqual(diff, {'crates/application/src/lib.rs':{2},
                                    'crates/application/src/new.rs':{1}})


if __name__ == '__main__':
    unittest.main(verbosity=2)
