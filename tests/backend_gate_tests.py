"""Product gates declare backend scope and never certify skipped requirements."""
import contextlib
import io
import os
import unittest
from backend_test_support import required_backends, run_cases, select_cases

class BackendGates(unittest.TestCase):
    def test_matrix_scope_selects_actual_single_pair_and_triple_cases(self):
        from multilang_analysis_e2e import cases
        for backends, count in [({'rust'},1),({'python'},2),({'rust','python'},5),({'java','rust','python'},9),({'java','rust','python','typescript'},14),({'typescript'},0),({'java','rust','python','typescript','go'},15)]:
            selected, excluded = cases(backends)
            self.assertEqual(len(selected),count)
            self.assertEqual(len(selected)+len(excluded),15)
            self.assertTrue(all(required_backends(test)<=backends for test in selected))

    def test_prepared_java_requirements_are_excluded_or_executed_never_skipped(self):
        import prepared_inputs_e2e as prepared
        from acceptance_support import iter_tests
        tests = list(iter_tests(unittest.defaultTestLoader.loadTestsFromTestCase(prepared.PreparedInputs)))
        selected, excluded = select_cases(tests, {'rust','python'})
        self.assertEqual(len(excluded),5)
        self.assertEqual(len(selected),13)
        rust_cases, _ = select_cases(tests, {'rust'})
        self.assertEqual([t._testMethodName for t in rust_cases], ['test_process_limit_rejects_whole_multi_unit_request'])
        self.assertTrue(all('java' not in required_backends(test) for test in selected))
        all_cases, excluded = select_cases(tests, {'java','rust','python'})
        self.assertEqual(len(all_cases),18);self.assertFalse(excluded)
        for test in all_cases:
            self.assertFalse(getattr(getattr(test,test._testMethodName),'__unittest_skip__',False),test.id())

    def test_unexpected_skip_fails_a_declared_product_gate(self):
        class MissingBackend(unittest.TestCase):
            @unittest.skip('backend missing')
            def test_required(self):pass
        with contextlib.redirect_stdout(io.StringIO()),contextlib.redirect_stderr(io.StringIO()):
            status=run_cases([MissingBackend('test_required')],['java'],{})
        self.assertEqual(status,1)

    def test_empty_and_duplicate_suites_fail_without_a_receipt(self):
        class PassingCase(unittest.TestCase):
            def test_example(self):
                pass

        with contextlib.redirect_stdout(io.StringIO()),contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(run_cases([], ['rust'], {}), 1)
            self.assertEqual(run_cases([PassingCase('test_example')]*2, ['rust'], {}), 1)

if __name__=='__main__':unittest.main(verbosity=2)
