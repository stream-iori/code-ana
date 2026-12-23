//! Common bounds and coordinate validation for parse-only batches.
use anyhow::{Result, ensure};
use codeana_contracts::{envelope, worker as w, worker::envelope::Body};
use codeana_model::{SourcePositions, source_positions::SourceLineBreaks};
use prost::Message;
use tokio::io::AsyncWrite;

pub fn parse(
    batch: w::ExtractDeclarations,
    parser: &str,
    backend: codeana_model::AnalysisBackend,
    mut extract: impl FnMut(&w::DeclarationSource, &str) -> Result<Vec<w::SyntaxDeclaration>>,
) -> Result<Vec<w::DeclarationResult>> {
    let deadline = crate::analysis::task_deadline(batch.deadline_ms)?;
    ensure!(
        batch.backend == backend.as_str() && !batch.version.is_empty(),
        "DECLARATION_BACKEND"
    );
    let mut results = Vec::new();
    let mut remaining = codeana_model::MAX_RESULT - 128 * 512;
    for file in &batch.files {
        crate::analysis::remaining_ms(deadline)?;
        ensure!(
            codeana_model::SourceLanguage::lookup(&file.language)
                .is_some_and(|language| backend.supports(language)),
            "DECLARATION_LANGUAGE"
        );
        let mut result = w::DeclarationResult {
            id: file.id,
            parser: parser.to_owned(),
            version: batch.version.clone(),
            last: results.len() + 1 == batch.files.len(),
            ..Default::default()
        };
        match extract(file, &batch.version) {
            Ok(mut declarations)
                if declarations.len() <= 8192
                    && declarations.iter().all(|d| d.scope.len() <= 128) =>
            {
                let positions = SourcePositions::new(
                    &file.text,
                    SourceLineBreaks::for_language(&file.language),
                    &|_, _| Ok(()),
                )?;
                for d in &mut declarations {
                    ensure!(
                        d.start_byte <= d.end_byte
                            && file.text.is_char_boundary(d.end_byte as usize),
                        "DECLARATION_RANGE"
                    );
                    d.line = positions
                        .position(&file.text, d.start_byte as usize, &|_, _| Ok(()))?
                        .0;
                    d.digest = codeana_model::hash(&d.header);
                }
                result.declarations = declarations;
                let bytes = result.encoded_len();
                if bytes > (codeana_model::MAX_FRAME - 512).min(remaining) {
                    result.declarations = Vec::new();
                    result.reason = "declaration_limit".into();
                } else {
                    remaining -= bytes;
                }
            }
            Ok(_) => result.reason = "declaration_limit".into(),
            Err(e) => {
                result.reason = match e.to_string().as_str() {
                    "syntax_error" => "syntax_error",
                    "declaration_limit" => "declaration_limit",
                    "unsupported_version" => "unsupported_version",
                    _ => "extraction_failed",
                }
                .into()
            }
        }
        results.push(result);
    }
    Ok(results)
}

pub async fn deliver(
    writer: &mut (impl AsyncWrite + Unpin),
    attempt: &str,
    results: Vec<w::DeclarationResult>,
) -> Result<()> {
    for result in results {
        crate::write_frame(writer, &envelope(attempt, Body::DeclarationResult(result))).await?;
    }
    Ok(())
}

/// Synchronous parse-only extension of the Go and TypeScript SDKs.
pub type ParseSource = unsafe extern "C" fn(*const u8, u32, *const u8, u32, *mut u8, u32) -> i32;

/// # Safety
/// The function must belong to the live, verified SDK and must neither retain
/// buffers nor access bytes outside the supplied lengths.
pub unsafe fn native_bytes(parse: ParseSource, file: &w::DeclarationSource) -> Result<Vec<u8>> {
    let mut data = Vec::<u8>::with_capacity(codeana_model::MAX_FRAME);
    // SAFETY: input slices live through this synchronous call. Output is exclusively
    // borrowed, and the pinned library initializes the reported prefix before returning.
    let status = unsafe {
        parse(
            file.path.as_ptr(),
            u32::try_from(file.path.len())?,
            file.text.as_ptr(),
            u32::try_from(file.text.len())?,
            data.as_mut_ptr(),
            codeana_model::MAX_FRAME as u32,
        )
    };
    match status {
        -1 => anyhow::bail!("syntax_error"),
        -2 => anyhow::bail!("declaration_limit"),
        n if n > 0 && n as usize <= codeana_model::MAX_FRAME => {
            // SAFETY: a successful call wrote this many bytes within capacity.
            unsafe {
                data.set_len(n as usize);
            }
            Ok(data)
        }
        _ => anyhow::bail!("DECLARATION_SDK_FAILURE"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_model::AnalysisBackend;

    #[test]
    fn an_overflow_or_error_never_produces_partial_declarations() {
        let batch = w::ExtractDeclarations {
            backend: "rust".into(),
            version: "2024".into(),
            deadline_ms: Some(10000),
            files: (0..5)
                .map(|id| w::DeclarationSource {
                    id,
                    path: "lib.rs".into(),
                    language: "rust".into(),
                    text: "fn call() {}".into(),
                })
                .collect(),
            ..Default::default()
        };
        let results = parse(
            batch,
            "test",
            AnalysisBackend::Rust,
            |source, _| match source.id {
                0 => Ok(vec![w::SyntaxDeclaration {
                    scope: vec![String::new(); 129],
                    ..Default::default()
                }]),
                1 => anyhow::bail!("syntax_error"),
                2 => anyhow::bail!("unsupported_version"),
                3 => anyhow::bail!("internal diagnostic"),
                _ => Ok(vec![w::SyntaxDeclaration {
                    header: "fn call()".into(),
                    end_byte: 9,
                    ..Default::default()
                }]),
            },
        )
        .unwrap();
        assert!(
            results[..4]
                .iter()
                .all(|row| row.declarations.is_empty() && !row.last)
        );
        assert_eq!(
            results
                .iter()
                .map(|r| r.reason.as_str())
                .collect::<Vec<_>>(),
            [
                "declaration_limit",
                "syntax_error",
                "unsupported_version",
                "extraction_failed",
                ""
            ]
        );
        assert!(results[4].last);
        assert_eq!(results[4].declarations[0].line, 1);
    }

    #[test]
    fn native_status_never_exposes_unwritten_bytes() {
        unsafe extern "C" fn fail(
            _: *const u8,
            _: u32,
            _: *const u8,
            size: u32,
            _: *mut u8,
            _: u32,
        ) -> i32 {
            -(size as i32)
        }
        for (n, reason) in [
            (1, "syntax_error"),
            (2, "declaration_limit"),
            (3, "DECLARATION_SDK_FAILURE"),
        ] {
            let input = w::DeclarationSource {
                text: "x".repeat(n),
                ..Default::default()
            };
            // SAFETY: the stub ignores all pointers and returns only negative status codes.
            let error = unsafe { native_bytes(fail, &input) }.unwrap_err();
            assert_eq!(error.to_string(), reason);
        }
    }
}
