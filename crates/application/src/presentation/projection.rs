//! Public fact views. Storage aliases never determine the ordinary declaration shape.
use super::{Fact, FactKind, FactRecord, Map, Result, Serialize, SourceRange, Value};
use serde_json::json;

pub(super) fn signature(f: &Fact) -> Option<&str> {
    if !f.signature.is_empty() && f.signature != f.id.as_str() {
        Some(&f.signature)
    } else {
        f.attributes
            .signature
            .as_ref()
            .map(String::as_str)
            .filter(|s| !s.is_empty() && *s != f.id.as_str())
    }
}

fn coordinates(r: &SourceRange) -> [Option<i64>; 4] {
    [r.begin_line, r.begin_column, r.end_line, r.end_column]
}

#[derive(Serialize)]
struct Declaration<'a> {
    id: &'a str,
    kind: &'a str,
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    signature: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    language: Option<&'a String>,
    path: &'a str,
    world: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    range: Option<[Option<i64>; 4]>,
    declaration_resolved: bool,
    evidence_complete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    depth: Option<u32>,
}

pub(super) fn summary(row: &FactRecord) -> Result<Value> {
    let f = &row.fact;
    let a = &f.attributes;
    let mut value = serde_json::to_value(Declaration {
        id: f.id.as_str(),
        name: &f.name,
        kind: a.element_kind(),
        language: a.language.as_ref(),
        signature: signature(f),
        path: &f.source,
        world: &f.owner.world,
        range: a
            .name_range
            .as_ref()
            .or(a.declaration_range.as_ref())
            .or(a.source_range.as_ref())
            .map(coordinates),
        declaration_resolved: f.declaration_resolved,
        evidence_complete: f.evidence_complete,
        depth: row.depth,
    })?;
    if !f.lexical_parent.is_empty() {
        value["lexical_parent"] = json!(f.lexical_parent);
    }
    if !f.declaring_owner.is_empty() {
        value["declaring_owner"] = json!(f.declaring_owner);
    }
    if let Some(issue) = a.owner_issue.as_ref() {
        value["owner_issue"] = json!(issue);
    }
    Ok(value)
}

pub(super) fn site(row: &FactRecord) -> Value {
    let f = &row.fact;
    let targets:Vec<_>=row.call_targets.iter().map(|t|{
        let mut v=json!({"target":t.target,"status":t.status,"evidence_complete":t.evidence_complete});
        if let Some(kind)=&t.target_kind {v["target_kind"]=json!(kind);}
        if let Some(origin)=&t.target_origin {v["target_origin"]=json!(origin);}
        v
    }).collect();
    json!({"id":f.id,"caller":f.caller,"name":f.name,"path":f.source,"world":f.owner.world,
        "status":f.status,"range":f.attributes.site_range.as_ref().or(f.attributes.source_range.as_ref()).map(coordinates),
        "site_evidence":row.site_evidence,"evidence_complete":f.evidence_complete,"call_targets":targets})
}

/// Only remove known relational aliases. Opaque nested extension values remain untouched.
pub(super) fn detail(fields: &mut Map<String, Value>, f: &Fact) {
    fields.retain(|k, v| {
        !matches!(
            k.as_str(),
            "relation" | "target" | "status" | "span" | "signature"
        ) || !(v.is_null() || v.as_str() == Some(""))
    });
    if f.kind == FactKind::Declaration {
        fields.remove("signature");
        if let Some(s) = signature(f) {
            fields.insert("signature".into(), json!(s));
        }
    }
    if let Some(attrs) = fields.get_mut("attributes").and_then(Value::as_object_mut) {
        if attrs.get("source_range").is_some()
            && ["declaration_range", "site_range", "region_range"]
                .iter()
                .any(|k| attrs.get(*k) == attrs.get("source_range"))
        {
            attrs.remove("source_range");
        }
        for key in [
            "id",
            "label",
            "symbol_id",
            "upstream_id",
            "metadata",
            "source_file",
            "world",
            "source_location",
            "declaration_source_location",
            "fact_hash",
            "schema_version",
            "upstream_producer",
            "entity_kind",
            "language_kind",
            "begin_line",
            "begin_column",
            "end_line",
            "end_column",
            "declaration_begin_line",
            "declaration_begin_column",
            "declaration_end_line",
            "declaration_end_column",
        ] {
            attrs.remove(key);
        }
        if attrs.get("signature").and_then(Value::as_str) == signature(f) {
            attrs.remove("signature");
        }
        for k in [
            "namespace",
            "declaration_namespace",
            "declaring_type",
            "type_kind",
            "package",
        ] {
            if attrs.get(k).is_some_and(Value::is_null) {
                attrs.remove(k);
            }
        }
    }
}
