//! Objects persistence over the shared catalog coordination.
use super::*;
impl Store {
    pub fn pin_comparison<T: DeserializeOwned>(
        &self,
        project: &str,
        names: [&str; 2],
        budget: &ResourceBudget,
        revision: impl Fn(&T) -> &str,
    ) -> Result<[(T, Option<RevisionPin>); 2]> {
        // Load objects before acquiring graph references. Drop the mutex before
        // any partially created pins can be dropped on an error path.
        let mut guard = self.coord.lock().unwrap();
        let base = self.object_budgeted("snapshot", names[0], project, budget)?;
        let target = self.object_budgeted("snapshot", names[1], project, budget)?;
        let mut pin = |value: T| {
            let id = revision(&value);
            let pin = (!id.is_empty()).then(|| self.add_pin(&mut guard, id));
            (value, pin)
        };
        let endpoints = [pin(base), pin(target)];
        drop(guard);
        Ok(endpoints)
    }

    pub fn put_object<T: Serialize>(
        &self,
        kind: &str,
        id: &str,
        project: &str,
        value: &T,
        revisions: &[String],
    ) -> Result<()> {
        let mut guard = self.coord.lock().unwrap();
        let mut c = self.catalog()?;
        let tx = c.transaction()?;
        for r in revisions {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM revisions WHERE id=? AND project=?)",
                params![r, project],
                |row| row.get(0),
            )?;
            ensure!(exists, DomainError::new(ErrorCode::RevisionNotFound, ""));
        }
        tx.execute(
            "INSERT OR REPLACE INTO objects VALUES(?,?,?,?)",
            params![kind, id, project, json(value)?],
        )?;
        if kind == "snapshot" {
            tx.execute("INSERT OR IGNORE INTO retired_indexes SELECT r.target,r.id FROM revisions r JOIN refs f ON f.revision=r.id WHERE f.kind='snapshot' AND f.id=? AND f.project=?",
                params![id, project])?;
        }
        tx.execute(
            "DELETE FROM refs WHERE kind=? AND id=? AND project=?",
            params![kind, id, project],
        )?;
        for r in revisions {
            tx.execute(
                "INSERT INTO refs VALUES(?,?,?,?)",
                params![kind, id, project, r],
            )?;
        }
        tx.commit()?;
        #[derive(serde::Deserialize)]
        struct ObjectRoots {
            manifest: Option<Manifest>,
        }
        let roots: ObjectRoots = serde_json::from_value(serde_json::to_value(value)?)?;
        if let Some(manifest) = roots.manifest {
            for source in manifest.files {
                guard.staged_blobs.remove(&source.hash);
            }
        }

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
        let mut statement =
            connection.prepare("SELECT body FROM objects WHERE kind=? AND id=? AND project=?")?;
        let mut rows = statement.query(params![kind, id, project])?;
        let row = rows
            .next()?
            .context(DomainError::new(ErrorCode::ObjectNotFoundOrExpired, ""))?;
        let body = row.get_ref(0)?.as_str()?;
        if let Some(b) = budget {
            b.charge(1, body.len() as u64)?;
        }
        Ok(serde_json::from_str(body)?)
    }
    pub fn objects<T: DeserializeOwned>(&self, kind: &str, project: &str) -> Result<Vec<T>> {
        let c = self.catalog()?;
        let mut s = c.prepare("SELECT body FROM objects WHERE kind=? AND project=? ORDER BY id")?;
        let mut out = Vec::new();
        for r in s.query_map(params![kind, project], |r| r.get::<_, String>(0))? {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }
    pub fn delete_object(&self, kind: &str, id: &str, project: &str) -> Result<()> {
        let _guard = self.coord.lock().unwrap();
        let mut c = self.catalog()?;
        let tx = c.transaction()?;
        let n = tx.execute(
            "DELETE FROM objects WHERE kind=? AND id=? AND project=?",
            params![kind, id, project],
        )?;
        ensure!(
            n == 1,
            codeana_model::DomainError::new(codeana_model::ErrorCode::ObjectNotFound, "")
        );
        if kind == "snapshot" {
            tx.execute("INSERT OR IGNORE INTO retired_indexes SELECT r.target,r.id FROM revisions r JOIN refs f ON f.revision=r.id WHERE f.kind='snapshot' AND f.id=? AND f.project=?",
                params![id, project])?;
        }
        tx.execute(
            "DELETE FROM refs WHERE kind=? AND id=? AND project=?",
            params![kind, id, project],
        )?;
        tx.commit()?;
        if kind == "page" {
            self.remove_page(id)?;
        }
        Ok(())
    }
}
