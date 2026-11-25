use codeana_model::{hash, python::*};

pub fn config(temp: &tempfile::TempDir, entries: &[(&str, &str)]) -> AnalysisConfig {
    let mut root = InputRoot {
        module: None,
        id: "app".into(),
        path: ".".into(),
        publish: true,
        files: vec![],
    };
    let mut files = Vec::new();
    for (index, (path, source)) in entries.iter().enumerate() {
        let input = temp.path().join(format!("blob-{index}"));
        std::fs::write(&input, source).unwrap();
        let sha256 = hash(source);
        root.files.push(InputFile {
            path: (*path).into(),
            sha256: sha256.clone(),
            bytes: source.len() as u64,
        });
        files.push(FrozenFile {
            root: "app".into(),
            relative: (*path).into(),
            source: (*path).into(),
            input,
            sha256,
            bytes: source.len() as u64,
        });
    }
    AnalysisConfig {
        inputs: Inputs {
            module_metadata: Default::default(),
            schema_version: 3,
            controls: vec![],
            metadata: None,
            roots: vec![root],
            contexts: vec![Context {
                publish_roots: None,
                gaps: vec![],
                id: "main".into(),
                module: "app".into(),
                scope: "MAIN".into(),
                python_version: "3.12".into(),
                platform: "darwin".into(),
                roots: vec!["app".into()],
            }],
        },
        files,
        excluded: Default::default(),
        scratch: temp.path().into(),
    }
}
