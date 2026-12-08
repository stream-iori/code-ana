//! Bounded protobuf row archives, shared by Java delivery and Rust staging.
use crate::graph::Row;
use anyhow::{Context, Result, ensure};
use prost::Message;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::{
    fs::File,
    io::{BufReader, BufWriter},
    path::{Path, PathBuf},
    sync::Arc,
};

pub const MAGIC: [u8; 4] = *b"GRA1";
pub const RECORD_LIMIT: usize = 8 << 20;

/// The checksum covers exact frame lengths and protobuf bytes, including order.
pub fn update_digest(digest: &mut Sha256, bytes: &[u8]) {
    digest.update((bytes.len() as u32).to_be_bytes());
    digest.update(bytes);
}
pub fn write_row(writer: &mut impl Write, row: &Row, digest: &mut Sha256) -> Result<usize> {
    codeana_contracts::validate_graph_row(row)?;
    let size = row.encoded_len();
    ensure!(
        size > 0 && size <= RECORD_LIMIT,
        codeana_model::DomainError::new(codeana_model::ErrorCode::GraphRecordBudget, "")
    );
    let bytes = row.encode_to_vec();
    codeana_contracts::validate_graph_row_wire(&bytes)?;
    writer.write_all(&(bytes.len() as u32).to_be_bytes())?;
    writer.write_all(&bytes)?;
    update_digest(digest, &bytes);
    Ok(bytes.len() + 4)
}
pub fn read_row(reader: &mut impl Read, digest: &mut Sha256) -> Result<Option<Row>> {
    read_row_with_budget(reader, digest, None)
}
pub fn read_row_with_budget(
    reader: &mut impl Read,
    digest: &mut Sha256,
    budget: Option<&codeana_model::AnalysisContext>,
) -> Result<Option<Row>> {
    let mut length = [0; 4];
    let n = reader.read(&mut length[..1])?;
    if n == 0 {
        return Ok(None);
    }
    reader
        .read_exact(&mut length[1..])
        .context(codeana_model::DomainError::new(
            codeana_model::ErrorCode::GraphTruncatedLength,
            "",
        ))?;
    let size = u32::from_be_bytes(length) as usize;
    ensure!(
        size > 0 && size <= RECORD_LIMIT,
        codeana_model::DomainError::new(codeana_model::ErrorCode::GraphRecordBudget, "")
    );
    if let Some(budget) = budget {
        budget
            .charge(
                1,
                1,
                (size as u64).saturating_mul(2).saturating_add(
                    (64 * std::mem::size_of::<crate::graph::Cell>() + std::mem::size_of::<Row>())
                        as u64,
                ),
            )
            .map_err(codeana_model::DomainError::analysis)?;
    }
    let mut bytes = vec![0; size];
    reader
        .read_exact(&mut bytes)
        .context(codeana_model::DomainError::new(
            codeana_model::ErrorCode::GraphTruncatedRecord,
            "",
        ))?;
    codeana_contracts::validate_graph_row_wire(&bytes)?;
    let row = Row::decode(bytes.as_slice())?;
    ensure!(
        row.table != 0,
        codeana_model::DomainError::new(codeana_model::ErrorCode::GraphTableRequired, "")
    );
    update_digest(digest, &bytes);
    Ok(Some(row))
}

#[derive(Clone)]
pub struct GraphArchive {
    directory: Option<Arc<tempfile::TempDir>>,
    root: PathBuf,
    path: PathBuf,
    pub count: u64,
    pub bytes: u64,
    pub checksum: String,
}
pub struct Builder {
    archive: GraphArchive,
    writer: BufWriter<File>,
    digest: Sha256,
    max_bytes: u64,
    max_rows: u64,
}
impl Builder {
    pub fn new(root: Option<&Path>, max_bytes: u64, max_rows: u64) -> Result<Self> {
        ensure!(max_bytes >= 4, "GRAPH_ARCHIVE_BUDGET");
        let directory = Arc::new(match root {
            Some(p) => tempfile::Builder::new()
                .prefix("codeana-rows-")
                .tempdir_in(p)?,
            None => tempfile::Builder::new().prefix("codeana-rows-").tempdir()?,
        });
        let path = directory.path().join("graph.rows");
        let mut writer = BufWriter::new(File::create(&path)?);
        writer.write_all(&MAGIC)?;
        let mut digest = Sha256::new();
        digest.update(MAGIC);
        Ok(Self {
            archive: GraphArchive {
                root: directory.path().to_owned(),
                directory: Some(directory),
                path,
                count: 0,
                bytes: 4,
                checksum: String::new(),
            },
            writer,
            digest,
            max_bytes,
            max_rows,
        })
    }
    pub fn push(&mut self, row: &Row) -> Result<()> {
        let size = row.encoded_len() + 4;
        ensure!(
            self.archive.count < self.max_rows
                && size as u64 <= self.max_bytes.saturating_sub(self.archive.bytes),
            codeana_model::DomainError::new(codeana_model::ErrorCode::GraphArchiveBudget, "")
        );
        write_row(&mut self.writer, row, &mut self.digest)?;
        self.archive.count += 1;
        self.archive.bytes += size as u64;
        Ok(())
    }
    pub fn count(&self) -> u64 {
        self.archive.count
    }
    pub fn seal(mut self) -> Result<GraphArchive> {
        self.writer.flush()?;
        self.writer.get_ref().sync_all()?;
        self.archive.checksum = format!("{:x}", self.digest.finalize());
        Ok(self.archive)
    }
}
pub struct Records {
    _directory: Option<Arc<tempfile::TempDir>>,
    reader: BufReader<File>,
    budget: Option<codeana_model::AnalysisContext>,
    digest: Sha256,
    count: u64,
    expected_count: u64,
    expected_digest: String,
    ended: bool,
}
impl Iterator for Records {
    type Item = Result<Row>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.ended {
            return None;
        }
        match read_row_with_budget(&mut self.reader, &mut self.digest, self.budget.as_ref()) {
            Ok(Some(row)) => {
                self.count += 1;
                if self.count > self.expected_count {
                    self.ended = true;
                    Some(Err(codeana_model::DomainError::new(
                        codeana_model::ErrorCode::GraphArchiveChecksum,
                        "record count exceeded",
                    )
                    .into()))
                } else {
                    Some(Ok(row))
                }
            }
            Ok(None) => {
                self.ended = true;
                let actual = format!("{:x}", self.digest.clone().finalize());
                if self.count != self.expected_count || actual != self.expected_digest {
                    Some(Err(anyhow::anyhow!(codeana_model::DomainError::new(
                        codeana_model::ErrorCode::GraphArchiveChecksum,
                        ""
                    ))))
                } else {
                    None
                }
            }
            Err(error) => {
                self.ended = true;
                Some(Err(error))
            }
        }
    }
}
impl GraphArchive {
    /// A persisted host archive. Every read verifies size, framing, count and SHA.
    pub fn persisted(
        root: PathBuf,
        path: PathBuf,
        count: u64,
        bytes: u64,
        checksum: String,
    ) -> Self {
        Self {
            directory: None,
            root,
            path,
            count,
            bytes,
            checksum,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn records(&self) -> Result<Records> {
        self.records_with_budget(None)
    }
    pub fn records_with_budget(
        &self,
        budget: Option<codeana_model::AnalysisContext>,
    ) -> Result<Records> {
        if let Some(budget) = &budget {
            budget
                .charge(
                    1,
                    0,
                    (8192 + std::mem::size_of::<Records>() + self.checksum.len()) as u64,
                )
                .map_err(codeana_model::DomainError::analysis)?;
        }
        let file = if self.directory.is_some() {
            File::open(&self.path)?
        } else {
            crate::reader::open_owned_file(&self.root, &self.path)?
        };
        let mut reader = BufReader::new(file);
        ensure!(
            reader.get_ref().metadata()?.len() == self.bytes,
            codeana_model::DomainError::new(codeana_model::ErrorCode::GraphArchiveSize, "")
        );
        let mut magic = [0; 4];
        reader.read_exact(&mut magic)?;
        ensure!(
            magic == MAGIC,
            codeana_model::DomainError::new(codeana_model::ErrorCode::GraphArchiveFormat, "")
        );
        let mut digest = Sha256::new();
        digest.update(MAGIC);
        Ok(Records {
            _directory: self.directory.clone(),
            reader,
            budget,
            digest,
            count: 0,
            expected_count: self.count,
            expected_digest: self.checksum.clone(),
            ended: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{Cell, Table, cell::Value};
    #[test]
    fn decode_quota_is_reserved_before_reading_or_allocating_the_row() -> Result<()> {
        let mut encoded = Vec::new();
        write_row(
            &mut encoded,
            &Row {
                world: String::new(),
                table: Table::ProjectMeta as i32,
                cells: vec![Cell {
                    value: Some(Value::Text("payload".into())),
                }],
            },
            &mut Sha256::new(),
        )?;
        let context = codeana_model::AnalysisContext::new(
            codeana_model::AnalysisLimits {
                max_payload_bytes: 1,
                ..Default::default()
            },
            None,
        )?;
        let mut input = std::io::Cursor::new(encoded);
        assert!(read_row_with_budget(&mut input, &mut Sha256::new(), Some(&context)).is_err());
        assert_eq!(input.position(), 4);
        assert_eq!(context.usage().payload_bytes, 0);
        assert!(
            matches!(context.usage().failure,Some(codeana_model::AnalysisFailure::Limit {ref resource,..}) if resource=="payload_bytes")
        );
        Ok(())
    }
    #[test]
    fn null_empty_and_unicode_are_distinct_and_truncation_is_rejected() -> Result<()> {
        let row = Row {
            world: String::new(),
            table: Table::Node as i32,
            cells: vec![
                Cell { value: None },
                Cell {
                    value: Some(Value::Text(String::new())),
                },
                Cell {
                    value: Some(Value::Text("中文😀".into())),
                },
            ],
        };
        let mut bytes = Vec::new();
        let mut encoded = Sha256::new();
        write_row(&mut bytes, &row, &mut encoded)?;
        let mut decoded = Sha256::new();
        assert_eq!(read_row(&mut bytes.as_slice(), &mut decoded)?, Some(row));
        assert_eq!(encoded.finalize(), decoded.finalize());
        for end in 1..bytes.len() {
            assert!(read_row(&mut &bytes[..end], &mut Sha256::new()).is_err());
        }
        assert!(read_row(&mut [].as_slice(), &mut Sha256::new())?.is_none());
        Ok(())
    }
}
