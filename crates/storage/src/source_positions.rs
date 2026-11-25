//! Optional source coordinates in the immutable revision, keyed by bytes and line rules.
use super::*;
use codeana_model::source_positions::SourceLineBreaks;

pub(super) const FILE: &str = "source-positions.db";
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
    scope: &index_db::Scope<'_>,
    directory: &Path,
    manifest: &Manifest,
    baseline: Option<&ReadContext>,
    context: Option<&GraphStagingContext>,
) -> Result<()> {
    let Some(context) = context else {
        return Ok(());
    };
    if !manifest.files.iter().any(eligible) {
        return Ok(());
    }
    let previous = baseline.and_then(|reader| reader.open_published_sidecar(FILE));
    let db = scope.open(&directory.join(FILE))?;
    db.execute_batch(
        "PRAGMA journal_mode=OFF; PRAGMA synchronous=OFF;
        CREATE TABLE checkpoints(hash TEXT NOT NULL, rules TEXT NOT NULL, digest TEXT NOT NULL,
            body BLOB NOT NULL, PRIMARY KEY(hash,rules)) WITHOUT ROWID;
        BEGIN;",
    )?;
    let charge = |_, _| {
        scope.check().map_err(|error| {
            error
                .downcast::<DomainError>()
                .unwrap_or_else(|error| DomainError::new(ErrorCode::Cancelled, error.to_string()))
        })
    };
    let mut stored = BTreeSet::new();
    for source in manifest.files.iter().filter(|source| eligible(source)) {
        scope.check()?;
        let rules = SourceLineBreaks::for_language(&source.language);
        charge(1, 96)?;
        if !stored.insert((&source.hash, rules.checkpoint_key())) {
            continue;
        }
        let cached = match &previous {
            Some(db) => read_map(db, source, rules, charge)?,
            None => None,
        };
        let bytes = if let Some(bytes) = cached {
            bytes
        } else {
            charge(1, source.size)?;
            let source = (context.source)(&source.hash, source.size)?;
            let Ok(text) = std::str::from_utf8(&source) else {
                continue;
            };
            let positions = SourcePositions::new(text, rules, &charge)?;
            charge(1, SourcePositions::checkpoint_capacity(text.len()) as u64)?;
            positions.checkpoint_bytes()
        };
        db.execute(
            "INSERT INTO checkpoints VALUES(?,?,?,?)",
            params![source.hash, rules.checkpoint_key(), hash(&bytes), bytes],
        )?;
    }
    db.execute_batch("COMMIT;")?;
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
        let Some(db) =
            diagnostics::measure("checkpoint_open", || self.open_published_sidecar(FILE))
        else {
            return Ok(None);
        };
        let rules = SourceLineBreaks::for_language(&source.language);
        diagnostics::measure("checkpoint_read", || {
            let bytes = read_map(&db, source, rules, |work, bytes| self.charge(work, bytes))?;
            Ok(bytes.and_then(|bytes| SourcePositions::from_checkpoints(&bytes, text, rules)))
        })
    }
}
