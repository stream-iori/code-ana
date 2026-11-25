//! Consume sealed Anatomist protobuf rows; no Fact IR conversion or global dedup database.
use anyhow::{Result, ensure};
use codeana_contracts::graph_delivery::Descriptor;
use codeana_contracts::{graph::Row, graph_delivery::OutputLimits};
use codeana_graph_io::archive::Builder;
#[cfg(test)]
use codeana_graph_io::archive::GraphArchive;
#[cfg(test)]
use codeana_model::Manifest;
use codeana_model::Owner;
use std::{io::Read, path::Path};

/// Maximum size of the FFI control descriptor. Graph rows travel in the archive.
pub const MAX_DESCRIPTOR_BYTES: u64 = 64 << 20;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    version: u32,
    mode: String,
    replacements: Vec<Owner>,
    #[serde(rename = "graph_archive")]
    archive: Descriptor,
}

#[allow(clippy::too_many_arguments)]
fn load_into(
    input: impl Read,
    limits: OutputLimits,
    root: &Path,
    consume: bool,
    mut begin: impl FnMut(&str, &[Owner]) -> Result<()>,
    emit: impl FnMut(Row) -> Result<()>,
    check: impl Fn() -> Result<()>,
) -> Result<(String, Vec<Owner>)> {
    let envelope: Envelope = serde_json::from_reader(input.take(MAX_DESCRIPTOR_BYTES))?;
    ensure!(
        envelope.version == codeana_model::JAVA_ANALYSIS_VERSION,
        "JAVA_MODEL_VERSION_MISMATCH"
    );
    ensure!(
        matches!(envelope.mode.as_str(), "full" | "delta"),
        "INVALID_MODE"
    );
    codeana_graph_io::reader::read_descriptor(
        &envelope.archive,
        limits,
        root,
        consume,
        None,
        || begin(&envelope.mode, &envelope.replacements),
        emit,
        check,
    )?;
    Ok((envelope.mode, envelope.replacements))
}
pub fn read_owned_stream(
    input: impl Read,
    limits: OutputLimits,
    root: &Path,
    begin: impl FnMut(&str, &[Owner]) -> Result<()>,
    emit: impl FnMut(Row) -> Result<()>,
    check: impl Fn() -> Result<()>,
) -> Result<()> {
    load_into(input, limits, root, true, begin, emit, check)?;
    Ok(())
}
#[cfg(test)]
pub fn read_owned(
    input: impl Read,
    _manifest: &Manifest,
    limits: OutputLimits,
    root: &Path,
) -> Result<GraphArchive> {
    let mut archive = Builder::new(Some(root), limits.bytes, limits.facts)?;
    load_into(
        input,
        limits,
        root,
        true,
        |_, _| Ok(()),
        |r| archive.push(&r),
        || Ok(()),
    )?;
    archive.seal()
}
pub fn probe(bytes: &[u8], root: &Path) -> Result<Vec<u8>> {
    let mut rows = Vec::new();
    let (mode, replacements) = load_into(
        bytes,
        OutputLimits::default(),
        root,
        false,
        |_, _| Ok(()),
        |r| {
            rows.push(r);
            Ok(())
        },
        || Ok(()),
    )?;
    Ok(serde_json::to_vec(
        &serde_json::json!({"version":codeana_model::JAVA_ANALYSIS_VERSION,"mode":mode,"replacements":replacements,"rows":rows}),
    )?)
}
pub fn probe_archive(
    bytes: &[u8],
    root: &Path,
    limits: OutputLimits,
    destination: &Path,
) -> Result<String> {
    let mut archive = Builder::new(Some(root), limits.bytes, limits.facts)?;
    let (mode, replacements) = load_into(
        bytes,
        limits,
        root,
        false,
        |_, _| Ok(()),
        |r| archive.push(&r),
        || Ok(()),
    )?;
    let sealed = archive.seal()?;
    std::fs::copy(sealed.path(), destination)?;
    Ok(serde_json::to_string(
        &serde_json::json!({"version":codeana_model::JAVA_ANALYSIS_VERSION,"mode":mode,"replacements":replacements,"graph_archive":{"format":"GRA1","path":destination,"count":sealed.count,"bytes":sealed.bytes,"sha256":sealed.checksum}}),
    )?)
}
#[cfg(test)]
mod tests {
    use super::*;
    use codeana_contracts::graph::{Cell, Table, cell::Value};
    fn archive(root: &Path) -> Result<(GraphArchive, serde_json::Value)> {
        let mut builder = Builder::new(Some(root), 1 << 20, 100)?;
        builder.push(&Row {
            world: String::new(),
            table: Table::ProjectMeta as i32,
            cells: vec![
                Cell {
                    value: Some(Value::Text("中文😀".into())),
                },
                Cell { value: None },
            ],
        })?;
        let archive = builder.seal()?;
        let value = serde_json::json!({"version":codeana_model::JAVA_ANALYSIS_VERSION,"mode":"full","replacements":[],"graph_archive":{"format":"GRA1","path":archive.path(),"count":archive.count,"bytes":archive.bytes,"sha256":archive.checksum}});
        Ok((archive, value))
    }
    #[test]
    fn late_sha_failure_does_not_delete_or_certify_provisional_rows() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (archive, mut value) = archive(root.path())?;
        value["graph_archive"]["sha256"] = serde_json::json!("wrong");
        let mut observed = 0;
        assert!(
            load_into(
                serde_json::to_vec(&value)?.as_slice(),
                OutputLimits::default(),
                root.path(),
                true,
                |_, _| Ok(()),
                |_| {
                    observed += 1;
                    Ok(())
                },
                || Ok(())
            )
            .is_err()
        );
        assert_eq!(observed, 1);
        assert!(archive.path().exists());
        Ok(())
    }
    #[test]
    fn valid_consumption_releases_only_owned_archive_and_old_format_is_rejected() -> Result<()> {
        let root = tempfile::tempdir()?;
        let (archive, value) = archive(root.path())?;
        let result = read_owned(
            serde_json::to_vec(&value)?.as_slice(),
            &Manifest::default(),
            OutputLimits::default(),
            root.path(),
        )?;
        assert!(!archive.path().exists());
        assert_eq!(result.count, 1);
        let (_, mut old) = self::archive(root.path())?;
        old["version"] = serde_json::json!(8);
        assert!(probe(&serde_json::to_vec(&old)?, root.path()).is_err());
        Ok(())
    }
}
