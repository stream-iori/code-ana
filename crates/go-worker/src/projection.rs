//! Verify GOF1 against the host's immutable source manifest and project public graph rows.
use super::Selected;
use anyhow::{Context, Result, ensure};
use codeana_contracts::{
    graph::Row,
    graph_rows::{
        CommentLinkRow, CommentRow, CoverageRow, DeclarationRow, DiagnosticRow, EdgeRow, GraphRow,
        NodeRow, ProjectMetaRow, ProviderRow,
    },
    protobuf::go::v1::{self as p, fact::Record},
};
use codeana_model::{
    CommentBodySegment, CommentFact, CommentKind, CommentRange, GRAPH_SEMANTICS_VERSION, MAX_FRAME,
    SourcePositions, SourceUnit, go, hash, key, source_positions::SourceLineBreaks,
};
use prost::Message;
use serde_json::json;
use std::{
    collections::BTreeMap,
    io::{BufReader, Read},
    path::Path,
};
const ID: &str = "go-core";
const RULE: &str = "go-comments-v1";
const CAPS: [&str; 5] = [
    "SOURCE_DEFS",
    "REFERENCES",
    "CALLS",
    "COMMENTS",
    "AGGREGATE",
];
fn val(s: &str) -> Option<String> {
    Some(s.into())
}
fn optional(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.into())
}
mod stream;
use stream::visit;

type Emit<'a> = dyn FnMut(Row) -> Result<()> + 'a;
type Ids = BTreeMap<String, String>;
struct Source<'a> {
    file: &'a SourceUnit,
    text: String,
    positions: SourcePositions,
    issues: BTreeMap<&'static str, BTreeMap<String, i64>>,
    package: bool,
}
impl Source<'_> {
    fn range(&self, start: u32, end: u32) -> Result<CommentRange> {
        ensure!(
            start <= end && self.text.get(start as usize..end as usize).is_some(),
            "GO_RANGE"
        );
        let pos = |n: u32| {
            self.positions
                .position(&self.text, n as usize, &|_, _| Ok(()))
        };
        let (begin_line, begin_column) = pos(start)?;
        let (end_line, end_column) = pos(end)?;
        Ok(CommentRange {
            byte_start: start.into(),
            byte_end: end.into(),
            begin_line,
            begin_column,
            end_line,
            end_column,
        })
    }
    fn issue(&mut self, code: &str, caps: &[&'static str]) {
        for &cap in caps {
            *self
                .issues
                .entry(cap)
                .or_default()
                .entry(code.into())
                .or_default() += 1;
        }
    }
    fn coverage(&mut self, push: &mut Emit<'_>) -> Result<()> {
        let f = self.file;
        ensure!(self.package, "GO_MISSING_FILE_FACT: {}", f.path);
        for capability in CAPS {
            let codes = self.issues.entry(capability).or_default();
            push(
                CoverageRow {
                    source_file: val(&f.path),
                    module: val(&f.module),
                    scope: val(&f.scope),
                    language: val("go"),
                    provider_id: val(ID),
                    capability: val(capability),
                    status: val(if codes.is_empty() {
                        "complete"
                    } else {
                        "partial"
                    }),
                    occurrences: Some(codes.values().sum()),
                    groups_count: Some(codes.len() as i64),
                    codes: Some(serde_json::to_string(&codes.keys().collect::<Vec<_>>())?),
                    code_counts: Some(serde_json::to_string(codes)?),
                    details_truncated: Some(0),
                }
                .into_row(&f.world),
            )?;
        }
        Ok(())
    }
    fn declaration(
        &mut self,
        d: p::Declaration,
        r: &CommentRange,
        ids: &mut Ids,
        push: &mut Emit<'_>,
    ) -> Result<()> {
        let f = self.file;
        ensure!(
            !d.name.is_empty()
                && !d.key.is_empty()
                && !d.qualified.is_empty()
                && matches!(d.visibility.as_str(), "public" | "package" | "local"),
            "GO_DECLARATION"
        );
        if d.kind == "package" {
            ensure!(!self.package, "GO_DUPLICATE_PACKAGE_FACT");
            self.package = true;
        }
        let id = key("go", &[&f.module, &f.world, &d.key]);
        ensure!(
            ids.insert(d.key, id.clone()).is_none(),
            "GO_DUPLICATE_SYMBOL: {}",
            d.qualified
        );
        let loc = location(f, r);
        let name = if (d.name_start, d.name_end) == (0, 0) {
            r.clone()
        } else {
            let name = self.range(d.name_start, d.name_end)?;
            ensure!(
                name.byte_start >= r.byte_start
                    && name.byte_end <= r.byte_end
                    && self.text[d.name_start as usize..d.name_end as usize] == d.name,
                "GO_NAME_RANGE"
            );
            name
        };
        let data = json!({"signature":d.signature,"byte_start":r.byte_start,"byte_end":r.byte_end});
        push(
            NodeRow {
                id: val(&id),
                symbol_id: val(&id),
                domain: val("language"),
                language: val("go"),
                provider_id: val(ID),
                entity_kind: val("declaration"),
                language_kind: val(&d.kind),
                label: val(&d.name),
                kind: val(&d.kind),
                qualified_name: val(&d.qualified),
                package: val(&d.package),
                source_file: val(&f.path),
                source_location: val(&location(f, &name)),
                begin_line: Some(name.begin_line.into()),
                begin_column: Some(name.begin_column.into()),
                end_line: Some(name.end_line.into()),
                end_column: Some(name.end_column.into()),
                source_ordinal: Some(0),
                module: val(&f.module),
                scope: val(&f.scope),
                metadata: Some(data.to_string()),
                producer_id: val(ID),
                ..Default::default()
            }
            .into_row(&f.world),
        )?;
        push(
            DeclarationRow {
                symbol_id: val(&id),
                domain: val("language"),
                language: val("go"),
                provider_id: val(ID),
                entity_kind: val("declaration"),
                language_kind: val(&d.kind),
                label: val(&d.name),
                kind: val(&d.kind),
                qualified_name: val(&d.qualified),
                declaration_kind: val(&d.kind),
                type_kind: (d.kind == "interface").then(|| "interface".into()),
                visibility: val(&d.visibility),
                modifiers: val("[]"),
                declared_modifiers: val("[]"),
                implicit_modifiers: val("[]"),
                source_file: val(&f.path),
                source_location: val(&loc),
                begin_line: Some(r.begin_line.into()),
                begin_column: Some(r.begin_column.into()),
                end_line: Some(r.end_line.into()),
                end_column: Some(r.end_column.into()),
                module: val(&f.module),
                scope: val(&f.scope),
                nesting_depth: Some(i64::from(!d.parent.is_empty())),
                direct_member: Some(i64::from(d.kind == "field" || d.kind == "method")),
                synthetic: Some(i64::from(d.kind == "source_region")),
                binding_resolved: Some(1),
                producer_id: val(ID),
                ..Default::default()
            }
            .into_row(&f.world),
        )?;
        if !d.parent.is_empty() {
            let owner = ids.get(&d.parent).context("GO_PARENT_ID")?;
            push(edge(f, r, owner, Some(&id), "CONTAINS", "lexical").into_row(&f.world))?;
        }
        Ok(())
    }
    fn relation(
        &mut self,
        v: p::Relation,
        r: &CommentRange,
        ids: &Ids,
        graph: &str,
        push: &mut Emit<'_>,
    ) -> Result<()> {
        let f = self.file;
        let owner = ids.get(&v.owner).context("GO_RELATION_OWNER")?;
        let resolve = |k: &str| -> Result<Option<&String>> {
            if k.is_empty() {
                Ok(None)
            } else {
                Ok(Some(ids.get(k).context("GO_RELATION_TARGET")?))
            }
        };
        let target = resolve(&v.target)?;
        let selected = resolve(&v.selected)?;
        let relation = match (v.relation.as_str(), v.role.as_str()) {
            ("CALLS", "go" | "defer" | "call") => "CALLS",
            ("CONTAINS", "method") => "DECLARES",
            ("INITIALIZES", "initializer") => "INITIALIZES",
            ("REFERENCES", "read_write") => "READS_WRITES",
            ("REFERENCES", "write") => "WRITES",
            ("REFERENCES", "read") => "READS",
            ("REFERENCES", "type") => "USES_TYPE",
            _ => anyhow::bail!("GO_RELATION_KIND"),
        };
        let mut row = edge(f, r, owner, target, relation, &v.role);
        let mut data = json!({"binding_reason":v.reason,"syntax_kind":v.role,"selected_declaration":selected,"selection_path":v.selection,"type_arguments":v.arguments,"byte_start":r.byte_start,"byte_end":r.byte_end});
        ensure!(
            usize::from(target.is_some())
                + usize::from(!v.external.is_empty())
                + usize::from(!v.reason.is_empty())
                == 1
                && (selected.is_none() || v.reason == "interface_dispatch"),
            "GO_BINDING"
        );
        if !v.external.is_empty() {
            ensure!(v.origin_hash == graph, "GO_EXTERNAL_DIGEST");
            data["external_target_evidence"] = json!({"target_kind":if relation=="CALLS"{"function"}else{"unknown"},"target_origin":{"kind":"unknown","identity":v.external,"sha256":graph}});
            row.external_target_symbol = val(&v.external);
            row.external_target_fqn = val(&v.external);
            row.external_target_language = val("go");
            row.external_target_provider_id = val(ID);
            row.resolution = val("external");
            row.confidence = val("EXTRACTED");
        } else if target.is_none() {
            ensure!(
                matches!(
                    v.reason.as_str(),
                    "interface_dispatch" | "function_value" | "unresolved"
                ),
                "GO_BINDING_REASON"
            );
            if v.reason == "unresolved" {
                self.issue(
                    "GO_UNRESOLVED",
                    &[
                        if relation == "CALLS" {
                            "CALLS"
                        } else {
                            "REFERENCES"
                        },
                        "AGGREGATE",
                    ],
                );
            }
        }
        if relation == "CALLS" {
            row.call_kind = val(match v.reason.as_str() {
                "interface_dispatch" => "INTERFACE",
                "function_value" => "DYNAMIC",
                "unresolved" => "UNKNOWN",
                _ => "STATIC",
            });
            row.syntax_target = val(&self.text[r.byte_start as usize..r.byte_end as usize]);
            row.receiver_static_type = optional(&v.receiver);
        }
        row.metadata = Some(data.to_string());
        push(row.into_row(&f.world))
    }
    fn comment(
        &self,
        c: p::Comment,
        r: CommentRange,
        ids: &Ids,
        push: &mut Emit<'_>,
    ) -> Result<()> {
        let f = self.file;
        let raw = &self.text[r.byte_start as usize..r.byte_end as usize];
        let (kind, body) = if let Some(content) = raw.strip_prefix("//") {
            (CommentKind::Line, content)
        } else {
            (
                CommentKind::Block,
                raw.strip_prefix("/*")
                    .and_then(|s| s.strip_suffix("*/"))
                    .context("GO_COMMENT_TOKEN")?,
            )
        };
        let start = r.byte_start + 2;
        let len = body.len() as u64;
        let mut comment = CommentFact {
            id: String::new().into(),
            source_file: f.path.clone(),
            source_hash: f.hash.clone(),
            module: f.module.clone(),
            scope: f.scope.clone(),
            world: f.world.as_str().into(),
            language: "go".into(),
            provider: ID.into(),
            producer: ID.into(),
            kind: if c.doc { CommentKind::Doc } else { kind },
            range: r.clone(),
            body: body.to_owned(),
            body_map: if len == 0 {
                vec![]
            } else {
                vec![CommentBodySegment {
                    body_start: 0,
                    body_end: len,
                    source_start: start,
                    source_end: start + len,
                }]
            },
            rule_version: RULE.into(),
        };
        comment.id = comment.expected_id();
        push(CommentRow::try_from(&comment)?.into_row(&f.world))?;
        if !c.owner.is_empty() {
            push(
                CommentLinkRow {
                    comment_id: val(comment.id.as_str()),
                    relation: val(if c.doc {
                        "documents"
                    } else {
                        "enclosing_callable"
                    }),
                    declaration_id: val(ids.get(&c.owner).context("GO_COMMENT_OWNER")?),
                    source_file: val(&f.path),
                    module: val(&f.module),
                    scope: val(&f.scope),
                    byte_start: Some(r.byte_start as i64),
                    byte_end: Some(r.byte_end as i64),
                    begin_line: Some(r.begin_line.into()),
                    begin_column: Some(r.begin_column.into()),
                    end_line: Some(r.end_line.into()),
                    end_column: Some(r.end_column.into()),
                    basis: val("language_rule"),
                    rule_version: val(RULE),
                }
                .into_row(&f.world),
            )?;
        }
        Ok(())
    }
}
fn location(f: &SourceUnit, r: &CommentRange) -> String {
    format!(
        "{}:{}:{}:{}:{}",
        f.path, r.begin_line, r.begin_column, r.end_line, r.end_column
    )
}
fn edge(
    f: &SourceUnit,
    r: &CommentRange,
    owner: &str,
    target: Option<&String>,
    relation: &str,
    role: &str,
) -> EdgeRow {
    EdgeRow {
        source_ref: val(owner),
        target_ref: target.cloned(),
        relation: val(relation),
        semantic: val(role),
        mechanism: val("go-types"),
        language: val("go"),
        provider_id: val(ID),
        confidence: val(if target.is_some() {
            "EXTRACTED"
        } else {
            "UNRESOLVED"
        }),
        resolution: val(if target.is_some() {
            "exact"
        } else {
            "unresolved"
        }),
        is_external: Some(i64::from(target.is_none())),
        source_file: val(&f.path),
        source_location: Some(location(f, r)),
        begin_line: Some(r.begin_line.into()),
        begin_column: Some(r.begin_column.into()),
        end_line: Some(r.end_line.into()),
        end_column: Some(r.end_column.into()),
        source_ordinal: Some(0),
        source_module: val(&f.module),
        source_scope: val(&f.scope),
        source_is_key: Some(1),
        target_is_key: Some(1),
        resolved_source: val(owner),
        resolved_target: target.cloned(),
        producer_id: val(ID),
        ..Default::default()
    }
}

pub(super) fn emit(
    s: &Selected,
    descriptor: &str,
    profile: &str,
    push: &mut Emit<'_>,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let mut sources = BTreeMap::new();
    let mut ids = Ids::new();
    for f in s
        .manifest
        .files
        .iter()
        .filter(|s| s.language == "go" && !s.auxiliary)
    {
        check()?;
        let path = &s.config.files[&f.path].blob;
        ensure!(
            path.metadata()?.len() == f.size && f.size <= MAX_FRAME as u64,
            "GO_SOURCE_SIZE"
        );
        let text = std::fs::read_to_string(path)?;
        ensure!(hash(&text) == f.hash, "GO_SOURCE_SHA");
        let positions = SourcePositions::new(&text, SourceLineBreaks::Lf, &|_, _| Ok(()))?;
        sources.insert(
            f.path.as_str(),
            Source {
                file: f,
                text,
                positions,
                issues: BTreeMap::new(),
                package: false,
            },
        );
    }
    push(
        ProviderRow {
            provider_id: val(ID),
            language: val("go"),
            provider_version: val(go::TOOLCHAIN),
            operations: val(r#"["declarations","references","calls","comments"]"#),
            limitations: val(r#"["runtime_dispatch_unsupported","cgo_unsupported"]"#),
            profile_hash: val(profile),
        }
        .into_row(""),
    )?;
    visit(&s.output, descriptor, check, |fact| {
        let src = sources
            .get_mut(fact.file.as_str())
            .context("GO_FACT_SOURCE")?;
        let range = src.range(fact.start, fact.end)?;
        match fact.record.context("GO_FACT_RECORD")? {
            Record::Declaration(d) => src.declaration(d, &range, &mut ids, push),
            Record::Relation(v) => src.relation(v, &range, &ids, &s.config.hash, push),
            Record::Comment(c) => src.comment(c, range, &ids, push),
            Record::Diagnostic(d) => {
                src.issue(
                    &d.reason,
                    if d.reason == "GO_PARSE" {
                        &CAPS
                    } else {
                        &["REFERENCES", "CALLS", "AGGREGATE"]
                    },
                );
                let f = src.file;
                push(
                    DiagnosticRow {
                        severity: val("error"),
                        code: val(&d.reason),
                        phase: val("analysis"),
                        source_file: val(&f.path),
                        module: val(&f.module),
                        scope: val(&f.scope),
                        language: val("go"),
                        provider_id: val(ID),
                        provider_reason: val(&d.message),
                        reason_code: val(&d.reason),
                        occurrence_count: Some(1),
                        sample: Some(d.message),
                        ..Default::default()
                    }
                    .into_row(&f.world),
                )
            }
        }
    })?;
    for src in sources.values_mut() {
        src.coverage(push)?;
    }
    push(
        ProjectMetaRow {
            key: val("graph_semantics_version"),
            value: Some(GRAPH_SEMANTICS_VERSION.to_string()),
        }
        .into_row(""),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_initializer_is_a_relation_and_name_ranges_are_verified() -> Result<()> {
        let file = SourceUnit {
            path: "p.go".into(),
            hash: String::new(),
            size: 0,
            module: "m".into(),
            world: "main".into(),
            scope: "MAIN".into(),
            language: "go".into(),
            auxiliary: false,
        };
        let text = String::from("var A, B = pair()");
        let positions = SourcePositions::new(&text, SourceLineBreaks::Lf, &|_, _| Ok(()))?;
        let mut source = Source {
            file: &file,
            text,
            positions,
            issues: BTreeMap::new(),
            package: false,
        };
        let span = source.range(4, 17)?;
        let mut ids = Ids::from([
            ("region".into(), "initializer".into()),
            ("a".into(), "first".into()),
        ]);
        let invalid = p::Declaration {
            key: "b".into(),
            name: "B".into(),
            qualified: "p.B".into(),
            visibility: "public".into(),
            kind: "variable".into(),
            name_start: 4,
            name_end: 5,
            ..Default::default()
        };
        let error = source
            .declaration(invalid, &span, &mut ids, &mut |_| {
                panic!("invalid declaration")
            })
            .unwrap_err();
        assert!(error.to_string().contains("GO_NAME_RANGE"));
        let relation = p::Relation {
            owner: "region".into(),
            target: "a".into(),
            relation: "INITIALIZES".into(),
            role: "initializer".into(),
            ..Default::default()
        };
        let mut rows = Vec::new();
        source.relation(relation, &span, &ids, "", &mut |row| {
            rows.push(row);
            Ok(())
        })?;
        assert_eq!(rows.len(), 1);
        let edge = codeana_contracts::graph_rows::EdgeView::read(&rows[0]).unwrap();
        assert_eq!(edge.relation, Some("INITIALIZES"));
        assert_eq!(edge.resolved_source, Some("initializer"));
        assert_eq!(edge.resolved_target, Some("first"));
        Ok(())
    }

    #[test]
    fn verify_sealed_facts_before_acknowledgement() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().canonicalize()?.join("go.rows");
        let fact = p::Fact {
            file: "a.go".into(),
            ..Default::default()
        };
        let bytes = fact.encode_to_vec();
        let valid = [
            b"GOF1".as_slice(),
            &(bytes.len() as u32).to_be_bytes(),
            &bytes,
        ]
        .concat();
        let descriptor = format!("1 {} {}", valid.len(), hash(&valid));
        let save = |bytes: &[u8]| std::fs::write(&path, bytes);
        save(&valid)?;
        visit(&path, &descriptor, &|| Ok(()), |decoded| {
            ensure!(decoded == fact);
            Ok(())
        })?;
        for bad in ["invalid", "0 4 bad", &format!("1 {} bad", valid.len())] {
            assert!(visit(&path, bad, &|| Ok(()), |_| Ok(())).is_err());
        }
        for at in [0, 4, 7, 8, valid.len() - 1] {
            let mut damaged = valid.clone();
            damaged[at] ^= 0x7f;
            save(&damaged)?;
            assert!(visit(&path, &descriptor, &|| Ok(()), |_| Ok(())).is_err());
        }
        save(&valid)?;
        assert!(
            visit(&path, &descriptor, &|| anyhow::bail!("cancelled"), |_| Ok(
                ()
            ))
            .is_err()
        );
        Ok(())
    }
}
