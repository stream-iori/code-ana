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
        let stderr = String::from_utf8_lossy(&reply.stderr);
        assert!(
            stderr.contains("DEDICATED_FD_REQUIRED"),
            "fd={fd} status={} stderr={stderr:?}",
            reply.status
        );
        assert!(reply.stdout.is_empty());
    }
}
