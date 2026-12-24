//! Publicly selectable query inputs. CLI presentation consumes this contract;
//! query validation remains authoritative for values and language capabilities.
use codeana_model::Operation;

pub const QUERY_SCOPES: &[&str] = &[
    "ALL",
    "MAIN",
    "TEST",
    "GENERATED",
    "DEPENDENCY",
    "CONTROL",
    "JAVA_CONFIG",
    "PREPARATION",
];
pub const REFERENCE_RELATIONS: &str = "type, reads, writes, config, all";

pub fn hierarchy_relations(operation: Operation) -> &'static [&'static str] {
    match operation {
        Operation::TypeRelations => &["extends", "implements", "wires_possible"],
        Operation::CallableRelations => &["overrides", "implements_method"],
        _ => &[],
    }
}

pub fn input_fields(operation: Operation) -> Option<Vec<&'static str>> {
    if !super::OPERATIONS.contains(&operation.as_str()) {
        return None;
    }
    let mut fields = vec!["revision", "scope", "world", "module"];
    if operation != Operation::Overview {
        fields.insert(0, "selector");
    }
    let specific: &[&str] = match operation {
        Operation::Resolve => &["unique"],
        Operation::SearchCode => &[
            "signature",
            "package",
            "package_prefix",
            "paths",
            "entity_kind",
            "annotation",
            "visibility",
            "synthetic",
            "search_in",
        ],
        Operation::SearchComments => &["paths"],
        Operation::SearchText => &["paths", "regex", "ignore_case", "context", "source_mode"],
        Operation::Structure => &["depth", "unique"],
        Operation::Calls => &["direction", "depth", "unique"],
        Operation::CallSites => &["direction", "unique"],
        Operation::References => &["direction", "relation", "unique"],
        Operation::Source => &["unique", "source_mode", "before", "after", "owner"],
        Operation::Annotations => &["meta", "unique"],
        Operation::TypeRelations | Operation::CallableRelations => {
            &["direction", "relation", "depth", "transitive", "unique"]
        }
        Operation::RuntimeImplementations => &["instantiability", "depth", "unique"],
        Operation::Dispatch => &["algorithm", "analysis_world", "unique"],
        Operation::Trace => &["target", "direction", "depth"],
        Operation::Overview => &[
            "section",
            "package_depth",
            "package",
            "package_prefix",
            "direction",
            "relation",
        ],
        Operation::Pipeline => &[
            "regex",
            "ignore_case",
            "context",
            "search_in",
            "package",
            "package_prefix",
            "paths",
            "signature",
            "entity_kind",
            "annotation",
            "visibility",
            "synthetic",
        ],
        _ => &[],
    };
    fields.extend_from_slice(specific);
    Some(fields)
}

pub fn overview_sections_for(field: &str) -> Option<&'static [&'static str]> {
    match field {
        "package" | "package_prefix" => Some(&["modules", "packages", "dependencies"]),
        "package_depth" => Some(&["packages", "dependencies"]),
        "direction" | "relation" => Some(&["dependencies"]),
        _ => None,
    }
}

pub fn depth_requires_transitive(operation: Operation) -> bool {
    matches!(
        operation,
        Operation::TypeRelations | Operation::CallableRelations
    )
}

pub fn stage_consumes_input(operation: Operation) -> bool {
    !matches!(
        operation,
        Operation::SearchCode
            | Operation::SearchComments
            | Operation::Overview
            | Operation::SearchText
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn index_and_maintenance_are_not_query_options() {
        let calls = input_fields(Operation::Calls).unwrap();
        assert!(calls.contains(&"direction"));
        assert!(!calls.contains(&"full"));
        assert!(!calls.contains(&"execute"));
        assert!(input_fields(Operation::Index).is_none());
    }
}
