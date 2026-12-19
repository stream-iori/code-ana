//! Java metadata and dependency capture; common workspace traversal stays in capture.
use super::{
    CaptureManifest, CaptureSelection, MAX_ARTIFACT_BYTES, glob, java_inputs, register_captured,
    source_ownership, walk_captured,
};
use anyhow::{Context, Result, ensure};
use codeana_model::{DomainError, ErrorCode, MAX_FRAME, SourceUnit};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
pub(super) fn capture_java_metadata(
    policy: &CaptureSelection<'_>,
    manifest: &mut CaptureManifest,
) -> Result<()> {
    let root = policy.root;
    let effective = policy.effective;
    let c = &policy.effective.config;
    let includes = &policy.includes;
    let excludes = &policy.excludes;
    let text_only = &policy.text_only;
    let files_only = policy.files_only;
    let started = policy.started;
    let deadline = policy.deadline;
    if !files_only && let Some(inputs) = &effective.java_inputs() {
        let metadata_path = c
            .languages
            .java
            .as_ref()
            .and_then(|l| l.discovery.inputs_manifest.as_deref())
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::JavaMetadataPath,
                "",
            ))?;
        let identity = policy
            .reader
            .borrow_mut()
            .file_identity(&root.join(metadata_path), 32 << 20)?;
        ensure!(
            effective.java_manifest_sha256() == Some(identity.0.as_str()),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::JavaMetadataChangedDuringCapture,
                ""
            )
        );
        register_captured(
            manifest,
            metadata_path.into(),
            identity,
            (
                String::new(),
                "PREPARATION".into(),
                String::new(),
                String::new(),
            ),
        )?;
        for (path, expected) in &inputs.controls {
            ensure!(
                !excludes.is_match(path),
                codeana_model::DomainError::new(codeana_model::ErrorCode::JavaControlExcluded, "")
            );
            let identity = policy
                .reader
                .borrow_mut()
                .file_identity(&root.join(path), MAX_FRAME)?;
            ensure!(
                identity.0 == *expected,
                codeana_model::DomainError::new(codeana_model::ErrorCode::JavaMetadataStale, "")
            );
            register_captured(
                manifest,
                path.clone(),
                identity,
                (
                    String::new(),
                    "CONTROL".into(),
                    String::new(),
                    String::new(),
                ),
            )?;
        }
        // External settings and Maven executable are identities, not captured source blobs.
        // Recheck them at capture time so an export cannot race a settings edit.
        for (path, expected) in &inputs.external_controls {
            policy.reader.borrow_mut().allow_file(Path::new(path))?;
            ensure!(
                policy
                    .reader
                    .borrow_mut()
                    .digest(Path::new(path), MAX_FRAME)?
                    == *expected,
                DomainError::new(ErrorCode::JavaMetadataStale, path)
            );
        }
        let mut verified_paths = BTreeMap::<PathBuf, &str>::new();
        let mut registered_artifacts = BTreeSet::new();
        for m in &inputs.modules {
            ensure!(
                started.elapsed() < deadline,
                codeana_model::DomainError::new(codeana_model::ErrorCode::CaptureTimeout, "")
            );
            let config = c.modules.iter().find(|v| v.id == m.id).context(
                codeana_model::DomainError::new(
                    codeana_model::ErrorCode::JavaModuleConfigRequired,
                    "",
                ),
            )?;
            ensure!(
                config.root == m.root,
                codeana_model::DomainError::new(
                    codeana_model::ErrorCode::JavaModuleRootMismatch,
                    ""
                )
            );
            let module_include = glob(&config.scan.include)?;
            let module_exclude = glob(&config.scan.exclude)?;
            for (r, is_source) in m
                .source_roots
                .iter()
                .map(|r| (r, true))
                .chain(m.resource_roots.iter().map(|r| (r, false)))
            {
                let prerequisite =
                    is_source && r.scope == "MAIN" && c.scan.scopes.iter().any(|s| s == "TEST");
                if (!c.scan.scopes.contains(&r.scope)
                    || (!config.scan.scopes.is_empty() && !config.scan.scopes.contains(&r.scope)))
                    && !prerequisite
                {
                    continue;
                }
                for (proof, expected) in &r.generated_from {
                    ensure!(
                        !excludes.is_match(proof),
                        codeana_model::DomainError::new(
                            codeana_model::ErrorCode::JavaGeneratedProofExcluded,
                            ""
                        )
                    );
                    let identity = policy
                        .reader
                        .borrow_mut()
                        .file_identity(&root.join(proof), MAX_FRAME)?;
                    ensure!(
                        identity.0 == *expected,
                        codeana_model::DomainError::new(
                            codeana_model::ErrorCode::GeneratedInputStale,
                            ""
                        )
                    );
                    register_captured(
                        manifest,
                        proof.clone(),
                        identity,
                        (
                            String::new(),
                            "CONTROL".into(),
                            String::new(),
                            String::new(),
                        ),
                    )?;
                }
                let dir = root.join(java_inputs::root_path(&m.root, &r.path)?);
                if !dir.exists() {
                    ensure!(
                        !r.generated,
                        codeana_model::DomainError::new(
                            codeana_model::ErrorCode::BuildInputRequired,
                            "generated source root is missing".to_string()
                        )
                    );
                    continue;
                }
                ensure!(
                    dir.canonicalize()?.starts_with(root),
                    codeana_model::DomainError::new(
                        codeana_model::ErrorCode::JavaInputOutsideProject,
                        ""
                    )
                );
                walk_captured(policy.reader, &dir, &|_| false, &mut |entry, kind| {
                    ensure!(
                        kind == "file",
                        codeana_model::DomainError::new(
                            codeana_model::ErrorCode::JavaInputSymlink,
                            ""
                        )
                    );
                    let path = entry
                        .strip_prefix(root)?
                        .to_str()
                        .context(codeana_model::DomainError::new(
                            codeana_model::ErrorCode::NonUtf8Path,
                            "",
                        ))?
                        .to_owned();
                    if excludes.is_match(&path)
                        || text_only.is_match(&path)
                        || !includes.is_match(&path)
                        || (!config.scan.include.is_empty() && !module_include.is_match(&path))
                        || module_exclude.is_match(&path)
                    {
                        return Ok(());
                    }
                    if is_source && !path.ends_with(".java") {
                        return Ok(());
                    }
                    let ownership = if is_source {
                        let owner = source_ownership(&c.modules, &path)?.unwrap_or((
                            m.id.clone(),
                            r.scope.clone(),
                            "java".into(),
                            m.id.clone(),
                        ));
                        ensure!(
                            owner.3 == m.id && owner.1 == r.scope,
                            codeana_model::DomainError::new(
                                codeana_model::ErrorCode::AmbiguousSourceOwner,
                                path.to_string()
                            )
                        );
                        owner
                    } else {
                        (m.id.clone(), r.scope.clone(), String::new(), m.id.clone())
                    };
                    register_captured(
                        manifest,
                        path,
                        policy.reader.borrow_mut().file_identity(entry, MAX_FRAME)?,
                        ownership,
                    )
                })?;
            }
            if config.analysis.classpath.as_deref() == Some("none") {
                continue;
            }
            for artifact in m.classpath.values().flatten() {
                ensure!(
                    started.elapsed() < deadline,
                    codeana_model::DomainError::new(codeana_model::ErrorCode::CaptureTimeout, "")
                );
                let path = if Path::new(&artifact.path).is_absolute() {
                    PathBuf::from(&artifact.path)
                } else {
                    root.join(&artifact.path)
                };
                let expected = artifact.sha256.as_str();
                let path = match verified_paths.entry(path) {
                    std::collections::btree_map::Entry::Occupied(previous) => {
                        ensure!(
                            *previous.get() == expected,
                            DomainError::new(
                                ErrorCode::JavaArtifactStale,
                                "conflicting digests for dependency path"
                            )
                        );
                        continue;
                    }
                    std::collections::btree_map::Entry::Vacant(path) => path,
                };
                let (hash, size) = {
                    let mut reader = policy.reader.borrow_mut();
                    reader.allow_file(path.key())?;
                    reader
                        .file_identity(path.key(), MAX_ARTIFACT_BYTES)
                        .context("BUILD_INPUT_REQUIRED: dependency artifact")?
                };
                ensure!(
                    hash == expected,
                    DomainError::new(ErrorCode::JavaArtifactStale, "")
                );
                path.insert(expected);
                if registered_artifacts.insert(expected) {
                    manifest.register_role(
                        SourceUnit {
                            auxiliary: false,
                            path: format!(".code-ana/inputs/{hash}.jar"),
                            hash,
                            size: size as u64,
                            module: String::new(),
                            world: "files".into(),
                            scope: "DEPENDENCY".into(),
                            language: String::new(),
                        },
                        true,
                    )?;
                }
            }
        }
    }
    Ok(())
}
