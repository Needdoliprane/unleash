// SPDX-License-Identifier: Apache-2.0
//! Handlers IPC pour l'import et la validation déterministe des données CSV (`REQ-AUTO-005`).

use std::collections::{BTreeSet, HashSet};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use unleash_domain::{AuthorityGeneration, CommandId, ProjectId, RequestId, Sha256Digest};
use unleash_harness::engine::automation::csv::{
    ColumnType, CsvColumnSchema, CsvParseProfile, CsvSchema, MAX_CSV_BYTES, MAX_CSV_ROWS,
    import_csv_revision,
};
use unleash_harness::templates::{CsvSeparator, ValidatedResourcePath};
use unleash_protocol::dto::workflows_auto::{
    AutomationDataRevisionProjection, AutomationDataSource, GetAutomationDataRevisionQuery,
    ImportAutomationDataPayload, ValidateAutomationDataPayload,
};
use unleash_protocol::{
    CommandEnvelope, CommandReceipt, IpcError, QueryEnvelope, QueryResponse, ReasonCode,
    canonical_sha256,
};
use unleash_store::automations::{
    AutomationDataContent, AutomationDataRevisionCommit, AutomationDataRevisionRecord,
    AutomationMode as StoreAutomationMode, ImportAutomationDataRequest,
    ValidateAutomationDataRequest,
};
use unleash_store::{
    ProjectRecord, SnapshotProjection, StoreError, UnleashStore, WriteCriticality,
};

use super::common::{
    MAX_TEXT_REF_BYTES, ReplayCheckSpec, automation_mode_to_store, check_authority,
    check_client_upload_live_for_project_conn, check_query_resource_scope, check_replay_by_wire,
    check_write_preconditions_tx, ensure_command_scope, ensure_project_exists_conn,
    ensure_project_fk_visible, hidden_resource_ipc, hidden_resource_store, invalid_cmd_err,
    persist_wire_record_blocking, reason_cmd_err, session_allows_project, validate_bounded_text,
    validate_query_envelope_project, wire_digest_and_hex,
};
use crate::auth::AuthenticatedSession;
use crate::error::store_error_to_ipc_error;
use crate::ipc::{
    ConnectionUploadSlot, DaemonRuntimeState, UploadMemoryReservation, decode_command_payload,
    decode_query_payload, internal_ipc_error, invalid_projection, publish_command_events,
    query_projection_response, take_pending_connection_upload,
};

const MAX_PARENT_LINEAGE_DEPTH: u64 = 10_000;

/// Lecture d'une révision immuable de données (`GetAutomationDataRevision`).
pub(super) async fn query_automation_data_revision(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    query: &QueryEnvelope,
) -> Result<QueryResponse, IpcError> {
    let payload: GetAutomationDataRevisionQuery = decode_query_payload(query)?;
    validate_query_envelope_project(session, query.project_id)?;

    let rev_id_opt = clean_optional_ref(payload.data_revision_id.as_deref())?;
    let sb_id_opt = clean_optional_ref(payload.source_binding_id.as_deref())?;
    if rev_id_opt.is_none() && sb_id_opt.is_none() {
        return Err(invalid_projection());
    }

    let store = Arc::clone(&state.store);
    let allowed = session.allowed_projects.clone();
    let req_project = query.project_id;
    let snap = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        store.get_automation_data_revision_validation(
            rev_id_opt.as_deref(),
            sb_id_opt.as_deref(),
            req_project,
            allowed.as_ref(),
        )
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture révision données interrompue", None))?
    .map_err(|e| store_error_to_ipc_error(&e, None))?;

    check_query_resource_scope(session, query.project_id, Some(snap.value.project_id))?;
    let validation_report = snap.value.validation_report;
    let rec = snap.value.revision;
    let proj = AutomationDataRevisionProjection {
        data_revision_id: rec.data_revision_id,
        source_binding_id: rec.source_binding_id,
        parent_data_revision_id: rec.parent_data_revision_id,
        correction_provenance_ref: rec.correction_provenance_ref,
        schema_hash: rec.schema_hash.as_prefixed_str(),
        parser_profile_hash: rec.parser_profile_hash.as_prefixed_str(),
        content_hash: rec.content_hash,
        row_count: rec.row_count,
        validation_receipt_id: rec.validation_receipt_id,
        validation_report_id: rec.validation_report_id,
        validation_report,
        created_at_ms: rec.created_at_ms.as_i64(),
    };
    query_projection_response(
        query.request_id,
        SnapshotProjection {
            value: proj,
            cursor: snap.cursor,
        },
    )
}

fn clean_optional_ref(raw: Option<&str>) -> Result<Option<String>, IpcError> {
    match raw {
        None => Ok(None),
        Some(text) => {
            if text.len() > MAX_TEXT_REF_BYTES {
                return Err(invalid_projection());
            }
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
    }
}

/// Import immuable d'un jeu de données CSV borné RFC 4180 (`ImportAutomationData`).
pub(super) async fn cmd_import_automation_data(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let auth = check_authority(&state.store, cmd).await?;
    let payload: ImportAutomationDataPayload =
        decode_command_payload(cmd, "Payload ImportAutomationData invalide")?;
    validate_import_bounds(&payload, cid)?;
    let project_id = ensure_command_scope(session, cmd, None)?;
    let (wire_digest, record_hex) = wire_digest_and_hex(cmd)?;
    let data_revision_id = format!("dr-{record_hex}");
    let expected_ref = format!("automation-data:{data_revision_id}");
    if let Some(receipt) = check_replay_by_wire(
        state,
        session,
        cmd,
        auth,
        ReplayCheckSpec {
            expected_result_ref: Some(&expected_ref),
            expected_receipt_aggregate_id: None,
        },
    )
    .await?
    {
        return Ok(receipt);
    }

    let max_rows = parse_max_rows_limit(payload.max_rows, cid)?;
    let separator = parse_csv_profile_separator(payload.parser_profile.as_deref(), cid)?;
    let parse_profile = CsvParseProfile {
        separator,
        max_rows,
        ..CsvParseProfile::default()
    };
    let (parsed_schema, schema_hash) = parse_schema_ref_spec(payload.schema_ref.as_deref(), cid)?;
    let connection_upload = take_pending_connection_upload(&session.actor_id, cid);

    let store = Arc::clone(&state.store);
    let params_in = ImportParams {
        cid,
        req_id: cmd.request_id,
        auth,
        actor_id: session.actor_id.clone(),
        allowed_projects: session.allowed_projects.clone(),
        cmd_clone: cmd.clone(),
        wire_digest,
        project_id,
        data_revision_id,
        source: payload.source,
        connection_upload,
        sb_opt: payload.source_binding_id,
        parent_opt: payload.parent_data_revision_ref,
        corr_ref: payload.correction_provenance_ref,
        parsed_schema,
        schema_hash,
        parser_profile_name: payload
            .parser_profile
            .unwrap_or_else(|| "rfc4180".to_owned()),
        parse_profile,
    };

    let commit =
        tokio::task::spawn_blocking(move || import_automation_data_blocking(&store, params_in))
            .await
            .map_err(|_| internal_ipc_error("ImportAutomationData interrompu", Some(cid)))??;

    publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
    Ok(commit.receipt)
}

fn validate_import_bounds(
    payload: &ImportAutomationDataPayload,
    cid: CommandId,
) -> Result<(), IpcError> {
    if let Some(ref sb) = payload.source_binding_id {
        validate_bounded_text(sb, "source_binding_id", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if let Some(ref parent) = payload.parent_data_revision_ref {
        validate_bounded_text(
            parent,
            "parent_data_revision_ref",
            MAX_TEXT_REF_BYTES,
            false,
            cid,
        )?;
    }
    if let Some(ref corr) = payload.correction_provenance_ref {
        validate_bounded_text(
            corr,
            "correction_provenance_ref",
            MAX_TEXT_REF_BYTES,
            false,
            cid,
        )?;
    }
    if let Some(ref prof) = payload.parser_profile {
        validate_bounded_text(prof, "parser_profile", MAX_TEXT_REF_BYTES, false, cid)?;
    }
    if let AutomationDataSource::ResourceRef {
        resource_ref,
        snapshot_id,
    } = &payload.source
    {
        validate_bounded_text(resource_ref, "resource_ref", MAX_TEXT_REF_BYTES, false, cid)?;
        if let Some(sid) = snapshot_id {
            validate_bounded_text(sid, "snapshot_id", MAX_TEXT_REF_BYTES, false, cid)?;
        }
    }
    Ok(())
}

fn parse_max_rows_limit(max_rows: Option<u64>, cid: CommandId) -> Result<usize, IpcError> {
    match max_rows {
        Some(0) => Err(invalid_cmd_err(cid, "max_rows doit être >= 1")),
        Some(n) if n > MAX_CSV_ROWS as u64 => Err(invalid_cmd_err(
            cid,
            format!("max_rows dépasse la borne {MAX_CSV_ROWS}"),
        )),
        Some(n) => Ok(usize::try_from(n).unwrap_or(MAX_CSV_ROWS)),
        None => Ok(MAX_CSV_ROWS),
    }
}

fn parse_csv_profile_separator(
    profile: Option<&str>,
    cid: CommandId,
) -> Result<CsvSeparator, IpcError> {
    match profile {
        None | Some("rfc4180" | "csv_comma") => Ok(CsvSeparator::Comma),
        Some("csv_semicolon") => Ok(CsvSeparator::Semicolon),
        Some(_) => Err(invalid_cmd_err(cid, "parser_profile inconnu")),
    }
}

/// Reconstruit le profil de parsing CSV exact à partir de `parser_profile_hash`.
pub(super) fn parse_profile_for_hash(
    hash: Sha256Digest,
    max_rows: usize,
) -> Option<CsvParseProfile> {
    let comma_rfc = Sha256Digest::from_bytes(b"rfc4180");
    let comma_named = Sha256Digest::from_bytes(b"csv_comma");
    let semi_named = Sha256Digest::from_bytes(b"csv_semicolon");
    if hash == comma_rfc || hash == comma_named {
        Some(CsvParseProfile {
            separator: CsvSeparator::Comma,
            max_rows,
            ..CsvParseProfile::default()
        })
    } else if hash == semi_named {
        Some(CsvParseProfile {
            separator: CsvSeparator::Semicolon,
            max_rows,
            ..CsvParseProfile::default()
        })
    } else {
        None
    }
}

pub(super) fn retained_csv_schema(
    store: &UnleashStore,
    id: &str,
) -> Result<Option<CsvSchema>, StoreError> {
    let Some(bytes) = store.automation_schema_bytes(id)? else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| StoreError::StorageCorrupt("schéma CSV retenu invalide".into()))
}

fn parse_schema_ref_spec(
    schema_ref: Option<&str>,
    cid: CommandId,
) -> Result<(Option<CsvSchema>, Sha256Digest), IpcError> {
    let Some(raw) = schema_ref else {
        return Ok((
            None,
            Sha256Digest::from_bytes(b"unleash.csv.schema.default.v1"),
        ));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(invalid_cmd_err(cid, "schema_ref ne peut pas être vide"));
    }
    if trimmed.starts_with('{') {
        if raw.len() > unleash_protocol::MAX_WORKFLOW_DRAFT_BYTES {
            return Err(invalid_cmd_err(
                cid,
                "schema_ref dépasse la taille maximale autorisée",
            ));
        }
        let schema: CsvSchema = serde_json::from_str(trimmed).map_err(|_| {
            reason_cmd_err(
                cid,
                ReasonCode::AutomationInputInvalid,
                "Schéma CSV JSON invalide dans schema_ref",
            )
        })?;
        let digest = canonical_sha256(&schema)
            .map_err(|_| internal_ipc_error("Digest du schéma CSV impossible", Some(cid)))?;
        Ok((Some(schema), digest))
    } else {
        if raw.len() > MAX_TEXT_REF_BYTES {
            return Err(invalid_cmd_err(
                cid,
                "schema_ref dépasse la taille maximale autorisée",
            ));
        }
        Ok((None, Sha256Digest::from_bytes(trimmed.as_bytes())))
    }
}

struct ImportParams {
    cid: CommandId,
    req_id: RequestId,
    auth: AuthorityGeneration,
    actor_id: unleash_domain::ActorId,
    allowed_projects: Option<HashSet<ProjectId>>,
    cmd_clone: CommandEnvelope,
    wire_digest: Sha256Digest,
    project_id: ProjectId,
    data_revision_id: String,
    source: AutomationDataSource,
    connection_upload: Option<ConnectionUploadSlot>,
    sb_opt: Option<String>,
    parent_opt: Option<String>,
    corr_ref: Option<String>,
    parsed_schema: Option<CsvSchema>,
    schema_hash: Sha256Digest,
    parser_profile_name: String,
    parse_profile: CsvParseProfile,
}

struct ImportedSourceBytes {
    bytes: Vec<u8>,
    binding_kind: &'static str,
    target_ref: String,
    from_existing_live_cas: bool,
    // Maintenu en vie pendant tout le parsing CSV et l'écriture SQLite/CAS (SEC-005).
    reservation: Option<UploadMemoryReservation>,
}

fn import_automation_data_blocking(
    store: &UnleashStore,
    mut params_in: ImportParams,
) -> Result<AutomationDataRevisionCommit, IpcError> {
    let cid = params_in.cid;
    // Vérifier d'abord le mode du daemon, le gel de portée, l'existence du projet,
    // la lignée parente et le source_binding AVANT toute création de ligne ou pin CAS.
    let (revision, parent_digest) = verify_import_preconditions(store, &params_in)?;
    let project = store
        .get_project(params_in.project_id)
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    let connection_upload = params_in.connection_upload.take();
    let ImportedSourceBytes {
        bytes,
        binding_kind,
        target_ref,
        from_existing_live_cas,
        reservation: upload_reservation,
    } = read_import_source_bytes(
        store,
        &project,
        &params_in.actor_id,
        &params_in.source,
        connection_upload,
        cid,
    )?;

    let outcome = persist_imported_automation_data(
        store,
        params_in,
        PersistImportInputs {
            project_id: project.project_id,
            revision,
            parent_digest,
            bytes,
            binding_kind,
            target_ref,
            from_existing_live_cas,
        },
    );
    drop(upload_reservation);
    outcome
}

struct PersistImportInputs {
    project_id: ProjectId,
    revision: u64,
    parent_digest: Option<Sha256Digest>,
    bytes: Vec<u8>,
    binding_kind: &'static str,
    target_ref: String,
    from_existing_live_cas: bool,
}

fn persist_imported_automation_data(
    store: &UnleashStore,
    params_in: ImportParams,
    inputs: PersistImportInputs,
) -> Result<AutomationDataRevisionCommit, IpcError> {
    let PersistImportInputs {
        project_id,
        revision,
        parent_digest,
        bytes,
        binding_kind,
        target_ref,
        from_existing_live_cas,
    } = inputs;
    let cid = params_in.cid;
    let csv_rev = import_csv_revision(
        &bytes,
        &params_in.parse_profile,
        params_in.parsed_schema.as_ref(),
        revision,
        parent_digest,
    )
    .map_err(|_| {
        reason_cmd_err(
            cid,
            ReasonCode::AutomationInputInvalid,
            "Jeu de données CSV invalide pour le profil ou le schéma déclaré",
        )
    })?;

    let (source_binding_id, created_default_sb_id) = if let Some(sb) = params_in.sb_opt {
        (sb, None)
    } else {
        let id_digest = Sha256Digest::from_bytes(
            format!("{project_id}:{binding_kind}:{target_ref}").as_bytes(),
        );
        let sb_id = format!("sb-{}", id_digest.hex());
        let inserted = insert_default_source_binding_if_absent(
            store,
            &sb_id,
            params_in.project_id,
            binding_kind,
            &target_ref,
            cid,
        )?;
        let created = if inserted { Some(sb_id.clone()) } else { None };
        (sb_id, created)
    };

    let parser_profile_hash = Sha256Digest::from_bytes(params_in.parser_profile_name.as_bytes());
    let content = if from_existing_live_cas {
        AutomationDataContent::ExistingLiveObject {
            content_hash: csv_rev.source_digest,
        }
    } else {
        AutomationDataContent::RawBytes {
            bytes,
            media_type: "text/csv".to_owned(),
        }
    };
    let row_count = u64::try_from(csv_rev.rows.len()).unwrap_or(0);
    let actor_for_wire = params_in.actor_id.clone();
    let schema = params_in
        .parsed_schema
        .as_ref()
        .map(unleash_protocol::canonicalize_to_vec)
        .transpose()
        .map_err(|_| internal_ipc_error("Encodage du schéma CSV impossible", Some(cid)))?;
    let res = store.import_automation_data_with_schema(
        ImportAutomationDataRequest {
            command_id: cid,
            request_id: params_in.req_id,
            authority_generation: params_in.auth,
            actor_id: params_in.actor_id,
            data_revision_id: params_in.data_revision_id,
            source_binding_id,
            parent_data_revision_id: params_in.parent_opt,
            correction_provenance_ref: params_in.corr_ref,
            schema_hash: params_in.schema_hash,
            parser_profile_hash,
            content,
            row_count,
        },
        schema,
    );
    match res {
        Ok(commit) => {
            if !commit.replayed {
                persist_wire_record_blocking(
                    store,
                    &actor_for_wire,
                    &params_in.cmd_clone,
                    params_in.wire_digest,
                    Some(params_in.project_id),
                )
                .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;
            }
            Ok(commit)
        }
        Err(err) => {
            if let Some(sb_cleanup) = created_default_sb_id {
                cleanup_orphan_source_binding(store, sb_cleanup);
            }
            Err(store_error_to_ipc_error(&err, Some(cid)))
        }
    }
}

fn verify_import_preconditions(
    store: &UnleashStore,
    params_in: &ImportParams,
) -> Result<(u64, Option<Sha256Digest>), IpcError> {
    let cid = params_in.cid;
    let project_id = params_in.project_id;
    let auth = params_in.auth;
    let parent_opt = params_in.parent_opt.clone();
    let sb_opt = params_in.sb_opt.clone();
    let allowed = params_in.allowed_projects.clone();

    store
        .read_snapshot(
            move |conn, _| -> Result<(u64, Option<Sha256Digest>), StoreError> {
                check_write_preconditions_tx(conn, auth, Some(project_id), None, None, cid)?;
                ensure_project_exists_conn(conn, project_id)?;

                if let Some(ref sb_id) = sb_opt {
                    let row: Option<String> = conn
                        .query_row(
                            "SELECT project_id FROM source_bindings WHERE source_binding_id = ?1",
                            [sb_id],
                            |r| r.get(0),
                        )
                        .optional()?;
                    let Some(proj_s) = row else {
                        return Err(hidden_resource_store());
                    };
                    let sb_proj: ProjectId = proj_s.parse()?;
                    ensure_project_fk_visible(allowed.as_ref(), project_id, sb_proj)?;
                }

                if let Some(ref parent_id) = parent_opt {
                    let (depth, parent_hash) = walk_parent_revision_lineage(
                        conn,
                        parent_id,
                        project_id,
                        allowed.as_ref(),
                    )?;
                    let next_rev =
                        depth
                            .checked_add(1)
                            .ok_or_else(|| StoreError::InvalidArgument {
                                reason: None,
                                message: "Profondeur de lignée CSV dépassée".to_owned(),
                            })?;
                    Ok((next_rev, Some(parent_hash)))
                } else {
                    Ok((1, None))
                }
            },
        )
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

fn walk_parent_revision_lineage(
    conn: &Connection,
    parent_id: &str,
    target_project: ProjectId,
    allowed: Option<&HashSet<ProjectId>>,
) -> Result<(u64, Sha256Digest), StoreError> {
    let mut current = parent_id.to_owned();
    let mut first_hash: Option<Sha256Digest> = None;
    let mut depth: u64 = 0;
    let mut seen = BTreeSet::new();

    while depth < MAX_PARENT_LINEAGE_DEPTH {
        if !seen.insert(current.clone()) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::ContractRejected),
                message: "Cycle détecté dans la lignée des révisions CSV".to_owned(),
            });
        }
        let row: Option<(String, String, Option<String>)> = conn
            .query_row(
                "SELECT sb.project_id, adr.content_hash, adr.parent_data_revision_id
                 FROM automation_data_revisions adr
                 JOIN source_bindings sb ON sb.source_binding_id = adr.source_binding_id
                 WHERE adr.data_revision_id = ?1",
                [&current],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((proj_s, hash_s, next_parent)) = row else {
            return Err(hidden_resource_store());
        };
        let owner: ProjectId = proj_s.parse()?;
        ensure_project_fk_visible(allowed, target_project, owner)?;
        let digest: Sha256Digest = hash_s.parse()?;
        if first_hash.is_none() {
            first_hash = Some(digest);
        }
        depth += 1;
        if let Some(p) = next_parent {
            current = p;
        } else {
            let hash = first_hash.ok_or_else(|| {
                StoreError::InvariantViolation("Empreinte parente absente".to_owned())
            })?;
            return Ok((depth, hash));
        }
    }
    Err(StoreError::ContractViolation {
        reason: Some(ReasonCode::ContractRejected),
        message: "Profondeur maximale de lignée CSV dépassée".to_owned(),
    })
}

fn insert_default_source_binding_if_absent(
    store: &UnleashStore,
    sb_id: &str,
    proj_id: ProjectId,
    binding_kind: &str,
    target_ref: &str,
    cid: CommandId,
) -> Result<bool, IpcError> {
    let sb_owned = sb_id.to_owned();
    let proj_owned = proj_id.to_string();
    let kind_owned = binding_kind.to_owned();
    let target_owned = target_ref.to_owned();
    store
        .execute_in_writer_tx(WriteCriticality::Normal, move |tx, now| {
            let mode_str: String = tx.query_row(
                "SELECT mode FROM daemon_state WHERE singleton = 1",
                [],
                |r| r.get(0),
            )?;
            if !matches!(mode_str.as_str(), "ready" | "degraded") {
                return Err(StoreError::RecoveryInProgress(format!(
                    "ImportAutomationData refusé en mode '{mode_str}'"
                )));
            }
            let existing: Option<String> = tx
                .query_row(
                    "SELECT project_id FROM source_bindings WHERE source_binding_id = ?1",
                    [&sb_owned],
                    |r| r.get(0),
                )
                .optional()?;
            if existing.is_some() {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO source_bindings
                 (source_binding_id, project_id, kind, target_ref, state, revision, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, 'active', 1, ?5)",
                params![sb_owned, proj_owned, kind_owned, target_owned, now.as_i64(),],
            )?;
            Ok(true)
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

fn cleanup_orphan_source_binding(store: &UnleashStore, sb_id: String) {
    let _ = store.execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
        let mode_str: String = tx.query_row(
            "SELECT mode FROM daemon_state WHERE singleton = 1",
            [],
            |r| r.get(0),
        )?;
        if mode_str == "read_only_recovery" {
            return Ok(());
        }
        let _ = tx.execute(
            "DELETE FROM source_bindings
             WHERE source_binding_id = ?1
               AND NOT EXISTS(
                   SELECT 1 FROM automation_data_revisions WHERE source_binding_id = ?1
               )",
            [&sb_id],
        );
        Ok(())
    });
}

fn read_import_source_bytes(
    store: &UnleashStore,
    project: &ProjectRecord,
    actor_id: &unleash_domain::ActorId,
    source: &AutomationDataSource,
    connection_upload: Option<ConnectionUploadSlot>,
    cmd_id: CommandId,
) -> Result<ImportedSourceBytes, IpcError> {
    match source {
        AutomationDataSource::ProjectFile { path } => {
            let rel = ValidatedResourcePath::new(path)
                .map_err(|_| invalid_cmd_err(cmd_id, "Chemin relatif ProjectFile invalide"))?;
            let bytes = read_project_relative_file(project, rel.as_str(), cmd_id)?;
            Ok(ImportedSourceBytes {
                bytes,
                binding_kind: "project_file",
                target_ref: rel.as_str().to_owned(),
                from_existing_live_cas: false,
                reservation: None,
            })
        }
        AutomationDataSource::ClientUpload {
            byte_length,
            sha256,
        } => read_client_upload_source_bytes(
            store,
            project.project_id,
            actor_id,
            *byte_length,
            *sha256,
            connection_upload,
            cmd_id,
        ),
        AutomationDataSource::ResourceRef {
            resource_ref,
            snapshot_id,
        } => {
            let hash = resolve_connector_snapshot_hash(
                store,
                project.project_id,
                resource_ref,
                snapshot_id.as_deref(),
                cmd_id,
            )?;
            let bytes = store
                .read_verified_object_bytes(hash)
                .map_err(|e| store_error_to_ipc_error(&e, Some(cmd_id)))?;
            if bytes.len() > MAX_CSV_BYTES {
                return Err(invalid_cmd_err(
                    cmd_id,
                    "Snapshot documentaire dépasse 10 MiB",
                ));
            }
            Ok(ImportedSourceBytes {
                bytes,
                binding_kind: "connector_resource",
                target_ref: resource_ref.clone(),
                from_existing_live_cas: true,
                reservation: None,
            })
        }
        _ => Err(invalid_cmd_err(cmd_id, "Source d'import non supportée")),
    }
}

fn read_client_upload_source_bytes(
    store: &UnleashStore,
    project_id: ProjectId,
    actor_id: &unleash_domain::ActorId,
    byte_length: u64,
    sha256: Sha256Digest,
    connection_upload: Option<ConnectionUploadSlot>,
    cmd_id: CommandId,
) -> Result<ImportedSourceBytes, IpcError> {
    if byte_length > MAX_CSV_BYTES as u64 {
        return Err(invalid_cmd_err(
            cmd_id,
            "Taille de téléversement dépasse 10 MiB",
        ));
    }
    if let Some(slot) = connection_upload {
        return match slot {
            ConnectionUploadSlot::Incomplete { .. } => Err(reason_cmd_err(
                cmd_id,
                ReasonCode::ClientUploadMismatch,
                "Téléversement client segmenté incomplet pour cette commande",
            )),
            ConnectionUploadSlot::Complete {
                actor_id: slot_actor,
                command_id: slot_cmd,
                upload,
            } => {
                let (bytes, actual_sha, reservation) = upload.into_parts();
                let actual_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                if slot_actor != *actor_id
                    || slot_cmd != cmd_id
                    || actual_len != byte_length
                    || actual_sha != sha256
                {
                    return Err(reason_cmd_err(
                        cmd_id,
                        ReasonCode::ClientUploadMismatch,
                        "Longueur ou empreinte SHA-256 du téléversement client divergente",
                    ));
                }
                Ok(ImportedSourceBytes {
                    bytes,
                    binding_kind: "client_upload",
                    target_ref: sha256.as_prefixed_str(),
                    from_existing_live_cas: false,
                    reservation: Some(reservation),
                })
            }
        };
    }
    let (owned_by_project, is_live, actual_len) = store
        .read_snapshot(move |conn, _| {
            check_client_upload_live_for_project_conn(conn, sha256, project_id)
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd_id)))?;
    if !owned_by_project || !is_live || actual_len != byte_length {
        // Jamais d'oracle d'existence CAS inter-projets ni de repli hors `client_upload` (`E3`, `INV-029`).
        return Err(reason_cmd_err(
            cmd_id,
            ReasonCode::ClientUploadMismatch,
            "Téléversement client manquant ou incompatible avec ce projet",
        ));
    }
    let bytes = store.read_verified_object_bytes(sha256).map_err(|_| {
        reason_cmd_err(
            cmd_id,
            ReasonCode::ClientUploadMismatch,
            "Lecture vérifiée de l'objet téléversé échouée",
        )
    })?;
    Ok(ImportedSourceBytes {
        bytes,
        binding_kind: "client_upload",
        target_ref: sha256.as_prefixed_str(),
        from_existing_live_cas: true,
        reservation: None,
    })
}

/// Lit de façon confinée et sans TOCTOU un fichier relatif au projet.
pub(super) fn read_project_relative_file(
    project: &ProjectRecord,
    rel_path: &str,
    cmd_id: CommandId,
) -> Result<Vec<u8>, IpcError> {
    let rel = ValidatedResourcePath::new(rel_path)
        .map_err(|_| invalid_cmd_err(cmd_id, "Chemin relatif de fichier projet invalide"))?;
    let roots = collect_project_roots(project);
    if roots.is_empty() {
        return Err(reason_cmd_err(
            cmd_id,
            ReasonCode::ContractRejected,
            "Aucune racine de fichiers configurée sur le projet",
        ));
    }
    for root in roots {
        let Ok(canon_root) = std::fs::canonicalize(&root) else {
            continue;
        };
        if let Some(bytes) = try_read_under_canon_root(&canon_root, rel.as_str(), cmd_id)? {
            return Ok(bytes);
        }
    }
    Err(hidden_resource_ipc(Some(cmd_id)))
}

fn collect_project_roots(project: &ProjectRecord) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(ref primary) = project.primary_root_path {
        roots.push(PathBuf::from(primary));
    }
    for repo in &project.repositories {
        roots.push(PathBuf::from(&repo.root_path));
    }
    for src in &project.sources {
        if src.kind == "directory" || src.kind == "git" || src.kind == "document_folder" {
            roots.push(PathBuf::from(&src.path_or_uri));
        }
    }
    roots
}

fn try_read_under_canon_root(
    canon_root: &Path,
    rel_path: &str,
    cmd_id: CommandId,
) -> Result<Option<Vec<u8>>, IpcError> {
    let mut cur = canon_root.to_path_buf();
    for segment in rel_path.split('/') {
        cur.push(segment);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(invalid_cmd_err(
                        cmd_id,
                        "Lien symbolique interdit dans les fichiers projet",
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => {
                return Err(invalid_cmd_err(
                    cmd_id,
                    "Impossible d'inspecter le chemin du fichier projet",
                ));
            }
        }
    }
    let Ok(canon_file) = std::fs::canonicalize(&cur) else {
        return Ok(None);
    };
    let Ok(rel_canon) = canon_file.strip_prefix(canon_root) else {
        return Err(invalid_cmd_err(
            cmd_id,
            "Le chemin résolu sort de la racine projet autorisée",
        ));
    };
    if has_forbidden_path_component(rel_canon) {
        return Err(invalid_cmd_err(
            cmd_id,
            "Chemin résolu interdit (.claude/ ou .env*)",
        ));
    }
    let file = std::fs::File::open(&canon_file)
        .map_err(|_| invalid_cmd_err(cmd_id, "Fichier projet illisible"))?;
    let meta = file
        .metadata()
        .map_err(|_| invalid_cmd_err(cmd_id, "Métadonnées du fichier projet illisibles"))?;
    if !meta.is_file() {
        return Err(invalid_cmd_err(cmd_id, "La cible n'est pas un fichier"));
    }
    if meta.len() > MAX_CSV_BYTES as u64 {
        return Err(invalid_cmd_err(
            cmd_id,
            "Fichier CSV dépasse la limite de 10 MiB",
        ));
    }
    let mut buf = Vec::new();
    let limit = u64::try_from(MAX_CSV_BYTES)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|_| invalid_cmd_err(cmd_id, "Échec lecture fichier projet"))?;
    if buf.len() > MAX_CSV_BYTES {
        return Err(invalid_cmd_err(
            cmd_id,
            "Fichier CSV dépasse la limite de 10 MiB",
        ));
    }
    Ok(Some(buf))
}

fn has_forbidden_path_component(rel_path: &Path) -> bool {
    rel_path.components().any(|comp| {
        if let Component::Normal(part) = comp {
            let s = part.to_string_lossy().to_ascii_lowercase();
            s == ".claude" || s.starts_with(".claude.") || s.starts_with(".env")
        } else {
            false
        }
    })
}

fn resolve_connector_snapshot_hash(
    store: &UnleashStore,
    project_id: ProjectId,
    resource_ref: &str,
    snapshot_id: Option<&str>,
    cmd_id: CommandId,
) -> Result<Sha256Digest, IpcError> {
    let proj_str = project_id.to_string();
    let res_ref = resource_ref.to_owned();
    let snap_opt = snapshot_id.map(ToOwned::to_owned);
    store
        .read_snapshot(move |conn, _| -> Result<Sha256Digest, StoreError> {
            let row: Option<(String, String, String)> = if let Some(ref sid) = snap_opt {
                conn.query_row(
                    "SELECT crs.content_hash, crs.capture_consistency, cr.access_state
                     FROM connector_resource_snapshots crs
                     JOIN connector_resources cr ON cr.resource_id = crs.resource_id
                     JOIN connector_assignments ca ON ca.resource_id = cr.resource_id
                     WHERE crs.snapshot_id = ?1
                       AND (crs.resource_id = ?2 OR cr.provider_object_id = ?2)
                       AND ca.owner_type = 'project' AND ca.owner_id = ?3 AND ca.state = 'active'
                     LIMIT 1",
                    params![sid, res_ref, proj_str],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
            } else {
                conn.query_row(
                    "SELECT crs.content_hash, crs.capture_consistency, cr.access_state
                     FROM connector_resource_snapshots crs
                     JOIN connector_resources cr ON cr.resource_id = crs.resource_id
                     JOIN connector_assignments ca ON ca.resource_id = cr.resource_id
                     WHERE (crs.resource_id = ?1 OR cr.provider_object_id = ?1)
                       AND ca.owner_type = 'project' AND ca.owner_id = ?2 AND ca.state = 'active'
                     ORDER BY crs.observed_at_ms DESC
                     LIMIT 1",
                    params![res_ref, proj_str],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
            };
            let Some((hash_str, consistency, access_state)) = row else {
                return Err(hidden_resource_store());
            };
            if access_state != "accessible" {
                return Err(StoreError::ScopeDenied {
                    reason: Some(ReasonCode::AccessDenied),
                    message: "Accès ressource connecteur refusé".to_owned(),
                });
            }
            if consistency != "immutable_version_coherent" {
                return Err(StoreError::ContractViolation {
                    reason: Some(ReasonCode::ContractRejected),
                    message: "Snapshot connecteur non cohérent pour import déterministe".to_owned(),
                });
            }
            Ok(hash_str.parse()?)
        })
        .map_err(|e| store_error_to_ipc_error(&e, Some(cmd_id)))
}

struct ValidateDataCommitSpec {
    auth: AuthorityGeneration,
    wire_digest: Sha256Digest,
    evaluation_report_id: String,
    store_mode: StoreAutomationMode,
    payload: ValidateAutomationDataPayload,
    ctx: ValidateDataContext,
}

/// Validation statique déterministe (`model_policy=forbidden`) d'une révision de données (`ValidateAutomationData`).
pub(super) async fn cmd_validate_automation_data(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let auth = check_authority(&state.store, cmd).await?;
    let payload: ValidateAutomationDataPayload =
        decode_command_payload(cmd, "Payload ValidateAutomationData invalide")?;
    validate_bounded_text(
        &payload.data_revision_id,
        "data_revision_id",
        MAX_TEXT_REF_BYTES,
        false,
        cid,
    )?;
    validate_bounded_text(
        &payload.automation_version_id,
        "automation_version_id",
        MAX_TEXT_REF_BYTES,
        false,
        cid,
    )?;
    if let Some(ref params_map) = payload.parameters {
        let param_bytes = serde_json::to_vec(params_map)
            .map_err(|_| invalid_cmd_err(cid, "Paramètres de validation non sérialisables"))?;
        if param_bytes.len() > unleash_protocol::MAX_WORKFLOW_DRAFT_BYTES {
            return Err(invalid_cmd_err(
                cid,
                "Paramètres de validation dépassent la taille maximale",
            ));
        }
    }

    let (wire_digest, record_hex) = wire_digest_and_hex(cmd)?;
    let evaluation_report_id = format!("aer-data-{record_hex}");
    let expected_ref = format!("evaluation-report:{evaluation_report_id}");
    if let Some(receipt) = check_replay_by_wire(
        state,
        session,
        cmd,
        auth,
        ReplayCheckSpec {
            expected_result_ref: Some(&expected_ref),
            expected_receipt_aggregate_id: None,
        },
    )
    .await?
    {
        return Ok(receipt);
    }

    let store_mode = automation_mode_to_store(payload.automation_mode).ok_or_else(|| {
        reason_cmd_err(
            cid,
            ReasonCode::AutomationModePolicyMismatch,
            "Mode d'automatisation non supporté",
        )
    })?;
    let ctx = load_validate_data_context(
        &state.store,
        session,
        cmd,
        &payload.data_revision_id,
        &payload.automation_version_id,
        store_mode,
    )
    .await?;

    ensure_command_scope(session, cmd, Some(ctx.owner_proj))?;
    if ctx.dr.validation_report_id.is_some() {
        return Err(reason_cmd_err(
            cid,
            ReasonCode::TerminalImmutable,
            "La révision de données possède déjà un validation_report_id immuable",
        ));
    }

    commit_validate_automation_data(
        state,
        session,
        cmd,
        ValidateDataCommitSpec {
            auth,
            wire_digest,
            evaluation_report_id,
            store_mode,
            payload,
            ctx,
        },
    )
    .await
}

async fn commit_validate_automation_data(
    state: &Arc<DaemonRuntimeState>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    spec: ValidateDataCommitSpec,
) -> Result<CommandReceipt, IpcError> {
    let cid = cmd.command_id;
    let ValidateDataCommitSpec {
        auth,
        wire_digest,
        evaluation_report_id,
        store_mode,
        payload,
        ctx,
    } = spec;
    let mut parse_profile = parse_profile_for_hash(ctx.dr.parser_profile_hash, MAX_CSV_ROWS)
        .ok_or_else(|| {
            reason_cmd_err(
                cid,
                ReasonCode::AutomationInputInvalid,
                "Profil de parsing de la révision inconnu ou non déterministe",
            )
        })?;
    let csv_schema = apply_validate_parameters(
        &mut parse_profile,
        ctx.av_doc.as_ref(),
        payload.parameters.as_ref(),
        cid,
    )?;

    // Validation déterministe pure (model_policy = forbidden) sans aucun appel modèle.
    let csv_rev = import_csv_revision(&ctx.csv_bytes, &parse_profile, csv_schema.as_ref(), 1, None)
        .map_err(|_| {
            reason_cmd_err(
                cid,
                ReasonCode::AutomationInputInvalid,
                "Données CSV incompatibles avec le profil, le schéma ou les paramètres",
            )
        })?;

    let required_checks = json!({
        "schema_version": 1,
        "automation_version_id": payload.automation_version_id,
        "automation_mode": store_mode.as_str(),
        "model_policy": "forbidden",
        "separator": parse_profile.separator.as_str(),
        "max_rows": parse_profile.max_rows,
        "row_count": csv_rev.rows.len(),
        "headers": csv_rev.headers,
        "row_id_column": csv_schema.as_ref().and_then(|s| s.row_id_column.as_deref()),
        "normalized_digest": csv_rev.normalized_digest.as_prefixed_str(),
        "parameters": payload.parameters,
    });
    let report_content_hash = canonical_sha256(&required_checks)
        .map_err(|_| internal_ipc_error("Digest validation données impossible", Some(cid)))?;

    let req = ValidateAutomationDataRequest {
        command_id: cid,
        request_id: cmd.request_id,
        authority_generation: auth,
        actor_id: session.actor_id.clone(),
        data_revision_id: payload.data_revision_id,
        evaluation_report_id,
        required_checks,
        judge_policy: "deterministic.csv.v1".to_owned(),
        result: "valid".to_owned(),
        report_content_hash,
    };
    let store_exec = Arc::clone(&state.store);
    let actor_for_wire = session.actor_id.clone();
    let cmd_clone = cmd.clone();
    let owner_proj = ctx.owner_proj;
    let commit = tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let res = store_exec.validate_automation_data(req)?;
        if !res.replayed {
            persist_wire_record_blocking(
                &store_exec,
                &actor_for_wire,
                &cmd_clone,
                wire_digest,
                Some(owner_proj),
            )?;
        }
        Ok(res)
    })
    .await
    .map_err(|_| internal_ipc_error("Validation données automatisation interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))?;

    publish_command_events(state, &commit.receipt, 1, !commit.replayed, false).await;
    Ok(commit.receipt)
}

struct ValidateDataContext {
    owner_proj: ProjectId,
    dr: AutomationDataRevisionRecord,
    csv_bytes: Vec<u8>,
    av_doc: Option<Value>,
}

async fn load_validate_data_context(
    store: &Arc<UnleashStore>,
    session: &AuthenticatedSession,
    cmd: &CommandEnvelope,
    data_revision_id: &str,
    automation_version_id: &str,
    store_mode: StoreAutomationMode,
) -> Result<ValidateDataContext, IpcError> {
    let cid = cmd.command_id;
    if let Some(req_pid) = cmd.project_id {
        if req_pid.as_uuid().is_nil() {
            return Err(invalid_cmd_err(cid, "project_id nul interdit"));
        }
        if !session_allows_project(session, req_pid) {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::AccessDenied,
                "Projet hors du périmètre autorisé",
            ));
        }
    }
    let store_ref = Arc::clone(store);
    let dr_id = data_revision_id.to_owned();
    let av_id = automation_version_id.to_owned();
    let allowed = session.allowed_projects.clone();
    let cmd_proj = cmd.project_id;
    tokio::task::spawn_blocking(move || -> Result<_, StoreError> {
        let dr_row: Option<(String,)> = store_ref.read_snapshot({
            let dr_key = dr_id.clone();
            move |conn, _| {
                conn.query_row(
                    "SELECT sb.project_id
                     FROM automation_data_revisions adr
                     JOIN source_bindings sb ON sb.source_binding_id = adr.source_binding_id
                     WHERE adr.data_revision_id = ?1",
                    [&dr_key],
                    |r| Ok((r.get::<_, String>(0)?,)),
                )
                .optional()
                .map_err(StoreError::from_rusqlite)
            }
        })?;
        let Some((sb_proj_str,)) = dr_row else {
            return Err(hidden_resource_store());
        };
        let sb_proj: ProjectId = sb_proj_str.parse()?;
        if allowed.as_ref().is_some_and(|set| !set.contains(&sb_proj)) {
            return Err(hidden_resource_store());
        }
        if cmd_proj.is_some_and(|p| p != sb_proj) {
            return Err(StoreError::ScopeDenied {
                reason: Some(ReasonCode::AccessDenied),
                message: "Révision de données rattachée à un autre projet".to_owned(),
            });
        }
        let dr = store_ref.get_automation_data_revision(&dr_id)?.value;

        let av_exists: bool = store_ref.read_snapshot({
            let av_key = av_id.clone();
            move |conn, _| {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM automation_versions WHERE automation_version_id = ?1)",
                    [&av_key],
                    |r| r.get(0),
                )
                .map_err(StoreError::from_rusqlite)
            }
        })?;
        if !av_exists {
            return Err(hidden_resource_store());
        }
        let av = store_ref.get_automation_version(&av_id)?.value;
        if av.scope_kind == "project" {
            let av_proj: ProjectId = av.scope_owner_key.parse()?;
            ensure_project_fk_visible(allowed.as_ref(), sb_proj, av_proj)?;
        }
        if av.publication_state == "revoked" {
            return Err(StoreError::CapabilityDenied {
                reason: ReasonCode::DefinitionRevoked,
                message: "Version d'automatisation révoquée".to_owned(),
            });
        }
        if !av.modes.iter().any(|m| m.automation_mode == store_mode) {
            return Err(StoreError::ContractViolation {
                reason: Some(ReasonCode::AutomationModePolicyMismatch),
                message: "Mode non publié sur la version d'automatisation".to_owned(),
            });
        }
        let csv_bytes = store_ref.read_verified_object_bytes(dr.content_hash)?;
        let av_doc = store_ref
            .read_verified_object_bytes(av.content_hash)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        Ok(ValidateDataContext {
            owner_proj: sb_proj,
            dr,
            csv_bytes,
            av_doc,
        })
    })
    .await
    .map_err(|_| internal_ipc_error("Lecture validation données interrompue", Some(cid)))?
    .map_err(|e| store_error_to_ipc_error(&e, Some(cid)))
}

fn apply_validate_parameters(
    profile: &mut CsvParseProfile,
    av_doc: Option<&Value>,
    payload_params: Option<&Map<String, Value>>,
    cid: CommandId,
) -> Result<Option<CsvSchema>, IpcError> {
    let template_params = av_doc
        .and_then(|v| v.get("parameters"))
        .and_then(Value::as_object);

    if let Some(tpl) = template_params {
        apply_separator_constraint(profile, tpl.get("separator"), cid)?;
        apply_max_rows_constraint(profile, tpl.get("max_items"), cid)?;
        if let Some(raw) = tpl.get("max_bytes") {
            let bytes = raw
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .filter(|v| (1..=MAX_CSV_BYTES).contains(v))
                .ok_or_else(|| {
                    reason_cmd_err(
                        cid,
                        ReasonCode::AutomationInputInvalid,
                        "max_bytes hors bornes",
                    )
                })?;
            profile.max_bytes = profile.max_bytes.min(bytes);
        }
    }
    if let Some(p) = payload_params {
        apply_separator_constraint(profile, p.get("separator"), cid)?;
        apply_max_rows_constraint(
            profile,
            p.get("max_rows").or_else(|| p.get("max_items")),
            cid,
        )?;
    }

    build_validate_csv_schema(template_params, payload_params, cid)
}

fn apply_separator_constraint(
    profile: &mut CsvParseProfile,
    val_opt: Option<&Value>,
    cid: CommandId,
) -> Result<(), IpcError> {
    let Some(val) = val_opt else {
        return Ok(());
    };
    let Some(raw) = val.as_str() else {
        return Err(reason_cmd_err(
            cid,
            ReasonCode::AutomationInputInvalid,
            "Paramètre separator invalide",
        ));
    };
    let expected_sep = match raw {
        "comma" | "," | "rfc4180" | "csv_comma" => CsvSeparator::Comma,
        "semicolon" | ";" | "csv_semicolon" => CsvSeparator::Semicolon,
        _ => {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::AutomationInputInvalid,
                "Séparateur CSV non supporté",
            ));
        }
    };
    if profile.separator != expected_sep {
        return Err(reason_cmd_err(
            cid,
            ReasonCode::AutomationInputInvalid,
            "Séparateur CSV diverge du profil de la révision de données",
        ));
    }
    Ok(())
}

fn apply_max_rows_constraint(
    profile: &mut CsvParseProfile,
    val_opt: Option<&Value>,
    cid: CommandId,
) -> Result<(), IpcError> {
    let Some(val) = val_opt else {
        return Ok(());
    };
    let Some(limit) = val.as_u64() else {
        return Err(reason_cmd_err(
            cid,
            ReasonCode::AutomationInputInvalid,
            "Paramètre max_rows/max_items invalide",
        ));
    };
    if limit == 0 || limit > MAX_CSV_ROWS as u64 {
        return Err(reason_cmd_err(
            cid,
            ReasonCode::AutomationInputInvalid,
            "Paramètre max_rows/max_items hors bornes",
        ));
    }
    let as_usize = usize::try_from(limit).unwrap_or(MAX_CSV_ROWS);
    profile.max_rows = profile.max_rows.min(as_usize);
    Ok(())
}

fn build_validate_csv_schema(
    template_params: Option<&Map<String, Value>>,
    payload_params: Option<&Map<String, Value>>,
    cid: CommandId,
) -> Result<Option<CsvSchema>, IpcError> {
    if let Some(raw_cols) = payload_params.and_then(|p| p.get("columns")) {
        let cols: Vec<CsvColumnSchema> =
            serde_json::from_value(raw_cols.clone()).map_err(|_| {
                reason_cmd_err(
                    cid,
                    ReasonCode::AutomationInputInvalid,
                    "Spécification de colonnes CSV invalide",
                )
            })?;
        let row_id_column = payload_params
            .and_then(|p| p.get("row_id_column"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        return Ok(Some(CsvSchema {
            columns: cols,
            row_id_column,
        }));
    }

    let mut columns = Vec::new();
    let mut seen = BTreeSet::new();
    let mut row_id_column = None;

    for (params, from_template) in [(template_params, true), (payload_params, false)] {
        let Some(source) = params else { continue };
        if let Some(rk) = source.get("row_id_column").and_then(Value::as_str) {
            row_id_column = Some(rk.to_owned());
        }
        if let Some(jk) = source.get("join_key").and_then(Value::as_str)
            && seen.insert(jk.to_owned())
        {
            let unique = match source.get("duplicate_policy").and_then(Value::as_str) {
                Some(policy) => policy == "block",
                None => from_template,
            };
            columns.push(CsvColumnSchema {
                name: jk.to_owned(),
                column_type: ColumnType::IdentifierString,
                required: true,
                unique,
            });
        }
        push_named_columns(
            source.get("amount_columns"),
            ColumnType::IntegerMinorUnits,
            true,
            &mut seen,
            &mut columns,
            cid,
        )?;
        push_named_columns(
            source.get("required_columns"),
            ColumnType::Text,
            true,
            &mut seen,
            &mut columns,
            cid,
        )?;
        push_named_columns(
            source.get("compare_columns"),
            ColumnType::Text,
            false,
            &mut seen,
            &mut columns,
            cid,
        )?;
    }

    if columns.is_empty() && row_id_column.is_none() {
        Ok(None)
    } else {
        Ok(Some(CsvSchema {
            columns,
            row_id_column,
        }))
    }
}

fn push_named_columns(
    val_opt: Option<&Value>,
    column_type: ColumnType,
    required: bool,
    seen: &mut BTreeSet<String>,
    out: &mut Vec<CsvColumnSchema>,
    cid: CommandId,
) -> Result<(), IpcError> {
    let Some(val) = val_opt else {
        return Ok(());
    };
    let Some(arr) = val.as_array() else {
        return Err(reason_cmd_err(
            cid,
            ReasonCode::AutomationInputInvalid,
            "Liste de colonnes attendue sous forme de tableau JSON",
        ));
    };
    for item in arr {
        let Some(name) = item.as_str() else {
            return Err(reason_cmd_err(
                cid,
                ReasonCode::AutomationInputInvalid,
                "Nom de colonne invalide dans les paramètres",
            ));
        };
        if seen.insert(name.to_owned()) {
            out.push(CsvColumnSchema {
                name: name.to_owned(),
                column_type,
                required,
                unique: false,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use unleash_domain::{ActorId, ProjectId, RequestId, Revision};
    use unleash_protocol::{ClientKind, ClientUploadSegment, ProtocolVersion};
    use unleash_testkit::local_test_dir;

    use super::*;
    use crate::auth::{AuthenticatedSession, Capability};
    use crate::ipc::{CLIENT_UPLOAD_TTL, ConnectionUploads, UploadMemoryBudget};

    fn upload_test_session(actor_ref: &str) -> AuthenticatedSession {
        let mut capabilities = HashSet::new();
        capabilities.insert(Capability::Administer);
        capabilities.insert(Capability::ManageProjects);
        AuthenticatedSession {
            peer_creds: unleash_platform::PeerCredentials {
                uid: 1000,
                gid: 1000,
                pid: Some(42),
            },
            client_kind: ClientKind::Cli,
            actor_ref: actor_ref.to_owned(),
            actor_id: ActorId::new(actor_ref).unwrap(),
            capabilities,
            allowed_projects: None,
        }
    }

    fn test_import_params(
        auth: AuthorityGeneration,
        session: &AuthenticatedSession,
        project_id: ProjectId,
        cid: CommandId,
        bytes: &[u8],
        slot: ConnectionUploadSlot,
    ) -> ImportParams {
        let sha256 = Sha256Digest::from_bytes(bytes);
        let cmd_clone = CommandEnvelope {
            protocol_version: ProtocolVersion,
            request_id: RequestId::from_u128(0x5EC5_0001),
            command_id: cid,
            authority_generation: auth,
            actor_ref: Some(session.actor_ref.clone()),
            project_id: Some(project_id),
            aggregate_id: cid.as_uuid(),
            expected_revision: Revision::INITIAL,
            command_type: String::from("ImportAutomationData"),
            payload: match json!({
                "source": {
                    "kind": "client_upload",
                    "byte_length": bytes.len(),
                    "sha256": sha256
                }
            }) {
                Value::Object(map) => map,
                _ => Map::new(),
            },
        };
        let (wire_digest, record_hex) = wire_digest_and_hex(&cmd_clone).unwrap();
        ImportParams {
            cid,
            req_id: cmd_clone.request_id,
            auth,
            actor_id: session.actor_id.clone(),
            allowed_projects: None,
            cmd_clone,
            wire_digest,
            project_id,
            data_revision_id: format!("dr-{record_hex}"),
            source: AutomationDataSource::ClientUpload {
                byte_length: u64::try_from(bytes.len()).unwrap(),
                sha256,
            },
            connection_upload: Some(slot),
            sb_opt: None,
            parent_opt: None,
            corr_ref: None,
            parsed_schema: None,
            schema_hash: Sha256Digest::from_bytes(b"unleash.csv.schema.default.v1"),
            parser_profile_name: String::from("rfc4180"),
            parse_profile: CsvParseProfile::default(),
        }
    }

    fn csv_import_store(
        label: &str,
    ) -> (
        tempfile::TempDir,
        Arc<UnleashStore>,
        AuthenticatedSession,
        ProjectId,
        AuthorityGeneration,
    ) {
        let dir = local_test_dir(label).unwrap();
        let store =
            Arc::new(UnleashStore::open(unleash_store::StoreConfig::new(dir.path())).unwrap());
        let auth = store.active_authority_generation().unwrap();
        let session = upload_test_session("uid:1000");
        store
            .register_principal(&session.actor_ref, "user", session.actor_id.as_str())
            .unwrap();
        let project_id = ProjectId::from_u128(0x5EC5_1001);
        store
            .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
                tx.execute(
                    "INSERT INTO projects (project_id, name, weight, state, revision, created_at_ms)
                     VALUES (?1, 'sec005', 1, 'active', 0, ?2)",
                    params![project_id.to_string(), now.as_i64()],
                )?;
                Ok(())
            })
            .unwrap();

        (dir, store, session, project_id, auth)
    }

    #[test]
    fn t_f019_m16_followup_schema_retained_with_import() {
        let (_dir, store, session, project_id, auth) = csv_import_store("m16-schema");
        let bytes = b"id,qty\ninvoice-a,2\n";
        let cid = CommandId::from_u128(0x5ec5_4001);
        let mut uploads = ConnectionUploads::new(
            session.actor_id.clone(),
            UploadMemoryBudget::new(1024),
            CLIENT_UPLOAD_TTL,
        );
        let now = Instant::now();
        uploads
            .push_segment(
                &session,
                &ClientUploadSegment::from_bytes(cid, 0, 1, 0, bytes).unwrap(),
                now,
            )
            .unwrap();
        let slot = uploads
            .take_for_command(&session.actor_id, cid, now)
            .unwrap();
        let mut params = test_import_params(auth, &session, project_id, cid, bytes, slot);
        (params.parsed_schema, params.schema_hash) =
            parse_schema_ref_spec(Some(r#"{"columns":[],"row_id_column":"id"}"#), cid).unwrap();
        let commit = import_automation_data_blocking(&store, params).unwrap();
        let schema = retained_csv_schema(&store, &commit.revision.data_revision_id)
            .unwrap()
            .unwrap();
        assert_eq!(schema.row_id_column.as_deref(), Some("id"));
    }

    #[test]
    fn sec005_upload_memory_reservation_held_across_parse_and_sqlite_persistence_and_released_on_drop()
     {
        let (_dir, store, session, project_id, auth) = csv_import_store("sec005-upload-budget");
        let csv_bytes = b"id,amount\n1,42\n";
        let budget = UploadMemoryBudget::new(20);
        let mut uploads =
            ConnectionUploads::new(session.actor_id.clone(), budget.clone(), CLIENT_UPLOAD_TTL);
        let now = Instant::now();
        let cid_ok = CommandId::from_u128(0x5EC5_2001);
        let seg0 = ClientUploadSegment::from_bytes(cid_ok, 0, 2, 0, &csv_bytes[..7]).unwrap();
        let seg1 = ClientUploadSegment::from_bytes(cid_ok, 1, 2, 7, &csv_bytes[7..]).unwrap();
        uploads.push_segment(&session, &seg0, now).unwrap();
        uploads.push_segment(&session, &seg1, now).unwrap();
        assert_eq!(budget.assembled_upload_bytes_reserved(), csv_bytes.len());

        let slot = uploads
            .take_for_command(&session.actor_id, cid_ok, now)
            .unwrap();
        assert_eq!(budget.assembled_upload_bytes_reserved(), csv_bytes.len());

        let (writer_entered_tx, writer_entered_rx) = mpsc::channel();
        let (writer_release_tx, writer_release_rx) = mpsc::channel();
        let hold_store = Arc::clone(&store);
        let holder = std::thread::spawn(move || {
            let _ = hold_store.execute_in_writer_tx(WriteCriticality::Normal, move |_, _| {
                let _ = writer_entered_tx.send(());
                let _ = writer_release_rx.recv_timeout(Duration::from_secs(10));
                Ok(())
            });
        });
        writer_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap();

        let params_ok = test_import_params(auth, &session, project_id, cid_ok, csv_bytes, slot);
        let import_store = Arc::clone(&store);
        let importer =
            std::thread::spawn(move || import_automation_data_blocking(&import_store, params_ok));

        // Give importer time to pass CSV parsing and block inside SQLite persistence.
        let mut conn2 =
            ConnectionUploads::new(session.actor_id.clone(), budget.clone(), CLIENT_UPLOAD_TTL);
        let cid_competing = CommandId::from_u128(0x5EC5_2002);
        let seg_big =
            ClientUploadSegment::from_bytes(cid_competing, 0, 1, 0, b"1234567890").unwrap();
        let wait_deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < wait_deadline {
            assert_eq!(
                budget.assembled_upload_bytes_reserved(),
                csv_bytes.len(),
                "SEC-005: upload reservation dropped before SQLite persistence completed!"
            );
            if conn2.push_segment(&session, &seg_big, now).is_ok() {
                let _ = writer_release_tx.send(());
                let _ = holder.join();
                panic!(
                    "SEC-005: competing upload succeeded because first upload reservation dropped early"
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let backpressure_err = conn2.push_segment(&session, &seg_big, now).unwrap_err();
        assert_eq!(backpressure_err.reason_code, Some(ReasonCode::Backpressure));

        writer_release_tx.send(()).unwrap();
        holder.join().unwrap();
        let commit = importer.join().unwrap().unwrap();
        assert!(!commit.replayed);
        assert_eq!(
            budget.assembled_upload_bytes_reserved(),
            0,
            "budget must return strictly to 0 after SQLite persistence finishes"
        );

        // Error path (malformed CSV) must also hold across rejection and release strictly to 0.
        let bad_csv = b"id,id\n1,2\n";
        let cid_bad = CommandId::from_u128(0x5EC5_2003);
        let seg_bad = ClientUploadSegment::from_bytes(cid_bad, 0, 1, 0, bad_csv).unwrap();
        conn2.push_segment(&session, &seg_bad, now).unwrap();
        assert_eq!(budget.assembled_upload_bytes_reserved(), bad_csv.len());
        let bad_slot = conn2
            .take_for_command(&session.actor_id, cid_bad, now)
            .unwrap();
        let params_bad = test_import_params(auth, &session, project_id, cid_bad, bad_csv, bad_slot);
        let bad_err = import_automation_data_blocking(&store, params_bad).unwrap_err();
        assert_eq!(
            bad_err.reason_code,
            Some(ReasonCode::AutomationInputInvalid)
        );
        assert_eq!(budget.assembled_upload_bytes_reserved(), 0);

        Arc::into_inner(store).unwrap().shutdown().unwrap();
    }

    #[test]
    fn default_source_binding_insert_rejects_draining_and_read_only_recovery() {
        let dir = local_test_dir("fun001-source-binding-mode-guard").unwrap();
        let store =
            Arc::new(UnleashStore::open(unleash_store::StoreConfig::new(dir.path())).unwrap());
        let project_id = ProjectId::from_u128(0x5EC5_3001);
        store
            .execute_in_writer_tx(WriteCriticality::Critical, move |tx, now| {
                tx.execute(
                    "INSERT INTO projects (project_id, name, weight, state, revision, created_at_ms)
                     VALUES (?1, 'mode-guard', 1, 'active', 0, ?2)",
                    params![project_id.to_string(), now.as_i64()],
                )?;
                Ok(())
            })
            .unwrap();

        for mode_str in ["draining", "read_only_recovery"] {
            let mode_owned = mode_str.to_owned();
            store
                .execute_in_writer_tx(WriteCriticality::Critical, move |tx, _| {
                    tx.execute(
                        "UPDATE daemon_state SET mode = ?1 WHERE singleton = 1",
                        [&mode_owned],
                    )?;
                    Ok(())
                })
                .unwrap();

            let sb_id = format!("sb-mode-{mode_str}");
            let cid = CommandId::from_u128(0x5EC5_3002);
            let err = insert_default_source_binding_if_absent(
                &store,
                &sb_id,
                project_id,
                "project_file",
                "data/in.csv",
                cid,
            )
            .unwrap_err();
            assert_eq!(
                err.reason_code,
                Some(ReasonCode::RecoveryInProgress),
                "mode '{mode_str}' must reject default source_binding insert"
            );
            let row_cnt: i64 = store
                .read_snapshot(|conn, _| {
                    Ok(conn.query_row("SELECT COUNT(*) FROM source_bindings", [], |r| r.get(0))?)
                })
                .unwrap();
            assert_eq!(row_cnt, 0);
        }

        Arc::into_inner(store).unwrap().shutdown().unwrap();
    }

    /// FIAB-240 : la validation préalable reporte la borne `max_bytes` du modèle de rapprochement.
    #[test]
    fn fiab_240_prevalidation_enforces_template_max_bytes_limit() {
        use unleash_harness::engine::automation::{
            ModelDispatchGate, NullModelPort,
            replay::{ReconcileCsvConfig, execute_reconcile_csv},
        };
        use unleash_harness::templates::{
            GuidedTemplateId, GuidedTemplateParams, validate_template_params,
        };

        let data = b"id,minor\n01,123\n";
        let cid = CommandId::from_u128(0x202_0240);
        for max_bytes in [data.len() + 1, data.len(), data.len() - 1] {
            let params = json!({
                "left_source": "a.csv",
                "right_source": "b.csv",
                "join_key": "id",
                "amount_columns": ["minor"],
                "max_bytes": max_bytes,
            });
            let GuidedTemplateParams::ReconcileCsv(parsed) =
                validate_template_params(GuidedTemplateId::ReconcileCsv, &params).unwrap()
            else {
                panic!("ReconcileCsv expected");
            };
            let mut profile = CsvParseProfile::default();
            let doc = json!({"template_id": "template.reconcile-csv", "parameters": params});
            let schema = apply_validate_parameters(&mut profile, Some(&doc), None, cid).unwrap();
            let pre_ok = import_csv_revision(data, &profile, schema.as_ref(), 1, None).is_ok();
            let cfg = ReconcileCsvConfig {
                left_profile: CsvParseProfile::default(),
                right_profile: CsvParseProfile::default(),
                join_key: parsed.join_key,
                compare_columns: parsed.compare_columns,
                amount_columns: parsed.amount_columns,
                duplicate_policy: parsed.duplicate_policy,
                max_items: usize::try_from(parsed.max_items).unwrap(),
                max_bytes: parsed.max_bytes,
                max_steps: 50_000,
            };
            let mut port = NullModelPort;
            let mut gate = ModelDispatchGate::forbidden(&mut port);
            let run_ok = execute_reconcile_csv(data, data, &cfg, &mut gate).is_ok();
            assert_eq!(gate.dispatch_count(), 0);
            assert_eq!(
                (pre_ok, run_ok),
                (data.len() <= max_bytes, data.len() <= max_bytes)
            );
        }
    }

    /// FIAB-241 : une politique `duplicate_policy` omise dans le modèle équivaut à `block` dès la prévalidation.
    #[test]
    fn fiab_241_prevalidation_enforces_default_block_join_policy() {
        use unleash_harness::engine::automation::{
            ModelDispatchGate, NullModelPort,
            replay::{ReconcileCsvConfig, execute_reconcile_csv},
        };
        use unleash_harness::templates::{
            GuidedTemplateId, GuidedTemplateParams, validate_template_params,
        };

        let data = b"id,minor\n01,10\n01,20\n";
        let cid = CommandId::from_u128(0x202_0241);
        for (policy, expected_accept) in [
            (Some("report"), true),
            (Some("block"), false),
            (None, false),
        ] {
            let mut params = json!({
                "left_source": "a.csv",
                "right_source": "b.csv",
                "join_key": "id",
                "amount_columns": ["minor"],
            });
            if let Some(p) = policy {
                params["duplicate_policy"] = json!(p);
            }
            let GuidedTemplateParams::ReconcileCsv(parsed) =
                validate_template_params(GuidedTemplateId::ReconcileCsv, &params).unwrap()
            else {
                panic!("ReconcileCsv expected");
            };
            let mut profile = CsvParseProfile::default();
            let doc = json!({"template_id": "template.reconcile-csv", "parameters": params});
            let schema = apply_validate_parameters(&mut profile, Some(&doc), None, cid).unwrap();
            let pre_ok = import_csv_revision(data, &profile, schema.as_ref(), 1, None).is_ok();
            let cfg = ReconcileCsvConfig {
                left_profile: CsvParseProfile::default(),
                right_profile: CsvParseProfile::default(),
                join_key: parsed.join_key,
                compare_columns: parsed.compare_columns,
                amount_columns: parsed.amount_columns,
                duplicate_policy: parsed.duplicate_policy,
                max_items: usize::try_from(parsed.max_items).unwrap(),
                max_bytes: parsed.max_bytes,
                max_steps: 50_000,
            };
            let mut port = NullModelPort;
            let mut gate = ModelDispatchGate::forbidden(&mut port);
            let run_ok = execute_reconcile_csv(data, data, &cfg, &mut gate).is_ok();
            assert_eq!(gate.dispatch_count(), 0);
            assert_eq!((pre_ok, run_ok), (expected_accept, expected_accept));
        }
    }
}
