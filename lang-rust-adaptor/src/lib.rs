//! Rust source analysis over frozen inputs. No Cargo or target-code execution.
pub const ADAPTER_VERSION: &str = "rust-analyzer-0.0.349-codeana-6-comments";
mod comments;
pub mod declarations;
mod extract;
mod facade;
pub use extract::{Analysis, Declaration, Relation, analyze, analyze_with_context};
pub use extract::{Batch, analyze_with_batches, checkpoint_batches};
pub mod incremental;

pub mod records;
