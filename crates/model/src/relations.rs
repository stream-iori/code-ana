//! Canonical reference groups shared by occurrence reads and dependency counts.
pub const TYPES: &[&str] = &[
    "type_reference",
    "reflection_lookup",
    "uses_type",
    "type_import",
    "type_export",
];
pub const READS: &[&str] = &["reads", "reads_writes"];
pub const WRITES: &[&str] = &["writes", "reads_writes"];
pub const ORDINARY: &[&str] = &["references", "imports", "exports", "uses", "instantiates"];
pub const CONFIG: &[&str] = &[
    "defined_by",
    "config",
    "unresolved_config",
    "parent_bean",
    "config_member",
    "binds_to",
    "injects_possible",
    "wires_possible",
    "handles",
    "xml_refers_to",
];
pub const GROUPS: &[&[&str]] = &[TYPES, READS, WRITES, ORDINARY, CONFIG];

pub fn static_reference(name: &str) -> bool {
    [TYPES, READS, WRITES, ORDINARY]
        .iter()
        .any(|group| group.contains(&name))
}
