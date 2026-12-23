//! Plan bounded batches after path filtering. Git absence and unavailable evidence are distinct.
use super::{
    Commits, Endpoint, WorkerService,
    source::{self, FileChange},
};
use crate::worker::{Worker, backend_spec};
use anyhow::{Result, ensure};
use codeana_config::{ProjectConfig, git::Repo};
use codeana_contracts::worker as w;
use codeana_model::{
    AnalysisBackend, DomainError, ErrorCode, SourceLanguage,
    compare::{Declaration, DeclarationChange, DeclarationDelta, SyntaxState},
};
use codeana_syntax as syntax;
use std::{
    collections::{BTreeMap, VecDeque},
    path::Path,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Parser {
    language: SourceLanguage,
    version: String,
    alias: String,
    grammar: String,
}

impl Parser {
    fn for_path(path: &str, config: &ProjectConfig) -> Option<Self> {
        let ext = Path::new(path).extension()?.to_str()?;
        let mut alias = "auto".to_owned();
        let mut grammar = ext.to_owned();
        let (language, version) = match ext {
            "java" => {
                let settings = config.languages.java.as_ref().map(|j| &j.analysis);
                if let Some(toolchain) = settings.and_then(|j| j.toolchain.as_deref()) {
                    alias = toolchain.to_owned();
                }
                (
                    SourceLanguage::Java,
                    settings
                        .and_then(|j| j.source_version.as_deref())
                        .filter(|v| *v != "auto")
                        .unwrap_or("25"),
                )
            }
            "rs" => (
                SourceLanguage::Rust,
                config
                    .languages
                    .rust
                    .as_ref()
                    .and_then(|r| r.analysis.edition.as_deref())
                    .filter(|v| *v != "auto")
                    .unwrap_or("2024"),
            ),
            "go" => (SourceLanguage::Go, "1.26.2"),
            "py" | "pyi" => (SourceLanguage::Python, "0.0.14"),
            "ts" | "tsx" | "mts" | "cts" => {
                if path.ends_with(&format!(".d.{ext}")) {
                    grammar = format!("d.{ext}");
                }
                (SourceLanguage::TypeScript, "89d5d5b2849a")
            }
            "js" | "jsx" | "mjs" | "cjs" => (SourceLanguage::JavaScript, "89d5d5b2849a"),
            _ => return None,
        };
        Some(Self {
            language,
            version: version.into(),
            alias,
            grammar,
        })
    }
}

pub(super) struct PageDeclarations<'a> {
    repo: &'a Repo,
    workers: &'a WorkerService,
    cancel: &'a CancellationToken,
    deadline: Instant,
    configs: [Option<ProjectConfig>; 2],
    pending: VecDeque<DeclarationDelta>,
}

fn delta(state: SyntaxState) -> DeclarationDelta {
    DeclarationDelta {
        state,
        changes: vec![],
        reason: None,
        component: None,
        endpoint: None,
        before_parser: None,
        after_parser: None,
    }
}

impl<'a> PageDeclarations<'a> {
    pub fn new(
        repo: &'a Repo,
        commits: &Commits,
        workers: &'a WorkerService,
        cancel: &'a CancellationToken,
        deadline: Instant,
    ) -> Self {
        let configs = Endpoint::ALL.map(|endpoint| {
            match source::optional_source(
                repo,
                commits.at(endpoint),
                ".code-ana/config.toml",
                &|| cancel.is_cancelled(),
            ) {
                Ok(None) => Some(ProjectConfig::default()),
                Ok(Some((_, text))) => codeana_config::parse_project(&text).ok(),
                Err(_) => None,
            }
        });
        Self {
            repo,
            workers,
            cancel,
            deadline,
            configs,
            pending: VecDeque::new(),
        }
    }

    pub fn next(&mut self, files: &[FileChange]) -> Result<DeclarationDelta> {
        if self.pending.is_empty() {
            self.fill(files)?;
        }
        self.pending
            .pop_front()
            .ok_or_else(|| anyhow::anyhow!("EMPTY_DECLARATION_BATCH"))
    }

    fn fill(&mut self, files: &[FileChange]) -> Result<()> {
        let mut groups =
            BTreeMap::<(AnalysisBackend, String, String), Vec<w::DeclarationSource>>::new();
        let mut bytes = 0;
        let mut results = BTreeMap::new();
        for (index, file) in files.iter().take(64).enumerate() {
            self.check()?;
            let blobs = file.blobs();
            let default_config = ProjectConfig::default();
            let parsers = [0, 1].map(|side| {
                blobs[side].and_then(|(p, _)| {
                    Parser::for_path(p, self.configs[side].as_ref().unwrap_or(&default_config))
                })
            });
            if let Some(side) = (0..2).find(|&side| {
                self.configs[side].is_none()
                    && parsers[side].as_ref().is_some_and(|p| {
                        matches!(p.language, SourceLanguage::Java | SourceLanguage::Rust)
                    })
            }) {
                let mut item = delta(SyntaxState::SyntaxUnavailable);
                item.reason = Some("parser_config_unavailable".into());
                item.endpoint = Some(Endpoint::ALL[side]);
                self.pending.push_back(item);
                continue;
            }
            let state = if parsers.iter().all(Option::is_none) {
                SyntaxState::UnsupportedSource
            } else if blobs[0]
                .zip(blobs[1])
                .is_some_and(|(a, b)| a.1 == b.1 && parsers[0] == parsers[1])
            {
                SyntaxState::UnchangedSource
            } else if (0..2).any(|i| parsers[i].is_none() && file.path(Endpoint::ALL[i]).is_some())
            {
                SyntaxState::SyntaxUnavailable
            } else {
                SyntaxState::Checked
            };
            let mut item = delta(state);
            if matches!(state, SyntaxState::SyntaxUnavailable) {
                item.reason = Some("unsupported_endpoint".into());
                item.endpoint = (0..2)
                    .find(|&side| {
                        parsers[side].is_none() && file.path(Endpoint::ALL[side]).is_some()
                    })
                    .map(|i| Endpoint::ALL[i]);
            }
            if matches!(state, SyntaxState::Checked) {
                for (side, parser) in parsers.into_iter().enumerate() {
                    let Some((parser, (path, oid))) = parser.zip(blobs[side]) else {
                        continue;
                    };
                    let id = (index * 2 + side) as u32;
                    match source::blob(self.repo, oid, &|| self.cancel.is_cancelled()) {
                        Ok(text) => {
                            bytes += text.len() + path.len();
                            groups
                                .entry((parser.language.backend(), parser.version, parser.alias))
                                .or_default()
                                .push(w::DeclarationSource {
                                    id,
                                    path: path.into(),
                                    text,
                                    language: parser.language.as_str().into(),
                                });
                        }
                        Err(error) => {
                            let limited = error.to_string() == "GIT_OUTPUT_LIMIT";
                            item.state = if limited {
                                SyntaxState::Limited
                            } else {
                                SyntaxState::SyntaxUnavailable
                            };
                            item.reason = Some(
                                if limited {
                                    "source_limit"
                                } else {
                                    "source_unavailable"
                                }
                                .into(),
                            );
                            item.endpoint = Some(Endpoint::ALL[side]);
                        }
                    }
                }
            }
            self.pending.push_back(item);
            if bytes >= 3 << 20 {
                break;
            }
        }
        for ((backend, version, alias), files) in groups {
            self.check()?;
            let files = files
                .into_iter()
                .filter(|file| {
                    matches!(
                        self.pending[file.id as usize / 2].state,
                        SyntaxState::Checked
                    )
                })
                .collect::<Vec<_>>();
            if files.is_empty() {
                continue;
            }
            let ids = files
                .iter()
                .map(|f| {
                    (
                        f.id,
                        SourceLanguage::lookup(&f.language).expect("planned language"),
                    )
                })
                .collect::<BTreeMap<_, _>>();
            let response = self.request(backend, &version, &alias, files);
            self.check()?;
            match response {
                Ok(rows) => {
                    for row in rows {
                        results.insert(row.id, (ids[&row.id], row));
                    }
                }
                Err(error) => {
                    let reason = match error.to_string().as_str() {
                        "worker_missing" => "worker_missing",
                        "sdk_missing" => "sdk_missing",
                        "sdk_incompatible" => "sdk_incompatible",
                        "unsupported_version" => "unsupported_version",
                        "jdk_missing" => "jdk_missing",
                        "worker_incompatible" => "worker_incompatible",
                        _ => "worker_failed",
                    };
                    for id in ids.into_keys() {
                        let entry = &mut self.pending[id as usize / 2];
                        if entry.reason.is_some() {
                            continue;
                        }
                        entry.state = SyntaxState::SyntaxUnavailable;
                        entry.reason = Some(reason.into());
                        entry.component = match reason {
                            "jdk_missing" => Some(format!("JDK {version}")),
                            "sdk_missing" | "sdk_incompatible" => {
                                Some(format!("{} SDK", backend.as_str()))
                            }
                            "worker_failed" | "unsupported_version" => None,
                            _ => Some(backend_spec(backend).executable.into()),
                        };
                        entry.endpoint = Some(Endpoint::ALL[id as usize % 2]);
                    }
                }
            }
        }
        for (index, entry) in self.pending.iter_mut().enumerate() {
            if !matches!(entry.state, SyntaxState::Checked) {
                continue;
            }
            let sides = [0, 1].map(|side| results.remove(&((2 * index + side) as u32)));
            compare(entry, sides);
        }
        Ok(())
    }

    fn check(&self) -> Result<()> {
        ensure!(
            !self.cancel.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
        ensure!(
            Instant::now() < self.deadline,
            DomainError::new(ErrorCode::Timeout, "")
        );
        Ok(())
    }

    fn request(
        &self,
        backend: AnalysisBackend,
        version: &str,
        alias: &str,
        files: Vec<w::DeclarationSource>,
    ) -> Result<Vec<w::DeclarationResult>> {
        let expected = files
            .iter()
            .map(|file| (file.id, file.text.clone()))
            .collect::<BTreeMap<_, _>>();
        let batch = w::ExtractDeclarations {
            backend: backend.as_str().into(),
            version: version.to_owned(),
            files,
            ..Default::default()
        };
        let rows = tokio::runtime::Handle::current().block_on(Worker::declarations(
            self.workers,
            backend,
            batch,
            alias,
            self.cancel,
            self.deadline,
        ))?;
        validate(expected, version, &rows)?;
        Ok(rows)
    }
}

fn validate(
    mut expected: BTreeMap<u32, String>,
    version: &str,
    rows: &[w::DeclarationResult],
) -> Result<()> {
    for row in rows {
        let source = expected
            .remove(&row.id)
            .ok_or_else(|| anyhow::anyhow!("DECLARATION_ID"))?;
        ensure!(
            !row.parser.is_empty()
                && row.version == version
                && (row.reason.is_empty() || row.declarations.is_empty())
                && row.declarations.iter().all(|d| d.line > 0
                    && d.start_byte <= d.end_byte
                    && source.is_char_boundary(d.start_byte as usize)
                    && source.is_char_boundary(d.end_byte as usize)
                    && !d.name.is_empty()
                    && !d.kind.is_empty()
                    && d.digest == codeana_model::hash(&d.header)),
            "DECLARATION_INVALID"
        );
    }
    ensure!(expected.is_empty(), "MISSING_DECLARATION_RESULT");
    Ok(())
}

fn compare(
    entry: &mut DeclarationDelta,
    sides: [Option<(SourceLanguage, w::DeclarationResult)>; 2],
) {
    let different = sides[0]
        .as_ref()
        .zip(sides[1].as_ref())
        .is_some_and(|(a, b)| a.0 != b.0);
    let mut parsed = [Vec::new(), Vec::new()];
    for (side, result) in sides.into_iter().enumerate() {
        let Some((_, row)) = result else { continue };
        let parser = Some(format!("{} {}", row.parser, row.version));
        if side == 0 {
            entry.before_parser = parser;
        } else {
            entry.after_parser = parser;
        }
        if !row.reason.is_empty() {
            entry.state = if row.reason == "declaration_limit" {
                SyntaxState::Limited
            } else {
                SyntaxState::SyntaxUnavailable
            };
            entry.reason = Some(row.reason);
            entry.endpoint = Some(Endpoint::ALL[side]);
            return;
        }
        parsed[side] = row
            .declarations
            .into_iter()
            .map(|d| syntax::Declaration {
                scope: d.scope,
                kind: d.kind,
                name: d.name,
                header: d.header,
                line: d.line,
            })
            .collect();
    }
    let [before, after] = parsed;
    let changes = if different {
        let mut changes = syntax::differences(before, vec![]);
        changes.extend(syntax::differences(vec![], after));
        changes
    } else {
        syntax::differences(before, after)
    };
    if changes.len() > 24 {
        entry.state = SyntaxState::Limited;
    }
    let project = |d: syntax::Declaration| Declaration {
        scope: d.scope,
        kind: d.kind,
        name: d.name,
        header: d.header,
        line: d.line,
    };
    entry.changes = changes
        .into_iter()
        .take(24)
        .map(|change| DeclarationChange {
            change: change.change.into(),
            before: change.before.map(project),
            after: change.after.map(project),
        })
        .collect();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses_require_complete_unique_ids_and_valid_utf8_ranges() {
        let expected = || BTreeMap::from([(4, "α".to_owned())]);
        let mut row = w::DeclarationResult {
            id: 4,
            parser: "test".into(),
            version: "1".into(),
            declarations: vec![w::SyntaxDeclaration {
                kind: "type".into(),
                name: "α".into(),
                header: "α".into(),
                digest: codeana_model::hash("α"),
                start_byte: 0,
                end_byte: 2,
                line: 1,
                ..Default::default()
            }],
            ..Default::default()
        };
        let valid = |row: &w::DeclarationResult| {
            validate(expected(), "1", std::slice::from_ref(row)).is_ok()
        };
        assert!(valid(&row));
        assert!(validate(expected(), "1", &[]).is_err());
        assert!(validate(expected(), "1", &[row.clone(), row.clone()]).is_err());
        row.id = 8;
        assert!(!valid(&row));
        row.id = 4;
        row.declarations[0].end_byte = 1;
        assert!(!valid(&row));
        row.declarations[0].end_byte = 2;
        row.reason = "syntax_error".into();
        assert!(!valid(&row));
        row.declarations.clear();
        assert!(valid(&row));
        row.version = "2".into();
        assert!(!valid(&row));
    }
}
