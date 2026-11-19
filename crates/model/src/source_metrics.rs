//! Optional source work counters for a synchronous query or batch branch.
use std::cell::Cell;

#[derive(Clone, Copy, Default, serde::Serialize)]
pub struct SourceMetrics {
    pub reads: u64,
    pub bytes: u64,
    pub hashes: u64,
    pub positions: u64,
    pub cache_hits: u64,
}

thread_local! {
    static ACTIVE: Cell<Option<SourceMetrics>> = const { Cell::new(None) };
}

pub fn measure<T>(operation: impl FnOnce() -> T) -> (T, SourceMetrics) {
    struct Restore(Option<SourceMetrics>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE.set(self.0);
        }
    }
    let _restore = Restore(ACTIVE.replace(Some(SourceMetrics::default())));
    let result = operation();
    (result, ACTIVE.get().unwrap_or_default())
}

fn record(update: impl FnOnce(&mut SourceMetrics)) {
    if let Some(mut metrics) = ACTIVE.get() {
        update(&mut metrics);
        ACTIVE.set(Some(metrics));
    }
}

pub fn read(bytes: usize) {
    record(|metrics| {
        metrics.reads += 1;
        metrics.bytes += bytes as u64;
    });
}

pub fn hash(bytes: &[u8]) -> String {
    record(|metrics| metrics.hashes += 1);
    crate::hash(bytes)
}

pub fn positions() {
    record(|metrics| metrics.positions += 1);
}

pub fn hit() {
    record(|metrics| metrics.cache_hits += 1);
}

impl SourceMetrics {
    pub fn add(&mut self, other: Self) {
        self.reads += other.reads;
        self.bytes += other.bytes;
        self.hashes += other.hashes;
        self.positions += other.positions;
        self.cache_hits += other.cache_hits;
    }
}
