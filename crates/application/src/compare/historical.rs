//! Historical verification owns a private source snapshot and a bounded row stream.
use super::*;
use binding::{Basis, Check, Range, Target};
use codeana_contracts::graph::{Row, Table, cell};
use codeana_graph_io::{archive, stream::GraphStream};
use codeana_model::compare::{Anchor, BindingKind};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct EvidenceRequest<'a> {
    pub home: &'a Path,
    pub workers: &'a WorkerService,
    pub kind: BindingKind,
    pub cancel: &'a CancellationToken,
    pub deadline: Instant,
}

impl EvidenceRequest<'_> {
    pub async fn verify(&self, repo: &Repo, sha: &str, anchor: &Anchor) -> Check {
        match self.run(repo, sha, anchor).await {
            Ok(evidence) => evidence,
            Err(error) => {
                let code = codeana_contracts::diagnostics::error_code(&error);
                let reason = if code == "FAILED" {
                    error
                        .chain()
                        .filter_map(|item| {
                            let text = item.to_string();
                            let label = text.split([' ', ':']).next()?;
                            (!label.is_empty()
                                && label.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'))
                            .then(|| label.to_ascii_lowercase())
                        })
                        .next()
                        .unwrap_or_else(|| "historical_analysis_unavailable".into())
                } else {
                    code.to_ascii_lowercase()
                };
                Check::missing(reason, Some(anchor))
            }
        }
    }

    async fn run(&self, repo: &Repo, sha: &str, anchor: &Anchor) -> Result<Check> {
        ensure!(!self.workers.is_mock(), "MOCK_COMPARISON_UNAVAILABLE");
        let scratch = Arc::new(
            tempfile::Builder::new()
                .prefix("compare-verify-")
                .tempdir_in(self.home)?,
        );
        let root = scratch.path().join("tree");
        let repo = repo.clone();
        let sha = sha.to_owned();
        let home = self.home.to_owned();
        let cancel = self.cancel.clone();
        let deadline = self.deadline;
        let capture = tokio::task::spawn_blocking(move || {
            let stop = crate::inputs::cancellation(&cancel, deadline);
            std::fs::create_dir(&root)?;
            repo.materialize(&sha, &root, &*stop)?;
            ensure!(
                root.join(".code-ana/config.toml").is_file(),
                "HISTORICAL_CONFIG_MISSING"
            );
            let request = Request {
                operation: Operation::Index,
                scope: "ALL".into(),
                deadline_seconds: deadline
                    .saturating_duration_since(Instant::now())
                    .as_secs()
                    .saturating_add(1),
                ..Default::default()
            };
            match codeana_config::capture_index(&root, &request, &home, None, stop) {
                Ok(capture) => Ok::<_, anyhow::Error>(capture),
                Err(error)
                    if error
                        .downcast_ref::<codeana_config::PreparationRequired>()
                        .is_some() =>
                {
                    crate::inputs::capture_static(&root, &home, &request, &cancel, deadline)?
                        .context("HISTORICAL_PREPARED_INPUTS_REQUIRED")
                }
                Err(error) => Err(crate::inputs::preparation_error(error)),
            }
        })
        .await??;
        let sources = capture
            .unit_views
            .values()
            .flat_map(|view| view.manifest.files.iter().map(|s| (&view.unit, s)))
            .filter(|(_, s)| {
                s.path == anchor.path
                    && !s.auxiliary
                    && !s.language.is_empty()
                    && (anchor.world.is_empty() || anchor.world == s.world)
                    && (anchor.module.is_empty() || anchor.module == s.module)
            })
            .collect::<Vec<_>>();
        let [(id, source)] = sources.as_slice() else {
            let reason = if sources.is_empty() {
                "historical_source_not_analyzable"
            } else {
                "ambiguous_world"
            };
            return Ok(Check::missing(reason, Some(anchor)));
        };
        let child = capture.unit_capture(id)?;
        let directory = scratch.path().join("unit");
        std::fs::create_dir(&directory)?;
        let workers = self.workers.isolated();
        let mut unit = crate::analysis_unit::RunningUnit::prepare(
            &workers,
            child,
            &directory,
            scratch.clone(),
            self.home,
        )
        .await?;
        unit.start(&workers, self.cancel, Some(self.deadline), &[], "")
            .await?;
        let result = self.analyze(&mut unit, scratch, anchor, source).await;
        let shutdown = unit.shutdown().await;
        let evidence = result?;
        shutdown?;
        Ok(evidence)
    }

    async fn analyze(
        &self,
        unit: &mut crate::analysis_unit::RunningUnit,
        scratch: Arc<tempfile::TempDir>,
        anchor: &Anchor,
        source: &SourceUnit,
    ) -> Result<Check> {
        crate::analysis_unit::validate_java_context(unit, false)?;
        let (worker, manifest) = unit.stream()?;
        let origin = worker.context.clone();
        let profile = digest(&(&origin.semantic_digest, manifest.id()));
        let mut archive_job = None;
        let from_worker = worker
            .analyze_into(manifest, &profile, "", None, true, self.cancel, |_| {
                let (sender, records) = GraphStream::channel();
                let scratch = scratch.clone();
                archive_job = Some(tokio::task::spawn_blocking(move || -> Result<_> {
                    let mut archive =
                        archive::Builder::new(Some(scratch.path()), 128 << 20, 500_000)?;
                    for row in records {
                        archive.push(&row?)?;
                    }
                    archive.seal()
                }));
                Ok(sender)
            })
            .await;
        let archive = match archive_job {
            Some(job) => Some(job.await?),
            None => None,
        };
        from_worker?;
        let archive = archive.context("RESULT_BEGIN_MISSING")??;
        unit.input.verify()?;
        let anchor = anchor.clone();
        let source = source.clone();
        let kind = self.kind;
        let cancel = self.cancel.clone();
        tokio::task::spawn_blocking(move || {
            scan_rows(&archive, &anchor, &source, kind, profile, &cancel)
        })
        .await?
    }
}

fn text(row: &Row, index: usize) -> Option<&str> {
    match row.cells.get(index)?.value.as_ref()? {
        cell::Value::Text(value) => Some(value),
        _ => None,
    }
}
fn integer(row: &Row, index: usize) -> Option<i64> {
    match row.cells.get(index)?.value.as_ref()? {
        cell::Value::Integer(value) => Some(*value),
        _ => None,
    }
}

fn range(row: &Row, start: usize) -> Option<Range> {
    let coordinate = |column| {
        u32::try_from(integer(row, column)?)
            .ok()
            .filter(|value| *value > 0)
    };
    Some((
        (coordinate(start)?, coordinate(start + 1)?),
        (coordinate(start + 2)?, coordinate(start + 3)?),
    ))
}

fn matches_scope(row: &Row, source: &SourceUnit, module: usize, scope: usize) -> bool {
    (row.world.is_empty() || row.world == source.world)
        && text(row, module).is_none_or(|m| m.is_empty() || m == source.module)
        && text(row, scope).is_none_or(|s| s.is_empty() || s == source.scope)
}

#[derive(Clone, Ord, PartialOrd, Eq, PartialEq)]
enum Candidate {
    Internal(String),
    External(Target),
    Unknown,
}

fn scan_rows(
    archive: &archive::GraphArchive,
    anchor: &Anchor,
    source: &SourceUnit,
    kind: BindingKind,
    profile: String,
    cancel: &CancellationToken,
) -> Result<Check> {
    let missing = |reason| Ok(Check::missing(reason, Some(anchor)));
    let mut sites = BTreeMap::<(Range, String, i64), BTreeSet<Candidate>>::new();
    for row in archive.records()? {
        ensure!(
            !cancel.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
        let row = row?;
        let table = Table::try_from(row.table)?;
        if table == Table::Coverage
            && matches_scope(&row, source, 1, 2)
            && (matches!(text(&row, 0), None | Some("" | "*"))
                || text(&row, 0) == Some(&anchor.path))
            && text(&row, 6) != Some("complete")
            && binding::binding_coverage(text(&row, 5).unwrap_or_default(), kind)
        {
            return missing("partial_coverage");
        }
        if table == Table::ProjectMeta
            && text(&row, 0) == Some("dependency_mode")
            && text(&row, 1) == Some("source_only_fallback")
        {
            return missing("classpath_unavailable");
        }
        let (path_col, coordinate, ordinal, module, scope) = match table {
            Table::Edge
                if match kind {
                    BindingKind::Call => text(&row, 6) == Some("CALLS"),
                    BindingKind::Reference => text(&row, 6)
                        .is_some_and(|r| binding::is_reference(&r.to_ascii_lowercase())),
                } =>
            {
                (16, 18, 22, 26, 27)
            }
            Table::UnresolvedCall if kind == BindingKind::Call => (1, 2, 6, 13, 14),
            _ => continue,
        };
        if text(&row, path_col) != Some(&anchor.path) || !matches_scope(&row, source, module, scope)
        {
            continue;
        }
        let Some(range) =
            range(&row, coordinate).filter(|range| binding::contains(*range, anchor.position()))
        else {
            continue;
        };
        let target = if table != Table::Edge || text(&row, 12) != Some("EXTRACTED") {
            Candidate::Unknown
        } else if integer(&row, 15) == Some(1) {
            let metadata: Option<serde_json::Value> =
                text(&row, 25).and_then(|v| serde_json::from_str(v).ok());
            let evidence: Option<ExternalTargetEvidence> = metadata.and_then(|v| {
                serde_json::from_value(v.get("external_target_evidence")?.clone()).ok()
            });
            text(&row, 2)
                .and_then(|name| {
                    Target::from_parts(
                        format!("external:{name}"),
                        evidence.as_ref().map(|e| &e.target_origin),
                    )
                })
                .map_or(Candidate::Unknown, Candidate::External)
        } else {
            text(&row, 31)
                .or_else(|| text(&row, 1))
                .map_or(Candidate::Unknown, |target| {
                    Candidate::Internal(target.to_owned())
                })
        };
        sites
            .entry((
                range,
                text(&row, 0).unwrap_or_default().to_owned(),
                integer(&row, ordinal).unwrap_or(0),
            ))
            .or_default()
            .insert(target);
        if sites.len() > 32 {
            return missing("occurrence_limit");
        }
    }
    let candidates = sites
        .into_iter()
        .map(|((range, owner, _), targets)| (range, (owner, targets)))
        .collect::<Vec<_>>();
    let (owner, targets) = match binding::select(anchor, &candidates) {
        Ok(occurrence) => occurrence,
        Err(reason) => return missing(reason),
    };
    let (Some(candidate), 1) = (targets.first(), targets.len()) else {
        return missing("ambiguous_binding");
    };
    if candidate == &Candidate::Unknown {
        return missing("binding_not_exact");
    }
    // Resolve the producer's exact reference against this delivery. Java can
    // deliver a compiler symbol key before assigning the storage-qualified ID.
    let mut owner_confirmed = false;
    let mut target_ids = BTreeSet::new();
    for row in archive.records()? {
        ensure!(
            !cancel.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
        let row = row?;
        if row.table != Table::Node as i32 {
            continue;
        }
        if matches_scope(&row, source, 19, 20)
            && text(&row, 12) == Some(&source.path)
            && (text(&row, 0) == Some(owner) || text(&row, 1) == Some(owner))
        {
            owner_confirmed = true;
        }
        if let Candidate::Internal(target) = candidate
            && let Some(id) = text(&row, 0)
            && (id == target
                || source.language == "java"
                    && text(&row, 3) == Some("java")
                    && text(&row, 1) == Some(target))
        {
            target_ids.insert(id.to_owned());
        }
    }
    if !owner_confirmed {
        return missing("source_identity_unverified");
    }
    let target = match (candidate, target_ids.len()) {
        (Candidate::Internal(_), 1) => Target {
            id: target_ids.pop_first().unwrap(),
            artifact: None,
        },
        (Candidate::External(target), _) => target.clone(),
        _ => return missing("target_identity_unverified"),
    };
    Ok(Check::verified(
        anchor,
        Basis {
            source: "historical_worker",
            profile,
            world: source.world.clone(),
            module: source.module.clone(),
            revision: None,
        },
        target,
    ))
}
