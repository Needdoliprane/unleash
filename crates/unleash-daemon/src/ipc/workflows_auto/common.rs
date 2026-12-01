// SPDX-License-Identifier: Apache-2.0
//! Utilitaires communs aux handlers IPC workflows, simulations et automatisations (`F005`/`F006`/`F019`).

use std::collections::HashSet;
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use unleash_domain::{
    ActorId, AuthorityGeneration, CommandId, ModelPolicy, ProjectId, Revision, Sequence,
    Sha256Digest, StreamId,
};
use unleash_harness::values::Identifier;
use unleash_protocol::dto::ScopeKind;
use unleash_protocol::dto::workflows_auto::AutomationMode;
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, ErrorCode, EventCursor, IpcError, MAX_WORKFLOW_DRAFT_BYTES,
    ReasonCode, RetryClass, compute_command_digest_v2,
};
use unleash_store::automations::{AutomationMode as StoreAutomationMode, AutomationModelPolicy};
use unleash_store::objects::PublishedObjectReference;
use unleash_store::{
    PrepareObjectRequest, PublishObjectReferenceRequest, StoreError, UnleashStore,
};
use uuid::Uuid;

use super::{DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE};
use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use crate::ipc::{
    DaemonRuntimeState, internal_ipc_error, invalid_projection, publish_command_events,
};

pub(super) const MAX_TEXT_REF_BYTES: usize = 4096;
pub(super) const MAX_REASON_BYTES: usize = 16_384;
pub(super) const MAX_ORACLES_COUNT: usize = 64;
pub(super) const MAX_EVIDENCE_IDS_COUNT: usize = 256;

const WIRE_OWNER_KIND: &str = "command_wire_digest";
const WIRE_SOURCE_FIELD: &str = "envelope_v2";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CommandWireRecord {
    pub(super) wire_digest: String,
    pub(super) cmd_aggregate_id: Uuid,
    pub(super) project_id: Option<ProjectId>,
}

pub(super) struct ReplayCheckSpec<'a> {
    pub(super) expected_result_ref: Option<&'a str>,
    pub(super) expected_receipt_aggregate_id: Option<Uuid>,
}

pub(super) struct StoredReplayRecord {
    pub(super) receipt: CommandReceipt,
    pub(super) command_type: String,
    pub(super) authority_generation: String,
    pub(super) response_state: String,
    pub(super) event_project_id: Option<ProjectId>,
    pub(super) wire_record: Option<CommandWireRecord>,
}

pub(super) struct StagedCasGuard {
    pub(super) hash: Sha256Digest,
    pub(super) new_ref: Option<PublishedObjectReference>,
    pub(super) read_pin_id: Option<String>,
}

pub(super) fn invalid_cmd_err(cmd_id: CommandId, message: impl Into<String>) -> IpcError {
    IpcError::new(
        ErrorCode::InvalidArgument,
        None,
        message.into(),
        RetryClass::Never,
    )
    .with_command_id(cmd_id)
}

pub(super) fn reason_cmd_err(
    cmd_id: CommandId,
    reason: ReasonCode,
    message: impl Into<String>,
) -> IpcError {
    IpcError::from_reason(reason, message.into()).with_command_id(cmd_id)
}

pub(super) fn hidden_resource_ipc(cmd_id: Option<CommandId>) -> IpcError {
    let err = StoreError::NotFound("Ressource introuvable ou masquée".to_owned()).to_ipc_error();
    if let Some(cid) = cmd_id {
        err.with_command_id(cid)
    } else {
        err
    }
}

pub(super) fn hidden_resource_store() -> StoreError {
    StoreError::NotFound("Ressource introuvable ou masquée".to_owned())
}

pub(super) fn session_allows_project(
    session: &AuthenticatedSession,
    project_id: ProjectId,
) -> bool {
    session
        .allowed_projects
        .as_ref()
        .is_none_or(|allowed| allowed.contains(&project_id))
}

pub(super) fn ensure_project_allowed(
    session: &AuthenticatedSession,
    project_id: ProjectId,
    cmd_id: Option<CommandId>,
) -> Result<(), IpcError> {
    if !session_allows_project(session, project_id) {
        let err = IpcError::from_reason(
            ReasonCode::AccessDenied,
            "Ressource hors du périmètre projet autorisé",
        );
        return Err(if let Some(cid) = cmd_id {
            err.with_command_id(cid)
        } else {
            err
        });
    }
    Ok(())
}

pub(super) fn validate_query_envelope_project(
    session: &AuthenticatedSession,
    envelope_project: Option<ProjectId>,
) -> Result<(), IpcError> {
    if let Some(req_pid) = envelope_project {
        if req_pid.as_uuid().is_nil() {
            return Err(invalid_projection());
        }
        ensure_project_allowed(session, req_pid, None)?;
    }
    Ok(())
}

pub(super) fn check_query_resource_scope(
    session: &AuthenticatedSession,
    envelope_project: Option<ProjectId>,
    owner_project: Option<ProjectId>,
) -> Result<(), IpcError> {
    validate_query_envelope_project(session, envelope_project)?;
    match (owner_project, envelope_project) {
        (Some(owner), Some(req_pid)) => {
            if !session_allows_project(session, owner) || req_pid != owner {
                return Err(hidden_resource_ipc(None));
            }
            Ok(())
        }
        (Some(owner), None) => {
            if !session_allows_project(session, owner) {
                return Err(hidden_resource_ipc(None));
            }
            Ok(())
        }
        (None, Some(_)) => Err(hidden_resource_ipc(None)),
        (None, None) => Ok(()),
    }
}

pub(super) fn ensure_command_scope(
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    owner_project: Option<ProjectId>,
) -> Result<ProjectId, IpcError> {
    if let Some(req_pid) = cmd.project_id {
        if req_pid.as_uuid().is_nil() {
            return Err(invalid_cmd_err(cmd.command_id, "project_id nul interdit"));
        }
        ensure_project_allowed(session, req_pid, Some(cmd.command_id))?;
    }
    match (owner_project, cmd.project_id) {
        (Some(owner), Some(req_pid)) => {
            if !session_allows_project(session, owner) {
                return Err(hidden_resource_ipc(Some(cmd.command_id)));
            }
            if owner != req_pid {
                return Err(reason_cmd_err(
                    cmd.command_id,
                    ReasonCode::AccessDenied,
                    "Ressource rattachée à un autre projet que project_id",
                ));
            }
            Ok(owner)
        }
        (Some(owner), None) => {
            if !session_allows_project(session, owner) {
                return Err(hidden_resource_ipc(Some(cmd.command_id)));
            }
            Ok(owner)
        }
        (None, Some(req_pid)) => Ok(req_pid),
        (None, None) => Err(invalid_cmd_err(
            cmd.command_id,
            "La commande requiert project_id",
        )),
    }
}

pub(super) async fn check_authority(
    store: &Arc<UnleashStore>,
    cmd: &CommandEnvelope,
) -> Result<AuthorityGeneration, IpcError> {
    let cid = cmd.command_id;
    let req_auth = cmd.authority_generation;
    let store_ref = Arc::clone(store);
    tokio::task::spawn_blocking(move || -> Result<AuthorityGeneration, StoreError> {
        let daemon = store_ref.daemon_state()?;
        if req_auth != daemon.authority_generation {
            return Err(StoreError::StaleAuthorityGeneration {
                expected: daemon.authority_generation,
                actual: req_auth,
                command_id: Some(cid),
            });
        }
        Ok(daemon.authority_generation)
    })
    .await
    .map_err(|_| internal_ipc_error("Vérification d'autorité interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

pub(super) fn wire_digest_and_hex(
    cmd: &CommandEnvelope,
) -> Result<(Sha256Digest, String), IpcError> {
    let wire_digest = compute_command_digest_v2(cmd).map_err(|_| {
        invalid_cmd_err(
            cmd.command_id,
            "Canonisation du payload commande impossible",
        )
    })?;
    let combined = format!("{}:{}", cmd.command_id, wire_digest.as_prefixed_str());
    let record_hex = Sha256Digest::from_bytes(combined.as_bytes()).hex();
    Ok((wire_digest, record_hex))
}

pub(super) fn deterministic_uuid(tag: &str, seed: &str) -> Uuid {
    let digest = Sha256Digest::from_bytes(format!("{tag}:{seed}").as_bytes());
    let raw = digest.as_raw_bytes();
    let mut bytes = [0u8; 16];
    if let Some(prefix) = raw.get(..16) {
        bytes.copy_from_slice(prefix);
    }
    Uuid::from_bytes(bytes)
}

pub(super) fn read_watermark_conn(
    conn: &Connection,
    stream_id: StreamId,
) -> Result<EventCursor, StoreError> {
    let max_seq_i64: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
            [stream_id.to_string()],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)?;
    Ok(EventCursor::new(
        stream_id,
        Sequence::new(u64::try_from(max_seq_i64).unwrap_or(0)),
    ))
}

fn read_wire_record_conn(
    store: &UnleashStore,
    conn: &Connection,
    actor_id: &ActorId,
    command_id: CommandId,
) -> Result<Option<CommandWireRecord>, StoreError> {
    let owner_id = format!("{}:{command_id}", actor_id.as_str());
    let hash_opt: Option<String> = conn
        .query_row(
            "SELECT r.object_hash
             FROM object_references r
             JOIN object_records o ON o.object_hash = r.object_hash
             WHERE r.owner_kind = ?1 AND r.owner_id = ?2 AND r.source_field = ?3
               AND r.state = 'live' AND o.state = 'live'
             ORDER BY r.rowid DESC
             LIMIT 1",
            params![WIRE_OWNER_KIND, owner_id, WIRE_SOURCE_FIELD],
            |r| r.get(0),
        )
        .optional()?;
    let Some(hash_str) = hash_opt else {
        return Ok(None);
    };
    let digest: Sha256Digest = hash_str.parse()?;
    let bytes = store.read_verified_object_bytes(digest)?;
    let rec: CommandWireRecord = serde_json::from_slice(&bytes)?;
    Ok(Some(rec))
}

pub(super) fn inspect_stored_receipt(
    store: &UnleashStore,
    actor_id: &ActorId,
    command_id: CommandId,
) -> Result<Option<StoredReplayRecord>, StoreError> {
    let actor_str = actor_id.as_str().to_owned();
    let cmd_str = command_id.to_string();
    store.read_snapshot(move |conn, _| {
        let row: Option<(String, String, String, String, Option<String>)> = conn
            .query_row(
                "SELECT receipt_id, authority_generation, command_type, response_state, response_json
                 FROM command_receipts
                 WHERE actor_id = ?1 AND command_id = ?2",
                params![actor_str, cmd_str],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((
            receipt_id_str,
            authority_generation,
            command_type,
            response_state,
            response_json,
        )) = row
        else {
            return Ok(None);
        };
        if response_state == "tombstone" {
            return Err(StoreError::IdempotencyWindowExpired {
                command_id,
                receipt_id: receipt_id_str.parse()?,
            });
        }
        let receipt_raw = response_json.ok_or_else(|| {
            StoreError::InvariantViolation("reçu full sans response_json".to_owned())
        })?;
        let receipt: CommandReceipt = serde_json::from_str(&receipt_raw)?;
        let event_proj: Option<Option<String>> = conn
            .query_row(
                "SELECT project_id
                 FROM events
                 WHERE causation_receipt_id = ?1
                 ORDER BY sequence ASC
                 LIMIT 1",
                [receipt_id_str],
                |r| r.get(0),
            )
            .optional()?;
        let event_project_id = match event_proj {
            Some(Some(proj_s)) => Some(proj_s.parse()?),
            _ => None,
        };
        let wire_record = read_wire_record_conn(store, conn, actor_id, command_id)?;
        Ok(Some(StoredReplayRecord {
            receipt,
            command_type,
            authority_generation,
            response_state,
            event_project_id,
            wire_record,
        }))
    })
}

pub(super) async fn check_replay_by_wire(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    expected_authority: AuthorityGeneration,
    spec: ReplayCheckSpec<'_>,
) -> Result<Option<CommandReceipt>, IpcError> {
    let (wire_digest, _) = wire_digest_and_hex(cmd)?;
    let store = Arc::clone(&state.store);
    let actor_id = session.actor_id.clone();
    let command_id = cmd.command_id;
    let stored =
        tokio::task::spawn_blocking(move || inspect_stored_receipt(&store, &actor_id, command_id))
            .await
            .map_err(|_| internal_ipc_error("Lecture du reçu interrompue", Some(command_id)))?
            .map_err(|e| store_error_to_ipc_error(&e, Some(command_id)))?;

    let Some(rec) = stored else {
        return Ok(None);
    };
    if rec.response_state != "full"
        || rec.authority_generation != expected_authority.to_string()
        || rec.command_type != cmd.command_type
    {
        return Err(StoreError::IdempotencyConflict { command_id }.to_ipc_error());
    }
    if let Some(proj) = rec.event_project_id {
        ensure_project_allowed(session, proj, Some(command_id))?;
    }
    if let Some(req_proj) = cmd.project_id
        && rec.event_project_id.is_some_and(|p| p != req_proj)
    {
        return Err(StoreError::IdempotencyConflict { command_id }.to_ipc_error());
    }
    if let Some(expected_ref) = spec.expected_result_ref
        && rec.receipt.result_ref.as_deref() != Some(expected_ref)
    {
        return Err(StoreError::IdempotencyConflict { command_id }.to_ipc_error());
    }
    if let Some(expected_agg) = spec.expected_receipt_aggregate_id
        && rec.receipt.aggregate_id != expected_agg
    {
        return Err(StoreError::IdempotencyConflict { command_id }.to_ipc_error());
    }
    if let Some(ref wire) = rec.wire_record
        && (wire.wire_digest != wire_digest.as_prefixed_str()
            || wire.cmd_aggregate_id != cmd.aggregate_id)
    {
        return Err(StoreError::IdempotencyConflict { command_id }.to_ipc_error());
    }
    publish_command_events(state, &rec.receipt, 1, false, false).await;
    Ok(Some(rec.receipt))
}

pub(super) fn persist_wire_record_blocking(
    store: &UnleashStore,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
    owner_project: Option<ProjectId>,
) -> Result<(), StoreError> {
    let rec = CommandWireRecord {
        wire_digest: wire_digest.as_prefixed_str(),
        cmd_aggregate_id: cmd.aggregate_id,
        project_id: owner_project,
    };
    let bytes = serde_json::to_vec(&rec)?;
    let owner_id = format!("{}:{}", actor_id.as_str(), cmd.command_id);
    let guard = stage_cas_bytes_safe(
        store,
        &bytes,
        "application/json",
        WIRE_OWNER_KIND,
        &owner_id,
        WIRE_SOURCE_FIELD,
    )?;
    finalize_cas_guards_on_success(store, vec![guard]);
    Ok(())
}

pub(super) fn stage_cas_bytes_safe(
    store: &UnleashStore,
    bytes: &[u8],
    media_type: &str,
    owner_kind: &str,
    owner_id: &str,
    source_field: &str,
) -> Result<StagedCasGuard, StoreError> {
    let hash = Sha256Digest::from_bytes(bytes);
    let hash_str = hash.as_prefixed_str();
    let okind = owner_kind.to_owned();
    let oid = owner_id.to_owned();
    let sfield = source_field.to_owned();
    let already_referenced: bool = store.read_snapshot(move |conn, _| {
        conn.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM object_references r
                 JOIN object_records o ON o.object_hash = r.object_hash
                 WHERE r.owner_kind = ?1 AND r.owner_id = ?2 AND r.source_field = ?3
                   AND r.object_hash = ?4 AND r.state = 'live' AND o.state = 'live'
             )",
            params![okind, oid, sfield, hash_str],
            |r| r.get(0),
        )
        .map_err(StoreError::from_rusqlite)
    })?;
    if already_referenced {
        let pin_id = store.acquire_read_pin(hash, "staging_read_guard", owner_id)?;
        return Ok(StagedCasGuard {
            hash,
            new_ref: None,
            read_pin_id: Some(pin_id),
        });
    }

    let byte_length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    let handle = store.prepare_object(PrepareObjectRequest {
        object_hash: hash,
        byte_length,
        media_type: media_type.to_owned(),
        owner_kind: owner_kind.to_owned(),
        owner_id: owner_id.to_owned(),
    })?;
    if !handle.already_live
        && handle.is_physical_writer
        && let Err(err) = store.write_prepared_object_bytes(&handle, bytes)
    {
        let _ = store.release_pin(&handle.pin_id);
        return Err(err);
    }
    match store.publish_owned_object_reference(PublishObjectReferenceRequest {
        pin_id: handle.pin_id.clone(),
        object_hash: hash,
        object_generation: handle.object_generation,
        owner_kind: owner_kind.to_owned(),
        owner_id: owner_id.to_owned(),
        source_field: source_field.to_owned(),
    }) {
        Ok(published) => Ok(StagedCasGuard {
            hash,
            new_ref: Some(published),
            read_pin_id: None,
        }),
        Err(err) => {
            let _ = store.release_pin(&handle.pin_id);
            Err(err)
        }
    }
}

pub(super) fn finalize_cas_guards_on_success(store: &UnleashStore, guards: Vec<StagedCasGuard>) {
    for g in guards {
        if let Some(pin) = g.read_pin_id {
            let _ = store.release_pin(&pin);
        }
    }
}

pub(super) fn rollback_cas_guards(store: &UnleashStore, guards: Vec<StagedCasGuard>) {
    for g in guards {
        if let Some(pin) = g.read_pin_id {
            let _ = store.release_pin(&pin);
        }
        if let Some(published) = g.new_ref {
            let _ = store.retire_owned_object_reference(published, "command_rollback");
        }
    }
}

pub(super) fn check_write_preconditions_tx(
    tx: &Connection,
    expected_auth: AuthorityGeneration,
    project_id: Option<ProjectId>,
    scope_owner_key: Option<&str>,
    run_id: Option<unleash_domain::RunId>,
    command_id: CommandId,
) -> Result<(), StoreError> {
    let (auth_str, mode_str): (String, String) = tx.query_row(
        "SELECT authority_generation, mode FROM daemon_state WHERE singleton = 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let actual_auth: AuthorityGeneration = auth_str.parse()?;
    if actual_auth != expected_auth {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: actual_auth,
            actual: expected_auth,
            command_id: Some(command_id),
        });
    }
    if !matches!(mode_str.as_str(), "ready" | "degraded") {
        return Err(StoreError::RecoveryInProgress(
            "Le daemon n'est pas en mode opérationnel actif".to_owned(),
        ));
    }
    let proj_s = project_id.map(|p| p.to_string());
    let run_s = run_id.map(|r| r.to_string());
    let frozen: bool = tx.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM recovery_scope_freezes
             WHERE state = 'frozen'
               AND (global_freeze = 1
                    OR (?1 IS NOT NULL AND scope_id = ?1)
                    OR (?2 IS NOT NULL AND scope_id = ?2)
                    OR (?3 IS NOT NULL AND scope_id = ?3))
         )",
        params![proj_s, scope_owner_key, run_s],
        |r| r.get(0),
    )?;
    if frozen {
        return Err(StoreError::RecoveryInProgress(
            "Portée gelée par une récupération active".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn ensure_project_exists_conn(
    conn: &Connection,
    project_id: ProjectId,
) -> Result<(), StoreError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id = ?1)",
        [project_id.to_string()],
        |r| r.get(0),
    )?;
    if !exists {
        return Err(hidden_resource_store());
    }
    Ok(())
}

pub(super) fn check_project_exists_blocking(
    store: &UnleashStore,
    project_id: ProjectId,
) -> Result<(), StoreError> {
    store.read_snapshot(|conn, _| ensure_project_exists_conn(conn, project_id))
}

pub(super) fn parse_page_cursor(cursor: Option<&str>) -> Result<usize, IpcError> {
    let Some(raw) = cursor else {
        return Ok(0);
    };
    let trimmed = raw.trim();
    let offset_str = trimmed.strip_prefix("off:").unwrap_or(trimmed);
    offset_str
        .parse::<usize>()
        .map_err(|_| invalid_projection())
}

pub(super) fn validate_page_size(page_size: Option<u32>) -> Result<usize, IpcError> {
    let size = page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    if size == 0 || size > MAX_PAGE_SIZE {
        return Err(invalid_projection());
    }
    usize::try_from(size).map_err(|_| invalid_projection())
}

pub(super) fn validate_bounded_text(
    raw: &str,
    field: &str,
    max_bytes: usize,
    allow_empty: bool,
    cid: CommandId,
) -> Result<(), IpcError> {
    if !allow_empty && raw.trim().is_empty() {
        return Err(invalid_cmd_err(
            cid,
            format!("{field} ne peut pas être vide"),
        ));
    }
    if raw.len() > max_bytes {
        return Err(invalid_cmd_err(
            cid,
            format!("{field} dépasse la taille maximale autorisée"),
        ));
    }
    Ok(())
}

pub(super) fn validate_bounded_draft_bytes(bytes: &[u8], cid: CommandId) -> Result<(), IpcError> {
    if bytes.len() > MAX_WORKFLOW_DRAFT_BYTES {
        return Err(invalid_cmd_err(
            cid,
            "Document canonisé dépasse le plafond de 1 Mio",
        ));
    }
    Ok(())
}

pub(super) fn parse_expected_draft_revision(
    payload_rev: Option<u64>,
    cmd_rev: Revision,
    fallback: Option<Revision>,
    cid: CommandId,
) -> Result<Revision, IpcError> {
    match payload_rev {
        Some(0) => Err(invalid_cmd_err(cid, "draft_revision doit être >= 1")),
        Some(rev) => {
            if cmd_rev != Revision::INITIAL && cmd_rev.as_u64() != rev {
                return Err(invalid_cmd_err(
                    cid,
                    "draft_revision diverge d'expected_revision",
                ));
            }
            Ok(Revision::new(rev))
        }
        None if cmd_rev != Revision::INITIAL => Ok(cmd_rev),
        None => Ok(fallback.unwrap_or(cmd_rev)),
    }
}

pub(super) fn automation_mode_to_store(mode: AutomationMode) -> Option<StoreAutomationMode> {
    match mode {
        AutomationMode::Replay => Some(StoreAutomationMode::Replay),
        AutomationMode::Supervised => Some(StoreAutomationMode::Supervised),
        _ => None,
    }
}

pub(super) fn automation_mode_from_store(mode: StoreAutomationMode) -> AutomationMode {
    match mode {
        StoreAutomationMode::Replay => AutomationMode::Replay,
        StoreAutomationMode::Supervised => AutomationMode::Supervised,
    }
}

pub(super) fn model_policy_to_domain(policy: AutomationModelPolicy) -> ModelPolicy {
    match policy {
        AutomationModelPolicy::Forbidden => ModelPolicy::Forbidden,
        AutomationModelPolicy::AllowedBounded => ModelPolicy::AllowedBounded,
    }
}

pub(super) fn domain_model_policy_to_store(policy: ModelPolicy) -> AutomationModelPolicy {
    match policy {
        ModelPolicy::Forbidden => AutomationModelPolicy::Forbidden,
        ModelPolicy::AllowedBounded => AutomationModelPolicy::AllowedBounded,
    }
}

pub(super) fn required_policy_for_mode(mode: StoreAutomationMode) -> ModelPolicy {
    match mode {
        StoreAutomationMode::Replay => ModelPolicy::Forbidden,
        StoreAutomationMode::Supervised => ModelPolicy::AllowedBounded,
    }
}

pub(super) fn parse_supported_mode_str(raw: &str) -> Result<AutomationMode, StoreError> {
    match raw {
        "replay" => Ok(AutomationMode::Replay),
        "supervised" => Ok(AutomationMode::Supervised),
        _ => Err(StoreError::ContractViolation {
            reason: Some(ReasonCode::AutomationModePolicyMismatch),
            message: "Mode d'automatisation non publiable".to_owned(),
        }),
    }
}

pub(super) fn scope_kind_to_str(kind: ScopeKind) -> Result<&'static str, IpcError> {
    match kind {
        ScopeKind::Global => Ok("global"),
        ScopeKind::User => Ok("user"),
        ScopeKind::Project => Ok("project"),
        ScopeKind::Repository => Ok("repository"),
        ScopeKind::Workspace => Ok("workspace"),
        _ => Err(invalid_projection()),
    }
}

pub(super) fn truncate_display(raw: &str, max_chars: usize) -> String {
    raw.chars().take(max_chars).collect()
}

pub(super) fn sanitize_workflow_identifier(raw: Option<&str>) -> Result<String, IpcError> {
    let Some(candidate) = raw else {
        return Ok("wf.intent.local".to_owned());
    };
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return Err(IpcError::new(
            ErrorCode::InvalidArgument,
            None,
            "target_workflow_id ne peut pas être vide",
            RetryClass::Never,
        ));
    }
    trimmed.parse::<Identifier>().map_or_else(
        |_| {
            Err(IpcError::new(
                ErrorCode::InvalidArgument,
                None,
                "target_workflow_id invalide pour la syntaxe DSL",
                RetryClass::Never,
            ))
        },
        |id| Ok(id.as_str().to_owned()),
    )
}

pub(super) fn ensure_project_fk_visible(
    allowed: Option<&HashSet<ProjectId>>,
    target_project: ProjectId,
    owner_project: ProjectId,
) -> Result<(), StoreError> {
    if owner_project != target_project {
        if allowed.is_some_and(|set| !set.contains(&owner_project)) {
            return Err(hidden_resource_store());
        }
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: "Référence étrangère appartient à un autre projet".to_owned(),
        });
    }
    Ok(())
}

pub(super) fn check_object_live_for_project_conn(
    conn: &Connection,
    hash: Sha256Digest,
    project_id: ProjectId,
) -> Result<(bool, bool, u64), StoreError> {
    let hash_str = hash.as_prefixed_str();
    let proj_str = project_id.to_string();
    let row: Option<(String, i64, Option<String>)> = conn
        .query_row(
            "SELECT state, byte_length, project_id FROM object_records WHERE object_hash = ?1",
            [&hash_str],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((state_str, byte_len, rec_proj)) = row else {
        return Ok((false, false, 0));
    };
    let owned_by_project = rec_proj.as_deref() == Some(proj_str.as_str())
        || conn.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM object_references r
                 WHERE r.object_hash = ?1 AND r.state = 'live' AND (
                     (r.owner_kind = 'project' AND r.owner_id = ?2)
                     OR (r.owner_kind = 'client_upload' AND r.owner_id = ?2)
                     OR (r.owner_kind = 'automation_data_revision' AND EXISTS(
                         SELECT 1 FROM automation_data_revisions adr
                         JOIN source_bindings sb ON sb.source_binding_id = adr.source_binding_id
                         WHERE adr.data_revision_id = r.owner_id AND sb.project_id = ?2
                     ))
                     OR (r.owner_kind = 'connector_resource_snapshot' AND EXISTS(
                         SELECT 1 FROM connector_resource_snapshots crs
                         JOIN connector_assignments ca ON ca.resource_id = crs.resource_id
                         WHERE crs.snapshot_id = r.owner_id
                           AND ca.owner_type = 'project' AND ca.owner_id = ?2 AND ca.state = 'active'
                     ))
                 )
             )",
            params![hash_str, proj_str],
            |r| r.get::<_, bool>(0),
        )?;
    let is_live = state_str == "live";
    let len_u64 = u64::try_from(byte_len).unwrap_or(0);
    Ok((owned_by_project, is_live, len_u64))
}
