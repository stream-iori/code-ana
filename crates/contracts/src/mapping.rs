//! Explicit domain/protobuf mappings. Field additions are checked by the compiler.
use crate::{v1, worker};
use codeana_model as m;

impl From<&m::SourceUnit> for worker::SourceUnit {
    fn from(value: &m::SourceUnit) -> Self {
        Self {
            path: value.path.clone(),
            hash: value.hash.clone(),
            size: value.size,
            module: value.module.clone(),
            world: value.world.clone(),
            scope: value.scope.clone(),
            language: value.language.clone(),
            auxiliary: value.auxiliary,
        }
    }
}

impl From<&worker::SourceUnit> for m::SourceUnit {
    fn from(value: &worker::SourceUnit) -> Self {
        Self {
            path: value.path.clone(),
            hash: value.hash.clone(),
            size: value.size,
            module: value.module.clone(),
            world: value.world.clone(),
            scope: value.scope.clone(),
            language: value.language.clone(),
            auxiliary: value.auxiliary,
        }
    }
}

impl From<&m::Owner> for worker::Owner {
    fn from(value: &m::Owner) -> Self {
        Self {
            world: value.world.to_string(),
            producer: value.producer.clone(),
            kind: value.kind.clone(),
            id: value.id.clone(),
        }
    }
}

impl From<&worker::Owner> for m::Owner {
    fn from(value: &worker::Owner) -> Self {
        Self {
            world: value.world.clone().into(),
            producer: value.producer.clone(),
            kind: value.kind.clone(),
            id: value.id.clone(),
        }
    }
}

impl From<&m::BuildContext> for worker::BuildContext {
    fn from(value: &m::BuildContext) -> Self {
        use worker::build_context::Details as D;
        let details = match &value.details {
            m::BackendContext::Java {
                source_version,
                classpath,
                toolchain,
            } => D::Java(Box::new(worker::JavaBuildContext {
                source_version: source_version.clone(),
                classpath: classpath.clone(),
                toolchain_digest: toolchain.digest.clone(),
                java_home: toolchain.home.clone(),
                actual_java_version: toolchain.version.clone(),
                toolchain_aliases: toolchain.aliases.clone(),
                compiler_bridge: toolchain.compiler_bridge.clone(),
                adapter: toolchain.adapter.clone(),
            })),
            m::BackendContext::Go { toolchain, adapter } => D::Go(worker::GoBuildContext {
                toolchain: toolchain.clone(),
                adapter: adapter.clone(),
            }),
            m::BackendContext::Rust { toolchain, adapter } => D::Rust(worker::RustBuildContext {
                toolchain: toolchain.clone(),
                adapter: adapter.clone(),
            }),
            m::BackendContext::Python {
                python_version,
                platform,
                adapter,
                backend_commit,
            } => D::Python(worker::PythonBuildContext {
                python_version: python_version.clone(),
                platform: platform.clone(),
                adapter: adapter.clone(),
                backend_commit: backend_commit.clone(),
            }),
            m::BackendContext::TypeScript {
                compiler_version,
                upstream_commit,
                adapter,
            } => D::Typescript(worker::TypeScriptBuildContext {
                compiler_version: compiler_version.clone(),
                upstream_commit: upstream_commit.clone(),
                adapter: adapter.clone(),
            }),
        };
        Self {
            unit: value.unit.to_string(),
            source_languages: value
                .source_languages
                .iter()
                .map(|l| l.as_str().to_owned())
                .collect(),
            modules: value.modules.clone(),
            worlds: value.worlds.clone(),
            semantic_digest: value.semantic_digest.clone(),
            producer: value.producer.clone(),
            capabilities: value.capabilities.clone(),
            details: Some(details),
        }
    }
}
impl TryFrom<&worker::BuildContext> for m::BuildContext {
    type Error = m::DomainError;
    fn try_from(value: &worker::BuildContext) -> Result<Self, Self::Error> {
        use worker::build_context::Details as D;
        let invalid = || {
            m::DomainError::new(
                m::ErrorCode::WorkerLanguageMismatch,
                "invalid build context",
            )
        };
        let details = match value.details.as_ref().ok_or_else(invalid)? {
            D::Java(v) => m::BackendContext::Java {
                source_version: v.source_version.clone(),
                classpath: v.classpath.clone(),
                toolchain: m::JavaToolchainContext {
                    digest: v.toolchain_digest.clone(),
                    home: v.java_home.clone(),
                    version: v.actual_java_version.clone(),
                    aliases: v.toolchain_aliases.clone(),
                    compiler_bridge: v.compiler_bridge.clone(),
                    adapter: v.adapter.clone(),
                },
            },
            D::Go(v) => m::BackendContext::Go {
                toolchain: v.toolchain.clone(),
                adapter: v.adapter.clone(),
            },
            D::Rust(v) => m::BackendContext::Rust {
                toolchain: v.toolchain.clone(),
                adapter: v.adapter.clone(),
            },
            D::Python(v) => m::BackendContext::Python {
                python_version: v.python_version.clone(),
                platform: v.platform.clone(),
                adapter: v.adapter.clone(),
                backend_commit: v.backend_commit.clone(),
            },
            D::Typescript(v) => m::BackendContext::TypeScript {
                compiler_version: v.compiler_version.clone(),
                upstream_commit: v.upstream_commit.clone(),
                adapter: v.adapter.clone(),
            },
        };
        let context = Self {
            unit: value.unit.clone().into(),
            source_languages: value
                .source_languages
                .iter()
                .map(|s| m::SourceLanguage::lookup(s).ok_or_else(invalid))
                .collect::<Result<_, _>>()?,
            modules: value.modules.clone(),
            worlds: value.worlds.clone(),
            semantic_digest: value.semantic_digest.clone(),
            producer: value.producer.clone(),
            capabilities: value.capabilities.clone(),
            details,
        };
        crate::build_context::validate(&context)?;
        Ok(context)
    }
}

impl From<&m::BuildAdvice> for worker::BuildAdvice {
    fn from(value: &m::BuildAdvice) -> Self {
        Self {
            missing: value.missing.clone(),
            cwd: value.cwd.clone(),
            argv: value.argv.clone(),
            purpose: value.purpose.clone(),
            expected: value.expected.clone(),
            impact: value.impact.clone(),
            retry: value.retry.clone(),
            capture: value.capture.clone(),
            module: value.module.clone(),
            world: value.world.clone(),
        }
    }
}

impl From<&worker::BuildAdvice> for m::BuildAdvice {
    fn from(value: &worker::BuildAdvice) -> Self {
        Self {
            missing: value.missing.clone(),
            cwd: value.cwd.clone(),
            argv: value.argv.clone(),
            purpose: value.purpose.clone(),
            expected: value.expected.clone(),
            impact: value.impact.clone(),
            retry: value.retry.clone(),
            capture: value.capture.clone(),
            module: value.module.clone(),
            world: value.world.clone(),
        }
    }
}

impl From<&m::Evidence> for v1::Evidence {
    fn from(value: &m::Evidence) -> Self {
        Self {
            enumeration: value.enumeration,
            semantic: value.semantic,
            limits: value.limits.clone(),
            resource_usage: value.resource_usage.as_ref().map(Into::into),
            reasons: value.reasons.clone(),
            basis: value.basis.as_ref().map(|basis| v1::ReadBasis {
                source_mode: basis.source_mode.to_string(),
                capture: basis.capture.clone(),
                scope: basis.scope.clone(),
                world: basis.world.clone(),
                module: basis.module.clone(),
            }),
            stages: value
                .stages
                .iter()
                .map(|issue| v1::StageEvidence {
                    stage: issue.stage,
                    operation: issue.operation.to_string(),
                    skipped: issue.skipped,
                    enumeration: issue.enumeration,
                    semantic: issue.semantic,
                    limits: issue.limits.clone(),
                    reasons: issue.reasons.clone(),
                    next: match issue.next {
                        Some(m::QueryAction::RetryPlan) => v1::QueryAction::RetryPlan as i32,
                        Some(m::QueryAction::RefineBranch) => v1::QueryAction::RefineBranch as i32,
                        None => v1::QueryAction::Unspecified as i32,
                    },
                })
                .collect(),
        }
    }
}

impl TryFrom<&v1::Evidence> for m::Evidence {
    type Error = m::DomainError;
    fn try_from(value: &v1::Evidence) -> Result<Self, Self::Error> {
        Ok(Self {
            enumeration: value.enumeration,
            semantic: value.semantic,
            limits: value.limits.clone(),
            resource_usage: value.resource_usage.as_ref().map(Into::into),
            reasons: value.reasons.clone(),
            basis: value
                .basis
                .as_ref()
                .map(|basis| {
                    Ok::<_, m::DomainError>(m::ReadBasis {
                        source_mode: basis.source_mode.parse()?,
                        capture: basis.capture.clone(),
                        scope: basis.scope.clone(),
                        world: basis.world.clone(),
                        module: basis.module.clone(),
                    })
                })
                .transpose()?,
            stages: value
                .stages
                .iter()
                .map(|issue| {
                    Ok(m::StageEvidence {
                        stage: issue.stage,
                        operation: issue.operation.parse()?,
                        skipped: issue.skipped,
                        enumeration: issue.enumeration,
                        semantic: issue.semantic,
                        limits: issue.limits.clone(),
                        reasons: issue.reasons.clone(),
                        next: match v1::QueryAction::try_from(issue.next).map_err(|_| {
                            m::DomainError::new(
                                m::ErrorCode::InvalidArgument,
                                "invalid query continuation action",
                            )
                        })? {
                            v1::QueryAction::RetryPlan => Some(m::QueryAction::RetryPlan),
                            v1::QueryAction::RefineBranch => Some(m::QueryAction::RefineBranch),
                            v1::QueryAction::Unspecified => None,
                        },
                    })
                })
                .collect::<Result<_, m::DomainError>>()?,
        })
    }
}

impl From<&m::BatchInput> for v1::QueryBatchRequest {
    fn from(value: &m::BatchInput) -> Self {
        Self {
            project: value.project.clone(),
            revision: value.revision.clone(),
            scope: value.scope.clone(),
            world: value.world.clone(),
            module: value.module.clone(),
            deadline_seconds: value.deadline_seconds,
            max_records: value.max_records,
            max_output_bytes: value.max_output_bytes,
            request_id: value.request_id.clone(),
            compact_text: value.compact_text,
            strict: value.strict,
            branches: value
                .branches
                .iter()
                .map(|branch| v1::QueryBatchBranch {
                    name: branch.name.clone(),
                    operation: branch.operation.to_string(),
                    selector: branch.selector.clone(),
                    direction: branch.direction.to_string(),
                    unique: branch.unique,
                    before: branch.before,
                    after: branch.after,
                    owner: branch.owner,
                    relation: branch.relation.clone(),
                    algorithm: branch.algorithm.to_string(),
                    analysis_world: branch.analysis_world.to_string(),
                    source_mode: branch.source_mode.map(|mode| mode.to_string()),
                })
                .collect(),
            join: value.join.as_ref().map(|join| v1::QueryBatchJoin {
                calls: join.calls.clone(),
                call_sites: join.call_sites.clone(),
            }),
        }
    }
}

impl TryFrom<&v1::QueryBatchRequest> for m::BatchInput {
    type Error = m::DomainError;
    fn try_from(value: &v1::QueryBatchRequest) -> Result<Self, Self::Error> {
        Ok(Self {
            selector: String::new(),
            project: value.project.clone(),
            revision: value.revision.clone(),
            scope: value.scope.clone(),
            world: value.world.clone(),
            module: value.module.clone(),
            deadline_seconds: value.deadline_seconds,
            max_records: value.max_records,
            max_output_bytes: value.max_output_bytes,
            request_id: value.request_id.clone(),
            compact_text: value.compact_text,
            strict: value.strict,
            branches: value
                .branches
                .iter()
                .map(|branch| {
                    Ok(m::BatchBranch {
                        name: branch.name.clone(),
                        operation: branch.operation.parse()?,
                        selector: branch.selector.clone(),
                        direction: branch.direction.parse()?,
                        unique: branch.unique,
                        before: branch.before,
                        after: branch.after,
                        owner: branch.owner,
                        relation: branch.relation.clone(),
                        algorithm: branch.algorithm.parse()?,
                        analysis_world: branch.analysis_world.parse()?,
                        source_mode: branch.source_mode.as_deref().map(str::parse).transpose()?,
                    })
                })
                .collect::<Result<_, m::DomainError>>()?,
            join: value.join.as_ref().map(|join| m::BatchJoin {
                calls: join.calls.clone(),
                call_sites: join.call_sites.clone(),
            }),
        })
    }
}

impl From<&m::Stage> for v1::Stage {
    fn from(value: &m::Stage) -> Self {
        Self {
            operation: value.operation.to_string(),
            selector: value.selector.clone(),
            target: value.target.clone(),
            before: value.before,
            after: value.after,
            owner: value.owner,
            source_mode: value.source_mode.map(|mode| mode.to_string()),
            direction: value.direction.to_string(),
            relation: value.relation.clone(),
            unique: value.unique,
            meta: value.meta,
            instantiability: value.instantiability.to_string(),
            transitive: value.transitive,
            algorithm: value.algorithm.to_string(),
            analysis_world: value.analysis_world.to_string(),
            depth: value.depth,
            endpoint: value.endpoint.to_string(),
        }
    }
}

impl TryFrom<&v1::Stage> for m::Stage {
    type Error = m::DomainError;
    fn try_from(value: &v1::Stage) -> Result<Self, Self::Error> {
        Ok(Self {
            operation: value.operation.parse()?,
            selector: value.selector.clone(),
            target: value.target.clone(),
            before: value.before,
            after: value.after,
            owner: value.owner,
            source_mode: value.source_mode.as_deref().map(str::parse).transpose()?,
            direction: value.direction.parse()?,
            relation: value.relation.clone(),
            unique: value.unique,
            meta: value.meta,
            instantiability: value.instantiability.parse()?,
            transitive: value.transitive,
            algorithm: value.algorithm.parse()?,
            analysis_world: value.analysis_world.parse()?,
            depth: value.depth,
            endpoint: value.endpoint.parse()?,
        })
    }
}

impl From<&m::compare::Anchor> for v1::ComparisonAnchor {
    fn from(anchor: &m::compare::Anchor) -> Self {
        Self {
            path: anchor.path.clone(),
            line: anchor.line,
            column: anchor.column,
            world: anchor.world.clone(),
            module: anchor.module.clone(),
        }
    }
}

impl From<&v1::ComparisonAnchor> for m::compare::Anchor {
    fn from(anchor: &v1::ComparisonAnchor) -> Self {
        Self {
            path: anchor.path.clone(),
            line: anchor.line,
            column: anchor.column,
            world: anchor.world.clone(),
            module: anchor.module.clone(),
        }
    }
}

impl From<&m::compare::Options> for v1::ComparisonOptions {
    fn from(options: &m::compare::Options) -> Self {
        Self {
            patch: options.patch,
            verify_ref: options.verify_ref.clone(),
            verification: options.verify.as_ref().map(|verify| v1::Verification {
                kind: verify.kind.as_str().into(),
                before: verify.before.as_ref().map(Into::into),
                after: verify.after.as_ref().map(Into::into),
            }),
        }
    }
}

impl TryFrom<&v1::ComparisonOptions> for m::compare::Options {
    type Error = m::DomainError;
    fn try_from(options: &v1::ComparisonOptions) -> Result<Self, Self::Error> {
        let verify = options
            .verification
            .as_ref()
            .map(|verify| {
                let kind = match verify.kind.as_str() {
                    "" | "call" => m::compare::BindingKind::Call,
                    "reference" => m::compare::BindingKind::Reference,
                    _ => {
                        return Err(m::DomainError::new(
                            m::ErrorCode::InvalidArgument,
                            "invalid comparison binding kind",
                        ));
                    }
                };
                Ok(m::compare::Verification {
                    kind,
                    before: verify.before.as_ref().map(Into::into),
                    after: verify.after.as_ref().map(Into::into),
                })
            })
            .transpose()?;
        Ok(Self {
            patch: options.patch,
            verify_ref: options.verify_ref.clone(),
            verify,
        })
    }
}

impl From<&m::TaskInput> for v1::TaskRequest {
    fn from(value: &m::TaskInput) -> Self {
        use v1::task_request::Command;
        let command = match value.command.operation {
            m::Operation::Unspecified => None,
            m::Operation::Index => Some(Command::Index(value.into())),
            m::Operation::Compare => Some(Command::Compare(value.into())),
            m::Operation::Doctor => Some(Command::Doctor(value.into())),
            m::Operation::Report => Some(Command::Report(value.into())),
            m::Operation::Gc => Some(Command::Gc(value.into())),
            m::Operation::Recover => Some(Command::Recover(value.into())),
            m::Operation::Resolve => Some(Command::Resolve(value.into())),
            m::Operation::SearchCode => Some(Command::SearchCode(value.into())),
            m::Operation::SearchComments => Some(Command::SearchComments(value.into())),
            m::Operation::Structure => Some(Command::Structure(value.into())),
            m::Operation::Calls => Some(Command::Calls(value.into())),
            m::Operation::CallSites => Some(Command::CallSites(value.into())),
            m::Operation::References => Some(Command::References(value.into())),
            m::Operation::Source => Some(Command::Source(value.into())),
            m::Operation::Annotations => Some(Command::Annotations(value.into())),
            m::Operation::TypeRelations => Some(Command::TypeRelations(value.into())),
            m::Operation::CallableRelations => Some(Command::CallableRelations(value.into())),
            m::Operation::RuntimeImplementations => {
                Some(Command::RuntimeImplementations(value.into()))
            }
            m::Operation::Dispatch => Some(Command::Dispatch(value.into())),
            m::Operation::Trace => Some(Command::Trace(value.into())),
            m::Operation::Overview => Some(Command::Overview(value.into())),
            m::Operation::SearchText => Some(Command::SearchText(value.into())),
            m::Operation::Pipeline => Some(Command::Pipeline(value.into())),
        };
        Self {
            command,
            request_id: value.request_id.to_string(),
            project: value.project.clone(),
            strict: value.strict,
            background: value.background,
            max_records: value.command.max_records,
            max_output_bytes: value.command.max_output_bytes,
            deadline_seconds: value.deadline_seconds,
            output_format: value.delivery.format.map(|v| v.to_string()),
            query_view: match value.delivery.view {
                m::QueryView::Ordinary => "",
                m::QueryView::Ids => "ids",
                m::QueryView::Count => "count",
                m::QueryView::Debug => "debug",
            }
            .into(),
            detail: value.delivery.detail,
            explicit_options: value.delivery.supplied.clone(),
            project_explicit: value.delivery.project_explicit,
            revision: value.revision.clone(),
            cursor: value.cursor.clone(),
        }
    }
}
impl TryFrom<&v1::TaskRequest> for m::TaskInput {
    type Error = m::DomainError;
    fn try_from(value: &v1::TaskRequest) -> Result<Self, Self::Error> {
        use v1::task_request::Command;
        let (operation, mut payload): (_, Self) = match value.command.as_ref().ok_or_else(|| {
            m::DomainError::new(m::ErrorCode::UnsupportedOperation, "missing command")
        })? {
            Command::Index(payload) => (m::Operation::Index, payload.try_into()?),
            Command::Compare(payload) => (m::Operation::Compare, payload.try_into()?),
            Command::Doctor(payload) => (m::Operation::Doctor, payload.try_into()?),
            Command::Report(payload) => (m::Operation::Report, payload.try_into()?),
            Command::Gc(payload) => (m::Operation::Gc, payload.try_into()?),
            Command::Recover(payload) => (m::Operation::Recover, payload.try_into()?),
            Command::Resolve(payload) => (m::Operation::Resolve, payload.try_into()?),
            Command::SearchCode(payload) => (m::Operation::SearchCode, payload.try_into()?),
            Command::SearchComments(payload) => (m::Operation::SearchComments, payload.try_into()?),
            Command::Structure(payload) => (m::Operation::Structure, payload.try_into()?),
            Command::Calls(payload) => (m::Operation::Calls, payload.try_into()?),
            Command::CallSites(payload) => (m::Operation::CallSites, payload.try_into()?),
            Command::References(payload) => (m::Operation::References, payload.try_into()?),
            Command::Source(payload) => (m::Operation::Source, payload.try_into()?),
            Command::Annotations(payload) => (m::Operation::Annotations, payload.try_into()?),
            Command::TypeRelations(payload) => (m::Operation::TypeRelations, payload.try_into()?),
            Command::CallableRelations(payload) => {
                (m::Operation::CallableRelations, payload.try_into()?)
            }
            Command::RuntimeImplementations(payload) => {
                (m::Operation::RuntimeImplementations, payload.try_into()?)
            }
            Command::Dispatch(payload) => (m::Operation::Dispatch, payload.try_into()?),
            Command::Trace(payload) => (m::Operation::Trace, payload.try_into()?),
            Command::Overview(payload) => (m::Operation::Overview, payload.try_into()?),
            Command::SearchText(payload) => (m::Operation::SearchText, payload.try_into()?),
            Command::Pipeline(payload) => (m::Operation::Pipeline, payload.try_into()?),
        };
        payload.command.operation = operation;
        Ok(Self {
            request_id: value.request_id.clone().into(),
            project: value.project.clone(),
            strict: value.strict,
            background: value.background,
            deadline_seconds: value.deadline_seconds,
            delivery: m::DeliveryOptions {
                format: value.output_format.as_deref().map(str::parse).transpose()?,
                view: match value.query_view.as_str() {
                    "" => m::QueryView::Ordinary,
                    "count" => m::QueryView::Count,
                    "ids" => m::QueryView::Ids,
                    "debug" => m::QueryView::Debug,
                    _ => {
                        return Err(m::DomainError::new(
                            m::ErrorCode::InvalidArgument,
                            "query view",
                        ));
                    }
                },
                detail: value.detail,
                supplied: value.explicit_options.clone(),
                project_explicit: value.project_explicit,
            },
            revision: value.revision.clone(),
            cursor: value.cursor.clone(),
            command: codeana_model::OperationArgs {
                max_records: value.max_records,
                max_output_bytes: value.max_output_bytes,
                ..payload.command
            },
            ..payload
        })
    }
}
impl From<&m::TaskInput> for v1::IndexCommand {
    fn from(value: &m::TaskInput) -> Self {
        Self {
            full: value.full,
            resume: value.resume,
            activate: value.activate,
            expected_revision: value.expected_revision.clone(),
            source_version: value.overrides.source_version.clone(),
            toolchain: value.overrides.toolchain.clone(),
            suggestions: value.overrides.suggestions,
        }
    }
}
impl TryFrom<&v1::IndexCommand> for m::TaskInput {
    type Error = m::DomainError;
    fn try_from(value: &v1::IndexCommand) -> Result<Self, Self::Error> {
        Ok(Self {
            full: value.full,
            resume: value.resume,
            activate: value.activate,
            expected_revision: value.expected_revision.clone(),
            overrides: codeana_model::BuildOverrides {
                source_version: value.source_version.clone(),
                toolchain: value.toolchain.clone(),
                suggestions: value.suggestions,
            },
            ..Default::default()
        })
    }
}
impl From<&m::TaskInput> for v1::CompareCommand {
    fn from(value: &m::TaskInput) -> Self {
        Self {
            base: value.base.clone(),
            target: value.command.target.clone(),
            paths: value.command.paths.clone(),
            comparison: value.comparison.as_ref().map(Into::into),
        }
    }
}
impl TryFrom<&v1::CompareCommand> for m::TaskInput {
    type Error = m::DomainError;
    fn try_from(value: &v1::CompareCommand) -> Result<Self, Self::Error> {
        Ok(Self {
            base: value.base.clone(),
            comparison: value
                .comparison
                .as_ref()
                .map(TryInto::try_into)
                .transpose()?,
            command: codeana_model::OperationArgs {
                target: value.target.clone(),
                paths: value.paths.clone(),
                ..Default::default()
            },
            ..Default::default()
        })
    }
}
impl From<&m::TaskInput> for v1::ReportCommand {
    fn from(value: &m::TaskInput) -> Self {
        Self {
            selector: value.command.selector.clone(),
            base: value.base.clone(),
        }
    }
}
impl TryFrom<&v1::ReportCommand> for m::TaskInput {
    type Error = m::DomainError;
    fn try_from(value: &v1::ReportCommand) -> Result<Self, Self::Error> {
        Ok(Self {
            base: value.base.clone(),
            command: codeana_model::OperationArgs {
                selector: value.selector.clone(),
                ..Default::default()
            },
            ..Default::default()
        })
    }
}
impl From<&m::TaskInput> for v1::MaintenanceCommand {
    fn from(value: &m::TaskInput) -> Self {
        Self {
            execute: value.execute,
        }
    }
}
impl TryFrom<&v1::MaintenanceCommand> for m::TaskInput {
    type Error = m::DomainError;
    fn try_from(value: &v1::MaintenanceCommand) -> Result<Self, Self::Error> {
        Ok(Self {
            execute: value.execute,
            ..Default::default()
        })
    }
}
impl From<&m::TaskInput> for v1::DoctorCommand {
    fn from(value: &m::TaskInput) -> Self {
        Self {
            verify_inventory: value.command.verify_inventory,
            verify_content: value.command.verify_content,
            source_version: value.overrides.source_version.clone(),
            toolchain: value.overrides.toolchain.clone(),
            suggestions: value.overrides.suggestions,
        }
    }
}
impl TryFrom<&v1::DoctorCommand> for m::TaskInput {
    type Error = m::DomainError;
    fn try_from(value: &v1::DoctorCommand) -> Result<Self, Self::Error> {
        Ok(Self {
            command: m::OperationArgs {
                verify_inventory: value.verify_inventory,
                verify_content: value.verify_content,
                ..Default::default()
            },
            overrides: m::BuildOverrides {
                source_version: value.source_version.clone(),
                toolchain: value.toolchain.clone(),
                suggestions: value.suggestions,
            },
            ..Default::default()
        })
    }
}
impl From<&m::TaskInput> for v1::ReadCommand {
    fn from(value: &m::TaskInput) -> Self {
        Self {
            selector: value.command.selector.clone(),
            scope: value.command.scope.clone(),
            world: value.command.world.clone(),
            module: value.command.module.clone(),
            direction: value.command.direction.to_string(),
            relation: value.command.relation.clone(),
            unique: value.command.unique,
            target: value.command.target.clone(),
            name: value.command.name.clone(),
            stages: value.command.stages.iter().map(Into::into).collect(),
            depth: value.command.depth,
            signature: value.command.signature.clone(),
            package: value.command.package.clone(),
            package_prefix: value.command.package_prefix.clone(),
            paths: value.command.paths.clone(),
            entity_kind: value.command.entity_kind.clone(),
            annotation: value.command.annotation.clone(),
            visibility: value.command.visibility.clone(),
            synthetic: value.command.synthetic,
            text_regex: value.command.text_regex,
            text_ignore_case: value.command.text_ignore_case,
            text_context: value.command.text_context,
            overview_section: value.command.overview_section.clone(),
            overview_depth: value.command.overview_depth,
            meta: value.command.meta,
            instantiability: value.command.instantiability.to_string(),
            transitive: value.command.transitive,
            algorithm: value.command.algorithm.to_string(),
            analysis_world: value.command.analysis_world.to_string(),
            search_in: value.command.search_in.to_string(),
            before: value.command.before,
            after: value.command.after,
            owner: value.command.owner,
            source_mode: value.command.source_mode.map(|mode| mode.to_string()),
            worktree_source: value
                .worktree_source
                .as_ref()
                .map(|source| v1::WorktreeSource {
                    path: source.path.clone(),
                    start_line: source.start_line,
                    end_line: source.end_line,
                }),
        }
    }
}
impl TryFrom<&v1::ReadCommand> for m::TaskInput {
    type Error = m::DomainError;
    fn try_from(value: &v1::ReadCommand) -> Result<Self, Self::Error> {
        Ok(Self {
            worktree_source: value
                .worktree_source
                .as_ref()
                .map(|source| m::WorktreeSource {
                    path: source.path.clone(),
                    start_line: source.start_line,
                    end_line: source.end_line,
                }),
            command: codeana_model::OperationArgs {
                selector: value.selector.clone(),
                scope: value.scope.clone(),
                world: value.world.clone(),
                module: value.module.clone(),
                direction: value.direction.parse()?,
                relation: value.relation.clone(),
                unique: value.unique,
                target: value.target.clone(),
                name: value.name.clone(),
                stages: value
                    .stages
                    .iter()
                    .map(TryInto::try_into)
                    .collect::<Result<_, _>>()?,
                depth: value.depth,
                signature: value.signature.clone(),
                package: value.package.clone(),
                package_prefix: value.package_prefix.clone(),
                paths: value.paths.clone(),
                entity_kind: value.entity_kind.clone(),
                annotation: value.annotation.clone(),
                visibility: value.visibility.clone(),
                synthetic: value.synthetic,
                text_regex: value.text_regex,
                text_ignore_case: value.text_ignore_case,
                text_context: value.text_context,
                overview_section: value.overview_section.clone(),
                overview_depth: value.overview_depth,
                meta: value.meta,
                instantiability: value.instantiability.parse()?,
                transitive: value.transitive,
                algorithm: value.algorithm.parse()?,
                analysis_world: value.analysis_world.parse()?,
                search_in: if value.search_in.is_empty() {
                    m::SearchIn::Names
                } else {
                    value.search_in.parse()?
                },
                before: value.before,
                after: value.after,
                owner: value.owner,
                source_mode: value.source_mode.as_deref().map(str::parse).transpose()?,
                ..Default::default()
            },
            ..Default::default()
        })
    }
}
impl From<&m::Manifest> for worker::Manifest {
    fn from(value: &m::Manifest) -> Self {
        Self {
            files: value.files.iter().map(Into::into).collect(),
        }
    }
}

impl From<&worker::Manifest> for m::Manifest {
    fn from(value: &worker::Manifest) -> Self {
        Self {
            files: value.files.iter().map(Into::into).collect(),
        }
    }
}

impl From<&m::ResourceUsage> for v1::ResourceUsage {
    fn from(v: &m::ResourceUsage) -> Self {
        Self {
            limits: Some(v1::ResourceLimits {
                max_work: v.limits.max_work,
                max_payload_bytes: v.limits.max_payload_bytes,
            }),
            work: v.work,
            payload_bytes: v.payload_bytes,
            exhausted: v.exhausted.as_ref().map(|e| v1::ResourceLimit {
                resource: e.resource.clone(),
                limit: e.limit,
                used: e.used,
                requested: e.requested,
            }),
        }
    }
}
impl From<&v1::ResourceUsage> for m::ResourceUsage {
    fn from(v: &v1::ResourceUsage) -> Self {
        Self {
            limits: v
                .limits
                .as_ref()
                .map(|l| m::ResourceLimits {
                    max_work: l.max_work,
                    max_payload_bytes: l.max_payload_bytes,
                })
                .unwrap_or_default(),
            work: v.work,
            payload_bytes: v.payload_bytes,
            exhausted: v.exhausted.as_ref().map(|e| m::ResourceLimit {
                resource: e.resource.clone(),
                limit: e.limit,
                used: e.used,
                requested: e.requested,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_wire_choices_are_rejected_before_dispatch() {
        let wire = v1::TaskRequest {
            command: None,
            ..Default::default()
        };
        assert_eq!(
            m::TaskInput::try_from(&wire).unwrap_err().code,
            m::ErrorCode::UnsupportedOperation
        );
        let wire = v1::TaskRequest {
            command: Some(v1::task_request::Command::Pipeline(v1::ReadCommand {
                stages: vec![v1::Stage {
                    operation: "calls".into(),
                    direction: "sideways".into(),
                    ..Default::default()
                }],
                ..Default::default()
            })),
            ..Default::default()
        };
        assert_eq!(
            m::TaskInput::try_from(&wire).unwrap_err().code,
            m::ErrorCode::InvalidDirection
        );
    }
    #[test]
    fn delivery_presence_and_terminal_dimensions_survive_the_wire() {
        let request = m::TaskInput {
            delivery: m::DeliveryOptions {
                view: Default::default(),
                format: Some(m::OutputFormat::Json),
                detail: Some(false),
                supplied: vec!["format".into()],
                project_explicit: true,
            },
            command: codeana_model::OperationArgs {
                operation: m::Operation::SearchCode,
                ..Default::default()
            },
            ..Default::default()
        };
        let wire = v1::TaskRequest::from(&request);
        let restored = m::TaskInput::try_from(&wire).unwrap();
        assert_eq!(restored.delivery, request.delivery);
        for view in [m::QueryView::Count, m::QueryView::Ids, m::QueryView::Debug] {
            let mut query = request.clone();
            query.delivery.view = view;
            let encoded = v1::TaskRequest::from(&query);
            assert_eq!(
                m::TaskInput::try_from(&encoded).unwrap().delivery.view,
                view
            );
        }
        let mut invalid = wire;
        invalid.query_view = "unsupported".into();
        assert_eq!(
            m::TaskInput::try_from(&invalid).unwrap_err().code,
            m::ErrorCode::InvalidArgument
        );
        let absent = m::TaskInput::try_from(&v1::TaskRequest {
            command: Some(v1::task_request::Command::SearchCode(Default::default())),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(absent.delivery.format, None);
        let mut result = m::TaskResult::success(m::Output {
            evidence: m::Evidence::complete(),
            ..Default::default()
        });
        result.publication = m::PublicationState::Unchanged;
        result.manifest = Some("capture-digest".into());
        result.gate = m::GateState::Unknown;
        result.report = m::ReportState::Unknown;
        result.output.delivery.state = m::DeliveryState::Partial;
        result.output.delivery.strict_rejected = true;
        result.output.delivery.projection_version = m::PUBLIC_PROJECTION_VERSION;
        result.output.delivery.context.format = m::OutputFormat::Json;
        result.output.delivery.context.stale = true;
        let restored = crate::task_result(&crate::terminal(&result)).unwrap();
        assert_eq!(restored.output.delivery, result.output.delivery);
        assert_eq!(restored.publication, result.publication);
        assert_eq!(restored.manifest, result.manifest);
        assert_eq!(restored.gate, result.gate);

        let error = m::DomainError::revision_changed("old-revision", "new-revision");
        let mut rejection = m::TaskResult::failure(error.code.as_str(), error.to_string(), 1);
        rejection.revision_change = error.revision_change.map(|change| *change);
        let restored = crate::task_result(&crate::terminal(&rejection)).unwrap();
        assert_eq!(restored.code, m::ErrorCode::RevisionChanged);
        assert_eq!(restored.revision_change, rejection.revision_change);
    }
    #[test]
    fn query_basis_and_continuations_round_trip_without_guessing() {
        let evidence = m::Evidence {
            basis: Some(m::ReadBasis {
                source_mode: m::SourceMode::Worktree,
                capture: "capture".into(),
                scope: "MAIN".into(),
                world: "world".into(),
                module: "module".into(),
            }),
            stages: [
                None,
                Some(m::QueryAction::RetryPlan),
                Some(m::QueryAction::RefineBranch),
            ]
            .into_iter()
            .map(|next| m::StageEvidence {
                stage: 1,
                operation: m::Operation::Trace,
                skipped: false,
                enumeration: false,
                semantic: true,
                limits: vec!["depth".into()],
                reasons: Vec::new(),
                next,
            })
            .collect(),
            ..m::Evidence::complete()
        };
        let mut encoded = v1::Evidence::from(&evidence);
        assert_eq!(m::Evidence::try_from(&encoded).unwrap(), evidence);
        encoded.stages[0].next = 100;
        assert_eq!(
            m::Evidence::try_from(&encoded).unwrap_err().code,
            m::ErrorCode::InvalidArgument
        );
        encoded.basis.as_mut().unwrap().source_mode = "unchecked".into();
        assert_eq!(
            m::Evidence::try_from(&encoded).unwrap_err().code,
            m::ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn context_wrapping_preserves_cancellation_identity() {
        use anyhow::Context;
        let error = Err::<(), _>(m::DomainError::new(
            m::ErrorCode::Cancelled,
            "original cause",
        ))
        .context("reading captured source")
        .unwrap_err();
        let restored = crate::read_error(error);
        assert_eq!(restored.code, m::ErrorCode::Cancelled);
        assert!(restored.context.contains("original cause"));
    }
}
