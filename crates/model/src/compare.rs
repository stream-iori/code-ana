//! Typed branch comparison inputs. Positions are one-based UTF-16 coordinates.
use crate::{DomainError, ErrorCode, TaskInput, safe_path};
use serde::{Deserialize, Serialize};

mod records;
pub use records::*;

pub const COMPACT_CURSOR: &str = "compare3";

pub const DETAIL_CURSOR: &str = "compare-detail3";
pub const STRUCTURED_CURSOR: &str = "compare-structured3";

pub fn cursor_kind(request: &TaskInput) -> &'static str {
    match request.delivery.format() {
        crate::OutputFormat::Json => STRUCTURED_CURSOR,
        crate::OutputFormat::Text => DETAIL_CURSOR,
        crate::OutputFormat::CompactText => COMPACT_CURSOR,
    }
}

pub fn restore_format(request: &mut TaskInput) -> Result<(), DomainError> {
    if request.cursor.is_empty() {
        return Ok(());
    }
    let kind = request.cursor.split_once(':').map(|(kind, _)| kind);
    let (format, detail) = match kind {
        Some(COMPACT_CURSOR) => (crate::OutputFormat::CompactText, false),
        Some(DETAIL_CURSOR) => (crate::OutputFormat::Text, true),
        Some(STRUCTURED_CURSOR) => (crate::OutputFormat::Json, false),
        _ => {
            return Err(DomainError::new(
                ErrorCode::InvalidCursor,
                "comparison projection changed",
            ));
        }
    };
    if request
        .delivery
        .format
        .is_some_and(|specified| specified != format)
        || request.delivery.detail == Some(true) && !detail
    {
        return Err(DomainError::new(
            ErrorCode::CursorOptionsMismatch,
            "comparison format differs",
        ));
    }
    request.delivery.format = Some(format);
    request.delivery.detail = Some(detail);
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    pub patch: bool,
    pub verify: Option<Verification>,
    pub verify_ref: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verification {
    #[serde(default)]
    pub kind: BindingKind,
    pub before: Option<Anchor>,
    pub after: Option<Anchor>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingKind {
    #[default]
    Call,
    Reference,
}

impl BindingKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Call => "call",
            Self::Reference => "reference",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Anchor {
    pub path: String,
    pub line: u32,
    pub column: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub world: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub module: String,
}

impl Anchor {
    pub fn position(&self) -> (u32, u32) {
        (self.line, self.column)
    }
}

#[derive(Debug, Clone)]
pub struct Command {
    pub before: String,
    pub after: String,
    pub options: Options,
}

impl TryFrom<&TaskInput> for Command {
    type Error = DomainError;
    fn try_from(request: &TaskInput) -> Result<Self, Self::Error> {
        let invalid = |reason| DomainError::new(ErrorCode::InvalidArgument, reason);
        let options = request.comparison.clone().unwrap_or_default();
        if !options.verify_ref.is_empty() {
            if request.background
                || request.strict
                || options.patch
                || options.verify.is_some()
                || !request.cursor.is_empty()
                || !request.command.paths.is_empty()
                || !request.revision.is_empty()
                || !request.base.is_empty()
                || !request.command.target.is_empty()
            {
                return Err(invalid(
                    "--verify-ref takes only the retained candidate and delivery options",
                ));
            }
        } else if request.cursor.is_empty() {
            if request.base.is_empty() || request.command.target.is_empty() {
                return Err(invalid("compare requires two Git refs"));
            }
        } else if !request.base.is_empty()
            || !request.command.target.is_empty()
            || options.patch
            || options.verify.is_some()
            || !request.command.paths.is_empty()
            || !request.revision.is_empty()
        {
            return Err(invalid(
                "resume compare with --cursor and omit refs, --verify, --patch, --path and --revision",
            ));
        }
        if request.command.paths.len() > 1
            || request.command.paths.iter().any(|path| {
                path.len() > 4096
                    || path.contains('\0')
                    || path.split('/').any(|part| matches!(part, "" | "." | ".."))
            })
        {
            return Err(invalid(
                "compare --path requires one exact project-relative Git path",
            ));
        }
        if (!request.command.paths.is_empty() && options.verify.is_some())
            || (request.command.paths.is_empty() && !request.revision.is_empty())
        {
            return Err(invalid(
                "--path conflicts with --verify and is required by --revision",
            ));
        }
        if request.background || request.strict {
            return Err(invalid("compare has foreground evidence states"));
        }
        if let Some(verify) = &options.verify {
            if verify.before.is_none() && verify.after.is_none() {
                return Err(invalid("verify requires a before or after anchor"));
            }
            for anchor in verify.before.iter().chain(&verify.after) {
                if !safe_path(&anchor.path)
                    || anchor.line == 0
                    || anchor.column == 0
                    || anchor.path.len() > 4096
                    || anchor.world.len() > 1024
                    || anchor.module.len() > 1024
                {
                    return Err(invalid(
                        "verify anchor requires a project path and positive UTF-16 line and column",
                    ));
                }
            }
        }
        Ok(Self {
            before: request.base.clone(),
            after: request.command.target.clone(),
            options,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparison_continuation_restores_layout_and_rejects_old_projections() {
        let mut request = TaskInput {
            cursor: format!("{DETAIL_CURSOR}:project"),
            ..Default::default()
        };
        restore_format(&mut request).unwrap();
        assert_eq!(cursor_kind(&request), DETAIL_CURSOR);
        assert!(request.delivery.detail());
        request.cursor = "compare2:project".into();
        assert_eq!(
            restore_format(&mut request).unwrap_err().code,
            ErrorCode::InvalidCursor
        );
    }

    #[test]
    fn retained_verification_rejects_extra_comparison_inputs() {
        let mut request = TaskInput {
            comparison: Some(Options {
                verify_ref: "verify_candidate".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(Command::try_from(&request).is_ok());
        request.base = "before".into();
        assert_eq!(
            Command::try_from(&request).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn targeted_compare_rejects_invalid_paths_and_mixed_requests() {
        let refs = TaskInput {
            base: "before".into(),
            command: crate::OperationArgs {
                target: "after".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        for paths in [
            vec!["../other.java".into()],
            vec!["one.java".into(), "two.java".into()],
        ] {
            let request = TaskInput {
                command: crate::OperationArgs {
                    paths,
                    ..refs.command.clone()
                },
                ..refs.clone()
            };
            let error = Command::try_from(&request).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("one exact project-relative Git path")
            );
        }
        let cursor = TaskInput {
            cursor: "compare3:cursor".into(),
            command: crate::OperationArgs {
                paths: vec!["one.java".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(
            Command::try_from(&cursor)
                .unwrap_err()
                .to_string()
                .contains("omit refs")
        );
        let unscoped = TaskInput {
            revision: "rev_expected".into(),
            ..refs.clone()
        };
        assert!(
            Command::try_from(&unscoped)
                .unwrap_err()
                .to_string()
                .contains("required by --revision")
        );
        let valid = TaskInput {
            command: crate::OperationArgs {
                paths: vec!["src/My [File].java".into()],
                ..unscoped.command
            },
            ..unscoped
        };
        assert!(Command::try_from(&valid).is_ok());
    }
}
