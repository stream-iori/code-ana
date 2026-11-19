//! Task-owned cumulative accounts and remote-usage reconciliation.
use crate::{
    AnalysisAllocation, AnalysisBackend, AnalysisContext, AnalysisFailure, AnalysisLimits,
    AnalysisUsage, allocate_analysis,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Instant};

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IndexAccountingMode {
    #[default]
    Enforced,
    MeterOnly,
}
impl IndexAccountingMode {
    pub fn counter_limits(self, limits: AnalysisLimits) -> AnalysisLimits {
        match self {
            Self::Enforced => limits,
            Self::MeterOnly => AnalysisLimits {
                // Java's existing wire contract uses signed 64-bit counters.
                max_work: i64::MAX as u64,
                max_nodes: i64::MAX as u64,
                max_payload_bytes: i64::MAX as u64,
                max_depth: limits.max_depth,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnalysisGrant {
    pub id: String,
    pub language: AnalysisBackend,
    pub limits: AnalysisLimits,
}
/// One worker task, including retries. A new attempt cannot replace its grant,
/// reset counters, remove its deadline, or extend the original deadline.
#[derive(Default)]
pub struct AnalysisTaskMeter {
    active: Option<(Option<AnalysisGrant>, AnalysisContext)>,
}
impl AnalysisTaskMeter {
    pub fn active(&self) -> Option<(Option<AnalysisGrant>, AnalysisContext)> {
        self.active.clone()
    }
    pub fn resume(
        &mut self,
        grant: &Option<AnalysisGrant>,
        remaining_ms: u64,
    ) -> Result<AnalysisContext, AnalysisFailure> {
        if remaining_ms > crate::MAX_TASK_DEADLINE_SECONDS * 1000 {
            return Err(AnalysisFailure::InvalidUsage);
        }
        let deadline = if remaining_ms == 0 {
            None
        } else {
            Some(
                Instant::now()
                    .checked_add(std::time::Duration::from_millis(remaining_ms))
                    .ok_or(AnalysisFailure::InvalidUsage)?,
            )
        };
        if let Some((previous, context)) = &self.active {
            if previous != grant {
                return Err(AnalysisFailure::InvalidUsage);
            }
            if let Some(deadline) = deadline {
                context.tighten_deadline(deadline)?;
            }
            context.checkpoint()?;
            return Ok(context.clone());
        }
        let limits = grant.as_ref().ok_or(AnalysisFailure::InvalidUsage)?.limits;
        let context = AnalysisContext::new(limits, deadline)?;
        self.active = Some((grant.clone(), context.clone()));
        Ok(context)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GrantState {
    Reserved,
    Running,
    Complete,
    Failed,
    Unknown,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisGrantSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    pub grant: AnalysisGrant,
    pub state: GrantState,
    pub usage: Option<AnalysisUsage>,
}
struct LanguageReservation {
    allocation: AnalysisAllocation,
    host: AnalysisContext,
    workers: BTreeMap<String, AnalysisGrantSnapshot>,
}
pub struct AnalysisCoordinator {
    limits: AnalysisLimits,
    admission: AnalysisUsage,
    shared_host: Option<AnalysisContext>,
    languages: BTreeMap<AnalysisBackend, LanguageReservation>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisCoordinatorSnapshot {
    pub limits: AnalysisLimits,
    pub admission: AnalysisUsage,
    pub known_usage: AnalysisUsage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_host_usage: Option<AnalysisUsage>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub counters_saturated: bool,
    pub languages: Vec<AnalysisBackendSnapshot>,
    pub complete: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisBackendSnapshot {
    pub allocation: AnalysisAllocation,
    pub host_usage: AnalysisUsage,
    pub workers: Vec<AnalysisGrantSnapshot>,
}
impl AnalysisCoordinator {
    pub fn new(
        task_id: &str,
        limits: AnalysisLimits,
        admission: AnalysisUsage,
        languages: &[AnalysisBackend],
        deadline: Option<Instant>,
    ) -> Result<Self, AnalysisFailure> {
        Self::with_mode(
            task_id,
            IndexAccountingMode::Enforced,
            limits,
            admission,
            languages,
            deadline,
        )
    }
    pub fn with_mode(
        task_id: &str,
        mode: IndexAccountingMode,
        limits: AnalysisLimits,
        admission: AnalysisUsage,
        languages: &[AnalysisBackend],
        deadline: Option<Instant>,
    ) -> Result<Self, AnalysisFailure> {
        if task_id.is_empty() {
            return Err(AnalysisFailure::InvalidUsage);
        }
        limits.validate()?;
        let limits = mode.counter_limits(limits);
        let (plan, shared_host) = match mode {
            IndexAccountingMode::Enforced => {
                (allocate_analysis(limits, &admission, languages)?, None)
            }
            IndexAccountingMode::MeterOnly => {
                validate_usage(&admission, limits)?;
                if let Some(failure) = &admission.failure {
                    return Err(failure.clone());
                }
                let unique: std::collections::BTreeSet<_> = languages.iter().copied().collect();
                if unique.len() != languages.len() {
                    return Err(AnalysisFailure::InvalidUsage);
                }
                (
                    unique
                        .into_iter()
                        .map(|language| AnalysisAllocation {
                            language,
                            total: limits,
                            host: limits,
                            worker: limits,
                        })
                        .collect(),
                    Some(AnalysisContext::new(limits, deadline)?),
                )
            }
        };
        let mut slots = BTreeMap::new();
        for allocation in plan {
            let language = allocation.language;
            let host = AnalysisContext::new(allocation.host, deadline)?;
            let grant = AnalysisGrant {
                id: format!("{task_id}/{language:?}/worker"),
                language,
                limits: allocation.worker,
            };
            slots.insert(
                language,
                LanguageReservation {
                    allocation,
                    host,
                    workers: BTreeMap::from([(
                        String::new(),
                        AnalysisGrantSnapshot {
                            phase: None,
                            grant,
                            state: GrantState::Reserved,
                            usage: None,
                        },
                    )]),
                },
            );
        }
        Ok(Self {
            limits,
            admission,
            shared_host,
            languages: slots,
        })
    }
    pub fn shared_host(&self) -> Option<AnalysisContext> {
        self.shared_host.clone()
    }
    pub fn host(&self, language: AnalysisBackend) -> Result<AnalysisContext, AnalysisFailure> {
        self.languages
            .get(&language)
            .map(|s| s.host.clone())
            .ok_or(AnalysisFailure::InvalidUsage)
    }
    /// Existing cumulative host accounts, including their cancellation/deadline state.
    pub fn hosts(&self) -> BTreeMap<AnalysisBackend, AnalysisContext> {
        self.languages
            .iter()
            .map(|(language, slot)| (*language, slot.host.clone()))
            .collect()
    }
    /// Freeze all concurrent instances before any quota is issued.
    pub fn configure_instances(
        &mut self,
        language: AnalysisBackend,
        ids: &[String],
    ) -> Result<(), AnalysisFailure> {
        let slot = self
            .languages
            .get_mut(&language)
            .ok_or(AnalysisFailure::InvalidUsage)?;
        if ids.is_empty()
            || slot.workers.len() != 1
            || !slot.workers.contains_key("")
            || slot
                .workers
                .values()
                .any(|w| w.state != GrantState::Reserved)
        {
            return Err(AnalysisFailure::InvalidUsage);
        }
        let count = ids.len() as u64;
        let total = slot.allocation.worker;
        let meter_only = self.shared_host.is_some();
        if !meter_only {
            for (resource, limit) in [
                ("work", total.max_work),
                ("nodes", total.max_nodes),
                ("payload_bytes", total.max_payload_bytes),
            ] {
                if limit < count {
                    let failure = AnalysisFailure::Limit {
                        resource: resource.into(),
                        limit,
                        used: 0,
                        requested: count,
                    };
                    slot.host.fail(failure.clone());
                    return Err(failure);
                }
            }
        }
        let base = &slot.workers.values().next().unwrap().grant.id;
        let bytes = ids.iter().fold(0u64, |n, id| {
            n.saturating_add(id.len() as u64)
                .saturating_add(base.len() as u64)
                .saturating_add(512)
        });
        slot.host.charge(count, count, bytes)?;
        let ordered = ids.iter().collect::<std::collections::BTreeSet<_>>();
        if ordered.len() != ids.len() || ordered.iter().any(|id| id.is_empty()) {
            return Err(AnalysisFailure::InvalidUsage);
        }
        let part = |n: u64, i: u64| {
            if meter_only {
                n
            } else {
                n / count + u64::from(i < n % count)
            }
        };
        let mut workers = BTreeMap::new();
        for (i, id) in ordered.into_iter().enumerate() {
            let limits = AnalysisLimits {
                max_work: part(total.max_work, i as u64),
                max_nodes: part(total.max_nodes, i as u64),
                max_payload_bytes: part(total.max_payload_bytes, i as u64),
                max_depth: total.max_depth,
            };
            let grant = AnalysisGrant {
                id: format!("{base}/instance/{id}"),
                language,
                limits,
            };
            workers.insert(
                id.clone(),
                AnalysisGrantSnapshot {
                    grant,
                    state: GrantState::Reserved,
                    usage: None,
                    phase: None,
                },
            );
        }
        slot.workers = workers;
        Ok(())
    }
    pub fn issue(&mut self, language: AnalysisBackend) -> Result<AnalysisGrant, AnalysisFailure> {
        self.issue_instance(language, "")
    }
    /// A host-proven nonexecuting unit consumes no worker usage and never releases
    /// its static share to another unit or a later attempt.
    pub fn retire_reserved(
        &mut self,
        language: AnalysisBackend,
        instance: &str,
    ) -> Result<(), AnalysisFailure> {
        let remote = self
            .languages
            .get_mut(&language)
            .and_then(|s| s.workers.get_mut(instance))
            .ok_or(AnalysisFailure::InvalidUsage)?;
        if remote.state != GrantState::Reserved {
            return Err(AnalysisFailure::InvalidUsage);
        }
        remote.state = GrantState::Complete;
        remote.usage = Some(AnalysisUsage::default());
        Ok(())
    }
    pub fn issue_instance(
        &mut self,
        language: AnalysisBackend,
        instance: &str,
    ) -> Result<AnalysisGrant, AnalysisFailure> {
        let slot = self
            .languages
            .get_mut(&language)
            .ok_or(AnalysisFailure::InvalidUsage)?;
        slot.host.checkpoint()?;
        let worker = slot
            .workers
            .get_mut(instance)
            .ok_or(AnalysisFailure::InvalidUsage)?;
        if worker.state != GrantState::Reserved {
            return Err(AnalysisFailure::InvalidUsage);
        }
        worker.state = GrantState::Running;
        Ok(worker.grant.clone())
    }
    fn remote_mut(
        &mut self,
        grant: &AnalysisGrant,
    ) -> Result<&mut AnalysisGrantSnapshot, AnalysisFailure> {
        self.languages
            .get_mut(&grant.language)
            .and_then(|s| s.workers.values_mut().find(|r| r.grant == *grant))
            .ok_or(AnalysisFailure::InvalidUsage)
    }
    /// A duplicate exact terminal is idempotent; different or stale updates are rejected.
    pub fn reconcile(
        &mut self,
        grant: &AnalysisGrant,
        usage: AnalysisUsage,
        terminal: bool,
    ) -> Result<(), AnalysisFailure> {
        let remote = self.remote_mut(grant)?;
        validate_usage(&usage, grant.limits)?;
        let next = if !terminal {
            GrantState::Running
        } else if usage.failure.is_some() {
            GrantState::Failed
        } else {
            GrantState::Complete
        };
        if matches!(remote.state, GrantState::Complete | GrantState::Failed) {
            return if terminal && remote.state == next && remote.usage.as_ref() == Some(&usage) {
                Ok(())
            } else {
                Err(AnalysisFailure::InvalidUsage)
            };
        }
        if remote.state != GrantState::Running {
            return Err(AnalysisFailure::InvalidUsage);
        }
        if let Some(old) = &remote.usage
            && (usage.work < old.work
                || usage.nodes < old.nodes
                || usage.payload_bytes < old.payload_bytes
                || usage.max_depth < old.max_depth
                || old.failure.is_some() && usage.failure != old.failure)
        {
            return Err(AnalysisFailure::InvalidUsage);
        }
        remote.usage = Some(usage);
        remote.state = next;
        Ok(())
    }
    /// A failed attempt can have valid usage without a resource failure (e.g. IO).
    pub fn reconcile_failure(
        &mut self,
        grant: &AnalysisGrant,
        usage: AnalysisUsage,
    ) -> Result<(), AnalysisFailure> {
        if self
            .languages
            .get(&grant.language)
            .and_then(|s| s.workers.values().find(|w| w.grant == *grant))
            .is_some_and(|w| w.state == GrantState::Failed && w.usage.as_ref() == Some(&usage))
        {
            return Ok(());
        }
        self.reconcile(grant, usage, false)?;
        self.remote_mut(grant)?.state = GrantState::Failed;
        Ok(())
    }
    pub fn record_phase(
        &mut self,
        grant: &AnalysisGrant,
        phase: &str,
    ) -> Result<(), AnalysisFailure> {
        if !valid_analysis_phase(phase) {
            return Err(AnalysisFailure::InvalidUsage);
        }
        let remote = self.remote_mut(grant)?;
        if matches!(remote.state, GrantState::Reserved | GrantState::Unknown) {
            return Err(AnalysisFailure::InvalidUsage);
        }
        remote.phase = Some(phase.into());
        Ok(())
    }
    pub fn lost(&mut self, language: AnalysisBackend) -> Result<(), AnalysisFailure> {
        let grant = self
            .languages
            .get(&language)
            .and_then(|s| s.workers.get(""))
            .ok_or(AnalysisFailure::InvalidUsage)?
            .grant
            .clone();
        self.lost_grant(&grant)
    }
    pub fn lost_grant(&mut self, grant: &AnalysisGrant) -> Result<(), AnalysisFailure> {
        let remote = self.remote_mut(grant)?;
        if remote.state != GrantState::Running {
            return Err(AnalysisFailure::InvalidUsage);
        }
        remote.state = GrantState::Unknown;
        self.languages.get(&grant.language).unwrap().host.cancel();
        Ok(())
    }
    pub fn cancel(&self) {
        if let Some(host) = &self.shared_host {
            host.cancel();
        }
        for slot in self.languages.values() {
            slot.host.cancel();
        }
    }
    /// Reservations are not added to consumption. Unknown final usage stays explicit.
    pub fn snapshot(&self) -> AnalysisCoordinatorSnapshot {
        let mut total = self.admission.clone();
        let mut complete = total.failure.is_none();
        let mut counters_saturated = false;
        let shared_host_usage = self.shared_host.as_ref().map(AnalysisContext::usage);
        if let Some(shared) = &shared_host_usage {
            counters_saturated |= add_usage(&mut total, shared);
            complete &= shared.failure.is_none();
        }
        let mut languages = Vec::new();
        for slot in self.languages.values() {
            let host = slot.host.usage();
            counters_saturated |= add_usage(&mut total, &host);
            let workers = slot.workers.values().cloned().collect::<Vec<_>>();
            for worker in &workers {
                if let Some(remote) = &worker.usage {
                    counters_saturated |= add_usage(&mut total, remote);
                }
                complete &= worker.state == GrantState::Complete;
            }
            complete &= host.failure.is_none();
            languages.push(AnalysisBackendSnapshot {
                allocation: slot.allocation.clone(),
                host_usage: host,
                workers,
            });
        }
        AnalysisCoordinatorSnapshot {
            limits: self.limits,
            admission: self.admission.clone(),
            known_usage: total,
            shared_host_usage,
            counters_saturated,
            languages,
            complete,
        }
    }
}
pub fn valid_analysis_phase(phase: &str) -> bool {
    matches!(
        phase,
        "discover"
            | "reused"
            | "input_decode"
            | "backend"
            | "extract"
            | "incremental"
            | "records"
            | "archive"
            | "receiver"
    )
}
fn add_usage(total: &mut AnalysisUsage, value: &AnalysisUsage) -> bool {
    // Metered accounts each fit in the wire counter range, while their sum may not.
    let mut saturated = false;
    for (counter, added) in [
        (&mut total.work, value.work),
        (&mut total.nodes, value.nodes),
        (&mut total.payload_bytes, value.payload_bytes),
    ] {
        *counter = counter.checked_add(added).unwrap_or_else(|| {
            saturated = true;
            u64::MAX
        });
    }
    total.max_depth = total.max_depth.max(value.max_depth);
    if total.failure.is_none() {
        total.failure = value.failure.clone();
    }
    saturated
}
pub(crate) fn validate_usage(
    usage: &AnalysisUsage,
    limits: AnalysisLimits,
) -> Result<(), AnalysisFailure> {
    if usage.work > limits.max_work
        || usage.nodes > limits.max_nodes
        || usage.payload_bytes > limits.max_payload_bytes
        || usage.max_depth > limits.max_depth
    {
        return Err(AnalysisFailure::InvalidUsage);
    }
    if let Some(AnalysisFailure::Limit {
        resource,
        limit,
        used,
        requested,
    }) = &usage.failure
    {
        let maximum = match resource.as_str() {
            "work" => limits.max_work,
            "nodes" => limits.max_nodes,
            "payload_bytes" => limits.max_payload_bytes,
            "depth" => limits.max_depth as u64,
            _ => return Err(AnalysisFailure::InvalidUsage),
        };
        if *limit > maximum || *used > *limit || *requested <= limit.saturating_sub(*used) {
            return Err(AnalysisFailure::InvalidUsage);
        }
    }
    if matches!(
        usage.failure,
        Some(AnalysisFailure::InvalidLimits | AnalysisFailure::InvalidUsage)
    ) {
        return Err(AnalysisFailure::InvalidUsage);
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn metered_accounts_keep_their_counters_without_partitions_or_duplicate_usage() {
        let java = AnalysisBackend::Java;
        let script = AnalysisBackend::TypeScript;
        let limits = AnalysisLimits::default();
        let payload = |payload_bytes| AnalysisUsage {
            payload_bytes,
            ..Default::default()
        };
        let mut coordinator = AnalysisCoordinator::with_mode(
            "task",
            IndexAccountingMode::MeterOnly,
            limits,
            payload(12),
            &[java, script],
            None,
        )
        .unwrap();
        coordinator
            .configure_instances(script, &["a".into(), "b".into()])
            .unwrap();
        let first = coordinator.issue_instance(script, "a").unwrap();
        let second = coordinator.issue_instance(script, "b").unwrap();
        let java_worker = coordinator.issue(java).unwrap();
        assert_eq!(first.limits, second.limits);
        assert_eq!(first.limits, java_worker.limits);
        assert_eq!(first.limits.max_depth, limits.max_depth);
        assert_eq!(first.limits.max_payload_bytes, i64::MAX as u64);

        let old_ceiling = limits.max_payload_bytes;
        let shared = coordinator.shared_host().unwrap();
        shared.charge(1, 0, old_ceiling).unwrap();
        let receiver = coordinator.host(java).unwrap();
        let already_charged = receiver.usage().payload_bytes;
        receiver.charge(1, 0, old_ceiling).unwrap();
        coordinator
            .reconcile(&first, payload(old_ceiling), true)
            .unwrap();
        coordinator
            .reconcile(&first, payload(old_ceiling), true)
            .unwrap();
        coordinator.reconcile(&second, payload(15), false).unwrap();
        coordinator.lost_grant(&second).unwrap();
        coordinator
            .reconcile(&java_worker, payload(17), true)
            .unwrap();
        let snapshot = coordinator.snapshot();
        assert_eq!(snapshot.shared_host_usage.unwrap(), shared.usage());
        let worker_setup = coordinator.host(script).unwrap().usage().payload_bytes;
        assert_eq!(
            snapshot.known_usage.payload_bytes,
            old_ceiling * 3 + 12 + 15 + 17 + already_charged + worker_setup
        );
        assert!(!snapshot.complete);
        assert_eq!(snapshot.languages[1].workers[1].state, GrantState::Unknown);
        coordinator.cancel();
        assert!(matches!(
            shared.checkpoint(),
            Err(AnalysisFailure::Cancelled)
        ));
    }
    fn coordinator() -> AnalysisCoordinator {
        AnalysisCoordinator::new(
            "task",
            AnalysisLimits::default(),
            AnalysisUsage {
                work: 7,
                ..Default::default()
            },
            &[AnalysisBackend::Rust],
            None,
        )
        .unwrap()
    }
    #[test]
    fn retired_units_keep_their_share_and_cannot_be_issued_or_retired_twice() {
        let mut coordinator = coordinator();
        coordinator
            .configure_instances(AnalysisBackend::Rust, &["removed".into(), "ready".into()])
            .unwrap();
        let before = coordinator.snapshot();
        coordinator
            .retire_reserved(AnalysisBackend::Rust, "removed")
            .unwrap();
        assert!(
            coordinator
                .issue_instance(AnalysisBackend::Rust, "removed")
                .is_err()
        );
        assert!(
            coordinator
                .retire_reserved(AnalysisBackend::Rust, "removed")
                .is_err()
        );
        let ready = coordinator
            .issue_instance(AnalysisBackend::Rust, "ready")
            .unwrap();
        let slot = &before.languages[0];
        assert_eq!(
            ready.limits,
            slot.workers
                .iter()
                .find(|w| w.grant.id.ends_with("/ready"))
                .unwrap()
                .grant
                .limits
        );
        let after = coordinator.snapshot();
        let retired = after.languages[0]
            .workers
            .iter()
            .find(|w| w.grant.id.ends_with("/removed"))
            .unwrap();
        assert_eq!(retired.state, GrantState::Complete);
        assert_eq!(retired.usage.as_ref().unwrap().work, 0);
        assert_eq!(after.known_usage.work, before.known_usage.work);
    }
    #[test]
    fn issue_once_and_do_not_count_reservations_as_consumption() {
        let mut c = coordinator();
        assert_eq!(c.snapshot().known_usage.work, 7);
        c.issue(AnalysisBackend::Rust).unwrap();
        assert!(c.issue(AnalysisBackend::Rust).is_err());
        assert!(!c.snapshot().complete);
    }
    #[test]
    fn cumulative_reports_and_exact_terminal_replay_do_not_double_charge() {
        let mut c = coordinator();
        let grant = c.issue(AnalysisBackend::Rust).unwrap();
        c.reconcile(
            &grant,
            AnalysisUsage {
                work: 10,
                ..Default::default()
            },
            false,
        )
        .unwrap();
        let usage = AnalysisUsage {
            work: 20,
            ..Default::default()
        };
        c.reconcile(&grant, usage.clone(), true).unwrap();
        c.reconcile(&grant, usage, true).unwrap();
        assert_eq!(c.snapshot().known_usage.work, 27);
        assert!(c.snapshot().complete);
    }
    #[test]
    fn wrong_identity_overuse_and_regression_cannot_mutate_ledger() {
        let mut c = coordinator();
        let grant = c.issue(AnalysisBackend::Rust).unwrap();
        let mut other = grant.clone();
        other.id.push('x');
        assert!(c.reconcile(&other, Default::default(), false).is_err());
        assert!(
            c.reconcile(
                &grant,
                AnalysisUsage {
                    work: u64::MAX,
                    ..Default::default()
                },
                false
            )
            .is_err()
        );
        c.reconcile(
            &grant,
            AnalysisUsage {
                work: 9,
                ..Default::default()
            },
            false,
        )
        .unwrap();
        assert!(
            c.reconcile(
                &grant,
                AnalysisUsage {
                    work: 8,
                    ..Default::default()
                },
                false
            )
            .is_err()
        );
        assert_eq!(c.snapshot().known_usage.work, 16);
    }
    #[test]
    fn crash_keeps_last_watermark_and_never_reissues_unknown_capacity() {
        let mut c = coordinator();
        let grant = c.issue(AnalysisBackend::Rust).unwrap();
        c.reconcile(
            &grant,
            AnalysisUsage {
                nodes: 3,
                ..Default::default()
            },
            false,
        )
        .unwrap();
        c.lost(AnalysisBackend::Rust).unwrap();
        assert!(c.issue(AnalysisBackend::Rust).is_err());
        assert!(c.reconcile(&grant, Default::default(), true).is_err());
        let s = c.snapshot();
        assert_eq!(s.known_usage.nodes, 3);
        assert!(!s.complete);
        assert_eq!(s.languages[0].workers[0].state, GrantState::Unknown);
    }
    #[test]
    fn host_and_worker_reservations_are_independent() {
        let mut c = coordinator();
        let host = c.host(AnalysisBackend::Rust).unwrap();
        let grant = c.issue(AnalysisBackend::Rust).unwrap();
        host.charge(5, 0, 0).unwrap();
        c.reconcile(
            &grant,
            AnalysisUsage {
                work: 10,
                ..Default::default()
            },
            true,
        )
        .unwrap();
        assert_eq!(c.snapshot().known_usage.work, 22);
    }
    #[test]
    fn non_resource_failure_cannot_certify_completion() {
        let mut c = coordinator();
        let grant = c.issue(AnalysisBackend::Rust).unwrap();
        let usage = AnalysisUsage {
            work: 3,
            ..Default::default()
        };
        c.reconcile_failure(&grant, usage.clone()).unwrap();
        c.reconcile_failure(&grant, usage).unwrap();
        let snapshot = c.snapshot();
        assert!(!snapshot.complete);
        assert_eq!(snapshot.languages[0].workers[0].state, GrantState::Failed);
        assert_eq!(snapshot.known_usage.work, 10);
    }
    #[test]
    fn instances_share_one_worker_pool_without_duplicate_consumption() {
        let mut c = coordinator();
        c.configure_instances(AnalysisBackend::Rust, &["b".into(), "a".into()])
            .unwrap();
        let a = c.issue_instance(AnalysisBackend::Rust, "a").unwrap();
        let b = c.issue_instance(AnalysisBackend::Rust, "b").unwrap();
        assert_ne!(a.id, b.id);
        let snapshot = c.snapshot();
        assert_eq!(
            a.limits.max_work + b.limits.max_work,
            snapshot.languages[0].allocation.worker.max_work
        );
        assert!(c.issue(AnalysisBackend::Rust).is_err());
        assert!(c.issue_instance(AnalysisBackend::Rust, "a").is_err());
        assert!(
            c.configure_instances(AnalysisBackend::Rust, &["renew".into()])
                .is_err()
        );
        c.reconcile(
            &a,
            AnalysisUsage {
                work: 3,
                ..Default::default()
            },
            true,
        )
        .unwrap();
        c.reconcile(
            &b,
            AnalysisUsage {
                work: 5,
                ..Default::default()
            },
            true,
        )
        .unwrap();
        let snapshot = c.snapshot();
        assert_eq!(snapshot.known_usage.work, 17); // admission 7 + setup 2 + instances 3,5
        assert!(snapshot.complete);
        assert_eq!(snapshot.languages[0].workers.len(), 2);
    }
    #[test]
    fn losing_one_instance_preserves_other_watermarks_and_blocks_reissue() {
        let mut c = coordinator();
        c.configure_instances(AnalysisBackend::Rust, &["a".into(), "b".into()])
            .unwrap();
        let a = c.issue_instance(AnalysisBackend::Rust, "a").unwrap();
        let b = c.issue_instance(AnalysisBackend::Rust, "b").unwrap();
        c.reconcile(
            &a,
            AnalysisUsage {
                work: 3,
                ..Default::default()
            },
            true,
        )
        .unwrap();
        c.reconcile(
            &b,
            AnalysisUsage {
                work: 4,
                ..Default::default()
            },
            false,
        )
        .unwrap();
        c.lost_grant(&b).unwrap();
        assert!(c.issue_instance(AnalysisBackend::Rust, "b").is_err());
        let snapshot = c.snapshot();
        assert!(!snapshot.complete);
        assert_eq!(snapshot.known_usage.work, 16);
        assert_eq!(snapshot.languages[0].workers[0].state, GrantState::Complete);
        assert_eq!(snapshot.languages[0].workers[1].state, GrantState::Unknown);
    }
    #[test]
    fn instance_metadata_denial_does_not_partially_charge_work_or_nodes() {
        let mut c = AnalysisCoordinator::new(
            "task",
            AnalysisLimits {
                max_payload_bytes: 1024,
                ..Default::default()
            },
            Default::default(),
            &[AnalysisBackend::Rust],
            None,
        )
        .unwrap();
        let before = c.host(AnalysisBackend::Rust).unwrap().usage();
        assert!(matches!(
            c.configure_instances(AnalysisBackend::Rust, &["a".into(), "b".into()]),
            Err(AnalysisFailure::Limit { resource, .. }) if resource == "payload_bytes"
        ));
        let after = c.host(AnalysisBackend::Rust).unwrap().usage();
        assert_eq!(
            (before.work, before.nodes, before.payload_bytes),
            (after.work, after.nodes, after.payload_bytes)
        );
        assert!(c.issue(AnalysisBackend::Rust).is_err());
    }

    #[test]
    fn insufficient_instance_quota_is_sticky_and_cannot_issue_after_failure() {
        let mut c = AnalysisCoordinator::new(
            "task",
            AnalysisLimits {
                max_work: 2,
                ..Default::default()
            },
            Default::default(),
            &[AnalysisBackend::Rust],
            None,
        )
        .unwrap();
        let failure = c
            .configure_instances(AnalysisBackend::Rust, &["a".into(), "b".into()])
            .unwrap_err();
        assert!(
            matches!(failure,AnalysisFailure::Limit { ref resource,limit:1,requested:2,.. } if resource=="work")
        );
        assert_eq!(c.snapshot().known_usage.failure, Some(failure));
        assert!(c.issue(AnalysisBackend::Rust).is_err());
    }
}
