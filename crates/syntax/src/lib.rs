//! Extract and diff syntax-level declarations from supplied source.
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use tree_sitter::{Language, Node, ParseOptions, Parser};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Declaration {
    pub scope: Vec<String>,
    pub kind: String,
    pub name: String,
    pub header: String,
    pub line: u32,
}

#[derive(Serialize)]
pub struct Delta {
    pub state: State,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<DeclarationChange>,
}

#[derive(Serialize)]
pub struct DeclarationChange {
    pub change: &'static str,
    pub before: Option<Declaration>,
    pub after: Option<Declaration>,
}

fn grammar(path: &str) -> Option<Language> {
    let extension = Path::new(path).extension()?.to_str()?;
    Some(match extension {
        "go" => tree_sitter_go::LANGUAGE.into(),
        "java" => tree_sitter_java::LANGUAGE.into(),
        "rs" => tree_sitter_rust::LANGUAGE.into(),
        "py" | "pyi" => tree_sitter_python::LANGUAGE.into(),
        "ts" | "mts" | "cts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
        "js" | "jsx" | "mjs" | "cjs" => tree_sitter_javascript::LANGUAGE.into(),
        _ => return None,
    })
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    UnsupportedSource,
    UnchangedSource,
    SyntaxUnavailable,
    Limited,
    Checked,
}

impl Delta {
    pub fn without_changes(state: State) -> Self {
        Self {
            state,
            changes: Vec::new(),
        }
    }
}

pub fn supports(path: &str) -> bool {
    grammar(path).is_some()
}

pub fn same_grammar(before: &str, after: &str) -> bool {
    grammar(before) == grammar(after)
}

pub fn diff(
    before: Option<(&str, &str)>,
    after: Option<(&str, &str)>,
    check: &dyn Fn() -> bool,
) -> Delta {
    let parse = |source: Option<(&str, &str)>| -> Result<Vec<Declaration>> {
        let Some((path, text)) = source else {
            return Ok(vec![]);
        };
        let language = grammar(path).context("SYNTAX_GRAMMAR_UNAVAILABLE")?;
        parse_declarations(&language, text, check)
    };
    let (Ok(before), Ok(after)) = (parse(before), parse(after)) else {
        return Delta::without_changes(State::SyntaxUnavailable);
    };
    let mut changes = differences(before, after);
    let state = if changes.len() > 24 {
        State::Limited
    } else {
        State::Checked
    };
    changes.truncate(24);
    Delta { state, changes }
}

fn parse_declarations(
    language: &Language,
    source: &str,
    check: &dyn Fn() -> bool,
) -> Result<Vec<Declaration>> {
    let mut parser = Parser::new();
    parser.set_language(language)?;
    let mut stop = |_: &tree_sitter::ParseState| check();
    let tree = parser
        .parse_with_options(
            &mut |byte, _| source.as_bytes().get(byte..).unwrap_or_default(),
            None,
            Some(ParseOptions::new().progress_callback(&mut stop)),
        )
        .context("SYNTAX_LIMIT")?;
    ensure!(!tree.root_node().has_error(), "SOURCE_SYNTAX_ERROR");
    let root = tree.root_node();
    if *language == tree_sitter_go::LANGUAGE.into() {
        return go_declarations(root, source, check);
    }
    let mut cursor = root.walk();
    let scope = root
        .named_children(&mut cursor)
        .find(|node| node.kind() == "package_declaration")
        .map(|node| tokens(node, source, node.end_byte()))
        .transpose()?
        .into_iter()
        .collect::<Vec<_>>();
    let mut pending = vec![(root, scope)];
    let mut declarations = Vec::new();
    while let Some((node, mut scope)) = pending.pop() {
        ensure!(!check(), "CANCELLED");
        let kind = node.kind();
        let container = matches!(
            kind,
            "class_declaration"
                | "interface_declaration"
                | "enum_declaration"
                | "record_declaration"
                | "annotation_type_declaration"
                | "class_definition"
                | "struct_item"
                | "enum_item"
                | "trait_item"
                | "mod_item"
                | "namespace_declaration"
                | "internal_module"
                | "impl_item"
                | "union_item"
                | "abstract_class_declaration"
        );
        let callable = matches!(
            kind,
            "method_declaration"
                | "constructor_declaration"
                | "compact_constructor_declaration"
                | "function_item"
                | "function_signature_item"
                | "function_definition"
                | "function_declaration"
                | "generator_function_declaration"
                | "method_definition"
                | "method_signature"
                | "abstract_method_signature"
                | "function_signature"
        );
        let member = matches!(
            kind,
            "field_declaration"
                | "type_alias_declaration"
                | "type_item"
                | "const_item"
                | "static_item"
                | "property_signature"
                | "public_field_definition"
                | "enum_variant"
                | "enum_constant"
        );
        if kind == "field_declaration" && node.child_by_field_name("declarator").is_some() {
            let mut cursor = node.walk();
            let mut fields = node
                .children_by_field_name("declarator", &mut cursor)
                .peekable();
            let prefix = tokens(
                node,
                source,
                fields.peek().expect("first field").start_byte(),
            )?;
            for field in fields {
                if let Some(name) = field.child_by_field_name("name") {
                    let end = field
                        .child_by_field_name("value")
                        .map_or(field.end_byte(), |value| value.start_byte());
                    let header = format!(
                        "{prefix} {}",
                        tokens(field, source, end)?.trim_end_matches(" =")
                    );
                    declarations.push(Declaration {
                        scope: scope.clone(),
                        kind: kind.into(),
                        name: source[name.byte_range()].into(),
                        header,
                        line: u32::try_from(field.start_position().row + 1)?,
                    });
                    ensure!(declarations.len() <= 8192, "DECLARATION_LIMIT");
                }
            }
            continue;
        }
        if container || callable || member || kind == "variable_declarator" {
            let value = node.child_by_field_name("value");
            let name = node.child_by_field_name("name").or_else(|| {
                (kind == "impl_item")
                    .then(|| node.child_by_field_name("type"))
                    .flatten()
            });
            if let Some(name) = name {
                let name = &source[name.byte_range()];
                let body = value.and_then(|value| {
                    matches!(
                        value.kind(),
                        "arrow_function" | "function_expression" | "generator_function"
                    )
                    .then(|| value.child_by_field_name("body"))
                    .flatten()
                });
                let end = node
                    .child_by_field_name("body")
                    .or(body)
                    .or(value)
                    .map_or(node.end_byte(), |body| body.start_byte());
                let header = tokens(node, source, end)?;
                if container && kind == "impl_item" {
                    scope.push(header.clone());
                }
                if kind != "impl_item" {
                    declarations.push(Declaration {
                        scope: scope.clone(),
                        kind: kind.into(),
                        name: name.into(),
                        header,
                        line: u32::try_from(node.start_position().row + 1)?,
                    });
                    ensure!(declarations.len() <= 8192, "DECLARATION_LIMIT");
                    if container {
                        scope.push(name.into());
                    }
                }
            }
            if !container {
                continue;
            }
        }
        if matches!(
            kind,
            "block"
                | "statement_block"
                | "lambda"
                | "lambda_expression"
                | "arrow_function"
                | "function_expression"
                | "macro_definition"
                | "macro_invocation"
        ) && node
            .parent()
            .is_none_or(|parent| parent.kind() != "class_definition")
        {
            continue;
        }
        let mut cursor = node.walk();
        let children = node.named_children(&mut cursor).collect::<Vec<_>>();
        pending.extend(
            children
                .into_iter()
                .rev()
                .map(|child| (child, scope.clone())),
        );
    }
    Ok(declarations)
}

/// Canonicalize syntax tokens, keeping whitespace inside string tokens unchanged.
fn tokens(node: Node<'_>, source: &str, end: usize) -> Result<String> {
    let mut pending = vec![node];
    let mut header = Vec::new();
    let mut size = 0;
    while let Some(node) = pending.pop() {
        if node.start_byte() >= end || node.kind().contains("comment") {
            continue;
        }
        if node.child_count() == 0 {
            let token = &source[node.byte_range()];
            size += token.len() + 1;
            ensure!(size <= 4096, "DECLARATION_HEADER_LIMIT");
            header.push(token);
        } else {
            let mut cursor = node.walk();
            pending.extend(
                node.children(&mut cursor)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev(),
            );
        }
    }
    Ok(header.join(" "))
}

fn go_declarations(
    root: Node<'_>,
    source: &str,
    check: &dyn Fn() -> bool,
) -> Result<Vec<Declaration>> {
    let mut declarations = Vec::new();
    let mut scope = vec![];
    let mut stack = vec![(root, Vec::<String>::new())];
    while let Some((node, mut owners)) = stack.pop() {
        ensure!(!check(), "CANCELLED");
        let kind = node.kind();
        if kind == "package_clause" {
            let name = node.named_child(0).context("GO_PACKAGE")?;
            scope.push(source[name.byte_range()].to_string());
            declarations.push(Declaration {
                scope: vec![],
                kind: kind.into(),
                name: scope[0].clone(),
                header: tokens(node, source, node.end_byte())?,
                line: u32::try_from(name.start_position().row + 1)?,
            });
            continue;
        }
        let mut cursor = node.walk();
        match kind {
            "source_file"
            | "type_declaration"
            | "var_declaration"
            | "const_declaration"
            | "var_spec_list"
            | "struct_type"
            | "interface_type"
            | "field_declaration_list" => {}
            "function_declaration"
            | "method_declaration"
            | "type_spec"
            | "type_alias"
            | "var_spec"
            | "const_spec"
            | "method_elem"
            | "field_declaration"
            | "type_elem" => {
                if let Some(receiver) = node.child_by_field_name("receiver") {
                    let param = receiver.named_child(0).context("GO_RECEIVER")?;
                    let typ = param.child_by_field_name("type").unwrap_or(param);
                    owners.push(tokens(typ, source, typ.end_byte())?);
                }
                let mut names = node
                    .children_by_field_name("name", &mut cursor)
                    .collect::<Vec<_>>();
                if names.is_empty() && matches!(kind, "field_declaration" | "type_elem") {
                    names.push(node.child_by_field_name("type").unwrap_or(node));
                }
                let nested = node.child_by_field_name("type").filter(|t| {
                    kind == "type_spec" && matches!(t.kind(), "struct_type" | "interface_type")
                });
                let end = node
                    .child_by_field_name("body")
                    .or(nested)
                    .map_or(node.end_byte(), |n| n.start_byte());
                for name in names {
                    let text = &source[name.byte_range()];
                    let mut header = tokens(node, source, end)?;
                    if let Some(t) = nested {
                        header.push_str(&format!(" {}", t.kind()));
                    }
                    declarations.push(Declaration {
                        scope: scope.iter().chain(&owners).cloned().collect(),
                        kind: kind.into(),
                        name: text.into(),
                        header,
                        line: u32::try_from(name.start_position().row + 1)?,
                    });
                    ensure!(declarations.len() <= 8192, "DECLARATION_LIMIT");
                    if let Some(ty) = nested {
                        owners.push(text.into());
                        stack.push((ty, owners.clone()));
                    }
                }
                continue;
            }
            _ => continue,
        }
        stack.extend(
            node.named_children(&mut cursor)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(|n| (n, owners.clone())),
        );
    }
    Ok(declarations)
}

#[test]
fn go_receivers_groups_and_bodies() {
    let src = "package p\n type A struct { X, Y int; B }\ntype B interface { Send() }\ntype Alias = A\nconst (X=1;Y=2;)\nfunc (a A) Send(){println(1)}\nfunc (b *B) Send(){}\nfunc Id[T any](x T)T {return x}\n";
    let ds = parse_declarations(&grammar("x.go").unwrap(), src, &|| false).unwrap();
    assert!(ds.iter().any(|d| d.name == "Alias"));
    assert_eq!(ds.iter().filter(|d| d.name == "Send").count(), 3);
    assert!(ds.iter().any(|d| d.scope == ["p", "* B"]));
    let after = src.replace("println(1)", "println(2)");
    assert!(
        diff(Some(("x.go", src)), Some(("x.go", &after)), &|| false)
            .changes
            .is_empty()
    );
    assert_eq!(
        diff(
            Some(("x.go", src)),
            Some(("x.go", &src.replace("X, Y int", "X, Y bool"))),
            &|| false
        )
        .changes
        .len(),
        2
    );
}

type DeclarationGroups = BTreeMap<(Vec<String>, String, String), Vec<Declaration>>;

fn differences(before: Vec<Declaration>, after: Vec<Declaration>) -> Vec<DeclarationChange> {
    fn group(declarations: Vec<Declaration>) -> DeclarationGroups {
        let mut map = BTreeMap::<_, Vec<_>>::new();
        for declaration in declarations {
            map.entry((
                declaration.scope.clone(),
                declaration.kind.clone(),
                declaration.name.clone(),
            ))
            .or_default()
            .push(declaration);
        }
        map
    }
    let mut before = group(before);
    let mut after = group(after);
    let keys = before
        .keys()
        .chain(after.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut changes = Vec::new();
    for key in keys {
        let mut old = before.remove(&key).unwrap_or_default();
        let mut new = after.remove(&key).unwrap_or_default();
        old.retain(|a| {
            let Some(index) = new.iter().position(|b| b.header == a.header) else {
                return true;
            };
            new.remove(index);
            false
        });
        if old.len() == 1 && new.len() == 1 {
            changes.push(DeclarationChange {
                change: "header_changed",
                before: old.pop(),
                after: new.pop(),
            });
        } else {
            changes.extend(old.into_iter().map(|before| DeclarationChange {
                change: "removed",
                before: Some(before),
                after: None,
            }));
            changes.extend(new.into_iter().map(|after| DeclarationChange {
                change: "added",
                before: None,
                after: Some(after),
            }));
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn analyze(path: &str, before: &str, after: &str) -> Result<Vec<DeclarationChange>> {
        let language = grammar(path).unwrap();
        let parse = |text| parse_declarations(&language, text, &|| false);
        Ok(differences(parse(before)?, parse(after)?))
    }

    #[test]
    fn java_fields_keep_names_and_types_without_initializer_noise() -> Result<()> {
        let before = "package p; class C { static int a = 3, b = 4; void f(){ int local = 1; } }";
        let after = "package p; class C { static int a = 7; long b; void f(){ long local = 2; } }";
        let delta = analyze("C.java", before, after)?;
        assert_eq!(delta.len(), 1);
        assert_eq!(delta[0].change, "header_changed");
        assert_eq!(delta[0].before.as_ref().unwrap().name, "b");
        assert_eq!(delta[0].after.as_ref().unwrap().header, "long b");
        let package = analyze("C.java", before, &before.replace("package p", "package q"))?;
        assert!(
            package
                .iter()
                .any(|change| change.after.as_ref().is_some_and(|decl| decl.name == "f"))
        );
        Ok(())
    }

    #[test]
    fn script_function_parameter_changes_and_rejects_broken_syntax() -> Result<()> {
        let before = "export const f = (x: number) => x";
        let body_only = "export const f = (x: number) => x + 1";
        let change = "export const f = (x: string) => x";
        assert!(analyze("a.ts", before, body_only)?.is_empty());
        assert_eq!(analyze("a.ts", before, change)?[0].change, "header_changed");
        assert!(analyze("a.ts", before, "function ( { } some junk").is_err());
        Ok(())
    }

    #[test]
    fn rust_impl_disambiguates_the_owner_of_changed_members() {
        let before = "struct A; struct B; impl A { fn call(&self) {} }";
        let after = "struct A; struct B; impl B { fn call(&self) {} }";
        let delta = diff(Some(("lib.rs", before)), Some(("lib.rs", after)), &|| false);
        assert_eq!(delta.changes.len(), 2);
        assert_eq!(delta.changes[0].before.as_ref().unwrap().scope, ["impl A"]);
        assert_eq!(delta.changes[1].after.as_ref().unwrap().scope, ["impl B"]);
    }

    #[test]
    fn absent_broken_cancelled_and_limited_sources_are_distinct() {
        let text = (0..30)
            .map(|i| format!("function f{i}() {{}}\n"))
            .collect::<String>();
        let added = diff(None, Some(("script.js", &text)), &|| false);
        assert!(matches!(added.state, State::Limited));
        assert_eq!(added.changes.len(), 24);
        assert!(
            added
                .changes
                .iter()
                .all(|declaration| declaration.change == "added")
        );
        let removed = diff(Some(("script.js", &text)), None, &|| false);
        assert!(
            removed
                .changes
                .iter()
                .all(|declaration| declaration.change == "removed")
        );
        let broken = diff(None, Some(("script.tsx", "function {")), &|| false);
        assert!(matches!(broken.state, State::SyntaxUnavailable));
        let cancelled = diff(None, Some(("script.js", &text)), &|| true);
        assert!(matches!(cancelled.state, State::SyntaxUnavailable));
    }
}
