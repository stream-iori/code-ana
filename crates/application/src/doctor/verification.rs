//! Compare a pinned publication with live inputs. No preparation or publication.
use crate::ports::repositories::QueryRepository;
use anyhow::{Context, Result};
use codeana_config::{CaptureOptions, CapturePurpose, InputCaptureReader};
use codeana_model::{
    Evidence, InputWitness, Manifest, Output, Record, ResourceBudget, TaskInput, TaskResult,
    safe_path,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Checks {
    total: usize,
    changed: BTreeSet<String>,
    gaps: BTreeSet<String>,
}
impl Checks {
    fn check(&mut self, path: &str, result: Result<bool>) {
        self.total += 1;
        match result {
            Ok(false) => (),
            Ok(true) => {
                self.changed.insert(path.into());
            }
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                self.changed.insert(path.into());
            }
            Err(_) => {
                self.gaps.insert(path.into());
            }
        }
    }
    fn state(&self) -> &'static str {
        if !self.changed.is_empty() {
            "stale"
        } else if !self.gaps.is_empty() {
            "unverified"
        } else {
            "verified"
        }
    }
    fn summary(&self) -> Value {
        let paths = |items: &BTreeSet<String>| json!({"count":items.len(),"paths":items.iter().take(20).collect::<Vec<_>>(),"truncated":items.len()>20});
        json!({"state":self.state(),"total":self.total,"changed":paths(&self.changed),"unverified":paths(&self.gaps)})
    }
}

type Membership<'a> = (&'a str, &'a str, &'a str, &'a str, bool);
fn membership(manifest: &Manifest) -> BTreeMap<&str, BTreeSet<Membership<'_>>> {
    let mut paths = BTreeMap::new();
    for f in &manifest.files {
        paths
            .entry(f.path.as_str())
            .or_insert_with(BTreeSet::new)
            .insert((
                f.world.as_str(),
                f.module.as_str(),
                f.scope.as_str(),
                f.language.as_str(),
                f.auxiliary,
            ));
    }
    paths
}
fn control(scope: &str) -> bool {
    matches!(scope, "CONTROL" | "DEPENDENCY" | "PREPARATION")
}

fn verify(
    workers: &crate::worker_service::WorkerService,
    repo: &dyn QueryRepository,
    req: &TaskInput,
    cancel: &CancellationToken,
    deadline: Instant,
    revision: &mut String,
) -> Result<Value> {
    let root = Path::new(&req.project);
    let (project, checkout) = repo
        .known_project_path(&req.project)?
        .context("unregistered_project")?;
    let budget = ResourceBudget::new(codeana_config::query_limits(root, repo.home())?);
    let lease = repo.pin_query_revision(&project, &checkout, "", &budget)?;
    *revision = lease.revision().id.clone();
    let manifest = lease.revision().manifest.clone();
    let proof = req
        .command
        .verify_inventory
        .then(|| repo.verification_source(revision));
    drop(lease);
    let stop = crate::inputs::cancellation(cancel, deadline);
    let mut reader = InputCaptureReader::new(
        root,
        Arc::new(tempfile::tempdir()?),
        Instant::now(),
        deadline.saturating_duration_since(Instant::now()),
        Some(budget.clone()),
        Some(stop.clone()),
    )?;
    let mut inventory = Checks::default();
    let mut content = Checks::default();
    let mut hashes = BTreeMap::new();
    for file in &manifest.files {
        anyhow::ensure!(safe_path(&file.path), "invalid_manifest_path");
        if let Some(previous) = hashes.insert(file.path.as_str(), file.hash.as_str()) {
            anyhow::ensure!(previous == file.hash, "inconsistent_manifest");
        }
    }
    if req.command.verify_content {
        for (path, hash) in &hashes {
            if stop() {
                content.gaps.insert("interrupted".into());
                break;
            }
            content.check(
                path,
                reader
                    .digest(&root.join(path), usize::MAX)
                    .map(|v| v != *hash),
            );
        }
    }
    if let Some(proof) = proof {
        match proof {
            Err(_) => {
                inventory.gaps.insert("publication_proof".into());
            }
            Ok(proof) => {
                let sources = manifest
                    .files
                    .iter()
                    .filter(|f| !control(&f.scope))
                    .map(|f| &f.path)
                    .collect::<BTreeSet<_>>();
                for witness in &proof.inputs {
                    if stop() {
                        inventory.gaps.insert("interrupted".into());
                        break;
                    }
                    let path = match witness {
                        InputWitness::File { path, .. } if sources.contains(path) => continue,
                        InputWitness::File { path, .. }
                        | InputWitness::Directory { path, .. }
                        | InputWitness::Entry { path, .. }
                        | InputWitness::PythonInventory { path, .. }
                        | InputWitness::Link { path, .. } => path,
                    };
                    inventory.check(
                        if path.is_empty() { "." } else { path },
                        codeana_config::check_witness(root, &mut reader, witness, &stop),
                    );
                }
                let options = CaptureOptions {
                    purpose: CapturePurpose::Index,
                    overrides: req.overrides.clone(),
                    deadline_seconds: req.deadline_seconds,
                };
                match codeana_config::capture_controlled(
                    root,
                    &options,
                    Some(&budget),
                    stop.clone(),
                ) {
                    Ok(current) => {
                        if proof.inventory_digest.is_none() {
                            inventory.gaps.insert("environment_proof".into());
                        } else {
                            inventory.check(
                                "environment",
                                Ok(
                                    proof.inventory_digest != current.index_source.inventory_digest
                                        || proof.capture_policy
                                            != current.index_source.capture_policy,
                                ),
                            );
                        }
                        for (id, view) in &current.unit_views {
                            if view.backend != codeana_model::AnalysisBackend::Java {
                                continue;
                            }
                            if let Some(expected) = proof.java_toolchains.get(id) {
                                let digest = current
                                    .unit_capture(id)
                                    .and_then(|unit| workers.java_toolchain(&unit.effective))
                                    .map(|toolchain| toolchain.sha256 != *expected);
                                inventory.check(&format!("java_toolchain/{id}"), digest);
                            } else {
                                inventory.gaps.insert(format!("java_toolchain/{id}"));
                            }
                        }
                        let old = membership(&manifest);
                        let new = membership(&current.manifest);
                        for path in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
                            inventory.check(path, Ok(old.get(path) != new.get(path)));
                        }
                        for file in &current.manifest.files {
                            if control(&file.scope) {
                                inventory.check(
                                    &file.path,
                                    Ok(hashes.get(file.path.as_str()).copied()
                                        != Some(file.hash.as_str())),
                                );
                            }
                        }
                    }
                    Err(_) => {
                        inventory.gaps.insert("capture".into());
                    }
                }
            }
        }
    }
    if reader.seal().is_err() || stop() {
        for item in [&mut inventory, &mut content] {
            item.gaps.insert("snapshot".into());
        }
    }
    let mut report = json!({});
    let mut state = "verified";
    for (enabled, name, check) in [
        (req.command.verify_inventory, "inventory", inventory),
        (req.command.verify_content, "content", content),
    ] {
        if enabled {
            if check.state() == "stale" || state == "verified" {
                state = check.state();
            }
            report[name] = check.summary();
        }
    }
    report["state"] = json!(state);
    Ok(report)
}

pub(crate) fn run(
    workers: &crate::worker_service::WorkerService,
    repo: &dyn QueryRepository,
    req: &TaskInput,
    cancel: &CancellationToken,
    deadline: Instant,
) -> Result<TaskResult> {
    let mut revision = String::new();
    let mut report = verify(workers, repo, req, cancel, deadline, &mut revision).unwrap_or_else(
        |_| json!({"state":"unverified","reason":"publication_or_inputs_unavailable"}),
    );
    report["revision"] = json!(revision);
    let mut evidence = Evidence::complete();
    if report["state"] == "unverified"
        || ["inventory", "content"]
            .iter()
            .any(|key| report[key]["unverified"]["count"].as_u64().unwrap_or(0) > 0)
    {
        evidence.semantic = false;
        evidence.reasons.push("verification_incomplete".into());
    }
    Ok(TaskResult::success(Output {
        revision,
        records: vec![Record::display(&json!({"verification":report}))?],
        evidence,
        ..Default::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::Checks;
    use std::io::{Error, ErrorKind};

    #[test]
    fn changed_paths_and_unreadable_inputs_are_counted_independently() {
        let mut checks = Checks::default();
        checks.check(
            "private",
            Err(Error::from(ErrorKind::PermissionDenied).into()),
        );
        assert_eq!(checks.state(), "unverified");
        checks.check("removed", Err(Error::from(ErrorKind::NotFound).into()));
        for i in (0..22).rev() {
            checks.check(&format!("pkg/{i:02}"), Ok(true));
        }
        let summary = checks.summary();
        assert_eq!(summary["state"], "stale");
        assert_eq!(summary["changed"]["count"], 23);
        assert_eq!(summary["changed"]["truncated"], true);
        assert_eq!(summary["changed"]["paths"].as_array().unwrap().len(), 20);
        assert_eq!(summary["changed"]["paths"][0], "pkg/00");
        assert_eq!(summary["unverified"]["count"], 1);
        assert_eq!(summary["unverified"]["paths"][0], "private");
        assert_eq!(summary["unverified"]["truncated"], false);
    }
}
