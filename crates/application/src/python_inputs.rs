//! Python worker input construction shared by ordinary and prepared entry points.
use super::{hash, python};
use anyhow::{Context, Result, ensure};
use codeana_config::Capture;
use codeana_contracts::worker::PythonConfig;
use codeana_model::AnalysisBackend;
use std::path::Path;

pub(super) fn prepare_inputs(capture: &Capture, scratch: &Path) -> Result<PythonConfig> {
    let selected = capture.backend_capture(AnalysisBackend::Python)?;
    let capture = &selected;
    let inputs = capture
        .effective
        .python_inputs()
        .cloned()
        .context("PYTHON_INPUTS_REQUIRED")?;
    let mut files = Vec::new();
    for root in &inputs.roots {
        for file in &root.files {
            let source = codeana_config::python_inputs::source_path(root, &file.path);
            let blob = capture
                .blobs
                .get(&file.sha256)
                .context("PYTHON_CAPTURE_MISSING")?;
            files.push(python::FrozenFile {
                root: root.id.clone(),
                relative: file.path.clone(),
                source,
                input: blob.as_ref().to_path_buf(),
                sha256: file.sha256.clone(),
                bytes: file.bytes,
            });
        }
    }
    let config = python::AnalysisConfig {
        inputs,
        files,
        excluded: capture
            .manifest
            .files
            .iter()
            .filter(|s| s.language == "python" && s.auxiliary)
            .map(|s| (s.path.clone(), s.world.clone()))
            .collect(),
        scratch: scratch.into(),
    };
    let input = scratch.join("inputs.json");
    let bytes = serde_json::to_vec(&config)?;
    ensure!(bytes.len() <= 32 << 20, "PYTHON_INPUT_BUDGET");
    let descriptor = PythonConfig {
        input: input.to_str().context("INPUT_PATH_UTF8")?.into(),
        sha256: hash(&bytes),
        bytes: bytes.len() as u64,
    };
    std::fs::write(input, bytes)?;
    Ok(descriptor)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use codeana_model::hash_file;
    use std::collections::BTreeMap;

    pub(crate) fn capture() -> (tempfile::TempDir, Capture) {
        let project = tempfile::tempdir().unwrap();
        let root = project.path().canonicalize().unwrap();
        std::fs::create_dir(root.join(".code-ana")).unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        let source = b"def stock():\n    return 1\n";
        std::fs::write(root.join("src/api.py"), source).unwrap();
        let inputs = python::Inputs {
            schema_version: python::INPUT_SCHEMA,
            roots: vec![python::InputRoot {
                id: "app".into(),
                path: "src".into(),
                publish: true,
                module: None,
                files: vec![python::InputFile {
                    path: "api.py".into(),
                    sha256: hash(source),
                    bytes: source.len() as u64,
                }],
            }],
            contexts: vec![python::Context {
                id: "main".into(),
                module: "app".into(),
                scope: "MAIN".into(),
                python_version: "3.12".into(),
                platform: "darwin".into(),
                roots: vec!["app".into()],
                publish_roots: None,
                gaps: vec![],
            }],
            controls: vec![],
            metadata: None,
            module_metadata: BTreeMap::new(),
        };
        std::fs::write(
            root.join(".code-ana/python-inputs.json"),
            serde_json::to_vec(&inputs).unwrap(),
        )
        .unwrap();
        std::fs::write(root.join(".code-ana/config.toml"),
            "schema_version=1\nkind=\"project\"\n[languages.python]\nenabled=true\n[languages.python.discovery]\ninputs_manifest=\".code-ana/python-inputs.json\"\n").unwrap();
        let capture = codeana_config::capture(&root, &Default::default()).unwrap();
        (project, capture)
    }

    #[test]
    fn prepares_frozen_inputs() {
        let (_project, capture) = capture();
        let scratch = tempfile::tempdir().unwrap();
        let descriptor = prepare_inputs(&capture, scratch.path()).unwrap();
        let bytes = std::fs::read(&descriptor.input).unwrap();
        assert_eq!(hash(&bytes), descriptor.sha256);
        let config: python::AnalysisConfig = serde_json::from_slice(&bytes).unwrap();
        for file in config.files {
            assert_eq!(hash_file(&file.input).unwrap(), file.sha256);
        }
    }

    #[test]
    fn rejects_missing_captured_sources() {
        let (_project, mut capture) = capture();
        capture = capture.backend_capture(AnalysisBackend::Python).unwrap();
        capture.blobs.clear();
        let scratch = tempfile::tempdir().unwrap();
        let error = prepare_inputs(&capture, scratch.path()).err().unwrap();
        assert!(error.to_string().contains("PYTHON_CAPTURE_MISSING"));
        assert!(!scratch.path().join("inputs.json").exists());
    }
}
