#!/usr/bin/env python3
"""Summarize captured daemon diagnostics and retain source locations for each finding."""

import argparse
from collections import Counter, defaultdict
from datetime import datetime, timezone
import json
from math import ceil
from pathlib import Path

from diagnostic_log import daemon_segments, records

BACKGROUND = {"awaiting_capture", "capture", "queued_for_analysis", "preparing_workers",
              "analyzing", "candidate", "publication"}
ACTIVITY = {"gc", "publication", "worker_attempt", "worker_report", "stream_metrics", "index_timings"}
QUEUE_EVENTS = {"query_admission", "query_execution"}
REFRESH_EVENTS = {"index_refresh_submitted", "index_refresh_skipped",
                  "index_refresh_failed", "index_refresh_unchanged"}
CLEANUP_EVENTS = {"cleanup_queue", "cleanup_complete", "cleanup_retry", "blob_sweep",
                  "index_reclaim_failed", "blob_sweep_failed", "recovery_cleanup_failed"}
RETENTION_EVENTS = {"retention", "retention_budget", "task_replay_budget", "retention_failed"}
RANKS = (50, 95, 99)
TOP = 10


def utc(value):
    try:
        parsed = datetime.fromisoformat(value)
    except ValueError as error:
        raise argparse.ArgumentTypeError("expected an ISO 8601 time with a timezone") from error
    if parsed.tzinfo is None:
        raise argparse.ArgumentTypeError("expected an explicit timezone")
    return int(parsed.astimezone(timezone.utc).timestamp() * 1000)


def paths(inputs):
    for path in inputs:
        if path.is_file():
            yield path
        elif path.is_dir():
            if (path / "logs").is_dir():
                candidates = daemon_segments(path)
            else:
                candidates = [path / name for name in
                              ("daemon.jsonl.3", "daemon.jsonl.2", "daemon.jsonl.1", "daemon.jsonl")]
                candidates = [item for item in candidates if item.is_file()]
            if (path / "cli.jsonl").is_file():
                candidates.append(path / "cli.jsonl")
            if not candidates:
                raise ValueError(f"no diagnostic files in {path}")
            yield from candidates
        else:
            raise ValueError(f"unreadable log path {path}")


def read(inputs):
    events, issues = [], []

    def problem(path, line, error):
        issues.append({"file": str(path), "line": line, "error": error})

    for path in dict.fromkeys(p.resolve() for p in paths(inputs)):
        for event, location in records(path, problem=problem):
            events.append(dict(event, evidence=location))
    return events, issues


def timed(event):
    start, end, elapsed = (event.get(field) for field in ("start_ns", "end_ns", "elapsed_us"))
    return (isinstance(start, int) and isinstance(end, int) and isinstance(elapsed, int)
            and 0 <= start <= end and elapsed >= 0)


def percentiles(samples):
    values = sorted(samples)
    result = {"samples": len(values)}
    if values:
        result.update({f"p{p}_ms": values[ceil(len(values) * p / 100) - 1] / 1000 for p in RANKS})
    return result


def identity(event):
    # Submissions and observations can reuse a request ID or reference an older task.
    return (event.get("generation"), event.get("trace_id"), event.get("task_id"))


def point(event):
    fields = ("event", "phase", "operation", "branch", "generation", "pid", "utc_ms", "trace_id", "request_id",
              "task_id", "project", "revision", "world", "elapsed_us", "cpu_ns", "start_ns",
              "end_ns", "data", "evidence")
    return {field: event[field] for field in fields if field in event}


def connection_counts(events):
    counts = Counter(e["data"].get("action") for e in events if e["event"] == "connection_pool")
    counts.pop(None, None)
    checkouts = counts["hit"] + counts["miss"]
    return {"actions": dict(counts), "hit_rate": counts["hit"] / checkouts if checkouts else None,
            "sqlite_opens": sum(e.get("phase") == "sqlite_open" for e in events)}


def lifecycle_summary(events):
    by_name = defaultdict(list)
    refresh = defaultdict(list)
    for event in events:
        name = event["event"]
        by_name[name].append(event)
        if name in REFRESH_EVENTS:
            data = event.get("data", {})
            worktree = data.get("worktree")
            if isinstance(worktree, str):
                refresh[worktree].append(event)

    def examples(names):
        rows = [event for name in names for event in by_name[name]]
        rows.sort(key=lambda e: e["utc_ms"], reverse=True)
        return {"counts": {name: len(by_name[name]) for name in sorted(names) if by_name[name]},
                "evidence": [point(e) for e in rows[:TOP]]}

    def max_counter(rows, field):
        return max((value for e in rows if type(value := e.get("data", {}).get(field)) is int),
                   default=None)

    execution = by_name["query_execution"]
    deadlines = by_name["task_deadline"]
    return {
        "query_slots": dict(examples(QUEUE_EVENTS),
                            queue_latency=percentiles(e["elapsed_us"] for e in execution if timed(e)),
                            max_short_running=max_counter(execution, "short_running"),
                            max_bulk_running=max_counter(execution, "bulk_running")),
        "deadlines": dict(examples({"task_deadline"}),
                          phases=dict(Counter(e.get("phase") or "unknown" for e in deadlines))),
        "post_publication": examples({"post_publication_interrupted"}),
        "refresh": dict(examples(REFRESH_EVENTS), worktrees={
            key: {"counts": dict(Counter(e["event"] for e in rows)),
                  "skips": dict(Counter(e.get("data", {}).get("reason", "unknown") for e in rows
                                        if e["event"] == "index_refresh_skipped")),
                  "latest": point(max(rows, key=lambda e: e["utc_ms"]))}
            for key, rows in sorted(refresh.items())
        }),
        "cleanup": dict(examples(CLEANUP_EVENTS),
                        max_pending=max_counter(by_name["cleanup_queue"], "pending"),
                        max_pending_seconds=max_counter(by_name["cleanup_queue"], "oldest_seconds")),
        "retention": examples(RETENTION_EVENTS),
    }


def request_detail(terminal, related, cli, cli_phases, background):
    phases = [e for e in related if e["event"] == "phase" and timed(e)]
    branches = [e for e in related if e["event"] == "branch_end" and timed(e)]
    overlap = []
    if timed(terminal):
        overlap = [e for e in background if e.get("generation") == terminal.get("generation")
                   and e.get("trace_id") != terminal.get("trace_id")
                   and e["start_ns"] < terminal["end_ns"] and e["end_ns"] > terminal["start_ns"]]
    wait_fields = {"coord_wait", "coord_hold", "catalog_open", "revision_catalog", "revision_decode",
                   "pool_wait", "sqlite_open", "sqlite_validate", "reader_init", "reader_metadata",
                   "graph_scan"}
    waits = {}
    for name in sorted(wait_fields & {e.get("phase") for e in phases}):
        matching = [e for e in phases if e.get("phase") == name]
        waits[name] = dict(percentiles(e["elapsed_us"] for e in matching),
                           longest=point(max(matching, key=lambda e: e["elapsed_us"])))
    counters = Counter()
    scans = [e for e in related if e["event"] == "graph_scan_metrics"]
    calibrated = [e["data"] for e in scans if e["data"].get("complete")]
    misses = [record["cache_misses"] for record in calibrated
              if isinstance(record.get("cache_misses"), int)]
    for event in related:
        if event["event"] == "source_metrics":
            counters.update(event["data"])
    return {
        "terminal": point(terminal),
        "client": point(cli) if cli else None,
        "client_phases": [point(e) for e in cli_phases],
        "observations": [point(e) for e in related if e["event"] == "observation_end"],
        "activity": [point(e) for e in related if e["event"] in ACTIVITY | QUEUE_EVENTS
                     or e["event"] in {"task_deadline", "post_publication_interrupted"}][:20],
        "slowest_phase": point(max(phases, key=lambda e: e["elapsed_us"])) if phases else None,
        "slowest_branch": point(max(branches, key=lambda e: e["elapsed_us"])) if branches else None,
        "branches": [point(e) for e in sorted(branches, key=lambda e: e["start_ns"])],
        "branch_failures": [point(e) for e in branches if e["data"].get("outcome") != "ok"],
        "storage_phases": waits,
        "connections": connection_counts(related),
        "source": dict(counters),
        "sqlite_work": {"scans": len(scans), "complete_scans": len(calibrated),
                        "vm_steps": sum(record.get("vm_steps", 0) for record in calibrated),
                        "cache_miss_samples": len(misses), "cache_misses": sum(misses) if misses else None,
                        "evidence": [e["evidence"] for e in scans[:TOP]]},
        "overlap_count": len(overlap),
        "overlapping_background": [point(e) for e in overlap[:20]],
    }


def summarize(events, issues, since=None, until=None, operation=None):
    def in_window(event):
        at = event.get("utc_ms")
        return isinstance(at, int) and (since is None or at >= since) and (until is None or at < until)

    def requested(event):
        return in_window(event) and (not operation or event.get("operation") == operation)

    related, client_phases, groups = defaultdict(list), defaultdict(list), defaultdict(list)
    clients = {}
    background, starts, ends, instances = [], {}, {}, {}
    attempts = []
    rejected = []
    lifecycle = []
    lifecycle_events = QUEUE_EVENTS | REFRESH_EVENTS | CLEANUP_EVENTS | RETENTION_EVENTS | {
        "task_deadline", "post_publication_interrupted"}
    for event in events:
        name = event["event"]
        if name == "client_end":
            clients[event.get("trace_id")] = event
        if name == "phase" and event["component"] == "cli":
            client_phases[event.get("trace_id")].append(event)
        if event["component"] == "daemon" and event.get("trace_id"):
            related[(event.get("generation"), event["trace_id"])].append(event)
        if name == "daemon_start":
            instances[event.get("generation")] = {"start": event, "exit": None}
        elif name == "daemon_exit":
            instances.setdefault(event.get("generation"), {"start": None, "exit": None})["exit"] = event
        if name == "request_start":
            starts[identity(event)] = event
        elif name == "request_end":
            ends[identity(event)] = event
        if timed(event) and (name in ("gc", "publication", "worker_attempt")
                             or (name == "phase" and event.get("phase") in BACKGROUND)):
            background.append(event)
        if name == "worker_attempt" and in_window(event):
            attempts.append(event)
        if name in ("rpc_rejected", "rpc_error") and requested(event):
            rejected.append(event)
        if name in lifecycle_events and in_window(event) and (not event.get("operation") or requested(event)):
            lifecycle.append(event)

    selected = [event for event in ends.values() if requested(event)]
    selected_keys = {(event.get("generation"), event.get("trace_id")) for event in selected}
    rejected = [e for e in rejected if (e.get("generation"), e.get("trace_id")) not in selected_keys]
    for event in selected:
        groups[event.get("operation", "unknown")].append(event)

    def group_summary(rows):
        successful = [e for e in rows if e["data"].get("outcome") == "ok" and timed(e)]
        client_times = [clients[e["trace_id"]]["elapsed_us"] for e in successful
                        if e["trace_id"] in clients and timed(clients[e["trace_id"]])
                        and clients[e["trace_id"]]["data"].get("exit_code") == 0]
        local_events = [event for e in rows for event in related[(e["generation"], e["trace_id"])]]
        return {
            "requests": len(rows),
            "outcomes": dict(Counter(e["data"].get("outcome") or "unknown" for e in rows)),
            "error_codes": dict(Counter(e["data"].get("code") or "unknown" for e in rows
                                        if e["data"].get("outcome") != "ok")),
            "partial": sum((e["data"].get("result") or {}).get("partial") is True for e in rows),
            "daemon_latency": percentiles(e["elapsed_us"] for e in successful),
            "cli_latency": percentiles(client_times),
            "connections": connection_counts(local_events),
        }

    workers = defaultdict(list)
    for attempt in attempts:
        workers[attempt["data"].get("backend") or "unknown"].append(attempt)
    observed = [e for key, e in starts.items() if key not in ends and requested(e)]
    lost = [e for e in events if e["event"] in {"diagnostic_loss", "worker_diagnostic_loss",
                                              "worker_diagnostic_unavailable"} and in_window(e)]
    observed_generations = {e.get("generation") for e in events if e["component"] == "daemon"}
    incomplete_capture = any(
        generation not in instances or instances[generation]["start"] is None
        or not instances[generation]["start"]["data"].get("detailed")
        for generation in observed_generations
    )
    untimed = sum(not timed(event) for event in selected)
    slow = sorted((e for e in selected if timed(e)), key=lambda e: e["elapsed_us"], reverse=True)[:TOP]
    failures = [e for e in selected if e["data"].get("outcome") != "ok"
                or (e["data"].get("result") or {}).get("failed_branches", 0)]

    def detail(event):
        trace = event["trace_id"]
        return request_detail(event, related[(event["generation"], trace)],
                              clients.get(trace), client_phases[trace], background)

    return {
        "schema_version": 1,
        "filter": {"from_utc_ms": since, "to_utc_ms_exclusive": until, "operation": operation},
        "coverage": {
            "partial": bool(issues or observed or lost or incomplete_capture or untimed),
            "missing_terminals": len(observed),
            "missing_terminal_examples": [point(e) for e in observed[:TOP]],
            "missing_client_timing": sum(e.get("trace_id") not in clients for e in selected),
            "invalid_request_timing": untimed,
            "loss_records": [point(e) for e in lost[:TOP]],
            "dropped_records": sum(e.get("data", {}).get("dropped") or 0 for e in lost),
            "partial_or_summary_only_instances": incomplete_capture,
            "invalid_records": len(issues),
            "invalid_record_examples": issues[:TOP],
            "instances_without_exit": sorted(gen for gen in observed_generations if gen and
                                            not instances.get(gen, {}).get("exit")),
        },
        "requests": group_summary(selected),
        "failed_requests": [detail(e) for e in failures[:TOP]],
        "rejected": {"count": len(rejected), "examples": [point(e) for e in rejected[:TOP]]},
        "operations": {op: group_summary(rows) for op, rows in sorted(groups.items())},
        "projects": dict(Counter(e.get("project") or "unspecified" for e in selected)),
        "revisions": dict(Counter(e.get("revision") or "unspecified" for e in selected)),
        "worlds": dict(Counter(e.get("world") or "unspecified" for e in selected)),
        "slow_requests": [detail(e) for e in slow],
        "lifecycle": lifecycle_summary(lifecycle),
        "workers": {
            backend: {
                "attempts": len(rows),
                "outcomes": dict(Counter(e["data"].get("outcome") or "unknown" for e in rows)),
                "attempt_latency": percentiles(e["elapsed_us"] for e in rows if timed(e)),
                "peak_process_group_rss_bytes": max(
                    (e["data"]["peak_rss_bytes"] for e in rows if e["data"].get("peak_rss_bytes")), default=None),
                "physical_io_samples": sum(e["data"].get("physical_io_bytes") is not None for e in rows),
                "os_schedule_samples": sum(e["data"].get("os_schedule_wait_ns") is not None for e in rows),
                "examples": [point(e) for e in rows[:TOP]],
            } for backend, rows in sorted(workers.items())
        },
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("logs", nargs="+", type=Path, help="application homes, log directories, or captured log files")
    parser.add_argument("--from", dest="since", type=utc, help="inclusive UTC lower bound")
    parser.add_argument("--to", dest="until", type=utc, help="exclusive UTC upper bound")
    parser.add_argument("--operation")
    args = parser.parse_args()
    if args.since is not None and args.until is not None and args.since >= args.until:
        parser.error("--from must precede --to")
    try:
        events, issues = read(args.logs)
    except (OSError, ValueError) as error:
        parser.error(str(error))
    if not events:
        parser.error("no diagnostic records in the supported format")
    print(json.dumps(summarize(events, issues, args.since, args.until, args.operation),
                     ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
