//! Read immutable Git objects into a task-owned filesystem tree.
use super::*;
use std::io::{BufRead, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Component, Path};
use std::process::{Child, ChildStdout, Command, Stdio};

struct GitPipe<'a> {
    child: Child,
    output: ChildStdout,
    cancel: &'a CancellationToken,
    deadline: Instant,
}

impl Read for GitPipe<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let mut fd = libc::pollfd {
            fd: self.output.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            if self.cancel.is_cancelled() || Instant::now() >= self.deadline {
                return Err(std::io::Error::other("Git read interrupted"));
            }
            let ready = unsafe { libc::poll(&mut fd, 1, 50) };
            if ready > 0 {
                return self.output.read(bytes);
            }
            if ready < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }
}

impl GitPipe<'_> {
    fn finish(&mut self) -> Result<()> {
        loop {
            if self.cancel.is_cancelled() {
                bail!(DomainError::new(ErrorCode::Cancelled, ""));
            }
            if Instant::now() >= self.deadline {
                bail!(DomainError::new(ErrorCode::Timeout, ""));
            }
            if let Some(status) = self.child.try_wait()? {
                ensure!(
                    status.success(),
                    DomainError::new(ErrorCode::GitReadFailed, "")
                );
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for GitPipe<'_> {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

struct Git<'a> {
    root: &'a Path,
    cancel: &'a CancellationToken,
    deadline: Instant,
}

impl Git<'_> {
    fn pipe(&self, args: &[&str]) -> Result<GitPipe<'_>> {
        let mut child = Command::new("git")
            .arg("-C")
            .arg(self.root)
            .arg("--literal-pathspecs")
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(GitPipe {
            output: child.stdout.take().expect("piped Git stdout"),
            child,
            cancel: self.cancel,
            deadline: self.deadline,
        })
    }

    fn output(&self, args: &[&str]) -> Result<String> {
        let mut pipe = self.pipe(args)?;
        let mut bytes = Vec::new();
        pipe.by_ref().take(16 * 1024 + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= 16 * 1024,
            DomainError::new(ErrorCode::GitOutputBudget, "")
        );
        pipe.finish()?;
        Ok(String::from_utf8(bytes)?.trim_end_matches('\n').to_owned())
    }

    fn copy(&self, entry: &Entry, destination: impl Write) -> Result<()> {
        let mut pipe = self.pipe(&["cat-file", "blob", &entry.object])?;
        let mut destination = destination;
        let written = std::io::copy(&mut pipe.by_ref().take(entry.bytes + 1), &mut destination)?;
        ensure!(
            written == entry.bytes,
            DomainError::new(ErrorCode::GitReadFailed, "Git blob length changed")
        );
        pipe.finish()
    }
}

struct Entry {
    path: String,
    mode: String,
    object: String,
    bytes: u64,
}

fn entry(line: &[u8], prefix: &str) -> Result<Entry> {
    let (meta, path) = std::str::from_utf8(line)?
        .split_once('\t')
        .context("invalid Git tree entry")?;
    let mut fields = meta.split_ascii_whitespace();
    let mode = fields.next().context("missing Git mode")?;
    let kind = fields.next().context("missing Git object type")?;
    let object = fields.next().context("missing Git object ID")?;
    let size = fields.next().context("missing Git size")?;
    let path = path
        .strip_prefix(prefix)
        .context("Git path outside project")?;
    ensure!(
        safe_path(path)
            && !path
                .split('/')
                .any(|part| part.eq_ignore_ascii_case(".git")),
        DomainError::new(ErrorCode::UnsafeGitPath, "")
    );
    ensure!(
        matches!(mode, "100644" | "100755" | "120000" | "160000")
            && matches!(
                (mode, kind),
                ("160000", "commit") | ("100644" | "100755" | "120000", "blob")
            )
            && matches!(object.len(), 40 | 64)
            && object.bytes().all(|b| b.is_ascii_hexdigit()),
        DomainError::new(ErrorCode::GitReadFailed, "invalid Git tree object")
    );
    Ok(Entry {
        path: path.into(),
        mode: mode.into(),
        object: object.into(),
        bytes: if mode == "160000" { 0 } else { size.parse()? },
    })
}

fn safe_link(path: &Path, target: &Path) -> bool {
    let mut depth = path.components().count() - 1;
    for part in target.components() {
        match part {
            Component::Normal(name) if !name.eq_ignore_ascii_case(".git") => depth += 1,
            Component::ParentDir if depth > 0 => depth -= 1,
            Component::CurDir => {}
            _ => return false,
        }
    }
    !target.as_os_str().is_empty()
}

pub(super) fn stage(
    project: &Path,
    request: &Request,
    cancel: &CancellationToken,
    deadline: Instant,
) -> Result<(tempfile::TempDir, String)> {
    ensure!(
        !cancel.is_cancelled(),
        DomainError::new(ErrorCode::Cancelled, "")
    );
    ensure!(
        Instant::now() < deadline,
        DomainError::new(ErrorCode::Timeout, "")
    );
    let result = stage_tree(project, request, cancel, deadline);
    if result.is_err() && cancel.is_cancelled() {
        bail!(DomainError::new(ErrorCode::Cancelled, ""));
    }
    if result.is_err() && Instant::now() >= deadline {
        bail!(DomainError::new(ErrorCode::Timeout, ""));
    }
    result
}

fn stage_tree(
    project: &Path,
    request: &Request,
    cancel: &CancellationToken,
    deadline: Instant,
) -> Result<(tempfile::TempDir, String)> {
    let git = Git {
        root: project,
        cancel,
        deadline,
    };
    let repository =
        PathBuf::from(git.output(&["rev-parse", "--show-toplevel"])?).canonicalize()?;
    let prefix = project
        .strip_prefix(&repository)?
        .to_str()
        .context("non-UTF-8 Git project")?;
    let git = Git {
        root: &repository,
        cancel,
        deadline,
    };
    let commit = git.output(&[
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{}^{{commit}}", request.target),
    ])?;
    ensure!(
        matches!(commit.len(), 40 | 64) && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        DomainError::new(ErrorCode::InvalidCommit, "")
    );
    let prefix = if prefix.is_empty() {
        String::new()
    } else {
        format!("{prefix}/")
    };
    let mut args = vec!["ls-tree", "-r", "-l", "-z", "--full-tree", &commit, "--"];
    if !prefix.is_empty() {
        args.push(prefix.trim_end_matches('/'));
    }
    let mut pipe = std::io::BufReader::new(git.pipe(&args)?);
    let mut entries = Vec::new();
    let mut line = Vec::new();
    while pipe.by_ref().take(16 * 1024 + 1).read_until(0, &mut line)? != 0 {
        ensure!(
            line.len() <= 16 * 1024 && line.pop() == Some(0) && entries.len() < 100_000,
            DomainError::new(ErrorCode::GitCaptureBudget, "Git tree entries")
        );
        entries.push(entry(&line, &prefix)?);
        line.clear();
    }
    pipe.get_mut().finish()?;

    let temp = tempfile::tempdir()?;
    let configuration = entries
        .iter()
        .find(|entry| entry.path == ".code-ana/config.toml")
        .context(DomainError::new(
            ErrorCode::BuildInputRequired,
            "commit needs .code-ana/config.toml",
        ))?;
    ensure!(
        matches!(configuration.mode.as_str(), "100644" | "100755")
            && configuration.bytes <= 1 << 20,
        DomainError::new(ErrorCode::GitCaptureBudget, "Git project configuration")
    );
    std::fs::create_dir(temp.path().join(".code-ana"))?;
    git.copy(
        configuration,
        std::fs::File::create(temp.path().join(&configuration.path))?,
    )?;
    let (limit, select) =
        codeana_config::git_staging_policy(&temp.path().join(&configuration.path))?;
    let mut used = configuration.bytes;
    ensure!(
        used <= limit,
        DomainError::new(
            ErrorCode::GitCaptureBudget,
            "Git project configuration exceeds host scratch limit"
        )
    );
    let mut links = Vec::new();
    for entry in entries {
        if entry.path == ".code-ana/config.toml" {
            continue;
        }
        let target = temp.path().join(&entry.path);
        std::fs::create_dir_all(target.parent().context("Git path parent")?)?;
        if request.name != "analysis" && !select(&entry.path) {
            continue;
        }
        if entry.mode == "160000" {
            if request.name != "analysis" {
                bail!(DomainError::new(
                    ErrorCode::BuildInputRequired,
                    format!("Git submodule {}", entry.path)
                ));
            }
            continue;
        }
        used = used
            .checked_add(entry.bytes)
            .context("Git staging size overflow")?;
        ensure!(
            used <= limit,
            DomainError::new(
                ErrorCode::GitCaptureBudget,
                "Git staging exceeds host scratch limit"
            )
        );
        if entry.mode == "120000" {
            ensure!(
                entry.bytes <= 16 * 1024,
                DomainError::new(ErrorCode::UnsafeGitPath, "")
            );
            let mut contents = Vec::new();
            git.copy(&entry, &mut contents)?;
            let link = PathBuf::from(String::from_utf8(contents)?);
            ensure!(
                safe_link(Path::new(&entry.path), &link),
                DomainError::new(ErrorCode::UnsafeGitPath, "")
            );
            links.push((link, target));
        } else {
            git.copy(&entry, std::fs::File::create_new(target)?)?;
        }
    }
    for (link, path) in &links {
        std::os::unix::fs::symlink(link, path)?;
    }
    let root = temp.path().canonicalize()?;
    for (_, path) in links {
        if let Ok(target) = path.canonicalize() {
            ensure!(
                target.starts_with(&root),
                DomainError::new(ErrorCode::UnsafeGitPath, "")
            );
        }
    }
    Ok((temp, commit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_tree_entries_stay_inside_the_project_prefix() {
        let row = format!("100644 blob {} 10\tapp/src/service.ts", "a".repeat(40));
        let source = entry(row.as_bytes(), "app/").unwrap();
        assert_eq!(source.path, "src/service.ts");
        assert_eq!(source.bytes, 10);
        assert!(entry(row.as_bytes(), "other/").is_err());
        let escaped = row.replace("src/service.ts", "../outside");
        assert!(entry(escaped.as_bytes(), "app/").is_err());
    }

    #[test]
    fn staging_keeps_the_original_tree_budget_and_cancellation() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        std::fs::create_dir(root.join(".code-ana"))?;
        std::fs::write(
            root.join(".code-ana/config.toml"),
            "schema_version=1\nkind='project'\n[resources.index]\nhost_scratch_bytes=65536\n",
        )?;
        std::fs::File::create(root.join("source.txt"))?.set_len(70 * 1024)?;
        let run = |args: &[&str]| -> Result<String> {
            let result = Command::new("git")
                .current_dir(&root)
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.test",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()?;
            ensure!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            Ok(String::from_utf8(result.stdout)?.trim().to_owned())
        };
        run(&["init", "-q", "-b", "main"])?;
        run(&["add", "-f", "."])?;
        run(&["commit", "-qm", "fixture"])?;
        let request = Request {
            target: "HEAD".into(),
            name: "analysis".into(),
            ..Default::default()
        };
        let cancel = CancellationToken::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        let budget = stage(&root, &request, &cancel, deadline).unwrap_err();
        assert_eq!(
            budget.downcast_ref::<DomainError>().unwrap().code,
            ErrorCode::GitCaptureBudget
        );
        let original = run(&["rev-parse", "HEAD"])?;
        std::fs::write(root.join("source.txt"), "replacement file")?;
        run(&["commit", "-qam", "replacement"])?;
        run(&["replace", &original, "HEAD"])?;
        let request = Request {
            target: original,
            ..request
        };
        let pinned = stage(&root, &request, &cancel, deadline).unwrap_err();
        assert_eq!(
            pinned.downcast_ref::<DomainError>().unwrap().code,
            ErrorCode::GitCaptureBudget
        );
        cancel.cancel();
        let cancelled = stage(&root, &request, &cancel, deadline).unwrap_err();
        assert_eq!(
            cancelled.downcast_ref::<DomainError>().unwrap().code,
            ErrorCode::Cancelled
        );
        Ok(())
    }

    #[test]
    fn relative_links_cannot_leave_the_staged_tree() {
        let link = Path::new("src/alias");
        assert!(safe_link(link, Path::new("../shared/value.ts")));
        assert!(!safe_link(link, Path::new("../../outside")));
        assert!(!safe_link(link, Path::new("/usr/local/absolute")));
        assert!(!safe_link(link, Path::new("../.git/config")));
    }
}
