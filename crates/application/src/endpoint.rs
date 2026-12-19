//! Daemon endpoint metadata and local process identity.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Serialize, Deserialize)]
pub struct Endpoint {
    pub address: String,
    pub token: String,
    pub generation: String,
    pub mock: bool,
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub process_started: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<DaemonBuild>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DaemonBuild {
    pub executable: PathBuf,
    pub commit: String,
    pub profile: String,
}

/// Private local-process identity used only for confirming management effects.
/// A zombie has exited even when another parent has not reaped it yet.
pub fn process_identity(pid: u32) -> Result<Option<(String, bool)>> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "lstart=", "-o", "stat="])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()?;
    if !output.status.success() {
        ensure!(
            output.stderr.is_empty(),
            "PROCESS_STATE_UNAVAILABLE: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(None);
    }
    let text = std::str::from_utf8(&output.stdout)?;
    let fields: Vec<_> = text.split_whitespace().collect();
    ensure!(
        fields.len() >= 6,
        "PROCESS_STATE_UNAVAILABLE: invalid ps response"
    );
    Ok(Some((fields[..5].join(" "), fields[5].starts_with('Z'))))
}
