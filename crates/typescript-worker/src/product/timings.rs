//! Read the Go engine's optional wall-clock counters from its private task directory.
use anyhow::{Result, ensure};
use codeana_contracts::performance::{Capture, Metric};
use std::{io::Read, path::Path};

const FILE_NAME: &str = "typescript-timings.json";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeTimings {
    program_ns: Option<u64>,
    semantics_ns: Option<u64>,
    archive_ns: Option<u64>,
    #[serde(default)]
    checkpoints: Vec<serde_json::Value>,
}

pub(super) fn collect(capture: &Capture, scratch: &Path) {
    if capture.is_enabled()
        && let Err(error) = read(capture, scratch)
    {
        eprintln!("CODEANA_TYPESCRIPT_TIMINGS_UNAVAILABLE: {error}");
    }
}

fn read(capture: &Capture, scratch: &Path) -> Result<()> {
    const LIMIT: usize = 4096;
    let file = codeana_graph_io::reader::open_owned_file(scratch, &scratch.join(FILE_NAME))?;
    let mut bytes = Vec::new();
    file.take((LIMIT + 1) as u64).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LIMIT, "TYPESCRIPT_TIMINGS_LENGTH");
    let timings: NativeTimings = serde_json::from_slice(&bytes)?;
    for (metric, elapsed) in [
        (Metric::TypeScriptProgram, timings.program_ns),
        (Metric::TypeScriptSemantics, timings.semantics_ns),
        (Metric::TypeScriptArchive, timings.archive_ns),
    ] {
        if let Some(elapsed) = elapsed {
            capture.record_wall_ns(metric, elapsed);
        }
    }
    for (name, time, counts) in timings.checkpoints.iter().filter_map(checkpoint) {
        capture.record_checkpoint(name, time, counts);
    }
    Ok(())
}

fn checkpoint(point: &serde_json::Value) -> Option<(&str, u64, [usize; 2])> {
    let supported = [
        "typescript_go_program_start",
        "typescript_go_semantics_start",
        "typescript_go_archive_start",
        "typescript_go_archive_end",
    ];
    let name = point["name"]
        .as_str()
        .filter(|name| supported.contains(name))?;
    let time = point["monotonic_ns"].as_u64()?;
    let counts = serde_json::from_value(point["counts"].clone()).ok()?;
    Some((name, time, counts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_native_timings_accept_partial_reports_and_reject_bad_data() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let path = scratch.path().join(FILE_NAME);
        let enabled = Capture::enabled();
        std::fs::write(&path, br#"{"program_ns":17,"semantics_ns":5}"#)?;
        collect(&Capture::default(), scratch.path());
        collect(&enabled, scratch.path());

        std::fs::write(
            &path,
            br#"{"checkpoints":[
            {"name":"typescript_go_archive_start","monotonic_ns":42,"counts":[5,12]},
            {"name":"untrusted","monotonic_ns":43,"counts":[0,0]},
            {"name":"typescript_go_semantics_start","counts":[0,0]},
            {"name":"typescript_go_archive_end","monotonic_ns":44,"counts":[0]}
        ]}"#,
        )?;
        read(&enabled, scratch.path())?;

        std::fs::write(&path, br#"{"program_ns":1,"semantics_ns":-1}"#)?;
        collect(&enabled, scratch.path());
        std::fs::write(&path, vec![b' '; 4097])?;
        assert!(read(&enabled, scratch.path()).is_err());
        std::fs::remove_file(path)?;
        collect(&enabled, scratch.path());

        let snapshot = serde_json::to_value(enabled.snapshot())?;
        let metrics = &snapshot["metrics"];
        assert_eq!(metrics["typescript_program"]["measured_ns"], 17);
        assert_eq!(metrics["typescript_semantics"]["measured_ns"], 5);
        assert_eq!(metrics["typescript_archive"]["calls"], 0);
        assert_eq!(
            snapshot["checkpoints"],
            serde_json::json!([
                {"name":"typescript_go_archive_start", "monotonic_ns":42, "counts":[5,12]}
            ])
        );
        Ok(())
    }
}
