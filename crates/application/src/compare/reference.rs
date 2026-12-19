//! Local verification references refer only to candidates in a committed receipt.
use super::{Comparison, ComparisonRow};
use crate::ports::repositories::ComparisonRepository;
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use codeana_model::compare::SavedVerification;
use codeana_model::{DomainError, ErrorCode, Record, TaskResult, now};
use sha2::{Digest, Sha256};

const TTL: u64 = 24 * 60 * 60;

fn namespace(store: &dyn ComparisonRepository) -> [u8; 4] {
    Sha256::digest(store.home().as_os_str().as_encoded_bytes())[..4]
        .try_into()
        .expect("namespace length")
}

pub(super) fn issue(store: &dyn ComparisonRepository, created: u64) -> String {
    let mut payload = [0; 28];
    payload[..4].copy_from_slice(&namespace(store));
    payload[4..12].copy_from_slice(&created.saturating_add(TTL).to_be_bytes());
    payload[12..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    format!("verify_{}", URL_SAFE_NO_PAD.encode(payload))
}

pub(super) fn load(
    store: &dyn ComparisonRepository,
    project: &str,
    token: &str,
) -> Result<SavedVerification> {
    let error = || DomainError::new(ErrorCode::VerifyRefInvalid, "");
    let encoded = token
        .strip_prefix("verify_")
        .filter(|value| value.len() == 38)
        .context(error())?;
    let data = URL_SAFE_NO_PAD.decode(encoded).context(error())?;
    ensure!(data.len() == 28, error());
    ensure!(
        data[..4] == namespace(store),
        DomainError::new(ErrorCode::VerifyRefWrongHome, "")
    );
    let expires = u64::from_be_bytes(data[4..12].try_into().expect("expiry length"));
    ensure!(
        expires > now(),
        DomainError::new(ErrorCode::VerifyRefExpired, "")
    );
    store.verification(token, project)
}

pub(super) fn retain(
    store: &dyn ComparisonRepository,
    comparison: &Comparison,
    result: &mut TaskResult,
    created: u64,
) -> Result<()> {
    let values: Vec<_> = result
        .output
        .records
        .iter()
        .filter_map(|row| {
            let Record::Compare(row) = row else {
                return None;
            };
            let ComparisonRow::File(file) = row.as_ref() else {
                return None;
            };
            Some((
                file.verify_ref.clone()?,
                SavedVerification {
                    created,
                    commits: comparison.page.commits.clone(),
                    revision: comparison.graph.revision.clone()?,
                    profile: comparison.graph.profile.clone()?,
                    verification: file.current.as_ref()?.verify_candidate.clone()?,
                },
            ))
        })
        .collect();
    if values.is_empty() {
        return Ok(());
    }
    if let Err(error) = store.put_verifications(&comparison.page.project, &values) {
        if codeana_contracts::diagnostics::error_code(&error)
            != ErrorCode::PageRetentionBudget.as_str()
        {
            return Err(error);
        }
        for row in &mut result.output.records {
            if let Record::Compare(row) = row
                && let ComparisonRow::File(file) = row.as_mut()
                && file.verify_ref.take().is_some()
            {
                file.reference_unavailable = true;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_storage::Store;

    #[test]
    fn references_reject_malformed_missing_expired_and_other_home_tokens() -> Result<()> {
        let first = tempfile::tempdir()?;
        let second = tempfile::tempdir()?;
        let store = Store::open(first.path())?;
        let foreign = Store::open(second.path())?;
        let token = issue(&store, now());
        let invalid = format!("verify_{}", "!".repeat(38));
        let expired = issue(&store, now() - TTL);
        for (home, reference, expected) in [
            (&store, "broken", ErrorCode::VerifyRefInvalid),
            (&store, invalid.as_str(), ErrorCode::VerifyRefInvalid),
            (&store, token.as_str(), ErrorCode::VerifyRefUnavailable),
            (&store, expired.as_str(), ErrorCode::VerifyRefExpired),
            (&foreign, token.as_str(), ErrorCode::VerifyRefWrongHome),
        ] {
            let failure = load(home, "project", reference).unwrap_err();
            assert_eq!(
                codeana_contracts::diagnostics::error_code(&failure),
                expected.as_str()
            );
        }
        Ok(())
    }
}
