//! Captured source/artifact bytes own and pin their spool independently of discovery.
use super::bounded_read;
use anyhow::{Context, Result, ensure};
use codeana_model::{DomainError, ErrorCode};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
/// Immutable task-owned capture; clones pin its private spool until all consumers finish.
#[derive(Debug, Clone)]
pub struct CapturedBlob {
    path: PathBuf,
    _spool: std::sync::Arc<tempfile::TempDir>,
}
impl AsRef<Path> for CapturedBlob {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}
impl CapturedBlob {
    pub fn read(&self, limit: usize) -> Result<Vec<u8>> {
        bounded_read(&self.path, limit)
    }
    pub(crate) fn reader(
        spool: &std::sync::Arc<tempfile::TempDir>,
        source: impl Read,
        limit: usize,
    ) -> Result<(Self, String, usize)> {
        let mut temporary = tempfile::NamedTempFile::new_in(spool.path())?;
        let (digest, size) = copy_and_hash(
            source.take((limit as u64).saturating_add(1)),
            &mut temporary,
        )?;
        ensure!(
            size <= limit,
            DomainError::new(ErrorCode::InputByteBudget, "")
        );
        let path = spool.path().join(&digest);
        if !path.exists() {
            make_readonly(temporary.as_file())?;
            temporary.persist(&path)?;
        }
        Ok((
            Self {
                path,
                _spool: spool.clone(),
            },
            digest,
            size,
        ))
    }

    /// Materialize a path in another private, read-only input view.
    pub fn materialize(&self, path: &Path, expected: &str) -> Result<()> {
        match std::fs::hard_link(&self.path, path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Err(error.into()),
            Err(_) => {
                let parent = path.parent().context("INPUT_PARENT_REQUIRED")?;
                let mut copy = tempfile::NamedTempFile::new_in(parent)?;
                let (digest, _) = copy_and_hash(std::fs::File::open(&self.path)?, &mut copy)?;
                ensure!(
                    digest == expected,
                    DomainError::new(ErrorCode::CaptureBlobHash, "")
                );
                make_readonly(copy.as_file())?;
                copy.persist_noclobber(path)?;
                Ok(())
            }
        }
    }
}

fn make_readonly(file: &std::fs::File) -> Result<()> {
    let mut permissions = file.metadata()?.permissions();
    permissions.set_readonly(true);
    file.set_permissions(permissions)?;
    Ok(())
}

fn copy_and_hash(mut source: impl Read, output: &mut impl Write) -> Result<(String, usize)> {
    let mut digest = Sha256::new();
    let mut size = 0usize;
    let mut buffer = [0; 64 << 10];
    loop {
        let count = source.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        output.write_all(&buffer[..count])?;
        digest.update(&buffer[..count]);
        size = size.checked_add(count).context("INPUT_SIZE_OVERFLOW")?;
    }
    Ok((format!("{:x}", digest.finalize()), size))
}
