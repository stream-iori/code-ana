//! File I/O is bounded independently of the short GC/catalog coordination lock.
use super::{Clock, Coordination, Store, diagnostics, durable_write, sync_dir};
use anyhow::{Context, Result, ensure};
use codeana_model::{
    BlobInstallPolicy, DomainError, ErrorCode, VerifiedSource, hash, hash_file, new_id, now,
    source_metrics,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Condvar;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const COMPRESSED_SUFFIX: &str = ".zst";
const MAX_TEXT_BLOB: u64 = 32 << 20;

pub(super) fn archive_hash(name: &str) -> Option<&str> {
    let hash = name.strip_suffix(COMPRESSED_SUFFIX).unwrap_or(name);
    (hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(hash)
}

fn compress_text(bytes: &[u8]) -> Result<Option<Vec<u8>>> {
    // Objects that fit in one file-system block keep the raw representation.
    if bytes.len() <= 4096
        || bytes.len() as u64 > MAX_TEXT_BLOB
        || std::str::from_utf8(bytes).is_err()
        || bytes.contains(&0)
    {
        return Ok(None);
    }
    let compressed = zstd::bulk::compress(bytes, 3)?;
    Ok((compressed.len().div_ceil(4096) < bytes.len().div_ceil(4096)).then_some(compressed))
}
// Preserve the existing encoding and validate the actual temporary file before rename.
fn repair_archive(
    path: &Path,
    compressed: bool,
    source: &Path,
    expected: &str,
    size: u64,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        DomainError::new(ErrorCode::CorruptBlob, expected)
    );
    let parent = path.parent().context("archive directory")?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    let mut input = std::fs::File::open(source)?.take(size.saturating_add(1));
    let mut copy = |out: &mut dyn Write| -> Result<()> {
        let mut buf = [0u8; 65536];
        loop {
            check()?;
            let count = input.read(&mut buf)?;
            if count == 0 {
                break;
            }
            out.write_all(&buf[..count])?;
        }
        Ok(())
    };
    if compressed {
        ensure!(
            size <= MAX_TEXT_BLOB,
            DomainError::new(ErrorCode::BlobHashMismatch, expected)
        );
        let mut encoder = zstd::stream::write::Encoder::new(tmp.as_file_mut(), 3)?;
        copy(&mut encoder)?;
        encoder.finish()?;
    } else {
        copy(tmp.as_file_mut())?;
    }
    let file = tmp.reopen()?;
    let mut reader: Box<dyn Read> = if compressed {
        let mut decoder = zstd::stream::read::Decoder::new(file)?;
        decoder.window_log_max(25)?;
        Box::new(decoder)
    } else {
        Box::new(file)
    };
    let mut digest = Sha256::new();
    let mut total = 0u64;
    let mut buf = [0u8; 65536];
    loop {
        check()?;
        let count = reader.read(&mut buf)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        digest.update(&buf[..count]);
    }
    ensure!(
        total == size && format!("{:x}", digest.finalize()) == expected,
        DomainError::new(ErrorCode::BlobHashMismatch, expected)
    );
    tmp.as_file().sync_all()?;
    check()?;
    tmp.persist(path)?;
    sync_dir(parent)?;
    Ok(())
}

#[derive(Default)]
pub(super) struct IoLimit {
    active: Mutex<usize>,
    writers: [Mutex<()>; 32],
    ready: Condvar,
}
struct IoPermit<'a>(&'a IoLimit);
impl IoLimit {
    fn acquire(&self) -> IoPermit<'_> {
        let mut n = self.active.lock().unwrap();
        while *n >= 2 {
            n = self.ready.wait(n).unwrap();
        }
        *n += 1;
        IoPermit(self)
    }
}
impl Drop for IoPermit<'_> {
    fn drop(&mut self) {
        *self.0.active.lock().unwrap() -= 1;
        self.0.ready.notify_one();
    }
}
pub struct BlobPins {
    hashes: Vec<String>,
    coord: Arc<Mutex<Coordination>>,
}
/// Proof that every listed blob is installed, verified and pinned in this store.
pub struct InstalledBlobs(BlobPins);

impl InstalledBlobs {
    pub(super) fn contains(&self, store: &Store, hash: &str) -> bool {
        Arc::ptr_eq(&self.0.coord, &store.coord)
            && self
                .0
                .hashes
                .binary_search_by(|entry| entry.as_str().cmp(hash))
                .is_ok()
    }
}

impl Drop for BlobPins {
    fn drop(&mut self) {
        let mut lock = self.coord.lock().unwrap();
        for hash in &self.hashes {
            if let Some(n) = lock.active_blobs.get_mut(hash) {
                *n -= 1;
                if *n == 0 {
                    lock.active_blobs.remove(hash);
                }
            }
        }
    }
}
impl Store {
    pub fn pin_blobs<'a>(&self, hashes: impl IntoIterator<Item = &'a String>) -> BlobPins {
        let hashes = hashes
            .into_iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let _roots = self.blob_gate.read().unwrap();
        let mut lock = self.coord.lock().unwrap();
        for h in &hashes {
            *lock.active_blobs.entry(h.clone()).or_default() += 1;
        }
        BlobPins {
            hashes,
            coord: self.coord.clone(),
        }
    }
    pub fn put_blobs(&self, blobs: &BTreeMap<String, Vec<u8>>) -> Result<()> {
        let _pins = self.pin_blobs(blobs.keys());
        self.coord
            .lock()
            .unwrap()
            .staged_blobs
            .extend(blobs.keys().cloned().map(|h| (h, now())));
        for (h, b) in blobs {
            let _io = self.blob_io.acquire();
            ensure!(
                hash(b) == *h,
                DomainError::new(ErrorCode::BlobHashMismatch, "")
            );
            if self.archived_path(h)?.is_some() {
                self.verify_archived_blob(h, b.len() as u64, &|| Ok(()))?;
            } else if self.blob_compression
                && let Some(encoded) = compress_text(b)?
            {
                durable_write(&self.blob_paths(h)[1], &encoded)?;
            } else {
                durable_write(&self.blob_paths(h)[0], b)?;
            }
        }
        if !blobs.is_empty() {
            sync_dir(&self.home.join("blobs"))?;
        }
        Ok(())
    }
    pub fn put_blob_files<T: AsRef<Path> + Sync>(&self, blobs: &BTreeMap<String, T>) -> Result<()> {
        BlobInstaller {
            store: self,
            captured: None,
        }
        .install(blobs, &|| Ok(()))
        .map(drop)
    }

    /// Paths must be task-owned, read-only capture files named by their verified SHA-256.
    pub fn install_captured_blobs<T: AsRef<Path> + Sync>(
        &self,
        blobs: &BTreeMap<String, T>,
        policy: &BlobInstallPolicy,
        check: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<InstalledBlobs> {
        BlobInstaller {
            store: self,
            captured: Some(policy),
        }
        .install(blobs, check)
        .map_err(crate::index_db::disk_error)
    }
}

/// Only verified, frozen captures may supply a repair policy.
struct BlobInstaller<'a> {
    store: &'a Store,
    captured: Option<&'a BlobInstallPolicy>,
}

impl BlobInstaller<'_> {
    fn repair_project(&self) -> Option<&str> {
        match self.captured? {
            BlobInstallPolicy::Preserve => None,
            BlobInstallPolicy::RepairMatching { project } => Some(project),
        }
    }

    fn install<T: AsRef<Path> + Sync>(
        &self,
        blobs: &BTreeMap<String, T>,
        check: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<InstalledBlobs> {
        check()?;
        let pins = self.store.pin_blobs(blobs.keys());
        if self.captured.is_none() {
            self.store
                .coord
                .lock()
                .unwrap()
                .staged_blobs
                .extend(blobs.keys().cloned().map(|h| (h, now())));
        }
        let repaired = AtomicUsize::new(0);
        let trace = diagnostics::current();
        let entries = blobs.iter().collect::<Vec<_>>();
        let next = AtomicUsize::new(0);
        let failed = AtomicBool::new(false);
        let diagnostics = codeana_contracts::performance::Capture::current();
        std::thread::scope(|scope| -> Result<()> {
            let handles = (0..2.min(entries.len()))
                .map(|_| {
                    scope.spawn(|| {
                        let result = diagnostics.sync(|| -> Result<()> {
                            while !failed.load(Ordering::Relaxed) {
                                check()?;
                                let Some((hash, source)) =
                                    entries.get(next.fetch_add(1, Ordering::Relaxed))
                                else {
                                    break;
                                };
                                let _io = self.store.blob_io.acquire();
                                if failed.load(Ordering::Relaxed) {
                                    break;
                                }
                                check()?;
                                if self.put_blob_file(hash, source.as_ref(), check)? {
                                    repaired.fetch_add(1,Ordering::Relaxed);
                                    trace.event("blob_repaired",Some("archive"),Clock::start(),
                                        serde_json::json!({"project":self.repair_project(),"hash":hash}));
                                }
                            }
                            Ok(())
                        });
                        if result.is_err() {
                            failed.store(true, Ordering::Relaxed);
                        }
                        result
                    })
                })
                .collect::<Vec<_>>();
            let mut failure = None;
            for handle in handles {
                match handle.join() {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        failure.get_or_insert(e);
                    }
                    Err(_) => {
                        failure.get_or_insert_with(|| anyhow::anyhow!("BLOB_IO_PANIC"));
                    }
                }
            }
            if let Some(e) = failure {
                return Err(e);
            }
            Ok(())
        })?;
        check()?;
        if !blobs.is_empty() {
            sync_dir(&self.store.home.join("blobs"))?;
        }
        if let Some(project) = self.repair_project() {
            trace.event(
                "blob_repair_summary",
                Some("archive"),
                Clock::start(),
                serde_json::json!({"project":project,"repaired":repaired.load(Ordering::Relaxed)}),
            );
        }
        Ok(InstalledBlobs(pins))
    }
    fn put_blob_file(
        &self,
        expected: &str,
        source: &Path,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<bool> {
        let captured = self.captured.is_some();
        use codeana_contracts::performance::{Metric, measure};
        ensure!(
            expected.len() == 64 && expected.bytes().all(|b| b.is_ascii_hexdigit()),
            DomainError::new(ErrorCode::InvalidBlobId, "")
        );
        let stripe =
            u8::from_str_radix(&expected[..2], 16)? as usize % self.store.blob_io.writers.len();
        let _writer = self.store.blob_io.writers[stripe].lock().unwrap();
        check()?;
        let [destination, compressed] = self.store.blob_paths(expected);
        let metadata = std::fs::symlink_metadata(source)?;
        let size = metadata.len();
        if captured {
            ensure!(
                metadata.is_file()
                    && metadata.permissions().readonly()
                    && source.file_name().is_some_and(|name| name == expected),
                DomainError::new(
                    ErrorCode::BlobHashMismatch,
                    "expected immutable captured input"
                )
            );
        }
        let verify_existing = || -> Result<()> {
            measure(Metric::BlobHash, size, false, || {
                self.store.verify_archived_blob(expected, size, check)
            })
        };
        if let Some((path, encoded)) = self.store.archived_path(expected)? {
            if let Err(error) = verify_existing() {
                if captured
                    && self.repair_project().is_some()
                    && matches!(
                        error.downcast_ref::<DomainError>().map(|e| &e.code),
                        Some(ErrorCode::CorruptBlob | ErrorCode::SourceHashMismatch)
                    )
                {
                    repair_archive(&path, encoded, source, expected, size, check)?;
                    return Ok(true);
                }
                return Err(error.context(format!("archive hash={expected}")));
            }
            if !captured {
                ensure!(
                    hash_file(source)? == expected,
                    DomainError::new(ErrorCode::BlobHashMismatch, "")
                );
            }
            return Ok(false);
        }
        if self.store.blob_compression && size > 4096 && size <= MAX_TEXT_BLOB {
            let mut bytes = Vec::new();
            std::fs::File::open(source)?
                .take(size + 1)
                .read_to_end(&mut bytes)?;
            if let Some(encoded) = compress_text(&bytes)? {
                ensure!(
                    bytes.len() as u64 == size && (captured || hash(&bytes) == expected),
                    DomainError::new(ErrorCode::BlobHashMismatch, "")
                );
                check()?;
                measure(Metric::BlobFileSync, encoded.len() as u64, false, || {
                    durable_write(&compressed, &encoded)
                })?;
                return Ok(false);
            }
        }
        if captured {
            measure(
                Metric::BlobFileSync,
                std::fs::metadata(source)?.len(),
                false,
                || std::fs::File::open(source)?.sync_all(),
            )?;
            match std::fs::hard_link(source, &destination) {
                Ok(()) => return Ok(false),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    return verify_existing().map(|_| false);
                }
                Err(_) => {} // Same-filesystem links are preferred; copy on unsupported filesystems.
            }
        }
        let temporary = destination.with_file_name(new_id("write"));
        let result = (|| -> Result<()> {
            let mut input = std::fs::File::open(source)?;
            let mut output = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&temporary)?;
            let digest = measure(
                Metric::BlobCopy,
                input.metadata()?.len(),
                false,
                || -> Result<_> {
                    let mut digest = Sha256::new();
                    let mut buffer = [0u8; 65536];
                    loop {
                        check()?;
                        let n = input.read(&mut buffer)?;
                        if n == 0 {
                            break;
                        }
                        digest.update(&buffer[..n]);
                        output.write_all(&buffer[..n])?;
                    }
                    Ok(format!("{:x}", digest.finalize()))
                },
            )?;
            ensure!(
                digest == expected,
                DomainError::new(ErrorCode::BlobHashMismatch, "")
            );
            measure(
                Metric::BlobFileSync,
                output.metadata()?.len(),
                false,
                || output.sync_all(),
            )?;
            // A racing installer for the same hash has verified identical content.
            std::fs::rename(&temporary, &destination)?;
            Ok(())
        })();
        let _ = std::fs::remove_file(&temporary);
        result.map(|_| false)
    }
}

impl Store {
    pub fn blob(&self, h: &str) -> Result<Vec<u8>> {
        self.blob_bounded(h, u64::MAX - 1)
    }
    pub fn blob_bounded(&self, h: &str, limit: u64) -> Result<Vec<u8>> {
        Ok(self.verified_blob_bounded(h, limit)?.into_bytes())
    }

    pub(super) fn blob_paths(&self, hash: &str) -> [PathBuf; 2] {
        let directory = self.home.join("blobs");
        [
            directory.join(hash),
            directory.join(format!("{hash}{COMPRESSED_SUFFIX}")),
        ]
    }

    fn archived_path(&self, hash: &str) -> Result<Option<(PathBuf, bool)>> {
        let [raw, compressed] = self.blob_paths(hash);
        if raw.try_exists()? {
            return Ok(Some((raw, false)));
        }
        Ok(compressed.try_exists()?.then_some((compressed, true)))
    }

    fn open_blob(&self, h: &str, limit: u64) -> Result<(impl Read, u64)> {
        ensure!(
            h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()),
            DomainError::new(ErrorCode::InvalidBlobId, "")
        );
        let (path, compressed) = self
            .archived_path(h)?
            .ok_or_else(|| DomainError::new(ErrorCode::CorruptBlob, "archived body missing"))?;
        let file = std::fs::File::open(path)?;
        ensure!(
            file.metadata()?.len() <= limit,
            DomainError::new(ErrorCode::SourceHashMismatch, "blob read limit")
        );
        let (stream, limit): (Box<dyn Read>, u64) = if compressed {
            let mut decoder = zstd::stream::read::Decoder::new(file)
                .map_err(|error| DomainError::new(ErrorCode::CorruptBlob, error.to_string()))?;
            decoder.window_log_max(25)?;
            (Box::new(decoder), limit.min(MAX_TEXT_BLOB))
        } else {
            (Box::new(file), limit)
        };
        Ok((stream.take(limit.saturating_add(1)), limit))
    }

    pub(super) fn verify_archived_blob(
        &self,
        hash: &str,
        size: u64,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        let (mut input, limit) = self.open_blob(hash, size)?;
        let mut digest = Sha256::new();
        let mut length = 0;
        let mut buffer = [0u8; 65536];
        loop {
            check()?;
            let count = input
                .read(&mut buffer)
                .map_err(|error| DomainError::new(ErrorCode::CorruptBlob, error.to_string()))?;
            if count == 0 {
                break;
            }
            length += count as u64;
            digest.update(&buffer[..count]);
        }
        ensure!(
            length <= limit && length == size && format!("{:x}", digest.finalize()) == hash,
            DomainError::new(ErrorCode::CorruptBlob, "")
        );
        Ok(())
    }

    pub fn verified_blob_bounded(&self, h: &str, limit: u64) -> Result<VerifiedSource> {
        let mut b = Vec::new();
        let (mut input, limit) = self.open_blob(h, limit)?;
        input
            .read_to_end(&mut b)
            .map_err(|error| DomainError::new(ErrorCode::CorruptBlob, error.to_string()))?;
        ensure!(
            b.len() as u64 <= limit,
            DomainError::new(ErrorCode::SourceHashMismatch, "blob read limit")
        );
        source_metrics::read(b.len());
        Ok(VerifiedSource::verify(
            b,
            h,
            DomainError::new(ErrorCode::CorruptBlob, ""),
        )?)
    }
}

#[cfg(test)]
mod codec_tests {
    use super::*;
    use codeana_model::{Manifest, SourceUnit};

    #[test]
    fn repair_is_explicit_atomic_and_rejects_different_frozen_bytes() -> Result<()> {
        let home = tempfile::tempdir()?;
        let store = Store::open(home.path())?;
        for data in [
            b"short text".to_vec(),
            "text line\n".repeat(4096).into_bytes(),
        ] {
            let id = hash(&data);
            let source = home.path().join(&id);
            let input = BTreeMap::from([(id.clone(), source.clone())]);
            store.put_blobs(&BTreeMap::from([(id.clone(), data.clone())]))?;
            let (path, compressed) = store.archived_path(&id)?.unwrap();
            assert_eq!(compressed, data.len() > 4096);
            std::fs::write(&path, b"bad")?;
            let repair = BlobInstallPolicy::RepairMatching {
                project: "project".into(),
            };
            for valid in [false, true] {
                if source.exists() {
                    std::fs::remove_file(&source)?;
                }
                let bad = vec![42; data.len()];
                std::fs::write(&source, if valid { &data } else { &bad })?;
                let mut permissions = source.metadata()?.permissions();
                permissions.set_readonly(true);
                std::fs::set_permissions(&source, permissions)?;
                assert!(
                    store
                        .install_captured_blobs(&input, &BlobInstallPolicy::Preserve, &|| Ok(()))
                        .is_err()
                );
                if !valid {
                    assert!(
                        store
                            .install_captured_blobs(&input, &repair, &|| Ok(()))
                            .is_err()
                    );
                    assert_eq!(std::fs::read(&path)?, b"bad");
                }
            }
            std::thread::scope(|scope| -> Result<()> {
                let a = scope.spawn(|| store.install_captured_blobs(&input, &repair, &|| Ok(())));
                let b = scope.spawn(|| store.install_captured_blobs(&input, &repair, &|| Ok(())));
                let _pins = (a.join().unwrap()?, b.join().unwrap()?);
                store.gc(true)?;
                assert_eq!(store.blob(&id)?, data);
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn raw_and_compressed_blobs_use_the_original_identity_and_read_limit() -> Result<()> {
        let home = tempfile::tempdir()?;
        let store = Store::open(home.path())?;
        let text = "源😀\r\n".repeat(2048).into_bytes();
        let binary = vec![0; 16384];
        let text_hash = hash(&text);
        let binary_hash = hash(&binary);
        let paths = BTreeMap::from([
            (text_hash.clone(), text.clone()),
            (binary_hash.clone(), binary),
        ]);
        store.put_blobs(&paths)?;
        store.put_blobs(&paths)?;
        let [raw, compressed] = store.blob_paths(&text_hash);
        assert!(!raw.exists());
        assert!(compressed.metadata()?.len() < text.len() as u64);
        assert!(store.blob_paths(&binary_hash)[0].exists());
        assert_eq!(store.blob_bounded(&text_hash, text.len() as u64)?, text);
        assert_eq!(
            store
                .blob_bounded(&text_hash, 4096)
                .unwrap_err()
                .downcast::<DomainError>()?
                .code,
            ErrorCode::SourceHashMismatch
        );
        std::fs::write(compressed, b"invalid compressed frame")?;
        let store = Store::open(home.path())?.with_blob_compression(false);
        assert_eq!(
            store
                .blob(&text_hash)
                .unwrap_err()
                .downcast::<DomainError>()?
                .code,
            ErrorCode::CorruptBlob
        );
        assert_eq!(
            store
                .put_blobs(&paths)
                .unwrap_err()
                .downcast::<DomainError>()?
                .code,
            ErrorCode::CorruptBlob
        );
        assert!(!raw.exists());
        Ok(())
    }

    #[test]
    fn auto_skips_small_binary_and_low_savings_bodies() -> Result<()> {
        let mut state = 173_u32;
        let noisy: Vec<_> = (0..8192)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                32 + (state % 95) as u8
            })
            .collect();
        for raw in [vec![b'a'; 4096], vec![0; 8192], vec![255; 8192], noisy] {
            assert!(compress_text(&raw)?.is_none());
        }
        assert!(compress_text(&vec![b'a'; 4097])?.is_some());
        Ok(())
    }

    #[test]
    fn blob_writers_follow_the_policy_for_new_hashes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let inputs = ["memory", "file archive", "indexed source"].map(|label| {
            let bytes = format!("{label} 源😀\r\n").repeat(1024).into_bytes();
            (hash(&bytes), bytes)
        });
        let [
            (memory_hash, bytes),
            (file_hash, file),
            (captured_hash, captured),
        ] = &inputs;
        let path = temp.path().join("input.txt");
        std::fs::write(&path, file)?;
        let captured_path = temp.path().join(captured_hash);
        std::fs::write(&captured_path, captured)?;
        let mut permissions = captured_path.metadata()?.permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&captured_path, permissions)?;
        for enabled in [true, false] {
            let home = tempfile::tempdir()?;
            let store = Store::open(home.path())?.with_blob_compression(enabled);
            store.put_blobs(&BTreeMap::from([(memory_hash.clone(), bytes.clone())]))?;
            store.put_blob_files(&BTreeMap::from([(file_hash.clone(), &path)]))?;
            store.install_captured_blobs(
                &BTreeMap::from([(captured_hash.clone(), &captured_path)]),
                &BlobInstallPolicy::Preserve,
                &|| Ok(()),
            )?;
            for (digest, original) in &inputs {
                let [raw, compressed] = store.blob_paths(digest);
                assert_eq!(raw.is_file(), !enabled);
                assert_eq!(compressed.is_file(), enabled);
                assert_eq!(&store.blob(digest)?, original);
            }
        }
        Ok(())
    }

    #[test]
    fn mode_changes_reuse_hashes_and_preserve_graph_archives() -> Result<()> {
        let home = tempfile::tempdir()?;
        let compressed = "original text\n".repeat(1024).into_bytes();
        let raw = "new text\r\n".repeat(1024).into_bytes();
        let compressed_hash = hash(&compressed);
        let raw_hash = hash(&raw);
        let store = Store::open(home.path())?;
        store.put_blobs(&BTreeMap::from([(
            compressed_hash.clone(),
            compressed.clone(),
        )]))?;
        drop(store);

        let store = Store::open(home.path())?.with_blob_compression(false);
        let files = BTreeMap::from([
            (compressed_hash.clone(), compressed),
            (raw_hash.clone(), raw),
        ]);
        store.put_blobs(&files)?;
        let manifest = Manifest {
            files: files
                .iter()
                .enumerate()
                .map(|(index, (digest, bytes))| SourceUnit {
                    path: format!("{index}.txt"),
                    hash: digest.clone(),
                    size: bytes.len() as u64,
                    module: String::new(),
                    world: "files".into(),
                    scope: "RESOURCE".into(),
                    language: String::new(),
                    auxiliary: false,
                })
                .collect(),
        };
        let mut revision = crate::tests::revision();
        revision.manifest = manifest;
        let mut analysis = crate::tests::result();
        analysis.manifest = revision.manifest.id();
        let first = store.publish(revision, &analysis, "", "archived")?;
        drop(store);

        let store = Store::open(home.path())?;
        store.put_blobs(&files)?;
        let [first_raw, first_compressed] = store.blob_paths(&compressed_hash);
        let [second_raw, second_compressed] = store.blob_paths(&raw_hash);
        store.coord.lock().unwrap().staged_blobs.clear();
        assert!(store.gc(true)?.blobs.is_empty());
        assert!(first_compressed.is_file() && second_raw.is_file());
        assert!(!first_raw.exists() && !second_compressed.exists());
        for (digest, bytes) in &files {
            assert_eq!(&store.blob(digest)?, bytes);
        }
        store.publish(
            crate::tests::revision(),
            &crate::tests::result(),
            &first.id,
            "empty",
        )?;
        assert_eq!(
            store.gc(true)?.blobs,
            files.keys().cloned().collect::<Vec<_>>()
        );
        assert!(!first_compressed.exists() && !second_raw.exists());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_hash_remains_pinned_until_last_owner_and_gc_can_run_during_io() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path())?;
        let bytes = b"shared".to_vec();
        let hash = hash(&bytes);
        store.put_blobs(&BTreeMap::from([(hash.clone(), bytes)]))?;
        let first = store.pin_blobs([&hash]);
        let second = store.pin_blobs([&hash]);
        store.coord.lock().unwrap().staged_blobs.clear();
        std::thread::scope(|scope| scope.spawn(|| store.gc(true)).join().unwrap()).map(|_| ())?;
        drop(first);
        store.gc(true)?;
        assert!(store.home.join("blobs").join(&hash).exists());
        drop(second);
        store.gc(true)?;
        assert!(!store.home.join("blobs").join(&hash).exists());
        Ok(())
    }
    #[test]
    fn same_hash_file_batches_are_safe_under_concurrent_gc() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(&directory.path().join("home"))?;
        let file = directory.path().join("source");
        let bytes = vec![42; 1 << 20];
        std::fs::write(&file, &bytes)?;
        let hash = hash(&bytes);
        let blobs = BTreeMap::from([(hash.clone(), file)]);
        let _pins = store.pin_blobs(blobs.keys());
        std::thread::scope(|scope| -> Result<()> {
            let one = scope.spawn(|| store.put_blob_files(&blobs));
            let two = scope.spawn(|| store.put_blob_files(&blobs));
            store.gc(true)?;
            one.join().unwrap()?;
            two.join().unwrap()?;
            Ok(())
        })?;
        assert_eq!(store.blob(&hash)?, bytes);
        Ok(())
    }
}
