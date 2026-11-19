//! Owns the daemon's diagnostics queue, files, and shutdown flush.
use codeana_contracts::diagnostics::{self, Clock, Record, RecordSink, Trace};
use serde_json::json;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError, Sender, SyncSender},
    },
    time::{Duration, Instant},
};

const LOG_BYTES: u64 = 8 << 20;
const LOG_FILES: usize = 4;
const MAX_RECORD_BYTES: usize = 4096;
const QUEUE_RECORDS: usize = 1024;

struct Sink {
    generation: Arc<str>,
    send: SyncSender<Record>,
    dropped: AtomicU64,
    stopping: AtomicBool,
}
impl RecordSink for Sink {
    fn enqueue(&self, record: Record) {
        if self.stopping.load(Ordering::Acquire) || self.send.try_send(record).is_err() {
            self.dropped(1);
        }
    }

    fn dropped(&self, count: u64) {
        self.dropped.fetch_add(count, Ordering::Relaxed);
    }
}

pub struct LogWriter {
    sink: Arc<Sink>,
    finished: mpsc::Receiver<()>,
}
impl LogWriter {
    pub fn start(home: &Path, generation: &str) -> Option<Self> {
        let (send, receive) = mpsc::sync_channel(QUEUE_RECORDS);
        let (done, finished) = mpsc::channel();
        let sink = Arc::new(Sink {
            generation: Arc::from(generation),
            send,
            dropped: AtomicU64::new(0),
            stopping: AtomicBool::new(false),
        });
        let output = home.join("logs/daemon.jsonl");
        let home = home.to_owned();
        let writer = sink.clone();
        if std::thread::Builder::new()
            .name("diagnostics-writer".into())
            .spawn(move || {
                let _ = codeana_storage::test_fault(&home, "diagnostic_writer");
                write_records(output, writer, receive, done);
            })
            .is_err()
        {
            eprintln!("DIAGNOSTICS_WRITER_UNAVAILABLE");
            return None;
        }
        if !diagnostics::install(sink.generation.clone(), sink.clone()) {
            sink.stopping.store(true, Ordering::Release);
            return None;
        }
        Some(Self { sink, finished })
    }
}
impl Drop for LogWriter {
    fn drop(&mut self) {
        self.sink.stopping.store(true, Ordering::Release);
        if self.finished.recv_timeout(Duration::from_secs(1)).is_err() {
            eprintln!("DIAGNOSTICS_FLUSH_INCOMPLETE");
        }
    }
}

fn write_records(
    path: PathBuf,
    sink: Arc<Sink>,
    receive: mpsc::Receiver<Record>,
    done: Sender<()>,
) {
    let mut log = RotatingLog {
        path,
        limit: LOG_BYTES,
        file: None,
        bytes: 0,
        pending: Vec::new(),
        pending_count: 0,
    };
    let mut lost = 0;
    let mut reported_failure = false;
    let interval = Duration::from_millis(25);
    let mut flush_at = Instant::now() + interval;
    loop {
        match receive.recv_timeout(flush_at.saturating_duration_since(Instant::now())) {
            Ok(record) => match log.append(&record) {
                Ok(true) => reported_failure = false,
                Ok(false) => lost += 1,
                Err(_) => {
                    lost += 1;
                    lost += log.discard_batch();
                    if !reported_failure {
                        eprintln!("DIAGNOSTICS_WRITE_FAILED");
                        reported_failure = true;
                    }
                }
            },
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                if sink.stopping.load(Ordering::Acquire) {
                    break;
                }
            }
        }
        if Instant::now() >= flush_at || log.pending.len() >= 64 << 10 || log.pending_count >= 64 {
            if log.flush_batch().is_err() {
                lost += log.discard_batch();
                if !reported_failure {
                    eprintln!("DIAGNOSTICS_WRITE_FAILED");
                    reported_failure = true;
                }
            }
            flush_at = Instant::now() + interval;
        }
        lost += sink.dropped.swap(0, Ordering::Relaxed);
        if lost > 0 {
            if log.flush_batch().is_err() {
                lost += log.discard_batch();
            } else if log.loss(&sink.generation, lost).is_ok() {
                lost = 0;
            } else {
                log.discard_batch();
            }
        }
    }
    lost += sink.dropped.swap(0, Ordering::Relaxed);
    if (lost > 0 && log.loss(&sink.generation, lost).is_err()) || log.flush_batch().is_err() {
        eprintln!("DIAGNOSTICS_FLUSH_INCOMPLETE");
    }
    let _ = done.send(());
}

struct RotatingLog {
    path: PathBuf,
    limit: u64,
    file: Option<File>,
    bytes: u64,
    pending: Vec<u8>,
    pending_count: u64,
}
impl RotatingLog {
    fn open(&mut self) -> io::Result<()> {
        fs::create_dir_all(self.path.parent().expect("log directory"))?;
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .mode(0o600)
            .open(&self.path)?;
        self.bytes = file.metadata()?.len();
        if self.bytes != 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            file.read_exact(&mut last)?;
            if last != [b'\n'] {
                // Keep a killed writer's partial line detectable by the offline reader.
                file.write_all(b"\n")?;
                self.bytes += 1;
            }
        }
        self.file = Some(file);
        Ok(())
    }

    fn segment(&self, number: usize) -> PathBuf {
        self.path.with_extension(format!("jsonl.{number}"))
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.flush_batch()?;
        self.file.take();
        for number in (1..LOG_FILES - 1).rev() {
            optional_rename(&self.segment(number), &self.segment(number + 1))?;
        }
        optional_rename(&self.path, &self.segment(1))?;
        self.open()
    }

    fn append(&mut self, record: &Record) -> io::Result<bool> {
        let mut line = serde_json::to_vec(record)?;
        line.push(b'\n');
        if line.len() > MAX_RECORD_BYTES {
            return Ok(false);
        }
        if self.file.is_none() {
            self.open()?;
        }
        if self.bytes + line.len() as u64 > self.limit && self.bytes != 0 {
            self.rotate()?;
        }
        self.pending.extend_from_slice(&line);
        self.pending_count += 1;
        self.bytes += line.len() as u64;
        Ok(true)
    }

    fn flush_batch(&mut self) -> io::Result<()> {
        if !self.pending.is_empty() {
            self.file
                .as_mut()
                .expect("opened log")
                .write_all(&self.pending)?;
            self.pending.clear();
            self.pending_count = 0;
        }
        Ok(())
    }

    fn discard_batch(&mut self) -> u64 {
        self.file = None;
        self.pending.clear();
        std::mem::take(&mut self.pending_count)
    }

    fn loss(&mut self, generation: &Arc<str>, lost: u64) -> io::Result<()> {
        self.append(&Record::new(
            "daemon",
            Some(generation.clone()),
            &Trace::default(),
            "diagnostic_loss",
            None,
            Clock::start(),
            json!({"dropped": lost}),
        ))?;
        self.flush_batch()
    }
}

fn optional_rename(source: &Path, destination: &Path) -> io::Result<()> {
    match fs::rename(source, destination) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_model::new_id;
    use serde_json::Value;

    struct Directory(PathBuf);
    impl Directory {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(new_id("diagnostics-test"));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn rotation_keeps_four_segments_and_preserves_records() {
        let directory = Directory::new();
        let path = directory.0.join("daemon.jsonl");
        let mut log = RotatingLog {
            path: path.clone(),
            limit: 10,
            file: None,
            bytes: 0,
            pending: Vec::new(),
            pending_count: 0,
        };
        let generation = Arc::from("test-generation");
        for number in 0..6 {
            log.append(&Record::new(
                "daemon",
                Some(Arc::clone(&generation)),
                &Trace::default(),
                "daemon_ready",
                None,
                Clock::start(),
                json!({"number": number}),
            ))
            .unwrap();
        }
        log.flush_batch().unwrap();
        assert_eq!(fs::read_dir(&directory.0).unwrap().count(), LOG_FILES);
        for (number, file) in
            (2..=5)
                .rev()
                .zip([path.clone(), log.segment(1), log.segment(2), log.segment(3)])
        {
            let record: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
            assert_eq!(record["data"]["number"], number);
        }
    }

    #[test]
    fn queue_loss_is_reported_during_flush() {
        let directory = Directory::new();
        let path = directory.0.join("daemon.jsonl");
        let (send, receive) = mpsc::sync_channel(1);
        let (done, finished) = mpsc::channel();
        let sink = Arc::new(Sink {
            generation: Arc::from("test-generation"),
            send,
            dropped: AtomicU64::new(0),
            stopping: AtomicBool::new(false),
        });
        for _ in 0..2 {
            sink.enqueue(Record::new(
                "daemon",
                Some(sink.generation.clone()),
                &Trace::default(),
                "daemon_ready",
                None,
                Clock::start(),
                Value::Null,
            ));
        }
        sink.stopping.store(true, Ordering::Release);
        write_records(path.clone(), sink, receive, done);
        finished.recv().unwrap();
        let events: Vec<Value> = fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(events[0]["event"], "daemon_ready");
        assert_eq!(events[1]["event"], "diagnostic_loss");
        assert_eq!(events[1]["data"]["dropped"], 1);
    }
}
