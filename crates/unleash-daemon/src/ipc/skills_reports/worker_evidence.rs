// SPDX-License-Identifier: Apache-2.0

use super::super::{
    DaemonRuntimeState, decode_command_payload, internal_ipc_error,
    publish_committed_events_ordered,
};
use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;
use std::sync::Arc;
use unleash_domain::ProjectId;
use unleash_domain::ReceiptId;
use unleash_domain::Revision;
use unleash_domain::RunId;
use unleash_domain::Sha256Digest;
use unleash_domain::TimestampMs;
use unleash_harness::contract::SealedCursor;
use unleash_harness::contract::parse_claim_value;
use unleash_protocol::CommandEnvelope;
use unleash_protocol::CommandReceipt;
use unleash_protocol::IpcError;
use unleash_protocol::ReasonCode;
use unleash_protocol::ReceiptState;
use unleash_protocol::canonicalize_to_vec;
use unleash_protocol::dto::RecordClaimPayload;
use unleash_protocol::dto::RecordJudgmentPayload;
use unleash_protocol::dto::RecordObservationPayload;
use unleash_protocol::parse_json_value_strict;
use unleash_store::StoreError;
use unleash_store::WriteCriticality;
use uuid::Uuid;

use super::primitives::{
    DirectEventParams, check_daemon_guard_conn, check_direct_replay_tx, compute_wire_digest,
    derive_uuid, insert_direct_event_and_outbox_tx, insert_direct_receipt_last_tx, invalid_cmd,
    preflight_command_guard, read_monotonic_event_now_conn, read_verified_cas_bytes_conn,
    release_cas_handle, stage_cas_handle, tx_publish_cas_handle,
};
use super::studio_helpers::enforce_target_project_visibility;
use super::worker_evidence_helpers::{
    F008ObsValidation, enforce_worker_channel_strict, extract_f008_obs_anchor_ids,
    is_valid_sha256_hex, next_events_sequence_conn,
    require_trusted_service_or_system_principal_conn, validate_f008_observation_doc_conn,
    verify_claim_anchor_conn, verify_claim_worker_principal_conn,
    verify_f008_obs_action_or_pre_dispatch_seal_conn, verify_judgment_evidence_inputs_conn,
    verify_observation_or_judgment_anchor_conn,
};

// ============================================================================
// Canal Worker uniquement : RecordClaim / RecordObservation / RecordJudgment
// ============================================================================

#[expect(
    clippy::too_many_lines,
    reason = "Validation worker-only stricte + ancrage invocation/attempt actif + écriture CAS atomique en 1 tx"
)]
pub(super) async fn cmd_record_claim(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    enforce_worker_channel_strict(session, cmd)?;
    preflight_command_guard(&state.store, cmd).await?;
    let payload: RecordClaimPayload =
        decode_command_payload(cmd, "Charge utile RecordClaim invalide ou champs inconnus")?;
    if payload.schema_version != "unleash.contract-claim.v1"
        || payload.statement.trim().is_empty()
        || payload.subject.subject_id.trim().is_empty()
        || payload.subject.scope_id.trim().is_empty()
        || payload.subject.snapshot_ref.id.trim().is_empty()
        || !is_valid_sha256_hex(&payload.subject.snapshot_ref.sha256)
    {
        return Err(invalid_cmd(
            cmd.command_id,
            "RecordClaim exige schema_version unleash.contract-claim.v1, subject, snapshot sha256 et statement valides",
        ));
    }
    if payload.run_id.is_none() && payload.action_id.is_none() {
        return Err(IpcError::from_reason(
            ReasonCode::OperationNotAuthorized,
            "Un claim worker doit référencer un run_id ou un action_id actif vérifiable",
        )
        .with_command_id(cmd.command_id));
    }

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let socket_pid = session.peer_creds.pid;
    let socket_owner_uid = session.peer_creds.uid;
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        enum ClaimPrep {
            Replayed(CommandReceipt),
            Stage {
                claim_uuid: Uuid,
                resolved_project: Option<ProjectId>,
                effective_run: Option<RunId>,
                obs_now: TimestampMs,
            },
        }
        let prep = store.read_snapshot(|conn, _| {
            let daemon = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            if let Some(replay) = check_direct_replay_tx(
                conn,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok(ClaimPrep::Replayed(replay.receipt));
            }
            verify_claim_worker_principal_conn(conn, &actor_ref)?;
            let (proj, run) = verify_claim_anchor_conn(
                conn,
                &daemon,
                &actor_ref,
                socket_pid,
                socket_owner_uid,
                payload.run_id,
                payload.action_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            let now = read_monotonic_event_now_conn(conn)?;
            Ok(ClaimPrep::Stage {
                claim_uuid: derive_uuid(cmd_clone.command_id.as_uuid(), "claim-evidence"),
                resolved_project: proj,
                effective_run: run,
                obs_now: now,
            })
        })?;

        let (claim_uuid, resolved_project, effective_run, obs_now) = match prep {
            ClaimPrep::Replayed(r) => return Ok::<_, StoreError>((r, false)),
            ClaimPrep::Stage {
                claim_uuid,
                resolved_project,
                effective_run,
                obs_now,
            } => (claim_uuid, resolved_project, effective_run, obs_now),
        };

        let claim_doc = json!({
            "claim_id": claim_uuid.to_string(),
            "author_ref": actor_ref,
            "schema_version": payload.schema_version,
            "subject": payload.subject,
            "statement": payload.statement,
            "proposition": payload.proposition,
            "observation_ids": payload.observation_ids,
        });
        parse_claim_value(&claim_doc).map_err(|err| StoreError::ContractViolation {
            reason: Some(ReasonCode::EvidenceProjectionInvalid),
            message: format!("claim non conforme au schéma unleash.contract-claim.v1 : {err}"),
        })?;
        let claim_bytes = canonicalize_to_vec(&claim_doc)?;
        let staged = stage_cas_handle(
            &store,
            &claim_bytes,
            "application/json",
            "evidence",
            &claim_uuid.to_string(),
        )?;
        let staged_tx = staged.clone();
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;

        let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let proj_str_opt = resolved_project.map(|p| p.to_string());
            let run_str_opt = effective_run.map(|r| r.to_string());
            let mut extra_freezes = Vec::new();
            if let Some(ref s) = proj_str_opt {
                extra_freezes.push(s.as_str());
            }
            if let Some(ref s) = run_str_opt {
                extra_freezes.push(s.as_str());
            }
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &extra_freezes)?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok((replay.receipt, false));
            }
            verify_claim_worker_principal_conn(tx, &actor_ref)?;
            let (tx_proj, tx_run) = verify_claim_anchor_conn(
                tx,
                &daemon,
                &actor_ref,
                socket_pid,
                socket_owner_uid,
                payload.run_id,
                payload.action_id,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;

            let object_hash = tx_publish_cas_handle(
                tx,
                id_gen.as_ref(),
                now,
                daemon.authority_generation,
                &staged_tx,
                "evidence",
                &claim_uuid.to_string(),
                "object_hash",
            )?;
            tx.execute(
                "INSERT INTO evidence(
                    evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                    producer_id, observed_at_ms, schema_version, supersedes_id, availability
                 ) VALUES(?1, 'claim', ?2, ?3, ?4, ?5, ?6, ?7, 1, NULL, 'available')",
                params![
                    claim_uuid.to_string(),
                    payload.action_id.map(|id| id.to_string()),
                    tx_run.map(|id| id.to_string()),
                    payload.subject.snapshot_ref.id,
                    object_hash.as_prefixed_str(),
                    actor_ref,
                    obs_now.as_i64(),
                ],
            )?;

            let receipt_id_typed = ReceiptId::from_uuid(id_gen.new_uuid());
            let seq = insert_direct_event_and_outbox_tx(
                tx,
                &daemon,
                &consumer_ver,
                now,
                id_gen.new_uuid(),
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id_typed,
                DirectEventParams {
                    aggregate_type: "evidence",
                    aggregate_id: &claim_uuid.to_string(),
                    aggregate_revision: Revision::new(1),
                    event_ordinal: 0,
                    event_type: "ClaimRecorded",
                    project_id: tx_proj,
                    sensitivity: "project",
                    payload: &json!({
                        "evidence_id": claim_uuid,
                        "kind": "claim",
                        "producer_id": actor_ref,
                        "run_id": tx_run,
                        "action_id": payload.action_id,
                        "snapshot_ref": payload.subject.snapshot_ref.id,
                        "object_hash": object_hash.as_prefixed_str(),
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
                receipt_id_typed,
                wire_digest,
                claim_uuid,
                Revision::new(1),
                ReceiptState::Completed,
                Some(seq),
                Some(seq),
                Some(format!("evidence:{claim_uuid}")),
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
    .map_err(|_| internal_ipc_error("RecordClaim interrompu", Some(cmd.command_id)))?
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
    reason = "Validation stricte producteur service/system + CAS vérifié + commit atomique en 1 tx"
)]
pub(super) async fn cmd_record_observation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    enforce_worker_channel_strict(session, cmd)?;
    preflight_command_guard(&state.store, cmd).await?;
    let payload: RecordObservationPayload = decode_command_payload(
        cmd,
        "Charge utile RecordObservation invalide ou champs inconnus",
    )?;
    if payload.adapter_id.trim().is_empty()
        || payload.adapter_provenance.trim().is_empty()
        || payload.schema_version == 0
        || payload.summary.trim().is_empty()
    {
        return Err(invalid_cmd(
            cmd.command_id,
            "RecordObservation exige adapter_id, adapter_provenance, summary et schema_version >= 1",
        ));
    }

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed, published_count) = tokio::task::spawn_blocking(move || {
        enum ObsPrep {
            Replayed(CommandReceipt),
            Ready {
                obs_uuid: Uuid,
                resolved_project: Option<ProjectId>,
                effective_run: Option<RunId>,
                bytes_to_stage: Option<Vec<u8>>,
                f008_kind: F008ObsValidation,
                pre_dispatch_anchor: Option<(String, String, &'static str)>,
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
                return Ok(ObsPrep::Replayed(replay.receipt));
            }
            require_trusted_service_or_system_principal_conn(conn, &actor_ref)?;
            let (proj, run) = verify_observation_or_judgment_anchor_conn(
                conn,
                payload.run_id,
                payload.action_id,
                cmd_clone.project_id,
                allowed.as_ref(),
                true,
            )?;
            let cas_live: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM object_records WHERE object_hash = ?1 AND state = 'live')",
                [payload.content_hash.as_prefixed_str()],
                |r| r.get(0),
            )?;
            let (bytes_to_stage, doc_val) = if cas_live {
                let bytes = read_verified_cas_bytes_conn(conn, &artifacts_dir, payload.content_hash)?;
                let doc = std::str::from_utf8(&bytes)
                    .ok()
                    .and_then(|s| parse_json_value_strict(s).ok());
                (None, doc)
            } else {
                let Some(ref map) = payload.payload else {
                    return Err(StoreError::EvidenceUnavailable(String::from(
                        "objet d'observation absent du CAS",
                    )));
                };
                let doc = Value::Object(map.clone());
                let canonical_bytes = canonicalize_to_vec(&doc)?;
                let compact_bytes = serde_json::to_vec(map)?;
                let staged_bytes = if Sha256Digest::from_bytes(&canonical_bytes) == payload.content_hash {
                    canonical_bytes
                } else if Sha256Digest::from_bytes(&compact_bytes) == payload.content_hash {
                    compact_bytes
                } else {
                    return Err(StoreError::ContractViolation {
                        reason: Some(ReasonCode::EvidenceUnavailable),
                        message: String::from(
                            "content_hash d'observation ne correspond pas au payload fourni",
                        ),
                    });
                };
                (Some(staged_bytes), Some(doc))
            };
            let (f008_kind, pre_dispatch_anchor) = match doc_val.as_ref() {
                Some(doc) => {
                    let kind = validate_f008_observation_doc_conn(
                        conn,
                        &artifacts_dir,
                        run,
                        payload.action_id,
                        doc,
                    )?;
                    (kind, extract_f008_obs_anchor_ids(doc))
                }
                None => (F008ObsValidation::None, None),
            };
            enforce_target_project_visibility(
                proj,
                cmd_clone.project_id,
                allowed.as_ref(),
                "ancrage hors périmètre projet",
            )?;
            Ok(ObsPrep::Ready {
                obs_uuid: derive_uuid(cmd_clone.command_id.as_uuid(), "observation-evidence"),
                resolved_project: proj,
                effective_run: run,
                bytes_to_stage,
                f008_kind,
                pre_dispatch_anchor,
            })
        })?;

        let (
            obs_uuid,
            resolved_project,
            effective_run,
            bytes_to_stage,
            f008_kind,
            pre_dispatch_anchor,
        ) = match prep {
            ObsPrep::Replayed(r) => return Ok::<_, StoreError>((r, false, 1_usize)),
            ObsPrep::Ready {
                obs_uuid,
                resolved_project,
                effective_run,
                bytes_to_stage,
                f008_kind,
                pre_dispatch_anchor,
            } => (
                obs_uuid,
                resolved_project,
                effective_run,
                bytes_to_stage,
                f008_kind,
                pre_dispatch_anchor,
            ),
        };

        let staged_opt = match bytes_to_stage {
            Some(ref bytes) => Some(stage_cas_handle(
                &store,
                bytes,
                "application/json",
                "evidence",
                &obs_uuid.to_string(),
            )?),
            None => None,
        };
        let snapshot_ref = payload
            .snapshot_ref
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("hash:{}", payload.content_hash));

        let staged_tx = staged_opt.clone();
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;

        let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let proj_str_opt = resolved_project.map(|p| p.to_string());
            let run_str_opt = effective_run.map(|r| r.to_string());
            let mut extra_freezes = Vec::new();
            if let Some(ref s) = proj_str_opt {
                extra_freezes.push(s.as_str());
            }
            if let Some(ref s) = run_str_opt {
                extra_freezes.push(s.as_str());
            }
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &extra_freezes)?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok((replay.receipt, false, 1_usize));
            }
            require_trusted_service_or_system_principal_conn(tx, &actor_ref)?;
            let (tx_proj, tx_run) = verify_observation_or_judgment_anchor_conn(
                tx,
                payload.run_id,
                payload.action_id,
                cmd_clone.project_id,
                allowed.as_ref(),
                true,
            )?;
            if let Some((ref doc_action_id, ref binding_id, kind_label)) = pre_dispatch_anchor {
                verify_f008_obs_action_or_pre_dispatch_seal_conn(
                    tx,
                    tx_run,
                    payload.action_id,
                    doc_action_id,
                    binding_id,
                    kind_label,
                )?;
            }
            enforce_target_project_visibility(
                tx_proj,
                cmd_clone.project_id,
                allowed.as_ref(),
                "ancrage hors périmètre projet",
            )?;
            if let Some(ref handle) = staged_tx {
                let _ = tx_publish_cas_handle(
                    tx,
                    id_gen.as_ref(),
                    now,
                    daemon.authority_generation,
                    handle,
                    "evidence",
                    &obs_uuid.to_string(),
                    "object_hash",
                )?;
            } else {
                let cas_live: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM object_records WHERE object_hash = ?1 AND state = 'live')",
                    [payload.content_hash.as_prefixed_str()],
                    |r| r.get(0),
                )?;
                if !cas_live {
                    return Err(StoreError::EvidenceUnavailable(String::from(
                        "objet d'observation absent ou non live",
                    )));
                }
            }
            tx.execute(
                "INSERT INTO evidence(
                    evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                    producer_id, observed_at_ms, schema_version, supersedes_id, availability
                 ) VALUES(?1, 'observation', ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, 'available')",
                params![
                    obs_uuid.to_string(),
                    payload.action_id.map(|id| id.to_string()),
                    tx_run.map(|id| id.to_string()),
                    snapshot_ref,
                    payload.content_hash.as_prefixed_str(),
                    actor_ref,
                    payload.observed_at_ms,
                    i64::from(payload.schema_version),
                ],
            )?;

            let mut obs_ev_payload = json!({
                "evidence_id": obs_uuid,
                "kind": "observation",
                "adapter_id": payload.adapter_id,
                "adapter_provenance": payload.adapter_provenance,
                "producer_id": actor_ref,
                "run_id": tx_run,
                "action_id": payload.action_id,
                "snapshot_ref": snapshot_ref,
                "object_hash": payload.content_hash.as_prefixed_str(),
                "summary": payload.summary,
            });
            if let F008ObsValidation::RawParsed(ref summary) = f008_kind
                && let Some(obj) = obs_ev_payload.as_object_mut()
            {
                obj.insert(String::from("parsed_report"), summary.clone());
            }

            let receipt_id_typed = ReceiptId::from_uuid(id_gen.new_uuid());
            let first_seq = insert_direct_event_and_outbox_tx(
                tx,
                &daemon,
                &consumer_ver,
                now,
                id_gen.new_uuid(),
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id_typed,
                DirectEventParams {
                    aggregate_type: "evidence",
                    aggregate_id: &obs_uuid.to_string(),
                    aggregate_revision: Revision::new(1),
                    event_ordinal: 0,
                    event_type: "ObservationRecorded",
                    project_id: tx_proj,
                    sensitivity: "project",
                    payload: &obs_ev_payload,
                    outbox_destinations: &["clients"],
                },
            )?;
            let (last_seq, count) = if let F008ObsValidation::SealedBinding {
                ref binding,
                ref expected,
            } = f008_kind
            {
                let expected_bind_seq = next_events_sequence_conn(tx)?;
                let mut authoritative_binding = (**binding).clone();
                authoritative_binding.sealed_cursor = SealedCursor {
                    stream_id: daemon.stream_id.to_string(),
                    sequence: expected_bind_seq,
                };
                let mut bind_ev_payload = json!({
                    "evidence_id": obs_uuid,
                    "binding_id": authoritative_binding.binding_id,
                    "expectation_slot": authoritative_binding.expectation_slot,
                    "expectation_ref": authoritative_binding.expectation_ref,
                    "contract_ref": authoritative_binding.contract_ref,
                    "rule_ids": authoritative_binding.rule_ids,
                    "subject": authoritative_binding.subject,
                    "activation_ref": authoritative_binding.activation_ref,
                    "sealed_cursor": authoritative_binding.sealed_cursor,
                    "run_id": tx_run,
                    "action_id": payload.action_id,
                    "object_hash": payload.content_hash.as_prefixed_str(),
                    "binding": authoritative_binding,
                });
                if let Some(exp) = expected.as_ref()
                    && let Some(obj) = bind_ev_payload.as_object_mut()
                {
                    let _ = obj.insert(String::from("command"), json!(exp.command));
                    let _ = obj.insert(String::from("result_policy"), json!(exp.result_policy));
                }
                let seq_bind = insert_direct_event_and_outbox_tx(
                    tx,
                    &daemon,
                    &consumer_ver,
                    now,
                    id_gen.new_uuid(),
                    &actor_ref,
                    &actor_id,
                    &cmd_clone,
                    receipt_id_typed,
                    DirectEventParams {
                        aggregate_type: "evidence",
                        aggregate_id: &obs_uuid.to_string(),
                        aggregate_revision: Revision::new(1),
                        event_ordinal: 1,
                        event_type: "ExecutionBindingSealed",
                        project_id: tx_proj,
                        sensitivity: "project",
                        payload: &bind_ev_payload,
                        outbox_destinations: &["clients"],
                    },
                )?;
                if u64::try_from(seq_bind).ok() != Some(expected_bind_seq) {
                    return Err(StoreError::InvariantViolation(format!(
                        "séquence ExecutionBindingSealed divergente : attendue {expected_bind_seq}, observée {seq_bind}"
                    )));
                }
                (seq_bind, 2_usize)
            } else {
                (first_seq, 1_usize)
            };
            let receipt = insert_direct_receipt_last_tx(
                tx,
                &daemon,
                retention_days,
                now,
                &actor_id,
                &cmd_clone,
                receipt_id_typed,
                wire_digest,
                obs_uuid,
                Revision::new(1),
                ReceiptState::Completed,
                Some(first_seq),
                Some(last_seq),
                Some(format!("evidence:{obs_uuid}")),
            )?;
            Ok((receipt, true, count))
        });

        if let Some(ref handle) = staged_opt
            && !matches!(tx_res, Ok((_, true, _)))
        {
            release_cas_handle(&store, handle);
        }
        tx_res
    })
    .await
    .map_err(|_| internal_ipc_error("RecordObservation interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            published_count,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

#[expect(
    clippy::too_many_lines,
    reason = "Validation complète juge service/system sur tous verdicts + contrat + toutes observations/claims + 1 tx atomique"
)]
pub(super) async fn cmd_record_judgment(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    enforce_worker_channel_strict(session, cmd)?;
    preflight_command_guard(&state.store, cmd).await?;
    let payload: RecordJudgmentPayload = decode_command_payload(
        cmd,
        "Charge utile RecordJudgment invalide ou champs inconnus",
    )?;
    if payload.contract_ref.id.trim().is_empty()
        || payload.reason.trim().is_empty()
        || payload.subject.subject_id.trim().is_empty()
        || payload.subject.scope_id.trim().is_empty()
        || payload.subject.snapshot_ref.id.trim().is_empty()
        || !is_valid_sha256_hex(&payload.subject.snapshot_ref.sha256)
    {
        return Err(invalid_cmd(
            cmd.command_id,
            "RecordJudgment exige contract_ref, subject, sha256 et reason valides",
        ));
    }
    if payload.authority_ref != session.actor_ref {
        return Err(IpcError::from_reason(
            ReasonCode::OperationNotAuthorized,
            "authority_ref du jugement doit correspondre au principal worker/harness authentifié",
        )
        .with_command_id(cmd.command_id));
    }

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        enum JudgPrep {
            Replayed(CommandReceipt),
            Stage {
                judgment_uuid: Uuid,
                resolved_project: Option<ProjectId>,
                effective_run: Option<RunId>,
                obs_now: TimestampMs,
                truth_evaluation: Option<Value>,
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
                return Ok(JudgPrep::Replayed(replay.receipt));
            }
            require_trusted_service_or_system_principal_conn(conn, &actor_ref)?;
            let (anchor_proj, run) = verify_observation_or_judgment_anchor_conn(
                conn,
                payload.run_id,
                payload.action_id,
                cmd_clone.project_id,
                allowed.as_ref(),
                true,
            )?;
            let verified = verify_judgment_evidence_inputs_conn(
                conn,
                &artifacts_dir,
                &actor_ref,
                &payload,
                anchor_proj,
                cmd_clone.project_id,
                run,
                daemon.stream_id,
                allowed.as_ref(),
            )?;
            let now = read_monotonic_event_now_conn(conn)?;
            Ok(JudgPrep::Stage {
                judgment_uuid: derive_uuid(cmd_clone.command_id.as_uuid(), "judgment-evidence"),
                resolved_project: verified.project_id,
                effective_run: verified.effective_run,
                obs_now: now,
                truth_evaluation: verified.truth_evaluation,
            })
        })?;

        let (judgment_uuid, resolved_project, effective_run, obs_now, truth_evaluation) = match prep
        {
            JudgPrep::Replayed(r) => return Ok::<_, StoreError>((r, false)),
            JudgPrep::Stage {
                judgment_uuid,
                resolved_project,
                effective_run,
                obs_now,
                truth_evaluation,
            } => (
                judgment_uuid,
                resolved_project,
                effective_run,
                obs_now,
                truth_evaluation,
            ),
        };

        let mut judgment_doc = json!({
            "judgment_id": judgment_uuid.to_string(),
            "contract_ref": payload.contract_ref,
            "subject": payload.subject,
            "verdict": payload.verdict,
            "observation_ids": payload.observation_ids,
            "claim_ids": payload.claim_ids,
            "reason": payload.reason,
            "authority_ref": payload.authority_ref,
            "run_id": effective_run,
            "action_id": payload.action_id,
        });
        if let Some(ref truth) = truth_evaluation
            && let Some(obj) = judgment_doc.as_object_mut()
        {
            obj.insert(String::from("truth_evaluation"), truth.clone());
        }
        let judgment_bytes = canonicalize_to_vec(&judgment_doc)?;
        let staged = stage_cas_handle(
            &store,
            &judgment_bytes,
            "application/json",
            "evidence",
            &judgment_uuid.to_string(),
        )?;
        let staged_tx = staged.clone();
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;

        let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let proj_str_opt = resolved_project.map(|p| p.to_string());
            let run_str_opt = effective_run.map(|r| r.to_string());
            let mut extra_freezes = Vec::new();
            if let Some(ref s) = proj_str_opt {
                extra_freezes.push(s.as_str());
            }
            if let Some(ref s) = run_str_opt {
                extra_freezes.push(s.as_str());
            }
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &extra_freezes)?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok((replay.receipt, false));
            }
            require_trusted_service_or_system_principal_conn(tx, &actor_ref)?;
            let (anchor_tx_proj, tx_run) = verify_observation_or_judgment_anchor_conn(
                tx,
                payload.run_id,
                payload.action_id,
                cmd_clone.project_id,
                allowed.as_ref(),
                true,
            )?;
            let tx_verified = verify_judgment_evidence_inputs_conn(
                tx,
                &artifacts_dir,
                &actor_ref,
                &payload,
                anchor_tx_proj,
                cmd_clone.project_id,
                tx_run,
                daemon.stream_id,
                allowed.as_ref(),
            )?;
            let tx_proj = tx_verified.project_id;
            let tx_effective_run = tx_verified.effective_run;
            if let Some(inferred_rid) = tx_effective_run
                && tx_run != Some(inferred_rid)
            {
                let inferred_run_str = inferred_rid.to_string();
                let _ = check_daemon_guard_conn(tx, &cmd_clone, &[inferred_run_str.as_str()])?;
            }

            let object_hash = tx_publish_cas_handle(
                tx,
                id_gen.as_ref(),
                now,
                daemon.authority_generation,
                &staged_tx,
                "evidence",
                &judgment_uuid.to_string(),
                "object_hash",
            )?;

            let run_text = tx_effective_run.map(|id| id.to_string());
            let action_text = payload.action_id.map(|id| id.to_string());
            tx.execute(
                "INSERT INTO evidence(
                    evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                    producer_id, observed_at_ms, schema_version, supersedes_id, availability
                 ) VALUES(?1, 'judgment', ?2, ?3, ?4, ?5, ?6, ?7, 1, NULL, 'available')",
                params![
                    judgment_uuid.to_string(),
                    action_text,
                    run_text,
                    payload.subject.snapshot_ref.id,
                    object_hash.as_prefixed_str(),
                    actor_ref,
                    obs_now.as_i64(),
                ],
            )?;

            let mut ev_payload = json!({
                "judgment_evidence_id": judgment_uuid,
                "verdict": payload.verdict,
                "snapshot_ref": payload.subject.snapshot_ref.id,
                "claim_ids": payload.claim_ids,
                "observation_ids": payload.observation_ids,
                "reason": payload.reason,
            });
            if let Some(ref truth) = tx_verified.truth_evaluation
                && let Some(obj) = ev_payload.as_object_mut()
            {
                obj.insert(String::from("truth_evaluation"), truth.clone());
            }
            let receipt_id_typed = ReceiptId::from_uuid(id_gen.new_uuid());
            let seq = insert_direct_event_and_outbox_tx(
                tx,
                &daemon,
                &consumer_ver,
                now,
                id_gen.new_uuid(),
                &actor_ref,
                &actor_id,
                &cmd_clone,
                receipt_id_typed,
                DirectEventParams {
                    aggregate_type: "evidence",
                    aggregate_id: &judgment_uuid.to_string(),
                    aggregate_revision: Revision::new(1),
                    event_ordinal: 0,
                    event_type: "ContractualJudgmentRecorded",
                    project_id: tx_proj,
                    sensitivity: "restricted",
                    payload: &ev_payload,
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
                receipt_id_typed,
                wire_digest,
                judgment_uuid,
                Revision::new(1),
                ReceiptState::Completed,
                Some(seq),
                Some(seq),
                Some(format!("evidence:{judgment_uuid}")),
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
    .map_err(|_| internal_ipc_error("RecordJudgment interrompu", Some(cmd.command_id)))?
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
