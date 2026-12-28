use super::{
    Cli, Context, Path, Result, TaskInput, connect, default_home, direct_query, ensure, map, p,
    private_home,
};
use codeana_contracts::QUERY_BATCH_CAPABILITY;
use codeana_model::{DomainError, ErrorCode};

pub(super) async fn execute(
    cli: &Cli,
    path: &Path,
    compact_text: bool,
    strict: bool,
) -> Result<i32> {
    use std::io::Read;
    const LIMIT: u64 = 128 << 10;
    let bytes = if path == Path::new("-") {
        let mut data = Vec::new();
        std::io::stdin()
            .lock()
            .take(LIMIT + 1)
            .read_to_end(&mut data)?;
        ensure!(
            data.len() as u64 <= LIMIT,
            DomainError::new(ErrorCode::BatchInvalidPlan, "maximum 128 KiB")
        );
        data
    } else {
        codeana_config::bounded_read(path, 128 << 10).with_context(|| {
            format!(
                "read query batch PLAN.json at {} (use a file with a branches array)",
                path.display()
            )
        })?
    };
    let input = (|| -> Result<codeana_model::BatchInput> {
        #[derive(serde::Deserialize)]
        struct Plan {
            #[serde(default)]
            selector: Option<String>,
            #[serde(flatten)]
            input: codeana_model::BatchInput,
        }
        let Plan {
            selector,
            mut input,
        } = serde_json::from_slice(&bytes)
            .context(DomainError::new(ErrorCode::BatchInvalidPlan, "JSON plan"))?;
        if let Some(selector) = selector {
            for branch in &mut input.branches {
                if branch.selector.is_empty() {
                    branch.selector.clone_from(&selector);
                }
            }
        }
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
        input.strict = strict;
        codeana_application::preflight_query_batch(&input)?;
        Ok(input)
    })();
    let input = match input {
        Ok(input) => input,
        Err(error) => {
            eprintln!(
                "query batch {}: {error:#}. See query batch --help for a PLAN.json example",
                path.display()
            );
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
        &TaskInput::default(),
        None,
    )
    .await
}
