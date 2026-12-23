//! Syntax-only traversal, independent of Cargo and semantic databases.
use anyhow::{Result, ensure};
use codeana_contracts::worker::{DeclarationSource, SyntaxDeclaration};
use codeana_model::rust::DeclarationKind;
use ra_ap_syntax::{AstNode, SyntaxKind, SyntaxNode, ast};

pub fn extract(file: &DeclarationSource, edition: &str) -> Result<Vec<SyntaxDeclaration>> {
    let edition = edition
        .parse()
        .map_err(|_| anyhow::anyhow!("unsupported_version"))?;
    let parse = ast::SourceFile::parse(&file.text, edition);
    ensure!(parse.errors().is_empty(), "syntax_error");
    let mut rows = Vec::new();
    visit(parse.tree().syntax(), &mut Vec::new(), &mut rows, 0)?;
    Ok(rows)
}

fn visit(
    node: &SyntaxNode,
    scope: &mut Vec<String>,
    rows: &mut Vec<SyntaxDeclaration>,
    depth: usize,
) -> Result<()> {
    ensure!(depth <= 128 && rows.len() <= 8192, "declaration_limit");
    let mut nested = false;
    if let Some((name, kind, _)) = crate::extract::item(node) {
        let stop = node
            .children()
            .find(|child| {
                matches!(
                    child.kind(),
                    SyntaxKind::BLOCK_EXPR
                        | SyntaxKind::ASSOC_ITEM_LIST
                        | SyntaxKind::ITEM_LIST
                        | SyntaxKind::VARIANT_LIST
                        | SyntaxKind::RECORD_FIELD_LIST
                )
            })
            .map_or(node.text_range().end(), |n| n.text_range().start());
        let header = node
            .descendants_with_tokens()
            .filter_map(|n| n.into_token())
            .take_while(|t| t.text_range().start() < stop)
            .filter(|t| !t.kind().is_trivia())
            .map(|t| t.text().to_string())
            .collect::<Vec<_>>()
            .join(" ");
        if kind != DeclarationKind::Impl {
            rows.push(SyntaxDeclaration {
                scope: scope.clone(),
                kind: kind.to_string(),
                name: name.clone(),
                header: header.clone(),
                start_byte: node.text_range().start().into(),
                end_byte: node.text_range().end().into(),
                ..Default::default()
            });
        }
        if !matches!(
            kind,
            DeclarationKind::Impl
                | DeclarationKind::Trait
                | DeclarationKind::Struct
                | DeclarationKind::Enum
                | DeclarationKind::Module
                | DeclarationKind::Union
                | DeclarationKind::Variant
        ) {
            return Ok(());
        }
        scope.push(if kind == DeclarationKind::Impl {
            header
        } else {
            name
        });
        nested = true;
    }
    for child in node.children() {
        if !matches!(
            child.kind(),
            SyntaxKind::TOKEN_TREE | SyntaxKind::BLOCK_EXPR
        ) {
            visit(&child, scope, rows, depth + 1)?;
        }
    }
    if nested {
        scope.pop();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_edition_and_owners_without_cargo() {
        let file = |text: &str| DeclarationSource {
            text: text.into(),
            path: "lib.rs".into(),
            ..Default::default()
        };
        let source = file(
            "mod a { pub struct S { pub n: i32 } impl S { pub fn f(&self) { fn local() {} } } trait T { fn f(&self); } }",
        );
        let rows = extract(&source, "2021").unwrap();
        let owners = rows
            .iter()
            .filter(|d| d.name == "f")
            .map(|d| d.scope.clone())
            .collect::<Vec<_>>();
        assert_eq!(owners, [vec!["a", "impl S"], vec!["a", "T"]]);
        assert!(
            rows.iter()
                .any(|d| d.name == "n" && d.header.starts_with("pub"))
        );
        assert!(rows.iter().all(|d| !d.header.contains("local")));
        assert!(extract(&file("fn ("), "2024").is_err());
        assert!(extract(&source, "9999").is_err());
    }
}
