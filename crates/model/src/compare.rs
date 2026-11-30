//! Typed branch comparison inputs. Positions are one-based UTF-16 coordinates.
use crate::{DomainError, ErrorCode, Request, safe_path};
use serde::{Deserialize, Serialize};

pub const COMPACT_CURSOR: &str = "compare2";

pub fn restore_format(request: &mut Request) -> Result<(), DomainError> {
    let compact_cursor = request
        .cursor
        .split_once(':')
        .is_some_and(|(kind, _)| kind == COMPACT_CURSOR);
    let compact_format = request.delivery.format() == crate::OutputFormat::CompactText;
    if !request.cursor.is_empty()
        && request.delivery.format.is_some()
        && compact_cursor != compact_format
    {
        return Err(DomainError::new(
            ErrorCode::CursorOptionsMismatch,
            "comparison format differs",
        ));
    }
    if compact_cursor {
        request.delivery.format = Some(crate::OutputFormat::CompactText);
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    pub patch: bool,
    pub verify: Option<Verification>,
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

impl TryFrom<&Request> for Command {
    type Error = DomainError;
    fn try_from(request: &Request) -> Result<Self, Self::Error> {
        let invalid = |reason| DomainError::new(ErrorCode::InvalidArgument, reason);
        let options = request.comparison.clone().unwrap_or_default();
        if request.cursor.is_empty() {
            if request.base.is_empty() || request.target.is_empty() {
                return Err(invalid("compare requires two Git refs"));
            }
        } else if !request.base.is_empty()
            || !request.target.is_empty()
            || options.patch
            || options.verify.is_some()
            || !request.paths.is_empty()
            || !request.revision.is_empty()
        {
            return Err(invalid(
                "resume compare with --cursor and omit refs, --verify, --patch, --path and --revision",
            ));
        }
        if request.paths.len() > 1
            || request.paths.iter().any(|path| {
                path.len() > 4096
                    || path.contains('\0')
                    || path.split('/').any(|part| matches!(part, "" | "." | ".."))
            })
        {
            return Err(invalid(
                "compare --path requires one exact project-relative Git path",
            ));
        }
        if (!request.paths.is_empty() && options.verify.is_some())
            || (request.paths.is_empty() && !request.revision.is_empty())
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
            after: request.target.clone(),
            options,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targeted_compare_rejects_invalid_paths_and_mixed_requests() {
        let refs = Request {
            base: "before".into(),
            target: "after".into(),
            ..Default::default()
        };
        for paths in [
            vec!["../other.java".into()],
            vec!["one.java".into(), "two.java".into()],
        ] {
            let request = Request {
                paths,
                ..refs.clone()
            };
            let error = Command::try_from(&request).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("one exact project-relative Git path")
            );
        }
        let cursor = Request {
            cursor: "compare2:cursor".into(),
            paths: vec!["one.java".into()],
            ..Default::default()
        };
        assert!(
            Command::try_from(&cursor)
                .unwrap_err()
                .to_string()
                .contains("omit refs")
        );
        let unscoped = Request {
            revision: "rev_expected".into(),
            ..refs.clone()
        };
        assert!(
            Command::try_from(&unscoped)
                .unwrap_err()
                .to_string()
                .contains("required by --revision")
        );
        let valid = Request {
            paths: vec!["src/My [File].java".into()],
            ..unscoped
        };
        assert!(Command::try_from(&valid).is_ok());
    }
}
