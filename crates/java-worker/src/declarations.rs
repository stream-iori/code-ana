//! Parse-only Java requests use the normal engine owner and the matching compiler bridge.
use crate::backend::ProductEngine;
use anyhow::{Context, Result, ensure};
use codeana_contracts::worker as w;
use serde::{Deserialize, Serialize};
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    operation: String,
    version: u32,
    pub scratch: PathBuf,
    release: u32,
    bridge: PathBuf,
    java_home: PathBuf,
    timeout_ms: u64,
    files: Vec<w::DeclarationSource>,
}

pub(crate) async fn extract(
    engine: &mut ProductEngine,
    bridge: &Path,
    batch: w::ExtractDeclarations,
) -> Result<Vec<w::DeclarationResult>> {
    let release = batch.version.parse::<u32>()?;
    let name = codeana_model::java_compiler_bridge(release).context("JAVA_TARGET_REQUIRED")?;
    ensure!(
        batch.backend == "java"
            && batch.files.iter().all(|f| f.language == "java")
            && Path::new(&batch.java_home).is_absolute()
            && Path::new(&batch.scratch).is_absolute(),
        "JAVA_DECLARATION_REQUEST"
    );
    let request = Request {
        operation: "declarations".into(),
        version: codeana_model::JAVA_ANALYSIS_VERSION,
        scratch: batch.scratch.into(),
        release,
        bridge: bridge.with_file_name(name),
        java_home: batch.java_home.into(),
        timeout_ms: batch.deadline_ms.context("DECLARATION_DEADLINE")?,
        files: batch.files,
    };
    engine.start(serde_json::to_vec(&request)?).await?;
    ensure!(
        engine.ready().await? == crate::state::RunState::Complete,
        "JAVA_DECLARATIONS_FAILED"
    );
    let file = engine.result_file(64 << 20, &request.scratch).await?;
    engine.finish().await?;
    decode(
        BufReader::new(file.reopen()?),
        &request.files,
        &batch.version,
    )
}

fn number(input: &mut impl Read) -> Result<i32> {
    let mut bytes = [0; 4];
    input.read_exact(&mut bytes)?;
    Ok(i32::from_be_bytes(bytes))
}

fn text(input: &mut impl Read) -> Result<String> {
    let len = usize::try_from(number(input)?)?;
    ensure!(len <= 4 << 20, "DECLARATION_FIELD_LIMIT");
    let mut data = vec![0; len];
    input.read_exact(&mut data)?;
    Ok(String::from_utf8(data)?)
}

fn decode(
    mut input: impl Read,
    files: &[w::DeclarationSource],
    version: &str,
) -> Result<Vec<w::DeclarationResult>> {
    let mut results = Vec::new();
    for file in files {
        let id = u32::try_from(number(&mut input)?)?;
        ensure!(id == file.id, "DECLARATION_RESULT_ID");
        let count = number(&mut input)?;
        ensure!((-2..=8192).contains(&count), "DECLARATION_COUNT");
        let mut result = w::DeclarationResult {
            id,
            parser: "javac".into(),
            version: version.into(),
            reason: match count {
                -1 => "syntax_error",
                -2 => "declaration_limit",
                _ => "",
            }
            .into(),
            last: results.len() + 1 == files.len(),
            declarations: vec![],
        };
        // javac positions are UTF-16 offsets. Never round an invalid surrogate boundary.
        let mut offsets = vec![0];
        for (i, ch) in file.text.char_indices() {
            if ch.len_utf16() == 2 {
                offsets.push(u32::MAX);
            }
            offsets.push(u32::try_from(i + ch.len_utf8())?);
        }
        let offset = |p: i32| -> Result<u32> {
            offsets
                .get(usize::try_from(p)?)
                .copied()
                .filter(|&n| n != u32::MAX)
                .context("DECLARATION_RANGE")
        };
        for _ in 0..count {
            let depth = number(&mut input)?;
            ensure!((0..=128).contains(&depth), "DECLARATION_SCOPE");
            let scope = (0..depth)
                .map(|_| text(&mut input))
                .collect::<Result<_>>()?;
            let kind = text(&mut input)?;
            let name = text(&mut input)?;
            let header = text(&mut input)?;
            let digest = codeana_model::hash(header.as_bytes());
            let start_byte = offset(number(&mut input)?)?;
            let end_byte = offset(number(&mut input)?)?;
            let line = u32::try_from(number(&mut input)?)?;
            result.declarations.push(w::SyntaxDeclaration {
                scope,
                kind,
                name,
                header,
                digest,
                line,
                start_byte,
                end_byte,
            });
        }
        results.push(result);
    }
    ensure!(input.read(&mut [0])? == 0, "DECLARATION_TRAILING_BYTES");
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_checks_id_and_utf16_boundaries_before_delivery() -> Result<()> {
        let files = [w::DeclarationSource {
            id: 7,
            text: "😀class A {}".into(),
            ..Default::default()
        }];
        let mut bytes = Vec::new();
        for number in [7i32, 1, 0] {
            bytes.extend(number.to_be_bytes());
        }
        for field in ["class_declaration", "A", "class A"] {
            bytes.extend((field.len() as i32).to_be_bytes());
            bytes.extend(field.as_bytes());
        }
        let start = bytes.len();
        for number in [2i32, 12, 1] {
            bytes.extend(number.to_be_bytes());
        }
        let rows = decode(bytes.as_slice(), &files, "17")?;
        assert_eq!(rows[0].declarations[0].start_byte, 4);
        assert_eq!(rows[0].declarations[0].end_byte, 14);
        bytes[start + 3] = 1;
        assert!(decode(bytes.as_slice(), &files, "17").is_err());
        bytes[start + 3] = 2;
        bytes[3] = 8;
        assert!(decode(bytes.as_slice(), &files, "17").is_err());
        bytes[3] = 7;
        bytes.push(0);
        assert!(decode(bytes.as_slice(), &files, "17").is_err());
        let limited = [7i32, -2]
            .into_iter()
            .flat_map(i32::to_be_bytes)
            .collect::<Vec<_>>();
        let rows = decode(limited.as_slice(), &files, "8")?;
        assert_eq!(rows[0].reason, "declaration_limit");
        assert!(rows[0].declarations.is_empty());
        Ok(())
    }
}
