//! Objects persistence over the shared catalog coordination.
use super::{Store, json};
use crate::retention::artifact_expiration;
use anyhow::{Context, Result, ensure};
use codeana_model::{DomainError, ErrorCode, ResourceBudget, now};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde::de::DeserializeOwned;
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
        let _guard = self.objects.read().unwrap();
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
    pub fn put_verifications(
        &self,
        project: &str,
        values: &[(String, codeana_model::compare::SavedVerification)],
    ) -> Result<()> {
        let _guard = self.objects.read().unwrap();
        let mut catalog = self.catalog()?;
        let tx = catalog.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for (id, value) in values {
            let body = json(value)?;
            let (budget, expires) =
                artifact_expiration("verification", &body)?.expect("verification retention");
            let bytes = body.len() as i64;
            budget.charge(&tx, 0, bytes)?;
            tx.execute(
                "INSERT INTO objects(kind,id,project,body,expires,retained_bytes)
                 VALUES('verification',?,?,?,?,?)",
                params![id, project, body, expires, bytes],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn verification(
        &self,
        id: &str,
        project: &str,
    ) -> Result<codeana_model::compare::SavedVerification> {
        let catalog = self.catalog()?;
        let row: Option<(String, i64, String)> = catalog
            .query_row(
                "SELECT project,expires,body FROM objects WHERE kind='verification' AND id=?",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let (owner, expires, body) =
            row.context(DomainError::new(ErrorCode::VerifyRefUnavailable, ""))?;
        ensure!(
            owner == project,
            DomainError::new(ErrorCode::VerifyRefWrongProject, "")
        );
        ensure!(
            expires > now() as i64,
            DomainError::new(ErrorCode::VerifyRefExpired, "")
        );
        Ok(serde_json::from_str(&body)?)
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
