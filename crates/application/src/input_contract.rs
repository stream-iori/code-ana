//! Public application input contract, shared by CLI help and task admission.
use anyhow::{Result, ensure};
use codeana_model::{
    Direction, DomainError, ErrorCode, Operation, OutputFormat, TaskInput, safe_path,
};

pub fn input_fields(operation: Operation) -> Option<Vec<&'static str>> {
    let mut fields = if let Some(fields) = codeana_query::input_contract::input_fields(operation) {
        fields
    } else {
        match operation {
            Operation::Index => vec![
                "prepare",
                "full",
                "resume",
                "activate",
                "source_version",
                "toolchain",
                "suggestions",
                "expected_revision",
            ],
            Operation::Compare => {
                return Some(vec![
                    "base",
                    "target",
                    "patch",
                    "verify",
                    "verify_ref",
                    "paths",
                    "revision",
                    "cursor",
                    "deadline_seconds",
                    "request_id",
                    "max_records",
                    "max_output_bytes",
                    "format",
                    "detail",
                    "export",
                ]);
            }
            Operation::Doctor => {
                return Some(vec![
                    "verify_inventory",
                    "verify_content",
                    "deadline_seconds",
                    "source_version",
                    "toolchain",
                    "suggestions",
                    "max_output_bytes",
                    "format",
                    "detail",
                    "export",
                ]);
            }
            Operation::Report => vec!["selector", "base"],
            Operation::Gc | Operation::Recover => vec!["execute"],
            _ => return None,
        }
    };
    fields.extend_from_slice(&[
        "strict",
        "background",
        "deadline_seconds",
        "request_id",
        "max_records",
        "max_output_bytes",
        "format",
        "detail",
        "export",
    ]);
    if codeana_query::input_contract::input_fields(operation).is_some() {
        fields.extend(["cursor", "debug"]);
        if matches!(
            operation,
            Operation::SearchCode
                | Operation::Resolve
                | Operation::Structure
                | Operation::CallSites
        ) {
            fields.push("ids");
        }
        if !matches!(
            operation,
            Operation::Overview | Operation::Source | Operation::Pipeline | Operation::SearchText
        ) {
            fields.push("count");
        }
    }
    if operation == Operation::Source {
        fields.extend(["paths", "lines"]);
    }
    Some(fields)
}
pub(crate) fn validate(request: &TaskInput) -> Result<()> {
    use codeana_query::input_contract::{depth_requires_transitive, overview_sections_for};

    let fields = input_fields(request.command.operation).ok_or_else(|| {
        DomainError::new(
            ErrorCode::UnsupportedOperation,
            request.command.operation.to_string(),
        )
    })?;
    ensure!(
        !request.resume || (request.full && !request.activate),
        DomainError::new(
            ErrorCode::InvalidArgument,
            "index resume requires a full build and excludes activation"
        )
    );
    use codeana_model::QueryView;
    let compatible = match request.delivery.view {
        QueryView::Ordinary => true,
        QueryView::Ids => fields.contains(&"ids") && !request.delivery.detail(),
        QueryView::Count => fields.contains(&"count") && !request.delivery.detail(),
        QueryView::Debug => fields.contains(&"debug") && request.delivery.detail(),
    };
    ensure!(
        compatible
            && (request.delivery.view == QueryView::Ordinary
                || (!request.background && request.cursor.is_empty())),
        DomainError::new(ErrorCode::InvalidArgument, "incompatible delivery view")
    );
    for field in &request.delivery.supplied {
        ensure!(
            fields.contains(&field.as_str()) || matches!(field.as_str(), "project" | "home"),
            DomainError::new(
                ErrorCode::InvalidArgument,
                format!("{} does not accept {field}", request.command.operation)
            )
        );
    }
    for (present, field) in [
        (!request.command.selector.is_empty(), "selector"),
        (request.command.source_mode.is_some(), "source_mode"),
        (request.command.owner, "owner"),
        (request.command.before.is_some(), "before"),
        (request.command.after.is_some(), "after"),
        (request.full, "full"),
        (request.resume, "resume"),
        (request.activate, "activate"),
        (
            request.comparison.as_ref().is_some_and(|c| c.patch),
            "patch",
        ),
        (
            request
                .comparison
                .as_ref()
                .is_some_and(|c| c.verify.is_some()),
            "verify",
        ),
        (request.command.verify_inventory, "verify_inventory"),
        (request.command.verify_content, "verify_content"),
        (request.execute, "execute"),
        (!request.base.is_empty(), "base"),
        (!request.command.target.is_empty(), "target"),
        (!request.revision.is_empty(), "revision"),
        (!request.command.world.is_empty(), "world"),
        (!request.command.module.is_empty(), "module"),
        (
            !request.command.scope.is_empty() && request.command.scope != "ALL",
            "scope",
        ),
        (!request.command.paths.is_empty(), "paths"),
        (!request.command.package.is_empty(), "package"),
        (!request.command.package_prefix.is_empty(), "package_prefix"),
        (!request.command.signature.is_empty(), "signature"),
        (!request.command.entity_kind.is_empty(), "entity_kind"),
        (!request.command.annotation.is_empty(), "annotation"),
        (!request.command.visibility.is_empty(), "visibility"),
        (request.command.synthetic.is_some(), "synthetic"),
        (request.overrides.source_version.is_some(), "source_version"),
        (request.overrides.toolchain.is_some(), "toolchain"),
        (request.overrides.suggestions.is_some(), "suggestions"),
        (!request.expected_revision.is_empty(), "expected_revision"),
    ] {
        ensure!(
            !present || fields.contains(&field),
            DomainError::new(
                ErrorCode::InvalidArgument,
                format!("{} does not accept {field}", request.command.operation)
            )
        );
    }
    let supplied = |field: &str| request.delivery.supplied.iter().any(|id| id == field);
    if let Some(source) = &request.worktree_source {
        ensure!(
            request.command.operation == Operation::Source
                && request.command.selector.is_empty()
                && request.command.paths.is_empty()
                && request.command.source_mode.is_none()
                && !request.command.owner
                && request.command.before.is_none()
                && request.command.after.is_none()
                && request.revision.is_empty()
                && request.command.world.is_empty()
                && request.command.module.is_empty()
                && (request.command.scope.is_empty() || request.command.scope == "ALL")
                && !request.command.unique
                && !request.background
                && ![
                    "source_mode",
                    "revision",
                    "scope",
                    "world",
                    "module",
                    "unique",
                    "background"
                ]
                .into_iter()
                .any(supplied),
            DomainError::new(
                ErrorCode::InvalidArgument,
                "source --path --lines uses a foreground worktree file without a selector, source mode, or graph options"
            )
        );
        ensure!(
            safe_path(&source.path),
            DomainError::new(ErrorCode::UnsafePath, "")
        );
        ensure!(
            source.start_line > 0 && source.start_line <= source.end_line,
            DomainError::new(
                ErrorCode::SourceRangeInvalid,
                "use --lines START:END with 1 <= START <= END"
            )
        );
    } else if request.command.operation == Operation::Source {
        ensure!(
            request.command.paths.is_empty() && !supplied("lines") && !supplied("paths"),
            DomainError::new(
                ErrorCode::InvalidArgument,
                "source --path and --lines are required together"
            )
        );
    }
    if request.command.operation == Operation::Overview {
        for (field, present) in [
            ("package", !request.command.package.is_empty()),
            ("package_prefix", !request.command.package_prefix.is_empty()),
            ("package_depth", request.command.overview_depth > 0),
            (
                "direction",
                matches!(
                    request.command.direction,
                    Direction::Incoming | Direction::Both
                ),
            ),
            ("relation", !request.command.relation.is_empty()),
        ] {
            let sections = overview_sections_for(field).expect("overview mode field");
            ensure!(
                !(present || supplied(field))
                    || sections.contains(&request.command.overview_section.as_str()),
                DomainError::new(
                    ErrorCode::InvalidArgument,
                    format!(
                        "overview --{} requires --section {}",
                        field.replace('_', "-"),
                        sections.join("|")
                    )
                )
            );
        }
    }
    ensure!(
        !(supplied("depth") && depth_requires_transitive(request.command.operation))
            || request.command.transitive,
        DomainError::new(ErrorCode::InvalidArgument, "--depth requires --transitive")
    );
    ensure!(
        !request.background || request.cursor.is_empty(),
        DomainError::new(
            ErrorCode::InvalidArgument,
            "background and cursor are incompatible"
        )
    );
    if request.delivery.format() == OutputFormat::CompactText {
        ensure!(
            matches!(
                request.command.operation,
                Operation::Compare | Operation::CallSites
            ) && !request.background
                && !request.delivery.detail(),
            DomainError::new(
                ErrorCode::InvalidArgument,
                "compact text requires foreground compare or call-sites without --detail"
            )
        );
    }
    ensure!(
        request.command.max_output_bytes == 0 || request.command.max_output_bytes >= 2048,
        DomainError::new(ErrorCode::OutputBudgetTooSmall, "minimum 2048")
    );
    if request.command.operation == Operation::Compare {
        crate::compare::validate(request)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_model::WorktreeSource;

    #[test]
    fn index_rejects_supplied_and_wire_scope_before_admission() {
        for field in ["scope", "module", "world"] {
            let mut request = TaskInput {
                command: codeana_model::OperationArgs {
                    operation: Operation::Index,
                    scope: "ALL".into(),
                    ..Default::default()
                },
                ..Default::default()
            };
            validate(&request).unwrap();
            request.delivery.supplied.push(field.into());
            assert!(validate(&request).is_err());
            request.delivery.supplied.clear();
            match field {
                "module" => request.command.module = "app".into(),
                "world" => request.command.world = "dev".into(),
                _ => request.command.scope = "MAIN".into(),
            }
            assert!(validate(&request).is_err());
        }
    }

    #[test]
    fn index_resume_requires_full_and_excludes_activate() {
        let mut request = TaskInput {
            resume: true,
            command: codeana_model::OperationArgs {
                operation: Operation::Index,
                ..Default::default()
            },
            ..Default::default()
        };
        for (full, activate) in [(false, false), (true, true)] {
            request.full = full;
            request.activate = activate;
            let invalid = validate(&request).unwrap_err();
            assert_eq!(
                invalid.downcast_ref::<DomainError>().unwrap().code,
                ErrorCode::InvalidArgument
            );
        }
        request.activate = false;
        validate(&request).unwrap();
    }

    #[test]
    fn worktree_source_rejects_invalid_wire_inputs() {
        let mut request = TaskInput {
            worktree_source: Some(WorktreeSource {
                path: "src/App.java".into(),
                start_line: 5,
                end_line: 1,
            }),
            command: codeana_model::OperationArgs {
                operation: Operation::Source,
                ..Default::default()
            },
            ..Default::default()
        };
        let invalid_range = validate(&request).unwrap_err();
        assert_eq!(
            invalid_range.downcast_ref::<DomainError>().unwrap().code,
            ErrorCode::SourceRangeInvalid
        );

        request.worktree_source = None;
        request.command.paths = vec!["src/App.java".into()];
        let missing_range = validate(&request).unwrap_err();
        assert_eq!(
            missing_range.downcast_ref::<DomainError>().unwrap().code,
            ErrorCode::InvalidArgument
        );
    }
}
