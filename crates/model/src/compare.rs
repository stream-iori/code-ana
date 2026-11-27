//! Typed branch comparison inputs. Positions are one-based UTF-16 coordinates.
use crate::{DomainError, ErrorCode, Request, safe_path};
use serde::{Deserialize, Serialize};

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
        {
            return Err(invalid(
                "resume compare with --cursor and omit refs, --verify and --patch",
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
