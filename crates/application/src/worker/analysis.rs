//! One worker attempt owns one request, one receiver and one bounded sink.
use super::{
    AnalysisHeader, BaselineInput, Body, GraphArchiveBuilder, SpooledAnalysis, Worker, map, w,
};
use anyhow::{Result, bail};
use codeana_contracts::{diagnostics, graph_delivery::OutputLimits};
use codeana_graph_io::{
    scope::{Mode, Scope},
    stream::{GraphStreamEvent, SinkSender},
};
use codeana_model::{AnalysisBackend, DomainError, ErrorCode, Manifest, new_id};
use codeana_worker_runtime::delivery::{Receiver, RequestBinding};
use std::path::Path;
use tokio_util::sync::CancellationToken;

pub(crate) struct AnalysisRequest<'a> {
    pub manifest: &'a Manifest,
    pub profile: &'a str,
    pub baseline: &'a str,
    pub old: Option<&'a BaselineInput>,
    pub full: bool,
    pub checkpoint_spool: Option<&'a Path>,
}

impl<'a> AnalysisRequest<'a> {
    fn message(&self, deadline_ms: Option<u64>) -> Result<Body> {
        let baseline_summary_json = if self.full {
            Vec::new()
        } else {
            self.old
                .map(serde_json::to_vec)
                .transpose()?
                .unwrap_or_default()
        };
        Ok(Body::Analyze(w::Analyze {
            deadline_ms,
            baseline_summary_json,
            manifest: Some(map(self.manifest)?),
            profile: self.profile.into(),
            baseline: self.baseline.into(),
            full: self.full,
            checkpoint_spool: self
                .checkpoint_spool
                .map(|dir| dir.to_string_lossy().into_owned())
                .unwrap_or_default(),
        }))
    }
    fn receiver(&self, worker: &Worker) -> Result<Receiver<'a>> {
        let scope = Scope::new(
            &worker.context.unit,
            self.manifest,
            &worker.previous_sources,
            &worker.publication_modules,
            &worker.context.source_languages,
            if worker.fixture {
                Mode::Fixture
            } else {
                Mode::Compiler
            },
            None,
        )?;
        Ok(Receiver::new(
            RequestBinding {
                manifest: self.manifest,
                profile: self.profile,
                baseline: self.baseline,
                producer: worker.context.producer.clone(),
                full: self.full,
                scope,
            },
            OutputLimits::UNBOUNDED,
            None,
        ))
    }
}

/// Always join the consumer, including on cancellation. A closed channel
/// caused by the consumer failing must report the original storage error.
pub(crate) async fn complete_stream<T>(
    receipt: Result<AnalysisHeader>,
    task: Option<tokio::task::JoinHandle<Result<T>>>,
) -> Result<(AnalysisHeader, T)> {
    let staged = match task {
        Some(task) => Some(task.await?),
        None => None,
    };
    match (receipt, staged) {
        (Err(transport), Some(Err(storage)))
            if transport
                .downcast_ref::<DomainError>()
                .is_some_and(|e| e.code == ErrorCode::CandidateStreamClosed) =>
        {
            Err(storage)
        }
        (Err(error), _) => Err(error),
        (Ok(header), Some(result)) => Ok((header, result?)),
        (Ok(_), None) => bail!("RESULT_BEGIN_MISSING"),
    }
}

struct AttemptLog {
    trace: codeana_contracts::diagnostics::Trace,
    clock: codeana_contracts::diagnostics::Clock,
    process_group: u32,
    backend: AnalysisBackend,
    unit: Option<String>,
    attempt: String,
    outcome: &'static str,
}

impl Drop for AttemptLog {
    fn drop(&mut self) {
        self.trace.event(
            "worker_attempt",
            Some("analyze"),
            self.clock,
            serde_json::json!({
                "backend": self.backend.as_str(), "unit": self.unit, "attempt": self.attempt,
                "process_group": self.process_group, "outcome": self.outcome,
                "physical_io_bytes": null, "os_schedule_wait_ns": null,
            }),
        );
    }
}

impl Worker {
    pub async fn analyze(
        &mut self,
        request: AnalysisRequest<'_>,
        cancel: &CancellationToken,
    ) -> Result<SpooledAnalysis> {
        let limits = codeana_contracts::graph_delivery::OutputLimits::UNBOUNDED;
        let mut archive_task = None;
        let header = self
            .analyze_into(request, cancel, |_| {
                let (sender, records) = codeana_graph_io::stream::GraphStream::channel();
                archive_task = Some(tokio::task::spawn_blocking(move || -> Result<_> {
                    let mut archive = GraphArchiveBuilder::new(None, limits.bytes, limits.facts)?;
                    for row in records {
                        archive.push(&row?)?;
                    }
                    archive.seal()
                }));
                Ok(sender)
            })
            .await;
        let (header, records) = complete_stream(header, archive_task).await?;
        Ok(SpooledAnalysis { header, records })
    }

    pub async fn analyze_into(
        &mut self,
        mut request: AnalysisRequest<'_>,
        cancel: &CancellationToken,
        mut begin_sink: impl FnMut(&AnalysisHeader) -> Result<SinkSender>,
    ) -> Result<AnalysisHeader> {
        let report = codeana_contracts::performance::Report::new("transport");
        report
            .capture
            .scope(async {
                loop {
                    self.attempt = new_id("attempt");
                    let mut log = self.attempt_log();
                    self.send(request.message(self.remaining_ms())?).await?;
                    let begin = match self.receive(cancel).await? {
                        Body::Begin(begin) => begin,
                        // Only a pre-Begin Delta can transition, and only once.
                        Body::Replan(_) if !request.full => {
                            request.full = true;
                            if let Some(log) = &mut log {
                                log.outcome = "replan";
                            }
                            continue;
                        }
                        _ => bail!(DomainError::new(ErrorCode::ExpectedResultBegin, "")),
                    };
                    let mut receiver = request.receiver(self)?;
                    let header = receiver.begin(begin)?;
                    let sink = begin_sink(&header)?;
                    self.deliver_rows(receiver, &sink, cancel).await?;
                    if let Some(log) = &mut log {
                        log.outcome = "ok";
                        log.trace.event(
                            "stream_metrics",
                            None,
                            log.clock,
                            serde_json::to_value(sink.metrics.summary())?,
                        );
                    }
                    return Ok(header);
                }
            })
            .await
    }

    fn attempt_log(&self) -> Option<AttemptLog> {
        diagnostics::detailed().then(|| AttemptLog {
            trace: diagnostics::current(),
            clock: diagnostics::Clock::start(),
            process_group: self.process_group,
            backend: self.context.backend(),
            unit: diagnostics::safe_id(&self.context.unit),
            attempt: self.attempt.clone(),
            outcome: "interrupted",
        })
    }

    async fn deliver_rows(
        &mut self,
        mut receiver: Receiver<'_>,
        sink: &SinkSender,
        cancel: &CancellationToken,
    ) -> Result<()> {
        loop {
            let event = match self.receive(cancel).await? {
                Body::Chunk(chunk) => {
                    let batch = receiver.chunk(chunk)?;
                    if batch.is_empty() {
                        continue;
                    }
                    GraphStreamEvent::Batch(batch)
                }
                Body::End(end) => GraphStreamEvent::VerifiedEnd(receiver.end(&end)?),
                _ => bail!(DomainError::new(ErrorCode::UnexpectedResultMessage, "")),
            };
            let finished = matches!(event, GraphStreamEvent::VerifiedEnd(_));
            tokio::select! {
                biased;
                _ = cancel.cancelled() => bail!(DomainError::new(ErrorCode::Cancelled, "")),
                sent = sink.send(event) => sent.map_err(|_| DomainError::new(ErrorCode::CandidateStreamClosed, ""))?,
            }
            if finished {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn sink_errors_replace_only_secondary_transport_closures() {
        for (error, expected) in [
            (ErrorCode::CandidateStreamClosed, "disk failure"),
            (ErrorCode::Cancelled, "CANCELLED"),
        ] {
            let sink = tokio::spawn(async { Err::<(), _>(anyhow::anyhow!("disk failure")) });
            let result = complete_stream(Err(DomainError::new(error, "").into()), Some(sink)).await;
            assert!(result.unwrap_err().to_string().contains(expected));
        }
    }
}
