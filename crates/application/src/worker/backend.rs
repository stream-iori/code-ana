//! Static launch and planning policy. Checkpoint support is negotiated at discovery.
use codeana_model::AnalysisBackend;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reuse {
    JavaHandshake,
    Retire,
}

pub(crate) struct BackendSpec {
    pub(super) producer: &'static str,
    pub executable: &'static str,
    pub incremental: bool,
    pub reuse: Reuse,
}

pub(crate) fn backend_spec(backend: AnalysisBackend) -> BackendSpec {
    match backend {
        AnalysisBackend::Java => BackendSpec {
            producer: "javac-v3",
            executable: "codeana-java-worker",
            reuse: Reuse::JavaHandshake,
            incremental: true,
        },
        AnalysisBackend::Rust => BackendSpec {
            producer: codeana_model::rust::PRODUCER,
            executable: "codeana-rust-worker",
            reuse: Reuse::Retire,
            incremental: true,
        },
        AnalysisBackend::Python => BackendSpec {
            producer: codeana_model::python::PRODUCER,
            executable: "codeana-python-worker",
            reuse: Reuse::Retire,
            incremental: false,
        },
        AnalysisBackend::Go => BackendSpec {
            producer: codeana_model::go::PRODUCER,
            executable: "codeana-go-worker",
            reuse: Reuse::Retire,
            incremental: false,
        },
        AnalysisBackend::TypeScript => BackendSpec {
            producer: codeana_model::typescript::PRODUCER,
            executable: "codeana-typescript-worker",
            reuse: Reuse::Retire,
            incremental: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_model::SourceLanguage;

    #[test]
    fn every_backend_has_a_consistent_launch_and_reuse_policy() {
        let rows = [
            (
                AnalysisBackend::Java,
                "javac-v3",
                &[SourceLanguage::Java][..],
                true,
                Reuse::JavaHandshake,
            ),
            (
                AnalysisBackend::Rust,
                "rust-core",
                &[SourceLanguage::Rust],
                true,
                Reuse::Retire,
            ),
            (
                AnalysisBackend::Python,
                "python-core",
                &[SourceLanguage::Python],
                false,
                Reuse::Retire,
            ),
            (
                AnalysisBackend::TypeScript,
                "typescript-core",
                &[SourceLanguage::JavaScript, SourceLanguage::TypeScript],
                false,
                Reuse::Retire,
            ),
            (
                AnalysisBackend::Go,
                "go-types-v1",
                &[SourceLanguage::Go],
                false,
                Reuse::Retire,
            ),
        ];
        assert_eq!(rows.map(|row| row.0), AnalysisBackend::ALL);
        for (backend, producer, sources, incremental, reuse) in rows {
            let spec = backend_spec(backend);
            assert_eq!(
                spec.executable,
                format!("codeana-{}-worker", backend.as_str())
            );
            assert_eq!(spec.producer, producer);
            assert_eq!(spec.incremental, incremental);
            assert_eq!(spec.reuse, reuse);
            assert_eq!(backend.source_languages().collect::<Vec<_>>(), sources);
            assert!(backend.accepts_sources(sources));
        }
    }
}
