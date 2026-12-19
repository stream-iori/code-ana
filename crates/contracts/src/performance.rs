//! Opt-in, bounded diagnostics. Context follows async tasks, never OS-thread migration.
use serde::Serialize;
use std::{
    future::Future,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

/// A clock shared with local benchmark clients. Keep wall time out of overlap calculations.
pub fn monotonic_ns() -> Option<u64> {
    let mut value = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime initializes the timespec on success.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, value.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: clock_gettime succeeded and initialized the entire timespec above.
    let value = unsafe { value.assume_init() };
    Some(value.tv_sec as u64 * 1_000_000_000 + value.tv_nsec as u64)
}

#[derive(Clone, Copy)]
#[repr(usize)]
pub enum Metric {
    EngineLoad,
    EngineStart,
    EnginePoll,
    DescriptorRead,
    RawRead,
    RawDigest,
    RawDecode,
    RawValidate,
    RawIdentityHash,
    RawDedup,
    RawSeal,
    ArchiveRead,
    ArchiveDecode,
    ArchiveDigest,
    ArchiveEncode,
    ArchiveWrite,
    ArchiveFlush,
    ArchiveSync,
    FactToWire,
    FactFromWire,
    FrameEncode,
    FrameWriteWait,
    FrameReadWait,
    FrameValidate,
    FrameDecode,
    BlobCopy,
    BlobFileSync,
    DirectorySync,
    BlobHash,
    PublishBlobCheck,
    PublishFileSync,
    PublishMove,
    CatalogCommit,
    DedupNew,
    DedupSame,
    DedupCommit,
    DescriptorDecode,
    DescriptorBytes,
    BundleVerify,
    RustSourceRead,
    RustSourceVerify,
    RustAstPreflight,
    RustDatabaseLoad,
    RustDeclarations,
    RustBindings,
    RustRecords,
    PythonFrozenInputs,
    PythonSolve,
    PythonFacts,
    PythonRecords,
    TypeScriptFrozenInputs,
    TypeScriptProgram,
    TypeScriptSemantics,
    TypeScriptArchive,
    TypeScriptProjection,
    WorkerDelivery,
}
const NAMES: [&str; Metric::WorkerDelivery as usize + 1] = [
    "engine_load",
    "engine_start",
    "engine_poll",
    "descriptor_read",
    "raw_read",
    "raw_digest",
    "raw_decode",
    "raw_validate",
    "raw_identity_hash",
    "raw_dedup",
    "raw_seal",
    "archive_read",
    "archive_decode",
    "archive_digest",
    "archive_encode",
    "archive_write",
    "archive_flush",
    "archive_sync",
    "fact_to_wire",
    "fact_from_wire",
    "frame_encode",
    "frame_write_wait",
    "frame_read_wait",
    "frame_validate",
    "frame_decode",
    "blob_copy",
    "blob_file_sync",
    "directory_sync",
    "blob_hash",
    "publish_blob_check",
    "publish_file_sync",
    "publish_move",
    "catalog_commit",
    "dedup_new",
    "dedup_same",
    "dedup_commit",
    "descriptor_decode",
    "descriptor_bytes",
    "bundle_verify",
    "rust_source_read",
    "rust_source_verify",
    "rust_ast_preflight",
    "rust_database_load",
    "rust_declarations",
    "rust_bindings",
    "rust_records_and_backpressure",
    "python_frozen_inputs",
    "python_solve",
    "python_facts",
    "python_records_and_backpressure",
    "typescript_frozen_inputs",
    "typescript_program",
    "typescript_semantics",
    "typescript_archive",
    "typescript_verify_and_project",
    "worker_delivery",
];
#[derive(Clone, Copy, Default, Serialize)]
pub struct Counter {
    calls: u64,
    bytes: u64,
    samples: u64,
    measured_ns: u64,
    sampled_bytes: u64,
    sampling_stride: u64,
    measured_cpu_ns: u64,
    cpu_samples: u64,
    maximum_ns: u64,
}
type Counters = Arc<Mutex<Captured>>;
struct Captured {
    metrics: [Counter; NAMES.len()],
    checkpoints: Vec<serde_json::Value>,
}
tokio::task_local! { static CURRENT: Counters; }
std::thread_local! { static SYNC: std::cell::RefCell<Option<Counters>> = const { std::cell::RefCell::new(None) }; }

#[derive(Clone, Default)]
pub struct Capture(Option<Counters>);
impl Capture {
    /// Propagate the current task/CPU-thread diagnostics into bounded child workers.
    pub fn current() -> Self {
        Self(
            CURRENT
                .try_with(Clone::clone)
                .ok()
                .or_else(|| SYNC.with(|c| c.borrow().clone())),
        )
    }

    pub fn from_env() -> Self {
        if std::env::var_os("CODEANA_PERFORMANCE_TIMINGS_DIR").is_some() {
            Self::enabled()
        } else {
            Self::default()
        }
    }
    pub fn enabled() -> Self {
        Self(Some(Arc::new(Mutex::new(Captured {
            metrics: [Counter::default(); NAMES.len()],
            checkpoints: Vec::new(),
        }))))
    }
    pub fn is_enabled(&self) -> bool {
        self.0.is_some()
    }
    /// Import wall time measured inside a foreign runtime.
    pub fn record_wall_ns(&self, metric: Metric, elapsed_ns: u64) {
        if let Some(counters) = &self.0
            && let Ok(mut counters) = counters.lock()
        {
            let value = &mut counters.metrics[metric as usize];
            value.calls += 1;
            value.samples += 1;
            value.sampling_stride = 1;
            value.measured_ns = value.measured_ns.saturating_add(elapsed_ns);
            value.maximum_ns = value.maximum_ns.max(elapsed_ns);
        }
    }
    pub fn checkpoint(name: &'static str, counts: [usize; 2]) {
        let capture = Self::current();
        let time = capture.is_enabled().then(monotonic_ns).flatten();
        if let Some(time) = time {
            capture.record_checkpoint(name, time, counts);
        }
    }
    pub fn record_checkpoint(&self, name: &str, monotonic_ns: u64, counts: [usize; 2]) {
        if let Some(counters) = &self.0
            && let Ok(mut counters) = counters.lock()
            && counters.checkpoints.len() < 1024
        {
            counters.checkpoints.push(
                serde_json::json!({"name": name, "monotonic_ns": monotonic_ns, "counts": counts}),
            );
        }
    }
    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        match &self.0 {
            Some(c) => CURRENT.scope(c.clone(), future).await,
            None => future.await,
        }
    }
    pub fn sync<T>(&self, f: impl FnOnce() -> T) -> T {
        struct Restore(Option<Counters>);
        impl Drop for Restore {
            fn drop(&mut self) {
                SYNC.with(|c| *c.borrow_mut() = self.0.take());
            }
        }
        let _restore = Restore(SYNC.with(|c| c.replace(self.0.clone())));
        f()
    }
    pub fn snapshot(&self) -> Option<PerformanceSnapshot> {
        let counters = self.0.as_ref()?.lock().ok()?;
        Some(PerformanceSnapshot {
            schema_version: 1,
            sample_stride: 1024,
            metrics: NAMES
                .iter()
                .zip(counters.metrics.iter())
                .map(|(name, value)| ((*name).to_owned(), *value))
                .collect(),
            checkpoints: counters.checkpoints.clone(),
            scope: "task-local intervals; sampled timings and nested intervals must not be summed as phase totals",
        })
    }
}
#[derive(Serialize)]
pub struct PerformanceSnapshot {
    pub schema_version: u32,
    checkpoints: Vec<serde_json::Value>,
    pub sample_stride: u32,
    pub metrics: std::collections::BTreeMap<String, Counter>,
    pub scope: &'static str,
}
#[derive(Clone, serde::Serialize)]
pub struct PhaseTiming {
    pub phase: String,
    pub elapsed_ms: u128,
}
pub struct Timer {
    counter: Option<Counters>,
    metric: Metric,
    start: Option<Instant>,
    cpu_start: Option<u64>,
}
impl Timer {
    pub fn start(metric: Metric, bytes: u64, sampled: bool) -> Self {
        Self::start_interval(metric, bytes, sampled, true)
    }
    /// Async intervals can migrate between OS threads, so record wall time only.
    pub fn wall(metric: Metric) -> Self {
        Self::start_interval(metric, 0, false, false)
    }
    fn start_interval(metric: Metric, bytes: u64, sampled: bool, measure_cpu: bool) -> Self {
        let counter = CURRENT
            .try_with(Clone::clone)
            .ok()
            .or_else(|| SYNC.with(|c| c.borrow().clone()));
        let mut start = None;
        if let Some(c) = &counter
            && let Ok(mut counters) = c.lock()
        {
            let value = &mut counters.metrics[metric as usize];
            value.sampling_stride = if sampled { 1024 } else { 1 };
            let ordinal = value.calls;
            value.calls += 1;
            value.bytes += bytes;
            if !sampled || ordinal.is_multiple_of(1024) {
                value.samples += 1;
                value.sampled_bytes += bytes;
                start = Some(Instant::now());
            }
        }
        let cpu_start = if start.is_some()
            && measure_cpu
            && !matches!(metric, Metric::FrameReadWait | Metric::FrameWriteWait)
        {
            thread_cpu()
        } else {
            None
        };
        Self {
            counter: if start.is_some() { counter } else { None },
            metric,
            start,
            cpu_start,
        }
    }
}
impl Drop for Timer {
    fn drop(&mut self) {
        if let (Some(c), Some(start)) = (&self.counter, self.start) {
            let elapsed = start.elapsed().as_nanos() as u64;
            let cpu = self
                .cpu_start
                .and_then(|before| thread_cpu()?.checked_sub(before));
            let Ok(mut counters) = c.lock() else { return };
            let value = &mut counters.metrics[self.metric as usize];
            value.measured_ns += elapsed;
            value.maximum_ns = value.maximum_ns.max(elapsed);
            if let Some(cpu) = cpu {
                value.measured_cpu_ns += cpu;
                value.cpu_samples += 1;
            }
        }
    }
}
pub(crate) fn thread_cpu() -> Option<u64> {
    let mut value = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: successful clock_gettime initializes exactly one timespec. Only synchronous
    // intervals use this clock; async I/O may migrate between threads and stays wall-only.
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, value.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: clock_gettime succeeded and initialized the entire timespec above.
    let value = unsafe { value.assume_init() };
    if value.tv_sec < 0 || value.tv_nsec < 0 {
        return None;
    }
    Some(value.tv_sec as u64 * 1_000_000_000 + value.tv_nsec as u64)
}

pub fn measure<T>(metric: Metric, bytes: u64, sampled: bool, f: impl FnOnce() -> T) -> T {
    let _timer = Timer::start(metric, bytes, sampled);
    f()
}

pub struct Report {
    pub capture: Capture,
    output: Option<PathBuf>,
}
impl Report {
    pub fn worker(backend: codeana_model::AnalysisBackend, attempt: &str) -> Self {
        match crate::diagnostics::safe_id(attempt) {
            Some(attempt) => Self::new(&format!("worker-{}-{attempt}", backend.as_str())),
            None => Self {
                capture: Capture::default(),
                output: None,
            },
        }
    }
    pub fn new(name: &str) -> Self {
        Self {
            capture: Capture::from_env(),
            output: std::env::var_os("CODEANA_PERFORMANCE_TIMINGS_DIR").map(|root| {
                PathBuf::from(root).join(format!("{name}-{}.json", codeana_model::new_id("trace")))
            }),
        }
    }
}
impl Drop for Report {
    fn drop(&mut self) {
        if let Some(path) = &self.output {
            let result = (|| -> std::io::Result<()> {
                use std::io::Write;
                std::fs::create_dir_all(path.parent().unwrap())?;
                let bytes = serde_json::to_vec(&self.capture.snapshot())?;
                if bytes.len() > 8 << 20 {
                    return Err(std::io::Error::other("DIAGNOSTIC_BYTE_LIMIT"));
                }
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)?
                    .write_all(&bytes)
            })();
            if let Err(error) = result {
                eprintln!("PERFORMANCE_TIMINGS_WRITE_FAILED: {error}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poisoned_counters_drop_diagnostics_without_interrupting_work() {
        let capture = Capture::enabled();
        let counters = capture.0.clone().unwrap();
        capture.sync(|| {
            let timer = Timer::wall(Metric::RawRead);
            let broken = std::thread::spawn(move || {
                let _guard = counters.lock().unwrap();
                panic!("simulate interrupted diagnostics");
            });
            assert!(broken.join().is_err());
            drop(timer);
            capture.record_wall_ns(Metric::RawRead, 10);
            capture.record_checkpoint("discarded", 1, [1, 2]);
            assert_eq!(measure(Metric::RawRead, 1, false, || 42), 42);
            assert!(capture.snapshot().is_none());
        });
    }

    #[test]
    fn checkpoints_preserve_foreign_timestamps_and_bound_worker_reports() {
        let capture = Capture::enabled();
        let empty = serde_json::to_value(capture.snapshot().unwrap()).unwrap();
        assert_eq!(empty["checkpoints"], serde_json::json!([]));

        let local = Capture::enabled();
        local.sync(|| Capture::checkpoint("local", [1, 2]));
        let report = serde_json::to_value(local.snapshot().unwrap()).unwrap();
        assert_eq!(report["checkpoints"][0]["name"], "local");
        assert_eq!(
            report["checkpoints"][0]["counts"],
            serde_json::json!([1, 2])
        );

        let point = serde_json::json!({"name": "fixture", "monotonic_ns": 123, "counts": [2, 4]});
        for _ in 0..1025 {
            capture.record_checkpoint("fixture", 123, [2, 4]);
        }
        let report = serde_json::to_value(capture.snapshot().unwrap()).unwrap();
        assert_eq!(report["checkpoints"].as_array().unwrap().len(), 1024);
        assert_eq!(report["checkpoints"][0], point);
    }

    #[test]
    fn foreign_intervals_record_wall_time_without_cpu_samples() {
        let capture = Capture::enabled();
        capture.record_wall_ns(Metric::TypeScriptProgram, 13);
        capture.record_wall_ns(Metric::TypeScriptProgram, 17);
        capture.sync(|| drop(Timer::wall(Metric::WorkerDelivery)));
        let snapshot = capture.snapshot().unwrap();
        let program = snapshot.metrics["typescript_program"];
        assert_eq!((program.calls, program.measured_ns), (2, 30));
        assert_eq!(program.maximum_ns, 17);
        assert_eq!(program.cpu_samples, 0);
        assert_eq!(snapshot.metrics["worker_delivery"].cpu_samples, 0);
    }

    #[test]
    fn empty_attempt_cannot_name_a_worker_report() {
        let report = Report::worker(codeana_model::AnalysisBackend::Rust, "");
        report.capture.record_wall_ns(Metric::WorkerDelivery, 1);
        assert!(report.capture.snapshot().is_none());
        assert!(report.output.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn counters_follow_task_across_await_without_leaking_to_child() {
        let capture = Capture::enabled();
        capture
            .scope(async {
                for _ in 0..1025 {
                    measure(Metric::RawDecode, 7, true, || ());
                    tokio::task::yield_now().await;
                }
                tokio::spawn(async {
                    measure(Metric::RawDecode, 7, true, || ());
                })
                .await
                .unwrap();
            })
            .await;
        let value = serde_json::to_value(capture.snapshot()).unwrap();
        assert_eq!(value["metrics"]["raw_decode"]["calls"], 1025);
        assert_eq!(value["metrics"]["raw_decode"]["bytes"], 7175);
        assert_eq!(value["metrics"]["raw_decode"]["samples"], 2);
    }
    #[test]
    fn nested_sync_scope_restores_after_failure_and_disabled_scope_is_empty() {
        let outer = Capture::enabled();
        let inner = Capture::enabled();
        outer.sync(|| {
            let _ = std::panic::catch_unwind(|| {
                inner.sync(|| {
                    measure(Metric::RawRead, 11, false, || ());
                    panic!("fixture");
                })
            });
            measure(Metric::RawRead, 13, false, || ());
        });
        assert_eq!(
            serde_json::to_value(outer.snapshot()).unwrap()["metrics"]["raw_read"]["bytes"],
            13
        );
        assert_eq!(
            serde_json::to_value(inner.snapshot()).unwrap()["metrics"]["raw_read"]["bytes"],
            11
        );
        assert!(Capture::default().snapshot().is_none());
    }
}
