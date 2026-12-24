//! The host owns source paths. The compiler consumes a sealed package graph and blobs.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};
pub const PRODUCER: &str = "go-types-v2";
pub const TOOLCHAIN: &str = "go1.26.2";
pub const INPUT_SCHEMA: u32 = 1;
pub const FROZEN_INPUT_SCHEMA: u32 = 1;
pub const ABI: u32 = 1;
pub const ANALYSIS: u32 = 2;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inputs {
    pub schema_version: u32,
    pub module: String,
    pub root: String,
    pub adapter: String,
    pub graph_hash: String,
    pub inventory: BTreeMap<String, String>,
    pub selected: BTreeMap<String, String>,
}

impl Inputs {
    /// Validate the portable selection before resolving paths in the host workspace.
    pub fn valid_selection(&self) -> bool {
        let sha256 = |value: &str| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        };
        self.schema_version == INPUT_SCHEMA
            && !self.module.is_empty()
            && sha256(&self.adapter)
            && sha256(&self.graph_hash)
            && self.inventory.len() <= 100_000
            && self.inventory.values().all(|v| sha256(v))
            && self.selected.iter().all(|(path, world)| {
                path.ends_with(".go") && !world.is_empty() && self.inventory.contains_key(path)
            })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrozenFile {
    pub blob: PathBuf,
    pub hash: String,
    pub publish: bool,
    pub world: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrozenInputs {
    pub version: u32,
    pub graph: PathBuf,
    pub hash: String,
    pub module: String,
    pub adapter: String,
    pub files: BTreeMap<String, FrozenFile>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LanguagePolicy;

    #[test]
    fn selection_only_names_captured_go_sources() {
        let source = "pkg/a_test.go".to_owned();
        let policy = LanguagePolicy::lookup(Some("go")).unwrap();
        assert_eq!(policy.language(), "go");
        assert!(policy.owns_source_path(&source));
        assert!(!policy.owns_source_path("go.mod"));
        assert_eq!(
            policy.runtime_error(),
            Some("GO_RUNTIME_IMPLEMENTATIONS_UNSUPPORTED")
        );
        let mut input = Inputs {
            schema_version: INPUT_SCHEMA,
            module: "sample".into(),
            root: ".".into(),
            adapter: crate::hash("sdk"),
            graph_hash: crate::hash("graph"),
            inventory: [(source.clone(), crate::hash("package sample"))].into(),
            selected: [(source.clone(), "go-test".into())].into(),
        };
        assert!(input.valid_selection());
        input.selected.insert("missing.go".into(), "go-main".into());
        assert!(!input.valid_selection());
        input.selected.remove("missing.go");
        input.inventory.insert(source, "bad digest".into());
        assert!(!input.valid_selection());
    }
}
