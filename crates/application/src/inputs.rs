//! Explicit CLI-side input preparation. The daemon never invokes these tools.
mod automatic;
mod generation;
use generation::generate;
mod typescript;
use crate::input_process::run;
use anyhow::{Context, Result, ensure};
pub(super) use automatic::{cancellation, capture_static, preparation_error};
use codeana_config::{
    Module, ProjectConfig,
    inputs::{
        InputArtifact, InputCatalog, InputEntry, InputMode, PreparedUnit, PrivateInputs,
        checked_path, load, merge_prepared_modules, read_catalog, resolve_prepared_unit,
        resolve_task_configuration, unit_config_text,
    },
};
use codeana_model::{hash, hash_file, python, rust};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};

#[derive(serde::Serialize)]
pub struct PreparationSummary {
    pub status: String,
    pub manifest: String,
    pub units: Vec<PreparedUnit>,
    pub report: String,
}
struct ArtifactPaths<'a> {
    directory: &'a Path,
    prefix: &'a Path,
}

impl ArtifactPaths<'_> {
    fn artifact(&self, path: &Path) -> Result<InputArtifact> {
        Ok(InputArtifact {
            path: self
                .prefix
                .join(path.strip_prefix(self.directory)?)
                .to_str()
                .context("INPUT_PATH_UTF8")?
                .into(),
            sha256: hash_file(path)?,
            bytes: path.metadata()?.len(),
        })
    }
}
fn write_json(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    ensure!(bytes.len() <= 32 << 20, "INPUT_ARTIFACT_BUDGET");
    let mut file = File::create(path)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    Ok(())
}
fn script(language: &str) -> Result<PathBuf> {
    let executable = std::env::current_exe()?;
    let installed = executable
        .parent()
        .context("INPUT_EXECUTABLE_DIRECTORY")?
        .join(format!("codeana-export-{language}-inputs"));
    if installed.is_file() {
        return Ok(installed);
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../scripts/export-{language}-inputs.py"));
    ensure!(source.is_file(), "INPUT_PROVIDER_MISSING: {language}");
    Ok(source)
}
fn child_config(config: &ProjectConfig, language: &str, root: &str) -> ProjectConfig {
    let mut child = config.clone();
    child.inputs = None;
    if language != "java" {
        child.languages.java = None;
    }
    if language != "go" {
        child.languages.go = None;
    }
    if language != "rust" {
        child.languages.rust = None;
    }
    if language != "python" {
        child.languages.python = None;
    }
    if !typescript::is_script(language) {
        child.languages.javascript = None;
        child.languages.typescript = None;
    }
    child.modules.retain(|m| {
        (m.language == language
            || (typescript::is_script(language) && typescript::is_script(&m.language)))
            && (root == "." || m.root == root || m.root.starts_with(&format!("{root}/")))
    });
    child
}
fn module_id(entry: &InputEntry, root: &str, config: &ProjectConfig) -> String {
    config
        .modules
        .iter()
        .find(|m| {
            (m.language == entry.language
                || (typescript::is_script(&entry.language) && typescript::is_script(&m.language)))
                && m.root == root
        })
        .map(|m| m.id.clone())
        .unwrap_or_else(|| {
            if root == entry.root {
                entry.id.clone()
            } else {
                format!("{}-{}", entry.id, &hash(root)[..16])
            }
        })
}

pub fn prepare(project: &Path, cancel: &AtomicBool) -> Result<PreparationSummary> {
    let project = project.canonicalize()?;
    let config_path = checked_path(&project, ".code-ana/config.toml")?;
    let before = hash_file(&config_path)?;
    let config = load(&project)?;
    let preparation = config.inputs.as_ref().unwrap();
    let state = project.join(".code-ana/inputs");
    ensure!(!state.is_symlink(), "INPUT_STATE_SYMLINK");
    fs::create_dir_all(&state)?;
    let lock_path = state.join("prepare.lock");
    ensure!(!lock_path.is_symlink(), "INPUT_LOCK_SYMLINK");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)?;
    ensure!(lock.try_lock().is_ok(), "INPUT_PREPARATION_BUSY");
    let generation = state.join(codeana_model::new_id("generation"));
    fs::create_dir(&generation)?;
    let mut catalog = InputCatalog {
        schema_version: 3,
        config_sha256: before,
        units: vec![],
    };
    let result = (|| -> Result<()> {
        let paths = ArtifactPaths {
            directory: &project,
            prefix: Path::new(""),
        };
        generate(
            &project,
            &config,
            &generation,
            &paths,
            None,
            &mut catalog,
            cancel,
        )?;
        let temporary = generation.join("catalog.json");
        write_json(&temporary, &catalog)?;
        let output = project.join(&preparation.manifest);
        let parent = output.parent().context("INPUT_MANIFEST_PARENT")?;
        ensure!(
            parent.canonicalize()?.starts_with(&project) && !output.is_symlink(),
            "INPUT_MANIFEST_PATH"
        );
        fs::rename(temporary, &output)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    let summary = PreparationSummary {
        status: if result.is_err() {
            "failed"
        } else if catalog
            .units
            .iter()
            .any(|u| u.mode != InputMode::Semantic || u.reason.is_some())
        {
            "partial"
        } else {
            "prepared"
        }
        .into(),
        manifest: preparation.manifest.clone(),
        units: catalog.units,
        report: generation
            .join("report.json")
            .strip_prefix(&project)?
            .to_str()
            .context("INPUT_PATH_UTF8")?
            .into(),
    };
    #[derive(serde::Serialize)]
    struct PreparationReport<'a> {
        schema_version: u32,
        status: &'a str,
        manifest: &'a str,
        units_total: usize,
        units_omitted: usize,
        units: Vec<crate::reports::UnitReport>,
        error: Option<String>,
    }
    write_json(
        &generation.join("report.json"),
        &PreparationReport {
            schema_version: 2,
            status: &summary.status,
            manifest: &summary.manifest,
            units_total: summary.units.len(),
            units_omitted: summary.units.len().saturating_sub(20),
            units: summary
                .units
                .iter()
                .take(20)
                .map(|u| crate::reports::UnitReport {
                    id: u.id.clone(),
                    backend: u.backend,
                    source_languages: u.source_languages.clone(),
                    entries: u.entries.clone(),
                    mode: u.mode,
                    reason_code: u.reason.clone(),
                    log: u.log.clone(),
                })
                .collect(),
            error: result
                .as_ref()
                .err()
                .map(|e| crate::input_process::failure_details(&format!("{e:#}"))),
        },
    )?;
    result.with_context(|| {
        format!(
            "preparation report: {}",
            generation.join("report.json").display()
        )
    })?;
    Ok(summary)
}
fn toml_text(config: &ProjectConfig) -> Result<String> {
    // Keep TOML serialization with configuration ownership.
    codeana_config::inputs::config_text(config)
}

#[cfg(test)]
mod script_tests {
    use super::*;
    fn config() -> ProjectConfig {
        serde_json::from_value(serde_json::json!({
            "schema_version":1,"kind":"project","languages":{"java":{"enabled":true},"javascript":{"enabled":true},"typescript":{"enabled":true}},
            "inputs":{"entries":[{"id":"ts","language":"typescript","root":".","manifest":"tsconfig.json"},{"id":"js","language":"javascript","root":".","manifest":"tsconfig.json"}]},
            "modules":[{"id":"app","language":"typescript","root":"."}]
        })).unwrap()
    }
    #[test]
    fn script_tags_group_one_context_and_legacy_children_drop_other_backends() {
        let config = config();
        let entry = &config.inputs.as_ref().unwrap().entries[0];
        assert_eq!(typescript::members(entry, &config).unwrap(), ["js", "ts"]);
        let child = child_config(&config, "java", ".");
        assert!(child.languages.javascript.is_none() && child.languages.typescript.is_none());
        let child = child_config(&config, "javascript", ".");
        assert!(
            child.languages.java.is_none()
                && child.languages.javascript.is_some()
                && child.languages.typescript.is_some()
        );
        assert_eq!(child.modules.len(), 1);
    }
    #[test]
    fn script_module_order_does_not_split_compiler_context() {
        let mut config = config();
        let mut other = config.modules[0].clone();
        other.id = "other".into();
        other.language = "javascript".into();
        config.modules.push(other);
        for _ in 0..2 {
            let entry = &config.inputs.as_ref().unwrap().entries[0];
            assert_eq!(typescript::members(entry, &config).unwrap(), ["js", "ts"]);
            config.modules.reverse();
        }
    }
    #[test]
    fn identical_config_paths_with_conflicting_module_owners_are_not_analyzed_twice() {
        let mut config = config();
        config.modules.clear();
        let entry = &config.inputs.as_ref().unwrap().entries[0];
        assert!(typescript::members(entry, &config).is_err());
    }
}
