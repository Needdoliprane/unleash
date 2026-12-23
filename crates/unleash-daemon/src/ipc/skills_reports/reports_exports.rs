// SPDX-License-Identifier: Apache-2.0

use super::super::{
    DaemonRuntimeState, decode_command_payload, internal_ipc_error, invalid_projection,
    publish_committed_events_ordered,
};
use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeSet;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use unleash_domain::ActorId;
use unleash_domain::EvidenceId;
use unleash_domain::ProjectId;
use unleash_domain::ReceiptId;
use unleash_domain::Revision;
use unleash_domain::RunId;
use unleash_domain::Sequence;
use unleash_domain::Sha256Digest;
use unleash_domain::StreamId;
use unleash_domain::TimestampMs;
use unleash_protocol::CommandEnvelope;
use unleash_protocol::CommandReceipt;
use unleash_protocol::IpcError;
use unleash_protocol::ReasonCode;
use unleash_protocol::ReceiptState;
use unleash_protocol::canonicalize_to_vec;
use unleash_protocol::dto::CreateReportSnapshotPayload;
use unleash_protocol::dto::ExportBundlePayload;
use unleash_protocol::dto::ExportReportPayload;
use unleash_protocol::dto::ReportFormat as WireReportFormat;
use unleash_protocol::dto::ReportRowProjection;
use unleash_protocol::dto::ReportSnapshotProjection;
use unleash_protocol::dto::ScopeKind;
use unleash_protocol::dto::TypedRef;
use unleash_store::StoreError;
use unleash_store::WriteCriticality;
use unleash_store::knowledge_index::KnowledgeCommandContext;
use unleash_store::knowledge_index::KnowledgeEntityKind;
use unleash_store::knowledge_index::SourceSnapshotConsistency;
use unleash_store::knowledge_index::SourceSnapshotKind;
use unleash_store::registry_studio::RegistryScopeKind;
use unleash_store::registry_studio::RegistryVersionRecord;
use unleash_store::registry_studio::StudioEntryKind;
use unleash_store::reports::CreateReportSnapshotRequest;
use unleash_store::reports::REPORT_BOUNDARY_CURRENT_SNAPSHOT;
use unleash_store::reports::ReportFormat as StoreReportFormat;
use unleash_store::reports::ReportSnapshotRecord;
use unleash_store::reports::is_supported_report_section;
use uuid::Uuid;

use super::primitives::{
    DirectEventParams, check_daemon_guard_conn, check_direct_replay_tx, compute_wire_digest,
    derive_uuid, ensure_active_user_principal_tx, has_command_receipt_conn,
    insert_direct_event_and_outbox_tx, insert_direct_receipt_last_tx, invalid_cmd,
    preflight_command_guard, read_verified_cas_bytes_conn, release_cas_handle, stage_cas_handle,
    tx_publish_cas_handle,
};
use super::studio_helpers::{
    check_registry_read_visibility, enforce_registry_read_scope, enforce_target_project_visibility,
    map_registry_version_row_sql, resolve_version_by_ref_conn,
};

// ============================================================================
// Rapports & Exports F016 (CreateReportSnapshot, ExportReport, ExportBundle)
// ============================================================================

pub(super) async fn cmd_create_report_snapshot(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let payload: CreateReportSnapshotPayload = decode_command_payload(
        cmd,
        "Charge utile CreateReportSnapshot invalide ou champs inconnus",
    )?;
    let (subject_kind, subject_id, boundary, sections, format) =
        parse_report_snapshot_inputs(cmd, payload)?;

    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let client_kind = session.client_kind;
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let (was_replayed, resolved_project) = store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            let rep = has_command_receipt_conn(conn, &actor_id, cmd_clone.command_id)?;
            let proj = resolve_and_enforce_report_subject_scope_conn(
                conn,
                &subject_kind,
                &subject_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            let proj_str = proj.map(|p| p.to_string());
            let mut extra = Vec::new();
            if let Some(ref ps) = proj_str {
                extra.push(ps.as_str());
            }
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &extra)?;
            Ok((rep, proj))
        })?;
        if !was_replayed {
            let a_ref = actor_ref.clone();
            let a_id = actor_id.clone();
            let c_guard = cmd_clone.clone();
            let extra_proj = resolved_project.map(|p| p.to_string());
            store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
                let extra: Vec<&str> = extra_proj.iter().map(String::as_str).collect();
                let _ = check_daemon_guard_conn(tx, &c_guard, &extra)?;
                ensure_active_user_principal_tx(tx, client_kind, &a_ref, &a_id, now)
            })?;
        }
        let res = store.create_report_snapshot(CreateReportSnapshotRequest {
            actor_id,
            command_id: cmd_clone.command_id,
            request_id: cmd_clone.request_id,
            authority_generation: cmd_clone.authority_generation,
            project_id: resolved_project,
            subject_kind,
            subject_id,
            boundary,
            sections,
            format,
            created_by_principal_id: actor_ref,
        })?;
        Ok::<_, StoreError>((res.receipt, !res.replayed))
    })
    .await
    .map_err(|_| internal_ipc_error("CreateReportSnapshot interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

type ReportSnapshotInputs = (String, String, String, Vec<String>, StoreReportFormat);

fn parse_report_snapshot_inputs(
    cmd: &CommandEnvelope,
    payload: CreateReportSnapshotPayload,
) -> Result<ReportSnapshotInputs, IpcError> {
    if payload.include_model_summary == Some(true) {
        return Err(IpcError::from_reason(
            ReasonCode::OperationNotAuthorized,
            "Résumé par modèle non autorisé sur CreateReportSnapshot V1",
        )
        .with_command_id(cmd.command_id));
    }
    let (subject_kind, subject_id) = if let Some(ref sub) = payload.subject {
        (sub.kind.clone(), sub.id.clone())
    } else if let (Some(sk), Some(sid)) = (&payload.subject_kind, &payload.subject_id) {
        (sk.clone(), sid.clone())
    } else if let Some(pid) = cmd.project_id {
        (
            payload.scope.unwrap_or_else(|| String::from("project")),
            pid.to_string(),
        )
    } else {
        return Err(invalid_cmd(
            cmd.command_id,
            "CreateReportSnapshot exige subject ou project_id",
        ));
    };
    if subject_kind.trim().is_empty() || subject_id.trim().is_empty() {
        return Err(invalid_cmd(
            cmd.command_id,
            "subject_kind et subject_id non vides requis",
        ));
    }
    let boundary = payload
        .boundary
        .unwrap_or_else(|| String::from(REPORT_BOUNDARY_CURRENT_SNAPSHOT));
    let sections = if payload.sections.is_empty() {
        vec![
            String::from("outcome"),
            String::from("deliverables"),
            String::from("evidence"),
            String::from("uncertainties"),
        ]
    } else {
        payload.sections
    };
    let format = wire_to_store_report_format(payload.format.unwrap_or(WireReportFormat::Json))
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;
    Ok((subject_kind, subject_id, boundary, sections, format))
}

#[expect(
    clippy::too_many_lines,
    reason = "ExportReport atomique : honorant include_evidence_refs, rédaction stricte de secrets, conversion format et 1 tx writer"
)]
pub(super) async fn cmd_export_report(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let payload: ExportReportPayload =
        decode_command_payload(cmd, "Charge utile ExportReport invalide ou champs inconnus")?;
    let report_id = match payload.report_id.as_deref() {
        Some(raw) => Uuid::parse_str(raw.trim())
            .map_err(|_| invalid_cmd(cmd.command_id, "report_id invalide"))?,
        None if !cmd.aggregate_id.is_nil() => cmd.aggregate_id,
        None => {
            return Err(invalid_cmd(
                cmd.command_id,
                "ExportReport exige report_id ou aggregate_id non nul",
            ));
        }
    };
    let format = wire_to_store_report_format(payload.format.unwrap_or(WireReportFormat::Json))
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;
    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let client_kind = session.client_kind;
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        enum ExpPrep {
            Replayed(CommandReceipt),
            Stage {
                export_id: Uuid,
                report: ReportSnapshotRecord,
                export_bytes: Vec<u8>,
            },
        }
        let artifacts_dir = store.config().artifacts_dir.clone();
        let prep = store.read_snapshot(|conn, _| {
            let daemon = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            if let Some(replay) = check_direct_replay_tx(
                conn,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok(ExpPrep::Replayed(replay.receipt));
            }
            let report = read_report_snapshot_row_conn(conn, report_id)?;
            enforce_target_project_visibility(
                report.project_id,
                cmd_clone.project_id,
                allowed.as_ref(),
                "Rapport scellé introuvable",
            )?;
            let proj_str = report.project_id.map(|p| p.to_string());
            if let Some(ref ps) = proj_str {
                let _ = check_daemon_guard_conn(conn, &cmd_clone, &[ps.as_str()])?;
            }
            let (raw_opt, mut missing_sources) = read_cas_bytes_or_missing_conn(
                conn,
                &artifacts_dir,
                report.content_hash,
                "report_content",
            )?;

            let (evidence_refs, evidence_refs_truncated) = if payload.include_evidence_refs {
                collect_report_evidence_refs_conn(conn, &report)?
            } else {
                (Vec::new(), false)
            };

            let export_id = derive_uuid(cmd_clone.command_id.as_uuid(), "export-report");
            let mut manifest_files = Vec::new();
            let report_payload_str = if let Some(raw_bytes) = raw_opt {
                let converted =
                    redact_and_convert_report_bytes(&report, &raw_bytes, &evidence_refs, format)?;
                let sha = Sha256Digest::from_bytes(&converted);
                manifest_files.push(json!({
                    "path": format!("report-{}.{}", report.report_id, format.as_str()),
                    "media_type": format.media_type(),
                    "byte_length": u64::try_from(converted.len()).unwrap_or(u64::MAX),
                    "sha256": sha.as_prefixed_str(),
                }));
                Some(String::from_utf8_lossy(&converted).into_owned())
            } else {
                None
            };

            missing_sources.sort();
            missing_sources.dedup();

            let export_doc = json!({
                "schema_version": 1,
                "export_id": export_id,
                "kind": "report_export",
                "report_id": report.report_id,
                "format": format.as_str(),
                "as_of_stream_id": report.as_of_stream_id,
                "as_of_sequence": report.as_of_sequence,
                "include_evidence_refs": payload.include_evidence_refs,
                "evidence_refs": evidence_refs,
                "evidence_refs_truncated": evidence_refs_truncated,
                "secrets_redacted": true,
                "manifest_files": manifest_files,
                "missing_sources": missing_sources,
                "report_content": report_payload_str,
            });
            let export_bytes = canonicalize_to_vec(&export_doc)?;
            Ok(ExpPrep::Stage {
                export_id,
                report,
                export_bytes,
            })
        })?;

        let (export_id, report, export_bytes) = match prep {
            ExpPrep::Replayed(r) => return Ok::<_, StoreError>((r, false)),
            ExpPrep::Stage {
                export_id,
                report,
                export_bytes,
            } => (export_id, report, export_bytes),
        };

        let staged = stage_cas_handle(
            &store,
            &export_bytes,
            "application/json",
            "artifact_export",
            &export_id.to_string(),
        )?;
        let staged_tx = staged.clone();
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;

        let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let proj_str = report.project_id.map(|p| p.to_string());
            let mut extra = Vec::new();
            if let Some(ref ps) = proj_str {
                extra.push(ps.as_str());
            }
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &extra)?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok((replay.receipt, false));
            }
            ensure_active_user_principal_tx(tx, client_kind, &actor_ref, &actor_id, now)?;
            let artifact_hash = tx_publish_cas_handle(
                tx,
                id_gen.as_ref(),
                now,
                daemon.authority_generation,
                &staged_tx,
                "artifact_export",
                &export_id.to_string(),
                "export_bundle",
            )?;
            let result_ref = format!("export:{export_id}:{}", artifact_hash.as_prefixed_str());
            let receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
            let seq = insert_direct_event_and_outbox_tx(
                tx,
                &daemon,
                &consumer_ver,
                now,
                id_gen.new_uuid(),
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id,
                DirectEventParams {
                    aggregate_type: "artifact_export",
                    aggregate_id: &export_id.to_string(),
                    aggregate_revision: Revision::new(1),
                    event_ordinal: 0,
                    event_type: "ReportExported",
                    project_id: report.project_id,
                    sensitivity: "project",
                    payload: &json!({
                        "export_id": export_id,
                        "report_id": report.report_id,
                        "artifact_hash": artifact_hash.as_prefixed_str(),
                        "format": format.as_str(),
                        "include_evidence_refs": payload.include_evidence_refs,
                    }),
                    outbox_destinations: &["clients"],
                },
            )?;
            let receipt = insert_direct_receipt_last_tx(
                tx,
                &daemon,
                retention_days,
                now,
                &actor_id,
                &cmd_clone,
                receipt_id,
                wire_digest,
                export_id,
                Revision::new(1),
                ReceiptState::Completed,
                Some(seq),
                Some(seq),
                Some(result_ref),
            )?;
            Ok((receipt, true))
        });
        match &tx_res {
            Ok((_, true)) => {}
            _ => release_cas_handle(&store, &staged),
        }
        tx_res
    })
    .await
    .map_err(|_| internal_ipc_error("ExportReport interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

#[expect(
    clippy::too_many_lines,
    reason = "ExportBundle atomique : validation format/scope_kind/version/digest + résolution dépendances + rédaction secrets + 1 tx writer"
)]
pub(super) async fn cmd_export_bundle(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let payload: ExportBundlePayload =
        decode_command_payload(cmd, "Charge utile ExportBundle invalide ou champs inconnus")?;
    if payload.target_ref.id.trim().is_empty() {
        return Err(invalid_cmd(cmd.command_id, "target_ref.id vide"));
    }
    let format = wire_to_store_report_format(payload.format)
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;
    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let client_kind = session.client_kind;
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        enum BundlePrep {
            Replayed(CommandReceipt),
            Stage {
                export_id: Uuid,
                resolved_project: Option<ProjectId>,
                export_bytes: Vec<u8>,
            },
        }
        let artifacts_dir = store.config().artifacts_dir.clone();
        let prep = store.read_snapshot(|conn, _| {
            let daemon = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            if let Some(replay) = check_direct_replay_tx(
                conn,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok(BundlePrep::Replayed(replay.receipt));
            }
            let (export_id, resolved_project, export_bytes) = build_export_bundle_document_conn(
                conn,
                &artifacts_dir,
                &cmd_clone,
                &payload,
                format,
                allowed.as_ref(),
            )?;
            Ok(BundlePrep::Stage {
                export_id,
                resolved_project,
                export_bytes,
            })
        })?;

        let (export_id, resolved_project, export_bytes) = match prep {
            BundlePrep::Replayed(r) => return Ok::<_, StoreError>((r, false)),
            BundlePrep::Stage {
                export_id,
                resolved_project,
                export_bytes,
            } => (export_id, resolved_project, export_bytes),
        };

        let staged = stage_cas_handle(
            &store,
            &export_bytes,
            "application/json",
            "artifact_export",
            &export_id.to_string(),
        )?;
        let staged_tx = staged.clone();
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;

        let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let proj_str = resolved_project.map(|p| p.to_string());
            let mut extra = Vec::new();
            if let Some(ref ps) = proj_str {
                extra.push(ps.as_str());
            }
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &extra)?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok((replay.receipt, false));
            }
            ensure_active_user_principal_tx(tx, client_kind, &actor_ref, &actor_id, now)?;
            let artifact_hash = tx_publish_cas_handle(
                tx,
                id_gen.as_ref(),
                now,
                daemon.authority_generation,
                &staged_tx,
                "artifact_export",
                &export_id.to_string(),
                "export_bundle",
            )?;
            let result_ref = format!("export:{export_id}:{}", artifact_hash.as_prefixed_str());
            let receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
            let seq = insert_direct_event_and_outbox_tx(
                tx,
                &daemon,
                &consumer_ver,
                now,
                id_gen.new_uuid(),
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id,
                DirectEventParams {
                    aggregate_type: "artifact_export",
                    aggregate_id: &export_id.to_string(),
                    aggregate_revision: Revision::new(1),
                    event_ordinal: 0,
                    event_type: "BundleExported",
                    project_id: resolved_project.or(cmd_clone.project_id),
                    sensitivity: "project",
                    payload: &json!({
                        "export_id": export_id,
                        "artifact_hash": artifact_hash.as_prefixed_str(),
                        "format": format.as_str(),
                        "include_dependencies": payload.include_dependencies,
                    }),
                    outbox_destinations: &["clients"],
                },
            )?;
            let receipt = insert_direct_receipt_last_tx(
                tx,
                &daemon,
                retention_days,
                now,
                &actor_id,
                &cmd_clone,
                receipt_id,
                wire_digest,
                export_id,
                Revision::new(1),
                ReceiptState::Completed,
                Some(seq),
                Some(seq),
                Some(result_ref),
            )?;
            Ok((receipt, true))
        });

        match &tx_res {
            Ok((_, true)) => {}
            _ => release_cas_handle(&store, &staged),
        }
        tx_res
    })
    .await
    .map_err(|_| internal_ipc_error("ExportBundle interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

// ============================================================================
// Helpers Rapports / Exports / Rédaction stricte / CAS / Guards / Receipts
// ============================================================================

pub(super) fn parse_db_project_id(raw: &str, column: &str) -> Result<ProjectId, StoreError> {
    raw.parse::<ProjectId>()
        .map_err(|_| StoreError::StorageCorrupt(format!("{column} invalide en base")))
}

fn resolve_and_enforce_report_subject_scope_conn(
    conn: &Connection,
    subject_kind: &str,
    subject_id: &str,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Option<ProjectId>, StoreError> {
    if let Some(ep) = explicit_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }

    let resolved: Option<ProjectId> = match subject_kind {
        "project" => {
            let pid: ProjectId = subject_id
                .parse()
                .map_err(|_| StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("Identifiant de projet invalide dans subject.id"),
                })?;
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id = ?1)",
                [pid.to_string()],
                |r| r.get(0),
            )?;
            if !exists {
                return Err(StoreError::NotFound(String::from(
                    "Sujet de rapport introuvable",
                )));
            }
            Some(pid)
        }
        "mission" => {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT project_id FROM missions WHERE mission_id = ?1",
                    [subject_id],
                    |r| r.get(0),
                )
                .optional()?;
            let pid_str = raw.ok_or_else(|| {
                StoreError::NotFound(String::from("Sujet de rapport introuvable"))
            })?;
            Some(parse_db_project_id(&pid_str, "missions.project_id")?)
        }
        "run" | "automation" => {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT m.project_id
                       FROM workflow_runs r
                       JOIN missions m ON m.mission_id = r.mission_id
                      WHERE r.run_id = ?1",
                    [subject_id],
                    |r| r.get(0),
                )
                .optional()?;
            let pid_str = raw.ok_or_else(|| {
                StoreError::NotFound(String::from("Sujet de rapport introuvable"))
            })?;
            Some(parse_db_project_id(&pid_str, "missions.project_id")?)
        }
        "goal" => {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT project_id FROM goals WHERE goal_id = ?1",
                    [subject_id],
                    |r| r.get(0),
                )
                .optional()?;
            let pid_str = raw.ok_or_else(|| {
                StoreError::NotFound(String::from("Sujet de rapport introuvable"))
            })?;
            Some(parse_db_project_id(&pid_str, "goals.project_id")?)
        }
        "global" | "daemon" => None,
        _ => {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("Nature de sujet de rapport non supportée"),
            });
        }
    };

    if resolved.is_none() && (explicit_project.is_some() || allowed.is_some()) {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Rapport global interdit sous portée projet restreinte"),
        });
    }
    enforce_target_project_visibility(
        resolved,
        explicit_project,
        allowed,
        "Sujet de rapport introuvable",
    )?;
    Ok(resolved)
}

type ReportRowTuple = (
    String,
    Option<String>,
    String,
    String,
    i64,
    String,
    String,
    i64,
    i64,
    String,
    String,
    String,
    String,
    String,
    String,
    i64,
    Option<String>,
);

pub(super) fn read_report_snapshot_row_conn(
    conn: &Connection,
    report_id: Uuid,
) -> Result<ReportSnapshotRecord, StoreError> {
    let row: Option<ReportRowTuple> = conn
        .query_row(
            "SELECT report_id, project_id, subject_kind, subject_id, schema_version,
                    boundary, as_of_stream_id, as_of_sequence, access_policy_revision,
                    format, sections_json, missing_sources_json, content_hash,
                    created_by_principal_id, command_receipt_id, created_at_ms, data_workspace_id
               FROM report_snapshots
              WHERE report_id = ?1",
            [report_id.to_string()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                    r.get(14)?,
                    r.get(15)?,
                    r.get(16)?,
                ))
            },
        )
        .optional()?;
    let Some(tuple) = row else {
        return Err(StoreError::NotFound(String::from(
            "Rapport scellé introuvable",
        )));
    };
    parse_report_snapshot_row(tuple)
}

fn parse_report_snapshot_row(row: ReportRowTuple) -> Result<ReportSnapshotRecord, StoreError> {
    let (
        rid_str,
        pid_opt,
        subject_kind,
        subject_id,
        schema_ver,
        boundary,
        stream_str,
        stored_seq,
        stored_policy_rev,
        fmt_str,
        sections_json,
        missing_json,
        hash_str,
        creator,
        receipt_str,
        created_at_ms,
        data_workspace_id,
    ) = row;

    let parsed_rid = Uuid::parse_str(rid_str.trim()).map_err(|_| {
        StoreError::StorageCorrupt(String::from("report_snapshots.report_id invalide"))
    })?;
    let project_id = pid_opt
        .as_deref()
        .map(|s| parse_db_project_id(s, "report_snapshots.project_id"))
        .transpose()?;
    let schema_version = u32::try_from(schema_ver).map_err(|_| {
        StoreError::StorageCorrupt(String::from("report_snapshots.schema_version invalide"))
    })?;
    let as_of_stream_id: StreamId = stream_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("report_snapshots.as_of_stream_id invalide"))
    })?;
    let as_of_seq = u64::try_from(stored_seq).map_err(|_| {
        StoreError::StorageCorrupt(String::from("report_snapshots.as_of_sequence négative"))
    })?;
    let policy_revision = u64::try_from(stored_policy_rev).map_err(|_| {
        StoreError::StorageCorrupt(String::from(
            "report_snapshots.access_policy_revision négative",
        ))
    })?;
    let format = parse_store_report_format_str(&fmt_str)?;
    let sections: Vec<String> = serde_json::from_str(&sections_json).map_err(|e| {
        StoreError::StorageCorrupt(format!("report_snapshots.sections_json corrompu : {e}"))
    })?;
    let missing_sources: Vec<unleash_store::reports::MissingSourceEntry> =
        serde_json::from_str(&missing_json).map_err(|e| {
            StoreError::StorageCorrupt(format!(
                "report_snapshots.missing_sources_json corrompu : {e}"
            ))
        })?;
    let content_hash: Sha256Digest = hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("report_snapshots.content_hash invalide"))
    })?;
    let command_receipt_id: ReceiptId = receipt_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("report_snapshots.command_receipt_id invalide"))
    })?;

    Ok(ReportSnapshotRecord {
        report_id: parsed_rid,
        project_id,
        subject_kind,
        subject_id,
        schema_version,
        boundary,
        as_of_stream_id,
        as_of_sequence: Sequence::new(as_of_seq),
        access_policy_revision: Revision::new(policy_revision),
        format,
        sections,
        missing_sources,
        content_hash,
        created_by_principal_id: creator,
        command_receipt_id,
        created_at_ms: TimestampMs::new(created_at_ms),
        data_workspace_id,
    })
}

fn read_cas_bytes_or_missing_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    object_hash: Sha256Digest,
    missing_kind: &str,
) -> Result<(Option<Vec<u8>>, Vec<String>), StoreError> {
    let state: Option<String> = conn
        .query_row(
            "SELECT state FROM object_records WHERE object_hash = ?1",
            [object_hash.as_prefixed_str()],
            |r| r.get(0),
        )
        .optional()?;
    match state.as_deref() {
        None | Some("tombstone" | "deleting" | "prepared") => Ok((
            None,
            vec![format!(
                "{missing_kind}:{} (purged_or_unavailable)",
                object_hash.as_prefixed_str()
            )],
        )),
        Some("live" | "quarantined") => {
            let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, object_hash)?;
            Ok((Some(bytes), Vec::new()))
        }
        Some(other) => Err(StoreError::StorageCorrupt(format!(
            "object_records.state inconnu : {other}"
        ))),
    }
}

fn collect_report_evidence_refs_conn(
    conn: &Connection,
    report: &ReportSnapshotRecord,
) -> Result<(Vec<Value>, bool), StoreError> {
    let captured_report_id = report.report_id.to_string();
    let proj_str = report.project_id.map(|p| p.to_string());
    let mut stmt = conn.prepare(
        "SELECT e.evidence_id, e.kind, e.object_hash, e.snapshot_ref, e.availability, e.observed_at_ms
           FROM evidence e
           LEFT JOIN workflow_runs wr ON wr.run_id = e.run_id
           LEFT JOIN missions wm ON wm.mission_id = wr.mission_id
           LEFT JOIN actions a ON a.action_id = e.action_id
           LEFT JOIN workflow_runs awr ON awr.run_id = a.run_id
           LEFT JOIN missions awm ON awm.mission_id = awr.mission_id
          WHERE e.evidence_id IN (
                SELECT value FROM json_each(
                    (SELECT source_evidence_ids_json FROM report_snapshots WHERE report_id = ?1)
                )
            )
            AND (?4 IS NULL OR COALESCE(wm.project_id, a.project_id, awm.project_id) = ?4)
            AND (
                (?2 IN ('run', 'automation') AND COALESCE(e.run_id, a.run_id) = ?3)
                OR (?2 = 'mission' AND COALESCE(wr.mission_id, awr.mission_id) = ?3)
                OR (?2 = 'goal' AND COALESCE(wm.goal_id, awm.goal_id) = ?3)
                OR (?2 = 'project' AND COALESCE(wm.project_id, a.project_id, awm.project_id) = ?3)
                OR (?2 = 'action' AND e.action_id = ?3)
                OR (?2 IN ('global', 'daemon'))
                OR (?2 NOT IN ('run', 'automation', 'mission', 'goal', 'project', 'action', 'global', 'daemon')
                    AND a.subject_kind = ?2 AND a.subject_id = ?3)
            )
          ORDER BY e.observed_at_ms ASC, e.evidence_id ASC
          LIMIT 257",
    )?;
    let mut rows = stmt
        .query_map(
            params![
                captured_report_id,
                report.subject_kind.as_str(),
                report.subject_id.as_str(),
                proj_str
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let truncated = rows.len() > 256;
    if truncated {
        rows.truncate(256);
    }
    let mut refs = Vec::with_capacity(rows.len());
    for (eid, kind, obj_hash, snap_ref, availability, observed_at_ms) in rows {
        refs.push(json!({
            "evidence_id": eid,
            "kind": kind,
            "object_hash": obj_hash,
            "snapshot_ref": snap_ref.map(|s| redact_secrets_in_text(&s)),
            "availability": availability,
            "observed_at_ms": observed_at_ms,
        }));
    }
    Ok((refs, truncated))
}

fn redact_and_convert_report_bytes(
    report: &ReportSnapshotRecord,
    raw_bytes: &[u8],
    evidence_refs: &[Value],
    target_format: StoreReportFormat,
) -> Result<Vec<u8>, StoreError> {
    if report.format == StoreReportFormat::Json {
        let mut parsed: Value = serde_json::from_slice(raw_bytes).map_err(|e| {
            StoreError::StorageCorrupt(format!("contenu JSON du rapport scellé corrompu : {e}"))
        })?;
        if !evidence_refs.is_empty()
            && let Value::Object(ref mut map) = parsed
        {
            map.insert(
                String::from("evidence_refs"),
                Value::Array(evidence_refs.to_vec()),
            );
        }
        let redacted = redact_secrets_in_json(parsed);
        return convert_redacted_value_to_format(
            &format!("Rapport {}", report.report_id),
            &format!(
                "Sujet : `{}` `{}` | Stream : `{}` @ `{}`",
                redact_secrets_in_text(&report.subject_kind),
                redact_secrets_in_text(&report.subject_id),
                report.as_of_stream_id,
                report.as_of_sequence.as_u64()
            ),
            &redacted,
            target_format,
        );
    }

    let raw_text = String::from_utf8(raw_bytes.to_vec()).map_err(|_| {
        StoreError::StorageCorrupt(String::from("contenu UTF-8 du rapport scellé invalide"))
    })?;
    let redacted_text = redact_secrets_in_text(&raw_text);
    let sanitized_refs = redact_secrets_in_json(Value::Array(evidence_refs.to_vec()));
    match target_format {
        StoreReportFormat::Json => {
            let mut obj = serde_json::Map::new();
            obj.insert(String::from("report_id"), json!(report.report_id));
            obj.insert(String::from("source_format"), json!(report.format.as_str()));
            obj.insert(
                String::from("subject_kind"),
                json!(redact_secrets_in_text(&report.subject_kind)),
            );
            obj.insert(
                String::from("subject_id"),
                json!(redact_secrets_in_text(&report.subject_id)),
            );
            obj.insert(
                String::from("as_of_stream_id"),
                json!(report.as_of_stream_id),
            );
            obj.insert(String::from("as_of_sequence"), json!(report.as_of_sequence));
            obj.insert(String::from("body"), Value::String(redacted_text));
            if !evidence_refs.is_empty() {
                obj.insert(String::from("evidence_refs"), sanitized_refs);
            }
            Ok(canonicalize_to_vec(&Value::Object(obj))?)
        }
        StoreReportFormat::Markdown => {
            let mut md = redacted_text;
            if !evidence_refs.is_empty() {
                let pretty_refs = serde_json::to_string_pretty(&sanitized_refs)?;
                let _ = write!(
                    md,
                    "\n\n## Références de preuves\n\n```json\n{pretty_refs}\n```\n"
                );
            }
            Ok(md.into_bytes())
        }
        StoreReportFormat::Html => {
            let refs_html = if evidence_refs.is_empty() {
                String::new()
            } else {
                let pretty_refs = serde_json::to_string_pretty(&sanitized_refs)?;
                format!(
                    "<section><h2>Références de preuves</h2><pre>{}</pre></section>",
                    escape_html(&pretty_refs)
                )
            };
            if report.format == StoreReportFormat::Html {
                Ok(format!("{redacted_text}{refs_html}").into_bytes())
            } else {
                Ok(format!(
                    "<!doctype html><html><body><h1>Rapport {}</h1><p>{}:{}</p><pre>{}</pre>{}</body></html>",
                    report.report_id,
                    escape_html(&redact_secrets_in_text(&report.subject_kind)),
                    escape_html(&redact_secrets_in_text(&report.subject_id)),
                    escape_html(&redacted_text),
                    refs_html,
                )
                .into_bytes())
            }
        }
    }
}

fn convert_redacted_value_to_format(
    heading: &str,
    subtitle: &str,
    redacted_val: &Value,
    target_format: StoreReportFormat,
) -> Result<Vec<u8>, StoreError> {
    match target_format {
        StoreReportFormat::Json => Ok(canonicalize_to_vec(redacted_val)?),
        StoreReportFormat::Markdown => {
            let pretty = serde_json::to_string_pretty(redacted_val)?;
            let mut md = format!("# {heading}\n\n- {subtitle}\n\n```json\n{pretty}\n```\n");
            if md.ends_with('\n') {
                return Ok(md.into_bytes());
            }
            md.push('\n');
            Ok(md.into_bytes())
        }
        StoreReportFormat::Html => {
            let pretty = serde_json::to_string_pretty(redacted_val)?;
            let html = format!(
                "<!doctype html><html><body><h1>{}</h1><p>{}</p><pre>{}</pre></body></html>",
                escape_html(heading),
                escape_html(subtitle),
                escape_html(&pretty),
            );
            Ok(html.into_bytes())
        }
    }
}

fn is_sensitive_json_key(key: &str) -> bool {
    const PATTERNS: [&str; 22] = [
        "secret",
        "token",
        "password",
        "passwd",
        "api_key",
        "apikey",
        "api-key",
        "authorization",
        "credential",
        "private_key",
        "private-key",
        "access_key",
        "access-key",
        "refresh_token",
        "client_secret",
        "code_verifier",
        "auth_code",
        "bearer",
        "cookie",
        "session_secret",
        "signing_key",
        "oauth_secret",
    ];
    let lower = key.to_ascii_lowercase();
    PATTERNS.iter().any(|pat| lower.contains(pat))
}

fn redact_pem_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(begin_pos) = rest.find("-----BEGIN ") {
        let Some(head_tail) = rest.get(begin_pos..) else {
            break;
        };
        let Some(header_end) = head_tail
            .get(11..)
            .and_then(|after_begin| after_begin.find("-----"))
            .map(|idx| 11 + idx + 5)
        else {
            out.push_str(rest);
            return out;
        };
        let header = head_tail.get(..header_end).unwrap_or("");
        if !header.to_ascii_uppercase().contains("PRIVATE KEY") {
            let step = begin_pos + header_end;
            out.push_str(rest.get(..step).unwrap_or(""));
            rest = rest.get(step..).unwrap_or("");
            continue;
        }
        out.push_str(rest.get(..begin_pos).unwrap_or(""));
        out.push_str("[REDACTED_PRIVATE_KEY]");
        let after_header = head_tail.get(header_end..).unwrap_or("");
        if let Some(end_marker) = after_header.find("-----END ") {
            let after_end_marker = after_header.get(end_marker + 9..).unwrap_or("");
            if let Some(close_dashes) = after_end_marker.find("-----") {
                rest = after_end_marker.get(close_dashes + 5..).unwrap_or("");
                continue;
            }
        }
        return out;
    }
    out.push_str(rest);
    out
}

pub(super) fn redact_url_credentials(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(scheme_pos) = rest.find("://") {
        let after_scheme = scheme_pos + 3;
        out.push_str(rest.get(..after_scheme).unwrap_or(""));
        rest = rest.get(after_scheme..).unwrap_or("");
        let authority_end = rest
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, '/' | '?' | '#' | '"' | '\'' | ')' | '>' | ',' | ';')
            })
            .unwrap_or(rest.len());
        let authority = rest.get(..authority_end).unwrap_or("");
        if let Some(at_pos) = authority.rfind('@')
            && authority.get(..at_pos).is_some_and(|u| !u.is_empty())
            && authority.get(at_pos + 1..).is_some_and(|h| !h.is_empty())
        {
            out.push_str("[REDACTED]@");
            out.push_str(authority.get(at_pos + 1..).unwrap_or(""));
            rest = rest.get(authority_end..).unwrap_or("");
        }
    }
    out.push_str(rest);
    out
}

const fn is_secret_token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '+' | '/' | '=')
}

fn redact_prefixed_tokens(input: &str) -> String {
    const PREFIXES: [&str; 12] = [
        "sk-",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "AKIA",
        "xoxb-",
        "xoxp-",
        "glpat-",
        "eyJ",
    ];
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while let Some(slice) = input.get(i..) {
        if slice.is_empty() {
            break;
        }
        if slice.len() >= 7
            && slice
                .get(..7)
                .is_some_and(|h| h.eq_ignore_ascii_case("bearer "))
        {
            let after = slice.get(7..).unwrap_or("");
            let tok_len = after
                .char_indices()
                .take_while(|(_, c)| is_secret_token_char(*c))
                .last()
                .map_or(0, |(idx, c)| idx + c.len_utf8());
            if tok_len >= 4 {
                out.push_str("Bearer [REDACTED]");
                i += 7 + tok_len;
                continue;
            }
        }
        if slice.len() >= 6
            && slice
                .get(..6)
                .is_some_and(|h| h.eq_ignore_ascii_case("basic "))
        {
            let after = slice.get(6..).unwrap_or("");
            let tok_len = after
                .char_indices()
                .take_while(|(_, c)| is_secret_token_char(*c))
                .last()
                .map_or(0, |(idx, c)| idx + c.len_utf8());
            if tok_len >= 6 {
                out.push_str("Basic [REDACTED]");
                i += 6 + tok_len;
                continue;
            }
        }
        if let Some(prefix) = PREFIXES.iter().find(|p| slice.starts_with(*p)) {
            let prev_ok = i == 0
                || input
                    .get(..i)
                    .and_then(|head| head.chars().next_back())
                    .is_none_or(|c| !c.is_ascii_alphanumeric());
            if prev_ok {
                let after = slice.get(prefix.len()..).unwrap_or("");
                let tok_len = after
                    .char_indices()
                    .take_while(|(_, c)| is_secret_token_char(*c))
                    .last()
                    .map_or(0, |(idx, c)| idx + c.len_utf8());
                let min_len = if *prefix == "eyJ" { 16 } else { 4 };
                if tok_len >= min_len {
                    out.push_str("[REDACTED]");
                    i += prefix.len() + tok_len;
                    continue;
                }
            }
        }
        if let Some(ch) = slice.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn is_sensitive_kv_key(key: &str) -> bool {
    let norm = key.to_ascii_lowercase().replace('-', "_");
    matches!(
        norm.as_str(),
        "api_key"
            | "apikey"
            | "token"
            | "secret"
            | "password"
            | "passwd"
            | "authorization"
            | "credential"
            | "credentials"
            | "bearer"
            | "cookie"
            | "code_verifier"
            | "auth_code"
    ) || [
        "_token",
        "_secret",
        "_password",
        "_passwd",
        "_api_key",
        "_apikey",
        "_key",
        "_credential",
        "_credentials",
    ]
    .iter()
    .any(|suffix| norm.ends_with(suffix))
}

pub(super) fn redact_inline_kv_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while let Some(slice) = input.get(i..) {
        if slice.is_empty() {
            break;
        }
        let prev_ok = i == 0
            || input
                .get(..i)
                .and_then(|head| head.chars().next_back())
                .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
        if prev_ok {
            let key_len = slice
                .char_indices()
                .take_while(|(_, c)| c.is_ascii_alphanumeric() || matches!(*c, '_' | '-'))
                .last()
                .map_or(0, |(idx, c)| idx + c.len_utf8());
            if key_len > 0
                && slice.get(key_len..key_len + 1) == Some("=")
                && let Some(key) = slice.get(..key_len)
                && is_sensitive_kv_key(key)
            {
                let after = slice.get(key_len + 1..).unwrap_or("");
                out.push_str(key);
                out.push('=');
                if let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'')
                    && let Some(after_q) = after.get(1..)
                    && let Some(end_q) = after_q.find(quote)
                    && !after_q
                        .get(..end_q)
                        .is_some_and(|s| s.contains('\n') || s.contains('\r'))
                {
                    out.push(quote);
                    out.push_str("[REDACTED]");
                    out.push(quote);
                    i += key_len + 1 + 1 + end_q + 1;
                    continue;
                }
                let val_len = after
                    .char_indices()
                    .take_while(|(_, c)| {
                        !c.is_whitespace() && !matches!(*c, '&' | ';' | '"' | '\'' | ',' | ')')
                    })
                    .last()
                    .map_or(0, |(idx, c)| idx + c.len_utf8());
                out.push_str("[REDACTED]");
                i += key_len + 1 + val_len;
                continue;
            }
        }
        if let Some(ch) = slice.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

pub(super) fn redact_secrets_in_text(input: &str) -> String {
    let step1 = redact_pem_blocks(input);
    let step2 = redact_url_credentials(&step1);
    let step3 = redact_prefixed_tokens(&step2);
    redact_inline_kv_secrets(&step3)
}

fn redact_secrets_in_json(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if is_sensitive_json_key(&k) {
                    out.insert(k, Value::String(String::from("[REDACTED]")));
                } else {
                    out.insert(k, redact_secrets_in_json(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => {
            Value::Array(items.into_iter().map(redact_secrets_in_json).collect())
        }
        Value::String(s) => Value::String(redact_secrets_in_text(&s)),
        other => other,
    }
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

fn parse_requested_bundle_version(raw: &str) -> Result<u64, StoreError> {
    let trimmed = raw.trim().trim_start_matches('v');
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("latest") {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("target_ref.version doit être une version exacte"),
        });
    }
    trimmed
        .parse::<u64>()
        .map_err(|_| StoreError::InvalidArgument {
            reason: None,
            message: String::from("target_ref.version invalide"),
        })
}

fn resolve_bundle_registry_version_conn(
    conn: &Connection,
    kind_filter: Option<StudioEntryKind>,
    target_ref: &TypedRef,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<RegistryVersionRecord, StoreError> {
    let version_req = target_ref
        .version
        .as_deref()
        .map(parse_requested_bundle_version)
        .transpose()?;

    match resolve_version_by_ref_conn(conn, kind_filter, target_ref.id.trim()) {
        Ok(rec) => {
            if let Some(expected_ver) = version_req
                && rec.version != expected_ver
            {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::PublicationConflict),
                    message: String::from(
                        "target_ref.version ne correspond pas à la version référencée",
                    ),
                });
            }
            Ok(rec)
        }
        Err(StoreError::NotFound(_)) if version_req.is_some() => {
            let expected_ver = version_req.unwrap_or(0);
            let ver_i64 = i64::try_from(expected_ver).map_err(|_| StoreError::InvalidArgument {
                reason: None,
                message: String::from("target_ref.version hors bornes"),
            })?;
            let kind_str = kind_filter.map(StudioEntryKind::as_str);
            let mut stmt = conn.prepare(
                "SELECT registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id,
                        version, schema_version, content_hash, publication_state, author_principal_id,
                        discovery_receipt_id, evaluation_report_id, published_at_ms
                   FROM registry_versions
                  WHERE (?1 IS NULL OR entry_kind = ?1)
                    AND entry_id = ?2
                    AND version = ?3
                  ORDER BY CASE scope_kind WHEN 'project' THEN 0 WHEN 'repository' THEN 1 ELSE 2 END ASC",
            )?;
            let rows = stmt
                .query_map(
                    params![kind_str, target_ref.id.trim(), ver_i64],
                    map_registry_version_row_sql,
                )?
                .collect::<Result<Vec<_>, _>>()?;
            for item in rows {
                let rec = item?;
                if check_registry_read_visibility(
                    conn,
                    rec.scope_kind,
                    &rec.scope_owner_key,
                    explicit_project,
                    allowed,
                )? {
                    return Ok(rec);
                }
            }
            Err(StoreError::NotFound(String::from(
                "version de registre introuvable",
            )))
        }
        Err(err) => Err(err),
    }
}

fn check_bundle_scope_kind_match(
    requested: Option<ScopeKind>,
    actual: RegistryScopeKind,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    let Some(req) = requested else {
        return Ok(());
    };
    if req == ScopeKind::Global && allowed.is_some() {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Portée globale refusée sous session projet restreinte"),
        });
    }
    let matches = matches!(
        (req, actual),
        (ScopeKind::Global, RegistryScopeKind::Global)
            | (ScopeKind::Project, RegistryScopeKind::Project)
            | (ScopeKind::Repository, RegistryScopeKind::Repository)
    );
    if !matches {
        return Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("scope_kind demandé incompatible avec l'artefact cible"),
        });
    }
    Ok(())
}

fn collect_dependency_refs_from_json(value: &Value, out: &mut Vec<String>) {
    let Some(obj) = value.as_object() else {
        return;
    };
    for array_key in ["dependencies", "required_skills", "skills", "roles"] {
        if let Some(arr) = obj.get(array_key).and_then(Value::as_array) {
            for item in arr {
                match item {
                    Value::String(s) if !s.trim().is_empty() => out.push(s.trim().to_owned()),
                    Value::Object(m) => {
                        for id_key in [
                            "registry_version_id",
                            "version_id",
                            "skill_version_id",
                            "role_version_id",
                            "id",
                        ] {
                            if let Some(s) = m.get(id_key).and_then(Value::as_str)
                                && !s.trim().is_empty()
                            {
                                out.push(s.trim().to_owned());
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    if let Some(entry_skill) = obj.get("entry_skill_version_id").and_then(Value::as_str)
        && !entry_skill.trim().is_empty()
    {
        out.push(entry_skill.trim().to_owned());
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "ExportBundle : résolution cible exacte (kind/version/digest/scope_kind), dépendances transitives et rédaction stricte"
)]
fn build_export_bundle_document_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    cmd: &CommandEnvelope,
    payload: &ExportBundlePayload,
    format: StoreReportFormat,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(Uuid, Option<ProjectId>, Vec<u8>), StoreError> {
    if let Some(ep) = cmd.project_id
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    if payload.scope_kind == Some(ScopeKind::Global) && allowed.is_some() {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("ExportBundle global refusé sous portée projet restreinte"),
        });
    }
    if let Some(ref raw_ver) = payload.target_ref.version {
        let _ = parse_requested_bundle_version(raw_ver)?;
    }

    let mut visited = BTreeSet::new();
    let mut dep_refs = Vec::new();
    let (resolved_project, target_key, artifact_json) = match payload.target_ref.kind.as_str() {
        "role" | "role_version" | "skill" | "skill_version" | "registry_version" | "automation"
        | "automation_version" => {
            let kind_filter = match payload.target_ref.kind.as_str() {
                "role" | "role_version" => Some(StudioEntryKind::Role),
                "skill" | "skill_version" => Some(StudioEntryKind::Skill),
                _ => None,
            };
            let rec = resolve_bundle_registry_version_conn(
                conn,
                kind_filter,
                &payload.target_ref,
                cmd.project_id,
                allowed,
            )?;
            enforce_registry_read_scope(
                conn,
                rec.scope_kind,
                &rec.scope_owner_key,
                cmd.project_id,
                allowed,
            )?;
            check_bundle_scope_kind_match(payload.scope_kind, rec.scope_kind, allowed)?;
            if let Some(expected_digest) = payload.target_ref.digest
                && rec.content_hash != expected_digest
            {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::PublicationConflict),
                    message: String::from(
                        "target_ref.digest ne correspond pas à l'empreinte de la version",
                    ),
                });
            }
            let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, rec.content_hash)?;
            let doc_val: Value = serde_json::from_slice(&bytes).map_err(|e| {
                StoreError::StorageCorrupt(format!("contenu JSON du bundle corrompu : {e}"))
            })?;
            if payload.include_dependencies {
                collect_dependency_refs_from_json(&doc_val, &mut dep_refs);
            }
            let pid = match rec.scope_kind {
                RegistryScopeKind::Project => Some(parse_db_project_id(
                    &rec.scope_owner_key,
                    "registry_versions.scope_owner_key",
                )?),
                RegistryScopeKind::Repository => cmd.project_id,
                RegistryScopeKind::Global => None,
            };
            visited.insert(rec.registry_version_id.clone());
            let art = json!({
                "kind": rec.entry_kind.as_str(),
                "registry_version_id": rec.registry_version_id,
                "scope_kind": rec.scope_kind.as_str(),
                "scope_owner_key": rec.scope_owner_key,
                "entry_id": rec.entry_id,
                "version": rec.version,
                "publication_state": rec.publication_state.as_str(),
                "content_hash": rec.content_hash.as_prefixed_str(),
                "document": redact_secrets_in_json(doc_val),
            });
            (pid, format!("reg:{}", rec.registry_version_id), art)
        }
        "workflow" | "workflow_version" => {
            let row: Option<(Option<String>, String, String, Option<i64>)> = conn
                .query_row(
                    "SELECT w.publication_project_id, w.visibility, w.content_hash, rv.version
                       FROM workflow_versions w
                       LEFT JOIN registry_versions rv ON rv.registry_version_id = w.registry_version_id
                      WHERE w.workflow_version_id = ?1",
                    [payload.target_ref.id.trim()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let Some((proj_opt, visibility, hash_str, ver_opt)) = row else {
                return Err(StoreError::NotFound(String::from(
                    "version de workflow introuvable",
                )));
            };
            let pid = proj_opt
                .as_deref()
                .map(|s| parse_db_project_id(s, "workflow_versions.publication_project_id"))
                .transpose()?;
            enforce_target_project_visibility(
                pid,
                cmd.project_id,
                allowed,
                "version de workflow introuvable",
            )?;
            let actual_scope = if pid.is_some() {
                RegistryScopeKind::Project
            } else {
                RegistryScopeKind::Global
            };
            check_bundle_scope_kind_match(payload.scope_kind, actual_scope, allowed)?;
            if let Some(ref raw_ver) = payload.target_ref.version {
                let req_ver = parse_requested_bundle_version(raw_ver)?;
                let actual_ver = ver_opt
                    .map(|v| {
                        u64::try_from(v).map_err(|_| {
                            StoreError::StorageCorrupt(String::from(
                                "registry_versions.version négative",
                            ))
                        })
                    })
                    .transpose()?;
                if actual_ver != Some(req_ver) {
                    return Err(StoreError::ContractViolation {
                        reason: Some(ReasonCode::PublicationConflict),
                        message: String::from(
                            "target_ref.version ne correspond pas à la version de workflow",
                        ),
                    });
                }
            }
            let content_hash: Sha256Digest = hash_str.parse().map_err(|_| {
                StoreError::StorageCorrupt(String::from("workflow_versions.content_hash invalide"))
            })?;
            if let Some(expected_digest) = payload.target_ref.digest
                && content_hash != expected_digest
            {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::PublicationConflict),
                    message: String::from(
                        "target_ref.digest ne correspond pas à l'empreinte du workflow",
                    ),
                });
            }
            let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, content_hash)?;
            let doc_val: Value = serde_json::from_slice(&bytes).map_err(|e| {
                StoreError::StorageCorrupt(format!("contenu JSON du workflow corrompu : {e}"))
            })?;
            if payload.include_dependencies {
                collect_dependency_refs_from_json(&doc_val, &mut dep_refs);
            }
            let wid = payload.target_ref.id.trim().to_owned();
            visited.insert(wid.clone());
            let art = json!({
                "kind": "workflow_version",
                "workflow_version_id": wid,
                "visibility": visibility,
                "content_hash": content_hash.as_prefixed_str(),
                "document": redact_secrets_in_json(doc_val),
            });
            (pid, format!("wf:{wid}"), art)
        }
        _ => {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("nature de bundle non supportée"),
            });
        }
    };

    let mut resolved_deps = Vec::new();
    let mut idx = 0_usize;
    while let Some(dep_ref) = dep_refs.get(idx).cloned() {
        idx = idx.saturating_add(1);
        let dep_rec = resolve_version_by_ref_conn(conn, None, &dep_ref)?;
        if !visited.insert(dep_rec.registry_version_id.clone()) {
            continue;
        }
        enforce_registry_read_scope(
            conn,
            dep_rec.scope_kind,
            &dep_rec.scope_owner_key,
            cmd.project_id,
            allowed,
        )?;
        let dep_bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, dep_rec.content_hash)?;
        let dep_val: Value = serde_json::from_slice(&dep_bytes)
            .map_err(|e| StoreError::StorageCorrupt(format!("dépendance JSON corrompue : {e}")))?;
        collect_dependency_refs_from_json(&dep_val, &mut dep_refs);
        resolved_deps.push(json!({
            "kind": dep_rec.entry_kind.as_str(),
            "registry_version_id": dep_rec.registry_version_id,
            "entry_id": dep_rec.entry_id,
            "version": dep_rec.version,
            "publication_state": dep_rec.publication_state.as_str(),
            "content_hash": dep_rec.content_hash.as_prefixed_str(),
            "document": redact_secrets_in_json(dep_val),
        }));
    }

    let export_id = derive_uuid(cmd.command_id.as_uuid(), "export-bundle");
    let canonical_bundle = json!({
        "schema_version": 1,
        "export_id": export_id,
        "kind": "bundle_export",
        "target_ref": {
            "kind": payload.target_ref.kind,
            "id": payload.target_ref.id,
            "version": payload.target_ref.version,
            "digest": payload.target_ref.digest,
        },
        "scope_kind": payload.scope_kind,
        "include_dependencies": payload.include_dependencies,
        "secrets_redacted": true,
        "artifact": artifact_json,
        "dependencies": resolved_deps,
    });
    let rendered_bytes = convert_redacted_value_to_format(
        &format!("Bundle {target_key}"),
        &format!(
            "Export {} | format={} | include_dependencies={}",
            export_id,
            format.as_str(),
            payload.include_dependencies
        ),
        &canonical_bundle,
        format,
    )?;
    let rendered_sha = Sha256Digest::from_bytes(&rendered_bytes);
    let manifest_files = vec![json!({
        "path": format!("bundle-{export_id}.{}", format.as_str()),
        "media_type": format.media_type(),
        "byte_length": u64::try_from(rendered_bytes.len()).unwrap_or(u64::MAX),
        "sha256": rendered_sha.as_prefixed_str(),
    })];
    let rendered_str = String::from_utf8(rendered_bytes).map_err(|_| {
        StoreError::StorageCorrupt(String::from("rendu ExportBundle UTF-8 invalide"))
    })?;
    let mut envelope_obj = match canonical_bundle {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    envelope_obj.insert(String::from("format"), json!(format.as_str()));
    envelope_obj.insert(String::from("manifest_files"), Value::Array(manifest_files));
    envelope_obj.insert(String::from("bundle_content"), Value::String(rendered_str));
    let export_bytes = canonicalize_to_vec(&Value::Object(envelope_obj))?;
    Ok((export_id, resolved_project, export_bytes))
}

pub(super) fn evaluate_report_completeness(
    format: StoreReportFormat,
    requested_sections: &[String],
    no_missing_sources: bool,
    content_available: bool,
    content_value: Option<&Value>,
    content_utf8: Option<&str>,
) -> bool {
    if !content_available || !no_missing_sources || requested_sections.is_empty() {
        return false;
    }
    match format {
        StoreReportFormat::Json => {
            let Some(val) = content_value else {
                return false;
            };
            if val.get("status").and_then(Value::as_str) == Some("partial") {
                return false;
            }
            let Some(sections_obj) = val.get("sections").and_then(Value::as_object) else {
                return false;
            };
            requested_sections.iter().all(|sec_name| {
                sections_obj
                    .get(sec_name)
                    .and_then(|s| s.get("status"))
                    .and_then(Value::as_str)
                    == Some("complete")
            })
        }
        StoreReportFormat::Markdown => {
            requested_sections
                .iter()
                .all(|s| is_supported_report_section(s))
                && content_utf8.is_some_and(|txt| !txt.contains("- Statut : `partial`"))
        }
        StoreReportFormat::Html => {
            requested_sections
                .iter()
                .all(|s| is_supported_report_section(s))
                && content_utf8.is_some_and(|txt| !txt.contains("<p>status=partial</p>"))
        }
    }
}

pub(super) fn map_report_record_to_wire(
    rec: &ReportSnapshotRecord,
    content_value: Option<&Value>,
    content_utf8: Option<&str>,
    missing_sources: &[unleash_store::reports::MissingSourceEntry],
    content_available: bool,
) -> ReportSnapshotProjection {
    let missing = missing_sources
        .iter()
        .map(|m| format!("{}:{} ({})", m.kind, m.reference, m.reason))
        .collect::<Vec<_>>();
    let sections = content_value
        .and_then(|v| v.get("sections").cloned())
        .unwrap_or_else(|| json!({ "requested": rec.sections }));
    let deliverables_arr = sections.get("deliverables").and_then(|d| {
        d.as_array()
            .or_else(|| d.get("items").and_then(Value::as_array))
    });
    let rows = deliverables_arr
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let key = item.get("action_id").and_then(Value::as_str)?;
                    let verdict = item
                        .get("state")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    Some(ReportRowProjection {
                        key: key.to_owned(),
                        verdict: verdict.to_owned(),
                        evidence_ref: None,
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let is_complete = evaluate_report_completeness(
        rec.format,
        &rec.sections,
        missing.is_empty(),
        content_available,
        content_value,
        content_utf8,
    );

    ReportSnapshotProjection {
        report_id: rec.report_id.to_string(),
        project_id: rec.project_id,
        subject_kind: rec.subject_kind.clone(),
        subject_id: rec.subject_id.clone(),
        scope: rec.subject_kind.clone(),
        title: format!("{} {}", rec.subject_kind, rec.subject_id),
        status: String::from(if is_complete { "complete" } else { "partial" }),
        schema_version: rec.schema_version,
        boundary: rec.boundary.clone(),
        as_of_stream_id: rec.as_of_stream_id,
        as_of_sequence: rec.as_of_sequence,
        access_policy_revision: rec.access_policy_revision.as_u64(),
        format: store_to_wire_report_format(rec.format),
        sections,
        rows,
        missing_sources: missing,
        content_hash: rec.content_hash,
        created_by_principal_id: rec.created_by_principal_id.clone(),
        command_receipt_id: rec.command_receipt_id,
        revision: 1,
        created_at_ms: rec.created_at_ms.as_i64(),
    }
}

pub(super) fn wire_to_store_report_format(
    fmt: WireReportFormat,
) -> Result<StoreReportFormat, StoreError> {
    match fmt {
        WireReportFormat::Json => Ok(StoreReportFormat::Json),
        WireReportFormat::Markdown => Ok(StoreReportFormat::Markdown),
        WireReportFormat::Html => Ok(StoreReportFormat::Html),
        _ => Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("format de rapport inconnu"),
        }),
    }
}

pub(super) const fn store_to_wire_report_format(fmt: StoreReportFormat) -> WireReportFormat {
    match fmt {
        StoreReportFormat::Json => WireReportFormat::Json,
        StoreReportFormat::Markdown => WireReportFormat::Markdown,
        StoreReportFormat::Html => WireReportFormat::Html,
    }
}

pub(super) fn parse_store_report_format_str(raw: &str) -> Result<StoreReportFormat, StoreError> {
    match raw {
        "json" => Ok(StoreReportFormat::Json),
        "markdown" => Ok(StoreReportFormat::Markdown),
        "html" => Ok(StoreReportFormat::Html),
        other => Err(StoreError::StorageCorrupt(format!(
            "report_snapshots.format inconnu : {other}"
        ))),
    }
}

pub(super) fn enforce_evidence_project_scope_sql(
    conn: &Connection,
    evidence_id: EvidenceId,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(), StoreError> {
    if let Some(ep) = explicit_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let row: Option<(Option<String>, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT COALESCE(wm.project_id, a.project_id, awm.project_id), e.run_id, e.action_id
               FROM evidence e
               LEFT JOIN workflow_runs wr ON wr.run_id = e.run_id
               LEFT JOIN missions wm ON wm.mission_id = wr.mission_id
               LEFT JOIN actions a ON a.action_id = e.action_id
               LEFT JOIN workflow_runs awr ON awr.run_id = a.run_id
               LEFT JOIN missions awm ON awm.mission_id = awr.mission_id
              WHERE e.evidence_id = ?1",
            [evidence_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((proj_opt, run_opt, _act_opt)) = row else {
        return Err(StoreError::NotFound(String::from("Preuve introuvable")));
    };
    if proj_opt.is_none() && run_opt.is_some() {
        return Err(StoreError::StorageCorrupt(String::from(
            "lignée projet absente sur evidence.run_id",
        )));
    }
    let resolved = proj_opt
        .as_deref()
        .map(|s| parse_db_project_id(s, "evidence.project_id"))
        .transpose()?;
    enforce_target_project_visibility(resolved, explicit_project, allowed, "Preuve introuvable")
}

pub(super) fn enforce_run_project_scope_sql(
    conn: &Connection,
    run_id: RunId,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
    non_oracle: bool,
) -> Result<ProjectId, StoreError> {
    if let Some(ep) = explicit_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let proj_raw: Option<String> = conn
        .query_row(
            "SELECT m.project_id
               FROM workflow_runs r
               JOIN missions m ON m.mission_id = r.mission_id
              WHERE r.run_id = ?1",
            [run_id.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let proj_str = proj_raw.ok_or_else(|| StoreError::NotFound(String::from("run introuvable")))?;
    let pid = parse_db_project_id(&proj_str, "missions.project_id")?;
    if explicit_project.is_some_and(|ep| ep != pid)
        || allowed.is_some_and(|set| !set.contains(&pid))
    {
        if non_oracle {
            return Err(StoreError::NotFound(String::from("run introuvable")));
        }
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Run hors du périmètre projet autorisé"),
        });
    }
    Ok(pid)
}

pub(super) fn map_knowledge_entity_kinds(
    kinds: Option<&[String]>,
) -> Result<Vec<KnowledgeEntityKind>, IpcError> {
    let Some(list) = kinds else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for raw in list {
        match raw.as_str() {
            "snapshot" | "source_snapshot" => out.push(KnowledgeEntityKind::SourceSnapshot),
            "workspace" | "artifact" => out.push(KnowledgeEntityKind::Workspace),
            "document" | "discovery_receipt" => out.push(KnowledgeEntityKind::DiscoveryReceipt),
            "symbol" | "relation" | "registry_entry" => {
                out.push(KnowledgeEntityKind::RegistryEntry);
            }
            _ => return Err(invalid_projection()),
        }
    }
    Ok(out)
}

pub(super) fn parse_source_snapshot_kind(raw: &str) -> Result<SourceSnapshotKind, StoreError> {
    match raw {
        "git_snapshot" => Ok(SourceSnapshotKind::GitSnapshot),
        "resource_snapshot" => Ok(SourceSnapshotKind::ResourceSnapshot),
        "file_snapshot" => Ok(SourceSnapshotKind::FileSnapshot),
        "registry_version" => Ok(SourceSnapshotKind::RegistryVersion),
        other => Err(StoreError::StorageCorrupt(format!(
            "source_kind inconnu : {other}"
        ))),
    }
}

pub(super) fn parse_source_consistency(raw: &str) -> Result<SourceSnapshotConsistency, StoreError> {
    match raw {
        "git_tree_coherent" => Ok(SourceSnapshotConsistency::GitTreeCoherent),
        "atomic_fs_coherent" => Ok(SourceSnapshotConsistency::AtomicFsCoherent),
        "immutable_version_coherent" => Ok(SourceSnapshotConsistency::ImmutableVersionCoherent),
        "unverified" => Ok(SourceSnapshotConsistency::Unverified),
        "inconsistent" => Ok(SourceSnapshotConsistency::Inconsistent),
        other => Err(StoreError::StorageCorrupt(format!(
            "consistency inconnu : {other}"
        ))),
    }
}

pub(super) fn knowledge_ctx(actor_id: &ActorId, cmd: &CommandEnvelope) -> KnowledgeCommandContext {
    KnowledgeCommandContext {
        actor_id: actor_id.clone(),
        command_id: cmd.command_id,
        request_id: cmd.request_id,
        authority_generation: cmd.authority_generation,
    }
}
