//! Map frozen sources to crate instances and verify each participating input once.

use anyhow::{Context, Result, ensure};
use codeana_contracts::performance::{Metric, measure};
use codeana_model::{
    AnalysisContext,
    rust::{AnalysisConfig, FrozenFile},
};
use std::{collections::BTreeMap, fs, io::Read, path::Path};

const MAX_SOURCE_BYTES: u64 = 8 << 20;

#[derive(Default)]
pub(super) struct FrozenSources<'a> {
    contents: BTreeMap<&'a Path, FrozenContent<'a>>,
}

struct FrozenContent<'a> {
    sha256: &'a str,
    remaining: usize,
    text: Option<String>,
}

impl<'a> FrozenSources<'a> {
    pub(super) fn group(
        config: &'a AnalysisConfig,
        cancelled: &dyn Fn() -> Result<()>,
    ) -> Result<(Vec<Vec<usize>>, Self)> {
        let crates: BTreeMap<_, _> = config
            .inputs
            .crates
            .iter()
            .enumerate()
            .map(|(index, input)| (input.id.as_str(), index))
            .collect();
        let mut files_by_crate = vec![Vec::new(); crates.len()];
        let mut sources = Self::default();
        for (file_index, file) in config.files.iter().enumerate() {
            cancelled()?;
            let mut exposures = 0;
            for membership in &file.crates {
                let Some(&crate_index) = crates.get(membership.as_str()) else {
                    continue;
                };
                let files = &mut files_by_crate[crate_index];
                // Preserve file order and visit each file once per crate.
                if files.last() != Some(&file_index) {
                    files.push(file_index);
                    exposures += 1;
                }
            }
            if exposures == 0 {
                continue;
            }
            let content = sources
                .contents
                .entry(file.input.as_path())
                .or_insert(FrozenContent {
                    sha256: &file.hash,
                    remaining: 0,
                    text: None,
                });
            ensure!(
                content.sha256 == file.hash,
                "RUST_INPUT_CHANGED: {}",
                file.path
            );
            content.remaining += exposures;
        }
        Ok((files_by_crate, sources))
    }

    pub(super) fn take(&mut self, file: &FrozenFile, budget: &AnalysisContext) -> Result<String> {
        let content = self
            .contents
            .get_mut(file.input.as_path())
            .context("RUST_FROZEN_SOURCE_MISSING")?;
        let source_bytes = match &content.text {
            Some(text) => text.len() as u64,
            None => fs::metadata(&file.input)?.len(),
        };
        ensure!(source_bytes <= MAX_SOURCE_BYTES, "RUST_SOURCE_BUDGET");
        // Each rust-analyzer virtual file owns its text, including repeated contents.
        budget.charge(
            1,
            1,
            source_bytes
                .saturating_add(file.path.len() as u64)
                .saturating_add(256),
        )?;
        let text = match content.text.take() {
            Some(text) => text,
            None => read_verified(file, source_bytes)?,
        };
        content.remaining -= 1;
        if content.remaining == 0 {
            return Ok(text);
        }
        let copy = text.clone();
        content.text = Some(text);
        Ok(copy)
    }
}

fn read_verified(file: &FrozenFile, source_bytes: u64) -> Result<String> {
    let mut bytes = Vec::with_capacity(source_bytes as usize + 1);
    measure(Metric::RustSourceRead, source_bytes, false, || {
        fs::File::open(&file.input)?
            .take(source_bytes + 1)
            .read_to_end(&mut bytes)
    })?;
    ensure!(
        bytes.len() as u64 == source_bytes,
        "RUST_INPUT_CHANGED: {}",
        file.path
    );
    let sha256 = measure(Metric::RustSourceVerify, source_bytes, false, || {
        codeana_model::hash(&bytes)
    });
    ensure!(sha256 == file.hash, "RUST_INPUT_CHANGED: {}", file.path);
    String::from_utf8(bytes).context("RUST_SOURCE_ENCODING")
}
