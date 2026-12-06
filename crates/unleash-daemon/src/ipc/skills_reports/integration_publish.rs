// SPDX-License-Identifier: Apache-2.0

use super::super::{
    DaemonRuntimeState, access_denied_projection, decode_command_payload, internal_ipc_error,
    publish_committed_events_ordered,
};
use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use crate::git_inspector;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::Transaction;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;
use std::collections::HashSet;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;
use unleash_domain::ActionId;
use unleash_domain::ActorId;
use unleash_domain::CommandId;
use unleash_domain::LeaseId;
use unleash_domain::ProjectId;
use unleash_domain::ReceiptId;
use unleash_domain::Revision;
use unleash_domain::Sha256Digest;
use unleash_domain::StreamId;
use unleash_domain::TimestampMs;
use unleash_protocol::ClientKind;
use unleash_protocol::CommandEnvelope;
use unleash_protocol::CommandReceipt;
use unleash_protocol::ErrorCode;
use unleash_protocol::GitObjectFormat;
use unleash_protocol::GitObjectId;
use unleash_protocol::InventoryCoverageStatus;
use unleash_protocol::IpcError;
use unleash_protocol::ReasonCode;
use unleash_protocol::ReceiptState;
use unleash_protocol::RetryClass;
use unleash_protocol::canonical_sha256;
use unleash_protocol::canonicalize_to_vec;
use unleash_protocol::dto::AttachDiscoveryReceiptPayload;
use unleash_protocol::dto::DiscoveryUseKind;
use unleash_protocol::dto::GetIntegrationQuery;
use unleash_protocol::dto::GetIntegrationResponse;
use unleash_protocol::dto::IntegrationPublicationProjection;
use unleash_protocol::dto::IntegrationPublicationState as WirePubState;
use unleash_protocol::dto::IntegrationReconciliationStatus as WireReconcileStatus;
use unleash_protocol::dto::PublishIntegrationPayload;
use unleash_protocol::dto::RebuildIndexPayload;
use unleash_protocol::is_worktree_branch_ref;
use unleash_store::DirectIntegrationTarget;
use unleash_store::INVENTORY_OBSERVER_PRINCIPAL;
use unleash_store::IntegrationCandidateId;
use unleash_store::IntegrationCandidateRecord;
use unleash_store::IntegrationTargetPrecondition;
use unleash_store::StoreError;
use unleash_store::UnleashStore;
use unleash_store::WriteCriticality;
use unleash_store::knowledge_index::AttachDiscoveryReceiptRequest;
use unleash_store::knowledge_index::DiscoveryUseKind as StoreDiscoveryUseKind;
use unleash_store::knowledge_index::RebuildIndexRequest;
use unleash_store::knowledge_index::SourceSnapshotConsistency;
use unleash_store::knowledge_index::SourceSnapshotKind;
use uuid::Uuid;

use super::DEFAULT_INDEX_REL_PATH;
use super::primitives::{
    DaemonGuardContext, DirectEventParams, check_daemon_guard_conn, check_direct_replay_tx,
    check_rebuild_index_replay_conn, compute_wire_digest, derive_uuid,
    ensure_active_user_principal_tx, has_command_receipt_conn, insert_direct_event_and_outbox_tx,
    insert_direct_receipt_last_tx, invalid_cmd, preflight_command_guard,
    read_committed_receipt_conn, read_daemon_guard_lineage_tx, release_cas_handle,
    stage_cas_handle, tx_publish_cas_handle,
};
use super::reports_exports::{knowledge_ctx, parse_source_consistency, parse_source_snapshot_kind};
use super::studio_helpers::enforce_target_project_visibility;

// ============================================================================
// Découverte, Index & Publication Git (AttachDiscoveryReceipt, RebuildIndex, PublishIntegration)
// ============================================================================

pub(super) async fn cmd_attach_discovery_receipt(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let payload: AttachDiscoveryReceiptPayload = decode_command_payload(
        cmd,
        "Charge utile AttachDiscoveryReceipt invalide ou champs inconnus",
    )?;
    if cmd.aggregate_id.is_nil()
        || payload.target_kind.trim().is_empty()
        || payload.target_id.trim().is_empty()
    {
        return Err(invalid_cmd(
            cmd.command_id,
            "AttachDiscoveryReceipt exige aggregate_id, target_kind et target_id valides",
        ));
    }
    let Some(project_id) = cmd.project_id else {
        return Err(invalid_cmd(
            cmd.command_id,
            "AttachDiscoveryReceipt exige project_id",
        ));
    };
    if session
        .allowed_projects
        .as_ref()
        .is_some_and(|set| !set.contains(&project_id))
    {
        return Err(access_denied_projection().with_command_id(cmd.command_id));
    }
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let was_replayed = store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            has_command_receipt_conn(conn, &actor_id, cmd_clone.command_id)
        })?;
        let use_kind = match payload.use_kind {
            DiscoveryUseKind::Authorization => StoreDiscoveryUseKind::Authorization,
            DiscoveryUseKind::CreationObservation => StoreDiscoveryUseKind::CreationObservation,
            DiscoveryUseKind::CompletionRevalidation => {
                StoreDiscoveryUseKind::CompletionRevalidation
            }
            _ => {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("use_kind inconnu"),
                });
            }
        };
        let _res = store.attach_discovery_receipt(AttachDiscoveryReceiptRequest {
            command: knowledge_ctx(&actor_id, &cmd_clone),
            use_id: cmd_clone.aggregate_id.to_string(),
            discovery_receipt_id: payload.discovery_receipt_id.to_string(),
            project_id,
            use_kind,
            predecessor_use_id: payload.predecessor_use_id,
            action_id: payload.action_id,
            target_kind: payload.target_kind,
            target_id: payload.target_id,
            target_version: payload.target_version,
            target_digest: payload.target_digest.map(|d| d.as_prefixed_str()),
            before_cursor: payload.before_cursor,
            after_cursor: payload.after_cursor,
        })?;
        let receipt = read_committed_receipt_conn(&store, &actor_id, cmd_clone.command_id)?;
        Ok::<_, StoreError>((receipt, !was_replayed))
    })
    .await
    .map_err(|_| internal_ipc_error("AttachDiscoveryReceipt interrompu", Some(cmd.command_id)))?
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

pub(super) async fn cmd_rebuild_index(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let payload: RebuildIndexPayload =
        decode_command_payload(cmd, "Charge utile RebuildIndex invalide ou champs inconnus")?;
    if let Some(ref scope) = payload.scope
        && !matches!(scope.as_str(), "all" | "project" | "snapshot")
    {
        return Err(invalid_cmd(
            cmd.command_id,
            "scope RebuildIndex invalide (attendu all|project|snapshot)",
        ));
    }
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        enum RebuildPrep {
            Replayed(CommandReceipt),
            Execute {
                project_id: ProjectId,
                existing_snap: Option<RebuildIndexSnapshotRow>,
                active_rev: Option<Revision>,
            },
        }
        let prep = store.read_snapshot(|conn, _| {
            let daemon = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            if let Some(replayed) = check_rebuild_index_replay_conn(
                conn,
                &actor_id,
                &cmd_clone,
                &payload,
                allowed.as_ref(),
                daemon.authority_generation,
            )? {
                return Ok(RebuildPrep::Replayed(replayed));
            }
            let (pid, snap, rev) = read_rebuild_index_context_conn(
                conn,
                cmd_clone.project_id,
                payload.snapshot_id.as_deref(),
                allowed.as_ref(),
            )?;
            let pid_str = pid.to_string();
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[&pid_str])?;
            Ok(RebuildPrep::Execute {
                project_id: pid,
                existing_snap: snap,
                active_rev: rev,
            })
        })?;
        let (project_id, existing_snap, active_rev) = match prep {
            RebuildPrep::Replayed(r) => return Ok::<_, StoreError>((r, false)),
            RebuildPrep::Execute {
                project_id,
                existing_snap,
                active_rev,
            } => (project_id, existing_snap, active_rev),
        };
        let req = build_rebuild_index_request(
            &actor_id,
            &cmd_clone,
            payload,
            project_id,
            existing_snap,
            active_rev,
        )?;
        let _res = store.rebuild_index(req)?;
        let receipt = read_committed_receipt_conn(&store, &actor_id, cmd_clone.command_id)?;
        Ok::<_, StoreError>((receipt, true))
    })
    .await
    .map_err(|_| internal_ipc_error("RebuildIndex interrompu", Some(cmd.command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    if newly_committed {
        publish_committed_events_ordered(
            state,
            receipt.event_cursor.stream_id,
            receipt.event_cursor.sequence.as_u64(),
            2,
            &[],
        )
        .await;
    }
    Ok(receipt)
}

type RebuildIndexSnapshotRow = (String, String, String, i64, String);

fn build_rebuild_index_request(
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    payload: RebuildIndexPayload,
    project_id: ProjectId,
    existing_snap: Option<RebuildIndexSnapshotRow>,
    active_rev: Option<Revision>,
) -> Result<RebuildIndexRequest, StoreError> {
    let (source_kind, source_ref, content_digest, source_generation, consistency) =
        if let Some((sk, sr, cd, gen_i64, cons)) = existing_snap {
            (
                parse_source_snapshot_kind(&sk)?,
                sr,
                cd,
                u64::try_from(gen_i64).unwrap_or(1).saturating_add(1),
                parse_source_consistency(&cons)?,
            )
        } else {
            let ref_label = payload
                .snapshot_id
                .clone()
                .unwrap_or_else(|| format!("project:{project_id}"));
            let digest = canonical_sha256(&json!({
                "project_id": project_id,
                "source_ref": ref_label,
                "reason": payload.reason,
            }))?
            .as_prefixed_str();
            (
                SourceSnapshotKind::FileSnapshot,
                ref_label,
                digest,
                1,
                SourceSnapshotConsistency::Unverified,
            )
        };

    let snapshot_id = format!("snap-{}", cmd.command_id);
    let generation_id = if cmd.aggregate_id.is_nil() {
        format!("gen-{}", cmd.command_id)
    } else {
        cmd.aggregate_id.to_string()
    };
    let analyzer_profile = Value::Object(payload.analyzer_profile.unwrap_or_default());

    Ok(RebuildIndexRequest {
        command: knowledge_ctx(actor_id, cmd),
        project_id,
        snapshot_id,
        source_kind,
        source_ref,
        content_digest,
        source_generation,
        consistency,
        manifest_object_hash: None,
        policy_revision: Revision::INITIAL,
        retained_until_ms: None,
        generation_id,
        index_db_relpath: String::from(DEFAULT_INDEX_REL_PATH),
        analyzer_profile,
        workspace_id: None,
        expected_active_generation_revision: active_rev,
    })
}

fn read_rebuild_index_context_conn(
    conn: &Connection,
    cmd_project: Option<ProjectId>,
    snapshot_id: Option<&str>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(ProjectId, Option<RebuildIndexSnapshotRow>, Option<Revision>), StoreError> {
    let pid = if let Some(p) = cmd_project {
        if allowed.is_some_and(|set| !set.contains(&p)) {
            return Err(StoreError::ScopeDenied {
                reason: Some(ReasonCode::AccessDenied),
                message: String::from("Projet hors du périmètre autorisé"),
            });
        }
        p
    } else {
        let Some(sid) = snapshot_id else {
            return Err(StoreError::InvalidArgument {
                reason: None,
                message: String::from("project_id ou snapshot_id requis pour RebuildIndex"),
            });
        };
        let p_raw: Option<String> = conn
            .query_row(
                "SELECT project_id FROM source_snapshots WHERE snapshot_id = ?1",
                [sid],
                |r| r.get(0),
            )
            .optional()?;
        let parsed = p_raw
            .map(|s| {
                s.parse::<ProjectId>().map_err(|_| {
                    StoreError::StorageCorrupt(String::from("source_snapshots.project_id invalide"))
                })
            })
            .transpose()?
            .ok_or_else(|| StoreError::NotFound(String::from("Snapshot source introuvable")))?;
        if allowed.is_some_and(|set| !set.contains(&parsed)) {
            return Err(StoreError::NotFound(String::from(
                "Snapshot source introuvable",
            )));
        }
        parsed
    };
    let prev_snap = if let Some(sid) = snapshot_id {
        conn.query_row(
            "SELECT source_kind, source_ref, content_digest, generation, consistency
               FROM source_snapshots
              WHERE snapshot_id = ?1 AND project_id = ?2",
            params![sid, pid.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
    } else {
        conn.query_row(
            "SELECT source_kind, source_ref, content_digest, generation, consistency
               FROM source_snapshots
              WHERE project_id = ?1 AND state = 'live'
              ORDER BY generation DESC, observed_at_ms DESC
              LIMIT 1",
            [pid.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
    };
    let active_rev_i64: Option<i64> = conn
        .query_row(
            "SELECT revision FROM index_generations
              WHERE project_id = ?1 AND state = 'active'
              LIMIT 1",
            [pid.to_string()],
            |r| r.get(0),
        )
        .optional()?;
    let expected_active_rev = active_rev_i64.map(|v| Revision::new(u64::try_from(v).unwrap_or(0)));
    Ok((pid, prev_snap, expected_active_rev))
}

enum Phase1Result {
    ReplayedCompleted(CommandReceipt),
    Prepared(Box<PreparedIntegrationPublish>),
}

#[expect(
    clippy::too_many_lines,
    reason = "Orchestration atomique PublishIntegration en 3 phases : intention durable in_flight avant Git, CAS Git vérifié, finalisation sous vrai command_id"
)]
pub(super) async fn cmd_publish_integration(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let payload: PublishIntegrationPayload = decode_command_payload(
        cmd,
        "Charge utile PublishIntegration invalide ou champs inconnus",
    )?;
    if !is_worktree_branch_ref(&payload.target_ref) {
        return Err(invalid_cmd(
            cmd.command_id,
            "PublishIntegration exige une référence Git complète (refs/heads/...)",
        ));
    }
    if payload.lease_id.is_some() != payload.lease_epoch.is_some() {
        return Err(invalid_cmd(
            cmd.command_id,
            "lease_id et lease_epoch doivent être fournis ensemble ou omis ensemble",
        ));
    }
    let cand_raw = payload
        .candidate_id
        .clone()
        .unwrap_or_else(|| cmd.aggregate_id.to_string());
    let cand_uuid = Uuid::parse_str(cand_raw.trim().trim_start_matches("cand-"))
        .map_err(|_| invalid_cmd(cmd.command_id, "candidate_id invalide"))?;
    let candidate_id = IntegrationCandidateId::from_uuid(cand_uuid);

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    // 1. Phase 1 atomique : contrôle replay + validation candidat/portée/bail + action dispatching + publication in_flight
    let phase1 = tokio::task::spawn_blocking({
        let s = Arc::clone(&store);
        let p = payload.clone();
        let c = cmd_clone.clone();
        let a_id = actor_id.clone();
        let a_ref = actor_ref.clone();
        move || -> Result<Phase1Result, StoreError> {
            let outcome = prepare_and_record_integration_intent_tx(
                &s,
                &c,
                &a_id,
                &a_ref,
                wire_digest,
                &p,
                candidate_id,
                allowed.as_ref(),
            )?;
            match outcome {
                None => {
                    let rec = read_committed_receipt_conn(&s, &a_id, c.command_id)?;
                    Ok(Phase1Result::ReplayedCompleted(rec))
                }
                Some(prep) => Ok(Phase1Result::Prepared(Box::new(prep))),
            }
        }
    })
    .await
    .map_err(|_| {
        internal_ipc_error(
            "Préparation PublishIntegration interrompue",
            Some(cmd.command_id),
        )
    })?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cmd.command_id)))?;

    let prepared = match phase1 {
        Phase1Result::ReplayedCompleted(receipt) => return Ok(receipt),
        Phase1Result::Prepared(prep) => *prep,
    };

    if let Some((stream_id, intent_seq)) = prepared.intent_event_cursor {
        publish_committed_events_ordered(state, stream_id, intent_seq, 1, &[]).await;
    }

    // 2. Phase 2 : exécution CAS réelle sur le dépôt Git + réobservation cible/inventaire post-CAS sous bail
    let repo_path = Path::new(&prepared.candidate.repository_root_path);
    let git_outcome = match &prepared.candidate.target.precondition {
        IntegrationTargetPrecondition::ObservedOid(old_oid) => {
            apply_adoption_ref_cas(
                repo_path,
                &prepared.candidate.target.ref_name,
                old_oid,
                &prepared.candidate.new_oid,
            )
            .await
        }
        IntegrationTargetPrecondition::RefAbsent => {
            apply_ref_creation_cas(
                repo_path,
                &prepared.candidate.target.ref_name,
                &prepared.candidate.new_oid,
            )
            .await
        }
    };

    // 3. Phase 3 : finalisation atomique en base + reçu sous vrai cmd.command_id + non-libération bail sur outcome_unknown
    let state_arc = Arc::clone(&state.store);
    let cmd_for_db = cmd_clone;
    let actor_for_db = actor_id;
    let actor_ref_db = actor_ref;

    let finalize_res = tokio::task::spawn_blocking(move || {
        finalize_integration_publish(
            &state_arc,
            &cmd_for_db,
            &actor_for_db,
            &actor_ref_db,
            wire_digest,
            &prepared,
            git_outcome,
        )
    })
    .await
    .map_err(|_| {
        IpcError::from_reason(
            ReasonCode::GitOutcomeUnknown,
            "Issue inconnue de finalisation de publication d'intégration ; réconciliation requise",
        )
        .with_command_id(cmd.command_id)
    })?;

    match finalize_res {
        Ok((receipt, stream_id, seq, count)) => {
            publish_committed_events_ordered(state, stream_id, seq, count, &[]).await;
            Ok(receipt)
        }
        Err((err, maybe_cursor)) => {
            if let Some((stream_id, seq)) = maybe_cursor {
                publish_committed_events_ordered(state, stream_id, seq, 1, &[]).await;
            }
            Err(err.with_command_id(cmd.command_id))
        }
    }
}

// ============================================================================
// Helpers Publication Git (F010) — Phase 1 Intention + Phase 2 CAS Git + Phase 3 Finalisation
// ============================================================================

pub(super) struct PreparedIntegrationPublish {
    candidate: IntegrationCandidateRecord,
    pub(super) publication_id: String,
    lease_id: LeaseId,
    lease_epoch: u64,
    auto_acquired_lease: bool,
    action_id: ActionId,
    intent_event_cursor: Option<(StreamId, u64)>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "Phase 1 atomique PublishIntegration : garde daemon, replay, candidat, bail, action et publication in_flight en 1 tx"
)]
#[expect(
    clippy::too_many_lines,
    reason = "Transaction Phase 1 complète garantissant intention durable et bail avant tout effet Git"
)]
pub(super) fn prepare_and_record_integration_intent_tx(
    store: &UnleashStore,
    cmd: &CommandEnvelope,
    actor_id: &ActorId,
    actor_ref: &str,
    wire_digest: Sha256Digest,
    payload: &PublishIntegrationPayload,
    candidate_id: IntegrationCandidateId,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Option<PreparedIntegrationPublish>, StoreError> {
    let id_gen = Arc::clone(&store.config().id_generator);
    let consumer_ver = store.config().consumer_version.clone();
    let retention_days = store.config().default_receipt_retention_days;
    let payload_owned = payload.clone();
    let cmd_owned = cmd.clone();
    let actor_id_owned = actor_id.clone();
    let actor_ref_owned = actor_ref.to_owned();
    let allowed_owned = allowed.cloned();

    store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let daemon = check_daemon_guard_conn(tx, &cmd_owned, &[])?;
        if let Some(replay) = check_direct_replay_tx(
            tx,
            &actor_id_owned,
            &cmd_owned,
            wire_digest,
            daemon.authority_generation,
        )? {
            let action_id =
                ActionId::from_uuid(derive_uuid(cmd_owned.command_id.as_uuid(), "pub-action"));
            return match replay.db_state {
                ReceiptState::Blocked | ReceiptState::Accepted => {
                    Err(StoreError::ActionOutcomeUnknown {
                        action_id,
                        detail: String::from(
                            "publication outcome_unknown ou interrompue : réconciliation requise",
                        ),
                    })
                }
                ReceiptState::Rejected => Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::TargetMoved),
                    message: String::from(
                        "publication antérieure en échec avéré (état terminal)",
                    ),
                }),
                // Completed et variantes futures terminées : rejeu idempotent du reçu complet.
                _ => Ok(None),
            };
        }

        let cand = validate_integration_candidate_conn(
            tx,
            &cmd_owned,
            &payload_owned,
            candidate_id,
            allowed_owned.as_ref(),
        )?;
        let proj_str = cand.project_id.to_string();
        let cand_str = cand.candidate_id.to_string();
        let _ = check_daemon_guard_conn(tx, &cmd_owned, &[&proj_str, &cand_str])?;

        let action_id =
            ActionId::from_uuid(derive_uuid(cmd_owned.command_id.as_uuid(), "pub-action"));
        let blocking_pub: Option<String> = tx
            .query_row(
                "SELECT state FROM integration_publications
                  WHERE candidate_id = ?1
                    AND state IN ('outcome_unknown', 'published', 'reconciled', 'intended', 'in_flight')
                  ORDER BY CASE state
                             WHEN 'outcome_unknown' THEN 0
                             WHEN 'in_flight' THEN 1
                             WHEN 'intended' THEN 2
                             WHEN 'published' THEN 3
                             ELSE 4
                           END ASC
                  LIMIT 1",
                [&cand_str],
                |r| r.get(0),
            )
            .optional()?;
        match blocking_pub.as_deref() {
            Some("published" | "reconciled") => {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::TerminalImmutable),
                    message: String::from(
                        "candidat déjà publié ou réconcilié (état terminal immutable)",
                    ),
                });
            }
            Some("outcome_unknown" | "intended" | "in_flight") => {
                return Err(StoreError::ActionOutcomeUnknown {
                    action_id,
                    detail: String::from(
                        "publication en cours ou outcome_unknown existante : réconciliation requise avant nouvelle tentative",
                    ),
                });
            }
            _ => {}
        }
        let action_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM actions WHERE action_id = ?1)",
            [action_id.to_string()],
            |r| r.get(0),
        )?;
        if action_exists {
            return Err(StoreError::ActionOutcomeUnknown {
                action_id,
                detail: String::from(
                    "intention de publication déjà engagée pour cette commande : réconciliation requise",
                ),
            });
        }

        ensure_active_user_principal_tx(
            tx,
            ClientKind::Cli,
            &actor_ref_owned,
            &actor_id_owned,
            now,
        )?;

        let expected_key = format!("{}:{}", cand.repo_id, cand.target.ref_name);
        let (lease_id, lease_epoch, auto_acquired_lease) = match (
            &payload_owned.lease_id,
            payload_owned.lease_epoch,
        ) {
            (Some(lid_str), Some(epoch)) => {
                let lid: LeaseId = lid_str.parse().map_err(|_| StoreError::StaleFence {
                    message: String::from("bail d'intégration invalide"),
                })?;
                verify_existing_lease_tx(tx, &daemon, now, lid, epoch, &expected_key)?;
                (lid, epoch, false)
            }
            (None, None) => {
                let owner_id = format!("publish-integration:{}", cmd_owned.command_id);
                let (lid, epoch) = acquire_git_lease_tx(
                    tx,
                    id_gen.as_ref(),
                    &daemon,
                    now,
                    &expected_key,
                    &owner_id,
                )?;
                (lid, epoch, true)
            }
            _ => {
                return Err(StoreError::InvalidArgument {
                    reason: None,
                    message: String::from("lease_id et lease_epoch doivent être appairés"),
                });
            }
        };

        let payload_hash = canonical_sha256(&json!({
            "candidate_id": cand_str,
            "repo_id": cand.repo_id,
            "target_ref": cand.target.ref_name,
            "new_oid": cand.new_oid,
        }))?
        .as_prefixed_str();
        let scope_id = payload_owned
            .scope_id
            .clone()
            .unwrap_or_else(|| format!("repo:{}", cand.repo_id));
        tx.execute(
            "INSERT INTO actions(
                action_id, origin_kind, control_principal_id, run_id, step_id,
                invocation_id, attempt_id, replay_worker_id, action_type, payload_hash,
                authorization_ref, policy_revision, resource_lease_id, authority_generation,
                daemon_epoch, fence, state, reconcile_strategy, provider_idempotency_key,
                revision, created_at_ms, project_id, scope_key, subject_kind, subject_id,
                updated_at_ms
             ) VALUES(
                ?1, 'control_plane', ?2, NULL, NULL,
                NULL, NULL, NULL, 'PublishIntegration', ?3,
                NULL, 0, ?4, ?5,
                ?6, ?7, 'dispatching', 'local_compare_and_set', NULL,
                1, ?8, ?9, ?10, 'integration_candidate', ?11,
                ?8
             )",
            params![
                action_id.to_string(),
                actor_ref_owned,
                payload_hash,
                lease_id.to_string(),
                daemon.authority_generation.to_string(),
                daemon.daemon_epoch,
                i64::try_from(lease_epoch).unwrap_or(0),
                now.as_i64(),
                proj_str,
                scope_id,
                cand_str,
            ],
        )?;

        let pub_base = format!("pub-{cand_str}");
        let base_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM integration_publications WHERE publication_id = ?1)",
            [&pub_base],
            |r| r.get(0),
        )?;
        let publication_id = if base_exists {
            format!("pub-{cand_str}-{}", cmd_owned.command_id)
        } else {
            pub_base
        };

        let observed_old = match &cand.target.precondition {
            IntegrationTargetPrecondition::ObservedOid(oid) => Some(oid.clone()),
            IntegrationTargetPrecondition::RefAbsent => None,
        };
        let old_oid_json = observed_old.as_ref().map(serde_json::to_string).transpose()?;
        let intent_receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
        let mut intent_cmd = cmd_owned.clone();
        intent_cmd.command_id =
            CommandId::from_uuid(derive_uuid(cmd_owned.command_id.as_uuid(), "pub-intent"));
        let intent_digest = compute_wire_digest(&intent_cmd).map_err(|_| {
            StoreError::InvariantViolation(String::from("calcul digest intention impossible"))
        })?;
        let cand_rev_i64 = i64::try_from(cand.revision.as_u64()).unwrap_or(0);
        let lease_epoch_i64 = i64::try_from(lease_epoch).unwrap_or(0);

        tx.execute(
            "INSERT INTO integration_publications(
                publication_id, candidate_id, candidate_revision, project_id, repo_id, target_ref,
                action_id, lease_id, lease_epoch, scope_id, state, reconciliation_status,
                observed_old_oid_json, observed_new_oid_json, evidence_id, command_receipt_id,
                revision, created_at_ms, updated_at_ms
             ) VALUES(
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10, 'in_flight', NULL,
                ?11, NULL, NULL, ?12,
                1, ?13, ?13
             )",
            params![
                publication_id,
                cand_str,
                cand_rev_i64,
                proj_str,
                cand.repo_id,
                cand.target.ref_name,
                action_id.to_string(),
                lease_id.to_string(),
                lease_epoch_i64,
                scope_id,
                old_oid_json,
                intent_receipt_id.to_string(),
                now.as_i64(),
            ],
        )?;

        let seq = insert_direct_event_and_outbox_tx(
            tx,
            &daemon,
            &consumer_ver,
            now,
            id_gen.new_uuid(),
            &actor_ref_owned,
            &actor_id_owned,
            &intent_cmd,
            intent_receipt_id,
            DirectEventParams {
                aggregate_type: "integration_publication",
                aggregate_id: &publication_id,
                aggregate_revision: Revision::new(1),
                event_ordinal: 0,
                event_type: "IntegrationPublishIntended",
                project_id: Some(cand.project_id),
                sensitivity: "project",
                payload: &json!({
                    "publication_id": publication_id,
                    "candidate_id": cand_str,
                    "action_id": action_id.to_string(),
                    "lease_id": lease_id.to_string(),
                    "lease_epoch": lease_epoch,
                    "state": "in_flight",
                    "reconciliation_status": null,
                }),
                outbox_destinations: &["clients"],
            },
        )?;
        let _intent_rcpt = insert_direct_receipt_last_tx(
            tx,
            &daemon,
            retention_days,
            now,
            &actor_id_owned,
            &intent_cmd,
            intent_receipt_id,
            intent_digest,
            cand.candidate_id.as_uuid(),
            Revision::new(1),
            ReceiptState::Accepted,
            Some(seq),
            Some(seq),
            Some(format!("integration-publication:{publication_id}")),
        )?;

        let seq_u64 = u64::try_from(seq).unwrap_or(0);
        Ok(Some(PreparedIntegrationPublish {
            candidate: cand,
            publication_id,
            lease_id,
            lease_epoch,
            auto_acquired_lease,
            action_id,
            intent_event_cursor: Some((daemon.stream_id, seq_u64)),
        }))
    })
}

fn validate_integration_candidate_conn(
    conn: &Connection,
    cmd: &CommandEnvelope,
    payload: &PublishIntegrationPayload,
    candidate_id: IntegrationCandidateId,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<IntegrationCandidateRecord, StoreError> {
    if let Some(ep) = cmd.project_id
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let rec = read_integration_candidate_sql(conn, candidate_id)?;
    enforce_target_project_visibility(
        Some(rec.project_id),
        cmd.project_id,
        allowed,
        "candidat d'intégration introuvable",
    )?;
    if let Some(exp_rev) = payload.candidate_revision
        && Revision::new(exp_rev) != rec.revision
    {
        return Err(StoreError::RevisionConflict {
            current_revision: rec.revision,
            expected_revision: Revision::new(exp_rev),
            command_id: Some(cmd.command_id),
        });
    }
    if let Some(ref repo) = payload.repo_id
        && repo != &rec.repo_id
    {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("repo_id diverge du candidat préparé"),
        });
    }
    if payload.target_ref != rec.target.ref_name {
        return Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::ContractRejected),
            message: String::from("target_ref diverge du candidat préparé"),
        });
    }
    if let Some(ref exp_oid) = payload.expected_target_oid {
        match &rec.target.precondition {
            IntegrationTargetPrecondition::ObservedOid(obs) if obs == exp_oid => {}
            _ => {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::PublicationConflict),
                    message: String::from(
                        "expected_target_oid diverge de la précondition du candidat",
                    ),
                });
            }
        }
    }
    Ok(rec)
}

fn verify_existing_lease_tx(
    conn: &Connection,
    daemon: &DaemonGuardContext,
    now: TimestampMs,
    lease_id: LeaseId,
    expected_epoch: u64,
    expected_key: &str,
) -> Result<(), StoreError> {
    let auth_gen = daemon.authority_generation.to_string();
    let row: Option<(String, String, String, i64, i64, i64, String)> = conn
        .query_row(
            "SELECT authority_generation, resource_kind, resource_key, daemon_epoch, fence,
                    expires_at_ms, state
               FROM resource_leases
              WHERE lease_id = ?1",
            [lease_id.to_string()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((l_auth, l_kind, l_key, l_epoch, l_fence, expires_ms, state)) = row else {
        return Err(StoreError::StaleFence {
            message: String::from("bail d'intégration introuvable"),
        });
    };
    if l_auth != auth_gen
        || l_kind != "git_ref"
        || l_epoch != daemon.daemon_epoch
        || l_key != expected_key
        || state != "held"
        || expires_ms <= now.as_i64()
        || u64::try_from(l_fence).unwrap_or(0) != expected_epoch
    {
        return Err(StoreError::StaleFence {
            message: String::from("bail d'intégration périmé, expiré ou incompatible"),
        });
    }
    let last_fence: i64 = conn.query_row(
        "SELECT last_fence FROM resource_fences
          WHERE authority_generation = ?1 AND resource_kind = 'git_ref' AND resource_key = ?2",
        params![auth_gen, expected_key],
        |r| r.get(0),
    )?;
    if l_fence < last_fence {
        return Err(StoreError::StaleFence {
            message: String::from("fence du bail inférieur à last_fence"),
        });
    }
    Ok(())
}

fn acquire_git_lease_tx(
    tx: &Transaction<'_>,
    id_gen: &dyn unleash_domain::IdGeneratorPort,
    daemon: &DaemonGuardContext,
    now: TimestampMs,
    resource_key: &str,
    owner_id: &str,
) -> Result<(LeaseId, u64), StoreError> {
    let auth_gen = daemon.authority_generation.to_string();
    let existing_active: Option<String> = tx
        .query_row(
            "SELECT lease_id FROM resource_leases
              WHERE authority_generation = ?1 AND resource_kind = 'git_ref' AND resource_key = ?2
                AND state IN ('held', 'suspect', 'reconciling')",
            params![auth_gen, resource_key],
            |r| r.get(0),
        )
        .optional()?;
    if existing_active.is_some() {
        return Err(StoreError::CapacityBlocked(String::from(
            "branche Git déjà verrouillée par un bail actif",
        )));
    }
    let last_fence: Option<i64> = tx
        .query_row(
            "SELECT last_fence FROM resource_fences
              WHERE authority_generation = ?1 AND resource_kind = 'git_ref' AND resource_key = ?2",
            params![auth_gen, resource_key],
            |r| r.get(0),
        )
        .optional()?;
    let next_fence = if let Some(prev) = last_fence {
        let next = prev.saturating_add(1);
        tx.execute(
            "UPDATE resource_fences SET last_fence = ?1
              WHERE authority_generation = ?2 AND resource_kind = 'git_ref' AND resource_key = ?3",
            params![next, auth_gen, resource_key],
        )?;
        next
    } else {
        tx.execute(
            "INSERT INTO resource_fences(authority_generation, resource_kind, resource_key, last_fence)
             VALUES(?1, 'git_ref', ?2, 1)",
            params![auth_gen, resource_key],
        )?;
        1
    };
    let lease_id = LeaseId::from_uuid(id_gen.new_uuid());
    let ttl_ms = 60_000_i64;
    let expires_at = now.as_i64().saturating_add(ttl_ms);
    tx.execute(
        "INSERT INTO resource_leases(
            lease_id, authority_generation, resource_kind, resource_key, owner_type, owner_id,
            daemon_epoch, fence, boot_identity, ttl_ms, last_heartbeat_seq, expires_at_ms, state
         ) VALUES(?1, ?2, 'git_ref', ?3, 'control_plane', ?4, ?5, ?6, ?7, ?8, 0, ?9, 'held')",
        params![
            lease_id.to_string(),
            auth_gen,
            resource_key,
            owner_id,
            daemon.daemon_epoch,
            next_fence,
            daemon.boot_identity,
            ttl_ms,
            expires_at,
        ],
    )?;
    let epoch_u64 = u64::try_from(next_fence).unwrap_or(1);
    Ok((lease_id, epoch_u64))
}

pub(super) type PublishFinalizeOutcome =
    Result<(CommandReceipt, StreamId, u64, usize), (IpcError, Option<(StreamId, u64)>)>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GitCasPostObservation {
    observed_new_oid: Option<GitObjectId>,
    inventory_coverage: Option<InventoryCoverageStatus>,
    target_checked_out: Option<bool>,
    git_profile_digest: Option<Sha256Digest>,
    detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum GitCasPublishOutcome {
    VerifiedSuccess {
        observed_old_oid: Option<GitObjectId>,
        observed_new_oid: GitObjectId,
        post: GitCasPostObservation,
    },
    FailedOrUnknown {
        error: IpcError,
        reconciliation_status: &'static str,
        observed_old_oid: Option<GitObjectId>,
        post: GitCasPostObservation,
    },
}

pub(super) fn finalize_integration_publish(
    store: &UnleashStore,
    cmd: &CommandEnvelope,
    actor_id: &ActorId,
    actor_ref: &str,
    wire_digest: Sha256Digest,
    prepared: &PreparedIntegrationPublish,
    git_outcome: GitCasPublishOutcome,
) -> PublishFinalizeOutcome {
    match git_outcome {
        GitCasPublishOutcome::VerifiedSuccess {
            observed_old_oid,
            observed_new_oid,
            post,
        } => finalize_integration_success(
            store,
            cmd,
            actor_id,
            actor_ref,
            wire_digest,
            prepared,
            observed_old_oid.as_ref(),
            &observed_new_oid,
            &post,
        ),
        GitCasPublishOutcome::FailedOrUnknown {
            error,
            reconciliation_status,
            observed_old_oid,
            post,
        } => finalize_integration_failure(
            store,
            cmd,
            actor_id,
            actor_ref,
            wire_digest,
            prepared,
            observed_old_oid.as_ref(),
            reconciliation_status,
            &post,
            error,
        ),
    }
}

pub(super) fn classify_finalize_tx_error(
    command_id: CommandId,
    prior_err: Option<IpcError>,
    store_err: &StoreError,
) -> IpcError {
    if matches!(
        store_err,
        StoreError::BuildUnqualified { .. }
            | StoreError::StorageFull(_)
            | StoreError::StorageUnavailable(_)
            | StoreError::StorageCorrupt(_)
            | StoreError::InvariantViolation(_)
            | StoreError::UnsupportedSchemaVersion { .. }
            | StoreError::SqliteSchemaMismatch(_)
            | StoreError::Io(_)
            | StoreError::Json(_)
            | StoreError::CutpointInjected { .. }
    ) {
        return store_error_to_ipc_error(store_err, Some(command_id));
    }
    if let Some(err) = prior_err {
        if err.code == ErrorCode::OutcomeUnknown
            || err.reason_code == Some(ReasonCode::GitOutcomeUnknown)
        {
            return err;
        }
        return IpcError::from_reason(
            ReasonCode::GitOutcomeUnknown,
            format!(
                "Finalisation d'échec Git interrompue ({store_err} ; cause : {}) ; réconciliation requise",
                err.message
            ),
        )
        .with_command_id(command_id);
    }
    IpcError::from_reason(
        ReasonCode::GitOutcomeUnknown,
        "Issue inconnue lors de l'enregistrement final de publication Git ; réconciliation requise",
    )
    .with_command_id(command_id)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Finalisation transactionnelle complète avec preuve CAS post-réobservation"
)]
#[expect(
    clippy::too_many_lines,
    reason = "Transaction atomique complète finalisant observation, publication, bail et reçu réel"
)]
fn finalize_integration_success(
    store: &UnleashStore,
    cmd: &CommandEnvelope,
    actor_id: &ActorId,
    actor_ref: &str,
    wire_digest: Sha256Digest,
    prepared: &PreparedIntegrationPublish,
    observed_old: Option<&GitObjectId>,
    observed_new: &GitObjectId,
    post: &GitCasPostObservation,
) -> PublishFinalizeOutcome {
    let old_oid_json = observed_old
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| {
            tracing::error!(error = %e, "Échec sérialisation observed_old Git");
            (
                store_error_to_ipc_error(&StoreError::from(e), Some(cmd.command_id)),
                None,
            )
        })?;
    let new_oid_json = serde_json::to_string(observed_new).map_err(|e| {
        tracing::error!(error = %e, "Échec sérialisation observed_new Git");
        (
            store_error_to_ipc_error(&StoreError::from(e), Some(cmd.command_id)),
            None,
        )
    })?;
    let ev_id = derive_uuid(cmd.command_id.as_uuid(), "pub-obs-evidence");
    let obs_bytes = canonicalize_to_vec(&json!({
        "kind": "git_publish_observation",
        "candidate_id": prepared.candidate.candidate_id.to_string(),
        "target_ref": prepared.candidate.target.ref_name,
        "expected_new_oid": prepared.candidate.new_oid,
        "observed_old_oid": observed_old,
        "observed_new_oid": observed_new,
        "post_cas_inventory_coverage": post.inventory_coverage,
        "post_cas_target_checked_out": post.target_checked_out,
        "post_cas_git_profile_digest": post.git_profile_digest,
        "action_id": prepared.action_id,
    }))
    .map_err(|_| {
        (
            IpcError::from_reason(
                ReasonCode::GitOutcomeUnknown,
                "Issue inconnue lors de la sérialisation d'observation Git ; réconciliation requise",
            ),
            None,
        )
    })?;
    let staged = stage_cas_handle(
        store,
        &obs_bytes,
        "application/json",
        "evidence",
        &ev_id.to_string(),
    )
    .map_err(|_| {
        (
            IpcError::from_reason(
                ReasonCode::GitOutcomeUnknown,
                "Issue inconnue lors du stockage d'observation Git ; réconciliation requise",
            ),
            None,
        )
    })?;

    let id_gen = Arc::clone(&store.config().id_generator);
    let consumer_ver = store.config().consumer_version.clone();
    let retention_days = store.config().default_receipt_retention_days;
    let staged_tx = staged.clone();
    let cmd_owned = cmd.clone();
    let actor_id_owned = actor_id.clone();
    let actor_ref_owned = actor_ref.to_owned();
    let pub_id = prepared.publication_id.clone();
    let action_id = prepared.action_id;
    let cand = prepared.candidate.clone();
    let lease_id = prepared.lease_id;
    let lease_epoch = prepared.lease_epoch;
    let auto_lease = prepared.auto_acquired_lease;

    let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let daemon = read_daemon_guard_lineage_tx(tx, &cmd_owned)?;
        if let Some(replay) = check_direct_replay_tx(
            tx,
            &actor_id_owned,
            &cmd_owned,
            wire_digest,
            daemon.authority_generation,
        )? {
            let seq_u64 = replay.receipt.event_cursor.sequence.as_u64();
            return Ok((replay.receipt, daemon.stream_id, seq_u64, false));
        }

        let obj_hash = tx_publish_cas_handle(
            tx,
            id_gen.as_ref(),
            now,
            daemon.authority_generation,
            &staged_tx,
            "evidence",
            &ev_id.to_string(),
            "object_hash",
        )?;
        let git_snap_ref = format!("git-ref:{}", cand.target.ref_name);
        tx.execute(
            "INSERT OR IGNORE INTO evidence(
                evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                producer_id, observed_at_ms, schema_version, supersedes_id, availability
             ) VALUES(?1, 'observation', ?2, NULL, ?3, ?4, ?5, ?6, 1, NULL, 'available')",
            params![
                ev_id.to_string(),
                action_id.to_string(),
                git_snap_ref,
                obj_hash.as_prefixed_str(),
                INVENTORY_OBSERVER_PRINCIPAL,
                now.as_i64(),
            ],
        )?;
        tx.execute(
            "UPDATE actions
                SET state = 'observed_success',
                    reconciliation_status = 'effect_observed',
                    revision = revision + 1,
                    updated_at_ms = ?1
              WHERE action_id = ?2",
            params![now.as_i64(), action_id.to_string()],
        )?;

        let final_receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
        tx.execute(
            "UPDATE integration_publications
                SET state = 'published',
                    reconciliation_status = 'effect_observed',
                    observed_old_oid_json = ?1,
                    observed_new_oid_json = ?2,
                    evidence_id = ?3,
                    command_receipt_id = ?4,
                    revision = revision + 1,
                    updated_at_ms = ?5
              WHERE publication_id = ?6",
            params![
                old_oid_json,
                new_oid_json,
                ev_id.to_string(),
                final_receipt_id.to_string(),
                now.as_i64(),
                pub_id,
            ],
        )?;
        if auto_lease {
            let _ = tx.execute(
                "UPDATE resource_leases
                    SET state = 'released'
                  WHERE lease_id = ?1 AND state IN ('held', 'suspect', 'reconciling')",
                [lease_id.to_string()],
            )?;
        }

        let seq = insert_direct_event_and_outbox_tx(
            tx,
            &daemon,
            &consumer_ver,
            now,
            id_gen.new_uuid(),
            &actor_ref_owned,
            &actor_id_owned,
            &cmd_owned,
            final_receipt_id,
            DirectEventParams {
                aggregate_type: "integration_publication",
                aggregate_id: &pub_id,
                aggregate_revision: Revision::new(2),
                event_ordinal: 0,
                event_type: "IntegrationEffectObserved",
                project_id: Some(cand.project_id),
                sensitivity: "project",
                payload: &json!({
                    "publication_id": pub_id,
                    "candidate_id": cand.candidate_id.to_string(),
                    "action_id": action_id.to_string(),
                    "lease_id": lease_id.to_string(),
                    "lease_epoch": lease_epoch,
                    "state": "published",
                    "reconciliation_status": "effect_observed",
                    "evidence_id": ev_id.to_string(),
                }),
                outbox_destinations: &["clients"],
            },
        )?;
        let receipt = insert_direct_receipt_last_tx(
            tx,
            &daemon,
            retention_days,
            now,
            &actor_id_owned,
            &cmd_owned,
            final_receipt_id,
            wire_digest,
            cand.candidate_id.as_uuid(),
            Revision::new(2),
            ReceiptState::Completed,
            Some(seq),
            Some(seq),
            Some(format!("integration-publication:{pub_id}")),
        )?;
        let seq_u64 = u64::try_from(seq).unwrap_or(0);
        Ok((receipt, daemon.stream_id, seq_u64, true))
    });

    match tx_res {
        Ok((receipt, stream_id, seq, true)) => Ok((receipt, stream_id, seq, 1)),
        Ok((receipt, stream_id, seq, false)) => {
            release_cas_handle(store, &staged);
            Ok((receipt, stream_id, seq, 0))
        }
        Err(store_err) => {
            release_cas_handle(store, &staged);
            tracing::error!(
                error = %store_err,
                publication_id = %prepared.publication_id,
                action_id = %prepared.action_id,
                "Échec SQLite lors de la finalisation de publication Git réussie"
            );
            Err((
                classify_finalize_tx_error(cmd.command_id, None, &store_err),
                None,
            ))
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Journalisation durable failure ou outcome_unknown sous vrai command_id sans libérer le bail sur outcome_unknown"
)]
#[expect(
    clippy::too_many_lines,
    reason = "Finalisation transactionnelle failure/outcome_unknown en une transaction writer unique"
)]
fn finalize_integration_failure(
    store: &UnleashStore,
    cmd: &CommandEnvelope,
    actor_id: &ActorId,
    actor_ref: &str,
    wire_digest: Sha256Digest,
    prepared: &PreparedIntegrationPublish,
    observed_old: Option<&GitObjectId>,
    reconciliation_status: &'static str,
    post: &GitCasPostObservation,
    err: IpcError,
) -> PublishFinalizeOutcome {
    let old_oid_json = observed_old
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| {
            tracing::error!(error = %e, "Échec sérialisation observed_old Git");
            (
                store_error_to_ipc_error(&StoreError::from(e), Some(cmd.command_id)),
                None,
            )
        })?;
    let new_oid_json = post
        .observed_new_oid
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| {
            tracing::error!(error = %e, "Échec sérialisation observed_new Git");
            (
                store_error_to_ipc_error(&StoreError::from(e), Some(cmd.command_id)),
                None,
            )
        })?;
    let is_unknown = err.code == ErrorCode::OutcomeUnknown
        || err.reason_code == Some(ReasonCode::GitOutcomeUnknown)
        || err.code == ErrorCode::InternalFailure;
    let target_action_state = if is_unknown {
        "outcome_unknown"
    } else {
        "observed_failure"
    };
    let target_pub_state = if is_unknown {
        "outcome_unknown"
    } else {
        "failed"
    };
    let target_rec_status = reconciliation_status;
    let target_rcpt_state = if is_unknown {
        ReceiptState::Blocked
    } else {
        ReceiptState::Rejected
    };

    let ev_id = derive_uuid(cmd.command_id.as_uuid(), "pub-obs-evidence");
    let obs_bytes_res = canonicalize_to_vec(&json!({
        "kind": "git_publish_observation",
        "candidate_id": prepared.candidate.candidate_id.to_string(),
        "target_ref": prepared.candidate.target.ref_name,
        "expected_new_oid": prepared.candidate.new_oid,
        "observed_old_oid": observed_old,
        "observed_new_oid": post.observed_new_oid,
        "reconciliation_status": target_rec_status,
        "post_cas_inventory_coverage": post.inventory_coverage,
        "post_cas_target_checked_out": post.target_checked_out,
        "post_cas_git_profile_digest": post.git_profile_digest,
        "detail": post.detail,
        "action_id": prepared.action_id,
    }));
    let staged_opt = obs_bytes_res.ok().and_then(|bytes| {
        stage_cas_handle(
            store,
            &bytes,
            "application/json",
            "evidence",
            &ev_id.to_string(),
        )
        .ok()
    });

    let id_gen = Arc::clone(&store.config().id_generator);
    let consumer_ver = store.config().consumer_version.clone();
    let retention_days = store.config().default_receipt_retention_days;
    let staged_tx = staged_opt.clone();
    let cmd_owned = cmd.clone();
    let actor_id_owned = actor_id.clone();
    let actor_ref_owned = actor_ref.to_owned();
    let pub_id = prepared.publication_id.clone();
    let action_id = prepared.action_id;
    let cand = prepared.candidate.clone();
    let lease_id = prepared.lease_id;
    let lease_epoch = prepared.lease_epoch;
    let auto_lease = prepared.auto_acquired_lease;

    let cursor_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
        let daemon = read_daemon_guard_lineage_tx(tx, &cmd_owned)?;
        if check_direct_replay_tx(
            tx,
            &actor_id_owned,
            &cmd_owned,
            wire_digest,
            daemon.authority_generation,
        )?
        .is_some()
        {
            return Ok((None, false));
        }

        let stored_ev_id = if let Some(ref staged_handle) = staged_tx {
            let obj_hash = tx_publish_cas_handle(
                tx,
                id_gen.as_ref(),
                now,
                daemon.authority_generation,
                staged_handle,
                "evidence",
                &ev_id.to_string(),
                "object_hash",
            )?;
            let git_snap_ref = format!("git-ref:{}", cand.target.ref_name);
            tx.execute(
                "INSERT OR IGNORE INTO evidence(
                    evidence_id, kind, action_id, run_id, snapshot_ref, object_hash,
                    producer_id, observed_at_ms, schema_version, supersedes_id, availability
                 ) VALUES(?1, 'observation', ?2, NULL, ?3, ?4, ?5, ?6, 1, NULL, 'available')",
                params![
                    ev_id.to_string(),
                    action_id.to_string(),
                    git_snap_ref,
                    obj_hash.as_prefixed_str(),
                    INVENTORY_OBSERVER_PRINCIPAL,
                    now.as_i64(),
                ],
            )?;
            Some(ev_id.to_string())
        } else {
            None
        };

        tx.execute(
            "UPDATE actions
                SET state = ?1,
                    reconciliation_status = ?2,
                    revision = revision + 1,
                    updated_at_ms = ?3
              WHERE action_id = ?4",
            params![
                target_action_state,
                target_rec_status,
                now.as_i64(),
                action_id.to_string(),
            ],
        )?;

        let final_receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
        tx.execute(
            "UPDATE integration_publications
                SET state = ?1,
                    reconciliation_status = ?2,
                    observed_old_oid_json = ?3,
                    observed_new_oid_json = ?4,
                    evidence_id = ?5,
                    command_receipt_id = ?6,
                    revision = revision + 1,
                    updated_at_ms = ?7
              WHERE publication_id = ?8",
            params![
                target_pub_state,
                target_rec_status,
                old_oid_json,
                new_oid_json,
                stored_ev_id,
                final_receipt_id.to_string(),
                now.as_i64(),
                pub_id,
            ],
        )?;

        // Règle F010 : ne jamais libérer le bail sur outcome_unknown !
        if !is_unknown && auto_lease {
            let _ = tx.execute(
                "UPDATE resource_leases
                    SET state = 'released'
                  WHERE lease_id = ?1 AND state IN ('held', 'suspect', 'reconciling')",
                [lease_id.to_string()],
            )?;
        }

        let seq = insert_direct_event_and_outbox_tx(
            tx,
            &daemon,
            &consumer_ver,
            now,
            id_gen.new_uuid(),
            &actor_ref_owned,
            &actor_id_owned,
            &cmd_owned,
            final_receipt_id,
            DirectEventParams {
                aggregate_type: "integration_publication",
                aggregate_id: &pub_id,
                aggregate_revision: Revision::new(2),
                event_ordinal: 0,
                event_type: "IntegrationEffectObserved",
                project_id: Some(cand.project_id),
                sensitivity: "project",
                payload: &json!({
                    "publication_id": pub_id,
                    "candidate_id": cand.candidate_id.to_string(),
                    "action_id": action_id.to_string(),
                    "lease_id": lease_id.to_string(),
                    "lease_epoch": lease_epoch,
                    "state": target_pub_state,
                    "reconciliation_status": target_rec_status,
                    "evidence_id": stored_ev_id,
                }),
                outbox_destinations: &["clients"],
            },
        )?;
        let _rcpt = insert_direct_receipt_last_tx(
            tx,
            &daemon,
            retention_days,
            now,
            &actor_id_owned,
            &cmd_owned,
            final_receipt_id,
            wire_digest,
            cand.candidate_id.as_uuid(),
            Revision::new(2),
            target_rcpt_state,
            Some(seq),
            Some(seq),
            Some(format!("integration-publication:{pub_id}")),
        )?;
        let seq_u64 = u64::try_from(seq).unwrap_or(0);
        Ok((Some((daemon.stream_id, seq_u64)), true))
    });

    match cursor_res {
        Ok((cursor, committed)) => {
            if !committed && let Some(ref staged) = staged_opt {
                release_cas_handle(store, staged);
            }
            Err((err, cursor))
        }
        Err(store_err) => {
            if let Some(ref staged) = staged_opt {
                release_cas_handle(store, staged);
            }
            tracing::error!(
                error = %store_err,
                publication_id = %prepared.publication_id,
                action_id = %prepared.action_id,
                "Échec SQLite lors de la finalisation d'échec de publication Git"
            );
            Err((
                classify_finalize_tx_error(cmd.command_id, Some(err), &store_err),
                None,
            ))
        }
    }
}

fn target_is_checked_out_or_reserved(
    inventory: &git_inspector::WorktreeInventory,
    target_ref: &str,
) -> bool {
    inventory.items.iter().any(|item| {
        item.branch_ref.as_deref() == Some(target_ref)
            || item
                .operation_branches
                .iter()
                .any(|operation| operation.branch_ref == target_ref)
    })
}

async fn collect_git_inventory_ipc(
    repo: &Path,
) -> Result<git_inspector::WorktreeInventory, IpcError> {
    git_inspector::collect(repo, None)
        .await
        .map_err(|error| match error {
            git_inspector::InventoryError::GitUnavailable { .. }
            | git_inspector::InventoryError::VersionUnsupported => {
                IpcError::from_reason(ReasonCode::GitVersionUnsupported, error.to_string())
            }
            _ => internal_ipc_error(&error.to_string(), None),
        })
}

pub(super) async fn reobserve_post_cas_real(
    repo: std::path::PathBuf,
    target_ref: String,
    format: GitObjectFormat,
) -> Result<(GitObjectId, git_inspector::WorktreeInventory), String> {
    let oid = read_direct_ref_oid(&repo, &target_ref, format)
        .await
        .map_err(|err| format!("relecture cible post-CAS échouée : {}", err.message))?;
    let inv = git_inspector::collect(&repo, None)
        .await
        .map_err(|err| format!("réobservation inventaire post-CAS échouée : {err}"))?;
    Ok((oid, inv))
}

fn empty_git_cas_post_observation() -> GitCasPostObservation {
    GitCasPostObservation {
        observed_new_oid: None,
        inventory_coverage: None,
        target_checked_out: None,
        git_profile_digest: None,
        detail: None,
    }
}

struct CasPrecheckOk {
    inventory: git_inspector::WorktreeInventory,
    format: GitObjectFormat,
    before: Option<GitObjectId>,
}

async fn prepare_cas_publication_prechecks(
    repo: &Path,
    target_ref: &str,
    old_oid: Option<&GitObjectId>,
    new_oid: &GitObjectId,
) -> Result<CasPrecheckOk, GitCasPublishOutcome> {
    let pre_old = old_oid.cloned();
    let empty_post = empty_git_cas_post_observation();
    if !is_worktree_branch_ref(target_ref) {
        return Err(GitCasPublishOutcome::FailedOrUnknown {
            error: IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                "La cible doit être une branche Git complète",
                RetryClass::Never,
            ),
            reconciliation_status: "target_diverged",
            observed_old_oid: pre_old,
            post: empty_post,
        });
    }
    let inventory = match collect_git_inventory_ipc(repo).await {
        Ok(inv) => inv,
        Err(error) => {
            return Err(GitCasPublishOutcome::FailedOrUnknown {
                error,
                reconciliation_status: "observation_unavailable",
                observed_old_oid: pre_old,
                post: empty_post,
            });
        }
    };
    if target_is_checked_out_or_reserved(&inventory, target_ref) {
        return Err(GitCasPublishOutcome::FailedOrUnknown {
            error: IpcError::from_reason(
                ReasonCode::TargetCheckedOut,
                "La branche cible est checkout ou réservée par une opération Git",
            ),
            reconciliation_status: "target_diverged",
            observed_old_oid: pre_old,
            post: GitCasPostObservation {
                observed_new_oid: None,
                inventory_coverage: Some(inventory.coverage.status),
                target_checked_out: Some(true),
                git_profile_digest: Some(inventory.git_profile_digest),
                detail: Some(String::from("cible checkout avant CAS")),
            },
        });
    }
    if inventory.coverage.status != InventoryCoverageStatus::Complete {
        return Err(GitCasPublishOutcome::FailedOrUnknown {
            error: IpcError::new(
                ErrorCode::ResourceBusy,
                None,
                "L'inventaire incomplet ne permet pas de déclarer la branche libre",
                RetryClass::AfterRefresh,
            ),
            reconciliation_status: "observation_unavailable",
            observed_old_oid: pre_old,
            post: GitCasPostObservation {
                observed_new_oid: None,
                inventory_coverage: Some(inventory.coverage.status),
                target_checked_out: Some(false),
                git_profile_digest: Some(inventory.git_profile_digest),
                detail: Some(String::from("inventaire incomplet avant CAS")),
            },
        });
    }
    let format = inventory.object_format;
    verify_cas_commit_oids(repo, format, old_oid, new_oid).await?;
    let before = if old_oid.is_some() {
        match read_direct_ref_oid(repo, target_ref, format).await {
            Ok(oid) => Some(oid),
            Err(error) => {
                return Err(GitCasPublishOutcome::FailedOrUnknown {
                    error,
                    reconciliation_status: "observation_unavailable",
                    observed_old_oid: pre_old,
                    post: empty_post,
                });
            }
        }
    } else {
        None
    };
    Ok(CasPrecheckOk {
        inventory,
        format,
        before,
    })
}

async fn verify_cas_commit_oids(
    repo: &Path,
    format: GitObjectFormat,
    old_oid: Option<&GitObjectId>,
    new_oid: &GitObjectId,
) -> Result<(), GitCasPublishOutcome> {
    let pre_old = old_oid.cloned();
    let empty_post = empty_git_cas_post_observation();
    for oid in old_oid.into_iter().chain(std::iter::once(new_oid)) {
        if oid.format != format || oid.is_null() || GitObjectId::parse(format, &oid.hex).is_err() {
            return Err(GitCasPublishOutcome::FailedOrUnknown {
                error: IpcError::new(
                    ErrorCode::InvalidArgument,
                    None,
                    "OID complet non nul au format du dépôt requis",
                    RetryClass::Never,
                ),
                reconciliation_status: "target_diverged",
                observed_old_oid: pre_old,
                post: empty_post,
            });
        }
        let object = match run_git_cas_command(repo, &["cat-file", "-t", &oid.hex]).await {
            Ok(o) => o,
            Err(error) => {
                return Err(GitCasPublishOutcome::FailedOrUnknown {
                    error,
                    reconciliation_status: "observation_unavailable",
                    observed_old_oid: pre_old,
                    post: empty_post,
                });
            }
        };
        if !object.status.success() || object.stdout.as_slice() != b"commit\n" {
            return Err(GitCasPublishOutcome::FailedOrUnknown {
                error: IpcError::new(
                    ErrorCode::InvalidArgument,
                    None,
                    "Un OID d'adoption ne désigne pas un commit",
                    RetryClass::Never,
                ),
                reconciliation_status: "target_diverged",
                observed_old_oid: pre_old,
                post: empty_post,
            });
        }
    }
    Ok(())
}

async fn verify_post_cas_observation(
    repo: &Path,
    target_ref: &str,
    pre_old: Option<GitObjectId>,
    new_oid: &GitObjectId,
    format: GitObjectFormat,
    obs_res: Result<(GitObjectId, git_inspector::WorktreeInventory), String>,
) -> GitCasPublishOutcome {
    let (post_oid, post_inv) = match obs_res {
        Ok(obs) => obs,
        Err(detail) => {
            let fallback_oid = read_direct_ref_oid(repo, target_ref, format).await.ok();
            return GitCasPublishOutcome::FailedOrUnknown {
                error: IpcError::from_reason(
                    ReasonCode::GitOutcomeUnknown,
                    "Réobservation post-CAS impossible ; réconciliation requise",
                ),
                reconciliation_status: "observation_unavailable",
                observed_old_oid: pre_old,
                post: GitCasPostObservation {
                    observed_new_oid: fallback_oid,
                    inventory_coverage: None,
                    target_checked_out: None,
                    git_profile_digest: None,
                    detail: Some(detail),
                },
            };
        }
    };
    let checked_out_now = target_is_checked_out_or_reserved(&post_inv, target_ref);
    if post_inv.coverage.status != InventoryCoverageStatus::Complete {
        return GitCasPublishOutcome::FailedOrUnknown {
            error: IpcError::from_reason(
                ReasonCode::GitOutcomeUnknown,
                "Inventaire post-CAS incomplet ; réconciliation requise",
            ),
            reconciliation_status: "observation_unavailable",
            observed_old_oid: pre_old,
            post: GitCasPostObservation {
                observed_new_oid: Some(post_oid),
                inventory_coverage: Some(post_inv.coverage.status),
                target_checked_out: Some(checked_out_now),
                git_profile_digest: Some(post_inv.git_profile_digest),
                detail: Some(String::from("inventaire post-CAS incomplet")),
            },
        };
    }
    if checked_out_now {
        return GitCasPublishOutcome::FailedOrUnknown {
            error: IpcError::from_reason(
                ReasonCode::GitOutcomeUnknown,
                "La branche cible est devenue checkout ou réservée pendant le CAS ; réconciliation requise",
            ),
            reconciliation_status: "target_diverged",
            observed_old_oid: pre_old,
            post: GitCasPostObservation {
                observed_new_oid: Some(post_oid),
                inventory_coverage: Some(post_inv.coverage.status),
                target_checked_out: Some(true),
                git_profile_digest: Some(post_inv.git_profile_digest),
                detail: Some(String::from("checkout ou opération apparue après CAS")),
            },
        };
    }
    if &post_oid != new_oid {
        let detail = format!(
            "OID réobservé post-CAS ({}) diffère de candidate.new_oid ({})",
            post_oid.hex, new_oid.hex
        );
        return GitCasPublishOutcome::FailedOrUnknown {
            error: IpcError::from_reason(
                ReasonCode::GitOutcomeUnknown,
                "Divergence post-CAS de la branche cible ; réconciliation requise",
            ),
            reconciliation_status: "target_diverged",
            observed_old_oid: pre_old,
            post: GitCasPostObservation {
                observed_new_oid: Some(post_oid),
                inventory_coverage: Some(post_inv.coverage.status),
                target_checked_out: Some(false),
                git_profile_digest: Some(post_inv.git_profile_digest),
                detail: Some(detail),
            },
        };
    }
    GitCasPublishOutcome::VerifiedSuccess {
        observed_old_oid: pre_old,
        observed_new_oid: post_oid.clone(),
        post: GitCasPostObservation {
            observed_new_oid: Some(post_oid),
            inventory_coverage: Some(post_inv.coverage.status),
            target_checked_out: Some(false),
            git_profile_digest: Some(post_inv.git_profile_digest),
            detail: None,
        },
    }
}

fn target_moved_cas_outcome(
    pre: &CasPrecheckOk,
    observed_old_oid: Option<GitObjectId>,
    after_oid: Option<GitObjectId>,
    message: &str,
    detail: &str,
) -> GitCasPublishOutcome {
    GitCasPublishOutcome::FailedOrUnknown {
        error: IpcError::from_reason(ReasonCode::TargetMoved, message),
        reconciliation_status: "target_diverged",
        observed_old_oid,
        post: GitCasPostObservation {
            observed_new_oid: after_oid,
            inventory_coverage: Some(pre.inventory.coverage.status),
            target_checked_out: Some(false),
            git_profile_digest: Some(pre.inventory.git_profile_digest),
            detail: Some(detail.to_owned()),
        },
    }
}

async fn classify_cas_non_zero_exit(
    repo: &Path,
    target_ref: &str,
    old_oid: Option<&GitObjectId>,
    new_oid: &GitObjectId,
    pre: &CasPrecheckOk,
    outcome: &std::process::Output,
) -> GitCasPublishOutcome {
    let pre_old = old_oid.cloned();
    let stderr_text = String::from_utf8_lossy(&outcome.stderr);
    let has_lock_issue = stderr_text.contains(".lock")
        || stderr_text.contains("Unable to create")
        || stderr_text.contains("File exists");
    let after_oid = read_direct_ref_oid(repo, target_ref, pre.format).await.ok();
    if outcome.status.code().is_some() && !has_lock_issue {
        if let (Some(expected_old), Some(before_oid)) = (old_oid, pre.before.as_ref())
            && before_oid != expected_old
            && after_oid.as_ref().is_some_and(|after| after == before_oid)
        {
            return target_moved_cas_outcome(
                pre,
                pre_old,
                after_oid,
                "L'OID courant de la branche diffère de l'ancien OID attendu",
                "cible déplacée avant CAS",
            );
        }
        if after_oid.as_ref().is_some_and(|after| after == new_oid) {
            return GitCasPublishOutcome::FailedOrUnknown {
                error: IpcError::from_reason(
                    ReasonCode::GitOutcomeUnknown,
                    "L'état cible attendu est déjà présent sur la référence ; réconciliation requise",
                ),
                reconciliation_status: "desired_state_present",
                observed_old_oid: pre_old,
                post: GitCasPostObservation {
                    observed_new_oid: after_oid,
                    inventory_coverage: Some(pre.inventory.coverage.status),
                    target_checked_out: Some(false),
                    git_profile_digest: Some(pre.inventory.git_profile_digest),
                    detail: Some(String::from(
                        "état cible déjà présent sur la référence lors du CAS",
                    )),
                },
            };
        }
        if let Some(expected_old) = old_oid {
            let moved_to_other_oid = after_oid
                .as_ref()
                .is_some_and(|after| after != expected_old);
            let ref_deleted = after_oid.is_none()
                && run_git_cas_command(repo, &["show-ref", "--verify", "--quiet", target_ref])
                    .await
                    .is_ok_and(|chk| chk.status.code() == Some(1));
            if moved_to_other_oid || ref_deleted {
                return target_moved_cas_outcome(
                    pre,
                    pre_old,
                    after_oid,
                    "L'OID courant de la branche diffère de l'ancien OID attendu",
                    "cible déplacée avant CAS",
                );
            }
        }
        if old_oid.is_none()
            && run_git_cas_command(repo, &["show-ref", "--verify", "--quiet", target_ref])
                .await
                .is_ok_and(|chk| chk.status.success())
        {
            return target_moved_cas_outcome(
                pre,
                pre_old,
                after_oid,
                "La référence cible existe déjà",
                "référence cible déjà créée avant CAS",
            );
        }
    }
    GitCasPublishOutcome::FailedOrUnknown {
        error: IpcError::from_reason(
            ReasonCode::GitOutcomeUnknown,
            "Issue du CAS Git à réconcilier",
        ),
        reconciliation_status: "outcome_unknown",
        observed_old_oid: pre_old,
        post: GitCasPostObservation {
            observed_new_oid: after_oid,
            inventory_coverage: None,
            target_checked_out: None,
            git_profile_digest: None,
            detail: Some(String::from("issue CAS Git incertaine")),
        },
    }
}

pub(super) async fn execute_ref_cas_with_observer<F, Fut>(
    repo: &Path,
    target_ref: &str,
    old_oid: Option<&GitObjectId>,
    new_oid: &GitObjectId,
    reobserve: F,
) -> GitCasPublishOutcome
where
    F: FnOnce(std::path::PathBuf, String, GitObjectFormat) -> Fut,
    Fut: std::future::Future<
            Output = Result<(GitObjectId, git_inspector::WorktreeInventory), String>,
        >,
{
    execute_ref_cas_with_hooks(
        repo,
        target_ref,
        old_oid,
        new_oid,
        |_, _, _| async {},
        reobserve,
    )
    .await
}

pub(super) async fn execute_ref_cas_with_hooks<B, BFut, F, Fut>(
    repo: &Path,
    target_ref: &str,
    old_oid: Option<&GitObjectId>,
    new_oid: &GitObjectId,
    before_cas: B,
    reobserve: F,
) -> GitCasPublishOutcome
where
    B: FnOnce(std::path::PathBuf, String, GitObjectFormat) -> BFut,
    BFut: std::future::Future<Output = ()>,
    F: FnOnce(std::path::PathBuf, String, GitObjectFormat) -> Fut,
    Fut: std::future::Future<
            Output = Result<(GitObjectId, git_inspector::WorktreeInventory), String>,
        >,
{
    let pre = match prepare_cas_publication_prechecks(repo, target_ref, old_oid, new_oid).await {
        Ok(pre) => pre,
        Err(err_outcome) => return err_outcome,
    };
    before_cas(repo.to_path_buf(), target_ref.to_owned(), pre.format).await;
    let expected_cas_old = match old_oid {
        Some(old) => old.hex.as_str(),
        None => match pre.format {
            GitObjectFormat::Sha1 => "0000000000000000000000000000000000000000",
            GitObjectFormat::Sha256 => {
                "0000000000000000000000000000000000000000000000000000000000000000"
            }
        },
    };
    let Ok(outcome) = run_git_cas_command(
        repo,
        &[
            "update-ref",
            "--no-deref",
            target_ref,
            &new_oid.hex,
            expected_cas_old,
        ],
    )
    .await
    else {
        return GitCasPublishOutcome::FailedOrUnknown {
            error: IpcError::from_reason(
                ReasonCode::GitOutcomeUnknown,
                "Issue du CAS Git à réconcilier",
            ),
            reconciliation_status: "outcome_unknown",
            observed_old_oid: old_oid.cloned(),
            post: empty_git_cas_post_observation(),
        };
    };

    if outcome.status.success() {
        let obs_res = reobserve(repo.to_path_buf(), target_ref.to_owned(), pre.format).await;
        return verify_post_cas_observation(
            repo,
            target_ref,
            old_oid.cloned(),
            new_oid,
            pre.format,
            obs_res,
        )
        .await;
    }

    classify_cas_non_zero_exit(repo, target_ref, old_oid, new_oid, &pre, &outcome).await
}

async fn apply_adoption_ref_cas(
    repo: &Path,
    target_ref: &str,
    old_oid: &GitObjectId,
    new_oid: &GitObjectId,
) -> GitCasPublishOutcome {
    execute_ref_cas_with_observer(
        repo,
        target_ref,
        Some(old_oid),
        new_oid,
        reobserve_post_cas_real,
    )
    .await
}

async fn read_direct_ref_oid(
    repo: &Path,
    target_ref: &str,
    format: GitObjectFormat,
) -> Result<GitObjectId, IpcError> {
    let symbolic = run_git_cas_command(
        repo,
        &["symbolic-ref", "--quiet", "--no-recurse", target_ref],
    )
    .await?;
    match symbolic.status.code() {
        Some(0) => {
            return Err(IpcError::from_reason(
                ReasonCode::SymbolicTargetUnsupported,
                "La branche cible doit être une référence directe",
            ));
        }
        Some(1) => {}
        _ => {
            return Err(internal_ipc_error(
                "Type de la branche cible illisible",
                None,
            ));
        }
    }
    let reference =
        run_git_cas_command(repo, &["show-ref", "--verify", "--hash", target_ref]).await?;
    if !reference.status.success() {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "La branche cible doit exister et être lisible",
            RetryClass::Never,
        ));
    }
    std::str::from_utf8(&reference.stdout)
        .ok()
        .and_then(|line| line.strip_suffix('\n'))
        .and_then(|hex| GitObjectId::parse(format, hex).ok())
        .filter(|oid| !oid.is_null())
        .ok_or_else(|| internal_ipc_error("OID de la branche cible illisible", None))
}

pub(super) async fn run_git_cas_command(
    repo: &Path,
    args: &[&str],
) -> Result<std::process::Output, IpcError> {
    let path =
        std::env::var_os("PATH").ok_or_else(|| internal_ipc_error("PATH de Git absent", None))?;
    let mut cmd = Command::new("git");
    cmd.current_dir(repo)
        .env_clear()
        .env("PATH", path)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .args([
            "--no-replace-objects",
            "-c",
            "protocol.allow=never",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args);
    let Ok(Ok(output)) = timeout(Duration::from_secs(15), cmd.output()).await else {
        return Err(IpcError::from_reason(
            ReasonCode::GitOutcomeUnknown,
            "Délai ou erreur système lors de la commande Git ; réconciliation requise",
        ));
    };
    Ok(output)
}

async fn apply_ref_creation_cas(
    repo: &Path,
    target_ref: &str,
    new_oid: &GitObjectId,
) -> GitCasPublishOutcome {
    execute_ref_cas_with_observer(repo, target_ref, None, new_oid, reobserve_post_cas_real).await
}

type IntegrationCandidateRow = (
    String,
    i64,
    i64,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    String,
);

type IntegrationPublicationRow = (
    String,
    String,
    i64,
    String,
    String,
    String,
    String,
    String,
    i64,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    i64,
    i64,
);

fn read_integration_candidate_sql(
    conn: &Connection,
    candidate_id: IntegrationCandidateId,
) -> Result<IntegrationCandidateRecord, StoreError> {
    let row: Option<IntegrationCandidateRow> = conn
        .query_row(
            "SELECT project_id, project_revision, revision, repo_id, repository_root_path,
                    target_ref, git_profile_digest, old_oid_json, source_oid_json, new_oid_json
               FROM integration_candidates
              WHERE candidate_id = ?1",
            [candidate_id.to_string()],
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
                ))
            },
        )
        .optional()?;
    let Some((
        proj_str,
        proj_rev,
        rev,
        repo_id,
        repo_root,
        target_ref,
        profile_digest,
        old_json,
        source_json,
        new_json,
    )) = row
    else {
        return Err(StoreError::NotFound(String::from(
            "candidat d'intégration introuvable",
        )));
    };
    let rev_u64 = u64::try_from(rev).map_err(|_| {
        StoreError::StorageCorrupt(String::from("integration_candidates.revision négative"))
    })?;
    let proj_rev_u64 = u64::try_from(proj_rev).map_err(|_| {
        StoreError::StorageCorrupt(String::from(
            "integration_candidates.project_revision négative",
        ))
    })?;
    let project_id: ProjectId = proj_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("integration_candidates.project_id invalide"))
    })?;
    let git_profile_digest = profile_digest.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from(
            "integration_candidates.git_profile_digest invalide",
        ))
    })?;
    let old_oid: Option<GitObjectId> = old_json
        .as_deref()
        .map(|s| {
            serde_json::from_str(s).map_err(|e| {
                StoreError::StorageCorrupt(format!(
                    "integration_candidates.old_oid_json corrompu : {e}"
                ))
            })
        })
        .transpose()?;
    let source_oid: GitObjectId = serde_json::from_str(&source_json).map_err(|e| {
        StoreError::StorageCorrupt(format!(
            "integration_candidates.source_oid_json corrompu : {e}"
        ))
    })?;
    let new_oid: GitObjectId = serde_json::from_str(&new_json).map_err(|e| {
        StoreError::StorageCorrupt(format!(
            "integration_candidates.new_oid_json corrompu : {e}"
        ))
    })?;
    Ok(IntegrationCandidateRecord {
        candidate_id,
        revision: Revision::new(rev_u64),
        project_id,
        project_revision: Revision::new(proj_rev_u64),
        repo_id,
        repository_root_path: repo_root,
        target: DirectIntegrationTarget {
            ref_name: target_ref,
            precondition: match old_oid {
                Some(oid) => IntegrationTargetPrecondition::ObservedOid(oid),
                None => IntegrationTargetPrecondition::RefAbsent,
            },
            git_profile_digest,
        },
        source_oid,
        new_oid,
    })
}

fn resolve_integration_candidate_uuid_conn(
    conn: &Connection,
    input: &GetIntegrationQuery,
) -> Result<Uuid, StoreError> {
    let resolved_from_pub: Option<Uuid> = if let Some(ref pub_id) = input.integration_id {
        let found: Option<String> = conn
            .query_row(
                "SELECT candidate_id FROM integration_publications WHERE publication_id = ?1",
                [pub_id.trim()],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(cid) = found {
            let parsed = Uuid::parse_str(cid.trim()).map_err(|_| {
                StoreError::StorageCorrupt(String::from(
                    "integration_publications.candidate_id invalide",
                ))
            })?;
            Some(parsed)
        } else {
            let trimmed = pub_id.trim().trim_start_matches("cand-");
            Some(
                Uuid::parse_str(trimmed)
                    .map_err(|_| StoreError::NotFound(String::from("intégration introuvable")))?,
            )
        }
    } else {
        None
    };

    let explicit_cand: Option<Uuid> = if let Some(ref cid) = input.candidate_id {
        let trimmed = cid.trim().trim_start_matches("cand-");
        Some(
            Uuid::parse_str(trimmed)
                .map_err(|_| StoreError::NotFound(String::from("intégration introuvable")))?,
        )
    } else {
        None
    };

    match (resolved_from_pub, explicit_cand) {
        (Some(a), Some(b)) if a != b => Err(StoreError::NotFound(String::from(
            "intégration introuvable",
        ))),
        (Some(a), _) | (None, Some(a)) => Ok(a),
        (None, None) => Err(StoreError::InvalidArgument {
            reason: None,
            message: String::from("integration_id ou candidate_id requis"),
        }),
    }
}

pub(super) fn read_get_integration_conn(
    conn: &Connection,
    input: &GetIntegrationQuery,
    explicit_project: Option<ProjectId>,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<GetIntegrationResponse, StoreError> {
    if let Some(ep) = explicit_project
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let cand_uuid = resolve_integration_candidate_uuid_conn(conn, input)?;

    let cand = read_integration_candidate_sql(conn, IntegrationCandidateId::from_uuid(cand_uuid))?;
    if let Some(ref expected_repo) = input.repo_id
        && expected_repo != &cand.repo_id
    {
        return Err(StoreError::NotFound(String::from(
            "intégration introuvable",
        )));
    }
    enforce_target_project_visibility(
        Some(cand.project_id),
        explicit_project,
        allowed,
        "intégration introuvable",
    )?;

    let publications = read_integration_publications_sql(conn, cand.candidate_id)?;
    let latest = publications.first();
    let old_oid = match &cand.target.precondition {
        IntegrationTargetPrecondition::ObservedOid(oid) => Some(oid.clone()),
        IntegrationTargetPrecondition::RefAbsent => None,
    };
    let state_label = match latest.map(|p| p.state) {
        Some(WirePubState::Published) => String::from("published"),
        Some(WirePubState::OutcomeUnknown) => String::from("outcome_unknown"),
        Some(WirePubState::Reconciled) => String::from("reconciled"),
        Some(WirePubState::Failed) => String::from("failed"),
        Some(WirePubState::Intended) => String::from("intended"),
        Some(WirePubState::InFlight) => String::from("in_flight"),
        _ => String::from("prepared"),
    };
    Ok(GetIntegrationResponse {
        integration_id: latest.map_or_else(
            || cand.candidate_id.to_string(),
            |p| p.publication_id.clone(),
        ),
        candidate_id: cand.candidate_id.to_string(),
        project_id: cand.project_id,
        repo_id: cand.repo_id,
        target_ref: cand.target.ref_name,
        state: state_label,
        reconciliation_status: latest.and_then(|p| p.reconciliation_status),
        source_oid: Some(cand.source_oid),
        old_oid,
        new_oid: latest
            .and_then(|p| p.observed_new_oid.clone())
            .or(Some(cand.new_oid)),
        evidence_id: latest.and_then(|p| p.evidence_id.clone()),
        revision: latest.map_or_else(|| cand.revision.as_u64(), |p| p.revision),
        publications,
    })
}

fn read_integration_publication_row(
    r: &rusqlite::Row<'_>,
) -> rusqlite::Result<IntegrationPublicationRow> {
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
        r.get(17)?,
    ))
}

fn decode_integration_publication_row(
    row: IntegrationPublicationRow,
) -> Result<IntegrationPublicationProjection, StoreError> {
    let (
        pub_id,
        cid,
        cand_rev,
        pid_str,
        repo_id,
        target_ref,
        action_id,
        lease_id,
        lease_epoch,
        scope_id,
        state_str,
        rec_str,
        old_json,
        new_json,
        ev_id,
        rev,
        created_ms,
        updated_ms,
    ) = row;
    let cand_rev_u64 = u64::try_from(cand_rev).map_err(|_| {
        StoreError::StorageCorrupt(String::from(
            "integration_publications.candidate_revision négative",
        ))
    })?;
    let lease_epoch_u64 = u64::try_from(lease_epoch).map_err(|_| {
        StoreError::StorageCorrupt(String::from("integration_publications.lease_epoch négatif"))
    })?;
    let rev_u64 = u64::try_from(rev).map_err(|_| {
        StoreError::StorageCorrupt(String::from("integration_publications.revision négative"))
    })?;
    let project_id: ProjectId = pid_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("integration_publications.project_id invalide"))
    })?;
    let observed_old_oid: Option<GitObjectId> = old_json
        .as_deref()
        .map(|s| {
            serde_json::from_str(s).map_err(|e| {
                StoreError::StorageCorrupt(format!(
                    "integration_publications.observed_old_oid_json corrompu : {e}"
                ))
            })
        })
        .transpose()?;
    let observed_new_oid: Option<GitObjectId> = new_json
        .as_deref()
        .map(|s| {
            serde_json::from_str(s).map_err(|e| {
                StoreError::StorageCorrupt(format!(
                    "integration_publications.observed_new_oid_json corrompu : {e}"
                ))
            })
        })
        .transpose()?;
    Ok(IntegrationPublicationProjection {
        publication_id: pub_id,
        candidate_id: cid,
        candidate_revision: cand_rev_u64,
        project_id,
        repo_id,
        target_ref,
        action_id,
        lease_id,
        lease_epoch: lease_epoch_u64,
        scope_id,
        state: parse_wire_pub_state(&state_str)?,
        reconciliation_status: rec_str
            .as_deref()
            .map(parse_wire_reconcile_status)
            .transpose()?,
        observed_old_oid,
        observed_new_oid,
        evidence_id: ev_id,
        revision: rev_u64,
        created_at_ms: created_ms,
        updated_at_ms: updated_ms,
    })
}

fn read_integration_publications_sql(
    conn: &Connection,
    candidate_id: IntegrationCandidateId,
) -> Result<Vec<IntegrationPublicationProjection>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT publication_id, candidate_id, candidate_revision, project_id, repo_id,
                target_ref, action_id, lease_id, lease_epoch, scope_id, state,
                reconciliation_status, observed_old_oid_json, observed_new_oid_json,
                evidence_id, revision, created_at_ms, updated_at_ms
           FROM integration_publications
          WHERE candidate_id = ?1
          ORDER BY created_at_ms DESC, publication_id DESC",
    )?;
    let rows = stmt.query_map([candidate_id.to_string()], read_integration_publication_row)?;
    let mut publications = Vec::new();
    for row in rows {
        publications.push(decode_integration_publication_row(row?)?);
    }
    Ok(publications)
}

fn parse_wire_pub_state(raw: &str) -> Result<WirePubState, StoreError> {
    match raw {
        "intended" => Ok(WirePubState::Intended),
        "in_flight" => Ok(WirePubState::InFlight),
        "published" => Ok(WirePubState::Published),
        "failed" => Ok(WirePubState::Failed),
        "outcome_unknown" => Ok(WirePubState::OutcomeUnknown),
        "reconciled" => Ok(WirePubState::Reconciled),
        other => Err(StoreError::StorageCorrupt(format!(
            "integration_publications.state inconnu : {other}"
        ))),
    }
}

fn parse_wire_reconcile_status(raw: &str) -> Result<WireReconcileStatus, StoreError> {
    match raw {
        "effect_observed" => Ok(WireReconcileStatus::EffectObserved),
        "desired_state_present" => Ok(WireReconcileStatus::DesiredStatePresent),
        "candidate_included" => Ok(WireReconcileStatus::CandidateIncluded),
        "target_diverged" => Ok(WireReconcileStatus::TargetDiverged),
        "observation_unavailable" => Ok(WireReconcileStatus::ObservationUnavailable),
        "outcome_unknown" => Ok(WireReconcileStatus::OutcomeUnknown),
        other => Err(StoreError::StorageCorrupt(format!(
            "integration_publications.reconciliation_status inconnu : {other}"
        ))),
    }
}
