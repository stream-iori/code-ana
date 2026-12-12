"""Isolated rust-analyzer project and exporter."""
import contextlib
import importlib.machinery
import importlib.util
import os
import pathlib
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time

from graph_product_support import read_graph_snapshot
from product_support import ProductHarness, ROOT, BIN, FIX, active_graph

export_path = BIN/'codeana-export-rust-inputs'
if not export_path.exists():
    export_path = ROOT/'scripts/export-rust-inputs.py'
spec = importlib.util.spec_from_loader(
    'rust_export', importlib.machinery.SourceFileLoader('rust_export', str(export_path)))
exporter = importlib.util.module_from_spec(spec)
# The exporter can live in an immutable release package: importing it must not
# add unlisted bytecode files to that package. Restore the caller's policy.
previous_bytecode_policy = sys.dont_write_bytecode
try:
    sys.dont_write_bytecode = True
    spec.loader.exec_module(exporter)
finally:
    sys.dont_write_bytecode = previous_bytecode_policy

class RustHarness(ProductHarness):
    fixture_name = "workspace"
    capture_timings = False

    def setUp(self):
        start = time.monotonic_ns()
        self.temp = tempfile.TemporaryDirectory(prefix='rust-language-',
                                                dir=os.environ.get('CODEANA_TEST_TEMP_ROOT', ROOT/'target'))
        self.root = pathlib.Path(self.temp.name)
        self.home = self.root/'home'
        self.project = self.root/'project'
        fixture = FIX/'rust'/self.fixture_name
        if not fixture.exists():
            fixture = ROOT/'fixtures/rust'/self.fixture_name
        shutil.copytree(fixture, self.project)
        (self.project/'.code-ana').mkdir()
        (self.project/'.code-ana/config.toml').write_text('schema_version=1\nkind="project"\n[languages.rust]\nenabled=true\nmode="semantic"\n[scan]\nscopes=["MAIN","TEST"]\n')
        # This script would fail the test if the exporter/indexer ever compiled it.
        (self.project/'app/build.rs').write_text('fn main() { panic!("BUILD_SCRIPT_MUST_NOT_RUN"); }\n')
        subprocess.run(['cargo','generate-lockfile','--offline'],cwd=self.project,check=True,capture_output=True)
        exporter.export(self.project,self.project/'.code-ana/rust-inputs.json')
        self.daemon = None
        self.log = None
        self.addCleanup(self.cleanup)
        self.log = open(self.root/'daemon.log','a')
        daemon_env = dict(os.environ)
        if self.capture_timings:
            daemon_env['CODEANA_PERFORMANCE_TIMINGS_DIR'] = str(self.root/'timings')
        self.daemon = subprocess.Popen([str(BIN/'codeana-daemon'),'--home',str(self.home)],
                                       stdout=self.log, stderr=self.log, env=daemon_env)
        until=time.monotonic()+10
        while not (self.home/'endpoint.json').exists():
            if self.daemon.poll() is not None or time.monotonic()>until:
                raise RuntimeError(self.daemon_log())
            time.sleep(.05)
        self.record_time('setup', start)

    def db(self, revision):
        return contextlib.closing(sqlite3.connect(active_graph(self.home, revision)))

    def canonical(self, revision):
        return read_graph_snapshot(self.home, revision)
