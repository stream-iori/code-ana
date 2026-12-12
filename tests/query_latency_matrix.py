"""Fixed-input, single-round query latency matrix for installed product backends."""
from product_support import active_graph
import concurrent.futures
import contextlib
import hashlib
import json
import math
from pathlib import Path
import platform
import re
import sqlite3
import subprocess
import sys
import threading
import time

from acceptance_support import atomic_json, identities
from query_latency_once import BIN, ROOT, SAMPLES, SIZE, Trial

sys.path.insert(0, str(ROOT / "scripts"))
from diagnostic_log import daemon_records

BACKENDS = ("java", "rust", "python", "typescript")
OPERATIONS = ("resolve", "calls", "call-sites", "source")
BATCH_SAMPLES = 30
INDEX_TIMEOUT = 240


def clock():
    return time.clock_gettime_ns(time.CLOCK_MONOTONIC)


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def fixture(project, backends, size):
    project.mkdir()
    subprocess.run(["git", "init", "--quiet"], cwd=project, check=True)
    config = ['schema_version=1', 'kind="project"', '[scan]', 'scopes=["MAIN"]']
    entries = []
    modules = []
    for language in backends:
        config += [f'[languages.{language}]', 'enabled=true']
        root = project / language
        root.mkdir()
        entries += ['[[inputs.entries]]', f'id="{language}"',
                    f'language="{language}"', f'root="{language}"']
        if language != "rust":
            src = "src" if language in ("java", "python") else "."
            modules += ['[[modules]]', f'id="{language}"',
                        f'language="{language}"', f'root="{language}"',
                        f'source_roots=[{{path="{src}", scope="MAIN"}}]']
        if language == "java":
            config += ['mode="semantic"', '[languages.java.discovery]', 'build_system="plain"',
                       '[languages.java.analysis]', 'source_version="17"', 'toolchain="java17"',
                       'classpath="none"', 'vm_classpath=true']
        if language == "typescript":
            entries += ['manifest="tsconfig.json"']
            (root / "tsconfig.json").write_text(json.dumps(dict(
                compilerOptions=dict(noLib=True, module="ESNext", moduleResolution="bundler"),
                include=["*.ts"],
            )))
        else:
            (root / "src").mkdir()
        if language == "rust":
            (root / "Cargo.toml").write_text(
                '[workspace]\n[package]\nname="latency_fixture"\nversion="0.0.0"\nedition="2024"\n')
            (root / "src/lib.rs").write_text("".join(
                f"pub mod shard_{i};\n" for i in range(size // 40)))
            subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=root, check=True)
        for shard, start in enumerate(range(0, size, 40)):
            names = [f"{language}_stock_{i}" for i in range(start, start + 40)]
            if language == "java":
                source = root / f"src/Shard{shard}.java"
                body = f"package fixture;\npublic final class Shard{shard} {{\n"
                body += "".join(f"public static int {name}() {{ return {i}; }}\n"
                                for i, name in enumerate(names))
                body += "public static void exercise() {\n"
                body += "".join(f"{name}(); {name}();\n" for name in names) + "}\n}\n"
            elif language == "rust":
                source = root / f"src/shard_{shard}.rs"
                body = "".join(f"pub fn {name}() -> u32 {{ {i} }}\n"
                               for i, name in enumerate(names))
                body += "pub fn exercise() {\n"
                body += "".join(f"{name}(); {name}();\n" for name in names) + "}\n"
            elif language == "python":
                source = root / f"src/shard_{shard}.py"
                body = "".join(f"def {name}() -> int:\n    return {i}\n"
                               for i, name in enumerate(names))
                body += "def exercise() -> None:\n"
                body += "".join(f"    {name}()\n    {name}()\n" for name in names)
            else:
                source = root / f"shard_{shard}.ts"
                body = "".join(f"export function {name}(): number {{ return {i}; }}\n"
                               for i, name in enumerate(names))
                body += "export function exercise() {\n"
                body += "".join(f"{name}(); {name}();\n" for name in names) + "}\n"
            source.write_text(body, encoding="utf-8")
        if language == "typescript":
            head = 'export function latency_head() { return "😀"; }\r\n'
            tail = 'export function latency_tail() { return "😀"; }\r\n'
            (root / "large.ts").write_bytes(head.encode() + b" " * (256 << 10) + b"\r\n" + tail.encode())
    (project / ".code-ana").mkdir()
    (project / ".code-ana/config.toml").write_text("\n".join(config + entries + modules) + "\n")


def percentiles(samples):
    if not samples:
        return {}
    times = sorted((row["end_ns"] - row["start_ns"]) / 1e6 for row in samples)
    return {f"p{p}": times[math.ceil(p * len(times) / 100) - 1] for p in (50, 95, 99)}


class MatrixTrial(Trial):
    def __init__(self, output, sdk, report, project, jdk, backends, size):
        super().__init__(output, sdk, report)
        self.project = project
        self.backends = backends
        self.size = size
        self.env.update(CODEANA_JAVA_BACKEND="native",
                        CODEANA_PERFORMANCE_TIMINGS_DIR=str(output / "timings"))
        self.home.mkdir(mode=0o700)
        (self.home / "config.toml").write_text(
            'schema_version=1\nkind="user"\n[limits]\nmax_workers=1\nmax_query_tasks=2\n'
            ''
            '[toolchains.java17]\nlanguage="java"\nhome=' + json.dumps(str(jdk)) + '\n'
            '[resources.query]\nmax_work=100000\nmax_payload_bytes=67108864\n')
        self.targets = {}
        self.hashes = {}
        self.client_log = threading.Lock()

    def invoke(self, arguments, label, batch=False, allow_updating=False):
        command = [*self.cli, "--project", str(self.project), *arguments] if batch else self.command(arguments)
        started = clock()
        result = subprocess.run(command, env=self.env, capture_output=True, timeout=INDEX_TIMEOUT + 10)
        ended = clock()
        if result.returncode or label.startswith("index-"):
            (self.output / (label + ".stdout")).write_bytes(result.stdout)
            (self.output / (label + ".stderr")).write_bytes(result.stderr)
        value = json.loads(result.stdout)
        updating = (allow_updating and result.returncode == 1
                    and (value["error"] or {}).get("code") == "INDEX_UPDATING"
                    and not any(value["data"].get(key) for key in ("records", "branches", "links")))
        if result.returncode and not updating:
            raise RuntimeError(f"{label} exited {result.returncode} ({self.output})")
        client = []
        for line in result.stderr.splitlines():
            if line.startswith(b"{"):
                try:
                    event = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if event.get("component") == "cli" and event.get("schema_version") == 1:
                    client.append(event)
        terminal = next((event for event in client if event["event"] == "client_end"), None)
        if terminal is None:
            raise RuntimeError(f"{label}: missing client diagnostic terminal")
        with self.client_log, (self.output / "cli.jsonl").open("a", encoding="utf-8") as output:
            output.writelines(json.dumps(event) + "\n" for event in client)
        return value, dict(start_ns=started, end_ns=ended, request_id=label,
                           trace_id=terminal["trace_id"], updating=updating)


    def short_arguments(self, operation, selector, world):
        args = [operation, selector, "--world", world,
                "--limit", "100", "--max-bytes", "32768"]
        if operation in ("calls", "call-sites"):
            args += ["--direction", "in"]
        if operation == "resolve":
            args += ["--unique"]
        return args

    def sample(self, label, ordinal):
        request_id = f"{label}-{ordinal}"
        language = self.backends[(ordinal // len(OPERATIONS)) % len(self.backends)]
        target, world = self.targets[language]
        batch = label.removeprefix("publish-").startswith("batch")
        allow_updating = label in ("full", "batch_full") or label.startswith("publish-")
        if label == "large":
            operation = "source"
            target, world = self.large[ordinal % 2]
        elif batch:
            operation = "query-batch"
        else:
            operation = OPERATIONS[ordinal % len(OPERATIONS)]
        if batch:
            path = self.output / f"{request_id}.json"
            branches = [dict(name=op, operation=op, selector=target) for op in OPERATIONS]
            for branch in branches[1:3]:
                branch["direction"] = "in"
            path.write_text(json.dumps(dict(revision="", world=world, request_id=request_id,
                                           branches=branches, join={"calls": "calls", "call_sites": "call-sites"})))
            value, row = self.invoke(["query", "batch", str(path), "--json"], request_id,
                                     batch=True, allow_updating=allow_updating)
            if row["updating"]:
                return dict(row, operation=operation, selector_id=target)
            payloads = value["data"]["branches"]
            relation, sites = [p["data"]["records"] for p in payloads[1:3]]
            if (value["data"]["partial"] != any(not p["evidence"]["semantic"] for p in payloads)
                    or value["context"]["world"] != world
                    or len(relation) != 1 or len(sites) != 2
                    or {link["site_id"] for link in value["data"]["links"]} != set(relation[0]["sites"])
                    or len(value["data"]["links"]) != 2):
                raise RuntimeError(f"{request_id}: invalid revision, evidence or links in batch")
        else:
            args = self.short_arguments(operation, target, world)
            value, row = self.invoke([*args, "--request-id", request_id], request_id,
                                     allow_updating=allow_updating)
            if row["updating"]:
                return dict(row, operation=operation, selector_id=target)
            payloads = [value]
        observed = value["context"]["revision"]
        stable = []
        for payload in payloads:
            if (payload["context"]["revision"] != observed
                    or payload["error"] is not None
                    or not payload["evidence"]["enumeration"] or not payload["data"]["records"]):
                raise RuntimeError(f"{request_id}: invalid query result: {payload}")
            stable.append([payload["data"]["records"], payload["evidence"], payload["delivery"]])
        if batch:
            stable.append(value["data"]["links"])
        return dict(row, operation=operation, selector_id=target, revision=observed, sha256=digest(stable))

    def cohort(self, label, samples, concurrency):
        start = clock()
        rows = []
        with concurrent.futures.ThreadPoolExecutor(max_workers=concurrency) as pool:
            for ordinal, job in enumerate([pool.submit(self.sample, label, i) for i in range(samples)]):
                try:
                    rows.append(job.result())
                except Exception as error:
                    rows.append(dict(request_id=f"{label}-{ordinal}", error=str(error)))
        valid = [row for row in rows if "error" not in row and not row["updating"]]
        blocked = sum(row.get("updating", False) for row in rows)
        self.report["cohorts"][label] = dict(samples=rows, count=len(valid), updating=blocked,
                                             batch_ms=(clock()-start)/1e6, **percentiles(valid))
        for row in valid:
            key = row["operation"] + ":" + row["selector_id"]
            if self.hashes.setdefault(key, row["sha256"]) != row["sha256"]:
                raise RuntimeError(f"{label}: result changed for {key}")
        if len(valid) + blocked != samples:
            raise RuntimeError(f"{label}: {len(valid)} of {samples} queries succeeded")

    def traces(self, trace_ids):
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline:
            events = list(daemon_records(self.home))
            if any(e["event"] == "diagnostic_loss" for e in events):
                raise RuntimeError("diagnostic capture dropped events")
            finished = {e.get("trace_id") for e in events if e["event"] == "request_end"}
            if trace_ids <= finished:
                return events
            time.sleep(.02)
        raise RuntimeError(f"incomplete diagnostics for {len(trace_ids - finished)} requests")

    @staticmethod
    def attach_diagnostics(rows, traces):
        by_id = {}
        for event in traces:
            if event.get("trace_id"):
                by_id.setdefault(event["trace_id"], []).append(event)
        for row in rows:
            events = by_id[row["trace_id"]]
            counters = [e["data"] for e in events if e["event"] == "source_metrics"]
            source = {key: sum(item[key] for item in counters)
                      for key in ("reads", "hashes", "positions", "bytes", "cache_hits")}
            row["diagnostics"] = {
                "terminal": next(e for e in events if e["event"] == "request_end"),
                "phases": [e for e in events if e["event"] in ("phase", "branch_end", "connection_pool")],
                "source": source,
            }

    def graph_bytes(self):
        used = {}
        for directory in ("projects", "candidates"):
            total = 0
            paths = sorted((self.home / directory).glob("*/*.db"))
            paths.extend((self.home / directory).glob("*/*.db-journal"))
            for path in paths:
                try:
                    total += path.stat().st_size
                except FileNotFoundError:
                    pass
            used[directory] = total
        return dict(used, total=sum(used.values()))

    def full(self, label, samples, concurrency):
        request_id = "index-" + label
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            build = pool.submit(self.invoke, ["index", "build", "--full", "--timeout", str(INDEX_TIMEOUT),
                                             "--request-id", request_id], request_id)
            def sample_disk():
                peak = self.graph_bytes()
                while not build.done():
                    time.sleep(.15)
                    current = self.graph_bytes()
                    if current["total"] > peak["total"]:
                        peak = current
                return peak

            disk = pool.submit(sample_disk)
            with contextlib.closing(sqlite3.connect(
                    (self.home / "catalog.db").as_uri() + "?mode=ro", uri=True, isolation_level=None)) as db:
                task = None
                while not build.done():
                    task = db.execute("SELECT id FROM tasks WHERE request_id=?",
                                      (request_id,)).fetchone()
                    if task:
                        break
                    time.sleep(.005)
                if not task:
                    build.result()
                    raise RuntimeError(f"{request_id}: missed index start")
            self.cohort(label, samples, concurrency)
            # Keep a bounded stream of short probes through the natural publication window.
            probes = []
            with concurrent.futures.ThreadPoolExecutor(max_workers=2) as clients:
                for i in range(0, SAMPLES, 2):
                    if build.done():
                        break
                    jobs = [clients.submit(self.sample, "publish-" + label, n) for n in (i, i + 1)]
                    probes.extend(job.result() for job in jobs)
            published, timing = build.result()
        if published["status"]["publication"] != "published" or published["context"]["revision"] == self.revision:
            raise RuntimeError(f"{request_id}: no new revision published")
        cohort = self.report["cohorts"][label]
        cohort["sampled_peak_database_bytes"] = disk.result()
        requests = [*cohort["samples"], *probes]
        traces = self.traces({timing["trace_id"], *(row["trace_id"] for row in requests)})
        phases = [e for e in traces if e.get("task_id") == task[0] and e["event"] == "phase"]
        capture = next((e["start_ns"] for e in phases if e["phase"] == "capture"), None)
        publication_event = next((e for e in traces if e.get("task_id") == task[0]
                                  and e["event"] == "publication" and e["data"]["published"]), None)
        if not capture or not publication_event or not publication_event["data"]["commit_ns"]:
            raise RuntimeError(f"{request_id}: incomplete index timing")
        publication = publication_event["data"]
        self.attach_diagnostics(requests, traces)
        released = publication["released_ns"]
        started = publication_event["start_ns"]
        if any(row["updating"] and (row["start_ns"] > released or row["end_ns"] < started)
               for row in requests):
            raise RuntimeError(f"{request_id}: graph unavailable outside the commit window")
        overlapping = [i for i, row in enumerate(cohort["samples"])
                       if not row["updating"] and capture <= row["start_ns"] and row["end_ns"] <= started]
        cas_pins = [row for row in requests if any(
            e.get("phase") in ("coord_wait", "coord_hold")
            and e["start_ns"] <= publication["released_ns"] and e["end_ns"] >= publication["acquired_ns"]
            for e in row["diagnostics"]["phases"])]
        if any(cohort["samples"][i]["revision"] != self.revision for i in overlapping):
            raise RuntimeError("an overlapping request escaped the pre-publication head")
        self.revision = published["context"]["revision"]
        cohort.update(index=dict(timing, task_id=task[0], phases=phases, publication=publication),
                      fully_overlapped=dict(count=len(overlapping),
                                            **percentiles([cohort["samples"][i] for i in overlapping])),
                      overlap_indices=overlapping, publication_probes=probes, cas_pin_samples=cas_pins,
                      cas_pin_evidence="observed" if cas_pins else "insufficient")

    def heavy(self):
        rows = []

        def load():
            while not finished.done() and len(rows) < SAMPLES:
                label = f"wide-{len(rows)}"
                value, timing = self.invoke(["search", "code", "stock",
                                             "--limit", "1600", "--max-bytes", "1048576",
                                             "--request-id", label], label)
                if not value["data"]["records"]:
                    raise RuntimeError("wide query returned no records")
                rows.append(dict(timing, count=len(value["data"]["records"]), delivery=value["delivery"],
                                 code=(value["error"] or {"code":"OK"})["code"]))

        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            finished = pool.submit(self.cohort, "heavy_short", SAMPLES, 2)
            load_future = pool.submit(load)
            finished.result()
            load_future.result()
        cohort = self.report["cohorts"]["heavy_short"]
        cohort["wide"] = rows
        cohort["overlap_count"] = sum(any(w["start_ns"] < row["end_ns"]
                                          and w["end_ns"] > row["start_ns"] for w in rows)
                                      for row in cohort["samples"])

    def run_matrix(self, prepare):
        args = ["index", "build", "--full", "--timeout", str(INDEX_TIMEOUT)]
        if prepare:
            args.append("--prepare")
        first, _ = self.invoke(args, "index-setup")
        if first["status"]["publication"] != "published":
            raise RuntimeError("fixture did not publish")
        self.revision = self.report["revision"] = first["context"]["revision"]
        self.report["selector_policy"] = "active_head"
        self.report["fixture"] = fixture_identity(self.project)
        graph = active_graph(self.home, self.revision)
        with contextlib.closing(sqlite3.connect(graph.as_uri() + "?mode=ro&immutable=1", uri=True)) as db:
            inventory = dict(db.execute("SELECT language, COUNT(*) FROM call_sites GROUP BY language"))
        self.report["call_sites"] = inventory
        if any(inventory.get(lang) != self.size * 2 for lang in self.backends):
            raise RuntimeError(f"call-site inventory differs from fixture: {inventory}")

        def declaration(name):
            value, _ = self.invoke(["resolve", name, "--unique"],
                                   f"setup-{name}")
            record, = value["data"]["records"]
            return record

        for lang in self.backends:
            record = declaration(f"{lang}_stock_0")
            self.targets[lang] = (record["id"], record["owner"]["world"])
            for operation in OPERATIONS[1:]:
                value, _ = self.invoke(self.short_arguments(operation, *self.targets[lang]),
                                       f"setup-{lang}-{operation}")
                if len(value["data"]["records"]) != (2 if operation == "call-sites" else 1):
                    raise RuntimeError(f"unexpected {lang} {operation} fixture results")
        if "typescript" in self.backends:
            self.large = []
            for name in ("latency_head", "latency_tail"):
                record = declaration(name)
                if record.get("span") is not None:
                    raise RuntimeError("large TS fixture must exercise line/column conversion")
                self.large.append((record["id"], record["owner"]["world"]))

        self.cohort("idle", SAMPLES, 2)
        self.full("full", SAMPLES, 2)
        self.cohort("batch_idle", BATCH_SAMPLES, 1)
        self.full("batch_full", BATCH_SAMPLES, 1)
        self.heavy()
        if "typescript" in self.backends:
            self.cohort("large", SAMPLES, 2)
        self.report["result_hashes"] = self.hashes
        rows = [row for cohort in self.report["cohorts"].values() for row in cohort["samples"]]
        traces = self.traces({row["trace_id"] for row in rows})
        self.attach_diagnostics(rows, traces)
        self.gate()

    def gate(self):
        idle, full = (self.report["cohorts"][label] for label in ("idle", "full"))
        positions = {op: [] for op in OPERATIONS}
        for i in full["overlap_indices"]:
            positions[full["samples"][i]["operation"]].append(i)
        counts = {op: len(indices) for op, indices in positions.items()}
        if min(counts.values()) < 25:
            self.report["gate"] = dict(status="insufficient_overlap", counts=counts)
            return
        matched = [i for indices in positions.values() for i in indices[:25]]
        idle_p95 = percentiles([idle["samples"][i] for i in matched])["p95"]
        full_p95 = percentiles([full["samples"][i] for i in matched])["p95"]
        ratio = full_p95 / idle_p95
        self.report["gate"] = dict(status="passed" if ratio <= 1.20 else "over_limit", counts=counts,
                                   idle_p95=idle_p95, full_p95=full_p95, ratio=ratio)


def fixture_identity(project):
    return identities(sorted(p for p in project.rglob("*")
                             if p.is_file() and ".git" not in p.relative_to(project).parts))


def run_matrix(args):
    output, fixtures = args.evidence.resolve(), args.matrix.resolve()
    output.mkdir(parents=True)
    report = dict(status="failed", groups={}, machine=list(platform.uname()),
                  workload=dict(size=SIZE, short=SAMPLES, batch=BATCH_SAMPLES,
                                operations=list(OPERATIONS), index_deadline=INDEX_TIMEOUT))
    try:
        sdk = args.sdk.resolve(strict=True)
        jdk = Path(subprocess.check_output(
            [sys.executable, ROOT / "scripts/resolve-sdkman-java.py", "17"], text=True).strip())
        java_sdk = ROOT / "target/lib/java"
        native_manifests = [p for p in (java_sdk / "native").glob("*.json")
                            if re.search(r'"gc"\s*:\s*"G1"', p.read_text())]
        if not native_manifests:
            raise RuntimeError("installed Java Native/G1 SDK evidence missing")
        if not args.baseline:
            fixtures.mkdir(parents=True)
        prior = json.loads(args.baseline.read_text()) if args.baseline else None
        artifact_paths = [BIN / f"codeana-{name}" for name in ("cli", "daemon", *(b+"-worker" for b in BACKENDS))]
        dependencies = [p for root in (sdk, java_sdk, jdk)
                        for p in root.rglob("*") if p.is_file()]
        report["dependencies"] = identities(sorted(dependencies))
        report["artifacts"] = identities(artifact_paths)
        if prior and any(report[k] != prior[k] for k in ("machine", "workload", "dependencies")):
            raise RuntimeError("baseline inputs differ")
        if prior:
            changes = {str(path): {"baseline": prior["artifacts"][str(path)],
                                  "candidate": report["artifacts"][str(path)]}
                       for path in artifact_paths[2:]
                       if report["artifacts"][str(path)] != prior["artifacts"][str(path)]}
            if changes and not args.allow_worker_host_changes:
                raise RuntimeError("worker binaries differ from baseline")
            if changes:
                report["worker_host_changes"] = changes
        for backends in [(b,) for b in BACKENDS[:3]] + [BACKENDS]:
            label = backends[0] if len(backends) == 1 else "mixed"
            scope = dict(status="failed", cohorts={})
            report["groups"][label] = scope
            folder = output / label
            folder.mkdir()
            size = SIZE // len(backends)
            project = fixtures / label
            trial = MatrixTrial(folder, sdk, scope, project, jdk, backends, size)
            try:
                if prior:
                    if fixture_identity(project) != prior["groups"][label].get("fixture"):
                        raise RuntimeError("fixture differs from baseline")
                    baseline_config = args.baseline.parent / label / "home/config.toml"
                    if baseline_config.read_bytes() != (trial.home / "config.toml").read_bytes():
                        raise RuntimeError("user limits differ from baseline")
                else:
                    fixture(project, backends, size)
                trial.run_matrix(prepare=not prior)
                if args.allow_worker_host_changes:
                    direct = [row for cohort in scope["cohorts"].values() for row in cohort["samples"]
                              if row["operation"] != "query-batch"]
                    confirmed = [row for row in direct
                                 if row["diagnostics"]["terminal"]["data"]["result"].get("transport") == "direct"
                                 and all(e.get("phase") != "persist_events" for e in row["diagnostics"]["phases"])]
                    scope["direct_gate"] = {"confirmed": len(confirmed), "queries": len(direct)}
                    if len(direct) != len(confirmed):
                        raise RuntimeError("foreground query waited on task persistence")
                    reported = {event["data"]["backend"] for event in daemon_records(trial.home)
                                if event["event"] == "worker_report" and event["data"]["stage"] == "RESULT"
                                and event.get("task_id") and event["data"].get("attempt")}
                    scope["reporting_backends"] = sorted(reported)
                    if not set(backends).issubset(reported):
                        raise RuntimeError("missing worker gRPC result telemetry")
                if fixture_identity(project) != scope["fixture"]:
                    raise RuntimeError("fixture changed during measurement")
                if prior:
                    before = prior["groups"][label].get("result_hashes")
                    if scope["result_hashes"] != before:
                        raise RuntimeError("public results differ from baseline")
                    if "large" in scope["cohorts"]:
                        rows = scope["cohorts"]["large"]["samples"]
                        good = sum(all(row["diagnostics"]["source"].get(key) == 1
                                       for key in ("reads", "hashes", "positions")) for row in rows)
                        scope["source_gate"] = dict(passed=good == len(rows), matched=good, samples=len(rows))
                        if good != len(rows):
                            raise RuntimeError("large source read, hash or position count exceeded one")
                scope["status"] = scope["gate"]["status"]
            except Exception as error:
                scope["failure"] = str(error)
            finally:
                try:
                    trial.stop()
                except RuntimeError as error:
                    scope.update(status="failed", stop_error=str(error))
                print(label, scope["status"], scope.get("failure", ""), flush=True)
                atomic_json(output / "receipt.json", report)
        if (identities(artifact_paths) != report["artifacts"]
                or identities(sorted(dependencies)) != report["dependencies"]):
            raise RuntimeError("artifact drift during measurement")
        report["status"] = "passed" if all(g["status"] == "passed" for g in report["groups"].values()) else "failed"
        return 0 if report["status"] == "passed" else 1
    except Exception as error:
        report["failure"] = str(error)
        raise
    finally:
        atomic_json(output / "receipt.json", report)
