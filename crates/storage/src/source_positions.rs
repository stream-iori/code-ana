//! Optional source coordinate checkpoints keyed by bytes and line rules.
use super::{ReadContext, diagnostics};
use anyhow::Result;
use codeana_model::source_positions::SourceLineBreaks;
use codeana_model::{
    DomainError, ErrorCode, GraphStagingContext, MAX_FRAME, Manifest, SourceContext,
    SourcePositions, SourceUnit, hash,
};
use rusqlite::{Connection, params};

const MIN_SOURCE: u64 = 64 << 10;

fn eligible(source: &SourceUnit) -> bool {
    (MIN_SOURCE..=MAX_FRAME as u64).contains(&source.size)
}

fn read_map(
    db: &Connection,
    source: &SourceUnit,
    rules: SourceLineBreaks,
    admit: impl FnOnce(u64, u64) -> std::result::Result<(), DomainError>,
) -> std::result::Result<Option<Vec<u8>>, DomainError> {
    let Ok(mut statement) =
        db.prepare("SELECT digest, body FROM checkpoints WHERE hash=? AND rules=?")
    else {
        return Ok(None);
    };
    let Ok(mut rows) = statement.query(params![source.hash, rules.checkpoint_key()]) else {
        return Ok(None);
    };
    let Ok(Some(row)) = rows.next() else {
        return Ok(None);
    };
    let (Ok(digest), Ok(bytes)) = (
        row.get_ref(0).and_then(|v| Ok(v.as_str()?)),
        row.get_ref(1).and_then(|v| Ok(v.as_blob()?)),
    ) else {
        return Ok(None);
    };
    if bytes.len() > SourcePositions::checkpoint_capacity(source.size as usize)
        || hash(bytes) != digest
    {
        return Ok(None);
    }
    admit((bytes.len() / 16 + 1) as u64, bytes.len() as u64 * 2)?;
    Ok(Some(bytes.to_vec()))
}

pub(super) fn stage(
    db: &Connection,
    manifest: &Manifest,
    archive: &codeana_model::SourceArchive,
    baseline: Option<&ReadContext>,
    context: Option<&GraphStagingContext>,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    db.execute_batch("
        CREATE TABLE stage_checkpoint_keys(hash TEXT NOT NULL, rules TEXT NOT NULL,
            PRIMARY KEY(hash,rules)) WITHOUT ROWID;
        CREATE TABLE stage_checkpoints(hash TEXT NOT NULL, rules TEXT NOT NULL, digest TEXT NOT NULL,
            body BLOB NOT NULL, PRIMARY KEY(hash,rules)) WITHOUT ROWID;
        BEGIN;
    ")?;
    let charge = |_, _| {
        check().map_err(|error| {
            error
                .downcast::<DomainError>()
                .unwrap_or_else(|error| DomainError::new(ErrorCode::Cancelled, error.to_string()))
        })
    };
    for source in archive.files(manifest).filter(|source| eligible(source)) {
        check()?;
        let rules = SourceLineBreaks::for_language(&source.language);
        let key = rules.checkpoint_key();
        if db.execute(
            "INSERT OR IGNORE INTO stage_checkpoint_keys VALUES(?,?)",
            params![source.hash, key],
        )? == 0
        {
            continue;
        }
        let Some(context) = context else { continue };
        if let Some(previous) = baseline
            && read_map(&previous.connection, source, rules, charge)?.is_some()
        {
            continue;
        }
        let body = (context.source)(&source.hash, source.size)?;
        let Ok(text) = std::str::from_utf8(&body) else {
            continue;
        };
        let positions = SourcePositions::new(text, rules, &charge)?;
        let bytes = positions.checkpoint_bytes();
        db.execute(
            "INSERT INTO stage_checkpoints VALUES(?,?,?,?)",
            params![source.hash, key, hash(&bytes), bytes],
        )?;
    }
    db.execute_batch("COMMIT;")?;
    Ok(())
}

pub(super) fn promote(db: &Connection) -> Result<()> {
    db.execute_batch("
        DELETE FROM checkpoints WHERE (hash,rules) NOT IN(SELECT hash,rules FROM staged.stage_checkpoint_keys);
        INSERT OR REPLACE INTO checkpoints SELECT * FROM staged.stage_checkpoints;
    ")?;
    Ok(())
}

impl ReadContext {
    pub(super) fn checkpoint_positions(
        &self,
        source: &SourceUnit,
        text: &str,
    ) -> std::result::Result<Option<SourcePositions>, DomainError> {
        if !eligible(source) {
            return Ok(None);
        }
        let rules = SourceLineBreaks::for_language(&source.language);
        diagnostics::measure("checkpoint_read", || {
            let bytes = read_map(&self.connection, source, rules, |work, bytes| {
                self.charge(work, bytes)
            })?;
            Ok(bytes.and_then(|bytes| SourcePositions::from_checkpoints(&bytes, text, rules)))
        })
    }
}
