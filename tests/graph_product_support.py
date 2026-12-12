"""Logical graph snapshots for product, recovery and distribution regressions."""
from contextlib import closing
import json
import sqlite3

from product_support import active_graph

TABLES = (
    'nodes', 'edges', 'annotations', 'annotation_meta_owned', 'file_dependencies',
    'symbol_dependencies', 'analysis_coverage', 'index_diagnostics', 'index_providers',
    'comments', 'comment_links', 'rust_source_states', 'rust_analysis_dependencies',
)
# Do not normalize arbitrary source, metadata, IDs, hashes, or JSON-looking comment text.
JSON_VALUES = {('index_diagnostics', 'sample_details')}
CALL_QUERIES = {
    'call_sites': """
        SELECT hex(c.stable_hash), o.caller_id, o.source_file, c.begin_line, c.begin_column,
               c.end_line, c.end_column, c.ordinal, c.context, c.syntax_target, c.receiver_static_type,
               c.dispatch_kind, c.metadata, c.origin, c.resolution_status, c.producer_id,
               c.language, c.provider_id, o.world
        FROM call_sites c JOIN call_site_owners o USING(owner_pk)""",
    'call_site_targets': """
        SELECT hex(c.stable_hash), t.target_id, t.external_target_fqn, t.external_target_symbol,
               t.external_target_language, t.external_target_provider_id, t.resolution_status,
               t.confidence, t.producer_id, t.external_evidence, o.world
        FROM call_site_targets t JOIN call_sites c ON c.site_pk=t.call_site_pk
        JOIN call_site_owners o USING(owner_pk)""",
}


def graph_json(graph, **options):
    def encode_blob(value):
        if not isinstance(value, bytes):
            raise TypeError(type(value).__name__)
        return {"blob_hex": value.hex()}
    return json.dumps(graph, default=encode_blob, **options)


def assert_graph_integrity(db):
    for query, expected in (
        ('PRAGMA integrity_check', [('ok',)]),
        ('PRAGMA foreign_key_check', []),
        ('PRAGMA page_size', [(4096,)]),
        ('PRAGMA user_version', [(21,)]),
        ("SELECT value FROM project_meta WHERE key='schema_version'", [('38',)]),
        ("SELECT name FROM sqlite_master WHERE name LIKE '%semantic_annotations%' OR name='facts'", []),
    ):
        actual = db.execute(query).fetchall()
        if actual != expected:
            raise AssertionError(f'{query}: expected {expected}, got {actual}')


def _logical_rows(db, table):
    if table in CALL_QUERIES:
        return sorted(db.execute(CALL_QUERIES[table]), key=repr)
    if table not in TABLES:
        raise ValueError(f'unknown graph table {table}')
    columns = [row[1] for row in db.execute(f'PRAGMA table_info({table})')
               if row[1] != 'id' or table in ('nodes', 'comments')]
    if not columns:
        raise AssertionError(f'missing logical view {table}')
    normalized = [i for i, column in enumerate(columns) if (table, column) in JSON_VALUES]
    rows = []
    for raw in db.execute(f"SELECT {','.join(columns)} FROM {table}"):
        row = list(raw)
        for index in normalized:
            value = row[index]
            if isinstance(value, str) and value.startswith(('{', '[')):
                try:
                    row[index] = json.dumps(json.loads(value), sort_keys=True, ensure_ascii=False)
                except ValueError:
                    pass
        rows.append(tuple(row))
    return sorted(rows, key=repr)


def read_graph_snapshot(home, revision, tables=(*TABLES, *CALL_QUERIES)):
    path = active_graph(home, revision).resolve()
    with closing(sqlite3.connect(path.as_uri() + '?mode=ro', uri=True)) as db:
        db.execute('BEGIN')
        if db.execute('SELECT revision FROM live_index').fetchone() != (revision,):
            raise AssertionError(f'graph changed before snapshot of {revision}')
        assert_graph_integrity(db)
        return {table: _logical_rows(db, table) for table in tables}
