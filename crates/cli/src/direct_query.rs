//! Foreground query delivery through one RPC.
use super::{
    Channel, Context, Duration, Endpoint, Path, Result, TaskServiceClient, authenticated,
    connection, ensure, output_io, p, rpc_deadline,
};
use codeana_contracts::query_delivery;
use codeana_model::{DomainError, ErrorCode};

pub(super) async fn execute(
    client: &mut TaskServiceClient<Channel>,
    endpoint: &Endpoint,
    request: p::QueryInput,
    requested: &codeana_model::TaskInput,
    export: Option<&Path>,
) -> Result<i32> {
    let mut request = authenticated(request, endpoint)?;
    request.set_timeout(rpc_deadline(requested.deadline_seconds));
    let response = async {
        let mut stream = client.query(request).await?.into_inner();
        let mut bytes = Vec::new();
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
                Some(p::query_frame::Body::Chunk(chunk)) => {
                    query_delivery::append(chunk, &mut bytes)?
                }
                Some(p::query_frame::Body::End(value)) => terminal = Some(value),
                None => anyhow::bail!(DomainError::new(ErrorCode::EmptyTaskEvent, "query frame")),
            }
        }
        let terminal = terminal.context(DomainError::new(
            ErrorCode::EventStreamInterrupted,
            "query terminal unavailable",
        ))?;
        let result = query_delivery::finish(terminal, bytes.len())?;
        let mut request = requested.clone();
        let context = &result.output.delivery.context;
        request.delivery.format = Some(context.format);
        request.delivery.detail = Some(context.detail);
        request.command.max_output_bytes = context.max_output_bytes;
        output_io::emit(&request, &result, &bytes, export)
    };
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        result = connection::client_phase("cli_query", response) => result,
        _ = tokio::signal::ctrl_c() => Ok(130),
        _ = terminate.recv() => Ok(130),
    }
}
