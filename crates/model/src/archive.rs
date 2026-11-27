use crate::{Manifest, SourceUnit};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ArchiveStats {
    pub archived_instances: usize,
    pub omitted_instances: usize,
    pub archived_input_bytes: u64,
    pub omitted_input_bytes: u64,
}

/// Paths present in the input manifest whose bytes are only needed during analysis.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SourceArchive(BTreeMap<String, BTreeSet<String>>);

impl SourceArchive {
    pub fn is_full(&self) -> bool {
        self.0.is_empty()
    }

    pub fn contains(&self, source: &SourceUnit) -> bool {
        !self
            .0
            .get(&source.path)
            .is_some_and(|worlds| worlds.contains(&source.world))
    }

    pub fn omit(&mut self, source: &SourceUnit) {
        self.0
            .entry(source.path.clone())
            .or_default()
            .insert(source.world.clone());
    }

    pub fn include(&mut self, path: &str, world: &str) {
        if world.is_empty() {
            self.0.remove(path);
        } else if let Some(worlds) = self.0.get_mut(path) {
            worlds.remove(world);
            if worlds.is_empty() {
                self.0.remove(path);
            }
        }
    }

    pub fn files<'a>(&'a self, manifest: &'a Manifest) -> impl Iterator<Item = &'a SourceUnit> {
        manifest.files.iter().filter(|source| self.contains(source))
    }

    pub fn stats(&self, manifest: &Manifest) -> ArchiveStats {
        let mut stats = ArchiveStats::default();
        let mut archived = BTreeMap::new();
        let mut omitted = BTreeMap::new();
        for source in &manifest.files {
            if self.contains(source) {
                stats.archived_instances += 1;
                archived.insert(&source.hash, source.size);
            } else {
                stats.omitted_instances += 1;
                omitted.insert(&source.hash, source.size);
            }
        }
        stats.archived_input_bytes = archived.values().sum();
        stats.omitted_input_bytes = omitted
            .into_iter()
            .filter_map(|(hash, size)| (!archived.contains_key(hash)).then_some(size))
            .sum();
        stats
    }
}
