//! Persistent frame IO; cancelled reads retain exactly their existing progress.
use anyhow::{Result, ensure};
use codeana_contracts::frame_admission::{
    BOOTSTRAP_BYTES, CANCEL_BYTES, CONTROL_BYTES, body_tag, control_tag, is_control,
};
use codeana_contracts::performance;
use codeana_contracts::{validate_envelope_wire, worker as w};
use codeana_model::{DomainError, ErrorCode};
use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
fn decode_frame(bytes: &[u8]) -> Result<w::Envelope> {
    performance::measure(
        performance::Metric::FrameValidate,
        bytes.len() as u64,
        false,
        || validate_envelope_wire(bytes),
    )?;
    Ok(performance::measure(
        performance::Metric::FrameDecode,
        bytes.len() as u64,
        false,
        || w::Envelope::decode(bytes),
    )?)
}
/// Prefix and fixed-body progress survive dropped read futures. A metered large
/// body is charged once before resize; no cancellation can renew its allowance.
pub struct FrameReader {
    prefix: [u8; 4],
    prefix_read: usize,
    fixed: Box<[u8]>,
    body: Vec<u8>,
    body_read: usize,
}
impl Default for FrameReader {
    fn default() -> Self {
        Self {
            prefix: [0; 4],
            prefix_read: 0,
            fixed: vec![0; CONTROL_BYTES].into_boxed_slice(),
            body: Vec::new(),
            body_read: 0,
        }
    }
}
impl FrameReader {
    pub async fn next<R: AsyncRead + Unpin>(&mut self, input: &mut R) -> Result<w::Envelope> {
        self.read(input, codeana_model::MAX_FRAME, None).await
    }
    pub async fn next_bootstrap<R: AsyncRead + Unpin>(
        &mut self,
        input: &mut R,
    ) -> Result<w::Envelope> {
        self.read(input, BOOTSTRAP_BYTES, Some(0)).await
    }
    pub async fn next_cancel<R: AsyncRead + Unpin>(
        &mut self,
        input: &mut R,
    ) -> Result<w::Envelope> {
        self.read(input, CANCEL_BYTES, Some(10)).await
    }
    /// Acknowledgements/terminal control never admit a business model.
    pub async fn next_control<R: AsyncRead + Unpin>(
        &mut self,
        input: &mut R,
    ) -> Result<w::Envelope> {
        self.read(input, CONTROL_BYTES, Some(u64::MAX - 1)).await
    }
    /// During cancellation, stream-discard provisional business frames without
    /// allocating/decoding them. A fixed-size terminal/control frame is returned.
    /// An empty envelope means one business frame was discarded.
    pub async fn next_terminal<R: AsyncRead + Unpin>(
        &mut self,
        input: &mut R,
    ) -> Result<w::Envelope> {
        self.read(input, codeana_model::MAX_FRAME, Some(u64::MAX))
            .await
    }
    async fn read<R: AsyncRead + Unpin>(
        &mut self,
        input: &mut R,
        maximum: usize,
        required: Option<u64>,
    ) -> Result<w::Envelope> {
        let _wait = performance::Timer::start(performance::Metric::FrameReadWait, 0, false);
        while self.prefix_read < 4 {
            let n = input.read(&mut self.prefix[self.prefix_read..]).await?;
            ensure!(n != 0, DomainError::new(ErrorCode::ControlFrameEof, ""));
            self.prefix_read += n;
        }
        let length = u32::from_be_bytes(self.prefix) as usize;
        ensure!(
            length > 0 && length <= maximum,
            DomainError::new(ErrorCode::InvalidFrameLength, "")
        );
        let small = length <= CONTROL_BYTES;
        let drain = required == Some(u64::MAX);
        if !small && !drain && self.body.is_empty() {
            self.body.reserve_exact(length);
            self.body.resize(length, 0);
        }
        while self.body_read < length {
            let target = if drain && !small {
                &mut self.fixed[..(length - self.body_read).min(CONTROL_BYTES)]
            } else if small {
                &mut self.fixed[self.body_read..length]
            } else {
                &mut self.body[self.body_read..]
            };
            let n = input.read(target).await?;
            ensure!(n != 0, DomainError::new(ErrorCode::ControlFrameEof, ""));
            self.body_read += n;
        }
        if drain && !small {
            self.reset();
            return Ok(w::Envelope::default());
        }
        let bytes = if small {
            &self.fixed[..length]
        } else {
            &self.body[..]
        };
        let tag = body_tag(bytes)?;
        if drain && !control_tag(tag) {
            self.reset();
            return Ok(w::Envelope::default());
        }
        if let Some(required) = required.filter(|r| *r != u64::MAX) {
            ensure!(
                if required == u64::MAX - 1 {
                    control_tag(tag)
                } else if required == 0 {
                    matches!(tag, 2 | 10)
                } else {
                    tag == required
                },
                "UNEXPECTED_CONTROL_FRAME"
            );
        }
        let control = control_tag(tag);
        ensure!(!control || small, "CONTROL_FRAME_BUDGET");
        drop(_wait);
        let result = decode_frame(bytes);
        if let Ok(frame) = &result {
            crate::diagnostics::received(frame);
        }
        self.reset();
        result
    }
    fn reset(&mut self) {
        self.prefix_read = 0;
        self.body_read = 0;
        self.body.clear();
        if self.body.capacity() > 65536 {
            self.body = Vec::new();
        }
    }
}

pub async fn write_frame<W: AsyncWrite + Unpin>(output: &mut W, frame: &w::Envelope) -> Result<()> {
    let length = frame.encoded_len();
    ensure!(
        length > 0 && length <= codeana_model::MAX_FRAME,
        DomainError::new(ErrorCode::FrameBudget, "")
    );
    ensure!(
        !is_control(frame) || length <= CONTROL_BYTES,
        "CONTROL_FRAME_BUDGET"
    );
    let bytes = performance::measure(
        performance::Metric::FrameEncode,
        length as u64,
        true,
        || frame.encode_to_vec(),
    );
    let _write =
        performance::Timer::start(performance::Metric::FrameWriteWait, length as u64, false);
    output.write_u32(length as u32).await?;
    output.write_all(&bytes).await?;
    output.flush().await?;
    crate::diagnostics::sent(frame);
    Ok(())
}

pub async fn read_frame<R: AsyncRead + Unpin>(input: &mut R) -> Result<w::Envelope> {
    FrameReader::default().next(input).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    fn discover(count: usize, path: &str) -> w::Envelope {
        codeana_contracts::envelope(
            "a",
            w::envelope::Body::Discover(w::Discover {
                unit: "rust".into(),
                source_languages: vec!["rust".into()],
                config: Some(w::discover::Config::Rust(Box::default())),
                manifest: Some(w::Manifest {
                    files: (0..count)
                        .map(|_| w::SourceUnit {
                            path: path.into(),
                            ..Default::default()
                        })
                        .collect(),
                }),
                ..Default::default()
            }),
        )
    }
    fn wire(frame: &w::Envelope) -> Vec<u8> {
        let body = frame.encode_to_vec();
        let mut bytes = (body.len() as u32).to_be_bytes().to_vec();
        bytes.extend(body);
        bytes
    }
    #[tokio::test]
    async fn bootstrap_rejects_business_and_oversize_before_allocating() {
        let mut reader = FrameReader::default();
        assert!(
            reader
                .next_bootstrap(&mut wire(&discover(1, "")).as_slice())
                .await
                .is_err()
        );
        let mut reader = FrameReader::default();
        let bytes = wire(&discover(1, &"x".repeat(BOOTSTRAP_BYTES)));
        let mut cursor = std::io::Cursor::new(bytes);
        assert!(reader.next_bootstrap(&mut cursor).await.is_err());
        assert_eq!(cursor.position(), 4);
        assert_eq!(reader.body.capacity(), 0);
    }
    #[tokio::test]
    async fn ack_control_lane_rejects_business_before_decode_or_large_allocation() {
        let mut reader = FrameReader::default();
        assert!(
            reader
                .next_control(&mut wire(&discover(100, "")).as_slice())
                .await
                .is_err()
        );
        assert_eq!(reader.body.capacity(), 0);
        let mut reader = FrameReader::default();
        let mut input = std::io::Cursor::new(wire(&discover(1, &"x".repeat(CONTROL_BYTES + 1))));
        assert!(reader.next_control(&mut input).await.is_err());
        assert_eq!(input.position(), 4);
        assert_eq!(reader.body.capacity(), 0);
    }
    #[tokio::test]
    async fn interrupted_large_read_can_resume_or_drain() {
        let bytes = wire(&discover(1, &"x".repeat(CONTROL_BYTES + 32)));
        let (mut sender, mut receiver) = tokio::io::duplex(1 << 17);
        sender.write_all(&bytes[..13]).await.unwrap();
        let mut reader = FrameReader::default();
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(5),
                reader.next(&mut receiver)
            )
            .await
            .is_err()
        );
        sender.write_all(&bytes[13..]).await.unwrap();
        reader.next(&mut receiver).await.unwrap();
        // A second interrupted read switches to cancellation's fixed discard lane.
        sender.write_all(&bytes[..13]).await.unwrap();
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(5),
                reader.next(&mut receiver)
            )
            .await
            .is_err()
        );
        sender.write_all(&bytes[13..]).await.unwrap();
        let terminal = codeana_contracts::envelope("a", w::envelope::Body::Cancel(w::Cancel {}));
        sender.write_all(&wire(&terminal)).await.unwrap();
        assert!(
            reader
                .next_terminal(&mut receiver)
                .await
                .unwrap()
                .body
                .is_none()
        );
        assert_eq!(reader.next_terminal(&mut receiver).await.unwrap(), terminal);
    }
    #[tokio::test]
    async fn terminal_drain_discards_large_frames_without_heap_allocation() {
        let bytes = wire(&discover(1, &"x".repeat(CONTROL_BYTES * 3)));
        let mut reader = FrameReader::default();
        assert!(
            reader
                .next_terminal(&mut bytes.as_slice())
                .await
                .unwrap()
                .body
                .is_none()
        );
        assert_eq!(reader.body.capacity(), 0);
    }
    #[test]
    fn error_formatting_stops_at_utf8_boundary() {
        let error = anyhow::anyhow!("{}", "字".repeat(20000));
        let text = crate::analysis::bounded_error(&error);
        assert_eq!(text.len(), 8190);
    }
    #[tokio::test]
    async fn cancel_lane_cannot_decode_business_payloads() {
        let mut reader = FrameReader::default();
        assert!(
            reader
                .next_cancel(&mut wire(&discover(1, "")).as_slice())
                .await
                .is_err()
        );
        assert_eq!(reader.body.capacity(), 0);
    }
}

#[cfg(test)]
#[path = "ipc_compat_tests.rs"]
mod compat_tests;
