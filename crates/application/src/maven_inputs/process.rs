use super::{
    AsRawFd, Child, Command, CommandExt, MAX_LOG, MavenFailure, Read, Stdio, VecDeque, Write,
    thread,
};
use anyhow::{Context, Result, bail, ensure};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn nonblocking(pipe: &impl AsRawFd, code: codeana_model::ErrorCode) -> Result<()> {
    let fd = pipe.as_raw_fd();
    // SAFETY: the pipe stays open for both calls. F_GETFL has no third argument
    // and F_SETFL takes the integer flags returned by the first call.
    let updated = unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        flags >= 0 && libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) >= 0
    };
    ensure!(
        updated,
        codeana_model::DomainError::new(code, std::io::Error::last_os_error().to_string())
    );
    Ok(())
}

struct Logs {
    tail: Mutex<VecDeque<u8>>,
    total: AtomicUsize,
    ready: AtomicBool,
    classpath_ready: AtomicUsize,
    dependency_failed: AtomicUsize,
    protocol_error: AtomicBool,
    complete: AtomicBool,
    closed: AtomicBool,
}
impl Logs {
    fn drain(
        self: Arc<Self>,
        mut stream: impl Read + AsRawFd + Send + 'static,
        nonce: String,
    ) -> Result<thread::JoinHandle<()>> {
        nonblocking(&stream, codeana_model::ErrorCode::MavenLogPipe)?;
        Ok(thread::spawn(move || {
            let mut buffer = [0; 4096];
            let mut pending = Vec::new();
            while !self.closed.load(Ordering::Acquire) {
                let n = match stream.read(&mut buffer) {
                    Ok(n) => n,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(_) => break,
                };
                if n == 0 {
                    break;
                }
                self.total.fetch_add(n, Ordering::Relaxed);
                if let Ok(mut tail) = self.tail.lock() {
                    tail.extend(&buffer[..n]);
                    while tail.len() > 8192 {
                        tail.pop_front();
                    }
                }
                pending.extend(&buffer[..n]);
                if pending.len() > 65536 {
                    pending.drain(..pending.len() - 65536);
                }
                while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                    let line: Vec<_> = pending.drain(..=end).collect();
                    let s = String::from_utf8_lossy(&line);
                    let s = s.trim();
                    if s == format!("CODEANA_MAVEN_INPUTS_READY:{nonce}")
                        && self.ready.swap(true, Ordering::AcqRel)
                    {
                        self.protocol_error.store(true, Ordering::Release);
                    }
                    for (name, failed) in [("CLASSPATH_READY", false), ("DEPENDENCY_FAILED", true)]
                    {
                        if let Some(suffix) =
                            s.strip_prefix(&format!("CODEANA_MAVEN_{name}:{nonce}:"))
                        {
                            let round = suffix.parse::<usize>().ok().filter(|r| *r <= 256);
                            let valid = if let Some(round) = round {
                                if failed {
                                    self.classpath_ready.load(Ordering::Acquire) == round
                                        && self
                                            .dependency_failed
                                            .compare_exchange(
                                                0,
                                                round + 1,
                                                Ordering::AcqRel,
                                                Ordering::Acquire,
                                            )
                                            .is_ok()
                                } else {
                                    self.dependency_failed.load(Ordering::Acquire) == 0
                                        && self
                                            .classpath_ready
                                            .compare_exchange(
                                                round,
                                                round + 1,
                                                Ordering::AcqRel,
                                                Ordering::Acquire,
                                            )
                                            .is_ok()
                                }
                            } else {
                                false
                            };
                            if !valid {
                                self.protocol_error.store(true, Ordering::Release);
                            }
                        }
                    }
                    if s.contains("CODEANA_MAVEN_INPUTS_COMPLETE") {
                        self.complete.store(true, Ordering::Release);
                    }
                }
            }
        }))
    }
    fn text(&self) -> String {
        self.tail
            .lock()
            .map(|b| String::from_utf8_lossy(&b.iter().copied().collect::<Vec<_>>()).into_owned())
            .unwrap_or_default()
    }
}
pub(super) struct Session {
    pub(super) child: Child,
    logs: Arc<Logs>,
    pub(super) readers: Vec<thread::JoinHandle<()>>,
    pub(super) deadline: Instant,
}
impl Session {
    pub(super) fn selection(&mut self, bytes: &[u8], cancel: &AtomicBool) -> Result<()> {
        let mut input = self
            .child
            .stdin
            .take()
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::MavenStdin,
                "",
            ))?;
        nonblocking(&input, codeana_model::ErrorCode::MavenSelectionPipe)?;
        let mut written = 0;
        while written < bytes.len() {
            self.check(cancel)?;
            match input.write(&bytes[written..]) {
                Ok(0) => bail!(codeana_model::DomainError::new(
                    codeana_model::ErrorCode::MavenSelectionPipeClosed,
                    ""
                )),
                Ok(count) => written += count,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(25))
                }
                Err(error) => return Err(error.into()),
            }
        }
        self.child.stdin = Some(input);
        Ok(())
    }
    pub(super) fn start(command: &mut Command, nonce: &str, timeout: u64) -> Result<Self> {
        let child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()?;
        let logs = Arc::new(Logs {
            tail: Mutex::new(VecDeque::new()),
            total: AtomicUsize::new(0),
            ready: AtomicBool::new(false),
            classpath_ready: AtomicUsize::new(0),
            dependency_failed: AtomicUsize::new(0),
            protocol_error: AtomicBool::new(false),
            complete: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        });
        let mut session = Self {
            child,
            logs,
            readers: Vec::new(),
            deadline: Instant::now() + Duration::from_secs(timeout),
        };
        session.readers.push(
            session.logs.clone().drain(
                session
                    .child
                    .stdout
                    .take()
                    .context(codeana_model::DomainError::new(
                        codeana_model::ErrorCode::MavenStdout,
                        "",
                    ))?,
                nonce.into(),
            )?,
        );
        session.readers.push(
            session.logs.clone().drain(
                session
                    .child
                    .stderr
                    .take()
                    .context(codeana_model::DomainError::new(
                        codeana_model::ErrorCode::MavenStderr,
                        "",
                    ))?,
                nonce.into(),
            )?,
        );
        Ok(session)
    }
    pub(super) fn check(&self, cancel: &AtomicBool) -> Result<()> {
        ensure!(
            !self.logs.protocol_error.load(Ordering::Acquire),
            "MAVEN_RESPONSE_SEQUENCE"
        );
        ensure!(
            !cancel.load(Ordering::Acquire),
            codeana_model::DomainError::new(codeana_model::ErrorCode::MavenInputsCancelled, "")
        );
        ensure!(
            self.logs.total.load(Ordering::Relaxed) <= MAX_LOG,
            codeana_model::DomainError::new(codeana_model::ErrorCode::MavenLogBudget, "")
        );
        ensure!(
            Instant::now() < self.deadline,
            codeana_model::DomainError::new(codeana_model::ErrorCode::MavenInputsTimeout, "")
        );
        Ok(())
    }
    pub(super) fn ready(&mut self, cancel: &AtomicBool) -> Result<()> {
        loop {
            self.check(cancel)?;
            if self.logs.ready.load(Ordering::Acquire) {
                return Ok(());
            }
            if let Some(status) = self.child.try_wait()? {
                self.join();
                self.check(cancel)?;
                if self.logs.ready.load(Ordering::Acquire) {
                    return Ok(());
                }
                bail!(MavenFailure::Exited {
                    status,
                    log: self.logs.text()
                });
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
    pub(super) fn classpath_ready(&mut self, round: usize, cancel: &AtomicBool) -> Result<bool> {
        loop {
            self.check(cancel)?;
            if self.logs.classpath_ready.load(Ordering::Acquire) > round {
                return Ok(true);
            }
            if self.logs.dependency_failed.load(Ordering::Acquire) == round + 1 {
                return Ok(false);
            }
            if let Some(status) = self.child.try_wait()? {
                self.join();
                self.check(cancel)?;
                // The process can exit before a reader observes its final marker.
                if self.logs.classpath_ready.load(Ordering::Acquire) > round {
                    return Ok(true);
                }
                if self.logs.dependency_failed.load(Ordering::Acquire) == round + 1 {
                    return Ok(false);
                }
                bail!(MavenFailure::Exited {
                    status,
                    log: self.logs.text()
                });
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
    pub(super) fn finish(&mut self, cancel: &AtomicBool) -> Result<()> {
        loop {
            self.check(cancel)?;
            if let Some(status) = self.child.try_wait()? {
                self.join();
                self.check(cancel)?;
                ensure!(
                    !self.logs.closed.load(Ordering::Acquire),
                    "MAVEN_CLEANUP_INCOMPLETE"
                );
                ensure!(
                    status.code() == Some(1) && self.logs.complete.load(Ordering::Acquire),
                    MavenFailure::Exited {
                        status,
                        log: self.logs.text()
                    }
                );
                return Ok(());
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
    pub(super) fn join(&mut self) {
        let until = Instant::now() + Duration::from_secs(2);
        while self.readers.iter().any(|r| !r.is_finished()) && Instant::now() < until {
            thread::sleep(Duration::from_millis(10));
        }
        if self.readers.iter().any(|r| !r.is_finished()) {
            // A descendant may still hold a log FD after Maven exits. Reap the owned group.
            // SAFETY: the negative child PID addresses the Maven process group. Only integer
            // arguments cross the ABI.
            unsafe {
                libc::kill(-(self.child.id() as i32), libc::SIGKILL);
            }
            // An escaped descendant can retain a pipe outside the owned group. Reader shutdown
            // must still finish within the export deadline instead of blocking on inherited FDs.
            self.logs.closed.store(true, Ordering::Release);
        }
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            // SAFETY: the unreaped Maven leader owns this process group and SIGTERM is a valid
            // signal.
            unsafe {
                libc::kill(-(self.child.id() as i32), libc::SIGTERM);
            }
            let until = Instant::now() + Duration::from_secs(2);
            while Instant::now() < until && self.child.try_wait().ok().flatten().is_none() {
                thread::sleep(Duration::from_millis(25));
            }
            if self.child.try_wait().ok().flatten().is_none() {
                // SAFETY: the leader is still unreaped. SIGKILL addresses the same group before
                // wait releases its PID.
                unsafe {
                    libc::kill(-(self.child.id() as i32), libc::SIGKILL);
                }
                let _ = self.child.wait();
            }
        }
        self.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maven_inputs::permits_files_only;

    #[test]
    fn early_exit_retains_status_and_log_at_each_protocol_boundary() -> Result<()> {
        let cancel = AtomicBool::new(false);
        for after_metadata in [false, true] {
            let mut child = Command::new("python3");
            child.args([
                "-c",
                r#"
import sys
if sys.argv[1] == 'true':
    print('CODEANA_MAVEN_INPUTS_READY:nonce', flush=True)
print('worker stopped before the next marker', file=sys.stderr)
sys.exit(12)
"#,
                &after_metadata.to_string(),
            ]);
            let mut session = Session::start(&mut child, "nonce", 5)?;
            let error = if after_metadata {
                session.ready(&cancel)?;
                session.classpath_ready(0, &cancel).unwrap_err()
            } else {
                session.ready(&cancel).unwrap_err()
            };
            let Some(MavenFailure::Exited { status, log }) = error.downcast_ref() else {
                panic!("unexpected error: {error:#}");
            };
            assert_eq!(status.code(), Some(12));
            assert!(log.contains("worker stopped before the next marker"));
            assert!(permits_files_only(&error));
        }
        Ok(())
    }

    #[test]
    fn selection_with_a_blocked_pipe_stops_at_the_deadline() -> Result<()> {
        let mut child = Command::new("python3");
        child.args(["-c", "import time; time.sleep(30)"]);
        let mut session = Session::start(&mut child, "nonce", 5)?;
        session.deadline = Instant::now() + Duration::from_millis(150);
        let error = session
            .selection(&vec![b'x'; 2 * 1024 * 1024], &AtomicBool::new(false))
            .unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<codeana_model::DomainError>()
                .unwrap()
                .code,
            codeana_model::ErrorCode::MavenInputsTimeout
        );
        assert!(!permits_files_only(&error));
        Ok(())
    }
}
