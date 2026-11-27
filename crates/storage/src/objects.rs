//! Objects persistence over the shared catalog coordination.
use super::*;
use crate::retention::artifact_expiration;
impl Store {
    pub fn put_object<T: Serialize>(
        &self,
        kind: &str,
        id: &str,
        project: &str,
        value: &T,
    ) -> Result<()> {
        ensure!(
            kind != "page",
            DomainError::new(ErrorCode::InvalidPageId, "")
        );
        let body = json(value)?;
        let retention = artifact_expiration(kind, &body)?;
        let _guard = self.coord.lock().unwrap();
        let mut c = self.catalog()?;
        let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let bytes = if let Some((budget, _)) = retention {
            let previous: i64 = tx
                .query_row(
                    "SELECT retained_bytes FROM objects WHERE kind=? AND id=? AND project=?",
                    params![kind, id, project],
                    |row| row.get(0),
                )
                .optional()?
                .unwrap_or_default();
            let bytes = body.len() as i64;
            budget.charge(&tx, previous, bytes)?;
            bytes
        } else {
            0
        };
        tx.execute(
            "INSERT OR REPLACE INTO objects(kind,id,project,body,expires,retained_bytes) VALUES(?,?,?,?,?,?)",
            params![kind, id, project, body, retention.map(|(_,expires)| expires), bytes],
        )?;
        tx.commit()?;
        Ok(())
    }
    /// Locate a globally random frozen-page identity before restoring its project.
    /// Refuse ambiguous identities instead of selecting a project arbitrarily.
    pub fn page_project(&self, id: &str) -> Result<String> {
        let c = self.catalog()?;
        let mut q = c.prepare("SELECT project FROM objects WHERE kind='page' AND id=? LIMIT 2")?;
        let projects = q
            .query_map([id], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        ensure!(
            projects.len() == 1,
            DomainError::new(ErrorCode::InvalidCursor, "page missing or ambiguous")
        );
        Ok(projects[0].clone())
    }
    pub fn object<T: DeserializeOwned>(&self, kind: &str, id: &str, project: &str) -> Result<T> {
        self.object_metered(kind, id, project, None)
    }
    pub fn object_budgeted<T: DeserializeOwned>(
        &self,
        kind: &str,
        id: &str,
        project: &str,
        budget: &ResourceBudget,
    ) -> Result<T> {
        self.object_metered(kind, id, project, Some(budget))
    }
    fn object_metered<T: DeserializeOwned>(
        &self,
        kind: &str,
        id: &str,
        project: &str,
        budget: Option<&ResourceBudget>,
    ) -> Result<T> {
        let connection = self.catalog()?;
        let mut statement = connection.prepare(
            "SELECT body FROM objects WHERE kind=?1 AND id=?2 AND project=?3
             AND (?1!='report' OR expires IS NULL OR expires>?4)",
        )?;
        let mut rows = statement.query(params![kind, id, project, now() as i64])?;
        let row = rows
            .next()?
            .context(DomainError::new(ErrorCode::ObjectNotFoundOrExpired, ""))?;
        let body = row.get_ref(0)?.as_str()?;
        if let Some(b) = budget {
            b.charge(1, body.len() as u64)?;
        }
        Ok(serde_json::from_str(body)?)
    }
}
