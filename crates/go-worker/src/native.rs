//! One loaded Go runtime per worker. A cgo handle stays alive through concurrent cancellation.
use anyhow::{Result, ensure};
use libloading::Library;
use std::{ffi::CString, mem::ManuallyDrop, path::Path, sync::Arc};
type Analyze = unsafe extern "C" fn(usize, *const u8, i32, *const i8, *mut u8, i32) -> i32;
type Control = unsafe extern "C" fn(usize);
pub struct Native {
    start: unsafe extern "C" fn(u64) -> usize,
    cancel: Control,
    release: Control,
    analyze: Analyze,
    _library: ManuallyDrop<Library>,
}
pub struct Task {
    native: Arc<Native>,
    handle: usize,
}
impl Drop for Task {
    fn drop(&mut self) {
        // SAFETY: Release the handle only once the caller and the cancel path have both stopped.
        unsafe { (self.native.release)(self.handle) }
    }
}
impl Native {
    pub fn load(sdk: &Path) -> Result<Arc<Self>> {
        // SAFETY: the caller checked the SDK hashes, ABI, platform and protocol.
        unsafe {
            // Keep the Go runtime mapped until process exit, including on ABI errors.
            // Background Go threads can outlive the last cgo handle.
            let library = ManuallyDrop::new(Library::new(sdk.join("libcodeana_go.dylib"))?);
            let abi = library.get::<unsafe extern "C" fn() -> u32>(b"CodeanaGoABI")?;
            ensure!(abi() == codeana_model::go::ABI, "GO_ABI");
            Ok(Arc::new(Self {
                start: *library.get(b"CodeanaGoStart")?,
                cancel: *library.get(b"CodeanaGoCancel")?,
                release: *library.get(b"CodeanaGoRelease")?,
                analyze: *library.get(b"CodeanaGoAnalyze")?,
                _library: library,
            }))
        }
    }
    pub fn start(self: &Arc<Self>, ms: u64) -> Arc<Task> {
        let ms = if ms == 0 {
            codeana_model::MAX_TASK_DEADLINE_SECONDS * 1000
        } else {
            ms
        };
        Arc::new(Task {
            native: self.clone(),
            // SAFETY: start is from the pinned Go library. The task retains the library and owns
            // the new handle.
            handle: unsafe { (self.start)(ms) },
        })
    }
}
impl Task {
    pub fn cancel(&self) {
        // SAFETY: Go context cancellation is idempotent and safe during Analyze.
        unsafe { (self.native.cancel)(self.handle) }
    }
    pub fn analyze(&self, config: &[u8], file: &Path) -> Result<String> {
        let name = CString::new(file.as_os_str().as_encoded_bytes())?;
        let mut output = [0u8; 4096];
        // SAFETY: the Go entry point copies the input and never retains caller buffers.
        let n = unsafe {
            (self.native.analyze)(
                self.handle,
                config.as_ptr(),
                config.len().try_into()?,
                name.as_ptr(),
                output.as_mut_ptr(),
                output.len() as i32,
            )
        };
        ensure!(n > 0 && n as usize <= output.len(), "GO_NATIVE_FAILURE");
        let msg = String::from_utf8_lossy(&output[..n as usize]);
        ensure!(!msg.starts_with("error "), "GO_ANALYSIS: {msg}");
        Ok(msg.into_owned())
    }
}

impl Native {
    pub fn declarations(
        &self,
        request: codeana_contracts::worker::ExtractDeclarations,
    ) -> Result<Vec<codeana_contracts::worker::DeclarationResult>> {
        use codeana_worker_runtime::declarations;
        // SAFETY: SDK identity is checked before loading. The library remains
        // mapped on the worker's owner thread for the entire synchronous batch.
        let parse = unsafe {
            *self
                ._library
                .get::<declarations::ParseSource>(b"CodeanaGoDeclarations")?
        };
        declarations::parse(
            request,
            "go/parser",
            codeana_model::AnalysisBackend::Go,
            |file, version| {
                ensure!(version == "1.26.2", "unsupported_version");
                // SAFETY: the SDK retains no pointers and writes only the returned prefix.
                let bytes = unsafe { declarations::native_bytes(parse, file)? };
                Ok(serde_json::from_slice(&bytes)?)
            },
        )
    }
}
