use super::{Scan, glob};
use anyhow::Result;
pub(crate) struct Selection {
    include: globset::GlobSet,
    exclude: globset::GlobSet,
    text_only: globset::GlobSet,
    scopes: Vec<String>,
}
impl Selection {
    pub(crate) fn new(scan: &Scan) -> Result<Self> {
        let all = vec!["**".to_owned()];
        Ok(Self {
            include: glob(if scan.include.is_empty() {
                &all
            } else {
                &scan.include
            })?,
            exclude: glob(&scan.exclude)?,
            text_only: glob(&scan.text_only)?,
            scopes: scan.scopes.clone(),
        })
    }
    pub(crate) fn matches(&self, path: &str, scope: &str) -> bool {
        (scope.is_empty() || self.scopes.is_empty() || self.scopes.iter().any(|s| s == scope))
            && self.include.is_match(path)
            && !self.exclude.is_match(path)
            && !self.text_only.is_match(path)
    }
}
