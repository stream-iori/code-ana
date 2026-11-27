CREATE TABLE live_index(
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    revision TEXT NOT NULL UNIQUE,
    body TEXT NOT NULL,
    source TEXT NOT NULL,
    evidence TEXT NOT NULL
);
CREATE TABLE index_commits(
    task TEXT PRIMARY KEY,
    revision TEXT NOT NULL,
    manifest TEXT NOT NULL,
    producer TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE checkpoints(
    hash TEXT NOT NULL,
    rules TEXT NOT NULL,
    digest TEXT NOT NULL,
    body BLOB NOT NULL,
    PRIMARY KEY(hash,rules)
) WITHOUT ROWID;
