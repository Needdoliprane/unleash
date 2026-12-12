// SPDX-License-Identifier: Apache-2.0
//! Atomic, scoped readback of a retained CSV validation observation.
use super::{
    AutomationDataRevisionRecord, EvaluationReportRecord, MAX_AUTOMATION_DATA_BYTES,
    read_automation_data_revision_conn, read_automation_version_conn, read_evaluation_report_conn,
};
use crate::{SnapshotProjection, StoreError, UnleashStore};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::HashSet;
use unleash_domain::ProjectId;
use unleash_protocol::dto::workflows_auto::{
    AutomationDataValidationBinding, AutomationDataValidationPolicy,
    AutomationDataValidationReportProjection, AutomationMode as WireAutomationMode,
};
use unleash_protocol::{canonical_sha256, from_json_str_strict, parse_json_value_strict};

const MAX_REPORT_BYTES: usize =
    MAX_AUTOMATION_DATA_BYTES * 6 + unleash_protocol::MAX_WORKFLOW_DRAFT_BYTES + 16_384;

/// Data revision, its owner and the retained report observed in one read transaction.
#[derive(Debug, Clone)]
pub struct AutomationDataRevisionValidationRecord {
    /// Immutable data revision.
    pub revision: AutomationDataRevisionRecord,
    /// Project resolved from its immutable source binding.
    pub project_id: ProjectId,
    /// Verified report summary, absent only if the revision has not been validated.
    pub validation_report: Option<AutomationDataValidationReportProjection>,
}

impl UnleashStore {
    /// Read a scoped revision and its exact retained validation report atomically.
    /// The report is an observation, never permission to execute an automation.
    ///
    /// # Errors
    /// Missing and out-of-scope resources are indistinguishable. A retained report
    /// with a broken subject, digest or version/mode binding is an invariant error.
    pub fn get_automation_data_revision_validation(
        &self,
        data_revision_id: Option<&str>,
        source_binding_id: Option<&str>,
        requested_project: Option<ProjectId>,
        allowed_projects: Option<&HashSet<ProjectId>>,
    ) -> Result<SnapshotProjection<AutomationDataRevisionValidationRecord>, StoreError> {
        if data_revision_id.is_none() && source_binding_id.is_none() {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: "data_revision_id ou source_binding_id requis".into(),
            });
        }
        let revision = data_revision_id.map(str::to_owned);
        let source = source_binding_id.map(str::to_owned);
        let project = requested_project.map(|id| id.to_string());
        let allowed = allowed_projects.cloned();
        self.project_snapshot(move |conn| {
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT adr.data_revision_id,sb.project_id
                 FROM automation_data_revisions adr
                 JOIN source_bindings sb ON sb.source_binding_id=adr.source_binding_id
                 WHERE (?1 IS NULL OR adr.data_revision_id=?1)
                   AND (?2 IS NULL OR adr.source_binding_id=?2)
                   AND (?3 IS NULL OR sb.project_id=?3)
                 ORDER BY adr.created_at_ms DESC,adr.rowid DESC LIMIT 1",
                    rusqlite::params![revision, source, project],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let (id, owner) = row.ok_or_else(hidden_revision)?;
            let project_id: ProjectId = owner.parse()?;
            if allowed
                .as_ref()
                .is_some_and(|set| !set.contains(&project_id))
            {
                return Err(hidden_revision());
            }
            let revision = read_automation_data_revision_conn(conn, &id)?;
            let validation_report = read_retained_report(conn, &revision, project_id)?;
            Ok(AutomationDataRevisionValidationRecord {
                revision,
                project_id,
                validation_report,
            })
        })
    }
}

fn hidden_revision() -> StoreError {
    StoreError::NotFound("Ressource introuvable".into())
}
fn inconsistent_report() -> StoreError {
    StoreError::InvariantViolation("Rapport de validation CSV retenu incohérent".into())
}

fn read_retained_report(
    conn: &rusqlite::Connection,
    revision: &AutomationDataRevisionRecord,
    owner: ProjectId,
) -> Result<Option<AutomationDataValidationReportProjection>, StoreError> {
    let Some(id) = revision.validation_report_id.as_deref() else {
        return Ok(None);
    };
    // Bound the allocation before reading checks, including worst-case JSON escaping
    // of headers from the already bounded import and bounded validation parameters.
    let length: Option<i64> = conn.query_row(
        "SELECT length(CAST(required_checks AS BLOB)) FROM evaluation_reports WHERE evaluation_report_id=?1",
        [id], |row|row.get(0),
    ).optional()?;
    if length
        .and_then(|n| usize::try_from(n).ok())
        .is_none_or(|n| n > MAX_REPORT_BYTES)
    {
        return Err(inconsistent_report());
    }
    let report = read_evaluation_report_conn(conn, id)?;
    let projection = retained_report_projection(revision, &report)?;
    // Publication identities and modes are immutable. Current lifecycle state is not
    // an execution decision and must not erase a historical validation observation.
    let version =
        read_automation_version_conn(conn, &projection.validated_binding.automation_version_id)
            .map_err(|_| inconsistent_report())?;
    if (version.scope_kind == "project" && version.scope_owner_key != owner.to_string())
        || !version.modes.iter().any(|mode| {
            mode.automation_mode.as_str()
                == match projection.validated_binding.automation_mode {
                    WireAutomationMode::Replay => "replay",
                    WireAutomationMode::Supervised => "supervised",
                    _ => "",
                }
        })
    {
        return Err(inconsistent_report());
    }
    Ok(Some(projection))
}

/// Source checks are parsed as a closed contract, but data-bearing fields never
/// leave this module. The original complete value, not this summary, is hashed.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CsvValidationChecks {
    schema_version: u32,
    automation_version_id: String,
    automation_mode: WireAutomationMode,
    model_policy: AutomationDataValidationPolicy,
    #[serde(rename = "separator")]
    _separator: String,
    #[serde(rename = "max_rows")]
    _max_rows: u64,
    row_count: u64,
    #[serde(rename = "headers")]
    _headers: Vec<String>,
    #[serde(rename = "normalized_digest")]
    _normalized_digest: unleash_domain::Sha256Digest,
    #[serde(rename = "parameters")]
    _parameters: Option<Map<String, Value>>,
    #[serde(default, rename = "row_id_column")]
    _row_id_column: Option<String>,
}

fn retained_report_projection(
    revision: &AutomationDataRevisionRecord,
    report: &EvaluationReportRecord,
) -> Result<AutomationDataValidationReportProjection, StoreError> {
    if revision.validation_report_id.as_deref() != Some(report.evaluation_report_id.as_str())
        || report.subject_kind != "automation_data_revision"
        || report.subject_id != revision.data_revision_id
        || report.judge_policy != "deterministic.csv.v1"
        || report.result.trim().is_empty()
        || report.result.len() > 1024
        || report.required_checks.len() > MAX_REPORT_BYTES
    {
        return Err(inconsistent_report());
    }
    let complete =
        parse_json_value_strict(&report.required_checks).map_err(|_| inconsistent_report())?;
    if canonical_sha256(&complete).map_err(|_| inconsistent_report())? != report.content_hash {
        return Err(inconsistent_report());
    }
    let checks: CsvValidationChecks =
        from_json_str_strict(&report.required_checks).map_err(|_| inconsistent_report())?;
    if checks.schema_version != 1
        || checks.automation_version_id.trim().is_empty()
        || checks.row_count != revision.row_count
    {
        return Err(inconsistent_report());
    }
    Ok(AutomationDataValidationReportProjection {
        schema_version: 1,
        evaluation_report_id: report.evaluation_report_id.clone(),
        subject_kind: report.subject_kind.clone(),
        subject_id: report.subject_id.clone(),
        judge_policy: report.judge_policy.clone(),
        result: report.result.clone(),
        content_hash: report.content_hash,
        created_at_ms: report.created_at_ms.as_i64(),
        validated_binding: AutomationDataValidationBinding {
            schema_version: checks.schema_version,
            automation_version_id: checks.automation_version_id,
            automation_mode: checks.automation_mode,
            model_policy: checks.model_policy,
        },
    })
}

#[cfg(test)]
mod tests;
