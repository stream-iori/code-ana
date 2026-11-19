//! Local diagnostics shared by the RPC, execution and storage layers.
use crate::performance::{monotonic_ns, thread_cpu};
use codeana_model::{DomainError, ErrorCode, hash, new_id};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    sync::{Arc, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const TRACE_HEADER: &str = "x-codeana-trace-id";
const VERSION: u8 = 1;
static OUTPUT: OnceLock<Output> = OnceLock::new();
static DETAIL: OnceLock<bool> = OnceLock::new();
static CLIENT: OnceLock<Trace> = OnceLock::new();

tokio::task_local! { static ASYNC_TRACE: Trace; }
thread_local! {
    static SYNC_TRACE: RefCell<Option<Trace>> = const { RefCell::new(None) };
    static DEFERRED: RefCell<Option<DeferredPhases>> = const { RefCell::new(None) };
}
#[derive(Default)]
struct DeferredPhases {
    phases: Vec<(Trace, &'static str, Clock)>,
    dropped: u64,
}

struct Output {
    generation: Arc<str>,
    sink: Arc<dyn RecordSink>,
}

pub trait RecordSink: Send + Sync {
    fn enqueue(&self, record: Record);
    fn dropped(&self, count: u64);
}

pub fn install(generation: Arc<str>, sink: Arc<dyn RecordSink>) -> bool {
    OUTPUT.set(Output { generation, sink }).is_ok()
}

pub fn detailed() -> bool {
    *DETAIL.get_or_init(|| std::env::var_os("CODEANA_PERFORMANCE_TIMINGS_DIR").is_some())
}

pub fn safe_id(value: &str) -> Option<String> {
    if value.is_empty() {
        return None;
    }
    if value.len() <= 128
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
    {
        Some(value.to_owned())
    } else {
        Some(format!("sha256_{}", hash(value)))
    }
}

#[derive(Clone, Default, Serialize)]
pub struct Trace {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub world: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}
impl Trace {
    pub fn incoming(header: Option<&str>, operation: &str, request: &str) -> Self {
        let trace_id = header.filter(|s| {
            s.strip_prefix("trace_")
                .is_some_and(|hex| hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        });
        Self {
            trace_id: Some(trace_id.map_or_else(|| new_id("trace"), str::to_owned)),
            request_id: safe_id(request),
            operation: safe_id(operation),
            ..Self::default()
        }
    }

    pub fn request(mut self, request: &str) -> Self {
        self.request_id = safe_id(request);
        self
    }
    pub fn task(mut self, task: &str) -> Self {
        self.task_id = safe_id(task);
        self
    }
    pub fn operation(mut self, operation: &str) -> Self {
        self.operation = safe_id(operation);
        self
    }
    pub fn project(mut self, project: &str) -> Self {
        self.project = safe_id(project);
        self
    }
    pub fn revision(mut self, revision: &str) -> Self {
        self.revision = safe_id(revision);
        self
    }
    pub fn world(mut self, world: &str) -> Self {
        self.world = safe_id(world);
        self
    }
    pub fn branch(mut self, branch: &str) -> Self {
        self.branch = safe_id(branch);
        self
    }

    pub async fn scope<F: Future>(self, future: F) -> F::Output {
        ASYNC_TRACE.scope(self, future).await
    }

    pub fn sync<T>(self, f: impl FnOnce() -> T) -> T {
        struct Reset(Option<Trace>);
        impl Drop for Reset {
            fn drop(&mut self) {
                SYNC_TRACE.with(|slot| slot.replace(self.0.take()));
            }
        }
        let _reset = Reset(SYNC_TRACE.with(|slot| slot.replace(Some(self))));
        f()
    }

    pub fn phase(&self, phase: &'static str, clock: Clock) {
        if !detailed() || OUTPUT.get().is_none() {
            return;
        }
        let clock = clock.stop();
        if !DEFERRED.with_borrow_mut(|slot| {
            let Some(deferred) = slot else { return false };
            if deferred.phases.len() < 128 {
                deferred.phases.push((self.clone(), phase, clock));
            } else {
                deferred.dropped += 1;
            }
            true
        }) {
            self.event("phase", Some(phase), clock, Value::Null);
        }
    }

    pub fn terminal(&self, clock: Clock, outcome: &str, code: &str, data: Value) {
        let limited = data["limits"]
            .as_array()
            .is_some_and(|limits| !limits.is_empty());
        let failed_branches = data["failed_branches"].as_u64().unwrap_or_default();
        if detailed()
            || outcome != "ok"
            || limited
            || failed_branches != 0
            || clock.elapsed() >= Duration::from_millis(100)
        {
            self.event(
                "request_end",
                None,
                clock,
                json!({
                    "outcome": outcome, "code": safe_id(code), "result": data
                }),
            );
        }
    }

    pub fn event(
        &self,
        event: &'static str,
        phase: Option<&'static str>,
        clock: Clock,
        data: Value,
    ) {
        if let Some(output) = OUTPUT.get() {
            output.sink.enqueue(Record::new(
                "daemon",
                Some(output.generation.clone()),
                self,
                event,
                phase,
                clock,
                data,
            ));
        }
    }
}

pub fn current() -> Trace {
    SYNC_TRACE
        .with_borrow(Clone::clone)
        .or_else(|| ASYNC_TRACE.try_with(Clone::clone).ok())
        .unwrap_or_default()
}

#[derive(Clone, Copy)]
pub struct Clock {
    start_ns: Option<u64>,
    started: Instant,
    cpu_ns: Option<u64>,
    stopped: Option<(Option<u64>, Duration, Option<u64>)>,
}
impl Clock {
    pub fn reported(start: u64, end: u64) -> Self {
        Self {
            start_ns: Some(start),
            started: Instant::now(),
            cpu_ns: None,
            stopped: Some((
                Some(end),
                Duration::from_nanos(end.saturating_sub(start)),
                None,
            )),
        }
    }
    pub fn start() -> Self {
        Self {
            start_ns: monotonic_ns(),
            started: Instant::now(),
            cpu_ns: None,
            stopped: None,
        }
    }
    pub fn sync() -> Self {
        Self {
            cpu_ns: thread_cpu(),
            ..Self::start()
        }
    }
    pub fn elapsed(self) -> Duration {
        self.stopped
            .map_or_else(|| self.started.elapsed(), |(_, elapsed, _)| elapsed)
    }
    pub fn start_ns(self) -> Option<u64> {
        self.start_ns
    }
    pub fn stop(mut self) -> Self {
        if self.stopped.is_none() {
            self.stopped = Some((
                monotonic_ns(),
                self.started.elapsed(),
                self.cpu_ns
                    .and_then(|start| thread_cpu()?.checked_sub(start)),
            ));
        }
        self
    }
}

pub fn defer_phases<T>(operation: impl FnOnce() -> T) -> T {
    if !detailed() || OUTPUT.get().is_none() || DEFERRED.with_borrow(Option::is_some) {
        return operation();
    }
    struct Flush;
    impl Drop for Flush {
        fn drop(&mut self) {
            if let Some(deferred) = DEFERRED.with_borrow_mut(Option::take) {
                for (trace, phase, clock) in deferred.phases {
                    trace.event("phase", Some(phase), clock, Value::Null);
                }
                if deferred.dropped != 0
                    && let Some(output) = OUTPUT.get()
                {
                    output.sink.dropped(deferred.dropped);
                }
            }
        }
    }
    DEFERRED.with(|slot| slot.replace(Some(DeferredPhases::default())));
    let _flush = Flush;
    operation()
}

pub fn measure<T>(phase: &'static str, f: impl FnOnce() -> T) -> T {
    if !detailed() || OUTPUT.get().is_none() {
        return f();
    }
    let trace = current();
    if trace.trace_id.is_none() {
        return f();
    }
    let clock = Clock::sync();
    let value = f();
    trace.phase(phase, clock);
    value
}

pub fn error_code(error: &anyhow::Error) -> &str {
    error
        .downcast_ref::<DomainError>()
        .map_or(ErrorCode::Failed.as_str(), |e| e.code.as_str())
}

pub fn client() -> Option<&'static Trace> {
    detailed().then(|| CLIENT.get_or_init(|| Trace::incoming(None, "cli", "")))
}
pub fn client_event(event: &'static str, phase: Option<&'static str>, clock: Clock, data: Value) {
    if let Some(trace) = client() {
        let record = Record::new("cli", None, trace, event, phase, clock, data);
        if let Ok(line) = serde_json::to_string(&record) {
            eprintln!("{line}");
        }
    }
}

#[derive(Serialize)]
pub struct Record {
    schema_version: u8,
    component: &'static str,
    generation: Option<Arc<str>>,
    pid: u32,
    utc_ms: u64,
    event: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    phase: Option<&'static str>,
    start_ns: Option<u64>,
    end_ns: Option<u64>,
    elapsed_us: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cpu_ns: Option<u64>,
    #[serde(flatten)]
    trace: Trace,
    #[serde(skip_serializing_if = "Value::is_null")]
    data: Value,
}
impl Record {
    pub fn new(
        component: &'static str,
        generation: Option<Arc<str>>,
        trace: &Trace,
        event: &'static str,
        phase: Option<&'static str>,
        clock: Clock,
        data: Value,
    ) -> Self {
        let (end_ns, elapsed, cpu_ns) = clock.stop().stopped.expect("stopped clock");
        Self {
            schema_version: VERSION,
            component,
            generation,
            pid: std::process::id(),
            utc_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            event,
            phase,
            start_ns: clock.start_ns,
            end_ns,
            elapsed_us: elapsed.as_micros() as u64,
            cpu_ns,
            trace: trace.clone(),
            data,
        }
    }
}
