---
name: code-ana
description: Use code-ana to inspect declarations, callers, and source evidence in a local indexed worktree, including when edits can make results stale.
---

# code-ana

Use `resolve` to establish the exact symbol and `calls` or `call-sites` to inspect the published graph. Keep the response `revision` when combining evidence. Use `query-batch` for independent reads and `pipeline` for dependent reads within one revision. Across commands, pass `--revision` or set `revision` in a batch plan. Repeat the dependent sequence if you receive `REVISION_CHANGED`.

For `codeana-cli pipeline query.txt`, put one typed query on each line. For example, put `resolve main --unique` on the first line and `source --from entity` on the second. Check each command's `Stage options` in its help. Pass scope, revision, trace target and page limits on the outer command. Use `codeana-cli pipeline --cursor CURSOR` to continue the frozen sequence, even after removing the file.

`stale` confirms that the workspace inputs differ from the queried revision. The change scope is unknown. An omitted flag means the daemon has no confirmed stale signal. A negative result from a stale graph only describes the indexed version.

| Goal | Evidence to check |
|---|---|
| Understand the current implementation | Read the full relevant declarations from the worktree. Use `rg` or `search-text` to locate them. |
| Find what may have changed | Even when `stale` is omitted, use `git status --short --untracked-files=all`, `git diff` and `git diff --cached` for candidates. Check untracked files, deletions and both paths of renames against project roots and scan rules. Check prepared inputs, including files outside Git. |
| Verify current callers, references or implementations | Wait for your own `index` task to return `published` or `unchanged`, then requery with its revision as a guard. After `unchanged`, check that `stale` is omitted on that revision. The receipt covers the inputs captured by that task. Check files again after further edits. If refresh fails, limit claims to the revision actually read. |

Use `git diff` for source changes. Rebuild pinned Git commits with `index --full` in separate detached worktrees when semantic queries are needed. Retry graph reads after `INDEX_UPDATING`. If a refresh exits with an error and reports `publication=published`, use its revision to verify what committed. Check the task code for the interrupted step. If a frozen cursor expires, start a new query and check its revision before combining results.

If refresh reports `BUILD_INPUT_REQUIRED`, check the task message for the failing input. A standalone input manifest may need to be exported again before indexing.

When a single call relation exceeds the output budget, query `call-sites` for the individual occurrences. For a missing configured preparation manifest, `doctor` shows the path and the `index --prepare` action.
