//! Bounded byte delivery for the rendered foreground query response.
use crate::{task_result, v1};
use anyhow::{Context, Result, ensure};
use codeana_model::{
    DEFAULT_MAX_OUTPUT_BYTES, DomainError, ErrorCode, MAX_RESULT, PUBLIC_PROJECTION_VERSION,
    TaskResult,
};

pub const CHUNK_BYTES: usize = 256 * 1024;

pub fn encode(offset: usize, bytes: &[u8]) -> v1::QueryChunk {
    let mut chunk = v1::QueryChunk {
        offset: offset as u64,
        decoded_len: bytes.len() as u32,
        ..Default::default()
    };
    // The compressed frame has an extra flag on the wire.
    if bytes.len() >= 1024
        && let Ok(compressed) = zstd::bulk::compress(bytes, 3)
        && compressed.len() + 2 < bytes.len()
    {
        chunk.zstd = true;
        chunk.payload = compressed;
    } else {
        chunk.payload = bytes.to_vec();
    }
    chunk
}

fn interrupted(message: &'static str) -> DomainError {
    DomainError::new(ErrorCode::EventStreamInterrupted, message)
}

pub fn append(chunk: v1::QueryChunk, bytes: &mut Vec<u8>) -> Result<()> {
    let len = chunk.decoded_len as usize;
    ensure!(
        chunk.offset == bytes.len() as u64
            && (1..=CHUNK_BYTES).contains(&len)
            && chunk.payload.len() <= CHUNK_BYTES
            && bytes.len() + len <= MAX_RESULT,
        interrupted("invalid query chunk offset or size")
    );
    let payload = if chunk.zstd {
        zstd::bulk::decompress(&chunk.payload, len)
            .context(interrupted("invalid compressed query chunk"))?
    } else {
        chunk.payload
    };
    ensure!(
        payload.len() == len,
        interrupted("query chunk length mismatch")
    );
    bytes.extend_from_slice(&payload);
    Ok(())
}

pub fn finish(end: v1::QueryEnd, bytes: usize) -> Result<TaskResult> {
    let terminal = end
        .terminal
        .context(interrupted("query terminal unavailable"))?;
    let result = task_result(&terminal)?;
    let delivery = &result.output.delivery;
    let limit = match delivery.context.max_output_bytes {
        0 => DEFAULT_MAX_OUTPUT_BYTES,
        max => max,
    };
    ensure!(
        delivery.projection_version == PUBLIC_PROJECTION_VERSION,
        DomainError::new(
            ErrorCode::OutputFormatUnavailable,
            "query projection changed"
        )
    );
    ensure!(
        bytes > 0
            && bytes as u64 == end.decoded_len
            && end.decoded_len <= limit
            && bytes <= MAX_RESULT,
        interrupted("query terminal length mismatch")
    );
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_model::Output;

    #[test]
    fn compressed_and_raw_chunks_reassemble_exact_bytes() -> Result<()> {
        let original = [b"origin\r\n".repeat(CHUNK_BYTES / 8), b"end\n".to_vec()].concat();
        let mut output = Vec::new();
        for (index, bytes) in original.chunks(CHUNK_BYTES).enumerate() {
            let chunk = encode(index * CHUNK_BYTES, bytes);
            assert_eq!(chunk.zstd, index == 0);
            append(chunk, &mut output)?;
        }
        assert_eq!(output, original);
        let mut task = TaskResult::success(Output::default());
        task.output.delivery.context.max_output_bytes = original.len() as u64;
        task.output.delivery.projection_version = PUBLIC_PROJECTION_VERSION;
        let end = v1::QueryEnd {
            terminal: Some(crate::terminal(&task)),
            decoded_len: original.len() as u64,
        };
        finish(end.clone(), output.len())?;
        assert!(finish(end.clone(), output.len() - 1).is_err());
        task.output.delivery.context.max_output_bytes -= 1;
        assert!(
            finish(
                v1::QueryEnd {
                    terminal: Some(crate::terminal(&task)),
                    ..end
                },
                output.len()
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn rejects_wrong_offsets_sizes_and_compressed_data_without_appending() {
        let mut bytes = Vec::new();
        let raw = encode(0, b"one");
        assert!(
            append(
                v1::QueryChunk {
                    offset: 1,
                    ..raw.clone()
                },
                &mut bytes
            )
            .is_err()
        );
        assert!(
            append(
                v1::QueryChunk {
                    decoded_len: 1,
                    ..raw.clone()
                },
                &mut bytes
            )
            .is_err()
        );
        assert!(append(v1::QueryChunk { zstd: true, ..raw }, &mut bytes).is_err());
        assert!(append(encode(0, &vec![0; CHUNK_BYTES + 1]), &mut bytes).is_err());
        assert!(bytes.is_empty());
        assert!(finish(v1::QueryEnd::default(), 0).is_err());
    }
}
