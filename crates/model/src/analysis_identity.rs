//! Source tags and execution backends are different identities: JS and TS share an engine.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceLanguage {
    Java,
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Go,
}

impl SourceLanguage {
    pub const ALL: [Self; 6] = [
        Self::Java,
        Self::Rust,
        Self::Python,
        Self::JavaScript,
        Self::TypeScript,
        Self::Go,
    ];
    pub fn lookup(value: &str) -> Option<Self> {
        match value {
            "java" => Some(Self::Java),
            "go" => Some(Self::Go),
            "rust" => Some(Self::Rust),
            "python" => Some(Self::Python),
            "javascript" => Some(Self::JavaScript),
            "typescript" => Some(Self::TypeScript),
            _ => None,
        }
    }
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Java => "java",
            Self::Go => "go",
            Self::Rust => "rust",
            Self::Python => "python",
            Self::JavaScript => "javascript",
            Self::TypeScript => "typescript",
        }
    }
    pub const fn backend(self) -> AnalysisBackend {
        match self {
            Self::Java => AnalysisBackend::Java,
            Self::Go => AnalysisBackend::Go,
            Self::Rust => AnalysisBackend::Rust,
            Self::Python => AnalysisBackend::Python,
            Self::JavaScript | Self::TypeScript => AnalysisBackend::TypeScript,
        }
    }
}

/// Declaration order is the deterministic budget partition order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnalysisBackend {
    Java,
    Rust,
    Python,
    TypeScript,
    Go,
}

impl AnalysisBackend {
    pub const ALL: [Self; 5] = [
        Self::Java,
        Self::Rust,
        Self::Python,
        Self::TypeScript,
        Self::Go,
    ];
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Java => "java",
            Self::Go => "go",
            Self::Rust => "rust",
            Self::Python => "python",
            Self::TypeScript => "typescript",
        }
    }
    pub fn supports(self, language: SourceLanguage) -> bool {
        language.backend() == self
    }

    pub fn source_languages(self) -> impl Iterator<Item = SourceLanguage> {
        SourceLanguage::ALL
            .into_iter()
            .filter(move |language| self.supports(*language))
    }

    /// Discovery may select any nonempty subset, with each supported source tag once.
    pub fn accepts_sources(self, languages: &[SourceLanguage]) -> bool {
        !languages.is_empty()
            && languages.len() <= self.source_languages().count()
            && languages
                .iter()
                .enumerate()
                .all(|(i, lang)| self.supports(*lang) && !languages[..i].contains(lang))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_tags_select_only_registered_backends() {
        let js = SourceLanguage::JavaScript;
        let ts = SourceLanguage::TypeScript;
        let shared = AnalysisBackend::TypeScript;
        for valid in [&[js][..], &[ts], &[js, ts], &[ts, js]] {
            assert!(shared.accepts_sources(valid));
        }
        for invalid in [&[][..], &[js, js], &[ts, SourceLanguage::Go], &[js, ts, ts]] {
            assert!(!shared.accepts_sources(invalid));
        }
        for tag in ["java", "rust", "python", "javascript", "typescript", "go"] {
            let source = SourceLanguage::lookup(tag).unwrap();
            assert_eq!(source.as_str(), tag);
            assert!(source.backend().supports(source));
            assert_eq!(
                serde_json::to_string(&source).unwrap(),
                format!("\"{tag}\"")
            );
        }
        assert_eq!(
            SourceLanguage::JavaScript.backend(),
            SourceLanguage::TypeScript.backend()
        );
        assert!(!AnalysisBackend::Java.supports(SourceLanguage::TypeScript));
        assert!(SourceLanguage::lookup("producer-controlled-name").is_none());
    }
}
