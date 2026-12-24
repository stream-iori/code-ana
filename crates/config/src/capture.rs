//! Freeze sources and controls; all language capture paths share the same spool.
use super::{
    Capture, CaptureOptions, CapturePurpose, CaptureScope, Effective, MAX_ARTIFACT_BYTES, Module,
    ResolvedContext, UnitInput, bounded_read, glob, go_inputs, inputs, java_inputs, lombok,
    python_inputs, resolution, rust_inputs, semantic, typescript_inputs,
};
use anyhow::{Context, Result, ensure};
use codeana_model::{
    DomainError, ErrorCode, MAX_FRAME, MAX_RESULT, MAX_TASK_DEADLINE_SECONDS, ResourceBudget,
    SourceUnit, digest, key, safe_path,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
mod blob;
pub use blob::CapturedBlob;
mod freshness;
mod java;
pub use freshness::{check_witness, inputs_changed, python_inventory_changed};
mod reader;
mod revision_proof;
pub use reader::{
    CaptureReader, DeclaredLink, EntryKind, FileIdentity, ResolutionObservation, SealedCapture,
};
mod registry;
pub(super) use registry::CaptureManifest;
mod views;
use java::capture_java_metadata;
pub use views::{FrozenUnitView, ObservationSet};

const PRUNED_DIRECTORIES: &[&str] = &[".git", "target", "node_modules", ".code-ana"];

fn git(root: &Path, args: &[&str], cancelled: &dyn Fn() -> bool) -> Result<Option<String>> {
    let output = crate::git::output(root, args, MAX_RESULT, cancelled);
    crate::git::check(cancelled)?;
    Ok(output
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|s| s.trim_end_matches('\n').to_owned()))
}

fn ignored_workspace_paths(root: &Path, cancelled: &dyn Fn() -> bool) -> Result<BTreeSet<String>> {
    // Enumerate only paths the workspace walk can see. Large ignored build
    // trees must not consume the bounded Git output before the walk starts.
    let exclusions = PRUNED_DIRECTORIES
        .iter()
        .flat_map(|name| {
            [
                format!(":(exclude,glob)**/{name}"),
                format!(":(exclude,glob)**/{name}/**"),
            ]
        })
        .collect::<Vec<_>>();
    let mut args = vec![
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "-z",
        "--",
        ".",
    ];
    args.extend(exclusions.iter().map(String::as_str));
    let output = git(root, &args, cancelled)?;
    let in_git =
        git(root, &["rev-parse", "--is-inside-work-tree"], cancelled)?.as_deref() == Some("true");
    ensure!(
        !in_git || output.is_some(),
        DomainError::new(ErrorCode::GitIgnoredEnumerationFailed, "")
    );
    Ok(output
        .unwrap_or_default()
        .split_terminator('\0')
        .map(str::to_owned)
        .collect())
}
pub fn identity(root: &Path, cancelled: &dyn Fn() -> bool) -> Result<(String, String)> {
    let checkout = key("checkout", &[&root.to_string_lossy()]);
    let common = crate::git::output(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        MAX_RESULT,
        cancelled,
    );
    crate::git::check(cancelled)?;
    let fallback = || key("project", &[&root.to_string_lossy()]);
    let invalid = || DomainError::new(ErrorCode::GitIdentityFailed, "Git identity unavailable");
    let project = match common {
        Ok(bytes) => {
            let common = std::str::from_utf8(&bytes)
                .map_err(|_| invalid())?
                .trim_end_matches('\n');
            let prefix =
                git(root, &["rev-parse", "--show-prefix"], cancelled)?.context(invalid())?;
            key("project", &[common, &prefix])
        }
        // Git is optional. A failed executable lookup is distinct from a Git
        // process that started but could not identify an existing checkout.
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            fallback()
        }
        Err(_) => {
            ensure!(
                !root.ancestors().any(|p| p.join(".git").exists()),
                invalid()
            );
            fallback()
        }
    };
    Ok((project, checkout))
}
/// Longest source root chooses a publication label; compiler ownership stays physical.
pub(super) fn source_ownership(
    modules: &[Module],
    path: &str,
) -> Result<Option<(String, String, String, String)>> {
    let mut owners = Vec::new();
    for module in modules {
        for source in &module.source_roots {
            let root = java_inputs::root_path(&module.root, &source.path)?;
            if Path::new(path).starts_with(&root)
                && (module.scan.scopes.is_empty()
                    || module.scan.scopes.contains(&source.scope)
                    || (module.language == "java"
                        && source.scope == "MAIN"
                        && module.scan.scopes.iter().any(|s| s == "TEST")))
                && (module.scan.include.is_empty() || glob(&module.scan.include)?.is_match(path))
                && !glob(&module.scan.exclude)?.is_match(path)
                && ((module.language == "java" && path.ends_with(".java"))
                    || (module.language == "rust" && path.ends_with(".rs")))
            {
                owners.push((
                    root.components().count(),
                    source.label.as_ref().unwrap_or(&module.id).clone(),
                    source.scope.clone(),
                    module.language.clone(),
                    module.id.clone(),
                ));
            }
        }
    }
    if let Some(depth) = owners.iter().map(|owner| owner.0).max() {
        owners.retain(|owner| owner.0 == depth);
        owners.sort();
        owners.dedup();
    }
    ensure!(
        owners.len() <= 1,
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::AmbiguousSourceOwner,
            path.to_string()
        )
    );
    Ok(owners
        .pop()
        .map(|(_, module, scope, language, physical)| (module, scope, language, physical)))
}

pub(super) fn register_captured(
    manifest: &mut CaptureManifest,
    path: String,
    (hash, size): (String, usize),
    ownership: (String, String, String, String),
) -> Result<()> {
    let (module, mut scope, language, physical_module) = ownership;
    let world = if module.is_empty() {
        "files".into()
    } else {
        key("world", &[&physical_module, &scope])
    };
    if module.is_empty()
        && let Some(previous) = manifest
            .get(&path, &world)
            .filter(|s| s.language.is_empty())
    {
        // Dedicated control readers may promote the generic scan's role after
        // registration; do not silently replace an already established role here.
        scope = previous.scope.clone();
    }
    manifest.register(SourceUnit {
        auxiliary: false,
        path,
        hash,
        size: size as u64,
        module,
        world,
        scope,
        language,
    })
}

struct CaptureSelection<'a> {
    reader: &'a std::cell::RefCell<CaptureReader>,
    budget: Option<&'a ResourceBudget>,
    root: &'a Path,
    effective: &'a ResolvedContext,
    defer_ownership: bool,
    includes: globset::GlobSet,
    excludes: globset::GlobSet,
    text_only: globset::GlobSet,
    text_include: globset::GlobSet,
    text_search: bool,
    files_only: bool,
    started: std::time::Instant,
    deadline: std::time::Duration,
}
/// Use one sealed directory listing for both traversal and input observations.
pub(crate) fn walk_captured(
    reader: &std::cell::RefCell<CaptureReader>,
    directory: &Path,
    prune: &impl Fn(&str) -> bool,
    visit: &mut impl FnMut(&Path, &str) -> Result<()>,
) -> Result<()> {
    let entries = reader.borrow_mut().directory_copy(directory)?;
    for (name, kind) in entries {
        if prune(&name) {
            continue;
        }
        let path = directory.join(name);
        if kind == "directory" {
            walk_captured(reader, &path, prune, visit)?;
        } else {
            visit(&path, &kind)?;
        }
    }
    Ok(())
}

fn capture_workspace(policy: &CaptureSelection<'_>, manifest: &mut CaptureManifest) -> Result<()> {
    let root = policy.root;
    let effective = policy.effective;
    let c = &policy.effective.config;
    let includes = &policy.includes;
    let excludes = &policy.excludes;
    let text_only = &policy.text_only;
    let text_include = &policy.text_include;
    let text_search = policy.text_search;
    let files_only = policy.files_only;
    let ignored = ignored_workspace_paths(root, &|| policy.reader.borrow().interrupted())?;
    let include_ignored = glob(&c.versions.capture.include_ignored)?;
    walk_captured(
        policy.reader,
        root,
        &|name| PRUNED_DIRECTORIES.contains(&name),
        &mut |path, kind| {
            if let Some(b) = policy.budget {
                b.charge(1, path.as_os_str().as_encoded_bytes().len() as u64)?;
            }
            let p = path
                .strip_prefix(root)?
                .to_str()
                .context(codeana_model::DomainError::new(
                    codeana_model::ErrorCode::NonUtf8Path,
                    "",
                ))?
                .to_owned();
            ensure!(
                safe_path(&p),
                codeana_model::DomainError::new(codeana_model::ErrorCode::UnsafePath, "")
            );
            if excludes.is_match(&p)
                || (text_search
                    && if c.search.text.include.is_empty() {
                        text_only.is_match(&p) || !includes.is_match(&p)
                    } else {
                        !text_include.is_match(&p)
                    })
                || (!text_search && (text_only.is_match(&p) || !includes.is_match(&p)))
                || (ignored.contains(&p) && !include_ignored.is_match(&p))
            {
                return Ok(());
            }
            if !files_only && effective.go_inputs().is_some() && p.ends_with(".go") {
                return Ok(());
            }
            if !files_only && effective.rust_inputs().is_some() && p.ends_with(".rs") {
                return Ok(()); // Rust capture applies its filters before reading any source bytes.
            }
            if !files_only
                && effective.python_inputs().is_some()
                && (p.ends_with(".py") || p.ends_with(".pyi") || p.ends_with("py.typed"))
            {
                return Ok(());
            }
            if !files_only
                && effective.typescript_inputs().is_some()
                && matches!(
                    Path::new(&p).extension().and_then(|ext| ext.to_str()),
                    Some("ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs")
                )
            {
                return Ok(());
            }
            ensure!(
                kind != "link",
                codeana_model::DomainError::new(
                    codeana_model::ErrorCode::SymlinkSourceUnsupported,
                    p.to_string()
                )
            );
            if kind != "file" {
                return Ok(());
            }
            // A prepared unit supplies Rust's actual world/roles later. Keep the
            // workspace scan as an unowned FILES placeholder until then.
            let ownership = if !files_only && (policy.defer_ownership || p.ends_with(".rs")) {
                None
            } else {
                source_ownership(&c.modules, &p)?
            };
            let (module, scope, language, physical_module) = ownership.unwrap_or((
                String::new(),
                "RESOURCE".into(),
                String::new(),
                String::new(),
            ));
            let (hash, size) = if text_search {
                policy.reader.borrow_mut().text_file(path, MAX_FRAME)?
            } else {
                policy.reader.borrow_mut().file_identity(path, MAX_FRAME)?
            };
            let world = if module.is_empty() {
                "files".into()
            } else {
                key("world", &[&physical_module, &scope])
            };
            manifest.register(SourceUnit {
                auxiliary: false,
                path: p,
                hash,
                size: size as u64,
                module,
                world,
                scope,
                language,
            })
        },
    )
}
pub type CaptureCancellation = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

pub fn capture(root: &Path, request: &CaptureOptions) -> Result<Capture> {
    capture_metered(root, request, None, None, None, None)
}
pub fn capture_controlled(
    root: &Path,
    request: &CaptureOptions,
    budget: Option<&ResourceBudget>,
    cancelled: CaptureCancellation,
) -> Result<Capture> {
    capture_metered(root, request, budget, Some(cancelled), None, None)
}

pub fn capture_worktree_file(
    root: &Path,
    path: &str,
    budget: &ResourceBudget,
    deadline: std::time::Instant,
    cancelled: CaptureCancellation,
) -> Result<(Vec<u8>, String)> {
    ensure!(safe_path(path), DomainError::new(ErrorCode::UnsafePath, ""));
    let started = std::time::Instant::now();
    let spool = std::sync::Arc::new(tempfile::tempdir()?);
    let mut reader = CaptureReader::new(
        root,
        spool,
        started,
        deadline.saturating_duration_since(started),
        Some(budget.clone()),
        Some(cancelled),
    )?;
    let (blob, hash, _) = reader.file(&root.join(path), MAX_FRAME)?;
    reader.seal()?;
    Ok((blob.read(MAX_FRAME)?, hash))
}

pub fn capture_index(
    root: &Path,
    request: &CaptureOptions,
    home: &Path,
    private: Option<&inputs::PrivateInputs>,
    cancelled: CaptureCancellation,
) -> Result<Capture> {
    capture_metered(root, request, None, Some(cancelled), private, Some(home))
}

fn capture_metered(
    root: &Path,
    request: &CaptureOptions,
    budget: Option<&ResourceBudget>,
    cancelled: Option<CaptureCancellation>,
    private: Option<&inputs::PrivateInputs>,
    home: Option<&Path>,
) -> Result<Capture> {
    if let Some(cancelled) = &cancelled {
        ensure!(!cancelled(), DomainError::new(ErrorCode::Cancelled, ""));
    }
    let started = std::time::Instant::now();
    let deadline = std::time::Duration::from_secs(if request.deadline_seconds == 0 {
        120
    } else {
        request.deadline_seconds.min(MAX_TASK_DEADLINE_SECONDS)
    });
    let root = root.canonicalize()?;
    let cancelled_capture =
        || started.elapsed() >= deadline || cancelled.as_ref().is_some_and(|c| c());
    let git_before = if request.purpose == CapturePurpose::Index {
        crate::git::Repo::open(&root, &cancelled_capture)
            .ok()
            .and_then(|repo| {
                let head = repo.pin("HEAD", &cancelled_capture).ok()?;
                Some((repo, head))
            })
    } else {
        None
    };
    let text_search = request.purpose == CapturePurpose::WorktreeText;
    let files_only = text_search;
    let mut spool = tempfile::Builder::new();
    spool.prefix("codeana-capture-");
    let spool = std::sync::Arc::new(match home {
        Some(home) => spool.tempdir_in(home)?,
        None => spool.tempdir()?,
    });
    let reader = std::cell::RefCell::new(CaptureReader::new(
        &root,
        spool,
        started,
        deadline,
        budget.cloned(),
        cancelled.clone(),
    )?);
    if let Some(private) = private {
        reader.borrow_mut().use_private(private);
    }
    let config_path = root.join(".code-ana/config.toml");
    let default_text_config = if text_search
        && std::fs::symlink_metadata(&config_path)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        // Seal the absence along with the scanned files. An existing but
        // broken control path must still fail through normal config checks.
        reader.borrow_mut().entry_kind(&config_path)?.is_none()
    } else {
        false
    };
    let effective = if default_text_config {
        resolution::resolve_text_using(
            &root,
            request,
            false,
            "schema_version = 1\nkind = \"project\"\n",
            false,
            &reader,
        )?
    } else if files_only {
        resolution::resolve_using(&root, request, false, &reader)?
    } else {
        resolution::resolve_using(&root, request, true, &reader)?
    };
    let c = &effective.config;
    let includes = glob(&c.scan.include)?;
    let excludes = glob(&c.scan.exclude)?;
    let text_only = glob(&c.scan.text_only)?;
    let text_include = glob(&c.search.text.include)?;
    let mut manifest = CaptureManifest::default();
    let policy = CaptureSelection {
        reader: &reader,
        budget,
        root: &root,
        effective: &effective,
        defer_ownership: !files_only,
        includes,
        excludes,
        text_only,
        text_include,
        text_search,
        files_only,
        started,
        deadline,
    };
    capture_workspace(&policy, &mut manifest)?;
    let plans = if !files_only {
        views::unit_plans(&effective, &root)?
    } else {
        vec![]
    };
    let unit_manifests = if !files_only {
        views::capture_units(&policy, &mut manifest, &plans)?
    } else {
        BTreeMap::new()
    };
    let excludes = &policy.excludes;
    // Persist the control for FILES/analysis. Text search exposes only paths
    // selected by its own include policy.
    if !default_text_config {
        ensure!(
            !excludes.is_match(".code-ana/config.toml"),
            DomainError::new(ErrorCode::ControlInputExcluded, "")
        );
        let (config_hash, config_size) = reader
            .borrow_mut()
            .file_identity(&config_path, 1024 * 1024)?;
        ensure!(
            config_hash == effective.input_hash,
            DomainError::new(ErrorCode::ConfigChangedDuringCapture, "")
        );
        if !text_search {
            manifest.register(SourceUnit {
                auxiliary: false,
                path: ".code-ana/config.toml".into(),
                hash: config_hash,
                size: config_size as u64,
                module: String::new(),
                world: "files".into(),
                scope: "CONTROL".into(),
                language: String::new(),
            })?;
        }
    }
    if !files_only
        && private.is_none()
        && let Some(preparation) = &c.inputs
    {
        let path = &preparation.manifest;
        ensure!(!excludes.is_match(path), "CONTROL_INPUT_EXCLUDED: {path}");
        let (blob, catalog_hash, size) = reader.borrow_mut().file(&root.join(path), 32 << 20)?;
        let bytes = blob.read(32 << 20)?;
        let catalog: inputs::InputCatalog = serde_json::from_slice(&bytes)?;
        ensure!(
            catalog.units.len() == effective.input_units.len()
                && catalog
                    .units
                    .iter()
                    .zip(&effective.input_units)
                    .all(|(a, b)| digest(a) == digest(&b.prepared)),
            "INPUT_CATALOG_CHANGED"
        );
        register_captured(
            &mut manifest,
            path.clone(),
            (catalog_hash, size),
            (
                String::new(),
                "PREPARATION".into(),
                String::new(),
                String::new(),
            ),
        )?;
        for unit in &effective.input_units {
            for artifact in unit.prepared.config.iter().chain(&unit.prepared.artifacts) {
                ensure!(
                    !excludes.is_match(&artifact.path),
                    "CONTROL_INPUT_EXCLUDED: {}",
                    artifact.path
                );
                let identity = reader
                    .borrow_mut()
                    .file_identity(&root.join(&artifact.path), 32 << 20)?;
                ensure!(
                    identity.1 as u64 == artifact.bytes && identity.0 == artifact.sha256,
                    "INPUT_ARTIFACT_STALE"
                );
                register_captured(
                    &mut manifest,
                    artifact.path.clone(),
                    identity,
                    (
                        String::new(),
                        "CONTROL".into(),
                        String::new(),
                        String::new(),
                    ),
                )?;
            }
        }
    }
    // These bytes authenticate preparation, not compiler semantics. Parsed native
    // metadata and every real control/source remain in the semantic profile/view.
    if !files_only
        && private.is_none()
        && let Some(preparation) = &c.inputs
    {
        let integrity_paths = std::iter::once(preparation.manifest.as_str())
            .chain(effective.input_units.iter().flat_map(|unit| {
                unit.prepared
                    .config
                    .iter()
                    .chain(&unit.prepared.artifacts)
                    .map(|a| a.path.as_str())
            }))
            .collect::<BTreeSet<_>>();
        for source in manifest.files_mut() {
            if integrity_paths.contains(source.path.as_str())
                && source.module.is_empty()
                && source.language.is_empty()
            {
                source.scope = "PREPARATION".into();
            }
        }
    }
    let archive = std::mem::take(&mut manifest.archive);
    let manifest = manifest.finish();
    let sealed = reader.into_inner().seal()?;
    let blobs = sealed.blobs;
    let observation_index = views::ObservationIndex::new(sealed.observations);
    let mut unit_views = BTreeMap::new();
    for (unit, manifest) in unit_manifests {
        let unit_blobs = manifest
            .files
            .iter()
            .map(|s| {
                Ok((
                    s.hash.clone(),
                    blobs.get(&s.hash).context("CAPTURE_BLOB_MISSING")?.clone(),
                ))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        let context = plans
            .iter()
            .find(|p| p.unit == unit)
            .context("CAPTURE_UNIT_CONTEXT_MISSING")?
            .context
            .as_ref();
        let paths = sealed
            .unit_paths
            .get(&unit)
            .context("CAPTURE_UNIT_OBSERVATIONS_MISSING")?;
        let observations = observation_index.select(paths);
        unit_views.insert(
            unit.clone(),
            FrozenUnitView {
                unit,
                backend: context.inputs[0].backend(),
                semantic_digest: context.semantic_digest.clone(),
                context: context.clone(),
                manifest,
                blobs: unit_blobs,
                observations,
            },
        );
    }
    let observations = observation_index.all();
    let (project, checkout) = identity(&root, &cancelled_capture)?;
    let target = codeana_model::project_target(&project);
    let mut index_source = codeana_model::IndexSource {
        inventory_digest: (request.purpose == CapturePurpose::Index)
            .then(|| freshness::inventory_digest(&root, &effective, &observations)),
        capture_policy: effective.capture_digest.clone(),
        inputs: if request.purpose == CapturePurpose::Index {
            freshness::witnesses(&root, &effective, &manifest, &observations)
        } else {
            Vec::new()
        },
        ..Default::default()
    };
    if let Some((repo, before)) = git_before {
        index_source.git_ref = git(
            &root,
            &["symbolic-ref", "--quiet", "--short", "HEAD"],
            &cancelled_capture,
        )?;
        index_source.git_commit = repo.pin("HEAD", &cancelled_capture).ok();
        if index_source.git_commit.as_ref() == Some(&before)
            && revision_proof::matches(
                &repo,
                &before,
                &root,
                &manifest,
                &index_source.inputs,
                &observations,
                &cancelled_capture,
            )
            .is_ok()
            && repo.pin("HEAD", &cancelled_capture).ok().as_ref() == Some(&before)
        {
            index_source.verified_commit = Some(before);
        }
    }
    Ok(Capture {
        text_bytes: sealed.text_bytes,
        automatically_prepared: private.is_some(),
        index_source,
        scope: CaptureScope::Task,
        root,
        project,
        checkout,
        target,
        effective,
        manifest,
        archive,
        blobs,
        observations,
        unit_views,
    })
}
pub fn require_java(c: &Capture) -> Result<()> {
    ensure!(
        c.effective.config.discovery.mode == "explicit" || c.effective.java_inputs().is_some(),
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::UnsupportedDiscoveryMode,
            "auto requires an adapter discovery provider".to_string()
        )
    );
    ensure!(
        c.manifest.files.iter().any(|s| s.language == "java")
            || c.effective
                .config
                .modules
                .iter()
                .any(|m| m.language == "java"),
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::NoJavaModule,
            "explicit modules or exported inputs required".to_string()
        )
    );
    Ok(())
}

#[cfg(test)]
mod workspace_ignores_tests {
    use super::*;
    use std::fs;

    #[test]
    fn git_identity_does_not_downgrade_cancellation_or_damaged_checkouts() -> Result<()> {
        let checkout = tempfile::tempdir()?;
        let root = checkout.path();
        let expected = key("project", &[&root.to_string_lossy()]);
        assert_eq!(identity(root, &|| false)?.0, expected);
        let cancelled = identity(root, &|| true).unwrap_err();
        assert_eq!(
            cancelled.downcast_ref::<DomainError>().unwrap().code,
            ErrorCode::Cancelled
        );
        fs::write(root.join(".git"), "gitdir: missing-directory")?;
        let broken = identity(root, &|| false).unwrap_err();
        assert_eq!(
            broken.downcast_ref::<DomainError>().unwrap().code,
            ErrorCode::GitIdentityFailed
        );
        Ok(())
    }

    #[test]
    fn git_ignored_listing_excludes_pruned_paths_and_retains_other_ignores() -> Result<()> {
        let checkout = tempfile::tempdir()?;
        let root = checkout.path();
        ensure!(
            std::process::Command::new("git")
                .args(["init", "--quiet"])
                .current_dir(root)
                .status()?
                .success()
        );
        let ignored = [
            "target/build.rs",
            "nested/target/build.rs",
            "nested/node_modules/dependency.js",
            "nested/.code-ana/config.toml",
            "nested/build/cache.rs",
            "nested/target-probe.rs",
        ];
        fs::write(root.join(".gitignore"), ignored.join("\n"))?;
        for path in ignored {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, "")?;
        }
        let listed = ignored_workspace_paths(root, &|| false)?;
        assert_eq!(
            listed,
            BTreeSet::from([
                "nested/build/cache.rs".to_owned(),
                "nested/target-probe.rs".to_owned(),
            ])
        );
        Ok(())
    }
}
