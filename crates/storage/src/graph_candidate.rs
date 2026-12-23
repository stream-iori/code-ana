//! Verify and resolve producer records in scratch space before touching the live graph.
use super::{CandidateDirectory, CandidatePin, ReadContext, StagedCandidate, StagedSummary, Store};
use anyhow::{Context, Result, ensure};
#[cfg(test)]
use codeana_model::SourceUnit;
use codeana_model::{
    AnalysisHeader, AnalysisMode, AnalysisUnitId, DomainError, ErrorCode, GraphStagingContext,
    Manifest, Owner, Revision, SourceContext, UNIT_OWNERSHIP_VERSION, UnitAvailability,
    UnitMergePlan, UnitOwnershipLedger, UnitUpdate, UnitUpdateKind, new_id, now,
};
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
#[path = "graph_candidate/derivation.rs"]
mod derivation;
#[path = "graph_candidate/promotion.rs"]
mod promotion;
#[path = "graph_candidate/verification.rs"]
mod verification;
use crate::{graph_calls, graph_store};
use codeana_contracts::graph::Row;
use codeana_graph_io::records::{Origin, Record as GraphRecord};
use derivation::{rebuild_dependencies, rebuild_wiring};
pub(super) use promotion::promote_staged;
use sha2::Digest;
use verification::validate_record;
pub(super) use verification::verify_candidate;

#[derive(Clone, Copy)]
enum GraphSeed<'a> {
    Analyze(&'a AnalysisHeader),
    Reused(&'a AnalysisHeader),
    Mixed(&'a AnalysisHeader, &'a UnitMergePlan),
}
impl<'a> GraphSeed<'a> {
    fn header(&self) -> &AnalysisHeader {
        match self {
            Self::Analyze(h) | Self::Reused(h) | Self::Mixed(h, _) => h,
        }
    }
    fn is_reused(self) -> bool {
        matches!(self, Self::Reused(_))
    }
    fn executes(self, unit: &AnalysisUnitId) -> bool {
        match self {
            Self::Mixed(..) => self
                .update(unit)
                .is_some_and(|u| matches!(u.kind, UnitUpdateKind::Full | UnitUpdateKind::Delta)),
            Self::Analyze(_) => true,
            Self::Reused(_) => false,
        }
    }
    fn update(self, unit: &AnalysisUnitId) -> Option<&'a UnitUpdate> {
        let Self::Mixed(_, plan) = self else {
            return None;
        };
        plan.updates()
            .binary_search_by(|u| u.unit.cmp(unit))
            .ok()
            .map(|i| &plan.updates()[i])
    }
}
fn validate_reused_baseline(before: &Revision, after: &Revision) -> Result<()> {
    let equal = match (&before.unit_ownership, &after.unit_ownership) {
        (Some(_), Some(_)) => {
            UnitMergePlan::all_reused(before, after)
                .map_err(|e| DomainError::new(ErrorCode::ResultIdentityMismatch, e))?;
            true
        }
        (None, None) => before.manifest.files == after.manifest.files,
        _ => false,
    };
    ensure!(
        equal && before.profile == after.profile && before.producer == after.producer,
        DomainError::new(
            ErrorCode::ResultIdentityMismatch,
            "reuse requires the same semantic inputs and ownership"
        )
    );
    Ok(())
}
impl Store {
    /// Merge independently verified unit deliveries into one private candidate.
    /// Worker receipts remain the caller's responsibility; this checks ownership
    /// and update ranges against the exact retained revision, including zero output.
    /// Host rows are a complete task observation snapshot, independent of unit reuse.
    #[allow(clippy::too_many_arguments)]
    pub fn stage_mixed_graph_records_with_context(
        &self,
        revision: Revision,
        updates: Vec<UnitUpdate>,
        records: impl Iterator<Item = Result<GraphRecord>>,
        expected: &str,
        cancellation: impl Fn() -> Result<()>,

        context: Option<&GraphStagingContext>,
    ) -> Result<StagedCandidate> {
        cancellation()?;
        let old = if expected.is_empty() {
            None
        } else {
            Some(self.read(expected)?)
        };
        let empty = Revision {
            id: String::new(),
            target: revision.target.clone(),
            project: revision.project.clone(),
            checkout: revision.checkout.clone(),
            manifest: Manifest::default(),
            profile: String::new(),
            producer: String::new(),
            created: 0,
            archive: Default::default(),
            unit_ownership: Some(UnitOwnershipLedger {
                version: UNIT_OWNERSHIP_VERSION,
                units: vec![],
            }),
        };
        let before = old.as_ref().map_or(&empty, SourceContext::revision);
        let plan = UnitMergePlan::new(before, &revision, updates)
            .map_err(|error| DomainError::new(ErrorCode::ResultIdentityMismatch, error))?;
        let header = AnalysisHeader {
            mode: if expected.is_empty() {
                AnalysisMode::Full
            } else {
                AnalysisMode::Delta
            },
            baseline: expected.into(),
            manifest: revision.manifest.id(),
            profile: revision.profile.clone(),
            producer: revision.producer.clone(),
            replacements: plan
                .updates()
                .iter()
                .flat_map(|u| &u.replacements)
                .cloned()
                .collect(),
        };
        self.stage_graph_records_inner(
            revision,
            GraphSeed::Mixed(&header, &plan),
            records,
            expected,
            cancellation,
            context,
            old,
        )
    }
    pub fn stage_graph_records(
        &self,
        revision: Revision,
        header: &AnalysisHeader,
        records: impl Iterator<Item = Result<Row>>,
        expected: &str,
        cancellation: impl Fn() -> Result<()>,
    ) -> Result<StagedCandidate> {
        self.stage_graph_records_with_context(
            revision,
            header,
            records,
            expected,
            cancellation,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stage_graph_records_with_context(
        &self,
        revision: Revision,
        header: &AnalysisHeader,
        records: impl Iterator<Item = Result<Row>>,
        expected: &str,
        cancellation: impl Fn() -> Result<()>,

        context: Option<&GraphStagingContext>,
    ) -> Result<StagedCandidate> {
        self.stage_owned_graph_records_with_context(
            revision,
            header,
            records.map(|r| r.map(|row| Origin::Fixture.record(row))),
            expected,
            cancellation,
            context,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub fn stage_owned_graph_records_with_context(
        &self,
        revision: Revision,
        header: &AnalysisHeader,
        records: impl Iterator<Item = Result<GraphRecord>>,
        expected: &str,
        cancellation: impl Fn() -> Result<()>,

        context: Option<&GraphStagingContext>,
    ) -> Result<StagedCandidate> {
        self.stage_graph_records_inner(
            revision,
            GraphSeed::Analyze(header),
            records,
            expected,
            cancellation,
            context,
            None,
        )
    }
    pub fn stage_reused_graph_with_context(
        &self,
        revision: Revision,
        expected: &str,
        cancellation: impl Fn() -> Result<()>,

        context: Option<&GraphStagingContext>,
    ) -> Result<StagedCandidate> {
        let header = AnalysisHeader {
            mode: AnalysisMode::Delta,
            baseline: expected.into(),
            manifest: revision.manifest.id(),
            profile: revision.profile.clone(),
            producer: revision.producer.clone(),
            replacements: vec![],
        };
        self.stage_graph_records_inner(
            revision,
            GraphSeed::Reused(&header),
            std::iter::empty(),
            expected,
            cancellation,
            context,
            None,
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn stage_graph_records_inner(
        &self,
        mut revision: Revision,
        seed: GraphSeed<'_>,
        records: impl Iterator<Item = Result<GraphRecord>>,
        expected: &str,
        cancellation: impl Fn() -> Result<()>,

        context: Option<&GraphStagingContext>,
        pinned_baseline: Option<ReadContext>,
    ) -> Result<StagedCandidate> {
        let header = seed.header();
        if let Some(ledger) = &revision.unit_ownership {
            ledger
                .validate(&revision.manifest)
                .map_err(anyhow::Error::msg)?;
        }
        header
            .validate(&revision.manifest)
            .map_err(anyhow::Error::msg)?;
        ensure!(
            header.profile == revision.profile && header.producer == revision.producer,
            codeana_model::DomainError::new(codeana_model::ErrorCode::ResultIdentityMismatch, "")
        );
        ensure!(
            self.head(&revision.target)? == expected,
            codeana_model::DomainError::new(codeana_model::ErrorCode::HeadConflict, "")
        );
        let baseline = if header.mode == "delta" {
            ensure!(
                header.baseline == expected,
                codeana_model::DomainError::new(codeana_model::ErrorCode::BaselineMismatch, "")
            );
            let r = match pinned_baseline {
                Some(r) => r,
                None => self.read(expected)?,
            };
            ensure!(
                r.revision.id == expected,
                DomainError::new(ErrorCode::BaselineMismatch, "")
            );
            ensure!(
                matches!(seed, GraphSeed::Mixed(..)) || r.revision.profile == revision.profile,
                codeana_model::DomainError::new(codeana_model::ErrorCode::ProfileMismatch, "")
            );
            if seed.is_reused() {
                validate_reused_baseline(&r.revision, &revision)?;
            }
            Some(r)
        } else {
            None
        };
        revision.id = new_id("rev");
        revision.created = now();
        let directory = {
            let mut lock = self.candidates.lock().unwrap();
            let directory = tempfile::Builder::new()
                .prefix(&format!("{}-", revision.id))
                .tempdir_in(self.home.join("candidates"))?;
            let id = directory
                .path()
                .file_name()
                .context(codeana_model::DomainError::new(
                    codeana_model::ErrorCode::CandidateName,
                    "",
                ))?
                .to_string_lossy()
                .into_owned();
            lock.insert(id.clone());
            CandidateDirectory {
                directory,
                _pin: CandidatePin {
                    id,
                    candidates: self.candidates.clone(),
                },
            }
        };
        let scope = crate::index_db::Scope::new(&cancellation);
        let result = (|| {
            let check = || scope.check();
            check()?;
            let mut phase_ms = BTreeMap::new();
            let mut started = std::time::Instant::now();
            let stage_path = directory.path().join("stage.db");
            let stage = scope.open(&stage_path)?;
            graph_store::initialize_stage(&stage)?;
            let unit_pks = graph_store::unit_metadata::setup(
                baseline.as_ref().map(|reader| &*reader.connection),
                &stage,
                &revision,
                !seed.is_reused(),
            )?;
            if let GraphSeed::Mixed(_, plan) = seed {
                stage.execute("DELETE FROM stage_active_units", [])?;
                for update in plan
                    .updates()
                    .iter()
                    .filter(|u| u.kind != UnitUpdateKind::Reuse)
                {
                    stage.execute("INSERT INTO stage_active_units SELECT unit_pk FROM unit_catalog WHERE unit_id=?", [update.unit.as_str()])?;
                }
                stage.execute("INSERT INTO stage_active_units VALUES(0)", [])?;
            }
            stage.execute(
                "INSERT INTO stage_unit_modes SELECT unit_pk,? FROM stage_active_units",
                [header.mode.as_str()],
            )?;
            if let GraphSeed::Mixed(_, plan) = seed {
                for update in plan.updates() {
                    let mode = match update.kind {
                        UnitUpdateKind::Full => "full",
                        UnitUpdateKind::Delta => "delta",
                        UnitUpdateKind::Reuse => "reuse",
                        UnitUpdateKind::Removed => "removed",
                        UnitUpdateKind::FilesOnly => "files_only",
                    };
                    stage.execute("INSERT OR REPLACE INTO stage_unit_modes SELECT unit_pk,? FROM unit_catalog WHERE unit_id=?", params![mode,update.unit.as_str()])?;
                }
                stage.execute(
                    "UPDATE stage_unit_modes SET mode='full' WHERE unit_pk=0",
                    [],
                )?;
            }
            graph_store::unit_aux::setup(&stage, &revision)?;
            graph_store::unit_nodes::setup(&stage, &revision, &unit_pks)?;
            if let Some(reader) = &baseline {
                crate::graph_comments::validate_baseline(&reader.connection)?;
                seed_baseline(&stage, &reader.connection, seed, &check)?;
            }
            phase_ms.insert("stage_setup".into(), started.elapsed().as_millis() as u64);
            started = std::time::Instant::now();
            stage.execute_batch("BEGIN")?;
            let sources: BTreeMap<_, _> = revision
                .manifest
                .files
                .iter()
                .map(|s| ((s.path.as_str(), s.world.as_str()), s))
                .collect();
            let replaced: BTreeSet<_> = header
                .replacements
                .iter()
                .filter(|o| o.kind == "source")
                .map(|o| (o.id.as_str(), o.world.as_str()))
                .collect();
            let unit_ranges: BTreeSet<_> = if let GraphSeed::Mixed(_, plan) = seed {
                plan.updates()
                    .iter()
                    .flat_map(|u| {
                        u.replacements
                            .iter()
                            .map(|o| (&u.unit, o.id.as_str(), o.world.as_str()))
                    })
                    .collect()
            } else {
                BTreeSet::new()
            };
            let unit_scopes = revision
                .unit_ownership
                .as_ref()
                .map(|ledger| {
                    ledger
                        .units
                        .iter()
                        .filter(|u| {
                            u.availability == UnitAvailability::Ready && seed.executes(&u.unit)
                        })
                        .map(|unit| {
                            let scope = codeana_graph_io::scope::Scope::from_sources(
                                &unit.unit,
                                &unit.inputs,
                                &[],
                                &unit.modules,
                                &unit.source_languages,
                                codeana_graph_io::scope::Mode::Compiler,
                                None,
                            )?;
                            Ok((&unit.unit, scope))
                        })
                        .collect::<Result<BTreeMap<_, _>>>()
                })
                .transpose()?
                .unwrap_or_default();
            let mut positions = 0;
            let mut comment_source = crate::graph_comments::SourceCache::default();
            for row in records {
                if positions % 256 == 0 {
                    check()?;
                }
                let GraphRecord { origin, row } = row?;
                let mut row_delta = header.mode == AnalysisMode::Delta;
                let mut auxiliary_observation = None;
                let unit_pk = match &origin {
                    Origin::Unit(unit) => {
                        let scope = unit_scopes.get(unit.as_ref()).context(DomainError::new(
                            ErrorCode::AnalysisUnitScope,
                            "unknown or unavailable delivery unit",
                        ))?;
                        let world = scope.source_world(&row)?;
                        if let Some(update) = seed.update(unit) {
                            row_delta = update.kind == UnitUpdateKind::Delta;
                        }
                        if let Some(world) = world {
                            let table = codeana_contracts::graph::Table::try_from(row.table)?;
                            let column = codeana_graph_io::scope::source_columns(table)
                                .context("unit source column missing")?
                                .source;
                            let path = row
                                .cells
                                .get(column)
                                .and_then(|cell| match cell.value.as_ref() {
                                    Some(codeana_contracts::graph::cell::Value::Text(path)) => {
                                        Some(path.as_str())
                                    }
                                    _ => None,
                                })
                                .context(DomainError::new(
                                    ErrorCode::GraphColumnType,
                                    "unit source text missing",
                                ))?;
                            if graph_store::unit_aux::is_observation(table)
                                && scope.is_auxiliary(path, world)
                            {
                                auxiliary_observation = Some((path, world, table));
                                row_delta = false;
                            }
                            if row_delta && seed.update(unit).is_some() {
                                ensure!(
                                    unit_ranges.contains(&(unit.as_ref(), path, world)),
                                    DomainError::new(
                                        ErrorCode::GraphSourceNotReplaced,
                                        "unit cannot borrow a peer replacement range"
                                    )
                                );
                            }
                        }
                        *unit_pks.get(unit.as_ref()).context(DomainError::new(
                            ErrorCode::AnalysisUnitScope,
                            "unit catalog entry missing",
                        ))?
                    }
                    Origin::Host => {
                        codeana_graph_io::records::validate_host_row(&row)?;
                        0
                    }
                    Origin::Fixture => {
                        ensure!(
                            !matches!(seed, GraphSeed::Mixed(..)),
                            DomainError::new(
                                ErrorCode::AnalysisUnitScope,
                                "mixed deliveries require a host-assigned unit"
                            )
                        );
                        0
                    }
                };
                let owner = validate_record(&row, &sources, &replaced, row_delta)?;
                if let Some((path, world, table)) = auxiliary_observation {
                    graph_store::unit_aux::fresh_input(&stage, unit_pk, path, world, table)?;
                }
                if matches!(
                    codeana_contracts::graph::Table::try_from(row.table),
                    Ok(codeana_contracts::graph::Table::Comment
                        | codeana_contracts::graph::Table::CommentLink)
                ) {
                    crate::graph_comments::stage(
                        &stage,
                        &row,
                        &revision.manifest,
                        context,
                        &mut comment_source,
                        &check,
                    )?;
                } else {
                    graph_store::insert_owned_with_world(
                        &stage,
                        &row,
                        owner.map(|s| s.world.as_str()).unwrap_or(&row.world),
                        unit_pk,
                    )?;
                }
                positions += 1;
                if positions % 10000 == 0 {
                    stage.execute_batch("COMMIT;BEGIN")?;
                }
            }
            stage.execute_batch("COMMIT")?;
            phase_ms.insert(
                "record_validate_ingest".into(),
                started.elapsed().as_millis() as u64,
            );
            started = std::time::Instant::now();
            check()?;
            stage.execute_batch("BEGIN")?;
            let dropped = graph_store::resolve(&stage)?;
            if let Some(reader) = &baseline {
                attach_baseline(&stage, &reader.connection)?;
                graph_store::unit_nodes::validate_retained_references(&stage)?;
                stage.execute_batch("COMMIT;DETACH DATABASE baseline;BEGIN;")?;
            }
            graph_store::normalize_external_evidence(&stage, context, &check)?;
            graph_store::prepare_identities(&stage, &check)?;
            stage.execute_batch("COMMIT")?;
            phase_ms.insert(
                "stage_resolve_identities".into(),
                started.elapsed().as_millis() as u64,
            );
            started = std::time::Instant::now();
            preserve_staged_sources(&stage, baseline.as_ref(), &mut revision.archive, &check)?;
            crate::source_positions::stage(
                &stage,
                &revision.manifest,
                &revision.archive,
                baseline.as_ref(),
                context,
                &check,
            )?;
            phase_ms.insert(
                "source_positions".into(),
                started.elapsed().as_millis() as u64,
            );
            check()?;
            Ok(StagedCandidate {
                directory,
                revision,
                expected: expected.into(),
                header: header.clone(),
                dropped,
                phase_ms,
                #[cfg(test)]
                page_limit: None,
            })
        })();
        scope.result(result)
    }
}

fn preserve_staged_sources(
    stage: &Connection,
    baseline: Option<&ReadContext>,
    archive: &mut codeana_model::SourceArchive,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    if archive.is_full() {
        return Ok(());
    }
    let mut sources = String::from(
        "SELECT source_file,world FROM stage_nodes
         UNION SELECT source_file,world FROM stage_edges
         UNION SELECT source_file,world FROM stage_annotations
         UNION SELECT source_file,world FROM stage_call_sites
         UNION SELECT source_file,world FROM stage_comments
         UNION SELECT source_file,world FROM stage_diagnostics",
    );
    if let Some(baseline) = baseline {
        attach_baseline(stage, &baseline.connection)?;
        sources.push_str(
            " UNION SELECT c.source_file,c.world FROM baseline.comments c
              WHERE (c.source_file,c.world) NOT IN(SELECT source_file,world FROM replaced)
              UNION SELECT f.path,(SELECT value FROM baseline.worlds WHERE world_pk=e.world) FROM baseline.graph_edges e
              JOIN baseline.source_files f ON f.file_pk=e.source_file
              WHERE e.host_derived=0 AND e.is_external=0
                AND (f.path,(SELECT value FROM baseline.worlds WHERE world_pk=e.world)) NOT IN(SELECT source_file,world FROM replaced)
              UNION SELECT f.path,(SELECT value FROM baseline.worlds WHERE world_pk=a.world) FROM baseline.graph_annotations a
              JOIN baseline.source_files f ON f.file_pk=a.source_file
              WHERE (f.path,(SELECT value FROM baseline.worlds WHERE world_pk=a.world)) NOT IN(SELECT source_file,world FROM replaced)
              UNION SELECT f.path,(SELECT value FROM baseline.worlds WHERE world_pk=o.world) FROM baseline.graph_call_site_owners o
              JOIN baseline.source_files f ON f.file_pk=o.source_file
              WHERE (f.path,(SELECT value FROM baseline.worlds WHERE world_pk=o.world)) NOT IN(SELECT source_file,world FROM replaced)
              UNION SELECT f.path,(SELECT value FROM baseline.worlds WHERE world_pk=d.world) FROM baseline.graph_index_diagnostics d
              JOIN baseline.source_files f ON f.file_pk=d.source_file
              WHERE d.unit_pk NOT IN(SELECT unit_pk FROM stage_active_units)",
        );
    }
    let mut stmt = stage.prepare(&sources)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        check()?;
        if let Some(path) = row.get::<_, Option<String>>(0)? {
            let world = row.get::<_, Option<String>>(1)?;
            archive.include(&path, world.as_deref().unwrap_or_default());
        }
    }
    drop(rows);
    drop(stmt);
    if baseline.is_some() {
        stage.execute_batch("DETACH DATABASE baseline")?;
    }
    Ok(())
}

fn replace_affected(db: &Connection, owners: &[Owner]) -> Result<()> {
    db.execute_batch("CREATE TEMP TABLE graph_replaced(source_file TEXT,world TEXT,PRIMARY KEY(source_file,world));")?;
    for owner in owners {
        db.execute(
            "INSERT OR IGNORE INTO graph_replaced VALUES(?,?)",
            params![owner.id, owner.world.as_str()],
        )?;
    }
    // Retain matching hash/ordinal pairs exactly as Anatomist incremental promotion does.
    db.execute_batch("DELETE FROM graph_comments WHERE EXISTS(SELECT 1 FROM source_files f JOIN graph_replaced r ON r.source_file=f.path WHERE f.file_pk=graph_comments.source_file AND r.world=(SELECT value FROM worlds WHERE world_pk=graph_comments.world));
      DELETE FROM graph_edges AS e WHERE host_derived=0 AND (
        e.is_external=1 OR
        (e.source_file,e.world) IN(SELECT f.file_pk,(SELECT world_pk FROM worlds WHERE value=r.world) FROM graph_replaced r JOIN source_files f ON f.path=r.source_file) OR
        (coalesce((SELECT f.path FROM source_files f WHERE f.file_pk=e.source_file),'')='' AND e.unit_pk IN(SELECT unit_pk FROM staged.stage_active_units))
      ) AND NOT EXISTS(SELECT 1 FROM staged.stage_edges s WHERE s.relation<>'CALLS' AND s.fact_hash=e.fact_hash AND s.fact_ordinal=e.fact_ordinal AND s.world=(SELECT value FROM worlds WHERE world_pk=e.world));
      DELETE FROM graph_annotations AS a WHERE (
        (a.source_file,a.world) IN(SELECT f.file_pk,(SELECT world_pk FROM worlds WHERE value=r.world) FROM graph_replaced r JOIN source_files f ON f.path=r.source_file) OR
        (coalesce((SELECT f.path FROM source_files f WHERE f.file_pk=a.source_file),'')='' AND a.unit_pk IN(SELECT unit_pk FROM staged.stage_active_units))
      ) AND NOT EXISTS(SELECT 1 FROM staged.stage_annotations s WHERE s.fact_hash=a.fact_hash AND s.fact_ordinal=a.fact_ordinal AND s.world=(SELECT value FROM worlds WHERE world_pk=a.world));
      DELETE FROM nodes WHERE (source_file,world) IN(SELECT source_file,world FROM graph_replaced) AND id NOT IN(SELECT id FROM staged.stage_nodes);
      DELETE FROM rust_analysis_dependencies WHERE (source_file,world) IN(SELECT source_file,world FROM graph_replaced);
      DELETE FROM rust_source_states WHERE (source_file,world) IN(SELECT source_file,world FROM graph_replaced);
")?;
    Ok(())
}

fn attach_baseline(stage: &Connection, db: &Connection) -> Result<()> {
    let path = db
        .path()
        .context(DomainError::new(ErrorCode::BaselineDatabasePath, ""))?;
    stage.execute(
        "ATTACH DATABASE ? AS baseline",
        [crate::index_db::read_only_uri(Path::new(path))],
    )?;
    Ok(())
}

fn seed_baseline(
    stage: &Connection,
    db: &Connection,
    seed: GraphSeed<'_>,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let header = seed.header();
    attach_baseline(stage, db)?;
    stage.execute_batch(
        "PRAGMA baseline.cache_size=-1024; CREATE TEMP TABLE replaced(source_file TEXT,world TEXT,PRIMARY KEY(source_file,world)); CREATE TEMP TABLE baseline_policy(reused INTEGER NOT NULL);",
    )?;
    stage.execute("INSERT INTO baseline_policy VALUES(?)", [seed.is_reused()])?;
    for owner in &header.replacements {
        ensure!(
            owner.kind == "source",
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::GraphReplacementSourceRequired,
                ""
            )
        );
        stage.execute(
            "INSERT OR IGNORE INTO replaced VALUES(?,?)",
            params![owner.id, owner.world.as_str()],
        )?;
    }
    check()?;
    stage.execute_batch("INSERT INTO stage_nodes(id,symbol_id,domain,language,provider_id,entity_kind,language_kind,label,kind,qualified_name,package,namespace,source_file,source_location,begin_line,begin_column,end_line,end_column,source_ordinal,module,scope,metadata,producer_id,world,fact_hash)
      SELECT id,symbol_id,domain,language,provider_id,entity_kind,language_kind,label,kind,qualified_name,package,namespace,source_file,source_location,begin_line,begin_column,end_line,end_column,source_ordinal,module,scope,metadata,producer_id,world,fact_hash FROM baseline.nodes n WHERE NOT EXISTS(SELECT 1 FROM replaced r WHERE r.source_file=n.source_file AND r.world=n.world);
      INSERT INTO stage_declarations(symbol_id,domain,language,provider_id,entity_kind,language_kind,qualified_name,label,kind,declaration_kind,type_kind,visibility,modifiers,declared_modifiers,implicit_modifiers,declaring_type,namespace,source_file,source_location,begin_line,begin_column,end_line,end_column,module,scope,nesting_depth,direct_member,synthetic,binding_resolved,producer_id,world)
      SELECT symbol_id,domain,language,provider_id,entity_kind,language_kind,qualified_name,label,kind,declaration_kind,type_kind,visibility,modifiers,declared_modifiers,implicit_modifiers,declaring_type,declaration_namespace,source_file,declaration_source_location,declaration_begin_line,declaration_begin_column,declaration_end_line,declaration_end_column,module,scope,nesting_depth,direct_member,synthetic,binding_resolved,producer_id,world FROM baseline.nodes n WHERE declaration_kind IS NOT NULL AND NOT EXISTS(SELECT 1 FROM replaced r WHERE r.source_file=n.source_file AND r.world=n.world);
      INSERT INTO stage_edges(source_ref,target_ref,external_target_fqn,external_target_symbol,external_target_language,external_target_provider_id,external_evidence,relation,semantic,mechanism,language,provider_id,call_kind,confidence,resolution,context,is_external,source_file,source_location,begin_line,begin_column,end_line,end_column,source_ordinal,syntax_target,receiver_static_type,metadata,source_module,source_scope,source_is_key,target_is_key,resolved_source,resolved_target,producer_id,world,unit_pk,fact_hash,fact_ordinal)
      SELECT e.source_id,e.target_id,e.external_target_fqn,e.external_target_symbol,e.external_target_language,e.external_target_provider_id,e.external_evidence,e.relation,e.semantic,e.mechanism,e.language,e.provider_id,e.call_kind,e.confidence,e.resolution,e.context,e.is_external,e.source_file,e.source_location,e.begin_line,e.begin_column,e.end_line,e.end_column,e.source_ordinal,e.syntax_target,e.receiver_static_type,e.metadata,n.module,n.scope,1,1,e.source_id,e.target_id,e.producer_id,e.world,g.unit_pk,e.fact_hash,e.fact_ordinal FROM baseline.edges e JOIN baseline.graph_edges g ON g.id=e.id JOIN baseline.nodes n ON n.id=e.source_id WHERE g.host_derived=0 AND g.is_external=1 AND (coalesce(e.source_file,'')<>'' OR g.unit_pk NOT IN(SELECT unit_pk FROM stage_active_units)) AND NOT EXISTS(SELECT 1 FROM replaced r WHERE r.source_file=e.source_file AND r.world=e.world);
      INSERT INTO stage_coverage SELECT f.path,c.module,c.scope,c.language,c.provider_id,c.capability,c.status,c.occurrences,c.groups_count,c.codes,c.code_counts,c.details_truncated,(SELECT value FROM baseline.worlds WHERE world_pk=c.world),c.unit_pk
      FROM baseline.graph_analysis_coverage c JOIN baseline.source_files f ON f.file_pk=c.source_file
      WHERE c.unit_pk IN(SELECT unit_pk FROM stage_active_units) AND coalesce(f.path,'') NOT IN('','*') AND (f.path,(SELECT value FROM baseline.worlds WHERE world_pk=c.world)) NOT IN(SELECT source_file,world FROM replaced);
      INSERT INTO stage_diagnostics SELECT d.severity,d.code,d.phase,d.source_file,d.module,d.scope,d.symbol,d.language,d.provider_id,d.provider_reason,d.reason_code,d.sample_details,d.occurrence_count,d.sample,d.world,g.unit_pk
      FROM baseline.index_diagnostics d JOIN baseline.graph_index_diagnostics g ON g.id=d.id
      WHERE g.unit_pk IN(SELECT unit_pk FROM stage_active_units) AND d.code NOT IN ('CLASSPATH_UNAVAILABLE','CLASSPATH_PARTIAL') AND coalesce(d.source_file,'') NOT IN ('','*') AND (d.source_file,d.world) NOT IN(SELECT source_file,world FROM replaced);")?;
    graph_store::unit_nodes::seed(stage)?;
    graph_store::unit_aux::seed(stage)?;
    check()?;
    stage.execute_batch("DETACH DATABASE baseline;")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ApplyIndex;
    use codeana_contracts::diagnostics;
    use codeana_contracts::{
        fixture_graph,
        graph::{Cell, Table, cell},
    };
    use codeana_model::{IndexPublicationOutcome, IndexSource, PublicationFence, hash};

    fn strict_rejection(store: &Store, candidate: StagedCandidate) -> Result<Box<StagedSummary>> {
        let outcome = store.apply_staged(
            candidate,
            "strict",
            ApplyIndex {
                source: IndexSource::default(),
                blobs: None,
                strict: true,
                fence: &PublicationFence::default(),
                cancelled: &|| false,
            },
        )?;
        let IndexPublicationOutcome::Rejected(summary) = outcome else {
            panic!("expected quality rejection")
        };
        assert!(store.head("t")?.is_empty());
        Ok(summary)
    }

    #[test]
    fn sqlite_full_during_commit_preparation_rolls_back_the_graph() -> Result<()> {
        let home = tempfile::tempdir()?;
        let store = Store::open(home.path())?;
        let (revision, header, rows) = captured(&store);
        let first = store.publish_staged(
            store.stage_graph_records(
                revision.clone(),
                &header,
                rows.into_iter().map(Ok),
                "",
                || Ok(()),
            )?,
            "first",
        )?;
        let db = Connection::open(store.graph_path(&first.target))?;
        db.execute_batch(
            "CREATE TABLE page_limit_probe(body BLOB);
            CREATE TRIGGER exceed_page_limit BEFORE INSERT ON index_commits
            BEGIN INSERT INTO page_limit_probe VALUES(zeroblob(8388608)); END;",
        )?;
        let pages = db.pragma_query_value(None, "page_count", |row| row.get(0))?;
        drop(db);
        let mut candidate =
            store
                .stage_graph_records(revision, &header, std::iter::empty(), &first.id, || Ok(()))?;
        candidate.page_limit = Some(pages);
        let error = store.publish_staged(candidate, "disk-full").unwrap_err();
        assert_eq!(diagnostics::error_code(&error), "DISK_FULL");
        assert_eq!(store.head(&first.target)?, first.id);
        let reader = store.read(&first.id)?;
        assert_eq!(
            reader
                .connection
                .query_row("SELECT count(*) FROM nodes", [], |row| row.get::<_, i64>(0))?,
            1
        );
        assert!(crate::live::read_commit(&reader.connection, "disk-full")?.is_none());
        assert!(store.recover(false)?.orphans.is_empty());
        Ok(())
    }

    #[test]
    fn candidate_publishes_derived_java_wiring() -> Result<()> {
        use codeana_contracts::graph_rows::{EdgeRow, GraphRow};
        let home = tempfile::tempdir()?;
        let store = Store::open(home.path())?;
        let (revision, header, mut rows) = captured(&store);
        for id in ["receiver", "service", "implementation"] {
            let mut node = rows[0].clone();
            for column in [0, 1] {
                node.cells[column].value = Some(cell::Value::Text(id.into()));
            }
            rows.push(node);
        }
        for (source, relation) in [("receiver", "INJECTS"), ("implementation", "IMPLEMENTS")] {
            rows.push(
                EdgeRow {
                    source_ref: Some(source.into()),
                    target_ref: Some("service".into()),
                    source_is_key: Some(1),
                    target_is_key: Some(1),
                    relation: Some(relation.into()),
                    is_external: Some(0),
                    language: Some("java".into()),
                    provider_id: Some("java-core".into()),
                    producer_id: Some("mock".into()),
                    source_file: Some("A.java".into()),
                    source_module: Some("app".into()),
                    source_scope: Some("MAIN".into()),
                    ..Default::default()
                }
                .into_row("main"),
            );
        }
        let candidate = store.stage_graph_records(
            revision,
            &header,
            rows.into_iter().map(Ok),
            "",
            || Ok(()),
        )?;
        let published = store.publish_staged(candidate, "java-wiring")?;
        let reader = store.read(&published.id)?;
        let wires = reader.connection.query_row(
            "SELECT e.source_id,e.target_id,e.confidence,g.host_derived
             FROM edges e JOIN graph_edges g ON g.id=e.id WHERE e.relation='WIRES'",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, bool>(3)?,
                ))
            },
        )?;
        assert_eq!(
            wires,
            (
                "receiver".into(),
                "implementation".into(),
                "INFERRED".into(),
                true
            )
        );
        Ok(())
    }

    #[test]
    fn verified_graph_reports_source_only_dependency_fallback() -> Result<()> {
        use codeana_contracts::graph_rows::{GraphRow, ProjectMetaRow};
        let home = tempfile::tempdir()?;
        let store = Store::open(home.path())?;
        let (revision, header, mut rows) = captured(&store);
        rows.push(
            ProjectMetaRow {
                key: Some("dependency_mode".into()),
                value: Some("source_only_fallback".into()),
            }
            .into_row(""),
        );
        let candidate = store.stage_graph_records(
            revision,
            &header,
            rows.into_iter().map(Ok),
            "",
            || Ok(()),
        )?;
        let summary = strict_rejection(&store, candidate)?;
        assert!(!summary.evidence.semantic);
        assert!(
            summary
                .evidence
                .reasons
                .iter()
                .any(|reason| reason == "CLASSPATH_UNAVAILABLE")
        );
        Ok(())
    }

    #[test]
    fn candidate_with_dangling_foreign_keys_is_rejected_before_sealing() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "PRAGMA foreign_keys=OFF;
             CREATE TABLE parent(id INTEGER PRIMARY KEY);
             CREATE TABLE child(parent_id INTEGER REFERENCES parent(id));
             INSERT INTO child VALUES(1);",
        )?;
        let error = verify_candidate(&db, &|| Ok(())).err().unwrap();
        assert_eq!(
            error
                .downcast_ref::<codeana_model::DomainError>()
                .unwrap()
                .code,
            codeana_model::ErrorCode::GraphForeignKeyCheck
        );
        Ok(())
    }

    #[test]
    fn worldless_java_rows_match_their_explicit_owner_at_a_shared_path() -> Result<()> {
        let source = |module: &str, scope: &str, world: &str| SourceUnit {
            path: "Shared.java".into(),
            hash: hash(b"shared"),
            size: 6,
            module: module.into(),
            scope: scope.into(),
            world: world.into(),
            language: "java".into(),
            auxiliary: false,
        };
        let first = source("first", "MAIN", "a");
        let second = source("second", "TEST", "b");
        let sources = BTreeMap::from([
            (("Shared.java", "a"), &first),
            (("Shared.java", "b"), &second),
        ]);
        let row = |module: &str, scope: &str, world: &str| {
            let mut cells = vec![Cell { value: None }; 28];
            for (index, value) in [(16, "Shared.java"), (26, module), (27, scope)] {
                cells[index].value = Some(cell::Value::Text(value.into()));
            }
            Row {
                table: Table::Edge as i32,
                cells,
                world: world.into(),
            }
        };
        for (module, scope) in [("first", "MAIN"), ("second", "TEST")] {
            validate_record(&row(module, scope, ""), &sources, &BTreeSet::new(), false)?;
        }
        for (module, scope, world, code) in [
            ("other", "MAIN", "", "GRAPH_MODULE_MISMATCH"),
            ("second", "MAIN", "", "GRAPH_SCOPE_MISMATCH"),
            ("second", "TEST", "a", "GRAPH_MODULE_MISMATCH"),
            ("second", "TEST", "missing", "GRAPH_SOURCE_NOT_CAPTURED"),
        ] {
            assert!(
                validate_record(
                    &row(module, scope, world),
                    &sources,
                    &BTreeSet::new(),
                    false
                )
                .unwrap_err()
                .to_string()
                .contains(code)
            );
        }
        Ok(())
    }
    pub(super) fn captured(store: &Store) -> (Revision, AnalysisHeader, Vec<Row>) {
        let bytes = b"class A {}".to_vec();
        let digest = hash(&bytes);
        store
            .put_blobs(&BTreeMap::from([(digest.clone(), bytes)]))
            .unwrap();
        let mut revision = crate::tests::revision();
        revision.manifest.files.push(SourceUnit {
            path: "A.java".into(),
            hash: digest,
            size: 10,
            module: "app".into(),
            world: "main".into(),
            scope: "MAIN".into(),
            language: "java".into(),
            auxiliary: false,
        });
        let mut result = crate::tests::result();
        result.manifest = revision.manifest.id();
        result.facts.push(serde_json::from_value(serde_json::json!({"id":"a","signature":"A","kind":"declaration","source":"A.java","owner":{"world":"main","producer":"mock","kind":"source","id":"A.java"},"origin":"mock"})).unwrap());
        let rows = fixture_graph::rows(&revision.manifest, &result.facts);
        (revision, result.header(), rows)
    }
    #[test]
    fn context_only_coverage_prevents_semantic_completeness() -> Result<()> {
        for source in [serde_json::json!("*"), serde_json::json!("")] {
            let directory = tempfile::tempdir()?;
            let store = Store::open(directory.path())?;
            let (rev, header, mut rows) = captured(&store);
            rows.push(fixture_graph::row(
                Table::Coverage,
                vec![
                    source,
                    serde_json::json!("app"),
                    serde_json::json!("MAIN"),
                    serde_json::json!("java"),
                    serde_json::json!("java-core"),
                    serde_json::json!("AGGREGATE"),
                    serde_json::json!("partial"),
                    serde_json::json!(1),
                    serde_json::json!(1),
                    serde_json::json!("[\"CLASSPATH_UNAVAILABLE\"]"),
                    serde_json::json!("{\"CLASSPATH_UNAVAILABLE\":1}"),
                    serde_json::json!(0),
                ],
            ));
            let candidate =
                store.stage_graph_records(rev, &header, rows.into_iter().map(Ok), "", || Ok(()))?;
            let summary = strict_rejection(&store, candidate)?;
            assert!(!summary.evidence.semantic);
            assert!(
                summary
                    .evidence
                    .reasons
                    .iter()
                    .any(|r| r == "coverage:partial_contexts:1")
            );
        }
        Ok(())
    }
    #[test]
    fn malformed_or_unsealed_rows_never_change_head() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path())?;
        let (rev, header, rows) = captured(&store);
        let candidate = store.stage_graph_records(
            rev.clone(),
            &header,
            rows.clone().into_iter().map(Ok),
            "",
            || Ok(()),
        )?;
        let first = store.publish_staged(candidate, "first")?;
        for (index, value, message) in [
            (12, "../A.java", "GRAPH_SOURCE_UNSAFE"),
            (19, "other", "GRAPH_MODULE_MISMATCH"),
            (20, "TEST", "GRAPH_SCOPE_MISMATCH"),
        ] {
            let mut row = rows[0].clone();
            row.cells[index] = Cell {
                value: Some(cell::Value::Text(value.into())),
            };
            let error = store
                .stage_graph_records(
                    rev.clone(),
                    &header,
                    std::iter::once(Ok(row)),
                    &first.id,
                    || Ok(()),
                )
                .err()
                .context("malformed rows accepted")?;
            assert!(error.to_string().contains(message), "{error:#}");
            assert_eq!(store.head("t")?, first.id);
        }
        let error = store
            .stage_graph_records(
                rev.clone(),
                &header,
                rows.clone()
                    .into_iter()
                    .map(Ok)
                    .chain(std::iter::once(Err(anyhow::anyhow!(
                        codeana_model::DomainError::new(
                            codeana_model::ErrorCode::GraphStreamIncomplete,
                            ""
                        )
                    )))),
                &first.id,
                || Ok(()),
            )
            .err()
            .context("unsealed rows accepted")?;
        assert!(error.to_string().contains("GRAPH_STREAM_INCOMPLETE"));
        assert_eq!(store.head("t")?, first.id);
        let reserved = fixture_graph::row(
            Table::ProjectMeta,
            vec![serde_json::json!("schema_version"), serde_json::json!("1")],
        );
        assert!(
            store
                .stage_graph_records(
                    rev,
                    &header,
                    std::iter::once(Ok(reserved)),
                    &first.id,
                    || Ok(())
                )
                .err()
                .unwrap()
                .to_string()
                .contains("GRAPH_META_RESERVED")
        );
        assert_eq!(store.head("t")?, first.id);
        Ok(())
    }
    #[test]
    fn cancellation_removes_private_candidate_and_keeps_baseline() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path())?;
        let (rev, header, rows) = captured(&store);
        let count = std::cell::Cell::new(0);
        let error = store
            .stage_graph_records(rev, &header, rows.into_iter().map(Ok), "", || {
                count.set(count.get() + 1);
                ensure!(
                    count.get() < 3,
                    codeana_model::DomainError::new(codeana_model::ErrorCode::Cancelled, "")
                );
                Ok(())
            })
            .err()
            .context("cancelled rows accepted")?;
        assert!(error.to_string().contains("CANCELLED"));
        assert_eq!(store.head("t")?, "");
        assert_eq!(
            std::fs::read_dir(directory.path().join("candidates"))?.count(),
            0
        );
        Ok(())
    }
}

#[cfg(test)]
#[path = "graph_mixed_tests.rs"]
mod mixed_tests;
#[cfg(test)]
#[path = "graph_world_tests.rs"]
mod world_tests;

#[cfg(test)]
#[path = "graph_test_support.rs"]
mod test_support;

#[cfg(test)]
#[path = "graph_aux_tests.rs"]
mod aux_tests;

#[cfg(test)]
#[path = "graph_script_tests.rs"]
mod script_tests;
