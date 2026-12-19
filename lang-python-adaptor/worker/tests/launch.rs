//! Validate argument handling in the worker process before it adopts any descriptor.
use std::process::Command;

#[test]
fn standard_streams_cannot_be_adopted_as_worker_sockets() {
    for fd in ["0", "1", "2"] {
        let reply = Command::new(env!("CARGO_BIN_EXE_codeana-python-worker"))
            .args(["--fd", fd, "--diagnostics-fd", fd])
            .output()
            .unwrap();
        assert!(!reply.status.success());
        assert!(String::from_utf8_lossy(&reply.stderr).contains("DEDICATED_FD_REQUIRED"));
        assert!(reply.stdout.is_empty());
    }
}
