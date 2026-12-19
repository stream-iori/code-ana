//! Bounded, read-only filesystem observations shared by preparation and capture.
use anyhow::{Context, Result, ensure};
use std::{
    ffi::{CStr, CString, OsStr},
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
};

/// Read entry metadata relative to an open parent without following the final symlink.
pub fn symlink_metadata_at(parent: &File, name: &CStr) -> io::Result<libc::stat> {
    let mut value = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: borrowed live directory, valid C string, writable stat storage.
    if unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name.as_ptr(),
            value.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatat returned success and initialized the output struct.
    Ok(unsafe { value.assume_init() })
}
/// An independent directory cursor. Duplicating a descriptor would share offsets.
pub struct Directory(*mut libc::DIR);

impl Directory {
    pub fn open(parent: &File) -> io::Result<Self> {
        // SAFETY: the parent is borrowed, "." is NUL terminated and no creation mode is needed.
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                c".".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a fresh descriptor. The error case returned above.
        Self::from_fd(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn from_fd(fd: OwnedFd) -> io::Result<Self> {
        // SAFETY: the valid descriptor is solely owned here. On failure fd is
        // still owned here and drops normally. Success transfers it to closedir.
        let stream = unsafe { libc::fdopendir(fd.as_raw_fd()) };
        if stream.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _ = fd.into_raw_fd();
        Ok(Self(stream))
    }

    /// The returned name borrows this cursor until the next read, including "." and "..".
    pub fn read_name(&mut self) -> io::Result<Option<&CStr>> {
        #[cfg(target_os = "macos")]
        // SAFETY: __error points to this thread's writable errno slot.
        unsafe {
            *libc::__error() = 0
        };
        #[cfg(target_os = "linux")]
        // SAFETY: __errno_location points to this thread's writable errno slot.
        unsafe {
            *libc::__errno_location() = 0
        };
        // SAFETY: the stream stays open and this mutable borrow excludes other reads.
        let entry = unsafe { libc::readdir(self.0) };
        if entry.is_null() {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(0) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        // SAFETY: d_name is NUL terminated and valid until another read or closedir.
        Ok(Some(unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }))
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        // SAFETY: this cursor uniquely owns a successful fdopendir result.
        unsafe { libc::closedir(self.0) };
    }
}

fn same(a: &libc::stat, b: &libc::stat) -> bool {
    a.st_dev == b.st_dev && a.st_ino == b.st_ino
}

/// Observe the volume containing an existing named entry. Unlike an executable
/// path probe, the caller's anchored parent is on the target filesystem. Two
/// differently cased hardlinks must not be mistaken for a case-insensitive FS.
pub fn case_sensitive(
    parent: &File,
    name: &OsStr,
    mut charge: impl FnMut(u64, u64) -> Result<()>,
) -> Result<bool> {
    let bytes = name.as_bytes();
    ensure!(
        bytes.len() <= 4096 && !bytes.contains(&b'/'),
        "INPUT_CASE_PROBE_NAME"
    );
    charge(1, bytes.len() as u64 * 4 + 512)?;
    let original = CString::new(bytes)?;
    let first = symlink_metadata_at(parent, &original)?;
    let Some(offset) = bytes.iter().position(u8::is_ascii_alphabetic) else {
        anyhow::bail!("INPUT_CASE_PROBE_ASCII_ENTRY_REQUIRED")
    };
    let mut swapped = bytes.to_vec();
    swapped[offset] ^= 32;
    let swapped = CString::new(swapped)?;
    charge(1, 0)?;
    let candidate = match symlink_metadata_at(parent, &swapped) {
        Ok(other) => other,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error.into()),
    };
    if !same(&first, &candidate) {
        return Ok(true);
    }
    charge(1, 8192)?;
    let mut stream = Directory::open(parent)?;
    let mut original_seen = false;
    let mut swapped_seen = false;
    for _ in 0..100_000 {
        // Fund the next bounded OS entry before inspecting/allocating its name.
        charge(1, 512)?;
        let Some(entry) = stream.read_name()? else {
            ensure!(original_seen, "INPUT_CASE_PROBE_CHANGED");
            charge(2, 0)?;
            ensure!(
                same(&first, &symlink_metadata_at(parent, &original)?)
                    && same(&candidate, &symlink_metadata_at(parent, &swapped)?),
                "INPUT_CASE_PROBE_CHANGED"
            );
            return Ok(swapped_seen);
        };
        original_seen |= entry == original.as_c_str();
        swapped_seen |= entry == swapped.as_c_str();
    }
    anyhow::bail!("INPUT_CASE_PROBE_ENTRY_LIMIT")
}

pub fn case_sensitive_path(
    path: &std::path::Path,
    charge: impl FnMut(u64, u64) -> Result<()>,
) -> Result<bool> {
    use std::os::unix::fs::OpenOptionsExt;
    let parent = path.parent().context("INPUT_CASE_PROBE_PARENT")?;
    let parent = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(parent)?;
    case_sensitive(
        &parent,
        path.file_name().context("INPUT_CASE_PROBE_NAME")?,
        charge,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursors_on_one_anchor_do_not_share_offsets() -> Result<()> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("entry"), b"x")?;
        let parent = File::open(root.path())?;
        let mut first = Directory::open(&parent)?;
        let mut second = Directory::open(&parent)?;
        let mut found = false;
        while let Some(name) = first.read_name()? {
            assert_eq!(second.read_name()?, Some(name));
            found |= name == c"entry";
        }
        assert!(found && second.read_name()?.is_none());
        let file = File::open(root.path().join("entry"))?;
        assert!(Directory::open(&file).is_err());
        assert!(
            matches!(Directory::from_fd(file.into()), Err(err) if err.kind()==io::ErrorKind::NotADirectory)
        );
        Ok(())
    }

    #[test]
    fn probe_uses_target_volume_and_never_mistakes_two_hardlinks_for_case_folding() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("Case.json");
        std::fs::write(&path, b"{}")?;
        let initial = case_sensitive_path(&path, |_, _| Ok(()))?;
        let other = root.path().join("case.json");
        if initial {
            std::fs::hard_link(&path, &other)?;
            assert!(case_sensitive_path(&path, |_, _| Ok(()))?);
        } else {
            assert!(std::fs::hard_link(&path, &other).is_err());
            assert!(!case_sensitive_path(&path, |_, _| Ok(()))?);
        }
        Ok(())
    }
    #[test]
    fn metadata_work_is_refused_before_directory_enumeration() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("Case.json");
        std::fs::write(&path, b"{}")?;
        assert!(case_sensitive_path(&path, |_, _| anyhow::bail!("quota")).is_err());
        assert_eq!(std::fs::read(path)?, b"{}");
        Ok(())
    }
}
