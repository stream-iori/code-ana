//! Presentation choices and delivery facts, independent of analysis and publication.
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

pub const PUBLIC_PROJECTION_VERSION: u32 = 14;
pub const DEFAULT_MAX_RECORDS: u32 = 100;
pub const DEFAULT_MAX_OUTPUT_BYTES: u64 = 32 * 1024;

/// Requested page size. Zero selects the public default in either transport.
#[derive(Debug, Clone, Copy)]
pub struct QueryPageLimits {
    pub max_records: u32,
    pub max_output_bytes: u64,
}

impl From<&crate::TaskInput> for QueryPageLimits {
    fn from(req: &crate::TaskInput) -> Self {
        Self {
            max_records: req.command.max_records,
            max_output_bytes: req.command.max_output_bytes,
        }
    }
}

impl From<&crate::OperationArgs> for QueryPageLimits {
    fn from(req: &crate::OperationArgs) -> Self {
        Self {
            max_records: req.max_records,
            max_output_bytes: req.max_output_bytes,
        }
    }
}

impl QueryPageLimits {
    pub fn records(self) -> Result<usize, crate::DomainError> {
        match self.max_records {
            0 => Ok(DEFAULT_MAX_RECORDS as usize),
            n @ 1..=10_000 => Ok(n as usize),
            _ => Err(crate::DomainError::new(
                crate::ErrorCode::RecordBudget,
                "maximum 10000",
            )),
        }
    }
    pub fn bytes(self) -> Result<usize, crate::DomainError> {
        match self.max_output_bytes {
            0 => Ok(DEFAULT_MAX_OUTPUT_BYTES as usize),
            n @ 2048.. => usize::try_from(n)
                .map_err(|_| crate::DomainError::new(crate::ErrorCode::OutputBudget, "")),
            _ => Err(crate::DomainError::new(
                crate::ErrorCode::OutputBudgetTooSmall,
                "",
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
    CompactText,
}
impl fmt::Display for OutputFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Text => "text",
            Self::Json => "json",
            Self::CompactText => "compact_text",
        })
    }
}
impl FromStr for OutputFormat {
    type Err = crate::DomainError;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "text" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "compact_text" => Ok(Self::CompactText),
            _ => Err(crate::DomainError::new(
                crate::ErrorCode::InvalidOutputFormat,
                value,
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryView {
    #[default]
    Ordinary,
    Count,
    Ids,
    Debug,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeliveryOptions {
    pub view: QueryView,
    pub format: Option<OutputFormat>,
    pub detail: Option<bool>,
    /// Explicit CLI fields, used only to validate restoration of a frozen request.
    pub supplied: Vec<String>,
    pub project_explicit: bool,
}
impl DeliveryOptions {
    pub fn format(&self) -> OutputFormat {
        self.format.unwrap_or_default()
    }
    pub fn detail(&self) -> bool {
        self.detail.unwrap_or(false)
    }
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
    pub fn normalize_identity(&mut self) {
        self.format = Some(self.format());
        self.detail = Some(self.detail());
        self.clear_presence();
    }
    pub fn clear_presence(&mut self) {
        self.supplied.clear();
        self.project_explicit = false;
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    #[default]
    Complete,
    Page,
    Partial,
    Failed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeliveryStatus {
    pub context: DeliveryContext,
    pub state: DeliveryState,
    pub projection_version: u32,
    pub returned: usize,
    pub offset: usize,
    pub range_known: bool,
    pub total: Option<usize>,
    pub strict_rejected: bool,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeliveryContext {
    pub format: OutputFormat,
    pub detail: bool,
    pub operation: crate::Operation,
    pub max_output_bytes: u64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}
impl DeliveryStatus {
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn omission_is_distinct_from_an_explicit_format() {
        let omitted = DeliveryOptions::default();
        let explicit = DeliveryOptions {
            format: Some(OutputFormat::Text),
            ..Default::default()
        };
        assert_eq!(omitted.format(), explicit.format());
        assert_ne!(omitted, explicit);
        assert!("yaml".parse::<OutputFormat>().is_err());
    }
    #[test]
    fn explicit_defaults_have_the_same_request_identity() {
        let mut omitted = DeliveryOptions::default();
        let mut explicit = DeliveryOptions {
            format: Some(OutputFormat::Text),
            detail: Some(false),
            supplied: vec!["format".into()],
            ..Default::default()
        };
        omitted.normalize_identity();
        explicit.normalize_identity();
        assert_eq!(omitted, explicit);
    }
    #[test]
    fn old_delivery_metadata_can_be_read() {
        let value: DeliveryStatus = serde_json::from_str("{}").unwrap();
        assert_eq!(value.projection_version, 0);
        assert_eq!(value.state, DeliveryState::Complete);
    }
}

#[cfg(test)]
mod page_limit_tests {
    use super::*;

    #[test]
    fn transport_and_executor_use_identical_page_boundaries() {
        for (records, bytes) in [(0, 0), (10_000, 2048), (10_001, 2047)] {
            let request = crate::TaskInput {
                command: crate::OperationArgs {
                    max_records: records,
                    max_output_bytes: bytes,
                    ..Default::default()
                },
                ..Default::default()
            };
            let query = crate::OperationArgs::from(&request);
            for limit in [
                QueryPageLimits::from(&request),
                QueryPageLimits::from(&query),
            ] {
                if records == 10_001 {
                    assert_eq!(
                        limit.records().unwrap_err().code,
                        crate::ErrorCode::RecordBudget
                    );
                    assert_eq!(
                        limit.bytes().unwrap_err().code,
                        crate::ErrorCode::OutputBudgetTooSmall
                    );
                } else {
                    assert_eq!(
                        limit.records().unwrap(),
                        if records == 0 {
                            DEFAULT_MAX_RECORDS as usize
                        } else {
                            10_000
                        }
                    );
                    assert_eq!(
                        limit.bytes().unwrap(),
                        if bytes == 0 {
                            DEFAULT_MAX_OUTPUT_BYTES as usize
                        } else {
                            2048
                        }
                    );
                }
            }
        }
    }
}
