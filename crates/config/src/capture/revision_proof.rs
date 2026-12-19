//! Prove that frozen workspace inputs and observed inventory agree with a Git tree.
use super::{ObservationSet, PRUNED_DIRECTORIES, ResolutionObservation, freshness};
use crate::git::{self, Entry, Repo};
use anyhow::{Context, Result, ensure};
use codeana_model::{InputWitness, Manifest, digest};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;

fn kind(mode: &str) -> &'static str {
    match mode {
        "040000" => "directory",
        "100644" | "100755" => "file",
        "120000" => "link",
        _ => "other",
    }
}

pub(super) fn matches(
    repo: &Repo,
    commit: &str,
    root: &Path,
    manifest: &Manifest,
    inputs: &[InputWitness],
    observations: &ObservationSet,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    let tree = repo.tree(commit, cancelled)?;
    let directories = observations
        .iter()
        .filter_map(|obs| match obs {
            ResolutionObservation::Directory { path, entries } => {
                Some((path.strip_prefix(root).ok()?, entries))
            }
            _ => None,
        })
        .collect::<BTreeMap<_, _>>();
    let mut children = BTreeMap::<&Path, Vec<(String, String)>>::new();
    for (raw, entry) in &tree {
        git::check(cancelled)?;
        let path = Path::new(raw);
        let parent = path.parent().context("GIT_PATH_PARENT")?;
        let name = path
            .file_name()
            .and_then(|p| p.to_str())
            .context("GIT_PATH_NAME")?;
        let entry_kind = kind(&entry.mode);
        children
            .entry(parent)
            .or_default()
            .push((name.into(), entry_kind.into()));
        if !raw.split('/').any(|p| PRUNED_DIRECTORIES.contains(&p)) {
            let entries = directories
                .get(parent)
                .context("UNOBSERVED_GIT_DIRECTORY")?;
            let index = entries
                .binary_search_by(|(file, _)| file.as_str().cmp(name))
                .map_err(|_| anyhow::anyhow!("MISSING_GIT_INPUT"))?;
            ensure!(entries[index].1 == entry_kind, "GIT_INPUT_KIND_MISMATCH");
        }
    }
    for entries in children.values_mut() {
        entries.sort();
    }
    let mut by_oid = BTreeMap::new();
    let mut file = |path: &str, hash: &str| -> Result<()> {
        let entry = tree
            .get(path)
            .filter(|e| e.regular())
            .context("UNCOMMITTED_CAPTURE_INPUT")?;
        if let Some(old) = by_oid.insert(entry.oid.as_str(), hash.to_owned()) {
            ensure!(old == hash, "GIT_CAPTURE_HASH_MISMATCH");
        }
        Ok(())
    };
    for source in manifest.files.iter().filter(|s| s.scope != "PREPARATION") {
        file(&source.path, &source.hash)?;
    }
    for input in inputs {
        git::check(cancelled)?;
        match input {
            InputWitness::File { path, sha256 } => file(path, sha256)?,
            InputWitness::Entry { path, expected } => {
                let found = if path.is_empty() {
                    Some("Directory")
                } else {
                    tree.get(path).map(|e| match kind(&e.mode) {
                        "directory" => "Directory",
                        "file" => "File",
                        _ => "Other",
                    })
                };
                ensure!(found == expected.as_deref(), "GIT_INPUT_LOOKUP_MISMATCH");
            }
            InputWitness::Directory { path, entries } => {
                let git_entries = children
                    .get(Path::new(path))
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                ensure!(
                    freshness::directory_digest(git_entries) == *entries,
                    "GIT_INPUT_INVENTORY_MISMATCH"
                );
            }
            InputWitness::PythonInventory { path, files } => {
                let git_files = python_files(&tree, Path::new(path));
                ensure!(
                    digest(&git_files) == *files,
                    "GIT_PYTHON_INVENTORY_MISMATCH"
                );
            }
            InputWitness::Link { .. } => anyhow::bail!("UNVERIFIED_GIT_INPUT_LINK"),
        }
    }
    repo.blobs(
        by_oid.keys().copied(),
        512 << 20,
        cancelled,
        |oid, _, data| {
            let found = hash_reader(data)?;
            ensure!(found == by_oid[oid], "GIT_CAPTURE_HASH_MISMATCH");
            Ok(())
        },
    )
}

fn python_files<'a>(tree: &'a BTreeMap<String, Entry>, directory: &Path) -> BTreeSet<&'a str> {
    tree.iter()
        .filter(|(_, entry)| entry.regular())
        .filter_map(|(path, _)| {
            let relative = Path::new(path).strip_prefix(directory).ok()?;
            (!relative
                .components()
                .any(|component| freshness::python_skip(component.as_os_str()))
                && freshness::python_name(relative))
            .then(|| relative.to_str())
            .flatten()
        })
        .collect()
}

fn hash_reader(reader: &mut dyn Read) -> Result<String> {
    let mut digest = Sha256::new();
    let mut bytes = [0u8; 64 << 10];
    loop {
        let count = reader.read(&mut bytes)?;
        if count == 0 {
            return Ok(format!("{:x}", digest.finalize()));
        }
        digest.update(&bytes[..count]);
    }
}
