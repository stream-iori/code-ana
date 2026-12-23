import hashlib
import importlib.util
import json
import os
import subprocess
import pathlib
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('native_build_gate', ROOT / 'scripts/check-java-jvm-acceptance.py')
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)


class NativeBuildPrerequisites(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(); self.addCleanup(self.temp.cleanup)
        self.root = pathlib.Path(self.temp.name).resolve()
        self.source = self.root / 'lang-java-adaptor/java-bridge/src/main/java/A.java'
        self.source.parent.mkdir(parents=True); self.source.write_text('class A {}')
        self.components = self.root / 'components.json'
        self.receipt = self.root / 'gate.json'
        self.reports = {}
        self.value = dict(kind='complete_jvm_migration_acceptance', status='passed',
            jvm_migration_accepted=True, unexplained_failures=[],inputs={},receipts={})
        for name in gate.REQUIRED:
            report = dict(group=name,status='passed',backend='jvm',expected_count=1,executed_count=1,
                          cases=[dict(id=name,status='passed')])
            self.reports[name]=report
            if name=='components': report['sources']={str(self.source):gate.sha(self.source)}
            if name=='product': report['complete_group_gate']=True
            if name=='runtime_equivalence': report['production_entries_identical']=True
            if name=='model_producer': report['result']={'status':'passed'}
            if name=='audit': report['result']={'files':1}
            self.write_report(name)

    def write_report(self,name):
        path = self.root/(name+'.json')
        path.write_text(json.dumps(self.reports[name]))
        self.value['inputs'][str(path)]=gate.sha(path)
        self.value['receipts'][name]=str(path)

    def test_aliased_receipts_and_skipped_cases_are_rejected(self):
        self.value['receipts']['history']=str(self.components)
        with self.assertRaisesRegex(ValueError,'RECEIPT_REUSED'):
            self.check()
        self.reports['history']['cases'][0]['status']='skipped'
        self.write_report('history')
        with self.assertRaisesRegex(ValueError,'CASE_INVENTORY'):
            self.check()

    def test_compiler_and_maven_bridge_are_production_sources(self):
        for kind in ('worker','maven-worker'):
            bridge = self.source.parents[2]/kind/'java/Worker.java'
            bridge.parent.mkdir(parents=True)
            bridge.write_text('class Worker {}')
            with self.assertRaisesRegex(ValueError,'VERIFIED_PRODUCTION_SOURCE_REQUIRED'):
                self.check()
            bridge.unlink()

    def check(self):
        self.receipt.write_text(json.dumps(self.value))
        return gate.check(self.receipt, self.root)

    def test_default_g1_entry_still_requires_verified_gate(self):
        environment = dict(os.environ)
        environment.pop('CODEANA_NATIVE_GC', None)
        environment.pop('CODEANA_JVM_ACCEPTANCE_RECEIPT', None)
        result = subprocess.run([str(ROOT / 'scripts/build-java-native.sh')],
                                env=environment, capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 2)
        self.assertIn('CODEANA_JVM_ACCEPTANCE_RECEIPT must identify', result.stderr)

    def test_incomplete_gate_cannot_start_native_build(self):
        self.value['jvm_migration_accepted'] = False
        with self.assertRaisesRegex(ValueError, 'COMPLETE_JVM_GATE_REQUIRED'):
            self.check()

    def test_gate_input_drift_is_rejected(self):
        self.components.write_text('{}')
        with self.assertRaisesRegex(ValueError, 'PROOF_DRIFT'):
            self.check()

    def test_build_source_must_be_the_verified_jvm_production_source(self):
        self.assertEqual(self.check(), 1)
        self.source.write_text('class A { int changed; }')
        with self.assertRaisesRegex(ValueError, 'VERIFIED_PRODUCTION_SOURCE_REQUIRED'):
            self.check()

    def test_same_count_with_missing_history_is_rejected(self):
        self.value['receipts']['unrelated'] = self.value['receipts'].pop('history')
        with self.assertRaisesRegex(ValueError, 'COMPLETE_JVM_GATE_REQUIRED'):
            self.check()

    def test_removed_verified_source_is_rejected(self):
        second = self.source.with_name('B.java')
        second.write_text('class B {}')
        self.reports['components']['sources'][str(second)] = gate.sha(second)
        self.write_report('components')
        self.assertEqual(self.check(), 2)
        second.unlink()
        with self.assertRaisesRegex(ValueError, 'SOURCE_SET_CHANGED'):
            self.check()


if __name__ == '__main__':
    unittest.main()
