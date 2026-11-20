---
name: code-ana
description: Use code-ana to inspect declarations, callers, and source evidence in a local indexed worktree, including when edits can make results stale.
---

# code-ana

Use `resolve` to establish the exact symbol and `calls` or `call-sites` to inspect the published graph. A batch binds one revision for all branches.

When a query reports `stale`, or you just edited related files, read those files and use `rg` or `search-text` to check the current worktree. An omitted flag means the daemon has no confirmed stale signal. A negative result from a stale graph only describes the indexed version.

Refresh with `index` when you need the current semantic relationships. Use named analysis snapshots and `diff` when comparing two Git refs.

If refresh reports `BUILD_INPUT_REQUIRED`, check the task message for the failing input. A standalone input manifest may need to be exported again before indexing.
