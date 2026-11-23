//! Private, bounded result spooling; frozen results have independent lifetimes.
use super::*;
use crate::retention::{Retained, artifact_expiration};
use serde_json::Value;
use tempfile::NamedTempFile;

pub struct PageSpool {
    file: Option<NamedTempFile>,
    connection: Option<Connection>,
    count: usize,
    coord: Arc<Mutex<Coordination>>,
    token: String,
}
impl Drop for PageSpool {
    fn drop(&mut self) {
        let mut guard = self.coord.lock().unwrap();
        self.connection.take();
        self.file.take();
        guard.staged_candidates.remove(&self.token);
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
            let mut statement = transaction.prepare("INSERT INTO records VALUES(?,?)")?;
            for (offset, record) in records.iter().enumerate() {
                statement.execute(params![(self.count + offset) as i64, json(record)?])?;
            }
        }
        transaction.commit()?;
        self.count += records.len();
        Ok(())
    }
}
impl Store {
    pub fn page_spool(&self) -> Result<PageSpool> {
        let mut guard = self.coord.lock().unwrap();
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
        guard.staged_candidates.insert(token.clone());
        drop(guard);
        let mut spool = PageSpool {
            file: Some(file),
            connection: None,
            count: 0,
            coord: self.coord.clone(),
            token,
        };
        let connection = Connection::open(spool.file.as_ref().expect("new spool file").path())?;
        connection.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA synchronous=OFF; CREATE TABLE records(sequence INTEGER PRIMARY KEY,body TEXT NOT NULL);")?;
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
        let _guard = self.coord.lock().unwrap();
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
        let _guard = self.coord.lock().unwrap();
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

fn page_rows(connection: &Connection, offset: usize, limit: usize) -> Result<Vec<Record>> {
    let mut statement = connection
        .prepare("SELECT body FROM records WHERE sequence>=? ORDER BY sequence LIMIT ?")?;
    let mut output = Vec::new();
    for row in statement.query_map(params![offset as i64, limit as i64], |row| {
        row.get::<_, String>(0)
    })? {
        output.push(serde_json::from_str(&row?)?);
    }
    Ok(output)
}
