---
name: code-ana
description: Use code-ana to inspect declarations, callers, and source evidence in a local indexed worktree, including when edits can make results stale.
---

# code-ana

Use `resolve` to establish the exact symbol and `calls` or `call-sites` to inspect the published graph. Keep the response `revision` when combining evidence. Use `query-batch` for independent reads and `pipeline` for dependent reads within one revision. Across commands, pass `--revision` and repeat the dependent sequence if you receive `REVISION_CHANGED`.

When a query reports `stale`, or you just edited related files, read those files and use `rg` or `search-text` to check the current worktree. An omitted flag means the daemon has no confirmed stale signal. A negative result from a stale graph only describes the indexed version.

Refresh with `index` when you need to verify a change you made. Wait for your own task to return `published` or `unchanged`, then use its revision in follow-up queries. The receipt covers the inputs captured by that task. Check files again after further edits. Use named analysis snapshots and `diff` when comparing two Git refs.

If a refresh exits with an error and reports `publication=published`, use its revision to verify what committed. Check the task code for the interrupted step. If a frozen cursor expires, start a new query and check its revision before combining results.

If refresh reports `BUILD_INPUT_REQUIRED`, check the task message for the failing input. A standalone input manifest may need to be exported again before indexing.
