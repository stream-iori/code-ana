use super::*;
use codeana_contracts::QUERY_BATCH_CAPABILITY;
use codeana_model::{DomainError, ErrorCode};
use std::io::Write;

pub(super) async fn execute(cli: &Cli, path: &Path, compact_text: bool) -> Result<i32> {
    let input = (|| -> Result<p::QueryBatchRequest> {
        let bytes = codeana_config::bounded_read(path, 128 << 10)?;
        let mut input: p::QueryBatchRequest = serde_json::from_slice(&bytes)
            .context(DomainError::new(ErrorCode::BatchInvalidPlan, "JSON plan"))?;
        let project = if input.project.is_empty() {
            &cli.project
        } else {
            ensure!(
                !cli.project_explicit,
                DomainError::new(ErrorCode::BatchInvalidPlan, "project specified twice")
            );
            Path::new(&input.project)
        };
        input.project = codeana_application::project_path(project)?
            .to_str()
            .context(DomainError::new(ErrorCode::NonUtf8Project, ""))?
            .into();
        input.compact_text = compact_text;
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
    if compact_text {
        connection.require_compact_output()?;
    }
    let request = authenticated(input, &connection.endpoint)?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let response = tokio::select! {
        response = crate::connection::client_phase("cli_batch", connection.client.query_batch(request)) => response?,
        _ = tokio::signal::ctrl_c() => return Ok(130),
        _ = terminate.recv() => return Ok(130),
    }
    .into_inner();
    let bytes = if compact_text {
        &response.text
    } else {
        &response.json
    };
    ensure!(
        !bytes.is_empty(),
        DomainError::new(
            ErrorCode::OutputFormatUnavailable,
            "batch receipt unavailable"
        )
    );
    std::io::stdout().lock().write_all(bytes)?;
    Ok(response.exit_code)
}
