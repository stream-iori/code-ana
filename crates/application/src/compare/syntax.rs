use super::source::{FileChange, blob};
use anyhow::Result;
use codeana_config::git::Repo;
use codeana_syntax::{self as syntax, State};

pub(super) fn delta(repo: &Repo, file: &FileChange, check: &dyn Fn() -> bool) -> syntax::Delta {
    let [before, after] = file.blobs();
    if !before
        .iter()
        .chain(&after)
        .any(|(path, _)| syntax::supports(path))
    {
        return syntax::Delta::without_changes(State::UnsupportedSource);
    }
    if before
        .zip(after)
        .is_some_and(|((a, id_a), (b, id_b))| id_a == id_b && syntax::same_grammar(a, b))
    {
        return syntax::Delta::without_changes(State::UnchangedSource);
    }
    if before
        .iter()
        .chain(&after)
        .any(|(path, _)| !syntax::supports(path))
    {
        return syntax::Delta::without_changes(State::SyntaxUnavailable);
    }
    let read = |source: Option<(&str, &str)>| -> Result<Option<String>> {
        source.map(|(_, oid)| blob(repo, oid, check)).transpose()
    };
    let (Ok(before_text), Ok(after_text)) = (read(before), read(after)) else {
        return syntax::Delta::without_changes(State::SyntaxUnavailable);
    };
    syntax::diff(
        before
            .zip(before_text.as_deref())
            .map(|((path, _), text)| (path, text)),
        after
            .zip(after_text.as_deref())
            .map(|((path, _), text)| (path, text)),
        check,
    )
}
