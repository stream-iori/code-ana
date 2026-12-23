//! Ruff syntax only. A function body cannot contribute module or class members.
use anyhow::{Result, ensure};
use codeana_contracts::worker::{DeclarationSource, SyntaxDeclaration};
use ruff_python_ast::{Stmt, token::TokenKind};
use ruff_text_size::Ranged;

pub fn extract(file: &DeclarationSource, version: &str) -> Result<Vec<SyntaxDeclaration>> {
    ensure!(version == "0.0.14", "unsupported_version");
    let parsed = ruff_python_parser::parse_module(&file.text)
        .map_err(|_| anyhow::anyhow!("syntax_error"))?;
    let mut rows = Vec::new();
    let mut pending = vec![(&parsed.syntax().body[..], Vec::<String>::new())];
    while let Some((suite, scope)) = pending.pop() {
        ensure!(scope.len() <= 128, "declaration_limit");
        for item in suite {
            let (kind, name, body) = match item {
                Stmt::FunctionDef(f) => ("function", f.name.to_string(), &f.body),
                Stmt::ClassDef(c) => ("class", c.name.to_string(), &c.body),
                _ => continue,
            };
            if kind == "class" {
                let mut nested = scope.clone();
                nested.push(name.clone());
                pending.push((body, nested));
            }
            let start_byte = item.start().to_u32();
            let stop = body
                .first()
                .ok_or_else(|| anyhow::anyhow!("syntax_error"))?
                .start()
                .to_usize();
            let source = &file.text[start_byte as usize..stop];
            let mut lexer =
                ruff_python_parser::lexer::lex(source, ruff_python_parser::Mode::Module);
            let mut tokens = Vec::new();
            loop {
                match lexer.next_token() {
                    TokenKind::EndOfFile => break,
                    TokenKind::Indent
                    | TokenKind::Dedent
                    | TokenKind::Comment
                    | TokenKind::Newline
                    | TokenKind::NonLogicalNewline => continue,
                    _ => tokens.push(&source[lexer.current_range()]),
                }
            }
            rows.push(SyntaxDeclaration {
                scope: scope.clone(),
                kind: kind.into(),
                name,
                header: tokens.join(" "),
                start_byte,
                end_byte: item.end().to_u32(),
                ..Default::default()
            });
            ensure!(rows.len() <= 8192, "declaration_limit");
        }
    }
    Ok(rows)
}
