//! Worker side of the daemon's task-owned batch spool.
use anyhow::{Result, ensure};
use codeana_graph_io::reader::open_owned_file;
use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    time::Duration,
};

pub const CAPABILITY: &str = "batch-checkpoints-v1";

pub struct Spool(PathBuf);

impl Spool {
    pub fn open(path: &str) -> Result<Option<Self>> {
        if path.is_empty() {
            return Ok(None);
        }
        let path = PathBuf::from(path);
        ensure!(
            path.is_absolute() && path.symlink_metadata()?.is_dir(),
            "INVALID_CHECKPOINT_SPOOL"
        );
        Ok(Some(Self(path)))
    }

    pub fn restore(&self, id: &str) -> Result<Option<File>> {
        let path = self.path(id, "restore")?;
        match path.symlink_metadata() {
            Ok(_) => Ok(Some(open_owned_file(&self.0, &path)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub fn hit(&self, id: &str, check: &dyn Fn() -> Result<()>) -> Result<()> {
        let signal = self.path(id, "hit")?;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&signal)?;
        wait(&signal, check)
    }

    pub fn save(
        &self,
        id: &str,
        check: &dyn Fn() -> Result<()>,
        write: impl FnOnce(&mut BufWriter<File>) -> Result<()>,
    ) -> Result<File> {
        let pending = self.path(id, "pending")?;
        let offer = self.path(id, "offer")?;
        let mut output = BufWriter::new(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&pending)?,
        );
        write(&mut output)?;
        output.flush()?;
        drop(output);
        let input = open_owned_file(&self.0, &pending)?;
        fs::rename(pending, &offer)?;
        wait(&offer, check)?;
        Ok(input)
    }

    fn path(&self, id: &str, extension: &str) -> Result<PathBuf> {
        ensure!(
            id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "INVALID_CHECKPOINT_ID"
        );
        Ok(self.0.join(format!("{id}.{extension}")))
    }
}

fn wait(path: &Path, check: &dyn Fn() -> Result<()>) -> Result<()> {
    while path.try_exists()? {
        check()?;
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}
