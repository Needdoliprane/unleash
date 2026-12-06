// SPDX-License-Identifier: Apache-2.0

use super::super::{
    DaemonRuntimeState, decode_command_payload, internal_ipc_error,
    publish_committed_events_ordered,
};
use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::Transaction;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;
use std::collections::BTreeSet;
use std::collections::HashSet;
use std::sync::Arc;
use unleash_domain::ActorId;
use unleash_domain::AuthorityGeneration;
use unleash_domain::DiscoveryReceiptId;
use unleash_domain::DraftId;
use unleash_domain::ProjectId;
use unleash_domain::ReceiptId;
use unleash_domain::RegistryVersionId;
use unleash_domain::Revision;
use unleash_domain::Sha256Digest;
use unleash_domain::TimestampMs;
use unleash_protocol::ClientKind;
use unleash_protocol::CommandEnvelope;
use unleash_protocol::CommandReceipt;
use unleash_protocol::IpcError;
use unleash_protocol::ReasonCode;
use unleash_protocol::ReceiptState;
use unleash_protocol::dto::CreateRoleDraftPayload;
use unleash_protocol::dto::CreateSkillDraftPayload;
use unleash_protocol::dto::DeprecateRoleVersionPayload;
use unleash_protocol::dto::DeprecateSkillVersionPayload;
use unleash_protocol::dto::PublishRoleVersionPayload;
use unleash_protocol::dto::PublishSkillVersionPayload;
use unleash_protocol::dto::RequestSkillEvaluationPayload;
use unleash_protocol::dto::RevokeRoleVersionPayload;
use unleash_protocol::dto::RevokeSkillVersionPayload;
use unleash_protocol::dto::SaveRoleDraftPayload;
use unleash_protocol::dto::SaveSkillDraftPayload;
use unleash_protocol::dto::ValidateRolePayload;
use unleash_protocol::dto::ValidateSkillPayload;
use unleash_store::StoreError;
use unleash_store::WriteCriticality;
use unleash_store::registry_studio::CreateRegistryDraftRequest;
use unleash_store::registry_studio::PublicationState;
use unleash_store::registry_studio::RegistryBundleDocument;
use unleash_store::registry_studio::RegistryScopeKind;
use unleash_store::registry_studio::RequestSkillEvaluationRequest;
use unleash_store::registry_studio::SaveRegistryDraftRequest;
use unleash_store::registry_studio::StudioEntryKind;
use unleash_store::registry_studio::ValidateRegistryDraftRequest;
use uuid::Uuid;

use super::primitives::{
    DirectEventParams, check_daemon_guard_conn, check_direct_replay_tx,
    check_studio_draft_replay_conn, compute_wire_digest, ensure_active_user_principal_tx,
    insert_direct_event_and_outbox_tx, insert_direct_receipt_last_tx, invalid_cmd,
    preflight_command_guard, read_verified_cas_bytes_conn, release_cas_handle, stage_cas_handle,
    tx_publish_cas_handle,
};
use super::studio_helpers::{
    deterministic_version_uuid, enforce_registry_write_scope, merge_role_bundle_document,
    merge_skill_bundle_document, package_role_bundle_document, package_skill_bundle_document,
    read_draft_scope_conn, read_studio_draft_row_conn, resolve_draft_id_conn,
    resolve_registry_version_string_conn, resolve_studio_scope, resolve_version_by_ref_conn,
    resolve_version_by_uuid_conn,
};

// ============================================================================
// Commandes Studio Rôles & Skills (Create*, Save*, Validate*, Publish*, Deprecate*, Revoke*, Eval)
// ============================================================================

pub(super) async fn cmd_create_studio_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    kind: StudioEntryKind,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd(
            cmd.command_id,
            "aggregate_id non nul requis pour la création d'un brouillon",
        ));
    }
    let (entry_id, wire_scope_kind, scope_owner_key, document) = if kind == StudioEntryKind::Role {
        let p: CreateRoleDraftPayload =
            decode_command_payload(cmd, "Payload CreateRoleDraft invalide ou champs inconnus")?;
        let doc = package_role_bundle_document(
            &p.role_id,
            p.content.as_deref(),
            &p.skills,
            p.provenance_ref.as_deref(),
            p.discovery_receipt_id,
        );
        (p.role_id, p.scope_kind, p.scope_owner_key, doc)
    } else {
        let p: CreateSkillDraftPayload =
            decode_command_payload(cmd, "Payload CreateSkillDraft invalide ou champs inconnus")?;
        let doc = package_skill_bundle_document(
            &p.skill_id,
            &p.content,
            p.contract_ref.as_deref(),
            p.provenance_ref.as_deref(),
            p.discovery_receipt_id,
        );
        (p.skill_id, p.scope_kind, p.scope_owner_key, doc)
    };

    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let (scope_kind, scope_owner_key) = store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            let resolved = resolve_studio_scope(
                conn,
                wire_scope_kind,
                scope_owner_key.as_deref(),
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            if resolved.0 != RegistryScopeKind::Global {
                let owner_str = resolved.1.as_str();
                let _ = check_daemon_guard_conn(conn, &cmd_clone, &[owner_str])?;
            }
            Ok(resolved)
        })?;
        let req = CreateRegistryDraftRequest {
            actor_id,
            command_id: cmd_clone.command_id,
            request_id: cmd_clone.request_id,
            authority_generation: cmd_clone.authority_generation,
            draft_id: Some(DraftId::from_uuid(cmd_clone.aggregate_id)),
            project_id: cmd_clone.project_id,
            scope_kind,
            scope_owner_key,
            entry_id,
            document,
        };
        let res = if kind == StudioEntryKind::Role {
            store.create_role_draft(req)?
        } else {
            store.create_skill_draft(req)?
        };
        Ok::<_, StoreError>((res.receipt, !res.replayed))
    })
    .await
    .map_err(|_| internal_ipc_error("Création de brouillon interrompue", Some(cmd.command_id)))?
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

pub(super) async fn cmd_save_studio_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    kind: StudioEntryKind,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    if cmd.aggregate_id.is_nil() {
        return Err(invalid_cmd(cmd.command_id, "aggregate_id DraftId requis"));
    }
    let draft_id = DraftId::from_uuid(cmd.aggregate_id);
    let save_input = decode_save_studio_payload(cmd, kind)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let artifacts_dir = store.config().artifacts_dir.clone();
        if let Some(replayed) = store.read_snapshot(|conn, _| {
            check_studio_draft_replay_conn(
                conn,
                &artifacts_dir,
                kind,
                &actor_id,
                &cmd_clone,
                &save_input,
                draft_id,
                allowed.as_ref(),
            )
        })? {
            return Ok::<_, StoreError>((replayed, false));
        }

        let existing = if kind == StudioEntryKind::Role {
            store.get_role_draft(draft_id)?.value
        } else {
            store.get_skill_draft(draft_id)?.value
        };
        store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[&existing.draft.scope_owner_key])?;
            enforce_registry_write_scope(
                conn,
                existing.draft.scope_kind,
                &existing.draft.scope_owner_key,
                cmd_clone.project_id,
                allowed.as_ref(),
            )
        })?;
        let updated_doc = apply_save_studio_merge(&existing.document, save_input);

        let req = SaveRegistryDraftRequest {
            actor_id,
            command_id: cmd_clone.command_id,
            request_id: cmd_clone.request_id,
            authority_generation: cmd_clone.authority_generation,
            project_id: cmd_clone.project_id,
            draft_id,
            expected_revision: cmd_clone.expected_revision,
            document: updated_doc,
        };
        let res = if kind == StudioEntryKind::Role {
            store.save_role_draft(req)?
        } else {
            store.save_skill_draft(req)?
        };
        Ok::<_, StoreError>((res.receipt, !res.replayed))
    })
    .await
    .map_err(|_| internal_ipc_error("Sauvegarde du brouillon interrompue", Some(cmd.command_id)))?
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

#[derive(Clone)]
pub(super) enum SaveStudioInput {
    Role(SaveRoleDraftPayload),
    Skill(SaveSkillDraftPayload),
}

fn decode_save_studio_payload(
    cmd: &CommandEnvelope,
    kind: StudioEntryKind,
) -> Result<SaveStudioInput, IpcError> {
    if kind == StudioEntryKind::Role {
        Ok(SaveStudioInput::Role(decode_command_payload(
            cmd,
            "Payload SaveRoleDraft invalide ou champs inconnus",
        )?))
    } else {
        Ok(SaveStudioInput::Skill(decode_command_payload(
            cmd,
            "Payload SaveSkillDraft invalide ou champs inconnus",
        )?))
    }
}

pub(super) fn apply_save_studio_merge(
    existing: &RegistryBundleDocument,
    input: SaveStudioInput,
) -> RegistryBundleDocument {
    match input {
        SaveStudioInput::Role(rp) => merge_role_bundle_document(
            existing,
            rp.role_id.as_deref(),
            rp.content.as_deref(),
            rp.skills,
        ),
        SaveStudioInput::Skill(sp) => merge_skill_bundle_document(
            existing,
            sp.skill_id.as_deref(),
            sp.content.as_deref(),
            sp.contract_ref.as_deref(),
        ),
    }
}

pub(super) async fn cmd_validate_studio_draft(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    kind: StudioEntryKind,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let (draft_opt, artifact_opt) = if kind == StudioEntryKind::Role {
        let p: ValidateRolePayload =
            decode_command_payload(cmd, "Payload ValidateRole invalide ou champs inconnus")?;
        (p.draft_id, p.artifact_id)
    } else {
        let p: ValidateSkillPayload =
            decode_command_payload(cmd, "Payload ValidateSkill invalide ou champs inconnus")?;
        (p.draft_id, p.artifact_id)
    };
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let allowed_draft = allowed.clone();
        let draft_id = store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            resolve_draft_id_conn(
                conn,
                kind,
                draft_opt.as_deref(),
                cmd_clone.aggregate_id,
                artifact_opt.as_deref(),
                cmd_clone.project_id,
                allowed_draft.as_ref(),
            )
        })?;
        let draft_detail = if kind == StudioEntryKind::Role {
            store.get_role_draft(draft_id)?
        } else {
            store.get_skill_draft(draft_id)?
        };
        store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(
                conn,
                &cmd_clone,
                &[&draft_detail.value.draft.scope_owner_key],
            )?;
            enforce_registry_write_scope(
                conn,
                draft_detail.value.draft.scope_kind,
                &draft_detail.value.draft.scope_owner_key,
                cmd_clone.project_id,
                allowed.as_ref(),
            )
        })?;
        let req = ValidateRegistryDraftRequest {
            actor_id,
            command_id: cmd_clone.command_id,
            request_id: cmd_clone.request_id,
            authority_generation: cmd_clone.authority_generation,
            project_id: cmd_clone.project_id,
            draft_id,
            expected_revision: cmd_clone.expected_revision,
        };
        let res = if kind == StudioEntryKind::Role {
            store.validate_role(req)?
        } else {
            store.validate_skill(req)?
        };
        Ok::<_, StoreError>((res.receipt, !res.replayed))
    })
    .await
    .map_err(|_| internal_ipc_error("Validation de brouillon interrompue", Some(cmd.command_id)))?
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

pub(super) async fn cmd_request_skill_evaluation(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let payload: RequestSkillEvaluationPayload = decode_command_payload(
        cmd,
        "Payload RequestSkillEvaluation invalide ou champs inconnus",
    )?;
    if payload.corpus_ref.trim().is_empty()
        || !matches!(payload.mode.as_str(), "replay" | "supervised")
    {
        return Err(invalid_cmd(
            cmd.command_id,
            "RequestSkillEvaluation exige corpus_ref non vide et mode replay|supervised",
        ));
    }
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let (draft_id, reg_ver_id) = store.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            resolve_evaluation_target_conn(conn, &payload, &cmd_clone, allowed.as_ref())
        })?;

        let req = RequestSkillEvaluationRequest {
            actor_id,
            command_id: cmd_clone.command_id,
            request_id: cmd_clone.request_id,
            authority_generation: cmd_clone.authority_generation,
            project_id: cmd_clone.project_id,
            draft_id,
            registry_version_id: reg_ver_id,
            required_checks: vec![
                String::from("structural"),
                String::from("fixtures"),
                String::from("business_metrics"),
            ],
            judge_policy: format!("skill_evaluation_{}", payload.mode),
            fixtures: json!({
                "corpus_ref": payload.corpus_ref,
                "seed": payload.seed,
                "content_digest": payload.content_digest.as_prefixed_str(),
                "budget_micros": payload.budget_micros,
            }),
            business_metrics: json!({}),
            judgment: json!({
                "status": "requested",
                "mode": payload.mode,
            }),
            result: String::from("requested"),
        };
        let res = store.request_skill_evaluation(req)?;
        Ok::<_, StoreError>((res.receipt, !res.replayed))
    })
    .await
    .map_err(|_| {
        internal_ipc_error(
            "Demande d'évaluation de skill interrompue",
            Some(cmd.command_id),
        )
    })?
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

fn resolve_evaluation_target_conn(
    conn: &Connection,
    payload: &RequestSkillEvaluationPayload,
    cmd: &CommandEnvelope,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(Option<DraftId>, Option<String>), StoreError> {
    if let Some(ref d_raw) = payload.draft_id {
        let d: DraftId = d_raw.parse()?;
        let detail = read_draft_scope_conn(conn, StudioEntryKind::Skill, d)?;
        let _ = check_daemon_guard_conn(conn, cmd, &[&detail.1])?;
        enforce_registry_write_scope(conn, detail.0, &detail.1, cmd.project_id, allowed)?;
        return Ok((Some(d), None));
    }
    if let Some(vid) = payload.registry_version_id {
        let rec = resolve_version_by_uuid_conn(conn, StudioEntryKind::Skill, vid)?;
        let _ = check_daemon_guard_conn(conn, cmd, &[&rec.scope_owner_key])?;
        enforce_registry_write_scope(
            conn,
            rec.scope_kind,
            &rec.scope_owner_key,
            cmd.project_id,
            allowed,
        )?;
        return Ok((None, Some(rec.registry_version_id)));
    }
    if !cmd.aggregate_id.is_nil() {
        let d = DraftId::from_uuid(cmd.aggregate_id);
        let detail = read_draft_scope_conn(conn, StudioEntryKind::Skill, d)?;
        let _ = check_daemon_guard_conn(conn, cmd, &[&detail.1])?;
        enforce_registry_write_scope(conn, detail.0, &detail.1, cmd.project_id, allowed)?;
        return Ok((Some(d), None));
    }
    Err(StoreError::InvalidArgument {
        reason: None,
        message: String::from("draft_id ou registry_version_id requis"),
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "Publication atomique de version rôle/skill en une seule transaction writer avec CAS, révision stricte et outbox"
)]
pub(super) async fn cmd_publish_studio_version(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    kind: StudioEntryKind,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let (draft_opt, artifact_opt, ver_opt, digest_opt, eval_opt, disc_opt) =
        if kind == StudioEntryKind::Role {
            let p: PublishRoleVersionPayload = decode_command_payload(
                cmd,
                "Payload PublishRoleVersion invalide ou champs inconnus",
            )?;
            (
                p.draft_id,
                p.artifact_id,
                p.version,
                p.content_digest,
                p.evaluation_report_id,
                p.discovery_receipt_id,
            )
        } else {
            let p: PublishSkillVersionPayload = decode_command_payload(
                cmd,
                "Payload PublishSkillVersion invalide ou champs inconnus",
            )?;
            (
                p.draft_id,
                p.artifact_id,
                p.version,
                p.content_digest,
                p.evaluation_report_id,
                p.discovery_receipt_id,
            )
        };

    let requested_version = if let Some(ref v_raw) = ver_opt {
        let v = v_raw
            .trim()
            .trim_start_matches('v')
            .parse::<u64>()
            .map_err(|_| invalid_cmd(cmd.command_id, "version de publication invalide"))?;
        if v == 0 {
            return Err(invalid_cmd(
                cmd.command_id,
                "version publiée doit valoir >= 1",
            ));
        }
        Some(v)
    } else {
        None
    };

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let client_kind = session.client_kind;
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        // Precheck lecture seule : replay, scope, révision stricte, et calcul exact du registry_version_id cible
        enum PrepOutcome {
            Replayed(CommandReceipt),
            Stage {
                draft_id: DraftId,
                registry_version_id: String,
                bundle_bytes: Vec<u8>,
                expected_hash: Sha256Digest,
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
                return Ok(PrepOutcome::Replayed(replay.receipt));
            }
            let draft_id = resolve_draft_id_conn(
                conn,
                kind,
                draft_opt.as_deref(),
                cmd_clone.aggregate_id,
                artifact_opt.as_deref(),
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            let draft = read_studio_draft_row_conn(conn, kind, draft_id)?;
            enforce_registry_write_scope(
                conn,
                draft.scope_kind,
                &draft.scope_owner_key,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            if draft.revision != cmd_clone.expected_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: draft.revision,
                    expected_revision: cmd_clone.expected_revision,
                    command_id: Some(cmd_clone.command_id),
                });
            }
            if let Some(d_exp) = digest_opt
                && d_exp != draft.content_hash
            {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::PublicationConflict),
                    message: String::from(
                        "le content_hash du brouillon ne correspond pas au digest attendu",
                    ),
                });
            }
            let max_v: i64 = conn.query_row(
                "SELECT COALESCE(MAX(version), 0)
                   FROM registry_versions
                  WHERE entry_kind = ?1 AND scope_kind = ?2
                    AND scope_owner_key = ?3 AND entry_id = ?4",
                params![
                    kind.as_str(),
                    draft.scope_kind.as_str(),
                    draft.scope_owner_key,
                    draft.entry_id,
                ],
                |r| r.get(0),
            )?;
            let max_u64 = u64::try_from(max_v).unwrap_or(0);
            let next_ver = max_u64.saturating_add(1);
            if let Some(req_v) = requested_version
                && req_v != next_ver
            {
                return Err(StoreError::RevisionConflict {
                    current_revision: Revision::new(max_u64),
                    expected_revision: Revision::new(req_v.saturating_sub(1)),
                    command_id: Some(cmd_clone.command_id),
                });
            }
            let registry_version_id = format!(
                "{}:{}:{}:{}@{}",
                kind.as_str(),
                draft.scope_kind.as_str(),
                draft.scope_owner_key,
                draft.entry_id,
                next_ver
            );
            let bundle_bytes = read_verified_cas_bytes_conn(conn, &artifacts_dir, draft.content_hash)?;
            Ok(PrepOutcome::Stage {
                draft_id,
                registry_version_id,
                bundle_bytes,
                expected_hash: draft.content_hash,
            })
        })?;

        let (draft_id, reg_ver_id, staged, expected_hash) = match prep {
            PrepOutcome::Replayed(r) => return Ok::<_, StoreError>((r, false)),
            PrepOutcome::Stage {
                draft_id,
                registry_version_id,
                bundle_bytes,
                expected_hash,
            } => {
                let handle = stage_cas_handle(
                    &store,
                    &bundle_bytes,
                    "application/json",
                    "registry_version",
                    &registry_version_id,
                )?;
                (draft_id, registry_version_id, handle, expected_hash)
            }
        };

        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;
        let staged_tx = staged.clone();

        let tx_res = store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let daemon = check_daemon_guard_conn(tx, &cmd_clone, &[])?;
            if let Some(replay) = check_direct_replay_tx(
                tx,
                &actor_id,
                &cmd_clone,
                wire_digest,
                daemon.authority_generation,
            )? {
                return Ok((replay.receipt, false));
            }
            let draft = read_studio_draft_row_conn(tx, kind, draft_id)?;
            let _ = check_daemon_guard_conn(tx, &cmd_clone, &[&draft.scope_owner_key])?;
            enforce_registry_write_scope(
                tx,
                draft.scope_kind,
                &draft.scope_owner_key,
                cmd_clone.project_id,
                allowed.as_ref(),
            )?;
            if draft.revision != cmd_clone.expected_revision {
                return Err(StoreError::RevisionConflict {
                    current_revision: draft.revision,
                    expected_revision: cmd_clone.expected_revision,
                    command_id: Some(cmd_clone.command_id),
                });
            }
            if draft.content_hash != expected_hash || staged_tx.object_hash != draft.content_hash {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::PublicationConflict),
                    message: String::from(
                        "le content_hash du brouillon ne correspond pas au digest attendu",
                    ),
                });
            }

            let bytes = read_verified_cas_bytes_conn(tx, &artifacts_dir, draft.content_hash)?;
            let doc: RegistryBundleDocument = serde_json::from_slice(&bytes).map_err(|e| {
                StoreError::StorageCorrupt(format!("document registre corrompu : {e}"))
            })?;

            let discovery_receipt_id = match disc_opt {
                Some(id) => id,
                None => doc
                    .metadata
                    .get("discovery_receipt_id")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<DiscoveryReceiptId>().ok())
                    .ok_or_else(|| StoreError::ContractViolation {
                        reason: Some(ReasonCode::DiscoveryRequired),
                        message: String::from(
                            "discovery_receipt_id requis pour publier une version",
                        ),
                    })?,
            };
            let evaluation_report_id = match eval_opt.as_deref() {
                Some(raw) => {
                    Uuid::parse_str(raw.trim()).map_err(|_| StoreError::ContractViolation {
                        reason: Some(ReasonCode::ValidationMissing),
                        message: String::from("evaluation_report_id invalide"),
                    })?
                }
                None => draft.validation_report_id.ok_or_else(|| {
                    StoreError::ContractViolation {
                        reason: Some(ReasonCode::ValidationMissing),
                        message: String::from(
                            "validation préalable du brouillon requise avant publication",
                        ),
                    }
                })?,
            };

            let disc_gen_raw: Option<String> = tx
                .query_row(
                    "SELECT authority_generation FROM discovery_receipts WHERE discovery_receipt_id = ?1",
                    [discovery_receipt_id.to_string()],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(disc_gen_str) = disc_gen_raw else {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::DiscoveryRequired),
                    message: String::from("reçu de découverte F009 absent pour publication"),
                });
            };
            let disc_gen: AuthorityGeneration = disc_gen_str.parse()?;
            if disc_gen != daemon.authority_generation {
                return Err(StoreError::StaleAuthorityGeneration {
                    expected: daemon.authority_generation,
                    actual: disc_gen,
                    command_id: Some(cmd_clone.command_id),
                });
            }

            let eval_row: Option<(String, String)> = tx
                .query_row(
                    "SELECT subject_id, result FROM evaluation_reports WHERE evaluation_report_id = ?1",
                    [evaluation_report_id.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((eval_subject, eval_result)) = eval_row else {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ValidationMissing),
                    message: String::from("rapport d'évaluation absent"),
                });
            };
            if eval_subject != draft.draft_id.to_string()
                || eval_result != "passed"
                || draft.validation_report_id != Some(evaluation_report_id)
            {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ValidationMissing),
                    message: String::from(
                        "le rapport d'évaluation ne valide pas la révision courante du brouillon",
                    ),
                });
            }

            let current_max_ver: i64 = tx.query_row(
                "SELECT COALESCE(MAX(version), 0)
                   FROM registry_versions
                  WHERE entry_kind = ?1 AND scope_kind = ?2 AND scope_owner_key = ?3 AND entry_id = ?4",
                params![
                    kind.as_str(),
                    draft.scope_kind.as_str(),
                    draft.scope_owner_key,
                    draft.entry_id,
                ],
                |r| r.get(0),
            )?;
            let current_max_u64 = u64::try_from(current_max_ver).unwrap_or(0);
            let next_version = current_max_u64.saturating_add(1);
            if let Some(req_v) = requested_version
                && req_v != next_version
            {
                return Err(StoreError::RevisionConflict {
                    current_revision: Revision::new(current_max_u64),
                    expected_revision: Revision::new(req_v.saturating_sub(1)),
                    command_id: Some(cmd_clone.command_id),
                });
            }
            let effective_ver_id = format!(
                "{}:{}:{}:{}@{}",
                kind.as_str(),
                draft.scope_kind.as_str(),
                draft.scope_owner_key,
                draft.entry_id,
                next_version
            );
            if effective_ver_id != reg_ver_id {
                return Err(StoreError::RevisionConflict {
                    current_revision: Revision::new(current_max_u64),
                    expected_revision: Revision::new(current_max_u64),
                    command_id: Some(cmd_clone.command_id),
                });
            }

            for dep_id in &doc.dependencies {
                let dep_state: Option<String> = tx
                    .query_row(
                        "SELECT publication_state FROM registry_versions WHERE registry_version_id = ?1",
                        [dep_id.as_str()],
                        |r| r.get(0),
                    )
                    .optional()?;
                match dep_state.as_deref() {
                    Some("published" | "deprecated") => {}
                    Some("revoked") => {
                        return Err(StoreError::CapabilityDenied {
                            reason: ReasonCode::DefinitionRevoked,
                            message: String::from("dépendance de registre révoquée"),
                        });
                    }
                    _ => {
                        return Err(StoreError::ContractViolation {
                            reason: Some(ReasonCode::MissingDependency),
                            message: String::from("dépendance de registre introuvable"),
                        });
                    }
                }
            }

            if current_max_u64 > 0 {
                let prev_hash_opt: Option<String> = tx
                    .query_row(
                        "SELECT content_hash FROM registry_versions
                          WHERE entry_kind = ?1 AND scope_kind = ?2 AND scope_owner_key = ?3
                            AND entry_id = ?4 AND version <= ?5 AND publication_state != 'revoked'
                          ORDER BY version DESC
                          LIMIT 1",
                        params![
                            kind.as_str(),
                            draft.scope_kind.as_str(),
                            draft.scope_owner_key,
                            draft.entry_id,
                            current_max_ver,
                        ],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(prev_hash_str) = prev_hash_opt {
                    let prev_hash: Sha256Digest = prev_hash_str.parse()?;
                    let prev_bytes = read_verified_cas_bytes_conn(tx, &artifacts_dir, prev_hash)?;
                    let prev_doc: RegistryBundleDocument = serde_json::from_slice(&prev_bytes)
                        .map_err(|e| {
                            StoreError::StorageCorrupt(format!("bundle précédent corrompu : {e}"))
                        })?;
                    let prev_perms: BTreeSet<&str> =
                        prev_doc.permissions.iter().map(String::as_str).collect();
                    for perm in &doc.permissions {
                        if !prev_perms.contains(perm.as_str()) {
                            return Err(StoreError::CapabilityDenied {
                                reason: ReasonCode::PermissionExpansionDenied,
                                message: String::from(
                                    "la publication tente d'élargir les permissions sans mandat",
                                ),
                            });
                        }
                    }
                }
            }

            ensure_active_user_principal_tx(tx, client_kind, &actor_ref, &actor_id, now)?;

            let published_hash = tx_publish_cas_handle(
                tx,
                id_gen.as_ref(),
                now,
                daemon.authority_generation,
                &staged_tx,
                "registry_version",
                &effective_ver_id,
                "content_hash",
            )?;
            let agg_uuid = deterministic_version_uuid(&effective_ver_id);
            let receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
            let event_type = if kind == StudioEntryKind::Role {
                "RoleVersionPublished"
            } else {
                "SkillVersionPublished"
            };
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
                    aggregate_type: "registry_version",
                    aggregate_id: &agg_uuid.to_string(),
                    aggregate_revision: Revision::new(1),
                    event_ordinal: 0,
                    event_type,
                    project_id: cmd_clone.project_id,
                    sensitivity: "project",
                    payload: &json!({
                        "registry_version_id": effective_ver_id,
                        "entry_kind": kind.as_str(),
                        "version": next_version,
                        "content_hash": published_hash.as_prefixed_str(),
                        "discovery_receipt_id": discovery_receipt_id,
                        "evaluation_report_id": evaluation_report_id,
                    }),
                    outbox_destinations: &["clients"],
                },
            )?;

            tx.execute(
                "INSERT INTO registry_versions(
                    registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id,
                    version, schema_version, content_hash, publication_state, author_principal_id,
                    discovery_receipt_id, evaluation_report_id, published_at_ms
                 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, 'published', ?8, ?9, ?10, ?11)",
                params![
                    effective_ver_id,
                    kind.as_str(),
                    draft.scope_kind.as_str(),
                    draft.scope_owner_key,
                    draft.entry_id,
                    i64::try_from(next_version).unwrap_or(i64::MAX),
                    published_hash.as_prefixed_str(),
                    actor_ref,
                    discovery_receipt_id.to_string(),
                    evaluation_report_id.to_string(),
                    now.as_i64(),
                ],
            )?;

            let alias_id = format!(
                "alias:{}:{}:{}:{}:latest",
                kind.as_str(),
                draft.scope_kind.as_str(),
                draft.scope_owner_key,
                draft.entry_id
            );
            tx.execute(
                "INSERT INTO registry_aliases(
                    alias_id, entry_kind, scope_kind, scope_owner_key, entry_id,
                    target_kind, target_id, revision
                 ) VALUES(?1, ?2, ?3, ?4, ?5, 'version', ?6, 1)
                 ON CONFLICT(alias_id) DO UPDATE SET
                    target_kind = 'version',
                    target_id = excluded.target_id,
                    revision = registry_aliases.revision + 1",
                params![
                    alias_id,
                    kind.as_str(),
                    draft.scope_kind.as_str(),
                    draft.scope_owner_key,
                    draft.entry_id,
                    effective_ver_id,
                ],
            )?;
            tx.execute(
                "UPDATE registry_entries SET revision = revision + 1
                  WHERE entry_kind = ?1 AND scope_kind = ?2 AND scope_owner_key = ?3 AND entry_id = ?4",
                params![
                    kind.as_str(),
                    draft.scope_kind.as_str(),
                    draft.scope_owner_key,
                    draft.entry_id,
                ],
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
                agg_uuid,
                Revision::new(1),
                ReceiptState::Completed,
                Some(seq),
                Some(seq),
                Some(format!("registry-version:{effective_ver_id}")),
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
    .map_err(|_| internal_ipc_error("Publication de version interrompue", Some(cmd.command_id)))?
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

pub(super) async fn cmd_change_studio_state(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    kind: StudioEntryKind,
    deprecate: bool,
) -> Result<CommandReceipt, IpcError> {
    preflight_command_guard(&state.store, cmd).await?;
    let (ver_uuid_opt, artifact_opt, ver_str_opt, reason_opt) =
        decode_state_change_payload(cmd, kind, deprecate)?;
    let reason = reason_opt.unwrap_or_default();
    if reason.trim().is_empty() {
        return Err(invalid_cmd(
            cmd.command_id,
            "reason non vide obligatoire pour déprécier ou révoquer une version",
        ));
    }

    let ver_u64 = ver_str_opt
        .as_deref()
        .map(|raw| {
            let trimmed = raw.trim().trim_start_matches('v');
            let parsed = trimmed
                .parse::<u64>()
                .map_err(|_| invalid_cmd(cmd.command_id, "numéro de version exact invalide"))?;
            if parsed == 0 {
                return Err(invalid_cmd(
                    cmd.command_id,
                    "le numéro de version doit être >= 1",
                ));
            }
            Ok(parsed)
        })
        .transpose()?;

    let wire_digest = compute_wire_digest(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let actor_ref = session.actor_ref.clone();
    let client_kind = session.client_kind;
    let allowed = session.allowed_projects.clone();
    let cmd_clone = cmd.clone();
    let target_state = if deprecate {
        PublicationState::Deprecated
    } else {
        PublicationState::Revoked
    };
    let event_type = match (kind, deprecate) {
        (StudioEntryKind::Role, true) => "RoleVersionDeprecated",
        (StudioEntryKind::Role, false) => "RoleVersionRevoked",
        (StudioEntryKind::Skill, true) => "SkillVersionDeprecated",
        (StudioEntryKind::Skill, false) => "SkillVersionRevoked",
    };

    let (receipt, newly_committed) = tokio::task::spawn_blocking(move || {
        let id_gen = Arc::clone(&store.config().id_generator);
        let consumer_ver = store.config().consumer_version.clone();
        let retention_days = store.config().default_receipt_retention_days;
        let ver_uuid = ver_uuid_opt.or_else(|| {
            (!cmd_clone.aggregate_id.is_nil())
                .then(|| RegistryVersionId::from_uuid(cmd_clone.aggregate_id))
        });

        store.execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            change_studio_state_tx(
                tx,
                id_gen.as_ref(),
                &consumer_ver,
                retention_days,
                now,
                client_kind,
                &actor_ref,
                &actor_id,
                &cmd_clone,
                wire_digest,
                kind,
                target_state,
                event_type,
                ver_uuid,
                artifact_opt.as_deref(),
                ver_u64,
                &reason,
                allowed.as_ref(),
            )
        })
    })
    .await
    .map_err(|_| {
        internal_ipc_error(
            "Transition d'état de version interrompue",
            Some(cmd.command_id),
        )
    })?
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

fn validate_studio_state_transition(
    current: PublicationState,
    target: PublicationState,
) -> Result<(), StoreError> {
    match (current, target) {
        (PublicationState::Revoked, PublicationState::Deprecated) => {
            Err(StoreError::CapabilityDenied {
                reason: ReasonCode::DefinitionRevoked,
                message: String::from("version déjà révoquée : dépréciation interdite"),
            })
        }
        (PublicationState::Revoked, PublicationState::Revoked) => {
            Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::TerminalImmutable),
                message: String::from("version déjà révoquée"),
            })
        }
        (PublicationState::Deprecated, PublicationState::Deprecated) => {
            Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: String::from("version déjà dépréciée"),
            })
        }
        _ => Ok(()),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Transaction atomique Deprecate/Revoke avec résolution, révision stricte et reçu"
)]
fn change_studio_state_tx(
    tx: &Transaction<'_>,
    id_gen: &dyn unleash_domain::IdGeneratorPort,
    consumer_ver: &str,
    retention_days: u32,
    now: TimestampMs,
    client_kind: ClientKind,
    actor_ref: &str,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
    kind: StudioEntryKind,
    target_state: PublicationState,
    event_type: &str,
    ver_uuid: Option<RegistryVersionId>,
    artifact_id: Option<&str>,
    version: Option<u64>,
    reason: &str,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(CommandReceipt, bool), StoreError> {
    let daemon = check_daemon_guard_conn(tx, cmd, &[])?;
    if let Some(replay) =
        check_direct_replay_tx(tx, actor_id, cmd, wire_digest, daemon.authority_generation)?
    {
        return Ok((replay.receipt, false));
    }
    let resolved_id = resolve_registry_version_string_conn(
        tx,
        kind,
        ver_uuid,
        artifact_id,
        version,
        cmd.project_id,
        allowed,
    )?;
    let current = resolve_version_by_ref_conn(tx, Some(kind), &resolved_id)?;
    let _ = check_daemon_guard_conn(tx, cmd, &[&current.scope_owner_key])?;
    enforce_registry_write_scope(
        tx,
        current.scope_kind,
        &current.scope_owner_key,
        cmd.project_id,
        allowed,
    )?;
    validate_studio_state_transition(current.publication_state, target_state)?;

    let agg_uuid = deterministic_version_uuid(&resolved_id);
    let current_agg_rev_i64: i64 = tx.query_row(
        "SELECT COALESCE(MAX(aggregate_revision), 1)
           FROM events
          WHERE aggregate_type = 'registry_version' AND aggregate_id = ?1",
        [agg_uuid.to_string()],
        |r| r.get(0),
    )?;
    let current_agg_rev = Revision::new(u64::try_from(current_agg_rev_i64).unwrap_or(1));
    if current_agg_rev != cmd.expected_revision {
        return Err(StoreError::RevisionConflict {
            current_revision: current_agg_rev,
            expected_revision: cmd.expected_revision,
            command_id: Some(cmd.command_id),
        });
    }

    ensure_active_user_principal_tx(tx, client_kind, actor_ref, actor_id, now)?;

    let next_rev = current_agg_rev.next();
    tx.execute(
        "UPDATE registry_versions
            SET publication_state = ?1
          WHERE registry_version_id = ?2",
        params![target_state.as_str(), resolved_id],
    )?;

    let receipt_id = ReceiptId::from_uuid(id_gen.new_uuid());
    let seq = insert_direct_event_and_outbox_tx(
        tx,
        &daemon,
        consumer_ver,
        now,
        id_gen.new_uuid(),
        actor_ref,
        actor_id,
        cmd,
        receipt_id,
        DirectEventParams {
            aggregate_type: "registry_version",
            aggregate_id: &agg_uuid.to_string(),
            aggregate_revision: next_rev,
            event_ordinal: 0,
            event_type,
            project_id: cmd.project_id,
            sensitivity: "project",
            payload: &json!({
                "registry_version_id": resolved_id,
                "entry_kind": kind.as_str(),
                "publication_state": target_state.as_str(),
                "reason": reason,
            }),
            outbox_destinations: &["clients"],
        },
    )?;
    let receipt = insert_direct_receipt_last_tx(
        tx,
        &daemon,
        retention_days,
        now,
        actor_id,
        cmd,
        receipt_id,
        wire_digest,
        agg_uuid,
        next_rev,
        ReceiptState::Completed,
        Some(seq),
        Some(seq),
        Some(format!("registry-version:{resolved_id}")),
    )?;
    Ok((receipt, true))
}

type StateChangeTuple = (
    Option<RegistryVersionId>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn decode_state_change_payload(
    cmd: &CommandEnvelope,
    kind: StudioEntryKind,
    deprecate: bool,
) -> Result<StateChangeTuple, IpcError> {
    match (kind, deprecate) {
        (StudioEntryKind::Role, true) => {
            let p: DeprecateRoleVersionPayload = decode_command_payload(
                cmd,
                "Payload DeprecateRoleVersion invalide ou champs inconnus",
            )?;
            Ok((p.registry_version_id, p.artifact_id, p.version, p.reason))
        }
        (StudioEntryKind::Role, false) => {
            let p: RevokeRoleVersionPayload = decode_command_payload(
                cmd,
                "Payload RevokeRoleVersion invalide ou champs inconnus",
            )?;
            Ok((p.registry_version_id, p.artifact_id, p.version, p.reason))
        }
        (StudioEntryKind::Skill, true) => {
            let p: DeprecateSkillVersionPayload = decode_command_payload(
                cmd,
                "Payload DeprecateSkillVersion invalide ou champs inconnus",
            )?;
            Ok((p.registry_version_id, p.artifact_id, p.version, p.reason))
        }
        (StudioEntryKind::Skill, false) => {
            let p: RevokeSkillVersionPayload = decode_command_payload(
                cmd,
                "Payload RevokeSkillVersion invalide ou champs inconnus",
            )?;
            Ok((p.registry_version_id, p.artifact_id, p.version, p.reason))
        }
    }
}
