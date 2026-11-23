"""Read the versioned diagnostic stream without interpreting rendered messages."""

import json
from pathlib import Path

SCHEMA_VERSION = 1
ID_FIELDS = ("trace_id", "request_id", "task_id", "operation", "generation",
             "project", "revision", "world", "branch", "phase")
WITH_DATA = {"connection_pool", "request_end", "source_metrics", "diagnostic_loss",
             "worker_attempt", "daemon_start", "client_end", "branch_end", "graph_scan_metrics",
             "worker_report", "worker_diagnostic_loss"}


def natural(value):
    return type(value) is int and value >= 0


def validate(event):
    if not isinstance(event, dict) or event.get("schema_version") != SCHEMA_VERSION:
        raise ValueError("unsupported diagnostic record")
    if not isinstance(event.get("event"), str) or event.get("component") not in ("cli", "daemon"):
        raise ValueError("invalid diagnostic record")
    if not natural(event.get("utc_ms")) or any(not natural(event[key])
            for key in ("start_ns", "end_ns", "elapsed_us", "cpu_ns") if event.get(key) is not None):
        raise ValueError("invalid diagnostic time")
    if any(not isinstance(event[key], str) for key in ID_FIELDS if event.get(key) is not None):
        raise ValueError("invalid diagnostic identifier")
    kind, data = event["event"], event.get("data", {})
    if not isinstance(data, dict) or (kind in WITH_DATA and "data" not in event):
        raise ValueError("invalid diagnostic data")
    if kind == "request_end":
        if not all(event.get(field) for field in ("generation", "trace_id", "operation")):
            raise ValueError("missing request identity")
        if data.get("result") is not None and not isinstance(data["result"], dict):
            raise ValueError("invalid request result")
    if kind == "source_metrics" and not all(natural(value) for value in data.values()):
        raise ValueError("invalid source counter")
    if kind == "graph_scan_metrics" and (not natural(data.get("vm_steps"))
            or (data.get("cache_misses") is not None and not natural(data["cache_misses"]))):
        raise ValueError("invalid SQLite counter")
    if kind == "worker_diagnostic_loss" and data.get("dropped") is not None and not natural(data["dropped"]):
        raise ValueError("invalid worker loss counter")
    if kind == "diagnostic_loss" and not natural(data.get("dropped")):
        raise ValueError("invalid diagnostic loss counter")
    if kind == "worker_attempt" and data.get("peak_rss_bytes") is not None and not natural(data["peak_rss_bytes"]):
        raise ValueError("invalid peak memory")
    if kind == "index_refresh_skipped" and not isinstance(data.get("reason"), str):
        raise ValueError("invalid refresh skip reason")
    for field in ("outcome", "action", "backend", "code"):
        if data.get(field) is not None and not isinstance(data[field], str):
            raise ValueError("invalid diagnostic classification")


def daemon_segments(home):
    root = Path(home) / "logs"
    names = ["daemon.jsonl.3", "daemon.jsonl.2", "daemon.jsonl.1", "daemon.jsonl"]
    return [root / name for name in names if (root / name).is_file()]


def records(path, *, problem):
    with Path(path).open("rb") as stream:
        for ordinal, line in enumerate(stream, 1):
            # A captured CLI stderr may also contain a user-facing error.
            if not line.lstrip().startswith(b"{"):
                continue
            try:
                if not line.endswith(b"\n"):
                    raise ValueError("unterminated diagnostic record")
                event = json.loads(line)
                validate(event)
            except (UnicodeError, RecursionError, ValueError) as exc:
                problem(path, ordinal, str(exc))
            else:
                yield event, {"file": str(path), "line": ordinal}


def daemon_records(home):
    def ignore(*args):
        # Live readers can catch the final append or a rotation in progress.
        pass

    for path in daemon_segments(home):
        try:
            for event, _ in records(path, problem=ignore):
                yield event
        except FileNotFoundError:
            continue
