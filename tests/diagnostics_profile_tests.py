#!/usr/bin/env python3
"""The offline outline correlates raw records and reports gaps in the evidence."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/summarize-diagnostics.py"
AT = 1_700_000_000_000


def record(event, **fields):
    return dict(schema_version=1, component="daemon", generation="daemon-1", event=event,
                utc_ms=AT, start_ns=100, end_ns=200, elapsed_us=10, **fields)


def write(path, events):
    path.write_text("".join(json.dumps(event) + "\n" for event in events))


class DiagnosticsProfileTests(unittest.TestCase):
    def summarize(self, *paths):
        run = subprocess.run([sys.executable, SCRIPT, *paths], text=True,
                             capture_output=True, timeout=5)
        self.assertEqual(run.returncode, 0, run.stderr)
        return json.loads(run.stdout)

    def test_correlation_across_rotated_daemon_and_client_logs(self):
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            logs = home / "logs"
            logs.mkdir()
            cli = home / "cli.jsonl"
            query = dict(trace_id="request-1", operation="query-batch", revision="revision-1")
            write(logs / "daemon.jsonl.1", [
                record("daemon_start", data={"detailed": True}),
                record("request_start", **query),
                record("publication", operation="index", trace_id="index-1"),
            ])
            write(logs / "daemon.jsonl", [
                record("connection_pool", **query, data={"action": "hit"}),
                record("branch_end", **query, branch="resolve", data={"outcome": "ok"}),
                record("request_end", **query, data={"outcome": "ok", "result": {"partial": True}}),
                record("daemon_exit", data={"reason": "stop"}),
            ])
            client = record("client_end", **query, data={"exit_code": 0})
            client.update(component="cli", generation=None, elapsed_us=20)
            cli.write_text("human-readable progress\n" + json.dumps(client) + "\n")
            report = self.summarize(home, cli, "--operation", "query-batch",
                                    "--from", "2023-11-14T22:13:20+00:00",
                                    "--to", "2023-11-14T22:13:21+00:00")
        self.assertFalse(report["coverage"]["partial"])
        batch = report["operations"]["query-batch"]
        self.assertEqual(batch["cli_latency"]["p95_ms"], 0.02)
        self.assertEqual(batch["daemon_latency"]["p95_ms"], 0.01)
        self.assertEqual(batch["partial"], 1)
        self.assertEqual(batch["connections"]["hit_rate"], 1)
        self.assertEqual(batch["connections"]["sqlite_opens"], 0)
        slow, = report["slow_requests"]
        self.assertEqual(slow["slowest_branch"]["branch"], "resolve")
        self.assertEqual(slow["client"]["evidence"]["line"], 2)
        overlap, = slow["overlapping_background"]
        self.assertEqual(overlap["evidence"], {"file": str((logs / "daemon.jsonl.1").resolve()), "line": 3})

    def test_recovered_loss_invalid_line_and_missing_terminal_are_visible(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "daemon.jsonl"
            failed = dict(trace_id="failed-1", operation="calls")
            write(path, [record("daemon_start", data={"detailed": False}),
                         record("request_start", trace_id="hanging", operation="calls"),
                         record("request_end", **failed,
                                data={"outcome": "failed", "code": "FAILED", "result": None}),
                         record("diagnostic_loss", data={"dropped": 3})])
            with path.open("a") as stream:
                stream.write(json.dumps(record("source_metrics", data={"reads": "broken"})) + "\n")
                stream.write('{"schema_version":1')
            report = self.summarize(path)
        coverage = report["coverage"]
        self.assertTrue(coverage["partial"])
        self.assertEqual(coverage["missing_terminals"], 1)
        self.assertEqual(coverage["missing_client_timing"], 1)
        self.assertEqual(coverage["dropped_records"], 3)
        self.assertEqual([e["line"] for e in coverage["invalid_record_examples"]], [5, 6])
        self.assertEqual(coverage["instances_without_exit"], ["daemon-1"])
        self.assertEqual(report["requests"]["error_codes"], {"FAILED": 1})
        self.assertEqual(report["failed_requests"][0]["terminal"]["evidence"]["line"], 3)

    def test_lifecycle_retains_evidence_without_request_terminals(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "daemon.jsonl"
            write(path, [
                record("index_refresh_skipped", operation="index",
                       data={"worktree": "worktree-1", "reason": "read_pressure"}),
                record("index_refresh_skipped", operation="index",
                       data={"worktree": "worktree-2", "reason": "manual_active"}),
                record("task_deadline", operation="index", phase="retired_reader_wait"),
                record("query_execution", operation="query-batch", data={
                    "query_slots": 2, "short_running": 0, "bulk_running": 1}),
                record("cleanup_queue", data={"pending": 2, "oldest_seconds": 30}),
                record("cleanup_retry", data={"worktree": "worktree-1", "id": "revision-1"}),
                record("retention_budget", data={"kind": "report", "limit_bytes": 1024}),
                record("post_publication_interrupted", operation="index", revision="revision-2"),
            ])
            report = self.summarize(path)
            filtered = self.summarize(path, "--operation", "query-batch")
        self.assertEqual(report["requests"]["requests"], 0)
        result = report["lifecycle"]
        self.assertEqual(result["deadlines"]["phases"], {"retired_reader_wait": 1})
        self.assertEqual(result["query_slots"]["max_bulk_running"], 1)
        self.assertEqual(result["query_slots"]["queue_latency"]["p95_ms"], 0.01)
        self.assertEqual(result["cleanup"]["max_pending"], 2)
        self.assertEqual(result["cleanup"]["max_pending_seconds"], 30)
        latest = result["refresh"]["worktrees"]["worktree-2"]["latest"]
        self.assertEqual(latest["evidence"]["line"], 2)
        self.assertEqual(result["refresh"]["worktrees"]["worktree-1"]["skips"], {"read_pressure": 1})
        self.assertEqual(result["post_publication"]["evidence"][0]["revision"], "revision-2")
        self.assertEqual(result["retention"]["evidence"][0]["evidence"]["line"], 7)
        self.assertEqual(filtered["lifecycle"]["refresh"]["worktrees"], {})
        self.assertEqual(filtered["lifecycle"]["cleanup"]["max_pending"], 2)


if __name__ == "__main__":
    unittest.main()
