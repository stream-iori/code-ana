#!/usr/bin/env python3
"""One Release run over the same prepared Java workspace for every artifact set."""
import argparse
import hashlib
import importlib.util
import json
import platform
import subprocess
import sys
from pathlib import Path

from acceptance_support import atomic_json, identities
from graph_product_support import graph_json, read_graph_snapshot
from product_support import active_graph
from query_latency_matrix import MatrixTrial, ROOT, fixture, fixture_identity

BIN = ROOT / "target/release"


def run(output, baseline, index_only=False, binaries=BIN):
    output.mkdir(parents=True)
    prior = json.loads(baseline.read_text()) if baseline else None
    project = baseline.parent / "project" if baseline else output / "project"
    if prior and (prior["status"] != "passed" or prior["inputs"] != fixture_identity(project)):
        raise RuntimeError("baseline fixture or receipt changed")
    if not prior:
        fixture(project, ["java"], 6400)
    jdk = Path(subprocess.check_output(
        [sys.executable, ROOT / "scripts/resolve-sdkman-java.py", "17"], text=True).strip())
    trial = MatrixTrial(output, ROOT / "target/lib/typescript/current", {}, project, jdk, ["java"], 6400)
    trial.cli[0] = str(binaries / "codeana-cli")
    (output / "timings").mkdir()
    tools = [binaries / ("codeana-" + name) for name in ("cli", "daemon", "java-worker")]
    sdk = binaries.parent / "lib/java"
    manifest = json.loads((sdk / "native/manifest.json").read_text())
    if manifest["backend"]["runtime"]["gc"] != "G1":
        raise ValueError("G1 SDK required")
    sdk_paths = [sdk / name for name in [*manifest["files"], "native/manifest.json"]]
    if any(hashlib.sha256((sdk/name).read_bytes()).hexdigest() != sha for name,sha in manifest["files"].items()):
        raise ValueError("SDK digest mismatch")
    deps = [p for p in jdk.rglob("*") if p.is_file()]
    results = {}
    report = dict(status="failed", rounds=1, index_only=index_only, sdk=identities(sdk_paths), results=results, machine=list(platform.uname()),
                  artifacts=identities(tools), dependencies=identities(deps),
                  config=(trial.home / "config.toml").read_text(),
                  head=subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip())
    spec = importlib.util.spec_from_file_location("capacity", ROOT / "scripts/index-capacity.py")
    capacity = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(capacity)
    source = project / "java/src/Shard0.java"
    original = source.read_bytes()

    def command(label, *args):
        value, row = trial.invoke(args, label)
        row["ms"] = (row["end_ns"] - row["start_ns"]) / 1e6
        row["count"] = value["delivery"]["returned"]
        row["total"] = value["delivery"]["total"]
        row["sha256"] = hashlib.sha256(graph_json([value["data"]["records"], value["evidence"]],
                                                  sort_keys=True).encode()).hexdigest()
        results[label] = row
        return value

    def index(label, *extra):
        folder = output / label
        folder.mkdir()
        pid = json.loads((trial.home / "endpoint.json").read_text())["pid"]
        start, end, code = capacity.collect(
            trial.command(["index", "build", "--timeout", "240", *extra]),
            project, trial.env, pid, trial.home, folder)
        value = json.loads((folder / "index.json").read_text())
        status = value["status"]
        if code or status["publication"] != ("unchanged" if label == "unchanged" else "published"):
            raise RuntimeError((label, status))
        revision = value["context"]["revision"]
        trace = next(json.loads(line)["trace_id"] for line in (folder / "index.stderr").read_text().splitlines()
                     if line.startswith("{") and json.loads(line).get("event") == "client_end")
        graph = read_graph_snapshot(trial.home, revision)
        digest = hashlib.sha256(graph_json(graph, sort_keys=True).encode()).hexdigest()
        samples = [json.loads(line) for line in (folder / "samples.ndjson").read_text().splitlines()]
        results[label] = dict(ms=(end-start)/1e6, revision=revision, trace_id=trace, sha256=digest,
                              graph_bytes=active_graph(trial.home, revision).stat().st_size,
                              peak_rss=max(sum(s["rss"].values()) for s in samples if "rss" in s),
                              disk_samples=[s["disk"] for s in samples if "disk" in s],
                              mode=next((r["mode"] for r in value["data"]["records"]), None))
        print(label, round(results[label]["ms"]), flush=True)
        return revision

    changed = False
    try:
        if not prior:
            subprocess.run(trial.command(["index", "prepare"]), check=True, env=trial.env,
                           capture_output=True, timeout=240)
        report["inputs"] = fixture_identity(project)
        if prior and (prior["status"] != "passed" or any(prior[k] != report[k]
                      for k in ("machine", "dependencies", "inputs", "config", "index_only"))):
            raise RuntimeError("baseline mismatch")
        subprocess.run([*trial.cli, "daemon", "start"], check=True, env=trial.env, timeout=60)
        full = index("full", "--full")
        if index("unchanged") != full or original.count(b"return 0;") != 1:
            raise RuntimeError("unexpected fixture or revision")
        changed = True
        source.write_bytes(original.replace(b"return 0;", b"return 77;"))
        if index("delta") == full or results["delta"]["mode"] != "delta":
            raise RuntimeError("delta not published")
        if index_only:
            for label, row in results.items():
                if prior:
                    old = prior["results"][label]
                    if (row["sha256"], row["mode"]) != (old["sha256"], old["mode"]):
                        raise RuntimeError("logical graph mismatch in " + label)
                    for key in ("ms", "peak_rss"):
                        row[key + "_ratio"] = row[key] / old[key]
            if (identities(tools) != report["artifacts"] or identities(deps) != report["dependencies"]
                    or identities(sdk_paths) != report["sdk"]):
                raise RuntimeError("artifact drift")
            report["status"] = "passed"
            return
        record, = command("name", "resolve", "java_stock_0", "--unique")["data"]["records"]
        for op in ("resolve", "source", "calls", "call-sites"):
            extra = ["--direction", "in"] if op in ("calls", "call-sites") else []
            command(op, op, record["id"], "--world", record["owner"]["world"], *extra)
        for kind in ("code", "text"):
            for pattern in ("java_stock_6200", "java_stock"):
                command(f"{kind}-{pattern}", "search", kind, pattern, "--limit", "10")
        source.write_bytes(original.replace(b"int java_stock_0()", b"long java_stock_0()"))
        index("signature")
        source.unlink()
        index("delete")
        source.write_bytes(original)
        changed = False
        index("restore")
        if results["restore"]["sha256"] != results["full"]["sha256"]:
            raise RuntimeError("restored graph differs")
        events = trial.traces({v["trace_id"] for v in results.values()})
        mismatches = []
        for label, row in results.items():
            group = [e for e in events if e.get("trace_id") == row["trace_id"]]
            row["scans"] = [e["data"] for e in group if e["event"] == "graph_scan_metrics"]
            row["phases_ms"] = {e["phase"]: e["elapsed_us"]/1000 for e in group if e["event"] == "phase"}
            for event in group:
                if event["event"] == "publication":
                    data = event["data"]
                    row["pause_ms"] = (data["released_ns"] - data["acquired_ns"])/1e6
            if prior:
                old = prior["results"][label]
                row["ratio"] = row["ms"]/old["ms"]
                if any(row.get(k) != old.get(k) for k in ("mode", "sha256", "count", "total")):
                    mismatches.append(label)
                for field in ("pause_ms", "graph_bytes", "peak_rss"):
                    if field in old and old[field]:
                        row[field + "_ratio"] = row[field] / old[field]
                old_steps = sum(scan["vm_steps"] for scan in old["scans"])
                if old_steps:
                    row["vm_ratio"] = sum(scan["vm_steps"] for scan in row["scans"]) / old_steps
        if mismatches:
            raise RuntimeError(f"logical result mismatch in {mismatches}")
        if identities(tools) != report["artifacts"] or identities(deps) != report["dependencies"] or identities(sdk_paths) != report["sdk"]:
            raise RuntimeError("artifact drift")
        report["status"] = "passed"
    except Exception as error:
        report["error"] = str(error)
        raise
    finally:
        if changed:
            source.write_bytes(original)
        try:
            trial.stop()
        finally:
            atomic_json(output / "receipt.json", report)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--index-only", action="store_true")
    parser.add_argument("--bin-root", type=Path, default=BIN)
    args = parser.parse_args()
    run(args.evidence.resolve(), args.baseline.resolve() if args.baseline else None, args.index_only, args.bin_root.resolve())
