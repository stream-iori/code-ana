//! Prepare grouped backend inputs and merge equivalent compiler contexts.
use super::{
    ArtifactPaths, BTreeSet, Command, InputCatalog, InputEntry, InputMode, Module, PreparedUnit,
    PrivateInputs, ProjectConfig, checked_path, child_config, fs, hash, hash_file,
    merge_prepared_modules, module_id, python, read_catalog, resolve_prepared_unit,
    resolve_task_configuration, run, rust, script, toml_text, typescript, unit_config_text,
    write_json,
};
use anyhow::{Context, Result, bail, ensure};
use codeana_model::SourceLanguage;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn generate(
    project: &Path,
    config: &ProjectConfig,
    generation: &Path,
    paths: &ArtifactPaths<'_>,
    private: Option<&PrivateInputs>,
    catalog: &mut InputCatalog,
    cancel: &AtomicBool,
) -> Result<()> {
    let preparation = config.inputs.as_ref().context("INPUTS_REQUIRED")?;
    let before = catalog.config_sha256.clone();
    let config_path = checked_path(project, ".code-ana/config.toml")?;
    let mut handled = BTreeSet::new();
    let mut external = None;
    for entry in &preparation.entries {
        ensure!(!cancel.load(Ordering::Acquire), "CANCELLED");
        if !handled.insert(entry.id.clone()) {
            continue;
        }
        let members = group_members(config, entry)?;
        handled.extend(members.clone());
        let directory = generation.join(&entry.id);
        fs::create_dir(&directory)?;
        if typescript::is_script(&entry.language) {
            catalog.units.extend(
                typescript::prepare_units(
                    project, config, entry, &members, &directory, paths, cancel,
                )
                .with_context(|| format!("{}: prepare JS/TS inputs", entry.id))?,
            );
            continue;
        }
        let inputs = EntryPreparation {
            project,
            config,
            entry,
            paths,
            cancel,
        };
        let files = EntryFiles::new(directory, entry);
        let child = child_config(config, &entry.language, &entry.root);
        fs::write(&files.input_config, toml_text(&child)?)?;
        let plain = entry.language == "java"
            && child
                .languages
                .java
                .as_ref()
                .is_some_and(|java| java.discovery.build_system == "plain");
        if private.is_some() && !plain && matches!(entry.language.as_str(), "java" | "rust" | "go")
        {
            catalog.units.push(existing_unit(
                project,
                &preparation.manifest,
                entry,
                &before,
                &mut external,
            )?);
        } else {
            catalog
                .units
                .push(inputs.prepare(&files, child, members, plain, private.is_some())?);
        }
    }
    ensure!(!cancel.load(Ordering::Acquire), "CANCELLED");
    ensure!(hash_file(&config_path)? == before, "INPUT_CONFIG_CHANGED");
    merge_units(project, config, private, catalog)
}

fn group_members(config: &ProjectConfig, entry: &InputEntry) -> Result<Vec<String>> {
    Ok(if typescript::is_script(&entry.language) {
        typescript::members(entry, config)?
    } else if entry.language == "python" {
        config
            .inputs
            .as_ref()
            .context("INPUTS_REQUIRED")?
            .entries
            .iter()
            .filter(|e| {
                e.language == "python"
                    && (e.id == entry.id
                        || entry.python.environment.is_some()
                            && e.python.environment == entry.python.environment)
            })
            .map(|e| e.id.clone())
            .collect::<Vec<_>>()
    } else {
        vec![entry.id.clone()]
    })
}

fn existing_unit(
    project: &Path,
    manifest: &str,
    entry: &InputEntry,
    before: &str,
    external: &mut Option<InputCatalog>,
) -> Result<PreparedUnit> {
    if external.is_none() {
        let existing = read_catalog(project, manifest).map_err(|_| {
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::BuildInputRequired,
                format!("{}: prepare {} inputs explicitly", entry.id, entry.language),
            )
        })?;
        ensure!(
            existing.schema_version == 3 && existing.config_sha256 == before,
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::BuildInputRequired,
                format!(
                    "{}: prepared {} inputs do not match this configuration",
                    entry.id, entry.language
                )
            )
        );
        *external = Some(existing);
    }
    let unit = external
        .as_ref()
        .unwrap()
        .units
        .iter()
        .find(|unit| {
            unit.backend.as_str() == entry.language
                && unit.entries.contains(&entry.id)
                && unit.mode != InputMode::FilesOnly
        })
        .with_context(|| {
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::BuildInputRequired,
                format!("{}: prepare {} inputs explicitly", entry.id, entry.language),
            )
        })?;
    Ok(unit.clone())
}

struct EntryFiles {
    directory: PathBuf,
    raw: PathBuf,
    normalized: PathBuf,
    log: PathBuf,
    input_config: PathBuf,
    manifest: PathBuf,
}

impl EntryFiles {
    fn new(directory: PathBuf, entry: &InputEntry) -> Self {
        let manifest = Path::new(&entry.root).join(entry.manifest.as_deref().unwrap_or(
            match entry.language.as_str() {
                "java" => "pom.xml",
                "go" => "go.mod",
                "rust" => "Cargo.toml",
                _ => "pyproject.toml",
            },
        ));
        Self {
            raw: directory.join("raw.json"),
            normalized: directory.join("inputs.json"),
            log: directory.join("prepare.log"),
            input_config: directory.join("request.toml"),
            directory,
            manifest,
        }
    }
}

struct EntryPreparation<'a> {
    project: &'a Path,
    config: &'a ProjectConfig,
    entry: &'a InputEntry,
    paths: &'a ArtifactPaths<'a>,
    cancel: &'a AtomicBool,
}

#[derive(Clone, Copy, Debug)]
enum PreparationOutcome {
    Semantic,
    SourceOnlyRequested,
    ClasspathPartial,
    ClasspathUnavailable,
    PythonDependencyMissing,
    FilesOnly,
}

impl PreparationOutcome {
    fn mode(self) -> InputMode {
        match self {
            Self::Semantic | Self::ClasspathPartial | Self::PythonDependencyMissing => {
                InputMode::Semantic
            }
            Self::SourceOnlyRequested | Self::ClasspathUnavailable => InputMode::SourceOnly,
            Self::FilesOnly => InputMode::FilesOnly,
        }
    }

    fn reason(self) -> Option<&'static str> {
        Some(match self {
            Self::Semantic => return None,
            Self::SourceOnlyRequested => "SOURCE_ONLY_REQUESTED",
            Self::ClasspathUnavailable => "CLASSPATH_UNAVAILABLE",
            Self::ClasspathPartial => "CLASSPATH_PARTIAL",
            Self::PythonDependencyMissing => "PYTHON_DEPENDENCY_ROOT_MISSING",
            Self::FilesOnly => "INPUT_CONTEXT_UNAVAILABLE",
        })
    }
}

impl EntryPreparation<'_> {
    fn prepare(
        &self,
        files: &EntryFiles,
        mut child: ProjectConfig,
        members: Vec<String>,
        plain: bool,
        private: bool,
    ) -> Result<PreparedUnit> {
        let outcome = if plain {
            ensure!(
                !child.modules.is_empty()
                    && child
                        .modules
                        .iter()
                        .all(|module| !module.source_roots.is_empty()),
                "JAVA_PLAIN_SOURCE_ROOT_REQUIRED"
            );
            fs::write(
                &files.log,
                "prepared explicit Java sources; no Maven execution\n",
            )?;
            PreparationOutcome::Semantic
        } else {
            match self.entry.language.as_str() {
                "java" => self.java(files, &mut child)?,
                "go" => self.go(files, &mut child)?,
                "rust" => self.rust(files, &mut child)?,
                "python" => self.python(files, &mut child, &members)?,
                _ => bail!("INPUT_LANGUAGE"),
            }
        };
        self.finish(files, child, members, plain, private, outcome)
    }

    fn java(&self, files: &EntryFiles, child: &mut ProjectConfig) -> Result<PreparationOutcome> {
        let Self {
            project,
            config,
            entry,
            paths,
            cancel,
            ..
        } = *self;
        let options = crate::maven_inputs::ExportOptions {
            project: project.to_path_buf(),
            manifest: Some(project.join(&files.manifest)),
            output: files.raw.clone(),
            maven: entry.java.maven.clone(),
            settings: entry.java.settings.clone(),
            profiles: entry.java.profiles.clone(),
            modules: vec![],
            scopes: if config.scan.scopes.is_empty() {
                vec!["MAIN".into()]
            } else {
                config
                    .scan
                    .scopes
                    .iter()
                    .filter(|s| matches!(s.as_str(), "MAIN" | "TEST"))
                    .cloned()
                    .collect()
            },
            offline: entry.java.offline,
            source_only: entry.java.source_only,
            timeout: entry.java.timeout,
            extension: entry.java.extension.clone(),
            java_home: entry.java.java_home.clone(),
        };
        Ok(match crate::maven_inputs::export(&options, cancel) {
            Ok(mut inputs) => {
                codeana_config::java_inputs::JavaInputs::read(
                    project,
                    &paths.artifact(&files.raw)?.path,
                )?;
                let names = inputs
                    .modules
                    .iter()
                    .map(|m| (m.id.clone(), module_id(entry, &m.root, config)))
                    .collect::<BTreeMap<_, _>>();
                for m in &mut inputs.modules {
                    m.id = names[&m.id].clone();
                    for deps in m.dependencies.values_mut() {
                        for id in deps {
                            *id = names[id].clone();
                        }
                    }
                    for dep in m.dependency_order.values_mut().flatten() {
                        if let codeana_config::java_inputs::DependencyInput::Reactor {
                            module,
                            ..
                        } = dep
                        {
                            *module = names[module].clone();
                        }
                    }
                }
                for failure in &mut inputs.dependency_failures {
                    failure.module = names[&failure.module].clone();
                }
                inputs.seal_classpaths();
                let outcome = if inputs.dependency_mode
                    == codeana_config::java_inputs::DependencyMode::Partial
                {
                    PreparationOutcome::ClasspathPartial
                } else if inputs.resolved_classpath {
                    PreparationOutcome::Semantic
                } else if inputs.dependency_mode
                    == codeana_config::java_inputs::DependencyMode::SourceOnlyRequested
                {
                    PreparationOutcome::SourceOnlyRequested
                } else {
                    PreparationOutcome::ClasspathUnavailable
                };
                child.modules = inputs
                    .modules
                    .iter()
                    .map(|m| {
                        let mut module = config
                            .modules
                            .iter()
                            .find(|v| v.language == "java" && v.root == m.root)
                            .cloned()
                            .unwrap_or_default();
                        module.id = m.id.clone();
                        module.language = "java".into();
                        module.root = m.root.clone();
                        if module.source_roots.is_empty() {
                            module.source_roots = m
                                .source_roots
                                .iter()
                                .filter(|r| {
                                    options.scopes.contains(&r.scope)
                                        || r.scope == "MAIN"
                                            && options.scopes.iter().any(|s| s == "TEST")
                                })
                                .map(|r| codeana_config::SourceRoot {
                                    path: r.path.clone(),
                                    scope: r.scope.clone(),
                                    label: None,
                                })
                                .collect();
                        }
                        module.analysis.source_version = Some(m.source_version.clone());
                        module
                    })
                    .collect();
                write_json(&files.normalized, &inputs)?;
                fs::write(&files.log, outcome.reason().unwrap_or("prepared"))?;
                outcome
            }
            Err(error) => {
                if cancel.load(Ordering::Acquire)
                    || !crate::maven_inputs::permits_files_only(&error)
                {
                    return Err(error);
                }
                fs::write(
                    &files.log,
                    crate::input_process::failure_details(&format!("{error:#}")),
                )?;
                PreparationOutcome::FilesOnly
            }
        })
    }

    fn go(&self, files: &EntryFiles, child: &mut ProjectConfig) -> Result<PreparationOutcome> {
        let entry = self.entry;
        let (sdk, adapter) = crate::go_inputs::sdk()?;
        let root = checked_path(self.project, &entry.root)?;
        ensure!(root.join("go.mod").is_file(), "GO_MODULE_REQUIRED");
        let mut cmd = Command::new(sdk.join("codeana-go-prepare"));
        cmd.current_dir(self.project)
            .arg(&entry.root)
            .arg(&files.raw)
            .arg(&entry.go.goos)
            .arg(&entry.go.goarch)
            .arg(entry.go.tags.join(","))
            .arg(if self.config.scan.scopes.iter().any(|s| s == "TEST") {
                "test"
            } else {
                "main"
            });
        ensure!(
            run(&mut cmd, &files.log, self.cancel, 300)?,
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::BuildInputRequired,
                format!("Go preparation failed, see {}", files.log.display())
            )
        );
        #[derive(serde::Deserialize)]
        struct Summary {
            inventory: BTreeMap<String, String>,
            selected: BTreeMap<String, String>,
        }
        let bytes = codeana_config::bounded_read(&files.raw, 32 << 20)?;
        let summary: Summary = serde_json::from_slice(&bytes)?;
        let module = module_id(entry, &entry.root, self.config);
        if child.modules.is_empty() {
            child.modules.push(Module {
                id: module.clone(),
                language: "go".into(),
                root: entry.root.clone(),
                manifest: Some("go.mod".into()),
                ..Default::default()
            });
        }
        write_json(
            &files.normalized,
            &codeana_model::go::Inputs {
                schema_version: codeana_model::go::INPUT_SCHEMA,
                module,
                root: entry.root.clone(),
                adapter,
                graph_hash: hash(&bytes),
                inventory: summary.inventory,
                selected: summary.selected,
            },
        )?;
        Ok(PreparationOutcome::Semantic)
    }

    fn rust(&self, files: &EntryFiles, child: &mut ProjectConfig) -> Result<PreparationOutcome> {
        let Self {
            project,
            config,
            entry,
            cancel,
            ..
        } = *self;
        let mut command = Command::new("python3");
        command
            .arg("-I")
            .arg(script("rust")?)
            .arg("--project")
            .arg(project)
            .arg("--output")
            .arg(&files.raw)
            .arg("--entry-manifest")
            .arg(&files.manifest)
            .arg("--namespace")
            .arg(&entry.id)
            .arg("--config-file")
            .arg(&files.input_config)
            .arg("--cargo")
            .arg(&entry.rust.cargo)
            .arg("--rustc")
            .arg(&entry.rust.rustc)
            .current_dir(project);
        for value in &entry.rust.cargo_configs {
            command.arg("--cargo-config").arg(value);
        }
        if let Some(path) = &entry.rust.build_messages {
            command.arg("--build-messages").arg(path);
        }
        Ok(if run(&mut command, &files.log, cancel, 300)? {
            let mut inputs: rust::Inputs = serde_json::from_slice(&fs::read(&files.raw)?)?;
            inputs.validate().map_err(anyhow::Error::msg)?;
            child.modules.clear();
            let mut seen = BTreeSet::new();
            for input in inputs.crates.iter_mut().filter(|c| c.publish) {
                input.module = module_id(entry, &input.directory, config);
                if seen.insert(input.module.clone()) {
                    let mut module = config
                        .modules
                        .iter()
                        .find(|m| m.language == "rust" && m.root == input.directory)
                        .cloned()
                        .unwrap_or_default();
                    module.id = input.module.clone();
                    module.root = input.directory.clone();
                    module.language = "rust".into();
                    child.modules.push(module);
                }
            }
            inputs.policy = codeana_config::rust_inputs::policy(child)?;
            write_json(&files.normalized, &inputs)?;
            PreparationOutcome::Semantic
        } else {
            PreparationOutcome::FilesOnly
        })
    }

    fn python(
        &self,
        files: &EntryFiles,
        child: &mut ProjectConfig,
        members: &[String],
    ) -> Result<PreparationOutcome> {
        let Self {
            project,
            config,
            cancel,
            ..
        } = *self;
        #[derive(serde::Serialize)]
        struct PythonRequest<'a> {
            project: &'a Path,
            output: &'a Path,
            config: &'a ProjectConfig,
            members: &'a [String],
        }
        let request = files.directory.join("request.json");
        write_json(
            &request,
            &PythonRequest {
                project,
                output: &files.raw,
                config,
                members,
            },
        )?;
        let mut command = Command::new("python3");
        command
            .arg("-I")
            .arg(script("python")?)
            .arg("--prepare-request")
            .arg(request)
            .current_dir(project);
        Ok(if run(&mut command, &files.log, cancel, 300)? {
            let inputs: python::Inputs = serde_json::from_slice(&fs::read(&files.raw)?)?;
            inputs.validate().map_err(anyhow::Error::msg)?;
            child.modules.clear();
            let mut seen = BTreeSet::new();
            for root in inputs
                .roots
                .iter()
                .filter(|r| inputs.contexts.iter().any(|c| c.publishes(r)))
            {
                let owner = root.module.as_ref().context("PYTHON_ROOT_MODULE")?;
                if seen.insert(owner.clone()) {
                    let original = config.modules.iter().find(|m| &m.id == owner);
                    let mut module = original.cloned().unwrap_or_else(|| Module {
                        id: owner.clone(),
                        language: "python".into(),
                        root: root.path.clone(),
                        ..Default::default()
                    });
                    module.source_roots.clear();
                    child.modules.push(module);
                }
            }
            write_json(&files.normalized, &inputs)?;
            if inputs.contexts.iter().any(|c| !c.gaps.is_empty()) {
                PreparationOutcome::PythonDependencyMissing
            } else {
                PreparationOutcome::Semantic
            }
        } else {
            PreparationOutcome::FilesOnly
        })
    }

    fn finish(
        &self,
        files: &EntryFiles,
        mut child: ProjectConfig,
        members: Vec<String>,
        plain: bool,
        private: bool,
        outcome: PreparationOutcome,
    ) -> Result<PreparedUnit> {
        let Self { entry, paths, .. } = *self;
        if private
            && matches!(
                outcome,
                PreparationOutcome::FilesOnly | PreparationOutcome::PythonDependencyMissing
            )
        {
            let detail = fs::read_to_string(&files.log).unwrap_or_default();
            let detail = detail
                .lines()
                .last()
                .unwrap_or_default()
                .chars()
                .take(512)
                .collect::<String>();
            bail!(codeana_model::DomainError::new(
                codeana_model::ErrorCode::BuildInputRequired,
                format!(
                    "{}: correct {} inputs and run index build --prepare ({detail})",
                    entry.id, entry.language
                ),
            ));
        }
        let mut artifacts = vec![];
        let configuration = if !matches!(outcome, PreparationOutcome::FilesOnly) {
            let normalized_path = if plain {
                String::new()
            } else {
                paths.artifact(&files.normalized)?.path
            };
            match entry.language.as_str() {
                "java" if plain => {}
                "java" => {
                    child
                        .languages
                        .java
                        .as_mut()
                        .unwrap()
                        .discovery
                        .inputs_manifest = Some(normalized_path)
                }
                "go" => {
                    child
                        .languages
                        .go
                        .as_mut()
                        .unwrap()
                        .discovery
                        .inputs_manifest = Some(normalized_path)
                }
                "rust" => {
                    child
                        .languages
                        .rust
                        .as_mut()
                        .unwrap()
                        .discovery
                        .inputs_manifest = Some(normalized_path)
                }
                "python" => {
                    child
                        .languages
                        .python
                        .as_mut()
                        .unwrap()
                        .discovery
                        .inputs_manifest = Some(normalized_path)
                }
                _ => unreachable!(),
            }
            let path = files.directory.join("config.toml");
            fs::write(&path, unit_config_text(&child)?)?;
            if !plain {
                artifacts.push(paths.artifact(&files.raw)?);
                artifacts.push(paths.artifact(&files.normalized)?);
            }
            Some(paths.artifact(&path)?)
        } else {
            None
        };
        Ok(PreparedUnit {
            id: entry.id.clone(),
            backend: SourceLanguage::lookup(&entry.language)
                .context("INPUT_LANGUAGE")?
                .backend(),
            source_languages: vec![
                SourceLanguage::lookup(&entry.language).context("INPUT_LANGUAGE")?,
            ],
            entries: members.clone(),
            modules: if child.modules.is_empty() {
                members.clone()
            } else {
                child.modules.iter().map(|m| m.id.clone()).collect()
            },
            roots: members
                .iter()
                .map(|id| {
                    self.config
                        .inputs
                        .as_ref()
                        .expect("input preparation")
                        .entries
                        .iter()
                        .find(|e| &e.id == id)
                        .unwrap()
                        .root
                        .clone()
                })
                .collect(),
            mode: outcome.mode(),
            reason: outcome.reason().map(str::to_owned),
            log: Some(paths.artifact(&files.log)?.path),
            config: configuration,
            artifacts,
        })
    }
}

fn merge_units(
    project: &Path,
    config: &ProjectConfig,
    private: Option<&PrivateInputs>,
    catalog: &mut InputCatalog,
) -> Result<()> {
    // Validate normalized views before making any generation active.
    let parent = resolve_task_configuration(project, config.clone())?;
    let mut modules = Vec::new();
    let mut normalized: BTreeMap<String, (PreparedUnit, String)> = BTreeMap::new();
    for unit in std::mem::take(&mut catalog.units) {
        let semantic = if let Some(config) = &unit.config {
            let effective = resolve_prepared_unit(project, &parent.context, config, private)?;
            merge_prepared_modules(&mut modules, &effective.config.modules, unit.backend)?;
            effective.semantic_digest
        } else {
            String::new()
        };
        merge_unit(&mut normalized, unit, semantic)?;
    }
    ensure!(normalized.len() <= 256, "INPUT_CATALOG_UNIT_LIMIT");
    catalog.units = normalized.into_values().map(|(unit, _)| unit).collect();
    Ok(())
}

fn merge_unit(
    units: &mut BTreeMap<String, (PreparedUnit, String)>,
    mut unit: PreparedUnit,
    semantic: String,
) -> Result<()> {
    if let Some((previous, identity)) = units.get_mut(&unit.id) {
        ensure!(
            unit.backend == codeana_model::AnalysisBackend::TypeScript
                && previous.backend == unit.backend
                && unit.mode == InputMode::Semantic
                && previous.mode == unit.mode
                && previous.source_languages == unit.source_languages
                && !semantic.is_empty()
                && *identity == semantic,
            "INPUT_CONTEXT_CONFLICT: {}",
            unit.id
        );
        let mut entries = previous
            .entries
            .iter()
            .cloned()
            .zip(previous.roots.iter().cloned())
            .collect::<BTreeMap<_, _>>();
        for (entry, root) in unit.entries.into_iter().zip(unit.roots) {
            if let Some(old) = entries.insert(entry, root.clone()) {
                ensure!(old == root, "INPUT_CONTEXT_ROOT_CONFLICT");
            }
        }
        (previous.entries, previous.roots) = entries.into_iter().unzip();
        previous.artifacts.append(&mut unit.artifacts);
        // Keep every declared preparation byte authenticated even when
        // its equivalent compiler context executes only once.
        previous.artifacts.extend(unit.config);
    } else {
        units.insert(unit.id.clone(), (unit, semantic));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_config::inputs::InputArtifact;
    use codeana_config::inputs::InputPreparation;
    use codeana_model::AnalysisBackend;

    #[test]
    fn preparation_reports_the_mode_and_reason_as_a_pair() {
        use PreparationOutcome::*;
        for (outcome, mode, reason) in [
            (Semantic, InputMode::Semantic, None),
            (
                SourceOnlyRequested,
                InputMode::SourceOnly,
                Some("SOURCE_ONLY_REQUESTED"),
            ),
            (
                ClasspathUnavailable,
                InputMode::SourceOnly,
                Some("CLASSPATH_UNAVAILABLE"),
            ),
            (
                PythonDependencyMissing,
                InputMode::Semantic,
                Some("PYTHON_DEPENDENCY_ROOT_MISSING"),
            ),
            (
                FilesOnly,
                InputMode::FilesOnly,
                Some("INPUT_CONTEXT_UNAVAILABLE"),
            ),
        ] {
            assert_eq!(
                (outcome.mode(), outcome.reason()),
                (mode, reason),
                "{outcome:?}"
            );
        }
    }

    fn artifact(path: &str) -> InputArtifact {
        InputArtifact {
            path: path.into(),
            sha256: hash(path.as_bytes()),
            bytes: path.len() as u64,
        }
    }

    fn unit(entry: &str, backend: AnalysisBackend, language: SourceLanguage) -> PreparedUnit {
        PreparedUnit {
            id: "compiler".into(),
            backend,
            source_languages: vec![language],
            entries: vec![entry.into()],
            modules: vec![entry.into()],
            roots: vec![entry.into()],
            mode: InputMode::Semantic,
            reason: None,
            log: None,
            config: Some(artifact(&format!("{entry}/config"))),
            artifacts: vec![artifact(entry)],
        }
    }

    #[test]
    fn private_preparation_reuses_only_matching_external_semantic_inputs() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let project = directory.path().canonicalize()?;
        let entry = InputEntry {
            id: "crate".into(),
            language: "rust".into(),
            ..Default::default()
        };
        let name = "catalog.json";
        let read = |cache: &mut Option<InputCatalog>| {
            existing_unit(&project, name, &entry, "current", cache)
        };
        assert!(read(&mut None).is_err());
        let mut catalog = InputCatalog {
            schema_version: 3,
            config_sha256: "old".into(),
            units: vec![unit("crate", AnalysisBackend::Rust, SourceLanguage::Rust)],
        };
        let path = project.join(name);
        write_json(&path, &catalog)?;
        assert!(
            read(&mut None)
                .unwrap_err()
                .to_string()
                .contains("do not match")
        );
        catalog.config_sha256 = "current".into();
        catalog.units[0].mode = InputMode::FilesOnly;
        write_json(&path, &catalog)?;
        assert!(read(&mut None).is_err());
        catalog.units[0].mode = InputMode::Semantic;
        write_json(&path, &catalog)?;
        let mut cached = None;
        assert_eq!(read(&mut cached)?.id, "compiler");
        fs::remove_file(path)?;
        assert_eq!(read(&mut cached)?.entries, ["crate"]);
        Ok(())
    }

    #[test]
    fn unavailable_inputs_keep_the_explicit_log_and_explain_private_preparation() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let project = scratch.path();
        let entry = InputEntry {
            id: "tools".into(),
            root: "src".into(),
            language: "python".into(),
            ..Default::default()
        };
        let config = ProjectConfig {
            inputs: Some(InputPreparation {
                entries: vec![entry.clone()],
                ..Default::default()
            }),
            ..Default::default()
        };
        let paths = ArtifactPaths {
            directory: project,
            prefix: Path::new("artifacts"),
        };
        let cancel = AtomicBool::new(false);
        let prepare = EntryPreparation {
            project,
            config: &config,
            entry: &entry,
            paths: &paths,
            cancel: &cancel,
        };
        let files = EntryFiles::new(project.to_owned(), &entry);
        fs::write(&files.log, "metadata reader started\nmissing dependency\n")?;
        for outcome in [
            PreparationOutcome::FilesOnly,
            PreparationOutcome::PythonDependencyMissing,
        ] {
            let error = prepare
                .finish(
                    &files,
                    ProjectConfig::default(),
                    vec![entry.id.clone()],
                    false,
                    true,
                    outcome,
                )
                .unwrap_err();
            let reason = error.downcast_ref::<codeana_model::DomainError>().unwrap();
            assert_eq!(reason.code, codeana_model::ErrorCode::BuildInputRequired);
            assert!(error.to_string().contains("missing dependency"));
            assert!(!error.to_string().contains("metadata reader started"));
        }
        let unit = prepare.finish(
            &files,
            ProjectConfig::default(),
            vec![entry.id.clone()],
            false,
            false,
            PreparationOutcome::FilesOnly,
        )?;
        assert_eq!(unit.mode, InputMode::FilesOnly);
        assert_eq!(unit.reason.as_deref(), Some("INPUT_CONTEXT_UNAVAILABLE"));
        assert_eq!(unit.log.as_deref(), Some("artifacts/prepare.log"));
        assert_eq!(unit.roots, ["src"]);
        assert!(unit.config.is_none());
        Ok(())
    }

    #[test]
    fn equivalent_script_groups_keep_all_inputs_and_reject_conflicting_roots() -> Result<()> {
        let mut merged = BTreeMap::new();
        let script = |entry| {
            unit(
                entry,
                AnalysisBackend::TypeScript,
                SourceLanguage::TypeScript,
            )
        };
        merge_unit(&mut merged, script("z"), "same".into())?;
        merge_unit(&mut merged, script("a"), "same".into())?;
        let compiled = &merged["compiler"].0;
        assert_eq!(compiled.entries, ["a", "z"]);
        assert_eq!(compiled.roots, ["a", "z"]);
        assert_eq!(
            compiled
                .artifacts
                .iter()
                .map(|a| a.path.as_str())
                .collect::<Vec<_>>(),
            ["z", "a", "a/config"]
        );
        assert!(merge_unit(&mut merged, script("a"), "other".into()).is_err());
        let mut conflict = script("a");
        conflict.roots[0] = "other".into();
        assert!(
            merge_unit(&mut merged, conflict, "same".into())
                .unwrap_err()
                .to_string()
                .contains("INPUT_CONTEXT_ROOT_CONFLICT")
        );
        Ok(())
    }
}
