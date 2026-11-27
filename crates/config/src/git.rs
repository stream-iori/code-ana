//! Bounded, read-only access to Git objects. Git never checks out or filters input bytes.
use anyhow::{Context, Result, ensure};
use codeana_model::{DomainError, ErrorCode, MAX_RESULT, safe_path};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, BufReader, Read, Seek, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    time::Duration,
};

#[derive(Clone)]
pub struct Repo {
    top: PathBuf,
    prefix: String,
}

pub struct Entry {
    pub mode: String,
    pub oid: String,
}

impl Entry {
    pub fn regular(&self) -> bool {
        matches!(self.mode.as_str(), "100644" | "100755")
    }
}

pub fn is_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Repo {
    pub fn open(root: &Path, cancelled: &dyn Fn() -> bool) -> Result<Self> {
        let top = String::from_utf8(output(
            root,
            &["rev-parse", "--show-toplevel"],
            65536,
            cancelled,
        )?)?;
        let prefix = String::from_utf8(output(
            root,
            &["rev-parse", "--show-prefix"],
            65536,
            cancelled,
        )?)?;
        Ok(Self {
            top: PathBuf::from(top.strip_suffix('\n').context("GIT_REPOSITORY_ROOT")?),
            prefix: prefix
                .strip_suffix('\n')
                .context("GIT_PROJECT_PREFIX")?
                .to_owned(),
        })
    }

    pub fn pin(&self, reference: &str, cancelled: &dyn Fn() -> bool) -> Result<String> {
        ensure!(
            !reference.is_empty() && reference.len() <= 1024,
            "INVALID_GIT_REF"
        );
        let raw = self
            .output(
                &[
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{reference}^{{commit}}"),
                ],
                256,
                cancelled,
            )
            .context("GIT_REF_UNAVAILABLE")?;
        let sha = std::str::from_utf8(&raw)?.trim_end_matches('\n');
        ensure!(is_oid(sha), "INVALID_GIT_COMMIT");
        Ok(sha.into())
    }

    pub fn output(
        &self,
        args: &[&str],
        limit: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>> {
        let mut literal = vec!["--literal-pathspecs"];
        literal.extend_from_slice(args);
        output(&self.top, &literal, limit, cancelled)
    }

    pub fn root(&self) -> &Path {
        &self.top
    }

    pub fn pathspec(&self) -> &str {
        if self.prefix.is_empty() {
            "."
        } else {
            &self.prefix
        }
    }

    pub fn relative(&self, path: &str) -> Result<String> {
        let relative = path
            .strip_prefix(&self.prefix)
            .context("GIT_PATH_OUTSIDE_PROJECT")?;
        ensure!(safe_path(relative), "UNSUPPORTED_GIT_PATH");
        Ok(relative.into())
    }

    pub fn git_path(&self, relative: &str) -> String {
        format!("{}{relative}", self.prefix)
    }

    pub fn tree(
        &self,
        commit: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<BTreeMap<String, Entry>> {
        ensure!(is_oid(commit), "INVALID_GIT_COMMIT");
        let mut args = vec!["ls-tree", "-r", "-t", "-z", "--full-tree", commit];
        if !self.prefix.is_empty() {
            args.extend(["--", &self.prefix]);
        }
        let bytes = self.output(&args, MAX_RESULT, cancelled)?;
        let mut entries = BTreeMap::new();
        for record in bytes.split(|b| *b == 0).filter(|v| !v.is_empty()) {
            check(cancelled)?;
            let (header, path) = std::str::from_utf8(record)?
                .split_once('\t')
                .context("INVALID_GIT_TREE")?;
            // With -t Git also prints the selected directory and its ancestors.
            if self
                .prefix
                .strip_prefix(path)
                .is_some_and(|tail| tail.starts_with('/'))
            {
                continue;
            }
            let mut fields = header.split_ascii_whitespace();
            let mode = fields.next().context("INVALID_GIT_TREE")?;
            let _kind = fields.next().context("INVALID_GIT_TREE")?;
            let oid = fields.next().context("INVALID_GIT_TREE")?;
            ensure!(is_oid(oid) && fields.next().is_none(), "INVALID_GIT_TREE");
            let path = self.relative(path)?;
            ensure!(entries.len() < 250_000, "GIT_TREE_LIMIT");
            entries.insert(
                path,
                Entry {
                    mode: mode.into(),
                    oid: oid.into(),
                },
            );
        }
        Ok(entries)
    }

    /// Consume immutable blobs in one Git process. Data is streamed to the caller.
    pub fn blobs<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a str>,
        limit: u64,
        cancelled: &dyn Fn() -> bool,
        mut receive: impl FnMut(&str, u64, &mut dyn Read) -> Result<()>,
    ) -> Result<()> {
        let ids = ids.into_iter().collect::<Vec<_>>();
        if ids.is_empty() {
            return Ok(());
        }
        let mut input = tempfile::tempfile()?;
        for oid in &ids {
            ensure!(is_oid(oid), "INVALID_GIT_OBJECT");
            writeln!(input, "{oid}")?;
        }
        input.rewind()?;
        let command = command(&self.top)
            .args(["cat-file", "--batch"])
            .stdin(input)
            .spawn()?;
        let mut output = BufReader::new(GitOutput::new(command, cancelled));
        let mut total = 0u64;
        for oid in ids {
            let mut header = String::new();
            (&mut output).take(256).read_line(&mut header)?;
            let mut fields = header.trim_end_matches('\n').split_ascii_whitespace();
            ensure!(
                fields.next() == Some(oid) && fields.next() == Some("blob"),
                "GIT_BLOB_UNAVAILABLE"
            );
            let bytes: u64 = fields.next().context("INVALID_GIT_BLOB")?.parse()?;
            total = total.checked_add(bytes).context("GIT_BLOB_LIMIT")?;
            ensure!(total <= limit && fields.next().is_none(), "GIT_BLOB_LIMIT");
            let mut data = (&mut output).take(bytes);
            receive(oid, bytes, &mut data)?;
            ensure!(data.limit() == 0, "TRUNCATED_GIT_BLOB");
            let mut delimiter = [0];
            output.read_exact(&mut delimiter)?;
            ensure!(delimiter == [b'\n'], "INVALID_GIT_BLOB");
        }
        ensure!(output.fill_buf()?.is_empty(), "INVALID_GIT_BLOB");
        output.into_inner().finish()
    }

    /// Write only committed regular files, without checkout filters, hooks or submodules.
    pub fn materialize(
        &self,
        commit: &str,
        root: &Path,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        let entries = self.tree(commit, cancelled)?;
        let mut files = BTreeMap::<&str, Vec<&str>>::new();
        for (path, entry) in &entries {
            ensure!(
                !path.split('/').any(|p| p.eq_ignore_ascii_case(".git")),
                "UNSAFE_GIT_PATH"
            );
            match entry.mode.as_str() {
                "040000" => {}
                "100644" | "100755" => files.entry(&entry.oid).or_default().push(path),
                _ => anyhow::bail!("GIT_TREE_LINK_OR_SUBMODULE_UNAVAILABLE"),
            }
        }
        let mut remaining = 512 << 20;
        self.blobs(
            files.keys().copied(),
            remaining,
            cancelled,
            |oid, size, data| {
                let (first, copies) = files[oid].split_first().unwrap();
                let store_file = |path: &str| -> Result<std::fs::File> {
                    ensure!(size <= remaining, "GIT_TREE_BYTE_LIMIT");
                    let destination = root.join(path);
                    std::fs::create_dir_all(destination.parent().context("GIT_PATH_PARENT")?)?;
                    Ok(std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(destination)?)
                };
                let mut first_file = store_file(first)?;
                ensure!(
                    io::copy(data, &mut first_file)? == size,
                    "TRUNCATED_GIT_BLOB"
                );
                drop(first_file);
                remaining -= size;
                for path in copies {
                    let mut destination = store_copy(root, path, size, &mut remaining)?;
                    io::copy(
                        &mut std::fs::File::open(root.join(first))?,
                        &mut destination,
                    )?;
                }
                Ok(())
            },
        )
    }
}

fn store_copy(root: &Path, path: &str, size: u64, remaining: &mut u64) -> Result<std::fs::File> {
    *remaining = remaining.checked_sub(size).context("GIT_TREE_BYTE_LIMIT")?;
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().context("GIT_PATH_PARENT")?)?;
    Ok(std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?)
}

pub(crate) fn command(root: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .args(["--no-pager", "-c", "core.fsmonitor=false"])
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    // Use the repository at the requested path even when invoked from a Git hook.
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_NAMESPACE",
        "GIT_EXTERNAL_DIFF",
    ] {
        command.env_remove(name);
    }
    command
}

pub(crate) fn output(
    root: &Path,
    args: &[&str],
    limit: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u8>> {
    check(cancelled)?;
    let mut output = GitOutput::new(command(root).args(args).spawn()?, cancelled);
    let mut bytes = Vec::new();
    (&mut output)
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "GIT_OUTPUT_LIMIT");
    output.finish()?;
    Ok(bytes)
}

pub(crate) fn check(cancelled: &dyn Fn() -> bool) -> Result<()> {
    ensure!(!cancelled(), DomainError::new(ErrorCode::Cancelled, ""));
    Ok(())
}

struct GitOutput<'a> {
    child: Child,
    pipe: ChildStdout,
    cancelled: &'a dyn Fn() -> bool,
    finished: bool,
}

impl<'a> GitOutput<'a> {
    fn new(mut child: Child, cancelled: &'a dyn Fn() -> bool) -> Self {
        let pipe = child.stdout.take().expect("Git stdout pipe");
        Self {
            child,
            pipe,
            cancelled,
            finished: false,
        }
    }

    fn finish(mut self) -> Result<()> {
        loop {
            check(self.cancelled)?;
            if let Some(status) = self.child.try_wait()? {
                self.finished = true;
                ensure!(status.success(), "GIT_COMMAND_FAILED");
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Read for GitOutput<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        loop {
            if (self.cancelled)() {
                return Err(io::Error::other(DomainError::new(ErrorCode::Cancelled, "")));
            }
            let mut fd = libc::pollfd {
                fd: self.pipe.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one initialized poll descriptor owned by this reader.
            match unsafe { libc::poll(&mut fd, 1, 30) } {
                ready if ready > 0 => return self.pipe.read(buffer),
                0 => {}
                _ => {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
            }
        }
    }
}

impl Drop for GitOutput<'_> {
    fn drop(&mut self) {
        if !self.finished {
            // SAFETY: the spawned Git process owns a separate process group.
            unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) };
            let _ = self.child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(root: &Path, args: &[&str]) -> Result<()> {
        let status = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.test",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        ensure!(status.success(), "git fixture");
        Ok(())
    }

    #[test]
    fn materialize_prefix_from_objects_and_enforce_limits() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let nested = root.join("nested/deeper project");
        std::fs::create_dir_all(&nested)?;
        run(root, &["init", "-q"])?;
        std::fs::write(nested.join("a"), "same contents")?;
        std::fs::write(nested.join("b"), "same contents")?;
        std::fs::write(root.join("outside"), "excluded")?;
        run(root, &["add", "-A"])?;
        run(root, &["commit", "-qm", "captured"])?;
        let repo = Repo::open(&nested, &|| false)?;
        let sha = repo.pin("HEAD", &|| false)?;
        let tree = repo.tree(&sha, &|| false)?;
        assert_eq!(tree.keys().collect::<Vec<_>>(), ["a", "b"]);
        assert!(repo.pin("--show-toplevel", &|| false).is_err());
        assert!(repo.tree("not-an-object", &|| false).is_err());
        assert!(repo.output(&["rev-parse", "HEAD"], 2, &|| false).is_err());
        assert!(repo.tree(&sha, &|| true).is_err());
        let oid = tree["a"].oid.as_str();
        let mut limited = |_: &str, _: u64, _: &mut dyn Read| panic!("reject before reading");
        assert!(repo.blobs([oid], 1, &|| false, &mut limited).is_err());
        let out = tempfile::tempdir()?;
        std::fs::write(nested.join("b"), "dirty worktree bytes")?;
        repo.materialize(&sha, out.path(), &|| false)?;
        assert_eq!(std::fs::read(out.path().join("a"))?, b"same contents");
        assert_eq!(std::fs::read(out.path().join("b"))?, b"same contents");
        assert!(!out.path().join("outside").exists());
        std::os::unix::fs::symlink("a", nested.join("link"))?;
        run(root, &["add", "-A"])?;
        run(root, &["commit", "-qm", "link"])?;
        let sha = repo.pin("HEAD", &|| false)?;
        let empty = tempfile::tempdir()?;
        assert!(repo.materialize(&sha, empty.path(), &|| false).is_err());
        assert_eq!(std::fs::read_dir(empty.path())?.count(), 0);
        Ok(())
    }
}
