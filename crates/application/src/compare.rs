//! Compare two pinned Git trees and, when possible, attach evidence from the sole active graph.
mod binding;
mod historical;
mod live;
mod source;
mod syntax;
pub(super) mod text;

use super::*;
use crate::worker_service::WorkerService;
use codeana_config::git::{Repo, is_oid};
use codeana_model::compare::{Anchor, Command, Verification};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Endpoint {
    Before,
    After,
}
impl Endpoint {
    const ALL: [Self; 2] = [Self::Before, Self::After];
}

#[derive(Clone, Serialize)]
struct Commits {
    before: String,
    after: String,
}
impl Commits {
    fn at(&self, endpoint: Endpoint) -> &str {
        match endpoint {
            Endpoint::Before => &self.before,
            Endpoint::After => &self.after,
        }
    }
}

struct Page {
    commits: Commits,
    offset: usize,
    patch: bool,
    previous_revision: Option<String>,
    project: String,
    compact: bool,
}
impl Page {
    fn open(
        repo: &Repo,
        cmd: &Command,
        req: &Request,
        project: String,
        check: &dyn Fn() -> bool,
    ) -> Result<Self> {
        let compact = req.delivery.format() == OutputFormat::CompactText;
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
            *kind
                == if compact {
                    codeana_model::compare::COMPACT_CURSOR
                } else {
                    "compare1"
                }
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
        })
    }

    fn next(&self, offset: usize, graph: &live::Graph) -> String {
        format!(
            "{}:{}:{}:{}:{offset}:{}:{}",
            if self.compact {
                codeana_model::compare::COMPACT_CURSOR
            } else {
                "compare1"
            },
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

#[derive(Serialize)]
struct Summary<'a> {
    kind: &'static str,
    commits: &'a Commits,
    file_count: usize,
    git_root: &'a Path,
    graph: &'a live::Graph,
    #[serde(skip_serializing_if = "Option::is_none")]
    follow_up: Option<&'static str>,
}

#[derive(Serialize)]
struct FileRecord<'a> {
    kind: &'static str,
    #[serde(flatten)]
    file: &'a source::FileChange,
    git_diff: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    patch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    patch_state: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    declarations: Option<codeana_syntax::Delta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    current: Option<live::Observations>,
    #[serde(skip_serializing_if = "Option::is_none")]
    evidence_limit: Option<&'static str>,
}

#[derive(Serialize)]
struct Verified {
    kind: &'static str,
    relation: codeana_model::compare::BindingKind,
    correspondence: &'static str,
    before: binding::Check,
    after: binding::Check,
    outcome: &'static str,
}

impl Comparison {
    fn open(
        root: &Path,
        cmd: &Command,
        req: &Request,
        project: String,
        graph_read: Option<(&Store, &ResourceBudget)>,
        cancel: &CancellationToken,
    ) -> Result<(Self, Option<live::Live>)> {
        let check = || cancel.is_cancelled();
        let repo = Repo::open(root, &check).context("GIT_PROJECT_REQUIRED")?;
        let page = Page::open(&repo, cmd, req, project.clone(), &check)?;
        let mut changes = source::changes(&repo, &page.commits, &check)?;
        if let Some(path) = req.paths.first() {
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
        let (graph, live) = live::pin(graph_read, &project, &page, cancel);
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
        let summary = Summary {
            kind: "comparison",
            commits: &self.page.commits,
            file_count: self.changes.len(),
            git_root: self.repo.root(),
            graph: &self.graph,
            follow_up,
        };
        let summary = if self.page.compact {
            text::summary(&summary, &self.repo.git_path(""), verification)?
        } else {
            Record::display(&summary)?
        };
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
        req: &Request,
        live: Option<live::Live>,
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
        let mut result = self.result(false)?;
        let mut end = self.page.offset;
        for (index, file) in files.iter().take(max).enumerate() {
            ensure!(
                !cancel.is_cancelled(),
                DomainError::new(ErrorCode::Cancelled, "")
            );
            let check = || cancel.is_cancelled();
            let mut record = FileRecord {
                kind: "file",
                file,
                git_diff: source::patch_arguments(&self.repo, &self.page.commits, file),
                patch: None,
                patch_state: None,
                declarations: Some(syntax::delta(&self.repo, file, &check)),
                current: None,
                evidence_limit: None,
            };
            if self.page.patch {
                match source::patch(&self.repo, &record.git_diff, &check) {
                    Ok(patch) => {
                        record.patch = Some(patch);
                        record.patch_state = Some("included");
                    }
                    Err(_) => record.patch_state = Some("use_git_diff"),
                }
            }
            if let Some(observations) = &mut observations {
                match observations.get_mut(index) {
                    Some((Ok(observed), exhausted)) => {
                        record.current = observed.take();
                        if *exhausted {
                            record.evidence_limit = Some("computation_limit");
                        }
                    }
                    Some((Err(_), true)) => record.evidence_limit = Some("computation_limit"),
                    None if self.graph_budget_exhausted() => {
                        record.evidence_limit = Some("computation_limit");
                    }
                    _ => record.evidence_limit = Some("graph_observation_unavailable"),
                }
            }
            let admit =
                |result: &mut TaskResult, record: &FileRecord, omitted: &[&str]| -> Result<bool> {
                    result.output.records.push(if self.page.compact {
                        text::file(record, omitted)?
                    } else {
                        Record::display(record)?
                    });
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
                    record.patch_state = Some("use_git_diff");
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
                }
                record.patch_state = self.page.patch.then_some("use_git_diff");
                if !self.page.compact {
                    record.evidence_limit = Some("response_byte_limit");
                }
                ensure!(
                    admit(&mut result, &record, &omitted)?,
                    DomainError::new(
                        ErrorCode::RecordExceedsOutputBudget,
                        "raise --max-output-bytes"
                    )
                );
            }
            end += 1;
        }
        self.set_page(&mut result, end);
        ensure!(
            !cancel.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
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

fn max_records(req: &Request) -> usize {
    if req.max_records == 0 {
        DEFAULT_MAX_RECORDS as usize
    } else {
        req.max_records as usize
    }
}
fn byte_limit(req: &Request) -> usize {
    if req.max_output_bytes == 0 {
        DEFAULT_MAX_OUTPUT_BYTES as usize
    } else {
        req.max_output_bytes as usize
    }
}

pub fn source_only(root: &Path, req: &Request, cancel: &CancellationToken) -> Result<TaskResult> {
    let command = validate(req)?;
    let project = codeana_config::identity(root).0;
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
    comparison.render_files(req, None, cancel)
}

pub(super) fn validate(req: &Request) -> Result<Command> {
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
    pub req: Request,
    pub command: Command,
    pub store: Store,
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
            req,
            command,
            store,
            workers,
            limits,
            cancel,
            deadline,
        } = self;
        let token = cancel.clone();
        let open_request = req.clone();
        let verify = command.options.verify.clone();
        let home = store.home.clone();
        let budget = ResourceBudget::new(limits);
        let (comparison, live) = tokio::task::spawn_blocking(move || {
            Comparison::open(
                &root,
                &command,
                &open_request,
                project,
                Some((&store, &budget)),
                &token,
            )
        })
        .await??;
        let Some(verify) = verify.as_ref() else {
            let token = cancel.clone();
            return tokio::task::spawn_blocking(move || {
                comparison.render_files(&req, live, &token)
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
    let outcome = match (before.state, after.state) {
        ("verified", "verified") if before.targets == after.targets => "same_target",
        ("verified", "verified") => "target_changed",
        _ => "unknown",
    };
    let mut result = comparison.result(true)?;
    let verified = Verified {
        kind: "verification",
        relation: request.kind,
        correspondence,
        before,
        after,
        outcome,
    };
    result.output.records.push(if comparison.page.compact {
        text::verification(&verified)?
    } else {
        Record::display(&verified)?
    });
    Ok(result)
}
