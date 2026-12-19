//! Read the explicit native inventory. This module never runs Go, Node or a
//! target build and never imports the private engine protobuf.
use super::{
    Capture, CaptureManifest, CaptureScope, DeclaredLink, EntryKind, InputReader,
    PreparationRequired, ProjectConfig, ResolvedContext, ScriptDiscovery, UnitInput, glob, hash,
    inputs, register_captured, relative,
};
use anyhow::{Context, Result, ensure};
use codeana_model::typescript::Inputs;
use codeana_model::{AnalysisBackend, SourceLanguage, SourceUnit, key, safe_path};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub fn configuration(
    config: &ProjectConfig,
) -> Result<Option<(&ScriptDiscovery, Vec<SourceLanguage>)>> {
    let mut discovery: Option<&ScriptDiscovery> = None;
    let mut enabled = Vec::new();
    for (language, script) in [
        (SourceLanguage::JavaScript, &config.languages.javascript),
        (SourceLanguage::TypeScript, &config.languages.typescript),
    ] {
        let Some(script) = script
            .as_ref()
            .filter(|script| script.enabled == Some(true))
        else {
            continue;
        };
        if let Some(previous) = discovery {
            ensure!(
                previous.dependency_roots == script.discovery.dependency_roots,
                "TYPESCRIPT_CONTEXT_CONFLICT: JS/TS in one backend require the same ordered dependency roots"
            );
        }
        for root in &script.discovery.dependency_roots {
            ensure!(
                !root.is_empty()
                    && !root.contains('\0')
                    && (Path::new(root).is_absolute() || relative(root)),
                "TYPESCRIPT_DEPENDENCY_ROOT"
            );
            ensure!(
                root != "/"
                    && !Path::new(root)
                        .components()
                        .any(|part| matches!(part, std::path::Component::ParentDir)),
                "TYPESCRIPT_DEPENDENCY_ROOT"
            );
        }
        ensure!(
            script
                .discovery
                .dependency_roots
                .iter()
                .collect::<BTreeSet<_>>()
                .len()
                == script.discovery.dependency_roots.len(),
            "TYPESCRIPT_DEPENDENCY_ROOT_DUPLICATE"
        );
        if discovery.is_none_or(|previous| previous.inputs_manifest.is_none()) {
            discovery = Some(&script.discovery);
        }
        enabled.push(language);
    }
    Ok(discovery.map(|discovery| (discovery, enabled)))
}

// Descriptor locations authenticate prepared bytes; equivalent locations do
// not define separate compiler contexts or backend allocations.
fn manifest_paths(config: &ProjectConfig) -> BTreeSet<&str> {
    [&config.languages.javascript, &config.languages.typescript]
        .into_iter()
        .filter_map(|script| script.as_ref())
        .filter(|script| script.enabled == Some(true))
        .filter_map(|script| script.discovery.inputs_manifest.as_deref())
        .collect()
}

fn read_inventory(
    project: &Path,
    path: &str,
    reader: &dyn InputReader,
) -> Result<(Vec<u8>, Inputs)> {
    ensure!(safe_path(path), "TYPESCRIPT_MANIFEST_PATH");
    let bytes = reader.preparation(project, path, 32 << 20)?;
    let inputs: Inputs = serde_json::from_slice(&bytes)?;
    inputs.validate().map_err(anyhow::Error::msg)?;
    Ok((bytes, inputs))
}

pub(crate) fn discover_using(
    project: &Path,
    config: &ProjectConfig,
    semantic: bool,
    reader: &dyn InputReader,
) -> Result<Option<Inputs>> {
    let Some((discovery, enabled)) = configuration(config)? else {
        return Ok(None);
    };
    if !semantic {
        return Ok(None);
    }
    let mut inventories = manifest_paths(config).into_iter();
    let first = inventories
        .next()
        .context(PreparationRequired::new("TYPESCRIPT_INPUTS_REQUIRED"))?;
    let (_, inputs) = read_inventory(project, first, reader)?;
    let identity = inputs.semantic_digest();
    for path in inventories {
        let (_, other) = read_inventory(project, path, reader)?;
        ensure!(
            other.semantic_digest() == identity,
            "TYPESCRIPT_CONTEXT_CONFLICT: normalized JS/TS inventories differ"
        );
    }
    let dependencies = discovery
        .dependency_roots
        .iter()
        .map(|path| {
            let path = Path::new(path);
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                project.join(path)
            }
        })
        .collect::<Vec<_>>();
    for context in &inputs.contexts {
        ensure!(
            Path::new(&context.root).starts_with(project)
                && Path::new(&context.config_path).starts_with(project),
            PreparationRequired::new("TYPESCRIPT_PROJECT_ROOT")
        );
        ensure!(
            context
                .publish_languages
                .iter()
                .all(|language| enabled.contains(language)),
            "TYPESCRIPT_PUBLICATION_DISABLED: prepare inputs after changing enabled languages"
        );
        for file in &context.files {
            let path = Path::new(&file.path);
            ensure!(
                path.starts_with(project) || dependencies.iter().any(|root| path.starts_with(root)),
                "TYPESCRIPT_INPUT_OUTSIDE_DECLARED_ROOTS: {}",
                file.path
            );
            if file.role == codeana_model::typescript::FileRole::Publish {
                ensure!(
                    path.starts_with(project),
                    "TYPESCRIPT_PUBLICATION_OUTSIDE_PROJECT"
                );
            }
        }
    }
    Ok(Some(inputs))
}

fn captured_path(project: &Path, path: &Path) -> Result<String> {
    if let Ok(relative) = path.strip_prefix(project) {
        let path = relative.to_str().context("NON_UTF8_CAPTURE_PATH")?;
        ensure!(safe_path(path), "TYPESCRIPT_CAPTURE_PATH");
        return Ok(path.into());
    }
    Ok(format!(
        ".code-ana/typescript-dependencies/{}",
        hash(path.as_os_str().as_encoded_bytes())
    ))
}
fn within(path: &Path, project: &Path, dependencies: &[PathBuf]) -> bool {
    path.starts_with(project) || dependencies.iter().any(|root| path.starts_with(root))
}
fn ancestor_lookup(path: &Path, project: &Path, dependencies: &[PathBuf]) -> bool {
    std::iter::once(project)
        .chain(dependencies.iter().map(PathBuf::as_path))
        .any(|root| {
            root.ancestors().any(|ancestor| {
                path == ancestor.join("package.json")
                    || path.starts_with(ancestor.join("node_modules"))
            })
        })
}

fn validate_spelling(
    reader: &std::cell::RefCell<crate::capture::CaptureReader>,
    path: &Path,
    project: &Path,
    dependencies: &[PathBuf],
) -> Result<()> {
    for entry in path.ancestors() {
        if entry == project || dependencies.iter().any(|root| entry == root) {
            break;
        }
        if !within(entry, project, dependencies) {
            break;
        }
        ensure!(
            reader.borrow_mut().has_exact_spelling(entry)?,
            "TYPESCRIPT_INPUT_SPELLING_STALE: {}",
            entry.display()
        );
    }
    Ok(())
}

pub(super) fn capture(
    project: &Path,
    effective: &ResolvedContext,
    manifest: &mut CaptureManifest,
    reader: &std::cell::RefCell<crate::capture::CaptureReader>,
) -> Result<()> {
    use codeana_model::typescript::{FileRole, LookupKind};
    let Some(inputs) = effective.typescript_inputs() else {
        return Ok(());
    };
    let (discovery, _) =
        configuration(&effective.config)?.context("TYPESCRIPT_CONFIGURATION_REQUIRED")?;
    let selected = inputs
        .contexts
        .iter()
        .map(|context| &context.unit)
        .collect::<BTreeSet<_>>();
    for descriptor in manifest_paths(&effective.config) {
        let (_, mut current) = read_inventory(project, descriptor, reader)?;
        current
            .contexts
            .retain(|context| selected.contains(&context.unit));
        ensure!(
            current.semantic_digest() == inputs.semantic_digest(),
            "TYPESCRIPT_MANIFEST_CHANGED"
        );
        if !reader.borrow().private_preparation() {
            let identity = reader
                .borrow_mut()
                .file_identity(&inputs::checked_path(project, descriptor)?, 32 << 20)?;
            register_captured(
                manifest,
                descriptor.into(),
                identity,
                (
                    String::new(),
                    "PREPARATION".into(),
                    String::new(),
                    String::new(),
                ),
            )?;
        }
    }
    let dependencies = discovery
        .dependency_roots
        .iter()
        .map(|root| {
            if Path::new(root).is_absolute() {
                PathBuf::from(root)
            } else {
                project.join(root)
            }
        })
        .collect::<Vec<_>>();
    for root in &dependencies {
        // Declared dependency roots authorize their descendants. Absent roots
        // are observed below without broadening access to a parent directory.
        if root.is_dir() {
            reader.borrow_mut().allow_directory(root)?;
        }
    }
    let includes = glob(&effective.config.scan.include)?;
    let excludes = glob(&effective.config.scan.exclude)?;
    let text_only = glob(&effective.config.scan.text_only)?;
    let modules = effective
        .config
        .modules
        .iter()
        .map(|module| {
            Ok((
                module.id.as_str(),
                (
                    module,
                    glob(&module.scan.include)?,
                    glob(&module.scan.exclude)?,
                    glob(&module.scan.text_only)?,
                ),
            ))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    for context in &inputs.contexts {
        ensure!(
            reader
                .borrow_mut()
                .case_sensitive(Path::new(&context.config_path))?
                == context.case_sensitive,
            PreparationRequired::at(
                "TYPESCRIPT_CASE_RULES_STALE",
                Path::new(&context.config_path)
            )
        );
        for link in &context.links {
            ensure!(
                within(Path::new(&link.path), project, &dependencies)
                    && within(Path::new(&link.allowed_root), project, &dependencies),
                "TYPESCRIPT_LINK_OUTSIDE_DECLARED_ROOTS"
            );
        }
        reader.borrow_mut().declare_links(
            &context
                .links
                .iter()
                .map(|link| DeclaredLink {
                    path: link.path.clone().into(),
                    target: link.target.clone().into(),
                })
                .collect::<Vec<_>>(),
        )?;
        if !context.case_sensitive {
            for link in &context.links {
                validate_spelling(reader, Path::new(&link.path), project, &dependencies)?;
            }
        }
        for directory in &context.directories {
            let path = Path::new(&directory.path);
            let inside = within(path, project, &dependencies);
            ensure!(
                inside
                    || (!directory.listing_complete
                        && (project.starts_with(path)
                            || dependencies.iter().any(|root| root.starts_with(path)))),
                "TYPESCRIPT_DIRECTORY_OUTSIDE_DECLARED_ROOTS"
            );
            if !inside {
                reader.borrow_mut().allow_lookup(path)?;
            }
            ensure!(
                reader.borrow_mut().entry_kind(path)? == Some(EntryKind::Directory),
                PreparationRequired::at("TYPESCRIPT_DIRECTORY_STALE", path)
            );
            if inside && !context.case_sensitive {
                validate_spelling(reader, path, project, &dependencies)?;
            }
            if directory.listing_complete {
                let entries = reader.borrow_mut().directory_copy(path)?;
                let mut files = BTreeSet::new();
                let mut directories = BTreeSet::new();
                for (name, kind) in entries {
                    if (path == Path::new(&context.root)
                        || path == project
                        || dependencies.iter().any(|root| root == path))
                        && (name == ".code-ana"
                            || (!context.case_sensitive && name.eq_ignore_ascii_case(".code-ana")))
                    {
                        continue;
                    }
                    let is_directory = if kind == "link" {
                        let target = reader.borrow_mut().entry_kind(&path.join(&name))?;
                        ensure!(
                            matches!(target, Some(EntryKind::File | EntryKind::Directory)),
                            PreparationRequired::at("TYPESCRIPT_DIRECTORY_STALE", path)
                        );
                        target == Some(EntryKind::Directory)
                    } else {
                        ensure!(
                            matches!(kind.as_str(), "file" | "directory"),
                            "TYPESCRIPT_DIRECTORY_ENTRY_UNSUPPORTED"
                        );
                        kind == "directory"
                    };
                    if is_directory {
                        directories.insert(name);
                    } else {
                        files.insert(name);
                    }
                }
                ensure!(
                    files
                        .iter()
                        .eq(directory.files.iter().collect::<BTreeSet<_>>().into_iter())
                        && directories.iter().eq(directory
                            .directories
                            .iter()
                            .collect::<BTreeSet<_>>()
                            .into_iter()),
                    PreparationRequired::at("TYPESCRIPT_DIRECTORY_STALE", path)
                );
            }
        }
        for absent in &context.absent {
            let path = Path::new(&absent.path);
            ensure!(
                within(path, project, &dependencies)
                    || ancestor_lookup(path, project, &dependencies),
                "TYPESCRIPT_LOOKUP_OUTSIDE_DECLARED_ROOTS"
            );
            if !path.starts_with(project) {
                reader.borrow_mut().allow_lookup(path)?;
            }
            let actual = reader.borrow_mut().entry_kind(path)?;
            let wanted = match absent.kind {
                LookupKind::File => EntryKind::File,
                LookupKind::Directory => EntryKind::Directory,
            };
            ensure!(
                actual != Some(wanted),
                PreparationRequired::at("TYPESCRIPT_MISSING_LOOKUP_STALE", path)
            );
        }
        for file in &context.files {
            let path = Path::new(&file.path);
            ensure!(
                within(path, project, &dependencies),
                "TYPESCRIPT_INPUT_OUTSIDE_DECLARED_ROOTS"
            );
            if !context.case_sensitive {
                validate_spelling(reader, path, project, &dependencies)?;
            }
            let name = captured_path(project, path)?;
            if file.role == FileRole::Control {
                ensure!(!excludes.is_match(&name), "CONTROL_INPUT_EXCLUDED: {name}");
            }
            let (digest, size) = reader.borrow_mut().file_identity(path, 32 << 20)?;
            ensure!(
                digest == file.sha256 && size as u64 == file.bytes,
                PreparationRequired::at("TYPESCRIPT_INPUT_STALE", path)
            );
            let publish = file.role == FileRole::Publish;
            let scope = file.scope.clone().unwrap_or_else(|| {
                if file.role == FileRole::Control {
                    "CONTROL".into()
                } else {
                    "DEPENDENCY".into()
                }
            });
            let module_selected = if let Some((module, include, exclude, text)) =
                file.module.as_deref().and_then(|id| modules.get(id))
            {
                ensure!(
                    SourceLanguage::lookup(&module.language)
                        .is_some_and(|language| language.backend() == AnalysisBackend::TypeScript),
                    "TYPESCRIPT_MODULE_OWNER_CONFLICT"
                );
                (module.scan.scopes.is_empty() || module.scan.scopes.contains(&scope))
                    && (module.scan.include.is_empty() || include.is_match(&name))
                    && !exclude.is_match(&name)
                    && !text.is_match(&name)
                    && path.starts_with(project.join(&module.root))
                    && (module.source_roots.is_empty()
                        || module.source_roots.iter().any(|root| {
                            root.scope == scope
                                && path.starts_with(project.join(&module.root).join(&root.path))
                        }))
            } else {
                true
            };
            let selected = publish
                && module_selected
                && includes.is_match(&name)
                && !excludes.is_match(&name)
                && !text_only.is_match(&name)
                && effective.config.scan.scopes.contains(&scope);
            let owner = SourceUnit {
                path: name,
                hash: digest,
                size: size as u64,
                module: file.module.clone().unwrap_or_default(),
                scope,
                language: file
                    .language
                    .map(|language| language.as_str().to_owned())
                    .unwrap_or_default(),
                world: file
                    .world
                    .as_ref()
                    .map(|world| world.to_string())
                    .unwrap_or_else(|| {
                        if file.role == FileRole::Control {
                            "files".into()
                        } else {
                            key("typescript-auxiliary", &[&context.unit])
                        }
                    }),
                auxiliary: !selected && file.role != FileRole::Control,
            };
            let dependency = file.role == FileRole::Auxiliary
                && (!path.starts_with(project)
                    || path
                        .components()
                        .any(|part| part.as_os_str() == "node_modules")
                    || dependencies.iter().any(|root| path.starts_with(root)));
            manifest.register_role(owner, dependency)?;
        }
    }
    Ok(())
}

/// Build references only from one sealed unit. Origin paths are never used as
/// content locations, and filtered sources remain available solely as auxiliary.
/// The caller retains the capture lease until all worker consumers stop.
pub fn frozen_inputs(capture: &Capture) -> Result<codeana_model::typescript::FrozenInputs> {
    use codeana_model::typescript as ts;
    let CaptureScope::Unit(unit) = &capture.scope else {
        anyhow::bail!("CAPTURE_UNIT_REQUIRED")
    };
    let metadata = capture
        .effective
        .inputs
        .iter()
        .find_map(|input| match input {
            UnitInput::TypeScript { metadata } => Some(metadata.clone()),
            _ => None,
        })
        .context("TYPESCRIPT_INPUTS_REQUIRED")?;
    ensure!(
        metadata.contexts.len() == 1 && metadata.contexts[0].unit == *unit,
        "TYPESCRIPT_FROZEN_CONTEXT_REQUIRED"
    );
    let mut owners: BTreeMap<&str, Vec<&SourceUnit>> = BTreeMap::new();
    for source in &capture.manifest.files {
        owners.entry(source.path.as_str()).or_default().push(source);
    }
    let mut files = Vec::with_capacity(metadata.contexts[0].files.len());
    for file in &metadata.contexts[0].files {
        let path = captured_path(&capture.root, Path::new(&file.path))?;
        let source = owners
            .get(path.as_str())
            .context("TYPESCRIPT_CAPTURE_FILE_MISSING")?
            .iter()
            .copied()
            .find(|source| {
                source.path == path
                    && source.hash == file.sha256
                    && source.size == file.bytes
                    && source.language
                        == file
                            .language
                            .map(|language| language.as_str())
                            .unwrap_or_default()
                    && (file.role != ts::FileRole::Publish
                        || (Some(source.module.as_str()) == file.module.as_deref()
                            && Some(source.scope.as_str()) == file.scope.as_deref()
                            && file
                                .world
                                .as_ref()
                                .is_some_and(|world| world.as_str() == source.world)))
            })
            .context("TYPESCRIPT_CAPTURE_FILE_MISSING")?;
        let blob = capture
            .blobs
            .get(&file.sha256)
            .context("TYPESCRIPT_CAPTURE_BLOB_MISSING")?;
        files.push(ts::FrozenFile {
            source: file.path.clone(),
            input: blob.as_ref().to_path_buf(),
            publish: file.role == ts::FileRole::Publish && !source.auxiliary,
        });
    }
    let frozen = ts::FrozenInputs {
        schema_version: ts::FROZEN_INPUT_SCHEMA,
        publication_root: capture.root.clone(),
        inputs: metadata,
        files,
    };
    frozen.validate().map_err(anyhow::Error::msg)?;
    Ok(frozen)
}
