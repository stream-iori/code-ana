//! Private application home and canonical project paths.
use anyhow::{Context, Result, ensure};
use codeana_model::{DomainError, ErrorCode};
use std::path::{Path, PathBuf};

pub fn default_home() -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os("HOME").context(codeana_model::DomainError::new(
            codeana_model::ErrorCode::HomeRequired,
            "",
        ))?,
    )
    .join(".code-ana"))
}
pub fn inspect_home(path: &Path) -> Result<Option<PathBuf>> {
    use std::os::unix::fs::MetadataExt;
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_dir(),
        DomainError::new(ErrorCode::HomeMustBeDirectory, "")
    );
    ensure!(
        // SAFETY: geteuid takes no pointers or arguments and has no caller preconditions.
        metadata.uid() == unsafe { libc::geteuid() },
        DomainError::new(ErrorCode::HomeOwnerMismatch, "")
    );
    Ok(Some(path.canonicalize()?))
}

pub fn private_home(path: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let home = if let Some(home) = inspect_home(path)? {
        home
    } else {
        std::fs::create_dir_all(path)?;
        inspect_home(path)?.context("application home disappeared")?
    };
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))?;
    Ok(home)
}

/// Canonicalize the existing ancestor so deleted checkouts retain their registered identity.
pub fn project_path(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    if absolute.exists() {
        return Ok(absolute.canonicalize()?);
    }
    let mut ancestor = absolute.as_path();
    let mut tail = Vec::new();
    while !ancestor.exists() {
        tail.push(
            ancestor
                .file_name()
                .context(codeana_model::DomainError::new(
                    codeana_model::ErrorCode::InvalidProjectPath,
                    "",
                ))?
                .to_owned(),
        );
        ancestor = ancestor.parent().context(codeana_model::DomainError::new(
            codeana_model::ErrorCode::InvalidProjectPath,
            "",
        ))?;
    }
    let mut resolved = ancestor.canonicalize()?;
    for part in tail.into_iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}
