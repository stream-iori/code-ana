//! Compare two pinned Git trees and, when possible, attach evidence from the sole active graph.
mod binding;
mod historical;
mod live;
mod reference;
mod source;
mod syntax;
pub(super) mod text;

use super::{output, presentation, source_positions};
use crate::ports::repositories::ComparisonRepository;
use crate::worker_service::WorkerService;
use anyhow::{Context, Result, bail, ensure};
use codeana_config::git::{Repo, is_oid};
use codeana_model::compare::{
    Anchor, Command, Commits, ComparisonRow, FileRecord, Side as Endpoint, Summary, Verification,
    Verified,
};
use codeana_model::{
    DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_MAX_RECORDS, DeliveryState, DomainError, ErrorCode, Evidence,
    Output, OutputFormat, Record, ResourceBudget, ResourceLimits, SourcePositions, TaskInput,
    TaskResult, now,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

struct Page {
    commits: Commits,
    offset: usize,
    patch: bool,
    previous_revision: Option<String>,
    project: String,
    compact: bool,
    cursor_kind: &'static str,
}
impl Page {
    fn open(
        repo: &Repo,
        cmd: &Command,
        req: &TaskInput,
        project: String,
        check: &dyn Fn() -> bool,
    ) -> Result<Self> {
        let compact = req.delivery.format() == OutputFormat::CompactText;
        let cursor_kind = codeana_model::compare::cursor_kind(req);
        if req.cursor.is_empty() {
            return Ok(Self {
                commits: Commits {
                    before: repo.pin(&cmd.before, check)?,
                    after: repo.pin(&cmd.after, check)?,
                },
                offset: 0,
                patch: cmd.options.patch,
                previous_revision: (!req.revision.is_empty()).then(|| req.revision.clone()),
                project,
                compact,
                cursor_kind,
            });
        }
        let parts = req.cursor.split(':').collect::<Vec<_>>();
        let [kind, owner, before, after, offset, patch, revision] = parts.as_slice() else {
            bail!(DomainError::new(
                ErrorCode::InvalidCursor,
                "invalid comparison cursor"
            ));
        };
        ensure!(
            *kind == cursor_kind
                && *owner == project
                && is_oid(before)
                && is_oid(after)
                && matches!(*patch, "0" | "1")
                && (revision == &"-" || revision.starts_with("rev_"))
                && revision.len() <= 64,
            DomainError::new(
                ErrorCode::InvalidCursor,
                "comparison cursor project or revision"
            )
        );
        let offset = offset
            .parse::<usize>()
            .ok()
            .filter(|offset| (1..250_000).contains(offset))
            .context(DomainError::new(
                ErrorCode::InvalidCursor,
                "comparison cursor offset",
            ))?;
        Ok(Self {
            commits: Commits {
                before: (*before).into(),
                after: (*after).into(),
            },
            offset,
            patch: *patch == "1",
            previous_revision: Some((*revision).into()),
            project,
            compact,
            cursor_kind,
        })
    }

    fn next(&self, offset: usize, graph: &live::Graph) -> String {
        format!(
            "{}:{}:{}:{}:{offset}:{}:{}",
            self.cursor_kind,
            self.project,
            self.commits.before,
            self.commits.after,
            u8::from(self.patch),
            self.previous_revision
                .as_deref()
                .or(graph.revision.as_deref())
                .unwrap_or("-")
        )
    }
}

struct Comparison {
    repo: Repo,
    page: Page,
    changes: Vec<source::FileChange>,
    graph: live::Graph,
    budget: Option<ResourceBudget>,
}

impl Comparison {
    fn open(
        root: &Path,
        cmd: &Command,
        req: &TaskInput,
        project: String,
        graph_read: Option<(&dyn ComparisonRepository, &ResourceBudget)>,
        cancel: &CancellationToken,
    ) -> Result<(Self, Option<live::Live>)> {
        let check = || cancel.is_cancelled();
        let repo = Repo::open(root, &check).context("GIT_PROJECT_REQUIRED")?;
        let page = Page::open(&repo, cmd, req, project.clone(), &check)?;
        let mut changes = source::changes(&repo, &page.commits, &check)?;
        if let Some(path) = req.command.paths.first() {
            changes.retain(|file| {
                Endpoint::ALL
                    .iter()
                    .any(|endpoint| file.path(*endpoint) == Some(path))
            });
            ensure!(
                changes.len() == 1,
                DomainError::new(
                    ErrorCode::InvalidArgument,
                    format!("--path matches {} changed files", changes.len())
                )
            );
        }
        ensure!(
            page.offset <= changes.len(),
            DomainError::new(
                ErrorCode::InvalidCursor,
                "comparison cursor outside file list"
            )
        );
        let (graph, live) = live::pin(
            graph_read,
            &project,
            &page,
            !cmd.options.verify_ref.is_empty(),
            cancel,
        )?;
        Ok((
            Self {
                repo,
                page,
                changes,
                graph,
                budget: graph_read.map(|(_, budget)| budget.clone()),
            },
            live,
        ))
    }

    fn result(&self, verification: bool) -> Result<TaskResult> {
        let follow_up = if verification || self.changes.is_empty() {
            None
        } else if self.graph.reason.as_deref() == Some("index_updating") {
            Some("retry_with_pinned_commits")
        } else {
            Some("use_git_diff_for_patch_or_verify_a_call_or_reference")
        };
        let summary = compare_record(ComparisonRow::Comparison(Summary {
            commits: self.page.commits.clone(),
            file_count: self.changes.len(),
            git_root: self.repo.root().to_path_buf(),
            git_prefix: self.repo.git_path(""),
            graph: self.graph.clone(),
            verification,
            follow_up: follow_up.map(str::to_owned),
        }));
        let mut output = Output {
            revision: self.graph.revision.clone().unwrap_or_default(),
            producer: "git-compare-v1".into(),
            evidence: Evidence {
                enumeration: true,
                semantic: false,
                reasons: vec!["branch_semantics_scoped".into()],
                ..Default::default()
            },
            records: vec![summary],
            ..Default::default()
        };
        output.delivery.context.stale = self.graph.stale;
        if let Some(budget) = &self.budget {
            budget.apply(&mut output.evidence);
        }
        Ok(TaskResult::success(output))
    }

    fn graph_budget_exhausted(&self) -> bool {
        self.budget.as_ref().is_some_and(ResourceBudget::exhausted)
    }

    fn render_files(
        &self,
        req: &TaskInput,
        live: Option<live::Live>,
        store: Option<&dyn ComparisonRepository>,
        workers: &WorkerService,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<TaskResult> {
        let max = max_records(req).saturating_sub(1);
        let files = &self.changes[self.page.offset..];
        let mut observations = live.map(|live| {
            let limit = Instant::now() + Duration::from_millis(500);
            files
                .iter()
                .take(max)
                .take_while(|_| {
                    !cancel.is_cancelled()
                        && !self.graph_budget_exhausted()
                        && Instant::now() < limit
                })
                .map(|file| (live.observe(file), self.graph_budget_exhausted()))
                .collect::<Vec<_>>()
        });
        // The live graph reader is released before waiting for any compiler process.
        let mut declarations = syntax::PageDeclarations::new(
            &self.repo,
            &self.page.commits,
            workers,
            cancel,
            deadline,
        );
        let mut result = self.result(false)?;
        let mut end = self.page.offset;
        let created = now();
        for (index, file) in files.iter().take(max).enumerate() {
            ensure!(
                !cancel.is_cancelled(),
                DomainError::new(ErrorCode::Cancelled, "")
            );
            let check = || cancel.is_cancelled();
            let mut record = FileRecord {
                file: file.clone(),
                git_diff: source::patch_arguments(&self.repo, &self.page.commits, file),
                patch: None,
                patch_state: None,
                declarations: Some(declarations.next(&files[index..files.len().min(max)])?),
                current: None,
                evidence_limit: None,
                omitted: Vec::new(),
                verify_ref: None,
                reference_unavailable: false,
            };
            if self.page.patch {
                match source::patch(&self.repo, &record.git_diff, &check) {
                    Ok(patch) => {
                        record.patch = Some(patch);
                        record.patch_state = Some("included".into());
                    }
                    Err(_) => record.patch_state = Some("use_git_diff".into()),
                }
            }
            if let Some(observations) = &mut observations {
                match observations.get_mut(index) {
                    Some((Ok(observed), exhausted)) => {
                        record.current = observed.take();
                        if *exhausted {
                            record.evidence_limit = Some("computation_limit".into());
                        }
                    }
                    Some((Err(_), true)) => {
                        record.evidence_limit = Some("computation_limit".into())
                    }
                    None if self.graph_budget_exhausted() => {
                        record.evidence_limit = Some("computation_limit".into());
                    }
                    _ => record.evidence_limit = Some("graph_observation_unavailable".into()),
                }
            }
            if record
                .current
                .as_ref()
                .is_some_and(|current| current.verify_candidate.is_some())
                && let Some(store) = store
            {
                record.verify_ref = Some(reference::issue(store, created));
            }
            let admit =
                |result: &mut TaskResult, record: &FileRecord, omitted: &[&str]| -> Result<bool> {
                    let mut record = record.clone();
                    record.omitted = omitted.iter().map(|reason| (*reason).into()).collect();
                    result
                        .output
                        .records
                        .push(compare_record(ComparisonRow::File(record)));
                    self.set_page(result, end + 1);
                    output::prepare(req, result);
                    if presentation::encode(req, result)?.len() > byte_limit(req) {
                        result.output.records.pop();
                        self.set_page(result, end);
                        return Ok(false);
                    }
                    Ok(true)
                };
            if !admit(&mut result, &record, &[])? {
                if end != self.page.offset {
                    break;
                }
                let mut omitted = Vec::new();
                if record.patch.take().is_some() {
                    omitted.push("patch");
                    record.patch_state = Some("use_git_diff".into());
                    if self.page.compact && admit(&mut result, &record, &omitted)? {
                        end += 1;
                        continue;
                    }
                }
                if record.declarations.take().is_some() {
                    omitted.push("declarations");
                    if self.page.compact && admit(&mut result, &record, &omitted)? {
                        end += 1;
                        continue;
                    }
                }
                if record.current.take().is_some() {
                    omitted.push("graph");
                    record.verify_ref = None;
                }
                record.patch_state = self.page.patch.then_some("use_git_diff".into());
                if !self.page.compact {
                    record.evidence_limit = Some("response_byte_limit".into());
                }
                ensure!(
                    admit(&mut result, &record, &omitted)?,
                    DomainError::new(ErrorCode::RecordExceedsOutputBudget, "raise --max-bytes")
                );
            }
            end += 1;
        }
        self.set_page(&mut result, end);
        ensure!(
            !cancel.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
        if let Some(store) = store {
            reference::retain(store, self, &mut result, created)?;
        }
        Ok(result)
    }

    fn set_page(&self, result: &mut TaskResult, end: usize) {
        result.output.cursor = if end < self.changes.len() {
            self.page.next(end, &self.graph)
        } else {
            String::new()
        };
        let delivery = &mut result.output.delivery;
        delivery.offset = self.page.offset;
        delivery.state = if end < self.changes.len() {
            DeliveryState::Page
        } else {
            DeliveryState::Complete
        };
    }

    fn anchors(
        &self,
        request: &Verification,
        check: &dyn Fn() -> bool,
    ) -> (Option<Anchor>, Option<Anchor>, &'static str) {
        fn counterpart(
            comparison: &Comparison,
            from: Endpoint,
            anchor: &Anchor,
            check: &dyn Fn() -> bool,
        ) -> Option<Anchor> {
            let to = if from == Endpoint::Before {
                Endpoint::After
            } else {
                Endpoint::Before
            };
            let mut mappings = comparison
                .changes
                .iter()
                .filter(|f| f.path(from) == Some(&anchor.path));
            let target_path = match mappings.next() {
                Some(file) if mappings.next().is_none() => file.path(to)?,
                Some(_) => return None,
                None => &anchor.path,
            };
            let left = source::anchor_source(
                &comparison.repo,
                comparison.page.commits.at(from),
                &anchor.path,
                check,
            )
            .ok()?;
            let right = source::anchor_source(
                &comparison.repo,
                comparison.page.commits.at(to),
                target_path,
                check,
            )
            .ok()?;
            (left.0 == right.0).then(|| Anchor {
                path: target_path.into(),
                world: String::new(),
                ..anchor.clone()
            })
        }
        match (&request.before, &request.after) {
            (Some(a), Some(b)) => (Some(a.clone()), Some(b.clone()), "explicit"),
            (Some(a), None) => {
                let b = counterpart(self, Endpoint::Before, a, check);
                let basis = if b.is_some() {
                    "identical_git_blob"
                } else {
                    "unconfirmed"
                };
                (Some(a.clone()), b, basis)
            }
            (None, Some(b)) => {
                let a = counterpart(self, Endpoint::After, b, check);
                let basis = if a.is_some() {
                    "identical_git_blob"
                } else {
                    "unconfirmed"
                };
                (a, Some(b.clone()), basis)
            }
            (None, None) => (None, None, "unconfirmed"),
        }
    }

    fn valid_anchor(
        &self,
        endpoint: Endpoint,
        anchor: &Anchor,
        check: &dyn Fn() -> bool,
    ) -> Result<()> {
        let (_, text) = source::anchor_source(
            &self.repo,
            self.page.commits.at(endpoint),
            &anchor.path,
            check,
        )?;
        let language = match Path::new(&anchor.path)
            .extension()
            .and_then(|ext| ext.to_str())
        {
            Some("go") => "go",
            Some("ts" | "tsx" | "mts" | "cts") => "typescript",
            Some("js" | "jsx" | "mjs" | "cjs") => "javascript",
            _ => "",
        };
        let positions = SourcePositions::new(
            &text,
            source_positions::SourceLineBreaks::for_language(language),
            &|_, _| Ok(()),
        )?;
        positions.offset(&text, anchor.line, anchor.column, &|_, _| Ok(()))?;
        Ok(())
    }
}

fn max_records(req: &TaskInput) -> usize {
    if req.command.max_records == 0 {
        DEFAULT_MAX_RECORDS as usize
    } else {
        req.command.max_records as usize
    }
}
fn byte_limit(req: &TaskInput) -> usize {
    if req.command.max_output_bytes == 0 {
        DEFAULT_MAX_OUTPUT_BYTES as usize
    } else {
        req.command.max_output_bytes as usize
    }
}

pub fn source_only(
    root: &Path,
    home: &Path,
    req: &TaskInput,
    cancel: &CancellationToken,
) -> Result<TaskResult> {
    let deadline = Instant::now() + Duration::from_secs(req.deadline_seconds);
    let command = validate(req)?;
    let project = codeana_config::identity(root, &|| cancel.is_cancelled())?.0;
    let (comparison, _) = Comparison::open(root, &command, req, project, None, cancel)?;
    if let Some(verify) = command.options.verify.as_ref() {
        let (before, after, correspondence) = comparison.anchors(verify, &|| cancel.is_cancelled());
        return with_verification(
            &comparison,
            verify,
            correspondence,
            binding::Check::missing("daemon_unavailable", before.as_ref()),
            binding::Check::missing("daemon_unavailable", after.as_ref()),
        );
    }
    let workers = WorkerService::new(home.to_path_buf(), None, codeana_config::load_user(home)?);
    comparison.render_files(req, None, None, &workers, deadline, cancel)
}

pub(super) fn validate(req: &TaskInput) -> Result<Command> {
    let command = Command::try_from(req)?;
    ensure!(
        max_records(req) >= 2
            && max_records(req) <= 1024
            && (2048..=8 * 1024 * 1024).contains(&byte_limit(req)),
        DomainError::new(
            ErrorCode::InvalidArgument,
            "compare requires 2–1024 records and 2048–8388608 output bytes"
        )
    );
    Ok(command)
}

pub(super) struct Execution<'a> {
    pub root: PathBuf,
    pub project: String,
    pub req: TaskInput,
    pub command: Command,
    pub store: Arc<dyn ComparisonRepository>,
    pub workers: &'a WorkerService,
    pub limits: ResourceLimits,
    pub cancel: &'a CancellationToken,
    pub deadline: Instant,
}

impl Execution<'_> {
    pub async fn run(self) -> Result<TaskResult> {
        let Self {
            root,
            project,
            mut req,
            mut command,
            store,
            workers,
            limits,
            cancel,
            deadline,
        } = self;
        let reference = if command.options.verify_ref.is_empty() {
            None
        } else {
            let saved = reference::load(store.as_ref(), &project, &command.options.verify_ref)?;
            command.before.clone_from(&saved.commits.before);
            command.after.clone_from(&saved.commits.after);
            req.revision.clone_from(&saved.revision);
            command.options.verify = Some(saved.verification.clone());
            Some(saved)
        };
        let token = cancel.clone();
        let open_request = req.clone();
        let verify = command.options.verify.clone();
        let home = store.home().to_path_buf();
        let budget = ResourceBudget::new(limits);
        let lookup = store.clone();
        let (comparison, live) = tokio::task::spawn_blocking(move || {
            Comparison::open(
                &root,
                &command,
                &open_request,
                project,
                Some((lookup.as_ref(), &budget)),
                &token,
            )
        })
        .await??;
        if let Some(saved) = &reference {
            ensure!(
                comparison.graph.profile.as_deref() == Some(&saved.profile),
                DomainError::new(ErrorCode::VerifyRefUnavailable, "graph profile changed")
            );
        }
        let Some(verify) = verify.as_ref() else {
            let token = cancel.clone();
            let workers = workers.clone();
            return tokio::task::spawn_blocking(move || {
                comparison.render_files(
                    &req,
                    live,
                    Some(store.as_ref()),
                    &workers,
                    deadline,
                    &token,
                )
            })
            .await?;
        };
        let kind = verify.kind;
        let token = cancel.clone();
        let anchors = verify.clone();
        let (comparison, correspondence, mut before, mut after) =
            tokio::task::spawn_blocking(move || {
                let check = || token.is_cancelled();
                let (before, after, correspondence) = comparison.anchors(&anchors, &check);
                let prepare = |endpoint, anchor: Option<Anchor>| -> Site {
                    let Some(anchor) = anchor else {
                        return Site::Done(binding::Check::missing(
                            "anchor_correspondence_unconfirmed",
                            None,
                        ));
                    };
                    if comparison.valid_anchor(endpoint, &anchor, &check).is_err() {
                        return Site::Done(binding::Check::missing(
                            "invalid_or_unavailable_anchor",
                            Some(&anchor),
                        ));
                    }
                    if comparison.graph_budget_exhausted() {
                        return Site::Done(binding::Check::missing(
                            "computation_limit",
                            Some(&anchor),
                        ));
                    }
                    if let Some(live) = &live
                        && comparison.graph.matched_endpoints.contains(&endpoint)
                    {
                        let checked = live.verify(&anchor, kind);
                        let checked = if comparison.graph_budget_exhausted() {
                            binding::Check::missing("computation_limit", Some(&anchor))
                        } else {
                            checked.unwrap_or_else(|_| {
                                binding::Check::missing(
                                    "graph_verification_unavailable",
                                    Some(&anchor),
                                )
                            })
                        };
                        return Site::Done(checked);
                    }
                    Site::Analyze(anchor)
                };
                let a = prepare(Endpoint::Before, before);
                let b = prepare(Endpoint::After, after);
                (comparison, correspondence, a, b)
            })
            .await?;
        let evidence = historical::EvidenceRequest {
            home: &home,
            workers,
            kind,
            cancel,
            deadline,
        };
        for (endpoint, site) in [
            (Endpoint::Before, &mut before),
            (Endpoint::After, &mut after),
        ] {
            if let Site::Analyze(anchor) = site {
                *site = Site::Done(if comparison.graph_budget_exhausted() {
                    binding::Check::missing("computation_limit", Some(anchor))
                } else {
                    let sha = comparison.page.commits.at(endpoint);
                    evidence.verify(&comparison.repo, sha, anchor).await
                });
            }
        }
        ensure!(
            !cancel.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
        with_verification(
            &comparison,
            verify,
            correspondence,
            before.done(),
            after.done(),
        )
    }
}
enum Site {
    Done(binding::Check),
    Analyze(Anchor),
}
impl Site {
    fn done(self) -> binding::Check {
        match self {
            Self::Done(result) => result,
            Self::Analyze(_) => unreachable!("checked endpoint"),
        }
    }
}
fn with_verification(
    comparison: &Comparison,
    request: &Verification,
    correspondence: &'static str,
    before: binding::Check,
    after: binding::Check,
) -> Result<TaskResult> {
    let outcome = match (before.state.as_str(), after.state.as_str()) {
        ("verified", "verified") if before.targets == after.targets => "same_target",
        ("verified", "verified") => "target_changed",
        _ => "unknown",
    };
    let mut result = comparison.result(true)?;
    let verified = Verified {
        relation: request.kind,
        correspondence: correspondence.into(),
        before,
        after,
        outcome: outcome.into(),
    };
    result
        .output
        .records
        .push(compare_record(ComparisonRow::Verification(verified)));
    Ok(result)
}

fn compare_record(row: ComparisonRow) -> Record {
    Record::Compare(Box::new(row))
}
