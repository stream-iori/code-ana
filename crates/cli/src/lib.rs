//! Shared response delivery for the CLI and standalone input exporter.
use anyhow::Result;
use clap::Args;
use codeana_model::{DeliveryOptions, Evidence, Output, Record, Request, TaskResult};
use std::path::PathBuf;

pub mod output_io;

#[derive(Args, Clone, Default)]
pub struct LocalOutputArgs {
    #[arg(long, hide_short_help = true, value_parser = ["text", "json"], help = "Text output by default. Use --format json for structured output")]
    pub format: Option<String>,
    #[arg(long, help = "Show additional response details")]
    pub detail: bool,
    #[arg(long, value_name = "NEWPATH", help = "Save the response to a new file")]
    pub export: Option<PathBuf>,
    #[arg(long, hide_short_help = true, default_value_t = codeana_model::DEFAULT_MAX_OUTPUT_BYTES, value_parser = clap::value_parser!(u64).range(2048..=8388608), help = "Maximum encoded response bytes")]
    pub max_output_bytes: u64,
}

impl LocalOutputArgs {
    pub fn request(&self) -> Result<Request> {
        Ok(Request {
            delivery: DeliveryOptions {
                format: self.format.as_deref().map(str::parse).transpose()?,
                detail: Some(self.detail),
                ..Default::default()
            },
            max_output_bytes: self.max_output_bytes,
            ..Default::default()
        })
    }
}

pub fn local_response<T: serde::Serialize>(value: &T, output: &LocalOutputArgs) -> Result<i32> {
    let request = output.request()?;
    let result = TaskResult::success(Output {
        records: vec![Record::display(value)?],
        evidence: Evidence::complete(),
        ..Default::default()
    });
    emit_local(&request, result, output.export.as_deref())
}

pub fn emit_local(
    request: &Request,
    mut result: TaskResult,
    export: Option<&std::path::Path>,
) -> Result<i32> {
    let bytes = codeana_application::render_response(request, &mut result)?;
    output_io::emit(request, &result, &bytes, export)
}
