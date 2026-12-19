//! Host-side retention of completed analysis units. The active graph remains authoritative.
use super::{Store, durable_write, sync_dir, test_fault};
use anyhow::{Context, Result, ensure};
use codeana_graph_io::{archive::GraphArchive, reader::open_owned_file};
use codeana_model::{
    AnalysisHeader, AnalysisUnitId, DomainError, ErrorCode, IndexCommit, TaskId, digest,
};
#[cfg(test)]
use codeana_model::{AnalysisMode, TaskInput, TaskResult};
use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{fs, io::Read, time::SystemTime};

const DIRECTORY: &str = "index-checkpoints";
const VERSION: u32 = 1;
const HOME_LIMIT: u64 = 2 << 30;
const TTL: Duration = Duration::from_secs(86_400);
const METADATA_LIMIT: u64 = 64 << 10;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Plan {
    version: u32,
    identity: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletedUnit {
    unit: AnalysisUnitId,
    header: AnalysisHeader,
    count: u64,
    bytes: u64,
    sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletedBatch {
    unit: AnalysisUnitId,
    id: String,
    bytes: u64,
    sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointPublication {
    pub task: TaskId,
    pub request_identity: String,
}

pub struct IndexCheckpoint {
    store: Store,
    root: PathBuf,
    dir: PathBuf,
    key: String,
}

impl Store {
    pub fn discard_index_checkpoint(&self, target: &str, checkout: &str) -> Result<()> {
        let dir = self.home.join(DIRECTORY).join(digest(&(target, checkout)));
        if dir.try_exists()? {
            self.index_checkpoint(target, checkout)?.clear()?;
        }
        Ok(())
    }

    pub fn index_checkpoint(&self, target: &str, checkout: &str) -> Result<IndexCheckpoint> {
        let key = digest(&(target, checkout));
        let root = self.home.canonicalize()?.join(DIRECTORY);
        let dir = root.join(&key);
        let mut active = self.checkpoint_io.lock().unwrap();
        ensure_directory(&root)?;
        if !self.unresolved_publications()? {
            sweep(&root, &active, true)?;
        }
        ensure!(
            active.insert(key.clone()),
            DomainError::new(ErrorCode::IndexUpdating, "index checkpoint is in use")
        );
        Ok(IndexCheckpoint {
            store: self.clone(),
            root,
            dir,
            key,
        })
    }

    fn unresolved_publications(&self) -> Result<bool> {
        Ok(!self.graph_issues().is_empty()
            || self.catalog()?.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE state='recovery_pending')",
                [],
                |row| row.get::<_, bool>(0),
            )?)
    }

    pub(crate) fn sweep_index_checkpoints(&self, execute: bool) -> Result<Vec<String>> {
        if self.unresolved_publications()? {
            return Ok(Vec::new());
        }
        let active = self.checkpoint_io.lock().unwrap();
        let root = self.home.join(DIRECTORY);
        match root.symlink_metadata() {
            Ok(metadata) if metadata.is_dir() => sweep(&root, &active, execute),
            Ok(_) => Err(mismatch("invalid checkpoint directory").into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
            Err(error) => Err(error.into()),
        }
    }
}

impl Drop for IndexCheckpoint {
    fn drop(&mut self) {
        self.store.checkpoint_io.lock().unwrap().remove(&self.key);
    }
}

impl IndexCheckpoint {
    pub fn begin(&self, identity: String) -> Result<()> {
        ensure_directory(&self.dir)?;
        let plan = Plan {
            version: VERSION,
            identity,
        };
        let path = self.dir.join("plan.json");
        if let Some(prior) = self.read::<Plan>(&path)? {
            ensure!(
                prior == plan,
                mismatch("input, baseline or analysis profile changed")
            );
        } else {
            durable_write(&path, &serde_json::to_vec(&plan)?)?;
        }
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && entry.file_name().to_string_lossy().starts_with(".unit-")
            {
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }

    pub fn unit(&self, unit: &AnalysisUnitId) -> Result<Option<(AnalysisHeader, GraphArchive)>> {
        let dir = self.dir.join(digest(unit));
        let metadata = match dir.symlink_metadata() {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        ensure!(
            metadata.is_dir(),
            mismatch("invalid unit checkpoint directory")
        );
        let saved: CompletedUnit = self
            .read(&dir.join("complete.json"))?
            .context(mismatch("unit completion record is missing"))?;
        ensure!(
            saved.unit == *unit
                && saved.bytes >= 4
                && saved.bytes <= HOME_LIMIT
                && saved.count <= saved.bytes / 5
                && is_key(&saved.sha256),
            mismatch("invalid unit completion record")
        );
        let path = dir.join("graph.rows");
        ensure!(
            open_owned_file(&self.root, &path)?.metadata()?.len() == saved.bytes,
            mismatch("stored unit archive size changed")
        );
        Ok(Some((
            saved.header,
            GraphArchive::persisted(
                self.root.clone(),
                path,
                saved.count,
                saved.bytes,
                saved.sha256,
            ),
        )))
    }

    pub fn save_unit(
        &self,
        unit: &AnalysisUnitId,
        header: &AnalysisHeader,
        archive: &GraphArchive,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        let record = serde_json::to_vec(&CompletedUnit {
            unit: unit.clone(),
            header: header.clone(),
            count: archive.count,
            bytes: archive.bytes,
            sha256: archive.checksum.clone(),
        })?;
        ensure!(
            record.len() as u64 <= METADATA_LIMIT,
            mismatch("unit completion record exceeds limit")
        );
        let source = fs::File::open(archive.path())?;
        self.save_payload(
            &digest(unit),
            "graph.rows",
            source,
            archive.bytes,
            record.len() as u64,
            check,
            |dir, _| {
                durable_write(&dir.join("complete.json"), &record)?;
                test_fault(&self.store.home, "checkpoint_before_rename")
            },
        )?;
        test_fault(&self.store.home, "checkpoint_unit_committed")?;
        Ok(())
    }

    pub fn restore_batches(
        &self,
        unit: &AnalysisUnitId,
        spool: &Path,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        let prefix = format!("batch-{}-", digest(unit));
        for entry in fs::read_dir(&self.dir)? {
            check()?;
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|s| s.strip_prefix(&prefix)) else {
                continue;
            };
            ensure!(
                is_key(id) && entry.file_type()?.is_dir(),
                mismatch("invalid batch checkpoint directory")
            );
            let path = entry.path().join("result.bin");
            let receipt: CompletedBatch = self
                .read(&entry.path().join("complete.json"))?
                .context(mismatch("batch completion record is missing"))?;
            let mut file = open_owned_file(&self.root, &path)?;
            ensure!(
                receipt.unit == *unit
                    && receipt.id == id
                    && receipt.bytes > 0
                    && receipt.bytes <= HOME_LIMIT
                    && file.metadata()?.len() == receipt.bytes,
                mismatch("batch result changed")
            );
            use sha2::{Digest, Sha256};
            let mut sha = Sha256::new();
            let mut buffer = vec![0; 1024 * 1024];
            loop {
                check()?;
                let read = file.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                sha.update(&buffer[..read]);
            }
            ensure!(
                format!("{:x}", sha.finalize()) == receipt.sha256,
                mismatch("batch result changed")
            );
            fs::hard_link(path, spool.join(format!("{id}.restore")))?;
        }
        Ok(())
    }

    pub fn save_batch(
        &self,
        unit: &AnalysisUnitId,
        spool: &Path,
        id: &str,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        ensure!(is_key(id), mismatch("invalid batch identity"));
        let input = open_owned_file(spool, &spool.join(format!("{id}.offer")))?;
        let bytes = input.metadata()?.len();
        ensure!(bytes > 0, mismatch("empty batch result"));
        let mut receipt = CompletedBatch {
            unit: unit.clone(),
            id: id.to_owned(),
            bytes,
            sha256: "0".repeat(64),
        };
        let metadata_bytes = serde_json::to_vec(&receipt)?.len() as u64;
        ensure!(
            metadata_bytes <= METADATA_LIMIT,
            mismatch("batch completion record exceeds limit")
        );
        self.save_payload(
            &format!("batch-{}-{id}", digest(unit)),
            "result.bin",
            input,
            bytes,
            metadata_bytes,
            check,
            |dir, sha256| {
                receipt.sha256 = sha256;
                durable_write(&dir.join("complete.json"), &serde_json::to_vec(&receipt)?)?;
                test_fault(&self.store.home, "checkpoint_batch_before_rename")
            },
        )?;
        test_fault(&self.store.home, "checkpoint_batch_committed")?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn save_payload(
        &self,
        name: &str,
        file_name: &str,
        mut source: fs::File,
        bytes: u64,
        metadata_bytes: u64,
        check: &dyn Fn() -> Result<()>,
        seal: impl FnOnce(&Path, String) -> Result<()>,
    ) -> Result<()> {
        use sha2::{Digest, Sha256};
        use std::io::Write;

        let active = self.store.checkpoint_io.lock().unwrap();
        check()?;
        if !self.store.unresolved_publications()? {
            sweep(&self.root, &active, true)?;
        }
        let needed = bytes.saturating_add(metadata_bytes);
        ensure!(
            bytes_below(&self.root, 3)?.saturating_add(needed) <= HOME_LIMIT,
            DomainError::new(
                ErrorCode::DiskFull,
                "index checkpoints exceed the 2 GiB home limit"
            )
        );
        let destination = self.dir.join(name);
        ensure!(
            !destination.exists(),
            mismatch("unit already has a completion record")
        );
        let temp = tempfile::Builder::new()
            .prefix(".unit-")
            .tempdir_in(&self.dir)?;
        let mut output = fs::File::create(temp.path().join(file_name))?;
        let mut remaining = bytes;
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 1024 * 1024];
        while remaining != 0 {
            check()?;
            let chunk = remaining.min(1024 * 1024);
            let block = &mut buffer[..chunk as usize];
            source
                .read_exact(block)
                .context(mismatch("archive truncated before checkpoint"))?;
            hash.update(&*block);
            output.write_all(block)?;
            remaining -= chunk;
        }
        output.sync_all()?;
        seal(temp.path(), format!("{:x}", hash.finalize()))?;
        check()?;
        fs::rename(temp.path(), destination)?;
        sync_dir(&self.dir)?;
        Ok(())
    }

    pub fn publishing(&self, task: &TaskId, request_identity: String) -> Result<()> {
        let marker = CheckpointPublication {
            task: task.clone(),
            request_identity,
        };
        durable_write(
            &self.dir.join("publish.json"),
            &serde_json::to_vec(&marker)?,
        )
    }

    pub fn publication(&self) -> Result<Option<CheckpointPublication>> {
        if self.dir.exists() {
            self.read(&self.dir.join("publish.json"))
        } else {
            Ok(None)
        }
    }

    pub fn committed(&self, task: &TaskId) -> Result<Option<IndexCommit>> {
        self.store.committed(task.as_str())
    }

    pub fn clear(&self) -> Result<()> {
        let _active = self.store.checkpoint_io.lock().unwrap();
        if self.dir.exists() {
            fs::remove_dir_all(&self.dir)?;
            sync_dir(&self.root)?;
        }
        Ok(())
    }

    fn read<T: DeserializeOwned>(&self, path: &Path) -> Result<Option<T>> {
        match path.symlink_metadata() {
            Ok(metadata) => ensure!(metadata.is_file(), mismatch("invalid checkpoint metadata")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        let file = open_owned_file(&self.root, path)?;
        let mut bytes = Vec::new();
        file.take(METADATA_LIMIT + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= METADATA_LIMIT,
            mismatch("checkpoint metadata exceeds limit")
        );
        Ok(Some(
            serde_json::from_slice(&bytes).context(mismatch("invalid checkpoint metadata"))?,
        ))
    }
}

fn mismatch(reason: &str) -> DomainError {
    DomainError::new(
        ErrorCode::IndexCheckpointMismatch,
        format!("{reason}; run index build --full to rebuild"),
    )
}

fn ensure_directory(path: &Path) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => sync_dir(
            path.parent()
                .context("checkpoint directory has no parent")?,
        ),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            ensure!(
                path.symlink_metadata()?.is_dir(),
                mismatch("invalid checkpoint directory")
            );
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

fn is_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn sweep(root: &Path, active: &BTreeSet<String>, execute: bool) -> Result<Vec<String>> {
    let mut expired = vec![];
    let now = SystemTime::now();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let key = entry.file_name().to_string_lossy().into_owned();
        if !is_key(&key) || active.contains(&key) || !entry.file_type()?.is_dir() {
            continue;
        }
        if now
            .duration_since(entry.metadata()?.modified()?)
            .is_ok_and(|age| age >= TTL)
        {
            if execute {
                fs::remove_dir_all(entry.path())?;
            }
            expired.push(format!("{DIRECTORY}/{key}"));
        }
    }
    if execute && !expired.is_empty() {
        sync_dir(root)?;
    }
    Ok(expired)
}

fn bytes_below(root: &Path, depth: u8) -> Result<u64> {
    let mut bytes = 0u64;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() && depth > 0 {
            bytes = bytes.saturating_add(bytes_below(&entry.path(), depth - 1)?);
        } else if kind.is_file() {
            bytes = bytes.saturating_add(entry.metadata()?.len());
        }
    }
    Ok(bytes)
}

#[test]
fn checkpoint_reopens_complete_units_and_rejects_corruption() -> Result<()> {
    let home = tempfile::tempdir()?;
    let unit = AnalysisUnitId::from("test");
    let header = AnalysisHeader {
        mode: AnalysisMode::Full,
        baseline: String::new(),
        manifest: "inputs".into(),
        profile: "profile".into(),
        producer: "fixture".into(),
        replacements: vec![],
    };
    let archive = codeana_graph_io::archive::Builder::new(None, 1024, 10)?.seal()?;
    {
        let store = Store::open(home.path())?;
        let checkpoint = store.index_checkpoint("target", "checkout")?;
        checkpoint.begin("plan-one".into())?;
        assert!(checkpoint.unit(&unit)?.is_none());
        assert!(store.index_checkpoint("target", "checkout").is_err());
        checkpoint.save_unit(&unit, &header, &archive, &|| Ok(()))?;
    }
    let store = Store::open(home.path())?;
    let checkpoint = store.index_checkpoint("target", "checkout")?;
    assert!(checkpoint.begin("plan-two".into()).is_err());
    checkpoint.begin("plan-one".into())?;
    let (record, restored) = checkpoint.unit(&unit)?.context("saved unit missing")?;
    assert_eq!(record.manifest, header.manifest);
    assert!(restored.records()?.next().is_none());
    fs::write(restored.path(), b"BAD!")?;
    assert!(restored.records().is_err());
    checkpoint.clear()?;
    assert!(checkpoint.unit(&unit)?.is_none());
    Ok(())
}

#[test]
fn checkpoint_budget_and_expiration_respect_active_lease() -> Result<()> {
    let home = tempfile::tempdir()?;
    let store = Store::open(home.path())?;
    let checkpoint = store.index_checkpoint("target", "checkout")?;
    checkpoint.begin("plan".into())?;
    let pad = fs::File::create(checkpoint.dir.join("quota-fixture"))?;
    pad.set_len(HOME_LIMIT)?;
    let unit = AnalysisUnitId::from("test");
    let header = AnalysisHeader {
        mode: AnalysisMode::Full,
        baseline: String::new(),
        manifest: "inputs".into(),
        profile: "profile".into(),
        producer: "fixture".into(),
        replacements: vec![],
    };
    let archive = codeana_graph_io::archive::Builder::new(None, 1024, 10)?.seal()?;
    let error = checkpoint
        .save_unit(&unit, &header, &archive, &|| Ok(()))
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<DomainError>().unwrap().code,
        ErrorCode::DiskFull
    );
    assert!(checkpoint.unit(&unit)?.is_none());
    let spool = tempfile::tempdir()?;
    let id = "a".repeat(64);
    fs::write(spool.path().join(format!("{id}.offer")), b"batch")?;
    let error = checkpoint
        .save_batch(&unit, spool.path(), &id, &|| Ok(()))
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<DomainError>().unwrap().code,
        ErrorCode::DiskFull
    );
    checkpoint.restore_batches(&unit, spool.path(), &|| Ok(()))?;
    assert!(!spool.path().join(format!("{id}.restore")).exists());
    fs::File::open(&checkpoint.dir)?
        .set_modified(SystemTime::now() - TTL - Duration::from_secs(60))?;
    assert!(store.sweep_index_checkpoints(true)?.is_empty());
    let dir = checkpoint.dir.clone();
    drop(checkpoint);
    store.register_task(
        "pending",
        &TaskInput {
            request_id: "blocked".into(),
            ..Default::default()
        },
    )?;
    store.mark_pending("pending")?;
    drop(store.index_checkpoint("other", "checkout")?);
    assert!(store.sweep_index_checkpoints(true)?.is_empty());
    assert!(dir.exists());
    store.finish(
        "pending",
        &TaskResult::failure("DAEMON_RESTARTED", "interrupted", 1),
        &"terminal",
    )?;
    assert_eq!(store.sweep_index_checkpoints(true)?.len(), 1);
    assert!(!dir.exists());
    Ok(())
}
