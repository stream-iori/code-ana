//! Explicit JVM host. Shares GRA1 validation/publication with the native backend.
use anyhow::{Context, Result, ensure};

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

pub fn verify_bundle(runner: &Path) -> Result<PathBuf> {
    let root = runner
        .parent()
        .context(codeana_model::DomainError::new(
            codeana_model::ErrorCode::JvmBundlePath,
            "",
        ))?
        .canonicalize()?;
    let manifest: codeana_contracts::bundle::BundleManifest =
        codeana_contracts::bundle::BundleManifest::parse(&std::fs::read(
            root.join("manifest.json"),
        )?)?;
    codeana_contracts::java::sdk::validate_identity(&manifest, "jvm").context(
        codeana_model::DomainError::new(codeana_model::ErrorCode::JvmBundleVersionMismatch, ""),
    )?;
    let files = &manifest.files;
    ensure!(
        manifest.platform_matches(),
        codeana_model::DomainError::new(codeana_model::ErrorCode::JvmBundlePlatformMismatch, "")
    );
    ensure!(
        files.contains_key("runner.jar")
            && codeana_contracts::java::sdk::compiler_bridges_present(files)
            && files.contains_key("maven-input-worker.jar"),
        codeana_model::DomainError::new(codeana_model::ErrorCode::JvmBundleFilesRequired, "")
    );
    ensure!(
        runner.canonicalize()? == root.join("runner.jar"),
        codeana_model::DomainError::new(codeana_model::ErrorCode::JvmRunnerIdentity, "")
    );
    for (name, expected) in files {
        ensure!(
            codeana_model::safe_path(name),
            codeana_model::DomainError::new(codeana_model::ErrorCode::JvmBundleUnsafePath, "")
        );
        let path = root.join(name);
        ensure!(
            !std::fs::symlink_metadata(&path)?.file_type().is_symlink()
                && path.canonicalize()?.starts_with(&root),
            codeana_model::DomainError::new(codeana_model::ErrorCode::JvmBundleUnsafePath, "")
        );
        ensure!(
            codeana_model::hash_file(&path)? == expected.as_str(),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::JvmBundleHashMismatch,
                name.to_string()
            )
        );
    }
    Ok(root.join("compiler-bridge.jar"))
}

pub struct Jvm {
    runner: PathBuf,
    heap: u64,
    child: RefCell<Option<Child>>,
    task: Option<tempfile::TempDir>,
}
impl Jvm {
    pub fn load(runner: &Path, heap: u64) -> Result<Self> {
        verify_bundle(runner)?;
        ensure!(
            (8 << 20..=2_u64 << 30).contains(&heap) && heap.is_multiple_of(1 << 20),
            codeana_model::DomainError::new(codeana_model::ErrorCode::JvmHeapRange, "")
        );
        Ok(Self {
            runner: runner.canonicalize()?,
            heap,
            child: RefCell::new(None),
            task: None,
        })
    }
    pub fn heap_bytes(&self) -> Result<u64> {
        Ok(self.heap)
    }
    pub fn start(&mut self, request: &[u8]) -> Result<()> {
        ensure!(
            self.task.is_none() && request.len() <= codeana_model::MAX_RESULT,
            codeana_model::DomainError::new(codeana_model::ErrorCode::JvmTaskState, "")
        );
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Request {
            Declarations(crate::declarations::Request),
            Index(Box<crate::engine_request::EngineRequest>),
        }
        let mut value = match serde_json::from_slice(request)? {
            Request::Index(value) => value,
            Request::Declarations(value) => {
                let task = tempfile::Builder::new()
                    .prefix("jvm-host-")
                    .tempdir_in(value.scratch)?;
                return self.spawn(task, request);
            }
        };
        let scratch = value.scratch.clone();
        let task = tempfile::Builder::new()
            .prefix("jvm-host-")
            .tempdir_in(&scratch)?;
        let task_scratch = task.path().join("scratch");
        std::fs::create_dir(&task_scratch)?;
        if let codeana_model::BaselineInput::File(file) = &mut value.baseline_summary {
            let source = file.path.canonicalize()?;
            ensure!(
                source.starts_with(scratch.canonicalize()?),
                codeana_model::DomainError::new(codeana_model::ErrorCode::GraphBaselinePath, "")
            );
            let destination = task_scratch.join("baseline-summary.json");
            std::fs::copy(source, &destination)?;
            file.path = destination;
        }
        value.scratch = task_scratch;
        self.spawn(task, &serde_json::to_vec(&value)?)
    }
    fn spawn(&mut self, task: tempfile::TempDir, bytes: &[u8]) -> Result<()> {
        std::fs::write(task.path().join("request.json"), bytes)?;
        let java_home = codeana_contracts::java::jvm_host_home()?;
        let child = Command::new(java_home.join("bin/java"))
            .arg(format!("-Xmx{}m", self.heap / (1 << 20)))
            .arg("-jar")
            .arg(&self.runner)
            .arg(task.path().join("request.json"))
            .arg(task.path().join("result.json"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()?;
        *self.child.borrow_mut() = Some(child);
        self.task = Some(task);
        Ok(())
    }
    pub fn poll(&self) -> Result<crate::state::RunState> {
        let mut child = self.child.borrow_mut();
        Ok(
            match child
                .as_mut()
                .context(codeana_model::DomainError::new(
                    codeana_model::ErrorCode::JvmTaskRequired,
                    "",
                ))?
                .try_wait()?
            {
                None => crate::state::RunState::Running,
                Some(status) if status.success() => crate::state::RunState::Complete,
                Some(_) => crate::state::RunState::Failed,
            },
        )
    }
    pub fn cancel(&self) -> Result<()> {
        // Cooperatively interrupt the shared analysis session; let its finally blocks reap javac.
        if let Some(task) = &self.task {
            std::fs::write(task.path().join("cancel"), [])?;
        }
        Ok(())
    }
    pub fn result_file_with_limit(
        &self,
        max: u64,
        directory: Option<&Path>,
    ) -> Result<tempfile::NamedTempFile> {
        let result = self
            .task
            .as_ref()
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::JvmTaskRequired,
                "",
            ))?
            .path()
            .join("result.json");
        ensure!(
            std::fs::metadata(&result)
                .with_context(|| format!("JVM_RESULT_MISSING: {}", result.display()))?
                .len()
                <= max,
            codeana_model::DomainError::new(codeana_model::ErrorCode::JvmResultBudget, "")
        );
        let output = match directory {
            Some(path) => tempfile::NamedTempFile::new_in(path)
                .with_context(|| format!("JVM_DESCRIPTOR_DIRECTORY: {}", path.display()))?,
            None => tempfile::NamedTempFile::new()?,
        };
        std::fs::copy(&result, output.path()).with_context(|| {
            format!(
                "JVM_RESULT_COPY: {} -> {}",
                result.display(),
                output.path().display()
            )
        })?;
        if std::env::var_os("CODEANA_PERFORMANCE_TIMINGS_DIR").is_some() {
            let scratch = self
                .task
                .as_ref()
                .context(codeana_model::DomainError::new(
                    codeana_model::ErrorCode::JvmTaskRequired,
                    "",
                ))?
                .path()
                .join("scratch");
            if let Some(directory) = directory {
                for (name, limit) in [
                    ("native-timings.json", 8 << 20),
                    ("allocations.jfr", 256 << 20),
                ] {
                    let telemetry = scratch.join(name);
                    if telemetry.metadata().is_ok_and(|m| m.len() <= limit)
                        && let Err(error) = std::fs::copy(telemetry, directory.join(name))
                    {
                        eprintln!("PERFORMANCE_TIMINGS_WRITE_FAILED: {error}");
                    }
                }
            }
        }
        Ok(output)
    }
    pub fn result(&self) -> Result<Vec<u8>> {
        Ok(std::fs::read(
            self.result_file_with_limit(codeana_model::MAX_RESULT as u64, None)?
                .path(),
        )?)
    }
    pub fn ack(&self) -> Result<()> {
        ensure!(
            self.poll()? == crate::state::RunState::Complete,
            codeana_model::DomainError::new(codeana_model::ErrorCode::JvmAckState, "")
        );
        Ok(())
    }
    pub fn finish(&mut self) -> Result<()> {
        if let Some(mut child) = self.child.borrow_mut().take()
            && child.try_wait()?.is_none()
        {
            self.cancel()?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while child.try_wait()?.is_none() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            self.cancel_child(&mut child);
        }
        self.task.take();
        Ok(())
    }
    fn cancel_child(&self, child: &mut Child) {
        let _ = child.kill();
        let _ = child.wait();
    }
}
impl Drop for Jvm {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarations_require_private_scratch_before_launch() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let missing = parent.path().join("absent");
        let request = serde_json::to_vec(&serde_json::json!({
            "operation":"declarations", "version":codeana_model::JAVA_ANALYSIS_VERSION,
            "scratch":missing,"release":17,"bridge":"compiler-bridge17.jar",
            "java_home":parent.path(),"timeout_ms":1000,
            "files":[{"id":17,"language":"java","path":"A.java","text":"class A {}"}]
        }))?;
        let mut jvm = Jvm {
            runner: parent.path().join("unused.jar"),
            heap: 256 << 20,
            child: RefCell::new(None),
            task: None,
        };
        let failure = jvm.start(&request).unwrap_err();
        assert_eq!(
            failure.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );
        assert!(jvm.task.is_none() && jvm.child.borrow().is_none());
        assert!(!missing.exists());
        Ok(())
    }
}
