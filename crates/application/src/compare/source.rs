use super::Commits;
use anyhow::{Context, Result, bail, ensure};
use codeana_config::git::{Repo, is_oid};
use codeana_model::{DomainError, ErrorCode};

pub(super) use codeana_model::compare::FileChange;

pub(super) fn changes(
    repo: &Repo,
    commits: &Commits,
    check: &dyn Fn() -> bool,
) -> Result<Vec<FileChange>> {
    let raw = repo.output(
        &[
            "diff",
            "--raw",
            "-z",
            "--no-abbrev",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
            "--find-renames=50%",
            "-l1000",
            &commits.before,
            &commits.after,
            "--",
            repo.pathspec(),
        ],
        codeana_model::MAX_RESULT,
        check,
    )?;
    let raw = std::str::from_utf8(&raw).context("NON_UTF8_GIT_PATH")?;
    let mut fields = raw.split_terminator('\0');
    let mut result = Vec::new();
    while let Some(header) = fields.next() {
        ensure!(!check(), DomainError::new(ErrorCode::Cancelled, ""));
        ensure!(result.len() < 250_000, "GIT_CHANGE_LIMIT");
        let parts: Vec<_> = header
            .strip_prefix(':')
            .context("INVALID_GIT_DIFF")?
            .split_ascii_whitespace()
            .collect();
        let [before_mode, after_mode, before_oid, after_oid, status] = parts.as_slice() else {
            bail!("INVALID_GIT_DIFF");
        };
        ensure!(is_oid(before_oid) && is_oid(after_oid), "INVALID_GIT_DIFF");
        let (letter, score) = status.split_at_checked(1).context("INVALID_GIT_DIFF")?;
        let first = repo.relative(fields.next().context("INVALID_GIT_DIFF")?)?;
        let (before_path, after_path) = match letter {
            "A" => (None, Some(first)),
            "D" => (Some(first), None),
            "R" | "C" => (
                Some(first),
                Some(repo.relative(fields.next().context("INVALID_GIT_DIFF")?)?),
            ),
            "M" | "T" => (Some(first.clone()), Some(first)),
            _ => bail!("INVALID_GIT_DIFF"),
        };
        result.push(FileChange {
            status: letter.into(),
            similarity: if score.is_empty() {
                None
            } else {
                Some(score.parse()?)
            },
            before_path,
            after_path,
            before_mode: (*before_mode).into(),
            after_mode: (*after_mode).into(),
            before_oid: (*before_oid).into(),
            after_oid: (*after_oid).into(),
        });
    }
    Ok(result)
}

pub(super) const PATCH_PREFIX: &[&str] = &[
    "git",
    "--no-pager",
    "--literal-pathspecs",
    "diff",
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--find-renames=50%",
    "-l1000",
];

pub(super) fn patch_arguments(repo: &Repo, commits: &Commits, file: &FileChange) -> Vec<String> {
    let mut args = PATCH_PREFIX
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect::<Vec<_>>();
    args.extend([commits.before.clone(), commits.after.clone(), "--".into()]);
    args.extend(
        file.before_path
            .iter()
            .chain(
                file.after_path
                    .iter()
                    .filter(|p| Some(*p) != file.before_path.as_ref()),
            )
            .map(|p| repo.git_path(p)),
    );
    args
}

pub(super) fn patch(repo: &Repo, args: &[String], check: &dyn Fn() -> bool) -> Result<String> {
    let args = args[3..].iter().map(String::as_str).collect::<Vec<_>>();
    Ok(String::from_utf8(repo.output(&args, 16 << 10, check)?)?)
}

pub(super) fn blob(repo: &Repo, oid: &str, check: &dyn Fn() -> bool) -> Result<String> {
    ensure!(is_oid(oid), "INVALID_GIT_OBJECT");
    Ok(String::from_utf8(repo.output(
        &["cat-file", "blob", oid],
        512 << 10,
        check,
    )?)?)
}

pub(super) fn anchor_source(
    repo: &Repo,
    sha: &str,
    path: &str,
    check: &dyn Fn() -> bool,
) -> Result<(String, String)> {
    optional_source(repo, sha, path, check)?.context("ANCHOR_SOURCE_UNAVAILABLE")
}

pub(super) fn optional_source(
    repo: &Repo,
    sha: &str,
    path: &str,
    check: &dyn Fn() -> bool,
) -> Result<Option<(String, String)>> {
    let git_path = repo.git_path(path);
    let raw = repo.output(
        &["ls-tree", "-z", "--full-tree", sha, "--", &git_path],
        64 << 10,
        check,
    )?;
    if raw.is_empty() {
        return Ok(None);
    }
    let (header, found) = std::str::from_utf8(&raw)?
        .strip_suffix('\0')
        .context("ANCHOR_SOURCE_UNAVAILABLE")?
        .split_once('\t')
        .context("ANCHOR_SOURCE_UNAVAILABLE")?;
    ensure!(found == git_path, "ANCHOR_SOURCE_UNAVAILABLE");
    let mut parts = header.split_ascii_whitespace();
    ensure!(
        matches!(parts.next(), Some("100644" | "100755")) && parts.next() == Some("blob"),
        "ANCHOR_SOURCE_UNAVAILABLE"
    );
    let oid = parts.next().context("ANCHOR_SOURCE_UNAVAILABLE")?;
    Ok(Some((oid.into(), blob(repo, oid, check)?)))
}
