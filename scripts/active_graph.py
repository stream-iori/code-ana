"""Read the active SQLite graph in fixture and measurement tooling."""
from contextlib import closing
import json
from pathlib import Path
import sqlite3


def connect_graph(path):
    return sqlite3.connect(path.resolve().as_uri() + '?mode=ro', uri=True)


def active_revisions(home):
    revisions = {}
    for path in sorted(Path(home).glob('worktrees/*/facts.db')):
        with closing(connect_graph(path)) as db:
            if not db.execute("SELECT 1 FROM sqlite_schema WHERE name='live_index'").fetchone():
                continue
            head = db.execute('SELECT revision FROM live_index').fetchone()
            if head:
                revisions[head[0]] = path
    return revisions


def active_graph(home, revision=None):
    if revision is None:
        path, = Path(home).glob('worktrees/*/facts.db')
        return path
    return active_revisions(home)[revision]


def read_revision(path, revision=None):
    with closing(connect_graph(path)) as db:
        head, body = db.execute('SELECT revision,body FROM live_index').fetchone()
    if revision is not None and revision != head:
        raise ValueError(f'GRAPH_REVISION_CHANGED: {revision} -> {head}')
    return json.loads(body)


def revision_metadata(home, revision):
    return read_revision(active_graph(home, revision), revision)
