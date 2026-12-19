use super::{
    PublishedIndex, ReportConfig, ReportDiagnostics, ReportDocument, ReportSummary, ReportTiming,
};
use crate::indexing::IndexTask;
use anyhow::Result;
use codeana_config::Capture;
use codeana_model::{ArchiveStats, CandidateStatistics, Output, Record, TaskResult, now};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Serialize)]
struct IndexReceipt<'a> {
    mode: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    analysis_mode: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    classpath_status: Option<&'a str>,
    facts: u64,
    profile: &'a str,
    producer: &'a str,
    ack_warning: Option<&'a str>,
    statistics: &'a CandidateStatistics,
    source_archive: ArchiveStats,
}

impl IndexTask {
    pub(in crate::indexing) async fn finish_index(
        &self,
        capture: &Capture,
        published: PublishedIndex,
    ) -> Result<TaskResult> {
        let PublishedIndex {
            revision,
            result_mode,
            summary,
            evidence,
            ack,
            worker_contexts,
            analyze_ms,
            publish_ms,
            index_elapsed_ms,
        } = published;
        let source_archive = revision.archive.stats(&revision.manifest);
        let mut t = TaskResult::success(Output {
            delivery: Default::default(),
            revision: revision.id.clone(),
            producer: revision.producer.clone(),
            evidence,
            records: vec![Record::display(&IndexReceipt {
                mode: result_mode.as_str(),
                analysis_mode: summary.analysis_mode.as_deref(),
                classpath_status: summary.classpath_status.as_deref(),
                facts: summary.fact_count,
                profile: &revision.profile,
                producer: &revision.producer,
                ack_warning: ack.as_deref(),
                statistics: &summary.statistics,
                source_archive: source_archive.clone(),
            })?],
            cursor: String::new(),
        });
        t.publication = codeana_model::PublicationState::Published;
        t.manifest = Some(revision.manifest.id());
        if capture.effective.config.observability.mode != "off" {
            t.report = self.task.id.as_str().into();
            let report_summary = ReportSummary {
                analysis_mode: summary.analysis_mode.clone(),
                classpath_status: summary.classpath_status.clone(),
                facts: summary.fact_count,
                files: revision.manifest.files.len(),
                source_archive: Some(source_archive),
                counts: summary.counts.clone(),
                evidence: t.output.evidence.clone(),
                profile: revision.profile.clone(),
                capture_digest: capture.effective.capture_digest.clone(),
                statistics: summary.statistics.clone(),
                timing: ReportTiming {
                    index_elapsed_ms,
                    analyze_ms,
                    publish_ms,
                    storage_phase_ms: summary.phase_ms.clone(),
                },
                diagnostics: ReportDiagnostics {
                    total: summary.diagnostic_total,
                    rows: summary.diagnostic_rows,
                    sampled_occurrences: summary.diagnostic_sampled_occurrences,
                    omitted_rows: summary
                        .diagnostic_rows
                        .saturating_sub(summary.diagnostic_samples.len() as u64),
                    groups: summary.diagnostic_groups.clone(),
                    groups_omitted: summary.diagnostic_groups_omitted,
                    sampled: summary.diagnostic_samples.len(),
                    omitted: summary
                        .diagnostic_total
                        .saturating_sub(summary.diagnostic_sampled_occurrences),
                },
            };
            let full = matches!(
                capture.effective.config.observability.mode.as_str(),
                "full" | "detailed"
            );
            let report = ReportDocument {
                schema_version: crate::reports::REPORT_SCHEMA_VERSION,
                global: crate::reports::GlobalReport::from_capture(capture, true),
                id: self.task.id.as_str().into(),
                created: now(),
                revision: revision.id.clone(),
                level: if full { "full" } else { "basic" }.into(),
                summary: report_summary,
                result: t.clone(),
                effective: ReportConfig {
                    config_digest: capture.effective.config_digest.clone(),
                    origins: BTreeMap::new(),
                },
                contexts: worker_contexts,
                diagnostics: vec![],
            };
            let saved = self
                .reports
                .save_published(report, revision.project.clone())
                .await?;
            match saved {
                Ok(()) => t.report = self.task.id.as_str().into(),
                Err(e) => {
                    t.report = "pending".into();
                    t.message = format!("Report persistence pending: {e}");
                    t.code = "REPORT_WRITE_FAILED".into();
                    t.exit_code = 1;
                }
            }
        }
        Ok(t)
    }
}
