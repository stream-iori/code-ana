use super::*;
use codeana_contracts::QUERY_BATCH_CAPABILITY;
use codeana_model::{DomainError, ErrorCode};

pub(super) async fn execute(cli: &Cli, path: &Path, compact_text: bool) -> Result<i32> {
    let input = (|| -> Result<codeana_model::BatchInput> {
        let bytes = codeana_config::bounded_read(path, 128 << 10)?;
        let mut input: codeana_model::BatchInput = serde_json::from_slice(&bytes)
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
    let request = p::QueryInput {
        plan: Some(p::query_input::Plan::Batch(map(&input)?)),
    };
    direct_query::execute(
        &mut connection.client,
        &connection.endpoint,
        request,
        &Request::default(),
        None,
    )
    .await
}
