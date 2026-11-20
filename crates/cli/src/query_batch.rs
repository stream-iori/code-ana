use super::*;
use codeana_contracts::QUERY_BATCH_CAPABILITY;
use codeana_model::{DomainError, ErrorCode};
use std::io::Write;

pub(super) async fn execute(cli: &Cli, path: &Path) -> Result<i32> {
    let input = (|| -> Result<p::QueryBatchRequest> {
        let bytes = codeana_config::bounded_read(path, 128 << 10)?;
        let mut input: p::QueryBatchRequest = serde_json::from_slice(&bytes)
            .context(DomainError::new(ErrorCode::BatchInvalidPlan, "JSON plan"))?;
        if input.project.is_empty() {
            input.project = cli
                .project
                .to_str()
                .context(DomainError::new(ErrorCode::NonUtf8Project, ""))?
                .into();
        } else {
            ensure!(
                !cli.project_explicit,
                DomainError::new(ErrorCode::BatchInvalidPlan, "project specified twice")
            );
        }
        codeana_application::preflight_query_batch(&input)?;
        Ok(input)
    })();
    let input = match input {
        Ok(input) => input,
        Err(error) => {
            eprintln!("{error:#}");
            return Ok(2);
        }
    };
    let home = private_home(&cli.home.clone().unwrap_or(default_home()?))?;
    let mut connection = connect(&home, true).await?;
    connection.require(
        QUERY_BATCH_CAPABILITY,
        ErrorCode::DaemonQueryCapabilityUnsupported,
        QUERY_BATCH_CAPABILITY,
    )?;
    let request = authenticated(input, &connection.endpoint)?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let response = tokio::select! {
        response = crate::connection::client_phase("cli_batch", connection.client.query_batch(request)) => response?,
        _ = tokio::signal::ctrl_c() => return Ok(130),
        _ = terminate.recv() => return Ok(130),
    }
    .into_inner();
    std::io::stdout().lock().write_all(&response.json)?;
    Ok(response.exit_code)
}
