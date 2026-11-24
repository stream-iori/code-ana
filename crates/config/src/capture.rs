//! Freeze sources and controls; all language capture paths share the same spool.
use super::*;
mod blob;
pub use blob::CapturedBlob;
mod freshness;
mod java;
pub use freshness::{inputs_changed, python_inventory_changed};
mod reader;
pub use reader::{
    CaptureReader, DeclaredLink, EntryKind, FileIdentity, ResolutionObservation, SealedCapture,
};
pub(super) mod registry;
mod views;
use java::capture_java_metadata;
pub use views::{FrozenUnitView, ObservationSet};

const PRUNED_DIRECTORIES: &[&str] = &[".git", "target", "node_modules", ".code-ana"];

fn git(root: &Path, args: &[&str]) -> Option<String> {
    use std::io::Read;
    let mut child = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()?
        .take(MAX_RESULT as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_RESULT {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    child.wait().ok()?.success().then(|| {
        String::from_utf8_lossy(&bytes)
            .trim_end_matches('\n')
            .to_owned()
    })
}

fn ignored_workspace_paths(root: &Path) -> Result<BTreeSet<String>> {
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
    let output = git(root, &args);
    let in_git = git(root, &["rev-parse", "--is-inside-work-tree"]).as_deref() == Some("true");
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
pub fn identity(root: &Path) -> (String, String) {
    let checkout = key("checkout", &[&root.to_string_lossy()]);
    let project = if let (Some(common), Some(prefix)) = (
        git(
            root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        ),
        git(root, &["rev-parse", "--show-prefix"]),
    ) {
        key("project", &[&common, &prefix])
    } else {
        key("project", &[&root.to_string_lossy()])
    };
    (project, checkout)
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

pub(super) fn add_captured(
    manifest: &mut Manifest,
    blobs: &mut BTreeMap<String, CapturedBlob>,
    total: &mut usize,
    spool: &std::sync::Arc<tempfile::TempDir>,
    path: String,
    bytes: Vec<u8>,
    ownership: (String, String, String, String),
) -> Result<()> {
    let (module, mut scope, language, physical_module) = ownership;
    ensure!(bytes.len() <= 32 * 1024 * 1024, "CAPTURE_FILE_BUDGET");
    let h = registry::store(blobs, total, spool, &bytes)?;
    let world = if module.is_empty() {
        "files".into()
    } else {
        key("world", &[&physical_module, &scope])
    };
    if module.is_empty()
        && let Some(previous) = manifest
            .files
            .iter()
            .find(|s| s.path == path && s.world == world && s.language.is_empty())
    {
        // Dedicated control readers may promote the generic scan's role after
        // registration; do not silently replace an already established role here.
        scope = previous.scope.clone();
    }
    registry::register(
        manifest,
        SourceUnit {
            auxiliary: false,
            path,
            hash: h,
            size: bytes.len() as u64,
            module,
            world,
            scope,
            language,
        },
    )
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
    historical: bool,
    started: std::time::Instant,
    deadline: std::time::Duration,
}
struct CaptureAccumulator {
    manifest: Manifest,
    blobs: BTreeMap<String, CapturedBlob>,
    total: usize,
    scanned: usize,
    spool: std::sync::Arc<tempfile::TempDir>,
}
/// Read only the policy needed before the rest of a Git tree exists.
pub fn git_staging_policy(config: &Path) -> Result<(u64, impl Fn(&str) -> bool + use<>)> {
    let bytes = bounded_read(config, 1 << 20)?;
    let mut config = parse_project(std::str::from_utf8(&bytes)?)?;
    resolution::resolve_common(&mut config)?;
    resolution::validate_index_resources(&config.resources.index)?;
    let scan = &config.scan;
    let includes = glob(&scan.include)?;
    let excludes = glob(&scan.exclude)?;
    let text_only = glob(&scan.text_only)?;
    let budget = config.resources.index.host_scratch_bytes.unwrap_or(2 << 30);
    Ok((budget, move |path: &str| {
        !path
            .split('/')
            .any(|part| PRUNED_DIRECTORIES.contains(&part))
            && includes.is_match(path)
            && !excludes.is_match(path)
            && !text_only.is_match(path)
    }))
}

fn capture_workspace(
    policy: &CaptureSelection<'_>,
    accumulator: &mut CaptureAccumulator,
) -> Result<()> {
    let root = policy.root;
    let effective = policy.effective;
    let c = &policy.effective.config;
    let includes = &policy.includes;
    let excludes = &policy.excludes;
    let text_only = &policy.text_only;
    let text_include = &policy.text_include;
    let text_search = policy.text_search;
    let files_only = policy.files_only;
    let started = policy.started;
    let deadline = policy.deadline;
    let CaptureAccumulator {
        manifest,
        blobs,
        total,
        scanned,
        spool,
        ..
    } = accumulator;
    let ignored: BTreeSet<String> = if policy.historical {
        BTreeSet::new()
    } else {
        ignored_workspace_paths(root)?
    };
    let include_ignored = glob(&c.versions.capture.include_ignored)?;
    for entry in walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || e.file_name()
                    .to_str()
                    .is_none_or(|name| !PRUNED_DIRECTORIES.contains(&name))
        })
    {
        if let Some(b) = policy.budget {
            b.charge(1, 0)?;
        }
        *scanned += 1;
        ensure!(
            *scanned <= 100_000,
            codeana_model::DomainError::new(codeana_model::ErrorCode::ScanEntryBudget, "")
        );
        ensure!(
            started.elapsed() < deadline,
            codeana_model::DomainError::new(codeana_model::ErrorCode::CaptureTimeout, "")
        );
        let entry = entry?;
        if entry.depth() == 0 || entry.file_type().is_dir() {
            policy.reader.borrow_mut().directory(entry.path())?;
            continue;
        }
        if let Some(b) = policy.budget {
            b.charge(1, entry.path().as_os_str().as_encoded_bytes().len() as u64)?;
        }
        let p = entry
            .path()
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
            continue;
        }
        if !files_only && effective.rust_inputs().is_some() && p.ends_with(".rs") {
            continue; // Rust capture applies its filters before reading any source bytes.
        }
        if !files_only
            && effective.python_inputs().is_some()
            && (p.ends_with(".py") || p.ends_with(".pyi") || p.ends_with("py.typed"))
        {
            continue;
        }
        if !files_only
            && effective.typescript_inputs().is_some()
            && matches!(
                Path::new(&p).extension().and_then(|ext| ext.to_str()),
                Some("ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs")
            )
        {
            continue;
        }
        ensure!(
            !entry.file_type().is_symlink(),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::SymlinkSourceUnsupported,
                p.to_string()
            )
        );
        if !entry.file_type().is_file() {
            continue;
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
        ensure!(
            entry.metadata()?.len() <= MAX_FRAME as u64,
            codeana_model::DomainError::new(codeana_model::ErrorCode::CaptureFileBudget, "")
        );
        let size = entry.metadata()?.len();
        let bytes = policy.reader.borrow_mut().read(
            entry.path(),
            usize::try_from(size).unwrap_or(usize::MAX).min(MAX_FRAME),
        )?;
        let h = registry::store(blobs, total, spool, &bytes)?;
        let world = if module.is_empty() {
            "files".into()
        } else {
            key("world", &[&physical_module, &scope])
        };
        registry::register(
            manifest,
            SourceUnit {
                auxiliary: false,
                path: p,
                hash: h,
                size: bytes.len() as u64,
                module,
                world,
                scope,
                language,
            },
        )?;
    }
    Ok(())
}
pub type CaptureCancellation = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

pub fn capture(root: &Path, request: &Request) -> Result<Capture> {
    capture_metered(root, request, None, None, None)
}
pub fn capture_query(root: &Path, request: &Request, budget: &ResourceBudget) -> Result<Capture> {
    capture_metered(root, request, Some(budget), None, None)
}
pub fn capture_controlled(
    root: &Path,
    request: &Request,
    budget: Option<&ResourceBudget>,
    cancelled: CaptureCancellation,
) -> Result<Capture> {
    capture_metered(root, request, budget, Some(cancelled), None)
}
pub fn capture_with_preparation(
    root: &Path,
    request: &Request,
    private: &inputs::PrivateInputs,
    cancelled: CaptureCancellation,
) -> Result<Capture> {
    capture_metered(root, request, None, Some(cancelled), Some(private))
}

fn capture_metered(
    root: &Path,
    request: &Request,
    budget: Option<&ResourceBudget>,
    cancelled: Option<CaptureCancellation>,
    private: Option<&inputs::PrivateInputs>,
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
    let text_search = request.operation == Operation::SearchText;
    let historical = request.operation == Operation::Snapshot
        && !request.target.is_empty()
        && request.target != "WORKTREE";
    let files_only = text_search
        || (request.operation == codeana_model::Operation::Snapshot && request.name != "analysis");
    let spool = std::sync::Arc::new(
        tempfile::Builder::new()
            .prefix("codeana-capture-")
            .tempdir()?,
    );
    let reader = std::cell::RefCell::new(CaptureReader::new(
        &root,
        spool.clone(),
        started,
        deadline,
        budget.cloned(),
        cancelled,
    )?);
    if let Some(private) = private {
        reader.borrow_mut().use_private(private);
    }
    let effective = if files_only {
        resolution::resolve_using(&root, request, false, &reader)?
    } else {
        resolution::resolve_using(&root, request, true, &reader)?
    };
    let c = &effective.config;
    let includes = glob(&c.scan.include)?;
    let excludes = glob(&c.scan.exclude)?;
    let text_only = glob(&c.scan.text_only)?;
    let text_include = glob(&c.search.text.include)?;
    let manifest = Manifest::default();
    let blobs = BTreeMap::new();
    let total = 0;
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
        historical,
        started,
        deadline,
    };
    let mut accumulator = CaptureAccumulator {
        manifest,
        blobs,
        total,
        scanned: 0,
        spool,
    };
    capture_workspace(&policy, &mut accumulator)?;
    let plans = if !files_only {
        views::unit_plans(&effective, &root)?
    } else {
        vec![]
    };
    let unit_manifests = if !files_only {
        views::capture_units(&policy, &mut accumulator, &plans)?
    } else {
        BTreeMap::new()
    };
    let CaptureAccumulator {
        mut manifest,
        mut blobs,
        mut total,
        spool,
        ..
    } = accumulator;
    let excludes = &policy.excludes;
    // Validate the control input on every capture. Persist it for FILES/analysis;
    // current text search only exposes paths selected by its own include policy.
    ensure!(
        !excludes.is_match(".code-ana/config.toml"),
        codeana_model::DomainError::new(codeana_model::ErrorCode::ControlInputExcluded, "")
    );
    let bytes = reader
        .borrow_mut()
        .read(&root.join(".code-ana/config.toml"), 1024 * 1024)?;
    let h = hash(&bytes);
    ensure!(
        h == effective.input_hash,
        codeana_model::DomainError::new(codeana_model::ErrorCode::ConfigChangedDuringCapture, "")
    );
    if !text_search {
        let h = registry::store(&mut blobs, &mut total, &spool, &bytes)?;
        registry::register(
            &mut manifest,
            SourceUnit {
                auxiliary: false,
                path: ".code-ana/config.toml".into(),
                hash: h,
                size: bytes.len() as u64,
                module: String::new(),
                world: "files".into(),
                scope: "CONTROL".into(),
                language: String::new(),
            },
        )?;
    }
    if !files_only
        && private.is_none()
        && let Some(preparation) = &c.inputs
    {
        let path = &preparation.manifest;
        ensure!(!excludes.is_match(path), "CONTROL_INPUT_EXCLUDED: {path}");
        let bytes = reader.borrow_mut().read(&root.join(path), 32 << 20)?;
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
        add_captured(
            &mut manifest,
            &mut blobs,
            &mut total,
            &spool,
            path.clone(),
            bytes,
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
                let bytes = reader
                    .borrow_mut()
                    .read(&root.join(&artifact.path), 32 << 20)?;
                ensure!(
                    bytes.len() as u64 == artifact.bytes && hash(&bytes) == artifact.sha256,
                    "INPUT_ARTIFACT_STALE"
                );
                add_captured(
                    &mut manifest,
                    &mut blobs,
                    &mut total,
                    &spool,
                    artifact.path.clone(),
                    bytes,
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
        for source in &mut manifest.files {
            if integrity_paths.contains(source.path.as_str())
                && source.module.is_empty()
                && source.language.is_empty()
            {
                source.scope = "PREPARATION".into();
            }
        }
    }
    manifest
        .files
        .sort_by(|a, b| (&a.path, &a.world).cmp(&(&b.path, &b.world)));
    let sealed = reader.into_inner().seal()?;
    for (digest, blob, size) in sealed.blobs {
        registry::retain_blob(&mut blobs, &mut total, digest, blob, size)?;
    }
    let observation_index = views::ObservationIndex::new(sealed.observations);
    let mut unit_views = BTreeMap::new();
    for (unit, mut manifest) in unit_manifests {
        manifest
            .files
            .sort_by(|a, b| (&a.path, &a.world).cmp(&(&b.path, &b.world)));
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
    let (project, checkout) = if historical {
        let path = root.to_string_lossy();
        (key("project", &[&path]), key("checkout", &[&path]))
    } else {
        identity(&root)
    };
    let target = codeana_model::worktree_target(&project, &checkout);
    let mut index_source = codeana_model::IndexSource {
        capture_policy: effective.capture_digest.clone(),
        inputs: if request.operation == Operation::Index {
            freshness::witnesses(&root, &effective, &manifest, &observations)
        } else {
            Vec::new()
        },
        ..Default::default()
    };
    if request.operation == codeana_model::Operation::Index
        || request.operation == codeana_model::Operation::Snapshot && request.name == "analysis"
    {
        index_source.git_commit = git(&root, &["rev-parse", "--verify", "HEAD"]);
        if index_source.git_commit.is_some() {
            index_source.git_ref = git(&root, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
        }
    }
    Ok(Capture {
        automatically_prepared: private.is_some(),
        source_tree: None,
        index_source,
        scope: CaptureScope::Task,
        root,
        project,
        checkout,
        target,
        effective,
        manifest,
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
        let listed = ignored_workspace_paths(root)?;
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
