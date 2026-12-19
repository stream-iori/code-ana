//! Historical verification owns a private source snapshot and a bounded row stream.
use super::{Repo, WorkerService, binding};
use anyhow::{Context, Result, ensure};
use binding::{Basis, Check, Range, Target};
use codeana_contracts::graph::Table;
use codeana_contracts::graph_rows::{
    CoverageView, EdgeView, NodeView, ProjectMetaView, UnresolvedCallView,
};
use codeana_graph_io::{archive, stream::GraphStream};
use codeana_model::compare::{Anchor, BindingKind};
use codeana_model::{DomainError, ErrorCode, ExternalTargetEvidence, SourceUnit, digest};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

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
            let request = codeana_config::CaptureOptions {
                deadline_seconds: deadline
                    .saturating_duration_since(Instant::now())
                    .as_secs()
                    .saturating_add(1),
                purpose: codeana_config::CapturePurpose::Index,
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
        let workers = self.workers;
        workers
            .run_historical(self.cancel, self.deadline, async |session| {
                let mut unit = crate::analysis_unit::RunningUnit::prepare(
                    workers,
                    child,
                    &directory,
                    scratch.clone(),
                    self.home,
                    Default::default(),
                )
                .await?;
                unit.start(session, &[], "").await?;
                let cancel = session.token();
                let request = EvidenceRequest {
                    cancel: &cancel,
                    ..*self
                };
                let result = request.analyze(&mut unit, scratch, anchor, source).await;
                let shutdown = unit.shutdown().await;
                let evidence = result?;
                shutdown?;
                Ok(evidence)
            })
            .await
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
            .analyze_into(
                crate::worker::AnalysisRequest {
                    manifest,
                    profile: &profile,
                    baseline: "",
                    old: None,
                    full: true,
                    checkpoint_spool: None,
                },
                self.cancel,
                |_| {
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
                },
            )
            .await;
        let (_, archive) = crate::worker::complete_stream(from_worker, archive_job).await?;
        unit.input.verify().await?;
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

fn range(columns: [Option<i64>; 4]) -> Option<Range> {
    let coordinate = |column: Option<i64>| u32::try_from(column?).ok().filter(|n| *n > 0);
    let [line, column, end_line, end_column] = columns;
    Some((
        (coordinate(line)?, coordinate(column)?),
        (coordinate(end_line)?, coordinate(end_column)?),
    ))
}

fn matches_scope(
    world: &str,
    source: &SourceUnit,
    module: Option<&str>,
    scope: Option<&str>,
) -> bool {
    (world.is_empty() || world == source.world)
        && module.is_none_or(|m| m.is_empty() || m == source.module)
        && scope.is_none_or(|s| s.is_empty() || s == source.scope)
}

#[derive(Clone, Ord, PartialOrd, Eq, PartialEq)]
enum Candidate {
    Internal(String),
    External(Target),
    Unknown,
}

fn edge_target(edge: &EdgeView<'_>) -> Candidate {
    if edge.confidence != Some("EXTRACTED") {
        return Candidate::Unknown;
    }
    if edge.is_external == Some(1) {
        let metadata: Option<serde_json::Value> = edge
            .metadata
            .and_then(|value| serde_json::from_str(value).ok());
        let evidence: Option<ExternalTargetEvidence> = metadata.and_then(|value| {
            serde_json::from_value(value.get("external_target_evidence")?.clone()).ok()
        });
        edge.external_target_fqn
            .and_then(|name| {
                Target::from_parts(
                    format!("external:{name}"),
                    evidence.as_ref().map(|e| &e.target_origin),
                )
            })
            .map_or(Candidate::Unknown, Candidate::External)
    } else {
        edge.resolved_target
            .or(edge.target_ref)
            .map_or(Candidate::Unknown, |target| {
                Candidate::Internal(target.to_owned())
            })
    }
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
        let occurrence =
            |path, module, scope, coordinates, owner: Option<&str>, ordinal: Option<i64>| {
                if path != Some(anchor.path.as_str())
                    || !matches_scope(&row.world, source, module, scope)
                {
                    return None;
                }
                let range = range(coordinates)
                    .filter(|range| binding::contains(*range, anchor.position()))?;
                Some((
                    range,
                    owner.unwrap_or_default().to_owned(),
                    ordinal.unwrap_or(0),
                ))
            };
        let (site, target) = match table {
            Table::Coverage => {
                let coverage = CoverageView::read(&row).expect("coverage row");
                if matches_scope(&row.world, source, coverage.module, coverage.scope)
                    && (matches!(coverage.source_file, None | Some("" | "*"))
                        || coverage.source_file == Some(anchor.path.as_str()))
                    && coverage.status != Some("complete")
                    && binding::binding_coverage(coverage.capability.unwrap_or_default(), kind)
                {
                    return missing("partial_coverage");
                }
                continue;
            }
            Table::ProjectMeta => {
                let meta = ProjectMetaView::read(&row).expect("project metadata row");
                if meta.key == Some("dependency_mode") && meta.value == Some("source_only_fallback")
                {
                    return missing("classpath_unavailable");
                }
                continue;
            }
            Table::Edge => {
                let edge = EdgeView::read(&row).expect("edge row");
                let relevant = match kind {
                    BindingKind::Call => edge.relation == Some("CALLS"),
                    BindingKind::Reference => edge
                        .relation
                        .is_some_and(|r| binding::is_reference(&r.to_ascii_lowercase())),
                };
                if !relevant {
                    continue;
                }
                let Some(site) = occurrence(
                    edge.source_file,
                    edge.source_module,
                    edge.source_scope,
                    [
                        edge.begin_line,
                        edge.begin_column,
                        edge.end_line,
                        edge.end_column,
                    ],
                    edge.source_ref,
                    edge.source_ordinal,
                ) else {
                    continue;
                };
                (site, edge_target(&edge))
            }
            Table::UnresolvedCall if kind == BindingKind::Call => {
                let call = UnresolvedCallView::read(&row).expect("unresolved call row");
                let Some(site) = occurrence(
                    call.source_file,
                    call.source_module,
                    call.source_scope,
                    [
                        call.begin_line,
                        call.begin_column,
                        call.end_line,
                        call.end_column,
                    ],
                    call.source_ref,
                    call.source_ordinal,
                ) else {
                    continue;
                };
                (site, Candidate::Unknown)
            }
            _ => continue,
        };
        sites.entry(site).or_default().insert(target);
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
        let Some(node) = NodeView::read(&row) else {
            continue;
        };
        if matches_scope(&row.world, source, node.module, node.scope)
            && node.source_file == Some(source.path.as_str())
            && (node.id == Some(owner) || node.symbol_id == Some(owner))
        {
            owner_confirmed = true;
        }
        if let Candidate::Internal(target) = candidate
            && let Some(id) = node.id
            && (id == target
                || source.language == "java"
                    && node.language == Some("java")
                    && node.symbol_id == Some(target))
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
            source: "historical_worker".into(),
            profile,
            world: source.world.clone(),
            module: source.module.clone(),
            revision: None,
        },
        target,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_contracts::graph_rows::{EdgeRow, GraphRow};

    #[test]
    fn exact_external_target_requires_artifact_identity() {
        let digest = "a".repeat(64);
        let mut edge = EdgeRow {
            confidence: Some("EXTRACTED".into()),
            is_external: Some(1),
            external_target_fqn: Some("fixture.Library#call()".into()),
            ..Default::default()
        };
        let read = |edge: EdgeRow| edge_target(&EdgeView::read(&edge.into_row("main")).unwrap());
        assert!(matches!(read(edge.clone()), Candidate::Unknown));

        edge.metadata = Some(
            serde_json::json!({
                "external_target_evidence": {
                    "target_kind": "method",
                    "target_origin": {"kind": "jar", "sha256": digest}
                }
            })
            .to_string(),
        );
        let Candidate::External(target) = read(edge.clone()) else {
            panic!("exact external call must retain artifact identity");
        };
        assert_eq!(target.id, "external:fixture.Library#call()");
        assert_eq!(target.artifact, Some(digest));

        edge.confidence = Some("INFERRED".into());
        assert!(matches!(read(edge), Candidate::Unknown));
    }
}
