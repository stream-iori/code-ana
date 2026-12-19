//! Go selects files only during explicit preparation. Recheck the inventory on capture.
use super::{
    CaptureManifest, InputReader, Module, PreparationRequired, ProjectConfig, ResolvedContext,
    inputs, register_captured, relative, selection,
};
use anyhow::{Context, Result, ensure};
use codeana_model::go::Inputs;
use codeana_model::{SourceUnit, safe_path};
use std::collections::BTreeSet;
use std::path::Path;

pub(crate) fn discover(
    root: &Path,
    c: &mut ProjectConfig,
    required: bool,
    reader: &dyn InputReader,
) -> Result<Option<Inputs>> {
    let Some(lang) = c
        .languages
        .go
        .as_ref()
        .filter(|l| required && l.enabled == Some(true))
    else {
        return Ok(None);
    };
    let path = lang
        .discovery
        .inputs_manifest
        .as_deref()
        .context(PreparationRequired::new("GO_INPUTS_REQUIRED"))?;
    ensure!(safe_path(path), "GO_INPUT_PATH");
    let inputs: Inputs = serde_json::from_slice(&reader.preparation(root, path, 32 << 20)?)?;
    ensure!(
        inputs.valid_selection() && relative(&inputs.root),
        "GO_INPUT_SCHEMA"
    );
    let mut modules = c.modules.iter().filter(|m| m.language == "go");
    if let Some(m) = modules.next() {
        ensure!(
            m.id == inputs.module && m.root == inputs.root && modules.next().is_none(),
            "GO_MODULE_MISMATCH"
        );
    } else {
        c.modules.push(Module {
            id: inputs.module.clone(),
            language: "go".into(),
            root: inputs.root.clone(),
            manifest: Some("go.mod".into()),
            ..Default::default()
        });
    }
    Ok(Some(inputs))
}

pub(super) fn capture(
    root: &Path,
    context: &ResolvedContext,
    manifest: &mut CaptureManifest,
    reader: &std::cell::RefCell<crate::capture::CaptureReader>,
) -> Result<()> {
    let Some(inputs) = context.go_inputs() else {
        return Ok(());
    };
    let config = &context.config;
    let module = config
        .modules
        .iter()
        .find(|m| m.language == "go" && m.id == inputs.module)
        .context("GO_MODULE")?;
    let directory = inputs::checked_path(root, &inputs.root)?;
    let directory = directory.canonicalize()?;
    ensure!(directory.starts_with(root), "GO_INPUT_ROOT");
    ensure!(
        !directory.join("vendor/modules.txt").try_exists()?,
        PreparationRequired::new("GO_VENDOR_UNSUPPORTED")
    );
    let path = config
        .languages
        .go
        .as_ref()
        .unwrap()
        .discovery
        .inputs_manifest
        .as_ref()
        .unwrap();
    let raw = Path::new(path).with_file_name("raw.json");
    for file in [Path::new(path), raw.as_path()] {
        let name = file.to_str().context("GO_INPUT_PATH")?;
        let identity = reader
            .borrow_mut()
            .file_identity(&inputs::checked_path(root, name)?, 32 << 20)?;
        if file == raw {
            ensure!(identity.0 == inputs.graph_hash, "GO_GRAPH_DIGEST");
        }
        register_captured(
            manifest,
            name.into(),
            identity,
            ("".into(), "PREPARATION".into(), "".into(), "".into()),
        )?;
    }
    let mut found = BTreeSet::new();
    let mut scan = config.scan.clone();
    if scan.scopes.is_empty() {
        scan.scopes.push("MAIN".into());
    }
    let project_scan = selection::Selection::new(&scan)?;
    let module_scan = selection::Selection::new(&module.scan)?;
    crate::capture::walk_captured(
        reader,
        &directory,
        &|name| {
            name.starts_with('.') || name.starts_with('_') || matches!(name, "testdata" | "vendor")
        },
        &mut |entry, kind| {
            let name = entry
                .file_name()
                .and_then(|v| v.to_str())
                .context("GO_PATH_UTF8")?;
            let control = matches!(name, "go.mod" | "go.sum" | "go.work" | "go.work.sum");
            if !control && !name.ends_with(".go") {
                return Ok(());
            }
            ensure!(kind == "file", "GO_SOURCE_SYMLINK");
            let relative = entry
                .strip_prefix(root)?
                .to_str()
                .context("GO_PATH_UTF8")?
                .to_owned();
            let identity = reader.borrow_mut().file_identity(entry, 8 << 20)?;
            ensure!(
                inputs.inventory.get(&relative) == Some(&identity.0),
                PreparationRequired::at("GO_INPUTS_STALE", entry)
            );
            found.insert(relative.clone());
            if control {
                register_captured(
                    manifest,
                    relative,
                    identity,
                    ("".into(), "CONTROL".into(), "".into(), "".into()),
                )?;
            } else if let Some(world) = inputs.selected.get(&relative) {
                let scope = if name.ends_with("_test.go") {
                    "TEST"
                } else {
                    "MAIN"
                };
                let auxiliary = !project_scan.matches(&relative, scope)
                    || !module_scan.matches(&relative, scope);
                manifest.register_role(
                    SourceUnit {
                        path: relative,
                        hash: identity.0,
                        size: identity.1 as u64,
                        module: inputs.module.clone(),
                        world: world.clone(),
                        scope: scope.into(),
                        language: "go".into(),
                        auxiliary,
                    },
                    auxiliary,
                )?;
            }
            Ok(())
        },
    )?;
    ensure!(
        found.len() == inputs.inventory.len() && inputs.selected.keys().all(|s| found.contains(s)),
        PreparationRequired::new("GO_INPUTS_STALE")
    );
    Ok(())
}
