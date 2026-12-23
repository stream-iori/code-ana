use super::{
    Artifact, BTreeSet, DependencyInput, DependencyMode, ExportDiscovery, ExportOptions,
    ExportReceipt, InputModule, InputRoot, JavaInputs, PreparedExport, Session, attr, children,
    hash, hash_file, inside, parse, relative, relative_root, resolve,
};
use anyhow::{Context, Result, bail, ensure};
use codeana_config::java_inputs::ClasspathStatus;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub(super) fn assemble_export(
    prepared: PreparedExport,
    discovered: ExportDiscovery,
    session: &Session,
    options: &ExportOptions,
    cancel: &AtomicBool,
) -> Result<(JavaInputs, tempfile::TempDir)> {
    let PreparedExport {
        root,
        scopes,
        profiles,
        extension,
        mut external,
        mut control,
        nonce,
        tests,
        tmp,
        ..
    } = prepared;
    let ExportDiscovery {
        names,
        selected,
        metadata_hash,
        inputs,
        inputs_hash,
        classpath_rounds,
    } = discovered;
    let doc = parse(&inputs)?;
    let inventory: Vec<_> = children(doc.root_element(), "module").collect();
    ensure!(
        inventory.len() == names.len(),
        codeana_model::DomainError::new(codeana_model::ErrorCode::MavenModuleInventoryChanged, "")
    );
    let mut observed = BTreeSet::new();
    let mut failures = Vec::new();
    let mut records = Vec::new();
    let mut active = Vec::new();
    let mut model_hashes = Vec::new();
    let mut artifact_hashes: BTreeMap<PathBuf, String> = BTreeMap::new();
    for node in inventory {
        session.check(cancel)?;
        let directory = inside(&root, attr(node, "directory")?)?;
        ensure!(
            observed.insert(directory.clone()),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::MavenModuleInventoryChanged,
                ""
            )
        );
        let module = names
            .get(&directory)
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::MavenModuleInventoryChanged,
                "",
            ))?;
        let physical = relative(&root, &directory)?;
        let model = children(node, "effective-model")
            .next()
            .and_then(|n| n.text())
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::MavenEffectiveModelMissing,
                "",
            ))?;
        let parsed = parse(model)?;
        let packaging = children(parsed.root_element(), "packaging")
            .next()
            .and_then(|n| n.text())
            .unwrap_or("jar");
        let source_version = match node.attribute("release") {
            Some("1.8") => "8",
            Some(version @ ("8" | "17" | "25")) => version,
            // Aggregators have no source roots and need no compiler version.
            _ if packaging == "pom" => "8",
            _ => bail!("explicit Java 8, 17 or 25 effective compiler version required: {module}"),
        };
        for item in children(node, "model-input") {
            let p = resolve(Path::new(attr(item, "path")?))?;
            let expected = attr(item, "sha256")?;
            ensure!(
                p.is_file() && hash_file(&p)? == expected,
                codeana_model::DomainError::new(
                    codeana_model::ErrorCode::MavenModelChanged,
                    format!("{}", p.display())
                )
            );
            if p.starts_with(&root) {
                control.insert(relative(&root, &p)?, expected.into());
            } else {
                external.insert(p.to_string_lossy().into_owned(), expected.into());
            }
        }
        let mut source_roots = Vec::new();
        let mut resource_roots = Vec::new();
        let mut outputs = Vec::new();
        for (tag, scope, generated, resource) in [
            ("main-root", "MAIN", false, false),
            ("test-root", "TEST", false, false),
            ("main-resource", "MAIN", false, true),
            ("test-resource", "TEST", false, true),
            ("generated-main-root", "MAIN", true, false),
            ("generated-test-root", "TEST", true, false),
        ] {
            if !(scopes.iter().any(|s| s == scope) || scope == "MAIN" && tests && !resource) {
                continue;
            }
            for item in children(node, tag) {
                let path = inside(
                    &root,
                    item.text().context(codeana_model::DomainError::new(
                        codeana_model::ErrorCode::MavenRootPath,
                        "",
                    ))?,
                )?;
                if generated && !path.exists() {
                    continue;
                }
                let mut record = InputRoot {
                    path: relative_root(&directory, &path),
                    scope: scope.into(),
                    generated: false,
                    generated_from: BTreeMap::new(),
                };
                if generated {
                    let mut proof = BTreeMap::new();
                    for entry in walkdir::WalkDir::new(&directory)
                        .into_iter()
                        .filter_entry(|e| e.file_name() != "target")
                    {
                        let entry = entry?;
                        if entry.file_type().is_file()
                            && entry.path().extension().is_some_and(|e| e == "java")
                        {
                            proof.insert(relative(&root, entry.path())?, hash_file(entry.path())?);
                        }
                    }
                    let pom = relative(&root, &directory.join("pom.xml"))?;
                    if let Some(value) = control.get(&pom) {
                        proof.insert(pom, value.clone());
                    }
                    record.generated = true;
                    record.generated_from = proof;
                }
                let dest = if resource {
                    &mut resource_roots
                } else {
                    &mut source_roots
                };
                if !dest.contains(&record) {
                    dest.push(record);
                }
            }
        }
        for item in children(node, "output-root") {
            outputs.push(relative_root(
                &directory,
                &inside(
                    &root,
                    item.text().context(codeana_model::DomainError::new(
                        codeana_model::ErrorCode::MavenOutputRoot,
                        "",
                    ))?,
                )?,
            ));
        }
        let mut dependencies = BTreeMap::new();
        let mut classpath = BTreeMap::new();
        let mut classpath_status = BTreeMap::new();
        let mut order = BTreeMap::new();
        for (scope, tag) in [("MAIN", "main-dependencies"), ("TEST", "test-dependencies")] {
            if !(scopes.iter().any(|s| s == scope) || scope == "MAIN" && tests) {
                continue;
            }
            let before = failures.len();
            let mut deps = Vec::new();
            let mut cp = Vec::new();
            let mut sequence = Vec::new();
            if let Some(section) = children(node, tag).next() {
                for item in section.children().filter(|n| n.is_element()) {
                    match item.tag_name().name() {
                        "reactor" => {
                            let path = inside(&root, attr(item, "directory")?)?;
                            let target = names
                                .get(&path)
                                .context(codeana_model::DomainError::new(
                                    codeana_model::ErrorCode::MavenReactorModule,
                                    "",
                                ))?
                                .clone();
                            if !deps.contains(&target) {
                                deps.push(target.clone());
                            }
                            sequence.push(DependencyInput::Reactor {
                                module: target,
                                coordinate: attr(item, "coordinate")?.into(),
                                classifier: attr(item, "classifier")?.into(),
                                extension: attr(item, "extension")?.into(),
                            });
                        }
                        "missing" => {
                            ensure!(
                                node.attribute("resolved") == Some("true")
                                    && !options.source_only
                                    && (scope == "MAIN" || selected.contains(&directory)),
                                "MAVEN_UNEXPECTED_DEPENDENCY_FAILURE"
                            );
                            let pom = inside(&root, attr(node, "pom")?)?;
                            ensure!(
                                pom.parent() == Some(directory.as_path()),
                                "MAVEN_FAILURE_POM"
                            );
                            let reason = attr(item, "reason")?;
                            ensure!(
                                matches!(reason, "collection_failed" | "artifact_missing"),
                                "MAVEN_FAILURE_REASON"
                            );
                            failures.push(super::DependencyFailure {
                                module: module.clone(),
                                scope: scope.to_owned(),
                                pom: relative(&root, &pom)?,
                                coordinate: attr(item, "coordinate")?.into(),
                                reason: reason.into(),
                                round: classpath_rounds,
                            });
                        }
                        "external" => {
                            session.check(cancel)?;
                            let path = resolve(Path::new(attr(item, "path")?))?;
                            ensure!(
                                path.is_file(),
                                codeana_model::DomainError::new(
                                    codeana_model::ErrorCode::MavenArtifactMissing,
                                    format!("{}", path.display())
                                )
                            );
                            let digest = if let Some(digest) = artifact_hashes.get(&path) {
                                digest.clone()
                            } else {
                                let digest = hash_file(&path)?;
                                artifact_hashes.insert(path.clone(), digest.clone());
                                digest
                            };
                            cp.push(Artifact {
                                path: path.to_string_lossy().into_owned(),
                                sha256: digest,
                                coordinate: attr(item, "coordinate")?.into(),
                                classifier: attr(item, "classifier")?.into(),
                                extension: attr(item, "extension")?.into(),
                            });
                            sequence.push(DependencyInput::Classpath {
                                index: cp.len() - 1,
                            });
                        }
                        _ => bail!(codeana_model::DomainError::new(
                            codeana_model::ErrorCode::MavenDependencyKind,
                            ""
                        )),
                    }
                }
            }
            if selected.contains(&directory)
                || scope == "MAIN" && node.attribute("resolved") == Some("true")
            {
                let status = if options.source_only {
                    ClasspathStatus::SourceOnlyRequested
                } else if failures.len() == before {
                    ClasspathStatus::Resolved
                } else if cp.is_empty() {
                    ClasspathStatus::Unavailable
                } else {
                    ClasspathStatus::Partial
                };
                classpath_status.insert(scope.to_owned(), status);
            }
            dependencies.insert(scope.into(), deps);
            classpath.insert(scope.into(), cp);
            order.insert(scope.into(), sequence);
        }
        let model_hash = hash(model.as_bytes());
        model_hashes.push((physical.clone(), model_hash.clone()));
        active.push((
            physical.clone(),
            children(node, "active-profile")
                .map(|n| n.text().unwrap_or(""))
                .collect::<Vec<_>>(),
        ));
        records.push(InputModule {
            id: module.clone(),
            physical_id: physical.clone(),
            root: physical,
            coordinate: attr(node, "coordinate")?.into(),
            source_version: source_version.into(),
            packaging: packaging.into(),
            selected: selected.contains(&directory),
            resolved_classpath: node.attribute("resolved") == Some("true"),
            source_roots,
            resource_roots,
            output_roots: outputs,
            dependencies,
            classpath_status,
            classpath,
            dependency_order: order,
            effective_model_sha256: model_hash,
        });
    }
    for (name, digest) in &control {
        session.check(cancel)?;
        ensure!(
            hash_file(&root.join(name))? == *digest,
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::MavenControlChanged,
                name.to_string()
            )
        );
    }
    for (name, digest) in &external {
        session.check(cancel)?;
        ensure!(
            hash_file(Path::new(name))? == *digest,
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::MavenExternalControlChanged,
                name.to_string()
            )
        );
    }
    for (path, digest) in &artifact_hashes {
        session.check(cancel)?;
        ensure!(
            hash_file(path)? == *digest,
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::MavenArtifactChanged,
                format!("{}", path.display())
            )
        );
    }
    failures.sort_by(|a, b| {
        (&a.module, &a.scope, &a.coordinate, &a.reason).cmp(&(
            &b.module,
            &b.scope,
            &b.coordinate,
            &b.reason,
        ))
    });
    let mut result = JavaInputs {
        schema_version: 5,
        controls: control,
        external_controls: external,
        effective_model_sha256: hash(serde_json::to_vec(&model_hashes)?),
        active_profiles_sha256: hash(serde_json::to_vec(&active)?),
        selected_profiles: profiles,
        scopes,
        resolved_classpath: !options.source_only && failures.is_empty(),
        dependency_mode: if options.source_only {
            DependencyMode::SourceOnlyRequested
        } else if !failures.is_empty() && !artifact_hashes.is_empty() {
            DependencyMode::Partial
        } else if !failures.is_empty() {
            DependencyMode::SourceOnlyFallback
        } else {
            DependencyMode::Resolved
        },
        dependency_failures: failures,
        receipt: Some(ExportReceipt {
            nonce,
            metadata_sha256: metadata_hash,
            inputs_sha256: inputs_hash,
            extension_sha256: hash_file(&extension)?,
            maven_processes: 1,
            prerequisite_classpath_rounds: classpath_rounds,
            dependency_failure_sha256: None,
        }),
        modules: records,
    };
    result.seal_classpaths();
    Ok((result, tmp))
}
