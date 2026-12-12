#!/usr/bin/env python3
"""Single-round CLI latency gates for fixed fixtures with real backends."""
from product_support import active_graph
import argparse
import concurrent.futures
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import sqlite3
import statistics
import subprocess
import time
import sys

from acceptance_support import atomic_json, identities, sha256

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "target/debug"
SIZE = 1600
SAMPLES = 120
COMMANDS = (
    ("resolve", "stock_0", "--unique"),
    ("calls", "stock_0", "--direction", "in"),
    ("call-sites", "stock_0", "--direction", "in"),
    ("source", "tiny"),
)
INDEX_REQUEST = "query-latency-overlap"


def provision(project, home):
    project.mkdir()
    home.mkdir(mode=0o700)
    subprocess.run(["git", "init", "--quiet"], cwd=project, check=True)
    (project / ".code-ana").mkdir()
    script = project / "nested"
    script.mkdir()
    (script / "a.ts").write_text("".join(
        f"/** Fixed stock function {i} */\nexport function stock_{i}(value: number): number {{ return value + {i}; }}\n"
        for i in range(SIZE)), encoding="utf-8")
    (script / "b.js").write_text('import * as stock from "./a";\nexport function exercise() {\n' +
        "".join(f" stock.stock_{i}(1); stock.stock_{i}(2);\n" for i in range(SIZE)) + "}\nexercise();\n",
        encoding="utf-8")
    (script / "small.ts").write_text("export function tiny() { return 1; }\n", encoding="utf-8")
    (script / "tsconfig.json").write_text(json.dumps({
        "compilerOptions": {"allowJs": True, "checkJs": True, "module": "ESNext",
                            "moduleResolution": "bundler", "types": []},
        "include": ["a.ts", "b.js", "small.ts"],
    }) + "\n")
    (project / ".code-ana/config.toml").write_text("""schema_version=1
kind="project"
[languages.javascript]
enabled=true
[languages.typescript]
enabled=true
[inputs]
[[inputs.entries]]
id="script"
language="typescript"
root="nested"
manifest="tsconfig.json"
[[modules]]
id="app"
language="typescript"
root="nested"
""")
    (home / "config.toml").write_text("""schema_version=1
kind="user"
[limits]
max_workers=1
max_query_tasks=2
""")
    files = [*script.iterdir(), project / ".code-ana/config.toml", home / "config.toml"]
    return {str(path.relative_to(project.parent)): sha256(path) for path in sorted(files)}


class Trial:
    def __init__(self, output, sdk, report):
        self.output = output
        self.project = output / "project"
        self.home = output / "home"
        self.cli = [str(BIN / "codeana-cli"), "--home", str(self.home)]
        self.env = {key: value for key, value in os.environ.items()
                    if not key.startswith(("CODEANA_", "NODE_"))}
        self.env["CODEANA_TYPESCRIPT_SDK"] = str(sdk)
        self.report = report

    def command(self, arguments):
        return [*self.cli, "--project", str(self.project), *arguments, "--json", "--detail"]

    def collect(self, process, started, name):
        try:
            stdout, stderr = process.communicate(timeout=180)
        except subprocess.TimeoutExpired:
            process.kill()
            stdout, stderr = process.communicate()
        elapsed_ms = (time.monotonic() - started) * 1000
        if process.returncode or name in ("index-setup", "index-overlap"):
            (self.output / (name + ".stdout")).write_bytes(stdout)
            (self.output / (name + ".stderr")).write_bytes(stderr)
        return json.loads(stdout), elapsed_ms, process.returncode

    def run(self, arguments, name):
        started = time.monotonic()
        process = subprocess.Popen(self.command(arguments), env=self.env,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        return self.collect(process, started, name)

    def sample(self, label, index, revision):
        args = COMMANDS[index % len(COMMANDS)]
        value, elapsed_ms, exit_code = self.run([*args, "--revision", revision], f"{label}-{index}")
        stable = [value["data"]["records"], value["evidence"], value["delivery"]]
        return {
            "operation": args[0], "ms": elapsed_ms, "exit_code": exit_code,
            "revision": value["context"]["revision"], "code": (value["error"] or {"code":"OK"})["code"],
            "enumeration": value["evidence"]["enumeration"],
            "count": len(value["data"]["records"]),
            "sha256": hashlib.sha256(json.dumps(stable, sort_keys=True).encode()).hexdigest(),
        }

    def cohort(self, label, concurrency, revision):
        rows = []
        started = time.monotonic()
        with concurrent.futures.ThreadPoolExecutor(max_workers=concurrency) as pool:
            futures = [pool.submit(self.sample, label, i, revision) for i in range(SAMPLES)]
            for future in futures:
                try:
                    rows.append(future.result())
                except Exception as error:
                    rows.append({"error": str(error)})
        success = [r for r in rows if r.get("exit_code") == 0 and r["code"] == "OK"
                   and r["revision"] == revision and r["enumeration"] and r["count"] > 0]
        summary = self.report["cohorts"][label] = {
            "samples": rows, "success": len(success), "batch_ms": (time.monotonic() - started) * 1000,
        }
        blocked = [r for r in rows if label == "index_2" and r.get("exit_code") == 1
                   and r["count"] == 0 and r["code"] in ("INDEX_UPDATING", "REVISION_CHANGED")]
        summary["commit_window_rejections"] = len(blocked)
        if not success or len(success) + len(blocked) != SAMPLES:
            raise RuntimeError(f"{label} received an unexpected response or no graph reads succeeded")
        times = sorted(r["ms"] for r in success)
        summary.update(p50=statistics.median(times), p95=times[math.ceil(.95 * len(times)) - 1],
                       p99=times[math.ceil(.99 * len(times)) - 1])

    def run_cohorts(self):
        self.report["fixture"] = provision(self.project, self.home)
        setup, elapsed_ms, code = self.run(["index", "build", "--prepare", "--full"], "index-setup")
        self.report["setup_ms"] = elapsed_ms
        if code or setup["status"]["publication"] != "published":
            raise RuntimeError("could not publish baseline revision")
        revision = self.report["revision"] = setup["context"]["revision"]
        graph = active_graph(self.home, revision)
        with sqlite3.connect(graph.as_uri() + "?mode=ro&immutable=1", uri=True) as db:
            if db.execute("SELECT count(*) FROM call_sites").fetchone()[0] != SIZE * 2 + 1:
                raise RuntimeError("fixture call-site inventory changed")
        for concurrency in (1, 2, 4):
            self.cohort(f"idle_{concurrency}", concurrency, revision)
        self.overlap(revision)
        hashes = {}
        for summary in self.report["cohorts"].values():
            for sample in summary["samples"]:
                if sample["exit_code"]:
                    continue
                if hashes.setdefault(sample["operation"], sample["sha256"]) != sample["sha256"]:
                    raise RuntimeError("a pinned result or its evidence changed")
        self.report["result_hashes"] = hashes

    def overlap(self, revision):
        started = time.monotonic()
        process = subprocess.Popen(self.command(["index", "build", "--full", "--request-id", INDEX_REQUEST]),
                                   env=self.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            with sqlite3.connect((self.home / "catalog.db").as_uri() + "?mode=ro",
                                 uri=True, isolation_level=None, timeout=1) as db:
                def state():
                    row = db.execute("SELECT state FROM tasks WHERE request_id=?", (INDEX_REQUEST,)).fetchone()
                    return row[0] if row else None

                while time.monotonic() - started < 30 and process.poll() is None:
                    if state() == "running" and any((self.home / "candidates").glob("*/stage.db")):
                        break
                    time.sleep(.025)
                else:
                    raise RuntimeError("index did not enter candidate staging")
                self.cohort("index_2", 2, revision)
                self.report["overlap_confirmed"] = state() == "running"
        finally:
            built, elapsed_ms, code = self.collect(process, started, "index-overlap")
            self.report["overlap_index_ms"] = elapsed_ms
        if code or built["status"]["publication"] != "published" or built["context"]["revision"] == revision:
            raise RuntimeError("overlap index did not publish a new head")
        if not self.report["overlap_confirmed"]:
            raise RuntimeError("insufficient overlap; index ended before all read samples completed")

    def stop(self):
        if (self.home / "endpoint.json").exists():
            stopped = subprocess.run([*self.cli, "daemon", "stop"], env=self.env,
                                     capture_output=True, timeout=25)
            (self.output / "daemon-stop.log").write_bytes(stopped.stdout + stopped.stderr)
            if stopped.returncode or (self.home / "endpoint.json").exists():
                raise RuntimeError("isolated daemon did not stop")


def compare(report, baseline):
    if baseline["status"] != "passed" or any(report[k] != baseline[k] for k in ("fixture", "machine", "workload")):
        raise RuntimeError("baseline and candidate have different measurement inputs")
    def sdk_artifacts(receipt):
        return {path: digest for path, digest in receipt["artifacts"].items()
                if Path(path).parent != BIN}

    if sdk_artifacts(report) != sdk_artifacts(baseline):
        raise RuntimeError("TypeScript SDK changed between baseline and candidate")
    idle = report["cohorts"]["idle_2"]["p95"]
    previous = baseline["cohorts"]["idle_2"]["p95"]
    overlap = report["cohorts"]["index_2"]["p95"]
    return {
        "idle_ratio": idle / previous, "overlap_ratio": overlap / idle,
        "idle_passed": idle <= .8 * previous, "overlap_passed": overlap <= 1.2 * idle,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--sdk", type=Path, default=ROOT / "target/lib/typescript/current")
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--matrix", type=Path, help="fixed project directory shared by the two artifact sets")
    parser.add_argument("--allow-worker-host-changes", action="store_true",
                        help="compare a diagnostic transport change with the same compiler SDKs")
    args = parser.parse_args()
    if args.allow_worker_host_changes and (not args.matrix or not args.baseline):
        parser.error("--allow-worker-host-changes requires --matrix and --baseline")
    if args.matrix:
        from query_latency_matrix import run_matrix
        return run_matrix(args)
    output = args.evidence.resolve()
    sdk = args.sdk.resolve(strict=True)
    output.mkdir(parents=True, exist_ok=False)
    report = {
        "status": "failed", "machine": [platform.system(), platform.release(), platform.machine(), os.cpu_count()],
        "workload": [SIZE, SAMPLES, [list(args) for args in COMMANDS]], "cohorts": {},
    }
    trial = Trial(output, sdk, report)
    paths = [BIN / name for name in ("codeana-cli", "codeana-daemon", "codeana-typescript-worker")]
    paths += [path for path in sdk.rglob("*") if path.is_file()]
    report["artifacts"] = identities(sorted(paths))
    try:
        trial.run_cohorts()
        if args.baseline:
            report["baseline"] = str(args.baseline.resolve())
            gate = report["gate"] = compare(report, json.loads(args.baseline.read_text()))
            if not gate["idle_passed"] or not gate["overlap_passed"]:
                raise RuntimeError("latency release gate failed")
        if identities(sorted(paths)) != report["artifacts"]:
            raise RuntimeError("artifact changed during measurement")
        report["status"] = "passed"
    except Exception as error:
        report["failure"] = str(error)
        raise
    finally:
        try:
            trial.stop()
        except Exception as error:
            report.update(status="failed", stop_error=str(error))
            raise
        finally:
            atomic_json(output / "receipt.json", report)


if __name__ == "__main__":
    sys.exit(main())
