//! One row verifier and encoder for archive-backed engines, direct extractors and IPC receivers.
use crate::{
    archive,
    graph::Row,
    stream::{BATCH_BYTES, BATCH_ROWS, GraphStreamEvent, SinkSender, row_bytes},
};
use anyhow::{Context, Result, ensure};
use codeana_contracts::graph_delivery::OutputLimits;
use codeana_model::{AnalysisContext, DomainError, ErrorCode, MAX_FRAME};
use prost::Message;
use sha2::{Digest, Sha256};
/// A completed row stream. Construction is restricted to successful verification/encoding.
#[derive(Debug, Clone)]
pub struct VerifiedEnd {
    pub(crate) chunks: u64,
    pub(crate) count: u64,
    pub(crate) checksum: String,
}
impl VerifiedEnd {
    pub fn chunks(&self) -> u64 {
        self.chunks
    }
    pub fn count(&self) -> u64 {
        self.count
    }
    pub fn checksum(&self) -> &str {
        &self.checksum
    }
    pub fn into_parts(self) -> (u64, u64, String) {
        (self.chunks, self.count, self.checksum)
    }
}
pub struct Verifier {
    digest: Sha256,
    count: u64,
    chunks: u64,
    bytes: u64,
    limits: OutputLimits,
    budget: Option<AnalysisContext>,
    failed: bool,
}
impl Verifier {
    pub fn new(limits: OutputLimits, budget: Option<AnalysisContext>) -> Self {
        let mut digest = Sha256::new();
        digest.update(archive::MAGIC);
        Self {
            digest,
            count: 0,
            chunks: 0,
            bytes: 4,
            limits,
            budget,
            failed: false,
        }
    }
    pub fn chunks(&self) -> u64 {
        self.chunks
    }
    pub fn record_chunk(&mut self) {
        self.chunks += 1;
    }
    pub fn push(&mut self, row: &Row) -> Result<usize> {
        let result = self.push_encoded(row).map(|encoded| encoded.len());
        if result.is_err() {
            self.failed = true;
        }
        result
    }
    fn admit_size(&self, size: usize) -> Result<()> {
        ensure!(!self.failed, "GRAPH_DELIVERY_FAILED");
        ensure!(
            size > 0 && size.checked_add(128).is_some_and(|n| n <= MAX_FRAME),
            "GRAPH_RECORD_BUDGET"
        );
        ensure!(
            self.count < self.limits.facts
                && (size as u64)
                    .checked_add(4)
                    .is_some_and(|n| n <= self.limits.bytes.saturating_sub(self.bytes)),
            DomainError::new(ErrorCode::GraphArchiveBudget, "")
        );
        Ok(())
    }
    fn push_encoded(&mut self, row: &Row) -> Result<Vec<u8>> {
        let size = row.encoded_len();
        self.admit_size(size)?;
        if let Some(budget) = &self.budget {
            budget
                .charge(
                    1,
                    1,
                    (size as u64)
                        .saturating_add(row_bytes(row) as u64)
                        .saturating_add((2 * std::mem::size_of::<Row>()) as u64),
                )
                .map_err(DomainError::analysis)?;
        }
        let encoded = row.encode_to_vec();
        codeana_contracts::validate_graph_row_wire(&encoded)?;
        self.append(&encoded);
        Ok(encoded)
    }
    fn append(&mut self, encoded: &[u8]) {
        archive::update_digest(&mut self.digest, encoded);
        self.count += 1;
        self.bytes += encoded.len() as u64 + 4;
    }
    fn copy_prefix(&self) -> Self {
        Self {
            digest: self.digest.clone(),
            count: self.count,
            chunks: self.chunks,
            bytes: self.bytes,
            limits: self.limits,
            budget: self.budget.clone(),
            failed: self.failed,
        }
    }
    fn seal(self) -> Result<VerifiedEnd> {
        ensure!(!self.failed, "GRAPH_DELIVERY_FAILED");
        if let Some(budget) = &self.budget {
            budget.checkpoint().map_err(DomainError::analysis)?;
        }
        ensure!(
            self.bytes <= self.limits.bytes,
            DomainError::new(ErrorCode::GraphArchiveBudget, "")
        );
        Ok(VerifiedEnd {
            chunks: self.chunks,
            count: self.count,
            checksum: format!("{:x}", self.digest.finalize()),
        })
    }
    pub fn verify_end(self, chunks: u64, count: u64, checksum: &str) -> Result<VerifiedEnd> {
        let end = self.seal()?;
        ensure!(
            end.chunks == chunks && end.count == count && end.checksum == checksum,
            DomainError::new(ErrorCode::ResultChecksumMismatch, "")
        );
        Ok(end)
    }
}
/// Authenticate worker rows and the rows delivered after filling implicit worlds.
pub struct Projection {
    original: Verifier,
    projected: Option<Verifier>,
}
impl Projection {
    pub fn new(limits: OutputLimits, budget: Option<AnalysisContext>) -> Self {
        Self {
            original: Verifier::new(limits, budget),
            projected: None,
        }
    }
    pub fn chunks(&self) -> u64 {
        self.original.chunks()
    }
    pub fn push(&mut self, row: &mut Row, world: Option<&str>) -> Result<()> {
        let result = self.push_inner(row, world);
        if result.is_err() {
            self.original.failed = true;
        }
        result
    }
    fn push_inner(&mut self, row: &mut Row, world: Option<&str>) -> Result<()> {
        if let Some(world) = world.filter(|world| row.world.is_empty() && !world.is_empty()) {
            // Fork before authenticating the first changed row so both histories
            // include exactly the same prefix, including prior chunks.
            if self.projected.is_none() {
                self.projected = Some(self.original.copy_prefix());
            }
            self.original.push(row)?;
            if let Some(budget) = &self.original.budget {
                budget
                    .charge(1, 0, 64 + 3 * world.len() as u64)
                    .map_err(DomainError::analysis)?;
            }
            row.world.push_str(world);
            self.projected
                .as_mut()
                .expect("projection forked before world fill")
                .push(row)?;
        } else if let Some(projected) = &mut self.projected {
            let encoded = self.original.push_encoded(row)?;
            projected.admit_size(encoded.len())?;
            if let Some(budget) = &projected.budget {
                budget.charge(1, 0, 0).map_err(DomainError::analysis)?;
            }
            projected.append(&encoded);
        } else {
            self.original.push(row)?;
        }
        Ok(())
    }
    pub fn record_chunk(&mut self) {
        self.original.record_chunk();
        if let Some(projected) = &mut self.projected {
            projected.record_chunk();
        }
    }
    pub fn finish(self, chunks: u64, count: u64, checksum: &str) -> Result<VerifiedEnd> {
        let source = self.original.verify_end(chunks, count, checksum)?;
        if let Some(projected) = self.projected {
            let projected = projected.seal()?;
            ensure!(
                projected.count == source.count && projected.chunks == source.chunks,
                DomainError::new(ErrorCode::ResultChecksumMismatch, "projection cardinality")
            );
            Ok(projected)
        } else {
            Ok(source)
        }
    }
}
pub struct Encoder {
    sender: SinkSender,
    batch: Vec<Row>,
    batch_bytes: usize,
    verifier: Verifier,
}
impl Encoder {
    pub fn new(sender: SinkSender, limits: OutputLimits, budget: Option<AnalysisContext>) -> Self {
        Self {
            sender,
            batch: vec![],
            batch_bytes: 0,
            verifier: Verifier::new(limits, budget),
        }
    }
    pub fn push(&mut self, row: Row) -> Result<()> {
        let size = self.verifier.push(&row)?;
        if !self.batch.is_empty()
            && (self.batch.len() == BATCH_ROWS || self.batch_bytes + size > BATCH_BYTES)
        {
            self.flush()?;
        }
        self.batch_bytes += size;
        self.batch.push(row);
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        if !self.batch.is_empty() {
            self.sender
                .blocking_send(GraphStreamEvent::Batch(std::mem::take(&mut self.batch)))
                .context("CANDIDATE_STREAM_CLOSED")?;
            self.batch_bytes = 0;
            self.verifier.record_chunk();
        }
        Ok(())
    }
    /// Invoke only after the extractor/archive reader returned success.
    pub fn finish(mut self) -> Result<VerifiedEnd> {
        self.flush()?;
        let end = self.verifier.seal()?;
        self.sender
            .blocking_send(GraphStreamEvent::VerifiedEnd(end.clone()))
            .context("CANDIDATE_STREAM_CLOSED")?;
        Ok(end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::GraphStream;
    #[test]
    fn projection_cannot_seal_with_a_dropped_or_extra_row() {
        let empty = codeana_model::hash(archive::MAGIC);
        let mut projection = Projection::new(OutputLimits::default(), None);
        projection
            .push(
                &mut Row {
                    table: crate::graph::Table::ProjectMeta as i32,
                    world: String::new(),
                    cells: vec![],
                },
                None,
            )
            .unwrap();
        assert!(projection.finish(0, 0, &empty).is_err());
    }
    #[test]
    fn implicit_world_forks_at_the_changed_row_and_reuses_later_encodings() -> Result<()> {
        use codeana_contracts::graph_rows::{GraphRow, ProjectMetaRow};
        let row = ProjectMetaRow {
            key: Some("name".into()),
            value: Some("value".into()),
        }
        .into_row("");
        let limits = OutputLimits::default();
        let budget = AnalysisContext::new(Default::default(), None)?;
        let mut verifier = Verifier::new(limits, Some(budget.clone()));
        verifier.push(&row)?;
        let row_payload = budget.usage().payload_bytes;
        let budget = AnalysisContext::new(Default::default(), None)?;
        let mut projection = Projection::new(limits, Some(budget.clone()));

        let mut unchanged = row.clone();
        projection.push(&mut unchanged, None)?;
        assert_eq!(budget.usage().payload_bytes, row_payload);
        assert!(projection.projected.is_none());
        projection.record_chunk();

        let mut changed = row.clone();
        projection.push(&mut changed, Some("context-a"))?;
        assert_eq!(changed.world, "context-a");
        let before = budget.usage();
        projection.push(&mut unchanged, None)?;
        let after = budget.usage();
        assert_eq!(after.payload_bytes - before.payload_bytes, row_payload);
        assert_eq!(after.nodes - before.nodes, 1);
        assert_eq!(after.work - before.work, 2);
        projection.record_chunk();

        let mut original = Verifier::new(limits, None);
        let mut projected = Verifier::new(limits, None);
        for (original_row, projected_row) in [(&row, &row), (&row, &changed), (&row, &row)] {
            original.push(original_row)?;
            projected.push(projected_row)?;
        }
        let original = original.seal()?;
        let expected = projected.seal()?;
        let end = projection.finish(2, 3, original.checksum())?;
        assert_eq!(end.checksum(), expected.checksum());
        assert_ne!(end.checksum(), original.checksum());
        assert_eq!(end.chunks(), 2);
        Ok(())
    }
    #[test]
    fn wrong_receipts_and_ignored_push_errors_never_produce_a_verified_end() {
        let row = Row {
            table: 1,
            world: "w".into(),
            cells: vec![],
        };
        let checksum = format!(
            "{:x}",
            Sha256::digest([b"GRA1".as_slice(), &[0, 0, 0, 5, 8, 1, 26, 1, b'w']].concat())
        );
        for (chunks, count, sha) in [
            (0, 1, checksum.as_str()),
            (1, 0, checksum.as_str()),
            (1, 1, "wrong"),
        ] {
            let mut verifier = Verifier::new(OutputLimits::default(), None);
            verifier.push(&row).unwrap();
            verifier.record_chunk();
            assert!(verifier.verify_end(chunks, count, sha).is_err());
        }
        let mut verifier = Verifier::new(OutputLimits::default(), None);
        verifier.push(&row).unwrap();
        verifier.record_chunk();
        assert!(
            verifier
                .push(&Row {
                    table: 0,
                    world: "w".into(),
                    cells: vec![]
                })
                .is_err()
        );
        assert!(verifier.verify_end(1, 1, &checksum).is_err());
    }
    #[tokio::test]
    async fn boundaries_share_exact_rows_batches_and_canonical_digest() {
        for count in [0, 1, 64, 65] {
            let (sender, mut stream) = GraphStream::channel();
            let work = tokio::task::spawn_blocking(move || -> Result<VerifiedEnd> {
                let mut encoder = Encoder::new(sender, OutputLimits::default(), None);
                for _ in 0..count {
                    encoder.push(Row {
                        table: 1,
                        world: "w".into(),
                        cells: vec![],
                    })?;
                }
                encoder.finish()
            });
            let mut rows = 0;
            let mut chunks = 0;
            let mut end = None;
            while let Some(item) = stream.recv().await {
                match item.event {
                    GraphStreamEvent::Batch(batch) => {
                        rows += batch.len();
                        chunks += 1;
                    }
                    GraphStreamEvent::VerifiedEnd(summary) => end = Some(summary),
                    GraphStreamEvent::Begin { .. } => panic!("encoder does not own Begin"),
                }
            }
            let result = work.await.unwrap().unwrap();
            let end = end.unwrap();
            assert_eq!(rows, count);
            assert_eq!(chunks, (count as u64).div_ceil(64));
            assert_eq!(result.count, count as u64);
            assert_eq!(end.checksum, result.checksum);
            assert_eq!(end.chunks, chunks);
            let mut raw = archive::MAGIC.to_vec();
            for _ in 0..count {
                raw.extend_from_slice(&[0, 0, 0, 5, 8, 1, 26, 1, b'w']);
            }
            assert_eq!(result.checksum, format!("{:x}", Sha256::digest(raw)));
        }
    }
}
