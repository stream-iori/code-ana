#!/usr/bin/env python3
"""Compare serial and paired analysis with two independent, equally sized units."""
import argparse
import hashlib
import subprocess
import sys
from pathlib import Path

from acceptance_support import atomic_json, identities
from graph_product_support import graph_json, read_graph_snapshot
from query_latency_matrix import BIN, ROOT, MatrixTrial, fixture, fixture_identity

BACKENDS = ("python", "rust")
SIZE = 1600


def measure(output):
    output.mkdir(parents=True)
    project = output / "project"
    fixture(project, BACKENDS, SIZE)
    jdk = Path(subprocess.check_output(
        [sys.executable, ROOT / "scripts/resolve-sdkman-java.py", "17"], text=True).strip())
    binaries = [BIN / ("codeana-" + name) for name in ("cli", "daemon", "python-worker", "rust-worker")]
    report = dict(status="failed", rounds=1, artifacts=identities(binaries), cases={})
    try:
        setup = output / "prepare"
        (setup / "timings").mkdir(parents=True)
        prepare = MatrixTrial(setup, ROOT / "target/lib/typescript/current", {}, project,
                              jdk, BACKENDS, SIZE)
        try:
            prepare.invoke(["index", "prepare"], "index-prepare")
            report["inputs"] = fixture_identity(project)
        finally:
            prepare.stop()
        for parallel in (1, 2):
            folder = output / str(parallel)
            (folder / "timings").mkdir(parents=True)
            trial = MatrixTrial(folder, ROOT / "target/lib/typescript/current", {}, project,
                                jdk, BACKENDS, SIZE)
            try:
                if parallel == 2:
                    config = trial.home / "config.toml"
                    config.write_text(config.read_text().replace("[limits]", "[limits]\nmax_parallel_units=2"))
                subprocess.run([*trial.cli, "daemon", "start"], env=trial.env,
                               check=True, capture_output=True, timeout=60)
                index, row = trial.invoke(["index", "build", "--full", "--timeout", "240"], "index-full")
                if index["status"]["publication"] != "published":
                    raise RuntimeError("expected full publication")
                revision = index["context"]["revision"]
                graph = read_graph_snapshot(trial.home, revision)
                events = trial.traces({row["trace_id"]})
                phases = {e["phase"]: e["elapsed_us"] / 1000 for e in events
                          if e.get("trace_id") == row["trace_id"] and e["event"] == "phase"}
                if fixture_identity(project) != report["inputs"] or identities(binaries) != report["artifacts"]:
                    raise RuntimeError("inputs or binaries changed")
                report["cases"][parallel] = dict(
                    elapsed_ms=(row["end_ns"] - row["start_ns"]) / 1e6,
                    analyzing_ms=phases["analyzing"], phases_ms=phases,
                    graph=hashlib.sha256(graph_json(graph, sort_keys=True).encode()).hexdigest())
            finally:
                trial.stop()
        serial, paired = (report["cases"][n] for n in (1, 2))
        if serial["graph"] != paired["graph"]:
            raise RuntimeError("logical graphs differ")
        report["analysis_ratio"] = paired["analyzing_ms"] / serial["analyzing_ms"]
        report["status"] = "passed" if report["analysis_ratio"] <= .8 else "over_limit"
        print(report["status"], report["analysis_ratio"])
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        atomic_json(output / "receipt.json", report)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--evidence", type=Path, required=True)
    measure(parser.parse_args().evidence.resolve())
