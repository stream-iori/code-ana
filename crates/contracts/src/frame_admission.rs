//! Control frames use fixed size limits even when business frames are being drained.
use crate::{wire_fields, worker as w};
use anyhow::Result;

pub const CONTROL_BYTES: usize = 16 * 1024;
pub const BOOTSTRAP_BYTES: usize = 4096;
pub const CANCEL_BYTES: usize = 1024;

pub fn control_tag(tag: u64) -> bool {
    matches!(tag, 2 | 8 | 9 | 10 | 11 | 12 | 16 | 17 | 18)
}
pub fn is_control(frame: &w::Envelope) -> bool {
    use w::envelope::Body;
    matches!(
        frame.body,
        Some(
            Body::Hello(_)
                | Body::End(_)
                | Body::Replan(_)
                | Body::Cancel(_)
                | Body::Ack(_)
                | Body::Failure(_)
                | Body::Acked(_)
                | Body::Reuse(_)
                | Body::Reused(_)
        )
    )
}
pub fn body_tag(bytes: &[u8]) -> Result<u64> {
    let mut body = 0;
    wire_fields(bytes, |tag, _| {
        if tag != 1 {
            body = tag;
        }
        Ok(())
    })?;
    Ok(body)
}
