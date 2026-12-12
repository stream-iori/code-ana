//! Shared response delivery for the CLI and standalone input exporter.
use anyhow::Result;
use clap::Args;
use codeana_model::{DeliveryOptions, Evidence, Output, Record, TaskInput, TaskResult};
use std::path::PathBuf;

pub mod output_io;

#[derive(Args, Clone, Default)]
pub struct LocalOutputArgs {
    #[arg(long, hide_short_help = true, help = "Emit JSON for tests and scripts")]
    pub json: bool,
    #[arg(long, help = "Show additional response details")]
    pub detail: bool,
    #[arg(long, value_name = "NEWPATH", help = "Save the response to a new file")]
    pub export: Option<PathBuf>,
    #[arg(long="max-bytes", hide_short_help = true, default_value_t = codeana_model::DEFAULT_MAX_OUTPUT_BYTES, value_parser = clap::value_parser!(u64).range(2048..=8388608), help = "Maximum encoded response bytes")]
    pub max_output_bytes: u64,
}

impl LocalOutputArgs {
    pub fn request(&self) -> Result<TaskInput> {
        Ok(TaskInput {
            delivery: DeliveryOptions {
                format: self.json.then_some(codeana_model::OutputFormat::Json),
                detail: Some(self.detail),
                ..Default::default()
            },
            command: codeana_model::OperationArgs {
                max_output_bytes: self.max_output_bytes,
                ..Default::default()
            },
            ..Default::default()
        })
    }
}

pub fn local_response<T: serde::Serialize>(
    operation: &str,
    value: &T,
    output: &LocalOutputArgs,
) -> Result<i32> {
    let request = output.request()?;
    let result = TaskResult::success(Output {
        records: vec![Record::display(value)?],
        evidence: Evidence::complete(),
        ..Default::default()
    });
    emit_local(operation, &request, result, output.export.as_deref())
}

pub fn emit_local(
    operation: &str,
    request: &TaskInput,
    mut result: TaskResult,
    export: Option<&std::path::Path>,
) -> Result<i32> {
    let bytes = codeana_application::render_named_response(request, &mut result, operation)?;
    output_io::emit(request, &result, &bytes, export)
}
