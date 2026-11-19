//! The private Go fact file is validated before the graph stream can finish.
mod projection;
mod quality;

use anyhow::{Context, Result, ensure};
use codeana_contracts::{graph::Row, graph_delivery::OutputLimits, protobuf::typescript::v1 as p};
use codeana_graph_io::archive::{Builder, GraphArchive, RECORD_LIMIT};
use codeana_model::{AnalysisContext, DomainError};
use prost::{Message, encoding::WireType};
use sha2::{Digest, Sha256};
use std::{
    io::{BufReader, Read},
    path::Path,
};

const MAGIC: [u8; 4] = *b"TSF1";

pub struct Input<'a> {
    pub root: &'a Path,
    pub descriptor: &'a p::Archive,
    pub project: &'a p::FrozenProject,
    pub publication_root: &'a str,
    pub profile: &'a str,
    pub compiler_version: &'a str,
    pub limits: OutputLimits,
    pub scratch_bytes: u64,
    pub budget: &'a AnalysisContext,
}

impl Input<'_> {
    pub fn emit(
        self,
        check: &dyn Fn() -> Result<()>,
        mut push: impl FnMut(Row) -> Result<()>,
    ) -> Result<()> {
        let d = self.descriptor;
        check()?;
        ensure!(d.path == "facts.rows", "TYPESCRIPT_FACT_PATH");
        ensure!(
            d.bytes >= 4
                && d.bytes <= self.scratch_bytes
                && d.count <= self.limits.facts
                && d.count <= (d.bytes - 4) / 5,
            "TYPESCRIPT_FACT_DESCRIPTOR"
        );
        let budget = self.budget;
        budget.charge(1, 1, 8192)?;
        let file = codeana_graph_io::reader::open_owned_file(self.root, &self.root.join(&d.path))?;
        ensure!(file.metadata()?.len() == d.bytes, "TYPESCRIPT_FACT_SIZE");
        let mut file = BufReader::new(file);
        let mut magic = [0; 4];
        file.read_exact(&mut magic)?;
        ensure!(magic == MAGIC, "TYPESCRIPT_FACT_MAGIC");
        let mut digest = Sha256::new();
        digest.update(magic);
        let mut remaining = d.bytes - 4;
        let mut bytes = Vec::new();
        let mut projection = projection::Projection::new(&self)?;
        let mut row_count = 0;
        let mut row_bytes: u64 = 4;
        let mut emit = |row: Row| {
            check()?;
            let size = row.encoded_len();
            ensure!(
                size <= RECORD_LIMIT
                    && row_count < self.limits.facts
                    && (size as u64 + 4) <= self.limits.bytes.saturating_sub(row_bytes),
                DomainError::adapter(
                    "TYPESCRIPT_OUTPUT_LIMIT".into(),
                    "graph output limit".to_owned()
                )
            );
            row_count += 1;
            row_bytes += size as u64 + 4;
            push(row)
        };
        projection.providers(&mut emit)?;
        for _ in 0..d.count {
            check()?;
            let mut prefix = [0; 4];
            file.read_exact(&mut prefix)?;
            let size = u32::from_be_bytes(prefix) as usize;
            ensure!(
                remaining >= 4 && size > 0 && size as u64 <= remaining - 4,
                "TYPESCRIPT_FACT_FRAME_SIZE"
            );
            remaining -= size as u64 + 4;
            if size > bytes.capacity() {
                budget.charge(1, 0, (size - bytes.capacity()) as u64)?;
                bytes.clear();
                bytes.try_reserve_exact(size)?;
            }
            bytes.resize(size, 0);
            file.read_exact(&mut bytes)?;
            digest.update(prefix);
            digest.update(&bytes);
            // Meter protobuf objects before decoding, including repeated empty fields.
            budget.charge(1 + size as u64 / 64, 0, 0)?;
            let fields = admit_fact(&bytes)?;
            budget.charge(fields + 1, fields + 1, size as u64 + fields * 64)?;
            let fact = p::Fact::decode(bytes.as_slice())?;
            projection.record(fact.record.context("TYPESCRIPT_FACT_REQUIRED")?, &mut emit)?;
        }
        let mut trailing = [0];
        ensure!(
            remaining == 0 && file.read(&mut trailing)? == 0,
            "TYPESCRIPT_FACT_EOF"
        );
        ensure!(
            format!("{:x}", digest.finalize()) == d.sha256,
            "TYPESCRIPT_FACT_SHA"
        );
        check()?;
        projection.finish(&mut emit)
    }

    pub fn archive(self) -> Result<GraphArchive> {
        let budget = self.budget;
        let mut writer = Builder::new(Some(self.root), self.limits.bytes, self.limits.facts)?;
        self.emit(&|| Ok(budget.checkpoint()?), |row| writer.push(&row))?;
        writer.seal()
    }
}

fn admit_fact(mut bytes: &[u8]) -> Result<u64> {
    use prost::encoding::{decode_key, decode_varint};

    fn payload<'a>(bytes: &mut &'a [u8]) -> Result<&'a [u8]> {
        let size = usize::try_from(decode_varint(bytes)?)?;
        let (value, tail) = bytes
            .split_at_checked(size)
            .context("TYPESCRIPT_FACT_WIRE_LENGTH")?;
        *bytes = tail;
        Ok(value)
    }

    fn message(mut data: &[u8], kind: u32) -> Result<u64> {
        let (max, repeated) = match kind {
            1 => (19, 0),
            2 => (10, (1 << 8) | (1 << 9)),
            3 => (11, 0),
            4 => (8, (1 << 6) | (1 << 7)),
            5 => (7, 0),
            6 => (2, 0), // UTF-8 byte range
            7 => (4, 0), // comment body segment
            _ => unreachable!(),
        };
        let mut seen = 0;
        let mut fields = 1;
        while !data.is_empty() {
            let (tag, wire) = decode_key(&mut data)?;
            ensure!(
                tag <= max && (kind, tag) != (4, 2),
                "TYPESCRIPT_FACT_WIRE_FIELD"
            );
            let bit = 1 << tag;
            ensure!(
                seen & bit == 0 || repeated & bit != 0,
                "TYPESCRIPT_FACT_WIRE_DUPLICATE"
            );
            seen |= bit;
            let scalar = matches!((kind, tag), (1, 11..=19) | (3, 11) | (6 | 7, _));
            if scalar {
                ensure!(wire == WireType::Varint, "TYPESCRIPT_FACT_WIRE_TYPE");
                let value = decode_varint(&mut data)?;
                match (kind, tag) {
                    (1, 11..=18) => ensure!(value <= 1, "TYPESCRIPT_FACT_WIRE_BOOL"),
                    (1, 19) => ensure!(value <= u32::MAX.into(), "TYPESCRIPT_FACT_WIRE_DEPTH"),
                    _ => {}
                }
            } else {
                ensure!(
                    wire == WireType::LengthDelimited,
                    "TYPESCRIPT_FACT_WIRE_TYPE"
                );
                let value = payload(&mut data)?;
                let nested = match (kind, tag) {
                    (1, 9 | 10) | (2 | 5, 7) | (3 | 4, 5) => Some(6),
                    (4, 6) => Some(7),
                    _ => None,
                };
                if let Some(nested) = nested {
                    fields += message(value, nested)?;
                }
            }
            fields += 1;
        }
        Ok(fields)
    }

    let (kind, wire) = decode_key(&mut bytes)?;
    ensure!(
        (1..=5).contains(&kind) && wire == WireType::LengthDelimited,
        "TYPESCRIPT_FACT_WIRE_RECORD"
    );
    let data = payload(&mut bytes)?;
    ensure!(bytes.is_empty(), "TYPESCRIPT_FACT_WIRE_OUTCOME");
    message(data, kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protobuf_admission_rejects_duplicate_records_and_invalid_scalar_values() {
        for malformed in [
            &[0x0a, 0, 0x12, 0][..],      // Two records.
            &[0x0a, 4, 0x0a, 0, 0x0a, 0], // Duplicate file.
            &[0x0a, 2, 0x58, 2],          // Invalid bool.
            &[0x0a, 3, 0x4a, 1, 0x10],    // Truncated range.
            &[0x22, 3, 0x12, 1, b'x'],    // Retired comment ID.
        ] {
            assert!(admit_fact(malformed).is_err(), "{malformed:?}");
        }
    }

    #[test]
    fn projection_rejects_offsets_inside_a_multibyte_character() -> Result<()> {
        let root = tempfile::tempdir()?;
        let record = p::Fact {
            record: Some(p::fact::Record::Declaration(p::DeclarationFact {
                file: "a.ts".into(),
                id: "module".into(),
                kind: "module".into(),
                span: Some(p::ByteRange { start: 1, end: 4 }),
                name_span: Some(p::ByteRange { start: 0, end: 0 }),
                ..Default::default()
            })),
        }
        .encode_to_vec();
        let mut file = MAGIC.to_vec();
        file.extend((record.len() as u32).to_be_bytes());
        file.extend(record);
        std::fs::write(root.path().join("facts.rows"), &file)?;
        let d = p::Archive {
            path: "facts.rows".into(),
            bytes: file.len() as u64,
            count: 1,
            sha256: codeana_model::hash(&file),
        };
        let lang = p::SourceLanguage::Typescript as i32;
        let project = p::FrozenProject {
            context: Some(p::ProjectContext {
                publish_languages: vec![lang],
                ..Default::default()
            }),
            files: vec![p::FrozenFile {
                file: Some(p::FileIdentity {
                    path: "/src/a.ts".into(),
                    role: p::FileRole::Publish as i32,
                    language: lang,
                    ..Default::default()
                }),
                content: "😀".as_bytes().to_vec(),
            }],
        };
        let budget = AnalysisContext::new(Default::default(), None)?;
        let mut emitted = 0;
        assert!(
            Input {
                root: root.path(),
                descriptor: &d,
                project: &project,
                publication_root: "/src",
                profile: "fixture",
                compiler_version: "fixture",
                limits: OutputLimits::default(),
                scratch_bytes: 1 << 20,
                budget: &budget,
            }
            .emit(&|| Ok(()), |_| {
                emitted += 1;
                Ok(())
            })
            .is_err()
        );
        assert_eq!(emitted, 1); // The provider is provisional. No source row is produced.
        Ok(())
    }
}
