//! Private index connections share the task's cancellation checkpoint.
use super::{ReadContext, RevisionLease, Store};
use anyhow::Result;
use codeana_model::{DomainError, ErrorCode};
use rusqlite::Connection;
use rusqlite::{OpenFlags, ffi};
use std::path::Path;
use std::{cell::RefCell, marker::PhantomData, ops::Deref, panic::AssertUnwindSafe};

pub(crate) struct Scope<'a> {
    check: &'a dyn Fn() -> Result<()>,
    interrupted: RefCell<Option<anyhow::Error>>,
}

impl<'a> Scope<'a> {
    pub fn new(check: &'a dyn Fn() -> Result<()>) -> Self {
        Self {
            check,
            interrupted: RefCell::new(None),
        }
    }

    pub fn check(&self) -> Result<()> {
        (self.check)()
    }

    pub fn result<T>(&self, result: Result<T>) -> Result<T> {
        if let Some(error) = self.interrupted.borrow_mut().take() {
            return Err(error);
        }
        result.map_err(disk_error)
    }

    pub fn with_reader<T>(
        &self,
        store: &Store,
        id: &str,
        read: impl FnOnce(&ReadContext) -> Result<T>,
    ) -> Result<T> {
        self.check()?;
        let (revision, pin) = store.pin_revision(id, None)?;
        let path = store.graph_path(&revision.target);
        let db = self.connect(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let reader = store.reader_from_connection(
            RevisionLease::new(revision, pin),
            db.inner,
            None,
            None,
        )?;
        self.result(read(&reader))
    }

    pub fn open(&self, path: &Path) -> Result<Database<'_>> {
        self.connect(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )
    }

    fn connect(&self, path: &Path, flags: OpenFlags) -> Result<Database<'_>> {
        let inner = Connection::open_with_flags(
            path,
            flags | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI,
        )?;
        // SAFETY: the connection borrows this scope and SQLite calls the callback
        // on the connection's owner thread. The baseline reader is callback-local.
        unsafe {
            ffi::sqlite3_progress_handler(
                inner.handle(),
                4096,
                Some(progress),
                (self as *const Self).cast_mut().cast(),
            );
        }
        Ok(Database {
            inner,
            _scope: PhantomData,
        })
    }
}

pub(super) fn disk_error(error: anyhow::Error) -> anyhow::Error {
    let sqlite_full = matches!(
        error.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::SqliteFailure(code, _)) if code.code == rusqlite::ErrorCode::DiskFull
    );
    let device_full = error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|io| io.raw_os_error() == Some(libc::ENOSPC));
    if sqlite_full || device_full {
        error.context(DomainError::new(
            ErrorCode::DiskFull,
            "index storage is full",
        ))
    } else {
        error
    }
}

unsafe extern "C" fn progress(data: *mut std::ffi::c_void) -> std::ffi::c_int {
    // SAFETY: the registered pointer is a live, immovable Scope while SQLite runs.
    let scope = unsafe { &*data.cast::<Scope<'_>>() };
    // Last-resort FFI boundary: unwinding into SQLite is forbidden. Interrupt the
    // statement on panic, never report success or resume this check.
    std::panic::catch_unwind(AssertUnwindSafe(|| {
        if let Err(error) = scope.check() {
            scope.interrupted.replace(Some(error));
            1
        } else {
            0
        }
    }))
    .unwrap_or(1)
}

pub(crate) struct Database<'a> {
    inner: Connection,
    _scope: PhantomData<&'a Scope<'a>>,
}

impl Deref for Database<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.inner
    }
}

pub(super) fn read_only_uri(path: &Path) -> String {
    use std::fmt::Write;
    let mut uri = String::from("file:");
    for &byte in path.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            write!(&mut uri, "%{byte:02X}").unwrap();
        }
    }
    uri.push_str("?mode=ro");
    uri
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn enospc_preserves_its_storage_failure_code() {
        let error = disk_error(std::io::Error::from_raw_os_error(libc::ENOSPC).into());
        assert_eq!(
            error.downcast_ref::<DomainError>().unwrap().code,
            ErrorCode::DiskFull
        );
    }

    #[test]
    fn long_statement_stops_at_cancellation_checkpoint() -> Result<()> {
        let calls = Cell::new(0);
        let check = || {
            calls.set(calls.get() + 1);
            Err(DomainError::new(ErrorCode::Cancelled, "").into())
        };
        let scope = Scope::new(&check);
        let db = scope.open(Path::new(":memory:"))?;
        let result = db.execute_batch("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<100000) SELECT sum(x) FROM n;");
        let failure = scope.result(result.map_err(Into::into)).unwrap_err();
        assert_eq!(
            failure.downcast_ref::<DomainError>().unwrap().code,
            ErrorCode::Cancelled
        );
        assert_eq!(calls.get(), 1);
        Ok(())
    }
}
