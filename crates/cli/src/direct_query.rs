//! Foreground query delivery through one RPC.
use super::*;
use codeana_model::{DomainError, ErrorCode};

pub(super) async fn execute(
    client: &mut TaskServiceClient<Channel>,
    endpoint: &Endpoint,
    request: p::TaskRequest,
    requested: &codeana_model::Request,
    export: Option<&Path>,
) -> Result<i32> {
    let request = authenticated(request, endpoint)?;
    let response = async {
        let mut stream = client.query(request).await?.into_inner();
        let mut records = Vec::new();
        let mut payload_bytes = 0usize;
        let mut terminal = None;
        loop {
            let next = tokio::select! {
                next = stream.message() => next?,
                _ = tokio::time::sleep(Duration::from_millis(100)), if export.is_none() => {
                    output_io::ensure_open()?;
                    continue;
                }
            };
            let Some(frame) = next else { break };
            ensure!(
                terminal.is_none(),
                DomainError::new(
                    ErrorCode::EventStreamInterrupted,
                    "frame after query terminal"
                )
            );
            match frame.body {
                Some(p::query_frame::Body::Record(record)) => {
                    ensure!(
                        record.projection_version == codeana_model::PUBLIC_PROJECTION_VERSION,
                        DomainError::new(
                            ErrorCode::OutputFormatUnavailable,
                            "query projection changed"
                        )
                    );
                    payload_bytes = payload_bytes.saturating_add(record.record.len());
                    ensure!(
                        payload_bytes <= codeana_model::MAX_RESULT && records.len() < 10000,
                        DomainError::new(
                            ErrorCode::ExportBudget,
                            "query response exceeded its bound"
                        )
                    );
                    records.push(codeana_model::Record::decode_current(&record.record)?);
                }
                Some(p::query_frame::Body::Terminal(value)) => terminal = Some(value),
                None => anyhow::bail!(DomainError::new(ErrorCode::EmptyTaskEvent, "query frame")),
            }
        }
        let terminal = terminal.context(DomainError::new(
            ErrorCode::EventStreamInterrupted,
            "query terminal unavailable",
        ))?;
        let mut result = codeana_contracts::task_result(&terminal)?;
        result.output.records = records;
        let mut request = requested.clone();
        let context = &result.output.delivery.context;
        request.delivery.format = Some(context.format);
        request.delivery.detail = Some(context.detail);
        request.max_output_bytes = context.max_output_bytes;
        let bytes = codeana_application::render_response(&request, &mut result)?;
        output_io::emit(&request, &result, &bytes, export)
    };
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        result = connection::client_phase("cli_query", response) => result,
        _ = tokio::signal::ctrl_c() => Ok(130),
        _ = terminate.recv() => Ok(130),
    }
}
