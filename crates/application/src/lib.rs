//! Application orchestration. CLI and Java adapters contain no product policy.
mod analysis_unit;
mod compare;
mod doctor;
pub use doctor::{DoctorRuntime, doctor};
mod foreground_query;
mod index_plan;
mod indexing;
mod input_process;
pub mod inputs;
mod java;
pub mod maven_inputs;
mod output;
mod paging;
pub mod presentation;
mod supervisor;
mod unit_ownership;
pub use compare::source_only as compare_source;
pub use output::{render as render_response, render_named as render_named_response};
pub mod ports;
mod publication;
mod python_inputs;
mod query_batch;
mod reports;
mod typescript_inputs;
pub use codeana_query::input_contract::{
    QUERY_SCOPES, REFERENCE_RELATIONS, depth_requires_transitive, hierarchy_relations,
    input_fields as query_input_fields, overview_sections_for, stage_consumes_input,
};
pub use codeana_query::{PipelineStageIndex, stage_handoff};
pub use reports::report_markdown;
mod input_contract;
mod operation_router;
pub use input_contract::input_fields as command_input_fields;
pub use query_batch::preflight as preflight_query_batch;
mod go_inputs;
mod query_service;
mod rust_inputs;
mod scheduler;
mod task_execution;
mod task_runner;
type BoundCommand = TaskCommand<query_service::Route>;
use ports::IndexService;
pub use task_runner::ShutdownReason;
mod maintenance;
mod timings;
mod worker;
mod worker_budget;
mod worker_capacity;
pub mod worker_diagnostics;
mod worker_service;
use anyhow::{Context, Result, bail, ensure};
use codeana_config::Capture;
use codeana_contracts::{terminal, v1 as p};
use codeana_model::*;
use codeana_storage::Store;
use indexing::IndexTask;
use ports::repositories::*;
use serde::{Deserialize, Serialize};

fn resource_error(e: &anyhow::Error) -> bool {
    e.downcast_ref::<DomainError>()
        .is_some_and(|e| e.code == ErrorCode::ComputationLimit)
}

#[cfg(test)]
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

mod endpoint;
mod engine;
mod home;
mod index_refresh;
mod query_reader;
pub use endpoint::{DaemonBuild, Endpoint, process_identity};
pub use engine::{DirectQuery, Engine};
pub use home::{default_home, inspect_home, private_home, project_path};
use query_reader::{CancelableReader, FilesReader};
pub use task_runner::{Event, TaskReplay, TaskWatch};

/// Context-free validation used before local preparation/daemon discovery.
pub fn is_query_operation(operation: Operation) -> bool {
    codeana_query::OPERATIONS.contains(&operation.as_str())
}

pub fn preflight_request(request: &TaskInput) -> Result<()> {
    input_contract::validate(request)?;
    codeana_query::preflight(request)
}
