//! Common worker cancellation, deadline and failure handling.
use codeana_contracts::worker as w;
pub fn expect_cancel(frame: w::Envelope, attempt: &str) -> anyhow::Result<()> {
    anyhow::ensure!(frame.attempt == attempt, "ATTEMPT_MISMATCH");
    anyhow::ensure!(
        matches!(frame.body, Some(w::envelope::Body::Cancel(_))),
        "UNEXPECTED_DURING_ANALYSIS"
    );
    Ok(())
}

/// A blocked writer must never keep a cancelled single-use worker alive.
pub async fn respond_to_cancel<W: tokio::io::AsyncWrite + Unpin>(
    frame: w::Envelope,
    attempt: &str,
    writer: &mut W,
) -> anyhow::Result<()> {
    expect_cancel(frame, attempt)?;
    let failure = w::Failure {
        code: "CANCELLED".into(),
        ..Default::default()
    };
    let response = codeana_contracts::envelope(attempt, w::envelope::Body::Failure(failure));
    let _ = tokio::time::timeout(
        std::time::Duration::from_millis(50),
        crate::write_frame(writer, &response),
    )
    .await;
    Ok(())
}

/// Map the host's remaining time to this process's monotonic clock.
pub fn task_deadline(ms: Option<u64>) -> anyhow::Result<Option<std::time::Instant>> {
    let Some(ms) = ms else {
        anyhow::bail!("WORKER_DEADLINE_REQUIRED")
    };
    if ms == 0 {
        return Ok(None);
    }
    Ok(Some(
        std::time::Instant::now()
            .checked_add(std::time::Duration::from_millis(ms))
            .ok_or_else(|| anyhow::anyhow!("WORKER_DEADLINE_RANGE"))?,
    ))
}

pub fn remaining_ms(deadline: Option<std::time::Instant>) -> anyhow::Result<u64> {
    let Some(deadline) = deadline else {
        return Ok(0);
    };
    let remaining = deadline
        .checked_duration_since(std::time::Instant::now())
        .ok_or(codeana_model::AnalysisFailure::Deadline)?;
    Ok(remaining.as_millis().clamp(1, u64::MAX as u128) as u64)
}

pub fn failure(error: &anyhow::Error, fallback: &str) -> w::Failure {
    let code = if let Some(error) = error.downcast_ref::<codeana_model::DomainError>() {
        error.code.to_string()
    } else if let Some(error) = error.downcast_ref::<codeana_model::AnalysisFailure>() {
        codeana_model::DomainError::analysis(error.clone())
            .code
            .to_string()
    } else {
        fallback.into()
    };
    w::Failure {
        code,
        message: bounded_error(error),
    }
}

/// Bound failure text so terminal control can always fit in its frame.
pub fn bounded_error(error: &anyhow::Error) -> String {
    use std::fmt::Write;
    struct Bounded(String);
    impl std::fmt::Write for Bounded {
        fn write_str(&mut self, value: &str) -> std::fmt::Result {
            let mut n = value.len().min(8192usize.saturating_sub(self.0.len()));
            while !value.is_char_boundary(n) {
                n -= 1;
            }
            self.0.push_str(&value[..n]);
            if n < value.len() {
                Err(std::fmt::Error)
            } else {
                Ok(())
            }
        }
    }
    let mut text = Bounded(String::with_capacity(8192));
    let _ = write!(&mut text, "{error:#}");
    text.0
}
