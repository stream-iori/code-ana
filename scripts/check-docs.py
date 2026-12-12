#!/usr/bin/env python3
"""Validate the public version table and repository links in maintained Markdown."""
import re
from pathlib import Path
from urllib.parse import unquote, urlsplit


ROOT = Path(__file__).resolve().parents[1]


def constant(path, name):
    return source_value(path, rf"^pub(?:\(super\))? const {name}: \w+ = (\d+);")


def source_value(path, pattern):
    match = re.search(pattern, (ROOT / path).read_text(), re.MULTILINE)
    if match is None:
        raise ValueError(f"{path}: missing version for {pattern}")
    return match[1]


def check_versions():
    model = "crates/model/src/lib.rs"
    ts = "crates/model/src/typescript.rs"
    java = "crates/contracts/src/java/sdk.rs"
    expected = {
        "daemon": constant(model, "DAEMON_PROTOCOL_VERSION"),
        "worker": constant(model, "WORKER_PROTOCOL_VERSION"),
        "graph model": constant(model, "GRAPH_MODEL_VERSION"),
        "图库物理 schema": constant("crates/storage/src/graph_store.rs", "SCHEMA_VERSION"),
        "图库逻辑 schema": constant(model, "GRAPH_SCHEMA_VERSION"),
        "graph semantics": constant(model, "GRAPH_SEMANTICS_VERSION"),
        "catalog": source_value("crates/storage/src/lib.rs", r"PRAGMA user_version=(\d+); COMMIT;"),
        "SDK manifest": constant("crates/contracts/src/bundle.rs", "SCHEMA_VERSION"),
        "公开投影": constant("crates/model/src/delivery.rs", "PUBLIC_PROJECTION_VERSION"),
        "索引报告": constant("crates/application/src/reports.rs", "REPORT_SCHEMA_VERSION"),
        "Java analysis": constant(model, "JAVA_ANALYSIS_VERSION"),
        "Java C ABI": source_value(java, r"java\.runtime\.abi\(\) == Some\((\d+)\)"),
        "javac model": source_value(java, r'java\.java_model == "([^"]+)"'),
        "compiler batch": source_value(java, r"java\.compiler_batch_protocol == (\d+)"),
        "Go C ABI": constant("crates/model/src/go.rs", "ABI"),
        "Go analysis": constant("crates/model/src/go.rs", "ANALYSIS"),
        "Go Inputs": constant("crates/model/src/go.rs", "INPUT_SCHEMA"),
        "Go FrozenInputs": constant("crates/model/src/go.rs", "FROZEN_INPUT_SCHEMA"),
        "TypeScript adapter": "inputs" + constant(ts, "ADAPTER_REVISION"),
        "TypeScript C ABI": constant(ts, "ABI_VERSION"),
        "TypeScript analysis": constant(ts, "ANALYSIS_VERSION"),
        "TypeScript Inputs": constant(ts, "INPUT_SCHEMA"),
        "TypeScript FrozenInputs": constant("crates/model/src/typescript/frozen.rs", "FROZEN_INPUT_SCHEMA"),
    }
    contract = (ROOT / "docs/contracts.md").read_text()
    section = contract.split("### 现行版本\n", 1)[1]
    table = section.lstrip("\n").split("\n\n", 1)[0]
    rows = re.findall(r"^\| (.+?) \| (.+?) \|$", table, re.MULTILINE)
    versions = [(name, value) for name, value in rows if name != "接口"]
    actual = dict(versions)
    if len(actual) != len(versions):
        yield "docs/contracts.md: duplicate version rows"
    for name, value in expected.items():
        if actual.get(name) != value:
            yield f"docs/contracts.md: {name}: expected {value}, found {actual.get(name)}"
    for name in actual.keys() - expected.keys():
        yield f"docs/contracts.md: {name}: missing source check"


def check_schema_mentions(text, expected):
    for number, line in enumerate(text.splitlines(), 1):
        if line.startswith(("历史版本", "历史记录", "> 历史")):
            continue
        for value in re.findall(r"物理\s*schema\s*`?(\d+)", line, re.I):
            if value != expected:
                yield f"{number}: stale physical schema {value}, expected {expected}"


def check_module_versions():
    schema = constant("crates/storage/src/graph_store.rs", "SCHEMA_VERSION")
    for path in sorted((ROOT / "docs/modules").rglob("*.md")):
        for problem in check_schema_mentions(path.read_text(), schema):
            yield f"{path.relative_to(ROOT)}:{problem}"


def check_links():
    for folder in ("docs", "design"):
        for document in sorted((ROOT / folder).rglob("*.md")):
            fence = None
            for number, line in enumerate(document.read_text().splitlines(), 1):
                marker = re.match(r"^\s*(`{3,}|~{3,})(.*)$", line)
                if marker:
                    delimiter, rest = marker.groups()
                    if fence is None:
                        fence = delimiter
                    elif fence[0] == delimiter[0] and len(delimiter) >= len(fence) and not rest.strip():
                        fence = None
                    continue
                if fence:
                    continue
                for match in re.finditer(r"\[[^\]]+\]\((<[^>]+>|[^\s)]+)\)", line):
                    target = urlsplit(match[1].strip("<>"))
                    if target.scheme or target.netloc or not target.path:
                        continue
                    if not (document.parent / unquote(target.path)).exists():
                        yield f"{document.relative_to(ROOT)}:{number}: missing {target.path}"


if __name__ == "__main__":
    try:
        errors = [*check_versions(), *check_module_versions(), *check_links()]
    except (IndexError, OSError, ValueError) as error:
        raise SystemExit(f"Documentation check failed: {error}")
    if errors:
        raise SystemExit("\n".join(errors))
    print("Documentation links and contract versions passed")
