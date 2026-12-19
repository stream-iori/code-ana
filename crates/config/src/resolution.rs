//! Strict parsing, defaults and validation of project/user configuration.
use super::discovery::{discover_java, discover_rust, resolve_modules};
use super::execution::validate_query_resources;
use super::{
    CaptureOptions, CapturePurpose, Effective, IndexResources, InputReader, LiveInputs,
    ProjectConfig, ResolvedContext, UnitInput, UserConfig, bounded_read, glob, go_inputs, hash,
    input_reader, inputs, parse_project, python_inputs, rust_inputs, semantic, typescript_inputs,
};
use anyhow::{Context, Result, ensure};
use codeana_model::{AnalysisBackend, DomainError, ErrorCode, digest};
use std::collections::BTreeMap;
use std::path::Path;

pub fn load_user(home: &Path) -> Result<UserConfig> {
    let path = home.join("config.toml");
    let mut u = if path.exists() {
        let u: UserConfig =
            toml::from_str(std::str::from_utf8(&bounded_read(&path, 1024 * 1024)?)?)?;
        ensure!(
            u.schema_version == 1 && u.kind == "user",
            codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidUserConfig, "")
        );
        u
    } else {
        UserConfig {
            schema_version: 1,
            kind: "user".into(),
            ..Default::default()
        }
    };
    validate_query_resources(&u.resources.query)?;
    ensure!(
        (1..=2).contains(u.limits.max_parallel_units.get_or_insert(1)),
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::InvalidWorkerLimit,
            "max_parallel_units must be 1 or 2"
        )
    );
    ensure!(
        (1..=256).contains(u.limits.max_worker_processes.get_or_insert(16)),
        DomainError::new(
            ErrorCode::InvalidWorkerLimit,
            "max_worker_processes must be 1..256"
        )
    );
    ensure!(
        u.limits.max_task_rss_bytes != Some(0),
        DomainError::new(
            ErrorCode::InvalidWorkerLimit,
            "max_task_rss_bytes must be positive or omitted"
        )
    );
    let workers = u.limits.max_workers.get_or_insert(1);
    ensure!(
        (1..=8).contains(workers),
        codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidWorkerLimit, "")
    );
    ensure!(
        (1..=8).contains(u.limits.max_query_tasks.get_or_insert(2)),
        codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidQueryLimit, "")
    );
    let mut refresh_paths = std::collections::BTreeSet::new();
    for entry in &u.daemon.index_refresh {
        let path = Path::new(&entry.project);
        ensure!(
            path.is_absolute()
                && entry.interval_seconds > 0
                && std::time::Instant::now()
                    .checked_add(std::time::Duration::from_secs(entry.interval_seconds))
                    .is_some()
                && refresh_paths.insert(path.canonicalize().unwrap_or_else(|_| path.to_owned())),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::InvalidUserConfig,
                "index_refresh requires a unique absolute project path and a positive interval"
            )
        );
    }
    for t in u.toolchains.values() {
        ensure!(
            Path::new(&t.home).is_absolute(),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::ToolchainHomeMustBeAbsolute,
                ""
            )
        );
    }
    Ok(u)
}
pub fn resolve(root: &Path, request: &CaptureOptions) -> Result<Effective> {
    resolve_for(root, request, true)
}
pub fn resolve_files(root: &Path, request: &CaptureOptions) -> Result<Effective> {
    resolve_for(root, request, false)
}
fn resolve_for(
    root: &Path,
    request: &CaptureOptions,
    language_required: bool,
) -> Result<Effective> {
    resolve_using(root, request, language_required, &LiveInputs)
}
pub(crate) fn resolve_using(
    root: &Path,
    request: &CaptureOptions,
    language_required: bool,
    reader: &dyn InputReader,
) -> Result<Effective> {
    let path = root.join(".code-ana/config.toml");
    ensure!(
        path.canonicalize()?.starts_with(root),
        codeana_model::DomainError::new(codeana_model::ErrorCode::ConfigPathEscape, "")
    );
    let config_bytes = reader
        .read(&path, 1024 * 1024)
        .context("PROJECT_CONFIG_REQUIRED: .code-ana/config.toml")?;
    let text = std::str::from_utf8(&config_bytes).context(codeana_model::DomainError::new(
        codeana_model::ErrorCode::InvalidProjectConfigEncoding,
        "",
    ))?;
    resolve_text_using(root, request, language_required, text, true, reader)
}

#[cfg(test)]
pub(crate) fn resolve_text(
    root: &Path,
    request: &CaptureOptions,
    language_required: bool,
    text: &str,
    catalog: bool,
) -> Result<Effective> {
    resolve_text_using(root, request, language_required, text, catalog, &LiveInputs)
}
pub(crate) fn resolve_text_using(
    root: &Path,
    request: &CaptureOptions,
    language_required: bool,
    text: &str,
    catalog: bool,
    reader: &dyn InputReader,
) -> Result<Effective> {
    let c: ProjectConfig = parse_project(text).context(codeana_model::DomainError::new(
        codeana_model::ErrorCode::InvalidProjectConfig,
        "",
    ))?;
    if catalog && c.inputs.is_some() {
        return inputs::resolve_using(root, request, language_required, c, text, reader);
    }
    resolve_config_using(root, request, language_required, c, text, None, reader)
}

pub(crate) fn resolve_config(
    root: &Path,
    request: &CaptureOptions,
    language_required: bool,
    c: ProjectConfig,
    text: &str,
    task_origins: Option<&BTreeMap<String, String>>,
) -> Result<Effective> {
    resolve_config_using(
        root,
        request,
        language_required,
        c,
        text,
        task_origins,
        &LiveInputs,
    )
}
pub(crate) fn resolve_config_using(
    root: &Path,
    request: &CaptureOptions,
    language_required: bool,
    mut c: ProjectConfig,
    text: &str,
    task_origins: Option<&BTreeMap<String, String>>,
    reader: &dyn InputReader,
) -> Result<Effective> {
    let rust_policy = c
        .languages
        .rust
        .as_ref()
        .filter(|l| l.enabled == Some(true))
        .map(|_| rust_inputs::policy(&c))
        .transpose()?;
    ensure!(
        c.schema_version == 1 && c.kind == "project",
        codeana_model::DomainError::new(codeana_model::ErrorCode::UnsupportedConfigSchema, "")
    );
    if c.languages.rust.is_some() {
        rust_inputs::InputFilter::new(&c)?;
    }
    let mut origins = task_origins.cloned().unwrap_or_default();
    let value: toml::Value = toml::from_str(text)?;
    origins_walk(&value, String::new(), &mut origins);
    resolve_discovery(&mut c, &mut origins)?;
    if task_origins.is_none() {
        resolve_common(&mut c)?;
        validate_index_resources(&c.resources.index)?;
        glob(&c.scan.include)?;
        glob(&c.scan.exclude)?;
        glob(&c.scan.text_only)?;
        glob(&c.search.text.include)?;
        if let Some(v) = request.overrides.suggestions {
            c.build.suggestions = Some(v);
            origins.insert("build.suggestions".into(), "CLI".into());
        }
        c.build.suggestions.get_or_insert(true);
        if c.index.mode.is_empty() {
            c.index.mode = "auto".into();
        }
        if c.observability.mode.is_empty() {
            c.observability.mode = "basic".into();
        }
        if c.query.scopes.is_empty() {
            c.query.scopes.push("ALL".into());
        }
        validate_query_resources(&c.resources.query)?;
    }
    resolve_languages(&mut c, request, &mut origins, language_required)?;
    let java_inputs = input_reader::in_backend(reader, AnalysisBackend::Java, || {
        discover_java(root, &mut c, language_required, reader)
    })?;
    let go_inputs = input_reader::in_backend(reader, AnalysisBackend::Go, || {
        go_inputs::discover(root, &mut c, language_required, reader)
    })?;
    let rust_inputs = input_reader::in_backend(reader, AnalysisBackend::Rust, || {
        discover_rust(
            root,
            &mut c,
            language_required,
            rust_policy.as_ref(),
            reader,
        )
    })?;
    let python_inputs = input_reader::in_backend(reader, AnalysisBackend::Python, || {
        python_inputs::discover_using(root, &c, language_required, reader)
    })?;
    let typescript_inputs = input_reader::in_backend(reader, AnalysisBackend::TypeScript, || {
        typescript_inputs::discover_using(root, &c, language_required, reader)
    })?;
    resolve_modules(&mut c, request, java_inputs.is_some())?;
    // Sources for defaulted scalar fields are materialized for doctor.

    default_origins(&serde_json::to_value(&c)?, String::new(), &mut origins);
    let capture_digest = digest(&(&c.scan, &c.versions.capture));
    let config_digest = digest(&c);
    let mut inputs = Vec::new();
    if c.languages
        .java
        .as_ref()
        .is_some_and(|l| l.enabled == Some(true))
    {
        let (metadata, manifest_sha256) = java_inputs.unzip();
        inputs.push(UnitInput::Java {
            metadata: metadata.map(std::sync::Arc::new),
            manifest_sha256,
        });
    }
    if let Some(metadata) = go_inputs {
        inputs.push(UnitInput::Go {
            metadata: std::sync::Arc::new(metadata),
        });
    }
    if let Some(metadata) = rust_inputs {
        inputs.push(UnitInput::Rust {
            metadata: std::sync::Arc::new(metadata),
        });
    }
    if let Some(metadata) = python_inputs {
        inputs.push(UnitInput::Python {
            metadata: std::sync::Arc::new(metadata),
        });
    }
    if let Some(metadata) = typescript_inputs {
        inputs.push(UnitInput::TypeScript {
            metadata: std::sync::Arc::new(metadata),
        });
    }
    let semantic_digest = semantic::context(root, &c, &inputs);
    Ok(Effective::from_context(ResolvedContext {
        config: c,
        origins,
        config_digest,
        input_hash: hash(text.as_bytes()),
        semantic_digest,
        capture_digest,
        inputs,
    }))
}
fn resolve_discovery(c: &mut ProjectConfig, origins: &mut BTreeMap<String, String>) -> Result<()> {
    if c.discovery.mode.is_empty() {
        c.discovery.mode = "explicit".into();
        origins.insert("discovery.mode".into(), "builtin".into());
    }
    ensure!(
        matches!(c.discovery.mode.as_str(), "explicit" | "auto"),
        codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidDiscoveryMode, "")
    );
    Ok(())
}
pub(super) fn resolve_common(c: &mut ProjectConfig) -> Result<()> {
    if c.scan.scopes.is_empty() {
        c.scan.scopes = vec!["MAIN".into()];
    }
    for s in &c.scan.scopes {
        ensure!(
            matches!(s.as_str(), "MAIN" | "TEST" | "GENERATED"),
            codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidScope, s.to_string())
        );
    }
    if c.scan.include.is_empty() {
        c.scan.include.push("**".into());
    }
    ensure!(
        c.index.mode.is_empty() || matches!(c.index.mode.as_str(), "auto" | "full"),
        codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidIndexMode, "")
    );
    ensure!(
        c.observability.mode.is_empty()
            || matches!(
                c.observability.mode.as_str(),
                "off" | "basic" | "full" | "detailed"
            ),
        codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidObservabilityMode, "")
    );
    Ok(())
}

pub(super) fn validate_index_resources(limits: &IndexResources) -> Result<()> {
    if let Some(heap) = limits.java_compiler_heap_bytes {
        ensure!(
            (8 * 1024 * 1024..=512 * 1024 * 1024).contains(&heap) && heap % (1024 * 1024) == 0,
            codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidJavaCompilerHeap, "")
        );
    }
    if let Some(parallelism) = limits.java_parallelism {
        ensure!(
            (1..=8).contains(&parallelism),
            codeana_model::DomainError::new(codeana_model::ErrorCode::JavaParallelismRange, "")
        );
    }
    if let Some(heap) = limits.java_native_heap_bytes {
        ensure!(
            (8 * 1024 * 1024..=2 * 1024 * 1024 * 1024).contains(&heap) && heap % (1024 * 1024) == 0,
            codeana_model::DomainError::new(codeana_model::ErrorCode::JavaNativeHeapRange, "")
        );
    }
    if let Some(seconds) = limits.java_compiler_timeout_seconds {
        ensure!(
            (1..=3600).contains(&seconds),
            codeana_model::DomainError::new(codeana_model::ErrorCode::CompilerTimeoutBudget, "")
        );
    }
    Ok(())
}

fn resolve_languages(
    c: &mut ProjectConfig,
    request: &CaptureOptions,
    origins: &mut BTreeMap<String, String>,
    language_required: bool,
) -> Result<()> {
    ensure!(
        !language_required
            // The host may need to remove previously published units after all
            // languages are disabled. It must verify a baseline before executing.
            || request.purpose == CapturePurpose::Index
            || c.languages
                .java
                .as_ref()
                .is_some_and(|l| l.enabled == Some(true))
            || c.languages
                .go
                .as_ref()
                .is_some_and(|l| l.enabled == Some(true))
            || c.languages
                .rust
                .as_ref()
                .is_some_and(|l| l.enabled == Some(true))
            || c.languages
                .python
                .as_ref()
                .is_some_and(|l| l.enabled == Some(true))
            || [&c.languages.javascript, &c.languages.typescript].into_iter().flatten().any(|language| language.enabled == Some(true)),
        codeana_model::DomainError::new(codeana_model::ErrorCode::NoEnabledLanguage, "")
    );
    if let Some(l) = &mut c.languages.java {
        ensure!(
            l.enabled.is_some(),
            DomainError::new(ErrorCode::LanguageEnabledRequired, "java")
        );

        ensure!(
            l.mode.is_empty() || l.mode == "semantic",
            codeana_model::DomainError::new(codeana_model::ErrorCode::JavaRequiresSemantic, "")
        );
        if l.mode.is_empty() {
            l.mode = "semantic".into();
        }
        l.analysis.source_version.get_or_insert("auto".into());
        l.analysis.toolchain.get_or_insert("auto".into());
        l.analysis.classpath.get_or_insert("existing".into());
        l.analysis.vm_classpath.get_or_insert(true);
        l.lombok.mode.get_or_insert("off".into());
        l.lombok.strict.get_or_insert(false);
        l.extensions.spring.enabled.get_or_insert(true);
        l.extensions.spring.xml.get_or_insert(false);
        l.extensions.sofa.enabled.get_or_insert(true);
        ensure!(
            l.analysis.edition.is_none(),
            codeana_model::DomainError::new(codeana_model::ErrorCode::JavaEditionInvalid, "")
        );
        ensure!(
            l.analysis.vm_classpath != Some(false),
            codeana_model::DomainError::new(codeana_model::ErrorCode::VmClasspathRequired, "")
        );
        ensure!(
            l.lombok
                .mode
                .as_deref()
                .is_none_or(|v| matches!(v, "off" | "model")),
            codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidLombokMode, "")
        );
        if let Some(v) = &request.overrides.source_version {
            l.analysis.source_version = Some(v.clone());
            origins.insert(
                "languages.java.analysis.source_version".into(),
                "CLI".into(),
            );
        }
        if let Some(v) = &request.overrides.toolchain {
            l.analysis.toolchain = Some(v.clone());
            origins.insert("languages.java.analysis.toolchain".into(), "CLI".into());
        }
    }
    if let Some(l) = &c.languages.go {
        ensure!(
            l.enabled.is_some(),
            DomainError::new(ErrorCode::LanguageEnabledRequired, "go")
        );
    }
    if let Some(l) = &mut c.languages.rust {
        ensure!(
            l.enabled.is_some(),
            DomainError::new(ErrorCode::LanguageEnabledRequired, "rust")
        );

        if l.mode.is_empty() {
            l.mode = "semantic".into();
        }
        ensure!(
            matches!(l.mode.as_str(), "syntax" | "semantic"),
            "RUST_ANALYSIS_MODE"
        );
    }
    for (name, script) in [
        ("javascript", &c.languages.javascript),
        ("typescript", &c.languages.typescript),
    ] {
        if let Some(script) = script {
            ensure!(
                script.enabled.is_some(),
                DomainError::new(ErrorCode::LanguageEnabledRequired, name)
            );
        }
    }
    typescript_inputs::configuration(c)?;
    if let Some(python) = &c.languages.python {
        ensure!(
            python.enabled.is_some(),
            "LANGUAGE_ENABLED_REQUIRED: python"
        );
    }
    Ok(())
}

fn origins_walk(v: &toml::Value, p: String, m: &mut BTreeMap<String, String>) {
    if let Some(t) = v.as_table() {
        for (k, v) in t {
            origins_walk(
                v,
                if p.is_empty() {
                    k.clone()
                } else {
                    format!("{p}.{k}")
                },
                m,
            )
        }
    } else {
        m.insert(p, ".code-ana/config.toml".into());
    }
}

fn default_origins(
    value: &serde_json::Value,
    path: String,
    origins: &mut BTreeMap<String, String>,
) {
    if let Some(object) = value.as_object() {
        for (k, v) in object {
            default_origins(
                v,
                if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                },
                origins,
            );
        }
    } else if !value.is_null() {
        origins.entry(path).or_insert("builtin/inherited".into());
    }
}

#[cfg(test)]
mod storage_tests {
    use super::*;
    use crate::BlobCompression;

    #[test]
    fn blob_compression_is_a_strict_user_setting() -> Result<()> {
        let home = tempfile::tempdir()?;
        let path = home.path().join("config.toml");
        let user = "schema_version=1\nkind='user'\n";
        assert_eq!(
            load_user(home.path())?.storage.blob_compression,
            BlobCompression::Auto
        );
        for (settings, expected) in [
            ("", BlobCompression::Auto),
            ("[storage]\n", BlobCompression::Auto),
            ("[storage]\nblob_compression='auto'", BlobCompression::Auto),
            ("[storage]\nblob_compression='off'", BlobCompression::Off),
        ] {
            std::fs::write(&path, format!("{user}{settings}"))?;
            assert_eq!(load_user(home.path())?.storage.blob_compression, expected);
        }
        for setting in [
            "blob_compression='on'",
            "blob_compression=false",
            "compression='off'",
        ] {
            std::fs::write(&path, format!("{user}[storage]\n{setting}"))?;
            assert!(load_user(home.path()).is_err(), "{setting}");
        }
        assert!(
            parse_project("schema_version=1\nkind='project'\n[storage]\nblob_compression='off'")
                .is_err()
        );
        Ok(())
    }
}

#[cfg(test)]
mod refresh_tests {
    use super::*;

    #[test]
    fn refresh_is_opt_in_with_unique_absolute_paths_and_nonzero_intervals() {
        let home = tempfile::tempdir().unwrap();
        assert!(
            load_user(home.path())
                .unwrap()
                .daemon
                .index_refresh
                .is_empty()
        );
        let path = home.path().join("config.toml");
        let config = "schema_version=1\nkind='user'\n[[daemon.index_refresh]]\n";
        std::fs::write(
            &path,
            format!("{config}project='/fixture/worktree'\ninterval_seconds=3\n"),
        )
        .unwrap();
        assert_eq!(
            load_user(home.path()).unwrap().daemon.index_refresh[0].interval_seconds,
            3
        );
        for invalid in [
            "project='relative'\ninterval_seconds=3",
            "project='/fixture'\ninterval_seconds=0",
            "project='/fixture'\ninterval_seconds=3\n[[daemon.index_refresh]]\nproject='/fixture'\ninterval_seconds=7",
        ] {
            std::fs::write(&path, format!("{config}{invalid}\n")).unwrap();
            assert!(load_user(home.path()).is_err());
        }
    }
}
