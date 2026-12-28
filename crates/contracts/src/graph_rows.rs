//! Named readers and writers for the frozen GRA1 column contract.
use crate::graph::{Cell, Row, Table, cell};
pub trait GraphRow {
    fn into_row(self, world: &str) -> Row;
}
trait Column {
    fn into_cell(self) -> Cell;
}
impl Column for Option<String> {
    fn into_cell(self) -> Cell {
        Cell {
            value: self.map(cell::Value::Text),
        }
    }
}
impl Column for Option<i64> {
    fn into_cell(self) -> Cell {
        Cell {
            value: self.map(cell::Value::Integer),
        }
    }
}
impl Column for Option<Vec<u8>> {
    fn into_cell(self) -> Cell {
        Cell {
            value: self.map(cell::Value::Blob),
        }
    }
}

fn read_text(cell: Option<&Cell>) -> Option<&str> {
    match cell?.value.as_ref()? {
        cell::Value::Text(value) => Some(value),
        _ => None,
    }
}
fn read_integer(cell: Option<&Cell>) -> Option<i64> {
    match cell?.value.as_ref()? {
        cell::Value::Integer(value) => Some(*value),
        _ => None,
    }
}

macro_rules! borrowed_type {
    (String, $life:lifetime) => { &$life str };
    (i64, $life:lifetime) => { i64 };
}
macro_rules! read_column {
    (String, $cell:expr) => {
        read_text($cell)
    };
    (i64, $cell:expr) => {
        read_integer($cell)
    };
}

macro_rules! graph_row {
 ($name:ident, $table:ident, {$($field:ident: Option<$ty:ident>),* $(,)?}, $view:ident, $index:ident) => {
    graph_row!($name, $table, {$($field: Option<$ty>),*});
    #[allow(non_camel_case_types)]
    #[repr(usize)]
    pub enum $index { $($field),* }

    /// Borrows existing protobuf values. Missing and null cells stay absent.
    pub struct $view<'a> {
        $(pub $field: Option<borrowed_type!($ty, 'a)>,)*
    }
    impl<'a> $view<'a> {
        #[inline]
        pub fn read(row: &'a Row) -> Option<Self> {
            (row.table == Table::$table as i32).then(|| Self {
                $($field: read_column!($ty, row.cells.get($index::$field as usize)),)*
            })
        }
    }
 };
 ($name:ident, $table:ident, {$($field:ident: $ty:ty),* $(,)?}) => {
  #[derive(Debug, Clone, Default)]
  pub struct $name {$(pub $field: $ty,)*}
  impl GraphRow for $name {fn into_row(self, world:&str)->Row {Row {table:Table::$table as i32,world:world.into(),cells:vec![$(self.$field.into_cell(),)*]}}}
 };
}
graph_row!(FileCacheRow, FileCache, {
    provider_id: Option<String>, source_file: Option<String>, hash: Option<String>,
    schema_version: Option<i64>, node_count: Option<i64>, edge_count: Option<i64>,
    file_size: Option<i64>, contract_hash: Option<String>,
});
graph_row!(FileDependencyRow, FileDependency, {
    source_provider_id: Option<String>, source_file: Option<String>,
    depends_on_provider_id: Option<String>, depends_on_file: Option<String>,
});
graph_row!(SymbolDependencyRow, SymbolDependency, {
    target_key: Option<Vec<u8>>, source_file: Option<String>,
});
graph_row!(AnnotationMetaRow, AnnotationMeta, {
    annotation_fqn: Option<String>, meta_annotation_fqn: Option<String>, raw_name: Option<String>,
    language: Option<String>, provider_id: Option<String>, mechanism: Option<String>,
    resolution_status: Option<String>, source_file: Option<String>, source_location: Option<String>, producer_id: Option<String>,
});
graph_row!(
    NodeRow, Node, {
        id: Option<String>,
        symbol_id: Option<String>,
        domain: Option<String>,
        language: Option<String>,
        provider_id: Option<String>,
        entity_kind: Option<String>,
        language_kind: Option<String>,
        label: Option<String>,
        kind: Option<String>,
        qualified_name: Option<String>,
        package: Option<String>,
        namespace: Option<String>,
        source_file: Option<String>,
        source_location: Option<String>,
        begin_line: Option<i64>,
        begin_column: Option<i64>,
        end_line: Option<i64>,
        end_column: Option<i64>,
        source_ordinal: Option<i64>,
        module: Option<String>,
        scope: Option<String>,
        metadata: Option<String>,
        arity_key: Option<String>,
        producer_id: Option<String>,
    }, NodeView, NodeColumn
);
graph_row!(
    EdgeRow, Edge, {
        source_ref: Option<String>,
        target_ref: Option<String>,
        external_target_fqn: Option<String>,
        external_target_symbol: Option<String>,
        external_target_language: Option<String>,
        external_target_provider_id: Option<String>,
        relation: Option<String>,
        semantic: Option<String>,
        mechanism: Option<String>,
        language: Option<String>,
        provider_id: Option<String>,
        call_kind: Option<String>,
        confidence: Option<String>,
        resolution: Option<String>,
        context: Option<String>,
        is_external: Option<i64>,
        source_file: Option<String>,
        source_location: Option<String>,
        begin_line: Option<i64>,
        begin_column: Option<i64>,
        end_line: Option<i64>,
        end_column: Option<i64>,
        source_ordinal: Option<i64>,
        syntax_target: Option<String>,
        receiver_static_type: Option<String>,
        metadata: Option<String>,
        source_module: Option<String>,
        source_scope: Option<String>,
        source_is_key: Option<i64>,
        target_is_key: Option<i64>,
        resolved_source: Option<String>,
        resolved_target: Option<String>,
        target_arity_key: Option<String>,
        producer_id: Option<String>,
    }, EdgeView, EdgeColumn
);
graph_row!(
    DeclarationRow, Declaration, {
        symbol_id: Option<String>,
        domain: Option<String>,
        language: Option<String>,
        provider_id: Option<String>,
        entity_kind: Option<String>,
        language_kind: Option<String>,
        qualified_name: Option<String>,
        label: Option<String>,
        kind: Option<String>,
        declaration_kind: Option<String>,
        type_kind: Option<String>,
        visibility: Option<String>,
        modifiers: Option<String>,
        declared_modifiers: Option<String>,
        implicit_modifiers: Option<String>,
        declaring_type: Option<String>,
        namespace: Option<String>,
        source_file: Option<String>,
        source_location: Option<String>,
        begin_line: Option<i64>,
        begin_column: Option<i64>,
        end_line: Option<i64>,
        end_column: Option<i64>,
        module: Option<String>,
        scope: Option<String>,
        nesting_depth: Option<i64>,
        direct_member: Option<i64>,
        synthetic: Option<i64>,
        binding_resolved: Option<i64>,
        producer_id: Option<String>,
    }, DeclarationView, DeclarationColumn
);
graph_row!(
    AnnotationRow, Annotation, {
        node_ref: Option<String>,
        annotation_fqn: Option<String>,
        raw_name: Option<String>,
        attributes: Option<String>,
        target_kind: Option<String>,
        target_path: Option<String>,
        language: Option<String>,
        provider_id: Option<String>,
        mechanism: Option<String>,
        resolution_status: Option<String>,
        source_file: Option<String>,
        source_location: Option<String>,
        begin_line: Option<i64>,
        begin_column: Option<i64>,
        end_line: Option<i64>,
        end_column: Option<i64>,
        source_module: Option<String>,
        source_scope: Option<String>,
        node_is_key: Option<i64>,
        resolved_node: Option<String>,
        producer_id: Option<String>,
    }
);
graph_row!(
    UnresolvedCallRow, UnresolvedCall, {
        source_ref: Option<String>,
        source_file: Option<String>,
        begin_line: Option<i64>,
        begin_column: Option<i64>,
        end_line: Option<i64>,
        end_column: Option<i64>,
        source_ordinal: Option<i64>,
        syntax_target: Option<String>,
        receiver_static_type: Option<String>,
        call_kind: Option<String>,
        context: Option<String>,
        metadata: Option<String>,
        producer_id: Option<String>,
        source_module: Option<String>,
        source_scope: Option<String>,
        resolved_source: Option<String>,
    }, UnresolvedCallView, UnresolvedCallColumn
);
graph_row!(
    CoverageRow, Coverage, {
        source_file: Option<String>,
        module: Option<String>,
        scope: Option<String>,
        language: Option<String>,
        provider_id: Option<String>,
        capability: Option<String>,
        status: Option<String>,
        occurrences: Option<i64>,
        groups_count: Option<i64>,
        codes: Option<String>,
        code_counts: Option<String>,
        details_truncated: Option<i64>,
    }, CoverageView, CoverageColumn
);
graph_row!(
    DiagnosticRow, Diagnostic, {
        severity: Option<String>,
        code: Option<String>,
        phase: Option<String>,
        source_file: Option<String>,
        module: Option<String>,
        scope: Option<String>,
        symbol: Option<String>,
        language: Option<String>,
        provider_id: Option<String>,
        provider_reason: Option<String>,
        reason_code: Option<String>,
        sample_details: Option<String>,
        occurrence_count: Option<i64>,
        sample: Option<String>,
    }
);
graph_row!(
    SourceStateRow, SourceState, {
        source_file: Option<String>,
        world: Option<String>,
        state: Option<String>,
    }
);
graph_row!(
    AnalysisDependencyRow, AnalysisDependency, {
        source_file: Option<String>,
        world: Option<String>,
        kind: Option<String>,
        target_world: Option<String>,
        target_key: Option<String>,
    }
);
graph_row!(
    ProviderRow, Provider, {
        provider_id: Option<String>,
        language: Option<String>,
        provider_version: Option<String>,
        operations: Option<String>,
        limitations: Option<String>,
        profile_hash: Option<String>,
    }
);
graph_row!(
    ProjectMetaRow, ProjectMeta, {
        key: Option<String>,
        value: Option<String>,
    }, ProjectMetaView, ProjectMetaColumn
);

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;

    #[test]
    fn edge_view_reads_the_wire_order_and_legacy_missing_columns() {
        let mut row = EdgeRow {
            source_ref: Some("caller".into()),
            target_ref: Some("original".into()),
            resolved_target: Some("canonical".into()),
            source_module: Some("test-module".into()),
            source_scope: Some("TEST".into()),
            begin_line: Some(42),
            ..Default::default()
        }
        .into_row("world");
        assert_eq!(row.cells[18], Some(42_i64).into_cell());
        assert_eq!(row.cells[26], Some("test-module".to_owned()).into_cell());
        let bytes = row.encode_to_vec();
        let decoded = Row::decode(bytes.as_slice()).unwrap();
        let edge = EdgeView::read(&decoded).unwrap();
        assert_eq!(edge.resolved_target, Some("canonical"));
        assert_eq!(edge.source_scope, Some("TEST"));
        assert!(edge.end_column.is_none());
        assert!(NodeView::read(&decoded).is_none());

        row.cells.truncate(31);
        let legacy = EdgeView::read(&row).unwrap();
        assert!(legacy.resolved_target.is_none());
        assert_eq!(legacy.target_ref, Some("original"));

        row.cells[18] = Some("not an integer".to_owned()).into_cell();
        row.cells[26] = Some(17_i64).into_cell();
        let unreadable = EdgeView::read(&row).unwrap();
        assert!(unreadable.begin_line.is_none());
        assert!(unreadable.source_module.is_none());
    }
    use serde_json::{Value, json};

    #[test]
    fn named_node_matches_the_frozen_wire_columns_and_preserves_raw_metadata() {
        let metadata = "{\"z\":2, \"a\":1}";
        let row = NodeRow {
            id: Some("节点😀".into()),
            symbol_id: Some(String::new()),
            domain: Some("language".into()),
            language: Some("rust".into()),
            provider_id: Some("rust-core".into()),
            entity_kind: Some("declaration".into()),
            language_kind: Some("function".into()),
            label: Some("answer".into()),
            kind: Some("function".into()),
            qualified_name: Some("api::answer".into()),
            package: None,
            namespace: None,
            source_file: Some("src/lib.rs".into()),
            source_location: Some("src/lib.rs:1:2:3:4".into()),
            begin_line: Some(1),
            begin_column: Some(2),
            end_line: Some(3),
            end_column: Some(4),
            source_ordinal: Some(i64::MAX),
            module: Some("app".into()),
            scope: Some("MAIN".into()),
            metadata: Some(metadata.into()),
            arity_key: None,
            producer_id: Some("rust-core".into()),
        }
        .into_row("world");
        // Independent legacy fixture encoder: column order predates the named API.
        let mut legacy = crate::fixture_graph::row(
            Table::Node,
            vec![
                json!("节点😀"),
                json!(""),
                json!("language"),
                json!("rust"),
                json!("rust-core"),
                json!("declaration"),
                json!("function"),
                json!("answer"),
                json!("function"),
                json!("api::answer"),
                Value::Null,
                Value::Null,
                json!("src/lib.rs"),
                json!("src/lib.rs:1:2:3:4"),
                json!(1),
                json!(2),
                json!(3),
                json!(4),
                json!(i64::MAX),
                json!("app"),
                json!("MAIN"),
                json!(metadata),
                Value::Null,
                json!("rust-core"),
            ],
        );
        legacy.world = "world".into();
        assert_eq!(row.encode_to_vec(), legacy.encode_to_vec());
        assert_eq!(row.cells[1].value, Some(cell::Value::Text(String::new())));
        assert_eq!(row.cells[10].value, None);
    }
}

// Independent comment observations; offsets are UTF-8 half-open and columns UTF-16.
graph_row!(CommentRow, Comment, {
    id: Option<String>, source_file: Option<String>, source_hash: Option<String>,
    module: Option<String>, scope: Option<String>, language: Option<String>,
    provider_id: Option<String>, producer_id: Option<String>, kind: Option<String>,
    byte_start: Option<i64>, byte_end: Option<i64>, begin_line: Option<i64>,
    begin_column: Option<i64>, end_line: Option<i64>, end_column: Option<i64>,
    body: Option<String>, body_map: Option<String>, rule_version: Option<String>,
});
graph_row!(CommentLinkRow, CommentLink, {
    comment_id: Option<String>, relation: Option<String>, declaration_id: Option<String>,
    source_file: Option<String>, module: Option<String>, scope: Option<String>,
    byte_start: Option<i64>, byte_end: Option<i64>, begin_line: Option<i64>,
    begin_column: Option<i64>, end_line: Option<i64>, end_column: Option<i64>,
    basis: Option<String>, rule_version: Option<String>,
});

impl TryFrom<&codeana_model::CommentFact> for CommentRow {
    type Error = std::num::TryFromIntError;
    fn try_from(fact: &codeana_model::CommentFact) -> Result<Self, Self::Error> {
        let r = &fact.range;
        Ok(Self {
            id: Some(fact.id.to_string()),
            source_file: Some(fact.source_file.clone()),
            source_hash: Some(fact.source_hash.clone()),
            module: Some(fact.module.clone()),
            scope: Some(fact.scope.clone()),
            language: Some(fact.language.clone()),
            provider_id: Some(fact.provider.clone()),
            producer_id: Some(fact.producer.clone()),
            kind: Some(fact.kind.as_str().into()),
            byte_start: Some(r.byte_start.try_into()?),
            byte_end: Some(r.byte_end.try_into()?),
            begin_line: Some(r.begin_line.into()),
            begin_column: Some(r.begin_column.into()),
            end_line: Some(r.end_line.into()),
            end_column: Some(r.end_column.into()),
            body: Some(fact.body.clone()),
            body_map: Some(
                serde_json::to_string(&fact.body_map)
                    .expect("comment segments contain only integers"),
            ),
            rule_version: Some(fact.rule_version.clone()),
        })
    }
}
impl CommentLinkRow {
    /// Source ownership comes from the enclosing observation, never a name lookup.
    pub fn from_fact(
        fact: &codeana_model::CommentFact,
        link: &codeana_model::CommentLink,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(fact.id == link.comment, "COMMENT_LINK_ID_MISMATCH");
        let r = &link.range;
        Ok(Self {
            comment_id: Some(link.comment.to_string()),
            relation: Some(link.relation.as_str().into()),
            declaration_id: link.declaration.as_ref().map(ToString::to_string),
            source_file: Some(fact.source_file.clone()),
            module: Some(fact.module.clone()),
            scope: Some(fact.scope.clone()),
            byte_start: Some(r.byte_start.try_into()?),
            byte_end: Some(r.byte_end.try_into()?),
            begin_line: Some(r.begin_line.into()),
            begin_column: Some(r.begin_column.into()),
            end_line: Some(r.end_line.into()),
            end_column: Some(r.end_column.into()),
            basis: Some(link.basis.as_str().into()),
            rule_version: Some(link.rule_version.clone()),
        })
    }
}
