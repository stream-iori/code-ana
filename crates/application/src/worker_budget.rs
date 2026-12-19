//! One RSS sample for all active task-owned process groups in this daemon.
use super::supervisor;
use anyhow::{Result, bail};
use codeana_contracts::diagnostics::{self, Clock, Trace};
use codeana_model::{DomainError, ErrorCode, PublicationFence};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(super) struct Sampler {
    tasks: Mutex<Vec<Weak<Budget>>>,
}

#[derive(Default)]
struct State {
    groups: BTreeMap<u32, String>,
    peak: u64,
    failures: u8,
    violation: Option<ErrorCode>,
}

pub(super) struct Budget {
    state: Mutex<State>,
    limit: u64,
    cancel: CancellationToken,
    publication: Option<Arc<PublicationFence>>,
    trace: Trace,
}

pub(super) struct Registration(Arc<Budget>, u32);
impl Drop for Registration {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().groups.remove(&self.1);
    }
}
impl Sampler {
    pub(super) fn track(
        self: &Arc<Self>,
        limit: u64,
        cancel: CancellationToken,
        publication: Option<Arc<PublicationFence>>,
    ) -> Arc<Budget> {
        let budget = Arc::new(Budget {
            limit,
            cancel,
            publication,
            state: Mutex::default(),
            trace: diagnostics::current(),
        });
        let mut tasks = self.tasks.lock().unwrap();
        if tasks.is_empty() {
            let sampler = self.clone();
            tokio::spawn(async move {
                sampler.run().await;
            });
        }
        tasks.push(Arc::downgrade(&budget));
        budget
    }

    async fn run(&self) {
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let active = {
                let mut tasks = self.tasks.lock().unwrap();
                tasks.retain(|task| task.strong_count() > 0);
                if tasks.is_empty() {
                    return;
                }
                tasks
                    .iter()
                    .filter_map(Weak::upgrade)
                    .filter_map(|task| {
                        let groups = task.state.lock().unwrap().groups.clone();
                        (!groups.is_empty() && !task.cancel.is_cancelled())
                            .then_some((task, groups))
                    })
                    .collect::<Vec<_>>()
            };
            if active.is_empty() {
                continue;
            }
            let sample = supervisor::group_snapshot(true).await;
            for (task, groups) in active {
                task.observe(&groups, sample.as_ref().ok());
            }
        }
    }
}
impl Budget {
    pub(super) fn register(self: &Arc<Self>, group: u32, backend: &str) -> Registration {
        self.state
            .lock()
            .unwrap()
            .groups
            .insert(group, backend.into());
        Registration(self.clone(), group)
    }

    fn observe(&self, groups: &BTreeMap<u32, String>, sample: Option<&BTreeMap<u32, u64>>) {
        let mut state = self.state.lock().unwrap();
        if state.violation.is_some() || state.groups != *groups || groups.is_empty() {
            return;
        }
        let total = sample.and_then(|map| {
            groups
                .keys()
                .try_fold(0u64, |sum, id| sum.checked_add(*map.get(id)?))
        });
        let code = match total {
            Some(bytes) => {
                state.peak = state.peak.max(bytes);
                state.failures = 0;
                if bytes <= self.limit {
                    return;
                }
                ErrorCode::TaskRssLimit
            }
            None => {
                state.failures += 1;
                if state.failures < 3 {
                    return;
                }
                ErrorCode::RssMeasurementFailed
            }
        };
        self.trace.event(
            "worker_rss_limit",
            Some("worker"),
            Clock::start(),
            serde_json::json!({
                "code":code.as_str(),"peak_bytes":state.peak,"limit_bytes":self.limit,
                "failed_samples":state.failures,"groups":groups
            }),
        );
        state.violation = Some(code);
        drop(state);
        if let Some(fence) = &self.publication {
            fence.cancel();
        }
        self.cancel.cancel();
    }

    pub(super) fn check(&self) -> Result<()> {
        let state = self.state.lock().unwrap();
        self.trace.event(
            "worker_rss",
            Some("cleanup"),
            Clock::start(),
            serde_json::json!({
                "peak_bytes":state.peak,"limit_bytes":self.limit,"pending_groups":state.groups.len()
            }),
        );
        if let Some(code) = &state.violation {
            bail!(DomainError::new(
                code.clone(),
                format!(
                    "peak_bytes={} limit_bytes={} pending_groups={}",
                    state.peak,
                    self.limit,
                    state.groups.len()
                )
            ));
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn samples_are_simultaneous_and_scoped() {
        let sampler = Arc::new(Sampler::default());
        let cancel = CancellationToken::new();
        let fence = Arc::new(PublicationFence::default());
        let task = sampler.track(100, cancel.child_token(), Some(fence.clone()));
        let one = task.register(1, "java");
        let _two = task.register(2, "rust");
        let groups = task.state.lock().unwrap().groups.clone();
        for bytes in [[80, 20], [10, 90]] {
            task.observe(
                &groups,
                Some(&BTreeMap::from([(1, bytes[0]), (2, bytes[1]), (3, 500)])),
            );
            task.check().unwrap();
        }
        task.observe(&groups, Some(&BTreeMap::from([(1, 80), (2, 21)])));
        assert_eq!(
            diagnostics::error_code(&task.check().unwrap_err()),
            "TASK_RSS_LIMIT"
        );
        assert!(!cancel.is_cancelled() && task.cancel.is_cancelled());
        assert!(fence.check().is_err());
        drop(one);
        let next = sampler.track(100, cancel.child_token(), None);
        let _one = next.register(1, "java");
        let groups = next.state.lock().unwrap().groups.clone();
        next.observe(&groups, None);
        next.observe(&groups, None);
        next.check().unwrap();
        next.observe(&groups, Some(&BTreeMap::from([(1, 1)])));
        for _ in 0..3 {
            next.observe(&groups, None);
        }
        assert_eq!(
            diagnostics::error_code(&next.check().unwrap_err()),
            "RSS_MEASUREMENT_FAILED"
        );
    }
}
