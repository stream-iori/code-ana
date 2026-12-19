//! Frozen unit availability and static reservations, including units that do not execute.
use anyhow::{Result, ensure};
use codeana_config::Capture;
use codeana_model::{
    AnalysisBackend, AnalysisUnitId, DomainError, ErrorCode, Revision, RevisionId, SourceLanguage,
    SourceUnit, UNIT_OWNERSHIP_VERSION, UnitAvailability, UnitOwnership, UnitOwnershipLedger,
};
use std::collections::BTreeSet;

#[derive(Debug)]
pub(super) struct PlannedUnit {
    pub id: AnalysisUnitId,
    pub language: AnalysisBackend,
    pub availability: UnitAvailability,
    pub prepared_index: Option<usize>,
    pub previous: Option<UnitOwnership>,
}
/// The same immutable selection drives both admission and process launches.
pub(super) struct ReadyUnits<'a> {
    pub plan: &'a IndexPlan,
    pub units: Vec<&'a PlannedUnit>,
}

pub(super) struct IndexPlan {
    pub baseline: RevisionId,
    pub fixture_sources: Vec<SourceUnit>,
    pub units: Vec<PlannedUnit>,
}
pub(super) fn language(name: &str) -> Option<AnalysisBackend> {
    SourceLanguage::lookup(name).map(SourceLanguage::backend)
}
impl IndexPlan {
    pub fn for_capture(
        c: &Capture,
        local_baseline: Option<&Revision>,
        baseline_head: RevisionId,
        full: bool,
        fixture: bool,
    ) -> Result<Self> {
        if let Some(old) = local_baseline.filter(|_| !fixture) {
            match &old.unit_ownership {
                Some(ledger) if ledger.version == UNIT_OWNERSHIP_VERSION => {
                    ledger.validate(&old.manifest).map_err(anyhow::Error::msg)?
                }
                _ => ensure!(
                    full || c.effective.config.index.mode == "full",
                    DomainError::new(
                        ErrorCode::UnitOwnershipRebuildRequired,
                        "run index build --full"
                    )
                ),
            }
        }
        let mut plan = {
            Self::with_baseline(
                c,
                local_baseline
                    .and_then(|r| r.unit_ownership.as_ref())
                    .filter(|l| l.version == UNIT_OWNERSHIP_VERSION),
            )?
        };
        plan.baseline = baseline_head;
        if fixture && let Some(old) = local_baseline {
            plan.fixture_sources = old.manifest.files.clone();
        }
        ensure!(
            fixture
                || plan
                    .units
                    .iter()
                    .any(|u| u.availability == UnitAvailability::Ready)
                || !c.effective.input_units.is_empty()
                || local_baseline.is_some(),
            DomainError::new(
                ErrorCode::NoEnabledLanguage,
                "semantic indexing requires an enabled language; existing units can be removed without workers"
            )
        );
        Ok(plan)
    }

    pub fn ready_units(&self) -> ReadyUnits<'_> {
        ReadyUnits {
            plan: self,
            units: self
                .units
                .iter()
                .filter(|unit| unit.availability == UnitAvailability::Ready)
                .collect(),
        }
    }

    pub fn previous_sources(&self, unit: &str) -> &[SourceUnit] {
        self.units
            .iter()
            .find(|u| u.id == unit)
            .and_then(|u| u.previous.as_ref())
            .map(|u| u.inputs.as_slice())
            .unwrap_or(&self.fixture_sources)
    }
    #[cfg(test)]
    pub fn executes(&self, backend: AnalysisBackend) -> bool {
        self.units
            .iter()
            .any(|u| u.language == backend && u.availability == UnitAvailability::Ready)
    }
    pub fn removed(&self) -> impl Iterator<Item = &UnitOwnership> {
        self.units
            .iter()
            .filter(|u| u.availability == UnitAvailability::Removed)
            .filter_map(|u| u.previous.as_ref())
    }
    #[cfg(test)]
    pub fn build(capture: &Capture) -> Result<Self> {
        Self::with_baseline(capture, None)
    }
    pub fn with_baseline(
        capture: &Capture,
        baseline: Option<&UnitOwnershipLedger>,
    ) -> Result<Self> {
        let effective = &capture.effective;
        let mut units: Vec<PlannedUnit> = Vec::new();
        if !effective.input_units.is_empty() {
            for (index, unit) in effective.input_units.iter().enumerate() {
                ensure!(
                    !units.iter().any(|u| u.id == unit.prepared.id),
                    "ANALYSIS_UNIT_ID_DUPLICATE"
                );
                units.push(PlannedUnit {
                    id: unit.prepared.id.as_str().into(),
                    language: unit.prepared.backend,
                    availability: if unit.context.is_some() {
                        UnitAvailability::Ready
                    } else {
                        UnitAvailability::FilesOnly
                    },
                    prepared_index: Some(index),
                    previous: None,
                });
            }
        } else {
            let mut backends: BTreeSet<_> = capture
                .manifest
                .files
                .iter()
                .map(|s| s.language.as_str())
                .chain(effective.config.modules.iter().map(|m| m.language.as_str()))
                .filter_map(language)
                .collect();
            backends.extend(effective.inputs.iter().map(|i| i.backend()));
            for backend in backends {
                let ready = effective
                    .inputs
                    .iter()
                    .any(|input| input.backend() == backend);
                if ready {
                    let mut found = false;
                    for view in capture
                        .unit_views
                        .values()
                        .filter(|view| view.backend == backend)
                    {
                        units.push(PlannedUnit {
                            id: view.unit.clone(),
                            language: backend,
                            availability: UnitAvailability::Ready,
                            prepared_index: None,
                            previous: None,
                        });
                        found = true;
                    }
                    ensure!(found, "CAPTURE_UNIT_VIEW_MISSING");
                } else {
                    units.push(PlannedUnit {
                        id: backend.as_str().into(),
                        language: backend,
                        availability: UnitAvailability::FilesOnly,
                        prepared_index: None,
                        previous: None,
                    });
                }
            }
        }
        if let Some(baseline) = baseline {
            for old in &baseline.units {
                if let Some(current) = units.iter_mut().find(|u| u.id == old.unit) {
                    ensure!(
                        current.language == old.backend,
                        "ANALYSIS_UNIT_BACKEND_CHANGED"
                    );

                    current.previous = Some(old.clone());
                    continue;
                }

                units.push(PlannedUnit {
                    id: old.unit.clone(),
                    language: old.backend,
                    availability: UnitAvailability::Removed,
                    prepared_index: None,
                    previous: Some(old.clone()),
                });
            }
        }
        ensure!(
            units
                .iter()
                .all(|unit| !unit.id.is_empty() && unit.id.len() <= 256),
            "ANALYSIS_UNIT_ID_REQUIRED"
        );
        units.sort_by(|a, b| (a.language, &a.id).cmp(&(b.language, &b.id)));
        Ok(Self {
            baseline: RevisionId::default(),
            fixture_sources: vec![],
            units,
        })
    }
}
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use codeana_config::inputs::{InputMode, PreparedUnit, ResolvedUnit};
    use codeana_model::{Manifest, hash};
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    #[test]
    fn removed_and_files_only_units_remain_in_the_plan() {
        let mut c = capture();
        c.effective.input_units = vec![
            unit("ready", "python", Some(c.effective.clone())),
            unit("missing", "python", None),
        ];
        let old = UnitOwnership {
            inputs: vec![],
            scopes: vec!["MAIN".into()],
            unit: "deleted".into(),
            backend: AnalysisBackend::Java,
            availability: UnitAvailability::Ready,
            source_languages: vec![SourceLanguage::Java],
            modules: vec!["zero-output-module".into()],
            worlds: vec![],
            producer: "javac-v3".into(),
            semantic_profile: hash("profile"),
            input_digest: hash("input"),
            sources: vec![],
        };
        let ledger = UnitOwnershipLedger {
            version: UNIT_OWNERSHIP_VERSION,
            units: vec![old.clone()],
        };
        let plan = IndexPlan::with_baseline(&c, Some(&ledger)).unwrap();
        assert_eq!(
            plan.units
                .iter()
                .map(|u| u.availability)
                .collect::<Vec<_>>(),
            [
                UnitAvailability::Removed,
                UnitAvailability::FilesOnly,
                UnitAvailability::Ready
            ]
        );
        assert_eq!(plan.removed().next(), Some(&old));
        let ready = plan.ready_units();
        assert_eq!(ready.units.len(), 1);
        assert!(std::ptr::eq(ready.units[0], &plan.units[2]));
    }

    pub(crate) fn capture() -> Capture {
        Capture {
            text_bytes: Default::default(),
            automatically_prepared: false,
            index_source: Default::default(),
            scope: codeana_config::CaptureScope::Task,
            root: PathBuf::new(),
            project: String::new(),
            checkout: String::new(),
            target: String::new(),
            manifest: Manifest::default(),
            archive: Default::default(),
            blobs: BTreeMap::new(),
            observations: Default::default(),
            unit_views: Default::default(),
            effective: codeana_config::Effective::from_context(codeana_config::ResolvedContext {
                config: Default::default(),
                origins: BTreeMap::new(),
                config_digest: String::new(),
                input_hash: String::new(),
                semantic_digest: String::new(),
                capture_digest: String::new(),
                inputs: vec![],
            }),
        }
    }

    fn unit(
        id: &str,
        language: &str,
        effective: Option<codeana_config::Effective>,
    ) -> ResolvedUnit {
        ResolvedUnit {
            prepared: PreparedUnit {
                id: id.into(),
                backend: SourceLanguage::lookup(language).unwrap().backend(),
                source_languages: vec![SourceLanguage::lookup(language).unwrap()],
                entries: vec![],
                modules: vec![],
                roots: vec![],
                mode: if effective.is_some() {
                    InputMode::Semantic
                } else {
                    InputMode::FilesOnly
                },
                reason: None,
                log: None,
                config: None,
                artifacts: vec![],
            },
            context: effective.map(|value| value.context),
        }
    }

    #[test]
    fn ordinary_script_contexts_plan_actual_frozen_ids_in_one_backend() -> Result<()> {
        let project = tempfile::tempdir()?;
        let root = project.path().canonicalize()?;
        std::fs::create_dir(root.join(".code-ana"))?;
        let source = "export const a=1;";
        let compiler_config = r#"{"compilerOptions":{"noLib":true},"files":["a.ts"]}"#;
        std::fs::write(root.join("a.ts"), source)?;
        std::fs::write(root.join("tsconfig.json"), compiler_config)?;
        let files = vec![
            serde_json::json!({"path":root.join("a.ts"),"sha256":hash(source),"bytes":source.len(),"role":"publish","language":"typescript","module":"app","scope":"MAIN","world":"typescript/main"}),
            serde_json::json!({"path":root.join("tsconfig.json"),"sha256":hash(compiler_config),"bytes":compiler_config.len(),"role":"control","language":null,"module":null,"scope":null,"world":null}),
        ];
        let context = serde_json::json!({"unit":"typescript/app/main","root":root,"config_path":root.join("tsconfig.json"),"publish_languages":["typescript"],"case_sensitive":!root.join("TSCONFIG.JSON").exists(),"root_files":[root.join("a.ts")],"references":[],"files":files,"directories":[],"links":[],"absent":[]});
        let mut second = context.clone();
        second["unit"] = serde_json::json!("typescript/app/test");
        second["files"][0]["world"] = serde_json::json!("typescript/test");
        let metadata = serde_json::json!({"schema_version":1,"compiler":{"adapter":"synthetic-planning-test","upstream_commit":"a".repeat(40),"typescript_commit":"b".repeat(40),"compiler_version":"synthetic","go_version":"synthetic","library_sha256":"a".repeat(64),"header_sha256":"b".repeat(64),"standard_library_digest":"c".repeat(64),"analysis_proto_sha256":"d".repeat(64),"graph_proto_sha256":"e".repeat(64)},"contexts":[context,second]});
        std::fs::write(
            root.join(".code-ana/native.json"),
            serde_json::to_vec(&metadata)?,
        )?;
        std::fs::write(
            root.join(".code-ana/config.toml"),
            "schema_version=1\nkind='project'\n[languages.typescript]\nenabled=true\n[languages.typescript.discovery]\ninputs_manifest='.code-ana/native.json'\n[[modules]]\nid='app'\nlanguage='typescript'\nroot='.'\n",
        )?;
        let frozen = codeana_config::capture(&root, &Default::default())?;
        let plan = IndexPlan::build(&frozen)?;
        assert_eq!(
            plan.units
                .iter()
                .map(|unit| unit.id.as_str())
                .collect::<Vec<_>>(),
            ["typescript/app/main", "typescript/app/test"]
        );
        for unit in &plan.units {
            assert_eq!(unit.availability, UnitAvailability::Ready);
            let child = frozen.unit_capture(&unit.id)?;
            assert_eq!(
                child.effective.typescript_inputs().unwrap().contexts[0].unit,
                unit.id
            );
        }
        Ok(())
    }

    #[test]
    fn empty_modules_are_planned_without_starting_workers() {
        let mut c = capture();
        for name in ["python", "java", "rust", "python"] {
            c.effective.config.modules.push(codeana_config::Module {
                language: name.into(),
                ..Default::default()
            });
        }
        let plan = IndexPlan::build(&c).unwrap();
        assert_eq!(plan.units.len(), 3);
        assert!(!plan.executes(AnalysisBackend::Java));
        assert!(!plan.executes(AnalysisBackend::Rust));
        assert!(!plan.executes(AnalysisBackend::Python));
        assert!(plan.ready_units().units.is_empty());
        assert!(plan.units.iter().all(|unit| unit.prepared_index.is_none()));
    }

    #[test]
    fn prepared_units_keep_unavailable_contexts_in_static_backend_and_instance_order() {
        let mut c = capture();
        c.effective.input_units = vec![
            unit("python-b", "python", Some(c.effective.clone())),
            unit("missing", "java", None),
            unit("rust-a", "rust", Some(c.effective.clone())),
            unit("python-a", "python", Some(c.effective.clone())),
        ];
        let plan = IndexPlan::build(&c).unwrap();
        assert_eq!(
            plan.units
                .iter()
                .map(|unit| unit.id.as_str())
                .collect::<Vec<_>>(),
            ["missing", "rust-a", "python-a", "python-b"]
        );
        assert_eq!(plan.units[0].availability, UnitAvailability::FilesOnly);
        assert!(
            plan.units[1..]
                .iter()
                .all(|unit| unit.availability == UnitAvailability::Ready)
        );
        assert_eq!(plan.units[1].language, AnalysisBackend::Rust);
        assert_eq!(plan.units[2].language, AnalysisBackend::Python);
        assert_eq!(plan.units[1].prepared_index, Some(2));
    }

    #[test]
    fn planned_unit_ids_ignore_contents_and_locations_but_reject_collisions() {
        let mut c = capture();
        c.effective.input_units = vec![unit("stable-entry", "python", Some(c.effective.clone()))];
        let first = IndexPlan::build(&c).unwrap();
        c.root = "/a/new/scratch".into();
        c.effective.semantic_digest = "new-source-content".into();
        let second = IndexPlan::build(&c).unwrap();
        assert_eq!(first.units[0].id, second.units[0].id);
        c.effective
            .input_units
            .push(unit("stable-entry", "java", Some(c.effective.clone())));
        assert!(IndexPlan::build(&c).is_err());
        c.effective.input_units.truncate(1);
        c.effective.input_units[0].prepared.id.clear();
        assert!(IndexPlan::build(&c).is_err());
    }

    #[test]
    fn a_files_only_unit_does_not_require_a_worker() {
        let mut c = capture();
        c.effective.input_units = vec![unit("external", "python", None)];
        let plan = IndexPlan::build(&c).unwrap();
        assert_eq!(plan.units[0].availability, UnitAvailability::FilesOnly);
        assert!(!plan.executes(AnalysisBackend::Python));
        assert!(plan.ready_units().units.is_empty());
    }
}
