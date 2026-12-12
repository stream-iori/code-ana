//! Canonical declaration filters. The transport and frozen requests retain their input spelling.
use crate::{DomainError, ErrorCode};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VisibilityFilter {
    Public,
    Protected,
    Private,
    Package,
}

impl VisibilityFilter {
    pub const HELP: &str =
        "Declaration visibility: public, protected, private, package (alias package-private)";

    pub fn parse(value: &str) -> Result<Option<Self>, DomainError> {
        Ok(Some(match value {
            "" => return Ok(None),
            "public" => Self::Public,
            "protected" => Self::Protected,
            "private" => Self::Private,
            "package" | "package-private" => Self::Package,
            _ => return Err(DomainError::new(ErrorCode::InvalidVisibility, "")),
        }))
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Protected => "protected",
            Self::Private => "private",
            Self::Package => "package",
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_public_spellings_are_accepted() {
        assert_eq!(VisibilityFilter::parse("").unwrap(), None);
        for v in ["public", "protected", "private", "package"] {
            assert_eq!(VisibilityFilter::parse(v).unwrap().unwrap().as_str(), v);
        }
        assert_eq!(
            VisibilityFilter::parse("package-private").unwrap(),
            Some(VisibilityFilter::Package)
        );
        for v in [
            "crate",
            "restricted",
            "module",
            "namespace",
            "local",
            "PUBLIC",
            " ",
        ] {
            assert_eq!(
                VisibilityFilter::parse(v).unwrap_err().code,
                ErrorCode::InvalidVisibility
            );
        }
    }
}
