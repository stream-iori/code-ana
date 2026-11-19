//! Execution phase and source counters for the process diagnostics stream.
use codeana_contracts::diagnostics::{self, Clock, Trace};
use codeana_model::source_metrics;
use serde_json::json;
use std::{collections::BTreeMap, time::Instant};

pub(super) fn source_scope<T>(trace: Trace, operation: impl FnOnce() -> T) -> T {
    if !diagnostics::detailed() {
        return trace.sync(operation);
    }
    trace.clone().sync(|| {
        let clock = Clock::sync();
        let (result, metrics) = source_metrics::measure(operation);
        if metrics.reads != 0 || metrics.hashes != 0 || metrics.positions != 0 {
            trace.event("source_metrics", None, clock, json!(metrics));
        }
        result
    })
}

pub(super) fn query_phase<T>(phase: &'static str, operation: impl FnOnce() -> T) -> T {
    diagnostics::measure(phase, operation)
}

pub(crate) struct IndexTimings {
    trace: Trace,
    clock: Clock,
    started: Instant,
    phases: BTreeMap<&'static str, u64>,
    storage: BTreeMap<String, u64>,
}
impl IndexTimings {
    pub(crate) fn start() -> Option<Self> {
        diagnostics::detailed().then(|| Self {
            trace: diagnostics::current(),
            clock: Clock::start(),
            started: Instant::now(),
            phases: BTreeMap::new(),
            storage: BTreeMap::new(),
        })
    }

    pub(crate) fn phase(&mut self, name: &'static str) {
        self.phases
            .insert(name, self.started.elapsed().as_millis() as u64);
    }

    pub(crate) fn storage(&mut self, phases: &BTreeMap<String, u64>) {
        self.storage.clone_from(phases);
    }
}
impl Drop for IndexTimings {
    fn drop(&mut self) {
        self.trace.event(
            "index_timings",
            None,
            self.clock,
            json!({
                "checkpoints_ms": self.phases, "storage_ms": self.storage,
            }),
        );
    }
}
