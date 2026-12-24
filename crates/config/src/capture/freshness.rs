//! Refresh compares live input witnesses with the published version's proof.
use super::{
    Capture, CaptureCancellation, CaptureReader, Effective, ObservationSet, ResolutionObservation,
    ResolvedContext,
};
use anyhow::{Context, Result, ensure};
use codeana_model::{IndexSource, InputWitness, Manifest, digest, safe_path};
use std::collections::BTreeSet;
use std::path::Path;

fn visible_controls(effective: &Effective) -> impl Iterator<Item = &ResolvedContext> {
    std::iter::once(&effective.context).chain(
        effective
            .input_units
            .iter()
            .filter_map(|unit| unit.context.as_ref()),
    )
}

pub(super) fn python_name(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|s| s.to_str()),
        Some("py" | "pyi")
    ) || path.file_name().is_some_and(|name| name == "py.typed")
}

pub(super) fn python_skip(name: &std::ffi::OsStr) -> bool {
    matches!(
        name.to_str(),
        Some(
            ".venv"
                | "venv"
                | ".git"
                | ".code-ana"
                | "__pycache__"
                | ".mypy_cache"
                | ".pytest_cache"
                | ".ruff_cache"
                | "target"
                | "node_modules"
        )
    )
}

pub(super) fn directory_digest(entries: &[(String, String)]) -> String {
    let entries = entries
        .iter()
        .filter(|(name, _)| !name.eq_ignore_ascii_case(".code-ana"))
        .collect::<Vec<_>>();
    digest(&entries)
}

pub(super) fn inventory_digest(
    root: &Path,
    effective: &Effective,
    observations: &ObservationSet,
) -> String {
    let external = observations
        .iter()
        .filter_map(|obs| match obs {
            ResolutionObservation::File { path, sha256, .. } if !path.starts_with(root) => {
                Some((path, sha256))
            }
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    digest(&(
        visible_controls(effective)
            .map(|c| &c.config_digest)
            .collect::<Vec<_>>(),
        external,
    ))
}

pub fn check_witness(
    root: &Path,
    reader: &mut CaptureReader,
    witness: &InputWitness,
    cancel: &CaptureCancellation,
) -> Result<bool> {
    let relative = match witness {
        InputWitness::File { path, .. }
        | InputWitness::Directory { path, .. }
        | InputWitness::Entry { path, .. }
        | InputWitness::Link { path, .. }
        | InputWitness::PythonInventory { path, .. } => path,
    };
    ensure!(
        relative.is_empty() || safe_path(relative),
        "INVALID_INPUT_WITNESS"
    );
    let path = root.join(relative);
    Ok(match witness {
        InputWitness::File { sha256, .. } => reader.digest(&path, 32 << 20)? != *sha256,
        InputWitness::Directory { entries, .. } => {
            directory_digest(&reader.directory_copy(&path)?) != *entries
        }
        InputWitness::Entry { expected, .. } => {
            reader.entry_kind(&path)?.map(|v| format!("{v:?}")) != *expected
        }
        InputWitness::Link { target, .. } => {
            let parent = path.parent().context("INPUT_LINK_PARENT")?;
            ensure!(
                parent.canonicalize()? == parent && parent.starts_with(root),
                "INPUT_LINK_PARENT"
            );
            std::fs::read_link(path)? != Path::new(target)
        }
        InputWitness::PythonInventory { files, .. } => {
            python_inventory(root, &path, cancel)? != *files
        }
    })
}

pub(super) fn witnesses(
    root: &Path,
    effective: &Effective,
    manifest: &Manifest,
    observations: &ObservationSet,
) -> Vec<InputWitness> {
    let preparation = manifest
        .files
        .iter()
        .filter(|file| file.scope == "PREPARATION")
        .map(|file| file.path.as_str())
        .collect::<BTreeSet<_>>();
    let directories = visible_controls(effective)
        .filter_map(ResolvedContext::typescript_inputs)
        .flat_map(|input| &input.contexts)
        .flat_map(|context| &context.directories)
        .filter(|directory| directory.listing_complete)
        .map(|directory| Path::new(&directory.path))
        .collect::<BTreeSet<_>>();
    let relative = |path: &Path| {
        let relative = path.strip_prefix(root).ok()?.to_str()?;
        (relative.is_empty() || safe_path(relative)).then(|| relative.to_owned())
    };
    let go_roots = visible_controls(effective)
        .filter_map(ResolvedContext::go_inputs)
        .map(|i| {
            if i.root == "." {
                root.to_owned()
            } else {
                root.join(&i.root)
            }
        })
        .collect::<Vec<_>>();
    let mut proof = observations
        .iter()
        .filter_map(|observation| match observation {
            ResolutionObservation::File { path, sha256, .. } => {
                let path = relative(path)?;
                (!preparation.contains(path.as_str())).then(|| InputWitness::File {
                    path,
                    sha256: sha256.clone(),
                })
            }
            ResolutionObservation::Directory { path, entries }
                if directories.contains(path.as_path())
                    || go_roots.iter().any(|r| {
                        path.starts_with(r) && !path.starts_with(root.join(".code-ana"))
                    }) =>
            {
                Some(InputWitness::Directory {
                    path: relative(path)?,
                    entries: directory_digest(entries),
                })
            }
            ResolutionObservation::Missing { path } => Some(InputWitness::Entry {
                path: relative(path)?,
                expected: None,
            }),
            ResolutionObservation::Entry { path, entry } => Some(InputWitness::Entry {
                path: relative(path)?,
                expected: entry.map(|kind| format!("{kind:?}")),
            }),
            ResolutionObservation::Link { path, target, .. } => Some(InputWitness::Link {
                path: relative(path)?,
                target: target.to_str()?.into(),
            }),
            _ => None,
        })
        .collect::<Vec<_>>();
    let mut roots = BTreeSet::new();
    for input in visible_controls(effective).filter_map(ResolvedContext::python_inputs) {
        for source in input.roots.iter().filter(|source| source.publish) {
            let paths = source
                .files
                .iter()
                .map(|file| file.path.as_str())
                .collect::<BTreeSet<_>>();
            let path = if source.path == "." {
                String::new()
            } else {
                source.path.clone()
            };
            let files = digest(&paths);
            if roots.insert((path.clone(), files.clone())) {
                proof.push(InputWitness::PythonInventory { path, files });
            }
        }
    }
    proof
}

fn python_inventory(root: &Path, requested: &Path, cancel: &CaptureCancellation) -> Result<String> {
    ensure!(
        requested.canonicalize()? == requested && requested.starts_with(root),
        "PYTHON_INPUT_PATH"
    );
    let mut files = BTreeSet::new();
    let walker = walkdir::WalkDir::new(requested)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| entry.depth() == 0 || !python_skip(entry.file_name()));
    for (count, entry) in walker.enumerate() {
        ensure!(
            count < 100_000 && !cancel(),
            "PYTHON_INPUT_VERIFICATION_BUDGET"
        );
        let entry = entry?;
        if python_name(entry.path()) && entry.file_type().is_file() {
            let relative = entry
                .path()
                .strip_prefix(requested)?
                .to_str()
                .context("PYTHON_SOURCE_PATH")?;
            files.insert(relative.to_owned());
        }
    }
    Ok(digest(&files))
}

pub fn python_inventory_changed(capture: &Capture, cancel: &CaptureCancellation) -> bool {
    capture.index_source.inputs.iter().any(|input| match input {
        InputWitness::PythonInventory { path, files } => {
            python_inventory(&capture.root, &capture.root.join(path), cancel)
                .is_ok_and(|actual| actual != *files)
        }
        _ => false,
    })
}

pub fn inputs_changed(
    root: &Path,
    source: &IndexSource,
    cancel: &CaptureCancellation,
) -> Result<bool> {
    if cancel() {
        return Ok(false);
    }
    let root = root.canonicalize()?;
    let spool = std::sync::Arc::new(tempfile::tempdir()?);
    let mut reader = CaptureReader::new(
        &root,
        spool,
        std::time::Instant::now(),
        std::time::Duration::from_secs(120),
        None,
        Some(cancel.clone()),
    )?;
    for witness in &source.inputs {
        if cancel() {
            return Ok(false);
        }
        let changed = check_witness(&root, &mut reader, witness, cancel).unwrap_or_else(|err| {
            err.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        });
        if changed && !cancel() {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_model::hash_file;

    #[test]
    fn structural_witnesses_distinguish_changes_from_incomplete_proof() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let root = workspace.path().canonicalize()?;
        let dir = root.join("pkg");
        std::fs::create_dir(&dir)?;
        std::fs::write(dir.join("one.py"), "pass")?;
        let cancel: CaptureCancellation = std::sync::Arc::new(|| false);
        let inventory = python_inventory(&root, &dir, &cancel)?;
        let spool = std::sync::Arc::new(tempfile::tempdir()?);
        let mut reader = CaptureReader::new(
            &root,
            spool,
            std::time::Instant::now(),
            std::time::Duration::from_secs(30),
            None,
            Some(cancel.clone()),
        )?;
        let listing = directory_digest(&reader.directory_copy(&dir)?);
        let link = root.join("source.py");
        std::os::unix::fs::symlink("pkg/one.py", &link)?;
        let changed = |witness| {
            inputs_changed(
                &root,
                &IndexSource {
                    inputs: vec![witness],
                    ..Default::default()
                },
                &cancel,
            )
        };
        let directory = || InputWitness::Directory {
            path: "pkg".into(),
            entries: listing.clone(),
        };
        let inventory = || InputWitness::PythonInventory {
            path: "pkg".into(),
            files: inventory.clone(),
        };
        let link_proof = || InputWitness::Link {
            path: "source.py".into(),
            target: "pkg/one.py".into(),
        };
        assert!(!changed(directory())? && !changed(inventory())? && !changed(link_proof())?);
        std::fs::write(dir.join("two.py"), "pass")?;
        assert!(changed(directory())? && changed(inventory())?);
        std::fs::remove_file(&link)?;
        std::os::unix::fs::symlink("pkg/two.py", &link)?;
        assert!(changed(link_proof())?);
        std::fs::remove_dir_all(&dir)?;
        std::fs::create_dir(root.join("outside_inventory"))?;
        std::os::unix::fs::symlink("outside_inventory", &dir)?;
        assert!(!changed(inventory())?);
        assert!(inputs_changed(&root, &IndexSource::default(), &cancel).is_ok_and(|value| !value));
        Ok(())
    }

    #[test]
    fn verified_inputs_only_report_proven_content_or_existence_changes() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        let file = root.join("app.py");
        std::fs::write(&file, "def greet(): return 1\n")?;
        let mut source = IndexSource {
            inputs: vec![InputWitness::File {
                path: "app.py".to_owned(),
                sha256: hash_file(&file)?,
            }],
            ..Default::default()
        };
        let running: CaptureCancellation = std::sync::Arc::new(|| false);
        assert!(!inputs_changed(&root, &source, &running)?);
        std::fs::write(root.join("ignored.txt"), "unobserved")?;
        assert!(!inputs_changed(&root, &source, &running)?);
        std::fs::write(&file, "def greet(): return 2\n")?;
        assert!(inputs_changed(&root, &source, &running)?);
        std::fs::remove_file(&file)?;
        assert!(inputs_changed(&root, &source, &running)?);
        let cancelled: CaptureCancellation = std::sync::Arc::new(|| true);
        assert!(!inputs_changed(&root, &source, &cancelled)?);
        source.inputs.push(InputWitness::Entry {
            path: "new.py".to_owned(),
            expected: None,
        });
        std::fs::write(&file, "def greet(): return 1\n")?;
        std::fs::write(root.join("new.py"), "pass")?;
        assert!(inputs_changed(&root, &source, &running)?);
        Ok(())
    }
}
