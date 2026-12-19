//! Private, bounded result spooling; frozen results have independent lifetimes.
use super::{Store, json};
use crate::retention::{Retained, artifact_expiration};
use anyhow::{Context, Result, ensure};
use codeana_model::{DomainError, ErrorCode, MAX_RESULT, Record};
use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tempfile::NamedTempFile;

const PAGE_SCHEMA: i64 = 1;
const BLOCK_ROWS: usize = 32;
const BLOCK_BYTES: usize = 1024 * 1024;
const RECORD_BYTES: usize = MAX_RESULT + size_of::<u32>();

pub struct PageSpool {
    file: Option<NamedTempFile>,
    connection: Option<Connection>,
    count: usize,
    candidates: Arc<Mutex<BTreeSet<String>>>,
    token: String,
}
impl Drop for PageSpool {
    fn drop(&mut self) {
        self.connection.take();
        self.file.take();
        self.candidates.lock().unwrap().remove(&self.token);
    }
}
impl PageSpool {
    pub fn count(&self) -> usize {
        self.count
    }
    pub fn first_records(&self, limit: usize) -> Result<Vec<Record>> {
        let connection = self
            .connection
            .as_ref()
            .context(DomainError::new(ErrorCode::PageSpoolClosed, ""))?;
        page_rows(connection, 0, limit)
    }
    pub fn append(&mut self, records: &[Record]) -> Result<()> {
        ensure!(
            records.len() <= 1024,
            codeana_model::DomainError::new(codeana_model::ErrorCode::PageBatchBudget, "")
        );
        // The registered candidate pin already excludes recovery/GC.
        let transaction = self
            .connection
            .as_mut()
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::PageSpoolClosed,
                "",
            ))?
            .transaction()?;
        {
            let mut insert = transaction.prepare("INSERT INTO blocks VALUES(?,?,?,?,?,?)")?;
            let mut block = Vec::new();
            let mut start = self.count;
            let mut count = 0;
            for record in records {
                let bytes = serde_json::to_vec(record)?;
                let len = bytes.len() + size_of::<u32>();
                ensure!(
                    len <= RECORD_BYTES,
                    DomainError::new(ErrorCode::RecordExceedsOutputBudget, "frozen record")
                );
                if count > 0 && (count == BLOCK_ROWS || block.len() + len > BLOCK_BYTES) {
                    insert_block(&mut insert, start, count, &block)?;
                    start += count;
                    count = 0;
                    block.clear();
                }
                block.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                block.extend_from_slice(&bytes);
                count += 1;
            }
            if count > 0 {
                insert_block(&mut insert, start, count, &block)?;
            }
        }
        transaction.commit()?;
        self.count += records.len();
        Ok(())
    }
}
impl Store {
    pub fn page_spool(&self) -> Result<PageSpool> {
        let mut guard = self.candidates.lock().unwrap();
        let file = tempfile::Builder::new()
            .prefix("page-spool-")
            .tempfile_in(self.home.join("candidates"))?;
        let token = file
            .path()
            .file_name()
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::PageSpoolName,
                "",
            ))?
            .to_string_lossy()
            .into_owned();
        guard.insert(token.clone());
        drop(guard);
        let mut spool = PageSpool {
            file: Some(file),
            connection: None,
            count: 0,
            candidates: self.candidates.clone(),
            token,
        };
        let connection = Connection::open(spool.file.as_ref().expect("new spool file").path())?;
        connection.execute_batch(
            "PRAGMA journal_mode=DELETE; PRAGMA synchronous=OFF;
             CREATE TABLE blocks(first INTEGER PRIMARY KEY, rows INTEGER NOT NULL,
               decoded_len INTEGER NOT NULL, zstd INTEGER NOT NULL, digest TEXT NOT NULL,
               payload BLOB NOT NULL);",
        )?;
        connection.pragma_update(None, "user_version", PAGE_SCHEMA)?;
        spool.connection = Some(connection);
        Ok(spool)
    }
    pub(crate) fn page_path(&self, id: &str) -> Result<PathBuf> {
        ensure!(
            !id.is_empty()
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'),
            codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidPageId, "")
        );
        Ok(self.home.join("pages").join(format!("{id}.db")))
    }
    pub fn freeze_page<T: Serialize>(
        &self,
        id: &str,
        project: &str,
        metadata: &T,
        mut spool: PageSpool,
    ) -> Result<()> {
        let body = json(metadata)?;
        let connection = spool
            .connection
            .take()
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::PageSpoolClosed,
                "",
            ))?;
        connection.close().map_err(|(_, error)| error)?;
        let file = spool.file.take().context(codeana_model::DomainError::new(
            codeana_model::ErrorCode::PageSpoolClosed,
            "",
        ))?;
        let bytes = body.len() as i64 + i64::try_from(file.as_file().metadata()?.len())?;
        let expires = artifact_expiration("page", &body)?.map(|(_, expires)| expires);
        file.as_file().sync_all()?;
        let _guard = self.objects.read().unwrap();
        let path = self.page_path(id)?;
        let mut catalog = self.catalog()?;
        let transaction =
            catalog.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let removing: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM cleanup_pending WHERE kind='page' AND id=?)",
            [id],
            |row| row.get(0),
        )?;
        ensure!(!removing, DomainError::new(ErrorCode::InvalidPageId, ""));
        Retained::Page.charge(&transaction, 0, bytes)?;
        transaction.execute(
            "INSERT INTO objects(kind,id,project,body,expires,retained_bytes) VALUES('page',?,?,?,?,?)",
            params![id, project, body, expires, bytes],
        )?;
        file.persist_noclobber(&path).map_err(|error| error.error)?;
        let result = (|| -> Result<()> {
            std::fs::File::open(self.home.join("pages"))?.sync_all()?;
            transaction.commit()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(path);
        }
        result
    }
    /// An indexed sequence seek, independent of the original result size.
    pub fn page_records(
        &self,
        id: &str,
        project: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<Record>> {
        ensure!(
            (1..=10000).contains(&limit),
            codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidPageLimit, "")
        );
        let _guard = self.objects.read().unwrap();
        let _: Value = self.object("page", id, project)?;
        let connection = Connection::open_with_flags(
            self.page_path(id)?,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        page_rows(&connection, offset, limit)
    }
    pub(crate) fn queue_orphan_pages(&self, catalog: &Connection) -> Result<()> {
        let mut statement = catalog.prepare("SELECT id FROM objects WHERE kind='page'")?;
        let live: BTreeSet<String> = statement
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut pending = catalog.prepare("SELECT id FROM cleanup_pending WHERE kind='page'")?;
        let queued = pending
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        for entry in std::fs::read_dir(self.home.join("pages"))? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|value| value == "db")
                && let Some(id) = path.file_stem().and_then(|value| value.to_str())
                && !live.contains(id)
                && !queued.contains(id)
            {
                self.page_path(id)?;
                Self::queue_page_cleanup(catalog, id, 0)?;
            }
        }
        Ok(())
    }
}

fn block_digest(start: usize, count: usize, bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update((start as u64).to_le_bytes());
    digest.update((count as u64).to_le_bytes());
    digest.update(bytes);
    format!("{:x}", digest.finalize())
}

fn insert_block(
    statement: &mut rusqlite::Statement<'_>,
    start: usize,
    count: usize,
    bytes: &[u8],
) -> Result<()> {
    let compressed = zstd::bulk::compress(bytes, 3)?;
    let zstd = compressed.len() < bytes.len();
    let payload = if zstd { &compressed } else { bytes };
    statement.execute(params![
        i64::try_from(start)?,
        count as i64,
        bytes.len() as i64,
        zstd,
        block_digest(start, count, bytes),
        payload
    ])?;
    Ok(())
}

fn bad_block() -> DomainError {
    DomainError::new(ErrorCode::IncompleteFrozenPage, "invalid frozen page block")
}

fn page_rows(connection: &Connection, offset: usize, limit: usize) -> Result<Vec<Record>> {
    let schema: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    ensure!(schema == PAGE_SCHEMA, bad_block());
    let limit_end = offset.checked_add(limit).context(bad_block())?;
    let mut statement = connection.prepare(
        "SELECT first,rows,decoded_len,zstd,digest,payload FROM blocks
         WHERE first >= COALESCE((SELECT max(first) FROM blocks WHERE first <= ?1),0)
           AND first < ?2 ORDER BY first",
    )?;
    let mut rows = statement.query(params![i64::try_from(offset)?, i64::try_from(limit_end)?])?;
    let mut output = Vec::new();
    while let Some(row) = rows.next()? {
        let start = usize::try_from(row.get::<_, i64>(0)?).context(bad_block())?;
        let count = usize::try_from(row.get::<_, i64>(1)?).context(bad_block())?;
        let decoded_len = usize::try_from(row.get::<_, i64>(2)?).context(bad_block())?;
        let zstd: bool = row.get(3)?;
        let digest: String = row.get(4)?;
        let payload = row.get_ref(5)?.as_blob()?;
        let bound = if count == 1 {
            RECORD_BYTES
        } else {
            BLOCK_BYTES
        };
        ensure!(
            (1..=BLOCK_ROWS).contains(&count)
                && (count * size_of::<u32>()..=bound).contains(&decoded_len)
                && payload.len() <= decoded_len
                && start <= offset + output.len(),
            bad_block()
        );
        let decoded;
        let mut block = if zstd {
            decoded = zstd::bulk::decompress(payload, decoded_len).context(bad_block())?;
            decoded.as_slice()
        } else {
            payload
        };
        ensure!(
            block.len() == decoded_len && block_digest(start, count, block) == digest,
            bad_block()
        );
        for sequence in start..start.checked_add(count).context(bad_block())? {
            let (header, rest) = block.split_first_chunk::<4>().context(bad_block())?;
            let len = u32::from_le_bytes(*header) as usize;
            let (record, rest) = rest.split_at_checked(len).context(bad_block())?;
            if (offset..limit_end).contains(&sequence) {
                ensure!(sequence == offset + output.len(), bad_block());
                output.push(Record::decode_current(record).context(bad_block())?);
            }
            block = rest;
        }
        ensure!(block.is_empty(), bad_block());
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_model::now;
    use std::time::Duration;

    #[test]
    fn recovery_skips_live_spool_and_its_sqlite_journal() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path())?;
        let spool = store.page_spool()?;
        let file = spool.file.as_ref().unwrap().path().to_owned();
        let journal = file.with_file_name(format!("{}-journal", spool.token));
        std::fs::write(&journal, [])?;
        assert!(store.recover(true)?.orphans.is_empty());
        assert!(file.exists() && journal.exists());
        drop(spool);
        store.recover(true)?;
        assert!(!file.exists() && !journal.exists());
        Ok(())
    }

    #[test]
    fn frozen_page_lifetime_is_independent_of_graph_admission() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path())?;
        std::thread::scope(|scope| -> Result<()> {
            let graph = store.coord.lock().unwrap();
            let (send, receive) = std::sync::mpsc::channel();
            let store = &store;
            scope.spawn(move || {
                let read = || -> Result<_> {
                    let mut spool = store.page_spool()?;
                    spool.append(&[Record::display(&serde_json::json!({"x":1}))?])?;
                    store.freeze_page(
                        "p1",
                        "project",
                        &serde_json::json!({"created": now()}),
                        spool,
                    )?;
                    store.page_records("p1", "project", 0, 1)
                };
                let _ = send.send(read());
            });
            let result = receive.recv_timeout(Duration::from_secs(2));
            drop(graph);
            assert_eq!(result??.len(), 1);
            Ok(())
        })
    }

    #[test]
    fn frozen_blocks_restore_across_boundaries_and_reject_corruption() -> Result<()> {
        let home = tempfile::tempdir()?;
        let store = Store::open(home.path())?;
        let original = (0..70)
            .map(|line| -> Result<_> {
                Ok(Record::display(&serde_json::json!({
                    "line": line,
                    "text": "exact 中文😀\r\n".repeat(if line == 40 { 90_000 } else { 3 }),
                }))?)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut spool = store.page_spool()?;
        spool.append(&original[..64])?;
        spool.append(&original[64..])?;
        store.freeze_page(
            "p1",
            "project",
            &serde_json::json!({"created": now()}),
            spool,
        )?;
        for (offset, len) in [(0, 70), (31, 3), (38, 5), (63, 7), (70, 1)] {
            let actual = store.page_records("p1", "project", offset, len)?;
            assert_eq!(
                serde_json::to_vec(&actual)?,
                serde_json::to_vec(&original[offset..(offset + len).min(original.len())])?
            );
        }
        let file = Connection::open(store.page_path("p1")?)?;
        let block: (bool, i64) =
            file.query_row("SELECT zstd,rows FROM blocks WHERE first=40", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
        assert_eq!(block, (true, 1));
        file.execute("UPDATE blocks SET digest='' WHERE first=32", [])?;
        assert!(
            store
                .page_records("p1", "project", 32, 3)
                .unwrap_err()
                .to_string()
                .contains("INCOMPLETE_FROZEN_PAGE")
        );
        assert_eq!(store.page_records("p1", "project", 0, 2)?.len(), 2);
        file.execute("UPDATE blocks SET first=39 WHERE first=40", [])?;
        assert!(store.page_records("p1", "project", 39, 1).is_err());
        Ok(())
    }
}
