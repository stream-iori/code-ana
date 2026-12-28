---
name: code-ana
description: Compare Git branches and inspect declarations, callers, references, and source evidence with code-ana, including when workspace edits can make the active graph stale.
---

# code-ana

## Compare branches

Start with `codeana-cli compare BEFORE AFTER`. It works from either worktree. For a pull request, resolve the merge base yourself and pass it as BEFORE. Keep the two returned commit SHAs in subsequent commands.

| Evidence in the response | What to do |
|---|---|
| File changes and declaration changes | Run `patch-argv` at `git-root` with the pinned SHAs. Append the file paths, with `git-prefix` when shown. Pass distinct before and after paths in that order. Add `--patch` for a bounded inline patch. Declaration changes come from syntax. |
| `graph: observed_current` | Cite the matched endpoint and `revision`. Check incoming calls from unchanged files and outgoing calls. The observations are bounded samples. |
| `declarations unavailable` or `limited` | Inspect `--detail` for the endpoint, reason and required component. Read the pinned Git patch. Missing evidence cannot establish that a declaration was added, removed or unchanged. |
| `file-evidence-omitted` | Check each file's evidence status. Use `compare BEFORE_SHA AFTER_SHA --path PATH` for a single file. Add `--revision REV` to guard its graph evidence and raise the byte limit if needed. |
| One static call or reference may have changed | Run `codeana-cli compare --verify-ref REF` with the returned `verify-ref` in the same home and project. If the reference is unavailable or expired, use the printed coordinates with `codeana-cli compare BEFORE_SHA AFTER_SHA --verify REQUEST`. |
| `unknown` | Report the missing evidence. If the reason is `index_updating`, retry with the returned SHAs. If an anchor cannot be paired, supply the coordinates for both sides. |
| `cursor` is present | Run `codeana-cli compare --cursor CURSOR` from the same project. The cursor restores the original layout. Use `--detail` on a new comparison for expanded evidence. |

A request for a static call in an unchanged file can use one anchor. Coordinates start at 1 and columns count UTF-16 units. Add `module` or `world` if the position belongs to multiple analysis contexts. For a reference, use `"kind": "reference"`.

```json
{
  "kind": "call",
  "after": {"path": "src/p/ReviewCaller.java", "line": 2, "column": 39}
}
```

Use `same_target` or `target_changed` only when both selected bindings are verified. Name the static positions and each side's evidence. Check `reason` when an endpoint is unknown. For a full graph traversal of an older commit, rebuild that pinned commit in the designated active checkout and save the queries you need before moving to the next commit. One project has one active graph per home. Transfer it to another checkout explicitly with `index activate`.

## Query the active graph

Use concise text in daily work. Reserve JSON output for tests and explicit automation.

Set index ranges in `.code-ana/config.toml` before preparing inputs. Use `--scope MAIN`, `--module` and `--world` as query filters. Use `calls ID --direction in` to find callers. The default direction is out. Pass a site ID from `call-sites CALLER` to `dispatch SITE_ID`.

Use `resolve` to get a public ID, then `calls` or `call-sites SELECTOR` to inspect the published graph. Keep the response `revision` when combining evidence. Use `query batch PLAN.json` for independent reads and `query pipeline` for dependent reads within one revision. Expand `@n` from the current trace path, `@pN` from the current dispatch group, and `sites[n]` from the named batch branch. Use the full IDs in later commands. Default exit 0 can include failed or truncated branches. Check `partial`, each branch's result, evidence, delivery and next. Add `--strict` to exit 3 on a partial batch and keep the evidence. Refine at the same revision. Batch queries have no cursor. Across commands, pass `--revision` or set `revision` in a batch plan. Repeat the dependent sequence if you receive `REVISION_CHANGED`.

For `codeana-cli query pipeline query.txt`, put one typed query on each line. For example, use `resolve main --unique` followed by `source --from entity`. Use `--help` for stage options. `--from` selects a previous stage’s endpoint. For call-site text, put `calls main` and then `source --from site` on separate lines. After `call-sites main` write just `source`. Text search and overview have no navigable output. Pass scope, revision, and page limits on the outer command. Put `--target` on its trace line. Put `--source-mode archive` on a source or text-search line when reading archived bodies. Use `codeana-cli query pipeline --cursor CURSOR` to continue the frozen sequence.

Use `source SITE_ID --before 10 --after 5` for whole lines around a call or `source SITE_ID --owner` for the enclosing declaration. Each side accepts 0–100. Batch branches also support `dispatch`, `references` and these source options. For a pipeline ending in `dispatch` then `source --from target`, join each origin row to source chunks by `fragment` across all pages. Keep `input_rows`, `call_site`, `target` and any `reason` or `next`. Repeated fragments are delivered once.

Use `doctor --verify-inventory --verify-content` to check the published revision against the live project with an existing daemon. Treat `unverified` and incomplete checks as gaps. A `stale` result can also include unreadable inputs.

`source` defaults to worktree bytes verified against the index. `search text` defaults to a worktree capture. To read current text after an edit or before indexing, pass its project-relative path and line range to `source --path FILE --lines START:END`. The range is 1-based and inclusive. Use the reported source basis with the graph revision. To filter an overview by package, choose `--section packages` and pass `--package` or `--package-prefix`. If a stage was limited or skipped, follow the reported action before treating an empty result as evidence.

`stale` confirms that the workspace inputs differ from the queried revision. The change scope is unknown. An omitted flag means the daemon has no confirmed stale signal.

| Goal | Evidence to check |
|---|---|
| Understand the current implementation | Read the full relevant declarations from the worktree. Use `rg` or `search text` to locate them. |
| Find recent workspace edits | Use `git status --short --untracked-files=all`, `git diff`, and `git diff --cached`. Check untracked files, deletions, both paths of renames, and prepared inputs outside Git. |
| Verify current callers, references, or implementations | Wait for your `index build` task to return `published` or `unchanged`. Requery with its revision. After `unchanged`, check the result's freshness and read any files edited since capture. |

Retry graph reads after `INDEX_UPDATING`. If a refresh reports `publication=published` with an error, use the returned revision and check which step was interrupted. If a frozen query cursor expires, start a new query and check its revision before combining results.

When `BUILD_INPUT_REQUIRED` appears, check the task message and `doctor` for the failing input. A standalone input manifest may need to be exported again. When a call relation exceeds the output budget, use `call-sites` to read individual occurrences.

## 嵌套调用

`calls` 和 `call-sites` 只列直接调用。用 `structure` 找嵌套区域 ID，再单独查该区域。`source SITE --owner` 返回直接执行区域。检查 `site_evidence` 的绑定和枚举状态，缺失证据时保留未知结论。

Reuse an @hex reference from a declaration, a call or a call site with the same --revision. Trace labels [1] are local. Use --count to assess size (>= is incomplete), --ids for navigation, and --detail for proof. Run dependent stages with `query 'resolve main --unique | structure'`. Both `query pipeline -` and `query batch -` read stdin. A batch can share one root selector.
