// SPDX-License-Identifier: Apache-2.0

use super::super::{access_denied_projection, internal_ipc_error, invalid_projection};
use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use chrono::DateTime;
use chrono::Utc;
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use rusqlite::Transaction;
use rusqlite::params;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;
use std::collections::HashSet;
use std::path::Component;
use std::path::Path;
use std::sync::Arc;
use unleash_domain::ActorId;
use unleash_domain::AuthorityGeneration;
use unleash_domain::CommandId;
use unleash_domain::DraftId;
use unleash_domain::ProjectId;
use unleash_domain::ReceiptId;
use unleash_domain::Revision;
use unleash_domain::Sequence;
use unleash_domain::Sha256Digest;
use unleash_domain::StreamId;
use unleash_domain::TimestampMs;
use unleash_protocol::ClientKind;
use unleash_protocol::CommandEnvelope;
use unleash_protocol::CommandReceipt;
use unleash_protocol::ErrorCode;
use unleash_protocol::EventCursor;
use unleash_protocol::IpcError;
use unleash_protocol::ReasonCode;
use unleash_protocol::ReceiptState;
use unleash_protocol::RetryClass;
use unleash_protocol::canonical_sha256;
use unleash_protocol::dto::RebuildIndexPayload;
use unleash_store::PrepareObjectRequest;
use unleash_store::PreparedObjectHandle;
use unleash_store::StoreError;
use unleash_store::UnleashStore;
use unleash_store::knowledge_index::RebuildIndexRequest;
use unleash_store::knowledge_index::SourceSnapshotConsistency;
use unleash_store::knowledge_index::SourceSnapshotKind;
use unleash_store::registry_studio::RegistryBundleDocument;
use unleash_store::registry_studio::SaveRegistryDraftRequest;
use unleash_store::registry_studio::StudioEntryKind;
use uuid::Uuid;

use super::commands_studio::{SaveStudioInput, apply_save_studio_merge};
use super::reports_exports::{
    knowledge_ctx, parse_db_project_id, parse_source_consistency, parse_source_snapshot_kind,
};
use super::studio_helpers::{enforce_registry_write_scope, read_studio_draft_row_conn};
use super::{DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE};

// ============================================================================
// Primitives partagées `pub(super)` (`skills_reports.rs` + `connectors.rs`)
// ============================================================================

pub(in crate::ipc) fn ensure_query_project_scope(
    session: &AuthenticatedSession,
    project_id: Option<ProjectId>,
) -> Result<(), IpcError> {
    if let Some(pid) = project_id
        && session
            .allowed_projects
            .as_ref()
            .is_some_and(|allowed| !allowed.contains(&pid))
    {
        return Err(access_denied_projection());
    }
    Ok(())
}

pub(in crate::ipc) fn parse_pagination(
    page_size: Option<u32>,
    opaque_cursor: Option<&str>,
) -> Result<(usize, usize), IpcError> {
    let limit_u32 = page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    if limit_u32 == 0 || limit_u32 > MAX_PAGE_SIZE {
        return Err(invalid_projection());
    }
    let offset = match opaque_cursor {
        None => 0_usize,
        Some(raw) => raw
            .strip_prefix("off:")
            .and_then(|num| num.parse::<usize>().ok())
            .ok_or_else(invalid_projection)?,
    };
    let limit = usize::try_from(limit_u32).unwrap_or(DEFAULT_PAGE_SIZE as usize);
    Ok((limit, offset))
}

pub(in crate::ipc) fn paginate_slice<T>(
    mut items: Vec<T>,
    limit: usize,
    offset: usize,
) -> (Vec<T>, Option<String>) {
    let total = items.len();
    if offset >= total {
        return (Vec::new(), None);
    }
    let remaining = items.split_off(offset);
    let has_more = remaining.len() > limit;
    let page = remaining.into_iter().take(limit).collect();
    let next_cursor = has_more.then(|| format!("off:{}", offset.saturating_add(limit)));
    (page, next_cursor)
}

#[derive(Debug, Clone)]
pub(in crate::ipc) struct DaemonGuardContext {
    pub(in crate::ipc) owner_uid: u32,
    pub(in crate::ipc) authority_generation: AuthorityGeneration,
    pub(in crate::ipc) daemon_epoch: i64,
    pub(in crate::ipc) boot_identity: String,
    pub(in crate::ipc) stream_id: StreamId,
    pub(in crate::ipc) mode_str: String,
}

pub(in crate::ipc) fn read_daemon_guard_lineage_tx(
    conn: &Connection,
    cmd: &CommandEnvelope,
) -> Result<DaemonGuardContext, StoreError> {
    let (uid_i64, auth_str, epoch_i64, boot_id, stream_str, mode_str): (
        i64,
        String,
        i64,
        String,
        String,
        String,
    ) = conn.query_row(
        "SELECT owner_uid, authority_generation, daemon_epoch, boot_identity, stream_id, mode
           FROM daemon_state
          WHERE singleton = 1",
        [],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        },
    )?;
    let owner_uid = u32::try_from(uid_i64).map_err(|_| {
        StoreError::StorageCorrupt(String::from("daemon_state.owner_uid hors bornes"))
    })?;
    let expected_gen: AuthorityGeneration = auth_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("daemon_state.authority_generation invalide"))
    })?;
    if cmd.authority_generation != expected_gen {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: expected_gen,
            actual: cmd.authority_generation,
            command_id: Some(cmd.command_id),
        });
    }
    if epoch_i64 < 0 {
        return Err(StoreError::StorageCorrupt(String::from(
            "daemon_state.daemon_epoch négatif",
        )));
    }
    let stream_id: StreamId = stream_str
        .parse()
        .map_err(|_| StoreError::StorageCorrupt(String::from("daemon_state.stream_id invalide")))?;
    Ok(DaemonGuardContext {
        owner_uid,
        authority_generation: expected_gen,
        daemon_epoch: epoch_i64,
        boot_identity: boot_id,
        stream_id,
        mode_str,
    })
}

pub(in crate::ipc) fn check_daemon_guard_conn(
    conn: &Connection,
    cmd: &CommandEnvelope,
    extra_scopes: &[&str],
) -> Result<DaemonGuardContext, StoreError> {
    let daemon = read_daemon_guard_lineage_tx(conn, cmd)?;
    if daemon.mode_str == "read_only_recovery" {
        return Err(StoreError::RecoveryInProgress(String::from(
            "daemon en mode récupération lecture seule (read_only_recovery)",
        )));
    }
    let global_frozen: i64 = conn.query_row(
        "SELECT COUNT(*) FROM recovery_scope_freezes
          WHERE state = 'frozen' AND global_freeze = 1",
        [],
        |r| r.get(0),
    )?;
    if global_frozen > 0 {
        return Err(StoreError::RecoveryInProgress(String::from(
            "gel global post-restauration actif tant que la récupération n'est pas disposée",
        )));
    }

    let mut candidates: Vec<String> = Vec::new();
    if let Some(pid) = cmd.project_id {
        candidates.push(pid.to_string());
    }
    if !cmd.aggregate_id.is_nil() {
        let agg = cmd.aggregate_id.to_string();
        if let Some(run_proj) = conn
            .query_row(
                "SELECT m.project_id
                   FROM workflow_runs wr
                   JOIN missions m ON m.mission_id = wr.mission_id
                  WHERE wr.run_id = ?1",
                [&agg],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            candidates.push(run_proj);
        }
        candidates.push(agg);
    }
    for scope in extra_scopes {
        if !scope.is_empty() {
            candidates.push((*scope).to_owned());
        }
    }

    for cand in &candidates {
        let frozen: i64 = conn.query_row(
            "SELECT COUNT(*) FROM recovery_scope_freezes
              WHERE state = 'frozen' AND scope_id = ?1",
            [cand],
            |r| r.get(0),
        )?;
        if frozen > 0 {
            return Err(StoreError::RecoveryInProgress(format!(
                "scope '{cand}' gelé post-restauration en attente de disposition"
            )));
        }
    }
    Ok(daemon)
}

pub(in crate::ipc) async fn preflight_command_guard(
    store: &Arc<UnleashStore>,
    cmd: &CommandEnvelope,
) -> Result<(), IpcError> {
    let store_arc = Arc::clone(store);
    let cmd_clone = cmd.clone();
    let command_id = cmd.command_id;
    tokio::task::spawn_blocking(move || {
        store_arc.read_snapshot(|conn, _| {
            let _ = check_daemon_guard_conn(conn, &cmd_clone, &[])?;
            Ok(())
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Contrôle préalable daemon interrompu", Some(command_id)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(command_id)))
}

pub(in crate::ipc) struct DirectReplayOutcome {
    pub(in crate::ipc) receipt: CommandReceipt,
    pub(in crate::ipc) db_state: ReceiptState,
}

type ReplayReceiptRow = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
);

pub(in crate::ipc) fn check_direct_replay_tx(
    conn: &Connection,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    wire_digest: Sha256Digest,
    expected_auth_gen: AuthorityGeneration,
) -> Result<Option<DirectReplayOutcome>, StoreError> {
    if cmd.authority_generation != expected_auth_gen {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: expected_auth_gen,
            actual: cmd.authority_generation,
            command_id: Some(cmd.command_id),
        });
    }
    let existing: Option<ReplayReceiptRow> = conn
        .query_row(
            "SELECT receipt_id, command_type, command_digest, state, response_state,
                    response_json, authority_generation
               FROM command_receipts
              WHERE actor_id = ?1 AND command_id = ?2",
            params![actor_id.as_str(), cmd.command_id.to_string()],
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
    let Some((
        receipt_id,
        existing_type,
        existing_digest,
        db_state_str,
        response_state,
        response_json,
        stored_auth,
    )) = existing
    else {
        return Ok(None);
    };
    let db_state = match db_state_str.as_str() {
        "accepted" => ReceiptState::Accepted,
        "completed" => ReceiptState::Completed,
        "blocked" => ReceiptState::Blocked,
        "rejected" => ReceiptState::Rejected,
        other => {
            return Err(StoreError::StorageCorrupt(format!(
                "command_receipts.state inconnu : {other}"
            )));
        }
    };
    let lineage_bound = matches!(
        cmd.command_type.as_str(),
        "BindRole" | "RecordClaim" | "RecordObservation" | "RecordJudgment" | "PublishIntegration"
    );
    let expected_auth_str = expected_auth_gen.to_string();
    if (lineage_bound && stored_auth != expected_auth_str)
        || existing_type != cmd.command_type
        || existing_digest != wire_digest.as_prefixed_str()
    {
        return Err(StoreError::IdempotencyConflict {
            command_id: cmd.command_id,
        });
    }
    if response_state == "tombstone" {
        let parsed_rid = receipt_id.parse().map_err(|_| {
            StoreError::StorageCorrupt(String::from("command_receipts.receipt_id invalide"))
        })?;
        return Err(StoreError::IdempotencyWindowExpired {
            command_id: cmd.command_id,
            receipt_id: parsed_rid,
        });
    }
    let raw = response_json
        .ok_or_else(|| StoreError::StorageCorrupt(String::from("reçu full sans response_json")))?;
    let receipt: CommandReceipt = serde_json::from_str(&raw).map_err(|e| {
        StoreError::StorageCorrupt(format!("command_receipts.response_json corrompu : {e}"))
    })?;
    Ok(Some(DirectReplayOutcome { receipt, db_state }))
}

pub(in crate::ipc) fn has_command_receipt_conn(
    conn: &Connection,
    actor_id: &ActorId,
    command_id: CommandId,
) -> Result<bool, StoreError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM command_receipts WHERE actor_id = ?1 AND command_id = ?2)",
        params![actor_id.as_str(), command_id.to_string()],
        |r| r.get(0),
    )?;
    Ok(exists)
}

pub(in crate::ipc) fn read_committed_receipt_conn(
    store: &UnleashStore,
    actor_id: &ActorId,
    command_id: CommandId,
) -> Result<CommandReceipt, StoreError> {
    store.read_snapshot(|conn, _| {
        let raw_json: String = conn.query_row(
            "SELECT response_json
               FROM command_receipts
              WHERE actor_id = ?1 AND command_id = ?2 AND response_state = 'full'",
            params![actor_id.as_str(), command_id.to_string()],
            |r| r.get(0),
        )?;
        serde_json::from_str(&raw_json).map_err(|e| {
            StoreError::StorageCorrupt(format!("command_receipts.response_json corrompu : {e}"))
        })
    })
}

pub(in crate::ipc) fn ensure_active_user_principal_tx(
    tx: &Transaction<'_>,
    client_kind: ClientKind,
    actor_ref: &str,
    actor_id: &ActorId,
    now: TimestampMs,
) -> Result<(), StoreError> {
    if client_kind == ClientKind::Worker {
        return Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("Opération non autorisée pour un worker"),
        });
    }
    let existing: Option<String> = tx
        .query_row(
            "SELECT state FROM principals WHERE principal_id = ?1",
            [actor_ref],
            |r| r.get(0),
        )
        .optional()?;
    match existing.as_deref() {
        Some("active") => Ok(()),
        Some(_) => Err(StoreError::CapabilityDenied {
            reason: ReasonCode::OperationNotAuthorized,
            message: String::from("principal inactif ou révoqué"),
        }),
        None => {
            tx.execute(
                "INSERT INTO principals(principal_id, principal_kind, actor_id, state, created_at_ms)
                 VALUES(?1, 'user', ?2, 'active', ?3)",
                params![actor_ref, actor_id.as_str(), now.as_i64()],
            )?;
            Ok(())
        }
    }
}

pub(in crate::ipc) fn stage_cas_handle(
    store: &UnleashStore,
    bytes: &[u8],
    media_type: &str,
    owner_kind: &str,
    owner_id: &str,
) -> Result<PreparedObjectHandle, StoreError> {
    let digest = Sha256Digest::from_bytes(bytes);
    let byte_length = u64::try_from(bytes.len()).map_err(|_| StoreError::InvalidArgument {
        reason: None,
        message: String::from("taille d'objet CAS hors bornes"),
    })?;
    let handle = store.prepare_object(PrepareObjectRequest {
        object_hash: digest,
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
    Ok(handle)
}

pub(in crate::ipc) fn release_cas_handle(store: &UnleashStore, handle: &PreparedObjectHandle) {
    let _ = store.release_pin(&handle.pin_id);
}

#[expect(
    clippy::too_many_arguments,
    reason = "Publication CAS atomique dans la même transaction writer que la mutation métier"
)]
pub(in crate::ipc) fn tx_publish_cas_handle(
    tx: &Transaction<'_>,
    id_gen: &dyn unleash_domain::IdGeneratorPort,
    now: TimestampMs,
    authority: AuthorityGeneration,
    handle: &PreparedObjectHandle,
    owner_kind: &str,
    owner_id: &str,
    source_field: &str,
) -> Result<Sha256Digest, StoreError> {
    let hash_str = handle.object_hash.as_prefixed_str();
    let pin_valid: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM object_pins
             WHERE pin_id = ?1 AND authority_generation = ?2
               AND object_hash = ?3 AND object_generation = ?4
               AND state IN ('held', 'reconciling')
         )",
        params![
            handle.pin_id,
            authority.to_string(),
            hash_str,
            handle.object_generation
        ],
        |r| r.get(0),
    )?;
    if !pin_valid {
        return Err(StoreError::InvariantViolation(String::from(
            "pin de préparation absent de la lignée active",
        )));
    }
    promote_cas_object_live_tx(tx, handle, &hash_str)?;
    tx.execute(
        "INSERT INTO object_references(
            reference_id, object_hash, owner_kind, owner_id, source_field, state, tombstone_reason
         ) VALUES(?1, ?2, ?3, ?4, ?5, 'live', NULL)
         ON CONFLICT(owner_kind, owner_id, source_field, object_hash) DO UPDATE SET
            state = 'live',
            tombstone_reason = NULL",
        params![
            id_gen.new_uuid().to_string(),
            hash_str,
            owner_kind,
            owner_id,
            source_field
        ],
    )?;
    tx.execute(
        "UPDATE object_pins SET state = 'released', released_at_ms = ?1
          WHERE pin_id = ?2 AND object_hash = ?3 AND object_generation = ?4
            AND state IN ('held', 'reconciling')",
        params![
            now.as_i64(),
            handle.pin_id,
            hash_str,
            handle.object_generation
        ],
    )?;
    Ok(handle.object_hash)
}

fn promote_cas_object_live_tx(
    tx: &Transaction<'_>,
    handle: &PreparedObjectHandle,
    hash_str: &str,
) -> Result<(), StoreError> {
    let rec: Option<(i64, String)> = tx
        .query_row(
            "SELECT object_generation, state FROM object_records WHERE object_hash = ?1",
            [hash_str],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((cur_gen, state_str)) = rec else {
        return Err(StoreError::NotFound(String::from("objet CAS introuvable")));
    };
    match state_str.as_str() {
        "prepared" => {
            if cur_gen != handle.object_generation {
                return Err(StoreError::InvariantViolation(String::from(
                    "génération d'objet CAS divergente",
                )));
            }
            tx.execute(
                "UPDATE object_records SET state = 'live'
                  WHERE object_hash = ?1 AND object_generation = ?2 AND state = 'prepared'",
                params![hash_str, handle.object_generation],
            )?;
        }
        "live" if cur_gen != handle.object_generation => {
            return Err(StoreError::InvariantViolation(String::from(
                "génération d'objet CAS divergente",
            )));
        }
        "live" => {}
        "deleting" => {
            return Err(StoreError::ObjectDeleting {
                object_hash: handle.object_hash,
            });
        }
        "quarantined" => {
            return Err(StoreError::StorageCorrupt(String::from(
                "objet CAS en quarantaine",
            )));
        }
        other => {
            return Err(StoreError::InvariantViolation(format!(
                "état CAS non publiable : {other}"
            )));
        }
    }
    Ok(())
}

pub(in crate::ipc) fn read_verified_cas_bytes_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    expected_hash: Sha256Digest,
) -> Result<Vec<u8>, StoreError> {
    let rec: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT state, relative_path, byte_length
               FROM object_records
              WHERE object_hash = ?1",
            [expected_hash.as_prefixed_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((state, rel_path, byte_len_i64)) = rec else {
        return Err(StoreError::EvidenceUnavailable(format!(
            "objet CAS {} absent du catalogue",
            expected_hash.as_prefixed_str()
        )));
    };
    match state.as_str() {
        "live" => {}
        "quarantined" => {
            return Err(StoreError::StorageCorrupt(String::from(
                "objet CAS en quarantaine",
            )));
        }
        "tombstone" | "deleting" | "prepared" => {
            return Err(StoreError::EvidenceUnavailable(format!(
                "objet CAS {} indisponible (état {state})",
                expected_hash.as_prefixed_str()
            )));
        }
        other => {
            return Err(StoreError::StorageCorrupt(format!(
                "object_records.state inconnu : {other}"
            )));
        }
    }
    let expected_len = usize::try_from(byte_len_i64).map_err(|_| {
        StoreError::StorageCorrupt(String::from("object_records.byte_length invalide"))
    })?;
    let rel = Path::new(&rel_path);
    if rel_path.trim().is_empty()
        || rel.is_absolute()
        || rel.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(StoreError::StorageCorrupt(String::from(
            "object_records.relative_path invalide",
        )));
    }
    let full_path = artifacts_dir.join(rel);
    let bytes = std::fs::read(&full_path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            StoreError::StorageCorrupt(format!("fichier CAS live absent : {rel_path}"))
        } else {
            StoreError::Io(err)
        }
    })?;
    if bytes.len() != expected_len || Sha256Digest::from_bytes(&bytes) != expected_hash {
        return Err(StoreError::StorageCorrupt(format!(
            "intégrité CAS compromise pour {}",
            expected_hash.as_prefixed_str()
        )));
    }
    Ok(bytes)
}

pub(in crate::ipc) fn read_monotonic_event_now_conn(
    conn: &Connection,
) -> Result<TimestampMs, StoreError> {
    let max_ts: i64 = conn.query_row(
        "SELECT COALESCE(MAX(recorded_at_ms), 0) FROM events",
        [],
        |r| r.get(0),
    )?;
    Ok(TimestampMs::new(Utc::now().timestamp_millis().max(max_ts)))
}

pub(in crate::ipc) fn invalid_cmd(command_id: CommandId, message: &str) -> IpcError {
    IpcError::new(ErrorCode::InvalidArgument, None, message, RetryClass::Never)
        .with_command_id(command_id)
}

pub(in crate::ipc) fn compute_wire_digest(cmd: &CommandEnvelope) -> Result<Sha256Digest, IpcError> {
    canonical_sha256(&json!({
        "command_type": cmd.command_type,
        "project_id": cmd.project_id,
        "aggregate_id": cmd.aggregate_id,
        "expected_revision": cmd.expected_revision,
        "payload": cmd.payload,
    }))
    .map_err(|e| store_error_to_ipc_error(&StoreError::from(e), Some(cmd.command_id)))
}

pub(in crate::ipc) fn derive_uuid(base: Uuid, tag: &str) -> Uuid {
    let mut input = Vec::with_capacity(16 + 1 + tag.len());
    input.extend_from_slice(base.as_bytes());
    input.push(b':');
    input.extend_from_slice(tag.as_bytes());
    let digest = Sha256Digest::from_bytes(&input);
    let mut raw = [0_u8; 16];
    for (dst, src) in raw.iter_mut().zip(digest.as_raw_bytes().iter()) {
        *dst = *src;
    }
    raw[6] = (raw[6] & 0x0f) | 0x50;
    raw[8] = (raw[8] & 0x3f) | 0x80;
    Uuid::from_bytes(raw)
}

pub(in crate::ipc) fn read_snapshot_projection<T>(
    store: &UnleashStore,
    read: impl FnOnce(&Connection) -> Result<T, StoreError>,
) -> Result<unleash_store::SnapshotProjection<T>, StoreError> {
    store.read_snapshot(|conn, _| {
        let (stream_str, high): (String, i64) = conn.query_row(
            "SELECT d.stream_id, COALESCE((SELECT MAX(sequence) FROM events WHERE stream_id = d.stream_id), 0)
               FROM daemon_state d
              WHERE d.singleton = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let stream_id: StreamId = stream_str.parse()?;
        let seq_u64 = u64::try_from(high).map_err(|_| {
            StoreError::StorageCorrupt(String::from("events.sequence maximale négative"))
        })?;
        let value = read(conn)?;
        Ok(unleash_store::SnapshotProjection {
            value,
            cursor: EventCursor::new(stream_id, Sequence::new(seq_u64)),
        })
    })
}

#[derive(Clone, Copy)]
pub(in crate::ipc) struct DirectEventParams<'a> {
    pub(in crate::ipc) aggregate_type: &'a str,
    pub(in crate::ipc) aggregate_id: &'a str,
    pub(in crate::ipc) aggregate_revision: Revision,
    pub(in crate::ipc) event_ordinal: i64,
    pub(in crate::ipc) event_type: &'a str,
    pub(in crate::ipc) project_id: Option<ProjectId>,
    pub(in crate::ipc) sensitivity: &'a str,
    pub(in crate::ipc) payload: &'a Value,
    pub(in crate::ipc) outbox_destinations: &'a [&'a str],
}

#[expect(
    clippy::too_many_arguments,
    reason = "Écriture atomique d'événement + outbox dans la même transaction writer SQLite avant insertion du reçu"
)]
pub(in crate::ipc) fn insert_direct_event_and_outbox_tx(
    tx: &Transaction<'_>,
    daemon: &DaemonGuardContext,
    consumer_version: &str,
    now: TimestampMs,
    event_id: Uuid,
    actor_ref: &str,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    receipt_id: ReceiptId,
    params_ev: DirectEventParams<'_>,
) -> Result<i64, StoreError> {
    let payload_json = serde_json::to_string(params_ev.payload)?;
    let payload_hash = canonical_sha256(params_ev.payload)?.as_prefixed_str();
    let receipt_str = receipt_id.to_string();
    let event_id_str = event_id.to_string();
    let stream_str = daemon.stream_id.to_string();
    let canonical_agg_id =
        unleash_store::events::deterministic_aggregate_uuid(params_ev.aggregate_id).to_string();
    let agg_rev = i64::try_from(params_ev.aggregate_revision.as_u64()).map_err(|_| {
        StoreError::InvariantViolation(String::from("aggregate_revision hors bornes i64"))
    })?;
    tx.execute(
        "INSERT INTO events(
            event_id, stream_id, aggregate_type, aggregate_id, aggregate_revision, event_ordinal,
            event_type, schema_version, project_id, actor_ref, actor_id, occurred_at_ms,
            recorded_at_ms, payload_json, payload_state, payload_hash, sensitivity,
            command_actor_id, command_id, causation_kind, causation_id, causation_receipt_id,
            correlation_id
         ) VALUES(
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, 1, ?8, ?9, ?10, ?11,
            ?11, ?12, 'full', ?13, ?14,
            ?10, ?15, 'command', ?16, ?16, ?17
         )",
        params![
            event_id_str,
            stream_str,
            params_ev.aggregate_type,
            canonical_agg_id,
            agg_rev,
            params_ev.event_ordinal,
            params_ev.event_type,
            params_ev.project_id.map(|p| p.to_string()),
            actor_ref,
            actor_id.as_str(),
            now.as_i64(),
            payload_json,
            payload_hash,
            params_ev.sensitivity,
            cmd.command_id.to_string(),
            receipt_str,
            cmd.request_id.to_string(),
        ],
    )?;
    let seq = tx.last_insert_rowid();
    let auth_gen_str = daemon.authority_generation.to_string();
    for destination in params_ev.outbox_destinations {
        let delivery_key = format!("{event_id_str}:{destination}");
        tx.execute(
            "INSERT INTO outbox(
                event_id, destination, state, delivery_attempt, next_attempt_at_ms,
                authority_generation, consumer_version, delivery_key, rearm_count
             ) VALUES(?1, ?2, 'pending', 0, ?3, ?4, ?5, ?6, 0)",
            params![
                event_id_str,
                destination,
                now.as_i64(),
                auth_gen_str,
                consumer_version,
                delivery_key,
            ],
        )?;
    }
    Ok(seq)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Écriture atomique d'un reçu CommandReceipt complet en fin de transaction writer"
)]
pub(in crate::ipc) fn insert_direct_receipt_last_tx(
    tx: &Transaction<'_>,
    daemon: &DaemonGuardContext,
    retention_days: u32,
    now: TimestampMs,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    receipt_id: ReceiptId,
    wire_digest: Sha256Digest,
    aggregate_uuid: Uuid,
    new_revision: Revision,
    state: ReceiptState,
    first_seq: Option<i64>,
    last_seq: Option<i64>,
    result_ref: Option<String>,
) -> Result<CommandReceipt, StoreError> {
    let raw_cursor_seq = match last_seq {
        Some(s) => s,
        None => tx.query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM events WHERE stream_id = ?1",
            [daemon.stream_id.to_string()],
            |r| r.get(0),
        )?,
    };
    let cursor_sequence = u64::try_from(raw_cursor_seq).map_err(|_| {
        StoreError::StorageCorrupt(String::from("last_event_seq négative pour le reçu"))
    })?;
    let receipt = CommandReceipt {
        receipt_id,
        command_id: cmd.command_id,
        accepted_at: DateTime::<Utc>::from_timestamp_millis(now.as_i64())
            .unwrap_or(DateTime::UNIX_EPOCH),
        aggregate_id: aggregate_uuid,
        new_revision,
        operation_id: None,
        state,
        event_cursor: EventCursor::new(daemon.stream_id, Sequence::new(cursor_sequence)),
        result_ref,
    };
    let response_json = serde_json::to_string(&receipt)?;
    let retained_until_ms = now
        .as_i64()
        .saturating_add(i64::from(retention_days.max(1)).saturating_mul(86_400_000));
    let state_str = match state {
        ReceiptState::Accepted => "accepted",
        ReceiptState::Blocked => "blocked",
        ReceiptState::Rejected => "rejected",
        _ => "completed",
    };
    tx.execute(
        "INSERT INTO command_receipts(
            actor_id, command_id, authority_generation, receipt_id, request_id, command_type,
            command_digest, aggregate_id, state, response_state, response_json,
            response_retained_until_ms, first_event_seq, last_event_seq, committed_at_ms
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'full', ?10, ?11, ?12, ?13, ?14)",
        params![
            actor_id.as_str(),
            cmd.command_id.to_string(),
            daemon.authority_generation.to_string(),
            receipt_id.to_string(),
            cmd.request_id.to_string(),
            cmd.command_type,
            wire_digest.as_prefixed_str(),
            aggregate_uuid.to_string(),
            state_str,
            response_json,
            retained_until_ms,
            first_seq,
            last_seq,
            now.as_i64(),
        ],
    )?;
    Ok(receipt)
}

pub(in crate::ipc) struct StoredCommandReceiptRow {
    pub(in crate::ipc) receipt_id: String,
    pub(in crate::ipc) command_digest: String,
    pub(in crate::ipc) response_state: String,
    pub(in crate::ipc) response_json: Option<String>,
    pub(in crate::ipc) stored_aggregate_id: String,
    pub(in crate::ipc) last_event_seq: Option<i64>,
    pub(in crate::ipc) result_ref: Option<String>,
}

pub(in crate::ipc) fn compute_store_request_digest<T: Serialize>(
    command_type: &str,
    request: &T,
    nested_command: bool,
) -> Result<Sha256Digest, StoreError> {
    let mut val = serde_json::to_value(request)?;
    if nested_command {
        if let Some(cmd_obj) = val.get_mut("command").and_then(Value::as_object_mut) {
            cmd_obj.remove("request_id");
        }
    } else if let Value::Object(ref mut map) = val {
        map.remove("request_id");
    }
    Ok(canonical_sha256(&json!({
        "command_type": command_type,
        "request": val,
    }))?)
}

type ReceiptMetaTuple = (
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    Option<i64>,
    Option<String>,
);

pub(in crate::ipc) fn lookup_verified_command_receipt_meta_conn(
    conn: &Connection,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    expected_auth_gen: AuthorityGeneration,
    expected_agg_id: Option<&str>,
) -> Result<Option<StoredCommandReceiptRow>, StoreError> {
    if cmd.authority_generation != expected_auth_gen {
        return Err(StoreError::StaleAuthorityGeneration {
            expected: expected_auth_gen,
            actual: cmd.authority_generation,
            command_id: Some(cmd.command_id),
        });
    }
    let row: Option<ReceiptMetaTuple> = conn
        .query_row(
            "SELECT r.receipt_id, r.command_type, r.command_digest, r.response_state,
                    r.response_json, r.authority_generation, r.aggregate_id, r.last_event_seq,
                    json_extract(r.response_json, '$.result_ref')
               FROM command_receipts r
              WHERE r.actor_id = ?1 AND r.command_id = ?2",
            params![actor_id.as_str(), cmd.command_id.to_string()],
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
                ))
            },
        )
        .optional()?;
    let Some((
        receipt_id,
        existing_type,
        command_digest,
        response_state,
        response_json,
        stored_auth,
        stored_aggregate_id,
        last_event_seq,
        result_ref,
    )) = row
    else {
        return Ok(None);
    };
    let agg_matches = expected_agg_id.is_none_or(|exp| exp == stored_aggregate_id);
    if stored_auth != expected_auth_gen.to_string()
        || existing_type != cmd.command_type
        || !agg_matches
    {
        return Err(StoreError::IdempotencyConflict {
            command_id: cmd.command_id,
        });
    }
    Ok(Some(StoredCommandReceiptRow {
        receipt_id,
        command_digest,
        response_state,
        response_json,
        stored_aggregate_id,
        last_event_seq,
        result_ref,
    }))
}

pub(in crate::ipc) fn finalize_verified_replay_receipt(
    command_id: CommandId,
    row: StoredCommandReceiptRow,
    expected_digest: Sha256Digest,
) -> Result<CommandReceipt, StoreError> {
    if row.command_digest != expected_digest.as_prefixed_str() {
        return Err(StoreError::IdempotencyConflict { command_id });
    }
    if row.response_state == "tombstone" {
        let parsed_rid = row.receipt_id.parse().map_err(|_| {
            StoreError::StorageCorrupt(String::from("command_receipts.receipt_id invalide"))
        })?;
        return Err(StoreError::IdempotencyWindowExpired {
            command_id,
            receipt_id: parsed_rid,
        });
    }
    let raw = row
        .response_json
        .ok_or_else(|| StoreError::StorageCorrupt(String::from("reçu full sans response_json")))?;
    serde_json::from_str(&raw).map_err(|e| {
        StoreError::StorageCorrupt(format!("command_receipts.response_json corrompu : {e}"))
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Court-circuit vérifié d'idempotence SaveRoleDraft/SaveSkillDraft avant lecture/fusion mutable"
)]
pub(super) fn check_studio_draft_replay_conn(
    conn: &Connection,
    artifacts_dir: &Path,
    kind: StudioEntryKind,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    save_input: &SaveStudioInput,
    draft_id: DraftId,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<Option<CommandReceipt>, StoreError> {
    let daemon = check_daemon_guard_conn(conn, cmd, &[])?;
    let draft_id_str = draft_id.to_string();
    let Some(meta) = lookup_verified_command_receipt_meta_conn(
        conn,
        actor_id,
        cmd,
        daemon.authority_generation,
        Some(&draft_id_str),
    )?
    else {
        return Ok(None);
    };

    let draft_row = read_studio_draft_row_conn(conn, kind, draft_id)?;
    let _ = check_daemon_guard_conn(conn, cmd, &[&draft_row.scope_owner_key])?;
    enforce_registry_write_scope(
        conn,
        draft_row.scope_kind,
        &draft_row.scope_owner_key,
        cmd.project_id,
        allowed,
    )?;

    let Some(seq) = meta.last_event_seq else {
        return Err(StoreError::StorageCorrupt(String::from(
            "command_receipts.last_event_seq absent pour SaveDraft",
        )));
    };
    let ev_json: String = conn.query_row(
        "SELECT payload_json FROM events WHERE sequence = ?1",
        [seq],
        |r| r.get(0),
    )?;
    let ev_val: Value = serde_json::from_str(&ev_json).map_err(|e| {
        StoreError::StorageCorrupt(format!("events.payload_json corrompu au rejeu : {e}"))
    })?;
    let Some(hash_str) = ev_val.get("content_hash").and_then(Value::as_str) else {
        return Err(StoreError::StorageCorrupt(String::from(
            "events.payload_json.content_hash absent au rejeu SaveDraft",
        )));
    };
    let content_hash: Sha256Digest = hash_str.parse().map_err(|_| {
        StoreError::StorageCorrupt(String::from("content_hash invalide au rejeu SaveDraft"))
    })?;
    let bytes = read_verified_cas_bytes_conn(conn, artifacts_dir, content_hash)?;
    let committed_doc: RegistryBundleDocument = serde_json::from_slice(&bytes).map_err(|e| {
        StoreError::StorageCorrupt(format!("bundle draft CAS corrompu au rejeu : {e}"))
    })?;
    if apply_save_studio_merge(&committed_doc, save_input.clone()) != committed_doc {
        return Err(StoreError::IdempotencyConflict {
            command_id: cmd.command_id,
        });
    }
    let req = SaveRegistryDraftRequest {
        actor_id: actor_id.clone(),
        command_id: cmd.command_id,
        request_id: cmd.request_id,
        authority_generation: cmd.authority_generation,
        project_id: cmd.project_id,
        draft_id,
        expected_revision: cmd.expected_revision,
        document: committed_doc,
    };
    let digest = compute_store_request_digest(cmd.command_type.as_str(), &req, false)?;
    finalize_verified_replay_receipt(cmd.command_id, meta, digest).map(Some)
}

type CommittedSnapReplayRow = (
    String,
    String,
    String,
    String,
    i64,
    String,
    Option<String>,
    i64,
    Option<i64>,
);

#[expect(
    clippy::too_many_lines,
    reason = "Court-circuit vérifié d'idempotence RebuildIndex avant lecture/construction sur générations mutables"
)]
pub(super) fn check_rebuild_index_replay_conn(
    conn: &Connection,
    actor_id: &ActorId,
    cmd: &CommandEnvelope,
    payload: &RebuildIndexPayload,
    allowed: Option<&HashSet<ProjectId>>,
    expected_auth_gen: AuthorityGeneration,
) -> Result<Option<CommandReceipt>, StoreError> {
    if let Some(ep) = cmd.project_id
        && allowed.is_some_and(|set| !set.contains(&ep))
    {
        return Err(StoreError::ScopeDenied {
            reason: Some(ReasonCode::AccessDenied),
            message: String::from("Projet hors du périmètre autorisé"),
        });
    }
    let expected_gen_id = if cmd.aggregate_id.is_nil() {
        format!("gen-{}", cmd.command_id)
    } else {
        cmd.aggregate_id.to_string()
    };
    let Some(meta) = lookup_verified_command_receipt_meta_conn(
        conn,
        actor_id,
        cmd,
        expected_auth_gen,
        Some(&expected_gen_id),
    )?
    else {
        return Ok(None);
    };

    let snap_id = format!("snap-{}", cmd.command_id);
    let snap_row: Option<CommittedSnapReplayRow> = conn
        .query_row(
            "SELECT project_id, source_kind, source_ref, content_digest, generation,
                    consistency, manifest_object_hash, policy_revision, retained_until_ms
               FROM source_snapshots
              WHERE snapshot_id = ?1",
            [&snap_id],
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
                ))
            },
        )
        .optional()?;
    let Some((
        proj_raw,
        sk_raw,
        source_ref,
        content_digest,
        gen_i64,
        cons_raw,
        manifest_raw,
        policy_rev_raw,
        retained_ms_opt,
    )) = snap_row
    else {
        return Err(StoreError::StorageCorrupt(String::from(
            "source_snapshot RebuildIndex absent au rejeu",
        )));
    };
    let project_id = parse_db_project_id(&proj_raw, "source_snapshots.project_id")?;
    let pid_str = project_id.to_string();
    let daemon = check_daemon_guard_conn(conn, cmd, &[&pid_str])?;
    if cmd.project_id.is_some_and(|ep| ep != project_id) {
        return Err(StoreError::IdempotencyConflict {
            command_id: cmd.command_id,
        });
    }
    if cmd.project_id.is_none()
        && (payload.snapshot_id.is_none() || allowed.is_some_and(|set| !set.contains(&project_id)))
    {
        return Err(StoreError::IdempotencyConflict {
            command_id: cmd.command_id,
        });
    }

    let source_kind = parse_source_snapshot_kind(&sk_raw)?;
    let consistency = parse_source_consistency(&cons_raw)?;
    let source_generation = u64::try_from(gen_i64).map_err(|_| {
        StoreError::StorageCorrupt(String::from("source_snapshots.generation négative"))
    })?;
    if source_generation == 1
        && source_kind == SourceSnapshotKind::FileSnapshot
        && consistency == SourceSnapshotConsistency::Unverified
    {
        let exp_ref = payload
            .snapshot_id
            .clone()
            .unwrap_or_else(|| format!("project:{project_id}"));
        let exp_digest = canonical_sha256(&json!({
            "project_id": project_id,
            "source_ref": exp_ref,
            "reason": payload.reason,
        }))?
        .as_prefixed_str();
        if source_ref != exp_ref || content_digest != exp_digest {
            return Err(StoreError::IdempotencyConflict {
                command_id: cmd.command_id,
            });
        }
    } else if let Some(ref sid) = payload.snapshot_id {
        let matched: Option<(String, String, String)> = conn
            .query_row(
                "SELECT source_kind, source_ref, content_digest
                   FROM source_snapshots
                  WHERE snapshot_id = ?1 AND project_id = ?2",
                params![sid, pid_str],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if matched
            .is_none_or(|(mk, mr, md)| mk != sk_raw || mr != source_ref || md != content_digest)
        {
            return Err(StoreError::IdempotencyConflict {
                command_id: cmd.command_id,
            });
        }
    }

    let index_db_relpath: String = conn
        .query_row(
            "SELECT index_db_relpath FROM index_generations WHERE generation_id = ?1",
            [&expected_gen_id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| {
            StoreError::StorageCorrupt(String::from(
                "index_generation RebuildIndex absente au rejeu",
            ))
        })?;

    let Some(seq) = meta.last_event_seq else {
        return Err(StoreError::StorageCorrupt(String::from(
            "command_receipts.last_event_seq absent pour RebuildIndex",
        )));
    };
    let ev_json: String = conn.query_row(
        "SELECT payload_json FROM events WHERE sequence = ?1",
        [seq],
        |r| r.get(0),
    )?;
    let ev_val: Value = serde_json::from_str(&ev_json).map_err(|e| {
        StoreError::StorageCorrupt(format!("events.payload_json corrompu au rejeu : {e}"))
    })?;
    let expected_active_generation_revision =
        if let Some(prev_id) = ev_val.get("previous_generation_id").and_then(Value::as_str) {
            let prev_rev_raw: i64 = conn.query_row(
                "SELECT revision FROM index_generations WHERE generation_id = ?1",
                [prev_id],
                |r| r.get(0),
            )?;
            let parsed_prev_rev = u64::try_from(prev_rev_raw).map_err(|_| {
                StoreError::StorageCorrupt(String::from("index_generations.revision négative"))
            })?;
            let later_count: i64 = conn.query_row(
                "SELECT COUNT(*)
               FROM events
              WHERE stream_id = ?1
                AND project_id = ?2
                AND event_type = 'IndexGenerationPublished'
                AND sequence > ?3",
                params![daemon.stream_id.to_string(), pid_str, seq],
                |r| r.get(0),
            )?;
            let demotions = if later_count == 0 { 1 } else { 2 };
            Some(Revision::new(parsed_prev_rev.saturating_sub(demotions)))
        } else {
            None
        };

    let manifest_object_hash = manifest_raw
        .as_deref()
        .map(|s| {
            s.parse::<Sha256Digest>().map_err(|_| {
                StoreError::StorageCorrupt(String::from(
                    "source_snapshots.manifest_object_hash invalide",
                ))
            })
        })
        .transpose()?;
    let parsed_policy_rev = u64::try_from(policy_rev_raw).map_err(|_| {
        StoreError::StorageCorrupt(String::from("source_snapshots.policy_revision négative"))
    })?;

    let req = RebuildIndexRequest {
        command: knowledge_ctx(actor_id, cmd),
        project_id,
        snapshot_id: snap_id,
        source_kind,
        source_ref,
        content_digest,
        source_generation,
        consistency,
        manifest_object_hash,
        policy_revision: Revision::new(parsed_policy_rev),
        retained_until_ms: retained_ms_opt.map(TimestampMs::new),
        generation_id: expected_gen_id,
        index_db_relpath,
        analyzer_profile: Value::Object(payload.analyzer_profile.clone().unwrap_or_default()),
        workspace_id: None,
        expected_active_generation_revision,
    };
    let digest = compute_store_request_digest("RebuildIndex", &req, true)?;
    finalize_verified_replay_receipt(cmd.command_id, meta, digest).map(Some)
}
